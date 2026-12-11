//! The metric block: per-attempt records, per-task aggregates, run totals.
//!
//! Time and cost are first-class here, not a footnote to pass rate. A harness
//! edit that buys one more passing task with three times the wall clock and
//! twice the tokens is not obviously an improvement, and the RSI loop has to
//! see both numbers to decide. So every attempt records its wall seconds and
//! the session cost endpoint's token/USD figures, every task aggregates them,
//! and the run totals sum them.
//!
//! Percentiles are nearest-rank over the sample (`p90` of 3 samples is the
//! largest), and the median of an even count is the mean of the two middle
//! values. Both are documented rather than left to whichever library was at
//! hand, because a percentile convention that silently changes moves the
//! numbers a wave is gated on.

use serde::{Deserialize, Serialize};

/// What one task attempt produced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttemptResult {
    pub task_id: String,
    /// 0-based repeat index; the schedule interleaves them.
    pub repeat: usize,
    pub session_id: String,
    /// The check exited 0 and the turn did not time out.
    pub passed: bool,
    /// The deadline fired instead of the turn finishing.
    pub timed_out: bool,
    /// Terminal session status the poll observed (`completed`, `error`, ...).
    pub turn_status: String,
    /// Whole attempt: start -> turn done -> check done.
    pub wall_seconds: f64,
    /// Start -> the turn leaving `running`.
    pub turn_seconds: f64,
    /// The operator's check command alone.
    pub check_seconds: f64,
    /// `None` when the check could not start or did not exit in time.
    pub check_exit: Option<i32>,
    /// Tail of the check's own output. For the operator's results file only:
    /// it is never sent back to the model (the leakage rule).
    pub check_output: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_tokens: u64,
    pub estimated_cost_usd: f64,
    /// The session cost endpoint did not answer, so the zero above is an
    /// absence, not a measurement. `#[serde(default)]` keeps every results
    /// file written before the marker existed loadable.
    #[serde(default)]
    pub cost_unknown: bool,
    pub model_turns: u64,
}

/// One task's aggregate over its repeats.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskResult {
    pub id: String,
    pub attempts: usize,
    pub passes: usize,
    pub pass_rate: f64,
    pub median_seconds: f64,
    pub p90_seconds: f64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_tokens: u64,
    pub total_tokens: u64,
    pub estimated_cost_usd: f64,
    pub model_turns: u64,
}

/// The run as a whole.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Totals {
    pub attempts: usize,
    pub passes: usize,
    pub pass_rate: f64,
    /// Over every attempt, not over task medians: one slow task should move it.
    pub median_seconds: f64,
    pub p90_seconds: f64,
    /// Sum of per-attempt wall seconds: the comparable speed number between
    /// runs of the same task set and repeat count.
    pub total_wall_seconds: f64,
    /// Real elapsed time of the run, scheduler and setup included.
    pub elapsed_seconds: f64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_tokens: u64,
    pub total_tokens: u64,
    pub estimated_cost_usd: f64,
    /// At least one attempt's cost could not be fetched: the USD total is a
    /// lower bound, not the bill. Aggregated, never silently zeroed.
    #[serde(default)]
    pub cost_unknown: bool,
    pub model_turns: u64,
}

/// The whole `results.json`, and exactly what a baseline file stores.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunResults {
    pub schema: String,
    pub run_id: String,
    pub generated_at: String,
    pub manifest_hash: String,
    pub task_set_hash: String,
    pub model: String,
    pub provider: String,
    pub reasoning_effort: String,
    pub mock: bool,
    pub seed: u64,
    pub repeats: usize,
    /// Sorted by id so two runs of one set serialise identically.
    pub tasks: Vec<TaskResult>,
    pub totals: Totals,
    /// In execution order, which is the shuffled schedule.
    pub attempts: Vec<AttemptResult>,
}

pub const RESULTS_SCHEMA: &str = "harness-eval-results/1";

/// Nearest-rank percentile over an ascending slice; 0.0 for an empty one.
pub fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = (fraction.clamp(0.0, 1.0) * sorted.len() as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[index]
}

/// Mean of the two middle values for an even count, the middle one for odd.
pub fn median(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 0 {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    } else {
        sorted[mid]
    }
}

/// p90 of the sample, nearest-rank.
pub fn p90(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    percentile(&sorted, 0.9)
}

/// Round a seconds/USD figure for the results file.
///
/// Sub-millisecond noise from scheduling is not signal, and unrounded floats
/// make two identical runs diff in their last bits.
pub fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

fn pass_rate(passes: usize, attempts: usize) -> f64 {
    if attempts == 0 {
        0.0
    } else {
        passes as f64 / attempts as f64
    }
}

/// Fold attempts into the per-task aggregates and the run totals.
pub fn aggregate(attempts: Vec<AttemptResult>, elapsed_seconds: f64) -> (Vec<TaskResult>, Totals) {
    let mut ids: Vec<String> = attempts.iter().map(|a| a.task_id.clone()).collect();
    ids.sort();
    ids.dedup();

    let mut tasks = Vec::with_capacity(ids.len());
    for id in ids {
        let mine: Vec<&AttemptResult> = attempts.iter().filter(|a| a.task_id == id).collect();
        let wall: Vec<f64> = mine.iter().map(|a| a.wall_seconds).collect();
        let passes = mine.iter().filter(|a| a.passed).count();
        let prompt_tokens = mine.iter().map(|a| a.prompt_tokens).sum();
        let completion_tokens = mine.iter().map(|a| a.completion_tokens).sum();
        let cached_tokens = mine.iter().map(|a| a.cached_tokens).sum();
        tasks.push(TaskResult {
            id,
            attempts: mine.len(),
            passes,
            pass_rate: pass_rate(passes, mine.len()),
            median_seconds: round3(median(&wall)),
            p90_seconds: round3(p90(&wall)),
            prompt_tokens,
            completion_tokens,
            cached_tokens,
            total_tokens: prompt_tokens + completion_tokens,
            estimated_cost_usd: mine.iter().map(|a| a.estimated_cost_usd).sum(),
            model_turns: mine.iter().map(|a| a.model_turns).sum(),
        });
    }

    let wall: Vec<f64> = attempts.iter().map(|a| a.wall_seconds).collect();
    let passes = attempts.iter().filter(|a| a.passed).count();
    let prompt_tokens = attempts.iter().map(|a| a.prompt_tokens).sum();
    let completion_tokens = attempts.iter().map(|a| a.completion_tokens).sum();
    let cached_tokens = attempts.iter().map(|a| a.cached_tokens).sum();
    let totals = Totals {
        attempts: attempts.len(),
        passes,
        pass_rate: pass_rate(passes, attempts.len()),
        median_seconds: round3(median(&wall)),
        p90_seconds: round3(p90(&wall)),
        total_wall_seconds: round3(wall.iter().sum()),
        elapsed_seconds: round3(elapsed_seconds),
        prompt_tokens,
        completion_tokens,
        cached_tokens,
        total_tokens: prompt_tokens + completion_tokens,
        estimated_cost_usd: attempts.iter().map(|a| a.estimated_cost_usd).sum(),
        cost_unknown: attempts.iter().any(|a| a.cost_unknown),
        model_turns: attempts.iter().map(|a| a.model_turns).sum(),
    };
    (tasks, totals)
}
