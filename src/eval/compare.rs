//! Before/after deltas, an explicit verdict, and the one exit code that is fatal.
//!
//! The verdict answers two questions in a fixed order:
//!
//! 1. **Did quality move?** Pass rate first, because that is the gate. Per-task
//!    rates decide the ambiguous cases: a run whose overall rate rose because
//!    one task went from 0/1 to 3/3 can still hide a task that regressed.
//! 2. **If quality did not move, did time or cost?** At equal quality a faster
//!    or cheaper run is the improvement the RSI loop wants, and a slower one is
//!    reported as `slower` - deliberately NOT an error.
//!
//! Exit 1 is reserved for a strict quality regression: overall pass rate down,
//! or at least one task down with nothing up to pay for it. Speed and cost are
//! never fatal here. Gating a wave on wall-clock noise would make the loop
//! reject good edits on a busy machine, and a harness that fails because the
//! machine was busy teaches nothing.

use serde_json::Value;

use super::results::RunResults;

/// Smallest pass-rate/time difference treated as a real move rather than float
/// noise from summing rounded seconds.
const EPS: f64 = 1e-9;

/// What the comparison concluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Pass rate strictly up (overall, or per task with nothing down).
    QualityUp,
    /// Pass rate strictly down (overall, or a task down with nothing up).
    QualityDown,
    /// Some task up, some down, overall unchanged: reported, not fatal.
    Mixed,
    /// Quality unchanged and the run got faster (or cheaper at equal time).
    FasterAtEqualQuality,
    /// Quality unchanged and the run got slower.
    Slower,
    /// Quality, time and cost all unchanged.
    Unchanged,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::QualityUp => "quality up",
            Verdict::QualityDown => "quality down",
            Verdict::Mixed => "mixed",
            Verdict::FasterAtEqualQuality => "faster at equal quality",
            Verdict::Slower => "slower",
            Verdict::Unchanged => "unchanged",
        }
    }

    /// 1 only for a strict quality regression.
    pub fn exit_code(self) -> i32 {
        match self {
            Verdict::QualityDown => 1,
            _ => 0,
        }
    }
}

/// One side of a task's before/after line.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskPoint {
    pub passes: usize,
    pub attempts: usize,
    pub median_seconds: f64,
    pub cost_usd: f64,
}

/// One task's before/after line. `None` means the task was absent on that side.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskDelta {
    pub id: String,
    pub before: Option<TaskPoint>,
    pub after: Option<TaskPoint>,
    pub pass_rate_delta: f64,
}

/// The compared numbers, kept as data so the tests assert on them and the CLI
/// only formats them.
#[derive(Debug, Clone, PartialEq)]
pub struct Comparison {
    pub verdict: Verdict,
    pub before_passes: usize,
    pub after_passes: usize,
    pub before_attempts: usize,
    pub after_attempts: usize,
    pub before_pass_rate: f64,
    pub after_pass_rate: f64,
    pub pass_rate_delta: f64,
    pub before_median_seconds: f64,
    pub after_median_seconds: f64,
    pub median_seconds_delta: f64,
    pub before_cost_usd: f64,
    pub after_cost_usd: f64,
    pub total_wall_seconds_delta: f64,
    pub prompt_tokens_delta: i64,
    pub completion_tokens_delta: i64,
    pub cached_tokens_delta: i64,
    pub cost_usd_delta: f64,
    pub tasks: Vec<TaskDelta>,
    pub manifest_changed: bool,
    pub task_set_changed: bool,
    pub before_manifest_hash: String,
    pub after_manifest_hash: String,
}

fn signed_i64(after: u64, before: u64) -> i64 {
    after as i64 - before as i64
}

fn point(result: Option<&super::results::TaskResult>) -> Option<TaskPoint> {
    result.map(|t| TaskPoint {
        passes: t.passes,
        attempts: t.attempts,
        median_seconds: t.median_seconds,
        cost_usd: t.estimated_cost_usd,
    })
}

