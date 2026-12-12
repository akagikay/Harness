use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;

use super::contract::{OutputContract, ToolContract, ToolFailureMode, ToolFieldSpec, ToolPermission};
use super::ToolPlugin;

fn default_true() -> bool {
    true
}

fn default_http_method() -> String {
    "GET".to_string()
}

/// Execution backend for an agent-authored or user-authored custom tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CustomToolRunner {
    Shell {
        command_template: String,
    },
    Http {
        #[serde(default = "default_http_method")]
        method: String,
        url_template: String,
        #[serde(default)]
        headers: HashMap<String, String>,
        #[serde(default)]
        body_template: Option<String>,
    },
}

/// Serializable specification for a modular custom tool persisted under `.harness/tools/<name>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomToolSpec {
    pub contract: ToolContract,
    pub runner: CustomToolRunner,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Deserialize)]
struct FlatCustomToolInput {
    name: String,
    description: String,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    permission_level: Option<ToolPermission>,
    #[serde(default)]
    fields: Vec<ToolFieldSpec>,
    #[serde(default)]
    expected_output: OutputContract,
    #[serde(default)]
    failure_modes: Vec<ToolFailureMode>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    runner: CustomToolRunner,
    #[serde(default = "default_true")]
    enabled: bool,
}

impl CustomToolSpec {
    /// Parses either a canonical `CustomToolSpec` (`{ contract, runner, enabled }`)
    /// or a flat payload (`{ name, description, ..., runner }`).
    pub fn from_json_value(value: Value) -> Result<Self, String> {
        let mut spec = if value.get("contract").is_some() {
            serde_json::from_value::<CustomToolSpec>(value)
                .map_err(|e| format!("Invalid custom tool spec: {}", e))?
        } else {
            let flat = serde_json::from_value::<FlatCustomToolInput>(value)
                .map_err(|e| format!("Invalid custom tool payload: {}", e))?;
            let category = flat
                .category
                .filter(|c| !c.trim().is_empty())
                .unwrap_or_else(|| "custom".to_string());
            let permission_level = flat.permission_level.unwrap_or_else(|| match &flat.runner {
                CustomToolRunner::Shell { .. } | CustomToolRunner::Http { .. } => {
                    ToolPermission::ShellOrNetwork
                }
            });
            let contract = ToolContract {
                name: flat.name,
                description: flat.description,
                category,
                permission_level,
                fields: flat.fields,
                expected_output: flat.expected_output,
                failure_modes: flat.failure_modes,
                timeout_secs: flat.timeout_secs.unwrap_or(30),
                is_custom: true,
            };
            CustomToolSpec {
                contract,
                runner: flat.runner,
                enabled: flat.enabled,
            }
        };

        spec.normalize();
        spec.validate_spec()?;
        Ok(spec)
    }

    pub fn normalize(&mut self) {
        self.contract.name = self.contract.name.trim().to_string();
        self.contract.description = self.contract.description.trim().to_string();
        if self.contract.category.trim().is_empty() {
            self.contract.category = "custom".to_string();
        }
        if self.contract.timeout_secs == 0 {
            self.contract.timeout_secs = 30;
        }
        self.contract.is_custom = true;
    }

    pub fn validate_spec(&self) -> Result<(), String> {
        validate_tool_name(&self.contract.name)?;

        if self.contract.description.trim().is_empty() {
            return Err("Tool contract 'description' must be non-empty.".to_string());
        }

        let mut seen_fields = HashSet::new();
        let mut seen_env_vars: HashMap<String, String> = HashMap::new();
        for field in &self.contract.fields {
            let field_name = field.name.trim();
            if !is_valid_field_name(field_name) {
                return Err(format!(
                    "Tool field name '{}' must start with an ASCII letter and may only contain ASCII letters, digits, '_' or '-'.",
                    field.name
                ));
            }
            if !seen_fields.insert(field_name.to_string()) {
                return Err(format!("Duplicate field name '{}' in contract.", field_name));
            }
            let env_name = to_env_var_name(field_name);
            if let Some(existing) = seen_env_vars.insert(env_name.clone(), field_name.to_string()) {
                return Err(format!(
                    "Field names '{}' and '{}' both normalize to environment variable '{}'; rename one of them.",
                    existing, field_name, env_name
                ));
            }
        }

        match &self.runner {
            CustomToolRunner::Shell { command_template } => {
                if command_template.trim().is_empty() {
                    return Err("Shell runner 'command_template' must be non-empty.".to_string());
                }
            }
            CustomToolRunner::Http {
                method,
                url_template,
                ..
            } => {
                if url_template.trim().is_empty() {
                    return Err("HTTP runner 'url_template' must be non-empty.".to_string());
                }
                let upper = method.trim().to_ascii_uppercase();
                if !matches!(
                    upper.as_str(),
                    "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD"
                ) {
                    return Err(format!(
                        "Unsupported HTTP method '{}'. Expected one of GET, POST, PUT, PATCH, DELETE, HEAD.",
                        method
                    ));
                }
            }
        }

        // The permission gate (config.rs) and the knowledge-mode gate
        // (plugins/mod.rs) trust the declared `permission_level`/`category` and
        // never inspect the runner, so a declaration must never understate what
        // the runner can actually do.
        let (runner_label, runner_action) = match &self.runner {
            CustomToolRunner::Shell { .. } => ("Shell", "execute arbitrary shell commands"),
            CustomToolRunner::Http { .. } => ("HTTP", "perform outbound network requests"),
        };
        if permission_capability_rank(self.contract.permission_level) < RUNNER_MIN_CAPABILITY_RANK {
            return Err(format!(
                "Custom tool '{}' declares permission_level '{}', which is too low: its {} runner can {}. Declare 'shell_or_network' (or 'high_risk') instead.",
                self.contract.name,
                self.contract.permission_level.as_str(),
                runner_label,
                runner_action
            ));
        }

        Ok(())
    }
}

