//! A typed client for this harness's own HTTP API.
//!
//! Two consumers: the `harness-cli` binary, and the MCP server that lets external
//! tools drive this harness. Both need the same calls, and both must resolve
//! configuration **per user account** rather than install-wide, so the client is
//! written once here instead of twice.
//!
//! The client deliberately holds NO authority of its own. Every call it makes is
//! authorised by the token it carries, against the same capability checks the web
//! UI goes through. A key minted with one scope cannot be used to do more, no
//! matter which client presents it - which is the property that makes adding an
//! MCP surface safe rather than a second door.
//!
//! Response bodies are kept as `serde_json::Value` rather than mirrored structs:
//! the API surface changes faster than a mirror could be kept honest, and a
//! mirror that drifts fails at compile time for the wrong reason.

use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{json, Value};

pub const DEFAULT_BASE: &str = "http://127.0.0.1:8080";

/// A normal call's whole-request ceiling. Deliberately NOT applied to the SSE
/// stream, which lives for as long as the turn it follows.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// A host that cannot accept a connection must fail fast, not at the ceiling.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub struct HarnessClient {
    base: String,
    token: Option<String>,
    http: reqwest::Client,
}

#[derive(Debug)]
pub enum ApiError {
    Transport(String),
    Status { status: u16, body: String },
    Shape(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::Transport(m) => write!(f, "cannot reach the harness: {m}"),
            ApiError::Status { status, body } => {
                let clipped: String = body.chars().take(300).collect();
                write!(f, "the harness refused (HTTP {status}): {clipped}")
            }
            ApiError::Shape(m) => write!(f, "unexpected response shape: {m}"),
        }
    }
}

impl std::error::Error for ApiError {}

type R = Result<Value, ApiError>;

/// Percent-encode one value for use as a single path segment.
///
/// Ids are interpolated into route paths, so an id containing `/`, `?`, `#` or
/// a space would otherwise address a different route (or no valid URL at all).
/// Unreserved characters are kept so ordinary ids stay readable.
fn path_segment(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
    }
    out
}

impl HarnessClient {
    pub fn new(base: impl Into<String>) -> Result<Self, ApiError> {
        let base = base.into();
        let base = base.trim().trim_end_matches('/');
        if base.is_empty() {
            // Otherwise every call becomes a relative-URL transport error,
            // which names the symptom and not the actual mistake.
            return Err(ApiError::Transport("the base URL is empty".to_string()));
        }
        Ok(Self {
            base: base.to_string(),
            token: None,
            http: reqwest::Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .build()
                .map_err(|e| ApiError::Transport(e.to_string()))?,
        })
    }

