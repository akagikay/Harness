use deepseek_harness_rs::config::HarnessConfig;
use deepseek_harness_rs::db::HarnessDb;
use deepseek_harness_rs::state::AppState;
use deepseek_harness_rs::web;
use std::net::SocketAddr;
use std::path::PathBuf;
use sysinfo::{Pid, System};

/// Validate an `owner/repo` shape before it is used to build a GitHub API URL.
///
/// `HARNESS_UPDATE_REPO` is read verbatim from the environment and persisted, so
/// anyone who can set an env var or write the `app_config` row chose which
/// repository the harness installs its binary from - the release JSON supplies
/// the `browser_download_url`. The host is pinned to `api.github.com`, so this is
/// not a host pivot, but the repository must at least be well-formed
/// (round-11 updater P2-7).
fn is_valid_repo_slug(slug: &str) -> bool {
    let s = slug.trim();
    if s.is_empty() || s.starts_with('/') || s.ends_with('/') || s.contains("//") {
        return false;
    }
    let mut parts = s.splitn(2, '/');
    let owner = parts.next().unwrap_or("");
    let repo = parts.next().unwrap_or("");
    if owner.is_empty() || repo.is_empty() {
        return false;
    }
    // GitHub owner names: alphanumerics and single hyphens.
    let owner_ok = !owner.starts_with('-')
        && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    // Repo names additionally allow `_` and `.`.
    let repo_ok = !repo.starts_with('-')
        && !repo.starts_with('.')
        && repo
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
    owner_ok && repo_ok
}

/// The repo the updater should use for a raw `HARNESS_UPDATE_REPO` value.
///
/// Unset and blank mean "the built-in default": an empty environment variable
/// is not a repository. A valid slug is trimmed - [`is_valid_repo_slug`]
/// tolerates surrounding whitespace, but the value is persisted and
/// interpolated into a GitHub URL, where a space is a 404. Anything else is
/// returned as the error payload so the caller can name it.
fn update_repo_from_env(raw: Option<&str>, fallback: &str) -> Result<String, String> {
    match raw.map(str::trim) {
        None | Some("") => Ok(fallback.to_string()),
        Some(slug) if is_valid_repo_slug(slug) => Ok(slug.to_string()),
        Some(slug) => Err(slug.to_string()),
    }
}

/// The `SocketAddr` to bind from `--host`/`--port` (or their env twins).
///
/// `SocketAddr`'s parser needs an IPv6 literal in brackets and knows nothing
/// about names, while the rest of the harness accepts `localhost` and a bare
/// `::1` as loopback binds (`web::security::is_loopback_bind`). Resolve the
/// name here, once, instead of refusing an address the security check trusts.
async fn resolve_bind_addr(host: &str, port: u16) -> Result<SocketAddr, String> {
    let host = host.trim();
    let literal = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    if let Ok(addr) = literal.parse::<SocketAddr>() {
        return Ok(addr);
    }
    tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("cannot resolve the bind address '{host}:{port}': {e}"))?
        .next()
        .ok_or_else(|| format!("the bind address '{host}:{port}' resolved to nothing"))
}

/// The address the banner and the tray are pointed at: the port the OS
/// actually bound when `--port 0` asked for an ephemeral one.
fn advertised_addr(requested: SocketAddr, bound: Option<SocketAddr>) -> SocketAddr {
    bound.filter(|b| b.port() != 0).unwrap_or(requested)
}

/// The directory crash dumps are written to.
///
/// The database the process will actually open decides it - `HARNESS_DB_PATH`,
/// then `--db <path>`, then the config's own `db_path`, then the sandbox root -
/// because a dump describes a database and belongs beside it. An operator
/// running `--db D:\harness\harness.db` should find `D:\harness\debug_*.txt`,
/// not a file in the sandbox they may never look in.
///
/// The parent directory is created if it does not exist: the crash hook runs
/// before anything else has a reason to make it.
fn crash_dump_dir(args: &[String], config: &HarnessConfig) -> PathBuf {
    let env_db = std::env::var("HARNESS_DB_PATH").ok();
    let dir = resolve_crash_dump_dir(args, config, env_db.as_deref());
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// The pure half of [`crash_dump_dir`], so the precedence is testable without
/// mutating the process environment.
///
/// The order mirrors how `main` really picks the database: `HARNESS_DB_PATH` is
/// applied after the flags, so it wins over `--db`; then `--db` over the
/// config's own path; then the sandbox root. A `--db` whose next token is
/// another flag has no value and is not a path.
fn resolve_crash_dump_dir(
    args: &[String],
    config: &HarnessConfig,
    env_db: Option<&str>,
) -> PathBuf {
    let flag_db = args
        .iter()
        .position(|a| a == "--db")
        .and_then(|i| args.get(i + 1))
        .filter(|v| !v.starts_with('-'))
        .map(PathBuf::from);
    let env_db = env_db
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let dir = env_db
        .or(flag_db)
        .or_else(|| config.db_path.clone())
        .unwrap_or_else(|| config.sandbox_root.clone());
    match dir.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        // A bare file name means the current directory, not an empty path.
        Some(_) => PathBuf::from("."),
        None => dir,
    }
}

// ---------------------------------------------------------------------------
// `harness run`: one prompt, one process, one JSON line
// ---------------------------------------------------------------------------
//
// The headless one-shot a benchmark adapter drives. It is a subcommand of this
// binary rather than a new one so it shares the exact machinery the operator's
// harness has: the same router, the same state, the same client.
//
// What it deliberately does NOT do, and why:
// - No tray and no window (`--no-tray` semantics, without needing the flag):
//   the tray is a desktop affordance and a benchmark has no desktop.
// - No auto-update: the updater would check - and could install - a new binary
//   in the middle of a scored run. Both toggles are forced off and the update
//   task is never spawned.
// - No startup banner and no {"port": N} handshake: stdout carries exactly ONE
//   line, the final JSON report, so a parser never has to skip a banner.
// - No automation scheduler and no boot recovery: those belong to a long-lived
//   server, and a one-shot that recovered someone else's interrupted sessions
//   would be doing work it was not asked for.
// - No `relocate_default_project_into_sandbox`: that seeds a `Project/` folder
//   into the workspace, and the workspace here is the task repo whose diff the
//   verifier scores.
//
// Every wait, and what bounds it:
// - bind: one ephemeral loopback bind. Port 0 cannot collide, so the 30s
//   relaunch retry of the server path does not apply here.
// - HTTP: the harness client's own 120s timeout per request.
// - model retries: the engine's MAX_MODEL_RETRIES with its capped backoff.
// - tools: 30-1800s per the tool contracts.
// - permissions: the 120s prompt timeout. A one-shot running `--permissions
//   safe` therefore fails a turn that asks, rather than waiting forever.
//   `--permissions autonomous` is the explicit opt-out: it rules the builtin
//   shell/network tools to Allow (never over a Deny) so a headless bash call
//   does not sit in that timeout with nobody to answer it.
// - the whole task: the per-task deadline (default 1800s). It is the only cap
//   that also stops a slow-trickle stream that never fails, which is why the
//   poll loop checks the clock instead of trusting the session status.
mod oneshot {
    use deepseek_harness_rs::api::HarnessClient;
    use deepseek_harness_rs::config::{
        HarnessConfig, PermissionLevel, PermissionMode, Project, ProjectDefaults,
    };
    use deepseek_harness_rs::db::HarnessDb;
    use deepseek_harness_rs::state::AppState;
    use deepseek_harness_rs::web;
    use futures_util::StreamExt;
    use std::io::{Read, Write};
    use std::net::SocketAddr;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use tokio::sync::Mutex;

    /// The per-task deadline when the caller names none: 30 minutes. A real
    /// task may legitimately run long; a stream that trickles forever may not
    /// run at all, and this is the number that separates the two.
    const DEFAULT_DEADLINE_SECS: u64 = 1800;

    /// How often the session status is asked. Small enough that a fast turn is
    /// not held back, large enough that a long turn is not a busy loop.
    const POLL_INTERVAL: Duration = Duration::from_millis(250);

    /// How long the event stream may still deliver a terminal event after the
    /// poll loop has seen the session go terminal. The fatal `Error` is
    /// broadcast AFTER the status flip, so without this the stream could be
    /// stopped a heartbeat before the one event that says why the turn failed.
    const EVENT_GRACE: Duration = Duration::from_secs(2);

    const USAGE: &str = "\
harness run --prompt-file <PATH|-> [--project <DIR>] [--permissions <read_only|safe|autonomous>]
            [--model <NAME>] [--db <PATH>] [--deadline-secs <SECONDS>]

  Runs ONE prompt to completion headless, in this process, and prints exactly
  one JSON line on stdout. The model endpoint comes from MODEL_API_BASE,
  MODEL_API_KEY and MODEL_NAME. `safe` is the default; `autonomous` rules the
  builtin shell/network tools to Allow (never over a Deny) for a hands-free run.
  Exit codes: 0 for a completed turn with a non-empty answer, 3 for a failed
  turn, 4 for the deadline, 2 for bad usage.";

    struct RunOptions {
        prompt_file: String,
        project: PathBuf,
        permissions: PermissionMode,
        model: Option<String>,
        db: PathBuf,
        deadline: Duration,
    }

    /// Harness state for one run, kept OUT of the workspace on purpose: the
    /// session record, its event log and the crash dumps all live beside this
    /// database, and a database inside the task repo would land in the diff the
    /// verifier scores. Per process, so two runs never share a SQLite writer.
    fn default_db_path() -> PathBuf {
        std::env::temp_dir()
            .join("harness-oneshot")
            .join(format!("run-{}", std::process::id()))
            .join("harness.db")
    }

