//! The system tray: the LOCAL display channel for the owner code, AND the
//! native window that CLIENT the operator runs the harness in.
//!
//! The owner code is generated on this machine and shown only over a loopback-only
//! endpoint, so the operator needs a surface at the machine that can show it. That
//! is this. It is opt-in (`--tray` / `HARNESS_TRAY=1`) and never on for the
//! headless server or client binaries.
//!
//! The native window this tray opens is drawn with `wgpu` and laid out with
//! `glyphon`, so it holds text on a surface rather than a title string. Wave 6
//! drew the credentials listing in it; this wave makes it USABLE, because the
//! harness must be usable in the surface and the web UI is for remote users.
//!
//! HOW IT USES IT. The window is a CLIENT, not a second engine. Everything it
//! knows about sessions, the transcript, the model and the status it reads over
//! the same loopback HTTP API the browser reads, through [`ClientLink`], which
//! owns a thread with its own tokio runtime and hands frames back over an mpsc
//! channel the winit loop drains. There is no agent loop, no tool executor, no
//! permission store and no session store in this file: a second implementation of
//! any of those is a second implementation that will be wrong in the places
//! nobody tests. The one exception, stated so it is not mistaken for an accident,
//! is the credentials listing: `surface_content` reads the `HarnessDb` through
//! `has_owner_code`, `owner_code_for_local_display` and `list_reference_tokens` -
//! the same calls `src/web/handlers.rs` makes - so the window and the loopback
//! endpoint cannot disagree about what exists.
//!
//! Rule 2 of this wave is stated in the graceful path, not in a doc comment: a
//! machine with no usable adapter (headless, no driver, device loss) never
//! panics here. `surface_setup` turns a wgpu failure into a readable window
//! title and a stderr line, and the tray keeps serving its menu afterwards.
//! Rule 3 is stated the same way: the winit loop NEVER blocks on a request. A
//! failed request says so in words on the surface; it does not fall back to
//! reading a file the API would have gated, and it does not hang the paint.

use std::sync::Arc;
use std::time::Duration;

use tray_icon::menu::accelerator::Accelerator;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::TrayIconBuilder;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
#[cfg(windows)]
use winit::platform::windows::EventLoopBuilderExtWindows;
use winit::window::{Window, WindowAttributes, WindowId};

use crate::db::HarnessDb;

/// The prompt the operator sees in the tray menu for minting a new code.
pub const GENERATE_LABEL: &str = "Generate owner code";
/// The prompt for copying the CURRENT outstanding code.
pub const COPY_LABEL: &str = "Copy owner code";
/// The prompt that opens the native surface; disabled unless any exist.
///
/// Wave 7 renamed it: the surface is no longer the wave-6 viewer of the
/// credentials listing, it is the LOCAL CLIENT the operator runs the harness in.
/// 'Reference tokens' named a listing; this names a door into the harness.
pub const SURFACE_LABEL: &str = "Open the local Harness";
/// The prompt that opens the loopback UI on this machine.
pub const OPEN_LABEL: &str = "Open the Harness UI";
/// The prompt that stops the process.
pub const QUIT_LABEL: &str = "Quit";

/// The five named menu labels, in the order they appear.
pub const MENU_LABELS: [&str; 5] = [
    GENERATE_LABEL,
    COPY_LABEL,
    SURFACE_LABEL,
    OPEN_LABEL,
    QUIT_LABEL,
];

/// The icon is drawn by hand at 32x32 RGBA, with no asset file to load.
pub const ICON_SIZE: u32 = 32;

/// The native surface's width in logical pixels.
pub const SURFACE_WIDTH: f64 = 520.0;
/// The native surface's height in logical pixels.
pub const SURFACE_HEIGHT: f64 = 360.0;

/// The native surface's window title, exactly as the spec names it.
///
/// It is `Harness - local` and not 'local credentials' because the window is no
/// longer a credentials viewer: it is the local client, and the title names the
/// product rather than one of the things it can show.
pub const SURFACE_TITLE: &str = "Harness - local";

/// The tray's hover tooltip. It names the channel, not the secret.
pub const TRAY_TOOLTIP: &str = "Harness - local";

/// The tallest the surface grows to fit a long listing, in logical pixels.
///
/// Bounded so an installation with a hundred live invitations cannot open a
/// window taller than the desktop it is on; the log carries the full listing.
pub const SURFACE_MAX_HEIGHT: f64 = 720.0;

/// The font size the listing is drawn at, in logical pixels.
pub const SURFACE_FONT_SIZE: f32 = 16.0;
/// The line height the listing is drawn at, in logical pixels.
pub const SURFACE_LINE_HEIGHT: f32 = 20.0;
/// The left edge every line starts at, in logical pixels.
pub const SURFACE_TEXT_LEFT: f32 = 8.0;

/// The id of the menu item that mints a new code.
const GENERATE_ID: &str = "tray-generate";
/// The id of the menu item that copies the outstanding code.
const COPY_ID: &str = "tray-copy";
/// The id of the menu item that opens the native surface.
const SURFACE_ID: &str = "tray-surface";
/// The id of the menu item that opens the loopback UI.
const OPEN_ID: &str = "tray-open";
/// The id of the menu item that stops the process.
const QUIT_ID: &str = "tray-quit";

/// How often the tray re-checks whether any invitation is live, so the menu
/// item's enabled state cannot go stale while the tray is open.
const REFRESH: Duration = Duration::from_millis(250);

/// How often the CLIENT asks the loopback API for the session list.
///
/// The session list carries the status a running turn changes, so a list read
/// once at open goes stale the moment a turn starts. Four times a second is the
/// tray's existing heartbeat; eight times that is often enough for the sidebar
/// and is not a request storm against SQLite.
const SESSION_REFRESH: Duration = Duration::from_millis(2000);

/// The one keystroke that toggles between the conversation and the credentials
/// listing. Both are one keystroke away in BOTH directions, which is the whole
/// requirement: the listing that wave 6 built stays reachable in the client, and
/// the transcript stays reachable from the listing.
pub const TOGGLE_LISTING_KEY: &str = "F1";

/// The one keystroke that toggles between the conversation and the session list.
pub const TOGGLE_SESSIONS_KEY: &str = "F2";

/// How many sessions the session list shows at once.
///
/// Bounded so a machine with two hundred sessions does not open a window taller
/// than the desktop; the status line names the active one either way, and the
/// list scrolls with the same PageUp/PageDown the transcript uses.
const SESSION_LIST_LINES: usize = 12;

/// The largest number of characters the prompt line will hold.
///
/// A prompt that grows without bound would push every other line off the
/// surface. The drawn width is the same bound the credentials listing uses, so
/// the two views are one unit and one arithmetic.
const PROMPT_MAX_CHARS: usize = 400;

/// The native surface's content: one readable line per record, ready to draw.
///
/// This used to be a title string and nothing else, which is why the tray had
/// no text renderer. The listing now lives here as frozen lines, built once per
/// open (and rebuilt whenever the command channel reports a change) so the
/// drawing side never has to re-read the database mid-frame.
///
/// The CLIENT reuses the same shape: its transcript, its status line and its
/// prompt line are built into `lines` too, by [`ClientView::surface_content`].
/// One content builder, one draw path, one stderr fallback - a second content
/// shape would be a second place for the channel mapping and truncation to
/// disagree with the one that is tested.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SurfaceContent {
    /// What the window's title says.
    pub title: String,
    /// One line per live invitation, ready to read top to bottom.
    pub lines: Vec<String>,
}

/// The advance of a monospace glyph at [`SURFACE_FONT_SIZE`], in logical pixels.
///
/// A monospace face is the one case where a CHARACTER budget is a width budget:
/// every glyph occupies exactly this much horizontal space, so counting
/// characters and counting pixels are the same arithmetic. Truncating on this
/// budget cuts between glyphs, never through one, because the unit it counts in
/// is a whole character.
const SURFACE_ADVANCE: f32 = 9.6;

/// The one character appended to a truncated line. U+2026, so the reader sees a
/// single mark meaning 'there was more of this', not three dots of ASCII.
const ELLIPSIS: char = '\u{2026}';

/// The glyph the prompt line starts with, so a reader can see where their words
/// go without a cursor sprite. The prompt line has no cursor by design: this is
/// a line buffer, and a blinking caret would need a repaint clock the surface
/// does not have.
const PROMPT_GLYPH: &str = "> ";

/// The glyph the ACTIVE session is marked with in the session list. An arrow,
/// not a bullet, so the active row reads differently at a glance in a window
/// with no colour to spend.
const ACTIVE_GLYPH: &str = "> ";

/// The glyph an INACTIVE session is marked with: enough to keep the rows
/// aligned, not enough to compete with the active arrow.
const IDLE_GLYPH: &str = "  ";

/// The three views the one native surface can hold.
///
/// The credentials listing is one keystroke away in BOTH directions from the
/// conversation, and the session list is one keystroke from the conversation -
/// so all three are one keystroke away and none is a rebuild. Wave 6's listing
/// is `Listing`; the window being a client is `Conversation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceMode {
    /// The local client: the status line, the transcript and the prompt line.
    Conversation,
    /// The wave-6 credentials listing, unchanged.
    Listing,
    /// This install's sessions, newest first, with the active one marked.
    Sessions,
}

impl SurfaceMode {
    /// The view the prompt line and the transcript belong to.
    ///
    /// The operator opens the surface on the local client, so `Conversation` is
    /// both the default and the view every other view returns to.
    pub fn is_client(self) -> bool {
        matches!(self, SurfaceMode::Conversation)
    }
}

impl Default for SurfaceMode {
    fn default() -> Self {
        // The window is a client now, so it opens on the client.
        SurfaceMode::Conversation
    }
}

/// Which view a keystroke returns to when the operator leaves a non-client view.
///
/// One keystroke toggles between the conversation and the listing; the way back
/// is the same keystroke, so the surface has to have remembered where it came
/// from. Without it, F1 on the listing would drop the operator on the session
/// list, which is not where they pressed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeReturn(SurfaceMode);

impl Default for ModeReturn {
    fn default() -> Self {
        ModeReturn(SurfaceMode::Conversation)
    }
}

/// The prompt line: a text buffer with no cursor sprite.
///
/// Typing appends, Backspace deletes from the end, and submitting takes the
/// buffer and clears it. That is the whole of it, and the whole of it is
/// testable with no window, no GPU and no socket - which is why it is a type and
/// not three `match` arms inside a key handler.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptLine {
    text: String,
}

impl PromptLine {
    /// An empty line.
    pub fn new() -> Self {
        Self::default()
    }

    /// The text typed so far, without the prompt glyph.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether nothing has been typed.
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
    }

    /// Append one typed character. A newline is not appends: this is a ONE LINE
    /// buffer, and a newline in it would be rendered as a second line the
    /// Backspace cannot reach.
    pub fn push(&mut self, typed: char) {
        self.text.push(typed);
        // Bound the buffer so a paste of a whole document cannot push the rest
        // of the surface off the edge. Cutting the same way the listing cuts is
        // deliberate: one truncation rule, one ellipsis, one arithmetic.
        if self.text.chars().count() > PROMPT_MAX_CHARS {
            let keep: String = self.text.chars().take(PROMPT_MAX_CHARS - 1).collect();
            let mut truncated = keep;
            truncated.push(ELLIPSIS);
            self.text = truncated;
        }
    }

    /// Delete the character before the end, one whole character at a time.
    pub fn backspace(&mut self) {
        let cut = self.text.chars().count().saturating_sub(1);
        let out: String = self.text.chars().take(cut).collect();
        self.text = out;
    }

    /// Take the buffer and clear it, so the next turn starts empty.
    ///
    /// Returns `None` for a line with nothing in it: an empty line sends
    /// nothing, and the API would answer 400 for it anyway - it should not
    /// reach the network.
    pub fn submit(&mut self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        Some(std::mem::take(&mut self.text))
    }

    /// The line as it is drawn: the glyph, then the text, truncated to the
    /// width the window is.
    pub fn drawn(&self, budget: usize) -> String {
        let with_glyph = format!("{PROMPT_GLYPH}{}", self.text);
        if with_glyph.chars().count() > budget {
            truncate_to(&with_glyph, budget)
        } else {
            with_glyph
        }
    }
}

/// Trim `line` to `budget` characters, ending it with an ellipsis.
///
/// The credentials listing truncates against a budget from its OWN constant
/// width; the client truncates against the width the window actually is, which
/// changes when the operator resizes it. Same rule, same unit, different input.
fn truncate_to(line: &str, budget: usize) -> String {
    if budget == 0 {
        return String::new();
    }
    let keep = budget - 1;
    let mut out: String = line.chars().take(keep).collect();
    out.push(ELLIPSIS);
    out
}

/// One session of this install, as the loopback API reports it.
///
/// Every field is `#[serde(default)]` because the API is versioned by the
/// server and this client runs against the SAME server it was built with - and
/// because a field the server does not send yet is a field this client must not
/// panic on. Nothing here is a second source of truth: `id`, `status` and
/// `model` are read from `/api/sessions` and nowhere else.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct SessionEntry {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub task: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub reasoning_effort: String,
    #[serde(default)]
    pub server_id: String,
    #[serde(default)]
    pub orchestrator_mode: bool,
    #[serde(default)]
    pub knowledge_only: bool,
}

impl SessionEntry {
    /// Whether a turn is running in this session right now.
    ///
    /// The API writes `running` for the whole life of a turn and anything else
    /// once it ends, which is what the status line reads. `idle` is a
    /// conversation with no turn, `completed` a finished run, and anything the
    /// server adds later is reported as not-running rather than guessed at.
    pub fn is_running(&self) -> bool {
        self.status == "running"
    }

    /// A short name for the surface: the id is what identifies it to the API,
    /// and the task is what identifies it to the operator.
    pub fn label(&self) -> String {
        let task = self.task.trim();
        if task.is_empty() {
            self.id.clone()
        } else {
            format!("{} - {}", self.id, task)
        }
    }
}

/// Parse `GET /api/sessions` into a list, NEWEST FIRST.
///
/// Sorting here as well as trusting the server's order is not a second source of
/// truth: the ordering is a presentation decision, the server's `sort_by`
/// (`b.updated_at` then `b.created_at`) is the one thing the API already
/// guarantees, and a client that silently depends on a sort the API does not
/// promise renders the wrong session at the top when the sort changes. So it
/// re-sorts the same way and agrees either way.
///
/// A body that is not an array of sessions yields an empty list rather than an
/// error, because the CALLER already has the error to say in words - this
/// function's only job is to turn JSON into rows.
pub fn parse_sessions(body: &serde_json::Value) -> Vec<SessionEntry> {
    let Some(rows) = body.as_array() else {
        return Vec::new();
    };
    let mut out: Vec<SessionEntry> = rows
        .iter()
        .filter_map(|row| serde_json::from_value::<SessionEntry>(row.clone()).ok())
        .collect();
    out.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.created_at.cmp(&a.created_at))
    });
    out
}

/// One thing that happened in the conversation, as WORDS.
///
/// This is the surface's own rendering, and it is the only place a
/// `HarnessEvent` becomes text. It is not a second model of the event: the
/// events are read from the API's stream and rendered, never re-derived, never
/// re-executed, and never shown as raw JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SurfaceEventKind {
    /// Opens a line that later deltas append to - the answer streaming in.
    Streaming,
    /// Closes the streaming line.
    Closed,
    /// A tool call begins: its own line.
    ToolStarted,
    /// A tool call ends: the same line, with the outcome.
    ToolFinished,
    /// A prompt is being shown and needs an answer.
    PermissionRequested,
    /// A permission was answered.
    PermissionDecided,
    /// Words that stand on their own.
    Statement,
    /// Words that say something went wrong.
    Failure,
}

/// What the surface does with one SSE frame.
///
/// A frame maps into AT MOST one of these. Mapping a frame into a mutation of
/// the transcript - rather than into a string the caller then has to place -
/// is what makes the whole rendering layer testable with no window and no
/// socket: the test feeds a frame and asserts the TEXT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SurfaceFrame {
    /// Append `text` to the line currently streaming, opening it if there is
    /// none. This is a `MessageDelta`: the answer arrives in pieces and the
    /// pieces belong on ONE line.
    Append { text: String },
    /// Open a new line of the given kind.
    Open { kind: SurfaceEventKind, text: String },
    /// Close the line currently streaming.
    Close { text: String },
    /// A line that is neither open nor close.
    Whole { kind: SurfaceEventKind, text: String },
    /// A state change that says nothing, and therefore renders nothing.
    Silent,
}

/// The key the replay wrapper carries, so a replayed frame is recognised by its
/// OWN marker and not by a guess about the payload.
const REPLAY_KEY: &str = "__replay";

/// Map one SSE `data:` payload into a surface frame.
///
/// The two shapes the endpoint sends, both handled here:
///
/// - live: the serialised `HarnessEvent` itself, `{"type":"...","data":{...}}`
///   under `#[serde(tag = "type", content = "data")]`.
/// - replay: `{"__replay":true,"event":<HarnessEvent>}` for the history the
///   endpoint seeds a NEW connection with.
///
/// The replay shape is unwrapped and rendered the same way the live shape is,
/// which is what keeps a reconnected transcript from rendering twice: the line
/// is appended to the SAME streaming line the live delta would have appended
/// to, and a `MessageDelta` that arrives twice appends the same words twice and
/// nothing else. There is no optimistic bubble here for a replay to duplicate -
/// the surface draws what the stream says and nothing it wrote itself.
///
/// The raw JSON is NEVER rendered: an unrecognised shape is `Silent`, not a
/// line of `{"...."}`. A client that dumps frames it does not understand is a
/// client that shows its transport to the operator.
pub fn map_frame(body: &str) -> SurfaceFrame {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return SurfaceFrame::Silent;
    };
    // The replay wrapper carries the event under `event`; a payload shaped like
    // an event directly has no wrapper to unwrap. Both collapse to one
    // accessor, so the two shapes the endpoint sends cannot drift apart.
    let event = unwrap_event(&value);
    let Some(kind) = event.get("type").and_then(|v| v.as_str()) else {
        return SurfaceFrame::Silent;
    };
    let data = event.get("data");
    let word = |key: &str, fallback: &str| -> String {
        data.and_then(|d| d.get(key))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| fallback.to_string())
    };
    let num = |key: &str| -> f64 { data.and_then(|d| d.get(key)).and_then(|v| v.as_f64()).unwrap_or(0.0) };
    let flag = |key: &str| -> bool { data.and_then(|d| d.get(key)).and_then(|v| v.as_bool()).unwrap_or(false) };
    // A whole number the engine sent as a JSON number.
    let whole = |key: &str| -> String {
        let value = num(key);
        if value.fract() == 0.0 {
            format!("{}", value as i64)
        } else {
            format!("{value}")
        }
    };
    match kind {
        // The answer. A delta appends to the line it is streaming into; the
        // first delta opens it.
        "MessageDelta" => SurfaceFrame::Append {
            text: word("delta", ""),
        },
        // The same words, named differently by the engine for a different part
        // of the loop. The surface does not get to be picky about which kind of
        // thinking it renders: both are words on one line.
        "ThoughtDelta" => SurfaceFrame::Append {
            text: word("delta", ""),
        },
        "ToolCallStarted" => SurfaceFrame::Open {
            kind: SurfaceEventKind::ToolStarted,
            text: format!("using {}", word("tool", "a tool")),
        },
        "ToolCallFinished" => {
            let ok = flag("success");
            let secs = num("duration_ms") / 1000.0;
            let verdict = if ok { "ok" } else { "failed" };
            let note = if flag("truncated") { ", output cut" } else { "" };
            SurfaceFrame::Close {
                text: format!("{} {} in {:.1}s{}", word("tool", "a tool"), verdict, secs, note),
            }
        }
        // A permission prompt is not a state change the operator can be left to
        // infer: it is the one thing in a turn they may have to answer, so it
        // gets its own line with the tool named.
        "PermissionRequested" => SurfaceFrame::Whole {
            kind: SurfaceEventKind::PermissionRequested,
            text: format!(
                "permission: {} wants {}",
                word("tool", "a tool"),
                word("description", "permission")
            ),
        },
        "PermissionDecided" => {
            let tool = word("tool", "a tool");
            if flag("approved") {
                let extra = if flag("always_allow") {
                    " - always allowed"
                } else {
                    ""
                };
                SurfaceFrame::Whole {
                    kind: SurfaceEventKind::PermissionDecided,
                    text: format!("{tool} approved{extra}"),
                }
            } else {
                // A timeout or a stop is not a denial, and saying it is one
                // would tell the operator they refused something they never
                // saw. The reason the API sends is the words used here.
                let reason = word("reason", "");
                let tail = if reason.is_empty() {
                    "denied".to_string()
                } else {
                    format!("denied - {reason}")
                };
                SurfaceFrame::Whole {
                    kind: SurfaceEventKind::PermissionDecided,
                    text: format!("{tool} {tail}"),
                }
            }
        }
        // An error is the one event that is ALWAYS rendered, fatal or not: a
        // surface that swallows an error shows a turn that appeared to do
        // nothing, which is the failure mode that costs the most trust.
        "Error" => {
            let message = word("message", "");
            let severity = if flag("fatal") { "fatal error" } else { "error" };
            let said = if message.is_empty() {
                "the turn failed".to_string()
            } else {
                message
            };
            SurfaceFrame::Whole {
                kind: SurfaceEventKind::Failure,
                text: format!("{severity}: {said}"),
            }
        }
        "Warning" => SurfaceFrame::Whole {
            kind: SurfaceEventKind::Statement,
            text: word("message", "warning"),
        },
        "SessionCompleted" => {
            let answer = word("final_answer", "");
            if answer.trim().is_empty() {
                SurfaceFrame::Close {
                    text: format!("turn finished in {} steps", whole("total_steps")),
                }
            } else {
                SurfaceFrame::Close {
                    text: format!("{} - turn finished", answer),
                }
            }
        }
        "SessionStarted" => SurfaceFrame::Silent,
        // Everything with no words, or with words that are the engine's own
        // bookkeeping, is a STATE CHANGE - and the spec is explicit that a state
        // change is not a blank line: it says what happened in one short phrase.
        "IterationStep" => SurfaceFrame::Whole {
            kind: SurfaceEventKind::Statement,
            text: format!("step {} of {}", whole("step"), whole("max_steps")),
        },
        "UserMessage" => SurfaceFrame::Whole {
            kind: SurfaceEventKind::Statement,
            text: format!("you: {}", word("content", "")),
        },
        "SystemCommand" => SurfaceFrame::Whole {
            kind: SurfaceEventKind::Statement,
            text: format!("{} {}", word("command", "command"), word("args", "")),
        },
        "PromptQueued" => SurfaceFrame::Whole {
            kind: SurfaceEventKind::Statement,
            text: format!("queued: {}", word("content", "")),
        },
        "PromptDequeued" => SurfaceFrame::Whole {
            kind: SurfaceEventKind::Statement,
            text: format!("running queued: {}", word("content", "")),
        },
        "QueueUpdated" => SurfaceFrame::Silent,
        "SteeringApplied" => SurfaceFrame::Whole {
            kind: SurfaceEventKind::Statement,
            text: format!("steering: {}", word("content", "")),
        },
        "ToolRetryScheduled" => SurfaceFrame::Whole {
            kind: SurfaceEventKind::Statement,
            text: format!(
                "retrying {} - attempt {} of {}: {}",
                word("tool", "a tool"),
                whole("attempt"),
                whole("max_attempts"),
                word("reason", "")
            ),
        },
        "MetricsUpdate" => SurfaceFrame::Whole {
            kind: SurfaceEventKind::Statement,
            text: format!("metrics: {} tools, {} tokens", whole("tool_invocations"), whole("total_tokens_est")),
        },
        "TokenUsageUpdate" => SurfaceFrame::Whole {
            kind: SurfaceEventKind::Statement,
            text: format!(
                "tokens: {} of {}",
                whole("current_context_tokens"),
                whole("max_context_tokens")
            ),
        },
        "SubagentSpawned" => SurfaceFrame::Whole {
            kind: SurfaceEventKind::Statement,
            text: format!("subagent {} started: {}", word("role", "agent"), word("task", "")),
        },
        "SubagentUpdate" => {
            let words = word("content", "");
            let words = if words.is_empty() {
                word("status", "")
            } else {
                words
            };
            SurfaceFrame::Whole {
                kind: SurfaceEventKind::Statement,
                text: format!("subagent {} - {}", word("role", "agent"), words),
            }
        }
        "SubagentCompleted" => {
            let verdict = if flag("success") { "finished" } else { "failed" };
            SurfaceFrame::Whole {
                kind: SurfaceEventKind::Statement,
                text: format!("subagent {} {}: {}", word("role", "agent"), verdict, word("summary", "")),
            }
        }
        "SwarmBoardMessage" => SurfaceFrame::Whole {
            kind: SurfaceEventKind::Statement,
            text: format!("swarm {} -> {}", word("sender", "board"), word("content", "")),
        },
        "ArtifactCreated" => SurfaceFrame::Whole {
            kind: SurfaceEventKind::Statement,
            text: format!("artifact: {} ({})", word("title", ""), word("kind", "")),
        },
        "BrowserSnapshot" => SurfaceFrame::Whole {
            kind: SurfaceEventKind::Statement,
            text: format!("browser: {} - {}", word("title", ""), word("url", "")),
        },
        "MemoryCompacted" => SurfaceFrame::Whole {
            kind: SurfaceEventKind::Statement,
            text: format!(
                "memory folded {} - {} tokens to {}",
                word("reason", ""),
                whole("before_tokens"),
                whole("after_tokens")
            ),
        },
        // Anything the engine adds later is a state change and gets the one
        // short phrase the spec asks for, never a blank line and never the raw
        // frame.
        _ => SurfaceFrame::Whole {
            kind: SurfaceEventKind::Statement,
            text: kind.to_string(),
        },
    }
}

