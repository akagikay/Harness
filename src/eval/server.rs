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
//!
//! The config is the operator's harness, not this process's defaults: when the
//! server's database exists its persisted config row is merged exactly the way
//! `AppState::with_db` merges it at server startup, because an eval that
//! measures `HarnessConfig::default()` measures a harness nobody runs.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::task::JoinHandle;

use crate::api::HarnessClient;
use crate::config::{HarnessConfig, Project};
use crate::db::HarnessDb;
use crate::state::AppState;

/// The project every eval session belongs to. Its path is repointed at the
/// attempt's sandbox before the session starts, so the agent works in a fresh
/// directory per attempt without the eval mutating the operator's projects.
pub const EVAL_PROJECT_ID: &str = "eval";

/// How long the readiness poll waits for the freshly spawned server.
pub const READY_TIMEOUT: Duration = Duration::from_secs(10);

/// The database file name the server appends to its sandbox root.
const DB_FILE: &str = "harness.db";

/// The database the operator's server would open by default.
///
/// Same order as `main.rs`: `HARNESS_DB_PATH`, then the config's own
/// `db_path`, then `<sandbox_root>/harness.db` (and the default sandbox root is
/// the current directory). `--db` on the eval overrides all of it.
pub fn default_db_path() -> PathBuf {
    if let Ok(raw) = std::env::var("HARNESS_DB_PATH") {
        if !raw.trim().is_empty() {
            return PathBuf::from(raw);
        }
    }
    let default = HarnessConfig::default();
    default
        .db_path
        .clone()
        .unwrap_or_else(|| default.sandbox_root.join(DB_FILE))
}

/// The config an eval boots: the operator's persisted harness when a database
/// exists, with mock mode forced on request and the eval's own project added.
///
/// `project_root` is what `sandbox_root` becomes (skills are discovered under
/// it). It is pinned AFTER the persisted merge, so the manifest's identity is
/// the project the operator named, never the directory the command happened to
/// run from. A missing database is the only case that falls back to defaults.
pub fn eval_config(
    mock: bool,
    project_root: &Path,
    db: Option<&Path>,
) -> Result<HarnessConfig, String> {
    let mut config = HarnessConfig::default();
    if let Some(path) = db {
        if path.is_file() {
            config = load_persisted(config, path)?;
        }
    }
    config.sandbox_root = project_root.to_path_buf();
    if mock {
        config.mock_mode = true;
    }
    let project_path = config.sandbox_root.clone();
    // The persisted row may carry a project with the eval's id (it should not,
    // the id is the eval's), but two projects with one id would make the active
    // one ambiguous.
    config.projects.retain(|p| p.id != EVAL_PROJECT_ID);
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
    Ok(config)
}

/// Merge the persisted config row the way `AppState::with_db` does at startup.
///
/// Only the config merge is repeated here, not the rest of `with_db` (session
/// recovery, conversation hydration): an eval must not touch the operator's
/// live sessions just to read their settings. The incoming (CLI/env) values
/// still win where they were explicitly set, exactly as they do for the server.
fn load_persisted(base: HarnessConfig, db_path: &Path) -> Result<HarnessConfig, String> {
    let db = HarnessDb::open(db_path).map_err(|e| {
        format!(
            "cannot open the harness database {}: {e} (pass --db <path>, or remove the file to measure defaults)",
            db_path.display()
        )
    })?;
    match db.load_config() {
        Ok(Some(mut saved)) => {
            saved.host = base.host.clone();
            saved.port = base.port;
            saved.db_path = base.db_path.clone();
            saved.apply_operator_overrides(&base, &HarnessConfig::default());
            Ok(saved)
        }
        // No stored row: the server would seed one from these same defaults,
        // but the eval has no business writing to the operator's database.
        Ok(None) => Ok(base),
        Err(e) => {
            // Like the server: keep the unreadable row and measure the
            // in-memory fallback rather than overwriting someone's config.
            eprintln!(
                "[harness-eval] stored config is unreadable ({e}); measuring CLI/env defaults in memory"
            );
            Ok(base)
        }
    }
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
        if let Err(e) = wait_until_ready(&base_url, READY_TIMEOUT).await {
            // The accept loop would otherwise outlive this failed bootstrap
            // (dropping a JoinHandle detaches, it does not abort).
            handle.abort();
            return Err(e);
        }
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
pub(crate) async fn wait_until_ready(base_url: &str, timeout: Duration) -> Result<(), String> {
    let client = HarnessClient::new(base_url)
        .map_err(|e| format!("cannot build a client for the eval server at {base_url}: {e}"))?;
    let started = std::time::Instant::now();
    let mut last_error = String::new();
    while started.elapsed() < timeout {
        // Each call is raced against what is left of the readiness bound: the
        // client's own 120 s cap must not turn a 10 s wait into a 120 s one.
        let remaining = timeout.saturating_sub(started.elapsed());
        match tokio::time::timeout(remaining, client.list_sessions()).await {
            Ok(Ok(_)) => return Ok(()),
            Ok(Err(e)) => last_error = e.to_string(),
            Err(_) => {
                last_error = format!("no answer within the {}s readiness bound", timeout.as_secs())
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Err(format!(
        "waited {}s for the in-process eval server at {base_url} to answer GET /api/sessions; last error: {}",
        timeout.as_secs(),
        if last_error.is_empty() { "none" } else { &last_error }
    ))
}
