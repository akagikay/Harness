//! The harness manifest: a deterministic description of the ACTIVE harness.
//!
//! The point of the manifest is comparison. "The model got worse" is not a
//! statement anyone can check; "these two runs had the same manifest hash and
//! different pass rates" is. So every entry here is a value that can change the
//! agent's behaviour, and every content-bearing entry is a hash of the content
//! rather than a path or an mtime.
//!
//! Two limits are stated rather than hidden:
//!
//! - The prompt the loop actually renders is private to `loop_runner`
//!   (`build_system_prompt`), so this module hashes the prompt SOURCES the
//!   public config surface exposes - orchestrator body, subagent profiles,
//!   skills snippet, tool catalogue, mode flags - plus the crate version for
//!   the compiled-in template. A change to the template itself moves with a
//!   version bump; a change to a source moves this hash.
//! - The tool catalogue is rebuilt from the config with `PluginRegistry::new`,
//!   the same constructor the server uses at startup. Custom tools an agent
//!   created at runtime and MCP servers registered by a live process are not
//!   in an offline reconstruction; the hash is of the config's catalogue, and
//!   the docs say so.
//!
//! Determinism: keys are sorted (serde_json's default map is a `BTreeMap`),
//! arrays are sorted by name, and nothing timestamped is hashed. The top-level
//! `hash` is SHA-256 over the canonical JSON of `harness`, and is what the
//! ledger records.

use serde_json::{json, Value};

use crate::config::HarnessConfig;
use crate::plugins::PluginRegistry;

use super::{canonical_json, hash_json, sha256_hex};

/// Bumped when the shape of the manifest changes, so a compare can refuse to
/// line two manifests up as if the fields meant the same thing.
pub const MANIFEST_SCHEMA: u64 = 1;

/// Build the manifest for a config: `{"schema", "harness": {...}, "hash"}`.
pub fn build(config: &HarnessConfig) -> Value {
    let harness = body(config);
    let hash = hash_json(&harness);
    json!({
        "schema": MANIFEST_SCHEMA,
        "harness": harness,
        "hash": hash,
    })
}

/// The hash of a manifest document, without trusting its own `hash` field.
///
/// Used by the tests and by any consumer that was handed a manifest it did not
/// build: a self-reported hash that nobody recomputes is a comment.
pub fn recompute_hash(manifest: &Value) -> Option<String> {
    manifest.get("harness").map(hash_json)
}

fn body(config: &HarnessConfig) -> Value {
    let skills = skill_entries(config);
    let (tools, tool_tokens) = tool_catalogue(config);
    let tools_hash = hash_json(&tools);

    let sections = prompt_sections(config, &skills.snippet, &tools);
    let prompt_hash = sha256_hex(
        sections
            .iter()
            .map(|s| format!("{}:{}\n", s.name, s.hash))
            .collect::<String>()
            .as_bytes(),
    );

    let router = config.skill_router_settings();
    json!({
        "crate_version": env!("CARGO_PKG_VERSION"),
        "model": {
            "provider": config.provider,
            "model": config.model,
            "reasoning_effort": config.reasoning_effort,
            // The adapter is part of the harness: a mock run and a live run of
            // the same prompts are not the same measurement.
            "mock_mode": config.mock_mode,
        },
        "orchestrator": {
            "enabled": config.orchestrator.enabled,
            "provider_id": config.orchestrator.provider_id,
            "model": config.orchestrator.model,
            "thinking_effort": config.orchestrator.thinking_effort,
            "subagent_mode": config.orchestrator.subagent_mode,
        },
        "skills": {
            "enabled": skills.enabled,
            "disabled": skills.disabled,
            "count": skills.enabled_count,
        },
        "router": {
            "auto": config.auto_skill_router,
            "min_confidence": router.min_confidence,
            "max_skills": router.max_skills,
            "min_margin": router.min_margin,
        },
        "tools": {
            "count": tools.as_array().map(Vec::len).unwrap_or(0),
            "schema_tokens": tool_tokens,
            "hash": tools_hash,
        },
        "system_prompt": {
            "sections": sections,
            "hash": prompt_hash,
        },
    })
}

struct SkillEntries {
    enabled: Vec<Value>,
    disabled: Vec<String>,
    enabled_count: usize,
    /// The same enabled skills rendered the way the prompt renders them, so the
    /// `skills` prompt section hashes exactly what the model would read.
    snippet: String,
}

fn skill_entries(config: &HarnessConfig) -> SkillEntries {
    let mut discovered = config.discover_skills_in(&config.sandbox_root);
    // Sorted by name so a directory listing order can never move the hash. The
    // names are the stable identity; the path is where it happened to live.
    discovered.sort_by(|a, b| a.name.cmp(&b.name));
    let mut enabled = Vec::new();
    let mut disabled = Vec::new();
    for skill in &discovered {
        if skill.enabled {
            enabled.push(json!({
                "name": skill.name,
                "hash": sha256_hex(skill.content.as_bytes()),
            }));
        } else {
            disabled.push(skill.name.clone());
        }
    }
    disabled.sort();
    disabled.dedup();
    let enabled_count = enabled.len();
    SkillEntries {
        enabled,
        disabled,
        enabled_count,
        snippet: config.format_skills_prompt_snippet(&config.sandbox_root),
    }
}

/// The advertised tool schema array, exactly as the loop asks for it.
fn tool_catalogue(config: &HarnessConfig) -> (Value, usize) {
    let registry = PluginRegistry::new(config);
    // `true` for subagents: the manifest describes the harness at full width.
    // A depth-limited view would change with where it was taken from, and two
    // manifests of the same harness would stop matching.
    let (schema, tokens) = registry.get_tools_schema_for_mode_cached(true, config.knowledge_only);
    ((*schema).clone(), tokens)
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct Section {
    name: String,
    hash: String,
}

fn section(name: &str, text: &str) -> Section {
    Section {
        name: name.to_string(),
        hash: sha256_hex(text.as_bytes()),
    }
}

fn prompt_sections(config: &HarnessConfig, skills_snippet: &str, tools: &Value) -> Vec<Section> {
    let orchestrator_body = if config.orchestrator.system_prompt.trim().is_empty() {
        crate::config::default_orchestrator_system_prompt()
    } else {
        config.orchestrator.system_prompt.trim().to_string()
    };
    let profiles = serde_json::to_value(&config.orchestrator.subagent_profiles)
        .unwrap_or(Value::Array(Vec::new()));
    // `modify_mode` is deliberately absent: it is per-session runner state
    // (`Session.modify_mode`), not a config flag, so a config manifest has
    // nothing to record for it.
    let mode = json!({
        "knowledge_only": config.knowledge_only,
        "orchestrator_enabled": config.orchestrator.enabled,
    });

    // Fixed order, one entry per thing the loop's prompt is built from. The
    // compiled-in template is represented by the crate version because it
    // moves with the build, not with the config.
    vec![
        section(
            "base_template",
            &format!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")),
        ),
        section(
            "host_environment",
            if cfg!(windows) { "windows" } else { "unix" },
        ),
        section(
            "orchestrator",
            &format!(
                "enabled={}\n{}",
                config.orchestrator.enabled, orchestrator_body
            ),
        ),
        section("subagent_profiles", &canonical_json(&profiles)),
        section("skills_snippet", skills_snippet),
        section("tool_catalogue", &canonical_json(tools)),
        section("mode", &canonical_json(&mode)),
    ]
}
