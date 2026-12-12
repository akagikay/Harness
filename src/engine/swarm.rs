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

#[derive(Clone)]
pub struct SubagentHandle {
    pub info: SubagentInfo,
    pub cancel_notify: Arc<Notify>,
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
    artifacts: RwLock<Vec<ArtifactRecord>>,
    jobs: RwLock<Vec<JobTag>>,
    specialists: RwLock<Vec<SpecialistTag>>,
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

/// A subagent is "active" while its run is live (the same two states
/// `active_subagent_count` counts).
fn is_active_status(status: &str) -> bool {
    matches!(status, "running" | "waiting")
}

fn normalize_job_status(status: &str) -> Option<&'static str> {
    match status.trim().to_ascii_lowercase().as_str() {
        "open" | "todo" | "pending" => Some("open"),
        "in_progress" | "in-progress" | "active" | "running" => Some("in_progress"),
        "done" | "completed" | "closed" => Some("done"),
        _ => None,
    }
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
                artifacts: RwLock::new(Vec::new()),
                jobs: RwLock::new(Vec::new()),
                specialists: RwLock::new(Vec::new()),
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
        lock.push(job.clone());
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
        lock.push(spec.clone());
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
        let info = {
            let mut lock = self.inner.subagents.write().await;
            match lock.get(id).map(|h| is_active_status(&h.info.status)) {
                Some(false) => lock.remove(id).map(|h| h.info),
                _ => None,
            }
        }?;
        let mut record = self.inner.finished_subagents.write().await;
        if record.len() >= MAX_FINISHED_SUBAGENTS {
            record.pop_front();
        }
        record.push_back(info.clone());
        Some(info)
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
            true
        } else {
            false
        }
    }

    /// Cancel every active subagent on this board.
    pub async fn cancel_all_subagents(&self) {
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
        drop(lock);
        self.inner.state_seq.fetch_add(1, Ordering::SeqCst);
        self.inner.notify.notify_waiters();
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
}