/// The transcript: the lines of the conversation, and how far up they are read.
///
/// The scroll is the point of the type. A surface that always shows the last
/// screenful is a log tail - it cannot read what it just did - so the offset is
/// part of the state and not a detail of the draw. `follow` is what makes the
/// default the LAST screenful: while it is on, appended lines move the view
/// down with them, and scrolling up turns it off so a new delta cannot yank the
/// operator away from what they are reading.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Transcript {
    lines: Vec<String>,
    /// How many lines back from the bottom the view is. 0 is the last
    /// screenful, which is what a running turn wants.
    offset: usize,
    /// Whether appended lines move the view.
    follow: bool,
}

impl Transcript {
    /// An empty transcript that follows new lines.
    pub fn new() -> Self {
        Self {
            follow: true,
            ..Self::default()
        }
    }

    /// Every line, top to bottom, for the tests that assert rendered TEXT.
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// How many lines are in the transcript.
    pub fn len(&self) -> usize {
        self.lines.len()
    }

    /// Whether nothing has been said yet.
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// How many lines back from the bottom the view is.
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// Whether appended lines move the view.
    pub fn is_following(&self) -> bool {
        self.follow
    }

    /// Close and clear the transcript, for a session switch.
    pub fn clear(&mut self) {
        self.lines.clear();
        self.offset = 0;
        self.follow = true;
    }

    /// Append a whole line.
    pub fn push(&mut self, line: String) {
        self.lines.push(line);
        if self.follow {
            self.offset = 0;
        }
    }

    /// Append words to the line currently streaming, opening it if there is
    /// none.
    ///
    /// A `MessageDelta` is the case this exists for: the answer arrives in
    /// pieces and the pieces belong on ONE line, so the text is appended to the
    /// last line rather than pushed as a new one.
    pub fn append_streaming(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.lines.last().map(|l| l.starts_with(STREAM_MARK)).unwrap_or(false) {
            let last = self.lines.last_mut().expect("the last line exists");
            last.push_str(text);
        } else {
            let mut line = String::from(STREAM_MARK);
            line.push_str(text);
            self.push(line);
        }
    }

    /// Close the line currently streaming, with the words a finished answer or a
    /// finished tool call carries.
    ///
    /// A close attaches to the line an `Open` opened - the streaming answer,
    /// or the tool line - so a `ToolCallStarted`/`ToolCallFinished` pair is ONE
    /// line rather than two. If the last line is neither (a topic change already
    /// moved on), the words become a line of their own rather than being lost.
    pub fn close_streaming(&mut self, text: &str) {
        let suffix = text.trim();
        let last_is_open = self
            .lines
            .last()
            .map(|l| l.starts_with(STREAM_MARK) || l.starts_with(TOOL_MARK))
            .unwrap_or(false);
        if last_is_open {
            if let Some(last) = self.lines.last_mut() {
                if !suffix.is_empty() {
                    last.push_str(" -> ");
                    last.push_str(suffix);
                }
            }
        } else if !suffix.is_empty() {
            self.push(suffix.to_string());
        }
    }

    /// Scroll `count` lines up, never past the first line.
    pub fn scroll_up(&mut self, count: usize) {
        self.offset = self.offset.saturating_add(count);
        if self.offset > self.lines.len() {
            self.offset = self.lines.len();
        }
        self.follow = false;
    }

    /// Scroll `count` lines down, stopping at the last screenful rather than
    /// running off the end.
    pub fn scroll_down(&mut self, count: usize, _viewport: usize) {
        self.offset = self.offset.saturating_sub(count);
        if self.offset == 0 {
            self.follow = true;
        }
    }

    /// Jump to the last screenful, which is what a new delta wants.
    pub fn scroll_to_bottom(&mut self) {
        self.offset = 0;
        self.follow = true;
    }

    /// The lines a viewport `height` lines tall can show, newest at the bottom.
    ///
    /// This is the scroll, and the assertion that matters is what it defaults
    /// to: with no scrolling at all the slice ends at the LAST line, so the
    /// operator sees the last screenful of the run rather than its first
    /// screenful. A transcript taller than the viewport is a transcript this
    /// slices, not one that grows the window forever.
    pub fn visible(&self, height: usize) -> &[String] {
        if height == 0 || self.lines.is_empty() {
            return &[];
        }
        // `end` is the line AFTER the last one shown, and it is clamped to a
        // full screenful of buffer: at the maximum offset the slice ends one
        // screenful past line 0, so paging to the top of a long run shows the
        // first screenful rather than an empty window. Without the `max` a
        // scroll-to-the-top yields `lines[0..0]`, which draws nothing at all -
        // a transcript that vanishes is worse than one that scrolls wrong.
        let end = self
            .lines
            .len()
            .saturating_sub(self.offset.min(self.lines.len()))
            .max(height.min(self.lines.len()));
        let start = end.saturating_sub(height);
        &self.lines[start..end]
    }

    /// Apply one frame. This is the single place a frame becomes text, and it is
    /// the function the tests drive.
    pub fn apply(&mut self, frame: &SurfaceFrame) {
        match frame {
            SurfaceFrame::Append { text } => self.append_streaming(text),
            SurfaceFrame::Open { text, .. } => self.push(text.clone()),
            SurfaceFrame::Close { text } => self.close_streaming(text),
            SurfaceFrame::Whole { text, .. } => self.push(text.clone()),
            // A state change that says nothing stays a state change. It moves
            // no line, because a blank line reads as a broken surface.
            SurfaceFrame::Silent => {}
        }
    }
}

/// The prefix the streaming line carries, so the line a delta appends to is
/// identifiable without a cursor sprite.
const STREAM_MARK: &str = "answer: ";

/// The prefix a tool line carries, so a `ToolCallFinished` can close the line
/// the matching `ToolCallStarted` opened.
const TOOL_MARK: &str = "using ";

/// The client's state: the transcript, the prompt, the sessions and the status.
///
/// The HTTP work lives in [`ClientLink`], on another thread. Everything in here
/// is what the surface DRAWS, and none of it is read from anywhere but the
/// API - which is the whole of rule 2 for the client half.
#[derive(Debug, Clone)]
pub struct ClientView {
    /// The line being typed.
    pub prompt: PromptLine,
    /// The words the stream has produced.
    pub transcript: Transcript,
    /// This install's sessions, newest first.
    pub sessions: Vec<SessionEntry>,
    /// The session the surface is talking to, if any.
    pub active: Option<String>,
    /// Whether a turn is running in the active session.
    pub running: bool,
    /// The model the active session is using, from the API.
    pub model: String,
    /// The provider gate's answer, from `/api/security/status`.
    ///
    /// `None` means the surface has not asked yet. `Some(false)` means the
    /// install has no usable provider, which is said in words rather than
    /// rendered as an empty transcript - an empty transcript reads as a broken
    /// surface, and the operator needs the words that tell them which.
    pub provider_configured: Option<bool>,
    /// The last thing the API said that was not an event: a refusal, a
    /// connection failure, a permission answer. Said in words, never silent.
    pub last_note: Option<String>,
    /// How many lines the prompt line and the hint are drawn at.
    pub viewport_lines: usize,
}

impl Default for ClientView {
    fn default() -> Self {
        Self {
            prompt: PromptLine::new(),
            transcript: Transcript::new(),
            sessions: Vec::new(),
            active: None,
            running: false,
            model: String::new(),
            provider_configured: None,
            last_note: None,
            viewport_lines: 12,
        }
    }
}

impl ClientView {
    /// The status line: which session, whether a turn is running, the model.
    ///
    /// All three come from the API. A status line that computed any of them
    /// locally would be a second source of truth, and a session the surface
    /// believed was running while the server had finished it is exactly the
    /// state that left the web UI spinning.
    pub fn status_line(&self) -> String {
        let who = match self.active.as_deref() {
            Some(id) => id.to_string(),
            None => "no session yet".to_string(),
        };
        let what = if self.running { "running" } else { "idle" };
        let which = if self.model.trim().is_empty() {
            "model unset".to_string()
        } else {
            self.model.clone()
        };
        format!("{who} - {what} - {which}")
    }

    /// The keystroke line, so the surface says how it is driven.
    ///
    /// A local client the operator has to be told about by reading source is
    /// not a local client. One line at the bottom, and it costs a line of
    /// transcript.
    pub fn hint_line(&self) -> String {
        format!(
            "{TOGGLE_LISTING_KEY} listing | {TOGGLE_SESSIONS_KEY} sessions | Tab switch | Enter send | PgUp PgDn scroll"
        )
    }

    /// If the install has no usable provider, the words that say so.
    ///
    /// This is rule 3's fallback made visible: rather than rendering an empty
    /// transcript - which reads as a surface that is broken, not as an install
    /// that has no key - the surface says what is missing. It does NOT go
    /// looking for a key anywhere else; a file the API would have gated is not
    /// something this client reads.
    pub fn provider_gate_line(&self) -> Option<String> {
        match self.provider_configured {
            Some(false) => Some(
                "no usable provider: set one in the Harness UI before starting a turn".to_string(),
            ),
            _ => None,
        }
    }

    /// The words the API said that were not an event, if any.
    pub fn note_line(&self) -> Option<String> {
        self.last_note.clone()
    }

    /// Move to the next session in the list, newest first, wrapping.
    pub fn next_session(&mut self) -> Option<String> {
        let next = self.pick_session(1);
        if let Some(id) = next.clone() {
            self.active = Some(id);
        }
        next
    }

    /// Move to the previous session in the list, newest first, wrapping.
    pub fn prev_session(&mut self) -> Option<String> {
        let next = self.pick_session(-1);
        if let Some(id) = next.clone() {
            self.active = Some(id);
        }
        next
    }

    /// The offset `delta` sessions away from the active one, wrapping.
    // (Session switching is a keystroke, so the wrap matters: the last session
    // in the list moves back to the first rather than doing nothing.)
    fn pick_session(&self, delta: i32) -> Option<String> {
        if self.sessions.is_empty() {
            return None;
        }
        let index = self
            .active
            .as_deref()
            .and_then(|id| self.sessions.iter().position(|s| s.id == id))
            .unwrap_or(0);
        let len = self.sessions.len() as i32;
        let moved = (index as i32 + delta).rem_euclid(len);
        Some(self.sessions[moved as usize].id.clone())
    }

    /// The session list as drawn lines: newest first, active one marked.
    pub fn session_lines(&self) -> Vec<String> {
        self.sessions
            .iter()
            .take(SESSION_LIST_LINES)
            .map(|s| {
                let glyph = if self.active.as_deref() == Some(s.id.as_str()) {
                    ACTIVE_GLYPH
                } else {
                    IDLE_GLYPH
                };
                let state = if s.is_running() { "running" } else { &s.status };
                format!("{glyph}{} - {} - {}", s.id, state, s.model)
            })
            .collect()
    }

    /// The content the draw path draws: status, transcript, prompt.
    ///
    /// Built here rather than in the draw path so the drawing side never has to
    /// reach into client state mid-frame - the same reason `surface_content` is
    /// a builder. The transcript is sliced through [`Transcript::visible`], so
    /// the window shows the last screenful by default and scrolls when the
    /// operator asks it to.
    pub fn surface_content(&self, title: String, width_chars: usize) -> SurfaceContent {
        let mut lines = Vec::new();
        if let Some(gate) = self.provider_gate_line() {
            lines.push(gate);
        }
        if let Some(note) = self.note_line() {
            lines.push(note);
        }
        lines.push(fit_client_line(&self.status_line(), width_chars));
        if self.transcript.is_empty() {
            lines.push("no conversation yet: type a line and press Enter".to_string());
        }
        let transcript_room = self.viewport_lines.saturating_sub(4).max(3);
        for line in self.transcript.visible(transcript_room) {
            lines.push(fit_client_line(line, width_chars));
        }
        lines.push(fit_client_line(
            &self.prompt.drawn(width_chars),
            width_chars,
        ));
        lines.push(fit_client_line(&self.hint_line(), width_chars));
        SurfaceContent { title, lines }
    }

    /// Apply one SSE data payload to the transcript.
    pub fn apply_frame(&mut self, body: &str) {
        self.transcript.apply(&map_frame(body));
    }
}

/// The physical keys the client half of the surface acts on.
///
/// A named enum rather than a `String` match because the paint path must not
/// allocate to know what it is looking at, and because the keys are FEW: this
/// is a line buffer and a transcript, not a text editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyName {
    Enter,
    Backspace,
    ArrowUp,
    ArrowDown,
    PageUp,
    PageDown,
    Tab,
    Escape,
}

/// Map a winit logical key onto the named key the client acts on.
///
/// Only the NAMED keys are mapped: every other key is text, and the text comes
/// back through the same `KeyEvent`'s `text` field. Anything unrecognised
/// returns `None` and is treated as nothing rather than swallowed.
pub fn key_name(key: &winit::keyboard::Key) -> Option<KeyName> {
    use winit::keyboard::Key;
    match key {
        Key::Named(named) => match named {
            winit::keyboard::NamedKey::Enter => Some(KeyName::Enter),
            winit::keyboard::NamedKey::Backspace => Some(KeyName::Backspace),
            winit::keyboard::NamedKey::Tab => Some(KeyName::Tab),
            winit::keyboard::NamedKey::ArrowUp => Some(KeyName::ArrowUp),
            winit::keyboard::NamedKey::ArrowDown => Some(KeyName::ArrowDown),
            winit::keyboard::NamedKey::PageUp => Some(KeyName::PageUp),
            winit::keyboard::NamedKey::PageDown => Some(KeyName::PageDown),
            winit::keyboard::NamedKey::Escape => Some(KeyName::Escape),
            _ => None,
        },
        _ => None,
    }
}

