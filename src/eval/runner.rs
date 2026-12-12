//! One eval run: schedule attempts, drive each through the harness, grade it.
//!
//! The conversation loop is NOT reimplemented here. An attempt is exactly what
//! `harness-cli` does by hand: `start` the conversation through
//! [`HarnessClient`], poll the session list until the turn leaves `running`,
//! ask the session cost endpoint what it spent, and then run the operator's
//! `check` in the sandbox. The server owns the agent loop; this module owns the
//! schedule, the deadline, the measurement and the grading.
//!
//! Every wait is bounded and says what it waited for: the turn deadline names
//! the task, the attempt and the seconds; the check timeout names the command.
//! The deadline is a budget for the harness TURN (start, polls, cost), checked
//! before and after every request and handed to each request as its timeout -
//! a hung poll cannot stretch an attempt to the client's 120 s HTTP cap past
//! the deadline. The check is post-turn grading with its own timeout, and is
//! skipped once the turn timed out. After a timeout the session is stopped and
//! the runner waits until it SEES the session leave `running` before the next
//! attempt may reuse the sandbox: the sandbox is resolved from the shared eval
//! project on every tool call, so a zombie turn would otherwise write into the
//! next attempt's fresh directory.
//!
//! A hung wait is the failure mode the harness has paid for before, so none of
//! them is an unbounded `await`.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::process::Command;

use crate::api::HarnessClient;

use super::compare::{self, Gates, MIN_GATE_REPEATS};
use super::ledger::{self, LedgerEntry};
use super::manifest;
use super::results::{self, AttemptResult, RunResults, RESULTS_SCHEMA};
use super::server::{self, EvalServer};
use super::tasks::{self, TaskSpec};

/// The stop request itself: a wedged server must not hang the run.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// After the stop, how long the runner waits to SEE the session leave
/// `running` before it refuses to reuse the sandbox.
const STOP_CONFIRM_TIMEOUT: Duration = Duration::from_secs(3);

/// How often the stop confirmation re-reads the session list.
const STOP_CONFIRM_POLL: Duration = Duration::from_millis(100);

/// Everything one `eval run` needs, parsed by the CLI.
pub struct RunOptions {
    pub tasks_path: PathBuf,
    pub repeats: usize,
    /// Where `results.json` and the per-attempt sandboxes go. `None` means
    /// `<eval-dir>/runs/<run-id>`, so two runs never overwrite each other.
    pub out_dir: Option<PathBuf>,
    pub seed: u64,
    pub note: String,
    /// Compare against this baseline (name under `<eval-dir>/baselines/` or a
    /// results.json path) at the end, and exit non-zero if it regressed.
    pub baseline: Option<String>,
    pub deadline: Duration,
    pub check_timeout: Duration,
    pub mock: bool,
    /// Where `ledger.jsonl` and `baselines/` live (`eval/` by default).
    pub eval_dir: PathBuf,
    /// Workspace the manifest and the eval project resolve against: `--project`
    /// or the eval directory. Never the CWD, so the manifest has one identity.
    pub project_root: PathBuf,
    /// The operator's harness database (`--db`): its persisted config is the
    /// harness the server would run, so it is the harness the eval measures.
    pub db: Option<PathBuf>,
    /// Opt-in ceilings checked against the baseline at the end.
    pub gates: Gates,
}

/// The written results plus the exit code the baseline verdict asks for.
pub struct RunOutcome {
    pub results: RunResults,
    pub exit_code: i32,
    pub results_path: PathBuf,
}

/// A fresh run id: timestamp for order, pid so two runs in one second cannot
/// share an output directory.
fn new_run_id() -> String {
    format!(
        "{}-{}",
        chrono::Local::now().format("%Y%m%d-%H%M%S"),
        std::process::id()
    )
}

/// Why `--baseline` refuses to judge a run at this repeat count, if it does.
///
/// A comparison that can fail a wave needs enough samples that one flaky task
/// is not the whole signal. Warn and refuse rather than produce a fatal verdict
/// from a single attempt per task.
pub fn baseline_refusal(repeats: usize) -> Option<String> {
    (repeats < MIN_GATE_REPEATS).then(|| {
        format!(
            "--baseline is refused at --repeats {repeats}: with fewer than {MIN_GATE_REPEATS} repeats one flaky task can fail a wave. Re-run with --repeats {MIN_GATE_REPEATS}, or drop --baseline and read the report."
        )
    })
}

