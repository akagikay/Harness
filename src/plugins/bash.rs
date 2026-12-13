use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::time::timeout;

use super::contract::{
    OutputContract, ToolContract, ToolFailureMode, ToolFieldSpec, ToolPermission,
};
use super::{SessionToolContext, ToolPlugin};
use crate::state::ProcessRegistryHandle;

pub struct BashPlugin;

/// Lower/upper bounds applied to the caller-supplied `timeout_secs` so a hostile
/// or malformed argument can neither disable the timeout nor stall a session.
pub(crate) const MIN_TIMEOUT_SECS: u64 = 1;
pub(crate) const MAX_TIMEOUT_SECS: u64 = 600;
pub(crate) const DEFAULT_TIMEOUT_SECS: u64 = 30;

/// Hard per-stream byte budget for captured stdout/stderr. A chatty command
/// therefore cannot grow unbounded harness memory.
const MAX_STREAM_BYTES: usize = 1_000_000;

/// Clamp an optional `timeout_secs` argument into the supported range.
pub(crate) fn clamp_timeout_secs(requested: Option<u64>) -> u64 {
    requested
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
        .clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS)
}

/// Read at most `cap` bytes from `reader`, reporting whether more bytes remained.
async fn read_capped<R>(reader: R, cap: usize) -> (Vec<u8>, bool)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buf = Vec::new();
    // Read one extra byte so we can tell "exactly at the cap" from "truncated".
    let mut limited = reader.take(cap as u64 + 1);
    if limited.read_to_end(&mut buf).await.is_err() {
        return (buf, false);
    }
    if buf.len() > cap {
        buf.truncate(cap);
        (buf, true)
    } else {
        (buf, false)
    }
}

/// Decode a byte-capped stream, appending a visible notice when truncated.
fn decode_capped(bytes: &[u8], truncated: bool, cap: usize, label: &str) -> String {
    let mut text = String::from_utf8_lossy(bytes).into_owned();
    if truncated {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&format!("[truncated: {} exceeded {} bytes]", label, cap));
    }
    text
}

/// Where a spawned shell is recorded, when a live [`AppState`] is in reach.
///
/// A tool call without a harness state (the unit tests, an embedded registry)
/// still runs the shell - it just has nowhere to list it.
struct ShellTracking {
    processes: ProcessRegistryHandle,
    session_id: Option<String>,
    tool_call_id: Option<String>,
}

/// Record the shell's exit (or survival) and whatever it left behind.
///
/// Runs on every exit path - success, timeout, and a reap that timed out - so
/// no shell can return from the tool while its entry still claims to be
/// running. Discovery happens only once the shell itself is reaped: while it
/// is alive, its children are its business, and the running shell entry
/// already covers them.
async fn settle_tracked(
    tracking: Option<&ShellTracking>,
    tracked: Option<(u64, u32)>,
    exit_code: Option<i32>,
    shell_still_alive: bool,
    sandbox: &Path,
) {
    let (Some(tracking), Some((id, pid))) = (tracking, tracked) else {
        return;
    };
    let mut registry = tracking.processes.lock().await;
    if shell_still_alive {
        registry.mark_background(id);
    } else {
        registry.mark_exited(id, exit_code);
        registry.discover_survivors(
            pid,
            &sandbox.display().to_string(),
            tracking.session_id.as_deref(),
        );
    }
}