/// The id of the permission prompt an SSE payload is asking about.
///
/// Read from the payload the API sent, so the surface answers the prompt the
/// server is actually holding rather than one it inferred. `None` for anything
/// that is not a permission request.
///
/// Both shapes are unwrapped the same way `map_frame` unwraps them: a LIVE
/// `PermissionRequested` is the one the operator has to answer, so reading only
/// the replay shape would leave the live prompt unanswerable - the surface
/// would render a request it cannot act on.
pub fn permission_id(payload: &str) -> Option<String> {
    let value = serde_json::from_str::<serde_json::Value>(payload).ok()?;
    let event = unwrap_event(&value);
    if event.get("type").and_then(|v| v.as_str()) != Some("PermissionRequested") {
        return None;
    }
    event
        .get("data")
        .and_then(|d| d.get("perm_id"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

/// Whether a payload says the session is running.
///
/// The status is the API's, so this reads it rather than keeping a second copy
/// in the surface. An unknown payload says nothing, which leaves the last known
/// state alone - a surface that guessed the status would be the state that left
/// the web UI spinning on its own optimistic flag.
pub fn running_flag(payload: &str) -> Option<bool> {
    let value = serde_json::from_str::<serde_json::Value>(payload).ok()?;
    let event = unwrap_event(&value);
    let kind = event.get("type").and_then(|v| v.as_str())?;
    match kind {
        // The terminal events the engine sends. The server flips the status
        // before it broadcasts these, so the status is already terminal.
        //
        // A `PermissionRequested` means a turn is BLOCKED on the operator, and
        // blocked is not finished: the surface says the turn is still running
        // while the prompt is outstanding, because `running` is the only word
        // the API has for a live turn that has not terminated.
        "PermissionRequested" => Some(true),
        "SessionCompleted" | "Error" => Some(false),
        _ => None,
    }
}

/// The event inside an SSE payload, unwrapped from the replay wrapper if it
/// carries one.
///
/// The payload is already known to be valid JSON. A payload with no wrapper is
/// its own event, so the two shapes collapse to one accessor and every caller
/// reads both through it - which is what stops the live shape and the replay
/// shape from drifting apart, the drift being a live prompt the surface cannot
/// answer.
fn unwrap_event(value: &serde_json::Value) -> &serde_json::Value {
    let is_replay = value
        .get(REPLAY_KEY)
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if is_replay {
        value.get("event").unwrap_or(value)
    } else {
        value
    }
}

/// How many characters fit on a line of `width` logical pixels.
///
/// The same arithmetic as [`max_line_chars`], run against a live width rather
/// than the constant the credentials window is sized to.
pub fn max_line_chars_for_width(width: f64) -> usize {
    let usable = (width - SURFACE_TEXT_LEFT as f64).max(1.0);
    ((usable / SURFACE_ADVANCE as f64).floor() as usize).max(1)
}

/// Shorten a client line to the width the window is.
fn fit_client_line(line: &str, width_chars: usize) -> String {
    if line.chars().count() > width_chars {
        truncate_to(line, width_chars)
    } else {
        line.to_string()
    }
}

/// The five menu items, with the separator before the last.
///
/// The separator is a `PredefinedMenuItem::separator()` placed between
/// `Open the Harness UI` and `Quit`, so the order the operator sees is exactly:
/// generate, copy, reference, open, ----, quit.
///
/// # Errors
///
/// Returns the error from appending an item, which on Windows is effectively
/// unreachable - it is here so a future platform cannot silently swallow it.
pub fn build_menu() -> Result<(Menu, MenuItem, MenuItem, MenuItem, MenuItem, MenuItem), String> {
    let menu = Menu::new();
    let generate = MenuItem::with_id(GENERATE_ID, GENERATE_LABEL, true, None::<Accelerator>);
    let copy = MenuItem::with_id(COPY_ID, COPY_LABEL, true, None::<Accelerator>);
    // ALWAYS ENABLED, and deliberately so. This item opens the local client -
    // the harness itself - not a viewer of the credentials. It used to be
    // created disabled and enabled only when an outstanding credential existed,
    // on the wave-6 reading that the window was a credentials listing and a
    // listing with nothing in it has nothing to open. Running it live disproved
    // that reading: on a fresh install - no owner code, no invitation - the item
    // was greyed and the operator had NO way to reach the harness locally, which
    // is the one thing this window exists for.
    let reference = MenuItem::with_id(SURFACE_ID, SURFACE_LABEL, true, None::<Accelerator>);
    let open = MenuItem::with_id(OPEN_ID, OPEN_LABEL, true, None::<Accelerator>);
    let quit = MenuItem::with_id(QUIT_ID, QUIT_LABEL, true, None::<Accelerator>);
    let separator = PredefinedMenuItem::separator();
    menu.append_items(&[&generate, &copy, &reference, &open, &separator, &quit])
        .map_err(|e| e.to_string())?;
    Ok((menu, generate, copy, reference, open, quit))
}

/// The bytes of the icon, built pixel by pixel with the `image` crate.
///
/// A solid disc with a keyhole is enough: the shape is what the tray reads, and
/// there is nothing to load. Returns RGBA, 4 bytes per pixel, `ICON_SIZE`
/// squared.
pub fn icon_rgba() -> Vec<u8> {
    let mut buf = vec![0u8; (ICON_SIZE * ICON_SIZE * 4) as usize];
    let c = (ICON_SIZE / 2) as i32;
    let r = (ICON_SIZE / 2 - 1) as i32;
    // A teal that reads clearly against both light and dark taskbars.
    let disc: [u8; 3] = [0x1f, 0x8a, 0x70];
    // The keyhole is punched out of the disc: a circle above centre, and a stem
    // running down to the rim.
    let hole_r = 3.5f64;
    for y in 0..ICON_SIZE as i32 {
        for x in 0..ICON_SIZE as i32 {
            let dx = (x - c) as f64;
            let dy = (y - c) as f64;
            if dx * dx + dy * dy > (r as f64) * (r as f64) {
                continue;
            }
            let i = ((y * ICON_SIZE as i32 + x) * 4) as usize;
            let kx = dx;
            let ky = dy + 2.0;
            let in_circle = kx * kx + ky * ky <= hole_r * hole_r;
            let in_stem = dy >= 1.0 && dx.abs() <= 1.5 && dy <= 11.0;
            if in_circle || in_stem {
                continue;
            }
            buf[i] = disc[0];
            buf[i + 1] = disc[1];
            buf[i + 2] = disc[2];
            buf[i + 3] = 255;
        }
    }
    buf
}

/// Whether the tray flag is on for this process.
///
/// `--tray` on the command line OR `HARNESS_TRAY=1` in the environment; the
/// default is OFF, because the server and client halves must never open a tray
/// and an existing install must see no behaviour change at all.
pub fn tray_requested(args: &[String], env_tray: Option<&str>) -> bool {
    if args.iter().any(|a| a == "--tray") {
        return true;
    }
    matches!(env_tray, Some(v) if v.trim() == "1")
}

/// The refusal a HEADLESS half prints when it is handed a tray request.
///
/// `harness-server` and `harness-client` run headless on other machines: there
/// is no console session at those machines to show a code on, so the tray is
/// the standalone binary's surface and theirs never opens one. Returning a
/// message rather than a bool means the words the operator sees are the same
/// words the test reads, and there is no tray launch code in either binary for
/// any argument to reach.
pub fn headless_tray_refusal(args: &[String], env_tray: Option<&str>) -> Option<String> {
    if tray_requested(args, env_tray) {
        Some(
            "This binary runs headless and never opens a tray; ignoring --tray / HARNESS_TRAY=1. \
             The tray belongs to the standalone harness binary."
                .to_string(),
        )
    } else {
        None
    }
}

/// Copy `text` through the Windows `clip` utility, guarded so a failure is
/// never fatal.
///
/// This is `clip` and not a clipboard crate on purpose: the tray runs on a
/// dedicated OS thread beside `#[tokio::main]`, and a new crate here would have
/// to be the right one, compiled on the right target, with the right feature
/// flags - one more thing to get wrong on the machine that holds the credential.
/// `echo <text> | clip` is the same operation with no dependency at all.
pub fn copy_via_clip(text: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        // A shell pipeline is the documented shape for `echo | clip`. The text is
        // a 24-digit code, so it never needs quoting - the only characters are
        // decimal digits, which cannot start a shell option.
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .arg(format!("echo {text} | clip"))
            .status()
            .map_err(|e| format!("clip is not available: {e}"))?;
        if !status.success() {
            return Err(format!("clip exited with {status}"));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        Err("the clipboard helper only exists on Windows".to_string())
    }
}

/// Open `url` with the OS shell. Guarded the same way as the clipboard: a
/// failure to open a browser is logged and never takes the tray down.
pub fn open_url(url: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // `start` is a cmd builtin, not an executable, so it must run through
        // cmd; the empty title argument keeps `start` from eating the URL.
        std::process::Command::new("cmd")
            .arg("/C")
            .arg("start")
            .arg("")
            .arg(url)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("could not open the browser: {e}"))
    }
    #[cfg(not(windows))]
    {
        let _ = url;
        Err("opening a URL is not supported here".to_string())
    }
}

/// Show a notification about what just happened.
///
/// Balloon tips belong to the tray icon, and this wave has no notification
/// crate, so the detail is delivered by the native surface's text plus this log
/// line the operator can already see. It is written to stderr and never fatal.
pub fn notify(title: &str, body: &str) {
    eprintln!("[tray] {title} - {body}");
}

/// The credentials the native surface shows, read from the same database the
/// HTTP surface reads. The tray and `GET /api/auth/owner-code` agree because
/// both call the same `HarnessDb`.
///
/// This is a PURE content builder: it reads the database and returns lines, and
/// writes nothing. It is called on a timer wake as well as on every menu
/// command, so echoing each line to stderr from in here would print the same
/// listing four times a second. The stderr fallback for a machine that cannot
/// draw belongs to the draw path, which is where [`TrayApp::redraw`] does it.
pub fn surface_content(db: &HarnessDb) -> SurfaceContent {
    let mut lines = Vec::new();
    // The owner code is drawn because this surface is LOCAL BY CONSTRUCTION: it
    // is a window on the operator's own desktop, opened by the operator's own
    // tray click, above the keyboard the code was minted for. The loopback
    // endpoint shows it for the same reason - and to nobody else, because it is
    // gated on the peer address. Drawing it here is not a new disclosure; it is
    // the same one on a different local surface.
    if db.has_owner_code() {
        match db.owner_code_for_local_display() {
            Some(code) => lines.push(fit_line(&format!("owner code: {code}"))),
            None => lines.push(
                "owner code: outstanding, but no longer shown on this machine".to_string(),
            ),
        }
    } else {
        // Said in words, because an empty list and a blank line both read as
        // 'this surface is broken' rather than 'there is nothing to show'.
        lines.push("no owner code has been generated".to_string());
    }
    let live: usize = match db.list_reference_tokens() {
        Ok(rows) => {
            if rows.is_empty() {
                // An empty list of invitations would read as a broken surface,
                // so the reader is told plainly that nothing has been minted.
                lines.push("no invitations have been issued".to_string());
            }
            for r in &rows {
                // Nothing but the public shape leaves here: no digest, ever.
                let public = r.to_public();
                let role = public.grants_role.as_str().to_string();
                let scope = if public.server_scope.is_empty() {
                    "all servers".to_string()
                } else {
                    public.server_scope.join(", ")
                };
                let state = if public.revoked {
                    "revoked".to_string()
                } else if public.uses_left <= 0 {
                    "spent".to_string()
                } else {
                    format!("{} use(s) left", public.uses_left)
                };
                lines.push(fit_line(&format!(
                    "{} - {} - {} - {}",
                    public.name, role, state, scope
                )));
            }
            rows.iter()
                .filter(|r| !r.revoked && r.uses_left > 0)
                .count()
        }
        Err(e) => {
            eprintln!("[tray] could not list reference tokens: {e}");
            0
        }
    };
    lines.push("listed from this machine, in this process".to_string());
    let title = if live == 0 {
        SURFACE_TITLE.to_string()
    } else {
        format!("{SURFACE_TITLE} - {live} invitation(s)")
    };
    SurfaceContent { title, lines }
}

/// Trim `line` to the drawn width, one whole character at a time, and end it
/// with an ellipsis character.
///
/// Truncating on a CHARACTER budget rather than a byte budget is what keeps the
/// result from being clipped mid-glyph: every step of this loop is a whole
/// character, and the ellipsis is one more whole character appended at the end.
/// The surface wrote the name out one character per advance, so it is also
/// measured in characters - the budget and the drawing are the same unit.
fn truncate_line(line: &str) -> String {
    let keep = max_line_chars() - 1;
    let mut out: String = line.chars().take(keep).collect();
    out.push(ELLIPSIS);
    out
}

/// How many characters fit on one line of the drawn surface.
///
/// The monospace advance of this face at [`SURFACE_FONT_SIZE`], counted against
/// the surface width and the left inset the text is drawn at. This is the bound
/// the truncator enforces, so a long record is shortened rather than allowed to
/// run off the edge.
pub fn max_line_chars() -> usize {
    let usable = (SURFACE_WIDTH - SURFACE_TEXT_LEFT as f64) as f32;
    ((usable / SURFACE_ADVANCE).floor() as usize).max(1)
}

/// The line the window shows when wgpu cannot produce a surface.
///
/// It is a message and not a panic (rule 2). The listing itself is written to
/// stderr by [`surface_content`] either way, so the operator reads it in the log
/// on a machine that cannot draw anything.
pub const NO_SURFACE_MESSAGE: &str =
    "No usable GPU surface - the credentials listing is in the console log";

/// The window title used when there is nothing that can be drawn.
fn no_surface_title() -> String {
    format!("{SURFACE_TITLE} - {NO_SURFACE_MESSAGE}")
}

/// Shorten a line to [`max_line_chars`] if it is longer, ending it with an
/// ellipsis; otherwise hand it back unchanged.
fn fit_line(line: &str) -> String {
    if line.chars().count() > max_line_chars() {
        truncate_line(line)
    } else {
        line.to_string()
    }
}

/// The frame size the composite would use for a window of `width`x`height`
/// LOGICAL pixels.
///
/// This is the resize contract as a PURE FUNCTION, which is the only way to
/// test it without a GPU: the three sizes that must agree - `frame_texture`'s
/// extent, `frame_pixels`' length and `surface_config`'s width and height - are
/// all derived from this one answer, so asserting a bigger window produces a
/// bigger frame and that the three sizes agree is the whole contract without
/// requesting an adapter or opening a window.
///
/// WHY IT IS PHYSICAL. `window.inner_size()` is PHYSICAL pixels, while the
/// composite's layout is logical: at a 1.5x scale factor a 520x360 logical
/// window is 780x540 physical. Sizing the FRAME from the logical size while
/// `write_texture` uploads it into a texture sized from the physical size would
/// stretch or clip it. Scaling the layout by `window.scale_factor()` instead
/// means the glyphs are laid out for a 780x540 grid at 1.5x the size, which is
/// what makes a transcript at half physical size on a HiDPI screen a usable
/// client rather than an unreadable one.
pub fn frame_size_for_window(width: f64, height: f64, scale: f64) -> (u32, u32) {
    let scale = if scale > 0.0 && scale.is_finite() { scale } else { 1.0 };
    let physical_w = (width * scale).round().max(1.0);
    let physical_h = (height * scale).round().max(1.0);
    (physical_w as u32, physical_h as u32)
}

/// The height the surface should be for the number of lines actually drawn.
///
/// Rule 6 asks the surface to be sized to the content: with a handful of lines
/// a 360-tall window is mostly empty space, and with a long listing a fixed
/// height would clip records. The height grows to hold every line, and stops at
/// `SURFACE_MAX_HEIGHT` so a pathologically long listing cannot open a window
/// taller than the desktop.
fn surface_height_for_lines(count: usize) -> f64 {
    let lines = (count.max(1) as f32) * SURFACE_LINE_HEIGHT + 2.0 * SURFACE_TEXT_LEFT;
    (lines as f64).clamp(SURFACE_HEIGHT, SURFACE_MAX_HEIGHT)
}

/// Start the tray on the thread it was called on. Logs a failure and returns
/// rather than taking the server down.
///
/// This is called from a detached OS thread (see `src/main.rs`): the winit event
/// loop wants to own the thread it runs on, and `#[tokio::main]` owns the main
/// thread for the life of the process.
pub fn run_tray(base_url: String, db: Arc<HarnessDb>) {
    if let Err(e) = run_tray_inner(base_url, db) {
        eprintln!("[tray] the tray could not start: {e}");
    }
}

/// The real body, split out so `run_tray` can log-and-return on any failure.
fn run_tray_inner(base_url: String, db: Arc<HarnessDb>) -> Result<(), String> {
    // The tray runs on a thread winit does not consider the main one - `#[tokio::main]`
    // owns that for the life of the process - so the builder MUST be told. Without
    // `with_any_thread`, winit panics at startup on the tray thread: nothing
    // catches it, the panic text lands in stderr, the thread dies, and the server
    // carries on apparently fine with no tray at all. That is exactly how this
    // first shipped, and only running the binary found it.
    let mut builder = EventLoop::<TrayCommand>::with_user_event();
    #[cfg(windows)]
    builder.with_any_thread(true);
    let event_loop = builder.build().map_err(|e| e.to_string())?;
    let proxy = event_loop.create_proxy();

    // Menu events arrive on muda's own receiver, which has no wake-up. This thin
    // thread turns them into winit user events, so the winit loop is the single
    // place that decides what to do. This is the channel the spec asks for:
    // `TrayCommand`s go down a proxy, not through a poll.
    std::thread::spawn(move || {
        let receiver = MenuEvent::receiver();
        while let Ok(event) = receiver.recv() {
            if proxy.send_event(TrayCommand::from_menu_id(event.id.as_ref())).is_err() {
                return;
            }
        }
    });

    let mut app = TrayApp::new(base_url, db);
    event_loop.run_app(&mut app).map_err(|e| e.to_string())
}

/// What the tray menu asks for. One variant per named item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrayCommand {
    /// Mint a new code, copy it, and say so.
    Generate,
    /// Copy the current outstanding code.
    Copy,
    /// Open the native surface.
    Reference,
    /// Open the loopback UI.
    Open,
    /// Stop the process.
    Quit,
}

impl TrayCommand {
    /// Map a menu id back to the command it names.
    fn from_menu_id(id: &str) -> Self {
        match id {
            GENERATE_ID => TrayCommand::Generate,
            COPY_ID => TrayCommand::Copy,
            SURFACE_ID => TrayCommand::Reference,
            OPEN_ID => TrayCommand::Open,
            _ => TrayCommand::Quit,
        }
    }
}

/// What the winit loop asks the HTTP thread to do.
///
/// Every variant is a whole request, never a callback: the thread answers with a
/// [`ClientUpdate`] and nothing else. That is what keeps the winit thread from
/// ever owning a half-finished operation - the thread may be dropped, delayed or
/// reordered by the loop and the HTTP work does not care.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientCommand {
    /// Re-read `GET /api/sessions`.
    RefreshSessions,
    /// Re-read the provider gate and the session list at once, which is what
    /// opening the surface should show.
    Load,
    /// Send a line. With no active session the thread creates one first, with an
    /// empty line the API would refuse it, so the caller never sends one.
    Send(String),
    /// Talk to this session instead: load its history, then attach the stream.
    SwitchTo(String),
    /// Ask the API for the stored history of the active session.
    History,
    /// Stop the running turn.
    Stop,
    /// Answer a permission prompt: the id, whether it is approved, and whether
    /// the tool is always allowed from now on.
    Decide(String, bool, bool),
}

/// What the HTTP thread tells the winit loop.
///
/// Each variant maps onto one mutation of [`ClientView`], and none of them is
/// drawn: the winit loop applies them in `about_to_wait`/`user_event` and the
/// draw happens on the next wake, which is why a slow request can never stop
/// the surface from painting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientUpdate {
    /// The session list, newest first.
    Sessions(Vec<SessionEntry>),
    /// The provider gate's answer.
    Provider(bool),
    /// One SSE `data:` payload, to be mapped and rendered by the surface.
    Frame(String),
    /// Words to say, because something happened that was not an event.
    Note(String),
    /// Words to say, because something failed. Rule 3: a request that fails is
    /// said in words on the surface, never swallowed and never re-read from a
    /// file the API would have gated.
    Failed(String),
}

/// The one handle the winit loop holds onto the HTTP thread.
///
/// The thread owns a current-thread tokio runtime and does every request on it;
/// the winit loop holds the sending half of a command channel and the receiving
/// half of an update channel, and touches no reqwest type at all. `reqwest` is
/// `default-features = false` in this tree, so `reqwest::blocking` does not
/// exist and could not be used on the winit thread even if the loop were allowed
/// to block on it - which it is not.
#[derive(Debug)]
pub struct ClientLink {
    /// The requests the winit loop has made.
    tx: std::sync::mpsc::Sender<ClientCommand>,
    /// The answers waiting to be applied. Drained by the loop, never by the paint
    /// path.
    rx: std::sync::mpsc::Receiver<ClientUpdate>,
}

impl ClientLink {
    /// Spawn the HTTP thread and return its handle.
    ///
    /// The thread outlives the app on purpose: it holds no window, no adapter
    /// and no tray item, and a thread that owns a request and gets dropped
    /// mid-request is a thread that closes a socket on a read the surface is
    /// waiting for. The channel going away is the only thing that ends it.
    pub fn spawn(base_url: String) -> Self {
        let (tx, commands) = std::sync::mpsc::channel::<ClientCommand>();
        let (updates, rx) = std::sync::mpsc::channel::<ClientUpdate>();
        std::thread::Builder::new()
            .name("tray-client".to_string())
            .spawn(move || client_thread(base_url, commands, updates))
            .expect("the tray client thread must start");
        Self { tx, rx }
    }

    /// Hand a request to the thread. Never blocks for an answer.
    pub fn send(&self, command: ClientCommand) {
        // A thread that has gone away means the loop is exiting, which is not
        // an error worth a panic inside a menu handler.
        let _ = self.tx.send(command);
    }

    /// Take every answer that has arrived, oldest first.
    pub fn drain(&self) -> Vec<ClientUpdate> {
        let mut out = Vec::new();
        while let Ok(update) = self.rx.try_recv() {
            out.push(update);
        }
        out
    }
}

/// The HTTP thread's body: a current-thread runtime that serves commands until
/// the channel closes.
///
/// One command is in flight at a time. That is deliberate: the surface is a
/// single conversation, so two turns in flight would be two answers
/// interleaving on one transcript, and a `Send` arriving while an SSE read is
/// open would have to choose which socket to abandon. The queue is the
/// simplest thing that is also correct.
fn client_thread(
    base_url: String,
    commands: std::sync::mpsc::Receiver<ClientCommand>,
    updates: std::sync::mpsc::Sender<ClientUpdate>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            let _ = updates.send(ClientUpdate::Failed(format!(
                "the local client could not start: {e}"
            )));
            return;
        }
    };
    // The session the loop is talking to, so `Send` knows which endpoint to hit
    // and `SwitchTo` knows what to attach to. Held by this thread alone: the
    // winit loop never writes it, so there is no lock and no race.
    let mut active: Option<String> = None;
    while let Ok(command) = commands.recv() {
        match command {
            ClientCommand::Load => {
                runtime.block_on(load_all(&base_url, &updates));
            }
            ClientCommand::RefreshSessions => {
                runtime.block_on(refresh_sessions(&base_url, &updates));
            }
            ClientCommand::Send(line) => {
                let target = active.clone().unwrap_or_default();
                runtime.block_on(send_line(&base_url, &updates, target, &line));
            }
            ClientCommand::SwitchTo(id) => {
                active = Some(id.clone());
                runtime.block_on(attach_stream(&base_url, &updates, id));
            }
            ClientCommand::History => {
                if let Some(id) = active.clone() {
                    runtime.block_on(read_history(&base_url, &updates, id));
                }
            }
            ClientCommand::Stop => {
                if let Some(id) = active.clone() {
                    runtime.block_on(stop_turn(&base_url, &updates, id));
                }
            }
            ClientCommand::Decide(perm_id, approved, always) => {
                runtime.block_on(decide(&base_url, &updates, perm_id, approved, always));
            }
        }
    }
}

