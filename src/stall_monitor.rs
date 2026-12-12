//! The swarm stall monitor: an always-on five-minute check that a running
//! subagent is actually moving.
//!
//! The check is deterministic first. It scans the live swarm boards for
//! `running`/`waiting` handles whose last progress is older than
//! [`STALL_AFTER_SECS`], posts ONE board message per flagged worker per
//! threshold window, and emits a `Warning` on the owning session. A worker
//! that progresses or finishes clears its flag, and no active swarm means no
//! work at all - zero model tokens, zero board noise.
//!
//! A model is asked for a one-line summary only when the operator named one in
//! `stall_monitor_model`. There is no price table in this codebase, so
//! "cheapest" is never computed and no model is guessed: the empty default
//! means the deterministic check is the whole monitor, and the model path is
//! cheap by construction (one tiny prompt per affected board, no tools, one
//! line out). Every summary call runs under the monitor's shutdown signal, so
//! stopping the server never waits for a model.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Local};
use tokio::sync::{mpsc, Notify};

use crate::config::HarnessConfig;
use crate::engine::context::ChatMessage;
use crate::engine::events::HarnessEvent;
use crate::engine::swarm::SwarmBoard;
use crate::models::mock_client::MockClient;
use crate::models::openai_client::OpenAiClient;
use crate::models::ModelAdapter;
use crate::state::AppState;

/// How often the monitor wakes: five minutes, the cadence the directive asked
/// for (`*/5 * * * *`). A pass that overruns a tick skips the missed ticks
/// instead of catching up in a burst (see [`spawn`]).
pub const STALL_CHECK_INTERVAL_SECS: u64 = 5 * 60;

/// No progress for this long on a `running`/`waiting` handle is a suspected
/// stall. Fifteen minutes is three missed ticks: long enough that a slow tool
/// is not accused, short enough that a wedged worker is found before the turn
/// is abandoned.
pub const STALL_AFTER_SECS: u64 = 15 * 60;

/// The optional one-line model summary is abandoned after this long. It is a
/// courtesy on top of the deterministic check, never something a swarm waits
/// on.
pub const STALL_SUMMARY_TIMEOUT_SECS: u64 = 30;

/// Cap on the summary line kept from a model answer, so a chatty model cannot
/// turn the board into a transcript.
const STALL_SUMMARY_MAX_CHARS: usize = 240;

/// The summary prompt. Deliberately tiny: the deterministic check already did
/// the diagnosis, and this is the cheapest possible model use.
const STALL_SUMMARY_PROMPT: &str = "You watch a swarm of subagents. In ONE short line, name the worker that looks stalled and the most likely cause. No tools, no list, no preamble.";

/// One active (`running`/`waiting`) worker as the monitor sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkerProgress {
    /// The swarm board's key: a session id, or a remote run id.
    pub board_id: String,
    pub subagent_id: String,
    pub role: String,
    /// Last progress: registration, a status change, or a board message sent.
    pub last_progress_at: DateTime<Local>,
    /// The swarm's record says a tool call is in flight on this handle (see
    /// [`tool_in_progress`]): the worker is inside one call, not idle.
    pub tool_in_flight: bool,
}

/// A worker the monitor decided to report.
#[derive(Debug, Clone, PartialEq)]
pub struct Suspect {
    pub board_id: String,
    pub subagent_id: String,
    pub role: String,
    pub idle_secs: u64,
}

/// What one scan decided.
#[derive(Debug, Default, PartialEq)]
pub struct StallScan {
    /// Workers flagged this pass: one entry per worker per threshold window.
    pub suspected: Vec<Suspect>,
    /// `(board_id, subagent_id)` flags dropped because the worker progressed
    /// or finished.
    pub cleared: Vec<(String, String)>,
}

/// What one flag remembers.
#[derive(Debug, Clone)]
struct Flagged {
    last_progress_at: DateTime<Local>,
    /// How idle the worker was when it was last reported. The next report
    /// waits for another full threshold on top of this. An absolute
    /// `idle / STALL_AFTER_SECS` window would instead re-report a worker first
    /// flagged at 29m59s one second later, when the idle window rolls over.
    reported_idle_secs: u64,
}

/// Remembers which workers are already flagged, so one stall is one message.
#[derive(Debug, Default)]
pub struct StallTracker {
    flagged: HashMap<(String, String), Flagged>,
}

impl StallTracker {
    /// Forget every flag: the monitor was disabled, or no swarm is active.
    pub fn clear(&mut self) {
        self.flagged.clear();
    }

    /// How many workers are flagged right now.
    pub fn flagged_count(&self) -> usize {
        self.flagged.len()
    }

