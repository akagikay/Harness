use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Notify};

use crate::config::{HarnessConfig, ServerNodeConfig};
use crate::engine::context::{ChatAttachment, ChatMessage};
use crate::engine::events::HarnessEvent;
use crate::state::AppState;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteRunRequest {
    pub run_id: String,
    pub session_id: String,
    pub task: String,
    #[serde(default)]
    pub prior_messages: Vec<ChatMessage>,
    #[serde(default)]
    pub attachments: Vec<ChatAttachment>,
    pub config: HarnessConfig,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub depth: usize,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub use_mock: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteRunFinished {
    pub status: String,
    #[serde(default)]
    pub final_answer: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub updated_messages: Vec<ChatMessage>,
}

/// Trim the configured URL and give it a scheme when the operator omitted one.
///
/// Schemes are case-insensitive on the wire, so `HTTP://host` must be recognized
/// as a scheme rather than treated as a bare host and prefixed a second time.
fn normalized_base_url(server: &ServerNodeConfig) -> String {
    let trimmed = server.url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    for scheme in ["http://", "https://", "local://"] {
        if lower.starts_with(scheme) {
            // Keep everything after the scheme verbatim; only the scheme's case
            // is normalized.
            return format!("{}{}", scheme, &trimmed[scheme.len()..]);
        }
    }
    format!("http://{}", trimmed)
}

/// An absolute HTTP(S) base URL, or an error that names the server.
///
/// Without this a `local://` node or an empty URL fails deep inside reqwest with
/// a generic builder error that names neither the server nor the mistake.
fn http_base(server: &ServerNodeConfig) -> Result<String, String> {
    let base = normalized_base_url(server);
    if base.starts_with("http://") || base.starts_with("https://") {
        Ok(base)
    } else {
        Err(format!(
            "Server '{}' has no HTTP(S) URL (got '{}')",
            server.name, server.url
        ))
    }
}

fn apply_auth(req: reqwest::RequestBuilder, server: &ServerNodeConfig) -> reqwest::RequestBuilder {
    let tok = server.api_token.trim();
    if tok.is_empty() {
        req
    } else {
        req.header("Authorization", format!("Bearer {}", tok))
    }
}

/// Reject credential-bearing calls to a plaintext remote host.
///
/// A remote run sends the model configuration (which includes provider keys) to
/// the execution server. Over plain HTTP on a non-loopback host that leaks every
/// credential to anyone on the network path, so refuse it.
pub fn ensure_secure_transport(server: &ServerNodeConfig) -> Result<(), String> {
    let base = normalized_base_url(server);
    let lower = base.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("local://") {
        return Ok(());
    }
    let host = lower
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or("")
        .to_string();
    // Same parser as the web layer's rebinding guard: a host that merely starts
    // with `127.` (`127.evil.com`) is not loopback, and this call carries the
    // whole config - provider API keys included - in plaintext.
    let loopback = crate::web::security::is_loopback_host(&host);
    if loopback {
        Ok(())
    } else {
        Err(format!(
            "Refusing to send credentials to '{}' over plaintext HTTP. \
             Use https:// or a loopback address.",
            server.url
        ))
    }
}

/// Reject a call that would carry the node's bearer token over plaintext HTTP.
///
/// A tokenless call is just a health check or an unauthenticated control
/// request and may use http; a token is a credential and follows the same rule
/// as a run.
fn ensure_token_transport(server: &ServerNodeConfig) -> Result<(), String> {
    if server.api_token.trim().is_empty() {
        Ok(())
    } else {
        ensure_secure_transport(server)
    }
}

pub async fn probe_remote_server(server: &ServerNodeConfig) -> Result<serde_json::Value, String> {
    let base = http_base(server)?;
    ensure_token_transport(server)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = apply_auth(client.get(format!("{}/api/server/info", base)), server)
        .send()
        .await
        .map_err(|e| format!("Failed to reach {}: {}", base, e))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {} from {}", resp.status(), base));
    }
    resp.json::<serde_json::Value>()
        .await
        .map_err(|e| format!("Invalid JSON from {}: {}", base, e))
}

