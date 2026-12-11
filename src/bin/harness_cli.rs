//! `harness-cli` - drive this harness from a terminal, as a specific account.
//!
//! The web tray and the built-in console are two surfaces that already exist;
//! this is the third, for the cases they do not cover: scripting, CI, another
//! agent's `bash`, and a human who would rather type than click.
//!
//! The one thing this binary must get right is that it does not acquire
//! authority it was not given. It takes a **per-account** credential and sends
//! every request with it, so every call is authorised by the same capability
//! checks the web UI goes through. A key minted with one scope cannot be used to
//! do more through this CLI than through the UI, which is what makes a third
//! surface safe to add.
//!
//! There is no "just use it locally" mode here on purpose. A credential-less
//! loopback caller is `LocalTrusted` - full admin - so a CLI that quietly omitted
//! the token would be an unauthenticated admin door on every machine the harness
//! runs on. Instead it refuses, and tells you the one call that fixes it.

use deepseek_harness_rs::api::HarnessClient;
use deepseek_harness_rs::eval;
use std::io::Write;

const ENV_TOKEN: &str = "HARNESS_CLI_TOKEN";
const ENV_URL: &str = "HARNESS_CLI_URL";
const DEFAULT_URL: &str = "http://127.0.0.1:4096";

fn out(s: &str) {
    println!("{s}");
    let _ = std::io::stdout().flush();
}

fn err_line(s: &str) {
    eprintln!("{s}");
    let _ = std::io::stderr().flush();
}

/// The credential comes from the flag first, then the environment. Never from
/// argv beyond the flag: a token on the command line is visible in the process
/// listing on Windows, so the documented path is the environment.
fn resolve_token(flag: Option<&String>) -> Option<String> {
    flag.cloned()
        .or_else(|| std::env::var(ENV_TOKEN).ok())
        .filter(|t| !t.trim().is_empty())
}

fn resolve_url(flag: Option<&String>) -> String {
    flag.cloned()
        .or_else(|| std::env::var(ENV_URL).ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_URL.to_string())
}

/// Refuse, with the one command that fixes it.
fn refuse_no_token() -> ! {
    err_line("No token, so nothing to authenticate as.");
    err_line("");
    err_line("This CLI deliberately does NOT fall back to running unauthenticated:");
    err_line("on this machine an unauthenticated caller is LocalTrusted - full admin -");
    err_line("so a CLI that simply omitted the token would be an open admin door.");
    err_line("");
    err_line("Mint a scoped key for your account and export it:");
    err_line("    harness-cli login --user you --password '...'    # or use an existing token:");
    err_line("    export HARNESS_CLI_TOKEN=hsk_...");
    err_line("");
    err_line("Or mint one against a harness you can already reach:");
    err_line("    harness-cli key create --name cli --capabilities RunAgent,View     (or snake_case: run_agent,view)");
    std::process::exit(2);
}

fn connect(token: Option<String>, url: Option<&String>) -> HarnessClient {
    let token = token.unwrap_or_else(|| refuse_no_token());
    match HarnessClient::new(resolve_url(url)) {
        Ok(c) => c.with_token(Some(token)),
        Err(e) => {
            err_line(&format!("cannot build an HTTP client: {e}"));
            std::process::exit(2);
        }
    }
}

fn dump(v: &serde_json::Value) {
    out(&serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string()));
}

