//! The BUILT-IN harness for driving and capturing the console UI.
//!
//! Every UI claim in this project used to be made by driving a real window from
//! the outside: find the tray icon's rect, post synthetic clicks to a hidden
//! window, walk a popup by synthetic `VK_DOWN`s, and `PrintWindow` the result.
//! It works, and it is the only thing that has ever caught a rendering defect -
//! but it is slow, it is fragile, it cannot run in CI, and it cannot tell you
//! WHY a frame is wrong.
//!
//! This is the harness INSIDE the harness. The console's frame builder
//! ([`ui_frame`]), its click resolver ([`resolve_click`]), its action
//! ([`activate`]) and its keystroke handler ([`TrayApp::handle_key`]) are all
//! pure functions of state that need no window and no GPU, and the compositor's
//! rasterisation half is a [`Painter`] - a `FontSystem`, a `SwashCache` and some
//! `Buffer`s, which are cosmic-text CPU objects. So the UI can be driven and
//! captured here, as a first-class operation of the running binary, and the
//! pixels a capture holds are the pixels the window would have shown because
//! they are produced by the same code.
//!
//! What it is NOT is a reimplementation. There is no second layout, no second
//! click resolution and no second keystroke table in this file; a harness that
//! agreed with a window it was not actually looking at would be worse than no
//! harness at all. Where a check can only be made on the pixels - "is the
//! selected row's fill exactly one row tall" - it is made on the pixels, and
//! when the pixels disagree with what the UI intends, the check FAILS and the
//! measurement is reported. That is the whole point.
//!
//! # What a step writes
//!
//! Into the harness's directory, for step `NN`:
//!
//! - `NN-name.png` - the composited frame, written by hand (see [`write_png`]).
//! - `NN-name.txt` - the same pixels as ASCII art, about 110 columns wide.
//! - `transcript.txt` - appended per step: the step name, the inputs that were
//!   driven, and every `FrameLine` as `column | kind | text`.
//! - `report.txt` - every step, and every measurement taken.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use winit::keyboard::NamedKey;

use crate::tray::{
    activate, focus_order, hit_at, resolve_click, ui_frame, ui_layout, Area, ButtonId, CARD_RGBA,
    Column, Focus, FrameLine, HitId, LineKind, Painter, SELECTED_FILL_RGBA, TrayApp, UiCommand,
    UiFrame, CONSOLE_LINE_HEIGHT, LIST_W, SCROLLBAR_W, HINT, TAB_BAR_H, WINDOW_HEIGHT,
    WINDOW_WIDTH,
};

/// How wide the ASCII-art dump is, in columns. The frame is downscaled to this
/// many columns so it is readable in a terminal or in a log file.
const ART_COLUMNS: usize = 110;

/// The ramp the ASCII-art dump maps luminance onto, darkest first.
const ART_RAMP: &[u8] = b" .:-=+*#%@";

/// The key the secret-field step types. It is deliberately made of characters
/// the console's own text does not use anywhere, so "none of the key's
/// characters appear in the frame" is a check that can actually pass or fail on
/// its own terms rather than on the accident of what the UI spells.
const SECRET_KEY: &str = "ZQXWK7$";

/// Drive the UI and capture what it drew, with no window and no GPU.
pub struct UiHarness {
    /// The console app. No tray, no window, no surface, no HTTP thread.
    app: TrayApp,
    /// The CPU half of the compositor: the same code the window's surface draws
    /// with, so a capture's pixels are the window's pixels.
    painter: Painter,
    /// Where the captures are written. Created if absent.
    dir: PathBuf,
    /// How many captures have been taken.
    steps: usize,
    /// Every step's transcript block, in order.
    transcript: Vec<String>,
    /// Everything the report prints, one line per entry. Kept rather than
    /// re-derived, because a measurement is a fact about the step that took it.
    log: Vec<String>,
    /// The file the most recent capture wrote, so `last_png` is an answer and
    /// not a guess.
    last: PathBuf,
    /// What the selected-row fill measured on the console's FIRST frame, before
    /// any row existed: the count and its bounding box. Kept, because step 10's
    /// "zero before it" half is a claim about that frame and step 10 runs much
    /// later.
    first_frame_fill: Option<(usize, Option<[u32; 4]>)>,
}

/// One thing a step asserted, and what it found.
#[derive(Debug, Clone)]
pub struct Check {
    /// What was asserted.
    pub what: String,
    /// Whether it held.
    pub ok: bool,
    /// What was actually found, which is what a failing check reports.
    pub detail: String,
}

/// One step of the scenario: what it drove, what it captured, what it checked.
#[derive(Debug, Clone)]
pub struct StepRecord {
    /// The scenario step, one-based.
    pub index: usize,
    /// The step's name, as the scenario numbered it.
    pub name: String,
    /// The file this step's last capture wrote.
    pub png: PathBuf,
    /// The inputs that were driven, as words.
    pub driven: String,
    /// Everything the step asserted.
    pub checks: Vec<Check>,
    /// Every measurement the step took, as name/value pairs.
    pub measured: Vec<(String, String)>,
}

impl StepRecord {
    /// Whether every check held.
    pub fn passed(&self) -> bool {
        self.checks.iter().all(|check| check.ok)
    }

    /// The first failing check's words, which is what a non-zero exit says.
    pub fn first_failure(&self) -> String {
        self.checks
            .iter()
            .find(|check| !check.ok)
            .map(|check| format!("{} ({})", check.what, check.detail))
            .unwrap_or_else(|| "nothing".to_string())
    }

    /// Whether the check named `what` is the one that failed, or `None` when it did
    /// not fail at all.
    pub fn check_failure(&self, what: &str) -> Option<bool> {
        self.checks
            .iter()
            .find(|check| check.what == what)
            .filter(|check| !check.ok)
            .map(|_| true)
    }

    /// This step's block in `report.txt`.
    pub fn report_lines(&self) -> Vec<String> {
        let mut out = vec![
            format!("== step {} - {} ==", self.index, self.name),
            format!("capture : {}", self.png.display()),
            format!("driven  : {}", self.driven),
        ];
        for (name, value) in &self.measured {
            out.push(format!("measure : {name} = {value}"));
        }
        for check in &self.checks {
            out.push(format!(
                "check   : {} : {} : {}",
                if check.ok { "ok  " } else { "FAIL" },
                check.what,
                check.detail
            ));
        }
        out.push(String::new());
        out
    }
}

impl UiHarness {
    /// One harness, writing into `dir` (created if absent).
    pub fn new(dir: &Path, width: u32, height: u32) -> Result<Self, String> {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // A run owns its transcript: captures append to it, so a previous run
        // left in the same directory would be read as part of this one's story.
        let transcript = dir.join("transcript.txt");
        fs::write(&transcript, b"").map_err(|e| format!("{}: {e}", transcript.display()))?;
        let painter = Painter::new(width.max(1), height.max(1), 1.0);
        let mut app = TrayApp::new_for_harness("http://127.0.0.1:9");
        app.set_size(width as f32, height as f32);
        Ok(Self {
            app,
            painter,
            dir: dir.to_path_buf(),
            steps: 0,
            transcript: Vec::new(),
            log: Vec::new(),
            last: dir.join("nothing.png"),
            first_frame_fill: None,
        })
    }

    /// Synthesised rows for all four areas, so the UI is driven without a server.
    ///
    /// The shapes are the ones the loopback API answers, run through the
    /// console's OWN parsers (`parse_accounts`, `parse_tokens`,
    /// `parse_servers`, `provider_area_rows`, `install_provider_fields`), so a
    /// row a harness seeds is a row the API could have produced. That matters:
    /// a harness that invented its own row shape would be testing a UI that
    /// only that harness ever sees.
    pub fn seed_all_areas(&mut self) {
        let install = crate::tray::install_provider_fields(&serde_json::json!({
            "provider": "openai",
            "model": "deepseek-chat",
            "api_key": "sk-SEEDED",
            "custom_providers": [
                { "id": "openai", "api_base": "https://api.openai.com/v1", "api_key": "sk-SEEDED", "default_model": "deepseek-chat", "is_active": true },
            ]
        }));
        let accounts = crate::tray::parse_accounts(
            &serde_json::json!({ "accounts": [
                { "id": "acc-1", "username": "alice", "role": "admin", "disabled": false, "last_login_at": "2026-12-01T10:00:00Z" },
                { "id": "acc-2", "username": "bob", "role": "operator", "disabled": false, "last_login_at": null,
                  "provider_api_base": "https://integrate.api.example.com/v1", "provider_model": "bob-own-model" },
                { "id": "acc-3", "username": "carol", "role": "viewer", "disabled": true, "last_login_at": null },
            ]}),
            &crate::tray::ProviderFlags::from([
                ("acc-2".to_string(), true),
            ]),
        );
        let invitations = crate::tray::parse_tokens(&serde_json::json!({ "tokens": [
            { "id": "tok-1", "name": "operator invite", "grants_role": "operator", "uses_left": 3, "uses_total": 5, "revoked": false, "server_scope": ["local"], "created_at": "2026-11-30T09:00:00Z" },
            { "id": "tok-2", "name": "viewer invite", "grants_role": "viewer", "uses_left": 0, "uses_total": 1, "revoked": true, "server_scope": [], "created_at": "2026-11-01T09:00:00Z" },
        ]}));
        let servers = crate::tray::parse_servers(&serde_json::json!({
            "active_server_id": "local",
            "servers": [
                { "id": "local", "name": "this machine", "url": "http://127.0.0.1:8080", "enabled": true },
                { "id": "srv-remote", "name": "the other box", "url": "http://10.0.0.9:8080", "enabled": false },
            ]
        }));
        let providers = crate::tray::provider_area_rows(&accounts, &install);
        self.app.console_mut().set_area(Area::Accounts);
        self.app.console_mut().set_rows(Area::Accounts, accounts);
        self.app.console_mut().set_rows(Area::Invitations, invitations);
        self.app.console_mut().set_rows(Area::Servers, servers);
        self.app.console_mut().set_rows(Area::Providers, providers);
        self.app.console_mut().install = install;
    }

    /// Drive, then capture, with the name in the filename.
    ///
    /// A click is resolved by the console's own [`resolve_click`] against the
    /// frame it is actually showing, and performed by its own [`activate`] -
    /// exactly the two functions the window's `MouseInput` path calls.
    pub fn click(&mut self, x: f32, y: f32, name: &str) {
        if let Some(command) = resolve_click(&mut self.app, x, y) {
            match command {
                crate::tray::UiCommand::Hit(id) => activate(&mut self.app, id),
                // A click either hits something or does nothing; the focus
                // commands are the keyboard's.
                crate::tray::UiCommand::FocusNext | crate::tray::UiCommand::FocusPrev => {}
            }
        }
        self.capture(name);
    }

    /// Drive a keystroke through the console's own [`TrayApp::handle_key`] and
    /// capture. A name that is not a `NamedKey` is driven as the text a real
    /// keystroke would have carried, which is what typing is.
    pub fn key(&mut self, key: &str, name: &str) {
        match named_key(key) {
            Some(named) => self.app.handle_key(None, Some(named)),
            None => self.app.handle_key(Some(key), None),
        }
        self.capture(name);
    }

    /// Type text into the focused field, through the same handler as every
    /// other key.
    pub fn type_text(&mut self, text: &str, name: &str) {
        self.app.handle_key(Some(text), None);
        self.capture(name);
    }

    /// A frame with nothing changing.
    pub fn wait(&mut self, name: &str) {
        self.capture(name);
    }

    /// Just capture.
    pub fn capture(&mut self, name: &str) {
        let frame = self.frame();
        let hints = self.app.paint_hints();
        self.painter.paint_with_hints(&frame, &hints);
        let index = self.steps;
        self.steps += 1;
        let png = self.dir.join(format!("{index:02}-{name}.png"));
        let art = self.dir.join(format!("{index:02}-{name}.txt"));
        if let Err(e) = write_png(
            &png,
            self.painter.width(),
            self.painter.height(),
            self.painter.pixels(),
        ) {
            self.log
                .push(format!("step {index} could not write {}: {e}", png.display()));
        }
        if let Err(e) = fs::write(
            &art,
            ascii_art(
                self.painter.pixels(),
                self.painter.width(),
                self.painter.height(),
            ),
        ) {
            self.log
                .push(format!("step {index} could not write {}: {e}", art.display()));
        }
        self.last = png;
        // The transcript is appended per step, so the file is the whole story in
        // order even if a later step never ran.
        let mut block = format!("--- {index:02} {name} : {} lines ---", frame.lines.len());
        for line in &frame.lines {
            block.push_str(&format!(
                "\n  {:?} | {:?} | {}",
                line.column, line.kind, line.text
            ));
        }
        self.transcript.push(block.clone());
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("transcript.txt"))
            .expect("the harness's own directory is writable");
        use std::io::Write;
        let _ = file.write_all(format!("{block}\n").as_bytes());
    }

    /// The file each step wrote.
    pub fn last_png(&self) -> PathBuf {
        self.last.clone()
    }

    /// Everything that happened, as text.
    pub fn report(&self) -> String {
        let mut out = String::new();
        for line in &self.log {
            out.push_str(line);
            out.push('\n');
        }
        out
    }

    /// Write `report.txt` into the harness's directory.
    pub fn write_report(&self) -> Result<(), String> {
        fs::write(self.dir.join("report.txt"), self.report())
            .map_err(|e| format!("{}: {e}", self.dir.join("report.txt").display()))
    }

    /// The app, read-only, so a test can assert what it holds.
    pub fn app(&self) -> &TrayApp {
        &self.app
    }

    /// The app, mutable, so a test can seed it.
    pub fn app_mut(&mut self) -> &mut TrayApp {
        &mut self.app
    }

    /// The frame the console is showing right now.
    pub fn frame(&self) -> UiFrame {
        let (width, height) = self.app.window_size();
        ui_frame(&self.app, width, height)
    }

    /// Resize the harness's window, moving the painter's pixels with it. The
    /// narrow-window step's whole job is that the three follow one answer.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.app.set_size(width as f32, height as f32);
        self.painter.set_size(width.max(1), height.max(1), 1.0);
    }

    /// The frame's lines in one column, in order.
    pub fn lines_in(frame: &UiFrame, column: Column) -> Vec<&FrameLine> {
        frame.lines.iter().filter(|l| l.column == column).collect()
    }
}