/// Spawn the shell in `sandbox`, capture bounded stdout/stderr, and honour the
/// timeout.
///
/// HONEST SANDBOX: `current_dir(sandbox)` only sets the *working directory*.
/// The spawned shell inherits the harness process's privileges and is NOT
/// contained: it can `cd` to and read/write any absolute path on the machine,
/// and reach the network. That is why the tool is declared
/// `ShellOrNetwork` and requires approval in Safe mode, and why every
/// invocation is logged (see `BashPlugin::execute`).
///
/// When `tracking` is present, the shell is registered in the harness process
/// registry at spawn and the entry is settled before this returns.
async fn execute_shell(
    command_str: &str,
    timeout_secs: u64,
    sandbox: &Path,
    tracking: Option<&ShellTracking>,
) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("powershell");
        c.arg("-NoProfile").arg("-NonInteractive").arg("-Command").arg(command_str);
        c
    };

    #[cfg(not(target_os = "windows"))]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.arg("-c").arg(command_str);
        c
    };

    // The child must not inherit the harness's own credentials. Round 12 measured it
    // live: a single `bash` call read `HARNESS_MASTER_KEY` (the AES key for every
    // provider key in harness.db) straight out of `$env:`, along with
    // `MODEL_API_KEY`, `MODEL_API_BASE` and `HARNESS_AUTH_TOKEN` - so one shell call
    // obtains both the key and the DB path and can decrypt the lot. The tool's own
    // description says it is "NOT sandboxed, full privileges", which is honest about
    // reading files; it never mentioned that every credential arrives for free.
    //
    // A blanket `env_clear()` was tried for MCP and rejected - it starves legitimate
    // children (`npx`, Node) of what they need to start - so this is the same
    // targeted denylist instead: the harness's own secrets leave, the environment a
    // shell actually needs (PATH, SystemRoot, TEMP, USERPROFILE) stays.
    const SECRET_ENV: &[&str] = &[
        "HARNESS_AUTH_TOKEN",
        "HARNESS_MASTER_KEY",
        "MODEL_API_KEY",
        "MODEL_API_BASE",
        "TINYFISH_API_KEY",
    ];
    for name in SECRET_ENV {
        cmd.env_remove(name);
    }
    for (name, _) in std::env::vars() {
        let upper = name.to_ascii_uppercase();
        let looks_secret = upper.ends_with("API_KEY")
            || upper.ends_with("_TOKEN")
            || upper.ends_with("SECRET")
            || upper.ends_with("PASSWORD")
            || upper.ends_with("_CREDENTIAL")
            || upper.ends_with("CREDENTIALS");
        let is_lookup = upper == "PATH" || upper == "PATHEXT" || upper.contains("SYSTEMROOT");
        if looks_secret && !is_lookup {
            cmd.env_remove(&name);
        }
    }

    // Its own process group on Unix, so a child the shell leaves behind is
    // still recognisable after the shell is reaped (see
    // `ProcessRegistry::discover_survivors`). Windows has no process groups;
    // there the parent pid survives the parent, and that is the handle used.
    #[cfg(unix)]
    cmd.process_group(0);

    cmd.current_dir(sandbox)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        // Never leave an orphan/zombie shell behind if the future is dropped
        // (cancellation, session teardown, or a timeout bail-out below).
        .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Err(format!("Failed to spawn process: {}", e)),
    };

    // Register the shell the moment it exists: everything below can return
    // early, and an early return that forgot the registry would leave a shell
    // running with no record of it.
    let tracked: Option<(u64, u32)> = match (tracking, child.id()) {
        (Some(tracking), Some(pid)) => {
            let mut registry = tracking.processes.lock().await;
            Some((
                registry.register(
                    pid,
                    command_str,
                    &sandbox.display().to_string(),
                    tracking.session_id.clone(),
                    tracking.tool_call_id.clone(),
                    false,
                ),
                pid,
            ))
        }
        _ => None,
    };

    // Detach the pipes from the child so the reads do not borrow it: this
    // keeps the child killable (and reapable) once the timeout expires.
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    // Read both pipes concurrently under a hard byte budget; sequential
    // reads could deadlock when the child fills the unread pipe.
    let capture = async {
        let stdout_fut = async {
            let (bytes, truncated) = match stdout_pipe {
                Some(pipe) => read_capped(pipe, MAX_STREAM_BYTES).await,
                None => (Vec::new(), false),
            };
            decode_capped(&bytes, truncated, MAX_STREAM_BYTES, "stdout")
        };
        let stderr_fut = async {
            let (bytes, truncated) = match stderr_pipe {
                Some(pipe) => read_capped(pipe, MAX_STREAM_BYTES).await,
                None => (Vec::new(), false),
            };
            decode_capped(&bytes, truncated, MAX_STREAM_BYTES, "stderr")
        };
        tokio::join!(stdout_fut, stderr_fut)
    };

    let (stdout, stderr) = match timeout(Duration::from_secs(timeout_secs), capture).await {
        Ok(pair) => pair,
        Err(_) => {
            let _ = child.kill().await;
            // Reap so the killed shell does not linger as a zombie.
            let _ = child.wait().await;
            // The shell is gone but its children are not: a daemon started by
            // the timed-out command is still running, and the operator must
            // still be able to see and stop it.
            settle_tracked(tracking, tracked, None, false, sandbox).await;
            return Err(format!("Command timed out after {} seconds.", timeout_secs));
        }
    };

    // Bound the reap as well: a command that closed its pipes but never exits
    // must not pin the tool (the outer harness timeout would only cancel us).
    let status = match timeout(Duration::from_secs(5), child.wait()).await {
        Ok(Ok(status)) => Some(status),
        Ok(Err(_)) => None,
        Err(_) => {
            let _ = child.kill().await;
            child.wait().await.ok()
        }
    };
    // `wait` reaped it in every branch above unless it errored; in that one
    // case the shell may still be alive, and the record must say so rather
    // than claim an exit that did not happen.
    let shell_still_alive = status.is_none()
        && child
            .try_wait()
            .ok()
            .flatten()
            .is_none();
    settle_tracked(
        tracking,
        tracked,
        status.as_ref().and_then(|s| s.code()),
        shell_still_alive,
        sandbox,
    )
    .await;
    let code = status.as_ref().and_then(|s| s.code()).unwrap_or(-1);
    let success = status.as_ref().map(|s| s.success()).unwrap_or(false);

    if success {
        let mut res = String::new();
        if !stdout.is_empty() {
            res.push_str(&stdout);
        }
        if !stderr.is_empty() {
            if !res.is_empty() { res.push_str("\n--- stderr ---\n"); }
            res.push_str(&stderr);
        }
        if res.is_empty() {
            res.push_str("(Command completed with exit code 0 and no output)");
        }
        Ok(res)
    } else {
        Err(format!(
            "Command failed with exit code {}\nStdout:\n{}\nStderr:\n{}",
            code, stdout, stderr
        ))
    }
}

