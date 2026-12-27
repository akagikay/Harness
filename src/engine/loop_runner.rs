use futures_util::future::join_all;
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use sysinfo::{Pid, System};
use tokio::sync::{mpsc, oneshot};

use crate::config::{HarnessConfig, PermissionLevel};
use crate::engine::context::{ChatAttachment, ChatMessage, ConversationContext};
use crate::engine::events::HarnessEvent;
use crate::engine::recovery;
use crate::models::openai_client::{is_partial_stream_error, IdleDeadline, MODEL_CALL_DEADLINE_AT};
use crate::models::ModelAdapter;
use crate::plugins::contract::{ToolContract, ToolPermission};
use crate::plugins::{PluginRegistry, SessionToolContext};
use crate::state::AppState;

static PERM_SEQ: AtomicU64 = AtomicU64::new(1);

/// The RSI protocol nudge, injected as a system message when a finished round
/// has no `rsi-report` yet. It names the block and the order (report first,
/// then the next round) because the model can otherwise keep working and never
/// close the round.
const RSI_REPORT_NUDGE: &str = "[RSI PROTOCOL] Round report missing. Emit the `rsi-report` block for the finished round with its measured statistics NOW, before any other tool call. Do not start the next round without it.";

/// How many nudges one round boundary may earn. A model that never reports
/// must not keep the turn alive forever: after this many the turn completes
/// with a warning naming the missing report (the empty-reply precedent).
const RSI_MAX_ROUND_NUDGES: usize = 3;

/// How many times a TRANSIENT model failure is retried before it becomes fatal.
///
/// This was 1 - one retry on top of the client's own one, at a fixed 1.5 s. The
/// benchmark endpoint for the key this project runs its A/B on enforces a
/// CONCURRENCY limit of 3 and answers 429 with `isRetryable: true` the moment
/// anything else in flight already holds a slot, which on a machine that is also
/// running two subagents against the same key is most of the time. Two attempts
/// at 1.5 s against a limit that clears on the order of seconds is not a retry
/// policy; it is a way of turning a queue into a crash.
///
/// A rate limit is the one transient failure where waiting is the CORRECT
/// answer: the request was not rejected for anything about it, it was rejected
/// for the company it was keeping. So it gets more attempts AND a growing wait,
/// up to a cap, so a session being starved still says so in finite time.
const MAX_MODEL_RETRIES: usize = 5;
/// Where the doubling starts. Small enough that a genuine blip is invisible.
const TRANSIENT_BACKOFF_BASE_MS: u64 = 1_500;
/// Where it stops, so a starved session fails in tens of seconds rather than
/// minutes. Past this the operator would rather see the error.
const TRANSIENT_BACKOFF_CAP_MS: u64 = 20_000;
/// A rate limit gets a longer first wait than a 502, because a concurrency
/// slot is held by the other requests the operator already has running, and
/// those end on their own schedule rather than immediately.
const RATE_LIMIT_BACKOFF_BASE_MS: u64 = 4_000;

/// One idle window for a single model call, shared by both retry layers.
///
/// The client retries transient HTTP failures on its own and the runner retries
/// the call again, so a persistent 429 with a `Retry-After` could keep one
/// model call alive for minutes - each layer spending its own budget and
/// multiplying the other's. The runner scopes this window around the call
/// (`MODEL_CALL_DEADLINE_AT`) and the client clamps its retry sleeps to it, so
/// the total is bounded rather than hoped for.
///
/// The cut is on SILENCE, not elapsed time: [`stream_with_deadline`] re-arms
/// its watchdog on every streamed event, so a call that is still generating -
/// thinking tokens, content, tool arguments - is never cut however long it
/// runs, and a stream that goes quiet for a full window was wedged. The window
/// has been raised twice because the same failure mode kept biting: measured on
/// a real endpoint under load, a busy provider can answer with retryable errors
/// (429/5xx) for over a minute and a 60s budget turned a working turn into
/// "retry budget spent" at turn 20 of a benchmark run; then reasoning models
/// arrived, and the old 180s TOTAL cap cut live generations mid-thought
/// ("...without a completed reply" while deltas were still arriving) and long
/// content and tool-writing turns. Ten minutes of silence is a dead stream, not
/// a slow one.
const MODEL_CALL_DEADLINE: Duration = Duration::from_secs(600);

/// The permission wait. Three surfaces must agree on this number: the
/// engine's timeout here, the web's "timed out after Ns" label, and the
/// native card's label. Change one and the other two start lying.
pub const PERMISSION_TIMEOUT_SECS: u64 = 120;

/// Append the turn's own task to the message list, unless it is already there.
///
/// `begin_turn_with_command_and_attachments` now pushes the user's prompt into
/// `session.llm_messages` at turn start so a recovered turn still has its task,
/// and `prior_messages` is a clone of that. The runner then pushed it AGAIN -
/// two identical user messages at the end of every request, which
/// `the_standing_goal_is_one_banner_at_a_fixed_depth` caught
/// immediately: the penultimate message was the turn's prompt rather than the
/// goal banner, because there were two of them.
///
/// So the push is conditional: if the messages already end with this task, the
/// turn is already in the list and appending again would send it twice.
fn push_turn_task(messages: &mut Vec<ChatMessage>, task: &str, attachments: &[ChatAttachment]) {
    if task.trim().is_empty() && attachments.is_empty() {
        return;
    }
    // Identity is the WHOLE message: the same words with new attachments are a
    // new turn. Comparing only the text dropped the attachments whenever the
    // previous turn ended right after an identical prompt (a failed turn leaves
    // exactly that), and the model then answered about files it never received.
    let already = messages.last().is_some_and(|m| {
        m.role == "user" && m.content.as_deref() == Some(task) && m.attachments.as_slice() == attachments
    });
    if already {
        return;
    }
    messages.push(ChatMessage::user_with_attachments(task, attachments.to_vec()));
}

/// How long to wait before transient retry `attempt` (1-based).
///
/// Exponential from a base, capped, and with a rate limit starting higher than
/// a gateway error: 429 usually means "we are already running three of yours",
/// which clears when one of them finishes, whereas 502/503/504 usually means
/// the endpoint is restarting and clears whenever it clears.
///
/// The cap is what keeps this honest. Doubling without one turns a persistent
/// outage into a session that hangs for minutes on end while looking like it is
/// still working.
fn transient_backoff_ms(attempt: usize, err: &str) -> u64 {
    // `attempt` is 1 on the first retry, so the first wait is the base itself.
    let n = attempt.saturating_sub(1);
    let is_rate_limit = {
        let lower = err.to_ascii_lowercase();
        lower.contains("429") || lower.contains("rate limit") || lower.contains("too many requests")
    };
    let base = if is_rate_limit {
        RATE_LIMIT_BACKOFF_BASE_MS
    } else {
        TRANSIENT_BACKOFF_BASE_MS
    };
    // `1u64 << n` saturates in practice: n is bounded by MAX_MODEL_RETRIES, and
    // shifting by >= 64 would panic, so it is clamped rather than assumed.
    let factor = 1u64.checked_shl(n as u32).unwrap_or(u64::MAX);
    base.saturating_mul(factor).min(TRANSIENT_BACKOFF_CAP_MS)
}

/// The wait a retry may still take: the backoff, clamped to what is left of
/// the model call's silence window. `None` means the budget is spent and the
/// call must fail now instead of sleeping again.
fn retry_wait_within(backoff: Duration, idle: &IdleDeadline) -> Option<Duration> {
    let remaining = idle.remaining();
    if remaining.is_zero() {
        None
    } else {
        Some(backoff.min(remaining))
    }
}

/// Marker for a model call cut off by its own silence window.
///
/// Deliberately refused by [`plan_model_retry`]: the call may already have
/// streamed part of an answer into the transcript, and a retry would re-stream
/// the whole prefix into the same bubble. A silence window is a bound, not a
/// hiccup.
const MODEL_DEADLINE_ERROR: &str = "Model call deadline exceeded";

/// One model call's measured usage, in the shape the Stats graph needs it.
///
/// This is a per-call record, not an average: `prompt_tokens` IS the context
/// the call was made at, so the graph can scale on it, `ttft_ms` is that
/// call's prefill time, and `total_ms` bounds its decode. It is serde-ready
/// because its destination is the turn's usage event; `ttft_ms` carries
/// `#[serde(default)]` so a payload recorded before the field existed loads
/// as "unmeasured" (0), never as an instant prefill.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct TurnUsageSample {
    /// Request sent -> first content/reasoning delta. 0 means unmeasured:
    /// the call streamed no delta, and a total duration is NOT a prefill.
    #[serde(default)]
    pub ttft_ms: u64,
    /// Request sent -> the call returned.
    pub total_ms: u64,
    /// The request's size - also the context the sample was taken at.
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub cached_tokens: usize,
}

impl TurnUsageSample {
    /// Prompt tokens per second of prefill.
    ///
    /// `None` when nothing was measured - no first delta (`ttft_ms == 0`) or
    /// no prompt tokens. A zero rate would draw a point at the origin and
    /// claim the model prefilled instantly or for free.
    pub fn prefill_tok_s(&self) -> Option<f64> {
        if self.ttft_ms == 0 || self.prompt_tokens == 0 {
            return None;
        }
        Some(self.prompt_tokens as f64 * 1000.0 / self.ttft_ms as f64)
    }

    /// Completion tokens per second of decode - everything after the first
    /// token. The 1 ms floor only keeps a same-millisecond call from dividing
    /// by zero; it is a bound, not a claim about speed.
    pub fn decode_tok_s(&self) -> Option<f64> {
        if self.ttft_ms == 0 || self.completion_tokens == 0 {
            return None;
        }
        let decode_ms = self.total_ms.saturating_sub(self.ttft_ms).max(1);
        Some(self.completion_tokens as f64 * 1000.0 / decode_ms as f64)
    }
}

/// What one model call measured about itself.
#[derive(Debug, Clone, Copy, Default)]
struct CallTiming {
    /// `None` when the call streamed no content/reasoning delta.
    ttft: Option<Duration>,
    total: Duration,
}

impl CallTiming {
    fn sample(
        &self,
        prompt_tokens: usize,
        completion_tokens: usize,
        cached_tokens: usize,
    ) -> TurnUsageSample {
        TurnUsageSample {
            ttft_ms: self.ttft.map(|d| d.as_millis() as u64).unwrap_or(0),
            total_ms: self.total.as_millis() as u64,
            prompt_tokens,
            completion_tokens,
            cached_tokens,
        }
    }
}

/// Stamp the first content/reasoning delta of one call.
///
/// Tool-call events do not count: a tool call being written is not the
/// model's answer being generated, and a tool-call-only reply has no prefill
/// to graph.
fn note_first_delta(first: &mut Option<Instant>, event: &HarnessEvent) {
    if first.is_none()
        && matches!(
            event,
            HarnessEvent::MessageDelta { .. } | HarnessEvent::ThoughtDelta { .. }
        )
    {
        *first = Some(Instant::now());
    }
}

/// How many events may queue between the model and the turn's sink while one
/// call streams. The sink is the same one the runner writes to, so this only
/// has to absorb a burst of deltas between two of its sends.
const MODEL_EVENT_PROXY_DEPTH: usize = 64;

/// One model call under the shared idle deadline, timed.
///
/// The bound is a window of SILENCE, not an elapsed-time cap: the call is
/// cut only when no event arrives for [`MODEL_CALL_DEADLINE`], and every
/// forwarded event pushes the cut out again. A call that is still generating -
/// thinking tokens, content, tool arguments - runs as long as it keeps
/// producing events; a stream that wedges fails instead of hanging the session.
/// The old total cap cut live generations mid-thought; this does not.
///
/// `MODEL_CALL_DEADLINE_AT` carries the same sliding clock to the client, so
/// its retry sleeps clamp to what is left of the silence window instead of
/// spending a budget of their own.
///
/// The returned [`CallTiming`] is the Stats graph's half of the call: prefill
/// is request sent -> first content/reasoning delta, decode is everything
/// after it. The adapter owns its event sender and the runner never sees
/// those events, so the call streams through a proxy that forwards them here
/// and stamps the first delta on the way. Forwarding happens inline, in the
/// same select as the call, so no delta can arrive after the call's result
/// and none is lost when it ends - the idle cut drains what is already queued
/// before its error surfaces too.
async fn stream_with_deadline(
    model: &dyn ModelAdapter,
    messages: &[ChatMessage],
    tools: &serde_json::Value,
    event_tx: &mpsc::Sender<HarnessEvent>,
    idle: &IdleDeadline,
) -> Result<(crate::models::ModelTurnResult, CallTiming), String> {
    if idle.expired() {
        return Err(MODEL_DEADLINE_ERROR.to_string());
    }
    let (model_tx, mut model_rx) = mpsc::channel(MODEL_EVENT_PROXY_DEPTH);
    let started = Instant::now();
    let mut first_delta: Option<Instant> = None;

    MODEL_CALL_DEADLINE_AT
        .scope(idle.clone(), async {
            let fut = model.stream_completion(messages, tools, &model_tx);
            tokio::pin!(fut);
            // The watchdog enforcing the silence window: re-armed every
            // iteration from the shared clock, so after an event it gets a
            // fresh full window. There is no elapsed-time cap around it - the
            // window is the bound. Re-creating it each iteration (rather than
            // resetting one in place) sidesteps re-arm races: a fresh sleep is
            // always polled from a clean state.
            let result = loop {
                let mut sign_of_life = false;
                // Re-armed every iteration from the shared clock: after an
                // event the clock was reset to a full window, so this arm is
                // the window the watchdog actually enforces.
                let armed = idle.remaining();
                let watchdog = tokio::time::sleep(armed);
                tokio::pin!(watchdog);
                tokio::select! {
                    // Biased so a ready event always beats the watchdog: a cut
                    // at the boundary must never fire while the channel still
                    // holds deltas. A completed call beats the watchdog too.
                    biased;
                    event = model_rx.recv() => {
                        if let Some(event) = event {
                            note_first_delta(&mut first_delta, &event);
                            // A closed sink is the turn's problem, not the call's:
                            // keep draining so the model never blocks on a dead UI.
                            let _ = event_tx.send(event).await;
                            sign_of_life = true;
                        }
                    }
                    result = &mut fut => break result,
                    _ = &mut watchdog => break Err(format!(
                        "{} after {}s of silence without a completed reply",
                        MODEL_DEADLINE_ERROR,
                        armed.as_secs()
                    )),
                }
                if sign_of_life {
                    idle.reset();
                }
            };
            // Everything the model sent before returning is already queued:
            // forward it before the caller sees the result - the idle cut
            // included, so the last deltas are not lost with the error.
            while let Ok(event) = model_rx.try_recv() {
                note_first_delta(&mut first_delta, &event);
                let _ = event_tx.send(event).await;
            }
            result
        })
        .await
        .map(|turn| {
            (
                turn,
                CallTiming {
                    ttft: first_delta.map(|at| at.saturating_duration_since(started)),
                    total: started.elapsed(),
                },
            )
        })
}

/// Decide the next model retry: the attempt number about to start and how long
/// to wait for it. `None` means fail now.
///
/// One place decides, so every refusal reason is enforced together: a partial
/// stream (a retry would duplicate the answer), a spent deadline, a
/// non-transient error, or spent attempts. The deadline case used to be
/// `unwrap_or_default()`, which announced "retrying in 0.0s" and a
/// `ModelRetryScheduled` event and then failed at the top of the loop anyway.
fn plan_model_retry(
    attempt: usize,
    max_retries: usize,
    err: &str,
    idle: &IdleDeadline,
) -> Option<(usize, Duration)> {
    if err.starts_with(MODEL_DEADLINE_ERROR)
        || attempt >= max_retries
        || is_partial_stream_error(err)
        || !is_transient_model_error(err)
    {
        return None;
    }
    let next = attempt + 1;
    let wait = retry_wait_within(
        Duration::from_millis(transient_backoff_ms(next, err)),
        idle,
    )?;
    Some((next, wait))
}

/// Detect the harness's own system prompt so a resumed session can replace it
/// with a freshly built one instead of stacking a duplicate.
///
/// Recognises the current prefix and the historical ones, so sessions persisted
/// by older builds still refresh cleanly.
fn is_harness_system_prompt(content: &str) -> bool {
    const PREFIXES: [&str; 3] = [
        "You are Harness, an autonomous agent runtime",
        "You are an autonomous agent runtime",
        "You are an autonomous agent runtime powered by",
    ];
    PREFIXES.iter().any(|p| content.starts_with(p))
}

/// A stable 64-bit fingerprint (FNV-1a) of the given bytes.
///
/// Used by the `HARNESS_PREFIX_PROBE` diagnostic to compare request
/// prefixes across turns without emitting the conversation itself.
/// FNV-1a is hand-rolled because it is stable across Rust versions and
/// processes - unlike `DefaultHasher`, whose algorithm is free to change.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// A deterministic fingerprint of one conversation message: its role and
/// the FNV-1a of its canonical serialization. Two requests that share a
/// prefix share these fingerprints exactly, message for message - which
/// is what makes a moved or rewritten message visible across turns.
fn message_fingerprint(msg: &crate::engine::context::ChatMessage) -> String {
    let canonical = serde_json::to_string(msg).unwrap_or_default();
    format!("{}:{:016x}", msg.role, fnv1a64(canonical.as_bytes()))
}

/// Best-effort human message from a caught panic payload.
fn panic_payload_message(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// The index of the current turn's request in `messages`, if it is still there.
///
/// The request is the user message the turn started with - same text, same
/// attachments - and it must stay out of the fold once enough tool traffic
/// pushes it past the recent window. Newest match wins (a later steer message
/// that repeats the words is more current than the original), and `None` means
/// it is already gone, so there is nothing to pin.
fn turn_request_pin(
    messages: &[ChatMessage],
    task: &str,
    attachments: &[ChatAttachment],
) -> Option<usize> {
    if task.trim().is_empty() && attachments.is_empty() {
        return None;
    }
    messages.iter().rposition(|m| {
        m.role == "user"
            && m.content.as_deref() == Some(task)
            && m.attachments.as_slice() == attachments
    })
}

fn is_transient_model_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    if lower.contains("captcha")
        || lower.contains("verification gate")
        || lower.contains("/sorry/")
        || lower.contains("cannot be bypassed")
    {
        return false;
    }
    [
        "stream read error",
        "error decoding response body",
        "timed out",
        "connection reset",
        "status 429",
        "status 502",
        "status 503",
        "status 504",
        "http request error",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn is_concurrent_safe_tool_call(
    tool_name: &str,
    args: &serde_json::Value,
    contract: Option<&ToolContract>,
) -> bool {
    if matches!(
        tool_name,
        "read_file" | "list_dir" | "grep_search" | "sys_info" | "web_search" | "web_fetch"
    ) {
        return true;
    }
    if tool_name == "swarm_board" {
        let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
        return matches!(action, "read" | "status" | "list_agents" | "list_jobs");
    }
    contract.is_some_and(|c| c.permission_level == ToolPermission::ReadOnly)
}

fn is_mutating_tool_call(tool_name: &str, args: &serde_json::Value) -> bool {
    !is_concurrent_safe_tool_call(tool_name, args, None) && tool_name != "swarm_board"
}

/// Split subagent statuses into (active, finished).
///
/// The list this is fed from is the live registry, not history:
/// `retire_subagent` moves a finished worker to the bounded archive as soon
/// as it completes, so nothing historical is there to inflate the count.
/// "Finished" is the documented terminal set, counted by name - `len - active`
/// also called any unknown status finished, which is a claim about a worker
/// that may never have run.
fn swarm_wait_counts<'a>(statuses: impl IntoIterator<Item = &'a str>) -> (usize, usize) {
    let mut active = 0usize;
    let mut finished = 0usize;
    for status in statuses {
        match status {
            "running" | "waiting" => active += 1,
            "completed" | "stopped" | "failed" => finished += 1,
            _ => {}
        }
    }
    (active, finished)
}

/// Drain the `undo_read` eviction queue, recovering a poisoned lock.
///
/// A tool that panicked while holding this mutex poisons it; the queue's
/// contents are still valid (a `Vec` is not left half-written by a panic), so
/// `unwrap_or_default` silently discarded every eviction the turn had queued.
fn drain_evictions(
    queue: &std::sync::Mutex<Vec<crate::engine::context::ContextEvictionRequest>>,
) -> Vec<crate::engine::context::ContextEvictionRequest> {
    match queue.lock() {
        Ok(mut queued) => queued.drain(..).collect(),
        Err(poisoned) => poisoned.into_inner().drain(..).collect(),
    }
}

fn tool_timeout_secs(
    config: &HarnessConfig,
    tool_name: &str,
    contract: Option<&ToolContract>,
    parsed_args: &serde_json::Value,
) -> u64 {
    let contract_timeout = contract.map(|c| c.timeout_secs).unwrap_or(0);
    match tool_name {
        "invoke_subagent" => config.tool_timeout_secs.max(1800).max(contract_timeout),
        "swarm_board" => config.tool_timeout_secs.max(150).max(contract_timeout),
        "browser_ui" => config.tool_timeout_secs.max(90).max(contract_timeout),
        "bash" => {
            let req = parsed_args
                .get("timeout_secs")
                .and_then(|v| v.as_u64())
                .map(|t| t.clamp(1, 600))
                .unwrap_or(30);
            config.tool_timeout_secs.max(60).max(contract_timeout).max(req + 5)
        }
        _ => config.tool_timeout_secs.max(60).max(contract_timeout),
    }
}

/// The last OS sample of this process, carried between metric updates.
///
/// `sysinfo` reports CPU as a delta against the previous refresh of the same
/// `System`: the first refresh of a process has nothing to subtract and
/// answers 0.0. That zero is "not measured yet", not "no CPU", and the loop
/// used to send it as fact on every `MetricsUpdate` - the UI's "0.0% CPU" was
/// a fabricated constant. Keeping the last sample means the first row still
/// reads 0 (nothing measured yet) but later ones report what the OS said, and
/// a process that briefly disappears from the table keeps its last value
/// instead of being reset to zero.
#[derive(Default)]
struct ProcessMetrics {
    rss_mb: f64,
    cpu_pct: f32,
}

impl ProcessMetrics {
    /// Refresh from the OS. When the process cannot be found both fields keep
    /// their last sample; returns whether it was found.
    fn refresh(&mut self, sys: &mut System, pid: Pid) -> bool {
        if !sys.refresh_process(pid) {
            return false;
        }
        if let Some(process) = sys.process(pid) {
            self.rss_mb = process.memory() as f64 / 1024.0 / 1024.0;
            self.cpu_pct = process.cpu_usage();
        }
        true
    }
}

enum ToolRetryRunResult {
    Completed {
        duration_ms: u64,
        result: Result<String, (String, recovery::ToolErrorDiagnosis)>,
    },
    Cancelled,
}

/// What is left of a tool call's one budget, or `None` once it is spent.
///
/// Kept separate from the call so the bound is testable without a clock: an
/// attempt and a retry pause both ask here, and neither can spend more than
/// the call has left.
fn tool_budget_left(deadline: Instant) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    (!remaining.is_zero()).then_some(remaining)
}

/// The pause before a tool retry, clamped to the call's remaining budget.
/// `None` means the budget is spent and no further attempt can start.
fn tool_retry_pause(deadline: Instant) -> Option<Duration> {
    tool_budget_left(deadline).map(|left| left.min(Duration::from_millis(500)))
}

#[allow(clippy::too_many_arguments)]
async fn execute_tool_with_retries(
    exec_registry: &PluginRegistry,
    tool_contract: Option<&ToolContract>,
    tool_name: &str,
    call_id: &str,
    parsed_args: &serde_json::Value,
    sandbox: &std::path::Path,
    step_tool_ctx: &SessionToolContext,
    cancel_notify: &tokio::sync::Notify,
    event_tx: &mpsc::Sender<HarnessEvent>,
    timeout_secs: u64,
    max_tool_attempts: usize,
) -> ToolRetryRunResult {
    let tool_start = Instant::now();
    // ONE budget for the whole tool call, shared by every attempt - the same
    // shape as the model call's one deadline. Each attempt used to get the
    // full timeout_secs, so a single call could run (1 + max_tool_retries) x
    // timeout_secs while the UI showed one tool row. The retry pause spends
    // the same budget: it is time this call took, not a free gap.
    let tool_deadline = tool_start + Duration::from_secs(timeout_secs);
    let mut final_exec: Result<String, (String, recovery::ToolErrorDiagnosis)> = Err((
        "Tool execution did not run".to_string(),
        recovery::diagnose_tool_error(tool_name, "Tool execution did not run", tool_contract),
    ));

    for attempt in 1..=max_tool_attempts {
        let Some(remaining) = tool_budget_left(tool_deadline) else {
            final_exec = Err((
                format!("Tool '{}' execution timed out after {} seconds", tool_name, timeout_secs),
                recovery::diagnose_tool_error(tool_name, "timed out", tool_contract),
            ));
            break;
        };
        let exec_result = tokio::select! {
            _ = cancel_notify.notified() => {
                return ToolRetryRunResult::Cancelled;
            }
            res = tokio::time::timeout(
                remaining,
                // Isolate a panicking tool so it fails the call, not the process.
                std::panic::AssertUnwindSafe(
                    exec_registry.execute_with_context(
                        tool_name,
                        parsed_args.clone(),
                        sandbox,
                        Some(step_tool_ctx),
                    ),
                )
                .catch_unwind(),
            ) => {
                match res {
                    Ok(Ok(inner)) => inner,
                    Ok(Err(panic)) => Err(format!(
                        "Tool '{}' panicked: {}",
                        tool_name,
                        panic_payload_message(&panic)
                    )),
                    Err(_) => Err(format!("Tool '{}' execution timed out after {} seconds", tool_name, timeout_secs)),
                }
            }
        };

        match exec_result {
            Ok(out) => {
                final_exec = Ok(out);
                break;
            }
            Err(err) => {
                let diagnosis = recovery::diagnose_tool_error(tool_name, &err, tool_contract);
                if diagnosis.is_retryable && attempt < max_tool_attempts {
                    let Some(pause) = tool_retry_pause(tool_deadline) else {
                        // A retry that cannot run is not announced: the row
                        // would count down to an attempt the budget refuses.
                        final_exec = Err((err, diagnosis));
                        break;
                    };
                    let _ = event_tx
                        .send(HarnessEvent::ToolRetryScheduled {
                            call_id: call_id.to_string(),
                            tool: tool_name.to_string(),
                            attempt: attempt + 1,
                            max_attempts: max_tool_attempts,
                            reason: diagnosis.summary.clone(),
                        })
                        .await;

                    tokio::select! {
                        _ = cancel_notify.notified() => {
                            return ToolRetryRunResult::Cancelled;
                        }
                        _ = tokio::time::sleep(pause) => {}
                    }
                    continue;
                }
                final_exec = Err((err, diagnosis));
                break;
            }
        }
    }

    ToolRetryRunResult::Completed {
        duration_ms: tool_start.elapsed().as_millis() as u64,
        result: final_exec,
    }
}

