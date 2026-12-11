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
//! A hung wait is the failure mode the harness has paid for before, so none of
//! them is an unbounded `await`.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::process::Command;

use crate::api::HarnessClient;

use super::compare;
use super::ledger::{self, LedgerEntry};
use super::manifest;
use super::results::{self, AttemptResult, RunResults, RESULTS_SCHEMA};
use super::server::{self, EvalServer};
use super::tasks::{self, TaskSpec};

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
    /// results.json path) at the end, and exit 1 if quality regressed.
    pub baseline: Option<String>,
    pub deadline: Duration,
    pub check_timeout: Duration,
    pub mock: bool,
    /// Where `ledger.jsonl` and `baselines/` live (`eval/` by default).
    pub eval_dir: PathBuf,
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

/// Run the task set. Writes `<out>/results.json`, appends one ledger line, and
/// (with `--baseline`) prints the comparison.
pub async fn run(opts: RunOptions) -> Result<RunOutcome, String> {
    if opts.repeats == 0 {
        return Err("--repeats must be at least 1".to_string());
    }
    let raw = std::fs::read_to_string(&opts.tasks_path)
        .map_err(|e| format!("cannot read tasks file {}: {e}", opts.tasks_path.display()))?;
    let tasks = tasks::parse_task_file(&raw)?;
    let task_set_hash = tasks::task_set_hash(&tasks);

    // The config the run boots: the same one `eval manifest` describes, so the
    // manifest hash in results.json is the hash of the harness that ran.
    let config = server::eval_config(opts.mock);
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

    let started = Instant::now();
    let mut attempts: Vec<AttemptResult> = Vec::with_capacity(plan.len());
    for (index, (task_index, repeat)) in plan.iter().enumerate() {
        let task = &tasks[*task_index];
        let sandbox = out_dir
            .join("sandboxes")
            .join(sandbox_name(&task.id))
            .join(format!("r{repeat}"));
        let _ = std::fs::remove_dir_all(&sandbox);
        std::fs::create_dir_all(&sandbox).map_err(|e| {
            format!("cannot create the attempt sandbox {}: {e}", sandbox.display())
        })?;
        server::point_project_at(&server.state, &sandbox).await;

        let attempt = run_attempt(
            &client,
            task,
            *repeat,
            &sandbox,
            opts.deadline,
            opts.check_timeout,
        )
        .await;
        println!(
            "  [{}/{}] {:<24} r{}  {}  {:>6.3}s  tokens {:>6}  ${:.6}",
            index + 1,
            plan.len(),
            task.id,
            repeat,
            if attempt.passed { "pass" } else { "FAIL" },
            attempt.wall_seconds,
            attempt.prompt_tokens + attempt.completion_tokens,
            attempt.estimated_cost_usd,
        );
        attempts.push(attempt);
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
            wall_seconds: totals.total_wall_seconds,
            timestamp: super::now_rfc3339(),
            note: opts.note.clone(),
        },
    )?;

    println!(
        "  total: {}/{} passed, {:.3}s elapsed ({:.3}s in attempts), {} tokens, ${:.6}",
        totals.passes,
        totals.attempts,
        totals.elapsed_seconds,
        totals.total_wall_seconds,
        totals.total_tokens,
        totals.estimated_cost_usd
    );
    println!("  results: {}", results_path.display());

    let mut exit_code = 0;
    if let Some(baseline) = &opts.baseline {
        let baseline_path = super::resolve_run_path(baseline, &opts.eval_dir)?;
        let before = compare::load_run(&baseline_path)?;
        let cmp = compare::compare(&before, &run);
        println!("  against baseline '{}':", baseline);
        print!("{}", compare::render(&cmp));
        exit_code = cmp.verdict.exit_code();
    }

    Ok(RunOutcome {
        results: run,
        exit_code,
        results_path,
    })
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

