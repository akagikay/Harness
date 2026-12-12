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
// The server binds 8080 by default, and api::DEFAULT_BASE is the same
// number - a CLI default on another port connected to nothing on a stock
// install. One constant, so the three cannot drift again.
const DEFAULT_URL: &str = deepseek_harness_rs::api::DEFAULT_BASE;

/// Flags that consume the next argument. One list feeds both the parser and the
/// "did you mean" suggestion on an unknown flag, so the two cannot drift.
const VALUE_FLAGS: &[&str] = &[
    "--url",
    "--token",
    "--user",
    "--password",
    "--name",
    "--capabilities",
    "--ttl-secs",
    "--mode",
    "--tasks",
    "--out",
    "--eval-dir",
    "--repeats",
    "--seed",
    "--deadline-secs",
    "--check-timeout-secs",
    "--note",
    "--baseline",
    "--run",
    "--db",
    "--project",
    "--max-cost-usd",
    "--min-task-pass-rate",
    "--fail-on-time-regression",
];

/// Flags that stand alone.
const SWITCH_FLAGS: &[&str] = &["--remote", "--mock", "--force"];

/// Flags answered before the parser runs, listed here only so an unknown-flag
/// suggestion can point at them.
const PRE_PARSED_FLAGS: &[&str] = &["--help", "-h", "--version", "-V"];

fn out(s: &str) {
    println!("{s}");
    let _ = std::io::stdout().flush();
}

fn err_line(s: &str) {
    eprintln!("{s}");
    let _ = std::io::stderr().flush();
}

/// Every flag the parser accepts, including the ones handled before it.
fn known_flags() -> impl Iterator<Item = &'static str> {
    VALUE_FLAGS
        .iter()
        .chain(SWITCH_FLAGS)
        .chain(PRE_PARSED_FLAGS)
        .copied()
}

/// Plain Levenshtein distance over chars. Flags are short, so the table is tiny.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitute = prev[j] + usize::from(ca != cb);
            cur[j + 1] = substitute.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// The known flag closest to `raw`, so an unknown-flag error names the fix and
/// not only the mistake. Dashes are stripped first: `--prot` and `-prot` are the
/// same typo. Beyond two edits the suggestion would be noise, so it is dropped.
fn suggest_flag(raw: &str) -> Option<&'static str> {
    let raw = raw.trim_start_matches('-');
    let mut best: Option<(&'static str, usize)> = None;
    for known in known_flags() {
        let distance = edit_distance(raw, known.trim_start_matches('-'));
        if best.map_or(true, |(_, best_distance)| distance < best_distance) {
            best = Some((known, distance));
        }
    }
    best.filter(|(_, distance)| *distance <= 2)
        .map(|(known, _)| known)
}

/// A parse refusal: `run` prints both lines through `refuse`.
#[derive(Debug)]
struct UsageError {
    problem: String,
    fix: String,
}

impl UsageError {
    fn new(problem: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            problem: problem.into(),
            fix: fix.into(),
        }
    }
}

/// Refuse with the shape every binary shares: what is wrong, then the one
/// command that fixes it. Usage errors exit 2.
fn refuse(problem: &str, fix: &str) -> ! {
    err_line(&format!("harness-cli: {problem}"));
    err_line(&format!("  {fix}"));
    std::process::exit(2);
}

