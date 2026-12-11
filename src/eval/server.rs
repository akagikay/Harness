//! The minimal server bootstrap for an eval that has no running harness.
//!
//! The eval could have spawned `harness --port 0` as a child and parsed its
//! printed port, but the `harness` binary prints the address it was CONFIGURED
//! with, not the one an ephemeral bind actually got - and an eval that talks to
//! the wrong port is worse than one that fails. So the bootstrap is in-process:
//! bind `127.0.0.1:0`, read the port back from the listener, serve the same
//! router the server serves, and abort the task on drop.
//!
//! Loopback + ephemeral port is also what keeps the credentials sane: the
//! security middleware resolves a credential-less loopback caller as
//! `LocalTrusted`, so the eval needs neither a token nor an account, and
//! nothing is reachable from off the machine.
//!
//! Every wait here is bounded and names what it waited for (the H1 lesson):
//! binding can succeed while the accept loop is not yet scheduled, so readiness
//! is a poll with a deadline and a message, not a sleep and a hope.

use std::net::SocketAddr;
use std::time::Duration;

use tokio::task::JoinHandle;

use crate::api::HarnessClient;
use crate::config::{HarnessConfig, Project};
use crate::state::AppState;

/// The project every eval session belongs to. Its path is repointed at the
/// attempt's sandbox before the session starts, so the agent works in a fresh
/// directory per attempt without the eval mutating the operator's projects.
pub const EVAL_PROJECT_ID: &str = "eval";

/// How long the readiness poll waits for the freshly spawned server.
pub const READY_TIMEOUT: Duration = Duration::from_secs(10);

/// The config an eval run boots: the operator's harness, with mock mode forced
/// on request, and one extra project whose path the runner moves per attempt.
pub fn eval_config(mock: bool) -> HarnessConfig {
    let mut config = HarnessConfig::default();
    if mock {
        config.mock_mode = true;
    }
    let project_path = config.sandbox_root.clone();
    config.projects.push(Project {
        id: EVAL_PROJECT_ID.to_string(),
        name: "harness-eval".to_string(),
        path: project_path,
        icon: "\u{1F9EA}".to_string(),
        created_at: super::now_rfc3339(),
        is_active: true,
        defaults: Default::default(),
        extra_paths: Vec::new(),
    });
    // `start_conversation` sends only the task, so the session's project (and
    // therefore its sandbox) comes from the active id.
    config.active_project_id = EVAL_PROJECT_ID.to_string();
    config
}

/// Point the eval project at one attempt's sandbox.
///
/// The session's sandbox is resolved from the project path on every tool call,
/// which is why this is a config write rather than a session field: the same
/// session keeps working in the directory the runner moved it to.
pub async fn point_project_at(state: &AppState, dir: &std::path::Path) {
    let mut config = state.config.write().await;
    if let Some(project) = config.projects.iter_mut().find(|p| p.id == EVAL_PROJECT_ID) {
        project.path = dir.to_path_buf();
    }
    config.active_project_id = EVAL_PROJECT_ID.to_string();
}

/// A running in-process harness server.
pub struct EvalServer {
    pub base_url: String,
    pub addr: SocketAddr,
    pub state: AppState,
    handle: JoinHandle<()>,
}

impl EvalServer {
    /// Bind an ephemeral loopback port, serve the full router, and wait until
    /// it answers. The returned server is aborted when dropped.
    pub async fn start(config: HarnessConfig) -> Result<Self, String> {
        let state = AppState::new(config);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("cannot bind the eval server on 127.0.0.1:0: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("cannot read the eval server's bound address: {e}"))?;
        let router = crate::web::build_router(state.clone());
        let handle = tokio::spawn(async move {
            // The listener is already bound, so this only fails if the runtime
            // is shutting down; the readiness poll is what reports that.
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        let base_url = format!("http://{addr}");
        wait_until_ready(&base_url, READY_TIMEOUT).await?;
        Ok(Self {
            base_url,
            addr,
            state,
            handle,
        })
    }

    /// Stop accepting. Idempotent, and also what `Drop` does.
    pub fn abort(&self) {
        self.handle.abort();
    }
}

impl Drop for EvalServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// Poll `GET /api/sessions` until it answers or the deadline passes.
///
/// The message names the URL, the endpoint and the timeout: "server did not
/// start" is unactionable, and the H1 lesson is that every wait says what it
/// waited for and for how long.
async fn wait_until_ready(base_url: &str, timeout: Duration) -> Result<(), String> {
    let client = HarnessClient::new(base_url)
        .map_err(|e| format!("cannot build a client for the eval server at {base_url}: {e}"))?;
    let started = std::time::Instant::now();
    let mut last_error = String::new();
    while started.elapsed() < timeout {
        match client.list_sessions().await {
            Ok(_) => return Ok(()),
            Err(e) => last_error = e.to_string(),
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Err(format!(
        "waited {}s for the in-process eval server at {base_url} to answer GET /api/sessions; last error: {}",
        timeout.as_secs(),
        if last_error.is_empty() { "none" } else { &last_error }
    ))
}
