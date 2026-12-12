//! Tests for the eval loop's honesty properties, plus one end-to-end mock run.

use std::time::Duration;

use super::compare::{self, Gates, Verdict};
use super::ledger::{self, LedgerEntry};
use super::manifest;
use super::results::{self, AttemptResult, RunResults, TaskResult, Totals, RESULTS_SCHEMA};
use super::runner::{self, RunOptions};
use super::tasks;
use super::server;
use crate::config::HarnessConfig;

// ---------------------------------------------------------------- helpers ---

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "harness-eval-{tag}-{}-{}",
        std::process::id(),
        super::now_rfc3339().replace([':', '.', '+'], "-")
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn task(id: &str, passes: usize, attempts: usize, median: f64, cost: f64) -> TaskResult {
    TaskResult {
        id: id.to_string(),
        attempts,
        passes,
        pass_rate: if attempts == 0 { 0.0 } else { passes as f64 / attempts as f64 },
        median_seconds: median,
        p90_seconds: median,
        prompt_tokens: 100 * attempts as u64,
        completion_tokens: 50 * attempts as u64,
        cached_tokens: 0,
        total_tokens: 150 * attempts as u64,
        estimated_cost_usd: cost,
        model_turns: 2 * attempts as u64,
    }
}

fn run_at(tasks: Vec<TaskResult>, repeats: usize) -> RunResults {
    let passes: usize = tasks.iter().map(|t| t.passes).sum();
    let attempts: usize = tasks.iter().map(|t| t.attempts).sum();
    let prompt_tokens: u64 = tasks.iter().map(|t| t.prompt_tokens).sum();
    let completion_tokens: u64 = tasks.iter().map(|t| t.completion_tokens).sum();
    let cached_tokens: u64 = tasks.iter().map(|t| t.cached_tokens).sum();
    let cost: f64 = tasks.iter().map(|t| t.estimated_cost_usd).sum();
    let wall: f64 = tasks.iter().map(|t| t.median_seconds * t.attempts as f64).sum();
    RunResults {
        schema: RESULTS_SCHEMA.to_string(),
        run_id: format!("run-{passes}-{attempts}"),
        generated_at: "2026-12-12T00:00:00+00:00".to_string(),
        manifest_hash: "manifest-a".to_string(),
        task_set_hash: "tasks-a".to_string(),
        model: "mock".to_string(),
        provider: String::new(),
        reasoning_effort: "high".to_string(),
        mock: true,
        seed: 1,
        repeats,
        tasks,
        totals: Totals {
            attempts,
            passes,
            pass_rate: if attempts == 0 { 0.0 } else { passes as f64 / attempts as f64 },
            median_seconds: wall / attempts.max(1) as f64,
            p90_seconds: wall / attempts.max(1) as f64,
            total_wall_seconds: wall,
            elapsed_seconds: wall,
            prompt_tokens,
            completion_tokens,
            cached_tokens,
            total_tokens: prompt_tokens + completion_tokens,
            estimated_cost_usd: cost,
            cost_unknown: false,
            model_turns: 2 * attempts as u64,
        },
        attempts: Vec::new(),
    }
}

fn run_of(tasks: Vec<TaskResult>) -> RunResults {
    run_at(tasks, 1)
}

fn attempt(cost_unknown: bool) -> AttemptResult {
    AttemptResult {
        task_id: "a".to_string(),
        repeat: 0,
        session_id: "s".to_string(),
        passed: true,
        timed_out: false,
        turn_status: "completed".to_string(),
        wall_seconds: 1.0,
        turn_seconds: 0.5,
        check_seconds: 0.1,
        check_exit: Some(0),
        check_output: String::new(),
        prompt_tokens: 10,
        completion_tokens: 5,
        cached_tokens: 0,
        estimated_cost_usd: if cost_unknown { 0.0 } else { 0.01 },
        cost_unknown,
        model_turns: 1,
    }
}

// --------------------------------------------------------------- manifest ---