/// The one help surface: printed to stdout by `--help`/`-h`, to stderr when the
/// binary is run with no arguments. Every command and flag the parser accepts is
/// listed here, and nothing it does not.
fn help_text() -> String {
    format!(
        "harness-cli {} - drive this harness from a terminal, as a specific account\n\n\
         USAGE:\n\
         \x20 harness-cli [GLOBAL FLAGS] <command> [args]\n\n\
         GLOBAL FLAGS (any position, before or after the command):\n\
         \x20 --url <URL>              Harness base URL (env HARNESS_CLI_URL; default: {DEFAULT_URL})\n\
         \x20 --token <TOKEN>          Account API key (env HARNESS_CLI_TOKEN). Prefer the env:\n\
         \x20                          a token in argv is visible in the process listing.\n\
         \x20 --version, -V            Print version and exit\n\
         \x20 --help, -h               Print this help and exit\n\n\
         IDENTITY:\n\
         \x20 whoami                              who the token belongs to, and what it may do\n\
         \x20 login --user <U> --password <P>      sign in as an account and print the token to export\n\
         \x20 key list                            this account's API keys\n\
         \x20 key create [--name <N>] [--capabilities <A,B>] [--ttl-secs <S>]\n\
         \x20                                     mint a scoped key (the key is shown once)\n\n\
         CONVERSATIONS:\n\
         \x20 sessions                            list conversations\n\
         \x20 start <task>                        start a conversation and its first turn\n\
         \x20 say <session_id> <content> [--mode queue|steer]\n\
         \x20                                     send a follow-up; steer redirects the turn in flight\n\
         \x20 status <session_id>                 history + queue + swarm + cost in one call\n\
         \x20 stop <session_id>                   stop the turn in flight\n\
         \x20 compact <session_id>                compact the session's context\n\n\
         SUBAGENTS AND THE QUEUE:\n\
         \x20 swarm <session_id>                  the subagent board\n\
         \x20 subagents <session_id>              the live subagents, as a table\n\
         \x20 subagent stop <session_id> <sub_id> stop one (spawn is the agent's own tool, not an API)\n\
         \x20 queue <session_id>                  the prompt queue\n\
         \x20 unqueue <session_id> <queue_id>     remove a queued prompt\n\
         \x20 queue-steer <session_id> <queue_id> promote a queued prompt to steer\n\n\
         MODELS AND COST:\n\
         \x20 models [--remote]                   available models\n\
         \x20 model select <provider_id> [model]  select the active model\n\
         \x20 cost                                the install's token ledger\n\n\
         EVAL (no token needed: each command starts its own ephemeral loopback server):\n\
         \x20 eval manifest [--mock]              the active harness manifest (hashed, deterministic)\n\
         \x20 eval run --tasks <F> [--repeats <N>] [--out <D>] [--seed <S>] [--note <T>]\n\
         \x20          [--baseline <NAME>] [--mock] [--deadline-secs <S>] [--check-timeout-secs <S>]\n\
         \x20          [--max-cost-usd <X>] [--min-task-pass-rate <P>] [--fail-on-time-regression <PCT>]\n\
         \x20                                     run a JSONL task set and record time/tokens/cost\n\
         \x20 eval compare <before> <after> [--max-cost-usd <X>] [--min-task-pass-rate <P>]\n\
         \x20          [--fail-on-time-regression <PCT>]\n\
         \x20                                     pass-rate + time/cost deltas; exit 1 only when quality\n\
         \x20                                     is worse or a gate trips\n\
         \x20 eval baseline --name <NAME> [--run <F>] [--force]\n\
         \x20                                     record a run as a named baseline\n\
         \x20 --db <FILE>                        harness.db to read (default: the operator's harness.db)\n\
         \x20 --project <DIR>                    workspace the manifest identifies (default: the eval dir)\n\
         \x20 --eval-dir <DIR>                   where results, the ledger and baselines live (default: ./eval)\n\n\
         EXIT CODES:\n\
         \x20 0 ok; 1 the command failed; 2 usage error or an eval gate refusal\n",
        env!("CARGO_PKG_VERSION")
    )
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
    err_line("harness-cli: no token, so there is nothing to authenticate as");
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
        Err(e) => refuse(
            &format!("cannot build an HTTP client: {e}"),
            "check --url / HARNESS_CLI_URL: it must be a valid http(s) URL",
        ),
    }
}

fn dump(v: &serde_json::Value) {
    out(&serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string()));
}