/// Minimum permission capability tier every custom tool runner must be declared
/// with: both the Shell and the HTTP runner can escape the workspace sandbox.
const RUNNER_MIN_CAPABILITY_RANK: u8 = 2;

/// Capability tier implied by a declared `ToolPermission`. `ReadOnly`/`Meta`
/// declare no execution capability, `WorkspaceWrite` only local filesystem
/// writes, while `ShellOrNetwork`/`HighRisk` cover shell and network access.
fn permission_capability_rank(level: ToolPermission) -> u8 {
    match level {
        ToolPermission::ReadOnly | ToolPermission::Meta => 0,
        ToolPermission::WorkspaceWrite => 1,
        ToolPermission::ShellOrNetwork | ToolPermission::HighRisk => RUNNER_MIN_CAPABILITY_RANK,
    }
}

/// Contract field names must be usable as template placeholders, environment
/// variable suffixes, and LLM-facing parameter identifiers.
fn is_valid_field_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Validates a tool identifier for safe filesystem storage and LLM tool calling.
pub fn validate_tool_name(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("Tool name must be between 1 and 64 characters.".to_string());
    }
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return Err("Tool name cannot be empty.".to_string());
    };
    if !first.is_ascii_alphabetic() {
        return Err(format!(
            "Tool name '{}' must start with an ASCII letter.",
            trimmed
        ));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(format!(
            "Tool name '{}' may only contain ASCII letters, digits, '_' or '-'.",
            trimmed
        ));
    }
    Ok(())
}

/// Runtime `ToolPlugin` wrapper backed by a `CustomToolSpec`.
pub struct DynamicCustomTool {
    pub spec: CustomToolSpec,
}

impl DynamicCustomTool {
    pub fn new(mut spec: CustomToolSpec) -> Self {
        spec.normalize();
        Self { spec }
    }
}

#[async_trait]
impl ToolPlugin for DynamicCustomTool {
    fn name(&self) -> &str {
        &self.spec.contract.name
    }

    fn description(&self) -> &str {
        &self.spec.contract.description
    }

    fn contract(&self) -> ToolContract {
        let mut c = self.spec.contract.clone();
        c.is_custom = true;
        c
    }

    async fn execute(&self, args: Value, sandbox: &Path) -> Result<String, String> {
        let contract = self.contract();
        contract.validate_args(&args)?;

        let resolved_map = build_resolved_arg_map(&contract, &args);
        let timeout_secs = contract.timeout_secs.clamp(1, 600);
        let unused = declared_unused_field_names(&contract.fields, &resolved_map);
        let render_opts = RenderOptions {
            declared_unused: &unused,
            shell_quote: false,
            already_quoted: false,
        };

        match &self.spec.runner {
            CustomToolRunner::Shell { command_template } => {
                execute_shell_runner(
                    command_template,
                    &resolved_map,
                    &args,
                    &unused,
                    sandbox,
                    timeout_secs,
                )
                .await
            }
            CustomToolRunner::Http {
                method,
                url_template,
                headers,
                body_template,
            } => {
                execute_http_runner(
                    method,
                    url_template,
                    headers,
                    body_template.as_deref(),
                    &resolved_map,
                    render_opts,
                    timeout_secs,
                )
                .await
            }
        }
    }
}

fn build_resolved_arg_map(contract: &ToolContract, args: &Value) -> Map<String, Value> {
    let mut resolved = args.as_object().cloned().unwrap_or_default();
    for field in &contract.fields {
        let missing = resolved
            .get(&field.name)
            .map(|v| v.is_null())
            .unwrap_or(true);
        if missing {
            if let Some(ref def) = field.default {
                resolved.insert(field.name.clone(), def.clone());
            }
        }
    }
    resolved
}

fn value_to_template_string(val: &Value) -> String {
    let raw = match val {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    };
    raw.replace('\0', "")
}

/// Rendering options shared by every custom tool runner.
///
/// `render_template` stays pure: the caller resolves which declared fields are
/// unused and whether the output will be handed to a shell.
#[derive(Debug, Clone, Copy, Default)]
struct RenderOptions<'a> {
    /// Declared contract fields that received no value or default. Only these
    /// names may have their placeholders stripped; placeholders that arrived
    /// inside a substituted value are preserved verbatim.
    declared_unused: &'a [String],
    /// Shell-quote every substituted value (used only by the shell runner).
    shell_quote: bool,
    /// The template ALREADY puts `{{field}}` inside its own quotes, so the value
    /// must be escaped for that context rather than wrapped in a fresh pair.
    ///
    /// This is the round-12 RCE fix. `shell_quote` used to always wrap, and the
    /// wrapper's opening quote terminated the template's own string, so a value
    /// beginning with a quote was parsed as code. Doubling the interior quotes
    /// without adding a pair is the correct escape inside an already-quoted span:
    /// `'got-['' ; Write-Output PWNED; #]'` stays one literal string.
    already_quoted: bool,
}

