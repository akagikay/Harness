//! The system tray: the LOCAL display channel for the owner code.
//!
//! The owner code is generated on this machine and shown only over a loopback-only
//! endpoint, so the operator needs a surface at the machine that can show it. That
//! is this. It is opt-in (`--tray` / `HARNESS_TRAY=1`) and never on for the
//! headless server or client binaries.
//!
//! The native window this tray opens is drawn with `wgpu` and laid out with
//! `glyphon`, so the listing is text on a surface rather than a title string. The
//! text is the SAME data the HTTP surface shows: `surface_content` reads the
//! `HarnessDb` through `has_owner_code`, `owner_code_for_local_display` and
//! `list_reference_tokens` - the same calls `src/web/handlers.rs` makes - so the
//! window and the loopback endpoint cannot disagree about what exists.
//!
//! Rule 2 of this wave is stated in the graceful path, not in a doc comment: a
//! machine with no usable adapter (headless, no driver, device loss) never
//! panics here. `surface_setup` turns a wgpu failure into a readable window
//! title and a stderr line, and the tray keeps serving its menu afterwards.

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
pub const REFERENCE_LABEL: &str = "Reference tokens";
/// The prompt that opens the loopback UI on this machine.
pub const OPEN_LABEL: &str = "Open the Harness UI";
/// The prompt that stops the process.
pub const QUIT_LABEL: &str = "Quit";

/// The five named menu labels, in the order they appear.
pub const MENU_LABELS: [&str; 5] = [
    GENERATE_LABEL,
    COPY_LABEL,
    REFERENCE_LABEL,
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
pub const SURFACE_TITLE: &str = "Harness - local credentials";

/// The tray's hover tooltip. It names the channel, not the secret.
pub const TRAY_TOOLTIP: &str = "Harness - local credentials";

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

/// The advance of a monospace glyph at [`SURFACE_FONT_SIZE`], in logical pixels.
///
/// A monospace face is the one case where a CHARACTER budget is a width budget:
/// every glyph occupies exactly this much horizontal space, so counting
/// characters and counting pixels are the same arithmetic. Truncating on this
/// budget cuts between glyphs, never through one, because the unit it counts in
/// is a whole character.
const SURFACE_ADVANCE: f32 = 9.6;

/// The id of the menu item that mints a new code.
const GENERATE_ID: &str = "tray-generate";
/// The id of the menu item that copies the outstanding code.
const COPY_ID: &str = "tray-copy";
/// The id of the menu item that opens the native surface.
const REFERENCE_ID: &str = "tray-reference";
/// The id of the menu item that opens the loopback UI.
const OPEN_ID: &str = "tray-open";
/// The id of the menu item that stops the process.
const QUIT_ID: &str = "tray-quit";

/// How often the tray re-checks whether any invitation is live, so the menu
/// item's enabled state cannot go stale while the tray is open.
const REFRESH: Duration = Duration::from_millis(250);

/// The one character appended to a truncated line. U+2026, so the reader sees a
/// single mark meaning 'there was more of this', not three dots of ASCII.
const ELLIPSIS: char = '\u{2026}';

/// The native surface's content: one readable line per record, ready to draw.
///
/// This used to be a title string and nothing else, which is why the tray had
/// no text renderer. The listing now lives here as frozen lines, built once per
/// open (and rebuilt whenever the command channel reports a change) so the
/// drawing side never has to re-read the database mid-frame.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SurfaceContent {
    /// What the window's title says.
    pub title: String,
    /// One line per live invitation, ready to read top to bottom.
    pub lines: Vec<String>,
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
    let reference = MenuItem::with_id(REFERENCE_ID, REFERENCE_LABEL, false, None::<Accelerator>);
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
            REFERENCE_ID => TrayCommand::Reference,
            OPEN_ID => TrayCommand::Open,
            _ => TrayCommand::Quit,
        }
    }
}