/// Validate the arguments, log the invocation, and run the shell.
///
/// The log line is not optional: the shell runs privileged and uncontained,
/// so an operator must be able to audit what ran with what rights instead of
/// relying on a sandbox that does not exist here.
async fn run_bash(
    args: Value,
    sandbox: &Path,
    tracking: Option<ShellTracking>,
) -> Result<String, String> {
    let command_str = args
        .get("command")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing required parameter 'command'".to_string())?;

    let timeout_secs = clamp_timeout_secs(args.get("timeout_secs").and_then(|v| v.as_u64()));

    eprintln!(
        "[harness-bash] privileged shell (NOT sandboxed) cwd={} timeout={}s cmd={:?}",
        sandbox.display(),
        timeout_secs,
        command_str
    );

    execute_shell(command_str, timeout_secs, sandbox, tracking.as_ref()).await
}

#[async_trait]
impl ToolPlugin for BashPlugin {
    fn name(&self) -> &'static str {
        "bash"
    }

    fn description(&self) -> &'static str {
        "Execute a shell command (PowerShell on Windows, sh on Unix) with the harness process's \
         full privileges. It starts in the sandbox workspace, but the command it runs is NOT \
         contained: any command may `cd`, read and write absolute paths outside the workspace \
         (e.g. `cd C:\\Users`), and reach the network. This tool is declared `ShellOrNetwork` and \
         requires approval in Safe mode; treat every invocation as running code with the user's \
         own rights.\n\
         DO NOT use this tool to create, write or edit files - use `write_file` and `edit_file`. \
         On Windows, `Out-File`, `Set-Content`, `Add-Content` and here-strings all emit a UTF-8 \
         BOM, and that BOM makes the file unreadable to strict parsers (`json.loads` fails with \
         \"Unexpected UTF-8 BOM\"). The benchmark measured two tasks where the agent wrote a byte- \
         perfect correct answer through this shell and lost the task anyway. If the shell is \
         genuinely unavoidable for a write, use: \
         `[System.IO.File]::WriteAllText($path, $text, (New-Object System.Text.UTF8Encoding($false)))`.\n\
         Use `read_file`, `list_dir` and `write_file` for anything that must stay inside the \
         sandbox."
    }

    fn advertised_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "required": ["command"],
            "properties": {
                "command": { "type": "string", "description": "Command to run (full privileges, NOT sandboxed)." },
                "timeout_secs": { "type": "integer", "description": "Max seconds (default 30)." }
            }
        }))
    }

    async fn execute(&self, args: Value, sandbox: &Path) -> Result<String, String> {
        run_bash(args, sandbox, None).await
    }

    /// The agent path: the same shell, with the harness state in reach, so the
    /// spawn is recorded in the process registry and the view can show it
    /// while it runs and after it is gone.
    async fn execute_with_context(
        &self,
        args: Value,
        sandbox: &Path,
        ctx: Option<&SessionToolContext>,
    ) -> Result<String, String> {
        let tracking = ctx.and_then(|ctx| {
            ctx.state.as_ref().map(|state| ShellTracking {
                processes: state.processes.clone(),
                session_id: Some(ctx.session_id.clone()),
                // The tool call id is not carried into the tool context; the
                // field stays in the entry for a caller that can supply it.
                tool_call_id: None,
            })
        });
        run_bash(args, sandbox, tracking).await
    }

    fn contract(&self) -> ToolContract {
        ToolContract {
            name: self.name().to_string(),
            description: self.description().to_string(),
            category: "shell".to_string(),
            permission_level: ToolPermission::ShellOrNetwork,
            // Advertise the boundary in the field help too: the agent reads this
            // right next to `command` when it decides how to touch a file.
            fields: vec![
                ToolFieldSpec::required_string(
                    "command",
                    "The command line string to run (runs with the harness process's full \
                     privileges, NOT confined to the sandbox workspace).",
                    "Provide a non-empty shell command (PowerShell on Windows, sh on Unix).",
                )
                .non_empty(),
                ToolFieldSpec::optional_int(
                    "timeout_secs",
                    "Optional maximum seconds to allow the command to run (default: 30).",
                )
                .with_min(1.0)
                .with_default(json!(30))
                .with_error_hint("Provide a positive integer >= 1 for timeout_secs."),
            ],
            expected_output: OutputContract::new(
                "text",
                "Combined stdout (and stderr if present) from the executed command, or a zero-exit completion notice.",
                "test result: ok. 7 passed; 0 failed",
            ),
            failure_modes: vec![
                ToolFailureMode::new(
                    "non_zero_exit",
                    "Command exits with a non-zero exit code",
                    "Command failed with exit code <N>\\nStdout:...\\nStderr:...",
                    "Inspect stdout and stderr in the error output, fix the command or code, and retry.",
                ),
                ToolFailureMode::new(
                    "timeout",
                    "Command exceeds timeout_secs",
                    "Command timed out after <N> seconds.",
                    "Increase timeout_secs or avoid long-running interactive commands.",
                ),
                ToolFailureMode::new(
                    "spawn_failed",
                    "Shell process cannot be spawned in the sandbox directory",
                    "Failed to spawn process: <os error>",
                    "Ensure the workspace sandbox directory exists and the system shell is accessible.",
                ),
            ],
            timeout_secs: 30,
            is_custom: false,
        }
    }
}