async fn run() -> Result<(), String> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.iter().any(|a| a == "--help" || a == "-h") {
        out(&help_text());
        return Ok(());
    }
    if argv.iter().any(|a| a == "--version" || a == "-V") {
        out(&format!("harness-cli {}", env!("CARGO_PKG_VERSION")));
        return Ok(());
    }
    if argv.is_empty() {
        err_line(&help_text());
        return Ok(());
    }

    // Flags in any position, then the command, then positionals. See `parse_args`
    // for why the first version of this parser was wrong.
    let parsed = match parse_args(argv) {
        Ok(a) => a,
        Err(e) => refuse(&e.problem, &e.fix),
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
    // `--remote` selects the remote model list; it is carried on `Args` so the
    // parser validates it rather than silently ignoring an unknown flag, and
    // the `models` command reads THIS, never argv again.
    let remote = parsed.remote;

    match cmd.as_str() {
        // ---- identity ----
        "login" => {
            let u = user.clone().unwrap_or_else(|| {
                refuse(
                    "login needs --user",
                    "harness-cli login --user <you> --password '<password>'",
                )
            });
            let p = password.clone().unwrap_or_else(|| {
                refuse(
                    "login needs --password",
                    "harness-cli login --user <you> --password '<password>'",
                )
            });
            let mut c = match HarnessClient::new(resolve_url(url_flag.as_ref())) {
                Ok(c) => c,
                Err(e) => refuse(
                    &format!("cannot build an HTTP client: {e}"),
                    "check --url / HARNESS_CLI_URL: it must be a valid http(s) URL",
                ),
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
                        out("This is the only time the key is shown. Export it:");
                        out(&format!("    export {ENV_TOKEN}={raw}"));
                    }
                }
                _ => refuse(
                    "key needs a subcommand",
                    "usage: harness-cli key list | key create [--name N] [--capabilities A,B] [--ttl-secs S]",
                ),
            }
        }

        // ---- conversations ----
        "sessions" => {
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.list_sessions().await.map_err(|e| e.to_string())?);
        }
        "start" => {
            let task = rest.join(" ").trim().to_string();
            if task.is_empty() {
                refuse("start needs a task", "usage: harness-cli start <task>");
            }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.start_conversation(&task).await.map_err(|e| e.to_string())?);
        }
        "say" => {
            let sid = rest.first().cloned().unwrap_or_default();
            let content = rest.iter().skip(1).cloned().collect::<Vec<_>>().join(" ");
            if sid.is_empty() || content.is_empty() {
                refuse(
                    "say needs a <session_id> and <content>",
                    "usage: harness-cli say <session_id> <content> [--mode queue|steer]",
                );
            }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.send_message(&sid, &content, &mode).await.map_err(|e| e.to_string())?);
        }
        "status" => {
            let sid = rest.first().cloned().unwrap_or_default();
            if sid.is_empty() {
                refuse("status needs a <session_id>", "usage: harness-cli status <session_id>");
            }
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
            if sid.is_empty() {
                refuse("stop needs a <session_id>", "usage: harness-cli stop <session_id>");
            }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.stop_session(&sid).await.map_err(|e| e.to_string())?);
        }
        "compact" => {
            let sid = rest.first().cloned().unwrap_or_default();
            if sid.is_empty() {
                refuse("compact needs a <session_id>", "usage: harness-cli compact <session_id>");
            }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.compact_session(&sid).await.map_err(|e| e.to_string())?);
        }
        "swarm" => {
            let sid = rest.first().cloned().unwrap_or_default();
            if sid.is_empty() {
                refuse("swarm needs a <session_id>", "usage: harness-cli swarm <session_id>");
            }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.session_swarm(&sid).await.map_err(|e| e.to_string())?);
        }
        // ---- subagents and the queue ----
        "subagents" => {
            let sid = rest.first().cloned().unwrap_or_default();
            if sid.is_empty() {
                refuse("subagents needs a <session_id>", "usage: harness-cli subagents <session_id>");
            }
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
                refuse(
                    "subagent needs the 'stop' direction",
                    "usage: harness-cli subagent stop <session_id> <sub_id>  (spawn is the agent's job)",
                );
            }
            let sid = rest.get(1).cloned().unwrap_or_default();
            let sub = rest.get(2).cloned().unwrap_or_default();
            if sid.is_empty() || sub.is_empty() {
                refuse(
                    "subagent stop needs a <session_id> and <sub_id>",
                    "usage: harness-cli subagent stop <session_id> <sub_id>",
                );
            }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.stop_subagent(&sid, &sub).await.map_err(|e| e.to_string())?);
        }
        "queue" => {
            let sid = rest.first().cloned().unwrap_or_default();
            if sid.is_empty() {
                refuse("queue needs a <session_id>", "usage: harness-cli queue <session_id>");
            }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.session_queue(&sid).await.map_err(|e| e.to_string())?);
        }

        // ---- models and cost ----
        "models" => {
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&if remote {
                c.list_remote_models().await
            } else {
                c.list_models().await
            }.map_err(|e| e.to_string())?);
        }
        "model" if rest.first().map(|s| s.as_str()) == Some("select") => {
            let pid = rest.get(1).cloned().unwrap_or_default();
            let model = rest.get(2).cloned();
            if pid.is_empty() {
                refuse("model select needs a <provider_id>", "usage: harness-cli model select <provider_id> [model]");
            }
            let c = connect(resolve_token(token_flag.as_ref()), url_flag.as_ref());
            dump(&c.activate_provider(&pid, model.as_deref()).await.map_err(|e| e.to_string())?);
        }
        "model" => refuse("model needs a subcommand", "usage: harness-cli model select <provider_id> [model]"),
        "unqueue" => {
            let sid = rest.first().cloned().unwrap_or_default();
            let qid = rest.get(1).cloned().unwrap_or_default();
            if sid.is_empty() || qid.is_empty() {
                refuse(
                    "unqueue needs a <session_id> and <queue_id>",
                    "usage: harness-cli unqueue <session_id> <queue_id>  (get the id from: harness-cli queue <session_id>)",
                );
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
                refuse(
                    "queue-steer needs a <session_id> and <queue_id>",
                    "usage: harness-cli queue-steer <session_id> <queue_id>",
                );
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
                        refuse(
                            "eval run needs --tasks <file>",
                            "usage: harness-cli eval run --tasks <file> [--repeats N] [--out DIR] [--seed S] [--note T] [--baseline NAME] [--mock]",
                        )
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
                        refuse(
                            "eval compare needs <before>",
                            "usage: harness-cli eval compare <before.json|baseline-name> <after.json|baseline-name>",
                        )
                    });
                    let after = rest.get(2).cloned().unwrap_or_else(|| {
                        refuse(
                            "eval compare needs <after>",
                            "usage: harness-cli eval compare <before.json|baseline-name> <after.json|baseline-name>",
                        )
                    });
                    eval::commands::compare_command(&before, &after, &eval_dir, &gates)?
                }
                "baseline" => {
                    if !parsed.name_set {
                        refuse(
                            "eval baseline needs --name <n>",
                            "usage: harness-cli eval baseline --name <n> [--run <results.json>] [--force]",
                        );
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
                _ => refuse(
                    "eval needs a subcommand",
                    "usage: harness-cli eval manifest | run --tasks FILE ... | compare <before> <after> | baseline --name <n>",
                ),
            };
            if code != 0 {
                // The exit code IS the gate: a wave can run compare in CI and
                // fail on a run that is strictly worse in quality (1), a
                // configured ceiling (1), or a comparison with no defensible
                // verdict (2).
                std::process::exit(code);
            }
        }

        other => refuse(
            &format!("unknown command '{other}'"),
            "run `harness-cli --help` for the command list",
        ),
    }
    Ok(())
}

