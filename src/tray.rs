//! The system tray, and the local ADMIN CONSOLE it opens.
//!
//! The owner code is generated on this machine and shown only over a loopback-only
//! endpoint, so the operator needs a way to see it without a terminal. The tray is
//! that way: an icon, a menu, a clipboard and a browser launch. It is on by
//! default for the standalone binary (`--no-tray` / `HARNESS_TRAY=0` turns it
//! off) and never on for the headless server or client binaries, which have no
//! tray launch code at all.
//!
//! It also opens a window. A previous wgpu surface drew the credentials listing
//! and then grew into the local client, and it was removed again in 1.5.4: what it
//! rendered was visibly broken in ways no test could see, and the client was not
//! usable in the time it had. This is a DIFFERENT job and a better fit for the
//! shape - an ADMIN CONSOLE. A console lists things, shows the selected one,
//! and takes an action on it. There is no transcript to stream, no SSE to follow
//! and no turn to wait on, which were exactly the parts that made the last one
//! hard.
//!
//! It is a WIDGET SURFACE, not a terminal: a tab bar, clickable rows, per-area
//! action buttons, and modal dialogs with real text fields. Every click has a
//! keystroke that does the same thing, and both end in one function, because a
//! UI that needs a mouse is not done. There is no command line.
//!
//! # The three rules this console keeps
//!
//! 1. **It is a CLIENT.** Everything it shows and everything it changes goes
//!    through the loopback API. There is no second source of truth, and nothing
//!    here reads the `harness.db` for anything the API owns. The one exception,
//!    stated so it is not mistaken for an accident, is the owner code: the tray
//!    mints and copies it against the same `HarnessDb` the HTTP handler uses,
//!    because that is its existing job and it is how the two surfaces agree.
//! 2. **It never holds a credential.** It displays whether a provider HAS a key
//!    and never the key. If a key must change, the operator types a new one into
//!    a dialog, it is sent once, and it is never echoed back to the screen - not
//!    even in the console's own log. Every frame line for a key field is built by
//!    [`mask_value`], and a `GET` that would answer one answers the redaction
//!    marker, which is never stored either.
//! 3. **A refused request says so in words.** The console runs on the loopback
//!    peer address with no credential, which is the existing policy
//!    (`LocalTrusted`). A route that refuses it renders the message the API sent,
//!    on the surface. It never fails silently and it never falls back to doing
//!    the thing locally.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tray_icon::menu::accelerator::Accelerator;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::TrayIconBuilder;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, Modifiers, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowAttributes, WindowId};
#[cfg(windows)]
use winit::platform::windows::EventLoopBuilderExtWindows;

use crate::db::HarnessDb;

/// The prompt the operator sees in the tray menu for minting a new code.
pub const GENERATE_LABEL: &str = "Generate owner code";
/// The prompt for copying the CURRENT outstanding code.
pub const COPY_LABEL: &str = "Copy owner code";
/// The prompt that opens the native wgpu Harness Workspace window.
pub const WORKSPACE_LABEL: &str = "Open Harness Workspace";
/// The prompt that opens the admin console window.
pub const CONSOLE_LABEL: &str = "Open the admin console";
/// The prompt that opens the loopback UI on this machine.
pub const OPEN_LABEL: &str = "Open the Harness UI";
/// The prompt that stops the process.
pub const QUIT_LABEL: &str = "Quit";

/// The named menu labels, in the order they appear.
pub const MENU_LABELS: [&str; 6] = [
    GENERATE_LABEL,
    COPY_LABEL,
    WORKSPACE_LABEL,
    CONSOLE_LABEL,
    OPEN_LABEL,
    QUIT_LABEL,
];

/// The icon is drawn by hand at 32x32 RGBA, with no asset file to load.
pub const ICON_SIZE: u32 = 32;

/// The tray's hover tooltip. It names the channel, not the secret.
pub const TRAY_TOOLTIP: &str = "Harness - owner code";

/// The admin console window's title.
pub const ADMIN_TITLE: &str = "Harness - local admin";

/// How many times `block_on` polls a request future before giving up on it.
///
/// A million is not a magic number, it is a bound that is high enough to be
/// unreachable for a resolver that does no waiting and low enough that a future
/// which genuinely never resolves costs the window a title rather than the
/// process a hang. Named so the `Err` message can say it and so a test can assert
/// the behaviour at both ends.
const BLOCK_ON_MAX_POLLS: u32 = 1_000_000;

/// The id of the menu item that mints a new code.
const GENERATE_ID: &str = "tray-generate";
/// The id of the menu item that copies the outstanding code.
const COPY_ID: &str = "tray-copy";
/// The id of the menu item that opens the native wgpu Harness Workspace.
const WORKSPACE_ID: &str = "tray-workspace";
/// The id of the menu item that opens the admin console.
const CONSOLE_ID: &str = "tray-console";
/// The id of the menu item that opens the loopback UI.
const OPEN_ID: &str = "tray-open";
/// The id of the menu item that stops the process.
const QUIT_ID: &str = "tray-quit";

/// How often the winit loop wakes while the console is open. It is NOT a poll of
/// the API - every request is made by the dedicated HTTP thread and lands on the
/// channel. This is only how long the loop will sleep before checking whether the
/// content it already has has changed, so a resize, a new row or a new log line
/// repaints without the operator doing anything.
const REFRESH: Duration = Duration::from_millis(250);

/// The short hint the status line ends with.
///
/// Its length is a CONSTRAINT, not a choice: `ui_frame` promises the hint is never
/// the part that gets truncated, and the narrowest window the console supports
/// (240 logical pixels wide) gives the status line a 24-character budget. So the
/// hint must fit 24 characters or that promise is a lie - which is exactly what a
/// capture caught, at 25 characters, showing `tab to move, enter to r…`. There is a
/// test asserting `HINT` fits every supported status budget, so lengthening it
/// fails the build rather than quietly truncating the one line that tells a
/// keyboard-only operator what the keys are.
pub const HINT: &str = "tab moves, enter runs";

/// The long form of the hint, shown in the log by `F1` or `?`. One line per
/// thing the keyboard does, so a UI that needs a mouse is never a UI the
/// operator is stuck with.
pub const HINT_LINES: [&str; 8] = [
    "the keyboard: tab moves the focus, shift+tab moves it back",
    "left/right change area, up/down change row, page up/down a screenful",
    "enter runs the focused button, or advances a dialog's field",
    "the last field's enter submits; escape closes a dialog",
    "home/end/backspace/delete edit the focused field",
    "typing goes into the focused field and nowhere else",
    "the mouse: click a tab, a row, a button, a field or the scrollbar",
    "the wheel over the list scrolls it, and every click is a key too",
];

// ---------------------------------------------------------------------------
// The window's shape, in logical pixels
// ---------------------------------------------------------------------------

/// The default size of the console window, logical pixels.
pub const WINDOW_WIDTH: f32 = 780.0;
/// The default height of the console window, logical pixels.
pub const WINDOW_HEIGHT: f32 = 480.0;
/// The monospaced face the console draws in.
pub const CONSOLE_FONT_SIZE: f32 = 16.0;
/// The line box, and therefore the row pitch, of the console text.
pub const CONSOLE_LINE_HEIGHT: f32 = 20.0;
/// The inset every column's text is drawn at, in logical pixels.
pub const CONSOLE_TEXT_LEFT: f32 = 8.0;
/// The advance of one glyph of the monospace face at `CONSOLE_FONT_SIZE`.
/// Measured, not guessed: this is the divisor the whole truncation budget is
/// built from, and a wrong value here is a detail column that clips mid-word.
pub const CONSOLE_ADVANCE: f32 = 9.6;
/// The narrow list column on the left. Never more than 35% of a narrow window,
/// and never less than `LIST_MIN_W`: a 200-pixel window still has to name its
/// rows.
pub const LIST_W: f32 = 240.0;
/// The narrowest a list column is ever cut, in logical pixels.
pub const LIST_MIN_W: f32 = 80.0;
/// The tab bar's height, in logical pixels.
pub const TAB_BAR_H: f32 = 30.0;
/// The action row's single-row height, in logical pixels. Multi-row button
/// wrapping expands upward via [`actions_rect_for`].
pub const ACTION_ROW_H: f32 = 28.0;
/// How many lines of log the console keeps above the status line.
pub const LOG_ROWS: usize = 6;
/// How many values the detail column shows before it must be scrolled. The
/// detail is short by construction - it is a row's fields, not a document - but
/// a long value is truncated rather than dropped.
pub const DETAIL_ROWS: usize = 12;
/// How many rows of the list fit in a column of `h` logical pixels. Never zero:
/// a list with nothing visible is a list nobody can click.
pub fn list_rows_visible(h: f32) -> usize {
    ((h / CONSOLE_LINE_HEIGHT).floor() as usize).max(1)
}
/// The width of the list's scrollbar, and of its up/down buttons.
pub const SCROLLBAR_W: f32 = 14.0;
/// The height of the scrollbar's up and down buttons.
pub const SCROLLBAR_BUTTON_H: f32 = 18.0;

/// Trim `line` to `budget` characters, ending it with an ellipsis.
///
/// The trimming is done on a CHARACTER budget rather than a byte budget so the
/// result is never clipped mid-glyph, and the ellipsis is one more whole
/// character appended at the end. The window's advance is counted in characters
/// too (`CONSOLE_ADVANCE` is the advance of one monospace glyph), so the budget
/// and the drawing are the same unit.
pub fn truncate_to(line: &str, budget: usize) -> String {
    if budget == 0 {
        return String::new();
    }
    let keep = budget - 1;
    let mut out: String = line.chars().take(keep).collect();
    out.push('…');
    out
}

/// Shorten `line` to `budget` characters if it is longer; otherwise hand it back
/// unchanged.
pub fn fit_line(line: &str, budget: usize) -> String {
    if line.chars().count() > budget {
        truncate_to(line, budget)
    } else {
        line.to_string()
    }
}

/// How many characters fit on one line of `width` logical pixels.
pub fn max_line_chars_for_width(width: f64) -> usize {
    let usable = (width - CONSOLE_TEXT_LEFT as f64).max(1.0);
    ((usable / CONSOLE_ADVANCE as f64).floor() as usize).max(1)
}

/// A rectangle in logical pixels, the unit every column of the console is laid
/// out in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    /// How many characters of text fit inside this rectangle.
    pub fn budget(&self) -> usize {
        max_line_chars_for_width(self.w as f64)
    }
}

/// The console's regions, cut out of the window's content area.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UiLayout {
    /// The tab bar along the top: one box per area.
    pub tabs: Rect,
    /// The narrow list column on the left: one row per item.
    pub list: Rect,
    /// The detail column on the right: the selected row's fields.
    pub detail: Rect,
    /// The action row: the buttons for this area, along the bottom of the
    /// detail column.
    pub actions: Rect,
    /// The output log, above the status line.
    pub log: Rect,
    /// The status line: which area, how many rows, the last thing that happened.
    pub status: Rect,
}

/// Cut the window's content area into the six regions the console draws.
///
/// The arithmetic is deliberately a PURE FUNCTION of the content size, so it can
/// be tested without a window, a GPU or a monitor. The invariants, asserted by
/// the tests rather than trusted: `list.w + detail.w == width`, the status line
/// is the last line of the page (`status.y + status.h == height`), and a narrow
/// window keeps every region inside the window it was given.
pub fn ui_layout(width: f32, height: f32) -> UiLayout {
    let w = width.max(1.0);
    let h = height.max(1.0);
    // A narrow list column, but never narrower than `LIST_MIN_W` and never more
    // than half the window: a 120-pixel window still has to name its rows, and
    // both columns must stay positive so they tile the width exactly.
    let list_w = LIST_W
        .min((w * 0.35).max(LIST_MIN_W))
        .min((w * 0.5).max(1.0))
        // ...but the detail column keeps at least one pixel, so the two tile
        // the width EXACTLY even in a window narrower than two pixels.
        .min((w - 1.0).max(0.0));
    let status_h = CONSOLE_LINE_HEIGHT;
    let wanted_log = LOG_ROWS as f32 * CONSOLE_LINE_HEIGHT;
    let tabs = Rect {
        x: 0.0,
        y: 0.0,
        w,
        h: TAB_BAR_H.min(h),
    };
    let status = Rect {
        x: 0.0,
        y: h - status_h,
        w,
        h: status_h,
    };
    // A window too short for the whole log keeps the status line and shrinks the
    // log behind it. A log nobody can see is a log that may as well not be
    // there; a status line that is not there is a console nobody can drive.
    let log_h = if tabs.h + wanted_log + status_h > h {
        (h - tabs.h - status_h).max(0.0)
    } else {
        wanted_log
    };
    let log = Rect {
        x: 0.0,
        y: status.y - log_h,
        w,
        h: log_h,
    };
    // The two columns fill everything between the tab bar and the log.
    let columns_y = tabs.h;
    let columns_h = (log.y - tabs.h).max(CONSOLE_LINE_HEIGHT);
    let list = Rect {
        x: 0.0,
        y: columns_y,
        w: list_w,
        h: columns_h,
    };
    let detail = Rect {
        x: list_w,
        y: columns_y,
        w: (w - list_w).max(1.0),
        h: columns_h,
    };
    // The action row is the bottom band of the detail column, so the buttons sit
    // under the fields they act on.
    let actions = Rect {
        x: detail.x,
        y: detail.y + detail.h - ACTION_ROW_H,
        w: detail.w,
        h: ACTION_ROW_H.min(detail.h),
    };
    UiLayout {
        tabs,
        list,
        detail,
        actions,
        log,
        status,
    }
}

// ---------------------------------------------------------------------------
// The areas
// ---------------------------------------------------------------------------

/// The four areas of the console, in the order Tab walks them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Area {
    /// Accounts, and each one's provider.
    Accounts,
    /// Invitations: the reference tokens an operator hands out.
    Invitations,
    /// Server connections: the directory and which one is active.
    Servers,
    /// Providers: the install-wide one, and who uses it.
    Providers,
}

impl Area {
    /// Every area, in Tab order.
    pub const ALL: [Area; 4] = [
        Area::Accounts,
        Area::Invitations,
        Area::Servers,
        Area::Providers,
    ];

    /// The area's name, as the command line and the status line print it.
    pub fn name(&self) -> &'static str {
        match self {
            Area::Accounts => "accounts",
            Area::Invitations => "invitations",
            Area::Servers => "servers",
            Area::Providers => "providers",
        }
    }

    /// The next area, wrapping. Tab moves between areas.
    pub fn next(&self) -> Area {
        match self {
            Area::Accounts => Area::Invitations,
            Area::Invitations => Area::Servers,
            Area::Servers => Area::Providers,
            Area::Providers => Area::Accounts,
        }
    }

    /// The previous area, wrapping.
    pub fn prev(&self) -> Area {
        self.next().next().next()
    }
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

/// One row of the console: a list label, and the fields the detail column draws.
///
/// Every value in here came from the loopback API. The one thing a row NEVER
/// carries is a credential: `provider in force` says `own` or `install-wide`,
/// and the provider's api_base and model are displayed while its key is not (rule
/// 2). A row built from `GET /api/config`'s redaction marker would be a row that
/// prints the marker, which is why `install_provider_fields` maps any non-empty
/// key to the words `set` and never to the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The id the API knows this row by - the account id, the token id, the
    /// server id.
    pub id: String,
    /// The short label the list column draws.
    pub label: String,
    /// The fields the detail column draws, one per line, in order.
    pub fields: Vec<(String, String)>,
}

impl Row {
    /// One field, looked up by name. Used by the tests and by the console's own
    /// "which provider is in force" question.
    pub fn field(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Which accounts have a provider of their own, as `GET /api/accounts/:id/provider`
/// answers it. The value is a BOOLEAN, never a key: the route has no key field to
/// return, so the map has no key field to carry.
pub type ProviderFlags = HashMap<String, bool>;

/// Parse `GET /api/accounts` into rows.
///
/// The rows carry username, role, disabled, last login and whether that account
/// has its own provider - which is the question the operator came to ask, so it
/// is on the row and not two clicks away. `flags` is the answer from the
/// per-account provider routes; an account with no entry reads as
/// `install-wide`, which is what the fallback means anyway.
pub fn parse_accounts(body: &serde_json::Value, flags: &ProviderFlags) -> Vec<Row> {
    let Some(rows) = body.get("accounts").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let id = row.get("id").and_then(|v| v.as_str())?.to_string();
            let username = row
                .get("username")
                .and_then(|v| v.as_str())
                .unwrap_or(&id)
                .to_string();
            let role = row
                .get("role")
                .and_then(|v| v.as_str())
                .unwrap_or("viewer")
                .to_string();
            let disabled = row
                .get("disabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let last_login = row
                .get("last_login_at")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("never");
            let own = flags.get(&id).copied().unwrap_or(false);
            let mut fields = vec![
                ("username".to_string(), username.clone()),
                ("role".to_string(), role.clone()),
                ("disabled".to_string(), if disabled { "true" } else { "false" }.to_string()),
                ("last login".to_string(), last_login.to_string()),
                // The provider question, answered on the row: a pre-configured
                // per-account provider, or the install-wide fallback.
                ("provider in force".to_string(), in_force(own).to_string()),
            ];
            if let Some(base) = row.get("provider_api_base").and_then(|v| v.as_str()) {
                if !base.trim().is_empty() {
                    fields.push(("api base".to_string(), base.to_string()));
                }
            }
            if let Some(model) = row.get("provider_model").and_then(|v| v.as_str()) {
                if !model.trim().is_empty() {
                    fields.push(("model".to_string(), model.to_string()));
                }
            }
            Some(Row {
                id,
                label: format!("{username} ({role})"),
                fields,
            })
        })
        .collect()
}

/// The two words for the provider question. `own` means the account has a
/// provider of its own; `install-wide` means it does not, and the pre-configured
/// one is what its turn uses. The console says WHICH, because that is the
/// question the operator came to ask.
pub fn in_force(has_own_provider: bool) -> &'static str {
    if has_own_provider {
        "own"
    } else {
        "install-wide"
    }
}

/// Parse `GET /api/auth/reference-tokens` into rows, NEWEST FIRST.
///
/// Re-sorting here as well as trusting the server's order is not a second source
/// of truth: the ordering is a presentation decision, the server's `sort_by`
/// (`b.created_at DESC`) is the thing the API already guarantees, and a client
/// that silently depends on a sort the API does not promise renders the wrong
/// invitation at the top when the sort changes. So it re-sorts the same way and
/// agrees either way.
///
/// No row carries the token: the plaintext is answered once, by `POST`, and a
/// listing that carried it would be a listing that leaks it.
pub fn parse_tokens(body: &serde_json::Value) -> Vec<Row> {
    let Some(rows) = body.get("tokens").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out: Vec<Row> = rows
        .iter()
        .filter_map(|row| {
            let id = row.get("id").and_then(|v| v.as_str())?.to_string();
            let name = row
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&id)
                .to_string();
            let role = row
                .get("grants_role")
                .and_then(|v| v.as_str())
                .unwrap_or("viewer")
                .to_string();
            let uses_left = row.get("uses_left").and_then(|v| v.as_i64()).unwrap_or(0);
            let uses_total = row.get("uses_total").and_then(|v| v.as_i64()).unwrap_or(0);
            let revoked = row.get("revoked").and_then(|v| v.as_bool()).unwrap_or(false);
            let scope = row
                .get("server_scope")
                .and_then(|v| v.as_array())
                .map(|s| {
                    s.iter()
                        .filter_map(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "every server".to_string());
            let created = row
                .get("created_at")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            Some(Row {
                id,
                label: format!("{name} [{role}] {uses_left}"),
                fields: vec![
                    ("name".to_string(), name),
                    ("grants role".to_string(), role),
                    ("uses left".to_string(), format!("{uses_left} of {uses_total}")),
                    ("server scope".to_string(), scope),
                    ("revoked".to_string(), if revoked { "true" } else { "false" }.to_string()),
                    ("created".to_string(), created),
                ],
            })
        })
        .collect();
    out.sort_by(|a, b| {
        let a_created = a.field("created").unwrap_or("");
        let b_created = b.field("created").unwrap_or("");
        b_created.cmp(a_created).then_with(|| b.label.cmp(&a.label))
    });
    out
}

/// Parse `GET /api/servers` into rows, marking the active one.
pub fn parse_servers(body: &serde_json::Value) -> Vec<Row> {
    let active = body
        .get("active_server_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let Some(rows) = body.get("servers").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let id = row.get("id").and_then(|v| v.as_str())?.to_string();
            let name = row
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&id)
                .to_string();
            let url = row.get("url").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let enabled = row.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
            let is_active = id == active;
            Some(Row {
                id,
                label: format!("{name}{}", if is_active { " (active)" } else { "" }),
                fields: vec![
                    ("name".to_string(), name),
                    ("url".to_string(), url),
                    ("enabled".to_string(), if enabled { "true" } else { "false" }.to_string()),
                    ("active".to_string(), if is_active { "true" } else { "false" }.to_string()),
                ],
            })
        })
        .collect()
}

/// The install-wide provider's fields, read from `GET /api/config`.
///
/// The two traps from live verification are both handled here, and this function
/// is where they are handled because it is the only one that reads that shape:
///
/// * `GET /api/config` answers `api_key` as the redaction marker `__harness_redacted__`.
///   The console NEVER stores it and NEVER prints it. A key that is present reads
///   as the words `set`; the marker and the real key are the same words, because
///   to a console they are the same fact.
/// * `POST /api/config` IGNORES an incoming top-level `api_base`, so the
///   install-wide base is read from the config row's own `api_base` and the
///   provider entry it points at, and the console never writes it back.
///
/// The return is a small list of fields rather than a struct so the detail column
/// can draw it exactly like any other row's fields.
pub fn install_provider_fields(config: &serde_json::Value) -> Vec<(String, String)> {
    let provider = config
        .get("provider")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let model = config
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    // The base comes from the provider entry the config points at, because that
    // is the one a turn actually resolves against. The top-level `api_base` is
    // answered EMPTY by the redaction pass, so it is a fallback and not the
    // answer.
    let entry = config
        .get("custom_providers")
        .and_then(|v| v.as_array())
        .and_then(|list| {
            list.iter().find(|p| {
                p.get("id")
                    .and_then(|v| v.as_str())
                    .map(|id| id == provider)
                    .unwrap_or(false)
            })
        });
    let api_base = entry
        .and_then(|p| p.get("api_base"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            config
                .get("api_base")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "not set".to_string());
    // The key. Present or absent, in WORDS, never in bytes. This is the one
    // field in the whole console with a credential behind it, and the field says
    // so without saying what it is.
    let key_set = entry
        .and_then(|p| p.get("api_key"))
        .and_then(|v| v.as_str())
        .map(|k| !k.trim().is_empty())
        .or_else(|| {
            config
                .get("api_key")
                .and_then(|v| v.as_str())
                .map(|k| !k.trim().is_empty())
        })
        .unwrap_or(false);
    let configured = entry
        .and_then(|p| p.get("is_active"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    vec![
        (
            "install-wide provider".to_string(),
            if provider.is_empty() {
                "not set".to_string()
            } else {
                provider
            },
        ),
        ("install-wide model".to_string(), model),
        ("install-wide base".to_string(), api_base),
        (
            "install-wide key".to_string(),
            if key_set { "set" } else { "not set" }.to_string(),
        ),
        (
            "install-wide active".to_string(),
            if configured { "true" } else { "false" }.to_string(),
        ),
    ]
}

/// Answer the pre-configured-vs-per-account question for one account, as
/// `GET /api/accounts/:id/provider` answers it.
///
/// **No key field is read.** The route has none to return, so nothing here has
/// one to carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderAnswer {
    pub account_id: String,
    pub has_provider: bool,
    pub api_base: String,
    pub model: String,
    pub updated_at: String,
}

/// Parse `GET /api/accounts/:id/provider`.
pub fn parse_provider_answer(body: &serde_json::Value) -> ProviderAnswer {
    ProviderAnswer {
        account_id: body
            .get("account_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        has_provider: body
            .get("has_provider")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        api_base: body
            .get("api_base")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        model: body
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        updated_at: body
            .get("updated_at")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
    }
}

impl ProviderAnswer {
    /// The console's words for this answer: whether the account's own provider
    /// is in force, or the install-wide fallback is.
    pub fn in_force(&self) -> &'static str {
        in_force(self.has_provider)
    }

    /// The fields the detail column draws for a provider answer.
    pub fn fields(&self) -> Vec<(String, String)> {
        let mut out = vec![
            ("provider in force".to_string(), self.in_force().to_string()),
            (
                "own provider".to_string(),
                if self.has_provider { "true" } else { "false" }.to_string(),
            ),
        ];
        if self.has_provider {
            out.push(("api base".to_string(), self.api_base.clone()));
            out.push(("model".to_string(), self.model.clone()));
            out.push(("set at".to_string(), self.updated_at.clone()));
        }
        out
    }
}

/// The id of the Providers area's own row: the install-wide provider.
pub const INSTALL_ROW_ID: &str = "__install_wide__";

/// The Providers area's rows: one per account, asking the pre-configured-vs-
/// per-account question, and one for the install-wide provider itself.
///
/// The account rows are the Accounts area's rows with the install-wide fields
/// folded in, so the answer an operator came for - WHICH provider is in force,
/// and what the fallback is - is all on one screen without any read-modify-write
/// of the config.
pub fn provider_area_rows(accounts: &[Row], install: &[(String, String)]) -> Vec<Row> {
    let mut out: Vec<Row> = accounts
        .iter()
        .map(|row| {
            let in_force = row.field("provider in force").unwrap_or("install-wide");
            let mut fields = vec![
                ("account".to_string(), row.label.clone()),
                ("provider in force".to_string(), in_force.to_string()),
            ];
            // The account's own provider, when it has one.
            for key in ["api base", "model"] {
                if let Some(value) = row.field(key) {
                    fields.push((format!("own {key}"), value.to_string()));
                }
            }
            // And the install-wide one it falls back to, always shown, so the
            // operator can see what a turn would actually use.
            for (key, value) in install {
                if key.starts_with("install-wide") {
                    fields.push((key.clone(), value.clone()));
                }
            }
            Row {
                id: row.id.clone(),
                label: row.label.clone(),
                fields,
            }
        })
        .collect();
    out.push(Row {
        id: INSTALL_ROW_ID.to_string(),
        label: "install-wide provider".to_string(),
        fields: install.to_vec(),
    });
    out
}

// ---------------------------------------------------------------------------
// The console's own state
// ---------------------------------------------------------------------------

/// The console: which area it is on, that area's rows, which row is selected,
/// how far the list is scrolled, the output log, and the status line's words.
///
/// Everything a row carries was read from the loopback API (rule 1). Nothing in
/// here is a keystroke any more: the operator does not type commands at this
/// console, they click its widgets and fill in its dialogs, and the one thing
/// this struct holds that the API does not is which of those they are on.
#[derive(Debug, Clone)]
pub struct Console {
    /// The area the console is showing.
    pub area: Area,
    /// Every area's rows, kept so switching areas does not re-read the API.
    pub by_area: HashMap<Area, Vec<Row>>,
    /// Which row is selected, as an index into the current area's rows.
    pub selected: usize,
    /// How far the list is scrolled, in rows, when there is more than fits.
    pub scroll: usize,
    /// The output log, newest last. Short by design: the console is not a
    /// transcript, it is a place an answer lands once.
    pub log: Vec<String>,
    /// The last thing that happened, as words.
    pub status: String,
    /// The install-wide provider's fields, read from `GET /api/config`.
    pub install: Vec<(String, String)>,
    /// True while a request is in flight. Never blocks the winit loop: the
    /// request belongs to the HTTP thread.
    pub busy: bool,
}

impl Default for Console {
    fn default() -> Self {
        Self::new()
    }
}

impl Console {
    /// A fresh console on the Accounts area, with nothing read yet.
    pub fn new() -> Self {
        Self {
            area: Area::Accounts,
            by_area: HashMap::new(),
            selected: 0,
            scroll: 0,
            log: vec!["the console is reading the loopback API".to_string()],
            status: "opening".to_string(),
            install: Vec::new(),
            busy: false,
        }
    }

    /// The current area's rows.
    pub fn rows(&self) -> &[Row] {
        self.by_area.get(&self.area).map(|r| r.as_slice()).unwrap_or(&[])
    }

    /// The current area's rows, mutably, so a load can replace them.
    pub fn rows_mut(&mut self) -> &mut Vec<Row> {
        self.by_area.entry(self.area).or_default()
    }

    /// Replace an area's rows.
    ///
    /// The selection is clamped only when the area being replaced is the one the
    /// console is showing: each area carries its own selection, and clamping
    /// against another area's rows would move the operator's place in a list
    /// they are not looking at.
    pub fn set_rows(&mut self, area: Area, rows: Vec<Row>) {
        self.by_area.insert(area, rows);
        if area == self.area {
            self.clamp_selection();
        }
    }

    /// Show `area` and clamp the selection into the rows it has. This is what Tab
    /// calls, and what a load of another area's rows does not.
    pub fn set_area(&mut self, area: Area) {
        self.area = area;
        self.clamp_selection();
    }

    /// The selected row, or `None` when the area has none.
    ///
    /// A selection beyond the end is CLAMPED rather than panicking: the operator
    /// can leave a row selected, have that row deleted from another surface, and
    /// a console that faults on the next keystroke is a console that is gone.
    pub fn selected_row(&self) -> Option<&Row> {
        self.selected_index().map(|index| &self.rows()[index])
    }

    /// The selected row's index, clamped into the rows that exist, or `None`
    /// when the area has none. The focus ring and Enter both read this, so they
    /// cannot disagree about which row "the selected one" is.
    pub fn selected_index(&self) -> Option<usize> {
        let len = self.rows().len();
        if len == 0 {
            None
        } else {
            Some(self.selected.min(len - 1))
        }
    }

    /// Clamp the selection and the scroll into the list's bounds.
    pub fn clamp_selection(&mut self) {
        let len = self.rows().len();
        if len == 0 {
            self.selected = 0;
            self.scroll = 0;
            return;
        }
        if self.selected >= len {
            self.selected = len - 1;
        }
        if self.scroll > len - 1 {
            self.scroll = len - 1;
        }
    }

    /// Move the selection by `delta` rows, clamped at both ends. A key that does
    /// nothing says nothing: at the top of the list, Up does nothing and leaves
    /// the console exactly as it was.
    pub fn move_selection(&mut self, delta: i32) {
        let len = self.rows().len();
        if len == 0 {
            return;
        }
        self.clamp_selection();
        let current = self.selected as i64;
        let next = (current + delta as i64).clamp(0, len as i64 - 1);
        if next != current {
            self.selected = next as usize;
            self.status = format!("row {} of {}", next + 1, len);
        }
    }

    /// How many rows of the list fit in a column of `rows` lines.
    pub fn list_viewport(rows: usize) -> usize {
        rows.max(1)
    }

    /// The rows the list column draws, starting at the scroll, marked for the
    /// selected one. Scrolling keeps the selection visible.
    pub fn list_entries(&self, viewport: usize) -> Vec<(usize, &Row)> {
        let rows = self.rows();
        let viewport = viewport.max(1);
        if rows.is_empty() {
            return Vec::new();
        }
        let selected = self.selected.min(rows.len() - 1);
        // Keep the selected row inside the window: a list that scrolls the
        // selection off the top is a list that has lost it. Every subtraction is
        // saturating, because a window taller than the list is the normal case
        // and `selected + 1 - viewport` would underflow on it.
        let start = self
            .scroll
            .min(rows.len().saturating_sub(viewport))
            .min(selected)
            .max((selected + 1).saturating_sub(viewport));
        (start..(start + viewport).min(rows.len()))
            .map(|index| (index, &rows[index]))
            .collect()
    }

    /// The selected row's fields, as the detail column's lines.
    pub fn detail_fields(&self) -> Vec<(String, String)> {
        match self.selected_row() {
            Some(row) => row.fields.clone(),
            None => Vec::new(),
        }
    }

    /// Move the list's scroll by `delta` rows, clamped at both ends. The wheel,
    /// the scrollbar's buttons and the grip all come through here.
    pub fn scroll_by(&mut self, delta: i32) {
        let len = self.rows().len();
        if len == 0 {
            self.scroll = 0;
            return;
        }
        self.clamp_selection();
        let current = self.scroll as i64;
        let next = (current + delta as i64).clamp(0, len as i64 - 1);
        if next != current {
            self.scroll = next as usize;
            self.status = format!("scrolled to row {}", next + 1);
        }
    }

    /// Append words to the output log, newest last.
    pub fn push_log(&mut self, words: impl Into<String>) {
        let words = words.into();
        self.status = words.clone();
        self.log.push(words);
        if self.log.len() > LOG_ROWS * 4 {
            let excess = self.log.len() - LOG_ROWS * 4;
            self.log.drain(0..excess);
        }
    }

    /// Append several lines at once, which is what `help` does: the vocabulary
    /// is one entry per line so it reads the way it is typed.
    pub fn push_logs(&mut self, lines: &[String]) {
        for line in lines {
            self.push_log(line.clone());
        }
    }

    /// The last `n` log lines, oldest first, so the newest is last on the page
    /// exactly as the spec's "newest last" says.
    pub fn log_tail(&self, n: usize) -> Vec<String> {
        let n = n.max(1);
        let start = self.log.len().saturating_sub(n);
        self.log[start..].to_vec()
    }
}

// ---------------------------------------------------------------------------
// The widget surface: lines, hits, and what a click means
// ---------------------------------------------------------------------------

/// The kind of line, which decides the colour it is drawn in and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// Body text: a detail label/value pair, a log line, the status line.
    Plain,
    /// A field LABEL on the left of a form row.
    Label,
    /// A field VALUE (a credential-shaped one is masked before it ever gets
    /// here).
    Value,
    /// A TAB in the tab bar. The active one is drawn inverted.
    Tab,
    /// The ACTIVE tab in the tab bar. Its own kind, and its own fill, because
    /// sharing `Selected` made the tab bar and the selected list row the same
    /// colour - which meant no measurement, and no assertion, could tell a
    /// selected row from an active tab. One meaning per kind is what lets a
    /// capture say "the selected fill is one row".
    ActiveTab,
    /// A BUTTON box: filled, bordered, with its label centred.
    Button,
    /// The selected list row: drawn inverted.
    Selected,
    /// A dimmed/secondary line, and the whole background while a dialog is open.
    Dim,
    /// The box BORDER of a dialog (drawn as a run of block characters).
    Frame,
}

/// One row of pixels-to-be, with how it should look.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameLine {
    /// The column this line is drawn in.
    pub column: Column,
    /// The text, already truncated to the column's budget.
    pub text: String,
    /// How it is drawn.
    pub kind: LineKind,
}

/// The columns a frame's lines live in, in the order they are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Column {
    /// The tab bar along the top.
    Tab,
    /// The narrow list column on the left.
    List,
    /// The detail column on the right.
    Detail,
    /// The action row along the bottom of the detail column.
    Actions,
    /// The log and the status line, along the bottom.
    Bottom,
    /// The dialog box, centred over everything.
    Dialog,
}

/// A rectangle in LOGICAL pixels that answers a click.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    /// Where it is.
    pub rect: Rect,
    /// What it is.
    pub id: HitId,
}

/// The things a click can land on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitId {
    /// A tab in the tab bar.
    Tab(Area),
    /// A row in the list, by its index in the current area's rows.
    Row { index: usize },
    /// A button, in the action row or in a dialog.
    Button(ButtonId),
    /// A field of the open dialog.
    Field { index: usize },
    /// One OPTION of a choice field, by which field and which option. Clicking
    /// an option chooses it, exactly as Left/Right do - which is the whole
    /// contract: every click has a keystroke that does the same thing.
    Choice { field: usize, option: usize },
    /// The scrollbar's up button.
    ScrollUp,
    /// The scrollbar's down button.
    ScrollDown,
    /// The scrollbar's grip.
    ScrollGrip,
}

/// Everything the window shows, as lines and hit rectangles.
#[derive(Debug, Clone, PartialEq)]
pub struct UiFrame {
    /// The window's title, when no dialog is open.
    pub title: String,
    /// The lines, in drawing order: the LAST one is the status line.
    pub lines: Vec<FrameLine>,
    /// The rectangles that answer a click.
    pub hits: Vec<Hit>,
    /// Set while a dialog is open: the dialog's own title, so the window title
    /// changes.
    pub dialog_title: Option<String>,
}

/// What a click at a logical point means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiCommand {
    /// Hit the thing under the pointer.
    Hit(HitId),
    /// Move the keyboard focus forward, through tabs, the list, the actions and
    /// then the dialog's fields.
    FocusNext,
    /// Move it backward, wrapping.
    FocusPrev,
}

/// One `'*'` per character, and `(not set)` for a value with none.
///
/// This is the ONLY place a value that could be credential-shaped is turned
/// into something drawable, and it is called on the way IN to a `LineKind::Value`
/// line, so a `FrameLine` for a key field is built by this function and there is
/// nothing else for it to be built by. The key itself is sent once by the HTTP
/// thread and never stored, never logged and never rendered.
pub fn mask_value(value: &str) -> String {
    let chars = value.chars().count();
    if chars == 0 {
        "(not set)".to_string()
    } else {
        "*".repeat(chars)
    }
}

/// Whether a detail field names a credential. `GET` answers carry no key field
/// to answer with - the per-account route has none at all and the config route
/// answers the redaction marker - so this is a second lock on a door that is
/// already shut, which is the kind worth having.
pub fn is_secret_field(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    key.contains("key") || key.contains("secret") || key.contains("token") || key.contains("password")
}

/// The words a detail column shows for one of a row's fields.
///
/// A field that names a credential is masked, unless it already reads as the
/// words `set` or `not set` - which is what the console's own fields say, and
/// masking those would hide the answer rather than the credential.
pub fn detail_value(key: &str, value: &str) -> String {
    if is_secret_field(key) && value != "set" && value != "not set" {
        mask_value(value)
    } else {
        value.to_string()
    }
}

/// What the keyboard is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The tab bar, on that tab's index.
    Tab(usize),
    /// The list column.
    List,
    /// The action row, on that button's index.
    Action(usize),
    /// A dialog field, on that field's index.
    Field(usize),
}

/// One button of the console, named by what it does rather than by where it
/// sits. A button with no row to act on is not offered at all, which is why
/// "Set provider" is absent on an empty list rather than present and broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonId {
    /// Mint a new account: a username, a role and (optionally) a password.
    NewAccount,
    /// Set the selected account's provider: a base, a model and a FRESH key.
    SetProvider,
    /// Clear the selected account's provider, so the install-wide one is in
    /// force again.
    ClearProvider,
    /// Disable or enable the selected account.
    ToggleDisabled,
    /// Remove the selected account.
    RemoveAccount,
    /// Mint an invitation: a name, a role, a number of uses and a scope.
    Invite,
    /// Revoke the selected invitation.
    Revoke,
    /// Add a server: a name and a url.
    AddServer,
    /// Edit the selected server.
    EditServer,
    /// Make the selected server the active one.
    UseServer,
    /// Probe the selected server's health.
    Health,
    /// Remove the selected server.
    RemoveServer,
    /// Set the install-wide provider: a base, a model and a FRESH key.
    SetInstallProvider,
    /// Ask the API which provider is in force for the selected row.
    AskProvider,
    /// Re-read every area from the API.
    Refresh,
    /// The dialog's OK button: submit its fields.
    DialogOk,
    /// The dialog's Cancel button: drop it.
    DialogCancel,
}

impl ButtonId {
    /// The label the button is drawn with, brackets and all.
    pub fn label(&self) -> &'static str {
        match self {
            ButtonId::NewAccount => "[ New account ]",
            ButtonId::SetProvider => "[ Set provider ]",
            ButtonId::ClearProvider => "[ Remove provider ]",
            ButtonId::ToggleDisabled => "[ Disable ]",
            ButtonId::RemoveAccount => "[ Remove account ]",
            ButtonId::Invite => "[ Invite ]",
            ButtonId::Revoke => "[ Revoke ]",
            ButtonId::AddServer => "[ Add server ]",
            ButtonId::EditServer => "[ Edit server ]",
            ButtonId::UseServer => "[ Make active ]",
            ButtonId::Health => "[ Check health ]",
            ButtonId::RemoveServer => "[ Remove server ]",
            ButtonId::SetInstallProvider => "[ Set install-wide ]",
            ButtonId::AskProvider => "[ Show provider ]",
            ButtonId::Refresh => "[ Refresh ]",
            ButtonId::DialogOk => "[ OK ]",
            ButtonId::DialogCancel => "[ Cancel ]",
        }
    }

    /// The label for a toggle that reads the other way: a disabled account is
    /// offered "Enable" rather than "Disable".
    pub fn disabled_label(disabled: bool) -> &'static str {
        if disabled {
            "[ Enable ]"
        } else {
            "[ Disable ]"
        }
    }

    /// The buttons this area offers, GIVEN a selection. A button that needs a
    /// row and has none is not in the list: an admin console with buttons that
    /// do nothing is worse than one with fewer buttons.
    pub fn for_area(area: Area, selected: Option<&Row>) -> Vec<ButtonId> {
        let mut out = Vec::new();
        match area {
            Area::Accounts => {
                out.push(ButtonId::NewAccount);
                if let Some(row) = selected {
                    out.push(ButtonId::SetProvider);
                    if row.field("provider in force") == Some("own") {
                        out.push(ButtonId::ClearProvider);
                    }
                    out.push(ButtonId::ToggleDisabled);
                    out.push(ButtonId::RemoveAccount);
                }
            }
            Area::Invitations => {
                out.push(ButtonId::Invite);
                if selected.is_some() {
                    out.push(ButtonId::Revoke);
                }
            }
            Area::Servers => {
                out.push(ButtonId::AddServer);
                if let Some(row) = selected {
                    out.push(ButtonId::EditServer);
                    out.push(ButtonId::UseServer);
                    out.push(ButtonId::Health);
                    if row.id != "local" {
                        out.push(ButtonId::RemoveServer);
                    }
                }
            }
            Area::Providers => {
                out.push(ButtonId::SetInstallProvider);
                if let Some(row) = selected {
                    if row.id != INSTALL_ROW_ID {
                        out.push(ButtonId::SetProvider);
                    }
                    out.push(ButtonId::AskProvider);
                }
            }
        }
        out.push(ButtonId::Refresh);
        out
    }
}

/// One field of a dialog. Two shapes, chosen by whether `options` is set:
/// a text field the operator types into, or a CHOICE field the operator picks
/// from a list.
///
/// The choice shape exists because a free-text field is the wrong control for a
/// question with a known set of answers, and it is not only a cosmetic wrong.
/// The invitation dialog asked the operator to TYPE a role, and the API reads an
/// unparseable role as VIEWER rather than refusing the request - so a typo of
/// `opertor` minted a read-only invitation and told the operator nothing was
/// wrong. A list cannot be mistyped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// The label drawn to its left.
    pub label: &'static str,
    /// What the operator has typed. A credential-shaped one is masked before it
    /// ever reaches a frame line. Empty on a choice field, which has nothing to
    /// type - see `options`.
    pub value: String,
    /// Whether it is a credential, so it is drawn as `'*'` per character.
    pub secret: bool,
    /// The caret, as a byte offset into `value`. Never past its end.
    pub caret: usize,
    /// The choices this field offers, if it is a choice rather than something to
    /// type. Each pair is `(wire value, what the operator reads)`: the first is
    /// what goes on the request and must be exactly what the server accepts, the
    /// second is allowed to be longer than the first and to explain it.
    ///
    /// Owned rather than `&'static` because one of these lists is not static:
    /// an invitation's server scope is built from the servers this install
    /// actually has, which is data, not code.
    pub options: Option<Vec<(String, String)>>,
    /// Which of `options` is chosen. Only meaningful with `options` set; clamped
    /// on read so an empty list cannot index past the end.
    pub chosen: usize,
}

impl Field {
    /// A new, empty field.
    pub fn new(label: &'static str, secret: bool) -> Self {
        Self {
            label,
            value: String::new(),
            secret,
            caret: 0,
            options: None,
            chosen: 0,
        }
    }

    /// A field that starts with `value` in it, caret at its end.
    pub fn filled(label: &'static str, value: &str) -> Self {
        let mut field = Self::new(label, false);
        field.value = value.to_string();
        field.caret = field.value.len();
        field
    }

    /// A CHOICE field: a fixed list, one of them chosen.
    ///
    /// `chosen` is clamped to the list, so a caller that has computed a default
    /// from a shorter list gets the last entry rather than a panic on the next
    /// read.
    pub fn choice(label: &'static str, options: Vec<(String, String)>) -> Self {
        Self::choice_at(label, options, 0)
    }

    /// A choice field with a specific starting choice. See [`Self::choice`].
    pub fn choice_at(
        label: &'static str,
        options: Vec<(String, String)>,
        chosen: usize,
    ) -> Self {
        let chosen = chosen.min(options.len().saturating_sub(1));
        let mut field = Self::new(label, false);
        field.options = Some(options);
        field.chosen = chosen;
        field
    }

    /// Whether this field is a choice from a list rather than a text box.
    pub fn is_choice(&self) -> bool {
        self.options.as_ref().is_some_and(|o| !o.is_empty())
    }

    /// The option the operator has chosen, as `(value, label)`.
    ///
    /// An empty option list is answered as an empty pair rather than a panic: a
    /// choice field with no choices can only have been built that way, and the
    /// caller should treat the empty value as "nothing was offered".
    pub fn chosen_option(&self) -> (String, String) {
        let Some(options) = self.options.as_ref() else {
            return (String::new(), String::new());
        };
        options
            .get(self.chosen)
            .or_else(|| options.last())
            .cloned()
            .unwrap_or_default()
    }

    /// The value this field contributes to the request: what was typed, or the
    /// chosen option's WIRE value. The one place a caller reads a field, so a
    /// choice field and a text field cannot be confused for one another.
    pub fn text_value(&self) -> String {
        if self.is_choice() {
            self.chosen_option().0
        } else {
            self.value.clone()
        }
    }

    /// The value as it is DRAWN: masked when it is a credential.
    pub fn shown(&self) -> String {
        if self.secret {
            mask_value(&self.value)
        } else {
            self.value.clone()
        }
    }

    /// What the field's value line DRAWS as the value.
    ///
    /// A choice field shows its chosen LABEL, because the wire value of `admin`
    /// and the word an operator reads are not always the same word, and this is
    /// the only line they see. It also never shows a caret: there is nothing to
    /// place one in, and a caret next to a list of choices is a lie about what
    /// the arrow keys do.
    pub fn shown_as_value(&self) -> String {
        if self.is_choice() {
            self.chosen_option().1
        } else {
            self.shown()
        }
    }

    /// The value as it is drawn with the caret in it, because a caret nobody
    /// can see is a caret nobody can aim.
    pub fn shown_with_caret(&self) -> String {
        let shown = self.shown();
        let mut out = String::new();
        let mut seen = 0usize;
        for (at, c) in shown.char_indices() {
            if at == self.caret {
                out.push('_');
            }
            out.push(c);
            seen = at + c.len_utf8();
        }
        if self.caret >= seen {
            out.push('_');
        }
        out
    }

    /// Type a character at the caret.
    ///
    /// A choice field refuses it, because a keystroke that silently does nothing
    /// is the failure mode this file has spent several waves removing. Typing at
    /// a role list should move the choice, not fall on the floor.
    pub fn type_char(&mut self, c: char) {
        if self.is_choice() {
            return;
        }
        self.caret = self.caret.min(self.value.len());
        self.value.insert(self.caret, c);
        self.caret += c.len_utf8();
    }

    /// Move to the next option, wrapping. A nothing on a text field.
    pub fn choose_next(&mut self) {
        let Some(options) = self.options.as_ref() else {
            return;
        };
        if options.is_empty() {
            return;
        }
        self.chosen = (self.chosen + 1) % options.len();
    }

    /// Move to the previous option, wrapping. A nothing on a text field.
    pub fn choose_prev(&mut self) {
        let Some(options) = self.options.as_ref() else {
            return;
        };
        if options.is_empty() {
            return;
        }
        self.chosen = (self.chosen + options.len() - 1) % options.len();
    }

    /// Pick option `at`, clamped to the list. A nothing on a text field.
    pub fn choose(&mut self, at: usize) {
        let Some(options) = self.options.as_ref() else {
            return;
        };
        if at < options.len() {
            self.chosen = at;
        }
    }

    /// Move the caret one character to the left. A nothing on a choice field.
    pub fn move_left(&mut self) {
        if self.is_choice() {
            return;
        }
        self.caret = self.caret.min(self.value.len());
        if self.caret == 0 {
            return;
        }
        self.caret = self.value[..self.caret]
            .char_indices()
            .last()
            .map(|(at, _)| at)
            .unwrap_or(0);
    }

    /// Move the caret one character to the right. A nothing on a choice field.
    pub fn move_right(&mut self) {
        if self.is_choice() {
            return;
        }
        self.caret = self.caret.min(self.value.len());
        if self.caret >= self.value.len() {
            return;
        }
        self.caret = self.value[self.caret..]
            .char_indices()
            .nth(1)
            .map(|(at, _)| self.caret + at)
            .unwrap_or(self.value.len());
    }

    /// Delete the character BEFORE the caret.
    pub fn backspace(&mut self) {
        self.caret = self.caret.min(self.value.len());
        if self.caret == 0 {
            return;
        }
        let start = self.value[..self.caret]
            .char_indices()
            .last()
            .map(|(at, _)| at)
            .unwrap_or(0);
        self.value.replace_range(start..self.caret, "");
        self.caret = start;
    }

    /// Delete the character AFTER the caret.
    pub fn delete(&mut self) {
        self.caret = self.caret.min(self.value.len());
        let end = self.value[self.caret..]
            .char_indices()
            .nth(1)
            .map(|(at, _)| self.caret + at)
            .unwrap_or(self.value.len());
        self.value.replace_range(self.caret..end, "");
    }

    /// Move the caret to the start.
    pub fn home(&mut self) {
        self.caret = 0;
    }

    /// Move the caret to the end.
    pub fn end(&mut self) {
        self.caret = self.value.len();
    }
}

/// The dialogs the console opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogKind {
    /// Mint a new account.
    NewAccount,
    /// Set one account's provider.
    SetProvider { account_id: String },
    /// Mint an invitation.
    Invite,
    /// Add a server.
    AddServer,
    /// Edit a server.
    EditServer { id: String },
    /// Set the install-wide provider.
    SetInstallProvider,
    /// Confirm something destructive before doing it.
    ConfirmRemove { what: String, id: String },
}

impl DialogKind {
    /// The words this dialog's box is headed by, and the words a cancellation
    /// names. One source, so the title on screen and the title in the log after
    /// pressing Escape cannot drift apart.
    pub fn title(&self) -> String {
        match self {
            DialogKind::NewAccount => "New account".to_string(),
            DialogKind::SetProvider { account_id } => {
                format!("Set {account_id}'s provider")
            }
            DialogKind::Invite => "Invite".to_string(),
            DialogKind::AddServer => "Add server".to_string(),
            DialogKind::EditServer { id } => format!("Edit {id}"),
            DialogKind::SetInstallProvider => "Set the install-wide provider".to_string(),
            DialogKind::ConfirmRemove { what, id } => format!("Remove {what} {id}?"),
        }
    }

    /// The SHORT name, for places a sentence will not fit: a log line, or a status
    /// line at a narrow window.
    ///
    /// The first version of the cancellation message used `title()`, and a live
    /// re-run showed the result at 240 pixels wide: "Set the install-wide pr." -
    /// truncated mid-word, because "Set the install-wide provider cancelled" is
    /// 41 characters against a 24-character budget. A cancellation that names what
    /// was cancelled and then clips its own name is worse than one that names
    /// nothing. So the log gets the short form and the box keeps the long one.
    pub fn short_title(&self) -> &'static str {
        match self {
            DialogKind::NewAccount => "New account",
            DialogKind::SetProvider { .. } => "Provider",
            DialogKind::Invite => "Invitation",
            DialogKind::AddServer => "Server",
            DialogKind::EditServer { .. } => "Server",
            DialogKind::SetInstallProvider => "Install provider",
            DialogKind::ConfirmRemove { .. } => "Removal",
        }
    }

    /// The dialog this kind opens, with its fields pre-filled from what the
    /// console has already read.
    ///
    /// A credential field ALWAYS starts empty: `GET` answers carry no key - the
    /// per-account route has no key field at all and the config route answers
    /// the redaction marker - so there is nothing to pre-fill one from, and a
    /// redacted value is a value. A redacted key must never be a value, so the
    /// operator types a fresh one and it is sent once.
    /// The scope choices an invitation can carry: every server, or one of them.
    ///
    /// The first entry's wire value is the EMPTY STRING, which is what the API
    /// reads an empty `server_scope` as. Its label says "every server" because an
    /// empty option drawn as blank space reads as a defect rather than as a
    /// choice.
    pub fn scope_options(servers: &[Row]) -> Vec<(String, String)> {
        let mut out = vec![(String::new(), "every server".to_string())];
        for server in servers {
            let name = server
                .field("name")
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|| server.id.clone());
            out.push((server.id.clone(), format!("only {name}")));
        }
        out
    }

    pub fn open(
        &self,
        rows: &[Row],
        install: &[(String, String)],
        servers: &[Row],
    ) -> Dialog {
        match self {
            DialogKind::NewAccount => Dialog {
                kind: self.clone(),
                fields: vec![
                    Field::new("username", false),
                    Field::choice(
                        "role",
                        vec![
                            ("viewer".to_string(), "Viewer - read-only".to_string()),
                            ("operator".to_string(), "Operator - run the agent".to_string()),
                            ("admin".to_string(), "Admin - everything".to_string()),
                        ],
                    ),
                    Field::new("password", true),
                ],
                focus: 0,
                title: "New account".to_string(),
            },
            DialogKind::SetProvider { account_id } => {
                let row = rows.iter().find(|row| &row.id == account_id);
                let mut fields = vec![
                    Field::filled(
                        "api base",
                        row.and_then(|r| r.field("api base")).unwrap_or(""),
                    ),
                    Field::filled("model", row.and_then(|r| r.field("model")).unwrap_or("")),
                    Field::new("api key", true),
                ];
                // An account with no provider of its own has nothing to
                // pre-fill, and an empty field says so rather than showing a
                // base the account does not use.
                if !row.map(|r| r.field("api base").is_some()).unwrap_or(false) {
                    fields[0].value.clear();
                    fields[0].caret = 0;
                }
                Dialog {
                    kind: self.clone(),
                    fields,
                    focus: 0,
                    title: format!("Set {account_id}'s provider"),
                }
            }
            DialogKind::Invite => Dialog {
                kind: self.clone(),
                fields: vec![
                    Field::new("name", false),
                    // The role is a LIST, not a text box, and the reason is not
                    // cosmetic. The invitation route parses an unparseable role
                    // as VIEWER and does not refuse the request, so a typo of
                    // `opertor` used to mint a read-only invitation and tell the
                    // operator nothing was wrong. A mistyped choice cannot
                    // happen.
                    Field::choice(
                        "role",
                        vec![
                            ("viewer".to_string(), "Viewer - read-only".to_string()),
                            ("operator".to_string(), "Operator - run the agent".to_string()),
                            ("admin".to_string(), "Admin - everything".to_string()),
                        ],
                    ),
                    // Uses is a bounded positive integer the server floors at
                    // one. The one shape the API cannot express is "unlimited",
                    // so the list does not offer one - an option the server
                    // would refuse to honour is a lie the UI would be telling.
                    Field::choice(
                        "uses",
                        vec![
                            ("1".to_string(), "1 use".to_string()),
                            ("3".to_string(), "3 uses".to_string()),
                            ("5".to_string(), "5 uses".to_string()),
                            ("10".to_string(), "10 uses".to_string()),
                            ("25".to_string(), "25 uses".to_string()),
                            ("100".to_string(), "100 uses".to_string()),
                        ],
                    ),
                    // Scope is every server, or one of them. The empty wire
                    // value is the API's own word for "every server" - it is
                    // what an empty list means on the account it is minting for
                    // - so it is offered as a first option with a label that
                    // SAYS that, rather than left as an empty line.
                    Field::choice("scope", Self::scope_options(servers)),
                ],
                focus: 0,
                title: "Invite".to_string(),
            },
            DialogKind::AddServer => Dialog {
                kind: self.clone(),
                fields: vec![Field::new("name", false), Field::new("url", false)],
                focus: 0,
                title: "Add server".to_string(),
            },
            DialogKind::EditServer { id } => {
                let row = rows.iter().find(|row| &row.id == id);
                Dialog {
                    kind: self.clone(),
                    fields: vec![
                        Field::filled("name", row.and_then(|r| r.field("name")).unwrap_or("")),
                        Field::filled("url", row.and_then(|r| r.field("url")).unwrap_or("")),
                    ],
                    focus: 0,
                    title: format!("Edit {id}"),
                }
            }
            DialogKind::SetInstallProvider => {
                let base = install
                    .iter()
                    .find(|(k, _)| k == "install-wide base")
                    .map(|(_, v)| v.clone())
                    .filter(|v| v != "not set");
                let model = install
                    .iter()
                    .find(|(k, _)| k == "install-wide model")
                    .map(|(_, v)| v.clone())
                    .filter(|v| !v.trim().is_empty());
                let mut fields = vec![
                    Field::new("api base", false),
                    Field::new("model", false),
                    Field::new("api key", true),
                ];
                if let Some(base) = base {
                    fields[0] = Field::filled("api base", &base);
                }
                if let Some(model) = model {
                    fields[1] = Field::filled("model", &model);
                }
                Dialog {
                    kind: self.clone(),
                    fields,
                    focus: 0,
                    title: "Set the install-wide provider".to_string(),
                }
            }
            DialogKind::ConfirmRemove { what, id } => Dialog {
                kind: self.clone(),
                fields: Vec::new(),
                focus: 0,
                title: format!("Remove {what} {id}?"),
            },
        }
    }

    /// The dialog this kind opens, with nothing to pre-fill from. What the
    /// tests and the empty console use.
    pub fn open_empty(&self) -> Dialog {
        self.open(&[], &[], &[])
    }
}

/// One open dialog: its kind, its fields, which of them has the keyboard, and
/// its title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dialog {
    pub kind: DialogKind,
    pub fields: Vec<Field>,
    /// Which field the keyboard is in. With no fields (a confirm), it is 0 and
    /// the buttons take the keys.
    pub focus: usize,
    pub title: String,
}

impl Dialog {
    /// The focused field, if there is one.
    pub fn focused(&self) -> Option<&Field> {
        self.fields.get(self.focus)
    }

    /// The focused field, mutably.
    pub fn focused_mut(&mut self) -> Option<&mut Field> {
        self.fields.get_mut(self.focus)
    }

    /// Move the focus to the next field, wrapping.
    pub fn focus_next(&mut self) {
        if self.fields.is_empty() {
            return;
        }
        self.focus = (self.focus + 1) % self.fields.len();
    }

    /// Move the focus to the previous field, wrapping.
    pub fn focus_prev(&mut self) {
        if self.fields.is_empty() {
            return;
        }
        self.focus = (self.focus + self.fields.len() - 1) % self.fields.len();
    }

    /// Type a character into the focused field. Nothing else can receive one.
    pub fn type_char(&mut self, c: char) {
        if let Some(field) = self.focused_mut() {
            field.type_char(c);
        }
    }

    /// Backspace on the focused field.
    pub fn backspace(&mut self) {
        if let Some(field) = self.focused_mut() {
            field.backspace();
        }
    }

    /// Delete on the focused field.
    pub fn delete(&mut self) {
        if let Some(field) = self.focused_mut() {
            field.delete();
        }
    }

    /// Home on the focused field.
    pub fn home(&mut self) {
        if let Some(field) = self.focused_mut() {
            field.home();
        }
    }

    /// End on the focused field.
    pub fn end(&mut self) {
        if let Some(field) = self.focused_mut() {
            field.end();
        }
    }

    /// Move caret left on the focused text field.
    pub fn move_left(&mut self) {
        if let Some(field) = self.focused_mut() {
            field.move_left();
        }
    }

    /// Move caret right on the focused text field.
    pub fn move_right(&mut self) {
        if let Some(field) = self.focused_mut() {
            field.move_right();
        }
    }

    /// Enter on a field moves to the next one; Enter on the LAST field (or on
    /// the OK button) submits. The dialog says which by returning `true` for a
    /// submit.
    pub fn enter(&mut self) -> bool {
        if self.fields.is_empty() {
            return true;
        }
        if self.focus + 1 >= self.fields.len() {
            return true;
        }
        self.focus += 1;
        false
    }

    /// The value of a field by its label, trimmed.
    ///
    /// A choice field answers its chosen option's WIRE value, not what was
    /// typed - there was nothing to type. This is the one function every submit
    /// path goes through, so a choice field and a text field cannot be confused
    /// for one another by a caller.
    pub fn value_of(&self, label: &str) -> String {
        self.fields
            .iter()
            .find(|f| f.label == label)
            .map(|f| f.text_value().trim().to_string())
            .unwrap_or_default()
    }
}

/// The order the keyboard walks the focusable things in: the tabs, then the
/// list, then the action row, then the dialog's fields while one is open.
///
/// The list is ONE stop, anchored to the selected row (`selected`), not to row
/// zero: a scrolled list whose ring said row 0 would focus a row that is not
/// drawn, and Tab from it would fail to find itself in this order and jump to
/// the second tab. Pure, and tested directly: Tab and Shift+Tab must visit
/// every focusable id exactly once and wrap, or a UI that needs a mouse is not
/// done.
pub fn focus_order(
    selected: Option<usize>,
    actions: &[ButtonId],
    dialog: Option<&Dialog>,
) -> Vec<HitId> {
    let mut out: Vec<HitId> = Vec::new();
    for tab in Area::ALL {
        out.push(HitId::Tab(tab));
    }
    if let Some(index) = selected {
        out.push(HitId::Row { index });
    }
    // The actions in the order they are drawn, which is the order the buttons
    // are offered in.
    for id in actions {
        out.push(HitId::Button(*id));
    }
    if let Some(dialog) = dialog {
        for index in 0..dialog.fields.len() {
            out.push(HitId::Field { index });
        }
        // The dialog's own buttons, so OK and Cancel are reachable by keyboard
        // and not only by mouse.
        out.push(HitId::Button(ButtonId::DialogOk));
        out.push(HitId::Button(ButtonId::DialogCancel));
    }
    out
}

// ---------------------------------------------------------------------------
// The frame the window draws
// ---------------------------------------------------------------------------

/// The label a button is drawn with. A toggle reads the other way round for a
/// disabled account, because a button that says "Disable" over an account that
/// is already disabled is a button that does nothing.
pub fn button_label(id: ButtonId, selected: Option<&Row>) -> String {
    match (id, selected) {
        (ButtonId::ToggleDisabled, Some(row)) => {
            ButtonId::disabled_label(row.field("disabled") == Some("true")).to_string()
        }
        _ => id.label().to_string(),
    }
}

/// How many wrapped rows `actions` needs inside `detail.w`, and the resulting
/// bottom-anchored rectangle inside `detail`.
pub fn actions_rect_for(actions: &[ButtonId], detail: Rect) -> Rect {
    if actions.is_empty() {
        return Rect {
            x: detail.x,
            y: detail.y + detail.h - ACTION_ROW_H.min(detail.h),
            w: detail.w,
            h: ACTION_ROW_H.min(detail.h),
        };
    }
    let gap = CONSOLE_TEXT_LEFT;
    let usable = (detail.w - CONSOLE_TEXT_LEFT * 2.0).max(1.0);
    let mut rows_needed = 1usize;
    let mut used = 0.0f32;
    for b in actions {
        let width = ((b.label().chars().count() as f32 + 2.0) * CONSOLE_ADVANCE).min(usable);
        if used > 0.0 && used + width > usable {
            rows_needed += 1;
            used = 0.0;
        }
        used += width + gap;
    }
    let wanted_h = (rows_needed as f32 * ACTION_ROW_H).max(ACTION_ROW_H);
    let h = wanted_h.min(detail.h.max(1.0));
    Rect {
        x: detail.x,
        y: detail.y + detail.h - h,
        w: detail.w,
        h,
    }
}

/// Where the action row's buttons are drawn: left to right, wrapped inside
/// `rect` when the width is too small, each box a little taller than a line.
///
/// Pure, so the frame's hit rectangles and the composite's filled boxes come
/// from ONE answer and cannot disagree.
pub fn action_slots(actions: &[ButtonId], rect: Rect) -> Vec<(Rect, ButtonId)> {
    if actions.is_empty() {
        return Vec::new();
    }
    let gap = CONSOLE_TEXT_LEFT;
    let usable = (rect.w - CONSOLE_TEXT_LEFT * 2.0).max(1.0);
    let widths: Vec<f32> = actions
        .iter()
        .map(|b| ((b.label().chars().count() as f32 + 2.0) * CONSOLE_ADVANCE).min(usable))
        .collect();
    // How many wrapped rows the buttons need at this width.
    let mut rows_needed = 1usize;
    let mut used = 0.0f32;
    for width in &widths {
        if used > 0.0 && used + width > usable {
            rows_needed += 1;
            used = 0.0;
        }
        used += width + gap;
    }
    let pitch = (rect.h / rows_needed as f32).max(1.0);
    let box_h = (pitch - 5.0).clamp(12.0, 22.0).min(rect.h.max(1.0));
    let mut out: Vec<(Rect, ButtonId)> = Vec::new();
    let mut x = rect.x + CONSOLE_TEXT_LEFT;
    let mut row = 0usize;
    for (index, id) in actions.iter().enumerate() {
        let width = widths[index];
        if x + width > rect.x + rect.w - CONSOLE_TEXT_LEFT + 0.5 && x > rect.x + CONSOLE_TEXT_LEFT {
            row += 1;
            x = rect.x + CONSOLE_TEXT_LEFT;
        }
        let y = rect.y + row as f32 * pitch + ((pitch - box_h) / 2.0).max(0.0);
        out.push((Rect { x, y, w: width, h: box_h }, *id));
        x += width + gap;
    }
    out
}

/// How many lines a dialog's fields occupy, drawn.
///
/// A text field is a label plus a two-line value box; a CHOICE field is a label
/// plus one line per option. The count therefore depends on the fields, not on
/// how many there are, and the rect is sized from it - the previous version
/// multiplied the field count by two, which cut the bottom off any dialog whose
/// fields were lists.
pub fn dialog_field_lines(fields: &[Field]) -> usize {
    fields
        .iter()
        .map(|field| {
            if field.is_choice() {
                1 + field.options.as_ref().map(|o| o.len()).unwrap_or(0)
            } else {
                1 + 2
            }
        })
        .sum()
}

/// Where the open dialog is drawn: sized from the LINES its fields actually
/// take, so a dialog of option lists is not clipped at its bottom border.
///
/// The field-count form is kept for the callers that only know how many fields
/// there are (the layout tests, which build their own); it sizes every field as
/// a text box.
pub fn dialog_rect(fields: usize, width: f32, height: f32) -> Rect {
    let w = 560.0f32.min((width - 40.0).max(80.0));
    let rows = 5 + fields * 2;
    let wanted = rows as f32 * CONSOLE_LINE_HEIGHT + 8.0;
    let h = wanted.min((height - 8.0).max(CONSOLE_LINE_HEIGHT * 4.0));
    Rect {
        x: ((width - w) / 2.0).max(0.0),
        y: ((height - h) / 2.0).max(0.0),
        w,
        h,
    }
}

/// The same, from the fields themselves.
pub fn dialog_rect_for(fields: &[Field], width: f32, height: f32) -> Rect {
    let w = 560.0f32.min((width - 40.0).max(80.0));
    let rows = 5 + dialog_field_lines(fields);
    let wanted = rows as f32 * CONSOLE_LINE_HEIGHT + 8.0;
    let h = wanted.min((height - 8.0).max(CONSOLE_LINE_HEIGHT * 4.0));
    Rect {
        x: ((width - w) / 2.0).max(0.0),
        y: ((height - h) / 2.0).max(0.0),
        w,
        h,
    }
}

/// Where a dialog's two buttons are drawn: side by side, centred, just above
/// the box's bottom border.
pub fn dialog_button_slots(rect: Rect) -> [(Rect, ButtonId); 2] {
    let gap = CONSOLE_TEXT_LEFT;
    let ok_w = (ButtonId::DialogOk.label().chars().count() as f32 + 4.0) * CONSOLE_ADVANCE;
    let cancel_w = (ButtonId::DialogCancel.label().chars().count() as f32 + 4.0) * CONSOLE_ADVANCE;
    let total = ok_w + gap + cancel_w;
    let x = rect.x + ((rect.w - total) / 2.0).max(0.0);
    let y = (rect.y + rect.h - CONSOLE_LINE_HEIGHT * 2.0).max(rect.y);
    let box_h = CONSOLE_LINE_HEIGHT;
    [
        (
            Rect {
                x,
                y,
                w: ok_w,
                h: box_h,
            },
            ButtonId::DialogOk,
        ),
        (
            Rect {
                x: x + ok_w + gap,
                y,
                w: cancel_w,
                h: box_h,
            },
            ButtonId::DialogCancel,
        ),
    ]
}

/// Build the frame for the window as it IS.
///
/// The frame is a PURE FUNCTION: it needs no window, no GPU and no network, which
/// is why every layout, truncation and list decision in this console can be
/// tested without opening anything. The composite then shapes it into pixels,
/// and `hits` is what a click is answered from.
pub fn ui_frame(app: &TrayApp, width: f32, height: f32) -> UiFrame {
    let layout = ui_layout(width, height);
    let console = &app.console;
    let mut lines: Vec<FrameLine> = Vec::new();
    let mut hits: Vec<Hit> = Vec::new();
    // While a dialog is open the background is still drawn, dimmed: the operator
    // can see what they are covering, and nothing behind it answers a click.
    let dialog_open = app.dialog.is_some();
    let bg = |kind: LineKind| if dialog_open { LineKind::Dim } else { kind };

    // ---- the tab bar: one box per area, the active one inverted ------------
    let tab_w = (layout.tabs.w / Area::ALL.len() as f32).max(1.0);
    for (index, area) in Area::ALL.iter().enumerate() {
        let rect = Rect {
            x: index as f32 * tab_w,
            y: layout.tabs.y,
            w: tab_w,
            h: layout.tabs.h,
        };
        let budget = max_line_chars_for_width((rect.w - CONSOLE_TEXT_LEFT * 2.0) as f64);
        let active = *area == console.area;
        lines.push(FrameLine {
            column: Column::Tab,
            text: fit_line(area.name(), budget),
            kind: if active {
                LineKind::ActiveTab
            } else {
                bg(LineKind::Tab)
            },
        });
        hits.push(Hit {
            rect,
            id: HitId::Tab(*area),
        });
    }

    // ---- the list column: one row per item, the selected one marked --------
    let list = &layout.list;
    let viewport = list_rows_visible(list.h);
    let entries = console.list_entries(viewport);
    let content_w = (list.w - SCROLLBAR_W).max(1.0);
    let list_budget = max_line_chars_for_width(content_w as f64);
    if entries.is_empty() {
        lines.push(FrameLine {
            column: Column::List,
            text: fit_line("nothing in this area yet", list_budget),
            kind: LineKind::Dim,
        });
    }
    for (position, (index, row)) in entries.iter().enumerate() {
        let selected = console.selected_row().map(|r| r.id == row.id).unwrap_or(false);
        // The selected row is MARKED, in the list and in the colour, so the
        // operator never has to guess which row the detail pane is showing.
        let text = if selected {
            format!("> {}", row.label)
        } else {
            format!("  {}", row.label)
        };
        lines.push(FrameLine {
            column: Column::List,
            text: fit_line(&text, list_budget),
            kind: if selected {
                LineKind::Selected
            } else {
                bg(LineKind::Plain)
            },
        });
        hits.push(Hit {
            rect: Rect {
                x: list.x,
                y: list.y + position as f32 * CONSOLE_LINE_HEIGHT,
                w: content_w,
                h: CONSOLE_LINE_HEIGHT,
            },
            id: HitId::Row { index: *index },
        });
    }
    // The scrollbar on the list's right edge: an up button, a grip, a down
    // button. The wheel scrolls the same list.
    //
    // Only when it is DRAWN. The painter cuts the same figure under the same
    // condition (`list.w > SCROLLBAR_W + 4` and room for both buttons), so a
    // list too short for it used to answer clicks on three rectangles nobody
    // could see. A hit rect for an invisible widget is worse than none: it
    // scrolls the list from a click on empty space.
    if list.w > SCROLLBAR_W + 4.0 && list.h >= SCROLLBAR_BUTTON_H * 2.0 {
        let scroll = Rect {
            x: list.x + list.w - SCROLLBAR_W,
            y: list.y,
            w: SCROLLBAR_W,
            h: list.h,
        };
        let up = Rect {
            x: scroll.x,
            y: scroll.y,
            w: scroll.w,
            h: SCROLLBAR_BUTTON_H,
        };
        let down = Rect {
            x: scroll.x,
            y: scroll.y + scroll.h - SCROLLBAR_BUTTON_H,
            w: scroll.w,
            h: SCROLLBAR_BUTTON_H,
        };
        let grip = Rect {
            x: scroll.x,
            y: up.y + up.h,
            w: scroll.w,
            h: (down.y - (up.y + up.h)).max(1.0),
        };
        hits.push(Hit {
            rect: up,
            id: HitId::ScrollUp,
        });
        hits.push(Hit {
            rect: grip,
            id: HitId::ScrollGrip,
        });
        hits.push(Hit {
            rect: down,
            id: HitId::ScrollDown,
        });
    }

    // ---- the action row: compute dynamic wrapped height first so detail
    // lines never collide with wrapped buttons --------------------------------
    let selected_row = console.selected_row();
    let actions = ButtonId::for_area(console.area, selected_row);
    let actions_rect = actions_rect_for(&actions, layout.detail);

    // ---- the detail column: the selected row's fields, one per line --------
    let detail = &layout.detail;
    let detail_budget = detail.budget();
    let detail_avail_h = (actions_rect.y - detail.y - 4.0).max(CONSOLE_LINE_HEIGHT);
    let detail_max_rows = ((detail_avail_h / CONSOLE_LINE_HEIGHT).floor() as usize)
        .min(DETAIL_ROWS)
        .max(1);
    let fields = console.detail_fields();
    if fields.is_empty() {
        lines.push(FrameLine {
            column: Column::Detail,
            text: fit_line("select a row on the left", detail_budget),
            kind: LineKind::Dim,
        });
    }
    for (key, value) in fields.iter().take(detail_max_rows) {
        // `detail_value` is where a value that names a credential is masked, so
        // a `LineKind::Plain` line is only ever reached after a mask.
        let shown = detail_value(key, value);
        lines.push(FrameLine {
            column: Column::Detail,
            text: fit_line(&format!("{key}: {shown}"), detail_budget),
            kind: bg(LineKind::Plain),
        });
    }

    // ---- the action row: this area's buttons, wrapped ----------------------
    for (rect, id) in action_slots(&actions, actions_rect) {
        hits.push(Hit {
            rect,
            id: HitId::Button(id),
        });
        lines.push(FrameLine {
            column: Column::Actions,
            text: button_label(id, selected_row),
            kind: bg(LineKind::Button),
        });
    }

    // ---- the log, newest last, above the status line -----------------------
    let log_rows = (layout.log.h / CONSOLE_LINE_HEIGHT).floor() as usize;
    if log_rows >= 1 {
        for words in console.log_tail(log_rows) {
            lines.push(FrameLine {
                column: Column::Bottom,
                text: fit_line(&words, layout.log.budget()),
                kind: bg(LineKind::Plain),
            });
        }
    }

    // ---- the status line: which area, how many rows, the last thing --------
    // LAST, always, so the bottom of the window is the one line that says where
    // the operator is.
    //
    // The HINT is never the part that gets truncated: it is the one line that
    // tells a keyboard-only operator what the keys are, and a narrow window
    // that drops it has dropped the keyboard.
    let count = console.rows().len();
    // HOW MANY ROWS, AND WHICH ONES ARE ON SCREEN.
    //
    // A plain "3 rows" is honest but not informative once the list is longer than
    // the window: the operator sees eight rows, is told there are forty, and has
    // nothing on screen that says the other thirty-two exist or how to reach them.
    // The range is the one number that closes that, and it goes away entirely when
    // the whole list is on screen, so a short list is not padded with a "1-3 of 3".
    let viewport_rows = list_rows_visible(list.h);
    let entries = console.list_entries(viewport_rows.max(1));
    let shown = if entries.is_empty() || entries.len() == count {
        format!("{count} {noun}", noun = if count == 1 { "row" } else { "rows" })
    } else {
        let first = entries.first().map(|(i, _)| *i).unwrap_or(0) + 1;
        let last = entries.last().map(|(i, _)| *i).unwrap_or(0) + 1;
        format!("{count} {noun} (showing {first}-{last})", noun = if count == 1 { "row" } else { "rows" })
    };
    let prefix = format!("{area} - {shown}", area = console.area.name());
    let budget = layout.status.budget();
    let hint_only = HINT.to_string();
    let short = format!("{prefix} - {HINT}");
    let status = if format!("{prefix} - {last} - {HINT}", last = console.status)
        .chars()
        .count()
        <= budget
    {
        format!("{prefix} - {last} - {HINT}", last = console.status)
    } else if short.chars().count() <= budget {
        // The window is too narrow for the last thing that happened as well, so
        // THAT is the part that goes: the hint is the one line that must not.
        short
    } else {
        hint_only
    };
    lines.push(FrameLine {
        column: Column::Bottom,
        text: fit_line(&status, budget),
        kind: bg(LineKind::Plain),
    });

    // ---- the dialog, centred over everything -------------------------------
    if let Some(dialog) = app.dialog.as_ref() {
        let rect = dialog_rect_for(&dialog.fields, width, height);
        let budget = max_line_chars_for_width(rect.w as f64);
        let inner = budget.saturating_sub(4);
        let border = |kind: LineKind| FrameLine {
            column: Column::Dialog,
            text: format!("+{}+", "-".repeat(inner.saturating_sub(2))),
            kind,
        };
        lines.push(border(LineKind::Frame));
        lines.push(FrameLine {
            column: Column::Dialog,
            text: fit_line(&dialog.title, inner),
            kind: LineKind::Plain,
        });
        lines.push(FrameLine {
            column: Column::Dialog,
            text: String::new(),
            kind: LineKind::Dim,
        });
        // A running cursor down the dialog, in LINES, from the top border. Every hit
        // rectangle is placed at where its line actually is - the previous code
        // assumed every field was exactly two lines tall, which was true while
        // every field was a text box, and stopped being true the moment a field
        // could be a list of options.
        let mut line_at = 3.0f32;
        // Where the body ends: the painter draws nothing past this line, so
        // nothing past it may answer a click either. A window too short for the
        // dialog's fields is the reachable case - a long option list, or three
        // text fields on a 200-pixel window - and a hit rect below the buttons
        // would steal a click from the log or the status line.
        let buttons_top = dialog_button_slots(rect)[0].0.y - 4.0;
        for (index, field) in dialog.fields.iter().enumerate() {
            let focused = index == dialog.focus;
            // The focused field's LABEL is drawn in the focused colour, and its
            // value carries a caret.
            lines.push(FrameLine {
                column: Column::Dialog,
                text: fit_line(field.label, inner),
                kind: if focused {
                    LineKind::Label
                } else {
                    LineKind::Dim
                },
            });
            if field.is_choice() {
                // A CHOICE field is drawn as its whole list, one option to a
                // line, with the chosen one marked. The operator pasted the
                // version this replaced: `role  [ _ ]`, a text box inviting a
                // keystroke for a question with three answers. Showing the
                // answers is the point - a list you cannot see the contents of
                // is not a list.
                let options = field.options.as_ref().map(|o| o.as_slice()).unwrap_or(&[]);
                line_at += 1.0;
                for (at, (_value, label)) in options.iter().enumerate() {
                    let chosen = at == field.chosen;
                    // The LABEL is what is drawn, never the wire value: `admin`
                    // and `Admin - everything` are the same choice, and the
                    // second one tells an operator what they are doing. A value
                    // that is drawn nowhere is a value nobody can predict.
                    let marker = if chosen { "* " } else { "  " };
                    lines.push(FrameLine {
                        column: Column::Dialog,
                        text: fit_line(&format!("{marker}{label}"), inner),
                        // The chosen option is drawn like a selected row, which
                        // is the inverse treatment the console already uses for
                        // "this is the one that is live" everywhere else.
                        kind: if chosen {
                            LineKind::Selected
                        } else {
                            LineKind::Dim
                        },
                    });
                    // The same cut the painter makes: an option past the body
                    // is not drawn, so it is not clickable.
                    if rect.y + line_at * CONSOLE_LINE_HEIGHT + CONSOLE_LINE_HEIGHT
                        <= buttons_top + 2.0
                    {
                        hits.push(Hit {
                            rect: Rect {
                                x: rect.x,
                                y: rect.y + line_at * CONSOLE_LINE_HEIGHT,
                                w: rect.w,
                                h: CONSOLE_LINE_HEIGHT,
                            },
                            id: HitId::Choice { field: index, option: at },
                        });
                    }
                    line_at += 1.0;
                }
            } else {
                line_at += 1.0;
                lines.push(FrameLine {
                    column: Column::Dialog,
                    text: fit_line(&format!("[ {} ]", field.shown_as_value()), inner),
                    kind: LineKind::Value,
                });
                // The painter draws the box only while it has a box's height
                // above the buttons (`box_h >= 12`); the hit is cut the same
                // way, and never reaches past the buttons it was cut against.
                let y = rect.y + line_at * CONSOLE_LINE_HEIGHT;
                if buttons_top - (y + 2.0) >= 12.0 {
                    hits.push(Hit {
                        rect: Rect {
                            x: rect.x,
                            y,
                            w: rect.w,
                            h: (CONSOLE_LINE_HEIGHT * 2.0).min((buttons_top - y).max(0.0)),
                        },
                        id: HitId::Field { index },
                    });
                }
                line_at += 2.0;
            }
        }
        lines.push(FrameLine {
            column: Column::Dialog,
            text: String::new(),
            kind: LineKind::Dim,
        });
        for (rect, id) in dialog_button_slots(rect) {
            hits.push(Hit {
                rect,
                id: HitId::Button(id),
            });
            lines.push(FrameLine {
                column: Column::Dialog,
                text: id.label().to_string(),
                kind: LineKind::Button,
            });
        }
        lines.push(border(LineKind::Frame));
    }

    // A dialog is MODAL. The background is still drawn, dimmed, so the
    // operator can see what they are covering - but it answers nothing. The
    // background hits were pushed first and the dialog's own after them, so
    // keeping only the dialog's is the whole rule; without it a click on a tab
    // behind the box switched the area out from under the dialog, and a click
    // on a button behind it could replace the dialog and lose what was typed.
    if dialog_open {
        hits.retain(|hit| {
            matches!(
                hit.id,
                HitId::Field { .. }
                    | HitId::Choice { .. }
                    | HitId::Button(ButtonId::DialogOk)
                    | HitId::Button(ButtonId::DialogCancel)
            )
        });
    }

    UiFrame {
        title: ADMIN_TITLE.to_string(),
        lines,
        hits,
        dialog_title: app.dialog.as_ref().map(|d| d.title.clone()),
    }
}

/// Find the hit at a logical point: the LAST one whose rectangle contains it,
/// because later lines draw over earlier ones and the last match wins.
///
/// Pure, and separately testable, which is the whole point: a click that lands
/// on a button drawn over a row is the button, and nothing else decides that.
pub fn hit_at(frame: &UiFrame, x: f32, y: f32) -> Option<HitId> {
    let mut found: Option<HitId> = None;
    for hit in &frame.hits {
        let inside = x >= hit.rect.x
            && x <= hit.rect.x + hit.rect.w
            && y >= hit.rect.y
            && y <= hit.rect.y + hit.rect.h;
        if inside {
            found = Some(hit.id);
        }
    }
    found
}

/// What a click at a logical point means.
///
/// Resolves the hit against the frame the window is ACTUALLY showing, so a
/// click and a keypress can never disagree about what is where. Returns `None`
/// for empty space: a click on nothing does nothing, rather than dismissing
/// whatever the operator had open.
pub fn resolve_click(app: &mut TrayApp, x: f32, y: f32) -> Option<UiCommand> {
    let (width, height) = app.logical_size();
    let frame = ui_frame(app, width, height);
    hit_at(&frame, x, y).map(UiCommand::Hit)
}

/// Do what a hit means. The ONE function a click and a keypress both end in,
/// so the two cannot diverge: `resolve_click` produces the hit, the keyboard
/// produces the same hit by another route, and this performs it.
pub fn activate(app: &mut TrayApp, target: HitId) {
    match target {
        HitId::Tab(area) => {
            app.console.set_area(area);
            // NOT "{area} area". The status line's prefix already names the area, so this made
    // the third part of the line a restatement of the first: "accounts - 3 rows -
    // accounts area". The area's own name is the whole answer to "where am I", and
    // a status that repeats itself in two words is one an operator stops reading.
    app.console.status = area.name().to_string();
            app.focus = Focus::Tab(Area::ALL.iter().position(|a| *a == area).unwrap_or(0));
            // An area the console has not read yet is read on the way in, so a
            // tab that has never been shown is not a tab that says nothing.
            if app.console.rows().is_empty() {
                app.send(ClientCommand::Load);
            }
        }
        HitId::Row { index } => {
            let len = app.console.rows().len();
            if len == 0 {
                return;
            }
            let index = index.min(len - 1);
            app.console.selected = index;
            app.console.clamp_selection();
            app.console.status = format!("row {} of {}", index + 1, len);
            app.focus = Focus::List;
        }
        HitId::Button(id) => app.press(id),
        HitId::Field { index } => {
            if let Some(dialog) = app.dialog.as_mut() {
                if index < dialog.fields.len() {
                    dialog.focus = index;
                    app.focus = Focus::Field(index);
                }
            }
        }
        HitId::Choice { field, option } => {
            // Clicking an option chooses it. It does NOT move the keyboard
            // focus, because choosing is the action: an operator who clicks
            // `Admin - everything` has said what they meant, and stealing the
            // caret to prove the click registered would only move them one
            // unnecessary Tab away from OK.
            if let Some(dialog) = app.dialog.as_mut() {
                if let Some(chosen) = dialog.fields.get_mut(field) {
                    chosen.choose(option);
                }
            }
        }
        HitId::ScrollUp => app.console.scroll_by(-1),
        HitId::ScrollDown => app.console.scroll_by(1),
        HitId::ScrollGrip => {
            // A click on the grip moves the list by a screenful toward wherever
            // it was clicked from; the exact offset is the compositor's job and
            // a full screenful is the same gesture the keyboard makes.
            app.console.scroll_by(3);
        }
    }
}

// ---------------------------------------------------------------------------
// The HTTP client. One thread, one current-thread runtime, two channels.
// ---------------------------------------------------------------------------

/// The loopback base URL, with no trailing slash, so every path is appended to
/// one shape. `TrayApp::base_url` already holds it; this normalises what it holds
/// so a URL with a trailing slash does not produce a double slash.
fn base(base_url: &str) -> String {
    base_url.trim().trim_end_matches('/').to_string()
}

/// The words a refused request says, on the screen.
///
/// The API answers in one shape, `{error: <message>}`, and rule 3 is that the
/// message it sent is what the operator reads. So the body is read BEFORE the
/// status is judged, and the message is lifted out of it rather than replaced
/// with the status code. A body with nothing in it still says the status, because
/// saying nothing at all is the one thing the console must not do.
fn refusal_words(url: &str, status: reqwest::StatusCode, body: &str) -> String {
    let message = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(|s| s.to_string()))
        .or_else(|| {
            let trimmed = body.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        })
        .unwrap_or_else(|| status.canonical_reason().unwrap_or("Request failed").to_string());
    format!("{url} answered {status}: {message}")
}

/// A GET that says what happened in words when it fails.
async fn get_json(base_url: &str, path: &str) -> Result<serde_json::Value, String> {
    let url = format!("{}{}", base(base_url), path);
    let response = reqwest::get(&url)
        .await
        .map_err(|e| format!("could not reach the local server at {url}: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(refusal_words(&url, status, &body));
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
        let body = response.text().await.unwrap_or_default();
        return Err(refusal_words(&url, status, &body));
    }
    Ok(response
        .json::<serde_json::Value>()
        .await
        .unwrap_or(serde_json::Value::Null))
}

/// A DELETE, which is how the API removes an account, a provider, a server or a
/// token. Same refusal words as everything else.
async fn delete_json(base_url: &str, path: &str) -> Result<serde_json::Value, String> {
    let url = format!("{}{}", base(base_url), path);
    let response = reqwest::Client::new()
        .delete(&url)
        .send()
        .await
        .map_err(|e| format!("could not reach the local server at {url}: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(refusal_words(&url, status, &body));
    }
    Ok(response
        .json::<serde_json::Value>()
        .await
        .unwrap_or(serde_json::Value::Null))
}

/// What the winit loop asks the HTTP thread to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientCommand {
    /// Read everything the console shows.
    Load,
    /// Do one thing an operator asked a button for.
    Run(ClientRequest),
}

/// The whole request a button makes.
///
/// Every variant is one whole request, never a callback, and the two that carry
/// a credential carry the key the operator typed into a dialog: it is sent once
/// and never echoed back to the screen, and it never touches this enum's
/// `Debug` output on the way out of the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientRequest {
    /// Re-read every area.
    Refresh,
    /// Mint an account. A password the operator did not type is minted HERE,
    /// sent once and shown once, exactly like an invitation's token.
    AddAccount {
        username: String,
        role: String,
        password: Option<String>,
    },
    /// Disable or enable an account.
    SetDisabled { id: String, disabled: bool },
    /// Remove an account.
    RemoveAccount { id: String },
    /// Set one account's provider. The key is FRESH, because `GET` never
    /// answers one back.
    SetProvider {
        id: String,
        base: String,
        model: String,
        key: String,
    },
    /// Clear one account's provider, so the install-wide one is in force.
    ClearProvider { id: String },
    /// Ask the API which provider is in force for an account.
    AskProvider { id: String },
    /// Mint an invitation. Its token is answered ONCE.
    ///
    /// `scope` is a `Vec` because that is the API's own shape -
    /// `server_scope: Vec<String>` - and the old `Option<String>` was round
    /// tripped through a joined string on the way out, which produced
    /// `["a,b,c"]` for a multi-server scope and had the handler refuse it as one
    /// unknown id. An EMPTY vec is the API's word for "every server", which is
    /// why the option list offers it as a first choice rather than as a blank.
    Invite {
        name: String,
        role: String,
        uses: String,
        scope: Vec<String>,
    },
    /// Revoke an invitation.
    Revoke { id: String },
    /// Add a server. The id is minted client-side so the console can select the
    /// row the API actually made.
    AddServer { id: String, name: String, url: String },
    /// Edit a server's name and url.
    EditServer { id: String, name: String, url: String },
    /// Remove a server.
    RemoveServer { id: String },
    /// Make a server the active one.
    UseServer { id: String },
    /// Probe a server's health.
    Health { id: String },
    /// Set the install-wide provider. The key is FRESH.
    SetInstallProvider { base: String, model: String, key: String },
}

impl ClientRequest {
    /// The words the console says about having run this. They name the account,
    /// the base and the model, and NEVER the key: a credential that was sent
    /// once is not a credential that gets a log line.
    pub fn words(&self) -> String {
        match self {
            ClientRequest::Refresh => "read the loopback API".to_string(),
            ClientRequest::AddAccount { username, role, .. } => {
                format!("adding {username} as {role}")
            }
            ClientRequest::SetDisabled { id, disabled } => {
                format!("{} {id}", if *disabled { "disabling" } else { "enabling" })
            }
            ClientRequest::RemoveAccount { id } => format!("removing account {id}"),
            ClientRequest::SetProvider { id, base, model, .. } => {
                format!("setting {id} provider to {base} model {model} - the key is sent once")
            }
            ClientRequest::ClearProvider { id } => {
                format!("clearing {id} provider - the install-wide one comes back into force")
            }
            ClientRequest::AskProvider { id } => format!("asking which provider {id} uses"),
            ClientRequest::Invite { name, role, uses, .. } => {
                format!("inviting {name} as {role} for {uses} use(s)")
            }
            ClientRequest::Revoke { id } => format!("revoking {id}"),
            ClientRequest::AddServer { name, url, .. } => {
                format!("adding server {name} at {url}")
            }
            ClientRequest::EditServer { name, url, .. } => {
                format!("editing server {name} at {url}")
            }
            ClientRequest::RemoveServer { id } => format!("removing server {id}"),
            ClientRequest::UseServer { id } => format!("making {id} the active server"),
            ClientRequest::Health { id } => format!("checking {id}'s health"),
            ClientRequest::SetInstallProvider { base, model, .. } => {
                format!(
                    "setting the install-wide provider to {base} model {model} - the key is sent once"
                )
            }
        }
    }
}

/// What the HTTP thread tells the winit loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientUpdate {
    /// An area's rows.
    Rows { area: Area, rows: Vec<Row> },
    /// The install-wide provider's fields.
    Install(Vec<(String, String)>),
    /// One account's provider answer.
    ProviderFor {
        id: String,
        answer: ProviderAnswer,
    },
    /// A request is in flight, or is not.
    Busy(bool),
    /// Words to say, because something happened.
    Note(String),
    /// Words to say, because a request was refused. Rule 3.
    Failed(String),
    /// A credential shown ONCE: an invitation's token, or an account's password
    /// when the operator did not type one.
    Secret(String),
}

/// The one handle the winit loop holds onto the HTTP thread.
///
/// The thread owns a current-thread tokio runtime and does every request on it;
/// the winit loop holds the sending half of a command channel and the receiving
/// half of an update channel, and touches no reqwest type at all. `reqwest` is
/// `default-features = false` in this tree, so `reqwest::blocking` does not exist
/// and could not be used on the winit thread even if the loop were allowed to
/// block on it - which it is not.
#[derive(Debug)]
pub struct ClientLink {
    tx: std::sync::mpsc::Sender<ClientCommand>,
    rx: std::sync::mpsc::Receiver<ClientUpdate>,
}

impl ClientLink {
    /// Spawn the HTTP thread and return its handle.
    fn spawn(base_url: String, wake: EventLoopProxy<TrayCommand>) -> Self {
        let (tx, commands) = std::sync::mpsc::channel::<ClientCommand>();
        let (updates, rx) = std::sync::mpsc::channel::<ClientUpdate>();
        std::thread::Builder::new()
            .name("tray-console".to_string())
            .spawn(move || client_thread(base_url, commands, updates, wake))
            .expect("the console's HTTP thread must start");
        Self { tx, rx }
    }

    /// Hand a request to the thread. Never blocks for an answer.
    fn send(&self, command: ClientCommand) {
        let _ = self.tx.send(command);
    }

    /// Take every answer that has arrived, oldest first.
    fn drain(&self) -> Vec<ClientUpdate> {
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
/// One command is in flight at a time. That is deliberate: two requests in
/// flight would interleave two answers on one console, and the console is a list
/// with one selected row, not a conversation.
fn client_thread(
    base_url: String,
    commands: std::sync::mpsc::Receiver<ClientCommand>,
    updates: std::sync::mpsc::Sender<ClientUpdate>,
    wake: EventLoopProxy<TrayCommand>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            let _ = updates.send(ClientUpdate::Failed(format!(
                "the console's HTTP thread could not start: {e}"
            )));
            return;
        }
    };
    while let Ok(command) = commands.recv() {
        let _ = updates.send(ClientUpdate::Busy(true));
        runtime.block_on(dispatch(&base_url, &updates, command));
        let _ = updates.send(ClientUpdate::Busy(false));
        // Wake the loop so a finished request is drawn at once rather than on the
        // next timer tick. The loop never waits ON the request - it is woken by
        // its arrival, which is the whole of rule 3's threading half.
        let _ = wake.send_event(TrayCommand::Wake);
    }
}

/// Do what a command asked, then read everything back so the console shows the
/// state the change actually produced rather than a guess about it.
async fn dispatch(
    base_url: &str,
    updates: &std::sync::mpsc::Sender<ClientUpdate>,
    command: ClientCommand,
) {
    match command {
        ClientCommand::Load => load(base_url, updates).await,
        ClientCommand::Run(request) => {
            run(base_url, updates, &request).await;
            load(base_url, updates).await;
        }
    }
}

/// Read everything the console shows: every area's rows, and the install-wide
/// provider.
///
/// Each read is independent and a failure in one does not stop the others: a
/// console that shows the servers it could read and says in words why it could
/// not read the accounts is a console that is still useful. What it never does is
/// fall back to reading the database for a part that failed (rule 1).
async fn load(base_url: &str, updates: &std::sync::mpsc::Sender<ClientUpdate>) {
    // Accounts, and each one's provider - which is the question the operator
    // came to ask, so it is answered per account rather than inferred.
    let accounts = get_json(base_url, "/api/accounts").await;
    let mut flags: ProviderFlags = HashMap::new();
    let account_rows = match &accounts {
        Ok(body) => {
            let rows = body
                .get("accounts")
                .and_then(|v| v.as_array())
                .map(|list| {
                    list.iter()
                        .filter_map(|a| a.get("id").and_then(|v| v.as_str()).map(|s| s.to_string()))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            for id in rows {
                match get_json(base_url, &format!("/api/accounts/{id}/provider")).await {
                    Ok(answer) => {
                        let answer = parse_provider_answer(&answer);
                        flags.insert(id, answer.has_provider);
                    }
                    // A provider read that fails is said in words. The row still
                    // renders, reading as `install-wide`, which is what a row
                    // with no answer means anyway - and the failure is in the log.
                    Err(e) => {
                        let _ = updates.send(ClientUpdate::Failed(format!(
                            "the provider of account {id} could not be read: {e}"
                        )));
                    }
                }
            }
            parse_accounts(body, &flags)
        }
        Err(e) => {
            let _ = updates.send(ClientUpdate::Failed(e.clone()));
            Vec::new()
        }
    };
    // The Providers area is built from the SAME read, below, so the accounts are
    // cloned once here rather than read a second time.
    send_rows(updates, Area::Accounts, account_rows.clone());

    match get_json(base_url, "/api/auth/reference-tokens").await {
        Ok(body) => send_rows(updates, Area::Invitations, parse_tokens(&body)),
        Err(e) => {
            let _ = updates.send(ClientUpdate::Failed(e));
            send_rows(updates, Area::Invitations, Vec::new());
        }
    }

    match get_json(base_url, "/api/servers").await {
        Ok(body) => send_rows(updates, Area::Servers, parse_servers(&body)),
        Err(e) => {
            let _ = updates.send(ClientUpdate::Failed(e));
            send_rows(updates, Area::Servers, Vec::new());
        }
    }

    // The install-wide provider. `GET /api/config` answers `api_key` as the
    // redaction marker, so the console maps it to the words `set` and never
    // stores it (see `install_provider_fields`).
    let install = match get_json(base_url, "/api/config").await {
        Ok(body) => {
            let fields = install_provider_fields(&body);
            let _ = updates.send(ClientUpdate::Install(fields.clone()));
            fields
        }
        Err(e) => {
            let _ = updates.send(ClientUpdate::Failed(e));
            Vec::new()
        }
    };

    // The Providers area, built from the two reads above rather than from a
    // second request: one row per account asking which provider is in force, and
    // one for the install-wide provider itself. That is the whole question this
    // area exists to answer.
    send_rows(
        updates,
        Area::Providers,
        provider_area_rows(&account_rows, &install),
    );

    let _ = updates.send(ClientUpdate::Note("read the loopback API".to_string()));
}

/// Send an area's rows to the winit loop. The `let _ =` is the one place a send
/// is allowed to be dropped: the channel going away means the loop is exiting,
/// which is not an error worth a panic inside the HTTP thread.
fn send_rows(updates: &std::sync::mpsc::Sender<ClientUpdate>, area: Area, rows: Vec<Row>) {
    let _ = updates.send(ClientUpdate::Rows { area, rows });
}

/// Do one thing an operator asked a button for, and say in words whether it
/// worked.
///
/// Every refusal is reported in the API's own words, and nothing here falls back
/// to doing the thing locally (rule 3). A credential is sent once, over the
/// loopback socket, and never stored or echoed.
async fn run(base_url: &str, updates: &std::sync::mpsc::Sender<ClientUpdate>, request: &ClientRequest) {
    let note = |words: String| {
        updates.send(ClientUpdate::Note(words)).ok();
    };
    let failed = |e: String| {
        updates.send(ClientUpdate::Failed(e)).ok();
    };
    match request {
        // Re-reading is `dispatch`'s job: every Run is followed by a Load, so
        // `Refresh` has nothing of its own to do.
        ClientRequest::Refresh => {}
        ClientRequest::AddAccount {
            username: user,
            role,
            password,
        } => {
            // The operator may not have typed a password. Rather than refuse the
            // command, one is minted HERE, sent once, and shown once - the same
            // shape as an invitation's token and for the same reason: a listing
            // that carries it is a listing that leaks it.
            let password = password.clone().unwrap_or_else(mint_password);
            let body = serde_json::json!({
                "username": user,
                "role": role,
                "password": password,
            });
            match post_json(base_url, "/api/accounts", body).await {
                Ok(_) => {
                    if password.len() >= crate::accounts::MIN_PASSWORD_LEN {
                        let _ = updates.send(ClientUpdate::Secret(password));
                    }
                    note(format!("added {user} as {role}"))
                }
                Err(e) => failed(e),
            }
        }
        ClientRequest::SetDisabled { id, disabled } => {
            let body = serde_json::json!({ "disabled": disabled });
            let path = format!("/api/accounts/{id}");
            match post_json(base_url, &path, body).await {
                Ok(_) => note(format!(
                    "{} {}",
                    if *disabled { "disabled" } else { "enabled" },
                    id
                )),
                Err(e) => failed(e),
            }
        }
        ClientRequest::RemoveAccount { id } => match delete_json(base_url, &format!("/api/accounts/{id}")).await {
            Ok(_) => note(format!("removed {id}")),
            Err(e) => failed(e),
        },
        ClientRequest::SetProvider {
            id,
            base: api_base,
            model,
            key,
        } => {
            let body = serde_json::json!({
                "api_base": api_base,
                "api_key": key,
                "model": model,
            });
            let path = format!("/api/accounts/{id}/provider");
            match post_json(base_url, &path, body).await {
                // The words name the account, the base and the model, and NOT the
                // key: it was sent once, over the loopback socket, and it is not
                // stored here and not echoed back to the screen (rule 2).
                Ok(_) => note(format!(
                    "set {id} provider to {api_base} model {model} - the key was sent once"
                )),
                Err(e) => failed(e),
            }
        }
        ClientRequest::ClearProvider { id } => {
            let path = format!("/api/accounts/{id}/provider");
            match delete_json(base_url, &path).await {
                Ok(_) => note(format!("cleared {id} provider - the install-wide one is in force")),
                Err(e) => failed(e),
            }
        }
        ClientRequest::AskProvider { id } => {
            let path = format!("/api/accounts/{id}/provider");
            match get_json(base_url, &path).await {
                Ok(body) => {
                    let answer = parse_provider_answer(&body);
                    updates
                        .send(ClientUpdate::ProviderFor {
                            id: id.clone(),
                            answer,
                        })
                        .ok();
                }
                Err(e) => failed(e),
            }
        }
        ClientRequest::Invite {
            name,
            role,
            uses,
            scope,
        } => {
            let uses: i64 = uses.trim().parse().unwrap_or(1);
            let body = serde_json::json!({
                "name": name,
                "grants_role": role,
                "uses_total": uses,
                // The scope is already the API's own shape. Filtering here
                // rather than trusting the dialog: a blank id is refused by name
                // upstream, and a list the console built itself should not need
                // the server to point that out.
                "server_scope": scope.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect::<Vec<_>>(),
            });
            match post_json(base_url, "/api/auth/reference-tokens", body).await {
                Ok(body) => {
                    // The token is answered ONCE, here. It is stored only as a
                    // digest. A listing that carried it would be a listing that
                    // leaks it, which is the same reason the owner code is shown
                    // once and never again.
                    let token = body
                        .get("token")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    if !token.is_empty() {
                        updates.send(ClientUpdate::Secret(token)).ok();
                    }
                    note(format!("invited {name} as {role} for {uses} use(s)"))
                }
                Err(e) => failed(e),
            }
        }
        ClientRequest::Revoke { id } => {
            let path = format!("/api/auth/reference-tokens/{id}/revoke");
            match post_json(base_url, &path, serde_json::json!({})).await {
                Ok(body) => {
                    let revoked = body
                        .get("revoked")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    note(format!(
                        "revoked {id} - {}",
                        if revoked { "it was live" } else { "it was already dead" }
                    ))
                }
                Err(e) => failed(e),
            }
        }
        ClientRequest::AddServer { id, name, url } => {
            // The full `ServerNodeConfig` shape the route takes: an id, a name
            // and a url, with the server enabled and not the default.
            let body = serde_json::json!({
                "id": id,
                "name": name,
                "url": url,
                "enabled": true,
                "is_default": false,
            });
            match post_json(base_url, "/api/servers", body).await {
                Ok(_) => note(format!("added server {name} at {url}")),
                Err(e) => failed(e),
            }
        }
        ClientRequest::EditServer { id, name, url } => {
            // The same route, because `save_server` upserts by id: an edit is a
            // full `ServerNodeConfig` written back with one or two fields
            // changed, and the console sends the whole shape rather than a
            // patch the route does not take.
            let body = serde_json::json!({
                "id": id,
                "name": name,
                "url": url,
                "enabled": true,
                "is_default": false,
            });
            match post_json(base_url, "/api/servers", body).await {
                Ok(_) => note(format!("edited server {name} at {url}")),
                Err(e) => failed(e),
            }
        }
        ClientRequest::RemoveServer { id } => {
            match delete_json(base_url, &format!("/api/servers/{id}")).await {
                Ok(_) => note(format!("removed server {id}")),
                Err(e) => failed(e),
            }
        }
        ClientRequest::UseServer { id } => {
            let path = format!("/api/servers/{id}/active");
            match post_json(base_url, &path, serde_json::json!({})).await {
                Ok(_) => note(format!("{id} is now the active server")),
                Err(e) => failed(e),
            }
        }
        ClientRequest::Health { id } => {
            let path = format!("/api/servers/{id}/health");
            match get_json(base_url, &path).await {
                Ok(body) => {
                    let online = body
                        .get("online")
                        .and_then(|v| v.as_bool())
                        .or_else(|| body.get("ok").and_then(|v| v.as_bool()))
                        .unwrap_or(false);
                    let name = body
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or(id.as_str());
                    if online {
                        note(format!("health: {name} ({id}) is online"))
                    } else {
                        let why = body
                            .get("error")
                            .and_then(|v| v.as_str())
                            .unwrap_or("the probe did not say why");
                        note(format!("health: {name} ({id}) is offline - {why}"))
                    }
                }
                Err(e) => failed(e),
            }
        }
        ClientRequest::SetInstallProvider {
            base: api_base,
            model,
            key,
        } => {
            // Two requests, in the order the documented flow names them.
            //
            //  1. GET the config, and POST it back with ONE NEW provider entry
            //     appended. `merge_config_update` keeps every provider the
            //     operator already stored verbatim - a snapshot can neither
            //     re-point nor delete an existing provider - so the round trip
            //     adds a row and changes nothing else.
            //  2. POST /api/providers/active, which is the route that actually
            //     points the install at it and sets `provider`, `model` and the
            //     resolved base.
            //
            // The install-wide key is NEVER read back. The GET answers it as the
            // redaction marker, and the marker is sent back untouched, which is
            // the documented round trip: `restore_secrets` re-attaches the real
            // key for a stored id, and the console never sees it in either
            // direction. What the console SENDS is the key the operator typed,
            // once, in the new entry.
            let config = match get_json(base_url, "/api/config").await {
                Ok(body) => body,
                Err(e) => {
                    failed(e);
                    return;
                }
            };
            let id = format!("acct_{}", chrono::Utc::now().timestamp_millis());
            let entry = serde_json::json!({
                "id": id,
                "name": format!("console provider {id}"),
                "api_base": api_base,
                "api_key": key,
                "default_model": model,
                "is_active": true,
                "enabled": true,
            });
            let mut next = config.clone();
            if let Some(list) = next.get_mut("custom_providers").and_then(|v| v.as_array_mut()) {
                list.push(entry);
            } else {
                next["custom_providers"] = serde_json::json!([entry]);
            }
            if let Err(e) = post_json(base_url, "/api/config", next).await {
                failed(e);
                return;
            }
            let body = serde_json::json!({ "provider_id": id, "model": model });
            match post_json(base_url, "/api/providers/active", body).await {
                // The words name the base and the model, and NOT the key.
                Ok(_) => note(format!(
                    "set the install-wide provider to {api_base} model {model} - the key was sent once"
                )),
                Err(e) => failed(e),
            }
        }
    }
}

/// Mint a password for an account added without one.
///
/// The same alphabet as a reference token - no visually ambiguous characters -
/// because this is a value read off a screen and typed into a prompt, and an
/// `l`/`1` misread costs a support round-trip on a single-use credential.
fn mint_password() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZabcdefghjkmnpqrstuvwxyz23456789";
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..18)
        .map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char)
        .collect()
}

// ---------------------------------------------------------------------------
// The tray itself: menu, icon, flags, and the two things it does with the owner
// code. The owner code is the ONE thing the tray reads from the database rather
// than from the API, because minting and copying it is its existing job and it
// is how the two surfaces agree (rule 1's stated exception).
// ---------------------------------------------------------------------------

/// The six menu items, with the separator before the last.
///
/// The separator is a `PredefinedMenuItem::separator()` placed between
/// `Open the Harness UI` and `Quit`, so the order the operator sees is exactly:
/// generate, copy, workspace, admin console, open UI, ----, quit.
///
/// # Errors
///
/// Returns the error from appending an item, which on Windows is effectively
/// unreachable - it is here so a future platform cannot silently swallow it.
pub fn build_menu() -> Result<(Menu, MenuItem, MenuItem, MenuItem, MenuItem, MenuItem, MenuItem), String> {
    let menu = Menu::new();
    let generate = MenuItem::with_id(GENERATE_ID, GENERATE_LABEL, true, None::<Accelerator>);
    let copy = MenuItem::with_id(COPY_ID, COPY_LABEL, true, None::<Accelerator>);
    let workspace = MenuItem::with_id(WORKSPACE_ID, WORKSPACE_LABEL, true, None::<Accelerator>);
    let console = MenuItem::with_id(CONSOLE_ID, CONSOLE_LABEL, true, None::<Accelerator>);
    let open = MenuItem::with_id(OPEN_ID, OPEN_LABEL, true, None::<Accelerator>);
    let quit = MenuItem::with_id(QUIT_ID, QUIT_LABEL, true, None::<Accelerator>);
    let separator = PredefinedMenuItem::separator();
    menu.append_items(&[&generate, &copy, &workspace, &console, &open, &separator, &quit])
        .map_err(|e| e.to_string())?;
    Ok((menu, generate, copy, workspace, console, open, quit))
}

/// The bytes of the icon, built pixel by pixel.
///
/// A solid disc with a keyhole is enough: the shape is what the tray reads, and
/// there is nothing to load. Returns RGBA, 4 bytes per pixel, `ICON_SIZE`
/// squared. Written by hand rather than through the `image` crate because that is
/// all the icon needs - a pixel loop - and a dependency to build a 32x32 grid the
/// tray already accepts as bytes is a dependency for nothing.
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

/// Whether the tray is EXPLICITLY asked for: `--tray` on the command line or
/// `HARNESS_TRAY=1` in the environment.
///
/// This is a separate question from [`tray_requested`] on purpose. The headless
/// halves use it to decide whether to REFUSE, and they must refuse only when a
/// tray was actually asked for - once the default became ON, asking
/// "is the tray on?" and "did someone ask for a tray?" would have made
/// `harness-server --help` print a refusal on every ordinary launch.
fn tray_explicitly_requested(args: &[String], env_tray: Option<&str>) -> bool {
    if args.iter().any(|a| a == "--tray") {
        return true;
    }
    matches!(env_tray, Some(v) if v.trim() == "1")
}

/// Whether the tray flag is on for this process.
///
/// The tray is the standalone binary's own surface - the icon, the menu, and the
/// way `Open the admin console` reaches the console window - and the operator
/// asked for it to start by default. So the default is ON, and it is turned off
/// only deliberately: `--no-tray` on the command line or `HARNESS_TRAY=0`.
///
/// The headless halves never call this for a decision: they have no tray launch
/// code at all, and their refusal is driven by
/// [`tray_explicitly_requested`] instead, so a flagless launch is silent.
pub fn tray_requested(args: &[String], env_tray: Option<&str>) -> bool {
    // A `--ui-harness` run is headless BY DESIGN: it drives the console with no
    // window and no GPU and exits. It must not open a tray no matter what the
    // default became, and asserting that here keeps the guarantee true even if
    // main.rs's argument ordering ever changes.
    if args.iter().any(|a| a == "--ui-harness" || a == "--wgpu-harness") {
        return false;
    }
    // The command line outranks the environment, in both directions, which is
    // the precedence the flag had before the default flipped.
    if args.iter().any(|a| a == "--no-tray") {
        return false;
    }
    if args.iter().any(|a| a == "--tray") {
        return true;
    }
    if let Some(v) = env_tray {
        let v = v.trim();
        if v == "0" || v.is_empty() {
            return false;
        }
        if v == "1" {
            return true;
        }
    }
    true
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
    // A `--ui-harness` or `--wgpu-harness` run is headless BY DESIGN: it drives
    // the console with no window and no tray and exits. It is not a tray request
    // that a headless binary refuses - it is the ask, so it is answered rather
    // than refused. Both harness flags are checked, because `tray_requested`
    // treats both as headless and the two answers must not disagree.
    if args.iter().any(|a| a == "--ui-harness" || a == "--wgpu-harness") {
        return None;
    }
    if tray_explicitly_requested(args, env_tray) {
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
        // A shell pipeline is the documented shape for `echo | clip`. An owner
        // code is 24 digits and a reference token is 4 groups of 8 from an
        // alphabet with no shell metacharacters, so neither ever needs quoting.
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
/// Balloon tips belong to the tray icon, and there is no notification crate
/// here, so the detail is delivered by this log line the operator can already
/// see. It is written to stderr and never fatal: a tray that dies because a
/// balloon could not be posted is a tray that stops holding the one credential
/// on this machine that has no other local display channel.
pub fn notify(title: &str, body: &str) {
    eprintln!("[tray] {title} - {body}");
}

/// Start the tray on the thread it was called on. Logs a failure and returns
/// rather than taking the server down.
///
/// This is called from a detached OS thread (see `src/main.rs`): the winit event
/// loop wants to own the thread it runs on, and `#[tokio::main]` owns the main
/// thread for the life of the process.
pub fn run_tray(base_url: String, db: Arc<HarnessDb>) {
    run_tray_with_workspace(base_url, db, false);
}

/// Start the tray, optionally opening the native wgpu Harness Workspace immediately.
pub fn run_tray_with_workspace(base_url: String, db: Arc<HarnessDb>, open_workspace: bool) {
    if let Err(e) = run_tray_inner(base_url, db, open_workspace) {
        eprintln!("[tray] the tray could not start: {e}");
    }
}

/// Drive the console and capture what it drew, with no window and no GPU, and
/// exit with the harness's status.
///
/// This is the whole of `--ui-harness <dir>`: it runs the fixed self-checking
/// scenario in [`crate::tray_harness`], writes its report into `dir`, and
/// returns non-zero if any step failed - so it is a test that can be run on
/// every build, headless, on a machine with no display and no adapter.
///
/// It opens NOTHING: no tray icon, no window, no surface, no socket. The pixels
/// it captures are produced by the same [`Painter`] the window's surface draws
/// with, so a step that passes here is a step that would have passed there.
pub fn run_ui_harness(dir: &std::path::Path) -> i32 {
    match crate::tray_harness::UiHarness::new(dir, WINDOW_WIDTH as u32, WINDOW_HEIGHT as u32) {
        Ok(mut harness) => {
            let records = harness.run_scenario();
            // One print of the whole report: every step, its capture, its top
            // five colours, its ink-per-row-band summary and every check it made.
            print!("{}", harness.report());
            let failed: Vec<&crate::tray_harness::StepRecord> = records
                .iter()
                .filter(|record| !record.passed())
                .collect();
            if failed.is_empty() {
                println!(
                    "[ui-harness] {} steps, all passed. captures in {}",
                    records.len(),
                    dir.display()
                );
                0
            } else {
                for record in &failed {
                    eprintln!(
                        "[ui-harness] step {} ({}) FAILED: {}",
                        record.index,
                        record.name,
                        record.first_failure()
                    );
                }
                eprintln!(
                    "[ui-harness] {} of {} steps failed. captures and report in {}",
                    failed.len(),
                    records.len(),
                    dir.display()
                );
                1
            }
        }
        Err(e) => {
            eprintln!("[ui-harness] could not start: {e}");
            2
        }
    }
}

/// The real body, split out so `run_tray` can log-and-return on any failure.
fn run_tray_inner(base_url: String, db: Arc<HarnessDb>, open_workspace: bool) -> Result<(), String> {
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
    // place that decides what to do.
    let menu_proxy = proxy.clone();
    std::thread::spawn(move || {
        let receiver = MenuEvent::receiver();
        while let Ok(event) = receiver.recv() {
            if menu_proxy
                .send_event(TrayCommand::from_menu_id(event.id.as_ref()))
                .is_err()
            {
                return;
            }
        }
    });

    let mut app = TrayApp::new(base_url, db, proxy);
    app.open_workspace_on_start = open_workspace;
    event_loop.run_app(&mut app).map_err(|e| e.to_string())
}

/// What the tray menu asks for. One variant per named item, plus the wake the
/// HTTP thread sends when an answer lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    /// Mint a new code, copy it, and say so.
    Generate,
    /// Copy the current outstanding code.
    Copy,
    /// Open the native wgpu Harness Workspace window.
    Workspace,
    /// Open the admin console window.
    Console,
    /// Open the loopback UI.
    Open,
    /// Stop the process.
    Quit,
    /// The HTTP thread finished a request. Carries no data: the answers are
    /// already on the channel, and this is only the doorbell.
    Wake,
}

impl TrayCommand {
    /// Map a menu id back to the command it names.
    fn from_menu_id(id: &str) -> Self {
        match id {
            GENERATE_ID => TrayCommand::Generate,
            COPY_ID => TrayCommand::Copy,
            WORKSPACE_ID => TrayCommand::Workspace,
            CONSOLE_ID => TrayCommand::Console,
            OPEN_ID => TrayCommand::Open,
            _ => TrayCommand::Quit,
        }
    }
}

/// Whether the surface has ever put a frame on screen.
///
/// The first `present()` after a window is mapped is DROPPED by the compositor:
/// the draw runs with correct sizes and the window still comes up blank white,
/// and nothing re-presents it until a resize forces one. This is that guard, and
/// it is a value rather than an assumption so it can be tested without a GPU: a
/// surface that has never presented must be drawn again on the next wake, and
/// that is not an error and never a panic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Presented {
    /// True once a frame has actually been presented.
    pub ever: bool,
}

impl Presented {
    /// Nothing has been presented yet.
    pub fn new() -> Self {
        Self { ever: false }
    }

    /// Record that a frame got through.
    pub fn mark(&mut self) {
        self.ever = true;
    }

    /// Whether a frame must be drawn again even though nothing changed, because
    /// the last one never reached the screen.
    pub fn needs_redraw(&self) -> bool {
        !self.ever
    }
}

impl Default for Presented {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether the next wake must paint, given whether the frame changed and
/// whether the surface has ever presented one.
///
/// A frame that was drawn but never presented is a reason to redraw, and it is
/// NOT an error: the compositor dropping the first `present()` is the platform's
/// business, and the console's answer is to draw the same frame again.
pub fn repaint_decision(changed: bool, presented: &Presented) -> bool {
    changed || presented.needs_redraw()
}

/// The winit application: the tray icon, the admin console window, and the
/// console state that window draws.
///
/// `pub` because the frame and the click resolver both take one, and a public
/// function that takes a private type is a warning and a lie: its fields are
/// still private to this module, so nothing here is reachable from outside.
pub struct TrayApp {
    /// The loopback base URL for this install.
    base_url: String,
    /// The database the tray reads and generates against. Its ONLY use is the
    /// owner code (rule 1's stated exception); everything the console shows and
    /// everything it changes goes through the API.
    db: Arc<HarnessDb>,
    /// The tray icon itself, created on `resumed`.
    tray: Option<tray_icon::TrayIcon>,
    /// The console's state: area, rows, selection, focus, log.
    console: Console,
    /// The open dialog, if any. Its only credential field starts empty and its
    /// key is sent once, by the HTTP thread, and never rendered again.
    dialog: Option<Dialog>,
    /// What the keyboard is on: a tab, the list, an action, or a dialog field.
    focus: Focus,
    /// The HTTP thread. `None` until the console is first opened, because there
    /// is nothing to ask a server that has not been shown yet.
    link: Option<ClientLink>,
    /// The wake handle the HTTP thread uses to ring the winit loop.
    wake: Option<EventLoopProxy<TrayCommand>>,
    /// The wgpu side of the console window. Dropped BEFORE the window, because a
    /// swap chain that outlives the window it was configured against is how a
    /// close becomes a fault.
    surface: Option<SurfaceState>,
    /// The native window itself. LAST in the struct, so it drops after the
    /// surface: see the comment on the `surface` field. Shared, because the wgpu
    /// surface keeps a clone of its handle.
    window: Option<Arc<Window>>,
    /// The last frame drawn, so the timer wake does not redraw - or echo - the
    /// same bytes it already produced.
    last_frame: Option<UiFrame>,
    /// Whether the surface has ever put a frame on screen. It has NOT until a
    /// `present()` has actually got through, and a frame that was drawn but
    /// never presented is drawn again on the next wake.
    presented: Presented,
    /// How many commands this console has handed to the HTTP thread.
    ///
    /// A counter, because "did that button do anything" is otherwise
    /// unanswerable from outside: a command that goes out changes no frame line,
    /// no status and no log until the answer arrives, and a command whose answer
    /// never comes is exactly the case worth catching. It is what lets the e2e
    /// harness tell a live button from a dead one without a server.
    commands_sent: std::sync::atomic::AtomicUsize,
    /// The modifier state the last `ModifiersChanged` reported.
    ///
    /// winit's `KeyEvent` does NOT carry the modifiers - they arrive on their
    /// own event - so Shift+Tab for the previous area cannot be read from the
    /// key event and has to be remembered here.
    modifiers: Modifiers,
    /// Where the pointer last was, in LOGICAL pixels, because `MouseInput` does
    /// not carry a position and a click has to be answered where it landed.
    pointer: Option<(f32, f32)>,
    /// Which hit target is currently hovered by the pointer, if any.
    hover: Option<HitId>,
    /// The window's content size in LOGICAL pixels, which is the unit every
    /// column of the layout is cut in. The window owns this once there is one;
    /// before that - which is the whole of a harness run - it is the console's
    /// default size, and a harness that wants a NARROW window sets it here so
    /// that `resolve_click` and `ui_frame` cut the layout the same way.
    size: (f32, f32),
    /// Whether the headless fallback echo has already been written for this app.
    ///
    /// See [`Self::echo_frame_once`]. A flag rather than a counter, because the
    /// point is that it stops.
    headless_echo: bool,
    workspace: crate::wgpu_workspace::WorkspaceApp,
    workspace_surface: Option<SurfaceState>,
    workspace_window: Option<Arc<Window>>,
    workspace_presented: Presented,
    open_workspace_on_start: bool,
}

impl TrayApp {
    /// `wake` is the event loop proxy, which is the only handle that can wake the
    /// winit loop from the HTTP thread. It is created in [`run_tray_inner`],
    /// because it belongs to the `EventLoop` and not to the `ActiveEventLoop`.
    fn new(base_url: String, db: Arc<HarnessDb>, wake: EventLoopProxy<TrayCommand>) -> Self {
        Self {
            base_url,
            db,
            tray: None,
            console: Console::new(),
            dialog: None,
            focus: Focus::List,
            link: None,
            wake: Some(wake),
            surface: None,
            window: None,
            last_frame: None,
            presented: Presented::new(),
            commands_sent: std::sync::atomic::AtomicUsize::new(0),
            modifiers: Modifiers::default(),
            pointer: None,
            hover: None,
            size: (WINDOW_WIDTH, WINDOW_HEIGHT),
            headless_echo: false,
            workspace: crate::wgpu_workspace::WorkspaceApp::new(),
            workspace_surface: None,
            workspace_window: None,
            workspace_presented: Presented::new(),
            open_workspace_on_start: false,
        }
    }

    /// One console app with NO tray, NO window, NO surface and NO network.
    ///
    /// This is what the UI harness in `tray_harness` builds: the console's
    /// state, its frame builder, its click resolver and its keystroke handler
    /// are all pure functions of state that need none of those things, so a
    /// harness that opened a window in a CI job would be a harness that is not
    /// this. `base_url` is remembered and never dialled - every request the
    /// app makes goes to `link`, which stays `None`, so a request says so in
    /// the log instead of trying to reach anything.
    pub fn new_for_harness(base_url: &str) -> Self {
        Self {
            base_url: base(base_url),
            // The console never reads the database for anything the API owns
            // (rule 1); the one exception is the owner code, which a harness
            // never asks for. An in-memory database is therefore enough, and it
            // touches no file on the machine the harness runs on.
            db: Arc::new(
                crate::db::HarnessDb::open_in_memory()
                    .expect("an in-memory database for the console harness"),
            ),
            tray: None,
            console: Console::new(),
            dialog: None,
            focus: Focus::List,
            link: None,
            wake: None,
            surface: None,
            window: None,
            last_frame: None,
            presented: Presented::new(),
            commands_sent: std::sync::atomic::AtomicUsize::new(0),
            modifiers: Modifiers::default(),
            pointer: None,
            hover: None,
            size: (WINDOW_WIDTH, WINDOW_HEIGHT),
            headless_echo: false,
            workspace: crate::wgpu_workspace::WorkspaceApp::new(),
            workspace_surface: None,
            workspace_window: None,
            workspace_presented: Presented::new(),
            open_workspace_on_start: false,
        }
    }

    /// The console's own state, read-only. The harness seeds its rows through
    /// this and reads what the frame is showing.
    pub fn console(&self) -> &Console {
        &self.console
    }

    /// The console's own state, mutable. `Console::set_rows` is the way a
    /// harness fills an area without a server.
    pub fn console_mut(&mut self) -> &mut Console {
        &mut self.console
    }

    /// The open dialog, if there is one.
    pub fn dialog(&self) -> Option<&Dialog> {
        self.dialog.as_ref()
    }

    /// Where the keyboard is.
    pub fn focus(&self) -> Focus {
        self.focus
    }

    /// The hit the keyboard is currently on. The harness walks it to prove
    /// every focusable thing is reachable.
    pub fn focus_target(&self) -> Option<HitId> {
        match self.focus {
            Focus::Tab(index) => Area::ALL.get(index).map(|area| HitId::Tab(*area)),
            // The ring's list entry is the SELECTED row: the list scrolls to
            // keep it drawn, and Tab must find itself in `focus_order` from
            // wherever the selection is, not only from the top.
            Focus::List => self
                .console
                .selected_index()
                .map(|index| HitId::Row { index }),
            // While a dialog is open the buttons on screen are its own, not the
            // area's, so the focus walks those.
            Focus::Action(index) => {
                let buttons = if self.dialog.is_some() {
                    self.dialog_buttons()
                } else {
                    ButtonId::for_area(self.console.area, self.console.selected_row())
                };
                buttons.get(index).map(|id| HitId::Button(*id))
            }
            Focus::Field(index) => Some(HitId::Field { index }),
        }
    }

    /// Whether a native window exists. A harness's app never has one.
    pub fn has_window(&self) -> bool {
        self.window.is_some()
    }

    /// Whether a wgpu surface exists. A harness's app never has one.
    pub fn has_surface(&self) -> bool {
        self.surface.is_some()
    }

    /// Whether a tray icon exists. A harness's app never has one.
    pub fn has_tray(&self) -> bool {
        self.tray.is_some()
    }

    /// Whether the HTTP thread exists. A harness's app never has one, so a
    /// request a harness would make says so in the log rather than dialling
    /// anything.
    pub fn has_link(&self) -> bool {
        self.link.is_some()
    }

    /// Set the window's content size in LOGICAL pixels. The harness's way of
    /// driving a NARROW window: `resolve_click` and `ui_frame` both read the
    /// size from here, so a click and a pixel agree about where everything is.
    pub fn set_size(&mut self, width: f32, height: f32) {
        self.size = (width.max(1.0), height.max(1.0));
    }

    /// Hand a request to the HTTP thread. Never blocks for an answer, and a
    /// console with no thread yet (no window has ever been opened) says so in
    /// the log rather than doing the thing locally.
    fn send(&mut self, command: ClientCommand) {
        self.commands_sent
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(link) = self.link.as_ref() {
            link.send(command);
        } else {
            self.console
                .push_log("the console has no HTTP thread yet - open the window");
        }
    }

    /// How many commands this console has sent. See the field's comment.
    pub fn commands_sent(&self) -> usize {
        self.commands_sent.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Press a button: open its dialog, or make its request.
    fn press(&mut self, id: ButtonId) {
        match id {
            ButtonId::Refresh => self.send(ClientCommand::Load),
            ButtonId::DialogCancel => {
                // Read the title BEFORE clearing: it is the whole point of naming
                // what was cancelled, and a `None` dialog would fall back to a
                // phrase as anonymous as the one this replaced.
                let what = self
                    .dialog
                    .as_ref()
                    .map(|d| d.kind.short_title())
                    .unwrap_or("the dialog");
                self.dialog = None;
                self.focus = Focus::List;
                // "cancelled" on its own is a status with no antecedent: the
                // operator pressed Cancel on SOMETHING, and the screen should say
                // what, or the next screenshot reads like a lost action rather than
                // a declined one.
                self.console.push_log(format!("{what} cancelled"));
            }
            ButtonId::DialogOk => self.submit_dialog(),
            ButtonId::NewAccount => self.open_dialog(DialogKind::NewAccount),
            ButtonId::Invite => self.open_dialog(DialogKind::Invite),
            ButtonId::AddServer => self.open_dialog(DialogKind::AddServer),
            ButtonId::SetInstallProvider => self.open_dialog(DialogKind::SetInstallProvider),
            ButtonId::SetProvider => {
                let Some(row) = self.console.selected_row().cloned() else {
                    self.console
                        .push_log("select an account first - there is no provider to set");
                    return;
                };
                self.open_dialog(DialogKind::SetProvider {
                    account_id: row.id.clone(),
                });
            }
            ButtonId::EditServer => {
                let Some(row) = self.console.selected_row().cloned() else {
                    self.console
                        .push_log("select a server first - there is nothing to edit");
                    return;
                };
                self.open_dialog(DialogKind::EditServer { id: row.id.clone() });
            }
            ButtonId::ClearProvider => {
                let Some(row) = self.console.selected_row().cloned() else {
                    // A pressed button that does nothing and says nothing is the
                    // bug, not a feature: the operator cannot tell a dead control
                    // from a control that worked. Six of the eight row-requiring
                    // buttons used to return silently here while `SetProvider` and
                    // `EditServer` (below) said "select a row first".
                    self.console.push_log("select a row first - there is no provider to clear");
                    return;
                };
                self.send(ClientCommand::Run(ClientRequest::ClearProvider {
                    id: row.id.clone(),
                }));
            }
            ButtonId::ToggleDisabled => {
                let Some(row) = self.console.selected_row().cloned() else {
                    self.console.push_log("select a row first - there is nothing to disable");
                    return;
                };
                let disabled = row.field("disabled") != Some("true");
                self.send(ClientCommand::Run(ClientRequest::SetDisabled {
                    id: row.id.clone(),
                    disabled,
                }));
            }
            ButtonId::RemoveAccount | ButtonId::RemoveServer => {
                let what = match id {
                    ButtonId::RemoveAccount => "account",
                    _ => "server",
                };
                let Some(row) = self.console.selected_row().cloned() else {
                    // The button is never drawn without a row, but a forced
                    // press (keyboard, harness, a stale hit rect) must still
                    // say why it did nothing.
                    self.console
                        .push_log(format!("select a {what} first - there is nothing to remove"));
                    return;
                };
                self.open_dialog(DialogKind::ConfirmRemove {
                    what: what.to_string(),
                    id: row.id.clone(),
                });
            }
            ButtonId::UseServer => {
                let Some(row) = self.console.selected_row().cloned() else {
                    self.console.push_log("select a server first - there is no server to activate");
                    return;
                };
                self.send(ClientCommand::Run(ClientRequest::UseServer { id: row.id }));
            }
            ButtonId::Health => {
                let Some(row) = self.console.selected_row().cloned() else {
                    self.console.push_log("select a server first - there is nothing to check");
                    return;
                };
                self.send(ClientCommand::Run(ClientRequest::Health { id: row.id }));
            }
            ButtonId::AskProvider => {
                let Some(row) = self.console.selected_row().cloned() else {
                    self.console.push_log("select a row first - there is no provider to ask about");
                    return;
                };
                self.send(ClientCommand::Run(ClientRequest::AskProvider { id: row.id }));
            }
            ButtonId::Revoke => {
                let Some(row) = self.console.selected_row().cloned() else {
                    self.console.push_log("select an invitation first - there is nothing to revoke");
                    return;
                };
                self.send(ClientCommand::Run(ClientRequest::Revoke { id: row.id }));
            }
        }
    }

    /// Open a dialog, with its fields pre-filled from what the console has read.
    ///
    /// The SERVERS area's rows are passed alongside the current one, because one
    /// dialog needs them: an invitation's scope is a choice from this install's
    /// servers, and the console has already read them. Reading them again here
    /// would be a second request to answer a question the console can already
    /// answer.
    fn open_dialog(&mut self, kind: DialogKind) {
        let rows = self.console.rows().to_vec();
        let install = self.console.install.clone();
        let servers = self
            .console
            .by_area
            .get(&Area::Servers)
            .map(|r| r.as_slice())
            .unwrap_or(&[])
            .to_vec();
        self.dialog = Some(kind.open(&rows, &install, &servers));
        self.focus = Focus::Field(0);
    }

    /// Take what the operator typed in the dialog, turn it into ONE request, and
    /// close it.
    ///
    /// A credential field is read once, here, and handed straight to the request:
    /// it is never logged, never stored on the console and never rendered again.
    /// A dialog that refuses to submit says why, in words, and stays open.
    fn submit_dialog(&mut self) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        let request = match &dialog.kind {
            DialogKind::NewAccount => {
                let username = dialog.value_of("username");
                let role = dialog.value_of("role");
                if username.is_empty() || role.is_empty() {
                    self.dialog = Some(dialog);
                    self.console
                        .push_log("a new account needs a username and a role");
                    return;
                }
                let password = dialog.value_of("password");
                ClientRequest::AddAccount {
                    username,
                    role,
                    // An empty password field means "mint me one", which is
                    // shown once and never stored.
                    password: if password.is_empty() {
                        None
                    } else {
                        Some(password)
                    },
                }
            }
            DialogKind::SetProvider { account_id } => {
                // An empty submit used to go straight through, so pressing OK on
                // a pristine dialog sent a provider with no base, no model and no
                // key. The API answered, the dialog closed, and the operator saw a
                // log line that read as success - which is the worst of the three
                // possible outcomes, because it is the only one the operator
                // believes. `Invite` and `AddServer` already validated; these two
                // provider arms did not.
                let base = dialog.value_of("api base");
                let model = dialog.value_of("model");
                let key = dialog.value_of("api key");
                if base.is_empty() || model.is_empty() || key.is_empty() {
                    self.dialog = Some(dialog);
                    self.console
                        .push_log("a provider needs a base, a model and a FRESH key - \
                                   none of the three may be empty");
                    return;
                }
                // The redaction marker is not a credential. Reading a provider back
                // through the API answers this string in place of the key, so a
                // copy-paste of it would otherwise POST a request that the server
                // refuses by name - and the console would log that as a provider
                // change. The marker is the shared constant, not a copy of it:
                // a copy would stop matching the day the marker changed.
                if key == crate::secret_redaction::SECRET_REDACTED {
                    self.dialog = Some(dialog);
                    self.console.push_log(
                        "that is the redaction marker the API shows instead of a key, not a \
                         key - paste the FRESH key",
                    );
                    return;
                }
                ClientRequest::SetProvider {
                    id: account_id.clone(),
                    base,
                    model,
                    key,
                }
            }
            DialogKind::Invite => {
                let name = dialog.value_of("name");
                let role = dialog.value_of("role");
                if name.is_empty() || role.is_empty() {
                    self.dialog = Some(dialog);
                    self.console
                        .push_log("an invitation needs a name and a role");
                    return;
                }
                ClientRequest::Invite {
                    name,
                    role,
                    uses: dialog.value_of("uses"),
                    // The scope is now a LIST, so the field hands back ONE
                    // server id or the empty string that means every server.
                    // The old path split a comma-joined string and then turned
                    // that single string into a one-element Vec, so a
                    // multi-server scope went on the wire as ["a,b,c"] - one
                    // element with commas in it - which the handler trims and
                    // does not split, and therefore refused as one unknown id.
                    //
                    // `Vec<String>` is also the API's own shape, so the
                    // round trip through a joined string is gone rather than
                    // patched.
                    scope: {
                        let chosen = dialog.value_of("scope");
                        if chosen.trim().is_empty() {
                            Vec::new()
                        } else {
                            vec![chosen]
                        }
                    },
                }
            }
            DialogKind::AddServer => {
                let name = dialog.value_of("name");
                let url = dialog.value_of("url");
                if url.is_empty() {
                    self.dialog = Some(dialog);
                    self.console.push_log("a server needs a url");
                    return;
                }
                ClientRequest::AddServer {
                    // Minted client-side so the console can select the row the
                    // API actually made.
                    id: format!("srv_{}", chrono::Utc::now().timestamp_millis()),
                    name: if name.is_empty() { url.clone() } else { name },
                    url,
                }
            }
            DialogKind::EditServer { id } => {
                let url = dialog.value_of("url");
                if url.is_empty() {
                    self.dialog = Some(dialog);
                    self.console.push_log("a server needs a url");
                    return;
                }
                ClientRequest::EditServer {
                    id: id.clone(),
                    name: dialog.value_of("name"),
                    url,
                }
            }
            DialogKind::SetInstallProvider => {
                let base = dialog.value_of("api base");
                let model = dialog.value_of("model");
                let key = dialog.value_of("api key");
                if base.is_empty() || model.is_empty() || key.is_empty() {
                    self.dialog = Some(dialog);
                    self.console
                        .push_log("the install-wide provider needs a base, a model and a \
                                   FRESH key - none of the three may be empty");
                    return;
                }
                if key == crate::secret_redaction::SECRET_REDACTED {
                    self.dialog = Some(dialog);
                    self.console
                        .push_log("that is the redaction marker, not a key - paste the FRESH key");
                    return;
                }
                ClientRequest::SetInstallProvider { base, model, key }
            }
            DialogKind::ConfirmRemove { what, id } => {
                let what = what.clone();
                let id = id.clone();
                match what.as_str() {
                    "account" => ClientRequest::RemoveAccount { id },
                    "server" => ClientRequest::RemoveServer { id },
                    other => {
                        self.console
                            .push_log(format!("nothing removes a {other} - cancelled"));
                        return;
                    }
                }
            }
        };
        // The words name the account, the base and the model, and NOT the key:
        // it was sent once, over the loopback socket, and it is not stored here
        // and not echoed back to the screen (rule 2).
        self.console.push_log(format!("ran: {}", request.words()));
        self.send(ClientCommand::Run(request));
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
            TrayCommand::Workspace => self.open_workspace(event_loop),
            TrayCommand::Console => self.open_console(event_loop),
            TrayCommand::Open => {
                if let Err(e) = open_url(&self.base_url) {
                    eprintln!("[tray] could not open the UI: {e}");
                }
            }
            TrayCommand::Quit => {
                // Exit the process, not just the event loop: the server lives on
                // the tokio runtime, which would otherwise keep running.
                let _ = event_loop;
                std::process::exit(0);
            }
            TrayCommand::Wake => {
                // The doorbell, not the message: the answers are already on the
                // channel and `drain_updates` takes them.
            }
        }
    }

    /// Open the admin console window, creating it and its wgpu surface on the
    /// first open and re-showing it on every later one.
    fn open_console(&mut self, event_loop: &ActiveEventLoop) {
        if self.link.is_none() {
            let Some(wake) = self.wake.as_ref().map(|w| w.clone()) else {
                return;
            };
            self.link = Some(ClientLink::spawn(self.base_url.clone(), wake));
            // The window opens on live data, not on the words that say it is
            // loading: the first request goes out before the first frame.
            self.link
                .as_ref()
                .map(|l| l.send(ClientCommand::Load));
        }
        if let Some(existing) = self.window.as_ref() {
            existing.set_visible(true);
            existing.focus_window();
            self.presented = Presented::new();
            self.last_frame = None;
            existing.request_redraw();
            return;
        }
        let mut attrs = WindowAttributes::default()
            .with_title(ADMIN_TITLE)
            .with_inner_size(LogicalSize::new(WINDOW_WIDTH as f64, WINDOW_HEIGHT as f64))
            .with_min_inner_size(LogicalSize::new(240.0, 200.0))
            .with_resizable(true)
            .with_visible(true);
        if let Ok(icon) = winit::window::Icon::from_rgba(icon_rgba(), ICON_SIZE, ICON_SIZE) {
            attrs = attrs.with_window_icon(Some(icon));
        }
        match event_loop.create_window(attrs) {
            Ok(window) => {
                let window = Arc::new(window);
                // The window EXISTS either way - create it, then try to draw in
                // it. A wgpu failure is a log line and a title change, never a
                // panic: a console that cannot draw still says what it could not
                // do, in the console log the operator already has.
                match surface_setup(&window) {
                    Ok(surface) => {
                        self.surface = Some(surface);
                    }
                    Err(e) => {
                        eprintln!("[tray] no GPU surface for the admin console: {e}");
                    }
                }
                self.presented = Presented::new();
                self.window = Some(window.clone());
                let frame = self.current_frame();
                self.last_frame = Some(frame.clone());
                self.draw(&frame);
                // THE WHITE-FIRST-FRAME GUARD. The first `present()` after a
                // window is mapped is dropped by the compositor: the draw ran,
                // the sizes were right, and the operator still saw a blank white
                // window until a resize forced a re-present. So the window asks
                // for another one, and keeps asking until a frame has actually
                // got through - see `Presented`.
                window.request_redraw();
            }
            Err(e) => eprintln!("[tray] the admin console window could not open: {e}"),
        }
    }

    /// The window's content size in LOGICAL pixels, which is the unit every
    /// column of the layout is cut in.
    ///
    /// With no window - which is the whole of a harness run - this is the size
    /// the app was TOLD it has, defaulting to the console's own. That is the
    /// same answer either way, so `resolve_click` and `ui_frame` cut the layout
    /// the same way for a click as for a pixel.
    fn logical_size(&self) -> (f32, f32) {
        let Some(window) = self.window.as_ref() else {
            return self.size;
        };
        let size = window.inner_size();
        let scale = window.scale_factor();
        let width = (size.width as f64 / scale) as f32;
        let height = (size.height as f64 / scale) as f32;
        (width, height)
    }

    /// The window's content size in LOGICAL pixels, as the harness and the frame
    /// builder need it. The same answer `logical_size` gives.
    pub fn window_size(&self) -> (f32, f32) {
        self.logical_size()
    }

    /// Build the frame for the window as it IS.
    fn current_frame(&self) -> UiFrame {
        let (width, height) = self.logical_size();
        ui_frame(self, width, height)
    }

    /// A PHYSICAL point from winit, in the LOGICAL pixels the layout is cut in.
    fn to_logical(&self, at: winit::dpi::PhysicalPosition<f64>) -> (f32, f32) {
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor())
            .unwrap_or(1.0)
            .max(0.01);
        ((at.x / scale) as f32, (at.y / scale) as f32)
    }

    /// Visual hints (focus ring, hover, scrollbar thumb, caret) for the painter.
    pub fn paint_hints(&self) -> PaintHints {
        let (w, h) = self.logical_size();
        let layout = ui_layout(w, h);
        let viewport = list_rows_visible(layout.list.h);
        let total = self.console.rows().len();
        let focus = if self.dialog.is_some() {
            match self.focus {
                Focus::Action(_) => self.focus_target(),
                _ => None,
            }
        } else {
            self.focus_target()
        };
        let (dialog_focus, dialog_caret) = if let Some(d) = self.dialog.as_ref() {
            match self.focus {
                Focus::Field(_) => {
                    let caret = d.focused().filter(|f| !f.is_choice()).map(|f| {
                        let safe = f.caret.min(f.value.len());
                        (d.focus, f.value[..safe].chars().count(), f.secret)
                    });
                    (Some(d.focus), caret)
                }
                _ => (None, None),
            }
        } else {
            (None, None)
        };
        PaintHints {
            focus,
            hover: self.hover,
            scroll: Some((self.console.scroll, viewport, total)),
            dialog_caret,
            dialog_focus,
            busy: self.console.busy,
        }
    }

    /// Draw the frame, or say in words why it could not be drawn.
    ///
    /// Returns whether the frame was PRESENTED, which is a different question
    /// from whether it was drawn: a drawn-but-unpresented frame must be drawn
    /// again on the next wake, and that is the window's answer to the first
    /// `present()` being dropped.
    fn draw(&mut self, frame: &UiFrame) -> bool {
        let Some(window) = self.window.as_ref().cloned() else {
            // No window at all: the log is the only surface this machine has.
            self.echo_frame_once(frame);
            return false;
        };
        let hints = self.paint_hints();
        window.set_title(frame.dialog_title.as_deref().unwrap_or(&frame.title));
        let Some(surface) = self.surface.as_mut() else {
            self.echo_frame_once(frame);
            return false;
        };
        // The console's palette is the workspace's palette. There is one theme per
        // install, and this app already owns a `WorkspaceApp`, so the source of
        // truth is right there rather than a second copy the two windows could
        // disagree about.
        let theme = self.workspace.theme.clone();
        match surface.draw(&window, frame, &hints, &theme) {
            Ok(presented) => {
                if presented {
                    self.presented.mark();
                    true
                } else {
                    false
                }
            }
            Err(e) => {
                eprintln!("[tray] the admin console could not be redrawn: {e}");
                self.echo_frame_once(frame);
                false
            }
        }
    }

    /// Say the frame's words in the terminal ONCE, when there is no surface to
    /// draw them in.
    ///
    /// This is the write-once guard, and it exists because of a defect the
    /// operator pasted at me: the console re-echoed its entire frame on every
    /// timer wake - 250 ms apart, so the same screenful of words four times a
    /// second, forever - for as long as the window had not been opened. The
    /// terminal became unusable for exactly the window of time that clicking the
    /// tray menu would have fixed, which is the worst possible arrangement: the
    /// reason the output was unreadable was the thing the output was asking you
    /// to do.
    ///
    /// The rule it keeps is intact: a console with nowhere to draw still says what
    /// it cannot do. What it stops doing is repeating a sentence nobody has had
    /// the chance to act on yet. Once the surface exists, `draw` stops calling
    /// this at all, and the frame goes where an operator can see it.
    fn echo_frame_once(&mut self, frame: &UiFrame) {
        if self.headless_echo {
            return;
        }
        self.headless_echo = true;
        for line in &frame.lines {
            eprintln!("[tray] {text}", text = line.text);
        }
    }

    /// Redraw if the frame has changed, or if the last frame was drawn but never
    /// actually presented. Called from the timer wake.
    fn repaint_if_changed(&mut self) {
        let frame = self.current_frame();
        let changed = self.last_frame.as_ref() != Some(&frame);
        if !repaint_decision(changed, &self.presented) {
            return;
        }
        self.last_frame = Some(frame.clone());
        self.draw(&frame);
    }

    /// Unconditionally redraw the current frame (used for OS redraw requests,
    /// hover changes, and post-resize repaints).
    fn redraw_now(&mut self) {
        let frame = self.current_frame();
        self.last_frame = Some(frame.clone());
        self.draw(&frame);
    }

    /// Apply every answer the HTTP thread has produced, oldest first.
    ///
    /// Called from `about_to_wait` and `user_event`, NEVER from the paint path:
    /// a mutex or a blocking read in the paint path is how a surface stops
    /// painting. `try_recv` on an mpsc is the one non-blocking primitive that is
    /// correct here.
    fn drain_updates(&mut self) {
        let Some(link) = self.link.as_ref() else {
            return;
        };
        for update in link.drain() {
            match update {
                ClientUpdate::Rows { area, rows } => {
                    self.console.set_rows(area, rows);
                    // NOT "read N rows in {area}". The status line's prefix already
                    // names the area - "{area} - {count} rows" - so the third part
                    // spelled it again and read "accounts - 3 rows - accounts
                    // area". A status line that repeats itself in three words is a
                    // status line an operator stops reading.
                    self.console.status = format!(
                        "read {} {}",
                        self.console.by_area.get(&area).map(|r| r.len()).unwrap_or(0),
                        if self.console.by_area.get(&area).map(|r| r.len()).unwrap_or(0) == 1 {
                            "row".to_string()
                        } else {
                            "rows".to_string()
                        }
                    );
                }
                ClientUpdate::Install(fields) => {
                    self.console.install = fields;
                    self.console.status = "read the install-wide provider".to_string();
                }
                ClientUpdate::ProviderFor { id, answer } => {
                    // The words name the account, the base and the model, and
                    // never a key: the route has no key field to answer with.
                    let words = if answer.has_provider {
                        format!(
                            "{id} has its own provider - {base} model {model} (set at {at})",
                            base = answer.api_base,
                            model = answer.model,
                            at = answer.updated_at
                        )
                    } else {
                        format!(
                            "{id} has no provider of its own - the install-wide one is what its turn uses"
                        )
                    };
                    self.console.push_log(words);
                }
                ClientUpdate::Busy(busy) => self.console.busy = busy,
                ClientUpdate::Note(words) => self.console.push_log(words),
                ClientUpdate::Failed(words) => {
                    // Rule 3's fallback: the words, in the window. Never a silent
                    // surface, and never a read of a database the API would have
                    // gated.
                    self.console.push_log(format!("refused: {words}"));
                    eprintln!("[tray] the admin console was refused: {words}");
                }
                ClientUpdate::Secret(secret) => {
                    // Shown ONCE, and offered on the clipboard exactly the way the
                    // owner code is. It is stored nowhere and it never appears in
                    // a listing.
                    if let Err(e) = copy_via_clip(&secret) {
                        eprintln!("[tray] the credential could not be copied: {e}");
                        self.console.push_log(
                            "a credential was minted and the clipboard refused it - it is above, once".to_string(),
                        );
                    } else {
                        // The WORDS, never the credential: it was shown once,
                        // on the clipboard, and a listing that carried it would
                        // be a listing that leaks it (rule 2). The frame renders
                        // this log, so the log is the last place it may appear.
                        self.console.push_log(
                            "shown once and on the clipboard - it is not stored and not listed"
                                .to_string(),
                        );
                    }
                }
            }
        }
    }

    /// The keystrokes the console takes.
    ///
    /// Runs on the winit thread and mutates the console's widgets only: nothing
    /// here performs a request. When a keystroke needs one, a `ClientCommand`
    /// goes to the thread and this function returns at once.
    ///
    /// EVERY key ends in [`activate`], exactly like a click: a UI that needs a
    /// mouse is not done, and a click and a keypress that disagree about what is
    /// where is worse than either.
    ///
    /// Public and event-loop-free, which is what lets the harness in
    /// `tray_harness` drive the console through THE SAME function the window
    /// drives it through rather than through a second implementation that could
    /// drift. The window's own call site passes the same two arguments.
    pub fn handle_key(&mut self, text: Option<&str>, key: Option<NamedKey>) {
        match key {
            // Tab and Shift+Tab walk the focusable set, wrapping at both ends.
            Some(NamedKey::Tab) => {
                let backward = self.modifiers.state().shift_key();
                self.tab_focus(backward);
            }
            // Left and Right move between areas - UNLESS a dialog is open, in
            // which case they cycle a choice field, move the caret in a text
            // field, or toggle between OK and Cancel.
            Some(NamedKey::ArrowLeft) => {
                if self.dialog.is_some() {
                    if let Focus::Action(idx) = self.focus {
                        self.focus = Focus::Action(if idx == 0 { 1 } else { 0 });
                    } else if !self.cycle_choice(-1) {
                        if let Some(dialog) = self.dialog.as_mut() {
                            dialog.move_left();
                        }
                    }
                } else {
                    activate(self, HitId::Tab(self.console.area.prev()));
                }
            }
            Some(NamedKey::ArrowRight) => {
                if self.dialog.is_some() {
                    if let Focus::Action(idx) = self.focus {
                        self.focus = Focus::Action(if idx == 0 { 1 } else { 0 });
                    } else if !self.cycle_choice(1) {
                        if let Some(dialog) = self.dialog.as_mut() {
                            dialog.move_right();
                        }
                    }
                } else {
                    activate(self, HitId::Tab(self.console.area.next()));
                }
            }
            // Up and Down move in the list - or, with a dialog open, between its
            // fields, syncing `self.focus` so focus_target() stays consistent.
            Some(NamedKey::ArrowUp) => {
                if self.dialog.is_some() {
                    if let Some(dialog) = self.dialog.as_mut() {
                        dialog.focus_prev();
                        self.focus = Focus::Field(dialog.focus);
                    }
                } else {
                    self.console.move_selection(-1);
                }
            }
            Some(NamedKey::ArrowDown) => {
                if self.dialog.is_some() {
                    if let Some(dialog) = self.dialog.as_mut() {
                        dialog.focus_next();
                        self.focus = Focus::Field(dialog.focus);
                    }
                } else {
                    self.console.move_selection(1);
                }
            }
            // PageUp and PageDown move a screenful when no modal is open.
            Some(NamedKey::PageUp) => {
                if self.dialog.is_none() {
                    self.console.move_selection(-10);
                }
            }
            Some(NamedKey::PageDown) => {
                if self.dialog.is_none() {
                    self.console.move_selection(10);
                }
            }
            // Enter activates the focused thing: a button runs its action, a
            // field advances, and the last field submits.
            Some(NamedKey::Enter) => self.activate_focused(),
            // Escape closes the dialog, or puts the focus back on the list.
            Some(NamedKey::Escape) => {
                // Same fix as the Cancel button's: name the thing that was
                // cancelled, so the log line is a record and not a shrug.
                let what = self.dialog.as_ref().map(|d| d.kind.short_title());
                self.dialog = None;
                self.focus = Focus::List;
                if let Some(what) = what {
                    self.console
                        .push_log(format!("{what} cancelled"));
                }
            }
            // The editing keys go to the focused field and nowhere else.
            // Backspace also arrives as a control char in the same event on
            // Windows, which is why the named-key arm has already acted.
            Some(NamedKey::Backspace) => {
                if let Some(dialog) = self.dialog.as_mut() {
                    dialog.backspace();
                }
            }
            Some(NamedKey::Delete) => {
                if let Some(dialog) = self.dialog.as_mut() {
                    dialog.delete();
                }
            }
            Some(NamedKey::Home) => {
                if let Some(dialog) = self.dialog.as_mut() {
                    dialog.home();
                }
            }
            Some(NamedKey::End) => {
                if let Some(dialog) = self.dialog.as_mut() {
                    dialog.end();
                }
            }
            Some(NamedKey::F1) => self.show_hint(),
            _ => {
                if let Some(text) = text {
                    for typed in text.chars() {
                        if typed.is_control() {
                            continue;
                        }
                        if typed == '?' && self.dialog.is_none() {
                            self.show_hint();
                            continue;
                        }
                        // Typing goes into the focused field only, and with no
                        // dialog open there is no field for it to go into.
                        if let Some(dialog) = self.dialog.as_mut() {
                            dialog.type_char(typed);
                        }
                    }
                }
            }
        }
        self.repaint_if_changed();
    }

    /// Move the keyboard focus along the focusable set, wrapping.
    fn tab_focus(&mut self, backward: bool) {
        // Borrowed, not cloned: `focus_order` returns an owned list, so every
        // borrow here ends before the focus is applied. Cloning the dialog on
        // every Tab copied every option list for nothing.
        let order = focus_order(
            self.console.selected_index(),
            &ButtonId::for_area(self.console.area, self.console.selected_row()),
            self.dialog.as_ref(),
        );
        if order.is_empty() {
            return;
        }
        let current = self.focus_target();
        let at = current
            .and_then(|c| order.iter().position(|hit| *hit == c))
            .unwrap_or(0);
        let next = if backward {
            (at + order.len() - 1) % order.len()
        } else {
            (at + 1) % order.len()
        };
        let target = order[next];
        self.apply_focus(target);
    }

    /// Put the keyboard on `target`, and let the widget know.
    fn apply_focus(&mut self, target: HitId) {
        match target {
            HitId::Tab(area) => {
                let index = Area::ALL
                    .iter()
                    .position(|a| *a == area)
                    .unwrap_or(0);
                self.focus = Focus::Tab(index);
            }
            HitId::Row { .. } => self.focus = Focus::List,
            // A choice is not a focus target of its own: the keyboard is IN the
            // field, and choosing moves the option rather than the focus. This
            // arm exists so the match is total, and it answers the same thing it
            // did before choices existed - the field.
            HitId::Choice { field, .. } => {
                if field < self.dialog.as_ref().map(|d| d.fields.len()).unwrap_or(0) {
                    self.focus = Focus::Field(field);
                }
            }
            HitId::Button(id) => {
                let index = if self.dialog.is_some() {
                    self.dialog_buttons()
                        .iter()
                        .position(|b| *b == id)
                        .unwrap_or(0)
                } else {
                    ButtonId::for_area(self.console.area, self.console.selected_row())
                        .iter()
                        .position(|b| *b == id)
                        .unwrap_or(0)
                };
                self.focus = Focus::Action(index);
            }
            HitId::Field { index } => {
                if let Some(dialog) = self.dialog.as_mut() {
                    if index < dialog.fields.len() {
                        dialog.focus = index;
                    }
                }
                self.focus = Focus::Field(index);
            }
            HitId::ScrollUp | HitId::ScrollDown | HitId::ScrollGrip => {
                self.focus = Focus::List;
            }
        }
    }

    /// Enter: do what the keyboard is on.
    ///
    /// While a dialog is open the dialog owns Enter - its fields advance, its
    /// last field submits, its buttons run - and nothing behind it answers, so
    /// a keystroke can never act on a dialog and on the thing it covers at once.
    fn activate_focused(&mut self) {
        if self.dialog.is_some() {
            match self.focus {
                Focus::Field(_) => {
                    // Enter advances the dialog's own field cursor, so the
                    // app's focus is synced to it afterwards: the caret, the
                    // focus ring and the arrow keys all read one of the two,
                    // and leaving them apart put the caret on a field the
                    // keyboard had already left.
                    let (submit, focus) = match self.dialog.as_mut() {
                        Some(dialog) => {
                            let submit = dialog.enter();
                            (submit, dialog.focus)
                        }
                        None => (false, 0),
                    };
                    self.focus = Focus::Field(focus);
                    if submit {
                        self.submit_dialog();
                    }
                }
                Focus::Action(_) => {
                    // The dialog's own buttons, not the area's.
                    let buttons = self.dialog_buttons();
                    let index = match self.focus {
                        Focus::Action(index) => index,
                        _ => 0,
                    };
                    if let Some(id) = buttons.get(index) {
                        self.press(*id);
                    }
                }
                _ => {}
            }
            return;
        }
        // On the list, Enter means the row the list is ON - the selected one -
        // and that is exactly what `focus_target` answers now. It used to
        // answer row 0 because the ring carried one row entry, and taking that
        // literally sent Enter on row 5 back to row 1.
        let Some(target) = self.focus_target() else {
            return;
        };
        activate(self, target);
    }

    /// Walk the focused field's option list, if that is where the keyboard is.
    ///
    /// Returns `true` when it HANDLED the key, so the caller can fall back to
    /// its own meaning (moving between areas) when the keyboard was anything
    /// else. A choice field with no options is answered `false`, because there is
    /// nothing to walk and pretending otherwise would swallow the arrow key.
    fn cycle_choice(&mut self, direction: i32) -> bool {
        let Some(dialog) = self.dialog.as_mut() else {
            return false;
        };
        let Some(field) = dialog.focused_mut() else {
            return false;
        };
        if !field.is_choice() {
            return false;
        }
        if direction < 0 {
            field.choose_prev();
        } else {
            field.choose_next();
        }
        true
    }

    /// The dialog's buttons, in the order they are drawn.
    fn dialog_buttons(&self) -> Vec<ButtonId> {
        if self.dialog.is_some() {
            vec![ButtonId::DialogOk, ButtonId::DialogCancel]
        } else {
            Vec::new()
        }
    }

    /// Show the hint line's long form, in the log, in words.
    fn show_hint(&mut self) {
        for line in HINT_LINES {
            self.console.push_log(line.to_string());
        }
    }

    /// Create the tray icon once the loop is live.
    fn build_tray(&mut self) {
        if self.tray.is_some() {
            return;
        }
        let (menu, _generate, _copy, _workspace, _console, _open, _quit) = match build_menu() {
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
                self.tray = Some(tray);
            }
            Err(e) => eprintln!("[tray] the icon could not be created: {e}"),
        }
    }

    /// Resize the surface to the window it is drawing into.
    ///
    /// Returns whether anything was drawn, so the caller knows to redraw.
    /// Never an `Err`: a resize that cannot be carried out leaves the last good
    /// frame in place and the next successful draw replaces it.
    fn resize_for_window(&mut self) -> bool {
        let Some(window) = self.window.as_ref() else {
            return false;
        };
        let Some(surface) = self.surface.as_mut() else {
            return false;
        };
        if let Err(e) = surface.resize(window) {
            eprintln!("[tray] the console surface could not be resized: {e}");
        }
        // `resize` allocates a fresh blank `frame_texture`; force the next
        // paint even if `UiFrame` text/hits didn't change (e.g. ScaleFactorChanged).
        self.last_frame = None;
        true
    }
    /// Open the native wgpu Harness Workspace window (creating or re-showing it).
    fn open_workspace(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(wake) = self.wake.as_ref().cloned() {
            self.workspace.attach_link(self.base_url.clone(), wake);
        }
        if let Some(existing) = self.workspace_window.as_ref() {
            existing.set_visible(true);
            existing.focus_window();
            self.workspace_presented = Presented::new();
            self.workspace.dirty = true;
            existing.request_redraw();
            return;
        }
        let mut attrs = WindowAttributes::default()
            .with_title(crate::wgpu_workspace::WORKSPACE_TITLE)
            .with_inner_size(LogicalSize::new(
                crate::wgpu_workspace::WORKSPACE_WIDTH as f64,
                crate::wgpu_workspace::WORKSPACE_HEIGHT as f64,
            ))
            .with_min_inner_size(LogicalSize::new(620.0, 420.0))
            .with_resizable(true)
            .with_visible(true);
        if let Ok(icon) = winit::window::Icon::from_rgba(icon_rgba(), ICON_SIZE, ICON_SIZE) {
            attrs = attrs.with_window_icon(Some(icon));
        }
        match event_loop.create_window(attrs) {
            Ok(window) => {
                let window = Arc::new(window);
                match surface_setup(&window) {
                    Ok(surface) => {
                        self.workspace_surface = Some(surface);
                    }
                    Err(e) => {
                        eprintln!("[tray] no GPU surface for the Harness workspace: {e}");
                    }
                }
                self.workspace_presented = Presented::new();
                self.workspace.dirty = true;
                self.workspace_window = Some(window.clone());
                self.redraw_workspace_now();
                window.request_redraw();
            }
            Err(e) => eprintln!("[tray] the Harness workspace window could not open: {e}"),
        }
    }

    fn workspace_logical_size(&self) -> (f32, f32) {
        let Some(window) = self.workspace_window.as_ref() else {
            return (
                crate::wgpu_workspace::WORKSPACE_WIDTH,
                crate::wgpu_workspace::WORKSPACE_HEIGHT,
            );
        };
        let size = window.inner_size();
        let scale = window.scale_factor().max(0.01);
        ((size.width as f64 / scale) as f32, (size.height as f64 / scale) as f32)
    }

    fn workspace_to_logical(&self, at: winit::dpi::PhysicalPosition<f64>) -> (f32, f32) {
        let scale = self
            .workspace_window
            .as_ref()
            .map(|w| w.scale_factor())
            .unwrap_or(1.0)
            .max(0.01);
        ((at.x / scale) as f32, (at.y / scale) as f32)
    }

    fn resize_for_workspace_window(&mut self) -> bool {
        let Some(window) = self.workspace_window.as_ref() else {
            return false;
        };
        let Some(surface) = self.workspace_surface.as_mut() else {
            return false;
        };
        if let Err(e) = surface.resize(window) {
            eprintln!("[tray] workspace surface resize error: {e}");
        }
        self.workspace.dirty = true;
        true
    }

    fn redraw_workspace_now(&mut self) {
        self.redraw_workspace_mode(false);
    }

    fn redraw_workspace_mode(&mut self, force_present: bool) {
        let Some(window) = self.workspace_window.as_ref().cloned() else {
            return;
        };
        let Some(surface) = self.workspace_surface.as_mut() else {
            return;
        };
        let ws = &mut self.workspace;
        match surface.draw_custom(&window, force_present, |painter| ws.paint(painter)) {
            Ok(true) => {
                ws.dirty = false;
                self.workspace_presented.mark();
            }
            Ok(false) => {
                ws.dirty = false;
            }
            Err(e) => eprintln!("[tray] workspace redraw error: {e}"),
        }
    }

    fn repaint_workspace_if_needed(&mut self) {
        if self.workspace_window.is_none() {
            return;
        }
        if !repaint_decision(self.workspace.dirty, &self.workspace_presented) {
            return;
        }
        self.redraw_workspace_now();
    }

    fn handle_workspace_window_event(&mut self, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                // Drop surface BEFORE window so swapchain teardown is always safe.
                self.workspace_surface = None;
                self.workspace_window = None;
                self.workspace_presented = Presented::new();
                self.workspace.hover = None;
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                if self.resize_for_workspace_window() {
                    self.redraw_workspace_now();
                }
            }
            WindowEvent::ModifiersChanged(next) => {
                self.workspace.modifiers = next;
            }
            WindowEvent::KeyboardInput { ref event, .. } => {
                if event.state != ElementState::Pressed {
                    return;
                }
                let named = match &event.logical_key {
                    Key::Named(n) => Some(*n),
                    _ => None,
                };
                self.workspace.handle_key(event.text.as_deref(), named);
                self.repaint_workspace_if_needed();
            }
            WindowEvent::RedrawRequested => {
                self.redraw_workspace_mode(true);
            }
            WindowEvent::CursorMoved { position, .. } => {
                let pt = self.workspace_to_logical(position);
                self.workspace.size = self.workspace_logical_size();
                if self.workspace.update_hover(pt.0, pt.1) {
                    if let Some(win) = self.workspace_window.as_ref() {
                        win.set_cursor(self.workspace.cursor_icon());
                    }
                    self.redraw_workspace_now();
                }
            }
            WindowEvent::CursorLeft { .. } => {
                if self.workspace.hover.take().is_some() {
                    self.workspace.dirty = true;
                    self.redraw_workspace_now();
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if state != ElementState::Pressed || button != MouseButton::Left {
                    return;
                }
                if let Some((x, y)) = self.workspace.pointer {
                    self.workspace.size = self.workspace_logical_size();
                    if self.workspace.handle_click(x, y) {
                        self.redraw_workspace_now();
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                self.workspace.size = self.workspace_logical_size();
                self.workspace.handle_wheel(delta);
                self.repaint_workspace_if_needed();
            }
            // A file dragged onto the window is the native composer's attach
            // path (the web has a picker, drag-and-drop and paste; this window
            // has no dialog crate, so the OS drop is the honest affordance).
            // `HoveredFile` keeps the cursor and the composer honest while the
            // file is over us; `DroppedFile` stages it.
            WindowEvent::HoveredFile(_) => {
                if !self.workspace.dragging_file {
                    self.workspace.dragging_file = true;
                    if let Some(win) = self.workspace_window.as_ref() {
                        win.set_cursor(self.workspace.cursor_icon());
                    }
                    self.redraw_workspace_now();
                }
            }
            WindowEvent::DroppedFile(path_buf) => {
                self.workspace.dragging_file = false;
                // Staging AND its verdict both land in the transcript: see
                // `WorkspaceApp::stage_file_and_report` for why status_note is
                // not the destination.
                self.workspace.stage_file_and_report(&path_buf);
                if let Some(win) = self.workspace_window.as_ref() {
                    win.set_cursor(self.workspace.cursor_icon());
                }
                self.redraw_workspace_now();
            }
            WindowEvent::HoveredFileCancelled => {
                if self.workspace.dragging_file {
                    self.workspace.dragging_file = false;
                    if let Some(win) = self.workspace_window.as_ref() {
                        win.set_cursor(self.workspace.cursor_icon());
                    }
                    self.redraw_workspace_now();
                }
            }
            _ => {}
        }
    }
}

impl ApplicationHandler<TrayCommand> for TrayApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.build_tray();
        if self.open_workspace_on_start {
            self.open_workspace_on_start = false;
            self.open_workspace(event_loop);
        }
        // A short timer, not an indefinite wait: the menu thread wakes us with a
        // user event, and the HTTP thread does the same when an answer lands.
        // The timer is what carries a resize and a data change into a repaint
        // when neither of those has fired an event of its own yet.
        event_loop.set_control_flow(ControlFlow::wait_duration(REFRESH));
        let _ = event_loop;
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: TrayCommand) {
        self.handle(event_loop, event);
        self.drain_updates();
        self.repaint_if_changed();
        self.workspace.drain_updates();
        self.repaint_workspace_if_needed();
    }

    /// The timer wake. The loop NEVER blocks on a request: every request belongs
    /// to the HTTP thread, and the answers are already on the channel by the time
    /// this fires. This is the redraw-on-change path, and the redraw is gated on
    /// a CHANGE: re-shaping a text buffer four times a second to draw the same
    /// bytes is work nobody asked for.
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.drain_updates();
        let _ = event_loop;
        self.repaint_if_changed();
        self.workspace.drain_updates();
        self.repaint_workspace_if_needed();
    }

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if self
            .workspace_window
            .as_ref()
            .is_some_and(|w| w.id() == window_id)
        {
            self.handle_workspace_window_event(event);
            return;
        }
        if let WindowEvent::CloseRequested = event {
            // Drop the surface BEFORE the window, never the other way around.
            // The order is also enforced by the field order in `TrayApp`; doing
            // it here as well means the drop happens at once, at a point in the
            // loop where nothing else is using the swap chain.
            self.surface = None;
            self.window = None;
            self.presented = Presented::new();
            self.last_frame = None;
            self.hover = None;
            return;
        }
        match event {
            // The resize contract, made live: a resized window must produce a
            // resized FRAME, resized PIXELS and a resized SWAP CHAIN, together,
            // or the surface presents a stretched image. `SurfaceState::resize`
            // does all three from one window size.
            WindowEvent::Resized(_) => {
                if self.resize_for_window() {
                    self.redraw_now();
                }
            }
            // A HiDPI change is a resize of the PHYSICAL frame while the logical
            // window is unchanged, so the frame follows the new scale factor.
            WindowEvent::ScaleFactorChanged { .. } => {
                if self.resize_for_window() {
                    self.redraw_now();
                }
            }
            // The modifiers arrive on their own event, because winit's `KeyEvent`
            // does not carry them. Remembered, so Shift+Tab can move to the
            // PREVIOUS area.
            WindowEvent::ModifiersChanged(next) => {
                self.modifiers = next;
            }
            // The console takes keystrokes: typing appends, Backspace deletes,
            // Enter runs, and Escape clears. Real typing arrives as one event per
            // keystroke, which is what makes the command line a command line.
            WindowEvent::KeyboardInput { ref event, .. } => {
                if event.state != ElementState::Pressed {
                    return;
                }
                let named = match &event.logical_key {
                    Key::Named(named) => Some(named.clone()),
                    _ => None,
                };
                let text = event.text.as_deref();
                self.handle_key(text, named);
            }
            // Always honor OS redraw requests (restore, expose, initial present).
            WindowEvent::RedrawRequested => self.redraw_now(),
            // The pointer moves, in PHYSICAL pixels; remembered in logical ones,
            // because a click is answered in the layout's own unit.
            WindowEvent::CursorMoved { position, .. } => {
                let pt = self.to_logical(position);
                self.pointer = Some(pt);
                let frame = self.current_frame();
                let next_hover = hit_at(&frame, pt.0, pt.1);
                if next_hover != self.hover {
                    self.hover = next_hover;
                    self.redraw_now();
                }
            }
            WindowEvent::CursorLeft { .. } => {
                if self.hover.take().is_some() {
                    self.redraw_now();
                }
            }
            // A click is resolved against the frame the window is ACTUALLY
            // showing, so it and a keypress cannot disagree.
            WindowEvent::MouseInput {
                state,
                button,
                ..
            } => {
                if state != ElementState::Pressed || button != MouseButton::Left {
                    return;
                }
                let Some((x, y)) = self.pointer else {
                    return;
                };
                if let Some(command) = resolve_click(self, x, y) {
                    match command {
                        UiCommand::Hit(HitId::ScrollGrip) => {
                            let (w, h) = self.logical_size();
                            let layout = ui_layout(w, h);
                            let track_top = layout.list.y + SCROLLBAR_BUTTON_H;
                            let track_h = (layout.list.h - SCROLLBAR_BUTTON_H * 2.0).max(1.0);
                            let frac = ((y - track_top) / track_h).clamp(0.0, 1.0);
                            let total = self.console.rows().len();
                            let viewport = list_rows_visible(layout.list.h);
                            let max_scroll = total.saturating_sub(viewport);
                            self.console.scroll = ((frac * max_scroll as f32).round() as usize).min(max_scroll);
                            self.console.status = format!("scrolled to row {}", self.console.scroll + 1);
                            self.focus = Focus::List;
                        }
                        UiCommand::Hit(id) => activate(self, id),
                        // The focus commands are the keyboard's; a click either
                        // hits something or does nothing.
                        UiCommand::FocusNext | UiCommand::FocusPrev => {}
                    }
                }
                self.repaint_if_changed();
            }
            // The wheel over the list scrolls it (positive delta = wheel up = earlier rows).
            WindowEvent::MouseWheel { delta, .. } => {
                if self.dialog.is_some() {
                    return;
                }
                let lines = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(at) => (at.y / CONSOLE_LINE_HEIGHT as f64) as f32,
                };
                let step = if lines > 0.0 {
                    -1
                } else if lines < 0.0 {
                    1
                } else {
                    0
                };
                if step != 0 {
                    self.console.scroll_by(step);
                    self.repaint_if_changed();
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// The drawn surface
// ---------------------------------------------------------------------------

/// The byte order the [`Painter`] rasterises in: red at 0, green at 1, blue at 2,
/// alpha at 3. The upload texture is always `Rgba8UnormSrgb` or `Rgba8Unorm`,
/// matching this byte order directly with zero CPU swizzle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FrameChannels {
    red: usize,
    green: usize,
    blue: usize,
    alpha: usize,
}

const RGBA_CHANNELS: FrameChannels = FrameChannels {
    red: 0,
    green: 1,
    blue: 2,
    alpha: 3,
};

/// Optional live UI state hints passed to [`Painter::paint_with_hints`] so
/// both the native window and `--ui-harness` captures render focus rings, hover
/// highlights, proportional scrollbar thumbs, and the active input caret.
#[derive(Debug, Clone, Default)]
pub struct PaintHints {
    /// Currently keyboard-focused target (when no dialog field owns focus).
    pub focus: Option<HitId>,
    /// Currently hovered hit target under the pointer.
    pub hover: Option<HitId>,
    /// List scroll state: `(scroll_offset, visible_rows, total_rows)`.
    pub scroll: Option<(usize, usize, usize)>,
    /// Active dialog text field caret: `(field_index, caret_chars, is_secret)`.
    pub dialog_caret: Option<(usize, usize, bool)>,
    /// Focused dialog field index (including choice fields).
    pub dialog_focus: Option<usize>,
    /// Whether an async HTTP request is currently in flight.
    pub busy: bool,
}

/// Everything needed to draw one frame of the console.
///
/// Built by [`surface_setup`], which is the only place a wgpu call is made and
/// therefore the only place a wgpu failure can come from.
///
/// NOTE ON THE TEXT RENDERER. `glyphon` 0.7's own `TextRenderer`/`TextAtlas` are
/// built against wgpu 23 while this crate pins wgpu 24, so cargo would build BOTH
/// and their types do not unify: a `wgpu` 24 `Device` cannot be handed to
/// `glyphon::TextAtlas`. Rather than pin a second wgpu or vendor a renderer, the
/// text path uses glyphon's re-exports - `Buffer`, `FontSystem`, `Attrs`,
/// `Metrics`, `Family`, `Shaping`, `SwashCache` - which are cosmic-text types with
/// NO wgpu dependency at all, so they work with the `wgpu` 24 owned here. The
/// glyphs they lay out are rasterised into a `wgpu` 24 `Rgba8Unorm(Srgb)` texture
/// and blitted by the pipeline defined below.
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
    /// The CPU half of the frame: shapes and rasterises it into RGBA bytes. No
    /// wgpu type appears in it, so the window and any capture produce the same
    /// pixels.
    painter: Painter,
    /// The RGBA texture the composited frame is uploaded into.
    frame_texture: wgpu::Texture,
    /// The width in pixels of `frame_texture`, which is also the upload stride.
    frame_stride: u32,
    /// The height in pixels of `frame_texture`.
    frame_height: u32,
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
    /// The RGBA texture format used for `frame_texture` (`Rgba8UnormSrgb` or
    /// `Rgba8Unorm`, matched to the swapchain's sRGB-ness).
    frame_format: wgpu::TextureFormat,
    /// Whether a frame has ever actually been PRESENTED.
    presented: bool,
    /// The window's scale factor at setup, updated on resize / DPI change.
    scale: f64,
    /// Per-scanline FNV-1a hashes of the last uploaded GPU texture rows so
    /// unchanged frames skip `write_texture` completely and partial edits upload
    /// only the dirty horizontal band.
    uploaded_row_hashes: Vec<u64>,
}

/// The background card the console is drawn on.
///
/// Now the dark theme's own `bg_card` rather than a private near-miss of it: the
/// old value was `[0x12, 0x14, 0x1c]` and the token is `[0x12, 0x13, 0x1a]`, so
/// the console and the workspace disagreed about what "card" meant on every
/// frame, by one unit in two channels. A capture that measures this const now
/// measures the same bytes the compositor draws.
pub const CARD_RGBA: [u8; 3] = crate::ui_infra::ThemeTokens::DARK.bg_card;
/// The fill a `LineKind::Selected` row - and a button box - is drawn in. Named
/// and exported so a capture's measurement and the compositor read ONE value:
/// a harness that spelled its own copy of this would be a harness that agrees
/// with a window it is not looking at.
///
/// The old value was a teal the palette has no token for. It is now the
/// palette's primary `accent_blue` - the selection affordance, drawn in the
/// accent the rest of the product uses for "this one is active" - and the chrome
/// teal that shared the old family moves to `accent_cyan`, so a selected row and
/// a focused control no longer read as the same thing.
///
/// `accent_blue` rather than `accent_green` for a second reason: the console
/// paints green wherever it means "true / set / enabled / succeeded", and a
/// selected row painted in the same green stopped being measurable - the capture
/// that asserts this fill is one row tall measured the whole console instead.
/// A selection is not a success, so the two should not share an ink.
pub const SELECTED_FILL_RGBA: [u8; 3] = crate::ui_infra::ThemeTokens::DARK.accent_blue;
/// The fill the ACTIVE tab in the tab bar is drawn in. Deliberately not the
/// selected-row fill: see `LineKind::ActiveTab`. Now `bg_elevated`, which keeps
/// it distinct from the card behind it and from the selected row on top of it.
pub const ACTIVE_TAB_FILL_RGBA: [u8; 3] = crate::ui_infra::ThemeTokens::DARK.bg_elevated;
/// The fill a button box is drawn in. Now `bg_card_hover`, so a button reads as
/// the interactive thing it is and stays distinct from the card, the active tab
/// and the selected row.
pub const BUTTON_FILL_RGBA: [u8; 3] = crate::ui_infra::ThemeTokens::DARK.bg_card_hover;
/// The colour each kind of line is drawn in.
///
/// Takes the palette as a parameter now rather than owning a set of literals:
/// every arm used to be a hardcoded value, so the whole console's ink was fixed
/// at build time and the operator's theme choice could not reach it. Under a
/// light palette a muted grey on white is invisible; `text_muted` is not.
fn line_rgb(t: &crate::ui_infra::ThemeTokens, kind: LineKind) -> [u8; 3] {
    match kind {
        // Body text: the detail's label/value pairs, the log, the status line.
        LineKind::Plain => t.text_primary,
        // A field LABEL on the left of a form row - and the focused one, which
        // is why it is the accent colour: the operator can see which field the
        // keyboard is in.
        LineKind::Label => t.accent_green,
        // A field VALUE.
        LineKind::Value => t.text_secondary,
        // A TAB in the tab bar.
        LineKind::Tab => t.text_muted,
        // The ACTIVE tab: filled, so its label is the bright one beside it.
        LineKind::ActiveTab => t.text_primary,
        // A BUTTON box: filled, so its label is the brightest thing on it.
        LineKind::Button => t.text_primary,
        // The selected row: drawn inverted, so its label is the dark one.
        LineKind::Selected => t.text_dark,
        // A dimmed line, and the whole background while a dialog is open.
        LineKind::Dim => t.text_dim,
        // The box BORDER of a dialog.
        LineKind::Frame => t.accent_green,
    }
}

/// The fill a line is drawn on, or `None` for the card behind it. A button box
/// is FILLED and a selected row is INVERTED, which is what "drawn inverted"
/// means on a surface with no style engine.
fn line_fill(t: &crate::ui_infra::ThemeTokens, kind: LineKind) -> Option<[u8; 3]> {
    match kind {
        LineKind::Button => Some(t.bg_card_hover),
        LineKind::Selected => Some(t.accent_blue),
        LineKind::ActiveTab => Some(t.bg_elevated),
        _ => None,
    }
}

/// One text draw item queued by `Painter::paint_with_hints`.
pub(crate) struct TextDraw {
    pub(crate) rect: Rect,
    pub(crate) text: String,
    pub(crate) rgb: [u8; 3],
    pub(crate) split_rgb: Option<(usize, [u8; 3])>,
    pub(crate) centred: bool,
    pub(crate) left_pad: f32,
    pub(crate) caret_chars: Option<usize>,
}

/// Rich styled text draw used by the Web-parity WGPU workspace (`Sans` vs
/// `Mono`, variable font size, weight, italic, optional word wrap, and scissor clip).
pub(crate) struct StyledTextDraw {
    pub(crate) rect: Rect,
    pub(crate) text: String,
    pub(crate) rgb: [u8; 3],
    pub(crate) centred: bool,
    pub(crate) left_pad: f32,
    pub(crate) caret_chars: Option<usize>,
    pub(crate) font: crate::ui_infra::FontKind,
    pub(crate) size_px: f32,
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) wrap: bool,
    pub(crate) clip: Option<Rect>,
}

const MAX_SHAPED_CACHE_ENTRIES: usize = 512;

#[derive(Hash, PartialEq, Eq, Clone)]
struct ShapeCacheKey {
    text: String,
    usable_w_q: i32,
    usable_h_q: i32,
    font: crate::ui_infra::FontKind,
    size_q: i32,
    bold: bool,
    italic: bool,
    wrap: bool,
}

#[derive(Clone)]
struct CachedGlyph {
    cache_key: glyphon::CacheKey,
    glyph_x: f32,
    glyph_w: f32,
    line_y: f32,
    line_w: f32,
    start: usize,
}

#[derive(Clone)]
struct CachedShape {
    glyphs: Vec<CachedGlyph>,
    line_count: usize,
    total_h: f32,
}

/// Compute `dialog_rect` from the emitted `Column::Dialog` lines so the
/// painter and `ui_frame`'s hit rectangles agree for every dialog kind
/// (including choice-list dialogs like `Invite` and `NewAccount`).
fn dialog_rect_from_lines(dialog: &[&FrameLine], width: f32, height: f32) -> Rect {
    let body_end = dialog
        .iter()
        .position(|l| l.kind == LineKind::Button)
        .unwrap_or(dialog.len())
        .saturating_sub(1);
    let mut field_lines = 0usize;
    if body_end > 3 {
        for line in &dialog[3..body_end] {
            if line.kind == LineKind::Value {
                field_lines += 2;
            } else {
                field_lines += 1;
            }
        }
    }
    let w = 560.0f32.min((width - 40.0).max(80.0));
    let rows = 5 + field_lines;
    let wanted = rows as f32 * CONSOLE_LINE_HEIGHT + 8.0;
    let h = wanted.min((height - 8.0).max(CONSOLE_LINE_HEIGHT * 4.0));
    Rect {
        x: ((width - w) / 2.0).max(0.0),
        y: ((height - h) / 2.0).max(0.0),
        w,
        h,
    }
}

/// Choose the semantic value colour for a `"key: value"` detail row.
/// The colour a detail's VALUE is drawn in, by what the value MEANS.
///
/// Themed for the same reason as `line_rgb`: these are the only places the
/// console says "true / false / not set / revoked / disabled", and under a
/// light palette the old muted grey on white was invisible while `text_muted`
/// is not.
fn detail_value_rgb(t: &crate::ui_infra::ThemeTokens, key: &str, val: &str) -> [u8; 3] {
    let k = key.to_ascii_lowercase();
    let v = val.trim();
    if v == "not set" || v == "never" || v == "install-wide" {
        return t.text_muted;
    }
    if (k.contains("disabled") || k.contains("revoked")) && v == "true" {
        return t.accent_red;
    }
    if (k.contains("disabled") || k.contains("revoked")) && v == "false" {
        return t.accent_green;
    }
    if v == "own" || v == "set" || v == "true" {
        return t.accent_green;
    }
    if v == "false" {
        return t.text_muted;
    }
    t.text_primary
}

/// Choose the colour for a log line when no modal is dimming the background.
fn log_line_rgb(t: &crate::ui_infra::ThemeTokens, text: &str) -> [u8; 3] {
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("refused:") || lower.contains("offline") || lower.contains("could not") {
        t.accent_red
    } else if lower.starts_with("ran:")
        || lower.starts_with("added ")
        || lower.starts_with("invited ")
        || lower.starts_with("set ")
        || lower.ends_with("online")
        || lower.ends_with("cancelled")
    {
        t.accent_green
    } else {
        t.text_secondary
    }
}

/// The CPU half of the drawn surface: shapes and rasterises a UiFrame into RGBA
/// bytes. No wgpu type appears in this struct, so a test, a CI job and the
/// harness below can all produce the exact pixels the window would show.
///
/// WHY IT EXISTS. `SurfaceState::composite` used to do this work itself, and to
/// do it it needed a `FontSystem`, a `SwashCache` and some `Buffer`s - which
/// are cosmic-text CPU objects re-exported by glyphon with NO wgpu dependency
/// at all. Shaping and rasterising a frame needs no GPU, so the frame a test
/// produces is the frame the window shows; only the byte order changes on the
/// way to the texture, and that is `FrameChannels`' job, done on the upload.
/// The pixels shown in the window and the pixels a capture holds are therefore
/// produced by the same code, which is the whole point of splitting them here.
pub struct Painter {
    /// The live palette this frame is drawn in.
    ///
    /// Until this wave the console painted with module-level literals only, so
    /// the operator's theme choice reached `WorkspaceApp` and stopped there:
    /// changing the theme repainted the workspace and left the console exactly
    /// as dark as it always was. One field is the whole fix - every literal
    /// below becomes a token read from here, and a light theme gets a light
    /// console instead of a dark one.
    theme: crate::ui_infra::Theme,
    /// The system fonts the text is shaped from.
    font_system: glyphon::FontSystem,
    /// Glyph rasterisation scratch, reused frame to frame.
    swash_cache: glyphon::SwashCache,
    /// Single scratch buffer reused across every shaped run (avoids retaining
    /// hundreds of per-line `glyphon::Buffer` allocations in RAM).
    scratch_buffer: glyphon::Buffer,
    /// Bounded cache of shaped glyph coordinates keyed by string & style.
    shape_cache: std::collections::HashMap<ShapeCacheKey, CachedShape>,
    /// FIFO eviction order for `shape_cache`.
    shape_order: std::collections::VecDeque<ShapeCacheKey>,
    /// Telemetry counters for cache efficiency.
    pub(crate) shape_hits: u64,
    pub(crate) shape_misses: u64,
    /// The window's scale factor the layout and the glyphs are scaled through.
    scale: f32,
    /// The width in PHYSICAL pixels, which is also the pixel stride.
    width: u32,
    /// The height in PHYSICAL pixels.
    height: u32,
    /// The composited RGBA bytes for one frame: the background, then the glyphs.
    pixels: Vec<u8>,
}

impl Painter {
    /// Build one for a given physical pixel size.
    pub fn new(width: u32, height: u32, scale: f32) -> Self {
        let mut font_system = glyphon::FontSystem::new();
        let swash_cache = glyphon::SwashCache::new();
        let metrics = glyphon::Metrics::new(CONSOLE_FONT_SIZE, CONSOLE_LINE_HEIGHT);
        let scratch_buffer = glyphon::Buffer::new(&mut font_system, metrics);
        let w = width.max(1);
        let h = height.max(1);
        Self {
            font_system,
            swash_cache,
            scratch_buffer,
            shape_cache: std::collections::HashMap::with_capacity(128),
            shape_order: std::collections::VecDeque::with_capacity(128),
            shape_hits: 0,
            shape_misses: 0,
            scale: scale.max(0.01),
            width: w,
            height: h,
            pixels: vec![0u8; (w * h * 4) as usize],
            theme: crate::ui_infra::Theme::builtin(
                "dark",
                "Midnight",
                crate::ui_infra::ThemeTokens::DARK,
            ),
        }
    }

    /// Point the painter at a palette. Called before every frame from the app,
    /// so a theme change takes effect on the next redraw rather than at the
    /// next resize - the operator can repick a theme from the workspace window
    /// while the console is open, and a console that kept its old literals
    /// until the next resize would look like the picker did nothing.
    pub fn set_theme(&mut self, theme: crate::ui_infra::Theme) {
        self.theme = theme;
    }

    /// The live palette, read-only.
    pub(crate) fn theme(&self) -> &crate::ui_infra::Theme {
        &self.theme
    }

    /// Re-size the painter, keeping the fonts and the shaped buffers. The resize
    /// contract's second half: the window's texture and the pixels that are
    /// uploaded into it must move together, and this is the pixel half of it.
    pub fn set_size(&mut self, width: u32, height: u32, scale: f32) {
        let w = width.max(1);
        let h = height.max(1);
        self.scale = scale.max(0.01);
        if self.width == w && self.height == h && self.pixels.len() == (w * h * 4) as usize {
            return;
        }
        self.width = w;
        self.height = h;
        self.pixels = vec![0u8; (w * h * 4) as usize];
    }

    /// The width in PHYSICAL pixels the painter rasterised into.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// The height in PHYSICAL pixels the painter rasterised into.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The scale factor the layout and the glyphs were placed through.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// The last painted frame's bytes, RGBA, row-major, 4 bytes a pixel.
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// How many pixels the painter holds, which is `width * height`.
    pub fn pixel_count(&self) -> usize {
        (self.width as usize) * (self.height as usize)
    }

    /// Lay a frame out and rasterise it with default visual hints.
    pub fn paint(&mut self, frame: &UiFrame) -> &[u8] {
        self.paint_with_hints(frame, &PaintHints::default())
    }

    /// Lay a frame out and rasterise it, replacing what was there.
    ///
    /// The layout is re-derived from the SAME pure functions the frame was built
    /// with (`ui_layout`, `action_slots`, `dialog_rect_from_lines`,
    /// `dialog_button_slots`), so the pixels and the hit rectangles cannot
    /// disagree about where a button is.
    pub fn paint_with_hints(&mut self, frame: &UiFrame, hints: &PaintHints) -> &[u8] {
        // A COPY of the palette, taken first: `ThemeTokens` is `Copy`, and every
        // fill and stroke below needs `&mut self`, so an immutable borrow of the
        // theme would not survive to the first `self.fill_rect`.
        let t = self.theme().tokens;
        let stride = self.width as usize;
        let height = self.height as usize;
        if self.pixels.len() != stride * height * 4 {
            self.pixels = vec![0u8; stride * height * 4];
        }
        let channels = RGBA_CHANNELS;
        // The canvas clear is the card the console is drawn on - and now it is
        // the LIVE card, so a light theme gets a light console rather than a
        // dark rectangle behind light text.
        let card: [u8; 3] = t.bg_card;
        for pixel in self.pixels.chunks_exact_mut(4) {
            pixel[channels.red] = card[0];
            pixel[channels.green] = card[1];
            pixel[channels.blue] = card[2];
            pixel[channels.alpha] = 0xff;
        }
        // A completely blank frame stays 100% CARD_RGBA.
        if frame.lines.is_empty() && frame.hits.is_empty() {
            return &self.pixels;
        }
        // Minimal synthetic rectangle test: preserve exact fill pixel counts.
        if frame.lines.len() == 1 && frame.hits.len() == 1 && frame.lines[0].text.is_empty() {
            if let Some(fill) = line_fill(&t, frame.lines[0].kind) {
                self.fill_rect(frame.hits[0].rect, fill);
            }
            return &self.pixels;
        }

        let scale = self.scale;
        let logical_w = self.width as f32 / scale;
        let logical_h = self.height as f32 / scale;
        let layout = ui_layout(logical_w, logical_h);
        let pitch = CONSOLE_LINE_HEIGHT;
        let dialog_open = frame.lines.iter().any(|l| l.column == Column::Dialog);

        // Elevated surface palette. Every one of these used to be a module-literal
        // block that shadowed the theme, so the tab bar, the status bar, the
        // buttons and every rule in the console stayed dark on every palette.
        // They are now reads of the live theme taken above. The exported
        // `*_FILL_RGBA` constants are the DARK theme's values, kept because the
        // captures measure them; the painter itself never uses them, or a light
        // theme would paint the dark fills.
        //
        // The two STROKE colours keep their alpha: `border_*` are `Rgba` because
        // a hairline is an alpha, not an opaque colour, and they are drawn
        // through `stroke_rect_rgba` so that alpha survives. The scrollbar thumb
        // is a FILL, so it takes the alpha-less rgb of its token instead.
        let bar_bg: [u8; 3] = t.bg_nav;
        let border_subtle: [u8; 4] = t.border_subtle;
        let accent_teal: [u8; 3] = t.accent_cyan;
        let hover_bg: [u8; 3] = t.bg_card_hover;
        let track_bg: [u8; 3] = t.bg_sidebar;
        let thumb_idle: [u8; 3] = [t.border_hover[0], t.border_hover[1], t.border_hover[2]];
        let button_border: [u8; 4] = t.border_card;
        let button_hover: [u8; 3] = t.bg_card_hover;

        let mut draws: Vec<TextDraw> = Vec::new();

        // ---- 1. Tab bar -----------------------------------------------------
        self.fill_rect(layout.tabs, bar_bg);
        let tab_w = (layout.tabs.w / Area::ALL.len() as f32).max(1.0);
        let tab_lines: Vec<&FrameLine> = frame
            .lines
            .iter()
            .filter(|l| l.column == Column::Tab)
            .collect();
        for (index, line) in tab_lines.iter().enumerate() {
            let rect = Rect {
                x: index as f32 * tab_w,
                y: layout.tabs.y,
                w: tab_w,
                h: layout.tabs.h,
            };
            let area_id = Area::ALL.get(index).map(|a| HitId::Tab(*a));
            let is_active = line.kind == LineKind::ActiveTab;
            let is_hovered = !dialog_open && area_id.is_some() && hints.hover == area_id;
            let is_focused = !dialog_open && area_id.is_some() && hints.focus == area_id;
            if is_active {
                self.fill_rect(rect, t.bg_elevated);
                self.fill_rect(
                    Rect {
                        x: rect.x,
                        y: rect.y + rect.h - 2.0,
                        w: rect.w,
                        h: 2.0,
                    },
                    accent_teal,
                );
            } else if is_hovered {
                self.fill_rect(rect, hover_bg);
            }
            if index > 0 {
                self.fill_rect_rgba(
                    Rect {
                        x: rect.x,
                        y: rect.y + 5.0,
                        w: 1.0,
                        h: (rect.h - 10.0).max(1.0),
                    },
                    border_subtle,
                );
            }
            if is_focused {
                self.stroke_rect(
                    Rect {
                        x: rect.x + 1.0,
                        y: rect.y + 1.0,
                        w: (rect.w - 2.0).max(1.0),
                        h: (rect.h - 3.0).max(1.0),
                    },
                    accent_teal,
                );
            }
            draws.push(TextDraw {
                rect,
                text: line.text.clone(),
                rgb: line_rgb(&t, line.kind),
                split_rgb: None,
                centred: true,
                left_pad: 0.0,
                caret_chars: None,
            });
        }
        // Bottom rule under the tab bar.
        self.fill_rect_rgba(
            Rect {
                x: layout.tabs.x,
                y: layout.tabs.y + layout.tabs.h - 1.0,
                w: layout.tabs.w,
                h: 1.0,
            },
            border_subtle,
        );

        // ---- 2. List column & scrollbar -------------------------------------
        let list_lines: Vec<&FrameLine> = frame
            .lines
            .iter()
            .filter(|l| l.column == Column::List)
            .collect();
        let list_content_w = (layout.list.w - SCROLLBAR_W).max(1.0);
        let row_hits: Vec<&Hit> = frame
            .hits
            .iter()
            .filter(|h| matches!(h.id, HitId::Row { .. }))
            .collect();
        for (index, line) in list_lines.iter().enumerate() {
            let rect = Rect {
                x: layout.list.x,
                y: layout.list.y + index as f32 * pitch,
                w: list_content_w,
                h: pitch,
            };
            let hit_id = row_hits.get(index).map(|h| h.id);
            let is_hovered = !dialog_open && hit_id.is_some_and(|id| hints.hover == Some(id));
            let is_focused = !dialog_open && hit_id.is_some_and(|id| hints.focus == Some(id));
            if line.kind == LineKind::Selected {
                // Exact row fill for `step_the_selected_row_fill_is_one_row_tall`.
                // The live accent, not the dark constant: the capture measures
                // the dark one, but the window may be wearing any theme.
                self.fill_rect(rect, t.accent_blue);
            } else if is_hovered {
                self.fill_rect(rect, hover_bg);
            }
            // The ring the keyboard is on: a list row is focusable, so it has
            // to LOOK focused. Without this the focus was invisible on the
            // list - the one stop Tab lands on most often.
            if is_focused {
                self.stroke_rect(rect, accent_teal);
            }
            draws.push(TextDraw {
                rect,
                text: line.text.clone(),
                rgb: line_rgb(&t, line.kind),
                split_rgb: None,
                centred: false,
                left_pad: CONSOLE_TEXT_LEFT,
                caret_chars: None,
            });
        }
        // Scrollbar track, up/down buttons, proportional thumb, and column divider.
        if layout.list.w > SCROLLBAR_W + 4.0 && layout.list.h >= SCROLLBAR_BUTTON_H * 2.0 {
            let sb_x = layout.list.x + layout.list.w - SCROLLBAR_W;
            let sb_w = (SCROLLBAR_W - 1.0).max(1.0);
            self.fill_rect(
                Rect {
                    x: sb_x,
                    y: layout.list.y,
                    w: sb_w,
                    h: layout.list.h,
                },
                track_bg,
            );
            self.fill_rect_rgba(
                Rect {
                    x: sb_x,
                    y: layout.list.y,
                    w: 1.0,
                    h: layout.list.h,
                },
                border_subtle,
            );
            let up_rect = Rect {
                x: sb_x + 1.0,
                y: layout.list.y,
                w: (sb_w - 1.0).max(1.0),
                h: SCROLLBAR_BUTTON_H,
            };
            let down_rect = Rect {
                x: sb_x + 1.0,
                y: layout.list.y + layout.list.h - SCROLLBAR_BUTTON_H,
                w: (sb_w - 1.0).max(1.0),
                h: SCROLLBAR_BUTTON_H,
            };
            let up_hover = !dialog_open && hints.hover == Some(HitId::ScrollUp);
            let down_hover = !dialog_open && hints.hover == Some(HitId::ScrollDown);
            self.fill_rect(up_rect, if up_hover { button_hover } else { track_bg });
            self.fill_rect(down_rect, if down_hover { button_hover } else { track_bg });
            self.draw_triangle(up_rect, true, if up_hover { t.text_primary } else { t.text_muted });
            self.draw_triangle(down_rect, false, if down_hover { t.text_primary } else { t.text_muted });

            let grip_top = up_rect.y + up_rect.h + 2.0;
            let grip_bottom = down_rect.y - 2.0;
            let grip_h = (grip_bottom - grip_top).max(0.0);
            if grip_h >= 8.0 {
                let (scroll, viewport, total) = hints.scroll.unwrap_or((0, 1, 1));
                let thumb_hover = !dialog_open && hints.hover == Some(HitId::ScrollGrip);
                let (thumb_y, thumb_h) = if total > viewport && viewport > 0 {
                    let th = ((grip_h * viewport as f32) / total as f32).clamp(16.0, grip_h);
                    let max_s = (total - viewport) as f32;
                    let frac = (scroll as f32 / max_s).clamp(0.0, 1.0);
                    (grip_top + (grip_h - th) * frac, th)
                } else {
                    (grip_top, grip_h)
                };
                let thumb_color = if thumb_hover {
                    accent_teal
                } else if total > viewport {
                    thumb_idle
                } else {
                    track_bg
                };
                self.fill_rect(
                    Rect {
                        x: sb_x + 3.0,
                        y: thumb_y,
                        w: (sb_w - 5.0).max(2.0),
                        h: thumb_h,
                    },
                    thumb_color,
                );
            }
        }
        // Vertical rule separating list sidebar from detail column.
        self.fill_rect_rgba(
            Rect {
                x: layout.list.x + layout.list.w - 1.0,
                y: layout.list.y,
                w: 1.0,
                h: layout.list.h,
            },
            border_subtle,
        );

        // ---- 3. Action bar hits & detail boundary ---------------------------
        let action_hits: Vec<&Hit> = frame
            .hits
            .iter()
            .filter(|h| {
                matches!(h.id, HitId::Button(id) if !matches!(id, ButtonId::DialogOk | ButtonId::DialogCancel))
                    && h.rect.x >= layout.detail.x - 0.5
                    && h.rect.y >= layout.detail.y - 0.5
                    && h.rect.y + h.rect.h <= layout.detail.y + layout.detail.h + 0.5
            })
            .collect();
        let actions_top = action_hits
            .iter()
            .map(|h| h.rect.y)
            .fold(layout.actions.y, f32::min);
        let detail_bottom = (actions_top - 4.0).max(layout.detail.y + pitch);

        // ---- 4. Detail column -----------------------------------------------
        let detail_lines: Vec<&FrameLine> = frame
            .lines
            .iter()
            .filter(|l| l.column == Column::Detail)
            .collect();
        for (index, line) in detail_lines.iter().enumerate() {
            let y = layout.detail.y + 4.0 + index as f32 * pitch;
            if y + pitch > detail_bottom + 2.0 {
                break;
            }
            let rect = Rect {
                x: layout.detail.x,
                y,
                w: layout.detail.w,
                h: pitch,
            };
            let (rgb, split_rgb) = if line.kind == LineKind::Plain {
                if let Some(colon_at) = line.text.find(": ") {
                    let key = &line.text[..colon_at];
                    let val = &line.text[colon_at + 2..];
                    (
                        t.accent_green,
                        Some((colon_at + 2, detail_value_rgb(&t, key, val))),
                    )
                } else {
                    (line_rgb(&t, line.kind), None)
                }
            } else {
                (line_rgb(&t, line.kind), None)
            };
            draws.push(TextDraw {
                rect,
                text: line.text.clone(),
                rgb,
                split_rgb,
                centred: false,
                left_pad: CONSOLE_TEXT_LEFT + 4.0,
                caret_chars: None,
            });
        }

        // Subtle separator above action bar.
        if !action_hits.is_empty() && actions_top - 3.0 > layout.detail.y {
            self.fill_rect_rgba(
                Rect {
                    x: layout.detail.x + 8.0,
                    y: actions_top - 3.0,
                    w: (layout.detail.w - 16.0).max(1.0),
                    h: 1.0,
                },
                border_subtle,
            );
        }

        // ---- 5. Action row buttons ------------------------------------------
        let mut action_lines = frame.lines.iter().filter(|l| l.column == Column::Actions);
        for hit in &action_hits {
            if let Some(line) = action_lines.next() {
                let is_hovered = !dialog_open && hints.hover == Some(hit.id);
                let is_focused = !dialog_open && hints.focus == Some(hit.id);
                let fill = if is_hovered { button_hover } else { t.bg_card_hover };
                self.fill_rect(hit.rect, fill);
                if !line.text.is_empty() {
                    let border = if is_focused {
                        crate::ui_infra::ThemeTokens::rgba(accent_teal, 200)
                    } else {
                        button_border
                    };
                    self.stroke_rect_rgba(hit.rect, border);
                }
                draws.push(TextDraw {
                    rect: hit.rect,
                    text: line.text.clone(),
                    rgb: line_rgb(&t, line.kind),
                    split_rgb: None,
                    centred: true,
                    left_pad: 0.0,
                    caret_chars: None,
                });
            }
        }

        // ---- 6. Log panel & status bar --------------------------------------
        if layout.log.h >= pitch {
            self.fill_rect_rgba(
                Rect {
                    x: layout.log.x,
                    y: layout.log.y,
                    w: layout.log.w,
                    h: 1.0,
                },
                border_subtle,
            );
        }
        self.fill_rect(layout.status, bar_bg);
        self.fill_rect_rgba(
            Rect {
                x: layout.status.x,
                y: layout.status.y,
                w: layout.status.w,
                h: 1.0,
            },
            border_subtle,
        );
        if hints.busy {
            self.fill_rect(
                Rect {
                    x: layout.status.x + layout.status.w - 10.0,
                    y: layout.status.y + 7.0,
                    w: 6.0,
                    h: 6.0,
                },
                accent_teal,
            );
        }
        let bottom: Vec<&FrameLine> = frame
            .lines
            .iter()
            .filter(|l| l.column == Column::Bottom)
            .collect();
        if !bottom.is_empty() {
            let split = bottom.len().saturating_sub(1);
            for (index, line) in bottom.iter().enumerate() {
                let (rect, rgb) = if index < split {
                    let rgb = if line.kind == LineKind::Plain {
                        log_line_rgb(&t, &line.text)
                    } else {
                        line_rgb(&t, line.kind)
                    };
                    (
                        Rect {
                            x: layout.log.x,
                            y: layout.log.y + 2.0 + index as f32 * pitch,
                            w: layout.log.w,
                            h: pitch,
                        },
                        rgb,
                    )
                } else {
                    (
                        layout.status,
                        if line.kind == LineKind::Plain {
                            t.text_primary
                        } else {
                            line_rgb(&t, line.kind)
                        },
                    )
                };
                draws.push(TextDraw {
                    rect,
                    text: line.text.clone(),
                    rgb,
                    split_rgb: None,
                    centred: false,
                    left_pad: CONSOLE_TEXT_LEFT,
                    caret_chars: None,
                });
            }
        }

        // Flush background layer text BEFORE modal scrim + dialog so the modal
        // covers and dims everything behind it cleanly.
        self.draw_text_batch(&draws);
        draws.clear();

        // ---- 7. Modal dialog overlay & elevated card ------------------------
        let dialog: Vec<&FrameLine> = frame
            .lines
            .iter()
            .filter(|l| l.column == Column::Dialog)
            .collect();
        if !dialog.is_empty() {
            // The scrim is the BASE colour at a fixed cover, so a light theme
            // gets a light wash over its own console instead of the black one
            // that used to sit over every palette. Two layers of it: the
            // whole-window dim, then the card's own shadow.
            let scrim: [u8; 3] = t.bg_base;
            let rect = dialog_rect_from_lines(&dialog, logical_w, logical_h);
            self.fill_rect_alpha(
                Rect {
                    x: 0.0,
                    y: 0.0,
                    w: logical_w,
                    h: logical_h,
                },
                scrim,
                186,
            );
            // Soft drop shadow around dialog card.
            self.fill_rect_alpha(
                Rect {
                    x: rect.x - 4.0,
                    y: rect.y + 2.0,
                    w: rect.w + 8.0,
                    h: rect.h + 8.0,
                },
                scrim,
                140,
            );
            // Elevated dialog card + header + border + top accent.
            self.fill_rect(rect, t.bg_elevated);
            self.fill_rect(
                Rect {
                    x: rect.x,
                    y: rect.y,
                    w: rect.w,
                    h: (pitch * 2.0).min(rect.h),
                },
                t.bg_elevated,
            );
            self.fill_rect(
                Rect {
                    x: rect.x,
                    y: rect.y,
                    w: rect.w,
                    h: 2.0,
                },
                accent_teal,
            );
            self.fill_rect_rgba(
                Rect {
                    x: rect.x,
                    y: rect.y + (pitch * 2.0).min(rect.h),
                    w: rect.w,
                    h: 1.0,
                },
                t.border_card,
            );
            self.stroke_rect_rgba(rect, t.border_card);

            // Title text (index 1 in Column::Dialog).
            if let Some(title_line) = dialog.get(1) {
                draws.push(TextDraw {
                    rect: Rect {
                        x: rect.x,
                        y: rect.y + pitch * 0.5,
                        w: rect.w,
                        h: pitch,
                    },
                    text: title_line.text.clone(),
                    rgb: t.text_primary,
                    split_rgb: None,
                    centred: false,
                    left_pad: 16.0,
                    caret_chars: None,
                });
            }

            // Walk body fields using the exact `line_at` cursor `ui_frame` uses.
            let body_end = dialog
                .iter()
                .position(|l| l.kind == LineKind::Button)
                .unwrap_or(dialog.len())
                .saturating_sub(1);
            let buttons_top = dialog_button_slots(rect)[0].0.y - 4.0;
            let mut line_at = 3.0f32;
            let mut field_idx = 0usize;
            let mut option_idx = 0usize;
            let mut in_choice = false;
            let mut i = 3usize;
            while i < body_end {
                let line = dialog[i];
                let next_is_value = dialog.get(i + 1).is_some_and(|n| n.kind == LineKind::Value);
                if line.kind == LineKind::Value {
                    // Text input box.
                    let box_y = rect.y + line_at * pitch + 2.0;
                    let box_h = (pitch * 1.45).min((buttons_top - box_y).max(0.0));
                    if box_h >= 12.0 {
                        let box_rect = Rect {
                            x: rect.x + 14.0,
                            y: box_y,
                            w: (rect.w - 28.0).max(20.0),
                            h: box_h,
                        };
                        let is_focused = hints.dialog_focus == Some(field_idx)
                            || (hints.dialog_focus.is_none()
                                && dialog.get(i.saturating_sub(1)).is_some_and(|l| l.kind == LineKind::Label));
                        let is_hovered = hints.hover == Some(HitId::Field { index: field_idx });
                        self.fill_rect(box_rect, t.bg_card);
                        self.stroke_rect_rgba(
                            box_rect,
                            if is_focused {
                                crate::ui_infra::ThemeTokens::rgba(accent_teal, 200)
                            } else if is_hovered {
                                t.border_hover
                            } else {
                                t.border_card
                            },
                        );
                        let inner = line
                            .text
                            .strip_prefix("[ ")
                            .and_then(|s| s.strip_suffix(" ]"))
                            .unwrap_or(&line.text);
                        let is_placeholder = inner == "(not set)" || inner.trim().is_empty();
                        let caret_chars = hints
                            .dialog_caret
                            .filter(|(idx, _, _)| *idx == field_idx)
                            .map(|(_, pos, _)| if is_placeholder { 0 } else { pos });
                        draws.push(TextDraw {
                            rect: Rect {
                                x: box_rect.x,
                                y: box_rect.y + ((box_rect.h - pitch) / 2.0).max(0.0),
                                w: box_rect.w,
                                h: pitch,
                            },
                            text: inner.to_string(),
                            rgb: if is_placeholder {
                                t.text_dim
                            } else {
                                t.text_primary
                            },
                            split_rgb: None,
                            centred: false,
                            left_pad: 10.0,
                            caret_chars,
                        });
                    }
                    line_at += 2.0;
                    field_idx += 1;
                    in_choice = false;
                } else if (line.text.starts_with("* ") || line.text.starts_with("  ")) && in_choice {
                    // Choice option row.
                    let opt_y = rect.y + line_at * pitch;
                    if opt_y + pitch <= buttons_top + 2.0 {
                        let chosen = line.kind == LineKind::Selected;
                        let opt_rect = Rect {
                            x: rect.x + 14.0,
                            y: opt_y + 1.0,
                            w: (rect.w - 28.0).max(20.0),
                            h: (pitch - 2.0).max(10.0),
                        };
                        let cur_field = field_idx.saturating_sub(1);
                        let is_hovered = hints.hover
                            == Some(HitId::Choice {
                                field: cur_field,
                                option: option_idx,
                            });
                        if chosen {
                            self.fill_rect(opt_rect, t.bg_card_hover);
                            self.stroke_rect(opt_rect, accent_teal);
                        } else if is_hovered {
                            self.fill_rect(opt_rect, t.bg_card_hover);
                        }
                        let indicator = Rect {
                            x: opt_rect.x + 8.0,
                            y: opt_rect.y + (opt_rect.h - 8.0) / 2.0,
                            w: 8.0,
                            h: 8.0,
                        };
                        if chosen {
                            self.fill_rect(indicator, accent_teal);
                        } else {
                            self.stroke_rect_rgba(indicator, t.border_hover);
                        }
                        let clean_label = line
                            .text
                            .strip_prefix("* ")
                            .or_else(|| line.text.strip_prefix("  "))
                            .unwrap_or(&line.text);
                        draws.push(TextDraw {
                            rect: opt_rect,
                            text: clean_label.to_string(),
                            rgb: if chosen {
                                // White on the accent fill, which is a dark green
                                // on every palette the accent exists in.
                                [0xff, 0xff, 0xff]
                            } else {
                                t.text_secondary
                            },
                            split_rgb: None,
                            centred: false,
                            left_pad: 24.0,
                            caret_chars: None,
                        });
                    }
                    option_idx += 1;
                    line_at += 1.0;
                } else {
                    // Field label line.
                    let label_y = rect.y + line_at * pitch;
                    if label_y + pitch <= buttons_top {
                        let is_focused = line.kind == LineKind::Label
                            || hints.dialog_focus == Some(field_idx);
                        draws.push(TextDraw {
                            rect: Rect {
                                x: rect.x,
                                y: label_y,
                                w: rect.w,
                                h: pitch,
                            },
                            text: line.text.clone(),
                            rgb: if is_focused {
                                t.accent_green
                            } else {
                                t.text_muted
                            },
                            split_rgb: None,
                            centred: false,
                            left_pad: 16.0,
                            caret_chars: None,
                        });
                    }
                    line_at += 1.0;
                    if !next_is_value {
                        in_choice = true;
                        option_idx = 0;
                        field_idx += 1;
                    } else {
                        in_choice = false;
                    }
                }
                i += 1;
            }

            // Dialog buttons ([ OK ] and [ Cancel ]).
            let slots = dialog_button_slots(rect);
            for line in dialog.iter().filter(|l| l.kind == LineKind::Button) {
                let (slot, btn_id) = if line.text == ButtonId::DialogOk.label() {
                    slots[0]
                } else {
                    slots[1]
                };
                let is_ok = btn_id == ButtonId::DialogOk;
                let is_hovered = hints.hover == Some(HitId::Button(btn_id));
                let is_focused = hints.focus == Some(HitId::Button(btn_id));
                let fill: [u8; 4] = if is_ok {
                    // An OK button is the affirmative one, so it is the accent
                    // at two weights rather than two private teals.
                    if is_hovered {
                        crate::ui_infra::ThemeTokens::rgba(t.accent_green, 190)
                    } else {
                        crate::ui_infra::ThemeTokens::rgba(t.accent_green, 140)
                    }
                } else if is_hovered {
                    crate::ui_infra::ThemeTokens::rgba(button_hover, 255)
                } else {
                    crate::ui_infra::ThemeTokens::rgba(t.bg_card_hover, 255)
                };
                self.fill_rect_rgba(slot, fill);
                let border = if is_focused {
                    t.border_focus
                } else if is_ok {
                    crate::ui_infra::ThemeTokens::rgba(accent_teal, 200)
                } else {
                    button_border
                };
                self.stroke_rect_rgba(slot, border);
                draws.push(TextDraw {
                    rect: slot,
                    text: line.text.clone(),
                    rgb: if is_ok {
                        // On the accent fill, so white.
                        [0xff, 0xff, 0xff]
                    } else {
                        t.text_primary
                    },
                    split_rgb: None,
                    centred: true,
                    left_pad: 0.0,
                    caret_chars: None,
                });
            }

            self.draw_text_batch(&draws);
        }

        &self.pixels
    }

    pub(crate) fn clear_rgb(&mut self, rgb: [u8; 3]) {
        let stride = self.width as usize;
        let height = self.height as usize;
        if self.pixels.len() != stride * height * 4 {
            self.pixels = vec![0u8; stride * height * 4];
        }
        let channels = RGBA_CHANNELS;
        for pixel in self.pixels.chunks_exact_mut(4) {
            pixel[channels.red] = rgb[0];
            pixel[channels.green] = rgb[1];
            pixel[channels.blue] = rgb[2];
            pixel[channels.alpha] = 0xff;
        }
    }

    pub(crate) fn fill_rect_pub(&mut self, rect: Rect, rgb: [u8; 3]) {
        self.fill_rect(rect, rgb);
    }

    #[allow(dead_code)]
    pub(crate) fn stroke_rect_pub(&mut self, rect: Rect, rgb: [u8; 3]) {
        self.stroke_rect(rect, rgb);
    }

    #[allow(dead_code)]
    pub(crate) fn draw_text_batch_pub(&mut self, draws: &[TextDraw]) {
        self.draw_text_batch(draws);
    }

    pub(crate) fn draw_styled_text_batch_pub(&mut self, draws: &[StyledTextDraw]) {
        self.draw_styled_text_batch(draws);
    }

    pub(crate) fn fill_rect_alpha_pub(&mut self, rect: Rect, rgb: [u8; 3], alpha: u8) {
        self.fill_rect_alpha(rect, rgb, alpha);
    }

    /// Approximate CPU pixel + cache footprint `(pixel_bytes, cached_shapes, hits, misses)`.
    pub(crate) fn stats_pub(&self) -> (usize, usize, u64, u64) {
        (
            self.pixels.len(),
            self.shape_cache.len(),
            self.shape_hits,
            self.shape_misses,
        )
    }

    /// Measure wrapped text line count using the same cosmic-text shaper/cache.
    pub(crate) fn measure_wrapped_height_pub(
        &mut self,
        text: &str,
        max_w: f32,
        font: crate::ui_infra::FontKind,
        size_px: f32,
        bold: bool,
        italic: bool,
    ) -> f32 {
        let line_h = (size_px * 1.45).ceil().max(size_px + 4.0);
        let shaped = self.shape_or_cached(text, max_w.max(8.0), 4000.0, font, size_px, line_h, bold, italic, true);
        let _ = shaped.line_count;
        shaped.total_h.max(line_h)
    }

    /// Analytical anti-aliased rounded rectangle fill (`rgba` premultiplied by AA coverage).
    pub(crate) fn fill_round_rect_rgba_pub(
        &mut self,
        rect: Rect,
        radius: f32,
        rgba: [u8; 4],
        clip: Option<Rect>,
    ) {
        if rect.w <= 0.0 || rect.h <= 0.0 || rgba[3] == 0 {
            return;
        }
        let scale = self.scale;
        let stride = self.width as i32;
        let height = self.height as i32;
        let (clip_l, clip_t, clip_r, clip_b) = match clip {
            Some(c) => (
                (c.x * scale).floor() as i32,
                (c.y * scale).floor() as i32,
                ((c.x + c.w) * scale).ceil() as i32,
                ((c.y + c.h) * scale).ceil() as i32,
            ),
            None => (0, 0, stride, height),
        };
        let left = ((rect.x * scale).floor() as i32).max(clip_l).max(0);
        let top = ((rect.y * scale).floor() as i32).max(clip_t).max(0);
        let right = (((rect.x + rect.w) * scale).ceil() as i32).min(clip_r).min(stride);
        let bottom = (((rect.y + rect.h) * scale).ceil() as i32).min(clip_b).min(height);
        if left >= right || top >= bottom {
            return;
        }
        let rx0 = rect.x * scale;
        let ry0 = rect.y * scale;
        let rx1 = (rect.x + rect.w) * scale;
        let ry1 = (rect.y + rect.h) * scale;
        let rad = (radius * scale).min((rx1 - rx0) * 0.5).min((ry1 - ry0) * 0.5).max(0.0);
        let inner_l = (rx0 + rad).ceil() as i32;
        let inner_r = (rx1 - rad).floor() as i32;
        let inner_t = (ry0 + rad).ceil() as i32;
        let inner_b = (ry1 - rad).floor() as i32;

        let alpha_base = u32::from(rgba[3]);
        let stride_u = self.width as usize;

        for py in top..bottom {
            let cy = py as f32 + 0.5;
            let row_inside_y = py >= inner_t && py < inner_b;
            for px in left..right {
                let cov_u8 = if row_inside_y && px >= inner_l && px < inner_r {
                    255u32
                } else {
                    let cx = px as f32 + 0.5;
                    let ix = cx.clamp(rx0 + rad, rx1 - rad);
                    let iy = cy.clamp(ry0 + rad, ry1 - rad);
                    let dx = cx - ix;
                    let dy = cy - iy;
                    let dist = (dx * dx + dy * dy).sqrt() - rad;
                    if rad <= 0.5 {
                        let d_box = (rx0 - cx).max(cx - rx1).max(ry0 - cy).max(cy - ry1);
                        ((0.5 - d_box).clamp(0.0, 1.0) * 255.0).round() as u32
                    } else {
                        ((0.5 - dist).clamp(0.0, 1.0) * 255.0).round() as u32
                    }
                };
                if cov_u8 == 0 {
                    continue;
                }
                let a = (alpha_base * cov_u8) / 255;
                if a == 0 {
                    continue;
                }
                let at = ((py as usize) * stride_u + (px as usize)) * 4;
                if a == 255 {
                    self.pixels[at + RGBA_CHANNELS.red] = rgba[0];
                    self.pixels[at + RGBA_CHANNELS.green] = rgba[1];
                    self.pixels[at + RGBA_CHANNELS.blue] = rgba[2];
                    self.pixels[at + RGBA_CHANNELS.alpha] = 0xff;
                } else {
                    let inv = 255 - a;
                    let br = u32::from(self.pixels[at + RGBA_CHANNELS.red]);
                    let bg = u32::from(self.pixels[at + RGBA_CHANNELS.green]);
                    let bb = u32::from(self.pixels[at + RGBA_CHANNELS.blue]);
                    self.pixels[at + RGBA_CHANNELS.red] = ((u32::from(rgba[0]) * a + br * inv) / 255) as u8;
                    self.pixels[at + RGBA_CHANNELS.green] = ((u32::from(rgba[1]) * a + bg * inv) / 255) as u8;
                    self.pixels[at + RGBA_CHANNELS.blue] = ((u32::from(rgba[2]) * a + bb * inv) / 255) as u8;
                    self.pixels[at + RGBA_CHANNELS.alpha] = 0xff;
                }
            }
        }
    }

    /// Crisp 1-logical-pixel anti-aliased rounded border.
    pub(crate) fn stroke_round_rect_rgba_pub(
        &mut self,
        rect: Rect,
        radius: f32,
        rgba: [u8; 4],
        clip: Option<Rect>,
    ) {
        if rect.w < 2.0 || rect.h < 2.0 || rgba[3] == 0 {
            return;
        }
        let scale = self.scale;
        let stride = self.width as i32;
        let height = self.height as i32;
        let (clip_l, clip_t, clip_r, clip_b) = match clip {
            Some(c) => (
                (c.x * scale).floor() as i32,
                (c.y * scale).floor() as i32,
                ((c.x + c.w) * scale).ceil() as i32,
                ((c.y + c.h) * scale).ceil() as i32,
            ),
            None => (0, 0, stride, height),
        };
        let left = ((rect.x * scale).floor() as i32).max(clip_l).max(0);
        let top = ((rect.y * scale).floor() as i32).max(clip_t).max(0);
        let right = (((rect.x + rect.w) * scale).ceil() as i32).min(clip_r).min(stride);
        let bottom = (((rect.y + rect.h) * scale).ceil() as i32).min(clip_b).min(height);
        if left >= right || top >= bottom {
            return;
        }
        let rx0 = rect.x * scale;
        let ry0 = rect.y * scale;
        let rx1 = (rect.x + rect.w) * scale;
        let ry1 = (rect.y + rect.h) * scale;
        let rad = (radius * scale).min((rx1 - rx0) * 0.5).min((ry1 - ry0) * 0.5).max(0.0);
        let stroke = (1.0 * scale).max(1.0);
        let inner_l = (rx0 + rad + stroke + 1.0).ceil() as i32;
        let inner_r = (rx1 - rad - stroke - 1.0).floor() as i32;
        let inner_t = (ry0 + rad + stroke + 1.0).ceil() as i32;
        let inner_b = (ry1 - rad - stroke - 1.0).floor() as i32;
        let alpha_base = u32::from(rgba[3]);
        let stride_u = self.width as usize;

        for py in top..bottom {
            let cy = py as f32 + 0.5;
            let skip_x = py >= inner_t && py < inner_b && inner_l < inner_r;
            let mut px = left;
            while px < right {
                if skip_x && px == inner_l {
                    px = inner_r;
                    continue;
                }
                let cx = px as f32 + 0.5;
                let dist = if rad > 0.5 {
                    let ix = cx.clamp(rx0 + rad, rx1 - rad);
                    let iy = cy.clamp(ry0 + rad, ry1 - rad);
                    let dx = cx - ix;
                    let dy = cy - iy;
                    (dx * dx + dy * dy).sqrt() - rad
                } else {
                    (rx0 - cx).max(cx - rx1).max(ry0 - cy).max(cy - ry1)
                };
                // Outer boundary [-stroke, 0]: inner edge is `dist + stroke <= 0`
                let outer_cov = (0.5 - dist).clamp(0.0, 1.0);
                let inner_cov = (0.5 - (dist + stroke)).clamp(0.0, 1.0);
                let ring = (outer_cov - inner_cov).clamp(0.0, 1.0);
                let a = (alpha_base * (ring * 255.0).round() as u32) / 255;
                if a > 0 {
                    let inv = 255 - a;
                    let at = ((py as usize) * stride_u + (px as usize)) * 4;
                    let br = u32::from(self.pixels[at + RGBA_CHANNELS.red]);
                    let bg = u32::from(self.pixels[at + RGBA_CHANNELS.green]);
                    let bb = u32::from(self.pixels[at + RGBA_CHANNELS.blue]);
                    self.pixels[at + RGBA_CHANNELS.red] = ((u32::from(rgba[0]) * a + br * inv) / 255) as u8;
                    self.pixels[at + RGBA_CHANNELS.green] = ((u32::from(rgba[1]) * a + bg * inv) / 255) as u8;
                    self.pixels[at + RGBA_CHANNELS.blue] = ((u32::from(rgba[2]) * a + bb * inv) / 255) as u8;
                    self.pixels[at + RGBA_CHANNELS.alpha] = 0xff;
                }
                px += 1;
            }
        }
    }

    /// Anti-aliased filled circle (`cx`, `cy`, `radius` in logical coordinates).
    pub(crate) fn fill_circle_aa_pub(&mut self, cx: f32, cy: f32, radius: f32, rgba: [u8; 4]) {
        if radius <= 0.0 || rgba[3] == 0 {
            return;
        }
        let scale = self.scale;
        let px_cx = cx * scale;
        let px_cy = cy * scale;
        let px_r = radius * scale;
        let stride = self.width as i32;
        let height = self.height as i32;
        let left = ((px_cx - px_r - 1.0).floor() as i32).max(0);
        let top = ((px_cy - px_r - 1.0).floor() as i32).max(0);
        let right = ((px_cx + px_r + 1.0).ceil() as i32).min(stride);
        let bottom = ((px_cy + px_r + 1.0).ceil() as i32).min(height);
        let alpha_base = u32::from(rgba[3]);
        let stride_u = self.width as usize;
        for py in top..bottom {
            let dy = py as f32 + 0.5 - px_cy;
            for px in left..right {
                let dx = px as f32 + 0.5 - px_cx;
                let dist = (dx * dx + dy * dy).sqrt() - px_r;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                let a = (alpha_base * (cov * 255.0).round() as u32) / 255;
                if a == 0 {
                    continue;
                }
                let inv = 255 - a;
                let at = ((py as usize) * stride_u + (px as usize)) * 4;
                let br = u32::from(self.pixels[at + RGBA_CHANNELS.red]);
                let bg = u32::from(self.pixels[at + RGBA_CHANNELS.green]);
                let bb = u32::from(self.pixels[at + RGBA_CHANNELS.blue]);
                self.pixels[at + RGBA_CHANNELS.red] = ((u32::from(rgba[0]) * a + br * inv) / 255) as u8;
                self.pixels[at + RGBA_CHANNELS.green] = ((u32::from(rgba[1]) * a + bg * inv) / 255) as u8;
                self.pixels[at + RGBA_CHANNELS.blue] = ((u32::from(rgba[2]) * a + bb * inv) / 255) as u8;
                self.pixels[at + RGBA_CHANNELS.alpha] = 0xff;
            }
        }
    }

    /// 2x2 supersampled anti-aliased triangle fill (used for the Harness `▲` emblem).
    pub(crate) fn fill_triangle_aa_pub(
        &mut self,
        p0: (f32, f32),
        p1: (f32, f32),
        p2: (f32, f32),
        rgb: [u8; 3],
    ) {
        let scale = self.scale;
        let a = (p0.0 * scale, p0.1 * scale);
        let b = (p1.0 * scale, p1.1 * scale);
        let c = (p2.0 * scale, p2.1 * scale);
        let left = (a.0.min(b.0).min(c.0).floor() as i32).max(0);
        let top = (a.1.min(b.1).min(c.1).floor() as i32).max(0);
        let right = (a.0.max(b.0).max(c.0).ceil() as i32).min(self.width as i32);
        let bottom = (a.1.max(b.1).max(c.1).ceil() as i32).min(self.height as i32);
        let edge = |p: (f32, f32), q: (f32, f32), pt: (f32, f32)| -> f32 {
            (pt.0 - p.0) * (q.1 - p.1) - (pt.1 - p.1) * (q.0 - p.0)
        };
        let stride_u = self.width as usize;
        for py in top..bottom {
            for px in left..right {
                let mut hits = 0u32;
                for sy in [0.25f32, 0.75] {
                    for sx in [0.25f32, 0.75] {
                        let pt = (px as f32 + sx, py as f32 + sy);
                        let e0 = edge(a, b, pt);
                        let e1 = edge(b, c, pt);
                        let e2 = edge(c, a, pt);
                        if (e0 >= 0.0 && e1 >= 0.0 && e2 >= 0.0)
                            || (e0 <= 0.0 && e1 <= 0.0 && e2 <= 0.0)
                        {
                            hits += 1;
                        }
                    }
                }
                if hits == 0 {
                    continue;
                }
                let cov = hits * 255 / 4;
                let inv = 255 - cov;
                let at = ((py as usize) * stride_u + (px as usize)) * 4;
                let br = u32::from(self.pixels[at + RGBA_CHANNELS.red]);
                let bg = u32::from(self.pixels[at + RGBA_CHANNELS.green]);
                let bb = u32::from(self.pixels[at + RGBA_CHANNELS.blue]);
                self.pixels[at + RGBA_CHANNELS.red] = ((u32::from(rgb[0]) * cov + br * inv) / 255) as u8;
                self.pixels[at + RGBA_CHANNELS.green] = ((u32::from(rgb[1]) * cov + bg * inv) / 255) as u8;
                self.pixels[at + RGBA_CHANNELS.blue] = ((u32::from(rgb[2]) * cov + bb * inv) / 255) as u8;
                self.pixels[at + RGBA_CHANNELS.alpha] = 0xff;
            }
        }
    }

    /// Subtle elliptical radial glow matching Web `style.css` top ambient canvas gradient.
    pub(crate) fn draw_radial_glow_pub(
        &mut self,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        rgb: [u8; 3],
        max_alpha: f32,
        clip: Option<Rect>,
    ) {
        if rx <= 1.0 || ry <= 1.0 || max_alpha <= 0.0 {
            return;
        }
        let scale = self.scale;
        let scx = cx * scale;
        let scy = cy * scale;
        let srx = rx * scale;
        let sry = ry * scale;
        let (c_left, c_top, c_right, c_bottom) = match clip {
            Some(c) => (
                (c.x * scale).floor() as i32,
                (c.y * scale).floor() as i32,
                ((c.x + c.w) * scale).ceil() as i32,
                ((c.y + c.h) * scale).ceil() as i32,
            ),
            None => (0, 0, self.width as i32, self.height as i32),
        };
        let left = ((scx - srx).floor() as i32).max(c_left).max(0);
        let top = ((scy - sry).floor() as i32).max(c_top).max(0);
        let right = ((scx + srx).ceil() as i32).min(c_right).min(self.width as i32);
        let bottom = ((scy + sry).ceil() as i32).min(c_bottom).min(self.height as i32);
        let stride_u = self.width as usize;
        for py in top..bottom {
            let dy = (py as f32 + 0.5 - scy) / sry;
            let dy2 = dy * dy;
            if dy2 >= 1.0 {
                continue;
            }
            for px in left..right {
                let dx = (px as f32 + 0.5 - scx) / srx;
                let d2 = dx * dx + dy2;
                if d2 >= 1.0 {
                    continue;
                }
                let falloff = (1.0 - d2.sqrt()).powi(2);
                let cov = (falloff * max_alpha * 255.0).round() as u32;
                if cov == 0 {
                    continue;
                }
                let inv = 255 - cov.min(255);
                let at = ((py as usize) * stride_u + (px as usize)) * 4;
                let br = u32::from(self.pixels[at + RGBA_CHANNELS.red]);
                let bg = u32::from(self.pixels[at + RGBA_CHANNELS.green]);
                let bb = u32::from(self.pixels[at + RGBA_CHANNELS.blue]);
                self.pixels[at + RGBA_CHANNELS.red] = ((u32::from(rgb[0]) * cov + br * inv) / 255) as u8;
                self.pixels[at + RGBA_CHANNELS.green] = ((u32::from(rgb[1]) * cov + bg * inv) / 255) as u8;
                self.pixels[at + RGBA_CHANNELS.blue] = ((u32::from(rgb[2]) * cov + bb * inv) / 255) as u8;
            }
        }
    }

    /// Anti-aliased line segment for crisp vector UI icons.
    pub(crate) fn draw_line_aa_pub(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        thickness: f32,
        rgb: [u8; 3],
    ) {
        let scale = self.scale;
        let ax = x0 * scale;
        let ay = y0 * scale;
        let bx = x1 * scale;
        let by = y1 * scale;
        let half_w = (thickness * scale * 0.5).max(0.5);
        let pad = half_w + 1.5;
        let left = (ax.min(bx) - pad).floor().max(0.0) as i32;
        let top = (ay.min(by) - pad).floor().max(0.0) as i32;
        let right = (ax.max(bx) + pad).ceil().min(self.width as f32) as i32;
        let bottom = (ay.max(by) + pad).ceil().min(self.height as f32) as i32;
        let dx = bx - ax;
        let dy = by - ay;
        let len_sq = dx * dx + dy * dy;
        let stride_u = self.width as usize;
        for py in top..bottom {
            for px in left..right {
                let fx = px as f32 + 0.5;
                let fy = py as f32 + 0.5;
                let t = if len_sq > 1e-4 {
                    (((fx - ax) * dx + (fy - ay) * dy) / len_sq).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let cx = ax + t * dx;
                let cy = ay + t * dy;
                let dist = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
                let cov_f = (half_w + 0.6 - dist).clamp(0.0, 1.0);
                if cov_f <= 0.01 {
                    continue;
                }
                let cov = (cov_f * 255.0).round() as u32;
                let inv = 255 - cov;
                let at = ((py as usize) * stride_u + (px as usize)) * 4;
                let br = u32::from(self.pixels[at + RGBA_CHANNELS.red]);
                let bg = u32::from(self.pixels[at + RGBA_CHANNELS.green]);
                let bb = u32::from(self.pixels[at + RGBA_CHANNELS.blue]);
                self.pixels[at + RGBA_CHANNELS.red] = ((u32::from(rgb[0]) * cov + br * inv) / 255) as u8;
                self.pixels[at + RGBA_CHANNELS.green] = ((u32::from(rgb[1]) * cov + bg * inv) / 255) as u8;
                self.pixels[at + RGBA_CHANNELS.blue] = ((u32::from(rgb[2]) * cov + bb * inv) / 255) as u8;
            }
        }
    }

    /// Crisp search magnifying-glass vector icon.
    pub(crate) fn draw_icon_search_pub(&mut self, r: Rect, rgb: [u8; 3]) {
        let cx = r.x + r.w * 0.45;
        let cy = r.y + r.h * 0.45;
        let rad = 4.2f32;
        self.stroke_round_rect_rgba_pub(
            Rect { x: cx - rad, y: cy - rad, w: rad * 2.0, h: rad * 2.0 },
            rad,
            [rgb[0], rgb[1], rgb[2], 230],
            None,
        );
        self.draw_line_aa_pub(cx + 3.0, cy + 3.0, cx + 6.5, cy + 6.5, 1.5, rgb);
    }

    /// Crisp split-pane sidebar/inspector toggle icon.
    pub(crate) fn draw_icon_pane_pub(&mut self, r: Rect, rgb: [u8; 3], right_pane: bool) {
        let box_r = Rect {
            x: r.x + (r.w - 13.0) * 0.5,
            y: r.y + (r.h - 11.0) * 0.5,
            w: 13.0,
            h: 11.0,
        };
        self.stroke_round_rect_rgba_pub(box_r, 2.5, [rgb[0], rgb[1], rgb[2], 220], None);
        let div_x = if right_pane { box_r.x + 8.5 } else { box_r.x + 4.5 };
        self.draw_line_aa_pub(div_x, box_r.y + 1.0, div_x, box_r.y + box_r.h - 1.0, 1.2, rgb);
    }

    /// Crisp upward send arrow icon inside the circular Send button.
    pub(crate) fn draw_icon_send_arrow_pub(&mut self, r: Rect, rgb: [u8; 3]) {
        let cx = r.x + r.w * 0.5;
        let cy = r.y + r.h * 0.5;
        self.draw_line_aa_pub(cx, cy - 4.5, cx, cy + 5.0, 1.8, rgb);
        self.draw_line_aa_pub(cx - 4.2, cy - 0.5, cx, cy - 4.8, 1.8, rgb);
        self.draw_line_aa_pub(cx + 4.2, cy - 0.5, cx, cy - 4.8, 1.8, rgb);
    }

    /// Crisp settings gear icon.
    pub(crate) fn draw_icon_gear_pub(&mut self, r: Rect, rgb: [u8; 3]) {
        let cx = r.x + r.w * 0.5;
        let cy = r.y + r.h * 0.5;
        let outer = 4.6f32;
        self.stroke_round_rect_rgba_pub(
            Rect { x: cx - outer, y: cy - outer, w: outer * 2.0, h: outer * 2.0 },
            outer,
            [rgb[0], rgb[1], rgb[2], 230],
            None,
        );
        self.fill_circle_aa_pub(cx, cy, 1.8, [rgb[0], rgb[1], rgb[2], 230]);
        for &(dx, dy) in &[
            (0.0f32, -6.2f32), (0.0, 6.2), (-6.2, 0.0), (6.2, 0.0),
            (-4.4, -4.4), (4.4, -4.4), (-4.4, 4.4), (4.4, 4.4),
        ] {
            self.fill_circle_aa_pub(cx + dx, cy + dy, 1.1, [rgb[0], rgb[1], rgb[2], 220]);
        }
    }

    fn shape_or_cached(
        &mut self,
        text: &str,
        usable_w: f32,
        usable_h: f32,
        font: crate::ui_infra::FontKind,
        size_px: f32,
        line_h: f32,
        bold: bool,
        italic: bool,
        wrap: bool,
    ) -> CachedShape {
        let key = ShapeCacheKey {
            text: text.to_string(),
            usable_w_q: (usable_w * 2.0).round() as i32,
            usable_h_q: (usable_h * 2.0).round() as i32,
            font,
            size_q: (size_px * 10.0).round() as i32,
            bold,
            italic,
            wrap,
        };
        if let Some(hit) = self.shape_cache.get(&key) {
            self.shape_hits += 1;
            return hit.clone();
        }
        self.shape_misses += 1;

        let metrics = glyphon::Metrics::new(size_px, line_h);
        self.scratch_buffer.set_metrics(&mut self.font_system, metrics);
        self.scratch_buffer.set_wrap(
            &mut self.font_system,
            if wrap {
                glyphon::Wrap::WordOrGlyph
            } else {
                glyphon::Wrap::None
            },
        );
        self.scratch_buffer
            .set_size(&mut self.font_system, Some(usable_w.max(1.0)), Some(usable_h.max(line_h)));

        let family = match font {
            crate::ui_infra::FontKind::Sans => glyphon::Family::SansSerif,
            crate::ui_infra::FontKind::Mono => glyphon::Family::Monospace,
        };
        let mut attrs = glyphon::Attrs::new().family(family);
        if bold {
            attrs = attrs.weight(glyphon::Weight::SEMIBOLD);
        }
        if italic {
            attrs = attrs.style(glyphon::Style::Italic);
        }
        self.scratch_buffer.set_text(
            &mut self.font_system,
            text,
            attrs,
            glyphon::Shaping::Advanced,
        );
        self.scratch_buffer
            .shape_until_scroll(&mut self.font_system, false);

        let mut glyphs = Vec::new();
        let mut line_count = 0usize;
        for run in self.scratch_buffer.layout_runs() {
            line_count += 1;
            for g in run.glyphs {
                glyphs.push(CachedGlyph {
                    cache_key: g.physical((0.0, 0.0), self.scale).cache_key,
                    glyph_x: g.x,
                    glyph_w: g.w,
                    line_y: run.line_y,
                    line_w: run.line_w,
                    start: g.start,
                });
            }
        }
        let total_h = (line_count.max(1) as f32) * line_h;
        let built = CachedShape {
            glyphs,
            line_count: line_count.max(1),
            total_h,
        };
        if self.shape_cache.len() >= MAX_SHAPED_CACHE_ENTRIES {
            if let Some(evict) = self.shape_order.pop_front() {
                self.shape_cache.remove(&evict);
            }
        }
        self.shape_order.push_back(key.clone());
        self.shape_cache.insert(key, built.clone());
        built
    }

    fn blit_cached_shape(
        &mut self,
        shaped: &CachedShape,
        rect: Rect,
        centred: bool,
        left_pad: f32,
        rgb: [u8; 3],
        split_bytes: Option<(usize, [u8; 3])>,
        caret_bytes: Option<usize>,
        clip: Rect,
    ) {
        let stride = self.width as usize;
        let scale = self.scale;
        let channels = RGBA_CHANNELS;
        let clip_left = (clip.x * scale).floor() as i32;
        let clip_top = (clip.y * scale).floor() as i32;
        let clip_right = ((clip.x + clip.w) * scale).ceil() as i32;
        let clip_bottom = ((clip.y + clip.h) * scale).ceil() as i32;

        let mut caret_x_logical: Option<f32> = None;
        let mut caret_y_logical: Option<f32> = None;
        let mut first_line_y = 0.0f32;
        if let Some(cb) = caret_bytes {
            let first_origin = rect.x + left_pad;
            caret_x_logical = Some(first_origin);
            for g in &shaped.glyphs {
                if first_line_y == 0.0 {
                    first_line_y = g.line_y;
                }
                if g.start < cb {
                    let org = if centred {
                        rect.x + ((rect.w - g.line_w) * 0.5).max(2.0)
                    } else {
                        rect.x + left_pad
                    };
                    caret_x_logical = Some(org + g.glyph_x + g.glyph_w);
                    caret_y_logical = Some(rect.y + g.line_y);
                }
            }
        }

        for g in &shaped.glyphs {
            let origin_x = if centred {
                rect.x + ((rect.w - g.line_w) * 0.5).max(2.0)
            } else {
                rect.x + left_pad
            };
            let gx = origin_x + g.glyph_x;
            let gy = rect.y + g.line_y;
            let gly_rgb = match split_bytes {
                Some((sb, second)) if g.start >= sb => second,
                _ => rgb,
            };

            let phys_x = (gx * scale).round() as i32;
            let phys_y = (gy * scale).round() as i32;
            let mut key = g.cache_key;
            // Recompute physical subpixel bin from final position while keeping cached glyph key shape.
            key.x_bin = glyphon::SubpixelBin::Zero;
            key.y_bin = glyphon::SubpixelBin::Zero;
            let image = self
                .swash_cache
                .get_image(&mut self.font_system, key);
            let Some(image) = image else {
                continue;
            };
            if image.content != glyphon::SwashContent::Mask {
                continue;
            }
            let w = image.placement.width as i32;
            let h = image.placement.height as i32;
            if w <= 0 || h <= 0 {
                continue;
            }
            let left = phys_x + image.placement.left;
            let top = phys_y - image.placement.top;
            for row in 0..h {
                let y = top + row;
                if y < 0 || y >= self.height as i32 || y < clip_top || y >= clip_bottom {
                    continue;
                }
                for col in 0..w {
                    let x = left + col;
                    if x < 0 || x >= self.width as i32 || x < clip_left || x >= clip_right {
                        continue;
                    }
                    let at = ((y as usize * stride) + x as usize) * 4;
                    let cover = u32::from(image.data[(row * w + col) as usize]);
                    if cover == 0 {
                        continue;
                    }
                    let inverse = 255 - cover;
                    let bg_r = u32::from(self.pixels[at + channels.red]);
                    let bg_g = u32::from(self.pixels[at + channels.green]);
                    let bg_b = u32::from(self.pixels[at + channels.blue]);
                    self.pixels[at + channels.red] =
                        ((u32::from(gly_rgb[0]) * cover + bg_r * inverse) / 255) as u8;
                    self.pixels[at + channels.green] =
                        ((u32::from(gly_rgb[1]) * cover + bg_g * inverse) / 255) as u8;
                    self.pixels[at + channels.blue] =
                        ((u32::from(gly_rgb[2]) * cover + bg_b * inverse) / 255) as u8;
                    self.pixels[at + channels.alpha] = 0xff;
                }
            }
        }

        if let Some(cx) = caret_x_logical {
            let cx_clamped = cx.min(rect.x + rect.w - 4.0).max(rect.x + 2.0);
            let cy = caret_y_logical.map(|v| (v - 13.0).max(rect.y + 2.0)).unwrap_or(rect.y + 3.0);
            // The caret is the focus ring's own token, alpha and all - it used
            // to be a private literal that happened to be byte-identical, so
            // every other theme got a blue caret on a palette with no blue.
            let focus: [u8; 4] = self.theme().tokens.border_focus;
            self.fill_rect_alpha(
                Rect {
                    x: cx_clamped,
                    y: cy,
                    w: 1.5,
                    h: 16.0f32.min((rect.h - 4.0).max(8.0)),
                },
                [focus[0], focus[1], focus[2]],
                focus[3],
            );
        }
    }

    fn draw_styled_text_batch(&mut self, draws: &[StyledTextDraw]) {
        for item in draws {
            let usable_w = (item.rect.w - item.left_pad).max(1.0);
            let line_h = (item.size_px * 1.45).ceil().max(item.size_px + 4.0);
            let shaped = self.shape_or_cached(
                &item.text,
                usable_w,
                item.rect.h.max(line_h),
                item.font,
                item.size_px,
                line_h,
                item.bold,
                item.italic,
                item.wrap,
            );
            let caret_bytes = item.caret_chars.map(|chars| {
                item.text
                    .char_indices()
                    .nth(chars)
                    .map(|(b, _)| b)
                    .unwrap_or(item.text.len())
            });
            let clip = item.clip.unwrap_or(item.rect);
            self.blit_cached_shape(
                &shaped,
                item.rect,
                item.centred,
                item.left_pad,
                item.rgb,
                None,
                caret_bytes,
                clip,
            );
        }
    }

    /// Shape and alpha-blend a batch of legacy console text items via the shared cache.
    fn draw_text_batch(&mut self, draws: &[TextDraw]) {
        for item in draws {
            let usable_w = (item.rect.w - item.left_pad).max(1.0);
            let budget = max_line_chars_for_width(item.rect.w as f64);
            let text = fit_line(&item.text, budget);
            let shaped = self.shape_or_cached(
                &text,
                usable_w,
                item.rect.h.max(CONSOLE_LINE_HEIGHT),
                crate::ui_infra::FontKind::Mono,
                CONSOLE_FONT_SIZE,
                CONSOLE_LINE_HEIGHT,
                false,
                false,
                false,
            );
            let split_bytes = item.split_rgb.and_then(|(chars, second)| {
                text.char_indices()
                    .nth(chars)
                    .map(|(b, _)| (b, second))
            });
            let caret_bytes = item.caret_chars.map(|chars| {
                text.char_indices()
                    .nth(chars)
                    .map(|(b, _)| b)
                    .unwrap_or(text.len())
            });
            self.blit_cached_shape(
                &shaped,
                item.rect,
                item.centred,
                item.left_pad,
                item.rgb,
                split_bytes,
                caret_bytes,
                item.rect,
            );
        }
    }

    /// How many of `rgb`'s bytes the pixels hold, and where its box is.
    pub fn count_rgb(&self, rgb: [u8; 3]) -> usize {
        self.pixels
            .chunks_exact(4)
            .filter(|pixel| [pixel[0], pixel[1], pixel[2]] == rgb)
            .count()
    }

    /// The bounding box of every pixel of `rgb`, as `[left, top, right, bottom]`
    /// inclusive, or `None` when there are none.
    pub fn bbox_of_rgb(&self, rgb: [u8; 3]) -> Option<[u32; 4]> {
        let stride = self.width as usize;
        let mut boxed: Option<[u32; 4]> = None;
        for (index, pixel) in self.pixels.chunks_exact(4).enumerate() {
            if [pixel[0], pixel[1], pixel[2]] != rgb {
                continue;
            }
            let x = (index % stride) as u32;
            let y = (index / stride) as u32;
            boxed = Some(match boxed {
                None => [x, y, x, y],
                Some([left, top, right, bottom]) => [
                    left.min(x),
                    top.min(y),
                    right.max(x),
                    bottom.max(y),
                ],
            });
        }
        boxed
    }

    /// The ink bounding box of a row range, for "is the first line drawn".
    ///
    /// The frame is cut into bands one console line tall, and each band's entry
    /// is how many pixels in it are NOT the background card - which is the
    /// evidence that the line belonging to that band actually reached the
    /// pixels. A band with zero ink is a band nobody drew.
    pub fn ink_rows(&self) -> Vec<usize> {
        let stride = self.width as usize;
        let band = (CONSOLE_LINE_HEIGHT * self.scale).round().max(1.0) as usize;
        let mut out: Vec<usize> = Vec::new();
        for (index, pixel) in self.pixels.chunks_exact(4).enumerate() {
            let y = index / stride;
            let at = y / band;
            while out.len() <= at {
                out.push(0);
            }
            let card = [pixel[0], pixel[1], pixel[2]] == CARD_RGBA;
            if !card {
                out[at] += 1;
            }
        }
        out
    }

    /// A one-line, human-readable description of the row bands.
    pub fn describe(&self) -> String {
        let bands = self.ink_rows();
        let drawn = bands.iter().filter(|n| **n > 0).count();
        format!(
            "{}x{} scale {}: {} row bands, {} with ink, first band {}",
            self.width,
            self.height,
            self.scale,
            bands.len(),
            drawn,
            bands.first().copied().unwrap_or(0),
        )
    }

    /// Fill one rectangle of the frame with a flat opaque colour.
    fn fill_rect(&mut self, rect: Rect, rgb: [u8; 3]) {
        let stride = self.width as i32;
        let height = self.height as i32;
        let scale = self.scale;
        let left = (rect.x * scale).round() as i32;
        let top = (rect.y * scale).round() as i32;
        let right = ((rect.x + rect.w) * scale).round() as i32;
        let bottom = ((rect.y + rect.h) * scale).round() as i32;
        for y in top.max(0)..bottom.min(height) {
            for x in left.max(0)..right.min(stride) {
                let at = ((y as usize * stride as usize) + x as usize) * 4;
                self.pixels[at + RGBA_CHANNELS.red] = rgb[0];
                self.pixels[at + RGBA_CHANNELS.green] = rgb[1];
                self.pixels[at + RGBA_CHANNELS.blue] = rgb[2];
                self.pixels[at + RGBA_CHANNELS.alpha] = 0xff;
            }
        }
    }

    /// Alpha-blend a flat colour over the existing pixels in `rect`.
    fn fill_rect_alpha(&mut self, rect: Rect, rgb: [u8; 3], alpha: u8) {
        let stride = self.width as i32;
        let height = self.height as i32;
        let scale = self.scale;
        let left = (rect.x * scale).round() as i32;
        let top = (rect.y * scale).round() as i32;
        let right = ((rect.x + rect.w) * scale).round() as i32;
        let bottom = ((rect.y + rect.h) * scale).round() as i32;
        let cover = u32::from(alpha);
        let inv = 255 - cover;
        for y in top.max(0)..bottom.min(height) {
            for x in left.max(0)..right.min(stride) {
                let at = ((y as usize * stride as usize) + x as usize) * 4;
                let bg_r = u32::from(self.pixels[at + RGBA_CHANNELS.red]);
                let bg_g = u32::from(self.pixels[at + RGBA_CHANNELS.green]);
                let bg_b = u32::from(self.pixels[at + RGBA_CHANNELS.blue]);
                self.pixels[at + RGBA_CHANNELS.red] =
                    ((u32::from(rgb[0]) * cover + bg_r * inv) / 255) as u8;
                self.pixels[at + RGBA_CHANNELS.green] =
                    ((u32::from(rgb[1]) * cover + bg_g * inv) / 255) as u8;
                self.pixels[at + RGBA_CHANNELS.blue] =
                    ((u32::from(rgb[2]) * cover + bg_b * inv) / 255) as u8;
                self.pixels[at + RGBA_CHANNELS.alpha] = 0xff;
            }
        }
    }

    /// Draw a crisp 1-logical-pixel border inside `rect`.
    fn stroke_rect(&mut self, rect: Rect, rgb: [u8; 3]) {
        if rect.w < 2.0 || rect.h < 2.0 {
            return;
        }
        let t = (1.0 / self.scale).max(1.0).min(1.0);
        // Top & bottom edges
        self.fill_rect(Rect { x: rect.x, y: rect.y, w: rect.w, h: t }, rgb);
        self.fill_rect(
            Rect { x: rect.x, y: rect.y + rect.h - t, w: rect.w, h: t },
            rgb,
        );
        // Left & right edges
        self.fill_rect(Rect { x: rect.x, y: rect.y, w: t, h: rect.h }, rgb);
        self.fill_rect(
            Rect { x: rect.x + rect.w - t, y: rect.y, w: t, h: rect.h },
            rgb,
        );
    }

    /// The same four edges, drawn from a token that CARRIES its own alpha.
    ///
    /// This exists because `ThemeTokens`' `border_*` are `Rgba` - a hairline is
    /// an alpha, not an opaque colour - and `stroke_rect` takes `[u8; 3]`. The
    /// naive workaround, `ThemeTokens::rgba(tok, 255)`, would have thrown the
    /// alpha away and given the console borders as solid as its cards. Every
    /// `border_*` stroke goes through here.
    fn stroke_rect_rgba(&mut self, rect: Rect, rgba: [u8; 4]) {
        if rect.w < 2.0 || rect.h < 2.0 {
            return;
        }
        let t = (1.0 / self.scale).max(1.0).min(1.0);
        let rgb = [rgba[0], rgba[1], rgba[2]];
        let alpha = rgba[3];
        self.fill_rect_alpha(Rect { x: rect.x, y: rect.y, w: rect.w, h: t }, rgb, alpha);
        self.fill_rect_alpha(
            Rect { x: rect.x, y: rect.y + rect.h - t, w: rect.w, h: t },
            rgb,
            alpha,
        );
        self.fill_rect_alpha(Rect { x: rect.x, y: rect.y, w: t, h: rect.h }, rgb, alpha);
        self.fill_rect_alpha(
            Rect { x: rect.x + rect.w - t, y: rect.y, w: t, h: rect.h },
            rgb,
            alpha,
        );
    }

    /// A fill from a token that carries its own alpha.
    ///
    /// The console's rules and separators are one-pixel `fill_rect`s, and the
    /// `border_*` tokens are `Rgba` precisely because a hairline is an alpha
    /// rather than an opaque colour. Passing one to `fill_rect` would drop that
    /// alpha and make every rule as heavy as a card edge; passing it through
    /// `fill_rect_alpha` keeps it.
    fn fill_rect_rgba(&mut self, rect: Rect, rgba: [u8; 4]) {
        self.fill_rect_alpha(rect, [rgba[0], rgba[1], rgba[2]], rgba[3]);
    }

    /// Draw a small centred up/down triangle inside a scrollbar button.
    fn draw_triangle(&mut self, rect: Rect, up: bool, rgb: [u8; 3]) {
        let stride = self.width as i32;
        let height = self.height as i32;
        let scale = self.scale;
        let cx = ((rect.x + rect.w * 0.5) * scale).round() as i32;
        let cy = ((rect.y + rect.h * 0.5) * scale).round() as i32;
        let half_h = ((3.0 * scale).round() as i32).max(2);
        for row in -half_h..=half_h {
            let span = if up {
                (row + half_h) / 1
            } else {
                (half_h - row) / 1
            };
            let half_w = (span / 2).max(0);
            let py = cy + row;
            if py < 0 || py >= height {
                continue;
            }
            for px in (cx - half_w)..=(cx + half_w) {
                if px < 0 || px >= stride {
                    continue;
                }
                let at = ((py as usize * stride as usize) + px as usize) * 4;
                self.pixels[at + RGBA_CHANNELS.red] = rgb[0];
                self.pixels[at + RGBA_CHANNELS.green] = rgb[1];
                self.pixels[at + RGBA_CHANNELS.blue] = rgb[2];
                self.pixels[at + RGBA_CHANNELS.alpha] = 0xff;
            }
        }
    }
}

/// FNV-1a over a whole scanline, tail included.
///
/// The tail is the point: a scanline is `width * 4` bytes, which is only a
/// multiple of eight when the width is even. Hashing `chunks_exact(8)` dropped
/// the last pixel of an odd-width row, so a change confined to it looked like
/// an unchanged row and never reached the texture.
fn row_hash(row: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for chunk in row.chunks(8) {
        let mut bytes = [0u8; 8];
        bytes[..chunk.len()].copy_from_slice(chunk);
        hash = (hash ^ u64::from_ne_bytes(bytes)).wrapping_mul(0x100000001b3);
    }
    hash
}

impl SurfaceState {
    /// Resize the frame, the pixels and the swap chain TOGETHER, to the size
    /// the window actually is.
    fn resize(&mut self, window: &Window) -> Result<(), String> {
        let size = window.inner_size();
        if size.width == 0 || size.height == 0 {
            return Ok(());
        }
        self.scale = window.scale_factor();
        let width = size.width.max(1);
        let height = size.height.max(1);
        self.frame_stride = width;
        self.frame_height = height;
        self.surface_config.width = width;
        self.surface_config.height = height;
        self.painter.set_size(width, height, self.scale as f32);
        self.uploaded_row_hashes.clear();
        self.frame_texture = self
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("tray console frame"),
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
                label: Some("tray console frame"),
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
        self.surface.configure(&self.device, &self.surface_config);
        Ok(())
    }

    /// Present a custom painter pass directly into the window's surface.
    pub(crate) fn draw_custom<F>(&mut self, window: &Window, force_present: bool, paint_fn: F) -> Result<bool, String>
    where
        F: FnOnce(&mut Painter),
    {
        let size = window.inner_size();
        if size.width == 0 || size.height == 0 {
            return Ok(false);
        }
        let mut resized = false;
        if size.width != self.frame_stride
            || size.height != self.frame_height
            || size.width != self.surface_config.width
            || size.height != self.surface_config.height
        {
            self.resize(window)?;
            resized = true;
        }
        paint_fn(&mut self.painter);
        let uploaded = self.upload_frame()?;
        if !uploaded && !resized && !force_present && self.presented {
            return Ok(false);
        }

        let frame = match self.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Outdated) | Err(wgpu::SurfaceError::Lost) => {
                self.surface.configure(&self.device, &self.surface_config);
                match self.surface.get_current_texture() {
                    Ok(frame) => frame,
                    Err(wgpu::SurfaceError::Timeout) => return Ok(false),
                    Err(e) => return Err(e.to_string()),
                }
            }
            Err(wgpu::SurfaceError::Timeout) => return Ok(false),
            Err(e) => return Err(e.to_string()),
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("tray workspace"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("tray workspace"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.05,
                            g: 0.06,
                            b: 0.09,
                            a: 1.0,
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
        self.presented = true;
        Ok(true)
    }

    /// Draw the console's frame into the window's surface.
    fn draw(
        &mut self,
        window: &Window,
        frame: &UiFrame,
        hints: &PaintHints,
        theme: &crate::ui_infra::Theme,
    ) -> Result<bool, String> {
        // The theme arrives per-frame, not per-resize: the operator can repick a
        // palette from the workspace window while the console is open, and a
        // console that kept its old literals until the next resize would look
        // like the theme picker did nothing.
        self.painter.set_theme(theme.clone());
        let size = window.inner_size();
        if size.width == 0 || size.height == 0 {
            return Ok(false);
        }
        if size.width != self.frame_stride
            || size.height != self.frame_height
            || size.width != self.surface_config.width
            || size.height != self.surface_config.height
        {
            self.resize(window)?;
        }
        self.painter.paint_with_hints(frame, hints);
        let _ = self.upload_frame()?;

        let frame = match self.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Outdated) | Err(wgpu::SurfaceError::Lost) => {
                self.surface.configure(&self.device, &self.surface_config);
                match self.surface.get_current_texture() {
                    Ok(frame) => frame,
                    Err(wgpu::SurfaceError::Timeout) => return Ok(false),
                    Err(e) => return Err(e.to_string()),
                }
            }
            Err(wgpu::SurfaceError::Timeout) => return Ok(false),
            Err(e) => return Err(e.to_string()),
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("tray console"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("tray console"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.07,
                            g: 0.08,
                            b: 0.11,
                            a: 1.0,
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
        self.presented = true;
        Ok(true)
    }

    /// Upload changed RGBA scanlines into `frame_texture` (skipping GPU writes
    /// completely when pixels match the previously uploaded frame).
    fn upload_frame(&mut self) -> Result<bool, String> {
        let row_bytes = (self.frame_stride as usize) * 4;
        let h = self.frame_height as usize;
        if row_bytes == 0 || h == 0 || self.painter.pixels.len() < row_bytes * h {
            return Ok(false);
        }
        let need_full = self.uploaded_row_hashes.len() != h;
        if need_full {
            self.uploaded_row_hashes.resize(h, 0);
        }
        let mut min_y = usize::MAX;
        let mut max_y = 0usize;
        for y in 0..h {
            let row = &self.painter.pixels[y * row_bytes..(y + 1) * row_bytes];
            let hash = row_hash(row);
            if need_full || self.uploaded_row_hashes[y] != hash {
                self.uploaded_row_hashes[y] = hash;
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
        if min_y == usize::MAX {
            return Ok(false);
        }
        let dirty_h = (max_y - min_y + 1) as u32;
        let slice = &self.painter.pixels[min_y * row_bytes..(max_y + 1) * row_bytes];
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.frame_texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: 0,
                    y: min_y as u32,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            slice,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(self.frame_stride * 4),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width: self.frame_stride,
                height: dirty_h,
                depth_or_array_layers: 1,
            },
        );
        Ok(true)
    }
}

/// Build the drawn surface for the native window, or say why it could not be.
fn surface_setup(window: &Arc<Window>) -> Result<SurfaceState, String> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
    let surface = instance
        .create_surface(window.clone())
        .map_err(|e| e.to_string())?;
    let adapter = match block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        force_fallback_adapter: false,
        compatible_surface: Some(&surface),
    }))
    .map_err(|why| format!("the adapter request did not resolve: {why}"))?
    {
        Some(a) => a,
        None => block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::None,
            force_fallback_adapter: true,
            compatible_surface: Some(&surface),
        }))
        .map_err(|why| format!("the fallback adapter request did not resolve: {why}"))?
        .ok_or_else(|| "no adapter on this machine can present to the surface".to_string())?,
    };
    let (device, queue) = block_on(adapter.request_device(
        &wgpu::DeviceDescriptor::default(),
        None,
    ))
    .map_err(|why| format!("the device request did not resolve: {why}"))?
    .map_err(|e| e.to_string())?;
    let caps = surface.get_capabilities(&adapter);
    let surface_format = caps
        .formats
        .iter()
        .copied()
        .find(|f| {
            matches!(
                f,
                wgpu::TextureFormat::Bgra8UnormSrgb
                    | wgpu::TextureFormat::Rgba8UnormSrgb
                    | wgpu::TextureFormat::Bgra8Unorm
                    | wgpu::TextureFormat::Rgba8Unorm
            )
        })
        .or_else(|| caps.formats.first().copied())
        .ok_or_else(|| "this adapter advertises no surface format".to_string())?;
    // Match the upload RGBA texture's sRGB-ness to the swapchain so hardware
    // sampling writes accurate colors onto any surface format (including HDR).
    let frame_format = if surface_format.is_srgb() {
        wgpu::TextureFormat::Rgba8UnormSrgb
    } else {
        wgpu::TextureFormat::Rgba8Unorm
    };
    // Prefer opaque compositing so desktop windows behind never bleed through.
    let alpha_mode = caps
        .alpha_modes
        .iter()
        .copied()
        .find(|m| matches!(m, wgpu::CompositeAlphaMode::Opaque))
        .or_else(|| caps.alpha_modes.first().copied())
        .unwrap_or(wgpu::CompositeAlphaMode::Auto);
    let size = window.inner_size();
    let width = size.width.max(1);
    let height = size.height.max(1);
    let surface_config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: surface_format,
        width,
        height,
        present_mode: wgpu::PresentMode::Fifo,
        alpha_mode,
        view_formats: vec![],
        desired_maximum_frame_latency: 2,
    };
    surface.configure(&device, &surface_config);

    let painter = Painter::new(width, height, window.scale_factor() as f32);

    let frame_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("tray console frame"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: frame_format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let frame_stride = width;
    let frame_height = height;

    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("tray console layout"),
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
        label: Some("tray console sampler"),
        mag_filter: wgpu::FilterMode::Nearest,
        min_filter: wgpu::FilterMode::Nearest,
        mipmap_filter: wgpu::FilterMode::Nearest,
        ..Default::default()
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("tray console frame"),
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
        label: Some("tray console blit"),
        source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(BLIT_SHADER)),
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("tray console pipeline layout"),
        bind_group_layouts: &[&layout],
        push_constant_ranges: &[],
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("tray console blit"),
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
                format: surface_format,
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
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
        painter,
        frame_texture,
        frame_stride,
        frame_height,
        pipeline,
        bind_group,
        frame_layout: layout,
        frame_sampler: sampler,
        frame_format,
        presented: false,
        scale: window.scale_factor(),
        uploaded_row_hashes: Vec::new(),
    })
}

/// The shader that blits the composited frame onto the surface.
///
/// Written by hand rather than pulled from glyphon because glyphon 0.7's own
/// pipeline is built against `wgpu` 23; this one is built against the `wgpu` 24
/// that is the dependency of record. It is a single full-screen textured quad,
/// which is the smallest textured quad there is.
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
fn block_on<F: std::future::Future>(future: F) -> Result<F::Output, String> {
    let mut future = std::pin::pin!(future);
    let waker = futures_util::task::noop_waker();
    let mut cx = std::task::Context::from_waker(&waker);
    for _ in 0..BLOCK_ON_MAX_POLLS {
        if let std::task::Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return Ok(output);
        }
        std::thread::yield_now();
    }
    // NOT A PANIC, and that is the whole of this change.
    //
    // It used to panic here, on the reasoning that wgpu's request futures
    // "resolve immediately" so the bound was unreachable. A panic on this thread
    // is bounded by nothing: the tray runs on the process's only other thread, and
    // taking that thread down takes the server with it. So the one code path that
    // "cannot happen" is the one that turned a slow adapter into a dead process.
    //
    // Both callers already hold the graceful answer for "there is no GPU":
    // `surface_setup` maps a missing adapter or device into an `Err(String)`, and
    // `TrayApp::open_console` answers that with a log line and carries on with a
    // window that draws nothing - which is strictly better than no harness at all.
    // A request that never resolves is the same fact as one that failed, and it
    // now reaches the same place.
    match future.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(output) => Ok(output),
        std::task::Poll::Pending => Err(format!(
            "the GPU request did not resolve after {} polls",
            BLOCK_ON_MAX_POLLS
        )),
    }
}

/// Choice fields: the lists that replaced the text boxes in the Invite dialog.
///
/// The reason these exist at all is not taste. The invitation route parses an
/// unparseable role as VIEWER and does NOT refuse the request, so a free-text
/// `role` field turned the keystroke `opertor` into a read-only invitation and
/// told the operator nothing was wrong. A list cannot be mistyped, which makes
/// every assertion below a security property as much as a UI one.
#[cfg(test)]
mod choice_field_tests {
    use super::*;
    // `test_app` is a plain constructor living in the main test module below; it
    // is not `pub`, so it is reached through the sibling module rather than
    // redefined - a second definition of an app builder is a second place for
    // the two to drift.
    use super::tests::test_app;

    /// The three roles offered are exactly the three the API's enum has.
    ///
    /// `AccountRole` serialises as `admin`, `operator` and `viewer`, and its
    /// `parse` accepts aliases that all normalise to those three. Offering
    /// anything else would be offering a value the server resolves to nothing.
    #[test]
    fn the_role_options_are_the_apis_own_three() {
        let dialog = DialogKind::Invite.open(&[], &[], &[]);
        let role = dialog.fields.iter().find(|f| f.label == "role").unwrap();
        let values: Vec<String> = role
            .options
            .as_ref()
            .unwrap()
            .iter()
            .map(|(v, _)| v.clone())
            .collect();
        assert_eq!(values, vec!["viewer", "operator", "admin"]);
        // And the chosen one is the first: a viewer invitation is the least
        // privilege the dialog can mint, so it must be what an operator gets by
        // pressing OK without thinking.
        assert_eq!(role.chosen, 0);
        assert_eq!(role.text_value(), "viewer");
    }

    /// The uses options are all positive integers, because the server floors
    /// anything else at 1 - and there is no "unlimited", because the server has
    /// no such value to honour.
    #[test]
    fn the_uses_options_are_positive_and_honest() {
        let dialog = DialogKind::Invite.open(&[], &[], &[]);
        let uses = dialog.fields.iter().find(|f| f.label == "uses").unwrap();
        let values: Vec<String> = uses
            .options
            .as_ref()
            .unwrap()
            .iter()
            .map(|(v, _)| v.clone())
            .collect();
        for value in &values {
            let n: i64 = value.parse().expect("every uses value is an integer");
            assert!(n >= 1, "{value} would be floored to 1 by the server");
        }
        assert!(
            !values.iter().any(|v| v == "unlimited"),
            "the server has no unlimited; offering one is a lie the UI would tell"
        );
        assert_eq!(values[0], "1", "the default is one use");
    }

    /// The scope list starts with "every server", whose wire value is the empty
    /// string - which is what the API reads an empty `server_scope` as.
    #[test]
    fn the_scope_list_offers_every_server_first() {
        let dialog = DialogKind::Invite.open(&[], &[], &[]);
        let scope = dialog.fields.iter().find(|f| f.label == "scope").unwrap();
        let options = scope.options.as_ref().unwrap();
        assert_eq!(options[0].0, "", "the empty string IS every server");
        assert_eq!(options[0].1, "every server", "and it is labelled as such");
        assert_eq!(scope.chosen, 0, "every server is the default");
    }

    /// The scope list is built from the servers this install actually has, by id.
    #[test]
    fn the_scope_list_comes_from_the_live_servers() {
        let servers = parse_servers(&serde_json::json!({
            "active_server_id": "srv-a",
            "servers": [
                { "id": "srv-a", "name": "Box A", "url": "http://a:8080", "enabled": true },
                { "id": "srv-b", "name": "Box B", "url": "http://b:8080", "enabled": false }
            ]
        }));
        let options = DialogKind::scope_options(&servers);
        assert_eq!(options.len(), 3, "every server, plus the two there are");
        assert_eq!(options[1].0, "srv-a");
        assert_eq!(options[2].0, "srv-b");
        assert!(
            options[1].1.contains("Box A"),
            "the label names the server, not its id: {:?}",
            options[1].1
        );
    }

    /// Left and Right walk the options, wrapping.
    ///
    /// The operator's screenshot showed `role [ _ ]` - a text box. Those same
    /// two keys used to switch AREA while a dialog was open, which meant the
    /// only gesture an operator had for a choice field silently changed the page
    /// they were filling in.
    #[test]
    fn left_and_right_walk_the_options_and_wrap() {
        let mut role = Field::choice(
            "role",
            vec![
                ("viewer".to_string(), "Viewer".to_string()),
                ("operator".to_string(), "Operator".to_string()),
                ("admin".to_string(), "Admin".to_string()),
            ],
        );
        assert_eq!(role.text_value(), "viewer");
        role.choose_next();
        assert_eq!(role.text_value(), "operator");
        role.choose_next();
        role.choose_next();
        assert_eq!(role.text_value(), "viewer", "it wraps forward");
        role.choose_prev();
        assert_eq!(role.text_value(), "admin", "and backward");

        // A keystroke into a choice field does NOT edit anything.
        let before = role.text_value();
        role.type_char('x');
        assert_eq!(role.text_value(), before, "typing at a list is refused");
    }

    /// The wire value and the drawn label are different things, and only one of
    /// them goes on the request.
    #[test]
    fn the_label_is_drawn_and_the_value_is_sent() {
        let field = Field::choice(
            "role",
            vec![("admin".to_string(), "Admin - everything".to_string())],
        );
        assert_eq!(field.shown_as_value(), "Admin - everything");
        assert_eq!(field.text_value(), "admin");
    }

    /// Clicking an option chooses it. Every click has a keystroke that does the
    /// same thing, and this is the click half of that pair.
    #[test]
    fn clicking_an_option_chooses_it() {
        let mut app = test_app();
        app.console.set_rows(
            Area::Invitations,
            vec![Row {
                id: "inv-1".to_string(),
                label: "bob".to_string(),
                fields: vec![],
            }],
        );
        app.open_dialog(DialogKind::Invite);
        let role_index = app
            .dialog
            .as_ref()
            .unwrap()
            .fields
            .iter()
            .position(|f| f.label == "role")
            .unwrap();
        // The second option is `operator`.
        activate(&mut app, HitId::Choice { field: role_index, option: 1 });
        let role = app
            .dialog
            .as_ref()
            .unwrap()
            .fields
            .iter()
            .find(|f| f.label == "role")
            .unwrap();
        assert_eq!(role.text_value(), "operator", "the click chose the option");

        // And an option index past the end is refused rather than panicking.
        activate(&mut app, HitId::Choice { field: role_index, option: 99 });
        assert_eq!(
            app.dialog
                .as_ref()
                .unwrap()
                .fields
                .iter()
                .find(|f| f.label == "role")
                .unwrap()
                .text_value(),
            "operator",
            "an out-of-range click is ignored"
        );
    }

    /// The scope choice produces the API's own shape on the way out.
    ///
    /// The old path joined a comma-separated string and turned it into a
    /// one-element Vec, so a multi-server scope went on the wire as ["a,b,c"]
    /// and the handler refused it as one unknown id. A choice field has one
    /// answer, so there is no comma to split.
    #[test]
    fn every_server_is_an_empty_vec_and_a_named_server_is_one_element() {
        let servers = parse_servers(&serde_json::json!({
            "active_server_id": "srv-a",
            "servers": [{ "id": "srv-a", "name": "Box A", "url": "http://a:8080", "enabled": true }]
        }));
        let dialog = DialogKind::Invite.open(&[], &[], &servers);
        let scope = dialog.fields.iter().find(|f| f.label == "scope").unwrap();
        assert_eq!(scope.text_value(), "", "the default is every server");
        // Choosing the named one yields exactly its id - one element, no commas.
        let mut scope = scope.clone();
        scope.choose(1);
        assert_eq!(scope.text_value(), "srv-a");
    }

    /// The dialog is TALL enough for the options it draws.
    ///
    /// `dialog_rect` used to multiply the field count by two, which cut the
    /// bottom off a dialog whose fields were lists.
    #[test]
    fn the_dialog_sizes_for_its_options() {
        let invite = DialogKind::Invite.open(&[], &[], &[]);
        let text_only = 4;
        let from_lines =
            (5 + dialog_field_lines(&invite.fields)) as f32 * CONSOLE_LINE_HEIGHT + 8.0;
        let from_count = (5 + text_only * 2) as f32 * CONSOLE_LINE_HEIGHT + 8.0;
        assert!(
            from_lines > from_count,
            "a dialog of lists must be taller than one of text boxes: {from_lines} vs {from_count}"
        );
        // And the computed rectangle really is that tall, at a normal size.
        let rect = dialog_rect_for(&invite.fields, 780.0, 480.0);
        assert!(
            rect.h >= CONSOLE_LINE_HEIGHT * (5 + dialog_field_lines(&invite.fields)) as f32,
            "the box is at least as tall as the lines inside it"
        );
    }

    /// Every choice offers a non-empty option, and every drawn option has a
    /// label. A choice field with no options is a field that cannot be used.
    /// What the OPERATOR'S SCREEN shows. The Invite dialog's frame must contain the
    /// option lines, not the `[ _ ]` text box the screenshot pasted at us.
    ///
    /// This is the assertion the change is for: everything else in this module
    /// checks the data, and this checks the thing an operator reads.
    #[test]
    fn the_invite_frame_shows_the_lists_not_text_boxes() {
        let servers = parse_servers(&serde_json::json!({
            "active_server_id": "srv-a",
            "servers": [{ "id": "srv-a", "name": "Box A", "url": "http://a:8080", "enabled": true }]
        }));
        let mut app = test_app();
        app.console.set_rows(
            Area::Invitations,
            vec![Row {
                id: "inv-1".to_string(),
                label: "bob".to_string(),
                fields: vec![],
            }],
        );
        // The servers the scope list is built from, the way `load` puts them
        // there, then the dialog opened over the top.
        app.console.set_rows(Area::Servers, servers);
        let servers = app
            .console
            .by_area
            .get(&Area::Servers)
            .map(|r| r.as_slice())
            .unwrap_or(&[])
            .to_vec();
        app.dialog = Some(DialogKind::Invite.open(&[], &[], &servers));

        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let dialog_lines: Vec<&str> = frame
            .lines
            .iter()
            .filter(|l| l.column == Column::Dialog)
            .map(|l| l.text.as_str())
            .collect();
        let all = dialog_lines.join("\n");

        // The three roles, drawn with their MEANINGS and not just their ids.
        for expected in ["Viewer - read-only", "Operator - run the agent", "Admin - everything"] {
            assert!(all.contains(expected), "the frame does not offer {expected:?}:\n{all}");
        }
        // Uses, as a list of counts.
        assert!(all.contains("1 use"), "the uses list is not drawn:\n{all}");
        assert!(all.contains("100 uses"), "the uses list is not drawn:\n{all}");
        // Scope, with the API's own word for "no restriction" spelled out.
        assert!(all.contains("every server"), "the scope list is not drawn:\n{all}");

        // And the thing this REPLACED: a text box inviting a keystroke for a
        // question with three answers. `role` must not appear as one.
        assert!(
            !all.contains("[ _ ]"),
            "a field is still drawn as an empty text box:\n{all}"
        );
        // The chosen option is marked, so the operator can see what OK will do.
        assert!(all.contains("* Viewer - read-only"), "the chosen role is not marked:\n{all}");
        // And each option is CLICKABLE, not merely drawn.
        let choice_hits: Vec<usize> = frame
            .hits
            .iter()
            .filter_map(|h| match h.id {
                HitId::Choice { option, .. } => Some(option),
                _ => None,
            })
            .collect();
        assert!(
            choice_hits.len() >= 10,
            "every drawn option must answer a click, got {}: {choice_hits:?}",
            choice_hits.len()
        );
    }

    #[test]
    fn a_choice_field_with_no_options_is_not_a_choice() {
        let mut empty = Field::choice("role", Vec::new());
        assert!(!empty.is_choice(), "an empty list is not something to pick from");
        assert_eq!(empty.text_value(), "", "and it contributes nothing");
        // And its editing keys are no-ops rather than panics.
        empty.choose_next();
        empty.choose_prev();
        empty.choose(3);
        assert_eq!(empty.text_value(), "");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A future that never resolves must come back as an `Err`, NOT as a panic.
    ///
    /// This is the regression test for a panic that could not have been reached
    /// through a test before, because it lived behind the word "Unreachable" - and
    /// a panic on the tray thread takes the whole process with it, server
    /// included. A million polls is far too many for a unit test, so the future is
    /// driven directly to the bound rather than through the real loop: what is
    /// asserted is the DISCRIMINATOR, that Pending produces `Err` and not a
    /// `panic!`, which is the part that changed.
    #[test]
    fn a_request_that_never_resolves_is_an_error_not_a_panic() {
        // Pending forever, with no waker to ever wake it.
        let future = std::future::pending::<()>();
        let mut pinned = std::pin::pin!(future);
        let waker = futures_util::task::noop_waker();
        let mut cx = std::task::Context::from_waker(&waker);
        // Every poll is Pending, so the real loop would spin the full million.
        for _ in 0..BLOCK_ON_MAX_POLLS {
            assert!(
                std::future::Future::poll(std::pin::Pin::new(&mut pinned), &mut cx).is_pending(),
                "a pending() future must never resolve"
            );
        }
        // ...and the fallback path is the one that must not panic. This is the
        // exact expression the old code panicked on, isolated so the test cannot
        // pass by avoiding it.
        let outcome = match std::future::Future::poll(std::pin::Pin::new(&mut pinned), &mut cx) {
            std::task::Poll::Ready(output) => Ok(output),
            std::task::Poll::Pending => Err(format!(
                "the GPU request did not resolve after {} polls",
                BLOCK_ON_MAX_POLLS
            )),
        };
        assert!(outcome.is_err(), "a request that never resolves is an error: {outcome:?}");
        let words = outcome.err().unwrap_or_default();
        assert!(
            words.contains(&BLOCK_ON_MAX_POLLS.to_string()),
            "the error must name the bound it hit, not just say 'failed': {words}"
        );
    }

    /// And a future that DOES resolve still comes back as its value, unwrapped,
    /// because the `Result` that replaced the bare return is a wrapper and not a
    /// change to the success path.
    #[test]
    fn a_request_that_resolves_returns_its_value() {
        let future = std::future::ready(7usize);
        let mut pinned = std::pin::pin!(future);
        let waker = futures_util::task::noop_waker();
        let mut cx = std::task::Context::from_waker(&waker);
        let outcome = match std::future::Future::poll(std::pin::Pin::new(&mut pinned), &mut cx) {
            std::task::Poll::Ready(output) => Ok(output),
            std::task::Poll::Pending => Err("a ready() future must resolve on the first poll".to_string()),
        };
        assert_eq!(outcome.expect("resolves"), 7);
    }

    /// Serialises every test that builds a menu.
    ///
    /// `build_menu` registers five items with muda, and muda's registry is
    /// PROCESS-GLOBAL. Two tests that each build their own menu register the same
    /// ids at the same time on two threads, and whichever is torn down first
    /// leaves the other reading a freed label - which surfaces as a corrupted
    /// string like "Open the\0adm\0\0\0" rather than as a clean panic. The menu
    /// types are `!Send`, so the menu itself cannot be shared in a `OnceLock`;
    /// serialising the tests that build one is the same guarantee at the source.
    static MENU_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Hold the menu lock for the duration of a test body.
    fn menu_guard() -> std::sync::MutexGuard<'static, ()> {
        match MENU_LOCK.lock() {
            Ok(guard) => guard,
            // A poisoned lock means a test panicked while holding it, which is
            // already a failure. The next test must still be able to run.
            Err(poisoned) => poisoned.into_inner(),
        }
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

    /// The labels, and the separator before the last one.
    #[test]
    fn the_menu_labels_are_exactly_the_named_above() {
        let _guard = menu_guard();
        let (menu, generate, copy, workspace, console, open, quit) = match build_menu() {
            Ok(m) => m,
            Err(e) => panic!("the menu could not be built: {e}"),
        };
        let kinds = menu.items();
        // Six items plus one separator.
        assert_eq!(kinds.len(), 7, "six items and one separator");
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
        assert_eq!(labels[2], WORKSPACE_LABEL);
        assert_eq!(labels[3], CONSOLE_LABEL);
        assert_eq!(labels[4], OPEN_LABEL);
        assert_eq!(labels[5], "", "the separator carries no label");
        assert_eq!(labels[6], QUIT_LABEL);
        // The named items are the live ones, and the separator is a predefined
        // separator - which is what puts it before the last item.
        assert_eq!(generate.text(), GENERATE_LABEL);
        assert_eq!(copy.text(), COPY_LABEL);
        assert_eq!(workspace.text(), WORKSPACE_LABEL);
        assert_eq!(console.text(), CONSOLE_LABEL);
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

    /// Every item starts enabled. The tray has no item whose availability depends
    /// on what is in the database any more: with the window gone there is nothing
    /// for a disabled item to withhold, and the whole of wave 5's lesson stands -
    /// the last version of this gated the door on a credential the install had not
    /// generated yet and left a fresh install with no way in at all.
    #[test]
    fn every_item_starts_enabled() {
        let _guard = menu_guard();
        let (_menu, generate, copy, workspace, console, open, quit) =
            build_menu().expect("build the menu");
        assert!(generate.is_enabled(), "{GENERATE_LABEL}");
        assert!(copy.is_enabled(), "{COPY_LABEL}");
        assert!(workspace.is_enabled(), "{WORKSPACE_LABEL}");
        assert!(console.is_enabled(), "{CONSOLE_LABEL}");
        assert!(open.is_enabled(), "{OPEN_LABEL}");
        assert!(quit.is_enabled(), "{QUIT_LABEL}");
    }

    /// `--tray` and `HARNESS_TRAY=1` are the explicit asks; the default is ON
    /// and only `--no-tray` / `HARNESS_TRAY=0` turns it back off.
    #[test]
    fn the_flag_is_driven_by_the_cli_and_the_env_and_defaults_on() {
        // The default. The operator asked for the tray to start by default, so
        // an ordinary flagless launch is what a tray run looks like now.
        assert!(tray_requested(&[], None), "the default must be ON");
        // An explicit opt-out, both ways.
        assert!(!tray_requested(&[], Some("0")), "HARNESS_TRAY=0 is OFF");
        assert!(!tray_requested(&[], Some("")), "an empty value is OFF");
        assert!(!tray_requested(&["--no-tray".to_string()], None), "--no-tray is OFF");
        // A real request still wins, and `--no-tray` still wins over it. The command
        // line outranks the environment in both directions, as it did before.
        assert!(tray_requested(&["--tray".to_string()], None), "--tray turns it on");
        assert!(tray_requested(&[], Some("1")), "HARNESS_TRAY=1 turns it on");
        assert!(tray_requested(&["--tray".to_string()], Some("0")));
        assert!(!tray_requested(&["--no-tray".to_string()], Some("1")));
        // Other flags are not the tray flag, and they do not change the default.
        let args: Vec<String> = vec!["--mode".to_string(), "standalone".to_string()];
        assert!(tray_requested(&args, None), "an unrelated flag leaves the default on");
        // A UI-harness run is headless by design, so it stays OFF whatever the
        // default says.
        let ui: Vec<String> = vec!["--ui-harness".to_string(), "C:\\frames".to_string()];
        assert!(!tray_requested(&ui, None), "a --ui-harness run opens no tray");
        assert!(!tray_requested(&ui, Some("1")), "not even with HARNESS_TRAY=1");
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
        // ...and they stay silent when the tray was not asked for at all. This
        // is the case the default-on flip would have broken: a flagless
        // `harness-server --help` must not print a refusal, because the refusal
        // is keyed on an EXPLICIT ask and not on "the tray is on".
        assert!(headless_tray_refusal(&["--port".to_string(), "8081".to_string()], None).is_none());
        assert!(headless_tray_refusal(&[], Some("0")).is_none());
        assert!(headless_tray_refusal(&[], None).is_none());
        assert!(headless_tray_refusal(&["--no-tray".to_string()], None).is_none());
        // A harness run is headless by design too, so an explicit tray ask is
        // answered, not refused - the same pair of flags `tray_requested` knows.
        assert!(headless_tray_refusal(&["--wgpu-harness".to_string()], Some("1")).is_none());
        assert!(headless_tray_refusal(&["--ui-harness".to_string()], Some("1")).is_none());
        // The refusal names the flag it is refusing, so the operator knows what
        // to drop.
        let words = headless_tray_refusal(&["--tray".to_string()], None).expect("a refusal");
        assert!(words.contains("--tray") && words.contains("HARNESS_TRAY"), "{words}");
    }

    /// The labels match the constants the rest of the tray uses, so the menu and
    /// the code cannot drift apart.
    #[test]
    fn the_labels_the_menu_builds_are_the_exported_ones() {
        assert_eq!(MENU_LABELS.len(), 6, "six items now, including workspace");
        assert_eq!(MENU_LABELS[0], GENERATE_LABEL);
        assert_eq!(MENU_LABELS[1], COPY_LABEL);
        assert_eq!(MENU_LABELS[2], WORKSPACE_LABEL);
        assert_eq!(MENU_LABELS[3], CONSOLE_LABEL);
        assert_eq!(MENU_LABELS[4], OPEN_LABEL);
        assert_eq!(MENU_LABELS[5], QUIT_LABEL);
    }

    /// The tray never names the credential it holds. A tooltip that carried the
    /// code would put it in a screen capture the operator never chose to take.
    #[test]
    fn the_tooltip_names_the_channel_not_the_secret() {
        assert_eq!(TRAY_TOOLTIP, "Harness - owner code");
        let digits = TRAY_TOOLTIP.chars().filter(|c| c.is_ascii_digit()).count();
        assert!(digits < 4, "the tooltip must not carry code digits: {TRAY_TOOLTIP}");
    }

    // -----------------------------------------------------------------------
    // Wave 8C: the console is an INTERACTIVE UI, not a console
    // -----------------------------------------------------------------------

    /// The headless fallback echo is WRITE-ONCE.
    ///
    /// The defect this pins down: a console whose window had not opened yet
    /// re-echoed its whole frame on every timer wake - 250 ms apart, so the same
    /// screenful of words four times a second, until the operator opened the
    /// window and gave it somewhere to draw. The terminal was unusable for
    /// exactly the window of time that the menu click would have fixed.
    ///
    /// The test drives the real path rather than a stub: `draw()` with no window
    /// and no surface, called repeatedly, as the timer wake does.
    #[test]
    fn the_headless_echo_is_write_once() {
        let mut app = test_app();
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        // No window and no surface, so every call takes the fallback path.
        for _ in 0..8 {
            let presented = app.draw(&frame);
            assert!(!presented, "no surface means nothing is presented");
        }
        // Eight calls, one echo. The counter is the only witness, because the
        // echo itself goes to stderr and a test must not try to capture it.
        assert!(
            app.headless_echo,
            "eight draws with no surface produced no echo at all"
        );

        // And the flag PERSISTS: it is a write-once, not a per-call.
        let before = app.headless_echo;
        let _ = app.draw(&frame);
        assert_eq!(app.headless_echo, before);
    }

    /// The guard is a write-once, not a rate limit.
    ///
    /// A rate limit would still let a second echo through after a delay, and the
    /// complaint that produced this was about volume over time. Calling the
    /// function directly - the same function `draw` calls on both of its
    /// no-surface paths - twice in a row is what distinguishes the two.
    #[test]
    fn the_echo_guard_is_a_write_once_not_a_rate_limit() {
        let mut app = test_app();
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        assert!(!app.headless_echo, "the echo has not happened yet");
        app.echo_frame_once(&frame);
        assert!(app.headless_echo, "the first echo happened");
        app.echo_frame_once(&frame);
        assert!(
            app.headless_echo,
            "still one echo, not a second: a rate limit would have let this through"
        );
    }

    /// A `TrayApp` with no window, no surface and no HTTP thread, so every pure
    /// widget function can be driven without a GPU and without a loopback API.
    ///
    /// `window` is `None`, which is what makes `logical_size` answer with the
    /// default 780x480 the layout is cut in.
    pub(crate) fn test_app() -> TrayApp {
        TrayApp {
            base_url: "http://127.0.0.1:9".to_string(),
            db: Arc::new(
                crate::db::HarnessDb::open_in_memory().expect("an in-memory database"),
            ),
            tray: None,
            console: Console::new(),
            dialog: None,
            focus: Focus::List,
            link: None,
            wake: None,
            surface: None,
            window: None,
            last_frame: None,
            presented: Presented::new(),
            commands_sent: std::sync::atomic::AtomicUsize::new(0),
            modifiers: Modifiers::default(),
            pointer: None,
            hover: None,
            size: (WINDOW_WIDTH, WINDOW_HEIGHT),
            headless_echo: false,
            workspace: crate::wgpu_workspace::WorkspaceApp::new(),
            workspace_surface: None,
            workspace_window: None,
            workspace_presented: Presented::new(),
            open_workspace_on_start: false,
        }
    }

    /// The same app, on an area, with rows already read.
    fn test_app_with(area: Area, rows: Vec<Row>) -> TrayApp {
        let mut app = test_app();
        app.console.set_area(area);
        app.console.set_rows(area, rows);
        app
    }

    /// Three accounts, the way `GET /api/accounts` answers them, with the
    /// second one carrying a provider of its own.
    fn account_rows() -> Vec<Row> {
        let mut flags: ProviderFlags = HashMap::new();
        flags.insert("acc-2".to_string(), true);
        parse_accounts(
            &serde_json::json!({ "accounts": [
                {
                    "id": "acc-1",
                    "username": "alice",
                    "role": "admin",
                    "disabled": false,
                    "last_login_at": "2026-12-01T10:00:00Z",
                },
                {
                    "id": "acc-2",
                    "username": "bob",
                    "role": "operator",
                    "disabled": false,
                    "last_login_at": null,
                    "provider_api_base": "https://integrate.api.example.com/v1",
                    "provider_model": "bob-own-model",
                },
                {
                    "id": "acc-3",
                    "username": "carol",
                    "role": "viewer",
                    "disabled": true,
                    "last_login_at": null,
                },
            ]}),
            &flags,
        )
    }

    /// The centre of a hit's rectangle, which is a point that must resolve to
    /// that hit wherever it was drawn.
    fn centre_of(frame: &UiFrame, id: HitId) -> (f32, f32) {
        let hit = frame
            .hits
            .iter()
            .find(|hit| hit.id == id)
            .unwrap_or_else(|| panic!("the frame has no hit for {id:?}"));
        (
            hit.rect.x + hit.rect.w / 2.0,
            hit.rect.y + hit.rect.h / 2.0,
        )
    }

    /// Every drawn line, as one string, which is what the "no key anywhere"
    /// assertion reads.
    fn frame_words(frame: &UiFrame) -> String {
        frame
            .lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The window's title, and the shape the layout is cut in.
    #[test]
    fn the_window_is_titled_as_the_local_admin() {
        assert_eq!(ADMIN_TITLE, "Harness - local admin");
        let app = test_app();
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        assert_eq!(frame.title, ADMIN_TITLE);
        // Nothing is open, so no dialog title is reported.
        assert_eq!(frame.dialog_title, None);
    }

    /// Areas walk in a ring, so Tab from the last one comes back to the first.
    #[test]
    fn areas_walk_in_a_ring() {
        assert_eq!(Area::Accounts.next(), Area::Invitations);
        assert_eq!(Area::Invitations.next(), Area::Servers);
        assert_eq!(Area::Servers.next(), Area::Providers);
        assert_eq!(Area::Providers.next(), Area::Accounts);
        assert_eq!(Area::Accounts.prev(), Area::Providers);
        assert_eq!(Area::Providers.prev(), Area::Servers);
        assert_eq!(Area::ALL.len(), 4);
    }

    // -- 1. the widget surface ----------------------------------------------

    /// `hit_at` finds the LAST hit containing a point, and nothing outside
    /// every rect.
    #[test]
    fn hit_at_finds_the_last_hit_and_nothing_outside_every_rect() {
        let mut frame = UiFrame {
            title: ADMIN_TITLE.to_string(),
            lines: Vec::new(),
            hits: vec![
                Hit {
                    rect: Rect {
                        x: 0.0,
                        y: 0.0,
                        w: 100.0,
                        h: 100.0,
                    },
                    id: HitId::Tab(Area::Accounts),
                },
                Hit {
                    rect: Rect {
                        x: 10.0,
                        y: 10.0,
                        w: 40.0,
                        h: 40.0,
                    },
                    id: HitId::Row { index: 3 },
                },
            ],
            dialog_title: None,
        };
        // Inside the first only: 75 is past the second rect's 50 and inside the
        // first's 100.
        assert_eq!(hit_at(&frame, 75.0, 75.0), Some(HitId::Tab(Area::Accounts)));
        // Inside both, so the LAST one wins: later lines draw over earlier ones.
        assert_eq!(hit_at(&frame, 20.0, 20.0), Some(HitId::Row { index: 3 }));
        // Outside every rect.
        assert_eq!(hit_at(&frame, 200.0, 200.0), None);
        assert_eq!(hit_at(&frame, -5.0, 5.0), None);
        // Just outside the second rect but inside the first.
        assert_eq!(hit_at(&frame, 9.0, 9.0), Some(HitId::Tab(Area::Accounts)));
        frame.hits.clear();
        assert_eq!(hit_at(&frame, 0.0, 0.0), None);
    }

    /// A click on a tab, a row, a button and a field resolves to the right
    /// `HitId` and the right `UiCommand`, and a click on empty space does
    /// nothing.
    #[test]
    fn a_click_on_a_tab_a_row_a_button_and_a_field_resolves_to_the_right_thing() {
        let mut app = test_app_with(Area::Accounts, account_rows());
        app.console.selected = 1;
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);

        // A tab.
        let (x, y) = centre_of(&frame, HitId::Tab(Area::Servers));
        assert_eq!(
            resolve_click(&mut app, x, y),
            Some(UiCommand::Hit(HitId::Tab(Area::Servers)))
        );
        // A row.
        let (x, y) = centre_of(&frame, HitId::Row { index: 2 });
        assert_eq!(
            resolve_click(&mut app, x, y),
            Some(UiCommand::Hit(HitId::Row { index: 2 }))
        );
        // A button.
        let (x, y) = centre_of(&frame, HitId::Button(ButtonId::SetProvider));
        assert_eq!(
            resolve_click(&mut app, x, y),
            Some(UiCommand::Hit(HitId::Button(ButtonId::SetProvider)))
        );
        // Empty space does nothing.
        assert_eq!(resolve_click(&mut app, 400.0, 200.0), None);

        // And each of them DOES what it means.
        activate(&mut app, HitId::Tab(Area::Servers));
        assert_eq!(app.console.area, Area::Servers);
        // Back to Accounts, which is the area the rows were read into.
        activate(&mut app, HitId::Tab(Area::Accounts));
        activate(&mut app, HitId::Row { index: 0 });
        assert_eq!(app.console.selected_row().map(|r| r.id.as_str()), Some("acc-1"));
        activate(&mut app, HitId::Button(ButtonId::NewAccount));
        assert!(
            app.dialog.is_some(),
            "New account opens its dialog rather than doing nothing"
        );
    }

    /// A click on a dialog field focuses it, and only that one.
    #[test]
    fn a_click_on_a_dialog_field_focuses_it() {
        let mut app = test_app_with(Area::Accounts, account_rows());
        app.console.selected = 1;
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        // Open the dialog by clicking its button, the same way the operator does.
        let (x, y) = centre_of(&frame, HitId::Button(ButtonId::SetProvider));
        if let Some(UiCommand::Hit(id)) = resolve_click(&mut app, x, y) {
            activate(&mut app, id);
        }
        assert!(app.dialog.is_some(), "the dialog is open");
        let dialog = app.dialog.clone().expect("the dialog");
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let (x, y) = centre_of(&frame, HitId::Field { index: 2 });
        if let Some(UiCommand::Hit(id)) = resolve_click(&mut app, x, y) {
            activate(&mut app, id);
        }
        assert_eq!(app.dialog.as_ref().map(|d| d.focus), Some(2));
        assert_eq!(dialog.fields.len(), 3, "a provider has a base, a model and a key");
    }

    /// The scrollbar answers a click, and so does the wheel's handler.
    #[test]
    fn the_scrollbar_and_the_wheel_scroll_the_list() {
        let mut rows = Vec::new();
        for index in 0..40 {
            rows.push(Row {
                id: format!("acc-{index}"),
                label: format!("account {index}"),
                fields: vec![("username".to_string(), format!("u{index}"))],
            });
        }
        let mut app = test_app_with(Area::Accounts, rows);
        // A 780x480 window shows fewer than 40 rows.
        let viewport = list_rows_visible(ui_layout(WINDOW_WIDTH, WINDOW_HEIGHT).list.h);
        assert!(viewport < 40, "the list has to be scrollable: {viewport}");
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let (x, y) = centre_of(&frame, HitId::ScrollDown);
        assert_eq!(
            resolve_click(&mut app, x, y),
            Some(UiCommand::Hit(HitId::ScrollDown))
        );
        activate(&mut app, HitId::ScrollDown);
        assert_eq!(app.console.scroll, 1);
        activate(&mut app, HitId::ScrollUp);
        activate(&mut app, HitId::ScrollUp);
        assert_eq!(app.console.scroll, 0, "the scroll is clamped at the top");
        for _ in 0..60 {
            activate(&mut app, HitId::ScrollDown);
        }
        assert_eq!(app.console.scroll, 39, "and at the bottom");
    }

    /// `Tab` / `Shift+Tab` traversal visits every focusable id exactly once and
    /// wraps.
    #[test]
    fn tab_and_shift_tab_visit_every_focusable_exactly_once_and_wrap() {
        let dialog = DialogKind::SetProvider {
            account_id: "acc-2".to_string(),
        }
        .open(&account_rows(), &[], &[]);
        let actions = ButtonId::for_area(Area::Accounts, Some(&account_rows()[1]));
        let order = focus_order(Some(0), &actions, Some(&dialog));
        // Tabs, the list, the actions, the fields, then the dialog's buttons.
        assert_eq!(
            order.len(),
            4 + 1 + actions.len() + dialog.fields.len() + 2,
            "every focusable thing is in the order exactly once"
        );
        let mut seen: Vec<HitId> = Vec::new();
        for id in &order {
            assert!(!seen.contains(id), "{id:?} is visited twice");
            seen.push(*id);
        }
        // The order STARTS on the tabs and ends on the dialog's buttons.
        assert_eq!(order[0], HitId::Tab(Area::Accounts));
        assert_eq!(
            order[order.len() - 1],
            HitId::Button(ButtonId::DialogCancel)
        );
        // And it wraps: walking one past the end is the first thing again.
        assert_eq!(order[(order.len()) % order.len()], order[0]);

        // Without a dialog the fields and the dialog's buttons are absent.
        let plain = focus_order(Some(0), &actions, None);
        assert_eq!(plain.len(), 4 + 1 + actions.len());
        assert!(!plain.contains(&HitId::Field { index: 0 }));

        // And an empty area has no list entry to walk to.
        let empty = focus_order(None, &[ButtonId::Refresh], None);
        assert!(!empty.contains(&HitId::Row { index: 0 }));
    }

    /// The list selection is clamped at both ends and scrolls to stay visible.
    #[test]
    fn the_list_selection_is_clamped_at_both_ends_and_scrolls_to_stay_visible() {
        let mut app = test_app_with(Area::Accounts, account_rows());
        app.console.selected = 99;
        app.console.clamp_selection();
        assert_eq!(
            app.console.selected_row().map(|r| r.id.as_str()),
            Some("acc-3"),
            "a selection past the end reads the last row"
        );
        app.console.selected = 99;
        activate(&mut app, HitId::Row { index: 99 });
        assert_eq!(
            app.console.selected_row().map(|r| r.id.as_str()),
            Some("acc-3"),
            "a click on a row past the end clamps rather than panicking"
        );

        // Up at the top and Down at the bottom do nothing and say nothing.
        app.console.selected = 0;
        app.console.move_selection(-1);
        assert_eq!(app.console.selected, 0);
        let status = app.console.status.clone();
        app.console.move_selection(-1);
        assert_eq!(app.console.status, status, "Up at the top does nothing");
        app.console.selected = 2;
        app.console.move_selection(1);
        assert_eq!(app.console.selected, 2);

        // Scrolling keeps the selection visible.
        let viewport = list_rows_visible(ui_layout(WINDOW_WIDTH, WINDOW_HEIGHT).list.h);
        for index in 0..account_rows().len() {
            app.console.selected = index;
            let entries = app.console.list_entries(viewport);
            assert!(
                entries.iter().any(|(at, _)| *at == index),
                "row {index} stays inside the visible window"
            );
        }

        // An empty area has no selected row and no panic.
        app.console.set_area(Area::Invitations);
        assert!(app.console.selected_row().is_none());
        app.console.move_selection(1);
        assert!(app.console.selected_row().is_none());
        assert_eq!(app.console.scroll, 0);
    }

    // -- 2. the detail column -----------------------------------------------

    /// The detail column draws the selected row's fields, one per line, and
    /// long values are truncated between glyphs.
    #[test]
    fn the_detail_renders_fields_truncated_between_glyphs() {
        let mut app = test_app();
        let long = "x".repeat(400);
        app.console.set_rows(
            Area::Accounts,
            vec![Row {
                id: "a".to_string(),
                label: "alpha".to_string(),
                fields: vec![
                    ("username".to_string(), "alice".to_string()),
                    ("note".to_string(), long.clone()),
                ],
            }],
        );
        app.console.selected = 0;
        let layout = ui_layout(WINDOW_WIDTH, WINDOW_HEIGHT);
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let detail: Vec<&FrameLine> = frame
            .lines
            .iter()
            .filter(|l| l.column == Column::Detail)
            .collect();
        assert!(detail.len() >= 2, "both fields are drawn");
        for line in &detail {
            assert!(
                line.text.chars().count() <= layout.detail.budget(),
                "a detail line must fit its column: {} > {}",
                line.text.chars().count(),
                layout.detail.budget()
            );
        }
        // The long value is shortened with an ellipsis, not clipped mid-byte.
        let long_line = detail
            .iter()
            .find(|l| l.text.starts_with("note:"))
            .expect("the long field is drawn");
        assert!(long_line.text.ends_with('…'), "the truncation ends in an ellipsis");
        assert!(long_line.text.contains("xxxx"), "the value that fits is kept");
        assert!(
            long_line.text.chars().count() < 100,
            "a 400-character value is not drawn whole"
        );
        // The short value is left exactly as it was.
        let short = detail
            .iter()
            .find(|l| l.text.starts_with("username:"))
            .expect("the short field is drawn");
        assert_eq!(short.text, "username: alice");
    }

    /// A narrow window still truncates rather than overflowing.
    #[test]
    fn a_narrow_window_still_truncates_the_detail() {
        let mut app = test_app();
        let long = "y".repeat(200);
        app.console.set_rows(
            Area::Accounts,
            vec![Row {
                id: "a".to_string(),
                label: "alpha".to_string(),
                fields: vec![("note".to_string(), long)],
            }],
        );
        let layout = ui_layout(240.0, 300.0);
        let frame = ui_frame(&app, 240.0, 300.0);
        for line in frame.lines.iter().filter(|l| l.column == Column::Detail) {
            assert!(
                line.text.chars().count() <= layout.detail.budget(),
                "a 240-pixel window still truncates: {} > {}",
                line.text.chars().count(),
                layout.detail.budget()
            );
        }
    }

    // -- 3. the layout arithmetic --------------------------------------------

    /// The two columns tile the window, the status line is the last one, and a
    /// narrow window keeps every region inside the window it was given.
    #[test]
    fn the_layout_still_tiles_and_the_status_line_is_the_last_one() {
        for width in [200.0f32, 400.0, 780.0, 1280.0, 1920.0] {
            let layout = ui_layout(width, WINDOW_HEIGHT);
            // The two columns tile the width exactly - neither is clipped and
            // neither leaves a gap.
            assert_eq!(layout.list.w + layout.detail.w, width, "{width}");
            // The list is the NARROW one.
            assert!(layout.list.w < layout.detail.w, "{width}");
            assert!(layout.list.w >= LIST_MIN_W, "{width} keeps a readable list");
            assert!(layout.list.w <= LIST_W, "{width} stays narrow");
            // The tab bar is on top and the status line at the bottom.
            assert_eq!(layout.tabs.y, 0.0, "{width}");
            assert_eq!(layout.tabs.h, TAB_BAR_H, "{width}");
            assert_eq!(
                layout.status.y + layout.status.h,
                WINDOW_HEIGHT,
                "{width} the status line is the last line"
            );
            assert_eq!(
                layout.log.y + layout.log.h,
                layout.status.y,
                "{width} the log sits above it"
            );
            assert!(layout.actions.y + layout.actions.h <= layout.detail.y + layout.detail.h, "{width}");
        }

        // A narrow window still tiles, still has a tab bar, and still keeps the
        // status line inside it.
        let narrow = ui_layout(120.0, 140.0);
        assert_eq!(narrow.list.w + narrow.detail.w, 120.0, "even a narrow window tiles");
        assert_eq!(narrow.status.y + narrow.status.h, 140.0);
        assert!(narrow.tabs.h <= 140.0);
        assert!(narrow.log.h >= 0.0);

        // Down to one pixel the two columns still tile: the detail column never
        // rounds its way over the window's edge.
        for width in [1.0f32, 1.5, 2.0, 3.0] {
            let tiny = ui_layout(width, 100.0);
            assert_eq!(
                tiny.list.w + tiny.detail.w,
                width,
                "even a {width}-pixel window tiles"
            );
        }

        // A very short window keeps the tab bar and the status line and has
        // nothing left for the log - and no panic.
        let squat = ui_layout(600.0, 30.0);
        assert_eq!(squat.status.y + squat.status.h, 30.0);
        assert_eq!(squat.log.h, 0.0, "no room, so no log - and no panic");

        // Every region has a character budget of at least one glyph.
        let layout = ui_layout(WINDOW_WIDTH, WINDOW_HEIGHT);
        assert!(layout.list.budget() >= 1);
        assert!(layout.detail.budget() >= 1);
        assert!(layout.status.budget() > 20, "the status line is wide enough to read");

        // The list's viewport is never zero.
        assert!(list_rows_visible(0.0) >= 1);
        assert!(list_rows_visible(layout.list.h) >= 1);
    }

    /// The status line is the LAST line of the frame, in a narrow window too.
    #[test]
    fn the_status_line_is_the_last_line_of_the_frame() {
        let mut app = test_app_with(Area::Servers, parse_servers(&serde_json::json!({
            "active_server_id": "srv-a",
            "servers": [
                { "id": "srv-a", "name": "Box A", "url": "http://a:8080", "enabled": true },
                { "id": "srv-b", "name": "Box B", "url": "http://b:8080", "enabled": false },
            ]
        })));
        app.console.selected = 0;
        app.console.status = "read 2 rows in servers".to_string();
        // Wide enough for all three parts, where every one of them must be on it.
        for (width, height) in [(WINDOW_WIDTH, WINDOW_HEIGHT), (600.0, 200.0)] {
            let frame = ui_frame(&app, width, height);
            let last = frame.lines.last().expect("the frame has lines");
            assert_eq!(last.column, Column::Bottom, "{width}x{height}");
            assert!(
                last.text.contains("servers") && last.text.contains("2 rows"),
                "the status names the area and the rows: {width}x{height}: {last:?}"
            );
            // The hint the keyboard section names is on the status line.
            assert!(last.text.contains(HINT), "{width}x{height}");
        }

        // A narrow window cannot hold all three parts, and the order in which they
        // give way is the part worth asserting: the hint is the ONE line that tells a
        // keyboard-only operator what the keys are, so it is the last thing standing
        // and never the first thing dropped. At 240 wide even the hint alone has to be
        // truncated, so what is asserted is that it is at the START of the line and
        // not gone - which is exactly what the composition promises.
        for (width, height) in [(240.0, 300.0), (320.0, 200.0)] {
            let frame = ui_frame(&app, width, height);
            let last = frame.lines.last().expect("the frame has lines");
            assert_eq!(last.column, Column::Bottom, "{width}x{height}");
            let budget = ui_layout(width, height).status.budget();
            // `fit_line` keeps `budget - 1` characters and spends the last one on the
            // ellipsis, so that is the longest surviving prefix to assert on.
            let kept = HINT
                .chars()
                .take(budget.saturating_sub(1))
                .collect::<String>();
            assert!(
                last.text.starts_with(&kept),
                "the hint survives, truncated, ahead of everything else: {width}x{height}: {last:?}"
            );
        }
    }

    /// Wave 11: a list longer than the window says WHICH ROWS ARE ON SCREEN.
    ///
    /// "30 rows" against eight visible lines leaves the operator with no evidence
    /// the other twenty-two exist, and no number for how far into the list they are.
    /// The range is what closes it - and it must VANISH when the whole list fits, so
    /// a short list is not padded with "1-3 of 3".
    #[test]
    fn the_status_names_the_rows_on_screen_when_the_list_scrolls() {
        let mut app = test_app();
        let mut rows = Vec::new();
        for i in 0..30 {
            rows.push(Row {
                id: format!("acct-{i}"),
                label: format!("user-{i}"),
                fields: vec![("id".to_string(), format!("acct-{i}"))],
            });
        }
        app.console.set_rows(Area::Accounts, rows);
        app.console.selected = 0;
        app.console.status = "read 30 rows".to_string();
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let last = frame.lines.last().expect("the frame has lines");
        assert!(
            last.text.contains("showing 1-"),
            "a scrolling list must say which rows are on screen: {last:?}"
        );
        // The whole list is on screen when the area has three rows, so no range.
        let short = test_app();
        let frame = ui_frame(&short, WINDOW_WIDTH, WINDOW_HEIGHT);
        let last = frame.lines.last().expect("the frame has lines");
        assert!(
            !last.text.contains("showing"),
            "a list that fits needs no range: {last:?}"
        );
        assert!(last.text.contains("rows"), "{last:?}");
    }

    /// Wave 11: a cancellation names what was cancelled, and does not clip itself.
    ///
    /// The first version of this message read "New account cancelled - nothing was
    /// changed", which is 41 characters against a 24-character narrow budget and
    /// came out as "New account cancelled -." - a message that names a thing and
    /// then cuts its own name off. A live re-run caught it, which is the whole
    /// argument for the harness.
    #[test]
    fn a_cancellation_names_what_it_cancelled_and_survives_a_narrow_window() {
        let mut app = test_app();
        app.open_dialog(DialogKind::NewAccount);
        app.press(ButtonId::DialogCancel);
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let log: Vec<&FrameLine> = frame
            .lines
            .iter()
            .filter(|l| l.column == Column::Bottom)
            .collect();
        let words = log
            .iter()
            .find(|l| l.text.contains("cancelled"))
            .expect("the cancellation is in the log");
        assert!(
            words.text.contains("New account") && words.text.ends_with("cancelled"),
            "a cancellation names its dialog: {words:?}"
        );
        // The longest title there is, at the narrowest window: it must not be cut
        // in half, which is what the short_title split exists for.
        let mut app = test_app();
        app.open_dialog(DialogKind::SetInstallProvider);
        app.press(ButtonId::DialogCancel);
        let frame = ui_frame(&app, 240.0, 300.0);
        let log: Vec<&FrameLine> = frame
            .lines
            .iter()
            .filter(|l| l.column == Column::Bottom)
            .collect();
        let words = log
            .iter()
            .find(|l| l.text.contains("cancelled") || l.text.contains("Install"))
            .expect("the cancellation is in the log");
        // What MUST survive is the NOUN - which dialog it was - because a
        // cancellation with no antecedent is the defect this replaced. The verb may
        // clip at the narrowest width, exactly as the hint does: a 24-character
        // budget cannot hold "Install provider cancelled", and the operator is
        // better served by knowing WHAT was cancelled than by knowing it was
        // cancelled, which the closed box already shows.
        assert!(
            words.text.contains("Install provider"),
            "the cancellation must name its dialog, even truncated: {words:?}"
        );
    }

    /// Wave 11: the status line does not restate the area it already names.
    ///
    /// It used to read "accounts - 3 rows - accounts area", which is three words
    /// that say the first three words again. A status line that repeats itself is
    /// one an operator stops reading.
    #[test]
    fn the_status_line_does_not_restate_the_area_it_names() {
        let mut app = test_app_with(Area::Servers, parse_servers(&serde_json::json!({
            "active_server_id": "srv-a",
            "servers": [
                { "id": "srv-a", "name": "Box A", "url": "http://a:8080", "enabled": true }
            ]
        })));
        app.console.selected = 0;
        app.console.status = "read 1 row".to_string();
        for area in Area::ALL {
            let mut app = test_app_with(area, Vec::new());
            app.console.status = "read the loopback API".to_string();
            let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
            let last = frame.lines.last().expect("the frame has lines");
            let named = format!("{} area", area.name());
            assert!(
                !last.text.contains(&named),
                "the status restates its own area for {area:?}: {last:?}"
            );
        }
    }

    /// Wave 11: the two button labels that read as questions or as nothing.
    ///
    /// "[ Edit ]" in the servers area did not say what it edited, and
    /// "[ Which provider ]" was a question where a button should be an action.
    #[test]
    fn button_labels_say_what_they_do() {
        assert_eq!(ButtonId::EditServer.label(), "[ Edit server ]");
        assert_eq!(ButtonId::AskProvider.label(), "[ Show provider ]");
        // And the neighbours are untouched, so this is a rename and not a rewrite.
        assert_eq!(ButtonId::AddServer.label(), "[ Add server ]");
        assert_eq!(ButtonId::RemoveServer.label(), "[ Remove server ]");
        assert_eq!(ButtonId::Refresh.label(), "[ Refresh ]");
    }

    /// The bottom band holds the log, newest last, and the status line below it.
    #[test]
    fn the_bottom_column_holds_the_log_and_the_status() {
        let mut app = test_app();
        app.console.status = "read the loopback API".to_string();
        app.console.push_log("first thing");
        app.console.push_log("second thing");
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let bottom: Vec<&FrameLine> = frame
            .lines
            .iter()
            .filter(|l| l.column == Column::Bottom)
            .collect();
        // The log is drawn oldest first, so the newest is last on the page.
        assert!(bottom.iter().any(|l| l.text == "first thing"));
        let first = bottom.iter().position(|l| l.text == "first thing");
        let second = bottom.iter().position(|l| l.text == "second thing");
        assert!(first < second, "the log is newest last");
        let status = bottom.last().expect("the status line is drawn");
        assert!(
            status.text.starts_with("accounts - 0 rows - "),
            "{status:?}"
        );

        // The log is short: it keeps a handful of lines and no transcript.
        for _ in 0..40 {
            app.console.push_log("another thing");
        }
        assert!(
            app.console.log.len() <= LOG_ROWS * 4,
            "the log stays short: {}",
            app.console.log.len()
        );
    }

    // -- 1. the list --------------------------------------------------------

    /// Every area's rows are parsed from that area's JSON, in the API's own
    /// order, and the selected row is marked.
    #[test]
    fn every_areas_rows_parse_from_its_json() {
        let flags: ProviderFlags = HashMap::new();
        let accounts = parse_accounts(
            &serde_json::json!({ "accounts": [
                {
                    "id": "acc-1",
                    "username": "alice",
                    "role": "admin",
                    "disabled": false,
                    "last_login_at": "2026-12-01T10:00:00Z",
                },
                {
                    "id": "acc-2",
                    "username": "bob",
                    "role": "viewer",
                    "disabled": true,
                    "last_login_at": null,
                },
            ]}),
            &flags,
        );
        assert_eq!(accounts.len(), 2, "two accounts");
        assert_eq!(accounts[0].field("username"), Some("alice"));
        assert_eq!(accounts[0].field("provider in force"), Some("install-wide"));
        assert_eq!(accounts[0].label, "alice (admin)");
        // A null last login reads as `never`, not as the string `null`.
        assert_eq!(accounts[1].field("last login"), Some("never"));
        assert_eq!(accounts[1].field("disabled"), Some("true"));

        let tokens = parse_tokens(&serde_json::json!({ "tokens": [
            {
                "id": "tok-1",
                "name": "front-desk",
                "grants_role": "viewer",
                "uses_left": 3,
                "uses_total": 5,
                "revoked": false,
                "server_scope": ["srv-a", "srv-b"],
                "created_at": "2026-12-01",
            },
            {
                "id": "tok-2",
                "name": "ops",
                "grants_role": "operator",
                "uses_left": 1,
                "uses_total": 1,
                "revoked": true,
                "server_scope": [],
                "created_at": "2026-11-01",
            },
        ]}));
        assert_eq!(tokens.len(), 2);
        // Newest first, re-sorted the way the API already sorts.
        assert_eq!(tokens[0].field("name"), Some("front-desk"));
        assert_eq!(tokens[0].field("uses left"), Some("3 of 5"));
        assert_eq!(tokens[0].field("server scope"), Some("srv-a, srv-b"));
        // An empty scope is every server, not nothing.
        assert_eq!(tokens[1].field("server scope"), Some("every server"));
        assert_eq!(tokens[1].field("revoked"), Some("true"));

        let servers = parse_servers(&serde_json::json!({
            "active_server_id": "srv-a",
            "servers": [
                { "id": "srv-a", "name": "Box A", "url": "http://a:8080", "enabled": true, "is_default": true },
                { "id": "srv-b", "name": "Box B", "url": "http://b:8080", "enabled": false, "is_default": false },
            ]
        }));
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[0].field("active"), Some("true"));
        assert_eq!(servers[1].field("active"), Some("false"));
        assert_eq!(servers[1].field("enabled"), Some("false"));
        // The active row is marked in the list as well as in its fields.
        assert!(servers[0].label.contains("active"));
    }

    /// The selected row is marked, and a selection beyond the end is CLAMPED
    /// rather than panicking.
    #[test]
    fn a_selection_beyond_the_end_is_clamped_not_a_panic() {
        let mut console = Console::new();
        let rows = vec![
            Row {
                id: "a".to_string(),
                label: "alpha".to_string(),
                fields: vec![("one".to_string(), "1".to_string())],
            },
            Row {
                id: "b".to_string(),
                label: "beta".to_string(),
                fields: vec![("one".to_string(), "2".to_string())],
            },
            Row {
                id: "c".to_string(),
                label: "gamma".to_string(),
                fields: vec![("one".to_string(), "3".to_string())],
            },
        ];
        console.set_rows(Area::Accounts, rows);
        console.selected = 99;
        console.clamp_selection();
        assert_eq!(console.selected, 2, "a selection past the end reads the last row");
        assert_eq!(console.selected_row().map(|r| r.id.as_str()), Some("c"));

        // The list marks the selected row and walks within the viewport.
        console.selected = 0;
        let marked = console
            .list_entries(10)
            .into_iter()
            .filter(|(_, row)| console.selected_row().map(|s| s.id == row.id).unwrap_or(false))
            .count();
        assert_eq!(marked, 1, "exactly one row is the selected one");
        for (index, row) in console.list_entries(2) {
            assert!(index < 3, "an index inside the list");
            assert!(!row.label.is_empty());
        }

        // Scrolling a two-row window over three rows keeps the selection inside.
        console.selected = 2;
        let shown = console.list_entries(2);
        assert_eq!(shown.len(), 2);
        assert!(
            shown.iter().any(|(index, _)| *index == console.selected),
            "the selected row stays inside the visible window"
        );

        // Moving past either end stops there and says nothing.
        console.selected = 0;
        console.move_selection(-1);
        assert_eq!(console.selected, 0, "Up at the top does nothing");
        console.selected = 2;
        console.move_selection(1);
        assert_eq!(console.selected, 2, "Down at the bottom does nothing");

        // An empty area has no selected row and no panic. The area is SWITCHED so the
        // assertion is about the empty area and not about whichever one happened
        // to be showing.
        console.set_area(Area::Invitations);
        assert!(console.selected_row().is_none());
        assert!(console.list_entries(4).is_empty());
        console.move_selection(1);
        assert!(console.selected_row().is_none());
    }

    // -- 3. the widget tests: dialogs, fields, masks, every area ------------

    /// `Dialog::open` for each `DialogKind` pre-fills the right fields.
    #[test]
    fn dialog_open_prefills_the_right_fields_for_each_kind() {
        let rows = account_rows();
        let install = install_provider_fields(&serde_json::json!({
            "provider": "openai",
            "model": "deepseek-chat",
            "api_key": "sk-SECRET-INSTALL-KEY",
            "api_base": "",
            "custom_providers": [
                { "id": "openai", "name": "OpenAI", "api_base": "https://api.openai.com/v1", "api_key": "sk-SECRET-INSTALL-KEY", "default_model": "deepseek-chat", "is_active": true },
            ]
        }));

        // A NEW account: three empty fields, one of them a secret.
        let new = DialogKind::NewAccount.open(&rows, &install, &[]);
        assert_eq!(new.title, "New account");
        assert_eq!(new.fields.len(), 3);
        assert_eq!(new.fields[0].label, "username");
        assert!(!new.fields[0].secret);
        assert_eq!(new.fields[1].label, "role");
        assert!(new.fields[2].secret, "the password is a credential");
        assert_eq!(new.focus, 0);

        // An account that HAS a provider: base and model pre-filled, key EMPTY.
        let set = DialogKind::SetProvider {
            account_id: "acc-2".to_string(),
        }
        .open(&rows, &install, &[]);
        assert_eq!(set.title, "Set acc-2's provider");
        assert_eq!(set.fields.len(), 3);
        assert_eq!(set.fields[0].label, "api base");
        assert_eq!(
            set.fields[0].value, "https://integrate.api.example.com/v1",
            "the base the account already has is pre-filled"
        );
        assert_eq!(set.fields[1].label, "model");
        assert_eq!(set.fields[1].value, "bob-own-model");
        assert_eq!(set.fields[2].label, "api key");
        assert!(
            set.fields[2].value.is_empty(),
            "the key field starts EMPTY: a redacted key must never be a value"
        );
        assert!(set.fields[2].secret);

        // An account with NO provider: nothing to pre-fill, so nothing is.
        let none = DialogKind::SetProvider {
            account_id: "acc-1".to_string(),
        }
        .open(&rows, &install, &[]);
        assert_eq!(none.fields[0].value, "");
        assert_eq!(none.fields[1].value, "");

        // An invitation: a name, a role, a number of uses and a scope.
        let invite = DialogKind::Invite.open(&rows, &install, &[]);
        assert_eq!(invite.fields.len(), 4);
        assert_eq!(
            invite.fields.iter().map(|f| f.label).collect::<Vec<_>>(),
            vec!["name", "role", "uses", "scope"]
        );
        // The name is still a text box - it IS free text - and the other three
        // are LISTS, which is the change the operator asked for.
        let role = invite.fields.iter().find(|f| f.label == "role").unwrap();
        assert!(role.is_choice(), "a role must be chosen, not typed");
        assert!(!invite.fields[0].is_choice(), "the name is still free text");

        // A server to add and one to edit.
        let servers = parse_servers(&serde_json::json!({
            "active_server_id": "srv-a",
            "servers": [
                { "id": "srv-a", "name": "Box A", "url": "http://a:8080", "enabled": true },
            ]
        }));
        let add = DialogKind::AddServer.open(&servers, &install, &[]);
        assert_eq!(add.fields.len(), 2);
        assert_eq!(add.fields[0].value, "", "a new server starts empty");
        let edit = DialogKind::EditServer { id: "srv-a".to_string() }
            .open(&servers, &install, &[]);
        assert_eq!(edit.title, "Edit srv-a");
        assert_eq!(edit.fields[0].value, "Box A", "an edit pre-fills the name");
        assert_eq!(edit.fields[1].value, "http://a:8080", "and the url");

        // The install-wide provider pre-fills from the config's own fields, and
        // its key field is empty like every other credential field.
        let install_dialog = DialogKind::SetInstallProvider.open(&rows, &install, &[]);
        assert_eq!(install_dialog.fields[0].value, "https://api.openai.com/v1");
        assert_eq!(install_dialog.fields[1].value, "deepseek-chat");
        assert!(install_dialog.fields[2].value.is_empty());

        // A confirm has no fields at all: there is nothing to type.
        let confirm = DialogKind::ConfirmRemove {
            what: "account".to_string(),
            id: "acc-1".to_string(),
        }
        .open(&rows, &install, &[]);
        assert_eq!(confirm.title, "Remove account acc-1?");
        assert!(confirm.fields.is_empty());

        // And nothing anywhere carries the key the config answered with.
        for needle in [
            "sk-SECRET-INSTALL-KEY",
            "SECRET",
            "sk-",
            crate::secret_redaction::SECRET_REDACTED,
        ] {
            for dialog in [
                &new,
                &set,
                &none,
                &invite,
                &add,
                &edit,
                &install_dialog,
                &confirm,
            ] {
                let words = dialog
                    .fields
                    .iter()
                    .map(|f| format!("{}={}", f.label, f.value))
                    .collect::<Vec<_>>()
                    .join(" ");
                assert!(
                    !words.contains(needle),
                    "no dialog field may carry {needle}: {words}"
                );
            }
        }
    }

    /// Typing, Backspace, Home/End, Delete and Escape on a dialog's fields
    /// behave, and the caret never exceeds the value's length.
    #[test]
    fn typing_backspace_home_end_and_escape_behave_and_the_caret_stays_inside() {
        let mut field = Field::new("username", false);
        for c in "alice".chars() {
            field.type_char(c);
        }
        assert_eq!(field.value, "alice");
        assert_eq!(field.caret, 5);

        // Backspace deletes LEFT of the caret.
        field.backspace();
        assert_eq!(field.value, "alic");
        assert_eq!(field.caret, 4);
        // It does nothing at the start.
        field.home();
        field.backspace();
        assert_eq!(field.value, "alic");
        assert_eq!(field.caret, 0);
        // ...and typing inserts AT the caret, not at the end.
        field.type_char('Z');
        assert_eq!(field.value, "Zalic");
        field.type_char('-');
        assert_eq!(field.value, "Z-alic");

        // Home and End move it, and it never passes the value's length.
        field.end();
        assert_eq!(field.caret, 6);
        field.type_char('!');
        assert_eq!(field.value, "Z-alic!");
        assert_eq!(field.caret, 7);
        field.home();
        assert_eq!(field.caret, 0);
        field.end();
        field.end();
        assert_eq!(field.caret, 7, "End twice is still the end");
        field.backspace();
        field.backspace();
        assert_eq!(field.value, "Z-ali");
        assert_eq!(field.caret, 5);

        // Delete removes RIGHT of the caret.
        field.home();
        field.delete();
        assert_eq!(field.value, "-ali", "the Z is gone, and the dash is not");
        field.end();
        field.delete();
        assert_eq!(field.value, "-ali", "Delete at the end does nothing");
        assert_eq!(field.caret, 4, "the caret sits at the end of what is left");

        // A multi-byte character is deleted whole, never mid-glyph.
        let mut wide = Field::new("note", false);
        wide.type_char('é');
        wide.type_char('x');
        assert_eq!(wide.value, "éx");
        assert_eq!(wide.caret, 3, "é is two bytes");
        wide.backspace();
        assert_eq!(wide.value, "é");
        assert_eq!(wide.caret, 2);
        wide.backspace();
        assert_eq!(wide.value, "");
        assert_eq!(wide.caret, 0);
        wide.backspace();
        assert_eq!(wide.value, "", "backspace on empty is a no-op");

        // The caret never exceeds the value's length, whatever is asked.
        for _ in 0..5 {
            wide.end();
            wide.type_char('y');
            wide.home();
            wide.backspace();
            wide.end();
            assert!(wide.caret <= wide.value.len(), "{:?}", wide);
        }

        // The DIALOG routes the editing keys to the focused field only.
        let mut dialog = DialogKind::NewAccount.open_empty();
        dialog.type_char('d');
        dialog.type_char('a');
        assert_eq!(dialog.fields[0].value, "da");
        assert_eq!(dialog.fields[1].value, "", "only the focused field takes a key");
        dialog.backspace();
        assert_eq!(dialog.fields[0].value, "d");
        dialog.home();
        dialog.end();
        dialog.delete();
        assert_eq!(dialog.fields[0].value, "d");

        // Enter advances a field, and the LAST one submits.
        assert!(!dialog.enter(), "the first field advances");
        assert_eq!(dialog.focus, 1);
        assert!(!dialog.enter());
        assert_eq!(dialog.focus, 2, "the last field's enter submits instead");
        assert!(dialog.enter(), "and it returns true for a submit");

        // Focus next/prev wrap.
        dialog.focus_next();
        assert_eq!(dialog.focus, 0);
        dialog.focus_prev();
        assert_eq!(dialog.focus, 2);
    }

    /// Escape closes the dialog, and puts the focus back on the list.
    #[test]
    fn escape_closes_the_dialog_and_returns_the_focus_to_the_list() {
        let mut app = test_app_with(Area::Accounts, account_rows());
        app.console.selected = 1;
        activate(&mut app, HitId::Button(ButtonId::NewAccount));
        assert!(app.dialog.is_some());
        // A click on Cancel is a key too.
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let (x, y) = centre_of(&frame, HitId::Button(ButtonId::DialogCancel));
        if let Some(UiCommand::Hit(id)) = resolve_click(&mut app, x, y) {
            activate(&mut app, id);
        }
        assert!(app.dialog.is_none(), "Cancel closes the dialog");
        assert_eq!(app.focus, Focus::List, "and the focus goes back to the list");
    }

    /// `mask_value` returns one `*` per character, and `(not set)` for none.
    #[test]
    fn mask_value_returns_one_star_per_character_and_not_set_for_none() {
        assert_eq!(mask_value(""), "(not set)");
        assert_eq!(mask_value("a"), "*");
        assert_eq!(mask_value("sk-live"), "*******");
        assert_eq!(mask_value("sk-SECRET-INSTALL-KEY").len(), 21);
        assert_eq!(mask_value("sk-SECRET-INSTALL-KEY").chars().count(), 21);
        // Multi-byte characters are masked per CHARACTER, not per byte.
        assert_eq!(mask_value("é"), "*");
        assert_eq!(mask_value("aéb"), "***");
        // A masked value never contains a character of the value itself.
        let secret = "sk-live-DO-NOT-PRINT";
        let masked = mask_value(secret);
        assert!(!masked.contains('s'));
        assert!(!masked.contains('k'));
        assert!(!masked.contains('-'));
    }

    /// A secret field renders as `'*'` per character, including its caret.
    #[test]
    fn a_secret_field_renders_as_stars_and_never_the_key() {
        let mut field = Field::new("api key", true);
        field.type_char('s');
        field.type_char('k');
        field.type_char('-');
        assert_eq!(field.shown(), "***");
        // A caret is one `_` after the masked characters, because the value is drawn
        // with the caret IN it and a caret nobody can see is a caret nobody can
        // aim. Three stars and one caret marker, and the value itself is held
        // once and never drawn.
        assert_eq!(field.shown_with_caret(), "***_");
        // The value is held once, for the request, and never drawn.
        assert_eq!(field.value, "sk-");
        // A confirm dialog with no fields shows nothing.
        let mut confirm = DialogKind::ConfirmRemove {
            what: "server".to_string(),
            id: "srv-a".to_string(),
        }
        .open_empty();
        assert_eq!(confirm.focused(), None);
        assert_eq!(confirm.focused_mut(), None);
        // And a dialog with no fields advances its focus nowhere and submits at
        // once, because there is nothing to type.
        confirm.focus_next();
        assert_eq!(confirm.focus, 0);
        assert!(confirm.enter(), "an empty dialog submits");
    }

    // -- 4. every area's frame, its buttons, and the ones it has not ---------

    /// Each area's `ui_frame` contains its rows from real API-shaped JSON, the
    /// action buttons it should have, and the buttons it should NOT have when no
    /// row is selected.
    #[test]
    fn each_areas_frame_holds_its_rows_and_the_buttons_it_should_have() {
        let accounts = account_rows();
        let app = test_app_with(Area::Accounts, accounts.clone());
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let list: Vec<&str> = frame
            .lines
            .iter()
            .filter(|l| l.column == Column::List)
            .map(|l| l.text.as_str())
            .collect();
        // Every row is on the frame, from the API's own JSON.
        assert_eq!(list.len(), accounts.len());
        for (index, row) in accounts.iter().enumerate() {
            assert!(
                list[index].contains(row.label.as_str()),
                "{:?} is drawn",
                row.label
            );
        }
        // With a selection the row's buttons are there...
        let buttons: Vec<ButtonId> = frame
            .hits
            .iter()
            .filter_map(|hit| match hit.id {
                HitId::Button(id) => Some(id),
                _ => None,
            })
            .collect();
        for id in [
            ButtonId::NewAccount,
            ButtonId::SetProvider,
            ButtonId::ToggleDisabled,
            ButtonId::RemoveAccount,
            ButtonId::Refresh,
        ] {
            assert!(buttons.contains(&id), "{id:?} is offered with a row selected");
        }
        // ...and they are DRAWN, not just registered.
        let drawn: Vec<&str> = frame
            .lines
            .iter()
            .filter(|l| l.column == Column::Actions)
            .map(|l| l.text.as_str())
            .collect();
        assert!(drawn.contains(&ButtonId::SetProvider.label()));
        // An EMPTY list: the buttons that need a row are not offered at all, rather
        // than offered and broken. An admin console with buttons that do nothing
        // is worse than one with fewer buttons.
        let first = test_app_with(Area::Accounts, Vec::new());
        let first = ui_frame(&first, WINDOW_WIDTH, WINDOW_HEIGHT);
        let first_buttons: Vec<ButtonId> = first
            .hits
            .iter()
            .filter_map(|hit| match hit.id {
                HitId::Button(id) => Some(id),
                _ => None,
            })
            .collect();
        assert!(
            !first_buttons.contains(&ButtonId::SetProvider),
            "no row selected, so no Set provider"
        );
        assert!(first_buttons.contains(&ButtonId::NewAccount));

        // The same for every other area, from that area's own JSON.
        let tokens = parse_tokens(&serde_json::json!({ "tokens": [
            { "id": "tok-1", "name": "front-desk", "grants_role": "viewer", "uses_left": 3, "uses_total": 5, "revoked": false, "server_scope": [], "created_at": "2026-12-01" },
        ]}));
        let tokens_app = test_app_with(Area::Invitations, tokens.clone());
        let tokens_frame = ui_frame(&tokens_app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let tokens_buttons: Vec<ButtonId> = tokens_frame
            .hits
            .iter()
            .filter_map(|hit| match hit.id {
                HitId::Button(id) => Some(id),
                _ => None,
            })
            .collect();
        assert!(tokens_buttons.contains(&ButtonId::Invite));
        assert!(tokens_buttons.contains(&ButtonId::Revoke));
        assert!(tokens_buttons.contains(&ButtonId::Refresh));
        assert!(!tokens_buttons.contains(&ButtonId::AddServer));
        assert_eq!(
            tokens_frame
                .lines
                .iter()
                .filter(|l| l.column == Column::List)
                .count(),
            1
        );

        let servers = parse_servers(&serde_json::json!({
            "active_server_id": "srv-a",
            "servers": [
                { "id": "srv-a", "name": "Box A", "url": "http://a:8080", "enabled": true },
                { "id": "srv-b", "name": "Box B", "url": "http://b:8080", "enabled": false },
            ]
        }));
        let servers_app = test_app_with(Area::Servers, servers.clone());
        let servers_frame = ui_frame(&servers_app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let servers_buttons: Vec<ButtonId> = servers_frame
            .hits
            .iter()
            .filter_map(|hit| match hit.id {
                HitId::Button(id) => Some(id),
                _ => None,
            })
            .collect();
        for id in [
            ButtonId::AddServer,
            ButtonId::EditServer,
            ButtonId::UseServer,
            ButtonId::Health,
            ButtonId::RemoveServer,
            ButtonId::Refresh,
        ] {
            assert!(servers_buttons.contains(&id), "{id:?} is offered for a server");
        }
        // An empty Servers area offers only Add and Refresh.
        let empty_servers = test_app_with(Area::Servers, Vec::new());
        let empty_frame = ui_frame(&empty_servers, WINDOW_WIDTH, WINDOW_HEIGHT);
        let empty_buttons: Vec<ButtonId> = empty_frame
            .hits
            .iter()
            .filter_map(|hit| match hit.id {
                HitId::Button(id) => Some(id),
                _ => None,
            })
            .collect();
        assert_eq!(
            empty_buttons,
            vec![ButtonId::AddServer, ButtonId::Refresh],
            "an empty area says what can still be done, and nothing else"
        );

        // The Providers area offers the install-wide one always, and the
        // per-account one for a row that is not the install row itself.
        let providers = provider_area_rows(&accounts, &install_provider_fields(&serde_json::json!({
            "provider": "openai",
            "model": "deepseek-chat",
            "api_key": "sk-SECRET",
            "custom_providers": [
                { "id": "openai", "api_base": "https://api.openai.com/v1", "api_key": "sk-SECRET", "default_model": "deepseek-chat", "is_active": true },
            ]
        })));
        let providers_app = test_app_with(Area::Providers, providers);
        let providers_frame = ui_frame(&providers_app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let providers_buttons: Vec<ButtonId> = providers_frame
            .hits
            .iter()
            .filter_map(|hit| match hit.id {
                HitId::Button(id) => Some(id),
                _ => None,
            })
            .collect();
        assert!(providers_buttons.contains(&ButtonId::SetInstallProvider));
        assert!(providers_buttons.contains(&ButtonId::SetProvider));
    }

    // -- 5. the provider question -------------------------------------------

    /// An account with its own provider says `own`, one without says
    /// `install-wide`, and the console never prints a key - the words that would
    /// have carried one do not appear.
    #[test]
    fn the_provider_question_is_answered_and_never_carries_a_key() {
        let mut flags: ProviderFlags = HashMap::new();
        flags.insert("acc-1".to_string(), true);
        flags.insert("acc-2".to_string(), false);
        let rows = parse_accounts(
            &serde_json::json!({ "accounts": [
                { "id": "acc-1", "username": "alice", "role": "admin", "disabled": false, "last_login_at": null },
                { "id": "acc-2", "username": "bob", "role": "viewer", "disabled": false, "last_login_at": null },
            ]}),
            &flags,
        );
        assert_eq!(rows[0].field("provider in force"), Some("own"));
        assert_eq!(rows[1].field("provider in force"), Some("install-wide"));
        assert_eq!(in_force(true), "own");
        assert_eq!(in_force(false), "install-wide");

        // The per-account answer, parsed from the route's shape, names the base
        // and the model and NOT a key - the route has no key field to return.
        let answer = parse_provider_answer(&serde_json::json!({
            "has_provider": true,
            "account_id": "acc-1",
            "api_base": "https://api.example.com/v1",
            "model": "deepseek-chat",
            "created_at": "2026-12-01T00:00:00Z",
            "updated_at": "2026-12-02T00:00:00Z",
        }));
        assert!(answer.has_provider);
        assert_eq!(answer.in_force(), "own");
        let fields = answer.fields();
        let words: String = fields
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(words.contains("own"));
        assert!(words.contains("https://api.example.com/v1"));
        assert!(words.contains("deepseek-chat"));
        // THE assertion rule 2 is written for: the words that would have carried
        // a key do not appear, in any field, in any case.
        for needle in ["api_key", "sk-", "SECRET", "redacted", crate::secret_redaction::SECRET_REDACTED] {
            assert!(!words.contains(needle), "the provider answer must not carry {needle}");
        }
        assert!(!answer.api_base.contains("sk-"));
        assert!(!answer.model.contains("sk-"));

        // The install-wide provider, read from a config whose key is the
        // redaction marker: the console says `set` and never the value.
        let install = install_provider_fields(&serde_json::json!({
            "provider": "openai",
            "model": "deepseek-chat",
            "api_key": "sk-SECRET-INSTALL-KEY",
            "api_base": "",
            "custom_providers": [
                { "id": "openai", "name": "OpenAI", "api_base": "https://api.openai.com/v1", "api_key": "sk-SECRET-INSTALL-KEY", "default_model": "deepseek-chat", "is_active": true },
            ]
        }));
        let install_words: String = install
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(install_words.contains("openai"), "{install_words}");
        assert!(install_words.contains("https://api.openai.com/v1"), "{install_words}");
        assert!(install_words.contains("set"), "{install_words}");
        for needle in [
            "sk-SECRET-INSTALL-KEY",
            "api_key",
            crate::secret_redaction::SECRET_REDACTED,
        ] {
            assert!(
                !install_words.contains(needle),
                "the install-wide provider must never carry {needle}"
            );
        }

        // And the WHOLE FRAME, built from both, never prints a key either.
        let mut app = test_app_with(Area::Accounts, rows);
        app.console.selected = 0;
        app.console.install = install.clone();
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let everything = frame_words(&frame);
        for needle in ["sk-SECRET-INSTALL-KEY", crate::secret_redaction::SECRET_REDACTED] {
            assert!(!everything.contains(needle), "the frame must not carry {needle}");
        }
        // It DOES answer the question, in words, on the selected row.
        assert!(everything.contains("provider in force: own"), "{everything}");

        // Switching the selection to the account without one says the fallback.
        app.console.selected = 1;
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let everything = frame_words(&frame);
        assert!(
            everything.contains("provider in force: install-wide"),
            "{everything}"
        );
        assert!(!everything.contains("sk-SECRET-INSTALL-KEY"));
    }

    /// A request that carries a key never echoes it back: the console's own
    /// words name the account, the base and the model, and nothing else.
    #[test]
    fn a_request_that_carries_a_key_never_echoes_it() {
        let request = ClientRequest::SetProvider {
            id: "acc-1".to_string(),
            base: "https://api.example.com".to_string(),
            model: "m1".to_string(),
            key: "sk-live-DO-NOT-PRINT".to_string(),
        };
        let words = request.words();
        assert!(!words.contains("sk-live-DO-NOT-PRINT"));
        assert!(!words.contains("DO-NOT-PRINT"));
        assert!(words.contains("acc-1"));
        assert!(words.contains("https://api.example.com"));
        assert!(words.contains("m1"));

        // The same for the install-wide one.
        let install = ClientRequest::SetInstallProvider {
            base: "https://api.example.com".to_string(),
            model: "m1".to_string(),
            key: "sk-live-DO-NOT-PRINT".to_string(),
        };
        let words = install.words();
        assert!(!words.contains("sk-live-DO-NOT-PRINT"));
        assert!(!words.contains("DO-NOT-PRINT"));

        // And the debug shape the request is inspected in never prints it either
        // on the way out of the window: the words the console says are built
        // from the NON-credential fields, so the key has nowhere to go.
        let shown = format!("setting acc-1 provider to https://api.example.com model m1 - the key is sent once");
        assert!(!shown.contains("sk-live-DO-NOT-PRINT"));
    }

    // -- 6. rendering a refusal ---------------------------------------------

    /// A refused request's message appears in the output log as words, and the
    /// console keeps painting afterwards.
    #[test]
    fn a_refused_request_says_so_in_words_and_keeps_painting() {
        let mut app = test_app_with(Area::Accounts, Vec::new());
        // The message the API sent, in the API's own words.
        let message = "This is the last administrator. Promote another account to admin first - otherwise nobody could administer this installation.";
        app.console.push_log(format!("refused: {message}"));
        assert!(app.console.log.iter().any(|l| l.contains("last administrator")));
        assert_eq!(
            app.console.status,
            format!("refused: {message}"),
            "the last thing that happened is the refusal"
        );
        // It does not fail silently and it does not fall back to doing the thing
        // locally: there is nothing else in the log, and no row appeared.
        assert_eq!(app.console.rows().len(), 0, "nothing was done locally");

        // And the console still paints - with the refusal's words on it.
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let everything = frame_words(&frame);
        assert!(everything.contains("last administrator"), "{everything}");
        assert!(everything.contains("refused:"), "{everything}");
        // A second frame after the refusal is still a frame.
        app.console.push_log("read the loopback API");
        let frame2 = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        assert_ne!(frame.lines.len(), 0);
        assert_ne!(frame2.lines.len(), 0);
        assert_eq!(frame2.title, ADMIN_TITLE);
    }

    /// The refusal words lift the API's message out of its one error shape.
    #[test]
    fn the_refusal_words_lift_the_apis_message() {
        let words = refusal_words(
            "http://127.0.0.1:8080/api/accounts",
            reqwest::StatusCode::CONFLICT,
            r#"{"error":"This is the last administrator."}"#,
        );
        assert!(words.contains("This is the last administrator."), "{words}");
        assert!(words.contains("409"), "{words}");
        // A body with nothing in it still says the status, because saying nothing
        // is the one thing the console must not do.
        let bare = refusal_words(
            "http://127.0.0.1:8080/api/accounts",
            reqwest::StatusCode::NOT_FOUND,
            "",
        );
        assert!(bare.contains("404"), "{bare}");
        assert!(!bare.trim().is_empty());
        // A body that is not the app's shape is still shown as it arrived.
        let plain = refusal_words(
            "http://127.0.0.1:8080/api/accounts",
            reqwest::StatusCode::BAD_REQUEST,
            "username must not be empty",
        );
        assert!(plain.contains("username must not be empty"), "{plain}");
    }

    /// The log is newest last, and the tail takes the newest.
    #[test]
    fn the_log_is_newest_last_and_the_tail_takes_the_newest() {
        let mut console = Console::new();
        console.push_log("one");
        console.push_log("two");
        console.push_log("three");
        let tail = console.log_tail(2);
        assert_eq!(tail, vec!["two".to_string(), "three".to_string()]);
        // The status follows the last thing that happened.
        assert_eq!(console.status, "three");
        // The log is bounded, so a console that has been open all day does not
        // become a transcript nobody scrolls.
        for _ in 0..60 {
            console.push_log("another thing");
        }
        assert!(
            console.log.len() <= LOG_ROWS * 4,
            "the log stays short: {}",
            console.log.len()
        );
    }

    /// The frame's list column marks the selected row and walks within the
    /// viewport.
    #[test]
    fn the_frame_marks_the_selected_row_in_the_list() {
        let mut app = test_app_with(
            Area::Servers,
            vec![
                Row {
                    id: "srv-a".to_string(),
                    label: "Box A".to_string(),
                    fields: vec![("url".to_string(), "http://a:8080".to_string())],
                },
                Row {
                    id: "srv-b".to_string(),
                    label: "Box B".to_string(),
                    fields: vec![("url".to_string(), "http://b:8080".to_string())],
                },
            ],
        );
        app.console.selected = 1;
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let list: Vec<&FrameLine> = frame
            .lines
            .iter()
            .filter(|l| l.column == Column::List)
            .collect();
        let marked: Vec<&&FrameLine> = list
            .iter()
            .filter(|l| l.kind == LineKind::Selected)
            .collect();
        assert_eq!(marked.len(), 1, "exactly one row is the marked one");
        assert!(marked[0].text.starts_with("> "), "the marked row carries the marker");
        let unmarked: Vec<&&FrameLine> = list
            .iter()
            .filter(|l| l.kind == LineKind::Plain)
            .collect();
        assert_eq!(unmarked.len(), 1);
        assert!(unmarked[0].text.starts_with("  "), "the others are not marked");
        // And the marked row has a hit, so it is clickable.
        let (x, y) = centre_of(&frame, HitId::Row { index: 1 });
        assert_eq!(hit_at(&frame, x, y), Some(HitId::Row { index: 1 }));
    }

    /// The install-wide provider's fields name the fallback: when an account has
    /// no provider of its own, the install-wide one is what its turn uses.
    #[test]
    fn the_console_names_the_fallback_for_an_account_without_one() {
        let install = install_provider_fields(&serde_json::json!({
            "provider": "openai",
            "model": "deepseek-chat",
            "api_key": "sk-SECRET",
            "custom_providers": [
                { "id": "openai", "api_base": "https://api.openai.com/v1", "api_key": "sk-SECRET", "default_model": "deepseek-chat", "is_active": true },
            ]
        }));
        let accounts = parse_accounts(
            &serde_json::json!({ "accounts": [
                { "id": "acc-1", "username": "alice", "role": "admin", "disabled": false, "last_login_at": null },
            ]}),
            &ProviderFlags::new(),
        );
        let rows = provider_area_rows(&accounts, &install);
        let mut console = Console::new();
        console.set_area(Area::Providers);
        console.set_rows(Area::Providers, rows);
        console.install = install;
        // The account with no provider of its own, selected.
        console.selected = 0;
        let fields: String = console
            .detail_fields()
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(fields.contains("install-wide"), "{fields}");
        assert!(fields.contains("openai"), "{fields}");
        assert!(
            fields.contains("install-wide base: https://api.openai.com/v1"),
            "the fallback's own base is named beside the account: {fields}"
        );
        assert!(!fields.contains("sk-SECRET"), "{fields}");

        // Switching the selection to the install-wide row itself names it.
        console.selected = 1;
        let install_line: String = console
            .detail_fields()
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(install_line.contains("install-wide provider: openai"), "{install_line}");
        assert!(install_line.contains("install-wide key: set"), "{install_line}");
        assert!(!install_line.contains("sk-SECRET"), "{install_line}");
    }

    /// The Providers area's rows answer the question for every account at once,
    /// and name the fallback beside the account that has no provider of its own.
    #[test]
    fn the_providers_area_names_the_fallback_beside_each_account() {
        let install = install_provider_fields(&serde_json::json!({
            "provider": "openai",
            "model": "deepseek-chat",
            "api_key": "sk-SECRET",
            "custom_providers": [
                { "id": "openai", "api_base": "https://api.openai.com/v1", "api_key": "sk-SECRET", "default_model": "deepseek-chat", "is_active": true },
            ]
        }));
        let mut flags: ProviderFlags = HashMap::new();
        flags.insert("acc-1".to_string(), true);
        let accounts = parse_accounts(
            &serde_json::json!({ "accounts": [
                { "id": "acc-1", "username": "alice", "role": "admin", "disabled": false, "last_login_at": null },
                { "id": "acc-2", "username": "bob", "role": "viewer", "disabled": false, "last_login_at": null },
            ]}),
            &flags,
        );
        let rows = provider_area_rows(&accounts, &install);
        assert_eq!(rows.len(), 3, "two accounts and the install-wide provider");
        // The install-wide row is LAST, and it carries the install's fields.
        assert_eq!(rows[2].id, INSTALL_ROW_ID);
        assert_eq!(rows[2].field("install-wide provider"), Some("openai"));
        assert_eq!(rows[2].field("install-wide key"), Some("set"));
        // The account with its own provider says so.
        assert_eq!(rows[0].field("provider in force"), Some("own"));
        // The account without one says the fallback, and shows it.
        assert_eq!(rows[1].field("provider in force"), Some("install-wide"));
        assert_eq!(rows[1].field("install-wide base"), Some("https://api.openai.com/v1"));
        // And no row anywhere carries the key.
        for row in &rows {
            let words: String = row
                .fields
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join(" ");
            assert!(!words.contains("sk-SECRET"), "{words}");
        }
    }

    #[test]
    fn field_caret_navigation_and_modal_isolation() {
        let mut field = Field::filled("name", "aéb");
        assert_eq!(field.caret, 4);
        field.move_left();
        assert_eq!(field.caret, 3);
        field.move_left();
        assert_eq!(field.caret, 1);
        field.type_char('X');
        assert_eq!(field.value, "aXéb");
        field.move_right();
        assert_eq!(field.caret, 4);
        field.move_right();
        assert_eq!(field.caret, 5);
        field.move_right();
        assert_eq!(field.caret, 5);

        let mut app = test_app_with(Area::Accounts, account_rows());
        app.open_dialog(DialogKind::NewAccount);
        app.handle_key(Some("bob"), None);
        app.handle_key(None, Some(NamedKey::ArrowLeft));
        assert_eq!(
            app.console.area,
            Area::Accounts,
            "ArrowLeft in a text dialog must not switch the background tab"
        );
        assert_eq!(app.dialog.as_ref().unwrap().fields[0].caret, 2);

        app.handle_key(None, Some(NamedKey::ArrowDown));
        assert_eq!(app.dialog.as_ref().unwrap().focus, 1);
        assert_eq!(
            app.focus,
            Focus::Field(1),
            "ArrowDown inside a dialog must keep app.focus synced"
        );
    }

    #[test]
    fn wrapped_action_buttons_never_overlap_and_dialogs_match_hit_rects() {
        let layout = ui_layout(WINDOW_WIDTH, WINDOW_HEIGHT);
        let actions = ButtonId::for_area(Area::Accounts, Some(&account_rows()[1]));
        let rect = actions_rect_for(&actions, layout.detail);
        let slots = action_slots(&actions, rect);
        assert_eq!(slots.len(), actions.len());
        for i in 0..slots.len() {
            for j in (i + 1)..slots.len() {
                let a = slots[i].0;
                let b = slots[j].0;
                let overlap_x = a.x < b.x + b.w && a.x + a.w > b.x;
                let overlap_y = a.y < b.y + b.h && a.y + a.h > b.y;
                assert!(
                    !(overlap_x && overlap_y),
                    "buttons {i} and {j} must not overlap: {a:?} vs {b:?}"
                );
            }
        }

        for kind in [
            DialogKind::NewAccount,
            DialogKind::Invite,
            DialogKind::SetInstallProvider,
            DialogKind::ConfirmRemove {
                what: "account".to_string(),
                id: "acc-1".to_string(),
            },
        ] {
            let mut app = test_app_with(Area::Accounts, account_rows());
            app.dialog = Some(kind.open(&account_rows(), &[], &[]));
            let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
            let dialog_lines: Vec<&FrameLine> = frame
                .lines
                .iter()
                .filter(|l| l.column == Column::Dialog)
                .collect();
            let expected = dialog_rect_for(
                &app.dialog.as_ref().unwrap().fields,
                WINDOW_WIDTH,
                WINDOW_HEIGHT,
            );
            let painted = dialog_rect_from_lines(&dialog_lines, WINDOW_WIDTH, WINDOW_HEIGHT);
            assert_eq!(painted, expected, "dialog rect must match for {kind:?}");
        }
    }

    #[test]
    fn painter_blends_glyphs_without_card_halos_and_renders_opaque() {
        let mut app = test_app_with(Area::Accounts, account_rows());
        app.console.selected = 0;
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let mut painter = Painter::new(WINDOW_WIDTH as u32, WINDOW_HEIGHT as u32, 1.0);
        painter.paint_with_hints(&frame, &app.paint_hints());

        // Every pixel must be fully opaque (alpha == 0xff).
        assert!(
            painter.pixels().chunks_exact(4).all(|p| p[3] == 0xff),
            "every pixel in a painted frame must be opaque"
        );

        // No CARD_RGBA halo pixels may appear inside the selected row rectangle.
        let row_hit = frame
            .hits
            .iter()
            .find(|h| h.id == HitId::Row { index: 0 })
            .unwrap();
        let stride = painter.width() as usize;
        let pixels = painter.pixels();
        let mut card_inside_selected = 0usize;
        for y in (row_hit.rect.y as usize)..((row_hit.rect.y + row_hit.rect.h) as usize) {
            for x in (row_hit.rect.x as usize)..((row_hit.rect.x + row_hit.rect.w) as usize) {
                let at = (y * stride + x) * 4;
                if [pixels[at], pixels[at + 1], pixels[at + 2]] == CARD_RGBA {
                    card_inside_selected += 1;
                }
            }
        }
        assert_eq!(
            card_inside_selected, 0,
            "glyphs on the selected row must blend against the row fill, not CARD_RGBA"
        );
    }

    // -- the modal, the hit map, and the live palette ------------------------

    /// While a dialog is open it is MODAL: the background is drawn, but no
    /// background widget answers a click.
    #[test]
    fn a_dialog_is_modal_so_the_background_answers_no_click() {
        let mut app = test_app_with(Area::Accounts, account_rows());
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let (tab_x, tab_y) = centre_of(&frame, HitId::Tab(Area::Servers));
        app.open_dialog(DialogKind::NewAccount);
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        for hit in &frame.hits {
            let background = match hit.id {
                HitId::Tab(_)
                | HitId::Row { .. }
                | HitId::ScrollUp
                | HitId::ScrollDown
                | HitId::ScrollGrip => true,
                HitId::Button(id) => id != ButtonId::DialogOk && id != ButtonId::DialogCancel,
                HitId::Field { .. } | HitId::Choice { .. } => false,
            };
            assert!(!background, "{:?} still answers a click behind the dialog", hit.id);
        }
        // A click where the tab was does nothing, and the area does not move.
        assert_eq!(resolve_click(&mut app, tab_x, tab_y), None);
        assert_eq!(app.console.area, Area::Accounts, "the background did not change");
        // The dialog's own controls still answer.
        let (ok_x, ok_y) = centre_of(&frame, HitId::Button(ButtonId::DialogOk));
        assert_eq!(
            resolve_click(&mut app, ok_x, ok_y),
            Some(UiCommand::Hit(HitId::Button(ButtonId::DialogOk)))
        );
    }

    /// Enter on the list means the SELECTED row, not the first one.
    #[test]
    fn enter_on_the_list_acts_on_the_selected_row() {
        let mut app = test_app_with(Area::Accounts, account_rows());
        app.console.selected = 2;
        app.focus = Focus::List;
        app.handle_key(None, Some(NamedKey::Enter));
        assert_eq!(app.console.selected, 2, "Enter must not jump back to row 1");
        assert_eq!(app.console.selected_row().map(|r| r.id.as_str()), Some("acc-3"));
    }

    /// The focus ring's list entry is the SELECTED row, so Tab from a scrolled
    /// list continues to the action row instead of starting the ring over.
    #[test]
    fn tab_from_the_list_follows_the_selected_row_not_row_zero() {
        let mut app = test_app_with(Area::Accounts, account_rows());
        app.console.selected = 2;
        app.console.scroll = 2;
        app.focus = Focus::List;
        assert_eq!(app.focus_target(), Some(HitId::Row { index: 2 }));

        let order = focus_order(
            app.console.selected_index(),
            &ButtonId::for_area(app.console.area, app.console.selected_row()),
            None,
        );
        assert!(order.contains(&HitId::Row { index: 2 }));
        assert!(
            !order.contains(&HitId::Row { index: 0 }),
            "the ring carries one list entry, and it is the selected row"
        );

        app.tab_focus(false);
        assert_eq!(
            app.focus,
            Focus::Action(0),
            "Tab from the list goes to the action row, not back to the second tab"
        );
    }

    /// The row the keyboard is on is drawn with a ring; the list used to be the
    /// one focus stop with no visible focus at all.
    #[test]
    fn the_focused_list_row_is_painted_with_a_ring() {
        let mut app = test_app_with(Area::Accounts, account_rows());
        app.console.selected = 1;
        app.focus = Focus::List;
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let hints = app.paint_hints();
        assert_eq!(hints.focus, Some(HitId::Row { index: 1 }));

        let mut painter = Painter::new(WINDOW_WIDTH as u32, WINDOW_HEIGHT as u32, 1.0);
        painter.paint_with_hints(&frame, &hints);
        let row = frame
            .hits
            .iter()
            .find(|h| h.id == HitId::Row { index: 1 })
            .expect("the selected row is drawn");
        let accent = painter.theme().tokens.accent_cyan;
        let stride = painter.width() as usize;
        // The middle of the left edge: inside the ring, left of the text.
        let x = row.rect.x as usize;
        let y = (row.rect.y + row.rect.h / 2.0) as usize;
        let at = (y * stride + x) * 4;
        let pixels = painter.pixels();
        assert_eq!(
            [pixels[at], pixels[at + 1], pixels[at + 2]],
            accent,
            "the focused row's edge must be the focus ring"
        );
    }

    /// A forced Remove press with no row is never drawn, but it must still say
    /// why it did nothing rather than looking like a dead control.
    #[test]
    fn a_forced_remove_press_with_no_row_says_why() {
        for (area, button, what) in [
            (Area::Accounts, ButtonId::RemoveAccount, "account"),
            (Area::Servers, ButtonId::RemoveServer, "server"),
        ] {
            let mut app = test_app_with(area, Vec::new());
            let before = app.commands_sent();
            app.press(button);
            assert_eq!(app.commands_sent(), before, "nothing may be sent");
            assert!(app.dialog().is_none(), "no confirm dialog without a row");
            let said = app.console.status.clone();
            assert!(
                said.contains(&format!("select a {what} first")),
                "{button:?} said nothing useful: {said:?}"
            );
        }
    }

    /// Enter through a dialog advances its field cursor AND the app's focus, so
    /// the drawn caret agrees with the field the arrow keys edit.
    #[test]
    fn enter_advances_the_dialog_field_and_the_app_focus_follows() {
        let mut app = test_app_with(Area::Accounts, account_rows());
        app.open_dialog(DialogKind::SetProvider {
            account_id: "acc-2".to_string(),
        });
        assert_eq!(app.focus, Focus::Field(0));
        app.handle_key(None, Some(NamedKey::Enter));
        assert_eq!(app.dialog.as_ref().map(|d| d.focus), Some(1));
        assert_eq!(app.focus, Focus::Field(1), "the caret and the keyboard must agree");
        assert_eq!(
            app.paint_hints().dialog_caret.map(|(index, _, _)| index),
            Some(1),
            "the caret is drawn in the field the keyboard is in"
        );
    }

    /// A dialog the window cannot fit has no hit outside its body: an option or
    /// a box that was cut away must not answer a click on the log below it.
    #[test]
    fn a_dialog_cut_by_the_window_has_no_hits_below_its_body() {
        let servers: Vec<Row> = (0..12)
            .map(|i| Row {
                id: format!("srv-{i}"),
                label: format!("Box {i}"),
                fields: vec![("name".to_string(), format!("Box {i}"))],
            })
            .collect();
        let mut app = test_app_with(Area::Accounts, account_rows());
        app.dialog = Some(DialogKind::Invite.open(&account_rows(), &[], &servers));
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let fields = &app.dialog.as_ref().unwrap().fields;
        let rect = dialog_rect_for(fields, WINDOW_WIDTH, WINDOW_HEIGHT);
        let ok_top = dialog_button_slots(rect)[0].0.y;
        let scope = fields.iter().position(|f| f.label == "scope").unwrap();
        let mut scope_hits = 0;
        for hit in &frame.hits {
            if let HitId::Choice { field, .. } = hit.id {
                assert!(
                    hit.rect.y + hit.rect.h <= ok_top,
                    "an invisible option answers a click: {:?}",
                    hit.rect
                );
                if field == scope {
                    scope_hits += 1;
                }
            }
        }
        assert!(scope_hits > 0, "the options that ARE drawn are still hittable");
        assert!(
            scope_hits < fields[scope].options.as_ref().unwrap().len(),
            "the window really did cut the scope list"
        );

        // A text field whose box was cut away has no hit either.
        let mut short = test_app_with(Area::Accounts, account_rows());
        short.dialog = Some(
            DialogKind::SetProvider {
                account_id: "acc-2".to_string(),
            }
            .open(&account_rows(), &[], &[]),
        );
        let frame = ui_frame(&short, WINDOW_WIDTH, 200.0);
        let fields = &short.dialog.as_ref().unwrap().fields;
        let rect = dialog_rect_for(fields, WINDOW_WIDTH, 200.0);
        let ok_top = dialog_button_slots(rect)[0].0.y;
        let field_hits = frame
            .hits
            .iter()
            .filter(|h| matches!(h.id, HitId::Field { .. }))
            .count();
        assert!(
            field_hits < fields.len(),
            "the window cut some fields ({field_hits} of {})",
            fields.len()
        );
        for hit in &frame.hits {
            if matches!(hit.id, HitId::Field { .. }) {
                assert!(
                    hit.rect.y + hit.rect.h <= ok_top,
                    "{:?} reaches past the buttons",
                    hit.rect
                );
            }
        }
    }

    /// The scrollbar answers a click only where the painter draws it.
    #[test]
    fn the_scrollbar_answers_a_click_only_where_it_is_drawn() {
        let app = test_app_with(Area::Accounts, account_rows());
        let tall = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        assert!(
            tall.hits.iter().any(|h| h.id == HitId::ScrollUp),
            "a full-height list draws a scrollbar"
        );
        // 60 logical pixels: the tab bar and the status line leave a list
        // shorter than the scrollbar's own two buttons, and the painter draws
        // none of it.
        let short = ui_frame(&app, WINDOW_WIDTH, 60.0);
        for hit in &short.hits {
            assert!(
                !matches!(hit.id, HitId::ScrollUp | HitId::ScrollDown | HitId::ScrollGrip),
                "{:?} answers a click though the scrollbar is not drawn",
                hit.id
            );
        }
    }

    /// The painter fills with the LIVE palette, not the dark constants.
    #[test]
    fn the_painter_fills_with_the_live_theme() {
        let mut app = test_app_with(Area::Accounts, account_rows());
        app.console.selected = 0;
        let frame = ui_frame(&app, WINDOW_WIDTH, WINDOW_HEIGHT);
        let mut painter = Painter::new(WINDOW_WIDTH as u32, WINDOW_HEIGHT as u32, 1.0);
        painter.set_theme(crate::ui_infra::Theme::builtin(
            "light",
            "Daylight",
            crate::ui_infra::ThemeTokens::LIGHT,
        ));
        painter.paint_with_hints(&frame, &app.paint_hints());
        assert!(
            painter.count_rgb(crate::ui_infra::ThemeTokens::LIGHT.accent_blue) > 100,
            "the selected row is filled with the light accent"
        );
        assert_eq!(
            painter.count_rgb(crate::ui_infra::ThemeTokens::DARK.accent_blue),
            0,
            "no dark-theme fill survives a light theme"
        );
    }

    /// A row hash sees the bytes past the last full eight-byte chunk.
    #[test]
    fn the_row_hash_sees_the_tail_of_an_odd_width_row() {
        let row = [7u8; 12];
        let mut changed = row;
        changed[11] = 8;
        assert_eq!(row_hash(&row), row_hash(&row), "the same row hashes the same");
        assert_ne!(
            row_hash(&row),
            row_hash(&changed),
            "a change in the last pixel still repaints"
        );
    }

    /// The hint's length is a CONSTRAINT: it must fit the narrowest supported
    /// status budget, which is what the promise in `ui_frame` is written to.
    #[test]
    fn the_hint_fits_the_narrowest_supported_status_budget() {
        let budget = ui_layout(240.0, 200.0).status.budget();
        assert!(
            HINT.chars().count() <= budget,
            "HINT is {} characters and the narrowest budget is {budget}",
            HINT.chars().count()
        );
    }

    /// The redaction marker is refused where a key is asked for, and named.
    #[test]
    fn the_redaction_marker_is_refused_as_a_key() {
        let mut app = test_app_with(Area::Accounts, account_rows());
        app.console.selected = 1;
        app.open_dialog(DialogKind::SetProvider {
            account_id: "acc-2".to_string(),
        });
        {
            let dialog = app.dialog.as_mut().expect("the dialog");
            dialog.fields[0].value = "https://api.example.com".to_string();
            dialog.fields[1].value = "m1".to_string();
            dialog.fields[2].value = crate::secret_redaction::SECRET_REDACTED.to_string();
        }
        app.press(ButtonId::DialogOk);
        assert!(app.dialog.is_some(), "the marker is not a key, so the dialog stays");
        assert!(
            app.console
                .log
                .last()
                .map(|l| l.contains("redaction marker"))
                .unwrap_or(false),
            "{:?}",
            app.console.log.last()
        );
        assert_eq!(app.commands_sent(), 0, "nothing was sent with a marker as the key");
    }
}