#[test]
fn the_manifest_is_deterministic_and_its_hash_recomputes() {
    let dir = temp_dir("manifest");
    let mut config = HarnessConfig::default();
    // An empty workspace: only built-in skills, no operator files that could
    // make this test depend on the checkout it runs in.
    config.sandbox_root = dir.clone();

    let a = manifest::build(&config);
    let b = manifest::build(&config);
    assert_eq!(a, b, "two builds of one config must be identical");
    assert_eq!(
        a.get("hash").and_then(|h| h.as_str()),
        manifest::recompute_hash(&a).as_deref(),
        "the self-reported hash must be the one a consumer recomputes"
    );

    let harness = a.get("harness").unwrap();
    assert_eq!(harness["model"]["model"], config.model);
    assert_eq!(harness["model"]["reasoning_effort"], config.reasoning_effort);
    assert!(harness["tools"]["count"].as_u64().unwrap_or(0) > 0);
    assert!(harness["tools"]["schema_tokens"].as_u64().unwrap_or(0) > 0);
    assert!(harness["skills"]["count"].as_u64().unwrap_or(0) > 0);

    // A changed skill body MUST move the hash: that is the whole point.
    let skill_dir = dir.join(".harness").join("skills");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("local.md"),
        "# Local\nA workspace skill that did not exist a moment ago.\n",
    )
    .unwrap();
    let c = manifest::build(&config);
    assert_ne!(
        a.get("hash"),
        c.get("hash"),
        "adding a workspace skill must change the manifest hash"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_changed_persisted_config_changes_the_manifest_hash() {
    let dir = temp_dir("manifest-db");
    let db_path = dir.join("harness.db");
    let project = dir.join("workspace");
    std::fs::create_dir_all(&project).unwrap();

    let hash_of = |db: Option<&std::path::Path>| {
        let config = server::eval_config(false, &project, db).unwrap();
        assert_eq!(
            config.sandbox_root, project,
            "the manifest's workspace is the one named, never the CWD"
        );
        manifest::build(&config)
            .get("hash")
            .and_then(|h| h.as_str())
            .unwrap()
            .to_string()
    };

    {
        let db = crate::db::HarnessDb::open(&db_path).unwrap();
        let mut config = HarnessConfig::default();
        config.model = "eval-model-one".to_string();
        db.save_config(&config).unwrap();
    }
    let first = hash_of(Some(&db_path));

    {
        let db = crate::db::HarnessDb::open(&db_path).unwrap();
        let mut config = db.load_config().unwrap().unwrap();
        config.model = "eval-model-two".to_string();
        db.save_config(&config).unwrap();
    }
    let second = hash_of(Some(&db_path));
    assert_ne!(
        first, second,
        "the manifest must describe the persisted server config, not HarnessConfig::default()"
    );

    // No database is the only fallback to defaults, and it is deterministic.
    assert_eq!(hash_of(None), hash_of(None));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn canonical_json_sorts_keys() {
    let value = serde_json::json!({"z": 1, "a": {"y": 2, "b": 3}});
    assert_eq!(super::canonical_json(&value), r#"{"a":{"b":3,"y":2},"z":1}"#);
}

#[test]
fn the_eval_hash_is_the_crate_sha256() {
    // The canonical SHA-256 vector: sharing crypto::sha256_hex must not have
    // changed the digest every stored manifest hash was computed with.
    assert_eq!(
        super::sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(super::sha256_hex(b"abc"), crate::crypto::sha256_hex(b"abc"));
}

// ---------------------------------------------------------------- shuffle ---

#[test]
fn the_seeded_shuffle_is_reproducible() {
    let mut a: Vec<usize> = (0..8).collect();
    let mut b: Vec<usize> = (0..8).collect();
    let mut c: Vec<usize> = (0..8).collect();
    tasks::seeded_shuffle(&mut a, 42);
    tasks::seeded_shuffle(&mut b, 42);
    tasks::seeded_shuffle(&mut c, 43);
    assert_eq!(a, b, "same seed, same order");
    assert_ne!(a, c, "a different seed must be a different schedule");
    // The exact order is pinned, as the doc comment promises: a new mixer or
    // shuffle that stays "deterministic" would otherwise silently reorder
    // every stored run's schedule. Cross-checked with an independent splitmix64.
    assert_eq!(a, vec![4, 3, 2, 0, 7, 6, 1, 5]);
    let mut sorted = a.clone();
    sorted.sort();
    assert_eq!(sorted, (0..8).collect::<Vec<_>>(), "a shuffle is a permutation");
}

#[test]
fn the_schedule_covers_every_task_and_repeat() {
    let plan = tasks::schedule(3, 2, 7);
    assert_eq!(plan.len(), 6);
    let mut seen = plan.clone();
    seen.sort();
    assert_eq!(seen, vec![(0, 0), (0, 1), (1, 0), (1, 1), (2, 0), (2, 1)]);
    // One shuffle over the whole schedule, so the same seed is the same plan -
    // and the exact plan is pinned so a mixer change is a deliberate act.
    assert_eq!(
        plan,
        vec![(2, 1), (1, 1), (1, 0), (0, 1), (0, 0), (2, 0)]
    );
    assert_eq!(plan, tasks::schedule(3, 2, 7));
}

#[test]
fn a_task_file_with_a_windows_bom_still_parses() {
    // `Set-Content -Encoding utf8` and many editors prefix the file with a BOM;
    // that must not turn the first task into a column-1 JSON error.
    let tasks = tasks::parse_task_file(
        "\u{feff}{\"id\":\"a\",\"prompt\":\"p\",\"check\":\"exit 0\"}\n",
    )
    .unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].id, "a");
}

#[test]
fn a_bad_task_line_names_its_line_number() {
    let err = tasks::parse_task_file("{\"id\":\"a\",\"prompt\":\"p\",\"check\":\"exit 0\"}\nnot json\n")
        .unwrap_err();
    assert!(err.contains("line 2"), "got: {err}");
    let dup = tasks::parse_task_file(
        "{\"id\":\"a\",\"prompt\":\"p\",\"check\":\"exit 0\"}\n{\"id\":\"a\",\"prompt\":\"q\",\"check\":\"exit 0\"}\n",
    )
    .unwrap_err();
    assert!(dup.contains("duplicate id"), "got: {dup}");
}

// ---------------------------------------------------------------- compare ---

#[test]
fn quality_up_is_not_fatal() {
    let before = run_of(vec![task("a", 0, 1, 1.0, 0.1)]);
    let after = run_of(vec![task("a", 1, 1, 1.0, 0.1)]);
    let cmp = compare::compare(&before, &after);
    assert_eq!(cmp.verdict, Verdict::QualityUp);
    assert_eq!(cmp.exit_code(), 0);
    assert!(compare::render(&cmp).contains("verdict : quality up"));
}

#[test]
fn quality_down_exits_one() {
    // A drop of more than one attempt is outside the noise band.
    let before = run_at(vec![task("a", 3, 3, 1.0, 0.1)], 3);
    let after = run_at(vec![task("a", 1, 3, 1.0, 0.1)], 3);
    let cmp = compare::compare(&before, &after);
    assert_eq!(cmp.verdict, Verdict::QualityDown);
    assert_eq!(cmp.exit_code(), 1);
    assert!(compare::render(&cmp).contains("exit 1"));
}

#[test]
fn one_task_up_and_one_down_is_mixed_and_not_fatal() {
    let before = run_of(vec![task("a", 0, 1, 1.0, 0.1), task("b", 1, 1, 1.0, 0.1)]);
    let after = run_of(vec![task("a", 1, 1, 1.0, 0.1), task("b", 0, 1, 1.0, 0.1)]);
    let cmp = compare::compare(&before, &after);
    assert_eq!(cmp.verdict, Verdict::Mixed);
    assert_eq!(cmp.exit_code(), 0);
}

#[test]
fn a_single_task_losing_one_attempt_is_mixed_not_fatal() {
    // 3/3 -> 2/3: one flaky check, indistinguishable from a coin flip.
    let before = run_at(vec![task("a", 3, 3, 1.0, 0.1)], 3);
    let after = run_at(vec![task("a", 2, 3, 1.0, 0.1)], 3);
    let cmp = compare::compare(&before, &after);
    assert_eq!(cmp.verdict, Verdict::Mixed);
    assert_eq!(cmp.exit_code(), 0);
}

#[test]
fn a_one_attempt_drop_at_one_repeat_is_refused_not_fatal() {
    // 1/1 -> 0/1: at one repeat there is no way to tell noise from regression.
    let before = run_of(vec![task("a", 1, 1, 1.0, 0.1)]);
    let after = run_of(vec![task("a", 0, 1, 1.0, 0.1)]);
    let cmp = compare::compare(&before, &after);
    assert_eq!(cmp.verdict, Verdict::Refused);
    assert_eq!(cmp.exit_code(), 2);
    let rendered = compare::render(&cmp);
    assert!(rendered.contains("only 1 repeat(s)"), "{rendered}");
    assert!(rendered.contains("--repeats >= 3"), "{rendered}");
}

#[test]
fn two_tasks_losing_one_attempt_each_still_add_up_to_a_regression() {
    let before = run_at(
        vec![task("a", 3, 3, 1.0, 0.1), task("b", 3, 3, 1.0, 0.1)],
        3,
    );
    let after = run_at(
        vec![task("a", 2, 3, 1.0, 0.1), task("b", 2, 3, 1.0, 0.1)],
        3,
    );
    let cmp = compare::compare(&before, &after);
    assert_eq!(cmp.verdict, Verdict::QualityDown);
    assert_eq!(cmp.exit_code(), 1);
}

#[test]
fn a_changed_task_set_is_refused() {
    let before = run_of(vec![task("a", 1, 1, 1.0, 0.1), task("b", 1, 1, 1.0, 0.1)]);
    let mut after = run_of(vec![task("a", 1, 1, 1.0, 0.1)]);
    after.task_set_hash = "tasks-b".to_string();
    let cmp = compare::compare(&before, &after);
    assert_eq!(cmp.verdict, Verdict::Refused);
    assert_eq!(cmp.exit_code(), 2);
    let rendered = compare::render(&cmp);
    assert!(rendered.contains("task set changed"), "{rendered}");
    assert!(rendered.contains("new baseline"), "{rendered}");
}

#[test]
fn a_speed_regression_at_equal_quality_is_reported_not_fatal() {
    let before = run_of(vec![task("a", 1, 1, 1.0, 0.1)]);
    let after = run_of(vec![task("a", 1, 1, 3.0, 0.1)]);
    let cmp = compare::compare(&before, &after);
    assert_eq!(cmp.verdict, Verdict::Slower);
    assert_eq!(cmp.exit_code(), 0, "speed must never be fatal by default");
    assert!(cmp.gate_failures.is_empty(), "no gate was configured");
    let rendered = compare::render(&cmp);
    assert!(rendered.contains("verdict : slower"));
    assert!(rendered.contains("reported, not fatal"));
}

#[test]
fn a_faster_run_at_equal_quality_is_the_win() {
    let before = run_of(vec![task("a", 1, 1, 2.0, 0.1)]);
    let after = run_of(vec![task("a", 1, 1, 1.0, 0.1)]);
    let cmp = compare::compare(&before, &after);
    assert_eq!(cmp.verdict, Verdict::FasterAtEqualQuality);
    assert_eq!(cmp.exit_code(), 0);
    assert!(cmp.total_wall_seconds_delta < 0.0);
}

#[test]
fn an_unknown_cost_is_never_a_cost_win() {
    // A failed cost fetch leaves 0.0 behind: equal quality and wall time must
    // not turn that absence into "faster at equal quality".
    let before = run_of(vec![task("a", 1, 1, 1.0, 0.1)]);
    let mut after = run_of(vec![task("a", 1, 1, 1.0, 0.0)]);
    after.totals.cost_unknown = true;
    let cmp = compare::compare(&before, &after);
    assert_eq!(cmp.verdict, Verdict::Unchanged);
    assert!(
        compare::render(&cmp).contains("cost unknown"),
        "the report must say the USD is a lower bound"
    );
}

#[test]
fn quality_up_does_not_hide_a_task_that_collapsed() {
    // Overall 3/9 -> 6/9, but task 'a' went 3/3 -> 0/3. A clean "quality up"
    // would report the wave as a win while one task regressed completely.
    let before = run_at(
        vec![
            task("a", 3, 3, 1.0, 0.1),
            task("b", 0, 3, 1.0, 0.1),
            task("c", 0, 3, 1.0, 0.1),
        ],
        3,
    );
    let after = run_at(
        vec![
            task("a", 0, 3, 1.0, 0.1),
            task("b", 3, 3, 1.0, 0.1),
            task("c", 3, 3, 1.0, 0.1),
        ],
        3,
    );
    let cmp = compare::compare(&before, &after);
    assert_eq!(cmp.verdict, Verdict::Mixed);
    assert_eq!(cmp.exit_code(), 0, "mixed is reported, not fatal");
}

#[test]
fn the_time_and_cost_lines_are_after_minus_before() {
    // Same sign convention as the pass rate and the token deltas: positive is
    // more, never "saved". The old negation made a slower run print -2.000s.
    let before = run_of(vec![task("a", 1, 1, 1.0, 0.1)]);
    let after = run_of(vec![task("a", 1, 1, 3.0, 0.3)]);
    let rendered = compare::render(&compare::compare(&before, &after));
    assert!(rendered.contains("median +2.000s"), "{rendered}");
    assert!(rendered.contains("total wall +2.000s"), "{rendered}");
    assert!(rendered.contains("cost    : +0.200000 USD"), "{rendered}");
}

// ------------------------------------------------------------- gate flags ---

#[test]
fn the_cost_ceiling_trips_with_a_named_reason() {
    let before = run_at(vec![task("a", 3, 3, 1.0, 0.10)], 3);
    let after = run_at(vec![task("a", 3, 3, 1.0, 0.10)], 3);
    let gates = Gates {
        max_cost_usd: Some(0.05),
        ..Gates::default()
    };
    let cmp = compare::compare_with_gates(&before, &after, &gates);
    assert_eq!(cmp.verdict, Verdict::Unchanged);
    assert_eq!(cmp.gate_failures.len(), 1);
    assert_eq!(cmp.exit_code(), 1, "a crossed ceiling is a failed wave");
    let rendered = compare::render(&cmp);
    assert!(rendered.contains("--max-cost-usd $0.050000"), "{rendered}");
    assert!(rendered.contains("measured $0.100000"), "{rendered}");
    assert!(rendered.contains("gates   : FAILED"), "{rendered}");

    // Under the ceiling the same pair passes and keeps the default verdict.
    let ok = Gates {
        max_cost_usd: Some(0.20),
        ..Gates::default()
    };
    let cmp = compare::compare_with_gates(&before, &after, &ok);
    assert!(cmp.gate_failures.is_empty());
    assert_eq!(cmp.exit_code(), 0);

    // An unmeasured cost fails closed even under a generous ceiling: the gate
    // cannot certify a budget it cannot see.
    let mut unknown = after.clone();
    unknown.totals.cost_unknown = true;
    let cmp = compare::compare_with_gates(&before, &unknown, &ok);
    assert_eq!(cmp.gate_failures.len(), 1);
    assert!(cmp.gate_failures[0].contains("lower bound"), "{:?}", cmp.gate_failures);
    assert_eq!(cmp.exit_code(), 1);
}

#[test]
fn the_task_floor_trips_with_a_named_reason() {
    let before = run_at(vec![task("hard", 1, 3, 1.0, 0.1)], 3);
    let after = run_at(vec![task("hard", 2, 3, 1.0, 0.1)], 3);
    let gates = Gates {
        min_task_pass_rate: Some(0.8),
        ..Gates::default()
    };
    let cmp = compare::compare_with_gates(&before, &after, &gates);
    assert_eq!(cmp.gate_failures.len(), 1);
    assert_eq!(cmp.exit_code(), 1);
    let rendered = compare::render(&cmp);
    assert!(
        rendered.contains("task 'hard': pass rate 0.667 (2/3) is below --min-task-pass-rate 0.800"),
        "{rendered}"
    );
}

#[test]
fn the_time_regression_gate_trips_with_a_named_reason() {
    let before = run_at(vec![task("a", 3, 3, 10.0, 0.1)], 3);
    let after = run_at(vec![task("a", 3, 3, 13.0, 0.1)], 3);
    let gates = Gates {
        fail_on_time_regression_pct: Some(10.0),
        ..Gates::default()
    };
    let cmp = compare::compare_with_gates(&before, &after, &gates);
    assert_eq!(cmp.gate_failures.len(), 1);
    assert_eq!(cmp.exit_code(), 1);
    let rendered = compare::render(&cmp);
    assert!(
        rendered.contains("total wall 39.000s is +30.0% over the baseline 30.000s (--fail-on-time-regression 10.0%)"),
        "{rendered}"
    );
}

#[test]
fn baseline_is_refused_below_three_repeats() {
    assert!(runner::baseline_refusal(1).unwrap().contains("--repeats 1"));
    assert!(runner::baseline_refusal(2).is_some());
    assert!(runner::baseline_refusal(3).is_none());
}

// --------------------------------------------------------------- cost marks ---

#[test]
fn a_failed_cost_fetch_is_marked_in_the_attempt_and_the_totals() {
    let (_, totals) = results::aggregate(vec![attempt(false), attempt(true)], 2.0);
    assert!(totals.cost_unknown, "an unknown attempt makes the total a lower bound");
    let (_, clean) = results::aggregate(vec![attempt(false)], 1.0);
    assert!(!clean.cost_unknown);

    // Results files written before the marker existed still load (serde default).
    let mut old = serde_json::to_value(attempt(false)).unwrap();
    old.as_object_mut().unwrap().remove("cost_unknown");
    let loaded: AttemptResult = serde_json::from_value(old).unwrap();
    assert!(!loaded.cost_unknown);
}

// --------------------------------------------------------------- baseline ---

#[test]
fn a_baseline_round_trips_through_disk() {
    let dir = temp_dir("baseline");
    let eval_dir = dir.join("eval");
    let original = run_of(vec![task("a", 1, 2, 1.5, 0.02), task("b", 0, 1, 0.5, 0.01)]);
    let source = dir.join("results.json");
    std::fs::write(&source, serde_json::to_string_pretty(&original).unwrap()).unwrap();

    let saved = super::commands::baseline_command(
        "wave-1",
        Some(source.to_str().unwrap()),
        &eval_dir,
        false,
    )
    .expect("baseline saved");
    assert!(saved.ends_with("baselines/wave-1.json") || saved.ends_with("baselines\\wave-1.json"));

    let loaded = compare::load_run(&saved).expect("baseline loads");
    assert_eq!(
        loaded, original,
        "what compare loads must be exactly what was recorded"
    );
    let cmp = compare::compare(&original, &loaded);
    assert_eq!(cmp.verdict, Verdict::Unchanged);
}

#[test]
fn a_baseline_overwrite_is_refused_without_force() {
    let dir = temp_dir("baseline-overwrite");
    let eval_dir = dir.join("eval");
    let first = run_of(vec![task("a", 1, 1, 1.0, 0.01)]);
    let second = run_of(vec![task("a", 0, 1, 2.0, 0.02)]);
    let first_path = dir.join("first.json");
    let second_path = dir.join("second.json");
    std::fs::write(&first_path, serde_json::to_string_pretty(&first).unwrap()).unwrap();
    std::fs::write(&second_path, serde_json::to_string_pretty(&second).unwrap()).unwrap();

    let saved =
        super::commands::baseline_command("keep", Some(first_path.to_str().unwrap()), &eval_dir, false)
            .unwrap();
    let err = super::commands::baseline_command(
        "keep",
        Some(second_path.to_str().unwrap()),
        &eval_dir,
        false,
    )
    .unwrap_err();
    assert!(err.contains("--force"), "got: {err}");
    assert!(
        err.contains(&first.run_id),
        "the refusal must name what would be lost: {err}"
    );
    assert_eq!(
        compare::load_run(&saved).unwrap(),
        first,
        "a refused overwrite must not touch the old evidence"
    );

    super::commands::baseline_command(
        "keep",
        Some(second_path.to_str().unwrap()),
        &eval_dir,
        true,
    )
    .unwrap();
    assert_eq!(compare::load_run(&saved).unwrap(), second);
}

#[test]
fn a_baseline_name_cannot_escape_its_directory() {
    let dir = temp_dir("baseline-name");
    let err = super::commands::baseline_command("../evil", None, &dir, false).unwrap_err();
    assert!(err.contains("invalid baseline name"), "got: {err}");
}

// ----------------------------------------------------------------- ledger ---

#[test]
fn the_ledger_only_appends() {
    let dir = temp_dir("ledger");
    let path = dir.join("eval").join("ledger.jsonl");
    let entry = |note: &str| LedgerEntry {
        manifest_hash: "m".to_string(),
        task_set_hash: "t".to_string(),
        model: "mock".to_string(),
        passes: 1,
        attempts: 2,
        prompt_tokens: 10,
        completion_tokens: 5,
        cached_tokens: 0,
        tokens: 15,
        estimated_cost_usd: 0.001,
        cost_unknown: false,
        wall_seconds: 1.5,
        timestamp: "2026-12-12T00:00:00+00:00".to_string(),
        note: note.to_string(),
    };
    ledger::append(&path, &entry("first")).unwrap();
    let first = std::fs::read_to_string(&path).unwrap();
    ledger::append(&path, &entry("second")).unwrap();
    let both = std::fs::read_to_string(&path).unwrap();
    assert!(
        both.starts_with(&first),
        "the first line must be byte-identical after the second append"
    );
    assert_eq!(both.lines().count(), 2);
    assert!(both.lines().nth(1).unwrap().contains("\"note\":\"second\""));

    // The USD on the line is a lower bound when any attempt's fetch failed:
    // the marker must ride the line, or the RSI loop reads it as the bill.
    ledger::append(
        &path,
        &LedgerEntry {
            cost_unknown: true,
            ..entry("unknown")
        },
    )
    .unwrap();
    let all = std::fs::read_to_string(&path).unwrap();
    assert!(all.lines().last().unwrap().contains("\"cost_unknown\":true"));

    // A line written before the marker existed still loads, as a complete cost.
    let mut old = serde_json::to_value(entry("old")).unwrap();
    old.as_object_mut().unwrap().remove("cost_unknown");
    let loaded: LedgerEntry = serde_json::from_value(old).unwrap();
    assert!(!loaded.cost_unknown);
}

#[test]
fn a_sandbox_that_cannot_be_cleared_fails_instead_of_being_reused() {
    let dir = temp_dir("sandbox-clean");
    let sandbox = dir.join("sandbox");
    std::fs::create_dir_all(&sandbox).unwrap();
    std::fs::write(sandbox.join("stale.txt"), "from an earlier attempt").unwrap();

    runner::prepare_sandbox(&sandbox).unwrap();
    assert!(sandbox.is_dir());
    assert!(
        !sandbox.join("stale.txt").exists(),
        "an earlier attempt's files must not survive into this one"
    );

    // A path that is a file can never be cleared: that must be an error, not a
    // swallowed failure that leaves the old directory for the check to grade.
    let blocked = dir.join("blocked");
    std::fs::write(&blocked, "not a directory").unwrap();
    let err = runner::prepare_sandbox(&blocked).unwrap_err();
    assert!(
        err.contains("cannot clear") || err.contains("cannot create"),
        "got: {err}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ------------------------------------------------------- one mock-server run ---

#[tokio::test]
async fn a_mock_run_grades_one_pass_and_one_failure_with_time_and_cost() {
    let dir = temp_dir("mock-run");
    let tasks_path = dir.join("tasks.jsonl");
    std::fs::write(
        &tasks_path,
        "{\"id\":\"always-passes\",\"prompt\":\"Say hello.\",\"check\":\"exit 0\"}\n\
         {\"id\":\"always-fails\",\"prompt\":\"Say hello.\",\"check\":\"exit 1\"}\n",
    )
    .unwrap();
    let out_dir = dir.join("run");
    let eval_dir = dir.join("eval");

    let outcome = runner::run(RunOptions {
        tasks_path,
        repeats: 1,
        out_dir: Some(out_dir.clone()),
        seed: 7,
        note: "mock smoke".to_string(),
        baseline: None,
        deadline: Duration::from_secs(120),
        check_timeout: Duration::from_secs(60),
        mock: true,
        eval_dir: eval_dir.clone(),
        project_root: dir.join("workspace"),
        db: None,
        gates: Gates::default(),
    })
    .await
    .expect("the mock run completes");

    assert_eq!(outcome.results.attempts.len(), 2);
    assert_eq!(outcome.results.totals.passes, 1, "exactly one check passes");
    assert_eq!(outcome.results.totals.attempts, 2);
    assert!(!outcome.results.totals.cost_unknown, "the mock prices every attempt");
    let passing = outcome.results.tasks.iter().find(|t| t.id == "always-passes").unwrap();
    let failing = outcome.results.tasks.iter().find(|t| t.id == "always-fails").unwrap();
    assert_eq!((passing.passes, passing.attempts), (1, 1));
    assert_eq!((failing.passes, failing.attempts), (0, 1));

    // Time and cost are first-class: they must be present and non-trivial.
    for attempt in &outcome.results.attempts {
        assert!(attempt.wall_seconds >= 0.0);
        assert!(
            attempt.prompt_tokens > 0 || attempt.completion_tokens > 0,
            "the cost endpoint must have priced the attempt: {attempt:?}"
        );
        assert!(attempt.estimated_cost_usd >= 0.0);
        assert!(!attempt.cost_unknown);
    }
    assert!(outcome.results.totals.total_wall_seconds >= 0.0);
    assert!(outcome.results.totals.total_tokens > 0);

    // The artifacts the loop is built on exist and agree. USD is compared with
    // a tolerance: serde_json's default float parser is best-effort, so a sum
    // can come back one ULP off after a file round-trip.
    let written: RunResults =
        serde_json::from_str(&std::fs::read_to_string(out_dir.join("results.json")).unwrap()).unwrap();
    assert_eq!(written.totals.attempts, outcome.results.totals.attempts);
    assert_eq!(written.totals.passes, outcome.results.totals.passes);
    assert_eq!(written.totals.total_tokens, outcome.results.totals.total_tokens);
    assert_eq!(written.totals.cost_unknown, outcome.results.totals.cost_unknown);
    assert!(
        (written.totals.total_wall_seconds - outcome.results.totals.total_wall_seconds).abs() < 1e-9,
        "wall seconds must survive the round-trip: {} vs {}",
        written.totals.total_wall_seconds,
        outcome.results.totals.total_wall_seconds
    );
    assert!(
        (written.totals.estimated_cost_usd - outcome.results.totals.estimated_cost_usd).abs() < 1e-9,
        "USD must survive the round-trip within a hair: {} vs {}",
        written.totals.estimated_cost_usd,
        outcome.results.totals.estimated_cost_usd
    );
    let ledger_text = std::fs::read_to_string(eval_dir.join("ledger.jsonl")).unwrap();
    assert_eq!(ledger_text.lines().count(), 1);
    let line: serde_json::Value = serde_json::from_str(ledger_text.lines().next().unwrap()).unwrap();
    assert_eq!(line["manifest_hash"], outcome.results.manifest_hash);
    assert_eq!(line["task_set_hash"], outcome.results.task_set_hash);
    assert_eq!(line["attempts"], 2);
    assert_eq!(line["note"], "mock smoke");
    assert!(line["wall_seconds"].as_f64().unwrap() >= 0.0);

    let _ = std::fs::remove_dir_all(&dir);
}

// The mock-server test starts the real router in-process; pinning that the
// bootstrap is loopback-only and ephemeral is the safety property that makes
// the credential-less client acceptable.
#[tokio::test]
async fn the_eval_server_binds_an_ephemeral_loopback_port() {
    let dir = temp_dir("server");
    let server = server::EvalServer::start(server::eval_config(true, &dir, None).unwrap())
        .await
        .expect("the in-process server starts");
    assert!(server.addr.ip().is_loopback());
    assert_ne!(server.addr.port(), 0);
    let client = crate::api::HarnessClient::new(&server.base_url).unwrap();
    let sessions = client.list_sessions().await.expect("the server answers");
    assert!(sessions.is_array());
    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

// The other half of the deadline contract: when the stop IS observable, the
// runner must record that, not refuse every timed-out attempt.
#[tokio::test]
async fn a_timed_out_turn_is_released_once_its_stop_is_confirmed() {
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let polls = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/api/sessions",
            get({
                let polls = polls.clone();
                move || {
                    let polls = polls.clone();
                    async move {
                        if polls.fetch_add(1, Ordering::SeqCst) == 0 {
                            // The first poll hangs: only the deadline ends it.
                            tokio::time::sleep(Duration::from_secs(3600)).await;
                        }
                        Json(serde_json::json!([{"id": "s1", "status": "stopped"}]))
                    }
                }
            }),
        )
        .route(
            "/api/sessions/:id/stop",
            post(|| async { Json(serde_json::json!({"ok": true})) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = crate::api::HarnessClient::new(format!("http://{addr}")).unwrap();

    let deadline = Duration::from_millis(300);
    let wait = runner::wait_for_turn(
        &client,
        "s1",
        "hung-once",
        0,
        &runner::AttemptClock::new(deadline),
        deadline,
    )
    .await;
    handle.abort();

    assert!(wait.timed_out);
    assert!(
        wait.stop_confirmed,
        "a stop the server shows as no longer running is confirmed"
    );
    assert!(polls.load(Ordering::SeqCst) >= 2, "the stop was re-observed");
}

// A mock that accepts the poll but never answers it: the attempt must be cut
// off at the deadline, not at the client's 120 s HTTP cap, and a stop it cannot
// observe must be reported as unconfirmed so the sandbox is not reused.
#[tokio::test]
async fn a_hung_poll_is_cut_off_at_the_deadline() {
    use axum::routing::{get, post};
    use axum::{Json, Router};

    let app = Router::new()
        .route(
            "/api/sessions",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(3600)).await;
                Json(serde_json::json!([]))
            }),
        )
        .route(
            "/api/sessions/:id/stop",
            post(|| async { Json(serde_json::json!({"ok": true})) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = crate::api::HarnessClient::new(format!("http://{addr}")).unwrap();

    let deadline = Duration::from_millis(300);
    let started = std::time::Instant::now();
    let wait = runner::wait_for_turn(
        &client,
        "s1",
        "hung",
        0,
        &runner::AttemptClock::new(deadline),
        deadline,
    )
    .await;
    handle.abort();

    assert!(wait.timed_out);
    assert_eq!(wait.status, "deadline");
    assert!(
        !wait.stop_confirmed,
        "a server that never answers cannot confirm the stop"
    );
    let elapsed = started.elapsed();
    assert!(elapsed >= deadline, "it cannot finish before the deadline");
    assert!(
        elapsed < Duration::from_secs(60),
        "the poll must be bounded by the deadline, not the 120s HTTP cap: {elapsed:?}"
    );
}

// The start request is the one request that can create a turn the runner has no
// id for. If its answer never arrives, the server may still be running one, so
// the sandbox must be treated as unsafe rather than silently reused.
#[tokio::test]
async fn a_start_that_times_out_is_not_assumed_stopped() {
    use axum::routing::post;
    use axum::{Json, Router};

    let app = Router::new().route(
        "/api/sessions",
        post(|| async {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            Json(serde_json::json!({"session_id": "never"}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = crate::api::HarnessClient::new(format!("http://{addr}")).unwrap();

    let dir = temp_dir("start-timeout");
    let sandbox = dir.join("sandbox");
    std::fs::create_dir_all(&sandbox).unwrap();
    let task = tasks::TaskSpec {
        id: "t".to_string(),
        prompt: "p".to_string(),
        check: "exit 0".to_string(),
    };
    let deadline = Duration::from_millis(300);
    let (attempt, stop_confirmed) = runner::run_attempt(
        &client,
        &task,
        0,
        &sandbox,
        deadline,
        Duration::from_secs(60),
    )
    .await;
    handle.abort();

    assert!(attempt.timed_out);
    assert!(!attempt.passed);
    assert!(
        !stop_confirmed,
        "a start that timed out may have left a live turn: the sandbox must not be reused"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// A timed-out turn is already a failure; the operator's check cannot change
// that, so it must not spend the check timeout past the deadline (or grade a
// sandbox the turn may still be writing to).
#[tokio::test]
async fn a_timed_out_turn_skips_the_operator_check() {
    use axum::routing::post;
    use axum::{Json, Router};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let stopped = Arc::new(AtomicBool::new(false));
    let app = Router::new()
        .route(
            "/api/sessions",
            post(|| async { Json(serde_json::json!({"session_id": "s1"})) }).get({
                let stopped = stopped.clone();
                move || {
                    let stopped = stopped.clone();
                    async move {
                        let status = if stopped.load(Ordering::SeqCst) {
                            "stopped"
                        } else {
                            "running"
                        };
                        Json(serde_json::json!([{"id": "s1", "status": status}]))
                    }
                }
            }),
        )
        .route(
            "/api/sessions/:id/stop",
            post({
                let stopped = stopped.clone();
                move || {
                    let stopped = stopped.clone();
                    async move {
                        stopped.store(true, Ordering::SeqCst);
                        Json(serde_json::json!({"ok": true}))
                    }
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = crate::api::HarnessClient::new(format!("http://{addr}")).unwrap();

    let dir = temp_dir("skip-check");
    let sandbox = dir.join("sandbox");
    std::fs::create_dir_all(&sandbox).unwrap();
    let task = tasks::TaskSpec {
        id: "t".to_string(),
        prompt: "p".to_string(),
        // Would pass if it ran: the assertion is that it did not run.
        check: "exit 0".to_string(),
    };
    let deadline = Duration::from_millis(300);
    let (attempt, stop_confirmed) = runner::run_attempt(
        &client,
        &task,
        0,
        &sandbox,
        deadline,
        Duration::from_secs(60),
    )
    .await;
    handle.abort();

    assert!(attempt.timed_out);
    assert!(stop_confirmed);
    assert_eq!(
        attempt.check_exit, None,
        "the check cannot rescue a timed-out attempt, so it must not run"
    );
    assert_eq!(attempt.check_seconds, 0.0);
    assert!(attempt.check_output.contains("not run"), "{attempt:?}");
    assert!(
        attempt.cost_unknown,
        "the cost fetch is past the deadline and must be marked, not recorded as $0.00"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// The readiness wait has its own bound; a server that accepts the connection
// but never answers must not stretch it to the client's 120 s HTTP cap.
#[tokio::test]
async fn a_hung_readiness_poll_is_bounded_by_the_readiness_deadline() {
    use axum::routing::get;
    use axum::{Json, Router};

    let app = Router::new().route(
        "/api/sessions",
        get(|| async {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            Json(serde_json::json!([]))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let started = std::time::Instant::now();
    let err = server::wait_until_ready(&format!("http://{addr}"), Duration::from_millis(300))
        .await
        .unwrap_err();
    handle.abort();

    assert!(err.contains("GET /api/sessions"), "{err}");
    assert!(err.contains(&addr.to_string()), "the error must name the URL: {err}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "bounded by the readiness deadline, not the HTTP cap: {:?}",
        started.elapsed()
    );
}