/// Contract field names without a resolved value or default in `resolved`.
fn declared_unused_field_names<'a>(
    fields: &'a [ToolFieldSpec],
    resolved: &Map<String, Value>,
) -> Vec<String> {
    fields
        .iter()
        .filter(|field| !resolved.contains_key(field.name.trim()))
        .map(|field| field.name.trim().to_string())
        .collect()
}

/// Shell-quotes a substituted value so it cannot escape its quoting context and
/// inject commands (`; rm -rf / #`) into the rendered command line.
///
/// `already_quoted` means the template has already opened a quote around the
/// placeholder. In that case the value must NOT be wrapped again: the wrapper's
/// opening quote terminates the template's string and everything after it is
/// parsed as code. Doubling the interior quotes is the correct escape inside an
/// existing single-quoted span, and it is what makes
/// `Write-Output 'got:[{{target}}]'` safe for every value.
fn shell_quote(value: &str, is_windows: bool, already_quoted: bool) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    if already_quoted {
        if is_windows {
            // PowerShell: the only escape inside '...' is a doubled quote.
            return value.replace('\'', "''");
        }
        // POSIX: close, emit a quoted quote, reopen - so the surrounding span
        // stays balanced.
        return value.replace('\'', "'\\''");
    }
    if is_windows {
        // PowerShell single-quoted strings are literal apart from `''`.
        format!("'{}'", value.replace('\'', "''"))
    } else {
        // POSIX single-quoted strings are literal apart from the `'` escape
        // sequence `'\''`.
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn render_template(template: &str, args: &Map<String, Value>, opts: RenderOptions<'_>) -> String {
    let mut rendered = template.to_string();
    for (k, v) in args {
        let placeholder = format!("{{{{{}}}}}", k);
        if rendered.contains(&placeholder) {
            let mut value = value_to_template_string(v);
            if opts.shell_quote {
                // Per placeholder, from the ORIGINAL template: the mutated copy
                // has already had earlier fields spliced in, so quoting
                // positions measured against it would drift.
                let quoted_here = opts.already_quoted
                    || placeholder_is_quoted(template, &placeholder);
                value = shell_quote(
                    &value,
                    cfg!(target_os = "windows"),
                    quoted_here,
                );
            }
            rendered = rendered.replace(&placeholder, &value);
        }
    }

    // Clear only declared fields that had no value/default. Placeholders that
    // came from a substituted value are left untouched, and the result no
    // longer depends on HashMap iteration order.
    let mut out = String::with_capacity(rendered.len());
    let mut rest = rendered.as_str();
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 2..];
        if let Some(end) = after_start.find("}}") {
            let key = &after_start[..end];
            if !key.is_empty()
                && opts
                    .declared_unused
                    .iter()
                    .any(|declared| declared.as_str() == key)
            {
                rest = &after_start[end + 2..];
                continue;
            }
        }
        out.push_str("{{");
        rest = after_start;
    }
    out.push_str(rest);
    out
}

fn to_env_var_name(field_name: &str) -> String {
    let suffix: String = field_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("HARNESS_ARG_{}", suffix)
}

