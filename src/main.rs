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

/// The directory crash dumps are written to.
///
/// `--db <path>` wins, then the config's own `db_path`, then the sandbox root -
/// in that order, because a dump describes a database and belongs beside it. An
/// operator running `--db D:\harness\harness.db` should find
/// `D:\harness\debug_*.txt`, not a file in the sandbox they may never look in.
///
/// The parent directory is created if it does not exist: the crash hook runs
/// before anything else has a reason to make it.
fn crash_dump_dir(args: &[String], config: &HarnessConfig) -> PathBuf {
    let explicit = args
        .iter()
        .position(|a| a == "--db")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from);
    let dir = explicit
        .or_else(|| config.db_path.clone())
        .unwrap_or_else(|| config.sandbox_root.clone());
    let dir = dir.parent().map(std::path::Path::to_path_buf).unwrap_or(dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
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
    use std::path::PathBuf;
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
        config.projects = vec![Project {
            id: "project".to_string(),
            name: opts
                .project
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "Project".to_string()),
            path: opts.project.clone(),
            icon: "\u{1F4C1}".to_string(),
            created_at: chrono::Local::now().to_rfc3339(),
            is_active: true,
            defaults: ProjectDefaults::default(),
            extra_paths: Vec::new(),
        }];
        config.active_project_id = "project".to_string();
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
        // `with_db` may have loaded a stored config from a reused --db. The mode
        // the operator typed is explicit and is not negotiable - a persisted
        // `yolo` must never widen a run that asked for `safe`.
        {
            let mut conf = state.config.write().await;
            apply_permission_mode(&mut conf, opts.permissions);
            conf.auto_continue.enabled = false;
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
            if tokio::time::Instant::now() >= deadline {
                timed_out = true;
                break;
            }
            if let Ok(list) = client.list_sessions().await {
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
            // The server lives in this process, so a transport error above is
            // transient by construction; the deadline is what stops it.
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
    /// Frames end with a blank line; both line endings are accepted because a
    /// proxy may rewrite what the server wrote.
    fn sse_frame_end(buffer: &[u8]) -> Option<usize> {
        buffer
            .windows(2)
            .position(|w| w == b"\n\n")
            .map(|i| i + 2)
            .or_else(|| {
                buffer
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|i| i + 4)
            })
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
    }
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
    let bad_repo = std::env::var("HARNESS_UPDATE_REPO")
        .ok()
        .filter(|v| !v.trim().is_empty() && !is_valid_repo_slug(v));
    if let Some(bad) = bad_repo {
        eprintln!(
            "Invalid HARNESS_UPDATE_REPO '{}': expected owner/repo such as akagikay/Harness. \
             Falling back to akagikay/Harness.",
            bad
        );
        std::env::remove_var("HARNESS_UPDATE_REPO");
        config.update_repo = deepseek_harness_rs::updater::DEFAULT_REPO.to_string();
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
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" if i + 1 < args.len() => {
                mode = args[i + 1].clone();
                i += 1;
            }
            "--host" if i + 1 < args.len() => {
                config.host = args[i + 1].clone();
                i += 1;
            }
            "--port" if i + 1 < args.len() => {
                // An unparseable or out-of-range port used to be silently dropped,
                // so the server bound the 8080 default instead of the port that was
                // asked for - "Listening on : http://127.0.0.1:8080" after
                // `--port 99999`. Fail loudly before any listener exists.
                match args[i + 1].parse::<u16>() {
                    Ok(p) => config.port = p,
                    Err(_) => {
                        eprintln!(
                            "Invalid --port '{}': expected a number in 1..=65535.",
                            args[i + 1]
                        );
                        std::process::exit(2);
                    }
                }
                i += 1;
            }
            "--sandbox" if i + 1 < args.len() => {
                config.sandbox_root = PathBuf::from(&args[i + 1]);
                i += 1;
            }
            "--server-id" if i + 1 < args.len() => {
                config.server_identity = args[i + 1].clone();
                i += 1;
            }
            // Repeatable: each occurrence adds one root the server will grant a
            // client-dispatched run. Without this the field that gates the whole
            // remote-root contract was only reachable by hand-editing the DB row.
            "--remote-allow" if i + 1 < args.len() => {
                let path = PathBuf::from(&args[i + 1]);
                if !config.remote_root_allowlist.iter().any(|p| p == &path) {
                    config.remote_root_allowlist.push(path);
                }
                i += 1;
            }
            "--db" if i + 1 < args.len() => {
                config.db_path = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--tray" => {
                // Explicit, and no longer necessary: the default is ON. It is
                // kept because dropping a documented flag breaks scripts.
                tray = true;
            }
            // The off switch for the default. The tray is ON here, so a script
            // that launches this binary on a machine with no interactive session
            // needs a way to say "no window".
            "--no-tray" => {
                tray = false;
            }
            // The UI harness: drive the admin console and capture what it drew,
            // with no window and no GPU. Headless by design, so the tray is NOT
            // started for it and no server either - it is a test that runs on
            // every build, and it exits with its own status.
            "--ui-harness" if i + 1 < args.len() => {
                ui_harness = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--wgpu-harness" if i + 1 < args.len() => {
                wgpu_harness = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--update-pin" if i + 1 < args.len() => {
                // `--update-pin --update` used to swallow the next flag and then
                // have the loop skip it, silently starting a server on 8080 with
                // the cwd as its sandbox. Validate at parse time instead of at
                // check time, so the mistake is reported where it was made.
                let pin = args[i + 1].clone();
                if pin.starts_with('-') {
                    eprintln!(
                        "Invalid --update-pin '{}': expected a version such as 1.2.3, not another flag.",
                        pin
                    );
                    std::process::exit(2);
                }
                if !pin.is_empty()
                    && !deepseek_harness_rs::updater::is_valid_version_pin(&pin)
                {
                    eprintln!(
                        "Invalid --update-pin '{}': expected a dotted version such as 1.2.3 (optionally v-prefixed).",
                        pin
                    );
                    std::process::exit(2);
                }
                config.update_pin_version = pin;
                i += 1;
            }
            "--check-update" => {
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
            "--update" => {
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
            _ => {}
        }
        i += 1;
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

    let addr: SocketAddr = format!("{}:{}", config.host, config.port).parse()?;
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
        let db = HarnessDb::open(&db_path)?;
        db_for_shutdown = Some(db.clone());
        AppState::with_db(config.clone(), db)
    };

    // Start the automation scheduler and automatic restart recovery (not in pure execution-server mode).
    if !is_server_only {
        deepseek_harness_rs::automation_runner::spawn_scheduler(std::sync::Arc::new(state.clone()));
        // The always-on stall monitor rides the same server lifetime: its task
        // ends when this runtime does, and it does nothing without a swarm.
        deepseek_harness_rs::stall_monitor::spawn(std::sync::Arc::new(state.clone()));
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

    println!("============================================================");
    println!(
        "              🦀 Harness Workspace Runtime v{}           ",
        env!("CARGO_PKG_VERSION")
    );
    println!("============================================================");
    println!("Mode                : {}", mode);
    println!("Listening on        : http://{}", addr);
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

    // A relaunched process can start before its predecessor released the port, so
    // retry briefly instead of crashing (this is the normal update path).
    let listener =
        deepseek_harness_rs::updater::bind_with_retry(addr, std::time::Duration::from_secs(30))
            .await?;

    // The tray runs on its own thread: `#[tokio::main]` owns this one for the life
    // of the process, and a windowing event loop wants to own the thread it runs
    // on. It is a detached, non-joined thread - it lives as long as the process.
    if tray {
        // Only the standalone binary reaches this line. `harness-server` and
        // `harness-client` have their own binaries with no such call site, so the
        // headless halves cannot open a tray however they are launched.
        let base_url = format!("http://127.0.0.1:{}", config.port);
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