/// Strip an in-flight conversation down to a form every provider accepts.
///
/// The rules, applied to a snapshot taken mid-turn:
/// * an `assistant` message keeps only the `tool_calls` that already have a `tool`
///   reply, and is dropped entirely when none of them do (a dangling pair is a
///   syntax error to a strict provider), and
/// * a `tool` reply with no preceding assistant `tool_calls` is dropped.
///
/// A partially executed batch therefore keeps its answered calls (with their
/// results) instead of losing the whole message. Everything else - system, user,
/// and fully-answered pairs - is preserved verbatim, including order.
pub fn sanitize_checkpoint_messages(messages: &[ChatMessage]) -> Vec<ChatMessage> {
    // Ids that have a reply available.
    let answered: std::collections::HashSet<&str> = messages
        .iter()
        .filter(|m| m.role == "tool")
        .filter_map(|m| m.tool_call_id.as_deref())
        .collect();
    let requested: std::collections::HashSet<&str> = messages
        .iter()
        .filter(|m| m.role == "assistant")
        .filter_map(|m| m.tool_calls.as_ref())
        .flatten()
        .map(|c| c.id.as_str())
        .collect();
    messages
        .iter()
        .filter_map(|m| match m.role.as_str() {
            "assistant" => match &m.tool_calls {
                Some(calls) if !calls.is_empty() => {
                    let kept: Vec<crate::engine::context::ToolCall> = calls
                        .iter()
                        .filter(|c| answered.contains(c.id.as_str()))
                        .cloned()
                        .collect();
                    if kept.is_empty() {
                        // Nothing was executed: the whole message would dangle.
                        None
                    } else {
                        let mut trimmed = m.clone();
                        trimmed.tool_calls = Some(kept);
                        Some(trimmed)
                    }
                }
                _ => Some(m.clone()),
            },
            "tool" => m
                .tool_call_id
                .as_deref()
                .is_some_and(|id| requested.contains(id))
                .then(|| m.clone()),
            _ => Some(m.clone()),
        })
        .collect()
}

pub struct AgentLoopRunner {
    pub session_id: String,
    pub task: String,
    pub config: HarnessConfig,
    pub registry: PluginRegistry,
    pub model: Arc<dyn ModelAdapter>,
    pub sandbox: PathBuf,
    pub state: Option<AppState>,
    pub cancel_notify: Arc<tokio::sync::Notify>,
    pub agent_id: String,
    pub role: Option<String>,
    pub parent_id: Option<String>,
    pub depth: usize,
    pub max_depth: usize,
    pub prior_messages: Vec<ChatMessage>,
    pub task_attachments: Vec<ChatAttachment>,
    pub steer_inbox: Option<Arc<tokio::sync::Mutex<VecDeque<String>>>>,
    /// Modify mode: advertise and execute only the tool-management surface.
    /// A RUNNER flag (not config) because it is per-session and set at turn
    /// setup from the session row.
    pub modify_mode: bool,
    /// RSI report enforcement: true only for a `/rsi` turn. A RUNNER flag
    /// (not config) because it is per-turn, set at turn setup from the
    /// per-iteration `turn_command` snapshot.
    pub rsi_turn: bool,
    /// Optional sink that receives a snapshot of the conversation after every
    /// model round-trip. A turn that dies mid-way (stream error, cancellation,
    /// a bad model reply) still keeps the work it already did: without this the
    /// partial context died with the task, so a follow-up "continue" started
    /// from scratch and the agent forgot its own previous tool calls.
    context_checkpoint: Option<Arc<dyn Fn(Vec<ChatMessage>) + Send + Sync>>,
    /// Every model call's measured usage this run, in order. Shared rather
    /// than owned because the runner is moved into the spawned turn: a caller
    /// clones the handle first and reads the samples after the run.
    usage_samples: Arc<std::sync::Mutex<Vec<TurnUsageSample>>>,
}