    fn parse_args(args: &[String]) -> Result<RunOptions, String> {
        let mut prompt_file: Option<String> = None;
        let mut project = std::env::current_dir()
            .map_err(|e| format!("cannot resolve the current directory: {e}"))?;
        // Safe by default: the flag may narrow it, never widen it silently.
        let mut permissions = PermissionMode::Safe;
        let mut model: Option<String> = None;
        let mut db: Option<PathBuf> = None;
        let mut deadline = Duration::from_secs(DEFAULT_DEADLINE_SECS);

        let mut i = 0;
        while i < args.len() {
            let flag = args[i].as_str();
            match flag {
                "--prompt-file" | "--project" | "--permissions" | "--model" | "--db"
                | "--deadline-secs" => {}
                other => return Err(format!("unknown argument '{other}' for `harness run`")),
            }
            let value = match args.get(i + 1) {
                Some(v) => v.clone(),
                None => return Err(format!("'{flag}' needs a value")),
            };
            match flag {
                "--prompt-file" => prompt_file = Some(value),
                "--project" => project = PathBuf::from(value),
                "--permissions" => {
                    permissions = match value.as_str() {
                        "read_only" => PermissionMode::ReadOnly,
                        "safe" => PermissionMode::Safe,
                        "autonomous" => PermissionMode::Autonomous,
                        other => {
                            return Err(format!(
                                "unknown --permissions '{other}': expected read_only, safe or autonomous"
                            ))
                        }
                    };
                }
                "--model" => model = Some(value).filter(|m| !m.trim().is_empty()),
                "--db" => db = Some(PathBuf::from(value)),
                "--deadline-secs" => {
                    let secs = value.parse::<u64>().map_err(|_| {
                        format!("invalid --deadline-secs '{value}': expected whole seconds")
                    })?;
                    // A deadline beyond this is indistinguishable from "no
                    // deadline", and `Instant + Duration` panics at the extreme,
                    // so clamp rather than accept a value that crashes.
                    const MAX_DEADLINE_SECS: u64 = 365 * 24 * 3600;
                    deadline = Duration::from_secs(secs.min(MAX_DEADLINE_SECS));
                }
                _ => unreachable!("the flag was checked above"),
            }
            i += 2;
        }

        let prompt_file = prompt_file
            .ok_or_else(|| "--prompt-file is required (use '-' for stdin)".to_string())?;
        Ok(RunOptions {
            prompt_file,
            project,
            permissions,
            model,
            db: db.unwrap_or_else(default_db_path),
            deadline,
        })
    }

    /// Read the prompt: a file, or stdin for `-`. Synchronous stdin is fine -
    /// the one-shot has nothing else to do until the prompt arrives.
    fn read_prompt(path: &str) -> Result<String, String> {
        if path == "-" {
            let mut text = String::new();
            std::io::stdin()
                .read_to_string(&mut text)
                .map_err(|e| format!("cannot read the prompt from stdin: {e}"))?;
            Ok(text)
        } else {
            std::fs::read_to_string(path).map_err(|e| format!("cannot read --prompt-file '{path}': {e}"))
        }
    }

    pub async fn run(args: &[String]) -> i32 {
        if args.iter().any(|a| a == "--help" || a == "-h") {
            println!("{USAGE}");
            return 0;
        }
        let opts = match parse_args(args) {
            Ok(o) => o,
            Err(e) => {
                eprintln!("[harness run] {e}");
                eprintln!("{USAGE}");
                return 2;
            }
        };
        let prompt = match read_prompt(&opts.prompt_file) {
            Ok(p) if !p.trim().is_empty() => p,
            Ok(_) => {
                eprintln!("[harness run] the prompt is empty; nothing to run");
                return 2;
            }
            Err(e) => {
                eprintln!("[harness run] {e}");
                return 2;
            }
        };

        // The crash hook follows the database, never the workspace. An
        // operator who names the task repo as --project must not find
        // debug_*.txt inside it after a crash (the work order's rule).
        let crash_dir = opts
            .db
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| opts.db.clone());
        let _ = deepseek_harness_rs::crash_report::install(&crash_dir);

