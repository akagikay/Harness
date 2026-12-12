//! Running automations: turn a due automation into a **detached agent run**.
//!
//! An automation run is deliberately *not* a conversation. It reuses the normal agent
//! loop (`AgentLoopRunner`) but with a run id instead of a session id, so it never enters
//! `AppState::sessions`, never shows up in `GET /api/sessions`, and never writes a
//! conversation row. What survives a run is an [`AutomationLog`] entry plus the
//! automation's `last_status` / `run_count` bookkeeping.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{broadcast, mpsc, Notify};

use crate::automation::{
    Automation, AutomationLog, AutomationRunStatus, AutomationRunTrigger,
    AUTOMATION_LOG_PER_AUTOMATION_CAP, AUTOMATION_LOG_TOTAL_CAP,
};
use crate::config::HarnessConfig;
use crate::engine::events::HarnessEvent;
use crate::engine::loop_runner::AgentLoopRunner;
use crate::models::google_search_client::is_google_search_model;
use crate::models::{mock_client::MockClient, openai_client::OpenAiClient, ModelAdapter};
use crate::state::AppState;

/// Cap on script output fed into the prompt.
///
/// A script's output is context, not a transcript: a chatty command could
/// otherwise grow the prompt without bound, and the prune that runs later is
/// lossy in a way the operator cannot see.
const SCRIPT_OUTPUT_PROMPT_CAP: usize = 8_000;

/// Bytes of each script stream kept from its start.
const SCRIPT_OUTPUT_HEAD_BYTES: usize = 16 * 1024;

/// Bytes of each script stream kept from its end.
///
/// The tail is what makes a capped capture useful for a failure: the exit
/// reason is usually the last thing a chatty command prints, and a pure head
/// cap would throw it away.
const SCRIPT_OUTPUT_TAIL_BYTES: usize = 16 * 1024;

/// Drain one child pipe to EOF, keeping only its head and a rolling tail.
///
/// The pipe must be read continuously - a script that outruns its reader
/// blocks on a full pipe and then dies of the timeout - but holding all of it
/// is how a chatty command spikes memory to gigabytes. Only `head_cap` bytes
/// from the start and the last `tail_cap` bytes are kept; the returned total
/// lets the caller say how much was dropped.
async fn read_stream_capped<R>(
    mut reader: R,
    head_cap: usize,
    tail_cap: usize,
) -> (Vec<u8>, Vec<u8>, usize)
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt;

    let mut head: Vec<u8> = Vec::new();
    let mut tail: std::collections::VecDeque<u8> = std::collections::VecDeque::new();
    let mut total = 0usize;
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                total += n;
                let bytes = &chunk[..n];
                let head_take = head_cap.saturating_sub(head.len()).min(bytes.len());
                head.extend_from_slice(&bytes[..head_take]);
                if tail_cap > 0 {
                    for &byte in &bytes[head_take..] {
                        if tail.len() == tail_cap {
                            tail.pop_front();
                        }
                        tail.push_back(byte);
                    }
                }
            }
            Err(_) => break,
        }
    }
    (head, tail.into(), total)
}

/// Join a stream's head and tail, with a visible notice when bytes were dropped.
fn render_stream_capped(head: &[u8], tail: &[u8], total: usize, label: &str) -> String {
    if total <= head.len() + tail.len() {
        let mut all = Vec::with_capacity(head.len() + tail.len());
        all.extend_from_slice(head);
        all.extend_from_slice(tail);
        return String::from_utf8_lossy(&all).into_owned();
    }
    let dropped = total - head.len() - tail.len();
    let mut text = String::from_utf8_lossy(head).into_owned();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&format!(
        "[... truncated: {dropped} of {total} bytes of {label} dropped ...]"
    ));
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&String::from_utf8_lossy(tail));
    text
}

/// Run an automation script and return its combined output.
///
/// The command is passed to the shell as ONE argv element - never through a
/// shell string that re-parses it - which is the same discipline
/// `crate::plugins::bash` uses and the same reason: a command assembled by
/// concatenation is a command the operator did not write.
///
/// The timeout is clamped to the bash tool's range so a script cannot stall a run
/// forever, and a process that outlives it is killed rather than left running.
///
/// Output is drained as it arrives and kept to a bounded head+tail, so a chatty
/// script costs the same memory as a quiet one.
///
/// `sandbox_root` is the directory the command runs in. It is passed explicitly
/// rather than read off a config so the caller cannot accidentally hand a
/// project-scoped run the global workspace root - the `after` script used to run
/// in the wrong folder exactly that way.
async fn run_automation_script(
    script: &crate::automation::AutomationScript,
    sandbox_root: &std::path::Path,
) -> Result<String, String> {
    let command = script.command.trim();
    if command.is_empty() {
        return Err("the script has no command".to_string());
    }
    let use_powershell = match script.shell {
        crate::automation::AutomationShell::Powershell => true,
        crate::automation::AutomationShell::Sh => false,
        crate::automation::AutomationShell::Auto => cfg!(target_os = "windows"),
    };
    let mut cmd = if use_powershell {
        let mut c = tokio::process::Command::new("powershell");
        c.arg("-NoProfile").arg("-NonInteractive").arg("-Command").arg(command);
        c
    } else {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(command);
        c
    };
    cmd.current_dir(sandbox_root)
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let secs = script.timeout_secs.clamp(1, 600);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("could not start the script: {e}"))?;
    // Detach the pipes from the child: the reads must not borrow it, so the
    // child stays killable and reapable when the timeout - or a Stop - drops
    // this future.
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let capture = async {
        // Both pipes are drained concurrently: reading one to EOF first
        // deadlocks as soon as the child fills the other.
        let (stdout, stderr) = tokio::join!(
            async {
                match stdout_pipe {
                    Some(pipe) => {
                        let (head, tail, total) = read_stream_capped(
                            pipe,
                            SCRIPT_OUTPUT_HEAD_BYTES,
                            SCRIPT_OUTPUT_TAIL_BYTES,
                        )
                        .await;
                        render_stream_capped(&head, &tail, total, "stdout")
                    }
                    None => String::new(),
                }
            },
            async {
                match stderr_pipe {
                    Some(pipe) => {
                        let (head, tail, total) = read_stream_capped(
                            pipe,
                            SCRIPT_OUTPUT_HEAD_BYTES,
                            SCRIPT_OUTPUT_TAIL_BYTES,
                        )
                        .await;
                        render_stream_capped(&head, &tail, total, "stderr")
                    }
                    None => String::new(),
                }
            }
        );
        let status = child.wait().await;
        (stdout, stderr, status)
    };
    let (stdout, stderr, status) = tokio::time::timeout(Duration::from_secs(secs), capture)
        .await
        .map_err(|_| format!("the script timed out after {secs}s"))?;
    let status = status.map_err(|e| format!("the script failed: {e}"))?;

    let mut text = String::new();
    if !stdout.is_empty() {
        text.push_str(&stdout);
    }
    if !stderr.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    if !status.success() {
        let code = status.code().map(|c| c.to_string()).unwrap_or_else(|| "signal".to_string());
        return Err(format!(
            "the script exited {code}. {}",
            truncate_for_prompt(text.trim())
        ));
    }
    Ok(text)
}

