//! `create_skill` and `read_skill` meta-tools: author a workspace skill, and
//! read one back by name.
//!
//! Skills are plain Markdown files discovered under `<sandbox>/.harness/skills/`
//! (see `crate::config::HarnessConfig::discover_skills_in`). A skill is a
//! tool-usage playbook: `create_skill` writes a flat `<name>.md` file with
//! optional `name`/`description` frontmatter so it is picked up on the next
//! turn and can be invoked as `/<name>`, and `read_skill` returns its body so
//! the model can read a playbook it was offered (catalogue or router hint)
//! before acting, instead of guessing from its name.
//!
//! A common use is "condense this session into a skill": the model distills the
//! workflow it just performed into reusable instructions and persists it.

use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use super::contract::{OutputContract, ToolContract, ToolFailureMode, ToolFieldSpec, ToolPermission};
use super::file_ops::resolve_sandboxed_path;
use super::{SessionToolContext, ToolPlugin};

pub struct CreateSkillPlugin;

/// Slugify a skill name into a safe file stem. Mirrors `slugify_skill_name`
/// used by the `/api/skills` handler so tool- and UI-created skills match.
fn slugify(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut slug = String::with_capacity(trimmed.len());
    for ch in trimmed.chars().flat_map(|c| c.to_lowercase()) {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            slug.push(ch);
        } else {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() || slug == "." || slug == ".." {
        "skill".to_string()
    } else {
        slug
    }
}

#[async_trait]
impl ToolPlugin for CreateSkillPlugin {
    fn name(&self) -> &str {
        "create_skill"
    }

    fn description(&self) -> &str {
        "Create a reusable workspace skill as a Markdown file in .harness/skills/. \
         A skill is a tool-usage playbook: name the tools it uses in the body and give triggers. \
         A body naming no tool still saves, but will not be auto-hinted. \
         The skill is discovered on the next turn and can be invoked with /<name> or read via read_skill. \
         Use this to condense a workflow from the current session into a repeatable skill."
    }

    fn advertised_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "required": ["name", "description", "content"],
            "properties": {
                "name": { "type": "string", "description": "Skill slug; becomes /<name>." },
                "description": { "type": "string", "description": "One line for the skill index." },
                "content": { "type": "string", "description": "Full Markdown instructions. Name the tools used in the body; a body naming no tool will not be auto-hinted." },
                "triggers": { "type": "array", "items": { "type": "string" }, "description": "Keywords for auto-routing." }
            }
        }))
    }

    fn contract(&self) -> ToolContract {
        ToolContract {
            name: "create_skill".to_string(),
            description: self.description().to_string(),
            category: "meta".to_string(),
            permission_level: ToolPermission::Meta,
            fields: vec![
                ToolFieldSpec::required_string(
                    "name",
                    "Skill name (slug; e.g. 'review-changes'). Becomes the /<name> slash command.",
                    "Use a short ASCII name like 'review-changes' or 'orchestrate'.",
                )
                .non_empty(),
                ToolFieldSpec::required_string(
                    "description",
                    "One-line description shown in the skill index so the model knows when to use it.",
                    "Provide a concise sentence describing the skill's purpose.",
                )
                .non_empty(),
                ToolFieldSpec::required_string(
                    "content",
                    "Full Markdown instructions for the skill (the body after frontmatter). \
                     This is a tool-usage playbook: distill the workflow, steps, and constraints, \
                     and name every tool it uses in the body (backticked call shape, e.g. `read_file{path}`). \
                     A body naming no tool still saves, but the router will not auto-hint it.",
                    "Write complete, reusable instructions naming the tools, not a summary of this conversation.",
                )
                .non_empty(),
                ToolFieldSpec::optional_array(
                    "triggers",
                    "Optional high-signal lowercase trigger keywords/phrases for automatic routing of this skill.",
                ),
            ],
            expected_output: OutputContract::new(
                "json",
                "JSON object confirming the skill name and written workspace-relative path.",
                r#"{"status":"created","name":"review-changes","path":".harness/skills/review-changes.md"}"#,
            ),
            failure_modes: vec![
                ToolFailureMode::new(
                    "missing_field",
                    "name, description, or content is empty",
                    "Missing required parameter",
                    "Provide non-empty name, description, and content.",
                ),
                ToolFailureMode::new(
                    "write_failed",
                    "Could not create the skills directory or write the file",
                    "Failed to write skill file",
                    "Check workspace permissions; ensure the name is not reserved.",
                ),
            ],
            timeout_secs: 30,
            is_custom: false,
        }
    }

    async fn execute(&self, args: Value, sandbox: &Path) -> Result<String, String> {
        let name = args
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Missing required parameter 'name'.".to_string())?;
        let description = args
            .get("description")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Missing required parameter 'description'.".to_string())?;
        let content = args
            .get("content")
            .and_then(|v| v.as_str())
            .map(|s| s.replace("\r\n", "\n"))
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "Missing required parameter 'content'.".to_string())?;

        let slug = slugify(name);
        let mut triggers: Vec<String> = Vec::new();
        if let Some(arr) = args.get("triggers").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    let clean = s.trim().to_ascii_lowercase();
                    if !clean.is_empty() && !triggers.contains(&clean) {
                        triggers.push(clean);
                    }
                }
            }
        } else if let Some(raw) = args.get("triggers").and_then(|v| v.as_str()) {
            for part in raw.split(',') {
                let clean = part.trim().to_ascii_lowercase();
                if !clean.is_empty() && !triggers.contains(&clean) {
                    triggers.push(clean);
                }
            }
        }
        let skills_dir: PathBuf = sandbox.join(".harness").join("skills");
        tokio::fs::create_dir_all(&skills_dir)
            .await
            .map_err(|e| format!("Failed to create .harness/skills directory: {e}"))?;

        let rel = format!(".harness/skills/{slug}.md");
        let target = resolve_sandboxed_path(sandbox, &rel)?;

        // Build the file. Only prepend frontmatter if the body doesn't already
        // carry its own `---` block, so callers can supply full SKILL.md content.
        let trimmed_content = content.trim_end();
        let body = if trimmed_content.starts_with("---\n") || trimmed_content == "---" {
            trimmed_content.to_string()
        } else if !triggers.is_empty() {
            let joined = triggers.join(", ");
            format!(
                "---\nname: {name}\ndescription: {description}\ntriggers: [{joined}]\n---\n\n{trimmed_content}\n",
                name = name,
                description = description,
                joined = joined,
                trimmed_content = trimmed_content
            )
        } else {
            format!(
                "---\nname: {name}\ndescription: {description}\n---\n\n{trimmed_content}\n",
                name = name,
                description = description,
                trimmed_content = trimmed_content
            )
        };

        tokio::fs::write(&target, body)
            .await
            .map_err(|e| format!("Failed to write skill file {rel}: {e}"))?;

        Ok(serde_json::json!({
            "status": "created",
            "name": slug,
            "path": rel,
            "invoke": format!("/{slug}"),
            "triggers": triggers,
        })
        .to_string())
    }
}