impl AgentLoopRunner {
    pub fn new(
        session_id: String,
        task: String,
        config: HarnessConfig,
        registry: PluginRegistry,
        model: Arc<dyn ModelAdapter>,
        state: Option<AppState>,
    ) -> Self {
        let sandbox = config.sandbox_root.clone();
        Self {
            session_id,
            task,
            config,
            registry,
            model,
            sandbox,
            state,
            cancel_notify: Arc::new(tokio::sync::Notify::new()),
            agent_id: "coordinator".to_string(),
            role: None,
            parent_id: None,
            depth: 0,
            max_depth: 2,
            prior_messages: Vec::new(),
            task_attachments: Vec::new(),
            steer_inbox: None,
            modify_mode: false,
            rsi_turn: false,
            context_checkpoint: None,
            usage_samples: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }

    /// A handle to the per-call usage samples this run records.
    ///
    /// Clone it before handing the runner to a spawned task; each entry is one
    /// model call with the context it was taken at and its measured
    /// prefill/decode split.
    pub fn usage_samples(&self) -> Arc<std::sync::Mutex<Vec<TurnUsageSample>>> {
        self.usage_samples.clone()
    }

    /// Register a sync sink for periodic conversation snapshots.
    ///
    /// Called after every model round-trip (and once more before a turn ends),
    /// so even a failed turn leaves a resumable history behind. The closure
    /// must be fast and non-blocking: send it down a channel and drain it in
    /// the caller's event loop.
    pub fn with_context_checkpoint<F>(mut self, sink: F) -> Self
    where
        F: Fn(Vec<ChatMessage>) + Send + Sync + 'static,
    {
        self.context_checkpoint = Some(Arc::new(sink));
        self
    }

    /// Hand the current conversation out to the checkpoint sink, if any.
    ///
    /// The snapshot is sanitized first. The checkpoint fires after every model
    /// round-trip, which includes the moment an assistant message carrying
    /// `tool_calls` has been pushed but the matching `tool` replies have not been
    /// appended yet. Persisting that intermediate state produced a DANGLING pair:
    /// strict providers answer the next request with
    /// `HTTP 400 messages with role 'tool' must be a response to a preceding
    /// message with 'tool_calls'` - and because the bad pair was also written back
    /// to the DB, the session stayed wedged forever. The very feature built to
    /// survive a failed turn was wedging the session in the exact case it was
    /// built for.
    fn checkpoint_context(&self, context: &ConversationContext, generation: u64) {
        if let Some(ref sink) = self.context_checkpoint {
            // The fold generation rides in-band as one extra system message at
            // the tail: the sink's payload is the conversation itself, and
            // `checkpoint_turn_messages` strips the marker before anything is
            // stored. A snapshot taken before a fold must be recognisable as
            // stale when it is finally drained - applying it would revert the
            // folded vector under the already-remapped checkpoints.
            sink(crate::state::stamp_checkpoint_generation(
                sanitize_checkpoint_messages(&context.messages),
                generation,
            ));
        }
    }

    /// Hand a fold this runner just made to the session: move its checkpoints
    /// with the old-to-new map, install the folded vector, and return the new
    /// checkpoint generation.
    ///
    /// Only the runner that owns the session may do this. A subagent runs with
    /// the parent's `session_id` and the shared `AppState`
    /// (`build_local_child_runner` in `plugins::swarm_tools`) but folds a
    /// context of its own - a different vector, with its own system prompt,
    /// task and tool traffic - so applying its map to the parent's
    /// `TurnCheckpoint` list would drop or move boundaries it knows nothing
    /// about. It still folds its own context; it just never touches the
    /// parent's Undo list. The sibling snapshot write has the same ownership
    /// rule through the live-turn guard inside `checkpoint_turn_messages`;
    /// this path is a direct state write, so the depth gate is its guard.
    async fn reconcile_fold_with_session(
        &self,
        kept_index_map: &[Option<usize>],
        folded: &[ChatMessage],
    ) -> Option<u64> {
        if self.depth > 0 || kept_index_map.is_empty() {
            return None;
        }
        let st = self.state.as_ref()?;
        let generation = st
            .apply_fold_to_checkpoints(&self.session_id, kept_index_map, folded)
            .await;
        // The checkpoints now index the FOLDED vector, so the session's copy
        // has to be the folded one too: an Undo landing before the next
        // checkpoint would otherwise truncate the pre-fold vector at a folded
        // offset. Sanitizing is unnecessary - a fold never splits a pair - and
        // the DB write stays debounced.
        st.checkpoint_turn_messages(&self.session_id, &self.cancel_notify, folded.to_vec(), false)
            .await;
        Some(generation)
    }

    /// Persist the swarm read cursor once the context that consumed the
    /// messages is checkpointed.
    ///
    /// Persisting at READ time would mark a message read before it survives
    /// anywhere: a turn that then fails would lose it for good. Saving after
    /// the checkpoint means a failed turn redelivers it instead.
    ///
    /// Only the terminal checkpoint qualifies. Every other checkpoint is a
    /// fire-and-forget `try_send` that a full queue drops, so a cursor saved
    /// beside it could outlive the only copy of the inbox notes it claims were
    /// read. The terminal one is different: the vector it carries is the
    /// turn's return value, which the caller saves regardless of whether the
    /// snapshot made it through the queue.
    async fn persist_board_cursor(&self, seq: usize) {
        if let Some(ref st) = self.state {
            st.set_swarm_inbox_cursor(&self.session_id, &self.agent_id, seq)
                .await;
        }
    }

    pub fn with_cancel_notify(mut self, notify: Arc<tokio::sync::Notify>) -> Self {
        self.cancel_notify = notify;
        self
    }

    pub fn with_sandbox(mut self, sandbox: PathBuf) -> Self {
        self.sandbox = sandbox;
        self
    }

    pub fn with_subagent(
        mut self,
        agent_id: String,
        role: String,
        parent_id: Option<String>,
        depth: usize,
    ) -> Self {
        self.agent_id = agent_id;
        self.role = Some(role);
        self.parent_id = parent_id;
        self.depth = depth;
        self
    }

    pub fn with_prior_messages(mut self, msgs: Vec<ChatMessage>) -> Self {
        self.prior_messages = msgs;
        self
    }

    pub fn with_steer_inbox(
        mut self,
        inbox: Arc<tokio::sync::Mutex<VecDeque<String>>>,
    ) -> Self {
        self.steer_inbox = Some(inbox);
        self
    }

    pub fn with_task_attachments(mut self, attachments: Vec<ChatAttachment>) -> Self {
        self.task_attachments = attachments;
        self
    }

    /// Enter Modify mode for this run: the tool surface is the allowlist.
    pub fn with_modify_mode(mut self, modify: bool) -> Self {
        self.modify_mode = modify;
        self
    }

    /// Enforce the RSI round-report protocol for this run: a round that waited
    /// on or collected swarm workers is not finished until its `rsi-report`
    /// block appears. Depth-0 only - a subagent never reports to the operator.
    pub fn with_rsi_turn(mut self, rsi: bool) -> Self {
        self.rsi_turn = rsi;
        self
    }

    fn check_permission_policy(&self, tool_name: &str, registry: &PluginRegistry) -> PermissionLevel {
        if let Some(contract) = registry.get_contract(tool_name) {
            self.config
                .permissions
                .policy_for_contract(tool_name, &contract.permission_level)
        } else {
            self.config.permissions.for_tool(tool_name)
        }
    }

    fn tool_permission_description(&self, tool: &str, args: &serde_json::Value) -> String {
        match tool {
            "bash" => {
                let cmd = args.get("command").and_then(|c| c.as_str()).unwrap_or("");
                format!("Execute shell command: `{}`", cmd)
            }
            "write_file" => {
                let path = args.get("path").and_then(|p| p.as_str()).unwrap_or("");
                format!("Write/overwrite file: `{}`", path)
            }
            "edit_file" => {
                let path = args.get("path").and_then(|p| p.as_str()).unwrap_or("");
                format!("Edit/patch file: `{}`", path)
            }
            "web_search" => {
                let q = args.get("query").and_then(|q| q.as_str()).unwrap_or("");
                format!("Web search: '{}'", q)
            }
            "web_fetch" => {
                let u = args.get("url").and_then(|u| u.as_str()).unwrap_or("");
                format!("Web fetch: '{}'", u)
            }
            "browser_ui" => {
                let action = args.get("action").and_then(|a| a.as_str()).unwrap_or("inspect");
                let u = args.get("url").and_then(|u| u.as_str()).unwrap_or("");
                format!("Browser UI {} {}", action, u).trim().to_string()
            }
            "invoke_subagent" => {
                let role = args.get("role").and_then(|r| r.as_str()).unwrap_or("batch");
                format!("Spawn subagent(s): {}", role)
            }
            "swarm_board" => {
                let action = args.get("action").and_then(|a| a.as_str()).unwrap_or("read");
                format!("Swarm board: {}", action)
            }
            "create_artifact" => {
                let title = args.get("title").and_then(|t| t.as_str()).unwrap_or("artifact");
                format!("Create artifact: '{}'", title)
            }
            "manage_tools" => {
                let action = args.get("action").and_then(|a| a.as_str()).unwrap_or("list");
                let name = args.get("name").and_then(|n| n.as_str()).unwrap_or("");
                format!("Manage tools ({} {})", action, name).trim().to_string()
            }
            // Round-13 e2e P3: without this arm the approval card read
            // "Execute tool `send_image`" and showed nothing about the picture
            // being sent - the card renders this description and never the args.
            "send_image" => {
                let path = args.get("path").and_then(|p| p.as_str()).unwrap_or("");
                let caption = args.get("caption").and_then(|c| c.as_str()).unwrap_or("");
                if caption.is_empty() {
                    format!("Send image to the user: `{}`", path)
                } else {
                    format!("Send image to the user: `{}` ({})", path, caption)
                }
            }
            "github_link" => {
                let kind = args.get("kind").and_then(|k| k.as_str()).unwrap_or("file");
                let path = args.get("path").and_then(|p| p.as_str()).unwrap_or("");
                if path.is_empty() {
                    format!("Build GitHub {} link", kind)
                } else {
                    format!("Build GitHub {} link: `{}`", kind, path)
                }
            }
            _ => format!("Execute tool `{}`", tool),
        }
    }

    fn build_system_prompt(&self) -> String {
        let skills_snippet = self.config.format_skills_prompt_snippet(&self.sandbox);
        let subagent_note = if self.depth > 0 {
            format!(
                "\nSubagent Identity: id='{}', role='{}', parent='{}', depth={}/{}.\n\
                 Focus strictly on your assigned slice and return a concise, verified result.\n\
                 Peer & Orchestrator Communication: `swarm_board{{action:\"send_message\"}}` reaches the orchestrator or a peer (targets are listed with the board tool below); incoming directed messages arrive automatically before your next turn.",
                self.agent_id,
                self.role.as_deref().unwrap_or("worker"),
                self.parent_id.as_deref().unwrap_or("coordinator"),
                self.depth,
                self.max_depth
            )
        } else {
            String::new()
        };

        let delegation_guidance = if self.depth < self.max_depth && !self.modify_mode {
            "- Parallel Subagents (`invoke_subagent`): For complex multi-file edits, independent research, or parallel verification, spawn specialized subagents (single `role`+`prompt` or a parallel `tasks` array; optional `files` + `include_board: true`; `read_only: true` for safe inspection; background by default with `wait: false`).\n"
        } else {
            ""
        };

        let has_google_ai_search = self
            .registry
            .get_contract("mcp_google_ai_search_search")
            .is_some();
        let google_search_guidance = if has_google_ai_search && !self.modify_mode {
            "- Google AI Grounded Search (`mcp_google_ai_search_search`): Use for AI-synthesized grounded search answers with citations (`mode: \"ai_overview\"` or `\"web\"`), especially when `web_search` or `web_fetch` is blocked or lacks synthesis.\n"
        } else {
            ""
        };
        // Never answer from memory when the tools can check: the model's
        // knowledge may be stale, and one search is cheap next to a confident
        // wrong answer. Only offered when the request actually carries it.
        let google_search_guidance = format!(
            "{google_search_guidance}{}",
            if !self.modify_mode && self.registry.get_contract("web_search").is_some() {
                "- If you don't have information, use web search (`web_search`) - do not answer strictly from your knowledge.\n"
            } else {
                ""
            }
        );

        // In Knowledge mode the local filesystem and shell tools are not sent
        // at all (see `knowledge_section`), so host shell advice would be
        // telling the model to reach for tools it does not have.
        let host_env_line = if self.config.knowledge_only {
            ""
        } else if cfg!(windows) {
            "Host Environment: Windows (PowerShell 5.1 - use ';' instead of '&&'; use `python` NOT `python3` [Windows Store stub fails]; use `write_file`/`edit_file` NOT PowerShell `Out-File`/`Set-Content`)"
        } else {
            "Host Environment: Unix (sh - use `python3` for scripted multi-file parsing)"
        };

        // Advertise exactly the tools that are actually registered AND sent.
        // `bash` is opt-in (it is uncontained), so naming it in the prompt when
        // it is absent would send the model after a tool that cannot run - and
        // the same is true of the mode filters the schema already applies:
        // a max-depth subagent has no `invoke_subagent`, a Knowledge-Work
        // conversation has no filesystem/shell tools, and a Modify-mode session
        // has only the tool-management surface. The prompt used to list every
        // registered contract regardless, so the model was told about tools
        // the request did not carry.
        let tool_list = self
            .registry
            .get_contracts()
            .into_iter()
            // ONE predicate for all three filters, so the precedence is
            // explicit: Modify mode wins over knowledge_only and max-depth -
            // its allowlist is already the stricter, different set, and
            // intersecting with the knowledge filter would drop `manage_tools`
            // and leave the mode with nothing to do.
            .filter(|c| {
                if self.modify_mode {
                    return crate::plugins::is_tool_allowed_in_modify_mode(&c.name);
                }
                if self.depth >= self.max_depth && c.name == "invoke_subagent" {
                    return false;
                }
                if self.config.knowledge_only
                    && !crate::plugins::is_tool_allowed_in_knowledge_mode(&c.name, Some(c))
                {
                    return false;
                }
                true
            })
            .map(|c| format!("`{}`", c.name))
            .collect::<Vec<_>>()
            .join(", ");

        let knowledge_section = if self.config.knowledge_only {
            "\nExecution Mode: Standalone Knowledge-Work Conversation (No Project Workspace attached).\n\
             Local filesystem read, write, edit, and shell tools are DISABLED. Do not attempt to inspect or modify local files or run shell commands. Focus on knowledge synthesis, reasoning, planning, and web/search tools if needed."
        } else {
            ""
        };

        // The Modify-mode section: what exists, and how to leave. Written after
        // `knowledge_section` in the prompt so it wins when both flags are set.
        let modify_section = if self.modify_mode {
            "\nExecution Mode: Modify (tool management only). Only `manage_tools` and `request_mode_switch` are available. Create, inspect and remove custom tools; when the tool work is done, call `request_mode_switch` to return to normal mode and wait for the operator's decision. Do not attempt any other action - no other tools exist in this mode."
        } else {
            ""
        };

        let orchestrator_section = if self.depth == 0 && self.config.orchestrator.enabled && !self.modify_mode {
            let prompt_body = if self.config.orchestrator.system_prompt.trim().is_empty() {
                crate::config::default_orchestrator_system_prompt()
            } else {
                self.config.orchestrator.system_prompt.trim().to_string()
            };
            let remote_servers: Vec<String> = self
                .config
                .servers
                .iter()
                .filter(|s| s.enabled && s.url.starts_with("http"))
                .map(|s| format!("{} ({} -> {})", s.id, s.name, s.url))
                .collect();
            let servers_note = if remote_servers.is_empty() {
                String::new()
            } else {
                format!(
                    "\nAvailable Execution Servers for `invoke_subagent` (`server_id` parameter): {}.",
                    remote_servers.join(", ")
                )
            };
            format!("\n\n{}\n{}", prompt_body, servers_note)
        } else {
            String::new()
        };

        // Knowledge mode has no filesystem tools, so the parallel-call
        // examples must not name them as things to reach for.
        let parallel_examples = if self.config.knowledge_only {
            "Checking ten URLs, fetching five pages, searching three queries"
        } else {
            "Reading ten files, checking five URLs, listing three directories"
        };
        let dependency_example = if self.config.knowledge_only {
            "a `web_fetch` whose URL comes from a `web_search` is a later turn"
        } else {
            "a `write_file` whose content comes from a `read_file` is a later turn"
        };

        format!(
            "You are Harness, an autonomous agent runtime\n\
             Workspace Root: {}\n\
             {}{}{}{}\n\
             Principles & Capabilities:\n\
             1. 'Everything is a Plugin': Utilize {}.\n\
             2. Modular Tool Contracts & Custom Tools (`manage_tools`):\n\
             - Every tool enforces a typed Tool Contract (required/optional fields, constraints, permission tier, expected output, failure modes).\n\
             - `manage_tools` (`list`/`inspect`) shows tool contracts; (`create`/`remove`) registers custom tools in `.harness/tools/` (shell templates or HTTP requests) for repeatable workflows - they hot-reload next turn.\n\
             - Save Context Tokens (`undo_read`): After extracting key lines/facts from large reads or searches, call `undo_read{{mode:\"stale\"|\"paths\"}}` to evict unneeded reads.\n\
             - Standing Goal Lifecycle (`goal_control`): With a `[STANDING GOAL]` active, work toward it; call `goal_control{{action:\"pause\"}}` if strictly blocked on the user, or `goal_control{{action:\"complete\"}}` once verified done.\n\
             3. Collaboration & Orchestration:\n\
             {}- Swarm Message Board (`swarm_board`): Coordinate background agents - `set_title`, `create_job`, `assign_job`, `send_message` (target `coordinator`, a peer id from `list_agents`, or `all`), `post`, `wait` (zero-CPU: `{{action:\"wait\", since:<seq>}}` or `wait_all: true`), `read`, `list_agents`, `status`, `cancel` - with `@mentions` and `#seq` references. A wave is: title, job tags, assign, wait, `complete_job`.\n\
             - Artifacts (`create_artifact`): Save plans, walkthroughs, specs, and reports into `.harness_artifacts/` for the UI Artifact Inspector; subagent artifacts: silent `.harness/scratch/{{session}}/{{subagent}}/`, read there.\n\
             4. Autonomous Browser & Web Verification:\n\
             {}- Whenever you build or modify a web app, page, game, UI, or HTTP server, you MUST verify it interactively in a real browser with `browser_ui` (`navigate`, `snapshot`, `interact`, `debug_audit`, `screenshot`; `storage`/`inspect_dom`/`http_check` when relevant) and zero console/runtime errors BEFORE finishing - NEVER substitute `node -e` or regex checks for browser verification.\n\
             - `browser_ui` supports workspace-relative paths (e.g. `\"index.html\"`) and workspace `file://` URLs via automatic local HTTP serving.\n\
             5. Self-Correction & Resource Efficiency:\n\
             - Diagnose tool errors and adapt; avoid unbounded outputs; keep edits minimal and verified (batch hunks with `edit_file`'s `edits` array; capture repeatable workflows with `create_skill` and `triggers`).\n\
             5a. PARALLEL TOOL CALLS - they are the difference between a fast run and a slow one:\n\
             - When you need several INDEPENDENT results, emit ALL of those calls in ONE response: {parallel_examples}: one message, ten calls.\n\
             - Independent read-only calls run concurrently and cost ONE turn of prompt; a chain of fifty reads issued one at a time re-bills the whole conversation fifty times.\n\
             - Only what depends on a previous result must wait: {dependency_example}. Anything whose arguments you already know goes in this one.\n\
             6. Completion: When the task is accomplished, give a clear, comprehensive final summary without invoking further tools.\n\
             - IF THE TASK NAMES AN OUTPUT FILE, CREATE IT FIRST: the summary describes work already on disk and is no substitute for the file. A task that says \"write `out.json`\" is not accomplished by a chat answer, however correct.\n\
             - Writing the file is the LAST tool call, before the summary. Read it back if the format matters.\n\
             - COMMIT YOUR CHANGES when the repository is the deliverable: a reviewer reads the committed diff, not your working tree, so an uncommitted change can score as no work at all. Commit on a branch when the task asks for one, then summarize.\n\
             {}{}",
            self.sandbox.display(),
            host_env_line,
            subagent_note,
            knowledge_section,
            modify_section,
            tool_list,
            delegation_guidance,
            google_search_guidance,
            orchestrator_section,
            skills_snippet
        )
    }

    async fn drain_steer_inbox(
        &self,
        context: &mut ConversationContext,
        event_tx: &mpsc::Sender<HarnessEvent>,
    ) -> usize {
        let Some(ref inbox) = self.steer_inbox else {
            return 0;
        };
        let drained: Vec<String> = {
            let mut guard = inbox.lock().await;
            guard.drain(..).collect()
        };
        let mut applied = 0usize;
        for s in drained {
            if s.trim().is_empty() {
                continue;
            }
            let _ = event_tx
                .send(HarnessEvent::SteeringApplied { content: s.clone() })
                .await;
            // The steer message is just a user message. It used to carry a
            // "[USER STEERING]:" prefix into the model's context and the
            // transcript, which made a normal send look like a system event
            // and leaked a UI label into the prompt. The operator's own
            // words, nothing else.
            context.messages.push(ChatMessage::user(s));
            applied += 1;
        }
        applied
    }

    pub async fn run(&self, event_tx: mpsc::Sender<HarnessEvent>) -> Result<String, String> {
        self.run_with_messages(event_tx)
            .await
            .map(|(ans, _)| ans)
    }

    pub async fn run_with_messages(
        &self,
        event_tx: mpsc::Sender<HarnessEvent>,
    ) -> Result<(String, Vec<ChatMessage>), String> {
        let start_time = Instant::now();
        // The operator's prompt-cache audit. With HARNESS_PREFIX_PROBE set,
        // every model request prints a fingerprint of its message prefix
        // (system message, tool schema, and one fingerprint per message),
        // so prompt-cache stability can be checked byte-for-byte across
        // turns without emitting the conversation. Off by default; when
        // off, the only cost is this one env lookup per turn.
        let prefix_probe = std::env::var("HARNESS_PREFIX_PROBE")
            .map(|v| !v.trim().is_empty() && v.trim() != "0")
            .unwrap_or(false);
        let mut total_tool_calls = 0;
        let mut total_tokens = 0;
        let mut swarm_exit_nudges = 0usize;
        // RSI enforcement is for the operator-facing turn only: a subagent
        // runs with the parent's runner shape but its own depth, and its
        // rounds are reported by the orchestrator that spawned it.
        let rsi_enforced = self.rsi_turn && self.depth == 0;
        // Wall clock for the current Swarm Guard wait sequence: every 25 s slice
        // reports the elapsed total so the UI shows 42s, not 17s again. Reset
        // when the last worker finishes.
        let mut swarm_guard_started: Option<Instant> = None;
        // The "context budget is unreachable" notice fires once per turn-run, not
        // once per step: the floor does not move, and a repeating warning is
        // noise the user learns to ignore.
        let mut budget_warned = false;

        let _ = event_tx.send(HarnessEvent::SessionStarted {
            session_id: self.session_id.clone(),
            task: self.task.clone(),
        }).await;

        let mut effective_mem = self.config.memory.clone();
        effective_mem.max_context_tokens = crate::models::capabilities::effective_max_context_tokens(
            &self.config.model,
            effective_mem.max_context_tokens,
            effective_mem.auto_detect_context,
            None,
        );

        let mut context = if !self.prior_messages.is_empty() {
            let mut ctx = ConversationContext::from_messages(
                self.prior_messages.clone(),
                self.config.max_tool_output_bytes,
            )
            .with_memory_config(effective_mem.clone());
            let has_base_system = ctx.messages.first().is_some_and(|m| {
                m.role == "system"
                    && m.content
                        .as_deref()
                        .is_some_and(|c| is_harness_system_prompt(c))
            });
            if has_base_system {
                ctx.messages[0] = ChatMessage::system(self.build_system_prompt());
            } else {
                ctx.messages.insert(0, ChatMessage::system(self.build_system_prompt()));
            }
            push_turn_task(ctx.messages.as_mut(), &self.task, &self.task_attachments);
            ctx
        } else {
            let mut ctx = ConversationContext::new(self.config.max_tool_output_bytes)
                .with_memory_config(effective_mem.clone());
            ctx.messages.push(ChatMessage::system(self.build_system_prompt()));
            push_turn_task(ctx.messages.as_mut(), &self.task, &self.task_attachments);
            ctx
        };

        let swarm = match self.state {
            Some(ref st) => Some(st.get_or_create_swarm(&self.session_id).await),
            None => None,
        };
        let pending_context_evictions = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let tool_ctx = SessionToolContext {
            session_id: self.session_id.clone(),
            agent_id: self.agent_id.clone(),
            parent_id: self.parent_id.clone(),
            depth: self.depth,
            max_depth: self.max_depth,
            state: self.state.clone(),
            swarm: swarm.clone(),
            event_tx: Some(event_tx.clone()),
            config: self.config.clone(),
            registry: self.registry.clone(),
            model: self.model.clone(),
            cancel_notify: self.cancel_notify.clone(),
            sandbox_roots: {
                let mut roots = Vec::new();
                if let Some(ref st) = self.state {
                    roots = st.resolve_session_roots(&self.session_id).await;
                }
                if roots.is_empty() {
                    roots.push(self.sandbox.clone());
                }
                // Folders the user explicitly approved outside the project.
                let approved = self.config.extra_access_roots.clone();
                for root in approved {
                    if !roots.iter().any(|r| r == &root) {
                        roots.push(root);
                    }
                }
                roots
            },
            pending_context_evictions: Some(pending_context_evictions.clone()),
        };

        let mut final_answer = String::new();
        let mut consecutive_sig_failures = 0usize;
        let mut last_failed_sig: Option<String> = None;
        let mut consecutive_tool_failures = 0usize;
        let mut last_failed_tool: Option<String> = None;
        let mut repeated_readonly_counts: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut empty_answer_nudged = false;
        // RSI report enforcement. A round boundary (a completed tool batch
        // that waited on or collected swarm workers) opens a round that is
        // not finished until its report appears; `rsi_round_nudges` is the
        // nudge budget for that boundary, refreshed by a report or a new one.
        let mut rsi_rounds_pending = 0usize;
        let mut rsi_round_nudges = 0usize;
        // Denied/timed-out permission requests across the WHOLE turn. This used
        // to live inside the per-step loop below, so the fail-fast cap reset on
        // every model round-trip and a run could ask forever.
        let mut turn_permission_denials = 0usize;
        let mut session_prompt_tokens = 0usize;
        let mut session_completion_tokens = 0usize;
        let mut session_cached_tokens = 0usize;
        // Fold generation of this session, stamped on every mid-turn snapshot
        // so one queued before a fold is dropped when it is finally drained.
        // Read once: the running turn is the only writer while it runs (a
        // subagent's fold is refused by depth, a manual compact by status).
        let mut checkpoint_generation = match &self.state {
            Some(st) => st.checkpoint_generation(&self.session_id).await,
            None => 0,
        };
        // The board cursor is per (session, agent), not per run. It used to be
        // a run-local variable seeded at the board's latest seq, so a worker
        // result posted between two turns - the normal shape of an async
        // subagent - was skipped forever. A cursor the CURRENT board could not
        // have produced (the board was recreated, seqs start over) is ignored.
        let mut board_inbox_seq = match &self.state {
            Some(st) => {
                let persisted = st.swarm_inbox_cursor(&self.session_id, &self.agent_id).await;
                let latest = swarm.as_ref().map(|s| s.latest_seq()).unwrap_or(0);
                persisted.filter(|c| *c <= latest).unwrap_or(0)
            }
            None => swarm.as_ref().map(|s| s.latest_seq()).unwrap_or(0),
        };

        // System monitor for live lightweight metrics (throttled so Windows process queries
        // don't add multi-ms syscall overhead on every rapid tool-call step).
        let mut sys = System::new();
        let pid = Pid::from_u32(std::process::id());
        let mut last_process_refresh: Option<Instant> = None;
        let mut process_metrics = ProcessMetrics::default();
        let mut step = 0usize;

        loop {
            step += 1;
            // Enforce the configured iteration cap (0 = unlimited).
            if self.config.max_iterations > 0 && step > self.config.max_iterations {
                let msg = format!(
                    "Iteration limit reached (max_iterations = {}). Stopping to prevent an unbounded loop.",
                    self.config.max_iterations
                );
                let _ = event_tx
                    .send(HarnessEvent::Error {
                        message: msg.clone(),
                        fatal: true,
                    })
                    .await;
                return Err(msg);
            }
            let _ = event_tx.send(HarnessEvent::IterationStep {
                step,
                max_steps: self.config.max_iterations,
            }).await;

            // Drain any mid-run user steering and incoming swarm board messages before the LLM turn
            self.drain_steer_inbox(&mut context, &event_tx).await;
            if let Some(ref sw) = swarm {
                let (inbox, next_seq) = sw
                    .read_inbox_for(&self.agent_id, self.depth == 0, board_inbox_seq)
                    .await;
                board_inbox_seq = next_seq;
                if !inbox.is_empty() {
                    let mut note = String::from("[SWARM BOARD INBOX]\n");
                    for m in inbox {
                        let tgt = m
                            .target
                            .as_deref()
                            .map(|t| format!(" -> @{}", t))
                            .unwrap_or_default();
                        note.push_str(&format!("#{} [{}{}]: {}\n", m.seq, m.sender, tgt, m.content));
                    }
                    context.messages.push(ChatMessage::user(note.trim_end().to_string()));
                }
            }

            // Hot-reload tool registry each turn so agent-created/removed tools appear immediately
            let active_registry = if let Some(ref st) = self.state {
                st.get_registry_snapshot().await
            } else {
                self.registry.clone()
            };
            let (tools_schema, tools_schema_tokens) = if self.modify_mode {
                // Modify mode owns its surface: bypass the cache keyed on the
                // normal-mode flags, or a previously cached full schema would
                // be handed to the model inside the mode that exists to shrink it.
                active_registry.get_tools_schema_for_modify_mode()
            } else {
                active_registry.get_tools_schema_for_mode_cached(
                    self.depth < self.max_depth,
                    self.config.knowledge_only,
                )
            };

            // Auto-compact conversation memory before each model call when threshold is exceeded.
            //
            // The tool schemas are passed as `extra_tokens`, which is what makes the
            // trigger and the fold target one number: conversation PLUS the payload
            // that rides every request and that compaction cannot shrink. Without it
            // the trigger is measured over the conversation alone, so a short window
            // whose schemas alone eat most of it compacts on an earlier threshold
            // than the meter reports - and at the far end it keeps compacting on
            // every turn for an estimate that never reaches the limit, because the
            // part it cannot reach is the part it never counted.
            // The fold itself is synchronous and can take a moment on a large
            // conversation, and `MemoryCompacted` only arrives AFTER it is done.
            // Announce the phase first (the event sink runs on another task, so
            // it reaches the UI while this task folds) and clear it if nothing
            // was actually folded; otherwise the row would claim compaction
            // that never happened. The trigger math mirrors
            // `trigger_tokens_for`, and a false negative only loses the
            // announcement - the fold and its report are unchanged.
            let compaction_trigger = {
                let max = effective_mem.max_context_tokens.max(1);
                let pct = (effective_mem.auto_compact_threshold_pct as usize).clamp(1, 100);
                (max.saturating_mul(pct) / 100).max(1)
            };
            let compaction_expected = context
                .estimate_tokens()
                .saturating_add(tools_schema_tokens)
                > compaction_trigger;
            if compaction_expected {
                let _ = event_tx
                    .send(HarnessEvent::CompactionPhase {
                        active: true,
                        estimated_tokens: context
                            .estimate_tokens()
                            .saturating_add(tools_schema_tokens),
                    })
                    .await;
            }
            let turn_pins: Vec<usize> = turn_request_pin(
                &context.messages,
                &self.task,
                &self.task_attachments,
            )
            .into_iter()
            .collect();
            if let Some(report) = context
                .compact_if_needed_with_extra_tokens_and_pins(tools_schema_tokens, &turn_pins)
            {
                // A fold rewrote the vector the turn checkpoints index. Move
                // them with it now, while the old-to-new map is in hand: an
                // Undo after this turn must not keep the summary of the turns
                // it is undoing, or cut a tool pair in half. The helper also
                // gates the write on ownership - a subagent folds its own
                // context here, never the parent's Undo list.
                if let Some(generation) = self
                    .reconcile_fold_with_session(&report.kept_index_map, &context.messages)
                    .await
                {
                    checkpoint_generation = generation;
                }
                // If compaction ran and the request is STILL over the configured
                // window once the schemas are counted, the limit is unreachable
                // rather than merely exceeded: the system prompt and the tool
                // list are the floor. Say so once, with the numbers and the two
                // things that actually help, instead of silently shipping a
                // request several times the window the meter reports.
                if !budget_warned {
                    let floor = context.estimate_tokens() + tools_schema_tokens;
                    if floor > effective_mem.max_context_tokens {
                        budget_warned = true;
                        let _ = event_tx
                            .send(HarnessEvent::Warning {
                                message: format!(
                                    "Context budget is unreachable: this session needs about {} tokens \
                                     (system prompt + tools + conversation) but the configured window is \
                                     {}. The system prompt and the tool list cannot be compacted away. \
                                     Raise the context window in Settings, or disable tools you do not need.",
                                    floor, effective_mem.max_context_tokens
                                ),
                            })
                            .await;
                    }
                }
                let _ = event_tx
                    .send(HarnessEvent::MemoryCompacted {
                        before_tokens: report.before_tokens,
                        after_tokens: report.after_tokens,
                        messages_folded: report.messages_folded,
                        reason: "auto_threshold".into(),
                    })
                    .await;
            } else if compaction_expected {
                let _ = event_tx
                    .send(HarnessEvent::CompactionPhase {
                        active: false,
                        estimated_tokens: 0,
                    })
                    .await;
            }

            if prefix_probe {
                // The exact request prefix, as fingerprints. Across turns of
                // one session the `sys` and `tools` fields must never move,
                // and each request's `fps` must be a strict extension of the
                // previous request's - that extension IS the prompt-cache hit.
                let sys_fp = context
                    .messages
                    .first()
                    .map(message_fingerprint)
                    .unwrap_or_else(|| "none".to_string());
                let tools_fp =
                    format!("{:016x}", fnv1a64(tools_schema.to_string().as_bytes()));
                let fps: Vec<String> =
                    context.messages.iter().map(message_fingerprint).collect();
                eprintln!(
                    "[PREFIX-PROBE] step={} msgs={} conv_est={} schema_tokens={} sys={} tools={} fps={}",
                    step,
                    context.messages.len(),
                    context.estimate_tokens(),
                    tools_schema_tokens,
                    sys_fp,
                    tools_fp,
                    fps.join(",")
                );
            }

            // Stream turn from model (with transient retries) or handle user stop
            // cancellation.
            let mut model_attempt = 0usize;
            let max_model_retries = MAX_MODEL_RETRIES;
            // One idle window for this whole model call, shared with the client's
            // own retries through the task-local below.
            let idle = IdleDeadline::new(MODEL_CALL_DEADLINE);

            let (turn_result, turn_timing) = loop {
                if idle.expired() {
                    let msg = format!(
                        "Model call did not complete within its {}s silence budget.",
                        MODEL_CALL_DEADLINE.as_secs()
                    );
                    let _ = event_tx
                        .send(HarnessEvent::Error {
                            message: msg.clone(),
                            fatal: true,
                        })
                        .await;
                    return Err(msg);
                }
                let stream_res = tokio::select! {
                    _ = self.cancel_notify.notified() => {
                        if self.depth == 0 {
                            if let Some(ref sw) = swarm {
                                sw.cancel_all_subagents().await;
                            }
                        }
                        let duration_secs = start_time.elapsed().as_secs_f64();
                        let _ = event_tx.send(HarnessEvent::Warning {
                            message: "Session stopped by user request.".to_string(),
                        }).await;
                        let _ = event_tx.send(HarnessEvent::SessionCompleted {
                            session_id: self.session_id.clone(),
                            final_answer: if final_answer.is_empty() { "(Session stopped by user)".to_string() } else { final_answer },
                            total_steps: step,
                            duration_secs,
                        }).await;
                        return Ok(("(Session stopped by user)".to_string(), context.messages));
                    }
                    res = stream_with_deadline(
                        self.model.as_ref(),
                        &context.messages,
                        &tools_schema,
                        &event_tx,
                        &idle,
                    ) => res,
                };

                match stream_res {
                    Ok((res, timing)) => break (res, timing),
                    Err(err) => {
                        // A retry after deltas were already emitted is not a
                        // retry: the next attempt re-streams the whole answer
                        // into the same bubble and the same history entry, up
                        // to six copies of the prefix. `plan_model_retry`
                        // refuses those (the client marks them), and refuses
                        // when the shared deadline has nothing left to wait.
                        if let Some((next_attempt, wait)) = plan_model_retry(
                            model_attempt,
                            max_model_retries,
                            &err,
                            &idle,
                        ) {
                            model_attempt = next_attempt;
                            let _ = event_tx.send(HarnessEvent::Warning {
                                message: format!(
                                    "Transient model stream error ({}); retrying in {:.1}s (attempt {}/{})...",
                                    err,
                                    wait.as_secs_f64(),
                                    model_attempt + 1,
                                    max_model_retries + 1
                                ),
                            }).await;
                            // The Warning is prose; this is the state a row can
                            // count down. `model_attempt` was just incremented,
                            // so the next attempt is `model_attempt + 1`.
                            let _ = event_tx.send(HarnessEvent::ModelRetryScheduled {
                                attempt: model_attempt + 1,
                                max_attempts: max_model_retries + 1,
                                delay_ms: u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
                                reason: err.to_string(),
                            }).await;
                            tokio::select! {
                                _ = self.cancel_notify.notified() => {
                                    if self.depth == 0 {
                                        if let Some(ref sw) = swarm {
                                            sw.cancel_all_subagents().await;
                                        }
                                    }
                                    let duration_secs = start_time.elapsed().as_secs_f64();
                                    let _ = event_tx.send(HarnessEvent::Warning {
                                        message: "Session stopped by user request.".to_string(),
                                    }).await;
                                    let _ = event_tx.send(HarnessEvent::SessionCompleted {
                                        session_id: self.session_id.clone(),
                                        final_answer: if final_answer.is_empty() { "(Session stopped by user)".to_string() } else { final_answer },
                                        total_steps: step,
                                        duration_secs,
                                    }).await;
                                    return Ok(("(Session stopped by user)".to_string(), context.messages));
                                }
                                _ = tokio::time::sleep(wait) => {}
                            }
                            continue;
                        }
                        // A rejected or missing credential is a SOFT error: the
                        // stream settles normally, no auto-continue retry loop
                        // starts, and the UI points the user at provider
                        // settings instead of declaring the whole task dead.
                        let auth_error =
                            crate::models::openai_client::is_model_auth_error(&err);
                        let message = if auth_error {
                            format!(
                                "The provider rejected the request's credentials. \
                                 Check the API key for this provider in Settings → Providers \
                                 (a blank key is allowed if the endpoint needs none). Detail: {}",
                                err
                            )
                        } else {
                            format!("Model request failed: {}", err)
                        };
                        let _ = event_tx.send(HarnessEvent::Error {
                            message,
                            fatal: !auth_error,
                        }).await;
                        return Err(err);
                    }
                }
            };

            total_tokens += turn_result.estimated_tokens;

            // Calibrate token estimator against actual provider prompt_tokens before pushing the
            // new assistant message (so the ratio reflects the exact prompt just sent).
            if turn_result.prompt_tokens > 0 {
                context.record_provider_prompt_tokens(
                    turn_result.prompt_tokens,
                    tools_schema_tokens,
                );
            }
            // The request's own size, taken BEFORE the reply is pushed. Providers
            // that report no usage used to be charged the estimate of the
            // conversation INCLUDING the assistant reply, so the same tokens
            // were counted once as prompt and once as completion.
            let prompt_estimate = context.estimate_tokens();

            // Push assistant message into context
            context.messages.push(ChatMessage::assistant(
                turn_result.content.clone(),
                turn_result.reasoning_content.clone(),
                if turn_result.tool_calls.is_empty() { None } else { Some(turn_result.tool_calls.clone()) },
            ));
            // Snapshot the turn so far when there are no pending tool calls; when tool calls are
            // present, `sanitize_checkpoint_messages` would strip the unanswered assistant call
            // anyway, and the post-tool checkpoint at the end of the round saves the complete pair.
            if turn_result.tool_calls.is_empty() {
                self.checkpoint_context(&context, checkpoint_generation);
            }

            if let Some(ref c) = turn_result.content {
                final_answer = c.clone();
            }
            // A ```rsi-report block in the assistant text is the round's exit
            // condition: it closes the pending round and refreshes the nudge
            // budget for the next boundary. Cheap `contains` on this step's
            // final text - the wire format is the opener, not parsed JSON.
            if rsi_enforced
                && turn_result
                    .content
                    .as_deref()
                    .is_some_and(|c| c.contains("```rsi-report"))
            {
                rsi_rounds_pending = 0;
                rsi_round_nudges = 0;
            }
            // Emptiness belongs to THIS reply, not to the run. `final_answer`
            // keeps the last thing the model said - which is what the
            // completion event should carry - but a later step that says
            // nothing must not inherit an earlier answer: that stale text made
            // both the nudge and the empty-answer warning think this turn had
            // answered.
            let turn_empty = turn_result
                .content
                .as_deref()
                .map_or(true, |c| c.trim().is_empty());
            if !turn_empty {
                // One nudge per EMPTY reply, not one per run: a turn that
                // answered and then went silent again earns the same
                // correction it would have earned the first time.
                empty_answer_nudged = false;
            }

            // Emit live metrics (refresh the OS sample at most once every 3s).
            // A refresh is the only thing that moves these numbers: the CPU
            // figure is a delta against the previous one, so reporting it from
            // a fresh sample is what makes it meaningful from the second
            // refresh on - and keeping the last one is what stops a failed
            // lookup from being reported as 0% CPU.
            if last_process_refresh.map_or(true, |t| t.elapsed() >= Duration::from_secs(3)) {
                process_metrics.refresh(&mut sys, pid);
                last_process_refresh = Some(Instant::now());
            }
            let rss_mb = process_metrics.rss_mb;

            let _ = event_tx.send(HarnessEvent::MetricsUpdate {
                rss_memory_mb: rss_mb,
                cpu_usage_pct: process_metrics.cpu_pct,
                total_tokens_est: total_tokens,
                elapsed_secs: start_time.elapsed().as_secs_f64(),
                tool_invocations: total_tool_calls,
            }).await;

            // Context window & token usage calculation
            let turn_prompt = if turn_result.prompt_tokens > 0 {
                turn_result.prompt_tokens
            } else {
                prompt_estimate
            };
            session_prompt_tokens += turn_prompt;
            session_completion_tokens += turn_result.estimated_tokens;
            let turn_cached = turn_result.cached_tokens.min(turn_prompt);
            session_cached_tokens += turn_cached;

            // The per-call sample the Stats graph scales on context. `turn_prompt`
            // is the request's size (the context), the timing is this call's own
            // prefill/decode split, and the rates are derived only from the parts
            // that were actually measured.
            self.usage_samples
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(turn_timing.sample(
                    turn_prompt,
                    turn_result.estimated_tokens,
                    turn_cached,
                ));

            let total_session_tokens = session_prompt_tokens + session_completion_tokens;
            // What the request actually carries: the conversation PLUS the tool
            // schemas that ride every call. The meter used to show the
            // conversation alone, so the number a user compares against the
            // window was short by the whole tool surface.
            let current_ctx = context
                .estimate_tokens()
                .saturating_add(tools_schema_tokens);
            let max_ctx = effective_mem.max_context_tokens.max(1);
            let cache_hit_rate = if session_prompt_tokens > 0 {
                (((session_cached_tokens as f32) / (session_prompt_tokens as f32)) * 100.0)
                    .clamp(0.0, 100.0)
            } else {
                0.0
            };
            let uncached_prompt = session_prompt_tokens.saturating_sub(session_cached_tokens);
            let cost_usd = (uncached_prompt as f64 * 0.00000015)
                + (session_cached_tokens as f64 * 0.000000015)
                + (session_completion_tokens as f64 * 0.00000060);

            let _ = event_tx.send(HarnessEvent::TokenUsageUpdate {
                current_context_tokens: current_ctx,
                max_context_tokens: max_ctx,
                prompt_tokens: session_prompt_tokens,
                completion_tokens: session_completion_tokens,
                total_tokens: total_session_tokens,
                cached_tokens: session_cached_tokens,
                cache_hit_rate_pct: cache_hit_rate,
                estimated_cost_usd: cost_usd,
            }).await;

            // If no tool calls requested, check for late steering, active background swarm workers, or empty-response recovery
            if turn_result.tool_calls.is_empty() {
                if self.drain_steer_inbox(&mut context, &event_tx).await > 0 {
                    continue;
                }
                if self.depth == 0 && swarm_exit_nudges < 24 {
                    if let Some(ref st) = self.state {
                        if let Some(swarm) = st.get_session_swarm(&self.session_id).await {
                            let active = swarm.active_subagent_count().await;
                            if active > 0 {
                                swarm_exit_nudges += 1;
                                // Announce the wait BEFORE going quiet for up
                                // to 25 s: this block can repeat 24 times after
                                // the answer already looks final, and with no
                                // event the UI cannot tell "waiting" from
                                // "hung". The clock spans every slice of this
                                // guard so the row shows 42s, not 17s again.
                                let guard_started =
                                    *swarm_guard_started.get_or_insert_with(Instant::now);
                                let sub_list = swarm.list_subagents().await;
                                let (running, finished) =
                                    swarm_wait_counts(sub_list.iter().map(|s| s.status.as_str()));
                                let _ = event_tx
                                    .send(HarnessEvent::SwarmWaiting {
                                        active: running,
                                        finished,
                                        elapsed_secs: guard_started.elapsed().as_secs(),
                                    })
                                    .await;
                                let since_seq = swarm.latest_seq();
                                let wait_res = swarm
                                    .wait_for_activity_or_cancel(
                                        &self.agent_id,
                                        since_seq,
                                        false,
                                        25,
                                        &self.cancel_notify,
                                    )
                                    .await;
                                match wait_res {
                                    None => {
                                        // The Stop request was consumed by this
                                        // wait. Falling through would run the
                                        // empty-reply nudge and start ANOTHER
                                        // model call after the operator already
                                        // stopped - `notify_one` stores one
                                        // permit, and this wait just took it.
                                        // End the turn here, like every other
                                        // cancellation point.
                                        if self.depth == 0 {
                                            swarm.cancel_all_subagents().await;
                                        }
                                        let duration_secs = start_time.elapsed().as_secs_f64();
                                        let _ = event_tx
                                            .send(HarnessEvent::Warning {
                                                message: "Session stopped by user request."
                                                    .to_string(),
                                            })
                                            .await;
                                        let _ = event_tx
                                            .send(HarnessEvent::SessionCompleted {
                                                session_id: self.session_id.clone(),
                                                final_answer: if final_answer.is_empty() {
                                                    "(Session stopped by user)".to_string()
                                                } else {
                                                    final_answer
                                                },
                                                total_steps: step,
                                                duration_secs,
                                            })
                                            .await;
                                        return Ok((
                                            "(Session stopped by user)".to_string(),
                                            context.messages,
                                        ));
                                    }
                                    Some((new_msgs, remaining_active, timed_out)) => {
                                        // These were delivered in the note below;
                                        // leaving the inbox cursor behind would
                                        // deliver them a second time at the top
                                        // of the next step.
                                        if let Some(last) = new_msgs.last() {
                                            board_inbox_seq = board_inbox_seq.max(last.seq);
                                        }
                                        let sub_list = swarm.list_subagents().await;
                                        if remaining_active == 0 {
                                            // Last slice: clear the waiting row
                                            // before the "all finished" note
                                            // turns into another model call, so
                                            // the next thing the UI hears is
                                            // never a stale "3 running".
                                            let (_, finished) = swarm_wait_counts(
                                                sub_list.iter().map(|s| s.status.as_str()),
                                            );
                                            let _ = event_tx
                                                .send(HarnessEvent::SwarmWaiting {
                                                    active: 0,
                                                    finished,
                                                    elapsed_secs: guard_started
                                                        .elapsed()
                                                        .as_secs(),
                                                })
                                                .await;
                                            swarm_guard_started = None;
                                        }
                                        let active_names: Vec<String> = sub_list
                                            .iter()
                                            .filter(|s| matches!(s.status.as_str(), "running" | "waiting"))
                                            .map(|s| format!("@{} ({})", s.id, s.status))
                                            .collect();
                                        let failed_names: Vec<String> = sub_list
                                            .iter()
                                            .filter(|s| matches!(s.status.as_str(), "failed" | "stopped"))
                                            .map(|s| format!("@{} [{}]", s.id, s.status))
                                            .collect();
                                        let mut note = String::new();
                                        if !new_msgs.is_empty() {
                                            note.push_str("New swarm board updates while waiting:\n");
                                            for m in &new_msgs {
                                                let tgt = m
                                                    .target
                                                    .as_deref()
                                                    .map(|t| format!(" -> @{}", t))
                                                    .unwrap_or_default();
                                                note.push_str(&format!("#{} [{}{}]: {}\n", m.seq, m.sender, tgt, m.content));
                                            }
                                        }
                                        if remaining_active > 0 {
                                            note.push_str(&format!(
                                                "[Swarm Guard] {} background subagent(s) still running{}: {}{}. Wait zero-CPU using `swarm_board{{action:\"wait\", since:{}}}` (or `wait_all: true`) before concluding.",
                                                remaining_active,
                                                if timed_out { " (25s wait elapsed)" } else { "" },
                                                active_names.join(", "),
                                                if failed_names.is_empty() {
                                                    String::new()
                                                } else {
                                                    format!("; failed/stopped: {}", failed_names.join(", "))
                                                },
                                                swarm.latest_seq()
                                            ));
                                        } else {
                                            note.push_str(&format!(
                                                "[Swarm Guard] All background subagents have now finished{}. Review their board messages above, update any open job tags via `complete_job`, verify if needed, and write your complete final response.",
                                                if failed_names.is_empty() {
                                                    String::new()
                                                } else {
                                                    format!(" (note failures: {})", failed_names.join(", "))
                                                }
                                            ));
                                        }
                                        context.messages.push(ChatMessage::user(note));
                                        continue;
                                    }
                                }
                            }
                        }
                    }
                }
                // RSI completion gate: a round with a pending report cannot
                // be the end of the turn. Nudge a bounded number of times,
                // then complete with an honest warning instead of looping.
                let mut rsi_gave_up = false;
                if rsi_enforced && rsi_rounds_pending > 0 {
                    if rsi_round_nudges < RSI_MAX_ROUND_NUDGES {
                        rsi_round_nudges += 1;
                        context.messages.push(ChatMessage::system(RSI_REPORT_NUDGE));
                        continue;
                    }
                    rsi_gave_up = true;
                    let _ = event_tx
                        .send(HarnessEvent::Warning {
                            message: format!(
                                "The finished RSI round never produced its `rsi-report` block after {} nudges; completing without it.",
                                RSI_MAX_ROUND_NUDGES
                            ),
                        })
                        .await;
                }
                if turn_empty && !empty_answer_nudged && !rsi_gave_up {
                    // An empty reply is not an answer, tools or no tools. The
                    // tool-call condition this used to carry meant a reply that
                    // was empty AND ran no tools completed the turn silently:
                    // status "completed", an empty bubble, auto-continue reset,
                    // the prompt consumed - and nothing anywhere saying the
                    // model produced nothing (a content filter, a provider
                    // glitch, a reply that is only reasoning). One nudge,
                    // whatever the tool count.
                    empty_answer_nudged = true;
                    context.messages.push(ChatMessage::user(
                        // This branch is a reply with NO tool calls, so the
                        // count is the current reply's, not the run's: the
                        // run-cumulative counter let a previous step's tools
                        // make this nudge claim tools had run when none had.
                        if !turn_result.tool_calls.is_empty() {
                            "You executed tool calls above but did not write a final user-facing response. Summarize the verified results concisely or complete any remaining step."
                        } else {
                            "You did not write a user-facing response. Answer the request, or state the next concrete step you are taking."
                        }
                            .to_string(),
                    ));
                    continue;
                }
                if turn_empty {
                    // The second empty reply still completes the turn, but
                    // never silently: an operator has to be able to tell "the
                    // model said nothing" from "the model finished", and an
                    // empty bubble under a completed status says only the
                    // second.
                    let _ = event_tx.send(HarnessEvent::Warning {
                        message: "The model returned no response text after a nudge; this turn completed with an empty answer."
                            .to_string(),
                    }).await;
                }
                let duration_secs = start_time.elapsed().as_secs_f64();
                let _ = event_tx.send(HarnessEvent::SessionCompleted {
                    session_id: self.session_id.clone(),
                    final_answer: final_answer.clone(),
                    total_steps: step,
                    duration_secs,
                }).await;
                self.checkpoint_context(&context, checkpoint_generation);
                // This is the only cursor save: the checkpoint above is
                // fire-and-forget too, but the vector it carries is the turn's
                // return value, which the caller always saves. A failed turn
                // never reaches here, so its cursor stays put and the inbox
                // notes redeliver instead of being lost with a dropped
                // snapshot.
                self.persist_board_cursor(board_inbox_seq).await;
                return Ok((final_answer, context.messages));
            }

            // Execute requested tool calls (concurrent batching for contiguous auto-allowed read-only calls)
            let mut pending_circuit_breaker_alert: Option<String> = None;
            // Whether this batch waited on or collected swarm workers - the
            // round boundary the RSI protocol wants reported (see below).
            let mut round_collected_swarm = false;
            let max_tool_retries = self.config.memory.max_tool_retries.min(10);
            let max_tool_attempts = 1 + max_tool_retries;

            let total_calls_in_turn = turn_result.tool_calls.len();
            let mut tc_idx = 0usize;
            while tc_idx < total_calls_in_turn {
                let exec_registry = if let Some(ref st) = self.state {
                    st.get_registry_snapshot().await
                } else {
                    active_registry.clone()
                };

                // Look ahead for a contiguous batch of >= 2 auto-allowed read-only tool calls
                let mut batch_items: Vec<(
                    usize,
                    &crate::engine::context::ToolCall,
                    serde_json::Value,
                    Option<ToolContract>,
                )> = Vec::new();
                let mut look = tc_idx;
                while look < total_calls_in_turn {
                    let tc = &turn_result.tool_calls[look];
                    let tname = tc.function.name.as_str();
                    // Modify mode's execution guard, before dispatch: even if a
                    // schema bug advertised more, a non-allowlisted call is not
                    // executed. It also keeps such a call OUT of a parallel batch.
                    if self.modify_mode && !crate::plugins::is_tool_allowed_in_modify_mode(tname) {
                        break;
                    }
                    let contract = exec_registry.get_contract(tname);
                    // Modify mode wins over knowledge_only: its allowlist is
                    // the stricter, different set (the prompt builder says the
                    // same), so the knowledge filter does not also apply.
                    if !self.modify_mode
                        && self.config.knowledge_only
                        && !crate::plugins::is_tool_allowed_in_knowledge_mode(
                            tname,
                            contract.as_ref(),
                        )
                    {
                        break;
                    }
                    let policy = self.check_permission_policy(tname, &exec_registry);
                    if policy != PermissionLevel::Allow {
                        break;
                    }
                    let Ok(parsed) = recovery::parse_and_repair_tool_args(&tc.function.arguments) else {
                        break;
                    };
                    if !is_concurrent_safe_tool_call(tname, &parsed, contract.as_ref()) {
                        break;
                    }
                    batch_items.push((look, tc, parsed, contract));
                    look += 1;
                }

                if batch_items.len() >= 2 {
                    for (_, tc, parsed, _) in &batch_items {
                        total_tool_calls += 1;
                        let _ = event_tx
                            .send(HarnessEvent::ToolCallStarted {
                                call_id: tc.id.clone(),
                                tool: tc.function.name.clone(),
                                args: parsed.clone(),
                            })
                            .await;
                    }

                    let batch_futures = batch_items.iter().map(|(_, tc, parsed, contract)| {
                        let reg = exec_registry.clone();
                        let contract_owned = contract.clone();
                        let mut step_tool_ctx = tool_ctx.clone();
                        step_tool_ctx.registry = exec_registry.clone();
                        let tname = tc.function.name.clone();
                        let cid = tc.id.clone();
                        let args_val = parsed.clone();
                        let sandbox_ref = self.sandbox.clone();
                        let cancel_ref = self.cancel_notify.clone();
                        let tx_ref = event_tx.clone();
                        let t_secs = tool_timeout_secs(&self.config, &tname, contract.as_ref(), &args_val);
                        async move {
                            execute_tool_with_retries(
                                &reg,
                                contract_owned.as_ref(),
                                &tname,
                                &cid,
                                &args_val,
                                &sandbox_ref,
                                &step_tool_ctx,
                                &cancel_ref,
                                &tx_ref,
                                t_secs,
                                max_tool_attempts,
                            )
                            .await
                        }
                    });

                    let batch_outcomes = join_all(batch_futures).await;
                    for ((orig_idx, tc, parsed, _), outcome) in
                        batch_items.into_iter().zip(batch_outcomes.into_iter())
                    {
                        let tool_name = &tc.function.name;
                        let (duration_ms, final_exec) = match outcome {
                            ToolRetryRunResult::Completed { duration_ms, result } => (duration_ms, result),
                            ToolRetryRunResult::Cancelled => {
                                if self.depth == 0 {
                                    if let Some(ref sw) = swarm {
                                        sw.cancel_all_subagents().await;
                                    }
                                }
                                for remaining_tc in &turn_result.tool_calls[orig_idx..] {
                                    context.messages.push(ChatMessage::tool(
                                        remaining_tc.id.clone(),
                                        "Error: Tool execution stopped by user.",
                                    ));
                                }
                                let duration_secs = start_time.elapsed().as_secs_f64();
                                let _ = event_tx
                                    .send(HarnessEvent::Warning {
                                        message: "Session stopped by user during parallel tool execution."
                                            .to_string(),
                                    })
                                    .await;
                                let _ = event_tx
                                    .send(HarnessEvent::SessionCompleted {
                                        session_id: self.session_id.clone(),
                                        final_answer: if final_answer.is_empty() {
                                            "(Session stopped by user)".to_string()
                                        } else {
                                            final_answer
                                        },
                                        total_steps: step,
                                        duration_secs,
                                    })
                                    .await;
                                return Ok(("(Session stopped by user)".to_string(), context.messages));
                            }
                        };

                        let (success, raw_output) = match final_exec {
                            Ok(out) => {
                                consecutive_sig_failures = 0;
                                last_failed_sig = None;
                                consecutive_tool_failures = 0;
                                last_failed_tool = None;
                                let ro_sig = recovery::normalized_failure_signature(tool_name, &parsed);
                                let next = repeated_readonly_counts
                                    .entry(ro_sig)
                                    .and_modify(|c| *c += 1)
                                    .or_insert(1);
                                if *next >= 3 && pending_circuit_breaker_alert.is_none() {
                                    pending_circuit_breaker_alert = Some(format!(
                                        "Loop Guard: Read-only call '{}' was repeated {} times with identical arguments and no intervening changes. Reuse the existing result above and move on to editing or answering.",
                                        tool_name, *next
                                    ));
                                }
                                (true, out)
                            }
                            Err((err, diagnosis)) => {
                                let norm_sig = recovery::normalized_failure_signature(tool_name, &parsed);
                                if last_failed_sig.as_deref() == Some(&norm_sig) {
                                    consecutive_sig_failures += 1;
                                } else {
                                    consecutive_sig_failures = 1;
                                    last_failed_sig = Some(norm_sig);
                                }
                                if last_failed_tool.as_deref() == Some(tool_name.as_str()) {
                                    consecutive_tool_failures += 1;
                                } else {
                                    consecutive_tool_failures = 1;
                                    last_failed_tool = Some(tool_name.clone());
                                }
                                if consecutive_sig_failures >= 2 || consecutive_tool_failures >= 3 {
                                    pending_circuit_breaker_alert = Some(format!(
                                        "Self-Correction Alert: Tool '{}' failed repeatedly ({} consecutive tool failures, {} identical signature failures). Do not retry the exact same parameters or approach. Recovery guidance: {}",
                                        tool_name,
                                        consecutive_tool_failures,
                                        consecutive_sig_failures,
                                        diagnosis.recovery_hint
                                    ));
                                }
                                (
                                    false,
                                    recovery::format_tool_error_with_hint(tool_name, &err, &diagnosis),
                                )
                            }
                        };
                        if success && is_swarm_collection_call(tool_name, &parsed) {
                            round_collected_swarm = true;
                        }

                        let (truncated_output, was_truncated) =
                            context.truncate_tool_output(&raw_output);
                        let _ = event_tx
                            .send(HarnessEvent::ToolCallFinished {
                                call_id: tc.id.clone(),
                                tool: tool_name.clone(),
                                success,
                                output: truncated_output.clone(),
                                duration_ms,
                                truncated: was_truncated,
                            })
                            .await;
                        context
                            .messages
                            .push(ChatMessage::tool(tc.id.clone(), truncated_output));
                    }

                    tc_idx = look;
                    continue;
                }

                // Single / Sequential execution path (mutations, permission-gated tools, or parse errors)
                let tool_call = &turn_result.tool_calls[tc_idx];
                total_tool_calls += 1;
                let tool_name = &tool_call.function.name;
                let raw_args = &tool_call.function.arguments;
                let tool_contract = exec_registry.get_contract(tool_name);

                let parsed_args: serde_json::Value = match recovery::parse_and_repair_tool_args(raw_args) {
                    Ok(val) => val,
                    Err(parse_err) => {
                        let diagnosis = recovery::diagnose_tool_error(
                            tool_name,
                            &parse_err,
                            tool_contract.as_ref(),
                        );
                        let formatted_err =
                            recovery::format_tool_error_with_hint(tool_name, &parse_err, &diagnosis);
                        let (truncated_output, was_truncated) =
                            context.truncate_tool_output(&formatted_err);

                        let _ = event_tx
                            .send(HarnessEvent::ToolCallStarted {
                                call_id: tool_call.id.clone(),
                                tool: tool_name.clone(),
                                args: serde_json::json!({ "invalid_json": true }),
                            })
                            .await;
                        let _ = event_tx
                            .send(HarnessEvent::ToolCallFinished {
                                call_id: tool_call.id.clone(),
                                tool: tool_name.clone(),
                                success: false,
                                output: truncated_output.clone(),
                                duration_ms: 0,
                                truncated: was_truncated,
                            })
                            .await;

                        let norm_sig = format!("{}:__invalid_json__", tool_name);
                        if last_failed_sig.as_deref() == Some(&norm_sig) {
                            consecutive_sig_failures += 1;
                        } else {
                            consecutive_sig_failures = 1;
                            last_failed_sig = Some(norm_sig);
                        }
                        if last_failed_tool.as_deref() == Some(tool_name.as_str()) {
                            consecutive_tool_failures += 1;
                        } else {
                            consecutive_tool_failures = 1;
                            last_failed_tool = Some(tool_name.clone());
                        }
                        if consecutive_sig_failures >= 2 || consecutive_tool_failures >= 3 {
                            pending_circuit_breaker_alert = Some(format!(
                                "Self-Correction Alert: Tool '{}' failed repeatedly ({} consecutive tool failures, {} identical signature failures). Stop retrying the same arguments. Recovery guidance: {}",
                                tool_name, consecutive_tool_failures, consecutive_sig_failures, diagnosis.recovery_hint
                            ));
                        }

                        context
                            .messages
                            .push(ChatMessage::tool(tool_call.id.clone(), truncated_output));
                        tc_idx += 1;
                        continue;
                    }
                };

                let mut step_tool_ctx = tool_ctx.clone();
                step_tool_ctx.registry = exec_registry.clone();

                // Modify mode's execution guard (defense in depth): the schema
                // advertises only the allowlist, and this refuses anything else
                // by name before dispatch even if that ever changes.
                if self.modify_mode && !crate::plugins::is_tool_allowed_in_modify_mode(tool_name) {
                    let msg = format!(
                        "Tool '{}' is not available in Modify mode; available: manage_tools, request_mode_switch.",
                        tool_name
                    );
                    let _ = event_tx.send(HarnessEvent::Warning { message: msg.clone() }).await;
                    context.messages.push(ChatMessage::tool(tool_call.id.clone(), format!("Error: {}", msg)));
                    tc_idx += 1;
                    continue;
                }

                // Same precedence as the prompt and the batch lookahead:
                // Modify mode's allowlist replaces the knowledge filter.
                if !self.modify_mode
                    && self.config.knowledge_only
                    && !crate::plugins::is_tool_allowed_in_knowledge_mode(
                        tool_name,
                        tool_contract.as_ref(),
                    )
                {
                    let msg = format!(
                        "Tool '{}' is disabled in Knowledge-Work Conversation mode (read/write/shell tools require a Project workspace).",
                        tool_name
                    );
                    let _ = event_tx.send(HarnessEvent::Warning { message: msg.clone() }).await;
                    context.messages.push(ChatMessage::tool(tool_call.id.clone(), format!("Error: {}", msg)));
                    tc_idx += 1;
                    continue;
                }

                // Check contract-driven permission policy
                let policy = self.check_permission_policy(tool_name, &exec_registry);
                match policy {
                    PermissionLevel::Deny => {
                        let msg = format!("Tool '{}' execution blocked by harness security policy.", tool_name);
                        let _ = event_tx.send(HarnessEvent::Warning { message: msg.clone() }).await;
                        context.messages.push(ChatMessage::tool(tool_call.id.clone(), format!("Error: {}", msg)));
                        tc_idx += 1;
                        continue;
                    }
                    PermissionLevel::Ask => {
                        // Already approved for this session? Skip the prompt
                        // entirely instead of re-asking for every call.
                        let already_allowed = match self.state {
                            Some(ref st) => st.is_tool_allowed_for_session(&self.session_id, tool_name).await,
                            None => false,
                        };
                        if already_allowed {
                            // Deliberately silent. The grant is already visible where it was
                            // made - the prompt's own "Approve & always allow" and the mode
                            // pill - and a notice per tool is chatter with no action attached.
                            // (This emitted a Warning that both the web transcript and the
                            // native one rendered as a Notice card.)
                        } else if let Some(ref st) = self.state {
                            let perm_seq = PERM_SEQ.fetch_add(1, Ordering::Relaxed);
                            let perm_id = format!(
                                "perm_{}_{}_{}_{}",
                                self.session_id, self.agent_id, total_tool_calls, perm_seq
                            );
                            let (perm_tx, perm_rx) = oneshot::channel();
                            // Record (tool, session) so a later "always allow"
                            // decision can name the tool it applies to. For
                            // `request_path_access` also record the path: the
                            // grant is made when a HUMAN answers, and the tool
                            // itself must never trust its own arguments.
                            let requested_path = if tool_name == "request_path_access" {
                                parsed_args
                                    .get("path")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string())
                            } else {
                                None
                            };
                            st.register_permission_waiter_with_meta_and_path(
                                perm_id.clone(),
                                self.session_id.clone(),
                                tool_name.clone(),
                                requested_path,
                                perm_tx,
                            )
                            .await;

                            let desc = self.tool_permission_description(tool_name, &parsed_args);
                            // A worker's prompt must name the worker: at depth 0
                            // this is the main agent and the fields stay None
                            // (and off the wire). The child runner carries the
                            // owning subagent's id and role from `with_subagent`.
                            let (subagent_id, subagent_role) = if self.depth > 0 {
                                (Some(self.agent_id.clone()), self.role.clone())
                            } else {
                                (None, None)
                            };
                            let _ = event_tx.send(HarnessEvent::PermissionRequested {
                                perm_id: perm_id.clone(),
                                session_id: self.session_id.clone(),
                                tool: tool_name.clone(),
                                description: desc,
                                args: parsed_args.clone(),
                                subagent_id,
                                subagent_role,
                            }).await;

                            // Wait for a user decision with the shared timeout,
                            // but let Stop interrupt immediately instead of
                            // appearing dead - and stop waiting when the event
                            // stream itself is gone: it is the only way the
                            // prompt reaches an operator, so a closed one
                            // means nobody can answer and the 120s would be
                            // spent on an invisible card.
                            let decision = tokio::select! {
                                _ = self.cancel_notify.notified() => {
                                    st.cancel_permission_waiter(&perm_id).await;
                                    // Resolve the prompt on the way out. Without
                                    // this the card kept `data-pending="1"` and the
                                    // top bar kept claiming "N awaiting approval"
                                    // for a prompt the agent had abandoned, and
                                    // clicking Approve 404'd - a user-blaming error.
                                    let _ = event_tx.send(HarnessEvent::PermissionDecided {
                                        perm_id: perm_id.clone(),
                                        tool: tool_name.clone(),
                                        approved: false,
                                        always_allow: false,
                                        reason: Some("stopped".to_string()),
                                    }).await;
                                    return Err("Stopped while awaiting approval.".to_string());
                                }
                                _ = event_tx.closed() => {
                                    // The UI is gone. Clean the waiter up like every
                                    // other non-approved path and end the turn with a
                                    // reason instead of holding the worker slot for
                                    // the full timeout.
                                    st.cancel_permission_waiter(&perm_id).await;
                                    let _ = event_tx.send(HarnessEvent::PermissionDecided {
                                        perm_id: perm_id.clone(),
                                        tool: tool_name.clone(),
                                        approved: false,
                                        always_allow: false,
                                        reason: Some("ui_closed".to_string()),
                                    }).await;
                                    return Err("Stopped while awaiting approval: the UI is no longer connected.".to_string());
                                }
                                d = tokio::time::timeout(Duration::from_secs(PERMISSION_TIMEOUT_SECS), perm_rx) => d,
                            };
                            let approved = match &decision {
                                Ok(Ok(a)) => a.approved,
                                _ => false,
                            };
                            let always_allow = match &decision {
                                Ok(Ok(a)) => a.always_allow,
                                _ => false,
                            };
                            let timed_out = matches!(&decision, Err(_));
                            if !approved {
                                // Remove the waiter on every non-approved path so
                                // pending entries cannot accumulate.
                                st.cancel_permission_waiter(&perm_id).await;
                            }

                            // A timeout is not a denial. Label it the way it happened so the card
                            // does not claim the user refused something they never saw.
                            let reason = if approved {
                                None
                            } else if timed_out {
                                Some("timeout".to_string())
                            } else {
                                None
                            };
                            let _ = event_tx.send(HarnessEvent::PermissionDecided {
                                perm_id,
                                tool: tool_name.clone(),
                                approved,
                                always_allow,
                                reason,
                            }).await;

                            if !approved {
                                // Only a *denied* (or timed-out) request counts
                                // toward the per-turn fail-fast cap. An approved
                                // request must never accumulate here, or a turn
                                // that legitimately needs several approvals would
                                // be aborted after the third one.
                                turn_permission_denials += 1;
                                if turn_permission_denials > 3 {
                                    let msg = format!(
                                        "Aborting turn: {turn_permission_denials} permission requests were \
                                         denied or timed out. Approve the tool in the permission prompt, or \
                                         switch the permission mode to Autonomous."
                                    );
                                    let _ = event_tx
                                        .send(HarnessEvent::Warning { message: msg.clone() })
                                        .await;
                                    context.messages.push(ChatMessage::tool(
                                        tool_call.id.clone(),
                                        format!("Error: {msg}"),
                                    ));
                                    return Err(msg);
                                }
                                let msg = format!("Execution denied by user permission policy for tool '{}'.", tool_name);
                                context.messages.push(ChatMessage::tool(tool_call.id.clone(), format!("Error: {}", msg)));
                                tc_idx += 1;
                                continue;
                            }
                        } else {
                            // Permission required but no approval channel (state-less
                            // runner): fail closed instead of executing unapproved.
                            let msg = format!(
                                "Error: tool '{}' requires approval but no approval channel is available.",
                                tool_name
                            );
                            context.messages.push(ChatMessage::tool(tool_call.id.clone(), msg));
                            tc_idx += 1;
                            continue;
                        }
                    }
                    PermissionLevel::Allow => {}
                }

                let _ = event_tx.send(HarnessEvent::ToolCallStarted {
                    call_id: tool_call.id.clone(),
                    tool: tool_name.clone(),
                    args: parsed_args.clone(),
                }).await;

                let timeout_secs = tool_timeout_secs(&self.config, tool_name, tool_contract.as_ref(), &parsed_args);
                let (duration_ms, final_exec) = match execute_tool_with_retries(
                    &exec_registry,
                    tool_contract.as_ref(),
                    tool_name,
                    &tool_call.id,
                    &parsed_args,
                    &self.sandbox,
                    &step_tool_ctx,
                    &self.cancel_notify,
                    &event_tx,
                    timeout_secs,
                    max_tool_attempts,
                )
                .await
                {
                    ToolRetryRunResult::Completed { duration_ms, result } => (duration_ms, result),
                    ToolRetryRunResult::Cancelled => {
                        if self.depth == 0 {
                            if let Some(ref sw) = swarm {
                                sw.cancel_all_subagents().await;
                            }
                        }
                        for remaining_tc in &turn_result.tool_calls[tc_idx..] {
                            context.messages.push(ChatMessage::tool(
                                remaining_tc.id.clone(),
                                "Error: Tool execution stopped by user.",
                            ));
                        }
                        let duration_secs = start_time.elapsed().as_secs_f64();
                        let _ = event_tx.send(HarnessEvent::Warning {
                            message: "Session stopped by user during tool execution.".to_string(),
                        }).await;
                        let _ = event_tx.send(HarnessEvent::SessionCompleted {
                            session_id: self.session_id.clone(),
                            final_answer: if final_answer.is_empty() { "(Session stopped by user)".to_string() } else { final_answer },
                            total_steps: step,
                            duration_secs,
                        }).await;
                        return Ok(("(Session stopped by user)".to_string(), context.messages));
                    }
                };

                let (success, raw_output) = match final_exec {
                    Ok(out) => {
                        consecutive_sig_failures = 0;
                        last_failed_sig = None;
                        consecutive_tool_failures = 0;
                        last_failed_tool = None;
                        if is_mutating_tool_call(tool_name, &parsed_args) {
                            repeated_readonly_counts.clear();
                        } else if is_concurrent_safe_tool_call(
                            tool_name,
                            &parsed_args,
                            tool_contract.as_ref(),
                        ) {
                            let ro_sig =
                                recovery::normalized_failure_signature(tool_name, &parsed_args);
                            let next = repeated_readonly_counts
                                .entry(ro_sig)
                                .and_modify(|c| *c += 1)
                                .or_insert(1);
                            if *next >= 3 && pending_circuit_breaker_alert.is_none() {
                                pending_circuit_breaker_alert = Some(format!(
                                    "Loop Guard: Read-only call '{}' was repeated {} times with identical arguments and no intervening changes. Reuse the existing result above and move on to editing or answering.",
                                    tool_name, *next
                                ));
                            }
                        }
                        (true, out)
                    }
                    Err((err, diagnosis)) => {
                        let norm_sig =
                            recovery::normalized_failure_signature(tool_name, &parsed_args);
                        if last_failed_sig.as_deref() == Some(&norm_sig) {
                            consecutive_sig_failures += 1;
                        } else {
                            consecutive_sig_failures = 1;
                            last_failed_sig = Some(norm_sig);
                        }
                        if last_failed_tool.as_deref() == Some(tool_name.as_str()) {
                            consecutive_tool_failures += 1;
                        } else {
                            consecutive_tool_failures = 1;
                            last_failed_tool = Some(tool_name.clone());
                        }
                        if consecutive_sig_failures >= 2 || consecutive_tool_failures >= 3 {
                            pending_circuit_breaker_alert = Some(format!(
                                "Self-Correction Alert: Tool '{}' failed repeatedly ({} consecutive tool failures, {} identical signature failures). Do not retry the exact same parameters or approach. Recovery guidance: {}",
                                tool_name,
                                consecutive_tool_failures,
                                consecutive_sig_failures,
                                diagnosis.recovery_hint
                            ));
                        }
                        (
                            false,
                            recovery::format_tool_error_with_hint(tool_name, &err, &diagnosis),
                        )
                    }
                };
                if success && is_swarm_collection_call(tool_name, &parsed_args) {
                    round_collected_swarm = true;
                }

                if success && tool_name == "browser_ui" {
                    if let Some(snapshot_evt) = extract_browser_snapshot(&raw_output, &parsed_args) {
                        let _ = event_tx.send(snapshot_evt).await;
                    }
                }

                let (truncated_output, was_truncated) = context.truncate_tool_output(&raw_output);

                let _ = event_tx.send(HarnessEvent::ToolCallFinished {
                    call_id: tool_call.id.clone(),
                    tool: tool_name.clone(),
                    success,
                    output: truncated_output.clone(),
                    duration_ms,
                    truncated: was_truncated,
                }).await;

                // Feed tool result back into context for next turn
                context.messages.push(ChatMessage::tool(tool_call.id.clone(), truncated_output));
                tc_idx += 1;
            }

            // RSI round boundary: a completed tool batch that waited on or
            // collected swarm workers closes a round. The round now owes a
            // report, so it becomes pending with a fresh nudge budget.
            if rsi_enforced && round_collected_swarm {
                rsi_rounds_pending += 1;
                rsi_round_nudges = 0;
            } else if rsi_enforced
                && rsi_rounds_pending > 0
                && rsi_round_nudges < RSI_MAX_ROUND_NUDGES
            {
                // Pre-tool gate: the model chose another tool round while a
                // report is still owed. The nudge goes in AFTER the tool
                // replies - never between an assistant tool_calls message and
                // its answers, which strict providers reject - and before the
                // next model call, so the next dispatch decision sees it.
                rsi_round_nudges += 1;
                context.messages.push(ChatMessage::system(RSI_REPORT_NUDGE));
            }

            if let Some(alert) = pending_circuit_breaker_alert {
                context.messages.push(ChatMessage::system(alert));
            }

            // Apply any queued `undo_read` context evictions immediately before the next LLM call
            {
                let reqs: Vec<crate::engine::context::ContextEvictionRequest> =
                    drain_evictions(&pending_context_evictions);
                if !reqs.is_empty() {
                    let before_evict_tokens = context.estimate_tokens();
                    let (evicted, _freed) = context.apply_evictions(&reqs);
                    if evicted > 0 {
                        let _ = event_tx.send(HarnessEvent::MemoryCompacted {
                            before_tokens: before_evict_tokens,
                            after_tokens: context.estimate_tokens(),
                            messages_folded: evicted,
                            reason: "undo_read".into(),
                        }).await;
                    }
                }
            }

            // Drain any mid-run user steering after all tool responses for this turn are recorded
            self.drain_steer_inbox(&mut context, &event_tx).await;


            // Second checkpoint of the round: now that every tool result is in,
            // the pair the previous checkpoint could not have is complete, so a
            // turn that dies on the NEXT round still leaves a resumable history
            // (the sanitizer is idempotent, so emitting twice is harmless).
            // No cursor save here: this snapshot can be dropped when the queue
            // is full, and a turn that then dies would have marked the inbox
            // read for a context that never survived anywhere.
            self.checkpoint_context(&context, checkpoint_generation);
        }
    }
}