    pub fn with_token(mut self, token: Option<String>) -> Self {
        // Surrounding whitespace is never part of a bearer token, and a blank
        // one is not a credential at all.
        self.token = token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    fn apply(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.token {
            Some(t) => req.bearer_auth(t),
            None => req,
        }
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> R {
        let res = self
            .apply(req)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|e| ApiError::Transport(e.to_string()))?;
        Self::decode(res).await
    }

    /// Shared tail of every JSON call: status mapping, empty-body handling and
    /// parsing. Any non-2xx is a refusal, not just 4xx/5xx: a bare 3xx left over
    /// from a redirect is not an answer this client can use.
    async fn decode(res: reqwest::Response) -> R {
        let status = res.status().as_u16();
        let text = res
            .text()
            .await
            .map_err(|e| ApiError::Transport(e.to_string()))?;
        if !(200..300).contains(&status) {
            return Err(ApiError::Status { status, body: text });
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map_err(|e| ApiError::Shape(format!("{e} (body: {text})")))
    }

    async fn get(&self, path: &str) -> R {
        self.send(self.http.get(format!("{}{}", self.base, path))).await
    }

    async fn post(&self, path: &str, body: Value) -> R {
        self.send(self.http.post(format!("{}{}", self.base, path)).json(&body))
            .await
    }

    // ------------------------------------------------------------- identity ---

    /// Sign in as an account. The returned token is the per-account credential
    /// that scopes every later call in this client.
    pub async fn login(&mut self, username: &str, password: &str) -> Result<String, ApiError> {
        let body = self
            .post(
                "/api/auth/login",
                json!({ "username": username, "password": password }),
            )
            .await?;
        let token = body
            .get("token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::Shape("login answered no token".to_string()))?
            .to_string();
        self.token = Some(token.clone());
        Ok(token)
    }

    /// Who the current token belongs to, and what it may do.
    pub async fn me(&self) -> R {
        self.get("/api/auth/me").await
    }

    /// Mint a scoped API key for the signed-in account.
    ///
    /// `capabilities` is the allow-list the key is granted; the server requires
    /// at least one entry and refuses any capability the caller does not hold,
    /// so a key can never exceed the account that minted it.
    pub async fn create_api_key(
        &self,
        name: &str,
        capabilities: &[String],
        expires_in_secs: Option<i64>,
    ) -> R {
        self.post(
            "/api/auth/keys",
            json!({
                "name": name,
                "capabilities": capabilities,
                "expires_in_secs": expires_in_secs,
            }),
        )
        .await
    }

    pub async fn list_api_keys(&self) -> R {
        self.get("/api/auth/keys").await
    }

    // ------------------------------------------------------------- sessions ---

    pub async fn list_sessions(&self) -> R {
        self.get("/api/sessions").await
    }

    /// Stop ONE live subagent, by its id inside a session's swarm.
    ///
    /// There is no route that SPAWNS a subagent: the swarm is populated by the
    /// agent's own `invoke_subagent` tool. Anything that claims to spawn one over
    /// HTTP would be describing a call that does not exist, so this client does not
    /// offer it - it offers the direction that is real.
    pub async fn stop_subagent(&self, session_id: &str, sub_id: &str) -> R {
        self.post(
            &format!(
                "/api/sessions/{}/subagents/{}/stop",
                path_segment(session_id),
                path_segment(sub_id)
            ),
            json!({}),
        )
        .await
    }

    /// Promote a QUEUED prompt into a steer against the running turn.
    pub async fn steer_queued(&self, session_id: &str, queue_id: &str) -> R {
        self.post(
            &format!(
                "/api/sessions/{}/queue/{}/steer",
                path_segment(session_id),
                path_segment(queue_id)
            ),
            json!({}),
        )
        .await
    }

    /// Remove a queued prompt.
    pub async fn remove_queued(&self, session_id: &str, queue_id: &str) -> R {
        self.send(self.http.delete(format!(
            "{}/api/sessions/{}/queue/{}",
            self.base,
            path_segment(session_id),
            path_segment(queue_id)
        )))
        .await
    }

    /// The live subagents of one session, as the swarm reports them.
    pub async fn session_subagents(&self, session_id: &str) -> R {
        self.get(&format!(
            "/api/sessions/{}/swarm",
            path_segment(session_id)
        ))
        .await
    }

    /// Start a conversation: create a session AND begin its first turn.
    pub async fn start_conversation(&self, task: &str) -> R {
        self.post("/api/sessions", json!({ "task": task })).await
    }

    /// Create a session with no turn started yet (the idle shape).
    pub async fn create_idle_conversation(&self) -> R {
        self.post("/api/sessions/create", json!({})).await
    }

    pub async fn history(&self, session_id: &str) -> R {
        self.get(&format!(
            "/api/sessions/{}/history",
            path_segment(session_id)
        ))
        .await
    }

    /// Send a follow-up into a session. `mode` is "queue" or "steer".
    pub async fn send_message(&self, session_id: &str, content: &str, mode: &str) -> R {
        self.post(
            &format!(
                "/api/sessions/{}/message",
                path_segment(session_id)
            ),
            json!({ "content": content, "mode": mode }),
        )
        .await
    }

    pub async fn stop_session(&self, session_id: &str) -> R {
        self.post(
            &format!("/api/sessions/{}/stop", path_segment(session_id)),
            json!({}),
        )
        .await
    }

    pub async fn compact_session(&self, session_id: &str) -> R {
        self.post(
            &format!("/api/sessions/{}/compact", path_segment(session_id)),
            json!({}),
        )
        .await
    }

    pub async fn session_queue(&self, session_id: &str) -> R {
        self.get(&format!(
            "/api/sessions/{}/queue",
            path_segment(session_id)
        ))
        .await
    }

    pub async fn session_cost(&self, session_id: &str) -> R {
        self.get(&format!(
            "/api/sessions/{}/cost",
            path_segment(session_id)
        ))
        .await
    }

    // -------------------------------------------------------------- swarm ----

    /// The session's swarm board: registered subagents, their roles, states and
    /// the messages they have posted.
    pub async fn session_swarm(&self, session_id: &str) -> R {
        self.get(&format!(
            "/api/sessions/{}/swarm",
            path_segment(session_id)
        ))
        .await
    }

    /// Fetch a session's SSE stream.
    ///
    /// Returns byte chunks as they arrive rather than one buffered String: the
    /// stream lives for the whole turn, so `.text()` would either hang on a live
    /// session or be killed by a total timeout mid-turn. For the same reason this
    /// request carries no total timeout - the caller drops the stream when it has
    /// seen enough. Frame parsing stays with the caller, because SSE is a byte
    /// protocol and a chunk may split a frame (or a UTF-8 code point) anywhere.
    pub async fn session_events_sse(
        &self,
        session_id: &str,
    ) -> Result<impl futures_util::Stream<Item = Result<Vec<u8>, ApiError>>, ApiError> {
        let res = self
            .apply(self.http.get(format!(
                "{}/api/sessions/{}/events",
                self.base,
                path_segment(session_id)
            )))
            .send()
            .await
            .map_err(|e| ApiError::Transport(e.to_string()))?;
        let status = res.status().as_u16();
        if !(200..300).contains(&status) {
            let body = res.text().await.unwrap_or_default();
            return Err(ApiError::Status { status, body });
        }
        Ok(res.bytes_stream().map(|chunk| {
            chunk
                .map(|bytes| bytes.to_vec())
                .map_err(|e| ApiError::Transport(e.to_string()))
        }))
    }

    // ------------------------------------------------------- providers etc. ---

    pub async fn list_models(&self) -> R {
        self.get("/api/models/all").await
    }

    pub async fn list_remote_models(&self) -> R {
        self.get("/api/models/remote").await
    }

    pub async fn install_cost(&self) -> R {
        self.get("/api/cost").await
    }

    /// The install-wide provider list: ids, bases, models and flags, never a key.
    pub async fn list_providers(&self) -> R {
        self.get("/api/providers").await
    }

    pub async fn add_provider(&self, id: &str, api_base: &str, api_key: &str, model: &str) -> R {
        self.post(
            "/api/providers",
            json!({
                "id": id,
                "name": id,
                "api_base": api_base,
                "api_key": api_key,
                "default_model": model,
            }),
        )
        .await
    }

    pub async fn activate_provider(&self, provider_id: &str, model: Option<&str>) -> R {
        self.post(
            "/api/providers/active",
            json!({ "provider_id": provider_id, "model": model }),
        )
        .await
    }
}

#[cfg(test)]
mod api_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A one-shot HTTP server: answers one request with a canned raw response
    /// and hands back the request head it read. Raw TCP rather than axum because
    /// this module is about exactly what goes on the wire.
    async fn one_shot(response: String) -> (String, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 8192];
            let mut head = Vec::new();
            loop {
                let n = sock.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                head.extend_from_slice(&buf[..n]);
                if head.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            sock.write_all(response.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
            String::from_utf8_lossy(&head).into_owned()
        });
        (format!("http://{addr}"), handle)
    }

    fn response(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn the_base_url_never_ends_with_a_slash() {
        let c = HarnessClient::new(format!("{DEFAULT_BASE}/")).unwrap();
        assert_eq!(c.base_url(), DEFAULT_BASE);
        let padded = HarnessClient::new(format!("  {DEFAULT_BASE}  ")).unwrap();
        assert_eq!(padded.base_url(), DEFAULT_BASE);
    }

    #[test]
    fn a_blank_base_is_refused() {
        // Without this it would be accepted and every call would fail later as
        // "relative URL without a base" - a symptom, not the mistake.
        assert!(HarnessClient::new("   ").is_err());
    }

    #[test]
    fn a_blank_token_is_not_a_credential() {
        // An empty bearer header is worse than none: servers that log it see
        // noise, and a client that thinks it authenticated will send a request
        // it cannot explain the answer to.
        let c = HarnessClient::new(DEFAULT_BASE).unwrap().with_token(Some("   ".into()));
        assert!(c.token.is_none(), "a whitespace token must be dropped");
        let c2 = HarnessClient::new(DEFAULT_BASE).unwrap().with_token(Some(" real ".into()));
        assert_eq!(
            c2.token.as_deref(),
            Some("real"),
            "surrounding space is not part of a bearer token"
        );
    }

    #[test]
    fn path_segments_are_escaped_for_the_url() {
        assert_eq!(path_segment("sess_1-abc.def~"), "sess_1-abc.def~");
        assert_eq!(path_segment("a/b c?d#e"), "a%2Fb%20c%3Fd%23e");
        assert_eq!(path_segment("é"), "%C3%A9");
    }

    #[tokio::test]
    async fn an_id_is_one_path_segment_on_the_wire() {
        let (base, served) = one_shot(response("200 OK", "{}")).await;
        let client = HarnessClient::new(base).unwrap();
        client.history("a/../b?x=1").await.unwrap();
        let head = served.await.unwrap();
        assert!(
            head.starts_with("GET /api/sessions/a%2F..%2Fb%3Fx%3D1/history HTTP/1.1"),
            "{head}"
        );
    }

    #[tokio::test]
    async fn the_token_is_sent_as_a_bearer() {
        let (base, served) = one_shot(response("200 OK", "{}")).await;
        let client = HarnessClient::new(base)
            .unwrap()
            .with_token(Some("secret".into()));
        client.me().await.unwrap();
        let head = served.await.unwrap().to_ascii_lowercase();
        assert!(head.contains("authorization: bearer secret\r\n"), "{head}");
    }

    #[tokio::test]
    async fn a_refusal_keeps_the_status_and_the_body() {
        let (base, served) =
            one_shot(response("403 Forbidden", r#"{"error":"not allowed"}"#)).await;
        let client = HarnessClient::new(base).unwrap();
        match client.me().await {
            Err(ApiError::Status { status, body }) => {
                assert_eq!(status, 403);
                assert_eq!(body, r#"{"error":"not allowed"}"#);
            }
            other => panic!("expected Status, got {other:?}"),
        }
        let _ = served.await;
    }

    #[tokio::test]
    async fn a_non_success_status_is_not_read_as_success() {
        // A 304 has no body and used to pass the `>= 400` check as Ok(Null).
        let (base, served) = one_shot(response("304 Not Modified", "")).await;
        let client = HarnessClient::new(base).unwrap();
        match client.me().await {
            Err(ApiError::Status { status, .. }) => assert_eq!(status, 304),
            other => panic!("expected Status, got {other:?}"),
        }
        let _ = served.await;
    }

    #[tokio::test]
    async fn an_empty_success_body_is_null_not_a_shape_error() {
        let (base, served) = one_shot(response("200 OK", "")).await;
        let client = HarnessClient::new(base).unwrap();
        assert_eq!(client.me().await.unwrap(), Value::Null);
        let _ = served.await;
    }

    #[tokio::test]
    async fn a_non_json_success_body_is_a_shape_error() {
        let (base, served) = one_shot(response("200 OK", "<html>not json</html>")).await;
        let client = HarnessClient::new(base).unwrap();
        match client.me().await {
            Err(ApiError::Shape(message)) => {
                assert!(message.contains("<html>not json</html>"), "{message}")
            }
            other => panic!("expected Shape, got {other:?}"),
        }
        let _ = served.await;
    }

    #[tokio::test]
    async fn login_keeps_the_token_it_was_handed() {
        let (base, served) = one_shot(response("200 OK", r#"{"token":"hsk_abc"}"#)).await;
        let mut client = HarnessClient::new(base).unwrap();
        assert_eq!(client.login("u", "p").await.unwrap(), "hsk_abc");
        assert_eq!(client.token.as_deref(), Some("hsk_abc"));
        let head = served.await.unwrap();
        assert!(head.starts_with("POST /api/auth/login HTTP/1.1"), "{head}");
    }

    #[tokio::test]
    async fn login_without_a_token_is_a_shape_error() {
        let (base, served) = one_shot(response("200 OK", r#"{"ok":true}"#)).await;
        let mut client = HarnessClient::new(base).unwrap();
        match client.login("u", "p").await {
            Err(ApiError::Shape(message)) => assert!(message.contains("no token"), "{message}"),
            other => panic!("expected Shape, got {other:?}"),
        }
        let _ = served.await;
    }

    #[tokio::test]
    async fn the_provider_list_asks_the_provider_route() {
        // It used to GET /api/config and hand back the whole configuration
        // under a name that promised a provider list.
        let (base, served) = one_shot(response("200 OK", r#"{"providers":[],"active":""}"#)).await;
        let client = HarnessClient::new(base).unwrap();
        client.list_providers().await.unwrap();
        let head = served.await.unwrap();
        assert!(head.starts_with("GET /api/providers HTTP/1.1"), "{head}");
    }

    #[tokio::test]
    async fn the_sse_stream_yields_what_the_server_sent() {
        let body = "data: one\n\ndata: two\n\n";
        let (base, served) = one_shot(format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        ))
        .await;
        let client = HarnessClient::new(base).unwrap();
        let mut stream = client.session_events_sse("s/1").await.unwrap();
        let mut text = String::new();
        while let Some(chunk) = stream.next().await {
            text.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
        }
        assert_eq!(text, body);
        let head = served.await.unwrap();
        assert!(head.starts_with("GET /api/sessions/s%2F1/events HTTP/1.1"), "{head}");
    }

    #[tokio::test]
    async fn the_sse_request_reports_a_refusal_before_streaming() {
        let (base, served) = one_shot(response("401 Unauthorized", r#"{"error":"no"}"#)).await;
        let client = HarnessClient::new(base).unwrap();
        match client.session_events_sse("s1").await {
            Err(ApiError::Status { status, .. }) => assert_eq!(status, 401),
            Err(other) => panic!("expected Status, got {other:?}"),
            Ok(_) => panic!("a refusal must not become a stream"),
        }
        let _ = served.await;
    }
}
