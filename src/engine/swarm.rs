use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::{broadcast, Notify, RwLock};

use crate::engine::events::HarnessEvent;

pub const MAX_BOARD_MESSAGES: usize = 200;
pub const MAX_ARTIFACTS: usize = 200;
/// How many finished subagent records one board keeps after their live
/// handles are retired. The board messages they posted are the durable
/// history; this is only the bounded record behind the wait report.
pub const MAX_FINISHED_SUBAGENTS: usize = 32;

/// Bounds for one worker's recorded event log, mirroring the server-run
/// replay buffer (500 events / 4 MB): the same ceiling a reconnecting
/// client already tolerates, oldest dropped first.
pub const MAX_SUBAGENT_EVENTS: usize = 500;
pub const MAX_SUBAGENT_EVENT_BYTES: usize = 4 * 1024 * 1024;

/// How many `(job)` tags one board keeps. A spawn auto-creates a tag from a
/// model-chosen id, so without a ceiling a board action could grow this list
/// forever; a finished job stays listed until a new tag needs its slot.
pub const MAX_JOB_TAGS: usize = 128;

/// How many `(member specialist)` tags one board keeps, oldest evicted.
pub const MAX_SPECIALIST_TAGS: usize = 128;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmMessage {
    pub seq: usize,
    pub sender: String,
    pub target: Option<String>,
    pub content: String,
    pub timestamp: String,
    #[serde(default)]
    pub job_tag: Option<String>,
    #[serde(default)]
    pub specialist: Option<String>,
}

impl SwarmMessage {
    pub fn to_event(&self) -> HarnessEvent {
        HarnessEvent::SwarmBoardMessage {
            seq: self.seq,
            sender: self.sender.clone(),
            target: self.target.clone(),
            content: self.content.clone(),
            timestamp: self.timestamp.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobTag {
    pub id: String,
    pub title: String,
    pub description: String,
    /// One of: "open", "in_progress", "done".
    pub status: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecialistTag {
    pub id: String,
    pub name: String,
    pub specialty: String,
    #[serde(default)]
    pub default_read_only: bool,
    /// The model choice this specialist carries into every spawn that names
    /// it. Empty means "inherit", exactly like the same field on a subagent
    /// profile - the two are the same idea, one stored in config and one on
    /// the session board.
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub thinking_effort: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentInfo {
    pub id: String,
    pub role: String,
    pub task: String,
    pub parent_id: Option<String>,
    /// One of: "running", "waiting", "completed", "stopped", "failed".
    pub status: String,
    pub created_at: String,
    /// RFC3339 time of the last progress on this handle: registration, a
    /// status change, or a board message it sent. It is what tells the stall
    /// monitor a slow worker from a wedged one; `created_at` alone would make
    /// every long-running worker look stalled.
    #[serde(default)]
    pub updated_at: String,
    pub summary: String,
    #[serde(default)]
    pub job_tag: Option<String>,
    #[serde(default)]
    pub specialist: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub server_id: Option<String>,
    #[serde(default)]
    pub last_seq: Option<usize>,
}

/// One worker's bounded record of its own child events - the log behind
/// the subagent viewer's transcript. Recording is infallible by design:
/// past the caps the oldest events drop (and `truncated` says so) rather
/// than the forwarder ever failing to forward because a log filled up.
#[derive(Debug)]
pub struct SubagentEventLog {
    inner: RwLock<SubagentEventLogInner>,
}

#[derive(Debug)]
struct SubagentEventLogInner {
    /// `(serialized bytes, event)`, oldest first.
    events: VecDeque<(usize, HarnessEvent)>,
    bytes: usize,
    truncated: bool,
}

impl SubagentEventLog {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(SubagentEventLogInner {
                events: VecDeque::new(),
                bytes: 0,
                truncated: false,
            }),
        }
    }

    /// Append one event, dropping the oldest until count and bytes fit.
    /// A single event larger than the whole byte cap is skipped (and
    /// marked truncated) rather than evicting everything else for it.
    pub async fn record(&self, event: HarnessEvent) {
        let len = serde_json::to_string(&event).map(|s| s.len()).unwrap_or(0);
        let mut inner = self.inner.write().await;
        if len > MAX_SUBAGENT_EVENT_BYTES {
            inner.truncated = true;
            return;
        }
        while inner.events.len() >= MAX_SUBAGENT_EVENTS
            || inner.bytes + len > MAX_SUBAGENT_EVENT_BYTES
        {
            match inner.events.pop_front() {
                Some((old_len, _)) => {
                    inner.bytes = inner.bytes.saturating_sub(old_len);
                }
                None => break,
            }
            inner.truncated = true;
        }
        inner.bytes += len;
        inner.events.push_back((len, event));
    }

    /// The recorded events, oldest first, plus whether anything dropped.
    pub async fn snapshot(&self) -> (Vec<HarnessEvent>, bool) {
        let inner = self.inner.read().await;
        (
            inner.events.iter().map(|(_, e)| e.clone()).collect(),
            inner.truncated,
        )
    }
}

impl Default for SubagentEventLog {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone)]
pub struct SubagentHandle {
    pub info: SubagentInfo,
    pub cancel_notify: Arc<Notify>,
    /// The worker's recorded child events. Shared by `Arc` so the
    /// forwarder, the live handle and the retired record all read the
    /// one log.
    pub event_log: Arc<SubagentEventLog>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactRecord {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub path: String,
    pub preview: String,
    pub created_at: String,
}

impl ArtifactRecord {
    pub fn to_event(&self) -> HarnessEvent {
        HarnessEvent::ArtifactCreated {
            id: self.id.clone(),
            title: self.title.clone(),
            kind: self.kind.clone(),
            path: self.path.clone(),
            preview: self.preview.clone(),
        }
    }
}

/// Every status a task can be in. `open` is unclaimed; `claimed`, `blocked`
/// and `review` are ACTIVE (the task still owns its files); `done` and
/// `failed` are terminal (the files are released).
pub const TASK_STATUSES: &[&str] = &["open", "claimed", "blocked", "review", "done", "failed"];

/// How many tasks one board keeps. Tasks are small, but they are per-session
/// state like the messages and artifacts, so they get a ceiling too.
pub const MAX_TASKS: usize = 256;

/// How long a claim may sit unchanged before the orchestrator may take it
/// over. A worker that dies without a retire or cancel would otherwise hold
/// its task (and its files) for the life of the session; this makes the claim
/// reclaimable instead of permanent.
pub const STALE_CLAIM_SECS: i64 = 30 * 60;

/// How many non-terminal tasks one digest lists before it points at
/// `list_tasks` for the rest. Terminal tasks are counts only.
pub const MAX_DIGEST_TASK_LINES: usize = 40;

/// The longest help reason stored on a task or posted to the board. A worker
/// can paste anything into `request_help`; the board is shared state, so the
/// reason is clipped rather than kept whole.
pub const MAX_HELP_REASON_CHARS: usize = 400;

/// The structured outcome a worker reports back for a task.
///
/// `status` is the outcome the worker reached, `files_changed` is what it
/// touched, `tests_run` is what it actually executed (not what it plans to),
/// `blockers` is what stopped it, and `acceptance_notes` says how the task's
/// contract was checked. `update_task` validates every field, so a worker
/// cannot close a task with a free-text "done".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskResult {
    /// One of [`TASK_STATUSES`]. `open` and `claimed` are not outcomes.
    pub status: String,
    #[serde(default)]
    pub files_changed: Vec<String>,
    /// What the worker says it executed. The board cannot run commands, so
    /// this stays the worker's account, not machine-checked proof.
    #[serde(default)]
    pub tests_run: Vec<String>,
    #[serde(default)]
    pub blockers: Vec<String>,
    #[serde(default)]
    pub acceptance_notes: String,
}

/// A structured unit of work on the board: what must exist at the end
/// (`deliverable`), how it is checked (`contract`), what must not change
/// (`constraints`), and which files the worker owns while it runs.
///
/// Ownership is enforced, not advisory: an active task's `owned_files` block
/// another task from claiming, a subagent from spawning over, and
/// `write_file`/`edit_file` from writing the same paths until the task is
/// `done` or `failed`. A shell command can still write around the board.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub title: String,
    /// What must exist at the end.
    pub deliverable: String,
    /// The acceptance criteria: how the deliverable is checked.
    pub contract: String,
    #[serde(default)]
    pub constraints: Vec<String>,
    /// Workspace paths this task owns while it is not terminal.
    #[serde(default)]
    pub owned_files: Vec<String>,
    /// One of [`TASK_STATUSES`].
    pub status: String,
    #[serde(default)]
    pub claimed_by: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub result: Option<TaskResult>,
    pub created_by: String,
    /// Who checked the contract, set when the task is accepted as `done`.
    #[serde(default)]
    pub verified_by: Option<String>,
    /// Why a blocked task is waiting (and on whom).
    #[serde(default)]
    pub blocked_reason: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl Task {
    /// A task that is being worked: it still owns its files.
    pub fn is_active(&self) -> bool {
        matches!(self.status.as_str(), "claimed" | "blocked" | "review")
    }

    pub fn is_open(&self) -> bool {
        self.status == "open"
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self.status.as_str(), "done" | "failed")
    }

    /// One compact digest line: id, title, status, owner, blocked reason.
    pub fn digest_line(&self) -> String {
        let mut line = format!(
            "- {} [{}] \"{}\" owner: {}",
            self.id,
            self.status,
            clip_chars(&self.title, 60),
            self.claimed_by.as_deref().unwrap_or("-")
        );
        if let Some(ref reason) = self.blocked_reason {
            line.push_str(&format!(" blocked: {}", clip_chars(reason, 90)));
        }
        if let Some(ref verifier) = self.verified_by {
            line.push_str(&format!(" verified_by: {}", verifier));
        }
        if self.is_active() && claim_is_stale(&self.updated_at) {
            line.push_str(" [stale claim]");
        }
        line
    }
}

/// What a caller supplies to [`SwarmBoard::create_task`]; the board fills in
/// the id (when omitted), status, and timestamps.
#[derive(Debug, Clone, Default)]
pub struct TaskDraft {
    pub id: Option<String>,
    pub title: String,
    pub deliverable: String,
    pub contract: String,
    pub constraints: Vec<String>,
    pub owned_files: Vec<String>,
    pub depends_on: Vec<String>,
    pub created_by: String,
}

/// The mutable half of a task, for [`SwarmBoard::update_task`]. Every field
/// that is `None` keeps the stored value.
#[derive(Debug, Clone, Default)]
pub struct TaskUpdate {
    pub status: Option<String>,
    pub result: Option<TaskResult>,
    pub verified_by: Option<String>,
    pub blocked_reason: Option<String>,
}

struct SwarmBoardInner {
    messages: RwLock<VecDeque<SwarmMessage>>,
    next_seq: AtomicUsize,
    /// Highest seq that has actually been pushed to `messages`. `next_seq`
    /// runs ahead of it by design (a seq is taken before the push), and a
    /// reader that captured the assigned-but-unpushed seq as its `since`
    /// cursor would skip that message forever, because every reader uses a
    /// strict `>`.
    pushed_seq: AtomicUsize,
    state_seq: AtomicUsize,
    /// Terminal subagent transitions seen by this board, monotonic. Finished
    /// handles are retired from the live map, so counting terminal handles
    /// would forget a worker the moment it finished; this counter never goes
    /// backwards.
    finished_total: AtomicUsize,
    title: RwLock<String>,
    msg_tx: broadcast::Sender<SwarmMessage>,
    notify: Notify,
    subagents: RwLock<HashMap<String, SubagentHandle>>,
    /// Bounded record of retired (finished) subagents, oldest first.
    finished_subagents: RwLock<VecDeque<SubagentInfo>>,
    /// Event logs of retired subagents, keyed by id, oldest first. The
    /// handle leaves the live map at retirement; without this its log
    /// would die with it and the viewer would lose a finished worker's
    /// transcript exactly when it becomes history.
    finished_event_logs: RwLock<VecDeque<(String, Arc<SubagentEventLog>)>>,
    artifacts: RwLock<Vec<ArtifactRecord>>,
    jobs: RwLock<Vec<JobTag>>,
    specialists: RwLock<Vec<SpecialistTag>>,
    /// Structured tasks on this board, oldest first.
    tasks: RwLock<Vec<Task>>,
    /// Source of generated task ids (`task_1`, `task_2`, ...).
    next_task_seq: AtomicUsize,
}

/// Lightweight, memory-bounded per-session swarm message board and subagent registry.
#[derive(Clone)]
pub struct SwarmBoard {
    inner: Arc<SwarmBoardInner>,
    /// Stable identity for this board, so callers deduping a set of boards (e.g.
    /// `total_active_subagents`) compare by object rather than by name: a board
    /// reachable from two sessions (a remote run keys its board by run id while
    /// the client's session holds the same board) must not be counted twice.
    identity: Arc<()>,
}

impl SwarmBoard {
    /// An identity token: two clones of the same board share one `Arc`.
    pub fn identity_token(&self) -> Arc<()> {
        self.identity.clone()
    }
}

pub type SwarmCoordinator = SwarmBoard;

impl Default for SwarmBoard {
    fn default() -> Self {
        Self::new()
    }
}

fn normalize_opt_tag(tag: Option<String>) -> Option<String> {
    tag.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Push `item` onto a tag list, keeping it at `cap` by evicting the first item
/// `evictable` names - or the oldest one when nothing is.
fn push_capped<T>(list: &mut Vec<T>, item: T, cap: usize, evictable: impl Fn(&T) -> bool) {
    if list.len() >= cap {
        let victim = list.iter().position(evictable).unwrap_or(0);
        list.remove(victim);
    }
    list.push(item);
}

/// A subagent is "active" while its run is live (the same two states
/// `active_subagent_count` counts).
fn is_active_status(status: &str) -> bool {
    matches!(status, "running" | "waiting")
}

/// Normalize one job status, accepting the usual spellings.
pub fn normalize_job_status(status: &str) -> Option<&'static str> {
    match status.trim().to_ascii_lowercase().as_str() {
        "open" | "todo" | "pending" => Some("open"),
        "in_progress" | "in-progress" | "active" | "running" => Some("in_progress"),
        "done" | "completed" | "closed" => Some("done"),
        _ => None,
    }
}

/// Normalize one task status, accepting `in progress`-style spellings.
pub fn normalize_task_status(raw: &str) -> Option<&'static str> {
    let clean = raw.trim().to_ascii_lowercase().replace([' ', '-'], "_");
    TASK_STATUSES.iter().copied().find(|s| *s == clean)
}