    /// Compare one snapshot of active workers against the flags.
    ///
    /// Pure: it reads `now` and the workers, mutates only its own flags, and
    /// returns what should be reported. That is what lets tests drive a stall
    /// with a future `now` instead of sleeping fifteen minutes.
    pub fn scan(&mut self, workers: &[WorkerProgress], now: DateTime<Local>) -> StallScan {
        let mut out = StallScan::default();

        // Clear first: a flag whose worker finished, left the board, or made
        // progress must not suppress the next real stall.
        let mut cleared = Vec::new();
        for (key, flag) in &self.flagged {
            let worker = workers
                .iter()
                .find(|w| w.board_id == key.0 && w.subagent_id == key.1);
            match worker {
                None => cleared.push(key.clone()),
                Some(w) if w.last_progress_at != flag.last_progress_at => cleared.push(key.clone()),
                Some(_) => {}
            }
        }
        for key in &cleared {
            self.flagged.remove(key);
        }
        out.cleared = cleared;

        for worker in workers {
            let idle_secs = now
                .signed_duration_since(worker.last_progress_at)
                .num_seconds()
                .max(0) as u64;
            // A tool call in flight is activity, even when it outlives the
            // stall threshold: the swarm stamps the running tool on the handle
            // at call start, and one legal call may run half an hour. The line
            // is replaced at the next call start or at completion, and the
            // model call in between has its own deadline, so this evidence
            // cannot hide a wedge forever.
            if worker.tool_in_flight {
                continue;
            }
            if idle_secs < STALL_AFTER_SECS {
                continue;
            }
            let key = (worker.board_id.clone(), worker.subagent_id.clone());
            let report = match self.flagged.get_mut(&key) {
                Some(flag) => {
                    if idle_secs < flag.reported_idle_secs.saturating_add(STALL_AFTER_SECS) {
                        // A full threshold has not passed since the last report.
                        false
                    } else {
                        // A full new threshold passed with no progress: flag again.
                        flag.reported_idle_secs = idle_secs;
                        true
                    }
                }
                None => {
                    self.flagged.insert(
                        key,
                        Flagged {
                            last_progress_at: worker.last_progress_at,
                            reported_idle_secs: idle_secs,
                        },
                    );
                    true
                }
            };
            if report {
                out.suspected.push(Suspect {
                    board_id: worker.board_id.clone(),
                    subagent_id: worker.subagent_id.clone(),
                    role: worker.role.clone(),
                    idle_secs,
                });
            }
        }
        out
    }
}

/// Every live swarm board, keyed by the id a `Warning` can be addressed to.
///
/// Boards are deduped by identity: a remote run keys its board by run id while
/// the client's session holds the same board, and scanning it twice would flag
/// one worker twice. Sessions are visited first so a board reachable from one
/// carries the session id - the id `emit_session_event` understands.
async fn live_boards(state: &AppState) -> Vec<(String, SwarmBoard)> {
    let sessions: Vec<(String, SwarmBoard)> = {
        let lock = state.sessions.read().await;
        lock.iter()
            .map(|(id, session)| (id.clone(), session.swarm.clone()))
            .collect()
    };
    let boards: Vec<(String, SwarmBoard)> = {
        let lock = state.swarm_boards.read().await;
        lock.iter().map(|(id, board)| (id.clone(), board.clone())).collect()
    };

    let mut seen: Vec<Arc<()>> = Vec::new();
    let mut out = Vec::new();
    for (id, board) in sessions.into_iter().chain(boards) {
        let key = board.identity_token();
        if seen.iter().any(|k| Arc::ptr_eq(k, &key)) {
            continue;
        }
        seen.push(key);
        out.push((id, board));
    }
    out
}

fn parse_progress(at: &str) -> Option<DateTime<Local>> {
    DateTime::parse_from_rfc3339(at.trim())
        .ok()
        .map(|t| t.with_timezone(&Local))
}

/// Last progress from a handle's two stamps.
///
/// `updated_at` is the real stamp; an empty one is an old persisted handle
/// that predates it, so `created_at` is the best it has. Garbage returns
/// `None`, and the caller treats that as "just moved": a corrupt stamp is
/// never evidence of a stall.
fn progress_stamp(updated_at: &str, created_at: &str) -> Option<DateTime<Local>> {
    match parse_progress(updated_at) {
        Some(at) => Some(at),
        None if updated_at.trim().is_empty() => parse_progress(created_at),
        None => None,
    }
}

/// Whether the swarm's own record says a tool call is running on a handle.
///
/// `swarm_tools` stamps `Running {tool} ({args})` on the handle when a call
/// starts, and that line is the only activity evidence a board keeps for a
/// worker that spends a long time inside one call. It is deliberately a prefix
/// check: the tool name and arguments are free text, the prefix is the shape.
fn tool_in_progress(summary: &str) -> bool {
    summary.starts_with("Running ")
}

/// Snapshot of the `running`/`waiting` workers on every live board.
pub async fn collect_active_workers(state: &AppState) -> Vec<WorkerProgress> {
    let mut workers = Vec::new();
    for (board_id, board) in live_boards(state).await {
        for info in board.list_subagents().await {
            if !matches!(info.status.as_str(), "running" | "waiting") {
                continue;
            }
            // An unparseable stamp means "assume it just moved": never accuse a
            // worker over garbage, the same stance `elapsed_ms` takes in
            // automation_runner.
            let last_progress_at =
                progress_stamp(&info.updated_at, &info.created_at).unwrap_or_else(Local::now);
            let tool_in_flight = tool_in_progress(&info.summary);
            workers.push(WorkerProgress {
                board_id: board_id.clone(),
                subagent_id: info.id,
                role: info.role,
                last_progress_at,
                tool_in_flight,
            });
        }
    }
    workers
}