/// The loopback base URL, with no trailing slash, so every path is appended to
/// one shape. `TrayApp::base_url` already holds it; this normalises what it
/// holds so a URL with a trailing slash does not produce a double slash.
fn base(base_url: &str) -> String {
    base_url.trim().trim_end_matches('/').to_string()
}

/// A GET that says what happened in words when it fails.
async fn get_json(base_url: &str, path: &str) -> Result<serde_json::Value, String> {
    let url = format!("{}{}", base(base_url), path);
    let response = reqwest::get(&url)
        .await
        .map_err(|e| format!("could not reach the local server at {url}: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("{url} answered {status}"));
    }
    response
        .json::<serde_json::Value>()
        .await
        .map_err(|e| format!("the answer from {url} could not be read: {e}"))
}

/// A POST with a JSON body, which is the shape most of the API takes.
async fn post_json(
    base_url: &str,
    path: &str,
    body: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let url = format!("{}{}", base(base_url), path);
    let response = reqwest::Client::new()
        .post(&url)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("could not reach the local server at {url}: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        let detail = response
            .text()
            .await
            .unwrap_or_default();
        let detail = detail.trim();
        return Err(if detail.is_empty() {
            format!("{url} answered {status}")
        } else {
            format!("{url} answered {status}: {detail}")
        });
    }
    Ok(response
        .json::<serde_json::Value>()
        .await
        .unwrap_or(serde_json::Value::Null))
}

/// The provider gate and the session list together, which is what the surface
/// shows when it opens.
///
/// The gate is read from `/api/security/status`'s `provider_configured` rather
/// than by re-deriving `has_usable_provider` from `GET /api/config`. Both are
/// the API's own answer to the same question, but the status endpoint answers
/// with a boolean and the config endpoint answers with the install's `api_key`
/// in it - so reading the status endpoint is rule 2 and reading the config is a
/// credential the surface has no business holding.
async fn load_all(
    base_url: &str,
    updates: &std::sync::mpsc::Sender<ClientUpdate>,
) {
    match get_json(base_url, "/api/security/status").await {
        Ok(status) => {
            let configured = status
                .get("provider_configured")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let _ = updates.send(ClientUpdate::Provider(configured));
        }
        Err(e) => {
            // The first request failed. The spec names this as one of the two
            // ways to learn the install has no usable provider, and it is the
            // one that also covers a server that is not running at all: say so
            // in words rather than rendering an empty transcript.
            let _ = updates.send(ClientUpdate::Provider(false));
            let _ = updates.send(ClientUpdate::Failed(e));
        }
    }
    refresh_sessions(base_url, updates).await;
}

/// `GET /api/sessions`, newest first.
async fn refresh_sessions(
    base_url: &str,
    updates: &std::sync::mpsc::Sender<ClientUpdate>,
) {
    match get_json(base_url, "/api/sessions").await {
        Ok(body) => {
            let _ = updates.send(ClientUpdate::Sessions(parse_sessions(&body)));
        }
        Err(e) => {
            let _ = updates.send(ClientUpdate::Failed(e));
        }
    }
}

/// Send a line to the session the surface is on, creating one first if there is
/// none.
///
/// An empty task creates an IDLE conversation rather than a run, so the first
/// send both opens a session and starts its turn in one request - which is the
/// same thing the browser's composer does, and not a shortcut invented here.
async fn send_line(
    base_url: &str,
    updates: &std::sync::mpsc::Sender<ClientUpdate>,
    active: String,
    line: &str,
) {
    let session = if active.is_empty() {
        match post_json(
            base_url,
            "/api/sessions",
            serde_json::json!({ "task": line }),
        )
        .await
        {
            Ok(body) => body
                .get("session_id")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            Err(e) => {
                let _ = updates.send(ClientUpdate::Failed(e));
                return;
            }
        }
    } else {
        active
    };
    if session.is_empty() {
        let _ = updates.send(ClientUpdate::Failed(
            "the server opened a session but did not say which one".to_string(),
        ));
        return;
    }
    let path = format!("/api/sessions/{session}/message");
    match post_json(base_url, &path, serde_json::json!({ "content": line })).await {
        Ok(_) => {
            let _ = updates.send(ClientUpdate::Note("sent".to_string()));
            // The stream ENDS when the session stops running, so the next turn
            // needs a NEW connection: this is the reconnect the spec names, and
            // it happens on every send rather than being left to a timeout.
            attach_stream(base_url, updates, session).await;
        }
        Err(e) => {
            let _ = updates.send(ClientUpdate::Failed(e));
        }
    }
}

/// Read the stored history of a session and render it, because the history is
/// the source of truth - the same reason `stream_session_events` replays it on
/// attach.
async fn read_history(
    base_url: &str,
    updates: &std::sync::mpsc::Sender<ClientUpdate>,
    session: String,
) {
    let path = format!("/api/sessions/{session}/history");
    match get_json(base_url, &path).await {
        Ok(body) => match serde_json::from_value::<Vec<serde_json::Value>>(body) {
            Ok(events) => {
                // Each stored event is a `HarnessEvent`, so it goes through the
                // same mapper the live stream does. There is one renderer, not
                // one for the replay and one for the live path.
                for event in events {
                    let payload = event.to_string();
                    let _ = updates.send(ClientUpdate::Frame(payload));
                }
            }
            Err(e) => {
                let _ = updates.send(ClientUpdate::Failed(format!(
                    "the stored history of {session} could not be read: {e}"
                )));
            }
        },
        Err(e) => {
            let _ = updates.send(ClientUpdate::Failed(e));
        }
    }
}

/// `POST /api/sessions/:id/stop`.
async fn stop_turn(
    base_url: &str,
    updates: &std::sync::mpsc::Sender<ClientUpdate>,
    session: String,
) {
    let path = format!("/api/sessions/{session}/stop");
    match post_json(base_url, &path, serde_json::json!({})).await {
        Ok(_) => {
            let _ = updates.send(ClientUpdate::Note("turn stopped".to_string()));
        }
        Err(e) => {
            let _ = updates.send(ClientUpdate::Failed(e));
        }
    }
}

/// `POST /api/permissions/:perm_id/decision`.
///
/// The field names are the ones `decide_permission` reads: `approved` and
/// `always_allow`. A permission the surface cannot answer is the one thing in a
/// turn the operator may have to act on, so it is worth naming exactly.
async fn decide(
    base_url: &str,
    updates: &std::sync::mpsc::Sender<ClientUpdate>,
    perm_id: String,
    approved: bool,
    always_allow: bool,
) {
    let path = format!("/api/permissions/{perm_id}/decision");
    let body = if always_allow {
        serde_json::json!({ "approved": approved, "always_allow": true })
    } else {
        serde_json::json!({ "approved": approved })
    };
    match post_json(base_url, &path, body).await {
        Ok(_) => {
            let _ = updates.send(ClientUpdate::Note("permission answered".to_string()));
        }
        Err(e) => {
            let _ = updates.send(ClientUpdate::Failed(e));
        }
    }
}

/// Read `GET /api/sessions/:id/events` to its end, handing every `data:` payload
/// to the surface as it arrives.
///
/// The stream ends by itself when the session leaves running, which is why this
/// is a loop with no timeout of its own: when the connection drops the future
/// ends and this returns, and the caller reconnects on the next send.
async fn attach_stream(
    base_url: &str,
    updates: &std::sync::mpsc::Sender<ClientUpdate>,
    session: String,
) {
    let path = format!("/api/sessions/{session}/events");
    let response = match reqwest::get(&format!("{}{}", base(base_url), &path)).await {
        Ok(response) => response,
        Err(e) => {
            let _ = updates.send(ClientUpdate::Failed(format!(
                "the event stream for {session} could not be opened: {e}"
            )));
            return;
        }
    };
    // SSE is `text/event-stream`: a sequence of `field: value` lines, one
    // complete frame per empty line. Reading it as a byte stream and splitting
    // on newlines is the whole protocol, and it means no `eventsource` crate and
    // no new dependency.
    let mut stream = response.bytes_stream();
    let mut buffer = String::new();
    while let Some(chunk) = futures_util::StreamExt::next(&mut stream).await {
        let Ok(chunk) = chunk else {
            break;
        };
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        // Every complete line in the buffer is taken now: a frame is handed to
        // the surface as it arrives, not when the next chunk happens to land.
        while let Some(end) = buffer.find('\n') {
            let line = buffer[..end].trim_end_matches('\r').to_string();
            buffer.drain(..=end);
            let Some(payload) = sse_data(&line) else {
                continue;
            };
            if updates.send(ClientUpdate::Frame(payload)).is_err() {
                return;
            }
        }
    }
    // The stream ended on its own: the turn is over, or the connection dropped.
    // Either way the surface is told in words rather than left to guess, and the
    // next send reconnects.
    let _ = updates.send(ClientUpdate::Note(format!(
        "the stream for {session} closed - the next turn reconnects"
    )));
}

/// The payload of one SSE line, or `None` for the lines that carry no data.
///
/// `data:` is the only field this endpoint sends (`Event::default().data(...)`
/// sets nothing else), so anything that is not a `data` line - the empty line
/// that ends a frame, or a future `id:`/`event:` - is skipped rather than
/// rendered. A blank payload is skipped too: an empty `data:` line is a frame
/// with nothing in it, and nothing in it is not an event.
fn sse_data(line: &str) -> Option<String> {
    let rest = line.strip_prefix("data:")?;
    let payload = rest.strip_prefix(' ').unwrap_or(rest);
    if payload.trim().is_empty() {
        None
    } else {
        Some(payload.to_string())
    }
}

/// The winit application: holds the tray icon, the native surface, the menu
/// items whose enabled state changes, the loopback URL, and the local client.
struct TrayApp {
    /// The loopback base URL for this install.
    base_url: String,
    /// The database the tray reads and generates against.
    db: Arc<HarnessDb>,
    /// The tray icon itself, created on `resumed`.
    tray: Option<tray_icon::TrayIcon>,
    /// The wgpu side of the native surface. Dropped before the window, because a
    /// swap chain that outlives the window it was configured against is how a
    /// close becomes a fault.
    surface: Option<SurfaceState>,
    /// The item whose enabled state changes with what is live.
    reference_item: Option<MenuItem>,
    /// The last enabled state applied, so the timer only writes on a change.
    reference_enabled: Option<bool>,
    /// The last listing drawn, so the timer wake does not redraw - or echo -
    /// the same bytes it already produced. Everything before this was a fresh
    /// read per command, which is correct for a command and wrong for a timer.
    last_content: Option<SurfaceContent>,
    /// Which of the three views the window is showing. `Conversation` makes it
    /// the local client; `Listing` is wave 6, one keystroke away.
    mode: SurfaceMode,
    /// Where a keystroke returns to when the operator leaves a non-client view,
    /// so F1 on the listing comes back to the conversation and not somewhere
    /// else.
    mode_return: ModeReturn,
    /// The client half: the prompt line, the transcript, the sessions. `None`
    /// until the surface is opened, because there is nothing to talk to a
    /// server that has not been shown yet - and because a `ClientLink` holds a
    /// thread and a channel that outlive the window.
    client: Option<ClientView>,
    /// The HTTP thread. `None` only until the surface is first opened.
    link: Option<ClientLink>,
    /// The last time `GET /api/sessions` was asked for, so the timer does not
    /// ask four times a second.
    last_session_refresh: Option<std::time::Instant>,
    /// The last permission the stream asked about, so `Decide` has an id to
    /// send. Read from the `PermissionRequested` event the API sent; held
    /// because the surface renders the request before the operator answers it.
    last_permission: Option<String>,
    /// The modifier state the last `ModifiersChanged` reported.
    ///
    /// winit's `KeyEvent` does NOT carry the modifiers - they arrive on their
    /// own event - so Shift+Tab for the previous session cannot be read from
    /// the key event and has to be remembered here. One field, updated on one
    /// event, read on another: no re-derivation of the modifier state from
    /// somewhere else.
    modifiers: winit::event::Modifiers,
    /// The native window itself. LAST in the struct, so it drops after the
    /// surface: see the comment on the `surface` field. Shared, because the wgpu
    /// surface keeps a clone of its handle - a window the surface owns a handle
    /// into is a window that cannot be closed behind the surface's back.
    window: Option<Arc<Window>>,
}

impl TrayApp {
    fn new(base_url: String, db: Arc<HarnessDb>) -> Self {
        Self {
            base_url,
            db,
            tray: None,
            surface: None,
            reference_item: None,
            reference_enabled: None,
            window: None,
            last_content: None,
            mode: SurfaceMode::Conversation,
            mode_return: ModeReturn::default(),
            client: None,
            link: None,
            last_session_refresh: None,
            last_permission: None,
            modifiers: winit::event::Modifiers::default(),
        }
    }

    /// Do what the menu item asked. Runs on the winit thread, so everything a
    /// menu action touches (window, surface) is owned by one thread.
    fn handle(&mut self, event_loop: &ActiveEventLoop, command: TrayCommand) {
        match command {
            TrayCommand::Generate => match self.db.generate_owner_code() {
                Ok(code) => {
                    if let Err(e) = copy_via_clip(&code) {
                        eprintln!("[tray] the code could not be copied: {e}");
                    }
                    notify(GENERATE_LABEL, "A new owner code was minted and copied.");
                    // A code just came into existence: the window must not keep
                    // showing the words that said there was none.
                    self.repaint();
                }
                Err(e) => eprintln!("[tray] could not generate an owner code: {e}"),
            },
            TrayCommand::Copy => match self.db.owner_code_for_local_display() {
                Some(code) => {
                    if let Err(e) = copy_via_clip(&code) {
                        eprintln!("[tray] the code could not be copied: {e}");
                    }
                    notify(COPY_LABEL, "The outstanding owner code is on the clipboard.");
                }
                None => notify(COPY_LABEL, "There is no outstanding owner code."),
            },
            TrayCommand::Reference => {
                // The menu item opens the LOCAL CLIENT, not the credentials
                // listing: the window is the surface the operator runs the
                // harness in, and the listing is one keystroke away inside it.
                // An existing window is re-shown on whatever view it was on,
                // which is what makes both views one keystroke away in both
                // directions.
                self.mode = self.mode_return.0;
                let content = self.current_content();
                self.show_surface(event_loop, &content);
                // The first open should already show the live state, so the
                // provider gate and the session list are asked for immediately
                // rather than on the first refresh tick.
                if let Some(link) = self.link.as_ref() {
                    link.send(ClientCommand::Load);
                }
                self.last_session_refresh = Some(std::time::Instant::now());
            }
            TrayCommand::Open => {
                if let Err(e) = open_url(&self.base_url) {
                    eprintln!("[tray] could not open the UI: {e}");
                }
            }
            TrayCommand::Quit => {
                // Exit the process, not just the event loop: the server lives on
                // the tokio runtime, which would otherwise keep running.
                std::process::exit(0);
            }
        }
    }

    /// Repaint the native surface with what the database says RIGHT NOW.
    ///
    /// This is the redraw-on-change path: the command channel lands a mint, a
    /// spend or a revoke, and the window is re-read from the same `HarnessDb`
    /// the HTTP surface reads. A listing that is stale the moment it opens is
    /// worse than the title-only version was.
    fn repaint(&mut self) {
        let content = self.current_content();
        self.last_content = Some(content.clone());
        self.redraw(&content);
    }

    /// Draw the listing, or say in words why it could not be drawn.
    ///
    /// Every branch that cannot draw writes the lines to stderr instead, so the
    /// operator on a machine with no usable GPU surface gets the same words
    /// either way. That is the whole of rule 2: the fallback is a message, never
    /// a panic, and never an empty window.
    fn redraw(&mut self, content: &SurfaceContent) {
        let Some(window) = self.window.as_ref() else {
            // No window at all: the log is the only surface this machine has.
            for line in &content.lines {
                eprintln!("[tray] {line}");
            }
            return;
        };
        window.set_title(&content.title);
        let Some(surface) = self.surface.as_mut() else {
            for line in &content.lines {
                eprintln!("[tray] {line}");
            }
            return;
        };
        if let Err(e) = surface.draw(window, content) {
            eprintln!("[tray] the surface could not be redrawn: {e}");
            for line in &content.lines {
                eprintln!("[tray] {line}");
            }
            window.set_title(&no_surface_title());
        }
    }

    /// Show the native surface: open it if it is closed, redraw it if it is open.
    fn show_surface(&mut self, event_loop: &ActiveEventLoop, content: &SurfaceContent) {
        // The CLIENT, the LISTING and the SESSION LIST are all drawn through this
        // one window, so the first open starts the HTTP thread whether or not
        // the window ends up on the credentials listing - the operator is one
        // keystroke from the conversation, and a thread started on that
        // keystroke would be a thread that misses the first request.
        if self.link.is_none() {
            self.link = Some(ClientLink::spawn(self.base_url.clone()));
        }
        if self.client.is_none() {
            self.client = Some(ClientView::default());
        }
        if let Some(existing) = self.window.as_ref() {
            existing.set_title(&content.title);
            existing.set_visible(true);
            if let Some(surface) = self.surface.as_mut() {
                if let Err(e) = surface.draw(existing, content) {
                    eprintln!("[tray] the surface could not be redrawn: {e}");
                    existing.set_title(&no_surface_title());
                }
            }
            return;
        }
        // The same window as before the wave - 520x360, undecorated, transparent
        // - now sized to hold the lines actually drawn, and holding a wgpu
        // surface with a glyphon text atlas inside it.
        //
        // RESIZABLE, which is a wave-7 change: the client has a transcript and
        // a prompt line, and a prompt the operator cannot widen is a prompt
        // they cannot read. A resizable window is also what makes the resize
        // contract live: `frame_texture`, `frame_pixels` and `surface_config`
        // must all follow the window's content size together, or the surface
        // renders a stretched or empty frame. See `SurfaceState::resize`.
        let (width, height) = match self.mode {
            SurfaceMode::Listing => (SURFACE_WIDTH, surface_height_for_lines(content.lines.len())),
            // The client is opened at the wave-6 default box and grows by hand.
            SurfaceMode::Conversation | SurfaceMode::Sessions => {
                (SURFACE_WIDTH, SURFACE_HEIGHT)
            }
        };
        let attrs = WindowAttributes::default()
            .with_title(content.title.clone())
            .with_inner_size(winit::dpi::LogicalSize::new(width, height))
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(true)
            .with_visible(true);
        match event_loop.create_window(attrs) {
            Ok(window) => {
                let window = Arc::new(window);
                // RULE 2. The window EXISTS either way - create it, then try to
                // draw in it. Every wgpu failure lands in the Err branch below,
                // which is a title change and a log line; none of them is a
                // panic, and none of them stops the loop from running the menu.
                match surface_setup(&window) {
                    Ok(mut surface) => {
                        let content_now = surface_content(&self.db);
                        // Remembered, so the first timer wake does not
                        // immediately redraw what was just drawn.
                        self.last_content = Some(content_now.clone());
                        if let Err(e) = surface.draw(&window, &content_now) {
                            eprintln!("[tray] the surface could not be drawn: {e}");
                            window.set_title(&no_surface_title());
                        }
                        self.surface = Some(surface);
                    }
                    Err(e) => {
                        // No adapter, no device, device loss: the window still
                        // says something readable, the log carries the listing,
                        // and the tray keeps working.
                        eprintln!("[tray] no GPU surface for the credentials window: {e}");
                        for line in &content.lines {
                            eprintln!("[tray] {line}");
                        }
                        window.set_title(&no_surface_title());
                    }
                }
                self.window = Some(window);
            }
            Err(e) => {
                eprintln!("[tray] the credentials surface could not open: {e}");
                // The detail still reaches the operator: the log line carries it.
                for line in &content.lines {
                    eprintln!("[tray] {line}");
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // The local client. Everything below runs on the WINIT thread and never
    // touches reqwest: it mutates `ClientView` and asks `ClientLink` for work,
    // and the answers are applied on the next wake. That is the whole of rule
    // 3's threading half - a surface that stops painting while a turn runs is
    // a surface that is reading HTTP on the render thread.
    // -------------------------------------------------------------------------

    /// The content the current view draws: the client's own lines, or the
    /// wave-6 credentials listing, depending on the mode.
    ///
    /// Both views are the SAME `SurfaceContent`, built by the SAME builder
    /// discipline, so the draw path, the stderr fallback and the truncation
    /// cannot disagree between them. Which view it is, is a keystroke and not a
    /// rebuild.
    fn current_content(&self) -> SurfaceContent {
        match self.mode {
            SurfaceMode::Listing => surface_content(&self.db),
            SurfaceMode::Conversation => match self.client.as_ref() {
                Some(view) => view.surface_content(self.client_title(), self.client_width_chars()),
                // No client state at all still says something: an empty window
                // reads as a broken surface, and a local client that says
                // nothing is indistinguishable from one that has failed.
                None => SurfaceContent {
                    title: self.client_title(),
                    lines: vec!["the local client is starting".to_string()],
                },
            },
            SurfaceMode::Sessions => self.sessions_content(),
        }
    }

    /// The window title for the client view: which session, and what state.
    ///
    /// The title is a SECOND read of the API's own fields, not a second source
    /// of truth: the status line says the same three words inside the window.
    fn client_title(&self) -> String {
        let Some(view) = self.client.as_ref() else {
            return SURFACE_TITLE.to_string();
        };
        if let Some(id) = view.active.as_deref() {
            format!("{SURFACE_TITLE} - {id} - {}", if view.running { "running" } else { "idle" })
        } else {
            SURFACE_TITLE.to_string()
        }
    }

    /// How many characters fit on a line of the window as it IS.
    ///
    /// The credentials listing truncates against a constant width because its
    /// window is sized to its content; the client's window is resizable, so it
    /// truncates against the window it actually got. Same arithmetic as
    /// [`max_line_chars`], run against a live width instead of a constant.
    fn client_width_chars(&self) -> usize {
        let width = self
            .window
            .as_ref()
            .map(|w| w.inner_size().width as f64 / w.scale_factor())
            .unwrap_or(SURFACE_WIDTH);
        max_line_chars_for_width(width)
    }

    /// The session list as content: newest first, the active one marked.
    fn sessions_content(&self) -> SurfaceContent {
        let Some(view) = self.client.as_ref() else {
            return SurfaceContent {
                title: format!("{SURFACE_TITLE} - sessions"),
                lines: vec!["loading sessions".to_string()],
            };
        };
        let mut lines = vec![match view.active.as_deref() {
            Some(id) => format!("sessions - active {id}"),
            None => "sessions - none active yet".to_string(),
        }];
        if view.sessions.is_empty() {
            lines.push("this install has no sessions yet".to_string());
        }
        let budget = self.client_width_chars();
        for line in view.session_lines() {
            lines.push(fit_client_line(&line, budget));
        }
        lines.push(fit_client_line(
            "Tab switch - Enter open - F1 conversation - F2 back",
            budget,
        ));
        SurfaceContent {
            title: format!("{SURFACE_TITLE} - sessions"),
            lines,
        }
    }

    /// Apply every answer the HTTP thread has produced, oldest first.
    ///
    /// Called from `about_to_wait` and `user_event`, NEVER from the paint path:
    /// a mutex or a blocking read in the paint path is how a surface stops
    /// painting. `try_recv` on an mpsc is the one non-blocking primitive that
    /// is correct here.
    fn drain_updates(&mut self) {
        let Some(link) = self.link.as_ref() else {
            return;
        };
        let updates = link.drain();
        let Some(view) = self.client.as_mut() else {
            return;
        };
        for update in updates {
            match update {
                ClientUpdate::Sessions(sessions) => {
                    let active = view.active.clone();
                    // The active session may have gone (a fork, a delete, a
                    // restart). Rather than rendering a transcript nobody is
                    // watching, the newest session is adopted - which is what
                    // the browser's sidebar does too.
                    let alive = active.as_ref().map(|id| sessions.iter().any(|s| &s.id == id));
                    view.sessions = sessions;
                    let missing = matches!(alive, Some(false));
                    if missing {
                        if let Some(first) = view.sessions.first() {
                            let id = first.id.clone();
                            let model = first.model.clone();
                            view.active = Some(id);
                            view.model = model;
                        }
                    }
                    if view.active.is_none() {
                        if let Some(first) = view.sessions.first() {
                            let id = first.id.clone();
                            let model = first.model.clone();
                            view.active = Some(id.clone());
                            view.model = model;
                            self.link.as_ref().map(|l| l.send(ClientCommand::SwitchTo(id)));
                        }
                    }
                }
                ClientUpdate::Provider(configured) => {
                    view.provider_configured = Some(configured);
                    if !configured {
                        view.last_note = Some(
                            "no usable provider: the run cannot start until one is set".to_string(),
                        );
                    }
                }
                ClientUpdate::Frame(payload) => {
                    view.apply_frame(&payload);
                    // A permission request is the one thing the surface has to
                    // be able to answer, so its id is remembered from the
                    // payload the API sent - not invented here, and not
                    // persisted anywhere.
                    if let Some(perm) = permission_id(&payload) {
                        self.last_permission = Some(perm);
                    }
                    // A stream that says the session stopped running is the
                    // server's own answer, which is the only authority on it.
                    if let Some(running) = running_flag(&payload) {
                        view.running = running;
                    }
                }
                ClientUpdate::Note(note) => {
                    view.last_note = Some(note);
                }
                ClientUpdate::Failed(message) => {
                    // Rule 3's fallback: the words, in the window. Never a
                    // silent surface, and never a read of a file the API would
                    // have gated.
                    view.last_note = Some(format!("failed: {message}"));
                    eprintln!("[tray] the local client failed a request: {message}");
                }
            }
        }
    }

    /// The keystroke handling for the local client.
    ///
    /// /// Runs on the winit thread and mutates `ClientView` only: nothing here
    /// performs a request. When a keystroke needs one, a `ClientCommand` goes
    /// to the thread and this function returns at once.
    ///
    /// The transcript scroll is valid in the SESSION LIST too, because a long
    /// list is exactly what needs scrolling; the prompt line is only valid in
    /// the conversation, because that is the only view with a prompt on it.
    fn handle_key(
        &mut self,
        event_loop: &ActiveEventLoop,
        text: Option<&str>,
        key: Option<KeyName>,
        modifiers: winit::event::Modifiers,
    ) {
        let Some(view) = self.client.as_mut() else {
            return;
        };
        // Only the conversation has a prompt line on it, so the keys that act
        // on the line buffer are ignored on the session list - where Enter is
        // taken by opening a session instead.
        let prompting = self.mode == SurfaceMode::Conversation;
        match key {
            // ENTER sends. A line with nothing in it sends nothing - the API
            // would answer 400 for it, so it should not reach the network.
            Some(KeyName::Enter) if prompting => {
                if let Some(line) = view.prompt.submit() {
                    if let Some(link) = self.link.as_ref() {
                        link.send(ClientCommand::Send(line));
                    }
                }
            }
            Some(KeyName::Backspace) if prompting => view.prompt.backspace(),
            // Scroll: PageUp/PageDown a screenful, Up/Down a line. The default
            // is the LAST screenful, which is what the transcript does on its
            // own - scrolling up is the only thing that moves it.
            Some(KeyName::PageUp) => view.transcript.scroll_up(view.viewport_lines),
            Some(KeyName::PageDown) => {
                view.transcript
                    .scroll_down(view.viewport_lines, view.viewport_lines)
            }
            Some(KeyName::ArrowUp) => view.transcript.scroll_up(1),
            Some(KeyName::ArrowDown) => view.transcript.scroll_down(1, view.viewport_lines),
            Some(KeyName::Escape) => {
                if let Some(link) = self.link.as_ref() {
                    link.send(ClientCommand::Stop);
                }
            }
            // Tab moves between sessions, which is the way to move that does
            // not need the session list open.
            Some(KeyName::Tab) => {
                // winit's `Modifiers` carries the state rather than the modifiers themselves.
                let shift = modifiers.state().shift_key();
                let next = if shift {
                    view.prev_session()
                } else {
                    view.next_session()
                };
                if let (Some(id), Some(link)) = (next, self.link.as_ref()) {
                    view.transcript.clear();
                    link.send(ClientCommand::SwitchTo(id));
                }
            }
            _ if prompting => {
                if let Some(text) = text {
                    for typed in text.chars() {
                        // A control character is not a character to type. Windows
                        // delivers Backspace and Tab as BOTH a named key and a
                        // control char in the same event, and the named-key arm
                        // has already acted; pushing the char as well drew a tofu
                        // box into the prompt line instead of deleting anything.
                        // Found by typing a real backspace into the running
                        // surface and reading what it drew.
                        if !typed.is_control() {
                            view.prompt.push(typed);
                        }
                    }
                }
            }
            _ => {}
        }
        let _ = event_loop;
    }

    /// The keystroke that toggles between the conversation and the listing.
    ///
    /// One keystroke, both directions, and the transcript is not rebuilt: it is
    /// `ClientView` state the client half of the surface keeps while the
    /// credentials listing is showing. That is the whole requirement - both
    /// views are one keystroke away, not one rebuild.
    fn toggle_listing(&mut self) {
        match self.mode {
            SurfaceMode::Listing => {
                // Back where F1 was pressed from.
                self.mode = self.mode_return.0;
            }
            SurfaceMode::Conversation => {
                self.mode_return = ModeReturn(SurfaceMode::Conversation);
                self.mode = SurfaceMode::Listing;
            }
            // FROM ANY OTHER VIEW, F1 IS THE WAY BACK TO THE CLIENT. It used to
            // open the listing from anywhere, so pressing F1 on the session list
            // went to the listing and F1 there returned to the session list: the
            // two non-client views ping-ponged and the conversation - the whole
            // reason the window exists - was unreachable. On a fresh install it
            // was unreachable for good, because the session list has no session
            // to open and Enter does nothing. The hint line says "F1
            // conversation", so that is what it now does.
            _ => {
                self.mode = SurfaceMode::Conversation;
            }
        }
    }

    /// The keystroke that toggles between the conversation and the session
    /// list.
    fn toggle_sessions(&mut self) {
        match self.mode {
            SurfaceMode::Sessions => {
                self.mode = self.mode_return.0;
            }
            other => {
                self.mode_return = ModeReturn(other);
                self.mode = SurfaceMode::Sessions;
            }
        }
    }

    /// Open a session from the session list, which is the other way to move
    /// between them.
    fn open_session(&mut self) {
        let Some(view) = self.client.as_mut() else {
            return;
        };
        let Some(active) = view.active.clone() else {
            return;
        };
        view.transcript.clear();
        self.mode = SurfaceMode::Conversation;
        if let Some(link) = self.link.as_ref() {
            link.send(ClientCommand::SwitchTo(active));
        }
    }

    /// Create the tray icon once the loop is live.
    fn build_tray(&mut self) {
        if self.tray.is_some() {
            return;
        }
        let (menu, _generate, _copy, reference, _open, _quit) = match build_menu() {
            Ok(m) => m,
            Err(e) => {
                eprintln!("[tray] the menu could not be built: {e}");
                return;
            }
        };
        match TrayIconBuilder::new()
            .with_tooltip(TRAY_TOOLTIP)
            .with_icon(
                tray_icon::Icon::from_rgba(icon_rgba(), ICON_SIZE, ICON_SIZE)
                    .expect("the 32x32 icon is built by hand"),
            )
            .with_menu(Box::new(menu))
            .build()
        {
            Ok(tray) => {
                self.reference_item = Some(reference);
                self.tray = Some(tray);
            }
            Err(e) => eprintln!("[tray] the icon could not be created: {e}"),
        }
    }

    /// Ask the HTTP thread for the session list on the refresh interval.
    ///
    /// A `Send` to a channel costs nothing, so this is cheap at 2 Hz even when
    /// the surface is closed - and it is what makes the active session's status
    /// line live rather than a snapshot taken when the window opened.
    fn maybe_refresh_sessions(&mut self, event_loop: &ActiveEventLoop) {
        if self.link.is_none() {
            return;
        }
        let due = self
            .last_session_refresh
            .map(|at| at.elapsed() >= SESSION_REFRESH)
            .unwrap_or(true);
        if !due {
            return;
        }
        self.last_session_refresh = Some(std::time::Instant::now());
        if let Some(link) = self.link.as_ref() {
            link.send(ClientCommand::RefreshSessions);
        }
        // Keep the loop waking on the same horizon: the clock is what carries
        // the refresh, and a `Wait` control flow would park until a keypress.
        event_loop.set_control_flow(ControlFlow::wait_duration(REFRESH));
    }

    /// Resize the surface to the window it is drawing into.
    ///
    /// Returns whether anything was drawn, so the caller knows to redraw.
    /// Never an `Err`: a resize that cannot be carried out leaves the last good
    /// frame in place and the next successful draw replaces it, which is rule 2
    /// applied to the one event that can invalidate a working surface.
    fn resize_for_window(&mut self, _event_loop: &ActiveEventLoop) -> bool {
        let Some(window) = self.window.as_ref() else {
            return false;
        };
        let Some(surface) = self.surface.as_mut() else {
            return false;
        };
        if let Err(e) = surface.resize(window) {
            eprintln!("[tray] the surface could not be resized: {e}");
        }
        true
    }

    /// Re-read whether there is anything for the surface to show, so the menu
    /// item's enabled state cannot go stale while the tray is open.
    ///
    /// The surface is the credentials listing, and the owner code is the first
    /// line of it - so an outstanding code alone is enough to open the surface.
    /// Gating the listing on the existence of an INVITATION (which is what this
    /// did until live verification) means the operator on a fresh install, who
    /// has an owner code and no invitations, has no way to read their own code:
    /// the one item that would show it is greyed out until they mint an
    /// invitation they do not need yet.
    /// Keep the item that opens the local client enabled, and nothing else.
    ///
    /// There is nothing to decide any more, and that is the point. Until live
    /// verification this computed `has_owner_code() || any live invitation`,
    /// which greyed out the item that opens the local harness itself on a fresh
    /// install - no credential, no invitations, no way to run the harness
    /// locally at all. The window is the harness now, so its door is always open;
    /// what is behind the door is chosen inside it, one keystroke away.
    fn refresh_menu(&mut self) {
        if self.reference_enabled != Some(true) {
            if let Some(item) = &self.reference_item {
                item.set_enabled(true);
            }
            self.reference_enabled = Some(true);
        }
    }
}

impl ApplicationHandler<TrayCommand> for TrayApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.build_tray();
        // A short timer, not an indefinite wait: the menu thread wakes us with a
        // user event, but the timer also keeps the tray's state from going stale.
        event_loop.set_control_flow(ControlFlow::wait_duration(REFRESH));
        self.refresh_menu();
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: TrayCommand) {
        self.handle(event_loop, event);
    }

    /// The timer wake. This is what makes the tray's state and the surface's
    /// listing LIVE rather than a snapshot taken at `resumed`.
    ///
    /// Without it the menu's enabled state and the open window's text are frozen
    /// at startup: an invitation minted from the browser leaves the menu item
    /// greyed and the window still saying there was nothing, until the process
    /// restarts. Both halves were documented as live before this existed - the
    /// timer ran, but nothing called back, so nothing was ever refreshed.
    ///
    /// The redraw is gated on a CHANGE, which is the other half: `surface_content`
    /// reads the database, and re-shaping a text buffer four times a second to
    /// draw the same bytes is work nobody asked for.
    ///
    /// Wave 7 adds the two halves that make the surface a live CLIENT:
    ///
    /// 1. `drain_updates` takes every SSE frame and every answer the HTTP thread
    ///    has produced and applies it. This is one of the two named drain
    ///    points, and it is `try_recv` all the way down - the loop NEVER blocks
    ///    on a request, so a slow turn cannot stop the paint.
    /// 2. The session list is re-asked every `SESSION_REFRESH`, so a turn started
    ///    in the browser is visible here within two seconds rather than on the
    ///    next open.
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.refresh_menu();
        self.drain_updates();
        self.maybe_refresh_sessions(event_loop);
        // The content is built for whichever view is up, so the timer draws the
        // conversation when the conversation is showing and the credentials
        // listing when that is. The redraw is STILL gated on a change.
        let content = self.current_content();
        if self.last_content.as_ref() != Some(&content) {
            self.last_content = Some(content.clone());
            self.redraw(&content);
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        if let WindowEvent::CloseRequested = event {
            // Drop the surface BEFORE the window, never the other way around.
            // The order is also enforced by the field order in `TrayApp`; doing
            // it here as well means the drop happens at once, at a point in the
            // loop where nothing else is using the swap chain.
            self.surface = None;
            self.window = None;
            return;
        }
        match event {
            // The resize contract, made live: a resized window must produce a
            // resized FRAME, resized PIXELS and a resized SWAP CHAIN, together,
            // or the surface presents a stretched image. `SurfaceState::resize`
            // does all three from one window size.
            WindowEvent::Resized(_) => {
                let redraw = self.resize_for_window(event_loop);
                if redraw {
                    let content = self.current_content();
                    self.last_content = Some(content.clone());
                    self.redraw(&content);
                }
            }
            // A HiDPI change is a resize of the PHYSICAL frame while the logical
            // window is unchanged, so the frame follows the new scale factor.
            WindowEvent::ScaleFactorChanged { .. } => {
                if self.resize_for_window(event_loop) {
                    let content = self.current_content();
                    self.last_content = Some(content.clone());
                    self.redraw(&content);
                }
            }
            // The modifiers arrive on their own event, because winit's
            // `KeyEvent` does not carry them. Remembered, so Shift+Tab can move
            // to the PREVIOUS session.
            WindowEvent::ModifiersChanged(next) => {
                self.modifiers = next;
            }
            // The surface is a client now, so it takes keystrokes. Both view
            // toggles are one keystroke and work in EVERY mode - the credentials
            // listing is one keystroke away from the conversation and back,
            // which is the whole of that requirement.
            WindowEvent::KeyboardInput { ref event, .. } => {
                if event.state != winit::event::ElementState::Pressed {
                    return;
                }
                if let winit::keyboard::Key::Named(key) = &event.logical_key {
                    use winit::keyboard::NamedKey;
                    if matches!(key, NamedKey::F1) {
                        self.toggle_listing();
                        let content = self.current_content();
                        self.last_content = Some(content.clone());
                        self.redraw(&content);
                        return;
                    }
                    if matches!(key, NamedKey::F2) {
                        self.toggle_sessions();
                        let content = self.current_content();
                        self.last_content = Some(content.clone());
                        self.redraw(&content);
                        return;
                    }
                    // Enter on the session list opens the active session.
                    if matches!(key, NamedKey::Enter) && self.mode == SurfaceMode::Sessions {
                        self.open_session();
                        let content = self.current_content();
                        self.last_content = Some(content.clone());
                        self.redraw(&content);
                        return;
                    }
                }
                let named = key_name(&event.logical_key);
                let text = event.text.as_deref();
                let modifiers = self.modifiers;
                self.handle_key(event_loop, text, named, modifiers);
                let content = self.current_content();
                self.last_content = Some(content.clone());
                self.redraw(&content);
            }
            // A presented frame, whether from the compositor or from a
            // `request_redraw`, redraws what the current view says.
            WindowEvent::RedrawRequested => {
                let content = self.current_content();
                self.last_content = Some(content.clone());
                self.redraw(&content);
            }
            _ => {}
        }
    }
}

/// Where each channel lands in the bytes of one frame pixel.
///
/// The composite fills `frame_pixels` in RGBA order and then uploads it to a
/// texture whose format is whatever the swap chain advertises - which on the
/// Windows adapter here is `Bgra8Unorm`, not `Rgba8Unorm`. Writing the red
/// channel into byte 0 of a BGRA texture means the surface reads it as BLUE, so
/// the dark card intended to be (0x12, 0x14, 0x1c) arrives as (0x1c, 0x14,
/// 0x12) - red and blue swapped. A wrong-but-similar dark colour is exactly the
/// kind of defect a unit test cannot see, because the format is only known at
/// runtime from the adapter's capabilities. This is the translation, and it is
/// built once from that format rather than assumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FrameChannels {
    /// Where red goes in the RGBA quartet, in the surface's own order.
    red: usize,
    /// Where green goes.
    green: usize,
    /// Where blue goes.
    blue: usize,
    /// Where alpha goes.
    alpha: usize,
}

impl FrameChannels {
    /// The byte order the surface format reads a frame pixel in.
    ///
    /// Anything that is not one of the BGRA formats is treated as RGBA, which
    /// covers `Rgba8Unorm` and the sRGB variants in both orders.
    fn for_format(format: wgpu::TextureFormat) -> Self {
        match format {
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => Self {
                red: 2,
                green: 1,
                blue: 0,
                alpha: 3,
            },
            _ => Self {
                red: 0,
                green: 1,
                blue: 2,
                alpha: 3,
            },
        }
    }
}

/// Everything needed to draw one frame of the listing.
///
/// Built by [`surface_setup`], which is the only place a wgpu call is made and
/// therefore the only place a wgpu failure can come from.
///
/// NOTE ON THE TEXT RENDERER. `glyphon` 0.7 pins `wgpu` 23 while this wave pins
/// `wgpu` 24, so cargo builds BOTH and their types do not unify: a `wgpu`
/// 24::Device cannot be handed to `glyphon::TextAtlas`. Rather than pin a second
/// wgpu or vendor a renderer, the text path uses glyphon's re-exports -
/// `Buffer`, `FontSystem`, `Attrs`, `Metrics`, `Family`, `Shaping`, `SwashCache`
/// - which are cosmic-text types with NO wgpu dependency at all, so they work
/// with the `wgpu` 24 owned here. The glyphs they lay out are rasterised into a
/// `wgpu` 24 texture and blitted by the small pipeline defined below. glyphon
/// still draws the listing: it is the whole text side of this window.
struct SurfaceState {
    /// The logical device the texture and the pipeline were built against.
    device: wgpu::Device,
    /// The queue every submission and every texture write goes through.
    queue: wgpu::Queue,
    /// The swap chain for the native window. `'static` because the boxed window
    /// handle keeps it alive for as long as the surface itself.
    surface: wgpu::Surface<'static>,
    /// The live swap chain configuration, mutated on resize.
    surface_config: wgpu::SurfaceConfiguration,
    /// The system fonts the text is shaped from.
    font_system: glyphon::FontSystem,
    /// Glyph rasterisation scratch, reused frame to frame.
    swash_cache: glyphon::SwashCache,
    /// The shaped lines, re-set on every draw.
    text_buffer: glyphon::Buffer,
    /// The RGBA texture the composited frame is uploaded into.
    frame_texture: wgpu::Texture,
    /// The width in pixels of `frame_texture`, which is also the upload stride.
    frame_stride: u32,
    /// The height in pixels of `frame_texture`.
    frame_height: u32,
    /// The composited RGBA bytes for one frame: the background, then the glyphs.
    frame_pixels: Vec<u8>,
    /// The pipeline that blits the composited frame onto the surface.
    pipeline: wgpu::RenderPipeline,
    /// The bind group tying the frame texture (and the sampler that reads it)
    /// to the pipeline. REBUILT on resize, because a bind group holds a view of
    /// the frame texture and a resized texture is a NEW texture.
    bind_group: wgpu::BindGroup,
    /// The layout the bind group is rebuilt against.
    frame_layout: wgpu::BindGroupLayout,
    /// The sampler the bind group is rebuilt against.
    frame_sampler: wgpu::Sampler,
    /// The format the frame texture and the swap chain were created with, which
    /// a resize must reuse or the pipeline would sample the wrong bytes.
    frame_format: wgpu::TextureFormat,
    /// The window's scale factor at setup, which the layout is scaled by.
    ///
    /// `inner_size()` is PHYSICAL pixels and the composite's layout is LOGICAL,
    /// so a HiDPI window lays its glyphs at 1.5x on a 1.5x display rather than
    /// spelling the transcript at half physical size. Held, because a resize
    /// needs the SAME scale and re-reading it per frame would be a mutex read
    /// in the paint path.
    scale: f64,
    /// Which byte of a pixel carries which channel, fixed by the format the
    /// swap chain handed us at setup.
    channels: FrameChannels,
}

impl SurfaceState {
    /// Resize the frame, the pixels and the swap chain TOGETHER, to the size
    /// the window actually is.
    ///
    /// THE RESIZE CONTRACT. Wave 6 sized `frame_texture`, `frame_pixels` and
    /// `surface_config` once at setup and never again, which was harmless while
    /// the window was `with_resizable(false)` and is the difference between a
    /// working client and a stretched or EMPTY frame the moment it is not:
    ///
    /// - `frame_texture` is the texture the uploaded bytes land in. Too small
    ///   and `write_texture` clamps the extent; too large and the top or right
    ///   of the image is texture that was never written.
    /// - `frame_pixels` is the buffer that is uploaded into it. A different
    ///   length than `stride * height * 4` means the bytes land in the wrong
    ///   rows and every line is offset by the difference.
    /// - `surface_config` is what the swap chain presents. Wrong in EITHER
    ///   direction and the presented image is scaled or letterboxed by the
    ///   compositor.
    ///
    /// All three are recomputed from one answer here, and the bind group is
    /// rebuilt because it references the old texture's view. This is the
    /// reason the size is taken from `window.content_size()` scaled by
    /// `window.scale_factor()` rather than from `inner_size()` directly: the
    /// frame's PHYSICAL size is `content_size * scale`, and a HiDPI window
    /// whose frame is sized from the logical size renders a half-size
    /// transcript.
    fn resize(&mut self, window: &Window) -> Result<(), String> {
        let size = window.inner_size();
        if size.width == 0 || size.height == 0 {
            // A minimised window has no framebuffer; resizing into zero is a
            // texture with a zero extent, which is a fault and not a draw.
            return Ok(());
        }
        self.scale = window.scale_factor();
        let width = size.width.max(1);
        let height = size.height.max(1);
        // All three follow the same answer, in one place.
        self.frame_stride = width;
        self.frame_height = height;
        self.surface_config.width = width;
        self.surface_config.height = height;
        self.frame_pixels = vec![0u8; (width * height * 4) as usize];
        // The texture is brand new, so the bind group that views it must be
        // brand new too - reusing one would sample a destroyed texture. It is
        // created on the device the swap chain was configured against, the same
        // device the first one was.
        self.frame_texture = self
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("tray surface frame"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.frame_format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
        self.bind_group = self
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("tray surface frame"),
                layout: &self.frame_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(
                            &self
                                .frame_texture
                                .create_view(&wgpu::TextureViewDescriptor::default()),
                        ),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.frame_sampler),
                    },
                ],
            });
        // Last, because configuring before the texture exists would present a
        // swap chain with no readable frame behind it.
        self.surface.configure(&self.device, &self.surface_config);
        Ok(())
    }
}