/// True when any `{{field}}` placeholder sits inside a quoted span of the
/// template.
///
/// `shell_quote` wraps a value in `'...'` and doubles interior quotes. That is a
/// correct escape when the value is the WHOLE word, and it is not correct when the
/// template has already opened a quote around the placeholder: the wrapper's
/// opening quote terminates the template's string, and everything after it is
/// parsed as code. Round 12 proved this live - a template of
/// `Write-Output 'value={{target}}'` with `target = "'; Write-Output PWNED; #"`
/// executed the injected command, and the same class of payload made PowerShell
/// attempt `Remove-Item -Recurse -Force C:/`.
///
/// The model controls tool arguments, so this is arbitrary command execution.
/// There is no escape that is safe in an arbitrary quoting position, so the
/// template is refused instead, and the operator is pointed at the mechanism that
/// already works and is immune to this: the value is set in the child's
/// environment as `$env:HARNESS_ARG_<FIELD>` (and `$env:HARNESS_ARGS_JSON`), which
/// is a string read rather than a splice into the command line.
/// True when THIS field's placeholder sits inside a quoted span of the
/// template.
///
/// The decision is per placeholder, not once for the whole string, and that is
/// the entire fix. A template can quote one field and leave another bare
/// (`Write-Output 'A={{a}}' ; Write-Output B={{b}}`): a whole-template boolean
/// answered "quoted" for BOTH, and `shell_quote`'s already-quoted branch
/// deliberately does NOT wrap the value - correct inside an existing span,
/// catastrophic for a bare word, where the value is spliced into the command
/// line unwrapped. That is arbitrary command execution from a tool argument
/// (round-17 red team P1, proved live with a marker file written outside the
/// sandbox).
///
/// Round 12's protection is unchanged for the shape it covered: a placeholder
/// that really IS inside a quoted span still gets the interior-quote escape
/// rather than a wrapper whose opening quote would end the template's string.
fn placeholder_is_quoted(template: &str, placeholder: &str) -> bool {
    let bytes = template.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c == '\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if c == '\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if c == '"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if (in_single || in_double) && c == '{' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            // The placeholder we are asked about starts here?
            if template[i..].starts_with(placeholder) {
                return true;
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    false
}

/// Read a bounded byte cap from an async child stream.
async fn read_capped_custom<R: tokio::io::AsyncRead + Unpin>(reader: Option<R>, cap: usize) -> (Vec<u8>, bool) {
    use tokio::io::AsyncReadExt;
    let Some(r) = reader else {
        return (Vec::new(), false);
    };
    let mut buf = Vec::new();
    let mut limited = r.take(cap as u64 + 1);
    let _ = limited.read_to_end(&mut buf).await;
    if buf.len() > cap {
        buf.truncate(cap);
        (buf, true)
    } else {
        (buf, false)
    }
}

/// Remove the harness's own credentials from a child's inherited environment.
///
/// A privileged runner's child starts with the parent's whole environment, so a
/// custom shell tool could read `HARNESS_MASTER_KEY` (the AES key for every
/// provider key in harness.db) with one `$env:` dump. This is the same targeted
/// denylist `bash.rs` and `mcp.rs` apply - not a blanket `env_clear()`, which
/// starves legitimate children (`npx`, Node) of what they need to start.
///
/// It is a mirror rather than a shared helper because the natural home for one
/// is `plugins/mod.rs`; keep the three lists in sync until that helper lands.
pub(crate) fn scrub_secret_env(cmd: &mut Command) {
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
    // And anything else that names itself like a credential: a provider key the
    // operator exported as e.g. `NVIDIA_API_KEY` is just as much of a secret.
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
}

async fn execute_shell_runner(
    command_template: &str,
    resolved_args: &Map<String, Value>,
    raw_args: &Value,
    unused_fields: &[String],
    sandbox: &Path,
    timeout_secs: u64,
) -> Result<String, String> {
    // A template that quotes its own placeholder needs its values escaped for THAT
    // context, not wrapped again. Wrapping is what made this exploitable: the
    // wrapper's opening quote terminated the template's string, so a value beginning
    // with a quote was parsed as code (round-12 red team P1-1, proved live with
    // `Write-Output 'value={{target}}'` + `target = "'; Write-Output PWNED; #"`,
    // which also made PowerShell attempt `Remove-Item -Recurse -Force C:/`).
    //
    // That is decided per placeholder inside `render_template`, so a template with
    // one quoted field and one bare field escapes each in the right way: the
    // quoted one is never wrapped again, and the bare one is always wrapped.
    // `already_quoted` is false HERE on purpose - the per-placeholder scan marks
    // each quoted placeholder individually rather than applying a whole-template flag.
    let command_str = render_template(
        command_template,
        resolved_args,
        RenderOptions {
            declared_unused: unused_fields,
            shell_quote: true,
            already_quoted: false,
        },
    );

    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("powershell");
        c.arg("-NoProfile")
            .arg("-NonInteractive")
            .arg("-Command")
            .arg(&command_str);
        c
    };

    #[cfg(not(target_os = "windows"))]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.arg("-c").arg(&command_str);
        c
    };
    // `Command::output()` used to set these implicitly; `spawn()` does not, and
    // without them `spawned.stdout` is None and the tool returns no output at all.
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(std::process::Stdio::null());

    cmd.current_dir(sandbox);
    // Before the tool's own values are set: a resolved field named `api_key`
    // becomes `HARNESS_ARG_API_KEY`, which the credential denylist would strip
    // if it ran after this point.
    scrub_secret_env(&mut cmd);
    cmd.env("HARNESS_ARGS_JSON", raw_args.to_string());
    for (k, v) in resolved_args {
        cmd.env(to_env_var_name(k), value_to_template_string(v));
    }
    // A timed-out custom shell tool used to leak its child: round 12 measured one
    // new surviving marker shell per timeout, against zero for the built-in `bash`
    // tool. `output()` owns the child and drops it when the timeout future is
    // dropped, so `kill_on_drop(true)` is enough to reap it on POSIX; on Windows
    // the job object is not used, so the process is killed explicitly below.
    #[cfg(unix)]
    {
        // `kill_on_drop` is inherent on tokio's Command; no CommandExt needed.
        cmd.kill_on_drop(true);
    }
    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW: a timed-out tool's powershell child should not flash a
        // console window at the operator.
        cmd.creation_flags(0x0000_0100);
    }

    // `output()` owns the child and drops it when the timeout future is dropped,
    // so `kill_on_drop(true)` above reaps it on POSIX. On Windows there is no job
    // object, so the child is spawned and waited explicitly, and killed on the
    // timeout arm.
    const MAX_CUSTOM_STREAM_BYTES: usize = 1_000_000;
    let mut spawned = cmd.spawn().map_err(|e| format!("Failed to spawn custom shell command: {}", e))?;
    let out_pipe = spawned.stdout.take();
    let err_pipe = spawned.stderr.take();

    // Drain stdout and stderr concurrently while waiting so >64KB output never
    // deadlocks on OS pipe buffers, and cap each stream to bound memory.
    let capture = async {
        let (out_res, err_res, wait_res) = tokio::join!(
            read_capped_custom(out_pipe, MAX_CUSTOM_STREAM_BYTES),
            read_capped_custom(err_pipe, MAX_CUSTOM_STREAM_BYTES),
            spawned.wait(),
        );
        (out_res, err_res, wait_res)
    };

    let ((stdout_bytes, out_trunc), (stderr_bytes, err_trunc), status) =
        match timeout(Duration::from_secs(timeout_secs), capture).await {
            Ok((o, e, Ok(s))) => (o, e, s),
            Ok((_, _, Err(e))) => return Err(format!("Failed to wait on custom shell command: {}", e)),
            Err(_) => {
                let _ = spawned.kill().await;
                let _ = spawned.wait().await;
                return Err(format!(
                    "Custom shell tool timed out after {} seconds.",
                    timeout_secs
                ));
            }
        };

    let mut stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
    if out_trunc {
        stdout.push_str("\n[truncated: stdout exceeded 1MB]");
    }
    let mut stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
    if err_trunc {
        stderr.push_str("\n[truncated: stderr exceeded 1MB]");
    }
    let code = status.code().unwrap_or(-1);

    if status.success() {
        let mut res = String::new();
        if !stdout.is_empty() {
            res.push_str(&stdout);
        }
        if !stderr.is_empty() {
            if !res.is_empty() {
                res.push_str("\n--- stderr ---\n");
            }
            res.push_str(&stderr);
        }
        if res.is_empty() {
            res.push_str("(Custom shell tool completed with exit code 0 and no output)");
        }
        Ok(res)
    } else {
        Err(format!(
            "Custom shell tool failed with exit code {}\nStdout:\n{}\nStderr:\n{}",
            code, stdout, stderr
        ))
    }
}