/// One monitor pass at the current clock.
pub async fn run_stall_check_once(state: &AppState, tracker: &mut StallTracker) -> StallScan {
    run_stall_check_at(state, tracker, Local::now()).await
}

/// One monitor pass against an explicit clock (tests drive this).
pub async fn run_stall_check_at(
    state: &AppState,
    tracker: &mut StallTracker,
    now: DateTime<Local>,
) -> StallScan {
    run_stall_check_at_with_shutdown(state, tracker, now, None)
        .await
        .unwrap_or_default()
}

/// One monitor pass that can be cut short by the monitor's shutdown signal.
///
/// `None` means shutdown won while the optional summary was in flight: the
/// tick loop exits on it instead of waiting out a model. Everything before the
/// summary is short (lock reads and the pure scan), so the select sits exactly
/// where a pass can wait.
///
/// The order is the documented one: config first, then boards/sessions. A
/// disabled monitor or an idle swarm returns before a model could ever be
/// asked, which is the zero-token promise. Only the two monitor fields are
/// read from the config here; the full clone happens on the model path, where
/// `with_model_override` needs it.
async fn run_stall_check_at_with_shutdown(
    state: &AppState,
    tracker: &mut StallTracker,
    now: DateTime<Local>,
    shutdown: Option<&Notify>,
) -> Option<StallScan> {
    let (enabled, summary_model) = {
        let config = state.config.read().await;
        (
            config.stall_monitor_enabled,
            config.stall_monitor_model.trim().to_string(),
        )
    };
    if !enabled {
        tracker.clear();
        return Some(StallScan::default());
    }

    let workers = collect_active_workers(state).await;
    if workers.is_empty() {
        // No swarm is active: nothing to say, nothing to spend.
        tracker.clear();
        return Some(StallScan::default());
    }

    let scan = tracker.scan(&workers, now);
    for suspect in &scan.suspected {
        let line = format!(
            "stall suspected: {} ({}) idle {}",
            suspect.subagent_id,
            suspect.role,
            crate::automation::humanize_secs(suspect.idle_secs)
        );
        if let Some(board) = state.get_session_swarm(&suspect.board_id).await {
            board.post_message("stall_monitor", None, line.clone()).await;
        }
        state
            .emit_session_event(
                &suspect.board_id,
                HarnessEvent::Warning {
                    message: format!("Swarm {line}"),
                },
            )
            .await;
    }

    if scan.suspected.is_empty() || summary_model.is_empty() {
        return Some(scan);
    }
    // One summary per board, from that board's own suspects only: a single
    // line for every board would name workers a board's readers cannot see.
    // The config is cloned only on this path, never on the deterministic one.
    let config = state.config.read().await.clone();
    for (board_id, own) in suspects_by_board(&scan.suspected) {
        let line = match until_shutdown(shutdown, model_summary(&config, &own)).await {
            Some(line) => line,
            None => return None,
        };
        if let Some(line) = line {
            if let Some(board) = state.get_session_swarm(&board_id).await {
                board.post_message("stall_monitor", None, line).await;
            }
        }
    }
    Some(scan)
}

/// Group suspects by the board they were found on, first-seen order kept.
///
/// The grouping is what makes a summary board-local: each board is asked about
/// its own workers, never about another board's.
fn suspects_by_board(suspects: &[Suspect]) -> Vec<(String, Vec<Suspect>)> {
    let mut out: Vec<(String, Vec<Suspect>)> = Vec::new();
    for suspect in suspects {
        match out.iter_mut().find(|(id, _)| *id == suspect.board_id) {
            Some((_, own)) => own.push(suspect.clone()),
            None => out.push((suspect.board_id.clone(), vec![suspect.clone()])),
        }
    }
    out
}

/// Await `work`, or give up as soon as `shutdown` fires.
///
/// `None` means the shutdown won. Without a signal this is just `work.await`,
/// so tests keep driving the paths directly.
async fn until_shutdown<F: std::future::Future>(
    shutdown: Option<&Notify>,
    work: F,
) -> Option<F::Output> {
    match shutdown {
        None => Some(work.await),
        Some(stop) => {
            tokio::select! {
                // A shutdown that already fired wins even over ready work: the
                // point of the signal is to stop, not to squeeze in one more.
                biased;
                _ = stop.notified() => None,
                out = work => Some(out),
            }
        }
    }
}

/// Ask the configured model for one line about the suspects, or nothing.
///
/// Empty `stall_monitor_model` returns before any client is built: no model is
/// ever guessed. The provider is resolved from the model id by the ordinary
/// `with_model_override`, so this adds no second resolution path.
async fn model_summary(config: &HarnessConfig, suspects: &[Suspect]) -> Option<String> {
    let model = config.stall_monitor_model.trim();
    if model.is_empty() || suspects.is_empty() {
        return None;
    }
    let run_config = config.with_model_override(model, None, None);
    let limit = Duration::from_secs(STALL_SUMMARY_TIMEOUT_SECS);
    if run_config.mock_mode {
        summarize_with(&MockClient, suspects, limit).await
    } else {
        summarize_with(&OpenAiClient::new(run_config), suspects, limit).await
    }
}