pub async fn forward_remote_stop(server: &ServerNodeConfig, run_id: &str) -> Result<(), String> {
    let base = http_base(server)?;
    ensure_token_transport(server)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = apply_auth(
        client.post(format!("{}/api/server/runs/{}/stop", base, run_id)),
        server,
    )
    .send()
    .await
    .map_err(|e| e.to_string())?;
    // A 404 means the run is already gone, which is exactly what a stop wants.
    // Any other failure must not be reported as a successful stop: the caller
    // (or the operator reading the log) would believe the run was cancelled.
    if !resp.status().is_success() && resp.status() != reqwest::StatusCode::NOT_FOUND {
        return Err(format!("Remote stop failed: HTTP {}", resp.status()));
    }
    Ok(())
}

pub async fn forward_remote_steer(
    server: &ServerNodeConfig,
    run_id: &str,
    content: &str,
) -> Result<(), String> {
    let base = http_base(server)?;
    ensure_token_transport(server)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = apply_auth(
        client
            .post(format!("{}/api/server/runs/{}/steer", base, run_id))
            .json(&serde_json::json!({ "content": content })),
        server,
    )
    .send()
    .await
    .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("Remote steer failed: HTTP {}", resp.status()));
    }
    Ok(())
}

pub async fn forward_remote_permission_decision(
    server: &ServerNodeConfig,
    perm_id: &str,
    approved: bool,
) -> Result<(), String> {
    forward_remote_permission_decision_with(server, perm_id, approved, false).await
}

/// Forward a decision, optionally carrying "always allow".
///
/// Without `always_allow` in the body the remote server records a one-shot
/// decision, so the UI's "Approve & always allow" would be a lie on every
/// multi-server setup: the next identical tool call prompts again.
pub async fn forward_remote_permission_decision_with(
    server: &ServerNodeConfig,
    perm_id: &str,
    approved: bool,
    always_allow: bool,
) -> Result<(), String> {
    let base = http_base(server)?;
    ensure_token_transport(server)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = apply_auth(
        client
            .post(format!("{}/api/permissions/{}/decision", base, perm_id))
            .json(&serde_json::json!({
                "approved": approved,
                "always_allow": always_allow
            })),
        server,
    )
    .send()
    .await
    .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("Remote permission decision failed: HTTP {}", resp.status()));
    }
    Ok(())
}

/// Splits a byte stream into complete SSE lines.
///
/// Decoding every network chunk with `from_utf8_lossy` is wrong: a multi-byte
/// character split across two chunks becomes two replacement characters, so a
/// non-ASCII answer (or tool output) arrives silently mangled. Bytes are held
/// until a whole line is in, and only then decoded.
struct SseLineBuffer {
    pending: Vec<u8>,
}

impl SseLineBuffer {
    fn new() -> Self {
        Self { pending: Vec::new() }
    }

    /// Append a chunk and return every line it completed, without terminators.
    fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.pending.extend_from_slice(chunk);
        let mut lines = Vec::new();
        while let Some(nl) = self.pending.iter().position(|b| *b == b'\n') {
            let raw: Vec<u8> = self.pending.drain(..=nl).collect();
            let text = String::from_utf8_lossy(&raw[..raw.len() - 1]);
            lines.push(text.trim_end_matches('\r').to_string());
        }
        lines
    }
}

/// Assembles SSE frames (`event:` plus one or more `data:` lines, dispatched by
/// a blank line) exactly as the spec defines them.
#[derive(Default)]
struct SseFrameParser {
    event_type: String,
    data_lines: Vec<String>,
}

impl SseFrameParser {
    fn new() -> Self {
        Self::default()
    }

    /// Feed one complete line. Returns `(event name, data)` when the line
    /// completes a frame.
    fn feed_line(&mut self, line: &str) -> Option<(String, String)> {
        if line.is_empty() {
            if self.data_lines.is_empty() {
                // A blank line without data ends an empty frame; the event type
                // must not leak into the next frame.
                self.event_type.clear();
                return None;
            }
            let data = self.data_lines.join("\n");
            self.data_lines.clear();
            return Some((std::mem::take(&mut self.event_type), data));
        }
        if line.starts_with(':') {
            return None; // comment / keep-alive
        }
        if let Some(ev) = line.strip_prefix("event:") {
            self.event_type = ev.trim().to_string();
        } else if let Some(d) = line.strip_prefix("data:") {
            // Exactly one leading space is framing, not payload.
            self.data_lines.push(d.strip_prefix(' ').unwrap_or(d).to_string());
        }
        None
    }
}