/// Cap on a `read_skill` body. Shipped bodies are well under 8 KB; 16 KB
/// leaves headroom for a long operator-authored playbook while keeping one
/// call from dumping an unbounded file into the context.
const MAX_SKILL_BODY_BYTES: usize = 16 * 1024;

/// Bound a skill body to [`MAX_SKILL_BODY_BYTES`], on a char boundary, and
/// say so in the body itself when cut - the same truncation honesty the
/// fetch tools use, so a clipped playbook never reads as a whole one.
fn bound_skill_body(body: &str) -> (String, bool) {
    if body.len() <= MAX_SKILL_BODY_BYTES {
        return (body.to_string(), false);
    }
    let mut end = MAX_SKILL_BODY_BYTES;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = body[..end].to_string();
    out.push_str(&format!("\n[truncated: skill body exceeded {MAX_SKILL_BODY_BYTES} bytes]"));
    (out, true)
}

pub struct ReadSkillPlugin;

/// The discovered file stem for a skill path, for name matching only. The
/// stem comes from the DISCOVERED definition, never from the caller's input,
/// so a traversal-shaped `name` has nothing to traverse.
fn discovered_path_stem(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string()
}

#[async_trait]
impl ToolPlugin for ReadSkillPlugin {
    fn name(&self) -> &str {
        "read_skill"
    }

    fn description(&self) -> &str {
        "Read a skill's full body by name. Skills are tool-usage playbooks: read one before acting on a task it fits. Privileged and disabled skills are refused."
    }

