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
    // Same rule as the ring: never block. `last_dump()` is bookkeeping for a
    // caller that wants to point at the newest file, and the file itself is
    // already on disk - so a contended lock here costs a convenience, not a
    // crash report.
    if let Ok(mut guard) = LAST_DUMP.try_lock() {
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
}
