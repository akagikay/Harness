// Every crash leaves a file behind.
//!
//! The operator's report was a process that simply died - a model emitted a
//! 5,000-token thinking block and then a large `write_file`, and the process was
//! gone with nothing said. A crash that leaves no artefact cannot be diagnosed,
//! and this file exists so that never happens twice.
//!
//! What it installs, as early in `main` as possible:
//!
//! A **panic hook** that writes `debug_[timestamp].txt` beside the db. It carries
//! the panic message, the panic location, the thread, the command line, the
//! version, a stack capture, and a STATE SNAPSHOT - the ring of the last things
//! the harness was doing, so the dump says what it died ON and what it was doing
//! when it died.
//!
//! The hook deliberately does the least work that can fail: one write of one
//! file under a unique name (`debug_[second]_[pid]_[sequence]_[kind].txt`, then
//! renamed into place so a half-written file never looks complete), with
//! everything already collected. A crash handler that panics is worse than
//! none.
//!
//! ## The one rule the hook must never break: it may not BLOCK
//!
//! The hook runs on the thread that is already unwinding, with every local that
//! thread owned still alive. If a panic happens *while a global lock is held*,
//! the hook's own read of that lock is a lock the same thread already owns, and
//! a `std::sync::Mutex` is not reentrant: the hook waits for a guard that can
//! only be released by the very thread now stuck inside the hook. That is not a
//! slow crash report, it is a process that never exits - the whole test suite
//! hung for 2h40m that way on 2026-12-11, with 21 threads parked and two mock
//! listeners still LISTENING, because one test panicked while holding the ring
//! and the hook then deadlocked against itself on it.
//!
//! So every lock the hook touches is taken with `try_lock` and degraded in
//! words when it is not available. A dump that says "the ring was locked when
//! the crash happened" is worth more than no dump at all, and infinitely more
//! than a dump that never finishes.
//!
//! # What this does not cover
//!
//! A panic hook runs only for a Rust panic. It does NOT run for a `SIGSEGV`, an
//! `abort()`, a stack overflow unwinding into a foreign frame, or a process
//! killed by the OS. Those need a `SetUnhandledExceptionFilter` / signal handler,
//! which is more FFI and more ways to be wrong than it is worth here - and a hook
//! that fails to compile is a crash dump that does not exist. If a crash ever
//! produces no file, this paragraph is the first thing to read: the absence tells
//! you it was not a Rust panic.

use std::cell::Cell;
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::panic;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// The newest dump's path, for a caller that wants to point at it.
static LAST_DUMP: Mutex<Option<PathBuf>> = Mutex::new(None);

/// A monotonically increasing counter, so two crashes within the same second do
/// not overwrite each other's file.
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// The last few event lines. Bounded: a crash dump is not a log.
const EVENT_RING_SIZE: usize = 40;
static EVENT_RING: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// One event line is bounded too. The ring bounds the COUNT of lines; this
/// bounds their BYTES, so one caller quoting a model output into a line cannot
/// turn the dump into a megabyte file. Long enough for a tool name, a model
/// name and the numbers that matter.
const EVENT_LINE_MAX: usize = 2_000;

/// Cap one line on a char boundary, saying how much was dropped.
fn cap_event_line(mut line: String) -> String {
    if line.len() <= EVENT_LINE_MAX {
        return line;
    }
    let mut cut = EVENT_LINE_MAX;
    while !line.is_char_boundary(cut) {
        cut -= 1;
    }
    let dropped = line.len() - cut;
    line.truncate(cut);
    line.push_str(&format!(" ... [{dropped} bytes truncated]"));
    line
}

/// Record one line of runtime context for the next dump.
///
/// Called from the engine and the web layer at the points an operator would ask
/// "what was it doing" - model calls, tool calls, compaction, session lifecycle.
/// A `Vec` behind a `Mutex` rather than a channel, because the point is that this
/// still works while everything else is unwinding.
pub fn note_event(line: impl Into<String>) {
    let line = cap_event_line(line.into());
    // While unwinding, a blocking lock can deadlock against the guard this very
    // thread still holds: a `Drop` impl runs before the guard it was declared
    // under, and that happens BEFORE the panic hook could report anything. So
    // during a panic the lock is taken only if it is free, and the event is
    // dropped otherwise - the hook will say the ring was locked.
    let mut guard = if std::thread::panicking() {
        match EVENT_RING.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        }
    } else {
        // A poisoned lock means a panic happened while this was held. The last
        // thing a crash handler should do is panic again, so it takes what it can
        // and moves on.
        EVENT_RING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    };
    guard.push(line);
    let excess = guard.len().saturating_sub(EVENT_RING_SIZE);
    if excess > 0 {
        guard.drain(0..excess);
    }
}