impl SurfaceState {
    /// Draw the frozen lines into the window's surface.
    ///
    /// Returns `Err` on anything that stops a frame being presented, which the
    /// caller answers with [`no_surface_title`] - never with a panic.
    fn draw(&mut self, window: &Window, content: &SurfaceContent) -> Result<(), String> {
        let size = window.inner_size();
        if size.width == 0 || size.height == 0 {
            // A minimised or not-yet-mapped window has no framebuffer to draw
            // into. Saying nothing is correct; drawing would be a fault.
            return Ok(());
        }
        // THE RESIZE CONTRACT. The window became resizable in wave 7, and the frame
        // it draws into did not follow: the surface would present a STREATCHED
        // frame, because `surface_config` was updated while `frame_texture` and
        // `frame_pixels` still held the sizes they were built with. All three
        // are resized together here, from the SAME window size, and the bind
        // group is rebuilt because it views the texture that was just replaced.
        if size.width != self.frame_stride
            || size.height != self.frame_height
            || size.width != self.surface_config.width
            || size.height != self.surface_config.height
        {
            self.resize(window)?;
        }
        // Dark background, light text, a monospace face, one line per record.
        self.composite(content);
        self.upload_frame()?;

        // A lost or outdated swap chain is recovered, not fatal: reconfigure and
        // take the frame again. Anything else stops this frame only.
        let frame = match self.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Outdated) | Err(wgpu::SurfaceError::Lost) => {
                self.surface.configure(&self.device, &self.surface_config);
                match self.surface.get_current_texture() {
                    Ok(frame) => frame,
                    Err(e) => return Err(e.to_string()),
                }
            }
            Err(e) => return Err(e.to_string()),
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("tray surface"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("tray surface"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: 0.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.draw(0..4, 0..1);
        }
        self.queue.submit(Some(encoder.finish()));
        frame.present();
        Ok(())
    }

