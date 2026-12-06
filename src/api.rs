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
//! the API has 106 routes and changes faster than a mirror could be kept honest,
//! and a mirror that drifts fails at compile time for the wrong reason.

use std::time::Duration;

use serde_json::{json, Value};


pub const DEFAULT_BASE: &str = "http://127.0.0.1:4096";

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

impl HarnessClient {
    pub fn new(base: impl Into<String>) -> Result<Self, ApiError> {
        Ok(Self {
            base: base.into().trim_end_matches('/').to_string(),
            token: None,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(120))
                .build()
                .map_err(|e| ApiError::Transport(e.to_string()))?,
        })
    }

    pub fn with_token(mut self, token: Option<String>) -> Self {
        self.token = token.filter(|t| !t.trim().is_empty());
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
            .send()
            .await
            .map_err(|e| ApiError::Transport(e.to_string()))?;
        let status = res.status().as_u16();
        let text = res
            .text()
            .await
            .map_err(|e| ApiError::Transport(e.to_string()))?;
        if status >= 400 {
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

    /// Mint a scoped API key for the signed-in account. `capabilities` is the
    /// allow-list; an empty list means "whatever the account may do by default".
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
            &format!("/api/sessions/{session_id}/subagents/{sub_id}/stop"),
            json!({}),
        )
        .await
    }

    /// Promote a QUEUED prompt into a steer against the running turn.
    pub async fn steer_queued(&self, session_id: &str, queue_id: &str) -> R {
        self.post(
            &format!("/api/sessions/{session_id}/queue/{queue_id}/steer"),
            json!({}),
        )
        .await
    }

    /// Remove a queued prompt.
    pub async fn remove_queued(&self, session_id: &str, queue_id: &str) -> R {
        self.send(
            self.http
                .delete(format!("{}/api/sessions/{session_id}/queue/{queue_id}", self.base)),
        )
        .await
    }

    /// The live subagents of one session, as the swarm reports them.
    pub async fn session_subagents(&self, session_id: &str) -> R {
        self.get(&format!("/api/sessions/{session_id}/swarm")).await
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
        self.get(&format!("/api/sessions/{session_id}/history")).await
    }

    /// Send a follow-up into a session. `mode` is "queue" or "steer".
    pub async fn send_message(&self, session_id: &str, content: &str, mode: &str) -> R {
        self.post(
            &format!("/api/sessions/{session_id}/message"),
            json!({ "content": content, "mode": mode }),
        )
        .await
    }

    pub async fn stop_session(&self, session_id: &str) -> R {
        self.post(&format!("/api/sessions/{session_id}/stop"), json!({})).await
    }

    pub async fn compact_session(&self, session_id: &str) -> R {
        self.post(&format!("/api/sessions/{session_id}/compact"), json!({})).await
    }

    pub async fn session_queue(&self, session_id: &str) -> R {
        self.get(&format!("/api/sessions/{session_id}/queue")).await
    }

    pub async fn session_cost(&self, session_id: &str) -> R {
        self.get(&format!("/api/sessions/{session_id}/cost")).await
    }

    // -------------------------------------------------------------- swarm ----

    /// The session's swarm board: registered subagents, their roles, states and
    /// the messages they have posted.
    pub async fn session_swarm(&self, session_id: &str) -> R {
        self.get(&format!("/api/sessions/{session_id}/swarm")).await
    }

    /// Fetch the raw SSE stream for a session. Returned as text because a client
    /// that wants events wants them as they arrive; buffering them here would
    /// defeat the point.
    pub async fn session_events_sse(&self, session_id: &str) -> Result<String, ApiError> {
        let res = self
            .apply(self.http.get(format!("{}/api/sessions/{session_id}/events", self.base)))
            .send()
            .await
            .map_err(|e| ApiError::Transport(e.to_string()))?;
        let status = res.status().as_u16();
        if status >= 400 {
            let body = res.text().await.unwrap_or_default();
            return Err(ApiError::Status { status, body });
        }
        res.text()
            .await
            .map_err(|e| ApiError::Transport(e.to_string()))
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

    pub async fn list_providers(&self) -> R {
        self.get("/api/config").await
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

    #[test]
    fn the_base_url_never_ends_with_a_slash() {
        let c = HarnessClient::new("http://127.0.0.1:4096/").unwrap();
        assert_eq!(c.base_url(), "http://127.0.0.1:4096");
    }

    #[test]
    fn a_blank_token_is_not_a_credential() {
        // An empty bearer header is worse than none: servers that log it see
        // noise, and a client that thinks it authenticated will send a request
        // it cannot explain the answer to.
        let c = HarnessClient::new(DEFAULT_BASE).unwrap().with_token(Some("   ".into()));
        assert!(c.token.is_none(), "a whitespace token must be dropped");
        let c2 = HarnessClient::new(DEFAULT_BASE).unwrap().with_token(Some("real".into()));
        assert_eq!(c2.token.as_deref(), Some("real"));
    }
}