async fn run() -> Result<(), String> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() {
        err_line("usage: harness-cli <command> [args]");
        err_line("");
        err_line("  whoami                              who the token belongs to, and what it may do");
        err_line("  login [--user U] [--password P]     sign in as an account, set HARNESS_CLI_TOKEN");
        err_line("  key list | key create [--name N] [--capabilities A,B] [--ttl-secs S]");
        err_line("  sessions [--limit N]               list conversations");
        err_line("  start <task>                        start a conversation and its first turn");
        err_line("  say <session_id> <content> [--mode queue|steer]");
        err_line("  status <session_id>                 history + queue + swarm + cost in one call");
        err_line("  stop <session_id> | compact <session_id>");
        err_line("  swarm <session_id>                  the subagent board");
        err_line("  subagents <session_id>              the live subagents, as a table");
        err_line("  subagent stop <session_id> <sub_id> stop one  (spawn is the agent's job)");
        err_line("  queue <session_id>                  the prompt queue");
        err_line("  unqueue <session_id> <queue_id>     remove a queued prompt");
        err_line("  queue-steer <session_id> <queue_id> promote a queued prompt to steer");
        err_line("  models [--remote]                  available models");
        err_line("  model select <provider_id> <model>  select the active model");
        err_line("  cost                                the install's token ledger");
        err_line("");
        err_line("  eval manifest [--mock] [--db F] [--project D]  the active harness manifest (hashed, deterministic)");
        err_line("  eval run --tasks F [--repeats N] [--out D] [--seed S] [--note T]");
        err_line("           [--baseline NAME] [--mock] [--deadline-secs S] [--check-timeout-secs S]");
        err_line("           [--db F] [--project D] [--max-cost-usd X] [--min-task-pass-rate P]");
        err_line("           [--fail-on-time-regression PCT]");
        err_line("                                     run a JSONL task set and record time/tokens/cost");
        err_line("  eval compare <before> <after> [--max-cost-usd X] [--min-task-pass-rate P]");
        err_line("           [--fail-on-time-regression PCT]");
        err_line("                                     pass-rate + time/cost deltas; exit 1 only when quality is worse or a gate trips");
        err_line("  eval baseline --name NAME [--run F] [--force] record a run as a named baseline");
        err_line("  (eval reads the server's persisted config from its harness.db; --db names another)");
        err_line("  (eval commands start their own ephemeral loopback server; no token is needed)");
        return Ok(());
    }

    // Flags in any position, then the command, then positionals. See `parse_args`
    // for why the first version of this parser was wrong.
    let parsed = match parse_args(argv) {
        Ok(a) => a,
        Err(e) => {
            err_line(&e);
            std::process::exit(2);
        }
    };
    let cmd = parsed.command.clone();
    let url_flag = parsed.url.clone();
    let token_flag = parsed.token.clone();
    let rest: Vec<String> = parsed.positional.clone();
    let caps: Vec<String> = parsed.caps.clone();
    let ttl = parsed.ttl;
    let mode = parsed.mode.clone();
    let name = parsed.name.clone();
    let user = parsed.user.clone();
    let password = parsed.password.clone();
    // `--remote` selects the remote model list; the flag is carried on `Args` so the