/// Run one tiny completion and keep only its first line.
///
/// The call is bounded by `limit`; a timeout, a provider error or an empty
/// answer is simply no summary.
async fn summarize_with(
    adapter: &dyn ModelAdapter,
    suspects: &[Suspect],
    limit: Duration,
) -> Option<String> {
    let lines: Vec<String> = suspects
        .iter()
        .map(|s| {
            format!(
                "{} ({}) on board {} idle {}",
                s.subagent_id,
                s.role,
                s.board_id,
                crate::automation::humanize_secs(s.idle_secs)
            )
        })
        .collect();
    let messages = [
        ChatMessage::system(STALL_SUMMARY_PROMPT),
        ChatMessage::user(lines.join("\n")),
    ];
    let (tx, mut rx) = mpsc::channel(32);
    // Drain the stream while the call runs: the client awaits its sends, so an
    // undrained channel would stall the very call this is meant to bound.
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let bounded = tokio::time::timeout(
        limit,
        adapter.stream_completion(&messages, &serde_json::json!([]), &tx),
    )
    .await;
    drop(tx);
    // After the call there is nothing left to drain, and an adapter that leaked
    // a sender clone would otherwise keep this task - and with it the whole
    // monitor - blocked forever. Abort instead of awaiting without a bound.
    drain.abort();
    let _ = drain.await;

    match bounded {
        Ok(Ok(turn)) => turn
            .content
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                let one = s.lines().next().unwrap_or(s).trim();
                one.chars().take(STALL_SUMMARY_MAX_CHARS).collect()
            }),
        _ => None,
    }
}

/// The monitor's ticker: one wake per [`STALL_CHECK_INTERVAL_SECS`], and a slow
/// pass skips the ticks it missed instead of catching up in a burst.
fn check_interval() -> tokio::time::Interval {
    let mut ticker = tokio::time::interval(Duration::from_secs(STALL_CHECK_INTERVAL_SECS));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ticker
}