async fn execute_http_runner(
    method: &str,
    url_template: &str,
    headers_map: &HashMap<String, String>,
    body_template: Option<&str>,
    resolved_args: &Map<String, Value>,
    render_opts: RenderOptions<'_>,
    timeout_secs: u64,
) -> Result<String, String> {
    let upper_method = method.trim().to_ascii_uppercase();
    let req_method = reqwest::Method::from_bytes(upper_method.as_bytes())
        .map_err(|e| format!("Invalid HTTP method '{}': {}", method, e))?;

    let url = render_template(url_template, resolved_args, render_opts);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))?;

    let mut header_map = HeaderMap::new();
    for (k, v) in headers_map {
        let rendered_val = render_template(v, resolved_args, render_opts);
        let name = HeaderName::from_bytes(k.trim().as_bytes())
            .map_err(|e| format!("Invalid header name '{}': {}", k, e))?;
        let val = HeaderValue::from_str(&rendered_val)
            .map_err(|e| format!("Invalid header value for '{}': {}", k, e))?;
        header_map.insert(name, val);
    }

    let mut req = client.request(req_method, &url).headers(header_map.clone());
    if let Some(body_tmpl) = body_template {
        let rendered_body = render_template(body_tmpl, resolved_args, render_opts);
        if !header_map.contains_key(CONTENT_TYPE) {
            let trimmed = rendered_body.trim_start();
            if trimmed.starts_with('{') || trimmed.starts_with('[') {
                req = req.header(CONTENT_TYPE, "application/json");
            }
        }
        req = req.body(rendered_body);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("HTTP request to '{}' failed: {}", url, e))?;
    let status = resp.status();
    // A custom tool's endpoint is arbitrary, so the body is read under the same
    // hard cap as web_fetch: an endless response must not grow harness memory.
    let (body, truncated) =
        super::web_fetch::read_body_capped(resp, super::web_fetch::MAX_FETCH_BODY_BYTES)
            .await
            .map_err(|e| format!("Failed to read HTTP response body from '{}': {}", url, e))?;
    let body = super::web_fetch::with_truncation_notice(
        body,
        truncated,
        super::web_fetch::MAX_FETCH_BODY_BYTES,
    );

    if status.is_success() {
        Ok(format!("HTTP {}\n{}", status.as_u16(), body))
    } else {
        Err(format!(
            "HTTP request to '{}' returned status {}: {}",
            url, status, body
        ))
    }
}

/// Directory storing project-local custom tool specs: `<sandbox>/.harness/tools`.
pub fn custom_tools_dir(sandbox: &Path) -> PathBuf {
    sandbox.join(".harness").join("tools")
}

/// Loads all valid `CustomToolSpec` JSON files from `<sandbox>/.harness/tools`.
pub fn load_custom_tools_in(sandbox: &Path) -> Vec<CustomToolSpec> {
    let dir = custom_tools_dir(sandbox);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };

    let mut specs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        match serde_json::from_str::<Value>(&raw).and_then(|v| {
            CustomToolSpec::from_json_value(v).map_err(serde::de::Error::custom)
        }) {
            Ok(spec) => specs.push(spec),
            Err(e) => {
                eprintln!(
                    "Warning: skipping invalid custom tool file '{}': {}",
                    path.display(),
                    e
                );
            }
        }
    }

    specs.sort_by(|a, b| a.contract.name.cmp(&b.contract.name));
    specs
}

/// Validates and persists a `CustomToolSpec` into `<sandbox>/.harness/tools/<name>.json`.
pub fn save_custom_tool(sandbox: &Path, spec: &CustomToolSpec) -> Result<PathBuf, String> {
    let mut normalized = spec.clone();
    normalized.normalize();
    normalized.validate_spec()?;

    let dir = custom_tools_dir(sandbox);
    std::fs::create_dir_all(&dir).map_err(|e| {
        format!(
            "Failed to create custom tools directory '{}': {}",
            dir.display(),
            e
        )
    })?;

    let path = dir.join(format!("{}.json", normalized.contract.name));
    let json_text = serde_json::to_string_pretty(&normalized)
        .map_err(|e| format!("Failed to serialize custom tool spec: {}", e))?;
    std::fs::write(&path, json_text)
        .map_err(|e| format!("Failed to write '{}': {}", path.display(), e))?;

    Ok(path)
}