/// Start one conversation, wait for its turn, price it, and grade it.
async fn run_attempt(
    client: &HarnessClient,
    task: &TaskSpec,
    repeat: usize,
    sandbox: &Path,
    deadline: Duration,
    check_timeout: Duration,
) -> AttemptResult {
    let started = Instant::now();
    let session = match client.start_conversation(&task.prompt).await {
        Ok(value) => {
            let id = value
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if id.is_empty() {
                Err("the harness answered no session_id".to_string())
            } else {
                Ok(id)
            }
        }
        Err(e) => Err(e.to_string()),
    };
    let session_id = match session {
        Ok(id) => id,
        Err(e) => {
            eprintln!(
                "task '{}' attempt {}: could not start a conversation: {e}",
                task.id,
                repeat + 1
            );
            return AttemptResult {
                task_id: task.id.clone(),
                repeat,
                session_id: String::new(),
                passed: false,
                timed_out: false,
                turn_status: format!("start failed: {e}"),
                wall_seconds: results::round3(started.elapsed().as_secs_f64()),
                turn_seconds: 0.0,
                check_seconds: 0.0,
                check_exit: None,
                check_output: String::new(),
                prompt_tokens: 0,
                completion_tokens: 0,
                cached_tokens: 0,
                estimated_cost_usd: 0.0,
                model_turns: 0,
            };
        }
    };

    let (turn_status, timed_out, turn_seconds) =
        wait_for_turn(client, &session_id, &task.id, repeat, deadline).await;

    // Priced after the turn, from the session's own rollup: the ledger is
    // per-session, so this is exactly what THIS attempt spent.
    let cost = client
        .session_cost(&session_id)
        .await
        .unwrap_or(Value::Null);

    let check = run_check(&task.check, sandbox, check_timeout).await;
    // A timed-out turn is a failure even if the check would pass: the harness
    // did not finish the job, and counting a late artifact as a win would make
    // the deadline meaningless.
    let passed = !timed_out && check.exit == Some(0);

    AttemptResult {
        task_id: task.id.clone(),
        repeat,
        session_id,
        passed,
        timed_out,
        turn_status,
        wall_seconds: results::round3(started.elapsed().as_secs_f64()),
        turn_seconds: results::round3(turn_seconds),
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
        model_turns: number(&cost, "model_turns"),
    }
}

/// Poll the session list until the turn leaves `running`, bounded by `deadline`.
///
/// Returns `(terminal status, timed out, seconds)`. On the deadline the session
/// is stopped (best effort, itself bounded) and the caller records a failure.
async fn wait_for_turn(
    client: &HarnessClient,
    session_id: &str,
    task_id: &str,
    repeat: usize,
    deadline: Duration,
) -> (String, bool, f64) {
    let started = Instant::now();
    loop {
        // What this poll saw, kept for the deadline message: a timeout says
        // WHAT it was waiting for and what the last answer was.
        let observed = match client.list_sessions().await {
            Ok(list) => match list.as_array().and_then(|rows| {
                rows.iter().find(|row| {
                    row.get("id").and_then(Value::as_str) == Some(session_id)
                })
            }) {
                Some(session) => {
                    let status = session
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    if status != "running" {
                        return (status.to_string(), false, started.elapsed().as_secs_f64());
                    }
                    format!("status '{status}'")
                }
                None => "no session row yet".to_string(),
            },
            Err(e) => format!("poll failed: {e}"),
        };
        if started.elapsed() >= deadline {
            eprintln!(
                "task '{}' attempt {}: waited {}s for the turn to finish (deadline {}s, last seen: {}) - stopping it and recording a failure",
                task_id,
                repeat + 1,
                started.elapsed().as_secs(),
                deadline.as_secs(),
                observed
            );
            // Bounded too: a stop against a wedged server must not hang the run.
            let _ = tokio::time::timeout(Duration::from_secs(5), client.stop_session(session_id)).await;
            return ("deadline".to_string(), true, started.elapsed().as_secs_f64());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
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