/// Run the task set. Writes `<out>/results.json`, appends one ledger line, and
/// (with `--baseline`) prints the comparison.
pub async fn run(opts: RunOptions) -> Result<RunOutcome, String> {
    if opts.repeats == 0 {
        return Err("--repeats must be at least 1".to_string());
    }
    if opts.baseline.is_some() {
        if let Some(reason) = baseline_refusal(opts.repeats) {
            return Err(reason);
        }
    } else if opts.repeats < MIN_GATE_REPEATS {
        eprintln!(
            "warning: --repeats {} is below {}: this run reports noise and cannot gate a wave",
            opts.repeats, MIN_GATE_REPEATS
        );
    }
    let raw = std::fs::read_to_string(&opts.tasks_path)
        .map_err(|e| format!("cannot read tasks file {}: {e}", opts.tasks_path.display()))?;
    let tasks = tasks::parse_task_file(&raw)?;
    let task_set_hash = tasks::task_set_hash(&tasks);

    // The config the run boots: the same one `eval manifest` describes, so the
    // manifest hash in results.json is the hash of the harness that ran.
    let config = server::eval_config(opts.mock, &opts.project_root, opts.db.as_deref())?;
    let manifest_doc = manifest::build(&config);
    let manifest_hash = manifest_doc
        .get("hash")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    // A mock run has no provider model to name, and an empty string in the
    // ledger reads as "unknown model" - which is exactly the ambiguity the
    // manifest hash is there to remove. Say `mock` instead.
    let mock = config.mock_mode;
    let model = if mock {
        "mock".to_string()
    } else {
        config.model.clone()
    };
    let provider = config.provider.clone();
    let reasoning_effort = config.reasoning_effort.clone();

    std::fs::create_dir_all(&opts.eval_dir).map_err(|e| {
        format!(
            "cannot create the eval directory {}: {e}",
            opts.eval_dir.display()
        )
    })?;
    let run_id = new_run_id();
    let out_dir = opts
        .out_dir
        .clone()
        .unwrap_or_else(|| opts.eval_dir.join("runs").join(&run_id));
    std::fs::create_dir_all(&out_dir).map_err(|e| {
        format!(
            "cannot create the run directory {}: {e}",
            out_dir.display()
        )
    })?;

    // Before the server boot: elapsed_seconds is the real elapsed time of the
    // run, and the boot is part of it.
    let started = Instant::now();
    let server = EvalServer::start(config).await?;
    let client = HarnessClient::new(&server.base_url)
        .map_err(|e| format!("cannot build the eval client for {}: {e}", server.base_url))?;

    let plan = tasks::schedule(tasks.len(), opts.repeats, opts.seed);
    println!(
        "harness eval run {}: {} tasks x {} repeats = {} attempts (seed {}), server {}",
        run_id,
        tasks.len(),
        opts.repeats,
        plan.len(),
        opts.seed,
        server.base_url
    );

    let mut attempts: Vec<AttemptResult> = Vec::with_capacity(plan.len());
    for (index, (task_index, repeat)) in plan.iter().enumerate() {
        let task = &tasks[*task_index];
        let sandbox = out_dir
            .join("sandboxes")
            .join(sandbox_name(&task.id))
            .join(format!("r{repeat}"));
        prepare_sandbox(&sandbox)?;
        server::point_project_at(&server.state, &sandbox).await;

        let (attempt, stop_confirmed) = run_attempt(
            &client,
            task,
            *repeat,
            &sandbox,
            opts.deadline,
            opts.check_timeout,
        )
        .await;
        let cost = if attempt.cost_unknown {
            "cost unknown".to_string()
        } else {
            format!("${:.6}", attempt.estimated_cost_usd)
        };
        println!(
            "  [{}/{}] {:<24} r{}  {}  {:>6.3}s  tokens {:>6}  {}",
            index + 1,
            plan.len(),
            task.id,
            repeat,
            if attempt.passed { "pass" } else { "FAIL" },
            attempt.wall_seconds,
            attempt.prompt_tokens + attempt.completion_tokens,
            cost,
        );
        attempts.push(attempt);
        if !stop_confirmed && index + 1 < plan.len() {
            // The shared eval project is about to be repointed at the next
            // sandbox; a turn that never confirmed its stop could still write
            // into it. Refuse rather than grade a polluted directory.
            return Err(format!(
                "cannot confirm that the timed-out turn for task '{}' attempt {} stopped; refusing to repoint the sandbox for the next attempt",
                task.id,
                repeat + 1
            ));
        }
    }
    let elapsed = started.elapsed().as_secs_f64();
    server.abort();

    let (task_results, totals) = results::aggregate(attempts.clone(), elapsed);
    let run = RunResults {
        schema: RESULTS_SCHEMA.to_string(),
        run_id,
        generated_at: super::now_rfc3339(),
        manifest_hash: manifest_hash.clone(),
        task_set_hash: task_set_hash.clone(),
        model,
        provider,
        reasoning_effort,
        mock,
        seed: opts.seed,
        repeats: opts.repeats,
        tasks: task_results,
        totals: totals.clone(),
        attempts,
    };

    let results_path = out_dir.join("results.json");
    let json = serde_json::to_string_pretty(&run)
        .map_err(|e| format!("cannot serialise results: {e}"))?;
    std::fs::write(&results_path, json)
        .map_err(|e| format!("cannot write {}: {e}", results_path.display()))?;

    ledger::append(
        &opts.eval_dir.join("ledger.jsonl"),
        &LedgerEntry {
            manifest_hash,
            task_set_hash,
            model: run.model.clone(),
            passes: totals.passes,
            attempts: totals.attempts,
            prompt_tokens: totals.prompt_tokens,
            completion_tokens: totals.completion_tokens,
            cached_tokens: totals.cached_tokens,
            tokens: totals.total_tokens,
            estimated_cost_usd: totals.estimated_cost_usd,
            cost_unknown: totals.cost_unknown,
            wall_seconds: totals.total_wall_seconds,
            timestamp: super::now_rfc3339(),
            note: opts.note.clone(),
        },
    )?;

    println!(
        "  total: {}/{} passed, {:.3}s elapsed ({:.3}s in attempts), {} tokens, ${:.6}{}",
        totals.passes,
        totals.attempts,
        totals.elapsed_seconds,
        totals.total_wall_seconds,
        totals.total_tokens,
        totals.estimated_cost_usd,
        if totals.cost_unknown {
            " (cost incomplete: at least one attempt's cost is unknown)"
        } else {
            ""
        }
    );
    println!("  results: {}", results_path.display());

    let mut exit_code = 0;
    if let Some(baseline) = &opts.baseline {
        let baseline_path = super::resolve_run_path(baseline, &opts.eval_dir)?;
        let before = compare::load_run(&baseline_path)?;
        let cmp = compare::compare_with_gates(&before, &run, &opts.gates);
        println!("  against baseline '{}':", baseline);
        print!("{}", compare::render(&cmp));
        exit_code = cmp.exit_code();
    }

    Ok(RunOutcome {
        results: run,
        exit_code,
        results_path,
    })
}