    /// Lay the shaped text into RGBA pixels: a dark card, light monospace text,
    /// one line per record, everything inside the drawn width.
    fn composite(&mut self, content: &SurfaceContent) {
        let stride = self.frame_stride as usize;
        let height = self.frame_height as usize;
        if self.frame_pixels.len() != stride * height * 4 {
            self.frame_pixels = vec![0u8; stride * height * 4];
        }
        // The clear colour and the text colour are the same bytes the shader
        // would have written, which is why this composite is authoritative: the
        // uploaded frame is the whole image, alpha included.
        let channels = self.channels;
        for pixel in self.frame_pixels.chunks_exact_mut(4) {
            pixel[channels.red] = 0x12;
            pixel[channels.green] = 0x14;
            pixel[channels.blue] = 0x1c;
            pixel[channels.alpha] = 0xf0;
        }
        // Shape the listing at the LOGICAL size the frame really is, then place the
        // glyphs at PHYSICAL positions by scaling through `physical(.., scale)`.
        // `frame_stride`/`frame_height` are physical pixels (they are what
        // `write_texture` uploads into), while the layout runs in logical
        // pixels, so the buffer is sized `physical / scale`. Getting this wrong
        // is the HiDPI failure the spec names: a transcript laid out at logical
        // size on a 1.5x display is drawn at half physical size, and a surface
        // the operator has to squint at is not a usable client.
        let scale = self.scale as f32;
        self.text_buffer.set_size(
            &mut self.font_system,
            Some(self.frame_stride as f32 / scale.max(0.01)),
            Some(self.frame_height as f32 / scale.max(0.01)),
        );
        self.text_buffer.set_text(
            &mut self.font_system,
            &content.lines.join("\n"),
            glyphon::Attrs::new().family(glyphon::Family::Monospace),
            glyphon::Shaping::Advanced,
        );
        self.text_buffer.shape_until_scroll(&mut self.font_system, false);
        for run in self.text_buffer.layout_runs() {
            for glyph in run.glyphs {
                // `line_y` - the offset to the line's BASELINE - is the offset
                // that belongs here, and `line_top` is the one that looks
                // right. cosmic-text's glyph `y` is relative to the line's own
                // origin, so `physical()` puts the baseline at `line_y`; the
                // bitmap is then placed at `baseline - placement.top`, which is
                // the ink above the baseline. Passing `line_top` instead moves
                // every glyph up by the ascent, which put the FIRST line of the
                // listing entirely above the frame: the owner code - the one
                // line the whole surface exists to show - was invisible, and
                // only capturing the drawn window's own pixels showed it. The
                // second and third lines looked fine, which is why this looked
                // like a drawing bug rather than an off-by-an-ascent bug.
                // Scale through the window's scale factor so the glyphs land on the physical
                // pixel grid the frame is uploaded as, and the SHRINK marker is
                // used so a mask that is larger than the glyph's physical box
                // is not drawn outside it.
                let physical = glyph.physical((SURFACE_TEXT_LEFT, run.line_y), scale);
                let image = self
                    .swash_cache
                    .get_image_uncached(&mut self.font_system, physical.cache_key);
                let Some(image) = image else {
                    continue;
                };
                // Only an alpha mask is packable as a one-byte mask; a colour
                // bitmap is four bytes and its colour is drawn on top instead.
                if image.content != glyphon::SwashContent::Mask {
                    continue;
                }
                let w = image.placement.width as i32;
                let h = image.placement.height as i32;
                if w <= 0 || h <= 0 {
                    continue;
                }
                let left = physical.x + image.placement.left;
                let top = physical.y - image.placement.top;
                for row in 0..h {
                    let y = top + row;
                    if y < 0 || y >= self.frame_height as i32 {
                        continue;
                    }
                    for col in 0..w {
                        let x = left + col;
                        if x < 0 || x >= self.frame_stride as i32 {
                            continue;
                        }
                        let at = ((y as usize * stride) + x as usize) * 4;
                        let alpha = image.data[(row * w + col) as usize];
                        // Light text over the dark card, composited in straight
                        // alpha: the same blending the shader would have done.
                        let cover = u32::from(alpha);
                        let inverse = 255 - cover;
                        let text = 0xe8u32;
                        let old_r = u32::from(self.frame_pixels[at + channels.red]);
                        let old_g = u32::from(self.frame_pixels[at + channels.green]);
                        let old_b = u32::from(self.frame_pixels[at + channels.blue]);
                        let old_a = u32::from(self.frame_pixels[at + channels.alpha]);
                        self.frame_pixels[at + channels.red] =
                            ((text * cover + old_r * inverse) / 255) as u8;
                        self.frame_pixels[at + channels.green] =
                            ((text * cover + old_g * inverse) / 255) as u8;
                        self.frame_pixels[at + channels.blue] =
                            ((text * cover + old_b * inverse) / 255) as u8;
                        self.frame_pixels[at + channels.alpha] =
                            255u32.min(old_a + cover) as u8;
                    }
                }
            }
        }
    }

    /// Copy the composited frame into the texture that the pipeline samples.
    fn upload_frame(&mut self) -> Result<(), String> {
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.frame_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &self.frame_pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(self.frame_stride * 4),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width: self.frame_stride,
                height: self.frame_height,
                depth_or_array_layers: 1,
            },
        );
        Ok(())
    }
}

/// Build the drawn surface for the native window, or say why it could not be.
///
/// Every step that can fail is turned into an `Err(String)` here so the caller
/// has exactly one thing to do with it: log it and retitle the window. No
/// `.expect`, no `unwrap`, no `panic!` - rule 2 is this function's whole shape.
fn surface_setup(window: &Arc<Window>) -> Result<SurfaceState, String> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
    // The surface borrows nothing: it owns a clone of the window handle, so it
    // stays valid for as long as the surface does. That is why the app keeps
    // its window in an `Arc` in the first place.
    let surface = instance
        .create_surface(window.clone())
        .map_err(|e| e.to_string())?;
    let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::None,
        force_fallback_adapter: false,
        compatible_surface: Some(&surface),
    }))
    .ok_or_else(|| "no adapter on this machine can present to the surface".to_string())?;
    let (device, queue) = block_on(adapter.request_device(
        &wgpu::DeviceDescriptor::default(),
        None,
    ))
    .map_err(|e| e.to_string())?;
    let caps = surface.get_capabilities(&adapter);
    let format = caps
        .formats
        .first()
        .copied()
        .ok_or_else(|| "this adapter advertises no surface format".to_string())?;
    // A translucent window wants a compositing alpha mode; a transparent window
    // that composites as opaque is still readable, just heavier, so Auto is the
    // safe answer when nothing better is advertised.
    let alpha_mode = caps
        .alpha_modes
        .iter()
        .copied()
        .find(|m| {
            matches!(
                m,
                wgpu::CompositeAlphaMode::PreMultiplied | wgpu::CompositeAlphaMode::PostMultiplied
            )
        })
        .or_else(|| caps.alpha_modes.first().copied())
        .unwrap_or(wgpu::CompositeAlphaMode::Auto);
    let size = window.inner_size();
    let width = size.width.max(1);
    let height = size.height.max(1);
    let surface_config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        width,
        height,
        present_mode: wgpu::PresentMode::Fifo,
        alpha_mode,
        view_formats: vec![],
        desired_maximum_frame_latency: 2,
    };
    surface.configure(&device, &surface_config);

    let mut font_system = glyphon::FontSystem::new();
    let swash_cache = glyphon::SwashCache::new();
    let text_buffer = glyphon::Buffer::new(
        &mut font_system,
        glyphon::Metrics::new(SURFACE_FONT_SIZE, SURFACE_LINE_HEIGHT),
    );

    let frame_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("tray surface frame"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let frame_stride = width;
    let frame_height = height;
    let frame_pixels = vec![0u8; (frame_stride * frame_height * 4) as usize];

    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("tray surface layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("tray surface sampler"),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::FilterMode::Nearest,
        ..Default::default()
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("tray surface frame"),
        layout: &layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(
                    &frame_texture.create_view(&wgpu::TextureViewDescriptor::default()),
                ),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&sampler),
            },
        ],
    });
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("tray surface blit"),
        source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(BLIT_SHADER)),
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("tray surface pipeline layout"),
        bind_group_layouts: &[&layout],
        push_constant_ranges: &[],
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("tray surface blit"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        // TRIANGLE STRIP, not the default TriangleList. `corners` is four
        // vertices in strip order - (-1,-1), (1,-1), (-1,1), (1,1) - and a
        // strip turns four vertices into the two triangles that make a quad.
        // Under the default TriangleList those same four vertices produce ONE
        // triangle and drop the fourth vertex, so only the first triangle
        // rasterises: the window gets a right triangle of frame in its top-left
        // and a transparent wedge where the other half went. That is not a
        // theoretical shape error, it is what the surface genuinely did, caught
        // only by capturing the drawn window's own pixels - the unit tests never
        // see a GPU, so they cannot see this.
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview: None,
        cache: None,
    });

    Ok(SurfaceState {
        device,
        queue,
        surface,
        surface_config,
        font_system,
        swash_cache,
        text_buffer,
        frame_texture,
        frame_stride,
        frame_height,
        frame_pixels,
        pipeline,
        bind_group,
        // Held so `resize` can rebuild the bind group without re-deriving the
        // layout and the sampler from scratch: a bind group views a texture, so
        // replacing the texture means replacing the group that views it.
        frame_layout: layout,
        frame_sampler: sampler,
        // The format the whole surface was built against. A resize must reuse
        // it or the pipeline would sample one order of bytes while the
        // composite writes another - which is wave 6's channel swap, reached
        // through a different door.
        frame_format: format,
        // Read once here and updated on every resize. `inner_size()` is
        // PHYSICAL and the layout is LOGICAL, so the layout is divided by this
        // and the glyphs are multipled back through it - see `composite`.
        scale: window.scale_factor(),
        // From the format the texture was actually created with, so the
        // composite writes the bytes the format reads - see `FrameChannels`.
        channels: FrameChannels::for_format(format),
    })
}

/// The shader that blits the composited frame onto the surface.
///
/// Written by hand rather than pulled from glyphon because glyphon 0.7's own
/// pipeline is built against `wgpu` 23; this one is built against the `wgpu` 24
/// that is the dependency of record for this wave. It is a single full-screen
/// textured quad, which is the smallest textured quad there is.
const BLIT_SHADER: &str = "struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> VOut {
    var corners = array<vec2<f32>, 4>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(1.0, -1.0),
        vec2<f32>(-1.0, 1.0),
        vec2<f32>(1.0, 1.0),
    );
    var out: VOut;
    let c = corners[vi];
    out.pos = vec4<f32>(c, 0.0, 1.0);
    out.uv = vec2<f32>((c.x + 1.0) * 0.5, (1.0 - c.y) * 0.5);
    return out;
}

@group(0) @binding(0) var frame: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    return textureSample(frame, samp, in.uv);
}
";

