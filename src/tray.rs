//! The system tray: the LOCAL display channel for the owner code.
//!
//! The owner code is generated on this machine and shown only over a loopback-only
//! endpoint, so the operator needs a way to see it without a terminal. This is that
//! way: it mints the code onto the clipboard and opens the web UI, both from the
//! notification area. It is opt-in (`--tray` / `HARNESS_TRAY=1`) and never on for
//! the headless server or client binaries.
//!
//! There is deliberately no native window here. A wgpu window that drew the
//! credentials listing, and then the whole local client, was built and shipped in
//! 1.5.4, and it was removed again: the surface it actually rendered was visibly
//! broken in ways no test could catch (a frame presented as half a triangle,
//! swapped colour channels, and the first line of every view drawn above the top
//! of the window), and the client it grew into was not usable in the time it had.
//! The web UI is the operator's surface, and the tray's job is now the two things
//! it can do honestly without one: put the code on the clipboard, and open the UI.
//! `Progress.md` records what was learned building it.

use std::sync::Arc;

use tray_icon::menu::accelerator::Accelerator;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::TrayIconBuilder;
use winit::application::ApplicationHandler;
use winit::event_loop::{ActiveEventLoop, EventLoop};
#[cfg(windows)]
use winit::platform::windows::EventLoopBuilderExtWindows;

use crate::db::HarnessDb;

/// The prompt the operator sees in the tray menu for minting a new code.
pub const GENERATE_LABEL: &str = "Generate owner code";
/// The prompt for copying the CURRENT outstanding code.
pub const COPY_LABEL: &str = "Copy owner code";
/// The prompt that opens the loopback UI on this machine.
pub const OPEN_LABEL: &str = "Open the Harness UI";
/// The prompt that stops the process.
pub const QUIT_LABEL: &str = "Quit";

/// The named menu labels, in the order they appear.
pub const MENU_LABELS: [&str; 4] = [GENERATE_LABEL, COPY_LABEL, OPEN_LABEL, QUIT_LABEL];

/// The icon is drawn by hand at 32x32 RGBA, with no asset file to load.
pub const ICON_SIZE: u32 = 32;

/// The tray's hover tooltip. It names the channel, not the secret.
pub const TRAY_TOOLTIP: &str = "Harness - owner code";

/// The id of the menu item that mints a new code.
const GENERATE_ID: &str = "tray-generate";
/// The id of the menu item that copies the outstanding code.
const COPY_ID: &str = "tray-copy";
/// The id of the menu item that opens the loopback UI.
const OPEN_ID: &str = "tray-open";
/// The id of the menu item that stops the process.
const QUIT_ID: &str = "tray-quit";

/// The four menu items, with the separator before the last.
///
/// The separator is a `PredefinedMenuItem::separator()` placed between
/// `Open the Harness UI` and `Quit`, so the order the operator sees is exactly:
/// generate, copy, open, ----, quit.
///
/// # Errors
///
/// Returns the error from appending an item, which on Windows is effectively
/// unreachable - it is here so a future platform cannot silently swallow it.
pub fn build_menu() -> Result<(Menu, MenuItem, MenuItem, MenuItem, MenuItem), String> {
    let menu = Menu::new();
    let generate = MenuItem::with_id(GENERATE_ID, GENERATE_LABEL, true, None::<Accelerator>);
    let copy = MenuItem::with_id(COPY_ID, COPY_LABEL, true, None::<Accelerator>);
    let open = MenuItem::with_id(OPEN_ID, OPEN_LABEL, true, None::<Accelerator>);
    let quit = MenuItem::with_id(QUIT_ID, QUIT_LABEL, true, None::<Accelerator>);
    let separator = PredefinedMenuItem::separator();
    menu.append_items(&[&generate, &copy, &open, &separator, &quit])
        .map_err(|e| e.to_string())?;
    Ok((menu, generate, copy, open, quit))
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
    // place that decides what to do.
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
            OPEN_ID => TrayCommand::Open,
            _ => TrayCommand::Quit,
        }
    }
}

/// The winit application: holds the tray icon and the loopback URL. That is the
/// whole of it - with the window gone there is nothing else to own, and every
/// menu action runs on the one thread that owns this struct.
struct TrayApp {
    /// The loopback base URL for this install.
    base_url: String,
    /// The database the tray reads and generates against.
    db: Arc<HarnessDb>,
    /// The tray icon itself, created on `resumed`.
    tray: Option<tray_icon::TrayIcon>,
}

impl TrayApp {
    fn new(base_url: String, db: Arc<HarnessDb>) -> Self {
        Self {
            base_url,
            db,
            tray: None,
        }
    }

    /// Do what the menu item asked.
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
        }
    }

    /// Create the tray icon once the loop is live.
    fn build_tray(&mut self) {
        if self.tray.is_some() {
            return;
        }
        let (menu, _generate, _copy, _open, _quit) = match build_menu() {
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
}

impl ApplicationHandler<TrayCommand> for TrayApp {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {
        self.build_tray();
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: TrayCommand) {
        self.handle(event_loop, event);
    }

    /// Required by the trait, and empty because there is no window.
    ///
    /// The tray used to own a winit window, so this arm is what closed it. With
    /// the native surface removed the tray creates no window at all, so no
    /// window event can ever arrive - and the arm stays because the trait
    /// requires it, with the reason stated here rather than as an empty body
    /// nobody can explain later.
    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _window_id: winit::window::WindowId,
        _event: winit::event::WindowEvent,
    ) {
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

    /// The labels, and the separator before the last one.
    #[test]
    fn the_menu_labels_are_exactly_the_named_above() {
        let (menu, generate, copy, open, quit) = build_menu().expect("build the menu");
        let kinds = menu.items();
        // Four items plus one separator.
        assert_eq!(kinds.len(), 5, "four items and one separator");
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
        assert_eq!(labels[2], OPEN_LABEL);
        assert_eq!(labels[3], "", "the separator carries no label");
        assert_eq!(labels[4], QUIT_LABEL);
        // The named items are the live ones, and the separator is a predefined
        // separator - which is what puts it before the last item.
        assert_eq!(generate.text(), GENERATE_LABEL);
        assert_eq!(copy.text(), COPY_LABEL);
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
        let (_menu, generate, copy, open, quit) = build_menu().expect("build the menu");
        assert!(generate.is_enabled(), "{GENERATE_LABEL}");
        assert!(copy.is_enabled(), "{COPY_LABEL}");
        assert!(open.is_enabled(), "{OPEN_LABEL}");
        assert!(quit.is_enabled(), "{QUIT_LABEL}");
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

    /// The labels match the constants the rest of the tray uses, so the menu and
    /// the code cannot drift apart.
    #[test]
    fn the_labels_the_menu_builds_are_the_exported_ones() {
        assert_eq!(MENU_LABELS.len(), 4, "four items now, not five");
        assert_eq!(MENU_LABELS[0], GENERATE_LABEL);
        assert_eq!(MENU_LABELS[3], QUIT_LABEL);
    }

    /// The tray never names the credential it holds. A tooltip that carried the
    /// code would put it in a screen capture the operator never chose to take.
    #[test]
    fn the_tooltip_names_the_channel_not_the_secret() {
        assert_eq!(TRAY_TOOLTIP, "Harness - owner code");
        let digits = TRAY_TOOLTIP.chars().filter(|c| c.is_ascii_digit()).count();
        assert!(digits < 4, "the tooltip must not carry code digits: {TRAY_TOOLTIP}");
    }
}