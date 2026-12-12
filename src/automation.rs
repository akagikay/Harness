//! First-class automations: scheduled agent runs, standalone or bound to a project.
//!
//! An automation is a saved prompt plus a trigger and an optional model override.
//! Each run is a **log entry** ([`AutomationLog`]), not a conversation: runs execute on a
//! detached agent loop (see `crate::automation_runner`) and never appear in the session
//! list, so an automation that fires every few minutes cannot flood the UI.
//!
//! Automations are editable after creation through [`Automation::apply_edit`], which is
//! shared by the REST layer and the `manage_automations` tool.

use serde::{Deserialize, Serialize};

/// When an automation fires.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutomationTrigger {
    /// Fire every N seconds, between [`MIN_INTERVAL_SECS`] and [`MAX_INTERVAL_SECS`].
    Interval { every_secs: u64 },
    /// Fire on matching minutes of a 5-field cron expression.
    Cron { expr: String },
    /// Fire whenever the harness is idle and the automation is not already running.
    AlwaysOn,
    /// Only run when explicitly triggered.
    Manual,
}

impl Default for AutomationTrigger {
    fn default() -> Self {
        AutomationTrigger::Manual
    }
}

impl AutomationTrigger {
    /// Human-readable summary for the UI.
    pub fn describe(&self) -> String {
        match self {
            AutomationTrigger::Interval { every_secs } => {
                format!("Every {}", humanize_secs(*every_secs))
            }
            AutomationTrigger::Cron { expr } => format!("Cron: {expr}"),
            AutomationTrigger::AlwaysOn => "Always on".to_string(),
            AutomationTrigger::Manual => "Manual".to_string(),
        }
    }
}

/// Bounds for an [`AutomationTrigger::Interval`], in seconds.
///
/// The scheduler converts the stored `u64` to `i64` seconds for date math. A
/// value above `i64::MAX` wrapped negative, so an "every forever" automation
/// fired on every scheduler tick instead of never; one year is the practical
/// ceiling for an interval (longer periods are calendar schedules, which cron
/// already expresses) and keeps every conversion inside chrono's range.
pub const MIN_INTERVAL_SECS: u64 = 60;
pub const MAX_INTERVAL_SECS: u64 = 365 * 24 * 60 * 60;

/// The interval in seconds the scheduler actually uses.
///
/// Clamped rather than cast: configs written before [`MAX_INTERVAL_SECS`]
/// existed can still hold an arbitrary `u64`, and must not wrap.
fn interval_secs(every_secs: u64) -> i64 {
    every_secs.clamp(MIN_INTERVAL_SECS, MAX_INTERVAL_SECS) as i64
}

pub fn humanize_secs(secs: u64) -> String {
    if secs == 0 {
        return "0s".to_string();
    }
    if secs % 3600 == 0 && secs >= 3600 {
        format!("{}h", secs / 3600)
    } else if secs % 60 == 0 {
        format!("{}m", secs / 60)
    } else {
        format!("{}s", secs)
    }
}

/// Maximum characters of assistant output kept in a run log entry.
///
/// Run output is a log line, not a transcript: cap it so a chatty automation cannot
/// grow the log table without bound. A truncated entry is one character longer -
/// the ellipsis marking the cut is appended on top - which callers that measure
/// output (see `automation_runner`'s tests) rely on.
pub const AUTOMATION_OUTPUT_CAP: usize = 4000;

/// Ring-buffer caps for persisted run logs: the last [`AUTOMATION_LOG_PER_AUTOMATION_CAP`]
/// runs per automation and the last [`AUTOMATION_LOG_TOTAL_CAP`] runs overall.
pub const AUTOMATION_LOG_PER_AUTOMATION_CAP: usize = 200;
/// Overall cap across every automation (see [`AUTOMATION_LOG_PER_AUTOMATION_CAP`]).
pub const AUTOMATION_LOG_TOTAL_CAP: usize = 1000;

/// Roll-up of recent runs for one automation (used by the UI and the
/// `manage_automations` audit action).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LogSummary {
    /// Runs in the sample.
    pub runs: usize,
    /// Runs that finished successfully.
    pub success: usize,
    /// Runs that errored.
    pub failed: usize,
    /// Runs cancelled before finishing.
    pub stopped: usize,
    /// Runs still executing.
    pub running: usize,
    /// Mean duration of the finished runs, in milliseconds.
    pub avg_duration_ms: u64,
    /// Timestamp of the newest finished run (RFC3339).
    pub last_finished_at: Option<String>,
}

/// Summarize a slice of run logs. Empty input yields a zeroed summary.
pub fn summarize_logs(logs: &[AutomationLog]) -> LogSummary {
    let mut summary = LogSummary {
        runs: logs.len(),
        ..Default::default()
    };
    let mut durations: Vec<u64> = Vec::new();
    for log in logs {
        match log.status {
            AutomationRunStatus::Success => summary.success += 1,
            AutomationRunStatus::Failed => summary.failed += 1,
            AutomationRunStatus::Stopped => summary.stopped += 1,
            AutomationRunStatus::Running => summary.running += 1,
        }
        if let Some(ms) = log.duration_ms {
            durations.push(ms);
        }
        if let Some(ts) = log.finished_at.as_deref() {
            // Compare instants, not strings: an RFC3339 timestamp carries an
            // offset, so lexicographic order is only right while every row
            // shares one - a DST change or a row from another machine breaks it.
            let newer = match summary.last_finished_at.as_deref() {
                None => true,
                Some(cur) => match (parse_ts(ts), parse_ts(cur)) {
                    (Some(a), Some(b)) => a > b,
                    // Unparseable timestamps: keep the deterministic string order.
                    _ => ts > cur,
                },
            };
            if newer {
                summary.last_finished_at = Some(ts.to_string());
            }
        }
    }
    if !durations.is_empty() {
        let total: u64 = durations.iter().sum();
        summary.avg_duration_ms = total / durations.len() as u64;
    }
    summary
}

/// How a run was fired.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AutomationRunTrigger {
    /// Started by an explicit request (`POST /api/automations/:id/run`, tool `run`).
    Manual,
    /// Fired by the interval scheduler.
    Interval,
    /// Fired by a cron expression.
    Cron,
    /// Fired by the always-on scheduler.
    AlwaysOn,
    /// Reserved for future schedule kinds (kept for forward compatibility).
    Schedule,
}

impl AutomationRunTrigger {
    /// Stable string form used by the API and the database.
    pub fn as_str(&self) -> &'static str {
        match self {
            AutomationRunTrigger::Manual => "manual",
            AutomationRunTrigger::Interval => "interval",
            AutomationRunTrigger::Cron => "cron",
            AutomationRunTrigger::AlwaysOn => "always_on",
            AutomationRunTrigger::Schedule => "schedule",
        }
    }

    /// Derive the trigger label of a run from the automation's own trigger kind.
    pub fn from_trigger(trigger: &AutomationTrigger) -> Self {
        match trigger {
            AutomationTrigger::Interval { .. } => AutomationRunTrigger::Interval,
            AutomationTrigger::Cron { .. } => AutomationRunTrigger::Cron,
            AutomationTrigger::AlwaysOn => AutomationRunTrigger::AlwaysOn,
            AutomationTrigger::Manual => AutomationRunTrigger::Manual,
        }
    }
}

