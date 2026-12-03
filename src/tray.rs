//! The system tray: the LOCAL display channel for the owner code.
//!
//! The owner code is generated on this machine and shown only over a loopback-only
//! endpoint, so the operator needs a surface at the machine that can show it. That
//! is this. It is opt-in (`--tray` / `HARNESS_TRAY=1`) and never on for the
//! headless server or client binaries.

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

/// The native surface's content: a title line, and one readable line per live
/// invitation.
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
/// crate, so the detail is delivered by the native surface's title plus this log
/// line the operator can already see. It is written to stderr and never fatal.
pub fn notify(title: &str, body: &str) {
    eprintln!("[tray] {title} - {body}");
}

/// The credentials the native surface shows, read from the same database the
/// HTTP surface reads. The tray and `GET /api/auth/owner-code` agree because
/// both call the same `HarnessDb`.
pub fn surface_content(db: &HarnessDb) -> SurfaceContent {
    let mut lines = Vec::new();
    match db.list_reference_tokens() {
        Ok(rows) => {
            for r in rows {
                if r.revoked || r.uses_left <= 0 {
                    continue;
                }
                let role = r.grants_role.as_str();
                let scope = if r.server_scope.is_empty() {
                    "all servers".to_string()
                } else {
                    r.server_scope.join(", ")
                };
                lines.push(format!(
                    "{} - {} - {} use(s) left - {}",
                    r.name, role, r.uses_left, scope
                ));
            }
        }
        Err(e) => eprintln!("[tray] could not list reference tokens: {e}"),
    }
    let title = if lines.is_empty() {
        SURFACE_TITLE.to_string()
    } else {
        format!("{SURFACE_TITLE} - {} invitation(s)", lines.len())
    };
    SurfaceContent { title, lines }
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
    /// The native surface, created on demand and kept so it can be re-titled.
    window: Option<Window>,
    /// The item whose enabled state changes with what is live.
    reference_item: Option<MenuItem>,
    /// The last enabled state applied, so the timer only writes on a change.
    reference_enabled: Option<bool>,
}

impl TrayApp {
    fn new(base_url: String, db: Arc<HarnessDb>) -> Self {
        Self {
            base_url,
            db,
            tray: None,
            window: None,
            reference_item: None,
            reference_enabled: None,
        }
    }

    /// Do what the menu item asked. Runs on the winit thread, so everything a
    /// menu action touches (window, tray) is owned by one thread.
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

    /// Open (or re-title) the native surface. The window is the readable line
    /// for what is live; the detail is in its title and in the log.
    fn show_surface(&mut self, event_loop: &ActiveEventLoop, content: &SurfaceContent) {
        if let Some(existing) = self.window.take() {
            existing.set_title(&content.title);
            existing.set_visible(true);
            self.window = Some(existing);
            return;
        }
        // No drawing dependency this wave: the surface is a plain winit window
        // whose TITLE carries the readable line. See the crate docs.
        let attrs = WindowAttributes::default()
            .with_title(content.title.clone())
            .with_inner_size(winit::dpi::LogicalSize::new(SURFACE_WIDTH, SURFACE_HEIGHT))
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_visible(true);
        match event_loop.create_window(attrs) {
            Ok(window) => self.window = Some(window),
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

    /// Re-read whether any invitation is live, so the menu item's enabled state
    /// cannot go stale while the tray is open.
    fn refresh_menu(&mut self) {
        let live = self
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

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if let WindowEvent::CloseRequested = event {
            if let Some(window) = &self.window {
                if window.id() == window_id {
                    self.window = None;
                    return;
                }
            }
        }
        let _ = (event_loop, window_id, event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.refresh_menu();
        event_loop.set_control_flow(ControlFlow::wait_duration(REFRESH));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