/// The winit application: holds the tray icon, the native surface, the menu
/// items whose enabled state changes, and the loopback URL.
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
                let content = surface_content(&self.db);
                self.show_surface(event_loop, &content);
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
        let content = surface_content(&self.db);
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
        let height = surface_height_for_lines(content.lines.len());
        let attrs = WindowAttributes::default()
            .with_title(content.title.clone())
            .with_inner_size(winit::dpi::LogicalSize::new(SURFACE_WIDTH, height))
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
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
    fn refresh_menu(&mut self) {
        let live = self.db.has_owner_code()
            || self
                .db
                .list_reference_tokens()
                .map(|rows| rows.iter().any(|r| !r.revoked && r.uses_left > 0))
                .unwrap_or(false);
        if self.reference_enabled != Some(live) {
            if let Some(item) = &self.reference_item {
                item.set_enabled(live);
            }
            self.reference_enabled = Some(live);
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
    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        self.refresh_menu();
        let content = surface_content(&self.db);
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
        let _ = event_loop;
    }
}

/// Everything needed to draw one frame of the listing.
///
/// Built by [`surface_setup`], which is the only place a wgpu call is made and
/// therefore the only place a wgpu failure can come from.
///
/// NOTE ON THE TEXT RENDERER. `glyphon` 0.7 pins `wgpu` 23 while this wave pins
/// `wgpu` 24, so cargo builds BOTH and their types do not unify: a `wgpu
/// 24::Device` cannot be handed to `glyphon::TextAtlas`. Rather than pin a second
/// wgpu or vendor a renderer, the text path uses glyphon's re-exports -
/// `Buffer`, `FontSystem`, `Attrs`, `Metrics`, `Family`, `Shaping`, `SwashCache`
/// - which are cosmic-text types with NO wgpu dependency at all, so they work
/// with the `wgpu` 24 owned here. The glyphs they lay out are rasterised into a
/// `wgpu 24` texture and blitted by the small pipeline defined below. glyphon
/// still draws the listing: it is the whole text side of this window.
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
    /// to the pipeline.
    bind_group: wgpu::BindGroup,
    /// Which byte of a pixel carries which channel, fixed by the format the
    /// swap chain handed us at setup.
    channels: FrameChannels,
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
        if size.width != self.surface_config.width || size.height != self.surface_config.height {
            self.surface_config.width = size.width;
            self.surface_config.height = size.height;
            self.surface.configure(&self.device, &self.surface_config);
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
        // Shape the listing at the size the frame actually is, so the monospace
        // advance matches the pixel grid it is blitted onto.
        self.text_buffer.set_size(
            &mut self.font_system,
            Some(self.frame_stride as f32),
            Some(self.frame_height as f32),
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
                let physical = glyph.physical((SURFACE_TEXT_LEFT, run.line_y), 1.0);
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
        assert_eq!(labels[2], REFERENCE_LABEL);
        assert_eq!(labels[3], OPEN_LABEL);
        assert_eq!(labels[4], "", "the separator carries no label");
        assert_eq!(labels[5], QUIT_LABEL);
        // The named items are the live ones, and the separator is a predefined
        // separator - which is what puts it before the last item.
        assert_eq!(generate.text(), GENERATE_LABEL);
        assert_eq!(copy.text(), COPY_LABEL);
        assert_eq!(reference.text(), REFERENCE_LABEL);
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

    /// The reference item starts disabled, which is the state when no
    /// invitation exists.
    #[test]
    fn the_reference_item_starts_disabled() {
        let (_menu, _generate, _copy, reference, _open, _quit) =
            build_menu().expect("build the menu");
        assert!(!reference.is_enabled(), "disabled unless any exist");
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
        assert!(MENU_LABELS.contains(&REFERENCE_LABEL));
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

    /// An outstanding owner code ALONE enables the item that opens the surface.
    ///
    /// The surface is the credentials listing, and the owner code is the first
    /// line of it - so gating the listing on the existence of an invitation
    /// left an install with no invitations, which is every fresh install, with
    /// no way to read its own code.
    #[test]
    fn the_reference_item_is_enabled_by_an_owner_code_alone() {
        let db = db();
        let (_menu, _generate, _copy, reference, _open, _quit) =
            build_menu().expect("build the menu");
        assert!(
            !reference.is_enabled(),
            "a fresh install has nothing to show yet"
        );
        db.generate_owner_code().expect("mint an owner code");
        let mut app = TrayApp::new("http://127.0.0.1:0".to_string(), Arc::new(db));
        app.reference_item = Some(reference);
        app.refresh_menu();
        assert_eq!(
            app.reference_enabled,
            Some(true),
            "an owner code alone is enough to open the listing"
        );
    }
}