/// Lifecycle state of one automation run.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AutomationRunStatus {
    /// The turn is still executing.
    Running,
    /// The turn finished and produced an answer.
    Success,
    /// The turn errored out (model/tool failure or panic).
    Failed,
    /// The turn was cancelled before it finished.
    Stopped,
}

impl AutomationRunStatus {
    /// Stable string form used by the API and the database.
    pub fn as_str(&self) -> &'static str {
        match self {
            AutomationRunStatus::Running => "running",
            AutomationRunStatus::Success => "success",
            AutomationRunStatus::Failed => "failed",
            AutomationRunStatus::Stopped => "stopped",
        }
    }

    /// True once the run can no longer change state.
    pub fn is_terminal(&self) -> bool {
        !matches!(self, AutomationRunStatus::Running)
    }

    /// The `Automation::last_status` string the scheduler and UI expect.
    ///
    /// Mirrors the values the old session-backed implementation copied from a
    /// session's terminal status, so nothing downstream has to change.
    pub fn last_status_str(&self) -> &'static str {
        match self {
            AutomationRunStatus::Running => "running",
            AutomationRunStatus::Success => "completed",
            AutomationRunStatus::Failed => "failed",
            AutomationRunStatus::Stopped => "stopped",
        }
    }
}

/// One automation run: a log record, never a conversation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutomationLog {
    /// Stable run id, generated by the runner:
    /// `auto-<automation_id>-<unix_ms>-<seq>` (the sequence keeps two runs in
    /// one millisecond distinct).
    pub run_id: String,
    /// The automation that produced this run.
    pub automation_id: String,
    /// Denormalized name at run time, so logs outlive renames/deletes.
    pub automation_name: String,
    /// `running` | `success` | `failed` | `stopped`.
    pub status: AutomationRunStatus,
    /// `manual` | `interval` | `cron` | `always_on` | `schedule`.
    pub trigger: AutomationRunTrigger,
    /// RFC3339 start timestamp.
    pub started_at: String,
    /// RFC3339 end timestamp (absent while running).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// Wall-clock duration of the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Project the run was bound to, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Model/provider actually used (empty = harness default).
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub provider_id: String,
    /// Final assistant answer, truncated to [`AUTOMATION_OUTPUT_CAP`] characters
    /// plus the ellipsis that marks a truncation.
    #[serde(default)]
    pub output: String,
    /// Failure reason, when the run failed or was stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Telemetry counters (cheap to collect from the event stream).
    #[serde(default)]
    pub tool_calls: u64,
    #[serde(default)]
    pub tokens: u64,
}

impl AutomationLog {
    /// Start a new log entry for `automation`; `started_at` is RFC3339.
    pub fn start(
        automation: &Automation,
        run_id: String,
        trigger: AutomationRunTrigger,
        started_at: String,
    ) -> Self {
        Self {
            run_id,
            automation_id: automation.id.clone(),
            automation_name: automation.name.clone(),
            status: AutomationRunStatus::Running,
            trigger,
            started_at,
            finished_at: None,
            duration_ms: None,
            project_id: automation
                .project_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            model: automation.model.trim().to_string(),
            provider_id: automation.provider_id.trim().to_string(),
            output: String::new(),
            error: None,
            tool_calls: 0,
            tokens: 0,
        }
    }

    /// Truncate run output to [`AUTOMATION_OUTPUT_CAP`] characters.
    pub fn truncate_output(raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.chars().count() <= AUTOMATION_OUTPUT_CAP {
            return trimmed.to_string();
        }
        let mut out: String = trimmed.chars().take(AUTOMATION_OUTPUT_CAP).collect();
        out.push('…');
        out
    }

    /// True while the run has not reached a terminal state.
    pub fn is_running(&self) -> bool {
        self.status == AutomationRunStatus::Running
    }
}

/// An edit to an existing automation.
///
/// Every field is optional: `None` means "leave as is". `project_id` uses a nested
/// `Option` so it can distinguish "keep" from "make standalone" (`Some(None)`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AutomationEdit {
    pub name: Option<String>,
    pub description: Option<String>,
    pub prompt: Option<String>,
    /// `None` = keep, `Some(None)` = standalone, `Some(Some(id))` = bind to project.
    pub project_id: Option<Option<String>>,
    pub provider_id: Option<String>,
    pub model: Option<String>,
    pub enabled: Option<bool>,
    pub trigger: Option<AutomationTrigger>,
    /// `None` = keep, `Some(None)` = remove, `Some(Some(s))` = set.
    pub script: Option<Option<AutomationScript>>,
    /// `None` = keep, `Some(None)` = remove, `Some(Some(n))` = set.
    pub notify: Option<Option<AutomationNotify>>,
    /// `None` = keep, `Some(None)` = remove, `Some(Some(h))` = set.
    pub handoff: Option<Option<AutomationHandoff>>,
}

impl AutomationEdit {
    /// Parse an edit patch from JSON, accepting the same body shape as `create`.
    ///
    /// Unknown keys (including `id`) are ignored; malformed values are rejected with a
    /// user-facing error so create and edit share one code path.
    pub fn from_json(body: &serde_json::Value) -> Result<Self, String> {
        let obj = body
            .as_object()
            .ok_or_else(|| "Automation edit body must be a JSON object.".to_string())?;
        // A present field must have the right type. Silently ignoring a number
        // where a name belongs hides a client bug, and silently turning it into
        // "" (provider/model) CLEARS a setting the caller never meant to touch.
        // Null keeps its meaning: "leave alone" for name/prompt/description,
        // "clear" for provider/model.
        let text = |key: &str| -> Result<Option<String>, String> {
            match obj.get(key) {
                None | Some(serde_json::Value::Null) => Ok(None),
                Some(serde_json::Value::String(s)) => Ok(Some(s.trim().to_string())),
                Some(_) => Err(format!("Field '{key}' must be a string.")),
            }
        };
        let mut edit = AutomationEdit::default();
        if obj.contains_key("name") {
            edit.name = text("name")?;
        }
        if obj.contains_key("description") {
            edit.description = text("description")?;
        }
        if obj.contains_key("prompt") {
            edit.prompt = text("prompt")?;
        }
        if obj.contains_key("provider_id") {
            edit.provider_id = Some(text("provider_id")?.unwrap_or_default());
        }
        if obj.contains_key("model") {
            edit.model = Some(text("model")?.unwrap_or_default());
        }
        if let Some(v) = obj.get("enabled") {
            edit.enabled = Some(
                v.as_bool()
                    .ok_or_else(|| "Field 'enabled' must be a boolean.".to_string())?,
            );
        }
        if obj.contains_key("project_id") {
            edit.project_id = Some(match obj.get("project_id") {
                None | Some(serde_json::Value::Null) => None,
                Some(serde_json::Value::String(s)) => {
                    let t = s.trim();
                    if t.is_empty() {
                        None
                    } else {
                        Some(t.to_string())
                    }
                }
                Some(_) => {
                    return Err("Field 'project_id' must be a string or null.".to_string())
                }
            });
        }
        if let Some(v) = obj.get("trigger") {
            let trigger: AutomationTrigger = serde_json::from_value(v.clone())
                .map_err(|e| format!("Invalid 'trigger': {e}"))?;
            // Same validation the create path uses, so an edit can never save a
            // trigger the scheduler would reject at runtime.
            let probe = Automation {
                name: "probe".to_string(),
                prompt: "probe".to_string(),
                trigger: trigger.clone(),
                ..Default::default()
            };
            validate(&probe)?;
            edit.trigger = Some(trigger);
        }
        // The three additions. Without these arms a PATCH that changes the prompt
        // silently DESTROYS the script, the notify and the handoff: `apply_edit`
        // rebuilds from the edit, and anything the edit does not carry is left at
        // its default - which for all three is `None`. An operator who edits the
        // wording of an automation and loses its script has no way to learn that
        // happened except by noticing the behaviour change.
        if let Some(v) = obj.get("script") {
            match v {
                serde_json::Value::Null => edit.script = Some(None),
                other => {
                    let parsed: Option<AutomationScript> = serde_json::from_value(other.clone())
                        .map_err(|e| format!("Invalid 'script': {e}"))?;
                    edit.script = Some(parsed.filter(|s| !s.command.trim().is_empty()));
                }
            }
        }
        if let Some(v) = obj.get("notify") {
            match v {
                serde_json::Value::Null => edit.notify = Some(None),
                other => {
                    let parsed: Option<AutomationNotify> = serde_json::from_value(other.clone())
                        .map_err(|e| format!("Invalid 'notify': {e}"))?;
                    edit.notify = Some(parsed.filter(|n| !n.session_id.trim().is_empty()));
                }
            }
        }
        if let Some(v) = obj.get("handoff") {
            match v {
                serde_json::Value::Null => edit.handoff = Some(None),
                other => {
                    let parsed: Option<AutomationHandoff> = serde_json::from_value(other.clone())
                        .map_err(|e| format!("Invalid 'handoff': {e}"))?;
                    edit.handoff = Some(parsed.filter(|h| !h.target_id.trim().is_empty()));
                }
            }
        }
        Ok(edit)
    }
}