/// Every frame line in `frame`, as one string, which is what "the key is not in
/// the frame" reads.
pub fn frame_text(frame: &UiFrame) -> String {
    frame
        .lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The transcript of one column, as `column | kind | text` lines, which is what
/// answers "why did it draw that".
pub fn column_transcript(frame: &UiFrame, column: Column) -> String {
    UiHarness::lines_in(frame, column)
        .iter()
        .map(|line| format!("{:?} | {:?} | {}", line.column, line.kind, line.text))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A winit `NamedKey` for the name a scenario step spells.
fn named_key(key: &str) -> Option<NamedKey> {
    Some(match key {
        "Escape" => NamedKey::Escape,
        "Tab" => NamedKey::Tab,
        "Enter" => NamedKey::Enter,
        "Backspace" => NamedKey::Backspace,
        "Delete" => NamedKey::Delete,
        "Home" => NamedKey::Home,
        "End" => NamedKey::End,
        "ArrowUp" => NamedKey::ArrowUp,
        "ArrowDown" => NamedKey::ArrowDown,
        "ArrowLeft" => NamedKey::ArrowLeft,
        "ArrowRight" => NamedKey::ArrowRight,
        "PageUp" => NamedKey::PageUp,
        "PageDown" => NamedKey::PageDown,
        "F1" => NamedKey::F1,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// The scenario
// ---------------------------------------------------------------------------

/// One scenario step, being filled in by the harness as it goes.
struct Step {
    index: usize,
    name: String,
    driven: String,
    checks: Vec<Check>,
    measured: Vec<(String, String)>,
}

impl Step {
    fn new(index: usize, name: &str) -> Self {
        Self {
            index,
            name: name.to_string(),
            driven: "nothing".to_string(),
            checks: Vec::new(),
            measured: Vec::new(),
        }
    }

    fn drove(&mut self, words: &str) {
        self.driven = words.to_string();
    }

    fn check(&mut self, what: &str, ok: bool, detail: String) {
        self.checks.push(Check {
            what: what.to_string(),
            ok,
            detail,
        });
    }

    fn measure(&mut self, name: &str, value: String) {
        self.measured.push((name.to_string(), value));
    }
}

impl UiHarness {
    /// The five colours that hold the most bytes, as `#rrggbb = count`.
    fn top_colours(&self, n: usize) -> Vec<(String, usize)> {
        let mut counts: HashMap<[u8; 3], usize> = HashMap::new();
        for pixel in self.painter.pixels().chunks_exact(4) {
            *counts
                .entry([pixel[0], pixel[1], pixel[2]])
                .or_insert(0) += 1;
        }
        let mut out: Vec<(String, usize)> = counts
            .into_iter()
            .map(|(rgb, count)| (format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]), count))
            .collect();
        out.sort_by(|a, b| b.1.cmp(&a.1));
        out.truncate(n);
        out
    }

    /// How many pixels carry NO alpha at all - the transparent-pixel count a
    /// capture is judged by.
    fn transparent(&self) -> usize {
        self.painter
            .pixels()
            .chunks_exact(4)
            .filter(|p| p[3] == 0)
            .count()
    }

    /// The centre of a hit's rectangle, which is a point that must resolve to
    /// that hit wherever it was drawn.
    fn centre(&self, frame: &UiFrame, id: HitId) -> Option<(f32, f32)> {
        frame
            .hits
            .iter()
            .find(|hit| hit.id == id)
            .map(|hit| (hit.rect.x + hit.rect.w / 2.0, hit.rect.y + hit.rect.h / 2.0))
    }

    /// Record one step's capture and measurements into the report.
    ///
    /// EVERY step is measured the same way, whether or not it asked for it: the
    /// five colours that hold the most bytes, the ink in each row band, and the
    /// frame's own size. A step that passes and a step that fails are then read
    /// the same way, which is the only way a failure can be understood.
    fn finish(&mut self, mut step: Step) -> StepRecord {
        let png = self.last_png();
        let top: Vec<String> = self
            .top_colours(5)
            .iter()
            .map(|(colour, count)| format!("{colour}={count}"))
            .collect();
        step.measured
            .push(("top five colours".to_string(), top.join(", ")));
        step.measured.push((
            "ink per row band".to_string(),
            format!("{:?}", self.painter.ink_rows()),
        ));
        step.measured
            .push(("frame".to_string(), self.painter.describe()));
        let record = StepRecord {
            index: step.index,
            name: step.name.clone(),
            png: png.clone(),
            driven: step.driven.clone(),
            checks: step.checks.clone(),
            measured: step.measured.clone(),
        };
        for line in record.report_lines() {
            self.log.push(line);
        }
        StepRecord {
            index: step.index,
            name: step.name,
            png,
            driven: step.driven,
            checks: step.checks,
            measured: step.measured,
        }
    }

    /// Run the fixed, self-checking scenario. Twelve steps, in order, each one
    /// driving the console through the functions the window uses and then
    /// capturing what it drew.
    pub fn run_scenario(&mut self) -> Vec<StepRecord> {
        let mut records = Vec::new();
        records.push(self.step_open_on_the_right_frame());
        records.push(self.step_every_area_lists());
        records.push(self.step_clicking_a_row_selects_it());
        records.push(self.step_clicking_a_button_opens_its_dialog());
        records.push(self.step_typing_into_a_field());
        records.push(self.step_a_secret_field_never_shows_its_key());
        records.push(self.step_escape_closes_the_dialog());
        records.push(self.step_every_focusable_thing_is_reachable());
        records.push(self.step_a_narrow_window_still_tiles());
        records.push(self.step_the_selected_row_fill_is_one_row_tall());
        // The exhaustive sweep, added last: before it only ONE button was ever
        // driven through the dialog path, out of 17 in the console.
        records.push(self.step_every_button_in_every_area_is_alive());
        // Dialogs, exhaustively: every kind opens, with the fields it needs, and
        // refuses to submit empty rather than vanishing.
        records.push(self.step_every_dialog_opens_with_the_fields_it_needs());
        let _ = self.write_report();
        records
    }

    /// The buttons a frame draws, in the order it drew them.
    fn drawn_buttons(frame: &UiFrame) -> Vec<ButtonId> {
        let mut out: Vec<ButtonId> = Vec::new();
        for hit in &frame.hits {
            if let HitId::Button(id) = hit.id {
                if !out.contains(&id) {
                    out.push(id);
                }
            }
        }
        out
    }

    /// Close a dialog the way the operator would, so the next press starts from
    /// the same state a mouse would find. Without this a dialog left open by one
    /// button makes every later press modal-blind: the sweep would keep
    /// "passing" while silently no longer reaching the buttons it claims to.
    fn close_dialog(&mut self) {
        if self.app.dialog().is_some() {
            activate(&mut self.app, HitId::Button(ButtonId::DialogCancel));
        }
    }

    /// Click `area`'s tab, then its first row if it has one, so a later press is
    /// against the state a mouse could reach. Returns why it could not.
    fn go_to_area_with_a_row(&mut self, area: Area) -> Result<(), String> {
        self.close_dialog();
        let frame = self.frame();
        let Some((x, y)) = self.centre(&frame, HitId::Tab(area)) else {
            return Err(format!("no {} tab hit", area.name()));
        };
        self.click(x, y, &format!("12-{}-tab", area.name()));
        let frame = self.frame();
        if frame.hits.iter().any(|hit| matches!(hit.id, HitId::Row { .. })) {
            let Some((x, y)) = self.centre(&frame, HitId::Row { index: 0 }) else {
                return Err(format!("no first-row hit in {}", area.name()));
            };
            self.click(x, y, &format!("12-{}-row", area.name()));
        }
        Ok(())
    }

    /// The confirm dialog, driven the way a mouse would: open it, cancel it,
    /// then open it again and submit it. A confirm has no fields, so OK must
    /// CLOSE it and send the removal, not refuse it. Returns the number of
    /// dialogs opened.
    fn drive_confirm(&mut self) -> Result<usize, String> {
        self.go_to_area_with_a_row(Area::Accounts)?;
        let rows_before = self.app.console().rows().len();
        let commands_before = self.app.commands_sent();
        self.press_as_clicked(ButtonId::RemoveAccount)?;
        match self.app.dialog().map(|d| d.title.clone()) {
            Some(title) if title.starts_with("Remove account") => {}
            other => return Err(format!("the button opened {other:?}")),
        }
        activate(&mut self.app, HitId::Button(ButtonId::DialogCancel));
        if self.app.dialog().is_some() {
            return Err("Cancel left the dialog open".to_string());
        }
        if self.app.console().rows().len() != rows_before {
            return Err("Cancel removed the row".to_string());
        }
        self.press_as_clicked(ButtonId::RemoveAccount)?;
        activate(&mut self.app, HitId::Button(ButtonId::DialogOk));
        if self.app.dialog().is_some() {
            return Err("OK refused a dialog that has nothing to fill in".to_string());
        }
        if self.app.commands_sent() == commands_before {
            return Err("OK closed the dialog and sent nothing".to_string());
        }
        Ok(1)
    }

    /// Press `id` the way a mouse would: resolve the centre of its hit rect
    /// against the frame the console is showing, and activate what that
    /// resolves to. A hit rect whose centre resolves to a different hit is a
    /// button the operator cannot actually click, so it is refused rather than
    /// pressed blind.
    fn press_as_clicked(&mut self, id: ButtonId) -> Result<(), String> {
        let frame = self.frame();
        let Some((x, y)) = self.centre(&frame, HitId::Button(id)) else {
            return Err(format!("{id:?}: no hit rect in the frame"));
        };
        let resolved = hit_at(&frame, x, y);
        if resolved != Some(HitId::Button(id)) {
            return Err(format!(
                "{id:?}: its centre ({x}, {y}) resolves to {resolved:?}"
            ));
        }
        match resolve_click(&mut self.app, x, y) {
            Some(UiCommand::Hit(hit)) => {
                activate(&mut self.app, hit);
                Ok(())
            }
            other => Err(format!("{id:?}: a click at ({x}, {y}) resolved to {other:?}")),
        }
    }

    // ---- 1. Open on the right frame ------------------------------------
    /// Drive EVERY button in EVERY area, in BOTH states, and assert none of them is
    /// silent.
    ///
    /// Why this step exists: the operator reported the console as "VERY buggy",
    /// and the reason it felt that way is not a layout defect - it is that SIX of
    /// the EIGHT row-requiring buttons did nothing at all when no row was
    /// selected. No dialog, no request, no status change, no log line. A control
    /// that cannot answer for itself is indistinguishable from a broken one, and
    /// the operator is right to call it broken.
    ///
    /// Two of the eight (`SetProvider`, `EditServer`) already said
    /// "select a row first"; the other six returned in silence. That asymmetry is
    /// what let it ship: the code reads as a guard clause in eight places, when
    /// only two of them are a guard and six are a dead end.
    ///
    /// So this step does not check that a button OPENS A DIALOG. It checks that
    /// EVERY button, pressed with NOTHING selected, says something. That is the
    /// property that makes the console feel alive, and it is the one that was
    /// missing. Then it presses each again with a row selected and checks that
    /// the console changed in either direction - a dialog opened, a command went
    /// out, or a log line was written. Silence is the failure in both runs.
    ///
    /// "Nothing selected" is an EMPTY LIST, because `selected_row` answers the
    /// first row whenever the area has one - there is no other state in which
    /// the console has no row to act on.
    fn step_every_button_in_every_area_is_alive(&mut self) -> StepRecord {
        let mut step = Step::new(11, "every button in every area answers when pressed");
        step.drove(
            "walked all 4 areas twice - once with the area's list empty, once with a \
             row selected - pressing every button the frame draws",
        );

        let mut silent: Vec<String> = Vec::new();
        let mut inert_with_row: Vec<String> = Vec::new();
        let mut not_drawn: Vec<String> = Vec::new();
        let mut unreachable: Vec<String> = Vec::new();
        let mut offered_total = 0usize;
        let mut presses_without_rows = 0usize;
        let mut presses_with_row = 0usize;

        for area in Area::ALL {
            // Arrive with no dialog open. A dialog is modal, so a tab click behind
            // one never lands - the sweep would silently stop reaching the next
            // area while still reporting success.
            self.close_dialog();
            let frame = self.frame();
            let Some((x, y)) = self.centre(&frame, HitId::Tab(area)) else {
                step.check(
                    &format!("the {} tab is on screen", area.name()),
                    false,
                    "no tab hit".to_string(),
                );
                continue;
            };
            self.click(x, y, &format!("11-{}-tab", area.name()));

            // ---- run 1: the area has no rows at all ----
            // `Console::selected_row` answers the first row whenever the area has
            // one, so "nothing selected" is only reachable with an empty list.
            // Clearing it is what makes this run mean what its words say.
            let saved = self
                .app
                .console()
                .by_area
                .get(&area)
                .cloned()
                .unwrap_or_default();
            self.app.console_mut().set_rows(area, Vec::new());
            let frame = self.frame();
            let offered = ButtonId::for_area(area, None);
            offered_total += offered.len();
            let drawn = Self::drawn_buttons(&frame);
            if drawn != offered {
                not_drawn.push(format!(
                    "{}/no rows: offered {offered:?}, drawn {drawn:?}",
                    area.name()
                ));
            }
            for id in &drawn {
                presses_without_rows += 1;
                let before = self.observable();
                if let Err(why) = self.press_as_clicked(*id) {
                    unreachable.push(format!("{}/{}", area.name(), why));
                    continue;
                }
                if self.observable() == before {
                    silent.push(format!(
                        "{}/{} pressed with no rows said nothing",
                        area.name(),
                        id.label()
                    ));
                }
                self.close_dialog();
            }
            self.app.console_mut().set_rows(area, saved);

            // ---- run 2: a row selected. Each must DO something. ----
            let frame = self.frame();
            if let Some((x, y)) = self.centre(&frame, HitId::Row { index: 0 }) {
                self.click(x, y, &format!("11-{}-row", area.name()));
            }
            let frame = self.frame();
            let offered = ButtonId::for_area(area, self.app.console().selected_row());
            offered_total += offered.len();
            let drawn = Self::drawn_buttons(&frame);
            if drawn != offered {
                not_drawn.push(format!(
                    "{}/row: offered {offered:?}, drawn {drawn:?}",
                    area.name()
                ));
            }
            for id in &drawn {
                // Close any dialog the previous button left open, so "did
                // something" is about THIS press and not an earlier one.
                self.close_dialog();
                presses_with_row += 1;
                let before = self.observable();
                if let Err(why) = self.press_as_clicked(*id) {
                    unreachable.push(format!("{}/{}", area.name(), why));
                    continue;
                }
                if self.observable() == before {
                    inert_with_row.push(format!("{}/{}", area.name(), id.label()));
                }
            }
            self.close_dialog();
        }

        step.check(
            &format!("all {presses_without_rows} buttons drawn with no rows say something"),
            silent.is_empty(),
            if silent.is_empty() {
                "every button answered".to_string()
            } else {
                format!(
                    "{} of {} were silent: {}",
                    silent.len(),
                    presses_without_rows,
                    silent.join(" | ")
                )
            },
        );
        step.check(
            "no button is inert once a row is selected",
            inert_with_row.is_empty(),
            if inert_with_row.is_empty() {
                "every button did something with a row selected".to_string()
            } else {
                format!("inert: {}", inert_with_row.join(", "))
            },
        );
        // Every button the console OFFERS must be drawn and swept. A hit map that
        // quietly loses one is a sweep that stops asserting without failing.
        step.check(
            "every area draws exactly the buttons it offers",
            not_drawn.is_empty(),
            if not_drawn.is_empty() {
                "all four areas, both states".to_string()
            } else {
                not_drawn.join(" | ")
            },
        );
        // And each drawn button must be reachable at the centre of its own rect:
        // a hit rect that resolves to a neighbour is a button nobody can click.
        step.check(
            "every button's centre resolves to that button",
            unreachable.is_empty(),
            if unreachable.is_empty() {
                "every hit rect is its own".to_string()
            } else {
                unreachable.join(" | ")
            },
        );
        step.measure("buttons offered", offered_total.to_string());
        step.measure("button presses with no rows", presses_without_rows.to_string());
        step.measure("button presses with a row", presses_with_row.to_string());
        step.measure("silent with no rows", silent.len().to_string());
        step.measure("inert with a row selected", inert_with_row.len().to_string());
        self.finish(step)
    }

    /// Open EVERY dialog the console can open, and check each one is whole.
    ///
    /// Step 11 proves a button ANSWERS. This proves the answer is a usable
    /// dialog: titled, with the fields that kind needs, and refusing to submit
    /// when they are empty. A dialog that opens with no fields, or a submit that
    /// closes on empty input and sends nothing, is the same dead-control problem
    /// one layer down - the operator sees motion and gets no result.
    ///
    /// The submit check is the important half: `submit_dialog` is the ONLY place
    /// a credential field is read and handed to the request, and a validation
    /// that let an empty username through would mint an account with no name.
    fn step_every_dialog_opens_with_the_fields_it_needs(&mut self) -> StepRecord {
        let mut step = Step::new(12, "every dialog opens whole and refuses to submit empty");
        step.drove("opened all 7 dialog kinds through the buttons that open them, and pressed OK with every field empty");

        // One dialog kind, and how it must behave when it opens.
        struct Case {
            label: &'static str,
            area: Area,
            button: ButtonId,
            /// The fields it must carry. Every list is the fields that kind
            /// actually needs: an empty one would let a dialog regress to no
            /// fields at all and still pass.
            fields: Vec<&'static str>,
            /// Whether OK on the dialog AS IT OPENS must be refused because the
            /// fields are empty - or whether it is a real submit, because the
            /// dialog pre-fills from the selected row.
            refuses_empty: bool,
        }
        let cases = vec![
            Case { label: "New account", area: Area::Accounts, button: ButtonId::NewAccount, fields: vec!["username", "role", "password"], refuses_empty: true },
            Case { label: "Set provider", area: Area::Accounts, button: ButtonId::SetProvider, fields: vec!["api base", "model", "api key"], refuses_empty: true },
            Case { label: "Invite", area: Area::Invitations, button: ButtonId::Invite, fields: vec!["name", "role", "uses", "scope"], refuses_empty: true },
            Case { label: "Add server", area: Area::Servers, button: ButtonId::AddServer, fields: vec!["name", "url"], refuses_empty: true },
            // The one dialog that opens FILLED: its OK is a submit, not an
            // empty one, so it is checked for going through rather than for
            // being refused.
            Case { label: "Edit server", area: Area::Servers, button: ButtonId::EditServer, fields: vec!["name", "url"], refuses_empty: false },
            Case { label: "Set install-wide provider", area: Area::Providers, button: ButtonId::SetInstallProvider, fields: vec!["api base", "model", "api key"], refuses_empty: true },
        ];

        let mut broken: Vec<String> = Vec::new();
        let mut opened_count = 0usize;

        for case in &cases {
            let Case { label, area, button, fields, refuses_empty } = case;
            // Each dialog is driven from the area that draws its button, with a
            // row selected where the button needs one: the route a mouse would
            // take, not `activate` on a button that is not on screen.
            if let Err(why) = self.go_to_area_with_a_row(*area) {
                broken.push(format!("{label}: {why}"));
                continue;
            }
            let before = self.observable();
            if let Err(why) = self.press_as_clicked(*button) {
                broken.push(format!("{label}: {why}"));
                continue;
            }
            let Some(d) = self.app.dialog() else {
                broken.push(format!("{label}: the button opened no dialog"));
                continue;
            };
            opened_count += 1;
            if d.title.trim().is_empty() {
                broken.push(format!("{label}: the dialog has no title"));
            }
            let have: Vec<String> = d.fields.iter().map(|f| f.label.to_string()).collect();
            for want in fields {
                if !have.iter().any(|h| h == want) {
                    broken.push(format!("{label}: missing the '{want}' field (has {have:?})"));
                }
            }
            // A credential field must be flagged as one, or it renders.
            if let Some(key) = d.fields.iter().find(|f| f.label == "api key") {
                if !key.secret {
                    broken.push(format!("{label}: the 'api key' field is not marked secret"));
                }
            }
            if let Some(pw) = d.fields.iter().find(|f| f.label == "password") {
                if !pw.secret {
                    broken.push(format!("{label}: the 'password' field is not marked secret"));
                }
            }
            if self.observable() == before {
                broken.push(format!("{label}: opening it changed nothing observable"));
            }
            let log_before = self.app.console().log_tail(1).join("\n");
            // The status too: it usually still carries the row click from
            // before the dialog opened, so "not empty" is not the same
            // question as "did the refusal say anything".
            let status_before = self.app.console().status.clone();
            let commands_before = self.app.commands_sent();
            activate(&mut self.app, HitId::Button(ButtonId::DialogOk));
            if *refuses_empty {
                if self.app.dialog().is_none() {
                    broken.push(format!("{label}: an empty submit closed the dialog instead of refusing"));
                } else if self.app.console().log_tail(1).join("\n") == log_before
                    && self.app.console().status == status_before
                {
                    broken.push(format!("{label}: an empty submit was refused silently"));
                }
            } else if self.app.dialog().is_some() {
                broken.push(format!("{label}: OK refused a dialog that opened with values"));
            } else if self.app.commands_sent() == commands_before {
                broken.push(format!("{label}: OK closed the dialog and sent nothing"));
            }
            if self.app.dialog().is_some() {
                activate(&mut self.app, HitId::Button(ButtonId::DialogCancel));
                if self.app.dialog().is_some() {
                    broken.push(format!("{label}: Cancel left the dialog open"));
                }
            }
        }

        // ---- the seventh kind: a confirm -----------------------------------
        // It is the one dialog with NO fields, so the "refuses an empty submit"
        // rule above must not be applied to it: OK is SUPPOSED to close it and
        // send the removal.
        match self.drive_confirm() {
            Ok(opened) => opened_count += opened,
            Err(why) => broken.push(format!("Confirm remove: {why}")),
        }

        step.check(
            "every dialog kind opens whole and refuses to submit empty",
            broken.is_empty(),
            if broken.is_empty() {
                "every dialog opened, titled, with its fields, and refused empty".to_string()
            } else {
                broken.join(" | ")
            },
        );
        step.measure("dialogs opened", opened_count.to_string());
        step.measure("dialog defects", broken.len().to_string());
        self.finish(step)
    }

    /// Every observable effect a button press can have, as one comparable value.
    ///
    /// The first version of this compared only the status line and the log, and
    /// reported five buttons as silent that were not: they opened a dialog, or
    /// handed a command to the HTTP thread, and neither of those writes to the
    /// status line or the log. A check that misses the two most common ways a
    /// button can be alive is worse than no check, because it sends the next
    /// reader to fix code that already worked.
    ///
    /// So the comparison is: did a dialog open, did the frame's own text change,
    /// did the console's log change, or did a command go out. If none of the
    /// four, the press had no effect the operator could perceive.
    fn observable(&self) -> String {
        let frame = self.frame();
        let status = frame.lines.last().map(|l| l.text.clone()).unwrap_or_default();
        let lines: Vec<String> = frame.lines.iter().map(|l| l.text.clone()).collect();
        let log = self.app.console().log_tail(8).join("\n");
        let dialog = self.app.dialog().map(|d| d.kind.short_title().to_string()).unwrap_or_default();
        format!(
            "dialog={dialog}|commands={}|status={status}|log={log}|lines={:#?}",
            self.app.commands_sent(),
            lines
        )
    }

    fn step_open_on_the_right_frame(&mut self) -> StepRecord {
        let mut step = Step::new(1, "open on the right frame");
        step.drove("no rows at all, the console's own first frame");
        self.capture("01-empty");
        // The `LineKind::Selected` fill, on the very first frame, before anything
        // has been selected. Measured here and remembered, because step 10's
        // "zero before it" is a claim about exactly this frame. The active tab
        // used to share this colour, which is why it was once non-zero; it has
        // its own `LineKind::ActiveTab` now, so this is the count step 10 pins
        // at zero.
        let before = self.painter.count_rgb(SELECTED_FILL_RGBA);
        let before_box = self.painter.bbox_of_rgb(SELECTED_FILL_RGBA);
        self.first_frame_fill = Some((before, before_box));
        step.measure(
            "selected fill pixels, before any row",
            format!(
                "{before} pixels, box {:?}",
                before_box.map(|b| format!("left {} top {} right {} bottom {}", b[0], b[1], b[2], b[3]))
            ),
        );
        self.seed_all_areas();
        step.drove("seeded all four areas, then captured the first frame");
        self.capture("02-open");
        let card = self.painter.count_rgb(CARD_RGBA);
        let white = self.painter.count_rgb([0xff, 0xff, 0xff]);
        let pixels = self.painter.pixel_count();
        step.measure(
            "card pixels",
            format!("{card} of {pixels} ({}%)", card * 100 / pixels.max(1)),
        );
        step.measure("white pixels", white.to_string());
        step.measure("transparent pixels", self.transparent().to_string());
        step.check(
            "the first frame is the card colour, not white",
            card * 2 > pixels && white * 20 < pixels,
            format!("card {card}, white {white}, of {pixels}"),
        );
        step.check(
            "zero transparent pixels",
            self.transparent() == 0,
            format!("{} transparent", self.transparent()),
        );
        // The empty console says so, in words, rather than drawing nothing.
        let frame = self.frame();
        let list = UiHarness::lines_in(&frame, Column::List);
        step.check(
            "the list column holds the accounts area's rows",
            list.len() == 3 && list[0].text.contains("alice"),
            format!("{} list lines: {:?}", list.len(), list.first().map(|l| l.text.clone())),
        );
        self.finish(step)
    }

    // ---- 2. Every area lists -------------------------------------------
    fn step_every_area_lists(&mut self) -> StepRecord {
        let mut step = Step::new(2, "every area lists");
        let mut seen_detail: Vec<Vec<String>> = Vec::new();
        let mut area_ok = true;
        let mut detail_changed = false;
        let mut what = String::new();
        for area in Area::ALL {
            let frame = self.frame();
            let Some((x, y)) = self.centre(&frame, HitId::Tab(area)) else {
                area_ok = false;
                what = format!("no tab hit for {area:?}");
                break;
            };
            let rows = self.app.console().by_area.get(&area).cloned().unwrap_or_default();
            self.click(x, y, &format!("03-{}", area.name()));
            let frame = self.frame();
            let list = UiHarness::lines_in(&frame, Column::List);
            let labels: Vec<String> = rows.iter().map(|row| row.label.clone()).collect();
            let missing: Vec<String> = labels
                .iter()
                .filter(|label| {
                    let head: String = label.chars().take(6).collect();
                    !list.iter().any(|line| line.text.contains(&head))
                })
                .cloned()
                .collect();
            if !missing.is_empty() || list.len() != rows.len() {
                area_ok = false;
                what = format!(
                    "{area:?}: {} rows, {} list lines, missing {missing:?}",
                    rows.len(),
                    list.len()
                );
            }
            let detail: Vec<String> = UiHarness::lines_in(&frame, Column::Detail)
                .iter()
                .map(|line| line.text.clone())
                .collect();
            if !seen_detail.is_empty() && *seen_detail.last().expect("one already") != detail {
                detail_changed = true;
            }
            seen_detail.push(detail);
        }
        step.drove("clicked each of the four tabs, capturing each");
        step.check(
            "each area's list column holds that area's rows by their labels",
            area_ok,
            if what.is_empty() {
                "all four".to_string()
            } else {
                what
            },
        );
        step.check(
            "the detail column changes with the area",
            detail_changed,
            format!("{} areas captured, {} distinct detail columns", seen_detail.len(), {
                let mut unique = seen_detail.clone();
                unique.sort();
                unique.dedup();
                unique.len()
            }),
        );
        self.finish(step)
    }

    // ---- 3. Clicking a row selects it -----------------------------------
    fn step_clicking_a_row_selects_it(&mut self) -> StepRecord {
        let mut step = Step::new(3, "clicking a row selects it");
        step.drove("clicked the accounts tab, then row 2 of the accounts area");
        let frame = self.frame();
        if let Some((x, y)) = self.centre(&frame, HitId::Tab(Area::Accounts)) {
            self.click(x, y, "04-accounts-tab");
        }
        let frame = self.frame();
        let Some((x, y)) = self.centre(&frame, HitId::Row { index: 1 }) else {
            step.check("row 2 is on screen", false, "no hit for row 1".to_string());
            return self.finish(step);
        };
        self.click(x, y, "05-row-2");
        let frame = self.frame();
        let status = frame
            .lines
            .last()
            .map(|line| line.text.clone())
            .unwrap_or_default();
        let detail = UiHarness::lines_in(&frame, Column::Detail);
        let row = self.app.console().rows().get(1).cloned();
        let mut shown_ok = true;
        let mut detail_what = String::new();
        if let Some(row) = &row {
            for (key, value) in &row.fields {
                let head: String = value.chars().take(6).collect();
                let found = detail.iter().any(|line| {
                    line.text.contains(key.as_str())
                        && (head.is_empty() || line.text.contains(&head) || head == "*")
                });
                if !found {
                    shown_ok = false;
                    detail_what = format!("{key}: {value} is not in the detail column");
                }
            }
        }
        step.check(
            "the detail column shows row 2's fields",
            shown_ok,
            detail_what,
        );
        step.check(
            "the status line names the row",
            status.contains("row 2 of"),
            status.clone(),
        );
        step.measure(
            "selected fill pixels",
            self.painter.count_rgb(SELECTED_FILL_RGBA).to_string(),
        );
        self.finish(step)
    }

    // ---- 4. Clicking a button opens its dialog --------------------------
    fn step_clicking_a_button_opens_its_dialog(&mut self) -> StepRecord {
        let mut step = Step::new(4, "clicking a button opens its dialog");
        step.drove("clicked [ New account ]");
        let frame = self.frame();
        let Some((x, y)) = self.centre(&frame, HitId::Button(ButtonId::NewAccount)) else {
            step.check("the New account button is on screen", false, "no hit".to_string());
            return self.finish(step);
        };
        self.click(x, y, "06-new-account");
        let frame = self.frame();
        step.check(
            "the dialog's title is in the frame",
            frame.dialog_title.as_deref() == Some("New account"),
            format!("{:?}", frame.dialog_title),
        );
        let dialog_lines = UiHarness::lines_in(&frame, Column::Dialog);
        let titles: Vec<String> = dialog_lines.iter().map(|l| l.text.clone()).collect();
        for field in ["username", "role", "password"] {
            step.check(
                &format!("the dialog has its {field} field"),
                titles.iter().any(|text| text.contains(field)),
                format!("{:?}", titles),
            );
        }
        // Non-empty as well as all-dim: an empty column set would make `all`
        // true while proving nothing.
        let background: Vec<&FrameLine> = UiHarness::lines_in(&frame, Column::Detail)
            .into_iter()
            .chain(UiHarness::lines_in(&frame, Column::Actions))
            .chain(UiHarness::lines_in(&frame, Column::Bottom))
            .collect();
        step.check(
            "the background is dimmed while the dialog is open",
            !background.is_empty() && background.iter().all(|line| line.kind == LineKind::Dim),
            format!(
                "{} detail/action/bottom lines, not all LineKind::Dim",
                background.len()
            ),
        );
        self.finish(step)
    }

    // ---- 5. Typing into a field ----------------------------------------
    fn step_typing_into_a_field(&mut self) -> StepRecord {
        let mut step = Step::new(5, "typing into a field");
        step.drove("typed \"alice\" into the username field, then Backspace five times");
        self.type_text("alice", "07-typed");
        // The FIELD's own drawn line, not the whole frame: the list column behind
        // the dialog still names the account rows, and a check that read the
        // whole frame would be a check that never fails.
        let typed = self.field_values();
        step.check(
            "the characters are in the field's drawn line",
            typed.iter().any(|line| line.contains("alice")),
            format!("{typed:?}"),
        );
        for _ in 0..5 {
            self.app.handle_key(None, Some(NamedKey::Backspace));
        }
        self.capture("08-backspaced");
        let cleared = self.field_values();
        step.check(
            "the characters are gone again",
            !cleared.iter().any(|line| line.contains("alice")),
            format!("{cleared:?}"),
        );
        self.finish(step)
    }

    /// The drawn value line of every field of the open dialog, which is the only
    /// place the console shows what an operator typed.
    fn field_values(&self) -> Vec<String> {
        UiHarness::lines_in(&self.frame(), Column::Dialog)
            .iter()
            .filter(|line| line.text.starts_with("[ ") || line.text.starts_with("[_"))
            .map(|line| line.text.clone())
            .collect()
    }

    // ---- 6. A secret field never shows its key --------------------------
    fn step_a_secret_field_never_shows_its_key(&mut self) -> StepRecord {
        let mut step = Step::new(6, "a secret field never shows its key");
        // Step 5 left the new-account dialog open, and a dialog answers a click
        // before anything behind it does - so it is closed here, the same way
        // the operator would. The Providers area's install-wide dialog is the
        // one with an api key field.
        step.drove("Escape, the providers tab, [ Set install-wide ], its api key field, then the key");
        self.app.handle_key(None, Some(NamedKey::Escape));
        let frame = self.frame();
        let Some((x, y)) = self.centre(&frame, HitId::Tab(Area::Providers)) else {
            step.check("the providers tab is on screen", false, "no hit".to_string());
            return self.finish(step);
        };
        self.click(x, y, "09-providers");
        let frame = self.frame();
        let Some((x, y)) = self.centre(&frame, HitId::Button(ButtonId::SetInstallProvider)) else {
            step.check(
                "the install-wide button is on screen",
                false,
                "no hit".to_string(),
            );
            return self.finish(step);
        };
        self.click(x, y, "10-install-dialog");
        // The api key field is the third one; clicking it is the same route the
        // mouse takes.
        let frame = self.frame();
        let Some((x, y)) = self.centre(&frame, HitId::Field { index: 2 }) else {
            step.check("the api key field is on screen", false, "no hit".to_string());
            return self.finish(step);
        };
        self.click(x, y, "11-api-key-field");
        self.type_text(SECRET_KEY, "12-key-typed");
        let frame = self.frame();
        let words = frame_text(&frame);
        let value_line = UiHarness::lines_in(&frame, Column::Dialog)
            .iter()
            .find(|line| line.text.contains(']') && line.text.contains('*'))
            .map(|line| line.text.clone())
            .unwrap_or_default();
        let stars = value_line.chars().filter(|c| *c == '*').count();
        step.check(
            "the api key field draws one star per character and nothing else",
            stars == SECRET_KEY.chars().count()
                && value_line
                    .chars()
                    .all(|c| c == '*' || c == '_' || c == '[' || c == ']' || c == ' '),
            format!("{value_line:?} ({} stars of {})", stars, SECRET_KEY.chars().count()),
        );
        // No two characters of the key appear together anywhere in the frame or
        // in the transcript of everything drawn so far.
        let mut leak = String::new();
        let key = SECRET_KEY;
        for window in key.as_bytes().windows(2) {
            let pair = String::from_utf8_lossy(window).to_string();
            if words.contains(&pair) {
                leak = pair;
                break;
            }
        }
        let transcript_text = self.transcript.join("\n");
        if leak.is_empty() {
            for window in key.as_bytes().windows(2) {
                let pair = String::from_utf8_lossy(window).to_string();
                if transcript_text.contains(&pair) {
                    leak = pair;
                    break;
                }
            }
        }
        step.check(
            "no two characters of the key appear anywhere in the frame or the transcript",
            leak.is_empty(),
            if leak.is_empty() {
                "nothing".to_string()
            } else {
                format!("{leak:?} appears")
            },
        );
        let characters_present: Vec<char> = key
            .chars()
            .filter(|c| words.contains(*c) || transcript_text.contains(*c))
            .collect();
        step.measure(
            "single key characters that also occur in the console's own text",
            format!("{characters_present:?}"),
        );
        self.finish(step)
    }

    // ---- 7. Escape closes the dialog ------------------------------------
    fn step_escape_closes_the_dialog(&mut self) -> StepRecord {
        let mut step = Step::new(7, "escape closes the dialog");
        step.drove("pressed Escape");
        self.key("Escape", "13-escape");
        let frame = self.frame();
        step.check(
            "the dialog is gone",
            self.app.dialog().is_none() && frame.dialog_title.is_none(),
            format!("dialog = {:?}", self.app.dialog().map(|d| d.title.clone())),
        );
        step.check(
            "no dialog lines are drawn",
            UiHarness::lines_in(&frame, Column::Dialog).is_empty(),
            format!("{} dialog lines", UiHarness::lines_in(&frame, Column::Dialog).len()),
        );
        step.check(
            "the focus is back on the list",
            self.app.focus() == Focus::List,
            format!("{:?}", self.app.focus()),
        );
        self.finish(step)
    }

    // ---- 8. Every focusable thing is reachable by keyboard ---------------
    fn step_every_focusable_thing_is_reachable(&mut self) -> StepRecord {
        let mut step = Step::new(8, "every focusable thing is reachable by keyboard");
        // The ring's list entry is the SELECTED row, not row 0. Establish a
        // non-zero selection and scroll so this walk proves the anchor follows
        // the selection: with the old row-0 anchor the focused row would not
        // even be drawn here, and Tab from the list would skip it.
        let rows = self.app.console().rows().len();
        if rows > 1 {
            self.app.console_mut().selected = 1;
            self.app.console_mut().scroll = 1;
        }
        let dialog = self.app.dialog().cloned();
        let selected = self.app.console().selected_index();
        let order = focus_order(
            selected,
            &ButtonId::for_area(
                self.app.console().area,
                self.app.console().selected_row(),
            ),
            dialog.as_ref(),
        );
        let ring_row = order
            .iter()
            .find(|id| matches!(id, HitId::Row { .. }))
            .copied();
        step.check(
            "the ring's list entry is the selected row",
            ring_row == selected.map(|index| HitId::Row { index }),
            format!(
                "selected {:?}, ring {:?}",
                selected.map(|index| HitId::Row { index }),
                ring_row
            ),
        );
        let mut visited: Vec<HitId> = Vec::new();
        for index in 0..order.len() {
            self.key("Tab", &format!("14-tab-{index:02}"));
            if let Some(target) = self.app.focus_target() {
                visited.push(target);
            }
        }
        step.drove(&format!("pressed Tab {} times", order.len()));
        // A full cycle of Tab presses visits every focusable id exactly once:
        // the focus starts wherever the previous step left it, and N presses
        // walk the whole ring of N and come back to the start. What is asserted
        // is therefore that the SET visited is the set in `focus_order`, that
        // none was visited twice, and that every press moved it.
        let mut same = visited.len() == order.len();
        for id in &order {
            if !visited.iter().any(|seen| seen == id) {
                same = false;
            }
        }
        for (index, id) in visited.iter().enumerate() {
            if visited[index + 1..].iter().any(|seen| seen == id) {
                same = false;
            }
            if index > 0 && *id == visited[index - 1] {
                same = false;
            }
        }
        step.check(
            "Tab visits every focusable id exactly once and wraps",
            same,
            format!("focus_order of {}: {:?}, walked: {:?}", order.len(), order, visited),
        );
        // A ring target that is not in the frame's hit map is a ring nobody can
        // see: the list's entry is the selected row, which the list scrolls to
        // keep drawn. This is the assumption, asserted, not assumed.
        let frame = self.frame();
        let drawn: Vec<HitId> = frame.hits.iter().map(|hit| hit.id).collect();
        let missing: Vec<HitId> = visited
            .iter()
            .filter(|id| !drawn.contains(id))
            .cloned()
            .collect();
        step.check(
            "every focus target is drawn in the frame",
            missing.is_empty(),
            format!("not drawn: {missing:?}"),
        );
        step.measure("focus order length", order.len().to_string());
        step.measure("focus targets visited", visited.len().to_string());
        self.finish(step)
    }

    // ---- 9. A narrow window still tiles ---------------------------------
    fn step_a_narrow_window_still_tiles(&mut self) -> StepRecord {
        let mut step = Step::new(9, "a narrow window still tiles");
        step.drove("resized the window to 240x300 and captured");
        self.resize(240, 300);
        self.capture("15-narrow");
        let frame = self.frame();
        step.measure("transparent pixels", self.transparent().to_string());
        step.check(
            "no transparent pixels",
            self.transparent() == 0,
            format!("{} transparent", self.transparent()),
        );
        let last = frame.lines.last();
        step.check(
            "the status line is still the last line",
            last.map(|line| line.column) == Some(Column::Bottom),
            format!("{:?}", last.map(|line| format!("{:?}: {}", line.column, line.text))),
        );
        let status = last.map(|line| line.text.clone()).unwrap_or_default();
        // The hint is the one line `ui_frame` says must never be the part that
        // gets truncated. At 240 wide the status line's budget is 24 characters
        // and the hint is 25, so the fallback that was supposed to protect it
        // truncates it anyway - which is what this measures.
        let layout = ui_layout(240.0, 300.0);
        let budget = crate::tray::max_line_chars_for_width(layout.status.w as f64);
        step.measure("the status line", format!("{status:?}"));
        step.measure("the status line's budget", format!("{budget} characters"));
        step.measure(
            "the hint",
            format!("{} characters", HINT.chars().count()),
        );
        step.check(
            "the hint survives",
            status.ends_with(HINT),
            format!(
                "{status:?} on a {budget}-character budget, and the hint is {} \
                 characters: it either fits whole or it is not a promise",
                HINT.chars().count()
            ),
        );
        step.measure(
            "list column width",
            format!("{} (the window is 240 wide)", layout.list.w),
        );
        step.check(
            "the list column is cut to fit a narrow window",
            layout.list.w < LIST_W,
            format!("{} < {}", layout.list.w, LIST_W),
        );
        self.finish(step)
    }

    // ---- 10. The liveliest measurement ----------------------------------
    ///
    /// `Painter::count_rgb(SELECTED_FILL_RGBA)` - the `LineKind::Selected` fill -
    /// must be exactly one row's worth of pixels, `(LIST_W - SCROLLBAR_W) x
    /// CONSOLE_LINE_HEIGHT`, after step 3 has selected a row, and must be ZERO
    /// before it.
    ///
    /// Both halves once failed, and the measurements are what caught it:
    ///
    /// - **Not zero before.** The active TAB was drawn as `LineKind::Selected`
    ///   too, so its box carried the same fill from the first frame on. It has
    ///   its own `LineKind::ActiveTab` now.
    /// - **Not one row after.** `Painter::paint` built ONE shaping group out of
    ///   the whole list column and filled the group's rectangle when its FIRST
    ///   line was the selected row - so the ENTIRE column was filled with the
    ///   first row selected, and with any other row selected there was no
    ///   highlight at all. The painter fills per row now.
    ///
    /// The pixel COUNT is not asserted to be exactly one row, because the row's
    /// own glyphs are drawn over the fill. The bounding box is the structural
    /// fact, and it is measured in both selection positions.
    fn step_the_selected_row_fill_is_one_row_tall(&mut self) -> StepRecord {
        let mut step = Step::new(10, "the selected-row fill is one row tall");
        step.drove("resized back to 780x480, selected row 2 again, and measured the fill");
        // Back to the full-size window, on the accounts area, with a row
        // selected - exactly the state step 3 left the console in.
        self.resize(WINDOW_WIDTH as u32, WINDOW_HEIGHT as u32);
        self.app.console_mut().set_area(Area::Accounts);
        let frame = self.frame();
        let Some((x, y)) = self.centre(&frame, HitId::Row { index: 1 }) else {
            step.check("row 2 is on screen", false, "no hit".to_string());
            return self.finish(step);
        };
        self.click(x, y, "16-selected-row-fill");
        let frame = self.frame();
        let one_row = ((LIST_W - SCROLLBAR_W) * CONSOLE_LINE_HEIGHT) as usize;
        let after = self.painter.count_rgb(SELECTED_FILL_RGBA);
        let bbox = self.painter.bbox_of_rgb(SELECTED_FILL_RGBA);
        // The focus ring is drawn OVER the row's own edge, so the fill's box is
        // one ring inside the row on every side. The assertion is about the
        // ROW: fill plus ring is exactly one row, at the list's left edge.
        let ring = 1usize;
        let one_row_box = |b: [u32; 4]| {
            let w = b[2].saturating_sub(b[0]) + 1;
            let h = b[3].saturating_sub(b[1]) + 1;
            w as usize + ring * 2 == (LIST_W - SCROLLBAR_W) as usize
                && h as usize + ring * 2 == CONSOLE_LINE_HEIGHT as usize
                && b[0] as usize == ring
                && b[1] >= TAB_BAR_H as u32
        };
        step.measure("one row's worth", one_row.to_string());
        let (before, before_box) = self.first_frame_fill.unwrap_or((0, None));
        step.measure(
            "selected fill before anything is selected",
            format!(
                "{before} pixels, box {:?}",
                before_box
                    .map(|b| format!("left {} top {} right {} bottom {}", b[0], b[1], b[2], b[3]))
            ),
        );
        step.measure("selected fill after the click", after.to_string());
        step.measure(
            "selected fill bounding box",
            bbox.map(|b| format!("left {} top {} right {} bottom {}", b[0], b[1], b[2], b[3]))
                .unwrap_or_else(|| "none".to_string()),
        );
        step.measure(
            "selected fill bounding box area",
            bbox.map(|b| ((b[2] - b[0] + 1) * (b[3] - b[1] + 1)) as usize)
                .map(|n| n.to_string())
                .unwrap_or_else(|| "none".to_string()),
        );
        // The list column, as the frame builder emitted it: which line is
        // `LineKind::Selected`, and where it sits in the column's stack. This is
        // the part that answers WHY the pixels came out the way they did.
        step.measure(
            "the list column ui_frame emitted",
            format!("\n{}", column_transcript(&frame, Column::List)),
        );
        step.measure("the frame as it stands", self.painter.describe());
        step.check(
            "the selected fill is zero before anything is selected",
            before == 0,
            format!(
                "{before} pixels of the selected-row colour with no row selected. \
                 The active tab used to share this colour, which is why the \
                 assertion could not hold at all; it has its own kind now"
            ),
        );
        // The pixel count is deliberately NOT asserted to be exactly one row: the row's
        // own glyphs are drawn OVER the fill, so the count is one row minus the ink.
        // What is asserted is the box (one row tall, at the list's left edge) and
        // that the highlight is visible under its own text - the two things that
        // distinguish a correct highlight from the two defects this caught: a fill
        // that ran over the whole column, and a selected row with no highlight.
        // The bounding box is the structural fact, and it is the one that caught the
        // defect: the bug was a box 240x310 tall, not a miscount.
        let box_ok = bbox.is_some_and(one_row_box);
        step.check(
            "the selected fill's box is one row, at the list's left edge",
            box_ok,
            format!(
                "box {:?}, expected {} wide and {} tall inside the focus ring at the list's left edge",
                bbox.map(|b| format!(
                    "left {} top {} right {} bottom {}",
                    b[0], b[1], b[2], b[3]
                )),
                LIST_W - SCROLLBAR_W,
                CONSOLE_LINE_HEIGHT
            ),
        );
        // And the highlight is actually visible: the fill minus the ink over it must
        // still be most of a row, or the operator is looking for a highlight that is
        // not there.
        step.check(
            "the selected row is visibly highlighted",
            after * 100 >= one_row * 60,
            format!("{after} of {one_row} pixels survive under the row's own glyphs"),
        );
        // The same measurement with the FIRST row selected, which is the state
        // the console opens in and the state the live screenshot was taken in:
        // there the ENTIRE list column carries the fill, because the first line
        // of the list column's shaping group IS the selected row and the group
        // is filled as a whole.
        let layout = ui_layout(WINDOW_WIDTH, WINDOW_HEIGHT);
        let column_pixels =
            (layout.list.w as usize) * (layout.list.h as usize);
        if let Some((x, y)) = self.centre(&self.frame(), HitId::Row { index: 0 }) {
            self.click(x, y, "17-first-row-fill");
            let first = self.painter.count_rgb(SELECTED_FILL_RGBA);
            let first_box = self.painter.bbox_of_rgb(SELECTED_FILL_RGBA);
            step.measure(
                "selected fill with the FIRST row selected",
                format!(
                    "{first} pixels, box {:?}",
                    first_box
                        .map(|b| format!("left {} top {} right {} bottom {}", b[0], b[1], b[2], b[3]))
                ),
            );
            step.measure(
                "the whole list column's rectangle",
                format!(
                    "{}x{} = {column_pixels} pixels at x {} y {} w {} h {}",
                    layout.list.w as usize,
                    layout.list.h as usize,
                    layout.list.x as usize,
                    layout.list.y as usize,
                    layout.list.w as usize,
                    layout.list.h as usize,
                ),
            );
            step.check(
                "the selected fill is one row's worth when the first row is selected",
                first_box.is_some_and(one_row_box),
                format!(
                    "{first} pixels of {one_row} in a box {:?}, and the whole list \
                     column is {}x{}: the defect this once caught was a fill that ran \
                     over the entire column rather than the one selected row",
                    first_box.map(|b| format!(
                        "left {} top {} right {} bottom {}",
                        b[0], b[1], b[2], b[3]
                    )),
                    layout.list.w as usize,
                    layout.list.h as usize,
                ),
            );
            step.check(
                "the first row's highlight is visibly highlighted",
                first * 100 >= one_row * 60,
                format!("{first} of {one_row} pixels survive under the row's own glyphs"),
            );
            // And it is NOT the whole column, which is the actual defect.
            step.check(
                "the fill does not run over the whole list column",
                first < column_pixels,
                format!("{first} pixels of a column that holds {column_pixels}"),
            );
        }
        self.finish(step)
    }
}

// ---------------------------------------------------------------------------
// A PNG, written by hand
// ---------------------------------------------------------------------------

/// Write `pixels` as a REAL 8-bit RGBA PNG: signature, IHDR, one IDAT of zlib
/// stored blocks, IEND. No image crate, and no filter, because a console frame
/// is a screenshot and a filter is bytes nobody needs.
pub fn write_png(path: &Path, width: u32, height: u32, pixels: &[u8]) -> Result<(), String> {
    let want = (width as usize) * (height as usize) * 4;
    if pixels.len() != want {
        return Err(format!(
            "{}: {} bytes of pixels for a {width}x{height} frame",
            pixels.len(),
            want
        ));
    }
    let mut raw: Vec<u8> = Vec::with_capacity(want + height as usize);
    for row in 0..height as usize {
        // Filter type 0: None. One byte per scanline, then the row's RGBA.
        raw.push(0);
        raw.extend_from_slice(&pixels[row * (width as usize) * 4..(row + 1) * (width as usize) * 4]);
    }
    let mut out: Vec<u8> = Vec::with_capacity(raw.len() + 64);
    out.extend_from_slice(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
    let mut ihdr: Vec<u8> = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_chunk(&mut out, b"IHDR", &ihdr);
    let mut zlib: Vec<u8> = Vec::with_capacity(raw.len() + 16);
    // CMF: deflate, 32K window. FLG: check bits so the header is a multiple of 31.
    zlib.extend_from_slice(&[0x78, 0x01]);
    // Stored (uncompressed) deflate blocks, at most 65535 bytes each.
    let mut at = 0usize;
    while at < raw.len() {
        let len = (raw.len() - at).min(65535);
        let last = at + len >= raw.len();
        zlib.push(if last { 1 } else { 0 });
        zlib.extend_from_slice(&(len as u16).to_le_bytes());
        // NLEN is the one's complement of LEN, which is what a stored block
        // carries so a reader can tell it read the length the right way round.
        zlib.extend_from_slice(&(!(len as u16)).to_le_bytes());
        zlib.extend_from_slice(&raw[at..at + len]);
        at += len;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    push_chunk(&mut out, b"IDAT", &zlib);
    push_chunk(&mut out, b"IEND", &[]);
    fs::write(path, &out).map_err(|e| format!("{}: {e}", path.display()))
}

/// One PNG chunk: length, type, data, CRC over the type and the data.
fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_input = kind.to_vec();
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

/// The CRC-32 every PNG chunk carries, the polynomial 0xedb88320 one.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// The Adler-32 the zlib wrapper ends on.
fn adler32(bytes: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for byte in bytes {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

// ---------------------------------------------------------------------------
// The ASCII-art dump
// ---------------------------------------------------------------------------

/// The frame as ASCII art, about [`ART_COLUMNS`] columns wide, so it is
/// readable in a terminal or in a log file without opening an image.
///
/// Each cell is a block of pixels averaged to a luminance and mapped onto a
/// ramp; the cell is twice as tall as it is wide because a terminal character
/// is, and a frame drawn with the wrong aspect ratio is a frame that hides its
/// own shape.
pub fn ascii_art(pixels: &[u8], width: u32, height: u32) -> String {
    if width == 0 || height == 0 {
        return String::new();
    }
    let columns = ART_COLUMNS.min(width as usize).max(1);
    let cell_w = ((width as usize + columns - 1) / columns).max(1) as u32;
    let cell_h = (cell_w * 2).max(1);
    let mut out = String::new();
    let mut y = 0u32;
    while y < height {
        let mut line = String::new();
        let mut x = 0u32;
        while x < width {
            let mut total = 0u64;
            let mut count = 0u64;
            for row in y..(y + cell_h).min(height) {
                for col in x..(x + cell_w).min(width) {
                    let at = ((row * width + col) * 4) as usize;
                    let r = u64::from(pixels[at]);
                    let g = u64::from(pixels[at + 1]);
                    let b = u64::from(pixels[at + 2]);
                    // Rec. 601 luma, which is what a screenshot looks like.
                    total += (r * 299 + g * 587 + b * 114) / 1000;
                    count += 1;
                }
            }
            let luma = if count == 0 { 0 } else { total / count };
            let at = ((luma * (ART_RAMP.len() as u64 - 1)) / 255) as usize;
            line.push(ART_RAMP[at.min(ART_RAMP.len() - 1)] as char);
            x += cell_w;
        }
        out.push_str(&line);
        out.push('\n');
        y += cell_h;
    }
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tray::{Rect, BUTTON_FILL_RGBA, WINDOW_WIDTH};

    /// A directory of its own, so a test never writes where another one did.
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("harness-ui-harness-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a scratch directory in the temp dir");
        dir
    }

    #[test]
    fn the_painter_is_sized_and_paints_every_pixel() {
        let mut painter = Painter::new(8, 4, 1.0);
        assert_eq!(painter.width(), 8);
        assert_eq!(painter.height(), 4);
        assert_eq!(painter.pixels().len(), 8 * 4 * 4);
        assert_eq!(painter.pixel_count(), 32);
        // A frame with no lines at all: a dark card under every pixel, and not a
        // single transparent one. That is "paint fills every pixel".
        let blank = UiFrame {
            title: "test".to_string(),
            lines: Vec::new(),
            hits: Vec::new(),
            dialog_title: None,
        };
        painter.paint(&blank);
        assert_eq!(painter.count_rgb(CARD_RGBA), 32);
        assert!(painter.pixels().chunks_exact(4).all(|pixel| pixel[3] != 0));
        // A resize moves every size together, and a paint after it still fills
        // every pixel it now holds.
        painter.set_size(6, 5, 1.0);
        assert_eq!(painter.pixels().len(), 6 * 5 * 4);
        painter.paint(&blank);
        assert_eq!(painter.count_rgb(CARD_RGBA), 30);
        // A real console frame also fills every pixel: the glyphs are drawn OVER
        // the card rather than leaving holes in it, so the frame has no
        // transparent pixel and no unpainted one.
        let app = TrayApp::new_for_harness("http://127.0.0.1:9");
        let frame = ui_frame(&app, 8.0, 4.0);
        let mut sized = Painter::new(780, 480, 1.0);
        sized.paint(&frame);
        let opaque = sized.pixels().chunks_exact(4).filter(|p| p[3] != 0).count();
        assert_eq!(opaque, 780 * 480, "every pixel of a console frame is opaque");
        assert!(
            sized.count_rgb(CARD_RGBA) * 100 / (780 * 480) > 60,
            "the card is the background, not a minority of it"
        );
    }

    /// The console FOLLOWS the palette.
    ///
    /// The whole point of this wave: until now every colour in the console was a
    /// module-level literal, so the operator's theme choice reached
    /// `WorkspaceApp` and stopped. Changing the theme repainted the workspace
    /// and left the console exactly as dark as it always was.
    ///
    /// This is the assertion that it no longer does. The same frame is painted
    /// twice - once on the dark palette and once on the light one - and both the
    /// canvas and the ink must move with it. A painter that ignored `set_theme`
    /// would produce identical pixels both times, which is exactly the bug.
    #[test]
    fn the_console_paints_in_the_theme_it_is_given() {
        let frame = {
            let app = TrayApp::new_for_harness("http://127.0.0.1:9");
            ui_frame(&app, 780.0, 480.0)
        };
        let dark = crate::ui_infra::Theme::builtin(
            "dark",
            "Midnight",
            crate::ui_infra::ThemeTokens::DARK,
        );
        let light = crate::ui_infra::Theme::builtin(
            "light",
            "Daylight",
            crate::ui_infra::ThemeTokens::LIGHT,
        );
        let mut a = Painter::new(780, 480, 1.0);
        a.set_theme(dark.clone());
        a.paint(&frame);
        let mut b = Painter::new(780, 480, 1.0);
        b.set_theme(light.clone());
        b.paint(&frame);

        // The canvas is the theme's own card, in both directions: dark on dark,
        // and white on light. A painter that hardcoded a dark canvas would fail
        // the second half, which is the case that makes a light theme unusable.
        assert_eq!(
            a.count_rgb(crate::ui_infra::ThemeTokens::DARK.bg_card) > 0,
            true,
            "a dark theme paints its own card"
        );
        assert!(
            b.count_rgb(crate::ui_infra::ThemeTokens::LIGHT.bg_card)
                > 780 * 480 / 2,
            "a light theme's canvas is mostly its own white card, not a dark one"
        );

        // And the two frames are NOT the same pixels - otherwise the theme is
        // being ignored and this test proves nothing.
        assert_ne!(
            a.pixels(),
            b.pixels(),
            "a dark and a light palette must not paint the same frame"
        );

        // The default is dark, so an unpainted painter still starts there.
        let fresh = Painter::new(8, 4, 1.0);
        assert_eq!(fresh.theme().slug, "dark", "the default palette is dark");
        // And `set_theme` really did take: reading it back is the same value.
        assert_eq!(b.theme().slug, "light");
        assert_eq!(
            b.theme().tokens.bg_card,
            crate::ui_infra::ThemeTokens::LIGHT.bg_card
        );

        // A glass theme still paints its opaque card here: the console has no
        // compositor, so the honest mirror is the palette and the ink contract
        // (the test below measures the glass composite), not a fake frost.
        let mut c = Painter::new(780, 480, 1.0);
        c.set_theme(crate::ui_infra::Theme::by_name("slate-glass"));
        c.paint(&frame);
        assert!(
            c.count_rgb(crate::ui_infra::ThemeTokens::SLATE_GLASS.bg_card) > 780 * 480 / 2,
            "the console follows a glass theme's palette even without its blur"
        );
    }

    /// A font colour that would be invisible on the palette is not the palette's
    /// fault - it is the choice of token. The console's own log ink is the case:
    /// `accent_green` for a success and `accent_red` for a refusal, on both the
    /// dark and the light reading of the same theme family.
    /// The console is READABLE on every palette it can be given.
    ///
    /// The console's colours were private literals until this wave, so nobody
    /// ever had to answer the question "is this readable on the light theme?" -
    /// there was no light theme to be on. Now there is, and the answer has to be
    /// checked rather than assumed, because the failure it guards against is
    /// invisible in a unit test that only looks at one palette: body ink sitting
    /// on the console's own canvas, on all seven.
    ///
    /// The threshold is WCAG AA for body text, 4.5:1.
    #[test]
    fn the_console_ink_is_readable_on_every_builtin_palette() {
        /// sRGB relative luminance, per WCAG 2.x.
        fn lum(rgb: [u8; 3]) -> f64 {
            let f = |c: u8| {
                let s = f64::from(c) / 255.0;
                if s <= 0.03928 {
                    s / 12.92
                } else {
                    ((s + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * f(rgb[0]) + 0.7152 * f(rgb[1]) + 0.0722 * f(rgb[2])
        }
        fn ratio(a: [u8; 3], b: [u8; 3]) -> f64 {
            let (hi, lo) = if lum(a) > lum(b) { (lum(a), lum(b)) } else { (lum(b), lum(a)) };
            (hi + 0.05) / (lo + 0.05)
        }

        /// The canvas a theme really shows. Under `glass` the console's card is
        /// a translucent pane over the base, so the ink is measured against the
        /// worst composite rather than the nominal colour. The console itself
        /// has no compositor and paints the palette opaque - it mirrors what it
        /// can, and readability is the part that matters.
        fn effective_canvas(
            slug: &str,
            tokens: &crate::ui_infra::ThemeTokens,
            field: &str,
            flat: [u8; 3],
        ) -> [u8; 3] {
            let alpha = crate::ui_infra::builtin_design(slug)
                .surface_style
                .surface_alpha(field);
            if alpha >= 255 {
                return flat;
            }
            let a = f64::from(alpha) / 255.0;
            let over = |fg: u8, bg: u8| {
                (f64::from(fg) * a + f64::from(bg) * (1.0 - a)).round() as u8
            };
            [
                over(flat[0], tokens.bg_base[0]),
                over(flat[1], tokens.bg_base[1]),
                over(flat[2], tokens.bg_base[2]),
            ]
        }

        for (slug, label, tokens) in crate::ui_infra::BUILTIN_THEMES {
            let canvas = effective_canvas(slug, &tokens, "bg_card", tokens.bg_card);
            let checked = [
                ("body ink", tokens.text_primary),
                ("field labels", tokens.accent_green),
                ("field values", tokens.text_secondary),
                ("inactive tabs", tokens.text_muted),
                ("log success ink", tokens.accent_green),
                ("log failure ink", tokens.accent_red),
            ];
            for (what, ink) in checked {
                let r = ratio(canvas, ink);
                assert!(
                    r >= 4.5,
                    "theme {slug} ({label}): the console's {what} is only {r:.2}:1 \
                     on its own canvas - a light theme would make it unreadable"
                );
            }
            // And the SELECTED row: the accent fill with the palette's own
            // inverted ink on it, which is the pairing `text_dark` exists for.
            let row = ratio(tokens.accent_blue, tokens.text_dark);
            assert!(
                row >= 4.5,
                "theme {slug} ({label}): the selected row's label is only \
                 {row:.2}:1 on its own fill"
            );
        }

        // ---- and the same floor for the EXTENDED ink set ----
        // Every surface here paints from the canonical tokens plus the tint,
        // neutral and surface steps, and `Theme::css_variables()` emits only
        // the canonical 23 - so a theme's extended ink has to come from the
        // stylesheet. It does: the DERIVED INK rule in style.css derives it.
        // Dark and light hand-tune those names, so only the other five
        // builtins and every custom theme actually read the derivation - and a
        // custom theme is where an operator's own cream base meets it, so the
        // numbers below are what decides whether that theme ships readable.
        // The percentages are read out of the shipped CSS rather than restated
        // here, so a percentage changed there is the one this checks.
        fn derived_ink_pct(css: &str, token: &str) -> u8 {
            let needle = format!("--{token}: color-mix(in srgb, ");
            let start = css
                .find(&needle)
                .unwrap_or_else(|| panic!("`{token}` is not derived in style.css"));
            let decl = &css[start..];
            let decl = &decl[..decl.find(';').expect("the declaration ends")];
            let pct = decl
                .split_whitespace()
                .find_map(|t| t.trim_end_matches([',', ')', ';']).strip_suffix('%'))
                .expect("the mix percentage");
            pct.parse().expect("a percentage is a number")
        }

        // Mix two sRGB colours the way `color-mix(in srgb, a P%, b)` does: a
        // plain per-channel interpolation, which is all the CSS is doing.
        fn mix(a: [u8; 3], b: [u8; 3], pct: u8) -> [u8; 3] {
            let p = f64::from(pct) / 100.0;
            let q = 1.0 - p;
            [
                (f64::from(a[0]) * p + f64::from(b[0]) * q).round() as u8,
                (f64::from(a[1]) * p + f64::from(b[1]) * q).round() as u8,
                (f64::from(a[2]) * p + f64::from(b[2]) * q).round() as u8,
            ]
        }

        let css = include_str!("web/static/style.css");
        for (slug, label, tokens) in crate::ui_infra::BUILTIN_THEMES {
            // What a custom theme built on this palette would actually get.
            let ink = tokens.text_primary;
            let canvas = tokens.bg_base;
            let derived: Vec<(&str, [u8; 3])> = vec![
                // Ink on a subtle fill is the body ink itself.
                ("ink-white", ink),
                // The accent tints, each mixed toward the body ink.
                (
                    "accent-blue-300",
                    mix(tokens.accent_blue, ink, derived_ink_pct(css, "accent-blue-300")),
                ),
                (
                    "accent-blue-400",
                    mix(tokens.accent_blue, ink, derived_ink_pct(css, "accent-blue-400")),
                ),
                (
                    "accent-cyan-300",
                    mix(tokens.accent_cyan, ink, derived_ink_pct(css, "accent-cyan-300")),
                ),
                (
                    "accent-green-200",
                    mix(tokens.accent_green, ink, derived_ink_pct(css, "accent-green-200")),
                ),
                (
                    "accent-green-300",
                    mix(tokens.accent_green, ink, derived_ink_pct(css, "accent-green-300")),
                ),
                (
                    "accent-amber-200",
                    mix(tokens.accent_amber, ink, derived_ink_pct(css, "accent-amber-200")),
                ),
                (
                    "accent-amber-300",
                    mix(tokens.accent_amber, ink, derived_ink_pct(css, "accent-amber-300")),
                ),
                (
                    "accent-amber-400",
                    mix(tokens.accent_amber, ink, derived_ink_pct(css, "accent-amber-400")),
                ),
                (
                    "accent-red-300",
                    mix(tokens.accent_red, ink, derived_ink_pct(css, "accent-red-300")),
                ),
                (
                    "accent-red-400",
                    mix(tokens.accent_red, ink, derived_ink_pct(css, "accent-red-400")),
                ),
                (
                    "accent-purple-300",
                    mix(tokens.accent_purple, ink, derived_ink_pct(css, "accent-purple-300")),
                ),
                // The neutral ladder, each rung walked back toward the base.
                (
                    "neutral-light",
                    mix(ink, canvas, derived_ink_pct(css, "neutral-light")),
                ),
                (
                    "neutral-200",
                    mix(ink, canvas, derived_ink_pct(css, "neutral-200")),
                ),
                (
                    "neutral-300",
                    mix(ink, canvas, derived_ink_pct(css, "neutral-300")),
                ),
                (
                    "neutral-400",
                    mix(ink, canvas, derived_ink_pct(css, "neutral-400")),
                ),
                (
                    "neutral-500",
                    mix(ink, canvas, derived_ink_pct(css, "neutral-500")),
                ),
                (
                    "neutral-gray",
                    mix(ink, canvas, derived_ink_pct(css, "neutral-gray")),
                ),
            ];
            for (what, ink_rgb) in derived {
                let r = ratio(canvas, ink_rgb);
                assert!(
                    r >= 4.5,
                    "theme {slug} ({label}): the derived `{what}` is only {r:.2}:1 on its \
                     own base - a custom theme would ship unreadable text"
                );
            }
        }

        // And the dark default's canvas is what the capture consts promise, so a
        // capture that measures `CARD_RGBA` still measures the compositor.
        assert_eq!(
            crate::tray::CARD_RGBA,
            crate::ui_infra::ThemeTokens::DARK.bg_card
        );
    }

    #[test]
    fn the_painter_fills_a_hand_computed_rectangle_and_its_bbox_agrees() {
        // 400x400: the tab bar is 30 tall, the log starts at 260, so the action
        // row is the band 234..260 and the list column is 140 wide. A button
        // box at x 150, y 240, 120x18 is inside that band and inside the window,
        // and its label is EMPTY, so nothing is drawn over its fill and the
        // box is exactly the rectangle it was given.
        let mut painter = Painter::new(400, 400, 1.0);
        let frame = UiFrame {
            title: "test".to_string(),
            lines: vec![FrameLine {
                column: Column::Actions,
                text: String::new(),
                kind: LineKind::Button,
            }],
            hits: vec![crate::tray::Hit {
                rect: Rect {
                    x: 150.0,
                    y: 240.0,
                    w: 120.0,
                    h: 18.0,
                },
                id: HitId::Button(ButtonId::Refresh),
            }],
            dialog_title: None,
        };
        painter.paint(&frame);
        // Hand-computed: 120 wide by 18 tall.
        assert_eq!(painter.count_rgb(BUTTON_FILL_RGBA), 120 * 18);
        assert_eq!(
            painter.bbox_of_rgb(BUTTON_FILL_RGBA),
            Some([150, 240, 269, 257])
        );
        // Everything else is the card, and nothing is transparent.
        assert_eq!(painter.count_rgb(CARD_RGBA), 400 * 400 - 120 * 18);
        // count and bbox agree: the box's area is its pixel count.
        let bbox = painter.bbox_of_rgb(BUTTON_FILL_RGBA).expect("a box");
        let area = ((bbox[2] - bbox[0] + 1) * (bbox[3] - bbox[1] + 1)) as usize;
        assert_eq!(area, painter.count_rgb(BUTTON_FILL_RGBA));
        // A colour that is not in the frame has no box and no pixels.
        assert_eq!(painter.count_rgb([0xde, 0xad, 0xbe]), 0);
        assert_eq!(painter.bbox_of_rgb([0xde, 0xad, 0xbe]), None);
    }

    #[test]
    fn a_ui_harness_run_is_not_a_tray_request_the_headless_binaries_refuse() {
        // `--ui-harness` is headless BY DESIGN, so a headless half must answer it
        // rather than refusing it as if it were a tray request. `tray_requested`
        // itself is untouched: the harness flag is simply not a tray flag.
        let harness_run = vec!["harness".to_string(), "--ui-harness".to_string(), "out".to_string()];
        assert_eq!(crate::tray::headless_tray_refusal(&harness_run, None), None);
        assert!(!crate::tray::tray_requested(&harness_run, None));
        // And a tray request on its own is still refused, exactly as before.
        let tray_run = vec!["harness".to_string(), "--tray".to_string()];
        assert!(crate::tray::headless_tray_refusal(&tray_run, None).is_some());
        assert!(crate::tray::tray_requested(&tray_run, None));
    }

    #[test]
    fn the_capture_is_a_real_png() {
        let dir = scratch("png");
        let mut painter = Painter::new(9, 5, 1.0);
        let app = TrayApp::new_for_harness("http://127.0.0.1:9");
        let frame = ui_frame(&app, 9.0, 5.0);
        painter.paint(&frame);
        let path = dir.join("frame.png");
        write_png(&path, 9, 5, painter.pixels()).expect("a written png");
        let bytes = fs::read(&path).expect("a readable png");
        // The signature, unaltered.
        assert_eq!(&bytes[0..8], &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
        // IHDR: length 13, then width, height, bit depth 8, colour type 6.
        assert_eq!(&bytes[8..12], &13u32.to_be_bytes());
        assert_eq!(&bytes[12..16], b"IHDR");
        assert_eq!(&bytes[16..20], &9u32.to_be_bytes());
        assert_eq!(&bytes[20..24], &5u32.to_be_bytes());
        assert_eq!(bytes[24], 8, "bit depth");
        assert_eq!(bytes[25], 6, "colour type: truecolour with alpha");
        assert_eq!(&bytes[26..29], &[0, 0, 0], "compression, filter, interlace");
        // The IHDR chunk's CRC is the CRC of its type and data.
        let mut crc_input = b"IHDR".to_vec();
        crc_input.extend_from_slice(&bytes[16..29]);
        assert_eq!(&bytes[29..33], &crc32(&crc_input).to_be_bytes());
        // An IDAT follows, and the file ends with IEND.
        assert_eq!(&bytes[37..41], b"IDAT");
        assert_eq!(&bytes[bytes.len() - 8..bytes.len() - 4], b"IEND");
        // And the whole thing is decodable as the zlib stored stream it is.
        assert_eq!(&bytes[41..43], &[0x78, 0x01]);
    }

    #[test]
    fn a_harness_app_has_no_tray_no_window_no_surface_and_no_link() {
        let dir = scratch("headless");
        let harness = UiHarness::new(&dir, WINDOW_WIDTH as u32, WINDOW_HEIGHT as u32)
            .expect("a harness in a directory it just made");
        assert!(!harness.app().has_tray(), "no tray icon");
        assert!(!harness.app().has_window(), "no window");
        assert!(!harness.app().has_surface(), "no surface");
        assert!(!harness.app().has_link(), "no HTTP thread");
        // It is nevertheless a console that can build a frame: the frame builder
        // is a pure function of state.
        let frame = harness.frame();
        assert_eq!(frame.title, crate::tray::ADMIN_TITLE);
    }

    #[test]
    fn a_click_outside_every_hit_rect_does_nothing_and_says_so() {
        let mut harness = UiHarness::new(&scratch("click"), 780, 480).expect("a harness");
        harness.seed_all_areas();
        // The middle of the detail column, well below its fields and above its
        // action row, is inside no hit rectangle at all.
        let before = harness.app().console().status.clone();
        assert_eq!(resolve_click(harness.app_mut(), 500.0, 100.0), None);
        assert_eq!(harness.app().console().status, before);
        assert!(harness.app().dialog().is_none());
        assert_eq!(harness.app().console().selected, 0);
        // And driving it through the harness's own click says the same thing.
        let mut harness = UiHarness::new(&scratch("click2"), 780, 480).expect("a harness");
        harness.seed_all_areas();
        harness.click(500.0, 100.0, "nothing");
        assert_eq!(harness.app().console().selected, 0);
        assert!(harness.last_png().exists(), "a capture was still written");
    }

    #[test]
    fn the_transcript_holds_every_line_of_every_frame_in_order() {
        let dir = scratch("transcript");
        let mut harness = UiHarness::new(&dir, 780, 480).expect("a harness");
        // Three frames: the empty console, the seeded one, and one after a click.
        let first = harness.frame();
        harness.capture("first");
        harness.seed_all_areas();
        let second = harness.frame();
        harness.capture("second");
        let frame = harness.frame();
        let Some((x, y)) = frame
            .hits
            .iter()
            .find(|hit| hit.id == HitId::Row { index: 1 })
            .map(|hit| (hit.rect.x + hit.rect.w / 2.0, hit.rect.y + hit.rect.h / 2.0))
        else {
            panic!("the seeded frame has a row 2 to click");
        };
        harness.click(x, y, "third");
        let third = harness.frame();
        let text = fs::read_to_string(dir.join("transcript.txt")).expect("a transcript");
        let got: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with("  ") && line.contains(" | "))
            .collect();
        let want: Vec<String> = first
            .lines
            .iter()
            .chain(second.lines.iter())
            .chain(third.lines.iter())
            .map(|line| format!("{:?} | {:?} | {}", line.column, line.kind, line.text))
            .map(|line| format!("  {line}"))
            .collect();
        assert_eq!(got.len(), want.len(), "one transcript line per frame line");
        assert_eq!(got, want, "in the order they were drawn");
    }

    /// The scenario itself, as a test.
    ///
    /// EVERY step must pass. The scenario walks the console through the same
    /// functions the window uses: opening frames, listing every area, clicking a
    /// row and a button, typing, secrets, Escape, the whole focus ring, a narrow
    /// window, the selected-row fill, and the exhaustive button and dialog
    /// sweeps. Steps that once failed did so because the drawing code was wrong,
    /// and their failures are what got it fixed - a harness that is allowed to
    /// fail is a harness that agrees with a broken window.
    #[test]
    fn the_scenario_passes_every_step_including_the_exhaustive_button_sweep() {
        let dir = scratch("scenario");
        let mut harness =
            UiHarness::new(&dir, WINDOW_WIDTH as u32, WINDOW_HEIGHT as u32).expect("a harness");
        let records = harness.run_scenario();
        assert_eq!(records.len(), 12, "twelve steps in the scenario");
        // EVERY step passes. A harness scenario that is allowed to fail is a
        // harness that agrees with a broken window.
        for record in &records {
            assert!(
                record.passed(),
                "step {} ({}) failed: {}",
                record.index,
                record.name,
                record.first_failure()
            );
        }
        // Step 9, the hint: it survives whole, because its length is a constraint and
        // there is a test elsewhere that fails the build if it is stretched past a
        // supported status budget.
        let ninth = &records[8];
        assert_eq!(ninth.index, 9);
        assert_eq!(
            ninth.check_failure("the hint survives"),
            None,
            "the hint survives at every supported width: {:?}",
            ninth.measured
        );
        let tenth = &records[9];
        assert_eq!(tenth.index, 10);
        let measured = |name: &str| {
            tenth
                .measured
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
                .unwrap_or_default()
        };
        // Step 11 is the sweep the operator's report made necessary: it asserts
        // that no button is silent and no button is inert. Its measurements are
        // pinned to the counts it actually took, so a step that stops driving
        // buttons - a hit map that empties, an area that stops drawing them -
        // fails here rather than passing by doing nothing.
        let eleventh = &records[10];
        assert_eq!(eleventh.index, 11);
        let sweep = |name: &str| {
            eleventh
                .measured
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
                .unwrap_or_default()
        };
        let pressed_without_rows: usize =
            sweep("button presses with no rows").parse().expect("a count");
        let pressed_with_row: usize = sweep("button presses with a row").parse().expect("a count");
        // Both halves of the sweep must actually run: the rowless run drives the
        // two buttons every area draws without a row (its own action + Refresh),
        // and the row run drives the console's 17.
        assert!(
            pressed_without_rows >= 8,
            "the rowless sweep must drive every area's rowless buttons, drove {pressed_without_rows}"
        );
        assert!(
            pressed_with_row >= 17,
            "the sweep must drive at least the console's 17 buttons, drove {pressed_with_row}"
        );
        assert_eq!(sweep("silent with no rows"), "0");
        assert_eq!(sweep("inert with a row selected"), "0");
        // Step 12 is the dialog sweep. Its measurements are pinned the same way
        // step 11's are: a step that stops opening dialogs must not pass by
        // doing nothing.
        let twelfth = &records[11];
        assert_eq!(twelfth.index, 12);
        let dialogs = |name: &str| {
            twelfth
                .measured
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
                .unwrap_or_default()
        };
        let opened: usize = dialogs("dialogs opened").parse().expect("a count");
        assert!(
            opened >= 7,
            "the sweep must open all 7 dialog kinds, opened {opened}"
        );
        assert_eq!(dialogs("dialog defects"), "0");
        let one_row = ((LIST_W - SCROLLBAR_W) * CONSOLE_LINE_HEIGHT) as usize;
        let after: usize = measured("selected fill after the click")
            .parse()
            .expect("a pixel count");
        assert_eq!(measured("one row's worth"), one_row.to_string());
        // The fill is one row: not the whole column, which is the defect that was
        // here, and not zero, which is the other half of the same defect.
        assert!(
            after <= one_row,
            "the fill must not run past one row: {after} of {one_row}"
        );
        assert!(
            after * 100 >= one_row * 60,
            "and it must still be visible under the row's own glyphs: {after} of {one_row}"
        );
        let before: usize = measured("selected fill before anything is selected")
            .split_whitespace()
            .next()
            .and_then(|n| n.parse().ok())
            .expect("a pixel count");
        assert_eq!(
            before, 0,
            "the active tab has its own kind and its own fill now, so the selected-row \
             colour is zero before a row is selected"
        );
        assert!(tenth.check_failure("the selected fill's box is one row, at the list's left edge").is_none());
        assert!(tenth.check_failure("the selected row is visibly highlighted").is_none());
        // The report and the transcript were written, so a run is legible after the
        // fact and not only in the test's output.
        assert!(dir.join("report.txt").exists(), "report.txt");
        assert!(dir.join("transcript.txt").exists(), "transcript.txt");
        let report = fs::read_to_string(dir.join("report.txt")).expect("a report");
        assert!(report.contains(&format!("selected fill after the click = {after}")));
        // And every capture is a PNG of its own, one per drive.
        let captures = fs::read_dir(&dir)
            .expect("the harness's directory")
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().extension().map(|e| e == "png").unwrap_or(false))
            .count();
        assert!(captures >= 20, "one PNG per driven step, got {captures}");
    }

    /// Every hit rect must be its own centre's answer, and must fit on the
    /// canvas the frame is painted onto. A hit that resolves to a neighbour is
    /// a button the operator aims at and misses; a hit outside the window is
    /// one nobody can even aim at.
    fn assert_hits_are_where_they_are_drawn(
        harness: &UiHarness,
        what: &str,
        canvas: Option<(f32, f32)>,
    ) -> usize {
        let frame = harness.frame();
        for hit in &frame.hits {
            let (x, y) = (hit.rect.x + hit.rect.w / 2.0, hit.rect.y + hit.rect.h / 2.0);
            assert_eq!(
                hit_at(&frame, x, y),
                Some(hit.id),
                "{what}: {:?} at its centre ({x}, {y})",
                hit.id
            );
            // The canvas bound is only checked at sizes the real window can be:
            // the 240-wide capture is a layout stress case below the window's
            // own 620-pixel minimum, where a dialog's buttons are known to
            // overflow their box.
            if let Some((width, height)) = canvas {
                assert!(
                    hit.rect.x >= 0.0 && hit.rect.y >= 0.0,
                    "{what}: {:?} starts off the canvas: {:?}",
                    hit.id,
                    hit.rect
                );
                assert!(
                    hit.rect.x + hit.rect.w <= width + 0.5
                        && hit.rect.y + hit.rect.h <= height + 0.5,
                    "{what}: {:?} runs off a {width}x{height} canvas: {:?}",
                    hit.id,
                    hit.rect
                );
            }
        }
        frame.hits.len()
    }

    #[test]
    fn every_hit_rect_resolves_to_itself_and_sits_on_the_canvas() {
        let mut harness = UiHarness::new(&scratch("hits"), 780, 480).expect("a harness");
        harness.seed_all_areas();
        let full = Some((780.0, 480.0));
        let mut checked = assert_hits_are_where_they_are_drawn(&harness, "accounts", full);
        for area in Area::ALL {
            let frame = harness.frame();
            if let Some((x, y)) = harness.centre(&frame, HitId::Tab(area)) {
                harness.click(x, y, &format!("hits-{}", area.name()));
            }
            checked += assert_hits_are_where_they_are_drawn(&harness, area.name(), full);
        }
        // With a dialog open the hit map is only the dialog's own, and each of
        // those must still be its own centre's answer.
        activate(harness.app_mut(), HitId::Button(ButtonId::NewAccount));
        assert!(harness.app().dialog().is_some(), "a dialog to walk");
        checked += assert_hits_are_where_they_are_drawn(&harness, "dialog", full);
        // A narrow window: the rects move, the centre agreement must not.
        harness.resize(240, 300);
        checked += assert_hits_are_where_they_are_drawn(&harness, "narrow", None);
        assert!(checked > 40, "the walk checked {checked} hits");
    }

    #[test]
    fn the_ascii_art_maps_luminance_and_keeps_the_aspect() {
        fn solid(colour: [u8; 4], width: u32, height: u32) -> Vec<u8> {
            colour
                .iter()
                .copied()
                .cycle()
                .take((width * height * 4) as usize)
                .collect()
        }
        // 8 wide is 8 art columns of one pixel, and a cell is twice as tall as
        // it is wide, so 8 pixels of height are 4 art lines.
        let white = ascii_art(&solid([255, 255, 255, 255], 8, 8), 8, 8);
        assert_eq!(white, "@@@@@@@@\n".repeat(4), "white is the ramp's top");
        let black = ascii_art(&solid([0, 0, 0, 255], 8, 8), 8, 8);
        assert_eq!(black, "        \n".repeat(4), "black is the ramp's bottom");
        // Half white over half black: two light lines, then two dark ones.
        let mut half = solid([0, 0, 0, 255], 8, 8);
        for (at, byte) in half.iter_mut().enumerate() {
            if at / 4 < 8 * 4 {
                *byte = 255;
            }
        }
        assert_eq!(
            ascii_art(&half, 8, 8),
            format!("{}{}", "@@@@@@@@\n".repeat(2), "        \n".repeat(2))
        );
        // A frame narrower than ART_COLUMNS is one column per pixel, and a
        // zero-sized frame is empty rather than a panic.
        assert_eq!(ascii_art(&solid([255, 255, 255, 255], 3, 2), 3, 2), "@@@\n");
        assert_eq!(ascii_art(&[], 0, 0), "");
    }

    /// Inflate the stored-block zlib stream `write_png` emits, checking the
    /// block headers and the trailer against the payload.
    fn inflate_stored(zlib: &[u8]) -> Vec<u8> {
        assert_eq!(&zlib[..2], &[0x78, 0x01], "the zlib header the writer emits");
        let mut at = 2usize;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let header = zlib[at];
            at += 1;
            assert_eq!(header >> 1 & 0b11, 0, "stored deflate blocks only");
            let len = u16::from_le_bytes([zlib[at], zlib[at + 1]]) as usize;
            let nlen = u16::from_le_bytes([zlib[at + 2], zlib[at + 3]]);
            at += 4;
            assert_eq!(!(len as u16), nlen, "NLEN is LEN's complement");
            out.extend_from_slice(&zlib[at..at + len]);
            at += len;
            if header & 1 == 1 {
                break;
            }
        }
        let want =
            u32::from_be_bytes([zlib[at], zlib[at + 1], zlib[at + 2], zlib[at + 3]]);
        assert_eq!(want, adler32(&out), "the trailer checksums the payload");
        out
    }

    /// The header-only test above cannot tell a wrong NLEN or a wrong Adler
    /// from a right one. This walks every chunk, checks its CRC, inflates the
    /// IDAT and compares the unfiltered rows with the pixels that went in.
    #[test]
    fn the_png_holds_exactly_the_pixels_it_was_written_from() {
        let dir = scratch("png-round-trip");
        let mut painter = Painter::new(7, 3, 1.0);
        let app = TrayApp::new_for_harness("http://127.0.0.1:9");
        painter.paint(&ui_frame(&app, 7.0, 3.0));
        let path = dir.join("frame.png");
        write_png(&path, 7, 3, painter.pixels()).expect("a written png");
        let bytes = fs::read(&path).expect("a readable png");
        assert_eq!(&bytes[..8], &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

        let mut at = 8usize;
        let mut ihdr: Option<(u32, u32)> = None;
        let mut idat: Vec<u8> = Vec::new();
        let mut saw_end = false;
        while at < bytes.len() {
            let len = u32::from_be_bytes([
                bytes[at],
                bytes[at + 1],
                bytes[at + 2],
                bytes[at + 3],
            ]) as usize;
            let kind = &bytes[at + 4..at + 8];
            let data = &bytes[at + 8..at + 8 + len];
            let crc = u32::from_be_bytes([
                bytes[at + 8 + len],
                bytes[at + 9 + len],
                bytes[at + 10 + len],
                bytes[at + 11 + len],
            ]);
            let mut crc_input = kind.to_vec();
            crc_input.extend_from_slice(data);
            assert_eq!(crc, crc32(&crc_input), "the CRC of {:?}", kind);
            if kind == &b"IHDR"[..] {
                ihdr = Some((
                    u32::from_be_bytes([data[0], data[1], data[2], data[3]]),
                    u32::from_be_bytes([data[4], data[5], data[6], data[7]]),
                ));
                assert_eq!(&data[8..], &[8, 6, 0, 0, 0], "8-bit RGBA, no filter, no interlace");
            } else if kind == &b"IDAT"[..] {
                idat.extend_from_slice(data);
            } else if kind == &b"IEND"[..] {
                saw_end = true;
            } else {
                panic!("unexpected chunk {kind:?}");
            }
            at += 12 + len;
        }
        assert!(saw_end, "the file ends with IEND");
        assert_eq!(ihdr, Some((7, 3)));

        let raw = inflate_stored(&idat);
        assert_eq!(raw.len(), 3 * (1 + 7 * 4), "one filter byte per row");
        let mut pixels: Vec<u8> = Vec::new();
        for row in 0..3 {
            let start = row * (1 + 7 * 4);
            assert_eq!(raw[start], 0, "filter type 0, None");
            pixels.extend_from_slice(&raw[start + 1..start + 1 + 7 * 4]);
        }
        assert_eq!(pixels.as_slice(), painter.pixels(), "the PNG holds the painted pixels");
    }

    #[test]
    fn write_png_refuses_pixels_that_are_not_the_frame() {
        let dir = scratch("png-refuses");
        let path = dir.join("bad.png");
        let err = write_png(&path, 4, 2, &[0u8; 7]).expect_err("7 bytes are not 4x2 RGBA");
        assert!(err.contains("32 bytes"), "it says what a 4x2 frame needs: {err}");
        assert!(err.contains("4x2"), "{err}");
        assert!(!path.exists(), "a refused write leaves no file");
    }
}
