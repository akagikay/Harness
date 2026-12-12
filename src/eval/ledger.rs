//! The evidence ledger: one JSON line per run, appended, never rewritten.
//!
//! This is the file a later proposal consults before claiming an edit helped.
//! That use is exactly why it is append-only: a ledger that can be edited in
//! place is a ledger whose past can be made to agree with any present, and the
//! whole value of "this change measured better" is that the earlier number was
//! written before the change existed.
//!
//! The entry carries the two hashes that make a comparison honest - the
//! manifest (which harness) and the task set (which questions) - plus the
//! totals, the model, a timestamp and a free note. Time and cost are on the line
//! too: they are the metric the RSI loop optimises, so a ledger that only kept
//! the pass rate would lose the half of the evidence the next wave needs.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// One line of `eval/ledger.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LedgerEntry {
    /// `hash` of the manifest at run time: which harness produced the numbers.
    pub manifest_hash: String,
    /// Hash of the task set: which questions produced them.
    pub task_set_hash: String,
    pub model: String,
    pub passes: usize,
    pub attempts: usize,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_tokens: u64,
    /// Prompt + completion; kept flat because it is the number a human reads.
    pub tokens: u64,
    pub estimated_cost_usd: f64,
    /// At least one attempt's cost could not be fetched: `estimated_cost_usd`
    /// is a lower bound, not the bill. `#[serde(default)]` keeps lines written
    /// before the marker loadable (they were all complete fetches).
    #[serde(default)]
    pub cost_unknown: bool,
    /// Summed per-attempt wall clock, in seconds.
    pub wall_seconds: f64,
    /// Wall clock, deliberately outside every hash.
    pub timestamp: String,
    /// Free text - "after tightening edit_file's description" - so a line is
    /// readable without the commit that made it.
    pub note: String,
}

impl LedgerEntry {
    /// The pass rate as the ledger reports it: passes over attempts, 0 when
    /// nothing ran.
    pub fn pass_rate(&self) -> f64 {
        if self.attempts == 0 {
            0.0
        } else {
            self.passes as f64 / self.attempts as f64
        }
    }
}

/// Append one entry as a single line.
///
/// `append(true)` is the whole contract: the OS adds the line at the end of the
/// file, so a concurrent reader never sees a half-rewritten prefix and a past
/// line cannot be replaced even by a bug that wanted to. The parent directory
/// is created because the default path (`eval/ledger.jsonl`) lives in a
/// directory that does not exist until the first run.
pub fn append(path: &Path, entry: &LedgerEntry) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create ledger directory {}: {e}", parent.display()))?;
        }
    }
    let line = serde_json::to_string(entry)
        .map_err(|e| format!("cannot serialise the ledger entry: {e}"))?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("cannot open the ledger {} for append: {e}", path.display()))?;
    writeln!(file, "{line}")
        .map_err(|e| format!("cannot append to the ledger {}: {e}", path.display()))
}