/// A shell command an automation runs around its agent turn.
///
/// The prompt turns into agent work; a script is ordinary shell work, which is a
/// different job. Garbage-collecting yesterday's artifacts, checking a URL, or
/// rotating a file should not cost a model call, and before this existed the only
/// way to do it was to ask the agent to run `bash` - a model round trip plus a
/// permission prompt for something a shell did perfectly well without thinking.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutomationScript {
    /// The command itself. Trimmed on use; never shell-interpreted here.
    #[serde(default)]
    pub command: String,
    /// Where it runs. Powershell on Windows, sh on Unix - the same shell
    /// `bash` uses, because there is no second shell to learn.
    #[serde(default)]
    pub shell: AutomationShell,
    /// Seconds. Clamped to the bash tool's range so a script cannot stall a run.
    ///
    /// Default 30 - the same number `tool_timeout_secs` ships. A bare
    /// `#[serde(default)]` on a u64 is 0, and the executor clamps 0 to 1, so
    /// every script that did not pin a timeout ran with a one-second fuse and
    /// "timed out" on any loaded machine. An explicit 1 is still honoured; only
    /// the UNSET case changes.
    #[serde(default = "default_script_timeout_secs")]
    pub timeout_secs: u64,
    /// When it runs.
    #[serde(default)]
    pub when: AutomationScriptWhen,
    /// Feed the command's output into the agent's prompt as context.
    ///
    /// Default true: a `before` script that prints the artifacts list is saying
    /// something the agent needs, which is usually why it was written. An `after`
    /// script whose output nobody will read runs just as well with this off.
    #[serde(default = "default_true")]
    pub feed_output: bool,
}

/// Which shell a script runs in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationShell {
    #[default]
    Auto,
    Powershell,
    Sh,
}

/// When a script runs relative to the agent turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationScriptWhen {
    #[default]
    Before,
    After,
    Both,
}

/// Default by hand rather than derived: the struct default and the serde
/// default must be the same number, and `feed_output` already needed a helper
/// here.
impl Default for AutomationScript {
    fn default() -> Self {
        Self {
            command: String::new(),
            shell: AutomationShell::default(),
            timeout_secs: default_script_timeout_secs(),
            when: AutomationScriptWhen::default(),
            feed_output: default_true(),
        }
    }
}

impl AutomationScriptWhen {
    /// Whether the script runs at the given point.
    pub fn includes(&self, before: bool) -> bool {
        matches!(
            (self, before),
            (AutomationScriptWhen::Before, true)
                | (AutomationScriptWhen::After, false)
                | (AutomationScriptWhen::Both, _)
        )
    }
}

/// Automation-to-automation messaging: start, or message, another automation.
///
/// The indirect path already existed - the agent inside one automation could call
/// `manage_automations` with `action: "run"` - but that costs a model round trip
/// and gives the caller a run id it then has to paste. A directed edge is
/// declarative, and it means "when this finishes, make that start" is a property
/// of the automation rather than of one run's reasoning.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AutomationHandoff {
    /// The automation to start or message when this one finishes.
    #[serde(default)]
    pub target_id: String,
    /// `start` = fire the target now. `message` = deliver text into it.
    #[serde(default)]
    pub mode: AutomationHandoffMode,
    /// What to deliver when `mode` is `message`. `{output}` is the run's output.
    #[serde(default)]
    pub message: String,
}

/// Whether a handoff starts the target or messages it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationHandoffMode {
    #[default]
    Start,
    Message,
}

impl Automation {
    /// The handoff target, if this automation has one and its id is not blank.
    pub fn handoff(&self) -> Option<&AutomationHandoff> {
        self.handoff.as_ref().filter(|h| !h.target_id.trim().is_empty())
    }
}

/// Where an automation delivers its own result when it finishes.
///
/// An automation runs as a detached agent loop with a run id, not a session, so
/// nothing it produces is visible to anyone unless it is written somewhere a
/// human looks. A `notify` is that somewhere: a running conversation the operator
/// already has open. Without it, an automation's output exists only in a log row
/// capped at 4000 characters and a ring buffer capped at 200.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AutomationNotify {
    /// The session to deliver to. Must be a live session id.
    #[serde(default)]
    pub session_id: String,
    /// `queue` appends as the next prompt; `steer` redirects the turn in flight.
    #[serde(default)]
    pub mode: AutomationNotifyMode,
    /// What to deliver. `{output}` is replaced by the run's output.
    #[serde(default)]
    pub content: String,
}

/// How a notification reaches its session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationNotifyMode {
    #[default]
    Queue,
    Steer,
}

impl Automation {
    /// The script to run, if this automation has one and its command is not blank.
    pub fn script(&self) -> Option<&AutomationScript> {
        self.script.as_ref().filter(|s| !s.command.trim().is_empty())
    }

    /// The notify target, if this automation has one and its session is not blank.
    pub fn notify(&self) -> Option<&AutomationNotify> {
        self.notify
            .as_ref()
            .filter(|n| !n.session_id.trim().is_empty())
    }
}

