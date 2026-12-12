//! Before/after deltas, an explicit verdict, and the one exit code that is fatal.
//!
//! The verdict answers two questions in a fixed order:
//!
//! 1. **Did quality move?** Pass rate first, because that is the gate. Per-task
//!    rates decide the ambiguous cases: a run whose overall rate rose because
//!    one task went from 0/1 to 3/3 can still hide a task that regressed.
//! 2. **If quality did not move, did time or cost?** At equal quality a faster
//!    or cheaper run is the improvement the RSI loop wants, and a slower one is
//!    reported as `slower` - deliberately NOT an error by default.
//!
//! Exit 1 is reserved for a strict quality regression (or a configured gate,
//! see [`Gates`]): overall pass rate down beyond one attempt's worth, or a task
//! down by more than one attempt. One flaky task losing one attempt is inside
//! the noise band - it is reported `mixed`, not failed, because a single
//! sample cannot tell a regression from a coin flip. When a side has fewer
//! than [`MIN_GATE_REPEATS`] repeats there is no way to tell, so the comparison
//! refuses (exit 2) instead of guessing. A changed task set is refused the
//! same way: editing the yardstick is what `eval baseline` is for.
//!
//! Speed and cost are never fatal by default. Gating a wave on wall-clock
//! noise would make the loop reject good edits on a busy machine, and a
//! harness that fails because the machine was busy teaches nothing. An
//! operator who wants that gate asks for it with [`Gates`] (`--max-cost-usd`,
//! `--min-task-pass-rate`, `--fail-on-time-regression`), and then a crossing is
//! exit 1 with a named reason that prints the ceiling and the measured value.

use serde_json::Value;

use super::results::RunResults;

/// Smallest pass-rate/time difference treated as a real move rather than float
/// noise from summing rounded seconds.
const EPS: f64 = 1e-9;

/// Fewest repeats a comparison needs before it may fail a wave.
///
/// With one repeat every task rate is 0 or 1, so a single flaky check looks
/// exactly like a regression. The design note already asks for N>=3; this is
/// where the code stops pretending otherwise.
pub const MIN_GATE_REPEATS: usize = 3;

/// What the comparison concluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Pass rate up overall with no task down beyond the noise band, or a task
    /// up with nothing down.
    QualityUp,
    /// Pass rate strictly down (overall, or a task down with nothing up).
    QualityDown,
    /// Some task up, some down, or a lone one-attempt drop: reported, not fatal.
    Mixed,
    /// Quality unchanged and the run got faster (or cheaper at equal time).
    FasterAtEqualQuality,
    /// Quality unchanged and the run got slower.
    Slower,
    /// Quality, time and cost all unchanged.
    Unchanged,
    /// No verdict can be defended: a changed task set, or a one-attempt drop
    /// at too few repeats to tell noise from regression.
    Refused,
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
            Verdict::Refused => "refused",
        }
    }

    /// 1 for a strict quality regression, 2 when no verdict can be defended.
    pub fn exit_code(self) -> i32 {
        match self {
            Verdict::QualityDown => 1,
            Verdict::Refused => 2,
            _ => 0,
        }
    }
}

/// Opt-in ceilings for a comparison. All `None` is the default and changes
/// nothing: quality is the only gate, and a slower run is reported, not fatal.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Gates {
    /// Fail when the after run's estimated USD total is above this.
    pub max_cost_usd: Option<f64>,
    /// Fail when any task in the after run passes less often than this.
    pub min_task_pass_rate: Option<f64>,
    /// Fail when total wall seconds grew by more than this percentage.
    pub fail_on_time_regression_pct: Option<f64>,
}

impl Gates {
    /// True when at least one ceiling is configured.
    pub fn any(&self) -> bool {
        self.max_cost_usd.is_some()
            || self.min_task_pass_rate.is_some()
            || self.fail_on_time_regression_pct.is_some()
    }