/// A tool call that waits on or collects swarm workers: the round it belongs
/// to is a round the RSI protocol requires a report for. `invoke_subagent`
/// returns workers (spawned in the background or awaited) by definition;
/// `swarm_board` only when it waits.
fn is_swarm_collection_call(name: &str, args: &serde_json::Value) -> bool {
    match name {
        "invoke_subagent" => true,
        "swarm_board" => matches!(
            args.get("action").and_then(|a| a.as_str()),
            Some("wait") | Some("wait_all")
        ),
        _ => false,
    }
}

fn extract_browser_snapshot(raw_output: &str, args: &serde_json::Value) -> Option<HarnessEvent> {
    let parsed: Option<serde_json::Value> = serde_json::from_str(raw_output)
        .ok()
        .or_else(|| {
            // Prefer fenced ```json ... ``` block emitted by BrowserUiPlugin.
            let marker = "```json";
            let start = raw_output.find(marker)? + marker.len();
            let rest = &raw_output[start..];
            let end = rest.find("```")?;
            serde_json::from_str(rest[..end].trim()).ok()
        })
        .or_else(|| {
            let start = raw_output.find('{')?;
            let end = raw_output.rfind('}')?;
            if end > start {
                serde_json::from_str(&raw_output[start..=end]).ok()
            } else {
                None
            }
        });

    let val = parsed?;
    let url = val
        .get("url")
        .and_then(|v| v.as_str())
        .or_else(|| args.get("url").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string();
    let title = val
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let screenshot_url = val
        .get("screenshot_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if url.is_empty() && screenshot_url.is_none() {
        return None;
    }

    let console_errors = val
        .get("console_errors")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    item.as_str()
                        .map(str::to_string)
                        .or_else(|| Some(item.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();

    let dom_summary = val
        .get("dom_summary")
        .or_else(|| val.get("text_summary"))
        .or_else(|| val.get("summary"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .chars()
        .take(500)
        .collect();

    Some(HarnessEvent::BrowserSnapshot {
        url,
        title,
        screenshot_url,
        console_errors,
        dom_summary,
    })
}

#[cfg(test)]
mod transient_retry_tests {
    use super::*;

    /// A rate limit waits longer on the first retry than a gateway error does.
    ///
    /// Not a preference: a 429 on the benchmark key means "you already have
    /// three in flight", and those end on the other requests' schedule. A 502
    /// means the endpoint is unhappy, and it usually clears at once.
    #[test]
    fn a_rate_limit_waits_longer_than_a_gateway_error() {
        let rate = transient_backoff_ms(1, "Model API error (status 429): concurrent request limit exceeded");
        let gateway = transient_backoff_ms(1, "Model API error (status 503): bad gateway");
        assert!(
            rate > gateway,
            "a concurrency collision must not be retried as fast as a restart: {rate} vs {gateway}"
        );
    }

    /// The backoff grows, and it is capped.
    ///
    /// Exponential growth is the whole point; the cap is what keeps a session
    /// that is being starved from hanging for minutes while looking alive.
    #[test]
    fn the_backoff_grows_and_is_capped() {
        let one = transient_backoff_ms(1, "stream read error");
        let two = transient_backoff_ms(2, "stream read error");
        let three = transient_backoff_ms(3, "stream read error");
        assert!(one < two && two < three, "1.5s, 3s, 6s: got {one}, {two}, {three}");

        // Every later attempt is at or under the cap, and the cap is reachable.
        let late = transient_backoff_ms(MAX_MODEL_RETRIES, "stream read error");
        assert!(late <= TRANSIENT_BACKOFF_CAP_MS, "attempt {MAX_MODEL_RETRIES} waited {late} ms");
        // Well past the configured attempts, doubling still cannot overflow.
        let absurd = transient_backoff_ms(64, "stream read error");
        assert_eq!(
            absurd, TRANSIENT_BACKOFF_CAP_MS,
            "attempt 64 must be capped, not panic: {absurd}"
        );
        let overflow = transient_backoff_ms(usize::MAX, "stream read error");
        assert_eq!(overflow, TRANSIENT_BACKOFF_CAP_MS, "an absurd attempt is still capped: {overflow}");
    }

    /// The 429 detection is on the MESSAGE, because that is all the loop has: the
    /// client returns a formatted string and the status code is not carried
    /// structurally. Any of the three spellings counts.
    #[test]
    fn rate_limit_is_recognised_from_the_message_alone() {
        for words in [
            "Model API error (status 429): ...",
            "rate limit exceeded",
            "Too Many Requests",
        ] {
            let wait = transient_backoff_ms(1, words);
            assert_eq!(
                wait, RATE_LIMIT_BACKOFF_BASE_MS,
                "{words:?} should start the rate-limit wait, got {wait}"
            );
        }
        // And a message that only looks like one does not.
        assert_eq!(
            transient_backoff_ms(1, "stream read error"),
            TRANSIENT_BACKOFF_BASE_MS
        );
    }

    /// A retry may never wait past the model call's one silence window.
    #[test]
    fn retry_waits_are_clamped_to_the_one_deadline() {
        let idle = IdleDeadline::new(Duration::from_millis(40));
        let wait = retry_wait_within(Duration::from_secs(20), &idle)
            .expect("the budget is not spent yet");
        assert!(
            !wait.is_zero() && wait <= Duration::from_millis(40),
            "a long backoff is clamped to what is left: {wait:?}"
        );
        // A short backoff is untouched while there is room.
        assert_eq!(
            retry_wait_within(Duration::from_millis(1), &IdleDeadline::new(Duration::from_secs(60))),
            Some(Duration::from_millis(1))
        );
        // A spent budget refuses to wait at all.
        assert_eq!(
            retry_wait_within(Duration::from_secs(20), &IdleDeadline::new(Duration::ZERO)),
            None
        );
    }

    /// The retry decision refuses in every case, together: what is planned is
    /// exactly what is allowed to run.
    #[test]
    fn a_retry_is_planned_only_when_it_can_actually_happen() {
        let far = IdleDeadline::new(Duration::from_secs(60));
        let transient = "Stream read error: connection reset";

        let (attempt, wait) =
            plan_model_retry(0, MAX_MODEL_RETRIES, transient, &far).expect("a transient error retries");
        assert_eq!(attempt, 1);
        assert_eq!(wait, Duration::from_millis(TRANSIENT_BACKOFF_BASE_MS));

        // A partial stream is never retried: the answer would be re-streamed.
        let partial = format!(
            "{}connection reset",
            crate::models::openai_client::PARTIAL_STREAM_ERROR
        );
        assert_eq!(plan_model_retry(0, MAX_MODEL_RETRIES, &partial, &far), None);

        // A non-transient error is not retried.
        assert_eq!(plan_model_retry(0, MAX_MODEL_RETRIES, "Model API error (status 400): bad", &far), None);

        // Attempts are finite.
        assert_eq!(plan_model_retry(MAX_MODEL_RETRIES, MAX_MODEL_RETRIES, transient, &far), None);

        // And a spent deadline refuses even a transient error with attempts left.
        assert_eq!(
            plan_model_retry(0, MAX_MODEL_RETRIES, transient, &IdleDeadline::new(Duration::ZERO)),
            None,
            "a retry that cannot wait must not be announced"
        );
    }
}

#[cfg(test)]
mod stream_retry_tests {
    use super::*;
    use crate::models::openai_client::PARTIAL_STREAM_ERROR;
    use crate::models::ModelTurnResult;
    use async_trait::async_trait;
    use std::sync::Mutex;

    /// Fails after streaming two deltas on its first call, and would answer on
    /// a second call. The point is that the second call never happens.
    struct FlakyStreamModel {
        calls: Mutex<Vec<Vec<ChatMessage>>>,
    }

    #[async_trait]
    impl ModelAdapter for FlakyStreamModel {
        async fn stream_completion(
            &self,
            messages: &[ChatMessage],
            _tools: &serde_json::Value,
            event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            let attempt = {
                let mut calls = self.calls.lock().unwrap();
                calls.push(messages.to_vec());
                calls.len()
            };
            if attempt == 1 {
                let _ = event_tx
                    .send(HarnessEvent::MessageDelta { delta: "The ans".to_string() })
                    .await;
                let _ = event_tx
                    .send(HarnessEvent::MessageDelta { delta: "wer is".to_string() })
                    .await;
                // What the client returns once deltas were delivered.
                return Err(format!("{}connection reset by peer", PARTIAL_STREAM_ERROR));
            }
            let _ = event_tx
                .send(HarnessEvent::MessageDelta { delta: "The answer is 42".to_string() })
                .await;
            Ok(ModelTurnResult {
                content: Some("The answer is 42".to_string()),
                finish_reason: Some("stop".to_string()),
                estimated_tokens: 4,
                ..Default::default()
            })
        }
    }

    /// Fails before emitting anything on its first call, then answers.
    struct PreStreamFlakyModel {
        calls: Mutex<Vec<Vec<ChatMessage>>>,
    }

    #[async_trait]
    impl ModelAdapter for PreStreamFlakyModel {
        async fn stream_completion(
            &self,
            messages: &[ChatMessage],
            _tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            let attempt = {
                let mut calls = self.calls.lock().unwrap();
                calls.push(messages.to_vec());
                calls.len()
            };
            if attempt == 1 {
                return Err("Stream read error: connection reset before any byte".to_string());
            }
            Ok(ModelTurnResult {
                content: Some("ok".to_string()),
                finish_reason: Some("stop".to_string()),
                estimated_tokens: 1,
                ..Default::default()
            })
        }
    }

    /// Drive one turn through the real state + runner path, keeping the
    /// result (a failing turn is exactly what some of these tests expect).
    async fn drive<M>(
        session_id: &str,
        model: Arc<M>,
    ) -> (Result<(String, Vec<ChatMessage>), String>, Vec<HarnessEvent>)
    where
        M: ModelAdapter + Send + Sync + 'static,
    {
        let mut cfg = HarnessConfig::default();
        cfg.auto_skill_router = false;
        let state = crate::state::AppState::new(cfg.clone());
        state
            .create_session_with_options(
                session_id.to_string(),
                "retry".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "idle",
            )
            .await;
        let registry = state.get_registry_snapshot().await;
        let prompt = "stream something";
        let (_turn, prior, steer) = state
            .begin_turn_with_command(session_id, prompt, None, None)
            .await
            .expect("turn starts");
        let (tx, mut rx) = mpsc::channel(256);
        let runner = AgentLoopRunner::new(
            session_id.to_string(),
            prompt.to_string(),
            cfg.clone(),
            registry.clone(),
            model,
            Some(state.clone()),
        )
        .with_prior_messages(prior)
        .with_steer_inbox(steer);
        let result = runner.run_with_messages(tx).await;
        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        (result, events)
    }

    /// A failure AFTER output was streamed is not retried.
    ///
    /// The retry restarts the answer from delta 0 into the same bubble and the
    /// same coalesced history entry, so the operator sees the prefix twice (up
    /// to six times with MAX_MODEL_RETRIES). Failing honestly keeps the
    /// transcript at one copy.
    #[tokio::test]
    async fn a_stream_that_fails_after_output_is_not_restreamed() {
        let model = Arc::new(FlakyStreamModel { calls: Mutex::new(Vec::new()) });
        let (result, events) = drive("ses_partial_retry", model.clone()).await;

        let calls = model.calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            1,
            "a retry after emitted deltas would duplicate the prefix in history"
        );
        drop(calls);

        let streamed: String = events
            .iter()
            .filter_map(|e| match e {
                HarnessEvent::MessageDelta { delta } => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(streamed, "The answer is", "the partial answer appears exactly once");

        let err = result.expect_err("the turn fails honestly instead of re-streaming");
        assert!(err.contains("Stream read error"), "unexpected err: {err}");
    }

    /// The pre-stream retry is preserved: before any emission, a retry is safe
    /// and still happens.
    #[tokio::test]
    async fn a_stream_that_fails_before_output_is_still_retried() {
        let model = Arc::new(PreStreamFlakyModel { calls: Mutex::new(Vec::new()) });
        let (result, _events) = drive("ses_prestream_retry", model.clone()).await;

        let calls = model.calls.lock().unwrap();
        assert_eq!(calls.len(), 2, "a failure before any emission is retried");
        drop(calls);

        let (answer, _msgs) = result.expect("the retry succeeds");
        assert_eq!(answer, "ok");
    }
}

#[cfg(test)]
mod prefix_stability_tests {
    use super::*;
    use crate::models::ModelTurnResult;
    use async_trait::async_trait;

    /// A model that records every request it receives and answers with a
    /// fixed final text. No tool calls, so each turn is exactly one model
    /// call and the recorded list is exactly what went on the wire.
    struct RecordingModel {
        calls: std::sync::Mutex<Vec<(Vec<ChatMessage>, serde_json::Value)>>,
        answer: String,
    }

    #[async_trait]
    impl ModelAdapter for RecordingModel {
        async fn stream_completion(
            &self,
            messages: &[ChatMessage],
            tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            self.calls
                .lock()
                .unwrap()
                .push((messages.to_vec(), tools.clone()));
            Ok(ModelTurnResult {
                content: Some(self.answer.clone()),
                reasoning_content: None,
                tool_calls: Vec::new(),
                finish_reason: Some("stop".to_string()),
                estimated_tokens: 8,
                prompt_tokens: 0,
                completion_tokens: 0,
                cached_tokens: 0,
            })
        }
    }

    /// The canonical wire identity of one message. Two messages with equal
    /// canonical strings are byte-identical to a provider.
    fn canonical(m: &ChatMessage) -> String {
        serde_json::to_string(m).expect("ChatMessage serializes")
    }

    /// Drive consecutive turns through the REAL state + runner path - the
    /// same `begin_turn_with_command` -> `AgentLoopRunner` -> `save_llm_messages`
    /// chain the web handler uses - and return the model that saw every
    /// request. A goal is set, so the standing-goal injection is exercised
    /// on every turn; the auto skill router is off, so the only injected
    /// content is the goal and the turn's own prompt.
    async fn drive_turns(session_id: &str, prompts: &[&str]) -> Arc<RecordingModel> {
        let mut cfg = HarnessConfig::default();
        // A private, empty sandbox: the skills snippet scans it, and the
        // test must not depend on (or race with) whatever is in the repo
        // or in another test's temp folder.
        cfg.sandbox_root = std::env::temp_dir().join(format!("harness_prefix_{}", session_id));
        cfg.goal = "keep the prompt prefix stable".to_string();
        cfg.auto_skill_router = false;
        let state = crate::state::AppState::new(cfg.clone());
        state
            .create_session_with_options(
                session_id.to_string(),
                "prefix".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "idle",
            )
            .await;
        let registry = state.get_registry_snapshot().await;
        let model = Arc::new(RecordingModel {
            calls: std::sync::Mutex::new(Vec::new()),
            answer: "ack".to_string(),
        });

        for prompt in prompts {
            let (_turn, prior, steer) = state
                .begin_turn_with_command(session_id, prompt, None, None)
                .await
                .expect("turn starts");
            let (tx, _rx) = mpsc::channel(64);
            let runner = AgentLoopRunner::new(
                session_id.to_string(),
                prompt.to_string(),
                cfg.clone(),
                registry.clone(),
                model.clone(),
                Some(state.clone()),
            )
            .with_prior_messages(prior)
            .with_steer_inbox(steer);
            let (_answer, msgs) = runner
                .run_with_messages(tx)
                .await
                .expect("turn completes");
            state.save_llm_messages(session_id, msgs).await;
        }
        model
    }

    /// The FIXED cost of a turn, measured deterministically.
    ///
    /// The A/B benchmark cannot answer "what does one request cost before the
    /// user says anything" - two runs of the same 16 tasks with the same binary
    /// differ by a mean absolute 26% per task, so a 16% effect is invisible in it.
    /// This measures the fixed part with no model involved at all, which is the
    /// only way to track it.
    ///
    /// The number is the payload that rides EVERY request and that nothing in the
    /// conversation can compact away: the base system prompt, the skills
    /// catalogue, the standing goal, and the tool schema. The tools array is
    /// ~5,838 tokens and the skills catalogue tail ~851 (both printed by this
    /// test); the budget below is pinned just above the measured total so a
    /// change that grows the fixed part is caught here rather than in production.
    ///
    /// Run `cargo test --lib the_fixed_per_request_cost_is_measured -- --nocapture`.
    #[tokio::test]
    async fn the_fixed_per_request_cost_is_measured() {
        let model = drive_turns("ses_fixed_cost", &["say hi"]).await;
        let calls = model.calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "one model call for one prompt");
        let (messages, tools) = &calls[0];

        let system_text: String = messages
            .iter()
            .filter(|m| m.role == "system")
            .map(|m| m.content.clone().unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n");
        let conversation_text: String = messages
            .iter()
            .filter(|m| m.role != "system")
            .map(|m| m.content.clone().unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n");
        let tools_text = tools.to_string();

        // The engine's own estimator, so these numbers and the numbers the
        // runtime's budget meter uses are computed the same way.
        let system_toks = crate::engine::context::estimate_tool_schema_tools(
            &serde_json::json!(system_text),
        );
        let conv_toks = crate::engine::context::estimate_tool_schema_tools(
            &serde_json::json!(conversation_text),
        );
        let tool_toks = crate::engine::context::estimate_tool_schema_tools(tools);

        eprintln!(
            "FIXED PER-REQUEST COST  system={system_toks} tok ({} B)  tools={tool_toks} tok ({} B)  \
             conversation={conv_toks} tok ({} B)  TOTAL={} tok",
            system_text.len(),
            tools_text.len(),
            conversation_text.len(),
            system_toks + tool_toks + conv_toks
        );
        if let Some(i) = system_text.find("Available Workspace Skills") {
            let tail = &system_text[i..];
            eprintln!(
                "    skills catalogue: ~{} tok ({} B)",
                crate::engine::context::estimate_tool_schema_tools(
                    &serde_json::json!(tail.to_string())
                ),
                tail.len()
            );
        }

        // The skills catalogue is on every request and nothing in these 16
        // benchmark tasks ever used a skill. Round 2 flagged it as the clearest
        // removable waste; this is the number that would have to fall.
        assert!(
            system_toks + tool_toks > 0,
            "the fixed cost must be measurable at all"
        );
        // A budget, so a future change that grows the fixed part is caught here
        // rather than in production. It is pinned just above the measured total
        // (8,134 tokens: system 2,296 + tools 5,838); the point is the canary.
        // The last raise (7,700 -> 8,050) came with the SKILLS wave, measured:
        // the new `read_skill` tool (~94 in the schema canary) plus the
        // create_skill playbook guidance in the tools array, and the
        // read_skill workflow paragraph in the skills catalogue tail - a
        // real capability (skills the model can actually call mid-turn), so
        // the budget moved by the measured amount, not by a guess.
        // Raised 8,050 -> 8,200 at the MODIFY wave on a MEASURED 8,134: the
        // `request_mode_switch` schema (~142 in the schema canary, +7 in the
        // prompt's tool list) is the one new tool; nothing else grew.
        assert!(
            system_toks + tool_toks <= 8_200,
            "the fixed per-request cost is ~{} tokens; that is a cost on EVERY turn, \
             so it must not grow silently",
            system_toks + tool_toks
        );
    }

    /// Wave 8H, item 1: the prompt prefix must not move between turns.
    ///
    /// Every request after the first must be a strict extension of the
    /// previous one - the same messages, byte for byte, in the same order,
    /// with only new messages appended AFTER them. That extension is what
    /// a provider's prompt cache can hit; one reordered or rewritten
    /// message throws the whole discount away for every later turn. The
    /// tool schema rides every request and must not move either.
    #[tokio::test]
    async fn the_request_prefix_is_identical_across_consecutive_turns() {
        let model =
            drive_turns("ses_prefix_ext", &["first message", "second message", "third message"])
                .await;
        let calls = model.calls.lock().unwrap();
        assert_eq!(calls.len(), 3, "one model call per turn");
        let req1 = &calls[0].0;
        let req2 = &calls[1].0;
        let req3 = &calls[2].0;

        // The system message never moves and never changes.
        assert_eq!(req1[0].role, "system");
        assert_eq!(canonical(&req1[0]), canonical(&req2[0]));
        assert_eq!(canonical(&req1[0]), canonical(&req3[0]));

        // Request 2 extends request 1; request 3 extends request 2.
        assert!(req2.len() > req1.len(), "turn 2 must add messages");
        for (i, m1) in req1.iter().enumerate() {
            assert_eq!(
                canonical(m1),
                canonical(&req2[i]),
                "message {} moved or changed between turn 1 and turn 2",
                i
            );
        }
        for (i, m2) in req2.iter().enumerate() {
            assert_eq!(
                canonical(m2),
                canonical(&req3[i]),
                "message {} moved or changed between turn 2 and turn 3",
                i
            );
        }

        // The tool schema rides every request unchanged.
        let schema1 = calls[0].1.to_string();
        assert_eq!(schema1, calls[1].1.to_string(), "the tool schema moved between turns");
        assert_eq!(schema1, calls[2].1.to_string(), "the tool schema moved between turns");
    }

    /// The standing goal is ONE banner per conversation, at a fixed depth.
    ///
    /// It used to be appended afresh on every turn, which landed a new copy
    /// directly before each user message - and piled N copies of the same
    /// objective (~85 tokens each, plus stale copies of an old one) into every
    /// request, the exact duplicate-directive waste the skill dedupe exists to
    /// prevent. Depth is still the thing that could silently break the prefix,
    /// so it is pinned here alongside the count: the banner sits where the
    /// first turn put it, byte-identical, and there is only ever one of it.
    #[tokio::test]
    async fn the_standing_goal_is_one_banner_at_a_fixed_depth() {
        let model = drive_turns("ses_goal_pos", &["alpha", "beta", "gamma"]).await;
        let calls = model.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        for (turn, (req, _tools)) in calls.iter().enumerate() {
            let n = req.len();
            assert!(n >= 2, "turn {} needs at least two messages", turn + 1);
            assert_eq!(
                req[n - 1].role, "user",
                "turn {}: the turn's own prompt must be the last message",
                turn + 1
            );
            let banners: Vec<&str> = req
                .iter()
                .filter(|m| m.role == "system")
                .filter_map(|m| m.content.as_deref())
                .filter(|c| c.starts_with("[STANDING GOAL]"))
                .collect();
            assert_eq!(
                banners.len(),
                1,
                "turn {}: one banner per goal, not one per turn: {:?}",
                turn + 1,
                banners
            );
            assert!(
                banners[0].contains("keep the prompt prefix stable"),
                "turn {}: the banner must name the live goal",
                turn + 1
            );
        }
        // The banner never moves and never changes: turn 3's request still
        // carries turn 1's copy at the same depth, byte-identical.
        assert_eq!(
            canonical(&calls[0].0[1]),
            canonical(&calls[2].0[1]),
            "the banner must not move between turns"
        );
    }
}

#[cfg(test)]
mod empty_reply_tests {
    use super::*;
    use crate::models::ModelTurnResult;
    use async_trait::async_trait;

    /// A model that answers with EMPTY text, every time, and runs no tools -
    /// the shape of a content-filter trip, a provider glitch, or a reply that
    /// is only reasoning. It records every request it is handed.
    struct EmptyModel {
        calls: std::sync::Mutex<Vec<Vec<ChatMessage>>>,
    }

    #[async_trait]
    impl ModelAdapter for EmptyModel {
        async fn stream_completion(
            &self,
            messages: &[ChatMessage],
            _tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            self.calls.lock().unwrap().push(messages.to_vec());
            Ok(ModelTurnResult {
                content: Some(String::new()),
                reasoning_content: None,
                tool_calls: Vec::new(),
                finish_reason: Some("stop".to_string()),
                estimated_tokens: 1,
                prompt_tokens: 0,
                completion_tokens: 0,
                cached_tokens: 0,
            })
        }
    }

    /// Empty the first time, then a real answer: the nudge is what turns a
    /// silent empty completion into a turn that actually answers.
    struct EmptyThenAnswerModel {
        calls: std::sync::Mutex<Vec<Vec<ChatMessage>>>,
    }

    #[async_trait]
    impl ModelAdapter for EmptyThenAnswerModel {
        async fn stream_completion(
            &self,
            messages: &[ChatMessage],
            _tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            let mut seen = self.calls.lock().unwrap();
            seen.push(messages.to_vec());
            let first = seen.len() == 1;
            Ok(ModelTurnResult {
                content: Some(if first {
                    String::new()
                } else {
                    "here is the answer".to_string()
                }),
                reasoning_content: None,
                tool_calls: Vec::new(),
                finish_reason: Some("stop".to_string()),
                estimated_tokens: 1,
                prompt_tokens: 0,
                completion_tokens: 0,
                cached_tokens: 0,
            })
        }
    }

    /// Drive one turn through the real state + runner path and return what the
    /// operator would see: the final answer, the message list, and the events.
    async fn drive_one_turn<M>(
        session_id: &str,
        model: Arc<M>,
    ) -> (String, Vec<ChatMessage>, Vec<HarnessEvent>)
    where
        M: ModelAdapter + Send + Sync + 'static,
    {
        let mut cfg = HarnessConfig::default();
        cfg.auto_skill_router = false;
        let state = crate::state::AppState::new(cfg.clone());
        state
            .create_session_with_options(
                session_id.to_string(),
                "empty".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "idle",
            )
            .await;
        let registry = state.get_registry_snapshot().await;
        let prompt = "say something";
        let (_turn, prior, steer) = state
            .begin_turn_with_command(session_id, prompt, None, None)
            .await
            .expect("turn starts");
        let (tx, mut rx) = mpsc::channel(256);
        let runner = AgentLoopRunner::new(
            session_id.to_string(),
            prompt.to_string(),
            cfg.clone(),
            registry.clone(),
            model,
            Some(state.clone()),
        )
        .with_prior_messages(prior)
        .with_steer_inbox(steer);
        let (answer, msgs) = runner.run_with_messages(tx).await.expect("the turn completes");
        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        (answer, msgs, events)
    }

    /// An empty reply with NO tool calls is not a silent success.
    ///
    /// The nudge used to fire only when tools had run, so a reply that was empty
    /// AND tool-less completed the turn: status "completed", an empty bubble,
    /// auto-continue reset, the prompt consumed, and no error anywhere. One
    /// nudge first, whatever the tool count - and the nudge is what the model
    /// is actually handed.
    #[tokio::test]
    async fn an_empty_reply_with_no_tool_calls_is_nudged_not_silently_completed() {
        let model = Arc::new(EmptyThenAnswerModel {
            calls: std::sync::Mutex::new(Vec::new()),
        });
        let (answer, _msgs, _events) = drive_one_turn("ses_empty_nudge", model.clone()).await;

        let seen = model.calls.lock().unwrap();
        assert_eq!(
            seen.len(),
            2,
            "the empty reply must earn exactly one nudge, not a silent completion"
        );
        let nudged = seen[1].iter().any(|m| {
            m.role == "user"
                && m.content
                    .as_deref()
                    .is_some_and(|c| c.contains("did not write a user-facing response"))
        });
        assert!(
            nudged,
            "the second request must carry the nudge: {:?}",
            seen[1].last().map(|m| m.content.clone())
        );
        drop(seen);
        assert_eq!(
            answer, "here is the answer",
            "the turn must recover instead of completing empty"
        );
    }

    /// The SECOND empty reply still completes the turn - but never silently.
    ///
    /// An operator has to be able to tell "the model said nothing" from "the
    /// model finished": an empty bubble under a completed status says only the
    /// second. The turn says so, in a warning, before it completes.
    #[tokio::test]
    async fn a_second_empty_reply_says_so_instead_of_completing_silently() {
        let model = Arc::new(EmptyModel {
            calls: std::sync::Mutex::new(Vec::new()),
        });
        let (answer, _msgs, events) = drive_one_turn("ses_empty_twice", model.clone()).await;

        let seen = model.calls.lock().unwrap();
        assert_eq!(
            seen.len(),
            2,
            "one nudge and then give up: a persistently silent model must not loop"
        );
        drop(seen);
        assert!(
            answer.trim().is_empty(),
            "the empty answer is reported as empty, not faked: {answer:?}"
        );
        let noticed = events.iter().any(|e| match e {
            HarnessEvent::Warning { message } => message.contains("empty answer"),
            _ => false,
        });
        assert!(
            noticed,
            "the operator must be told the model produced nothing: {events:?}"
        );
        // The turn still completes, so the session's lifecycle stays intact.
        assert!(
            events
                .iter()
                .any(|e| matches!(e, HarnessEvent::SessionCompleted { .. })),
            "the completion event must still fire: {events:?}"
        );
    }

    /// Answers with a tool call, then replies empty, then answers. The tool
    /// call is deliberately unparseable: it keeps the run going one more step
    /// without executing anything, which is the shape of "a later step in the
    /// same run goes silent after an earlier step answered".
    struct AnswerThenEmptyThenAnswerModel {
        calls: std::sync::Mutex<Vec<Vec<ChatMessage>>>,
    }

    #[async_trait]
    impl ModelAdapter for AnswerThenEmptyThenAnswerModel {
        async fn stream_completion(
            &self,
            messages: &[ChatMessage],
            _tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            let attempt = {
                let mut calls = self.calls.lock().unwrap();
                calls.push(messages.to_vec());
                calls.len()
            };
            Ok(match attempt {
                1 => ModelTurnResult {
                    content: Some("done".to_string()),
                    tool_calls: vec![crate::engine::context::ToolCall {
                        id: "call_1".to_string(),
                        r#type: "function".to_string(),
                        function: crate::engine::context::ToolFunctionCall {
                            name: "no_such_tool".to_string(),
                            arguments: "not json".to_string(),
                        },
                    }],
                    finish_reason: Some("tool_calls".to_string()),
                    estimated_tokens: 1,
                    ..Default::default()
                },
                2 => ModelTurnResult {
                    // Reasoning only: `content` is None, so the old check kept
                    // the stale "done" from step 1 and skipped the nudge.
                    content: None,
                    reasoning_content: Some("still thinking".to_string()),
                    finish_reason: Some("stop".to_string()),
                    estimated_tokens: 1,
                    ..Default::default()
                },
                _ => ModelTurnResult {
                    content: Some("recovered".to_string()),
                    finish_reason: Some("stop".to_string()),
                    estimated_tokens: 1,
                    ..Default::default()
                },
            })
        }
    }

    /// An earlier answer in the same run must not silence a later empty reply.
    ///
    /// `final_answer` is run-scoped: after step 1 answered "done", step 2's
    /// empty reply inherited it, so the nudge and the warning were both
    /// skipped and the turn completed claiming "done" while its last reply
    /// said nothing. Emptiness is now judged on the current reply.
    #[tokio::test]
    async fn a_stale_answer_does_not_defeat_the_empty_reply_nudge() {
        let model = Arc::new(AnswerThenEmptyThenAnswerModel {
            calls: std::sync::Mutex::new(Vec::new()),
        });
        let (answer, _msgs, _events) = drive_one_turn("ses_stale_answer", model.clone()).await;

        let seen = model.calls.lock().unwrap();
        assert_eq!(
            seen.len(),
            3,
            "the empty step must earn a nudge even though an earlier step answered"
        );
        drop(seen);
        assert_eq!(
            answer, "recovered",
            "the turn must recover from the empty reply, not fall back to the stale answer"
        );
    }

    /// Answers once, with no provider usage report - the shape that made the
    /// loop fall back to its own estimate.
    struct OneAnswerModel {
        calls: std::sync::Mutex<Vec<Vec<ChatMessage>>>,
    }

    #[async_trait]
    impl ModelAdapter for OneAnswerModel {
        async fn stream_completion(
            &self,
            messages: &[ChatMessage],
            _tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            self.calls.lock().unwrap().push(messages.to_vec());
            Ok(ModelTurnResult {
                content: Some("a fairly long answer, so its own weight is visible".to_string()),
                reasoning_content: None,
                tool_calls: Vec::new(),
                finish_reason: Some("stop".to_string()),
                estimated_tokens: 12,
                prompt_tokens: 0,
                completion_tokens: 0,
                cached_tokens: 0,
            })
        }
    }

    /// The prompt figure is the REQUEST's size. It used to be measured after
    /// the reply was pushed into the context, so with no provider usage every
    /// reply was billed twice: once as prompt and once as completion.
    #[tokio::test]
    async fn a_usage_less_provider_is_charged_the_prompt_it_was_sent() {
        let model = Arc::new(OneAnswerModel {
            calls: std::sync::Mutex::new(Vec::new()),
        });
        let (_answer, _msgs, events) = drive_one_turn("ses_prompt_metric", model.clone()).await;

        let sent = {
            let calls = model.calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            calls[0].clone()
        };
        let expected = ConversationContext::from_messages(sent, 4096).estimate_tokens();
        let reported = events
            .iter()
            .find_map(|e| match e {
                HarnessEvent::TokenUsageUpdate { prompt_tokens, .. } => Some(*prompt_tokens),
                _ => None,
            })
            .expect("the loop reports usage every step");
        assert_eq!(
            reported, expected,
            "the prompt must be measured before the reply is appended"
        );
    }
}

#[cfg(test)]
mod turn_input_tests {
    use super::*;

    fn attachment(name: &str) -> ChatAttachment {
        ChatAttachment {
            kind: "file".into(),
            name: name.into(),
            mime_type: "text/plain".into(),
            size_bytes: 3,
            data_url: None,
            text_content: Some("abc".into()),
        }
    }

    /// The dedupe compares the WHOLE message. Comparing only the text dropped
    /// new attachments whenever the previous turn left an identical prompt at
    /// the end of the history (a failed turn does exactly that).
    #[test]
    fn the_same_prompt_with_new_attachments_is_a_new_turn() {
        let mut messages = vec![ChatMessage::user("hello")];
        push_turn_task(&mut messages, "hello", &[attachment("a.txt")]);
        assert_eq!(messages.len(), 2, "the turn's attachments must not be dropped");
        assert_eq!(messages[1].attachments.len(), 1);

        // The exact same turn twice is still not appended twice.
        push_turn_task(&mut messages, "hello", &[attachment("a.txt")]);
        assert_eq!(messages.len(), 2);
    }

    /// The pin is what keeps the turn's request out of the fold, so it must
    /// name the NEWEST copy - a steer message repeating the words is more
    /// current than the turn's opening message - and must not fire for an
    /// empty turn.
    #[test]
    fn the_turn_request_pin_finds_the_newest_matching_message() {
        let messages = vec![
            ChatMessage::system("sys"),
            ChatMessage::user("same request"),
            ChatMessage::assistant(Some("a".into()), None, None),
            ChatMessage::user("same request"),
            ChatMessage::assistant(Some("b".into()), None, None),
        ];
        assert_eq!(turn_request_pin(&messages, "same request", &[]), Some(3));
        assert_eq!(turn_request_pin(&messages, "not there", &[]), None);
        assert_eq!(turn_request_pin(&messages, "", &[]), None);

        // Attachments are part of the identity: same words, different files.
        let with_file = vec![ChatMessage::user_with_attachments(
            "look",
            vec![attachment("a.txt")],
        )];
        assert_eq!(turn_request_pin(&with_file, "look", &[]), None);
        assert_eq!(
            turn_request_pin(&with_file, "look", &[attachment("a.txt")]),
            Some(0)
        );
    }
}

#[cfg(test)]
mod advertised_tools_tests {
    use super::*;

    async fn runner_for(cfg: HarnessConfig, depth: usize) -> AgentLoopRunner {
        let state = crate::state::AppState::new(cfg.clone());
        let registry = state.get_registry_snapshot().await;
        let model: Arc<dyn ModelAdapter> = Arc::new(crate::models::mock_client::MockClient);
        let runner = AgentLoopRunner::new(
            "ses_advertise".into(),
            "t".into(),
            cfg,
            registry,
            model,
            None,
        );
        if depth > 0 {
            runner.with_subagent("sub_1".into(), "worker".into(), None, depth)
        } else {
            runner
        }
    }

    /// The prompt is part of what the model believes it can do. It must name
    /// exactly what the request carries - the same two filters the tool schema
    /// applies (max depth, knowledge mode) - or it sends the model after tools
    /// that are not there.
    #[tokio::test]
    async fn the_prompt_names_only_the_tools_the_request_carries() {
        let root = runner_for(HarnessConfig::default(), 0).await;
        let prompt = root.build_system_prompt();
        assert!(prompt.contains("`invoke_subagent`"), "the root may delegate");
        assert!(prompt.contains("`read_file`"), "the root has filesystem tools");

        let deep = runner_for(HarnessConfig::default(), 2).await;
        assert!(
            !deep.build_system_prompt().contains("`invoke_subagent`"),
            "a max-depth worker cannot delegate, so it must not be told it can"
        );

        let mut kcfg = HarnessConfig::default();
        kcfg.knowledge_only = true;
        let knowledge = runner_for(kcfg, 0).await;
        let kprompt = knowledge.build_system_prompt();
        let offenders: Vec<&str> = kprompt
            .lines()
            .filter(|l| l.contains("`read_file`") || l.contains("`write_file`"))
            .collect();
        assert!(
            offenders.is_empty(),
            "knowledge mode carries no filesystem tools, but the prompt says: {offenders:?}"
        );
        // Assert on the TOOL LIST line, not the whole prompt: the search
        // guidance below also contains `web_search`, so a whole-prompt
        // contains() would pass even if the tool were filtered out.
        let tool_line = kprompt
            .lines()
            .find(|l| l.contains("Everything is a Plugin"))
            .expect("the prompt names the tool surface");
        assert!(
            tool_line.contains("`web_search`"),
            "web tools stay in knowledge mode: {tool_line}"
        );
        assert!(
            !tool_line.contains("`read_file`"),
            "knowledge mode carries no filesystem tools: {tool_line}"
        );
        // When a search tool is carried, the prompt tells the model not to
        // answer from memory alone; it is appended only when the request
        // actually carries web_search (the same filter the tool list applies).
        assert!(
            kprompt.contains("do not answer strictly from your knowledge"),
            "knowledge mode carries web_search, so the prompt must say to use it"
        );
    }

    /// The prompt is paid for on EVERY turn, so the same guidance in two
    /// sections is pure waste. This canary fails when a substantial line is
    /// sent twice - short lines (the workspace path, punctuation) are exempt
    /// because repetition there is structural, not duplicated guidance.
    #[tokio::test]
    async fn no_substantial_prompt_line_is_sent_twice() {
        let mut cfg = HarnessConfig::default();
        cfg.orchestrator.enabled = true;
        let runner = runner_for(cfg, 0).await;
        let prompt = runner.build_system_prompt();
        let mut seen: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        for line in prompt.lines() {
            let t = line.trim();
            if t.len() < 40 {
                continue;
            }
            *seen.entry(t).or_default() += 1;
        }
        let mut dupes: Vec<(&str, usize)> = seen.into_iter().filter(|(_, n)| *n > 1).collect();
        dupes.sort();
        assert!(dupes.is_empty(), "the prompt repeats these lines: {dupes:#?}");
    }
}

#[cfg(test)]
mod modify_mode_tests {
    use super::*;
    use crate::models::ModelTurnResult;
    use async_trait::async_trait;

    async fn modify_runner(cfg: HarnessConfig) -> AgentLoopRunner {
        let state = crate::state::AppState::new(cfg.clone());
        let registry = state.get_registry_snapshot().await;
        let model: Arc<dyn ModelAdapter> = Arc::new(crate::models::mock_client::MockClient);
        AgentLoopRunner::new(
            "ses_modify".into(),
            "t".into(),
            cfg,
            registry,
            model,
            None,
        )
        .with_modify_mode(true)
    }

    /// The prompt's tool line and the schema are the same set, and it is the
    /// allowlist: the model must never be told about a tool the request does
    /// not carry (or the reverse).
    #[tokio::test]
    async fn modify_mode_advertises_exactly_the_allowlist() {
        let runner = modify_runner(HarnessConfig::default()).await;

        let (schema, _tokens) = runner.registry.get_tools_schema_for_modify_mode();
        let mut names: Vec<String> = schema
            .as_array()
            .expect("schema array")
            .iter()
            .filter_map(|t| t.get("function")?.get("name")?.as_str().map(str::to_string))
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec!["manage_tools".to_string(), "request_mode_switch".to_string()],
            "the modify surface is exactly the allowlist"
        );

        let prompt = runner.build_system_prompt();
        let tool_line = prompt
            .lines()
            .find(|l| l.contains("Everything is a Plugin"))
            .expect("the prompt names the tool surface");
        for name in crate::plugins::MODIFY_MODE_TOOL_ALLOWLIST {
            assert!(tool_line.contains(&format!("`{name}`")), "{name} missing: {tool_line}");
        }
        for absent in ["`read_file`", "`bash`", "`invoke_subagent`", "`web_search`"] {
            assert!(
                !tool_line.contains(absent),
                "{absent} must not be advertised in Modify mode: {tool_line}"
            );
        }
        assert!(
            prompt.contains("Execution Mode: Modify (tool management only)"),
            "the Modify section is missing"
        );
    }

    /// Modify wins over knowledge_only: intersecting the two filters would drop
    /// `manage_tools` (a filesystem-adjacent tool to the knowledge rule) and
    /// leave the mode with nothing to do.
    #[tokio::test]
    async fn modify_mode_takes_precedence_over_knowledge_only() {
        let mut cfg = HarnessConfig::default();
        cfg.knowledge_only = true;
        let runner = modify_runner(cfg).await;
        let prompt = runner.build_system_prompt();
        let tool_line = prompt
            .lines()
            .find(|l| l.contains("Everything is a Plugin"))
            .expect("the prompt names the tool surface");
        assert!(tool_line.contains("`manage_tools`"), "{tool_line}");
        assert!(tool_line.contains("`request_mode_switch`"), "{tool_line}");
    }

    /// The normal runner is untouched: the same registry advertises far more
    /// than the allowlist when modify mode is off.
    #[tokio::test]
    async fn the_normal_runner_is_unaffected() {
        let runner = modify_runner(HarnessConfig::default()).await;
        let normal = runner.registry.get_tools_schema_for_mode(true, false);
        assert!(
            normal.as_array().expect("array").len() > 2,
            "normal mode must keep its full surface"
        );
        let prompt = runner.build_system_prompt();
        assert!(prompt.contains("`read_file`"), "normal prompt keeps filesystem tools");
    }

    /// A model that asks for bash once, then answers. If the guard were
    /// missing, bash would run.
    struct BashThenAnswerModel {
        calls: std::sync::Mutex<usize>,
    }

    #[async_trait]
    impl ModelAdapter for BashThenAnswerModel {
        async fn stream_completion(
            &self,
            _messages: &[ChatMessage],
            _tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            let mut n = self.calls.lock().unwrap();
            *n += 1;
            if *n == 1 {
                Ok(ModelTurnResult {
                    content: Some("calling bash".to_string()),
                    tool_calls: vec![crate::engine::context::ToolCall {
                        id: "call_bash".to_string(),
                        r#type: "function".to_string(),
                        function: crate::engine::context::ToolFunctionCall {
                            name: "bash".to_string(),
                            arguments: serde_json::json!({ "command": "echo SHOULD_NOT_RUN" })
                                .to_string(),
                        },
                    }],
                    finish_reason: Some("tool_calls".to_string()),
                    estimated_tokens: 1,
                    ..Default::default()
                })
            } else {
                Ok(ModelTurnResult {
                    content: Some("done".to_string()),
                    finish_reason: Some("stop".to_string()),
                    estimated_tokens: 1,
                    ..Default::default()
                })
            }
        }
    }

    /// The execution guard refuses a non-allowlisted tool BY NAME, before
    /// dispatch - defense in depth even if a schema bug advertised more.
    #[tokio::test]
    async fn the_guard_blocks_bash_with_a_named_error() {
        let mut cfg = HarnessConfig::default();
        cfg.allow_privileged_shell = true;
        cfg.auto_skill_router = false;
        let state = crate::state::AppState::new(cfg.clone());
        let id = "ses_modify_guard";
        state
            .create_session_with_options(
                id.to_string(),
                "modify".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "idle",
            )
            .await;
        let registry = state.get_registry_snapshot().await;
        let (_turn, prior, steer) = state
            .begin_turn_with_command(id, "go", None, None)
            .await
            .expect("turn starts");
        let (tx, _rx) = mpsc::channel(256);
        let runner = AgentLoopRunner::new(
            id.to_string(),
            "go".to_string(),
            cfg,
            registry,
            Arc::new(BashThenAnswerModel {
                calls: std::sync::Mutex::new(0),
            }),
            Some(state),
        )
        .with_modify_mode(true)
        .with_prior_messages(prior)
        .with_steer_inbox(steer);
        let (_answer, msgs) = runner.run_with_messages(tx).await.expect("turn completes");
        let tool_reply = msgs
            .iter()
            .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("call_bash"))
            .and_then(|m| m.content.clone())
            .expect("the bash call got a tool reply");
        assert!(
            tool_reply.contains("not available in Modify mode")
                && tool_reply.contains("available: manage_tools, request_mode_switch"),
            "the refusal must name the mode and the allowlist: {tool_reply}"
        );
        assert!(
            !tool_reply.contains("SHOULD_NOT_RUN"),
            "bash actually executed: {tool_reply}"
        );
    }
}

#[cfg(test)]
mod swarm_guard_tests {
    use super::*;
    use crate::models::ModelTurnResult;
    use async_trait::async_trait;
    use std::sync::Mutex;

    /// Empty first, then a real answer: a Stop swallowed by the swarm guard
    /// lets the empty-reply nudge start the second call.
    struct EmptyThenAnswerModel {
        calls: Mutex<Vec<Vec<ChatMessage>>>,
    }

    #[async_trait]
    impl ModelAdapter for EmptyThenAnswerModel {
        async fn stream_completion(
            &self,
            messages: &[ChatMessage],
            _tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            let attempt = {
                let mut calls = self.calls.lock().unwrap();
                calls.push(messages.to_vec());
                calls.len()
            };
            Ok(ModelTurnResult {
                content: Some(if attempt == 1 {
                    String::new()
                } else {
                    "recovered".to_string()
                }),
                reasoning_content: None,
                tool_calls: Vec::new(),
                finish_reason: Some("stop".to_string()),
                estimated_tokens: 1,
                ..Default::default()
            })
        }
    }

    /// Start one real turn and hand back the pieces a guard test needs: the
    /// runner, the event channel, this session's board, and the cancel token.
    async fn start_turn(
        session_id: &str,
        model: Arc<dyn ModelAdapter>,
    ) -> (
        AgentLoopRunner,
        mpsc::Sender<HarnessEvent>,
        mpsc::Receiver<HarnessEvent>,
        crate::engine::swarm::SwarmBoard,
        Arc<tokio::sync::Notify>,
    ) {
        let mut cfg = HarnessConfig::default();
        cfg.auto_skill_router = false;
        let state = crate::state::AppState::new(cfg.clone());
        state
            .create_session_with_options(
                session_id.to_string(),
                "guard".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "idle",
            )
            .await;
        let swarm = state.get_or_create_swarm(session_id).await;
        let registry = state.get_registry_snapshot().await;
        let (_turn, prior, steer) = state
            .begin_turn_with_command(session_id, "go", None, None)
            .await
            .expect("turn starts");
        let cancel = Arc::new(tokio::sync::Notify::new());
        let (tx, rx) = mpsc::channel(256);
        let runner = AgentLoopRunner::new(
            session_id.to_string(),
            "go".to_string(),
            cfg,
            registry,
            model,
            Some(state),
        )
        .with_prior_messages(prior)
        .with_steer_inbox(steer)
        .with_cancel_notify(cancel.clone());
        (runner, tx, rx, swarm, cancel)
    }

    /// A Stop pressed while the guard waits must end the turn. The wait consumed
    /// the one stored permit; falling through ran the empty-reply nudge and made
    /// another model call after the operator had already stopped.
    #[tokio::test]
    async fn a_stop_during_the_swarm_guard_ends_the_turn() {
        let model = Arc::new(EmptyThenAnswerModel {
            calls: Mutex::new(Vec::new()),
        });
        let (runner, tx, _rx, swarm, cancel) = start_turn("ses_guard_stop", model.clone()).await;
        swarm
            .register_subagent("sub_1", "verifier", "check the build", None)
            .await;

        let cancel_later = cancel.clone();
        let swarm_later = swarm.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            cancel_later.notify_one();
            // Let the worker finish only after the Stop, so the buggy path
            // (nudge -> another model call) cannot hang on a 25s guard wait.
            tokio::time::sleep(Duration::from_millis(250)).await;
            swarm_later
                .update_subagent_status("sub_1", "completed", None)
                .await;
        });

        let (answer, _msgs) = runner
            .run_with_messages(tx)
            .await
            .expect("a stopped turn is an Ok outcome");

        let calls = model.calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            1,
            "no model call may start after the Stop was consumed by the guard"
        );
        drop(calls);
        assert!(
            answer.contains("stopped"),
            "the turn must report the stop, not a recovered answer: {answer}"
        );
    }

    /// Board messages already summarized in the guard's note must advance the
    /// inbox cursor; otherwise the very next step delivers them a second time.
    #[tokio::test]
    async fn board_messages_delivered_by_the_guard_are_not_delivered_twice() {
        let model = Arc::new(EmptyThenAnswerModel {
            calls: Mutex::new(Vec::new()),
        });
        let (runner, tx, _rx, swarm, _cancel) = start_turn("ses_guard_dupe", model.clone()).await;
        swarm
            .register_subagent("sub_1", "verifier", "check the build", None)
            .await;

        let swarm_later = swarm.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            swarm_later
                .post_message("sub_1", Some("coordinator".into()), "WORKER RESULT: 42")
                .await;
            swarm_later
                .update_subagent_status("sub_1", "completed", None)
                .await;
        });

        let (_answer, _msgs) = runner
            .run_with_messages(tx)
            .await
            .expect("the turn completes");

        let calls = model.calls.lock().unwrap();
        assert_eq!(calls.len(), 2, "one empty reply, then the answer");
        let occurrences: usize = calls[1]
            .iter()
            .filter_map(|m| m.content.as_deref())
            .map(|c| c.matches("WORKER RESULT: 42").count())
            .sum();
        assert_eq!(
            occurrences, 1,
            "the guard note already carried the message; the inbox must not repeat it"
        );
    }

    /// A model that records exactly what went on the wire and answers once.
    #[derive(Default)]
    struct OneShotModel {
        calls: Mutex<Vec<(Vec<ChatMessage>, serde_json::Value)>>,
    }

    #[async_trait]
    impl ModelAdapter for OneShotModel {
        async fn stream_completion(
            &self,
            messages: &[ChatMessage],
            tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            self.calls
                .lock()
                .unwrap()
                .push((messages.to_vec(), tools.clone()));
            Ok(ModelTurnResult {
                content: Some("done".to_string()),
                finish_reason: Some("stop".to_string()),
                estimated_tokens: 1,
                ..Default::default()
            })
        }
    }

    /// Run one turn on an EXISTING state, so two runs can share a session.
    async fn run_turn_on(
        state: &crate::state::AppState,
        session_id: &str,
        model: Arc<dyn ModelAdapter>,
    ) -> Vec<ChatMessage> {
        let registry = state.get_registry_snapshot().await;
        let cfg = state.config.read().await.clone();
        let (_turn, prior, steer) = state
            .begin_turn_with_command(session_id, "go", None, None)
            .await
            .expect("turn starts");
        let (tx, _rx) = mpsc::channel(256);
        let runner = AgentLoopRunner::new(
            session_id.to_string(),
            "go".to_string(),
            cfg,
            registry,
            model,
            Some(state.clone()),
        )
        .with_prior_messages(prior)
        .with_steer_inbox(steer);
        let (_answer, msgs) = runner.run_with_messages(tx).await.expect("turn completes");
        msgs
    }

    fn first_request_has(model: &OneShotModel, needle: &str) -> bool {
        model.calls.lock().unwrap()[0]
            .0
            .iter()
            .filter_map(|m| m.content.as_deref())
            .any(|c| c.contains(needle))
    }

    /// The board read cursor used to be run-local, seeded at the board's
    /// latest seq. A worker that finishes BETWEEN two turns - the normal shape
    /// of an async subagent - was therefore skipped forever. It is per session
    /// now, so the next run starts where the last read stopped.
    #[tokio::test]
    async fn a_worker_result_posted_between_runs_reaches_the_next_run() {
        let mut cfg = HarnessConfig::default();
        cfg.auto_skill_router = false;
        let state = crate::state::AppState::new(cfg);
        let id = "ses_guard_cursor";
        state
            .create_session_with_options(
                id.to_string(),
                "guard".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "idle",
            )
            .await;
        let swarm = state.get_or_create_swarm(id).await;

        // Run 1 sees nothing.
        let m1 = Arc::new(OneShotModel::default());
        run_turn_on(&state, id, m1.clone()).await;
        assert!(!first_request_has(&m1, "WORKER RESULT"), "nothing posted yet");

        // The worker finishes after the turn ended.
        swarm
            .post_message("sub_1", Some("coordinator".into()), "WORKER RESULT: 42")
            .await;

        // Run 2 starts a fresh runner: it must still see the result.
        let m2 = Arc::new(OneShotModel::default());
        run_turn_on(&state, id, m2.clone()).await;
        assert!(
            first_request_has(&m2, "WORKER RESULT: 42"),
            "a result posted between turns must reach the next run: {:?}",
            m2.calls.lock().unwrap()[0].0
        );

        // And once read it is not delivered a third time.
        let m3 = Arc::new(OneShotModel::default());
        run_turn_on(&state, id, m3.clone()).await;
        assert!(
            !first_request_has(&m3, "WORKER RESULT: 42"),
            "read once, delivered once"
        );
    }

    /// Empty first, then a dead stream: enough to emit one mid-turn checkpoint
    /// and then fail the turn before any terminal save.
    struct EmptyThenFailModel {
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl ModelAdapter for EmptyThenFailModel {
        async fn stream_completion(
            &self,
            _messages: &[ChatMessage],
            _tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            // The runner's empty-reply nudge makes exactly one more call.
            if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                Ok(ModelTurnResult {
                    content: Some(String::new()),
                    finish_reason: Some("stop".to_string()),
                    estimated_tokens: 1,
                    ..Default::default()
                })
            } else {
                Err("stream died".to_string())
            }
        }
    }

    /// The inbox cursor is saved beside a checkpoint that is a fire-and-forget
    /// `try_send`. If the queue drops that snapshot and the turn then dies, a
    /// saved cursor would skip the worker result forever - it exists nowhere
    /// else. With no cursor saved, the next run redelivers it.
    #[tokio::test]
    async fn a_dropped_checkpoint_does_not_advance_the_inbox_cursor() {
        let mut cfg = HarnessConfig::default();
        cfg.auto_skill_router = false;
        let state = crate::state::AppState::new(cfg.clone());
        let id = "ses_guard_dropped_cursor";
        state
            .create_session_with_options(
                id.to_string(),
                "guard".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "idle",
            )
            .await;
        let swarm = state.get_or_create_swarm(id).await;
        swarm
            .post_message("sub_1", Some("coordinator".into()), "WORKER RESULT: 7")
            .await;
        let registry = state.get_registry_snapshot().await;
        let (_turn, prior, steer) = state
            .begin_turn_with_command(id, "go", None, None)
            .await
            .expect("turn starts");
        let (tx, _rx) = mpsc::channel(256);
        let runner = AgentLoopRunner::new(
            id.to_string(),
            "go".to_string(),
            cfg,
            registry,
            Arc::new(EmptyThenFailModel {
                calls: std::sync::atomic::AtomicUsize::new(0),
            }),
            Some(state.clone()),
        )
        .with_prior_messages(prior)
        .with_steer_inbox(steer)
        .with_context_checkpoint(|_snapshot| {
            // The checkpoint queue is full: every snapshot is dropped.
        });

        assert!(runner.run_with_messages(tx).await.is_err(), "the turn must die");
        assert_eq!(
            state.swarm_inbox_cursor(id, "coordinator").await,
            None,
            "the cursor must stay put so the dropped result redelivers"
        );
    }
}