// parser validates it rather than silently ignoring an unknown flag, and the
// `models` command re-reads it from the environment-independent parse result.
let _remote = parsed.remote;

    match cmd.as_str() {
        // ---- identity ----
        "login" => {
            let u = user.clone().unwrap_or_else(|| {
                err_line("--user is required");
                std::process::exit(2);
            });
            let p = password.clone().unwrap_or_else(|| {
                err_line("--password is required");
                std::process::exit(2);
            });
            let mut c = match HarnessClient::new(resolve_url(url_flag.as_ref())) {
                Ok(c) => c,
                Err(e) => { err_line(&format!("{e}")); std::process::exit(2); }
            };
            match c.login(&u, &p).await {
                Ok(token) => {
                    out(&format!("Signed in as '{u}'. Export this and the CLI will use it:"));
                    out(&format!("    export {ENV_TOKEN}={token}"));
                    dump(&c.me().await.unwrap_or(serde_json::Value::Null));
                }
                Err(e) => { err_line(&format!("login failed: {e}")); std::process::exit(1); }
            }
        }
        "whoami" => {
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.me().await.map_err(|e| e.to_string())?);
        }
        "key" => {
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            match rest.first().map(|s| s.as_str()) {
                Some("list") => dump(&c.list_api_keys().await.map_err(|e| e.to_string())?),
                Some("create") => {
                    // A key is minted with EXACTLY the capabilities asked for, and a
                    // key never exceeds its account's role. Minting a narrow key here
                    // and using it below is the intended loop for scripting.
                    let caps: Vec<String> = caps.iter().map(|c| normalise_capability(c)).filter(|c| !c.is_empty()).collect();
                    let v = c.create_api_key(&name, &caps, ttl).await.map_err(|e| e.to_string())?;
                    dump(&v);
                    let raw = v.get("key").and_then(|k| k.as_str()).unwrap_or("");
                    if !raw.is_empty() {
                        out("");
                        out(&format!("This is the only time the key is shown. Export it:"));
                        out(&format!("    export {ENV_TOKEN}={raw}"));
                    }
                }
                _ => { err_line("usage: harness-cli key list | key create [--name N] [--capabilities A,B] [--ttl-secs S]"); std::process::exit(2); }
            }
        }

        // ---- conversations ----
        "sessions" => {
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.list_sessions().await.map_err(|e| e.to_string())?);
        }
        "start" => {
            let task = rest.join(" ").trim().to_string();
            if task.is_empty() { err_line("usage: harness-cli start <task>"); std::process::exit(2); }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.start_conversation(&task).await.map_err(|e| e.to_string())?);
        }
        "say" => {
            let sid = rest.first().cloned().unwrap_or_default();
            let content = rest.iter().skip(1).cloned().collect::<Vec<_>>().join(" ");
            if sid.is_empty() || content.is_empty() {
                err_line("usage: harness-cli say <session_id> <content> [--mode queue|steer]");
                std::process::exit(2);
            }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.send_message(&sid, &content, &mode).await.map_err(|e| e.to_string())?);
        }
        "status" => {
            let sid = rest.first().cloned().unwrap_or_default();
            if sid.is_empty() { err_line("usage: harness-cli status <session_id>"); std::process::exit(2); }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            // One call, four sources: a client asking "is my turn done" should not
            // need four round trips, and the answer differs depending on which of
            // them you read.
            let history = c.history(&sid).await.unwrap_or(serde_json::Value::Null);
            let queue = c.session_queue(&sid).await.unwrap_or(serde_json::Value::Null);
            let swarm = c.session_swarm(&sid).await.unwrap_or(serde_json::Value::Null);
            let cost = c.session_cost(&sid).await.unwrap_or(serde_json::Value::Null);
            dump(&serde_json::json!({
                "session_id": sid, "history": history, "queue": queue, "swarm": swarm, "cost": cost,
            }));
        }
        "stop" => {
            let sid = rest.first().cloned().unwrap_or_default();
            if sid.is_empty() { err_line("usage: harness-cli stop <session_id>"); std::process::exit(2); }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.stop_session(&sid).await.map_err(|e| e.to_string())?);
        }
        "compact" => {
            let sid = rest.first().cloned().unwrap_or_default();
            if sid.is_empty() { err_line("usage: harness-cli compact <session_id>"); std::process::exit(2); }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.compact_session(&sid).await.map_err(|e| e.to_string())?);
        }
        "swarm" => {
            let sid = rest.first().cloned().unwrap_or_default();
            if sid.is_empty() { err_line("usage: harness-cli swarm <session_id>"); std::process::exit(2); }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.session_swarm(&sid).await.map_err(|e| e.to_string())?);
        }
        // ---- subagents and the queue ----
        "subagents" => {
            let sid = rest.first().cloned().unwrap_or_default();
            if sid.is_empty() { err_line("usage: harness-cli subagents <session_id>"); std::process::exit(2); }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            let swarm = c.session_subagents(&sid).await.map_err(|e| e.to_string())?;
            // Print the subagents as a table if there are any: a raw JSON dump is
            // correct but it is not readable, and this command exists to be typed by
            // a human who wants to know who is running.
            let subs = swarm.get("subagents").and_then(|s| s.as_array());
            match subs {
                None => out("  (the swarm reports no subagent list)"),
                Some(list) if list.is_empty() => out("  (no subagents registered on this session)"),
                Some(list) => {
                    out(&format!("  {:<20} {:<10} {}", "ID", "STATUS", "ROLE"));
                    for s in list {
                        out(&format!(
                            "  {:<20} {:<10} {}",
                            s.get("id").and_then(|v| v.as_str()).unwrap_or("?"),
                            s.get("status").and_then(|v| v.as_str()).unwrap_or("?"),
                            s.get("role").and_then(|v| v.as_str()).unwrap_or("?"),
                        ));
                    }
                }
            }
        }
        "subagent" => {
            // `stop` is the only subagent direction the API exposes. There is no
            // spawn route: the swarm is populated by the agent's own
            // `invoke_subagent` tool, and a CLI that offered `spawn` would be
            // describing a call that does not exist.
            if rest.first().map(|s| s.as_str()) != Some("stop") {
                err_line("usage: harness-cli subagent stop <session_id> <sub_id>");
                err_line("  (spawning is not an API capability: the agent's invoke_subagent tool does it)");
                std::process::exit(2);
            }
            let sid = rest.get(1).cloned().unwrap_or_default();
            let sub = rest.get(2).cloned().unwrap_or_default();
            if sid.is_empty() || sub.is_empty() {
                err_line("usage: harness-cli subagent stop <session_id> <sub_id>");
                std::process::exit(2);
            }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.stop_subagent(&sid, &sub).await.map_err(|e| e.to_string())?);
        }
        "queue" => {
            let sid = rest.first().cloned().unwrap_or_default();
            if sid.is_empty() { err_line("usage: harness-cli queue <session_id>"); std::process::exit(2); }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.session_queue(&sid).await.map_err(|e| e.to_string())?);
        }

        // ---- models and cost ----
        "models" => {
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            let remote = std::env::args().any(|a| a == "--remote");
            dump(&if remote {
                c.list_remote_models().await
            } else {
                c.list_models().await
            }.map_err(|e| e.to_string())?);
        }
        "model" if rest.first().map(|s| s.as_str()) == Some("select") => {
            let pid = rest.get(1).cloned().unwrap_or_default();
            let model = rest.get(2).cloned();
            if pid.is_empty() { err_line("usage: harness-cli model select <provider_id> [model]"); std::process::exit(2); }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.activate_provider(&pid, model.as_deref()).await.map_err(|e| e.to_string())?);
        }
        "unqueue" => {
            let sid = rest.first().cloned().unwrap_or_default();
            let qid = rest.get(1).cloned().unwrap_or_default();
            if sid.is_empty() || qid.is_empty() {
                err_line("usage: harness-cli unqueue <session_id> <queue_id>");
                err_line("  get the queue_id from: harness-cli queue <session_id>");
                std::process::exit(2);
            }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.remove_queued(&sid, &qid).await.map_err(|e| e.to_string())?);
        }
        "queue-steer" => {
            // Promote a queued prompt against the turn in flight, instead of
            // waiting for it to reach the front of the queue.
            let sid = rest.first().cloned().unwrap_or_default();
            let qid = rest.get(1).cloned().unwrap_or_default();
            if sid.is_empty() || qid.is_empty() {
                err_line("usage: harness-cli queue-steer <session_id> <queue_id>");
                std::process::exit(2);
            }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.steer_queued(&sid, &qid).await.map_err(|e| e.to_string())?);
        }
        "cost" => {
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.install_cost().await.map_err(|e| e.to_string())?);
        }

        // ---- the eval loop ----
        //
        // Deliberately a subcommand of THIS binary rather than a new one: the
        // eval is a tool an operator reaches for in the same breath as `start`
        // and `cost`, and `harness` itself is the server binary whose argv is
        // server flags. The logic lives in `eval::commands` / `eval::runner`;
        // this arm only parses and maps exit codes.
        //
        // No token is required here because eval does not talk to a remote
        // harness: it boots an ephemeral loopback server in-process (see
        // `eval::server`), so the CLI's "never run unauthenticated" rule does
        // not apply - there is no other machine to authenticate to.
        "eval" => {
            let eval_dir = std::path::PathBuf::from(
                parsed.eval_dir.clone().unwrap_or_else(|| "eval".to_string()),
            );
            // The manifest's identity is an explicit project, never the CWD:
            // `--project` names the workspace, and when it is omitted the eval
            // directory is the eval's own workspace.
            let project_root = std::path::PathBuf::from(
                parsed
                    .project
                    .clone()
                    .unwrap_or_else(|| eval_dir.to_string_lossy().into_owned()),
            );
            let db = parsed
                .db
                .clone()
                .map(std::path::PathBuf::from)
                .unwrap_or_else(eval::server::default_db_path);
            let gates = eval::compare::Gates {
                max_cost_usd: parsed.max_cost_usd,
                min_task_pass_rate: parsed.min_task_pass_rate,
                fail_on_time_regression_pct: parsed.fail_on_time_regression,
            };
            let code = match rest.first().map(|s| s.as_str()).unwrap_or("") {
                "manifest" => {
                    eval::commands::manifest_command(parsed.mock, &project_root, Some(&db))?;
                    0
                }
                "run" => {
                    let tasks_path = parsed.tasks.clone().unwrap_or_else(|| {
                        err_line("usage: harness-cli eval run --tasks <file> [--repeats N] [--out DIR] [--seed S] [--note T] [--baseline NAME] [--mock]");
                        std::process::exit(2);
                    });
                    let repeats = parsed.repeats.unwrap_or(1);
                    if parsed.baseline.is_some() {
                        if let Some(reason) = eval::runner::baseline_refusal(repeats) {
                            err_line(&reason);
                            std::process::exit(2);
                        }
                    }
                    let outcome = eval::runner::run(eval::runner::RunOptions {
                        tasks_path: std::path::PathBuf::from(tasks_path),
                        repeats,
                        out_dir: parsed.out.clone().map(std::path::PathBuf::from),
                        seed: parsed.seed.unwrap_or(42),
                        note: parsed.note.clone(),
                        baseline: parsed.baseline.clone(),
                        deadline: std::time::Duration::from_secs(
                            parsed.deadline.unwrap_or(900),
                        ),
                        check_timeout: std::time::Duration::from_secs(
                            parsed.check_timeout.unwrap_or(120),
                        ),
                        mock: parsed.mock,
                        eval_dir: eval_dir.clone(),
                        project_root,
                        db: Some(db),
                        gates,
                    })
                    .await?;
                    out(&format!("results: {}", outcome.results_path.display()));
                    out(&format!("ledger:  {}", eval_dir.join("ledger.jsonl").display()));
                    outcome.exit_code
                }
                "compare" => {
                    let before = rest.get(1).cloned().unwrap_or_else(|| {
                        err_line("usage: harness-cli eval compare <before.json|baseline-name> <after.json|baseline-name>");
                        std::process::exit(2);
                    });
                    let after = rest.get(2).cloned().unwrap_or_else(|| {
                        err_line("usage: harness-cli eval compare <before.json|baseline-name> <after.json|baseline-name>");
                        std::process::exit(2);
                    });
                    eval::commands::compare_command(&before, &after, &eval_dir, &gates)?
                }
                "baseline" => {
                    if !parsed.name_set {
                        err_line("usage: harness-cli eval baseline --name <n> [--run <results.json>] [--force]");
                        std::process::exit(2);
                    }
                    let dest = eval::commands::baseline_command(
                        &parsed.name,
                        parsed.run_source.as_deref(),
                        &eval_dir,
                        parsed.force,
                    )?;
                    out(&format!("baseline: {}", dest.display()));
                    0
                }
                _ => {
                    err_line("usage: harness-cli eval manifest | run --tasks FILE ... | compare <before> <after> | baseline --name <n>");
                    std::process::exit(2);
                }
            };
            if code != 0 {
                // The exit code IS the gate: a wave can run compare in CI and
                // fail on a run that is strictly worse in quality (1), a
                // configured ceiling (1), or a comparison with no defensible
                // verdict (2).
                std::process::exit(code);
            }
        }

        other => {
            err_line(&format!("unknown command '{other}'"));
            err_line("run `harness-cli` with no arguments for the list");
            std::process::exit(2);
        }
    }
    Ok(())
}