    /// The configured ceilings on one line, for the report.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(value) = self.max_cost_usd {
            parts.push(format!("max cost ${value:.6}"));
        }
        if let Some(value) = self.min_task_pass_rate {
            parts.push(format!("min task pass rate {value:.3}"));
        }
        if let Some(value) = self.fail_on_time_regression_pct {
            parts.push(format!("time regression {value:.1}%"));
        }
        parts.join(", ")
    }

    /// Every configured ceiling this pair crosses, as a named reason that
    /// prints both the ceiling and the measured value.
    pub fn evaluate(&self, before: &RunResults, after: &RunResults) -> Vec<String> {
        let mut failures = Vec::new();
        if let Some(ceiling) = self.max_cost_usd {
            let measured = after.totals.estimated_cost_usd;
            if after.totals.cost_unknown {
                // Fail closed: an unmeasured spend cannot be certified under a
                // budget, and passing it would make the ceiling a comment.
                failures.push(format!(
                    "cost: measured ${measured:.6} is a lower bound (at least one attempt's cost is unknown) and cannot be checked against --max-cost-usd ${ceiling:.6}"
                ));
            } else if measured > ceiling + EPS {
                failures.push(format!(
                    "cost: measured ${measured:.6} exceeds --max-cost-usd ${ceiling:.6}"
                ));
            }
        }
        if let Some(floor) = self.min_task_pass_rate {
            for task in &after.tasks {
                if task.pass_rate < floor - EPS {
                    failures.push(format!(
                        "task '{}': pass rate {:.3} ({}/{}) is below --min-task-pass-rate {:.3}",
                        task.id, task.pass_rate, task.passes, task.attempts, floor
                    ));
                }
            }
        }
        if let Some(pct) = self.fail_on_time_regression_pct {
            let base = before.totals.total_wall_seconds;
            let measured = after.totals.total_wall_seconds;
            if base > EPS {
                let measured_pct = (measured - base) / base * 100.0;
                if measured_pct > pct + EPS {
                    failures.push(format!(
                        "time: total wall {measured:.3}s is {measured_pct:+.1}% over the baseline {base:.3}s (--fail-on-time-regression {pct:.1}%)"
                    ));
                }
            } else if measured > EPS {
                failures.push(format!(
                    "time: total wall {measured:.3}s grew from a zero baseline (--fail-on-time-regression {pct:.1}%)"
                ));
            }
        }
        failures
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
    /// Why the verdict is [`Verdict::Refused`], printed beside it.
    pub refusal: Option<String>,
    /// Ceilings the pair crossed; any entry makes the exit code 1.
    pub gate_failures: Vec<String>,
    /// The ceilings this comparison was asked to honour.
    pub gates: Gates,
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
    /// Either side's USD is a lower bound: the cost delta cannot be read as a
    /// saving or a spend.
    pub before_cost_unknown: bool,
    pub after_cost_unknown: bool,
    pub tasks: Vec<TaskDelta>,
    pub manifest_changed: bool,
    pub task_set_changed: bool,
    pub before_manifest_hash: String,
    pub after_manifest_hash: String,
}