#[cfg(test)]
mod harness_tests {
    use super::*;
    use crate::state::{ProcessRegistry, ProcessRegistryHandle, ProcessState};

    /// `bash` stays privileged, so its own contract must say so. The old
    /// description claimed "inside the sandbox workspace" while `cd C:\Users`
    /// worked — the tool must never promise containment it does not deliver.
    #[test]
    fn bash_contract_states_that_it_is_not_contained() {
        let plugin = BashPlugin;
        let desc = plugin.description();
        assert!(
            desc.contains("NOT contained") && desc.contains("full privileges"),
            "the description must admit it is not sandboxed: {desc}"
        );
        let contract = plugin.contract();
        assert_eq!(contract.permission_level, ToolPermission::ShellOrNetwork);
        assert!(
            contract.description.contains("NOT contained"),
            "the contract must carry the honest description too"
        );
        let command_help = contract
            .fields
            .iter()
            .find(|f| f.name == "command")
            .expect("command field");
        assert!(
            command_help.description.contains("NOT confined"),
            "the field help must warn the agent: {}",
            command_help.description
        );
    }

    /// The tool must not claim containment in the persisted contract JSON either.
    #[tokio::test]
    async fn executed_shell_runs_outside_the_sandbox_when_told_to() {
        #[cfg(target_os = "windows")]
        let cmd = "cd C:\\; Get-Location | Select-Object -ExpandProperty Path";
        #[cfg(not(target_os = "windows"))]
        let cmd = "cd /etc; pwd";

        let sandbox = std::env::temp_dir().join(format!(
            "harness_bash_escape_{}_{}",
            std::process::id(),
            line!()
        ));
        std::fs::create_dir_all(&sandbox).unwrap();
        let plugin = BashPlugin;
        let out = plugin
            .execute(json!({ "command": cmd, "timeout_secs": 20 }), &sandbox)
            .await
            .expect("the command should succeed");
        // The shell escaped the working directory: the tool is privileged, not
        // sandboxed, and must never be documented as if it were.
        let escaped = out.contains("C:\\") || out.contains("/etc");
        assert!(
            escaped,
            "`bash` is privileged and uncontained (cwd={}); output was: {:?}",
            sandbox.display(),
            out
        );
        let _ = std::fs::remove_dir_all(&sandbox);
    }

