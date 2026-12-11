//! The non-run eval commands: manifest, compare, baseline.
//!
//! `compare` returns the process exit code the CLI should use (0 unless quality
//! regressed or a configured gate crossed, 2 when no verdict can be defended),
//! so the CLI layer stays a parser; `manifest` just prints, and `baseline`
//! prints and refuses to overwrite evidence it did not create.

use std::path::{Path, PathBuf};

use super::compare::{self, Gates};
use super::manifest;
use super::server;

/// `eval manifest`: print the deterministic manifest of the harness this
/// process would run - the persisted server config when its database exists.
pub fn manifest_command(
    mock: bool,
    project_root: &Path,
    db: Option<&Path>,
) -> Result<(), String> {
    let config = server::eval_config(mock, project_root, db)?;
    let doc = manifest::build(&config);
    let text = serde_json::to_string_pretty(&doc)
        .map_err(|e| format!("cannot serialise the manifest: {e}"))?;
    println!("{text}");
    Ok(())
}

/// `eval compare <before> <after>`: print the deltas, the gates and the
/// verdict, and return the exit code they add up to.
pub fn compare_command(
    before: &str,
    after: &str,
    eval_dir: &Path,
    gates: &Gates,
) -> Result<i32, String> {
    let before_path = super::resolve_run_path(before, eval_dir)?;
    let after_path = super::resolve_run_path(after, eval_dir)?;
    let before_run = compare::load_run(&before_path)?;
    let after_run = compare::load_run(&after_path)?;
    println!("harness eval compare");
    println!("  before: {} ({})", before_run.run_id, before_run.generated_at);
    println!("  after : {} ({})", after_run.run_id, after_run.generated_at);
    let cmp = compare::compare_with_gates(&before_run, &after_run, gates);
    print!("{}", compare::render(&cmp));
    Ok(cmp.exit_code())
}

/// `eval baseline --name <n> [--run <file>] [--force]`: record a run as a
/// named baseline.
///
/// The source is validated as a results file before it is copied (round-trip:
/// what compare later loads must be what was saved), and the name is restricted
/// to a safe path component so a baseline can never be written outside
/// `<eval-dir>/baselines/`. An existing baseline is evidence a wave may already
/// cite, so it is only replaced when the caller says `--force` - and the
/// refusal prints what would have been lost.
pub fn baseline_command(
    name: &str,
    run: Option<&str>,
    eval_dir: &Path,
    force: bool,
) -> Result<PathBuf, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("eval baseline needs --name <n>".to_string());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        || name == "."
        || name == ".."
    {
        return Err(format!(
            "invalid baseline name '{name}': use letters, digits, '-', '_' or '.'"
        ));
    }
    let source = match run {
        Some(path) => super::resolve_run_path(path, eval_dir)?,
        None => latest_run(eval_dir)?,
    };
    let parsed = compare::load_run(&source)?;
    let dir = eval_dir.join("baselines");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let dest = dir.join(format!("{name}.json"));
    if dest.is_file() && !force {
        let identity = match compare::load_run(&dest) {
            Ok(old) => format!(
                "run {} ({}): {}/{} passed, ${:.6}, manifest {}",
                old.run_id,
                old.generated_at,
                old.totals.passes,
                old.totals.attempts,
                old.totals.estimated_cost_usd,
                &old.manifest_hash[..old.manifest_hash.len().min(12)]
            ),
            Err(_) => "an unreadable baseline file".to_string(),
        };
        return Err(format!(
            "baseline '{name}' already exists at {} and holds {identity}. \
             Pass --force to replace it, or pick another --name.",
            dest.display()
        ));
    }
    let text = serde_json::to_string_pretty(&parsed)
        .map_err(|e| format!("cannot serialise the baseline: {e}"))?;
    std::fs::write(&dest, text).map_err(|e| format!("cannot write {}: {e}", dest.display()))?;
    println!(
        "recorded baseline '{}' from {}: {}/{} passed, {:.3}s, ${:.6}, manifest {}",
        name,
        source.display(),
        parsed.totals.passes,
        parsed.totals.attempts,
        parsed.totals.total_wall_seconds,
        parsed.totals.estimated_cost_usd,
        &parsed.manifest_hash[..parsed.manifest_hash.len().min(12)]
    );
    Ok(dest)
}

/// The newest `results.json` under `<eval-dir>/runs/`, by modification time.
fn latest_run(eval_dir: &Path) -> Result<PathBuf, String> {
    let runs = eval_dir.join("runs");
    let entries = std::fs::read_dir(&runs).map_err(|e| {
        format!(
            "cannot read {} to find the latest run: {e} (pass --run <results.json>)",
            runs.display()
        )
    })?;
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path().join("results.json");
        if !path.is_file() {
            continue;
        }
        let modified = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if best.as_ref().map(|(t, _)| modified > *t).unwrap_or(true) {
            best = Some((modified, path));
        }
    }
    best.map(|(_, path)| path).ok_or_else(|| {
        format!(
            "no runs under {} yet (pass --run <results.json>)",
            runs.display()
        )
    })
}
