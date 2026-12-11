//! The task file and the seeded schedule.
//!
//! A task is one conversation plus one grader:
//!
//! ```jsonl
//! {"id": "rename-symbol", "prompt": "Rename foo to bar in src/lib.rs", "check": "grep -q 'fn bar' src/lib.rs"}
//! ```
//!
//! `id` is the key results are aggregated under, `prompt` is what the agent is
//! asked, and `check` is the operator's own shell command run in the sandbox
//! after the turn - exit 0 is a pass. The check is deliberately a command and
//! not a model: a grader that can be argued with is not a grader.

use serde::{Deserialize, Serialize};

use super::sha256_hex;

/// One task from the JSONL file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSpec {
    pub id: String,
    pub prompt: String,
    pub check: String,
}

/// Parse a JSONL task file.
///
/// Blank lines and `#` comment lines are skipped so a task set can be annotated;
/// every other line must be a complete object. Errors name the 1-based line
/// number and what was wrong with it, because "invalid tasks file" on a 200-line
/// set is a scavenger hunt.
pub fn parse_task_file(jsonl: &str) -> Result<Vec<TaskSpec>, String> {
    // A UTF-8 BOM is what a Windows editor or `Set-Content` puts in front of
    // the first line, and it is not part of the JSON. Stripping it here means a
    // task file written by any normal tool parses, instead of failing with a
    // column-1 error that names nothing.
    let jsonl = jsonl.strip_prefix('\u{feff}').unwrap_or(jsonl);
    let mut tasks: Vec<TaskSpec> = Vec::new();
    for (index, raw) in jsonl.lines().enumerate() {
        let line_no = index + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let task: TaskSpec = serde_json::from_str(line)
            .map_err(|e| format!("tasks line {line_no}: not a task object: {e}"))?;
        if task.id.trim().is_empty() {
            return Err(format!("tasks line {line_no}: 'id' is required"));
        }
        if task.prompt.trim().is_empty() {
            return Err(format!("tasks line {line_no}: 'prompt' is required"));
        }
        if task.check.trim().is_empty() {
            return Err(format!("tasks line {line_no}: 'check' is required"));
        }
        if tasks.iter().any(|t| t.id == task.id) {
            // Ids aggregate results and key the compare table; two tasks with
            // one id would silently merge into one pass rate.
            return Err(format!(
                "tasks line {line_no}: duplicate id '{}' (ids are the key results aggregate under)",
                task.id
            ));
        }
        tasks.push(task);
    }
    if tasks.is_empty() {
        return Err("tasks file is empty: expected at least one {\"id\",\"prompt\",\"check\"} line".to_string());
    }
    Ok(tasks)
}

/// A stable hash of the task SET, independent of the order the file lists them.
///
/// The run shuffles the schedule, so two runs of the same set must produce the
/// same set hash - otherwise the ledger would say the task set changed every
/// time the seed did. Each task is hashed in full (prompt and check included):
/// editing a grader changes what the numbers mean and must not be silent.
pub fn task_set_hash(tasks: &[TaskSpec]) -> String {
    let mut rows: Vec<serde_json::Value> = tasks
        .iter()
        .map(|t| {
            serde_json::json!({
                "id": t.id,
                "prompt": t.prompt,
                "check": t.check,
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        a.get("id")
            .and_then(|v| v.as_str())
            .cmp(&b.get("id").and_then(|v| v.as_str()))
    });
    sha256_hex(super::canonical_json(&serde_json::Value::Array(rows)).as_bytes())
}

/// The order attempts run in: every (task, repeat) pair, shuffled once.
///
/// One shuffle over the whole schedule rather than a shuffle per repeat: a
/// per-repeat shuffle can put the same task first in every repeat by chance,
/// which is exactly the ordering bias repeats exist to average out.
pub fn schedule(task_count: usize, repeats: usize, seed: u64) -> Vec<(usize, usize)> {
    let mut plan: Vec<(usize, usize)> = (0..repeats)
        .flat_map(|repeat| (0..task_count).map(move |task| (task, repeat)))
        .collect();
    seeded_shuffle(&mut plan, seed);
    plan
}

/// Fisher-Yates with a local splitmix64.
///
/// Not `rand`: reproducibility across machines and future dependency bumps is
/// the whole point of a seed here, and a crate's algorithm can change under a
/// semver-compatible update. Sixteen lines of splitmix64 are stable forever, and
/// the test pins the first order so a change is a deliberate act.
pub fn seeded_shuffle<T>(items: &mut [T], seed: u64) {
    let mut rng = SplitMix64(seed);
    for i in (1..items.len()).rev() {
        // Multiply-high instead of `% (i + 1)`: the modulo of a small range is
        // biased toward the low indices, and a scheduler that favours the front
        // of the task list is a scheduler that lies about randomisation.
        let j = ((rng.next() as u128 * (i as u128 + 1)) >> 64) as usize;
        items.swap(i, j);
    }
}

/// splitmix64: the mixer behind the schedule. Small, stable, and good enough
/// for ordering attempts - it is not used for anything security-shaped.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}