/// A saved automation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Automation {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// What the agent should do each run.
    pub prompt: String,
    /// `None` = standalone (no project workspace).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Optional model/provider override; empty = use the harness default.
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub trigger: AutomationTrigger,
    /// A shell command run around the agent turn. `None` = no script.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<AutomationScript>,
    /// A second automation to start or message when this one finishes. `None` =
    /// no directed edge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<AutomationHandoff>,
    /// Where the finished run is delivered. `None` = nowhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<AutomationNotify>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<String>,
    #[serde(default)]
    pub run_count: u64,
    /// `idle`, `running`, `completed`, `failed`, `stopped` — see
    /// [`AutomationRunStatus::last_status_str`].
    #[serde(default)]
    pub last_status: String,
}

/// The struct default must agree with the serde defaults: a persisted
/// automation without an `enabled` key deserializes as enabled, so a
/// `..Default::default()` construction must not silently create a disabled one.
impl Default for Automation {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            description: String::new(),
            prompt: String::new(),
            project_id: None,
            provider_id: String::new(),
            model: String::new(),
            enabled: true,
            trigger: AutomationTrigger::default(),
            script: None,
            handoff: None,
            notify: None,
            created_at: String::new(),
            last_run_at: None,
            run_count: 0,
            last_status: String::new(),
        }
    }
}

/// The automation script timeout, in seconds.
///
/// The serde attribute on `timeout_secs` names this, and the hand-written
/// `Default` arms it too. The executable is spawned with
/// `timeout_secs.clamp(1, 600)`, so 0 silently becomes a one-second fuse.
fn default_script_timeout_secs() -> u64 {
    30
}

fn default_true() -> bool {
    true
}

impl Automation {
    /// The last run time, when it is usable at `now`.
    ///
    /// A clock rollback (or a config restored from a machine whose clock runs
    /// ahead) leaves `last_run_at` in the future. Used raw - or clamped to
    /// `now` - it makes both triggers never due; ignored, the schedule catches
    /// up once and then runs normally again.
    fn last_run(&self, now: chrono::DateTime<chrono::Local>) -> Option<chrono::DateTime<chrono::Local>> {
        self.last_run_at
            .as_deref()
            .and_then(parse_ts)
            .filter(|last| *last <= now)
    }

    /// Whether this automation should fire at `now`, given whether it is already running.
    pub fn is_due(&self, now: chrono::DateTime<chrono::Local>, running: bool) -> bool {
        if !self.enabled || running {
            return false;
        }
        match &self.trigger {
            AutomationTrigger::Manual => false,
            AutomationTrigger::AlwaysOn => true,
            AutomationTrigger::Interval { every_secs } => {
                let every = interval_secs(*every_secs);
                match self.last_run(now) {
                    None => true,
                    Some(last) => (now - last).num_seconds() >= every,
                }
            }
            AutomationTrigger::Cron { expr } => {
                // Fire at most once per minute.
                if let Some(last) = self.last_run(now) {
                    if (now - last).num_seconds() < 60 {
                        return false;
                    }
                }
                cron_matches(expr, &now)
            }
        }
    }

    /// Apply an edit in place, preserving the automation's identity (`id`,
    /// `created_at`) and its run history (`last_run_at`, `run_count`, `last_status`).
    pub fn apply_edit(&mut self, edit: &AutomationEdit) {
        if let Some(name) = edit.name.as_ref().filter(|n| !n.trim().is_empty()) {
            self.name = name.trim().to_string();
        }
        if let Some(description) = &edit.description {
            self.description = description.trim().to_string();
        }
        if let Some(prompt) = edit.prompt.as_ref().filter(|p| !p.trim().is_empty()) {
            self.prompt = prompt.trim().to_string();
        }
        if let Some(project) = &edit.project_id {
            self.project_id = project.clone();
        }
        if let Some(provider) = &edit.provider_id {
            self.provider_id = provider.trim().to_string();
        }
        if let Some(model) = &edit.model {
            self.model = model.trim().to_string();
        }
        if let Some(enabled) = edit.enabled {
            self.enabled = enabled;
        }
        if let Some(trigger) = &edit.trigger {
            self.trigger = trigger.clone();
        }
        // `Option<Option<T>>`: the outer says "the body mentioned this field",
        // the inner carries the value - `None` meaning "clear it". An automation
        // edited through PATCH keeps its script unless the caller actually sent
        // `"script": null`, which is the only way to remove one.
        if let Some(script) = &edit.script {
            self.script = script.clone();
        }
        if let Some(notify) = &edit.notify {
            self.notify = notify.clone();
        }
        if let Some(handoff) = &edit.handoff {
            self.handoff = handoff.clone();
        }
    }

    /// RFC3339 timestamp of the next scheduled fire, when there is one.
    ///
    /// `None` for disabled automations, manual triggers, and cron expressions that
    /// cannot match within the search horizon (one year). `AlwaysOn` is always
    /// due, so it reports `now`.
    pub fn next_due_at(&self, now: chrono::DateTime<chrono::Local>) -> Option<String> {
        if !self.enabled {
            return None;
        }
        match &self.trigger {
            AutomationTrigger::Manual => None,
            AutomationTrigger::AlwaysOn => Some(now.to_rfc3339()),
            AutomationTrigger::Interval { every_secs } => {
                let every = chrono::Duration::seconds(interval_secs(*every_secs));
                // An overdue automation is due NOW, not at a timestamp in the
                // past: report the later of the scheduled slot and the present.
                let base = match self.last_run(now) {
                    Some(last) => last.checked_add_signed(every).unwrap_or(now).max(now),
                    None => now,
                };
                Some(base.to_rfc3339())
            }
            AutomationTrigger::Cron { expr } => {
                use chrono::TimeZone;
                // Do not re-report the minute that just fired.
                let mut cursor = now;
                if let Some(last) = self.last_run(now) {
                    if (now - last).num_seconds() < 60 {
                        cursor = now + chrono::Duration::minutes(1);
                    }
                }
                let spec = CronSpec::parse(expr)?;
                // Snap to the top of the minute, then scan up to a year forward:
                // a valid cron can be monthly or annual, and the old 8-day
                // horizon reported "no next run" for most of the month. The
                // parsed spec makes each probe arithmetic-only, and the date
                // fields are checked before the time fields.
                let secs = cursor.timestamp();
                let mut cursor = chrono::Local
                    .timestamp_opt(secs - (secs % 60), 0)
                    .single()
                    .unwrap_or(cursor);
                for _ in 0..(60 * 24 * 366) {
                    if spec.date_matches(&cursor) && spec.matches(&cursor) {
                        return Some(cursor.to_rfc3339());
                    }
                    cursor += chrono::Duration::minutes(1);
                }
                None
            }
        }
    }
}

fn parse_ts(s: &str) -> Option<chrono::DateTime<chrono::Local>> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.with_timezone(&chrono::Local))
}

/// One parsed cron field: comma-separated ranges, each with a step.
struct CronField {
    /// `(lo, hi, step)` per comma part.
    parts: Vec<(u32, u32, u32)>,
    /// The field's maximum, which is what identifies day-of-week (7).
    max: u32,
}

