//! The harness-eval loop: turn "we think this edit helped" into numbers.
//!
//! Spec: `docs/HARNESS-EVAL.md`. The pieces are deliberately separate, because
//! each one is useful alone and each one has a different honesty problem:
//!
//! - [`manifest`] - what the active harness IS: model/provider/effort, enabled
//!   skills with content hashes, router settings, the advertised tool catalogue
//!   and the system-prompt sources, all hashed deterministically. A run is only
//!   comparable to another run if this hash matches (or the difference is the
//!   thing being measured).
//! - [`tasks`] - the JSONL task file and the seeded schedule. The shuffle is a
//!   local splitmix64 rather than `rand`: the same seed must give the same
//!   order on every machine and every future build, or "randomised order" is a
//!   new variable each run instead of a controlled one.
//! - [`runner`] - drives one conversation per task attempt through the same
//!   HTTP client `harness-cli` uses, waits for the turn with a deadline that
//!   names what it waited for, prices it from the session cost endpoint and
//!   then runs the operator's `check` in the sandbox. Check output is stored
//!   for the operator and NEVER sent back to the model - that is the leakage
//!   rule, and the reason the check runs after the turn rather than inside it.
//! - [`results`] - the per-task and run-level metric block: passes/attempts,
//!   median and p90 wall seconds, prompt/completion/cached tokens, estimated
//!   USD. Time and cost are first-class, not a footnote to pass rate.
//! - [`compare`] - before/after deltas with an explicit verdict line and an
//!   exit code that is fatal ONLY for a quality regression: a slower run at
//!   equal quality is reported, not failed.
//! - [`ledger`] - the append-only evidence store: one line per run, never a
//!   rewrite of a past line.
//! - [`server`] - the minimal bootstrap for when there is no running harness:
//!   bind an ephemeral loopback port, serve the existing router in-process,
//!   wait for it with a named bound, and abort it on drop. It does not spawn a
//!   child process: `harness --port 0` does not print the port it actually
//!   bound, and an eval must know the URL it is measuring.
//!
//! Everything here is offline tooling: nothing in this module is on a turn's
//! hot path, and nothing in it is fed back into a conversation.

pub mod commands;
pub mod compare;
pub mod ledger;
pub mod manifest;
pub mod results;
pub mod runner;
pub mod server;
pub mod tasks;

#[cfg(test)]
mod tests;

/// Lowercase hex SHA-256 of a byte slice.
///
/// Content hashes rather than mtimes or sizes: a skill that was re-saved with
/// one word changed must move the manifest hash, and a file that was merely
/// touched must not.
///
/// One implementation for the whole crate: `crypto::sha256_hex` is the same
/// digest, and two copies would be two chances to drift.
pub use crate::crypto::sha256_hex;

/// The canonical JSON form the eval hashes and stores: compact, and with keys
/// in sorted order.
///
/// Sorted keys come for free from `serde_json`'s default map (a `BTreeMap`),
/// which is exactly why the manifest is built as a `Value` rather than a struct
/// with fields in declaration order: two builds that differ only in insertion
/// order must hash the same. `preserve_order` is not enabled in this crate, so
/// this is a property of the dependency graph, not of a convention someone can
/// forget - if it ever changes, the determinism test fails.
pub fn canonical_json(value: &serde_json::Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| value.to_string())
}

/// SHA-256 over [`canonical_json`].
pub fn hash_json(value: &serde_json::Value) -> String {
    sha256_hex(canonical_json(value).as_bytes())
}

/// The wall-clock stamp written beside hashed data, never into it.
///
/// The manifest is deterministic and the ledger is not: a timestamp is exactly
/// the kind of value that makes a hash useless for comparison, so it lives only
/// in the ledger entry and the results file's `generated_at`.
pub fn now_rfc3339() -> String {
    chrono::Local::now().to_rfc3339()
}

/// Resolve a run argument: an existing `results.json` path, or a baseline name
/// under `<eval-dir>/baselines/<name>.json`.
///
/// Names and paths share one argument because that is how a wave uses it:
/// `--baseline last-wave` while iterating, and a concrete file when quoting a
/// specific run in a report.
pub fn resolve_run_path(arg: &str, eval_dir: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let direct = std::path::PathBuf::from(arg);
    if direct.is_file() {
        return Ok(direct);
    }
    let baseline = eval_dir.join("baselines").join(format!("{arg}.json"));
    if baseline.is_file() {
        return Ok(baseline);
    }
    Err(format!(
        "no run at '{arg}' and no baseline named '{arg}' under {}",
        eval_dir.join("baselines").display()
    ))
}