        let report = execute(&opts, &prompt).await;
        let line = serde_json::to_string(&report.to_json()).unwrap_or_else(|_| "{}".to_string());
        // Exactly one stdout line: no banner, no port handshake, nothing else.
        println!("{line}");
        let _ = std::io::stdout().flush();
        report.exit_code
    }

    /// Apply the `--permissions` choice to a config.
    ///
    /// `PermissionMode::Autonomous` alone is not enough to make a run
    /// hands-free: for a tool whose declared tier is `ShellOrNetwork`,
    /// `policy_for_contract` falls back to the tier and answers `Ask` even
    /// when `bash_policy` is `Allow` (config.rs). With no human attached that
    /// `Ask` is the 120s permission timeout, and the turn dies. The config's
    /// own `rules` map is consulted BEFORE the mode, so `autonomous` - an
    /// explicit operator choice - rules the four builtin shell/network tools
    /// to `Allow`. A `Deny` rule is left alone: autonomous answers "nobody is
    /// here to answer", it does not overrule a deliberate refusal, and other
    /// (HighRisk MCP/custom) tools keep the mode's fail-closed fallback.
    /// `safe` and `read_only` leave everything exactly as configured.
    fn apply_permission_mode(conf: &mut HarnessConfig, mode: PermissionMode) {
        conf.permissions.mode = mode;
        if mode == PermissionMode::Autonomous {
            for tool in ["bash", "web_search", "web_fetch", "browser_ui"] {
                let rule = conf
                    .permissions
                    .rules
                    .entry(tool.to_string())
                    .or_insert(PermissionLevel::Allow);
                if *rule == PermissionLevel::Ask {
                    *rule = PermissionLevel::Allow;
                }
            }
        }
    }

    /// The one project a one-shot runs in: the directory named by `--project`.
    fn oneshot_project(path: &Path) -> Project {
        Project {
            id: "project".to_string(),
            name: path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "Project".to_string()),
            path: path.to_path_buf(),
            icon: "\u{1F4C1}".to_string(),
            created_at: chrono::Local::now().to_rfc3339(),
            is_active: true,
            defaults: ProjectDefaults::default(),
            extra_paths: Vec::new(),
        }
    }

    /// Re-assert every choice a one-shot makes for itself, after `with_db` has
    /// possibly replaced the config with a stored one from a reused `--db`.
    ///
    /// `with_db` restores host/port/db_path and the operator-override fields,
    /// but the project list and the automation/update switches are not among
    /// them: without this a saved `active_project_id` would send the run to a
    /// directory the operator did not name, and a saved `auto_continue` would
    /// start a second turn the deadline does not cover.
    fn pin_oneshot_config(conf: &mut HarnessConfig, project: &Project, mode: PermissionMode) {
        apply_permission_mode(conf, mode);
        conf.auto_continue.enabled = false;
        conf.auto_update_check = false;
        conf.auto_update_apply = false;
        conf.sandbox_root = project.path.clone();
        conf.projects = vec![project.clone()];
        conf.active_project_id = project.id.clone();
    }

    async fn execute(opts: &RunOptions, prompt: &str) -> RunReport {
        let started = Instant::now();
        let mut report = RunReport::default();

        let mut config = HarnessConfig::default();
        config.host = "127.0.0.1".to_string();
        config.port = 0; // an ephemeral loopback port: no --port to collide with
        config.sandbox_root = opts.project.clone();
        // One project, the directory the operator named. The default config
        // seeds `Project/` beside the executable; replacing it is what keeps
        // the run out of the build tree AND out of the task repo's parent.
        let project = oneshot_project(&opts.project);
        config.projects = vec![project.clone()];
        config.active_project_id = project.id.clone();
        config.db_path = Some(opts.db.clone());
        apply_permission_mode(&mut config, opts.permissions);
        // A one-shot runs one turn: retrying a failed turn is the adapter's
        // decision, not a background surprise that outlives the deadline.
        config.auto_continue.enabled = false;
        // Forced off: an update check is a network call and an install is a
        // binary swap - neither belongs inside a scored run.
        config.auto_update_check = false;
        config.auto_update_apply = false;
        if let Some(model) = &opts.model {
            config.model = model.clone();
        }

        if let Err(e) = std::fs::create_dir_all(&opts.project) {
            eprintln!(
                "[harness run] cannot create the project directory '{}': {e}",
                opts.project.display()
            );
            return report.finish("error", 3, started);
        }

        let db = match HarnessDb::open(&opts.db) {
            Ok(db) => db,
            Err(e) => {
                eprintln!(
                    "[harness run] cannot open the database '{}': {e}",
                    opts.db.display()
                );
                return report.finish("error", 3, started);
            }
        };
        let state = AppState::with_db(config, db);
        // `with_db` may have loaded a stored config from a reused --db. The
        // flags the operator typed are explicit and not negotiable: a persisted
        // `yolo` must never widen a run that asked for `safe`, and a saved
        // project list must never move the run out of the directory it named.
        {
            let mut conf = state.config.write().await;
            pin_oneshot_config(&mut conf, &project, opts.permissions);
        }

        let router = web::build_router(state.clone());
        let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[harness run] cannot bind the loopback port: {e}");
                return report.finish("error", 3, started);
            }
        };
        let addr = match listener.local_addr() {
            Ok(a) => a,
            Err(e) => {
                eprintln!("[harness run] cannot read the bound address: {e}");
                return report.finish("error", 3, started);
            }
        };
        // The server is a task, never joined: the one-shot ends when its
        // session does, and the process exit stops the server.
        let _server = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let client = match HarnessClient::new(format!("http://127.0.0.1:{}", addr.port())) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[harness run] cannot build the harness client: {e}");
                return report.finish("error", 3, started);
            }
        };

        // The deadline starts with the task, not with process startup.
        let deadline = tokio::time::Instant::now() + opts.deadline;

        let created = match client.start_conversation(prompt).await {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[harness run] could not start the session: {e}");
                return report.finish("error", 3, started);
            }
        };
        let session_id = match created["session_id"].as_str() {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => {
                eprintln!("[harness run] the server created no session id: {created}");
                return report.finish("error", 3, started);
            }
        };
        report.session_id = session_id.clone();

        let outcome = drive_turn(&client, &session_id, deadline).await;
        if outcome.timed_out {
            eprintln!(
                "[harness run] deadline of {}s exceeded: session {session_id} was still '{}' and has been abandoned",
                opts.deadline.as_secs(),
                outcome.status
            );
            return report.finish("timeout", exit_code_for("timeout", ""), started);
        }
        let report = report.finish_turn(outcome, started);
        if let Some(why) =
            failure_reason(&report.status, &report.answer, report.last_error.as_deref())
        {
            eprintln!(
                "[harness run] session {session_id} ended as '{}'{why}",
                report.status
            );
        }
        report
    }

    /// One waited turn, before it is folded into the JSON report.
    struct TurnOutcome {
        status: String,
        timed_out: bool,
        answer: String,
        steps: usize,
        last_error: Option<String>,
        cost: serde_json::Value,
    }

    /// What the event stream knows that the polled status and the persisted
    /// history might not: the last fatal `Error` and a terminal
    /// `SessionCompleted` the poll loop raced past.
    #[derive(Default)]
    struct StreamTail {
        last_error: Option<String>,
        completed: Option<(String, usize)>,
    }

    /// Wait for one turn to end, keeping its event stream open in the
    /// background, and return everything the JSON report needs.
    ///
    /// The poll loop alone cannot see WHY a turn failed: `spawn_session_turn`
    /// broadcasts the terminal `Error` to the event stream after flipping the
    /// status, and never writes it to the history. So the stream runs beside
    /// the poll, gets a short grace once the status goes terminal (the Error is
    /// broadcast a heartbeat later), and is aborted before this returns - no
    /// stream outlives the turn, and none outlives the deadline.
    async fn drive_turn(
        client: &HarnessClient,
        session_id: &str,
        deadline: tokio::time::Instant,
    ) -> TurnOutcome {
        let tail = Arc::new(Mutex::new(StreamTail::default()));
        let mut events = tokio::spawn(follow_events(
            client.base_url().to_string(),
            session_id.to_string(),
            tail.clone(),
        ));

        let mut status = "running".to_string();
        let mut timed_out = false;
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                timed_out = true;
                break;
            }
            // The client's own request timeout is 120s, which can be longer
            // than the whole deadline: bound the poll by what is left of the
            // task, or a hung request outlives the cap the report promises.
            let remaining = deadline.saturating_duration_since(now);
            match tokio::time::timeout(remaining, client.list_sessions()).await {
                Ok(Ok(list)) => {
                    let found = list
                        .as_array()
                        .and_then(|arr| arr.iter().find(|s| s["id"].as_str() == Some(session_id)));
                    if let Some(session) = found {
                        status = session["status"].as_str().unwrap_or("running").to_string();
                        // The same definition of "active" the server uses for
                        // eviction: running and waiting are alive, everything
                        // else is terminal. One helper, so the eval driver and
                        // this one can never disagree again.
                        if !deepseek_harness_rs::state::is_session_status_active(&status) {
                            break;
                        }
                    }
                }
                // The server lives in this process, so a transport error above
                // is transient by construction; the deadline is what stops it.
                Ok(Err(_)) => {}
                Err(_) => {
                    timed_out = true;
                    break;
                }
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            tokio::time::sleep(POLL_INTERVAL.min(remaining)).await;
        }

        // Give the stream what is left of the deadline - capped at a short
        // grace - to deliver the terminal events, then stop it. `abort` is a
        // no-op when it already ended on its own.
        let grace = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .min(EVENT_GRACE);
        let _ = tokio::time::timeout(grace, &mut events).await;
        events.abort();

        if timed_out {
            // The deadline path used to return before reading the history or
            // the cost, and a server slow enough to blow the deadline must not
            // get two more requests on the way out.
            return TurnOutcome {
                status,
                timed_out,
                answer: String::new(),
                steps: 0,
                last_error: None,
                cost: serde_json::Value::Null,
            };
        }

        let (stream_error, stream_completed) = {
            let tail = tail.lock().await;
            (tail.last_error.clone(), tail.completed.clone())
        };
        let (mut answer, mut steps, history_error) = match client.history(session_id).await {
            Ok(history) => summarize_history(&history),
            Err(e) => {
                eprintln!("[harness run] could not read the session history: {e}");
                (String::new(), 0, None)
            }
        };
        // The stream is preferred over history: it replays history and then
        // delivers the live events, so its last Error is at least as new, and
        // it is the only source for a terminal Error history never stores.
        let last_error = stream_error.or(history_error);
        if let Some((stream_answer, stream_steps)) = stream_completed {
            if answer.trim().is_empty() {
                answer = stream_answer;
            }
            steps = steps.max(stream_steps);
        }
        let cost = client
            .session_cost(session_id)
            .await
            .unwrap_or(serde_json::Value::Null);
        TurnOutcome {
            status,
            timed_out,
            answer,
            steps,
            last_error,
            cost,
        }
    }

    /// Consume one session's SSE stream until the server closes it, keeping the
    /// terminal facts in `tail`.
    ///
    /// Deliberately not `HarnessClient::session_events_sse`: that buffers the
    /// whole response and rides the API client's 120s per-request timeout, while
    /// a real turn may stream for the whole deadline. This request has no total
    /// timeout because the caller aborts the task when the turn ends, and a
    /// failure here is never fatal - the poll loop and the history still decide
    /// the outcome, the stream only adds the reason.
    async fn follow_events(base: String, session_id: String, tail: Arc<Mutex<StreamTail>>) {
        let client = match reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()
        {
            Ok(client) => client,
            Err(_) => return,
        };
        let res = match client
            .get(format!("{base}/api/sessions/{session_id}/events"))
            .send()
            .await
        {
            Ok(res) if res.status().is_success() => res,
            Ok(res) => {
                eprintln!(
                    "[harness run] the session event stream answered {}; falling back to polling",
                    res.status()
                );
                return;
            }
            Err(e) => {
                eprintln!(
                    "[harness run] the session event stream is unavailable ({e}); falling back to polling"
                );
                return;
            }
        };
        let mut body = res.bytes_stream();
        let mut buffer: Vec<u8> = Vec::new();
        while let Some(chunk) = body.next().await {
            let Ok(chunk) = chunk else { return };
            buffer.extend_from_slice(&chunk);
            while let Some(end) = sse_frame_end(&buffer) {
                let frame: Vec<u8> = buffer.drain(..end).collect();
                let mut guard = tail.lock().await;
                apply_sse_frame(&frame, &mut guard);
            }
        }
        // A stream that closes right after its last data line still has that
        // line to say; a half-written frame simply fails to parse.
        if !buffer.is_empty() {
            let mut guard = tail.lock().await;
            apply_sse_frame(&buffer, &mut guard);
        }
    }

    /// The byte length of the first complete SSE frame in `buffer`, if any.
    ///
    /// A frame ends at a blank line, and SSE accepts `\n`, `\r\n` and `\r` as
    /// line endings (a proxy may rewrite what the server wrote). Scanning for a
    /// terminator followed by another finds the EARLIEST boundary; matching
    /// `\n\n` first would swallow a whole CRLF frame past a later mixed
    /// boundary and lose both events.
    fn sse_frame_end(buffer: &[u8]) -> Option<usize> {
        fn terminator_len(bytes: &[u8]) -> usize {
            if bytes.starts_with(b"\r\n") {
                2
            } else if matches!(bytes, [b'\n', ..] | [b'\r', ..]) {
                1
            } else {
                0
            }
        }
        let mut i = 0;
        while i < buffer.len() {
            let first = terminator_len(&buffer[i..]);
            if first > 0 {
                let after = i + first;
                let second = terminator_len(&buffer[after..]);
                if second > 0 {
                    return Some(after + second);
                }
            }
            i += 1;
        }
        None
    }

    /// Fold one raw SSE frame into the tail. Only `data:` lines matter; a
    /// comment (the keep-alive) or an unparseable payload is ignored.
    fn apply_sse_frame(frame: &[u8], tail: &mut StreamTail) {
        let text = String::from_utf8_lossy(frame);
        let mut data = String::new();
        for line in text.lines() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if let Some(rest) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
            }
        }
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&data) {
            apply_stream_event(&value, tail);
        }
    }

    /// Keep the last Error message and the terminal completion from one event.
    ///
    /// Replayed history is wrapped as `{"__replay": true, "event": ...}` by the
    /// stream handler, live events are the event itself - both shapes are read
    /// here so attaching mid-turn sees the same facts as attaching at the start.
    fn apply_stream_event(value: &serde_json::Value, tail: &mut StreamTail) {
        let event = if value["__replay"].as_bool().unwrap_or(false) {
            &value["event"]
        } else {
            value
        };
        match event["type"].as_str().unwrap_or_default() {
            "Error" => {
                if let Some(message) = event["data"]["message"].as_str() {
                    tail.last_error = Some(message.to_string());
                }
            }
            "SessionCompleted" => {
                let answer = event["data"]["final_answer"].as_str().unwrap_or_default();
                let steps = event["data"]["total_steps"].as_u64().unwrap_or(0) as usize;
                tail.completed = Some((answer.to_string(), steps));
            }
            _ => {}
        }
    }

    /// The adapter's contract, in one place: 0 only for a completed turn that
    /// actually answered, 4 for the deadline, 3 for every other terminal state
    /// (failed, panic, stopped, or "completed" with nothing said).
    fn exit_code_for(status: &str, answer: &str) -> i32 {
        match status {
            "timeout" => 4,
            "completed" if !answer.trim().is_empty() => 0,
            _ => 3,
        }
    }

    /// Why a turn that did not exit 0 ended, in words: the captured error when
    /// there is one, otherwise the fact that nothing was answered.
    fn failure_reason(status: &str, answer: &str, last_error: Option<&str>) -> Option<String> {
        if exit_code_for(status, answer) == 0 {
            return None;
        }
        Some(match last_error {
            Some(message) => format!(": {message}"),
            None if answer.trim().is_empty() => ": no final answer was produced".to_string(),
            None => String::new(),
        })
    }

    /// Read the last turn's terminal record out of the session history.
    ///
    /// `SessionCompleted` is the one event that carries the answer and the step
    /// count; `IterationStep` is the fallback for a turn that never completed,
    /// so a failed run still reports how far it got. The last `Error` is kept
    /// too: it is the only place a failed turn says WHY, and the exit code
    /// alone is not a reason in words.
    fn summarize_history(history: &serde_json::Value) -> (String, usize, Option<String>) {
        let mut answer = String::new();
        let mut steps = 0usize;
        let mut last_error = None;
        for evt in history.as_array().into_iter().flatten() {
            match evt["type"].as_str().unwrap_or_default() {
                "SessionCompleted" => {
                    let data = &evt["data"];
                    answer = data["final_answer"].as_str().unwrap_or_default().to_string();
                    steps = data["total_steps"].as_u64().unwrap_or(steps as u64) as usize;
                }
                "IterationStep" => {
                    steps = steps.max(evt["data"]["step"].as_u64().unwrap_or(0) as usize);
                }
                "Error" => {
                    if let Some(message) = evt["data"]["message"].as_str() {
                        last_error = Some(message.to_string());
                    }
                }
                _ => {}
            }
        }
        (answer, steps, last_error)
    }

    fn usize_field(v: &serde_json::Value, key: &str) -> usize {
        v[key].as_u64().unwrap_or(0) as usize
    }

    #[derive(Default)]
    struct RunReport {
        session_id: String,
        status: String,
        answer: String,
        steps: usize,
        duration_secs: f64,
        prompt_tokens: usize,
        completion_tokens: usize,
        total_tokens: usize,
        cached_tokens: usize,
        model_turns: usize,
        estimated_cost_usd: f64,
        /// The last fatal reason in words, or None when the turn gave none.
        last_error: Option<String>,
        exit_code: i32,
    }

    impl RunReport {
        fn finish(mut self, status: &str, code: i32, started: Instant) -> Self {
            self.status = status.to_string();
            self.exit_code = code;
            // Wall clock for the whole command, the same meaning for every
            // status: a consumer comparing it against its own timeout is
            // comparing like with like. Milliseconds are the resolution that
            // matters for a run; a raw f64 prints seventeen digits of noise.
            self.duration_secs = (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
            self
        }

        /// Fold one waited turn into the report: the answer, the step count,
        /// the usage the cost endpoint kept, and the reason the turn failed.
        fn finish_turn(mut self, outcome: TurnOutcome, started: Instant) -> Self {
            self.answer = outcome.answer;
            self.steps = outcome.steps;
            self.prompt_tokens = usize_field(&outcome.cost, "prompt_tokens");
            self.completion_tokens = usize_field(&outcome.cost, "completion_tokens");
            self.total_tokens = usize_field(&outcome.cost, "total_tokens");
            self.cached_tokens = usize_field(&outcome.cost, "cached_tokens");
            self.model_turns = usize_field(&outcome.cost, "model_turns");
            self.estimated_cost_usd = outcome.cost["estimated_cost_usd"].as_f64().unwrap_or(0.0);
            self.last_error = outcome.last_error;
            let code = exit_code_for(&outcome.status, &self.answer);
            self.finish(&outcome.status, code, started)
        }

        fn to_json(&self) -> serde_json::Value {
            serde_json::json!({
                "session_id": self.session_id,
                "status": self.status,
                "answer": self.answer,
                "steps": self.steps,
                "duration_secs": self.duration_secs,
                "tokens": {
                    "prompt_tokens": self.prompt_tokens,
                    "completion_tokens": self.completion_tokens,
                    "total_tokens": self.total_tokens,
                    "cached_tokens": self.cached_tokens,
                    "model_turns": self.model_turns,
                    "estimated_cost_usd": self.estimated_cost_usd,
                },
                "last_error": self.last_error,
                "exit_code": self.exit_code,
            })
        }
    }

    #[cfg(test)]
    mod run_tests {
        use super::*;

        #[test]
        fn the_exit_code_contract_is_exact() {
            assert_eq!(exit_code_for("completed", "done"), 0);
            // "completed" alone is not enough: an empty answer is a failure.
            assert_eq!(exit_code_for("completed", ""), 3);
            assert_eq!(exit_code_for("completed", "   \n"), 3);
            assert_eq!(exit_code_for("failed", ""), 3);
            assert_eq!(exit_code_for("panic", ""), 3);
            assert_eq!(exit_code_for("stopped", "partial"), 3);
            assert_eq!(exit_code_for("idle", ""), 3);
            assert_eq!(exit_code_for("timeout", ""), 4);
        }

        #[test]
        fn the_history_summary_reads_the_terminal_event() {
            let history = serde_json::json!([
                {"type": "SessionStarted", "data": {"session_id": "s", "task": "t"}},
                {"type": "IterationStep", "data": {"step": 1, "max_steps": 0}},
                {"type": "MessageDelta", "data": {"delta": "hel"}},
                {"type": "IterationStep", "data": {"step": 2, "max_steps": 0}},
                {"type": "SessionCompleted", "data": {
                    "session_id": "s", "final_answer": "hello", "total_steps": 2, "duration_secs": 1.25
                }}
            ]);
            let (answer, steps, last_error) = summarize_history(&history);
            assert_eq!(answer, "hello");
            assert_eq!(steps, 2);
            assert!(last_error.is_none());
        }

        #[test]
        fn a_failed_history_still_reports_its_steps() {
            let history = serde_json::json!([
                {"type": "IterationStep", "data": {"step": 3, "max_steps": 0}},
                {"type": "Error", "data": {"message": "boom", "fatal": true}}
            ]);
            let (answer, steps, last_error) = summarize_history(&history);
            assert!(answer.is_empty());
            assert_eq!(steps, 3);
            assert_eq!(last_error.as_deref(), Some("boom"));
        }

        #[test]
        fn the_json_report_has_the_adapter_shape() {
            let report = RunReport {
                session_id: "ses_1".into(),
                status: "completed".into(),
                answer: "the answer".into(),
                steps: 4,
                duration_secs: 2.5,
                prompt_tokens: 10,
                completion_tokens: 5,
                total_tokens: 15,
                cached_tokens: 2,
                model_turns: 3,
                estimated_cost_usd: 0.001,
                last_error: Some("the provider refused".into()),
                exit_code: 0,
            };
            let v = report.to_json();
            assert_eq!(v["session_id"], "ses_1");
            assert_eq!(v["status"], "completed");
            assert_eq!(v["answer"], "the answer");
            assert_eq!(v["steps"], 4);
            assert_eq!(v["duration_secs"], 2.5);
            assert_eq!(v["tokens"]["prompt_tokens"], 10);
            assert_eq!(v["tokens"]["completion_tokens"], 5);
            assert_eq!(v["tokens"]["total_tokens"], 15);
            assert_eq!(v["tokens"]["cached_tokens"], 2);
            assert_eq!(v["tokens"]["model_turns"], 3);
            assert_eq!(v["last_error"], "the provider refused");
            assert_eq!(v["exit_code"], 0);
            // A run with nothing to say still carries the key, as null: the
            // adapter reads one shape whether or not the turn failed.
            assert!(RunReport::default().to_json()["last_error"].is_null());
        }

        #[test]
        fn the_event_stream_keeps_the_last_error_and_completion() {
            let mut tail = StreamTail::default();
            apply_sse_frame(
                b"data: {\"type\":\"IterationStep\",\"data\":{\"step\":1,\"max_steps\":0}}\n\n",
                &mut tail,
            );
            assert!(tail.last_error.is_none(), "progress is not a failure");

            // The last Error wins: an earlier one is superseded, not averaged.
            apply_sse_frame(
                b"data: {\"type\":\"Error\",\"data\":{\"message\":\"first\",\"fatal\":false}}\n\n",
                &mut tail,
            );
            apply_sse_frame(
                b"data: {\"type\":\"Error\",\"data\":{\"message\":\"second\",\"fatal\":true}}\n\n",
                &mut tail,
            );
            assert_eq!(tail.last_error.as_deref(), Some("second"));

            // Replayed history is wrapped, live events are not - both read the same.
            apply_sse_frame(
                b"data: {\"__replay\":true,\"event\":{\"type\":\"SessionCompleted\",\"data\":{\"session_id\":\"s\",\"final_answer\":\"done\",\"total_steps\":7,\"duration_secs\":1.0}}}\n\n",
                &mut tail,
            );
            assert_eq!(tail.completed, Some(("done".to_string(), 7)));

            // A keep-alive comment and a frame split across chunks change nothing.
            apply_sse_frame(b": keep-alive\n\n", &mut tail);
            assert_eq!(tail.last_error.as_deref(), Some("second"));
            assert_eq!(sse_frame_end(b"data: {\"a\":1}\n\nrest"), Some(15));
            assert_eq!(
                sse_frame_end(b"data: {\"a\":1}\n"),
                None,
                "a frame needs its blank line"
            );
        }

        const MOCK_SESSION: &str = "ses_mock";

        /// Serve the four endpoints `drive_turn` touches, with `sse` as the
        /// event stream body and `history` as the persisted history.
        async fn spawn_mock_harness(
            status: &'static str,
            sse: &'static str,
            history: serde_json::Value,
        ) -> String {
            let app = axum::Router::new()
                .route(
                    "/api/sessions",
                    axum::routing::get(move || async move {
                        axum::Json(serde_json::json!([{ "id": MOCK_SESSION, "status": status }]))
                    }),
                )
                .route(
                    "/api/sessions/:id/events",
                    axum::routing::get(move || async move {
                        axum::response::Response::builder()
                            .header("content-type", "text/event-stream")
                            .body(axum::body::Body::from(sse))
                            .unwrap()
                    }),
                )
                .route(
                    "/api/sessions/:id/history",
                    axum::routing::get(move || async move { axum::Json(history) }),
                )
                .route(
                    "/api/sessions/:id/cost",
                    axum::routing::get(|| async {
                        axum::Json(serde_json::json!({ "total_tokens": 5, "model_turns": 1 }))
                    }),
                );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            format!("http://{addr}")
        }

        #[tokio::test]
        async fn the_event_stream_error_reaches_the_json_when_history_has_none() {
            // The bug, exactly: the turn fails with a reason that only the
            // event stream carries - the history has no Error at all.
            let sse = concat!(
                "data: {\"type\":\"IterationStep\",\"data\":{\"step\":2,\"max_steps\":0}}\n\n",
                "data: {\"type\":\"Error\",\"data\":{\"message\":\"provider exploded\",\"fatal\":true}}\n\n",
            );
            let history = serde_json::json!([
                {"type": "SessionStarted", "data": {"session_id": MOCK_SESSION, "task": "t"}},
                {"type": "IterationStep", "data": {"step": 2, "max_steps": 0}}
            ]);
            let client =
                HarnessClient::new(spawn_mock_harness("failed", sse, history).await).unwrap();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(30);

            let report = RunReport::default().finish_turn(
                drive_turn(&client, MOCK_SESSION, deadline).await,
                Instant::now(),
            );

            assert_eq!(report.status, "failed");
            assert_eq!(report.exit_code, 3);
            assert_eq!(report.last_error.as_deref(), Some("provider exploded"));
            let json = report.to_json();
            assert_eq!(json["last_error"], "provider exploded");
            assert_eq!(json["exit_code"], 3);
            // The stderr line carries the same reason, not just the exit code.
            assert_eq!(
                failure_reason(&report.status, &report.answer, report.last_error.as_deref())
                    .as_deref(),
                Some(": provider exploded")
            );
        }

        #[tokio::test]
        async fn a_turn_without_an_error_event_keeps_last_error_null() {
            // The unchanged path: the stream carries only progress and the
            // history has no Error, so there is nothing to invent.
            let sse = concat!(
                "data: {\"type\":\"IterationStep\",\"data\":{\"step\":1,\"max_steps\":0}}\n\n",
                "data: {\"type\":\"MessageDelta\",\"data\":{\"delta\":\"partial\"}}\n\n",
            );
            let history = serde_json::json!([
                {"type": "IterationStep", "data": {"step": 1, "max_steps": 0}}
            ]);
            let client =
                HarnessClient::new(spawn_mock_harness("failed", sse, history).await).unwrap();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(30);

            let report = RunReport::default().finish_turn(
                drive_turn(&client, MOCK_SESSION, deadline).await,
                Instant::now(),
            );

            assert_eq!(report.status, "failed");
            assert_eq!(report.exit_code, 3);
            assert!(report.last_error.is_none());
            assert!(report.to_json()["last_error"].is_null());
            assert_eq!(
                failure_reason(&report.status, &report.answer, report.last_error.as_deref())
                    .as_deref(),
                Some(": no final answer was produced")
            );
        }

        #[test]
        fn parsing_defaults_to_safe_and_strict_values() {
            let opts = parse_args(&["--prompt-file".into(), "p.md".into()]).unwrap();
            assert_eq!(opts.permissions, PermissionMode::Safe);
            assert_eq!(opts.deadline, Duration::from_secs(DEFAULT_DEADLINE_SECS));
            assert!(parse_args(&[
                "--prompt-file".into(),
                "p.md".into(),
                "--permissions".into(),
                "yolo".into()
            ])
            .is_err());
            assert!(parse_args(&[]).is_err(), "--prompt-file is required");
        }

        #[test]
        fn autonomous_answers_ask_but_never_overrules_deny() {
            let mut conf = HarnessConfig::default();
            apply_permission_mode(&mut conf, PermissionMode::Safe);
            assert_eq!(conf.permissions.mode, PermissionMode::Safe);
            assert!(
                conf.permissions.rules.is_empty(),
                "safe must never widen anything"
            );

            apply_permission_mode(&mut conf, PermissionMode::Autonomous);
            assert_eq!(conf.permissions.mode, PermissionMode::Autonomous);
            for tool in ["bash", "web_search", "web_fetch", "browser_ui"] {
                assert_eq!(
                    conf.permissions.rules.get(tool),
                    Some(&PermissionLevel::Allow),
                    "{tool} must not prompt a run nobody can answer"
                );
            }

            // A deliberate deny survives: autonomous answers "nobody is here
            // to answer", it does not overrule a refusal.
            let mut denied = HarnessConfig::default();
            denied
                .permissions
                .rules
                .insert("bash".into(), PermissionLevel::Deny);
            apply_permission_mode(&mut denied, PermissionMode::Autonomous);
            assert_eq!(
                denied.permissions.rules.get("bash"),
                Some(&PermissionLevel::Deny)
            );

            // read_only narrows the mode and leaves the rules alone.
            let mut ro = HarnessConfig::default();
            apply_permission_mode(&mut ro, PermissionMode::ReadOnly);
            assert_eq!(ro.permissions.mode, PermissionMode::ReadOnly);
            assert!(ro.permissions.rules.is_empty());
        }

        #[test]
        fn a_reused_database_cannot_replace_the_oneshot_project() {
            let project = oneshot_project(Path::new("C:/task"));
            let mut saved = HarnessConfig::default();
            saved.projects = vec![Project {
                id: "stale".to_string(),
                name: "Stale".to_string(),
                path: PathBuf::from("C:/somewhere-else"),
                icon: String::new(),
                created_at: String::new(),
                is_active: true,
                defaults: ProjectDefaults::default(),
                extra_paths: Vec::new(),
            }];
            saved.active_project_id = "stale".to_string();
            saved.auto_continue.enabled = true;
            saved.auto_update_check = true;
            saved.auto_update_apply = true;

            pin_oneshot_config(&mut saved, &project, PermissionMode::Safe);

            assert_eq!(saved.projects.len(), 1);
            assert_eq!(saved.projects[0].path, PathBuf::from("C:/task"));
            assert_eq!(saved.active_project_id, "project");
            assert_eq!(saved.sandbox_root, PathBuf::from("C:/task"));
            assert!(!saved.auto_continue.enabled);
            assert!(!saved.auto_update_check);
            assert!(!saved.auto_update_apply);
            assert_eq!(saved.permissions.mode, PermissionMode::Safe);
        }

        #[test]
        fn an_sse_frame_ends_at_the_first_blank_line_of_any_line_ending() {
            assert_eq!(sse_frame_end(b"data: {\"a\":1}\n\nrest"), Some(15));
            // CRLF, as a proxy may rewrite it.
            assert_eq!(sse_frame_end(b"data: x\r\n\r\nrest"), Some(11));
            // Mixed endings: the earliest boundary wins, never the later one.
            assert_eq!(sse_frame_end(b"data: 1\r\n\r\ndata: 2\n\n"), Some(11));
            // A lone CR is a line ending too.
            assert_eq!(sse_frame_end(b"data: x\r\rrest"), Some(9));
            assert_eq!(sse_frame_end(b"data: x\n"), None, "a frame needs its blank line");

            // A CRLF frame still parses into the tail.
            let mut tail = StreamTail::default();
            apply_sse_frame(
                b"data: {\"type\":\"Error\",\"data\":{\"message\":\"crlf\"}}\r\n\r\n",
                &mut tail,
            );
            assert_eq!(tail.last_error.as_deref(), Some("crlf"));
        }

        #[test]
        fn the_deadline_is_whole_seconds_and_clamped() {
            let opts = parse_args(&[
                "--prompt-file".into(),
                "p".into(),
                "--deadline-secs".into(),
                "7".into(),
            ])
            .unwrap();
            assert_eq!(opts.deadline, Duration::from_secs(7));
            let huge = parse_args(&[
                "--prompt-file".into(),
                "p".into(),
                "--deadline-secs".into(),
                "999999999".into(),
            ])
            .unwrap();
            assert_eq!(huge.deadline, Duration::from_secs(365 * 24 * 3600));
            assert!(parse_args(&[
                "--prompt-file".into(),
                "p".into(),
                "--deadline-secs".into(),
                "-1".into(),
            ])
            .is_err());
        }

        /// A harness whose `/api/sessions` never answers: the poll must be
        /// bounded by the deadline, not by the client's 120s request timeout.
        async fn spawn_hung_poll_harness() -> String {
            let app = axum::Router::new()
                .route(
                    "/api/sessions",
                    axum::routing::get(|| async {
                        tokio::time::sleep(Duration::from_secs(600)).await;
                        axum::Json(serde_json::json!([]))
                    }),
                )
                .route(
                    "/api/sessions/:id/events",
                    axum::routing::get(|| async {
                        axum::response::Response::builder()
                            .header("content-type", "text/event-stream")
                            .body(axum::body::Body::from(""))
                            .unwrap()
                    }),
                )
                .route(
                    "/api/sessions/:id/history",
                    axum::routing::get(|| async { axum::Json(serde_json::json!([])) }),
                )
                .route(
                    "/api/sessions/:id/cost",
                    axum::routing::get(|| async { axum::Json(serde_json::json!({})) }),
                );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            format!("http://{addr}")
        }

        #[tokio::test]
        async fn a_hung_poll_cannot_outlive_the_deadline() {
            let client = HarnessClient::new(spawn_hung_poll_harness().await).unwrap();
            let deadline = tokio::time::Instant::now() + Duration::from_millis(300);
            let outcome = tokio::time::timeout(
                Duration::from_secs(5),
                drive_turn(&client, MOCK_SESSION, deadline),
            )
            .await
            .expect("the poll must be bounded by the deadline, not the client timeout");
            assert!(outcome.timed_out);
        }
    }
}