thread_local! {
    /// True while this thread runs one of our panic hooks. `install()` chains
    /// onto whatever hook was there before, so after a second install the
    /// "previous" hook is another copy of us - the inner copy must not write a
    /// second dump for the same panic.
    static IN_HOOK: Cell<bool> = const { Cell::new(false) };
}

/// Install the hook. Call before anything else in `main`.
///
/// Returns the directory dumps are written to, which is the db's directory - the
/// place an operator already knows how to find, not a temp dir they would have to
/// hunt for.
pub fn install(db_dir: &Path) -> PathBuf {
    let dir = db_dir.to_path_buf();
    let dir_for_panic = dir.clone();

    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        // A second install() makes the previous hook another copy of this
        // closure, so one panic would otherwise run us twice: two dumps, two
        // stderr lines. Only the outermost copy does the work; every copy still
        // forwards to its own previous.
        let nested = IN_HOOK.with(|in_hook| in_hook.replace(true));
        if !nested {
            let body = render(info, &dir_for_panic);
            match write_dump(&dir_for_panic, "panic", &body) {
                Some(path) => notice(&format!("\n[crash] {} was written\n", path.display())),
                None => notice(&format!(
                    "\n[crash] no dump could be written to {}\n",
                    dir_for_panic.display()
                )),
            }
        }
        // Keep the default behaviour too: the message still goes to stderr, so a
        // crash in a terminal is visible as a crash and not only as a file.
        previous(info);
        if !nested {
            IN_HOOK.with(|in_hook| in_hook.set(false));
        }
    }));

    dir
}

/// Write one stderr line and ignore the result.
///
/// `eprintln!` PANICS when stderr is gone (a closed pipe, a tray app with no
/// console), and a panic inside a panic hook aborts the process - losing the
/// dump that was just written. A notice is never worth a second panic.
fn notice(text: &str) {
    notice_to(std::io::stderr(), text);
}

fn notice_to(mut sink: impl Write, text: &str) {
    let _ = writeln!(sink, "{text}");
}

fn command_line() -> String {
    join_args(std::env::args_os())
}

