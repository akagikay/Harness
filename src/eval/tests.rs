//! Tests for the eval loop's honesty properties, plus one end-to-end mock run.

use std::time::Duration;

use super::compare::{self, Verdict};
use super::ledger::{self, LedgerEntry};
use super::manifest;
use super::results::{RunResults, TaskResult, Totals, RESULTS_SCHEMA};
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

fn run_of(tasks: Vec<TaskResult>) -> RunResults {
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
        repeats: 1,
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
            model_turns: 2 * attempts as u64,
        },
        attempts: Vec::new(),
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
fn canonical_json_sorts_keys() {
    let value = serde_json::json!({"z": 1, "a": {"y": 2, "b": 3}});
    assert_eq!(super::canonical_json(&value), r#"{"a":{"b":3,"y":2},"z":1}"#);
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
    // One shuffle over the whole schedule, so the same seed is the same plan.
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
    assert_eq!(cmp.verdict.exit_code(), 0);
    assert!(compare::render(&cmp).contains("verdict : quality up"));
}

#[test]
fn quality_down_exits_one() {
    let before = run_of(vec![task("a", 2, 2, 1.0, 0.1)]);
    let after = run_of(vec![task("a", 1, 2, 1.0, 0.1)]);
    let cmp = compare::compare(&before, &after);
    assert_eq!(cmp.verdict, Verdict::QualityDown);
    assert_eq!(cmp.verdict.exit_code(), 1);
    assert!(compare::render(&cmp).contains("exit 1"));
}

#[test]
fn one_task_up_and_one_down_is_mixed_and_not_fatal() {
    let before = run_of(vec![task("a", 0, 1, 1.0, 0.1), task("b", 1, 1, 1.0, 0.1)]);
    let after = run_of(vec![task("a", 1, 1, 1.0, 0.1), task("b", 0, 1, 1.0, 0.1)]);
    let cmp = compare::compare(&before, &after);
    assert_eq!(cmp.verdict, Verdict::Mixed);
    assert_eq!(cmp.verdict.exit_code(), 0);
}

#[test]
fn a_speed_regression_at_equal_quality_is_reported_not_fatal() {
    let before = run_of(vec![task("a", 1, 1, 1.0, 0.1)]);
    let after = run_of(vec![task("a", 1, 1, 3.0, 0.1)]);
    let cmp = compare::compare(&before, &after);
    assert_eq!(cmp.verdict, Verdict::Slower);
    assert_eq!(cmp.verdict.exit_code(), 0, "speed must never be fatal");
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
    assert_eq!(cmp.verdict.exit_code(), 0);
    assert!(cmp.total_wall_seconds_delta < 0.0);
}

// --------------------------------------------------------------- baseline ---

#[test]
fn a_baseline_round_trips_through_disk() {
    let dir = temp_dir("baseline");
    let eval_dir = dir.join("eval");
    let original = run_of(vec![task("a", 1, 2, 1.5, 0.02), task("b", 0, 1, 0.5, 0.01)]);
    let source = dir.join("results.json");
    std::fs::write(&source, serde_json::to_string_pretty(&original).unwrap()).unwrap();

    let saved = super::commands::baseline_command("wave-1", Some(source.to_str().unwrap()), &eval_dir)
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
fn a_baseline_name_cannot_escape_its_directory() {
    let dir = temp_dir("baseline-name");
    let err = super::commands::baseline_command("../evil", None, &dir).unwrap_err();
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
    })
    .await
    .expect("the mock run completes");

    assert_eq!(outcome.results.attempts.len(), 2);
    assert_eq!(outcome.results.totals.passes, 1, "exactly one check passes");
    assert_eq!(outcome.results.totals.attempts, 2);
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
    }
    assert!(outcome.results.totals.total_wall_seconds >= 0.0);
    assert!(outcome.results.totals.total_tokens > 0);

    // The artifacts the loop is built on exist and agree.
    let written: RunResults =
        serde_json::from_str(&std::fs::read_to_string(out_dir.join("results.json")).unwrap()).unwrap();
    assert_eq!(written.totals, outcome.results.totals);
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
    let server = server::EvalServer::start(server::eval_config(true))
        .await
        .expect("the in-process server starts");
    assert!(server.addr.ip().is_loopback());
    assert_ne!(server.addr.port(), 0);
    let client = crate::api::HarnessClient::new(&server.base_url).unwrap();
    let sessions = client.list_sessions().await.expect("the server answers");
    assert!(sessions.is_array());
    server.abort();
}