impl Comparison {
    /// The process exit code: 2 when no verdict can be defended, 1 when a gate
    /// or a quality regression failed the pair, 0 otherwise.
    pub fn exit_code(&self) -> i32 {
        if self.verdict == Verdict::Refused {
            2
        } else if !self.gate_failures.is_empty() {
            1
        } else {
            self.verdict.exit_code()
        }
    }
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

/// Compare two runs with no operator ceilings. See the module docs.
pub fn compare(before: &RunResults, after: &RunResults) -> Comparison {
    compare_with_gates(before, after, &Gates::default())
}

/// Compare two runs and check the opt-in ceilings too.
pub fn compare_with_gates(before: &RunResults, after: &RunResults, gates: &Gates) -> Comparison {
    let mut ids: Vec<String> = before.tasks.iter().map(|t| t.id.clone()).collect();
    ids.extend(after.tasks.iter().map(|t| t.id.clone()));
    ids.sort();
    ids.dedup();

    let mut tasks = Vec::with_capacity(ids.len());
    let mut any_up = false;
    let mut any_down = false;
    // Attempts lost, per task and in total: the unit the noise tolerance is in.
    let mut worst_drop = 0usize;
    let mut total_drop = 0usize;
    for id in ids {
        let b = before.tasks.iter().find(|t| t.id == id);
        let a = after.tasks.iter().find(|t| t.id == id);
        let delta = match (b, a) {
            (Some(b), Some(a)) => {
                let lost = b.passes.saturating_sub(a.passes);
                worst_drop = worst_drop.max(lost);
                total_drop += lost;
                a.pass_rate - b.pass_rate
            }
            // A task that appeared or vanished is not a quality move on its
            // own; the task-set check below refuses the comparison anyway.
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
    // A missing cost fetch leaves a zero behind: a lower USD total is only a
    // saving when both sides are actual measurements.
    let cost_comparable = !before.totals.cost_unknown && !after.totals.cost_unknown;

    // One attempt's worth of loss is the noise band: at repeats=1 a task is 0
    // or 1, so a single flaky check is exactly this size.
    let within_noise = worst_drop <= 1 && total_drop <= 1;
    let low_repeats = before.repeats < MIN_GATE_REPEATS || after.repeats < MIN_GATE_REPEATS;
    let raw_down = ar < br - EPS || (any_down && !any_up);
    let raw_up = ar > br + EPS || (any_up && !any_down);

    let (verdict, refusal) = if before.task_set_hash != after.task_set_hash {
        (
            Verdict::Refused,
            Some(format!(
                "task set changed ({} -> {}): record a new baseline instead of comparing two yardsticks",
                short_hash(&before.task_set_hash),
                short_hash(&after.task_set_hash)
            )),
        )
    } else if raw_down && within_noise {
        if low_repeats {
            (
                Verdict::Refused,
                Some(format!(
                    "only {} repeat(s) on one side: a one-attempt drop cannot be told apart from a flaky task; use --repeats >= {}",
                    before.repeats.min(after.repeats),
                    MIN_GATE_REPEATS
                )),
            )
        } else {
            // One flaky task at N>=3 repeats: report it, do not fail the wave.
            (Verdict::Mixed, None)
        }
    } else if raw_down {
        (Verdict::QualityDown, None)
    } else if raw_up {
        // Overall up, but a task that lost more than the noise band is a real
        // per-task regression: a clean "quality up" would hide it.
        if any_down && worst_drop > 1 {
            (Verdict::Mixed, None)
        } else {
            (Verdict::QualityUp, None)
        }
    } else if any_up && any_down {
        (Verdict::Mixed, None)
    } else if wall_delta < -EPS
        || (wall_delta.abs() <= EPS && cost_comparable && cost_delta < -EPS)
    {
        (Verdict::FasterAtEqualQuality, None)
    } else if wall_delta > EPS {
        (Verdict::Slower, None)
    } else {
        (Verdict::Unchanged, None)
    };

    Comparison {
        verdict,
        refusal,
        gate_failures: gates.evaluate(before, after),
        gates: *gates,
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
        before_cost_unknown: before.totals.cost_unknown,
        after_cost_unknown: after.totals.cost_unknown,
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
    // Every delta is after - before, like the pass rate and the tokens: a
    // positive time or cost is more of it, never "saved".
    out.push_str(&format!(
        "  time    : median {:+.3}s; total wall {:+.3}s\n",
        cmp.median_seconds_delta, cmp.total_wall_seconds_delta
    ));
    out.push_str(&format!(
        "  tokens  : prompt {}, completion {}, cached {}\n",
        cmp.prompt_tokens_delta, cmp.completion_tokens_delta, cmp.cached_tokens_delta
    ));
    let cost_marks = match (cmp.before_cost_unknown, cmp.after_cost_unknown) {
        (false, false) => "",
        (true, false) => " (before is a lower bound: cost unknown)",
        (false, true) => " (after is a lower bound: cost unknown)",
        (true, true) => " (both sides are lower bounds: cost unknown)",
    };
    out.push_str(&format!(
        "  cost    : {:+.6} USD{cost_marks}\n",
        cmp.cost_usd_delta
    ));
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
    if cmp.gates.any() {
        if cmp.gate_failures.is_empty() {
            out.push_str(&format!("  gates   : passed ({})\n", cmp.gates.describe()));
        } else {
            out.push_str(&format!("  gates   : FAILED ({}) (exit 1)\n", cmp.gates.describe()));
            for failure in &cmp.gate_failures {
                out.push_str(&format!("    - {failure}\n"));
            }
        }
    }
    out.push_str(&format!("  verdict : {}", cmp.verdict.label()));
    match cmp.verdict {
        Verdict::QualityDown => out.push_str(" (exit 1: quality is strictly worse)"),
        Verdict::Refused => {
            out.push_str(" (exit 2: no verdict)");
            if let Some(reason) = &cmp.refusal {
                out.push_str(&format!("\n  reason  : {reason}"));
            }
        }
        Verdict::Slower => out.push_str(" (reported, not fatal: quality did not regress)"),
        _ => {}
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