/// What the flags asked the process to do and return from.
///
/// The two one-shot actions are recorded rather than executed while parsing,
/// so a `--update-pin` written after `--update` still applies to it.
#[derive(Default)]
struct CliActions {
    check_update: bool,
    update: bool,
}

/// Parse the server-mode arguments into `config` and the launch options.
///
/// No process exits and no network here: `main` turns an `Err` into the exit-2
/// message. That is what makes a typo'd flag or a flag with no value an error
/// instead of a silently ignored token - `harness --poort 9000` used to start
/// the server on 8080 with nothing said.
fn parse_cli_args(
    args: &[String],
    config: &mut HarnessConfig,
    mode: &mut String,
    tray: &mut bool,
    ui_harness: &mut Option<PathBuf>,
    wgpu_harness: &mut Option<PathBuf>,
    actions: &mut CliActions,
) -> Result<(), String> {
    /// The value after a flag, advancing past it.
    fn value(args: &[String], i: &mut usize, flag: &str) -> Result<String, String> {
        match args.get(*i + 1) {
            Some(v) => {
                *i += 1;
                Ok(v.clone())
            }
            None => Err(format!(
                "Invalid {flag}: expected a value after it. Run `harness --help` for usage."
            )),
        }
    }

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" => *mode = value(args, &mut i, "--mode")?,
            "--host" => config.host = value(args, &mut i, "--host")?,
            "--port" => {
                let raw = value(args, &mut i, "--port")?;
                // 0 is accepted on purpose: it asks the OS for a free port, and
                // the banner/tray are pointed at the one actually bound.
                config.port = raw.parse::<u16>().map_err(|_| {
                    format!("Invalid --port '{raw}': expected a number in 0..=65535.")
                })?;
            }
            "--sandbox" => config.sandbox_root = PathBuf::from(value(args, &mut i, "--sandbox")?),
            "--server-id" => config.server_identity = value(args, &mut i, "--server-id")?,
            // Repeatable: each occurrence adds one root the server will grant a
            // client-dispatched run.
            "--remote-allow" => {
                let path = PathBuf::from(value(args, &mut i, "--remote-allow")?);
                if !config.remote_root_allowlist.iter().any(|p| p == &path) {
                    config.remote_root_allowlist.push(path);
                }
            }
            "--db" => config.db_path = Some(PathBuf::from(value(args, &mut i, "--db")?)),
            // Explicit, and no longer necessary: the default is ON. Kept because
            // dropping a documented flag breaks scripts.
            "--tray" => *tray = true,
            "--no-tray" => *tray = false,
            // Read later by `wgpu_workspace::workspace_requested`; accepted here
            // so the strict parser does not reject a documented flag.
            "--wgpu" | "--workspace" => {}
            "--ui-harness" => {
                *ui_harness = Some(PathBuf::from(value(args, &mut i, "--ui-harness")?))
            }
            "--wgpu-harness" => {
                *wgpu_harness = Some(PathBuf::from(value(args, &mut i, "--wgpu-harness")?))
            }
            "--update-pin" => {
                // `--update-pin --update` used to swallow the next flag and then
                // have the loop skip it. Validate at parse time so the mistake is
                // reported where it was made.
                let pin = value(args, &mut i, "--update-pin")?;
                if pin.starts_with('-') {
                    return Err(format!(
                        "Invalid --update-pin '{pin}': expected a version such as 1.2.3, not another flag."
                    ));
                }
                if !pin.is_empty() && !deepseek_harness_rs::updater::is_valid_version_pin(&pin) {
                    return Err(format!(
                        "Invalid --update-pin '{pin}': expected a dotted version such as 1.2.3 (optionally v-prefixed)."
                    ));
                }
                config.update_pin_version = pin;
            }
            "--check-update" => actions.check_update = true,
            "--update" => actions.update = true,
            "run" => {
                return Err(
                    "the `run` subcommand must come first: `harness run --prompt-file <PATH|->`"
                        .to_string(),
                )
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "Unknown option '{other}'. Run `harness --help` for the options this binary accepts."
                ))
            }
            other => {
                return Err(format!(
                    "Unexpected argument '{other}': this binary takes options only. Run `harness --help`."
                ))
            }
        }
        i += 1;
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = HarnessConfig::default();

    let args: Vec<String> = std::env::args().collect();
    // `harness run` is a self-contained one-shot: its own in-process router,
    // its own database, its own JSON line. Dispatch it BEFORE the crash hook and
    // the server startup below, so no banner, tray or updater can ever print to
    // the stdout the adapter parses. It installs its own crash hook beside its
    // own database.
    if args.get(1).map(String::as_str) == Some("run") {
        let code = oneshot::run(&args[2..]).await;
        std::process::exit(code);
    }
    // Install the crash hook AFTER argument parsing, so it points at
    // the directory the db is actually in. Installing before parsing - which is
    // where this started - pointed it at `sandbox_root`, the wrong directory on
    // every `--db <path>` launch: the dump landed beside the sandbox instead of
    // beside the database it describes.
    //
    // The window between process start and here is a few microseconds of arg
    // parsing, which cannot panic in a way worth writing down.
    let crash_dir = deepseek_harness_rs::crash_report::install(&crash_dump_dir(&args, &config));
    // Tell the operator where a crash would land, rather than making them guess
    // once the process is already gone.
    if std::env::var("HARNESS_CRASH_DIR").ok().as_deref() == Some("1") {
        eprintln!("[crash] dumps will be written to {}", crash_dir.display());
    }
    let mut mode = std::env::var("HARNESS_MODE").unwrap_or_else(|_| "standalone".to_string());
    // The tray flag. Default ON for this binary: the tray is how an operator can
    // reach `Open the admin console` without a terminal, and the headless
    // halves cannot open one however they are launched - their own binaries have
    // no tray launch code, and their refusal is keyed on an EXPLICIT ask.
    let mut tray = deepseek_harness_rs::tray::tray_requested(
        &args,
        std::env::var("HARNESS_TRAY").ok().as_deref(),
    );

    // The update repository is read verbatim from the environment and persisted,
    // so it decides which repository a self-update installs its binary from. An
    // operator who typos it should hear about it at startup rather than discover
    // it as a mysterious 502 from the updater (round-11 updater P2-7).
    //
    // `HarnessConfig::default()` above has ALREADY read the variable into
    // `config.update_repo`, so removing the env var is not enough - the config
    // field has to be reset too, or the bad value is what the updater uses.
    let mut ui_harness: Option<PathBuf> = None;
    let mut wgpu_harness: Option<PathBuf> = None;
    match update_repo_from_env(
        std::env::var("HARNESS_UPDATE_REPO").ok().as_deref(),
        deepseek_harness_rs::updater::DEFAULT_REPO,
    ) {
        Ok(repo) => config.update_repo = repo,
        Err(bad) => {
            eprintln!(
                "Invalid HARNESS_UPDATE_REPO '{}': expected owner/repo such as akagikay/Harness. \
                 Falling back to akagikay/Harness.",
                bad
            );
            std::env::remove_var("HARNESS_UPDATE_REPO");
            config.update_repo = deepseek_harness_rs::updater::DEFAULT_REPO.to_string();
        }
    }
    // Version/help must exit before any server startup.
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("harness {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "harness {} — ultra-efficient agentic workspace runtime\n\n\
             USAGE:\n  harness [OPTIONS]\n  harness run --prompt-file <PATH|-> [--project <DIR>] [--permissions <MODE>]\n\n\
             OPTIONS:\n\
             \x20 --mode <standalone|server>   Run mode (default: standalone)\n\
             \x20 --host <ADDR>                Bind address (default: 127.0.0.1)\n\
             \x20 --port <PORT>                Bind port (default: 8080)\n\
             \x20 --sandbox <PATH>             Workspace sandbox root\n\
             \x20 --db <PATH>                  SQLite database path\n\
             \x20 --server-id <ID>             Server identity for remote dispatch\n\
             \x20 --remote-allow <PATH>        Root a client-dispatched run may access (repeatable)\n\
             \x20 --check-update               Check GitHub for a newer release\n\
             \x20 --ui-harness <DIR>           Drive the admin console with no window\n\
             \x20                              and no GPU, capture every frame into DIR,\n\
             \x20                              and exit non-zero if a step fails\n\
             \x20 --update                     Download, verify and install the latest release\n\
             \x20 --update-pin <VERSION>       Install (or roll back to) that exact release\n\
             \x20 --tray                       Open the tray + admin console (ON by default)\n\
             \x20 --wgpu                       Open the native wgpu Harness Workspace on startup\n\
             \x20 --no-tray                    Do not open the tray\n\
             \x20 --version, -V                Print version and exit\n\
             \x20 --help, -h                   Print this help and exit\n\n\
             RUN (headless one-shot, prints one JSON line; see `harness run --help`):\n\
             \x20 --prompt-file <PATH|->       Prompt to run, or - for stdin\n\
             \x20 --project <DIR>              Workspace to run in (default: cwd)\n\
             \x20 --permissions <MODE>         read_only | safe (default) | autonomous\n\
             \x20 --model <NAME>               Model override (default: MODEL_NAME)\n\
             \x20 --deadline-secs <N>          Per-task deadline (default: 1800)\n\n\
             ENVIRONMENT:\n\
             \x20 HARNESS_AUTH_TOKEN           Require a bearer token on /api/*\n\
             \x20 HARNESS_MASTER_KEY           AES-256 key (hex or base64) for stored credentials\n\
             \x20 MODEL_API_KEY, MODEL_API_BASE, MODEL_NAME\n\
             \x20 HARNESS_UPDATE_REPO          owner/repo for auto-update\n\
             \x20 HARNESS_UPDATE_PIN           Pin auto-update to one exact version\n\
             \x20 HARNESS_REMOTE_ROOT_ALLOWLIST  Extra roots for client-dispatched runs\n\
             \x20                                (PATH entries separated by the OS separator)\n",
            env!("CARGO_PKG_VERSION")
        );
        return Ok(());
    }
    let mut actions = CliActions::default();
    if let Err(e) = parse_cli_args(
        &args,
        &mut config,
        &mut mode,
        &mut tray,
        &mut ui_harness,
        &mut wgpu_harness,
        &mut actions,
    ) {
        eprintln!("{e}");
        std::process::exit(2);
    }
    // The one-shot actions run after the whole command line is parsed, so a
    // `--update-pin` written after `--update` still applies to it.
    if actions.check_update {
        let repo = config.update_repo.clone();
        let pin = config.update_pin_version.clone();
        match deepseek_harness_rs::updater::check_pinned(&repo, env!("CARGO_PKG_VERSION"), &pin).await {
            Ok(info) if info.available => {
                println!(
                    "Update available: {} -> {} ({}){}",
                    info.current_version,
                    info.latest_version,
                    info.html_url,
                    if info.pinned { " [pinned]" } else { "" }
                );
            }
            Ok(info) if info.pinned => {
                println!("Pinned to v{} (running v{}).", info.latest_version, info.current_version)
            }
            Ok(info) => println!("Up to date (v{}).", info.current_version),
            Err(e) => eprintln!("Update check failed: {e}"),
        }
        return Ok(());
    }
    if actions.update {
        let repo = config.update_repo.clone();
        let pin = config.update_pin_version.clone();
        let dest = std::env::temp_dir().join("harness-update");
        match deepseek_harness_rs::updater::update_now_pinned(
            &repo,
            env!("CARGO_PKG_VERSION"),
            &pin,
            &dest,
        )
        .await
        {
            Ok(info) if info.available => {
                println!(
                    "Installed v{} (was v{}). Restarting...",
                    info.latest_version, info.current_version
                );
                return Ok(());
            }
            Ok(info) if info.pinned => {
                println!("Pinned to v{} (already running it).", info.latest_version);
                return Ok(());
            }
            Ok(info) => {
                println!("Already up to date (v{}).", info.current_version);
                return Ok(());
            }
            Err(e) => {
                eprintln!("Update failed: {e}");
                return Err(e.into());
            }
        }
    }

    // The UI harness runs headless and EXITS: it drives the admin console and
    // captures what it drew, with no window, no GPU, no tray and no server, and
    // answers with a status so it is a test that can be run on every build.
    // Parsed beside `--tray` and run before any server starts, because the tray
    // is NOT started for it - it is headless by design.
    if let Some(dir) = ui_harness {
        let status = deepseek_harness_rs::tray::run_ui_harness(&dir);
        std::process::exit(status);
    }
    if let Some(dir) = wgpu_harness {
        let status = deepseek_harness_rs::wgpu_workspace::run_wgpu_harness(&dir);
        std::process::exit(status);
    }

    if let Ok(port_str) = std::env::var("PORT") {
        if let Ok(p) = port_str.parse::<u16>() {
            config.port = p;
        }
    }
    if let Ok(host_str) = std::env::var("HOST") {
        config.host = host_str;
    }
    if let Ok(db_str) = std::env::var("HARNESS_DB_PATH") {
        if !db_str.trim().is_empty() {
            config.db_path = Some(PathBuf::from(db_str));
        }
    }
    // The server-owned allowlist of roots a client-dispatched run may reach.
    // Without an env var or a flag, the field that gates the whole remote-root
    // contract was only reachable by hand-editing the SQLite config row - and the
    // 409 message tells the operator to change exactly that.
    if let Ok(list) = std::env::var("HARNESS_REMOTE_ROOT_ALLOWLIST") {
        let separator = if cfg!(windows) { ';' } else { ':' };
        for entry in list.split(separator) {
            let trimmed = entry.trim();
            if trimmed.is_empty() {
                continue;
            }
            let path = PathBuf::from(trimmed);
            if !config.remote_root_allowlist.iter().any(|p| p == &path) {
                config.remote_root_allowlist.push(path);
            }
        }
    }

    // The default project is seeded beside the executable before the flags are
    // applied; with an explicit `--sandbox` it must live INSIDE that workspace,
    // otherwise the sandbox stays empty and everything the agent writes lands in
    // the build-output tree.
    config.relocate_default_project_into_sandbox();

    let addr = resolve_bind_addr(&config.host, config.port).await?;
    let is_server_only = mode.eq_ignore_ascii_case("server");

    // Fail safe: a non-loopback bind exposes a fully privileged API. Require a
    // token in that case so the harness cannot be driven by any local webpage.
    if !web::security::is_loopback_bind(&config.host) && config.auth_token.trim().is_empty() {
        return Err(
            "Refusing to bind to a non-loopback address without HARNESS_AUTH_TOKEN set. \
             Set HARNESS_AUTH_TOKEN or bind 127.0.0.1."
                .into(),
        );
    }

    let mut db_for_shutdown: Option<HarnessDb> = None;
    let state = if is_server_only {
        AppState::new(config.clone())
    } else {
        let db_path = config
            .db_path
            .clone()
            .unwrap_or_else(|| config.sandbox_root.join("harness.db"));
        let db = HarnessDb::open(&db_path)
            .map_err(|e| format!("cannot open the database '{}': {e}", db_path.display()))?;
        db_for_shutdown = Some(db.clone());
        AppState::with_db(config.clone(), db)
    };

    // Start the automation scheduler and automatic restart recovery (not in pure execution-server mode).
    let mut stall_monitor: Option<deepseek_harness_rs::stall_monitor::StallMonitorHandle> = None;
    if !is_server_only {
        deepseek_harness_rs::automation_runner::spawn_scheduler(std::sync::Arc::new(state.clone()));
        // The always-on stall monitor rides the same server lifetime, and it
        // does nothing without a swarm. Its handle is kept so shutdown can stop
        // it BEFORE the runtime is dropped: a summary call in flight would
        // otherwise hold Ctrl-C up inside `Runtime::drop`.
        stall_monitor = Some(deepseek_harness_rs::stall_monitor::spawn(std::sync::Arc::new(
            state.clone(),
        )));
        deepseek_harness_rs::web::handlers::spawn_boot_recovery(state.clone());
    }

    let router = if is_server_only {
        web::build_server_router(state.clone())
    } else {
        web::build_router(state.clone())
    };

    // Background auto-update: check, download with progress, verify, install,
    // and relaunch - fully automatic on launch (unless disabled in settings).
    // The pipeline reads the live config itself, so the settings toggles take
    // effect without a restart. Execution-server mode only reports availability.
    if !is_server_only {
        deepseek_harness_rs::auto_update::spawn(
            std::sync::Arc::new(state.clone()),
            env!("CARGO_PKG_VERSION"),
        );
    } else {
        let repo = {
            let conf = state.config.read().await;
            conf.update_repo.clone()
        };
        tokio::spawn(async move {
            match deepseek_harness_rs::updater::check(&repo, env!("CARGO_PKG_VERSION")).await {
                Ok(info) if info.available => println!(
                    "Update available: v{} -> v{} ({})",
                    info.current_version, info.latest_version, info.html_url
                ),
                Ok(_) => {}
                Err(e) => eprintln!("[harness-update] check failed: {e}"),
            }
        });
    }

    let mut sys = System::new();
    let pid = Pid::from_u32(std::process::id());
    sys.refresh_process(pid);
    let start_rss = sys
        .process(pid)
        .map(|p| p.memory() as f64 / 1024.0 / 1024.0)
        .unwrap_or(0.0);

    // Bind BEFORE the banner: with `--port 0` the OS picks the port, and the
    // line printed (and the tray's base URL) must carry the one actually bound.
    // A relaunched process can start before its predecessor released the port,
    // so retry briefly instead of crashing (this is the normal update path).
    let listener =
        deepseek_harness_rs::updater::bind_with_retry(addr, std::time::Duration::from_secs(30))
            .await
            .map_err(|e| format!("cannot bind {addr}: {e}"))?;
    let bound = advertised_addr(addr, listener.local_addr().ok());

    println!("============================================================");
    println!(
        "              🦀 Harness Workspace Runtime v{}           ",
        env!("CARGO_PKG_VERSION")
    );
    println!("============================================================");
    println!("Mode                : {}", mode);
    println!("Listening on        : http://{}", bound);
    println!("Workspace Sandbox   : {}", config.sandbox_root.display());
    if !is_server_only {
        let db_p = config
            .db_path
            .clone()
            .unwrap_or_else(|| config.sandbox_root.join("harness.db"));
        println!("SQLite Database     : {}", db_p.display());
    }
    println!("Starting RSS RAM    : {:.2} MB", start_rss);
    println!("============================================================");

    // The tray runs on its own thread: `#[tokio::main]` owns this one for the life
    // of the process, and a windowing event loop wants to own the thread it runs
    // on. It is a detached, non-joined thread - it lives as long as the process.
    if tray {
        // Only the standalone binary reaches this line. `harness-server` and
        // `harness-client` have their own binaries with no such call site, so the
        // headless halves cannot open a tray however they are launched.
        let base_url = format!("http://127.0.0.1:{}", bound.port());
        let open_wgpu = deepseek_harness_rs::wgpu_workspace::workspace_requested(&args);
        let tray_db = db_for_shutdown.clone().map(std::sync::Arc::new).unwrap_or_else(|| {
            // Server-only mode has no local database, and a tray that could not
            // read one would be useless: refuse loudly instead of half-opening.
            std::sync::Arc::new(HarnessDb::open_in_memory().expect("an in-memory tray db"))
        });
        std::thread::spawn(move || {
            deepseek_harness_rs::tray::run_tray_with_workspace(base_url, tray_db, open_wgpu);
        });
    }

    // `with_connect_info` is what lets the security middleware see the peer
    // address, and the peer address is what decides the harness's outermost trust
    // boundary: loopback is trusted admin, and anything else must hold a real
    // account. Without it the middleware cannot tell the two apart.
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    // Stop the monitor before the runtime is dropped: the signal cancels a
    // summary call in flight, so Ctrl-C does not wait for a slow model (or a
    // blocking lookup under it) in `Runtime::drop`.
    if let Some(monitor) = stall_monitor {
        monitor.shutdown();
    }

    // Reclaim storage + checkpoint WAL on clean shutdown (best-effort).
    if let Some(db) = db_for_shutdown {
        match db.optimize() {
            Ok(()) => println!("Database checkpointed and optimized."),
            Err(e) => eprintln!("[harness-db] shutdown optimize failed: {e}"),
        }
    }

    println!("\nHarness shut down cleanly.");
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    println!("\nShutdown signal received, draining active tasks...");
}

#[cfg(test)]
mod main_tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        std::iter::once("harness")
            .chain(list.iter().copied())
            .map(str::to_string)
            .collect()
    }

    struct Parsed {
        config: HarnessConfig,
        mode: String,
        tray: bool,
        ui_harness: Option<PathBuf>,
        wgpu_harness: Option<PathBuf>,
        actions: CliActions,
    }

    fn parse(list: &[&str]) -> Result<Parsed, String> {
        let mut config = HarnessConfig::default();
        let mut mode = "standalone".to_string();
        let mut tray = true;
        let mut ui_harness = None;
        let mut wgpu_harness = None;
        let mut actions = CliActions::default();
        parse_cli_args(
            &args(list),
            &mut config,
            &mut mode,
            &mut tray,
            &mut ui_harness,
            &mut wgpu_harness,
            &mut actions,
        )?;
        Ok(Parsed {
            config,
            mode,
            tray,
            ui_harness,
            wgpu_harness,
            actions,
        })
    }

    #[test]
    fn every_flag_lands_in_its_field() {
        let p = parse(&[
            "--mode",
            "server",
            "--host",
            "0.0.0.0",
            "--port",
            "9000",
            "--sandbox",
            "C:/ws",
            "--server-id",
            "srv-9",
            "--remote-allow",
            "C:/a",
            "--remote-allow",
            "C:/a",
            "--remote-allow",
            "C:/b",
            "--db",
            "C:/state/h.db",
            "--no-tray",
            "--ui-harness",
            "C:/frames",
            "--wgpu-harness",
            "C:/wgpu",
            "--update-pin",
            "v1.2.3",
            "--check-update",
            "--update",
        ])
        .unwrap();
        assert_eq!(p.mode, "server");
        assert_eq!(p.config.host, "0.0.0.0");
        assert_eq!(p.config.port, 9000);
        assert_eq!(p.config.sandbox_root, PathBuf::from("C:/ws"));
        assert_eq!(p.config.server_identity, "srv-9");
        // Repeated roots are deduped, order kept.
        assert_eq!(
            p.config.remote_root_allowlist,
            vec![PathBuf::from("C:/a"), PathBuf::from("C:/b")]
        );
        assert_eq!(p.config.db_path, Some(PathBuf::from("C:/state/h.db")));
        assert!(!p.tray);
        assert_eq!(p.ui_harness, Some(PathBuf::from("C:/frames")));
        assert_eq!(p.wgpu_harness, Some(PathBuf::from("C:/wgpu")));
        assert_eq!(p.config.update_pin_version, "v1.2.3");
        // Recorded, not executed mid-parse: the pin above applies to both.
        assert!(p.actions.check_update);
        assert!(p.actions.update);
    }

    #[test]
    fn the_last_tray_flag_wins() {
        assert!(parse(&["--no-tray", "--tray"]).unwrap().tray);
        assert!(!parse(&["--tray", "--no-tray"]).unwrap().tray);
    }

    #[test]
    fn a_bad_flag_is_refused_instead_of_ignored() {
        let err = |list: &[&str]| match parse(list) {
            Ok(_) => panic!("expected {list:?} to be refused"),
            Err(e) => e,
        };
        // A flag with no value used to be silently dropped.
        assert!(err(&["--port"]).contains("--port"));
        assert!(err(&["--db"]).contains("--db"));
        assert!(err(&["--update-pin"]).contains("--update-pin"));
        // A typo used to start the server on the defaults.
        assert!(err(&["--poort", "9000"]).contains("--poort"));
        // A bare word used to be ignored too.
        assert!(err(&["stray"]).contains("stray"));
        // The subcommand is only a subcommand in front.
        assert!(err(&["run"]).contains("run"));
        // A pin that names another flag is refused where it was written.
        assert!(err(&["--update-pin", "--update"]).contains("--update-pin"));
        assert!(err(&["--port", "99999"]).contains("99999"));
        assert!(err(&["--port", "http"]).contains("http"));
    }

    #[test]
    fn repo_slugs_are_owner_slash_repo() {
        assert!(is_valid_repo_slug("akagikay/Harness"));
        assert!(is_valid_repo_slug("some-owner/some.repo_name"));
        assert!(!is_valid_repo_slug("akagikay"));
        assert!(!is_valid_repo_slug("/Harness"));
        assert!(!is_valid_repo_slug("akagikay/"));
        assert!(!is_valid_repo_slug("a//b"));
        assert!(!is_valid_repo_slug("akagikay/.evil"));
        assert!(!is_valid_repo_slug("-owner/repo"));
    }

    #[test]
    fn the_update_repo_is_trimmed_and_never_blank() {
        assert_eq!(
            update_repo_from_env(None, "akagikay/Harness").unwrap(),
            "akagikay/Harness"
        );
        // An empty env var is not a repository: the default applies.
        assert_eq!(
            update_repo_from_env(Some("   "), "akagikay/Harness").unwrap(),
            "akagikay/Harness"
        );
        // Whitespace passes the slug check only after trimming; the untrimmed
        // value would become a 404 in the GitHub URL.
        assert_eq!(
            update_repo_from_env(Some(" owner/repo "), "d").unwrap(),
            "owner/repo"
        );
        assert_eq!(update_repo_from_env(Some("owner"), "d").unwrap_err(), "owner");
        assert_eq!(
            update_repo_from_env(Some("own er/repo"), "d").unwrap_err(),
            "own er/repo"
        );
    }

    #[test]
    fn the_crash_dump_follows_the_database_actually_opened() {
        let mut config = HarnessConfig::default();
        config.db_path = Some(PathBuf::from("C:/sandbox/harness.db"));
        let argv = args(&["--db", "C:/cli/h.db"]);
        assert_eq!(
            resolve_crash_dump_dir(&argv, &config, None),
            PathBuf::from("C:/cli")
        );
        // HARNESS_DB_PATH is applied after the flags by main, so it wins there too.
        assert_eq!(
            resolve_crash_dump_dir(&argv, &config, Some("C:/env/e.db")),
            PathBuf::from("C:/env")
        );
        assert_eq!(
            resolve_crash_dump_dir(&argv, &config, Some("   ")),
            PathBuf::from("C:/cli"),
            "a blank env var is ignored, exactly as main ignores it"
        );
        // `--db` with no value is not a path.
        assert_eq!(
            resolve_crash_dump_dir(&args(&["--db"]), &config, None),
            PathBuf::from("C:/sandbox")
        );
        // A bare file name means the current directory, not an empty path.
        let mut bare = HarnessConfig::default();
        bare.db_path = Some(PathBuf::from("harness.db"));
        assert_eq!(resolve_crash_dump_dir(&[], &bare, None), PathBuf::from("."));
    }

    #[tokio::test]
    async fn the_bind_address_accepts_the_names_the_security_check_trusts() {
        assert_eq!(
            resolve_bind_addr("127.0.0.1", 8080).await.unwrap().to_string(),
            "127.0.0.1:8080"
        );
        // SocketAddr needs brackets; the CLI should not.
        assert_eq!(
            resolve_bind_addr("::1", 8080).await.unwrap().to_string(),
            "[::1]:8080"
        );
        assert_eq!(
            resolve_bind_addr("[::1]", 8080).await.unwrap().to_string(),
            "[::1]:8080"
        );
        // `localhost` is loopback to is_loopback_bind, so it must bind too.
        let local = resolve_bind_addr("localhost", 0).await.unwrap();
        assert!(
            local.ip().is_loopback(),
            "localhost must resolve to a loopback address, got {local}"
        );
    }

    #[test]
    fn the_advertised_address_uses_the_bound_port() {
        let requested: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let bound: SocketAddr = "127.0.0.1:54321".parse().unwrap();
        assert_eq!(advertised_addr(requested, Some(bound)), bound);
        assert_eq!(advertised_addr(requested, None), requested);
        assert_eq!(advertised_addr(requested, Some(requested)), requested);
    }
}
