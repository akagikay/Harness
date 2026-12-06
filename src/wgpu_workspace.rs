//! Native wgpu Harness Workspace window — Antigravity-style desktop client.
//!
//! Talks exclusively to the Harness loopback HTTP/SSE API (`/api/sessions`,
//! `/api/sessions/:id/history`, `/api/sessions/:id/events`, `/api/sessions/:id/message`,
//! `/api/sessions/:id/stop`, `/api/sessions/:id/continue`, `/api/sessions/:id/compact`,
//! `/api/goal`, `/api/config`, `/api/permissions/:id/decision`) on its own
//! dedicated background runtime thread, waking the winit event loop immediately
//! on every streamed event chunk.
//!
//! Renders through the same CPU RGBA + `glyphon` cosmic-text [`Painter`] and
//! [`SurfaceState`] blitter used by the Admin Console so both native windows
//! share one hardened wgpu 24 presentation pipeline.

use std::collections::HashSet;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use futures_util::StreamExt;
use serde::Deserialize;
use winit::event::{Modifiers, MouseScrollDelta};
use winit::event_loop::EventLoopProxy;
use winit::keyboard::NamedKey;

use crate::engine::events::HarnessEvent;
use crate::tray::{Painter, Rect, TextDraw, TrayCommand, CONSOLE_ADVANCE, CONSOLE_LINE_HEIGHT};

pub const WORKSPACE_TITLE: &str = "Harness Workspace (wgpu)";
pub const WORKSPACE_WIDTH: f32 = 1120.0;
pub const WORKSPACE_HEIGHT: f32 = 720.0;

const HEADER_H: f32 = 38.0;
const GOAL_BAR_H: f32 = 26.0;
const SIDEBAR_W: f32 = 232.0;
const COMPOSER_H: f32 = 88.0;
const SCROLLBAR_W: f32 = 10.0;
const LINE_H: f32 = CONSOLE_LINE_HEIGHT;

const BG_CANVAS: [u8; 3] = [0x0d, 0x0f, 0x16];
const BG_SIDEBAR: [u8; 3] = [0x10, 0x13, 0x1d];
const BG_HEADER: [u8; 3] = [0x13, 0x17, 0x24];
const BG_COMPOSER: [u8; 3] = [0x14, 0x18, 0x25];
const BG_USER_CARD: [u8; 3] = [0x1b, 0x24, 0x36];
const BG_GROUP_CARD: [u8; 3] = [0x13, 0x18, 0x24];
const BG_GROUP_OPEN: [u8; 3] = [0x17, 0x1d, 0x2c];
const BG_TOOL_ROW: [u8; 3] = [0x0f, 0x13, 0x1c];
const BG_PERM_CARD: [u8; 3] = [0x24, 0x1b, 0x14];
const BG_BTN: [u8; 3] = [0x22, 0x29, 0x3a];
const BG_BTN_HOVER: [u8; 3] = [0x2f, 0x38, 0x4e];
const BG_GOAL_BAR: [u8; 3] = [0x10, 0x21, 0x1d];

const ACCENT_MINT: [u8; 3] = [0x5f, 0xc2, 0xae];
const ACCENT_BLUE: [u8; 3] = [0x60, 0xa5, 0xfa];
const ACCENT_AMBER: [u8; 3] = [0xf5, 0x9e, 0x0b];
const ACCENT_RED: [u8; 3] = [0xf8, 0x71, 0x71];
const ACCENT_GREEN: [u8; 3] = [0x34, 0xd3, 0x99];
const TEXT_PRIMARY: [u8; 3] = [0xea, 0xee, 0xf6];
const TEXT_SECONDARY: [u8; 3] = [0xa1, 0xab, 0xbd];
const TEXT_MUTED: [u8; 3] = [0x6d, 0x75, 0x88];
const TEXT_DARK: [u8; 3] = [0x0a, 0x0c, 0x12];
const BORDER_SUBTLE: [u8; 3] = [0x25, 0x2c, 0x3d];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerbosityMode {
    Compact,
    Balanced,
    Verbose,
}

impl VerbosityMode {
    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "balanced" => Self::Balanced,
            "verbose" => Self::Verbose,
            _ => Self::Compact,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Balanced => "balanced",
            Self::Verbose => "verbose",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Balanced => "Balanced",
            Self::Verbose => "Verbose",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Compact => Self::Balanced,
            Self::Balanced => Self::Verbose,
            Self::Verbose => Self::Compact,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsFocus {
    Composer,
    Sidebar,
    Stream,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsHit {
    SessionRow(usize),
    NewSession,
    CycleVerbosity,
    CompactContext,
    StopOrContinue,
    ClearGoal,
    ActivityGroup(usize),
    ToolRow { item_idx: usize, tool_idx: usize },
    PermApprove { perm_id: String, always: bool },
    PermDeny(String),
    ComposerBox,
    SendPrompt,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    #[serde(default)]
    pub task: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub reasoning_effort: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActivityTool {
    pub call_id: String,
    pub tool: String,
    pub arg_summary: String,
    pub success: Option<bool>,
    pub output_preview: String,
    pub duration_ms: u64,
    pub expanded: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TranscriptItem {
    User {
        turn_id: Option<usize>,
        text: String,
    },
    SystemBanner {
        turn_id: Option<usize>,
        label: String,
        args: String,
    },
    ActivityGroup {
        turn_id: Option<usize>,
        running: bool,
        expanded: bool,
        user_toggled: bool,
        reasoning: String,
        tools: Vec<ActivityTool>,
    },
    Assistant {
        turn_id: Option<usize>,
        text: String,
    },
    Permission {
        perm_id: String,
        tool: String,
        description: String,
        decided: Option<bool>,
    },
    Notice {
        is_error: bool,
        text: String,
    },
}

#[derive(Debug, Clone)]
pub enum WorkspaceCmd {
    LoadInitial,
    RefreshSessions,
    SelectSession(String),
    CreateAndSelect { initial_prompt: Option<String> },
    SendPrompt { session_id: String, content: String },
    StopSession(String),
    ContinueSession(String),
    CompactSession(String),
    ClearGoal,
    DecidePermission {
        perm_id: String,
        approved: bool,
        always_allow: bool,
    },
    SaveVerbosity(String),
}

#[derive(Debug, Clone)]
pub enum WorkspaceUpdate {
    Sessions(Vec<SessionInfo>),
    ConfigSnapshot {
        goal: String,
        model: String,
        reasoning_effort: String,
        verbosity: String,
    },
    GoalChanged(String),
    SessionOpened {
        session_id: String,
        history: Vec<HarnessEvent>,
    },
    StreamEvent {
        session_id: String,
        event: HarnessEvent,
    },
    StatusNote(String),
    ErrorNote(String),
}

/// Dedicated tokio-backed HTTP + SSE worker for the native wgpu workspace.
pub struct WorkspaceLink {
    cmd_tx: Sender<WorkspaceCmd>,
    upd_rx: Receiver<WorkspaceUpdate>,
}

impl WorkspaceLink {
    pub fn spawn(base_url: String, wake: EventLoopProxy<TrayCommand>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkspaceCmd>();
        let (upd_tx, upd_rx) = mpsc::channel::<WorkspaceUpdate>();

        std::thread::Builder::new()
            .name("harness-wgpu-link".to_string())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    let _ = upd_tx.send(WorkspaceUpdate::ErrorNote(
                        "Failed to start workspace async runtime".to_string(),
                    ));
                    return;
                };
                rt.block_on(run_worker(base_url, cmd_rx, upd_tx, wake));
            })
            .expect("spawn workspace link thread");

        Self { cmd_tx, upd_rx }
    }

    pub fn send(&self, cmd: WorkspaceCmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn drain(&self) -> Vec<WorkspaceUpdate> {
        let mut out = Vec::new();
        while let Ok(u) = self.upd_rx.try_recv() {
            out.push(u);
        }
        out
    }
}

async fn run_worker(
    base_url: String,
    cmd_rx: Receiver<WorkspaceCmd>,
    upd_tx: Sender<WorkspaceUpdate>,
    wake: EventLoopProxy<TrayCommand>,
) {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .pool_max_idle_per_host(4)
        .build()
        .unwrap_or_default();
    let base = base_url.trim_end_matches('/').to_string();

    // Forward blocking std::mpsc into tokio mpsc without busy waiting.
    let (async_tx, mut async_rx) = tokio::sync::mpsc::unbounded_channel::<WorkspaceCmd>();
    std::thread::spawn(move || {
        while let Ok(cmd) = cmd_rx.recv() {
            if async_tx.send(cmd).is_err() {
                break;
            }
        }
    });

    let mut sse_abort: Option<tokio::task::AbortHandle> = None;

    let emit = |upd: WorkspaceUpdate| {
        let _ = upd_tx.send(upd);
        let _ = wake.send_event(TrayCommand::Wake);
    };

    while let Some(cmd) = async_rx.recv().await {
        match cmd {
            WorkspaceCmd::LoadInitial => {
                fetch_config_and_goal(&client, &base, &emit).await;
                if let Some(first_id) = fetch_sessions_list(&client, &base, &emit).await {
                    attach_session(
                        &client,
                        &base,
                        &first_id,
                        &mut sse_abort,
                        upd_tx.clone(),
                        wake.clone(),
                    )
                    .await;
                }
            }
            WorkspaceCmd::RefreshSessions => {
                fetch_sessions_list(&client, &base, &emit).await;
                fetch_goal_only(&client, &base, &emit).await;
            }
            WorkspaceCmd::SelectSession(session_id) => {
                attach_session(
                    &client,
                    &base,
                    &session_id,
                    &mut sse_abort,
                    upd_tx.clone(),
                    wake.clone(),
                )
                .await;
            }
            WorkspaceCmd::CreateAndSelect { initial_prompt } => {
                let task_str = initial_prompt.clone().unwrap_or_default();
                let url = format!("{base}/api/sessions/create");
                match client
                    .post(&url)
                    .json(&serde_json::json!({ "task": task_str }))
                    .send()
                    .await
                {
                    Ok(resp) if resp.status().is_success() => {
                        if let Ok(val) = resp.json::<serde_json::Value>().await {
                            if let Some(id) = val.get("session_id").and_then(|v| v.as_str()) {
                                fetch_sessions_list(&client, &base, &emit).await;
                                attach_session(
                                    &client,
                                    &base,
                                    id,
                                    &mut sse_abort,
                                    upd_tx.clone(),
                                    wake.clone(),
                                )
                                .await;
                                if task_str.trim().starts_with("/goal") {
                                    fetch_goal_only(&client, &base, &emit).await;
                                }
                            }
                        }
                    }
                    Ok(resp) => {
                        let status = resp.status();
                        let txt = resp.text().await.unwrap_or_default();
                        emit(WorkspaceUpdate::ErrorNote(format!(
                            "Create session failed ({status}): {txt}"
                        )));
                    }
                    Err(e) => {
                        emit(WorkspaceUpdate::ErrorNote(format!(
                            "Create session error: {e}"
                        )));
                    }
                }
            }
            WorkspaceCmd::SendPrompt {
                session_id,
                content,
            } => {
                let url = format!("{base}/api/sessions/{session_id}/message");
                match client
                    .post(&url)
                    .json(&serde_json::json!({
                        "content": content,
                        "mode": "queue"
                    }))
                    .send()
                    .await
                {
                    Ok(resp) if resp.status().is_success() => {
                        if content.trim().starts_with("/goal") {
                            fetch_goal_only(&client, &base, &emit).await;
                        }
                        fetch_sessions_list(&client, &base, &emit).await;
                    }
                    Ok(resp) => {
                        let status = resp.status();
                        let txt = resp.text().await.unwrap_or_default();
                        emit(WorkspaceUpdate::ErrorNote(format!(
                            "Send failed ({status}): {txt}"
                        )));
                    }
                    Err(e) => {
                        emit(WorkspaceUpdate::ErrorNote(format!("Send error: {e}")));
                    }
                }
            }
            WorkspaceCmd::StopSession(session_id) => {
                let url = format!("{base}/api/sessions/{session_id}/stop");
                match client.post(&url).send().await {
                    Ok(_) => emit(WorkspaceUpdate::StatusNote("Stop requested".to_string())),
                    Err(e) => emit(WorkspaceUpdate::ErrorNote(format!("Stop error: {e}"))),
                }
            }
            WorkspaceCmd::ContinueSession(session_id) => {
                let url = format!("{base}/api/sessions/{session_id}/continue");
                match client.post(&url).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        emit(WorkspaceUpdate::StatusNote("Continuing turn...".to_string()));
                    }
                    Ok(resp) => {
                        let txt = resp.text().await.unwrap_or_default();
                        emit(WorkspaceUpdate::ErrorNote(format!("Continue failed: {txt}")));
                    }
                    Err(e) => emit(WorkspaceUpdate::ErrorNote(format!("Continue error: {e}"))),
                }
            }
            WorkspaceCmd::CompactSession(session_id) => {
                let url = format!("{base}/api/sessions/{session_id}/compact");
                match client.post(&url).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        emit(WorkspaceUpdate::StatusNote("Context compacted".to_string()));
                    }
                    Ok(resp) => {
                        let txt = resp.text().await.unwrap_or_default();
                        emit(WorkspaceUpdate::ErrorNote(format!("Compact failed: {txt}")));
                    }
                    Err(e) => emit(WorkspaceUpdate::ErrorNote(format!("Compact error: {e}"))),
                }
            }
            WorkspaceCmd::ClearGoal => {
                let url = format!("{base}/api/goal");
                match client
                    .post(&url)
                    .json(&serde_json::json!({ "goal": "" }))
                    .send()
                    .await
                {
                    Ok(resp) if resp.status().is_success() => {
                        emit(WorkspaceUpdate::GoalChanged(String::new()));
                        emit(WorkspaceUpdate::StatusNote("Standing goal cleared".to_string()));
                    }
                    Ok(resp) => {
                        let txt = resp.text().await.unwrap_or_default();
                        emit(WorkspaceUpdate::ErrorNote(format!("Clear goal failed: {txt}")));
                    }
                    Err(e) => emit(WorkspaceUpdate::ErrorNote(format!("Clear goal error: {e}"))),
                }
            }
            WorkspaceCmd::DecidePermission {
                perm_id,
                approved,
                always_allow,
            } => {
                let url = format!("{base}/api/permissions/{perm_id}/decision");
                match client
                    .post(&url)
                    .json(&serde_json::json!({
                        "approved": approved,
                        "always_allow": always_allow,
                    }))
                    .send()
                    .await
                {
                    Ok(resp) if resp.status().is_success() => {
                        emit(WorkspaceUpdate::StatusNote(if approved {
                            "Permission approved".to_string()
                        } else {
                            "Permission denied".to_string()
                        }));
                    }
                    Ok(resp) => {
                        let txt = resp.text().await.unwrap_or_default();
                        emit(WorkspaceUpdate::ErrorNote(format!(
                            "Permission decision failed: {txt}"
                        )));
                    }
                    Err(e) => emit(WorkspaceUpdate::ErrorNote(format!(
                        "Permission decision error: {e}"
                    ))),
                }
            }
            WorkspaceCmd::SaveVerbosity(v) => {
                let cfg_url = format!("{base}/api/config");
                if let Ok(resp) = client.get(&cfg_url).send().await {
                    if let Ok(mut cfg) = resp.json::<serde_json::Value>().await {
                        cfg["display_verbosity"] = serde_json::json!(v);
                        let _ = client.post(&cfg_url).json(&cfg).send().await;
                    }
                }
            }
        }
    }
}