/// Clear and recreate one attempt's sandbox.
///
/// The clear is not best-effort: a directory left over from an earlier attempt
/// (a file still locked on Windows is the usual way) would let the operator's
/// check grade artifacts this turn never produced. Failing the run is the
/// honest outcome; silently reusing the directory is a false pass.
pub(crate) fn prepare_sandbox(sandbox: &Path) -> Result<(), String> {
    if sandbox.exists() {
        std::fs::remove_dir_all(sandbox).map_err(|e| {
            format!(
                "cannot clear the attempt sandbox {}: {e}",
                sandbox.display()
            )
        })?;
    }
    std::fs::create_dir_all(sandbox)
        .map_err(|e| format!("cannot create the attempt sandbox {}: {e}", sandbox.display()))
}

/// Keep a task id a safe single path component on every OS.
fn sandbox_name(id: &str) -> String {
    let mut out: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() || out == "." || out == ".." {
        out = "task".to_string();
    }
    out
}

fn number(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// One attempt's shared deadline, checked around every request.
pub(crate) struct AttemptClock {
    at: Instant,
}

impl AttemptClock {
    pub(crate) fn new(budget: Duration) -> Self {
        Self {
            at: Instant::now() + budget,
        }
    }

    fn remaining(&self) -> Duration {
        self.at.saturating_duration_since(Instant::now())
    }

    fn expired(&self) -> bool {
        self.remaining().is_zero()
    }

    /// Run one request inside what is left of the budget.
    ///
    /// The HTTP client has a fixed 120 s per-request cap and no per-request
    /// override, so the remaining budget is applied by racing the future
    /// against it: the same effect, without editing the client.
    async fn within<T>(&self, fut: impl Future<Output = T>) -> Option<T> {
        let remaining = self.remaining();
        if remaining.is_zero() {
            return None;
        }
        tokio::time::timeout(remaining, fut).await.ok()
    }
}

/// Start one conversation, wait for its turn, price it, and grade it.
///
/// The bool is `stop_confirmed`: true unless the turn timed out and its stop
/// could not be observed, in which case the caller must not reuse the sandbox.
pub(crate) async fn run_attempt(
    client: &HarnessClient,
    task: &TaskSpec,
    repeat: usize,
    sandbox: &Path,
    deadline: Duration,
    check_timeout: Duration,
) -> (AttemptResult, bool) {
    let started = Instant::now();
    let clock = AttemptClock::new(deadline);

    let (session, start_timed_out) = match clock.within(client.start_conversation(&task.prompt)).await {
        None => (
            Err(format!(
                "the {}s attempt deadline expired while starting the conversation",
                deadline.as_secs()
            )),
            true,
        ),
        Some(Ok(value)) => {
            let id = value
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if id.is_empty() {
                (Err("the harness answered no session_id".to_string()), false)
            } else {
                (Ok(id), false)
            }
        }
        Some(Err(e)) => (Err(e.to_string()), false),
    };
    let session_id = match session {
        Ok(id) => id,
        Err(e) => {
            eprintln!(
                "task '{}' attempt {}: could not start a conversation: {e}",
                task.id,
                repeat + 1
            );
            return (
                AttemptResult {
                    task_id: task.id.clone(),
                    repeat,
                    session_id: String::new(),
                    passed: false,
                    timed_out: start_timed_out,
                    turn_status: if start_timed_out {
                        format!("deadline before start: {e}")
                    } else {
                        format!("start failed: {e}")
                    },
                    wall_seconds: results::round3(started.elapsed().as_secs_f64()),
                    turn_seconds: 0.0,
                    check_seconds: 0.0,
                    check_exit: None,
                    check_output: String::new(),
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    cached_tokens: 0,
                    estimated_cost_usd: 0.0,
                    // No session means no spend to fetch: zero is a measurement.
                    cost_unknown: false,
                    model_turns: 0,
                },
                // A start that TIMED OUT may still have created a session and
                // begun a turn (the request reached the server; only the answer
                // was late), and there is no id to stop it with. Claiming the
                // sandbox is safe would let that turn write into the next
                // attempt's directory, so refuse instead - the same rule as a
                // stop that could not be observed.
                !start_timed_out,
            );
        }
    };

    let wait = wait_for_turn(client, &session_id, &task.id, repeat, &clock, deadline).await;

    // Priced after the turn, from the session's own rollup: the ledger is
    // per-session, so this is exactly what THIS attempt spent. A failed or
    // timed-out fetch is marked, never recorded as a confident $0.00.
    let (cost, cost_unknown) = match clock.within(client.session_cost(&session_id)).await {
        Some(Ok(value)) => (value, false),
        Some(Err(e)) => {
            eprintln!(
                "task '{}' attempt {}: the cost fetch failed ({e}); the attempt is marked cost_unknown",
                task.id,
                repeat + 1
            );
            (Value::Null, true)
        }
        None => {
            eprintln!(
                "task '{}' attempt {}: the cost fetch did not answer inside the attempt deadline; the attempt is marked cost_unknown",
                task.id,
                repeat + 1
            );
            (Value::Null, true)
        }
    };

    // A timed-out turn is a failure even if the check would pass, so the check
    // is not run for it: it cannot change the result, it can spend the whole
    // check timeout past the deadline, and the turn may still be writing to
    // the sandbox it would grade.
    let check = if wait.timed_out {
        CheckOutcome {
            exit: None,
            output: "not run: the turn hit the attempt deadline".to_string(),
            seconds: 0.0,
        }
    } else {
        run_check(&task.check, sandbox, check_timeout).await
    };
    let passed = !wait.timed_out && check.exit == Some(0);

    (
        AttemptResult {
            task_id: task.id.clone(),
            repeat,
            session_id,
            passed,
            timed_out: wait.timed_out,
            turn_status: wait.status,
            wall_seconds: results::round3(started.elapsed().as_secs_f64()),
            turn_seconds: results::round3(wait.seconds),
            check_seconds: results::round3(check.seconds),
            check_exit: check.exit,
            check_output: check.output,
            prompt_tokens: number(&cost, "prompt_tokens"),
            completion_tokens: number(&cost, "completion_tokens"),
            cached_tokens: number(&cost, "cached_tokens"),
            estimated_cost_usd: cost
                .get("estimated_cost_usd")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            cost_unknown,
            model_turns: number(&cost, "model_turns"),
        },
        wait.stop_confirmed,
    )
}

/// What waiting for one turn produced.
pub(crate) struct TurnWait {
    pub(crate) status: String,
    pub(crate) timed_out: bool,
    pub(crate) seconds: f64,
    /// The stop was requested AND the session was seen out of `running`, so the
    /// sandbox cannot still be written to by this turn.
    pub(crate) stop_confirmed: bool,
}

/// Poll the session list until the turn leaves `running`, bounded by the
/// attempt clock.
pub(crate) async fn wait_for_turn(
    client: &HarnessClient,
    session_id: &str,
    task_id: &str,
    repeat: usize,
    clock: &AttemptClock,
    deadline: Duration,
) -> TurnWait {
    let started = Instant::now();
    loop {
        // Before the await: an exhausted budget must not even start a request.
        if clock.expired() {
            return stop_and_report(
                client,
                session_id,
                task_id,
                repeat,
                started,
                deadline,
                "the budget was gone before the next poll".to_string(),
            )
            .await;
        }
        let observed = match clock.within(client.list_sessions()).await {
            None => {
                return stop_and_report(
                    client,
                    session_id,
                    task_id,
                    repeat,
                    started,
                    deadline,
                    "the poll did not answer inside the deadline".to_string(),
                )
                .await
            }
            Some(Ok(list)) => match list.as_array().and_then(|rows| {
                rows.iter()
                    .find(|row| row.get("id").and_then(Value::as_str) == Some(session_id))
            }) {
                Some(session) => {
                    let status = session
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    if !crate::state::is_session_status_active(status) {
                        // The turn ended on its own: nothing is left to stop.
                        // `waiting` (a permission pause) is still active - the
                        // one shared definition, so a paused turn is never
                        // mistaken for a finished one.
                        return TurnWait {
                            status: status.to_string(),
                            timed_out: false,
                            seconds: started.elapsed().as_secs_f64(),
                            stop_confirmed: true,
                        };
                    }
                    format!("status '{status}'")
                }
                None => "no session row yet".to_string(),
            },
            Some(Err(e)) => format!("poll failed: {e}"),
        };
        // After the await: a response that used the whole budget is the last
        // one this attempt can afford.
        if clock.expired() {
            return stop_and_report(
                client,
                session_id,
                task_id,
                repeat,
                started,
                deadline,
                observed,
            )
            .await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The deadline path: say what was waited for, stop the turn, and confirm it.
async fn stop_and_report(
    client: &HarnessClient,
    session_id: &str,
    task_id: &str,
    repeat: usize,
    started: Instant,
    deadline: Duration,
    observed: String,
) -> TurnWait {
    eprintln!(
        "task '{}' attempt {}: waited {}s for the turn to finish (deadline {}s, last seen: {}) - stopping it and recording a failure",
        task_id,
        repeat + 1,
        started.elapsed().as_secs(),
        deadline.as_secs(),
        observed
    );
    // Bounded too: a stop against a wedged server must not hang the run.
    match tokio::time::timeout(STOP_TIMEOUT, client.stop_session(session_id)).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => eprintln!(
            "task '{}' attempt {}: the stop request failed ({e}); confirming anyway",
            task_id,
            repeat + 1
        ),
        Err(_) => eprintln!(
            "task '{}' attempt {}: the stop request did not answer within {}s; confirming anyway",
            task_id,
            repeat + 1,
            STOP_TIMEOUT.as_secs()
        ),
    }
    let stop_confirmed = confirm_stopped(client, session_id).await;
    if !stop_confirmed {
        eprintln!(
            "task '{}' attempt {}: could not confirm the turn left 'running' within {}s; its sandbox must not be reused",
            task_id,
            repeat + 1,
            STOP_CONFIRM_TIMEOUT.as_secs()
        );
    }
    TurnWait {
        status: "deadline".to_string(),
        timed_out: true,
        seconds: started.elapsed().as_secs_f64(),
        stop_confirmed,
    }
}

/// Wait until the stopped session is no longer `running`, bounded and named.
///
/// False means the session still looked alive when the bound expired (or the
/// list never answered), which is exactly when the caller must not repoint the
/// shared eval project at a new sandbox.
async fn confirm_stopped(client: &HarnessClient, session_id: &str) -> bool {
    let at = Instant::now() + STOP_CONFIRM_TIMEOUT;
    loop {
        let remaining = at.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        if let Ok(Ok(list)) = tokio::time::timeout(remaining, client.list_sessions()).await {
            if let Some(rows) = list.as_array() {
                match rows
                    .iter()
                    .find(|row| row.get("id").and_then(Value::as_str) == Some(session_id))
                {
                    // Gone from the list: it cannot still be running.
                    None => return true,
                    Some(session) => {
                        let status = session.get("status").and_then(Value::as_str);
                        if matches!(status, Some(s) if !crate::state::is_session_status_active(s)) {
                            return true;
                        }
                    }
                }
            }
        }
        // A transport error or a hung list keeps trying until the bound; the
        // caller treats expiry as "not confirmed".
        tokio::time::sleep(STOP_CONFIRM_POLL).await;
    }
}

/// What the operator's check answered.
struct CheckOutcome {
    exit: Option<i32>,
    output: String,
    seconds: f64,
}

/// Run the check command in the sandbox, bounded.
///
/// Windows checks run under PowerShell because that is the shell the harness's
/// own prompt names as the host environment; Unix checks run under `sh -c`.
/// The output is kept for the results file and never handed to the model.
async fn run_check(command: &str, cwd: &Path, timeout: Duration) -> CheckOutcome {
    let started = Instant::now();
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-NonInteractive", "-Command", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    };
    cmd.current_dir(cwd)
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            return CheckOutcome {
                exit: None,
                output: format!("cannot start the check shell: {e}"),
                seconds: started.elapsed().as_secs_f64(),
            }
        }
    };
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(output)) => {
            let mut text = String::from_utf8_lossy(&output.stdout).to_string();
            let err = String::from_utf8_lossy(&output.stderr);
            if !err.trim().is_empty() {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&err);
            }
            CheckOutcome {
                exit: output.status.code(),
                output: tail(&text, 2000),
                seconds: started.elapsed().as_secs_f64(),
            }
        }
        Ok(Err(e)) => CheckOutcome {
            exit: None,
            output: format!("the check could not be awaited: {e}"),
            seconds: started.elapsed().as_secs_f64(),
        },
        Err(_) => CheckOutcome {
            // Dropping the future kills the child (`kill_on_drop`).
            exit: None,
            output: format!(
                "the check did not exit within {}s (check-timeout)",
                timeout.as_secs()
            ),
            seconds: started.elapsed().as_secs_f64(),
        },
    }
}

/// The last `limit` characters, on a char boundary.
fn tail(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut start = text.len() - limit;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    format!("...{}", &text[start..])
}