/// Normalise a capability name into the API's snake_case form.
///
/// The API rejects an unknown name outright with a 400 that lists the valid ones,
/// so "RunAgent" and "View" are not typos the caller should have to guess at -
/// they are the shape a human writes. `RunAgent` -> `run_agent`, `VIEW` ->
/// `view`, `APIKey` -> `api_key`. Anything already snake_case is unchanged, and
/// anything unrecognised is passed through untouched so the API's own error
/// names it rather than this layer inventing a second list that would drift.
fn normalise_capability(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let mut out = String::with_capacity(trimmed.len() + 4);
    for (i, ch) in chars.iter().enumerate() {
        if ch.is_uppercase() {
            // A word boundary is "lower/digit then upper" (RunAgent) or the end
            // of an acronym before a new word (APIKey -> api_key), never every
            // letter of an acronym (VIEW must stay view, not v_i_e_w).
            let after_word = i > 0 && (chars[i - 1].is_lowercase() || chars[i - 1].is_numeric());
            let acronym_end = i > 0
                && chars[i - 1].is_uppercase()
                && chars.get(i + 1).map_or(false, |next| next.is_lowercase());
            if after_word || acronym_end {
                out.push('_');
            }
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        } else {
            out.push(*ch);
        }
    }
    out
}

#[derive(Debug)]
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