async fn fetch_config_and_goal(
    client: &reqwest::Client,
    base: &str,
    emit: &impl Fn(WorkspaceUpdate),
) {
    if let Ok(resp) = client.get(format!("{base}/api/config")).send().await {
        if let Ok(cfg) = resp.json::<serde_json::Value>().await {
            let goal = cfg
                .get("goal")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let model = cfg
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("default")
                .to_string();
            let reasoning_effort = cfg
                .get("reasoning_effort")
                .and_then(|v| v.as_str())
                .unwrap_or("high")
                .to_string();
            let verbosity = cfg
                .get("display_verbosity")
                .and_then(|v| v.as_str())
                .unwrap_or("compact")
                .to_string();
            emit(WorkspaceUpdate::ConfigSnapshot {
                goal,
                model,
                reasoning_effort,
                verbosity,
            });
        }
    }
}

async fn fetch_goal_only(
    client: &reqwest::Client,
    base: &str,
    emit: &impl Fn(WorkspaceUpdate),
) {
    if let Ok(resp) = client.get(format!("{base}/api/goal")).send().await {
        if let Ok(val) = resp.json::<serde_json::Value>().await {
            let goal = val
                .get("goal")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            emit(WorkspaceUpdate::GoalChanged(goal));
        }
    }
}

async fn fetch_sessions_list(
    client: &reqwest::Client,
    base: &str,
    emit: &impl Fn(WorkspaceUpdate),
) -> Option<String> {
    match client.get(format!("{base}/api/sessions")).send().await {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(mut list) = resp.json::<Vec<SessionInfo>>().await {
                list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                let first = list.first().map(|s| s.id.clone());
                emit(WorkspaceUpdate::Sessions(list));
                return first;
            }
        }
        Ok(resp) => {
            emit(WorkspaceUpdate::ErrorNote(format!(
                "GET /api/sessions failed: HTTP {}",
                resp.status()
            )));
        }
        Err(e) => {
            emit(WorkspaceUpdate::ErrorNote(format!(
                "Cannot reach Harness server: {e}"
            )));
        }
    }
    None
}

async fn attach_session(
    client: &reqwest::Client,
    base: &str,
    session_id: &str,
    sse_abort: &mut Option<tokio::task::AbortHandle>,
    upd_tx: Sender<WorkspaceUpdate>,
    wake: EventLoopProxy<TrayCommand>,
) {
    if let Some(prev) = sse_abort.take() {
        prev.abort();
    }

    let hist_url = format!("{base}/api/sessions/{session_id}/history");
    let history = match client.get(&hist_url).send().await {
        Ok(resp) if resp.status().is_success() => {
            resp.json::<Vec<HarnessEvent>>().await.unwrap_or_default()
        }
        _ => Vec::new(),
    };
    let hist_count = history.len();
    let _ = upd_tx.send(WorkspaceUpdate::SessionOpened {
        session_id: session_id.to_string(),
        history,
    });
    let _ = wake.send_event(TrayCommand::Wake);

    let sse_url = format!("{base}/api/sessions/{session_id}/events");
    let client_cl = client.clone();
    let sid = session_id.to_string();
    let handle = tokio::spawn(async move {
        let Ok(resp) = client_cl.get(&sse_url).send().await else {
            return;
        };
        if !resp.status().is_success() {
            return;
        }
        let mut stream = resp.bytes_stream();
        let mut raw_buf: Vec<u8> = Vec::new();
        let mut skipped_replay = 0usize;

        while let Some(chunk_res) = stream.next().await {
            let Ok(chunk) = chunk_res else {
                break;
            };
            raw_buf.extend_from_slice(&chunk);
            while let Some(pos) = raw_buf.iter().position(|&b| b == b'\n') {
                let line_bytes: Vec<u8> = raw_buf.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line_bytes);
                let trimmed = line.trim();
                let Some(data) = trimmed.strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim_start();
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<serde_json::Value>(data) else {
                    continue;
                };
                let is_replay = val
                    .get("__replay")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let ev_val = if is_replay {
                    val.get("event").cloned().unwrap_or(val)
                } else {
                    val
                };
                if is_replay && skipped_replay < hist_count {
                    skipped_replay += 1;
                    continue;
                }
                if let Ok(event) = serde_json::from_value::<HarnessEvent>(ev_val) {
                    if upd_tx
                        .send(WorkspaceUpdate::StreamEvent {
                            session_id: sid.clone(),
                            event,
                        })
                        .is_err()
                    {
                        return;
                    }
                    let _ = wake.send_event(TrayCommand::Wake);
                }
            }
        }
    });
    *sse_abort = Some(handle.abort_handle());
}

/// Pure stateful UI model for the native wgpu Harness Workspace window.
pub struct WorkspaceApp {
    pub sessions: Vec<SessionInfo>,
    pub active_session_id: Option<String>,
    pub items: Vec<TranscriptItem>,
    pub verbosity: VerbosityMode,
    pub goal: String,
    pub model: String,
    pub reasoning_effort: String,
    pub ctx_tokens: usize,
    pub max_ctx_tokens: usize,
    pub prompt_tokens: usize,
    pub cached_tokens: usize,
    pub cache_hit_pct: f32,
    pub cost_usd: f64,
    pub session_running: bool,
    pub session_failed: bool,
    pub composer: String,
    pub caret: usize,
    pub focus: WsFocus,
    pub sidebar_scroll: usize,
    pub stream_scroll: usize,
    pub auto_follow: bool,
    pub status_note: String,
    pub pointer: Option<(f32, f32)>,
    pub hover: Option<WsHit>,
    pub hits: Vec<(Rect, WsHit)>,
    pub size: (f32, f32),
    pub modifiers: Modifiers,
    pub active_turn_id: Option<usize>,
    pub pending_cmds: Vec<WorkspaceCmd>,
    pub link: Option<WorkspaceLink>,
    pub dirty: bool,
    seen_replay_perm_ids: HashSet<String>,
    last_max_stream_scroll: usize,
}

impl Default for WorkspaceApp {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceApp {
    pub fn new() -> Self {
        Self {
            sessions: Vec::new(),
            active_session_id: None,
            items: Vec::new(),
            verbosity: VerbosityMode::Compact,
            goal: String::new(),
            model: "default".to_string(),
            reasoning_effort: "high".to_string(),
            ctx_tokens: 0,
            max_ctx_tokens: 128_000,
            prompt_tokens: 0,
            cached_tokens: 0,
            cache_hit_pct: 0.0,
            cost_usd: 0.0,
            session_running: false,
            session_failed: false,
            composer: String::new(),
            caret: 0,
            focus: WsFocus::Composer,
            sidebar_scroll: 0,
            stream_scroll: 0,
            auto_follow: true,
            status_note: "Connecting to Harness server...".to_string(),
            pointer: None,
            hover: None,
            hits: Vec::new(),
            size: (WORKSPACE_WIDTH, WORKSPACE_HEIGHT),
            modifiers: Modifiers::default(),
            active_turn_id: None,
            pending_cmds: Vec::new(),
            link: None,
            dirty: true,
            seen_replay_perm_ids: HashSet::new(),
            last_max_stream_scroll: 0,
        }
    }

    pub fn attach_link(&mut self, base_url: String, wake: EventLoopProxy<TrayCommand>) {
        if self.link.is_none() {
            let link = WorkspaceLink::spawn(base_url, wake);
            link.send(WorkspaceCmd::LoadInitial);
            self.link = Some(link);
        } else if let Some(ref link) = self.link {
            link.send(WorkspaceCmd::RefreshSessions);
        }
    }

    pub fn send_cmd(&mut self, cmd: WorkspaceCmd) {
        if let Some(ref link) = self.link {
            link.send(cmd);
        } else {
            self.pending_cmds.push(cmd);
        }
    }

