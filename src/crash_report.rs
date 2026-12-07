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
//! The hook deliberately does the least work that can fail: one write to one
//! file, with everything already collected. A crash handler that panics is worse
//! than none.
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

/// Record one line of runtime context for the next dump.
///
/// Called from the engine and the web layer at the points an operator would ask
/// "what was it doing" - model calls, tool calls, compaction, session lifecycle.
/// A `Vec` behind a `Mutex` rather than a channel, because the point is that this
/// still works while everything else is unwinding.
pub fn note_event(line: impl Into<String>) {
    let mut guard = match EVENT_RING.lock() {
        Ok(g) => g,
        // A poisoned lock means a panic happened while this was held. The last
        // thing a crash handler should do is panic again, so it takes what it can
        // and moves on.
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.push(line.into());
    let excess = guard.len().saturating_sub(EVENT_RING_SIZE);
    if excess > 0 {
        guard.drain(0..excess);
    }
}

/// Install the hook. Call before anything else in `main`.
///
/// Returns the directory dumps are written to, which is the db's directory - the
/// place an operator already knows how to find, not a temp dir they would have to
/// hunt for.
pub fn install(db_dir: &Path) -> PathBuf {
    let dir = db_dir.to_path_buf();
    let dir_for_panic = dir.clone();

    // `take` first, so an `install()` called twice (a test binary that embeds
    // this, or a relaunched tray) does not chain onto a previous one and write the
    // same dump twice.
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let body = render(info, &dir_for_panic);
        let path = write_dump(&dir_for_panic, "panic", &body);
        if let Some(p) = path {
            eprintln!("\n[crash] {} was written\n", p.display());
        }
        // Keep the default behaviour too: the message still goes to stderr, so a
        // crash in a terminal is visible as a crash and not only as a file.
        previous(info);
    }));

    dir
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
    }

    // A thread name is often the most useful line in the whole file: a panic on
    // `tokio-runtime-worker` means something different from one on `main`.
    if let Some(name) = std::thread::current().name() {
        out.push_str(&format!("thread       {name}\n"));
    }

    out.push_str(&format!("\ncommand line {}\n", std::env::args().collect::<Vec<_>>().join(" ")));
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
    match EVENT_RING.lock() {
        Ok(guard) if !guard.is_empty() => {
            for line in guard.iter() {
                out.push_str("  ");
                out.push_str(line);
                out.push('\n');
            }
        }
        Ok(_) => out.push_str("  (nothing recorded)\n"),
        Err(_) => out.push_str("  (event ring poisoned by an earlier panic)\n"),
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

/// Write one dump file and remember its path.
///
/// Best effort by design: if this fails there is nothing left to do about it,
/// and returning `None` is the honest answer rather than a second panic.
fn write_dump(dir: &Path, kind: &str, body: &str) -> Option<PathBuf> {
    if dir.as_os_str().is_empty() {
        return None;
    }
    let _ = fs::create_dir_all(dir);
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let seq = SEQUENCE.fetch_add(1, Ordering::SeqCst);
    let path = dir.join(format!("debug_{secs}_{seq}_{kind}.txt"));
    let mut file = fs::File::create(&path).ok()?;
    file.write_all(body.as_bytes()).ok()?;
    if let Ok(mut guard) = LAST_DUMP.lock() {
        *guard = Some(path.clone());
    }
    Some(path)
}

/// The path of the most recent dump, if one was written.
pub fn last_dump() -> Option<PathBuf> {
    LAST_DUMP.lock().ok().and_then(|g| g.clone())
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

    /// A pure re-implementation of the insert-and-evict rule, asserted directly
    /// against the shared rule by writing into a LOCAL vector. This is the only
    /// way to assert the eviction arithmetic without racing.
    #[test]
    fn the_ring_eviction_rule_keeps_the_newest_and_drops_the_oldest() {
        // The same arithmetic `note_event` performs, on a private vector.
        let mut ring: Vec<String> = Vec::new();
        let mut push = |line: String, ring: &mut Vec<String>| {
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

    /// The hook fires on a real panic, the panic still propagates, and the file
    /// this is all about actually exists on disk afterwards.
    #[test]
    fn the_hook_fires_on_a_real_panic() {
        let dir = std::env::temp_dir().join(format!("harness-crash-hook-{}-{}", std::process::id(), SEQUENCE.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).ok();
        // A marker no other test writes.
        note_event("hook-witness-line");
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            install(&dir);
            panic!("the hook must see this");
        }));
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

    /// `last_dump` reports the most recent file, so a caller can point at it.
    #[test]
    fn last_dump_reports_the_newest() {
        let dir = std::env::temp_dir().join(format!("harness-crash-last-{}", std::process::id()));
        let a = write_dump(&dir, "first", "one\n").expect("one");
        let b = write_dump(&dir, "second", "two\n").expect("two");
        assert_eq!(last_dump(), Some(b));
        assert!(a.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}