/// The handle that stops the monitor.
///
/// The monitor is a detached task on the server's runtime, so without a signal
/// the only way to end it is dropping the runtime - and `Runtime::drop` WAITS
/// for the task, which is how an in-flight model call (or a blocking lookup
/// under it) used to hold Ctrl-C hostage. `shutdown` is the signal the task
/// selects on at its tick and around every summary call.
pub struct StallMonitorHandle {
    shutdown: Arc<Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl StallMonitorHandle {
    /// Ask the monitor to stop. Idempotent, and safe before the task starts:
    /// `Notify` keeps the permit until the task arrives.
    pub fn shutdown(&self) {
        self.shutdown.notify_one();
    }

    /// Wait for the monitor task to end.
    pub async fn wait(self) {
        let _ = self.task.await;
    }
}

/// Start the monitor on the server's runtime.
///
/// The task belongs to the runtime that serves the app, and the returned
/// [`StallMonitorHandle`] is how the server stops it before that runtime is
/// dropped. Both waits are bounded - the five-minute tick and the optional
/// model call - and a pass that overruns a tick skips the missed ticks
/// (`MissedTickBehavior::Skip`) rather than catching up in a burst, so an
/// idle monitor costs one wake every five minutes and no polling.
pub fn spawn(state: Arc<AppState>) -> StallMonitorHandle {
    let shutdown = Arc::new(Notify::new());
    let stop = shutdown.clone();
    let task = tokio::spawn(async move {
        let mut tracker = StallTracker::default();
        let mut ticker = check_interval();
        // The first tick is immediate; a fresh server has no swarm yet, and the
        // cadence asked for is five minutes, so wait one interval first.
        ticker.tick().await;
        loop {
            tokio::select! {
                biased;
                _ = stop.notified() => break,
                _ = ticker.tick() => {
                    // A pass that shutdown cut short ends the loop here rather
                    // than waiting out the rest of the interval.
                    if run_stall_check_at_with_shutdown(
                        &state,
                        &mut tracker,
                        Local::now(),
                        Some(&stop),
                    )
                    .await
                    .is_none()
                    {
                        break;
                    }
                }
            }
        }
    });
    StallMonitorHandle { shutdown, task }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ModelTurnResult;
    use chrono::TimeZone;

    fn fixed_now() -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 12, 12, 12, 0, 0)
            .single()
            .expect("a local noon")
    }

    fn at(secs_ago: i64, now: DateTime<Local>) -> DateTime<Local> {
        now - chrono::Duration::seconds(secs_ago)
    }

    fn worker(board: &str, id: &str, last_progress_at: DateTime<Local>) -> WorkerProgress {
        WorkerProgress {
            board_id: board.to_string(),
            subagent_id: id.to_string(),
            role: "verifier".to_string(),
            last_progress_at,
            tool_in_flight: false,
        }
    }

    /// Start a real session whose board carries one running subagent.
    async fn state_with_worker(board_id: &str) -> (AppState, SwarmBoard) {
        let mut cfg = HarnessConfig::default();
        cfg.mock_mode = true;
        let state = AppState::new(cfg);
        state
            .create_session_with_options(
                board_id.to_string(),
                "stall wave".to_string(),
                "project".to_string(),
                None,
                None,
                None,
                "running",
            )
            .await;
        let board = state.get_session_swarm(board_id).await.expect("board exists");
        board
            .register_subagent("sub_1", "verifier", "check it", None)
            .await;
        (state, board)
    }

    #[test]
    fn a_stalled_worker_is_flagged_once_and_cleared_on_progress() {
        let now = fixed_now();
        let mut tracker = StallTracker::default();
        let mut workers = vec![worker("ses_a", "sub_1", at(16 * 60, now))];

        let first = tracker.scan(&workers, now);
        assert_eq!(first.suspected.len(), 1);
        assert_eq!(first.suspected[0].subagent_id, "sub_1");
        assert_eq!(first.suspected[0].role, "verifier");
        assert_eq!(first.suspected[0].idle_secs, 16 * 60);

        // The next pass, five minutes later, is the same window: no second report.
        let second = tracker.scan(&workers, now + chrono::Duration::minutes(5));
        assert!(second.suspected.is_empty(), "one report per threshold window");

        // A real progress stamp clears the flag ...
        workers[0].last_progress_at = now;
        let cleared = tracker.scan(&workers, now + chrono::Duration::minutes(6));
        assert!(cleared.suspected.is_empty());
        assert_eq!(
            cleared.cleared,
            vec![("ses_a".to_string(), "sub_1".to_string())]
        );

        // ... and a NEW stall after progress is a new flag.
        workers[0].last_progress_at = at(16 * 60, now);
        let again = tracker.scan(&workers, now + chrono::Duration::minutes(7));
        assert_eq!(again.suspected.len(), 1, "a new stall is flagged again");
    }

    #[test]
    fn a_finished_worker_clears_its_flag() {
        let now = fixed_now();
        let mut tracker = StallTracker::default();
        tracker.scan(&[worker("ses_a", "sub_1", at(16 * 60, now))], now);
        assert_eq!(tracker.flagged_count(), 1);

        let empty = tracker.scan(&[], now + chrono::Duration::minutes(5));
        assert!(empty.suspected.is_empty());
        assert_eq!(empty.cleared.len(), 1, "a worker that left the board is cleared");
        assert_eq!(tracker.flagged_count(), 0);
    }

    #[test]
    fn another_window_flags_the_same_worker_again() {
        let now = fixed_now();
        let mut tracker = StallTracker::default();
        let workers = vec![worker("ses_a", "sub_1", at(16 * 60, now))];
        assert_eq!(tracker.scan(&workers, now).suspected.len(), 1);

        // Still no progress, but a second full threshold has passed.
        let next = tracker.scan(&workers, now + chrono::Duration::minutes(16));
        assert_eq!(next.suspected.len(), 1, "a new window is a new report");
        assert_eq!(next.suspected[0].idle_secs, 32 * 60);
    }

    #[test]
    fn a_late_first_report_does_not_reflag_a_second_later() {
        let now = fixed_now();
        let mut tracker = StallTracker::default();
        // First pass lands one second before the absolute 30-minute window.
        let workers = vec![worker("ses_a", "sub_1", at(29 * 60 + 59, now))];
        assert_eq!(tracker.scan(&workers, now).suspected.len(), 1);

        // One second later the absolute window rolls over, but no full
        // threshold has passed since the report.
        assert!(
            tracker
                .scan(&workers, now + chrono::Duration::seconds(1))
                .suspected
                .is_empty(),
            "one stall is one report per threshold, not per absolute window"
        );

        // A full threshold after the report opens the next one.
        let next = tracker.scan(&workers, now + chrono::Duration::seconds(15 * 60));
        assert_eq!(next.suspected.len(), 1);
    }

    #[test]
    fn a_healthy_swarm_is_not_flagged() {
        let now = fixed_now();
        let mut tracker = StallTracker::default();
        let scan = tracker.scan(&[worker("ses_a", "sub_1", at(5 * 60, now))], now);
        assert!(scan.suspected.is_empty(), "five minutes idle is not a stall");
        assert!(scan.cleared.is_empty());
        assert_eq!(tracker.flagged_count(), 0);
    }

    #[test]
    fn a_running_tool_line_is_activity_evidence() {
        assert!(tool_in_progress("Running bash (cargo test --lib)"));
        assert!(tool_in_progress("Running invoke_subagent ({})"));
        assert!(!tool_in_progress(""), "no summary is no evidence");
        assert!(!tool_in_progress("all tests pass"), "a final line is not a tool");
        assert!(!tool_in_progress("running late"), "the stamp is the capitalised prefix");
    }

    #[test]
    fn a_tool_in_flight_outlives_the_stall_threshold() {
        let now = fixed_now();
        let mut tracker = StallTracker::default();
        let mut w = worker("ses_a", "sub_1", at(20 * 60, now));
        w.tool_in_flight = true;
        assert!(
            tracker.scan(&[w.clone()], now).suspected.is_empty(),
            "a worker inside one long call is active, not stalled"
        );
        // The tool record is gone while the stamp stays old: a stall again.
        w.tool_in_flight = false;
        assert_eq!(tracker.scan(&[w], now).suspected.len(), 1);
    }

    #[test]
    fn no_swarm_clears_flags_and_reports_nothing() {
        let now = fixed_now();
        let mut tracker = StallTracker::default();
        tracker.scan(&[worker("ses_a", "sub_1", at(20 * 60, now))], now);
        assert_eq!(tracker.flagged_count(), 1);

        let idle = tracker.scan(&[], now);
        assert!(idle.suspected.is_empty());
        assert_eq!(idle.cleared.len(), 1, "the vanished swarm's flag is dropped");
        assert_eq!(tracker.flagged_count(), 0);
    }

    #[tokio::test]
    async fn no_swarm_means_the_pass_returns_before_any_report() {
        let mut cfg = HarnessConfig::default();
        cfg.mock_mode = true;
        // A model IS configured: the pass must still not reach it with no swarm.
        cfg.stall_monitor_model = "cheap-model".into();
        let state = AppState::new(cfg);
        let mut tracker = StallTracker::default();

        let scan = run_stall_check_once(&state, &mut tracker).await;
        assert_eq!(scan, StallScan::default());
        assert_eq!(tracker.flagged_count(), 0);
    }

    #[tokio::test]
    async fn a_disabled_monitor_does_nothing() {
        let board_id = "ses_stall_off";
        let (state, board) = state_with_worker(board_id).await;
        {
            let mut cfg = state.config.write().await;
            cfg.stall_monitor_enabled = false;
        }
        let mut tracker = StallTracker::default();
        let scan = run_stall_check_at(&state, &mut tracker, Local::now() + chrono::Duration::minutes(30)).await;
        assert_eq!(scan, StallScan::default());
        assert!(board.all_messages().await.is_empty(), "a disabled monitor is silent");
    }

    #[tokio::test]
    async fn the_pass_reads_the_two_monitor_fields_live() {
        let board_id = "ses_stall_live_cfg";
        let (state, board) = state_with_worker(board_id).await;
        let mut tracker = StallTracker::default();
        let future = Local::now() + chrono::Duration::minutes(20);
        assert_eq!(
            run_stall_check_at(&state, &mut tracker, future).await.suspected.len(),
            1
        );

        // The pass no longer clones the config, but it must still see a live
        // change to either field between passes.
        state.config.write().await.stall_monitor_enabled = false;
        assert_eq!(
            run_stall_check_at(&state, &mut tracker, future).await,
            StallScan::default()
        );
        assert_eq!(tracker.flagged_count(), 0, "off clears the flags");

        state.config.write().await.stall_monitor_enabled = true;
        let back =
            run_stall_check_at(&state, &mut tracker, future + chrono::Duration::minutes(16)).await;
        assert_eq!(back.suspected.len(), 1, "a new window reports again");
        assert_eq!(board.all_messages().await.len(), 2, "one report per window");
    }

    #[tokio::test]
    async fn a_board_reachable_from_both_maps_is_scanned_once() {
        let board_id = "ses_stall_dedupe";
        let (state, board) = state_with_worker(board_id).await;
        // The session map and the board map hold the same board; a second
        // alias under a run id must not turn one worker into two.
        state
            .swarm_boards
            .write()
            .await
            .insert("run_alias".to_string(), board.clone());

        let boards = live_boards(&state).await;
        assert_eq!(boards.len(), 1, "one board, one entry");
        assert_eq!(boards[0].0, board_id, "the session id wins: a Warning needs it");

        let workers = collect_active_workers(&state).await;
        assert_eq!(workers.len(), 1, "one worker, not one per board key");
        assert_eq!(workers[0].board_id, board_id);
    }

    #[tokio::test]
    async fn a_worker_inside_a_tool_call_is_not_flagged_as_stalled() {
        let board_id = "ses_stall_tool";
        let (state, board) = state_with_worker(board_id).await;
        // What swarm_tools stamps on the handle at tool start.
        board
            .update_subagent_status("sub_1", "running", Some("Running bash (cargo test)".into()))
            .await;
        let workers = collect_active_workers(&state).await;
        assert_eq!(workers.len(), 1);
        assert!(
            workers[0].tool_in_flight,
            "the swarm's running-tool line is the evidence"
        );

        let mut tracker = StallTracker::default();
        let scan =
            run_stall_check_at(&state, &mut tracker, Local::now() + chrono::Duration::minutes(20))
                .await;
        assert!(scan.suspected.is_empty(), "a call in flight is activity");
        assert!(board.all_messages().await.is_empty(), "nothing is posted about it");
        assert_eq!(tracker.flagged_count(), 0);
    }

    #[tokio::test]
    async fn a_shutdown_while_a_summary_is_in_flight_returns_promptly() {
        let stop = Arc::new(Notify::new());
        let waiter = stop.clone();
        let task = tokio::spawn(async move {
            let suspects = [suspect()];
            until_shutdown(
                Some(&waiter),
                summarize_with(&SilentModel, &suspects, Duration::from_secs(30)),
            )
            .await
        });
        // Let the summary actually start, then ask the monitor to stop.
        tokio::time::sleep(Duration::from_millis(50)).await;
        stop.notify_one();
        let outcome = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("shutdown must not wait for the model")
            .expect("the summary task must not panic");
        assert!(outcome.is_none(), "a cancelled summary is no summary");
    }

    #[tokio::test]
    async fn the_monitor_stops_when_its_handle_asks() {
        let state = AppState::new(HarnessConfig::default());
        let monitor = spawn(Arc::new(state));
        monitor.shutdown();
        tokio::time::timeout(Duration::from_secs(2), monitor.wait())
            .await
            .expect("the monitor must stop on shutdown, not wait out its interval");
    }

    #[tokio::test]
    async fn the_check_wakes_every_five_minutes_and_skips_missed_ticks() {
        let ticker = check_interval();
        assert_eq!(
            ticker.period(),
            Duration::from_secs(5 * 60),
            "the directive's */5 cadence"
        );
        assert_eq!(
            ticker.missed_tick_behavior(),
            tokio::time::MissedTickBehavior::Skip,
            "a slow pass skips, it does not burst"
        );
    }

    #[tokio::test]
    async fn one_pass_flags_a_stalled_handle_once_and_clears_it_on_progress() {
        let board_id = "ses_stall_pass";
        let (state, board) = state_with_worker(board_id).await;
        let now = Local::now();
        let future = now + chrono::Duration::minutes(16);
        let mut tracker = StallTracker::default();

        // One pass = one scan = one message + one Warning.
        let first = run_stall_check_at(&state, &mut tracker, future).await;
        assert_eq!(first.suspected.len(), 1);
        let messages = board.all_messages().await;
        assert_eq!(messages.len(), 1, "exactly one board message for one stall");
        assert_eq!(messages[0].sender, "stall_monitor");
        // Compare against the idle the scan reported, not a literal "16m":
        // registration and `now` are a few milliseconds apart, and on a loaded
        // machine that can tip the truncated seconds past 960.
        let expected_idle = crate::automation::humanize_secs(first.suspected[0].idle_secs);
        assert!(
            messages[0]
                .content
                .contains(&format!("stall suspected: sub_1 (verifier) idle {expected_idle}")),
            "unexpected message: {}",
            messages[0].content
        );
        {
            let lock = state.sessions.read().await;
            let session = lock.get(board_id).expect("session survives");
            assert!(
                session.history.iter().any(|e| matches!(
                    e,
                    HarnessEvent::Warning { message } if message.contains("stall suspected")
                )),
                "the stall must surface as a Warning: {:?}",
                session.history
            );
        }

        // The next pass in the same window is silent.
        let second = run_stall_check_at(&state, &mut tracker, future + chrono::Duration::minutes(5)).await;
        assert!(second.suspected.is_empty(), "not every five minutes");
        assert_eq!(board.all_messages().await.len(), 1);

        // Progress: a status update moves the stamp, and the flag clears.
        board
            .update_subagent_status("sub_1", "running", Some("halfway".into()))
            .await;
        let cleared = run_stall_check_at(&state, &mut tracker, Local::now()).await;
        assert!(cleared.suspected.is_empty());
        assert_eq!(cleared.cleared.len(), 1);
        assert_eq!(tracker.flagged_count(), 0);
        assert_eq!(board.all_messages().await.len(), 1, "clearing posts nothing");
    }

    /// A model that answers with two lines and one stream delta.
    struct OneLineModel;

    #[async_trait::async_trait]
    impl ModelAdapter for OneLineModel {
        async fn stream_completion(
            &self,
            _messages: &[ChatMessage],
            _tools: &serde_json::Value,
            event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            let _ = event_tx
                .send(HarnessEvent::MessageDelta {
                    delta: "sub_1 looks wedged".into(),
                })
                .await;
            Ok(ModelTurnResult {
                content: Some("sub_1 looks wedged in a tool call\nsecond line is dropped".into()),
                ..Default::default()
            })
        }
    }

    fn suspect() -> Suspect {
        Suspect {
            board_id: "ses_a".to_string(),
            subagent_id: "sub_1".to_string(),
            role: "verifier".to_string(),
            idle_secs: 16 * 60,
        }
    }

    #[tokio::test]
    async fn the_optional_summary_is_one_line_and_only_with_a_model() {
        let suspects = vec![suspect()];

        let line = summarize_with(&OneLineModel, &suspects, Duration::from_secs(30))
            .await
            .expect("a summary");
        assert_eq!(line, "sub_1 looks wedged in a tool call", "only the first line is kept");

        // No model named: no call, no summary - the deterministic path stands alone.
        let mut cfg = HarnessConfig::default();
        cfg.stall_monitor_model.clear();
        assert!(model_summary(&cfg, &suspects).await.is_none());
    }

    fn suspect_on(board: &str, id: &str) -> Suspect {
        Suspect {
            board_id: board.to_string(),
            subagent_id: id.to_string(),
            role: "verifier".to_string(),
            idle_secs: 16 * 60,
        }
    }

    #[test]
    fn suspects_are_grouped_by_their_own_board() {
        let groups = suspects_by_board(&[
            suspect_on("ses_a", "sub_a1"),
            suspect_on("ses_b", "sub_b1"),
            suspect_on("ses_a", "sub_a2"),
        ]);
        assert_eq!(groups.len(), 2, "two boards, two groups");
        assert_eq!(groups[0].0, "ses_a");
        assert_eq!(
            groups[0]
                .1
                .iter()
                .map(|s| s.subagent_id.as_str())
                .collect::<Vec<_>>(),
            vec!["sub_a1", "sub_a2"],
            "first-seen order, only its own workers"
        );
        assert_eq!(groups[1].0, "ses_b");
        assert_eq!(groups[1].1.len(), 1);
    }

    /// A model that answers with the suspect list it was given.
    struct EchoModel;

    #[async_trait::async_trait]
    impl ModelAdapter for EchoModel {
        async fn stream_completion(
            &self,
            messages: &[ChatMessage],
            _tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            let content = messages
                .iter()
                .rev()
                .find(|m| m.role == "user")
                .and_then(|m| m.content.clone());
            Ok(ModelTurnResult {
                content,
                ..Default::default()
            })
        }
    }

    #[tokio::test]
    async fn a_board_summary_is_asked_about_its_own_workers_only() {
        let groups = suspects_by_board(&[
            suspect_on("ses_a", "sub_a"),
            suspect_on("ses_b", "sub_b"),
        ]);
        for (board, own) in groups {
            let line = summarize_with(&EchoModel, &own, Duration::from_secs(1))
                .await
                .expect("a line");
            assert!(
                line.contains(&format!("on board {board}")),
                "{board}'s summary must name its own board: {line}"
            );
            for other in ["ses_a", "ses_b"] {
                if other != board {
                    assert!(
                        !line.contains(other),
                        "another board leaked into {board}'s summary: {line}"
                    );
                }
            }
        }
    }

    /// A model that never answers: only the timeout can end the call.
    struct SilentModel;

    #[async_trait::async_trait]
    impl ModelAdapter for SilentModel {
        async fn stream_completion(
            &self,
            _messages: &[ChatMessage],
            _tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            std::future::pending::<()>().await;
            unreachable!("pending never resolves")
        }
    }

    #[tokio::test]
    async fn a_summary_that_never_answers_is_abandoned() {
        // The outer timeout is the test's own guard: with the inner bound
        // missing this would hang the suite, so fail at five seconds instead.
        let bounded = tokio::time::timeout(
            Duration::from_secs(5),
            summarize_with(&SilentModel, &[suspect()], Duration::from_millis(50)),
        )
        .await;
        assert!(matches!(bounded, Ok(None)), "a timed-out call is no summary: {bounded:?}");
    }

    /// A model with one canned outcome: an error, or this content.
    struct CannedModel {
        content: Option<String>,
        error: bool,
    }

    #[async_trait::async_trait]
    impl ModelAdapter for CannedModel {
        async fn stream_completion(
            &self,
            _messages: &[ChatMessage],
            _tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            if self.error {
                return Err("provider down".to_string());
            }
            Ok(ModelTurnResult {
                content: self.content.clone(),
                ..Default::default()
            })
        }
    }

    #[tokio::test]
    async fn a_summary_error_or_empty_answer_is_no_summary() {
        let suspects = vec![suspect()];
        let limit = Duration::from_secs(1);
        for (model, why) in [
            (
                CannedModel { content: None, error: true },
                "a provider error",
            ),
            (
                CannedModel { content: Some("   \n\t ".to_string()), error: false },
                "blank content",
            ),
            (CannedModel { content: None, error: false }, "no content"),
        ] {
            assert!(
                summarize_with(&model, &suspects, limit).await.is_none(),
                "{why} must yield no summary"
            );
        }
    }

    #[tokio::test]
    async fn a_chatty_summary_is_capped_to_one_short_line() {
        let long = format!("first line {}\nsecond line", "x".repeat(STALL_SUMMARY_MAX_CHARS));
        let line = summarize_with(
            &CannedModel { content: Some(long), error: false },
            &[suspect()],
            Duration::from_secs(1),
        )
        .await
        .expect("a summary");
        assert_eq!(line.chars().count(), STALL_SUMMARY_MAX_CHARS);
        assert!(line.starts_with("first line "));
    }

    /// A model that leaves a task holding a sender clone behind.
    struct LeakySenderModel;

    #[async_trait::async_trait]
    impl ModelAdapter for LeakySenderModel {
        async fn stream_completion(
            &self,
            _messages: &[ChatMessage],
            _tools: &serde_json::Value,
            event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            let held = event_tx.clone();
            tokio::spawn(async move {
                let _held = held;
                std::future::pending::<()>().await;
            });
            Ok(ModelTurnResult {
                content: Some("still summarised".to_string()),
                ..Default::default()
            })
        }
    }

    #[tokio::test]
    async fn a_leaked_sender_cannot_hold_the_monitor_hostage() {
        let line = tokio::time::timeout(
            Duration::from_secs(2),
            summarize_with(&LeakySenderModel, &[suspect()], Duration::from_secs(30)),
        )
        .await
        .expect("the drain wait is bounded once the call is over")
        .expect("the answer is still kept");
        assert_eq!(line, "still summarised");
    }

    #[test]
    fn a_corrupt_progress_stamp_is_never_a_stall() {
        let good = "2026-12-12T12:00:00+01:00";
        assert_eq!(progress_stamp(good, "garbage"), parse_progress(good));
        // An old persisted handle predates updated_at: created_at is all it has.
        assert_eq!(progress_stamp("", good), parse_progress(good));
        // Garbage on the real stamp is no evidence, even when created_at parses.
        assert_eq!(progress_stamp("not a time", good), None);
        assert_eq!(progress_stamp("", "also garbage"), None);
    }
}