/// Normalize one owned path for ownership comparison: forward slashes, no
/// `.` or empty segments, no trailing slash.
pub fn normalize_task_path(raw: &str) -> String {
    let mut out = String::new();
    for part in raw.trim().replace('\\', "/").split('/') {
        let part = part.trim();
        if part.is_empty() || part == "." {
            continue;
        }
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(part);
    }
    out
}

/// Case-insensitive prefix strip on normalized paths, with a `/` boundary.
fn strip_path_prefix<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    if prefix.is_empty() || path.len() < prefix.len() {
        return None;
    }
    match path.get(..prefix.len()) {
        Some(head) if head.eq_ignore_ascii_case(prefix) => {
            let rest = &path[prefix.len()..];
            if rest.is_empty() || rest.starts_with('/') {
                Some(rest)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Normalize one owned path against the workspace roots it can be spelled
/// against: an absolute path inside a root folds to its root-relative form,
/// so `C:\repo\src\a.rs`, `C:/repo/src/a.rs` and `src/a.rs` are one claim
/// instead of three that never meet.
pub fn normalize_task_path_against_roots(roots: &[std::path::PathBuf], raw: &str) -> String {
    let cleaned = normalize_task_path(raw);
    if cleaned.is_empty() || !std::path::Path::new(raw.trim()).is_absolute() {
        return cleaned;
    }
    for root in roots {
        let root = normalize_task_path(&root.to_string_lossy());
        if let Some(rest) = strip_path_prefix(&cleaned, &root) {
            let rest = rest.trim_start_matches('/');
            if !rest.is_empty() {
                return rest.to_string();
            }
        }
    }
    cleaned
}

/// Both spellings of one path that a claim may use: the normalized raw form
/// and, when it is absolute inside a root, the workspace-relative form.
///
/// The tools normalize claims to the relative spelling, but a claim written by
/// another caller may still be absolute; an ownership check that compares both
/// meets either one.
pub fn task_path_candidates(roots: &[std::path::PathBuf], raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for candidate in [
        normalize_task_path(raw),
        normalize_task_path_against_roots(roots, raw),
    ] {
        if !candidate.is_empty() && !out.iter().any(|c| c.eq_ignore_ascii_case(&candidate)) {
            out.push(candidate);
        }
    }
    out
}

/// Whether two normalized owned paths name the same file or one contains the
/// other. Ownership is a claim on a subtree as much as on a file: a task that
/// owns `src/engine` must also block one that owns `src/engine/swarm.rs`.
/// Compared case-insensitively, because the harness ships to case-insensitive
/// filesystems where `Src/Foo.rs` and `src/foo.rs` are one file - a false
/// positive only asks the orchestrator to rename the claim.
fn task_paths_overlap(a: &str, b: &str) -> bool {
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    match long.get(..short.len()) {
        Some(prefix) if prefix.eq_ignore_ascii_case(short) => {
            long.as_bytes().get(short.len()) == Some(&b'/')
        }
        _ => false,
    }
}

/// Trim, normalize and dedupe an owned-files list, keeping the first spelling.
fn normalize_task_files(raw: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for path in raw {
        let clean = normalize_task_path(path);
        if clean.is_empty() {
            continue;
        }
        if !out.iter().any(|p| p.eq_ignore_ascii_case(&clean)) {
            out.push(clean);
        }
    }
    out
}

/// First path in `owned` that overlaps `other`, with the spelling from each.
fn first_owned_overlap(owned: &[String], other: &[String]) -> Option<String> {
    for mine in owned {
        for theirs in other {
            if task_paths_overlap(mine, theirs) {
                return Some(format!("'{}' (also claimed as '{}')", mine, theirs));
            }
        }
    }
    None
}

/// Clip a string to `max` characters, ending with an ellipsis when it was cut.
fn clip_chars(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    if max <= 3 {
        return s.chars().take(max).collect();
    }
    let head: String = s.chars().take(max - 3).collect();
    format!("{}...", head)
}

/// Whether a claim's last update is old enough for an orchestrator takeover.
/// An unparsable stamp counts as stale: `updated_at` is written on every
/// mutation, so it can only be an old record - and a takeover still needs an
/// explicit orchestrator reason.
fn claim_is_stale(updated_at: &str) -> bool {
    match chrono::DateTime::parse_from_rfc3339(updated_at) {
        Ok(stamp) => {
            let age = chrono::Local::now() - stamp.with_timezone(&chrono::Local);
            age.num_seconds() >= STALE_CLAIM_SECS
        }
        Err(_) => true,
    }
}

/// Validate a worker result against the contract: a real outcome status, no
/// blank entries, blockers named when blocked, and acceptance notes that say
/// how the task's contract was checked.
pub fn validate_task_result(result: &TaskResult) -> Result<(), String> {
    let status = normalize_task_status(&result.status).ok_or_else(|| {
        format!(
            "Result status '{}' is not a task status (expected one of: {}).",
            result.status,
            TASK_STATUSES.join(", ")
        )
    })?;
    if matches!(status, "open" | "claimed") {
        return Err(format!(
            "Result status '{}' is not an outcome; report blocked, review, done or failed.",
            status
        ));
    }
    for (label, list) in [
        ("files_changed", &result.files_changed),
        ("tests_run", &result.tests_run),
        ("blockers", &result.blockers),
    ] {
        if list.iter().any(|s| s.trim().is_empty()) {
            return Err(format!(
                "Result '{}' entries must be non-empty strings.",
                label
            ));
        }
    }
    if status == "blocked" && result.blockers.is_empty() {
        return Err("A blocked result must name at least one blocker.".to_string());
    }
    if result.acceptance_notes.trim().is_empty() {
        return Err("Result 'acceptance_notes' must say how the contract was checked.".to_string());
    }
    Ok(())
}

/// The task board as one compact digest, for the orchestrator.
///
/// Terminal tasks are counts, not lines: a long session's done history used
/// to crowd the live work out of every status call. Non-terminal tasks are
/// listed in order, bounded at [`MAX_DIGEST_TASK_LINES`] - the full record of
/// any task is one `list_tasks` with its id away.
pub fn format_task_digest(tasks: &[Task]) -> String {
    if tasks.is_empty() {
        return "Task board is empty.".to_string();
    }
    let done = tasks.iter().filter(|t| t.status == "done").count();
    let mut counts = Vec::new();
    for status in TASK_STATUSES {
        let n = tasks.iter().filter(|t| t.status == *status).count();
        if n > 0 {
            counts.push(format!("{} {}", status, n));
        }
    }
    let mut out = format!(
        "Task board: {}/{} done | {}",
        done,
        tasks.len(),
        counts.join(", ")
    );
    let pending: Vec<&Task> = tasks.iter().filter(|t| !t.is_terminal()).collect();
    for task in pending.iter().take(MAX_DIGEST_TASK_LINES) {
        out.push('\n');
        out.push_str(&task.digest_line());
    }
    let hidden = pending.len().saturating_sub(MAX_DIGEST_TASK_LINES);
    if hidden > 0 {
        out.push_str(&format!(
            "\n... and {} more non-terminal task(s); use list_tasks with a task_id for the full record.",
            hidden
        ));
    }
    out
}

impl SwarmBoard {
    pub fn new() -> Self {
        let (msg_tx, _) = broadcast::channel(64);
        Self {
            inner: Arc::new(SwarmBoardInner {
                messages: RwLock::new(VecDeque::with_capacity(32)),
                next_seq: AtomicUsize::new(1),
                pushed_seq: AtomicUsize::new(0),
                state_seq: AtomicUsize::new(0),
                finished_total: AtomicUsize::new(0),
                title: RwLock::new(String::new()),
                msg_tx,
                notify: Notify::new(),
                subagents: RwLock::new(HashMap::new()),
                finished_subagents: RwLock::new(VecDeque::new()),
                finished_event_logs: RwLock::new(VecDeque::new()),
                artifacts: RwLock::new(Vec::new()),
                jobs: RwLock::new(Vec::new()),
                specialists: RwLock::new(Vec::new()),
                tasks: RwLock::new(Vec::new()),
                next_task_seq: AtomicUsize::new(1),
            }),
            identity: Arc::new(()),
        }
    }

    /// Set a human-readable title for this swarm.
    pub async fn set_title(&self, title: impl Into<String>) -> String {
        let clean: String = title
            .into()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(160)
            .collect();
        let mut lock = self.inner.title.write().await;
        *lock = clean.clone();
        self.inner.state_seq.fetch_add(1, Ordering::SeqCst);
        self.inner.notify.notify_waiters();
        clean
    }

    /// Get the human-readable swarm title (empty string if unset).
    pub async fn get_title(&self) -> String {
        let lock = self.inner.title.read().await;
        lock.clone()
    }

    /// Return the latest message sequence number that is actually readable on
    /// the board (`0` if empty).
    ///
    /// This is the watermark of PUSHED messages, not of assigned seqs: a seq is
    /// taken before the message is pushed, so `next_seq - 1` could name a
    /// message a reader cannot see yet - and with the strict `>` every reader
    /// uses, a cursor captured there would skip that message permanently.
    pub fn latest_seq(&self) -> usize {
        self.inner.pushed_seq.load(Ordering::SeqCst)
    }

    /// Post a message to the board, capping retained history at `MAX_BOARD_MESSAGES`.
    pub async fn post_message(
        &self,
        sender: impl Into<String>,
        target: Option<String>,
        content: impl Into<String>,
    ) -> SwarmMessage {
        self.post_message_with_tags(sender, target, content, None, None)
            .await
    }

    /// Post a message to the board with optional `(job)` and `(specialist)` tags.
    pub async fn post_message_with_tags(
        &self,
        sender: impl Into<String>,
        target: Option<String>,
        content: impl Into<String>,
        job_tag: Option<String>,
        specialist: Option<String>,
    ) -> SwarmMessage {
        let seq = self.inner.next_seq.fetch_add(1, Ordering::SeqCst);
        let msg = SwarmMessage {
            seq,
            sender: sender.into(),
            target,
            content: content.into(),
            timestamp: chrono::Local::now().to_rfc3339(),
            job_tag: normalize_opt_tag(job_tag),
            specialist: normalize_opt_tag(specialist),
        };

        {
            let mut lock = self.inner.messages.write().await;
            if lock.len() >= MAX_BOARD_MESSAGES {
                lock.pop_front();
            }
            lock.push_back(msg.clone());
        }
        // Only now is the seq readable: `latest_seq` is a cursor source, so it
        // must never move before the message it names is on the board.
        self.inner.pushed_seq.fetch_max(msg.seq, Ordering::SeqCst);

        {
            let mut subs = self.inner.subagents.write().await;
            if let Some(handle) = subs.get_mut(&msg.sender) {
                handle.info.last_seq = Some(msg.seq);
                // A worker speaking on the board is a worker making progress;
                // the stall monitor reads exactly this stamp.
                handle.info.updated_at = msg.timestamp.clone();
            }
        }

        self.inner.state_seq.fetch_add(1, Ordering::SeqCst);
        let _ = self.inner.msg_tx.send(msg.clone());
        self.inner.notify.notify_waiters();
        msg
    }

    /// Clear retained messages on the board.
    pub async fn clear_messages(&self) {
        let mut lock = self.inner.messages.write().await;
        lock.clear();
    }

    /// Read all retained messages with `seq > since` in chronological order.
    pub async fn read_messages(&self, since: usize) -> Vec<SwarmMessage> {
        let lock = self.inner.messages.read().await;
        lock.iter()
            .filter(|m| m.seq > since)
            .cloned()
            .collect()
    }

    /// Drain unread directed messages on the swarm board addressed to `agent_id`
    /// (by `target`, `@mention`, `"all"`, or for the root orchestrator
    /// `"coordinator"`/`"orchestrator"`/`"root"`), skipping messages sent by `agent_id` itself.
    /// Returns `(matched_messages, highest_seen_seq)`.
    pub async fn read_inbox_for(
        &self,
        agent_id: &str,
        is_root_orchestrator: bool,
        since: usize,
    ) -> (Vec<SwarmMessage>, usize) {
        let lock = self.inner.messages.read().await;
        let mut max_seq = since;
        let mut inbox = Vec::new();
        for m in lock.iter() {
            if m.seq > max_seq {
                max_seq = m.seq;
            }
            if m.seq <= since || m.sender.eq_ignore_ascii_case(agent_id) {
                continue;
            }
            let for_me = message_mentions(m, agent_id)
                || (is_root_orchestrator
                    && (message_mentions(m, "coordinator")
                        || message_mentions(m, "orchestrator")
                        || message_mentions(m, "root")
                        || message_mentions(m, "harness")));
            if for_me {
                inbox.push(m.clone());
            }
        }
        (inbox, max_seq)
    }

    /// Return all currently retained messages on the board.
    pub async fn all_messages(&self) -> Vec<SwarmMessage> {
        self.read_messages(0).await
    }

    /// Subscribe to real-time board messages.
    pub fn subscribe(&self) -> broadcast::Receiver<SwarmMessage> {
        self.inner.msg_tx.subscribe()
    }

    /// Expose the board's wakeup `Notify` handle.
    pub fn notify_handle(&self) -> &Notify {
        &self.inner.notify
    }

    /// Zero-CPU wait until a message after `since` mentions `agent_name` or `all`.
    pub async fn wait_for_mention(&self, agent_name: &str, since: usize) -> Vec<SwarmMessage> {
        // Subscribe before reading to avoid missing a message posted between check and wait.
        let mut rx = self.subscribe();
        let existing = self.read_messages(since).await;
        if existing.iter().any(|m| message_mentions(m, agent_name)) {
            return existing;
        }

        loop {
            match rx.recv().await {
                Ok(msg) => {
                    if msg.seq > since && message_mentions(&msg, agent_name) {
                        return self.read_messages(since).await;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let msgs = self.read_messages(since).await;
                    if msgs.iter().any(|m| message_mentions(m, agent_name)) {
                        return msgs;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return Vec::new(),
            }
        }
    }

    /// Cancellable variant of `wait_for_mention`. Returns `None` if `cancel` fires first.
    pub async fn wait_for_mention_or_cancel(
        &self,
        agent_name: &str,
        since: usize,
        cancel: &Notify,
    ) -> Option<Vec<SwarmMessage>> {
        tokio::select! {
            msgs = self.wait_for_mention(agent_name, since) => Some(msgs),
            _ = cancel.notified() => {
                rearm_cancel(cancel);
                None
            }
        }
    }

    /// Zero-CPU wait for board activity (`seq > since`) or subagent state transition,
    /// bounded by `timeout_secs` and cancellable via `cancel`.
    /// Returns `(messages_since, active_subagents_remaining, timed_out)` or `None` if cancelled.
    pub async fn wait_for_activity_or_cancel(
        &self,
        agent_name: &str,
        since: usize,
        mentions_only: bool,
        timeout_secs: u64,
        cancel: &Notify,
    ) -> Option<(Vec<SwarmMessage>, usize, bool)> {
        let mut rx = self.subscribe();
        let initial_terminal = self.inner.finished_total.load(Ordering::SeqCst);

        let existing = self.read_messages(since).await;
        let has_hit = if mentions_only {
            existing.iter().any(|m| message_mentions(m, agent_name))
        } else {
            !existing.is_empty()
        };
        if has_hit {
            let active = self.active_subagent_count().await;
            return Some((existing, active, false));
        }

        let deadline = tokio::time::sleep(std::time::Duration::from_secs(timeout_secs.clamp(1, 120)));
        tokio::pin!(deadline);

        loop {
            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            // Register BEFORE checking the count. `notify_waiters` wakes only
            // waiters that are already registered, so a worker finishing
            // between the check and the select would otherwise be lost and
            // cost a full timeout slice.
            notified.as_mut().enable();

            let current_terminal = self.inner.finished_total.load(Ordering::SeqCst);
            if !mentions_only && current_terminal > initial_terminal {
                let msgs = self.read_messages(since).await;
                let active = self.active_subagent_count().await;
                return Some((msgs, active, false));
            }

            tokio::select! {
                _ = cancel.notified() => {
                    rearm_cancel(cancel);
                    return None;
                }
                _ = &mut deadline => {
                    let msgs = self.read_messages(since).await;
                    let active = self.active_subagent_count().await;
                    return Some((msgs, active, true));
                }
                recv_res = rx.recv() => {
                    match recv_res {
                        Ok(msg) => {
                            let matched = msg.seq > since && (!mentions_only || message_mentions(&msg, agent_name));
                            if matched {
                                let msgs = self.read_messages(since).await;
                                let active = self.active_subagent_count().await;
                                return Some((msgs, active, false));
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            let msgs = self.read_messages(since).await;
                            let matched = if mentions_only {
                                msgs.iter().any(|m| message_mentions(m, agent_name))
                            } else {
                                !msgs.is_empty()
                            };
                            if matched {
                                let active = self.active_subagent_count().await;
                                return Some((msgs, active, false));
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            let msgs = self.read_messages(since).await;
                            let active = self.active_subagent_count().await;
                            return Some((msgs, active, false));
                        }
                    }
                }
                _ = &mut notified => {
                    let msgs = self.read_messages(since).await;
                    let has_msgs = if mentions_only {
                        msgs.iter().any(|m| message_mentions(m, agent_name))
                    } else {
                        !msgs.is_empty()
                    };
                    let now_terminal = self.inner.finished_total.load(Ordering::SeqCst);
                    if has_msgs || (!mentions_only && now_terminal > initial_terminal) {
                        let active = self.active_subagent_count().await;
                        return Some((msgs, active, false));
                    }
                }
            }
        }
    }

    /// Zero-CPU wait until ALL currently active (`running` or `waiting`) subagents finish
    /// OR `timeout_secs` elapses OR `cancel` fires.
    /// Returns `(messages_since, active_subagents_remaining, timed_out)` or `None` if cancelled.
    pub async fn wait_for_all_or_cancel(
        &self,
        since: usize,
        timeout_secs: u64,
        cancel: &Notify,
    ) -> Option<(Vec<SwarmMessage>, usize, bool)> {
        let active_now = self.active_subagent_count().await;
        if active_now == 0 {
            let msgs = self.read_messages(since).await;
            return Some((msgs, 0, false));
        }

        let deadline = tokio::time::sleep(std::time::Duration::from_secs(timeout_secs.clamp(1, 120)));
        tokio::pin!(deadline);

        loop {
            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            // Same ordering as `wait_for_activity_or_cancel`: register first,
            // then read the state, or the finishing worker's wake is lost and
            // the wait sleeps out its whole timeout.
            notified.as_mut().enable();

            let active = self.active_subagent_count().await;
            if active == 0 {
                let msgs = self.read_messages(since).await;
                return Some((msgs, 0, false));
            }

            tokio::select! {
                _ = cancel.notified() => {
                    rearm_cancel(cancel);
                    return None;
                }
                _ = &mut deadline => {
                    let msgs = self.read_messages(since).await;
                    let remaining = self.active_subagent_count().await;
                    return Some((msgs, remaining, remaining > 0));
                }
                _ = &mut notified => {
                    let remaining = self.active_subagent_count().await;
                    if remaining == 0 {
                        let msgs = self.read_messages(since).await;
                        return Some((msgs, 0, false));
                    }
                }
            }
        }
    }

    /// Register a newly spawned subagent with initial status `"running"`.
    pub async fn register_subagent(
        &self,
        id: impl Into<String>,
        role: impl Into<String>,
        task: impl Into<String>,
        parent_id: Option<String>,
    ) -> SubagentHandle {
        self.register_subagent_with_tags(id, role, task, parent_id, None, None)
            .await
    }

    /// Register a newly spawned subagent with optional `(job)` and `(specialist)` tags.
    pub async fn register_subagent_with_tags(
        &self,
        id: impl Into<String>,
        role: impl Into<String>,
        task: impl Into<String>,
        parent_id: Option<String>,
        job_tag: Option<String>,
        specialist: Option<String>,
    ) -> SubagentHandle {
        let id_str = id.into();
        let now = chrono::Local::now().to_rfc3339();
        let handle = SubagentHandle {
            info: SubagentInfo {
                id: id_str.clone(),
                role: role.into(),
                task: task.into(),
                parent_id,
                status: "running".to_string(),
                created_at: now.clone(),
                updated_at: now,
                summary: String::new(),
                job_tag: normalize_opt_tag(job_tag),
                specialist: normalize_opt_tag(specialist),
                model: None,
                server_id: None,
                last_seq: None,
            },
            cancel_notify: Arc::new(Notify::new()),
            event_log: Arc::new(SubagentEventLog::new()),
        };

        let mut lock = self.inner.subagents.write().await;
        lock.insert(id_str, handle.clone());
        self.inner.state_seq.fetch_add(1, Ordering::SeqCst);
        self.inner.notify.notify_waiters();
        handle
    }

    /// Set the resolved model identifier for a registered subagent.
    pub async fn set_subagent_model(&self, id: &str, model: Option<String>) -> bool {
        let clean = normalize_opt_tag(model);
        let mut lock = self.inner.subagents.write().await;
        if let Some(handle) = lock.get_mut(id) {
            handle.info.model = clean;
            true
        } else {
            false
        }
    }

    /// Set the target execution server identifier for a registered subagent.
    pub async fn set_subagent_server(&self, id: &str, server_id: Option<String>) -> bool {
        let clean = normalize_opt_tag(server_id);
        let mut lock = self.inner.subagents.write().await;
        if let Some(handle) = lock.get_mut(id) {
            handle.info.server_id = clean;
            true
        } else {
            false
        }
    }

    /// Assign or update `(job)` and/or `(specialist)` tags on an existing subagent.
    pub async fn assign_subagent_tags(
        &self,
        id: &str,
        job_tag: Option<String>,
        specialist: Option<String>,
    ) -> bool {
        let mut lock = self.inner.subagents.write().await;
        if let Some(handle) = lock.get_mut(id) {
            if let Some(jt) = normalize_opt_tag(job_tag) {
                handle.info.job_tag = Some(jt);
            }
            if let Some(sp) = normalize_opt_tag(specialist) {
                handle.info.specialist = Some(sp);
            }
            true
        } else {
            false
        }
    }

    /// Create or update a `(job)` tag tracked on this swarm board.
    pub async fn create_or_update_job(
        &self,
        id: String,
        title: String,
        description: String,
        status: Option<String>,
    ) -> JobTag {
        let clean_id = {
            let trimmed = id.trim();
            if trimmed.is_empty() {
                "job".to_string()
            } else {
                trimmed.to_string()
            }
        };
        let clean_title = title.trim().to_string();
        let clean_desc = description.trim().to_string();
        let parsed_status = status
            .as_deref()
            .and_then(normalize_job_status)
            .map(str::to_string);

        let mut lock = self.inner.jobs.write().await;
        if let Some(existing) = lock.iter_mut().find(|j| j.id.eq_ignore_ascii_case(&clean_id)) {
            if !clean_title.is_empty() {
                existing.title = clean_title;
            }
            if !clean_desc.is_empty() {
                existing.description = clean_desc;
            }
            if let Some(st) = parsed_status {
                existing.status = st;
            }
            return existing.clone();
        }

        let job = JobTag {
            id: clean_id.clone(),
            title: if clean_title.is_empty() {
                clean_id
            } else {
                clean_title
            },
            description: clean_desc,
            status: parsed_status.unwrap_or_else(|| "open".to_string()),
            created_at: chrono::Local::now().to_rfc3339(),
        };
        push_capped(&mut lock, job.clone(), MAX_JOB_TAGS, |j: &JobTag| j.status == "done");
        job
    }

    /// Look up a `(job)` tag by ID (case-insensitive).
    pub async fn get_job(&self, id: &str) -> Option<JobTag> {
        let needle = id.trim();
        if needle.is_empty() {
            return None;
        }
        let lock = self.inner.jobs.read().await;
        lock.iter()
            .find(|j| j.id.eq_ignore_ascii_case(needle))
            .cloned()
    }

    /// List all `(job)` tags defined on this swarm board.
    pub async fn list_jobs(&self) -> Vec<JobTag> {
        let lock = self.inner.jobs.read().await;
        lock.clone()
    }

    /// Create or update a `(member specialist)` tag tracked on this swarm board.
    pub async fn create_or_update_specialist(
        &self,
        id: String,
        name: String,
        specialty: String,
        default_read_only: bool,
    ) -> SpecialistTag {
        self.create_or_update_specialist_with_choice(
            id,
            name,
            specialty,
            default_read_only,
            String::new(),
            String::new(),
            String::new(),
        )
        .await
    }

    /// Create or update a `(member specialist)` tag, including the model
    /// choice it carries into spawns.
    ///
    /// Empty `model`/`provider_id`/`thinking_effort` keep what the tag already
    /// has, matching how `name` and `specialty` update; `default_read_only`
    /// is always overwritten because it is a mode, not a default. A tag is
    /// matched by id or display name, case-insensitively, so writing the same
    /// specialist from two spawns updates one row instead of growing a pile.
    pub async fn create_or_update_specialist_with_choice(
        &self,
        id: String,
        name: String,
        specialty: String,
        default_read_only: bool,
        model: String,
        provider_id: String,
        thinking_effort: String,
    ) -> SpecialistTag {
        let clean_id = {
            let trimmed = id.trim();
            if trimmed.is_empty() {
                "specialist".to_string()
            } else {
                trimmed.to_string()
            }
        };
        let clean_name = name.trim().to_string();
        let clean_specialty = specialty.trim().to_string();
        let clean_model = model.trim().to_string();
        let clean_provider = provider_id.trim().to_string();
        let clean_effort = thinking_effort.trim().to_ascii_lowercase();

        let mut lock = self.inner.specialists.write().await;
        if let Some(existing) = lock
            .iter_mut()
            .find(|s| s.id.eq_ignore_ascii_case(&clean_id) || (!clean_name.is_empty() && s.name.eq_ignore_ascii_case(&clean_name)))
        {
            if !clean_name.is_empty() {
                existing.name = clean_name;
            }
            if !clean_specialty.is_empty() {
                existing.specialty = clean_specialty;
            }
            if !clean_model.is_empty() {
                existing.model = clean_model;
            }
            if !clean_provider.is_empty() {
                existing.provider_id = clean_provider;
            }
            if !clean_effort.is_empty() {
                existing.thinking_effort = clean_effort;
            }
            existing.default_read_only = default_read_only;
            return existing.clone();
        }

        let spec = SpecialistTag {
            id: clean_id.clone(),
            name: if clean_name.is_empty() {
                clean_id
            } else {
                clean_name
            },
            specialty: clean_specialty,
            default_read_only,
            model: clean_model,
            provider_id: clean_provider,
            thinking_effort: clean_effort,
            created_at: chrono::Local::now().to_rfc3339(),
        };
        push_capped(&mut lock, spec.clone(), MAX_SPECIALIST_TAGS, |_| false);
        spec
    }

    /// List all `(member specialist)` tags defined on this swarm board.
    pub async fn list_specialists(&self) -> Vec<SpecialistTag> {
        let lock = self.inner.specialists.read().await;
        lock.clone()
    }

    /// Look up a `(member specialist)` tag by ID or display name (case-insensitive).
    pub async fn get_specialist(&self, id_or_name: &str) -> Option<SpecialistTag> {
        let needle = id_or_name.trim();
        if needle.is_empty() {
            return None;
        }
        let lock = self.inner.specialists.read().await;
        lock.iter()
            .find(|s| s.id.eq_ignore_ascii_case(needle) || s.name.eq_ignore_ascii_case(needle))
            .cloned()
    }

    /// Update an existing subagent's status and optional summary.
    pub async fn update_subagent_status(
        &self,
        id: &str,
        status: &str,
        summary: Option<String>,
    ) -> bool {
        let mut lock = self.inner.subagents.write().await;
        if let Some(handle) = lock.get_mut(id) {
            let was_active = is_active_status(&handle.info.status);
            handle.info.status = status.to_string();
            handle.info.updated_at = chrono::Local::now().to_rfc3339();
            if let Some(s) = summary {
                handle.info.summary = s;
            }
            if was_active && !is_active_status(status) {
                self.inner.finished_total.fetch_add(1, Ordering::SeqCst);
            }
            drop(lock);
            self.inner.state_seq.fetch_add(1, Ordering::SeqCst);
            self.inner.notify.notify_waiters();
            true
        } else {
            false
        }
    }

    /// Look up a subagent handle by ID.
    pub async fn get_subagent(&self, id: &str) -> Option<SubagentHandle> {
        let lock = self.inner.subagents.read().await;
        lock.get(id).cloned()
    }

    /// The event log for a worker, live or retired. `None` when this board
    /// has never seen the id.
    pub async fn subagent_event_log(&self, id: &str) -> Option<Arc<SubagentEventLog>> {
        {
            let lock = self.inner.subagents.read().await;
            if let Some(handle) = lock.get(id) {
                return Some(handle.event_log.clone());
            }
        }
        let logs = self.inner.finished_event_logs.read().await;
        logs.iter()
            .find(|(existing_id, _)| existing_id == id)
            .map(|(_, log)| log.clone())
    }

    /// Record one child event into a worker's log. Unknown ids are a
    /// no-op: recording must never become a failure the forwarder has to
    /// handle, so there is deliberately no error to propagate.
    pub async fn record_subagent_event(&self, id: &str, event: HarnessEvent) {
        if let Some(log) = self.subagent_event_log(id).await {
            log.record(event).await;
        }
    }

    /// A worker's recorded events, oldest first, plus whether the log
    /// dropped any. Empty (and not truncated) for an unknown id.
    pub async fn subagent_events(&self, id: &str) -> (Vec<HarnessEvent>, bool) {
        match self.subagent_event_log(id).await {
            Some(log) => log.snapshot().await,
            None => (Vec::new(), false),
        }
    }

    /// List all subagents registered on this board, ordered by creation timestamp.
    pub async fn list_subagents(&self) -> Vec<SubagentInfo> {
        let lock = self.inner.subagents.read().await;
        let mut list: Vec<SubagentInfo> = lock.values().map(|h| h.info.clone()).collect();
        list.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
        list
    }

    /// The bounded record of finished subagents, oldest first.
    pub async fn list_finished_subagents(&self) -> Vec<SubagentInfo> {
        let lock = self.inner.finished_subagents.read().await;
        lock.iter().cloned().collect()
    }

    /// Move a finished subagent out of the live registry.
    ///
    /// The live map is what `active_subagent_count`, the swarm guard and the
    /// waits read: a completed worker left there forever inflates the guard's
    /// "finished" count with every worker of the session and keeps its strings
    /// alive. The record is kept (bounded at [`MAX_FINISHED_SUBAGENTS`]) for
    /// the wait report, and the messages the worker posted stay on the board as
    /// the durable history. Returns the archived record, or `None` for an
    /// unknown id or one that is still active.
    pub async fn retire_subagent(&self, id: &str) -> Option<SubagentInfo> {
        let (info, event_log) = {
            let mut lock = self.inner.subagents.write().await;
            match lock.get(id).map(|h| is_active_status(&h.info.status)) {
                Some(false) => lock
                    .remove(id)
                    .map(|h| (h.info, h.event_log)),
                _ => None,
            }
        }?;
        let mut record = self.inner.finished_subagents.write().await;
        if record.len() >= MAX_FINISHED_SUBAGENTS {
            record.pop_front();
        }
        record.push_back(info.clone());
        drop(record);
        // The log retires with the record, same bound: a finished worker's
        // transcript stays readable for exactly as long as its record does.
        {
            let mut logs = self.inner.finished_event_logs.write().await;
            if let Some(slot) = logs.iter_mut().find(|(existing_id, _)| existing_id == &info.id) {
                slot.1 = event_log;
            } else {
                if logs.len() >= MAX_FINISHED_SUBAGENTS {
                    logs.pop_front();
                }
                logs.push_back((info.id.clone(), event_log));
            }
        }
        // A retired worker is not coming back, so its claim must not outlive
        // it. Runs after the subagent locks are dropped: the task lock is
        // never held while another board lock is awaited.
        self.release_tasks_of(&info.id).await;
        Some(info)
    }

    /// Reopen the tasks a worker still holds when it retires or is cancelled,
    /// so a dead worker's claim (and its files) do not block the board
    /// forever. `review` is left alone on purpose: that work is finished and
    /// waiting on a verifier, not on the worker.
    async fn release_tasks_of(&self, worker_id: &str) -> usize {
        let mut lock = self.inner.tasks.write().await;
        let now = chrono::Local::now().to_rfc3339();
        let mut released = 0;
        for task in lock.iter_mut() {
            if task.is_active()
                && task.status != "review"
                && task
                    .claimed_by
                    .as_deref()
                    .is_some_and(|w| w.eq_ignore_ascii_case(worker_id))
            {
                task.status = "open".to_string();
                task.claimed_by = None;
                task.blocked_reason = None;
                task.updated_at = now.clone();
                released += 1;
            }
        }
        if released > 0 {
            self.inner.state_seq.fetch_add(1, Ordering::SeqCst);
        }
        released
    }

    /// Signal cancellation for a single subagent and mark active ones as `"stopped"`.
    pub async fn cancel_subagent(&self, id: &str) -> bool {
        let mut lock = self.inner.subagents.write().await;
        if let Some(handle) = lock.get_mut(id) {
            handle.cancel_notify.notify_one();
            if is_active_status(&handle.info.status) {
                handle.info.status = "stopped".to_string();
                handle.info.updated_at = chrono::Local::now().to_rfc3339();
                self.inner.finished_total.fetch_add(1, Ordering::SeqCst);
            }
            drop(lock);
            self.inner.state_seq.fetch_add(1, Ordering::SeqCst);
            self.inner.notify.notify_waiters();
            self.release_tasks_of(id).await;
            true
        } else {
            false
        }
    }

    /// Cancel every active subagent on this board.
    pub async fn cancel_all_subagents(&self) {
        let cancelled: Vec<String> = {
            let mut lock = self.inner.subagents.write().await;
            let now = chrono::Local::now().to_rfc3339();
            for handle in lock.values_mut() {
                handle.cancel_notify.notify_one();
                if is_active_status(&handle.info.status) {
                    handle.info.status = "stopped".to_string();
                    handle.info.updated_at = now.clone();
                    self.inner.finished_total.fetch_add(1, Ordering::SeqCst);
                }
            }
            lock.keys().cloned().collect()
        };
        self.inner.state_seq.fetch_add(1, Ordering::SeqCst);
        self.inner.notify.notify_waiters();
        for id in cancelled {
            self.release_tasks_of(&id).await;
        }
    }

    /// Count subagents currently `"running"` or `"waiting"`.
    pub async fn active_subagent_count(&self) -> usize {
        let lock = self.inner.subagents.read().await;
        lock.values()
            .filter(|h| is_active_status(&h.info.status))
            .count()
    }

    /// Record an artifact created during the session (bounded at `MAX_ARTIFACTS`).
    pub async fn add_artifact(
        &self,
        id: impl Into<String>,
        title: impl Into<String>,
        kind: impl Into<String>,
        path: impl Into<String>,
        preview: impl Into<String>,
    ) -> ArtifactRecord {
        let record = ArtifactRecord {
            id: id.into(),
            title: title.into(),
            kind: kind.into(),
            path: path.into(),
            preview: preview.into(),
            created_at: chrono::Local::now().to_rfc3339(),
        };

        let mut lock = self.inner.artifacts.write().await;
        if lock.len() >= MAX_ARTIFACTS {
            lock.remove(0);
        }
        lock.push(record.clone());
        record
    }

    /// List artifacts recorded in this session.
    pub async fn list_artifacts(&self) -> Vec<ArtifactRecord> {
        let lock = self.inner.artifacts.read().await;
        lock.clone()
    }

    // ------------------------------------------------------------------
    // Task board
    // ------------------------------------------------------------------

    /// Create a structured task.
    ///
    /// Validates what the task is FOR: a non-empty deliverable, contract and
    /// owned-files list. Two tasks that are both open may not own the same
    /// path - the ownership the design review asked for - and the refusal
    /// names both tasks. Active tasks are checked again at claim and at spawn.
    pub async fn create_task(&self, draft: TaskDraft) -> Result<Task, String> {
        let deliverable = draft.deliverable.trim();
        if deliverable.is_empty() {
            return Err(
                "A task needs a non-empty 'deliverable' (what must exist at the end).".to_string(),
            );
        }
        let contract = draft.contract.trim();
        if contract.is_empty() {
            return Err(
                "A task needs a non-empty 'contract' (how the deliverable is checked).".to_string(),
            );
        }
        let owned_files = normalize_task_files(&draft.owned_files);
        if owned_files.is_empty() {
            return Err("A task needs at least one non-empty owned file path.".to_string());
        }

        let mut lock = self.inner.tasks.write().await;
        if lock.len() >= MAX_TASKS {
            // The board is full of history, not of work: reclaim the oldest
            // terminal task instead of bricking every later create. Only when
            // nothing is terminal is this a real wall.
            let victim = lock
                .iter()
                .position(|t| t.status == "done")
                .or_else(|| lock.iter().position(|t| t.is_terminal()));
            match victim {
                Some(idx) => {
                    lock.remove(idx);
                }
                None => {
                    return Err(format!(
                        "This board already holds the maximum of {} tasks and none is done or failed; finish one before creating more.",
                        MAX_TASKS
                    ))
                }
            }
        }

        let id = match draft.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(id) => id.to_string(),
            None => loop {
                let n = self.inner.next_task_seq.fetch_add(1, Ordering::SeqCst);
                let candidate = format!("task_{}", n);
                if !lock.iter().any(|t| t.id.eq_ignore_ascii_case(&candidate)) {
                    break candidate;
                }
            },
        };
        if let Some(existing) = lock.iter().find(|t| t.id.eq_ignore_ascii_case(&id)) {
            return Err(format!(
                "Task '{}' already exists on this board (status: {}).",
                existing.id, existing.status
            ));
        }

        // Two OPEN tasks may not own the same path. The check is against open
        // tasks only by design: claiming is the second gate, where an active
        // task's ownership is enforced.
        let mut conflict: Option<(String, String)> = None;
        for other in lock.iter().filter(|t| t.is_open() && !t.owned_files.is_empty()) {
            if let Some(pair) = first_owned_overlap(&owned_files, &other.owned_files) {
                conflict = Some((
                    other.id.clone(),
                    format!("{} (\"{}\")", pair, other.title),
                ));
                break;
            }
        }
        if let Some((blocker_id, detail)) = conflict {
            return Err(format!(
                "Task '{}' cannot own {}: open task '{}' already owns it.",
                id, detail, blocker_id
            ));
        }

        let depends_on = {
            let mut deps: Vec<String> = Vec::new();
            for dep in &draft.depends_on {
                let dep = dep.trim();
                if dep.is_empty() || dep.eq_ignore_ascii_case(&id) {
                    continue;
                }
                if !deps.iter().any(|d| d.eq_ignore_ascii_case(dep)) {
                    deps.push(dep.to_string());
                }
            }
            deps
        };
        // A dependency that does not exist can never be done, and depends_on
        // is not editable later: a typo would lock the task forever. Refuse it
        // at creation, while the mistake is still cheap to fix.
        for dep in &depends_on {
            if !lock.iter().any(|t| t.id.eq_ignore_ascii_case(dep)) {
                return Err(format!(
                    "Task '{}' depends on unknown task '{}'; create '{}' first (dependencies cannot be cleared after creation).",
                    id, dep, dep
                ));
            }
        }

        let now = chrono::Local::now().to_rfc3339();
        let title = draft.title.trim();
        let title = if title.is_empty() {
            id.clone()
        } else {
            title.to_string()
        };
        let task = Task {
            id,
            title,
            deliverable: deliverable.to_string(),
            contract: contract.to_string(),
            constraints: draft
                .constraints
                .iter()
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty())
                .collect(),
            owned_files,
            status: "open".to_string(),
            claimed_by: None,
            depends_on,
            result: None,
            created_by: draft.created_by.trim().to_string(),
            verified_by: None,
            blocked_reason: None,
            created_at: now.clone(),
            updated_at: now,
        };
        lock.push(task.clone());
        drop(lock);
        self.inner.state_seq.fetch_add(1, Ordering::SeqCst);
        Ok(task)
    }

    /// Look up a task by id (case-insensitive).
    pub async fn get_task(&self, id: &str) -> Option<Task> {
        let needle = id.trim();
        if needle.is_empty() {
            return None;
        }
        let lock = self.inner.tasks.read().await;
        lock.iter()
            .find(|t| t.id.eq_ignore_ascii_case(needle))
            .cloned()
    }

    /// Every task on the board, oldest first.
    pub async fn list_tasks(&self) -> Vec<Task> {
        let lock = self.inner.tasks.read().await;
        lock.clone()
    }

    /// Remove a terminal task from the board (orchestrator only).
    ///
    /// Done and failed tasks are history, not work; without a delete the
    /// board only ever grows to [`MAX_TASKS`] and stays there.
    pub async fn delete_task(&self, task_id: &str, orchestrator: bool) -> Result<Task, String> {
        if !orchestrator {
            return Err("Only the orchestrator can delete a task.".to_string());
        }
        let mut lock = self.inner.tasks.write().await;
        let idx = lock
            .iter()
            .position(|t| t.id.eq_ignore_ascii_case(task_id.trim()))
            .ok_or_else(|| format!("No task '{}' on this board.", task_id.trim()))?;
        if !lock[idx].is_terminal() {
            return Err(format!(
                "Task '{}' is {}; only done or failed tasks can be deleted.",
                lock[idx].id, lock[idx].status
            ));
        }
        let removed = lock.remove(idx);
        drop(lock);
        self.inner.state_seq.fetch_add(1, Ordering::SeqCst);
        Ok(removed)
    }

    /// A worker takes an open task. Refuses when the task is not open, when a
    /// dependency is not done, or when its owned files overlap another ACTIVE
    /// task's - naming both tasks.
    pub async fn claim_task(&self, task_id: &str, worker_id: &str) -> Result<Task, String> {
        self.claim_task_with_override(task_id, worker_id, false, None)
            .await
    }

    /// Claim, or - orchestrator only - take over a claim that has gone stale.
    ///
    /// A worker that dies without a retire or cancel leaves its task claimed;
    /// after [`STALE_CLAIM_SECS`] the orchestrator may hand it to another
    /// worker with a reason. The takeover is posted to the board, so the
    /// reason is recorded rather than trusted to a caller's memory.
    pub async fn claim_task_with_override(
        &self,
        task_id: &str,
        worker_id: &str,
        orchestrator: bool,
        takeover_reason: Option<&str>,
    ) -> Result<Task, String> {
        let worker = worker_id.trim();
        if worker.is_empty() {
            return Err("claim_task needs a non-empty worker id.".to_string());
        }
        let mut lock = self.inner.tasks.write().await;
        let idx = lock
            .iter()
            .position(|t| t.id.eq_ignore_ascii_case(task_id.trim()))
            .ok_or_else(|| format!("No task '{}' on this board.", task_id.trim()))?;

        let id = lock[idx].id.clone();
        if let Some(dep) = lock[idx].depends_on.iter().find(|dep| {
            !lock
                .iter()
                .any(|t| t.id.eq_ignore_ascii_case(dep) && t.status == "done")
        }) {
            let dep_state = lock
                .iter()
                .find(|t| t.id.eq_ignore_ascii_case(dep))
                .map(|t| t.status.clone())
                .unwrap_or_else(|| "unknown".to_string());
            return Err(format!(
                "Task '{}' depends on '{}' ({}); it cannot be claimed until that task is done.",
                id, dep, dep_state
            ));
        }

        let mut takeover_note: Option<String> = None;
        let mut previous_owner: Option<String> = None;
        if !lock[idx].is_open() {
            let reason = takeover_reason
                .map(str::trim)
                .filter(|r| !r.is_empty());
            if orchestrator && reason.is_some() && lock[idx].is_active() && claim_is_stale(&lock[idx].updated_at) {
                takeover_note = reason.map(str::to_string);
                previous_owner = lock[idx].claimed_by.clone();
            } else {
                let task = &lock[idx];
                return Err(match task.claimed_by.as_deref() {
                    Some(owner) if !owner.is_empty() => format!(
                        "Task '{}' is already {} (claimed by '{}').",
                        task.id, task.status, owner
                    ),
                    _ => format!("Task '{}' is already {}.", task.id, task.status),
                });
            }
        }

        let owned = lock[idx].owned_files.clone();
        for other in lock.iter().filter(|t| {
            !t.id.eq_ignore_ascii_case(&id) && t.is_active() && !t.owned_files.is_empty()
        }) {
            if let Some(pair) = first_owned_overlap(&owned, &other.owned_files) {
                return Err(format!(
                    "Task '{}' cannot be claimed: its owned file {} overlaps ACTIVE task '{}' (\"{}\", status: {}, owner: {}).",
                    id,
                    pair,
                    other.id,
                    other.title,
                    other.status,
                    other.claimed_by.as_deref().unwrap_or("nobody")
                ));
            }
        }

        let task = &mut lock[idx];
        task.status = "claimed".to_string();
        task.claimed_by = Some(worker.to_string());
        task.blocked_reason = None;
        task.updated_at = chrono::Local::now().to_rfc3339();
        let claimed = task.clone();
        drop(lock);
        self.inner.state_seq.fetch_add(1, Ordering::SeqCst);
        if let Some(reason) = takeover_note {
            self.post_message_with_tags(
                "coordinator",
                None,
                format!(
                    "Task '{}' claim by '{}' was stale (>{}s); taken over by '{}': {}",
                    claimed.id,
                    previous_owner.as_deref().unwrap_or("nobody"),
                    STALE_CLAIM_SECS,
                    claimed.claimed_by.as_deref().unwrap_or(worker),
                    reason
                ),
                None,
                None,
            )
            .await;
        }
        Ok(claimed)
    }

    /// Update a task's status and/or structured result.
    ///
    /// Only the task's owner, its creator, or the orchestrator may do this.
    /// The result is validated; a task can only become `done` with a valid
    /// result AND a `verified_by` naming who checked its contract.
    pub async fn update_task(
        &self,
        task_id: &str,
        caller: &str,
        orchestrator: bool,
        update: TaskUpdate,
    ) -> Result<Task, String> {
        // Snapshot what may stand as a verifier BEFORE taking the task lock:
        // update_task must never await on another board lock while holding it.
        let verifier_pool = self.verifier_pool().await;
        let mut lock = self.inner.tasks.write().await;
        let idx = lock
            .iter()
            .position(|t| t.id.eq_ignore_ascii_case(task_id.trim()))
            .ok_or_else(|| format!("No task '{}' on this board.", task_id.trim()))?;

        {
            let task = &lock[idx];
            let is_owner = task
                .claimed_by
                .as_deref()
                .is_some_and(|w| w.eq_ignore_ascii_case(caller.trim()));
            let is_creator = task.created_by.eq_ignore_ascii_case(caller.trim());
            if !(orchestrator || is_owner || is_creator) {
                return Err(format!(
                    "Task '{}' is owned by '{}'; only that worker or the orchestrator can update it.",
                    task.id,
                    task.claimed_by.as_deref().unwrap_or("nobody")
                ));
            }
        }

        let mut status = match update.status.as_deref() {
            Some(raw) => Some(
                normalize_task_status(raw)
                    .ok_or_else(|| {
                        format!(
                            "Invalid task status '{}' (expected one of: {}).",
                            raw.trim(),
                            TASK_STATUSES.join(", ")
                        )
                    })?
                    .to_string(),
            ),
            None => None,
        };

        if let Some(ref result) = update.result {
            validate_task_result(result)?;
            match status {
                Some(ref requested) if !result.status.eq_ignore_ascii_case(requested) => {
                    return Err(format!(
                        "Result status '{}' contradicts the requested task status '{}'.",
                        result.status, requested
                    ));
                }
                Some(_) => {}
                None => {
                    status = normalize_task_status(&result.status).map(str::to_string);
                }
            }
        }

        let next_status = status.clone().unwrap_or_else(|| lock[idx].status.clone());
        let next_result = update.result.clone().or_else(|| lock[idx].result.clone());
        let next_verified = update
            .verified_by
            .clone()
            .or_else(|| lock[idx].verified_by.clone());

        if next_status == "done" {
            let result = next_result.as_ref().ok_or_else(|| {
                format!(
                    "Task '{}' cannot be marked done without a structured result (status, files_changed, tests_run, blockers, acceptance_notes).",
                    lock[idx].id
                )
            })?;
            validate_task_result(result)?;
            // The consistency check above only sees a result supplied by THIS
            // call. A stored result still counts - it is what the task would
            // close with - so the gate checks it too, whichever call set it.
            if normalize_task_status(&result.status) != Some("done") {
                return Err(format!(
                    "Task '{}' cannot be marked done: its stored result says '{}'. Report a done result first.",
                    lock[idx].id, result.status
                ));
            }
            let verified = next_verified.as_deref().unwrap_or("").trim();
            if verified.is_empty() {
                return Err(format!(
                    "Task '{}' cannot be marked done until its contract is checked: pass verified_by with the verifier's id.",
                    lock[idx].id
                ));
            }
            // A verifier is a claim about independence, so it is checked
            // against the board, not trusted as prose: the owner cannot sign
            // off its own work, a worker cannot verify itself, and the name
            // must be a real specialist or subagent (or the orchestrator).
            let owner = lock[idx].claimed_by.as_deref().unwrap_or("").trim();
            if !owner.is_empty() && verified.eq_ignore_ascii_case(owner) {
                return Err(format!(
                    "Task '{}' cannot be marked done by its own owner '{}': name an independent verifier.",
                    lock[idx].id, owner
                ));
            }
            if !orchestrator && verified.eq_ignore_ascii_case(caller.trim()) {
                return Err(format!(
                    "Task '{}': '{}' cannot verify its own work; name an independent verifier.",
                    lock[idx].id, verified
                ));
            }
            if !verifier_pool.iter().any(|v| v.eq_ignore_ascii_case(verified)) {
                return Err(format!(
                    "Task '{}': verifier '{}' is not a known specialist or subagent on this board; register one, or name the orchestrator ('coordinator').",
                    lock[idx].id, verified
                ));
            }
        }
        let next_blocked_reason = if next_status == "blocked" {
            let from_update = update
                .blocked_reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let from_result = next_result
                .as_ref()
                .map(|r| r.blockers.join("; "))
                .filter(|s| !s.is_empty());
            match from_update
                .map(str::to_string)
                .or(from_result)
                .or_else(|| lock[idx].blocked_reason.clone())
            {
                Some(reason) => Some(reason),
                None => {
                    return Err(format!(
                        "Task '{}' cannot be marked blocked without a reason (blocked_reason or result.blockers).",
                        lock[idx].id
                    ))
                }
            }
        } else {
            None
        };

        let task = &mut lock[idx];
        if let Some(st) = status {
            if st == "open" {
                task.claimed_by = None;
            }
            task.status = st;
        }
        if let Some(result) = update.result {
            task.result = Some(result);
        }
        let verifier = update
            .verified_by
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        if let Some(verifier) = verifier {
            task.verified_by = Some(verifier);
        }
        if task.status == "blocked" {
            task.blocked_reason = next_blocked_reason;
        } else {
            task.blocked_reason = None;
        }
        task.updated_at = chrono::Local::now().to_rfc3339();
        let updated = task.clone();
        drop(lock);
        self.inner.state_seq.fetch_add(1, Ordering::SeqCst);
        Ok(updated)
    }

    /// Every name that may stand as a verifier on the done-gate: live and
    /// finished subagents, specialist tags (id or display name), and the
    /// orchestrator's own aliases. A snapshot, read before the task lock.
    async fn verifier_pool(&self) -> Vec<String> {
        let mut pool = vec![
            "coordinator".to_string(),
            "orchestrator".to_string(),
            "root".to_string(),
            "harness".to_string(),
        ];
        {
            let subs = self.inner.subagents.read().await;
            pool.extend(subs.values().map(|h| h.info.id.clone()));
        }
        {
            let finished = self.inner.finished_subagents.read().await;
            pool.extend(finished.iter().map(|s| s.id.clone()));
        }
        {
            let specialists = self.inner.specialists.read().await;
            for sp in specialists.iter() {
                pool.push(sp.id.clone());
                pool.push(sp.name.clone());
            }
        }
        pool
    }

    /// Post a blocking request tied to a task and wake the target.
    ///
    /// The task is marked `blocked` with the reason (and who it waits on), and
    /// a directed board message reaches the target's inbox - the same routing
    /// a `send_message` to a peer uses - so a `wait` on that peer wakes.
    pub async fn request_help(
        &self,
        task_id: &str,
        caller: &str,
        orchestrator: bool,
        target: &str,
        reason: &str,
    ) -> Result<(Task, SwarmMessage), String> {
        let target = target.trim().trim_start_matches('@').trim();
        if target.is_empty() {
            return Err("request_help needs a non-empty target (peer id or role).".to_string());
        }
        let reason = reason.trim();
        if reason.is_empty() {
            return Err("request_help needs a non-empty reason (use 'content').".to_string());
        }
        // The board is shared state and the reason is arbitrary model text:
        // clip it once, here, before it is stored on the task or posted.
        let reason = clip_chars(reason, MAX_HELP_REASON_CHARS);
        // A peer that is already gone will never read its inbox. Parking the
        // task on it would deadlock until an orchestrator noticed, so the
        // request lands as a report instead of a block.
        let peer_live = self.peer_is_live(&target).await;

        let task = {
            let mut lock = self.inner.tasks.write().await;
            let idx = lock
                .iter()
                .position(|t| t.id.eq_ignore_ascii_case(task_id.trim()))
                .ok_or_else(|| format!("No task '{}' on this board.", task_id.trim()))?;
            {
                let task = &lock[idx];
                let is_owner = task
                    .claimed_by
                    .as_deref()
                    .is_some_and(|w| w.eq_ignore_ascii_case(caller.trim()));
                let is_creator = task.created_by.eq_ignore_ascii_case(caller.trim());
                if !(orchestrator || is_owner || is_creator) {
                    return Err(format!(
                        "Task '{}' is owned by '{}'; only that worker or the orchestrator can request help for it.",
                        task.id,
                        task.claimed_by.as_deref().unwrap_or("nobody")
                    ));
                }
                if task.is_terminal() {
                    return Err(format!(
                        "Task '{}' is already {}; there is nothing to unblock.",
                        task.id, task.status
                    ));
                }
            }
            let task = &mut lock[idx];
            if peer_live {
                task.status = "blocked".to_string();
                task.blocked_reason = Some(clip_chars(
                    &format!("{} (waiting on @{})", reason, target),
                    MAX_HELP_REASON_CHARS,
                ));
            } else if task.status == "blocked" {
                // It was waiting for someone; if that someone is gone, a
                // newer request must not leave it parked on a dead inbox.
                task.status = if task.claimed_by.is_some() {
                    "claimed".to_string()
                } else {
                    "open".to_string()
                };
                task.blocked_reason = None;
            }
            task.updated_at = chrono::Local::now().to_rfc3339();
            task.clone()
        };

        let msg = self
            .post_message_with_tags(
                caller.to_string(),
                Some(if peer_live {
                    target.to_string()
                } else {
                    "coordinator".to_string()
                }),
                if peer_live {
                    format!("HELP REQUEST [task {}]: {}", task.id, reason)
                } else {
                    format!(
                        "HELP REQUEST [task {}] could not be parked on @{} (not live); task is now {}: {}",
                        task.id, target, task.status, reason
                    )
                },
                None,
                None,
            )
            .await;
        Ok((task, msg))
    }

    /// Whether `target` names something that can still read its inbox: a live
    /// subagent (by id or role) or the orchestrator's aliases.
    async fn peer_is_live(&self, target: &str) -> bool {
        let target = target.trim().trim_start_matches('@');
        if target.is_empty() {
            return false;
        }
        if matches!(
            target.to_ascii_lowercase().as_str(),
            "coordinator" | "orchestrator" | "root" | "harness"
        ) {
            return true;
        }
        let lock = self.inner.subagents.read().await;
        lock.values().any(|h| {
            is_active_status(&h.info.status)
                && (h.info.id.eq_ignore_ascii_case(target)
                    || h.info.role.eq_ignore_ascii_case(target))
        })
    }

    /// Refuse a subagent spawn whose files an active task already owns.
    ///
    /// `files` used to be advisory - a worker could be spawned over another
    /// worker's files while the first was still editing them. The message
    /// names the task and its owner so the orchestrator can pick another file
    /// or wait.
    pub async fn check_file_ownership(&self, files: &[String]) -> Result<(), String> {
        let owned = normalize_task_files(files);
        if owned.is_empty() {
            return Ok(());
        }
        let lock = self.inner.tasks.read().await;
        for task in lock.iter().filter(|t| t.is_active() && !t.owned_files.is_empty()) {
            if let Some(pair) = first_owned_overlap(&owned, &task.owned_files) {
                return Err(format!(
                    "{} is owned by ACTIVE task '{}' (\"{}\", status: {}, owner: {}); wait for it or pick different files.",
                    pair,
                    task.id,
                    task.title,
                    task.status,
                    task.claimed_by.as_deref().unwrap_or("nobody")
                ));
            }
        }
        Ok(())
    }

    /// Refuse a file write by `agent_id` to a path an ACTIVE task owns unless
    /// that agent is the task's owner.
    ///
    /// This is the write-time half of ownership: `check_file_ownership` guards
    /// spawns, but a spawned worker gets the whole workspace, so the file tools
    /// are where an actual write passes. A task that is active with no owner
    /// vouches for nobody; the orchestrator has to reopen it.
    pub async fn check_write_ownership(
        &self,
        agent_id: &str,
        files: &[String],
    ) -> Result<(), String> {
        let owned = normalize_task_files(files);
        if owned.is_empty() {
            return Ok(());
        }
        let agent = agent_id.trim();
        let lock = self.inner.tasks.read().await;
        for task in lock.iter().filter(|t| t.is_active() && !t.owned_files.is_empty()) {
            let Some(pair) = first_owned_overlap(&owned, &task.owned_files) else {
                continue;
            };
            match task.claimed_by.as_deref().filter(|o| !o.is_empty()) {
                Some(owner) if owner.eq_ignore_ascii_case(agent) => continue,
                Some(owner) => {
                    return Err(format!(
                        "{} is owned by ACTIVE task '{}' (\"{}\", status: {}, owner: {}); only that worker may write it.",
                        pair, task.id, task.title, task.status, owner
                    ))
                }
                None => {
                    return Err(format!(
                        "{} is owned by ACTIVE task '{}' (\"{}\", status: {}, owner: nobody); the orchestrator must release it first.",
                        pair, task.id, task.title, task.status
                    ))
                }
            }
        }
        Ok(())
    }
}

fn message_mentions(msg: &SwarmMessage, agent_name: &str) -> bool {
    if let Some(target) = msg.target.as_deref() {
        if target.eq_ignore_ascii_case(agent_name) || target.eq_ignore_ascii_case("all") {
            return true;
        }
    }
    contains_at_mention(&msg.content, agent_name) || contains_at_mention(&msg.content, "all")
}

/// Hand a consumed cancellation back to the token.
///
/// `Notify::notify_one` stores ONE permit and `notified()` consumes it. A wait
/// that observes the Stop and returns `None` would otherwise swallow it: the
/// runner's next `notified()` - the next model call - would find nothing and
/// the turn would keep running after the operator stopped it. Re-arming keeps
/// the request pending for whoever checks next.
fn rearm_cancel(cancel: &Notify) {
    cancel.notify_one();
}

fn contains_at_mention(content: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let needle = format!("@{}", name);
    let mut search_from = 0;
    while let Some(rel_idx) = content[search_from..].find(&needle) {
        let start = search_from + rel_idx;
        let preceded_ok = start == 0
            || !content[..start]
                .chars()
                .next_back()
                .map(|c| c.is_alphanumeric() || c == '_' || c == '-')
                .unwrap_or(false);
        let after = start + needle.len();
        let followed_ok = after >= content.len()
            || !content[after..]
                .chars()
                .next()
                .map(|c| c.is_alphanumeric() || c == '_' || c == '-')
                .unwrap_or(false);
        if preceded_ok && followed_ok {
            return true;
        }
        search_from = start + 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn subagent_and_coordinator_receive_directed_board_inbox() {
        let board = SwarmBoard::new();
        board
            .post_message("sub_worker_1", Some("sub_worker_2".into()), "Found bug in parser")
            .await;
        board
            .post_message("sub_worker_2", Some("coordinator".into()), "Ready for final review")
            .await;

        let (sub2_msgs, seq2) = board.read_inbox_for("sub_worker_2", false, 0).await;
        assert_eq!(sub2_msgs.len(), 1);
        assert_eq!(sub2_msgs[0].sender, "sub_worker_1");
        assert_eq!(seq2, 2);

        let (orch_msgs, _) = board.read_inbox_for("harness", true, 0).await;
        assert_eq!(orch_msgs.len(), 1);
        assert_eq!(orch_msgs[0].sender, "sub_worker_2");

        // Cursor advances so previously drained messages are not delivered twice.
        let (empty_msgs, _) = board.read_inbox_for("sub_worker_2", false, seq2).await;
        assert!(empty_msgs.is_empty());
    }

    /// A specialist is a reusable model choice, not only instructions: the
    /// choice is stored on the tag, an update with empty fields keeps it (so a
    /// later prompt-only write cannot silently wipe it), and a new value wins.
    #[tokio::test]
    async fn specialist_tags_carry_a_model_choice() {
        let board = SwarmBoard::new();
        let created = board
            .create_or_update_specialist_with_choice(
                "cheap".into(),
                "Cheap".into(),
                "Fast probes".into(),
                true,
                "small-model".into(),
                "prov-a".into(),
                "Low".into(),
            )
            .await;
        assert_eq!(created.model, "small-model");
        assert_eq!(created.provider_id, "prov-a");
        assert_eq!(created.thinking_effort, "low", "effort is normalized");

        // The old prompt-only entry point must not erase the choice.
        let kept = board
            .create_or_update_specialist(
                "cheap".into(),
                "Cheap".into(),
                "Fast probes, revised".into(),
                true,
            )
            .await;
        assert_eq!(kept.model, "small-model");
        assert_eq!(kept.provider_id, "prov-a");
        assert_eq!(kept.thinking_effort, "low");
        assert_eq!(kept.specialty, "Fast probes, revised");

        // A new choice replaces the old one, and the id is still one row.
        let replaced = board
            .create_or_update_specialist_with_choice(
                "cheap".into(),
                "Cheap".into(),
                String::new(),
                false,
                "strong-model".into(),
                String::new(),
                "high".into(),
            )
            .await;
        assert_eq!(replaced.model, "strong-model");
        assert_eq!(replaced.provider_id, "prov-a", "empty keeps the stored provider");
        assert_eq!(replaced.thinking_effort, "high");
        assert!(!replaced.default_read_only);
        assert_eq!(board.list_specialists().await.len(), 1);
    }

    /// Job and specialist tags are capped like messages and artifacts: a
    /// model-chosen tag id must not grow the board without limit, and a done
    /// job stays listed until its slot is needed.
    #[tokio::test]
    async fn job_and_specialist_tags_are_bounded() {
        let board = SwarmBoard::new();
        board
            .create_or_update_job(
                "finished".into(),
                "Finished".into(),
                String::new(),
                Some("done".into()),
            )
            .await;
        for i in 0..(MAX_JOB_TAGS - 1) {
            board
                .create_or_update_job(
                    format!("open-{i}"),
                    String::new(),
                    String::new(),
                    Some("open".into()),
                )
                .await;
        }
        assert_eq!(board.list_jobs().await.len(), MAX_JOB_TAGS);
        assert!(
            board.get_job("finished").await.is_some(),
            "a done job remains listed until evicted"
        );

        board
            .create_or_update_job("fresh".into(), String::new(), String::new(), None)
            .await;
        assert_eq!(board.list_jobs().await.len(), MAX_JOB_TAGS);
        assert!(
            board.get_job("finished").await.is_none(),
            "the terminal job is evicted first"
        );
        assert!(
            board.get_job("open-0").await.is_some(),
            "a live job outlives a finished one"
        );
        assert!(board.get_job("fresh").await.is_some());

        for i in 0..MAX_SPECIALIST_TAGS {
            board
                .create_or_update_specialist(
                    format!("sp-{i}"),
                    format!("Sp {i}"),
                    String::new(),
                    false,
                )
                .await;
        }
        assert_eq!(board.list_specialists().await.len(), MAX_SPECIALIST_TAGS);
        board
            .create_or_update_specialist("sp-fresh".into(), "Fresh".into(), String::new(), false)
            .await;
        assert_eq!(board.list_specialists().await.len(), MAX_SPECIALIST_TAGS);
        assert!(
            board.get_specialist("sp-0").await.is_none(),
            "the oldest specialist is evicted"
        );
        assert!(board.get_specialist("sp-fresh").await.is_some());
    }

    /// A Stop that lands inside a wait must not be consumed by it: `notify_one`
    /// stores one permit, the wait's `notified()` takes it, and if the wait
    /// returned without handing it back the runner's next model call would see
    /// nothing and keep running after the operator stopped the turn.
    #[tokio::test]
    async fn a_cancelled_wait_hands_the_stop_back() {
        let board = SwarmBoard::new();
        board.register_subagent("sub_1", "worker", "t", None).await;

        let cancel = Notify::new();
        cancel.notify_one();
        assert!(
            board.wait_for_all_or_cancel(0, 5, &cancel).await.is_none(),
            "the wait reports the cancellation"
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), cancel.notified())
                .await
                .is_ok(),
            "wait_for_all_or_cancel swallowed the Stop"
        );

        let cancel = Notify::new();
        cancel.notify_one();
        assert!(
            board
                .wait_for_activity_or_cancel("root", 0, false, 5, &cancel)
                .await
                .is_none(),
            "the wait reports the cancellation"
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), cancel.notified())
                .await
                .is_ok(),
            "wait_for_activity_or_cancel swallowed the Stop"
        );
    }

    /// `latest_seq` feeds `since` cursors, and every reader uses a strict `>`.
    /// It must therefore only ever name a message that is already readable: the
    /// seq is assigned before the push, so reading `next_seq - 1` could hand
    /// out a cursor that skips the in-flight message forever.
    #[tokio::test]
    async fn latest_seq_never_names_a_message_that_is_not_pushed_yet() {
        let board = SwarmBoard::new();
        assert_eq!(board.latest_seq(), 0);

        // The window inside post_message_with_tags: seq taken, push not done.
        let assigned = board.inner.next_seq.fetch_add(1, Ordering::SeqCst);
        assert_eq!(
            board.latest_seq(),
            0,
            "seq {assigned} is assigned but not readable"
        );

        let posted = board.post_message("a", None, "hello").await;
        assert_eq!(posted.seq, assigned + 1);
        assert_eq!(board.latest_seq(), posted.seq);

        // Clearing the retained history must not rewind the cursor.
        board.clear_messages().await;
        assert_eq!(board.latest_seq(), posted.seq);
    }

    /// Finished workers leave the live map (so the guard's "finished" count is
    /// not every worker of the session) but their record is kept, bounded.
    #[tokio::test]
    async fn finished_subagents_leave_the_live_map_and_keep_a_bounded_record() {
        let board = SwarmBoard::new();
        board
            .register_subagent("sub_live", "worker", "still going", None)
            .await;
        board
            .register_subagent("sub_done", "worker", "done", None)
            .await;
        board
            .update_subagent_status("sub_done", "completed", Some("ok".into()))
            .await;

        assert!(
            board.retire_subagent("sub_live").await.is_none(),
            "an active worker is never retired"
        );
        assert!(board.get_subagent("sub_live").await.is_some());

        let retired = board
            .retire_subagent("sub_done")
            .await
            .expect("a finished worker retires");
        assert_eq!(retired.status, "completed");
        assert_eq!(retired.summary, "ok");
        assert!(board.get_subagent("sub_done").await.is_none());
        assert_eq!(board.active_subagent_count().await, 1);
        assert_eq!(board.list_finished_subagents().await.len(), 1);

        for i in 0..(MAX_FINISHED_SUBAGENTS + 5) {
            let id = format!("sub_x_{i}");
            board.register_subagent(id.as_str(), "worker", "t", None).await;
            board.update_subagent_status(&id, "completed", None).await;
            board
                .retire_subagent(&id)
                .await
                .expect("terminal handles retire");
        }
        let record = board.list_finished_subagents().await;
        assert_eq!(record.len(), MAX_FINISHED_SUBAGENTS);
        assert_eq!(
            record.last().unwrap().id,
            format!("sub_x_{}", MAX_FINISHED_SUBAGENTS + 4),
            "the oldest records are dropped first"
        );
    }

    /// The terminal counter is what the waits compare, and it must survive the
    /// retirement of the handle it counted.
    #[tokio::test]
    async fn a_terminal_transition_stays_counted_after_the_handle_is_retired() {
        let board = SwarmBoard::new();
        board.register_subagent("sub_1", "worker", "t", None).await;
        assert_eq!(board.inner.finished_total.load(Ordering::SeqCst), 0);

        board.update_subagent_status("sub_1", "completed", None).await;
        board.retire_subagent("sub_1").await;
        assert_eq!(board.inner.finished_total.load(Ordering::SeqCst), 1);

        // A later cancel of a finished handle changes nothing, so a wait that
        // compares counts cannot see a phantom second finish.
        board.register_subagent("sub_2", "worker", "t", None).await;
        board.update_subagent_status("sub_2", "failed", None).await;
        board.cancel_subagent("sub_2").await;
        assert_eq!(board.inner.finished_total.load(Ordering::SeqCst), 2);
        board.retire_subagent("sub_2").await;
        assert_eq!(board.inner.finished_total.load(Ordering::SeqCst), 2);
    }

    // ------------------------------------------------------------------
    // Task board
    // ------------------------------------------------------------------

    fn task_draft(id: &str, title: &str, files: &[&str]) -> TaskDraft {
        TaskDraft {
            id: Some(id.to_string()),
            title: title.to_string(),
            deliverable: format!("{} exists", title),
            contract: format!("{} is checked", title),
            constraints: vec![],
            owned_files: files.iter().map(|f| f.to_string()).collect(),
            depends_on: vec![],
            created_by: "coordinator".to_string(),
        }
    }

    fn done_result(files: &[&str]) -> TaskResult {
        TaskResult {
            status: "done".to_string(),
            files_changed: files.iter().map(|f| f.to_string()).collect(),
            tests_run: vec!["cargo test --lib".to_string()],
            blockers: vec![],
            acceptance_notes: "contract checked: the suite passes".to_string(),
        }
    }

    #[tokio::test]
    async fn task_creation_refuses_empty_fields_and_duplicate_ownership() {
        let board = SwarmBoard::new();

        let mut no_files = task_draft("T0", "Empty", &[]);
        no_files.owned_files = vec![];
        assert!(board
            .create_task(no_files)
            .await
            .unwrap_err()
            .contains("owned file"));

        let mut no_contract = task_draft("T0", "No contract", &["src/a.rs"]);
        no_contract.contract = "   ".to_string();
        assert!(board
            .create_task(no_contract)
            .await
            .unwrap_err()
            .contains("contract"));

        let mut no_deliverable = task_draft("T0", "Nothing", &["src/a.rs"]);
        no_deliverable.deliverable = String::new();
        assert!(board
            .create_task(no_deliverable)
            .await
            .unwrap_err()
            .contains("deliverable"));

        board
            .create_task(task_draft("T1", "Parser", &["src/parser.rs"]))
            .await
            .unwrap();
        assert!(board
            .create_task(task_draft("T1", "Parser again", &["src/other.rs"]))
            .await
            .unwrap_err()
            .contains("already exists"));

        // The same file spelled with a Windows separator is the same claim.
        let err = board
            .create_task(task_draft("T2", "Parser twice", &["src\\parser.rs"]))
            .await
            .unwrap_err();
        assert!(err.contains("T1") && err.contains("T2"), "names both tasks: {err}");

        // A directory claim owns everything under it.
        board
            .create_task(task_draft("T3", "Engine", &["src/engine"]))
            .await
            .unwrap();
        let err = board
            .create_task(task_draft("T4", "Swarm", &["src/engine/swarm.rs"]))
            .await
            .unwrap_err();
        assert!(err.contains("T3") && err.contains("T4"), "{err}");
    }

    #[tokio::test]
    async fn claiming_an_overlapping_task_is_refused_and_names_both() {
        let board = SwarmBoard::new();
        board
            .register_subagent("sub_verifier", "verifier", "check", None)
            .await;
        board
            .create_task(task_draft("T1", "First", &["src/shared.rs"]))
            .await
            .unwrap();
        board.claim_task("T1", "sub_a").await.unwrap();

        // An active task's files are still owned, so an overlapping task can
        // be created - and then cannot be claimed.
        board
            .create_task(task_draft("T2", "Second", &["src/shared.rs"]))
            .await
            .unwrap();
        let err = board.claim_task("T2", "sub_b").await.unwrap_err();
        assert!(err.contains("T1") && err.contains("T2"), "{err}");
        assert!(err.contains("sub_a"), "names the owner: {err}");

        // Finishing T1 releases the files.
        board
            .update_task(
                "T1",
                "sub_a",
                false,
                TaskUpdate {
                    status: Some("done".to_string()),
                    result: Some(done_result(&["src/shared.rs"])),
                    verified_by: Some("sub_verifier".to_string()),
                    blocked_reason: None,
                },
            )
            .await
            .unwrap();
        let claimed = board.claim_task("T2", "sub_b").await.unwrap();
        assert_eq!(claimed.claimed_by.as_deref(), Some("sub_b"));
    }

    #[tokio::test]
    async fn update_task_enforces_owner_and_validates_the_result_contract() {
        let board = SwarmBoard::new();
        board
            .register_subagent("sub_verifier", "verifier", "check", None)
            .await;
        board
            .create_task(task_draft("T1", "Work", &["src/a.rs"]))
            .await
            .unwrap();
        board.claim_task("T1", "sub_a").await.unwrap();

        let err = board
            .update_task(
                "T1",
                "sub_other",
                false,
                TaskUpdate {
                    status: Some("review".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(err.contains("sub_a"), "{err}");

        // A result without acceptance notes is not a result.
        let mut bad = done_result(&["src/a.rs"]);
        bad.acceptance_notes = "  ".to_string();
        let err = board
            .update_task(
                "T1",
                "sub_a",
                false,
                TaskUpdate {
                    result: Some(bad),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(err.contains("acceptance_notes"), "{err}");

        // A blocked result must name a blocker.
        let blocked = TaskResult {
            status: "blocked".to_string(),
            acceptance_notes: "waiting for the parser".to_string(),
            ..Default::default()
        };
        assert!(board
            .update_task(
                "T1",
                "sub_a",
                false,
                TaskUpdate {
                    result: Some(blocked),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err()
            .contains("blocker"));

        // Done without verification is refused, even with a valid result.
        let err = board
            .update_task(
                "T1",
                "sub_a",
                false,
                TaskUpdate {
                    result: Some(done_result(&["src/a.rs"])),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(err.contains("verified_by"), "{err}");

        let done = board
            .update_task(
                "T1",
                "sub_a",
                false,
                TaskUpdate {
                    result: Some(done_result(&["src/a.rs"])),
                    verified_by: Some("sub_verifier".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(done.status, "done");
        assert_eq!(done.verified_by.as_deref(), Some("sub_verifier"));

        // The orchestrator can update any task, not only its own.
        board
            .create_task(task_draft("T2", "Next", &["src/b.rs"]))
            .await
            .unwrap();
        board.claim_task("T2", "sub_b").await.unwrap();
        let reviewed = board
            .update_task(
                "T2",
                "coordinator",
                true,
                TaskUpdate {
                    status: Some("review".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(reviewed.status, "review");
    }

    #[tokio::test]
    async fn claim_refuses_a_task_whose_dependency_is_not_done() {
        let board = SwarmBoard::new();
        board
            .register_subagent("sub_verifier", "verifier", "check", None)
            .await;
        board
            .create_task(task_draft("T1", "Base", &["src/a.rs"]))
            .await
            .unwrap();
        let mut on_top = task_draft("T2", "On top", &["src/b.rs"]);
        on_top.depends_on = vec!["T1".to_string()];
        board.create_task(on_top).await.unwrap();

        let err = board.claim_task("T2", "sub_b").await.unwrap_err();
        assert!(err.contains("T1"), "{err}");

        board.claim_task("T1", "sub_a").await.unwrap();
        board
            .update_task(
                "T1",
                "sub_a",
                false,
                TaskUpdate {
                    status: Some("done".to_string()),
                    result: Some(done_result(&["src/a.rs"])),
                    verified_by: Some("sub_verifier".to_string()),
                    blocked_reason: None,
                },
            )
            .await
            .unwrap();
        board.claim_task("T2", "sub_b").await.unwrap();
    }

    #[tokio::test]
    async fn the_digest_names_every_task_and_its_blocked_reason() {
        let board = SwarmBoard::new();
        assert_eq!(format_task_digest(&board.list_tasks().await), "Task board is empty.");

        board.register_subagent("sub_a", "helper", "t", None).await;
        board
            .create_task(task_draft("T1", "Parser", &["src/a.rs"]))
            .await
            .unwrap();
        board
            .create_task(task_draft("T2", "Board", &["src/b.rs"]))
            .await
            .unwrap();
        board.claim_task("T2", "sub_b").await.unwrap();
        board
            .request_help("T2", "sub_b", false, "sub_a", "needs the parser change")
            .await
            .unwrap();

        let digest = format_task_digest(&board.list_tasks().await);
        assert!(digest.contains("0/2 done"), "{digest}");
        assert!(digest.contains("T1") && digest.contains("[open]"), "{digest}");
        assert!(digest.contains("T2") && digest.contains("[blocked]"), "{digest}");
        assert!(digest.contains("owner: sub_b"), "{digest}");
        assert!(digest.contains("needs the parser change"), "{digest}");
        assert!(digest.contains("waiting on @sub_a"), "{digest}");
    }

    #[tokio::test]
    async fn request_help_blocks_the_task_and_wakes_the_target() {
        let board = SwarmBoard::new();
        board.register_subagent("sub_b", "helper", "t", None).await;
        board
            .create_task(task_draft("T1", "Work", &["src/a.rs"]))
            .await
            .unwrap();
        board.claim_task("T1", "sub_a").await.unwrap();

        let waiter_board = board.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let waiter = tokio::spawn(async move {
            let msgs = waiter_board.wait_for_mention("sub_b", 0).await;
            let _ = tx.send(msgs);
        });

        let (task, msg) = board
            .request_help("T1", "sub_a", false, "sub_b", "need B's change first")
            .await
            .unwrap();
        assert_eq!(task.status, "blocked");
        assert_eq!(msg.target.as_deref(), Some("sub_b"));

        let delivered = tokio::time::timeout(std::time::Duration::from_secs(5), rx)
            .await
            .expect("the target's wait wakes on the help request")
            .unwrap();
        assert!(delivered.iter().any(|m| m.content.contains("need B's change first")));
        waiter.await.unwrap();
    }

    #[tokio::test]
    async fn spawn_ownership_check_refuses_files_of_an_active_task() {
        let board = SwarmBoard::new();
        board
            .create_task(task_draft("T1", "Parser", &["src/parser.rs"]))
            .await
            .unwrap();
        // An open task does not block the spawn that is about to claim it.
        board
            .check_file_ownership(&["src/parser.rs".to_string()])
            .await
            .unwrap();

        board.claim_task("T1", "sub_a").await.unwrap();
        let err = board
            .check_file_ownership(&["src/parser.rs".to_string()])
            .await
            .unwrap_err();
        assert!(err.contains("T1") && err.contains("sub_a"), "{err}");

        // Disjoint files are still free.
        board
            .check_file_ownership(&["src/other.rs".to_string()])
            .await
            .unwrap();
    }

    /// F1: a claim is enforced where writes actually pass, not only at spawn.
    #[tokio::test]
    async fn write_ownership_refuses_another_workers_active_claim() {
        let board = SwarmBoard::new();
        board
            .register_subagent("sub_verifier", "verifier", "check", None)
            .await;
        board
            .create_task(task_draft("T1", "Parser", &["src/parser.rs"]))
            .await
            .unwrap();
        board.claim_task("T1", "sub_a").await.unwrap();

        // The owner writes its own claim...
        board
            .check_write_ownership("sub_a", &["src/parser.rs".to_string()])
            .await
            .unwrap();
        // ...another worker may not.
        let err = board
            .check_write_ownership("sub_b", &["src/parser.rs".to_string()])
            .await
            .unwrap_err();
        assert!(err.contains("T1") && err.contains("sub_a"), "{err}");
        // Disjoint paths are free.
        board
            .check_write_ownership("sub_b", &["src/other.rs".to_string()])
            .await
            .unwrap();

        // Finishing the task releases the path for everyone.
        board
            .update_task(
                "T1",
                "sub_a",
                false,
                TaskUpdate {
                    status: Some("done".to_string()),
                    result: Some(done_result(&["src/parser.rs"])),
                    verified_by: Some("sub_verifier".to_string()),
                    blocked_reason: None,
                },
            )
            .await
            .unwrap();
        board
            .check_write_ownership("sub_b", &["src/parser.rs".to_string()])
            .await
            .unwrap();
    }

    /// F2: the done-gate reads the STORED result too, not only one supplied
    /// by the same call.
    #[tokio::test]
    async fn done_cannot_close_over_a_stale_stored_result() {
        let board = SwarmBoard::new();
        board
            .register_subagent("sub_verifier", "verifier", "check", None)
            .await;
        board
            .create_task(task_draft("T1", "Work", &["src/a.rs"]))
            .await
            .unwrap();
        board.claim_task("T1", "sub_a").await.unwrap();
        board
            .update_task(
                "T1",
                "sub_a",
                false,
                TaskUpdate {
                    result: Some(TaskResult {
                        status: "blocked".to_string(),
                        blockers: vec!["the parser".to_string()],
                        acceptance_notes: "waiting for the parser".to_string(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(board.get_task("T1").await.unwrap().status, "blocked");

        // No new result in this call: the stored blocked result is what the
        // task would close with, so it is what the gate must check.
        let err = board
            .update_task(
                "T1",
                "sub_a",
                false,
                TaskUpdate {
                    status: Some("done".to_string()),
                    verified_by: Some("sub_verifier".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(err.contains("stored result") && err.contains("blocked"), "{err}");
        assert_eq!(board.get_task("T1").await.unwrap().status, "blocked");
    }

    /// F3: verified_by is a claim about independence, checked against the
    /// board instead of trusted as prose.
    #[tokio::test]
    async fn done_requires_an_independent_known_verifier() {
        let board = SwarmBoard::new();
        board
            .register_subagent("sub_verifier", "verifier", "check", None)
            .await;
        board
            .create_task(task_draft("T1", "Work", &["src/a.rs"]))
            .await
            .unwrap();
        board.claim_task("T1", "sub_a").await.unwrap();

        let done_update = |verifier: &str| TaskUpdate {
            status: Some("done".to_string()),
            result: Some(done_result(&["src/a.rs"])),
            verified_by: Some(verifier.to_string()),
            blocked_reason: None,
        };

        // The owner cannot verify itself.
        let err = board
            .update_task("T1", "sub_a", false, done_update("sub_a"))
            .await
            .unwrap_err();
        assert!(err.contains("owner") && err.contains("independent"), "{err}");

        // A name that is not a specialist or subagent is not a verifier.
        let err = board
            .update_task("T1", "sub_a", false, done_update("somebody_else"))
            .await
            .unwrap_err();
        assert!(err.contains("not a known specialist or subagent"), "{err}");
        assert_eq!(board.get_task("T1").await.unwrap().status, "claimed");

        // A specialist tag may verify.
        board
            .create_or_update_specialist(
                "qa".into(),
                "QA".into(),
                "checks contracts".into(),
                true,
            )
            .await;
        let done = board
            .update_task("T1", "sub_a", false, done_update("QA"))
            .await
            .unwrap();
        assert_eq!(done.status, "done");
        assert_eq!(done.verified_by.as_deref(), Some("QA"));
    }

    /// F4: a retiring or cancelled worker gives its claim back.
    #[tokio::test]
    async fn retiring_or_cancelling_a_worker_releases_its_claim() {
        let board = SwarmBoard::new();
        board
            .register_subagent("sub_dead", "worker", "t", None)
            .await;
        board
            .create_task(task_draft("T1", "Work", &["src/a.rs"]))
            .await
            .unwrap();
        board.claim_task("T1", "sub_dead").await.unwrap();
        board.update_subagent_status("sub_dead", "failed", None).await;
        board.retire_subagent("sub_dead").await.expect("retires");

        let task = board.get_task("T1").await.unwrap();
        assert_eq!(task.status, "open", "a dead worker's claim is reopened");
        assert!(task.claimed_by.is_none());
        board.claim_task("T1", "sub_next").await.expect("reclaimable");

        board
            .register_subagent("sub_cancel", "worker", "t", None)
            .await;
        board
            .create_task(task_draft("T2", "Other", &["src/b.rs"]))
            .await
            .unwrap();
        board.claim_task("T2", "sub_cancel").await.unwrap();
        assert!(board.cancel_subagent("sub_cancel").await);
        let task = board.get_task("T2").await.unwrap();
        assert_eq!(task.status, "open", "a cancelled worker's claim is reopened");
        assert!(task.claimed_by.is_none());
    }

    /// F4: a stale claim is reclaimable by the orchestrator, with a reason
    /// recorded on the board.
    #[tokio::test]
    async fn a_stale_claim_can_be_taken_over_with_a_recorded_reason() {
        let board = SwarmBoard::new();
        board
            .create_task(task_draft("T1", "Work", &["src/a.rs"]))
            .await
            .unwrap();
        board.claim_task("T1", "sub_dead").await.unwrap();

        // Fresh claim: even the orchestrator must wait for staleness.
        let err = board
            .claim_task_with_override("T1", "sub_new", true, Some("worker is gone"))
            .await
            .unwrap_err();
        assert!(err.contains("sub_dead"), "{err}");

        {
            let mut lock = board.inner.tasks.write().await;
            lock[0].updated_at =
                (chrono::Local::now() - chrono::Duration::seconds(STALE_CLAIM_SECS + 60))
                    .to_rfc3339();
        }

        // A worker cannot take over another worker's claim...
        assert!(board
            .claim_task_with_override("T1", "sub_new", false, Some("because"))
            .await
            .is_err());
        // ...the orchestrator can, and the reason is on the board.
        let task = board
            .claim_task_with_override("T1", "sub_new", true, Some("worker is gone"))
            .await
            .unwrap();
        assert_eq!(task.claimed_by.as_deref(), Some("sub_new"));
        let msgs = board.all_messages().await;
        assert!(
            msgs.iter().any(|m| m.content.contains("stale")
                && m.content.contains("sub_dead")
                && m.content.contains("worker is gone")),
            "the takeover reason is recorded: {msgs:?}"
        );
    }

    /// F5: terminal tasks can be deleted, and a full board reclaims the
    /// oldest done task instead of refusing forever.
    #[tokio::test]
    async fn delete_task_removes_terminal_history_and_a_full_board_evicts_it() {
        let board = SwarmBoard::new();
        board
            .register_subagent("sub_verifier", "verifier", "check", None)
            .await;
        board
            .create_task(task_draft("T1", "Work", &["src/a.rs"]))
            .await
            .unwrap();
        board.claim_task("T1", "sub_a").await.unwrap();

        // Only the orchestrator deletes, and only terminal tasks.
        assert!(board.delete_task("T1", false).await.is_err());
        assert!(board.delete_task("T1", true).await.is_err());
        board
            .update_task(
                "T1",
                "sub_a",
                false,
                TaskUpdate {
                    status: Some("done".to_string()),
                    result: Some(done_result(&["src/a.rs"])),
                    verified_by: Some("sub_verifier".to_string()),
                    blocked_reason: None,
                },
            )
            .await
            .unwrap();
        let removed = board.delete_task("T1", true).await.unwrap();
        assert_eq!(removed.id, "T1");
        assert!(board.get_task("T1").await.is_none());

        // Fill the board to the cap, then make the oldest task done.
        for i in 0..MAX_TASKS {
            let file = format!("src/f{}.rs", i);
            board
                .create_task(task_draft(
                    &format!("F{}", i),
                    "Filler",
                    &[file.as_str()],
                ))
                .await
                .unwrap();
        }
        assert_eq!(board.list_tasks().await.len(), MAX_TASKS);
        board
            .update_task(
                "F0",
                "coordinator",
                true,
                TaskUpdate {
                    status: Some("done".to_string()),
                    result: Some(done_result(&["src/f0.rs"])),
                    verified_by: Some("sub_verifier".to_string()),
                    blocked_reason: None,
                },
            )
            .await
            .unwrap();

        board
            .create_task(task_draft("F_next", "Next", &["src/next.rs"]))
            .await
            .expect("a full board with terminal history is not a wall");
        assert!(
            board.get_task("F0").await.is_none(),
            "the oldest done task is reclaimed"
        );
        assert!(board.get_task("F_next").await.is_some());
        assert_eq!(board.list_tasks().await.len(), MAX_TASKS);
    }

    /// F6: help is never parked on an inbox nobody reads.
    #[tokio::test]
    async fn request_help_to_a_dead_peer_does_not_park_the_task() {
        let board = SwarmBoard::new();
        board
            .create_task(task_draft("T1", "Work", &["src/a.rs"]))
            .await
            .unwrap();
        board.claim_task("T1", "sub_a").await.unwrap();

        let (task, msg) = board
            .request_help("T1", "sub_a", false, "sub_gone", "check this")
            .await
            .unwrap();
        assert_eq!(task.status, "claimed", "a dead peer does not block the task");
        assert!(task.blocked_reason.is_none());
        assert_eq!(
            msg.target.as_deref(),
            Some("coordinator"),
            "the report goes where it is read"
        );
        assert!(msg.content.contains("not live"), "{}", msg.content);

        // It was blocked on a peer that then retired: a new request to a gone
        // peer unblocks it instead of leaving it parked.
        board.register_subagent("sub_live", "helper", "t", None).await;
        let (task, _) = board
            .request_help("T1", "sub_a", false, "sub_live", "please")
            .await
            .unwrap();
        assert_eq!(task.status, "blocked");
        board
            .update_subagent_status("sub_live", "completed", None)
            .await;
        board.retire_subagent("sub_live").await.expect("retires");
        let (task, _) = board
            .request_help("T1", "sub_a", false, "sub_gone", "anyone?")
            .await
            .unwrap();
        assert_eq!(task.status, "claimed", "a gone peer unblocks the task");
        assert!(task.blocked_reason.is_none());
    }

    /// F6: the stored reason and the posted message are bounded.
    #[tokio::test]
    async fn a_help_reason_is_bounded_on_the_task_and_the_message() {
        let board = SwarmBoard::new();
        board.register_subagent("sub_b", "helper", "t", None).await;
        board
            .create_task(task_draft("T1", "Work", &["src/a.rs"]))
            .await
            .unwrap();
        board.claim_task("T1", "sub_a").await.unwrap();

        let long = "x".repeat(5000);
        let (task, msg) = board
            .request_help("T1", "sub_a", false, "sub_b", &long)
            .await
            .unwrap();
        let reason = task.blocked_reason.expect("blocked reason");
        assert!(
            reason.chars().count() <= MAX_HELP_REASON_CHARS,
            "stored reason is {} chars",
            reason.chars().count()
        );
        assert!(
            msg.content.chars().count() <= MAX_HELP_REASON_CHARS + 64,
            "message is {} chars",
            msg.content.chars().count()
        );
    }

    /// F7: the digest is a view of live work, not a dump of history.
    #[tokio::test]
    async fn the_digest_counts_terminal_tasks_instead_of_listing_them() {
        let board = SwarmBoard::new();
        board
            .register_subagent("sub_verifier", "verifier", "check", None)
            .await;
        board
            .create_task(task_draft("T_done", "Done one", &["src/a.rs"]))
            .await
            .unwrap();
        board
            .update_task(
                "T_done",
                "coordinator",
                true,
                TaskUpdate {
                    status: Some("done".to_string()),
                    result: Some(done_result(&["src/a.rs"])),
                    verified_by: Some("sub_verifier".to_string()),
                    blocked_reason: None,
                },
            )
            .await
            .unwrap();
        board
            .create_task(task_draft("T_open", "Open one", &["src/b.rs"]))
            .await
            .unwrap();

        let digest = format_task_digest(&board.list_tasks().await);
        assert!(digest.contains("1/2 done"), "{digest}");
        assert!(digest.contains("T_open"), "{digest}");
        assert!(
            !digest.contains("T_done"),
            "terminal tasks are counts, not lines: {digest}"
        );

        // Bounded: more non-terminal tasks than lines become a pointer.
        for i in 0..(MAX_DIGEST_TASK_LINES + 5) {
            let file = format!("src/m{}.rs", i);
            board
                .create_task(task_draft(
                    &format!("M{}", i),
                    "More",
                    &[file.as_str()],
                ))
                .await
                .unwrap();
        }
        let digest = format_task_digest(&board.list_tasks().await);
        assert!(digest.contains("more non-terminal task(s)"), "{digest}");
        assert!(digest.lines().count() <= MAX_DIGEST_TASK_LINES + 2, "bounded lines");
    }

    /// F8: absolute and relative spellings of one path are one claim.
    #[test]
    fn an_absolute_claim_is_normalized_against_the_workspace_root() {
        let root = std::env::temp_dir().join(format!("harness_claim_{}", std::process::id()));
        let absolute = root.join("src").join("a.rs");
        assert_eq!(
            normalize_task_path_against_roots(&[root.clone()], &absolute.to_string_lossy()),
            "src/a.rs"
        );
        assert_eq!(
            normalize_task_path_against_roots(&[root.clone()], "src/a.rs"),
            "src/a.rs"
        );
        // Both spellings are offered to an ownership check, so a claim
        // written either way meets this write.
        let candidates = task_path_candidates(&[root.clone()], &absolute.to_string_lossy());
        assert!(candidates.iter().any(|c| c == "src/a.rs"), "{candidates:?}");
        assert!(
            candidates
                .iter()
                .any(|c| c == &normalize_task_path(&absolute.to_string_lossy())),
            "{candidates:?}"
        );
        // A path outside the root keeps its spelling instead of being
        // mis-stripped into a claim it never made.
        let outside = std::env::temp_dir().join("elsewhere").join("b.rs");
        assert_eq!(
            normalize_task_path_against_roots(&[root], &outside.to_string_lossy()),
            normalize_task_path(&outside.to_string_lossy())
        );
    }

    /// F9: a dependency that does not exist is refused while it is still a
    /// typo, not left to lock the task forever.
    #[tokio::test]
    async fn create_refuses_an_unknown_dependency() {
        let board = SwarmBoard::new();
        let mut draft = task_draft("T2", "On top", &["src/b.rs"]);
        draft.depends_on = vec!["T_missing".to_string()];
        let err = board.create_task(draft).await.unwrap_err();
        assert!(err.contains("T_missing"), "{err}");
        assert!(board.get_task("T2").await.is_none());

        // A dependency created first is accepted.
        board
            .create_task(task_draft("T1", "Base", &["src/a.rs"]))
            .await
            .unwrap();
        let mut draft = task_draft("T3", "On top", &["src/c.rs"]);
        draft.depends_on = vec!["T1".to_string()];
        board.create_task(draft).await.unwrap();
    }

    /// The recorded log keeps a tool call whole - args on the way in,
    /// output on the way out - which is exactly what the digest threw away.
    #[tokio::test]
    async fn a_subagent_event_log_records_tool_args_and_output() {
        let board = SwarmBoard::new();
        board.register_subagent("sub_log", "worker", "t", None).await;
        board
            .record_subagent_event(
                "sub_log",
                HarnessEvent::UserMessage {
                    turn_id: 0,
                    content: "summarize the repo".into(),
                    attachments: Vec::new(),
                    timestamp: "2026-12-15T00:00:00+01:00".into(),
                },
            )
            .await;
        board
            .record_subagent_event(
                "sub_log",
                HarnessEvent::ToolCallStarted {
                    call_id: "c1".into(),
                    tool: "bash".into(),
                    args: serde_json::json!({ "command": "echo hi" }),
                },
            )
            .await;
        board
            .record_subagent_event(
                "sub_log",
                HarnessEvent::ToolCallFinished {
                    call_id: "c1".into(),
                    tool: "bash".into(),
                    success: true,
                    output: "hi\n".into(),
                    duration_ms: 12,
                    truncated: false,
                },
            )
            .await;

        let (events, truncated) = board.subagent_events("sub_log").await;
        assert!(!truncated);
        assert_eq!(events.len(), 3);
        match &events[1] {
            HarnessEvent::ToolCallStarted { args, .. } => {
                assert_eq!(args["command"], "echo hi");
            }
            other => panic!("expected ToolCallStarted, got {other:?}"),
        }
        match &events[2] {
            HarnessEvent::ToolCallFinished { output, .. } => assert_eq!(output, "hi\n"),
            other => panic!("expected ToolCallFinished, got {other:?}"),
        }

        // Unknown ids record nowhere and read back empty, never an error.
        board
            .record_subagent_event(
                "sub_nope",
                HarnessEvent::ThoughtDelta { delta: "x".into() },
            )
            .await;
        let (events, truncated) = board.subagent_events("sub_nope").await;
        assert!(events.is_empty() && !truncated);
    }

    /// Past the count cap the oldest events drop and the log says so; the
    /// newest survive in order.
    #[tokio::test]
    async fn a_subagent_event_log_drops_oldest_past_the_count_cap() {
        let board = SwarmBoard::new();
        board.register_subagent("sub_cap", "worker", "t", None).await;
        for i in 0..(MAX_SUBAGENT_EVENTS + 5) {
            board
                .record_subagent_event(
                    "sub_cap",
                    HarnessEvent::ThoughtDelta {
                        delta: format!("d{i}"),
                    },
                )
                .await;
        }
        let (events, truncated) = board.subagent_events("sub_cap").await;
        assert!(truncated, "dropping must be reported, not silent");
        assert_eq!(events.len(), MAX_SUBAGENT_EVENTS);
        match &events[0] {
            HarnessEvent::ThoughtDelta { delta } => assert_eq!(delta, "d5"),
            other => panic!("expected ThoughtDelta, got {other:?}"),
        }
    }

    /// The byte cap binds the same way: many large events cannot push the
    /// log past it, and one event bigger than the cap is skipped whole
    /// (flagged) instead of evicting every smaller event for it.
    #[tokio::test]
    async fn a_subagent_event_log_drops_oldest_past_the_byte_cap() {
        let board = SwarmBoard::new();
        board.register_subagent("sub_bytes", "worker", "t", None).await;
        let chunk = "x".repeat(100 * 1024);
        for _ in 0..50 {
            board
                .record_subagent_event(
                    "sub_bytes",
                    HarnessEvent::MessageDelta {
                        delta: chunk.clone(),
                    },
                )
                .await;
        }
        let (events, truncated) = board.subagent_events("sub_bytes").await;
        assert!(truncated);
        assert!(!events.is_empty() && events.len() < 50);
        let bytes: usize = events
            .iter()
            .map(|e| serde_json::to_string(e).unwrap().len())
            .sum();
        assert!(bytes <= MAX_SUBAGENT_EVENT_BYTES, "{bytes}");

        board
            .record_subagent_event(
                "sub_bytes",
                HarnessEvent::MessageDelta {
                    delta: "y".repeat(MAX_SUBAGENT_EVENT_BYTES + 1),
                },
            )
            .await;
        let (after, truncated) = board.subagent_events("sub_bytes").await;
        assert!(truncated);
        assert_eq!(after.len(), events.len(), "the oversize event stored nothing");
    }

    /// Retirement moves the handle out of the live map, not its log: a
    /// finished worker's transcript stays readable with its record.
    #[tokio::test]
    async fn a_retired_subagents_event_log_survives_retirement() {
        let board = SwarmBoard::new();
        board.register_subagent("sub_done", "worker", "t", None).await;
        board
            .record_subagent_event(
                "sub_done",
                HarnessEvent::MessageDelta {
                    delta: "final answer".into(),
                },
            )
            .await;
        board
            .update_subagent_status("sub_done", "completed", None)
            .await;
        board.retire_subagent("sub_done").await.expect("retires");

        assert!(board.get_subagent("sub_done").await.is_none());
        let (events, truncated) = board.subagent_events("sub_done").await;
        assert!(!truncated);
        assert_eq!(events.len(), 1);
    }
}