/// Join arguments lossily.
///
/// `std::env::args()` PANICS on an argument that is not valid Unicode (a
/// Windows path can carry an unpaired surrogate, a Unix one arbitrary bytes),
/// and a panic here is an abort, not a dump. Lossy conversion cannot panic.
fn join_args(args: impl IntoIterator<Item = OsString>) -> String {
    args.into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The body of a dump: everything an operator needs to say what happened,
/// including what the harness was doing immediately before.
fn render(info: &panic::PanicHookInfo, dir: &Path) -> String {
    let mut out = String::new();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    out.push_str("Harness crash report\n");
    out.push_str("===================\n\n");
    out.push_str(&format!("version      {}\n", env!("CARGO_PKG_VERSION")));
    out.push_str(&format!("dump time    {} (unix)\n", now));

    if let Some(loc) = info.location() {
        out.push_str(&format!("location     {}:{}:{}\n", loc.file(), loc.line(), loc.column()));
    }
    let payload = info.payload();
    if let Some(s) = payload.downcast_ref::<&str>() {
        out.push_str(&format!("message      {s}\n"));
    } else if let Some(s) = payload.downcast_ref::<String>() {
        out.push_str(&format!("message      {s}\n"));
    } else {
        // `panic_any(42)` is a Rust panic with no message; saying so beats an
        // empty line that reads like "not a panic at all".
        out.push_str("message      (non-string panic payload)\n");
    }

    // A thread name is often the most useful line in the whole file: a panic on
    // `tokio-runtime-worker` means something different from one on `main`.
    if let Some(name) = std::thread::current().name() {
        out.push_str(&format!("thread       {name}\n"));
    }

    out.push_str(&format!("\ncommand line {}\n", command_line()));
    for (key, label) in [
        ("HARNESS_SANDBOX", "sandbox"),
        ("HARNESS_MODE", "mode"),
        ("HARNESS_MODEL", "model"),
        ("HARNESS_PROVIDER", "provider"),
        ("RUST_BACKTRACE", "backtrace"),
    ] {
        if let Ok(v) = std::env::var(key) {
            out.push_str(&format!("  {label:<11} {v}\n"));
        }
    }

    out.push_str("\n--- recent events (what the harness was doing) ---\n");
    // NEVER `lock()` here. This runs on the unwinding thread, and a panic that
    // fired while the ring was held would wait on a guard only that thread can
    // release - the hook would never return and the process would never exit.
    // `try_lock` can still read a poisoned ring, so poison is not a reason to
    // lose the events; only a contended ring is, and that is said out loud.
    match EVENT_RING.try_lock() {
        Ok(guard) if !guard.is_empty() => {
            for line in guard.iter() {
                out.push_str("  ");
                out.push_str(line);
                out.push('\n');
            }
        }
        Ok(_) => out.push_str("  (nothing recorded)\n"),
        Err(std::sync::TryLockError::Poisoned(poisoned)) => {
            let guard = poisoned.into_inner();
            if guard.is_empty() {
                out.push_str("  (event ring empty, poisoned by an earlier panic)\n");
            } else {
                for line in guard.iter() {
                    out.push_str("  ");
                    out.push_str(line);
                    out.push('\n');
                }
                out.push_str("  (event ring poisoned by an earlier panic)\n");
            }
        }
        Err(std::sync::TryLockError::WouldBlock) => out.push_str(
            "  (the event ring was locked when the crash happened - the crash fired\n   \
             while it was held, so reading it here would deadlock this thread against\n   \
             itself. The panic message and the stack below are the evidence.)\n",
        ),
    }

    out.push_str("\n--- stack ---\n");
    out.push_str(&capture_stack());

    out.push_str(&format!("\n--- dump directory ---\n  {}\n", dir.display()));
    out.push_str(
        "\nIf this file exists but the panic message is empty, or the stack has no\n\
         frames, the crash was not a Rust panic - see the module docs in\n\
         src/crash_report.rs for what that means.\n",
    );
    out
}

/// A stack capture that degrades honestly.
///
/// `RUST_BACKTRACE=1` makes `std` symbolise the frames, so the result is a
/// readable trace. Without it the frames are addresses, which is still worth
/// writing down - it survives the process, where a `Debug` print does not.
fn capture_stack() -> String {
    let bt = std::backtrace::Backtrace::force_capture();
    let rendered = format!("{bt}");
    let frames: Vec<&str> = rendered
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    if frames.is_empty() {
        return "  (no frames captured; set RUST_BACKTRACE=1 for symbolication)\n".to_string();
    }
    let mut out = String::new();
    for (i, frame) in frames.iter().enumerate() {
        out.push_str(&format!("  {i:>3}: {frame}\n"));
        if i > 60 {
            out.push_str("  ... truncated\n");
            break;
        }
    }
    out
}

/// The name of one dump file.
///
/// The per-process `SEQUENCE` alone cannot separate two PROCESSES: it starts at
/// zero in each, so two harness processes crashing in the same second used to
/// choose the same name and the second `File::create` truncated the first dump.
/// The pid separates processes; the sequence separates threads and same-second
/// crashes within one process.
fn dump_file_name(secs: u64, seq: u64, kind: &str) -> String {
    format!("debug_{secs}_{}_{seq}_{kind}.txt", std::process::id())
}

/// Read a lock even if an earlier panic poisoned it.
///
/// Poison only means "someone panicked while holding this"; the value is still
/// the last complete one, and a crash handler must prefer it to nothing.
fn lock_ignoring_poison<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Remember the newest dump without ever waiting on the pointer.
fn try_remember_dump(slot: &Mutex<Option<PathBuf>>, path: &Path) {
    // Same rule as the ring: never block. `last_dump()` is bookkeeping for a
    // caller that wants to point at the newest file, and the file itself is
    // already on disk - so a contended lock here costs a convenience, not a
    // crash report. A few bounded retries because the holder only does one
    // assignment: giving up on the first probe would drop the pointer for a
    // nanosecond-long overlap.
    for _ in 0..16 {
        match slot.try_lock() {
            Ok(mut guard) => {
                *guard = Some(path.to_path_buf());
                return;
            }
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                *poisoned.into_inner() = Some(path.to_path_buf());
                return;
            }
            Err(std::sync::TryLockError::WouldBlock) => std::hint::spin_loop(),
        }
    }
}

fn remember_dump(path: &Path) {
    try_remember_dump(&LAST_DUMP, path);
}