impl CronField {
    /// Parse one field, or `None` when it is malformed or out of `min..=max`.
    fn parse(raw: &str, min: u32, max: u32) -> Option<Self> {
        let mut parts = Vec::new();
        for part in raw.split(',') {
            let part = part.trim();
            if part.is_empty() {
                return None;
            }
            let (range, step, has_step) = match part.split_once('/') {
                Some((r, s)) => {
                    let step = s.trim().parse::<u32>().ok().filter(|s| *s > 0)?;
                    (r.trim(), step, true)
                }
                None => (part, 1, false),
            };
            let (lo, hi) = if range == "*" {
                (min, max)
            } else if let Some((a, b)) = range.split_once('-') {
                let a = a.trim().parse::<u32>().ok()?;
                let b = b.trim().parse::<u32>().ok()?;
                if a > b {
                    return None;
                }
                (a, b)
            } else {
                let v = range.parse::<u32>().ok()?;
                // `a/n` walks from `a` to the field max - the `0/15` idiom means
                // every 15 minutes - while a bare `a` is exactly one value.
                (v, if has_step { max } else { v })
            };
            if lo < min || hi > max {
                return None;
            }
            parts.push((lo, hi, step));
        }
        Some(Self { parts, max })
    }

    fn matches(&self, value: u32) -> bool {
        // Day-of-week accepts both 0 and 7 as Sunday. chrono reports Sunday as 0, so
        // when matching a DOW field for Sunday also test 7: a range like `5-7`
        // (Fri,Sat,Sun) or a list like `6,7` (Sat,Sun) is Sun-inclusive even
        // though the value handed to this function is 0.
        let candidates: [u32; 2] = if value == 0 && self.max == 7 {
            [0, 7]
        } else {
            [value, value]
        };
        self.parts.iter().any(|&(lo, hi, step)| {
            candidates
                .iter()
                .any(|&v| v >= lo && v <= hi && (v - lo) % step == 0)
        })
    }
}

/// A parsed 5-field cron expression (`min hour dom month dow`).
struct CronSpec {
    minute: CronField,
    hour: CronField,
    dom: CronField,
    month: CronField,
    dow: CronField,
}

impl CronSpec {
    fn parse(expr: &str) -> Option<Self> {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        let [minute, hour, dom, month, dow] = fields.as_slice() else {
            return None;
        };
        Some(Self {
            minute: CronField::parse(minute, 0, 59)?,
            hour: CronField::parse(hour, 0, 23)?,
            dom: CronField::parse(dom, 1, 31)?,
            month: CronField::parse(month, 1, 12)?,
            dow: CronField::parse(dow, 0, 7)?,
        })
    }

    fn matches(&self, now: &chrono::DateTime<chrono::Local>) -> bool {
        use chrono::{Datelike, Timelike};
        self.minute.matches(now.minute() as u32)
            && self.hour.matches(now.hour() as u32)
            && self.dom.matches(now.day())
            && self.month.matches(now.month())
            && self.dow.matches(now.weekday().num_days_from_sunday())
    }

    /// Only the calendar fields, the cheap part of [`Self::matches`].
    fn date_matches(&self, now: &chrono::DateTime<chrono::Local>) -> bool {
        use chrono::Datelike;
        self.dom.matches(now.day())
            && self.month.matches(now.month())
            && self.dow.matches(now.weekday().num_days_from_sunday())
    }
}

/// Match a 5-field cron expression (`min hour dom month dow`) against a time.
///
/// Supports `*`, `*/n`, `a`, `a/n`, `a-b`, `a-b/n` and comma lists. Day-of-week
/// uses 0=Sunday..6=Saturday (7 also accepted as Sunday).
pub fn cron_matches(expr: &str, now: &chrono::DateTime<chrono::Local>) -> bool {
    CronSpec::parse(expr)
        .map(|spec| spec.matches(now))
        .unwrap_or(false)
}