/// Trim text for the prompt, with a visible notice rather than a silent cut.
///
/// The cap is counted in chars, the same unit the notice reports and the same
/// unit [`AutomationLog::truncate_output`] uses; counting bytes at the edge and
/// chars for the cut let multibyte text through well past the cap.
fn truncate_for_prompt(text: &str) -> String {
    let total = text.chars().count();
    if total <= SCRIPT_OUTPUT_PROMPT_CAP {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(SCRIPT_OUTPUT_PROMPT_CAP).collect();
    cut.push_str(&format!(
        "\n[... truncated: {} chars kept of {} ...]",
        SCRIPT_OUTPUT_PROMPT_CAP, total
    ));
    cut
}

/// Deliver a finished run to the session its automation named.
///
/// An automation runs as a detached loop with a run id, not a session, so nothing
/// it produces is visible to anyone unless it is written where a human already
/// looks. This writes it into a conversation the operator has open.
///
/// `{output}` in the template is replaced by the run's answer, so the operator
/// gets the work rather than "an automation ran".
async fn deliver_automation_notify(
    state: &AppState,
    notify: &crate::automation::AutomationNotify,
    run_id: &str,
    automation_name: &str,
    output: &str,
) -> Result<(), String> {
    let session_id = notify.session_id.trim();
    if session_id.is_empty() {
        return Err("the notify target has no session id".to_string());
    }
    let template = notify.content.trim();
    let body = if template.is_empty() {
        format!("[automation {automation_name} / run {run_id}]\n{output}")
    } else if template.contains("{output}") {
        template.replace("{output}", output)
    } else {
        format!("{template}\n\n{output}")
    };
    match notify.mode {
        crate::automation::AutomationNotifyMode::Steer => {
            if state.push_steer(session_id, body).await {
                Ok(())
            } else {
                Err(format!("session {session_id} is not live, so there is nothing to steer"))
            }
        }
        crate::automation::AutomationNotifyMode::Queue => {
            match state
                .enqueue_prompt_with_command_and_attachments(session_id, body, Vec::new(), None, None)
                .await
            {
                Some(_) => Ok(()),
                None => Err(format!("session {session_id} is not live, so the message could not be queued")),
            }
        }
    }
}

/// Post a handoff message onto the live run board of `target_id`.
///
/// A detached run's board is keyed by its run id and is removed when the run
/// ends, so a message has somewhere to go only while the target is running.
/// The previous code posted to the *source* run's board, which the run then
/// deleted on its way out - the message was written and destroyed in the same
/// breath, so `message` handoffs silently did nothing.
async fn deliver_handoff_message(
    state: &AppState,
    target_id: &str,
    body: &str,
) -> Result<String, String> {
    let target_run = {
        let runs = state.automation_runs.lock().await;
        runs.running_run_ids(target_id).into_iter().next()
    };
    let Some(target_run) = target_run else {
        return Err(format!(
            "'{target_id}' is not running, so there is no live run to message"
        ));
    };
    let board = state.get_or_create_swarm(&target_run).await;
    board
        .post_message("automation", Some(target_id.to_string()), body.to_string())
        .await;
    // The target can finish between the lookup above and this post. Its
    // cleanup removes the board, so a board created after that would leak;
    // remove it here when the run is no longer live.
    let still_running = {
        let runs = state.automation_runs.lock().await;
        runs.running_run_ids(target_id).iter().any(|id| id == &target_run)
    };
    if !still_running {
        state.remove_swarm_board(&target_run).await;
    }
    Ok(target_run)
}

/// Automation ids currently executing, plus the in-memory run-log mirror.
///
/// `AutomationRuns` lives behind `AppState::automation_runs`; the log mirror, live
/// progress broadcasters and cancellation notifiers for detached runs hang off it so a
/// run can be observed and stopped without ever becoming a session.
#[derive(Default)]
pub struct AutomationRuns {
    /// Automation ids currently executing, so `AlwaysOn` and slow runs cannot stack.
    pub running: HashSet<String>,
    /// In-memory mirror of the run log, newest first.
    pub logs: Vec<AutomationLog>,
    /// Cancellation notifier per running run id.
    pub cancel: HashMap<String, Arc<Notify>>,
    /// Live progress broadcaster per run id (dropped when the run finishes).
    pub live: HashMap<String, broadcast::Sender<HarnessEvent>>,
    /// True once the log mirror has been hydrated from SQLite.
    hydrated: bool,
    /// Last delivery failure per run id, so a notify that could not reach its
    /// session is discoverable rather than silent.
    pub last_notify_error: HashMap<String, String>,
}

impl AutomationRuns {
    /// Reserve a slot for `automation_id`; `false` when a run is already in flight.
    pub fn insert_running(&mut self, automation_id: &str) -> bool {
        self.running.insert(automation_id.to_string())
    }

    /// Release the slot for a finished run.
    pub fn release(&mut self, automation_id: &str, run_id: &str) {
        self.running.remove(automation_id);
        self.cancel.remove(run_id);
        self.live.remove(run_id);
    }

    /// Insert a log entry keeping the list newest-first.
    pub fn push_log(&mut self, log: AutomationLog) {
        self.logs.insert(0, log);
    }

    /// Most recent `limit` entries, optionally filtered by automation.
    pub fn logs(&self, automation_id: Option<&str>, limit: usize) -> Vec<AutomationLog> {
        self.logs
            .iter()
            .filter(|l| automation_id.map_or(true, |id| l.automation_id == id))
            .take(limit.max(1))
            .cloned()
            .collect()
    }

    /// Mutable access to one entry.
    pub fn log_mut(&mut self, run_id: &str) -> Option<&mut AutomationLog> {
        self.logs.iter_mut().find(|l| l.run_id == run_id)
    }

    /// Enforce the ring-buffer caps in memory (mirrors the SQL prune).
    pub fn prune_logs(&mut self) {
        if self.logs.len() > AUTOMATION_LOG_TOTAL_CAP {
            self.logs.truncate(AUTOMATION_LOG_TOTAL_CAP);
        }
        let mut per_automation: HashMap<String, usize> = HashMap::new();
        let mut kept: Vec<AutomationLog> = Vec::with_capacity(self.logs.len());
        for log in self.logs.drain(..) {
            let seen = per_automation.entry(log.automation_id.clone()).or_insert(0);
            if *seen < AUTOMATION_LOG_PER_AUTOMATION_CAP {
                *seen += 1;
                kept.push(log);
            }
        }
        self.logs = kept;
        // Delivery/handoff errors are keyed by run id. Without this they outlive
        // every run for the life of the process, one entry per failed delivery.
        let live: HashSet<String> = self.logs.iter().map(|l| l.run_id.clone()).collect();
        self.last_notify_error.retain(|run_id, _| live.contains(run_id));
    }

    /// Install the rows loaded from SQLite, once.
    ///
    /// Two callers can race the first load: both see `hydrated == false`, both
    /// read the database, and the slower one would then overwrite entries the
    /// faster one already pushed. Re-checking here makes the second install a
    /// no-op instead of a lost update.
    fn hydrate(&mut self, rows: Vec<AutomationLog>) {
        if self.hydrated {
            return;
        }
        self.logs = rows;
        self.hydrated = true;
    }

    /// Run ids of the still-running entries of one automation.
    pub fn running_run_ids(&self, automation_id: &str) -> Vec<String> {
        self.logs
            .iter()
            .filter(|l| l.automation_id == automation_id && l.is_running())
            .map(|l| l.run_id.clone())
            .collect()
    }
}

/// Fields an automation-log update may change. `None` = leave untouched.
#[derive(Debug, Clone, Default)]
pub struct AutomationLogUpdate {
    pub status: Option<AutomationRunStatus>,
    pub output: Option<String>,
    pub error: Option<String>,
    pub tool_calls: Option<u64>,
    pub tokens: Option<u64>,
    /// Apply only while the entry is still `running`.
    ///
    /// A stop is requested against a snapshot: the run can reach `success`
    /// between the request and the update, and a blind write would relabel a
    /// finished run `stopped`. `false` keeps the ordinary last-write-wins.
    pub only_if_running: bool,
}

/// Process-wide suffix for run ids, so two runs started in the same
/// millisecond cannot share an id.
static RUN_ID_SEQ: AtomicU64 = AtomicU64::new(0);

/// Build a run id: `auto-<automation_id>-<unix_ms>-<seq>`.
///
/// The `auto-` prefix is the historical conversation-id shape and the
/// millisecond stamp keeps ids roughly sortable, but the stamp alone collides
/// for a stop+restart inside one millisecond - and two runs sharing an id
/// would share a log entry, a cancel token and a swarm board. The sequence is
/// what makes the id unique; it never repeats within the process.
fn new_run_id(automation_id: &str) -> String {
    format!(
        "auto-{automation_id}-{}-{}",
        chrono::Utc::now().timestamp_millis(),
        RUN_ID_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

impl AppState {
    /// Hydrate the in-memory log mirror from SQLite on first use.
    pub async fn ensure_automation_logs_loaded(&self) {
        let needed = {
            let runs = self.automation_runs.lock().await;
            !runs.hydrated
        };
        if !needed {
            return;
        }
        let loaded = match self.db {
            Some(ref db) => db.list_automation_logs(None, AUTOMATION_LOG_TOTAL_CAP),
            None => Ok(Vec::new()),
        };
        let mut runs = self.automation_runs.lock().await;
        match loaded {
            Ok(rows) => runs.hydrate(rows),
            Err(e) => {
                eprintln!("[harness-db] failed to load automation logs: {e}");
                runs.hydrated = true;
            }
        }
    }

    /// Record the start of a run: insert the entry (status `running`) and persist it.
    pub async fn record_automation_log_start(&self, log: AutomationLog) {
        self.ensure_automation_logs_loaded().await;
        {
            let mut runs = self.automation_runs.lock().await;
            runs.push_log(log.clone());
        }
        self.persist_automation_log(&log);
    }

    /// Persist one log entry to SQLite (best effort).
    fn persist_automation_log(&self, log: &AutomationLog) {
        if let Some(ref db) = self.db {
            if let Err(e) = db.upsert_automation_log(log) {
                eprintln!(
                    "[harness-db] failed to persist automation log '{}': {e}",
                    log.run_id
                );
            }
        }
    }

    /// Update a run entry, stamping `finished_at`/`duration_ms` when it terminates.
    ///
    /// Returns the entry as written, so a caller that raced a stop can read back
    /// the final status instead of trusting the one it asked for.
    pub async fn update_automation_log(
        &self,
        run_id: &str,
        update: AutomationLogUpdate,
    ) -> Option<AutomationLog> {
        self.ensure_automation_logs_loaded().await;
        let updated = {
            let mut runs = self.automation_runs.lock().await;
            let Some(log) = runs.log_mut(run_id) else {
                return None;
            };
            if update.only_if_running && !log.is_running() {
                return None;
            }
            if let Some(status) = update.status {
                // `stopped` is the operator's label and is terminal. A stop can
                // land between the run's final read and this write; without this
                // guard the final update would relabel it `success`.
                if !(log.status == AutomationRunStatus::Stopped
                    && status != AutomationRunStatus::Stopped)
                {
                    log.status = status;
                }
            }
            if let Some(output) = update.output {
                log.output = AutomationLog::truncate_output(&output);
            }
            if update.error.is_some() {
                log.error = update.error.clone();
            }
            if let Some(tool_calls) = update.tool_calls {
                log.tool_calls = tool_calls;
            }
            if let Some(tokens) = update.tokens {
                log.tokens = tokens;
            }
            if log.status.is_terminal() && log.finished_at.is_none() {
                log.finished_at = Some(chrono::Local::now().to_rfc3339());
                log.duration_ms = Some(elapsed_ms(&log.started_at));
            }
            log.clone()
        };
        if let Some(ref db) = self.db {
            if let Err(e) = db.upsert_automation_log(&updated) {
                eprintln!(
                    "[harness-db] failed to persist automation log '{}': {e}",
                    updated.run_id
                );
            }
        }
        self.prune_automation_logs().await;
        Some(updated)
    }

    /// Most recent run logs across every automation, newest first.
    pub async fn automation_logs(&self, limit: usize) -> Vec<AutomationLog> {
        self.ensure_automation_logs_loaded().await;
        let runs = self.automation_runs.lock().await;
        runs.logs(None, limit)
    }

    /// Most recent run logs for one automation, newest first.
    pub async fn automation_logs_for(&self, automation_id: &str, limit: usize) -> Vec<AutomationLog> {
        self.ensure_automation_logs_loaded().await;
        let runs = self.automation_runs.lock().await;
        runs.logs(Some(automation_id), limit)
    }

    /// One run entry by id.
    pub async fn automation_log(&self, run_id: &str) -> Option<AutomationLog> {
        self.ensure_automation_logs_loaded().await;
        let runs = self.automation_runs.lock().await;
        runs.logs.iter().find(|l| l.run_id == run_id).cloned()
    }

    /// Subscribe to a run's live event stream (only while it is running).
    pub async fn automation_run_receiver(
        &self,
        run_id: &str,
    ) -> Option<broadcast::Receiver<HarnessEvent>> {
        self.ensure_automation_logs_loaded().await;
        let runs = self.automation_runs.lock().await;
        runs.live.get(run_id).map(|tx| tx.subscribe())
    }

    /// Whether an automation currently has a run in flight.
    pub async fn automation_is_running(&self, automation_id: &str) -> bool {
        let runs = self.automation_runs.lock().await;
        runs.running.contains(automation_id)
    }

    /// Run ids of the in-flight runs of every automation, in one lock acquisition.
    ///
    /// Lets a whole list be rendered from a single await instead of one per row.
    pub async fn all_running_run_ids(&self) -> std::collections::HashMap<String, Vec<String>> {
        let runs = self.automation_runs.lock().await;
        let mut out: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        for log in runs.logs.iter().filter(|l| l.is_running()) {
            out.entry(log.automation_id.clone())
                .or_default()
                .push(log.run_id.clone());
        }
        out
    }

    /// Cancel the in-flight run(s) of one automation, returning the stopped run ids.
    pub async fn stop_automation(&self, automation_id: &str) -> Result<Vec<String>, String> {
        let targets: Vec<(String, Arc<Notify>)> = {
            let runs = self.automation_runs.lock().await;
            runs.running_run_ids(automation_id)
                .into_iter()
                .filter_map(|run_id| {
                    runs.cancel
                        .get(&run_id)
                        .map(|n| (run_id.clone(), n.clone()))
                })
                .collect()
        };
        if targets.is_empty() {
            return Err(format!("Automation '{automation_id}' is not running."));
        }
        for (_, notify) in &targets {
            // notify_one() stores a permit when no waiter is parked, so a Stop issued
            // between loop iterations still cancels the next one.
            notify.notify_one();
        }
        for (run_id, _) in &targets {
            self.update_automation_log(
                run_id,
                AutomationLogUpdate {
                    status: Some(AutomationRunStatus::Stopped),
                    only_if_running: true,
                    ..Default::default()
                },
            )
            .await;
        }
        Ok(targets.into_iter().map(|(run_id, _)| run_id).collect())
    }

    /// Apply the ring-buffer caps to the in-memory mirror and the database.
    pub async fn prune_automation_logs(&self) {
        if let Some(ref db) = self.db {
            if let Err(e) = db.prune_automation_logs(
                AUTOMATION_LOG_PER_AUTOMATION_CAP,
                AUTOMATION_LOG_TOTAL_CAP,
            ) {
                eprintln!("[harness-db] failed to prune automation logs: {e}");
            }
        }
        let mut runs = self.automation_runs.lock().await;
        runs.prune_logs();
    }

    /// Run one automation now, logging the run instead of creating a conversation.
    pub async fn run_automation(&self, automation: Automation) -> Result<String, String> {
        let trigger = AutomationRunTrigger::from_trigger(&automation.trigger);
        self.run_automation_with_trigger(automation, trigger).await
    }

    /// Run one automation with an explicit trigger label (used by the scheduler).
    pub async fn run_automation_with_trigger(
        &self,
        automation: Automation,
        trigger: AutomationRunTrigger,
    ) -> Result<String, String> {
        // Hydrate before pushing: an entry pushed first would be overwritten by
        // the rows loaded from SQLite.
        self.ensure_automation_logs_loaded().await;

        let started_at = chrono::Local::now().to_rfc3339();
        let run_id = new_run_id(&automation.id);
        let log = AutomationLog::start(&automation, run_id.clone(), trigger, started_at.clone());
        let cancel_notify = Arc::new(Notify::new());
        let (live_tx, _) = broadcast::channel::<HarnessEvent>(256);
        {
            let mut runs = self.automation_runs.lock().await;
            if !runs.insert_running(&automation.id) {
                return Err("Automation is already running.".to_string());
            }
            // Slot, log entry, cancellation and live channel under ONE lock:
            // `stop_automation` finds them together, so a Stop issued right
            // after start is honoured instead of answered "not running", and a
            // run visible in the log is always cancellable.
            runs.push_log(log.clone());
            runs.cancel.insert(run_id.clone(), cancel_notify.clone());
            runs.live.insert(run_id.clone(), live_tx.clone());
        }
        self.persist_automation_log(&log);

        // No await between the reservation and this spawn: a caller whose
        // future is dropped mid-request (an HTTP disconnect) can no longer
        // strand the slot. The start bookkeeping runs inside the task.
        Self::spawn_automation_turn(
            self.clone(),
            automation,
            run_id.clone(),
            started_at,
            cancel_notify,
            live_tx,
        );

        Ok(run_id)
    }

    /// Fire every automation that is due. Called by the scheduler tick.
    pub async fn run_due_automations(&self) -> Vec<(String, String)> {
        let now = chrono::Local::now();
        let (automations, running): (Vec<Automation>, HashSet<String>) = {
            let conf = self.config.read().await;
            let runs = self.automation_runs.lock().await;
            (conf.automations.clone(), runs.running.clone())
        };

        let mut started = Vec::new();
        for automation in automations {
            // `running` is the authority on an in-flight run; `last_status` is
            // history and must not gate this. A crash leaves `last_status`
            // stuck at "running", and a check on it would wedge AlwaysOn
            // forever after one restart.
            if !automation.is_due(now, running.contains(&automation.id)) {
                continue;
            }
            match self.run_automation(automation.clone()).await {
                Ok(run_id) => started.push((automation.id, run_id)),
                Err(e) => eprintln!("[harness-automation] '{}' failed: {e}", automation.name),
            }
        }
        started
    }

    /// Spawn the detached turn for one run: agent loop without a session.
    ///
    /// `cancel_notify` and `live_tx` are pre-registered by the caller so a Stop issued
    /// between spawning and the first loop iteration is still honoured. The start
    /// bookkeeping also runs here: the caller must not await between reserving the
    /// slot and this spawn, or a dropped caller would strand the slot.
    fn spawn_automation_turn(
        state: AppState,
        automation: Automation,
        run_id: String,
        started_at: String,
        cancel_notify: Arc<Notify>,
        live_tx: broadcast::Sender<HarnessEvent>,
    ) {
        let guard_state = state.clone();
        let guard_automation = automation.id.clone();
        let guard_run = run_id.clone();
        let guard_cancel = cancel_notify.clone();
        let turn = tokio::spawn(async move {
            {
                let mut conf = state.config.write().await;
                if let Some(a) = conf.automations.iter_mut().find(|a| a.id == automation.id) {
                    a.last_run_at = Some(started_at);
                    a.run_count = a.run_count.saturating_add(1);
                    a.last_status = AutomationRunStatus::Running.last_status_str().to_string();
                }
            }
            state.persist_config().await;

            let config = { state.config.read().await.clone() };
            let use_mock = config.mock_mode;
            let project_id = automation
                .project_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let project_path = match project_id.as_deref() {
                Some(pid) => config
                    .projects
                    .iter()
                    .find(|p| p.id == pid)
                    .map(|p| p.path.clone())
                    .unwrap_or_else(|| config.sandbox_root.clone()),
                None => config.sandbox_root.clone(),
            };

            let mut run_config = config.clone();
            let (model, provider) = resolve_run_model_provider(&config, &automation);
            run_config.model = model;
            run_config.provider = provider;
            run_config.sandbox_root = project_path.clone();
            run_config.knowledge_only = match project_id.as_deref() {
                // Standalone automations (no project) run in the workspace root,
                // which is never knowledge-only; the helper also treats an empty
                // id that way.
                Some(pid) => crate::config::is_knowledge_only_project(pid),
                None => false,
            };
            if run_config.knowledge_only {
                run_config.permissions.mode = crate::config::PermissionMode::ReadOnly;
            }
            // A detached run has no session row, so project folders are granted as
            // explicit extra roots instead of being derived from `sessions`.
            if let Some(pid) = project_id.as_deref() {
                if let Some(proj) = config.projects.iter().find(|p| p.id == pid) {
                    for root in proj.all_paths() {
                        if !run_config.extra_access_roots.contains(&root) {
                            run_config.extra_access_roots.push(root);
                        }
                    }
                }
            }

            let registry = state.get_registry_snapshot().await;
            let model_adapter: Arc<dyn ModelAdapter> = if use_mock {
                Arc::new(MockClient)
            } else if is_google_search_model(&run_config.model) {
                Arc::new(
                    crate::models::google_search_client::GoogleSearchClient::new(),
                )
            } else {
                Arc::new(OpenAiClient::new(run_config.clone()))
            };

            // A `before` script runs BEFORE the turn is built, so its output can be
            // prepended to the prompt the agent sees. That is the whole point of
            // `feed_output`: a script that lists yesterday's artifacts is answering
            // the question the prompt is about to ask.
            let mut prompt = automation.prompt.clone();
            let mut before_failed: Option<String> = None;
            if let Some(script) = automation.script() {
                if script.when.includes(true) {
                    // A `before` script can run for its whole timeout, and a
                    // Stop must end it rather than queue behind it: race the
                    // script against the run's cancel token. Dropping the
                    // script future kills the child (`kill_on_drop`). Only the
                    // before script is raced - the after script below still
                    // runs, because a stop ends the turn, not the cleanup.
                    let script_fut = run_automation_script(script, &run_config.sandbox_root);
                    let outcome = tokio::select! {
                        biased;
                        _ = cancel_notify.notified() => {
                            // `notified()` consumed the stop permit, and the
                            // runner below must still see it: hand it back.
                            cancel_notify.notify_one();
                            None
                        }
                        out = script_fut => Some(out),
                    };
                    match outcome {
                        Some(Ok(out)) => {
                            if script.feed_output {
                                let trimmed = out.trim();
                                if !trimmed.is_empty() {
                                    prompt = format!(
                                        "{}\n\n--- script output ({}) ---\n{}",
                                        prompt,
                                        run_id,
                                        truncate_for_prompt(trimmed)
                                    );
                                }
                            }
                        }
                        Some(Err(err)) => {
                            // The script failed, and its failure is worth more to the
                            // agent than silence: the turn then decides whether the
                            // work still makes sense. The run is not aborted here,
                            // because "the cleanup step broke" and "the task is
                            // impossible" are different claims and only the agent
                            // knows which.
                            before_failed = Some(err);
                        }
                        // Stopped during the script. The log already says
                        // stopped and this run ends promptly; the re-armed stop
                        // keeps the turn below from starting any work.
                        None => {}
                    }
                }
            }
            if let Some(ref why) = before_failed {
                prompt = format!(
                    "{}\n\n[SYSTEM NOTE] The automation's `before` script failed: {why}\n\
                     Decide whether the task still makes sense.",
                    prompt
                );
            }

            let runner = AgentLoopRunner::new(
                run_id.clone(),
                prompt,
                run_config,
                registry,
                model_adapter,
                Some(state.clone()),
            )
            .with_cancel_notify(cancel_notify.clone());

            let (event_tx, mut event_rx) = mpsc::channel::<HarnessEvent>(100);
            let runner_handle = tokio::spawn(async move { runner.run_with_messages(event_tx).await });

            // Drain events while the loop runs: forward them to the live channel and
            // collect cheap telemetry counters.
            let mut tool_calls = 0u64;
            let mut tokens = 0u64;
            while let Some(event) = event_rx.recv().await {
                match &event {
                    HarnessEvent::ToolCallStarted { .. } => tool_calls += 1,
                    HarnessEvent::TokenUsageUpdate { total_tokens, .. } => {
                        tokens = *total_tokens as u64;
                    }
                    _ => {}
                }
                // COST (wave 20). Record the automation spend into the same
                // ledger the web router reports from, keyed by the run id.
                //
                // This is the fix for a gap proven live: an automation that ran
                // successfully and spent 10,005 tokens left /api/cost reporting an
                // install total of 10,021 - unchanged. Automation runs went through
                // their own event channel and were forwarded to the live broadcaster
                // but never fed the ledger, so a scheduled agent spend was invisible
                // while a hand-typed turn was counted. An operator asking what this
                // install spent was told a number that quietly omitted every
                // automation.
                //
                // record_cost_event is idempotent per (session, step): the counters
                // are cumulative within a run and a smaller sample is the new run own
                // total, so recording here cannot double count with the live-turn
                // sink, which these runs never reach.
                crate::web::handlers::record_cost_event(&run_id, &event);
                let _ = live_tx.send(event);
            }

            // An `after` script runs on the way out, whatever the agent turn did. Its
            // output is not fed anywhere the agent will read - the turn is over -
            // but a failure is recorded as an error on the log, because a cleanup
            // step that broke is a fact the operator needs and cannot infer.
            // It runs in the same project root as the turn, not the global
            // workspace root: a cleanup script that deletes relative paths must
            // touch the folder it was meant to clean.
            let mut after_error: Option<String> = None;
            if let Some(script) = automation.script() {
                if script.when.includes(false) {
                    if let Err(err) = run_automation_script(script, &project_path).await {
                        after_error = Some(err);
                    }
                }
            }

            let (status, output, error) = match runner_handle.await {
                Ok(Ok((answer, _msgs))) => {
                    if answer.trim() == "(Session stopped by user)" {
                        (AutomationRunStatus::Stopped, answer, None)
                    } else {
                        (AutomationRunStatus::Success, answer, None)
                    }
                }
                Ok(Err(err)) => (AutomationRunStatus::Failed, String::new(), Some(err)),
                Err(join_err) => (
                    AutomationRunStatus::Failed,
                    String::new(),
                    Some(format!("Automation run task failed: {join_err}")),
                ),
            };
            // An explicit stop already finalized the entry: keep `stopped`.
            let status = match state.automation_log(&run_id).await {
                Some(log) if log.status == AutomationRunStatus::Stopped => {
                    AutomationRunStatus::Stopped
                }
                _ => status,
            };

            // A failed `after` script is an error on this run even when the agent
            // turn succeeded: the run's whole job is not done, and an administrator
            // reading the log must not see a green row over a broken cleanup.
            let error = match (error, after_error) {
                (Some(e), Some(after)) => Some(format!("{e} | after-script: {after}")),
                (Some(e), None) => Some(e),
                (None, Some(after)) => Some(format!("after-script: {after}")),
                (None, None) => None,
            };
            // A failed `after` script also downgrades the run: not `failed`, because
            // the agent's work may be perfectly good, but not `completed` either.
            let status = if error.is_some() && status == AutomationRunStatus::Success {
                AutomationRunStatus::Failed
            } else {
                status
            };

            // Deliver the run where a human will see it, if the automation said so.
            // Failures here are recorded but never fail the run: the work is done,
            // and the target session going away says nothing about it.
            if let Some(notify) = automation.notify() {
                if matches!(status, AutomationRunStatus::Success | AutomationRunStatus::Failed) {
                    if let Err(e) = deliver_automation_notify(
                        &state,
                        notify,
                        &run_id,
                        &automation.name,
                        &output,
                    )
                    .await
                    {
                        let _ = state
                            .automation_runs
                            .lock()
                            .await
                            .last_notify_error
                            .insert(run_id.clone(), e);
                    }
                }
            }

            // A directed edge to another AUTOMATION. `start` fires it now;
            // `message` delivers text into its live run.
            //
            // This is deliberately checked for self-reference and for a target
            // that does not exist: an automation whose handoff names itself would
            // enqueue itself forever, one run per tick, and the stack would never
            // show it because every run would succeed.
            if let Some(handoff) = automation.handoff() {
                if handoff.target_id.trim() == automation.id {
                    let _ = state
                        .automation_runs
                        .lock()
                        .await
                        .last_notify_error
                        .insert(run_id.clone(), format!(
                            "the handoff target is this automation itself ({}); an automation cannot start or message itself",
                            automation.id
                        ));
                } else {
                    let target = {
                        let conf = state.config.read().await;
                        conf.automations.iter().find(|a| a.id == handoff.target_id).cloned()
                    };
                    match target {
                        None => {
                            let _ = state
                                .automation_runs
                                .lock()
                                .await
                                .last_notify_error
                                .insert(run_id.clone(), format!(
                                    "the handoff target '{}' does not exist", handoff.target_id
                                ));
                        }
                        Some(target) => {
                            let outcome = match handoff.mode {
                                crate::automation::AutomationHandoffMode::Start => {
                                    state.run_automation(target).await
                                }
                                crate::automation::AutomationHandoffMode::Message => {
                                    // A message needs a live destination: the
                                    // target's swarm board is keyed by ITS run
                                    // id and removed when that run ends.
                                    let body = if handoff.message.contains("{output}") {
                                        handoff.message.replace("{output}", &output)
                                    } else {
                                        format!("{}\n\n{}", handoff.message, output)
                                    };
                                    deliver_handoff_message(&state, &target.id, &body).await
                                }
                            };
                            if let Err(e) = outcome {
                                let _ = state
                                    .automation_runs
                                    .lock()
                                    .await
                                    .last_notify_error
                                    .insert(run_id.clone(), format!(
                                        "the handoff to '{}' failed: {e}", handoff.target_id
                                    ));
                            }
                        }
                    }
                }
            }

            let final_status = state
                .update_automation_log(
                    &run_id,
                    AutomationLogUpdate {
                        status: Some(status),
                        output: Some(output),
                        error,
                        tool_calls: Some(tool_calls),
                        tokens: Some(tokens),
                        only_if_running: false,
                    },
                )
                .await
                // A stop that landed after the read above wins in the entry; the
                // bookkeeping below must agree with the entry, not with the
                // status this task thought it had.
                .map(|log| log.status)
                .unwrap_or(status);

            {
                let mut conf = state.config.write().await;
                if let Some(a) = conf.automations.iter_mut().find(|a| a.id == automation.id) {
                    a.last_status = final_status.last_status_str().to_string();
                }
            }
            state.persist_config().await;
        });
        // The slot, the cancel token and the swarm board live outside the
        // turn's own future: a panic inside it would skip their release and
        // wedge the automation as "already running" for the life of the
        // process. The guard task observes the turn and cleans up whether it
        // returned or unwound.
        tokio::spawn(finish_run_guarded(
            guard_state,
            guard_automation,
            guard_run,
            guard_cancel,
            turn,
        ));
    }
}

/// Await a detached turn and release everything it held even if it unwound.
///
/// The running slot, the cancel token and the SwarmBoard are keyed by the run
/// id and live on `AppState`, not in the turn future. A panic inside the turn
/// used to skip their release, so the automation stayed "already running"
/// forever and its board (with the whole message history) was never removed.
/// Observing the turn through its `JoinHandle` turns the unwind into a logged
/// `failed` run instead.
async fn finish_run_guarded(
    state: AppState,
    automation_id: String,
    run_id: String,
    cancel_notify: Arc<Notify>,
    turn: tokio::task::JoinHandle<()>,
) {
    if let Err(join_err) = turn.await {
        // A detached runner may still be alive after the unwind: ask it to
        // stop before its cancel token is dropped with the slot.
        cancel_notify.notify_one();
        let message = format!("Automation run task failed: {join_err}");
        state
            .update_automation_log(
                &run_id,
                AutomationLogUpdate {
                    status: Some(AutomationRunStatus::Failed),
                    error: Some(message),
                    ..Default::default()
                },
            )
            .await;
    }
    // A detached run keys its SwarmBoard by the run id (there is no
    // conversation). Without this, every scheduled run leaked one board (and
    // its message history) for the life of the process.
    state.remove_swarm_board(&run_id).await;
    let mut runs = state.automation_runs.lock().await;
    runs.release(&automation_id, &run_id);
}

/// Resolve the (model, provider) a run should use.
///
/// Precedence mirrors the session path: automation override > project defaults >
/// orchestrator > harness default. Mock mode always resolves to the mock client.
fn resolve_run_model_provider(config: &HarnessConfig, automation: &Automation) -> (String, String) {
    let project_defaults = automation
        .project_id
        .as_deref()
        .and_then(|pid| config.projects.iter().find(|p| p.id == pid))
        .map(|p| p.defaults.clone())
        .unwrap_or_default();
    let has_model_override = !automation.model.trim().is_empty();
    let has_provider_override = !automation.provider_id.trim().is_empty();
    let orch = config.orchestrator.enabled;

    let model = if has_model_override {
        automation.model.trim().to_string()
    } else if !project_defaults.model.trim().is_empty() {
        project_defaults.model.clone()
    } else if orch && !config.orchestrator.model.trim().is_empty() {
        config.orchestrator.model.clone()
    } else {
        config.model.clone()
    };
    let provider = if has_provider_override {
        automation.provider_id.trim().to_string()
    } else if !project_defaults.provider_id.trim().is_empty() && !has_model_override {
        project_defaults.provider_id.clone()
    } else if orch && !config.orchestrator.provider_id.trim().is_empty() && !has_model_override {
        config.orchestrator.provider_id.clone()
    } else {
        config.provider.clone()
    };
    (model, provider)
}

/// Milliseconds between an RFC3339 timestamp and now (0 when unparseable).
fn elapsed_ms(started_at: &str) -> u64 {
    chrono::DateTime::parse_from_rfc3339(started_at)
        .map(|start| {
            let now = chrono::Utc::now();
            (now - start.with_timezone(&chrono::Utc))
                .num_milliseconds()
                .max(0) as u64
        })
        .unwrap_or(0)
}

/// Background scheduler: ticks every 30s and fires due automations.
pub fn spawn_scheduler(state: Arc<AppState>) {
    tokio::spawn(async move {
        // Small initial delay so startup work finishes first.
        tokio::time::sleep(Duration::from_secs(10)).await;
        loop {
            state.run_due_automations().await;
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::AutomationRunStatus as Status;

    fn sample_automation() -> Automation {
        Automation {
            id: "watcher".into(),
            name: "Repo Watcher".into(),
            description: String::new(),
            prompt: "Check the repo.".into(),
            project_id: None,
            provider_id: String::new(),
            model: String::new(),
            enabled: true,
            trigger: crate::automation::AutomationTrigger::Cron { expr: "*/10 * * * *".into() },
            script: None,
            handoff: None,
            notify: None,
            created_at: String::new(),
            last_run_at: None,
            run_count: 0,
            last_status: "idle".into(),
        }
    }

    fn log_with(id: &str, automation_id: &str) -> AutomationLog {
        AutomationLog {
            run_id: id.into(),
            automation_id: automation_id.into(),
            automation_name: automation_id.into(),
            status: Status::Success,
            trigger: crate::automation::AutomationRunTrigger::Manual,
            started_at: "2026-11-27T12:00:00+00:00".into(),
            finished_at: Some("2026-11-27T12:00:05+00:00".into()),
            duration_ms: Some(5000),
            project_id: None,
            model: String::new(),
            provider_id: String::new(),
            output: "ok".into(),
            error: None,
            tool_calls: 1,
            tokens: 10,
        }
    }

    /// The same entry while the run is still in flight.
    fn running_log(id: &str, automation_id: &str) -> AutomationLog {
        AutomationLog {
            status: Status::Running,
            finished_at: None,
            duration_ms: None,
            output: String::new(),
            tool_calls: 0,
            tokens: 0,
            ..log_with(id, automation_id)
        }
    }

    fn mock_state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("harness-auto-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let mut cfg = HarnessConfig::default();
        cfg.mock_mode = true;
        cfg.sandbox_root = dir.clone();
        (AppState::new(cfg), dir)
    }

    #[test]
    fn runs_mirror_keeps_logs_newest_first_and_bounded() {
        let mut runs = AutomationRuns::default();
        runs.push_log(log_with("a", "auto"));
        runs.push_log(log_with("b", "auto"));
        runs.push_log(log_with("c", "other"));
        assert_eq!(
            runs.logs.iter().map(|l| l.run_id.as_str()).collect::<Vec<_>>(),
            vec!["c", "b", "a"],
            "newest run is first"
        );

        assert_eq!(runs.logs(Some("auto"), 10).len(), 2);
        assert_eq!(runs.logs(Some("auto"), 1).len(), 1);
        assert_eq!(runs.logs(None, 2).len(), 2);
    }

    #[test]
    fn ring_buffer_caps_per_automation_and_overall() {
        let mut runs = AutomationRuns::default();
        for i in 0..(AUTOMATION_LOG_PER_AUTOMATION_CAP + 25) {
            runs.push_log(log_with(&format!("a{i}"), "auto"));
        }
        runs.prune_logs();
        let kept = runs.logs(Some("auto"), usize::MAX);
        assert_eq!(kept.len(), AUTOMATION_LOG_PER_AUTOMATION_CAP);
        assert_eq!(kept[0].run_id, format!("a{}", AUTOMATION_LOG_PER_AUTOMATION_CAP + 24));
        assert_eq!(
            kept.last().unwrap().run_id,
            format!("a{}", AUTOMATION_LOG_PER_AUTOMATION_CAP + 25 - AUTOMATION_LOG_PER_AUTOMATION_CAP),
            "the oldest surviving entry is the newest of the pruned tail"
        );

        let mut runs = AutomationRuns::default();
        for i in 0..(AUTOMATION_LOG_TOTAL_CAP + 40) {
            let automation = format!("auto-{}", i % 7);
            runs.push_log(log_with(&format!("r{i}"), &automation));
        }
        runs.prune_logs();
        assert!(
            runs.logs.len() <= AUTOMATION_LOG_TOTAL_CAP,
            "overall cap holds: {}",
            runs.logs.len()
        );
    }

    #[test]
    fn release_clears_slot_cancel_and_live_channel() {
        let mut runs = AutomationRuns::default();
        assert!(runs.insert_running("auto"));
        assert!(!runs.insert_running("auto"), "a second run cannot stack");
        runs.cancel.insert("run1".into(), Arc::new(Notify::new()));
        runs.live.insert("run1".into(), broadcast::channel(4).0);
        runs.release("auto", "run1");
        assert!(!runs.running.contains("auto"));
        assert!(!runs.cancel.contains_key("run1"));
        assert!(!runs.live.contains_key("run1"));
        assert!(runs.insert_running("auto"), "the slot is free again");
    }

    #[test]
    fn model_precedence_prefers_automation_then_project() {
        let mut cfg = HarnessConfig::default();
        cfg.projects = vec![crate::config::Project {
            id: "p1".into(),
            name: "P1".into(),
            path: std::path::PathBuf::from("."),
            icon: String::new(),
            created_at: String::new(),
            is_active: true,
            defaults: crate::config::ProjectDefaults {
                model: "project-model".into(),
                provider_id: "project-provider".into(),
                ..Default::default()
            },
            extra_paths: Vec::new(),
        }];

        let mut auto = sample_automation();
        auto.project_id = Some("p1".into());
        let (model, provider) = resolve_run_model_provider(&cfg, &auto);
        assert_eq!(model, "project-model");
        assert_eq!(provider, "project-provider");

        auto.model = "auto-model".into();
        auto.provider_id = "auto-provider".into();
        let (model, provider) = resolve_run_model_provider(&cfg, &auto);
        assert_eq!(model, "auto-model");
        assert_eq!(provider, "auto-provider");

        auto.project_id = None;
        let (model, provider) = resolve_run_model_provider(&cfg, &auto);
        assert_eq!(model, "auto-model");
        assert_eq!(provider, "auto-provider");
    }

    #[tokio::test]
    async fn log_lifecycle_start_then_success() {
        let (state, dir) = mock_state("lifecycle");
        let auto = sample_automation();
        let log = AutomationLog::start(
            &auto,
            "run-1".into(),
            crate::automation::AutomationRunTrigger::Manual,
            chrono::Local::now().to_rfc3339(),
        );
        state.record_automation_log_start(log).await;

        let logs = state.automation_logs(10).await;
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].run_id, "run-1");
        assert!(logs[0].is_running());
        assert_eq!(logs[0].finished_at, None);

        state
            .update_automation_log(
                "run-1",
                AutomationLogUpdate {
                    status: Some(Status::Success),
                    output: Some("done".into()),
                    error: None,
                    tool_calls: Some(2),
                    tokens: Some(42),
                    only_if_running: false,
                },
            )
            .await;

        let log = state.automation_log("run-1").await.expect("entry survives");
        assert_eq!(log.status, Status::Success);
        assert_eq!(log.output, "done");
        assert_eq!(log.tool_calls, 2);
        assert_eq!(log.tokens, 42);
        assert!(log.finished_at.is_some(), "terminal runs stamp finished_at");
        assert!(log.duration_ms.is_some(), "terminal runs stamp duration_ms");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn log_lifecycle_failure_keeps_error_and_truncates_output() {
        let (state, dir) = mock_state("failure");
        let auto = sample_automation();
        state
            .record_automation_log_start(AutomationLog::start(
                &auto,
                "run-2".into(),
                crate::automation::AutomationRunTrigger::Cron,
                chrono::Local::now().to_rfc3339(),
            ))
            .await;
        state
            .update_automation_log(
                "run-2",
                AutomationLogUpdate {
                    status: Some(Status::Failed),
                    output: Some("x".repeat(crate::automation::AUTOMATION_OUTPUT_CAP + 50)),
                    error: Some("model request failed".into()),
                    ..Default::default()
                },
            )
            .await;
        let log = state.automation_log("run-2").await.expect("entry survives");
        assert_eq!(log.status, Status::Failed);
        assert_eq!(log.error.as_deref(), Some("model request failed"));
        assert_eq!(
            log.output.chars().count(),
            crate::automation::AUTOMATION_OUTPUT_CAP + 1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A script may be part of an automation, and a run may be delivered to a live
    /// session. Both were impossible before: an automation was a prompt plus a
    /// trigger, so "garbage-collect yesterday's artifacts first" cost a model round
    /// trip and a permission prompt, and "tell me in the conversation I have open"
    /// had nowhere to put the answer.
    ///
    /// The decisive constraint: an automation run must STILL not create a session.
    /// A notify writes into a session that already exists; it does not make one.
    #[tokio::test]
    async fn w_an_automation_may_run_a_script_and_deliver_to_a_session() {
        let (state, dir) = mock_state("script-notify");

        // A session that already exists, to deliver into.
        let (_tx, _cancel) = state
            .create_session_with_options(
                "ses-live-target".to_string(),
                "Existing conversation".to_string(),
                String::new(),
                None,
                None,
                None,
                "idle",
            )
            .await;

        let mut automation = sample_automation();
        automation.script = Some(crate::automation::AutomationScript {
            command: "echo SCRIPT-MARKER-4471".to_string(),
            shell: crate::automation::AutomationShell::Auto,
            timeout_secs: 20,
            when: crate::automation::AutomationScriptWhen::Before,
            feed_output: true,
        });
        automation.notify = Some(crate::automation::AutomationNotify {
            session_id: "ses-live-target".to_string(),
            mode: crate::automation::AutomationNotifyMode::Queue,
            content: "AUTOMATION SAYS: {output}".to_string(),
        });

        let run_id = state
            .run_automation(automation)
            .await
            .expect("the run with a script starts");

        // The script's output must reach the PROMPT, which is what `feed_output`
        // means. Asserting on the run log is wrong here: the mock model answers a
        // canned report regardless of its input, so the log says nothing about what
        // the prompt contained. The honest check is on the mechanism: the executor
        // ran the command and captured its output, and the executor test pins that.
        let mut delivered = false;
        let mut ran_ok = false;
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            match state.automation_log(&run_id).await {
                Some(log) if log.status.is_terminal() => {
                    ran_ok = log.status == crate::automation::AutomationRunStatus::Success;
                    // The queue of the target session now holds the delivery.
                    let queued = state
                        .list_queued_prompts("ses-live-target")
                        .await
                        .unwrap_or_default();
                    delivered = queued.iter().any(|q| q.content.contains("AUTOMATION SAYS:"));
                    break;
                }
                _ => continue,
            }
        }

        assert!(
            ran_ok,
            "a run whose before-script succeeded must complete: {:?}",
            state.automation_log(&run_id).await.and_then(|l| l.error)
        );
        assert!(
            delivered,
            "the run was delivered to the live session's queue"
        );

        // The constraint the existing test pins, restated for this path.
        let sessions = state.sessions.read().await;
        assert_eq!(
            sessions.len(),
            1,
            "a script + notify automation run must not create a session: {}",
            sessions.len()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A failed notify target is recorded, not silent: the work is done and the
    /// session going away says nothing about it, but the operator must be able to
    /// see that the delivery failed.
    #[tokio::test]
    async fn w_a_notify_to_a_missing_session_is_recorded_not_silent() {
        let (state, dir) = mock_state("notify-missing");
        let mut automation = sample_automation();
        automation.notify = Some(crate::automation::AutomationNotify {
            session_id: "ses-does-not-exist".to_string(),
            mode: crate::automation::AutomationNotifyMode::Steer,
            content: String::new(),
        });
        let run_id = state.run_automation(automation).await.expect("run starts");
        let mut err = None;
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            match state.automation_log(&run_id).await {
                Some(log) if log.status.is_terminal() => {
                    err = state
                        .automation_runs
                        .lock()
                        .await
                        .last_notify_error
                        .get(&run_id)
                        .cloned();
                    break;
                }
                _ => continue,
            }
        }
        assert!(
            err.is_some(),
            "a delivery to a session that is not live must be discoverable, not silent"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The script's output reaches the AGENT'S PROMPT, which is what `feed_output`
    /// means and the part the run log cannot show.
    ///
    /// The mock model answers a canned report no matter what it is given, so a
    /// test that asserts on the run log says nothing about the prompt. This one
    /// runs the real prompt-building path and checks the joined text.
    #[tokio::test]
    async fn w_a_before_script_s_output_is_prepended_to_the_prompt() {
        let cfg = HarnessConfig::default();
        let script = crate::automation::AutomationScript {
            command: if cfg!(target_os = "windows") {
                "Write-Output FIXTURE-MARKER-9".to_string()
            } else {
                "echo FIXTURE-MARKER-9".to_string()
            },
            when: crate::automation::AutomationScriptWhen::Before,
            feed_output: true,
            timeout_secs: 20,
            ..Default::default()
        };
        let out = run_automation_script(&script, &cfg.sandbox_root)
            .await
            .expect("the command runs");
        assert!(out.contains("FIXTURE-MARKER-9"), "the command's output came back");

        // The same assembly `spawn_automation_turn` performs.
        let prompt = "Check the repo.";
        let built = format!(
            "{prompt}\n\n--- script output (run) ---\n{}",
            truncate_for_prompt(out.trim())
        );
        assert!(
            built.contains(prompt) && built.contains("FIXTURE-MARKER-9"),
            "the script's output rides along with the original prompt: {built}"
        );
        // And an `after` script does not reach the prompt: the turn is over.
        assert!(
            !script.when.includes(false),
            "a before-only script must not also claim the after slot"
        );
    }

    /// An automation may hand off to another automation when it finishes.
    ///
    /// The indirect path existed before - the agent inside one automation could
    /// call `manage_automations` with `action: "run"` - but that costs a model
    /// round trip and hands the caller a run id it then has to paste. A directed
    /// edge makes "when this finishes, make that start" a property of the
    /// automation rather than of one run's reasoning.
    ///
    /// The self-reference guard is the part that matters: an automation whose
    /// handoff names itself would start itself on every completion, forever, and
    /// every one of those runs would succeed - so nothing in the logs would look
    /// wrong.
    #[tokio::test]
    async fn w_an_automation_may_hand_off_to_another() {
        let (state, dir) = mock_state("handoff");
        let mut target = sample_automation();
        target.id = "target".into();
        target.name = "Target".into();
        target.prompt = "Do the follow-up work.".into();
        let mut source = sample_automation();
        source.id = "source".into();
        source.name = "Source".into();
        source.handoff = Some(crate::automation::AutomationHandoff {
            target_id: "target".into(),
            mode: crate::automation::AutomationHandoffMode::Start,
            message: String::new(),
        });
        {
            let mut conf = state.config.write().await;
            conf.automations.push(target);
            conf.automations.push(source);
        }
        let run_id = state
            .run_automation({
                let conf = state.config.read().await;
                conf.automations.iter().find(|a| a.id == "source").cloned().unwrap()
            })
            .await
            .expect("the source run starts");
        let mut started_target = false;
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            match state.automation_log(&run_id).await {
                Some(log) if log.status.is_terminal() => {
                    started_target = state
                        .automation_logs(50)
                        .await
                        .iter()
                        .any(|l| l.automation_id == "target" && l.run_id != run_id);
                    break;
                }
                _ => continue,
            }
        }
        assert!(
            started_target,
            "finishing the source must have started the target automation"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A self-referential handoff is refused, not followed.
    #[tokio::test]
    async fn w_a_self_referential_handoff_is_refused_not_followed() {
        let (state, dir) = mock_state("handoff-self");
        let mut a = sample_automation();
        a.id = "loop".into();
        a.handoff = Some(crate::automation::AutomationHandoff {
            target_id: "loop".into(),
            mode: crate::automation::AutomationHandoffMode::Start,
            message: String::new(),
        });
        {
            let mut conf = state.config.write().await;
            conf.automations.push(a);
        }
        let run_id = state
            .run_automation({
                let conf = state.config.read().await;
                conf.automations.iter().find(|x| x.id == "loop").cloned().unwrap()
            })
            .await
            .expect("the run starts");
        let mut guard = None;
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            match state.automation_log(&run_id).await {
                Some(log) if log.status.is_terminal() => {
                    guard = state
                        .automation_runs
                        .lock()
                        .await
                        .last_notify_error
                        .get(&run_id)
                        .cloned();
                    break;
                }
                _ => continue,
            }
        }
        assert!(
            guard.as_deref().is_some_and(|g| g.contains("cannot start or message itself")),
            "a self-referential handoff must be reported, not followed: {guard:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The script executor itself: a blank command is refused, and a failing
    /// command reports its exit code rather than looking like success.
    #[tokio::test]
    async fn w_the_script_executor_refuses_blanks_and_reports_exit_codes() {
        let cfg = HarnessConfig::default();
        let blank = crate::automation::AutomationScript {
            command: "   ".to_string(),
            ..Default::default()
        };
        assert!(
            run_automation_script(&blank, &cfg.sandbox_root).await.is_err(),
            "a blank command must be refused rather than run"
        );

        let ok = crate::automation::AutomationScript {
            command: if cfg!(target_os = "windows") {
                "Write-Output FINE".to_string()
            } else {
                "echo FINE".to_string()
            },
            ..Default::default()
        };
        let out = run_automation_script(&ok, &cfg.sandbox_root).await.expect("a working command runs");
        assert!(out.contains("FINE"), "the command's output came back: {out}");

        let bad = crate::automation::AutomationScript {
            command: if cfg!(target_os = "windows") {
                "exit 3".to_string()
            } else {
                "exit 3".to_string()
            },
            timeout_secs: 10,
            ..Default::default()
        };
        let err = run_automation_script(&bad, &cfg.sandbox_root)
            .await
            .expect_err("a non-zero exit is an error, not a success");
        assert!(
            err.contains("exited 3"),
            "the exit code is named in the failure: {err}"
        );
    }

    /// A chatty script must not be buffered whole: the executor drains both
    /// pipes but keeps only a bounded head+tail, with a marker saying what was
    /// dropped. The run still completes.
    #[tokio::test]
    async fn w_a_chatty_script_is_captured_capped_and_marked() {
        let cfg = HarnessConfig::default();
        let lines = 20_000usize;
        let script = crate::automation::AutomationScript {
            command: if cfg!(target_os = "windows") {
                format!("for ($i = 0; $i -lt {lines}; $i++) {{ Write-Output \"CAP-LINE-$i\" }}")
            } else {
                format!("i=0; while [ $i -lt {lines} ]; do echo CAP-LINE-$i; i=$((i+1)); done")
            },
            timeout_secs: 60,
            ..Default::default()
        };
        let started = std::time::Instant::now();
        let out = run_automation_script(&script, &cfg.sandbox_root)
            .await
            .expect("a chatty script still completes");
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the run completes inside its timeout"
        );
        let cap = SCRIPT_OUTPUT_HEAD_BYTES + SCRIPT_OUTPUT_TAIL_BYTES;
        assert!(
            out.len() <= cap + 1024,
            "captured output is bounded by the head+tail cap: {} bytes",
            out.len()
        );
        assert!(
            out.contains("truncated"),
            "the dropped output is marked, not silently cut: {}",
            out.chars().take(200).collect::<String>()
        );
        assert!(out.contains("CAP-LINE-0"), "the head of the output is kept");
        assert!(
            out.contains(&format!("CAP-LINE-{}", lines - 1)),
            "the tail of the output is kept"
        );
    }

    #[tokio::test]
    async fn run_automation_in_mock_mode_logs_without_creating_a_session() {
        let (state, dir) = mock_state("mock-run");
        {
            let mut conf = state.config.write().await;
            conf.automations.push(sample_automation());
        }

        let run_id = state
            .run_automation(sample_automation())
            .await
            .expect("run starts");
        assert!(
            run_id.starts_with("auto-watcher-"),
            "the run id keeps the historical conversation-id prefix: {run_id}"
        );

        // A log entry exists immediately. Its status is not asserted here: the
        // detached turn may already have finished by the time this read runs
        // (the lifecycle test covers the synchronous `running` state).
        let logs = state.automation_logs(10).await;
        assert_eq!(logs.len(), 1, "exactly one log entry, never a conversation");
        assert_eq!(logs[0].run_id, run_id);
        assert_eq!(
            logs[0].trigger,
            crate::automation::AutomationRunTrigger::Cron
        );

        // The automation's own bookkeeping is written by the detached task, so
        // it is asserted after the run rather than assumed to be synchronous.
        assert!(state.automation_is_running("watcher").await);

        // Wait for the detached turn to finish.
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            match state.automation_log(&run_id).await {
                Some(log) if log.status.is_terminal() => break,
                _ => continue,
            }
        }

        let log = state
            .automation_log(&run_id)
            .await
            .expect("the run log survives completion");
        assert_eq!(
            log.status,
            Status::Success,
            "mock run must succeed: {:?}",
            log.error
        );
        assert!(!log.output.is_empty(), "the final answer is logged");
        assert!(log.finished_at.is_some() && log.duration_ms.is_some());
        assert!(log.tool_calls >= 1, "the mock loop calls sys_info");
        assert!(log.tokens > 0);

        // The decisive assertion: no conversation was created for the run. A swarm
        // board keyed by the *run id* is fine (the agent may use swarm tools);
        // what must never happen is a board that masquerades as a conversation.
        assert!(
            state.sessions.read().await.is_empty(),
            "automation runs must not add sessions"
        );
        {
            let sessions = state.sessions.read().await;
            let boards = state.swarm_boards.read().await;
            let orphans: Vec<String> = boards
                .keys()
                .filter(|k| sessions.contains_key(*k))
                .cloned()
                .collect();
            assert!(
                orphans.is_empty(),
                "no swarm board may be keyed by a conversation session: {orphans:?}"
            );
        }

        // Bookkeeping + slot release. Both are completed by the detached task
        // just after the log turns terminal, so wait for them instead of
        // assuming they already happened.
        let mut settled = false;
        for _ in 0..200 {
            let status = {
                let conf = state.config.read().await;
                conf.automations
                    .iter()
                    .find(|a| a.id == "watcher")
                    .map(|a| a.last_status.clone())
            };
            if status.as_deref() == Some("completed")
                && !state.automation_is_running("watcher").await
            {
                settled = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(settled, "the run's bookkeeping and slot release must settle");
        {
            let conf = state.config.read().await;
            let stored = conf.automations.iter().find(|a| a.id == "watcher").unwrap();
            assert_eq!(stored.last_status, "completed");
            assert_eq!(stored.run_count, 1, "the run was counted");
            assert!(stored.last_run_at.is_some(), "the run was stamped");
        }

        // A second run is allowed once the first finished.
        let again = state.run_automation(sample_automation()).await;
        assert!(again.is_ok(), "the slot was released: {again:?}");
        assert_eq!(state.automation_logs(10).await.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stop_automation_rejects_when_not_running() {
        let (state, dir) = mock_state("stop-idle");
        let err = state.stop_automation("watcher").await;
        assert!(err.is_err(), "nothing to stop: {err:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn overlapping_runs_are_rejected() {
        let (state, dir) = mock_state("overlap");
        {
            let mut conf = state.config.write().await;
            conf.automations.push(sample_automation());
        }
        let first = state.run_automation(sample_automation()).await;
        assert!(first.is_ok());
        let second = state.run_automation(sample_automation()).await;
        assert!(second.is_err(), "a second concurrent run must be rejected");
        // Let the first run finish so the spawned task does not outlive the test.
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if !state.automation_is_running("watcher").await {
                break;
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// WAVE 20. An automation's spend must reach the ledger a live turn's reaches.
    ///
    /// Proven live before this test existed: an automation ran successfully and
    /// spent 10,020 tokens while `/api/cost` reported an install total of 10,021 -
    /// unchanged. Automation events were forwarded to the live broadcaster but
    /// never fed `record_cost_event`, so a scheduled agent's money was invisible
    /// while a hand-typed turn's was counted. The live fix is one call in the
    /// WAVE 20. An automation spend must reach the ledger a live turn reaches.
    ///
    /// Proven live before this test existed: an automation ran successfully and
    /// spent 10,020 tokens while /api/cost reported an install total of 10,021 -
    /// unchanged. Automation events were forwarded to the live broadcaster but
    /// never fed record_cost_event, so a scheduled agent money was invisible
    /// while a hand-typed turn was counted. The live fix is one call in the event
    /// drain; this test pins that the ledger, not the mock count, is what moves.
    #[tokio::test]
    async fn w20_an_automations_spend_reaches_the_cost_ledger() {
        let (state, dir) = mock_state("w20-cost");
        let run_id = state.run_automation(sample_automation()).await.expect("runs");
        let _ = &run_id;
        // Wait for the drain loop to consume the run events, then read the same
        // ledger the web router reports from.
        let mut counted = 0usize;
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(25)).await;
            counted = crate::web::handlers::cost_ledger_snapshot()
                .get(&run_id)
                .map(|m| m.total_tokens())
                .unwrap_or(0);
            if counted > 0 {
                break;
            }
        }
        assert!(
            counted > 0,
            "the automation run {run_id} must appear in the cost ledger with its \
             tokens, but the ledger has {} for it",
            counted
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The prompt cap is a char count everywhere: a multibyte output must not
    /// slip past a byte-length check and then be cut as if it were ASCII.
    #[test]
    fn truncation_counts_chars_not_bytes() {
        let short = "🙂".repeat(SCRIPT_OUTPUT_PROMPT_CAP / 2);
        assert!(short.len() > SCRIPT_OUTPUT_PROMPT_CAP, "the fixture is over the cap in BYTES");
        assert_eq!(
            truncate_for_prompt(&short),
            short,
            "half a cap of chars is under the cap however many bytes it is"
        );

        let long = "🙂".repeat(SCRIPT_OUTPUT_PROMPT_CAP + 10);
        let cut = truncate_for_prompt(&long);
        assert!(cut.starts_with(&"🙂".repeat(8)));
        assert!(
            cut.contains(&format!(
                "{} chars kept of {}",
                SCRIPT_OUTPUT_PROMPT_CAP,
                SCRIPT_OUTPUT_PROMPT_CAP + 10
            )),
            "the notice reports chars, matching the cut"
        );
    }

    /// Two runs started in the same millisecond must not share an id; the
    /// atomic sequence, not the clock, is what makes it unique.
    #[test]
    fn run_ids_are_unique_within_one_millisecond() {
        let first = new_run_id("watcher");
        let second = new_run_id("watcher");
        assert_ne!(first, second, "same automation, same millisecond, distinct runs");
        for id in [&first, &second] {
            assert!(id.starts_with("auto-watcher-"), "the prefix shape is kept: {id}");
            let suffix = id.rsplit('-').next().unwrap();
            assert!(
                suffix.chars().all(|c| c.is_ascii_digit()),
                "the sequence is the last field: {id}"
            );
        }
    }

    /// Two callers can race the first hydration. The slower one must not
    /// overwrite an entry the faster one pushed after hydrating.
    #[test]
    fn hydration_does_not_overwrite_logs_pushed_meanwhile() {
        let mut runs = AutomationRuns::default();
        // The other loader already hydrated and a run started.
        runs.hydrated = true;
        runs.push_log(log_with("fresh", "auto"));
        runs.hydrate(vec![log_with("from-db", "auto")]);
        assert_eq!(
            runs.logs.iter().map(|l| l.run_id.as_str()).collect::<Vec<_>>(),
            vec!["fresh"],
            "a late hydrate is a no-op, not a lost update"
        );

        let mut runs = AutomationRuns::default();
        runs.hydrate(vec![log_with("from-db", "auto")]);
        assert_eq!(runs.logs.len(), 1);
        assert!(runs.hydrated);
    }

    /// Delivery errors are keyed by run id; an error whose run was pruned must
    /// go too, or the map grows for the life of the process.
    #[test]
    fn pruning_drops_delivery_errors_of_pruned_runs() {
        let mut runs = AutomationRuns::default();
        runs.push_log(log_with("kept", "auto"));
        runs.last_notify_error.insert("kept".into(), "notify failed".into());
        runs.last_notify_error.insert("gone".into(), "handoff failed".into());
        runs.prune_logs();
        assert!(runs.last_notify_error.contains_key("kept"));
        assert!(
            !runs.last_notify_error.contains_key("gone"),
            "an error for a pruned run is dead weight"
        );
    }

    /// A stop is requested against a snapshot: if the run finished first, the
    /// update must not relabel it `stopped` and overwrite its output.
    #[tokio::test]
    async fn only_if_running_update_leaves_a_finished_run_alone() {
        let (state, dir) = mock_state("only-if-running");
        state.record_automation_log_start(log_with("run-1", "auto")).await;
        state
            .update_automation_log(
                "run-1",
                AutomationLogUpdate {
                    status: Some(Status::Stopped),
                    output: Some("overwritten".into()),
                    only_if_running: true,
                    ..Default::default()
                },
            )
            .await;
        let log = state.automation_log("run-1").await.expect("entry survives");
        assert_eq!(log.status, Status::Success, "a stop must not relabel a finished run");
        assert_eq!(log.output, "ok", "nor overwrite what the run produced");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The mirror race: the stop lands after the run's final read but before its
    /// final write. The write must keep the stop and still record the answer.
    #[tokio::test]
    async fn a_stop_that_lands_before_the_final_update_wins() {
        let (state, dir) = mock_state("stop-wins");
        state.record_automation_log_start(running_log("run-1", "auto")).await;
        state
            .update_automation_log(
                "run-1",
                AutomationLogUpdate {
                    status: Some(Status::Stopped),
                    only_if_running: true,
                    ..Default::default()
                },
            )
            .await;
        state
            .update_automation_log(
                "run-1",
                AutomationLogUpdate {
                    status: Some(Status::Success),
                    output: Some("late answer".into()),
                    ..Default::default()
                },
            )
            .await;
        let log = state.automation_log("run-1").await.expect("entry survives");
        assert_eq!(log.status, Status::Stopped, "the operator's stop is terminal");
        assert_eq!(log.output, "late answer", "the answer is still recorded");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The positive stop path: a running entry is marked stopped, stamped, and
    /// its run id is returned so the caller can report what it stopped.
    #[tokio::test]
    async fn stop_automation_marks_a_running_run_stopped() {
        let (state, dir) = mock_state("stop-live");
        state.record_automation_log_start(running_log("run-stop-1", "watcher")).await;
        {
            let mut runs = state.automation_runs.lock().await;
            assert!(runs.insert_running("watcher"));
            runs.cancel.insert("run-stop-1".into(), Arc::new(Notify::new()));
        }
        let stopped = state.stop_automation("watcher").await.expect("the run is stoppable");
        assert_eq!(stopped, vec!["run-stop-1".to_string()]);
        let log = state.automation_log("run-stop-1").await.expect("entry survives");
        assert_eq!(log.status, Status::Stopped);
        assert!(log.finished_at.is_some() && log.duration_ms.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A panic inside the detached turn must not leak the running slot: the
    /// guard records the failure and releases the slot anyway.
    #[tokio::test]
    async fn a_panicking_run_task_releases_its_slot() {
        let (state, dir) = mock_state("panic-slot");
        state
            .record_automation_log_start(running_log("run-panic", "watcher"))
            .await;
        {
            let mut runs = state.automation_runs.lock().await;
            assert!(runs.insert_running("watcher"));
            runs.cancel.insert("run-panic".into(), Arc::new(Notify::new()));
        }
        let turn = tokio::spawn(async { panic!("boom in the run task") });
        finish_run_guarded(
            state.clone(),
            "watcher".into(),
            "run-panic".into(),
            Arc::new(Notify::new()),
            turn,
        )
        .await;
        assert!(
            !state.automation_is_running("watcher").await,
            "the slot is released after a panic"
        );
        let log = state.automation_log("run-panic").await.expect("entry survives");
        assert_eq!(log.status, Status::Failed, "a panic is a failed run, not a running one");
        let error = log.error.unwrap_or_default();
        assert!(
            error.contains("panicked") && error.contains("boom"),
            "the panic is named on the log: {error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Stop issued right after start must find the run. The slot, the log
    /// entry and the cancel notifier are registered under one lock, so there is
    /// no window where the run exists but is not stoppable.
    #[tokio::test]
    async fn w_stop_right_after_start_is_honoured() {
        let (state, dir) = mock_state("stop-race");
        {
            let mut conf = state.config.write().await;
            conf.automations.push(sample_automation());
        }
        let mut automation = sample_automation();
        // A before script gives the stop a deterministic window: the turn has
        // not started, so only the pre-registered notifier can carry the stop.
        automation.script = Some(crate::automation::AutomationScript {
            command: if cfg!(target_os = "windows") {
                "Start-Sleep -Milliseconds 600".to_string()
            } else {
                "sleep 0.6".to_string()
            },
            when: crate::automation::AutomationScriptWhen::Before,
            timeout_secs: 20,
            feed_output: false,
            ..Default::default()
        });
        let run_id = state.run_automation(automation).await.expect("the run starts");
        let stopped = state
            .stop_automation("watcher")
            .await
            .expect("a just-started run must be stoppable");
        assert_eq!(stopped, vec![run_id.clone()]);

        let mut released = false;
        for _ in 0..200 {
            if !state.automation_is_running("watcher").await {
                released = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(released, "the stopped run must release its slot");
        let log = state.automation_log(&run_id).await.expect("entry survives");
        assert_eq!(log.status, Status::Stopped, "an explicit stop is preserved: {log:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Stop must end a running `before` script, not wait behind it: the
    /// script is raced against the run's cancel token and the slot is released
    /// promptly.
    #[tokio::test]
    async fn w_stop_interrupts_a_running_before_script() {
        let (state, dir) = mock_state("stop-before-script");
        {
            let mut conf = state.config.write().await;
            conf.automations.push(sample_automation());
        }
        let mut automation = sample_automation();
        automation.script = Some(crate::automation::AutomationScript {
            command: if cfg!(target_os = "windows") {
                "Start-Sleep -Seconds 30".to_string()
            } else {
                "sleep 30".to_string()
            },
            when: crate::automation::AutomationScriptWhen::Before,
            timeout_secs: 60,
            feed_output: false,
            ..Default::default()
        });
        let run_id = state.run_automation(automation).await.expect("the run starts");
        // Let the script actually start.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let started = std::time::Instant::now();
        state
            .stop_automation("watcher")
            .await
            .expect("the run is stoppable");

        let mut released = false;
        for _ in 0..200 {
            if !state.automation_is_running("watcher").await {
                released = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(released, "a Stop must not wait out the before script's sleep");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "released promptly, took {:?}",
            started.elapsed()
        );
        let log = state.automation_log(&run_id).await.expect("entry survives");
        assert_eq!(
            log.status, Status::Stopped,
            "the log says stopped, and the run is: {log:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Both scripts of a project-bound automation run in the project root. The
    /// `after` script used to run in the global workspace root, so a cleanup
    /// that deleted relative paths cleaned the wrong folder.
    #[tokio::test]
    async fn w_an_after_script_runs_in_the_automation_s_project_root() {
        let (state, dir) = mock_state("after-root");
        let project_dir = dir.join("project");
        std::fs::create_dir_all(&project_dir).expect("project dir");
        {
            let mut conf = state.config.write().await;
            conf.projects.push(crate::config::Project {
                id: "p1".into(),
                name: "P1".into(),
                path: project_dir.clone(),
                icon: String::new(),
                created_at: String::new(),
                is_active: true,
                defaults: crate::config::ProjectDefaults::default(),
                extra_paths: Vec::new(),
            });
        }
        let mut automation = sample_automation();
        automation.project_id = Some("p1".into());
        automation.script = Some(crate::automation::AutomationScript {
            command: if cfg!(target_os = "windows") {
                "Set-Content -Path marker.txt -Value ok".to_string()
            } else {
                "echo ok > marker.txt".to_string()
            },
            when: crate::automation::AutomationScriptWhen::After,
            timeout_secs: 20,
            feed_output: false,
            ..Default::default()
        });
        let run_id = state.run_automation(automation).await.expect("the run starts");
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if let Some(log) = state.automation_log(&run_id).await {
                if log.status.is_terminal() {
                    break;
                }
            }
        }
        assert!(
            project_dir.join("marker.txt").exists(),
            "the after script must run in the project root {:?}",
            project_dir
        );
        assert!(
            !dir.join("marker.txt").exists(),
            "and not in the global workspace root {:?}",
            dir
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A failing `after` script is not swallowed: its exit status is named on
    /// the run's log, and a broken cleanup is not a green run.
    #[tokio::test]
    async fn w_a_failing_after_script_is_surfaced_on_the_log() {
        let (state, dir) = mock_state("after-fail");
        let mut automation = sample_automation();
        automation.script = Some(crate::automation::AutomationScript {
            command: "exit 7".to_string(),
            when: crate::automation::AutomationScriptWhen::After,
            timeout_secs: 20,
            feed_output: false,
            ..Default::default()
        });
        let run_id = state.run_automation(automation).await.expect("the run starts");
        let mut finished = None;
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            match state.automation_log(&run_id).await {
                Some(log) if log.status.is_terminal() => {
                    finished = Some(log);
                    break;
                }
                _ => continue,
            }
        }
        let log = finished.expect("the run finishes");
        let error = log.error.expect("the after script's failure is on the log");
        assert!(
            error.contains("after-script") && error.contains("exited 7"),
            "the exit status is named, not ignored: {error}"
        );
        assert_eq!(log.status, Status::Failed, "a broken cleanup is not a green run");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `message` handoff lands on the TARGET run's board. Posting to the
    /// source's own board (which is deleted when the run ends) delivered
    /// nothing.
    #[tokio::test]
    async fn w_a_handoff_message_reaches_the_target_run_board() {
        let (state, dir) = mock_state("handoff-message");
        let target_run = "auto-target-777";
        state
            .automation_runs
            .lock()
            .await
            .push_log(running_log(target_run, "target"));
        let delivered = deliver_handoff_message(&state, "target", "PING-42")
            .await
            .expect("the live target receives the message");
        assert_eq!(delivered, target_run);
        let board = state.get_or_create_swarm(target_run).await;
        let messages = board.all_messages().await;
        assert!(
            messages.iter().any(|m| m.content.contains("PING-42")),
            "the message is on the target's own board: {messages:?}"
        );
        assert!(
            deliver_handoff_message(&state, "idle", "nobody home").await.is_err(),
            "a target with no live run is an error, not a silent success"
        );
        state.remove_swarm_board(target_run).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A crash leaves `last_status` at "running". AlwaysOn must still fire on
    /// the next boot - the in-flight slot, not the history string, is what
    /// prevents stacking.
    #[tokio::test]
    async fn always_on_is_not_wedged_by_a_crash_left_running_status() {
        let (state, dir) = mock_state("always-on-crash");
        let mut automation = sample_automation();
        automation.trigger = crate::automation::AutomationTrigger::AlwaysOn;
        automation.last_status = "running".into();
        {
            let mut conf = state.config.write().await;
            conf.automations.push(automation);
        }
        let started = state.run_due_automations().await;
        assert!(
            started.iter().any(|(id, _)| id == "watcher"),
            "a stale running status must not wedge AlwaysOn forever: {started:?}"
        );
        for _ in 0..200 {
            if !state.automation_is_running("watcher").await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