#[cfg(test)]
mod context_meter_tests {
    use super::*;
    use crate::models::ModelTurnResult;
    use async_trait::async_trait;
    use std::sync::Mutex;

    /// Records exactly what went on the wire, then answers with fixed text.
    struct WireModel {
        calls: Mutex<Vec<(Vec<ChatMessage>, serde_json::Value)>>,
    }

    #[async_trait]
    impl ModelAdapter for WireModel {
        async fn stream_completion(
            &self,
            messages: &[ChatMessage],
            tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            self.calls
                .lock()
                .unwrap()
                .push((messages.to_vec(), tools.clone()));
            Ok(ModelTurnResult {
                content: Some("done".to_string()),
                finish_reason: Some("stop".to_string()),
                estimated_tokens: 1,
                ..Default::default()
            })
        }
    }

    /// The meter shows what the request carries. It used to show the
    /// conversation alone, short by the whole tool surface - the one part a
    /// fold can never reclaim.
    #[tokio::test]
    async fn the_context_meter_counts_the_tool_schemas_it_sends() {
        let mut cfg = HarnessConfig::default();
        cfg.auto_skill_router = false;
        let state = crate::state::AppState::new(cfg.clone());
        let id = "ses_meter_schema";
        state
            .create_session_with_options(
                id.to_string(),
                "meter".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "idle",
            )
            .await;
        let registry = state.get_registry_snapshot().await;
        let (_turn, prior, steer) = state
            .begin_turn_with_command(id, "go", None, None)
            .await
            .expect("turn starts");
        let model = Arc::new(WireModel {
            calls: Mutex::new(Vec::new()),
        });
        let (tx, mut rx) = mpsc::channel(256);
        let runner = AgentLoopRunner::new(
            id.to_string(),
            "go".to_string(),
            cfg,
            registry,
            model.clone(),
            Some(state),
        )
        .with_prior_messages(prior)
        .with_steer_inbox(steer);
        runner.run_with_messages(tx).await.expect("turn completes");

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        let reported = events
            .iter()
            .find_map(|e| match e {
                HarnessEvent::TokenUsageUpdate {
                    current_context_tokens,
                    ..
                } => Some(*current_context_tokens),
                _ => None,
            })
            .expect("the loop reports usage every step");

        let calls = model.calls.lock().unwrap();
        let (sent, tools) = &calls[0];
        // What the meter measured: the request, plus the reply it just got.
        let mut after = sent.clone();
        after.push(ChatMessage::assistant(Some("done".to_string()), None, None));
        let expected = ConversationContext::from_messages(after, 4096).estimate_tokens()
            + crate::engine::context::estimate_tool_schema_tools(tools);
        assert_eq!(
            reported, expected,
            "the meter must count the conversation AND the tool schemas"
        );
    }