/// Normalise a capability name into the API's snake_case form.
///
/// The API rejects an unknown name outright with a 400 that lists the valid ones,
/// so "RunAgent" and "View" are not typos the caller should have to guess at -
/// they are the shape a human writes. `RunAgent` -> `run_agent`, `VIEW` ->
/// `view`. Anything already snake_case is unchanged, and anything unrecognised
/// is passed through untouched so the API's own error names it rather than this
/// layer inventing a second list that would drift.
fn normalise_capability(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(trimmed.len() + 4);
    for (i, ch) in trimmed.chars().enumerate() {
        if ch.is_uppercase() {
            if i != 0 {
                out.push('_');
            }
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

struct Args {
    command: String,
    positional: Vec<String>,
    url: Option<String>,
    token: Option<String>,
    user: Option<String>,
    password: Option<String>,
    name: String,
    caps: Vec<String>,
    ttl: Option<i64>,
    mode: String,
    remote: bool,
    // ---- eval flags ----
    tasks: Option<String>,
    out: Option<String>,
    eval_dir: Option<String>,
    repeats: Option<usize>,
    seed: Option<u64>,
    deadline: Option<u64>,
    check_timeout: Option<u64>,
    note: String,
    baseline: Option<String>,
    run_source: Option<String>,
    mock: bool,
    // ---- eval context and gates ----
    db: Option<String>,
    project: Option<String>,
    force: bool,
    max_cost_usd: Option<f64>,
    min_task_pass_rate: Option<f64>,
    fail_on_time_regression: Option<f64>,
    /// Whether `--name` was actually given: `eval baseline` must not record a
    /// baseline called "harness-cli" just because that is the key default.
    name_set: bool,
}

/// Parse the command line so that global flags work in EITHER position.
///
/// The first draft took `argv[0]` as the command and only read flags after it, so
/// `harness-cli --url X whoami` was rejected as an unknown command - which is
/// where a user reaches for a global flag first, and where the tests did. So the
/// flags are pulled out wherever they appear, and the first bare token is the
/// command. Everything left is positional.
fn parse_args(raw: Vec<String>) -> Result<Args, String> {
    let mut url: Option<String> = None;
    let mut token: Option<String> = None;
    let mut user: Option<String> = None;
    let mut password: Option<String> = None;
    let mut name = "harness-cli".to_string();
    let mut caps: Vec<String> = Vec::new();
    let mut ttl: Option<i64> = None;
    let mut mode = "queue".to_string();
    let mut remote = false;
    let mut tasks: Option<String> = None;
    let mut out: Option<String> = None;
    let mut eval_dir: Option<String> = None;
    let mut repeats: Option<usize> = None;
    let mut seed: Option<u64> = None;
    let mut deadline: Option<u64> = None;
    let mut check_timeout: Option<u64> = None;
    let mut note = String::new();
    let mut baseline: Option<String> = None;
    let mut run_source: Option<String> = None;
    let mut mock = false;
    let mut db: Option<String> = None;
    let mut project: Option<String> = None;
    let mut force = false;
    let mut max_cost_usd: Option<f64> = None;
    let mut min_task_pass_rate: Option<f64> = None;
    let mut fail_on_time_regression: Option<f64> = None;
    let mut name_set = false;
    let mut command: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();

    // Flags that consume a value, so the reader is not tripped up by a value that
    // happens to look like another flag.
    fn takes_value(flag: &str) -> bool {
        matches!(
            flag,
            "--url"
                | "--token"
                | "--user"
                | "--password"
                | "--name"
                | "--capabilities"
                | "--ttl-secs"
                | "--mode"
                | "--tasks"
                | "--out"
                | "--eval-dir"
                | "--repeats"
                | "--seed"
                | "--deadline-secs"
                | "--check-timeout-secs"
                | "--note"
                | "--baseline"
                | "--run"
                | "--db"
                | "--project"
                | "--max-cost-usd"
                | "--min-task-pass-rate"
                | "--fail-on-time-regression"
        )
    }

    let mut i = 0;
    while i < raw.len() {
        let a = raw[i].clone();
        if takes_value(&a) {
            let v = raw.get(i + 1).cloned();
            if v.is_none() {
                return Err(format!("{a} needs a value"));
            }
            let v = v.unwrap();
            i += 2;
            match a.as_str() {
                "--url" => url = Some(v),
                "--token" => token = Some(v),
                "--user" => user = Some(v),
                "--password" => password = Some(v),
                "--name" => {
                    name = v;
                    name_set = true;
                }
                "--capabilities" => {
                    caps = v
                        .split(',')
                        .map(|s| normalise_capability(s))
                        .filter(|s| !s.is_empty())
                        .collect();
                }
                "--ttl-secs" => ttl = v.parse().ok(),
                "--mode" => mode = v,
                "--tasks" => tasks = Some(v),
                "--out" => out = Some(v),
                "--eval-dir" => eval_dir = Some(v),
                "--repeats" => repeats = v.parse().ok(),
                "--seed" => seed = v.parse().ok(),
                "--deadline-secs" => deadline = v.parse().ok(),
                "--check-timeout-secs" => check_timeout = v.parse().ok(),
                "--note" => note = v,
                "--baseline" => baseline = Some(v),
                "--run" => run_source = Some(v),
                "--db" => db = Some(v),
                "--project" => project = Some(v),
                "--max-cost-usd" => {
                    max_cost_usd = Some(v.parse::<f64>().map_err(|_| {
                        format!("invalid --max-cost-usd '{v}': expected a dollar amount")
                    })?)
                }
                "--min-task-pass-rate" => {
                    let rate = v.parse::<f64>().map_err(|_| {
                        format!("invalid --min-task-pass-rate '{v}': expected a fraction 0..=1")
                    })?;
                    if !(0.0..=1.0).contains(&rate) {
                        return Err(format!(
                            "invalid --min-task-pass-rate '{v}': expected a fraction 0..=1"
                        ));
                    }
                    min_task_pass_rate = Some(rate)
                }
                "--fail-on-time-regression" => {
                    fail_on_time_regression = Some(v.parse::<f64>().map_err(|_| {
                        format!("invalid --fail-on-time-regression '{v}': expected a percentage")
                    })?)
                }
                _ => unreachable!(),
            }
            continue;
        }
        if a == "--remote" {
            remote = true;
            i += 1;
            continue;
        }
        if a == "--mock" {
            mock = true;
            i += 1;
            continue;
        }
        if a == "--force" {
            force = true;
            i += 1;
            continue;
        }
        if a.starts_with("--") {
            return Err(format!("unknown flag '{a}'"));
        }
        if command.is_none() {
            command = Some(a);
        } else {
            positional.push(a);
        }
        i += 1;
    }

    Ok(Args {
        command: command.unwrap_or_default(),
        positional,
        url,
        token,
        user,
        password,
        name,
        caps,
        ttl,
        mode,
        remote,
        tasks,
        out,
        eval_dir,
        repeats,
        seed,
        deadline,
        check_timeout,
        note,
        baseline,
        run_source,
        mock,
        db,
        project,
        force,
        max_cost_usd,
        min_task_pass_rate,
        fail_on_time_regression,
        name_set,
    })
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        err_line(&format!("{e}"));
        std::process::exit(1);
    }
}