    fn advertised_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "required": ["name"],
            "properties": {
                "name": { "type": "string", "description": "Skill name from the catalogue or a routed hint." }
            }
        }))
    }

    fn contract(&self) -> ToolContract {
        ToolContract {
            name: "read_skill".to_string(),
            description: self.description().to_string(),
            category: "meta".to_string(),
            permission_level: ToolPermission::Meta,
            fields: vec![
                ToolFieldSpec::required_string(
                    "name",
                    "Skill name exactly as listed in the skills catalogue or a router hint (no leading '/').",
                    "Use a listed name like 'code' or 'web-research', not a path.",
                )
                .non_empty(),
            ],
            expected_output: OutputContract::new(
                "json",
                "JSON object with the skill's name, description, path, and full body (bounded; `truncated` says when the body was cut).",
                r#"{"name":"code","description":"Implement features or fix bugs.","path":"builtin://code","body":"Code playbook...","truncated":false}"#,
            ),
            failure_modes: vec![
                ToolFailureMode::new(
                    "missing_field",
                    "name is empty",
                    "Missing required parameter",
                    "Provide a non-empty skill name from the catalogue.",
                ),
                ToolFailureMode::new(
                    "unknown_or_disabled_skill",
                    "No enabled skill with that name is discovered",
                    "Unknown or disabled skill",
                    "Use a name from the skills catalogue; a disabled skill must be re-enabled first.",
                ),
                ToolFailureMode::new(
                    "privileged_skill_refused",
                    "The skill is privileged (it changes the harness itself)",
                    "Privileged skill refused",
                    "Privileged skills are never read this way; an explicit /<name> from the operator is the only path.",
                ),
            ],
            timeout_secs: 30,
            is_custom: false,
        }
    }

    async fn execute(&self, args: Value, sandbox: &Path) -> Result<String, String> {
        self.execute_with_context(args, sandbox, None).await
    }

    async fn execute_with_context(
        &self,
        args: Value,
        sandbox: &Path,
        ctx: Option<&SessionToolContext>,
    ) -> Result<String, String> {
        let requested = args
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Missing required parameter 'name'.".to_string())?;

        // Discovery goes through the REAL config: a skill the operator
        // disabled stays disabled here even though this call carries no
        // session of its own. `ctx.state` is that config when present;
        // without a context, a default config's discovery is the fallback
        // (built-ins plus whatever the sandbox holds).
        let conf = match ctx {
            Some(c) if c.state.is_some() => {
                let state = c.state.as_ref().expect("checked above");
                state.config.read().await.clone()
            }
            Some(c) => c.config.clone(),
            None => crate::config::HarnessConfig::default(),
        };

        // Matched against DISCOVERED names only, never joined into a path:
        // a `../` in `requested` simply matches nothing.
        let skills = conf.discover_skills_in(sandbox);
        let matched = skills.iter().find(|s| {
            s.name.eq_ignore_ascii_case(requested)
                || discovered_path_stem(&s.path).eq_ignore_ascii_case(requested)
        });
        let Some(skill) = matched else {
            return Err(format!("Unknown skill '{requested}'."));
        };
        // Same safety rule as auto-routing (state.rs): a privileged skill is
        // refused here too. An explicit `/modify-harness` still works,
        // because the operator typed it; this tool is model-chosen.
        if skill.privileged {
            return Err(format!(
                "Skill '{requested}' is privileged and cannot be read via read_skill; privileged skills require an explicit /{requested} command from the operator."
            ));
        }
        if !skill.enabled {
            return Err(format!(
                "Skill '{requested}' is disabled and cannot be read via read_skill."
            ));
        }

        let (body, truncated) = bound_skill_body(&skill.content);
        Ok(serde_json::json!({
            "name": skill.name,
            "description": skill.description,
            "path": skill.path,
            "body": body,
            "truncated": truncated,
        })
        .to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_normalizes() {
        assert_eq!(slugify("Review Changes!"), "review-changes");
        assert_eq!(slugify("  condense-session  "), "condense-session");
        assert_eq!(slugify(".."), "skill");
        assert_eq!(slugify(""), "skill");
    }
}


#[cfg(test)]
mod exec_tests {
    use super::*;

    #[tokio::test]
    async fn create_skill_writes_sandboxed_markdown() {
        let root = std::env::temp_dir().join(format!("harness-create-skill-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);
        let plugin = CreateSkillPlugin;
        let out = plugin
            .execute(
                serde_json::json!({
                    "name": "Condense Session",
                    "description": "Condense a session into a reusable workflow.",
                    "content": "## Steps\n1. Review history.\n2. Save skill.",
                    "triggers": ["condense", "distill", "workflow"]
                }),
                &root,
            )
            .await
            .expect("create_skill should succeed");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["status"], "created");
        assert_eq!(v["name"], "condense-session");
        assert_eq!(v["path"], ".harness/skills/condense-session.md");
        assert_eq!(v["invoke"], "/condense-session");
        assert_eq!(v["triggers"], serde_json::json!(["condense", "distill", "workflow"]));
        let written = std::fs::read_to_string(root.join(".harness/skills/condense-session.md")).unwrap();
        assert!(written.starts_with("---\nname: Condense Session\n"));
        assert!(written.contains("description: Condense a session into a reusable workflow."));
        assert!(written.contains("triggers: [condense, distill, workflow]"));
        assert!(written.contains("## Steps"));

        // The written skill is then discovered on the next turn with parsed triggers.
        let cfg = crate::config::HarnessConfig::default();
        let found = cfg.discover_skills_in(&root);
        let saved = found
            .iter()
            .find(|s| s.path.ends_with("condense-session.md") && !s.path.starts_with("builtin://"))
            .expect("saved skill discovered");
        assert_eq!(saved.triggers, vec!["condense", "distill", "workflow"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn create_skill_rejects_missing_fields() {
        let root = std::env::temp_dir().join(format!("harness-create-skill-bad-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);
        let plugin = CreateSkillPlugin;
        assert!(plugin.execute(serde_json::json!({"name":"x","description":"y"}), &root).await.is_err());
        assert!(plugin.execute(serde_json::json!({"name":"x","content":"c"}), &root).await.is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    fn workspace_skill_root(tag: &str, body: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("harness-read-skill-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join(".harness").join("skills");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("review-helper.md"),
            format!(
                "---\nname: review-helper\ndescription: Review helper playbook.\ntriggers: [reviewhelper]\n---\n\n{body}\n"
            ),
        )
        .unwrap();
        root
    }

    fn read_ctx(conf: crate::config::HarnessConfig) -> SessionToolContext {
        let registry_conf = crate::config::HarnessConfig::default();
        SessionToolContext {
            session_id: "ses-read-skill".into(),
            agent_id: "harness".into(),
            parent_id: None,
            depth: 0,
            max_depth: 1,
            state: Some(crate::state::AppState::new(conf)),
            swarm: None,
            event_tx: None,
            config: crate::config::HarnessConfig::default(),
            registry: crate::plugins::PluginRegistry::new(&registry_conf),
            sandbox_roots: Vec::new(),
            model: std::sync::Arc::new(crate::models::mock_client::MockClient),
            cancel_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            pending_context_evictions: None,
        }
    }

    #[tokio::test]
    async fn read_skill_returns_a_workspace_skill_body() {
        let root = workspace_skill_root("body", "READ_SKILL_SENTINEL use `read_file{path}` first.");
        let plugin = ReadSkillPlugin;
        let out = plugin
            .execute(serde_json::json!({"name": "review-helper"}), &root)
            .await
            .expect("an enabled workspace skill reads back");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["name"], "review-helper");
        assert_eq!(v["description"], "Review helper playbook.");
        assert!(v["path"].as_str().unwrap().contains("review-helper.md"));
        assert!(v["body"].as_str().unwrap().contains("READ_SKILL_SENTINEL"));
        assert_eq!(v["truncated"], false);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn read_skill_refuses_unknown_disabled_and_privileged_names() {
        let root = workspace_skill_root("refuse", "READ_SKILL_SENTINEL body.");
        let plugin = ReadSkillPlugin;

        // Unknown, and traversal-shaped names match no discovered name - the
        // input is never joined into a path, so there is nothing to escape to.
        for name in ["nope", "../review-helper", "../../etc/passwd", "review-helper/../../secret"] {
            let err = plugin
                .execute(serde_json::json!({"name": name}), &root)
                .await
                .expect_err("an undiscovered name must be refused");
            assert!(
                err.contains("Unknown skill"),
                "{name:?} must be a named unknown-skill error, got: {err}"
            );
            assert!(!err.contains("READ_SKILL_SENTINEL"), "a refusal must not leak a body");
        }

        // Disabled in the REAL config (read through ctx.state, not ctx.config):
        // the same name that read fine above is now refused by name.
        let mut conf = crate::config::HarnessConfig::default();
        conf.disabled_skills = vec!["review-helper".to_string()];
        let ctx = read_ctx(conf);
        let err = plugin
            .execute_with_context(serde_json::json!({"name": "review-helper"}), &root, Some(&ctx))
            .await
            .expect_err("a disabled skill must be refused");
        assert!(err.contains("disabled"), "expected a disabled-skill error, got: {err}");
        assert!(!err.contains("READ_SKILL_SENTINEL"));

        // Privileged built-ins are refused by name however they are reached.
        let err = plugin
            .execute(serde_json::json!({"name": "modify-harness"}), &root)
            .await
            .expect_err("a privileged skill must be refused");
        assert!(err.contains("privileged"), "expected a privileged-skill error, got: {err}");
        assert!(err.contains("modify-harness"), "the refusal must name the skill: {err}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn read_skill_bounds_an_oversized_body_and_says_so() {
        let big = "x".repeat(MAX_SKILL_BODY_BYTES + 4096);
        let root = workspace_skill_root("big", &big);
        let plugin = ReadSkillPlugin;
        let out = plugin
            .execute(serde_json::json!({"name": "review-helper"}), &root)
            .await
            .expect("an oversized body reads back clipped");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["truncated"], true);
        let body = v["body"].as_str().unwrap();
        assert!(body.contains("[truncated: skill body exceeded"), "the cut must be visible in the body");
        assert!(body.len() <= MAX_SKILL_BODY_BYTES + 128, "body stays bounded: {} bytes", body.len());
        let _ = std::fs::remove_dir_all(&root);
    }
}