    /// A stalled stream is a wait with no bound unless the runner imposes one:
    /// `MODEL_CALL_DEADLINE_AT` only clamps the client's own retry sleeps.
    struct HangingModel;

    #[async_trait]
    impl ModelAdapter for HangingModel {
        async fn stream_completion(
            &self,
            _messages: &[ChatMessage],
            _tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(ModelTurnResult::default())
        }
    }

    #[tokio::test]
    async fn a_hung_model_call_is_cut_at_its_deadline_and_never_retried() {
        let (tx, _rx) = mpsc::channel(8);
        let started = Instant::now();
        let err = stream_with_deadline(
            &HangingModel,
            &[],
            &serde_json::json!([]),
            &tx,
            &IdleDeadline::new(Duration::from_millis(60)),
        )
        .await
        .expect_err("a stalled stream must be cut");
        assert!(started.elapsed() < Duration::from_secs(5), "the wait is bounded");
        assert!(err.starts_with(MODEL_DEADLINE_ERROR), "unexpected error: {err}");
        assert_eq!(
            plan_model_retry(
                0,
                MAX_MODEL_RETRIES,
                &err,
                &IdleDeadline::new(Duration::from_secs(60))
            ),
            None,
            "a deadline cut is never retried: the stream may already have emitted part of an answer"
        );
    }