    pub fn drain_updates(&mut self) -> bool {
        let updates = match self.link.as_ref() {
            Some(l) => l.drain(),
            None => return false,
        };
        if updates.is_empty() {
            return false;
        }
        for upd in updates {
            match upd {
                WorkspaceUpdate::Sessions(list) => {
                    self.sessions = list;
                    if let Some(ref sid) = self.active_session_id {
                        if let Some(s) = self.sessions.iter().find(|s| &s.id == sid) {
                            self.session_running = s.status == "running";
                            self.session_failed = s.status == "failed" || s.status == "error";
                            if !s.model.is_empty() {
                                self.model = s.model.clone();
                            }
                        }
                    }
                    self.status_note = format!("{} sessions", self.sessions.len());
                }
                WorkspaceUpdate::ConfigSnapshot {
                    goal,
                    model,
                    reasoning_effort,
                    verbosity,
                } => {
                    self.goal = goal;
                    if !model.is_empty() {
                        self.model = model;
                    }
                    if !reasoning_effort.is_empty() {
                        self.reasoning_effort = reasoning_effort;
                    }
                    self.set_verbosity(VerbosityMode::from_str(&verbosity), false);
                }
                WorkspaceUpdate::GoalChanged(g) => {
                    self.goal = g;
                }
                WorkspaceUpdate::SessionOpened {
                    session_id,
                    history,
                } => {
                    self.active_session_id = Some(session_id.clone());
                    self.items.clear();
                    self.seen_replay_perm_ids.clear();
                    self.active_turn_id = None;
                    self.session_running = self
                        .sessions
                        .iter()
                        .find(|s| s.id == session_id)
                        .is_some_and(|s| s.status == "running");
                    self.session_failed = self
                        .sessions
                        .iter()
                        .find(|s| s.id == session_id)
                        .is_some_and(|s| s.status == "failed" || s.status == "error");
                    for ev in history {
                        self.apply_event(ev, true);
                    }
                    self.auto_follow = true;
                    self.status_note = format!("Loaded session {session_id}");
                }
                WorkspaceUpdate::StreamEvent { session_id, event } => {
                    if self.active_session_id.as_deref() == Some(session_id.as_str()) {
                        self.apply_event(event, false);
                    }
                }
                WorkspaceUpdate::StatusNote(note) => {
                    self.status_note = note;
                }
                WorkspaceUpdate::ErrorNote(err) => {
                    self.status_note = err.clone();
                    self.items.push(TranscriptItem::Notice {
                        is_error: true,
                        text: err,
                    });
                }
            }
        }
        self.dirty = true;
        true
    }

    pub fn set_verbosity(&mut self, mode: VerbosityMode, persist: bool) {
        self.verbosity = mode;
        for item in &mut self.items {
            if let TranscriptItem::ActivityGroup {
                running,
                expanded,
                user_toggled,
                tools,
                ..
            } = item
            {
                if !*user_toggled {
                    let has_err = tools.iter().any(|t| t.success == Some(false));
                    *expanded = match mode {
                        VerbosityMode::Compact => false,
                        VerbosityMode::Balanced => *running || has_err,
                        VerbosityMode::Verbose => true,
                    };
                }
                for t in tools {
                    t.expanded = mode == VerbosityMode::Verbose
                        || (mode == VerbosityMode::Balanced && t.success == Some(false));
                }
            }
        }
        if persist {
            self.send_cmd(WorkspaceCmd::SaveVerbosity(mode.as_str().to_string()));
        }
        self.dirty = true;
    }

    fn ensure_activity_group(&mut self, is_replay: bool) -> usize {
        if let Some(TranscriptItem::ActivityGroup { .. }) = self.items.last() {
            return self.items.len() - 1;
        }
        let expanded = matches!(
            (self.verbosity, is_replay),
            (VerbosityMode::Verbose, _) | (VerbosityMode::Balanced, false)
        );
        self.items.push(TranscriptItem::ActivityGroup {
            turn_id: self.active_turn_id,
            running: !is_replay,
            expanded,
            user_toggled: false,
            reasoning: String::new(),
            tools: Vec::new(),
        });
        self.items.len() - 1
    }

    fn seal_activity_group(&mut self) {
        if let Some(TranscriptItem::ActivityGroup {
            running,
            expanded,
            user_toggled,
            tools,
            ..
        }) = self.items.last_mut()
        {
            *running = false;
            if !*user_toggled {
                let has_err = tools.iter().any(|t| t.success == Some(false));
                *expanded = match self.verbosity {
                    VerbosityMode::Compact => false,
                    VerbosityMode::Balanced => has_err,
                    VerbosityMode::Verbose => true,
                };
            }
        }
    }

    pub fn apply_event(&mut self, event: HarnessEvent, is_replay: bool) {
        match event {
            HarnessEvent::SessionStarted { .. } => {
                if !is_replay {
                    self.session_running = true;
                    self.session_failed = false;
                }
            }
            HarnessEvent::UserMessage {
                turn_id, content, ..
            } => {
                self.seal_activity_group();
                self.active_turn_id = Some(turn_id);
                if !content.trim().is_empty() {
                    self.items.push(TranscriptItem::User {
                        turn_id: Some(turn_id),
                        text: content,
                    });
                }
                if !is_replay {
                    self.session_running = true;
                    self.session_failed = false;
                    self.auto_follow = true;
                }
            }
            HarnessEvent::SystemCommand {
                turn_id,
                command,
                args,
                label,
                ..
            } => {
                self.seal_activity_group();
                self.active_turn_id = Some(turn_id);
                self.items.push(TranscriptItem::SystemBanner {
                    turn_id: Some(turn_id),
                    label: if label.is_empty() {
                        format!("/{command}")
                    } else {
                        label
                    },
                    args,
                });
                if !is_replay && command.eq_ignore_ascii_case("goal") {
                    self.send_cmd(WorkspaceCmd::RefreshSessions);
                }
            }
            HarnessEvent::ThoughtDelta { delta } => {
                let idx = self.ensure_activity_group(is_replay);
                if let TranscriptItem::ActivityGroup { reasoning, .. } = &mut self.items[idx] {
                    reasoning.push_str(&delta);
                }
            }
            HarnessEvent::ToolCallStarted {
                call_id,
                tool,
                args,
            } => {
                let idx = self.ensure_activity_group(is_replay);
                let arg_summary = summarize_tool_args(&tool, &args);
                if let TranscriptItem::ActivityGroup { tools, .. } = &mut self.items[idx] {
                    if !tools.iter().any(|t| t.call_id == call_id) {
                        tools.push(ActivityTool {
                            call_id,
                            tool,
                            arg_summary,
                            success: None,
                            output_preview: String::new(),
                            duration_ms: 0,
                            expanded: self.verbosity == VerbosityMode::Verbose,
                        });
                    }
                }
            }
            HarnessEvent::ToolCallFinished {
                call_id,
                tool: _,
                success,
                output,
                duration_ms,
                ..
            } => {
                for item in self.items.iter_mut().rev() {
                    if let TranscriptItem::ActivityGroup {
                        expanded,
                        user_toggled,
                        tools,
                        ..
                    } = item
                    {
                        if let Some(t) = tools.iter_mut().find(|t| t.call_id == call_id) {
                            t.success = Some(success);
                            t.duration_ms = duration_ms;
                            t.output_preview = compact_line(&output, 600);
                            t.expanded = self.verbosity == VerbosityMode::Verbose
                                || (self.verbosity == VerbosityMode::Balanced && !success);
                            if !success
                                && !*user_toggled
                                && self.verbosity == VerbosityMode::Balanced
                            {
                                *expanded = true;
                            }
                            break;
                        }
                    }
                }
            }
            HarnessEvent::MessageDelta { delta } => {
                self.seal_activity_group();
                if let Some(TranscriptItem::Assistant { turn_id, text }) = self.items.last_mut() {
                    if *turn_id == self.active_turn_id {
                        text.push_str(&delta);
                        self.dirty = true;
                        return;
                    }
                }
                self.items.push(TranscriptItem::Assistant {
                    turn_id: self.active_turn_id,
                    text: delta,
                });
            }
            HarnessEvent::PermissionRequested {
                perm_id,
                tool,
                description,
                ..
            } => {
                if !self.seen_replay_perm_ids.contains(&perm_id) {
                    self.seen_replay_perm_ids.insert(perm_id.clone());
                    self.items.push(TranscriptItem::Permission {
                        perm_id,
                        tool,
                        description,
                        decided: None,
                    });
                }
            }
            HarnessEvent::PermissionDecided {
                perm_id, approved, ..
            } => {
                for item in self.items.iter_mut().rev() {
                    if let TranscriptItem::Permission {
                        perm_id: id,
                        decided,
                        ..
                    } = item
                    {
                        if id == &perm_id {
                            *decided = Some(approved);
                            break;
                        }
                    }
                }
            }
            HarnessEvent::TokenUsageUpdate {
                current_context_tokens,
                max_context_tokens,
                prompt_tokens,
                cached_tokens,
                cache_hit_rate_pct,
                estimated_cost_usd,
                ..
            } => {
                self.ctx_tokens = current_context_tokens;
                self.max_ctx_tokens = max_context_tokens.max(1);
                self.prompt_tokens = prompt_tokens;
                self.cached_tokens = cached_tokens;
                self.cache_hit_pct = cache_hit_rate_pct;
                self.cost_usd = estimated_cost_usd;
            }
            HarnessEvent::MemoryCompacted {
                before_tokens,
                after_tokens,
                messages_folded,
                ..
            } => {
                self.ctx_tokens = after_tokens;
                self.items.push(TranscriptItem::Notice {
                    is_error: false,
                    text: format!(
                        "Memory compacted: {} -> {} tokens ({} folded)",
                        before_tokens, after_tokens, messages_folded
                    ),
                });
            }
            HarnessEvent::Warning { message } => {
                if !message.trim().is_empty() {
                    self.items.push(TranscriptItem::Notice {
                        is_error: false,
                        text: format!("Warning: {message}"),
                    });
                }
            }
            HarnessEvent::Error { message, .. } => {
                self.seal_activity_group();
                self.session_running = false;
                self.session_failed = true;
                self.items.push(TranscriptItem::Notice {
                    is_error: true,
                    text: format!("Error: {message}"),
                });
            }
            HarnessEvent::SessionCompleted {
                total_steps,
                duration_secs,
                ..
            } => {
                self.seal_activity_group();
                self.session_running = false;
                self.status_note = format!("Done ({total_steps} steps in {duration_secs:.1}s)");
                if !is_replay {
                    self.send_cmd(WorkspaceCmd::RefreshSessions);
                }
            }
            _ => {}
        }
        self.dirty = true;
    }

    pub fn submit_composer(&mut self) {
        let trimmed = self.composer.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        self.composer.clear();
        self.caret = 0;
        self.auto_follow = true;

        if trimmed.starts_with("/goal ") {
            let arg = trimmed.strip_prefix("/goal ").unwrap_or("").trim();
            if matches!(
                arg.to_ascii_lowercase().as_str(),
                "clear" | "off" | "reset" | "none"
            ) {
                self.goal.clear();
            } else if !arg.is_empty() {
                self.goal = arg.to_string();
            }
        }

        if let Some(ref sid) = self.active_session_id {
            self.session_running = true;
            self.session_failed = false;
            self.send_cmd(WorkspaceCmd::SendPrompt {
                session_id: sid.clone(),
                content: trimmed,
            });
        } else {
            self.session_running = true;
            self.send_cmd(WorkspaceCmd::CreateAndSelect {
                initial_prompt: Some(trimmed),
            });
        }
        self.dirty = true;
    }