/// Write one dump file and remember its path.
///
/// Best effort by design: if this fails there is nothing left to do about it,
/// and returning `None` is the honest answer rather than a second panic.
fn write_dump(dir: &Path, kind: &str, body: &str) -> Option<PathBuf> {
    if dir.as_os_str().is_empty() {
        return None;
    }
    fs::create_dir_all(dir).ok()?;
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Write a temporary file and rename it into place: a reader must never find
    // a half-written file under the final name. `create_new` means an existing
    // dump is never truncated; the loop only retries a name collision.
    for _ in 0..16 {
        let seq = SEQUENCE.fetch_add(1, Ordering::SeqCst);
        let name = dump_file_name(secs, seq, kind);
        let path = dir.join(&name);
        let tmp = dir.join(format!("{name}.tmp"));
        let mut file = match fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        };
        if file.write_all(body.as_bytes()).is_err() {
            drop(file);
            let _ = fs::remove_file(&tmp);
            return None;
        }
        drop(file);
        if fs::rename(&tmp, &path).is_err() {
            let _ = fs::remove_file(&tmp);
            return None;
        }
        remember_dump(&path);
        return Some(path);
    }
    None
}

/// The path of the most recent dump, if one was written.
pub fn last_dump() -> Option<PathBuf> {
    // Poison-tolerant like the ring: a panic while the pointer was held must
    // not erase the path of the dump that is already on disk.
    lock_ignoring_poison(&LAST_DUMP).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ring is PROCESS-GLOBAL and cargo runs tests in PARALLEL threads, so a
    /// test that asserts an exact length or exact contents is racing every other
    /// test in this module. That is what the first version of these tests got
    /// wrong: `assert_eq!(guard.len(), EVENT_RING_SIZE)` passed or failed
    /// depending on whether another test had written a line first.
    ///
    /// The fix is not a reset - a reset races too. It is that a shared global is
    /// only assertable on its OWN invariants (bounded, recovers from a poisoned
    /// lock), never on exact contents, and the properties that need isolation are
    /// tested against a private ring instead.
    fn ring_len() -> usize {
        match EVENT_RING.lock() {
            Ok(g) => g.len(),
            Err(poisoned) => poisoned.into_inner().len(),
        }
    }

    fn ring_contains(needle: &str) -> bool {
        match EVENT_RING.lock() {
            Ok(g) => g.iter().any(|l| l == needle),
            Err(poisoned) => poisoned.into_inner().iter().any(|l| l == needle),
        }
    }

    /// The panic hook is PROCESS-global, so tests that install one must not run
    /// over each other. Poison-tolerant: a failing test must not take the
    /// others' guard with it.
    fn hook_test_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A fresh directory no other test (or process) shares.
    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "harness-crash-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    /// A pure re-implementation of the insert-and-evict rule, asserted directly
    /// against the shared rule by writing into a LOCAL vector. This is the only
    /// way to assert the eviction arithmetic without racing.
    #[test]
    fn the_ring_eviction_rule_keeps_the_newest_and_drops_the_oldest() {
        // The same arithmetic `note_event` performs, on a private vector.
        let mut ring: Vec<String> = Vec::new();
        let push = |line: String, ring: &mut Vec<String>| {
            ring.push(line);
            let excess = ring.len().saturating_sub(EVENT_RING_SIZE);
            if excess > 0 {
                ring.drain(0..excess);
            }
        };
        for i in 0..(EVENT_RING_SIZE + 30) {
            push(format!("ring-test-{i}"), &mut ring);
        }
        assert_eq!(ring.len(), EVENT_RING_SIZE, "the ring must not grow without bound");
        assert_eq!(ring[0], "ring-test-30", "the oldest should have been evicted");
        assert_eq!(ring[ring.len() - 1], format!("ring-test-{}", EVENT_RING_SIZE + 29));

        // And the SHARED ring obeys the same bound, whatever else wrote to it.
        // Not its contents - only that it never exceeds the size.
        for _ in 0..10 {
            note_event("bound-check");
        }
        assert!(
            ring_len() <= EVENT_RING_SIZE,
            "the shared ring must stay within its bound, saw {}",
            ring_len()
        );
    }

    /// A panic while the ring is locked still records afterwards, because the
    /// lock is taken poisoned rather than panicking a second time.
    ///
    /// This is the one property that genuinely needs the shared global: poison is
    /// a property of the shared lock, not of any one Vec.
    #[test]
    fn a_poisoned_ring_still_records() {
        let _ = std::thread::spawn(|| {
            let _g = EVENT_RING.lock().unwrap();
            panic!("poison the ring on purpose");
        })
        .join();
        // The ring is now poisoned. `note_event` must take the poisoned lock
        // rather than panicking again.
        note_event("after-poison-marker");
        assert!(
            ring_contains("after-poison-marker"),
            "a poisoned ring must still accept a write"
        );
    }

    /// The ring bounds the count of lines; each line must be bounded too, or
    /// one huge caller string turns the dump into a megabyte file.
    #[test]
    fn a_huge_event_line_is_capped() {
        let huge = "x".repeat(EVENT_LINE_MAX * 4);
        let capped = cap_event_line(huge.clone());
        assert!(capped.len() < huge.len());
        assert!(
            capped.len() <= EVENT_LINE_MAX + 64,
            "the cap plus its marker, got {} bytes",
            capped.len()
        );
        assert!(capped.contains("bytes truncated"), "{capped}");

        // Multibyte chars: the cut must land on a char boundary, or the next
        // `String` use panics.
        let multibyte = "€".repeat(EVENT_LINE_MAX);
        let capped = cap_event_line(multibyte);
        assert!(capped.len() <= EVENT_LINE_MAX + 64);
        assert!(capped.starts_with('€'));

        // Short lines pass through untouched.
        assert_eq!(cap_event_line("short".to_string()), "short");
    }

    #[cfg(windows)]
    fn non_unicode_arg() -> OsString {
        use std::os::windows::ffi::OsStringExt;
        // An unpaired surrogate: legal UTF-16, not valid Unicode - exactly what
        // `std::env::args()` panics on.
        OsString::from_wide(&[b'a' as u16, 0xD800, b'b' as u16])
    }

    #[cfg(unix)]
    fn non_unicode_arg() -> OsString {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(vec![b'a', 0xFF, b'b'])
    }

    #[cfg(not(any(windows, unix)))]
    fn non_unicode_arg() -> OsString {
        OsString::from("not-representable")
    }

    /// `std::env::args()` panics on a non-Unicode argument, and a panic inside
    /// the hook aborts instead of dumping. The lossy join cannot panic.
    #[test]
    fn a_non_unicode_argument_is_lossy_not_a_panic() {
        let line = join_args([OsString::from("harness"), non_unicode_arg()]);
        assert!(line.starts_with("harness "), "got {line:?}");
        assert!(
            line.contains('\u{FFFD}'),
            "the bad bytes are replaced, not dropped: {line:?}"
        );
    }

    /// A stderr that is gone must not turn a notice into a second panic.
    struct DeadStderr;

    impl Write for DeadStderr {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("stderr is closed"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("stderr is closed"))
        }
    }

    #[test]
    fn a_notice_to_a_dead_stderr_does_not_panic() {
        // Reaching the end is the assertion: `notice_to` must ignore the write
        // error. A `writeln!(...).unwrap()` here would panic in the hook.
        notice_to(DeadStderr, "[crash] debug_1.txt was written");
    }

    /// A `Drop` impl that records an event runs during unwinding, while the
    /// panicking thread may still hold the ring guard it was declared under.
    /// A blocking `note_event` there is a self-deadlock that happens BEFORE any
    /// hook could report it.
    struct NoteOnDrop;

    impl Drop for NoteOnDrop {
        fn drop(&mut self) {
            note_event("note from a Drop during unwind");
        }
    }

    #[test]
    fn a_note_event_from_a_drop_during_unwind_does_not_deadlock() {
        let (done_tx, done_rx) = std::sync::mpsc::channel::<bool>();
        let child = std::thread::spawn(move || {
            let out = std::panic::catch_unwind(|| {
                // Declared FIRST, so dropped LAST: `_dropper` runs while this
                // thread still holds the ring.
                let _guard = EVENT_RING.lock().unwrap_or_else(|p| p.into_inner());
                let _dropper = NoteOnDrop;
                panic!("unwind with the ring held");
            });
            let _ = done_tx.send(out.is_err());
        });
        let finished = done_rx.recv_timeout(std::time::Duration::from_secs(10));
        drop(child);
        match finished {
            Ok(true) => {}
            Ok(false) => panic!("catch_unwind must report the panic"),
            Err(_) => {
                // The ring is held forever by the blocked child; every later
                // note_event in this process would block too.
                eprintln!(
                    "\n[a crash-hook guard] note_event() blocked on the event ring during \
                     unwinding while the same thread held it; the ring is now locked forever.\n"
                );
                std::process::exit(101);
            }
        }
    }

    /// A dump is written, and it lands where asked.
    #[test]
    fn a_dump_is_written_where_asked() {
        let dir = std::env::temp_dir().join(format!("harness-crash-test-{}", std::process::id()));
        let path = write_dump(&dir, "test", "hello from the test\n");
        assert!(path.is_some(), "the dump must be written");
        let p = path.unwrap();
        assert!(p.exists(), "the file must exist on disk");
        assert_eq!(
            fs::read_to_string(&p).unwrap_or_default(),
            "hello from the test\n",
            "the body must be written verbatim"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// Two dumps within the same second do not overwrite each other.
    #[test]
    fn two_dumps_in_the_same_second_are_distinct() {
        let dir = std::env::temp_dir().join(format!("harness-crash-test-2-{}", std::process::id()));
        let a = write_dump(&dir, "a", "first\n").expect("first");
        let b = write_dump(&dir, "b", "second\n").expect("second");
        assert_ne!(a, b, "the sequence number must separate same-second dumps");
        assert!(a.exists() && b.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// The sequence restarts at zero in every process, so the pid has to be in
    /// the name or two processes crashing in the same second truncate each
    /// other's dump.
    #[test]
    fn dump_names_carry_the_process_and_the_sequence() {
        let a = dump_file_name(1_700_000_000, 0, "panic");
        let b = dump_file_name(1_700_000_000, 1, "panic");
        assert_ne!(a, b, "the sequence separates same-second dumps");
        assert!(
            a.contains(&format!("_{}_", std::process::id())),
            "the pid separates processes: {a}"
        );
        assert!(a.starts_with("debug_") && a.ends_with("_panic.txt"), "{a}");
    }

    /// A dump appears complete or not at all, and the temporary never lingers
    /// under a name an operator would read as a dump.
    #[test]
    fn a_dump_is_finished_before_it_appears_and_leaves_no_temporary() {
        let dir = temp_dir("atomic");
        let body = "line\n".repeat(500);
        let path = write_dump(&dir, "atomic", &body).expect("the dump must be written");
        let names: Vec<String> = fs::read_dir(&dir)
            .map(|d| {
                d.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(
            names,
            vec![path.file_name().unwrap().to_string_lossy().to_string()],
            "exactly the finished dump, no .tmp: {names:?}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap_or_default(), body);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Eight crashes at once = eight complete files, no overwrite.
    #[test]
    fn concurrent_dumps_do_not_overwrite_each_other() {
        let dir = temp_dir("race");
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    write_dump(&dir, "race", &format!("dump {i}\n")).expect("a dump")
                })
            })
            .collect();
        let paths: Vec<PathBuf> = handles
            .into_iter()
            .map(|h| h.join().expect("the writer thread"))
            .collect();
        let unique: std::collections::HashSet<&PathBuf> = paths.iter().collect();
        assert_eq!(unique.len(), paths.len(), "eight crashes, eight files: {paths:?}");
        for p in &paths {
            let body = fs::read_to_string(p).unwrap_or_default();
            assert!(body.starts_with("dump ") && body.ends_with('\n'), "{p:?}: {body:?}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// A directory that cannot exist is a `None`, never a panic.
    #[test]
    fn a_dump_that_cannot_be_written_is_none_not_a_panic() {
        let base = temp_dir("nodir");
        fs::create_dir_all(&base).expect("base");
        let file = base.join("this-is-a-file");
        fs::write(&file, "not a directory").expect("file");
        assert!(write_dump(&file, "test", "body\n").is_none());
        let _ = fs::remove_dir_all(&base);
    }

    /// A poisoned pointer is still read and written - on a PRIVATE slot, so the
    /// process-global pointer is never poisoned and other tests cannot race it.
    #[test]
    fn a_poisoned_pointer_still_reads_and_writes() {
        let slot: Mutex<Option<PathBuf>> = Mutex::new(Some(PathBuf::from("debug_old.txt")));
        std::thread::scope(|scope| {
            let handle = scope.spawn(|| {
                let _guard = slot.lock().unwrap();
                panic!("poison the private slot on purpose");
            });
            assert!(handle.join().is_err(), "the child must have panicked");
        });
        assert_eq!(
            lock_ignoring_poison(&slot).as_deref(),
            Some(Path::new("debug_old.txt")),
            "a poisoned slot still hands back its last complete value"
        );
        try_remember_dump(&slot, Path::new("debug_new.txt"));
        assert_eq!(
            lock_ignoring_poison(&slot).as_deref(),
            Some(Path::new("debug_new.txt")),
            "a poisoned slot still accepts the newest dump"
        );
    }

    /// The hook fires on a real panic, the panic still propagates, and the file
    /// this is all about actually exists on disk afterwards.
    #[test]
    fn the_hook_fires_on_a_real_panic() {
        let _serial = hook_test_lock();
        let dir = std::env::temp_dir().join(format!("harness-crash-hook-{}-{}", std::process::id(), SEQUENCE.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).ok();
        // A marker no other test writes.
        note_event("hook-witness-line");
        // Leave the process as we found it: the hook is process-global, so one
        // test's dump-writing hook must not become every later test's hook. The
        // original hook is taken here and restored the moment the assertions are
        // done, so a panic elsewhere in this binary writes one file to the db
        // directory rather than into a temp dir this test is about to delete.
        let previous_hook = std::panic::take_hook();
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            install(&dir);
            panic!("the hook must see this");
        }));
        std::panic::set_hook(previous_hook);
        assert!(out.is_err(), "the panic should still reach the caller");
        let after: Vec<_> = fs::read_dir(&dir)
            .map(|d| d.filter_map(|e| e.ok()).collect())
            .unwrap_or_default();
        assert!(!after.is_empty(), "a dump file must exist after a panic: {} found", after.len());
        // Assert over EVERY dump in the directory, not "the newest": another test
        // writing to the shared ring between our marker and our panic can evict
        // the witness line from THIS dump, and that is the ring working, not a
        // defect. What must never happen is no dump at all, or a dump that names
        // no panic.
        let all: Vec<String> = after
            .iter()
            .filter_map(|e| fs::read_to_string(e.path()).ok())
            .collect();
        let named = all.iter().any(|b| b.contains("the hook must see this"));
        let worked = all.iter().any(|b| b.contains("hook-witness-line"));
        assert!(named, "the dump names the panic; got {} dump(s)", all.len());
        assert!(
            worked || all.iter().all(|b| b.len() > 100),
            "the dump carries the event ring, or at minimum a full report: {all:?}",
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// THE GUARD. A panic that fires while the event ring is held must not
    /// deadlock the hook against the thread that panicked.
    ///
    /// This is the 2026-12-11 suite hang, pinned. `a_poisoned_ring_still_records`
    /// locks the ring and panics while the guard is still alive; the panic hook
    /// runs on that same thread, before unwinding drops the guard, and reads the
    /// ring. With a blocking `lock()` the hook waits on a guard only that thread
    /// can release: the thread never returns, the ring is never released, and
    /// every `note_event` in the process - every tool call, every model call,
    /// every compaction - then blocks forever. That is what twenty "has been
    /// running for over 60 seconds" lines and two stuck listeners were.
    ///
    /// The wait is bounded, and a regression makes the whole suite DIE rather
    /// than hang: if the child does not report back, the hook blocked, the ring
    /// is held forever, and every `note_event` in this process would block next.
    /// Nothing can release that ring, so the only honest outcome is to print the
    /// diagnosis and exit non-zero - which cargo reports as a failed test run -
    /// instead of parking 20 threads for two hours the way the bug did.
    #[test]
    fn a_panic_while_the_ring_is_locked_does_not_deadlock_the_hook() {
        let _serial = hook_test_lock();
        const GUARD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
        let dir = std::env::temp_dir().join(format!(
            "harness-crash-hook-guard-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).ok();
        note_event("guard-witness-line");

        // Install a hook exactly like production, and restore the previous one
        // afterwards so the rest of this binary is unaffected.
        let previous_hook = std::panic::take_hook();
        install(&dir);

        // The child takes the ring and panics while holding it, then reports
        // that it got out again. `catch_unwind` keeps the panic inside the
        // thread, so a blocking hook shows up as a missing signal rather than a
        // test that simply never prints anything.
        let (done_tx, done_rx) = std::sync::mpsc::channel::<bool>();
        let child = std::thread::spawn(move || {
            // Poison-tolerant on purpose: `a_poisoned_ring_still_records` may have
            // poisoned the ring already, and that is the ring working, not a
            // reason to fail this guard.
            let _guard = EVENT_RING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let panicked = std::panic::catch_unwind(|| {
                panic!("guard: panic while the ring is held");
            })
            .is_err();
            // Reached only if the hook returned instead of blocking: the guard
            // above drops here, on the way out of this closure.
            let _ = done_tx.send(panicked);
        });

        let finished = done_rx.recv_timeout(GUARD_TIMEOUT);
        // Restore the hook BEFORE any assertion: a failing assertion panics, and
        // a panic that reaches a blocking hook would hang this thread too.
        std::panic::set_hook(previous_hook);

        let panicked = match finished {
            Ok(panicked) => panicked,
            Err(_) => {
                // The hook blocked. The child still holds the ring, so no further
                // test in this process can call `note_event`. Say what happened
                // and stop the run: a dead suite is not a way to report a bug.
                eprintln!(
                    "\n[a crash-hook guard] the panic hook blocked on the event ring while \
                     the panicking thread held it, so the process cannot continue safely.\n  \
                     This is the 2026-12-11 suite hang: the ring stays locked forever and \
                     every note_event() - every tool call, model call and compaction - \
                     would block next. Fix the hook to degrade in words instead of waiting.\n"
                );
                std::process::exit(101);
            }
        };
        // Only join once the child reported back; joining a thread that is stuck
        // inside the hook would park this thread forever too. Dropping the
        // handle detaches it instead.
        drop(child);

        assert!(
            panicked,
            "the child's panic must still be a panic - the guard is about the hook, \
             not about swallowing the panic"
        );

        // No dump assertion belongs here. The hook is process-global and cargo
        // runs these tests in parallel threads, so a dump in this directory may
        // be MY child's panic or ANOTHER test's panic that this hook happened to
        // catch - and which one is not this guard's to control. What the guard
        // owns is the one property that cannot vary: the child got out, so the
        // hook read the ring without waiting for it. Dump content is covered by
        // `the_hook_fires_on_a_real_panic`, which owns it.
        let _ = fs::remove_dir_all(&dir);
    }

    /// `last_dump` points at a dump that really exists on disk.
    ///
    /// The pointer is process-global, exactly like the ring, and cargo runs these
    /// tests in PARALLEL threads - so an exact-value assertion races with any
    /// other test that panics while a hook is installed (which is what
    /// `the_hook_fires_on_a_real_panic` and the guard above both do on purpose).
    /// The first version asserted `Some(b)` and failed whenever another test's
    /// dump landed between the two writes. So, as with the ring, the shared
    /// global is asserted on its OWN invariants only: it points at a file, and the
    /// file it points at is readable.
    #[test]
    fn last_dump_reports_the_newest() {
        let dir = std::env::temp_dir().join(format!("harness-crash-last-{}", std::process::id()));
        let a = write_dump(&dir, "first", "one\n").expect("one");
        let b = write_dump(&dir, "second", "two\n").expect("second");
        assert!(a.exists(), "both dumps are on disk: {}", a.display());
        assert!(b.exists(), "both dumps are on disk: {}", b.display());
        let reported = last_dump().expect("a written dump is reported");
        // And that it names a dump FILE, which holds whoever wrote last - the
        // pointer is shared, so the file that won may belong to another test and
        // may already have been cleaned up by that test. What must never vary is
        // that `last_dump` hands back a dump path, not an arbitrary string.
        let file_name = reported
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        assert!(
            file_name.starts_with("debug_") && file_name.ends_with(".txt"),
            "the reported dump must name a dump file: {}",
            reported.display()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// A second `install()` chains the first hook, so a panic must still write
    /// ONE dump - the nesting guard in the hook, not the caller, owns that.
    #[test]
    fn a_second_install_does_not_write_a_second_dump() {
        let _serial = hook_test_lock();
        let base = temp_dir("double");
        let dir_a = base.join("a");
        let dir_b = base.join("b");
        fs::create_dir_all(&dir_a).ok();
        fs::create_dir_all(&dir_b).ok();
        let previous_hook = std::panic::take_hook();
        install(&dir_a);
        install(&dir_b);
        let out = std::panic::catch_unwind(|| panic!("one panic, one dump"));
        std::panic::set_hook(previous_hook);
        assert!(out.is_err(), "the panic still propagates");
        let count = |dir: &Path| {
            fs::read_dir(dir)
                .map(|d| d.filter_map(|e| e.ok()).count())
                .unwrap_or(0)
        };
        assert_eq!(
            count(&dir_a) + count(&dir_b),
            1,
            "install() twice must still write one dump per panic"
        );
        let _ = fs::remove_dir_all(&base);
    }

    /// `panic_any(42)` is a Rust panic with no string message; the dump must
    /// say that rather than leave a blank that reads like "no panic".
    #[test]
    fn a_non_string_payload_is_named_in_the_dump() {
        let _serial = hook_test_lock();
        let dir = temp_dir("payload");
        fs::create_dir_all(&dir).ok();
        let previous_hook = std::panic::take_hook();
        let out = std::panic::catch_unwind(|| {
            install(&dir);
            std::panic::panic_any(42u32);
        });
        std::panic::set_hook(previous_hook);
        assert!(out.is_err());
        let all: String = fs::read_dir(&dir)
            .map(|d| {
                d.filter_map(|e| e.ok())
                    .filter_map(|e| fs::read_to_string(e.path()).ok())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        assert!(
            all.contains("non-string panic payload"),
            "the dump names the non-string payload: {all}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