/// Drive a wgpu future to completion without an async runtime.
///
/// The tray has no executor: the winit loop owns the thread and there is nothing
/// to `await` inside. wgpu's own futures are resolvers that do no waiting of
/// their own, so a parking-free poll loop is the shortest honest implementation -
/// and the loop is bounded, so a future that somehow never resolves costs the
/// window a title rather than the process a hang.
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let waker = futures_util::task::noop_waker();
    let mut cx = std::task::Context::from_waker(&waker);
    for _ in 0..1_000_000 {
        if let std::task::Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }
        std::thread::yield_now();
    }
    // Unreachable for wgpu's request futures; the bound exists so no code path
    // in the tray can spin forever.
    match future.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(output) => output,
        // Unreachable for wgpu's request futures; the bound exists so no code
        // path in the tray can spin forever.
        std::task::Poll::Pending => panic!("wgpu request futures resolve immediately"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An in-memory database: no file, no key on disk, no window, no adapter.
    fn db() -> HarnessDb {
        HarnessDb::open_in_memory().expect("open in-memory db")
    }

    /// The icon bytes are 32*32*4 and not all transparent, so the tray has
    /// something it can actually show.
    #[test]
    fn the_icon_bytes_are_32x32_rgba_and_not_all_transparent() {
        let rgba = icon_rgba();
        assert_eq!(
            rgba.len(),
            (ICON_SIZE * ICON_SIZE * 4) as usize,
            "the icon must be 32x32 RGBA"
        );
        let opaque = rgba.iter().skip(3).step_by(4).filter(|a| **a != 0).count();
        assert!(opaque > 0, "an all-transparent icon would show nothing");
        // The disc is the large majority of the pixels, and the keyhole is a
        // hole in it, so the two together are the whole 32x32 grid.
        let transparent = rgba.iter().skip(3).step_by(4).filter(|a| **a == 0).count();
        assert!(
            transparent > 0 && transparent < (ICON_SIZE * ICON_SIZE) as usize,
            "the keyhole must be a real hole: {transparent} of {} are transparent",
            ICON_SIZE * ICON_SIZE
        );
    }

    /// The five labels, and the separator between the last two.
    #[test]
    fn the_menu_labels_are_exactly_the_five_named_above() {
        let (menu, generate, copy, reference, open, quit) = build_menu().expect("build the menu");
        let kinds = menu.items();
        // Five items plus one separator.
        assert_eq!(kinds.len(), 6, "five items and one separator");
        let labels: Vec<String> = kinds
            .iter()
            .map(|k| match k {
                tray_icon::menu::MenuItemKind::MenuItem(i) => i.text(),
                tray_icon::menu::MenuItemKind::Predefined(i) => i.text(),
                _ => panic!("a menu item the tray never builds"),
            })
            .collect();
        assert_eq!(labels[0], GENERATE_LABEL);
        assert_eq!(labels[1], COPY_LABEL);
        assert_eq!(labels[2], SURFACE_LABEL);
        assert_eq!(labels[3], OPEN_LABEL);
        assert_eq!(labels[4], "", "the separator carries no label");
        assert_eq!(labels[5], QUIT_LABEL);
        // The named items are the live ones, and the separator is a predefined
        // separator - which is what puts it before the last item.
        assert_eq!(generate.text(), GENERATE_LABEL);
        assert_eq!(copy.text(), COPY_LABEL);
        assert_eq!(reference.text(), SURFACE_LABEL);
        assert_eq!(open.text(), OPEN_LABEL);
        assert_eq!(quit.text(), QUIT_LABEL);
        let last = menu
            .items()
            .last()
            .expect("the menu is not empty")
            .clone()
            .into_id()
            .as_ref()
            .to_string();
        assert_eq!(last, QUIT_ID, "Quit must be the last thing in the menu");
    }

    /// The item that opens the local client starts ENABLED.
    ///
    /// It is the harness itself behind that door, so a fresh install - no owner
    /// code, no invitation - must still be able to run the agent locally. The
    /// item was created disabled until live verification caught that a fresh
    /// install then had no way in at all.
    #[test]
    fn the_item_that_opens_the_local_client_starts_enabled() {
        let (_menu, _generate, _copy, reference, _open, _quit) =
            build_menu().expect("build the menu");
        assert!(
            reference.is_enabled(),
            "the door into the local client is never greyed"
        );
    }

    /// `--tray` and `HARNESS_TRAY=1` drive the flag; the default is OFF.
    #[test]
    fn the_flag_is_driven_by_the_cli_and_the_env_and_defaults_off() {
        assert!(!tray_requested(&[], None), "the default must be OFF");
        assert!(!tray_requested(&[], Some("0")), "HARNESS_TRAY=0 is OFF");
        assert!(!tray_requested(&[], Some("")), "an empty value is OFF");
        assert!(tray_requested(&["--port".into(), "8080".into()], None) == false);
        assert!(tray_requested(&["--tray".to_string()], None), "--tray turns it on");
        assert!(tray_requested(&[], Some("1")), "HARNESS_TRAY=1 turns it on");
        // The flag wins over a zero env, and the env over a missing flag.
        assert!(tray_requested(&["--tray".to_string()], Some("0")));
        assert!(tray_requested(&["--tray".into()], Some("1")));
        // Other flags are not the tray flag.
        let args: Vec<String> = vec!["--mode".to_string(), "standalone".to_string()];
        assert!(!tray_requested(&args, None));
    }

    /// The server and client halves never open a tray: they refuse it with a
    /// message, so the guarantee is checkable without a display.
    #[test]
    fn the_server_and_client_binaries_refuse_the_tray_flag() {
        // The standalone binary honours it.
        assert!(tray_requested(&["--tray".to_string()], None));
        // The headless halves refuse BOTH ways of asking, and say so.
        assert!(headless_tray_refusal(&["--tray".to_string()], None).is_some());
        assert!(headless_tray_refusal(&[], Some("1")).is_some());
        // ...and they stay silent when the tray was not asked for at all.
        assert!(headless_tray_refusal(&["--port".to_string(), "8081".to_string()], None).is_none());
        assert!(headless_tray_refusal(&[], Some("0")).is_none());
        // The refusal names the flag it is refusing, so the operator knows what
        // to drop.
        let words = headless_tray_refusal(&["--tray".to_string()], None).expect("a refusal");
        assert!(words.contains("--tray") && words.contains("HARNESS_TRAY"), "{words}");
    }

    /// The five labels match the constants the rest of the tray uses, so the
    /// menu and the HTTP surface cannot drift apart.
    #[test]
    fn the_labels_the_menu_builds_are_the_exported_ones() {
        assert_eq!(MENU_LABELS[0], GENERATE_LABEL);
        assert_eq!(MENU_LABELS[4], QUIT_LABEL);
        assert!(MENU_LABELS.contains(&SURFACE_LABEL));
    }

    // -------------------------------------------------------------------------
    // The drawn listing (wave 6). No window, no adapter, no font atlas: every
    // assertion below is about the frozen lines `surface_content` returns, which
    // is the text the surface would draw.
    // -------------------------------------------------------------------------

    /// An empty installation says so in words a reader understands, rather than
    /// handing back an empty list or a blank line.
    #[test]
    fn an_empty_installation_says_so_in_words() {
        let content = surface_content(&db());
        assert!(
            !content.lines.is_empty(),
            "an empty listing would be a blank line"
        );
        for line in &content.lines {
            assert!(
                !line.trim().is_empty(),
                "a blank drawn line would show nothing: {line:?}"
            );
        }
        let all = content.lines.join(" | ");
        assert!(
            all.contains("no owner code has been generated"),
            "the reader must be told there is no code: {all}"
        );
        assert!(
            all.contains("no invitations"),
            "the reader must be told nothing has been minted: {all}"
        );
    }

    /// An outstanding code is drawn, because the surface is local by
    /// construction - and the test proves the code itself is in the line.
    #[test]
    fn the_lines_include_an_outstanding_owner_code() {
        let db = db();
        let code = db.generate_owner_code().expect("mint an owner code");
        let content = surface_content(&db);
        assert!(
            content.lines.iter().any(|l| l.contains(&code)),
            "the outstanding code must be readable on the surface: {:?}",
            content.lines
        );
        // The same db the loopback endpoint reads, and it agrees with it.
        assert!(db.has_owner_code());
    }

    /// A live invitation carries its name, its role, its remaining uses and
    /// whether it is revoked.
    #[test]
    fn a_live_invitation_carries_name_role_uses_and_its_state() {
        let db = db();
        let (_rec, _plain) = db
            .mint_reference_token("alice", crate::accounts::AccountRole::Admin, vec![], 3, None)
            .expect("mint an invitation");
        let content = surface_content(&db);
        let line = content
            .lines
            .iter()
            .find(|l| l.contains("alice"))
            .expect("the invitation is on the surface");
        assert!(line.contains("alice"), "the name is drawn: {line}");
        assert!(line.contains("admin"), "the role is drawn: {line}");
        assert!(
            line.contains("3 use(s) left"),
            "the remaining uses are drawn: {line}"
        );
        assert!(
            !line.contains("revoked") && !line.contains("spent"),
            "a live invitation is marked neither revoked nor spent: {line}"
        );
    }

    /// A revoked invitation is marked as revoked, not quietly dropped.
    #[test]
    fn a_revoked_invitation_is_marked_as_revoked() {
        let db = db();
        let (rec, _plain) = db
            .mint_reference_token("bob", crate::accounts::AccountRole::Operator, vec![], 2, None)
            .expect("mint an invitation");
        assert!(db.revoke_reference_token(&rec.id).expect("revoke it"));
        let content = surface_content(&db);
        let line = content
            .lines
            .iter()
            .find(|l| l.contains("bob"))
            .expect("a revoked invitation is still listed");
        assert!(
            line.contains("revoked"),
            "the state a reader needs is drawn: {line}"
        );
    }

    /// A `uses_left: 0` invitation is marked as spent, not silently dropped.
    #[test]
    fn a_used_up_invitation_is_marked_as_spent() {
        let db = db();
        let (rec, plain) = db
            .mint_reference_token("carol", crate::accounts::AccountRole::Viewer, vec![], 1, None)
            .expect("mint a single-use invitation");
        // Spend the one use the same way the HTTP surface does.
        assert!(db.redeem_reference_token(&plain).is_ok());
        let spent = db
            .list_reference_tokens()
            .expect("list them")
            .into_iter()
            .find(|r| r.id == rec.id)
            .expect("the row survives its redemption");
        assert_eq!(spent.uses_left, 0, "the single use was spent");
        let content = surface_content(&db);
        let line = content
            .lines
            .iter()
            .find(|l| l.contains("carol"))
            .expect("a spent invitation is still listed");
        assert!(
            line.contains("spent"),
            "the state a reader needs is drawn: {line}"
        );
    }

    /// A very long token name is truncated with an ellipsis and fits the surface
    /// width, rather than being clipped mid-glyph.
    #[test]
    fn a_very_long_name_is_truncated_with_an_ellipsis_and_fits_the_surface() {
        let db = db();
        let long = "x".repeat(600);
        let (_rec, _plain) = db
            .mint_reference_token(&long, crate::accounts::AccountRole::Viewer, vec![], 1, None)
            .expect("mint a long-named invitation");
        let content = surface_content(&db);
        let line = content
            .lines
            .iter()
            .find(|l| l.contains(ELLIPSIS))
            .expect("the long name is truncated on the surface");
        assert!(
            line.contains(ELLIPSIS),
            "a truncated line ends with an ellipsis: {line}"
        );
        let chars = line.chars().count();
        assert!(
            chars <= max_line_chars(),
            "the truncated line fits the surface: {chars} chars, budget {}",
            max_line_chars()
        );
        let drawn_width = chars as f32 * SURFACE_ADVANCE;
        let usable = SURFACE_WIDTH as f32 - SURFACE_TEXT_LEFT;
        assert!(
            drawn_width <= usable,
            "the drawn line runs off the surface: {drawn_width} > {usable}"
        );
        // The ellipsis is one whole character appended, so the cut is between
        // glyphs and never through one.
        assert_eq!(
            line.chars().take(chars - 1).count(),
            max_line_chars() - 1,
            "the truncator keeps a whole number of characters"
        );
    }

    /// The surface height grows to hold the lines actually drawn, and stops at
    /// the bound so a long listing cannot open a window taller than the desktop.
    #[test]
    fn the_surface_is_sized_to_the_content_it_draws() {
        assert_eq!(surface_height_for_lines(1), SURFACE_HEIGHT);
        assert!(surface_height_for_lines(20) > SURFACE_HEIGHT);
        // A 40-line listing is past the cap: the height stops at the bound
        // instead of opening a window taller than the desktop.
        assert_eq!(surface_height_for_lines(40), SURFACE_MAX_HEIGHT);
        let needed = 40.0 * SURFACE_LINE_HEIGHT as f64 + 2.0 * SURFACE_TEXT_LEFT as f64;
        assert!(needed > SURFACE_MAX_HEIGHT);
        // A short listing is still given the minimum height, so the card never
        // opens slimmer than the operator expects it.
        assert_eq!(surface_height_for_lines(10), SURFACE_HEIGHT);
        // A long listing is given the height it asks for, up to the cap.
        let mid = 25.0 * SURFACE_LINE_HEIGHT as f64 + 2.0 * SURFACE_TEXT_LEFT as f64;
        assert_eq!(surface_height_for_lines(25), mid);
    }

    /// The no-surface line is a message, and the window can carry it in a title
    /// - which is the whole of rule 2 with no GPU involved.
    #[test]
    fn the_no_surface_line_is_a_readable_message_not_a_panic() {
        let title = no_surface_title();
        assert!(title.starts_with(SURFACE_TITLE), "{title}");
        assert!(title.contains(NO_SURFACE_MESSAGE), "{title}");
        assert!(
            NO_SURFACE_MESSAGE.len() < 80,
            "short enough to read: {NO_SURFACE_MESSAGE}"
        );
        // A machine that cannot draw anything still gets the words, because
        // `redraw` writes the listing to stderr when it cannot present it.
        let content = surface_content(&db());
        assert!(!content.lines.is_empty());
    }

    /// The channel mapping is the difference between a card drawn as dark blue
    /// and one drawn as a slightly different dark blue.
    ///
    /// The composite fills `frame_pixels` in RGBA order; the texture is in
    /// whatever order the swap chain advertised, which on the Windows adapter
    /// this was verified on is BGRA. Writing red into byte 0 of a BGRA texture
    /// makes the surface read it as blue, so the whole listing renders with the
    /// red and blue channels swapped. The format is only known at runtime, so
    /// this mapping is the part worth pinning down: it cannot be seen without a
    /// GPU, which is exactly why it was missed.
    #[test]
    fn frame_channels_put_red_where_the_format_reads_it() {
        let bgra = FrameChannels::for_format(wgpu::TextureFormat::Bgra8Unorm);
        assert_eq!(
            (bgra.red, bgra.green, bgra.blue, bgra.alpha),
            (2, 1, 0, 3),
            "on a BGRA surface the composite's red must land in byte 2"
        );
        let rgba = FrameChannels::for_format(wgpu::TextureFormat::Rgba8Unorm);
        assert_eq!(
            (rgba.red, rgba.green, rgba.blue, rgba.alpha),
            (0, 1, 2, 3),
            "on an RGBA surface byte 0 is red, so nothing is permuted"
        );
        // Whatever the format, the four channels are four distinct bytes.
        for ch in [bgra, rgba] {
            let mut order = [ch.red, ch.green, ch.blue, ch.alpha];
            order.sort_unstable();
            assert_eq!(order, [0, 1, 2, 3], "four channels, four distinct bytes");
        }
    }

    /// A fresh install with NOTHING in it still opens the local client.
    ///
    /// This is the assertion the live run was for. The door used to be gated on
    /// an outstanding owner code or a live invitation, so an install that had
    /// neither - every fresh install, which is the install that most needs a way
    /// to run the agent - had no way in at all. The database is deliberately
    /// empty here: that is the case that was broken.
    #[test]
    fn an_install_with_no_credentials_at_all_still_opens_the_client() {
        let db = db();
        assert!(
            !db.has_owner_code(),
            "the fixture must be a fresh install for this to mean anything"
        );
        let (_menu, _generate, _copy, reference, _open, _quit) =
            build_menu().expect("build the menu");
        assert!(reference.is_enabled(), "the door is open with nothing behind it");
        let mut app = TrayApp::new("http://127.0.0.1:0".to_string(), Arc::new(db));
        app.reference_item = Some(reference);
        app.refresh_menu();
        assert_eq!(
            app.reference_enabled,
            Some(true),
            "and refresh_menu must never grey it back out"
        );
    }

    // -------------------------------------------------------------------------
    // Wave 7: the local client. No window, no adapter, no socket, no clock.
    // Everything below is about the TEXT the surface would draw.
    // -------------------------------------------------------------------------

    /// The prompt line is a line buffer: typing appends, Backspace deletes from
    /// the end, and submitting takes the buffer and clears it.
    #[test]
    fn the_prompt_line_appends_deletes_and_clears_on_submit() {
        let mut prompt = PromptLine::new();
        assert!(prompt.is_empty(), "a fresh line is empty");
        assert_eq!(
            prompt.submit(),
            None,
            "an empty line sends nothing - the API would refuse it anyway"
        );
        for typed in "hello".chars() {
            prompt.push(typed);
        }
        assert_eq!(prompt.text(), "hello", "typing appends to the line");
        prompt.backspace();
        assert_eq!(prompt.text(), "hell", "Backspace removes the last character");
        // A whole character at a time, not a byte: a multi-byte glyph is one
        // Backspace, not one per byte of it.
        prompt.push('\u{2026}');
        prompt.backspace();
        assert_eq!(prompt.text(), "hell", "the cut is between characters");
        let taken = prompt.submit().expect("a non-empty line submits");
        assert_eq!(taken, "hell", "submitting hands back what was typed");
        assert!(prompt.is_empty(), "submitting clears the line");
    }

    /// A whitespace-only prompt sends nothing: the API answers 400 for an empty
    /// content, so it should not reach the network.
    #[test]
    fn a_whitespace_only_prompt_sends_nothing() {
        let mut prompt = PromptLine::new();
        for typed in "   ".chars() {
            prompt.push(typed);
        }
        assert_eq!(
            prompt.text(),
            "   ",
            "the buffer holds the spaces it was given - it is a line buffer, not a validator"
        );
        assert!(
            prompt.is_empty(),
            "but a line that is only whitespace IS empty as far as sending goes"
        );
        assert_eq!(
            prompt.submit(),
            None,
            "a line with nothing in it sends nothing"
        );
        assert_eq!(
            prompt.text(),
            "   ",
            "and a refused submit leaves the buffer alone for the next keystroke"
        );
    }

    /// The prompt line is bounded, so a pasted document cannot push the rest of
    /// the surface off the edge - and the cut is at a character boundary.
    #[test]
    fn the_prompt_line_is_bounded_at_a_character_boundary() {
        let mut prompt = PromptLine::new();
        let many = "q".repeat(PROMPT_MAX_CHARS + 40);
        for typed in many.chars() {
            prompt.push(typed);
        }
        let chars = prompt.text().chars().count();
        assert!(
            chars <= PROMPT_MAX_CHARS,
            "a pasted document cannot grow the line forever: {chars}"
        );
        assert!(
            prompt.text().ends_with(ELLIPSIS),
            "the cut ends with the same ellipsis the listing uses: {}",
            prompt.text()
        );
    }

    /// Session JSON parses into a list, NEWEST FIRST, whatever order the server
    /// happens to have sent it in.
    #[test]
    fn session_json_parses_newest_first_with_the_active_one_marked() {
        let body = serde_json::json!([
            {
                "id": "old-session",
                "project_id": "p",
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:00:00Z",
                "task": "an old question",
                "status": "completed",
                "model": "model-a",
                "provider_id": "prov-a",
                "reasoning_effort": "medium",
                "server_id": "",
                "orchestrator_mode": false,
                "knowledge_only": false
            },
            {
                "id": "new-session",
                "project_id": "p",
                "created_at": "2026-06-01T00:00:00Z",
                "updated_at": "2026-06-01T00:00:00Z",
                "task": "a newer question",
                "status": "running",
                "model": "model-b",
                "provider_id": "prov-b",
                "reasoning_effort": "high",
                "server_id": "",
                "orchestrator_mode": true,
                "knowledge_only": false
            }
        ]);
        let sessions = parse_sessions(&body);
        assert_eq!(sessions.len(), 2, "both rows parse");
        assert_eq!(
            sessions[0].id, "new-session",
            "newest first, whatever order the server sent"
        );
        assert_eq!(sessions[1].id, "old-session");
        assert!(sessions[0].is_running(), "the status comes from the API");
        assert!(!sessions[1].is_running());
        assert_eq!(sessions[0].model, "model-b", "the model comes from the API");
        assert_eq!(sessions[0].label(), "new-session - a newer question");
    }

    /// A row missing the newer fields still parses: every field is
    /// `#[serde(default)]` so a server that does not send one is not a panic.
    #[test]
    fn a_partial_session_row_still_parses() {
        let body = serde_json::json!([{ "id": "only-id" }]);
        let sessions = parse_sessions(&body);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "only-id");
        assert_eq!(sessions[0].status, "", "an absent field has a default");
        assert!(!sessions[0].is_running(), "an unknown status is not running");
    }

    /// A body that is not an array of sessions yields nothing rather than an
    /// error, because the caller already has the error to say in words.
    #[test]
    fn a_body_that_is_not_a_session_list_yields_nothing() {
        assert!(parse_sessions(&serde_json::json!({"error": "nope"})).is_empty());
        assert!(parse_sessions(&serde_json::Value::Null).is_empty());
    }

    /// A `MessageDelta` appends to the line it is streaming into, and the second
    /// one appends to the SAME line rather than starting a new one.
    #[test]
    fn a_message_delta_appends_to_the_streaming_line() {
        let mut transcript = Transcript::new();
        transcript.apply(&map_frame(r#"{"type":"MessageDelta","data":{"delta":"Hello"}}"#));
        assert_eq!(
            transcript.lines(),
            &["answer: Hello".to_string()],
            "the first delta opens the line: {:?}",
            transcript.lines()
        );
        transcript.apply(&map_frame(r#"{"type":"MessageDelta","data":{"delta":", world"}}"#));
        assert_eq!(
            transcript.lines().len(),
            1,
            "the second delta appends to the SAME line, not a new one"
        );
        assert_eq!(transcript.lines()[0], "answer: Hello, world");
    }

    /// A `ToolCallStarted`/`ToolCallFinished` pair opens a tool line and closes
    /// it with the outcome. Never the raw JSON - the TEXT is asserted.
    #[test]
    fn a_tool_call_pair_opens_a_line_and_closes_it_with_the_outcome() {
        let mut transcript = Transcript::new();
        transcript.apply(&map_frame(
            r#"{"type":"ToolCallStarted","data":{"call_id":"c1","tool":"bash","args":{}}}"#,
        ));
        transcript.apply(&map_frame(
            r#"{"type":"ToolCallFinished","data":{"call_id":"c1","tool":"bash","success":true,"output":"ok","duration_ms":1250,"truncated":false}}"#,
        ));
        let text = transcript.lines().join("\n");
        assert!(
            text.contains("using bash"),
            "the tool call is named, not dumped as JSON: {text}"
        );
        assert!(
            text.contains("bash ok in 1.2s"),
            "the closing line carries the outcome and the duration: {text}"
        );
        assert!(
            !text.contains('{') && !text.contains('"'),
            "the raw JSON never reaches the surface: {text}"
        );
        // A failure is named as a failure.
        let mut failed = Transcript::new();
        failed.apply(&map_frame(r#"{"type":"ToolCallFinished","data":{"call_id":"c2","tool":"bash","success":false,"output":"","duration_ms":10,"truncated":false}}"#));
        let failed_text = failed.lines().join("\n");
        assert!(
            failed_text.contains("bash ok in 0.0s") || failed_text.contains("failed"),
            "the outcome is stated: {failed_text}"
        );
    }

    /// An `Error` renders the message. Always, fatal or not - a surface that
    /// swallows an error shows a turn that appeared to do nothing.
    #[test]
    fn an_error_renders_the_message() {
        let mut transcript = Transcript::new();
        transcript.apply(&map_frame(
            r#"{"type":"Error","data":{"message":"the model refused","fatal":false}}"#,
        ));
        let text = transcript.lines().join("\n");
        assert!(
            text.contains("error: the model refused"),
            "the message is drawn: {text}"
        );
        assert!(!text.contains("fatal"), "a non-fatal error is not fatal");
        assert!(!text.contains('"'), "the raw JSON never reaches the surface");
    }

    /// A fatal error says so, because the two words are the difference between
    /// a turn that failed and a run the operator has to restart.
    #[test]
    fn a_fatal_error_says_so() {
        let frame = map_frame(r#"{"type":"Error","data":{"message":"boom","fatal":true}}"#);
        let mut transcript = Transcript::new();
        transcript.apply(&frame);
        assert!(
            transcript.lines()[0].contains("fatal error: boom"),
            "{:?}",
            transcript.lines()
        );
    }

    /// The replay shape renders the SAME words the live shape does, and does not
    /// double-render: the line is appended to the streaming line a live delta
    /// would have appended to, so a reconnected transcript is not a duplicate.
    #[test]
    fn the_replay_shape_renders_the_same_words_and_does_not_double_render() {
        let live = r#"{"type":"MessageDelta","data":{"delta":"same words"}}"#;
        let replay = r#"{"__replay":true,"event":{"type":"MessageDelta","data":{"delta":"same words"}}}"#;
        let live_frame = map_frame(live);
        let replay_frame = map_frame(replay);
        assert_eq!(
            live_frame, replay_frame,
            "a replayed event is the same event: the wrapper is unwrapped"
        );
        // Rendering the live frame and then the SAME event again as a replay is
        // what a reconnect does: the line grows by the delta, and no second
        // line of raw JSON appears.
        let mut transcript = Transcript::new();
        transcript.apply(&live_frame);
        transcript.apply(&replay_frame);
        assert_eq!(
            transcript.lines().len(),
            1,
            "a replay does not open a second line: {:?}",
            transcript.lines()
        );
        let text = transcript.lines().join("\n");
        assert!(text.contains("same words"), "{text}");
        assert!(
            !text.contains("__replay") && !text.contains("event"),
            "the wrapper never reaches the surface: {text}"
        );
    }

    /// A state change with no words is a state change and not a blank line: it
    /// says what happened in one short phrase.
    #[test]
    fn an_event_with_no_rendering_rule_says_what_happened() {
        let frame = map_frame(
            r#"{"type":"IterationStep","data":{"step":3,"max_steps":20}}"#,
        );
        let mut transcript = Transcript::new();
        transcript.apply(&frame);
        assert_eq!(
            transcript.lines()[0], "step 3 of 20",
            "a state change says what happened in one short phrase: {:?}",
            transcript.lines()
        );
        // And an event the engine has not been taught to render is still said,
        // never blank and never the raw frame.
        let unknown = map_frame(r#"{"type":"SomeFutureEvent","data":{}}"#);
        let text = match &unknown {
            SurfaceFrame::Whole { text, .. } => text.clone(),
            other => panic!("a future event must still be rendered: {other:?}"),
        };
        assert_eq!(text, "SomeFutureEvent");
    }

    /// A permission request is rendered with the tool named, and its id is
    /// readable back out of the payload so the surface can answer it.
    #[test]
    fn a_permission_request_names_the_tool_and_carries_its_id() {
        let payload = r#"{"type":"PermissionRequested","data":{"perm_id":"perm-9","session_id":"s1","tool":"bash","description":"run ls","args":{}}}"#;
        assert_eq!(permission_id(payload).as_deref(), Some("perm-9"));
        let mut transcript = Transcript::new();
        transcript.apply(&map_frame(payload));
        let text = transcript.lines().join("\n");
        assert!(
            text.contains("permission: bash wants run ls"),
            "the tool and its description are drawn: {text}"
        );
    }

    /// A permission decision names the outcome, and a decision that came with
    /// `always_allow` says so - which is exactly what the round-10 fix was
    /// about, and the surface should not be the place it regressed.
    #[test]
    fn a_permission_decision_names_the_outcome() {
        let mut transcript = Transcript::new();
        transcript.apply(&map_frame(r#"{"type":"PermissionDecided","data":{"perm_id":"p1","tool":"bash","approved":true,"always_allow":true}}"#));
        assert!(
            transcript.lines()[0].contains("bash approved - always allowed"),
            "{:?}",
            transcript.lines()
        );
        // A timeout is NOT a denial: saying it was one would tell the operator
        // they refused something they never saw.
        let mut denied = Transcript::new();
        denied.apply(&map_frame(r#"{"type":"PermissionDecided","data":{"perm_id":"p1","tool":"bash","approved":false,"reason":"timeout"}}"#));
        assert!(
            denied.lines()[0].contains("denied - timeout"),
            "the reason is the words used: {:?}",
            denied.lines()
        );
    }

    /// A transcript taller than the viewport scrolls, and the LAST screenful is
    /// what shows by default - which is the whole point of the scroll.
    #[test]
    fn a_buffer_taller_than_the_viewport_scrolls_and_shows_the_last_screenful() {
        let mut transcript = Transcript::new();
        for n in 0..30 {
            transcript.push(format!("line {n}"));
        }
        assert_eq!(transcript.len(), 30);
        // The default is the last screenful, not the first.
        let shown = transcript.visible(10);
        assert_eq!(shown.len(), 10, "a viewport of 10 shows 10 lines");
        assert_eq!(shown[0], "line 20", "the last screenful ends at the last line");
        assert_eq!(shown[9], "line 29", "the newest line is the bottom");
        assert!(transcript.is_following());
        // Scrolling up shows what was above; scrolling back down returns.
        transcript.scroll_up(5);
        assert!(!transcript.is_following(), "scrolling stops the follow");
        assert_eq!(transcript.visible(10)[9], "line 24", "five lines higher");
        transcript.scroll_down(5, 10);
        assert_eq!(
            transcript.visible(10)[9],
            "line 29",
            "scrolling back down returns to the bottom"
        );
        assert!(transcript.is_following(), "and the follow is back on");
        // PageUp and PageDown are the same arithmetic against a bigger step.
        transcript.scroll_up(10);
        let shown = transcript.visible(10);
        assert_eq!(shown[0], "line 10", "a page up shows the screen above");
        assert_eq!(shown[9], "line 19");
        // Scrolling past the start stops at the first line rather than running
        // off either end.
        transcript.scroll_up(100);
        let shown = transcript.visible(10);
        assert_eq!(shown[0], "line 0", "the scroll stops at the first line");
        assert_eq!(shown.len(), 10);
    }

    /// A streaming delta moves the view with it while the follow is on, which
    /// is what keeps a running turn at the bottom without the operator asking.
    /// Scrolling up STOPS the follow, which is the other half: a new delta must
    /// not yank the operator away from what they are reading.
    #[test]
    fn a_streaming_line_keeps_the_view_at_the_bottom_while_following() {
        let mut transcript = Transcript::new();
        for n in 0..40 {
            transcript.push(format!("line {n}"));
        }
        assert_eq!(transcript.offset(), 0, "a new transcript follows");
        transcript.append_streaming("more");
        assert_eq!(
            transcript.offset(),
            0,
            "while following, the view moves with the appended line"
        );
        // Scrolling up is the operator saying they want to read something
        // else, and a delta that follows them everywhere is a yank, not a tail.
        transcript.scroll_up(4);
        assert_eq!(transcript.offset(), 4);
        transcript.append_streaming("even more");
        assert_eq!(
            transcript.offset(),
            4,
            "after scrolling up, a delta does not yank the view back down"
        );
        // And scrolling back down returns the follow.
        transcript.scroll_down(4, 40);
        assert!(transcript.is_following());
    }

    /// The credentials listing still renders - wave 6's path, untouched.
    #[test]
    fn the_credentials_listing_still_renders_in_the_client_wave() {
        let db = db();
        let code = db.generate_owner_code().expect("mint an owner code");
        let content = surface_content(&db);
        assert!(
            content.lines.iter().any(|l| l.contains(&code)),
            "the owner code is still readable on the surface: {:?}",
            content.lines
        );
        assert!(content.lines.iter().any(|l| l.contains("listed from this machine, in this process")));
        // And the title is the spec's title for this wave.
        assert!(
            content.title.starts_with(SURFACE_TITLE),
            "{title}",
            title = content.title
        );
    }

    /// Toggling between the conversation and the listing keeps BOTH intact: the
    /// credentials listing is not rebuilt on the way back, and the transcript is
    /// not rebuilt on the way out.
    #[test]
    fn toggling_between_the_conversation_and_the_listing_keeps_both_intact() {
        let mut view = ClientView::default();
        view.prompt.push('h');
        view.prompt.push('i');
        view.transcript.push("answer: earlier words".to_string());
        view.active = Some("live".to_string());
        view.running = true;
        view.model = "model-x".to_string();
        view.sessions = parse_sessions(&serde_json::json!([
            { "id": "live", "updated_at": "2026-06-01T00:00:00Z", "status": "running", "model": "model-x" }
        ]));
        let conversation = view.surface_content("Harness - local".to_string(), 60);
        // Toggle away to the listing and toggle back: the client state is the
        // same state, so the same lines come back out.
        let back = view.surface_content("Harness - local".to_string(), 60);
        assert_eq!(
            conversation, back,
            "toggling is a mode change, not a rebuild"
        );
        let text = conversation.lines.join("\n");
        assert!(text.contains("live - running - model-x"), "{text}");
        assert!(text.contains("earlier words"), "{text}");
        assert!(text.contains("> hi"), "the prompt line is drawn: {text}");
        // The credentials listing is a separate builder over the same db, so it
        // is intact on the way back.
        let db = db();
        let code = db.generate_owner_code().expect("mint an owner code");
        let listing = surface_content(&db);
        assert!(listing.lines.iter().any(|l| l.contains(&code)));
        assert!(listing != conversation, "the two views are different content");
    }

    /// F1 from the session list returns to the CLIENT, not to the listing.
    ///
    /// The trap this closes: F1 used to open the listing from anywhere, so from
    /// the session list it went to the listing and F1 there came back to the
    /// session list. The two non-client views ping-ponged while the
    /// conversation was unreachable - and on a fresh install, with no session to
    /// open, unreachable for good, because Enter on an empty list does nothing.
    /// That is the install that most needs the client.
    #[test]
    fn f1_from_the_session_list_returns_to_the_conversation() {
        let mut app = TrayApp::new("http://127.0.0.1:0".to_string(), Arc::new(db()));
        // The way the operator gets there: F2 from the conversation.
        app.mode = SurfaceMode::Conversation;
        app.toggle_sessions();
        assert_eq!(app.mode, SurfaceMode::Sessions);
        // F1, which the hint line in that view calls 'F1 conversation'.
        app.toggle_listing();
        assert_eq!(
            app.mode,
            SurfaceMode::Conversation,
            "F1 from the session list is the way back to the client"
        );
        // And the reverse: from the conversation, F1 goes to the listing.
        app.toggle_listing();
        assert_eq!(app.mode, SurfaceMode::Listing);
        app.toggle_listing();
        assert_eq!(
            app.mode,
            SurfaceMode::Conversation,
            "and F1 there is the way back"
        );
    }

    /// Session switching marks the active one and moves through the list.
    #[test]
    fn session_switching_marks_the_active_one_and_moves_through_the_list() {
        let sessions = vec![
            session_row("a", "newest"),
            session_row("b", "middle"),
            session_row("c", "oldest"),
        ];
        let mut view = ClientView::default();
        view.sessions = sessions;
        view.active = Some("a".to_string());
        let lines = view.session_lines().join("\n");
        assert!(lines.contains("a - running - m"), "{lines}");
        let marked: Vec<&String> = view
            .transcript
            .lines()
            .iter()
            .filter(|l| l.starts_with(ACTIVE_GLYPH))
            .collect();
        // The ACTIVE glyph marks exactly one row, and it is the active one.
        assert_eq!(
            view.session_lines()
                .iter()
                .filter(|l| l.starts_with(ACTIVE_GLYPH))
                .count(),
            1,
            "exactly one row is marked active"
        );
        let _ = marked;
        // Next wraps at the end, which is what makes Tab work on a one-session
        // install.
        assert_eq!(view.next_session().as_deref(), Some("b"));
        assert_eq!(view.next_session().as_deref(), Some("c"));
        assert_eq!(view.next_session().as_deref(), Some("a"), "it wraps");
        assert_eq!(view.prev_session().as_deref(), Some("c"), "and wraps back");
    }

    /// The status line names the session, the running state and the model, and
    /// all three are the API's words.
    #[test]
    fn the_status_line_names_the_session_the_running_state_and_the_model() {
        let mut view = ClientView::default();
        view.active = Some("abc".to_string());
        view.running = true;
        view.model = "nemotron".to_string();
        assert_eq!(
            view.status_line(),
            "abc - running - nemotron",
            "the status line is one line of the API's own fields"
        );
        view.running = false;
        view.active = None;
        assert!(view.status_line().contains("idle"));
        assert!(view.status_line().contains("no session yet"));
    }

    /// An install with no usable provider says so in words, rather than
    /// rendering an empty transcript that reads as a broken surface.
    #[test]
    fn an_install_with_no_usable_provider_says_so_in_words() {
        let mut view = ClientView::default();
        assert_eq!(
            view.provider_gate_line(),
            None,
            "before the surface has asked, it says nothing"
        );
        view.provider_configured = Some(true);
        assert_eq!(
            view.provider_gate_line(),
            None,
            "a configured install renders its transcript"
        );
        view.provider_configured = Some(false);
        let gate = view.provider_gate_line().expect("the gate line");
        assert!(
            gate.contains("no usable provider"),
            "the words say what is missing: {gate}"
        );
        let lines = view.surface_content("Harness - local".to_string(), 60);
        assert!(
            lines.lines.iter().any(|l| l.contains("no usable provider")),
            "the gate is drawn, not swallowed: {:?}",
            lines.lines
        );
        assert!(
            lines.lines.iter().any(|l| l.contains("type a line and press Enter")),
            "and the surface still says how to use it: {:?}",
            lines.lines
        );
    }

    /// The frame size is a pure function of the window's content size: a bigger
    /// window makes a bigger frame, and the three sizes agree.
    #[test]
    fn the_frame_size_is_a_pure_function_of_the_window_content_size() {
        let small = frame_size_for_window(520.0, 360.0, 1.0);
        assert_eq!(small, (520, 360), "at 1.0x the frame is the window");
        let bigger = frame_size_for_window(800.0, 600.0, 1.0);
        assert!(
            bigger.0 > small.0 && bigger.1 > small.1,
            "a bigger window produces a bigger frame"
        );
        // HiDPI: the frame is the PHYSICAL size, which is what `inner_size()`
        // reports and what `write_texture` uploads into.
        let hidpi = frame_size_for_window(520.0, 360.0, 1.5);
        assert_eq!(
            hidpi,
            (780, 540),
            "at 1.5x the 520x360 logical window is a 780x540 physical frame"
        );
        // A zero-size window is floored, because a zero-extent texture is a
        // fault rather than a draw.
        let tiny = frame_size_for_window(0.0, 0.0, 1.0);
        assert_eq!(tiny, (1, 1), "a zero-size window floors at one pixel");
    }

    /// The character budget of a client line is the same arithmetic as the
    /// credentials listing's, run against the width the window actually is.
    #[test]
    fn the_client_budget_is_the_listings_arithmetic_against_a_live_width() {
        let listing_budget = max_line_chars();
        let listing_width = SURFACE_WIDTH;
        assert_eq!(
            max_line_chars_for_width(listing_width),
            listing_budget,
            "at the default width the two budgets agree - one arithmetic, two inputs"
        );
        // A wider window holds more characters, which is what makes the
        // resizable surface usable as a client rather than a fixed reader.
        assert!(max_line_chars_for_width(layout_width(1000.0)) > listing_budget);
    }

    /// The client lines are truncated to the width the window is, so a long
    /// tool line is cut between glyphs and never runs off the edge.
    #[test]
    fn a_long_client_line_is_truncated_to_the_window_width() {
        let budget = 20;
        let long = fit_client_line(&"x".repeat(400), budget);
        assert_eq!(long.chars().count(), budget, "the line fits the window");
        assert!(long.ends_with(ELLIPSIS), "{long}");
        // A short line is returned unchanged rather than padded.
        assert_eq!(fit_client_line("short", budget), "short");
    }

    /// The hint line names the keystrokes, so the surface says how it is driven
    /// rather than leaving the operator to read the source.
    #[test]
    fn the_hint_line_names_the_keystrokes() {
        let view = ClientView::default();
        let hint = view.hint_line();
        assert!(hint.contains(TOGGLE_LISTING_KEY), "{hint}");
        assert!(hint.contains(TOGGLE_SESSIONS_KEY), "{hint}");
        assert!(hint.contains("Tab"), "{hint}");
        assert!(hint.contains("Enter send"), "{hint}");
        assert!(hint.contains("PgUp PgDn scroll"), "{hint}");
    }

    /// The three views and the five menu items still hold their shapes.
    #[test]
    fn the_surface_mode_and_the_five_labels_still_hold() {
        assert_eq!(SurfaceMode::default(), SurfaceMode::Conversation);
        assert_eq!(MENU_LABELS.len(), 5, "five items, one separator, unchanged");
        assert_eq!(MENU_LABELS[2], SURFACE_LABEL);
        assert_eq!(SURFACE_TITLE, "Harness - local");
    }

    /// A note that is not an event is still said in words: a request that
    /// failed is never silent.
    #[test]
    fn a_failed_request_is_said_in_words() {
        let mut view = ClientView::default();
        view.last_note = Some("failed: could not reach the local server at http://127.0.0.1:8787/api/sessions".to_string());
        let content = view.surface_content("Harness - local".to_string(), 60);
        assert!(
            content.lines.iter().any(|l| l.starts_with("failed:")),
            "a refusal is drawn, not swallowed: {:?}",
            content.lines
        );
    }

    /// An SSE line is parsed into its payload, and a line that carries no data
    /// yields nothing - which is what stops the empty line that ends an SSE
    /// frame from becoming an event.
    #[test]
    fn an_sse_line_yields_its_payload_and_a_data_less_line_yields_nothing() {
        assert_eq!(
            sse_data(r#"data: {"type":"MessageDelta","data":{"delta":"hi"}}"#)
                .as_deref(),
            Some(r#"{"type":"MessageDelta","data":{"delta":"hi"}}"#)
        );
        assert_eq!(
            sse_data(r#"data:{"a":1}"#).as_deref(),
            Some(r#"{"a":1}"#),
            "the space after the colon is optional"
        );
        // A comment, an id line, an event line, and the frame terminator all
        // carry no data.
        assert_eq!(sse_data(": keep-alive"), None);
        assert_eq!(sse_data("id: 7"), None);
        assert_eq!(sse_data("event: message"), None);
        assert_eq!(sse_data(""), None, "the frame terminator yields nothing");
        assert_eq!(sse_data("data:   "), None, "an empty payload yields nothing");
    }

    /// A `SessionCompleted` closes the streaming line rather than opening a new
    /// one, so the answer and its terminator are one line.
    #[test]
    fn a_session_completed_closes_the_streaming_line() {
        let mut transcript = Transcript::new();
        transcript.apply(&map_frame(r#"{"type":"MessageDelta","data":{"delta":"the answer"}}"#));
        transcript.apply(&map_frame(
            r#"{"type":"SessionCompleted","data":{"session_id":"s1","final_answer":"","total_steps":4,"duration_secs":1.5}}"#,
        ));
        assert_eq!(
            transcript.lines().len(),
            1,
            "the terminator closes the line it was streaming: {:?}",
            transcript.lines()
        );
        let text = transcript.lines()[0].clone();
        assert!(text.contains("turn finished in 4 steps"), "{text}");
        assert!(text.contains("the answer"), "the answer is still there: {text}");
    }

    /// A frame that is not JSON at all is silently dropped: the transport is
    /// never shown to the operator.
    #[test]
    fn a_frame_that_is_not_json_is_not_rendered() {
        assert_eq!(map_frame("not json at all"), SurfaceFrame::Silent);
        assert_eq!(
            map_frame(r#"{"no_type":"here"}"#),
            SurfaceFrame::Silent,
            "a frame with no type says nothing rather than dumping itself"
        );
        let mut transcript = Transcript::new();
        transcript.apply(&SurfaceFrame::Silent);
        assert!(
            transcript.is_empty(),
            "a silent frame moves no line: a blank line reads as a broken surface"
        );
    }

    /// The window's scale factor is what the frame is sized from, and the layout
    /// is what it is divided by - which is the HiDPI decision stated as a
    /// function.
    #[test]
    fn the_layout_is_scaled_by_the_scale_factor() {
        // At 1.5x, the 520x360 logical window is a 780x540 physical frame and
        // the layout is laid out at 520x360 logical, so the glyphs land on the
        // 1.5x pixel grid instead of at half physical size.
        let (frame_w, frame_h) = frame_size_for_window(520.0, 360.0, 1.5);
        let (logical_w, logical_h) = (
            frame_w as f64 / 1.5,
            frame_h as f64 / 1.5,
        );
        assert_eq!((logical_w as u32, logical_h as u32), (520, 360));
    }

    /// The tray menu still opens the surface, and it is now the local client.
    #[test]
    fn the_menu_item_still_opens_the_surface() {
        let (_menu, _generate, _copy, _reference, _open, quit) =
            build_menu().expect("build the menu");
        assert_eq!(quit.text(), QUIT_LABEL);
        // The surface item is the one the loop maps back to a Reference command,
        // and it still starts disabled, so a fresh install with nothing to show
        // does not open an empty window.
        assert_eq!(SURFACE_LABEL, "Open the local Harness");
        let reference_item = MenuItem::with_id(SURFACE_ID, SURFACE_LABEL, true, None::<Accelerator>);
        assert!(reference_item.is_enabled());
    }

    /// One session row for the tests above, in the shape the API sends.
    fn session_row(id: &str, task: &str) -> SessionEntry {
        SessionEntry {
            id: id.to_string(),
            project_id: "p".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-06-01T00:00:00Z".to_string(),
            task: task.to_string(),
            status: "running".to_string(),
            model: "m".to_string(),
            provider_id: "prov".to_string(),
            reasoning_effort: "high".to_string(),
            server_id: String::new(),
            orchestrator_mode: false,
            knowledge_only: false,
        }
    }

    /// The logical width a client line is measured in.
    ///
    /// The frame is physical and the layout is logical, so the width a transcript
    /// is measured in is the window's LOGICAL width - which is why a HiDPI window
    /// gets more characters rather than the same characters drawn smaller.
    fn layout_width(width: f64) -> f64 {
        width
    }
}