/// Compare two runs. See the module docs for the verdict order.
pub fn compare(before: &RunResults, after: &RunResults) -> Comparison {
    let mut ids: Vec<String> = before.tasks.iter().map(|t| t.id.clone()).collect();
    ids.extend(after.tasks.iter().map(|t| t.id.clone()));
    ids.sort();
    ids.dedup();

    let mut tasks = Vec::with_capacity(ids.len());
    let mut any_up = false;
    let mut any_down = false;
    for id in ids {
        let b = before.tasks.iter().find(|t| t.id == id);
        let a = after.tasks.iter().find(|t| t.id == id);
        let delta = match (b, a) {
            (Some(b), Some(a)) => a.pass_rate - b.pass_rate,
            // A task that appeared or vanished is not a quality move on its
            // own; `task_set_changed` says the comparison is partial.
            _ => 0.0,
        };
        if delta > EPS {
            any_up = true;
        } else if delta < -EPS {
            any_down = true;
        }
        tasks.push(TaskDelta {
            id,
            before: point(b),
            after: point(a),
            pass_rate_delta: delta,
        });
    }

    let br = before.totals.pass_rate;
    let ar = after.totals.pass_rate;
    let wall_delta = after.totals.total_wall_seconds - before.totals.total_wall_seconds;
    let cost_delta = after.totals.estimated_cost_usd - before.totals.estimated_cost_usd;

    let verdict = if ar < br - EPS || (any_down && !any_up) {
        Verdict::QualityDown
    } else if ar > br + EPS || (any_up && !any_down) {
        Verdict::QualityUp
    } else if any_up && any_down {
        Verdict::Mixed
    } else if wall_delta < -EPS || (wall_delta.abs() <= EPS && cost_delta < -EPS) {
        Verdict::FasterAtEqualQuality
    } else if wall_delta > EPS {
        Verdict::Slower
    } else {
        Verdict::Unchanged
    };

    Comparison {
        verdict,
        before_passes: before.totals.passes,
        after_passes: after.totals.passes,
        before_attempts: before.totals.attempts,
        after_attempts: after.totals.attempts,
        before_pass_rate: br,
        after_pass_rate: ar,
        pass_rate_delta: ar - br,
        before_median_seconds: before.totals.median_seconds,
        after_median_seconds: after.totals.median_seconds,
        median_seconds_delta: after.totals.median_seconds - before.totals.median_seconds,
        before_cost_usd: before.totals.estimated_cost_usd,
        after_cost_usd: after.totals.estimated_cost_usd,
        total_wall_seconds_delta: wall_delta,
        prompt_tokens_delta: signed_i64(after.totals.prompt_tokens, before.totals.prompt_tokens),
        completion_tokens_delta: signed_i64(
            after.totals.completion_tokens,
            before.totals.completion_tokens,
        ),
        cached_tokens_delta: signed_i64(after.totals.cached_tokens, before.totals.cached_tokens),
        cost_usd_delta: cost_delta,
        tasks,
        manifest_changed: before.manifest_hash != after.manifest_hash,
        task_set_changed: before.task_set_hash != after.task_set_hash,
        before_manifest_hash: before.manifest_hash.clone(),
        after_manifest_hash: after.manifest_hash.clone(),
    }
}

fn short_hash(hash: &str) -> &str {
    &hash[..hash.len().min(12)]
}

fn count_pair(side: Option<&TaskPoint>) -> String {
    match side {
        Some(p) => format!("{}/{}", p.passes, p.attempts),
        None => "-".to_string(),
    }
}

fn seconds(side: Option<&TaskPoint>) -> String {
    match side {
        Some(p) => format!("{:.3}", p.median_seconds),
        None => "-".to_string(),
    }
}

fn usd(side: Option<&TaskPoint>) -> String {
    match side {
        Some(p) => format!("{:.6}", p.cost_usd),
        None => "-".to_string(),
    }
}

/// The human-readable report the CLI prints (and the RSI wave report quotes).
pub fn render(cmp: &Comparison) -> String {
    let mut out = String::new();
    out.push_str("  task                      pass rate       median s         cost USD\n");
    out.push_str("                            before after    before  after    before     after\n");
    for task in &cmp.tasks {
        out.push_str(&format!(
            "  {:<24} {:<6} {:<8} {:<7} {:<8} {:<10} {}\n",
            task.id,
            count_pair(task.before.as_ref()),
            count_pair(task.after.as_ref()),
            seconds(task.before.as_ref()),
            seconds(task.after.as_ref()),
            usd(task.before.as_ref()),
            usd(task.after.as_ref()),
        ));
    }
    out.push_str(&format!(
        "  {:<24} {:<6} {:<8} {:<7} {:<8} {:<10} {}\n",
        "TOTAL",
        format!("{}/{}", cmp.before_passes, cmp.before_attempts),
        format!("{}/{}", cmp.after_passes, cmp.after_attempts),
        format!("{:.3}", cmp.before_median_seconds),
        format!("{:.3}", cmp.after_median_seconds),
        format!("{:.6}", cmp.before_cost_usd),
        format!("{:.6}", cmp.after_cost_usd),
    ));
    out.push_str(&format!(
        "  quality : pass rate {:.3} -> {:.3}  ({:+.3})\n",
        cmp.before_pass_rate, cmp.after_pass_rate, cmp.pass_rate_delta
    ));
    out.push_str(&format!(
        "  time    : median {:+.3}s; total wall {:+.3}s\n",
        -cmp.median_seconds_delta, -cmp.total_wall_seconds_delta
    ));
    out.push_str(&format!(
        "  tokens  : prompt {}, completion {}, cached {}\n",
        cmp.prompt_tokens_delta, cmp.completion_tokens_delta, cmp.cached_tokens_delta
    ));
    out.push_str(&format!("  cost    : {:+.6} USD\n", -cmp.cost_usd_delta));
    if cmp.manifest_changed {
        out.push_str(&format!(
            "  manifest: CHANGED ({} -> {})\n",
            short_hash(&cmp.before_manifest_hash),
            short_hash(&cmp.after_manifest_hash)
        ));
    } else {
        out.push_str(&format!(
            "  manifest: unchanged ({})\n",
            short_hash(&cmp.before_manifest_hash)
        ));
    }
    out.push_str(&format!(
        "  task set: {}\n",
        if cmp.task_set_changed { "CHANGED" } else { "unchanged" }
    ));
    out.push_str(&format!("  verdict : {}", cmp.verdict.label()));
    if cmp.verdict.exit_code() != 0 {
        out.push_str(" (exit 1: quality is strictly worse)");
    } else if cmp.verdict == Verdict::Slower {
        out.push_str(" (reported, not fatal: quality did not regress)");
    }
    out.push('\n');
    out
}

/// Parse a stored run (results.json or a baseline file).
pub fn load_run(path: &std::path::Path) -> Result<RunResults, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let value: Value =
        serde_json::from_str(&text).map_err(|e| format!("{} is not JSON: {e}", path.display()))?;
    serde_json::from_value(value)
        .map_err(|e| format!("{} is not a harness-eval results file: {e}", path.display()))
}
