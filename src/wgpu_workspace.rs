//! Native wgpu Harness Workspace window — Web-parity desktop UI built on the
//! shared `ui_infra` design/layout system with zero Electron/Chromium overhead.
//!
//! Talks exclusively to the Harness loopback HTTP/SSE API (`/api/sessions`,
//! `/api/sessions/:id/history`, `/api/sessions/:id/events`, `/api/sessions/:id/message`,
//! `/api/sessions/:id/stop`, `/api/sessions/:id/continue`, `/api/sessions/:id/compact`,
//! `/api/sessions/:id/swarm`, `/api/workspace/tree`, `/api/tools`, `/api/automations`,
//! `/api/goal`, `/api/config`, `/api/permissions/:id/decision`) on its own dedicated
//! background runtime thread, waking `winit` immediately on streamed chunks.

use std::collections::HashSet;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use futures_util::StreamExt;
use serde::Deserialize;
use winit::event::{Modifiers, MouseScrollDelta};
use winit::event_loop::EventLoopProxy;
use winit::keyboard::NamedKey;

use crate::engine::events::HarnessEvent;
use crate::tray::{Painter, Rect, StyledTextDraw, TrayCommand};
use crate::ui_infra::{
    parse_markdown_blocks, FontKind, InspectorTab, LayoutSpec, MarkdownBlock, OverlayKind, Theme,
    ThemeTokens, PROVIDER_CATALOG, STARTER_PROMPTS,
};

pub const WORKSPACE_TITLE: &str = "Harness — Agentic Workspace";
pub const WORKSPACE_WIDTH: f32 = 1280.0;
pub const WORKSPACE_HEIGHT: f32 = 800.0;

// There is no longer a `T` constant. `ThemeTokens` is read out of the
// operator's config at launch and lives on the workspace as `self.theme`, so the
// native window follows the same `theme` key the web console does. The dark
// palette is the initial value and the answer to an unknown key.
const L: LayoutSpec = LayoutSpec::WEB_PARITY;

/// Band-fill a rectangle with a top-to-bottom gradient.
///
/// The Painter is an immediate-mode CPU rasteriser with flat fills; rather
/// than special-case gradients inside it, the workspace paints N horizontal
/// bands. Only the biggest surfaces bother (canvas, sidebar), and only when
/// the theme actually asked for a gradient.
fn paint_vertical_gradient(painter: &mut Painter, rect: crate::tray::Rect, gradient: &crate::ui_infra::ThemeGradient) {
    const BANDS: usize = 48;
    let lerp = |a: u8, b: u8, t: f32| -> u8 {
        (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8
    };
    let band_h = rect.h / BANDS as f32;
    for band in 0..BANDS {
        let t = band as f32 / (BANDS - 1) as f32;
        let color = [
            lerp(gradient.from[0], gradient.to[0], t),
            lerp(gradient.from[1], gradient.to[1], t),
            lerp(gradient.from[2], gradient.to[2], t),
        ];
        painter.fill_rect_pub(
            crate::tray::Rect {
                x: rect.x,
                y: rect.y + band as f32 * band_h,
                w: rect.w,
                h: band_h + 1.0,
            },
            color,
        );
    }
}

/// A hairline painted from a `border_*` token, its alpha kept.
///
/// The surface edges in this window were five hardcoded greys. A grey is a colour
/// the operator's theme cannot reach: under a light palette a dark edge is a
/// smear, and a custom theme left the dark palette behind. `border_subtle` and
/// `border_card` are what the web paints for the same edges, and a hairline is an
/// alpha rather than an opaque colour - so it composites over whatever is already
/// there, which is also why the dark theme keeps the faint light edge it always
/// had instead of getting a flat grey stripe.
fn paint_hairline(painter: &mut Painter, rect: crate::tray::Rect, rgba: crate::ui_infra::Rgba) {
    painter.fill_rect_alpha_pub(rect, [rgba[0], rgba[1], rgba[2]], rgba[3]);
}

/// A wash of the theme's own ink, derived the way the web derives
/// `--hover-surface` (`color-mix(in srgb, var(--text-primary) 6%, transparent)`).
///
/// A percentage of the ink toward transparent IS an alpha, so one derivation
/// covers both chips this window paints: the hovered row is the 6% wash and the
/// badge behind a label is the 12% one. Both move with the palette, which is what
/// the two fixed greys they replace never did - on a light palette those greys
/// painted dark smears inside the very picker that offers to change the palette.
fn ink_wash(tokens: crate::ui_infra::ThemeTokens, pct: u8) -> crate::ui_infra::Rgba {
    ThemeTokens::rgba(tokens.text_primary, (u32::from(pct) * 255 / 100) as u8)
}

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
    OverlaySearch,
}

/// One section of the Settings hub, mirroring the web's settings nav rail
/// (`src/web/static/index.html`, `.settings-nav-item`).
///
/// The list is the web's, in its order. A section this window cannot edit is
/// still a section: it opens and says what it shows, rather than being absent
/// and making the hub look like it has fewer pages than the console.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSection {
    Memory,
    Providers,
    Appearance,
    Orchestrator,
    Servers,
    Mcp,
    Search,
    Tools,
    Skills,
    Security,
    Accounts,
}

impl SettingsSection {
    /// Every section, in the web's rail order.
    pub const ALL: [SettingsSection; 11] = [
        SettingsSection::Memory,
        SettingsSection::Providers,
        SettingsSection::Appearance,
        SettingsSection::Orchestrator,
        SettingsSection::Servers,
        SettingsSection::Mcp,
        SettingsSection::Search,
        SettingsSection::Tools,
        SettingsSection::Skills,
        SettingsSection::Security,
        SettingsSection::Accounts,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Memory => "Memory",
            Self::Providers => "Providers",
            Self::Appearance => "Appearance",
            Self::Orchestrator => "Orchestrator",
            Self::Servers => "Servers",
            Self::Mcp => "MCP",
            Self::Search => "Search",
            Self::Tools => "Tools",
            Self::Skills => "Skills",
            Self::Security => "Security",
            Self::Accounts => "Accounts",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    /// Step through the rail with wraparound, the web tablist's own order.
    pub fn step(self, forward: bool) -> Self {
        let n = Self::ALL.len();
        let i = self.index();
        Self::ALL[if forward { (i + 1) % n } else { (i + n - 1) % n }]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsHit {
    SessionRow(usize),
    /// One project row in the sidebar. Selecting it switches the active
    /// project through `POST /api/projects/:id/active`, exactly as a click on
    /// the web's project tree does.
    ProjectRow(usize),
    /// The `+` beside PROJECTS: toggles the inline create-project form.
    NewProject,
    /// Commit the inline create-project form (`POST /api/projects`).
    ProjectFormSubmit,
    /// Choose a section of the Settings hub.
    SettingsSection(SettingsSection),
    /// Interface motion level: "full", "reduced" or "disabled".
    SetMotion(String),
    /// Prompt send mode: "queue" or "steer".
    SetSendMode(String),
    /// `config.orchestrator.enabled`.
    ToggleOrchestrator,
    /// `rsi_auto_swarm`: whether a /rsi turn forces swarm mode.
    ToggleRsiAutoSwarm,
    /// `stall_monitor_enabled`.
    ToggleStallMonitor,
    /// Focus the stall monitor's optional model field.
    FocusStallModel,
    /// Fork the conversation in this row. Pushed after the row's own hit so the
    /// reverse scan in `handle_click` resolves to the glyph, not the row.
    SessionRowFork(usize),
    /// Rename the conversation in this row.
    SessionRowRename(usize),
    /// Ask to delete the conversation in this row.
    SessionRowDelete(usize),
    /// Confirm the deletion.
    DeleteConfirm,
    /// Cancel the deletion.
    DeleteCancel,
    /// Commit the rename dialog.
    RenameSave,
    /// Dismiss the rename dialog without saving.
    RenameCancel,
    /// Apply the theme at this index of the shipped catalog.
    /// (src/ui_infra.rs `BUILTIN_THEMES`).
    PickTheme(usize),
    /// Take a staged attachment back off the composer.
    AttachRemove(usize),
    /// Promote the queued prompt with this id to a mid-run steer.
    QueueSteer(String),
    /// Take the queued prompt with this id back out of the queue.
    QueueRemove(String),
    // Rename and delete deliberately NOT declared here yet. A hit variant with
    // no handler is a control that looks clickable and does nothing, which is the
    // bug class this session keeps finding; they land with their own waves.
    //
    // (`NewSession` was here. It had a click arm but nothing ever pushed it -
    // the sidebar's `+` pushes `NewKnowledgeSession` - so the arm was a control
    // that could not be reached. The inverse of a dead hit region, and the same
    // rule: a variant nothing pushes is a variant that exists nowhere.)
    NewKnowledgeSession,
    ToggleSidebar,
    ToggleInspector,
    SwitchInspectorTab(InspectorTab),
    /// Open the sub-conversation of the worker at this index of `subagents`.
    OpenWorker(usize),
    /// Leave the worker sub-conversation and return to the swarm list.
    CloseWorker,
    OpenOverlay(OverlayKind),
    CloseOverlay,
    // (`CommandPalettePickSession` was here. It was the palette's only hit
    // variant while the palette was a conversation filter; the multi-scope
    // launcher resolves through `PickPaletteEntry` instead, which reaches
    // EVERY row of the list rather than sessions alone. A variant nothing
    // pushes is a control that exists in the enum and nowhere else.)
    SelectProviderPreset(usize),
    SelectConnectedProvider(String),
    FocusProviderField(usize),
    SaveProvider,
    StarterPrompt(usize),
    SetVerbosity(VerbosityMode),
    // (`CycleVerbosity` was here, with an arm and no push: the toolbar's
    // verbosity control is `SetVerbosity`, and the palette has its own
    // `PaletteAction::CycleVerbosity`. Removed so the enum names only controls
    // that exist.)
    CycleReasoning,
    TogglePermMode,
    CompactContext,
    StopOrContinue,
    PauseOrResumeGoal,
    ClearGoal,
    JumpLatest,
    ActivityGroup(usize),
    ToolRow { item_idx: usize, tool_idx: usize },
    PermApprove { perm_id: String, always: bool },
    PermDeny(String),
    /// Open or close the full-argument disclosure on this ask.
    PermToggleArgs(String),
    /// Answer an agent-requested mode switch from its dock card.
    ModeSwitchApprove(String),
    ModeSwitchDeny(String),
    ComposerBox,
    /// The queued-prompt tray. Selecting it jumps the stream to the notice
    /// explaining what a queued prompt does, rather than being a dead click.
    QueueTray,
    SendPrompt,
    /// Put the slash command at `idx` of the FILTERED list into the composer.
    SlashOption(usize),
    /// Pick the model at `idx` in the flattened catalogue.
    PickModel(usize),
    /// Run the command-palette entry at `idx` in the FILTERED list.
    PickPaletteEntry(usize),
    /// Open the model picker and load the catalogue for it.
    OpenModelPicker,
    /// Clear the Stats ledger. Client-side only: no command is sent, exactly as
    /// the web's Reset is client-side - but this one clears the session totals
    /// too, where the web's leaves them on screen.
    StatsReset,
    /// Copy this conversation to the OS clipboard as Markdown.
    ///
    /// The native half of the web's export buttons. There is no file-save dialog
    /// in this window and adding a crate to get one is a large price for a small
    /// button, so the clipboard is the delivery - and it collapses the web's two
    /// export buttons into one that works everywhere.
    CopyTranscript,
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

/// One advertised slash command, from `/api/ui/tokens`.
///
/// Owned fields because it arrives over the wire. `name` carries the slash
/// (`/plan`), which is what both the filter and the accept hand back to the
/// composer, so the picker and the typed path land on the same string. Only the
/// fields the row draws are carried: `icon` has no native surface, and `label`
/// (the human title) was never read either - the row shows the command and its
/// description. Holding a wire field with no reader is how a struct grows one
/// it never uses.
#[derive(Debug, Clone)]
pub struct SlashOption {
    pub name: String,
    pub desc: String,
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
        text: String,
        /// What the operator attached to this message.
        ///
        /// Empty content WITH attachments is legal on the server - the guard in
        /// `send_session_message` allows it - so this is not a decoration. Dropping
        /// the field meant a message that was only an attachment vanished from the
        /// native transcript entirely: not shown, not a placeholder, gone.
        attachments: Vec<AttachmentChip>,
    },
    SystemBanner {
        label: String,
        args: String,
    },
    ActivityGroup {
        turn_id: Option<usize>,
        reasoning: String,
        tools: Vec<ActivityTool>,
        /// The router's latest skill pick, folded in as one thinking line.
        /// `None` when this turn was not routed (or after a group is rebuilt).
        routed_skill: Option<String>,
        running: bool,
        expanded: bool,
        user_toggled: bool,
    },
    Assistant {
        turn_id: Option<usize>,
        text: String,
    },
    Permission {
        perm_id: String,
        tool: String,
        description: String,
        /// The one-line human action the ask names: the tool and the first
        /// argument that says what it will touch.
        action: String,
        /// The FULL payload, pretty-printed for the disclosure. At decision
        /// time this is the only surface that has it: PermissionRequested is
        /// emitted before ToolCallStarted, so the tool card does not exist yet.
        args: String,
        /// Whether the disclosure is open.
        args_expanded: bool,
        /// First visible line of an open disclosure taller than its box.
        args_scroll: usize,
        decided: Option<bool>,
        /// "approve & always allow" is a different promise than a one-shot
        /// approval, and a replay must keep the difference (engine/events.rs:31).
        always_allow: bool,
        /// "timeout" or "stopped": neither is a denial (engine/events.rs:37).
        reason: Option<String>,
    },
    Notice {
        is_error: bool,
        text: String,
    },
    /// An agent-requested mode switch: live (buttons) until decided, then the
    /// transcript's one-line record.
    ModeSwitch {
        request_id: String,
        /// "modify" | "normal".
        target_mode: String,
        reason: String,
        decided: Option<bool>,
        /// The mode actually applied, filled by the decided event.
        applied_mode: String,
    },
}

/// One pending ask as the dock paints it: the compact line plus the state of
/// its full-argument disclosure.
#[derive(Debug, Clone)]
struct DockedPermission {
    perm_id: String,
    action: String,
    args: String,
    expanded: bool,
    scroll: usize,
}

/// One pending mode-switch ask as the dock paints it: one row, two answers.
#[derive(Debug, Clone)]
struct DockedModeSwitch {
    request_id: String,
    target_mode: String,
    reason: String,
}

#[derive(Debug, Clone)]
pub enum WorkspaceCmd {    LoadInitial,
    RefreshSessions,
    RefreshInspector {
        tab: InspectorTab,
        session_id: Option<String>,
    },
    LoadAutomations,
    /// Create a project and make it active (`POST /api/projects`), the same
    /// call the web's New Project form makes with `set_active: true`.
    CreateProject { name: String },
    /// Switch the active project (`POST /api/projects/:id/active`).
    SelectProject(String),
    /// Fetch the model catalogue, grouped by provider.
    LoadModelCatalog,
    /// Change the active model. Persisted through `SaveConfigField`, which is why
    /// this is a command rather than a direct field write: the server is the
    /// source of truth and a rejected mode must not look applied.
    SetModel(String),
    SelectSession(String),
    CreateAndSelect {
        initial_prompt: Option<String>,
    },
    SendPrompt {
        session_id: String,
        content: String,
        mode: String,
        /// What the operator attached. The wire shape is
        /// `ChatAttachment` (src/engine/context.rs:35-47): a `kind`, a `name`, a
        /// `mime_type`, a `size_bytes`, and either a `data_url` or a
        /// `text_content`.
        attachments: Vec<crate::engine::context::ChatAttachment>,
    },
    StopSession(String),
    ContinueSession(String),
    CompactSession(String),
    /// Fork a conversation at a turn. The worker opens the fork and refreshes
    /// the list; no new `WorkspaceUpdate` variant is needed because
    /// `attach_session` already emits `SessionOpened`.
    ForkSession {
        session_id: String,
        turn_id: Option<usize>,
    },
    /// Rename a conversation. The server answers 400 on an empty title, so the
    /// UI refuses it before sending and the worker reports the refusal it gets.
    RenameSession { session_id: String, title: String },
    /// Delete a conversation. Unrecoverable server-side, so the UI never sends
    /// this without a confirmation card open.
    DeleteSession(String),
    GoalAction(&'static str),
    ClearGoal,
    DecidePermission {
        perm_id: String,
        approved: bool,
        always_allow: bool,
    },
    /// Answer an agent-requested mode switch (POST the decision endpoint).
    DecideModeSwitch {
        session_id: String,
        request_id: String,
        approved: bool,
    },
    SaveConfigField {
        key: &'static str,
        value: serde_json::Value,
    },
    /// Promote a queued prompt into a mid-run steer. The server answers with the
    /// queue as it now stands, so no read-back command is needed.
    SteerQueued {
        session_id: String,
        queue_id: String,
    },
    /// Take a queued prompt back out of the queue.
    RemoveQueued {
        session_id: String,
        queue_id: String,
    },
    /// Fetch a session's context composition for the breakdown overlay. The id
    /// rides with the command because the worker holds no session state: a
    /// "current session" lookup there would be the window reading a fact it
    /// does not own.
    LoadContextBreakdown { session_id: String },
    /// Load one worker's sub-conversation into the Swarm tab.
    LoadWorkerConversation { session_id: String, sub_id: String },
    /// Post the composer's text to one worker on the swarm board.
    PostWorkerMessage { session_id: String, sub_id: String, content: String },
    SaveAndActivateProvider {
        id: String,
        name: String,
        api_base: String,
        api_key: String,
        default_model: String,
    },
}

/// One provider's models, for the model picker.
///
/// `is_active` was carried here from `/api/models/all` and never read - the
/// picker lists every provider and the highlight starts on the running MODEL,
/// not on a provider badge - so it was a wire field with no reader. Dropped
/// rather than painted: a provider marker nothing asked for is not an
/// improvement, and the struct's whole job is the rows the picker draws.
#[derive(Debug, Clone)]
pub struct ModelGroup {
    pub name: String,
    pub models: Vec<ModelRow>,
}

/// One model in the catalogue.
#[derive(Debug, Clone)]
pub struct ModelRow {
    pub id: String,
    /// The window the PROVIDER reported. `None` when nobody knows - the picker
    /// says "not reported" rather than printing a guess.
    pub max_context_tokens: Option<u64>,
    /// The server's classification (`conversational` / `auxiliary` /
    /// `unknown`). Carried so the picker can drop non-turn models instead of
    /// listing every embedding and generator the provider advertises.
    pub kind: String,
}

#[derive(Debug, Clone)]
pub struct ConnectedProviderInfo {
    pub id: String,
    pub name: String,
    pub api_base: String,
    pub default_model: String,
}


/// One running or finished subagent.
#[derive(Debug, Clone)]
pub struct SubagentRow {
    pub id: String,
    pub role: String,
    /// The task it was handed, truncated to one line.
    pub task: String,
    /// The last `SubagentUpdate` content, truncated to one line. This is the
    /// only live progress a worker reports, and it used to be dropped on
    /// arrival - the row kept a status word and nothing that changed between
    /// spawn and completion.
    pub last: String,
    pub status: String,
    pub success: Option<bool>,
    pub summary: String,
    pub duration_secs: f64,
}

/// One worker's sub-conversation, opened from its row in the Swarm tab.
///
/// There is no room for a second full panel, so the view takes over the Swarm
/// tab body: header, task, timeline and result, with `← Back` (or Escape)
/// returning to the member list. While it is open the composer is the message
/// box - Enter posts to that worker on the swarm board - unless the worker is
/// retired, in which case the view is read-only.
#[derive(Debug, Clone, Default)]
pub struct WorkerConversation {
    pub sub_id: String,
    /// Rows the Swarm tab paints: header, task, one line per timeline entry,
    /// then the result block.
    pub lines: Vec<String>,
    pub loading: bool,
    /// A retired worker's record is history: no message box.
    pub read_only: bool,
}

/// One artifact this turn produced.
///
/// `preview` was stored from the event and never read: the Swarm tab draws the
/// title, kind and path, and a preview is a paragraph that would not fit a row
/// anyway. Dropped rather than kept "for later" - the field's own comment
/// elsewhere in this file says a wire field with no reader is how a struct
/// grows one it never uses.
#[derive(Debug, Clone)]
pub struct ArtifactRow {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub path: String,
}

/// The last `browser_ui` snapshot.
#[derive(Debug, Clone)]
pub struct BrowserRow {
    pub url: String,
    pub title: String,
    pub dom_summary: String,
    pub console_errors: usize,
    pub screenshot: Option<String>,
}

/// One prompt waiting in the steer/queue tray.
#[derive(Debug, Clone)]
pub struct QueueRow {
    pub queue_id: String,
    pub content: String,
    pub position: usize,
}

/// Which group a command-palette entry belongs to.
///
/// The web palette is a multi-scope launcher; the native one filtered
/// conversation titles by substring and offered nothing else. These are the
/// headings that distinguishes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteScope {
    /// A thing the operator can DO to a conversation.
    Action,
    /// A surface to open.
    Config,
    /// A window-level control.
    System,
    /// A conversation to switch to.
    Session,
}

impl PaletteScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::Action => "ACTIONS",
            Self::Config => "CONFIGURATION",
            Self::System => "SYSTEM",
            Self::Session => "CONVERSATIONS",
        }
    }
}

/// What a palette entry does when it runs.
///
/// A plain enum, not a closure: `handle_click` and the Enter key BOTH resolve
/// through indices into one list, and a closure in the entry would either borrow
/// `self` for as long as the list lives or need an `Rc<RefCell<..>>` for a menu.
/// Each variant maps to code that already existed as a click arm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteAction {
    CreateConversation,
    ToggleInspector,
    ToggleSidebar,
    /// Open one of the modal overlays (Providers, ModelPicker, ThemePicker).
    OpenOverlay(OverlayKind),
    /// Switch to this conversation.
    SelectSession(String),
    /// Switch the inspector to this tab, opening it if it was closed.
    InspectorTab(InspectorTab),
    CyclePermissionMode,
    CycleVerbosity,
    CycleReasoning,
    CompactContext,
    StopOrContinue,
    PauseOrResumeGoal,
    ClearGoal,
    JumpLatest,
}

/// One row of the command palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteEntry {
    pub scope: PaletteScope,
    pub label: String,
    /// A second line explaining what the entry does, when it is not obvious.
    pub sub: String,
    /// A short marker drawn at the row's right edge, e.g. "ACTIVE".
    pub badge: Option<String>,
    pub action: PaletteAction,
}

/// How many measured samples the Stats ledger keeps.
///
/// A cap, because the server's history can carry ~1000 of them and a ledger that
/// grows without bound is a ledger that eventually costs more to paint than the
/// frame it is drawn in. The oldest are dropped; the totals are folded BEFORE the
/// drop so session totals stay exact.
pub const STATS_ROW_CAP: usize = 256;

/// One measured model round-trip in the Stats ledger.
///
/// Mirrors the web's per-turn stats row. What it deliberately does NOT claim is a
/// true time-to-first-token: nothing on the wire marks first-token time, so both
/// surfaces measure `prompt tokens between two samples ÷ wall-clock gap`, which is
/// an average over the whole interval (model call, tool run, queueing) - which is
/// why the web relabels its own cell "avg tok/s over N samples" once any data
/// exists, and why this one does too.
#[derive(Debug, Clone, PartialEq)]
pub struct StatsRow {
    /// Cumulative prompt tokens at this sample (the engine's per-run counter).
    pub prompt: usize,
    /// Cumulative completion tokens at this sample.
    pub completion: usize,
    /// Tokens/s over the gap to the previous sample. `None` when there is no
    /// measurable predecessor: the first live sample, a replayed one, or a run
    /// restart. The web shows `'—'` for the same reason.
    pub prefill: Option<u32>,
    /// Tokens/s for completion over the same gap, or backfilled from the turn's
    /// duration at close (see `decode_from_duration`).
    pub decode: Option<u32>,
    /// Whether `decode` was backfilled from `SessionCompleted`'s `duration_secs`
    /// rather than measured between two samples.
    pub decode_from_duration: bool,
    /// Whether this row arrived through a `/history` replay. A replay delivers
    /// every stored sample within milliseconds, so its gap is meaningless.
    pub replay: bool,
    /// `total_steps`, filled in by `SessionCompleted`.
    pub steps: Option<usize>,
}

/// Running totals for the whole session, mirroring the web's `sessionTotals`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatsTotals {
    pub prompt: usize,
    pub completion: usize,
    pub cached: usize,
    /// How many usage samples have been folded in.
    pub model_calls: usize,
    /// How many times the cumulative counter went DOWN - i.e. how many separate
    /// engine runs this session saw.
    pub runs: usize,
}

/// What the operator did, in their words. A timeout and a stop are not
/// denials, and an always-allow is not a plain approval.
///
/// The timeout wording is tied to `PERMISSION_TIMEOUT_SECS`
/// (src/engine/loop_runner.rs), which the web label also names; the native text
/// has no seconds on it, so changing the number there needs no edit here.
fn permission_verdict(decided: Option<bool>, always_allow: bool, reason: Option<&str>) -> &'static str {
    match decided {
        None => "Pending",
        Some(true) => if always_allow { "Approved - always allowed" } else { "Approved" },
        Some(false) => match reason {
            Some("timeout") => "Not answered - timed out",
            Some("stopped") => "Stopped",
            _ => "Denied",
        },
    }
}

/// The one-line human action a permission ask names: the tool and the first
/// argument that says what it will touch. `browser_ui` reads action + target
/// ("browser_ui navigate testgun.html") because either alone is ambiguous.
/// The compact line is the headline; the full payload lives in the card's
/// disclosure, since nothing else on screen has it at decision time.
fn permission_action(tool: &str, args: &serde_json::Value) -> String {
    let pick = |keys: &[&str]| -> String {
        keys.iter()
            .find_map(|k| args.get(*k).and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("")
            .to_string()
    };
    let name = if tool.trim().is_empty() { "tool" } else { tool.trim() };
    if name == "browser_ui" {
        let action = pick(&["action"]);
        let action = if action.is_empty() { "inspect".to_string() } else { action };
        let target = pick(&["url", "selector", "text", "name"]);
        let line = if target.is_empty() {
            format!("{name} {action}")
        } else {
            format!("{name} {action} {target}")
        };
        return compact_line(&line, 88);
    }
    let detail = pick(&[
        "command", "path", "file_path", "query", "pattern", "url", "title", "name", "role", "action",
    ]);
    if detail.is_empty() {
        name.to_string()
    } else {
        compact_line(&format!("{name} {detail}"), 88)
    }
}

/// The FULL payload for the disclosure, pretty-printed so a long command or a
/// nested argument object is readable line by line. Empty for an empty object:
/// there is nothing to disclose.
fn permission_args_json(args: &serde_json::Value) -> String {
    let text = serde_json::to_string_pretty(args).unwrap_or_default();
    if text == "{}" || text == "null" {
        return String::new();
    }
    text
}

/// One line of the disclosure's mono text: the painter's 1.45x line height at
/// 10.5px, used for the wheel's scroll bounds.
const PERM_ARGS_LINE_H: f32 = 16.0;
/// The most the open disclosure grows before it scrolls instead: the ask must
/// not push its own decision buttons off the dock.
const PERM_ARGS_MAX_H: f32 = 96.0;
/// The ask's single row: the action, its payload chevron and the decisions.
const PERM_ROW_H: f32 = 36.0;
/// The dock's count row - the bare count, not a headline.
const PERM_DOCK_HEAD_H: f32 = 16.0;
/// The row's decision buttons, right-aligned. One set of sizes for the dock
/// and the in-stream card so the two cannot drift apart.
const PERM_BTN_H: f32 = 22.0;
const PERM_BTN_DENY_W: f32 = 58.0;
const PERM_BTN_APPROVE_W: f32 = 66.0;
const PERM_BTN_ALWAYS_W: f32 = 92.0;
const PERM_BTN_GAP: f32 = 8.0;
/// The chevron that opens the payload, on the ask row.
const PERM_TOGGLE_W: f32 = 18.0;

/// Height of the open payload box for this width, capped so it scrolls.
fn permission_args_box_height(painter: &mut Painter, args: &str, width: f32) -> f32 {
    let total = painter.measure_wrapped_height_pub(
        args,
        (width - 16.0).max(60.0),
        FontKind::Mono,
        10.5,
        false,
        false,
    );
    (total + 8.0).clamp(28.0, PERM_ARGS_MAX_H)
}

/// Height the payload box adds under the ask row: zero while collapsed - the
/// chevron that opens it lives on the row - and the box plus its gap when open.
fn permission_args_block_height(painter: &mut Painter, args: &str, expanded: bool, width: f32) -> f32 {
    if args.trim().is_empty() || !expanded {
        return 0.0;
    }
    6.0 + permission_args_box_height(painter, args, width)
}

/// The ask row's controls, right-aligned in `card`: Deny, Approve, Always
/// allow, and the payload chevron to their left. One helper so the dock and the
/// in-stream card cannot drift apart - every hit is pushed on the exact rect it
/// paints.
fn permission_row_rects(card: Rect) -> (Rect, Rect, Rect, Rect) {
    let by = card.y + (PERM_ROW_H - PERM_BTN_H) * 0.5;
    let right = card.x + card.w - 8.0;
    let aa = Rect { x: right - PERM_BTN_ALWAYS_W, y: by, w: PERM_BTN_ALWAYS_W, h: PERM_BTN_H };
    let a = Rect {
        x: aa.x - PERM_BTN_GAP - PERM_BTN_APPROVE_W,
        y: by,
        w: PERM_BTN_APPROVE_W,
        h: PERM_BTN_H,
    };
    let d = Rect {
        x: a.x - PERM_BTN_GAP - PERM_BTN_DENY_W,
        y: by,
        w: PERM_BTN_DENY_W,
        h: PERM_BTN_H,
    };
    let toggle = Rect {
        x: d.x - 6.0 - PERM_TOGGLE_W,
        y: card.y + (PERM_ROW_H - PERM_TOGGLE_W) * 0.5,
        w: PERM_TOGGLE_W,
        h: PERM_TOGGLE_W,
    };
    (d, a, aa, toggle)
}

/// The two decisions on a mode-switch row: Deny then Approve, flush right.
fn mode_switch_row_rects(card: Rect) -> (Rect, Rect) {
    let by = card.y + (PERM_ROW_H - PERM_BTN_H) * 0.5;
    let right = card.x + card.w - 8.0;
    let a = Rect {
        x: right - PERM_BTN_APPROVE_W,
        y: by,
        w: PERM_BTN_APPROVE_W,
        h: PERM_BTN_H,
    };
    let d = Rect {
        x: a.x - PERM_BTN_GAP - PERM_BTN_DENY_W,
        y: by,
        w: PERM_BTN_DENY_W,
        h: PERM_BTN_H,
    };
    (d, a)
}

/// The payload chevron on the ask row: a small glyph and its hit on the exact
/// rect it paints, so the target can never outlive what it opens. The shortcut
/// is the whole disclosure - UI3 keeps the full payload reachable, this keeps
/// it out of the default view.
fn paint_permission_args_toggle(
    texts: &mut Vec<StyledTextDraw>,
    hits: &mut Vec<(Rect, WsHit)>,
    theme: &Theme,
    perm_id: &str,
    expanded: bool,
    r: Rect,
) {
    texts.push(StyledTextDraw {
        rect: r,
        text: if expanded { "▾".into() } else { "▸".into() },
        rgb: theme.text_muted,
        centred: true,
        left_pad: 0.0,
        caret_chars: None,
        font: FontKind::Mono,
        size_px: 11.0,
        bold: false,
        italic: false,
        wrap: false,
        clip: None,
    });
    hits.push((r, WsHit::PermToggleArgs(perm_id.to_string())));
}

/// A router-hinted skill: its args carry the router's own marker
/// (`AUTO_ROUTED_SKILL_MARKER`, src/state.rs). Returns the thinking line it
/// folds into the activity group as, or None when this is an explicit /slash
/// command (which keeps its banner) - even one whose args happen to start
/// with "auto", because the operator's words are not the router's marker.
fn routed_skill_line(args: &str, label: &str) -> Option<String> {
    if !args
        .trim()
        .to_ascii_lowercase()
        .starts_with(crate::state::AUTO_ROUTED_SKILL_MARKER)
    {
        return None;
    }
    let pct = args
        .split_once('%')
        .map(|(head, _)| head.trim_end())
        .and_then(|head| head.rsplit(|c: char| !c.is_ascii_digit() && c != '.').next())
        .filter(|n| !n.is_empty());
    let label = if label.trim().is_empty() { "skill" } else { label.trim() };
    Some(match pct {
        Some(n) => format!("thinking · routed skill: {label} ({n}%)"),
        None => format!("thinking · routed skill: {label}"),
    })
}

/// Render a transcript as Markdown.
///
/// The native half of the web's "Export as Markdown" - except it goes to the
/// CLIPBOARD rather than to a file, because the native has no file-save dialog
/// and adding a dependency to get one would be a large price for a small button.
/// What it hands you is plain text that any editor will render.
///
/// LOSSLESS IT IS NOT, and it says so rather than pretending: the transcript is
/// a display model, not an event log. `MessageDelta`s were coalesced into one
/// `Assistant` bubble (delta boundaries gone), tool calls keep a preview rather
/// than their full output, and `self.items` is capped at 400 with the oldest
/// drained - so a long session silently loses its head. A faithful export needs
/// the raw event history retained, which this window does not do yet.
///
/// A free function over the items, so it is testable without a window.
fn render_transcript_markdown(items: &[TranscriptItem]) -> String {
    let mut out = String::new();
    for item in items {
        match item {
            TranscriptItem::User { text, attachments, .. } => {
                out.push_str("## You\n\n");
                if !text.trim().is_empty() {
                    out.push_str(text.trim());
                    out.push_str("\n\n");
                }
                if !attachments.is_empty() {
                    let names: Vec<String> =
                        attachments.iter().map(|a| format!("`{}`", a.name)).collect();
                    out.push_str(&format!("Attached: {}\n\n", names.join(", ")));
                }
            }
            TranscriptItem::Assistant { text, .. } => {
                out.push_str("## Assistant\n\n");
                out.push_str(text.trim());
                out.push_str("\n\n");
            }
            TranscriptItem::ActivityGroup { reasoning, tools, .. } => {
                let mut parts: Vec<String> = Vec::new();
                if !reasoning.trim().is_empty() {
                    parts.push(format!("_Reasoning:_ {}", reasoning.trim().replace('\n', " ")));
                }
                for t in tools {
                    let mark = match t.success {
                        Some(true) => "ok",
                        Some(false) => "failed",
                        None => "running",
                    };
                    let ms = if t.duration_ms > 0 {
                        format!(" ({}ms)", t.duration_ms)
                    } else {
                        String::new()
                    };
                    parts.push(format!("- `{}` — {}{}", t.tool, mark, ms));
                }
                if !parts.is_empty() {
                    out.push_str("### Activity\n\n");
                    out.push_str(&parts.join("\n"));
                    out.push_str("\n\n");
                }
            }
            TranscriptItem::SystemBanner { label, args, .. } => {
                out.push_str(&format!("**{label}** `{args}`\n\n"));
            }
            TranscriptItem::Permission { tool, description, decided, always_allow, reason, .. } => {
                // Same words as the card, sentence-cased for the export line.
                let verdict = permission_verdict(*decided, *always_allow, reason.as_deref());
                let verdict = verdict[..1].to_lowercase() + &verdict[1..];
                out.push_str(&format!("> Permission `{tool}` — {verdict}: {description}\n\n"));
            }
            TranscriptItem::ModeSwitch {
                target_mode,
                reason,
                decided,
                applied_mode,
                ..
            } => {
                let target = if target_mode.eq_ignore_ascii_case("modify") { "Modify" } else { "Normal" };
                match decided {
                    Some(true) => {
                        let applied = if applied_mode.is_empty() {
                            target.to_string()
                        } else if applied_mode.eq_ignore_ascii_case("modify") {
                            "Modify".to_string()
                        } else {
                            "Normal".to_string()
                        };
                        out.push_str(&format!("> Mode switch approved - {applied}\n\n"));
                    }
                    Some(false) => out.push_str("> Mode switch denied\n\n"),
                    None => out.push_str(&format!(
                        "> Mode switch requested -> {target}{}\n\n",
                        if reason.trim().is_empty() {
                            String::new()
                        } else {
                            format!(": {}", reason.trim())
                        }
                    )),
                }
            }
            TranscriptItem::Notice { is_error, text } => {
                let tag = if *is_error { "Error" } else { "Note" };
                out.push_str(&format!("*{tag}: {text}*\n\n"));
            }
        }
    }
    if out.trim().is_empty() {
        return String::new();
    }
    out.trim_end().to_string()
}

/// Put `text` on the OS clipboard.
///
/// Through PowerShell `Set-Clipboard`, fed on STDIN rather than through argv.
/// argv is the trap: the tray's own `copy_via_clip` shells out to
/// `echo {text} | clip`, which is fine for a 24-digit owner code and unusable for
/// a transcript - a newline ends the `echo`, a backtick starts a PowerShell
/// substitution, and `|` would end the pipeline. Stdin has no such alphabet.
///
/// No clipboard crate: this is one dependency avoided, and the call is made from
/// a place that already shells out for a paste.
fn copy_to_clip(text: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut child = Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                // The InputEncoding line is not decoration: `[Console]::In` decodes
                // with the console's OWN code page by default, which on a
                // non-English Windows install is an OEM code page and not UTF-8 -
                // so a transcript's em dash would come out as two replacement
                // characters and nobody would notice until they pasted it. Pinned
                // explicitly so the bytes this function writes are the bytes the
                // clipboard holds, on every locale.
                "[Console]::InputEncoding = [System.Text.Encoding]::UTF8; $t = [Console]::In.ReadToEnd(); Set-Clipboard -Value $t",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("powershell is not available: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(text.as_bytes())
                .map_err(|e| format!("could not write to the clipboard pipe: {e}"))?;
        }
        let status = child
            .wait()
            .map_err(|e| format!("the clipboard call did not finish: {e}"))?;
        if !status.success() {
            return Err("the clipboard command failed".into());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        Err("no clipboard on this platform".into())
    }
}

/// The previous sample, held only to measure the next gap.
///
/// Only the two counters the restart rule needs. `cached` is deliberately absent:
/// it is monotonically max'd into the totals and never compared, so holding it
/// here would be a field with no reader.
struct UsageSample {
    prompt: usize,
    completion: usize,
    at: std::time::Instant,
}

/// Fold one usage sample into the ledger.
///
/// A FREE function, so the rate arithmetic is testable with an exact `gap_secs`
/// instead of a wall clock - the alternative is a test that passes because it was
/// slow. Mirrors the web's `recordTurnStats`:
///
/// - **the restart rule.** A sample whose counters are LOWER than the previous
///   one means a new engine run started, so the new sample counts WHOLE rather
///   than as a delta. (Same rule, same reason, as the web.)
/// - **the rates.** `Some` only when there is a positive gap, the run did not
///   restart, and this is not a replay - otherwise `None`, which renders as `—`.
/// - **the cap.** Oldest rows drop past `STATS_ROW_CAP`; totals are folded first,
///   so they stay exact.
fn fold_usage_sample(
    totals: &mut StatsTotals,
    last: Option<&UsageSample>,
    rows: &mut Vec<StatsRow>,
    prompt: usize,
    completion: usize,
    cached: usize,
    gap_secs: f64,
    replay: bool,
) {
    let same_run = match last {
        Some(prev) => prompt >= prev.prompt && completion >= prev.completion,
        None => false,
    };
    if !same_run {
        totals.runs += 1;
    }
    let d_prompt = if same_run {
        prompt - last.map(|p| p.prompt).unwrap_or(0)
    } else {
        prompt
    };
    let d_completion = if same_run {
        completion - last.map(|p| p.completion).unwrap_or(0)
    } else {
        completion
    };
    totals.prompt += d_prompt;
    totals.completion += d_completion;
    totals.cached = cached.max(totals.cached);
    totals.model_calls += 1;

    // The rates are per-gap, so a zero gap is not "infinitely fast" - it is
    // unmeasured. A replay's gap is always ~0 and must never divide.
    let measurable = gap_secs > 0.0 && same_run && !replay;
    let prefill = if measurable {
        Some((d_prompt as f64 / gap_secs).round() as u32)
    } else {
        None
    };
    let decode = if measurable {
        Some((d_completion as f64 / gap_secs).round() as u32)
    } else {
        None
    };
    rows.push(StatsRow {
        prompt,
        completion,
        prefill,
        decode,
        decode_from_duration: false,
        replay,
        steps: None,
    });
    if rows.len() > STATS_ROW_CAP {
        rows.drain(0..rows.len() - STATS_ROW_CAP);
    }
}

/// One attachment, as the native transcript holds it.
///
/// The DISPLAY fields only. The payload (`data_url`, `text_content`) is not
/// carried: `Painter` cannot blit an image (its entire public surface is rects,
/// rounded rects, circles, triangles, lines, a glow and four vector icons - see
/// `src/tray.rs:6466-6939`), so a thumbnail is impossible, and holding a base64
/// blob in UI state to render a filename would be a memory leak with no reader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentChip {
    pub name: String,
    pub kind: String,
    pub mime_type: String,
    pub size_bytes: usize,
}

/// One project in the sidebar rail, from `GET /api/projects`.
///
/// The display fields only: the defaults block carries credentials the rail
/// never draws, and the path is kept because a row's tooltip is the only place
/// the folder is named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectInfo {
    pub id: String,
    pub name: String,
    /// The server's own answer for which project is active, not a local guess.
    pub is_active: bool,
    pub session_count: usize,
}

#[derive(Debug, Clone)]
pub enum WorkspaceUpdate {
    Sessions(Vec<SessionInfo>),
    /// The project rail, re-read after any project action.
    Projects(Vec<ProjectInfo>),
    ConfigSnapshot {
        goal: String,
        goal_status: String,
        goal_note: String,
        model: String,
        reasoning_effort: String,
        verbosity: String,
        permission_mode: String,
    send_mode: String,
        /// Interface motion level, for the Appearance section.
        ui_motion: String,
        /// `config.orchestrator.enabled`.
        orchestrator_enabled: bool,
        /// `rsi_auto_swarm`.
        rsi_auto_swarm: bool,
        /// `stall_monitor_enabled` and its optional model.
        stall_monitor_enabled: bool,
        stall_monitor_model: String,
        /// The theme NAME, for the settings surface to show.
        theme: String,
        /// The theme RESOLVED, builtin or custom, with its gradients. The name
        /// alone is not enough any more: a pasted theme has no name the builtin
        /// catalog knows, and resolving it on the window would mean the window
        /// reading the config twice with two different rules.
        theme_palette: Theme,
        sandbox_root: String,
        providers: Vec<ConnectedProviderInfo>,
    },
    GoalChanged(String),
    GoalStatusChanged {
        goal: String,
        status: String,
        note: String,
    },
    /// The server echoed back a permission mode it actually accepted.
    ///
    /// The native window used to set the mode through a whole-config snapshot,
    /// which the server deliberately ignores - so the pill changed and the
    /// policy did not. It goes through the dedicated endpoint now, and this
    /// carries the mode the SERVER chose, not the one the operator clicked.
    PermissionModeChanged(String),
    InspectorSwarm(Vec<String>),
    InspectorFiles(Vec<String>),
    InspectorTools(Vec<String>),
    AutomationsList(Vec<String>),
    /// A queue action finished, so the tray accepts clicks again. `None` clears
    /// every row; `Some(id)` clears only that row's.
    QueueBusy(Option<String>),
    /// The words of a promoted steer, drawn because the server never echoes a
    /// steer with a UserMessage event.
    SteeredWords(String),
    /// The context composition of the active session: one row per bucket, the
    /// same numbers `GET /api/sessions/:id/context` answers the web ring with.
    ContextBreakdown {
        session_id: String,
        /// (bucket label, estimated tokens, message count), in the server's
        /// order: system, skills, user, assistant, tool.
        buckets: Vec<(String, usize, usize)>,
        total_tokens: usize,
        message_count: usize,
    },
    /// The model catalogue, grouped by provider.
    ModelCatalog(Vec<ModelGroup>),
    /// One worker's sub-conversation, as rows the Swarm tab paints. `sub_id`
    /// lets the window drop an answer for a worker it no longer shows.
    WorkerView {
        sub_id: String,
        lines: Vec<String>,
        read_only: bool,
    },    /// The slash commands the manifest advertises. The same list the browser's
    /// picker is fed from, so the two surfaces cannot drift apart on which
    /// commands exist.
    SlashOptions(Vec<SlashOption>),
    /// The resolved design half of the live theme, from `/api/ui/tokens`.
    /// The palette already arrives through the config; this is the shape,
    /// rhythm, voice, elevation and surface finish the browser got, so the
    /// window cannot paint a different design than the page.
    Design(crate::ui_infra::ThemeDesign),
    /// The model the SERVER accepted, after a switch.
    ModelApplied(String),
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

    /// A link with no worker behind it, for tests that feed updates in.
    ///
    /// Returns the link plus the sender the test writes updates into; there is
    /// no thread and no network, so `drain_updates` is exercised with the real
    /// match arms and nothing else.
    #[cfg(test)]
    pub fn test_channels() -> (Self, Sender<WorkspaceUpdate>) {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkspaceCmd>();
        let (upd_tx, upd_rx) = mpsc::channel::<WorkspaceUpdate>();
        std::mem::forget(cmd_rx);
        (Self { cmd_tx, upd_rx }, upd_tx)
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
                fetch_slash_options(&client, &base, &emit).await;
                fetch_projects(&client, &base, &emit).await;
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
                // A project can be switched or deleted from another surface,
                // and the rail must not outlive that.
                fetch_projects(&client, &base, &emit).await;
            }
            WorkspaceCmd::RefreshInspector { tab, session_id } => match tab {
                InspectorTab::Swarm => {
                    let Some(sid) = session_id else {
                        emit(WorkspaceUpdate::InspectorSwarm(vec![empty_state_row(
                            "Open or start a session to inspect the Swarm board.",
                            None,
                        )]));
                        continue;
                    };
                    if let Ok(resp) = client
                        .get(format!("{base}/api/sessions/{sid}/swarm"))
                        .send()
                        .await
                    {
                        if let Ok(v) = resp.json::<serde_json::Value>().await {
                            let mut lines = Vec::new();
                            let title = v
                                .get("title")
                                .and_then(|x| x.as_str())
                                .filter(|s| !s.is_empty())
                                .unwrap_or("Background Swarm");
                            lines.push(format!("Title: {title}"));
                            if let Some(arr) = v.get("agents").and_then(|a| a.as_array()) {
                                lines.push(format!("Members ({}):", arr.len()));
                                for a in arr.iter().take(12) {
                                    let role = a.get("role").and_then(|x| x.as_str()).unwrap_or("agent");
                                    let status = a.get("status").and_then(|x| x.as_str()).unwrap_or("?");
                                    lines.push(format!("  • {role} [{status}]"));
                                }
                            }
                            if let Some(msgs) = v.get("messages").and_then(|m| m.as_array()) {
                                lines.push(format!("Board ({} posts):", msgs.len()));
                                for m in msgs.iter().rev().take(10) {
                                    let from = m.get("from").and_then(|x| x.as_str()).unwrap_or("?");
                                    let body = m.get("content").and_then(|x| x.as_str()).unwrap_or("");
                                    lines.push(format!("  {from}: {}", compact_line(body, 64)));
                                }
                            }
                            emit(WorkspaceUpdate::InspectorSwarm(lines));
                        }
                    }
                }
                InspectorTab::Files => {
                    if let Ok(resp) = client.get(format!("{base}/api/workspace/tree")).send().await {
                        if let Ok(v) = resp.json::<serde_json::Value>().await {
                            let mut lines = Vec::new();
                            collect_tree_lines(&v, 0, &mut lines, 42);
                            if lines.is_empty() {
                                lines.push(empty_state_row("No files in the workspace yet.", None));
                            }
                            emit(WorkspaceUpdate::InspectorFiles(lines));
                        }
                    }
                }
                InspectorTab::Tools => {
                    if let Ok(resp) = client.get(format!("{base}/api/tools")).send().await {
                        if let Ok(arr) = resp.json::<Vec<serde_json::Value>>().await {
                            let mut lines = Vec::new();
                            for item in arr.iter().take(32) {
                                let name = item.get("name").and_then(|x| x.as_str()).unwrap_or("tool");
                                let perm = item
                                    .get("permission_level")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("read_only");
                                lines.push(format!("• {name}  [{perm}]"));
                            }
                            if lines.is_empty() {
                                lines.push(empty_state_row("No tools are available in this workspace.", None));
                            }
                            emit(WorkspaceUpdate::InspectorTools(lines));
                        }
                    }
                }
                // Stats is READ-ONLY and LOCAL: every number it shows arrives on
                // the session's own event stream and is folded by `apply_event`,
                // so there is nothing to fetch. This arm exists because
                // `SwitchInspectorTab` still sends `RefreshInspector` - without
                // it the worker would have no match for a command the window
                // really sends.
                InspectorTab::Stats => {}
            },
            WorkspaceCmd::LoadModelCatalog => {
                // `/api/models/all` is grouped by PROVIDER, not flat, so the
                // picker has to be too: an operator managing two providers needs
                // to see whose model they are choosing.
                if let Ok(resp) = client.get(format!("{base}/api/models/all")).send().await {
                    if let Ok(groups) = resp.json::<Vec<serde_json::Value>>().await {
                        let mut catalog: Vec<ModelGroup> = Vec::new();
                        for g in &groups {
                            let name = g
                                .get("provider_name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("provider")
                                .to_string();
                            let models: Vec<ModelRow> = g
                                .get("models")
                                .and_then(|v| v.as_array())
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|m| {
                                            Some(ModelRow {
                                                id: m.get("id")?.as_str()?.to_string(),
                                                // The window the provider reported, or
                                                // nothing. Never a guess: the web
                                                // picker prints "not reported" for
                                                // null, and a native one that
                                                // invents 128k would be lying.
                                                max_context_tokens: m
                                                    .get("max_context_tokens")
                                                    .and_then(|v| v.as_u64()),
                                                // The server's kind, kept so the
                                                // picker can drop auxiliary rows;
                                                // an absent kind reads unknown,
                                                // which stays listed.
                                                kind: m
                                                    .get("kind")
                                                    .and_then(|v| v.as_str())
                                                    .unwrap_or("unknown")
                                                    .to_string(),
                                            })
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            if !models.is_empty() {
                                catalog.push(ModelGroup { name, models });
                            }
                        }
                        emit(WorkspaceUpdate::ModelCatalog(catalog));
                    }
                }
            }
            WorkspaceCmd::SetModel(model) => {
                // `POST /api/config` with the whole snapshot is the only route the
                // web console's model switcher uses, and this mirrors it. The
                // response is read, not discarded: a 409 means another surface
                // moved first, and a discarded response would let the pill show a
                // model that was never applied.
                let cfg_url = format!("{base}/api/config");
                if let Ok(resp) = client.get(&cfg_url).send().await {
                    if let Ok(mut cfg) = resp.json::<serde_json::Value>().await {
                        cfg["model"] = serde_json::json!(model);
                        match client.post(&cfg_url).json(&cfg).send().await {
                            Ok(r) if r.status().is_success() => {
                                // Read the server's echo rather than trusting the click.
                                if let Ok(body) = r.json::<serde_json::Value>().await {
                                    let applied = body
                                        .get("model")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or(&model)
                                        .to_string();
                                    emit(WorkspaceUpdate::ModelApplied(applied));
                                }
                            }
                            Ok(r) => {
                                let status = r.status();
                                let txt = r.text().await.unwrap_or_default();
                                emit(WorkspaceUpdate::ErrorNote(format!(
                                    "Could not change the model (HTTP {status}): {txt}"
                                )));
                            }
                            Err(e) => emit(WorkspaceUpdate::ErrorNote(format!(
                                "Could not change the model: {e}"
                            ))),
                        }
                    }
                }
            }
            WorkspaceCmd::CreateProject { name } => {
                // The web's inline creator sends a name, a workspace path and
                // `set_active: true`. The path default is the same one it
                // builds: `projects\<slug>`, which the server resolves against
                // its own working directory and confines to the operator floor.
                let name = name.trim().to_string();
                if name.is_empty() {
                    emit(WorkspaceUpdate::ErrorNote(
                        "A project needs a name - type one first.".to_string(),
                    ));
                } else {
                    let slug: String = name
                        .to_lowercase()
                        .chars()
                        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
                        .collect::<String>()
                        .split('-')
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("-");
                    let folder = if slug.is_empty() { "workspace".to_string() } else { slug };
                    let url = format!("{base}/api/projects");
                    let body = serde_json::json!({
                        "name": name,
                        "path": format!("projects/{folder}"),
                        "set_active": true,
                    });
                    match client.post(&url).json(&body).send().await {
                        Ok(resp) if resp.status().is_success() => {
                            emit(WorkspaceUpdate::StatusNote(format!("Created project {name}")));
                            fetch_projects(&client, &base, &emit).await;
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
                        Ok(resp) => {
                            let txt = resp.text().await.unwrap_or_default();
                            emit(WorkspaceUpdate::ErrorNote(format!(
                                "Could not create the project: {txt}"
                            )));
                        }
                        Err(e) => emit(WorkspaceUpdate::ErrorNote(format!(
                            "Create project failed: {e}"
                        ))),
                    }
                }
            }
            WorkspaceCmd::SelectProject(id) => {
                let url = format!("{base}/api/projects/{id}/active");
                match client.post(&url).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        fetch_projects(&client, &base, &emit).await;
                        // The conversation list is project-scoped server-side,
                        // so the switch is only complete once it is re-read and
                        // the first conversation of the new project is opened.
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
                    Ok(resp) => {
                        let txt = resp.text().await.unwrap_or_default();
                        emit(WorkspaceUpdate::ErrorNote(format!(
                            "Could not switch project: {txt}"
                        )));
                    }
                    Err(e) => emit(WorkspaceUpdate::ErrorNote(format!(
                        "Switch project failed: {e}"
                    ))),
                }
            }
            WorkspaceCmd::LoadAutomations => {
                if let Ok(resp) = client.get(format!("{base}/api/automations")).send().await {
                    if let Ok(arr) = resp.json::<Vec<serde_json::Value>>().await {
                        let mut lines = Vec::new();
                        for a in arr.iter().take(20) {
                            let name = a.get("name").and_then(|x| x.as_str()).unwrap_or("automation");
                            let trigger = a.get("trigger").and_then(|x| x.as_str()).unwrap_or("manual");
                            let enabled = a.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true);
                            lines.push(format!(
                                "{}  •  {}  ({})",
                                if enabled { "ON " } else { "OFF" },
                                name,
                                trigger
                            ));
                        }
                        if lines.is_empty() {
                            // Native lists automations and does not create them,
                            // so the row carries the reason and no action: an
                            // action that only exists on the web console is not
                            // an action this surface can offer.
                            lines.push(empty_state_row("No automations yet.", None));
                        }
                        emit(WorkspaceUpdate::AutomationsList(lines));
                    }
                }
            }
            WorkspaceCmd::SteerQueued {
                session_id,
                queue_id,
            } => {
                let url = format!("{base}/api/sessions/{session_id}/queue/{queue_id}/steer");
                match client.post(&url).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        // NO read-back here: the server emits its own QueueUpdated
                        // into the session's event stream, which the worker already
                        // follows, so the tray repaints from the server's list
                        // rather than from a guessed copy of this response.
                        //
                        // The WORDS do need drawing, though: a steer is the one
                        // send the server never echoes with a UserMessage event,
                        // so without this the operator's own words exist only in
                        // the model's context. This is the native half of the
                        // web's steer bubble.
                        if let Ok(body) = resp.json::<serde_json::Value>().await {
                            if let Some(content) = body.get("content").and_then(|c| c.as_str()) {
                                emit(WorkspaceUpdate::SteeredWords(content.to_string()));
                            }
                        }
                        emit(WorkspaceUpdate::StatusNote("Prompt promoted to steer".to_string()));
                    }
                    Ok(resp) => {
                        let txt = resp.text().await.unwrap_or_default();
                        emit(WorkspaceUpdate::ErrorNote(format!(
                            "Could not steer the queued prompt: {txt}"
                        )));
                    }
                    Err(e) => emit(WorkspaceUpdate::ErrorNote(format!(
                        "Steer request failed: {e}"
                    ))),
                }
                emit(WorkspaceUpdate::QueueBusy(None));
            }
            WorkspaceCmd::RemoveQueued {
                session_id,
                queue_id,
            } => {
                let url = format!("{base}/api/sessions/{session_id}/queue/{queue_id}");
                match client.delete(&url).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        // Ditto: the server's own QueueUpdated arrives on the
                        // stream this worker already follows.
                        emit(WorkspaceUpdate::StatusNote("Prompt taken out of the queue".to_string()));
                    }
                    Ok(resp) => {
                        let txt = resp.text().await.unwrap_or_default();
                        emit(WorkspaceUpdate::ErrorNote(format!(
                            "Could not remove the queued prompt: {txt}"
                        )));
                    }
                    Err(e) => emit(WorkspaceUpdate::ErrorNote(format!(
                        "Remove request failed: {e}"
                    ))),
                }
                emit(WorkspaceUpdate::QueueBusy(None));
            }
            WorkspaceCmd::LoadContextBreakdown { session_id } => {
                let sid = session_id;
                let url = format!("{base}/api/sessions/{sid}/context");
                match client.get(&url).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        let body = resp.json::<serde_json::Value>().await.unwrap_or_default();
                        let mut buckets = Vec::new();
                        if let Some(arr) = body.get("buckets").and_then(|b| b.as_array()) {
                            for row in arr {
                                let label = row
                                    .get("bucket")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("other")
                                    .to_string();
                                let toks = row.get("tokens").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                                let msgs = row.get("messages").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                                buckets.push((label, toks, msgs));
                            }
                        }
                        emit(WorkspaceUpdate::ContextBreakdown {
                            session_id: sid,
                            buckets,
                            total_tokens: body
                                .get("estimated_tokens")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0) as usize,
                            message_count: body
                                .get("message_count")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0) as usize,
                        });
                    }
                    Ok(resp) => {
                        let txt = resp.text().await.unwrap_or_default();
                        emit(WorkspaceUpdate::ErrorNote(format!(
                            "Could not read this conversation's context: {txt}"
                        )));
                    }
                    Err(e) => emit(WorkspaceUpdate::ErrorNote(format!("Context request failed: {e}"))),
                }
            }
            WorkspaceCmd::LoadWorkerConversation { session_id, sub_id } => {
                let (lines, read_only) =
                    fetch_worker_conversation(&client, &base, &session_id, &sub_id).await;
                emit(WorkspaceUpdate::WorkerView { sub_id, lines, read_only });
            }
            WorkspaceCmd::PostWorkerMessage { session_id, sub_id, content } => {
                let url = format!("{base}/api/sessions/{session_id}/swarm/post");
                let sent = client
                    .post(&url)
                    .json(&serde_json::json!({
                        "sender": "user",
                        "target": sub_id,
                        "content": content,
                    }))
                    .send()
                    .await;
                match sent {
                    Ok(resp) if resp.status().is_success() => {
                        // Re-read through the same path the open used, so the
                        // posted line appears in the view it was typed into.
                        let (lines, read_only) =
                            fetch_worker_conversation(&client, &base, &session_id, &sub_id).await;
                        emit(WorkspaceUpdate::WorkerView { sub_id, lines, read_only });
                    }
                    Ok(resp) => emit(WorkspaceUpdate::ErrorNote(format!(
                        "Could not message @{sub_id}: HTTP {}",
                        resp.status()
                    ))),
                    Err(e) => emit(WorkspaceUpdate::ErrorNote(format!(
                        "Message request failed: {e}"
                    ))),
                }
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
                mode,
                attachments,
            } => {
                let url = format!("{base}/api/sessions/{session_id}/message");
                // The attachments field is the wire half of the parity gap. The
                // native POST omitted it entirely, so a message the operator
                // attached something to arrived at the server with nothing on it.
                //
                // `skip_serializing_if = "Vec::is_empty"` on the server's struct
                // means an empty vec is simply absent from the JSON, which is
                // exactly the pre-fix shape - so this is a strict addition with no
                // behaviour change for the attachment-free case.
                let mut body = serde_json::json!({
                    "content": content,
                    "mode": if mode.is_empty() { "queue".to_string() } else { mode.clone() }
                });
                if !attachments.is_empty() {
                    body["attachments"] = serde_json::to_value(&attachments).unwrap_or(serde_json::json!([]));
                }
                // The slash fields. The native POST carried `content` and `mode`
                // only, so a `/plan` the operator typed - or picked from the new
                // picker - arrived as plain TEXT and was answered as an unknown
                // command. `SendMessageRequest` already accepts both (it is how
                // the browser posts the same prompt), so this is wire shape, not
                // a server change.
                //
                // `content` stays as typed: the server's explicit path validates
                // the command against the same builtin and skill lists the typed
                // path uses and falls back to an ordinary message for a name it
                // does not know, which is where `/usr/local/bin` belongs.
                if let Some((cmd, args)) = split_slash_prompt(&content) {
                    body["slash_command"] = serde_json::json!(cmd);
                    body["slash_args"] = serde_json::json!(args);
                }
                match client
                    .post(&url)
                    .json(&body)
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
            WorkspaceCmd::ForkSession {
                session_id,
                turn_id,
            } => {
                // POST /api/sessions/:id/fork answers {session_id, title, project_id}.
                // The new id is what gets opened, so the operator lands IN the fork
                // rather than having to find it in a refreshed list.
                let url = format!("{base}/api/sessions/{session_id}/fork");
                let mut body = serde_json::json!({});
                if let Some(t) = turn_id {
                    body["turn_id"] = serde_json::json!(t);
                }
                match client.post(&url).json(&body).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        let fork_id = resp
                            .json::<serde_json::Value>()
                            .await
                            .ok()
                            .and_then(|v| v.get("session_id").and_then(|x| x.as_str()).map(str::to_string));
                        match fork_id {
                            Some(new_id) => {
                                // Attach first, so the fork's transcript is streaming
                                // before the sidebar redraws and highlights it.
                                attach_session(
                                    &client,
                                    &base,
                                    &new_id,
                                    &mut sse_abort,
                                    upd_tx.clone(),
                                    wake.clone(),
                                )
                                .await;
                                fetch_sessions_list(&client, &base, &emit).await;
                            }
                            None => emit(WorkspaceUpdate::ErrorNote(
                                "Fork succeeded but the server named no new session.".to_string(),
                            )),
                        }
                    }
                    Ok(resp) => {
                        let txt = resp.text().await.unwrap_or_default();
                        emit(WorkspaceUpdate::ErrorNote(format!("Fork failed: {txt}")));
                    }
                    Err(e) => emit(WorkspaceUpdate::ErrorNote(format!("Fork error: {e}"))),
                }
            }
WorkspaceCmd::RenameSession { session_id, title } => {
                // PATCH /api/sessions/:id with {"title": ...}. The server trims
                // and refuses an empty title with 400, so a blank field is caught
                // here rather than sent.
                if title.trim().is_empty() {
                    emit(WorkspaceUpdate::ErrorNote(
                        "A conversation needs a name - type one first.".to_string(),
                    ));
                    return;
                }
                let url = format!("{base}/api/sessions/{session_id}");
                let body = serde_json::json!({ "title": title.trim() });
                match client.patch(&url).json(&body).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        emit(WorkspaceUpdate::StatusNote("Renamed".to_string()));
                        // One call, and the sidebar redraws from it: there is no
                        // chained-refresh pattern here, `Sessions` IS the refresh.
                        fetch_sessions_list(&client, &base, &emit).await;
                    }
                    Ok(resp) => {
                        let txt = resp.text().await.unwrap_or_default();
                        emit(WorkspaceUpdate::ErrorNote(format!("Rename failed: {txt}")));
                    }
                    Err(e) => emit(WorkspaceUpdate::ErrorNote(format!("Rename error: {e}"))),
                }
            }
WorkspaceCmd::DeleteSession(session_id) => {
                let url = format!("{base}/api/sessions/{session_id}");
                // DELETE, and the status code is READ. `Ok(_)` without a check
                // would let a 404 read as a successful deletion of a session that
                // is still there - the failure mode the StopSession arm has.
                match client.delete(&url).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        emit(WorkspaceUpdate::StatusNote("Conversation deleted".to_string()));
                        fetch_sessions_list(&client, &base, &emit).await;
                    }
                    Ok(resp) => {
                        let txt = resp.text().await.unwrap_or_default();
                        emit(WorkspaceUpdate::ErrorNote(format!("Delete failed: {txt}")));
                    }
                    Err(e) => emit(WorkspaceUpdate::ErrorNote(format!("Delete error: {e}"))),
                }
            }
            WorkspaceCmd::GoalAction(action) => {
                let url = format!("{base}/api/goal");
                match client
                    .post(&url)
                    .json(&serde_json::json!({ "action": action }))
                    .send()
                    .await
                {
                    Ok(resp) if resp.status().is_success() => {
                        let val = resp.json::<serde_json::Value>().await.unwrap_or_default();
                        let goal = val.get("goal").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let status = val.get("goal_status").and_then(|v| v.as_str()).unwrap_or(action).to_string();
                        let note = val.get("note").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        emit(WorkspaceUpdate::GoalStatusChanged { goal, status, note });
                    }
                    Ok(resp) => {
                        let txt = resp.text().await.unwrap_or_default();
                        emit(WorkspaceUpdate::ErrorNote(format!("Goal action failed: {txt}")));
                    }
                    Err(e) => emit(WorkspaceUpdate::ErrorNote(format!("Goal error: {e}"))),
                }
            }
            WorkspaceCmd::ClearGoal => {
                let url = format!("{base}/api/goal");
                match client
                    .post(&url)
                    .json(&serde_json::json!({ "action": "clear" }))
                    .send()
                    .await
                {
                    Ok(resp) if resp.status().is_success() => {
                        emit(WorkspaceUpdate::GoalStatusChanged {
                            goal: String::new(),
                            status: String::new(),
                            note: String::new(),
                        });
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
            WorkspaceCmd::DecideModeSwitch {
                session_id,
                request_id,
                approved,
            } => {
                let url = format!(
                    "{base}/api/sessions/{session_id}/mode-switch/{request_id}/decision"
                );
                match client
                    .post(&url)
                    .json(&serde_json::json!({ "approved": approved }))
                    .send()
                    .await
                {
                    Ok(resp) if resp.status().is_success() => {
                        emit(WorkspaceUpdate::StatusNote(if approved {
                            "Mode switch approved".to_string()
                        } else {
                            "Mode switch denied".to_string()
                        }));
                    }
                    Ok(resp) => {
                        let txt = resp.text().await.unwrap_or_default();
                        emit(WorkspaceUpdate::ErrorNote(format!(
                            "Mode switch decision failed: {txt}"
                        )));
                    }
                    Err(e) => emit(WorkspaceUpdate::ErrorNote(format!(
                        "Mode switch decision error: {e}"
                    ))),
                }
            }
            WorkspaceCmd::SaveConfigField { key, value } => {
                // The permission mode does NOT go through `/api/config`.
                //
                // `merge_config_update` restores `existing.permissions` over the
                // snapshot - deliberately, because honouring a client-supplied
                // `permissions` block in a whole-config POST would let one request
                // turn the entire harness into auto-approve for every tool. So this
                // used to write `permissions.mode` into the snapshot, POST it, get a
                // 200 back, and change NOTHING: the native pill offered three modes
                // and all three were Safe, exactly the bug the web console already
                // fixed and documented (`app.js:12011-12044`).
                //
                // The dedicated endpoint is the supported path, and it is the one
                // the web console uses. POST the same shape there instead.
                if key == "permissions_mode" {
                    let url = format!("{base}/api/security/permissions");
                    match client
                        .post(&url)
                        .json(&serde_json::json!({ "mode": value }))
                        .send()
                        .await
                    {
                        Ok(resp) if resp.status().is_success() => {
                            // Read the mode back rather than assuming: the server
                            // clamps, and a clamped mode must not be echoed as
                            // what the operator asked for.
                            if let Ok(body) = resp.json::<serde_json::Value>().await {
                                let mode = body
                                    .pointer("/permissions/mode")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("safe")
                                    .to_string();
                                emit(WorkspaceUpdate::PermissionModeChanged(mode));
                            }
                        }
                        Ok(resp) => {
                            let txt = resp.text().await.unwrap_or_default();
                            emit(WorkspaceUpdate::ErrorNote(format!(
                                "Could not set the permission mode: {txt}"
                            )));
                        }
                        Err(e) => emit(WorkspaceUpdate::ErrorNote(format!(
                            "Permission mode error: {e}"
                        ))),
                    }
                } else {
                    let cfg_url = format!("{base}/api/config");
                    if let Ok(resp) = client.get(&cfg_url).send().await {
                        if let Ok(mut cfg) = resp.json::<serde_json::Value>().await {
                            if key == "orchestrator_enabled" {
                                // Nested field: `config.orchestrator.enabled`,
                                // the shape the web's orchestrator page saves.
                                // A flat `cfg[key]` would write a key the server
                                // never reads - a toggle that looks saved and
                                // changes nothing.
                                if !cfg.get("orchestrator").is_some_and(|o| o.is_object()) {
                                    cfg["orchestrator"] = serde_json::json!({});
                                }
                                cfg["orchestrator"]["enabled"] = value;
                            } else {
                                cfg[key] = value;
                            }
                            // The POST result is read, not discarded: a 409 means
                            // another surface changed the config first, and a
                            // discarded response turned that into a silent no-op
                            // while the UI showed the value it asked for.
                            match client.post(&cfg_url).json(&cfg).send().await {
                                Ok(r) if r.status().is_success() => {}
                                Ok(r) => {
                                    let status = r.status();
                                    let txt = r.text().await.unwrap_or_default();
                                    emit(WorkspaceUpdate::ErrorNote(format!(
                                        "Could not save `{key}` (HTTP {status}): {txt}"
                                    )));
                                }
                                Err(e) => emit(WorkspaceUpdate::ErrorNote(format!(
                                    "Could not save `{key}`: {e}"
                                ))),
                            }
                        }
                    }
                }
            }
            WorkspaceCmd::SaveAndActivateProvider {
                id,
                name,
                api_base,
                api_key,
                default_model,
            } => {
                let add_url = format!("{base}/api/providers");
                let patch_url = format!("{base}/api/providers/{id}");
                let res = client
                    .post(&add_url)
                    .json(&serde_json::json!({
                        "id": id,
                        "name": name,
                        "api_base": api_base,
                        "api_key": api_key,
                        "default_model": default_model,
                        "enabled": true,
                        "activate": true,
                    }))
                    .send()
                    .await;
                let final_res = if matches!(&res, Ok(r) if r.status().as_u16() == 409) {
                    let mut body = serde_json::json!({
                        "name": name,
                        "api_base": api_base,
                        "default_model": default_model,
                        "enabled": true,
                        "activate": true,
                    });
                    if !api_key.trim().is_empty() {
                        body["api_key"] = serde_json::json!(api_key);
                    }
                    client.patch(&patch_url).json(&body).send().await
                } else {
                    res
                };
                match final_res {
                    Ok(resp) if resp.status().is_success() => {
                        fetch_config_and_goal(&client, &base, &emit).await;
                        emit(WorkspaceUpdate::StatusNote(format!("Activated {name}")));
                    }
                    Ok(resp) => {
                        let txt = resp.text().await.unwrap_or_default();
                        emit(WorkspaceUpdate::ErrorNote(format!("Save provider failed: {txt}")));
                    }
                    Err(e) => emit(WorkspaceUpdate::ErrorNote(format!("Save provider error: {e}"))),
                }
            }
        }
    }
}

fn collect_tree_lines(node: &serde_json::Value, depth: usize, out: &mut Vec<String>, limit: usize) {
    if out.len() >= limit {
        return;
    }
    let indent = "  ".repeat(depth.min(4));
    if let Some(name) = node.get("name").and_then(|n| n.as_str()) {
        let is_dir = node
            .get("kind")
            .and_then(|k| k.as_str())
            .is_some_and(|k| k == "dir" || k == "directory")
            || node.get("children").is_some();
        if depth > 0 {
            out.push(format!(
                "{indent}{} {name}",
                if is_dir { ">" } else { " " }
            ));
        }
    }
    if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
        for ch in children {
            if out.len() >= limit {
                break;
            }
            collect_tree_lines(ch, depth + 1, out, limit);
        }
    } else if let Some(arr) = node.as_array() {
        for ch in arr {
            if out.len() >= limit {
                break;
            }
            collect_tree_lines(ch, depth, out, limit);
        }
    }
}

/// One worker's sub-conversation as rows the Swarm tab paints, plus whether
/// the worker is retired (read-only). Shared by the open and the post paths so
/// a sent message shows up in the same view it was sent from.
async fn fetch_worker_conversation(
    client: &reqwest::Client,
    base: &str,
    session_id: &str,
    sub_id: &str,
) -> (Vec<String>, bool) {
    let url = format!("{base}/api/sessions/{session_id}/subagents/{sub_id}");
    let resp = match client.get(&url).send().await {
        Ok(r) => r,
        Err(e) => {
            return (
                vec![empty_state_row(&format!("Could not reach the server: {e}"), None)],
                false,
            )
        }
    };
    if !resp.status().is_success() {
        let status = resp.status();
        return (
            vec![empty_state_row(&format!("Could not load @{sub_id} (HTTP {status})."), None)],
            false,
        );
    }
    let body = resp.json::<serde_json::Value>().await.unwrap_or_default();
    worker_conversation_rows(&body, sub_id)
}

/// Turn the sub-conversation JSON into the rows the Swarm tab draws.
fn worker_conversation_rows(body: &serde_json::Value, sub_id: &str) -> (Vec<String>, bool) {
    let info = body.get("info").cloned().unwrap_or_default();
    let text = |v: &serde_json::Value, key: &str| {
        v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
    };
    let read_only = info.get("retired").and_then(|v| v.as_bool()).unwrap_or(false);
    let mut rows = Vec::new();
    let id = {
        let id = text(&info, "id");
        if id.is_empty() { sub_id.to_string() } else { id }
    };
    rows.push(format!("@{} · {} · {}", id, text(&info, "role"), text(&info, "status")));
    let model = text(&info, "model");
    if !model.is_empty() {
        rows.push(format!("Model: {model}"));
    }
    if !text(&info, "started_at").is_empty() {
        rows.push(format!("Started: {}", text(&info, "started_at")));
    }
    if let Some(task_id) = info.get("task_id").and_then(|v| v.as_str()) {
        rows.push(format!(
            "Task {} [{}]: {}",
            task_id,
            text(&info, "task_status"),
            text(&info, "task_title")
        ));
        if let Some(reason) = info.get("blocked_reason").and_then(|v| v.as_str()) {
            rows.push(format!("  blocked: {reason}"));
        }
        if let Some(verifier) = info.get("verified_by").and_then(|v| v.as_str()) {
            rows.push(format!("  verified by: {verifier}"));
        }
    }
    let messages = body
        .get("messages")
        .and_then(|m| m.as_array())
        .cloned()
        .unwrap_or_default();
    rows.push(format!("Conversation ({}):", messages.len()));
    if messages.is_empty() {
        rows.push(empty_state_row("No messages yet.", None));
    }
    for m in messages.iter().take(80) {
        let kind = text(m, "kind");
        let label = if kind == "board" {
            format!(
                "{} -> {}",
                text(m, "sender"),
                m.get("target").and_then(|v| v.as_str()).unwrap_or("*")
            )
        } else {
            text(m, "delta_kind")
        };
        rows.push(format!(
            "  [{kind}] {label}: {}",
            compact_line(&text(m, "content"), 96)
        ));
    }
    if messages.len() > 80 {
        rows.push(format!("  … and {} more", messages.len() - 80));
    }
    if let Some(result) = body.get("result").filter(|r| !r.is_null()) {
        rows.push("Result:".to_string());
        rows.push(format!("  status: {}", text(result, "status")));
        for (key, label) in [
            ("files_changed", "files"),
            ("tests_run", "tests"),
            ("blockers", "blockers"),
        ] {
            let items: Vec<String> = result
                .get(key)
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            if !items.is_empty() {
                rows.push(format!("  {label}: {}", compact_line(&items.join("; "), 96)));
            }
        }
        let notes = text(result, "acceptance_notes");
        if !notes.is_empty() {
            rows.push(format!("  acceptance: {}", compact_line(&notes, 96)));
        }
    }
    // `read_only` is returned alongside the rows: the painter says the view is
    // read-only, so the rows do not repeat it.
    (rows, read_only)
}


///
/// The marker that opens every empty-state row in the native lists.
///
/// The web has exactly one face for "nothing here, and why" - `.empty-state`
/// in style.css: a dashed, centred panel at the dim ink that says WHY and, when
/// there is one, what to do about it. This pane has no panel primitive, so the
/// recipe is carried by the three things it can carry: this marker, the dim ink
/// and the italic (see the inspector's row loop), and a sentence rather than a
/// label. A list that said only "(empty)" told an operator nothing they could
/// act on, which is what the recipe exists to stop.
pub const EMPTY_STATE_MARK: &str = "— ";

/// One empty-state row: the reason, then the action when there is one.
///
/// Both halves are written the way the web writes them - a reason sentence and
/// a verb - so the native inspector and the web inspector answer the same
/// absence in the same words.
pub fn empty_state_row(why: &str, action: Option<&str>) -> String {
    match action {
        Some(a) => format!("{EMPTY_STATE_MARK}{why} {a}"),
        None => format!("{EMPTY_STATE_MARK}{why}"),
    }
}

async fn fetch_config_and_goal(
    client: &reqwest::Client,
    base: &str,
    emit: &impl Fn(WorkspaceUpdate),
) {
    if let Ok(resp) = client.get(format!("{base}/api/config")).send().await {
        if let Ok(cfg) = resp.json::<serde_json::Value>().await {
            let goal = cfg.get("goal").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let goal_status = cfg.get("goal_status").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let goal_note = cfg.get("goal_note").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let model = cfg.get("model").and_then(|v| v.as_str()).unwrap_or("default").to_string();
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
            let permission_mode = cfg
                .get("permissions")
                .and_then(|p| p.get("mode"))
                .and_then(|v| v.as_str())
                .unwrap_or("safe")
                .to_string();
            let send_mode = crate::config::normalize_send_mode(
                cfg.get("send_mode").and_then(|v| v.as_str()).unwrap_or("queue"),
            );
            let ui_motion = crate::config::normalize_ui_motion(
                cfg.get("ui_motion").and_then(|v| v.as_str()).unwrap_or("full"),
            );
            // A missing key is an install that predates the setting, and the
            // defaults are the server's own: RSI forces swarm mode and the
            // stall monitor runs unless the operator turned them off.
            let orchestrator_enabled = cfg
                .get("orchestrator")
                .and_then(|o| o.get("enabled"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let rsi_auto_swarm = cfg
                .get("rsi_auto_swarm")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let stall_monitor_enabled = cfg
                .get("stall_monitor_enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let stall_monitor_model = cfg
                .get("stall_monitor_model")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            // The normaliser lives on the Rust side rather than being matched
            // here: an unknown theme name must resolve to dark, the same answer
            // `ThemeTokens::by_name` gives, so both surfaces agree on what a
            // bad value means.
            let custom_themes_seen: std::collections::HashMap<String, Theme> = cfg
                .get("custom_themes")
                .and_then(|v| v.as_object())
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| {
                            serde_json::from_value::<Theme>(v.clone()).ok().map(|t| (k.clone(), t))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let theme = crate::config::normalize_theme(
                cfg.get("theme").and_then(|v| v.as_str()).unwrap_or("dark"),
                // A custom theme lives in the same config JSON the native worker
                // already reads; without this half a pasted theme would resolve
                // to dark on the window while the web console showed it.
                &custom_themes_seen,
            );
            let theme_palette = custom_themes_seen
                .get(&theme)
                .cloned()
                .unwrap_or_else(|| Theme::by_name(&theme));
            let sandbox_root = cfg
                .get("sandbox_root")
                .and_then(|v| v.as_str())
                .unwrap_or("Workspace")
                .to_string();
            let providers = cfg
                .get("custom_providers")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|p| {
                            Some(ConnectedProviderInfo {
                                id: p.get("id")?.as_str()?.to_string(),
                                name: p.get("name").and_then(|v| v.as_str()).unwrap_or("Provider").to_string(),
                                api_base: p.get("api_base").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                                default_model: p.get("default_model").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            emit(WorkspaceUpdate::ConfigSnapshot {
                goal,
                goal_status,
                goal_note,
                model,
                reasoning_effort,
                verbosity,
                permission_mode,
            send_mode,
                ui_motion,
                orchestrator_enabled,
                rsi_auto_swarm,
                stall_monitor_enabled,
                stall_monitor_model,
                theme,
                theme_palette,
                sandbox_root,
                providers,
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
            let goal = val.get("goal").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let status = val.get("status").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let note = val.get("note").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            emit(WorkspaceUpdate::GoalStatusChanged { goal, status, note });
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
            emit(WorkspaceUpdate::ErrorNote(format!("Connection error: {e}")));
        }
    }
    None
}

/// Re-read the project rail.
///
/// The same `GET /api/projects` the web project tree is built from, and the
/// same fields the rail draws. A failed read stays quiet beyond the notice:
/// the rail keeps the last list it had, because an empty rail after one failed
/// refresh would look like every project was deleted.
async fn fetch_projects(
    client: &reqwest::Client,
    base: &str,
    emit: &impl Fn(WorkspaceUpdate),
) {
    match client.get(format!("{base}/api/projects")).send().await {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(arr) = resp.json::<Vec<serde_json::Value>>().await {
                let list = arr
                    .iter()
                    .filter_map(|p| {
                        Some(ProjectInfo {
                            id: p.get("id")?.as_str()?.to_string(),
                            name: p
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("Project")
                                .to_string(),
                            is_active: p.get("is_active").and_then(|v| v.as_bool()).unwrap_or(false),
                            session_count: p
                                .get("session_count")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0) as usize,
                        })
                    })
                    .collect();
                emit(WorkspaceUpdate::Projects(list));
            }
        }
        Ok(resp) => emit(WorkspaceUpdate::ErrorNote(format!(
            "GET /api/projects failed: HTTP {}",
            resp.status()
        ))),
        Err(e) => emit(WorkspaceUpdate::ErrorNote(format!(
            "Could not read the project list: {e}"
        ))),
    }
}

/// Read the advertised slash commands out of the manifest.
///
/// A failed fetch stays SILENT, exactly like `fetch_sessions_list`'s error path
/// is the only one that speaks: with no list the picker simply never appears
/// and typing still works. An operator who already knows the command name must
/// not be told the feature is broken because a manifest read failed.
async fn fetch_slash_options(
    client: &reqwest::Client,
    base: &str,
    emit: &impl Fn(WorkspaceUpdate),
) {
    if let Ok(resp) = client.get(format!("{base}/api/ui/tokens")).send().await {
        if let Ok(val) = resp.json::<serde_json::Value>().await {
            let opts = val
                .get("slash_options")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|o| {
                            Some(SlashOption {
                                name: o.get("name")?.as_str()?.to_string(),
                                desc: o.get("desc")?.as_str()?.to_string(),
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            emit(WorkspaceUpdate::SlashOptions(opts));
            // The same manifest carries the resolved design. It is the
            // browser's answer for the live theme, so applying it here is
            // what keeps the native window on the same shape and surface
            // finish rather than only the same colours.
            if let Some(design) = val
                .get("design")
                .and_then(|d| serde_json::from_value::<crate::ui_infra::ThemeDesign>(d.clone()).ok())
            {
                emit(WorkspaceUpdate::Design(design));
            }
        }
    }
}

/// The slash fields a prompt's send path posts: the command WITHOUT the slash,
/// and the rest of the line.
///
/// `None` for anything that is not a command - a bare `/`, or a path like
/// `/usr/local/bin`. The first token must be command-shaped for the server's own
/// reason: that is the rule `resolve_slash_input` applies before it treats
/// `/word` as a directive, and a slash_command the server has to reject is a
/// field better left off the wire.
fn split_slash_prompt(content: &str) -> Option<(String, String)> {
    let rest = content.trim().strip_prefix('/')?;
    let (name, args) = match rest.split_once(char::is_whitespace) {
        Some((name, args)) => (name, args.trim()),
        None => (rest, ""),
    };
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    Some((name.to_string(), args.to_string()))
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
    let mut history: Vec<HarnessEvent> = Vec::new();
    match client.get(&hist_url).send().await {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(val) = resp.json::<serde_json::Value>().await {
                if let Some(arr) = val.as_array() {
                    for item in arr {
                        if let Ok(ev) = serde_json::from_value::<HarnessEvent>(item.clone()) {
                            history.push(ev);
                        }
                    }
                } else if let Some(arr) = val.get("events").and_then(|v| v.as_array()) {
                    for item in arr {
                        if let Ok(ev) = serde_json::from_value::<HarnessEvent>(item.clone()) {
                            history.push(ev);
                        }
                    }
                }
            }
        }
        Ok(resp) => {
            let _ = upd_tx.send(WorkspaceUpdate::ErrorNote(format!(
                "History HTTP {}: {session_id}",
                resp.status()
            )));
        }
        Err(e) => {
            let _ = upd_tx.send(WorkspaceUpdate::ErrorNote(format!("History error: {e}")));
        }
    }

    let _ = upd_tx.send(WorkspaceUpdate::SessionOpened {
        session_id: session_id.to_string(),
        history,
    });
    let _ = wake.send_event(TrayCommand::Wake);

    let sse_client = client.clone();
    let sse_url = format!("{base}/api/sessions/{session_id}/events");
    let sid = session_id.to_string();
    let handle = tokio::spawn(async move {
        let Ok(resp) = sse_client.get(&sse_url).send().await else {
            return;
        };
        if !resp.status().is_success() {
            return;
        }
        let mut stream = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        while let Some(Ok(chunk)) = stream.next().await {
            buf.extend_from_slice(&chunk);
            while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                let raw: Vec<u8> = buf.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&raw);
                let trimmed = line.trim();
                let Some(payload) = trimmed.strip_prefix("data:") else {
                    continue;
                };
                let json_str = payload.trim_start();
                if json_str.is_empty() || json_str == "[DONE]" {
                    continue;
                }
                if let Ok(ev) = serde_json::from_str::<HarnessEvent>(json_str) {
                    let _ = upd_tx.send(WorkspaceUpdate::StreamEvent {
                        session_id: sid.clone(),
                        event: ev,
                    });
                    let _ = wake.send_event(TrayCommand::Wake);
                }
            }
        }
    });
    *sse_abort = Some(handle.abort_handle());
}

/// The tallest Settings hub card, before the window clamps it.
const SETTINGS_CARD_CAP: f32 = 560.0;

/// The modal card at this window size: one formula for every overlay, so a
/// layout test measures the card the paint actually draws.
fn overlay_card_rect(w: f32, h: f32, cap: f32) -> Rect {
    let mw = (w - 48.0).min(540.0).max(280.0);
    let mh = (h - 60.0).min(cap).max(200.0);
    Rect {
        x: (w - mw) * 0.5,
        y: (h - mh) * 0.4,
        w: mw,
        h: mh,
    }
}

/// The Settings hub's section rail: the web's `.settings-nav-rail`.
fn settings_rail_rect(card: Rect) -> Rect {
    let rail_w = (card.w * 0.30).clamp(96.0, 150.0);
    Rect {
        x: card.x + 12.0,
        y: card.y + 46.0,
        w: rail_w,
        h: (card.h - 58.0).max(40.0),
    }
}

/// The Settings hub's page pane: the web's `.settings-pages-pane`.
fn settings_content_rect(card: Rect) -> Rect {
    let rail = settings_rail_rect(card);
    let x = rail.x + rail.w + 10.0;
    Rect {
        x,
        y: rail.y,
        w: ((card.x + card.w - 12.0) - x).max(80.0),
        h: rail.h,
    }
}

/// One row of the Settings hub's content pane.
///
/// Rows are measured, not positioned: the painter walks them in order and each
/// one starts where the last ended, so no row can be painted on top of another.
#[derive(Debug, Clone)]
enum SettingsItem {
    Heading(String),
    Note(String),
    KeyValue(String),
    Segment {
        label: String,
        /// (label, the hit its option pushes, whether it is the live value).
        options: Vec<(String, WsHit, bool)>,
    },
    Toggle {
        label: String,
        on: bool,
        hit: WsHit,
    },
    Field {
        label: String,
        value: String,
        focused: bool,
        hit: WsHit,
    },
    Action {
        label: String,
        hit: WsHit,
    },
    ThemeRow {
        index: usize,
        label: String,
        active: bool,
    },
}

/// How tall one Settings row is, gap included.
fn settings_item_height(item: &SettingsItem) -> f32 {
    match item {
        SettingsItem::Heading(_) => 26.0,
        SettingsItem::Note(_) => 30.0,
        SettingsItem::KeyValue(_) => 20.0,
        SettingsItem::Segment { .. } => 48.0,
        SettingsItem::Toggle { .. } => 30.0,
        SettingsItem::Field { .. } => 46.0,
        SettingsItem::Action { .. } => 34.0,
        SettingsItem::ThemeRow { .. } => 26.0,
    }
}

/// Lay rows out from the top of `viewport`, skipping `scroll` rows.
///
/// Only rows that fit WHOLLY are returned: a hit rect for a half-clipped row
/// would extend outside the pane and steal clicks from the header above it -
/// the exact lie the tray/console discipline forbids.
fn layout_settings(items: &[SettingsItem], viewport: Rect, scroll: usize) -> Vec<(usize, Rect)> {
    let mut out = Vec::new();
    let mut y = viewport.y;
    let bottom = viewport.y + viewport.h;
    for (idx, item) in items.iter().enumerate().skip(scroll) {
        let hgt = settings_item_height(item);
        if y + hgt > bottom + 0.01 {
            break;
        }
        out.push((
            idx,
            Rect {
                x: viewport.x,
                y,
                w: viewport.w,
                h: hgt,
            },
        ));
        y += hgt;
    }
    out
}

/// The option cells of a segmented control, from the row rect that holds it.
/// The painter and the keyboard both walk this, so the cell Enter lands on is
/// the cell that was drawn.
fn segment_option_rects(row: Rect, n: usize) -> Vec<Rect> {
    if n == 0 {
        return Vec::new();
    }
    let pill = Rect {
        x: row.x,
        y: row.y + 16.0,
        w: row.w,
        h: 24.0,
    };
    let inner_w = (pill.w - 6.0).max(0.0);
    let opt_w = inner_w / n as f32;
    (0..n)
        .map(|i| Rect {
            x: pill.x + 3.0 + i as f32 * opt_w,
            y: pill.y + 3.0,
            w: opt_w,
            h: 18.0,
        })
        .collect()
}

/// Pure stateful Web-parity UI model for the native wgpu Harness Workspace window.
impl WorkspaceApp {
    /// Open the model picker and make sure a catalogue is on its way.
    ///
    /// The highlight lands on the model ALREADY IN USE, not the top row: an
    /// operator opens a picker to change something, and a highlight sitting
    /// where they already are reads as "nothing to do here".
    pub fn open_model_picker(&mut self) {
        self.overlay = OverlayKind::ModelPicker;
        self.model_picker_idx = self
            .flat_models()
            .iter()
            .position(|m| m.id == self.model)
            .unwrap_or(0);
        self.model_picker_scroll = 0;
        if self.model_catalog.is_empty() && !self.model_catalog_loading {
            // The flag goes up BEFORE the send, so the panel says "Loading…"
            // rather than claiming there are no models while the request is in
            // flight - and `WorkspaceUpdate::ModelCatalog` lowers it again,
            // including on an EMPTY answer, which is a real state and not a
            // stuck spinner.
            self.model_catalog_loading = true;
            self.send_cmd(WorkspaceCmd::LoadModelCatalog);
        }
    }

    /// The flattened catalogue: every group's models, in order.
    ///
    /// Both the painter and the click handler walk this, so the row a click
    /// lands on is the row that was drawn - which is the whole reason it is one
    /// function rather than two parallel iterations that can disagree.
    ///
    /// Auxiliary rows (embeddings, generators, ...) are dropped here, the
    /// one place both walkers share - except the model currently in use,
    /// which must never vanish from the picker that would change it.
    /// `unknown` stays listed, as the server treats it.
    pub fn flat_models(&self) -> Vec<&ModelRow> {
        self.model_catalog
            .iter()
            .flat_map(|g| g.models.iter())
            .filter(|m| m.kind != "auxiliary" || m.id == self.model)
            .collect()
    }

    /// A context window, shortened for a 100px pill label.
    ///
    /// `128000` → "128k", `1048576` → "1M". A trailing `.0` is dropped, so
    /// 262144 reads "262k" rather than "262.0k".
    ///
    /// The divisor is 1000, NOT 1024. Model context windows are quoted in
    /// decimal: a provider reporting 262144 means 262k tokens, and dividing by
    /// 1024 prints "256k" - a number the provider never said.
    pub fn format_ctx_short(tokens: u64) -> String {
        const KB: u64 = 1_000;
        const MB: u64 = KB * 1_000;
        if tokens >= MB {
            let m = tokens as f64 / MB as f64;
            // Round to one decimal FIRST, then decide. Checking the raw tenths
            // digit of the unrounded value printed "1.0M" for 1048576, because
            // 1.048576's tenths digit happens to be non-zero even though it
            // rounds to a whole million.
            let m = (m * 10.0).round() / 10.0;
            return if m.fract() == 0.0 { format!("{}M", m as u64) } else { format!("{:.1}M", m) };
        }
        format!("{}k", tokens / KB)
    }
/// A byte count, shortened for a chip label.
    ///
    /// 1024 → "1.0 KiB", not "1024 B": a chip with a seven-digit number in it is
    /// not a chip. Decimal units are NOT used here - bytes are the one quantity
    /// in this file where the IEC units are what every file manager shows.
    pub fn format_bytes(bytes: usize) -> String {
        const KIB: usize = 1024;
        const MIB: usize = KIB * 1024;
        if bytes >= MIB {
            let m = (bytes as f64 / MIB as f64 * 10.0).round() / 10.0;
            return if m.fract() == 0.0 { format!("{} MiB", m as u64) } else { format!("{m:.1} MiB") };
        }
        if bytes >= KIB {
            let k = (bytes as f64 / KIB as f64 * 10.0).round() / 10.0;
            // The carry, caught by an 18-input audit and reproduced here:
            // bytes in [1_048_525, 1_048_575] round k to exactly 1024.0, which
            // printed "1024 KiB" instead of "1 MiB". A unit that reads 1024 of
            // itself is a unit that lies about its own tier.
            if k >= KIB as f64 {
                return format!("{} MiB", 1);
            }
            return if k.fract() == 0.0 { format!("{} KiB", k as u64) } else { format!("{k:.1} KiB") };
        }
        format!("{bytes} B")
    }

}

/// Pure stateful Web-parity UI model for the native wgpu Harness Workspace window.
pub struct WorkspaceApp {
    pub sessions: Vec<SessionInfo>,
    pub active_session_id: Option<String>,
    /// The project rail, from `/api/projects`. Empty until the worker answers.
    pub projects: Vec<ProjectInfo>,
    /// The inline New Project form: open state and its draft name.
    pub project_form_open: bool,
    pub project_name: String,
    /// Settings hub state: which section, which row has the keyboard, and how
    /// many rows are scrolled off the top of the content pane.
    pub settings_section: SettingsSection,
    pub settings_idx: usize,
    pub settings_scroll: usize,
    /// Whether the stall monitor's model field owns typing.
    pub settings_editing_stall_model: bool,
    /// Mirrors of the config fields the Settings hub edits. The server is the
    /// source of truth; these are the last snapshot it sent.
    pub ui_motion: String,
    pub orchestrator_enabled: bool,
    pub rsi_auto_swarm: bool,
    pub stall_monitor_enabled: bool,
    pub stall_monitor_model: String,
    pub items: Vec<TranscriptItem>,
    pub verbosity: VerbosityMode,
    pub goal: String,
    pub goal_status: String,
    pub goal_note: String,
    pub model: String,
    pub reasoning_effort: String,
    pub permission_mode: String,
    pub send_mode: String,
    /// The in-flight rename: the session being renamed and its draft title.
    /// `Option` because a rename is a momentary thing, and a `String` would be a
    /// field silently stale whenever no overlay is open.
    pub rename_session_id: Option<String>,
    /// True while a queue steer/remove is in flight, so a second click cannot send
    /// a second one for the same prompt.
    /// The id of the queued prompt currently being steered or removed, so ONE
    /// row's buttons are in flight rather than all of them. `None` when idle.
    /// (`queue_busy` was a global bool: it refused a second row's action for a
    /// prompt that was never in flight.)
    pub queue_busy: Option<String>,
    /// The session a pending delete-card is about, or None when no card is open.
    /// `take()` on the confirm button so a second click cannot double-delete.
    pub pending_delete_session: Option<String>,
    pub rename_draft: String,
    pub rename_caret: usize,
    /// The live palette. `ThemeTokens` is a struct of named colours, so a second
    /// theme is a second constant rather than a second codebase - and this
    /// field is what makes it the operator's choice rather than the build's.
    pub theme: Theme,
    /// The slug of `theme`, kept beside it so the settings surface can show
    /// which palette is live without reverse-engineering the palette.
    pub theme_name: String,
    /// The highlighted row of the theme picker, for the keyboard half of a
    /// control that is also clickable (the model picker's pattern).
    pub theme_picker_idx: usize,
    /// Files the operator dropped onto the window, waiting to be sent with the
    /// next prompt. The web console has a picker, drag-and-drop and clipboard
    /// paste; the native window has the one affordance a wgpu window can offer
    /// without a dialog dependency - the OS drop.
    pub staged_attachments: Vec<crate::engine::context::ChatAttachment>,
    /// The context composition rows for the breakdown overlay. Empty until the
    /// worker answers `LoadContextBreakdown`; the overlay says so rather than
    /// drawing an empty frame.
    pub ctx_rows: Vec<(String, usize, usize)>,
    pub ctx_total_tokens: usize,
    pub ctx_message_count: usize,
    pub ctx_loaded: bool,
    /// True while the OS is dragging a file over the window, so the cursor and
    /// the composer say "drop it here" instead of the default arrow.
    pub dragging_file: bool,
    /// The tool the model is currently writing, while a tool call streams in
    /// but cannot run yet. Web parity for the progress row; drawn as a status
    /// line beside the composer and cleared when the call is complete.
    pub writing_tool: Option<String>,
    /// The post-answer swarm guard's latest slice: (active workers, finished
    /// workers, seconds the guard has waited). `None` when the guard is not
    /// waiting. Fed by `SwarmWaiting`, whose `active: 0` slice is the final one.
    pub swarm_wait: Option<(usize, usize, u64)>,
    /// The estimated token count of an announced memory fold. `Some` between
    /// `CompactionPhase { active: true }` and the fold's `MemoryCompacted`
    /// (or its `active: false` no-op close).
    pub compaction_tokens: Option<usize>,
    /// A transient model retry: (attempt, max attempts, delay in ms, reason).
    /// Fed by `ModelRetryScheduled`, cleared when the stream moves again.
    pub model_retry: Option<(usize, usize, u64, String)>,
    pub sandbox_label: String,
    pub ctx_tokens: usize,
    pub max_ctx_tokens: usize,
    pub prompt_tokens: usize,
    pub cached_tokens: usize,
    pub cache_hit_pct: f32,
    pub cost_usd: f64,
    /// The Stats ledger: one row per measured usage sample, oldest first.
    pub stats_rows: Vec<StatsRow>,
    /// Session-wide totals folded from every sample, replay included.
    pub stats_totals: StatsTotals,
    /// The previous sample, held only to measure the next one's gap.
    stats_last_sample: Option<UsageSample>,
    /// Which row the Stats tab's window starts at (oldest visible).
    pub stats_scroll: usize,
    /// Whether the Stats tab is pinned to the newest row. Cleared by scrolling
    /// up, set again on reaching the bottom.
    pub stats_follow: bool,
    pub session_running: bool,
    pub session_failed: bool,
    /// The active session's Modify mode, from its decided mode-switch events.
    /// Drives the MODIFY indicator in the top nav; the native direct toggle is
    /// not offered (the web console and the palette are the operator's way in).
    pub modify_mode: bool,
    pub composer: String,
    pub caret: usize,
    pub focus: WsFocus,
    pub sidebar_collapsed: bool,
    pub inspector_open: bool,
    pub inspector_tab: InspectorTab,
    pub inspector_swarm: Vec<String>,
    pub inspector_files: Vec<String>,
    pub inspector_tools: Vec<String>,
    pub overlay: OverlayKind,
    pub palette_query: String,
    /// The command palette's rows, rebuilt every time it opens. An index-based
    /// `Vec` rather than a per-frame rebuild because the painter and the Enter
    /// key must walk ONE list, so the row that was drawn is the row that runs.
    pub palette_entries: Vec<PaletteEntry>,
    /// The highlighted row, an index into the FILTERED list.
    pub palette_idx: usize,
    /// The first visible row, mirroring `model_picker_scroll`.
    pub palette_scroll: usize,
    /// The advertised commands, from the manifest. Empty until it arrives - and
    /// empty forever if the read failed, which is the case where the picker must
    /// stay out of the way rather than claim there are no commands.
    pub slash_options: Vec<SlashOption>,
    /// The highlighted row while the slash picker is open, an index into the
    /// FILTERED list so the row that was drawn is the row that runs.
    pub slash_idx: usize,
    pub provider_search: String,
    pub connected_providers: Vec<ConnectedProviderInfo>,
    pub provider_selected_idx: Option<usize>,
    pub provider_edit_id: String,
    pub provider_edit_name: String,
    pub provider_edit_base: String,
    pub provider_edit_key: String,
    pub provider_edit_model: String,
    pub provider_edit_field: usize, // 0=search, 1=base, 2=key, 3=model
    pub automations: Vec<String>,
    /// The model catalogue, grouped by provider. Empty until the picker opens.
    pub model_catalog: Vec<ModelGroup>,
    /// Which model is highlighted in the picker.
    pub model_picker_idx: usize,
    /// How far the picker's list is scrolled.
    pub model_picker_scroll: usize,
    /// True between opening the picker and the catalogue arriving, so the panel
    /// says "Loading…" rather than the lying "No models listed".
    pub model_catalog_loading: bool,
    /// Live subagents, for the Swarm inspector tab.
    ///
    /// `apply_event` used to drop every `SubagentSpawned`/`SubagentUpdate`/
    /// `SubagentCompleted` into `_ => {}`, so a swarm that spawned six workers
    /// showed the main thread only and the operator could not see what had been
    /// delegated or whether it finished.
    pub subagents: Vec<SubagentRow>,
    /// The worker whose sub-conversation owns the Swarm tab body, when one is
    /// open. The composer posts to it on the swarm board.
    pub worker_view: Option<WorkerConversation>,
    /// The shared swarm board, newest last.
    pub swarm_board: Vec<String>,
    /// Artifacts the turn produced, newest first.
    pub artifacts: Vec<ArtifactRow>,
    /// The last browser snapshot, for the inspector's browser surface.
    pub last_browser: Option<BrowserRow>,
    /// Prompts waiting for the next turn.
    pub queue: Vec<QueueRow>,
    /// How many model round-trips this turn has made.
    pub iteration_step: usize,
    /// The ceiling on those round-trips.
    pub iteration_max: usize,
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
    pub last_painter_bytes: usize,
    pub last_shape_cache_len: usize,
    pub last_shape_hits: u64,
    pub last_shape_misses: u64,
    seen_replay_perm_ids: HashSet<String>,
    /// Every text this paint drew, for tests that assert state reached the screen.
    ///
    /// Recording it costs one `String` clone per draw on a frame that already
    /// allocates them, and it is the only way a test can tell "the field was
    /// populated" from "the operator can see it". The two are different claims and
    /// conflating them is how a feature ships correct and invisible.
    /// The argument disclosure painted this frame: which ask it belongs to,
    /// its clip box and the payload's full wrapped height. The wheel reads it
    /// so a scroll over an open payload moves the payload, not the stream.
    perm_args_view: Option<(String, Rect, f32)>,
    last_drawn_texts: Vec<String>,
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
            projects: Vec::new(),
            project_form_open: false,
            project_name: String::new(),
            settings_section: SettingsSection::Memory,
            settings_idx: 0,
            settings_scroll: 0,
            settings_editing_stall_model: false,
            ui_motion: "full".to_string(),
            orchestrator_enabled: false,
            rsi_auto_swarm: true,
            stall_monitor_enabled: true,
            stall_monitor_model: String::new(),
            items: Vec::new(),
            verbosity: VerbosityMode::Compact,
            goal: String::new(),
            goal_status: String::new(),
            goal_note: String::new(),
            model: "default".to_string(),
            reasoning_effort: "high".to_string(),
            permission_mode: "safe".to_string(),
        send_mode: "queue".to_string(),
            rename_session_id: None,
            pending_delete_session: None,
            queue_busy: None,
            rename_draft: String::new(),
            rename_caret: 0,
        theme: Theme::builtin("dark", "Midnight", ThemeTokens::DARK),
            theme_picker_idx: 0,
            staged_attachments: Vec::new(),
            dragging_file: false,
            ctx_rows: Vec::new(),
            ctx_total_tokens: 0,
            ctx_message_count: 0,
            ctx_loaded: false,
            writing_tool: None,
            swarm_wait: None,
            compaction_tokens: None,
            model_retry: None,
            theme_name: "dark".to_string(),
            sandbox_label: "Workspace".to_string(),
            ctx_tokens: 0,
            max_ctx_tokens: 128_000,
            prompt_tokens: 0,
            cached_tokens: 0,
            cache_hit_pct: 0.0,
            cost_usd: 0.0,
            stats_rows: Vec::new(),
            stats_totals: StatsTotals::default(),
            stats_last_sample: None,
            stats_scroll: 0,
            stats_follow: true,
            session_running: false,
            modify_mode: false,
            session_failed: false,
            composer: String::new(),
            caret: 0,
            focus: WsFocus::Composer,
            sidebar_collapsed: false,
            inspector_open: false,
            inspector_tab: InspectorTab::Swarm,
            inspector_swarm: vec![empty_state_row("Swarm board not loaded yet.", None)],
            inspector_files: vec!["Loading workspace files...".into()],
            inspector_tools: vec!["Loading tools...".into()],
            overlay: OverlayKind::None,
            palette_query: String::new(),
            palette_entries: Vec::new(),
            palette_idx: 0,
            palette_scroll: 0,
            slash_options: Vec::new(),
            slash_idx: 0,
            provider_search: String::new(),
            connected_providers: Vec::new(),
            provider_selected_idx: None,
            provider_edit_id: String::new(),
            provider_edit_name: String::new(),
            provider_edit_base: String::new(),
            provider_edit_key: String::new(),
            provider_edit_model: String::new(),
            provider_edit_field: 0,
            automations: vec!["Loading automations...".into()],
            model_catalog: Vec::new(),
            model_picker_idx: 0,
            model_picker_scroll: 0,
            model_catalog_loading: false,
            subagents: Vec::new(),
            worker_view: None,
            swarm_board: Vec::new(),
            artifacts: Vec::new(),
            last_browser: None,
            queue: Vec::new(),
            iteration_step: 0,
            iteration_max: 0,
            sidebar_scroll: 0,
            stream_scroll: 0,
            auto_follow: true,
            status_note: "Local Server".to_string(),
            pointer: None,
            hover: None,
            hits: Vec::new(),
            size: (WORKSPACE_WIDTH, WORKSPACE_HEIGHT),
            modifiers: Modifiers::default(),
            active_turn_id: None,
            pending_cmds: Vec::new(),
            link: None,
            dirty: true,
            last_painter_bytes: 0,
            last_shape_cache_len: 0,
            last_shape_hits: 0,
            last_shape_misses: 0,
            seen_replay_perm_ids: HashSet::new(),
            perm_args_view: None,
            last_drawn_texts: Vec::new(),
            last_max_stream_scroll: 0,
        }
    }

    pub fn attach_link(&mut self, base_url: String, wake: EventLoopProxy<TrayCommand>) {
        let link = WorkspaceLink::spawn(base_url, wake);
        for cmd in self.pending_cmds.drain(..) {
            link.send(cmd);
        }
        link.send(WorkspaceCmd::LoadInitial);
        self.link = Some(link);
        self.dirty = true;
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
                    self.status_note = format!("Local Server · {} chats", self.sessions.len());
                }
                WorkspaceUpdate::Projects(list) => {
                    // The server's list carries `is_active`, so the rail's
                    // marker follows a switch made anywhere - this window, the
                    // web console, or a project created from another tab.
                    self.projects = list;
                    self.dirty = true;
                }
                WorkspaceUpdate::SlashOptions(opts) => {
                    self.slash_options = opts;
                    self.dirty = true;
                }
                WorkspaceUpdate::Design(design) => {
                    // The manifest's design is the live theme's, resolved by
                    // the same function the browser reads. Keep the palette
                    // from the config and take only the design half.
                    self.theme.design = design;
                    self.dirty = true;
                }
                WorkspaceUpdate::ConfigSnapshot {
                    goal,
                    goal_status,
                    goal_note,
                    model,
                    reasoning_effort,
                    verbosity,
                    permission_mode,
            send_mode,
                    ui_motion,
                    orchestrator_enabled,
                    rsi_auto_swarm,
                    stall_monitor_enabled,
                    stall_monitor_model,
                    theme,
                    theme_palette,
                    sandbox_root,
                    providers,
                } => {
                    self.connected_providers = providers;
                    self.goal = goal;
                    self.goal_status = goal_status;
                    self.goal_note = goal_note;
                    if !model.is_empty() {
                        self.model = model;
                    }
                    if !reasoning_effort.is_empty() {
                        self.reasoning_effort = reasoning_effort;
                    }
                    if !permission_mode.is_empty() {
                        self.permission_mode = permission_mode;
                    }
                        if !send_mode.is_empty() {
                            self.send_mode = send_mode;
                        }
                        self.ui_motion = ui_motion;
                        self.orchestrator_enabled = orchestrator_enabled;
                        self.rsi_auto_swarm = rsi_auto_swarm;
                        self.stall_monitor_enabled = stall_monitor_enabled;
                        self.stall_monitor_model = stall_monitor_model;
                        if !theme.is_empty() {
                            // The palette arrives resolved, gradients included,
                            // so the window shows a pasted theme rather than
                            // silently falling back to dark on it.
                            self.theme = theme_palette.clone();
                            self.theme_name = theme;
                        }
                    if !sandbox_root.is_empty() {
                        self.sandbox_label = std::path::Path::new(&sandbox_root)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(&sandbox_root)
                            .to_string();
                    }
                    self.set_verbosity(VerbosityMode::from_str(&verbosity), false);
                }
                WorkspaceUpdate::GoalChanged(g) => self.goal = g,
                WorkspaceUpdate::PermissionModeChanged(mode) => {
                    // Only accept a mode the SERVER actually speaks. It accepts
                    // six (`update_permissions`: safe, ask, auto, autonomous,
                    // yolo, read_only), so a narrower list here would silently
                    // drop a value the operator just set and leave the pill
                    // showing the old one - the same shape of lie this fix is
                    // removing, in the read-back direction.
                    let m = mode.trim().to_ascii_lowercase();
                    if matches!(
                        m.as_str(),
                        "safe" | "ask" | "auto" | "autonomous" | "yolo" | "read_only"
                    ) {
                        self.permission_mode = m;
                    }
                }
                WorkspaceUpdate::GoalStatusChanged { goal, status, note } => {
                    self.goal = goal;
                    self.goal_status = status;
                    self.goal_note = note;
                }
                WorkspaceUpdate::ModelCatalog(catalog) => {
                    self.model_catalog = catalog;
                    // The answer arrived, whatever it was - including empty,
                    // which is a real state ("no providers configured") and not a
                    // spinner. Leaving this set would show "Loading…" forever.
                    self.model_catalog_loading = false;
                }
                WorkspaceUpdate::WorkerView { sub_id, lines, read_only } => {
                    // Only the worker on screen accepts the answer; a fetch
                    // for one the operator already backed out of is stale.
                    if let Some(view) = self.worker_view.as_mut() {
                        if view.sub_id == sub_id {
                            view.lines = lines;
                            view.read_only = read_only;
                            view.loading = false;
                        }
                    }
                }
                WorkspaceUpdate::ModelApplied(model) => {
                    // The server's answer, not the click. A config POST can be
                    // refused (409, another surface moved) and a pill that shows
                    // what was asked for rather than what was applied is the same
                    // lie the permission-mode fix removed.
                    if !model.trim().is_empty() {
                        self.model = model;
                    }
                }
                WorkspaceUpdate::InspectorSwarm(lines) => self.inspector_swarm = lines,
                WorkspaceUpdate::InspectorFiles(lines) => self.inspector_files = lines,
                WorkspaceUpdate::InspectorTools(lines) => self.inspector_tools = lines,
                WorkspaceUpdate::AutomationsList(lines) => self.automations = lines,
                WorkspaceUpdate::QueueBusy(busy) => {
                    // Only clears the entry it belongs to: a response for an
                    // earlier action must not unlock a row that is still busy.
                    // `None` clears everything; `Some(id)` clears only that row's.
                    if busy.is_none() || self.queue_busy.as_ref() == busy.as_ref() {
                        self.queue_busy = busy;
                    }
                }
                WorkspaceUpdate::SteeredWords(content) => {
                    // A single dedup, the same rule the web's steer path uses:
                    // only when the last transcript bubble is NOT already these
                    // words, so a duplicate SSE echo cannot draw them twice.
                    let last_is_these = match self.items.last() {
                        Some(TranscriptItem::User { text, .. }) => text.trim() == content.trim(),
                        _ => false,
                    };
                    if !content.trim().is_empty() && !last_is_these {
                        self.items.push(TranscriptItem::User {
                            text: content.clone(),
                            attachments: Vec::new(),
                        });
                        self.auto_follow = true;
                        self.dirty = true;
                    }
                }
                WorkspaceUpdate::ContextBreakdown {
                    session_id,
                    buckets,
                    total_tokens,
                    message_count,
                } => {
                    // Only the session the overlay was opened for: a slow answer
                    // for a conversation the operator already left is not this
                    // conversation's composition.
                    if self.active_session_id.as_deref() == Some(session_id.as_str()) {
                        self.ctx_rows = buckets;
                        self.ctx_total_tokens = total_tokens;
                        self.ctx_message_count = message_count;
                        self.ctx_loaded = true;
                        self.dirty = true;
                    }
                }
                WorkspaceUpdate::SessionOpened {
                    session_id,
                    history,
                } => {
                    self.active_session_id = Some(session_id.clone());
                    self.items.clear();
                    self.seen_replay_perm_ids.clear();
                    // The mode belongs to the session being opened; its
                    // replayed decided events below set it again if it was on.
                    self.modify_mode = false;
                    self.active_turn_id = None;
                    // The live surfaces are per-session too. A swarm, artifact,
                    // browser snapshot or in-flight row that belonged to the
                    // session being LEFT must not sit under the new one's header -
                    // the Swarm tab reads these fields directly, and the replay
                    // below repopulates them if the new session has history.
                    self.subagents.clear();
                    self.worker_view = None;
                    self.swarm_board.clear();
                    self.artifacts.clear();
                    self.last_browser = None;
                    self.queue.clear();
                    self.queue_busy = None;
                    self.writing_tool = None;
                    self.swarm_wait = None;
                    self.compaction_tokens = None;
                    self.model_retry = None;
                    self.iteration_step = 0;
                    self.iteration_max = 0;
                    self.inspector_swarm.clear();
                    // The Stats ledger and the token scalars start empty for the
                    // session being OPENED, not for the one being left. The
                    // replayed history below re-sets everything in the same call,
                    // so there is no visible flicker - and a session with no
                    // usage events now honestly reads 0 instead of wearing the
                    // previous session's numbers on the pill.
                    self.reset_stats_ledger();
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
                    if self.inspector_open {
                        self.send_cmd(WorkspaceCmd::RefreshInspector {
                            tab: self.inspector_tab,
                            session_id: self.active_session_id.clone(),
                        });
                    }
                }
                WorkspaceUpdate::StreamEvent { session_id, event } => {
                    if self.active_session_id.as_deref() == Some(session_id.as_str()) {
                        self.apply_event(event, false);
                    }
                }
                WorkspaceUpdate::StatusNote(note) => {
                    self.status_note = note.clone();
                    // A Notice, not the status_note alone.
                    //
                    // This arm used to write ONLY `status_note`, and that field
                    // has no reader anywhere in this crate - five writers, zero
                    // readers. So every failure was visible (ErrorNote pushes a
                    // Notice next door) and every SUCCESS was silent: "Renamed",
                    // "Conversation deleted", "Context compacted", "Permission
                    // approved" all evaporated. The window reported only what
                    // went wrong, which is the same lie in the opposite
                    // direction. A confirmation of an action the operator just
                    // took belongs in the transcript, exactly where the failure
                    // goes.
                    self.items.push(TranscriptItem::Notice {
                        is_error: false,
                        text: note,
                    });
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

    /// Clear the Stats ledger and the token scalars it is built from.
    ///
    /// Called when a session is opened AND when the operator presses the Stats
    /// tab's Reset.
    ///
    /// The scalars matter as much as the ledger: until this wave a session switch
    /// left the PREVIOUS session's `ctx_tokens` and `prompt_tokens` sitting on the
    /// top-nav pill until - if - a replayed sample happened to overwrite them. A
    /// session with no usage events then read as the last one's numbers, which is
    /// the stale-pill bug the web fixed with its own `resetTurnStats`.
    ///
    /// Reset clears everything, where the web's Reset clears only the per-turn
    /// ledger and leaves `sessionTotals` on screen. That is a web bug not to
    /// import: a half-reset that zeros the averages while "Tokens in" still shows
    /// yesterday's total is a surface that disagrees with itself.
    /// Build the command palette's rows, in the order they are grouped.
    ///
    /// The direct analogue of the web's `buildPaletteCommands`. Build order is
    /// STABLE so the headings never jitter between opens: the fixed actions,
    /// then configuration, then system, then one row per conversation.
    ///
    /// Every arm maps to code that already existed as a click handler. A scope
    /// the web has and this window does NOT (exports, projects, skills) is simply
    /// absent - an entry with nothing to run would be a row that looks clickable
    /// and does nothing, which is the bug class this crate keeps finding.
    pub fn build_palette_entries(&self) -> Vec<PaletteEntry> {
        let mut out = Vec::new();
        // ---- ACTIONS ---------------------------------------------------------
        out.push(PaletteEntry {
            scope: PaletteScope::Action,
            label: "New conversation".into(),
            sub: "start a fresh chat in this workspace".into(),
            badge: None,
            action: PaletteAction::CreateConversation,
        });
        if self.active_session_id.is_some() {
            out.push(PaletteEntry {
                scope: PaletteScope::Action,
                label: "Compact context".into(),
                sub: "fold the oldest turns into a working-memory block".into(),
                badge: None,
                action: PaletteAction::CompactContext,
            });
        }
        if self.session_running {
            out.push(PaletteEntry {
                scope: PaletteScope::Action,
                label: "Stop / continue".into(),
                sub: "halt the running turn, or resume a stopped one".into(),
                badge: Some("RUNNING".into()),
                action: PaletteAction::StopOrContinue,
            });
        }
        if !self.goal.is_empty() {
            out.push(PaletteEntry {
                scope: PaletteScope::Action,
                label: "Pause or resume goal".into(),
                sub: "the standing objective, paused or live".into(),
                badge: Some(if self.goal_status.is_empty() {
                    "PAUSED".into()
                } else {
                    "LIVE".into()
                }),
                action: PaletteAction::PauseOrResumeGoal,
            });
            out.push(PaletteEntry {
                scope: PaletteScope::Action,
                label: "Clear goal".into(),
                sub: "drop the standing objective entirely".into(),
                badge: None,
                action: PaletteAction::ClearGoal,
            });
        }
        out.push(PaletteEntry {
            scope: PaletteScope::Action,
            label: "Jump to latest".into(),
            sub: "scroll the stream to the newest message".into(),
            badge: None,
            action: PaletteAction::JumpLatest,
        });
        // ---- CONFIGURATION ---------------------------------------------------
        for (kind, label, sub) in [
            (OverlayKind::Providers, "AI Providers & Models", "connect a provider, pick a model"),
            (OverlayKind::ModelPicker, "Model picker", "the model this window runs"),
            (OverlayKind::ThemePicker, "Theme", "the palette this window is drawn in"),
        ] {
            out.push(PaletteEntry {
                scope: PaletteScope::Config,
                label: label.into(),
                sub: sub.into(),
                badge: None,
                action: PaletteAction::OpenOverlay(kind),
            });
        }
        out.push(PaletteEntry {
            scope: PaletteScope::Config,
            label: "Permission mode".into(),
            sub: format!("now: {}", self.permission_mode),
            badge: None,
            action: PaletteAction::CyclePermissionMode,
        });
        out.push(PaletteEntry {
            scope: PaletteScope::Config,
            label: "Verbosity".into(),
            sub: format!("now: {}", self.verbosity.label()),
            badge: None,
            action: PaletteAction::CycleVerbosity,
        });
        out.push(PaletteEntry {
            scope: PaletteScope::Config,
            label: "Reasoning effort".into(),
            sub: format!("now: {}", self.reasoning_effort),
            badge: None,
            action: PaletteAction::CycleReasoning,
        });
        // ---- SYSTEM ----------------------------------------------------------
        out.push(PaletteEntry {
            scope: PaletteScope::System,
            label: "Toggle sidebar".into(),
            sub: "show or hide the conversation list".into(),
            badge: None,
            action: PaletteAction::ToggleSidebar,
        });
        out.push(PaletteEntry {
            scope: PaletteScope::System,
            label: "Toggle inspector".into(),
            sub: "show or hide the right-hand pane".into(),
            badge: Some(if self.inspector_open { "OPEN".into() } else { "CLOSED".into() }),
            action: PaletteAction::ToggleInspector,
        });
        for tab in [
            InspectorTab::Stats,
            InspectorTab::Swarm,
            InspectorTab::Files,
            InspectorTab::Tools,
        ] {
            out.push(PaletteEntry {
                scope: PaletteScope::System,
                label: format!("Inspector: {}", tab.label()),
                sub: match tab {
                    InspectorTab::Stats => "per-turn prefill and decode speeds",
                    InspectorTab::Swarm => "background subagents and their board",
                    InspectorTab::Files => "the workspace tree",
                    InspectorTab::Tools => "every registered tool",
                }
                .into(),
                badge: if self.inspector_open && self.inspector_tab == tab {
                    Some("ACTIVE".into())
                } else {
                    None
                },
                action: PaletteAction::InspectorTab(tab),
            });
        }
        // ---- CONVERSATIONS ---------------------------------------------------
        for s in &self.sessions {
            let title = if s.task.trim().is_empty() {
                s.id.clone()
            } else {
                compact_line(&s.task, 56)
            };
            out.push(PaletteEntry {
                scope: PaletteScope::Session,
                label: title,
                sub: format!("{} · {}", s.model, s.reasoning_effort),
                badge: if self.active_session_id.as_deref() == Some(s.id.as_str()) {
                    Some("ACTIVE".into())
                } else {
                    None
                },
                action: PaletteAction::SelectSession(s.id.clone()),
            });
        }
        out
    }

    /// Which entries survive the query, as INDICES into `palette_entries`.
    ///
    /// Returning indices rather than clones is the same reason `flat_models`
    /// exists: the painter and the click/Enter handler walk ONE list, so the row
    /// that was drawn is the row that runs. Matched the way the web matches -
    /// label, sub-line or scope name.
    pub fn visible_palette_entries(&self) -> Vec<usize> {
        let q = self.palette_query.trim().to_ascii_lowercase();
        let mut out = Vec::new();
        for (i, e) in self.palette_entries.iter().enumerate() {
            let hits = q.is_empty()
                || e.label.to_ascii_lowercase().contains(&q)
                || e.sub.to_ascii_lowercase().contains(&q)
                || e.scope.label().to_ascii_lowercase().contains(&q);
            if hits {
                out.push(i);
            }
        }
        out
    }

    /// The commands matching what has been typed so far, as indices into
    /// `slash_options`.
    ///
    /// `/` alone lists every advertised command; `/pl` narrows to `/plan`. An
    /// empty result closes the picker, which is how a name the manifest does not
    /// carry falls back to being plain text the operator can still send.
    ///
    /// The picker completes the command TOKEN only. The moment anything but the
    /// token is in the composer - a space and the start of an argument - there
    /// is nothing left to complete, so the list empties and Enter reaches the
    /// send arm. A prefix filter over the first word would keep matching
    /// `/plan do the thing` forever and re-accept on every Enter, eating the
    /// arguments the operator was typing.
    pub fn filtered_slash_options(&self) -> Vec<usize> {
        let typed = self.composer.trim_start();
        let Some(rest) = typed.strip_prefix('/') else {
            return Vec::new();
        };
        if rest.chars().any(char::is_whitespace) {
            return Vec::new();
        }
        let q = rest.to_ascii_lowercase();
        self.slash_options
            .iter()
            .enumerate()
            .filter(|(_, o)| {
                o.name
                    .trim_start_matches('/')
                    .to_ascii_lowercase()
                    .starts_with(&q)
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// True while the picker should be on screen and answering keys.
    pub fn slash_picker_open(&self) -> bool {
        !self.filtered_slash_options().is_empty()
    }

    /// The highlighted row, clamped to the list that is actually on screen.
    ///
    /// The filter narrows under the highlight as the operator types - `slash_idx`
    /// 5 of ten on a bare `/` is one row once `p` follows - and a stored index
    /// that outruns its list is an Enter with nowhere to land. Clamping on READ
    /// instead of on every mutation keeps ONE source of truth: `slash_idx` is
    /// the operator's preference, `filtered_slash_options` is the list, and the
    /// two are resolved wherever they are used.
    pub fn focused_slash_idx(&self) -> usize {
        self.slash_idx
            .min(self.filtered_slash_options().len().saturating_sub(1))
    }

    /// True while the picker is on screen AND the keyboard belongs to it.
    ///
    /// The focus is half of it: the composer keeps its words after the operator
    /// tabs out, so a `/plan` left behind must not steal the arrows from the
    /// stream or the Enter from the sidebar. `slash_picker_open` is what the
    /// PAINT reads - the rows stay lit either way, because a list that vanished
    /// when focus moved is a list nobody can click back into.
    pub fn slash_picker_active(&self) -> bool {
        self.focus == WsFocus::Composer && self.slash_picker_open()
    }

    /// Put the highlighted command in the composer, followed by a space so the
    /// operator types arguments next. The trailing space is what closes the
    /// picker: `filtered_slash_options` yields nothing once the command is
    /// followed by whitespace, so the next Enter sends.
    pub fn accept_slash_option(&mut self, idx: usize) {
        if let Some(o) = self.slash_options.get(idx) {
            self.composer = format!("{} ", o.name);
            self.caret = self.composer.chars().count();
            self.slash_idx = 0;
            self.dirty = true;
        }
    }

    /// Open the palette, rebuilding its rows.
    ///
    /// Called from BOTH open paths - the Ctrl+K key and the click that opens it -
    /// so the two can never disagree about what is in the list. This is the
    /// pattern `open_model_picker` already uses for its own index and scroll.
    pub fn open_command_palette(&mut self) {
        self.overlay = OverlayKind::CommandPalette;
        self.palette_entries = self.build_palette_entries();
        self.palette_idx = 0;
        self.palette_scroll = 0;
        self.dirty = true;
    }

    /// Run the entry at `row` of the FILTERED list.
    pub fn run_palette_entry(&mut self, row: usize) {
        let vis = self.visible_palette_entries();
        let Some(abs) = vis.get(row).copied() else {
            return;
        };
        // Cloned before dispatch: the match arm needs `&mut self`, and holding a
        // borrow of an entry inside `self.palette_entries` while calling methods
        // on `self` is exactly the fight this avoids.
        let Some(entry) = self.palette_entries.get(abs).cloned() else {
            return;
        };
        self.dispatch_palette_action(&entry.action);
        // Close whatever the action did NOT already open. An action that opens an
        // overlay (Providers, the model picker, the theme picker) sets it, and
        // closing over it would undo the very thing the operator asked for.
        match entry.action {
            PaletteAction::OpenOverlay(_) | PaletteAction::InspectorTab(_) => {}
            _ => {
                self.overlay = OverlayKind::None;
                self.focus = WsFocus::Composer;
            }
        }
        self.dirty = true;
    }

    /// One arm per action, each a move of an existing click handler's body.
    fn dispatch_palette_action(&mut self, action: &PaletteAction) {
        match action {
            PaletteAction::CreateConversation => {
                self.send_cmd(WorkspaceCmd::CreateAndSelect { initial_prompt: None });
            }
            PaletteAction::ToggleSidebar => {
                self.sidebar_collapsed = !self.sidebar_collapsed;
            }
            PaletteAction::ToggleInspector => {
                self.inspector_open = !self.inspector_open;
            }
            PaletteAction::OpenOverlay(kind) => {
                self.overlay = *kind;
            }
            PaletteAction::SelectSession(sid) => {
                self.send_cmd(WorkspaceCmd::SelectSession(sid.clone()));
            }
            PaletteAction::InspectorTab(tab) => {
                // Open the pane if it was closed: an inspector tab picked from a
                // launcher must not land on a closed pane.
                if !self.inspector_open {
                    self.inspector_open = true;
                }
                self.inspector_tab = *tab;
                if let Some(sid) = self.active_session_id.clone() {
                    self.send_cmd(WorkspaceCmd::RefreshInspector {
                        tab: *tab,
                        session_id: Some(sid),
                    });
                }
            }
            PaletteAction::CyclePermissionMode => {
                // The pill's cycle, through the shared path: same order, same
                // endpoint, same optimism. No second copy to drift.
                self.cycle_permission_mode();
            }
            PaletteAction::CycleVerbosity => {
                let next = self.verbosity.next();
                self.set_verbosity(next, true);
            }
            PaletteAction::CycleReasoning => {
                let next = match self.reasoning_effort.as_str() {
                    "low" => "medium",
                    "medium" => "high",
                    _ => "low",
                };
                self.reasoning_effort = next.to_string();
                self.send_cmd(WorkspaceCmd::SaveConfigField {
                    key: "reasoning_effort",
                    value: serde_json::json!(next),
                });
            }
            PaletteAction::CompactContext => {
                if let Some(sid) = self.active_session_id.clone() {
                    self.send_cmd(WorkspaceCmd::CompactSession(sid));
                }
            }
            PaletteAction::StopOrContinue => {
                // The existing arm's shape: the command carries the session id,
                // and a stop with no active session does nothing.
                if let Some(sid) = self.active_session_id.clone() {
                    if self.session_running {
                        self.send_cmd(WorkspaceCmd::StopSession(sid));
                    } else {
                        self.send_cmd(WorkspaceCmd::ContinueSession(sid));
                    }
                }
            }
            PaletteAction::PauseOrResumeGoal => {
                // The existing arm's own rule: a paused goal resumes, anything
                // else pauses. Copied rather than re-derived so the two controls
                // cannot drift.
                let next = if self.goal_status.eq_ignore_ascii_case("paused") {
                    "resume"
                } else {
                    "pause"
                };
                self.goal_status = if next == "pause" { "paused".into() } else { "active".into() };
                self.send_cmd(WorkspaceCmd::GoalAction(next));
            }
            PaletteAction::ClearGoal => {
                self.goal.clear();
                self.goal_status.clear();
                self.goal_note.clear();
                self.send_cmd(WorkspaceCmd::ClearGoal);
            }
            PaletteAction::JumpLatest => {
                // The existing arm's rule, copied rather than re-derived.
                self.auto_follow = true;
                self.stream_scroll = self.last_max_stream_scroll;
            }
        }
    }

    pub fn reset_stats_ledger(&mut self) {
        self.stats_rows.clear();
        self.stats_totals = StatsTotals::default();
        self.stats_last_sample = None;
        self.stats_scroll = 0;
        self.stats_follow = true;
        self.ctx_tokens = 0;
        self.prompt_tokens = 0;
        self.cached_tokens = 0;
        self.cache_hit_pct = 0.0;
        self.cost_usd = 0.0;
        // `max_ctx_tokens` deliberately survives: it is a config bound about the
        // model, not a measurement about this session.
    }

    /// Cycle the permission mode exactly the way the pill does - one path, so
    /// the palette and the pill can never disagree on the order, the endpoint
    /// or the optimism. Safe -> autonomous -> read_only, the pill's own order;
    /// the value moves now and the server's clamped read-back
    /// (`PermissionModeChanged`) or the error notice corrects it, exactly as
    /// with the pill. Sends through the same `SaveConfigField`, which the
    /// network arm routes to `/api/security/permissions`.
    fn cycle_permission_mode(&mut self) {
        let cur = self.permission_mode.to_ascii_lowercase();
        self.permission_mode = match cur.as_str() {
            "safe" => "autonomous".into(),
            "autonomous" | "auto" => "read_only".into(),
            _ => "safe".into(),
        };
        self.send_cmd(WorkspaceCmd::SaveConfigField {
            key: "permissions_mode",
            value: serde_json::json!(self.permission_mode),
        });
    }

    /// Commit the sidebar's New Project form: a named project, created active.
    /// An empty name is refused here rather than sent, and the form stays open
    /// so the operator can see what is missing.
    fn submit_project_form(&mut self) {
        let name = self.project_name.trim().to_string();
        if name.is_empty() {
            return;
        }
        self.send_cmd(WorkspaceCmd::CreateProject { name });
        self.project_form_open = false;
        self.project_name.clear();
        self.dirty = true;
    }

    /// Set the interface motion level and persist it, the web's Motion segmented
    /// control. The native window has no animations of its own yet, but the
    /// value is shared config: a choice made here is honoured by the web and by
    /// any future native motion.
    fn set_motion(&mut self, level: &str) {
        self.ui_motion = crate::config::normalize_ui_motion(level);
        self.send_cmd(WorkspaceCmd::SaveConfigField {
            key: "ui_motion",
            value: serde_json::json!(self.ui_motion),
        });
        self.dirty = true;
    }

    /// Set the prompt send mode and persist it.
    fn set_send_mode(&mut self, mode: &str) {
        self.send_mode = crate::config::normalize_send_mode(mode);
        self.send_cmd(WorkspaceCmd::SaveConfigField {
            key: "send_mode",
            value: serde_json::json!(self.send_mode),
        });
        self.dirty = true;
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
                    *expanded = match mode {
                        VerbosityMode::Compact => *running,
                        VerbosityMode::Balanced => {
                            *running || tools.iter().any(|t| t.success == Some(false))
                        }
                        VerbosityMode::Verbose => true,
                    };
                }
                for t in tools.iter_mut() {
                    t.expanded = mode == VerbosityMode::Verbose
                        || (mode == VerbosityMode::Balanced && t.success == Some(false));
                }
            }
        }
        if persist {
            self.send_cmd(WorkspaceCmd::SaveConfigField {
                key: "display_verbosity",
                value: serde_json::json!(mode.as_str()),
            });
        }
        self.dirty = true;
    }

    fn ensure_activity_group(&mut self, is_replay: bool) -> usize {
        if let Some(idx) = self.items.len().checked_sub(1) {
            if let Some(TranscriptItem::ActivityGroup { turn_id, running, .. }) =
                self.items.get_mut(idx)
            {
                if *turn_id == self.active_turn_id && (*running || is_replay) {
                    return idx;
                }
            }
        }
        let default_expanded = match self.verbosity {
            VerbosityMode::Compact => !is_replay,
            VerbosityMode::Balanced => !is_replay,
            VerbosityMode::Verbose => true,
        };
        self.items.push(TranscriptItem::ActivityGroup {
            turn_id: self.active_turn_id,
            reasoning: String::new(),
            tools: Vec::new(),
            routed_skill: None,
            running: !is_replay,
            expanded: default_expanded,
            user_toggled: false,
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
            if *running {
                *running = false;
                if !*user_toggled {
                    *expanded = match self.verbosity {
                        VerbosityMode::Compact => false,
                        VerbosityMode::Balanced => tools.iter().any(|t| t.success == Some(false)),
                        VerbosityMode::Verbose => true,
                    };
                }
            }
        }
    }

    pub fn apply_event(&mut self, event: HarnessEvent, is_replay: bool) {
        match event {
            HarnessEvent::ToolCallWriting { tool } => {
                // Web parity: while the model's tool call is being written the
                // status line names it, and the finished card (ToolCallStarted)
                // replaces the line.
                if !is_replay {
                    self.writing_tool = Some(tool);
                    self.dirty = true;
                }
            }
            HarnessEvent::SessionStarted { .. } => {
                if !is_replay {
                    self.session_running = true;
                    self.session_failed = false;
                    // A new turn cannot inherit a previous one's in-progress row.
                    self.swarm_wait = None;
                    self.compaction_tokens = None;
                    self.model_retry = None;
                }
            }
            HarnessEvent::UserMessage {
                turn_id,
                content,
                attachments,
                ..
            } => {
                self.seal_activity_group();
                self.active_turn_id = Some(turn_id);
                let chips: Vec<AttachmentChip> = attachments
                    .iter()
                    .map(|a| AttachmentChip {
                        name: a.name.clone(),
                        kind: a.kind.clone(),
                        mime_type: a.mime_type.clone(),
                        size_bytes: a.size_bytes,
                    })
                    .collect();
                // A message with attachments but NO text is legal: the server's
                // guard allows it, and it only invents a placeholder prompt for
                // the runner. So the row is pushed when there is EITHER text or an
                // attachment, and an attachment-only message gets a label rather
                // than disappearing. This row used to be dropped on the floor by
                // `..` and the message vanished from the transcript - the same
                // silent-drop class as the thirteen events fixed earlier.
                if !content.trim().is_empty() || !chips.is_empty() {
                    self.items.push(TranscriptItem::User {
                        text: content,
                        attachments: chips,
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
                self.active_turn_id = Some(turn_id);
                if let Some(line) = routed_skill_line(&args, &label) {
                    // A routed skill is thinking, not an announcement: one
                    // line inside the activity group (the latest pick wins),
                    // and the group stays running for the work that follows.
                    let idx = self.ensure_activity_group(is_replay);
                    if let TranscriptItem::ActivityGroup { routed_skill, .. } = &mut self.items[idx] {
                        *routed_skill = Some(line);
                    }
                } else {
                    self.seal_activity_group();
                    self.items.push(TranscriptItem::SystemBanner {
                        label: if label.is_empty() {
                            format!("/{command}")
                        } else {
                            label
                        },
                        args,
                    });
                }
                if !is_replay && command.eq_ignore_ascii_case("goal") {
                    self.send_cmd(WorkspaceCmd::RefreshSessions);
                }
            }
            HarnessEvent::ThoughtDelta { delta } => {
                let idx = self.ensure_activity_group(is_replay);
                if let TranscriptItem::ActivityGroup { reasoning, .. } = &mut self.items[idx] {
                    if reasoning.len() < 8_192 {
                        reasoning.push_str(&delta);
                    }
                }
            }
            HarnessEvent::ToolCallStarted {
                call_id,
                tool,
                args,
            } => {
                // The call is complete enough to run: the writing line is done.
                self.writing_tool = None;
                let arg_summary = summarize_tool_args(&tool, &args);
                // De-dup across ALL groups, not just the active one: a repeated
                // call event across a message boundary used to add a second tool
                // row under a new group. One call id, one row - a replay never
                // mints another.
                let already_drawn = self.items.iter().any(|item| {
                    matches!(
                        item,
                        TranscriptItem::ActivityGroup { tools, .. }
                            if tools.iter().any(|t| t.call_id == call_id)
                    )
                });
                if !already_drawn {
                    let idx = self.ensure_activity_group(is_replay);
                    if let TranscriptItem::ActivityGroup { tools, .. } = &mut self.items[idx] {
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
                            t.output_preview = compact_line(&output, 520);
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
                // Tokens are flowing again: any retry row has served its purpose.
                self.model_retry = None;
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
                args,
                ..
            } => {
                if !self.seen_replay_perm_ids.contains(&perm_id) {
                    self.seen_replay_perm_ids.insert(perm_id.clone());
                    self.items.push(TranscriptItem::Permission {
                        action: permission_action(&tool, &args),
                        args: permission_args_json(&args),
                        args_expanded: false,
                        args_scroll: 0,
                        perm_id,
                        tool,
                        description,
                        decided: None,
                        always_allow: false,
                        reason: None,
                    });
                }
            }
            HarnessEvent::PermissionDecided {
                perm_id,
                approved,
                always_allow,
                reason,
                ..
            } => {
                for item in self.items.iter_mut().rev() {
                    if let TranscriptItem::Permission {
                        perm_id: id,
                        decided,
                        always_allow: always,
                        reason: why,
                        ..
                    } = item
                    {
                        if id == &perm_id {
                            *decided = Some(approved);
                            *always = always_allow;
                            *why = reason.clone();
                            break;
                        }
                    }
                }
            }
            HarnessEvent::ModeSwitchRequested {
                request_id,
                target_mode,
                reason,
                ..
            } => {
                // One item per request id: a replayed request must not stack a
                // second card on the first.
                if !self.items.iter().any(|i| matches!(
                    i,
                    TranscriptItem::ModeSwitch { request_id: id, .. } if id == &request_id
                )) {
                    self.items.push(TranscriptItem::ModeSwitch {
                        request_id,
                        target_mode,
                        reason,
                        decided: None,
                        applied_mode: String::new(),
                    });
                }
            }
            HarnessEvent::ModeSwitchDecided {
                request_id,
                approved,
                applied_mode,
                ..
            } => {
                if !applied_mode.is_empty() {
                    self.modify_mode = applied_mode.eq_ignore_ascii_case("modify");
                }
                for item in self.items.iter_mut().rev() {
                    if let TranscriptItem::ModeSwitch {
                        request_id: id,
                        decided,
                        applied_mode: applied,
                        ..
                    } = item
                    {
                        if id == &request_id {
                            *decided = Some(approved);
                            if !applied_mode.is_empty() {
                                *applied = applied_mode.clone();
                            }
                            break;
                        }
                    }
                }
                // A decision with no card (the operator toggled directly): the
                // indicator above is the outcome, so no transcript line is
                // invented for an action that had no request.
            }
            HarnessEvent::TokenUsageUpdate {
                current_context_tokens,
                max_context_tokens,
                prompt_tokens,
                completion_tokens,
                cached_tokens,
                cache_hit_rate_pct,
                estimated_cost_usd,
                ..
            } => {
                self.ctx_tokens = current_context_tokens;
                self.max_ctx_tokens = max_context_tokens.max(1);
                // A successful model answer means the retry resolved.
                self.model_retry = None;
                self.prompt_tokens = prompt_tokens;
                self.cached_tokens = cached_tokens;
                self.cache_hit_pct = cache_hit_rate_pct;
                self.cost_usd = estimated_cost_usd;
                // The Stats ledger. `completion_tokens` used to be swallowed by
                // the `..` above - the one number every decode rate needs, kept
                // in the event and thrown away on arrival, which is why the web
                // has a per-turn speeds surface and this window had a pill.
                //
                // The gap is CLIENT wall-clock between two samples. The wire
                // carries no server timestamp, so both surfaces are stuck with
                // the same limitation and the same formula - which is also why
                // the two ledgers agree by construction rather than by luck.
                let gap_secs = self
                    .stats_last_sample
                    .as_ref()
                    .map(|prev| prev.at.elapsed().as_secs_f64())
                    .unwrap_or(0.0);
                fold_usage_sample(
                    &mut self.stats_totals,
                    self.stats_last_sample.as_ref(),
                    &mut self.stats_rows,
                    prompt_tokens,
                    completion_tokens,
                    cached_tokens,
                    gap_secs,
                    is_replay,
                );
                self.stats_last_sample = Some(UsageSample {
                    prompt: prompt_tokens,
                    completion: completion_tokens,
                    at: std::time::Instant::now(),
                });
                self.dirty = true;
            }
            HarnessEvent::MemoryCompacted {
                before_tokens,
                after_tokens,
                messages_folded,
                ..
            } => {
                self.ctx_tokens = after_tokens;
                // The fold this event closes is no longer in progress.
                self.compaction_tokens = None;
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
                self.writing_tool = None;
                self.swarm_wait = None;
                self.compaction_tokens = None;
                self.model_retry = None;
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
                // A finished turn means no tool call is being written.
                self.writing_tool = None;
                // ...and nothing is still "in progress" in the composer row.
                self.swarm_wait = None;
                self.compaction_tokens = None;
                self.model_retry = None;
                // The turn's own summary, DRAWN. This used to be the second
                // write-only line in the crate: `status_note` has no reader, so
                // a completed turn ended with no footer at all - the operator
                // got no step count and no duration from the surface that ran
                // them. Pushed like its siblings (unconditionally, because a
                // replayed history rebuilds the transcript rather than
                // appending to it), so a reload shows the same ledger.
                self.items.push(TranscriptItem::Notice {
                    is_error: false,
                    text: format!("Done · {total_steps} steps · {duration_secs:.1}s"),
                });
                self.status_note = format!("Done · {total_steps} steps · {duration_secs:.1}s");
                // Close the turn in the Stats ledger.
                //
                // A turn can end having produced only ONE live sample - the one
                // that said "running" - and that sample has no gap to measure a
                // decode rate against. So the last row is backfilled from the
                // turn's own duration, which is the same pair the web uses
                // (cumulative completion ÷ run duration, not per-call) so the two
                // ledgers cannot disagree on the same session.
                //
                // It must not OVERWRITE a measured rate: a turn with several
                // samples already knows its own decode speed, and the average
                // over the whole run is a different number.
                if let Some(row) = self.stats_rows.last_mut() {
                    row.steps = Some(total_steps);
                    if row.decode.is_none() && duration_secs > 0.0 {
                        row.decode = Some((row.completion as f64 / duration_secs).round() as u32);
                        row.decode_from_duration = true;
                    }
                }
                if !is_replay {
                    self.send_cmd(WorkspaceCmd::RefreshSessions);
                    if self.inspector_open {
                        self.send_cmd(WorkspaceCmd::RefreshInspector {
                            tab: self.inspector_tab,
                            session_id: self.active_session_id.clone(),
                        });
                    }
                }
            }
            // ---- Everything below was silently dropped by `_ => {}`. ----
//
            // The catch-all was not laziness, it was the reason the native
            // window looked like a working surface while a swarm was invisible:
            // every one of these events reached the web console, and none of
            // them reached here. An operator watching an orchestrator run saw
            // the main thread's reasoning and nothing about the six workers it
            // had delegated to.
            HarnessEvent::IterationStep { step, max_steps } => {
                self.iteration_step = step;
                self.iteration_max = max_steps;
            }
            HarnessEvent::SubagentSpawned {
                subagent_id,
                role,
                task,
                ..
            } => {
                if !self.subagents.iter().any(|s| s.id == subagent_id) {
                    self.subagents.push(SubagentRow {
                        id: subagent_id,
                        role,
                        // One line: the task is a full prompt, and a row of the
                        // inspector is 200px wide.
                        task: compact_line(&task, 90),
                        last: String::new(),
                        status: "spawned".to_string(),
                        success: None,
                        summary: String::new(),
                        duration_secs: 0.0,
                    });
                }
            }
            HarnessEvent::SubagentUpdate {
                subagent_id,
                role,
                status,
                content,
                ..
            } => {
                // The worker's one live line. `delta_kind` says what kind of
                // delta it is, but the content is the thing an operator can
                // read, and a row is one line - so the kind is not prefixed.
                let last = compact_line(&content, 90);
                // An open sub-conversation takes the line too: it is the
                // timeline the operator is watching, and a message that only
                // reached the member row behind it would look dropped.
                if let Some(view) = self.worker_view.as_mut() {
                    if view.sub_id == subagent_id {
                        view.lines.push(format!(
                            "  [update] {}: {}",
                            if status.trim().is_empty() { "progress" } else { status.as_str() },
                            compact_line(&content, 96)
                        ));
                        view.loading = false;
                    }
                }
                if let Some(row) = self.subagents.iter_mut().find(|s| s.id == subagent_id) {
                    if !status.trim().is_empty() {
                        row.status = status;
                    }
                    if !role.trim().is_empty() {
                        row.role = role;
                    }
                    if !last.trim().is_empty() {
                        row.last = last;
                    }
                } else {
                    // An update for a subagent we never saw spawn (a replay that
                    // started mid-run) still deserves a row, or the Swarm tab
                    // stays empty while events say otherwise.
                    self.subagents.push(SubagentRow {
                        id: subagent_id,
                        role,
                        task: String::new(),
                        last,
                        status,
                        success: None,
                        summary: String::new(),
                        duration_secs: 0.0,
                    });
                }
            }
            HarnessEvent::SubagentCompleted {
                subagent_id,
                role,
                success,
                summary,
                duration_secs,
            } => {
                if let Some(row) = self.subagents.iter_mut().find(|s| s.id == subagent_id) {
                    row.role = role;
                    row.success = Some(success);
                    row.status = if success { "done" } else { "failed" }.to_string();
                    row.summary = compact_line(&summary, 120);
                    row.duration_secs = duration_secs;
                } else {
                    self.subagents.push(SubagentRow {
                        id: subagent_id,
                        role,
                        task: String::new(),
                        last: String::new(),
                        status: if success { "done" } else { "failed" }.to_string(),
                        success: Some(success),
                        summary: compact_line(&summary, 120),
                        duration_secs,
                    });
                }
            }
            HarnessEvent::SwarmBoardMessage {
                seq,
                sender,
                target,
                content,
                timestamp,
            } => {
                // The open worker's conversation gets the post too, before
                // `target` is flattened for the board row.
                if let Some(view) = self.worker_view.as_mut() {
                    let to_view = target.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(&view.sub_id));
                    if view.sub_id.eq_ignore_ascii_case(&sender) || to_view {
                        view.lines.push(format!(
                            "  [board] {sender} -> {}: {}",
                            target.as_deref().unwrap_or("*"),
                            compact_line(&content, 96)
                        ));
                        view.loading = false;
                    }
                }
                let target = target.unwrap_or_else(|| "*".to_string());
                let line = format!(
                    "#{seq}  {sender} -> {target}  ({})\n{content}",
                    // A bare timestamp is a wall of digits; keep the tail, which
                    // is the seconds.
                    timestamp
                        .rsplit(['T', ' '])
                        .next()
                        .unwrap_or("")
                        .trim_end_matches('Z')
                );
                // The inspector's own list starts as a placeholder hint ("Swarm board not
                // loaded yet.", the one empty-state recipe). A real post must REPLACE
                // that, not sit under it, or the tab shows "nothing here yet" above
                // a row that says otherwise.
                if self.swarm_board.is_empty() && self.inspector_swarm.len() == 1 {
                    self.inspector_swarm.clear();
                }
                if self.swarm_board.len() >= 200 {
                    self.swarm_board.remove(0);
                }
                self.swarm_board.push(line.clone());
                self.inspector_swarm.push(line);
                if self.inspector_swarm.len() > 200 {
                    self.inspector_swarm.remove(0);
                }
            }
            HarnessEvent::ArtifactCreated {
                id,
                title,
                kind,
                path,
                ..
            } => {
                let row = ArtifactRow {
                    id,
                    title,
                    kind,
                    path,
                };
                self.artifacts.insert(0, row.clone());
                // A notice in the transcript, because an artifact is something
                // the operator should see in the flow of the turn, not only in a
                // tab they have to open.
                self.items.push(TranscriptItem::Notice {
                    is_error: false,
                    text: format!(
                        "Artifact {} ({}): {}",
                        row.title,
                        row.kind,
                        if row.path.trim().is_empty() { row.id } else { row.path }
                    ),
                });
            }
            HarnessEvent::BrowserSnapshot {
                url,
                title,
                screenshot_url,
                console_errors,
                dom_summary,
            } => {
                self.last_browser = Some(BrowserRow {
                    url,
                    title,
                    dom_summary: compact_line(&dom_summary, 200),
                    console_errors: console_errors.len(),
                    screenshot: screenshot_url.filter(|s| !s.trim().is_empty()),
                });
            }
            HarnessEvent::PromptQueued {
                queue_id,
                content,
                position,
            } => {
                if !self.queue.iter().any(|q| q.queue_id == queue_id) {
                    self.queue.push(QueueRow {
                        queue_id,
                        content,
                        position,
                    });
                    self.queue.sort_by_key(|q| q.position);
                }
            }
            HarnessEvent::PromptDequeued { queue_id, .. } => {
                self.queue.retain(|q| q.queue_id != queue_id);
            }
            HarnessEvent::QueueUpdated { queue } => {
                // The authoritative list, rebuilt from the server's own rows
                // rather than guessed from a delta - the same reason the web
                // console re-reads the whole tray.
                //
                // THE FIELD NAME IS `id`. `queue_to_json_values` serializes
                // `QueuedPrompt` (src/web/handlers.rs:564-569, the struct at
                // src/state.rs:40-51) straight to JSON, so the wire carries
                // `id, content, attachments, slash_command, slash_args,
                // created_at`. Reading `queue_id` and `position` here - both
                // nonexistent on the wire - made every row filter_map to None, so
                // `self.queue` was always empty and the tray NEVER RENDERED A ROW.
                // The unit test passed only because it fabricated a payload the
                // real server never sends.
                //
                // There is no `position` field at all: the array order IS the
                // order, which is what `.enumerate()` below records.
                self.queue = queue
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, entry)| {
                        Some(QueueRow {
                            queue_id: entry.get("id")?.as_str()?.to_string(),
                            content: entry
                                .get("content")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            position: idx + 1,
                        })
                    })
                    .collect();
            }
            HarnessEvent::SteeringApplied { content } => {
                self.items.push(TranscriptItem::Notice {
                    is_error: false,
                    text: format!("Steered: {}", compact_line(&content, 200)),
                });
            }
            HarnessEvent::ToolRetryScheduled {
                tool,
                attempt,
                max_attempts,
                reason,
                ..
            } => {
                self.items.push(TranscriptItem::Notice {
                    is_error: false,
                    text: format!("Retrying {tool} (attempt {attempt} of {max_attempts}): {reason}"),
                });
            }
            HarnessEvent::SwarmWaiting { active, finished, elapsed_secs } => {
                // The web progress row, native. The guard can sit for
                // minutes after the answer already looks finished, and the
                // per-worker events alone never say how long it has waited.
                // `active: 0` is the final slice and clears the row.
                if !is_replay {
                    self.swarm_wait = if active == 0 {
                        None
                    } else {
                        Some((active, finished, elapsed_secs))
                    };
                }
            }
            HarnessEvent::CompactionPhase { active, estimated_tokens } => {
                // A fold is blocking work with no other native trace until it
                // ends. The composer's progress row says it is running, and the
                // fold's own `MemoryCompacted` (or `active: false`, a no-op
                // fold) closes it - so the row never claims work that did not
                // happen.
                if !is_replay {
                    self.compaction_tokens = if active { Some(estimated_tokens) } else { None };
                }
            }
            HarnessEvent::ModelRetryScheduled { attempt, max_attempts, delay_ms, reason } => {
                // The in-progress state beside the `Warning` the loop emits:
                // the warning is the prose, this is the numbers a row can show
                // without parsing it. Cleared when the stream moves again.
                if !is_replay {
                    self.model_retry = Some((attempt, max_attempts, delay_ms, reason));
                }
            }
            HarnessEvent::MetricsUpdate { .. } => {
                // Host telemetry. The top-nav strip is the only native surface
                // that could show it and it is already crowded with context
                // numbers; the same figures are pushed to the tray console. Not
                // dropped so much as deliberately not drawn - and recorded as
                // such rather than left looking like an oversight.
            }
        }
        // Keep long-horizon UI memory bounded cleanly.
        if self.items.len() > 400 {
            let excess = self.items.len() - 400;
            self.items.drain(0..excess);
        }
        self.dirty = true;
    }

    pub fn submit_composer(&mut self) {
        let trimmed = self.composer.trim().to_string();
        // While a worker's conversation is open the composer is its message
        // box: the text goes to that worker on the swarm board, not to the
        // session. A retired worker is read-only, so nothing is sent.
        let reply_to = self.worker_view.as_ref().map(|v| (v.sub_id.clone(), v.read_only));
        if let Some((sub_id, read_only)) = reply_to {
            if trimmed.is_empty() || read_only {
                return;
            }
            if let Some(sid) = self.active_session_id.clone() {
                self.send_cmd(WorkspaceCmd::PostWorkerMessage {
                    session_id: sid,
                    sub_id,
                    content: trimmed,
                });
            }
            self.composer.clear();
            self.caret = 0;
            self.dirty = true;
            return;
        }
        // An attachment-only message is legal on the server - the guard in
        // `send_session_message` allows empty content with attachments - so
        // refusing to send here dropped an image the operator staged and left
        // the chips on screen with nothing happening. A dropped file that
        // cannot be sent is a lie either way.
        if trimmed.is_empty() && self.staged_attachments.is_empty() {
            return;
        }
        self.composer.clear();
        self.caret = 0;
        self.auto_follow = true;
        self.launch_prompt(trimmed);
    }

    /// Leave the worker sub-conversation. The composer text is kept: the
    /// operator may have started a note, and backing out must not erase it.
    pub fn close_worker_view(&mut self) {
        self.worker_view = None;
        self.dirty = true;
    }

    fn launch_prompt(&mut self, prompt: String) {
        if prompt.starts_with("/goal ") {
            let arg = prompt.strip_prefix("/goal ").unwrap_or("").trim();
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
            // Whatever was dropped onto the window goes with the prompt, and goes only
            // once: the staged list is cleared as it is sent.
            let attachments = std::mem::take(&mut self.staged_attachments);
            self.send_cmd(WorkspaceCmd::SendPrompt {
                session_id: sid.clone(),
                content: prompt,
                mode: self.send_mode.clone(),
                attachments,
            });
            self.dirty = true;
        } else {
            self.session_running = true;
            if prompt.is_empty() && self.staged_attachments.is_empty() {
                // Nothing at all: creating an empty conversation from Enter on
                // a blank composer is a wasted session nobody asked for.
                self.dirty = true;
                return;
            }
            // No session yet, and something to send: `CreateAndSelect` carries a
            // prompt, and the attachments the operator staged would be
            // abandoned here while their chips stayed on screen. Put them in
            // the composer instead: the send path then carries them, which is
            // where the chips say they will go.
            let staged = std::mem::take(&mut self.staged_attachments);
            if !staged.is_empty() {
                let names: Vec<String> =
                    staged.iter().map(|a| a.name.clone()).collect();
                let note = format!(
                    "Attached {} first — open the conversation, then send again to include {}.",
                    names.join(", "),
                    if names.len() == 1 { "it".to_string() } else { "them".to_string() }
                );
                self.items.push(TranscriptItem::Notice {
                    is_error: false,
                    text: note,
                });
                self.staged_attachments = staged;
            }
            if !prompt.is_empty() {
                self.send_cmd(WorkspaceCmd::CreateAndSelect {
                    initial_prompt: Some(prompt),
                });
            }
        }
        self.dirty = true;
    }

    pub fn cursor_icon(&self) -> winit::window::CursorIcon {
        if self.dragging_file {
            // The OS has a file over the window: the cursor is the invitation.
            return winit::window::CursorIcon::Copy;
        }
        match &self.hover {
            Some(WsHit::ComposerBox | WsHit::FocusProviderField(_)) => {
                winit::window::CursorIcon::Text
            }
            Some(_) => winit::window::CursorIcon::Pointer,
            None => winit::window::CursorIcon::Default,
        }
    }

    pub fn handle_key(&mut self, text: Option<&str>, key: Option<NamedKey>) {
        let ctrl = self.modifiers.state().control_key();
        let shift = self.modifiers.state().shift_key();

        if ctrl {
            if let Some(t) = text {
                match t {
                    "\u{16}" | "v" | "V" => {
                        if let Ok(clip) = paste_from_clip() {
                            let clean = clip.trim_end_matches(&['\r', '\n'][..]);
                            match self.overlay {
                                OverlayKind::CommandPalette => {
                                    self.palette_query.push_str(clean);
                                }
                                OverlayKind::Providers => match self.provider_edit_field {
                                    1 => self.provider_edit_base.push_str(clean.trim()),
                                    2 => self.provider_edit_key.push_str(clean.trim()),
                                    3 => self.provider_edit_model.push_str(clean.trim()),
                                    _ => self.provider_search.push_str(clean.trim()),
                                },
                                // Deliberately NOT pasting into the composer: this runs before the
                                // overlay block, so it would paste behind any open modal.
                                // Only a field an overlay actually owns takes a paste.
                                _ => {}
                            }
                        }
                        self.dirty = true;
                        return;
                    }
                    "\u{b}" | "k" | "K" => {
                        // Open through the same call the click path uses, so the
                        // two openings cannot build different lists.
                        self.overlay = if self.overlay == OverlayKind::CommandPalette {
                            self.focus = WsFocus::Composer;
                            OverlayKind::None
                        } else {
                            self.open_command_palette();
                            self.palette_query.clear();
                            self.focus = WsFocus::OverlaySearch;
                            OverlayKind::CommandPalette
                        };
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
                    "\u{2}" | "b" | "B" => {
                        self.sidebar_collapsed = !self.sidebar_collapsed;
                        self.dirty = true;
                        return;
                    }
                    "\u{9}" | "i" | "I" => {
                        self.toggle_inspector();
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

        // The sidebar's New Project form owns typing while it is open. It is
        // not a modal, but a text field without a caret is a field you cannot
        // use - so it takes the keys, and gives them back when it closes.
        if self.project_form_open && self.overlay == OverlayKind::None {
            match key {
                Some(NamedKey::Escape) => {
                    self.project_form_open = false;
                    self.project_name.clear();
                }
                Some(NamedKey::Enter) => self.submit_project_form(),
                Some(NamedKey::Backspace) => {
                    self.project_name.pop();
                }
                Some(NamedKey::Space) => self.project_name.push(' '),
                _ => {
                    if let Some(t) = text {
                        for ch in t.chars() {
                            if !ch.is_control() {
                                self.project_name.push(ch);
                            }
                        }
                    }
                }
            }
            self.dirty = true;
            return;
        }

        if self.overlay != OverlayKind::None {
            match key {
                // The stall monitor's model field owns typing while focused.
                // Escape backs out of the FIELD first, so one Escape never
                // throws away the whole hub from inside a text box.
                Some(NamedKey::Escape)
                    if self.overlay == OverlayKind::Settings
                        && self.settings_editing_stall_model =>
                {
                    self.settings_editing_stall_model = false;
                    self.dirty = true;
                    return;
                }
                Some(NamedKey::Enter)
                    if self.overlay == OverlayKind::Settings
                        && self.settings_editing_stall_model =>
                {
                    let model = self.stall_monitor_model.trim().to_string();
                    self.stall_monitor_model = model.clone();
                    self.send_cmd(WorkspaceCmd::SaveConfigField {
                        key: "stall_monitor_model",
                        value: serde_json::json!(model),
                    });
                    self.settings_editing_stall_model = false;
                    self.dirty = true;
                    return;
                }
                Some(NamedKey::Backspace)
                    if self.overlay == OverlayKind::Settings
                        && self.settings_editing_stall_model =>
                {
                    self.stall_monitor_model.pop();
                    self.dirty = true;
                    return;
                }
                // Every overlay closes on Escape, so this is the one place the
                // MOMENTARY state must be cleared too: a draft that survives its
                // own dialog is a draft the operator sees reappear later.
                Some(NamedKey::Escape) => {
                    self.overlay = OverlayKind::None;
                    self.rename_session_id = None;
                    self.rename_draft.clear();
                    self.rename_caret = 0;
                    // A pending delete must die with its dialog. A stale id here
                    // means a later confirm deletes the WRONG conversation.
                    self.pending_delete_session = None;
                    self.focus = WsFocus::Composer;
                    self.dirty = true;
                    return;
                }
                // The Settings hub's own keys: Tab walks the section rail, the
                // arrows move the selection, Enter runs it through the click
                // arms. All inside the overlay block, ahead of its catch-all,
                // so none of them leak to the composer behind the modal.
                Some(NamedKey::Tab) if self.overlay == OverlayKind::Settings => {
                    self.settings_section = self.settings_section.step(!shift);
                    self.settings_idx = 0;
                    self.settings_scroll = 0;
                    self.settings_editing_stall_model = false;
                    self.dirty = true;
                    return;
                }
                Some(NamedKey::ArrowUp) if self.overlay == OverlayKind::Settings => {
                    self.settings_move(-1);
                    return;
                }
                Some(NamedKey::ArrowDown) if self.overlay == OverlayKind::Settings => {
                    self.settings_move(1);
                    return;
                }
                Some(NamedKey::Enter) if self.overlay == OverlayKind::Settings => {
                    self.settings_activate();
                    return;
                }
                Some(NamedKey::Backspace) if self.overlay == OverlayKind::Providers => {
                    match self.provider_edit_field {
                        1 => { self.provider_edit_base.pop(); }
                        2 => { self.provider_edit_key.pop(); }
                        3 => { self.provider_edit_model.pop(); }
                        _ => { self.provider_search.pop(); }
                    }
                    self.dirty = true;
                    return;
                }
                Some(NamedKey::Tab) if self.overlay == OverlayKind::Providers => {
                    if self.provider_selected_idx.is_some() || !self.provider_edit_id.is_empty() {
                        self.provider_edit_field = (self.provider_edit_field + 1) % 4;
                    }
                    self.dirty = true;
                    return;
                }
                Some(NamedKey::Backspace) if self.overlay == OverlayKind::CommandPalette => {
                    self.palette_query.pop();
                    self.dirty = true;
                    return;
                }
                // The palette's own arrow keys, and they MUST sit here - above the
                // generic `Some(NamedKey::ArrowUp)` arm further down. A guard placed
                // after it is unreachable, which would leave the palette
                // keyboard-dead while looking wired up: the same bug class the note
                // on the overlay keys describes.
                //
                // They clamp rather than wrap. The web wraps at the ends of its
                // list; the native's theme and model pickers both clamp, and a
                // launcher whose highlight jumps from last to first on one more
                // press is a launcher that runs the wrong command.
                Some(NamedKey::ArrowUp) if self.overlay == OverlayKind::CommandPalette => {
                    if !self.palette_entries.is_empty() {
                        self.palette_idx = self.palette_idx.saturating_sub(1);
                        if self.palette_idx < self.palette_scroll {
                            self.palette_scroll = self.palette_idx;
                        }
                        self.dirty = true;
                    }
                    return;
                }
                Some(NamedKey::ArrowDown) if self.overlay == OverlayKind::CommandPalette => {
                    let n = self.visible_palette_entries().len();
                    if n > 0 {
                        self.palette_idx = (self.palette_idx + 1).min(n - 1);
                        if self.palette_idx >= self.palette_scroll + 6 {
                            self.palette_scroll = self.palette_idx.saturating_sub(5);
                        }
                        self.dirty = true;
                    }
                    return;
                }
                // Enter runs the HIGHLIGHTED row, through the same index list the
                // painter walked. The old arm searched `self.sessions` for the first
                // title containing the query and selected THAT - so an operator who
                // had arrowed down to the fourth row and pressed Enter still got the
                // first one, and with an empty query it picked `sessions[0]`
                // whatever the operator was looking at. The palette is a launcher
                // now, not a title filter.
                Some(NamedKey::Enter) if self.overlay == OverlayKind::CommandPalette => {
                    self.run_palette_entry(self.palette_idx);
                    return;
                }
                    // The picker's keys are handled INSIDE the overlay block. `_ =>` below would
                    // otherwise swallow them: an overlay's keys must be matched before
                    // the generic text-insertion arm, or the picker is dead on the
                    // keyboard while looking wired up.
                    // The theme picker's keys: arrows move the highlight, Enter applies.
                    // Inside the OVERLAY block, ahead of its catch-all `return`,
                    // for the same reason the model picker's are: a key that
                    // falls through reaches the composer behind the modal.
                    Some(NamedKey::ArrowUp) if self.overlay == OverlayKind::ThemePicker => {
                    let n = crate::ui_infra::BUILTIN_THEMES.len();
                    if n > 0 {
                    self.theme_picker_idx = self.theme_picker_idx.saturating_sub(1);
                    self.dirty = true;
                    }
                    return;
                    }
                    Some(NamedKey::ArrowDown) if self.overlay == OverlayKind::ThemePicker => {
                    let n = crate::ui_infra::BUILTIN_THEMES.len();
                    if n > 0 {
                    self.theme_picker_idx = (self.theme_picker_idx + 1).min(n - 1);
                    self.dirty = true;
                    }
                    return;
                    }
                    Some(NamedKey::Enter) if self.overlay == OverlayKind::ThemePicker => {
                    let idx = self.theme_picker_idx;
                    self.apply_theme_at(idx);
                    return;
                    }
                    Some(NamedKey::ArrowUp) if self.overlay == OverlayKind::ModelPicker => {
                    let n = self.flat_models().len();
                    if n > 0 {
                    self.model_picker_idx = self.model_picker_idx.saturating_sub(1);
                    if self.model_picker_idx < self.model_picker_scroll {
                    self.model_picker_scroll = self.model_picker_idx;
                    }
                    self.dirty = true;
                    }
                    return;
                    }
                    Some(NamedKey::ArrowDown) if self.overlay == OverlayKind::ModelPicker => {
                    let n = self.flat_models().len();
                    if n > 0 {
                    self.model_picker_idx = (self.model_picker_idx + 1).min(n - 1);
                    if self.model_picker_idx >= self.model_picker_scroll + 8 {
                    self.model_picker_scroll = self.model_picker_idx.saturating_sub(7);
                    }
                    self.dirty = true;
                    }
                    return;
                    }
                // The rename overlay's keys: typing, backspace, arrows, Enter.
                //
                // These live in the OVERLAY block, ahead of its catch-all `return`, for the same
                // reason the picker's do: a key that falls through reaches the composer behind
                // the modal. Text arrives as `text` with `key == None`. Escape is NOT here: the
                // arm above matches it first and now clears the rename state too.
                Some(NamedKey::Enter) if self.overlay == OverlayKind::RenameSession => {
                    let draft = self.rename_draft.trim().to_string();
                    if let (Some(id), false) = (self.rename_session_id.clone(), draft.is_empty()) {
                        self.send_cmd(WorkspaceCmd::RenameSession {
                            session_id: id,
                            title: draft,
                        });
                        self.overlay = OverlayKind::None;
                        self.rename_session_id = None;
                        self.rename_draft.clear();
                        self.rename_caret = 0;
                        self.focus = WsFocus::Composer;
                    } else if draft.is_empty() {
                        self.items.push(TranscriptItem::Notice {
                            is_error: false,
                            text: "Type a name first — the conversation keeps its current one.".to_string(),
                        });
                    }
                    self.dirty = true;
                    return;
                }
                Some(NamedKey::Backspace) if self.overlay == OverlayKind::RenameSession => {
                    if self.rename_caret > 0 && !self.rename_draft.is_empty() {
                        let mut chars: Vec<char> = self.rename_draft.chars().collect();
                        chars.remove(self.rename_caret - 1);
                        self.rename_draft = chars.into_iter().collect();
                        self.rename_caret -= 1;
                    }
                    self.dirty = true;
                    return;
                }
                Some(NamedKey::Delete) if self.overlay == OverlayKind::RenameSession => {
                    let mut chars: Vec<char> = self.rename_draft.chars().collect();
                    if self.rename_caret < chars.len() {
                        chars.remove(self.rename_caret);
                        self.rename_draft = chars.into_iter().collect();
                    }
                    self.dirty = true;
                    return;
                }
                Some(NamedKey::ArrowLeft) if self.overlay == OverlayKind::RenameSession => {
                    self.rename_caret = self.rename_caret.saturating_sub(1);
                    self.dirty = true;
                    return;
                }
                Some(NamedKey::ArrowRight) if self.overlay == OverlayKind::RenameSession => {
                    let len = self.rename_draft.chars().count();
                    if self.rename_caret < len {
                        self.rename_caret += 1;
                    }
                    self.dirty = true;
                    return;
                }
                Some(NamedKey::Home) if self.overlay == OverlayKind::RenameSession => {
                    self.rename_caret = 0;
                    self.dirty = true;
                    return;
                }
                Some(NamedKey::End) if self.overlay == OverlayKind::RenameSession => {
                    self.rename_caret = self.rename_draft.chars().count();
                    self.dirty = true;
                    return;
                }
                // Space arrives as a NAMED key on most platforms, not as text,
                // so the text-insertion arm below never sees it. Without this the
                // rename field silently dropped every space.
                Some(NamedKey::Space) if self.overlay == OverlayKind::RenameSession => {
                    let mut chars: Vec<char> = self.rename_draft.chars().collect();
                    let idx = self.rename_caret.min(chars.len());
                    chars.insert(idx, ' ');
                    self.rename_draft = chars.into_iter().collect();
                    self.rename_caret += 1;
                    self.dirty = true;
                    return;
                }
                Some(NamedKey::Tab) if self.overlay == OverlayKind::RenameSession => {
                    // One field: Tab moves between the field and the two buttons,
                    // and there is nothing to cycle. Pressing Enter is the commit.
                    self.dirty = true;
                    return;
                }
                Some(NamedKey::Enter) if self.overlay == OverlayKind::ModelPicker => {
                    let picked = self
                    .flat_models()
                    .get(self.model_picker_idx)
                    .map(|m| m.id.clone());
                    if let Some(model) = picked {
                        self.overlay = OverlayKind::None;
                        self.send_cmd(WorkspaceCmd::SetModel(model));
                    }
                    return;
                }

                _ => {
                    if self.overlay == OverlayKind::RenameSession && !ctrl {
                        if let Some(t) = text {
                            for ch in t.chars() {
                                if !ch.is_control() {
                                    let mut chars: Vec<char> = self.rename_draft.chars().collect();
                                    let idx = self.rename_caret.min(chars.len());
                                    chars.insert(idx, ch);
                                    self.rename_draft = chars.into_iter().collect();
                                    self.rename_caret += 1;
                                }
                            }
                            self.dirty = true;
                        }
                        return;
                    }
                    if self.overlay == OverlayKind::Providers && !ctrl {
                        if let Some(t) = text {
                            let target = match self.provider_edit_field {
                                1 => &mut self.provider_edit_base,
                                2 => &mut self.provider_edit_key,
                                3 => &mut self.provider_edit_model,
                                _ => &mut self.provider_search,
                            };
                            for ch in t.chars() {
                                if !ch.is_control() {
                                    target.push(ch);
                                }
                            }
                            self.dirty = true;
                        }
                        return;
                    }
                    if self.overlay == OverlayKind::CommandPalette && !ctrl {
                        if let Some(t) = text {
                            for ch in t.chars() {
                                if !ch.is_control() {
                                    self.palette_query.push(ch);
                                }
                            }
                            self.dirty = true;
                        }
                        return;
                    }

                    if self.overlay == OverlayKind::Settings
                        && self.settings_editing_stall_model
                        && !ctrl
                    {
                        if let Some(t) = text {
                            for ch in t.chars() {
                                if !ch.is_control() {
                                    self.stall_monitor_model.push(ch);
                                }
                            }
                        } else if key == Some(NamedKey::Space) {
                            // Space arrives as a named key on most platforms,
                            // not as text.
                            self.stall_monitor_model.push(' ');
                        }
                        self.dirty = true;
                        return;
                    }

                    // An overlay is open and no arm above consumed this key. It is
                    // a MODAL: nothing reaches the composer from behind it.
                    // Settings, Automations, ModelPicker and Skills own no text
                    // field, so the correct handling of a keystroke for them is to
                    // ignore it. This line closes the fall-through.
                    return;
                }
            }
        }

        match key {
            // The slash picker's keys, and they MUST sit above the generic
            // composer arms: a guard placed after `Some(NamedKey::ArrowUp)` is
            // unreachable, which is how the palette was keyboard-dead once
            // already. The picker is not an overlay - it lives beside the
            // composer it fills - so its keys belong to this match, ahead of the
            // arms that move the caret and change focus. `slash_picker_active`
            // adds the focus to the guard, so a `/plan` left in the composer
            // cannot steal the stream's arrows while the operator scrolls.
            //
            // They clamp rather than wrap, for the palette's reason: a highlight
            // that jumps from last to first on one more press is a picker that
            // runs the wrong command.
            Some(NamedKey::ArrowUp) if self.slash_picker_active() => {
                self.slash_idx = self.slash_idx.saturating_sub(1);
                self.dirty = true;
                return;
            }
            Some(NamedKey::ArrowDown) if self.slash_picker_active() => {
                let n = self.filtered_slash_options().len();
                if self.slash_idx + 1 < n {
                    self.slash_idx += 1;
                }
                self.dirty = true;
                return;
            }
            // Enter and Tab accept the HIGHLIGHTED command, read through the clamped
            // index: a list that narrowed under the highlight still has a first row
            // to accept, so Enter can only ever do nothing when the picker is
            // closed - and then this arm does not match and the send below runs.
            // A picker that ate a send would be worse than no picker.
            Some(NamedKey::Enter) | Some(NamedKey::Tab) if self.slash_picker_active() => {
                let rows = self.filtered_slash_options();
                if let Some(&idx) = rows.get(self.focused_slash_idx()) {
                    self.accept_slash_option(idx);
                    return;
                }
            }
            Some(NamedKey::Escape) if self.slash_picker_active() => {
                // Resets the highlight. There is no dismissed flag to set: what
                // the picker shows is DERIVED from the live composer, so a
                // dismissal flag would be a second source of truth for what is
                // on screen. Typing keeps filtering, and the rows keep matching.
                self.slash_idx = 0;
                self.dirty = true;
                return;
            }
            Some(NamedKey::Tab) => {
                self.focus = match (self.focus, shift) {
                    (WsFocus::Composer, false) => WsFocus::Sidebar,
                    (WsFocus::Sidebar, false) => WsFocus::Stream,
                    (WsFocus::Stream, false) => WsFocus::Composer,
                    (WsFocus::Composer, true) => WsFocus::Stream,
                    (WsFocus::Stream, true) => WsFocus::Sidebar,
                    (WsFocus::Sidebar, true) => WsFocus::Composer,
                    _ => WsFocus::Composer,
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
                if self.caret < max {
                    self.caret += 1;
                }
            }
            Some(NamedKey::Home) if self.focus == WsFocus::Composer => self.caret = 0,
            Some(NamedKey::End) if self.focus == WsFocus::Composer => {
                self.caret = self.composer.chars().count()
            }
            Some(NamedKey::ArrowUp) => {
                if self.focus == WsFocus::Sidebar {
                    let idx = self
                        .active_session_id
                        .as_ref()
                        .and_then(|id| self.sessions.iter().position(|s| &s.id == id))
                        .unwrap_or(0);
                    if idx > 0 {
                        let prev = self.sessions[idx - 1].id.clone();
                        self.send_cmd(WorkspaceCmd::SelectSession(prev));
                    }
                } else if self.focus == WsFocus::Stream {
                    self.scroll_stream(-3);
                }
            }
            Some(NamedKey::ArrowDown) => {
                if self.focus == WsFocus::Sidebar {
                    let idx = self
                        .active_session_id
                        .as_ref()
                        .and_then(|id| self.sessions.iter().position(|s| &s.id == id))
                        .unwrap_or(0);
                    if idx + 1 < self.sessions.len() {
                        let next = self.sessions[idx + 1].id.clone();
                        self.send_cmd(WorkspaceCmd::SelectSession(next));
                    }
                } else if self.focus == WsFocus::Stream {
                    self.scroll_stream(3);
                }
            }
            Some(NamedKey::PageUp) => self.scroll_stream(-12),
            Some(NamedKey::PageDown) => self.scroll_stream(12),
            Some(NamedKey::Escape) => {
                if self.worker_view.is_some() {
                    // Back to the swarm list first: while a worker's view is
                    // open Escape means "close this", not "stop the turn".
                    self.close_worker_view();
                } else if self.session_running {
                    if let Some(sid) = self.active_session_id.clone() {
                        self.send_cmd(WorkspaceCmd::StopSession(sid));
                    }
                }
            }
            Some(NamedKey::Space) if self.focus == WsFocus::Composer => self.insert_char(' '),
            _ => {
                if self.focus == WsFocus::Composer && !ctrl {
                    if let Some(t) = text {
                        self.insert_str(t);
                    }
                }
            }
        }
        self.dirty = true;
    }

    pub fn insert_char(&mut self, ch: char) {
        let byte_idx = byte_index_of_char(&self.composer, self.caret);
        self.composer.insert(byte_idx, ch);
        self.caret += 1;
    }

    pub fn insert_str(&mut self, s: &str) {
        for ch in s.chars() {
            if ch == '\n' || !ch.is_control() {
                self.insert_char(ch);
            }
        }
    }

    fn toggle_inspector(&mut self) {
        self.inspector_open = !self.inspector_open;
        if self.inspector_open {
            self.send_cmd(WorkspaceCmd::RefreshInspector {
                tab: self.inspector_tab,
                session_id: self.active_session_id.clone(),
            });
        }
        self.dirty = true;
    }

    pub fn scroll_stream(&mut self, delta: i32) {
        let max_s = self.last_max_stream_scroll;
        if delta < 0 {
            self.stream_scroll = self.stream_scroll.saturating_sub(delta.unsigned_abs() as usize);
            self.auto_follow = false;
        } else {
            self.stream_scroll = (self.stream_scroll + delta as usize).min(max_s);
            if self.stream_scroll >= max_s {
                self.auto_follow = true;
            }
        }
        self.dirty = true;
    }

    pub fn handle_wheel(&mut self, delta: MouseScrollDelta) {
        let px_step = match delta {
            MouseScrollDelta::LineDelta(_, y) => -(y * 48.0).round() as i32,
            MouseScrollDelta::PixelDelta(pos) => -(pos.y).round() as i32,
        };
        // An open argument disclosure owns the wheel under the pointer: it is
        // the one region with its own overflow, and scrolling the stream
        // behind it would slide the card out from under the cursor instead.
        // Only when no overlay is up - an overlay covers (or sits over) the
        // dock, and its own scroll must win.
        if self.overlay == OverlayKind::None {
            if let Some((perm_id, area, total_h)) = self.perm_args_view.clone() {
                if self.pointer.is_some_and(|(x, y)| rect_contains(area, x, y)) {
                    let max_scroll =
                        ((total_h - area.h).max(0.0) / PERM_ARGS_LINE_H).ceil() as usize;
                    let step = ((-px_step).unsigned_abs() as usize).max(1);
                    if let Some(TranscriptItem::Permission { args_scroll, .. }) = self
                        .items
                        .iter_mut()
                        .rev()
                        .find(|i| matches!(i, TranscriptItem::Permission { perm_id: id, .. } if *id == perm_id))
                    {
                        if px_step < 0 {
                            *args_scroll = args_scroll.saturating_sub(step);
                        } else {
                            *args_scroll = (*args_scroll + step).min(max_scroll);
                        }
                    }
                    self.dirty = true;
                    return;
                }
            }
        }
        // The Settings hub's page pane scrolls under the wheel when the pointer
        // is over it. Checked first: the hub covers the surfaces below, so a
        // wheel over it must not scroll the stream or the rail behind it.
        if self.overlay == OverlayKind::Settings {
            let content = settings_content_rect(overlay_card_rect(
                self.size.0,
                self.size.1,
                SETTINGS_CARD_CAP,
            ));
            if self
                .pointer
                .is_some_and(|(x, y)| rect_contains(content, x, y))
            {
                let max_scroll = self.settings_items().len().saturating_sub(1);
                if px_step < 0 {
                    self.settings_scroll = self
                        .settings_scroll
                        .saturating_sub(((-px_step) as usize / 24).max(1));
                } else {
                    self.settings_scroll = (self.settings_scroll
                        + (px_step as usize / 24).max(1))
                    .min(max_scroll);
                }
                // Keep the keyboard selection inside the window that moved.
                let visible = layout_settings(
                    &self.settings_items(),
                    content,
                    self.settings_scroll,
                )
                .len()
                .max(1);
                if self.settings_idx < self.settings_scroll {
                    self.settings_idx = self.settings_scroll;
                } else if self.settings_idx >= self.settings_scroll + visible {
                    self.settings_idx = self.settings_scroll + visible - 1;
                }
                self.dirty = true;
                return;
            }
        }
        let in_sidebar = !self.sidebar_collapsed
            && self.pointer.is_some_and(|(x, _)| x < L.sidebar_w);
        // The Stats ledger scrolls, and ONLY the Stats ledger. The guard is the
        // tab plus the pointer's position inside the drawer, so a wheel over the
        // Files or Tools tab - or over the stream the drawer sits on - keeps the
        // behaviour it had before this branch existed.
        let in_stats = self.inspector_open
            && self.inspector_tab == InspectorTab::Stats
            && self.pointer.is_some_and(|(x, _)| x >= self.size.0 - L.inspector_w);
        if in_stats {
            let max_start = self.stats_rows.len().saturating_sub(1);
            if px_step < 0 {
                self.stats_follow = false;
                self.stats_scroll = self.stats_scroll.saturating_sub(((-px_step) as usize / 20).max(1));
            } else {
                self.stats_scroll =
                    (self.stats_scroll + (px_step as usize / 20).max(1)).min(max_start);
                // Reaching the bottom pins back to the tail.
                self.stats_follow = self.stats_scroll >= max_start;
            }
        } else if in_sidebar {
            if px_step < 0 {
                self.sidebar_scroll = self.sidebar_scroll.saturating_sub((-px_step) as usize / 24);
            } else {
                let max_sb = self.sessions.len().saturating_sub(1);
                self.sidebar_scroll = (self.sidebar_scroll + (px_step as usize / 24).max(1)).min(max_sb);
            }
        } else {
            self.scroll_stream(px_step);
        }
        self.dirty = true;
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
            if self.overlay != OverlayKind::None {
                self.overlay = OverlayKind::None;
                self.focus = WsFocus::Composer;
                self.dirty = true;
                return true;
            }
            return false;
        };

        match hit {
            WsHit::SessionRow(idx) => {
                if let Some(s) = self.sessions.get(idx) {
                    let id = s.id.clone();
                    self.overlay = OverlayKind::None;
                    self.send_cmd(WorkspaceCmd::SelectSession(id));
                }
            }
            WsHit::NewKnowledgeSession => {
                self.overlay = OverlayKind::None;
                self.send_cmd(WorkspaceCmd::CreateAndSelect {
                    initial_prompt: None,
                });
            }
            WsHit::ProjectRow(idx) => {
                // The row's whole job: make that project active. The server
                // answers by re-scoping the conversation list, so the marker
                // moves when its answer arrives, not on the click.
                if let Some(p) = self.projects.get(idx) {
                    let id = p.id.clone();
                    self.send_cmd(WorkspaceCmd::SelectProject(id));
                }
            }
            WsHit::NewProject => {
                self.project_form_open = !self.project_form_open;
                if !self.project_form_open {
                    self.project_name.clear();
                }
            }
            WsHit::ProjectFormSubmit => self.submit_project_form(),
            WsHit::ToggleSidebar => {
                self.sidebar_collapsed = !self.sidebar_collapsed;
            }
            WsHit::ToggleInspector => self.toggle_inspector(),
            WsHit::SwitchInspectorTab(tab) => {
                self.inspector_tab = tab;
                self.inspector_open = true;
                self.send_cmd(WorkspaceCmd::RefreshInspector {
                    tab,
                    session_id: self.active_session_id.clone(),
                });
            }
            WsHit::OpenWorker(idx) => {
                if let Some(sub) = self.subagents.get(idx).cloned() {
                    self.inspector_open = true;
                    self.inspector_tab = InspectorTab::Swarm;
                    self.focus = WsFocus::Composer;
                    if let Some(sid) = self.active_session_id.clone() {
                        self.worker_view = Some(WorkerConversation {
                            sub_id: sub.id.clone(),
                            lines: vec![empty_state_row("Loading this worker's conversation…", None)],
                            loading: true,
                            read_only: false,
                        });
                        self.send_cmd(WorkspaceCmd::LoadWorkerConversation {
                            session_id: sid,
                            sub_id: sub.id,
                        });
                    } else {
                        // No session, no conversation to load - say so in the
                        // tab rather than opening an empty view.
                        self.worker_view = None;
                    }
                }
            }
            // Back out of a worker's view. The same path Escape takes, so the
            // row and the key cannot leave different state behind.
            WsHit::CloseWorker => self.close_worker_view(),
            WsHit::OpenOverlay(kind) => {
                self.overlay = kind;
                if kind == OverlayKind::CommandPalette {
                    // The palette's rows are rebuilt on open, through the same
                    // call the Ctrl+K path uses, so the two openings cannot
                    // build different lists.
                    self.open_command_palette();
                    self.palette_query.clear();
                    self.focus = WsFocus::OverlaySearch;
                } else if kind == OverlayKind::Providers {
                    self.provider_search.clear();
                    self.provider_edit_field = 0;
                    self.focus = WsFocus::OverlaySearch;
                } else if kind == OverlayKind::Automations {
                    self.send_cmd(WorkspaceCmd::LoadAutomations);
                } else if kind == OverlayKind::ThemePicker {
                    // Seed the keyboard highlight from the theme that is LIVE,
                    // not from the top of the list: opening Appearance on a
                    // light install and seeing "Midnight" highlighted is the
                    // picker lying about what is applied.
                    self.theme_picker_idx = crate::ui_infra::BUILTIN_THEMES
                        .iter()
                        .position(|(slug, _, _)| *slug == self.theme_name)
                        .unwrap_or(0);
                } else if kind == OverlayKind::ContextBreakdown {
                    // Fresh numbers every open: the composition moves as the
                    // turn runs, and a stale card is a wrong card.
                    self.ctx_loaded = false;
                    self.ctx_rows.clear();
                    if let Some(sid) = self.active_session_id.clone() {
                        self.send_cmd(WorkspaceCmd::LoadContextBreakdown { session_id: sid });
                    } else {
                        // The pill asked a question with no session to answer
                        // about: say that, rather than leaving the card blank.
                        self.ctx_loaded = true;
                    }
                }
            }
            WsHit::SelectProviderPreset(idx) => {
                if let Some(p) = PROVIDER_CATALOG.get(idx) {
                    self.provider_selected_idx = Some(idx);
                    self.provider_edit_id = p.id.to_string();
                    self.provider_edit_name = p.name.to_string();
                    self.provider_edit_base = p.api_base.to_string();
                    self.provider_edit_key.clear();
                    self.provider_edit_model = p.default_model.to_string();
                    self.provider_edit_field = 2; // focus API key input cleanly
                }
            }
            WsHit::SelectConnectedProvider(id) => {
                if let Some(p) = self.connected_providers.iter().find(|x| x.id == id) {
                    self.provider_selected_idx = None;
                    self.provider_edit_id = p.id.clone();
                    self.provider_edit_name = p.name.clone();
                    self.provider_edit_base = p.api_base.clone();
                    self.provider_edit_key.clear();
                    self.provider_edit_model = p.default_model.clone();
                    self.provider_edit_field = 2;
                }
            }
            WsHit::FocusProviderField(f) => {
                self.provider_edit_field = f;
            }
            WsHit::SaveProvider => {
                if !self.provider_edit_base.trim().is_empty() && !self.provider_edit_name.trim().is_empty() {
                    let id = if self.provider_edit_id.trim().is_empty() {
                        "custom-openai".to_string()
                    } else {
                        self.provider_edit_id.trim().to_string()
                    };
                    let model = if self.provider_edit_model.trim().is_empty() {
                        "default".to_string()
                    } else {
                        self.provider_edit_model.trim().to_string()
                    };
                    self.send_cmd(WorkspaceCmd::SaveAndActivateProvider {
                        id,
                        name: self.provider_edit_name.trim().to_string(),
                        api_base: self.provider_edit_base.trim().to_string(),
                        api_key: self.provider_edit_key.trim().to_string(),
                        default_model: model,
                    });
                    self.overlay = OverlayKind::None;
                    self.focus = WsFocus::Composer;
                }
            }
            WsHit::CloseOverlay => {
                // The backdrop and the card's own "x" both land here, so this is
                // the second of the three close paths that must drop a pending
                // delete.
                self.pending_delete_session = None;
                self.overlay = OverlayKind::None;
                self.focus = WsFocus::Composer;
            }
            WsHit::StarterPrompt(idx) => {
                if let Some(spec) = STARTER_PROMPTS.get(idx) {
                    self.active_session_id = None;
                    self.items.clear();
                    self.launch_prompt(spec.prompt.to_string());
                }
            }
            WsHit::SetVerbosity(mode) => self.set_verbosity(mode, true),
            WsHit::PickTheme(idx) => self.apply_theme_at(idx),
            WsHit::SettingsSection(sec) => {
                self.settings_section = sec;
                self.settings_idx = 0;
                self.settings_scroll = 0;
                self.settings_editing_stall_model = false;
            }
            WsHit::SetMotion(level) => self.set_motion(&level),
            WsHit::SetSendMode(mode) => self.set_send_mode(&mode),
            WsHit::ToggleOrchestrator => {
                self.orchestrator_enabled = !self.orchestrator_enabled;
                self.send_cmd(WorkspaceCmd::SaveConfigField {
                    key: "orchestrator_enabled",
                    value: serde_json::json!(self.orchestrator_enabled),
                });
            }
            WsHit::ToggleRsiAutoSwarm => {
                self.rsi_auto_swarm = !self.rsi_auto_swarm;
                self.send_cmd(WorkspaceCmd::SaveConfigField {
                    key: "rsi_auto_swarm",
                    value: serde_json::json!(self.rsi_auto_swarm),
                });
            }
            WsHit::ToggleStallMonitor => {
                self.stall_monitor_enabled = !self.stall_monitor_enabled;
                self.send_cmd(WorkspaceCmd::SaveConfigField {
                    key: "stall_monitor_enabled",
                    value: serde_json::json!(self.stall_monitor_enabled),
                });
            }
            WsHit::FocusStallModel => {
                self.settings_editing_stall_model = true;
            }
            WsHit::AttachRemove(idx) => self.remove_staged_attachment(idx),
            WsHit::OpenModelPicker => {
                self.open_model_picker();
            }
            WsHit::StatsReset => {
                // No command is sent. A Reset that clears the ledger and then
                // waits for the server to confirm it would be a Reset that shows
                // the old numbers for a round trip, and the server has nothing
                // to confirm - the ledger never left this window.
                self.reset_stats_ledger();
                self.dirty = true;
            }
            WsHit::CopyTranscript => {
                // The copy itself is synchronous and local. It can block on the
                // OS for a frame or two on a long transcript, which is a better
                // trade than a button that reports success before the clipboard
                // has anything in it.
                let rendered = render_transcript_markdown(&self.items);
                let note = if rendered.trim().is_empty() {
                    TranscriptItem::Notice {
                        is_error: true,
                        text: "Nothing to copy yet - this conversation has no transcript."
                            .to_string(),
                    }
                } else {
                    match copy_to_clip(&rendered) {
                        Ok(()) => {
                            let words = rendered.split_whitespace().count();
                            let chars = rendered.chars().count();
                            TranscriptItem::Notice {
                                is_error: false,
                                text: format!(
                                    "Copied this conversation to the clipboard as Markdown \
                                     ({words} words, {chars} characters)."
                                ),
                            }
                        }
                        Err(e) => TranscriptItem::Notice {
                            is_error: true,
                            text: format!("Could not reach the clipboard: {e}"),
                        },
                    }
                };
                self.items.push(note);
                self.auto_follow = true;
                self.dirty = true;
            }
            WsHit::PickPaletteEntry(row) => {
                // Resolve the SAME filtered list the painter walked, so the row
                // that was drawn is the row that runs.
                self.run_palette_entry(row);
            }
            WsHit::PickModel(idx) => {
                let picked = self
                    .model_catalog
                    .iter()
                    .flat_map(|g| g.models.iter())
                    .nth(idx)
                    .map(|m| m.id.clone());
                if let Some(model) = picked {
                    // Optimistic only after the server agrees: the config POST can
                    // be refused (409, another surface moved first), and a pill
                    // that shows the model that was asked for rather than the one
                    // that was applied is the same lie the permission-mode fix
                    // removed. `ModelApplied` is what moves it.
                    self.overlay = OverlayKind::None;
                    self.send_cmd(WorkspaceCmd::SetModel(model));
                }
            }
            WsHit::CycleReasoning => {
                self.reasoning_effort = match self.reasoning_effort.to_ascii_lowercase().as_str() {
                    "low" => "medium".into(),
                    "medium" => "high".into(),
                    "high" => "none".into(),
                    _ => "low".into(),
                };
                self.send_cmd(WorkspaceCmd::SaveConfigField {
                    key: "reasoning_effort",
                    value: serde_json::json!(self.reasoning_effort),
                });
            }
            WsHit::TogglePermMode => {
                self.cycle_permission_mode();
            }
            WsHit::SessionRowFork(idx) => {
                if let Some(sid) = self.sessions.get(idx).map(|s| s.id.clone()) {
                    self.overlay = OverlayKind::None;
                    self.send_cmd(WorkspaceCmd::ForkSession {
                        session_id: sid,
                        // Fork the CURRENT turn: the point of a fork is to branch
                        // from where the conversation actually is.
                        turn_id: self.active_turn_id,
                    });
                }
            }
WsHit::RenameSave => {
                // Commit the rename. An empty draft is refused here rather than
                // sent, so the operator hears it immediately instead of as a 400.
                let draft = self.rename_draft.trim().to_string();
                let sid = self.rename_session_id.clone();
                match (sid, draft.is_empty()) {
                    (Some(id), false) => {
                        self.send_cmd(WorkspaceCmd::RenameSession { session_id: id, title: draft });
                        self.overlay = OverlayKind::None;
                        self.rename_session_id = None;
                        self.rename_draft.clear();
                        self.rename_caret = 0;
                        self.focus = WsFocus::Composer;
                    }
                    (Some(_), true) => {
                        // Nothing typed: leave the dialog open with the draft
                        // intact. Closing it would lose the operator's place.
                        self.items.push(TranscriptItem::Notice {
                            is_error: false,
                            text: "Type a name first — the conversation keeps its current one.".to_string(),
                        });
                    }
                    (None, _) => {
                        self.overlay = OverlayKind::None;
                    }
                }
            }
            WsHit::RenameCancel => {
                self.overlay = OverlayKind::None;
                self.rename_session_id = None;
                self.rename_draft.clear();
                self.rename_caret = 0;
                self.focus = WsFocus::Composer;
            }
            WsHit::SessionRowRename(idx) => {
                if let Some(sid) = self.sessions.get(idx).map(|s| s.id.clone()) {
                    self.rename_session_id = Some(sid);
                    // Seed the draft with the CURRENT title so the operator edits
                    // it rather than retyping from scratch.
                    self.rename_draft = self
                        .sessions
                        .get(idx)
                        .map(|s| s.task.trim().to_string())
                        .unwrap_or_default();
                    self.rename_caret = self.rename_draft.chars().count();
                    self.overlay = OverlayKind::RenameSession;
                    self.focus = WsFocus::Composer;
                }
            }
            WsHit::SessionRowDelete(idx) => {
                if let Some(sid) = self.sessions.get(idx).map(|s| s.id.clone()) {
                    self.pending_delete_session = Some(sid);
                    self.overlay = OverlayKind::ConfirmDeleteSession;
                    self.focus = WsFocus::Composer;
                }
            }
            WsHit::DeleteConfirm => {
                // `take`, not `clone`: a second click on the same button must not
                // re-send a deletion for a session already gone.
                if let Some(sid) = self.pending_delete_session.take() {
                    self.overlay = OverlayKind::None;
                    self.focus = WsFocus::Composer;
                    self.send_cmd(WorkspaceCmd::DeleteSession(sid));
                }
            }
            WsHit::DeleteCancel => {
                self.pending_delete_session = None;
                self.overlay = OverlayKind::None;
                self.focus = WsFocus::Composer;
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
            WsHit::PauseOrResumeGoal => {
                let next = if self.goal_status.eq_ignore_ascii_case("paused") {
                    "resume"
                } else {
                    "pause"
                };
                self.goal_status = if next == "pause" { "paused".into() } else { "active".into() };
                self.send_cmd(WorkspaceCmd::GoalAction(next));
            }
            WsHit::ClearGoal => {
                self.goal.clear();
                self.goal_status.clear();
                self.goal_note.clear();
                self.send_cmd(WorkspaceCmd::ClearGoal);
            }
            WsHit::JumpLatest => {
                self.auto_follow = true;
                self.stream_scroll = self.last_max_stream_scroll;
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
            WsHit::PermToggleArgs(perm_id) => {
                for item in self.items.iter_mut().rev() {
                    if let TranscriptItem::Permission {
                        perm_id: id,
                        args_expanded,
                        ..
                    } = item
                    {
                        if id == &perm_id {
                            *args_expanded = !*args_expanded;
                            break;
                        }
                    }
                }
            }
            WsHit::ModeSwitchApprove(request_id) => {
                if let Some(session_id) = self.active_session_id.clone() {
                    self.send_cmd(WorkspaceCmd::DecideModeSwitch {
                        session_id,
                        request_id: request_id.clone(),
                        approved: true,
                    });
                }
                for item in self.items.iter_mut().rev() {
                    if let TranscriptItem::ModeSwitch {
                        request_id: id,
                        target_mode,
                        decided,
                        applied_mode,
                        ..
                    } = item
                    {
                        if id == &request_id {
                            *decided = Some(true);
                            *applied_mode = target_mode.clone();
                            self.modify_mode = target_mode == "modify";
                            break;
                        }
                    }
                }
            }
            WsHit::ModeSwitchDeny(request_id) => {
                if let Some(session_id) = self.active_session_id.clone() {
                    self.send_cmd(WorkspaceCmd::DecideModeSwitch {
                        session_id,
                        request_id: request_id.clone(),
                        approved: false,
                    });
                }
                for item in self.items.iter_mut().rev() {
                    if let TranscriptItem::ModeSwitch { request_id: id, decided, .. } = item {
                        if id == &request_id {
                            *decided = Some(false);
                            break;
                        }
                    }
                }
            }
            WsHit::ComposerBox => self.focus = WsFocus::Composer,
            WsHit::QueueTray => {
                // The row's own background: not a dead click, but not a mutator
                // either - clicking the text explains what the tray is while
                // its two buttons (pushed after this hit, so the reverse scan
                // finds them first) do the acting.
                self.items.push(TranscriptItem::Notice {
                    is_error: false,
                    text: "Queued prompts run in order when the current turn ends. \
                           Use the row's buttons to steer one now or take it back out."
                        .to_string(),
                });
                self.auto_follow = true;
                self.dirty = true;
            }
            WsHit::QueueSteer(qid) => {
                // Promote this prompt to a mid-run steer.
                //
                // The busy guard is not decoration: two clicks on a slow link
                // would send two promotions for one prompt, and the second
                // answers 404 for a queue entry that no longer exists - a
                // confusing error for a control that looked like it worked.
                if self.queue_busy.is_some() {
                    // A Notice, not `status_note`: that field has no reader in
                    // this crate, so a refusal there is a refusal the operator
                    // cannot see. (`status_note` is written by nine StatusNote
                    // emissions plus the turn summary, and read nowhere - the
                    // field is kept only so the value is not lost.)
                    self.items.push(TranscriptItem::Notice {
                        is_error: false,
                        text: "That queue action is already on its way - it will report back when the \
                               server answers."
                            .to_string(),
                    });
                    return false;
                }
                if let Some(sid) = self.active_session_id.clone() {
                    self.queue_busy = Some(qid.clone());
                    self.send_cmd(WorkspaceCmd::SteerQueued {
                        session_id: sid,
                        queue_id: qid,
                    });
                }
                self.dirty = true;
            }
            WsHit::QueueRemove(qid) => {
                if self.queue_busy.is_some() {
                    self.items.push(TranscriptItem::Notice {
                        is_error: false,
                        text: "That queue action is already on its way - it will report back when the \
                               server answers."
                            .to_string(),
                    });
                    return false;
                }
                if let Some(sid) = self.active_session_id.clone() {
                    self.queue_busy = Some(qid.clone());
                    self.send_cmd(WorkspaceCmd::RemoveQueued {
                        session_id: sid,
                        queue_id: qid,
                    });
                }
                self.dirty = true;
            }
            WsHit::SendPrompt => self.submit_composer(),
            // A row of the slash picker. It goes through the SAME accept the
            // Enter key calls, so the mouse and the keyboard cannot end up with
            // two different answers about what a row does.
            WsHit::SlashOption(idx) => self.accept_slash_option(idx),
        }
        self.dirty = true;
        true
    }

    /// The largest file the native window will attach.
    ///
    /// The web console's picker has no byte cap of its own; this is the native
    /// side's guard, sized so the base64 payload stays sane on the wire (one
    /// byte of file becomes ~1.37 of data URL). The refusal is a Notice in
    /// words, never a silent drop.
    pub const MAX_ATTACH_BYTES: usize = 8 * 1024 * 1024;

    /// Read a dropped file into a staged attachment.
    ///
    /// Images are inlined as `data_url` (that is what a model call takes);
    /// anything that decodes as UTF-8 is inlined as `text_content` so the model
    /// can actually read it; a binary that is neither is staged as a named
    /// placeholder rather than pretending it was understood.
    pub fn stage_file_path(&mut self, path: &std::path::Path) -> Result<(), String> {
        use base64::Engine as _;
        let meta = std::fs::metadata(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if meta.len() as usize > Self::MAX_ATTACH_BYTES {
            let mb = Self::MAX_ATTACH_BYTES / (1024 * 1024);
            return Err(format!(
                "{} is {} - over the {mb} MiB attachment cap.",
                path.file_name().and_then(|n| n.to_str()).unwrap_or("that file"),
                Self::format_bytes(meta.len() as usize)
            ));
        }
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("attachment")
            .to_string();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_image = matches!(
            ext.as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"
        );
        let attachment = if is_image {
            let mime = if ext == "jpg" { "jpeg".to_string() } else { ext.clone() };
            crate::engine::context::ChatAttachment {
                kind: "image".into(),
                mime_type: format!("image/{mime}"),
                name,
                size_bytes: bytes.len(),
                data_url: Some(format!(
                    "data:image/{mime};base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(&bytes)
                )),
                text_content: None,
            }
        } else {
            match String::from_utf8(bytes.clone()) {
                Ok(text) => crate::engine::context::ChatAttachment {
                    kind: "file".into(),
                    mime_type: "text/plain".into(),
                    name,
                    size_bytes: bytes.len(),
                    data_url: None,
                    text_content: Some(text),
                },
                // A binary that is not an image: name it, so the model is told
                // something arrived even if it cannot read the bytes.
                Err(_) => crate::engine::context::ChatAttachment {
                    kind: "file".into(),
                    mime_type: "application/octet-stream".into(),
                    name,
                    size_bytes: bytes.len(),
                    data_url: None,
                    text_content: None,
                },
            }
        };
        self.staged_attachments.push(attachment);
        self.dirty = true;
        Ok(())
    }

    /// Drop a staged attachment, by index.
    pub fn remove_staged_attachment(&mut self, idx: usize) {
        if idx < self.staged_attachments.len() {
            self.staged_attachments.remove(idx);
            self.dirty = true;
        }
    }

    /// Stage a dropped file and SAY SO in the transcript, either way.
    ///
    /// Both outcomes are Notices because `status_note` has no reader in this
    /// crate, so a refusal routed there is a refusal the operator cannot see,
    /// and an acceptance routed there is a chip that appears with no
    /// explanation. The transcript is where both belong.
    ///
    /// (As of this wave, `StatusNote` and the turn summary ALSO push Notices, so
    /// the dead field is now a shadow copy rather than the only record. The
    /// field itself stays: something may still want the last message.)
    pub fn stage_file_and_report(&mut self, path: &std::path::Path) {
        let label = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_string();
        match self.stage_file_path(path) {
            Ok(()) => self.items.push(TranscriptItem::Notice {
                is_error: false,
                text: format!("Attached {label} — send to include it."),
            }),
            Err(e) => self.items.push(TranscriptItem::Notice {
                is_error: true,
                text: e,
            }),
        }
        self.dirty = true;
    }

    /// The alpha a themed surface paints at: opaque for flat and gradient
    /// themes, the glass pane alpha for glass. The base is always the opaque
    /// backdrop; only the surfaces stacked on it turn translucent.
    fn surface_rgba(&self, field: &str, rgb: crate::ui_infra::Rgb) -> crate::ui_infra::Rgba {
        ThemeTokens::rgba(rgb, self.theme.surface_alpha(field))
    }

    /// One of the theme's four radius rungs, in px.
    ///
    /// Radius is the design property the CPU painter can honour exactly: it
    /// has no shadow primitive, and no serif face (`FontKind` is sans/mono),
    /// so elevation and voice stay web-only rather than being faked here.
    fn design_radius(&self, rung: usize) -> f32 {
        f32::from(self.theme.design.radius.rungs()[rung.min(3)])
    }

    /// Apply the shipped theme at this index of the catalog, locally and persisted.
    ///
    /// The local write means the window repaints this frame rather than waiting
    /// for the config round trip; the `SaveConfigField` is what makes it stick
    /// for the next launch - and, because the server resolves the slug it is
    /// also the path that honours a CUSTOM theme the operator pasted into the
    /// config: a custom slug is not in this list, and resolving belongs to the
    /// server (see `normalize_theme`).
    pub fn apply_theme_at(&mut self, idx: usize) {
        let Some((slug, label, tokens)) = crate::ui_infra::BUILTIN_THEMES
            .get(idx)
            .map(|(slug, label, tokens)| (*slug, *label, *tokens))
        else {
            return;
        };
        self.theme = Theme::builtin(slug, label, tokens);
        self.theme_name = slug.to_string();
        self.overlay = OverlayKind::None;
        self.focus = WsFocus::Composer;
        self.dirty = true;
        self.send_cmd(WorkspaceCmd::SaveConfigField {
            key: "theme",
            value: serde_json::json!(slug),
        });
    }

    /// The rows of one Settings section, built fresh from live state.
    ///
    /// A Vec rather than painting inline because the layout is MEASURED: the
    /// painter, the keyboard and the layout test all walk the same rows, so a
    /// row cannot exist in one of them and not the others.
    fn settings_items(&self) -> Vec<SettingsItem> {
        use SettingsItem as I;
        let mut rows: Vec<SettingsItem> = Vec::new();
        match self.settings_section {
            SettingsSection::Memory => {
                rows.push(I::Heading("Memory".into()));
                rows.push(I::KeyValue(format!(
                    "Context {} / {} tokens · {} messages",
                    Self::format_token_count(self.ctx_tokens),
                    Self::format_token_count(self.max_ctx_tokens),
                    self.ctx_message_count
                )));
                rows.push(I::KeyValue(format!(
                    "Prompt cache {:.1}% · cost ${:.4} · {} model calls",
                    self.cache_hit_pct, self.cost_usd, self.stats_totals.model_calls
                )));
                rows.push(I::KeyValue(format!(
                    "Native surface {:.2} MB · glyph cache {} shapes",
                    self.last_painter_bytes as f64 / (1024.0 * 1024.0),
                    self.last_shape_cache_len
                )));
                rows.push(I::Segment {
                    label: "Display Verbosity".into(),
                    options: [
                        VerbosityMode::Compact,
                        VerbosityMode::Balanced,
                        VerbosityMode::Verbose,
                    ]
                    .into_iter()
                    .map(|m| (m.label().to_string(), WsHit::SetVerbosity(m), self.verbosity == m))
                    .collect(),
                });
                rows.push(I::Action {
                    label: "Compact Context".into(),
                    hit: WsHit::CompactContext,
                });
                rows.push(I::Segment {
                    label: "Interface Motion".into(),
                    options: ["full", "reduced", "disabled"]
                        .into_iter()
                        .map(|m| {
                            (
                                match m {
                                    "full" => "Full",
                                    "reduced" => "Reduced",
                                    _ => "Disabled",
                                }
                                .to_string(),
                                WsHit::SetMotion(m.to_string()),
                                self.ui_motion == m,
                            )
                        })
                        .collect(),
                });
                rows.push(I::Segment {
                    label: "Prompt Send Mode".into(),
                    options: ["queue", "steer"]
                        .into_iter()
                        .map(|m| {
                            (
                                if m == "queue" { "Queue" } else { "Steer" }.to_string(),
                                WsHit::SetSendMode(m.to_string()),
                                self.send_mode == m,
                            )
                        })
                        .collect(),
                });
            }
            SettingsSection::Providers => {
                rows.push(I::Heading("Providers".into()));
                rows.push(I::Note(format!(
                    "{} connected. Credentials and models are edited on the web console.",
                    self.connected_providers.len()
                )));
                for p in self.connected_providers.iter().take(10) {
                    rows.push(I::KeyValue(format!(
                        "• {} · {}",
                        p.name,
                        if p.default_model.is_empty() {
                            "no default model"
                        } else {
                            &p.default_model
                        }
                    )));
                }
                rows.push(I::Action {
                    label: "Manage Providers".into(),
                    hit: WsHit::OpenOverlay(OverlayKind::Providers),
                });
            }
            SettingsSection::Appearance => {
                rows.push(I::Heading("Appearance".into()));
                rows.push(I::Note(
                    "Click a theme to apply it. The choice persists.".into(),
                ));
                for (idx, (slug, label, _)) in
                    crate::ui_infra::BUILTIN_THEMES.iter().enumerate()
                {
                    rows.push(I::ThemeRow {
                        index: idx,
                        label: (*label).to_string(),
                        active: self.theme_name == *slug,
                    });
                }
                rows.push(I::Action {
                    label: "Open Theme Picker".into(),
                    hit: WsHit::OpenOverlay(OverlayKind::ThemePicker),
                });
            }
            SettingsSection::Orchestrator => {
                rows.push(I::Heading("Orchestrator".into()));
                rows.push(I::Toggle {
                    label: "Enable Orchestrator Mode".into(),
                    on: self.orchestrator_enabled,
                    hit: WsHit::ToggleOrchestrator,
                });
                rows.push(I::Toggle {
                    label: "RSI forces swarm mode".into(),
                    on: self.rsi_auto_swarm,
                    hit: WsHit::ToggleRsiAutoSwarm,
                });
                rows.push(I::Toggle {
                    label: "Watch the swarm for stalls".into(),
                    on: self.stall_monitor_enabled,
                    hit: WsHit::ToggleStallMonitor,
                });
                rows.push(I::Field {
                    label: "Stall Monitor Model (optional)".into(),
                    value: self.stall_monitor_model.clone(),
                    focused: self.settings_editing_stall_model,
                    hit: WsHit::FocusStallModel,
                });
                rows.push(I::KeyValue(format!(
                    "Active model: {} · reasoning {}",
                    self.model, self.reasoning_effort
                )));
            }
            SettingsSection::Servers => {
                rows.push(I::Heading("Servers".into()));
                rows.push(I::Note(
                    "Execution servers are configured on the web console. This window talks to the local server."
                        .into(),
                ));
                rows.push(I::KeyValue(format!(
                    "Active server: local · workspace {}",
                    self.sandbox_label
                )));
            }
            SettingsSection::Mcp => {
                rows.push(I::Heading("MCP".into()));
                rows.push(I::Note(
                    "MCP servers are managed from the web console's Settings hub.".into(),
                ));
            }
            SettingsSection::Search => {
                rows.push(I::Heading("Search".into()));
                rows.push(I::Note(
                    "Search providers are configured on the web console.".into(),
                ));
            }
            SettingsSection::Tools => {
                rows.push(I::Heading("Tools".into()));
                rows.push(I::KeyValue(format!(
                    "{} rows in the Tools inspector",
                    self.inspector_tools.len()
                )));
                rows.push(I::Action {
                    label: "Open Tools Inspector".into(),
                    hit: WsHit::SwitchInspectorTab(InspectorTab::Tools),
                });
            }
            SettingsSection::Skills => {
                rows.push(I::Heading("Skills".into()));
                rows.push(I::Note(
                    "Skills are edited in the web console for now.".into(),
                ));
                rows.push(I::Action {
                    label: "Open Skills".into(),
                    hit: WsHit::OpenOverlay(OverlayKind::Skills),
                });
            }
            SettingsSection::Security => {
                rows.push(I::Heading("Security".into()));
                rows.push(I::KeyValue(format!(
                    "Permission mode: {}",
                    self.permission_mode
                )));
                rows.push(I::Action {
                    label: format!("Cycle permission mode ({})", self.permission_mode),
                    hit: WsHit::TogglePermMode,
                });
                rows.push(I::Note(
                    "Safe → autonomous → read-only, the pill's own order.".into(),
                ));
                rows.push(I::KeyValue(format!("Sandbox: {}", self.sandbox_label)));
            }
            SettingsSection::Accounts => {
                rows.push(I::Heading("Accounts".into()));
                rows.push(I::Note(
                    "Accounts and API tokens are managed on the web console.".into(),
                ));
                rows.push(I::KeyValue(format!(
                    "{} connected provider(s) · server identity local",
                    self.connected_providers.len()
                )));
            }
        }
        rows
    }

    /// Move the Settings selection by `delta`, keeping the row in the painted
    /// window.
    fn settings_move(&mut self, delta: isize) {
        let items = self.settings_items();
        if items.is_empty() {
            return;
        }
        let last = items.len() - 1;
        let cur = self.settings_idx.min(last);
        self.settings_idx = if delta < 0 {
            cur.saturating_sub(delta.unsigned_abs())
        } else {
            (cur + delta as usize).min(last)
        };
        let viewport = settings_content_rect(overlay_card_rect(
            self.size.0,
            self.size.1,
            SETTINGS_CARD_CAP,
        ));
        let visible = layout_settings(&items, viewport, self.settings_scroll)
            .len()
            .max(1);
        if self.settings_idx < self.settings_scroll {
            self.settings_scroll = self.settings_idx;
        } else if self.settings_idx >= self.settings_scroll + visible {
            self.settings_scroll = self.settings_idx + 1 - visible;
        }
        self.dirty = true;
    }

    /// Run the selected Settings row through the same arms a click takes.
    ///
    /// The row's hit rect was pushed by the last paint, so clicking its centre
    /// is exactly the click - no second dispatch table to drift from the first.
    fn settings_activate(&mut self) {
        let items = self.settings_items();
        let viewport = settings_content_rect(overlay_card_rect(
            self.size.0,
            self.size.1,
            SETTINGS_CARD_CAP,
        ));
        let Some((idx, rect)) = layout_settings(&items, viewport, self.settings_scroll)
            .into_iter()
            .find(|(i, _)| *i == self.settings_idx)
        else {
            return;
        };
        match items[idx].clone() {
            SettingsItem::Segment { options, .. } => {
                let active = options.iter().position(|(_, _, on)| *on).unwrap_or(0);
                let next = (active + 1) % options.len().max(1);
                if let Some(opt) = segment_option_rects(rect, options.len()).get(next) {
                    self.handle_click(opt.x + opt.w * 0.5, opt.y + opt.h * 0.5);
                }
            }
            // Informational rows have nothing to run.
            SettingsItem::Heading(_) | SettingsItem::Note(_) | SettingsItem::KeyValue(_) => {}
            // Everything else is a control whose own hit covers its row.
            _ => {
                self.handle_click(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
            }
        }
        self.dirty = true;
    }

    /// Paint one Settings row into `r`, clipped to the pane.
    fn paint_settings_item(
        &mut self,
        painter: &mut Painter,
        texts: &mut Vec<StyledTextDraw>,
        item: &SettingsItem,
        r: Rect,
        selected: bool,
        is_hovered: &impl Fn(&WsHit) -> bool,
        clip: Rect,
    ) {
        if selected {
            painter.fill_round_rect_rgba_pub(
                Rect {
                    x: r.x,
                    y: r.y + 1.0,
                    w: r.w,
                    h: r.h - 5.0,
                },
                6.0,
                ThemeTokens::rgba(self.theme.bg_card_hover, 120),
                Some(clip),
            );
        }
        let text = |texts: &mut Vec<StyledTextDraw>, rect: Rect, s: String, rgb, size, bold, font| {
            texts.push(StyledTextDraw {
                rect,
                text: s,
                rgb,
                centred: false,
                left_pad: 0.0,
                caret_chars: None,
                font,
                size_px: size,
                bold,
                italic: false,
                wrap: false,
                clip: Some(clip),
            });
        };
        match item {
            SettingsItem::Heading(t) => text(
                texts,
                Rect { x: r.x + 4.0, y: r.y + 3.0, w: r.w - 8.0, h: 20.0 },
                t.clone(),
                self.theme.text_primary,
                13.0,
                true,
                FontKind::Sans,
            ),
            SettingsItem::Note(t) => text(
                texts,
                Rect { x: r.x + 4.0, y: r.y + 2.0, w: r.w - 8.0, h: 24.0 },
                compact_line(t, ((r.w - 12.0) / 5.4) as usize),
                self.theme.text_dim,
                10.5,
                false,
                FontKind::Sans,
            ),
            SettingsItem::KeyValue(t) => text(
                texts,
                Rect { x: r.x + 4.0, y: r.y + 2.0, w: r.w - 8.0, h: 16.0 },
                compact_line(t, ((r.w - 12.0) / 6.0) as usize),
                self.theme.text_secondary,
                10.5,
                false,
                FontKind::Mono,
            ),
            SettingsItem::Segment { label, options } => {
                text(
                    texts,
                    Rect { x: r.x + 4.0, y: r.y, w: r.w - 8.0, h: 14.0 },
                    label.clone(),
                    self.theme.text_primary,
                    11.0,
                    true,
                    FontKind::Sans,
                );
                let pill = Rect {
                    x: r.x,
                    y: r.y + 16.0,
                    w: r.w,
                    h: 24.0,
                };
                painter.fill_round_rect_rgba_pub(
                    pill,
                    8.0,
                    ThemeTokens::rgba(self.theme.bg_input, 255),
                    Some(clip),
                );
                painter.stroke_round_rect_rgba_pub(pill, 8.0, self.theme.border_subtle, Some(clip));
                for ((opt_label, hit, active), opt_rect) in
                    options.iter().zip(segment_option_rects(r, options.len()))
                {
                    if *active || is_hovered(hit) {
                        painter.fill_round_rect_rgba_pub(
                            opt_rect,
                            6.0,
                            ThemeTokens::rgba(
                                if *active {
                                    self.theme.bg_elevated
                                } else {
                                    self.theme.bg_card_hover
                                },
                                255,
                            ),
                            Some(clip),
                        );
                    }
                    texts.push(StyledTextDraw {
                        rect: opt_rect,
                        text: opt_label.clone(),
                        rgb: if *active {
                            self.theme.text_primary
                        } else {
                            self.theme.text_muted
                        },
                        centred: true,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 10.5,
                        bold: *active,
                        italic: false,
                        wrap: false,
                        clip: Some(clip),
                    });
                    self.hits.push((opt_rect, hit.clone()));
                }
            }
            SettingsItem::Toggle { label, on, hit } => {
                let hot = is_hovered(hit) || selected;
                if hot {
                    painter.fill_round_rect_rgba_pub(r, 6.0, ThemeTokens::rgba(self.theme.bg_card_hover, 160), Some(clip));
                }
                text(
                    texts,
                    Rect { x: r.x + 4.0, y: r.y + 5.0, w: r.w - 60.0, h: 18.0 },
                    label.clone(),
                    self.theme.text_primary,
                    11.5,
                    false,
                    FontKind::Sans,
                );
                let pill = Rect {
                    x: r.x + r.w - 46.0,
                    y: r.y + 5.0,
                    w: 42.0,
                    h: 18.0,
                };
                painter.fill_round_rect_rgba_pub(
                    pill,
                    9.0,
                    ThemeTokens::rgba(
                        if *on {
                            self.theme.accent_blue
                        } else {
                            self.theme.bg_input
                        },
                        220,
                    ),
                    Some(clip),
                );
                texts.push(StyledTextDraw {
                    rect: pill,
                    text: if *on { "ON" } else { "OFF" }.into(),
                    rgb: if *on {
                        self.theme.text_primary
                    } else {
                        self.theme.text_muted
                    },
                    centred: true,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Mono,
                    size_px: 9.5,
                    bold: true,
                    italic: false,
                    wrap: false,
                    clip: Some(clip),
                });
                self.hits.push((r, hit.clone()));
            }
            SettingsItem::Field { label, value, focused, hit } => {
                text(
                    texts,
                    Rect { x: r.x + 4.0, y: r.y, w: r.w - 8.0, h: 14.0 },
                    label.clone(),
                    self.theme.text_primary,
                    11.0,
                    false,
                    FontKind::Sans,
                );
                let input = Rect {
                    x: r.x,
                    y: r.y + 16.0,
                    w: r.w,
                    h: 24.0,
                };
                painter.fill_round_rect_rgba_pub(
                    input,
                    6.0,
                    ThemeTokens::rgba(self.theme.bg_input, 255),
                    Some(clip),
                );
                painter.stroke_round_rect_rgba_pub(
                    input,
                    6.0,
                    if *focused {
                        self.theme.border_focus
                    } else {
                        self.theme.border_subtle
                    },
                    Some(clip),
                );
                texts.push(StyledTextDraw {
                    rect: Rect {
                        x: input.x + 8.0,
                        y: input.y + 4.0,
                        w: input.w - 16.0,
                        h: 18.0,
                    },
                    text: if value.is_empty() {
                        "Empty: the deterministic check only".to_string()
                    } else {
                        compact_line(value, ((input.w - 20.0) / 6.4) as usize)
                    },
                    rgb: if value.is_empty() {
                        self.theme.text_dim
                    } else {
                        self.theme.text_primary
                    },
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: if *focused && !value.is_empty() {
                        Some(value.chars().count())
                    } else {
                        None
                    },
                    font: FontKind::Mono,
                    size_px: 11.0,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: Some(clip),
                });
                self.hits.push((r, hit.clone()));
            }
            SettingsItem::Action { label, hit } => {
                let btn = Rect {
                    x: r.x,
                    y: r.y + 1.0,
                    w: r.w,
                    h: r.h - 7.0,
                };
                painter.fill_round_rect_rgba_pub(
                    btn,
                    8.0,
                    ThemeTokens::rgba(
                        if is_hovered(hit) || selected {
                            self.theme.bg_card_hover
                        } else {
                            self.theme.bg_elevated
                        },
                        255,
                    ),
                    Some(clip),
                );
                painter.stroke_round_rect_rgba_pub(btn, 8.0, self.theme.border_card, Some(clip));
                texts.push(StyledTextDraw {
                    rect: btn,
                    text: label.clone(),
                    rgb: self.theme.text_primary,
                    centred: true,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 11.5,
                    bold: true,
                    italic: false,
                    wrap: false,
                    clip: Some(clip),
                });
                self.hits.push((btn, hit.clone()));
            }
            SettingsItem::ThemeRow { index, label, active } => {
                let hit = WsHit::PickTheme(*index);
                let hot = is_hovered(&hit) || selected;
                if *active || hot {
                    painter.fill_round_rect_rgba_pub(
                        r,
                        6.0,
                        ThemeTokens::rgba(
                            if *active {
                                self.theme.bg_elevated
                            } else {
                                self.theme.bg_card_hover
                            },
                            255,
                        ),
                        Some(clip),
                    );
                }
                let Some((_, _, tokens)) = crate::ui_infra::BUILTIN_THEMES.get(*index) else {
                    return;
                };
                for (i, chip) in [tokens.bg_base, tokens.bg_card, tokens.accent_blue]
                    .into_iter()
                    .enumerate()
                {
                    painter.fill_rect_pub(
                        Rect {
                            x: r.x + 6.0 + i as f32 * 14.0,
                            y: r.y + 7.0,
                            w: 11.0,
                            h: 11.0,
                        },
                        chip,
                    );
                }
                texts.push(StyledTextDraw {
                    rect: Rect { x: r.x + 52.0, y: r.y + 4.0, w: r.w - 110.0, h: 18.0 },
                    text: label.clone(),
                    rgb: if *active {
                        self.theme.text_primary
                    } else {
                        self.theme.text_secondary
                    },
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 11.5,
                    bold: *active,
                    italic: false,
                    wrap: false,
                    clip: Some(clip),
                });
                if *active {
                    texts.push(StyledTextDraw {
                        rect: Rect { x: r.x + r.w - 52.0, y: r.y + 4.0, w: 46.0, h: 18.0 },
                        text: "ACTIVE".into(),
                        rgb: self.theme.accent_green,
                        centred: true,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 9.0,
                        bold: true,
                        italic: false,
                        wrap: false,
                        clip: Some(clip),
                    });
                }
                self.hits.push((r, hit));
            }
        }
    }

    /// The Settings hub: a section rail on the left, one measured page on the
    /// right, scrollable when the page is taller than the card.
    fn paint_settings_hub(
        &mut self,
        painter: &mut Painter,
        texts: &mut Vec<StyledTextDraw>,
        card: Rect,
        is_hovered: &impl Fn(&WsHit) -> bool,
    ) {
        texts.push(StyledTextDraw {
            rect: Rect { x: card.x + 16.0, y: card.y + 12.0, w: card.w - 60.0, h: 22.0 },
            text: "Settings".into(),
            rgb: self.theme.text_primary,
            centred: false,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Sans,
            size_px: 14.5,
            bold: true,
            italic: false,
            wrap: false,
            clip: None,
        });

        let rail = settings_rail_rect(card);
        let content = settings_content_rect(card);

        // The rail is a window that follows the selection: with eleven pages and
        // room for fewer, the chosen one must always be among the drawn rows or
        // the rail would show a section that is not the one on screen.
        let row_h = 24.0;
        let gap = 2.0;
        let visible = (((rail.h + gap) / (row_h + gap)).floor() as usize)
            .max(1)
            .min(SettingsSection::ALL.len());
        let sel = self.settings_section.index();
        let first = (sel + 1)
            .saturating_sub(visible)
            .min(SettingsSection::ALL.len() - visible);
        for i in first..first + visible {
            let sec = SettingsSection::ALL[i];
            let r = Rect {
                x: rail.x,
                y: rail.y + (i - first) as f32 * (row_h + gap),
                w: rail.w,
                h: row_h,
            };
            let hit = WsHit::SettingsSection(sec);
            let active = sec == self.settings_section;
            if active || is_hovered(&hit) {
                painter.fill_round_rect_rgba_pub(
                    r,
                    6.0,
                    ThemeTokens::rgba(
                        if active {
                            self.theme.bg_elevated
                        } else {
                            self.theme.bg_card_hover
                        },
                        255,
                    ),
                    None,
                );
            }
            if active {
                painter.fill_round_rect_rgba_pub(
                    Rect { x: r.x + 2.0, y: r.y + 5.0, w: 3.0, h: r.h - 10.0 },
                    2.0,
                    ThemeTokens::rgba(self.theme.accent_blue, 255),
                    None,
                );
            }
            texts.push(StyledTextDraw {
                rect: Rect { x: r.x + 10.0, y: r.y + 3.0, w: r.w - 14.0, h: 18.0 },
                text: sec.label().into(),
                rgb: if active {
                    self.theme.text_primary
                } else {
                    self.theme.text_secondary
                },
                centred: false,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 11.0,
                bold: active,
                italic: false,
                wrap: false,
                clip: None,
            });
            self.hits.push((r, hit));
        }

        // Measure the page, clamp the scroll to it, then paint the window.
        let items = self.settings_items();
        let first_window = layout_settings(&items, content, 0);
        // Scrolling stops when the LAST row is at the top: with rows of
        // different heights, "rows that fit" is not a safe step size, and a
        // page whose tail could never be reached is a page with hidden rows.
        let max_scroll = if first_window.len() >= items.len() {
            0
        } else {
            items.len().saturating_sub(1)
        };
        self.settings_scroll = self.settings_scroll.min(max_scroll);
        self.settings_idx = self.settings_idx.min(items.len().saturating_sub(1));
        let rows = layout_settings(&items, content, self.settings_scroll);
        for (idx, r) in rows {
            let selected = idx == self.settings_idx;
            self.paint_settings_item(
                painter,
                texts,
                &items[idx].clone(),
                r,
                selected,
                is_hovered,
                content,
            );
        }
        if max_scroll > 0 {
            // A thin scrollbar on the pane's right edge: the page is longer than
            // the card and the rail says so without a hidden scroll to discover.
            let track = Rect {
                x: content.x + content.w - 3.0,
                y: content.y,
                w: 3.0,
                h: content.h,
            };
            painter.fill_round_rect_rgba_pub(
                track,
                2.0,
                ThemeTokens::rgba(self.theme.bg_input, 255),
                None,
            );
            let frac = (first_window.len().max(1) as f32 / items.len() as f32).clamp(0.1, 1.0);
            painter.fill_round_rect_rgba_pub(
                Rect {
                    x: track.x,
                    y: track.y + (content.h * (self.settings_scroll as f32 / items.len() as f32)).min(content.h - content.h * frac),
                    w: track.w,
                    h: (content.h * frac).max(12.0),
                },
                2.0,
                ThemeTokens::rgba(self.theme.accent_blue, 180),
                None,
            );
        }
        texts.push(StyledTextDraw {
            rect: Rect { x: card.x + 16.0, y: card.y + card.h - 18.0, w: card.w - 32.0, h: 14.0 },
            text: "Tab switches section · ↑↓ moves · Enter applies · Esc closes".into(),
            rgb: self.theme.text_dim,
            centred: false,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Sans,
            size_px: 9.5,
            bold: false,
            italic: false,
            wrap: false,
            clip: None,
        });
    }

    /// Paint the Web-parity WGPU workspace frame into `painter` cleanly.
    pub fn paint(&mut self, painter: &mut Painter) {
        let w = (painter.width() as f32 / painter.scale()).max(240.0);
        let h = (painter.height() as f32 / painter.scale()).max(200.0);
        self.size = (w, h);
        self.hits.clear();
        // Rebuilt by this frame: a disclosure that is gone must not keep the
        // wheel captured over the pixels where it used to be.
        self.perm_args_view = None;
        if let Some(gradient) = self.theme.gradient_for("bg_base") {
            // Band it over the whole window: this is the largest surface, and
            // it is where a gradient actually reads as depth.
            paint_vertical_gradient(painter, crate::tray::Rect { x: 0.0, y: 0.0, w, h }, &gradient);
        } else {
            painter.clear_rgb(self.theme.bg_base);
        }

        let mut texts: Vec<StyledTextDraw> = Vec::with_capacity(96);
        let hovered = self.hover.clone();
        let is_hovered = |id: &WsHit| hovered.as_ref() == Some(id);

        let show_sidebar = !self.sidebar_collapsed && w >= 720.0;
        let sb_w = if show_sidebar { L.sidebar_w } else { 0.0 };
        let show_inspector = self.inspector_open && w >= 920.0;
        let insp_w = if show_inspector { L.inspector_w } else { 0.0 };

        // ---- 1. LEFT SIDEBAR (264px, #0d0e13) ------------------------------
        if show_sidebar {
            self.paint_sidebar(painter, &mut texts, h, &is_hovered);
        }

        // ---- 2. MAIN SHELL (Top Nav + Stream + Composer + Inspector) -------
        let shell_x = sb_w;
        let shell_w = (w - sb_w).max(240.0);
        self.paint_top_nav(painter, &mut texts, shell_x, shell_w, show_sidebar, &is_hovered);

        let center_w = (shell_w - insp_w).max(240.0);
        let mut body_y = L.top_nav_h;
        if !self.goal.trim().is_empty() {
            self.paint_goal_banner(painter, &mut texts, shell_x, body_y, center_w, &is_hovered);
            body_y += L.goal_banner_h;
        }
        let composer_h = self.compute_composer_height(center_w);
        let composer_y = (h - composer_h - 14.0).max(body_y + 48.0);
        // Which pending approvals the dock will paint this frame, newest first.
        // Computed before the stream because the stream skips exactly these and
        // keeps any overflow - an ask must stay reachable even when the dock is
        // full.
        let docked_perms = self.docked_permissions(composer_y);
        let docked_modes = self.docked_mode_switches();
        let stream_rect = Rect {
            x: shell_x,
            y: body_y,
            w: center_w,
            h: (composer_y - body_y - 8.0).max(60.0),
        };

        // Subtle top-center ambient blue radial glow matching Web `style.css`
        painter.draw_radial_glow_pub(
            shell_x + center_w * 0.5,
            L.top_nav_h,
            (center_w * 0.48).max(180.0),
            210.0,
            self.theme.accent_blue,
            0.045,
            Some(stream_rect),
        );

        if self.items.is_empty() {
            self.paint_welcome_canvas(painter, &mut texts, stream_rect, &is_hovered);
        } else {
            self.paint_stream_canvas(painter, &mut texts, stream_rect, &is_hovered, &docked_perms, &docked_modes);
        }

        // The queued-prompt tray. The native window used to send `mode: "queue"` blind -
        // no read-back, no indication that a prompt was waiting, no way to see it
        // before it ran. It now paints what the server says is queued, so an
        // operator who typed three prompts while a turn ran can see all three and
        // what order they will fire in.
        self.paint_floating_composer(
            painter,
            &mut texts,
            shell_x,
            center_w,
            composer_y,
            composer_h,
            &is_hovered,
        );

        // The tray is painted AFTER the dock because `handle_click` scans `hits`
        // in REVERSE and takes the first match: painted before, the dock's own
        // hit covered the same pixels and won, which made the tray's buttons
        // unclickable - a control that drew and did nothing, the exact class of
        // bug the WsHit comment warns about. Nothing is covered by the change:
        // the tray sits ABOVE the dock, so the two rects do not overlap.
        //
        // Pending approvals are docked directly above the composer first, and
        // the queue tray grows from the dock's top edge: both asks stay in
        // view while the agent is blocked, and neither ever covers the input.
        let permission_top = self.paint_permission_dock(
            painter,
            &mut texts,
            shell_x,
            center_w,
            composer_y,
            &docked_perms,
            &docked_modes,
            &is_hovered,
        );
        if !self.queue.is_empty() {
            self.paint_queue_tray(painter, &mut texts, shell_x, center_w, permission_top, &is_hovered);
        }

        if show_inspector {
            self.paint_inspector_drawer(
                painter,
                &mut texts,
                Rect {
                    x: shell_x + center_w,
                    y: L.top_nav_h,
                    w: insp_w,
                    h: (h - L.top_nav_h).max(80.0),
                },
                &is_hovered,
            );
        }

        if self.overlay != OverlayKind::None {
            painter.draw_styled_text_batch_pub(&texts);
            texts.clear();
            self.paint_overlay(painter, &mut texts, w, h, &is_hovered);
        }

        painter.draw_styled_text_batch_pub(&texts);
        // What this frame drew, kept so a test can assert the STATE reached the
        // SCREEN. Without it, "apply_event populated the field" and "the operator
        // can see it" are indistinguishable, which is exactly how wave 44's Swarm
        // tab passed its test while rendering nothing.
        self.last_drawn_texts = texts.iter().map(|t| t.text.clone()).collect();
        let (pbytes, sc_len, hits, misses) = painter.stats_pub();
        self.last_painter_bytes = pbytes;
        self.last_shape_cache_len = sc_len;
        self.last_shape_hits = hits;
        self.last_shape_misses = misses;
    }

    fn paint_sidebar<'a>(
        &mut self,
        painter: &mut Painter,
        texts: &mut Vec<StyledTextDraw>,
        h: f32,
        is_hovered: &impl Fn(&WsHit) -> bool,
    ) {
        let sb_rect = Rect {
            x: 0.0,
            y: 0.0,
            w: L.sidebar_w,
            h,
        };
        if let Some(gradient) = self.theme.gradient_for("bg_sidebar") {
            paint_vertical_gradient(painter, sb_rect, &gradient);
        } else {
            let alpha = self.theme.surface_alpha("bg_sidebar");
            if alpha < 255 {
                // Glass: a pane over the base. The software painter has no
                // backdrop blur - that is a compositor feature - so this is
                // translucency only, honestly, not a smeared fake of a blur.
                painter.fill_rect_alpha_pub(sb_rect, self.theme.bg_sidebar, alpha);
            } else {
                painter.fill_rect_pub(sb_rect, self.theme.bg_sidebar);
            }
        }
        // The same edge the web draws as `.sidebar { border-right }`.
        paint_hairline(
            painter,
            Rect {
                x: L.sidebar_w - 1.0,
                y: 0.0,
                w: 1.0,
                h,
            },
            self.theme.border_subtle,
        );

        // Brand triangle `▲` + "Harness"
        painter.fill_triangle_aa_pub((22.0, 16.0), (14.5, 29.0), (29.5, 29.0), self.theme.text_primary);
        texts.push(StyledTextDraw {
            rect: Rect { x: 38.0, y: 12.0, w: 110.0, h: 24.0 },
            text: "Harness".into(),
            rgb: self.theme.text_primary,
            centred: false,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Sans,
            size_px: 14.5,
            bold: true,
            italic: false,
            wrap: false,
            clip: None,
        });

        // Command Palette button (Ctrl+K) + Collapse Sidebar button
        let cmdk_rect = Rect { x: L.sidebar_w - 64.0, y: 11.0, w: 26.0, h: 26.0 };
        painter.fill_round_rect_rgba_pub(
            cmdk_rect,
            6.0,
            if is_hovered(&WsHit::OpenOverlay(OverlayKind::CommandPalette)) {
                ThemeTokens::rgba(self.theme.bg_elevated, 255)
            } else {
                ThemeTokens::rgba(self.theme.bg_card, 255)
            },
            None,
        );
        painter.stroke_round_rect_rgba_pub(cmdk_rect, 6.0, self.theme.border_subtle, None);
        painter.draw_icon_search_pub(cmdk_rect, self.theme.text_secondary);
        self.hits.push((cmdk_rect, WsHit::OpenOverlay(OverlayKind::CommandPalette)));

        let col_rect = Rect { x: L.sidebar_w - 34.0, y: 11.0, w: 26.0, h: 26.0 };
        painter.fill_round_rect_rgba_pub(
            col_rect,
            6.0,
            if is_hovered(&WsHit::ToggleSidebar) {
                ThemeTokens::rgba(self.theme.bg_elevated, 255)
            } else {
                ThemeTokens::rgba(self.theme.bg_card, 255)
            },
            None,
        );
        painter.stroke_round_rect_rgba_pub(col_rect, 6.0, self.theme.border_subtle, None);
        painter.draw_icon_pane_pub(col_rect, self.theme.text_secondary, false);
        self.hits.push((col_rect, WsHit::ToggleSidebar));

        // Nav link: Automations (redundant full-width New Conversation CTA removed for Web parity)
        let auto_rect = Rect { x: 12.0, y: 50.0, w: L.sidebar_w - 24.0, h: 30.0 };
        if is_hovered(&WsHit::OpenOverlay(OverlayKind::Automations)) {
            painter.fill_round_rect_rgba_pub(auto_rect, 8.0, ThemeTokens::rgba(self.theme.bg_card_hover, 255), None);
        }
        texts.push(StyledTextDraw {
            rect: Rect { x: auto_rect.x, y: auto_rect.y + 5.0, w: auto_rect.w, h: 20.0 },
            text: "Automations".into(),
            rgb: self.theme.text_secondary,
            centred: false,
            left_pad: 12.0,
            caret_chars: None,
            font: FontKind::Sans,
            size_px: 12.5,
            bold: false,
            italic: false,
            wrap: false,
            clip: None,
        });
        self.hits.push((auto_rect, WsHit::OpenOverlay(OverlayKind::Automations)));

        // Projects header, the `+` that opens the inline creator, then one row
        // per project. Every row is MEASURED into the column: the conversation
        // header and list start under the last row instead of at a fixed y that
        // a long project list would paint on top of.
        let footer_h = 46.0;
        let projects_head_y = 92.0;
        texts.push(StyledTextDraw {
            rect: Rect { x: 14.0, y: projects_head_y, w: 120.0, h: 18.0 },
            text: "PROJECTS".into(),
            rgb: self.theme.text_dim,
            centred: false,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Sans,
            size_px: 10.5,
            bold: true,
            italic: false,
            wrap: false,
            clip: None,
        });
        let add_proj = Rect { x: L.sidebar_w - 28.0, y: projects_head_y - 3.0, w: 20.0, h: 20.0 };
        painter.fill_round_rect_rgba_pub(
            add_proj,
            5.0,
            if is_hovered(&WsHit::NewProject) {
                ThemeTokens::rgba(self.theme.bg_elevated, 255)
            } else {
                ThemeTokens::rgba(self.theme.bg_card, 255)
            },
            None,
        );
        texts.push(StyledTextDraw {
            rect: add_proj,
            // The same button closes the form it opened, so its glyph says
            // which way it will go.
            text: if self.project_form_open { "x".into() } else { "+".into() },
            rgb: self.theme.text_secondary,
            centred: true,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Sans,
            size_px: 12.0,
            bold: true,
            italic: false,
            wrap: false,
            clip: None,
        });
        self.hits.push((add_proj, WsHit::NewProject));

        let mut y = projects_head_y + 22.0;
        // One project row plus the conversations header and a session row must
        // still fit above the footer, so the project list stops early rather
        // than pushing them off-screen.
        let projects_room = (h - footer_h - 60.0).max(y);
        if self.projects.is_empty() {
            texts.push(StyledTextDraw {
                rect: Rect { x: 14.0, y: y + 2.0, w: L.sidebar_w - 28.0, h: 16.0 },
                text: "No projects found".into(),
                rgb: self.theme.text_dim,
                centred: false,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 11.0,
                bold: false,
                italic: false,
                wrap: false,
                clip: None,
            });
            y += 22.0;
        } else {
            for (idx, proj) in self.projects.iter().enumerate() {
                if y + 28.0 > projects_room {
                    let hidden = self.projects.len() - idx;
                    texts.push(StyledTextDraw {
                        rect: Rect { x: 14.0, y, w: L.sidebar_w - 28.0, h: 14.0 },
                        text: format!("… {hidden} more"),
                        rgb: self.theme.text_dim,
                        centred: false,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 10.0,
                        bold: false,
                        italic: false,
                        wrap: false,
                        clip: None,
                    });
                    y += 18.0;
                    break;
                }
                let row = Rect { x: 10.0, y, w: L.sidebar_w - 20.0, h: 26.0 };
                let hit = WsHit::ProjectRow(idx);
                if proj.is_active || is_hovered(&hit) {
                    painter.fill_round_rect_rgba_pub(
                        row,
                        8.0,
                        ThemeTokens::rgba(
                            if proj.is_active { self.theme.bg_elevated } else { self.theme.bg_card_hover },
                            255,
                        ),
                        None,
                    );
                }
                if proj.is_active {
                    painter.fill_round_rect_rgba_pub(
                        Rect { x: row.x + 2.0, y: row.y + 5.0, w: 3.0, h: row.h - 10.0 },
                        2.0,
                        ThemeTokens::rgba(self.theme.accent_blue, 255),
                        None,
                    );
                }
                painter.fill_circle_aa_pub(
                    row.x + 14.0,
                    row.y + row.h * 0.5,
                    3.0,
                    ThemeTokens::rgba(
                        if proj.is_active { self.theme.accent_blue } else { self.theme.text_dim },
                        255,
                    ),
                );
                texts.push(StyledTextDraw {
                    rect: Rect { x: row.x + 24.0, y: row.y + 5.0, w: row.w - 54.0, h: 18.0 },
                    text: compact_line(&proj.name, 22),
                    rgb: if proj.is_active { self.theme.text_primary } else { self.theme.text_secondary },
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 12.0,
                    bold: proj.is_active,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                texts.push(StyledTextDraw {
                    rect: Rect { x: row.x + row.w - 30.0, y: row.y + 5.0, w: 24.0, h: 18.0 },
                    text: if proj.session_count > 0 {
                        proj.session_count.to_string()
                    } else {
                        String::new()
                    },
                    rgb: self.theme.text_muted,
                    centred: true,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Mono,
                    size_px: 10.0,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                self.hits.push((row, hit));
                y += 28.0;
            }
        }

        // Inline New Project form: one measured field, then a hint row. Open
        // from the `+`, commit with Enter or Create, dismiss with Escape or the
        // `x` the `+` becomes.
        if self.project_form_open {
            let input = Rect { x: 12.0, y: y + 2.0, w: L.sidebar_w - 24.0 - 58.0, h: 24.0 };
            painter.fill_round_rect_rgba_pub(input, 6.0, ThemeTokens::rgba(self.theme.bg_input, 255), None);
            painter.stroke_round_rect_rgba_pub(input, 6.0, self.theme.border_focus, None);
            texts.push(StyledTextDraw {
                rect: Rect { x: input.x + 6.0, y: input.y + 4.0, w: input.w - 12.0, h: 18.0 },
                text: if self.project_name.is_empty() {
                    "Project name".to_string()
                } else {
                    self.project_name.clone()
                },
                rgb: if self.project_name.is_empty() { self.theme.text_dim } else { self.theme.text_primary },
                centred: false,
                left_pad: 0.0,
                caret_chars: if self.project_name.is_empty() { None } else { Some(self.project_name.chars().count()) },
                font: FontKind::Sans,
                size_px: 11.5,
                bold: false,
                italic: false,
                wrap: false,
                clip: Some(input),
            });
            let create = Rect { x: input.x + input.w + 6.0, y: input.y, w: 52.0, h: 24.0 };
            painter.fill_round_rect_rgba_pub(
                create,
                6.0,
                ThemeTokens::rgba(
                    if is_hovered(&WsHit::ProjectFormSubmit) { self.theme.bg_card_hover } else { self.theme.bg_elevated },
                    255,
                ),
                None,
            );
            texts.push(StyledTextDraw {
                rect: create,
                text: "Create".into(),
                rgb: self.theme.text_primary,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 11.0,
                bold: true,
                italic: false,
                wrap: false,
                clip: None,
            });
            self.hits.push((create, WsHit::ProjectFormSubmit));
            y += 26.0;
            texts.push(StyledTextDraw {
                rect: Rect { x: 14.0, y: y + 1.0, w: L.sidebar_w - 28.0, h: 14.0 },
                text: "Enter creates · Esc cancels".into(),
                rgb: self.theme.text_dim,
                centred: false,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 10.0,
                bold: false,
                italic: false,
                wrap: false,
                clip: None,
            });
            y += 16.0;
        }

        // Conversations header + new conversation `+` button (Knowledge chip removed for Web parity)
        let conv_head_y = y + 10.0;
        texts.push(StyledTextDraw {
            rect: Rect { x: 14.0, y: conv_head_y, w: 150.0, h: 18.0 },
            text: "CONVERSATIONS".into(),
            rgb: self.theme.text_dim,
            centred: false,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Sans,
            size_px: 10.5,
            bold: true,
            italic: false,
            wrap: false,
            clip: None,
        });
        let add_conv = Rect { x: L.sidebar_w - 28.0, y: conv_head_y - 3.0, w: 20.0, h: 20.0 };
        painter.fill_round_rect_rgba_pub(
            add_conv,
            5.0,
            if is_hovered(&WsHit::NewKnowledgeSession) {
                ThemeTokens::rgba(self.theme.bg_elevated, 255)
            } else {
                ThemeTokens::rgba(self.theme.bg_card, 255)
            },
            None,
        );
        texts.push(StyledTextDraw {
            rect: add_conv,
            text: "+".into(),
            rgb: self.theme.text_secondary,
            centred: true,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Sans,
            size_px: 12.0,
            bold: true,
            italic: false,
            wrap: false,
            clip: None,
        });
        self.hits.push((add_conv, WsHit::NewKnowledgeSession));

        // Scrollable Sessions list
        let list_top = conv_head_y + 26.0;
        let list_clip = Rect {
            x: 8.0,
            y: list_top,
            w: L.sidebar_w - 16.0,
            h: (h - footer_h - list_top - 4.0).max(20.0),
        };
        let row_h = 34.0;
        let mut y = list_top;
        for (idx, sess) in self.sessions.iter().enumerate().skip(self.sidebar_scroll) {
            if y + row_h > list_clip.y + list_clip.h {
                break;
            }
            let row_rect = Rect {
                x: 10.0,
                y,
                w: L.sidebar_w - 20.0,
                h: row_h - 4.0,
            };
            let is_active = self.active_session_id.as_deref() == Some(sess.id.as_str());
            if is_active || is_hovered(&WsHit::SessionRow(idx)) {
                painter.fill_round_rect_rgba_pub(
                    row_rect,
                    8.0,
                    if is_active {
                        ThemeTokens::rgba(self.theme.bg_elevated, 255)
                    } else {
                        ThemeTokens::rgba(self.theme.bg_card_hover, 255)
                    },
                    Some(list_clip),
                );
            }
            if is_active {
                painter.fill_round_rect_rgba_pub(
                    Rect { x: row_rect.x + 2.0, y: row_rect.y + 6.0, w: 3.0, h: row_rect.h - 12.0 },
                    2.0,
                    ThemeTokens::rgba(self.theme.accent_blue, 255),
                    Some(list_clip),
                );
            }
            let dot_rgb = match sess.status.as_str() {
                "running" => self.theme.accent_amber,
                "failed" | "error" => self.theme.accent_red,
                _ => self.theme.accent_green,
            };
            painter.fill_circle_aa_pub(row_rect.x + 14.0, row_rect.y + row_rect.h * 0.5, 3.0, ThemeTokens::rgba(dot_rgb, 255));
            let title = if sess.task.trim().is_empty() {
                "New Conversation".to_string()
            } else {
                compact_line(&sess.task, 25)
            };
            // The row's action glyphs live on its right edge, so the title
            // stops short of them: 24px of glyph space. Three glyphs at 18x18
            // would need 54px plus gaps, which a 200px-wide sidebar cannot give
            // alongside a timestamp, so FORK is the one that ships here - it is
            // the only one of the three that needs no confirmation and no state.
            // Three glyphs: delete, rename, fork. Each 18x18 with a 4px gap, so
            // the title narrows by 70px in total. That is the whole cost of a
            // destructive action being reachable, and it is paid only in the
            // sidebar - which is where a conversation is chosen.
            let glyph_w = 18.0;
            let fork_x = row_rect.x + row_rect.w - glyph_w - 8.0;
            let rename_x = fork_x - glyph_w - 4.0;
            let delete_x = rename_x - glyph_w - 4.0;
            // The leftmost slot, so the existing title-stop arithmetic below
            // keeps working unchanged.
            let glyph_x = delete_x;
            texts.push(StyledTextDraw {
                rect: Rect { x: row_rect.x + 24.0, y: row_rect.y + 5.0, w: (glyph_x - 8.0) - (row_rect.x + 24.0), h: 20.0 },
                text: title,
                rgb: if is_active { self.theme.text_primary } else { self.theme.text_secondary },
                centred: false,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 12.5,
                bold: is_active,
                italic: false,
                wrap: false,
                clip: Some(list_clip),
            });
            self.hits.push((row_rect, WsHit::SessionRow(idx)));
            // The fork glyph, and its hit. Drawn and pushed AFTER the row's own
            // hit, so a click on the glyph resolves to the glyph.
            let fork_r = Rect { x: fork_x, y: row_rect.y + row_rect.h * 0.5 - 9.0, w: glyph_w, h: glyph_w };
            let fork_hovered = is_hovered(&WsHit::SessionRowFork(idx));
            painter.fill_round_rect_rgba_pub(
                fork_r,
                4.0,
                ThemeTokens::rgba(
                    if fork_hovered { self.theme.bg_card_hover } else { self.theme.bg_elevated },
                    255,
                ),
                None,
            );
            texts.push(StyledTextDraw {
                rect: fork_r,
                // "⑂" is the fork glyph, drawn as text because the Painter has no
                // icon blit - its whole surface is rects, rounded rects, circles,
                // triangles, lines, text and a glow.
                text: "\u{2442}".into(),
                rgb: self.theme.text_secondary,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 12.0,
                bold: false,
                italic: false,
                wrap: false,
                clip: Some(list_clip),
            });
            self.hits.push((fork_r, WsHit::SessionRowFork(idx)));
            let rename_r = Rect { x: rename_x, y: row_rect.y + row_rect.h * 0.5 - 9.0, w: glyph_w, h: glyph_w };
            let rename_hovered = is_hovered(&WsHit::SessionRowRename(idx));
            painter.fill_round_rect_rgba_pub(
                rename_r,
                4.0,
                ThemeTokens::rgba(
                    if rename_hovered { self.theme.bg_card_hover } else { self.theme.bg_elevated },
                    255,
                ),
                None,
            );
            texts.push(StyledTextDraw {
                rect: rename_r,
                // "✎" as text: the Painter has no icon blit.
                text: "\u{270e}".into(),
                rgb: self.theme.text_secondary,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 12.0,
                bold: false,
                italic: false,
                wrap: false,
                clip: Some(list_clip),
            });
            let delete_r = Rect { x: delete_x, y: row_rect.y + row_rect.h * 0.5 - 9.0, w: glyph_w, h: glyph_w };
            let delete_hovered = is_hovered(&WsHit::SessionRowDelete(idx));
            painter.fill_round_rect_rgba_pub(
                delete_r,
                4.0,
                ThemeTokens::rgba(
                    if delete_hovered { self.theme.bg_card_hover } else { self.theme.bg_elevated },
                    255,
                ),
                None,
            );
            texts.push(StyledTextDraw {
                rect: delete_r,
                // "🗑" - the trash glyph, as text, because the Painter has no icon blit.
                text: "\u{1f5d1}".into(),
                rgb: self.theme.text_secondary,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                // One step smaller than its neighbours: it is an ink glyph and the
                // tray's own tables use the same trick to keep 18px cells legible.
                size_px: 11.0,
                bold: false,
                italic: false,
                wrap: false,
                clip: Some(list_clip),
            });
            self.hits.push((delete_r, WsHit::SessionRowDelete(idx)));
            let delete_r = Rect { x: delete_x, y: row_rect.y + row_rect.h * 0.5 - 9.0, w: glyph_w, h: glyph_w };
            let delete_hovered = is_hovered(&WsHit::SessionRowDelete(idx));
            painter.fill_round_rect_rgba_pub(
                delete_r,
                4.0,
                ThemeTokens::rgba(
                    if delete_hovered { self.theme.bg_card_hover } else { self.theme.bg_elevated },
                    255,
                ),
                None,
            );
            texts.push(StyledTextDraw {
                rect: delete_r,
                // "🗑" - the trash glyph, as text, because the Painter has no icon blit.
                text: "\u{1f5d1}".into(),
                rgb: self.theme.text_secondary,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                // One step smaller than its neighbours: it is an ink glyph and the
                // tray's own tables use the same trick to keep 18px cells legible.
                size_px: 11.0,
                bold: false,
                italic: false,
                wrap: false,
                clip: Some(list_clip),
            });
            self.hits.push((delete_r, WsHit::SessionRowDelete(idx)));
            self.hits.push((rename_r, WsHit::SessionRowRename(idx)));
            y += row_h;
        }

        // Sidebar footer: Settings button
        let foot_y = h - footer_h;
        paint_hairline(
            painter,
            Rect { x: 0.0, y: foot_y, w: L.sidebar_w - 1.0, h: 1.0 },
            self.theme.border_subtle,
        );
        let settings_rect = Rect { x: 10.0, y: foot_y + 7.0, w: L.sidebar_w - 20.0, h: 32.0 };
        if is_hovered(&WsHit::OpenOverlay(OverlayKind::Settings)) {
            painter.fill_round_rect_rgba_pub(settings_rect, 8.0, ThemeTokens::rgba(self.theme.bg_card_hover, 255), None);
        }
        texts.push(StyledTextDraw {
            rect: Rect { x: settings_rect.x, y: settings_rect.y + 6.0, w: settings_rect.w, h: 20.0 },
            text: "Settings  &  Telemetry".into(),
            rgb: self.theme.text_secondary,
            centred: false,
            left_pad: 12.0,
            caret_chars: None,
            font: FontKind::Sans,
            size_px: 12.5,
            bold: false,
            italic: false,
            wrap: false,
            clip: None,
        });
        self.hits.push((settings_rect, WsHit::OpenOverlay(OverlayKind::Settings)));
    }

    fn paint_top_nav(
        &mut self,
        painter: &mut Painter,
        texts: &mut Vec<StyledTextDraw>,
        shell_x: f32,
        shell_w: f32,
        show_sidebar: bool,
        is_hovered: &impl Fn(&WsHit) -> bool,
    ) {
        let nav_rect = Rect {
            x: shell_x,
            y: 0.0,
            w: shell_w,
            h: L.top_nav_h,
        };
        let nav_alpha = self.theme.surface_alpha("bg_nav");
        if nav_alpha < 255 {
            painter.fill_rect_alpha_pub(nav_rect, self.theme.bg_nav, nav_alpha);
        } else {
            painter.fill_rect_pub(nav_rect, self.theme.bg_nav);
        }
        paint_hairline(
            painter,
            Rect { x: shell_x, y: L.top_nav_h - 1.0, w: shell_w, h: 1.0 },
            self.theme.border_subtle,
        );

        let mut lx = shell_x + 14.0;
        if !show_sidebar {
            let exp_rect = Rect { x: lx, y: 10.0, w: 28.0, h: 28.0 };
            painter.fill_round_rect_rgba_pub(
                exp_rect,
                6.0,
                if is_hovered(&WsHit::ToggleSidebar) {
                    ThemeTokens::rgba(self.theme.bg_elevated, 255)
                } else {
                    ThemeTokens::rgba(self.theme.bg_card, 255)
                },
                None,
            );
            painter.stroke_round_rect_rgba_pub(exp_rect, 6.0, self.theme.border_subtle, None);
            painter.draw_icon_pane_pub(exp_rect, self.theme.text_secondary, false);
            self.hits.push((exp_rect, WsHit::ToggleSidebar));
            lx += 36.0;
        }

        // Modify mode indicator: a session execution mode, so it sits beside
        // the navigation rather than among the telemetry pills. No hit rect -
        // the native direct toggle is not offered (the web console and the
        // command palette own it), so the chip is a state readout only.
        if self.modify_mode {
            let chip = Rect { x: lx, y: 11.0, w: 74.0, h: 26.0 };
            painter.fill_round_rect_rgba_pub(
                chip,
                13.0,
                ThemeTokens::rgba(self.theme.accent_amber, 30),
                None,
            );
            painter.stroke_round_rect_rgba_pub(
                chip,
                13.0,
                ThemeTokens::rgba(self.theme.accent_amber, 140),
                None,
            );
            texts.push(StyledTextDraw {
                rect: chip,
                text: "MODIFY".into(),
                rgb: self.theme.accent_amber,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 10.5,
                bold: true,
                italic: false,
                wrap: false,
                clip: None,
            });
        }

        // Right-side pill clusters matching index.html `.top-nav-right`
        let mut rx = shell_x + shell_w - 12.0;
        // The live worker count, read once: the pill and the inspector's dot
        // must not disagree about whether a swarm is running.
        let workers = self.running_subagent_count();

        // 1. Inspector toggle button (with blue activity dot when active)
        let insp_btn = Rect { x: rx - 30.0, y: 10.0, w: 30.0, h: 28.0 };
        painter.fill_round_rect_rgba_pub(
            insp_btn,
            7.0,
            if self.inspector_open {
                ThemeTokens::rgba(self.theme.accent_blue, 42)
            } else if is_hovered(&WsHit::ToggleInspector) {
                ThemeTokens::rgba(self.theme.bg_elevated, 255)
            } else {
                ThemeTokens::rgba(self.theme.bg_card, 255)
            },
            None,
        );
        painter.stroke_round_rect_rgba_pub(
            insp_btn,
            7.0,
            if self.inspector_open { self.theme.border_focus } else { self.theme.border_subtle },
            None,
        );
        painter.draw_icon_pane_pub(
            insp_btn,
            if self.inspector_open { self.theme.accent_blue } else { self.theme.text_secondary },
            true,
        );
        if self.session_running || workers > 0 {
            painter.fill_circle_aa_pub(
                insp_btn.x + insp_btn.w - 5.0,
                insp_btn.y + 5.0,
                2.5,
                ThemeTokens::rgba(self.theme.accent_blue, 255),
            );
        }
        self.hits.push((insp_btn, WsHit::ToggleInspector));
        rx = insp_btn.x - 8.0;

        // 1b. Settings gear button matching Web top-nav-right
        let gear_btn = Rect { x: rx - 30.0, y: 10.0, w: 30.0, h: 28.0 };
        painter.fill_round_rect_rgba_pub(
            gear_btn,
            7.0,
            if is_hovered(&WsHit::OpenOverlay(OverlayKind::Settings)) {
                ThemeTokens::rgba(self.theme.bg_elevated, 255)
            } else {
                ThemeTokens::rgba(self.theme.bg_card, 255)
            },
            None,
        );
        painter.stroke_round_rect_rgba_pub(gear_btn, 7.0, self.theme.border_subtle, None);
        painter.draw_icon_gear_pub(gear_btn, self.theme.text_secondary);
        self.hits.push((gear_btn, WsHit::OpenOverlay(OverlayKind::Settings)));
        rx = gear_btn.x - 8.0;

        // 1c-bis. Copy-the-conversation button, beside the gear.
        //
        // The label is the WORD, not an icon: `Painter` offers four vector icons
        // (pane, gear, and two more) and none of them reads as "copy", and a
        // hand-drawn glyph that half-looks-like-something is worse than a word.
        let copy_btn = Rect { x: rx - 46.0, y: 10.0, w: 46.0, h: 28.0 };
        painter.fill_round_rect_rgba_pub(
            copy_btn,
            7.0,
            if is_hovered(&WsHit::CopyTranscript) {
                ThemeTokens::rgba(self.theme.bg_elevated, 255)
            } else {
                ThemeTokens::rgba(self.theme.bg_card, 255)
            },
            None,
        );
        painter.stroke_round_rect_rgba_pub(copy_btn, 7.0, self.theme.border_subtle, None);
        texts.push(StyledTextDraw {
            rect: copy_btn,
            text: "Copy".into(),
            rgb: if is_hovered(&WsHit::CopyTranscript) {
                self.theme.text_primary
            } else {
                self.theme.text_secondary
            },
            centred: true,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Sans,
            size_px: 11.0,
            bold: false,
            italic: false,
            wrap: false,
            clip: None,
        });
        self.hits.push((copy_btn, WsHit::CopyTranscript));
        rx = copy_btn.x - 8.0;

        // 1c. Active task pill when session is running (matches Web `.top-running-pill`)
        //
        // It carries the live worker count: a swarm is the one part of a run
        // whose work happens off the main thread, and "Running" alone cannot
        // tell an operator whether six workers or none are still going. The
        // pill widens only when there is a number to show, so the idle-turn
        // layout is unchanged.
        if self.session_running {
            let run_w = if workers == 0 { 112.0 } else { 128.0 };
            let run_r = Rect { x: rx - run_w, y: 10.0, w: run_w, h: 28.0 };
            painter.fill_round_rect_rgba_pub(run_r, 14.0, ThemeTokens::rgba(self.theme.accent_amber, 26), None);
            painter.stroke_round_rect_rgba_pub(run_r, 14.0, ThemeTokens::rgba(self.theme.accent_amber, 90), None);
            painter.fill_circle_aa_pub(run_r.x + 12.0, run_r.y + 14.0, 3.5, ThemeTokens::rgba(self.theme.accent_amber, 255));
            texts.push(StyledTextDraw {
                rect: Rect { x: run_r.x + 20.0, y: run_r.y + 5.0, w: run_w - 62.0, h: 18.0 },
                text: if workers == 0 { "Running".into() } else { format!("Running · {workers}") },
                rgb: self.theme.accent_amber,
                centred: false,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 11.0,
                bold: true,
                italic: false,
                wrap: false,
                clip: None,
            });
            let stop_r = Rect { x: run_r.x + run_w - 38.0, y: run_r.y + 4.0, w: 34.0, h: 20.0 };
            painter.fill_round_rect_rgba_pub(stop_r, 10.0, ThemeTokens::rgba(self.theme.accent_red, 210), None);
            texts.push(StyledTextDraw {
                rect: stop_r,
                text: "Stop".into(),
                rgb: self.theme.text_primary,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 10.0,
                bold: true,
                italic: false,
                wrap: false,
                clip: None,
            });
            self.hits.push((stop_r, WsHit::StopOrContinue));
            rx = run_r.x - 8.0;
        }

        // 2. Context & Cache telemetry pill
        let pct = if self.max_ctx_tokens > 0 {
            ((self.ctx_tokens as f64 / self.max_ctx_tokens as f64) * 100.0).min(100.0)
        } else {
            0.0
        };
        let ctx_txt = if self.cached_tokens > 0 || self.cache_hit_pct > 0.0 {
            format!("ctx {:.1}k ({:.0}%)  cache {:.0}%", self.ctx_tokens as f64 / 1000.0, pct, self.cache_hit_pct)
        } else {
            format!("ctx {:.1}k ({:.0}%)", self.ctx_tokens as f64 / 1000.0, pct)
        };
        let ctx_w = (ctx_txt.len() as f32 * 6.8 + 18.0).clamp(112.0, 210.0);
        let ctx_rect = Rect { x: rx - ctx_w, y: 10.0, w: ctx_w, h: 28.0 };
        painter.fill_round_rect_rgba_pub(ctx_rect, 14.0, ThemeTokens::rgba(self.theme.bg_card, 255), None);
        painter.stroke_round_rect_rgba_pub(ctx_rect, 14.0, self.theme.border_subtle, None);
        texts.push(StyledTextDraw {
            rect: ctx_rect,
            text: ctx_txt,
            rgb: if self.cache_hit_pct >= 75.0 { self.theme.accent_green } else { self.theme.text_secondary },
            centred: true,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Mono,
            size_px: 11.0,
            bold: false,
            italic: false,
            wrap: false,
            clip: None,
        });
        // Clicking the pill answers the question it asks: WHAT IS THE CONTEXT, not
            // "change some settings". It used to open the Settings modal - a
            // control for a different question - so the breakdown is the
            // destination now, and it fetches fresh numbers on the way in.
            self.hits.push((ctx_rect, WsHit::OpenOverlay(OverlayKind::ContextBreakdown)));
        rx = ctx_rect.x - 8.0;

        // 3. Condensed Settings button in top bar (hosts Server, Verbosity, Compact Context, Providers)
        if rx - 76.0 > lx + 80.0 {
            let set_rect = Rect { x: rx - 70.0, y: 10.0, w: 70.0, h: 28.0 };
            painter.fill_round_rect_rgba_pub(
                set_rect,
                14.0,
                if is_hovered(&WsHit::OpenOverlay(OverlayKind::Settings)) {
                    ThemeTokens::rgba(self.theme.bg_elevated, 255)
                } else {
                    ThemeTokens::rgba(self.theme.bg_card, 255)
                },
                None,
            );
            painter.stroke_round_rect_rgba_pub(set_rect, 14.0, self.theme.border_subtle, None);
            texts.push(StyledTextDraw {
                rect: set_rect,
                text: "Settings".into(),
                rgb: self.theme.text_secondary,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 11.5,
                bold: false,
                italic: false,
                wrap: false,
                clip: None,
            });
            self.hits.push((set_rect, WsHit::OpenOverlay(OverlayKind::Settings)));
            rx = set_rect.x - 8.0;
        }

        // Running / error state dot (condensed beside title rather than heavy extra pill)
        if self.session_running || self.session_failed {
            let dot_c = if self.session_running { self.theme.accent_amber } else { self.theme.accent_red };
            painter.fill_circle_aa_pub(lx + 4.0, 24.0, 4.0, ThemeTokens::rgba(dot_c, 255));
            lx += 14.0;
        }

        // Breadcrumb title in remaining left space
        let title = self
            .active_session_id
            .as_ref()
            .and_then(|id| self.sessions.iter().find(|s| &s.id == id))
            .map(|s| {
                if s.task.trim().is_empty() {
                    "New Conversation".to_string()
                } else {
                    s.task.clone()
                }
            })
            .unwrap_or_else(|| "New Conversation".to_string());
        let title_w = (rx - lx - 8.0).max(40.0);
        texts.push(StyledTextDraw {
            rect: Rect { x: lx, y: 13.0, w: title_w, h: 22.0 },
            text: compact_line(&title, (title_w / 7.5).max(8.0) as usize),
            rgb: self.theme.text_primary,
            centred: false,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Sans,
            size_px: 13.5,
            bold: true,
            italic: false,
            wrap: false,
            clip: Some(Rect { x: lx, y: 0.0, w: title_w, h: L.top_nav_h }),
        });
    }

    fn paint_goal_banner(
        &mut self,
        painter: &mut Painter,
        texts: &mut Vec<StyledTextDraw>,
        shell_x: f32,
        y: f32,
        shell_w: f32,
        is_hovered: &impl Fn(&WsHit) -> bool,
    ) {
        let is_paused = self.goal_status.eq_ignore_ascii_case("paused");
        let r = Rect { x: shell_x, y, w: shell_w, h: L.goal_banner_h };
        // A tint of the theme's own accent, not a hardcoded brown/green band: a
                // dark literal behind the goal text made the banner read at ~1.1:1
                // under a light theme. The banner paints over the cleared
                // background, so an alpha fill is the same look on every palette.
                painter.fill_rect_alpha_pub(
                    r,
                    if is_paused { self.theme.accent_amber } else { self.theme.accent_green },
                    if is_paused { 46 } else { 38 },
                );
        // The banner's own bottom edge, in the accent it is already tinted with -
        // the web paints exactly this as `border-bottom: 1px solid rgba(52, 211,
        // 153, 0.22)`, so the edge moves with the palette instead of staying a
        // dark smear of brown or green under a light one.
        let edge = if is_paused { self.theme.accent_amber } else { self.theme.accent_green };
        paint_hairline(
            painter,
            Rect { x: shell_x, y: y + L.goal_banner_h - 1.0, w: shell_w, h: 1.0 },
            ThemeTokens::rgba(edge, 56),
        );

        let badge_w = if is_paused { 58.0 } else { 46.0 };
        let badge_c = if is_paused { self.theme.accent_amber } else { self.theme.accent_green };
        let badge = Rect { x: shell_x + 14.0, y: y + 7.0, w: badge_w, h: 20.0 };
        painter.fill_round_rect_rgba_pub(badge, 5.0, ThemeTokens::rgba(badge_c, 45), None);
        texts.push(StyledTextDraw {
            rect: badge,
            text: if is_paused { "PAUSED".into() } else { "GOAL".into() },
            rgb: badge_c,
            centred: true,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Mono,
            size_px: 10.5,
            bold: true,
            italic: false,
            wrap: false,
            clip: None,
        });

        let clr = Rect { x: shell_x + shell_w - 64.0, y: y + 6.0, w: 52.0, h: 22.0 };
        painter.fill_round_rect_rgba_pub(
            clr,
            6.0,
            if is_hovered(&WsHit::ClearGoal) {
                ThemeTokens::rgba(self.theme.accent_red, 50)
            } else {
                ThemeTokens::rgba(self.theme.bg_card, 220)
            },
            None,
        );
        painter.stroke_round_rect_rgba_pub(clr, 6.0, self.theme.border_subtle, None);
        texts.push(StyledTextDraw {
            rect: clr,
            text: "Clear".into(),
            rgb: self.theme.text_secondary,
            centred: true,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Sans,
            size_px: 11.0,
            bold: false,
            italic: false,
            wrap: false,
            clip: None,
        });
        self.hits.push((clr, WsHit::ClearGoal));

        let pr_btn = Rect { x: clr.x - 66.0, y: y + 6.0, w: 58.0, h: 22.0 };
        painter.fill_round_rect_rgba_pub(
            pr_btn,
            6.0,
            if is_hovered(&WsHit::PauseOrResumeGoal) {
                ThemeTokens::rgba(self.theme.bg_elevated, 255)
            } else {
                ThemeTokens::rgba(self.theme.bg_card, 220)
            },
            None,
        );
        painter.stroke_round_rect_rgba_pub(pr_btn, 6.0, self.theme.border_subtle, None);
        texts.push(StyledTextDraw {
            rect: pr_btn,
            text: if is_paused { "Resume".into() } else { "Pause".into() },
            rgb: if is_paused { self.theme.accent_amber } else { self.theme.text_secondary },
            centred: true,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Sans,
            size_px: 11.0,
            bold: is_paused,
            italic: false,
            wrap: false,
            clip: None,
        });
        self.hits.push((pr_btn, WsHit::PauseOrResumeGoal));

        let gw = (pr_btn.x - badge.x - badge.w - 16.0).max(40.0);
        let goal_display = if is_paused && !self.goal_note.trim().is_empty() {
            format!("{} — {}", self.goal, self.goal_note.trim())
        } else {
            self.goal.clone()
        };
        texts.push(StyledTextDraw {
            rect: Rect { x: badge.x + badge.w + 10.0, y: y + 7.0, w: gw, h: 20.0 },
            text: compact_line(&goal_display, (gw / 7.0).max(12.0) as usize),
            rgb: self.theme.text_primary,
            centred: false,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Sans,
            size_px: 12.5,
            bold: false,
            italic: false,
            wrap: false,
            clip: None,
        });
    }

    fn paint_welcome_canvas(
        &mut self,
        painter: &mut Painter,
        texts: &mut Vec<StyledTextDraw>,
        area: Rect,
        is_hovered: &impl Fn(&WsHit) -> bool,
    ) {
        let col_w = (area.w - 48.0).min(680.0).max(260.0);
        let col_x = area.x + (area.w - col_w) * 0.5;
        let top_y = area.y + ((area.h - 280.0) * 0.42).max(18.0);

        // Centered welcome badge `▲`
        let badge = Rect { x: col_x + col_w * 0.5 - 22.0, y: top_y, w: 44.0, h: 44.0 };
        painter.fill_round_rect_rgba_pub(badge, 12.0, ThemeTokens::rgba(self.theme.bg_card, 255), Some(area));
        painter.stroke_round_rect_rgba_pub(badge, 12.0, self.theme.border_card, Some(area));
        painter.fill_triangle_aa_pub(
            (badge.x + 22.0, badge.y + 12.0),
            (badge.x + 12.0, badge.y + 31.0),
            (badge.x + 32.0, badge.y + 31.0),
            self.theme.text_primary,
        );

        texts.push(StyledTextDraw {
            rect: Rect { x: col_x, y: top_y + 56.0, w: col_w, h: 30.0 },
            text: "What would you like to build?".into(),
            rgb: self.theme.text_primary,
            centred: true,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Sans,
            size_px: 19.0,
            bold: true,
            italic: false,
            wrap: false,
            clip: Some(area),
        });

        // 2x2 pill-shaped starter chips matching Web `.starter-chip` (`max-width: 580px`, `border-radius: 999px`)
        let chip_col_w = col_w.min(580.0);
        let chip_col_x = area.x + (area.w - chip_col_w) * 0.5;
        let gap = 10.0;
        let card_w = (chip_col_w - gap) * 0.5;
        let card_h = 46.0;
        let grid_y = top_y + 102.0;
        let chip_accents = [self.theme.accent_blue, self.theme.accent_purple, self.theme.accent_cyan, self.theme.accent_green];
        for (i, spec) in STARTER_PROMPTS.iter().enumerate() {
            let row = i / 2;
            let col = i % 2;
            let cr = Rect {
                x: chip_col_x + col as f32 * (card_w + gap),
                y: grid_y + row as f32 * (card_h + gap),
                w: card_w,
                h: card_h,
            };
            if cr.y + cr.h > area.y + area.h {
                continue;
            }
            let hit = WsHit::StarterPrompt(i);
            let hov = is_hovered(&hit);
            let pill_r = card_h * 0.5;
            painter.fill_round_rect_rgba_pub(
                cr,
                pill_r,
                ThemeTokens::rgba(if hov { self.theme.bg_card_hover } else { self.theme.bg_card }, 255),
                Some(area),
            );
            painter.stroke_round_rect_rgba_pub(
                cr,
                pill_r,
                if hov { self.theme.border_hover } else { self.theme.border_card },
                Some(area),
            );
            let accent = chip_accents[i % chip_accents.len()];
            painter.fill_circle_aa_pub(cr.x + 20.0, cr.y + cr.h * 0.5, 4.0, ThemeTokens::rgba(accent, 230));
            texts.push(StyledTextDraw {
                rect: Rect { x: cr.x + 32.0, y: cr.y + 12.0, w: cr.w - 46.0, h: 22.0 },
                text: spec.title.into(),
                rgb: self.theme.text_primary,
                centred: false,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 13.0,
                bold: false,
                italic: false,
                wrap: false,
                clip: Some(area),
            });
            self.hits.push((cr, hit));
        }
    }

    fn paint_stream_canvas(
        &mut self,
        painter: &mut Painter,
        texts: &mut Vec<StyledTextDraw>,
        area: Rect,
        is_hovered: &impl Fn(&WsHit) -> bool,
        docked_perms: &[DockedPermission],
        docked_modes: &[DockedModeSwitch],
    ) {
        let col_w = (area.w - 36.0).min(L.stream_max_w).max(240.0);
        let col_x = area.x + (area.w - col_w) * 0.5;

        // First pass: measure laid-out card heights cleanly using cached cosmic-text!
        struct CardPlacement {
            idx: usize,
            y: f32,
            h: f32,
            md_blocks: Vec<MarkdownBlock>,
        }
        let mut cards: Vec<CardPlacement> = Vec::with_capacity(self.items.len());
        let mut total_h = 12.0f32;

        // Measure only snapshot items (avoid holding mutable borrow across item loop)
        for idx in 0..self.items.len() {
            let item = self.items[idx].clone();
            // A pending approval is painted in the dock above the composer
            // (paint_permission_dock), not as a transcript row: leaving it here
            // is what let a long turn scroll the ask - and its buttons - out of
            // sight while the agent was blocked on it. A decided one stays: it
            // is the transcript's record of what happened. Only the ids the
            // dock actually paints are skipped; any overflow stays here so no
            // request is ever unreachable.
            if let TranscriptItem::Permission { perm_id, decided: None, .. } = &item {
                if docked_perms.iter().any(|d| &d.perm_id == perm_id) {
                    continue;
                }
            }
            // Same rule for a mode-switch ask: the dock paints it while it is
            // pending; any overflow stays here so it is never unreachable.
            if let TranscriptItem::ModeSwitch { request_id, decided: None, .. } = &item {
                if docked_modes.iter().any(|d| &d.request_id == request_id) {
                    continue;
                }
            }
            let (card_h, md_blocks) = match &item {
                TranscriptItem::User { text, attachments, .. } => {
                    // A chip row is 22px, below the message text. An
                    // attachment-ONLY message (legal: the server allows empty
                    // content with attachments) therefore still gets a card with
                    // a real height, rather than a zero-height row that renders
                    // as nothing at all.
                    let th = painter.measure_wrapped_height_pub(text, col_w - 32.0, FontKind::Sans, 13.5, false, false);
                    let chip_h = if attachments.is_empty() { 0.0 } else { 22.0 * attachments.len().min(3) as f32 + 4.0 };
                    (th + 20.0 + chip_h, Vec::new())
                }
                TranscriptItem::SystemBanner { label, args, .. } => {
                    let s = if args.is_empty() { label.clone() } else { format!("{label} — {args}") };
                    let th = painter.measure_wrapped_height_pub(&s, col_w - 32.0, FontKind::Mono, 11.5, false, false);
                    (th + 14.0, Vec::new())
                }
                TranscriptItem::ActivityGroup {
                    reasoning,
                    tools,
                    routed_skill,
                    expanded,
                    ..
                } => {
                    let mut gh = 26.0;
                    if *expanded {
                        if !reasoning.trim().is_empty() {
                            let clip_r = compact_line(reasoning.trim(), 280);
                            gh += painter.measure_wrapped_height_pub(&clip_r, col_w - 32.0, FontKind::Sans, 12.0, false, true) + 6.0;
                        }
                        if let Some(skill) = routed_skill {
                            gh += painter.measure_wrapped_height_pub(skill, col_w - 32.0, FontKind::Sans, 12.0, false, true) + 6.0;
                        }
                        for t in tools {
                            gh += 24.0;
                            if t.expanded && !t.output_preview.trim().is_empty() {
                                gh += painter.measure_wrapped_height_pub(&t.output_preview, col_w - 44.0, FontKind::Mono, 12.0, false, false) + 24.0;
                            }
                        }
                        gh += 4.0;
                    }
                    (gh, Vec::new())
                }
                TranscriptItem::Assistant { text, .. } => {
                    let blocks = parse_markdown_blocks(text);
                    let mut ah = 4.0f32;
                    for b in &blocks {
                        match b {
                            MarkdownBlock::Heading { level, text } => {
                                let sz = if *level == 1 { 17.5 } else if *level == 2 { 15.5 } else { 14.0 };
                                ah += painter.measure_wrapped_height_pub(text, col_w - 8.0, FontKind::Sans, sz, true, false) + 8.0;
                            }
                            MarkdownBlock::Bullet { text } => {
                                ah += painter.measure_wrapped_height_pub(text, col_w - 28.0, FontKind::Sans, 13.5, false, false) + 6.0;
                            }
                            MarkdownBlock::CodeBlock { lines, .. } => {
                                let ch = (lines.len().max(1) as f32) * 18.0 + 36.0;
                                ah += ch + 8.0;
                            }
                            MarkdownBlock::Paragraph { text } => {
                                ah += painter.measure_wrapped_height_pub(text, col_w - 8.0, FontKind::Sans, 13.5, false, false) + 8.0;
                            }
                            MarkdownBlock::Rule => ah += 12.0,
                        }
                    }
                    (ah, blocks)
                }
                TranscriptItem::Permission { args, args_expanded, .. } => {
                    let args_h = permission_args_block_height(painter, args, *args_expanded, col_w - 44.0);
                    (PERM_ROW_H + args_h, Vec::new())
                }
                TranscriptItem::ModeSwitch { .. } => (PERM_ROW_H, Vec::new()),
                TranscriptItem::Notice { text, .. } => {
                    let th = painter.measure_wrapped_height_pub(text, col_w - 28.0, FontKind::Sans, 12.5, false, false);
                    (th + 16.0, Vec::new())
                }
            };
            cards.push(CardPlacement {
                idx,
                y: total_h,
                h: card_h,
                md_blocks,
            });
            total_h += card_h + 12.0;
        }

        let max_scroll = (total_h - area.h).max(0.0).ceil() as usize;
        self.last_max_stream_scroll = max_scroll;
        if self.auto_follow {
            self.stream_scroll = max_scroll;
        } else if self.stream_scroll > max_scroll {
            self.stream_scroll = max_scroll;
        }
        let scroll_y = self.stream_scroll as f32;

        // Second pass: paint only cards intersecting `area`!
        for card in cards {
            let cy = area.y + card.y - scroll_y;
            if cy + card.h < area.y || cy > area.y + area.h {
                continue;
            }
            let item = &self.items[card.idx];
            let card_r = Rect { x: col_x, y: cy, w: col_w, h: card.h };
            match item {
                TranscriptItem::User { text, attachments, .. } => {
                    // Right-aligned user bubble matching Web `.user-message` (`max-width: 82%`, `#191b25`)
                    let max_bw = (col_w * 0.82).max(180.0);
                    let est_w = (text.chars().count() as f32 * 7.8 + 38.0).clamp(110.0, max_bw);
                    let bubble_r = Rect {
                        x: card_r.x + col_w - est_w,
                        y: card_r.y,
                        w: est_w,
                        h: card.h,
                    };
                    painter.fill_round_rect_rgba_pub(bubble_r, L.radius_lg, ThemeTokens::rgba(self.theme.bg_elevated, 255), Some(area));
                    painter.stroke_round_rect_rgba_pub(bubble_r, L.radius_lg, self.theme.border_card, Some(area));
                    texts.push(StyledTextDraw {
                        rect: Rect { x: bubble_r.x + 16.0, y: bubble_r.y + 10.0, w: bubble_r.w - 32.0, h: card.h - 16.0 },
                        text: text.clone(),
                        rgb: self.theme.text_primary,
                        centred: false,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 13.5,
                        bold: false,
                        italic: false,
                        wrap: true,
                        clip: Some(area),
                    });
                    // Attachment chips, below the message text. No thumbnail:
                    // `Painter`'s entire public surface is rects, rounded rects,
                    // circles, triangles, lines, a glow and four hand-drawn vector
                    // icons (src/tray.rs:6466-6939) - there is no blit, so an image
                    // cannot be drawn. A chip is therefore name + size, which is
                    // what answers "what did I attach" without seeing the pixels.
                    let mut cy2 = bubble_r.y + 10.0;
                    let text_h = painter.measure_wrapped_height_pub(
                        text,
                        bubble_r.w - 32.0,
                        FontKind::Sans,
                        13.5,
                        false,
                        false,
                    );
                    cy2 += text_h + 6.0;
                    for chip in attachments.iter().take(3) {
                        let label = format!("{}  ({})", chip.name, Self::format_bytes(chip.size_bytes));
                        let chip_r = Rect {
                            x: bubble_r.x + 14.0,
                            y: cy2,
                            w: bubble_r.w - 28.0,
                            h: 18.0,
                        };
                        painter.fill_round_rect_rgba_pub(
                            chip_r,
                            4.0,
                            ThemeTokens::rgba(self.theme.accent_blue, 26),
                            None,
                        );
                        texts.push(StyledTextDraw {
                            rect: Rect { x: chip_r.x + 6.0, y: cy2 + 3.0, w: chip_r.w - 12.0, h: 14.0 },
                            text: compact_line(&label, (chip_r.w / 6.2) as usize),
                            // `text_secondary`, not a lighter accent: `ThemeTokens` has no
                            // `accent_blue_300` - that is a CSS-only custom property,
                            // and reaching for it here was me inventing a field that
                            // does not exist. The chip's fill is already the accent at
                            // 26/255, so the ink only has to be readable.
                            rgb: self.theme.text_secondary,
                            centred: false,
                            left_pad: 0.0,
                            caret_chars: None,
                            font: FontKind::Mono,
                            size_px: 10.5,
                            bold: false,
                            italic: false,
                            wrap: false,
                            clip: Some(chip_r),
                        });
                        cy2 += 22.0;
                    }
                    if attachments.len() > 3 {
                        texts.push(StyledTextDraw {
                            rect: Rect { x: bubble_r.x + 14.0, y: cy2, w: bubble_r.w - 28.0, h: 14.0 },
                            text: format!("+{} more attached", attachments.len() - 3),
                            rgb: self.theme.text_dim,
                            centred: false,
                            left_pad: 0.0,
                            caret_chars: None,
                            font: FontKind::Sans,
                            size_px: 10.0,
                            bold: false,
                            italic: false,
                            wrap: false,
                            clip: Some(bubble_r),
                        });
                    }
                }
                TranscriptItem::SystemBanner { label, args, .. } => {
                    painter.fill_round_rect_rgba_pub(card_r, L.radius_sm, ThemeTokens::rgba(self.theme.accent_blue, 24), Some(area));
                    painter.stroke_round_rect_rgba_pub(card_r, L.radius_sm, ThemeTokens::rgba(self.theme.accent_blue, 70), Some(area));
                    let s = if args.is_empty() { label.clone() } else { format!("{label} — {args}") };
                    texts.push(StyledTextDraw {
                        rect: Rect { x: card_r.x + 12.0, y: card_r.y + 6.0, w: card_r.w - 24.0, h: card.h - 8.0 },
                        text: s,
                        rgb: self.theme.accent_blue,
                        centred: false,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Mono,
                        size_px: 11.5,
                        bold: true,
                        italic: false,
                        wrap: true,
                        clip: Some(area),
                    });
                }
                TranscriptItem::ActivityGroup {
                    reasoning,
                    tools,
                    routed_skill,
                    running,
                    expanded,
                    ..
                } => {
                    // Images 3 & 4 style: zero thick nested boxes — borderless disclosure row + thin left hairline rail
                    let hit = WsHit::ActivityGroup(card.idx);
                    let hov = is_hovered(&hit);
                    let summary =
                        format_activity_summary(*running, reasoning, routed_skill.as_deref(), tools, *expanded);
                    let total_ms: u64 = tools.iter().map(|t| t.duration_ms).sum();
                    let time_str = if *running {
                        "live".to_string()
                    } else if total_ms >= 1000 {
                        format!("{:.1}s", total_ms as f64 / 1000.0)
                    } else if total_ms > 0 {
                        format!("{total_ms}ms")
                    } else {
                        String::new()
                    };
                    let hdr = Rect { x: card_r.x, y: card_r.y, w: card_r.w, h: 24.0 };
                    let meta_str = if time_str.is_empty() {
                        if *expanded { "v".to_string() } else { ">".to_string() }
                    } else {
                        format!("{time_str}  {}", if *expanded { "v" } else { ">" })
                    };
                    let meta_w = (meta_str.len() as f32 * 6.8 + 12.0).max(28.0);
                    let lbl_rgb = if *running || hov {
                        self.theme.text_primary
                    } else {
                        self.theme.text_muted
                    };
                    texts.push(StyledTextDraw {
                        rect: Rect { x: card_r.x + 2.0, y: card_r.y + 3.0, w: card_r.w - meta_w - 8.0, h: 20.0 },
                        text: compact_line(&summary, ((card_r.w - meta_w - 12.0) / 7.0).max(16.0) as usize),
                        rgb: lbl_rgb,
                        centred: false,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 12.5,
                        bold: *expanded || *running,
                        italic: false,
                        wrap: false,
                        clip: Some(area),
                    });
                    texts.push(StyledTextDraw {
                        rect: Rect { x: card_r.x + card_r.w - meta_w, y: card_r.y + 3.0, w: meta_w, h: 20.0 },
                        text: meta_str,
                        rgb: self.theme.text_dim,
                        centred: false,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 12.0,
                        bold: false,
                        italic: false,
                        wrap: false,
                        clip: Some(area),
                    });
                    self.hits.push((hdr, hit));

                    if *expanded {
                        let rail_top = card_r.y + 28.0;
                        let rail_h = (card.h - 30.0).max(8.0);
                        // A guide rail inside a card is the card's own hairline,
                        // not a grey the palette cannot reach.
                        paint_hairline(
                            painter,
                            Rect {
                                x: card_r.x + 6.0,
                                y: rail_top.max(area.y),
                                w: 1.0,
                                h: (rail_top + rail_h).min(area.y + area.h) - rail_top.max(area.y),
                            },
                            self.theme.border_card,
                        );
                        let mut iy = rail_top;
                        if !reasoning.trim().is_empty() {
                            let clip_r = compact_line(reasoning.trim(), 280);
                            let rh = painter.measure_wrapped_height_pub(&clip_r, col_w - 32.0, FontKind::Sans, 12.0, false, true);
                            texts.push(StyledTextDraw {
                                rect: Rect { x: card_r.x + 20.0, y: iy, w: col_w - 32.0, h: rh + 2.0 },
                                text: clip_r,
                                rgb: self.theme.text_muted,
                                centred: false,
                                left_pad: 0.0,
                                caret_chars: None,
                                font: FontKind::Sans,
                                size_px: 12.0,
                                bold: false,
                                italic: true,
                                wrap: true,
                                clip: Some(area),
                            });
                            iy += rh + 6.0;
                        }
                        if let Some(skill) = routed_skill {
                            let sh = painter.measure_wrapped_height_pub(skill, col_w - 32.0, FontKind::Sans, 12.0, false, true);
                            texts.push(StyledTextDraw {
                                rect: Rect { x: card_r.x + 20.0, y: iy, w: col_w - 32.0, h: sh + 2.0 },
                                text: skill.clone(),
                                rgb: self.theme.text_muted,
                                centred: false,
                                left_pad: 0.0,
                                caret_chars: None,
                                font: FontKind::Sans,
                                size_px: 12.0,
                                bold: false,
                                italic: true,
                                wrap: true,
                                clip: Some(area),
                            });
                            iy += sh + 6.0;
                        }
                        for (tidx, t) in tools.iter().enumerate() {
                            let tr = Rect { x: card_r.x + 20.0, y: iy, w: card_r.w - 22.0, h: 22.0 };
                            let thit = WsHit::ToolRow { item_idx: card.idx, tool_idx: tidx };
                            let icon = match t.success {
                                Some(true) => "OK",
                                Some(false) => "ERR",
                                None => "...",
                            };
                            let icon_c = match t.success {
                                Some(true) => self.theme.accent_green,
                                Some(false) => self.theme.accent_red,
                                None => self.theme.accent_amber,
                            };
                            let line = if t.arg_summary.is_empty() {
                                format!("{}  {}", t.tool, if t.expanded { "v" } else { ">" })
                            } else {
                                format!("{}  {}  {}", t.tool, t.arg_summary, if t.expanded { "v" } else { ">" })
                            };
                            texts.push(StyledTextDraw {
                                rect: Rect { x: tr.x, y: tr.y + 2.0, w: tr.w - 68.0, h: 18.0 },
                                text: compact_line(&line, 68),
                                rgb: if is_hovered(&thit) { self.theme.text_primary } else { self.theme.text_secondary },
                                centred: false,
                                left_pad: 0.0,
                                caret_chars: None,
                                font: FontKind::Sans,
                                size_px: 12.0,
                                bold: true,
                                italic: false,
                                wrap: false,
                                clip: Some(area),
                            });
                            texts.push(StyledTextDraw {
                                rect: Rect { x: tr.x + tr.w - 64.0, y: tr.y + 2.0, w: 60.0, h: 18.0 },
                                text: format!("{icon} {}ms", t.duration_ms),
                                rgb: icon_c,
                                centred: false,
                                left_pad: 0.0,
                                caret_chars: None,
                                font: FontKind::Mono,
                                size_px: 10.5,
                                bold: false,
                                italic: false,
                                wrap: false,
                                clip: Some(area),
                            });
                            self.hits.push((tr, thit));
                            iy += 24.0;
                            if t.expanded && !t.output_preview.trim().is_empty() {
                                let oh = painter.measure_wrapped_height_pub(&t.output_preview, col_w - 44.0, FontKind::Mono, 12.0, false, false);
                                let or = Rect { x: card_r.x + 22.0, y: iy, w: card_r.w - 26.0, h: oh + 18.0 };
                                painter.fill_round_rect_rgba_pub(or, 8.0, ThemeTokens::rgba(self.theme.bg_inspector, 255), Some(area));
                                painter.stroke_round_rect_rgba_pub(or, 8.0, self.theme.border_subtle, Some(area));
                                texts.push(StyledTextDraw {
                                    rect: Rect { x: or.x + 10.0, y: or.y + 8.0, w: or.w - 20.0, h: oh + 6.0 },
                                    text: t.output_preview.clone(),
                                    rgb: self.theme.text_secondary,
                                    centred: false,
                                    left_pad: 0.0,
                                    caret_chars: None,
                                    font: FontKind::Mono,
                                    size_px: 12.0,
                                    bold: false,
                                    italic: false,
                                    wrap: true,
                                    clip: Some(area),
                                });
                                iy += oh + 24.0;
                            }
                        }
                    }
                }
                TranscriptItem::Assistant { .. } => {
                    let mut ay = card_r.y;
                    for b in card.md_blocks {
                        match b {
                            MarkdownBlock::Heading { level, text } => {
                                let sz = if level == 1 { 17.5 } else if level == 2 { 15.5 } else { 14.0 };
                                let bh = painter.measure_wrapped_height_pub(&text, col_w - 8.0, FontKind::Sans, sz, true, false);
                                texts.push(StyledTextDraw {
                                    rect: Rect { x: col_x + 4.0, y: ay, w: col_w - 8.0, h: bh + 2.0 },
                                    text,
                                    rgb: self.theme.text_primary,
                                    centred: false,
                                    left_pad: 0.0,
                                    caret_chars: None,
                                    font: FontKind::Sans,
                                    size_px: sz,
                                    bold: true,
                                    italic: false,
                                    wrap: true,
                                    clip: Some(area),
                                });
                                ay += bh + 8.0;
                            }
                            MarkdownBlock::Bullet { text } => {
                                let bh = painter.measure_wrapped_height_pub(&text, col_w - 28.0, FontKind::Sans, 13.5, false, false);
                                texts.push(StyledTextDraw {
                                    rect: Rect { x: col_x + 10.0, y: ay, w: 12.0, h: 20.0 },
                                    text: "•".into(),
                                    rgb: self.theme.accent_blue,
                                    centred: false,
                                    left_pad: 0.0,
                                    caret_chars: None,
                                    font: FontKind::Sans,
                                    size_px: 14.0,
                                    bold: true,
                                    italic: false,
                                    wrap: false,
                                    clip: Some(area),
                                });
                                texts.push(StyledTextDraw {
                                    rect: Rect { x: col_x + 24.0, y: ay, w: col_w - 28.0, h: bh + 2.0 },
                                    text,
                                    rgb: self.theme.text_primary,
                                    centred: false,
                                    left_pad: 0.0,
                                    caret_chars: None,
                                    font: FontKind::Sans,
                                    size_px: 13.5,
                                    bold: false,
                                    italic: false,
                                    wrap: true,
                                    clip: Some(area),
                                });
                                ay += bh + 6.0;
                            }
                            MarkdownBlock::CodeBlock { lang, lines } => {
                                let ch = (lines.len().max(1) as f32) * 18.0 + 36.0;
                                let cr = Rect { x: col_x + 4.0, y: ay, w: col_w - 8.0, h: ch };
                                painter.fill_round_rect_rgba_pub(cr, L.radius_md, ThemeTokens::rgba(self.theme.bg_nav, 255), Some(area));
                                painter.stroke_round_rect_rgba_pub(cr, L.radius_md, self.theme.border_card, Some(area));
                                painter.fill_round_rect_rgba_pub(
                                    Rect { x: cr.x, y: cr.y, w: cr.w, h: 24.0 },
                                    L.radius_md,
                                    ThemeTokens::rgba(self.theme.bg_card, 255),
                                    Some(area),
                                );
                                texts.push(StyledTextDraw {
                                    rect: Rect { x: cr.x + 12.0, y: cr.y + 4.0, w: 140.0, h: 16.0 },
                                    text: if lang.is_empty() { "code".into() } else { lang },
                                    rgb: self.theme.accent_cyan,
                                    centred: false,
                                    left_pad: 0.0,
                                    caret_chars: None,
                                    font: FontKind::Mono,
                                    size_px: 10.5,
                                    bold: true,
                                    italic: false,
                                    wrap: false,
                                    clip: Some(area),
                                });
                                for (li, code_line) in lines.iter().enumerate() {
                                    texts.push(StyledTextDraw {
                                        rect: Rect { x: cr.x + 12.0, y: cr.y + 28.0 + li as f32 * 18.0, w: cr.w - 24.0, h: 18.0 },
                                        text: code_line.clone(),
                                        rgb: self.theme.text_primary,
                                        centred: false,
                                        left_pad: 0.0,
                                        caret_chars: None,
                                        font: FontKind::Mono,
                                        size_px: 12.0,
                                        bold: false,
                                        italic: false,
                                        wrap: false,
                                        clip: Some(area),
                                    });
                                }
                                ay += ch + 8.0;
                            }
                            MarkdownBlock::Paragraph { text } => {
                                let bh = painter.measure_wrapped_height_pub(&text, col_w - 8.0, FontKind::Sans, 13.5, false, false);
                                texts.push(StyledTextDraw {
                                    rect: Rect { x: col_x + 4.0, y: ay, w: col_w - 8.0, h: bh + 2.0 },
                                    text,
                                    rgb: self.theme.text_primary,
                                    centred: false,
                                    left_pad: 0.0,
                                    caret_chars: None,
                                    font: FontKind::Sans,
                                    size_px: 13.5,
                                    bold: false,
                                    italic: false,
                                    wrap: true,
                                    clip: Some(area),
                                });
                                ay += bh + 8.0;
                            }
                            MarkdownBlock::Rule => {
                                if ay + 6.0 >= area.y && ay + 6.0 <= area.y + area.h {
                                    // A rule through prose is the card hairline,
                                    // as it is on the web.
                                    paint_hairline(
                                        painter,
                                        Rect { x: col_x + 4.0, y: ay + 5.0, w: col_w - 8.0, h: 1.0 },
                                        self.theme.border_card,
                                    );
                                }
                                ay += 12.0;
                            }
                        }
                    }
                }
                TranscriptItem::Permission {
                    perm_id,
                    action,
                    args,
                    args_expanded,
                    args_scroll,
                    decided,
                    always_allow,
                    reason,
                    ..
                } => {
                    painter.fill_round_rect_rgba_pub(card_r, L.radius_md, ThemeTokens::rgba(self.theme.accent_amber, 24), Some(area));
                    painter.stroke_round_rect_rgba_pub(card_r, L.radius_md, ThemeTokens::rgba(self.theme.accent_amber, 160), Some(area));
                    // Shield glyph, same two primitives as the dock's.
                    let sx = card_r.x + 14.0;
                    let sy = card_r.y + 12.0;
                    painter.fill_round_rect_rgba_pub(
                        Rect { x: sx, y: sy, w: 10.0, h: 8.0 },
                        3.0,
                        ThemeTokens::rgba(self.theme.accent_amber, 255),
                        Some(area),
                    );
                    painter.fill_triangle_aa_pub(
                        (sx, sy + 5.0),
                        (sx + 10.0, sy + 5.0),
                        (sx + 5.0, sy + 12.0),
                        self.theme.accent_amber,
                    );
                    // One row: the ask, the payload chevron and the decisions.
                    let (d_r, a_r, aa_r, toggle_r) = permission_row_rects(card_r);
                    let text_x = card_r.x + 30.0;
                    let text_right = if args.trim().is_empty() { d_r.x } else { toggle_r.x } - 6.0;
                    texts.push(StyledTextDraw {
                        rect: Rect { x: text_x, y: card_r.y + 9.0, w: (text_right - text_x).max(24.0), h: 16.0 },
                        text: format!("Agent request {action}"),
                        rgb: self.theme.text_primary,
                        centred: false,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 13.0,
                        bold: true,
                        italic: false,
                        wrap: false,
                        clip: Some(area),
                    });
                    if !args.trim().is_empty() {
                        paint_permission_args_toggle(
                            texts,
                            &mut self.hits,
                            &self.theme,
                            perm_id,
                            *args_expanded,
                            toggle_r,
                        );
                    }
                    if let Some(ans) = decided {
                        texts.push(StyledTextDraw {
                            rect: Rect {
                                x: d_r.x,
                                y: d_r.y + 3.0,
                                w: (card_r.x + card_r.w - 8.0 - d_r.x).max(60.0),
                                h: 18.0,
                            },
                            text: permission_verdict(*decided, *always_allow, reason.as_deref()).into(),
                            rgb: if *ans { self.theme.accent_green } else { self.theme.accent_red },
                            centred: false,
                            left_pad: 0.0,
                            caret_chars: None,
                            font: FontKind::Sans,
                            size_px: 12.0,
                            bold: true,
                            italic: false,
                            wrap: false,
                            clip: Some(area),
                        });
                    } else {
                        for (r, lbl, c, hit) in [
                            (d_r, "Deny", self.theme.accent_red, WsHit::PermDeny(perm_id.clone())),
                            (a_r, "Approve", self.theme.accent_green, WsHit::PermApprove { perm_id: perm_id.clone(), always: false }),
                            (aa_r, "Always allow", self.theme.accent_blue, WsHit::PermApprove { perm_id: perm_id.clone(), always: true }),
                        ] {
                            painter.fill_round_rect_rgba_pub(r, 6.0, ThemeTokens::rgba(c, 38), Some(area));
                            painter.stroke_round_rect_rgba_pub(r, 6.0, ThemeTokens::rgba(c, 150), Some(area));
                            texts.push(StyledTextDraw {
                                rect: r,
                                text: lbl.into(),
                                rgb: c,
                                centred: true,
                                left_pad: 0.0,
                                caret_chars: None,
                                font: FontKind::Sans,
                                size_px: 11.5,
                                bold: true,
                                italic: false,
                                wrap: false,
                                clip: Some(area),
                            });
                            self.hits.push((r, hit));
                        }
                    }
                    Self::paint_permission_args_box(
                        painter,
                        texts,
                        &mut self.perm_args_view,
                        &self.theme,
                        perm_id,
                        args,
                        *args_expanded,
                        *args_scroll,
                        card_r.x + 30.0,
                        card_r.y + PERM_ROW_H + 6.0,
                        card_r.w - 44.0,
                        f32::INFINITY,
                    );
                }
                TranscriptItem::ModeSwitch {
                    request_id,
                    target_mode,
                    reason,
                    decided,
                    applied_mode,
                } => {
                    let target = if target_mode.eq_ignore_ascii_case("modify") { "Modify" } else { "Normal" };
                    if let Some(approved) = decided {
                        // Decided: one compact line, no buttons. This is what a
                        // replay shows too - a request that is over is never live.
                        let c = if *approved { self.theme.accent_green } else { self.theme.accent_red };
                        let label = if *approved {
                            let applied = if applied_mode.is_empty() {
                                target
                            } else if applied_mode.eq_ignore_ascii_case("modify") {
                                "Modify"
                            } else {
                                "Normal"
                            };
                            format!("Mode switch approved - {applied}")
                        } else {
                            "Mode switch denied".to_string()
                        };
                        texts.push(StyledTextDraw {
                            rect: Rect { x: card_r.x + 8.0, y: card_r.y + 6.0, w: card_r.w - 16.0, h: 18.0 },
                            text: label,
                            rgb: c,
                            centred: false,
                            left_pad: 0.0,
                            caret_chars: None,
                            font: FontKind::Sans,
                            size_px: 12.0,
                            bold: true,
                            italic: false,
                            wrap: false,
                            clip: Some(area),
                        });
                    } else {
                        painter.fill_round_rect_rgba_pub(card_r, L.radius_md, ThemeTokens::rgba(self.theme.accent_amber, 20), Some(area));
                        painter.stroke_round_rect_rgba_pub(card_r, L.radius_md, ThemeTokens::rgba(self.theme.accent_amber, 130), Some(area));
                        let (d_r, a_r) = mode_switch_row_rects(card_r);
                        let reason = reason.trim();
                        let ask = if reason.is_empty() {
                            format!("Agent request mode switch -> {target}")
                        } else {
                            format!("Agent request mode switch -> {target} · {reason}")
                        };
                        texts.push(StyledTextDraw {
                            rect: Rect { x: card_r.x + 10.0, y: card_r.y + 9.0, w: (d_r.x - 6.0 - (card_r.x + 10.0)).max(24.0), h: 16.0 },
                            text: ask,
                            rgb: self.theme.text_primary,
                            centred: false,
                            left_pad: 0.0,
                            caret_chars: None,
                            font: FontKind::Sans,
                            size_px: 12.0,
                            bold: true,
                            italic: false,
                            wrap: false,
                            clip: Some(area),
                        });
                        for (r, lbl, c, hit) in [
                            (d_r, "Deny", self.theme.accent_red, WsHit::ModeSwitchDeny(request_id.clone())),
                            (a_r, "Approve", self.theme.accent_green, WsHit::ModeSwitchApprove(request_id.clone())),
                        ] {
                            painter.fill_round_rect_rgba_pub(r, 6.0, ThemeTokens::rgba(c, 38), Some(area));
                            painter.stroke_round_rect_rgba_pub(r, 6.0, ThemeTokens::rgba(c, 150), Some(area));
                            texts.push(StyledTextDraw {
                                rect: r,
                                text: lbl.into(),
                                rgb: c,
                                centred: true,
                                left_pad: 0.0,
                                caret_chars: None,
                                font: FontKind::Sans,
                                size_px: 11.5,
                                bold: true,
                                italic: false,
                                wrap: false,
                                clip: Some(area),
                            });
                            self.hits.push((r, hit));
                        }
                    }
                }
                TranscriptItem::Notice { is_error, text } => {
                    let c = if *is_error { self.theme.accent_red } else { self.theme.accent_amber };
                    painter.fill_round_rect_rgba_pub(card_r, 8.0, ThemeTokens::rgba(c, 22), Some(area));
                    painter.stroke_round_rect_rgba_pub(card_r, 8.0, ThemeTokens::rgba(c, 90), Some(area));
                    texts.push(StyledTextDraw {
                        rect: Rect { x: card_r.x + 12.0, y: card_r.y + 7.0, w: card_r.w - 24.0, h: card.h - 10.0 },
                        text: text.clone(),
                        rgb: c,
                        centred: false,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 12.5,
                        bold: false,
                        italic: false,
                        wrap: true,
                        clip: Some(area),
                    });
                }
            }
        }

        // Floating pill scrollbar + "Latest" jump button when scrolled up
        if max_scroll > 0 {
            let track_h = area.h - 12.0;
            let thumb_h = (area.h / total_h * track_h).clamp(28.0, track_h);
            let frac = self.stream_scroll as f32 / max_scroll as f32;
            let thumb_y = area.y + 6.0 + frac * (track_h - thumb_h);
            painter.fill_round_rect_rgba_pub(
                Rect { x: area.x + area.w - 8.0, y: thumb_y, w: 5.0, h: thumb_h },
                3.0,
                ThemeTokens::rgba(self.theme.text_muted, 70),
                Some(area),
            );
            if !self.auto_follow && self.stream_scroll + 24 < max_scroll {
                let jump = Rect { x: col_x + col_w * 0.5 - 42.0, y: area.y + area.h - 34.0, w: 84.0, h: 26.0 };
                painter.fill_round_rect_rgba_pub(jump, 13.0, ThemeTokens::rgba(self.theme.bg_elevated, 245), Some(area));
                painter.stroke_round_rect_rgba_pub(jump, 13.0, self.theme.border_hover, Some(area));
                texts.push(StyledTextDraw {
                    rect: jump,
                    text: "v Latest".into(),
                    rgb: self.theme.text_primary,
                    centred: true,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 11.5,
                    bold: true,
                    italic: false,
                    wrap: false,
                    clip: Some(area),
                });
                self.hits.push((jump, WsHit::JumpLatest));
            }
        }
    }

    /// The one progress line the composer shows while something is in flight.
    ///
    /// One line, in priority order: the tool being written, a model retry, a
    /// memory fold, then the post-answer swarm guard. They are mutually
    /// exclusive in practice, and a second line would eat the input's height
    /// for a state the operator can only act on one of. `None` is the normal
    /// state and draws nothing.
    fn progress_line(&self) -> Option<String> {
        if let Some(tool) = &self.writing_tool {
            return Some(format!("Writing {tool}..."));
        }
        if let Some((attempt, max, delay_ms, reason)) = &self.model_retry {
            return Some(format!(
                "Model retry {attempt}/{max} in {:.1}s · {}",
                *delay_ms as f64 / 1000.0,
                compact_line(reason, 56)
            ));
        }
        if let Some(tokens) = self.compaction_tokens {
            return Some(format!(
                "Compacting context… ~{} tokens",
                Self::format_token_count(tokens)
            ));
        }
        if let Some((active, finished, elapsed)) = self.swarm_wait {
            return Some(format!(
                "Waiting for swarm workers · {active} running · {finished} finished · {elapsed}s"
            ));
        }
        None
    }

    /// Workers spawned and not yet completed, from the events this window saw.
    ///
    /// The Running pill and the inspector's activity dot both read this, so the
    /// count an operator sees is the same number in both places. A finished
    /// worker has `success: Some(_)` - both `SubagentCompleted` arms set it -
    /// so "no verdict yet" is exactly "still running" as far as this window
    /// knows.
    fn running_subagent_count(&self) -> usize {
        self.subagents.iter().filter(|s| s.success.is_none()).count()
    }

    fn compute_composer_height(&self, center_w: f32) -> f32 {
        let dock_w = (center_w - 32.0).min(L.composer_max_w).max(240.0);
        let cols = ((dock_w - 32.0) / 7.5).max(16.0) as usize;
        let lines = wrap_text(&self.composer, cols).len().clamp(1, 5);
        let slash_h = if self.composer.trim_start().starts_with('/') { 26.0 } else { 0.0 };
        let attach_h = if self.staged_attachments.is_empty() { 0.0 } else { 34.0 };
        // The progress row is a real row in the dock, so the height has to
        // reserve it or the line would sit on top of the input.
        let progress_h = if self.progress_line().is_some() { 20.0 } else { 0.0 };
        56.0 + (lines as f32) * 20.0 + slash_h + attach_h + progress_h
    }

    /// The pending mode switch the dock will paint this frame (at most one:
    /// the server refuses a second request per session).
    fn docked_mode_switches(&self) -> Vec<DockedModeSwitch> {
        let mut out = Vec::new();
        for item in self.items.iter().rev() {
            if let TranscriptItem::ModeSwitch {
                request_id,
                target_mode,
                reason,
                decided: None,
                ..
            } = item
            {
                out.push(DockedModeSwitch {
                    request_id: request_id.clone(),
                    target_mode: target_mode.clone(),
                    reason: reason.clone(),
                });
                break;
            }
        }
        out
    }

    /// The pending approvals the dock will paint this frame, newest first: up
    /// to two, or one when the viewport cannot hold two above the composer.
    /// The stream skips exactly these ids and keeps any overflow, so an ask is
    /// never unreachable just because the dock is full.
    fn docked_permissions(&self, composer_y: f32) -> Vec<DockedPermission> {
        let mut out = Vec::new();
        // The count row and padding are always spent; each card then claims
        // its one-row height. An expanded payload is capped while painting, so
        // this floor is what decides how many asks fit.
        let mut used = PERM_DOCK_HEAD_H + 12.0;
        for item in self.items.iter().rev() {
            let TranscriptItem::Permission {
                perm_id,
                action,
                args,
                args_expanded,
                args_scroll,
                decided: None,
                ..
            } = item
            else {
                continue;
            };
            let card_h = PERM_ROW_H;
            if !out.is_empty() && used + card_h + 6.0 > composer_y - 6.0 {
                break;
            }
            used += card_h + 6.0;
            out.push(DockedPermission {
                perm_id: perm_id.clone(),
                action: action.clone(),
                args: args.clone(),
                expanded: *args_expanded,
                scroll: *args_scroll,
            });
            if out.len() == 2 {
                break;
            }
        }
        out
    }

    /// The open payload under the ask row: wrapped, clipped, wheel-scrollable
    /// mono text. Returns the height it used (0 when closed or empty).
    ///
    /// An associated function over the fields it writes rather than a method:
    /// the transcript paints from a borrow of its item, and `&mut self` there
    /// would conflict with the item it is drawing.
    ///
    /// This is the only surface that holds the payload at decision time:
    /// PermissionRequested is emitted before ToolCallStarted, so the tool card
    /// that will eventually carry the call does not exist yet.
    #[allow(clippy::too_many_arguments)]
    fn paint_permission_args_box(
        painter: &mut Painter,
        texts: &mut Vec<StyledTextDraw>,
        args_view: &mut Option<(String, Rect, f32)>,
        theme: &Theme,
        perm_id: &str,
        args: &str,
        expanded: bool,
        scroll: usize,
        x: f32,
        y: f32,
        width: f32,
        box_cap: f32,
    ) -> f32 {
        if !expanded || args.trim().is_empty() {
            return 0.0;
        }
        let box_h = permission_args_box_height(painter, args, width).min(box_cap);
        if box_h <= 0.0 {
            // No room above the composer: the box does not paint (an empty
            // scroll region would only swallow the wheel).
            return 0.0;
        }
        let box_r = Rect { x, y, w: width, h: box_h };
        painter.fill_round_rect_rgba_pub(
            box_r,
            L.radius_sm,
            ThemeTokens::rgba(theme.bg_input, 255),
            None,
        );
        painter.stroke_round_rect_rgba_pub(box_r, L.radius_sm, theme.border_subtle, None);
        let inner_w = (box_r.w - 16.0).max(60.0);
        let total_h =
            painter.measure_wrapped_height_pub(args, inner_w, FontKind::Mono, 10.5, false, false);
        let max_scroll = ((total_h - box_r.h).max(0.0) / PERM_ARGS_LINE_H).ceil() as usize;
        let scroll = scroll.min(max_scroll);
        texts.push(StyledTextDraw {
            rect: Rect {
                x: box_r.x + 8.0,
                y: box_r.y + 4.0 - scroll as f32 * PERM_ARGS_LINE_H,
                w: inner_w,
                h: total_h.max(box_r.h),
            },
            text: args.to_string(),
            rgb: theme.text_secondary,
            centred: false,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Mono,
            size_px: 10.5,
            bold: false,
            italic: false,
            wrap: true,
            clip: Some(box_r),
        });
        *args_view = Some((perm_id.to_string(), box_r, total_h));
        box_h
    }

    /// Pending approvals, docked directly above the composer.
    ///
    /// The ask used to be one more card in the transcript: while the agent was
    /// BLOCKED on it, a long turn's output could scroll it out of view and the
    /// buttons that unblock the run had to be hunted for. The dock keeps the
    /// request where the operator is already looking - the same place the
    /// queued tray grows from - newest first, with a count, and each card
    /// carries its own three decisions. Returns the y the stack grew from so
    /// the queue tray can sit above it (the composer's own y when there is
    /// nothing pending).
    fn paint_permission_dock(
        &mut self,
        painter: &mut Painter,
        texts: &mut Vec<StyledTextDraw>,
        shell_x: f32,
        center_w: f32,
        composer_y: f32,
        pending: &[DockedPermission],
        modes: &[DockedModeSwitch],
        is_hovered: &impl Fn(&WsHit) -> bool,
    ) -> f32 {
        if pending.is_empty() && modes.is_empty() {
            return composer_y;
        }
        let dock_w = (center_w - 32.0).min(L.composer_max_w).max(240.0);
        let dock_x = shell_x + (center_w - dock_w) * 0.5;
        let header_h = PERM_DOCK_HEAD_H;
        let args_w = (dock_w - 12.0) - 31.0;
        // Each card is its one ask row plus whatever its payload box adds; the
        // dock grows upward from the composer, so its own height must be the
        // sum or the top card would overlap the one above it.
        let wanted_box_hs: Vec<f32> = pending
            .iter()
            .map(|p| {
                if p.expanded {
                    permission_args_box_height(painter, &p.args, args_w)
                } else {
                    0.0
                }
            })
            .collect();
        let shown = pending.len() + modes.len();
        let gaps = (shown.saturating_sub(1)) as f32 * 6.0;
        // The dock cannot cover the composer it exists to unblock, so an open
        // payload is capped by the room above it - it scrolls anyway.
        let available = ((composer_y - 6.0) - header_h - 12.0 - gaps).max(0.0);
        let base_sum: f32 = shown as f32 * PERM_ROW_H;
        let mut room = (available - base_sum).max(0.0);
        let mut box_hs = vec![0.0; shown];
        for (i, want) in wanted_box_hs.iter().enumerate() {
            if *want <= 0.0 {
                continue;
            }
            box_hs[i] = want.min(room);
            room -= box_hs[i];
        }
        let card_hs: Vec<f32> = (0..shown)
            .map(|i| PERM_ROW_H + if box_hs[i] > 0.0 { 6.0 + box_hs[i] } else { 0.0 })
            .collect();
        let dock_h = header_h + card_hs.iter().sum::<f32>() + gaps + 12.0;
        let dock_y = (composer_y - dock_h - 6.0).max(0.0);
        let dock = Rect { x: dock_x, y: dock_y, w: dock_w, h: dock_h };
        painter.fill_round_rect_rgba_pub(
            dock,
            L.radius_md,
            ThemeTokens::rgba(self.theme.bg_elevated, 242),
            None,
        );
        painter.stroke_round_rect_rgba_pub(
            dock,
            L.radius_md,
            ThemeTokens::rgba(self.theme.accent_amber, 120),
            None,
        );
        // The count, bare: the headline is gone, but how many asks are stacked
        // here must stay readable.
        texts.push(StyledTextDraw {
            rect: Rect { x: dock_x + 10.0, y: dock_y + 2.0, w: 60.0, h: 14.0 },
            text: (pending.len() + modes.len()).to_string(),
            rgb: self.theme.accent_amber,
            centred: false,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Sans,
            size_px: 11.0,
            bold: true,
            italic: false,
            wrap: false,
            clip: None,
        });

        let mut y = dock_y + header_h;
        for (i, p) in pending.iter().cloned().enumerate() {
            let card_h = card_hs[i];
            let DockedPermission { perm_id, action, args, expanded, scroll } = p;
            let card = Rect { x: dock_x + 6.0, y, w: dock_w - 12.0, h: card_h };
            painter.fill_round_rect_rgba_pub(
                card,
                L.radius_sm,
                ThemeTokens::rgba(self.theme.accent_amber, 20),
                None,
            );
            painter.stroke_round_rect_rgba_pub(
                card,
                L.radius_sm,
                ThemeTokens::rgba(self.theme.accent_amber, 110),
                None,
            );
            // The shield glyph: a rounded cap over a tapering point. The
            // Painter has no icon blit, so it is two primitives in the
            // theme's own amber.
            let sx = card.x + 8.0;
            let sy = card.y + 12.0;
            painter.fill_round_rect_rgba_pub(
                Rect { x: sx, y: sy, w: 10.0, h: 8.0 },
                3.0,
                ThemeTokens::rgba(self.theme.accent_amber, 255),
                None,
            );
            painter.fill_triangle_aa_pub(
                (sx, sy + 5.0),
                (sx + 10.0, sy + 5.0),
                (sx + 5.0, sy + 12.0),
                self.theme.accent_amber,
            );
            let (d_r, a_r, aa_r, toggle_r) = permission_row_rects(card);
            let text_x = card.x + 23.0;
            // The chevron, when there is a payload, owns the space before the
            // decisions; without one the action may use it.
            let text_right = if args.trim().is_empty() { d_r.x } else { toggle_r.x } - 6.0;
            texts.push(StyledTextDraw {
                rect: Rect { x: text_x, y: card.y + 9.0, w: (text_right - text_x).max(24.0), h: 16.0 },
                text: format!("Agent request {action}"),
                rgb: self.theme.text_primary,
                centred: false,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 12.0,
                bold: true,
                italic: false,
                wrap: false,
                clip: None,
            });
            if !args.trim().is_empty() {
                paint_permission_args_toggle(
                    texts,
                    &mut self.hits,
                    &self.theme,
                    &perm_id,
                    expanded,
                    toggle_r,
                );
            }
            for (r, lbl, c, hit) in [
                (d_r, "Deny", self.theme.accent_red, WsHit::PermDeny(perm_id.clone())),
                (
                    a_r,
                    "Approve",
                    self.theme.accent_green,
                    WsHit::PermApprove { perm_id: perm_id.clone(), always: false },
                ),
                (
                    aa_r,
                    "Always allow",
                    self.theme.accent_blue,
                    WsHit::PermApprove { perm_id: perm_id.clone(), always: true },
                ),
            ] {
                let hovered = is_hovered(&hit);
                painter.fill_round_rect_rgba_pub(
                    r,
                    6.0,
                    ThemeTokens::rgba(c, if hovered { 58 } else { 38 }),
                    None,
                );
                painter.stroke_round_rect_rgba_pub(r, 6.0, ThemeTokens::rgba(c, 150), None);
                texts.push(StyledTextDraw {
                    rect: r,
                    text: lbl.into(),
                    rgb: c,
                    centred: true,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 11.5,
                    bold: true,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                self.hits.push((r, hit));
            }
            Self::paint_permission_args_box(
                painter,
                texts,
                &mut self.perm_args_view,
                &self.theme,
                &perm_id,
                &args,
                expanded,
                scroll,
                card.x + 23.0,
                card.y + PERM_ROW_H + 6.0,
                card.w - 31.0,
                box_hs[i],
            );
            y += card_h + 6.0;
        }

        // Mode-switch asks: the same one-row card, two decisions, no payload.
        for m in modes {
            let card = Rect { x: dock_x + 6.0, y, w: dock_w - 12.0, h: PERM_ROW_H };
            painter.fill_round_rect_rgba_pub(
                card,
                L.radius_sm,
                ThemeTokens::rgba(self.theme.accent_amber, 20),
                None,
            );
            painter.stroke_round_rect_rgba_pub(
                card,
                L.radius_sm,
                ThemeTokens::rgba(self.theme.accent_amber, 110),
                None,
            );
            let target = if m.target_mode.eq_ignore_ascii_case("modify") { "Modify" } else { "Normal" };
            let reason = m.reason.trim();
            let ask = if reason.is_empty() {
                format!("Agent request mode switch -> {target}")
            } else {
                format!("Agent request mode switch -> {target} · {reason}")
            };
            let (d_r, a_r) = mode_switch_row_rects(card);
            let text_x = card.x + 10.0;
            texts.push(StyledTextDraw {
                rect: Rect { x: text_x, y: card.y + 9.0, w: (d_r.x - 6.0 - text_x).max(24.0), h: 16.0 },
                text: ask,
                rgb: self.theme.text_primary,
                centred: false,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 12.0,
                bold: true,
                italic: false,
                wrap: false,
                clip: None,
            });
            for (r, lbl, c, hit) in [
                (d_r, "Deny", self.theme.accent_red, WsHit::ModeSwitchDeny(m.request_id.clone())),
                (a_r, "Approve", self.theme.accent_green, WsHit::ModeSwitchApprove(m.request_id.clone())),
            ] {
                let hovered = is_hovered(&hit);
                painter.fill_round_rect_rgba_pub(
                    r,
                    6.0,
                    ThemeTokens::rgba(c, if hovered { 58 } else { 38 }),
                    None,
                );
                painter.stroke_round_rect_rgba_pub(r, 6.0, ThemeTokens::rgba(c, 150), None);
                texts.push(StyledTextDraw {
                    rect: r,
                    text: lbl.into(),
                    rgb: c,
                    centred: true,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 11.5,
                    bold: true,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                self.hits.push((r, hit));
            }
            y += PERM_ROW_H + 6.0;
        }
        dock_y
    }

    /// The queued-prompt tray: what is waiting, and in what order.
    ///
    /// Sits directly above the composer (or above the permission dock, when
    /// one is showing), which is where a person looks when they wonder why
    /// their prompt did not run yet.
    fn paint_queue_tray(
        &mut self,
        painter: &mut Painter,
        texts: &mut Vec<StyledTextDraw>,
        shell_x: f32,
        center_w: f32,
        bottom_y: f32,
        is_hovered: &impl Fn(&WsHit) -> bool,
    ) {
        if self.queue.is_empty() {
            return;
        }
        let dock_w = (center_w - 32.0).min(L.composer_max_w).max(240.0);
        let dock_x = shell_x + (center_w - dock_w) * 0.5;
        let row_h = 22.0;
        let tray_h = row_h * self.queue.len().min(3) as f32 + 8.0;
        // Grow upward from `bottom_y` so it never covers what sits below it:
        // the composer, or the permission dock when one is showing. The floor
        // is the window's own top rather than a fixed 120 so a short viewport
        // cannot clamp the tray DOWN into the dock.
        let tray_y = (bottom_y - tray_h - 6.0).max(0.0);
        let tray = Rect { x: dock_x, y: tray_y, w: dock_w, h: tray_h };
        painter.fill_round_rect_rgba_pub(
            tray,
            L.radius_md,
            ThemeTokens::rgba(self.theme.bg_elevated, 240),
            None,
        );
        painter.stroke_round_rect_rgba_pub(tray, L.radius_md, self.theme.border_subtle, None);

        // The tray's own hit goes FIRST, not last: pushed last it covers every button
        // inside it, and the reverse scan resolves a click on a button to this
        // tray-wide hit instead - the buttons drawn and did nothing.
        self.hits.push((tray, WsHit::QueueTray));

        let mut y = tray_y + 4.0;
        // The ids the rows belong to, cloned up front: the loop below borrows
        // `self.queue` while the hits borrow `self.hits`.
        let rows: Vec<(String, usize, String)> = self
            .queue
            .iter()
            .take(3)
            .map(|q| (q.queue_id.clone(), q.position, q.content.clone()))
            .collect();
        for (qid, position, content) in rows {
            let r = Rect { x: dock_x + 8.0, y, w: dock_w - 16.0, h: row_h - 4.0 };
            if is_hovered(&WsHit::QueueTray) {
                painter.fill_round_rect_rgba_pub(r, 4.0, ThemeTokens::rgba(self.theme.bg_card_hover, 255), None);
            }
            // Two 20px buttons at the row's right edge, the same placement the
            // sidebar rows use for their glyphs. Pushed AFTER the row's own hit
            // so handle_click's reverse scan resolves to the button, not the row.
            let btn = 20.0;
            let steer_r = Rect { x: r.x + r.w - btn * 2.0 - 4.0, y: r.y + (r.h - btn) * 0.5, w: btn, h: btn };
            let remove_r = Rect { x: r.x + r.w - btn - 2.0, y: r.y + (r.h - btn) * 0.5, w: btn, h: btn };
            let steer_hovered = is_hovered(&WsHit::QueueSteer(qid.clone()));
            let remove_hovered = is_hovered(&WsHit::QueueRemove(qid.clone()));
            // In flight: the row SAYS so. A dimmed glyph marks which row is
            // waiting on the server, and the other rows' buttons stay live - a
            // global busy flag used to freeze all of them for one prompt that
            // was never in flight.
            let in_flight = self.queue_busy.as_deref() == Some(qid.as_str());
            let dim = |rgb: [u8; 3]| -> [u8; 3] {
                [
                    ((rgb[0] as u16 * 3 / 5) as u8),
                    ((rgb[1] as u16 * 3 / 5) as u8),
                    ((rgb[2] as u16 * 3 / 5) as u8),
                ]
            };
            let _ = in_flight; // used by the glyph colours below
            for (rect, hovered, glyph, rgb) in [
                (
                    steer_r,
                    steer_hovered,
                    "\u{26a1}",
                    if in_flight { dim(self.theme.accent_amber) } else if steer_hovered { self.theme.accent_amber } else { self.theme.text_dim },
                ),
                (
                    remove_r,
                    remove_hovered,
                    "x",
                    if in_flight { dim(self.theme.accent_red) } else if remove_hovered { self.theme.accent_red } else { self.theme.text_dim },
                ),
            ] {
                painter.fill_round_rect_rgba_pub(
                    rect,
                    5.0,
                    ThemeTokens::rgba(
                        if in_flight { dim(self.theme.bg_card) } else if hovered { self.theme.bg_elevated } else { self.theme.bg_card },
                        255,
                    ),
                    None,
                );
                texts.push(StyledTextDraw {
                    rect,
                    text: glyph.into(),
                    rgb,
                    centred: true,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 11.0,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
            }
            // The text leaves room for the two buttons: the row is 300-500px
            // wide and the buttons cost 44 of it.
            let text_r = Rect { x: r.x, y, w: r.w - btn * 2.0 - 8.0, h: row_h - 4.0 };
            texts.push(StyledTextDraw {
                rect: text_r,
                text: format!(
                    "{}  {}",
                    // A one-based position, because "0 waiting" is nonsense.
                    position.max(position),
                    content
                ),
                rgb: self.theme.text_secondary,
                centred: false,
                left_pad: 6.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 11.5,
                bold: false,
                italic: false,
                wrap: false,
                clip: Some(text_r),
            });
            self.hits.push((r, WsHit::QueueTray));
            self.hits.push((steer_r, WsHit::QueueSteer(qid.clone())));
            self.hits.push((remove_r, WsHit::QueueRemove(qid)));
            y += row_h;
        }
    }

    fn paint_floating_composer(
        &mut self,
        painter: &mut Painter,
        texts: &mut Vec<StyledTextDraw>,
        shell_x: f32,
        center_w: f32,
        y: f32,
        h: f32,
        is_hovered: &impl Fn(&WsHit) -> bool,
    ) {
        let dock_w = (center_w - 32.0).min(L.composer_max_w).max(240.0);
        let dock_x = shell_x + (center_w - dock_w) * 0.5;
        let card = Rect { x: dock_x, y, w: dock_w, h };

        // The composer's corner is the theme's, not a layout constant: a
        // rounded theme and a sharp one must read differently here first.
        let card_radius = self.design_radius(3);
        painter.fill_round_rect_rgba_pub(
            card,
            card_radius,
            self.surface_rgba("bg_input", self.theme.bg_input),
            None,
        );
        painter.stroke_round_rect_rgba_pub(
            card,
            card_radius,
            if self.focus == WsFocus::Composer { self.theme.border_focus } else { self.theme.border_card },
            None,
        );
        self.hits.push((card, WsHit::ComposerBox));

        let mut text_top = y + 12.0;
        if let Some(cmd_raw) = self.composer.trim_start().strip_prefix('/') {
            let cmd_name = cmd_raw.split_whitespace().next().unwrap_or("command");
            let chip = Rect { x: dock_x + 14.0, y: text_top, w: (cmd_name.len() as f32 * 7.5 + 32.0).min(200.0), h: 20.0 };
            painter.fill_round_rect_rgba_pub(chip, 6.0, ThemeTokens::rgba(self.theme.accent_blue, 36), None);
            texts.push(StyledTextDraw {
                rect: chip,
                text: format!("/{cmd_name}"),
                rgb: self.theme.accent_blue,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Mono,
                size_px: 11.0,
                bold: true,
                italic: false,
                wrap: false,
                clip: None,
            });
            text_top += 26.0;
        }

        // Staged attachments: one chip per dropped file, name + size, with an x to
        // take it back off. They sit directly above the input so the next send
        // visibly carries them (and the dock grew by the same height in
        // compute_composer_height).
        if !self.staged_attachments.is_empty() {
            let mut cx = dock_x + 14.0;
            let chip_y = text_top;
            let indices: Vec<usize> = (0..self.staged_attachments.len()).collect();
            for i in indices {
                if cx + 92.0 > dock_x + dock_w - 14.0 {
                    // No room on this row: the dock is narrow, so a single chip
                    // is shown rather than a wrapped shelf nobody can read.
                    break;
                }
                let (name, size, kind) = {
                    let a = &self.staged_attachments[i];
                    (
                        if a.name.chars().count() > 12 {
                            let mut s: String = a.name.chars().take(10).collect();
                            s.push('…');
                            s
                        } else {
                            a.name.clone()
                        },
                        Self::format_bytes(a.size_bytes),
                        a.kind.clone(),
                    )
                };
                let chip = Rect { x: cx, y: chip_y, w: 92.0, h: 26.0 };
                let hovered = is_hovered(&WsHit::AttachRemove(i));
                painter.fill_round_rect_rgba_pub(
                    chip,
                    6.0,
                    ThemeTokens::rgba(
                        if hovered { self.theme.bg_card_hover } else { self.theme.bg_input },
                        255,
                    ),
                    None,
                );
                painter.stroke_round_rect_rgba_pub(chip, 6.0, self.theme.border_card, None);
                texts.push(StyledTextDraw {
                    rect: Rect { x: chip.x + 7.0, y: chip.y + 5.0, w: 78.0, h: 12.0 },
                    text: name,
                    rgb: self.theme.text_secondary,
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 10.5,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: Some(chip),
                });
                texts.push(StyledTextDraw {
                    rect: Rect { x: chip.x + 7.0, y: chip.y + 15.0, w: 78.0, h: 10.0 },
                    text: format!("{kind} · {size}"),
                    rgb: self.theme.text_dim,
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 9.5,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: Some(chip),
                });
                texts.push(StyledTextDraw {
                    rect: Rect { x: chip.x + chip.w - 16.0, y: chip.y + 4.0, w: 12.0, h: 12.0 },
                    text: "x".into(),
                    rgb: self.theme.text_muted,
                    centred: true,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 10.0,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                self.hits.push((chip, WsHit::AttachRemove(i)));
                cx += chip.w + 6.0;
            }
            text_top += 34.0;
        }
        // A drop in flight announces itself in the composer, the way the web
        // page highlights its drop zone.
        if self.dragging_file {
            texts.push(StyledTextDraw {
                rect: Rect { x: dock_x + 14.0, y: text_top, w: dock_w - 28.0, h: 16.0 },
                text: "Drop to attach".into(),
                rgb: self.theme.accent_blue,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 11.5,
                bold: true,
                italic: false,
                wrap: false,
                clip: None,
            });
            text_top += 20.0;
        }

        // The progress row: what is in flight right now (a tool being written,
        // a model retry, a memory fold, the swarm guard). It is a real row -
        // `compute_composer_height` reserved its 20px - so it pushes the input
        // down instead of overlapping it, and it clears itself when the event
        // that opened it resolves.
        if let Some(line) = self.progress_line() {
            let line_r = Rect { x: dock_x + 14.0, y: text_top, w: dock_w - 28.0, h: 16.0 };
            texts.push(StyledTextDraw {
                rect: line_r,
                text: line,
                rgb: self.theme.text_secondary,
                centred: false,
                left_pad: 2.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 11.5,
                bold: false,
                italic: false,
                wrap: false,
                clip: Some(line_r),
            });
            text_top += 20.0;
        }

        let input_r = Rect {
            x: dock_x + 14.0,
            y: text_top,
            w: dock_w - 28.0,
            h: (h - 48.0 - (text_top - (y + 12.0))).max(22.0),
        };
        if self.composer.is_empty() {
            // Same trimmed placeholder the web composer shows, for the same
            // reason: a 14-word tutorial is a wall of text where a sentence
            // belongs, and the hint is one click away in the attach tooltip.
            // With a worker's conversation open the composer is its message
            // box, so the hint says who the text goes to.
            let placeholder = match &self.worker_view {
                Some(view) if view.read_only => format!("@{} is retired - read-only", view.sub_id),
                Some(view) => format!("Message @{} - Enter posts to the swarm board", view.sub_id),
                None => "Ask anything".to_string(),
            };
            texts.push(StyledTextDraw {
                rect: input_r,
                text: compact_line(&placeholder, 64),
                rgb: self.theme.text_dim,
                centred: false,
                left_pad: 2.0,
                caret_chars: if self.focus == WsFocus::Composer { Some(0) } else { None },
                font: FontKind::Sans,
                size_px: 13.5,
                bold: false,
                italic: false,
                wrap: false,
                clip: Some(input_r),
            });
        } else {
            texts.push(StyledTextDraw {
                rect: input_r,
                text: self.composer.clone(),
                rgb: self.theme.text_primary,
                centred: false,
                left_pad: 2.0,
                caret_chars: if self.focus == WsFocus::Composer { Some(self.caret) } else { None },
                font: FontKind::Sans,
                size_px: 13.5,
                bold: false,
                italic: false,
                wrap: true,
                clip: Some(input_r),
            });
        }

        // Bottom toolbar row inside prompt card
        let tb_y = y + h - 38.0;
        let model_lbl = format!("{}  ·  {}", compact_line(&self.model, 22), self.reasoning_effort);
        let model_w = (model_lbl.len() as f32 * 6.8 + 26.0).clamp(110.0, 260.0);
        let model_pill = Rect { x: dock_x + 14.0, y: tb_y, w: model_w, h: 26.0 };
        painter.fill_round_rect_rgba_pub(
            model_pill,
            13.0,
            if is_hovered(&WsHit::CycleReasoning) {
                ThemeTokens::rgba(self.theme.bg_elevated, 255)
            } else {
                ThemeTokens::rgba(self.theme.bg_card, 255)
            },
            None,
        );
        painter.stroke_round_rect_rgba_pub(model_pill, 13.0, self.theme.border_subtle, None);
        texts.push(StyledTextDraw {
            rect: model_pill,
            text: model_lbl,
            rgb: self.theme.text_secondary,
            centred: true,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Sans,
            size_px: 11.5,
            bold: false,
            italic: false,
            wrap: false,
            clip: None,
        });
        // The model pill opens the MODEL PICKER. It used to cycle reasoning effort,
        // which meant the only way to change model on this surface was provider
        // add-and-activate - you could not see the catalogue or pick from it.
        self.hits.push((model_pill, WsHit::OpenModelPicker));

        // Right toolbar: circular Send/Stop button + Permission Mode pill.
        // Same morph as the web: Stop only while running with an empty
        // composer; a draft (words or a staged file) replaces it with the
        // send arrow, and the SendPrompt path decides steer vs queue.
        let send_r = Rect { x: dock_x + dock_w - 42.0, y: tb_y - 2.0, w: 30.0, h: 30.0 };
        let has_draft = !self.composer.trim().is_empty() || !self.staged_attachments.is_empty();
        if self.session_running && !has_draft {
            painter.fill_circle_aa_pub(send_r.x + 15.0, send_r.y + 15.0, 14.0, ThemeTokens::rgba(self.theme.accent_red, 255));
            texts.push(StyledTextDraw {
                rect: send_r,
                text: "■".into(),
                rgb: self.theme.text_primary,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 12.0,
                bold: true,
                italic: false,
                wrap: false,
                clip: None,
            });
            self.hits.push((send_r, WsHit::StopOrContinue));
        } else {
            let can_send = has_draft;
            let circle_c = if can_send { self.theme.text_primary } else { self.theme.bg_elevated };
            painter.fill_circle_aa_pub(send_r.x + 15.0, send_r.y + 15.0, 14.0, ThemeTokens::rgba(circle_c, 255));
            painter.draw_icon_send_arrow_pub(send_r, if can_send { self.theme.text_dark } else { self.theme.text_muted });
            self.hits.push((send_r, WsHit::SendPrompt));
        }

        let mode_lc = self.permission_mode.to_ascii_lowercase();
        let (perm_txt, perm_rgb) = match mode_lc.as_str() {
            "autonomous" | "auto" => ("Autonomous", self.theme.accent_green),
            "read_only" => ("Read Only", self.theme.accent_red),
            _ => ("Safe (Ask)", self.theme.accent_amber),
        };
        let perm_r = Rect { x: send_r.x - 108.0, y: tb_y, w: 100.0, h: 26.0 };
        if perm_r.x > model_pill.x + model_pill.w + 8.0 {
            painter.fill_round_rect_rgba_pub(
                perm_r,
                13.0,
                if is_hovered(&WsHit::TogglePermMode) {
                    ThemeTokens::rgba(perm_rgb, 36)
                } else {
                    ThemeTokens::rgba(perm_rgb, 20)
                },
                None,
            );
            painter.stroke_round_rect_rgba_pub(perm_r, 13.0, ThemeTokens::rgba(perm_rgb, 80), None);
            texts.push(StyledTextDraw {
                rect: perm_r,
                text: perm_txt.into(),
                rgb: perm_rgb,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 11.5,
                bold: true,
                italic: false,
                wrap: false,
                clip: None,
            });
            self.hits.push((perm_r, WsHit::TogglePermMode));
        }

        // The slash-command picker, overlaid ABOVE the card the way the web's
        // popover floats over its composer. It is an absolute rect rather than a
        // restructure of the dock's height maths: the composer grows for the
        // typed chip, and growing it again for a list that appears and vanishes
        // as you type would move the input under the caret.
        let rows = self.filtered_slash_options();
        if !rows.is_empty() {
            let visible = rows.len().min(6);
            // Ten commands match a bare `/`, so the window has to follow the
            // highlight: an ArrowDown past the sixth row must not leave the
            // selected row off-screen with the operator still pressing keys.
            let first = (self.focused_slash_idx() + 1).saturating_sub(visible).min(rows.len() - visible);
            let row_h = 26.0;
            let list_h = visible as f32 * row_h + 8.0;
            let list = Rect { x: card.x, y: card.y - list_h - 8.0, w: card.w, h: list_h };
            painter.fill_round_rect_rgba_pub(list, L.radius_lg, ThemeTokens::rgba(self.theme.bg_elevated, 250), None);
            painter.stroke_round_rect_rgba_pub(list, L.radius_lg, self.theme.border_card, None);
            for (row, opt_idx) in rows[first..first + visible].iter().enumerate() {
                let o = &self.slash_options[*opt_idx];
                let r = Rect { x: list.x + 6.0, y: list.y + 4.0 + row as f32 * row_h, w: list.w - 12.0, h: row_h - 2.0 };
                if row + first == self.focused_slash_idx() || is_hovered(&WsHit::SlashOption(*opt_idx)) {
                    painter.fill_round_rect_rgba_pub(r, L.radius_sm, ThemeTokens::rgba(self.theme.accent_blue, 40), None);
                }
                texts.push(StyledTextDraw {
                    rect: r,
                    text: o.name.clone(),
                    rgb: self.theme.text_primary,
                    centred: false,
                    left_pad: 8.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 12.0,
                    bold: true,
                    italic: false,
                    wrap: false,
                    clip: Some(list),
                });
                texts.push(StyledTextDraw {
                    rect: Rect { x: r.x + 92.0, y: r.y, w: r.w - 100.0, h: r.h },
                    text: o.desc.clone(),
                    rgb: self.theme.text_muted,
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 11.0,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: Some(list),
                });
                self.hits.push((r, WsHit::SlashOption(*opt_idx)));
            }
        }
    }

    fn paint_inspector_drawer(
        &mut self,
        painter: &mut Painter,
        texts: &mut Vec<StyledTextDraw>,
        area: Rect,
        is_hovered: &impl Fn(&WsHit) -> bool,
    ) {
        if let Some(gradient) = self.theme.gradient_for("bg_inspector") {
            paint_vertical_gradient(painter, area, &gradient);
        } else {
            let alpha = self.theme.surface_alpha("bg_inspector");
            if alpha < 255 {
                painter.fill_rect_alpha_pub(area, self.theme.bg_inspector, alpha);
            } else {
                painter.fill_rect_pub(area, self.theme.bg_inspector);
            }
        }
        // The drawer's seam against the canvas: the web opens the
        // inspector with the same subtle edge.
        paint_hairline(painter, Rect { x: area.x, y: area.y, w: 1.0, h: area.h }, self.theme.border_subtle);

        // Header Tabs: Swarm | Files | Tools | Stats + Close
        //
        // FOUR tabs at a narrower stride than the old three. The old stride
        // (86 px, width 80) put a fourth tab's right edge at `area.x + 348`, past
        // the 336-px drawer and ON TOP of the close button - a fourth tab that
        // stole the close button's clicks. 70/64 puts the right edges at +74,
        // +144, +214 and +284, leaving the close button alone at +304..+328.
        let hdr_h = 40.0;
        // The header's own underline.
        paint_hairline(
            painter,
            Rect { x: area.x + 1.0, y: area.y + hdr_h, w: area.w - 1.0, h: 1.0 },
            self.theme.border_subtle,
        );
        let close_r = Rect { x: area.x + area.w - 32.0, y: area.y + 8.0, w: 24.0, h: 24.0 };
        texts.push(StyledTextDraw {
            rect: close_r,
            text: "x".into(),
            rgb: self.theme.text_muted,
            centred: true,
            left_pad: 0.0,
            caret_chars: None,
            font: FontKind::Mono,
            size_px: 12.0,
            bold: true,
            italic: false,
            wrap: false,
            clip: None,
        });
        self.hits.push((close_r, WsHit::ToggleInspector));

        for (i, tab) in [
            InspectorTab::Swarm,
            InspectorTab::Files,
            InspectorTab::Tools,
            InspectorTab::Stats,
        ]
        .into_iter()
        .enumerate()
        {
            let tr = Rect { x: area.x + 10.0 + i as f32 * 70.0, y: area.y + 7.0, w: 64.0, h: 26.0 };
            let active = self.inspector_tab == tab;
            let hit = WsHit::SwitchInspectorTab(tab);
            if active || is_hovered(&hit) {
                painter.fill_round_rect_rgba_pub(
                    tr,
                    7.0,
                    ThemeTokens::rgba(if active { self.theme.bg_elevated } else { self.theme.bg_card_hover }, 255),
                    None,
                );
            }
            texts.push(StyledTextDraw {
                rect: tr,
                text: tab.label().into(),
                rgb: if active { self.theme.text_primary } else { self.theme.text_muted },
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Sans,
                size_px: 12.0,
                bold: active,
                italic: false,
                wrap: false,
                clip: None,
            });
            self.hits.push((tr, hit));
        }

        // Build the row list for the active tab from REAL state.
        //
        // The Swarm tab used to read only `inspector_swarm`, which is fed by a
        // fetch that returns nothing while a turn runs. So a swarm that spawned
        // six workers showed the main thread only - `apply_event` fully populated
        // `subagents`, `artifacts`, `last_browser` and `iteration_step`, and NO
        // painter read any of them. That was wave 44's claim, and it was true of
        // the state and false of the screen.
        //
        // The rows are owned rather than borrowed because three of the four
        // sources are different types and only `Vec<String>` is what the loop
        // below consumes; formatting them here is the one place the shapes meet.
        let (swarm_rows, swarm_row_hits): (Vec<String>, Vec<Option<WsHit>>) = {
            // The open worker's sub-conversation takes over the tab body: it
            // is the thing the operator asked to look at, and a detail pane
            // squeezed under the member list would show neither in full.
            if let Some(view) = &self.worker_view {
                let mut rows = Vec::new();
                let mut hits = Vec::new();
                rows.push("← Back to swarm".to_string());
                hits.push(Some(WsHit::CloseWorker));
                rows.push(format!("Worker @{}", view.sub_id));
                hits.push(None);
                if view.loading {
                    rows.push(empty_state_row("Loading this worker's conversation…", None));
                    hits.push(None);
                }
                for line in &view.lines {
                    rows.push(line.clone());
                    hits.push(None);
                }
                if view.read_only {
                    rows.push(empty_state_row("This worker is retired - read-only.", None));
                } else {
                    rows.push(empty_state_row(
                        "Type in the composer to message this worker.",
                        Some("Enter sends to the swarm board, Esc goes back."),
                    ));
                }
                hits.push(None);
                (rows, hits)
            } else {
            let mut rows = Vec::new();
            let mut hits: Vec<Option<WsHit>> = Vec::new();
            if !self.subagents.is_empty() {
                rows.push(format!("Subagents ({}):", self.subagents.len()));
                hits.push(None);
                for (idx, s) in self.subagents.iter().enumerate() {
                    let mark = match s.success {
                        Some(true) => "ok",
                        Some(false) => "FAIL",
                        None => "…",
                    };
                    // role + status + mark: the three facts an operator needs
                    // without opening anything, and nothing else. The header row
                    // is the button into the worker's sub-conversation.
                    rows.push(format!(
                        "  [{}] {} — {}{}",
                        mark,
                        s.role,
                        s.status,
                        if s.duration_secs > 0.0 { format!(" ({:.1}s)", s.duration_secs) } else { String::new() }
                    ));
                    hits.push(Some(WsHit::OpenWorker(idx)));
                    // One line of what the worker is doing: its latest update
                    // when it has one, else the task it was handed. `task` was
                    // stored from the spawn event and never painted, and the
                    // update content was dropped entirely - a running worker
                    // was a status word that never changed.
                    let detail = if !s.last.trim().is_empty() { s.last.as_str() } else { s.task.as_str() };
                    if !detail.trim().is_empty() {
                        rows.push(format!("      {}", compact_line(detail, 66)));
                        hits.push(None);
                    }
                    if !s.summary.trim().is_empty() {
                        rows.push(format!("      {}", compact_line(&s.summary, 66)));
                        hits.push(None);
                    }
                }
            }
            if !self.artifacts.is_empty() {
                rows.push(format!("Artifacts ({}):", self.artifacts.len()));
                hits.push(None);
                for a in self.artifacts.iter().take(6) {
                    rows.push(format!(
                        "  {} [{}]{}",
                        a.title,
                        a.kind,
                        if a.path.trim().is_empty() { String::new() } else { format!(" — {}", compact_line(&a.path, 44)) }
                    ));
                    hits.push(None);
                }
                if self.artifacts.len() > 6 {
                    rows.push(format!("  … and {} more", self.artifacts.len() - 6));
                    hits.push(None);
                }
            }
            if let Some(b) = &self.last_browser {
                rows.push("Browser:".into());
                hits.push(None);
                rows.push(format!("  {}", compact_line(&b.title, 60)));
                hits.push(None);
                rows.push(format!("  {}", compact_line(&b.url, 60)));
                hits.push(None);
                if !b.dom_summary.trim().is_empty() {
                    rows.push(format!("  {}", compact_line(&b.dom_summary, 60)));
                    hits.push(None);
                }
                if let Some(shot) = &b.screenshot {
                    // A URL, not a picture: this painter has no blit, so the
                    // honest thing is to name where the capture lives.
                    rows.push(format!("  shot: {}", compact_line(shot, 52)));
                    hits.push(None);
                }
                if b.console_errors > 0 {
                    rows.push(format!("  {} console error(s)", b.console_errors));
                    hits.push(None);
                }
            }
            if self.iteration_step > 0 {
                rows.push(format!(
                    "Step {} of {}",
                    self.iteration_step,
                    if self.iteration_max > 0 { self.iteration_max.to_string() } else { "?".into() }
                ));
                hits.push(None);
            }
            if rows.is_empty() {
                // An empty tab says WHY it is empty. "Nothing here yet" with a
                // swarm visibly running is a lie by omission. Both halves go
                // through the one empty-state recipe, so the row the operator
                // reads is drawn the same face the web's `.empty-state` draws.
                rows.push(if self.session_running {
                    empty_state_row("No swarm activity on this session yet.", None)
                } else {
                    empty_state_row("Run /swarm or spawn a subagent to see it here.", None)
                });
                hits.push(None);
            }
            for line in self.inspector_swarm.iter().cloned() {
                rows.push(line);
                hits.push(None);
            }
            (rows, hits)
            }
        };
        let body_clip = Rect {
            x: area.x + 8.0,
            y: area.y + hdr_h + 8.0,
            w: area.w - 16.0,
            h: (area.h - hdr_h - 16.0).max(20.0),
        };
        // Stats is not a list of lines: it is a grid of totals over a scrolling
        // ledger of per-sample rows, so it paints its own layout and returns.
        if self.inspector_tab == InspectorTab::Stats {
            self.paint_stats_body(painter, texts, body_clip, is_hovered);
            return;
        }
        let files_empty = vec![empty_state_row("No files in the workspace yet.", None)];
        let tools_empty = vec![empty_state_row("No tools are available in this workspace.", None)];
        let lines: &Vec<String> = match self.inspector_tab {
            InspectorTab::Swarm => &swarm_rows,
            // The worker already emits an empty-state row for an empty answer,
            // but the painter is the guarantee: a list that arrives empty by
            // any other path (a test, a future fetch) still says WHY it is
            // empty instead of drawing a blank pane. Same recipe, all tabs.
            InspectorTab::Files => {
                if self.inspector_files.is_empty() {
                    &files_empty
                } else {
                    &self.inspector_files
                }
            }
            InspectorTab::Tools => {
                if self.inspector_tools.is_empty() {
                    &tools_empty
                } else {
                    &self.inspector_tools
                }
            }
            InspectorTab::Stats => unreachable!("handled above"),
        };
        let mut ly = body_clip.y;
        // Hits are collected, not pushed: `lines` borrows `self` for the
        // Files/Tools arms, and a mutable push inside the loop would fight it.
        let mut line_hits: Vec<(Rect, WsHit)> = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            if ly + 18.0 > body_clip.y + body_clip.h {
                break;
            }
            // The native half of the one empty-state recipe. The web paints
            // `.empty-state` as a dashed, centred panel at the dim ink; this pane
            // has no panel primitive, so the recipe is what it CAN carry: the
            // marker `empty_state_row` writes, the dim ink, the italic and the
            // centring. One face for "nothing here, and why" on both surfaces.
            let empty_state = line.starts_with(EMPTY_STATE_MARK);
            let line_rect = Rect { x: body_clip.x + 4.0, y: ly, w: body_clip.w - 8.0, h: 18.0 };
            texts.push(StyledTextDraw {
                rect: line_rect,
                text: compact_line(line, 40),
                rgb: if empty_state { self.theme.text_dim } else { self.theme.text_secondary },
                centred: empty_state,
                left_pad: 0.0,
                caret_chars: None,
                font: if self.inspector_tab == InspectorTab::Swarm { FontKind::Sans } else { FontKind::Mono },
                size_px: 11.5,
                bold: false,
                italic: empty_state,
                wrap: false,
                clip: Some(body_clip),
            });
            if self.inspector_tab == InspectorTab::Swarm {
                if let Some(Some(hit)) = swarm_row_hits.get(i) {
                    line_hits.push((line_rect, hit.clone()));
                }
            }
            ly += 20.0;
        }
        self.hits.extend(line_hits);
    }

    /// A token count the way the web's `formatTokenCount` reads it: 1 meganumeral
    /// above a million, one decimal of k above a thousand, and a plain number
    /// below that. Distinct from `format_ctx_short` on purpose - that one
    /// truncates 1..999 to "0k", which is fine for a pill showing 28.4k and
    /// wrong for a ledger row whose whole value IS the small number.
    fn format_token_count(n: usize) -> String {
        if n >= 1_000_000 {
            format!("{:.1}m", n as f64 / 1_000_000.0)
        } else if n >= 1_000 {
            format!("{:.1}k", n as f64 / 1_000.0)
        } else {
            format!("{n}")
        }
    }

    /// The Stats tab: session totals, then the per-sample ledger.
    ///
    /// LOCAL and READ-ONLY. Every number here arrives on the session's own event
    /// stream and is folded by `apply_event` - there is no fetch, so this tab can
    /// never show a loading state that is really a missing one.
    ///
    /// What it does not claim: a true time-to-first-token. The wire marks no such
    /// moment, so both this and the web measure `prompt tokens between two
    /// samples ÷ wall-clock gap`, which is an average over the whole interval
    /// (model call, tool run, queueing). The labels say so.
    fn paint_stats_body(
        &mut self,
        painter: &mut Painter,
        texts: &mut Vec<StyledTextDraw>,
        body: Rect,
        is_hovered: &impl Fn(&WsHit) -> bool,
    ) {
        let bx = body.x;
        let by = body.y;
        let bw = body.w;
        let mut push = |rect: Rect, text: String, rgb: [u8; 3], size: f32, bold: bool, font: FontKind| {
            texts.push(StyledTextDraw {
                rect,
                text,
                rgb,
                centred: false,
                left_pad: 0.0,
                caret_chars: None,
                font,
                size_px: size,
                bold,
                italic: false,
                wrap: false,
                clip: Some(body),
            });
        };

        // ---- header + Reset -------------------------------------------------
        push(
            Rect { x: bx + 4.0, y: by + 2.0, w: bw - 56.0, h: 18.0 },
            "Conversation Stats".into(),
            self.theme.text_primary,
            11.5,
            true,
            FontKind::Sans,
        );
        let reset_r = Rect { x: bx + bw - 48.0, y: by + 2.0, w: 44.0, h: 18.0 };
        let reset_hit = WsHit::StatsReset;
        if is_hovered(&reset_hit) {
            painter.fill_round_rect_rgba_pub(
                reset_r,
                5.0,
                ThemeTokens::rgba(self.theme.bg_elevated, 255),
                None,
            );
        } else {
            painter.fill_round_rect_rgba_pub(
                reset_r,
                5.0,
                ThemeTokens::rgba(self.theme.bg_card, 255),
                None,
            );
        }
        painter.stroke_round_rect_rgba_pub(reset_r, 5.0, self.theme.border_subtle, None);
        push(
            reset_r,
            "Reset".into(),
            self.theme.text_secondary,
            10.0,
            false,
            FontKind::Sans,
        );
        self.hits.push((reset_r, reset_hit));
        push(
            Rect { x: bx + 4.0, y: by + 22.0, w: bw - 8.0, h: 16.0 },
            "Measured over this session".into(),
            self.theme.text_muted,
            9.5,
            false,
            FontKind::Sans,
        );

        // ---- the totals grid -------------------------------------------------
        // Averages are over the rows that actually measured a rate; a session
        // whose every sample was a replay reads '—', never a bogus zero.
        let measured = |pick: &dyn Fn(&StatsRow) -> Option<u32>| -> Option<f64> {
            let vals: Vec<u32> = self
                .stats_rows
                .iter()
                .filter(|r| !r.replay)
                .filter_map(pick)
                .filter(|v| *v > 0)
                .collect();
            if vals.is_empty() {
                None
            } else {
                Some(vals.iter().map(|v| f64::from(*v)).sum::<f64>() / vals.len() as f64)
            }
        };
        let avg_prefill = measured(&|r: &StatsRow| r.prefill);
        let avg_decode = measured(&|r: &StatsRow| r.decode);
        let dash = "—".to_string();

        let cells: [(String, String, String); 6] = [
            (
                "Tokens in".into(),
                Self::format_token_count(self.stats_totals.prompt),
                format!("{} model calls", self.stats_totals.model_calls),
            ),
            (
                "Tokens out".into(),
                Self::format_token_count(self.stats_totals.completion),
                format!("{} run(s)", self.stats_totals.runs),
            ),
            (
                "Cached".into(),
                Self::format_token_count(self.stats_totals.cached),
                format!("{:.1}% hit", self.cache_hit_pct),
            ),
            (
                "Avg prefill".into(),
                avg_prefill.map(|v| format!("{v:.0} tok/s")).unwrap_or_else(|| dash.clone()),
                "avg over measured gaps".into(),
            ),
            (
                "Avg decode".into(),
                avg_decode.map(|v| format!("{v:.0} tok/s")).unwrap_or_else(|| dash.clone()),
                "avg over measured gaps".into(),
            ),
            (
                "Cost".into(),
                format!("${:.4}", self.cost_usd),
                format!("${:.2}/Mtok est", 0.0),
            ),
        ];
        for (i, (label, value, sub)) in cells.iter().enumerate() {
            let col = (i % 2) as f32;
            let row = (i / 2) as f32;
            let cell = Rect {
                x: bx + 4.0 + col * 158.0,
                y: by + 40.0 + row * 34.0,
                w: 154.0,
                h: 32.0,
            };
            push(
                Rect { x: cell.x, y: cell.y, w: cell.w, h: 11.0 },
                label.clone(),
                self.theme.text_dim,
                9.0,
                false,
                FontKind::Sans,
            );
            push(
                Rect { x: cell.x, y: cell.y + 11.0, w: cell.w, h: 14.0 },
                value.clone(),
                self.theme.text_primary,
                13.0,
                true,
                FontKind::Mono,
            );
            push(
                Rect { x: cell.x, y: cell.y + 24.0, w: cell.w, h: 9.0 },
                sub.clone(),
                self.theme.text_muted,
                9.0,
                false,
                FontKind::Mono,
            );
        }

        // ---- the ledger ------------------------------------------------------
        push(
            Rect { x: bx + 4.0, y: by + 150.0, w: bw - 96.0, h: 18.0 },
            "Per turn".into(),
            self.theme.text_primary,
            11.5,
            true,
            FontKind::Sans,
        );
        let n = self.stats_rows.len();
        push(
            Rect { x: bx + bw - 92.0, y: by + 152.0, w: 88.0, h: 16.0 },
            format!("{n} sample{}", if n == 1 { "" } else { "s" }),
            self.theme.text_muted,
            9.5,
            false,
            FontKind::Sans,
        );

        let row_start = by + 170.0;
        let visible = ((body.y + body.h) - row_start) / 20.0;
        let visible = visible.floor().max(0.0) as usize;
        if n == 0 {
            // An empty tab says WHY it is empty, through the one recipe every
            // other tab uses - the same marker, so a reader cannot tell which
            // tab's empty state they are looking at by its punctuation.
            push(
                Rect { x: bx + 4.0, y: row_start, w: bw - 8.0, h: 18.0 },
                empty_state_row("No turns measured yet.", Some("Speeds appear here as turns complete.")),
                self.theme.text_muted,
                11.5,
                false,
                FontKind::Sans,
            );
            return;
        }
        // Follow-the-tail, clamped when the operator has scrolled up.
        let max_start = n.saturating_sub(visible);
        if self.stats_follow {
            self.stats_scroll = max_start;
        } else {
            self.stats_scroll = self.stats_scroll.min(max_start);
        }
        // Newest first, the way the web's ledger reads.
        let newest_first: Vec<&StatsRow> = self.stats_rows.iter().rev().collect();
        let mut drawn = 0usize;
        for (i, row) in newest_first.iter().enumerate().skip(self.stats_scroll) {
            if drawn >= visible {
                break;
            }
            let prefill = row
                .prefill
                .map(|v| v.to_string())
                .unwrap_or_else(|| "—".into());
            let decode = row
                .decode
                .map(|v| v.to_string())
                .unwrap_or_else(|| "—".into());
            let tag = if row.replay { "~" } else { "#" };
            let line = format!(
                "{tag}{} pf {prefill} · dc {decode} · in {} · out {}",
                i + 1,
                Self::format_token_count(row.prompt),
                Self::format_token_count(row.completion),
            );
            push(
                Rect {
                    x: bx + 4.0,
                    y: row_start + drawn as f32 * 20.0,
                    w: bw - 8.0,
                    h: 18.0,
                },
                compact_line(&line, 44),
                self.theme.text_secondary,
                11.5,
                false,
                FontKind::Mono,
            );
            drawn += 1;
        }
    }

    fn paint_overlay(
        &mut self,
        painter: &mut Painter,
        texts: &mut Vec<StyledTextDraw>,
        w: f32,
        h: f32,
        is_hovered: &impl Fn(&WsHit) -> bool,
    ) {
        painter.fill_rect_alpha_pub(Rect { x: 0.0, y: 0.0, w, h }, [0, 0, 0], 150);
        // The palette needs more rows than the short forms do, and the Settings
        // hub is a rail plus a page - it gets the tallest card. The formula is
        // shared with the layout helpers so a test measures what paint draws.
        let cap = if self.overlay == OverlayKind::CommandPalette {
            520.0
        } else if self.overlay == OverlayKind::Settings {
            SETTINGS_CARD_CAP
        } else {
            380.0
        };
        let mr = overlay_card_rect(w, h, cap);
        let mw = mr.w;
        let mh = mr.h;
        // The scrim is drawn just above; what was missing is a HIT REGION for it.
        //
        // `handle_click` scans `hits` in reverse and takes the first match, and
        // with no scrim hit pushed, a click on the dimmed backdrop landed on the
        // control BEHIND the modal — the Stop pill, a session row, the send
        // button. So Settings' backdrop was click-through, and clicking it did
        // nothing at all rather than the dismissal every modal convention says it
        // should be. Pushed FIRST so the card (pushed after) still wins.
        let scrim = Rect { x: 0.0, y: 0.0, w, h };
        self.hits.push((scrim, WsHit::CloseOverlay));

        if self.overlay != OverlayKind::Providers {
            painter.fill_round_rect_rgba_pub(mr, L.radius_lg, ThemeTokens::rgba(self.theme.bg_card, 255), None);
            painter.stroke_round_rect_rgba_pub(mr, L.radius_lg, self.theme.border_hover, None);

            let close = Rect { x: mr.x + mr.w - 36.0, y: mr.y + 12.0, w: 24.0, h: 24.0 };
            texts.push(StyledTextDraw {
                rect: close,
                text: "x".into(),
                rgb: self.theme.text_muted,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
                font: FontKind::Mono,
                size_px: 12.5,
                bold: true,
                italic: false,
                wrap: false,
                clip: None,
            });
            self.hits.push((close, WsHit::CloseOverlay));
        }

        match self.overlay {
            OverlayKind::CommandPalette => {
                texts.push(StyledTextDraw {
                    rect: Rect { x: mr.x + 16.0, y: mr.y + 14.0, w: mw - 60.0, h: 22.0 },
                    text: "Command Palette (Ctrl+K)".into(),
                    rgb: self.theme.text_primary,
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 14.0,
                    bold: true,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                let search_r = Rect { x: mr.x + 16.0, y: mr.y + 44.0, w: mw - 32.0, h: 32.0 };
                painter.fill_round_rect_rgba_pub(search_r, 8.0, ThemeTokens::rgba(self.theme.bg_input, 255), None);
                painter.stroke_round_rect_rgba_pub(search_r, 8.0, self.theme.border_focus, None);
                let q_text = if self.palette_query.is_empty() {
                    "Type to filter conversations...".to_string()
                } else {
                    self.palette_query.clone()
                };
                texts.push(StyledTextDraw {
                    rect: Rect { x: search_r.x + 10.0, y: search_r.y + 6.0, w: search_r.w - 20.0, h: 20.0 },
                    text: q_text,
                    rgb: if self.palette_query.is_empty() { self.theme.text_dim } else { self.theme.text_primary },
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: if !self.palette_query.is_empty() { Some(self.palette_query.chars().count()) } else { Some(0) },
                    font: FontKind::Sans,
                    size_px: 12.5,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: None,
                });

                // The palette is a MULTI-SCOPE LAUNCHER, not a conversation filter. The web
                // one lists actions, configuration, system controls and
                // conversations; the native one used to filter conversation
                // titles by substring and offer nothing else - so Ctrl+K could
                // not reach a single command.
                //
                // The painter and the click/Enter handler walk ONE list of
                // indices (`visible_palette_entries`), so the row drawn here is
                // the row that runs.
                let vis = self.visible_palette_entries();
                let mut iy = mr.y + 88.0;
                let list_h = mr.h - 96.0;
                if vis.is_empty() {
                    // A filter with no match says so. Silence here is a palette
                    // that looks broken.
                    texts.push(StyledTextDraw {
                        rect: Rect { x: mr.x + 16.0, y: iy, w: mw - 32.0, h: 20.0 },
                        text: "No matching commands or conversations".into(),
                        rgb: self.theme.text_dim,
                        centred: false,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 12.0,
                        bold: false,
                        italic: false,
                        wrap: false,
                        clip: Some(mr),
                    });
                }
                let mut last_scope: Option<PaletteScope> = None;
                // A window of the list, not the whole list: the palette can hold
                // more entries than a 380px modal can draw, so it scrolls exactly
                // the way the model picker does. `palette_scroll` is the first
                // FILTERED row drawn; the arrow keys move it.
                let visible = (list_h / 30.0).floor().max(1.0) as usize;
                // Clamp rather than wrap: a scroll position past the end of a
                // SHORTER filtered list would draw nothing at all.
                self.palette_scroll = self
                    .palette_scroll
                    .min(vis.len().saturating_sub(visible).max(0));
                for (row, abs) in vis.iter().enumerate().skip(self.palette_scroll).take(visible) {
                    if iy + 30.0 > mr.y + 88.0 + list_h {
                        break;
                    }
                    let Some(e) = self.palette_entries.get(*abs) else {
                        continue;
                    };
                    // A heading only when the scope CHANGES - the sidebar's own
                    // convention, so the groups read the same way here.
                    if last_scope != Some(e.scope) {
                        texts.push(StyledTextDraw {
                            rect: Rect { x: mr.x + 16.0, y: iy, w: mw - 32.0, h: 14.0 },
                            text: e.scope.label().into(),
                            rgb: self.theme.text_dim,
                            centred: false,
                            left_pad: 0.0,
                            caret_chars: None,
                            font: FontKind::Sans,
                            size_px: 10.5,
                            bold: true,
                            italic: false,
                            wrap: false,
                            clip: Some(mr),
                        });
                        iy += 17.0;
                        last_scope = Some(e.scope);
                    }
                    let r = Rect { x: mr.x + 14.0, y: iy, w: mw - 28.0, h: 28.0 };
                    let hit = WsHit::PickPaletteEntry(row);
                    let selected = row == self.palette_idx;
                    let hot = selected || is_hovered(&hit);
                    painter.fill_round_rect_rgba_pub(
                        r,
                        5.0,
                        ThemeTokens::rgba(
                            if hot { self.theme.bg_card_hover } else { self.theme.bg_elevated },
                            255,
                        ),
                        None,
                    );
                    texts.push(StyledTextDraw {
                        rect: Rect { x: r.x + 6.0, y: iy + 1.0, w: r.w - 90.0, h: 14.0 },
                        text: compact_line(&e.label, 40),
                        rgb: if selected { self.theme.text_primary } else { self.theme.text_secondary },
                        centred: false,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 11.5,
                        bold: selected,
                        italic: false,
                        wrap: false,
                        clip: Some(r),
                    });
                    if !e.sub.is_empty() {
                        texts.push(StyledTextDraw {
                            rect: Rect { x: r.x + 6.0, y: iy + 14.0, w: r.w - 90.0, h: 12.0 },
                            text: compact_line(&e.sub, 56),
                            rgb: self.theme.text_dim,
                            centred: false,
                            left_pad: 0.0,
                            caret_chars: None,
                            font: FontKind::Sans,
                            size_px: 10.5,
                            bold: false,
                            italic: false,
                            wrap: false,
                            clip: Some(r),
                        });
                    }
                    if let Some(badge) = &e.badge {
                        texts.push(StyledTextDraw {
                            rect: Rect { x: r.x + r.w - 78.0, y: iy + 1.0, w: 72.0, h: 14.0 },
                            text: compact_line(badge, 12),
                            rgb: if badge == "ACTIVE" {
                                self.theme.accent_green
                            } else {
                                self.theme.text_muted
                            },
                            centred: true,
                            left_pad: 0.0,
                            caret_chars: None,
                            font: FontKind::Sans,
                            size_px: 9.5,
                            bold: true,
                            italic: false,
                            wrap: false,
                            clip: Some(r),
                        });
                    }
                    self.hits.push((r, hit));
                    iy += 30.0;
                }
            }
            OverlayKind::Settings => {
                self.paint_settings_hub(painter, texts, mr, is_hovered);
            }
            OverlayKind::ContextBreakdown => {
                // What the current context is made of, from the server's own
                // census - the same numbers the web ring's breakdown shows.
                texts.push(StyledTextDraw {
                    rect: Rect { x: mr.x + 16.0, y: mr.y + 12.0, w: mw - 60.0, h: 22.0 },
                    text: "Context".into(),
                    rgb: self.theme.text_primary,
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 14.5,
                    bold: true,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                texts.push(StyledTextDraw {
                    rect: Rect { x: mr.x + 18.0, y: mr.y + 44.0, w: mw - 64.0, h: 18.0 },
                    text: "What this conversation's prompt is made of.".into(),
                    rgb: self.theme.text_muted,
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 11.5,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: None,
                });

                let row_h = 30.0;
                let list_top = mr.y + 70.0;
                let bar_x = mr.x + mw - 190.0;
                let bar_w = 120.0;
                if self.ctx_loaded && !self.ctx_rows.is_empty() {
                    // Scaled by the TOTAL, not by the largest bucket: the bars then read as
                    // parts of one whole, which is what a composition IS. The web
                    // breakdown scales the same way, so the two surfaces agree on
                    // what a bar means rather than each inventing a scale.
                    let max = self.ctx_total_tokens.max(1);
                    for (i, (label, toks, msgs)) in self.ctx_rows.iter().enumerate().take(6) {
                        let row = Rect { x: mr.x + 14.0, y: list_top + i as f32 * row_h, w: mw - 28.0, h: 24.0 };
                        let frac = *toks as f32 / max as f32;
                        // A bar sized by the largest bucket: the shape is what
                        // carries the meaning, the numbers under it are exact.
                        painter.fill_round_rect_rgba_pub(
                            Rect { x: bar_x, y: row.y + 6.0, w: bar_w, h: 12.0 },
                            6.0,
                            ThemeTokens::rgba(self.theme.bg_input, 255),
                            None,
                        );
                        if *toks > 0 {
                            // 3px floor AND a hard ceiling: an 18-input audit found that a malformed
                            // server response (a missing estimated_tokens) makes the
                            // scale 0, and `120 * toks` then produced a bar wider
                            // than the modal. The web guards total > 0 for the same
                            // reason; both surfaces now fail closed to a full bar
                            // rather than a runaway one.
                            let fill = (bar_w * frac).clamp(3.0, bar_w);
                            painter.fill_round_rect_rgba_pub(
                                Rect { x: bar_x, y: row.y + 6.0, w: fill, h: 12.0 },
                                6.0,
                                ThemeTokens::rgba(self.theme.accent_blue, 220),
                                None,
                            );
                        }
                        texts.push(StyledTextDraw {
                            rect: Rect { x: row.x + 8.0, y: row.y + 4.0, w: 150.0, h: 14.0 },
                            text: label.clone(),
                            rgb: self.theme.text_primary,
                            centred: false,
                            left_pad: 0.0,
                            caret_chars: None,
                            font: FontKind::Sans,
                            size_px: 12.0,
                            bold: false,
                            italic: false,
                            wrap: false,
                            clip: None,
                        });
                        texts.push(StyledTextDraw {
                            rect: Rect { x: row.x + 8.0, y: row.y + 16.0, w: 150.0, h: 12.0 },
                            text: format!("{msgs} messages"),
                            rgb: self.theme.text_dim,
                            centred: false,
                            left_pad: 0.0,
                            caret_chars: None,
                            font: FontKind::Sans,
                            size_px: 10.0,
                            bold: false,
                            italic: false,
                            wrap: false,
                            clip: None,
                        });
                        texts.push(StyledTextDraw {
                            rect: Rect { x: bar_x + bar_w + 8.0, y: row.y + 6.0, w: 96.0, h: 12.0 },
                            text: format!("~{} tok", toks),
                            rgb: self.theme.text_secondary,
                            centred: false,
                            left_pad: 0.0,
                            caret_chars: None,
                            font: FontKind::Mono,
                            size_px: 11.0,
                            bold: false,
                            italic: false,
                            wrap: false,
                            clip: None,
                        });
                    }
                    texts.push(StyledTextDraw {
                        rect: Rect { x: mr.x + 16.0, y: mr.y + mh - 32.0, w: mw - 60.0, h: 14.0 },
                        text: format!(
                            "~{} tokens over {} messages  ·  estimated, not a tokeniser",
                            self.ctx_total_tokens, self.ctx_message_count
                        ),
                        rgb: self.theme.text_dim,
                        centred: false,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 10.5,
                        bold: false,
                        italic: false,
                        wrap: false,
                        clip: None,
                    });
                } else if self.ctx_loaded {
                    texts.push(StyledTextDraw {
                        rect: Rect { x: mr.x + 16.0, y: list_top + 8.0, w: mw - 60.0, h: 18.0 },
                        text: "This conversation has no context recorded yet.".into(),
                        rgb: self.theme.text_muted,
                        centred: false,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 12.0,
                        bold: false,
                        italic: false,
                        wrap: false,
                        clip: None,
                    });
                } else {
                    // Not loaded yet: say so, with the same three-dot pattern
                    // the transcript uses while the model works.
                    texts.push(StyledTextDraw {
                        rect: Rect { x: mr.x + 16.0, y: list_top + 8.0, w: mw - 60.0, h: 18.0 },
                        text: "Reading this conversation's context…".into(),
                        rgb: self.theme.text_muted,
                        centred: false,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 12.0,
                        bold: false,
                        italic: false,
                        wrap: false,
                        clip: None,
                    });
                }
            }
            OverlayKind::ThemePicker => {
                // The shipped palettes. The web console adds a per-part editor
                // and JSON import for CUSTOM themes; this window lists the ones
                // that ship, applies on click, and persists through the config -
                // which is also where a custom theme the operator pasted on the
                // web would be honoured, because the picker writes the slug and
                // the server resolves the palette.
                texts.push(StyledTextDraw {
                    rect: Rect { x: mr.x + 16.0, y: mr.y + 12.0, w: mw - 60.0, h: 22.0 },
                    text: "Appearance".into(),
                    rgb: self.theme.text_primary,
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 14.5,
                    bold: true,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                texts.push(StyledTextDraw {
                    rect: Rect { x: mr.x + 18.0, y: mr.y + 44.0, w: mw - 64.0, h: 18.0 },
                    text: "Pick a palette. It applies to this window and is saved to the config.".into(),
                    rgb: self.theme.text_muted,
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 11.5,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: None,
                });

                let row_h = 40.0;
                let list_top = mr.y + 70.0;
                let list_bottom = mr.y + mh - 14.0;
                let max_rows = ((list_bottom - list_top) / row_h).floor().max(1.0) as usize;
                let total = crate::ui_infra::BUILTIN_THEMES.len();
                let visible = total.min(max_rows);
                // The catalog outgrew the window: keep the highlighted row in
                // view instead of painting the first N and letting the
                // keyboard walk off-screen.
                let first = self
                    .theme_picker_idx
                    .saturating_sub(visible.saturating_sub(1))
                    .min(total - visible);
                for i in 0..visible {
                    let idx = first + i;
                    let (slug, label, tokens) = crate::ui_infra::BUILTIN_THEMES[idx];
                    let row = Rect { x: mr.x + 14.0, y: list_top + i as f32 * row_h, w: mw - 28.0, h: row_h - 4.0 };
                    let active = self.theme_name == slug;
                    let highlighted = self.theme_picker_idx == idx;
                    let hovered = is_hovered(&WsHit::PickTheme(idx));
                    if active || highlighted || hovered {
                        painter.fill_round_rect_rgba_pub(
                            row,
                            8.0,
                            ThemeTokens::rgba(
                                if active { self.theme.bg_elevated } else { self.theme.bg_card_hover },
                                255,
                            ),
                            None,
                        );
                    }
                    if active {
                        painter.stroke_round_rect_rgba_pub(row, 8.0, self.theme.border_focus, None);
                    }
                    // Swatch chips: two surfaces and three inks read the palette
                    // without needing a preview renderer.
                    let chip = 13.0;
                    for (j, color) in [
                        tokens.bg_base,
                        tokens.bg_card,
                        tokens.accent_amber,
                        tokens.accent_blue,
                        tokens.text_primary,
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        painter.fill_rect_pub(
                            Rect { x: row.x + 10.0 + j as f32 * (chip + 3.0), y: row.y + (row.h - chip) * 0.5, w: chip, h: chip },
                            color,
                        );
                    }
                    texts.push(StyledTextDraw {
                        rect: Rect { x: row.x + 96.0, y: row.y + 5.0, w: row.w - 130.0, h: 14.0 },
                        text: label.into(),
                        rgb: if active { self.theme.text_primary } else { self.theme.text_secondary },
                        centred: false,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 12.0,
                        bold: active,
                        italic: false,
                        wrap: false,
                        clip: None,
                    });
                    texts.push(StyledTextDraw {
                        rect: Rect { x: row.x + 96.0, y: row.y + 18.0, w: row.w - 130.0, h: 13.0 },
                        text: if active {
                            "active  ·  click to re-apply".into()
                        } else {
                            let d = crate::ui_infra::builtin_description(slug);
                            if d.is_empty() { "click to apply".into() } else { d.into() }
                        },
                        rgb: if active { self.theme.accent_green } else { self.theme.text_dim },
                        centred: false,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 10.5,
                        bold: false,
                        italic: false,
                        wrap: false,
                        clip: None,
                    });
                    self.hits.push((row, WsHit::PickTheme(idx)));
                }
                // Keyboard hint: the arrows and Enter are the same control.
                texts.push(StyledTextDraw {
                    rect: Rect { x: mr.x + 16.0, y: mr.y + mh - 16.0, w: mw - 60.0, h: 14.0 },
                    text: "↑ ↓ to choose · Enter to apply · Esc to close".into(),
                    rgb: self.theme.text_dim,
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 10.5,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
            }
            OverlayKind::Providers => {
                // Image-2 flat searchable Providers list with Custom OpenAI Compatible on top
                let ph = (h - 48.0).min(540.0).max(320.0);
                let pr = Rect { x: (w - mw) * 0.5, y: (h - ph) * 0.42, w: mw, h: ph };
                painter.fill_round_rect_rgba_pub(pr, L.radius_lg, ThemeTokens::rgba(self.theme.bg_card, 255), None);
                painter.stroke_round_rect_rgba_pub(pr, L.radius_lg, self.theme.border_card, None);

                let close_p = Rect { x: pr.x + pr.w - 34.0, y: pr.y + 12.0, w: 24.0, h: 24.0 };
                texts.push(StyledTextDraw {
                    rect: close_p,
                    text: "x".into(),
                    rgb: self.theme.text_muted,
                    centred: true,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Mono,
                    size_px: 12.5,
                    bold: true,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                self.hits.push((close_p, WsHit::CloseOverlay));

                texts.push(StyledTextDraw {
                    rect: Rect { x: pr.x + 18.0, y: pr.y + 14.0, w: mw - 64.0, h: 22.0 },
                    text: "Providers".into(),
                    rgb: self.theme.text_primary,
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 14.5,
                    bold: true,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                texts.push(StyledTextDraw {
                    rect: Rect { x: pr.x + 18.0, y: pr.y + 36.0, w: mw - 64.0, h: 18.0 },
                    text: "Connect services so Harness can use them.".into(),
                    rgb: self.theme.text_muted,
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 12.0,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: None,
                });

                // Search bar row
                let sr = Rect { x: pr.x + 16.0, y: pr.y + 62.0, w: mw - 32.0, h: 30.0 };
                // Search row's underline: the card hairline,
                // the same rung the web uses inside a card.
                paint_hairline(
                    painter,
                    Rect { x: sr.x, y: sr.y + sr.h, w: mw - 32.0, h: 1.0 },
                    self.theme.border_card,
                );
                texts.push(StyledTextDraw {
                    rect: sr,
                    text: if self.provider_search.is_empty() {
                        "Search".into()
                    } else {
                        self.provider_search.clone()
                    },
                    rgb: if self.provider_search.is_empty() { self.theme.text_dim } else { self.theme.text_primary },
                    centred: false,
                    left_pad: 4.0,
                    caret_chars: if self.provider_edit_field == 0 { Some(self.provider_search.chars().count()) } else { None },
                    font: FontKind::Sans,
                    size_px: 12.5,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                self.hits.push((sr, WsHit::FocusProviderField(0)));

                let q = self.provider_search.trim().to_ascii_lowercase();
                let show_form = self.provider_selected_idx.is_some() || !self.provider_edit_id.is_empty();
                let list_bottom = if show_form { pr.y + ph - 146.0 } else { pr.y + ph - 12.0 };
                let list_clip = Rect { x: pr.x + 10.0, y: pr.y + 98.0, w: mw - 20.0, h: (list_bottom - (pr.y + 98.0)).max(60.0) };
                let mut iy = pr.y + 102.0;

                if !self.connected_providers.is_empty() {
                    let matched_conn: Vec<_> = self
                        .connected_providers
                        .iter()
                        .filter(|p| q.is_empty() || p.name.to_ascii_lowercase().contains(&q))
                        .collect();
                    if !matched_conn.is_empty() && iy + 22.0 <= list_bottom {
                        texts.push(StyledTextDraw {
                            rect: Rect { x: pr.x + 18.0, y: iy, w: 120.0, h: 18.0 },
                            text: "Connected".into(),
                            rgb: self.theme.text_dim,
                            centred: false,
                            left_pad: 0.0,
                            caret_chars: None,
                            font: FontKind::Sans,
                            size_px: 11.0,
                            bold: true,
                            italic: false,
                            wrap: false,
                            clip: Some(list_clip),
                        });
                        iy += 22.0;
                        for p in matched_conn {
                            if iy + 28.0 > list_bottom {
                                break;
                            }
                            let row = Rect { x: pr.x + 12.0, y: iy, w: mw - 24.0, h: 28.0 };
                            let hit = WsHit::SelectConnectedProvider(p.id.clone());
                            // The connected row's wash is the ink, not a grey.
                            if is_hovered(&hit) {
                                painter.fill_round_rect_rgba_pub(row, 7.0, ink_wash(self.theme.tokens, 6), Some(list_clip));
                            }
                            texts.push(StyledTextDraw {
                                rect: Rect { x: row.x + 12.0, y: row.y + 4.0, w: mw - 120.0, h: 20.0 },
                                text: p.name.clone(),
                                rgb: self.theme.text_primary,
                                centred: false,
                                left_pad: 0.0,
                                caret_chars: None,
                                font: FontKind::Sans,
                                size_px: 13.0,
                                bold: true,
                                italic: false,
                                wrap: false,
                                clip: Some(list_clip),
                            });
                            // A chip behind a label: the web's `--hover-surface-strong`.
                            let badge = Rect { x: row.x + row.w - 76.0, y: row.y + 5.0, w: 66.0, h: 18.0 };
                            painter.fill_round_rect_rgba_pub(badge, 4.0, ink_wash(self.theme.tokens, 12), Some(list_clip));
                            texts.push(StyledTextDraw {
                                rect: badge,
                                text: compact_line(&p.name, 9),
                                rgb: self.theme.text_secondary,
                                centred: true,
                                left_pad: 0.0,
                                caret_chars: None,
                                font: FontKind::Sans,
                                size_px: 10.5,
                                bold: false,
                                italic: false,
                                wrap: false,
                                clip: Some(list_clip),
                            });
                            self.hits.push((row, hit));
                            iy += 30.0;
                        }
                    }
                }

                // Popular Cloud, Local (No Key Needed), and Custom OpenAI Compatible
                for (section_title, cat) in [
                    ("Popular Cloud", "popular"),
                    ("Local (No Key Needed)", "local"),
                    ("Custom", "custom"),
                ] {
                    let entries: Vec<_> = PROVIDER_CATALOG
                        .iter()
                        .enumerate()
                        .filter(|(_, p)| {
                            p.category == cat
                                && (q.is_empty()
                                    || p.name.to_ascii_lowercase().contains(&q)
                                    || p.badge.to_ascii_lowercase().contains(&q)
                                    || p.id.to_ascii_lowercase().contains(&q))
                        })
                        .collect();
                    if entries.is_empty() || iy + 22.0 > list_bottom {
                        continue;
                    }
                    texts.push(StyledTextDraw {
                        rect: Rect { x: pr.x + 18.0, y: iy, w: 140.0, h: 18.0 },
                        text: section_title.into(),
                        rgb: self.theme.text_dim,
                        centred: false,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 11.0,
                        bold: true,
                        italic: false,
                        wrap: false,
                        clip: Some(list_clip),
                    });
                    iy += 22.0;
                    for (idx, p) in entries {
                        if iy + 28.0 > list_bottom {
                            break;
                        }
                        let row = Rect { x: pr.x + 12.0, y: iy, w: mw - 24.0, h: 28.0 };
                        let hit = WsHit::SelectProviderPreset(idx);
                        let sel = self.provider_selected_idx == Some(idx);
                        // Selected or hovered, the row is the ink wash: the same
                        // derivation the web's `--hover-surface` uses, so a light
                        // palette gets a light wash instead of a dark smear.
                        if sel || is_hovered(&hit) {
                            painter.fill_round_rect_rgba_pub(row, 7.0, ink_wash(self.theme.tokens, 6), Some(list_clip));
                        }
                        texts.push(StyledTextDraw {
                            rect: Rect { x: row.x + 12.0, y: row.y + 4.0, w: row.w - 86.0, h: 20.0 },
                            text: p.name.into(),
                            rgb: self.theme.text_primary,
                            centred: false,
                            left_pad: 0.0,
                            caret_chars: None,
                            font: FontKind::Sans,
                            size_px: 13.0,
                            bold: true,
                            italic: false,
                            wrap: false,
                            clip: Some(list_clip),
                        });
                        if cat == "custom" {
                            let badge = Rect { x: row.x + row.w - 64.0, y: row.y + 5.0, w: 54.0, h: 18.0 };
                            painter.fill_round_rect_rgba_pub(badge, 4.0, ThemeTokens::rgba(self.theme.accent_blue, 36), Some(list_clip));
                            texts.push(StyledTextDraw {
                                rect: badge,
                                text: p.badge.into(),
                                rgb: self.theme.accent_blue,
                                centred: true,
                                left_pad: 0.0,
                                caret_chars: None,
                                font: FontKind::Sans,
                                size_px: 10.0,
                                bold: true,
                                italic: false,
                                wrap: false,
                                clip: Some(list_clip),
                            });
                        }
                        self.hits.push((row, hit));
                        iy += 29.0;
                    }
                }

                if show_form {
                    let fy = list_bottom + 6.0;
                    // The form's own top rule.
                    paint_hairline(
                        painter,
                        Rect { x: pr.x + 16.0, y: fy, w: mw - 32.0, h: 1.0 },
                        self.theme.border_card,
                    );
                    for (fi, label, val, mask) in [
                        (1usize, "Base URL", self.provider_edit_base.clone(), false),
                        (2usize, "API Key", self.provider_edit_key.clone(), true),
                        (3usize, "Model", self.provider_edit_model.clone(), false),
                    ] {
                        let row_y = fy + 8.0 + (fi - 1) as f32 * 30.0;
                        let fr = Rect { x: pr.x + 110.0, y: row_y, w: mw - 128.0, h: 24.0 };
                        texts.push(StyledTextDraw {
                            rect: Rect { x: pr.x + 18.0, y: row_y + 3.0, w: 86.0, h: 18.0 },
                            text: label.into(),
                            rgb: self.theme.text_muted,
                            centred: false,
                            left_pad: 0.0,
                            caret_chars: None,
                            font: FontKind::Sans,
                            size_px: 11.5,
                            bold: false,
                            italic: false,
                            wrap: false,
                            clip: None,
                        });
                        painter.fill_round_rect_rgba_pub(fr, 6.0, ThemeTokens::rgba(self.theme.bg_input, 255), None);
                        painter.stroke_round_rect_rgba_pub(
                            fr,
                            6.0,
                            if self.provider_edit_field == fi { self.theme.border_focus } else { self.theme.border_subtle },
                            None,
                        );
                        let shown = if mask && !val.is_empty() {
                            "*".repeat(val.chars().count().min(28))
                        } else {
                            val.clone()
                        };
                        texts.push(StyledTextDraw {
                            rect: fr,
                            text: shown.clone(),
                            rgb: self.theme.text_primary,
                            centred: false,
                            left_pad: 8.0,
                            caret_chars: if self.provider_edit_field == fi { Some(shown.chars().count()) } else { None },
                            font: FontKind::Mono,
                            size_px: 11.5,
                            bold: false,
                            italic: false,
                            wrap: false,
                            clip: None,
                        });
                        self.hits.push((fr, WsHit::FocusProviderField(fi)));
                    }

                    let save_r = Rect { x: pr.x + mw - 166.0, y: pr.y + ph - 38.0, w: 148.0, h: 28.0 };
                    painter.fill_round_rect_rgba_pub(save_r, 7.0, ThemeTokens::rgba(self.theme.accent_blue, 220), None);
                    texts.push(StyledTextDraw {
                        rect: save_r,
                        text: "Save & Set Active".into(),
                        rgb: self.theme.text_primary,
                        centred: true,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 12.0,
                        bold: true,
                        italic: false,
                        wrap: false,
                        clip: None,
                    });
                    self.hits.push((save_r, WsHit::SaveProvider));
                }
            }
            OverlayKind::Automations => {
                texts.push(StyledTextDraw {
                    rect: Rect { x: mr.x + 16.0, y: mr.y + 14.0, w: mw - 60.0, h: 22.0 },
                    text: "Scheduled Automations".into(),
                    rgb: self.theme.text_primary,
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 14.0,
                    bold: true,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                let mut iy = mr.y + 52.0;
                for line in self.automations.iter().take(10) {
                    texts.push(StyledTextDraw {
                        rect: Rect { x: mr.x + 18.0, y: iy, w: mw - 36.0, h: 20.0 },
                        text: compact_line(line, 62),
                        rgb: self.theme.text_secondary,
                        centred: false,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 12.5,
                        bold: false,
                        italic: false,
                        wrap: false,
                        clip: None,
                    });
                    iy += 26.0;
                }
            }
            OverlayKind::ModelPicker => {
                // The model picker. `OverlayKind::ModelPicker` has been declared
                // in `ui_infra` since the design system was written and this arm
                // has been empty the whole time, so the native model pill could
                // only cycle reasoning effort - there was no way to see the
                // catalogue or choose a model at all.
                texts.push(StyledTextDraw {
                    rect: Rect { x: mr.x + 16.0, y: mr.y + 14.0, w: mw - 60.0, h: 22.0 },
                    text: "Select Model".into(),
                    rgb: self.theme.text_primary,
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 14.0,
                    bold: true,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                // The currently active model, so the choice is legible.
                texts.push(StyledTextDraw {
                    rect: Rect { x: mr.x + 16.0, y: mr.y + 38.0, w: mw - 60.0, h: 16.0 },
                    text: format!("active: {}", self.model),
                    rgb: self.theme.text_muted,
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Mono,
                    size_px: 11.0,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: None,
                });

                // Flattened (and auxiliary-filtered) BEFORE the empty check,
                // so a catalogue of only non-chat models reads as no models
                // listed rather than a blank panel. Clone rather than
                // borrow: the row loop below pushes into `self.hits`, which
                // needs `&mut self`, while an owned `Vec<ModelRow>` releases
                // the immutable borrow at the end of this statement. The
                // click handler resolves through `flat_models()`
                // independently, and both walk the same filtered order, so
                // a row drawn here is the row a click picks.
                let flat: Vec<ModelRow> = self
                    .flat_models()
                    .into_iter()
                    .cloned()
                    .collect();
                if flat.is_empty() {
                    let loading = if self.model_catalog_loading { "Loading models…" } else { "No models listed" };
                    texts.push(StyledTextDraw {
                        rect: Rect { x: mr.x + 16.0, y: mr.y + 64.0, w: mw - 60.0, h: 18.0 },
                        text: loading.into(),
                        rgb: self.theme.text_dim,
                        centred: false,
                        left_pad: 0.0,
                        caret_chars: None,
                        font: FontKind::Sans,
                        size_px: 12.0,
                        bold: false,
                        italic: false,
                        wrap: false,
                        clip: None,
                    });
                } else {
                    let mut iy = mr.y + 62.0;
                    let list_h = mr.h - 80.0;
                    // A flattened index across every group, so the keyboard and
                    // the mouse address one list rather than nested ones. The SAME
                    // helper the click handler uses, so the row that was drawn is
                    // the row a click resolves to.
                    // Iterate with the ABSOLUTE index, so the hit pushed for a row and the
                    // highlight drawn on it both refer to the same element the click
                    // handler resolves. Iterating `.skip(scroll)` with a
                    // scroll-relative counter made every index PAST row 8 wrong by
                    // `model_picker_scroll`: the highlight drew on the right row and
                    // the click fired on a different one.
                    for (abs_i, m) in flat.iter().enumerate().skip(self.model_picker_scroll) {
                        if iy + 20.0 > mr.y + list_h {
                            break;
                        }
                        let selected = abs_i == self.model_picker_idx;
                        let r = Rect { x: mr.x + 14.0, y: iy, w: mw - 28.0, h: 20.0 };
                        painter.fill_round_rect_rgba_pub(
                            r,
                            4.0,
                            ThemeTokens::rgba(
                                if selected { self.theme.bg_card_hover } else { self.theme.bg_elevated },
                                255,
                            ),
                            None,
                        );
                        let ctx_lbl = match m.max_context_tokens {
                            // The window the PROVIDER reported, or honesty.
                            Some(c) => format!("{} ctx", Self::format_ctx_short(c)),
                            None => "ctx not reported".to_string(),
                        };
                        texts.push(StyledTextDraw {
                            rect: Rect { x: r.x + 6.0, y: iy + 3.0, w: r.w - 90.0, h: 16.0 },
                            text: compact_line(&m.id, 40),
                            rgb: if selected { self.theme.text_primary } else { self.theme.text_secondary },
                            centred: false,
                            left_pad: 0.0,
                            caret_chars: None,
                            font: FontKind::Mono,
                            size_px: 11.5,
                            bold: selected,
                            italic: false,
                            wrap: false,
                            clip: Some(r),
                        });
                        texts.push(StyledTextDraw {
                            rect: Rect { x: r.x + r.w - 88.0, y: iy + 3.0, w: 82.0, h: 16.0 },
                            text: ctx_lbl,
                            rgb: self.theme.text_dim,
                            centred: false,
                            left_pad: 0.0,
                            caret_chars: None,
                            font: FontKind::Sans,
                            size_px: 10.5,
                            bold: false,
                            italic: false,
                            wrap: false,
                            clip: Some(r),
                        });
                        self.hits.push((r, WsHit::PickModel(abs_i)));
                        iy += 24.0;
                    }
                }
            }
OverlayKind::RenameSession => {
                // Rename: one field, two buttons.
                //
                // Mirrors the provider editor's field exactly (one rounded rect,
                // one mono StyledTextDraw with caret_chars) rather than inventing a
                // second text-input pattern, and reuses the modal machinery the
                // scrim + backdrop-hit + Escape chain already provides.
                let session_name = self
                    .rename_session_id
                    .as_ref()
                    .and_then(|id| self.sessions.iter().find(|s| &s.id == id))
                    .map(|s| if s.task.trim().is_empty() { "New Conversation".to_string() } else { compact_line(&s.task, 22) })
                    .unwrap_or_else(|| "this conversation".to_string());

                texts.push(StyledTextDraw {
                    rect: Rect { x: mr.x + 20.0, y: mr.y + 18.0, w: mw - 40.0, h: 22.0 },
                    text: format!("Rename “{session_name}”"),
                    rgb: self.theme.text_primary,
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 14.0,
                    bold: true,
                    italic: false,
                    wrap: false,
                    clip: None,
                });

                // The field. 44px tall so a caret and a 13.5px line both fit.
                let field = Rect { x: mr.x + 20.0, y: mr.y + 52.0, w: mw - 40.0, h: 44.0 };
                // Fill, then stroke. The Painter has no filled-with-border
                // primitive: `fill_round_rect_rgba_pub`'s last argument is a clip
                // Rect, which is why passing the border colour there was a type
                // error rather than a subtle wrong render.
                painter.fill_round_rect_rgba_pub(
                    field,
                    L.radius_md,
                    ThemeTokens::rgba(self.theme.bg_input, 255),
                    None,
                );
                painter.stroke_round_rect_rgba_pub(field, L.radius_md, self.theme.border_focus, None);
                let draft = if self.rename_draft.is_empty() {
                    "(untitled)".to_string()
                } else {
                    self.rename_draft.clone()
                };
                texts.push(StyledTextDraw {
                    rect: Rect { x: field.x + 12.0, y: field.y + 14.0, w: field.w - 24.0, h: 20.0 },
                    text: draft,
                    rgb: self.theme.text_primary,
                    centred: false,
                    left_pad: 0.0,
                    // `caret_chars` is what makes this a FIELD rather than a label.
                    caret_chars: Some(self.rename_caret),
                    font: FontKind::Mono,
                    size_px: 13.5,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: Some(field),
                });

                // Save, then Cancel. Save is the accent, matching SaveProvider.
                let save_r = Rect { x: mr.x + 20.0, y: mr.y + mh - 56.0, w: 110.0, h: 32.0 };
                let cancel_r = Rect { x: mr.x + 140.0, y: mr.y + mh - 56.0, w: 90.0, h: 32.0 };
                let save_hover = is_hovered(&WsHit::RenameSave);
                let cancel_hover = is_hovered(&WsHit::RenameCancel);
                painter.fill_round_rect_rgba_pub(
                    save_r,
                    L.radius_md,
                    ThemeTokens::rgba(
                        if save_hover { self.theme.accent_cyan } else { self.theme.accent_blue },
                        255,
                    ),
                    None,
                );
                painter.fill_round_rect_rgba_pub(
                    cancel_r,
                    L.radius_md,
                    ThemeTokens::rgba(
                        if cancel_hover { self.theme.bg_card_hover } else { self.theme.bg_elevated },
                        255,
                    ),
                    None,
                );
                texts.push(StyledTextDraw {
                    rect: save_r,
                    text: "Save Name".into(),
                    rgb: self.theme.text_dark,
                    centred: true,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 12.0,
                    bold: true,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                texts.push(StyledTextDraw {
                    rect: cancel_r,
                    text: "Cancel".into(),
                    rgb: self.theme.text_secondary,
                    centred: true,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 12.0,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                self.hits.push((save_r, WsHit::RenameSave));
                self.hits.push((cancel_r, WsHit::RenameCancel));
                // The field itself takes a hit so Escape-adjacent clicks do not
                // fall through the card to the scrim.
                self.hits.push((field, WsHit::CloseOverlay));
            }
OverlayKind::ConfirmDeleteSession => {
                // Delete needs a confirmation because deletion here is
                // unrecoverable: `Database::delete_conversation` issues five plain
                // DELETEs in one transaction, there is no `deleted_at` flag, no
                // archived state, no undelete route, and `recently_deleted_sessions`
                // exists to make deletion STICKIER - the opposite of recoverable.
                //
                // So every exit that is not the Delete button cancels, and the red
                // fill on the Delete button is the warning, matching the Deny
                // button's treatment. The card's geometry is the rename card's,
                // copied rather than reinvented.
                let name = self
                    .pending_delete_session
                    .as_ref()
                    .and_then(|id| self.sessions.iter().find(|s| &s.id == id))
                    .map(|s| {
                        if s.task.trim().is_empty() {
                            "New Conversation".to_string()
                        } else {
                            compact_line(&s.task, 22)
                        }
                    })
                    .unwrap_or_else(|| "this conversation".to_string());

                texts.push(StyledTextDraw {
                    rect: Rect { x: mr.x + 20.0, y: mr.y + 18.0, w: mw - 40.0, h: 22.0 },
                    text: format!("Delete \u{201C}{name}\u{201D}?"),
                    rgb: self.theme.text_primary,
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 14.0,
                    bold: true,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                texts.push(StyledTextDraw {
                    rect: Rect { x: mr.x + 20.0, y: mr.y + 48.0, w: mw - 40.0, h: 20.0 },
                    // The one sentence that has to be said. Not a warning list -
                    // a deletion card with three bullet points is a card nobody
                    // reads all the way to the button.
                    text: "It cannot be undone.".to_string(),
                    rgb: self.theme.text_secondary,
                    centred: false,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 12.5,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: None,
                });

                let del_r = Rect { x: mr.x + 20.0, y: mr.y + mh - 56.0, w: 110.0, h: 32.0 };
                let can_r = Rect { x: mr.x + 140.0, y: mr.y + mh - 56.0, w: 90.0, h: 32.0 };
                let del_hover = is_hovered(&WsHit::DeleteConfirm);
                let can_hover = is_hovered(&WsHit::DeleteCancel);
                painter.fill_round_rect_rgba_pub(
                    del_r,
                    L.radius_md,
                    ThemeTokens::rgba(
                        if del_hover { self.theme.accent_red } else { self.theme.accent_red },
                        255,
                    ),
                    None,
                );
                painter.fill_round_rect_rgba_pub(
                    can_r,
                    L.radius_md,
                    ThemeTokens::rgba(
                        if can_hover { self.theme.bg_card_hover } else { self.theme.bg_elevated },
                        255,
                    ),
                    None,
                );
                texts.push(StyledTextDraw {
                    rect: del_r,
                    text: "Delete".into(),
                    rgb: self.theme.text_dark,
                    centred: true,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 12.0,
                    bold: true,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                texts.push(StyledTextDraw {
                    rect: can_r,
                    text: "Cancel".into(),
                    rgb: self.theme.text_secondary,
                    centred: true,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 12.0,
                    bold: false,
                    italic: false,
                    wrap: false,
                    clip: None,
                });
                self.hits.push((del_r, WsHit::DeleteConfirm));
                self.hits.push((can_r, WsHit::DeleteCancel));
            }
            OverlayKind::None => {}
            OverlayKind::Skills => {
                // No producer opens this yet. A blank scrim would read as a
                // rendering bug, so say what happened instead.
                texts.push(StyledTextDraw {
                    rect: Rect { x: mr.x + 18.0, y: mr.y + 46.0, w: mw - 36.0, h: mr.h - 76.0 },
                    text: "Skills are edited in the web console for now.".into(),
                    rgb: self.theme.text_secondary,
                    centred: true,
                    left_pad: 0.0,
                    caret_chars: None,
                    font: FontKind::Sans,
                    size_px: 13.0,
                    bold: false,
                    italic: false,
                    wrap: true,
                    clip: None,
                });
            }
        }
    }
}

fn format_activity_summary(
    running: bool,
    reasoning: &str,
    routed_skill: Option<&str>,
    tools: &[ActivityTool],
    expanded: bool,
) -> String {
    if running {
        if let Some(active) = tools.iter().rev().find(|t| t.success.is_none()) {
            return format_focus_verb(&active.tool, &active.arg_summary);
        }
        // A routed skill is the latest thought until something else speaks:
        // the ladder names it briefly, then hands over to the reasoning.
        if reasoning.trim().is_empty() {
            if let Some(skill) = routed_skill {
                return skill.to_string();
            }
        }
        if !reasoning.trim().is_empty() {
            return compact_line(reasoning.trim(), 78);
        }
        return "Thinking...".to_string();
    }
    if expanded && !tools.is_empty() {
        let noun = if tools.len() == 1 { tools[0].tool.as_str() } else { "actions" };
        return format!("Used {} {noun}", tools.len());
    }
    if tools.is_empty() {
        return "Thought".to_string();
    }
    if let Some(last) = tools.last() {
        let verb = format_focus_verb(&last.tool, &last.arg_summary);
        if tools.len() == 1 {
            return verb;
        }
        return format!("{verb} (+{} more)", tools.len() - 1);
    }
    format!("Worked on {} actions", tools.len())
}

fn format_focus_verb(tool: &str, arg: &str) -> String {
    let label = match tool {
        "read_file" => "Reading",
        "edit_file" | "write_file" => "Editing",
        "grep_search" => "Searching",
        "list_dir" => "Listing",
        "bash" => "Running command",
        "web_search" | "web_fetch" => "Researching",
        "browser_ui" => "Inspecting browser",
        _ => tool,
    };
    if arg.is_empty() {
        label.to_string()
    } else {
        format!("{label} {arg}")
    }
}

fn summarize_tool_args(tool: &str, args: &serde_json::Value) -> String {
    if let Some(obj) = args.as_object() {
        for key in ["path", "command", "query", "url", "pattern", "action", "role", "name"] {
            if let Some(val) = obj.get(key).and_then(|v| v.as_str()) {
                return compact_line(val, 42);
            }
        }
    }
    compact_line(tool, 24)
}

fn compact_line(s: &str, max_chars: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    fit_chars(&flat, max_chars)
}

fn fit_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let take = max_chars.saturating_sub(3);
    let mut out: String = s.chars().take(take).collect();
    out.push_str("...");
    out
}

fn wrap_text(s: &str, cols: usize) -> Vec<String> {
    let width = cols.max(1);
    let mut lines: Vec<String> = Vec::new();
    for para in s.split('\n') {
        let mut cur = String::new();
        let mut cur_len = 0usize;
        for word in para.split(' ') {
            let wlen = word.chars().count();
            if cur_len > 0 && cur_len + 1 + wlen > width {
                lines.push(cur);
                cur = String::new();
                cur_len = 0;
            }
            if cur_len > 0 {
                cur.push(' ');
                cur_len += 1;
            }
            cur.push_str(word);
            cur_len += wlen;
        }
        lines.push(cur);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn byte_index_of_char(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

fn rect_contains(r: Rect, x: f32, y: f32) -> bool {
    x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h
}

fn paste_from_clip() -> Result<String, String> {
    #[cfg(windows)]
    {
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", "Get-Clipboard -Raw"])
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).to_string());
        }
    }
    Err("Clipboard paste unavailable".to_string())
}

/// Read `--wgpu` / `--workspace` launch flag.
pub fn workspace_requested(args: &[String]) -> bool {
    args.iter().any(|a| a == "--wgpu" || a == "--workspace")
}

/// Render a deterministic headless Web-parity screenshot suite (`01-welcome.png`,
/// `02-compact.png`, `03-verbose-inspector.png`) into `dir` using the exact same
/// `Painter` and `ThemeTokens` the live window presents.
pub fn run_wgpu_harness(dir: &std::path::Path) -> i32 {
    if let Err(e) = std::fs::create_dir_all(dir) {
        eprintln!("[wgpu-harness] failed to create {}: {e}", dir.display());
        return 2;
    }
    let mut painter = Painter::new(WORKSPACE_WIDTH as u32, WORKSPACE_HEIGHT as u32, 1.0);

    // 1. Welcome state
    let mut welcome_app = WorkspaceApp::new();
    welcome_app.model = "qwen4-35b-a3b".into();
    welcome_app.sandbox_label = "Harness".into();
    welcome_app.paint(&mut painter);
    let p0 = dir.join("01-welcome.png");
    if let Err(e) = crate::tray_harness::write_png(&p0, painter.width(), painter.height(), painter.pixels()) {
        eprintln!("[wgpu-harness] failed writing {}: {e}", p0.display());
        return 1;
    }

    // 2. Compact conversation with markdown + code block + activity group
    let mut app = WorkspaceApp::new();
    app.sessions = vec![
        SessionInfo {
            id: "ses_demo_1".into(),
            task: "Overhaul Web UI & wgpu Workspace".into(),
            status: "idle".into(),
            updated_at: "2026-12-06T14:55:00Z".into(),
            model: "qwen4-35b-a3b".into(),
            reasoning_effort: "high".into(),
        },
        SessionInfo {
            id: "ses_demo_2".into(),
            task: "Benchmark KV-cache reuse".into(),
            status: "running".into(),
            updated_at: "2026-12-06T14:40:00Z".into(),
            model: "deepseek-chat".into(),
            reasoning_effort: "medium".into(),
        },
    ];
    app.active_session_id = Some("ses_demo_1".into());
    app.goal = "Achieve 90%+ KV cache reuse & Web-parity WGPU UI".into();
    app.model = "qwen4-35b-a3b".into();
    app.sandbox_label = "Harness".into();
    app.ctx_tokens = 28_400;
    app.max_ctx_tokens = 128_000;
    app.cache_hit_pct = 91.4;
    app.cost_usd = 0.0124;

    app.apply_event(
        HarnessEvent::UserMessage {
            turn_id: 1,
            content: "Make the wgpu surface match the Web UI with minimal RAM & shared infra.".into(),
            attachments: vec![],
            timestamp: String::new(),
        },
        false,
    );
    app.apply_event(
        HarnessEvent::ThoughtDelta {
            delta: "Inspecting ui_infra tokens, AA vector fills, and cached glyph shapes.".into(),
        },
        false,
    );
    app.apply_event(
        HarnessEvent::ToolCallStarted {
            call_id: "t1".into(),
            tool: "read_file".into(),
            args: serde_json::json!({ "path": "src/ui_infra.rs" }),
        },
        false,
    );
    app.apply_event(
        HarnessEvent::ToolCallFinished {
            call_id: "t1".into(),
            tool: "read_file".into(),
            success: true,
            output: "ThemeTokens::DARK aligned 1:1 with style.css".into(),
            duration_ms: 24,
            truncated: false,
        },
        false,
    );
    app.apply_event(
        HarnessEvent::MessageDelta {
            delta: "## Summary\n\n- Unified Web & WGPU tokens in `src/ui_infra.rs`\n- Enabled dirty-scanline GPU uploads & glyph caching\n\n```rust\npub const T: ThemeTokens = ThemeTokens::DARK;\n```".into(),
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

    app.paint(&mut painter);
    let p1 = dir.join("02-compact.png");
    if let Err(e) = crate::tray_harness::write_png(&p1, painter.width(), painter.height(), painter.pixels()) {
        eprintln!("[wgpu-harness] failed writing {}: {e}", p1.display());
        return 1;
    }

    // 3. Verbose + Right Inspector open
    app.set_verbosity(VerbosityMode::Verbose, false);
    app.inspector_open = true;
    app.inspector_tab = InspectorTab::Files;
    app.inspector_files = vec![
        "> src/".into(),
        "  ui_infra.rs".into(),
        "  wgpu_workspace.rs".into(),
        "  tray.rs".into(),
        "> web/static/".into(),
        "  style.css".into(),
    ];
    app.paint(&mut painter);
    let p2 = dir.join("03-verbose-inspector.png");
    if let Err(e) = crate::tray_harness::write_png(&p2, painter.width(), painter.height(), painter.pixels()) {
        eprintln!("[wgpu-harness] failed writing {}: {e}", p2.display());
        return 1;
    }

    // 4. Image-2 style Providers overlay (Custom OpenAI Compatible on top + Anthropic etc.)
    app.connected_providers = vec![
        ConnectedProviderInfo {
            id: "nvidia".into(),
            name: "Nvidia".into(),
            api_base: "https://integrate.api.nvidia.com/v1".into(),
            default_model: "nvidia/nemotron-3-nano".into(),
        },
    ];
    app.overlay = OverlayKind::Providers;
    app.paint(&mut painter);
    let p3 = dir.join("04-providers.png");
    if let Err(e) = crate::tray_harness::write_png(&p3, painter.width(), painter.height(), painter.pixels()) {
        eprintln!("[wgpu-harness] failed writing {}: {e}", p3.display());
        return 1;
    }

    // 5. Settings, so the Appearance row is visible next to verbosity and the
    //    action buttons.
    app.overlay = OverlayKind::Settings;
    app.paint(&mut painter);
    let p4 = dir.join("05-settings.png");
    if let Err(e) = crate::tray_harness::write_png(&p4, painter.width(), painter.height(), painter.pixels()) {
        eprintln!("[wgpu-harness] failed writing {}: {e}", p4.display());
        return 1;
    }

    // 6-8. The theme picker, and what a click does to the frame.
    app.overlay = OverlayKind::ThemePicker;
    app.theme_picker_idx = 0;
    app.paint(&mut painter);
    let p5 = dir.join("06-theme-picker-dark.png");
    if let Err(e) = crate::tray_harness::write_png(&p5, painter.width(), painter.height(), painter.pixels()) {
        eprintln!("[wgpu-harness] failed writing {}: {e}", p5.display());
        return 1;
    }

    // Apply a theme the way a click does, then repaint without the overlay:
    // that frame is the proof the picker path changes the palette (and, since
    // the command queue is never drained here, it also proves the local write
    // is what paints - the persistence arm is unit-tested).
    let before_count = app.pending_cmds.len();
    app.apply_theme_at(1);
    let queued = app.pending_cmds.len() - before_count;
    app.overlay = OverlayKind::None;
    app.paint(&mut painter);
    let p6 = dir.join("07-theme-applied-sepia.png");
    if let Err(e) = crate::tray_harness::write_png(&p6, painter.width(), painter.height(), painter.pixels()) {
        eprintln!("[wgpu-harness] failed writing {}: {e}", p6.display());
        return 1;
    }
    app.apply_theme_at(6);
    app.overlay = OverlayKind::ThemePicker;
    app.paint(&mut painter);
    let p7 = dir.join("08-theme-picker-light.png");
    if let Err(e) = crate::tray_harness::write_png(&p7, painter.width(), painter.height(), painter.pixels()) {
        eprintln!("[wgpu-harness] failed writing {}: {e}", p7.display());
        return 1;
    }

    // And the same applied theme with the overlay CLOSED, which is the clean
    // pixel proof: no scrim over the surface, the base colour is the theme's.
    app.overlay = OverlayKind::None;
    app.paint(&mut painter);
    let p8 = dir.join("09-theme-applied-light.png");
    if let Err(e) = crate::tray_harness::write_png(&p8, painter.width(), painter.height(), painter.pixels()) {
        eprintln!("[wgpu-harness] failed writing {}: {e}", p8.display());
        return 1;
    }

    println!(
        "[wgpu-harness] wrote {}, {}, {}, {}, {}, {}, {}, {}, {}",
        p0.display(), p1.display(), p2.display(), p3.display(), p4.display(), p5.display(), p6.display(), p7.display(), p8.display()
    );
    println!("[wgpu-harness] theme picker queued {queued} config write(s)");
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
                delta: "## Done\n\nAdded support for `prompt_cache_hit_tokens` and `cache_read_input_tokens`."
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
        assert!(painter.count_rgb(ThemeTokens::DARK.accent_green) > 0);
        assert!(painter.count_rgb(ThemeTokens::DARK.text_primary) > 0);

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
            Some(WorkspaceCmd::SendPrompt {
                    session_id,
                    content,
                    mode,
                    ..
                }) if session_id == "ses_1"
                    && content == "/goal ship native wgpu"
                    && mode == "queue"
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

    /// A routed skill is thinking, not an announcement: it folds into the
    /// activity group as ONE line (the latest pick updates it), and an
    /// explicit /slash directive keeps its banner.
    ///
    /// The distinction is the router's marker in the args, never "args starts
    /// with auto": `/code auto fix` is an explicit command whose args the
    /// operator wrote, and the old prefix guess folded it as thinking.
    #[test]
    fn a_routed_skill_folds_into_the_activity_group() {
        let mut app = WorkspaceApp::new();
        for label in ["commit skill", "review skill"] {
            app.apply_event(
                HarnessEvent::SystemCommand {
                    turn_id: 1,
                    command: label.split(' ').next().unwrap_or("skill").into(),
                    args: format!("{} 85%", crate::state::AUTO_ROUTED_SKILL_MARKER),
                    icon: "skill".into(),
                    label: label.into(),
                    timestamp: "t".into(),
                },
                false,
            );
        }
        assert_eq!(
            app.items
                .iter()
                .filter(|i| matches!(i, TranscriptItem::SystemBanner { .. }))
                .count(),
            0,
            "a routed skill painted a banner row"
        );
        let lines: Vec<&String> = app
            .items
            .iter()
            .filter_map(|i| match i {
                TranscriptItem::ActivityGroup { routed_skill, .. } => routed_skill.as_ref(),
                _ => None,
            })
            .collect();
        assert_eq!(lines.len(), 1, "a routed skill minted a second activity row");
        assert_eq!(
            lines[0].as_str(),
            "thinking · routed skill: review skill (85%)",
            "the latest routed skill is not the one line"
        );
        // The ladder names the routed skill while it is the latest thought...
        assert_eq!(
            format_activity_summary(true, "", Some(lines[0].as_str()), &[], false),
            "thinking · routed skill: review skill (85%)"
        );
        // ...and hands over to the reasoning once the model thinks again.
        assert_eq!(
            format_activity_summary(true, "checking the parser", Some(lines[0].as_str()), &[], false),
            "checking the parser"
        );

        app.apply_event(
            HarnessEvent::SystemCommand {
                turn_id: 1,
                command: "goal".into(),
                args: String::new(),
                icon: "goal".into(),
                label: "Goal".into(),
                timestamp: "t".into(),
            },
            false,
        );
        // An explicit skill command whose args start with "auto" is still the
        // operator's own directive, not router output.
        app.apply_event(
            HarnessEvent::SystemCommand {
                turn_id: 1,
                command: "code".into(),
                args: "auto fix the parser".into(),
                icon: "skill".into(),
                label: "Skill: code".into(),
                timestamp: "t".into(),
            },
            false,
        );
        assert_eq!(
            app.items
                .iter()
                .filter(|i| matches!(i, TranscriptItem::SystemBanner { .. }))
                .count(),
            2,
            "an explicit /slash directive lost its banner"
        );
    }

    /// The ask names the call in one line: tool + the argument that matters,
    /// with browser_ui reading action + target. The payload itself is only ever
    /// the disclosure - the line stays bounded.
    #[test]
    fn permission_action_names_the_call_and_bounds_the_line() {
        let args = serde_json::json!({
            "url": "https://example.com/a/very/long/path/testgun.html",
            "action": "navigate",
            "timeout": 30,
        });
        let action = permission_action("browser_ui", &args);
        assert!(
            action.starts_with("browser_ui navigate https://"),
            "the action does not name the tool and target: {action}"
        );
        assert!(action.chars().count() <= 88, "the action line is unbounded: {action}");
        assert_eq!(
            permission_action("bash", &serde_json::json!({ "command": "cargo test --lib" })),
            "bash cargo test --lib"
        );
    }

    #[test]
    fn welcome_starter_cards_and_shape_cache_work_with_bounded_ram() {
        let mut welcome = WorkspaceApp::new();
        let mut painter = Painter::new(WORKSPACE_WIDTH as u32, WORKSPACE_HEIGHT as u32, 1.0);
        welcome.paint(&mut painter);
        let starter_hit = welcome
            .hits
            .iter()
            .find(|(_, id)| matches!(id, WsHit::StarterPrompt(0)))
            .map(|(r, _)| (r.x + 12.0, r.y + 12.0))
            .expect("starter prompt hit target");
        assert!(welcome.handle_click(starter_hit.0, starter_hit.1));
        assert!(matches!(
            welcome.pending_cmds.last(),
            Some(WorkspaceCmd::CreateAndSelect { initial_prompt: Some(_) })
        ));

        // Repaint same frame and confirm shape cache hit rate & pixel buffer RAM cap
        let mut app = sample_app();
        app.paint(&mut painter);
        let first_misses = app.last_shape_misses;
        app.paint(&mut painter);
        assert!(
            app.last_shape_hits > 0 && app.last_shape_misses == first_misses,
            "second paint should reuse cached shapes: hits={} misses={}",
            app.last_shape_hits,
            app.last_shape_misses
        );
        assert!(app.last_painter_bytes <= 1280 * 800 * 4);
    }

    /// A spawned subagent and a created artifact must reach the native window.
    ///
    /// `apply_event` used to end in `_ => {}`, which silently discarded thirteen
    /// event variants - including every subagent lifecycle event, `ArtifactCreated`
    /// and `QueueUpdated`. The consequence was not a missing cosmetic: an operator
    /// watching an orchestrator delegate six workers saw the main thread only, with
    /// no way to tell what had been spawned or whether it finished. This is the
    /// regression guard for that: the events go in, the state comes out.
    #[test]
    fn subagent_and_artifact_events_reach_the_native_window() {
        let mut app = WorkspaceApp::new();

        // A swarm runs: one orchestrator spawns two workers.
        app.apply_event(
            HarnessEvent::SubagentSpawned {
                subagent_id: "sub_a".into(),
                role: "researcher".into(),
                task: "Audit the compaction prefix for cache stability".into(),
                parent_id: Some("main".into()),
            },
            false,
        );
        app.apply_event(
            HarnessEvent::SubagentSpawned {
                subagent_id: "sub_b".into(),
                role: "reviewer".into(),
                task: "Verify the fix holds at 256k context".into(),
                parent_id: Some("main".into()),
            },
            false,
        );
        assert_eq!(app.subagents.len(), 2, "both spawned workers must appear in the Swarm tab");
        assert_eq!(app.subagents[0].role, "researcher");
        assert!(
            app.subagents[0].task.contains("compaction"),
            "the task line must survive, truncated: {:?}",
            app.subagents[0].task
        );

        // One updates, one finishes. The status must move, not overwrite the row.
        app.apply_event(
            HarnessEvent::SubagentUpdate {
                subagent_id: "sub_a".into(),
                role: "researcher".into(),
                status: "running".into(),
                delta_kind: "reasoning".into(),
                content: "reading files".into(),
            },
            false,
        );
        assert_eq!(app.subagents[0].status, "running", "an update must move the row's status");
        assert_eq!(app.subagents.len(), 2, "an update must not duplicate the row");

        app.apply_event(
            HarnessEvent::SubagentCompleted {
                subagent_id: "sub_a".into(),
                role: "researcher".into(),
                success: true,
                summary: "Found three prefix-stability regressions in the runner".into(),
                duration_secs: 41.7,
            },
            false,
        );
        assert_eq!(app.subagents[0].status, "done");
        assert_eq!(app.subagents[0].success, Some(true));
        assert_eq!(app.subagents[0].duration_secs, 41.7);
        assert!(
            app.subagents[0].summary.contains("prefix-stability"),
            "the completion summary must reach the row: {:?}",
            app.subagents[0].summary
        );
        // The other worker is untouched.
        assert_eq!(app.subagents[1].status, "spawned");
        assert_eq!(app.subagents[1].success, None);

        // An artifact is created: a row AND a line in the transcript, because an
        // artifact is something the operator should see in the flow of the turn.
        app.apply_event(
            HarnessEvent::ArtifactCreated {
                id: "art_1".into(),
                title: "Compaction audit".into(),
                kind: "report".into(),
                path: ".harness/artifacts/audit.md".into(),
                preview: "Three regressions, all in the runner's own injection".into(),
            },
            false,
        );
        assert_eq!(app.artifacts.len(), 1, "the artifact must reach the native window");
        assert_eq!(app.artifacts[0].kind, "report");
        assert_eq!(app.artifacts[0].path, ".harness/artifacts/audit.md");
        let notice = app
            .items
            .iter()
            .any(|i| matches!(i, TranscriptItem::Notice { text, .. } if text.contains("Compaction audit")));
        assert!(notice, "an artifact must also be announced in the transcript");

        // And replaying the same events must not duplicate any of it: the history
        // replay sends every stored event again on session open.
        let before = (app.subagents.len(), app.artifacts.len());
        app.apply_event(
            HarnessEvent::SubagentSpawned {
                subagent_id: "sub_a".into(),
                role: "researcher".into(),
                task: "Audit the compaction prefix for cache stability".into(),
                parent_id: Some("main".into()),
            },
            true,
        );
        assert_eq!(
            (app.subagents.len(), app.artifacts.len()),
            before,
            "a replay must not duplicate a row it already drew"
        );
    }

    /// The queue, the swarm board and a browser snapshot must all land too.
    ///
    /// Each of these was in the same dropped set. They are checked together
    /// because they share the reason they were invisible: the catch-all.
    #[test]
    fn queue_swarm_and_browser_events_reach_the_native_window() {
        let mut app = WorkspaceApp::new();

        app.apply_event(
            HarnessEvent::PromptQueued {
                queue_id: "q1".into(),
                content: "then run the tests".into(),
                position: 1,
            },
            false,
        );
        app.apply_event(
            HarnessEvent::PromptQueued {
                queue_id: "q2".into(),
                content: "and write the changelog".into(),
                position: 2,
            },
            false,
        );
        assert_eq!(app.queue.len(), 2, "a queued prompt must be visible while it waits");
        assert_eq!(app.queue[0].queue_id, "q1", "the tray must be in position order");

        // The authoritative rebuild, which is what the web console uses too. The payload
        // is `QueuedPrompt` serialized straight to JSON by `queue_to_json_values`
        // (src/web/handlers.rs:564-569), so the id field is `id` and there is NO
        // `position` - the array order is the order. The previous version of this
        // test sent `{"queue_id": ..., "position": ...}`, a shape the real server
        // never emits, which is why it passed while the tray rendered nothing.
        app.apply_event(
            HarnessEvent::QueueUpdated {
                queue: vec![
                    serde_json::json!({"id": "q1", "content": "run the tests", "created_at": "2026-12-07T16:00:00Z"}),
                    serde_json::json!({"id": "q2", "content": "and write the changelog", "created_at": "2026-12-07T16:00:01Z"}),
                ],
            },
            false,
        );
        assert_eq!(app.queue.len(), 2, "the server's own rows must populate the tray");
        assert_eq!(app.queue[0].queue_id, "q1", "array order is the order: no position field exists");
        assert_eq!(app.queue[0].position, 1, "position is 1-based for display, derived from the index");
        assert_eq!(app.queue[1].position, 2);
        // And a rebuild that carries FEWER rows must shrink it - which is the property
        // "the server's list wins" actually means. The old assertion here was
        // `len() == 1` with `queue_id == "q2"`, which only held because the delta
        // arm had been fed a fabricated payload and the rebuild dropped every row.
        app.apply_event(
            HarnessEvent::QueueUpdated {
                queue: vec![serde_json::json!({"id": "q2", "content": "and write the changelog", "created_at": "2026-12-07T16:00:01Z"})],
            },
            false,
        );
        assert_eq!(app.queue.len(), 1, "the server's own list must win over the delta");
        assert_eq!(app.queue[0].queue_id, "q2");
        assert_eq!(app.queue[0].position, 1, "renumbered from its own index, not the old position");

        app.apply_event(HarnessEvent::PromptDequeued { queue_id: "q2".into(), content: String::new(), mode: "queue".into() }, false);
        assert!(app.queue.is_empty(), "a dequeue must remove the row, not leave a husk");

        app.apply_event(
            HarnessEvent::SwarmBoardMessage {
                seq: 7,
                sender: "researcher".into(),
                target: Some("reviewer".into()),
                content: "The prefix regression is in the runner".into(),
                timestamp: "2026-12-07T11:04:32.4Z".into(),
            },
            false,
        );
        assert_eq!(app.swarm_board.len(), 1, "a board post must appear in the native Swarm tab");
        assert!(app.swarm_board[0].contains("researcher -> reviewer"));
        assert!(app.swarm_board[0].contains("prefix regression"));
        assert!(app.swarm_board[0].contains("11:04:32.4"), "the timestamp tail must be kept readable");
        assert_eq!(
            app.inspector_swarm.len(),
            1,
            "the inspector's own list must stay in step, or the tab is stale mid-turn"
        );

        app.apply_event(
            HarnessEvent::BrowserSnapshot {
                url: "http://127.0.0.1:8743/".into(),
                title: "Harness".into(),
                screenshot_url: Some("/api/artifacts/shot.png".into()),
                console_errors: vec!["one".into(), "two".into()],
                dom_summary: "A workspace with a modal and three buttons".into(),
            },
            false,
        );
        let b = app.last_browser.as_ref().expect("a browser snapshot must be kept");
        assert_eq!(b.console_errors, 2);
        assert_eq!(b.screenshot.as_deref(), Some("/api/artifacts/shot.png"));
        assert!(b.dom_summary.contains("workspace"));
    }

    /// A queued prompt must be PAINTED, not merely stored.
    ///
    /// The state test above proves the events land. This proves they reach the
    /// screen: with two prompts queued the surface must still paint without
    /// panicking, and the tray's own text must be in the draw list. A tray that
    /// exists in state and not in pixels is the same bug wearing a different hat.
    #[test]
    fn a_queued_prompt_is_painted_in_the_tray() {
        let mut app = sample_app();
        app.active_session_id = Some("ses_1".into());
        app.apply_event(
            HarnessEvent::UserMessage {
                turn_id: 1,
                content: "first".into(),
                attachments: Vec::new(),
                timestamp: "2026-12-07T11:00:00Z".into(),
            },
            false,
        );
        for (i, text) in ["run the tests", "write the changelog"].iter().enumerate() {
            app.apply_event(
                HarnessEvent::PromptQueued {
                    queue_id: format!("q{i}"),
                    content: (*text).into(),
                    position: i + 1,
                },
                false,
            );
        }
        assert_eq!(app.queue.len(), 2);

        // Paint with the tray present. This is the crash check: the tray is drawn
        // above a live composer, and a rect that escapes the window panics.
        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);
        assert!(!app.hits.is_empty());
    }

    /// A narrow window with a tray must not panic either. The tray grows upward
    /// from the composer and clamps at y>=120; on a short viewport that clamp is
    /// what keeps the rect inside the surface.
    #[test]
    fn a_queued_prompt_tray_survives_a_short_viewport() {
        let mut app = sample_app();
        app.active_session_id = Some("ses_1".into());
        app.apply_event(
            HarnessEvent::PromptQueued {
                queue_id: "q1".into(),
                content: "run the tests".into(),
                position: 1,
            },
            false,
        );
        app.apply_event(
            HarnessEvent::PromptQueued {
                queue_id: "q2".into(),
                content: "write the changelog".into(),
                position: 2,
            },
            false,
        );
        app.apply_event(
            HarnessEvent::PromptQueued {
                queue_id: "q3".into(),
                content: "push".into(),
                position: 3,
            },
            false,
        );
        for (w, h) in [(420u32, 320u32), (620, 420), (1280, 800), (1920, 1080)] {
            let mut painter = Painter::new(w, h, 1.0);
            app.paint(&mut painter);
            assert!(!app.hits.is_empty(), "{w}x{h} must still produce hit regions");
        }
    }

    /// The model picker must PAINT the catalogue, and a pick must reach the command
    /// queue as a model change.
    ///
    /// `OverlayKind::ModelPicker` was declared in `ui_infra` and had an empty
    /// paint arm, and the pill that should have opened it cycled reasoning effort
    /// instead - so the native window had no way to see the catalogue or choose a
    /// model at all. This is the guard: state, pixels, and the command that
    /// results from a click.
    #[test]
    fn the_model_picker_paints_the_catalogue_and_picking_dispatches_a_change() {
        let mut app = WorkspaceApp::new();
        app.overlay = OverlayKind::ModelPicker;
        app.model_catalog = vec![
            ModelGroup {
                name: "schizodev".into(),
                models: vec![
                    ModelRow {
                        id: "qwen4-35b-a3b".into(),
                        // Reported, so it is stated.
                        max_context_tokens: Some(262_144),
                        kind: "conversational".into(),
                    },
                    ModelRow {
                        id: "nemotron-3-nano".into(),
                        // NOT reported, so the row must say so rather than guess.
                        max_context_tokens: None,
                        kind: "unknown".into(),
                    },
                ],
            },
            ModelGroup {
                name: "local-vllm".into(),
                models: vec![ModelRow {
                    id: "llama-4-scout".into(),
                    max_context_tokens: Some(1_048_576),
                    kind: "unknown".into(),
                }],
            },
        ];

        // The highlight starts on the active model, which the picker resolves on
        // open - so set it before the overlay rather than after.
        app.model = "nemotron-3-nano".into();
        app.open_model_picker();
        assert_eq!(
            app.model_picker_idx, 1,
            "opening the picker must highlight the model already in use"
        );
        assert!(
            !app.model_catalog_loading,
            "an already-loaded catalogue must not re-fetch"
        );

        // Paint. This is the crash check and the pixel check.
        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);
        assert!(!app.hits.is_empty());

        // ...and a click on a row really dispatches that row's model. The
        // flattened order is schizodev's two models then local-vllm's one, so
        // index 2 is llama-4-scout.
        let row = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::PickModel(2)))
            .map(|(r, _)| *r)
            .expect("the third model row has a hit region");
        app.handle_click(row.x + 1.0, row.y + 1.0);
        assert!(
            app.pending_cmds
                .iter()
                .any(|c| matches!(c, WorkspaceCmd::SetModel(m) if m == "llama-4-scout")),
            "a click on a model row must dispatch that model"
        );
    }

    /// With no catalogue yet, the picker must say it is LOADING - not "no models",
    /// which would be a lie told while the request was in flight.
    #[test]
    fn an_empty_catalogue_while_loading_does_not_claim_there_are_no_models() {
        let mut app = WorkspaceApp::new();
        app.overlay = OverlayKind::ModelPicker;
        app.model_catalog = Vec::new();
        // Before the fetch lands: the honest label is "Loading…".
        app.model_catalog_loading = true;
        assert_eq!(count_draws_with(&mut app, "Loading models…"), 1);
        assert_eq!(count_draws_with(&mut app, "No models listed"), 0);
        // And once the (empty) answer lands the flag clears, so the label becomes
        // the truthful "no models" rather than a spinner that never stops.
        app.model_catalog_loading = false;
        assert_eq!(count_draws_with(&mut app, "No models listed"), 1);
        assert_eq!(count_draws_with(&mut app, "Loading models…"), 0);
    }

    /// The flattened catalogue drops auxiliary rows - embeddings and
    /// generators cannot hold a turn - except the model currently in use,
    /// which stays reachable so it can be changed. `unknown` stays listed,
    /// exactly as the server keeps it selectable.
    #[test]
    fn the_native_catalogue_drops_auxiliary_except_the_current_model() {
        let row = |id: &str, kind: &str| ModelRow {
            id: id.into(),
            max_context_tokens: None,
            kind: kind.into(),
        };
        let mut app = WorkspaceApp::new();
        app.model_catalog = vec![
            ModelGroup {
                name: "p1".into(),
                models: vec![
                    row("alpha-chat", "conversational"),
                    row("nv-embed", "auxiliary"),
                    row("mystery-model", "unknown"),
                ],
            },
            ModelGroup {
                name: "p2".into(),
                models: vec![row("seedance-1.0", "auxiliary")],
            },
        ];

        app.model = "alpha-chat".into();
        let ids: Vec<&str> = app.flat_models().iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["alpha-chat", "mystery-model"],
            "auxiliary rows drop, conversational and unknown stay"
        );

        // And the model in use is never hidden, even when it is auxiliary.
        app.model = "seedance-1.0".into();
        let ids: Vec<&str> = app.flat_models().iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["alpha-chat", "mystery-model", "seedance-1.0"],
            "the current model stays visible whatever its kind"
        );
    }

    /// The context-window label shortens for a 100px pill.
    ///
    /// `262144` must read "262k", not "262.1k" and not the raw number - a pill
    /// with a 7-digit number in it is not a pill.
    #[test]
    fn a_context_window_shortens_for_a_pill_label() {
        assert_eq!(WorkspaceApp::format_ctx_short(262_144), "262k");
        assert_eq!(WorkspaceApp::format_ctx_short(128_000), "128k");
        assert_eq!(WorkspaceApp::format_ctx_short(1_048_576), "1M");
        assert_eq!(WorkspaceApp::format_ctx_short(0), "0k");
    }

    /// The picker must be drivable by KEYBOARD, not only by mouse: every click on
    /// this surface has a keystroke that does the same thing.
    #[test]
    fn the_model_picker_is_driven_by_arrow_keys_and_enter() {
        let mut app = WorkspaceApp::new();
        app.model_catalog = vec![ModelGroup {
            name: "schizodev".into(),
            models: vec![
                ModelRow { id: "alpha".into(), max_context_tokens: Some(128_000), kind: "unknown".into() },
                ModelRow { id: "beta".into(), max_context_tokens: None, kind: "unknown".into() },
                ModelRow { id: "gamma".into(), max_context_tokens: Some(1_048_576), kind: "unknown".into() },
            ],
        }];
        app.model = "beta".into();
        app.open_model_picker();
        assert_eq!(app.model_picker_idx, 1, "opens on the active model");

        // Arrow keys move the highlight and clamp at both ends. Tested BEFORE
        // Enter, because Enter closes the picker - which is correct behaviour and
        // is why a naive test that presses Enter first then arrows sees the arrows
        // fall through to the generic scroll arm and the highlight not move.
        app.handle_key(None, Some(NamedKey::ArrowDown));
        assert_eq!(app.model_picker_idx, 2, "ArrowDown moves the highlight down");
        app.handle_key(None, Some(NamedKey::ArrowUp));
        assert_eq!(app.model_picker_idx, 1, "ArrowUp moves it back");
        app.handle_key(None, Some(NamedKey::ArrowUp));
        app.handle_key(None, Some(NamedKey::ArrowUp));
        assert_eq!(app.model_picker_idx, 0, "the highlight clamps at the first row, it does not wrap");
        // And Down past the end clamps rather than overflowing.
        for _ in 0..8 {
            app.handle_key(None, Some(NamedKey::ArrowDown));
        }
        assert_eq!(app.model_picker_idx, 2, "the highlight clamps at the last row");

        // Enter dispatches a change for THE ROW THAT IS HIGHLIGHTED, and the
        // picker closes - it has done its job.
        app.handle_key(None, Some(NamedKey::Enter));
        let sent = app
            .pending_cmds
            .iter()
            .any(|c| matches!(c, WorkspaceCmd::SetModel(m) if m == "gamma"));
        assert!(sent, "Enter must dispatch SetModel for the highlighted row, not the active one");
        assert_eq!(
            app.overlay,
            OverlayKind::None,
            "a pick that succeeded closes the picker"
        );
    }

    /// No hit region may escape the window, at any viewport.
    ///
    /// A rect computed from a layout value the layout no longer holds is
    /// invisible in code review and obvious on screen: a control that is off the
    /// edge cannot be clicked, and one that overlaps another steals its clicks.
    /// This paints at the sizes the window actually runs at and checks every
    /// region the painter produced.
    #[test]
    fn no_hit_region_escapes_the_window_at_any_viewport() {
        let sizes = [(420u32, 320u32), (620, 420), (900, 600), (1280, 800), (1920, 1080)];
        for (w, h) in sizes {
            let mut app = sample_app();
            // Populate every surface that paints its own regions, so this is not
            // only the default state.
            app.active_session_id = Some("ses_1".into());
            app.overlay = OverlayKind::None;
            app.queue = vec![
                QueueRow { queue_id: "q1".into(), content: "run the tests".into(), position: 1 },
                QueueRow { queue_id: "q2".into(), content: "write the changelog".into(), position: 2 },
            ];
            app.inspector_open = true;

            let mut painter = Painter::new(w, h, 1.0);
            app.paint(&mut painter);

            let pw = painter.width() as f32;
            let ph = painter.height() as f32;
            for (r, hit) in &app.hits {
                let inside = r.x >= -0.5 && r.y >= -0.5 && r.x + r.w <= pw + 0.5 && r.y + r.h <= ph + 0.5;
                assert!(
                    inside,
                    "at {w}x{h}, a {hit:?} region escaped the window: \
                     x={} y={} w={} h={} (window {pw}x{ph})",
                    r.x, r.y, r.w, r.h
                );
                assert!(r.w > 0.0 && r.h > 0.0, "at {w}x{h}, a {hit:?} region has no area");
            }
            assert!(!app.hits.is_empty(), "at {w}x{h} nothing was hit-testable");
        }
    }

    /// The queue tray must never cover the composer.
    ///
    /// It grows upward from the composer's top edge and clamps at y >= 120. On a
    /// SHORT viewport that clamp is the only thing keeping it inside the window -
    /// and if the clamp ever lands below the composer's top, the tray covers the
    /// field the operator types into.
    #[test]
    fn the_queue_tray_never_covers_the_composer() {
        for (w, h) in [(420u32, 320u32), (620, 420), (1280, 800)] {
            let mut app = sample_app();
            app.active_session_id = Some("ses_1".into());
            app.queue = vec![QueueRow {
                queue_id: "q1".into(),
                content: "run the tests".into(),
                position: 1,
            }];
            app.inspector_open = false;

            let mut painter = Painter::new(w, h, 1.0);
            app.paint(&mut painter);

            let tray = app.hits.iter().find(|(_, hit)| matches!(hit, WsHit::QueueTray)).map(|(r, _)| *r);
            let composer = app.hits.iter().find(|(_, hit)| matches!(hit, WsHit::ComposerBox)).map(|(r, _)| *r);
            // Assert both were FOUND before asserting anything about their
            // relationship. A test that silently passes because a region it
            // expected to exist does not is worse than no test.
            assert!(tray.is_some(), "at {w}x{h} the queue tray must be hit-testable");
            assert!(composer.is_some(), "at {w}x{h} the composer must be hit-testable");
            if let (Some(tray), Some(composer)) = (tray, composer) {
                assert!(
                    tray.y + tray.h <= composer.y + 0.5,
                    "at {w}x{h} the queue tray (bottom {}, {}) overlaps the composer (top {}): \
                     the tray covers the text field",
                    tray.y + tray.h,
                    tray.h,
                    composer.y
                );
            }
        }
    }

    /// The approval dock follows the same rule as the queue tray: the ask is
    /// painted above the composer, never in the transcript it would scroll
    /// away from, and never over the input it exists to unblock. Two pending
    /// asks stack newest-first and stay independently answerable.
    #[test]
    fn a_pending_permission_is_docked_above_the_composer() {
        for (w, h) in [(420u32, 320u32), (620, 420), (1280, 800)] {
            let mut app = sample_app();
            app.inspector_open = false;
            app.items.clear();
            app.items.push(TranscriptItem::Assistant {
                turn_id: Some(1),
                text: "before the ask".into(),
            });
            let mut painter = Painter::new(w, h, 1.0);
            app.paint(&mut painter);
            let stream_before = app.last_max_stream_scroll;

            for (id, tool) in [("p1", "bash"), ("p2", "edit_file")] {
                app.items.push(TranscriptItem::Permission {
                    perm_id: id.into(),
                    tool: tool.into(),
                    description: "run cargo test".into(),
                    action: format!("{tool} run cargo test"),
                    args: "{\n  \"command\": \"cargo test\"\n}".into(),
                    args_expanded: false,
                    args_scroll: 0,
                    decided: None,
                    always_allow: false,
                    reason: None,
                });
            }
            let mut painter = Painter::new(w, h, 1.0);
            app.paint(&mut painter);

            // The ask reads as one line - "Agent request {action}" - with no
            // headline and none of the old request-permission wording.
            assert!(
                app.last_drawn_texts.iter().any(|t| t == "Agent request bash run cargo test"),
                "at {w}x{h} the dock ask does not read `Agent request {{action}}`: {:?}",
                app.last_drawn_texts
            );
            assert!(
                !app.last_drawn_texts
                    .iter()
                    .any(|t| t.contains("Waiting for approval") || t.contains("Request permission for")),
                "at {w}x{h} the old headline wording survives: {:?}",
                app.last_drawn_texts
            );

            // Not a transcript row: a docked ask must not grow the stream.
            assert_eq!(
                app.last_max_stream_scroll, stream_before,
                "at {w}x{h} a pending ask took a row in the transcript"
            );
            let rect_of = |id: &str| {
                app.hits
                    .iter()
                    .find(|(_, hit)| matches!(hit, WsHit::PermApprove { perm_id, always: false } if perm_id == id))
                    .map(|(r, _)| *r)
            };
            // Both asks are independently answerable from the dock...
            for id in ["p1", "p2"] {
                let r = rect_of(id).unwrap_or_else(|| panic!("at {w}x{h} {id} has no Approve in the dock"));
                assert!(
                    r.x >= 0.0 && r.y >= 0.0 && r.x + r.w <= w as f32 && r.y + r.h <= h as f32,
                    "at {w}x{h} the {id} action escapes the window: {r:?}"
                );
            }
            // ...on the ask row itself: the payload chevron and the Approve
            // button share a vertical centre, so the decisions did not drop
            // below the text again.
            let toggle = app
                .hits
                .iter()
                .find(|(_, h)| matches!(h, WsHit::PermToggleArgs(id) if id == "p1"))
                .map(|(r, _)| *r)
                .expect("the payload chevron is missing from the dock");
            if let Some(approve) = rect_of("p1") {
                let ac = approve.y + approve.h * 0.5;
                let tc = toggle.y + toggle.h * 0.5;
                assert!(
                    (ac - tc).abs() < 1.0,
                    "at {w}x{h} the decisions are not on the ask row: approve {approve:?}, toggle {toggle:?}"
                );
            }
            // ...newest first...
            if let (Some(newest), Some(oldest)) = (rect_of("p2"), rect_of("p1")) {
                assert!(newest.y < oldest.y, "at {w}x{h} the newest ask is not first");
            }
            // ...and the dock stays above the composer.
            let composer = app
                .hits
                .iter()
                .find(|(_, hit)| matches!(hit, WsHit::ComposerBox))
                .map(|(r, _)| *r)
                .expect("the composer is hit-testable");
            if let Some(oldest) = rect_of("p1") {
                assert!(
                    oldest.y + oldest.h <= composer.y + 0.5,
                    "at {w}x{h} the permission dock overlaps the composer"
                );
            }
        }
    }

    /// A mode-switch ask docks like a permission: one card, one Approve and one
    /// Deny on the row, inside the window and above the composer. Deciding it
    /// retires the live controls, paints the compact record, and raises the
    /// MODIFY indicator.
    #[test]
    fn a_pending_mode_switch_is_docked_and_answerable() {
        for (w, h) in [(420u32, 320u32), (620, 420), (1280, 800)] {
            let mut app = sample_app();
            app.inspector_open = false;
            app.items.clear();
            app.items.push(TranscriptItem::ModeSwitch {
                request_id: "mode_1".into(),
                target_mode: "modify".into(),
                reason: "need a helper tool".into(),
                decided: None,
                applied_mode: String::new(),
            });
            let mut painter = Painter::new(w, h, 1.0);
            app.paint(&mut painter);

            assert!(
                app.last_drawn_texts
                    .iter()
                    .any(|t| t.contains("Agent request mode switch -> Modify")),
                "at {w}x{h} the ask does not name the target: {:?}",
                app.last_drawn_texts
            );
            let hit_of = |app: &WorkspaceApp, want_approve: bool| -> Option<Rect> {
                app.hits
                    .iter()
                    .find(|(_, hit)| match hit {
                        WsHit::ModeSwitchApprove(id) if want_approve => id == "mode_1",
                        WsHit::ModeSwitchDeny(id) if !want_approve => id == "mode_1",
                        _ => false,
                    })
                    .map(|(r, _)| *r)
            };
            let approve = hit_of(&app, true).unwrap_or_else(|| panic!("at {w}x{h} no Approve"));
            let deny = hit_of(&app, false).unwrap_or_else(|| panic!("at {w}x{h} no Deny"));
            for r in [approve, deny] {
                assert!(
                    r.x >= 0.0 && r.y >= 0.0 && r.x + r.w <= w as f32 && r.y + r.h <= h as f32,
                    "at {w}x{h} a mode-switch action escapes the window: {r:?}"
                );
            }
            let composer = app
                .hits
                .iter()
                .find(|(_, hit)| matches!(hit, WsHit::ComposerBox))
                .map(|(r, _)| *r)
                .expect("the composer is hit-testable");
            assert!(
                approve.y + approve.h <= composer.y + 0.5,
                "at {w}x{h} the mode-switch dock overlaps the composer"
            );
            assert_eq!(
                app.hits
                    .iter()
                    .filter(|(_, hit)| matches!(hit, WsHit::ModeSwitchApprove(_)))
                    .count(),
                1,
                "at {w}x{h} the ask carries more than one Approve"
            );

            app.handle_click(approve.x + approve.w * 0.5, approve.y + approve.h * 0.5);
            assert!(
                app.pending_cmds.iter().any(|c| matches!(
                    c,
                    WorkspaceCmd::DecideModeSwitch { request_id, approved: true, .. }
                        if request_id == "mode_1"
                )),
                "the Approve hit must dispatch the decision"
            );

            let mut painter = Painter::new(w, h, 1.0);
            app.paint(&mut painter);
            assert_eq!(
                app.hits
                    .iter()
                    .filter(|(_, hit)| matches!(
                        hit,
                        WsHit::ModeSwitchApprove(_) | WsHit::ModeSwitchDeny(_)
                    ))
                    .count(),
                0,
                "at {w}x{h} a decided switch still paints live buttons"
            );
            assert!(
                app.last_drawn_texts
                    .iter()
                    .any(|t| t.contains("Mode switch approved - Modify")),
                "at {w}x{h} the decided switch has no compact record: {:?}",
                app.last_drawn_texts
            );
            assert!(
                app.last_drawn_texts.iter().any(|t| t == "MODIFY"),
                "at {w}x{h} the MODIFY indicator did not appear: {:?}",
                app.last_drawn_texts
            );
        }
    }

    /// The ask must be readable IN FULL before it is answered. PermissionRequested
    /// arrives before ToolCallStarted, so at decision time this card is the only
    /// surface that holds the payload: the compact line names the call, and the
    /// disclosure carries the whole pretty-printed arguments, wrapped and
    /// scrollable - while each action still has exactly one decision.
    #[test]
    fn a_permission_disclosure_holds_the_full_payload_and_one_decision_per_action() {
        let mut app = sample_app();
        app.items.clear();
        let long_command = format!("cargo test --all-targets -- --nocapture {}", "x".repeat(400));
        let args = serde_json::json!({ "command": long_command, "timeout": 30 });
        app.apply_event(
            HarnessEvent::PermissionRequested {
                perm_id: "p1".into(),
                session_id: "s1".into(),
                tool: "bash".into(),
                description: "run the tests".into(),
                args,
                subagent_id: None,
                subagent_role: None,
            },
            false,
        );

        let stored_args = app
            .items
            .iter()
            .find_map(|i| match i {
                TranscriptItem::Permission { args, .. } => Some(args.clone()),
                _ => None,
            })
            .expect("the ask is not in the transcript");
        // The card source holds the whole payload, not just the action line.
        assert!(stored_args.contains(&"x".repeat(400)), "the disclosure truncated the payload");
        assert!(stored_args.contains('\n'), "the payload is not pretty-printed");
        assert!(stored_args.contains("\"timeout\": 30"), "a second argument was dropped");

        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);
        for approve in [false, true] {
            let n = app
                .hits
                .iter()
                .filter(|(_, h)| matches!(h, WsHit::PermApprove { perm_id, always } if perm_id == "p1" && *always == approve))
                .count();
            assert_eq!(n, 1, "the ask carries {n} approve hits, not one");
        }
        assert_eq!(
            app.hits.iter().filter(|(_, h)| matches!(h, WsHit::PermDeny(id) if id == "p1")).count(),
            1,
            "the ask carries more than one deny"
        );

        let toggle = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::PermToggleArgs(id) if id == "p1"))
            .map(|(r, _)| *r)
            .expect("the full-argument disclosure has no toggle");
        app.handle_click(toggle.x + toggle.w * 0.5, toggle.y + toggle.h * 0.5);
        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);
        let (_, box_r, total_h) = app
            .perm_args_view
            .clone()
            .expect("an open disclosure did not register its scroll box");
        assert!(
            total_h > box_r.h,
            "the test payload must overflow the box to prove it scrolls"
        );

        app.update_hover(box_r.x + box_r.w * 0.5, box_r.y + box_r.h * 0.5);
        app.handle_wheel(MouseScrollDelta::LineDelta(0.0, -3.0));
        let scrolled = app
            .items
            .iter()
            .find_map(|i| match i {
                TranscriptItem::Permission { args_scroll, .. } => Some(*args_scroll),
                _ => None,
            })
            .unwrap_or(0);
        assert!(scrolled > 0, "a wheel over the open payload did not scroll it");
    }

    /// A full dock is not a lost ask.
    ///
    /// The dock shows at most two (one on a short viewport). The stream skips
    /// EXACTLY the ids the dock paints and keeps the overflow - so with three
    /// pending requests the oldest must still have its own Approve/Deny in the
    /// transcript. A stream that skipped every pending permission would make
    /// the third unanswerable while the agent stayed blocked on it.
    #[test]
    fn an_ask_over_the_docks_capacity_stays_answerable_in_the_stream() {
        let mut app = sample_app();
        app.items.clear();
        for id in ["p1", "p2", "p3"] {
            app.items.push(TranscriptItem::Permission {
                perm_id: id.into(),
                tool: "bash".into(),
                description: "run cargo test".into(),
                action: "bash run cargo test".into(),
                args: "{\"command\":\"cargo test\"}".into(),
                args_expanded: false,
                args_scroll: 0,
                decided: None,
                always_allow: false,
                reason: None,
            });
        }
        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);
        for id in ["p1", "p2", "p3"] {
            assert!(
                app.hits.iter().any(|(_, h)| matches!(h, WsHit::PermApprove { perm_id, .. } if perm_id == id)),
                "{id} has no Approve anywhere: the dock overflow was dropped from the stream"
            );
        }
    }

    /// A message that is ONLY an attachment must not vanish from the transcript.
    ///
    /// The server allows empty content with attachments - the guard in
    /// `send_session_message` permits it and only invents a placeholder prompt for
    /// the runner. `apply_event` used to drop the field with `..` and guard the row
    /// on `!content.trim().is_empty()`, so such a message rendered as NOTHING: not
    /// shown, not a placeholder, gone. This is the same silent-drop class as the
    /// thirteen event variants fixed in wave 44, found in the same place.
    #[test]
    fn an_attachment_only_message_is_not_lost() {
        let mut app = WorkspaceApp::new();
        app.apply_event(
            HarnessEvent::UserMessage {
                turn_id: 1,
                content: String::new(),
                attachments: vec![crate::engine::context::ChatAttachment {
                    kind: "image".into(),
                    name: "screenshot.png".into(),
                    mime_type: "image/png".into(),
                    size_bytes: 204_800,
                    data_url: Some("data:image/png;base64,AAAA".into()),
                    text_content: None,
                }],
                timestamp: "2026-12-07T16:00:00Z".into(),
            },
            false,
        );
        assert_eq!(app.items.len(), 1, "an attachment-only message must produce a row");
        let row = app.items.iter().find(|i| matches!(i, TranscriptItem::User { .. }));
        assert!(row.is_some(), "the row must be a User item, not dropped");
        if let Some(TranscriptItem::User { attachments, text, .. }) = row {
            assert_eq!(attachments.len(), 1);
            assert_eq!(attachments[0].name, "screenshot.png");
            assert_eq!(attachments[0].size_bytes, 204_800);
            assert!(text.trim().is_empty(), "the text really is empty");
        }

        // And a message with BOTH text and an attachment keeps both.
        let mut app = WorkspaceApp::new();
        app.apply_event(
            HarnessEvent::UserMessage {
                turn_id: 2,
                content: "what is in this chart?".into(),
                attachments: vec![crate::engine::context::ChatAttachment {
                    kind: "image".into(),
                    name: "chart.png".into(),
                    mime_type: "image/png".into(),
                    size_bytes: 98_304,
                    data_url: None,
                    text_content: None,
                }],
                timestamp: "2026-12-07T16:01:00Z".into(),
            },
            false,
        );
        if let Some(TranscriptItem::User { text, attachments, .. }) = app.items.first() {
            assert_eq!(text, "what is in this chart?");
            assert_eq!(attachments.len(), 1);
        } else {
            panic!("a message with text and an attachment lost its row");
        }
    }

    /// A byte count shortens for a chip label.
    ///
    /// IEC units, not decimal: bytes are the one quantity here where KiB is what
    /// every file manager shows. (The context-window helper next door DOES use
    /// decimal, because model windows are quoted that way - the two are
    /// deliberately different and a comment says so at each.)
    #[test]
    fn a_byte_count_shortens_for_a_chip_label() {
        assert_eq!(WorkspaceApp::format_bytes(512), "512 B");
        assert_eq!(WorkspaceApp::format_bytes(1024), "1 KiB");
        assert_eq!(WorkspaceApp::format_bytes(204_800), "200 KiB");
        assert_eq!(WorkspaceApp::format_bytes(98_304), "96 KiB");
        assert_eq!(WorkspaceApp::format_bytes(1_048_576), "1 MiB");
        assert_eq!(WorkspaceApp::format_bytes(5_242_880), "5 MiB");
        // The carry: 1 MiB minus one byte rounded up to 1024.0 KiB, which used
        // to print "1024 KiB". An 18-input audit ran these exact boundaries.
        assert_eq!(WorkspaceApp::format_bytes(1024 * 1024 - 1), "1 MiB");
        assert_eq!(WorkspaceApp::format_bytes(1_048_525), "1 MiB");
        assert_eq!(WorkspaceApp::format_bytes(1_048_576), "1 MiB");
        assert_eq!(WorkspaceApp::format_bytes(999_999), "976.6 KiB");
        // The k branch truncates where the M branch rounds, so 1_048_000 stays
        // "1023.4 KiB" rather than becoming 1 MiB early.
        assert_eq!(WorkspaceApp::format_bytes(1_048_000), "1023.4 KiB");
    }

    /// A click on a model picker row must select THE ROW THAT WAS CLICKED, even after
    /// the list has scrolled.
    ///
    /// The paint loop used to iterate `.skip(scroll)` with a scroll-relative
    /// counter, so every row past the first visible page carried an index that was
    /// short by `model_picker_scroll`. The click handler resolves `.nth(idx)`
    /// against the ABSOLUTE list, so row 9 once scrolled dispatched the model at
    /// index 1. Nothing caught it because the unit test used three models and never
    /// scrolled - the bug only exists where the bug was not measured.
    ///
    /// It is caught here by asserting the hit regions carry indices that resolve
    /// to the same row the highlight is drawn on, which only holds if both use the
    /// absolute index.
    #[test]
    fn a_scrolled_model_picker_click_selects_the_row_that_was_clicked() {
        // Twelve models: enough that the list scrolls at 1280x800.
        let models: Vec<ModelRow> = (0..12)
            .map(|i| ModelRow {
                id: format!("model-{i:02}"),
                max_context_tokens: Some(128_000),
                kind: "unknown".into(),
            })
            .collect();
        let mut app = WorkspaceApp::new();
        app.model_catalog = vec![ModelGroup { name: "schizodev".into(), models }];
        app.model = "model-00".into();
        app.open_model_picker();
        assert_eq!(app.model_picker_idx, 0);

        // Scroll by eight, the amount ArrowDown triggers.
        for _ in 0..8 {
            app.handle_key(None, Some(NamedKey::ArrowDown));
        }
        assert_eq!(app.model_picker_idx, 8, "the highlight moved to the 9th row");
        assert!(app.model_picker_scroll > 0, "the list scrolled with it");

        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);

        // Every PickModel hit must resolve, through the same absolute walk the
        // handler uses, to a model that exists.
        let picks: Vec<usize> = app
            .hits
            .iter()
            .filter_map(|(_, h)| match h {
                WsHit::PickModel(i) => Some(*i),
                _ => None,
            })
            .collect();
        assert!(!picks.is_empty(), "the picker must push hit regions for its rows");
        let total = app.flat_models().len();
        for idx in &picks {
            assert!(
                *idx < total,
                "a PickModel hit carries index {idx} but the catalogue has {total} rows - \
                 the pushed index and the resolved list disagree"
            );
        }
        // The strong form: the hit pushed for a row must resolve, through the SAME walk
        // the click handler uses, to the model that row DISPLAYS. The weak form
        // (index < len) passes on the broken code, because a wrong-but-in-range
        // index is still in range. This is the assertion that actually pins the
        // bug: it only holds if the pushed index and the drawn row agree.
        let resolved: Vec<String> = picks
            .iter()
            .filter_map(|idx| app.flat_models().get(*idx).map(|m| m.id.clone()))
            .collect();
        assert!(
            resolved.contains(&"model-08".to_string()),
            "the highlighted row (model-08) must be clickable and resolve to itself; \
             the hits resolved to {resolved:?}"
        );
        // And the row the highlight is on must not resolve to a DIFFERENT model,
        // which is the precise off-by-scroll symptom.
        if let Some(pos) = picks.iter().position(|i| *i == 8) {
            assert_eq!(
                resolved[pos], "model-08",
                "the click on the highlighted row must select the highlighted model"
            );
        }
    }

    /// A spawned subagent must reach the SCREEN, not only the state.
    ///
    /// This is the test wave 44 needed and did not have. `apply_event` populated
    /// `subagents` correctly and the existing test asserted exactly that - so the
    /// suite was green while the Swarm tab rendered nothing, because
    /// `paint_inspector_drawer` read only `inspector_swarm`, which a fetch that
    /// returns nothing mid-turn feeds. State and pixels are different claims.
    ///
    /// It is caught here by counting the text draws the Swarm tab produces: a
    /// spawn with a role must add at least one row that names the role, which is
    /// only true if a painter reads the state.
    #[test]
    fn a_spawned_subagent_reaches_the_swarm_tab_on_screen() {
        let mut app = WorkspaceApp::new();
        app.active_session_id = Some("ses_1".into());
        app.inspector_open = true;
        app.inspector_tab = InspectorTab::Swarm;

        // Paint with nothing spawned: the tab must still produce a row (the
        // "run /swarm" hint), so the count below is meaningful rather than zero.
        let baseline = count_draws_with(&mut app, "Subagents (0):");
        assert_eq!(baseline, 0, "no subagents means no Subagents header");

        // Spawn one, complete it with a summary.
        app.apply_event(
            HarnessEvent::SubagentSpawned {
                subagent_id: "sub_a".into(),
                role: "researcher".into(),
                task: "Audit the compaction prefix".into(),
                parent_id: None,
            },
            false,
        );
        app.apply_event(
            HarnessEvent::SubagentCompleted {
                subagent_id: "sub_a".into(),
                role: "researcher".into(),
                success: true,
                summary: "Found three regressions in the runner".into(),
                duration_secs: 41.7,
            },
            false,
        );
        assert_eq!(app.subagents.len(), 1, "the state is populated");

        // Now the pixels must follow.
        let header = count_draws_with(&mut app, "Subagents (1):");
        assert_eq!(header, 1, "the Swarm tab must draw a subagents header");
        assert_eq!(count_draws_with(&mut app, "researcher"), 1, "the role must be drawn");
        assert_eq!(count_draws_with(&mut app, "[ok]"), 1, "the completion mark must be drawn");
        assert_eq!(count_draws_with(&mut app, "41.7s"), 1, "the duration must be drawn");
        assert_eq!(
            count_draws_with(&mut app, "Found three regressions"),
            1,
            "the summary must be drawn, not only stored"
        );
    }

    /// An artifact and a browser snapshot must reach the screen too.
    #[test]
    fn an_artifact_and_a_browser_snapshot_reach_the_swarm_tab() {
        let mut app = WorkspaceApp::new();
        app.active_session_id = Some("ses_1".into());
        app.inspector_open = true;
        app.inspector_tab = InspectorTab::Swarm;

        app.apply_event(
            HarnessEvent::ArtifactCreated {
                id: "art_1".into(),
                title: "Compaction audit".into(),
                kind: "report".into(),
                path: ".harness/artifacts/audit.md".into(),
                preview: String::new(),
            },
            false,
        );
        app.apply_event(
            HarnessEvent::BrowserSnapshot {
                url: "http://127.0.0.1:8743/".into(),
                title: "Harness".into(),
                screenshot_url: Some("/api/artifacts/shot.png".into()),
                console_errors: vec!["one".into(), "two".into()],
                dom_summary: "A workspace".into(),
            },
            false,
        );
        assert_eq!(app.artifacts.len(), 1, "the artifact state is populated");
        assert!(app.last_browser.is_some(), "the browser state is populated");

        // >= 1, not == 1: the artifact title legitimately appears TWICE — once in the
        // transcript notice `apply_event` pushes, once as a Swarm-tab row. Both are
        // correct, and asserting exactly once would fail on working code.
        assert!(count_draws_with(&mut app, "Artifacts (1):") >= 1, "the artifacts header must be drawn");
        assert!(count_draws_with(&mut app, "Compaction audit") >= 1, "the artifact title must be drawn");
        assert!(count_draws_with(&mut app, "Browser:") >= 1, "the browser section must be drawn");
        assert!(count_draws_with(&mut app, "2 console error(s)") >= 1, "the console error count must be drawn");
        // The summary and the capture URL were stored but never drawn - the
        // section named the page and stopped there.
        assert!(count_draws_with(&mut app, "A workspace") >= 1, "the DOM summary must be drawn");
        assert!(count_draws_with(&mut app, "shot: /api/artifacts/shot.png") >= 1, "the screenshot URL must be drawn");
    }

    /// A tab with nothing in it must not claim there is nothing while a turn runs.
    ///
    /// "Nothing here yet" under a visibly running swarm is a lie by omission: the
    /// operator cannot tell "the swarm is idle" from "the swarm's events never
    /// arrived". The two cases must draw different text.
    #[test]
    fn an_empty_swarm_tab_says_why_it_is_empty() {
        let mut app = WorkspaceApp::new();
        app.active_session_id = Some("ses_1".into());
        app.inspector_open = true;
        app.inspector_tab = InspectorTab::Swarm;

        let idle = count_draws_with(&mut app, "Run /swarm");
        assert_eq!(idle, 1, "an idle session's empty tab must say how to populate it");

        app.session_running = true;
        let running = count_draws_with(&mut app, "No swarm activity on this session yet");
        assert_eq!(running, 1, "a running session's empty tab must say the swarm is quiet, not absent");
        assert_eq!(count_draws_with(&mut app, "Run /swarm"), 0, "the idle hint must not persist while running");
    }

    /// The Running pill carries the live worker count, and only when there is one.
    ///
    /// "Running" alone cannot tell an operator whether the main thread is alone or
    /// six workers are still going - and the swarm's whole point is that the work
    /// happens off the main thread. The count must also drop a completed worker:
    /// a pill that says "3" after all three finished is worse than no number.
    #[test]
    fn the_running_pill_counts_live_workers() {
        let mut app = sample_app();
        app.session_running = true;
        app.active_session_id = Some("ses_1".into());

        // No workers: the pill keeps its old single word, and no count is drawn.
        assert_eq!(count_draws_with(&mut app, "Running ·"), 0);
        assert_eq!(count_draws_with(&mut app, "Running"), 1);

        for id in ["sub_a", "sub_b", "sub_c"] {
            app.apply_event(
                HarnessEvent::SubagentSpawned {
                    subagent_id: id.into(),
                    role: "worker".into(),
                    task: "look".into(),
                    parent_id: None,
                },
                false,
            );
        }
        app.apply_event(
            HarnessEvent::SubagentCompleted {
                subagent_id: "sub_a".into(),
                role: "worker".into(),
                success: true,
                summary: "done".into(),
                duration_secs: 2.0,
            },
            false,
        );
        assert_eq!(
            count_draws_with(&mut app, "Running · 2"),
            1,
            "two workers have no verdict yet, so the pill says two"
        );
    }

    /// A worker's latest update is content, not just a status word.
    ///
    /// `SubagentUpdate` carries a `content` line and the window kept only
    /// `status`/`role` - so between spawn and completion the row never changed.
    /// The line must reach the Swarm tab, where the row lives.
    #[test]
    fn a_subagent_update_reaches_the_swarm_tab_as_a_line() {
        let mut app = WorkspaceApp::new();
        app.active_session_id = Some("ses_1".into());
        app.inspector_open = true;
        app.inspector_tab = InspectorTab::Swarm;
        app.apply_event(
            HarnessEvent::SubagentSpawned {
                subagent_id: "sub_a".into(),
                role: "researcher".into(),
                task: "Audit the compaction prefix".into(),
                parent_id: None,
            },
            false,
        );
        app.apply_event(
            HarnessEvent::SubagentUpdate {
                subagent_id: "sub_a".into(),
                role: "researcher".into(),
                status: "running".into(),
                delta_kind: "message".into(),
                content: "reading the manifest for prefix stability".into(),
            },
            false,
        );
        assert_eq!(app.subagents[0].last, "reading the manifest for prefix stability");
        assert_eq!(
            count_draws_with(&mut app, "reading the manifest"),
            1,
            "the update content must be painted in the Swarm tab"
        );
        // The task is painted too while no update has arrived - it was stored and
        // never drawn before.
        app.subagents[0].last.clear();
        assert_eq!(count_draws_with(&mut app, "Audit the compaction prefix"), 1);
    }

    /// The three in-flight events reach the composer's progress row, and each
    /// one clears when its own resolution arrives.
    ///
    /// These arms used to be explicit no-ops, so a swarm guard, a memory fold or
    /// a model retry was a silent window: the answer looked finished while the
    /// loop sat in a 24 x 25s wait, and the only trace of a retry was prose.
    #[test]
    fn in_flight_progress_events_reach_the_composer_line_and_clear() {
        let mut app = sample_app();

        // A replay is history, not progress: an in-progress row from it would
        // claim the guard is waiting right now.
        app.apply_event(
            HarnessEvent::SwarmWaiting { active: 3, finished: 1, elapsed_secs: 42 },
            true,
        );
        assert_eq!(count_draws_with(&mut app, "Waiting for swarm workers"), 0);

        app.apply_event(
            HarnessEvent::SwarmWaiting { active: 3, finished: 1, elapsed_secs: 42 },
            false,
        );
        assert_eq!(
            count_draws_with(&mut app, "Waiting for swarm workers · 3 running · 1 finished · 42s"),
            1
        );
        // `active: 0` is the final slice: it clears the row.
        app.apply_event(
            HarnessEvent::SwarmWaiting { active: 0, finished: 4, elapsed_secs: 50 },
            false,
        );
        assert_eq!(count_draws_with(&mut app, "Waiting for swarm workers"), 0);

        app.apply_event(
            HarnessEvent::CompactionPhase { active: true, estimated_tokens: 24_000 },
            false,
        );
        assert_eq!(count_draws_with(&mut app, "Compacting context… ~24.0k tokens"), 1);
        app.apply_event(
            HarnessEvent::MemoryCompacted {
                before_tokens: 24_000,
                after_tokens: 12_000,
                messages_folded: 4,
                reason: "budget".into(),
            },
            false,
        );
        assert_eq!(count_draws_with(&mut app, "Compacting context"), 0);

        app.apply_event(
            HarnessEvent::ModelRetryScheduled {
                attempt: 2,
                max_attempts: 4,
                delay_ms: 1_500,
                reason: "stream reset".into(),
            },
            false,
        );
        assert_eq!(count_draws_with(&mut app, "Model retry 2/4 in 1.5s"), 1);
        // The stream moving again means the retry resolved.
        app.apply_event(HarnessEvent::MessageDelta { delta: "back".into() }, false);
        assert_eq!(count_draws_with(&mut app, "Model retry"), 0);
    }

    /// Every inspector tab reaches the one empty-state recipe.
    ///
    /// Four tabs, one face for "nothing here, and why": if one of them draws a
    /// blank pane (or two of them draw two rows) the recipe has drifted.
    #[test]
    fn every_inspector_tab_says_why_it_is_empty() {
        let mut app = sample_app();
        app.inspector_open = true;
        app.session_running = false;
        for tab in [InspectorTab::Swarm, InspectorTab::Files, InspectorTab::Tools, InspectorTab::Stats] {
            app.inspector_tab = tab;
            app.subagents.clear();
            app.artifacts.clear();
            app.last_browser = None;
            app.iteration_step = 0;
            app.inspector_swarm.clear();
            app.inspector_files.clear();
            app.inspector_tools.clear();
            app.stats_rows.clear();
            assert_eq!(
                count_draws_with(&mut app, EMPTY_STATE_MARK),
                1,
                "{tab:?} must draw exactly one empty-state row"
            );
        }
    }

    /// The empty-state recipe reaches the SCREEN, not just the state.
    ///
    /// The marker is the one thing the painter reads to know a row is an
    /// absence rather than content, and the inspector cuts every row to 40
    /// characters - so a row whose own reason eats its marker is drawn as an
    /// ordinary line and the recipe (dim ink, italic, centred) silently does not
    /// happen. This pins every empty-state row this surface can emit, and then
    /// pins that one of them is really drawn.
    #[test]
    fn the_empty_state_row_survives_the_inspector_row_cut() {
        for row in [
            empty_state_row("No swarm activity on this session yet.", None),
            empty_state_row("Run /swarm or spawn a subagent to see it here.", None),
            empty_state_row("No files in the workspace yet.", None),
            empty_state_row("No tools are available in this workspace.", None),
            empty_state_row("Open or start a session to inspect the Swarm board.", None),
            empty_state_row("No automations yet.", None),
            empty_state_row("Swarm board not loaded yet.", None),
        ] {
            let drawn = compact_line(&row, 40);
            assert!(
                drawn.starts_with(EMPTY_STATE_MARK),
                "'{row}' is cut to '{drawn}' and loses the marker - shorten the \
                 reason, or the row is drawn as ordinary list content"
            );
        }

        // And the FILES tab's own empty list, drawn for real.
        let mut app = WorkspaceApp::new();
        app.inspector_open = true;
        app.inspector_tab = InspectorTab::Files;
        app.inspector_files = vec![empty_state_row("No files in the workspace yet.", None)];
        assert!(
            count_draws_with(&mut app, EMPTY_STATE_MARK) == 1,
            "the marked empty-state row must be the one row the tab draws"
        );
    }

    /// The palette opens with one entry per scope, and the headings appear in scope
    /// order rather than in whatever order the entries happen to sit.
    #[test]
    fn the_command_palette_opens_with_one_entry_per_scope() {
        let mut app = sample_app();
        app.open_command_palette();
        assert_eq!(app.overlay, OverlayKind::CommandPalette);
        // Every scope is reachable, and there is one row per conversation.
        for scope in [
            PaletteScope::Action,
            PaletteScope::Config,
            PaletteScope::System,
            PaletteScope::Session,
        ] {
            assert!(
                app.palette_entries.iter().any(|e| e.scope == scope),
                "the palette has no {scope:?} entry"
            );
        }
        let sessions = app
            .palette_entries
            .iter()
            .filter(|e| e.scope == PaletteScope::Session)
            .count();
        assert_eq!(sessions, app.sessions.len(), "one row per conversation");
        // The active conversation is MARKED, not just present.
        assert!(app.palette_entries.iter().any(|e| e.scope == PaletteScope::Session
            && e.badge.as_deref() == Some("ACTIVE")
            && matches!(&e.action, PaletteAction::SelectSession(id) if id == "ses_1")));

        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);
        // The first group's heading is drawn, and every heading that IS drawn
        // appears exactly once and in scope order. The list is longer than one
        // screen, so the later groups are below it - which the next test covers
        // by scrolling, rather than pretending a modal can show nineteen rows.
        assert_eq!(count_draws_with(&mut app, "ACTIONS"), 1, "the first group is drawn");
        let drawn: Vec<&str> = ["ACTIONS", "CONFIGURATION", "SYSTEM", "CONVERSATIONS"]
            .into_iter()
            .filter(|h| count_draws_with(&mut app, h) == 1)
            .collect();
        let expected_order = ["ACTIONS", "CONFIGURATION", "SYSTEM", "CONVERSATIONS"];
        let mut sorted = drawn.clone();
        sorted.sort_by_key(|h| expected_order.iter().position(|e| e == h).unwrap());
        assert_eq!(drawn, sorted, "the headings appear in scope order");
        // And each DRAWN row is clickable: a heading that is drawn but not pushed
        // is a row that looks clickable and does nothing.
        let pushed = app
            .hits
            .iter()
            .filter(|(_, h)| matches!(h, WsHit::PickPaletteEntry(_)))
            .count();
        assert!(pushed > 0 && pushed <= app.palette_entries.len());
    }

    /// Scrolling reaches the groups that are below one screen, and the last group's
    /// heading is drawn once it is reached.
    #[test]
    fn scrolling_the_palette_reaches_every_scope() {
        let mut app = sample_app();
        app.open_command_palette();
        let n = app.visible_palette_entries().len();
        // Walk the highlight to the end, the way the arrow keys do.
        for _ in 0..(n + 2) {
            app.handle_key(None, Some(NamedKey::ArrowDown));
        }
        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);
        assert_eq!(
            count_draws_with(&mut app, "CONVERSATIONS"),
            1,
            "the last group is drawn once the highlight reaches it"
        );
        // The last row drawn is the last entry there is.
        let last = app.palette_entries[n - 1].action.clone();
        assert!(matches!(
            last,
            PaletteAction::SelectSession(_)
        ));
    }

    /// The filter crosses labels, sub-lines AND scope names, so typing the name
    /// of a group finds the group - the web's own matching rule.
    #[test]
    fn typing_in_the_palette_filters_across_labels_subs_and_scope_names() {
        let mut app = sample_app();
        app.open_command_palette();
        app.palette_query = "config".into();
        let vis = app.visible_palette_entries();
        assert!(!vis.is_empty(), "the scope name must match");
        for abs in &vis {
            assert_eq!(
                app.palette_entries[*abs].scope,
                PaletteScope::Config,
                "every survivor is in the scope that matched"
            );
        }

        app.palette_query = "audit".into();
        let vis = app.visible_palette_entries();
        assert_eq!(vis.len(), 1, "only the one conversation titled 'Audit UI verbosity'");
        assert!(matches!(
            &app.palette_entries[vis[0]].action,
            PaletteAction::SelectSession(id) if id == "ses_2"
        ));

        app.palette_query = "zzzz".into();
        assert!(
            app.visible_palette_entries().is_empty(),
            "a query that matches nothing must return nothing"
        );
    }

    /// A filter with no match SAYS so, and pushes no clickable row.
    #[test]
    fn a_filtered_out_palette_says_there_is_no_match() {
        let mut app = sample_app();
        app.open_command_palette();
        app.palette_query = "zzzz".into();
        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);
        assert_eq!(
            count_draws_with(&mut app, "No matching"),
            1,
            "silence here is a palette that looks broken"
        );
        assert_eq!(
            app.hits
                .iter()
                .filter(|(_, h)| matches!(h, WsHit::PickPaletteEntry(_)))
                .count(),
            0,
            "no row is drawn, so no row is clickable"
        );
        // The query survives the empty paint, so the operator can keep typing.
        assert_eq!(app.palette_query, "zzzz");
    }

    /// The arrows move the highlight and Enter runs THE HIGHLIGHTED ROW - not the
    /// first match, which is what the old palette did.
    #[test]
    fn arrow_keys_move_the_palette_highlight_and_enter_runs_the_highlighted_entry() {
        let mut app = sample_app();
        app.open_command_palette();
        app.overlay = OverlayKind::CommandPalette;
        let n = app.visible_palette_entries().len();
        assert!(n >= 3, "the palette has several rows: {n}");

        app.handle_key(None, Some(NamedKey::ArrowDown));
        assert_eq!(app.palette_idx, 1);
        app.handle_key(None, Some(NamedKey::ArrowDown));
        assert_eq!(app.palette_idx, 2);
        // Clamped, not wrapped: one press past the end stays on the last row.
        for _ in 0..(n + 4) {
            app.handle_key(None, Some(NamedKey::ArrowDown));
        }
        assert_eq!(app.palette_idx, n - 1, "the highlight clamps, it does not wrap");
        for _ in 0..(n + 4) {
            app.handle_key(None, Some(NamedKey::ArrowUp));
        }
        assert_eq!(app.palette_idx, 0, "and it clamps at the top too");

        // Enter runs the row that is highlighted.
        let expected = app.palette_entries[app.visible_palette_entries()[0]].action.clone();
        app.handle_key(None, Some(NamedKey::Enter));
        match (&expected, app.pending_cmds.last()) {
            (PaletteAction::CreateConversation, Some(WorkspaceCmd::CreateAndSelect { initial_prompt: None })) => {}
            (PaletteAction::SelectSession(id), Some(WorkspaceCmd::SelectSession(got))) => {
                assert_eq!(id, got, "Enter must run the highlighted row's own session");
            }
            (a, c) => panic!("Enter ran {c:?} for the highlighted {a:?}"),
        }
        assert_eq!(app.overlay, OverlayKind::None, "and close the palette");
    }

    /// The picker narrows on what is typed, and accepting a row puts the command
    /// in the composer with a space left for its arguments.
    #[test]
    fn the_slash_picker_narrows_on_what_is_typed_and_accepts_a_command() {
        let mut app = sample_app();
        app.slash_options = vec![
            SlashOption { name: "/plan".into(), desc: "".into() },
            SlashOption { name: "/compact".into(), desc: "".into() },
        ];
        app.composer = "/pl".into();
        assert_eq!(app.filtered_slash_options().len(), 1, "only /plan matches /pl");
        assert!(app.slash_picker_open());
        app.accept_slash_option(0);
        assert_eq!(app.composer, "/plan ", "accepting leaves a space for arguments");

        app.composer = "hello".into();
        assert!(!app.slash_picker_open(), "a plain message must not open the picker");

        // The arrows clamp at the ends, like the palette's.
        app.composer = "/".into();
        app.handle_key(None, Some(NamedKey::ArrowUp));
        assert_eq!(app.slash_idx, 0, "already at the top");
        app.handle_key(None, Some(NamedKey::ArrowDown));
        assert_eq!(app.slash_idx, 1);
        for _ in 0..3 {
            app.handle_key(None, Some(NamedKey::ArrowDown));
        }
        assert_eq!(app.slash_idx, 1, "the highlight clamps at the last row, it does not wrap");
        app.handle_key(None, Some(NamedKey::ArrowUp));
        assert_eq!(app.slash_idx, 0, "and clamps at the top");

        // The list narrows under the highlight while the operator types, so the
        // stored index can outrun it. An Enter that landed nowhere is a picker
        // that looks wired up and does nothing.
        app.slash_idx = 5;
        app.composer = "/c".into();
        assert_eq!(app.filtered_slash_options(), vec![1], "typing narrows the list to /compact");
        app.handle_key(None, Some(NamedKey::Enter));
        assert_eq!(app.composer, "/compact ", "a narrowed list still accepts a row");

        // And the focus is half of liveness: the composer keeps its words after
        // the operator tabs away, so an unfocused picker must leave the stream's
        // arrows alone.
        app.slash_idx = 0;
        app.focus = WsFocus::Stream;
        app.composer = "/".into();
        app.handle_key(None, Some(NamedKey::ArrowDown));
        assert_eq!(app.slash_idx, 0, "an unfocused picker must not steal the stream's arrow");
        app.focus = WsFocus::Composer;
        app.handle_key(None, Some(NamedKey::ArrowDown));
        assert_eq!(app.slash_idx, 1, "and a focused one moves the highlight");

        // The list the manifest delivered has to reach the SCREEN as well as the
        // state: rows drawn, rows hit-testable, and a click filling the composer.
        app.slash_idx = 0;
        app.composer = "/".into();
        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);
        for name in ["/plan", "/compact"] {
            assert!(
                app.last_drawn_texts.iter().any(|t| t == name),
                "{name} must be drawn by the picker"
            );
        }
        let (r, _) = *app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::SlashOption(0)))
            .expect("a picker row must be hit-testable, not just drawn");
        assert!(app.handle_click(r.x + r.w * 0.5, r.y + r.h * 0.5));
        assert_eq!(app.composer, "/plan ", "a click and Enter must agree");
    }

    /// Accepting a row fills in `/name ` and the picker must CLOSE: the
    /// composer now holds a command plus a space, and a prefix filter would
    /// keep matching it - so the next Enter would re-accept and eat the
    /// arguments the operator was typing. The argument phase is not a
    /// completion candidate at all, and the Enter after it is a send.
    #[test]
    fn accepting_a_command_closes_the_picker_so_enter_sends_the_arguments() {
        let mut app = sample_app();
        app.active_session_id = Some("ses_1".into());
        app.slash_options = vec![
            SlashOption { name: "/plan".into(), desc: "".into() },
            SlashOption { name: "/compact".into(), desc: "".into() },
        ];
        app.pending_cmds.clear();

        app.composer = "/plan do X".into();
        assert_eq!(
            app.filtered_slash_options(),
            Vec::<usize>::new(),
            "a message with arguments is not a completion candidate"
        );
        assert!(!app.slash_picker_open());

        // The full keyboard path: highlight, accept, arg, send.
        app.composer = "/pl".into();
        app.handle_key(None, Some(NamedKey::Enter));
        assert_eq!(app.composer, "/plan ", "Enter on a highlighted row accepts it");
        assert!(!app.slash_picker_open(), "accepting closes the picker");

        for ch in "do X".chars() {
            app.handle_key(Some(&ch.to_string()), None);
        }
        assert_eq!(app.composer, "/plan do X");
        app.handle_key(None, Some(NamedKey::Enter));
        assert!(
            app.pending_cmds.iter().any(|c| matches!(
                c,
                WorkspaceCmd::SendPrompt { content, .. } if content == "/plan do X"
            )),
            "the Enter after the arguments must send them, not re-accept: {:?}",
            app.pending_cmds
        );
    }

    /// No manifest, no picker - and Enter must still send. The two failures this
    /// guards against are a picker that invents commands it was never told about,
    /// and a guard that eats a send it was never meant to consume.
    #[test]
    fn an_empty_option_list_means_no_picker_and_enter_still_sends() {
        let mut app = sample_app();
        app.active_session_id = Some("ses_1".into());
        app.pending_cmds.clear();
        app.composer = "/plan".into();
        assert!(!app.slash_picker_open(), "without the manifest there is no picker");
        app.handle_key(None, Some(NamedKey::Enter));
        assert!(
            app.pending_cmds.iter().any(|c| matches!(
                c,
                WorkspaceCmd::SendPrompt { content, .. } if content == "/plan"
            )),
            "Enter with nothing highlighted must still send the prompt"
        );
    }

    /// The row that was DRAWN is the row that RUNS, through the click path.
    #[test]
    fn the_palette_session_row_still_selects_the_session_it_drew() {
        let mut app = sample_app();
        app.open_command_palette();
        app.palette_query = "audit".into();
        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);
        let hits: Vec<(Rect, WsHit)> = app
            .hits
            .iter()
            .filter(|(_, h)| matches!(h, WsHit::PickPaletteEntry(_)))
            .map(|(r, h)| (*r, h.clone()))
            .collect();
        assert_eq!(hits.len(), 1, "the filtered list drew one row");
        let (r, _) = &hits[0];
        app.handle_click(r.x + r.w * 0.5, r.y + r.h * 0.5);
        assert!(
            app.pending_cmds.last().is_some_and(|c| matches!(
                c,
                WorkspaceCmd::SelectSession(id) if id == "ses_2"
            )),
            "the row drawn is the row that runs: {:?}",
            app.pending_cmds.last()
        );
    }

    /// An action that OPENS an overlay must not be closed by the palette closing:
    /// picking "AI Providers & Models" and landing back on the workspace would be
    /// a launcher that undoes what it was asked for.
    #[test]
    fn a_palette_action_that_opens_an_overlay_keeps_it_open() {
        let mut app = sample_app();
        app.open_command_palette();
        app.palette_query = "providers".into();
        let vis = app.visible_palette_entries();
        assert_eq!(vis.len(), 1, "the query narrows to the one Providers row");
        app.run_palette_entry(0);
        assert_eq!(
            app.overlay,
            OverlayKind::Providers,
            "the Providers overlay must survive the palette closing"
        );
    }

    /// The palette's permission-mode row and the pill are ONE control: one
    /// cycle order, one key, one endpoint. The palette used to send a
    /// `permission_mode` key the server ignores, with modes (`ask`,
    /// `auto_accept`, ...) the server never spoke, so it could leave the pill
    /// showing a mode nothing applied. Both must now walk safe -> autonomous
    /// -> read_only through `permissions_mode`.
    #[test]
    fn the_palette_permission_mode_row_cycles_like_the_pill() {
        for (from, to) in [("safe", "autonomous"), ("autonomous", "read_only"), ("read_only", "safe")] {
            let mut app = sample_app();
            app.permission_mode = from.into();
            app.pending_cmds.clear();
            app.open_command_palette();
            app.palette_query = "permission".into();
            let vis = app.visible_palette_entries();
            assert_eq!(vis.len(), 1, "the query narrows to the Permission mode row: {vis:?}");
            app.run_palette_entry(0);
            assert_eq!(app.permission_mode, to, "the palette walks the pill's order");
            assert!(
                app.pending_cmds.iter().any(|c| matches!(
                    c,
                    WorkspaceCmd::SaveConfigField { key, value }
                        if *key == "permissions_mode" && value.as_str() == Some(to)
                )),
                "the palette must send `permissions_mode`, the key the server reads"
            );
            assert!(
                !app.pending_cmds.iter().any(|c| matches!(
                    c,
                    WorkspaceCmd::SaveConfigField { key, .. } if *key == "permission_mode"
                )),
                "the key the server ignores must never come back"
            );
        }

        // The pill itself, through its own click path, agrees on the order.
        let mut app = sample_app();
        app.permission_mode = "safe".into();
        app.paint(&mut Painter::new(1280, 800, 1.0));
        let pill = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::TogglePermMode))
            .map(|(r, _)| *r)
            .expect("the permission-mode pill must be hit-testable");
        app.handle_click(pill.x + pill.w * 0.5, pill.y + pill.h * 0.5);
        assert_eq!(app.permission_mode, "autonomous");
        assert!(
            app.pending_cmds.iter().any(|c| matches!(
                c,
                WorkspaceCmd::SaveConfigField { key, value }
                    if *key == "permissions_mode" && value.as_str() == Some("autonomous")
            )),
            "the pill sends the same key and value the palette now sends"
        );
    }

/// Count how many text draws in a full paint contain `needle`.
    ///
    /// A helper rather than an assertion per test: the property under test is
    /// always "the state reached a draw", and repeating the paint-and-scan
    /// machinery in every test is how the two drift apart.
    fn count_draws_with(app: &mut WorkspaceApp, needle: &str) -> usize {
        let mut painter = Painter::new(1280, 800, 1.0);
        // A fresh draw list per call, so the count is for THIS paint.
        app.paint(&mut painter);
        app.last_drawn_texts
            .iter()
            .filter(|t| t.contains(needle))
            .count()
    }

    // ------------------------------------------------------------ the Stats ledger
    //
    // The web has shown per-turn prefill/decode speeds for several waves. The
    // native stored the same numbers for its top-nav pill and never put them
    // anywhere an operator could read them per turn - and the one number every
    // decode rate needs, `completion_tokens`, was swallowed by the `..` in the
    // `TokenUsageUpdate` arm on arrival. These tests pin the fold, the backfill
    // and the surface.

    /// The fold: totals, the restart rule, and the rates - with an EXACT gap, so
    /// the arithmetic is pinned rather than measured.
    #[test]
    fn usage_samples_fold_totals_and_rates_like_the_web_ledger() {
        /// Fold one sample, with `last` MOVED out and put back: a closure holding
        /// `&mut rows` would keep its borrow alive past the reads below.
        fn one(
            totals: &mut StatsTotals,
            last: &mut Option<UsageSample>,
            rows: &mut Vec<StatsRow>,
            prompt: usize,
            completion: usize,
            gap: f64,
            replay: bool,
        ) {
            let prev = last.take();
            fold_usage_sample(
                totals,
                prev.as_ref(),
                rows,
                prompt,
                completion,
                0,
                gap,
                replay,
            );
            *last = Some(UsageSample {
                prompt,
                completion,
                at: std::time::Instant::now(),
            });
        }

        let mut totals = StatsTotals::default();
        let mut rows: Vec<StatsRow> = Vec::new();
        let mut last: Option<UsageSample> = None;

        // 1. The baseline: nothing to measure against, so no rates at all.
        one(&mut totals, &mut last, &mut rows, 100, 50, 0.0, false);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].prefill.is_none() && rows[0].decode.is_none());
        // 2. A 2.5s gap on the same run: 150 prompt and 130 completion tokens
        //    over 2.5 seconds is 60 and 52 tok/s.
        one(&mut totals, &mut last, &mut rows, 250, 180, 2.5, false);
        assert_eq!(rows[1].prefill, Some(60));
        assert_eq!(rows[1].decode, Some(52));
        // 3. The counter went DOWN: a new run, so this sample counts whole.
        one(&mut totals, &mut last, &mut rows, 50, 20, 0.5, false);
        assert_eq!(rows.len(), 3);
        assert_eq!(totals.prompt, 100 + 150 + 50);
        assert_eq!(totals.completion, 50 + 130 + 20);
        assert_eq!(totals.model_calls, 3);
        assert_eq!(totals.runs, 2, "the second run is a restart");
        // ...and it measures no rate, because its gap is not comparable.
        assert!(rows[2].prefill.is_none() && rows[2].decode.is_none());
    }

    /// A turn with only ONE live sample still gets a decode rate - backfilled
    /// from the turn's own duration, which is the same pair the web uses.
    #[test]
    fn session_completed_backfills_decode_from_the_turn_duration() {
        let mut app = sample_app();
        app.apply_event(
            HarnessEvent::TokenUsageUpdate {
                current_context_tokens: 1_000,
                max_context_tokens: 128_000,
                prompt_tokens: 1_000,
                completion_tokens: 500,
                total_tokens: 1_500,
                cached_tokens: 0,
                cache_hit_rate_pct: 0.0,
                estimated_cost_usd: 0.0,
            },
            false,
        );
        app.apply_event(
            HarnessEvent::SessionCompleted {
                session_id: "ses_1".into(),
                final_answer: "done".into(),
                total_steps: 3,
                duration_secs: 10.0,
            },
            false,
        );
        let row = app.stats_rows.last().expect("one sample");
        assert_eq!(row.decode, Some(50), "500 completion tokens over 10 seconds");
        assert!(row.decode_from_duration, "it must say where the rate came from");
        assert_eq!(row.steps, Some(3));

        // A MEASURED rate is not overwritten by the backfill: a turn with several
        // samples already knows its own decode speed, and the average over the
        // whole run is a different number.
        let mut two = sample_app();
        for (ctx, prompt, completion) in [(1_000usize, 1_000usize, 500usize), (2_000, 2_000, 900)] {
            two.apply_event(
                HarnessEvent::TokenUsageUpdate {
                    current_context_tokens: ctx,
                    max_context_tokens: 128_000,
                    prompt_tokens: prompt,
                    completion_tokens: completion,
                    total_tokens: prompt + completion,
                    cached_tokens: 0,
                    cache_hit_rate_pct: 0.0,
                    estimated_cost_usd: 0.0,
                },
                false,
            );
        }
        let measured = two.stats_rows.last().and_then(|r| r.decode);
        two.apply_event(
            HarnessEvent::SessionCompleted {
                session_id: "ses_1".into(),
                final_answer: "done".into(),
                total_steps: 4,
                duration_secs: 8.0,
            },
            false,
        );
        // Whatever the wall clock gave, the backfill must not have replaced it:
        // if it was measured it is still measured, and if it was not it now says
        // so.
        let row = two.stats_rows.last().expect("samples");
        match measured {
            Some(v) => {
                assert_eq!(row.decode, Some(v), "a measured rate survives the close");
                assert!(
                    !row.decode_from_duration,
                    "a measured rate is not relabelled as a backfill"
                );
            }
            None => {
                assert!(row.decode_from_duration, "no measurement means a backfill");
            }
        }
    }

    /// A replay delivers every stored sample within milliseconds, so its gap is
    /// meaningless and must never be divided by.
    #[test]
    fn replayed_usage_rows_measure_no_speed() {
        let mut app = sample_app();
        // Two samples on the SAME run, so the second is a 400-token delta. A
        // replay really does that: it replays the whole stored sequence, and the
        // counters climb as they did live.
        for (prompt, completion) in [(500usize, 250usize), (900, 600)] {
            app.apply_event(
                HarnessEvent::TokenUsageUpdate {
                    current_context_tokens: prompt,
                    max_context_tokens: 128_000,
                    prompt_tokens: prompt,
                    completion_tokens: completion,
                    total_tokens: prompt + completion,
                    cached_tokens: 0,
                    cache_hit_rate_pct: 0.0,
                    estimated_cost_usd: 0.0,
                },
                true,
            );
        }
        assert_eq!(app.stats_rows.len(), 2);
        for row in &app.stats_rows {
            assert!(row.prefill.is_none() && row.decode.is_none());
            assert!(row.replay, "the row must say it was replayed");
        }
        // The totals still fold: a replayed session's token counts are real.
        assert_eq!(app.stats_totals.model_calls, 2);
        assert_eq!(app.stats_totals.prompt, 900);
        assert_eq!(app.stats_totals.completion, 600);
        assert_eq!(app.stats_totals.runs, 1, "one run, replayed");
    }

    /// Opening a session resets the ledger AND the token scalars - the stale-pill
    /// fix. A session with no usage events must read 0, not the previous one's
    /// numbers.
    #[test]
    fn opening_a_session_resets_the_stats_ledger() {
        let mut app = sample_app();
        app.apply_event(
            HarnessEvent::TokenUsageUpdate {
                current_context_tokens: 24_000,
                max_context_tokens: 128_000,
                prompt_tokens: 999,
                completion_tokens: 400,
                total_tokens: 1_399,
                cached_tokens: 12,
                cache_hit_rate_pct: 40.0,
                estimated_cost_usd: 0.5,
            },
            false,
        );
        assert!(!app.stats_rows.is_empty());
        app.ctx_tokens = 24_000;
        app.prompt_tokens = 999;

        let (link, upd_tx) = WorkspaceLink::test_channels();
        app.link = Some(link);
        upd_tx
            .send(WorkspaceUpdate::SessionOpened {
                session_id: "ses_other".into(),
                history: Vec::new(),
            })
            .expect("queue the open");
        app.drain_updates();

        assert!(app.stats_rows.is_empty(), "the old session's rows must go");
        assert_eq!(app.stats_totals, StatsTotals::default());
        assert!(app.stats_last_sample.is_none());
        assert_eq!(app.ctx_tokens, 0, "the pill must not wear the last session");
        assert_eq!(app.prompt_tokens, 0);
        // `max_ctx_tokens` survives: it is a config bound, not a measurement.
        assert!(app.max_ctx_tokens > 0);
    }

    /// Opening a session clears the previous session's LIVE swarm state, not only
    /// its ledger.
    ///
    /// The Swarm tab reads `subagents`, `artifacts`, `last_browser` and the
    /// progress fields directly. A worker from the conversation being left would
    /// otherwise appear under the new one's header - the same stale-surface bug
    /// the ledger reset fixed, one tab over.
    #[test]
    fn opening_a_session_clears_the_previous_swarms_live_state() {
        let mut app = sample_app();
        app.apply_event(
            HarnessEvent::SubagentSpawned {
                subagent_id: "sub_a".into(),
                role: "researcher".into(),
                task: "audit".into(),
                parent_id: None,
            },
            false,
        );
        app.apply_event(
            HarnessEvent::SwarmWaiting { active: 2, finished: 0, elapsed_secs: 5 },
            false,
        );
        app.apply_event(
            HarnessEvent::ModelRetryScheduled {
                attempt: 1,
                max_attempts: 3,
                delay_ms: 500,
                reason: "reset".into(),
            },
            false,
        );
        app.queue.push(QueueRow { queue_id: "q1".into(), content: "later".into(), position: 1 });
        assert_eq!(app.subagents.len(), 1);

        let (link, upd_tx) = WorkspaceLink::test_channels();
        app.link = Some(link);
        upd_tx
            .send(WorkspaceUpdate::SessionOpened {
                session_id: "ses_other".into(),
                history: Vec::new(),
            })
            .expect("queue the open");
        app.drain_updates();

        assert!(app.subagents.is_empty(), "the old session's workers must go");
        assert!(app.swarm_wait.is_none(), "the old session's guard row must go");
        assert!(app.model_retry.is_none());
        assert!(app.queue.is_empty());
    }

    /// The ledger's own arithmetic keeps the row cap bounded, and the totals stay
    /// exact past it.
    #[test]
    fn the_ledger_caps_its_rows_and_keeps_its_totals_exact() {
        let mut totals = StatsTotals::default();
        let mut rows: Vec<StatsRow> = Vec::new();
        let mut last: Option<UsageSample> = None;
        // Each sample restarts the run (counters go DOWN), so it counts whole.
        for i in 0..(STATS_ROW_CAP + 40) {
            fold_usage_sample(
                &mut totals,
                last.as_ref(),
                &mut rows,
                i,
                i / 2,
                0,
                0.0,
                false,
            );
            last = Some(UsageSample {
                prompt: i,
                completion: i / 2,
                at: std::time::Instant::now(),
            });
        }
        assert_eq!(rows.len(), STATS_ROW_CAP, "the oldest rows drop, not pile up");
        assert_eq!(
            totals.model_calls,
            STATS_ROW_CAP + 40,
            "but every sample still folds into the totals"
        );
        // The newest row is the last one folded.
        assert_eq!(rows.last().unwrap().prompt, STATS_ROW_CAP + 39);
    }

    /// The empty Stats tab says what will fill it, the convention every other tab
    /// keeps.
    #[test]
    fn an_empty_stats_tab_says_what_will_fill_it() {
        let mut app = sample_app();
        app.inspector_open = true;
        app.inspector_tab = InspectorTab::Stats;
        assert_eq!(
            count_draws_with(&mut app, "No turns measured yet"),
            1,
            "an empty tab must say why it is empty"
        );
        // It must do so only once: two empty states is two bugs.
        assert_eq!(count_draws_with(&mut app, "Conversation Stats"), 1);
    }

    /// The populated tab draws the totals grid, the per-turn header, and the rows.
    #[test]
    fn the_stats_tab_paints_the_totals_and_the_latest_rows() {
        let mut app = sample_app();
        app.apply_event(
            HarnessEvent::TokenUsageUpdate {
                current_context_tokens: 1_000,
                max_context_tokens: 128_000,
                prompt_tokens: 1_000,
                completion_tokens: 500,
                total_tokens: 1_500,
                cached_tokens: 0,
                cache_hit_rate_pct: 0.0,
                estimated_cost_usd: 0.25,
            },
            false,
        );
        app.apply_event(
            HarnessEvent::SessionCompleted {
                session_id: "ses_1".into(),
                final_answer: "done".into(),
                total_steps: 3,
                duration_secs: 10.0,
            },
            false,
        );
        app.inspector_open = true;
        app.inspector_tab = InspectorTab::Stats;
        for needle in [
            "Conversation Stats",
            "Measured over this session",
            "Tokens in",
            "Tokens out",
            "Avg prefill",
            "Avg decode",
            "Per turn",
            "1 sample",
        ] {
            assert_eq!(
                count_draws_with(&mut app, needle),
                1,
                "the Stats tab must draw {needle:?} exactly once"
            );
        }
        // And a ledger row, with the newest first and the row's own number.
        let row = count_draws_with(&mut app, "pf ");
        assert!(row >= 1, "the ledger must draw at least one row: {row}");
    }

    /// Reset clears everything - both the rows and the totals - which is the one
    /// place the native deliberately does NOT mirror the web: the web's Reset
    /// leaves `sessionTotals` on screen, so its averages read `—` while its
    /// "Tokens in" still shows yesterday's total.
    #[test]
    fn the_stats_reset_click_clears_everything() {
        let mut app = sample_app();
        app.apply_event(
            HarnessEvent::TokenUsageUpdate {
                current_context_tokens: 1_000,
                max_context_tokens: 128_000,
                prompt_tokens: 1_000,
                completion_tokens: 500,
                total_tokens: 1_500,
                cached_tokens: 0,
                cache_hit_rate_pct: 0.0,
                estimated_cost_usd: 0.25,
            },
            false,
        );
        app.stats_scroll = 4;
        app.stats_follow = false;
        app.inspector_open = true;
        app.inspector_tab = InspectorTab::Stats;
        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);
        let reset = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::StatsReset))
            .map(|(r, _)| *r)
            .expect("the Stats tab pushes a Reset hit");
        app.handle_click(reset.x + reset.w * 0.5, reset.y + reset.h * 0.5);
        assert!(app.stats_rows.is_empty());
        assert_eq!(app.stats_totals, StatsTotals::default());
        assert_eq!(app.stats_scroll, 0);
        assert!(app.stats_follow, "reset re-arms follow-the-tail");
        assert_eq!(app.ctx_tokens, 0, "the pill goes with the ledger");
        // And the window then shows the empty state, so a Reset that silently did
        // nothing is not possible.
        assert_eq!(count_draws_with(&mut app, "No turns measured yet"), 1);
    }

    /// The markdown a Copy produces: every transcript variant becomes something a
    /// Markdown editor renders, and the lossy parts are not disguised.
    #[test]
    fn the_markdown_rendering_covers_every_transcript_kind() {
        let items = vec![
            TranscriptItem::User {
                text: "build a thing".into(),
                attachments: vec![AttachmentChip {
                    name: "spec.txt".into(),
                    kind: "file".into(),
                    mime_type: "text/plain".into(),
                    size_bytes: 12,
                }],
            },
            TranscriptItem::Assistant {
                turn_id: Some(1),
                text: "Here it is:\n\n```rust\nfn main() {}\n```".into(),
            },
            TranscriptItem::ActivityGroup {
                turn_id: Some(1),
                reasoning: "checking the parser".into(),
                tools: vec![ActivityTool {
                    call_id: "t1".into(),
                    tool: "read_file".into(),
                    arg_summary: "src/lib.rs".into(),
                    success: Some(true),
                    output_preview: "ok".into(),
                    duration_ms: 24,
                    expanded: false,
                }],
                routed_skill: None,
                running: false,
                expanded: false,
                user_toggled: false,
            },
            TranscriptItem::Permission {
                perm_id: "p1".into(),
                tool: "bash".into(),
                description: "run cargo test".into(),
                action: "bash run cargo test".into(),
                args: "{}".into(),
                args_expanded: false,
                args_scroll: 0,
                decided: Some(true),
                always_allow: false,
                reason: None,
            },
            TranscriptItem::Notice {
                is_error: false,
                text: "Context compacted".into(),
            },
            TranscriptItem::Notice {
                is_error: true,
                text: "the build failed".into(),
            },
        ];
        let md = render_transcript_markdown(&items);
        for needle in [
            "## You",
            "build a thing",
            "Attached: `spec.txt`",
            "## Assistant",
            "```rust",
            "### Activity",
            "_Reasoning:_ checking the parser",
            "- `read_file` — ok (24ms)",
            "> Permission `bash` — approved: run cargo test",
            "*Note: Context compacted*",
            "*Error: the build failed*",
        ] {
            assert!(md.contains(needle), "the markdown is missing {needle:?}:\n{md}");
        }
        // A decision that is still pending says so, and a failed tool says that.
        let pending = vec![TranscriptItem::Permission {
            perm_id: "p2".into(),
            tool: "bash".into(),
            description: "rm -rf".into(),
            action: "bash rm -rf".into(),
            args: "{}".into(),
            args_expanded: false,
            args_scroll: 0,
            decided: None,
            always_allow: false,
            reason: None,
        }];
        assert!(render_transcript_markdown(&pending).contains("pending"));
    }

    /// A timeout and a stop are not denials, and an always-allow is not a plain
    /// approval - four outcomes, four labels, or the card lies about what the
    /// operator did.
    #[test]
    fn permission_verdict_distinguishes_all_four_outcomes() {
        assert_eq!(permission_verdict(Some(true), false, None), "Approved");
        assert_eq!(permission_verdict(Some(true), true, None), "Approved - always allowed");
        assert_eq!(permission_verdict(Some(false), false, Some("timeout")), "Not answered - timed out");
        assert_eq!(permission_verdict(Some(false), false, Some("stopped")), "Stopped");
        assert_eq!(permission_verdict(Some(false), false, None), "Denied");
        assert_eq!(permission_verdict(None, false, None), "Pending");
    }

    /// An empty transcript renders empty rather than a header with nothing under
    /// it - and the Copy button then says so instead of putting "" on the
    /// clipboard and reporting success.
    #[test]
    fn an_empty_transcript_renders_nothing_and_the_copy_says_why() {
        assert_eq!(render_transcript_markdown(&[]), "");
        assert_eq!(
            render_transcript_markdown(&[TranscriptItem::Notice {
                is_error: false,
                text: "   ".into(),
            }]),
            "*Note:    *",
            "a whitespace-only notice still renders - it is a real item"
        );

        let mut app = sample_app();
        // `sample_app()` seeds a transcript, so empty it to get the empty case.
        app.items.clear();
        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);
        let copy = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::CopyTranscript))
            .map(|(r, _)| *r)
            .expect("the top nav pushes a Copy button");
        app.handle_click(copy.x + copy.w * 0.5, copy.y + copy.h * 0.5);
        assert!(
            app.items.iter().any(|i| matches!(
                i,
                TranscriptItem::Notice { is_error: true, text } if text.contains("Nothing to copy")
            )),
            "copying an empty transcript must say so, not claim success: {:?}",
            app.items.last()
        );
        assert_eq!(
            count_draws_with(&mut app, "Copy"),
            1,
            "the Copy button is drawn exactly once"
        );
    }

    /// The Copy button reports what it DID, in the transcript, with a count that
    /// is not invented.
    #[test]
    fn copying_a_real_transcript_reports_the_size() {
        let mut app = sample_app();
        app.apply_event(
            HarnessEvent::UserMessage {
                turn_id: 1,
                content: "a prompt with several words in it".into(),
                attachments: vec![],
                timestamp: String::new(),
            },
            false,
        );
        app.apply_event(
            HarnessEvent::MessageDelta {
                delta: "and a several-word answer".into(),
            },
            false,
        );
        // Drive it through the real hit, so the notice is the one the handler
        // pushes rather than a copy of it.
        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);
        let copy = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::CopyTranscript))
            .map(|(r, _)| *r)
            .expect("a Copy button");
        app.handle_click(copy.x + copy.w * 0.5, copy.y + copy.h * 0.5);
        let note = app.items.last().expect("a notice was pushed");
        let TranscriptItem::Notice { is_error, text } = note else {
            panic!("the last item must be the copy's own report");
        };
        // Either outcome is fine on a machine without a clipboard; what is NOT
        // fine is a report that does not name what happened.
        if *is_error {
            assert!(
                text.contains("clipboard"),
                "a failure must name the thing that failed: {text}"
            );
        } else {
            assert!(
                text.contains("Markdown") && text.contains("words"),
                "a success must say what was copied and how much: {text}"
            );
        }
    }

    /// The rail has to FIT. A fourth tab at the old 86-px stride ends at
    /// `area.x + 348`, past the 336-px drawer and on top of the close button -
    /// stealing its clicks. This is the geometry check.
    #[test]
    fn the_stats_tab_rail_fits_the_drawer_and_misses_the_close_button() {
        let mut app = sample_app();
        app.inspector_open = true;
        app.inspector_tab = InspectorTab::Stats;
        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);

        let tabs: Vec<Rect> = app
            .hits
            .iter()
            .filter_map(|(r, h)| match h {
                WsHit::SwitchInspectorTab(_) => Some(*r),
                _ => None,
            })
            .collect();
        assert_eq!(tabs.len(), 4, "four tabs, all of them clickable");
        // The drawer's right edge, derived rather than assumed: the close button
        // is drawn at `area.x + area.w - 32` and is 24 wide, so its right edge is
        // 8px inside the drawer. Deriving it from the paint keeps this test
        // honest if the drawer ever moves.
        let close = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::ToggleInspector))
            .map(|(r, _)| *r)
            .expect("a close button");
        let drawer_right = close.x + close.w + 8.0;
        for t in &tabs {
            assert!(
                t.x + t.w <= drawer_right,
                "a tab escapes the drawer: {:?} past {}",
                t,
                drawer_right
            );
        }
        for t in &tabs {
            let overlaps = t.x < close.x + close.w
                && t.x + t.w > close.x
                && t.y < close.y + close.h
                && t.y + t.h > close.y;
            assert!(!overlaps, "a tab sits on top of the close button: {t:?}");
        }
    }

    /// A click on the dimmed backdrop must reach the scrim, not the control behind
    /// the modal.
    ///
    /// `paint_overlay` drew the dim but never pushed a hit region for it, and
    /// `handle_click` scans `hits` in reverse taking the first match - so a click
    /// on Settings' backdrop landed on the Stop pill, a session row or the send
    /// button behind it, and clicking empty backdrop did nothing rather than
    /// dismissing. Both halves are checked here: a scrim hit exists, and it is
    /// found BEFORE the card's own controls.
    #[test]
    fn a_click_on_the_modal_backdrop_reaches_the_scrim_not_the_control_behind_it() {
        for overlay in [OverlayKind::Settings, OverlayKind::Automations, OverlayKind::ModelPicker] {
            let mut app = sample_app();
            app.active_session_id = Some("ses_1".into());
            app.overlay = overlay;
            // Populate the controls that used to steal the click.
            app.automations = vec!["nightly audit".into()];

            let mut painter = Painter::new(1280, 800, 1.0);
            app.paint(&mut painter);

            // The scrim must be found at the top-left corner — dead centre of
            // "clicked the empty backdrop".
            let scrim = app
                .hits
                .iter()
                .find(|(r, hit)| matches!(hit, WsHit::CloseOverlay) && r.x <= 0.5 && r.y <= 0.5);
            assert!(
                scrim.is_some(),
                "{overlay:?} must push a scrim hit covering the window, or the backdrop is click-through"
            );
            let (r, _) = scrim.unwrap();
            assert_eq!((r.w, r.h), (1280.0, 800.0), "the scrim must cover the whole window");

            // And resolving a click on it must close the overlay, not mutate the
            // control underneath. `handle_click` scans in REVERSE, which is
            // exactly the order that made the old behaviour wrong.
            let before = app.automations.clone();
            app.handle_click(20.0, 20.0);
            assert_eq!(app.overlay, OverlayKind::None, "clicking the backdrop must dismiss the modal");
            assert_eq!(app.automations, before, "the backdrop click must not touch the state behind it");
            // And it must report the click as handled, so the window does not also
            // treat it as a click on the window itself.
            let handled = app.handle_click(20.0, 20.0);
            assert!(handled, "a click on the scrim must be reported as handled");
        }
    }

    /// A modal must swallow keystrokes that belong to the hidden composer.
    ///
    /// The overlay block in `handle_key` only `return`ed for Providers and
    /// CommandPalette, so Settings, Automations, ModelPicker and Skills fell
    /// through its catch-all into the main match — where an ordinary character
    /// typed into the composer, Backspace deleted from it, and Enter SUBMITTED A
    /// TURN from behind the modal. Nothing caught it because every existing test
    /// ran with `overlay == None`.
    ///
    /// The loop makes the property modal-generic, so a per-overlay special case
    /// cannot pass. The final `"user textz"` assertion is load-bearing: an
    /// unconditional `return` at the top of `handle_key` would also fix the leak
    /// and would break that, so it pins the constraint the fix must keep.
    #[test]
    fn a_modal_swallows_keystrokes_that_belong_to_the_hidden_composer() {
        for kind in [
            OverlayKind::Settings,
            OverlayKind::Automations,
            OverlayKind::ModelPicker,
            OverlayKind::Skills,
        ] {
            let mut app = sample_app();
            app.active_session_id = Some("ses_1".into());
            app.overlay = kind;
            app.composer = String::new();
            app.caret = 0;
            // The state before Escape resets it, which is what made the leak real.
            app.focus = WsFocus::Composer;

            app.handle_key(Some("a"), None);
            assert!(app.composer.is_empty(), "with {kind:?} open, 'a' leaked into the composer: {:?}", app.composer);

            app.handle_key(None, Some(NamedKey::Space));
            assert_eq!(app.composer, "", "with {kind:?} open, Space leaked into the composer");

            // Non-empty, because `submit_composer` early-returns on empty and the
            // Backspace arm is guarded on `caret > 0` — an empty-composer test
            // would pass trivially on the broken code.
            app.composer = "user text".into();
            app.caret = app.composer.chars().count();
            app.handle_key(None, Some(NamedKey::Backspace));
            assert_eq!(app.composer, "user text", "with {kind:?} open, Backspace deleted from the composer");

            app.composer = "user text".into();
            app.handle_key(None, Some(NamedKey::Enter));
            assert!(
                !app.pending_cmds.iter().any(|c| matches!(
                    c, WorkspaceCmd::SendPrompt { content, .. } if content == "user text")),
                "with {kind:?} open, Enter dispatched SendPrompt from behind the modal"
            );
            assert_eq!(app.composer, "user text", "with {kind:?} open, Enter must not consume the composer text");

            app.handle_key(None, Some(NamedKey::Escape));
            assert_eq!(app.overlay, OverlayKind::None, "Escape must close {kind:?}");
            app.handle_key(Some("z"), None);
            assert_eq!(app.composer, "user textz", "typing with no overlay open must still work");
        }
    }

    /// Tab walks the three document surfaces in order and never lands on the
    /// overlay-search focus: that one belongs to a modal, and a Tab that put the
    /// caret there while no modal was open would type into nothing.
    #[test]
    fn tab_cycles_the_document_surfaces_in_order() {
        let mut app = WorkspaceApp::new();
        assert_eq!(app.focus, WsFocus::Composer);
        for expected in [WsFocus::Sidebar, WsFocus::Stream, WsFocus::Composer] {
            app.handle_key(None, Some(NamedKey::Tab));
            assert_eq!(app.focus, expected);
        }
    }

    /// Escape belongs to the slash picker first, and only then to the turn.
    ///
    /// The picker's Escape arm sits above the generic one. If it ever moves
    /// below, dismissing a `/` list would STOP the running turn - the key doing
    /// the most destructive thing available while looking like a dismissal.
    #[test]
    fn escape_in_the_slash_picker_does_not_stop_a_running_turn() {
        let mut app = sample_app();
        app.session_running = true;
        app.active_session_id = Some("ses_1".into());
        app.focus = WsFocus::Composer;
        app.slash_options = vec![SlashOption { name: "/plan".into(), desc: "plan first".into() }];
        app.composer = "/pl".into();
        app.caret = 3;
        assert!(app.slash_picker_active(), "the fixture must have the picker open");

        app.handle_key(None, Some(NamedKey::Escape));
        assert!(
            !app.pending_cmds.iter().any(|c| matches!(c, WorkspaceCmd::StopSession(_))),
            "the picker's Escape must not reach the session stop"
        );

        // With no picker, Escape is the stop it always was.
        app.composer = "hello".into();
        app.caret = 5;
        assert!(!app.slash_picker_active());
        app.handle_key(None, Some(NamedKey::Escape));
        assert!(
            app.pending_cmds.iter().any(|c| matches!(c, WorkspaceCmd::StopSession(id) if id == "ses_1")),
            "with no picker, Escape must stop the running turn"
        );
    }

    /// The picker must still be keyboard-driven after the fall-through closed.
    ///
    /// Its ArrowUp/ArrowDown/Enter arms moved INTO the overlay block to stay
    /// reachable. A fix that closes the hole without moving them would pass the
    /// test above and silently dead the picker's keyboard.
    #[test]
    fn the_model_picker_is_still_keyboard_driven_after_the_leak_was_closed() {
        let mut app = WorkspaceApp::new();
        app.model_catalog = vec![ModelGroup {
            name: "schizodev".into(),
            models: vec![
                ModelRow { id: "alpha".into(), max_context_tokens: Some(128_000), kind: "unknown".into() },
                ModelRow { id: "beta".into(), max_context_tokens: None, kind: "unknown".into() },
            ],
        }];
        app.model = "alpha".into();
        app.open_model_picker();

        app.handle_key(None, Some(NamedKey::ArrowDown));
        assert_eq!(app.model_picker_idx, 1, "ArrowDown must still move the highlight");
        app.handle_key(None, Some(NamedKey::Enter));
        assert!(
            app.pending_cmds.iter().any(|c| matches!(c, WorkspaceCmd::SetModel(m) if m == "beta")),
            "Enter must still dispatch the highlighted model"
        );
        assert_eq!(app.overlay, OverlayKind::None, "a successful pick closes the picker");

        // And a letter behind the picker still must not reach the composer.
        let mut app2 = WorkspaceApp::new();
        app2.overlay = OverlayKind::ModelPicker;
        app2.handle_key(Some("q"), None);
        assert!(app2.composer.is_empty(), "a letter behind the picker must not reach the composer");
    }

    /// Tab in the provider form must reach the search box it starts from.
    ///
    /// `(field % 3) + 1` mapped 0→1→2→3→1, so field 0 was unreachable after the
    /// first Tab — and it is the only field with a visible caret.
    #[test]
    fn tab_in_the_provider_form_reaches_the_search_box_it_starts_from() {
        let mut app = sample_app();
        app.overlay = OverlayKind::Providers;
        // The guard requires a selected provider, which is correct: Tab cycles
        // the FORM's fields, and there is no form until something is selected.
        app.provider_selected_idx = Some(0);
        app.provider_edit_field = 0;
        let mut seen = vec![app.provider_edit_field];
        for _ in 0..6 {
            app.handle_key(None, Some(NamedKey::Tab));
            seen.push(app.provider_edit_field);
        }
        // 0→1→2→3→0→1→2: search must be revisited, never skipped twice.
        assert_eq!(seen, vec![0, 1, 2, 3, 0, 1, 2], "Tab must cycle through all four fields and back to search");
    }

    #[test]
    fn paint_renders_distinct_regions_without_panicking_at_narrow_and_wide_sizes() {
        let mut app = sample_app();
        let mut painter = Painter::new(620, 420, 1.0);
        app.paint(&mut painter);
        assert!(!app.hits.is_empty());

        let mut wide = Painter::new(1280, 800, 1.0);
        app.paint(&mut wide);
        assert!(wide.count_rgb(ThemeTokens::DARK.bg_base) > 0);
        assert!(wide.count_rgb(ThemeTokens::DARK.bg_sidebar) > 0);
        assert!(wide.count_rgb(ThemeTokens::DARK.accent_green) > 0);
    }

    /// The native window paints the operator's palette, not the build's.
    ///
    /// `const T: ThemeTokens = ThemeTokens::DARK` made every paint reference a
    /// compile-time constant, so this is the check that it stopped being true:
    /// with `theme` set to LIGHT, the surface must actually paint light colours
    /// and must NOT paint the dark ones. A theme the field accepts but the paint
    /// ignores would pass every other test in this module.
    #[test]
    fn the_native_window_paints_the_theme_the_config_names() {
        let mut app = sample_app();
        app.theme = Theme::builtin("light", "Daylight", ThemeTokens::LIGHT);
        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);

        assert!(
            painter.count_rgb(ThemeTokens::LIGHT.bg_base) > 0,
            "the light base colour must actually be painted"
        );
        assert!(
            painter.count_rgb(ThemeTokens::LIGHT.bg_sidebar) > 0,
            "the light sidebar must be painted, not the dark one"
        );
        assert!(
            painter.count_rgb(ThemeTokens::LIGHT.accent_green) > 0,
            "the light accent must be painted"
        );
        // And the dark palette must be GONE, not merely outnumbered. If this
        // fails, some paint path is still reading a constant.
        assert_eq!(
            painter.count_rgb(ThemeTokens::DARK.bg_base),
            0,
            "the dark base colour must not appear when the theme is light"
        );
        assert_eq!(
            painter.count_rgb(ThemeTokens::DARK.bg_sidebar),
            0,
            "the dark sidebar must not appear when the theme is light"
        );
    }

    /// `by_name` is what the update path calls, so it is the one place a
    /// config string becomes pixels. Asserted here rather than only in
    /// `ui_infra` because this is the call site that would break silently.
    #[test]
    fn a_theme_name_from_the_config_becomes_the_paint_palette() {
        let mut app = sample_app();
        app.theme = Theme::by_name("light");
        let mut painter = Painter::new(900, 600, 1.0);
        app.paint(&mut painter);
        assert!(painter.count_rgb(ThemeTokens::LIGHT.bg_base) > 0);
        assert_eq!(painter.count_rgb(ThemeTokens::DARK.bg_base), 0);

        // And an unknown name answers dark, exactly as `by_name` promises.
        let mut app = sample_app();
        app.theme = Theme::by_name("neon");
        let mut painter = Painter::new(900, 600, 1.0);
        app.paint(&mut painter);
        assert!(painter.count_rgb(ThemeTokens::DARK.bg_base) > 0);
    }

    /// A theme that carries a `bg_base` gradient paints bands, not the flat
    /// base colour: the top rows read as the start colour and the bottom rows
    /// as the end colour. Anything else would mean the gradient is silently
    /// dropped -- the flat colour would look identical to a theme that never
    /// asked for a gradient.
    #[test]
    fn a_gradient_theme_paints_a_gradient_not_a_flat_base() {
        let mut app = sample_app();
        let mut theme = Theme::builtin("tester", "Tester", ThemeTokens::DARK);
        theme.gradients.insert(
            "bg_base".to_string(),
            crate::ui_infra::ThemeGradient {
                from: [0x00, 0x00, 0x00],
                to: [0xff, 0x00, 0x00],
                angle_deg: 180,
            },
        );
        app.theme = theme;

        let mut painter = Painter::new(320, 480, 1.0);
        app.paint(&mut painter);

        let px = painter.pixels();
        let width = 320usize;
        // Sample right of the sidebar (264px), which paints flat, so the
        // gradient columns are what we measure.
        let row_mean_red = |y: usize| -> u8 {
            let mut sum = 0u32;
            for x in 270..width {
                sum += px[(y * width + x) * 4] as u32;
            }
            (sum / (width - 270) as u32) as u8
        };
        let top = row_mean_red(4);
        let bottom = row_mean_red(480 - 5);
        assert!(
            (bottom as i32 - top as i32) > 80,
            "the bottom of the canvas must be much redder than the top: top={top} bottom={bottom}"
        );
        assert_eq!(painter.count_rgb(ThemeTokens::DARK.bg_base), 0, "the flat base must be gone");
    }

    /// A `gradient` surface style needs no stored gradient entry: the style
    /// derives the wash from base and card, and the native painter honours it
    /// through the same `gradient_for` the web twin reads. Painting the same
    /// palette flat and gradient must not produce the same pixels.
    #[test]
    fn a_gradient_surface_style_paints_bands_without_a_stored_gradient() {
        let theme = Theme::by_name("neon-dusk");
        assert!(theme.gradients.is_empty(), "a builtin stores no gradient entry");
        let g = theme.gradient_for("bg_base").expect("the style derives one");
        assert_eq!(g.from, ThemeTokens::NEON_DUSK.bg_base);
        assert_eq!(g.to, ThemeTokens::NEON_DUSK.bg_card);

        let mut flat = sample_app();
        flat.theme = theme.clone();
        flat.theme.design.surface_style = crate::ui_infra::SurfaceStyle::Flat;
        let mut gradated = sample_app();
        gradated.theme = theme;

        let mut a = Painter::new(640, 480, 1.0);
        flat.paint(&mut a);
        let mut b = Painter::new(640, 480, 1.0);
        gradated.paint(&mut b);
        assert_ne!(
            a.pixels(),
            b.pixels(),
            "the gradient surface style must change what the window paints"
        );
    }

    /// `glass` paints translucent panes over the base on the native side.
    ///
    /// The software painter has no backdrop blur, so this is an alpha blend
    /// and nothing more - the test measures the blend, not a frost that does
    /// not exist. The nominal sidebar colour must not survive opaque.
    #[test]
    fn a_glass_surface_style_blends_panes_over_the_base() {
        let theme = Theme::by_name("slate-glass");
        assert_eq!(theme.design.surface_style, crate::ui_infra::SurfaceStyle::Glass);
        let mut app = sample_app();
        app.theme = theme.clone();
        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);

        let base = ThemeTokens::SLATE_GLASS.bg_base;
        let pane = ThemeTokens::SLATE_GLASS.bg_sidebar;
        let alpha = theme.surface_alpha("bg_sidebar");
        assert!(alpha < 255, "the sidebar is supposed to be a pane");
        // The painter's alpha blend is integer arithmetic with a truncating
        // divide (tray.rs `fill_rect_alpha`), so the expectation is the same
        // arithmetic rather than a float rounding that could differ by one.
        let expected = [0, 1, 2].map(|i| {
            ((u32::from(pane[i]) * u32::from(alpha)
                + u32::from(base[i]) * u32::from(255 - alpha))
                / 255) as u8
        });
        assert!(
            painter.count_rgb(expected) > 0,
            "the sidebar never painted its blend {expected:?}"
        );
        let opaque = painter.count_rgb(pane);
        assert!(
            opaque < 264,
            "the sidebar painted opaque - the glass personality was dropped ({opaque} px)"
        );
        // The base stays the opaque backdrop behind every pane.
        assert!(
            painter.pixels().chunks_exact(4).all(|p| p[3] == 255),
            "a glass pane must composite onto the opaque base, not leave holes"
        );
    }

    /// The theme's radius reaches the native painter: the composer corner is
    /// read from `ThemeDesign`, not from the fixed layout constant.
    #[test]
    fn the_native_window_reads_the_themes_radius() {
        let mut sharp = sample_app();
        sharp.theme.design.radius = crate::ui_infra::RadiusStyle::Sharp;
        let mut round = sample_app();
        round.theme.design.radius = crate::ui_infra::RadiusStyle::Round;
        let mut a = Painter::new(900, 600, 1.0);
        sharp.paint(&mut a);
        let mut b = Painter::new(900, 600, 1.0);
        round.paint(&mut b);
        assert_ne!(
            a.pixels(),
            b.pixels(),
            "two radius styles must not paint the same corners"
        );
    }

    /// The design the manifest resolves is applied to the live theme - the
    /// native half of "both surfaces read one answer".
    #[test]
    fn the_manifest_design_reaches_the_live_theme() {
        let mut app = sample_app();
        assert_eq!(app.theme.design, crate::ui_infra::ThemeDesign::default());
        let (link, upd_tx) = WorkspaceLink::test_channels();
        app.link = Some(link);
        upd_tx
            .send(WorkspaceUpdate::Design(crate::ui_infra::ThemeDesign {
                radius: crate::ui_infra::RadiusStyle::Sharp,
                surface_style: crate::ui_infra::SurfaceStyle::Glass,
                ..crate::ui_infra::ThemeDesign::default()
            }))
            .expect("queue the design");
        app.drain_updates();
        assert_eq!(app.theme.design.radius, crate::ui_infra::RadiusStyle::Sharp);
        assert_eq!(
            app.theme.design.surface_style,
            crate::ui_infra::SurfaceStyle::Glass
        );
    }

    /// The theme picker: a click applies AND persists, and the keyboard is the
    /// same control. This is the native half of Appearance parity.
    #[test]
    fn the_theme_picker_applies_and_persists_the_clicked_theme() {
        let mut app = sample_app();
        app.overlay = OverlayKind::ThemePicker;
        app.paint(&mut Painter::new(900, 700, 1.0));

        // Every shipped theme is a clickable row, and the rows for the ones
        // beyond the first are distinct hit regions.
        let rows: Vec<usize> = app
            .hits
            .iter()
            .filter_map(|(_, h)| match h {
                WsHit::PickTheme(i) => Some(*i),
                _ => None,
            })
            .collect();
        // The catalog is longer than the picker's window, so the visible rows
        // are one contiguous slice - but every one of them is a real hit region
        // for its OWN catalog index, and the keyboard can reach the rest.
        assert!(!rows.is_empty(), "the picker paints at least one theme row");
        assert!(
            rows.len() <= crate::ui_infra::BUILTIN_THEMES.len(),
            "the window cannot paint more rows than the catalog"
        );
        assert_eq!(
            rows,
            (rows[0]..rows[0] + rows.len()).collect::<Vec<_>>(),
            "the visible rows must be a contiguous window of catalog indices"
        );

        // Click the second row (sepia).
        let sepia_r = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::PickTheme(1)))
            .map(|(r, _)| *r)
            .expect("the second theme row");
        assert!(app.handle_click(sepia_r.x + sepia_r.w * 0.5, sepia_r.y + sepia_r.h * 0.5));

        assert_eq!(app.overlay, OverlayKind::None, "picking closes the picker");
        assert_eq!(app.theme_name, "sepia");
        // The palette is actually applied, not just named.
        assert!(app.pending_cmds.iter().any(|c| matches!(
            c,
            WorkspaceCmd::SaveConfigField { key, value }
                if *key == "theme" && value.as_str() == Some("sepia")
        )), "the click must persist the theme slug through the config");

        let mut painter = Painter::new(900, 700, 1.0);
        app.paint(&mut painter);
        assert!(
            painter.count_rgb(crate::ui_infra::ThemeTokens::SEPIA.bg_base) > 0,
            "the window must paint the picked theme's base colour"
        );
    }

    /// The keyboard half: arrows move the highlight and Enter applies the
    /// highlighted row, without touching the composer behind the overlay.
    #[test]
    fn the_theme_picker_takes_arrow_keys_and_enter() {
        let mut app = sample_app();
        app.overlay = OverlayKind::ThemePicker;
        app.theme_picker_idx = 0;
        app.composer = "typed behind the picker".into();

        app.handle_key(None, Some(NamedKey::ArrowDown));
        assert_eq!(app.theme_picker_idx, 1, "ArrowDown moves the highlight");
        app.handle_key(None, Some(NamedKey::ArrowDown));
        assert_eq!(app.theme_picker_idx, 2);
        app.handle_key(None, Some(NamedKey::ArrowUp));
        assert_eq!(app.theme_picker_idx, 1);
        app.handle_key(None, Some(NamedKey::Enter));

        assert_eq!(app.overlay, OverlayKind::None, "Enter applies and closes");
        assert_eq!(app.theme_name, "sepia");
        assert!(
            app.pending_cmds.iter().any(|c| matches!(
                c,
                WorkspaceCmd::SaveConfigField { key, value }
                    if *key == "theme" && value.as_str() == Some("sepia")
            )),
            "Enter must persist the highlighted theme"
        );
        assert_eq!(app.composer, "typed behind the picker", "the keys must not reach the composer");
    }

    /// The window follows the keyboard: with more themes than rows, walking
    /// to the last one must paint it (and give it a hit region), not leave the
    /// highlight off-screen.
    #[test]
    fn the_theme_picker_window_follows_the_keyboard() {
        let mut app = sample_app();
        app.overlay = OverlayKind::ThemePicker;
        app.theme_picker_idx = 0;
        let last = crate::ui_infra::BUILTIN_THEMES.len() - 1;
        for _ in 0..last {
            app.handle_key(None, Some(NamedKey::ArrowDown));
        }
        assert_eq!(app.theme_picker_idx, last);
        app.paint(&mut Painter::new(900, 700, 1.0));
        assert!(
            app.hits
                .iter()
                .any(|(_, h)| matches!(h, WsHit::PickTheme(i) if *i == last)),
            "the highlighted last row must be painted and clickable"
        );
        assert!(
            !app.hits.iter().any(|(_, h)| matches!(h, WsHit::PickTheme(0))),
            "the first row must have scrolled out of the window"
        );
    }

    /// Settings must expose the door: a picker with no way in is a feature
    /// nobody can reach.
    /// The context pill answers the question it asks: WHAT THE CONTEXT IS, not
    /// "open settings" - which is where its click used to land.
    /// The queue tray acts: the row's steer button promotes THIS prompt, the remove
    /// button takes it back out, and the busy guard stops a double-click from
    /// sending two of the same request.
    #[test]
    fn the_queue_tray_steers_and_removes() {
        let mut app = sample_app();
        app.queue = vec![QueueRow {
            queue_id: "q2".into(),
            content: "second thing".into(),
            position: 2,
        }];
        app.active_session_id = Some("ses_1".into());
        app.paint(&mut Painter::new(1280, 800, 1.0));

        let steer = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::QueueSteer(q) if q == "q2"))
            .map(|(r, _)| *r)
            .expect("the steer button for THAT prompt");
        assert!(app.handle_click(steer.x + steer.w * 0.5, steer.y + steer.h * 0.5));
        assert!(
            app.pending_cmds.iter().any(|c| matches!(
                c,
                WorkspaceCmd::SteerQueued { session_id, queue_id }
                    if session_id == "ses_1" && queue_id == "q2"
            )),
            "the steer button must promote the row's own prompt"
        );

        // Remove. The steer above set the busy guard, exactly as a real
        // request would, so it has to be cleared the way the worker's answer
        // clears it - otherwise the second click is the guard working, not a bug.
        app.queue_busy = None;
        let remove = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::QueueRemove(q) if q == "q2"))
            .map(|(r, _)| *r)
            .expect("the remove button");
        assert!(app.handle_click(remove.x + remove.w * 0.5, remove.y + remove.h * 0.5));
        assert!(
            app.pending_cmds.iter().any(|c| matches!(
                c,
                WorkspaceCmd::RemoveQueued { session_id, queue_id }
                    if session_id == "ses_1" && queue_id == "q2"
            )),
            "the remove button must take out the row's own prompt"
        );
    }

    /// A promoted steer's words are DRAWN. A steer is the one send the server never
    /// echoes with a UserMessage event, so without this the operator's own words
    /// exist only in the model's context.
    #[test]
    fn a_steered_prompts_words_are_drawn_once() {
        let mut app = sample_app();
        let (link, upd_tx) = WorkspaceLink::test_channels();
        app.link = Some(link);
        upd_tx
            .send(WorkspaceUpdate::SteeredWords("steer these words".into()))
            .expect("queue the words");
        app.drain_updates();
        let drawn = app
            .items
            .iter()
            .filter(|i| matches!(i, TranscriptItem::User { text, .. } if text == "steer these words"))
            .count();
        assert_eq!(drawn, 1, "the steer's words must be drawn exactly once");

        // A duplicate echo of the same words draws nothing more.
        upd_tx
            .send(WorkspaceUpdate::SteeredWords("steer these words".into()))
            .expect("queue the echo");
        app.drain_updates();
        let again = app
            .items
            .iter()
            .filter(|i| matches!(i, TranscriptItem::User { text, .. } if text == "steer these words"))
            .count();
        assert_eq!(again, 1, "a duplicate echo must not draw the words twice");
    }

    /// A SUCCESS is visible, not just a failure.
    ///
    /// `ErrorNote` pushed a transcript Notice; `StatusNote` wrote only
    /// `status_note`, which has no reader in this crate. So the window reported
    /// every failure and swallowed every confirmation: "Renamed",
    /// "Conversation deleted", "Context compacted", "Permission approved" and
    /// "Activated …" all evaporated. The operator saw a control do nothing,
    /// then learned it had worked from the sidebar. Both arms go to the same
    /// place now, so this is the assertion the asymmetry did not have.
    #[test]
    fn a_successful_action_says_so_in_the_transcript() {
        let mut app = sample_app();
        let (link, upd_tx) = WorkspaceLink::test_channels();
        app.link = Some(link);
        upd_tx
            .send(WorkspaceUpdate::StatusNote("Renamed".into()))
            .expect("queue the confirmation");
        app.drain_updates();
        assert!(
            app.items.iter().any(|i| matches!(
                i,
                TranscriptItem::Notice { is_error: false, text } if text == "Renamed"
            )),
            "a success must be drawn, not only written to a field nobody reads: {:?}",
            app.items.last()
        );
    }

    /// A finished turn ends with its own footer: the steps it took and how long
    /// it took. That summary used to be the second write-only line in the crate
    /// (`status_note`), so a completed turn ended with no footer at all.
    #[test]
    fn a_completed_turn_reports_its_steps_and_duration() {
        let mut app = sample_app();
        app.apply_event(
            HarnessEvent::SessionCompleted {
                session_id: "ses_1".into(),
                final_answer: "done".into(),
                total_steps: 7,
                duration_secs: 41.7,
            },
            false,
        );
        assert!(
            app.items.iter().any(|i| matches!(
                i,
                TranscriptItem::Notice { is_error: false, text }
                    if text.contains("7 steps") && text.contains("41.7s")
            )),
            "the turn's own summary must be drawn: {:?}",
            app.items.last()
        );

        // A replay rebuilds the transcript rather than appending to it, so the
        // footer is drawn again exactly once for the same event - never twice
        // for one turn.
        let mut replayed = sample_app();
        replayed.apply_event(
            HarnessEvent::SessionCompleted {
                session_id: "ses_1".into(),
                final_answer: "done".into(),
                total_steps: 7,
                duration_secs: 41.7,
            },
            true,
        );
        let footers = replayed
            .items
            .iter()
            .filter(|i| matches!(
                i,
                TranscriptItem::Notice { is_error: false, text } if text.contains("7 steps")
            ))
            .count();
        assert_eq!(footers, 1, "one turn, one footer, replayed or live");
    }

    /// A second click while a request is in flight is refused, not sent: the
    /// server would answer 404 for a prompt that has already left the queue.
    #[test]
    fn a_busy_queue_refuses_a_second_action() {
        let mut app = sample_app();
        app.queue = vec![QueueRow {
            queue_id: "q2".into(),
            content: "second thing".into(),
            position: 2,
        }];
        app.active_session_id = Some("ses_1".into());
        app.queue_busy = Some("q2".into());
        app.paint(&mut Painter::new(1280, 800, 1.0));
        let steer = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::QueueSteer(q) if q == "q2"))
            .map(|(r, _)| *r)
            .expect("the steer button");
        app.handle_click(steer.x + steer.w * 0.5, steer.y + steer.h * 0.5);
        assert!(
            !app.pending_cmds.iter().any(|c| matches!(c, WorkspaceCmd::SteerQueued { .. })),
            "a busy queue must not send a second promotion"
        );
        assert!(
            app.items.iter().any(|i| matches!(
                i,
                TranscriptItem::Notice { text, .. } if text.contains("already on its way")
            )),
            "and must say why - in the transcript, not in a status_note nobody reads: {:?}",
            app.items.last()
        );
    }

    #[test]
    fn the_context_pill_opens_the_breakdown_not_settings() {
        let mut app = sample_app();
        app.max_ctx_tokens = 128_000;
        app.ctx_tokens = 28_400;
        app.paint(&mut Painter::new(1280, 800, 1.0));
        let pill = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::OpenOverlay(OverlayKind::ContextBreakdown)))
            .map(|(r, _)| *r)
            .expect("the context pill must open the breakdown");
        app.handle_click(pill.x + pill.w * 0.5, pill.y + pill.h * 0.5);
        assert_eq!(app.overlay, OverlayKind::ContextBreakdown);
        assert!(
            app.overlay != OverlayKind::Settings,
            "the pill must not open Settings any more"
        );
        // And it asks for fresh numbers, with the id riding along.
        assert!(
            app.pending_cmds.iter().any(|c| matches!(
                c,
                WorkspaceCmd::LoadContextBreakdown { session_id } if session_id == "ses_1"
            )),
            "opening the breakdown must fetch this session's composition"
        );
    }

    /// A composition answer for a session the operator has left is not this
    /// conversation's numbers, so it is dropped rather than drawn.
    #[test]
    fn a_context_answer_for_another_session_is_dropped() {
        let mut app = sample_app();
        let (link, upd_tx) = WorkspaceLink::test_channels();
        app.link = Some(link);

        upd_tx
            .send(WorkspaceUpdate::ContextBreakdown {
                session_id: "ses_someone_else".into(),
                buckets: vec![("user".into(), 42, 1)],
                total_tokens: 42,
                message_count: 1,
            })
            .expect("queue the update");
        app.drain_updates();
        assert!(
            app.ctx_rows.is_empty(),
            "another session's composition must not appear on this one"
        );

        // The same answer for THIS session lands.
        let sid = app.active_session_id.clone().unwrap();
        upd_tx
            .send(WorkspaceUpdate::ContextBreakdown {
                session_id: sid,
                buckets: vec![("user".into(), 42, 1)],
                total_tokens: 42,
                message_count: 1,
            })
            .expect("queue the update");
        app.drain_updates();
        assert_eq!(app.ctx_rows.len(), 1);
        assert_eq!(app.ctx_rows[0].1, 42);
        assert!(app.ctx_loaded, "the rows are loaded, so the overlay draws them");
    }

    #[test]
    fn settings_opens_the_theme_picker() {
        let mut app = sample_app();
        app.overlay = OverlayKind::Settings;
        app.settings_section = SettingsSection::Appearance;
        app.paint(&mut Painter::new(900, 700, 1.0));
        assert!(
            app.hits.iter().any(|(_, h)| matches!(h, WsHit::OpenOverlay(OverlayKind::ThemePicker))),
            "the Settings card must have a way into the theme picker"
        );
    }

    /// Opening Appearance on a themed window highlights the LIVE theme, not
    /// the first row.
    #[test]
    fn opening_the_picker_highlights_the_live_theme() {
        let mut app = sample_app();
        app.theme_name = "forest".into();
        app.overlay = OverlayKind::Settings;
        app.settings_section = SettingsSection::Appearance;
        app.paint(&mut Painter::new(900, 700, 1.0));
        let door = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::OpenOverlay(OverlayKind::ThemePicker)))
            .map(|(r, _)| *r)
            .expect("the Appearance row");
        app.handle_click(door.x + door.w * 0.5, door.y + door.h * 0.5);
        assert_eq!(app.overlay, OverlayKind::ThemePicker);
        let expected = crate::ui_infra::BUILTIN_THEMES
            .iter()
            .position(|(slug, _, _)| *slug == "forest")
            .unwrap();
        assert_eq!(
            app.theme_picker_idx, expected,
            "the highlight must start on the theme that is live"
        );
    }

    /// A dropped TEXT file is attached as text the model can actually read.
    #[test]
    fn a_dropped_text_file_is_staged_as_text() {
        let dir = std::env::temp_dir().join(format!("harness-attach-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notes.txt");
        std::fs::write(&path, "the audit findings live here").unwrap();

        let mut app = sample_app();
        app.stage_file_path(&path).expect("a small text file stages");
        assert_eq!(app.staged_attachments.len(), 1);
        let a = &app.staged_attachments[0];
        assert_eq!(a.name, "notes.txt");
        assert_eq!(a.text_content.as_deref(), Some("the audit findings live here"));
        assert!(a.data_url.is_none(), "text is inlined, not base64'd");

        // The chips are drawn, with a way to take one back off.
        app.paint(&mut Painter::new(1280, 800, 1.0));
        assert!(
            app.hits.iter().any(|(_, h)| matches!(h, WsHit::AttachRemove(0))),
            "the staged file must have a removable chip"
        );

        app.remove_staged_attachment(0);
        assert!(app.staged_attachments.is_empty());
        app.paint(&mut Painter::new(1280, 800, 1.0));
        assert!(
            !app.hits.iter().any(|(_, h)| matches!(h, WsHit::AttachRemove(_))),
            "a removed attachment must leave no chip behind"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A dropped IMAGE is attached as a data URL, which is what a model call takes.
    #[test]
    fn a_dropped_image_is_staged_as_a_data_url() {
        let dir = std::env::temp_dir().join(format!("harness-attach-img-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("chart.png");
        std::fs::write(&path, [0x89, 0x50, 0x4e, 0x47, 1, 2, 3]).unwrap();

        let mut app = sample_app();
        app.stage_file_path(&path).expect("a small image stages");
        let a = &app.staged_attachments[0];
        assert_eq!(a.kind, "image");
        assert_eq!(a.mime_type, "image/png");
        let url = a.data_url.as_deref().unwrap_or("");
        let prefix = "data:image/png;base64,";
        assert!(url.starts_with(prefix), "got {url}");
        assert!(url.len() > prefix.len(), "the bytes must be in the URL");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Over the cap, the file is REFUSED in words rather than silently dropped.
    #[test]
    fn an_oversize_drop_is_refused_with_a_message() {
        let dir = std::env::temp_dir().join(format!("harness-attach-big-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("huge.txt");
        let big = vec![b'x'; WorkspaceApp::MAX_ATTACH_BYTES + 1];
        std::fs::write(&path, &big).unwrap();

        let mut app = sample_app();
        let err = app.stage_file_path(&path).expect_err("an oversize file must be refused");
        assert!(err.contains("MiB"), "the refusal must name the cap: {err}");
        assert!(
            app.staged_attachments.is_empty(),
            "a refused file must not be staged"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A dropped file's verdict lands in the transcript, either way - and the
    /// REFUSAL lands as an error Notice. Before this, the refusal was written to
    /// `status_note`, which has no reader, so an over-cap drop was silent.
    #[test]
    fn a_dropped_files_verdict_is_reported_in_the_transcript() {
        let dir = std::env::temp_dir().join(format!("harness-attach-report-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let good = dir.join("good.txt");
        std::fs::write(&good, "readable").unwrap();
        let mut app = sample_app();
        app.stage_file_and_report(&good);
        assert_eq!(app.staged_attachments.len(), 1);
        assert!(
            app.items.iter().any(|i| matches!(
                i,
                TranscriptItem::Notice { is_error: false, text } if text.contains("Attached good.txt")
            )),
            "an accepted drop must say so in the transcript"
        );

        // Over the cap: the refusal must be VISIBLE, not merely returned.
        let big = dir.join("big.bin");
        std::fs::write(&big, vec![b'x'; WorkspaceApp::MAX_ATTACH_BYTES + 16]).unwrap();
        let mut app2 = sample_app();
        app2.stage_file_and_report(&big);
        assert!(app2.staged_attachments.is_empty());
        assert!(
            app2.items.iter().any(|i| matches!(
                i,
                TranscriptItem::Notice { is_error: true, text } if text.contains("MiB")
            )),
            "an over-cap drop must report the refusal in the transcript, not drop it silently"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The send path carries the staged files exactly once, and clears them.
    #[test]
    fn sending_carries_the_staged_files_once() {
        let dir = std::env::temp_dir().join(format!("harness-attach-send-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ctx.rs");
        std::fs::write(&path, "fn main() {}").unwrap();

        let mut app = sample_app();
        app.stage_file_path(&path).unwrap();
        app.composer = "look at this".into();
        app.active_session_id = Some("ses_1".into());
        app.submit_composer();

        assert!(
            app.pending_cmds.iter().any(|c| matches!(
                c,
                WorkspaceCmd::SendPrompt { session_id, content, attachments, .. }
                    if session_id == "ses_1"
                        && content == "look at this"
                        && attachments.len() == 1
                        && attachments[0].name == "ctx.rs"
            )),
            "the send must carry the staged attachment with the prompt"
        );
        assert!(
            app.staged_attachments.is_empty(),
            "a staged attachment must not be sent twice"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The composer circle follows the web morph: Stop only while the turn
    /// runs AND the composer is empty. A draft - typed words or a staged
    /// file - replaces it with the send arrow, and the existing SendPrompt
    /// path decides steer vs queue. Idle keeps the send arrow it always
    /// had. The header pill keeps its own Stop hit throughout, so only the
    /// 30x30 composer circle is asserted here.
    #[test]
    fn the_composer_circle_morphs_from_stop_to_send_with_a_draft() {
        let mut app = sample_app();
        app.inspector_open = false;
        let composer_action = |app: &mut WorkspaceApp| {
            let mut painter = Painter::new(WORKSPACE_WIDTH as u32, WORKSPACE_HEIGHT as u32, 1.0);
            app.paint(&mut painter);
            app.hits
                .iter()
                .filter(|(r, hit)| {
                    r.w == 30.0 && r.h == 30.0 && matches!(hit, WsHit::SendPrompt | WsHit::StopOrContinue)
                })
                .map(|(_, hit)| format!("{hit:?}"))
                .collect::<Vec<_>>()
        };

        app.session_running = true;
        app.composer = String::new();
        assert_eq!(
            composer_action(&mut app),
            vec!["StopOrContinue".to_string()],
            "running with an empty composer must paint Stop"
        );

        app.composer = "steer this".into();
        assert_eq!(
            composer_action(&mut app),
            vec!["SendPrompt".to_string()],
            "running with a draft must paint Send, not Stop"
        );

        app.composer = String::new();
        app.staged_attachments.push(crate::engine::context::ChatAttachment {
            kind: "file".into(),
            name: "ctx.rs".into(),
            mime_type: "text/plain".into(),
            size_bytes: 10,
            data_url: None,
            text_content: Some("fn main() {}".into()),
        });
        assert_eq!(
            composer_action(&mut app),
            vec!["SendPrompt".to_string()],
            "a staged file alone must count as a draft"
        );
        app.staged_attachments.clear();

        app.session_running = false;
        assert_eq!(
            composer_action(&mut app),
            vec!["SendPrompt".to_string()],
            "idle must stay Send"
        );
    }

    ///
    /// A click on the fork glyph must fork THAT row's conversation.
    ///
    /// The glyph is pushed after the row's own hit so the reverse scan resolves
    /// to it, and the handler dispatches `ForkSession` for the row's id - not the
    /// active session's, which is the mistake a first-match scan would make.
    #[test]
    fn a_click_on_the_fork_glyph_forks_that_rows_conversation() {
        let mut app = sample_app();
        app.sessions = vec![
            SessionInfo {
                id: "ses_a".into(),
                task: "first".into(),
                status: "idle".into(),
                updated_at: "2026-12-01T00:00:00Z".into(),
                model: "m".into(),
                reasoning_effort: "high".into(),
            },
            SessionInfo {
                id: "ses_b".into(),
                task: "second".into(),
                status: "idle".into(),
                updated_at: "2026-12-01T00:00:00Z".into(),
                model: "m".into(),
                reasoning_effort: "high".into(),
            },
        ];
        // A different session is ACTIVE, so a fork bound to the active session
        // instead of the clicked row would fork the wrong conversation.
        app.active_session_id = Some("ses_a".into());
        app.active_turn_id = Some(7);

        // The sidebar is only drawn when it is expanded.
        app.sidebar_collapsed = false;
        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);

        // Find the SECOND row's fork glyph.
        let fork = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::SessionRowFork(1)));
        let (r, _) = *fork.expect("the second row's fork glyph must be hit-testable");
        // Clicking its centre must dispatch a fork for ses_b.
        let handled = app.handle_click(r.x + r.w * 0.5, r.y + r.h * 0.5);
        assert!(handled, "the click must be reported as handled");
        assert!(
            app.pending_cmds.iter().any(|c| matches!(
                c,
                WorkspaceCmd::ForkSession { session_id, turn_id }
                    if session_id == "ses_b" && *turn_id == Some(7)
            )),
            "the fork must target the clicked row's session, carrying the active turn"
        );

        // And the FIRST row's glyph forks the first row.
        let first = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::SessionRowFork(0)))
            .map(|(r, _)| *r)
            .expect("the first row's fork glyph must be hit-testable");
        app.handle_click(first.x + first.w * 0.5, first.y + first.h * 0.5);
        assert!(
            app.pending_cmds.iter().any(|c| matches!(
                c,
                WorkspaceCmd::ForkSession { session_id, .. } if session_id == "ses_a"
            )),
            "the first glyph must fork the first row, independently"
        );
    }

    /// The two glyphs must not overlap, and must not cover the row's title.
    ///
    /// A glyph drawn over the title is invisible clutter; a glyph drawn over
    /// another glyph steals its clicks.
    #[test]
    fn the_fork_glyph_sits_clear_of_the_title_and_of_its_neighbours() {
        let mut app = sample_app();
        app.sessions = vec![SessionInfo {
            id: "ses_a".into(),
            task: "a long conversation title that would run under the glyph".into(),
            status: "idle".into(),
            updated_at: "2026-12-01T00:00:00Z".into(),
            model: "m".into(),
            reasoning_effort: "high".into(),
        }];
        app.sidebar_collapsed = false;
        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);

        let fork = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::SessionRowFork(0)))
            .map(|(r, _)| *r)
            .expect("the fork glyph must be hit-testable");
        // 18x18, and inside the sidebar.
        assert!((fork.w - 18.0).abs() < 0.01, "the glyph is 18 wide, got {}", fork.w);
        assert!((fork.h - 18.0).abs() < 0.01, "the glyph is 18 tall, got {}", fork.h);
        assert!(fork.x + fork.w <= 1280.0, "the glyph stays inside the window");
        // It must sit clear of the row's own hit, so a click on it is a click on
        // it and not on the row behind.
        let row = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::SessionRow(0)))
            .map(|(r, _)| *r)
            .expect("the row must be hit-testable");
        assert!(
            fork.x >= row.x + row.w - 40.0,
            "the glyph must sit in the row's right margin, not over its title"
        );
    }

    /// The rename dialog seeds its draft from the current title, types at the
    /// caret, commits on Enter, and clears on Escape.
    ///
    /// Seeding matters: an empty field would make the operator retype a name
    /// they can already see, and Enter on a seeded field is the common path.
    #[test]
    fn the_rename_dialog_seeds_types_and_commits() {
        let mut app = sample_app();
        app.sessions = vec![SessionInfo {
            id: "ses_a".into(),
            task: "audit the prefix".into(),
            status: "idle".into(),
            updated_at: "2026-12-01T00:00:00Z".into(),
            model: "m".into(),
            reasoning_effort: "high".into(),
        }];
        app.sidebar_collapsed = false;
        let mut painter = Painter::new(1280, 800, 1.0);
        app.paint(&mut painter);

        // Click the rename glyph.
        let rename_r = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::SessionRowRename(0)))
            .map(|(r, _)| *r)
            .expect("the rename glyph must be hit-testable");
        assert!(app.handle_click(rename_r.x + rename_r.w * 0.5, rename_r.y + rename_r.h * 0.5));

        assert_eq!(app.overlay, OverlayKind::RenameSession, "the glyph opens the dialog");
        assert_eq!(app.rename_session_id.as_deref(), Some("ses_a"));
        // Seeded with the current title, caret at its end.
        assert_eq!(app.rename_draft, "audit the prefix");
        assert_eq!(app.rename_caret, "audit the prefix".chars().count());

        // Type at the caret: appends.
        app.handle_key(Some("X"), None);
        assert_eq!(app.rename_draft, "audit the prefixX");
        // Backspace removes the character BEFORE the caret.
        app.handle_key(None, Some(NamedKey::Backspace));
        assert_eq!(app.rename_draft, "audit the prefix");
        // Home + type inserts at the front.
        app.handle_key(None, Some(NamedKey::Home));
        app.handle_key(Some(">"), None);
        assert_eq!(app.rename_draft, ">audit the prefix");
        // ArrowLeft moves the caret, and typing inserts there.
        app.handle_key(None, Some(NamedKey::ArrowLeft));
        app.handle_key(Some("!"), None);
        // Caret was moved to 0 by Home, so "!" inserts at the front.
        assert_eq!(app.rename_draft, "!>audit the prefix");

        // Enter commits, carrying the whole draft.
        app.handle_key(None, Some(NamedKey::Enter));
        assert!(
            app.pending_cmds.iter().any(|c| matches!(
                c,
                WorkspaceCmd::RenameSession { session_id, title }
                    if session_id == "ses_a" && title == "!>audit the prefix"
            )),
            "Enter must dispatch RenameSession with the typed title"
        );
        assert_eq!(app.overlay, OverlayKind::None, "a commit closes the dialog");
        assert!(app.rename_session_id.is_none(), "and clears its state");
        assert!(app.rename_draft.is_empty());
    }

    /// Escape closes the dialog AND clears the draft, so a later rename starts
    /// clean rather than showing text the operator typed and abandoned.
    #[test]
    fn escape_closes_the_rename_dialog_and_clears_the_draft() {
        let mut app = sample_app();
        app.sessions = vec![SessionInfo {
            id: "ses_a".into(),
            task: "audit the prefix".into(),
            status: "idle".into(),
            updated_at: "2026-12-01T00:00:00Z".into(),
            model: "m".into(),
            reasoning_effort: "high".into(),
        }];
        app.sidebar_collapsed = false;
        app.paint(&mut Painter::new(1280, 800, 1.0));
        let rename_r = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::SessionRowRename(0)))
            .map(|(r, _)| *r)
            .expect("the rename glyph");
        app.handle_click(rename_r.x + rename_r.w * 0.5, rename_r.y + rename_r.h * 0.5);
        app.handle_key(Some("abandoned"), None);
        assert_eq!(app.rename_draft, "audit the prefixabandoned");

        app.handle_key(None, Some(NamedKey::Escape));
        assert_eq!(app.overlay, OverlayKind::None);
        assert!(app.rename_session_id.is_none(), "the session binding is cleared");
        assert!(app.rename_draft.is_empty(), "the draft is cleared, not left stale");
        assert_eq!(app.rename_caret, 0);

        // Reopening reseeds from the title, not from the abandoned draft.
        let rename_r = app
            .hits
            .iter()
            .rev()
            .find(|(_, h)| matches!(h, WsHit::SessionRowRename(0)))
            .map(|(r, _)| *r)
            .expect("the rename glyph again");
        app.handle_click(rename_r.x + rename_r.w * 0.5, rename_r.y + rename_r.h * 0.5);
        assert_eq!(app.rename_draft, "audit the prefix", "reseeds from the title");
    }

    /// A letter typed while the rename dialog is open must NOT reach the
    /// composer behind it, and the composer must keep working once it closes.
    #[test]
    fn the_rename_dialog_swallows_keystrokes_meant_for_the_composer() {
        let mut app = sample_app();
        app.active_session_id = Some("ses_1".into());
        app.overlay = OverlayKind::RenameSession;
        app.rename_session_id = Some("ses_1".into());
        app.rename_draft = String::new();
        app.handle_key(Some("a"), None);
        assert_eq!(app.rename_draft, "a", "the letter reaches the rename field");
        assert!(app.composer.is_empty(), "and NOT the composer behind the dialog");
        app.handle_key(None, Some(NamedKey::Space));
        assert_eq!(app.rename_draft, "a ", "Space goes to the field too");
        assert_eq!(app.composer, "", "still not the composer");

        app.handle_key(None, Some(NamedKey::Escape));
        app.handle_key(Some("z"), None);
        assert_eq!(app.composer, "z", "typing works again with no overlay open");
    }

    /// Save commits the rename and Cancel discards it.
    ///
    /// This is also the proof that the dead-hit check's "unhandled RenameSave"
    /// report was a FALSE POSITIVE: the arm exists, but at column 0, so a check
    /// that assumes 12-space indentation misses it. The button works; the check
    /// was wrong about what it could see.
    #[test]
    fn the_save_and_cancel_buttons_commit_and_discard_the_rename() {
        let mut app = sample_app();
        app.sessions = vec![SessionInfo {
            id: "ses_a".into(),
            task: "audit the prefix".into(),
            status: "idle".into(),
            updated_at: "2026-12-01T00:00:00Z".into(),
            model: "m".into(),
            reasoning_effort: "high".into(),
        }];
        app.sidebar_collapsed = false;

        // --- Save ---
        app.paint(&mut Painter::new(1280, 800, 1.0));
        let rename_r = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::SessionRowRename(0)))
            .map(|(r, _)| *r)
            .expect("the rename glyph");
        app.handle_click(rename_r.x + rename_r.w * 0.5, rename_r.y + rename_r.h * 0.5);
        app.rename_draft = "new title".into();
        app.rename_caret = app.rename_draft.chars().count();

        // The dialog is open, so its buttons are painted.
        app.overlay = OverlayKind::RenameSession;
        app.paint(&mut Painter::new(1280, 800, 1.0));
        let save = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::RenameSave))
            .map(|(r, _)| *r)
            .expect("the Save button must be hit-testable");
        assert!(app.handle_click(save.x + save.w * 0.5, save.y + save.h * 0.5));
        assert!(
            app.pending_cmds.iter().any(|c| matches!(
                c,
                WorkspaceCmd::RenameSession { session_id, title }
                    if session_id == "ses_a" && title == "new title"
            )),
            "Save must dispatch RenameSession with the typed title"
        );
        assert_eq!(app.overlay, OverlayKind::None, "Save closes the dialog");
        assert!(app.rename_session_id.is_none(), "and clears its state");

        // --- Cancel ---
        // Clear the queue from the Save half, or the assertion below sees a
        // command that Cancel did not dispatch.
        app.pending_cmds.clear();
        app.overlay = OverlayKind::RenameSession;
        app.rename_session_id = Some("ses_a".into());
        app.rename_draft = "typed and abandoned".into();
        app.paint(&mut Painter::new(1280, 800, 1.0));
        let cancel = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::RenameCancel))
            .map(|(r, _)| *r)
            .expect("the Cancel button must be hit-testable");
        app.handle_click(cancel.x + cancel.w * 0.5, cancel.y + cancel.h * 0.5);
        assert_eq!(app.overlay, OverlayKind::None, "Cancel closes the dialog");
        assert!(
            !app.pending_cmds.iter().any(|c| matches!(c, WorkspaceCmd::RenameSession { .. })),
            "Cancel must dispatch NOTHING - it discards"
        );
        assert!(app.rename_draft.is_empty(), "and the draft goes with it");
    }

    /// A click on the delete glyph OPENS a confirmation and changes nothing.
    #[test]
    fn the_delete_glyph_asks_before_it_acts() {
        let mut app = sample_app();
        app.sessions = vec![SessionInfo {
            id: "ses_a".into(),
            task: "audit the prefix".into(),
            status: "idle".into(),
            updated_at: "2026-12-01T00:00:00Z".into(),
            model: "m".into(),
            reasoning_effort: "high".into(),
        }];
        app.sidebar_collapsed = false;
        app.paint(&mut Painter::new(1280, 800, 1.0));

        let del_r = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::SessionRowDelete(0)))
            .map(|(r, _)| *r)
            .expect("the delete glyph must be hit-testable");
        assert!(app.handle_click(del_r.x + del_r.w * 0.5, del_r.y + del_r.h * 0.5));

        assert_eq!(app.overlay, OverlayKind::ConfirmDeleteSession);
        assert_eq!(app.pending_delete_session.as_deref(), Some("ses_a"));
        // NOTHING destructive has been sent. (A click can queue an unrelated session
        // attach if the row was not the active one; that is not a deletion.)
        assert!(
            !app.pending_cmds.iter().any(|c| matches!(c, WorkspaceCmd::DeleteSession(_))),
            "the glyph must only open the card, not dispatch a deletion"
        );

        // The card paints its confirm and cancel buttons.
        app.paint(&mut Painter::new(1280, 800, 1.0));
        assert!(app.hits.iter().any(|(_, h)| matches!(h, WsHit::DeleteConfirm)));
        assert!(app.hits.iter().any(|(_, h)| matches!(h, WsHit::DeleteCancel)));
    }

    /// Confirm sends the deletion; Cancel does not.
    #[test]
    fn confirm_sends_the_deletion_and_cancel_does_not() {
        let mut app = sample_app();
        app.sessions = vec![SessionInfo {
            id: "ses_a".into(),
            task: "audit the prefix".into(),
            status: "idle".into(),
            updated_at: "2026-12-01T00:00:00Z".into(),
            model: "m".into(),
            reasoning_effort: "high".into(),
        }];
        app.pending_delete_session = Some("ses_a".into());
        app.overlay = OverlayKind::ConfirmDeleteSession;
        app.paint(&mut Painter::new(1280, 800, 1.0));
        let confirm = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::DeleteConfirm))
            .map(|(r, _)| *r)
            .expect("the confirm button");
        app.handle_click(confirm.x + confirm.w * 0.5, confirm.y + confirm.h * 0.5);
        assert!(
            app.pending_cmds.iter().any(|c| matches!(c, WorkspaceCmd::DeleteSession(id) if id == "ses_a")),
            "confirm must send DeleteSession for that session"
        );
        assert_eq!(app.overlay, OverlayKind::None, "and close the card");
        // `take`, not `clone`: the id is gone.
        assert!(app.pending_delete_session.is_none());
        // A second click cannot double-delete, because the hit is gone.
        let before = app.pending_cmds.len();
        app.paint(&mut Painter::new(1280, 800, 1.0));
        let confirm2 = app.hits.iter().find(|(_, h)| matches!(h, WsHit::DeleteConfirm));
        if let Some((r, _)) = confirm2 {
            app.handle_click(r.x + r.w * 0.5, r.y + r.h * 0.5);
        }
        assert_eq!(app.pending_cmds.len(), before, "no second DELETE was dispatched");

        // Cancel.
        let mut app = sample_app();
        // A fresh app, so the confirm half's queue is not this test's problem.
        // `sample_app` itself can leave a queued command, so start empty.
        app.pending_cmds.clear();
        app.pending_delete_session = Some("ses_a".into());
        app.overlay = OverlayKind::ConfirmDeleteSession;
        app.paint(&mut Painter::new(1280, 800, 1.0));
        let cancel = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::DeleteCancel))
            .map(|(r, _)| *r)
            .expect("the cancel button");
        app.handle_click(cancel.x + cancel.w * 0.5, cancel.y + cancel.h * 0.5);
        assert!(app.pending_cmds.is_empty(), "cancel must dispatch NOTHING");
        assert!(app.pending_delete_session.is_none());
    }

    /// The load-bearing test: EVERY exit that is not the Delete button cancels.
    ///
    /// Deletion here is unrecoverable - five plain DELETEs, no soft-delete
    /// column, no undelete route - so a close path that leaves a pending id
    /// behind means a later confirm deletes the WRONG conversation. There are
    /// three ways out of the card and all three must drop the id.
    #[test]
    fn every_exit_that_is_not_the_delete_button_cancels() {
        // 1. Escape.
        {
            let mut app = sample_app();
            app.overlay = OverlayKind::ConfirmDeleteSession;
            app.pending_delete_session = Some("ses_target".into());
            app.handle_key(None, Some(NamedKey::Escape));
            assert_eq!(app.overlay, OverlayKind::None, "Escape closes");
            assert!(app.pending_delete_session.is_none(), "Escape drops the pending id");
        }
        // 2. The backdrop / the card's own x (both resolve to CloseOverlay).
        {
            let mut app = sample_app();
            app.overlay = OverlayKind::ConfirmDeleteSession;
            app.pending_delete_session = Some("ses_target".into());
            app.paint(&mut Painter::new(1280, 800, 1.0));
            app.handle_click(2.0, 2.0); // top-left corner = the scrim
            assert_eq!(app.overlay, OverlayKind::None, "the backdrop closes");
            assert!(
                app.pending_delete_session.is_none(),
                "the backdrop drops the pending id"
            );
        }
        // 3. Cancel.
        {
            let mut app = sample_app();
            app.overlay = OverlayKind::ConfirmDeleteSession;
            app.pending_delete_session = Some("ses_target".into());
            // The keys must not reach the composer behind the card either.
            app.composer = "typed behind a modal".into();
            app.handle_key(Some("a"), None);
            assert!(app.composer.is_empty() || app.composer == "typed behind a modal",
                "a letter behind the delete card must not reach the composer");
            app.handle_key(None, Some(NamedKey::Escape));
            assert!(app.pending_delete_session.is_none(), "Escape drops it here too");
        }
    }

    /// The native half of the no-unthemed-colour guard.
    ///
    /// `ui_infra::no_colour_outside_the_theme_blocks_needs_a_theme_token` sweeps
    /// the stylesheet and `tray_harness` guards the console's ink; this file had no
    /// sweep of its own, and it carried THIRTEEN hardcoded greys - the same class
    /// the CSS guard removed from `style.css`. A grey is a colour the operator's
    /// theme choice cannot reach: under a light palette a dark hairline is a
    /// smear, and the Appearance picker - the one surface whose whole job is
    /// showing themes - showed dark chips on a light card.
    ///
    /// The sweep reads this module's own source at compile time, exactly as the
    /// CSS one reads the stylesheet, so a grey pasted back in fails the suite
    /// again rather than shipping for a palette nobody tested.
    ///
    /// The exemption list is five lines long and every one is a FIXTURE rather than
    /// a painting: the two gradient endpoints a fade needs to be visible, and the
    /// three greys the tests below assert are ABSENT, which a test can only do by
    /// naming them. A mask image is the other exemption the CSS guard names, and
    /// this file draws none.
    #[test]
    fn no_colour_outside_the_theme_in_the_native_workspace_needs_a_theme_token() {
        const SRC: &str = include_str!("wgpu_workspace.rs");
        // A needle is what exempts a line, so the reason sits NEXT TO the needle
        // instead of in a line number that drifts the moment anything above moves.
        const EXEMPT: [(&str, &str); 5] = [
            (
                "from: [0x00, 0x00, 0x00]",
                "the gradient fixture fades from black so its bands are visible",
            ),
            (
                "to: [0xff, 0x00, 0x00]",
                "the gradient fixture fades to red so its bands are visible",
            ),
            (
                "[0x24, 0x26, 0x2c]",
                "the chip test asserts the wash is NOT this grey, so it must name it",
            ),
            (
                "[0x2c, 0x2e, 0x36]",
                "the chip test asserts the wash is NOT this grey, so it must name it",
            ),
            (
                "[0x1d, 0x20, 0x2a]",
                "the edge test asserts the hairline is NOT this grey, so it must name it",
            ),
        ];

        /// A complete `[0xNN, 0xNN, 0xNN]` triple, or `None`.
        ///
        /// Longer arrays are not triples: the PNG magic bytes a drop test writes
        /// begin the same way and owe the theme nothing.
        fn hex_triple(inner: &str) -> Option<[u8; 3]> {
            let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
            if parts.len() != 3 {
                return None;
            }
            let mut out = [0u8; 3];
            for (slot, part) in out.iter_mut().zip(parts) {
                let hex = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X"))?;
                if hex.len() != 2 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return None;
                }
                *slot = u8::from_str_radix(hex, 16).ok()?;
            }
            Some(out)
        }

        let mut strays = Vec::new();
        for (n, raw) in SRC.lines().enumerate() {
            // Prose ABOUT a grey is not a painting of one.
            let code = raw.trim_start();
            if code.starts_with("//") || code.starts_with('*') {
                continue;
            }
            if EXEMPT.iter().any(|(needle, _)| raw.contains(needle)) {
                continue;
            }
            let mut rest = raw;
            while let Some(open) = rest.find('[') {
                let after = &rest[open + 1..];
                let Some(close) = after.find(']') else { break };
                if let Some(rgb) = hex_triple(&after[..close]) {
                    strays.push(format!(
                        "{}: {rgb:?} is painted from a literal, not a theme token",
                        n + 1
                    ));
                    break;
                }
                rest = &after[close + 1..];
            }
        }
        assert!(
            strays.is_empty(),
            "these colour themselves without a theme token: {:#?}",
            strays
        );
    }

    /// The pixel at one logical coordinate, the way a capture reads the frame.
    fn sample_px(painter: &Painter, x: f32, y: f32) -> [u8; 3] {
        let w = painter.width() as usize;
        let px = painter.pixels();
        let at = (y.round() as usize * w + x.round() as usize) * 4;
        [px[at], px[at + 1], px[at + 2]]
    }

    /// Paint the Providers overlay the way an operator opens it: one connected
    /// provider (so the badge chip paints), one selected preset (so the row wash
    /// paints) and no pointer, so nothing depends on hover timing.
    fn providers_scene(tokens: ThemeTokens) -> (Painter, Rect, Rect) {
        let mut app = sample_app();
        app.theme = Theme::builtin("", "", tokens);
        app.connected_providers = vec![ConnectedProviderInfo {
            id: "nvidia".into(),
            name: "Nvidia".into(),
            api_base: "https://integrate.api.nvidia.com/v1".into(),
            default_model: "nvidia/nemotron-3-nano".into(),
        }];
        app.provider_selected_idx = Some(0);
        app.overlay = OverlayKind::Providers;
        let mut painter = Painter::new(900, 700, 1.0);
        app.paint(&mut painter);
        let row = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::SelectProviderPreset(0)))
            .map(|(r, _)| *r)
            .expect("the first preset row has a hit region");
        let connected = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::SelectConnectedProvider(id) if id == "nvidia"))
            .map(|(r, _)| *r)
            .expect("the connected row has a hit region");
        let badge = Rect {
            x: connected.x + connected.w - 76.0,
            y: connected.y + 5.0,
            w: 66.0,
            h: 18.0,
        };
        (painter, row, badge)
    }

    /// The picker's chips are the theme's ink, not a fixed grey.
    ///
    /// The Appearance picker is the one surface whose whole job is showing
    /// themes, and the Providers list reuses its two chips: a 6% wash of the ink
    /// for a hovered or selected row, and a 12% one for the badge behind a label.
    /// Both are derived the way the web derives `--hover-surface` and
    /// `--hover-surface-strong`, so they move with the palette instead of staying
    /// `#24262c` and `#2c2e36` on every one of them.
    ///
    /// The dark palette keeps the look the literals were standing in for - the
    /// chips are a LIGHTER step over the card, in ink that is still far from the
    /// body text - while a light palette finally gets a wash a light card can
    /// carry rather than a dark smear on white.
    #[test]
    fn the_pickers_chips_are_a_wash_of_the_themes_ink() {
        for tokens in [ThemeTokens::DARK, ThemeTokens::LIGHT] {
            let card = tokens.bg_card;
            let ink = tokens.text_primary;
            let dark_theme = tokens == ThemeTokens::DARK;
            let (painter, row, badge) = providers_scene(tokens);
            let row_wash = sample_px(&painter, row.x + 6.0, row.y + row.h * 0.5);
            let badge_wash = sample_px(&painter, badge.x + 4.0, badge.y + badge.h * 0.5);

            for (what, painted) in [("row wash", row_wash), ("badge wash", badge_wash)] {
                // A wash sits strictly between the card and the ink, on either
                // palette: neither the card itself nor the body text.
                assert!(
                    painted[0] > card[0] && painted[0] < ink[0]
                        || painted[0] < card[0] && painted[0] > ink[0],
                    "theme {}: the {what} must be a step of ink over the card, not {painted:?} \
                     over card {card:?}",
                    tokens.slug()
                );
                if dark_theme {
                    assert!(
                        painted[0] > card[0],
                        "theme {}: the {what} must stay a LIGHTER step over a dark card, got {painted:?}",
                        tokens.slug()
                    );
                }
            }
            // The badge is the stronger wash, as the 12% is stronger than the 6%.
            let row_lift = row_wash[0].abs_diff(card[0]);
            let badge_lift = badge_wash[0].abs_diff(card[0]);
            assert!(
                badge_lift > row_lift,
                "theme {}: the badge (12%) must lift further off the card than the row (6%), \
                 got row lift {row_lift} and badge lift {badge_lift}",
                tokens.slug()
            );
        }
    }

    /// The fixed greys are gone at the site they used to be, on EVERY palette.
    ///
    /// The sweep above keeps a literal out of the source; this reads the pixels it
    /// used to land in. Sampled at the chip's own coordinates rather than counted
    /// across the canvas: an anti-aliased text pixel IS legitimately that value on
    /// a light palette - the ink composited over the white card - so a count of 0
    /// would be asserting something no correct paint can promise.
    ///
    /// `#24262c` and `#2c2e36` were what the Providers overlay painted on every
    /// palette. On the dark one they were a plausible hover, which is why only the
    /// light palette can tell a derivation from a grey: there the old chip was a
    /// dark smear, and the derived one is a wash a light card can carry.
    #[test]
    fn the_old_picker_greys_are_not_painted_at_the_chips() {
        let (painter, row, badge) = providers_scene(ThemeTokens::LIGHT);
        for (what, painted) in [
            ("row wash", sample_px(&painter, row.x + 6.0, row.y + row.h * 0.5)),
            ("badge wash", sample_px(&painter, badge.x + 4.0, badge.y + badge.h * 0.5)),
        ] {
            assert_ne!(
                painted,
                [0x24, 0x26, 0x2c],
                "theme light: the {what} is the grey it replaced"
            );
            assert_ne!(
                painted,
                [0x2c, 0x2e, 0x36],
                "theme light: the {what} is the grey it replaced"
            );
        }
    }

    /// The surface edges read the theme's own hairlines.
    ///
    /// Five edges were `#1d202a` - sidebar, footer, nav, inspector seam and
    /// inspector header - which a light theme painted as dark stripes across a
    /// white console. They are now the same `border_subtle`/`border_card` the web
    /// paints for the same edges, so each theme gets its own edge.
    #[test]
    fn the_surface_edges_paint_the_themes_hairline_not_a_grey() {
        let layout = crate::ui_infra::LayoutSpec::WEB_PARITY;
        for tokens in [ThemeTokens::DARK, ThemeTokens::LIGHT] {
            let mut app = sample_app();
            app.theme = Theme::builtin("", "", tokens);
            app.inspector_open = true;
            let mut painter = Painter::new(1280, 800, 1.0);
            app.paint(&mut painter);

            // The sidebar's right edge and the nav's bottom edge, sampled at
            // their coordinates, must not be the grey the other themes left.
            for (what, at) in [
                ("sidebar edge", (layout.sidebar_w - 1.0, 300.0)),
                ("nav edge", (400.0, layout.top_nav_h - 1.0)),
            ] {
                assert_ne!(
                    sample_px(&painter, at.0, at.1),
                    [0x1d, 0x20, 0x2a],
                    "theme {}: the {what} still paints #1d202a",
                    tokens.slug()
                );
            }
        }
    }

    /// Clicking a swarm worker opens its sub-conversation: the load rides to
    /// the worker, the answer fills the Swarm tab, the composer becomes the
    /// message box that posts to it, and Escape goes back.
    #[test]
    fn clicking_a_swarm_worker_opens_its_conversation_and_the_composer_replies() {
        let mut app = sample_app();
        app.active_session_id = Some("ses_1".into());
        app.apply_event(
            HarnessEvent::SubagentSpawned {
                subagent_id: "sub_a".into(),
                role: "researcher".into(),
                task: "read the docs".into(),
                parent_id: None,
            },
            false,
        );
        app.inspector_open = true;
        app.inspector_tab = InspectorTab::Swarm;
        app.paint(&mut Painter::new(1280, 800, 1.0));

        // The row is a real hit region, and clicking it opens the view.
        let row = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, WsHit::OpenWorker(0)))
            .map(|(r, _)| *r)
            .expect("the worker row has no hit region");
        assert!(app.handle_click(row.x + row.w * 0.5, row.y + row.h * 0.5));
        let view = app.worker_view.as_ref().expect("clicking a worker opens its conversation");
        assert_eq!(view.sub_id, "sub_a");
        assert!(view.loading);
        assert!(
            app.pending_cmds.iter().any(|c| matches!(
                c,
                WorkspaceCmd::LoadWorkerConversation { session_id, sub_id }
                    if session_id == "ses_1" && sub_id == "sub_a"
            )),
            "the click must ask the worker for the conversation"
        );

        // The answer arrives and fills the view.
        let (link, upd_tx) = WorkspaceLink::test_channels();
        app.link = Some(link);
        upd_tx
            .send(WorkspaceUpdate::WorkerView {
                sub_id: "sub_a".into(),
                lines: vec!["@sub_a · researcher · running".into()],
                read_only: false,
            })
            .expect("queue the conversation");
        app.drain_updates();
        assert_eq!(
            app.worker_view.as_ref().unwrap().lines,
            vec!["@sub_a · researcher · running"],
            "the fetched conversation must reach the tab"
        );

        // The composer is the message box: Enter posts to THIS worker.
        app.link = None;
        app.composer = "keep going".into();
        app.submit_composer();
        assert!(
            app.pending_cmds.iter().any(|c| matches!(
                c,
                WorkspaceCmd::PostWorkerMessage { session_id, sub_id, content }
                    if session_id == "ses_1" && sub_id == "sub_a" && content == "keep going"
            )),
            "the composer must post to the open worker, not start a session turn"
        );
        assert!(app.composer.is_empty());

        // A retired worker is read-only: nothing is sent.
        app.worker_view.as_mut().unwrap().read_only = true;
        app.composer = "hello".into();
        app.submit_composer();
        assert!(!app.pending_cmds.iter().any(|c| matches!(
            c,
            WorkspaceCmd::PostWorkerMessage { content, .. } if content == "hello"
        )), "a retired worker must not be messaged");
        app.composer.clear();

        // Escape leaves the view and keeps the swarm list.
        app.handle_key(None, Some(NamedKey::Escape));
        assert!(app.worker_view.is_none(), "Escape returns to the swarm list");
    }

    // ---- projects in the sidebar ----------------------------------------

    /// Every row the sidebar paints must be clickable AS ITSELF.
    ///
    /// The rail painted projects and a `+` with no hit regions at all: controls
    /// that look live and do nothing. The check is the click handler's own
    /// resolution - the reverse scan of `hits` - so a rect off by the row
    /// height fails here rather than in the operator's hands. Run at a short
    /// and a tall height, because the project list is measured into the column
    /// and the two sizes give it different room.
    #[test]
    fn every_painted_sidebar_row_resolves_to_itself() {
        for h in [320.0_f32, 800.0] {
            let mut app = sample_app();
            app.projects = vec![
                ProjectInfo { id: "p1".into(), name: "Harness".into(), is_active: true, session_count: 3 },
                ProjectInfo { id: "p2".into(), name: "Scraper".into(), is_active: false, session_count: 0 },
            ];
            app.project_form_open = true;
            let mut painter = Painter::new(L.sidebar_w as u32, h as u32, 1.0);
            let mut texts = Vec::new();
            let hovered = app.hover.clone();
            let is_hovered = |id: &WsHit| hovered.as_ref() == Some(id);
            app.paint_sidebar(&mut painter, &mut texts, h, &is_hovered);

            let rows: Vec<(Rect, WsHit)> = app
                .hits
                .iter()
                .filter(|(_, hit)| matches!(hit, WsHit::ProjectRow(_) | WsHit::SessionRow(_)))
                .cloned()
                .collect();
            assert!(!rows.is_empty(), "at h={h} the rail must paint at least one row");
            for (rect, hit) in rows {
                let cx = rect.x + rect.w * 0.5;
                let cy = rect.y + rect.h * 0.5;
                let resolved = app
                    .hits
                    .iter()
                    .rev()
                    .find(|(r, _)| rect_contains(*r, cx, cy))
                    .map(|(_, h)| h.clone());
                assert_eq!(
                    resolved,
                    Some(hit.clone()),
                    "at h={h} the centre of {hit:?} resolved to {resolved:?}"
                );
            }

            // The conversation `+` is a hit that actually starts a conversation,
            // not just a painted glyph.
            let conv_plus = app
                .hits
                .iter()
                .find(|(_, h)| *h == WsHit::NewKnowledgeSession)
                .map(|(r, _)| *r)
                .expect("the conversation +");
            assert!(app.handle_click(
                conv_plus.x + conv_plus.w * 0.5,
                conv_plus.y + conv_plus.h * 0.5
            ));
            assert!(
                app.pending_cmds
                    .iter()
                    .any(|c| matches!(c, WorkspaceCmd::CreateAndSelect { .. })),
                "the conversation + must create a conversation"
            );

            // The affordances are hit regions too, and the Create button exists
            // exactly while its form does.
            for want in [WsHit::NewProject, WsHit::NewKnowledgeSession, WsHit::ProjectFormSubmit] {
                assert!(
                    app.hits.iter().any(|(_, h)| *h == want),
                    "at h={h} {want:?} must be painted and clickable"
                );
            }
        }
    }

    #[test]
    fn a_project_row_selects_that_project_and_the_marker_follows_the_server() {
        let mut app = sample_app();
        app.projects = vec![
            ProjectInfo { id: "p1".into(), name: "Harness".into(), is_active: true, session_count: 3 },
            ProjectInfo { id: "p2".into(), name: "Scraper".into(), is_active: false, session_count: 0 },
        ];
        app.paint(&mut Painter::new(1280, 800, 1.0));
        let row = app
            .hits
            .iter()
            .find(|(_, h)| *h == WsHit::ProjectRow(1))
            .map(|(r, _)| *r)
            .expect("the second project row");
        assert!(app.handle_click(row.x + row.w * 0.5, row.y + row.h * 0.5));
        assert!(
            app.pending_cmds
                .iter()
                .any(|c| matches!(c, WorkspaceCmd::SelectProject(id) if id == "p2")),
            "clicking a project must switch to it"
        );

        // The marker is the SERVER's answer: a Projects update with p2 active
        // is what moves it, not the click.
        let (link, upd_tx) = WorkspaceLink::test_channels();
        app.link = Some(link);
        upd_tx
            .send(WorkspaceUpdate::Projects(vec![
                ProjectInfo { id: "p1".into(), name: "Harness".into(), is_active: false, session_count: 3 },
                ProjectInfo { id: "p2".into(), name: "Scraper".into(), is_active: true, session_count: 0 },
            ]))
            .expect("queue the project list");
        app.drain_updates();
        assert_eq!(
            app.projects.iter().find(|p| p.is_active).map(|p| p.id.as_str()),
            Some("p2")
        );
    }

    #[test]
    fn the_project_plus_opens_a_form_that_creates_a_project() {
        let mut app = sample_app();
        app.paint(&mut Painter::new(1280, 800, 1.0));
        let plus = app
            .hits
            .iter()
            .find(|(_, h)| *h == WsHit::NewProject)
            .map(|(r, _)| *r)
            .expect("the project +");
        assert!(app.handle_click(plus.x + plus.w * 0.5, plus.y + plus.h * 0.5));
        assert!(app.project_form_open);
        for ch in "api service".chars() {
            app.handle_key(Some(&ch.to_string()), None);
        }
        assert_eq!(app.project_name, "api service");
        app.handle_key(None, Some(NamedKey::Enter));
        assert!(!app.project_form_open);
        assert!(app.pending_cmds.iter().any(
            |c| matches!(c, WorkspaceCmd::CreateProject { name } if name == "api service")
        ));

        // The Create button is the mouse half of the same submit.
        app.project_form_open = true;
        app.project_name = "second".into();
        app.paint(&mut Painter::new(1280, 800, 1.0));
        let create = app
            .hits
            .iter()
            .find(|(_, h)| *h == WsHit::ProjectFormSubmit)
            .map(|(r, _)| *r)
            .expect("the create button");
        assert!(app.handle_click(create.x + create.w * 0.5, create.y + create.h * 0.5));
        assert!(app.pending_cmds.iter().any(
            |c| matches!(c, WorkspaceCmd::CreateProject { name } if name == "second")
        ));
    }

    // ---- the settings hub ------------------------------------------------

    /// The hub's rows are MEASURED: no two painted rows may overlap, and every
    /// row must sit inside the card's page pane. Run for every section at a
    /// short and a tall window, at the top and the bottom of the scroll - the
    /// old card put Appearance at a fixed y that the Server/Theme lines were
    /// painted straight through.
    #[test]
    fn settings_rows_never_overlap_and_stay_inside_the_card() {
        for (w, h) in [(420.0_f32, 320.0_f32), (1280.0, 800.0)] {
            let card = overlay_card_rect(w, h, SETTINGS_CARD_CAP);
            let content = settings_content_rect(card);
            assert!(content.w > 0.0 && content.h > 0.0, "the pane must exist at {w}x{h}");
            for sec in SettingsSection::ALL {
                let mut app = sample_app();
                app.settings_section = sec;
                let items = app.settings_items();
                let max_scroll = items.len().saturating_sub(1);
                for scroll in [0, max_scroll] {
                    let rows = layout_settings(&items, content, scroll);
                    assert!(!rows.is_empty(), "{sec:?} painted nothing at {w}x{h}");
                    if scroll > 0 {
                        assert!(
                            rows.iter().any(|(i, _)| *i == items.len() - 1),
                            "{sec:?} at {w}x{h} cannot scroll to its last row"
                        );
                    }
                    for (idx, r) in &rows {
                        assert!(
                            r.x >= content.x - 0.01
                                && r.x + r.w <= content.x + content.w + 0.01
                                && r.y >= content.y - 0.01
                                && r.y + r.h <= content.y + content.h + 0.01,
                            "{sec:?} row {idx} at scroll {scroll} escapes the card pane: {r:?} vs {content:?}"
                        );
                        for (jdx, o) in &rows {
                            if jdx <= idx {
                                continue;
                            }
                            let overlap = r.x < o.x + o.w
                                && r.x + r.w > o.x
                                && r.y < o.y + o.h
                                && r.y + r.h > o.y;
                            assert!(
                                !overlap,
                                "{sec:?} rows {idx} and {jdx} overlap at {w}x{h}: {r:?} / {o:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_settings_hub_mirrors_the_web_rail_and_takes_the_keyboard() {
        let mut app = sample_app();
        app.overlay = OverlayKind::Settings;
        app.paint(&mut Painter::new(900, 700, 1.0));
        for sec in SettingsSection::ALL {
            assert!(
                app.hits
                    .iter()
                    .any(|(_, h)| matches!(h, WsHit::SettingsSection(s) if *s == sec)),
                "{sec:?} must be in the rail"
            );
        }
        assert_eq!(app.settings_section, SettingsSection::Memory);
        app.handle_key(None, Some(NamedKey::Tab));
        assert_eq!(app.settings_section, SettingsSection::Providers);
        app.handle_key(None, Some(NamedKey::Tab));
        assert_eq!(app.settings_section, SettingsSection::Appearance);
        app.handle_key(None, Some(NamedKey::ArrowDown));
        assert_eq!(app.settings_idx, 1);
        // A letter with the hub open must not reach the composer.
        app.handle_key(Some("q"), None);
        assert!(app.composer.is_empty());
    }

    #[test]
    fn enter_in_appearance_applies_and_persists_the_selected_theme() {
        let mut app = sample_app();
        app.overlay = OverlayKind::Settings;
        app.settings_section = SettingsSection::Appearance;
        // Heading, Note, then the theme rows in catalog order.
        app.settings_idx = 2 + 3;
        app.paint(&mut Painter::new(900, 700, 1.0));
        app.handle_key(None, Some(NamedKey::Enter));
        let picked = crate::ui_infra::BUILTIN_THEMES[3].0;
        assert_eq!(app.theme_name, picked);
        assert_eq!(app.overlay, OverlayKind::None);
        assert!(app.pending_cmds.iter().any(|c| matches!(
            c,
            WorkspaceCmd::SaveConfigField { key, value }
                if *key == "theme" && value.as_str() == Some(picked)
        )));
    }

    #[test]
    fn enter_on_a_segment_cycles_it_and_persists() {
        let mut app = sample_app();
        app.overlay = OverlayKind::Settings;
        app.settings_section = SettingsSection::Memory;
        app.verbosity = VerbosityMode::Compact;
        // Heading, three KeyValues, then Display Verbosity.
        app.settings_idx = 4;
        app.paint(&mut Painter::new(900, 700, 1.0));
        app.handle_key(None, Some(NamedKey::Enter));
        assert_eq!(app.verbosity, VerbosityMode::Balanced);
        assert!(app.pending_cmds.iter().any(|c| matches!(
            c,
            WorkspaceCmd::SaveConfigField { key, value }
                if *key == "display_verbosity" && value.as_str() == Some("balanced")
        )));
    }

    #[test]
    fn the_orchestrator_section_edits_the_toggles_and_the_stall_model() {
        let mut app = sample_app();
        app.overlay = OverlayKind::Settings;
        app.settings_section = SettingsSection::Orchestrator;
        app.rsi_auto_swarm = true;
        app.paint(&mut Painter::new(900, 700, 1.0));
        let rsi = app
            .hits
            .iter()
            .find(|(_, h)| *h == WsHit::ToggleRsiAutoSwarm)
            .map(|(r, _)| *r)
            .expect("the RSI toggle");
        app.handle_click(rsi.x + rsi.w * 0.5, rsi.y + rsi.h * 0.5);
        assert!(!app.rsi_auto_swarm);
        assert!(app.pending_cmds.iter().any(|c| matches!(
            c,
            WorkspaceCmd::SaveConfigField { key, value }
                if *key == "rsi_auto_swarm" && *value == serde_json::json!(false)
        )));

        // The model field takes typing only while focused, and Enter saves it.
        let field = app
            .hits
            .iter()
            .find(|(_, h)| *h == WsHit::FocusStallModel)
            .map(|(r, _)| *r)
            .expect("the stall model field");
        app.handle_click(field.x + field.w * 0.5, field.y + field.h * 0.5);
        assert!(app.settings_editing_stall_model);
        for ch in "cheap-model".chars() {
            app.handle_key(Some(&ch.to_string()), None);
        }
        app.handle_key(None, Some(NamedKey::Enter));
        assert!(!app.settings_editing_stall_model);
        assert!(app.pending_cmds.iter().any(|c| matches!(
            c,
            WorkspaceCmd::SaveConfigField { key, value }
                if *key == "stall_monitor_model" && value.as_str() == Some("cheap-model")
        )));
    }

    #[test]
    fn the_security_section_shows_the_permission_mode_and_cycles_it() {
        let mut app = sample_app();
        app.overlay = OverlayKind::Settings;
        app.settings_section = SettingsSection::Security;
        app.permission_mode = "safe".into();
        app.paint(&mut Painter::new(900, 700, 1.0));
        assert!(
            app.last_drawn_texts.iter().any(|t| t.contains("Permission mode: safe")),
            "the section must show the live mode: {:?}",
            app.last_drawn_texts
        );
        let content = settings_content_rect(overlay_card_rect(900.0, 700.0, SETTINGS_CARD_CAP));
        let cycle = app
            .hits
            .iter()
            .find(|(r, h)| {
                *h == WsHit::TogglePermMode
                    && rect_contains(content, r.x + r.w * 0.5, r.y + r.h * 0.5)
            })
            .map(|(r, _)| *r)
            .expect("the cycle control");
        app.handle_click(cycle.x + cycle.w * 0.5, cycle.y + cycle.h * 0.5);
        assert_eq!(app.permission_mode, "autonomous");
        assert!(app.pending_cmds.iter().any(|c| matches!(
            c,
            WorkspaceCmd::SaveConfigField { key, value }
                if *key == "permissions_mode" && value.as_str() == Some("autonomous")
        )));
    }
}