    pub fn handle_key(&mut self, text: Option<&str>, key: Option<NamedKey>) {
        let ctrl = self.modifiers.state().control_key();
        let shift = self.modifiers.state().shift_key();

        if ctrl {
            if let Some(t) = text {
                match t {
                    "\u{16}" | "v" | "V" => {
                        if let Ok(clip) = paste_from_clip() {
                            self.insert_str(&clip);
                        }
                        self.dirty = true;
                        return;
                    }
                    "\u{e}" | "n" | "N" => {
                        self.send_cmd(WorkspaceCmd::CreateAndSelect {
                            initial_prompt: None,
                        });
                        self.dirty = true;
                        return;
                    }
                    "\u{4}" | "d" | "D" => {
                        let next = self.verbosity.next();
                        self.set_verbosity(next, true);
                        return;
                    }
                    _ => {}
                }
            }
        }

        match key {
            Some(NamedKey::Tab) => {
                self.focus = match (self.focus, shift) {
                    (WsFocus::Composer, false) => WsFocus::Sidebar,
                    (WsFocus::Sidebar, false) => WsFocus::Stream,
                    (WsFocus::Stream, false) => WsFocus::Composer,
                    (WsFocus::Composer, true) => WsFocus::Stream,
                    (WsFocus::Stream, true) => WsFocus::Sidebar,
                    (WsFocus::Sidebar, true) => WsFocus::Composer,
                };
            }
            Some(NamedKey::Enter) => {
                if self.focus == WsFocus::Composer {
                    if shift {
                        self.insert_char('\n');
                    } else {
                        self.submit_composer();
                    }
                } else if self.focus == WsFocus::Sidebar {
                    if let Some(sid) = self
                        .active_session_id
                        .clone()
                        .or_else(|| self.sessions.first().map(|s| s.id.clone()))
                    {
                        self.send_cmd(WorkspaceCmd::SelectSession(sid));
                    }
                }
            }
            Some(NamedKey::Backspace) if self.focus == WsFocus::Composer => {
                if self.caret > 0 {
                    let prev_char_byte = byte_index_of_char(&self.composer, self.caret - 1);
                    let cur_byte = byte_index_of_char(&self.composer, self.caret);
                    self.composer.replace_range(prev_char_byte..cur_byte, "");
                    self.caret -= 1;
                }
            }
            Some(NamedKey::Delete) if self.focus == WsFocus::Composer => {
                let len_chars = self.composer.chars().count();
                if self.caret < len_chars {
                    let cur_byte = byte_index_of_char(&self.composer, self.caret);
                    let next_byte = byte_index_of_char(&self.composer, self.caret + 1);
                    self.composer.replace_range(cur_byte..next_byte, "");
                }
            }
            Some(NamedKey::ArrowLeft) if self.focus == WsFocus::Composer => {
                self.caret = self.caret.saturating_sub(1);
            }
            Some(NamedKey::ArrowRight) if self.focus == WsFocus::Composer => {
                let max = self.composer.chars().count();
                self.caret = (self.caret + 1).min(max);
            }
            Some(NamedKey::Home) if self.focus == WsFocus::Composer => {
                self.caret = 0;
            }
            Some(NamedKey::End) if self.focus == WsFocus::Composer => {
                self.caret = self.composer.chars().count();
            }
            Some(NamedKey::ArrowUp) => {
                if self.focus == WsFocus::Sidebar && !self.sessions.is_empty() {
                    let cur = self
                        .active_session_id
                        .as_deref()
                        .and_then(|id| self.sessions.iter().position(|s| s.id == id))
                        .unwrap_or(0);
                    if cur > 0 {
                        let next_id = self.sessions[cur - 1].id.clone();
                        self.send_cmd(WorkspaceCmd::SelectSession(next_id));
                    }
                } else {
                    self.scroll_stream(-2);
                }
            }
            Some(NamedKey::ArrowDown) => {
                if self.focus == WsFocus::Sidebar && !self.sessions.is_empty() {
                    let cur = self
                        .active_session_id
                        .as_deref()
                        .and_then(|id| self.sessions.iter().position(|s| s.id == id))
                        .unwrap_or(0);
                    if cur + 1 < self.sessions.len() {
                        let next_id = self.sessions[cur + 1].id.clone();
                        self.send_cmd(WorkspaceCmd::SelectSession(next_id));
                    }
                } else {
                    self.scroll_stream(2);
                }
            }
            Some(NamedKey::PageUp) => self.scroll_stream(-8),
            Some(NamedKey::PageDown) => self.scroll_stream(8),
            Some(NamedKey::Escape) => {
                if self.session_running {
                    if let Some(ref sid) = self.active_session_id.clone() {
                        self.send_cmd(WorkspaceCmd::StopSession(sid.clone()));
                    }
                } else {
                    self.focus = WsFocus::Composer;
                }
            }
            _ => {
                if self.focus == WsFocus::Composer {
                    if let Some(t) = text {
                        for ch in t.chars() {
                            if !ch.is_control() {
                                self.insert_char(ch);
                            }
                        }
                    }
                }
            }
        }
        self.dirty = true;
    }

    pub fn insert_char(&mut self, ch: char) {
        let b = byte_index_of_char(&self.composer, self.caret);
        self.composer.insert(b, ch);
        self.caret += 1;
    }

    pub fn insert_str(&mut self, s: &str) {
        for ch in s.chars() {
            if !ch.is_control() || ch == '\n' {
                self.insert_char(ch);
            }
        }
    }

    pub fn scroll_stream(&mut self, delta: i32) {
        if delta < 0 {
            self.stream_scroll = self.stream_scroll.saturating_sub((-delta) as usize);
            self.auto_follow = false;
        } else if delta > 0 {
            let next = (self.stream_scroll + delta as usize).min(self.last_max_stream_scroll);
            self.stream_scroll = next;
            if next >= self.last_max_stream_scroll {
                self.auto_follow = true;
            }
        }
        self.dirty = true;
    }

    pub fn handle_wheel(&mut self, delta: MouseScrollDelta) {
        let lines = match delta {
            MouseScrollDelta::LineDelta(_, y) => y,
            MouseScrollDelta::PixelDelta(at) => (at.y / LINE_H as f64) as f32,
        };
        let step = if lines > 0.0 {
            -3
        } else if lines < 0.0 {
            3
        } else {
            0
        };
        if step == 0 {
            return;
        }
        let in_sidebar = self
            .pointer
            .is_some_and(|(x, _)| self.size.0 >= 760.0 && x < SIDEBAR_W);
        if in_sidebar {
            if step < 0 {
                self.sidebar_scroll = self.sidebar_scroll.saturating_sub(1);
            } else if self.sidebar_scroll + 1 < self.sessions.len() {
                self.sidebar_scroll += 1;
            }
            self.dirty = true;
        } else {
            self.scroll_stream(step);
        }
    }