/// Validate an automation definition, returning a user-facing error.
pub fn validate(automation: &Automation) -> Result<(), String> {
    if automation.name.trim().is_empty() {
        return Err("Automation name cannot be empty.".to_string());
    }
    if automation.prompt.trim().is_empty() {
        return Err("Automation prompt cannot be empty.".to_string());
    }
    match &automation.trigger {
        AutomationTrigger::Cron { expr } => {
            let fields: Vec<&str> = expr.split_whitespace().collect();
            if fields.len() != 5 {
                return Err(
                    "Cron expression must have 5 fields: minute hour day month weekday.".to_string(),
                );
            }
            for (f, (lo, hi)) in fields
                .iter()
                .zip([(0u32, 59u32), (0, 23), (1, 31), (1, 12), (0, 7)])
            {
                // The same parser the matcher uses, so nothing can validate but
                // never match (or the reverse).
                if CronField::parse(f, lo, hi).is_none() {
                    return Err(format!("Invalid cron field '{f}'."));
                }
            }
        }
        AutomationTrigger::Interval { every_secs } => {
            if *every_secs < MIN_INTERVAL_SECS {
                return Err(format!(
                    "Interval must be at least {MIN_INTERVAL_SECS} seconds."
                ));
            }
            if *every_secs > MAX_INTERVAL_SECS {
                return Err(format!(
                    "Interval must be at most {} days.",
                    MAX_INTERVAL_SECS / (24 * 60 * 60)
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Datelike, TimeZone, Timelike};

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> chrono::DateTime<chrono::Local> {
        chrono::Local.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
    }

    #[test]
    fn cron_star_matches_every_minute() {
        assert!(cron_matches("* * * * *", &at(2026, 11, 27, 13, 37)));
    }

    #[test]
    fn cron_step_and_literal() {
        assert!(cron_matches("*/15 * * * *", &at(2026, 11, 27, 9, 30)));
        assert!(!cron_matches("*/15 * * * *", &at(2026, 11, 27, 9, 31)));
        assert!(cron_matches("0 9 * * *", &at(2026, 11, 27, 9, 0)));
        assert!(!cron_matches("0 9 * * *", &at(2026, 11, 27, 10, 0)));
    }

    #[test]
    fn cron_ranges_and_lists() {
        assert!(cron_matches("0 9-17 * * 1-5", &at(2026, 11, 27, 12, 0)));
        assert!(!cron_matches("0 9-17 * * 1-5", &at(2026, 11, 29, 12, 0)));
        assert!(cron_matches("0 0 1,15 * *", &at(2026, 11, 15, 0, 0)));
    }

    #[test]
    fn cron_dow_seven_is_sunday_and_ranges_include_sunday() {
        // 2026-11-29 is a Sunday (chrono num_days_from_sunday == 0).
        let sunday = at(2026, 11, 29, 0, 0);
        assert_eq!(sunday.weekday().num_days_from_sunday(), 0);
        // Literal 7 and 0 both mean Sunday.
        assert!(cron_matches("0 0 * * 7", &sunday), "7 must mean Sunday");
        assert!(cron_matches("0 0 * * 0", &sunday), "0 must mean Sunday");
        // Ranges and lists that include 7 must include Sunday.
        assert!(cron_matches("0 0 * * 5-7", &sunday), "5-7 = Fri,Sat,Sun");
        assert!(cron_matches("0 0 * * 1-7", &sunday), "1-7 = every day");
        assert!(cron_matches("0 0 * * 6,7", &sunday), "6,7 = Sat,Sun");
        // A range that excludes Sunday must still NOT match Sunday.
        assert!(!cron_matches("0 0 * * 1-6", &sunday), "1-6 = Mon..Sat, no Sunday");
    }

    #[test]
    fn invalid_cron_rejected() {
        assert!(!cron_matches("* * *", &at(2026, 11, 27, 0, 0)));
        assert!(!cron_matches("* * * * 9", &at(2026, 11, 27, 0, 0)));
    }

    #[test]
    fn interval_due_logic() {
        let mut a = Automation {
            id: "a".into(),
            name: "A".into(),
            description: String::new(),
            prompt: "p".into(),
            project_id: None,
            provider_id: String::new(),
            model: String::new(),
            enabled: true,
            trigger: AutomationTrigger::Interval { every_secs: 600 },
            created_at: String::new(),
            script: None,
            handoff: None,
            notify: None,
            last_run_at: None,
            run_count: 0,
            last_status: String::new(),
        };
        let now = at(2026, 11, 27, 12, 0);
        assert!(a.is_due(now, false), "never run => due");
        assert!(!a.is_due(now, true), "running => not due");
        a.last_run_at = Some((now - chrono::Duration::seconds(300)).to_rfc3339());
        assert!(!a.is_due(now, false), "too recent");
        a.last_run_at = Some((now - chrono::Duration::seconds(700)).to_rfc3339());
        assert!(a.is_due(now, false), "elapsed");
        a.enabled = false;
        assert!(!a.is_due(now, false), "disabled");
    }

    #[test]
    fn manual_and_always_on() {
        let now = at(2026, 11, 27, 12, 0);
        let mut a = Automation {
            id: "a".into(),
            name: "A".into(),
            description: String::new(),
            prompt: "p".into(),
            project_id: None,
            provider_id: String::new(),
            model: String::new(),
            enabled: true,
            trigger: AutomationTrigger::Manual,
            created_at: String::new(),
            script: None,
            handoff: None,
            notify: None,
            last_run_at: None,
            run_count: 0,
            last_status: String::new(),
        };
        assert!(!a.is_due(now, false));
        a.trigger = AutomationTrigger::AlwaysOn;
        assert!(a.is_due(now, false));
    }

    #[test]
    fn validate_rules() {
        let mut a = Automation {
            id: "a".into(),
            name: "Watcher".into(),
            description: String::new(),
            prompt: "check".into(),
            project_id: None,
            provider_id: String::new(),
            model: String::new(),
            enabled: true,
            trigger: AutomationTrigger::Cron { expr: "*/10 * * * *".into() },
            created_at: String::new(),
            script: None,
            handoff: None,
            notify: None,
            last_run_at: None,
            run_count: 0,
            last_status: String::new(),
        };
        assert!(validate(&a).is_ok());
        a.trigger = AutomationTrigger::Cron { expr: "bad".into() };
        assert!(validate(&a).is_err());
        a.trigger = AutomationTrigger::Interval { every_secs: 10 };
        assert!(validate(&a).is_err());
        a.trigger = AutomationTrigger::Manual;
        a.name = "  ".into();
        assert!(validate(&a).is_err());
    }

    fn sample(id: &str) -> Automation {
        Automation {
            id: id.into(),
            name: "Watcher".into(),
            description: "desc".into(),
            prompt: "check".into(),
            project_id: None,
            provider_id: String::new(),
            model: String::new(),
            enabled: true,
            trigger: AutomationTrigger::Cron { expr: "*/10 * * * *".into() },
            script: None,
            handoff: None,
            notify: None,
            created_at: "2026-01-01T00:00:00+00:00".into(),
            last_run_at: None,
            run_count: 0,
            last_status: "idle".into(),
        }
    }

    #[test]
    fn edit_round_trip_preserves_identity_and_history() {
        let mut a = sample("watcher");
        a.project_id = Some("proj".into());
        a.run_count = 7;
        a.last_run_at = Some("2026-02-02T02:02:02+00:00".into());
        a.last_status = "completed".into();

        let edit = AutomationEdit::from_json(&serde_json::json!({
            "name": "  Renamed Watcher  ",
            "description": "new desc",
            "prompt": "check twice",
            "project_id": null,
            "model": "gpt-x",
            "provider_id": " openai ",
            "enabled": false,
            "trigger": { "kind": "interval", "every_secs": 900 },
            // Unknown/ignored keys must not break an edit.
            "id": "someone-else",
            "run_count": 999
        }))
        .expect("edit parses");
        a.apply_edit(&edit);

        assert_eq!(a.id, "watcher", "identity is preserved");
        assert_eq!(a.created_at, "2026-01-01T00:00:00+00:00");
        assert_eq!(a.name, "Renamed Watcher");
        assert_eq!(a.description, "new desc");
        assert_eq!(a.prompt, "check twice");
        assert_eq!(a.project_id, None, "null clears the project binding");
        assert_eq!(a.model, "gpt-x");
        assert_eq!(a.provider_id, "openai");
        assert!(!a.enabled);
        assert_eq!(a.trigger, AutomationTrigger::Interval { every_secs: 900 });
        assert_eq!(a.run_count, 7, "run history is preserved");
        assert_eq!(a.last_run_at.as_deref(), Some("2026-02-02T02:02:02+00:00"));
        assert_eq!(a.last_status, "completed");
        assert!(validate(&a).is_ok(), "an edited automation must still validate");
    }

    /// An edit that does not mention the script, the notify or the handoff must NOT
    /// silently drop them.
    ///
    /// The operator asked for automations that use scripts and message each other,
    /// and both worked when created. Then an edit wiped them: `AutomationEdit`
    /// carried no arm for the three fields, so `apply_edit` left them at the
    /// default, which is `None`. Editing the wording of an automation's prompt
    /// therefore deleted its script, its delivery and its directed edge - and the
    /// only way to notice was the behaviour change.
    #[test]
    fn an_edit_that_is_silent_about_the_new_fields_keeps_them() {
        let mut a = Automation {
            name: "A".into(),
            prompt: "do it".into(),
            ..Default::default()
        };
        a.script = Some(AutomationScript {
            command: "Write-Output keep".into(),
            ..Default::default()
        });
        a.notify = Some(AutomationNotify {
            session_id: "ses-live".into(),
            ..Default::default()
        });
        a.handoff = Some(AutomationHandoff {
            target_id: "other".into(),
            ..Default::default()
        });

        // A patch that changes the prompt and says nothing else.
        let edit = AutomationEdit::from_json(&serde_json::json!({ "prompt": "do it better" }))
            .expect("a prompt-only patch parses");
        a.apply_edit(&edit);

        assert_eq!(a.prompt, "do it better", "the edit itself must land");
        assert!(
            a.script.as_ref().is_some_and(|s| s.command.contains("keep")),
            "an edit that does not mention the script must not delete it: {:?}", a.script
        );
        assert!(
            a.notify.as_ref().is_some_and(|n| n.session_id == "ses-live"),
            "an edit that does not mention the notify must not delete it: {:?}", a.notify
        );
        assert!(
            a.handoff.as_ref().is_some_and(|h| h.target_id == "other"),
            "an edit that does not mention the handoff must not delete it: {:?}", a.handoff
        );

        // And an explicit null removes it, which is the only way to remove one.
        let clear = AutomationEdit::from_json(&serde_json::json!({ "script": null }))
            .expect("an explicit null parses");
        a.apply_edit(&clear);
        assert!(
            a.script.is_none(),
            "an explicit `\"script\": null` must remove it: {:?}", a.script
        );
    }

    /// The stored shape decides this, not the struct literal: an automation saved
    /// by an older build has no `timeout_secs` key, and `#[serde(default)]` on a
    /// u64 would answer 0 — which the executor clamps to a one-second fuse.
    #[test]
    fn an_automation_script_with_no_timeout_gets_a_usable_one() {
        let script: AutomationScript =
            serde_json::from_str(r#"{"command":"Write-Output hi"}"#).expect("a minimal script parses");
        assert_eq!(script.timeout_secs, 30, "an unset timeout must not be a 1s fuse");
        assert_eq!(
            AutomationScript::default().timeout_secs,
            30,
            "the struct default agrees with the serde default"
        );
        // And an explicit value is still honoured, including a deliberately tiny one.
        let pinned: AutomationScript =
            serde_json::from_str(r#"{"command":"x","timeout_secs":2}"#).expect("a pinned script parses");
        assert_eq!(pinned.timeout_secs, 2, "an explicit timeout is the operator's");
    }

    #[test]
    fn edit_absent_fields_keep_existing_values() {
        let mut a = sample("watcher");
        a.project_id = Some("proj".into());
        let edit = AutomationEdit::from_json(&serde_json::json!({ "enabled": false }))
            .expect("partial edit parses");
        a.apply_edit(&edit);
        assert_eq!(a.name, "Watcher");
        assert_eq!(a.prompt, "check");
        assert_eq!(a.project_id.as_deref(), Some("proj"));
        assert_eq!(a.trigger, AutomationTrigger::Cron { expr: "*/10 * * * *".into() });
        assert!(!a.enabled);
    }

    #[test]
    fn edit_rejects_malformed_fields() {
        assert!(AutomationEdit::from_json(&serde_json::json!({"enabled": "yes"})).is_err());
        assert!(AutomationEdit::from_json(&serde_json::json!({"project_id": 5})).is_err());
        assert!(AutomationEdit::from_json(&serde_json::json!({"trigger": {"kind":"cron","expr":"x"}})).is_err());
        assert!(AutomationEdit::from_json(&serde_json::json!([1, 2])).is_err());
    }

    #[test]
    fn edited_trigger_is_validated_by_the_shared_helper() {
        let mut a = sample("watcher");
        // The edit parser validates with the same helper as create, so an
        // out-of-range interval is rejected at parse time rather than later.
        let bad = AutomationEdit::from_json(&serde_json::json!({
            "trigger": { "kind": "interval", "every_secs": 5 }
        }));
        assert!(bad.is_err(), "a 5s interval must be rejected");
        // A valid trigger round-trips through the shared validation.
        let edit = AutomationEdit::from_json(&serde_json::json!({
            "trigger": { "kind": "interval", "every_secs": 120 }
        }))
        .expect("parses");
        a.apply_edit(&edit);
        assert!(validate(&a).is_ok());
        assert_eq!(a.trigger, AutomationTrigger::Interval { every_secs: 120 });
    }

    #[test]
    fn next_due_at_reports_interval_cron_and_manual() {
        let now = at(2026, 11, 27, 12, 0);

        let mut manual = sample("m");
        manual.trigger = AutomationTrigger::Manual;
        assert_eq!(manual.next_due_at(now), None);

        let mut interval = sample("i");
        interval.trigger = AutomationTrigger::Interval { every_secs: 900 };
        assert_eq!(interval.next_due_at(now), Some(now.to_rfc3339()));
        interval.last_run_at = Some((now - chrono::Duration::seconds(120)).to_rfc3339());
        assert_eq!(
            interval.next_due_at(now),
            Some((now + chrono::Duration::seconds(780)).to_rfc3339())
        );

        // An overdue interval reports NOW, not a slot in the past.
        interval.last_run_at = Some((now - chrono::Duration::seconds(1000)).to_rfc3339());
        assert_eq!(interval.next_due_at(now), Some(now.to_rfc3339()));

        interval.enabled = false;
        assert_eq!(interval.next_due_at(now), None, "disabled => never due");
        interval.enabled = true;

        let mut cron = sample("c");
        cron.trigger = AutomationTrigger::Cron { expr: "*/15 * * * *".into() };
        cron.last_run_at = Some(now.to_rfc3339());
        let next = cron.next_due_at(now).expect("cron has a next slot");
        let parsed = chrono::DateTime::parse_from_rfc3339(&next).unwrap();
        assert_eq!(parsed.minute(), 15);
        assert_eq!(parsed.second(), 0);

        // An expression that never matches has no next slot.
        cron.trigger = AutomationTrigger::Cron { expr: "0 0 30 2 *".into() };
        cron.last_run_at = None;
        assert_eq!(cron.next_due_at(now), None);
    }

    #[test]
    fn run_log_lifecycle_and_status_strings() {
        let auto = sample("watcher");
        let log = AutomationLog::start(
            &auto,
            "watcher-1700000000000".into(),
            AutomationRunTrigger::Cron,
            "2026-11-27T12:00:00+00:00".into(),
        );
        assert!(log.is_running());
        assert_eq!(log.status.as_str(), "running");
        assert_eq!(log.trigger.as_str(), "cron");
        assert_eq!(log.automation_name, "Watcher");
        assert_eq!(log.duration_ms, None);
        assert_eq!(log.output, "");

        assert_eq!(AutomationRunStatus::Success.last_status_str(), "completed");
        assert_eq!(AutomationRunStatus::Failed.last_status_str(), "failed");
        assert_eq!(AutomationRunStatus::Stopped.last_status_str(), "stopped");
        assert_eq!(AutomationRunStatus::Running.last_status_str(), "running");
        assert!(AutomationRunStatus::Success.is_terminal());
        assert!(!AutomationRunStatus::Running.is_terminal());

        assert_eq!(
            AutomationRunTrigger::from_trigger(&AutomationTrigger::AlwaysOn),
            AutomationRunTrigger::AlwaysOn
        );
        assert_eq!(
            AutomationRunTrigger::from_trigger(&AutomationTrigger::Manual),
            AutomationRunTrigger::Manual
        );
    }

    #[test]
    fn cron_bare_value_with_step_walks_to_the_field_max() {
        // `0/15` is the common "every 15 minutes" idiom: 0, 15, 30, 45. It used
        // to mean just minute 0, so it fired hourly instead.
        assert!(cron_matches("0/15 * * * *", &at(2026, 11, 27, 9, 30)));
        assert!(cron_matches("0/15 * * * *", &at(2026, 11, 27, 9, 45)));
        assert!(!cron_matches("0/15 * * * *", &at(2026, 11, 27, 9, 31)));
        assert!(cron_matches("5/20 * * * *", &at(2026, 11, 27, 9, 45)));
        assert!(cron_matches("5/20 * * * *", &at(2026, 11, 27, 9, 5)));
        assert!(!cron_matches("5/20 * * * *", &at(2026, 11, 27, 9, 10)));
        // A bare value is still exactly one value.
        assert!(cron_matches("5 * * * *", &at(2026, 11, 27, 9, 5)));
        assert!(!cron_matches("5 * * * *", &at(2026, 11, 27, 9, 6)));
        // The validator accepts what the matcher understands.
        let mut a = sample("quarter-hour");
        a.trigger = AutomationTrigger::Cron { expr: "0/15 * * * *".into() };
        assert!(validate(&a).is_ok());
    }

    #[test]
    fn next_due_at_finds_monthly_and_yearly_slots() {
        let now = at(2026, 11, 27, 12, 0);
        let mut a = sample("monthly");
        a.trigger = AutomationTrigger::Cron { expr: "0 0 1 * *".into() };
        let next = a.next_due_at(now).expect("a monthly cron has a next slot");
        let parsed = chrono::DateTime::parse_from_rfc3339(&next).unwrap();
        assert_eq!((parsed.year(), parsed.month(), parsed.day()), (2026, 12, 1));
        assert_eq!((parsed.hour(), parsed.minute()), (0, 0));

        a.trigger = AutomationTrigger::Cron { expr: "0 0 1 1 *".into() };
        let next = a.next_due_at(now).expect("a yearly cron has a next slot");
        let parsed = chrono::DateTime::parse_from_rfc3339(&next).unwrap();
        assert_eq!((parsed.year(), parsed.month(), parsed.day()), (2027, 1, 1));
    }

    #[test]
    fn an_absurd_interval_does_not_fire_every_tick() {
        let now = at(2026, 11, 27, 12, 0);
        let mut a = sample("huge");
        a.trigger = AutomationTrigger::Interval { every_secs: u64::MAX };
        // A never-run automation is due once, whatever its interval.
        assert!(a.is_due(now, false));
        a.last_run_at = Some((now - chrono::Duration::seconds(10)).to_rfc3339());
        // u64::MAX seconds used to wrap to -1 as i64, so elapsed >= every was
        // always true and the automation fired on every scheduler tick.
        assert!(!a.is_due(now, false), "ten seconds is not an interval");
        let next = a.next_due_at(now).expect("still scheduled");
        let parsed = chrono::DateTime::parse_from_rfc3339(&next).unwrap();
        assert_eq!(
            parsed.timestamp() - now.timestamp(),
            MAX_INTERVAL_SECS as i64 - 10,
            "the next slot uses the clamped interval, not a wrapped one"
        );
        // And a new one cannot be stored at all.
        a.last_run_at = None;
        assert!(validate(&a).is_err(), "an interval beyond the max is rejected");
        a.trigger = AutomationTrigger::Interval { every_secs: MAX_INTERVAL_SECS };
        assert!(validate(&a).is_ok(), "the max itself is allowed");
    }

    #[test]
    fn a_future_last_run_does_not_wedge_the_schedule() {
        let now = at(2026, 11, 27, 12, 0);
        let mut a = sample("future");
        a.trigger = AutomationTrigger::Interval { every_secs: 600 };
        a.last_run_at = Some((now + chrono::Duration::hours(5)).to_rfc3339());
        assert!(a.is_due(now, false), "an impossible stamp is ignored, so the run catches up");
        assert_eq!(
            a.next_due_at(now),
            Some(now.to_rfc3339()),
            "the future stamp is not used for the next slot either"
        );

        // After the catch-up run the stamp is real again and the guard applies.
        a.last_run_at = Some(now.to_rfc3339());
        a.trigger = AutomationTrigger::Cron { expr: "* * * * *".into() };
        assert!(!a.is_due(now + chrono::Duration::seconds(30), false), "once per minute");
        assert!(a.is_due(now + chrono::Duration::minutes(2), false));
    }

    fn finished_log(run_id: &str, finished_at: &str) -> AutomationLog {
        AutomationLog {
            run_id: run_id.into(),
            automation_id: "a".into(),
            automation_name: "A".into(),
            status: AutomationRunStatus::Success,
            trigger: AutomationRunTrigger::Manual,
            started_at: finished_at.into(),
            finished_at: Some(finished_at.into()),
            duration_ms: Some(1000),
            project_id: None,
            model: String::new(),
            provider_id: String::new(),
            output: String::new(),
            error: None,
            tool_calls: 0,
            tokens: 0,
        }
    }

    #[test]
    fn summary_picks_the_newest_finished_run_by_instant_not_string() {
        // 13:00+01:00 is 12:00 UTC: lexicographically it sorts AFTER
        // 12:30+00:00, but it is half an hour EARLIER.
        let logs = vec![
            finished_log("a", "2026-11-27T13:00:00+01:00"),
            finished_log("b", "2026-11-27T12:30:00+00:00"),
        ];
        let summary = summarize_logs(&logs);
        assert_eq!(summary.runs, 2);
        assert_eq!(summary.success, 2);
        assert_eq!(
            summary.last_finished_at.as_deref(),
            Some("2026-11-27T12:30:00+00:00"),
            "the newest instant wins, not the biggest string"
        );
        assert_eq!(summary.avg_duration_ms, 1000);
    }

    #[test]
    fn edit_rejects_non_string_text_fields_instead_of_dropping_them() {
        // A wrong type used to be ignored (`name`) or silently CLEAR the value
        // (`provider_id`/`model`), which contradicts the documented contract.
        for body in [
            serde_json::json!({"name": 5}),
            serde_json::json!({"description": true}),
            serde_json::json!({"prompt": ["x"]}),
            serde_json::json!({"provider_id": 5}),
            serde_json::json!({"model": {}}),
        ] {
            assert!(
                AutomationEdit::from_json(&body).is_err(),
                "a malformed text field must be rejected, not ignored or cleared: {body}"
            );
        }
        // Null keeps its old meaning: clear the model/provider override.
        let edit = AutomationEdit::from_json(&serde_json::json!({"provider_id": null, "model": null}))
            .expect("null parses");
        assert_eq!(edit.provider_id, Some(String::new()));
        assert_eq!(edit.model, Some(String::new()));
    }

    #[test]
    fn humanize_secs_reads_naturally() {
        assert_eq!(humanize_secs(0), "0s");
        assert_eq!(humanize_secs(45), "45s");
        assert_eq!(humanize_secs(90), "90s");
        assert_eq!(humanize_secs(600), "10m");
        assert_eq!(humanize_secs(5400), "90m");
        assert_eq!(humanize_secs(7200), "2h");
    }

    #[test]
    fn the_struct_default_agrees_with_the_serde_defaults() {
        let a = Automation::default();
        assert!(a.enabled, "a default automation is enabled, like a deserialized one");
        assert_eq!(a.trigger, AutomationTrigger::Manual);
        let parsed: Automation = serde_json::from_str(r#"{"name":"n","prompt":"p"}"#).unwrap();
        assert!(parsed.enabled, "serde default");
        assert_eq!(parsed.trigger, AutomationTrigger::Manual);
    }

    #[test]
    fn run_log_output_is_capped() {
        assert_eq!(AutomationLog::truncate_output("  hi  "), "hi");
        assert_eq!(AutomationLog::truncate_output(""), "");
        let long = "x".repeat(AUTOMATION_OUTPUT_CAP + 500);
        let capped = AutomationLog::truncate_output(&long);
        assert_eq!(capped.chars().count(), AUTOMATION_OUTPUT_CAP + 1);
        assert!(capped.ends_with('…'));

        // Multi-byte input must not panic on the char boundary.
        let emoji = "🙂".repeat(AUTOMATION_OUTPUT_CAP + 10);
        assert_eq!(
            AutomationLog::truncate_output(&emoji).chars().count(),
            AUTOMATION_OUTPUT_CAP + 1
        );
    }
}