    /// A stream that keeps emitting is ALIVE, however long it runs: the cut is
    /// on silence, so a reasoning model thinking for minutes - or a long
    /// content reply - outruns the window instead of being cut mid-generation.
    /// The old total cap cut this call at its window (400ms); the idle
    /// watchdog re-arms on every delta and lets it finish (800ms).
    struct TrickleModel {
        emissions: usize,
        gap: Duration,
    }

    #[async_trait]
    impl ModelAdapter for TrickleModel {
        async fn stream_completion(
            &self,
            _messages: &[ChatMessage],
            _tools: &serde_json::Value,
            event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            for _ in 0..self.emissions {
                tokio::time::sleep(self.gap).await;
                let _ = event_tx
                    .send(HarnessEvent::ThoughtDelta {
                        delta: "thinking".into(),
                    })
                    .await;
            }
            Ok(ModelTurnResult {
                content: Some("done".into()),
                ..Default::default()
            })
        }
    }

    #[tokio::test]
    async fn an_active_stream_outruns_its_window_while_it_keeps_emitting() {
        let (tx, _rx) = mpsc::channel(64);
        // 16 emissions 50ms apart: the call lives ~800ms inside a 400ms
        // window. No gap ever goes silent long enough to cut - total length
        // is simply not the bound.
        let model = TrickleModel {
            emissions: 16,
            gap: Duration::from_millis(50),
        };
        let started = Instant::now();
        let (turn, _timing) = stream_with_deadline(
            &model,
            &[],
            &serde_json::json!([]),
            &tx,
            &IdleDeadline::new(Duration::from_millis(400)),
        )
        .await
        .expect("an actively generating stream is never cut");
        assert_eq!(turn.content.as_deref(), Some("done"));
        assert!(
            started.elapsed() >= Duration::from_millis(700),
            "the call ran its full course instead of being cut at the window"
        );
    }

    /// Silence is still what gets cut - measured from the LAST event, not
    /// from the call's start: a model that emits a delta and then wedges is
    /// cut one window later, and the error says so.
    struct ThenHangModel;

    #[async_trait]
    impl ModelAdapter for ThenHangModel {
        async fn stream_completion(
            &self,
            _messages: &[ChatMessage],
            _tools: &serde_json::Value,
            event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            let _ = event_tx
                .send(HarnessEvent::ThoughtDelta {
                    delta: "first".into(),
                })
                .await;
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(ModelTurnResult::default())
        }
    }

    #[tokio::test]
    async fn a_stream_that_wedges_after_its_first_event_is_cut_a_window_later() {
        let (tx, _rx) = mpsc::channel(8);
        let started = Instant::now();
        let err = stream_with_deadline(
            &ThenHangModel,
            &[],
            &serde_json::json!([]),
            &tx,
            &IdleDeadline::new(Duration::from_millis(150)),
        )
        .await
        .expect_err("a wedged stream must be cut");
        assert!(err.starts_with(MODEL_DEADLINE_ERROR), "unexpected error: {err}");
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(150) && elapsed < Duration::from_secs(5),
            "the cut follows the last event by one window, not the call's start: {elapsed:?}"
        );
    }
}

#[cfg(test)]
mod fold_ownership_tests {
    use super::*;
    use crate::models::ModelTurnResult;
    use async_trait::async_trait;

    struct NoopModel;

    #[async_trait]
    impl ModelAdapter for NoopModel {
        async fn stream_completion(
            &self,
            _messages: &[ChatMessage],
            _tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            Ok(ModelTurnResult::default())
        }
    }

    fn runner_for(
        state: &AppState,
        cfg: &HarnessConfig,
        registry: &PluginRegistry,
        cancel: Arc<tokio::sync::Notify>,
    ) -> AgentLoopRunner {
        AgentLoopRunner::new(
            "ses_fold_owner".to_string(),
            "go".to_string(),
            cfg.clone(),
            registry.clone(),
            Arc::new(NoopModel),
            Some(state.clone()),
        )
        .with_cancel_notify(cancel)
    }

    /// A subagent shares the parent's session id and state, but folds a
    /// different vector. Applying its map to the parent's checkpoints would
    /// drop boundaries it knows nothing about; the depth gate must leave them
    /// byte-identical. The owning runner is the positive control.
    #[tokio::test]
    async fn a_subagent_fold_never_remaps_the_parents_checkpoints() {
        let mut cfg = HarnessConfig::default();
        cfg.auto_skill_router = false;
        let state = AppState::new(cfg.clone());
        let id = "ses_fold_owner";
        state
            .create_session_with_options(
                id.into(),
                "fold".into(),
                "project".into(),
                None,
                None,
                None,
                "running",
            )
            .await;
        state
            .save_llm_messages(
                id,
                vec![
                    ChatMessage::system("sys"),
                    ChatMessage::user("keep me"),
                    ChatMessage::assistant(Some("reply".into()), None, None),
                    ChatMessage::user("next"),
                ],
            )
            .await;
        state
            .begin_turn_with_command(id, "go", None, None)
            .await
            .expect("turn starts");
        let parent_cancel = {
            let lock = state.sessions.read().await;
            lock.get(id).unwrap().cancel_notify.clone()
        };
        let registry = state.get_registry_snapshot().await;
        let parent = runner_for(&state, &cfg, &registry, parent_cancel);
        let child = runner_for(
            &state,
            &cfg,
            &registry,
            Arc::new(tokio::sync::Notify::new()),
        )
        .with_subagent(
            "sub_1".into(),
            "worker".into(),
            Some("coordinator".into()),
            1,
        );

        // A map from the CHILD's own fold: it keeps the first message and
        // drops every boundary after it.
        let child_folded = vec![ChatMessage::system("child summary")];
        let child_map = vec![Some(0), None, None, None, None, None];

        let snapshot = || async {
            let lock = state.sessions.read().await;
            let s = lock.get(id).unwrap();
            (
                serde_json::to_string(&s.checkpoints).unwrap(),
                serde_json::to_string(&s.llm_messages).unwrap(),
            )
        };
        let before = snapshot().await;
        assert!(!before.0.is_empty() && before.0 != "[]", "there is a checkpoint to protect");

        assert!(
            child.reconcile_fold_with_session(&child_map, &child_folded).await.is_none(),
            "a subagent's fold is not applied to the session"
        );
        assert_eq!(
            snapshot().await,
            before,
            "a subagent's fold must leave the parent's checkpoints and vector byte-identical"
        );

        // The owning runner may: the same map now moves the parent's state.
        assert!(parent
            .reconcile_fold_with_session(&child_map, &child_folded)
            .await
            .is_some());
        let after = snapshot().await;
        assert_eq!(after.1, serde_json::to_string(&child_folded).unwrap());
        let cps: Vec<crate::state::TurnCheckpoint> = serde_json::from_str(&after.0).unwrap();
        assert!(cps.is_empty(), "the map dropped every boundary: {cps:?}");
    }
}