/// Signals the cancel-watcher when the run ends, on every exit path.
///
/// `notify_waiters` misses a watcher that has not been polled yet - it would
/// then stay parked on `notified()` until a cancel that may never come, holding
/// the server config forever. `notify_one` stores a permit instead. A `Drop`
/// covers the paths a plain call would miss, including the caller dropping this
/// future mid-run.
struct RunDone(Arc<Notify>);

impl Drop for RunDone {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

/// Forget the permission routes a run registered.
///
/// A prompt that is never answered otherwise outlives its run: the map grows for
/// the life of the process and a late click is routed to a server whose run is
/// gone. Once the run ends the prompt is moot, so removal is right even while it
/// is still displayed.
async fn clear_perm_routes(state: &Option<AppState>, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    if let Some(st) = state {
        let mut routes = st.remote_perm_routes.write().await;
        for id in ids {
            routes.remove(id);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_remote_server_run(
    server: &ServerNodeConfig,
    run_id: String,
    session_id: String,
    task: String,
    prior_messages: Vec<ChatMessage>,
    attachments: Vec<ChatAttachment>,
    config: HarnessConfig,
    agent_id: Option<String>,
    role: Option<String>,
    parent_id: Option<String>,
    depth: usize,
    read_only: bool,
    use_mock: bool,
    cancel_notify: Arc<Notify>,
    state: Option<AppState>,
    event_tx: mpsc::Sender<HarnessEvent>,
) -> Result<(String, Vec<ChatMessage>), String> {
    let base = http_base(server)?;
    // The request body carries the model configuration, which includes provider
    // keys. Never ship that over plaintext HTTP to a non-loopback host.
    ensure_secure_transport(server)?;
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())?;

    let req_body = RemoteRunRequest {
        run_id: run_id.clone(),
        session_id,
        task,
        prior_messages,
        attachments,
        config,
        agent_id,
        role,
        parent_id,
        depth,
        read_only,
        use_mock,
    };

    let start_resp = apply_auth(client.post(format!("{}/api/server/runs", base)), server)
        .json(&req_body)
        .send()
        .await
        .map_err(|e| format!("Failed to dispatch run to server '{}': {}", server.name, e))?;

    if !start_resp.status().is_success() {
        let status = start_resp.status();
        let body = start_resp.text().await.unwrap_or_default();
        return Err(format!(
            "Remote server '{}' rejected run ({}): {}",
            server.name, status, body
        ));
    }

    // The server reports which requested roots it could and could not grant.
    // `missing_roots` used to be computed and then thrown away here, so a folder
    // that does not exist on the execution host vanished from the run with no
    // signal to the user - the run "worked" and silently lost a project folder.
    // Surface it as a Warning on the live stream instead.
    if let Ok(started) = start_resp.json::<serde_json::Value>().await {
        let missing = started
            .get("missing_roots")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|p| p.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if !missing.is_empty() {
            let warn = HarnessEvent::Warning {
                message: format!(
                    "Execution server '{}' could not grant {} folder(s) requested for this run \
                     (they do not exist on that host): {}. The run continues with the folders \
                     that are available there.",
                    server.name,
                    missing.len(),
                    missing.join(", ")
                ),
            };
            let _ = event_tx.send(warn).await;
        }
    }

    let sse_resp = apply_auth(
        client.get(format!("{}/api/server/runs/{}/events", base, run_id)),
        server,
    )
    .send()
    .await
    .map_err(|e| format!("Failed to attach event stream on '{}': {}", server.name, e))?;

    if !sse_resp.status().is_success() {
        let status = sse_resp.status();
        let body = sse_resp.text().await.unwrap_or_default();
        // The run was accepted; abandoning the stream without telling the
        // server would leave it executing for a result nobody can receive.
        let _ = forward_remote_stop(server, &run_id).await;
        return Err(format!(
            "Remote server '{}' event stream error ({}): {}",
            server.name, status, body
        ));
    }

    let done_notify = Arc::new(Notify::new());
    {
        let done_c = done_notify.clone();
        let cancel_c = cancel_notify.clone();
        let srv_c = server.clone();
        let rid_c = run_id.clone();
        tokio::spawn(async move {
            tokio::select! {
                // Prefer "done": a cancel that lands after the stream ended must
                // not send a stop for a run that already finished.
                biased;
                _ = done_c.notified() => {}
                _ = cancel_c.notified() => {
                    let _ = forward_remote_stop(&srv_c, &rid_c).await;
                }
            }
        });
    }
    // Dropped on every return path below, including an aborted future.
    let _done = RunDone(done_notify);

    let mut stream = sse_resp.bytes_stream();
    let mut lines = SseLineBuffer::new();
    let mut frames = SseFrameParser::new();
    let mut finished_payload: Option<RemoteRunFinished> = None;
    let mut finished_parse_error: Option<String> = None;
    let mut routed_perm_ids: Vec<String> = Vec::new();
    let mut stream_error: Option<String> = None;

    'stream: while let Some(chunk_res) = stream.next().await {
        let chunk = match chunk_res {
            Ok(b) => b,
            Err(e) => {
                stream_error = Some(format!("Stream read error from '{}': {}", server.name, e));
                break;
            }
        };

        for line in lines.push(&chunk) {
            let Some((evt_name, data_str)) = frames.feed_line(&line) else {
                continue;
            };
            if evt_name == "run_finished" {
                match serde_json::from_str::<RemoteRunFinished>(&data_str) {
                    Ok(fin) => {
                        finished_payload = Some(fin);
                        break 'stream;
                    }
                    // Another terminal frame may still follow; keep reading but
                    // remember this one was unreadable, so a silent close is not
                    // reported as "no completion at all".
                    Err(e) => {
                        finished_parse_error =
                            Some(format!("run_finished payload is not valid JSON: {}", e));
                    }
                }
            } else if let Ok(evt) = serde_json::from_str::<HarnessEvent>(&data_str) {
                if let HarnessEvent::PermissionRequested { ref perm_id, .. } = evt {
                    if let Some(ref st) = state {
                        let mut routes = st.remote_perm_routes.write().await;
                        if routes.insert(perm_id.clone(), server.id.clone()).is_none() {
                            routed_perm_ids.push(perm_id.clone());
                        }
                    }
                }
                let _ = event_tx.send(evt).await;
            }
        }
    }

    clear_perm_routes(&state, &routed_perm_ids).await;

    if let Some(err) = stream_error {
        // The turn is over locally; do not leave the execution server working
        // on a result nobody will read.
        let _ = forward_remote_stop(server, &run_id).await;
        return Err(err);
    }

    match finished_payload {
        Some(fin) => {
            if fin.status == "error" {
                Err(fin.error.unwrap_or_else(|| "Remote execution failed".to_string()))
            } else {
                Ok((fin.final_answer, fin.updated_messages))
            }
        }
        None => {
            // A run that was started but never reported a terminal frame is
            // abandoned here; stop it remotely instead of leaking it.
            let _ = forward_remote_stop(server, &run_id).await;
            match finished_parse_error {
                Some(e) => Err(format!(
                    "Remote server '{}' sent an unreadable event: {}",
                    server.name, e
                )),
                None => Err(format!(
                    "Remote server '{}' closed event stream before completion",
                    server.name
                )),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::events::HarnessEvent;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    fn server(url: &str, token: &str) -> ServerNodeConfig {
        ServerNodeConfig {
            id: "srv-remote".to_string(),
            name: "Remote Test".to_string(),
            url: url.to_string(),
            api_token: token.to_string(),
            enabled: true,
            is_default: false,
        }
    }

    // ---------- pure helpers ----------

    #[test]
    fn base_urls_are_trimmed_and_schemed() {
        assert_eq!(normalized_base_url(&server("  HTTP://Example:8290/ ", "")), "http://Example:8290");
        assert_eq!(normalized_base_url(&server("https://x/", "")), "https://x");
        assert_eq!(normalized_base_url(&server("example:8290", "")), "http://example:8290");
        assert_eq!(normalized_base_url(&server("local://in-process", "")), "local://in-process");
        assert_eq!(normalized_base_url(&server("   ", "")), "");
    }

    #[test]
    fn credentials_require_tls_or_loopback() {
        for ok in [
            "https://example.com",
            "HTTPS://example.com",
            "http://127.0.0.1:8290",
            "http://localhost:8290",
            "http://[::1]:8290",
            "local://in-process",
        ] {
            assert!(ensure_secure_transport(&server(ok, "")).is_ok(), "{ok} must be accepted");
        }
        for refused in ["http://192.168.1.5:8290", "http://127.evil.com", "http://10.0.0.5"] {
            assert!(ensure_secure_transport(&server(refused, "")).is_err(), "{refused} must be refused");
        }
    }

    #[tokio::test]
    async fn a_token_is_never_sent_over_plaintext_to_a_remote_host() {
        let s = server("http://192.168.1.20:8290", "secret");
        for err in [
            probe_remote_server(&s).await.unwrap_err(),
            forward_remote_stop(&s, "r").await.unwrap_err(),
            forward_remote_steer(&s, "r", "go").await.unwrap_err(),
            forward_remote_permission_decision_with(&s, "p", true, false)
                .await
                .unwrap_err(),
        ] {
            assert!(err.contains("Refusing to send credentials"), "{err}");
        }
    }

    #[tokio::test]
    async fn a_local_only_node_is_not_an_http_target() {
        let err = forward_remote_stop(&server("local://in-process", ""), "r")
            .await
            .unwrap_err();
        assert!(err.contains("no HTTP(S) URL"), "{err}");
    }

    #[test]
    fn sse_line_buffer_keeps_a_utf8_character_split_across_chunks() {
        let payload = "data: 日本語の答え\n\n".as_bytes();
        let mut buf = SseLineBuffer::new();
        let mut lines = Vec::new();
        // Byte-by-byte: every multi-byte character is split.
        for b in payload {
            lines.extend(buf.push(&[*b]));
        }
        assert_eq!(lines, vec!["data: 日本語の答え".to_string(), String::new()]);
    }

    #[test]
    fn sse_line_buffer_handles_crlf_and_a_partial_line() {
        let mut buf = SseLineBuffer::new();
        assert_eq!(buf.push(b"one\r\ntw"), vec!["one".to_string()]);
        assert_eq!(buf.push(b"o\nthree"), vec!["two".to_string()]);
        assert_eq!(buf.push(b"\n"), vec!["three".to_string()]);
    }

    #[test]
    fn sse_frames_join_multiline_data_and_reset_the_event_type() {
        let mut p = SseFrameParser::new();
        assert_eq!(p.feed_line(": keep-alive"), None);
        assert_eq!(p.feed_line("event: run_finished"), None);
        assert_eq!(p.feed_line("data: {\"a\":"), None);
        assert_eq!(p.feed_line("data: 1}"), None);
        assert_eq!(
            p.feed_line(""),
            Some(("run_finished".to_string(), "{\"a\":\n1}".to_string()))
        );
        // No `event:` line for the next frame: the previous type must not leak.
        assert_eq!(p.feed_line("data: x"), None);
        assert_eq!(p.feed_line(""), Some((String::new(), "x".to_string())));
        // Exactly one framing space is stripped, not all leading whitespace.
        assert_eq!(p.feed_line("data:  two"), None);
        assert_eq!(p.feed_line(""), Some((String::new(), " two".to_string())));
    }

    // ---------- scripted HTTP server ----------

    #[derive(Debug, Clone)]
    struct Seen {
        method: String,
        path: String,
        headers: String,
        body: String,
    }

    impl Seen {
        fn header(&self, name: &str) -> Option<String> {
            self.headers
                .lines()
                .find_map(|l| {
                    l.split_once(':')
                        .filter(|(k, _)| k.eq_ignore_ascii_case(name))
                        .map(|(_, v)| v.trim().to_string())
                })
        }
    }

    enum Reply {
        Raw(String),
        /// HTTP chunked body written piece by piece, with a pause between
        /// pieces so the client sees them as separate chunks. This is how a
        /// multi-byte character split across network reads is reproduced
        /// deterministically.
        Chunked(Vec<(Duration, Vec<u8>)>),
    }

    /// Read one HTTP request: request line, headers, and a Content-Length body.
    async fn read_request(sock: &mut TcpStream) -> Option<Seen> {
        let mut bytes = Vec::new();
        let mut tmp = [0u8; 8192];
        let header_end = loop {
            if let Some(pos) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            let n = sock.read(&mut tmp).await.ok()?;
            if n == 0 {
                return None;
            }
            bytes.extend_from_slice(&tmp[..n]);
        };
        let head = String::from_utf8_lossy(&bytes[..header_end]).to_string();
        let mut req_line = head.lines().next().unwrap_or("").split_whitespace();
        let method = req_line.next().unwrap_or("").to_string();
        let path = req_line.next().unwrap_or("").to_string();
        let content_length = head
            .lines()
            .find_map(|l| {
                l.split_once(':')
                    .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, v)| v.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        while bytes.len() < header_end + content_length {
            let n = sock.read(&mut tmp).await.ok()?;
            if n == 0 {
                break;
            }
            bytes.extend_from_slice(&tmp[..n]);
        }
        Some(Seen {
            method,
            path,
            headers: head,
            body: String::from_utf8_lossy(&bytes[header_end..]).to_string(),
        })
    }

    async fn write_reply(sock: &mut TcpStream, reply: Reply) {
        match reply {
            Reply::Raw(resp) => {
                let _ = sock.write_all(resp.as_bytes()).await;
            }
            Reply::Chunked(pieces) => {
                let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\ntransfer-encoding: chunked\r\n\r\n";
                let _ = sock.write_all(head.as_bytes()).await;
                for (delay, piece) in pieces {
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    let _ = sock.write_all(format!("{:x}\r\n", piece.len()).as_bytes()).await;
                    let _ = sock.write_all(&piece).await;
                    let _ = sock.write_all(b"\r\n").await;
                    let _ = sock.flush().await;
                }
                let _ = sock.write_all(b"0\r\n\r\n").await;
            }
        }
        let _ = sock.flush().await;
    }

    fn http_json(status: &str, body: &str) -> Reply {
        Reply::Raw(format!(
            "HTTP/1.1 {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            status,
            body.len(),
            body
        ))
    }

    fn http_sse(body: &str) -> Reply {
        Reply::Raw(format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        ))
    }

    /// Scripted one-request-at-a-time HTTP server: serves exactly `expected`
    /// requests (one connection each, `Connection: close`), then stops.
    async fn spawn_scripted<F>(expected: usize, mut script: F) -> (String, tokio::task::JoinHandle<Vec<Seen>>)
    where
        F: FnMut(&Seen) -> Reply + Send + 'static,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let mut seen = Vec::new();
            while seen.len() < expected {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let Some(req) = read_request(&mut sock).await else { continue };
                let reply = script(&req);
                seen.push(req);
                write_reply(&mut sock, reply).await;
            }
            seen
        });
        (format!("http://{}", addr), handle)
    }

    async fn served(handle: tokio::task::JoinHandle<Vec<Seen>>) -> Vec<Seen> {
        tokio::time::timeout(Duration::from_secs(10), handle)
            .await
            .expect("the scripted server did not stop")
            .expect("the scripted server panicked")
    }

    async fn run_against(
        srv: &ServerNodeConfig,
        state: Option<AppState>,
        event_tx: mpsc::Sender<HarnessEvent>,
    ) -> Result<(String, Vec<ChatMessage>), String> {
        execute_remote_server_run(
            srv,
            "run-1".into(),
            "sess-1".into(),
            "do it".into(),
            Vec::new(),
            Vec::new(),
            HarnessConfig::default(),
            None,
            None,
            None,
            0,
            false,
            false,
            Arc::new(Notify::new()),
            state,
            event_tx,
        )
        .await
    }

    // ---------- wire tests ----------

    #[tokio::test]
    async fn probe_sends_the_token_and_parses_the_info() {
        let (base, handle) = spawn_scripted(1, |_| {
            http_json("200 OK", r#"{"name":"node-1","tools_count":4}"#)
        })
        .await;
        let info = probe_remote_server(&server(&base, "tok-123")).await.unwrap();
        assert_eq!(info["name"], "node-1");
        assert_eq!(info["tools_count"], 4);
        let seen = served(handle).await;
        assert_eq!((seen[0].method.as_str(), seen[0].path.as_str()), ("GET", "/api/server/info"));
        assert_eq!(seen[0].header("authorization").as_deref(), Some("Bearer tok-123"));
    }

    #[tokio::test]
    async fn probe_reports_an_http_error_with_the_status() {
        let (base, handle) =
            spawn_scripted(1, |_| http_json("500 Internal Server Error", "boom")).await;
        let err = probe_remote_server(&server(&base, "")).await.unwrap_err();
        assert!(err.contains("HTTP 500"), "{err}");
        let _ = served(handle).await;
    }

    #[tokio::test]
    async fn stop_reports_a_server_error_instead_of_swallowing_it() {
        let (base, handle) = spawn_scripted(1, |req| {
            assert_eq!(
                (req.method.as_str(), req.path.as_str()),
                ("POST", "/api/server/runs/run-1/stop")
            );
            http_json("500 Internal Server Error", "nope")
        })
        .await;
        let err = forward_remote_stop(&server(&base, ""), "run-1").await.unwrap_err();
        assert!(err.contains("HTTP 500"), "{err}");
        let _ = served(handle).await;
    }

    #[tokio::test]
    async fn stop_treats_an_unknown_run_as_already_stopped() {
        let (base, handle) = spawn_scripted(1, |_| http_json("404 Not Found", "gone")).await;
        forward_remote_stop(&server(&base, ""), "run-1").await.unwrap();
        let _ = served(handle).await;
    }

    #[tokio::test]
    async fn a_permission_decision_carries_always_allow() {
        let (base, handle) = spawn_scripted(1, |_| http_json("200 OK", "{}")).await;
        forward_remote_permission_decision_with(&server(&base, "tok"), "perm-9", true, true)
            .await
            .unwrap();
        let seen = served(handle).await;
        assert_eq!(seen[0].path, "/api/permissions/perm-9/decision");
        let body: serde_json::Value = serde_json::from_str(&seen[0].body).unwrap();
        assert_eq!(body["approved"], true);
        assert_eq!(body["always_allow"], true);
        assert_eq!(seen[0].header("authorization").as_deref(), Some("Bearer tok"));
    }

    #[tokio::test]
    async fn a_remote_run_streams_events_and_reports_its_result() {
        let permission = serde_json::to_string(&HarnessEvent::PermissionRequested {
            perm_id: "p-1".into(),
            session_id: "s-1".into(),
            tool: "bash".into(),
            description: "run".into(),
            args: serde_json::json!({}),
            subagent_id: None,
            subagent_role: None,
        })
        .unwrap();
        let delta =
            serde_json::to_string(&HarnessEvent::MessageDelta { delta: "日本語".into() }).unwrap();
        let finished = serde_json::json!({
            "status": "completed",
            "final_answer": "完了",
            "updated_messages": [ChatMessage::user("hi")],
        })
        .to_string();

        let (base, handle) = spawn_scripted(2, move |req| {
            match (req.method.as_str(), req.path.as_str()) {
                ("POST", "/api/server/runs") => {
                    http_json("200 OK", r#"{"missing_roots":["C:/gone"]}"#)
                }
                ("GET", "/api/server/runs/run-1/events") => {
                    // Split the delta line in the middle of a multi-byte
                    // character: the old per-chunk lossy decode turned it into
                    // U+FFFD.
                    let bytes = format!("data: {}\n\n", delta).into_bytes();
                    let split = bytes.iter().position(|b| *b >= 0x80).unwrap() + 1;
                    Reply::Chunked(vec![
                        (Duration::ZERO, format!("data: {}\n\n", permission).into_bytes()),
                        // Pauses after the prompt are what let the test observe
                        // the live permission route before the run ends.
                        (Duration::from_millis(200), bytes[..split].to_vec()),
                        (Duration::from_millis(200), bytes[split..].to_vec()),
                        (
                            Duration::from_millis(200),
                            format!("event: run_finished\ndata: {}\n\n", finished).into_bytes(),
                        ),
                    ])
                }
                other => panic!("unexpected request {other:?}"),
            }
        })
        .await;

        let state = AppState::new(HarnessConfig::default());
        let (event_tx, mut event_rx) = mpsc::channel(32);
        let run = tokio::spawn({
            let srv = server(&base, "tok");
            let state = state.clone();
            async move { run_against(&srv, Some(state), event_tx).await }
        });

        let (mut got_warning, mut got_permission, mut got_delta) = (false, false, false);
        while let Some(evt) = event_rx.recv().await {
            match evt {
                HarnessEvent::Warning { message } => {
                    assert!(message.contains("C:/gone"), "{message}");
                    got_warning = true;
                }
                HarnessEvent::PermissionRequested { perm_id, .. } => {
                    assert_eq!(perm_id, "p-1");
                    // The route must exist while the prompt can still be answered...
                    assert_eq!(
                        state.remote_perm_routes.read().await.get("p-1").map(String::as_str),
                        Some("srv-remote")
                    );
                    got_permission = true;
                }
                HarnessEvent::MessageDelta { delta } => {
                    assert_eq!(delta, "日本語");
                    got_delta = true;
                }
                _ => {}
            }
        }
        let (answer, messages) = run.await.unwrap().unwrap();
        assert_eq!(answer, "完了");
        assert_eq!(messages.len(), 1);
        assert!(got_warning && got_permission && got_delta);
        // ...and be gone once the run is over, even though nobody answered it.
        assert!(state.remote_perm_routes.read().await.is_empty());
        let seen = served(handle).await;
        assert_eq!(seen.len(), 2, "start + events only: {seen:?}");
    }

    #[tokio::test]
    async fn a_remote_run_error_status_is_an_error_locally() {
        let finished = r#"event: run_finished
data: {"status":"error","error":"boom"}

"#;
        let (base, handle) = spawn_scripted(2, move |req| match req.path.as_str() {
            "/api/server/runs" => http_json("200 OK", "{}"),
            _ => http_sse(finished),
        })
        .await;
        let (tx, _rx) = mpsc::channel(8);
        let err = run_against(&server(&base, ""), None, tx).await.unwrap_err();
        assert_eq!(err, "boom");
        let seen = served(handle).await;
        assert_eq!(seen.len(), 2, "a finished run must not be stopped: {seen:?}");
    }

    #[tokio::test]
    async fn a_dead_event_stream_stops_the_remote_run_instead_of_leaking_it() {
        let delta = serde_json::to_string(&HarnessEvent::MessageDelta { delta: "partial".into() }).unwrap();
        let body = format!("data: {}\n\n", delta);
        let (base, handle) = spawn_scripted(3, move |req| match req.path.as_str() {
            "/api/server/runs" => http_json("200 OK", "{}"),
            p if p.ends_with("/events") => http_sse(&body),
            _ => http_json("200 OK", "{}"),
        })
        .await;
        let (tx, _rx) = mpsc::channel(8);
        let err = run_against(&server(&base, ""), None, tx).await.unwrap_err();
        assert!(err.contains("before completion"), "{err}");
        let seen = served(handle).await;
        assert_eq!(seen.len(), 3, "{seen:?}");
        assert_eq!(seen[2].path, "/api/server/runs/run-1/stop");
    }

    #[tokio::test]
    async fn an_unattachable_event_stream_stops_the_remote_run() {
        let (base, handle) = spawn_scripted(3, |req| match req.path.as_str() {
            "/api/server/runs" => http_json("200 OK", "{}"),
            p if p.ends_with("/events") => http_json("500 Internal Server Error", "no stream"),
            _ => http_json("200 OK", "{}"),
        })
        .await;
        let (tx, _rx) = mpsc::channel(8);
        let err = run_against(&server(&base, ""), None, tx).await.unwrap_err();
        assert!(err.contains("event stream error"), "{err}");
        let seen = served(handle).await;
        assert_eq!(seen.len(), 3, "{seen:?}");
        assert_eq!(seen[2].path, "/api/server/runs/run-1/stop");
    }

    #[tokio::test]
    async fn an_unreadable_terminal_frame_is_reported_and_the_run_is_stopped() {
        let body = "event: run_finished\ndata: not-json\n\n";
        let (base, handle) = spawn_scripted(3, move |req| match req.path.as_str() {
            "/api/server/runs" => http_json("200 OK", "{}"),
            p if p.ends_with("/events") => http_sse(body),
            _ => http_json("200 OK", "{}"),
        })
        .await;
        let (tx, _rx) = mpsc::channel(8);
        let err = run_against(&server(&base, ""), None, tx).await.unwrap_err();
        assert!(err.contains("unreadable event"), "{err}");
        let seen = served(handle).await;
        assert_eq!(seen.len(), 3, "{seen:?}");
        assert_eq!(seen[2].path, "/api/server/runs/run-1/stop");
    }
}