    pub fn update_hover(&mut self, x: f32, y: f32) -> bool {
        self.pointer = Some((x, y));
        let next = self
            .hits
            .iter()
            .rev()
            .find(|(r, _)| rect_contains(*r, x, y))
            .map(|(_, id)| id.clone());
        if next != self.hover {
            self.hover = next;
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn handle_click(&mut self, x: f32, y: f32) -> bool {
        let Some(hit) = self
            .hits
            .iter()
            .rev()
            .find(|(r, _)| rect_contains(*r, x, y))
            .map(|(_, id)| id.clone())
        else {
            return false;
        };

        match hit {
            WsHit::SessionRow(idx) => {
                if let Some(s) = self.sessions.get(idx) {
                    let id = s.id.clone();
                    self.send_cmd(WorkspaceCmd::SelectSession(id));
                }
            }
            WsHit::NewSession => {
                self.send_cmd(WorkspaceCmd::CreateAndSelect {
                    initial_prompt: None,
                });
            }
            WsHit::CycleVerbosity => {
                let next = self.verbosity.next();
                self.set_verbosity(next, true);
            }
            WsHit::CompactContext => {
                if let Some(sid) = self.active_session_id.clone() {
                    self.send_cmd(WorkspaceCmd::CompactSession(sid));
                }
            }
            WsHit::StopOrContinue => {
                if let Some(sid) = self.active_session_id.clone() {
                    if self.session_running {
                        self.send_cmd(WorkspaceCmd::StopSession(sid));
                    } else {
                        self.send_cmd(WorkspaceCmd::ContinueSession(sid));
                    }
                }
            }
            WsHit::ClearGoal => {
                self.goal.clear();
                self.send_cmd(WorkspaceCmd::ClearGoal);
            }
            WsHit::ActivityGroup(idx) => {
                if let Some(TranscriptItem::ActivityGroup {
                    expanded,
                    user_toggled,
                    ..
                }) = self.items.get_mut(idx)
                {
                    *expanded = !*expanded;
                    *user_toggled = true;
                }
            }
            WsHit::ToolRow { item_idx, tool_idx } => {
                if let Some(TranscriptItem::ActivityGroup { tools, .. }) =
                    self.items.get_mut(item_idx)
                {
                    if let Some(t) = tools.get_mut(tool_idx) {
                        t.expanded = !t.expanded;
                    }
                }
            }
            WsHit::PermApprove { perm_id, always } => {
                self.send_cmd(WorkspaceCmd::DecidePermission {
                    perm_id: perm_id.clone(),
                    approved: true,
                    always_allow: always,
                });
                for item in self.items.iter_mut().rev() {
                    if let TranscriptItem::Permission {
                        perm_id: id,
                        decided,
                        ..
                    } = item
                    {
                        if id == &perm_id {
                            *decided = Some(true);
                            break;
                        }
                    }
                }
            }
            WsHit::PermDeny(perm_id) => {
                self.send_cmd(WorkspaceCmd::DecidePermission {
                    perm_id: perm_id.clone(),
                    approved: false,
                    always_allow: false,
                });
                for item in self.items.iter_mut().rev() {
                    if let TranscriptItem::Permission {
                        perm_id: id,
                        decided,
                        ..
                    } = item
                    {
                        if id == &perm_id {
                            *decided = Some(false);
                            break;
                        }
                    }
                }
            }
            WsHit::ComposerBox => {
                self.focus = WsFocus::Composer;
            }
            WsHit::SendPrompt => {
                self.submit_composer();
            }
        }
        self.dirty = true;
        true
    }

    /// Render the full native workspace frame into `painter` and populate `self.hits`.
    pub fn paint(&mut self, painter: &mut Painter) {
        let w = (painter.width() as f32 / painter.scale()).max(240.0);
        let h = (painter.height() as f32 / painter.scale()).max(200.0);
        self.size = (w, h);
        self.hits.clear();
        painter.clear_rgb(BG_CANVAS);

        let mut texts: Vec<TextDraw> = Vec::new();
        let hovered = self.hover.clone();
        let is_hovered = |id: &WsHit| hovered.as_ref() == Some(id);

        // ---- 1. Top Header Bar ---------------------------------------------
        let header_rect = Rect {
            x: 0.0,
            y: 0.0,
            w,
            h: HEADER_H,
        };
        painter.fill_rect_pub(header_rect, BG_HEADER);
        painter.fill_rect_pub(
            Rect {
                x: 0.0,
                y: HEADER_H - 1.0,
                w,
                h: 1.0,
            },
            BORDER_SUBTLE,
        );

        let mut rx = w - 8.0;
        let btn_y = 6.0;
        let btn_h = HEADER_H - 12.0;

        let new_rect = Rect {
            x: rx - 62.0,
            y: btn_y,
            w: 62.0,
            h: btn_h,
        };
        painter.fill_rect_pub(
            new_rect,
            if is_hovered(&WsHit::NewSession) {
                BG_BTN_HOVER
            } else {
                BG_BTN
            },
        );
        painter.stroke_rect_pub(new_rect, ACCENT_MINT);
        texts.push(TextDraw {
            rect: new_rect,
            text: "+ New".to_string(),
            rgb: ACCENT_MINT,
            split_rgb: None,
            centred: true,
            left_pad: 0.0,
            caret_chars: None,
        });
        self.hits.push((new_rect, WsHit::NewSession));
        rx = new_rect.x - 6.0;

        if self.session_running || self.session_failed {
            let lbl = if self.session_running {
                "Stop"
            } else {
                "Retry"
            };
            let bw = 58.0;
            let b_rect = Rect {
                x: rx - bw,
                y: btn_y,
                w: bw,
                h: btn_h,
            };
            painter.fill_rect_pub(
                b_rect,
                if is_hovered(&WsHit::StopOrContinue) {
                    BG_BTN_HOVER
                } else {
                    BG_BTN
                },
            );
            painter.stroke_rect_pub(
                b_rect,
                if self.session_running {
                    ACCENT_RED
                } else {
                    ACCENT_AMBER
                },
            );
            texts.push(TextDraw {
                rect: b_rect,
                text: lbl.to_string(),
                rgb: TEXT_PRIMARY,
                split_rgb: None,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
            });
            self.hits.push((b_rect, WsHit::StopOrContinue));
            rx = b_rect.x - 6.0;
        }

        let compact_rect = Rect {
            x: rx - 76.0,
            y: btn_y,
            w: 76.0,
            h: btn_h,
        };
        painter.fill_rect_pub(
            compact_rect,
            if is_hovered(&WsHit::CompactContext) {
                BG_BTN_HOVER
            } else {
                BG_BTN
            },
        );
        painter.stroke_rect_pub(compact_rect, BORDER_SUBTLE);
        texts.push(TextDraw {
            rect: compact_rect,
            text: "Compact".to_string(),
            rgb: TEXT_SECONDARY,
            split_rgb: None,
            centred: true,
            left_pad: 0.0,
            caret_chars: None,
        });
        self.hits.push((compact_rect, WsHit::CompactContext));
        rx = compact_rect.x - 6.0;

        let verb_text = format!("View: {}", self.verbosity.label());
        let verb_w = (verb_text.chars().count() as f32 * CONSOLE_ADVANCE + 16.0).max(96.0);
        let verb_rect = Rect {
            x: rx - verb_w,
            y: btn_y,
            w: verb_w,
            h: btn_h,
        };
        painter.fill_rect_pub(
            verb_rect,
            if is_hovered(&WsHit::CycleVerbosity) {
                BG_BTN_HOVER
            } else {
                BG_BTN
            },
        );
        painter.stroke_rect_pub(verb_rect, ACCENT_BLUE);
        texts.push(TextDraw {
            rect: verb_rect,
            text: verb_text,
            rgb: ACCENT_BLUE,
            split_rgb: None,
            centred: true,
            left_pad: 0.0,
            caret_chars: None,
        });
        self.hits.push((verb_rect, WsHit::CycleVerbosity));
        rx = verb_rect.x - 8.0;

        let ctx_pct = if self.max_ctx_tokens > 0 {
            ((self.ctx_tokens as f32 / self.max_ctx_tokens as f32) * 100.0).min(100.0)
        } else {
            0.0
        };
        let tele_text = if w >= 920.0 {
            format!(
                "ctx {ctx_pct:.0}% | cache {:.0}% | ${:.4}",
                self.cache_hit_pct, self.cost_usd
            )
        } else {
            format!("ctx {ctx_pct:.0}% | {:.0}%", self.cache_hit_pct)
        };
        let tele_w = (tele_text.chars().count() as f32 * CONSOLE_ADVANCE + 12.0).min((rx - 140.0).max(0.0));
        if tele_w > 60.0 {
            let tele_rect = Rect {
                x: rx - tele_w,
                y: btn_y,
                w: tele_w,
                h: btn_h,
            };
            painter.fill_rect_pub(tele_rect, [0x10, 0x14, 0x1f]);
            painter.stroke_rect_pub(tele_rect, BORDER_SUBTLE);
            texts.push(TextDraw {
                rect: tele_rect,
                text: tele_text,
                rgb: if self.cache_hit_pct >= 50.0 {
                    ACCENT_GREEN
                } else {
                    TEXT_SECONDARY
                },
                split_rgb: None,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
            });
            rx = tele_rect.x - 10.0;
        }

        let active_title = self
            .active_session_id
            .as_deref()
            .and_then(|id| self.sessions.iter().find(|s| s.id == id))
            .map(|s| {
                if s.task.trim().is_empty() {
                    "New Conversation"
                } else {
                    s.task.trim()
                }
            })
            .unwrap_or("Harness Workspace");
        let short_model = self.model.rsplit('/').next().unwrap_or(&self.model);
        let title_str = fit_chars(
            &format!("Harness · {active_title}  [{short_model}]"),
            ((rx - 12.0) / CONSOLE_ADVANCE).floor().max(8.0) as usize,
        );
        texts.push(TextDraw {
            rect: Rect {
                x: 10.0,
                y: (HEADER_H - LINE_H) * 0.5,
                w: (rx - 12.0).max(40.0),
                h: LINE_H,
            },
            text: title_str,
            rgb: TEXT_PRIMARY,
            split_rgb: None,
            centred: false,
            left_pad: 4.0,
            caret_chars: None,
        });

        // ---- 2. Optional Standing Goal Banner ------------------------------
        let mut content_top = HEADER_H;
        if !self.goal.trim().is_empty() {
            let goal_rect = Rect {
                x: 0.0,
                y: content_top,
                w,
                h: GOAL_BAR_H,
            };
            painter.fill_rect_pub(goal_rect, BG_GOAL_BAR);
            painter.fill_rect_pub(
                Rect {
                    x: 0.0,
                    y: goal_rect.y + goal_rect.h - 1.0,
                    w,
                    h: 1.0,
                },
                [0x1d, 0x42, 0x39],
            );
            let clear_rect = Rect {
                x: w - 74.0,
                y: goal_rect.y + 3.0,
                w: 66.0,
                h: GOAL_BAR_H - 6.0,
            };
            painter.fill_rect_pub(
                clear_rect,
                if is_hovered(&WsHit::ClearGoal) {
                    BG_BTN_HOVER
                } else {
                    BG_BTN
                },
            );
            painter.stroke_rect_pub(clear_rect, ACCENT_RED);
            texts.push(TextDraw {
                rect: clear_rect,
                text: "Clear".to_string(),
                rgb: ACCENT_RED,
                split_rgb: None,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
            });
            self.hits.push((clear_rect, WsHit::ClearGoal));

            let max_g_chars = ((clear_rect.x - 16.0) / CONSOLE_ADVANCE).floor().max(8.0) as usize;
            let g_line = fit_chars(&format!("GOAL: {}", self.goal.trim()), max_g_chars);
            texts.push(TextDraw {
                rect: Rect {
                    x: 8.0,
                    y: goal_rect.y + 3.0,
                    w: (clear_rect.x - 14.0).max(40.0),
                    h: LINE_H,
                },
                text: g_line,
                rgb: ACCENT_GREEN,
                split_rgb: None,
                centred: false,
                left_pad: 4.0,
                caret_chars: None,
            });
            content_top += GOAL_BAR_H;
        }

        // ---- 3. Left Sessions Sidebar --------------------------------------
        let show_sidebar = w >= 760.0;
        let sidebar_w = if show_sidebar { SIDEBAR_W } else { 0.0 };
        let body_h = (h - content_top).max(60.0);
        if show_sidebar {
            let sb_rect = Rect {
                x: 0.0,
                y: content_top,
                w: sidebar_w,
                h: body_h,
            };
            painter.fill_rect_pub(sb_rect, BG_SIDEBAR);
            painter.fill_rect_pub(
                Rect {
                    x: sidebar_w - 1.0,
                    y: content_top,
                    w: 1.0,
                    h: body_h,
                },
                BORDER_SUBTLE,
            );

            let sb_hdr_rect = Rect {
                x: 8.0,
                y: content_top + 6.0,
                w: sidebar_w - 16.0,
                h: LINE_H,
            };
            texts.push(TextDraw {
                rect: sb_hdr_rect,
                text: if self.focus == WsFocus::Sidebar {
                    "SESSIONS [focus]".to_string()
                } else {
                    format!("SESSIONS ({})", self.sessions.len())
                },
                rgb: ACCENT_MINT,
                split_rgb: None,
                centred: false,
                left_pad: 4.0,
                caret_chars: None,
            });

            let row_top_start = content_top + 30.0;
            let row_h = 26.0;
            let max_rows = ((h - row_top_start - 26.0) / row_h).floor().max(1.0) as usize;
            let start = self
                .sidebar_scroll
                .min(self.sessions.len().saturating_sub(max_rows));
            let char_budget = ((sidebar_w - 32.0) / CONSOLE_ADVANCE).floor().max(6.0) as usize;

            for (offset, sess) in self.sessions.iter().skip(start).take(max_rows).enumerate() {
                let idx = start + offset;
                let ry = row_top_start + offset as f32 * row_h;
                let r = Rect {
                    x: 6.0,
                    y: ry,
                    w: sidebar_w - 12.0,
                    h: row_h - 3.0,
                };
                let is_active = self.active_session_id.as_deref() == Some(sess.id.as_str());
                let hit = WsHit::SessionRow(idx);
                if is_active {
                    painter.fill_rect_pub(r, [0x1c, 0x2a, 0x35]);
                    painter.stroke_rect_pub(r, ACCENT_MINT);
                } else if is_hovered(&hit) {
                    painter.fill_rect_pub(r, [0x19, 0x1f, 0x2d]);
                }
                let dot_color = match sess.status.as_str() {
                    "running" => ACCENT_BLUE,
                    "failed" | "error" => ACCENT_RED,
                    _ => ACCENT_GREEN,
                };
                painter.fill_rect_pub(
                    Rect {
                        x: r.x + 6.0,
                        y: r.y + (r.h - 6.0) * 0.5,
                        w: 6.0,
                        h: 6.0,
                    },
                    dot_color,
                );
                let title = if sess.task.trim().is_empty() {
                    "New Conversation"
                } else {
                    sess.task.trim()
                };
                texts.push(TextDraw {
                    rect: Rect {
                        x: r.x + 14.0,
                        y: r.y + (r.h - LINE_H) * 0.5,
                        w: (r.w - 18.0).max(20.0),
                        h: LINE_H,
                    },
                    text: fit_chars(title, char_budget),
                    rgb: if is_active {
                        TEXT_PRIMARY
                    } else {
                        TEXT_SECONDARY
                    },
                    split_rgb: None,
                    centred: false,
                    left_pad: 2.0,
                    caret_chars: None,
                });
                self.hits.push((r, hit));
            }

            texts.push(TextDraw {
                rect: Rect {
                    x: 8.0,
                    y: h - 24.0,
                    w: sidebar_w - 16.0,
                    h: LINE_H,
                },
                text: fit_chars(&self.status_note, char_budget + 1),
                rgb: TEXT_MUTED,
                split_rgb: None,
                centred: false,
                left_pad: 4.0,
                caret_chars: None,
            });
        }

        // ---- 4. Main Stream + Composer Layout ------------------------------
        let main_x = sidebar_w;
        let main_w = (w - sidebar_w).max(200.0);
        let composer_y = (h - COMPOSER_H - 8.0).max(content_top + 48.0);
        let stream_rect = Rect {
            x: main_x,
            y: content_top,
            w: main_w,
            h: (composer_y - content_top - 6.0).max(40.0),
        };

        // Pre-measure every transcript block into virtual rows from y=0 so scroll
        // clamping and drawing agree pixel-for-pixel.
        let inner_w = (stream_rect.w - 32.0 - SCROLLBAR_W).max(160.0);
        let wrap_cols = ((inner_w - 20.0) / CONSOLE_ADVANCE).floor().max(24.0) as usize;
        let blocks = build_stream_blocks(&self.items, wrap_cols);

        let total_content_h: f32 = blocks.iter().map(|b| b.height + 8.0).sum();
        let max_scroll_px = (total_content_h - stream_rect.h + 12.0).max(0.0);
        let max_scroll_lines = (max_scroll_px / LINE_H).ceil() as usize;
        self.last_max_stream_scroll = max_scroll_lines;
        if self.auto_follow {
            self.stream_scroll = max_scroll_lines;
        } else {
            self.stream_scroll = self.stream_scroll.min(max_scroll_lines);
        }
        let scroll_offset_px = (self.stream_scroll as f32 * LINE_H).min(max_scroll_px);

        if self.items.is_empty() {
            let welcome_y = stream_rect.y + (stream_rect.h * 0.34).max(20.0);
            texts.push(TextDraw {
                rect: Rect {
                    x: stream_rect.x + 16.0,
                    y: welcome_y,
                    w: stream_rect.w - 32.0,
                    h: LINE_H,
                },
                text: "Harness Native Workspace — Ask anything, or /goal <objective>".to_string(),
                rgb: ACCENT_MINT,
                split_rgb: None,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
            });
            texts.push(TextDraw {
                rect: Rect {
                    x: stream_rect.x + 16.0,
                    y: welcome_y + LINE_H + 4.0,
                    w: stream_rect.w - 32.0,
                    h: LINE_H,
                },
                text: "Ctrl+N new session · Ctrl+D verbosity · Enter sends · Shift+Enter newline"
                    .to_string(),
                rgb: TEXT_MUTED,
                split_rgb: None,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
            });
        } else {
            let mut cursor_y = stream_rect.y + 8.0 - scroll_offset_px;
            let clip_top = stream_rect.y;
            let clip_bottom = stream_rect.y + stream_rect.h;
            let card_x = stream_rect.x + 14.0;

            for block in blocks {
                let bh = block.height;
                let block_top = cursor_y;
                let block_bottom = cursor_y + bh;
                cursor_y += bh + 8.0;

                if block_bottom < clip_top || block_top > clip_bottom {
                    continue;
                }

                let card_rect = Rect {
                    x: card_x,
                    y: block_top.max(clip_top),
                    w: inner_w,
                    h: (block_bottom.min(clip_bottom) - block_top.max(clip_top)).max(1.0),
                };

                if let Some(fill) = block.bg {
                    painter.fill_rect_pub(card_rect, fill);
                }
                if let Some(border) = block.border {
                    let hovered_hit = block.hit.as_ref().is_some_and(is_hovered);
                    painter.stroke_rect_pub(
                        card_rect,
                        if hovered_hit { ACCENT_BLUE } else { border },
                    );
                }
                if let Some(accent) = block.left_accent {
                    painter.fill_rect_pub(
                        Rect {
                            x: card_rect.x,
                            y: card_rect.y,
                            w: 3.0,
                            h: card_rect.h,
                        },
                        accent,
                    );
                }
                if let Some(hit_id) = block.hit {
                    if let Some(sub_y) = block.header_hit_h {
                        let hr = Rect {
                            x: card_rect.x,
                            y: card_rect.y,
                            w: card_rect.w,
                            h: sub_y.min(card_rect.h),
                        };
                        self.hits.push((hr, hit_id));
                    } else {
                        self.hits.push((card_rect, hit_id));
                    }
                }

                for row in block.rows {
                    let ry = block_top + row.rel_y;
                    if ry + LINE_H <= clip_top + 2.0 || ry >= clip_bottom - 2.0 {
                        continue;
                    }
                    let row_rect = Rect {
                        x: card_x + row.indent,
                        y: ry,
                        w: (inner_w - row.indent - 8.0).max(24.0),
                        h: LINE_H,
                    };
                    if let Some(row_bg) = row.bg {
                        painter.fill_rect_pub(row_rect, row_bg);
                    }
                    if let Some(ref hit) = row.hit {
                        if is_hovered(hit) {
                            painter.stroke_rect_pub(row_rect, ACCENT_BLUE);
                        }
                        self.hits.push((row_rect, hit.clone()));
                    }
                    texts.push(TextDraw {
                        rect: row_rect,
                        text: row.text,
                        rgb: row.rgb,
                        split_rgb: None,
                        centred: row.centred,
                        left_pad: if row.centred { 0.0 } else { 8.0 },
                        caret_chars: None,
                    });
                }

                for btn in block.buttons {
                    let by = block_top + btn.rel_y;
                    if by + btn.h <= clip_top || by >= clip_bottom {
                        continue;
                    }
                    let br = Rect {
                        x: card_x + btn.rel_x,
                        y: by,
                        w: btn.w,
                        h: btn.h,
                    };
                    painter.fill_rect_pub(
                        br,
                        if is_hovered(&btn.hit) {
                            BG_BTN_HOVER
                        } else {
                            BG_BTN
                        },
                    );
                    painter.stroke_rect_pub(br, btn.border);
                    texts.push(TextDraw {
                        rect: br,
                        text: btn.label,
                        rgb: TEXT_PRIMARY,
                        split_rgb: None,
                        centred: true,
                        left_pad: 0.0,
                        caret_chars: None,
                    });
                    self.hits.push((br, btn.hit));
                }
            }
        }

        // Scrollbar track & proportional thumb on stream right edge
        if max_scroll_lines > 0 {
            let sb_x = stream_rect.x + stream_rect.w - SCROLLBAR_W - 2.0;
            painter.fill_rect_pub(
                Rect {
                    x: sb_x,
                    y: stream_rect.y + 4.0,
                    w: SCROLLBAR_W - 2.0,
                    h: (stream_rect.h - 8.0).max(10.0),
                },
                [0x13, 0x17, 0x23],
            );
            let track_h = (stream_rect.h - 8.0).max(12.0);
            let frac_vis = (stream_rect.h / total_content_h.max(1.0)).clamp(0.08, 1.0);
            let thumb_h = (track_h * frac_vis).max(18.0);
            let progress = (self.stream_scroll as f32 / max_scroll_lines as f32).clamp(0.0, 1.0);
            let thumb_y = stream_rect.y + 4.0 + progress * (track_h - thumb_h);
            painter.fill_rect_pub(
                Rect {
                    x: sb_x + 1.0,
                    y: thumb_y,
                    w: SCROLLBAR_W - 4.0,
                    h: thumb_h,
                },
                ACCENT_MINT,
            );
        }

        // ---- 5. Multi-line Prompt Composer ---------------------------------
        let comp_rect = Rect {
            x: main_x + 14.0,
            y: composer_y,
            w: (main_w - 28.0).max(120.0),
            h: COMPOSER_H,
        };
        painter.fill_rect_pub(comp_rect, BG_COMPOSER);
        painter.stroke_rect_pub(
            comp_rect,
            if self.focus == WsFocus::Composer {
                ACCENT_MINT
            } else {
                BORDER_SUBTLE
            },
        );

        let send_rect = Rect {
            x: comp_rect.x + comp_rect.w - 78.0,
            y: comp_rect.y + comp_rect.h - 32.0,
            w: 70.0,
            h: 24.0,
        };
        let send_hit = if self.session_running && self.composer.trim().is_empty() {
            WsHit::StopOrContinue
        } else {
            WsHit::SendPrompt
        };
        let send_lbl = if matches!(send_hit, WsHit::StopOrContinue) {
            "Stop"
        } else {
            "Send"
        };
        painter.fill_rect_pub(
            send_rect,
            if is_hovered(&send_hit) {
                ACCENT_MINT
            } else if self.composer.trim().is_empty() && !self.session_running {
                BG_BTN
            } else {
                [0x29, 0x73, 0x67]
            },
        );
        painter.stroke_rect_pub(
            send_rect,
            if matches!(send_hit, WsHit::StopOrContinue) {
                ACCENT_RED
            } else {
                ACCENT_MINT
            },
        );
        texts.push(TextDraw {
            rect: send_rect,
            text: send_lbl.to_string(),
            rgb: if is_hovered(&send_hit) {
                TEXT_DARK
            } else {
                TEXT_PRIMARY
            },
            split_rgb: None,
            centred: true,
            left_pad: 0.0,
            caret_chars: None,
        });
        self.hits.push((comp_rect, WsHit::ComposerBox));
        self.hits.push((send_rect, send_hit));

        let input_cols = ((comp_rect.w - 96.0) / CONSOLE_ADVANCE).floor().max(16.0) as usize;
        let max_comp_lines = ((comp_rect.h - 24.0) / LINE_H).floor().max(1.0) as usize;

        if self.composer.is_empty() {
            texts.push(TextDraw {
                rect: Rect {
                    x: comp_rect.x + 6.0,
                    y: comp_rect.y + 8.0,
                    w: (comp_rect.w - 92.0).max(40.0),
                    h: LINE_H,
                },
                text: "Ask anything, or /goal <objective> (Enter sends, Shift+Enter newline)".to_string(),
                rgb: TEXT_MUTED,
                split_rgb: None,
                centred: false,
                left_pad: 4.0,
                caret_chars: if self.focus == WsFocus::Composer {
                    Some(0)
                } else {
                    None
                },
            });
        } else {
            let (wrapped_lines, caret_line_idx, caret_col_chars) =
                wrap_with_caret(&self.composer, input_cols, self.caret);
            let start_line = caret_line_idx.saturating_sub(max_comp_lines.saturating_sub(1));
            for (vis_idx, line) in wrapped_lines
                .iter()
                .enumerate()
                .skip(start_line)
                .take(max_comp_lines)
            {
                let row_y = comp_rect.y + 8.0 + (vis_idx - start_line) as f32 * LINE_H;
                let line_caret = if self.focus == WsFocus::Composer && vis_idx == caret_line_idx {
                    Some(caret_col_chars)
                } else {
                    None
                };
                texts.push(TextDraw {
                    rect: Rect {
                        x: comp_rect.x + 6.0,
                        y: row_y,
                        w: (comp_rect.w - 92.0).max(40.0),
                        h: LINE_H,
                    },
                    text: line.clone(),
                    rgb: TEXT_PRIMARY,
                    split_rgb: None,
                    centred: false,
                    left_pad: 4.0,
                    caret_chars: line_caret,
                });
            }
        }

        let footer_hint = if self.session_running {
            "Running... click Activity Groups to expand · Esc stops · Ctrl+D verbosity"
        } else {
            "Tab switches pane · Click Activity Groups to inspect tool calls · Ctrl+N new chat"
        };
        texts.push(TextDraw {
            rect: Rect {
                x: comp_rect.x + 6.0,
                y: comp_rect.y + comp_rect.h - 22.0,
                w: (comp_rect.w - 96.0).max(40.0),
                h: LINE_H,
            },
            text: fit_chars(footer_hint, input_cols),
            rgb: TEXT_MUTED,
            split_rgb: None,
            centred: false,
            left_pad: 4.0,
            caret_chars: None,
        });

        painter.draw_text_batch_pub(&texts);
        self.dirty = false;
    }
}

struct BlockRow {
    rel_y: f32,
    indent: f32,
    text: String,
    rgb: [u8; 3],
    bg: Option<[u8; 3]>,
    centred: bool,
    hit: Option<WsHit>,
}

struct BlockButton {
    rel_x: f32,
    rel_y: f32,
    w: f32,
    h: f32,
    label: String,
    border: [u8; 3],
    hit: WsHit,
}

struct StreamBlock {
    height: f32,
    bg: Option<[u8; 3]>,
    border: Option<[u8; 3]>,
    left_accent: Option<[u8; 3]>,
    hit: Option<WsHit>,
    header_hit_h: Option<f32>,
    rows: Vec<BlockRow>,
    buttons: Vec<BlockButton>,
}

fn build_stream_blocks(items: &[TranscriptItem], wrap_cols: usize) -> Vec<StreamBlock> {
    let mut out = Vec::with_capacity(items.len());
    for (item_idx, item) in items.iter().enumerate() {
        match item {
            TranscriptItem::User { text, .. } => {
                let lines = wrap_text(text, wrap_cols.saturating_sub(2).max(16));
                let mut rows = Vec::new();
                for (i, l) in lines.iter().enumerate() {
                    rows.push(BlockRow {
                        rel_y: 6.0 + i as f32 * LINE_H,
                        indent: 6.0,
                        text: l.clone(),
                        rgb: TEXT_PRIMARY,
                        bg: None,
                        centred: false,
                        hit: None,
                    });
                }
                let h = 12.0 + lines.len().max(1) as f32 * LINE_H;
                out.push(StreamBlock {
                    height: h,
                    bg: Some(BG_USER_CARD),
                    border: Some([0x2c, 0x3b, 0x56]),
                    left_accent: Some(ACCENT_MINT),
                    hit: None,
                    header_hit_h: None,
                    rows,
                    buttons: Vec::new(),
                });
            }
            TranscriptItem::SystemBanner { label, args, .. } => {
                let line = if args.trim().is_empty() {
                    format!("[Command] {label}")
                } else {
                    format!("[Command] {label}: {}", compact_line(args, wrap_cols))
                };
                out.push(StreamBlock {
                    height: 28.0,
                    bg: Some([0x15, 0x1b, 0x28]),
                    border: Some(BORDER_SUBTLE),
                    left_accent: Some(ACCENT_BLUE),
                    hit: None,
                    header_hit_h: None,
                    rows: vec![BlockRow {
                        rel_y: 4.0,
                        indent: 6.0,
                        text: fit_chars(&line, wrap_cols),
                        rgb: ACCENT_BLUE,
                        bg: None,
                        centred: false,
                        hit: None,
                    }],
                    buttons: Vec::new(),
                });
            }
            TranscriptItem::ActivityGroup {
                running,
                expanded,
                reasoning,
                tools,
                ..
            } => {
                let summary = format_activity_summary(*running, reasoning, tools, *expanded);
                let has_err = tools.iter().any(|t| t.success == Some(false));
                let mut rows = Vec::new();
                let summary_h = 28.0;
                rows.push(BlockRow {
                    rel_y: 4.0,
                    indent: 6.0,
                    text: fit_chars(&summary, wrap_cols.saturating_sub(1)),
                    rgb: if *running {
                        ACCENT_BLUE
                    } else if has_err {
                        ACCENT_RED
                    } else {
                        TEXT_SECONDARY
                    },
                    bg: None,
                    centred: false,
                    hit: None,
                });

                let mut cy = summary_h + 2.0;
                if *expanded {
                    if !reasoning.trim().is_empty() {
                        let r_preview = compact_line(reasoning.trim(), wrap_cols.saturating_sub(4) * 3);
                        for line in wrap_text(&format!("Thought: {r_preview}"), wrap_cols.saturating_sub(4))
                            .into_iter()
                            .take(4)
                        {
                            rows.push(BlockRow {
                                rel_y: cy,
                                indent: 12.0,
                                text: line,
                                rgb: TEXT_MUTED,
                                bg: None,
                                centred: false,
                                hit: None,
                            });
                            cy += LINE_H;
                        }
                    }

                    for (tool_idx, tool) in tools.iter().enumerate() {
                        let mark = match tool.success {
                            None => "...",
                            Some(true) => "ok",
                            Some(false) => "ERR",
                        };
                        let dur = if tool.duration_ms > 0 {
                            format!(" {}ms", tool.duration_ms)
                        } else {
                            String::new()
                        };
                        let label = format!(
                            "[{}] {} {} ({}{})",
                            if tool.expanded { "v" } else { ">" },
                            tool.tool,
                            tool.arg_summary,
                            mark,
                            dur
                        );
                        rows.push(BlockRow {
                            rel_y: cy,
                            indent: 12.0,
                            text: fit_chars(&label, wrap_cols.saturating_sub(3)),
                            rgb: match tool.success {
                                Some(false) => ACCENT_RED,
                                Some(true) => TEXT_PRIMARY,
                                None => ACCENT_BLUE,
                            },
                            bg: Some(BG_TOOL_ROW),
                            centred: false,
                            hit: Some(WsHit::ToolRow { item_idx, tool_idx }),
                        });
                        cy += LINE_H + 2.0;

                        if tool.expanded && !tool.output_preview.trim().is_empty() {
                            for out_line in
                                wrap_text(&tool.output_preview, wrap_cols.saturating_sub(6))
                                    .into_iter()
                                    .take(4)
                            {
                                rows.push(BlockRow {
                                    rel_y: cy,
                                    indent: 20.0,
                                    text: out_line,
                                    rgb: TEXT_MUTED,
                                    bg: None,
                                    centred: false,
                                    hit: None,
                                });
                                cy += LINE_H;
                            }
                        }
                    }
                    cy += 4.0;
                }

                out.push(StreamBlock {
                    height: if *expanded { cy } else { summary_h },
                    bg: Some(if *expanded {
                        BG_GROUP_OPEN
                    } else {
                        BG_GROUP_CARD
                    }),
                    border: Some(if has_err { ACCENT_RED } else { BORDER_SUBTLE }),
                    left_accent: Some(if *running {
                        ACCENT_BLUE
                    } else if has_err {
                        ACCENT_RED
                    } else {
                        ACCENT_GREEN
                    }),
                    hit: Some(WsHit::ActivityGroup(item_idx)),
                    header_hit_h: Some(summary_h),
                    rows,
                    buttons: Vec::new(),
                });
            }
            TranscriptItem::Assistant { text, .. } => {
                let lines = wrap_text(text, wrap_cols.saturating_sub(2).max(16));
                let mut rows = Vec::new();
                for (i, l) in lines.iter().enumerate() {
                    let is_heading = l.trim_start().starts_with('#');
                    rows.push(BlockRow {
                        rel_y: 4.0 + i as f32 * LINE_H,
                        indent: 6.0,
                        text: l.clone(),
                        rgb: if is_heading {
                            ACCENT_MINT
                        } else {
                            TEXT_PRIMARY
                        },
                        bg: None,
                        centred: false,
                        hit: None,
                    });
                }
                let h = 10.0 + lines.len().max(1) as f32 * LINE_H;
                out.push(StreamBlock {
                    height: h,
                    bg: None,
                    border: None,
                    left_accent: Some(ACCENT_BLUE),
                    hit: None,
                    header_hit_h: None,
                    rows,
                    buttons: Vec::new(),
                });
            }
            TranscriptItem::Permission {
                perm_id,
                tool,
                description,
                decided,
            } => {
                let mut rows = vec![BlockRow {
                    rel_y: 6.0,
                    indent: 6.0,
                    text: fit_chars(
                        &format!("Approval required: {tool} — {description}"),
                        wrap_cols.saturating_sub(2),
                    ),
                    rgb: ACCENT_AMBER,
                    bg: None,
                    centred: false,
                    hit: None,
                }];
                let mut buttons = Vec::new();
                let h = if let Some(approved) = decided {
                    rows.push(BlockRow {
                        rel_y: 6.0 + LINE_H,
                        indent: 6.0,
                        text: if *approved {
                            "Decision: Approved".to_string()
                        } else {
                            "Decision: Denied".to_string()
                        },
                        rgb: if *approved { ACCENT_GREEN } else { ACCENT_RED },
                        bg: None,
                        centred: false,
                        hit: None,
                    });
                    14.0 + LINE_H * 2.0
                } else {
                    let by = 10.0 + LINE_H;
                    buttons.push(BlockButton {
                        rel_x: 12.0,
                        rel_y: by,
                        w: 84.0,
                        h: 22.0,
                        label: "Approve".to_string(),
                        border: ACCENT_GREEN,
                        hit: WsHit::PermApprove {
                            perm_id: perm_id.clone(),
                            always: false,
                        },
                    });
                    buttons.push(BlockButton {
                        rel_x: 104.0,
                        rel_y: by,
                        w: 96.0,
                        h: 22.0,
                        label: "Always Allow".to_string(),
                        border: ACCENT_BLUE,
                        hit: WsHit::PermApprove {
                            perm_id: perm_id.clone(),
                            always: true,
                        },
                    });
                    buttons.push(BlockButton {
                        rel_x: 208.0,
                        rel_y: by,
                        w: 72.0,
                        h: 22.0,
                        label: "Deny".to_string(),
                        border: ACCENT_RED,
                        hit: WsHit::PermDeny(perm_id.clone()),
                    });
                    by + 30.0
                };
                out.push(StreamBlock {
                    height: h,
                    bg: Some(BG_PERM_CARD),
                    border: Some(ACCENT_AMBER),
                    left_accent: Some(ACCENT_AMBER),
                    hit: None,
                    header_hit_h: None,
                    rows,
                    buttons,
                });
            }
            TranscriptItem::Notice { is_error, text } => {
                let lines = wrap_text(text, wrap_cols.saturating_sub(2).max(16));
                let mut rows = Vec::new();
                for (i, l) in lines.iter().enumerate() {
                    rows.push(BlockRow {
                        rel_y: 4.0 + i as f32 * LINE_H,
                        indent: 6.0,
                        text: l.clone(),
                        rgb: if *is_error { ACCENT_RED } else { ACCENT_AMBER },
                        bg: None,
                        centred: false,
                        hit: None,
                    });
                }
                out.push(StreamBlock {
                    height: 10.0 + lines.len().max(1) as f32 * LINE_H,
                    bg: Some(if *is_error {
                        [0x24, 0x14, 0x18]
                    } else {
                        [0x1e, 0x1a, 0x12]
                    }),
                    border: Some(if *is_error { ACCENT_RED } else { ACCENT_AMBER }),
                    left_accent: None,
                    hit: None,
                    header_hit_h: None,
                    rows,
                    buttons: Vec::new(),
                });
            }
        }
    }
    out
}

fn format_activity_summary(
    running: bool,
    reasoning: &str,
    tools: &[ActivityTool],
    expanded: bool,
) -> String {
    let caret = if expanded { "v" } else { ">" };
    if running {
        if let Some(active_tool) = tools.iter().rev().find(|t| t.success.is_none()) {
            return format!(
                "[{caret}] {} ({} steps)",
                format_focus_verb(&active_tool.tool, &active_tool.arg_summary),
                tools.len()
            );
        }
        return format!("[{caret}] Thinking...");
    }

    let mut reads = 0usize;
    let mut searches = 0usize;
    let mut edits = 0usize;
    let mut cmds = 0usize;
    let mut others = 0usize;
    let mut errs = 0usize;
    let mut total_ms = 0u64;

    for t in tools {
        total_ms += t.duration_ms;
        if t.success == Some(false) {
            errs += 1;
        }
        match t.tool.as_str() {
            "read_file" | "list_dir" => reads += 1,
            "grep_search" | "web_search" | "web_fetch" => searches += 1,
            "edit_file" | "write_file" => edits += 1,
            "bash" => cmds += 1,
            _ => others += 1,
        }
    }

    let mut parts = Vec::new();
    if !reasoning.trim().is_empty() {
        parts.push("Thought".to_string());
    }
    if reads > 0 {
        parts.push(format!("Read {reads}"));
    }
    if searches > 0 {
        parts.push(format!("Searched {searches}x"));
    }
    if edits > 0 {
        parts.push(format!("Edited {edits}"));
    }
    if cmds > 0 {
        parts.push(format!("Ran {cmds}"));
    }
    if others > 0 {
        parts.push(format!("{others} tools"));
    }
    let body = if parts.is_empty() {
        "Agent activity".to_string()
    } else {
        parts.join(" · ")
    };
    let tail = if errs > 0 {
        format!("{errs} failed")
    } else if total_ms >= 1000 {
        format!("{:.1}s ok", total_ms as f64 / 1000.0)
    } else if total_ms > 0 {
        format!("{total_ms}ms ok")
    } else {
        "ok".to_string()
    };
    format!("[{caret}] {body}  ({tail})")
}

fn format_focus_verb(tool: &str, arg: &str) -> String {
    match tool {
        "read_file" => format!("Reading {arg}"),
        "edit_file" => format!("Editing {arg}"),
        "write_file" => format!("Writing {arg}"),
        "grep_search" => format!("Searching {arg}"),
        "list_dir" => format!("Listing {arg}"),
        "bash" => format!("Running {arg}"),
        "browser_ui" => format!("Browsing {arg}"),
        _ => format!("Running {tool}"),
    }
}

fn summarize_tool_args(tool: &str, args: &serde_json::Value) -> String {
    let pick = |k: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or("");
    let raw = match tool {
        "read_file" | "edit_file" | "write_file" => {
            let p = pick("path");
            if p.is_empty() {
                pick("file_path").to_string()
            } else {
                p.to_string()
            }
        }
        "bash" => pick("command").to_string(),
        "grep_search" => format!("/{}/ in {}", pick("pattern"), pick("path")),
        "list_dir" => {
            let p = pick("path");
            if p.is_empty() {
                ".".to_string()
            } else {
                p.to_string()
            }
        }
        "web_search" => format!("\"{}\"", pick("query")),
        "web_fetch" | "browser_ui" => pick("url").to_string(),
        _ => {
            if let Some(obj) = args.as_object() {
                obj.iter()
                    .take(2)
                    .map(|(k, v)| format!("{k}: {}", compact_line(&v.to_string(), 24)))
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                String::new()
            }
        }
    };
    compact_line(&raw, 64)
}

fn compact_line(s: &str, max_chars: usize) -> String {
    let flat = s
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    fit_chars(&flat, max_chars)
}

fn fit_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else if max_chars == 1 {
        "…".to_string()
    } else {
        let mut out: String = s.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}

fn wrap_text(s: &str, cols: usize) -> Vec<String> {
    let cols = cols.max(8);
    let mut out = Vec::new();
    for raw_line in s.split('\n') {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            out.push(String::new());
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0usize;
        while i < chars.len() {
            let remaining = chars.len() - i;
            if remaining <= cols {
                out.push(chars[i..].iter().collect());
                break;
            }
            let end = i + cols;
            let split = chars[i..end]
                .iter()
                .rposition(|c| c.is_whitespace())
                .filter(|pos| *pos > cols / 3)
                .map(|pos| i + pos + 1)
                .unwrap_or(end);
            out.push(chars[i..split].iter().collect());
            i = split;
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn wrap_with_caret(s: &str, cols: usize, caret_chars: usize) -> (Vec<String>, usize, usize) {
    let cols = cols.max(8);
    let mut lines = Vec::new();
    let mut consumed_chars = 0usize;
    let mut caret_line = 0usize;
    let mut caret_col = 0usize;
    let mut placed = false;

    for raw_line in s.split('\n') {
        let line_len = raw_line.chars().count();
        let line_end_global = consumed_chars + line_len;
        let sub_lines = wrap_text(raw_line, cols);
        let mut local_start = 0usize;
        for sub in sub_lines {
            let sub_len = sub.chars().count();
            let sub_global_start = consumed_chars + local_start;
            let sub_global_end = sub_global_start + sub_len;
            let line_idx = lines.len();
            if !placed && caret_chars >= sub_global_start && caret_chars <= sub_global_end {
                caret_line = line_idx;
                caret_col = caret_chars - sub_global_start;
                placed = true;
            }
            lines.push(sub);
            local_start += sub_len;
        }
        if !placed && caret_chars == line_end_global {
            caret_line = lines.len().saturating_sub(1);
            caret_col = lines.last().map(|l| l.chars().count()).unwrap_or(0);
            placed = true;
        }
        consumed_chars = line_end_global + 1;
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    (lines, caret_line, caret_col)
}

fn byte_index_of_char(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

fn rect_contains(r: Rect, x: f32, y: f32) -> bool {
    x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
}

fn paste_from_clip() -> Result<String, String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let out = std::process::Command::new("powershell")
            .arg("-NoProfile")
            .arg("-NonInteractive")
            .arg("-Command")
            .arg("Get-Clipboard")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("clipboard failed: {e}"))?;
        if !out.status.success() {
            return Err("Get-Clipboard exited non-zero".to_string());
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .trim_end_matches(&['\r', '\n'][..])
            .to_string())
    }
    #[cfg(not(windows))]
    {
        Err("clipboard paste is only implemented on Windows".to_string())
    }
}

/// Read the requested cache/hits state for `WorkspaceApp`.
pub fn workspace_requested(args: &[String]) -> bool {
    args.iter().any(|a| a == "--wgpu" || a == "--workspace")
}

/// Render a deterministic multi-state headless screenshot suite of the native
/// wgpu Harness Workspace (Compact, Expanded Activity Group, Verbose + Goal)
/// into `dir` using the exact CPU RGBA + glyphon rasterizer the window uses.
pub fn run_wgpu_harness(dir: &std::path::Path) -> i32 {
    if let Err(e) = std::fs::create_dir_all(dir) {
        eprintln!("[wgpu-harness] failed to create {}: {e}", dir.display());
        return 2;
    }
    let mut app = WorkspaceApp::new();
    app.sessions = vec![
        SessionInfo {
            id: "ses_demo_1".into(),
            task: "Overhaul Web UI & wgpu Workspace".into(),
            status: "idle".into(),
            updated_at: "2026-12-06T14:55:00Z".into(),
            model: "deepseek-chat".into(),
            reasoning_effort: "high".into(),
        },
        SessionInfo {
            id: "ses_demo_2".into(),
            task: "Benchmark KV-cache reuse".into(),
            status: "running".into(),
            updated_at: "2026-12-06T14:40:00Z".into(),
            model: "claude-sonnet-4".into(),
            reasoning_effort: "medium".into(),
        },
    ];
    app.active_session_id = Some("ses_demo_1".into());
    app.goal = "Achieve 90%+ KV cache reuse & verify all UI surfaces".into();
    app.model = "deepseek-chat".into();
    app.ctx_tokens = 28_400;
    app.max_ctx_tokens = 128_000;
    app.cache_hit_pct = 91.4;
    app.cost_usd = 0.0124;

    app.apply_event(
        HarnessEvent::UserMessage {
            turn_id: 1,
            content: "Inspect openai_client.rs and optimize cache metrics + native wgpu view.".into(),
            attachments: vec![],
            timestamp: String::new(),
        },
        false,
    );
    app.apply_event(
        HarnessEvent::ThoughtDelta {
            delta: "Analyzing usage parsing and building Antigravity activity groups.".into(),
        },
        false,
    );
    app.apply_event(
        HarnessEvent::ToolCallStarted {
            call_id: "t1".into(),
            tool: "read_file".into(),
            args: serde_json::json!({ "path": "src/models/openai_client.rs" }),
        },
        false,
    );
    app.apply_event(
        HarnessEvent::ToolCallFinished {
            call_id: "t1".into(),
            tool: "read_file".into(),
            success: true,
            output: "parsed prompt_cache_hit_tokens & cache_read_input_tokens".into(),
            duration_ms: 38,
            truncated: false,
        },
        false,
    );
    app.apply_event(
        HarnessEvent::ToolCallStarted {
            call_id: "t2".into(),
            tool: "bash".into(),
            args: serde_json::json!({ "command": "cargo test --lib" }),
        },
        false,
    );
    app.apply_event(
        HarnessEvent::ToolCallFinished {
            call_id: "t2".into(),
            tool: "bash".into(),
            success: true,
            output: "test result: ok. 507 passed; 0 failed".into(),
            duration_ms: 1420,
            truncated: false,
        },
        false,
    );
    app.apply_event(
        HarnessEvent::MessageDelta {
            delta: "# Summary\nUpdated SSE cached token extraction for DeepSeek and Anthropic, stabilized long-horizon compaction headroom, and shipped the native wgpu workspace."
                .into(),
        },
        false,
    );
    app.apply_event(
        HarnessEvent::SessionCompleted {
            session_id: "ses_demo_1".into(),
            final_answer: "done".into(),
            total_steps: 2,
            duration_secs: 1.5,
        },
        false,
    );
    app.insert_str("/goal keep tests green");

    let mut painter = Painter::new(WORKSPACE_WIDTH as u32, WORKSPACE_HEIGHT as u32, 1.0);
    app.paint(&mut painter);
    let p1 = dir.join("01-compact.png");
    if let Err(e) = crate::tray_harness::write_png(
        &p1,
        painter.width(),
        painter.height(),
        painter.pixels(),
    ) {
        eprintln!("[wgpu-harness] failed writing {}: {e}", p1.display());
        return 1;
    }

    app.set_verbosity(VerbosityMode::Verbose, false);
    app.paint(&mut painter);
    let p2 = dir.join("02-verbose.png");
    if let Err(e) = crate::tray_harness::write_png(
        &p2,
        painter.width(),
        painter.height(),
        painter.pixels(),
    ) {
        eprintln!("[wgpu-harness] failed writing {}: {e}", p2.display());
        return 1;
    }

    println!(
        "[wgpu-harness] wrote {} and {}",
        p1.display(),
        p2.display()
    );
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_app() -> WorkspaceApp {
        let mut app = WorkspaceApp::new();
        app.sessions = vec![
            SessionInfo {
                id: "ses_1".into(),
                task: "Optimize prompt cache & fix bugs".into(),
                status: "idle".into(),
                updated_at: "2026-12-06T14:00:00Z".into(),
                model: "deepseek-chat".into(),
                reasoning_effort: "high".into(),
            },
            SessionInfo {
                id: "ses_2".into(),
                task: "Audit UI verbosity".into(),
                status: "running".into(),
                updated_at: "2026-12-06T13:50:00Z".into(),
                model: "claude-sonnet".into(),
                reasoning_effort: "medium".into(),
            },
        ];
        app.active_session_id = Some("ses_1".into());
        app.goal = "Achieve 90%+ KV cache reuse across multi-turn sessions".into();
        app.ctx_tokens = 24_000;
        app.max_ctx_tokens = 128_000;
        app.cache_hit_pct = 88.5;
        app.apply_event(
            HarnessEvent::UserMessage {
                turn_id: 1,
                content: "Inspect openai_client.rs and fix cached token parsing".into(),
                attachments: vec![],
                timestamp: "".into(),
            },
            false,
        );
        app.apply_event(
            HarnessEvent::ThoughtDelta {
                delta: "Let me check usage JSON fields in openai_client.rs".into(),
            },
            false,
        );
        app.apply_event(
            HarnessEvent::ToolCallStarted {
                call_id: "c1".into(),
                tool: "read_file".into(),
                args: serde_json::json!({ "path": "src/models/openai_client.rs" }),
            },
            false,
        );
        app.apply_event(
            HarnessEvent::ToolCallFinished {
                call_id: "c1".into(),
                tool: "read_file".into(),
                success: true,
                output: "fn stream_completion() { ... }".into(),
                duration_ms: 42,
                truncated: false,
            },
            false,
        );
        app.apply_event(
            HarnessEvent::MessageDelta {
                delta: "Added support for prompt_cache_hit_tokens and cache_read_input_tokens."
                    .into(),
            },
            false,
        );
        app.apply_event(
            HarnessEvent::SessionCompleted {
                session_id: "ses_1".into(),
                final_answer: "done".into(),
                total_steps: 2,
                duration_secs: 1.4,
            },
            false,
        );
        app
    }

    #[test]
    fn activity_group_collapses_on_answer_in_compact_and_expands_on_click() {
        let mut app = sample_app();
        // Activity group at index 1 should be auto-collapsed in Compact mode
        assert!(matches!(
            app.items.get(1),
            Some(TranscriptItem::ActivityGroup {
                expanded: false,
                running: false,
                ..
            })
        ));
        let mut painter = Painter::new(WORKSPACE_WIDTH as u32, WORKSPACE_HEIGHT as u32, 1.0);
        app.paint(&mut painter);
        assert!(painter.count_rgb(ACCENT_MINT) > 0);
        assert!(painter.count_rgb(TEXT_PRIMARY) > 0);

        let group_hit = app
            .hits
            .iter()
            .find(|(_, id)| matches!(id, WsHit::ActivityGroup(1)))
            .map(|(r, _)| (r.x + 8.0, r.y + 8.0))
            .expect("activity group click target");
        assert!(app.handle_click(group_hit.0, group_hit.1));
        assert!(matches!(
            app.items.get(1),
            Some(TranscriptItem::ActivityGroup {
                expanded: true,
                user_toggled: true,
                ..
            })
        ));
    }

    #[test]
    fn typing_and_submitting_composer_emits_send_prompt_and_updates_goal() {
        let mut app = sample_app();
        for ch in "/goal ship native wgpu".chars() {
            app.handle_key(Some(&ch.to_string()), None);
        }
        app.handle_key(None, Some(NamedKey::Enter));
        assert_eq!(app.goal, "ship native wgpu");
        assert!(app.composer.is_empty());
        assert!(matches!(
            app.pending_cmds.last(),
            Some(WorkspaceCmd::SendPrompt { session_id, content })
                if session_id == "ses_1" && content == "/goal ship native wgpu"
        ));
    }

    #[test]
    fn cycling_verbosity_updates_activity_group_expansion() {
        let mut app = sample_app();
        app.set_verbosity(VerbosityMode::Verbose, false);
        assert!(matches!(
            app.items.get(1),
            Some(TranscriptItem::ActivityGroup { expanded: true, .. })
        ));
        app.set_verbosity(VerbosityMode::Compact, false);
        assert!(matches!(
            app.items.get(1),
            Some(TranscriptItem::ActivityGroup {
                expanded: false,
                ..
            })
        ));
    }

    #[test]
    fn paint_renders_distinct_regions_without_panicking_at_narrow_and_wide_sizes() {
        let mut app = sample_app();
        let mut painter = Painter::new(620, 420, 1.0);
        app.paint(&mut painter);
        assert!(!painter.hits_is_empty_dummy(&app));

        let mut wide = Painter::new(1280, 800, 1.0);
        app.paint(&mut wide);
        assert!(wide.count_rgb(BG_CANVAS) > 0);
        assert!(wide.count_rgb(BG_SIDEBAR) > 0);
        assert!(wide.count_rgb(ACCENT_GREEN) > 0);
    }

    trait DummyAssert {
        fn hits_is_empty_dummy(&self, app: &WorkspaceApp) -> bool;
    }
    impl DummyAssert for Painter {
        fn hits_is_empty_dummy(&self, app: &WorkspaceApp) -> bool {
            app.hits.is_empty()
        }
    }
}