#[cfg(test)]
mod tool_budget_tests {
    use super::*;
    use crate::plugins::ToolPlugin;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone, Copy)]
    enum Behavior {
        Hang,
        FailOnce,
    }

    /// A tool that spends the call's budget: either it never answers within an
    /// attempt, or it fails once and recovers.
    struct BudgetTool {
        attempts: AtomicUsize,
        behavior: Behavior,
    }

    #[async_trait]
    impl ToolPlugin for BudgetTool {
        fn name(&self) -> &str {
            "read_file"
        }

        fn description(&self) -> &str {
            "a test tool that spends the call budget"
        }

        fn contract(&self) -> ToolContract {
            ToolContract {
                name: "read_file".into(),
                description: "a test tool that spends the call budget".into(),
                category: "test".into(),
                permission_level: ToolPermission::ReadOnly,
                fields: Vec::new(),
                expected_output: Default::default(),
                failure_modes: Vec::new(),
                timeout_secs: 1,
                is_custom: true,
            }
        }

        async fn execute(
            &self,
            _args: serde_json::Value,
            _sandbox: &std::path::Path,
        ) -> Result<String, String> {
            let attempt = self.attempts.fetch_add(1, Ordering::SeqCst) + 1;
            match self.behavior {
                Behavior::Hang => {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    Ok("late".to_string())
                }
                Behavior::FailOnce => {
                    if attempt == 1 {
                        Err("connection reset by peer".to_string())
                    } else {
                        Ok("recovered".to_string())
                    }
                }
            }
        }
    }

    struct Run {
        outcome: ToolRetryRunResult,
        elapsed: Duration,
        attempts: usize,
        retries: usize,
    }

    async fn run_budget_tool(behavior: Behavior, timeout_secs: u64, max_attempts: usize) -> Run {
        let cfg = HarnessConfig::default();
        let mut registry = PluginRegistry::new(&cfg);
        let tool = Arc::new(BudgetTool {
            attempts: AtomicUsize::new(0),
            behavior,
        });
        registry.register(tool.clone());
        let contract = registry.get_contract("read_file");
        let ctx = SessionToolContext {
            session_id: "ses_tool_budget".into(),
            agent_id: "coordinator".into(),
            parent_id: None,
            depth: 0,
            max_depth: 2,
            state: None,
            swarm: None,
            event_tx: None,
            config: cfg,
            registry: registry.clone(),
            model: Arc::new(crate::models::mock_client::MockClient),
            cancel_notify: Arc::new(tokio::sync::Notify::new()),
            sandbox_roots: Vec::new(),
            pending_context_evictions: None,
        };
        let cancel = Arc::new(tokio::sync::Notify::new());
        let (tx, mut rx) = mpsc::channel(64);
        let started = Instant::now();
        let outcome = execute_tool_with_retries(
            &registry,
            contract.as_ref(),
            "read_file",
            "call_budget",
            &serde_json::json!({}),
            &std::env::temp_dir(),
            &ctx,
            &cancel,
            &tx,
            timeout_secs,
            max_attempts,
        )
        .await;
        let elapsed = started.elapsed();
        let mut retries = 0usize;
        while let Ok(event) = rx.try_recv() {
            if matches!(event, HarnessEvent::ToolRetryScheduled { .. }) {
                retries += 1;
            }
        }
        Run {
            outcome,
            elapsed,
            attempts: tool.attempts.load(Ordering::SeqCst),
            retries,
        }
    }

    /// One tool call has one budget: a hanging attempt must not hand the next
    /// attempt a fresh timeout_secs. Five attempts at one second each used to
    /// run five seconds under a single UI row.
    #[tokio::test]
    async fn tool_retries_share_one_budget_per_call() {
        let run = run_budget_tool(Behavior::Hang, 1, 5).await;
        assert_eq!(run.attempts, 1, "the first attempt spends the whole budget");
        assert_eq!(run.retries, 0, "a retry the budget refuses must not be announced");
        assert!(
            run.elapsed < Duration::from_secs(3),
            "one call must not run 5 x 1s: {:?}",
            run.elapsed
        );
        match run.outcome {
            ToolRetryRunResult::Completed {
                result: Err((err, _)),
                ..
            } => assert!(err.contains("timed out"), "unexpected error: {err}"),
            _ => panic!("a hanging tool must end as a timed-out error"),
        }
    }

    /// The shared budget must not kill retries that fit inside it.
    #[tokio::test]
    async fn a_retryable_failure_still_retries_inside_the_budget() {
        let run = run_budget_tool(Behavior::FailOnce, 5, 3).await;
        assert_eq!(run.attempts, 2, "the first failure retries while budget remains");
        assert_eq!(run.retries, 1);
        match run.outcome {
            ToolRetryRunResult::Completed {
                result: Ok(output), ..
            } => assert_eq!(output, "recovered"),
            _ => panic!("the retry should succeed"),
        }
    }

    /// An attempt gets what is left, never the full timeout again - and a
    /// retry pause never outlives the budget it is paid from.
    #[test]
    fn an_attempt_gets_what_the_call_has_left() {
        let fresh = Instant::now() + Duration::from_secs(10);
        let left = tool_budget_left(fresh).expect("the budget is not spent");
        assert!(!left.is_zero() && left <= Duration::from_secs(10));
        assert_eq!(
            tool_budget_left(Instant::now() - Duration::from_millis(1)),
            None,
            "a spent budget permits no attempt"
        );

        let nearly = Instant::now() + Duration::from_millis(30);
        let pause = tool_retry_pause(nearly).expect("some budget is left");
        assert!(
            pause <= Duration::from_millis(30),
            "the pause {pause:?} must not outlive the budget"
        );
        assert_eq!(tool_retry_pause(fresh), Some(Duration::from_millis(500)));
    }
}

#[cfg(test)]
mod process_metrics_tests {
    use super::*;

    /// A refresh that finds no process must not overwrite the last sample
    /// with zeros - that is exactly the "0.0% CPU" the UI was printing.
    #[test]
    fn a_missing_process_keeps_the_last_sample() {
        let mut metrics = ProcessMetrics {
            rss_mb: 12.5,
            cpu_pct: 37.5,
        };
        let mut sys = System::new();
        assert!(!metrics.refresh(&mut sys, Pid::from_u32(u32::MAX)));
        assert_eq!(metrics.cpu_pct, 37.5, "an absent sample is not 0% CPU");
        assert_eq!(metrics.rss_mb, 12.5);

        // A process that IS there updates the sample.
        assert!(metrics.refresh(&mut sys, Pid::from_u32(std::process::id())));
        assert!(metrics.rss_mb > 0.0, "a live process has a memory footprint");
    }
}

#[cfg(test)]
mod swarm_wait_count_tests {
    use super::*;

    /// The guard's "finished" is the terminal set, not "everything that is not
    /// running": an unknown status is a worker whose state nobody defined, and
    /// calling it finished is a claim the guard cannot make.
    #[test]
    fn only_terminal_statuses_count_as_finished() {
        let statuses = ["running", "waiting", "completed", "stopped", "failed", "queued"];
        let (active, finished) = swarm_wait_counts(statuses.iter().copied());
        assert_eq!(active, 2, "running and waiting are the live states");
        assert_eq!(finished, 3, "every terminal status is counted, and only those");
    }
}

#[cfg(test)]
mod eviction_queue_tests {
    use super::*;
    use crate::engine::context::ContextEvictionRequest;

    /// A tool that panicked while holding the queue poisons it. The requests
    /// are still in the Vec, so the drain must recover them instead of
    /// reporting none.
    #[test]
    fn a_poisoned_queue_still_drains() {
        let queue = std::sync::Mutex::new(vec![ContextEvictionRequest {
            mode: "stale".to_string(),
            ..Default::default()
        }]);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = queue.lock().expect("fresh lock");
            panic!("a tool panicked while holding the queue");
        }));
        assert!(queue.is_poisoned());
        let drained = drain_evictions(&queue);
        assert_eq!(
            drained.len(),
            1,
            "a poisoned queue must not silently drop its requests"
        );
        assert_eq!(drained[0].mode, "stale");
    }
}

#[cfg(test)]
mod permission_wait_tests {
    use super::*;
    use crate::models::ModelTurnResult;
    use async_trait::async_trait;

    /// Asks for one permission-gated tool call.
    struct OneToolCallModel;

    #[async_trait]
    impl ModelAdapter for OneToolCallModel {
        async fn stream_completion(
            &self,
            _messages: &[ChatMessage],
            _tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            Ok(ModelTurnResult {
                content: Some("calling".to_string()),
                tool_calls: vec![crate::engine::context::ToolCall {
                    id: "call_perm".to_string(),
                    r#type: "function".to_string(),
                    function: crate::engine::context::ToolFunctionCall {
                        name: "write_file".to_string(),
                        arguments: serde_json::json!({ "path": "x.txt", "content": "x" })
                            .to_string(),
                    },
                }],
                finish_reason: Some("tool_calls".to_string()),
                estimated_tokens: 1,
                ..Default::default()
            })
        }
    }

    /// A dead event stream means nobody can answer the prompt. The wait must
    /// end then and there - with the waiter cleaned up - instead of holding
    /// the turn for PERMISSION_TIMEOUT_SECS.
    #[tokio::test]
    async fn a_closed_event_stream_ends_the_permission_wait() {
        let mut cfg = HarnessConfig::default();
        cfg.auto_skill_router = false;
        cfg.permissions
            .rules
            .insert("write_file".to_string(), PermissionLevel::Ask);
        let state = crate::state::AppState::new(cfg.clone());
        let id = "ses_perm_closed";
        state
            .create_session_with_options(
                id.to_string(),
                "perm".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "idle",
            )
            .await;
        let registry = state.get_registry_snapshot().await;
        let (_turn, prior, steer) = state
            .begin_turn_with_command(id, "go", None, None)
            .await
            .expect("turn starts");
        let (tx, rx) = mpsc::channel(256);
        // The UI is gone: nothing can answer the prompt.
        drop(rx);
        let runner = AgentLoopRunner::new(
            id.to_string(),
            "go".to_string(),
            cfg,
            registry,
            Arc::new(OneToolCallModel),
            Some(state.clone()),
        )
        .with_prior_messages(prior)
        .with_steer_inbox(steer);
        let outcome = tokio::time::timeout(Duration::from_secs(5), runner.run_with_messages(tx))
            .await
            .expect("a closed UI must not leave the loop waiting out the 120s timeout");
        let err = outcome.expect_err("the turn stops when the prompt cannot be delivered");
        assert!(
            err.contains("UI is no longer connected"),
            "unexpected error: {err}"
        );
        assert!(
            state.pending_permissions.read().await.is_empty(),
            "the waiter must be removed on the closed path"
        );
        assert!(
            state.pending_permission_meta.read().await.is_empty(),
            "the prompt metadata must be removed too"
        );
    }
}

#[cfg(test)]
mod usage_sample_tests {
    use super::*;
    use crate::models::ModelTurnResult;
    use async_trait::async_trait;

    fn sample(ttft_ms: u64, total_ms: u64, prompt: usize, completion: usize) -> TurnUsageSample {
        TurnUsageSample {
            ttft_ms,
            total_ms,
            prompt_tokens: prompt,
            completion_tokens: completion,
            cached_tokens: 0,
        }
    }

    /// The rates exist only where something was measured. A zero would be a
    /// point at the origin claiming infinite speed.
    #[test]
    fn rates_are_none_without_a_first_token_or_tokens() {
        // No first delta: the total duration says nothing about prefill.
        let unmeasured = sample(0, 1200, 1000, 500);
        assert_eq!(unmeasured.prefill_tok_s(), None);
        assert_eq!(unmeasured.decode_tok_s(), None);

        // A measured first token, but nothing to divide.
        assert_eq!(sample(200, 1200, 0, 500).prefill_tok_s(), None);
        assert_eq!(sample(200, 1200, 1000, 0).decode_tok_s(), None);

        // Both measured: prompt over prefill, completion over the decode span.
        let measured = sample(200, 1200, 1000, 500);
        assert_eq!(measured.prefill_tok_s(), Some(5000.0));
        assert_eq!(measured.decode_tok_s(), Some(500.0));

        // The 1 ms floor: a call that returned in its first millisecond still
        // has a finite rate rather than a division by zero.
        assert_eq!(sample(200, 200, 0, 10).decode_tok_s(), Some(10_000.0));

        // A payload from before `ttft_ms` existed loads as unmeasured, not as
        // a failure and not as an instant prefill.
        let old: TurnUsageSample = serde_json::from_str(
            r#"{"total_ms":1200,"prompt_tokens":1000,"completion_tokens":500,"cached_tokens":0}"#,
        )
        .expect("a payload without ttft_ms still loads");
        assert_eq!(old.ttft_ms, 0);
        assert_eq!(old.prefill_tok_s(), None);
    }

    /// Streams one reasoning delta after `delay` (then spends `decode_for`
    /// more), and reports usage.
    struct DelayedDeltaModel {
        delay: Duration,
        decode_for: Duration,
        prompt: usize,
        completion: usize,
    }

    #[async_trait]
    impl ModelAdapter for DelayedDeltaModel {
        async fn stream_completion(
            &self,
            _messages: &[ChatMessage],
            _tools: &serde_json::Value,
            event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            tokio::time::sleep(self.delay).await;
            let _ = event_tx
                .send(HarnessEvent::ThoughtDelta {
                    delta: "thinking".to_string(),
                })
                .await;
            tokio::time::sleep(self.decode_for).await;
            Ok(ModelTurnResult {
                content: Some("answer".to_string()),
                estimated_tokens: self.completion,
                prompt_tokens: self.prompt,
                ..Default::default()
            })
        }
    }

    #[tokio::test]
    async fn a_delayed_first_delta_records_ttft_and_the_rates() {
        let (tx, mut rx) = mpsc::channel(64);
        let delay = Duration::from_millis(40);
        let decode_for = Duration::from_millis(20);
        let model = DelayedDeltaModel {
            delay,
            decode_for,
            prompt: 1000,
            completion: 500,
        };
        let (turn, timing) = stream_with_deadline(
            &model,
            &[],
            &serde_json::json!([]),
            &tx,
            &IdleDeadline::new(Duration::from_secs(10)),
        )
        .await
        .expect("the call completes");

        let ttft = timing.ttft.expect("a delta was streamed");
        assert!(
            ttft >= delay - Duration::from_millis(10) && ttft < Duration::from_secs(5),
            "ttft {ttft:?} must be near the {delay:?} the model waited"
        );
        assert!(timing.total >= ttft, "ttft is part of the call, not beside it");
        assert!(
            timing.total.saturating_sub(ttft) >= decode_for - Duration::from_millis(5),
            "decode spans the time after the first token: {:?} - {ttft:?}",
            timing.total
        );
        assert!(
            matches!(rx.try_recv(), Ok(HarnessEvent::ThoughtDelta { .. })),
            "the delta was forwarded to the turn's sink"
        );

        let measured = timing.sample(turn.prompt_tokens, turn.estimated_tokens, 0);
        let prefill = measured.prefill_tok_s().expect("prefill is measured");
        assert!(prefill > 1000.0 && prefill.is_finite(), "{prefill}");
        let decode = measured.decode_tok_s().expect("decode is measured");
        assert!(decode > 0.0 && decode.is_finite(), "{decode}");
    }

    /// Answers without streaming a single delta.
    struct SilentModel;

    #[async_trait]
    impl ModelAdapter for SilentModel {
        async fn stream_completion(
            &self,
            _messages: &[ChatMessage],
            _tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            Ok(ModelTurnResult {
                content: Some("no deltas".to_string()),
                estimated_tokens: 3,
                prompt_tokens: 100,
                ..Default::default()
            })
        }
    }

    #[tokio::test]
    async fn a_stream_with_no_delta_records_no_ttft_and_no_rates() {
        let (tx, _rx) = mpsc::channel(8);
        let (turn, timing) = stream_with_deadline(
            &SilentModel,
            &[],
            &serde_json::json!([]),
            &tx,
            &IdleDeadline::new(Duration::from_secs(10)),
        )
        .await
        .expect("the call completes");

        assert_eq!(timing.ttft, None, "nothing streamed, so nothing was timed");
        let measured = timing.sample(turn.prompt_tokens, turn.estimated_tokens, 0);
        assert_eq!(measured.ttft_ms, 0);
        assert_eq!(measured.prefill_tok_s(), None);
        assert_eq!(
            measured.decode_tok_s(),
            None,
            "a total duration is not a decode measurement"
        );
    }

    /// Leaves an unanswered tool pair behind on its first call, so the loop
    /// makes a second call with a larger context.
    struct TwoStepModel {
        calls: std::sync::Mutex<usize>,
    }

    #[async_trait]
    impl ModelAdapter for TwoStepModel {
        async fn stream_completion(
            &self,
            _messages: &[ChatMessage],
            _tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            let mut calls = self.calls.lock().unwrap();
            *calls += 1;
            if *calls == 1 {
                return Ok(ModelTurnResult {
                    content: Some("calling".to_string()),
                    tool_calls: vec![crate::engine::context::ToolCall {
                        id: "call_1".to_string(),
                        r#type: "function".to_string(),
                        function: crate::engine::context::ToolFunctionCall {
                            name: "no_such_tool".to_string(),
                            arguments: "not json".to_string(),
                        },
                    }],
                    finish_reason: Some("tool_calls".to_string()),
                    estimated_tokens: 1,
                    ..Default::default()
                });
            }
            Ok(ModelTurnResult {
                content: Some("done".to_string()),
                finish_reason: Some("stop".to_string()),
                estimated_tokens: 1,
                ..Default::default()
            })
        }
    }

    /// The graph's x axis: each sample knows the context it was taken at, and
    /// a later call in a longer conversation reports a larger one.
    #[tokio::test]
    async fn a_second_turn_at_a_larger_context_records_a_larger_prompt() {
        let mut cfg = HarnessConfig::default();
        cfg.auto_skill_router = false;
        let state = crate::state::AppState::new(cfg.clone());
        let id = "ses_usage_scaling";
        state
            .create_session_with_options(
                id.to_string(),
                "usage".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "idle",
            )
            .await;
        let registry = state.get_registry_snapshot().await;
        let (_turn, prior, steer) = state
            .begin_turn_with_command(id, "go", None, None)
            .await
            .expect("turn starts");
        let (tx, _rx) = mpsc::channel(256);
        let runner = AgentLoopRunner::new(
            id.to_string(),
            "go".to_string(),
            cfg,
            registry,
            Arc::new(TwoStepModel {
                calls: std::sync::Mutex::new(0),
            }),
            Some(state.clone()),
        )
        .with_prior_messages(prior)
        .with_steer_inbox(steer);
        let usage = runner.usage_samples();
        runner
            .run_with_messages(tx)
            .await
            .expect("the turn completes");

        let samples = usage.lock().unwrap().clone();
        assert_eq!(samples.len(), 2, "one sample per model call");
        assert!(
            samples[1].prompt_tokens > samples[0].prompt_tokens,
            "the second call carries the first reply and the tool result: {:?}",
            samples.iter().map(|s| s.prompt_tokens).collect::<Vec<_>>()
        );
    }
}

#[cfg(test)]
mod rsi_report_tests {
    use super::*;
    use crate::models::ModelTurnResult;
    use async_trait::async_trait;

    /// One scripted model step: a tool call or a text reply.
    #[derive(Clone, Copy)]
    enum Step {
        /// A zero-CPU swarm collection call - the round boundary.
        SwarmWait,
        /// A tool call that is NOT a swarm collection.
        PlainTool,
        /// Assistant text (may or may not carry a ```rsi-report block).
        Say(&'static str),
    }

    /// Plays a fixed script, one step per model call, and records every
    /// request it was handed so the test can see what the loop injected.
    struct ScriptedModel {
        steps: Vec<Step>,
        calls: std::sync::Mutex<Vec<Vec<ChatMessage>>>,
    }

    fn tool(id: &str, name: &str, args: serde_json::Value) -> crate::engine::context::ToolCall {
        crate::engine::context::ToolCall {
            id: id.to_string(),
            r#type: "function".to_string(),
            function: crate::engine::context::ToolFunctionCall {
                name: name.to_string(),
                arguments: args.to_string(),
            },
        }
    }

    #[async_trait]
    impl ModelAdapter for ScriptedModel {
        async fn stream_completion(
            &self,
            messages: &[ChatMessage],
            _tools: &serde_json::Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            let step = {
                let mut calls = self.calls.lock().unwrap();
                let idx = calls.len();
                calls.push(messages.to_vec());
                self.steps.get(idx).copied().unwrap_or(Step::Say("done"))
            };
            Ok(match step {
                Step::SwarmWait => ModelTurnResult {
                    content: Some("waiting on the swarm".to_string()),
                    tool_calls: vec![tool(
                        "call_wait",
                        "swarm_board",
                        serde_json::json!({ "action": "wait", "wait_all": true }),
                    )],
                    finish_reason: Some("tool_calls".to_string()),
                    estimated_tokens: 1,
                    ..Default::default()
                },
                Step::PlainTool => ModelTurnResult {
                    content: Some("checking the host".to_string()),
                    tool_calls: vec![tool("call_info", "sys_info", serde_json::json!({}))],
                    finish_reason: Some("tool_calls".to_string()),
                    estimated_tokens: 1,
                    ..Default::default()
                },
                Step::Say(text) => ModelTurnResult {
                    content: Some(text.to_string()),
                    finish_reason: Some("stop".to_string()),
                    estimated_tokens: 1,
                    ..Default::default()
                },
            })
        }
    }

    const REPORT: &str = "```rsi-report\n{\"wave\":1}\n```";

    /// Drive one turn through the real state + runner path with the RSI flag
    /// the handler sets, and return the answer and the events.
    async fn drive_rsi_turn(
        session_id: &str,
        model: Arc<ScriptedModel>,
        rsi: bool,
    ) -> (String, Vec<HarnessEvent>) {
        let mut cfg = HarnessConfig::default();
        cfg.auto_skill_router = false;
        let state = crate::state::AppState::new(cfg.clone());
        state
            .create_session_with_options(
                session_id.to_string(),
                "rsi".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "idle",
            )
            .await;
        let registry = state.get_registry_snapshot().await;
        let prompt = "improve something";
        let (_turn, prior, steer) = state
            .begin_turn_with_command(session_id, prompt, None, None)
            .await
            .expect("turn starts");
        let (tx, mut rx) = mpsc::channel(256);
        let runner = AgentLoopRunner::new(
            session_id.to_string(),
            prompt.to_string(),
            cfg,
            registry,
            model,
            Some(state.clone()),
        )
        .with_prior_messages(prior)
        .with_steer_inbox(steer)
        .with_rsi_turn(rsi);
        let (answer, _msgs) = runner.run_with_messages(tx).await.expect("the turn completes");
        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        (answer, events)
    }

    /// How many protocol nudges one recorded request carries.
    fn nudges_in(req: &[ChatMessage]) -> usize {
        req.iter()
            .filter(|m| {
                m.content
                    .as_deref()
                    .is_some_and(|c| c.contains("[RSI PROTOCOL] Round report missing"))
            })
            .count()
    }

    /// A swarm-wait round with no report earns exactly one nudge; the report
    /// then closes the round and the turn completes.
    #[tokio::test]
    async fn a_reportless_round_is_nudged_once_then_the_report_completes() {
        let model = Arc::new(ScriptedModel {
            steps: vec![
                Step::SwarmWait,
                Step::Say("wave done, on to the next"),
                Step::Say(REPORT),
            ],
            calls: std::sync::Mutex::new(Vec::new()),
        });
        let (answer, _events) = drive_rsi_turn("ses_rsi_nudge_once", model.clone(), true).await;
        let calls = model.calls.lock().unwrap();
        assert_eq!(calls.len(), 3, "one tool round, one nudge, one report");
        assert_eq!(
            nudges_in(&calls[1]),
            0,
            "the first follow-up must not be nudged before the model had a chance to report"
        );
        assert_eq!(nudges_in(&calls[2]), 1, "exactly one nudge for one boundary");
        assert!(
            answer.contains("```rsi-report"),
            "the report is the final answer: {answer:?}"
        );
    }

    /// A report emitted on the first chance is the exit condition already -
    /// no nudge is ever injected.
    #[tokio::test]
    async fn a_voluntary_report_is_never_nudged() {
        let model = Arc::new(ScriptedModel {
            steps: vec![Step::SwarmWait, Step::Say(REPORT)],
            calls: std::sync::Mutex::new(Vec::new()),
        });
        let (answer, _events) = drive_rsi_turn("ses_rsi_voluntary", model.clone(), true).await;
        let calls = model.calls.lock().unwrap();
        assert_eq!(calls.len(), 2, "the report ends the turn on the first chance");
        assert_eq!(nudges_in(&calls[1]), 0, "a voluntary report earns no nudge");
        assert!(answer.contains("```rsi-report"));
    }

    /// A model that never reports is nudged three times and then the turn
    /// completes with a warning - bounded, never a loop.
    #[tokio::test]
    async fn a_persistent_reportless_round_gives_up_after_three_nudges() {
        let model = Arc::new(ScriptedModel {
            steps: vec![
                Step::SwarmWait,
                Step::Say("still working"),
                Step::Say("still working"),
                Step::Say("still working"),
                Step::Say("final words"),
            ],
            calls: std::sync::Mutex::new(Vec::new()),
        });
        let (answer, events) = drive_rsi_turn("ses_rsi_give_up", model.clone(), true).await;
        let calls = model.calls.lock().unwrap();
        assert_eq!(calls.len(), 5, "wait + first answer + exactly 3 nudged answers");
        assert_eq!(nudges_in(&calls[2]), 1);
        assert_eq!(nudges_in(&calls[3]), 2);
        assert_eq!(nudges_in(&calls[4]), 3, "the budget is exactly three nudges");
        assert_eq!(answer, "final words", "the last answer completes the turn");
        let warned = events.iter().any(|e| match e {
            HarnessEvent::Warning { message } => message.contains("rsi-report"),
            _ => false,
        });
        assert!(warned, "the give-up must be announced: {events:?}");
    }

    /// A non-RSI turn runs the identical script and never sees the protocol:
    /// the flag off means the paths are skipped entirely.
    #[tokio::test]
    async fn a_non_rsi_turn_ignores_the_report_protocol() {
        let model = Arc::new(ScriptedModel {
            steps: vec![
                Step::SwarmWait,
                Step::Say("plain answer"),
                Step::Say(REPORT),
            ],
            calls: std::sync::Mutex::new(Vec::new()),
        });
        let (answer, _events) = drive_rsi_turn("ses_rsi_off", model.clone(), false).await;
        let calls = model.calls.lock().unwrap();
        assert_eq!(calls.len(), 2, "the plain answer completes the turn");
        assert_eq!(nudges_in(&calls[1]), 0, "no protocol on a non-RSI turn");
        assert_eq!(answer, "plain answer");
    }

    /// A tool round after the boundary (not another wait) earns the pre-tool
    /// nudge, injected after its tool replies and before the next model call.
    #[tokio::test]
    async fn another_tool_round_after_the_boundary_is_nudged() {
        let model = Arc::new(ScriptedModel {
            steps: vec![Step::SwarmWait, Step::PlainTool, Step::Say(REPORT)],
            calls: std::sync::Mutex::new(Vec::new()),
        });
        let (answer, _events) = drive_rsi_turn("ses_rsi_pre_tool", model.clone(), true).await;
        let calls = model.calls.lock().unwrap();
        assert_eq!(calls.len(), 3, "wait, the extra tool round, then the report");
        assert_eq!(nudges_in(&calls[2]), 1, "one pre-tool nudge for the boundary");
        // The nudge sits after the tool reply, never between the assistant
        // tool_calls message and its answers.
        let req = &calls[2];
        let nudge_at = req
            .iter()
            .position(|m| {
                m.content
                    .as_deref()
                    .is_some_and(|c| c.contains("[RSI PROTOCOL]"))
            })
            .expect("nudge in the third request");
        let last_tool_at = req.iter().rposition(|m| m.role == "tool").expect("tool reply present");
        assert!(nudge_at > last_tool_at, "the nudge must follow the tool replies");
        assert!(answer.contains("```rsi-report"));
    }
}