/// A flag's value, parsed into the type the flag promises.
///
/// The old `v.parse().ok()` turned a typo into a silent default: `--ttl-secs
/// one-day` minted a key that never expires and `--repeats nope` ran one repeat.
/// A flag that was given must be honoured or refused, never quietly dropped.
fn number<T: std::str::FromStr>(flag: &str, raw: &str, expected: &str) -> Result<T, UsageError> {
    raw.parse().map_err(|_| {
        UsageError::new(
            format!("invalid {flag} '{raw}': expected {expected}"),
            format!("pass {flag} <{expected}>; run `harness-cli --help` for the accepted forms"),
        )
    })
}

/// Parse the command line so that global flags work in EITHER position.
///
/// The first draft took `argv[0]` as the command and only read flags after it, so
/// `harness-cli --url X whoami` was rejected as an unknown command - which is
/// where a user reaches for a global flag first, and where the tests did. So the
/// flags are pulled out wherever they appear, and the first bare token is the
/// command. Everything left is positional.
fn parse_args(raw: Vec<String>) -> Result<Args, UsageError> {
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

    let mut i = 0;
    while i < raw.len() {
        let a = raw[i].clone();
        if VALUE_FLAGS.contains(&a.as_str()) {
            // A flag's value is the next token even when it looks like a flag:
            // `--note --mock` is a note, not a mock flag.
            let Some(v) = raw.get(i + 1).cloned() else {
                return Err(UsageError::new(
                    format!("{a} needs a value"),
                    format!("pass it as {a} <value>; run `harness-cli --help` for the accepted flags"),
                ));
            };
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
                        .map(normalise_capability)
                        .filter(|s| !s.is_empty())
                        .collect();
                }
                "--ttl-secs" => ttl = Some(number(&a, &v, "whole seconds")?),
                "--mode" => mode = v,
                "--tasks" => tasks = Some(v),
                "--out" => out = Some(v),
                "--eval-dir" => eval_dir = Some(v),
                "--repeats" => repeats = Some(number(&a, &v, "a repeat count")?),
                "--seed" => seed = Some(number(&a, &v, "an integer seed")?),
                "--deadline-secs" => deadline = Some(number(&a, &v, "whole seconds")?),
                "--check-timeout-secs" => check_timeout = Some(number(&a, &v, "whole seconds")?),
                "--note" => note = v,
                "--baseline" => baseline = Some(v),
                "--run" => run_source = Some(v),
                "--db" => db = Some(v),
                "--project" => project = Some(v),
                "--max-cost-usd" => max_cost_usd = Some(number(&a, &v, "a dollar amount")?),
                "--min-task-pass-rate" => {
                    let rate: f64 = number(&a, &v, "a fraction 0..=1")?;
                    if !(0.0..=1.0).contains(&rate) {
                        return Err(UsageError::new(
                            format!("invalid --min-task-pass-rate '{v}': expected a fraction 0..=1"),
                            "pass --min-task-pass-rate 0.0..=1.0; run `harness-cli --help` for the eval flags",
                        ));
                    }
                    min_task_pass_rate = Some(rate)
                }
                "--fail-on-time-regression" => {
                    fail_on_time_regression = Some(number(&a, &v, "a percentage")?)
                }
                _ => unreachable!("VALUE_FLAGS and this match must list the same flags"),
            }
            continue;
        }
        if SWITCH_FLAGS.contains(&a.as_str()) {
            match a.as_str() {
                "--remote" => remote = true,
                "--mock" => mock = true,
                "--force" => force = true,
                _ => unreachable!("SWITCH_FLAGS and this match must list the same flags"),
            }
            i += 1;
            continue;
        }
        if a.starts_with('-') {
            let fix = match suggest_flag(&a) {
                Some(known) => format!(
                    "did you mean '{known}'? Run `harness-cli --help` for the accepted flags"
                ),
                None => "run `harness-cli --help` for the accepted flags".to_string(),
            };
            return Err(UsageError::new(format!("unknown flag '{a}'"), fix));
        }
        if command.is_none() {
            command = Some(a);
        } else {
            positional.push(a);
        }
        i += 1;
    }

    // `--mode` is documented as queue|steer, so a third word is refused here
    // rather than sent to the API to fail there.
    if !matches!(mode.as_str(), "queue" | "steer") {
        return Err(UsageError::new(
            format!("invalid --mode '{mode}': expected queue or steer"),
            "pass --mode queue or --mode steer; run `harness-cli --help` for the accepted flags",
        ));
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

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(argv: &[&str]) -> Result<Args, UsageError> {
        parse_args(argv.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn global_flags_work_before_and_after_the_command() {
        // The first parser took argv[0] as the command, so this exact shape was
        // rejected as an unknown command.
        let before = parse(&["--url", "http://x", "whoami"]).expect("--url before the command");
        assert_eq!(before.command, "whoami");
        assert_eq!(before.url.as_deref(), Some("http://x"));
        let after = parse(&["whoami", "--url", "http://x"]).expect("--url after the command");
        assert_eq!(after.command, "whoami");
        assert_eq!(after.url.as_deref(), Some("http://x"));
    }

    #[test]
    fn remote_reaches_the_parsed_args() {
        // `models` used to re-read argv for --remote while the parsed field sat
        // in a dead `_remote` binding; this pins the field the command reads.
        assert!(parse(&["models", "--remote"]).expect("--remote is a switch").remote);
        assert!(!parse(&["models"]).expect("models without --remote").remote);
    }

    #[test]
    fn unknown_flags_name_the_closest_known_flag() {
        let err = parse(&["--urll", "http://x", "whoami"]).expect_err("--urll is not a flag");
        assert!(err.problem.contains("--urll"), "{}", err.problem);
        assert!(err.fix.contains("--url"), "{}", err.fix);
        // Far enough from anything real: no misleading suggestion.
        let err = parse(&["--frobnicate"]).expect_err("--frobnicate is not a flag");
        assert!(!err.fix.contains("did you mean"), "{}", err.fix);
    }

    #[test]
    fn a_value_flag_without_a_value_is_refused() {
        let err = parse(&["--url"]).expect_err("--url needs a value");
        assert!(err.problem.contains("--url"), "{}", err.problem);
    }

    #[test]
    fn a_bad_number_is_refused_instead_of_silently_defaulted() {
        // --ttl-secs was parse().ok(): a typo minted a key that never expires.
        let err = parse(&["key", "create", "--ttl-secs", "one-day"]).expect_err("not a number");
        assert!(err.problem.contains("--ttl-secs"), "{}", err.problem);
        assert_eq!(
            parse(&["key", "create", "--ttl-secs", "3600"])
                .expect("a number is accepted")
                .ttl,
            Some(3600)
        );
        // The same silent default was on the eval's repeat count.
        assert!(parse(&["eval", "run", "--repeats", "nope"]).is_err());
    }

    #[test]
    fn mode_is_validated_against_the_two_real_modes() {
        assert_eq!(parse(&["say", "s", "hi"]).expect("default mode").mode, "queue");
        assert!(parse(&["say", "s", "hi", "--mode", "steer"]).is_ok());
        let err = parse(&["say", "s", "hi", "--mode", "teleport"]).expect_err("not a mode");
        assert!(err.problem.contains("teleport"), "{}", err.problem);
    }

    #[test]
    fn name_set_distinguishes_a_given_name_from_the_default() {
        assert!(!parse(&["eval", "baseline"]).expect("no --name").name_set);
        let named = parse(&["eval", "baseline", "--name", "wave-1"]).expect("--name");
        assert!(named.name_set);
        assert_eq!(named.name, "wave-1");
    }

    #[test]
    fn capability_names_normalise_to_the_api_snake_case() {
        assert_eq!(normalise_capability("RunAgent"), "run_agent");
        assert_eq!(normalise_capability("View"), "view");
        // An acronym is one word, not one word per letter.
        assert_eq!(normalise_capability("VIEW"), "view");
        assert_eq!(normalise_capability("APIKey"), "api_key");
        // Already snake_case is unchanged, and an unknown name is passed
        // through for the API's own error to name.
        assert_eq!(normalise_capability("run_agent"), "run_agent");
        assert_eq!(normalise_capability("NotACapability"), "not_a_capability");
    }
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        err_line(&format!("harness-cli: {e}"));
        std::process::exit(1);
    }
}