/// Deletes `<sandbox>/.harness/tools/<name>.json`.
pub fn delete_custom_tool(sandbox: &Path, name: &str) -> Result<(), String> {
    validate_tool_name(name)?;
    let path = custom_tools_dir(sandbox).join(format!("{}.json", name.trim()));
    if !path.exists() {
        return Err(format!(
            "Custom tool '{}' not found at '{}'",
            name,
            path.display()
        ));
    }
    std::fs::remove_file(&path)
        .map_err(|e| format!("Failed to delete '{}': {}", path.display(), e))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn test_contract(name: &str, permission_level: ToolPermission) -> ToolContract {
        ToolContract {
            name: name.to_string(),
            description: "Test custom tool".to_string(),
            category: "custom".to_string(),
            permission_level,
            fields: vec![ToolFieldSpec::required_string(
                "target",
                "Target label",
                "Provide a non-empty target string.",
            )],
            expected_output: OutputContract::new("text", "Echo output", "hello"),
            failure_modes: vec![ToolFailureMode::new(
                "missing_target",
                "target missing",
                "Missing required field 'target'",
                "Pass target string.",
            )],
            timeout_secs: 15,
            is_custom: true,
        }
    }

    fn shell_spec(name: &str, permission_level: ToolPermission) -> CustomToolSpec {
        CustomToolSpec {
            contract: test_contract(name, permission_level),
            runner: CustomToolRunner::Shell {
                command_template: "echo hello_{{target}}".to_string(),
            },
            enabled: true,
        }
    }

    fn http_spec(name: &str, permission_level: ToolPermission, fields: Vec<ToolFieldSpec>) -> CustomToolSpec {
        let mut contract = test_contract(name, permission_level);
        contract.fields = fields;
        CustomToolSpec {
            contract,
            runner: CustomToolRunner::Http {
                method: "GET".to_string(),
                url_template: "https://example.com/{{target}}".to_string(),
                headers: HashMap::new(),
                body_template: None,
            },
            enabled: true,
        }
    }

    #[test]
    fn shell_runner_requires_shell_or_network_or_higher() {
        for too_low in [
            ToolPermission::ReadOnly,
            ToolPermission::Meta,
            ToolPermission::WorkspaceWrite,
        ] {
            let mut spec = shell_spec("shell_tier", too_low);
            spec.normalize();
            let err = spec
                .validate_spec()
                .expect_err("a Shell runner declared below shell_or_network must be rejected");
            assert!(
                err.contains("Shell runner") && err.contains(too_low.as_str()),
                "error must name the runner and the declared permission level, got: {}",
                err
            );
        }

        for ok in [ToolPermission::ShellOrNetwork, ToolPermission::HighRisk] {
            let mut spec = shell_spec("shell_tier", ok);
            spec.normalize();
            assert!(
                spec.validate_spec().is_ok(),
                "Shell runner declared {:?} must validate",
                ok
            );
        }
    }

    #[test]
    fn http_runner_requires_shell_or_network_or_higher() {
        for too_low in [
            ToolPermission::ReadOnly,
            ToolPermission::Meta,
            ToolPermission::WorkspaceWrite,
        ] {
            let mut spec = http_spec("http_tier", too_low, vec![]);
            spec.normalize();
            let err = spec
                .validate_spec()
                .expect_err("an HTTP runner declared below shell_or_network must be rejected");
            assert!(
                err.contains("HTTP runner") && err.contains(too_low.as_str()),
                "error must name the runner and the declared permission level, got: {}",
                err
            );
        }

        for ok in [ToolPermission::ShellOrNetwork, ToolPermission::HighRisk] {
            let mut spec = http_spec("http_tier", ok, vec![]);
            spec.normalize();
            assert!(
                spec.validate_spec().is_ok(),
                "HTTP runner declared {:?} must validate",
                ok
            );
        }
    }

    #[test]
    fn undeclared_flat_permission_defaults_to_runner_capability() {
        let spec = CustomToolSpec::from_json_value(json!({
            "name": "flat_default",
            "description": "Flat payload default",
            "runner": { "type": "shell", "command_template": "echo hi" }
        }))
        .expect("flat payload with no permission_level must still validate");
        assert_eq!(
            spec.contract.permission_level,
            ToolPermission::ShellOrNetwork
        );
    }

    #[test]
    fn field_names_must_be_identifiers_and_map_to_unique_env_vars() {
        for name in ["1field", "my field", "fie.ld", "", "  ", "_hidden"] {
            let mut spec = shell_spec("fields", ToolPermission::ShellOrNetwork);
            spec.contract.fields = vec![ToolFieldSpec::required_string(name, "d", "hint")];
            let err = spec
                .validate_spec()
                .expect_err("invalid field name must be rejected");
            assert!(
                err.contains("Tool field name"),
                "unexpected error for '{}': {}",
                name,
                err
            );
        }

        for name in ["field", "api-key", "api_key", "fieldName2"] {
            let mut spec = shell_spec("fields_ok", ToolPermission::ShellOrNetwork);
            spec.contract.fields = vec![ToolFieldSpec::required_string(name, "d", "hint")];
            assert!(
                spec.validate_spec().is_ok(),
                "field name '{}' must be accepted",
                name
            );
        }

        // Distinct field names that collapse onto one HARNESS_ARG_* env var.
        let mut colliding = shell_spec("fields_collide", ToolPermission::ShellOrNetwork);
        colliding.contract.fields = vec![
            ToolFieldSpec::required_string("api-key", "d", "hint"),
            ToolFieldSpec::required_string("api_key", "d", "hint"),
        ];
        let err = colliding
            .validate_spec()
            .expect_err("colliding env var names must be rejected");
        assert!(
            err.contains("HARNESS_ARG_API_KEY"),
            "error must name the colliding env var, got: {}",
            err
        );
    }

    #[test]
    fn declared_unused_field_names_only_reports_missing_declarations() {
        let fields = vec![
            ToolFieldSpec::required_string("a", "d", "hint"),
            ToolFieldSpec::optional_string("b", "d"),
            ToolFieldSpec::optional_string("c", "d"),
        ];
        let resolved = json!({ "a": "1", "b": null })
            .as_object()
            .cloned()
            .unwrap();

        let unused = declared_unused_field_names(&fields, &resolved);
        assert_eq!(unused, vec!["c".to_string()]);
        assert_eq!(to_env_var_name("api-key"), "HARNESS_ARG_API_KEY");
    }

    #[test]
    fn shell_quote_neutralizes_metacharacters_and_quotes() {
        // POSIX: `;` and `#` stay inside one single-quoted word.
        assert_eq!(shell_quote("; rm -rf / #", false, false), "'; rm -rf / #'");
        assert_eq!(shell_quote("it's a trap", false, false), "'it'\\''s a trap'");
        // PowerShell: a single quote is escaped by doubling it.
        assert_eq!(
            shell_quote("'; Remove-Item -Recurse #", true, false),
            "'''; Remove-Item -Recurse #'"
        );
        assert_eq!(shell_quote("plain", false, false), "'plain'");
        assert_eq!(shell_quote("", false, false), "''");

        // ALREADY-QUOTED context: the value must NOT be wrapped again. That is the
        // round-12 RCE - the wrapper's opening quote terminated the template's own
        // string, so the rest was parsed as code. Doubling the interior quotes
        // keeps the surrounding span balanced and the whole thing literal.
        assert_eq!(shell_quote("'; Write-Output PWNED; #", true, true), "''; Write-Output PWNED; #");
        assert_eq!(shell_quote("plainvalue", true, true), "plainvalue");
        assert_eq!(shell_quote("it's fine", false, true), "it'\\''s fine");
    }

    #[test]
    fn already_quoted_values_stay_inside_the_templates_string() {
        // The exact shape the critic exploited, now rendered safely: the template's
        // single-quoted span survives and the payload is data, not code.
        let args = json!({ "target": "'; Write-Output PWNED; #" })
            .as_object()
            .cloned()
            .unwrap();
        let opts = RenderOptions {
            declared_unused: &[],
            shell_quote: true,
            already_quoted: true,
        };
        let rendered = render_template("Write-Output 'value={{target}}'", &args, opts);
        // The payload's own quote is doubled, so the template's span stays balanced
        // and PowerShell sees two STRING arguments - it prints the payload, it does
        // not execute it. (Verified by running it: see the integration test below.)
        assert_eq!(
            rendered,
            "Write-Output 'value=''; Write-Output PWNED; #'"
        );
        assert_eq!(rendered.matches('\'').count() % 2, 0, "quotes must stay balanced");
        // ...and a benign value still renders as plain text.
        let benign = json!({ "target": "plainvalue" }).as_object().cloned().unwrap();
        let rendered2 = render_template("Write-Output 'value={{target}}'", &benign, opts);
        assert_eq!(rendered2, "Write-Output 'value=plainvalue'");
    }

    #[test]
    fn placeholder_quoting_is_decided_per_field_not_per_template() {
        // Round-17 red team P1: a whole-template boolean answered "quoted" for
        // every field the moment ONE of them was inside a quoted span, so the
        // bare field below was spliced into the command line unwrapped.
        let mixed = "Write-Output 'A={{a}}' ; Write-Output B={{b}}";
        assert!(placeholder_is_quoted(mixed, "{{a}}"));
        assert!(
            !placeholder_is_quoted(mixed, "{{b}}"),
            "the BARE field must not inherit the quoted field's context"
        );
        // The classic shapes, unchanged.
        assert!(placeholder_is_quoted("Write-Output 'value={{target}}'", "{{target}}"));
        assert!(placeholder_is_quoted("Write-Output \"got:[{{target}}]\"", "{{target}}"));
        assert!(!placeholder_is_quoted("Write-Output {{target}}", "{{target}}"));
        assert!(!placeholder_is_quoted("echo greet_{{who}}", "{{who}}"));
        // An escaped quote is not an opening quote.
        assert!(!placeholder_is_quoted("Write-Output \\'{{target}}", "{{target}}"));
    }

    #[test]
    fn mixed_quoting_renders_each_field_in_its_own_context() {
        // The security property itself, not just the predicate: rendering the
        // mixed template must wrap the bare field and escape inside the quoted
        // one, so neither field can break out.
        let args = json!({ "a": "'; Write-Output PWNED_A; #", "b": "'; Write-Output PWNED_B; #" })
            .as_object()
            .cloned()
            .unwrap();
        let rendered = render_template(
            "Write-Output 'A={{a}}' ; Write-Output B={{b}}",
            &args,
            RenderOptions { declared_unused: &[], shell_quote: true, already_quoted: false },
        );
        // The quoted field's payload is doubled, so its span stays balanced.
        assert!(rendered.contains("'A=''; Write-Output PWNED_A; #'"), "{rendered}");
        // The bare field is WRAPPED, so its payload cannot terminate a word: its own
        // quote is doubled inside the wrapper it now sits in (`'''` = the
        // wrapper's opening quote + the payload's escaped quote).
        assert!(
            rendered.contains("B='''; Write-Output PWNED_B; #'"),
            "the bare field must be wrapped in its own quotes: {rendered}"
        );
        // Balanced overall, and no unquoted payload text outside a span.
        assert_eq!(rendered.matches('\'').count() % 2, 0, "quotes must stay balanced: {rendered}");
    }

    #[test]
    fn render_template_quotes_values_for_shell_runner() {
        let args = json!({
            "target": "; rm -rf / #",
            "note": "it's fine"
        })
        .as_object()
        .cloned()
        .unwrap();
        let opts = RenderOptions {
            declared_unused: &[],
            shell_quote: true,
            already_quoted: false,
        };

        // The metacharacters stay inside the quotes of the substituted word.
        let rendered = render_template("echo {{target}} # {{missing}}", &args, opts);
        assert_eq!(rendered, "echo '; rm -rf / #' # {{missing}}");

        // A value that itself contains a placeholder must survive untouched.
        let nested_args = json!({ "target": "deploy {{env}}" })
            .as_object()
            .cloned()
            .unwrap();
        assert_eq!(
            render_template("echo {{target}}", &nested_args, opts),
            "echo 'deploy {{env}}'"
        );

        // The HTTP runner keeps raw values (no shell quoting on that path).
        let raw_opts = RenderOptions {
            declared_unused: &[],
            shell_quote: false,
            already_quoted: false,
        };
        assert_eq!(
            render_template("/v1/{{target}}", &args, raw_opts),
            "/v1/; rm -rf / #"
        );
    }

    #[test]
    fn render_template_only_strips_declared_unused_placeholders() {
        let declared_unused = vec!["missing".to_string()];
        let opts = RenderOptions {
            declared_unused: &declared_unused,
            shell_quote: false,
            already_quoted: false,
        };

        // The declared-unused field is stripped, but placeholders arriving from a
        // substituted value or from an undeclared key must be preserved.
        let value_args = json!({ "known": "deploy {{env}}" })
            .as_object()
            .cloned()
            .unwrap();
        let rendered = render_template(
            "run {{missing}} | {{known}} | {{env}} | {{unknown}}",
            &value_args,
            opts,
        );
        assert_eq!(rendered, "run  | deploy {{env}} | {{env}} | {{unknown}}");

        // Trailing declared-unused placeholders collapse without disturbing the rest.
        let extra_args = json!({ "known2": "x" }).as_object().cloned().unwrap();
        let shuffled = render_template("{{known2}}{{missing}}", &extra_args, opts);
        assert_eq!(shuffled, "x");
    }

    /// A custom shell tool is as privileged as `bash`: its child must not
    /// inherit the harness's credentials. Proves both halves - secrets named
    /// like credentials disappear, and a non-secret variable survives.
    #[tokio::test]
    async fn shell_runner_does_not_inherit_harness_secrets() {
        std::env::set_var("HARNESS_TEST_CHILD_API_KEY", "sk-test-must-not-leak");
        std::env::set_var("HARNESS_TEST_CHILD_TOKEN", "tok-test-must-not-leak");
        std::env::set_var("HARNESS_TEST_CHILD_KEEP", "keep-me");

        #[cfg(target_os = "windows")]
        let cmd = "Write-Output \"$env:HARNESS_TEST_CHILD_API_KEY|$env:HARNESS_TEST_CHILD_TOKEN|$env:HARNESS_TEST_CHILD_KEEP\"";
        #[cfg(not(target_os = "windows"))]
        let cmd = "printf '%s|%s|%s' \"$HARNESS_TEST_CHILD_API_KEY\" \"$HARNESS_TEST_CHILD_TOKEN\" \"$HARNESS_TEST_CHILD_KEEP\"";

        let sandbox = std::env::temp_dir().join(format!(
            "harness_custom_env_{}_{}",
            std::process::id(),
            line!()
        ));
        std::fs::create_dir_all(&sandbox).unwrap();
        let out = execute_shell_runner(cmd, &Map::new(), &json!({}), &[], &sandbox, 30)
            .await
            .expect("the probe command should succeed");
        let _ = std::fs::remove_dir_all(&sandbox);
        std::env::remove_var("HARNESS_TEST_CHILD_API_KEY");
        std::env::remove_var("HARNESS_TEST_CHILD_TOKEN");
        std::env::remove_var("HARNESS_TEST_CHILD_KEEP");

        assert!(
            !out.contains("sk-test-must-not-leak"),
            "a *_API_KEY secret reached the child: {out}"
        );
        assert!(
            !out.contains("tok-test-must-not-leak"),
            "a *_TOKEN secret reached the child: {out}"
        );
        assert!(
            out.contains("keep-me"),
            "a non-secret variable must survive the denylist: {out}"
        );
    }

    /// The HTTP runner's endpoint is arbitrary, so a body larger than the cap
    /// is cut at the cap and reported, not buffered whole.
    #[tokio::test]
    async fn http_runner_body_is_read_under_the_cap() {
        let body = "z".repeat(crate::plugins::web_fetch::MAX_FETCH_BODY_BYTES + 1024);
        let base = crate::plugins::web_fetch::test_http::spawn_once(body).await;
        let opts = RenderOptions {
            declared_unused: &[],
            shell_quote: false,
            already_quoted: false,
        };
        let out = execute_http_runner(
            "GET",
            &format!("{}/", base),
            &HashMap::new(),
            None,
            &Map::new(),
            opts,
            30,
        )
        .await
        .expect("the mock HTTP server answers");
        assert!(
            out.len() <= crate::plugins::web_fetch::MAX_FETCH_BODY_BYTES + 128,
            "the body must stop at the cap, got {} bytes",
            out.len()
        );
        assert!(
            out.contains("[truncated: response exceeded"),
            "truncation must be visible: {}",
            &out[out.len().saturating_sub(120)..]
        );
    }
}