    /// The recipe the tool description tells the model to use must actually
    /// produce a BOM-free file.
    ///
    /// This is the regression test for a defect the benchmark found twice: the
    /// agent wrote a byte-perfect, correct answer through the PowerShell shell
    /// and lost the task anyway, because `Out-File`/`Set-Content` prepend a
    /// UTF-8 BOM and `json.loads` refuses to parse the result. Two of 16
    /// benchmark tasks failed for exactly this reason (the agent's answers were
    /// right both times: `197709.59` arrived as `\ufeff197709.59`).
    ///
    /// The test is written the way it is because asserting only that the
    /// description MENTIONS the BOM would prove nothing: advice that does not
    /// work is worse than no advice, since the model would follow it and still
    /// produce a BOM. So this drives the recipe through the real shell and
    /// checks the bytes on disk.
    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn the_writealltext_recipe_the_description_gives_writes_no_bom() {
        let sandbox = std::env::temp_dir().join(format!(
            "harness_bash_nobom_{}_{}",
            std::process::id(),
            line!()
        ));
        std::fs::create_dir_all(&sandbox).unwrap();
        let plugin = BashPlugin;

        // The recipe, verbatim as it appears in `BashPlugin::description()`.
        let recipe = "[System.IO.File]::WriteAllText(\"$PWD\\out.json\", '{\"a\":1}', (New-Object System.Text.UTF8Encoding($false)))";
        let out = plugin
            .execute(json!({ "command": recipe, "timeout_secs": 20 }), &sandbox)
            .await
            .expect("the write should succeed");

        let written = sandbox.join("out.json");
        let bytes = std::fs::read(&written).unwrap_or_else(|e| panic!("no out.json: {e}; stdout was: {out}"));
        assert_eq!(
            &bytes[0..3],
            b"{\"a",
            "the first bytes must be the JSON's own, not a BOM: got {:?} (the recipe must work as documented)",
            &bytes[0..bytes.len().min(3)]
        );
        assert!(
            bytes.windows(3).all(|w| w != [0xEF, 0xBB, 0xBF]),
            "no UTF-8 BOM anywhere in the file"
        );
        assert_eq!(bytes, br#"{"a":1}"#, "the content survived byte-for-byte");

        // And the contrast, so this test can never drift into "passing for the
        // wrong reason": the naive cmdlets do emit the BOM. The quoting is
        // spelled with [char]34 because the obvious escape is exactly the kind
        // of thing that silently changes what PowerShell parses.
        // Verbatim: Set-Content -Path out2.json -Value '{"a":1}' -Encoding utf8
        let naive = "Set-Content -Path out2.json -Value '{\"a\":1}' -Encoding utf8";
        let _ = plugin
            .execute(json!({ "command": naive, "timeout_secs": 20 }), &sandbox)
            .await;
        let naive_bytes = std::fs::read(sandbox.join("out2.json")).unwrap_or_default();
        assert_eq!(
            &naive_bytes[0..3],
            [0xEF, 0xBB, 0xBF],
            "the naive cmdlet must still emit a BOM, or the recipe above proves nothing"
        );

        let _ = std::fs::remove_dir_all(&sandbox);
    }

    /// The description keeps the instruction that prevents the BOM defect, and
    /// keeps it as an imperative rather than a containment aside.
    ///
    /// The old wording was "Use `read_file`, `list_dir` and `write_file` for
    /// anything that must stay inside the sandbox" - a sentence about
    /// containment, which is why it did not route a file write away from the
    /// shell: the file WAS inside the sandbox, so the model read the rule as
    /// irrelevant and used the shell.
    #[test]
    fn the_description_forbids_writing_files_through_the_shell() {
        let d = BashPlugin.description();
        assert!(
            d.contains("DO NOT use this tool to create, write or edit files"),
            "the routing rule must be an imperative aimed at the tool, not a containment aside: {d}"
        );
        assert!(
            d.contains("write_file"),
            "it must name the tool to use instead: {d}"
        );
        assert!(
            d.contains("BOM"),
            "it must name the failure, so the model can recognise what it is avoiding: {d}"
        );
        assert!(
            d.contains("UTF8Encoding($false)"),
            "it must carry the working recipe for the unavoidable case: {d}"
        );
    }

    #[test]
    fn timeout_is_clamped_to_supported_range() {
        assert_eq!(clamp_timeout_secs(None), 30, "omitted timeout defaults to 30s");
        assert_eq!(clamp_timeout_secs(Some(1)), 1, "1s stays 1s");
        assert_eq!(clamp_timeout_secs(Some(45)), 45);
        assert_eq!(clamp_timeout_secs(Some(600)), 600, "600s stays 600s");
        assert_eq!(clamp_timeout_secs(Some(0)), 1, "zero timeout clamps up to 1s");
        assert_eq!(clamp_timeout_secs(Some(u64::MAX)), 600, "huge timeout clamps down to 600s");
    }

    #[test]
    fn truncated_streams_report_visible_notice() {
        let plain = decode_capped(b"hello world", false, 1_000_000, "stdout");
        assert_eq!(plain, "hello world");

        // read_capped already trimmed the payload to `cap` bytes before handing it over.
        let capped = decode_capped(b"abcd", true, 4, "stdout");
        assert_eq!(capped, "abcd\n[truncated: stdout exceeded 4 bytes]");

        let cut_mid_char = decode_capped(&[b'a', 0xF0, 0x9F], true, 2, "stderr");
        assert!(
            cut_mid_char.contains('\u{FFFD}'),
            "lossy decode must substitute invalid UTF-8 instead of panicking: {:?}",
            cut_mid_char
        );
        assert!(cut_mid_char.ends_with("stderr exceeded 2 bytes]"));
    }

    #[tokio::test]
    async fn read_capped_never_exceeds_budget() {
        let payload = vec![b'x'; 1024];
        let (bytes, truncated) = read_capped(payload.as_slice(), 10).await;
        assert_eq!(bytes.len(), 10);
        assert!(truncated);

        let (bytes, truncated) = read_capped(payload.as_slice(), 2048).await;
        assert_eq!(bytes.len(), 1024);
        assert!(!truncated);

        let (bytes, truncated) = read_capped(b"" as &[u8], 10).await;
        assert!(bytes.is_empty());
        assert!(!truncated);
    }

    #[tokio::test]
    async fn spawned_shell_is_killed_and_timeout_is_clamped() {
        let plugin = BashPlugin;
        let sandbox = std::env::temp_dir().join(format!(
            "harness_bash_timeout_{}_{}",
            std::process::id(),
            line!()
        ));
        tokio::fs::create_dir_all(&sandbox).await.unwrap();

        // A command that outlives its clamped 1s budget must be killed, and the
        // tool must report the clamped timeout rather than the raw argument.
        let err = plugin
            .execute(
                json!({
                    "command": "Start-Sleep -Seconds 30",
                    "timeout_secs": 0
                }),
                &sandbox,
            )
            .await
            .expect_err("command exceeding the clamped timeout must fail");
        assert_eq!(err, "Command timed out after 1 seconds.");

        let _ = tokio::fs::remove_dir_all(&sandbox);
    }

    #[tokio::test]
    async fn successful_command_reports_output_and_exit_status() {
        let plugin = BashPlugin;
        let sandbox = std::env::temp_dir().join(format!(
            "harness_bash_ok_{}_{}",
            std::process::id(),
            line!()
        ));
        tokio::fs::create_dir_all(&sandbox).await.unwrap();

        #[cfg(target_os = "windows")]
        let (ok_cmd, fail_cmd) = (
            "echo harness-bash-ok",
            "Write-Error 'boom'; exit 3",
        );
        #[cfg(not(target_os = "windows"))]
        let (ok_cmd, fail_cmd) = (
            "printf 'harness-bash-ok'",
            "echo boom >&2; exit 3",
        );

        let out = plugin
            .execute(json!({ "command": ok_cmd }), &sandbox)
            .await
            .expect("simple echo should succeed");
        assert!(out.contains("harness-bash-ok"), "unexpected output: {}", out);

        let err = plugin
            .execute(json!({ "command": fail_cmd }), &sandbox)
            .await
            .expect_err("non-zero exit must fail");
        assert!(err.contains("Command failed with exit code"), "unexpected: {}", err);
        assert!(err.contains("Stdout:"), "stdout must be surfaced: {}", err);
        assert!(err.contains("Stderr:"), "stderr must be surfaced: {}", err);

        let _ = tokio::fs::remove_dir_all(&sandbox);
    }

    /// One tracked shell, for the registry tests below.
    fn tracked_shell() -> (ProcessRegistryHandle, ShellTracking) {
        let processes: ProcessRegistryHandle =
            std::sync::Arc::new(tokio::sync::Mutex::new(ProcessRegistry::new()));
        let tracking = ShellTracking {
            processes: processes.clone(),
            session_id: Some("ses-process-view".to_string()),
            tool_call_id: None,
        };
        (processes, tracking)
    }

    /// A foreground command is recorded at spawn and settled with its real
    /// exit code when the tool returns - not left claiming to run.
    #[tokio::test]
    async fn a_foreground_command_is_recorded_and_settled_with_its_exit_code() {
        let sandbox = std::env::temp_dir().join(format!(
            "harness_bash_proc_fg_{}_{}",
            std::process::id(),
            line!()
        ));
        tokio::fs::create_dir_all(&sandbox).await.unwrap();
        let (processes, tracking) = tracked_shell();

        let err = execute_shell("exit 3", 10, &sandbox, Some(&tracking))
            .await
            .expect_err("a non-zero exit is an error");
        assert!(err.contains("exit code 3"), "{err}");

        let entries = { processes.lock().await.list() };
        assert_eq!(entries.len(), 1, "one shell, one entry: {entries:?}");
        let shell = &entries[0];
        assert_eq!(shell.state, ProcessState::Exited);
        assert_eq!(shell.exit_code, Some(3));
        assert!(!shell.background, "a foreground shell is not a background job");
        assert_eq!(shell.command, "exit 3");
        assert_eq!(shell.session_id.as_deref(), Some("ses-process-view"));

        let _ = tokio::fs::remove_dir_all(&sandbox).await;
    }

    /// A child that outlives its tool call must stay listed - running and
    /// marked background - until it is stopped, and its record must survive
    /// the stop as a recent entry.
    ///
    /// The child is a REAL sleeper started through the real shell: a daemonized
    /// child is exactly the case where the shell exits first, and a mock would
    /// prove nothing about the process-table discovery.
    #[tokio::test]
    async fn a_background_child_stays_listed_until_it_is_stopped() {
        let sandbox = std::env::temp_dir().join(format!(
            "harness_bash_proc_bg_{}_{}",
            std::process::id(),
            line!()
        ));
        tokio::fs::create_dir_all(&sandbox).await.unwrap();
        let (processes, tracking) = tracked_shell();

        // The sleeper is detached from the shell's own lifetime: `Start-Process`
        // returns at once on Windows; on Unix the `&` job keeps running after
        // `sh` exits (with its pipes redirected so the capture can reach EOF).
        #[cfg(target_os = "windows")]
        let cmd = "Start-Process -FilePath powershell -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 60' -WindowStyle Hidden";
        #[cfg(not(target_os = "windows"))]
        let cmd = "sleep 60 >/dev/null 2>&1 &";

        execute_shell(cmd, 30, &sandbox, Some(&tracking))
            .await
            .expect("the shell itself succeeds");

        let survivor = {
            let mut registry = processes.lock().await;
            let all = registry.list();
            assert!(
                all.iter().any(|e| e.state == ProcessState::Exited),
                "the shell that returned must be recorded as exited: {all:?}"
            );
            all.into_iter()
                .find(|e| e.state == ProcessState::Running && e.background)
                .expect("the detached child must be listed as running/background")
        };
        assert_eq!(survivor.session_id.as_deref(), Some("ses-process-view"));
        assert!(survivor.pid > 0);
        assert!(
            survivor.command.chars().count() <= crate::state::MAX_PROCESS_COMMAND_CHARS,
            "the command is bounded at the source: {} chars",
            survivor.command.chars().count()
        );

        // Stop kills that pid, and the record stays as a recent exited entry.
        let stopped = {
            let mut registry = processes.lock().await;
            registry.stop(survivor.id).expect("the survivor stops")
        };
        assert_eq!(stopped.state, ProcessState::Exited);
        let after = { processes.lock().await.list() };
        let row = after
            .iter()
            .find(|e| e.id == survivor.id)
            .expect("the stopped record is kept as recent");
        assert_eq!(row.state, ProcessState::Exited);

        let _ = tokio::fs::remove_dir_all(&sandbox).await;
    }
}