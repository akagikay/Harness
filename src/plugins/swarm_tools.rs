use async_trait::async_trait;
use futures_util::future::join_all;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::fs;
use tokio::sync::{mpsc, Notify};

use crate::config::PermissionMode;
use crate::engine::events::HarnessEvent;
use crate::engine::loop_runner::AgentLoopRunner;
use crate::engine::swarm::{
    format_task_digest, normalize_task_path_against_roots, task_path_candidates, SwarmBoard, Task,
    TaskDraft, TaskResult, TaskUpdate,
};
use crate::models::{
    google_search_client::{
        is_google_search_model, GoogleSearchClient, EXPERIMENTAL_GOOGLE_SEARCH_MODEL_ID,
    },
    mock_client::MockClient,
    openai_client::OpenAiClient,
    ModelAdapter,
};

use super::contract::{
    OutputContract, ToolContract, ToolFailureMode, ToolFieldSpec, ToolPermission,
};
use super::{SessionToolContext, ToolPlugin};

static SUBAGENT_SEQ: AtomicUsize = AtomicUsize::new(1);
static ARTIFACT_SEQ: AtomicUsize = AtomicUsize::new(1);

const MAX_SWARM_DIGEST_CHARS: usize = 220;
const LARGE_OUTPUT_ARTIFACT_THRESHOLD: usize = 240;

async fn emit_parent_event(ctx: &SessionToolContext, event: HarnessEvent) {
    if let Some(ref tx) = ctx.event_tx {
        let _ = tx.send(event).await;
    } else if let Some(ref st) = ctx.state {
        st.emit_session_event(&ctx.session_id, event).await;
    }
}

async fn resolve_swarm(ctx: &SessionToolContext) -> Option<SwarmBoard> {
    if let Some(ref swarm) = ctx.swarm {
        return Some(swarm.clone());
    }
    if let Some(ref st) = ctx.state {
        return Some(st.get_or_create_swarm(&ctx.session_id).await);
    }
    None
}

fn sanitize_slug(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if (ch == '-' || ch == '_' || ch == ' ') && !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.chars().take(32).collect()
    }
}

fn summarize_tool_args(args: &Value) -> String {
    let s = match args {
        Value::Object(map) => {
            if let Some(cmd) = map.get("command").and_then(|v| v.as_str()) {
                cmd.to_string()
            } else if let Some(path) = map.get("path").and_then(|v| v.as_str()) {
                path.to_string()
            } else if let Some(url) = map.get("url").and_then(|v| v.as_str()) {
                url.to_string()
            } else if let Some(action) = map.get("action").and_then(|v| v.as_str()) {
                action.to_string()
            } else if let Some(q) = map.get("query").and_then(|v| v.as_str()) {
                q.to_string()
            } else {
                args.to_string()
            }
        }
        _ => args.to_string(),
    };
    truncate_chars(&s, 100)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}...", head)
    } else {
        head
    }
}

/// Collapse newlines and extra whitespace into a single compact line capped at `max_chars`.
fn compact_digest(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = collapsed.chars().count();
    if count <= max_chars {
        return collapsed;
    }
    if max_chars <= 3 {
        return collapsed.chars().take(max_chars).collect();
    }
    let head: String = collapsed.chars().take(max_chars - 3).collect();
    format!("{}...", head)
}

/// Scratch dir for one worker's output: `.harness/scratch/{session}/{agent}/`,
/// plus its workspace-relative spelling (forward slashes, as tool results show).
///
/// The session segment is the MAIN session in every ctx: `build_local_child_runner`
/// hands the child its parent's `session_id` (loop_runner copies it into the tool
/// ctx), while `parent_id` is only the spawner AGENT id. So worker files land
/// under the session the operator sees; nested workers keep their own leaf.
/// Both ids are slug-sanitized, so a hostile id cannot climb out of the dir.
fn subagent_scratch_paths(sandbox: &Path, session_id: &str, agent_id: &str) -> (PathBuf, String) {
    let session = sanitize_slug(session_id, "session");
    let agent = sanitize_slug(agent_id, "subagent");
    let dir = sandbox
        .join(".harness")
        .join("scratch")
        .join(&session)
        .join(&agent);
    let rel_dir = format!(".harness/scratch/{}/{}", session, agent);
    (dir, rel_dir)
}

/// Record a finished subagent's full output in its scratch dir, silently: no
/// board artifact and no `ArtifactCreated` card - this is for the main agent
/// (digest + `[full: <path>]` pointer), not the user. Returns the
/// workspace-relative scratch path.
async fn record_subagent_output_artifact(
    ctx: &SessionToolContext,
    sandbox: &Path,
    subagent_id: &str,
    role: &str,
    content: &str,
) -> Option<String> {
    let (scratch_dir, rel_dir) = subagent_scratch_paths(sandbox, &ctx.session_id, subagent_id);
    if fs::create_dir_all(&scratch_dir).await.is_err() {
        return None;
    }

    let full_path = scratch_dir.join("output.md");
    let body = format!("# Subagent Output: {} ({})\n\n{}\n", subagent_id, role, content);
    if fs::write(&full_path, body).await.is_err() {
        return None;
    }

    Some(format!("{}/output.md", rel_dir))
}

/// How many scratch paths one completion note lists before `(+M more)`.
const MAX_SCRATCH_ARTIFACTS_SHOWN: usize = 5;

/// Pull a scratch `path` out of a finished `create_artifact` tool result.
/// The result is a label line plus a JSON object; a truncated output may no
/// longer parse, so fall back to the quoted path token - a token without its
/// closing quote is a partial path and is not reported.
fn extract_scratch_artifact_path(output: &str) -> Option<String> {
    if let Some(start) = output.find('{') {
        if let Ok(value) = serde_json::from_str::<Value>(&output[start..]) {
            if let Some(path) = value.get("path").and_then(|v| v.as_str()) {
                if path.starts_with(".harness/scratch/") {
                    return Some(path.to_string());
                }
            }
        }
    }
    let start = output.find(".harness/scratch/")?;
    let rest = &output[start..];
    let end = rest[1..].find('"')? + 1;
    let path = &rest[..end];
    (path.len() > ".harness/scratch/".len()).then(|| path.to_string())
}

/// Collect one child's scratch artifact from its `ToolCallFinished` event -
/// the forwarder's only sight of a worker `create_artifact`, since scratch
/// writes publish nothing. Duplicates (same file rewritten) collapse.
fn collect_scratch_artifact(paths: &mut Vec<String>, tool: &str, success: bool, output: &str) {
    if tool != "create_artifact" || !success {
        return;
    }
    if let Some(path) = extract_scratch_artifact_path(output) {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
}

/// `Artifacts: p1, p2 (+M more)` - capped like the other digests, so a worker
/// that published many files costs the main agent one honest line.
fn format_scratch_artifacts(paths: &[String]) -> String {
    if paths.is_empty() {
        return String::new();
    }
    let shown = &paths[..paths.len().min(MAX_SCRATCH_ARTIFACTS_SHOWN)];
    let mut note = format!("Artifacts: {}", shown.join(", "));
    if paths.len() > shown.len() {
        note.push_str(&format!(" (+{} more)", paths.len() - shown.len()));
    }
    note
}

/// Append the scratch note to a completion summary (the main agent's tool
/// result), so it learns the paths without any user-visible card.
fn append_scratch_artifacts(summary: &str, paths: &[String]) -> String {
    let note = format_scratch_artifacts(paths);
    if note.is_empty() {
        summary.to_string()
    } else if summary.trim().is_empty() {
        note
    } else {
        format!("{}\n{}", summary, note)
    }
}

/// The board/completion digest with room budgeted for BOTH suffixes - the
/// `[full: ...]` output pointer and the scratch note - so neither is
/// compacted away when the summary itself is long.
fn format_completion_digest(summary: &str, artifact_path: Option<&str>, scratch: &[String]) -> String {
    let full_suffix = artifact_path
        .map(|p| format!(" [full: {}]", p))
        .unwrap_or_default();
    let note = format_scratch_artifacts(scratch);
    let scratch_suffix = if note.is_empty() {
        String::new()
    } else {
        format!(" [{}]", note)
    };
    let budget = MAX_SWARM_DIGEST_CHARS
        .saturating_sub(full_suffix.chars().count())
        .saturating_sub(scratch_suffix.chars().count());
    format!(
        "{}{}{}",
        compact_digest(summary, budget),
        full_suffix,
        scratch_suffix
    )
}

/// Publish an artifact through the swarm board when the session has one, and
/// straight to the parent stream when it does not. Extracted from the two
/// existing call sites so a third one (`send_image`) cannot silently skip the
/// board. The id is `art_<title-slug>_<seq>`, matching `create_artifact`.
pub async fn emit_artifact_created(
    ctx: &SessionToolContext,
    title: String,
    kind: String,
    rel_path: String,
    preview: String,
) {
    let seq = ARTIFACT_SEQ.fetch_add(1, Ordering::Relaxed);
    let id = format!("art_{}_{}", sanitize_slug(&title, "artifact"), seq);
    if let Some(sw) = resolve_swarm(ctx).await {
        let record = sw.add_artifact(id, title, &kind, &rel_path, &preview).await;
        emit_parent_event(ctx, record.to_event()).await;
    } else {
        emit_parent_event(
            ctx,
            HarnessEvent::ArtifactCreated {
                id,
                title,
                kind,
                path: rel_path,
                preview,
            },
        )
        .await;
    }
}

#[derive(Clone)]
struct SubagentSpec {
    role: String,
    prompt: String,
    task_digest: String,
    read_only: bool,
    model: Option<String>,
    provider_id: Option<String>,
    thinking_effort: Option<String>,
    server_id: Option<String>,
    job_tag: Option<String>,
    specialist: Option<String>,
    /// Workspace paths this worker was given. A write-capable spawn is checked
    /// against the files active tasks own before it starts.
    files: Vec<String>,
}

struct SubagentOutcome {
    subagent_id: String,
    role: String,
    success: bool,
    summary: String,
    duration_secs: f64,
}

fn resolve_subagent_profile<'a>(
    ctx: &'a SessionToolContext,
    role: &str,
    specialist: Option<&str>,
) -> Option<&'a crate::config::SubagentProfileConfig> {
    if !ctx.config.orchestrator.subagent_mode.eq_ignore_ascii_case("multi") {
        return None;
    }
    let profiles = &ctx.config.orchestrator.subagent_profiles;
    if profiles.is_empty() {
        return None;
    }
    if let Some(sp) = specialist.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(hit) = profiles
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(sp) || p.name.eq_ignore_ascii_case(sp))
        {
            return Some(hit);
        }
    }
    let role_trim = role.trim().to_ascii_lowercase();
    profiles.iter().find(|p| {
        p.id.eq_ignore_ascii_case(&role_trim)
            || p.name.eq_ignore_ascii_case(&role_trim)
            || (!p.id.is_empty() && role_trim.contains(&p.id.to_ascii_lowercase()))
            || (!p.name.is_empty() && role_trim.contains(&p.name.to_ascii_lowercase()))
    })
}

fn allocate_subagent_id(role: &str) -> String {
    let seq = SUBAGENT_SEQ.fetch_add(1, Ordering::Relaxed);
    let slug = sanitize_slug(role, "worker");
    format!("sub_{}_{}", slug, seq)
}

/// The one model id a configured name resolves to.
///
/// `is_google_search_model` accepts an alias ("experimental/google-search-model")
/// but the client branch and the board label must agree on ONE id, or a spawn
/// can be recorded under a name that no longer selects the Google client.
fn canonical_model_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if is_google_search_model(trimmed) {
        EXPERIMENTAL_GOOGLE_SEARCH_MODEL_ID.to_string()
    } else {
        trimmed.to_string()
    }
}

fn resolve_effective_model_name(spec: &SubagentSpec, ctx: &SessionToolContext) -> String {
    if ctx.config.mock_mode {
        return "mock".to_string();
    }
    if let Some(m) = spec.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return canonical_model_id(m);
    }
    let orch = &ctx.config.orchestrator;
    let orch_sub = orch.subagent_model.trim();
    // "inherit"/"follow" means: use the orchestrator model, then the session model.
    if crate::config::is_inherit_sentinel(orch_sub) {
        let orch_model = orch.model.trim();
        if !orch_model.is_empty() {
            return canonical_model_id(orch_model);
        }
        return canonical_model_id(&ctx.config.model);
    }
    if !orch_sub.is_empty() {
        return canonical_model_id(orch_sub);
    }
    // No subagent override: follow the orchestrator model when it has one.
    let orch_model = orch.model.trim();
    if !orch_model.is_empty() {
        return canonical_model_id(orch_model);
    }
    canonical_model_id(&ctx.config.model)
}

/// Resolve the provider hint for one subagent.
///
/// Precedence mirrors [`resolve_effective_model_name`]: a per-spawn override,
/// then the orchestrator's subagent provider, then the orchestrator's own
/// provider when the worker did not name a model of its own (a named model is
/// better served by the model -> provider match in
/// `resolve_provider_credentials` than by an unrelated hint).
///
/// `inherit`/`follow` are sentinels, not provider ids: passing one through
/// named no provider at all and silently fell back, which looked like the
/// override had been applied when it had not.
fn resolve_effective_provider_id(spec: &SubagentSpec, ctx: &SessionToolContext) -> Option<String> {
    let orch = &ctx.config.orchestrator;
    let named_model = spec
        .model
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    pick_provider_id(
        spec.provider_id.as_deref(),
        &orch.subagent_provider_id,
        &orch.provider_id,
        named_model,
    )
}

/// The pure precedence behind [`resolve_effective_provider_id`], split out so
/// the sentinel rules can be pinned without building a whole tool context.
fn pick_provider_id(
    spec_provider: Option<&str>,
    subagent_provider: &str,
    orchestrator_provider: &str,
    named_model: bool,
) -> Option<String> {
    let usable = |raw: &str| {
        let trimmed = raw.trim();
        (!trimmed.is_empty() && !crate::config::is_inherit_sentinel(trimmed))
            .then(|| trimmed.to_string())
    };
    if let Some(raw) = spec_provider {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if crate::config::is_inherit_sentinel(trimmed) {
                return usable(orchestrator_provider);
            }
            return Some(trimmed.to_string());
        }
    }
    if let Some(p) = usable(subagent_provider) {
        return Some(p);
    }
    if !named_model {
        if let Some(p) = usable(orchestrator_provider) {
            return Some(p);
        }
    }
    None
}

fn resolve_target_server<'a>(
    spec: &SubagentSpec,
    ctx: &'a SessionToolContext,
) -> Option<&'a crate::config::ServerNodeConfig> {
    let raw = spec
        .server_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let s = ctx.config.orchestrator.subagent_server_id.trim();
            (!s.is_empty()).then_some(s)
        })?;

    if raw.eq_ignore_ascii_case("local") {
        return None;
    }

    let remote_enabled: Vec<&crate::config::ServerNodeConfig> = ctx
        .config
        .servers
        .iter()
        .filter(|s| {
            s.enabled
                && (s.url.starts_with("http://") || s.url.starts_with("https://"))
                && !s.id.eq_ignore_ascii_case(&ctx.config.server_identity)
        })
        .collect();

    if remote_enabled.is_empty() {
        return None;
    }

    if raw.eq_ignore_ascii_case("auto") || raw.eq_ignore_ascii_case("round_robin") {
        let idx = SUBAGENT_SEQ.load(Ordering::Relaxed) % remote_enabled.len();
        return Some(remote_enabled[idx]);
    }

    remote_enabled.into_iter().find(|s| {
        s.id.eq_ignore_ascii_case(raw) || s.name.eq_ignore_ascii_case(raw)
    })
}

async fn register_and_announce_subagent(
    ctx: &SessionToolContext,
    swarm: Option<&SwarmBoard>,
    subagent_id: &str,
    spec: &SubagentSpec,
) -> Arc<Notify> {
    let model_name = resolve_effective_model_name(spec, ctx);
    let target_server = resolve_target_server(spec, ctx).map(|s| s.id.clone());
    let cancel = if let Some(sw) = swarm {
        let handle = sw
            .register_subagent_with_tags(
                subagent_id.to_string(),
                spec.role.clone(),
                spec.task_digest.clone(),
                Some(ctx.agent_id.clone()),
                spec.job_tag.clone(),
                spec.specialist.clone(),
            )
            .await;
        sw.set_subagent_model(subagent_id, Some(model_name)).await;
        if let Some(ref srv_id) = target_server {
            sw.set_subagent_server(subagent_id, Some(srv_id.clone())).await;
        }

        let mut tag_parts = Vec::new();
        if let Some(ref jt) = spec.job_tag {
            tag_parts.push(format!("job:{}", jt));
        }
        if let Some(ref sp) = spec.specialist {
            tag_parts.push(format!("specialist:{}", sp));
        }
        let tag_label = if tag_parts.is_empty() {
            String::new()
        } else {
            format!(" ({})", tag_parts.join(", "))
        };
        let assign_prefix = format!("Assigned [{}]{}: ", spec.role, tag_label);
        let assign_budget = MAX_SWARM_DIGEST_CHARS.saturating_sub(assign_prefix.chars().count());
        let assign_content = format!(
            "{}{}",
            assign_prefix,
            compact_digest(&spec.task_digest, assign_budget)
        );
        let assign_msg = sw
            .post_message_with_tags(
                ctx.agent_id.clone(),
                Some(subagent_id.to_string()),
                assign_content,
                spec.job_tag.clone(),
                spec.specialist.clone(),
            )
            .await;
        emit_parent_event(ctx, assign_msg.to_event()).await;
        handle.cancel_notify
    } else {
        Arc::new(Notify::new())
    };

    emit_parent_event(
        ctx,
        HarnessEvent::SubagentSpawned {
            subagent_id: subagent_id.to_string(),
            role: spec.role.clone(),
            task: spec.task_digest.clone(),
            parent_id: Some(ctx.agent_id.clone()),
        },
    )
    .await;

    cancel
}

/// Build the runner for one locally executed subagent.
///
/// `with_subagent` sets the child's depth but leaves `max_depth` at the struct
/// default (2). A session whose ceiling was configured differently would have
/// its children check a different limit than the one that admitted them, so
/// the child is handed the PARENT's value explicitly.
fn build_local_child_runner(
    ctx: &SessionToolContext,
    subagent_id: &str,
    spec: &SubagentSpec,
    child_config: crate::config::HarnessConfig,
    sandbox: PathBuf,
    child_model: Arc<dyn ModelAdapter>,
    child_cancel: Arc<Notify>,
) -> AgentLoopRunner {
    let mut runner = AgentLoopRunner::new(
        ctx.session_id.clone(),
        spec.prompt.clone(),
        child_config,
        ctx.registry.clone(),
        child_model,
        ctx.state.clone(),
    )
    .with_sandbox(sandbox)
    .with_cancel_notify(child_cancel)
    .with_subagent(
        subagent_id.to_string(),
        spec.role.clone(),
        Some(ctx.agent_id.clone()),
        ctx.depth + 1,
    );
    runner.max_depth = ctx.max_depth;
    runner
}

async fn run_subagent_task(
    ctx: SessionToolContext,
    sandbox: PathBuf,
    spec: SubagentSpec,
    post_to_board_on_finish: bool,
    pre_handle: Option<(String, Arc<Notify>)>,
) -> SubagentOutcome {
    let started = Instant::now();
    let swarm = resolve_swarm(&ctx).await;
    let artifact_sandbox = sandbox.clone();

    let (subagent_id, child_cancel) = match pre_handle {
        Some((id, cancel)) => (id, cancel),
        None => {
            let id = allocate_subagent_id(&spec.role);
            let cancel = register_and_announce_subagent(&ctx, swarm.as_ref(), &id, &spec).await;
            (id, cancel)
        }
    };

    // The worker's recorded event log, fetched once from its handle. Both
    // run paths below (local child, remote execution server) feed the one
    // forwarder loop, so recording there covers local and remote alike.
    // The task is synthesized as the opening user message: the child
    // runner never emits one for its own prompt, and without it the log
    // would start mid-thought with nothing saying what was asked.
    let event_log = match &swarm {
        Some(sw) => sw.get_subagent(&subagent_id).await.map(|h| h.event_log),
        None => None,
    };
    if let Some(ref log) = event_log {
        log.record(HarnessEvent::UserMessage {
            turn_id: 0,
            content: spec.prompt.clone(),
            attachments: Vec::new(),
            timestamp: chrono::Local::now().to_rfc3339(),
        })
        .await;
    }

    // Propagate parent cancellation to this child subagent until completion.
    let done_notify = Arc::new(Notify::new());
    {
        let parent_cancel = ctx.cancel_notify.clone();
        let child_cancel_fwd = child_cancel.clone();
        let done = done_notify.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = parent_cancel.notified() => {
                    child_cancel_fwd.notify_one();
                }
                _ = done.notified() => {}
            }
        });
    }

    let effective_model = resolve_effective_model_name(&spec, &ctx);
    let effective_provider = resolve_effective_provider_id(&spec, &ctx);
    // Resolve the subagent reasoning effort. A per-call effort wins; otherwise the
    // orchestrator setting applies, where `inherit` copies the orchestrator level and
    // `step_down` runs one notch cheaper (high -> medium -> low -> ...).
    let orch_cfg = &ctx.config.orchestrator;
    let orchestrator_effort = if orch_cfg.thinking_effort.trim().is_empty() {
        ctx.config.reasoning_effort.trim()
    } else {
        orch_cfg.thinking_effort.trim()
    };
    let configured_effort = spec
        .thinking_effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| orch_cfg.subagent_thinking_effort.clone());
    let resolved_effort = crate::config::resolve_subagent_effort(
        &configured_effort,
        orchestrator_effort,
        "medium",
    );
    let effective_effort = Some(resolved_effort.as_str());

    let mut child_config = ctx
        .config
        .with_model_override(&effective_model, effective_provider.as_deref(), effective_effort);
    child_config.sandbox_root = sandbox.clone();
    child_config.max_iterations = 0;
    child_config.knowledge_only = ctx.config.knowledge_only;
    if spec.read_only || ctx.config.permissions.mode == PermissionMode::ReadOnly || child_config.knowledge_only {
        child_config.permissions.mode = PermissionMode::ReadOnly;
    }

    let remote_target = resolve_target_server(&spec, &ctx).cloned();

    let (child_tx, mut child_rx) = mpsc::channel::<HarnessEvent>(100);
    let runner_handle: tokio::task::JoinHandle<Result<String, String>> = if let Some(ref srv) = remote_target {
        let srv_clone = srv.clone();
        let req_config = child_config.clone();
        let run_id = format!("run_{}_{}", subagent_id, chrono::Utc::now().timestamp_millis());
        let sess_id = ctx.session_id.clone();
        let prompt = spec.prompt.clone();
        let ag_id = subagent_id.clone();
        let ag_role = spec.role.clone();
        let parent = ctx.agent_id.clone();
        let depth = ctx.depth + 1;
        let read_only = spec.read_only || req_config.permissions.mode == PermissionMode::ReadOnly;
        let use_mock = req_config.mock_mode;
        let cancel_for_remote = child_cancel.clone();
        let state_for_perm = ctx.state.clone();

        tokio::spawn(async move {
            crate::remote::execute_remote_server_run(
                &srv_clone,
                run_id,
                sess_id,
                prompt,
                Vec::new(),
                Vec::new(),
                req_config,
                Some(ag_id),
                Some(ag_role),
                Some(parent),
                depth,
                read_only,
                use_mock,
                cancel_for_remote,
                state_for_perm,
                child_tx,
            )
            .await
            .map(|(ans, _)| ans)
        })
    } else {
        let child_model: Arc<dyn ModelAdapter> = if child_config.mock_mode {
            Arc::new(MockClient)
        } else if is_google_search_model(&child_config.model) {
            Arc::new(GoogleSearchClient::new())
        } else {
            Arc::new(OpenAiClient::new(child_config.clone()))
        };

        let runner = build_local_child_runner(
            &ctx,
            &subagent_id,
            &spec,
            child_config,
            sandbox,
            child_model,
            child_cancel,
        );

        tokio::spawn(async move { runner.run(child_tx).await })
    };

    let mut thought_buf = String::new();
    let mut msg_buf = String::new();
    // Scratch paths from this child's `create_artifact` finishes, injected
    // into the completion result below - the write itself stays silent.
    let mut scratch_artifacts: Vec<String> = Vec::new();
    let mut last_error_msg: Option<String> = None;
    let mut was_stopped = false;
    let mut had_error = false;

    while let Some(evt) = child_rx.recv().await {
        // Record before the digest match consumes the event. Recording is
        // infallible (a full log drops its oldest events), so this can
        // never block or fail the forward below - the digest path runs
        // exactly as before whether or not a log is attached.
        if let Some(ref log) = event_log {
            log.record(evt.clone()).await;
        }
        match evt {
            HarnessEvent::ThoughtDelta { delta } => {
                thought_buf.push_str(&delta);
                if thought_buf.len() >= 180 {
                    let chunk = std::mem::take(&mut thought_buf);
                    emit_parent_event(
                        &ctx,
                        HarnessEvent::SubagentUpdate {
                            subagent_id: subagent_id.clone(),
                            role: spec.role.clone(),
                            status: "running".to_string(),
                            delta_kind: "thought".to_string(),
                            content: chunk,
                        },
                    )
                    .await;
                }
            }
            HarnessEvent::MessageDelta { delta } => {
                msg_buf.push_str(&delta);
                if msg_buf.len() >= 180 {
                    let chunk = std::mem::take(&mut msg_buf);
                    emit_parent_event(
                        &ctx,
                        HarnessEvent::SubagentUpdate {
                            subagent_id: subagent_id.clone(),
                            role: spec.role.clone(),
                            status: "running".to_string(),
                            delta_kind: "message".to_string(),
                            content: chunk,
                        },
                    )
                    .await;
                }
            }
            HarnessEvent::ToolCallStarted { tool, args, .. } => {
                if !thought_buf.is_empty() {
                    let chunk = std::mem::take(&mut thought_buf);
                    emit_parent_event(
                        &ctx,
                        HarnessEvent::SubagentUpdate {
                            subagent_id: subagent_id.clone(),
                            role: spec.role.clone(),
                            status: "running".to_string(),
                            delta_kind: "thought".to_string(),
                            content: chunk,
                        },
                    )
                    .await;
                }
                let content = compact_digest(
                    &format!("Running {} ({})", tool, summarize_tool_args(&args)),
                    MAX_SWARM_DIGEST_CHARS,
                );
                if let Some(ref sw) = swarm {
                    sw.update_subagent_status(&subagent_id, "running", Some(content.clone()))
                        .await;
                }
                emit_parent_event(
                    &ctx,
                    HarnessEvent::SubagentUpdate {
                        subagent_id: subagent_id.clone(),
                        role: spec.role.clone(),
                        status: "running".to_string(),
                        delta_kind: "tool_start".to_string(),
                        content,
                    },
                )
                .await;
            }
            HarnessEvent::ToolCallFinished {
                tool,
                success,
                duration_ms,
                output,
                ..
            } => {
                collect_scratch_artifact(&mut scratch_artifacts, &tool, success, &output);
                let content = format!(
                    "{} finished ({}ms, {})",
                    tool,
                    duration_ms,
                    if success { "ok" } else { "error" }
                );
                emit_parent_event(
                    &ctx,
                    HarnessEvent::SubagentUpdate {
                        subagent_id: subagent_id.clone(),
                        role: spec.role.clone(),
                        status: "running".to_string(),
                        delta_kind: "tool_done".to_string(),
                        content,
                    },
                )
                .await;
            }
            HarnessEvent::Warning { message } => {
                if message.contains("stopped by user") {
                    was_stopped = true;
                }
                let status = if had_error {
                    "failed"
                } else if was_stopped {
                    "stopped"
                } else {
                    "running"
                };
                emit_parent_event(
                    &ctx,
                    HarnessEvent::SubagentUpdate {
                        subagent_id: subagent_id.clone(),
                        role: spec.role.clone(),
                        status: status.to_string(),
                        delta_kind: "warning".to_string(),
                        content: message,
                    },
                )
                .await;
            }
            HarnessEvent::Error { message, .. } => {
                let pre_err_status = if was_stopped { "stopped" } else { "running" };
                if !thought_buf.is_empty() {
                    let chunk = std::mem::take(&mut thought_buf);
                    emit_parent_event(
                        &ctx,
                        HarnessEvent::SubagentUpdate {
                            subagent_id: subagent_id.clone(),
                            role: spec.role.clone(),
                            status: pre_err_status.to_string(),
                            delta_kind: "thought".to_string(),
                            content: chunk,
                        },
                    )
                    .await;
                }
                if !msg_buf.is_empty() {
                    let chunk = std::mem::take(&mut msg_buf);
                    emit_parent_event(
                        &ctx,
                        HarnessEvent::SubagentUpdate {
                            subagent_id: subagent_id.clone(),
                            role: spec.role.clone(),
                            status: pre_err_status.to_string(),
                            delta_kind: "message".to_string(),
                            content: chunk,
                        },
                    )
                    .await;
                }
                had_error = true;
                last_error_msg = Some(message.clone());
                emit_parent_event(
                    &ctx,
                    HarnessEvent::SubagentUpdate {
                        subagent_id: subagent_id.clone(),
                        role: spec.role.clone(),
                        status: "failed".to_string(),
                        delta_kind: "error".to_string(),
                        content: message,
                    },
                )
                .await;
            }
            // Bubble high-level collaborative events directly to the parent stream.
            ev @ (HarnessEvent::ArtifactCreated { .. }
            | HarnessEvent::BrowserSnapshot { .. }
            | HarnessEvent::SwarmBoardMessage { .. }
            | HarnessEvent::PermissionRequested { .. }
            | HarnessEvent::PermissionDecided { .. }
            | HarnessEvent::SubagentSpawned { .. }
            | HarnessEvent::SubagentUpdate { .. }
            | HarnessEvent::SubagentCompleted { .. }) => {
                emit_parent_event(&ctx, ev).await;
            }
            _ => {}
        }
    }

    let flush_status = if had_error {
        "failed"
    } else if was_stopped {
        "stopped"
    } else {
        "running"
    };
    if !thought_buf.is_empty() {
        emit_parent_event(
            &ctx,
            HarnessEvent::SubagentUpdate {
                subagent_id: subagent_id.clone(),
                role: spec.role.clone(),
                status: flush_status.to_string(),
                delta_kind: "thought".to_string(),
                content: thought_buf,
            },
        )
        .await;
    }
    if !msg_buf.is_empty() {
        emit_parent_event(
            &ctx,
            HarnessEvent::SubagentUpdate {
                subagent_id: subagent_id.clone(),
                role: spec.role.clone(),
                status: flush_status.to_string(),
                delta_kind: "message".to_string(),
                content: msg_buf,
            },
        )
        .await;
    }

    let join_res = runner_handle.await;
    // `notify_one`, not `notify_waiters`: the forwarder task may not have been
    // polled yet (a runner that fails fast), and `notify_waiters` drops the wake
    // on the floor when nobody is registered - leaving the forwarder parked on
    // the parent's Stop forever. A stored permit ends it either way.
    done_notify.notify_one();

    let duration_secs = started.elapsed().as_secs_f64();
    let (success, status_str, full_summary) = match join_res {
        Ok(Ok(ans)) => {
            if was_stopped || ans == "(Session stopped by user)" {
                (false, "stopped", "(Subagent stopped by user)".to_string())
            } else if had_error && ans.trim().is_empty() {
                (
                    false,
                    "failed",
                    last_error_msg.unwrap_or_else(|| "Subagent encountered an error.".to_string()),
                )
            } else {
                (true, "completed", ans)
            }
        }
        Ok(Err(err)) => (false, "failed", format!("Subagent error: {}", err)),
        Err(join_err) => (false, "failed", format!("Subagent task panicked: {}", join_err)),
    };

    let artifact_path = if full_summary.chars().count() > LARGE_OUTPUT_ARTIFACT_THRESHOLD {
        record_subagent_output_artifact(
            &ctx,
            &artifact_sandbox,
            &subagent_id,
            &spec.role,
            &full_summary,
        )
        .await
    } else {
        None
    };

    let compact_summary = format_completion_digest(
        &full_summary,
        artifact_path.as_deref(),
        &scratch_artifacts,
    );
    // The main agent's tool result (wait:true) and the outcome carry the full
    // text plus the scratch list; the board post below budgets for both.
    let summary_with_artifacts = append_scratch_artifacts(&full_summary, &scratch_artifacts);

    if let Some(ref sw) = swarm {
        sw.update_subagent_status(&subagent_id, status_str, Some(compact_summary.clone()))
            .await;
        if post_to_board_on_finish {
            let prefix = format!("[{}] ({}, {:.1}s): ", spec.role, status_str, duration_secs);
            let scratch_note = format_scratch_artifacts(&scratch_artifacts);
            let scratch_suffix = if scratch_note.is_empty() {
                String::new()
            } else {
                format!(" [{}]", scratch_note)
            };
            let suffix = format!(
                "{}{}",
                artifact_path
                    .as_deref()
                    .map(|p| format!(" [full: {}]", p))
                    .unwrap_or_default(),
                scratch_suffix
            );
            let body_budget = MAX_SWARM_DIGEST_CHARS
                .saturating_sub(prefix.chars().count())
                .saturating_sub(suffix.chars().count());
            let board_content = format!(
                "{}{}{}",
                prefix,
                compact_digest(&full_summary, body_budget),
                suffix
            );
            let msg = sw
                .post_message_with_tags(
                    subagent_id.clone(),
                    Some(ctx.agent_id.clone()),
                    board_content,
                    spec.job_tag.clone(),
                    spec.specialist.clone(),
                )
                .await;
            emit_parent_event(&ctx, msg.to_event()).await;
        }
    }

    emit_parent_event(
        &ctx,
        HarnessEvent::SubagentCompleted {
            subagent_id: subagent_id.clone(),
            role: spec.role.clone(),
            success,
            summary: compact_summary,
            duration_secs,
        },
    )
    .await;

    if let Some(ref sw) = swarm {
        // The live registry is for running work; a finished handle left there
        // would inflate the guard's "finished" count with every worker of the
        // session and keep its strings alive. The board's messages and the
        // bounded finished record keep what it did.
        sw.retire_subagent(&subagent_id).await;
    }

    SubagentOutcome {
        subagent_id,
        role: spec.role,
        success,
        summary: summary_with_artifacts,
        duration_secs,
    }
}

async fn enrich_subagent_prompt(
    swarm: Option<&SwarmBoard>,
    base_prompt: String,
    priority_files: &[String],
    include_board: bool,
) -> String {
    let mut sections = Vec::new();
    if !priority_files.is_empty() {
        sections.push(format!(
            "[Priority Files To Inspect]\n{}",
            priority_files
                .iter()
                .map(|p| format!("- {}", p))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    if include_board {
        if let Some(sw) = swarm {
            let msgs = sw.all_messages().await;
            if !msgs.is_empty() {
                let start = msgs.len().saturating_sub(6);
                let recent: Vec<String> = msgs[start..]
                    .iter()
                    .map(|m| {
                        let tgt = m
                            .target
                            .as_deref()
                            .map(|t| format!(" -> @{}", t))
                            .unwrap_or_default();
                        format!("#{} [{}{}]: {}", m.seq, m.sender, tgt, compact_digest(&m.content, 160))
                    })
                    .collect();
                sections.push(format!("[Recent Swarm Board Context]\n{}", recent.join("\n")));
            }
        }
    }
    if sections.is_empty() {
        base_prompt
    } else {
        format!("{}\n\n{}", base_prompt, sections.join("\n\n"))
    }
}

fn extract_string_array(val: &Value, key: &str) -> Vec<String> {
    val.get(key)
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn extract_opt_str(val: &Value, key: &str) -> Option<String> {
    val.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn extract_job_tag(val: &Value) -> Option<String> {
    extract_opt_str(val, "job_tag").or_else(|| extract_opt_str(val, "job_id"))
}

/// The task status argument: `task_status` wins, `status` is the shared field.
fn task_status_arg(args: &Value) -> Option<String> {
    extract_opt_str(args, "task_status").or_else(|| extract_opt_str(args, "status"))
}

/// `status` is shared with the task actions, so the job actions validate it
/// themselves instead of trusting the wider contract enum.
fn validate_job_status_arg(status: Option<&str>) -> Result<(), String> {
    if let Some(raw) = status {
        if crate::engine::swarm::normalize_job_status(raw).is_none() {
            return Err(format!(
                "Invalid job status '{}' (expected one of: open, in_progress, done).",
                raw.trim()
            ));
        }
    }
    Ok(())
}

/// Read a structured task result from `result` (object or JSON string) or the
/// flat fields (`result_status`, `files_changed`, `tests_run`, `blockers`,
/// `acceptance_notes`), so a caller can send either shape.
///
/// `fallback_status` is the status argument of the same call, used when the
/// result omits one. The board validates the contract; this only assembles it.
fn parse_task_result(
    args: &Value,
    fallback_status: Option<&str>,
) -> Result<Option<TaskResult>, String> {
    let flat = args.get("files_changed").is_some()
        || args.get("tests_run").is_some()
        || args.get("blockers").is_some()
        || args.get("acceptance_notes").is_some()
        || args.get("result_status").is_some();
    let mut result = match args.get("result") {
        Some(Value::Object(_)) => serde_json::from_value::<TaskResult>(args["result"].clone())
            .map_err(|e| format!("Invalid 'result' object: {}", e))?,
        Some(Value::String(raw)) => serde_json::from_str::<TaskResult>(raw.trim())
            .map_err(|e| format!("Invalid 'result' JSON: {}", e))?,
        Some(other) => {
            return Err(format!(
                "'result' must be an object (or a JSON string), got {}.",
                other
            ))
        }
        None if flat => TaskResult::default(),
        None => return Ok(None),
    };

    if let Some(status) = extract_opt_str(args, "result_status") {
        result.status = status;
    }
    for (field, slot) in [
        ("files_changed", &mut result.files_changed),
        ("tests_run", &mut result.tests_run),
        ("blockers", &mut result.blockers),
    ] {
        let values = extract_string_array(args, field);
        if !values.is_empty() {
            *slot = values;
        }
    }
    if let Some(notes) = extract_opt_str(args, "acceptance_notes") {
        result.acceptance_notes = notes;
    }
    if result.status.trim().is_empty() {
        if let Some(status) = fallback_status {
            result.status = status.to_string();
        }
    }
    Ok(Some(result))
}

/// One task in full, for `list_tasks` with a `task_id`.
fn format_task_detail(task: &Task) -> String {
    let joined = |items: &[String], sep: &str| {
        if items.is_empty() {
            "-".to_string()
        } else {
            items.join(sep)
        }
    };
    let mut out = format!("Task '{}' [{}] \"{}\"\n", task.id, task.status, task.title);
    out.push_str(&format!(
        "  deliverable: {}\n",
        compact_digest(&task.deliverable, 240)
    ));
    out.push_str(&format!(
        "  contract: {}\n",
        compact_digest(&task.contract, 240)
    ));
    if !task.constraints.is_empty() {
        out.push_str(&format!("  constraints: {}\n", task.constraints.join("; ")));
    }
    out.push_str(&format!(
        "  owned files: {}\n",
        joined(&task.owned_files, ", ")
    ));
    let created_by = if task.created_by.is_empty() {
        "-"
    } else {
        task.created_by.as_str()
    };
    out.push_str(&format!(
        "  owner: {} | created by: {} | depends on: {}\n",
        task.claimed_by.as_deref().unwrap_or("-"),
        created_by,
        joined(&task.depends_on, ", ")
    ));
    if let Some(ref reason) = task.blocked_reason {
        out.push_str(&format!("  blocked: {}\n", compact_digest(reason, 240)));
    }
    if let Some(ref verifier) = task.verified_by {
        out.push_str(&format!("  verified by: {}\n", verifier));
    }
    match task.result {
        Some(ref result) => out.push_str(&format!(
            "  result: {} | files changed: {} | tests run: {} | blockers: {} | notes: {}",
            result.status,
            joined(&result.files_changed, ", "),
            joined(&result.tests_run, ", "),
            joined(&result.blockers, "; "),
            compact_digest(&result.acceptance_notes, 240)
        )),
        None => out.push_str("  result: -"),
    }
    out
}

/// Everything a `(job)`/`(member specialist)` tag contributes to one spawn,
/// resolved once. `model`/`provider_id`/`thinking_effort` are the specialist's
/// stored choice: a specialist is a reusable model pick, not only a prompt.
struct ResolvedTags {
    prompt: String,
    read_only: bool,
    job_tag: Option<String>,
    specialist: Option<String>,
    model: Option<String>,
    provider_id: Option<String>,
    thinking_effort: Option<String>,
}

async fn resolve_subagent_tags(
    swarm: Option<&SwarmBoard>,
    role: &str,
    raw_prompt: &str,
    explicit_read_only: Option<bool>,
    raw_job_tag: Option<String>,
    raw_specialist: Option<String>,
) -> ResolvedTags {
    let Some(sw) = swarm else {
        return ResolvedTags {
            prompt: raw_prompt.to_string(),
            read_only: explicit_read_only.unwrap_or(false),
            job_tag: raw_job_tag,
            specialist: raw_specialist,
            model: None,
            provider_id: None,
            thinking_effort: None,
        };
    };

    let resolved_job = if let Some(jt) = raw_job_tag {
        if let Some(existing) = sw.get_job(&jt).await {
            if existing.status == "open" {
                let updated = sw
                    .create_or_update_job(
                        existing.id,
                        existing.title,
                        existing.description,
                        Some("in_progress".to_string()),
                    )
                    .await;
                Some(updated.id)
            } else {
                Some(existing.id)
            }
        } else {
            let created = sw
                .create_or_update_job(
                    jt.clone(),
                    jt,
                    format!("Auto-created job for {}", role),
                    Some("in_progress".to_string()),
                )
                .await;
            Some(created.id)
        }
    } else {
        None
    };

    let non_empty = |s: &str| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    };

    let (effective_prompt, effective_read_only, resolved_specialist, model, provider_id, thinking_effort) =
        if let Some(sp) = raw_specialist {
            let spec_tag = if let Some(existing) = sw.get_specialist(&sp).await {
                existing
            } else {
                sw.create_or_update_specialist(
                    sp.clone(),
                    sp.clone(),
                    format!("Specialist focus: {}", sp),
                    explicit_read_only.unwrap_or(false),
                )
                .await
            };
            let ro = explicit_read_only.unwrap_or(spec_tag.default_read_only);
            let prompt_with_specialty = if spec_tag.specialty.trim().is_empty() {
                format!("[Specialist: {}]\n\n{}", spec_tag.name, raw_prompt)
            } else {
                format!(
                    "[Specialist: {}]\nSpecialty Instructions: {}\n\n{}",
                    spec_tag.name,
                    spec_tag.specialty.trim(),
                    raw_prompt
                )
            };
            (
                prompt_with_specialty,
                ro,
                Some(spec_tag.id.clone()),
                non_empty(&spec_tag.model),
                non_empty(&spec_tag.provider_id),
                non_empty(&spec_tag.thinking_effort),
            )
        } else {
            (
                raw_prompt.to_string(),
                explicit_read_only.unwrap_or(false),
                None,
                None,
                None,
                None,
            )
        };

    ResolvedTags {
        prompt: effective_prompt,
        read_only: effective_read_only,
        job_tag: resolved_job,
        specialist: resolved_specialist,
        model,
        provider_id,
        thinking_effort,
    }
}

// ----------------------------------------------------------------------------
// InvokeSubagentPlugin
// ----------------------------------------------------------------------------
pub struct InvokeSubagentPlugin;

#[async_trait]
impl ToolPlugin for InvokeSubagentPlugin {
    fn advertised_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "role": { "type": "string", "description": "Short role for a single subagent." },
                "prompt": { "type": "string", "description": "Task prompt and acceptance criteria." },
                "tasks": {
                    "type": "array",
                    "description": "Parallel batch (1-8) of {role, prompt, read_only?, files?} objects.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "role": { "type": "string" },
                            "prompt": { "type": "string" },
                            "read_only": { "type": "boolean" },
                            "files": { "type": "array", "items": { "type": "string" } }
                        },
                        "required": ["role", "prompt"]
                    }
                },
                "read_only": { "type": "boolean", "description": "Restrict worker to read-only inspection." },
                "wait": { "type": "boolean", "description": "Default false (runs in background). Set true to wait synchronously." },
                "files": { "type": "array", "items": { "type": "string" }, "description": "Optional workspace paths to highlight." }
            },
            "description": "Optional overrides (model, provider_id, thinking_effort, server_id, job_tag, specialist, include_board) are also accepted; inspect via manage_tools{\"action\":\"inspect\",\"name\":\"invoke_subagent\"}."
        }))
    }
    fn name(&self) -> &'static str {
        "invoke_subagent"
    }

    fn description(&self) -> &'static str {
        "Spawn one or more autonomous child subagents (single or parallel batch via `tasks`) with specialized roles, optional `(job)` and `(specialist)` tags, optional read-only mode, and optional model override. Use for parallel multi-file implementation, independent research, or verification."
    }

    fn contract(&self) -> ToolContract {
        ToolContract {
            name: self.name().to_string(),
            description: self.description().to_string(),
            category: "swarm".to_string(),
            permission_level: ToolPermission::Meta,
            fields: vec![
                ToolFieldSpec::optional_string(
                    "role",
                    "Short role name for a single subagent (e.g., 'researcher', 'frontend', 'verifier').",
                )
                .with_error_hint("Provide a non-empty 'role' alongside 'prompt' for a single subagent, or pass 'tasks'."),
                ToolFieldSpec::optional_string(
                    "prompt",
                    "Detailed task instructions and acceptance criteria for the single subagent.",
                )
                .with_error_hint("Provide a non-empty 'prompt' alongside 'role' for a single subagent, or pass 'tasks'."),
                ToolFieldSpec::optional_bool(
                    "read_only",
                    "If true, restricts the subagent to read-only inspection (no bash or file edits). If omitted and a specialist is set, honors the specialist's default_read_only.",
                )
                .with_error_hint("Pass a boolean true or false for read_only."),
                ToolFieldSpec::optional_string(
                    "model",
                    "Optional model name override for this subagent.",
                )
                .with_error_hint("Provide a model identifier string or omit to inherit the configured subagent/parent model."),
                ToolFieldSpec::optional_string(
                    "provider_id",
                    "Optional provider ID override for this subagent (e.g. 'nvidia', 'deepseek', 'openrouter').",
                )
                .with_error_hint("Provide a configured provider ID string."),
                ToolFieldSpec::optional_string(
                    "thinking_effort",
                    "Optional thinking/reasoning effort level override ('low', 'medium', 'high', 'minimal', 'none').",
                )
                .with_error_hint("Provide a valid thinking effort string."),
                ToolFieldSpec::optional_string(
                    "server_id",
                    "Optional execution server ID or name to spawn this subagent on (e.g. 'server-2', 'server-3', 'auto', or 'local').",
                )
                .with_error_hint("Provide a configured server ID, 'auto', or 'local'."),
                ToolFieldSpec::optional_string(
                    "job_tag",
                    "Optional (job) tag ID to associate this subagent or batch with (auto-created if missing).",
                )
                .with_error_hint("Provide a non-empty job tag identifier string."),
                ToolFieldSpec::optional_string(
                    "specialist",
                    "Optional (member specialist) tag ID or name to apply specialty instructions and default read-only mode (auto-created if missing).",
                )
                .with_error_hint("Provide a non-empty specialist tag ID or name."),
                ToolFieldSpec::optional_bool(
                    "wait",
                    "Whether to block waiting for completion (default false — background swarm workers execute asynchronously). Pass true only if you strictly need a synchronous call.",
                )
                .with_default(json!(false))
                .with_error_hint("Pass false (default) for asynchronous background execution, or true to wait synchronously."),
                ToolFieldSpec::optional_array(
                    "files",
                    "Optional list of workspace file paths to highlight in the worker prompt. A write-capable spawn is refused when an active task already owns one of these paths. The file tools (write_file/edit_file) refuse a write to a path another active task's worker owns; a shell command can still write around the board.",
                )
                .with_error_hint("Pass an array of workspace relative file paths."),
                ToolFieldSpec::optional_bool(
                    "include_board",
                    "Include a compact digest of the last 6 swarm board messages in the worker prompt (default true).",
                )
                .with_default(json!(true))
                .with_error_hint("Pass true or false for include_board."),
                ToolFieldSpec::optional_array(
                    "tasks",
                    "Optional batch of subagents to execute concurrently in parallel.",
                )
                .with_error_hint("Provide a non-empty array of {role, prompt, read_only?, model?, provider_id?, thinking_effort?, job_tag?, specialist?, files?} objects (maximum 8)."),
            ],
            expected_output: OutputContract::new(
                "markdown",
                "Per-subagent status, duration, and summary report, or a list of spawned background roles when wait=false.",
                "### Subagent `sub_verifier_1` (role: verifier, status: completed, 2.35s)\nAll checks passed.",
            ),
            failure_modes: vec![
                ToolFailureMode::new(
                    "missing_session_context",
                    "Called without an active session context",
                    "invoke_subagent requires an active session context.",
                    "Invoke subagents only inside an active agent session.",
                ),
                ToolFailureMode::new(
                    "max_depth_exceeded",
                    "Subagent nesting depth reached max_depth",
                    "Maximum subagent recursion depth (<N>) reached.",
                    "Complete the remaining work directly using local tools instead of spawning another subagent.",
                ),
                ToolFailureMode::new(
                    "invalid_or_oversized_tasks",
                    "Missing role/prompt and tasks, empty tasks array, or more than 8 concurrent tasks",
                    "Missing required 'role' (or 'tasks' array) / Too many concurrent subagents requested (max 8 per batch).",
                    "Supply both 'role' and 'prompt', or provide 1 to 8 valid task objects in 'tasks'.",
                ),
            ],
            timeout_secs: 1800,
            is_custom: false,
        }
    }

    fn parameter_schema(&self) -> Value {
        let mut schema = self.contract().to_json_schema();
        if let Some(files_prop) = schema
            .get_mut("properties")
            .and_then(|p| p.get_mut("files"))
            .and_then(|f| f.as_object_mut())
        {
            files_prop.insert("items".to_string(), json!({ "type": "string" }));
        }
        if let Some(tasks_prop) = schema
            .get_mut("properties")
            .and_then(|p| p.get_mut("tasks"))
            .and_then(|t| t.as_object_mut())
        {
            tasks_prop.insert(
                "items".to_string(),
                json!({
                    "type": "object",
                    "properties": {
                        "role": { "type": "string" },
                        "prompt": { "type": "string" },
                        "read_only": { "type": "boolean" },
                        "model": { "type": "string" },
                        "provider_id": { "type": "string" },
                        "thinking_effort": { "type": "string" },
                        "server_id": { "type": "string" },
                        "job_tag": { "type": "string" },
                        "specialist": { "type": "string" },
                        "files": { "type": "array", "items": { "type": "string" } },
                        "include_board": { "type": "boolean" }
                    },
                    "required": ["role", "prompt"]
                }),
            );
        }
        schema
    }

    async fn execute(&self, _args: Value, _sandbox: &Path) -> Result<String, String> {
        Err("invoke_subagent requires an active session context.".to_string())
    }

    async fn execute_with_context(
        &self,
        args: Value,
        sandbox: &Path,
        ctx: Option<&SessionToolContext>,
    ) -> Result<String, String> {
        let ctx = ctx.ok_or_else(|| "invoke_subagent requires an active session context.".to_string())?;

        if ctx.depth >= ctx.max_depth {
            return Err(format!(
                "Maximum subagent recursion depth ({}) reached. Complete this task directly using available tools.",
                ctx.max_depth
            ));
        }

        let top_read_only = args.get("read_only").and_then(|v| v.as_bool());
        let default_model = extract_opt_str(&args, "model");
        let default_provider = extract_opt_str(&args, "provider_id");
        let default_effort = extract_opt_str(&args, "thinking_effort")
            .or_else(|| extract_opt_str(&args, "reasoning_effort"));
        let default_server = extract_opt_str(&args, "server_id");
        let top_job_tag = extract_job_tag(&args);
        let top_specialist = extract_opt_str(&args, "specialist");
        let top_files = extract_string_array(&args, "files");
        let top_include_board = args
            .get("include_board")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let wait = args.get("wait").and_then(|v| v.as_bool()).unwrap_or(false);
        let swarm = resolve_swarm(ctx).await;

        let mut specs: Vec<SubagentSpec> = Vec::new();
        if let Some(tasks_arr) = args.get("tasks").and_then(|v| v.as_array()) {
            for item in tasks_arr {
                let role = item
                    .get("role")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Each item in 'tasks' must include a non-empty 'role'.".to_string())?;
                let raw_prompt = item
                    .get("prompt")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Each item in 'tasks' must include a non-empty 'prompt'.".to_string())?;
                let explicit_sp = extract_opt_str(item, "specialist")
                    .or_else(|| extract_opt_str(item, "subagent_type"))
                    .or_else(|| top_specialist.clone());
                let matched_profile = resolve_subagent_profile(ctx, role, explicit_sp.as_deref());
                let explicit_ro = item
                    .get("read_only")
                    .and_then(|v| v.as_bool())
                    .or(top_read_only)
                    .or_else(|| matched_profile.map(|p| p.read_only));
                let raw_job_tag = extract_job_tag(item).or_else(|| top_job_tag.clone());
                let raw_specialist = explicit_sp;
                let tags = resolve_subagent_tags(
                    swarm.as_ref(),
                    role,
                    raw_prompt,
                    explicit_ro,
                    raw_job_tag,
                    raw_specialist,
                )
                .await;
                let model = extract_opt_str(item, "model")
                    .or_else(|| default_model.clone())
                    .or_else(|| matched_profile.map(|p| p.model.trim().to_string()).filter(|s| !s.is_empty()))
                    .or_else(|| tags.model.clone());
                let provider_id = extract_opt_str(item, "provider_id")
                    .or_else(|| default_provider.clone())
                    .or_else(|| matched_profile.map(|p| p.provider_id.trim().to_string()).filter(|s| !s.is_empty()))
                    .or_else(|| tags.provider_id.clone());
                let thinking_effort = extract_opt_str(item, "thinking_effort")
                    .or_else(|| extract_opt_str(item, "reasoning_effort"))
                    .or_else(|| default_effort.clone())
                    .or_else(|| matched_profile.map(|p| p.thinking_effort.trim().to_string()).filter(|s| !s.is_empty()))
                    .or_else(|| tags.thinking_effort.clone());
                let server_id = extract_opt_str(item, "server_id")
                    .or_else(|| default_server.clone())
                    .or_else(|| matched_profile.map(|p| p.server_id.trim().to_string()).filter(|s| !s.is_empty()));
                let item_files = {
                    let specific = extract_string_array(item, "files");
                    if specific.is_empty() { top_files.clone() } else { specific }
                };
                let item_include_board = item
                    .get("include_board")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(top_include_board);

                let prompt = enrich_subagent_prompt(
                    swarm.as_ref(),
                    tags.prompt,
                    &item_files,
                    item_include_board,
                )
                .await;

                specs.push(SubagentSpec {
                    role: role.to_string(),
                    prompt,
                    task_digest: compact_digest(raw_prompt, MAX_SWARM_DIGEST_CHARS),
                    read_only: tags.read_only,
                    model,
                    provider_id,
                    thinking_effort,
                    server_id,
                    job_tag: tags.job_tag,
                    specialist: tags.specialist,
                    files: item_files,
                });
            }
        } else {
            let role = args
                .get("role")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Missing required 'role' (or 'tasks' array).".to_string())?;
            let raw_prompt = args
                .get("prompt")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Missing required 'prompt' (or 'tasks' array).".to_string())?;

            let matched_profile = resolve_subagent_profile(ctx, role, top_specialist.as_deref());
            let effective_ro = top_read_only.or_else(|| matched_profile.map(|p| p.read_only));
            let tags = resolve_subagent_tags(
                swarm.as_ref(),
                role,
                raw_prompt,
                effective_ro,
                top_job_tag,
                top_specialist,
            )
            .await;
            let prompt = enrich_subagent_prompt(
                swarm.as_ref(),
                tags.prompt,
                &top_files,
                top_include_board,
            )
            .await;

            specs.push(SubagentSpec {
                role: role.to_string(),
                prompt,
                task_digest: compact_digest(raw_prompt, MAX_SWARM_DIGEST_CHARS),
                read_only: tags.read_only,
                model: default_model
                    .or_else(|| matched_profile.map(|p| p.model.trim().to_string()).filter(|s| !s.is_empty()))
                    .or_else(|| tags.model.clone()),
                provider_id: default_provider
                    .or_else(|| matched_profile.map(|p| p.provider_id.trim().to_string()).filter(|s| !s.is_empty()))
                    .or_else(|| tags.provider_id.clone()),
                thinking_effort: default_effort
                    .or_else(|| matched_profile.map(|p| p.thinking_effort.trim().to_string()).filter(|s| !s.is_empty()))
                    .or_else(|| tags.thinking_effort.clone()),
                server_id: default_server.or_else(|| matched_profile.map(|p| p.server_id.trim().to_string()).filter(|s| !s.is_empty())),
                job_tag: tags.job_tag,
                specialist: tags.specialist,
                files: top_files,
            });
        }

        if specs.is_empty() {
            return Err("No subagent tasks provided.".to_string());
        }
        if specs.len() > 8 {
            return Err("Too many concurrent subagents requested (max 8 per batch).".to_string());
        }
        // Ownership is enforced, not advisory: a write-capable spawn may not
        // start over files an active task already owns. Read-only scouts are
        // exempt - they inspect, they do not edit. Claims are normalized
        // against the workspace roots first, so an absolute spelling and a
        // relative one are the same claim.
        if let Some(ref sw) = swarm {
            let roots = super::file_ops::effective_roots(sandbox, Some(ctx));
            for spec in &specs {
                if !spawn_takes_ownership(spec.read_only, &spec.files) {
                    continue;
                }
                let claimed: Vec<String> = spec
                    .files
                    .iter()
                    .flat_map(|f| task_path_candidates(&roots, f))
                    .collect();
                sw.check_file_ownership(&claimed)
                    .await
                    .map_err(|e| format!("File ownership conflict for '{}': {}", spec.role, e))?;
            }
        }
        // Global ceiling. The per-batch cap and `max_depth` bound one call and the
        // nesting, but their product is a fan-out: with depth 2 a coordinator can
        // spawn 8 workers, each spawning 8 more, and nothing looked at the global
        // count. A coordinator that fans out further than this would reach 584
        // concurrent loops on one machine, so refuse rather than OOM.
        //
        // The WHOLE batch must fit, not just its first runner: `active >= cap`
        // let a batch of 8 start on the last free slot and overshoot by 7. A cap
        // of 1 still allows the first subagent (0 + 1 <= 1) - that is what the
        // cap of 1 MEANS - so the batch-1 case is unchanged.
        let batch = specs.len();
        if let Some(ref st) = ctx.state {
            let active = st.total_active_subagents().await;
            let cap = st.max_active_subagents().await;
            if !subagent_batch_fits(active, batch, cap) {
                return Err(format!(
                    "Too many subagents are already running ({active} active, limit {cap}, requested {batch}). \
                     Wait for the current wave to finish (`swarm_board` action \"wait\") \
                     or raise `max_active_subagents` in settings."
                ));
            }
        }

        let sandbox_buf = sandbox.to_path_buf();

        if !wait {
            let mut spawned_lines = Vec::new();
            for spec in specs {
                let sub_id = allocate_subagent_id(&spec.role);
                let cancel = register_and_announce_subagent(&ctx, swarm.as_ref(), &sub_id, &spec).await;
                let model_label = resolve_effective_model_name(&spec, ctx);
                let tags_label = format_tag_suffix(spec.job_tag.as_deref(), spec.specialist.as_deref());
                spawned_lines.push(format!(
                    "- @{} (role: {}, model: {}){}",
                    sub_id, spec.role, model_label, tags_label
                ));
                let ctx_clone = ctx.clone();
                let sb_clone = sandbox_buf.clone();
                tokio::spawn(async move {
                    let _ = run_subagent_task(ctx_clone, sb_clone, spec, true, Some((sub_id, cancel))).await;
                });
            }
            let head_seq = match swarm {
                Some(ref sw) => sw.latest_seq(),
                None => 0,
            };
            return Ok(format!(
                "Spawned {} background subagent(s) (board head #{}):\n{}\nWorkers are running asynchronously in the background. Use `swarm_board` (`action: \"wait\"`, `since: {}`) to sleep with zero CPU until workers report or finish.",
                spawned_lines.len(),
                head_seq,
                spawned_lines.join("\n"),
                head_seq
            ));
        }

        let futs = specs.into_iter().map(|spec| {
            let ctx_clone = ctx.clone();
            let sb_clone = sandbox_buf.clone();
            tokio::spawn(async move { run_subagent_task(ctx_clone, sb_clone, spec, true, None).await })
        });

        let results = join_all(futs).await;
        let mut report = String::new();
        let mut succeeded = 0usize;
        let mut failed = 0usize;

        for res in results {
            match res {
                Ok(out) => {
                    if out.success {
                        succeeded += 1;
                    } else {
                        failed += 1;
                    }
                    report.push_str(&format!(
                        "### Subagent `{}` (role: {}, status: {}, {:.2}s)\n{}\n\n",
                        out.subagent_id,
                        out.role,
                        if out.success { "completed" } else { "failed/stopped" },
                        out.duration_secs,
                        out.summary
                    ));
                }
                Err(join_err) => {
                    failed += 1;
                    report.push_str(&format!("### Subagent join error: {}\n\n", join_err));
                }
            }
        }

        let trimmed_report = report.trim_end();
        if failed == 0 {
            Ok(trimmed_report.to_string())
        } else if succeeded == 0 {
            Err(format!(
                "All {} subagent(s) failed or stopped without completing:\n\n{}",
                failed, trimmed_report
            ))
        } else {
            Ok(format!(
                "Partial subagent completion ({} succeeded, {} failed/stopped):\n\n{}",
                succeeded, failed, trimmed_report
            ))
        }
    }
}

// ----------------------------------------------------------------------------
// SwarmBoardPlugin
// ----------------------------------------------------------------------------
pub struct SwarmBoardPlugin;

/// Whether a batch of `batch` subagents may start with `active` already
/// running under `cap`.
///
/// Every runner in the batch needs its own slot: checking only `active < cap`
/// let a batch of 8 start on the last free slot and overshoot the ceiling by 7.
/// A batch of one is the case the old check was written for - a cap of 1 must
/// still allow the first subagent - and it fits here too (`0 + 1 <= 1`).
fn subagent_batch_fits(active: usize, batch: usize, cap: usize) -> bool {
    active.saturating_add(batch) <= cap
}

/// Whether a spawn takes write ownership of its files. Read-only scouts
/// inspect, they do not edit, so they are exempt from a task's ownership.
fn spawn_takes_ownership(read_only: bool, files: &[String]) -> bool {
    !read_only && !files.is_empty()
}

fn format_tag_suffix(job_tag: Option<&str>, specialist: Option<&str>) -> String {
    let mut parts = Vec::new();
    if let Some(j) = job_tag.filter(|s| !s.is_empty()) {
        parts.push(format!("job:{}", j));
    }
    if let Some(s) = specialist.filter(|s| !s.is_empty()) {
        parts.push(format!("specialist:{}", s));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" [{}]", parts.join(", "))
    }
}

/// The model choice stored on a specialist tag, as one compact display suffix.
fn format_specialist_choice(sp: &crate::engine::swarm::SpecialistTag) -> String {
    let mut parts = Vec::new();
    if !sp.model.trim().is_empty() {
        parts.push(format!("model: {}", sp.model.trim()));
    }
    if !sp.provider_id.trim().is_empty() {
        parts.push(format!("provider: {}", sp.provider_id.trim()));
    }
    if !sp.thinking_effort.trim().is_empty() {
        parts.push(format!("effort: {}", sp.thinking_effort.trim()));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" [{}]", parts.join(", "))
    }
}

/// Read and validate the model-choice fields from a `swarm_board` call that
/// writes a specialist tag.
fn specialist_model_choice_from_args(args: &Value) -> Result<(String, String, String), String> {
    let model = extract_opt_str(args, "model").unwrap_or_default();
    let provider_id = extract_opt_str(args, "provider_id").unwrap_or_default();
    let thinking_effort = extract_opt_str(args, "thinking_effort")
        .or_else(|| extract_opt_str(args, "reasoning_effort"))
        .unwrap_or_default();
    crate::config::validate_subagent_model_choice(&model, &provider_id, &thinking_effort)
        .map_err(|e| format!("Invalid specialist model choice: {}", e))?;
    Ok((model, provider_id, thinking_effort))
}

#[async_trait]
impl ToolPlugin for SwarmBoardPlugin {
    fn advertised_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "required": ["action"],
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["post", "send_message", "read", "wait", "list_agents", "status", "set_title", "cancel", "clear", "create_job", "complete_job", "list_jobs", "create_specialist", "list_specialists", "assign_job", "create_task", "claim_task", "update_task", "delete_task", "list_tasks", "request_help"]
                },
                "target": { "type": "string", "description": "Agent role/id, 'all', subagent id for 'cancel', or the peer to wake for 'request_help'." },
                "content": { "type": "string", "description": "Message body for 'post' (supports @mentions and #seq), or the reason for 'request_help'." },
                "since": { "type": "integer", "description": "Return messages with seq > since (default 0)." },
                "wait_all": { "type": "boolean", "description": "For 'wait': block until all active subagents finish." },
                "timeout_secs": { "type": "integer", "description": "For 'wait': max sleep seconds (1-120)." },
                "job_tag": { "type": "string", "description": "Job tag ID for job actions." },
                "title": { "type": "string", "description": "Title for 'set_title', 'create_job', 'create_specialist' or 'create_task'." },
                "task_id": { "type": "string", "description": "Task id for 'claim_task', 'update_task', 'request_help', 'list_tasks' (detail) or 'create_task' (optional explicit id)." }
            },
            "description": "Additional fields (mentions_only, job_id, description, status, task_status, specialist, specialty, read_only, model, provider_id, thinking_effort, deliverable, contract, constraints, owned_files, depends_on, result, files_changed, tests_run, blockers, acceptance_notes, result_status, verified_by, blocked_reason, reason) are inspectable via manage_tools{\"action\":\"inspect\",\"name\":\"swarm_board\"}."
        }))
    }
    fn name(&self) -> &'static str {
        "swarm_board"
    }

    fn description(&self) -> &'static str {
        "Collaborate with background subagents and peers, send direct messages to peers or 'coordinator', wait zero-CPU for updates, set swarm title, cancel workers, manage `(job)` & `(member specialist)` tags, and run the structured task board via the shared session Swarm Message Board (`post`, `send_message`, `read`, `wait`, `status`, `list_agents`, `set_title`, `cancel`, `clear`, `create_job`, `complete_job`, `list_jobs`, `create_specialist`, `list_specialists`, `assign_job`, `create_task`, `claim_task`, `update_task`, `delete_task`, `list_tasks`, `request_help`)."
    }

    fn contract(&self) -> ToolContract {
        ToolContract {
            name: self.name().to_string(),
            description: self.description().to_string(),
            category: "swarm".to_string(),
            permission_level: ToolPermission::Meta,
            fields: vec![
                ToolFieldSpec::required_string(
                    "action",
                    "Operation to perform on the session swarm board.",
                    "Choose one of: post, send_message, read, wait, list_agents, status, set_title, cancel, clear, create_job, complete_job, list_jobs, create_specialist, list_specialists, assign_job, create_task, claim_task, update_task, delete_task, list_tasks, request_help.",
                )
                .with_enum([
                    "post",
                    "send_message",
                    "read",
                    "wait",
                    "list_agents",
                    "status",
                    "set_title",
                    "cancel",
                    "clear",
                    "create_job",
                    "complete_job",
                    "list_jobs",
                    "create_specialist",
                    "list_specialists",
                    "assign_job",
                    "create_task",
                    "claim_task",
                    "update_task",
                    "delete_task",
                    "list_tasks",
                    "request_help",
                ])
                .non_empty(),
                ToolFieldSpec::optional_string(
                    "target",
                    "Optional recipient agent role/id or 'all' for 'post'/'assign_job', subagent ID for 'cancel', or the peer to wake for 'request_help'.",
                )
                .with_error_hint("Provide a target agent role/id or 'all' (optional)."),
                ToolFieldSpec::optional_string(
                    "content",
                    "Message text for 'post' (or optional assignment note for 'assign_job'), or the reason for 'request_help'. Supports @mentions and #seq references.",
                )
                .with_error_hint("Provide a non-empty message string when action='post'."),
                ToolFieldSpec::optional_int(
                    "since",
                    "For 'read' or 'wait': return messages with seq > since (default 0).",
                )
                .with_min(0.0)
                .with_default(json!(0))
                .with_error_hint("Provide a non-negative integer >= 0 for since."),
                ToolFieldSpec::optional_bool(
                    "mentions_only",
                    "For 'wait': wake only when @mentioned/@all (true), or wake on any new post or worker finish (false, default).",
                )
                .with_default(json!(false))
                .with_error_hint("Pass a boolean true or false for mentions_only."),
                ToolFieldSpec::optional_bool(
                    "wait_all",
                    "For 'wait': block zero-CPU until ALL active background subagents finish or timeout_secs elapses (default false).",
                )
                .with_default(json!(false))
                .with_error_hint("Pass true to wait until all active background subagents complete, or false to wake on the next update."),
                ToolFieldSpec::optional_int(
                    "timeout_secs",
                    "For 'wait': maximum seconds to sleep zero-CPU before waking (1-120, default 45).",
                )
                .with_min(1.0)
                .with_default(json!(45))
                .with_error_hint("Provide an integer between 1 and 120 for timeout_secs."),
                ToolFieldSpec::optional_string(
                    "job_tag",
                    "Job tag ID for 'create_job', 'assign_job', or optional tag on 'post'.",
                )
                .with_error_hint("Provide a non-empty job tag ID."),
                ToolFieldSpec::optional_string(
                    "job_id",
                    "Alias for 'job_tag' (job ID) for 'create_job', 'assign_job', or 'post'.",
                )
                .with_error_hint("Provide a non-empty job ID."),
                ToolFieldSpec::optional_string(
                    "title",
                    "Swarm title for 'set_title', or human-readable title for 'create_job' / 'create_specialist'.",
                )
                .with_error_hint("Provide a title string."),
                ToolFieldSpec::optional_string(
                    "description",
                    "Description for 'create_job' (or specialty fallback for 'create_specialist').",
                )
                .with_error_hint("Provide a description string."),
                ToolFieldSpec::optional_string(
                    "status",
                    "Job status for 'create_job'/'assign_job' ('open', 'in_progress', 'done') or task status for task actions ('open', 'claimed', 'blocked', 'review', 'done', 'failed').",
                )
                .with_enum([
                    "open",
                    "in_progress",
                    "done",
                    "claimed",
                    "blocked",
                    "review",
                    "failed",
                ])
                .with_error_hint("Job actions: open, in_progress, done. Task actions: open, claimed, blocked, review, done, failed."),
                ToolFieldSpec::optional_string(
                    "specialist",
                    "Specialist tag ID or name for 'create_specialist', 'assign_job', or optional tag on 'post'.",
                )
                .with_error_hint("Provide a non-empty specialist ID or name."),
                ToolFieldSpec::optional_string(
                    "specialty",
                    "Specialty instructions and domain focus for 'create_specialist'.",
                )
                .with_error_hint("Provide specialty instructions for the specialist."),
                ToolFieldSpec::optional_bool(
                    "read_only",
                    "Default read-only mode for 'create_specialist' (default false).",
                )
                .with_error_hint("Pass a boolean true or false for read_only."),
                ToolFieldSpec::optional_string(
                    "model",
                    "Model this 'create_specialist' tag carries into every spawn that names it.",
                )
                .with_error_hint("Provide a configured model id, or omit to inherit."),
                ToolFieldSpec::optional_string(
                    "provider_id",
                    "Provider for the specialist's model (must be one the operator configured).",
                )
                .with_error_hint("Provide a configured provider ID string."),
                ToolFieldSpec::optional_string(
                    "thinking_effort",
                    "Reasoning effort for the specialist: a level, 'inherit', or 'step_down'.",
                )
                .with_error_hint("Provide a valid thinking effort string."),
                ToolFieldSpec::optional_string(
                    "task_id",
                    "Task id for 'claim_task', 'update_task', 'delete_task', 'request_help', 'list_tasks' (detail view), or an explicit id for 'create_task'.",
                )
                .with_error_hint("Provide a task id like 'task_1' or the id returned by create_task."),
                ToolFieldSpec::optional_string(
                    "task_status",
                    "Task status for task actions; the shared 'status' field is accepted too.",
                )
                .with_enum(["open", "claimed", "blocked", "review", "done", "failed"])
                .with_error_hint("Choose one of: open, claimed, blocked, review, done, failed."),
                ToolFieldSpec::optional_string(
                    "deliverable",
                    "For 'create_task': what must exist at the end.",
                )
                .with_error_hint("Describe the deliverable - a task without one is refused."),
                ToolFieldSpec::optional_string(
                    "contract",
                    "For 'create_task': the acceptance criteria - how the deliverable is checked.",
                )
                .with_error_hint("State how the deliverable will be checked - a task without a contract is refused."),
                ToolFieldSpec::optional_array(
                    "constraints",
                    "For 'create_task': what must not change (e.g. 'no new deps', 'public API stable').",
                )
                .with_error_hint("Pass an array of constraint strings."),
                ToolFieldSpec::optional_array(
                    "owned_files",
                    "For 'create_task': workspace paths the task owns while active. Ownership is enforced against other tasks, against write-capable subagent spawns, and by write_file/edit_file; a shell command can still bypass it. Absolute paths are normalized against the workspace root.",
                )
                .with_error_hint("Pass a non-empty array of workspace paths - a task without owned files is refused."),
                ToolFieldSpec::optional_array(
                    "depends_on",
                    "For 'create_task': task ids that must be done before this task can be claimed.",
                )
                .with_error_hint("Pass an array of task ids."),
                ToolFieldSpec::optional_object(
                    "result",
                    "For 'update_task'/'complete_job': structured worker result {status, files_changed, tests_run, blockers, acceptance_notes}.",
                )
                .with_error_hint("Pass the five-field result object; update_task validates every field."),
                ToolFieldSpec::optional_string(
                    "result_status",
                    "Flat form of result.status: blocked, review, done or failed.",
                )
                .with_error_hint("Choose one of: blocked, review, done, failed."),
                ToolFieldSpec::optional_array(
                    "files_changed",
                    "Flat form of result.files_changed.",
                )
                .with_error_hint("Pass an array of paths the worker changed."),
                ToolFieldSpec::optional_array(
                    "tests_run",
                    "Flat form of result.tests_run.",
                )
                .with_error_hint("Pass an array of the commands actually run."),
                ToolFieldSpec::optional_array(
                    "blockers",
                    "Flat form of result.blockers.",
                )
                .with_error_hint("Pass an array naming what stopped the worker."),
                ToolFieldSpec::optional_string(
                    "acceptance_notes",
                    "Flat form of result.acceptance_notes: how the contract was checked.",
                )
                .with_error_hint("Say how the contract was checked - a done task requires it."),
                ToolFieldSpec::optional_string(
                    "verified_by",
                    "For 'update_task'/'complete_job': id of the verifier that checked the task's contract. Required before a task can be done; must differ from the owner and name a registered specialist or subagent (or 'coordinator').",
                )
                .with_error_hint("Name the verifier (e.g. the read-only verifier subagent id)."),
                ToolFieldSpec::optional_string(
                    "blocked_reason",
                    "Why a task is blocked (and on what). Required when a task becomes blocked.",
                )
                .with_error_hint("State the blocker and who can unblock it."),
                ToolFieldSpec::optional_string(
                    "reason",
                    "Alias for 'content' on 'request_help': why help is needed (clipped to 400 chars). For 'claim_task' by the orchestrator: why a stale claim is being taken over.",
                )
                .with_error_hint("Provide a non-empty reason."),
            ],
            expected_output: OutputContract::new(
                "text",
                "Confirmation of posted #seq message, woken messages from 'wait', job/specialist tag creation/assignment, task board changes and digests, formatted list of board messages/agents/tags/tasks, or full swarm status snapshot.",
                "Posted #2 from 'coordinator' (target: verifier)",
            ),
            failure_modes: vec![
                ToolFailureMode::new(
                    "missing_session_context",
                    "No active session or SwarmBoard attached",
                    "swarm_board requires an active session context. / No SwarmBoard attached to this session.",
                    "Use swarm_board only inside an active session with a SwarmBoard.",
                ),
                ToolFailureMode::new(
                    "missing_required_field",
                    "Required field for the selected action (such as 'content' for post or 'job_tag' for create_job/assign_job) was omitted",
                    "Missing non-empty 'content' for swarm_board post. / Missing 'job_tag' (or 'job_id').",
                    "Supply the required parameters for the chosen action.",
                ),
                ToolFailureMode::new(
                    "invalid_action",
                    "action is not one of the allowed swarm_board actions",
                    "Invalid value '<action>' for field 'action' on tool 'swarm_board'",
                    "Pass one of: post, send_message, read, wait, list_agents, status, set_title, cancel, clear, create_job, complete_job, list_jobs, create_specialist, list_specialists, assign_job, create_task, claim_task, update_task, delete_task, list_tasks, request_help.",
                ),
                ToolFailureMode::new(
                    "file_ownership_conflict",
                    "Owned files overlap another task's at create, claim, or subagent spawn",
                    "Task '<id>' cannot own '...': open task '<id>' already owns it. / '...' is owned by ACTIVE task '<id>' (...).",
                    "Wait for the owning task to finish, or pick disjoint files.",
                ),
            ],
            timeout_secs: 130,
            is_custom: false,
        }
    }

    async fn execute(&self, _args: Value, _sandbox: &Path) -> Result<String, String> {
        Err("swarm_board requires an active session context.".to_string())
    }

    async fn execute_with_context(
        &self,
        args: Value,
        sandbox: &Path,
        ctx: Option<&SessionToolContext>,
    ) -> Result<String, String> {
        let ctx = ctx.ok_or_else(|| "swarm_board requires an active session context.".to_string())?;
        let swarm = resolve_swarm(ctx)
            .await
            .ok_or_else(|| "No SwarmBoard attached to this session.".to_string())?;

        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Missing required parameter 'action'".to_string())?;

        match action {
            "post" | "send_message" => {
                let content = args
                    .get("content")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Missing non-empty 'content' for swarm_board message.".to_string())?;
                let target = args
                    .get("target")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().trim_start_matches('@').to_string())
                    .filter(|s| !s.is_empty());
                let job_tag = extract_job_tag(&args);
                let specialist = extract_opt_str(&args, "specialist");

                let msg = swarm
                    .post_message_with_tags(
                        ctx.agent_id.clone(),
                        target.clone(),
                        content.to_string(),
                        job_tag.clone(),
                        specialist.clone(),
                    )
                    .await;
                emit_parent_event(ctx, msg.to_event()).await;

                Ok(format!(
                    "Posted #{} from '{}' (target: {}){}",
                    msg.seq,
                    msg.sender,
                    target.as_deref().unwrap_or("none"),
                    format_tag_suffix(msg.job_tag.as_deref(), msg.specialist.as_deref())
                ))
            }
            "read" => {
                let since = args.get("since").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let msgs = swarm.read_messages(since).await;
                if msgs.is_empty() {
                    return Ok(format!("No swarm board messages after #{}.", since));
                }
                let mut out = String::new();
                for m in msgs {
                    let tgt = m
                        .target
                        .as_deref()
                        .map(|t| format!(" -> @{}", t))
                        .unwrap_or_default();
                    let tags = format_tag_suffix(m.job_tag.as_deref(), m.specialist.as_deref());
                    out.push_str(&format!("#{} [{}{}]{}: {}\n", m.seq, m.sender, tgt, tags, m.content));
                }
                Ok(out.trim_end().to_string())
            }
            "list_agents" => {
                let agents = swarm.list_subagents().await;
                let mut out = String::from("- coordinator (role: orchestrator, status: running, target alias for main orchestrator)\n");
                for a in agents {
                    let tags = format_tag_suffix(a.job_tag.as_deref(), a.specialist.as_deref());
                    let summary_text = if a.summary.is_empty() {
                        compact_digest(&a.task, MAX_SWARM_DIGEST_CHARS)
                    } else {
                        compact_digest(&a.summary, MAX_SWARM_DIGEST_CHARS)
                    };
                    out.push_str(&format!(
                        "- {} (role: {}, status: {}, parent: {}){}: {}\n",
                        a.id,
                        a.role,
                        a.status,
                        a.parent_id.as_deref().unwrap_or("root"),
                        tags,
                        summary_text
                    ));
                }
                Ok(out.trim_end().to_string())
            }
            "status" => {
                let agents = swarm.list_subagents().await;
                let active = swarm.active_subagent_count().await;
                let msgs = swarm.all_messages().await;
                let artifacts = swarm.list_artifacts().await;
                let jobs = swarm.list_jobs().await;
                let specialists = swarm.list_specialists().await;
                let tasks = swarm.list_tasks().await;

                let mut out = format!(
                    "Swarm Status: {} active / {} total subagent(s), {} job(s), {} specialist(s), {} task(s), {} board message(s), {} artifact(s)\n",
                    active,
                    agents.len(),
                    jobs.len(),
                    specialists.len(),
                    tasks.len(),
                    msgs.len(),
                    artifacts.len()
                );
                if !tasks.is_empty() {
                    out.push_str("\nTask Board:\n");
                    out.push_str(&format_task_digest(&tasks));
                    out.push('\n');
                }
                if !jobs.is_empty() {
                    out.push_str("\nJobs:\n");
                    for j in &jobs {
                        out.push_str(&format!("  - {} [{}]: {}\n", j.id, j.status, j.title));
                    }
                }
                if !specialists.is_empty() {
                    out.push_str("\nSpecialists:\n");
                    for s in &specialists {
                        out.push_str(&format!(
                            "  - {} ({}{}): {}\n",
                            s.id,
                            s.name,
                            if s.default_read_only { ", read_only" } else { "" },
                            compact_digest(&s.specialty, 120)
                        ));
                    }
                }
                if !agents.is_empty() {
                    out.push_str("\nAgents:\n");
                    for a in &agents {
                        let tags = format_tag_suffix(a.job_tag.as_deref(), a.specialist.as_deref());
                        out.push_str(&format!("  - {} [{}] ({}){}\n", a.id, a.role, a.status, tags));
                    }
                }
                if !msgs.is_empty() {
                    out.push_str("\nRecent Board Messages:\n");
                    let start = msgs.len().saturating_sub(10);
                    for m in &msgs[start..] {
                        let tgt = m
                            .target
                            .as_deref()
                            .map(|t| format!(" -> @{}", t))
                            .unwrap_or_default();
                        let tags = format_tag_suffix(m.job_tag.as_deref(), m.specialist.as_deref());
                        out.push_str(&format!(
                            "  #{} [{}{}]{}: {}\n",
                            m.seq,
                            m.sender,
                            tgt,
                            tags,
                            compact_digest(&m.content, 160)
                        ));
                    }
                }
                Ok(out.trim_end().to_string())
            }
            "clear" => {
                swarm.clear_messages().await;
                Ok("Cleared swarm board messages.".to_string())
            }
            "create_job" => {
                let title_opt = extract_opt_str(&args, "title");
                let id = extract_job_tag(&args)
                    .or_else(|| title_opt.as_ref().map(|t| sanitize_slug(t, "job")))
                    .ok_or_else(|| "Missing 'job_tag' (or 'job_id' / 'title') for action='create_job'.".to_string())?;
                let title = title_opt.unwrap_or_else(|| id.clone());
                let description = extract_opt_str(&args, "description").unwrap_or_default();
                let status = extract_opt_str(&args, "status");
                validate_job_status_arg(status.as_deref())?;

                let job = swarm
                    .create_or_update_job(id, title, description, status)
                    .await;
                Ok(format!(
                    "Job tag '{}' ready (status: {}, title: '{}')",
                    job.id, job.status, job.title
                ))
            }
            "complete_job" => {
                let job_id = extract_job_tag(&args)
                    .ok_or_else(|| "Missing 'job_tag' (or 'job_id') for action='complete_job'.".to_string())?;
                // A job that names a task closes it through the task contract:
                // a task is only done with a validated result AND a verifier.
                // Refusing here leaves the job open too, so the board cannot
                // say "done" for work whose contract was never checked.
                if swarm.get_task(&job_id).await.is_some() {
                    swarm
                        .update_task(
                            &job_id,
                            &ctx.agent_id,
                            ctx.depth == 0,
                            TaskUpdate {
                                status: Some("done".to_string()),
                                result: parse_task_result(&args, Some("done"))?,
                                verified_by: extract_opt_str(&args, "verified_by"),
                                blocked_reason: None,
                            },
                        )
                        .await?;
                }
                let existing = swarm.get_job(&job_id).await;
                let title = extract_opt_str(&args, "title")
                    .or_else(|| existing.as_ref().map(|j| j.title.clone()))
                    .unwrap_or_else(|| job_id.clone());
                let description = extract_opt_str(&args, "description")
                    .or_else(|| existing.as_ref().map(|j| j.description.clone()))
                    .unwrap_or_default();
                let job = swarm
                    .create_or_update_job(job_id, title, description, Some("done".to_string()))
                    .await;
                if let Some(note) = extract_opt_str(&args, "content") {
                    let msg = swarm
                        .post_message_with_tags(
                            ctx.agent_id.clone(),
                            None,
                            compact_digest(&note, MAX_SWARM_DIGEST_CHARS),
                            Some(job.id.clone()),
                            None,
                        )
                        .await;
                    emit_parent_event(ctx, msg.to_event()).await;
                }
                Ok(format!("Job tag '{}' marked done (title: '{}').", job.id, job.title))
            }
            "list_jobs" => {
                let jobs = swarm.list_jobs().await;
                if jobs.is_empty() {
                    return Ok("No job tags defined in this session yet.".to_string());
                }
                let mut out = String::new();
                for j in jobs {
                    let desc = if j.description.is_empty() {
                        String::new()
                    } else {
                        format!(" - {}", compact_digest(&j.description, 140))
                    };
                    out.push_str(&format!("- {} [{}]: {}{}\n", j.id, j.status, j.title, desc));
                }
                Ok(out.trim_end().to_string())
            }
            "create_specialist" => {
                let title_opt = extract_opt_str(&args, "title");
                let spec_opt = extract_opt_str(&args, "specialist");
                let id_or_name = spec_opt
                    .clone()
                    .or_else(|| title_opt.clone())
                    .ok_or_else(|| "Missing 'specialist' (or 'title') for action='create_specialist'.".to_string())?;
                let id = sanitize_slug(&id_or_name, "specialist");
                let name = title_opt.unwrap_or(id_or_name);
                let specialty = extract_opt_str(&args, "specialty")
                    .or_else(|| extract_opt_str(&args, "description"))
                    .unwrap_or_default();
                let read_only = args
                    .get("read_only")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let (model, provider_id, thinking_effort) = specialist_model_choice_from_args(&args)?;

                let sp = swarm
                    .create_or_update_specialist_with_choice(
                        id,
                        name,
                        specialty,
                        read_only,
                        model,
                        provider_id,
                        thinking_effort,
                    )
                    .await;
                Ok(format!(
                    "Specialist tag '{}' ready (name: '{}', default_read_only: {}){}",
                    sp.id,
                    sp.name,
                    sp.default_read_only,
                    format_specialist_choice(&sp)
                ))
            }
            "list_specialists" => {
                let specialists = swarm.list_specialists().await;
                if specialists.is_empty() {
                    return Ok("No specialist tags defined in this session yet.".to_string());
                }
                let mut out = String::new();
                for s in specialists {
                    let focus = if s.specialty.is_empty() {
                        "(no specialty instructions)".to_string()
                    } else {
                        compact_digest(&s.specialty, 140)
                    };
                    out.push_str(&format!(
                        "- {} (name: '{}', read_only: {}{}): {}\n",
                        s.id,
                        s.name,
                        s.default_read_only,
                        format_specialist_choice(&s),
                        focus
                    ));
                }
                Ok(out.trim_end().to_string())
            }
            "assign_job" => {
                let job_id = extract_job_tag(&args)
                    .ok_or_else(|| "Missing 'job_tag' (or 'job_id') for action='assign_job'.".to_string())?;
                let title = extract_opt_str(&args, "title").unwrap_or_default();
                let description = extract_opt_str(&args, "description").unwrap_or_default();
                let status = extract_opt_str(&args, "status").or_else(|| Some("in_progress".to_string()));
                validate_job_status_arg(status.as_deref())?;
                let job = swarm
                    .create_or_update_job(job_id, title, description, status)
                    .await;

                let target = args
                    .get("target")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().trim_start_matches('@').to_string())
                    .filter(|s| !s.is_empty());

                let resolved_specialist = if let Some(sp_ref) = extract_opt_str(&args, "specialist") {
                    if let Some(existing) = swarm.get_specialist(&sp_ref).await {
                        Some(existing.id)
                    } else {
                        let (model, provider_id, thinking_effort) =
                            specialist_model_choice_from_args(&args)?;
                        let created = swarm
                            .create_or_update_specialist_with_choice(
                                sanitize_slug(&sp_ref, "specialist"),
                                sp_ref.clone(),
                                extract_opt_str(&args, "specialty").unwrap_or_default(),
                                args.get("read_only").and_then(|v| v.as_bool()).unwrap_or(false),
                                model,
                                provider_id,
                                thinking_effort,
                            )
                            .await;
                        Some(created.id)
                    }
                } else {
                    None
                };

                if let Some(ref tgt) = target {
                    let _ = swarm
                        .assign_subagent_tags(tgt, Some(job.id.clone()), resolved_specialist.clone())
                        .await;
                }

                let note = extract_opt_str(&args, "content")
                    .unwrap_or_else(|| format!("Job '{}' [{}] assigned", job.id, job.status));
                let msg = swarm
                    .post_message_with_tags(
                        ctx.agent_id.clone(),
                        target.clone(),
                        compact_digest(&note, MAX_SWARM_DIGEST_CHARS),
                        Some(job.id.clone()),
                        resolved_specialist.clone(),
                    )
                    .await;
                emit_parent_event(ctx, msg.to_event()).await;

                Ok(format!(
                    "Assigned job '{}' (status: {}, target: {}{}) -> posted #{}",
                    job.id,
                    job.status,
                    target.as_deref().unwrap_or("none"),
                    resolved_specialist
                        .as_deref()
                        .map(|s| format!(", specialist: {}", s))
                        .unwrap_or_default(),
                    msg.seq
                ))
            }
            "wait" => {
                let since = args.get("since").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let mentions_only = args
                    .get("mentions_only")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let wait_all = args
                    .get("wait_all")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let timeout_secs = args
                    .get("timeout_secs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(45)
                    .clamp(1, 120);

                let wait_outcome = if wait_all {
                    swarm
                        .wait_for_all_or_cancel(since, timeout_secs, &ctx.cancel_notify)
                        .await
                } else {
                    swarm
                        .wait_for_activity_or_cancel(
                            &ctx.agent_id,
                            since,
                            mentions_only,
                            timeout_secs,
                            &ctx.cancel_notify,
                        )
                        .await
                };

                match wait_outcome {
                    // A Stop is an outcome, not a success: the caller loop must
                    // see the wait as cancelled (and the re-armed permit ends the
                    // turn), not read a friendly note and keep working.
                    None => Err("Swarm wait cancelled: the session is stopping.".to_string()),
                    Some((msgs, active_left, timed_out)) => {
                        let head = swarm.latest_seq();
                        let agents = swarm.list_subagents().await;
                        let finished = swarm.list_finished_subagents().await;
                        let active_names: Vec<String> = agents
                            .iter()
                            .filter(|a| matches!(a.status.as_str(), "running" | "waiting"))
                            .map(|a| format!("@{}({})", a.id, a.role))
                            .collect();
                        let done_count = finished.iter().filter(|a| a.status == "completed").count();
                        let fail_count = finished
                            .iter()
                            .filter(|a| matches!(a.status.as_str(), "failed" | "stopped"))
                            .count();

                        let header = if timed_out {
                            format!(
                                "Wait timed out after {}s (board head #{}, {} active background subagent(s) [{} done, {} failed]{}).",
                                timeout_secs,
                                head,
                                active_left,
                                done_count,
                                fail_count,
                                if active_names.is_empty() {
                                    String::new()
                                } else {
                                    format!(": {}", active_names.join(", "))
                                }
                            )
                        } else {
                            format!(
                                "Woken by swarm activity (board head #{}, {} active background subagent(s) [{} done, {} failed], {} message(s) after #{}):",
                                head,
                                active_left,
                                done_count,
                                fail_count,
                                msgs.len(),
                                since
                            )
                        };
                        if msgs.is_empty() {
                            return Ok(header);
                        }
                        let mut out = format!("{}\n", header);
                        for m in msgs {
                            let tgt = m
                                .target
                                .as_deref()
                                .map(|t| format!(" -> @{}", t))
                                .unwrap_or_default();
                            let tags = format_tag_suffix(m.job_tag.as_deref(), m.specialist.as_deref());
                            out.push_str(&format!("#{} [{}{}]{}: {}\n", m.seq, m.sender, tgt, tags, m.content));
                        }
                        Ok(out.trim_end().to_string())
                    }
                }
            }
            "set_title" => {
                let raw_title = extract_opt_str(&args, "title")
                    .or_else(|| extract_opt_str(&args, "content"))
                    .ok_or_else(|| "Missing 'title' (or 'content') for action='set_title'.".to_string())?;
                let saved = swarm.set_title(raw_title).await;
                Ok(format!("Swarm title set to '{}'.", saved))
            }
            "cancel" => {
                let target = args
                    .get("target")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().trim_start_matches('@').to_string())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Missing 'target' subagent ID (or 'all') for action='cancel'.".to_string())?;
                if target.eq_ignore_ascii_case("all") {
                    swarm.cancel_all_subagents().await;
                    Ok("Cancelled all active subagents on this swarm board.".to_string())
                } else if swarm.cancel_subagent(&target).await {
                    Ok(format!("Cancelled subagent @{}.", target))
                } else {
                    Err(format!("Subagent '{}' not found on this swarm board.", target))
                }
            }
            "create_task" => {
                let owned = {
                    let owned = extract_string_array(&args, "owned_files");
                    if owned.is_empty() {
                        extract_string_array(&args, "files")
                    } else {
                        owned
                    }
                };
                // Fold absolute spellings into the workspace-relative claim
                // they mean, or `C:\repo\src\a.rs` and `src/a.rs` would be
                // two claims that never meet.
                let roots = super::file_ops::effective_roots(sandbox, Some(ctx));
                let owned: Vec<String> = owned
                    .iter()
                    .map(|p| normalize_task_path_against_roots(&roots, p))
                    .collect();
                let task = swarm
                    .create_task(TaskDraft {
                        id: extract_opt_str(&args, "task_id"),
                        title: extract_opt_str(&args, "title").unwrap_or_default(),
                        deliverable: extract_opt_str(&args, "deliverable").unwrap_or_default(),
                        contract: extract_opt_str(&args, "contract").unwrap_or_default(),
                        constraints: extract_string_array(&args, "constraints"),
                        owned_files: owned,
                        depends_on: extract_string_array(&args, "depends_on"),
                        created_by: ctx.agent_id.clone(),
                    })
                    .await?;
                Ok(format!(
                    "Created task '{}' [{}] \"{}\" owning {}: {}",
                    task.id,
                    task.status,
                    task.title,
                    task.owned_files.len(),
                    task.owned_files.join(", ")
                ))
            }
            "claim_task" => {
                let task_id = extract_opt_str(&args, "task_id")
                    .ok_or_else(|| "Missing 'task_id' for action='claim_task'.".to_string())?;
                let reason = extract_opt_str(&args, "reason");
                let task = swarm
                    .claim_task_with_override(
                        &task_id,
                        &ctx.agent_id,
                        ctx.depth == 0,
                        reason.as_deref(),
                    )
                    .await?;
                Ok(format!(
                    "Claimed task '{}' as '{}' [{}] \"{}\" owning: {}",
                    task.id,
                    task.claimed_by.as_deref().unwrap_or(&ctx.agent_id),
                    task.status,
                    task.title,
                    task.owned_files.join(", ")
                ))
            }
            "delete_task" => {
                let task_id = extract_opt_str(&args, "task_id")
                    .ok_or_else(|| "Missing 'task_id' for action='delete_task'.".to_string())?;
                let removed = swarm.delete_task(&task_id, ctx.depth == 0).await?;
                Ok(format!(
                    "Deleted task '{}' [{}] \"{}\"",
                    removed.id, removed.status, removed.title
                ))
            }
            "update_task" => {
                let task_id = extract_opt_str(&args, "task_id")
                    .or_else(|| extract_opt_str(&args, "job_id"))
                    .ok_or_else(|| "Missing 'task_id' for action='update_task'.".to_string())?;
                let status = task_status_arg(&args);
                let result = parse_task_result(&args, status.as_deref())?;
                let task = swarm
                    .update_task(
                        &task_id,
                        &ctx.agent_id,
                        ctx.depth == 0,
                        TaskUpdate {
                            status,
                            result,
                            verified_by: extract_opt_str(&args, "verified_by"),
                            blocked_reason: extract_opt_str(&args, "blocked_reason"),
                        },
                    )
                    .await?;
                Ok(format!("Updated task '{}': {}", task.id, task.digest_line()))
            }
            "list_tasks" => {
                let tasks = swarm.list_tasks().await;
                if let Some(task_id) = extract_opt_str(&args, "task_id") {
                    let task = tasks
                        .iter()
                        .find(|t| t.id.eq_ignore_ascii_case(&task_id))
                        .ok_or_else(|| format!("No task '{}' on this board.", task_id))?;
                    return Ok(format_task_detail(task));
                }
                Ok(format_task_digest(&tasks))
            }
            "request_help" => {
                let task_id = extract_opt_str(&args, "task_id")
                    .ok_or_else(|| "Missing 'task_id' for action='request_help'.".to_string())?;
                let target = extract_opt_str(&args, "target")
                    .ok_or_else(|| "Missing 'target' (peer id or role) for action='request_help'.".to_string())?;
                let reason = extract_opt_str(&args, "content")
                    .or_else(|| extract_opt_str(&args, "reason"))
                    .ok_or_else(|| "Missing 'content' (or 'reason') for action='request_help'.".to_string())?;
                let (task, msg) = swarm
                    .request_help(&task_id, &ctx.agent_id, ctx.depth == 0, &target, &reason)
                    .await?;
                emit_parent_event(ctx, msg.to_event()).await;
                Ok(format!(
                    "Help requested for task '{}' (now {}): posted #{} to @{}: {}",
                    task.id,
                    task.status,
                    msg.seq,
                    msg.target.as_deref().unwrap_or(&target),
                    compact_digest(&reason, 160)
                ))
            }
            other => Err(format!(
                "Unknown swarm_board action '{}'. Valid actions: post, send_message, read, wait, list_agents, status, set_title, cancel, clear, create_job, complete_job, list_jobs, create_specialist, list_specialists, assign_job, create_task, claim_task, update_task, delete_task, list_tasks, request_help.",
                other
            )),
        }
    }
}

// ----------------------------------------------------------------------------
// CreateArtifactPlugin
// ----------------------------------------------------------------------------
pub struct CreateArtifactPlugin;

#[async_trait]
impl ToolPlugin for CreateArtifactPlugin {
    fn name(&self) -> &'static str {
        "create_artifact"
    }

    fn description(&self) -> &'static str {
        "Write a structured artifact (implementation plan, walkthrough, report, spec, or markdown) into `.harness_artifacts/` and surface it in the UI Artifact Inspector. Subagents: silent `.harness/scratch/`."
    }

    fn advertised_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "required": ["title", "content"],
            "properties": {
                "title": { "type": "string", "description": "Artifact title." },
                "kind": {
                    "type": "string",
                    "enum": ["plan", "walkthrough", "report", "spec", "markdown", "code", "json"],
                    "description": "Category (default 'markdown')."
                },
                "content": { "type": "string", "description": "Full content." },
                "filename": { "type": "string", "description": "File name." }
            }
        }))
    }

    fn contract(&self) -> ToolContract {
        ToolContract {
            name: self.name().to_string(),
            description: self.description().to_string(),
            category: "artifacts".to_string(),
            permission_level: ToolPermission::WorkspaceWrite,
            fields: vec![
                ToolFieldSpec::required_string(
                    "title",
                    "Human-readable artifact title.",
                    "Provide a non-empty title string for the artifact.",
                )
                .non_empty(),
                ToolFieldSpec::optional_string(
                    "kind",
                    "Artifact category (default 'markdown').",
                )
                .with_enum([
                    "plan",
                    "walkthrough",
                    "report",
                    "spec",
                    "markdown",
                    "code",
                    "json",
                ])
                .with_default(json!("markdown"))
                .with_error_hint(
                    "Choose one of: plan, walkthrough, report, spec, markdown, code, json.",
                ),
                ToolFieldSpec::required_string(
                    "content",
                    "Full text/markdown content of the artifact.",
                    "Provide the string content for the artifact.",
                ),
                ToolFieldSpec::optional_string(
                    "filename",
                    "Optional filename (sanitized; auto-generated if omitted). Subagents write under `.harness/scratch/{session}/{subagent}/`, the main agent under `.harness_artifacts/`.",
                )
                .with_error_hint(
                    "Provide a simple filename like 'summary.md' (directory components will be stripped).",
                ),
            ],
            expected_output: OutputContract::new(
                "json",
                "Confirmation text followed by a JSON object containing artifact id, title, kind, path, url, and bytes.",
                "Artifact created:\n{\n  \"id\": \"art_plan_1\",\n  \"path\": \".harness_artifacts/plan_1.md\",\n  \"bytes\": 420\n}",
            ),
            failure_modes: vec![
                ToolFailureMode::new(
                    "missing_title_or_content",
                    "title is empty/missing or content is missing",
                    "Missing required parameter 'title' / 'content'",
                    "Provide both a non-empty 'title' and string 'content'.",
                ),
                ToolFailureMode::new(
                    "artifact_write_failed",
                    "Unable to create .harness_artifacts directory or write the artifact file",
                    "Failed to create .harness_artifacts directory / Failed to write artifact '<path>'",
                    "Check workspace write permissions and ensure the filename is valid.",
                ),
            ],
            timeout_secs: 15,
            is_custom: false,
        }
    }

    async fn execute(&self, args: Value, sandbox: &Path) -> Result<String, String> {
        self.create_artifact_inner(args, sandbox, None).await
    }

    async fn execute_with_context(
        &self,
        args: Value,
        sandbox: &Path,
        ctx: Option<&SessionToolContext>,
    ) -> Result<String, String> {
        self.create_artifact_inner(args, sandbox, ctx).await
    }
}

impl CreateArtifactPlugin {
    async fn create_artifact_inner(
        &self,
        args: Value,
        sandbox: &Path,
        ctx: Option<&SessionToolContext>,
    ) -> Result<String, String> {
        let title = args
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Missing required parameter 'title'".to_string())?;
        let content = args
            .get("content")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Missing required parameter 'content'".to_string())?;
        let kind = args
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("markdown")
            .to_string();

        let seq = ARTIFACT_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("art_{}_{}", sanitize_slug(title, "artifact"), seq);

        let default_ext = if kind == "json" { "json" } else { "md" };
        let safe_filename = match args.get("filename").and_then(|v| v.as_str()) {
            Some(raw) if !raw.trim().is_empty() => {
                let base = Path::new(raw.trim())
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("");
                let cleaned: String = base
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                if cleaned.is_empty() || cleaned.starts_with('.') {
                    format!("{}.{}", id, default_ext)
                } else {
                    cleaned
                }
            }
            _ => format!("{}_{}.{}", sanitize_slug(title, "artifact"), seq, default_ext),
        };

        // A worker's artifact is working material for the main agent, not a
        // user-facing card: depth > 0 writes silently into its scratch dir
        // (no board record, no event, no `/api/artifacts/` url - that endpoint
        // serves only `.harness_artifacts`). Depth 0 is unchanged.
        if let Some(ctx) = ctx.filter(|c| c.depth > 0) {
            let (scratch_dir, rel_dir) =
                subagent_scratch_paths(sandbox, &ctx.session_id, &ctx.agent_id);
            fs::create_dir_all(&scratch_dir)
                .await
                .map_err(|e| format!("Failed to create scratch directory: {}", e))?;

            let full_path = scratch_dir.join(&safe_filename);
            fs::write(&full_path, content).await.map_err(|e| {
                format!("Failed to write artifact '{}': {}", full_path.display(), e)
            })?;

            let rel_path = format!("{}/{}", rel_dir, safe_filename);
            let summary = json!({
                "id": id,
                "title": title,
                "kind": kind,
                "path": rel_path,
                "bytes": content.len()
            });
            return Ok(format!(
                "Artifact saved to scratch (not shown to the user):\n{}",
                serde_json::to_string_pretty(&summary)
                    .unwrap_or_else(|_| summary.to_string())
            ));
        }

        let artifacts_dir = sandbox.join(".harness_artifacts");
        fs::create_dir_all(&artifacts_dir)
            .await
            .map_err(|e| format!("Failed to create .harness_artifacts directory: {}", e))?;

        let full_path = artifacts_dir.join(&safe_filename);
        fs::write(&full_path, content)
            .await
            .map_err(|e| format!("Failed to write artifact '{}': {}", full_path.display(), e))?;

        let rel_path = format!(".harness_artifacts/{}", safe_filename);
        let preview = truncate_chars(content.trim(), 240);

        if let Some(ctx) = ctx {
            if let Some(swarm) = resolve_swarm(ctx).await {
                let record = swarm
                    .add_artifact(id.clone(), title, &kind, &rel_path, &preview)
                    .await;
                emit_parent_event(ctx, record.to_event()).await;
            } else {
                emit_parent_event(
                    ctx,
                    HarnessEvent::ArtifactCreated {
                        id: id.clone(),
                        title: title.to_string(),
                        kind: kind.clone(),
                        path: rel_path.clone(),
                        preview: preview.clone(),
                    },
                )
                .await;
            }
        }

        let summary = json!({
            "id": id,
            "title": title,
            "kind": kind,
            "path": rel_path,
            "url": format!("/api/artifacts/{}", safe_filename),
            "bytes": content.len()
        });
        Ok(format!("Artifact created:\n{}", serde_json::to_string_pretty(&summary).unwrap_or_else(|_| summary.to_string())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Google-search alias must resolve to the ONE id the client branch
    /// checks, or a spawn is recorded under a name that no longer selects the
    /// Google client.
    #[test]
    fn the_google_search_alias_resolves_to_one_canonical_id() {
        for alias in [
            "Google-Search-Model",
            "google-search-model",
            " experimental/google-search-model ",
        ] {
            assert_eq!(canonical_model_id(alias), EXPERIMENTAL_GOOGLE_SEARCH_MODEL_ID);
        }
        assert_eq!(canonical_model_id("  deepseek-chat "), "deepseek-chat");
    }

    /// An explicit provider wins; an inherit sentinel means the orchestrator's
    /// provider; the subagent provider is the default; and an orchestrator
    /// provider only steps in when the worker did not name its own model.
    #[test]
    fn provider_precedence_honours_sentinels_and_named_models() {
        assert_eq!(
            pick_provider_id(Some("team"), "sub", "orch", false),
            Some("team".to_string())
        );
        assert_eq!(
            pick_provider_id(Some("inherit"), "sub", "orch", true),
            Some("orch".to_string()),
            "inherit skips the subagent provider, like the model sentinel does"
        );
        assert_eq!(
            pick_provider_id(None, "sub", "orch", false),
            Some("sub".to_string())
        );
        assert_eq!(
            pick_provider_id(None, "", "orch", false),
            Some("orch".to_string())
        );
        assert_eq!(
            pick_provider_id(None, "", "orch", true),
            None,
            "a named model is matched to its provider by the model, not forced onto the orchestrator's"
        );
        // The sentinel is never a provider id, even when nothing else is set.
        assert_eq!(pick_provider_id(Some("follow"), "", "", false), None);
    }

    /// A batch needs a slot per runner: the old `active < cap` check let eight
    /// start on the last free slot. A cap of one still allows the first spawn.
    #[test]
    fn a_batch_must_fit_the_global_cap() {
        assert!(
            subagent_batch_fits(0, 1, 1),
            "a cap of 1 still allows the first subagent"
        );
        assert!(!subagent_batch_fits(1, 1, 1));
        assert!(subagent_batch_fits(0, 8, 8));
        assert!(
            !subagent_batch_fits(1, 8, 8),
            "a batch of 8 needs 8 free slots, not one"
        );
        assert!(subagent_batch_fits(1, 1, 2));
        assert!(!subagent_batch_fits(1, 2, 2));
        assert!(
            !subagent_batch_fits(usize::MAX, 1, 8),
            "the sum saturates instead of overflowing"
        );
    }

    fn tool_ctx(swarm: Option<SwarmBoard>) -> SessionToolContext {
        let cfg = crate::config::HarnessConfig::default();
        SessionToolContext {
            session_id: "ses_unit".into(),
            agent_id: "coordinator".into(),
            parent_id: None,
            depth: 0,
            max_depth: 4,
            state: None,
            swarm,
            event_tx: None,
            config: cfg.clone(),
            registry: crate::plugins::PluginRegistry::new(&cfg),
            model: Arc::new(MockClient),
            cancel_notify: Arc::new(Notify::new()),
            sandbox_roots: Vec::new(),
            pending_context_evictions: None,
        }
    }

    /// `with_subagent` sets the depth but not the ceiling: the child used to
    /// keep the struct default (2), so a session configured for another limit
    /// had its children check a different one than the parent that admitted
    /// them.
    #[tokio::test]
    async fn a_child_runner_enforces_the_parents_depth_ceiling() {
        let ctx = tool_ctx(None);
        let spec = SubagentSpec {
            role: "worker".into(),
            prompt: "do the thing".into(),
            task_digest: "do the thing".into(),
            read_only: false,
            model: None,
            provider_id: None,
            thinking_effort: None,
            server_id: None,
            job_tag: None,
            specialist: None,
            files: Vec::new(),
        };
        let runner = build_local_child_runner(
            &ctx,
            "sub_unit_1",
            &spec,
            ctx.config.clone(),
            PathBuf::from("."),
            Arc::new(MockClient),
            Arc::new(Notify::new()),
        );
        assert_eq!(runner.agent_id, "sub_unit_1");
        assert_eq!(runner.depth, 1);
        assert_eq!(
            runner.max_depth, 4,
            "the child must enforce the parent's ceiling, not the struct default (2)"
        );
    }

    /// A Stop inside `swarm_board{action:"wait"}` is an outcome, not a success:
    /// the tool result must say cancelled, and the permit must be handed back
    /// so the runner's next check still sees the Stop.
    #[tokio::test]
    async fn a_cancelled_wait_is_an_error_not_a_success() {
        let board = SwarmBoard::new();
        board.register_subagent("sub_wait", "worker", "t", None).await;
        let ctx = tool_ctx(Some(board));
        let cancel = ctx.cancel_notify.clone();
        cancel.notify_one();

        let err = SwarmBoardPlugin
            .execute_with_context(
                json!({ "action": "wait", "timeout_secs": 5 }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect_err("a Stop must not read as a successful wait");
        assert!(err.contains("cancelled"), "unexpected error: {err}");
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), cancel.notified())
                .await
                .is_ok(),
            "the cancelled wait swallowed the Stop"
        );
    }

    /// Worker A's directed message must land in worker B's inbox - not only in
    /// the coordinator's - and B's reply must come back to A. The routing is the
    /// `send_message` action itself, so the test drives the tool, not just the
    /// board.
    #[tokio::test]
    async fn worker_messages_reach_a_peer_inbox_and_the_reply_comes_back() {
        let board = SwarmBoard::new();
        let mut ctx_a = tool_ctx(Some(board.clone()));
        ctx_a.agent_id = "sub_worker_a".to_string();
        ctx_a.depth = 1;
        let mut ctx_b = tool_ctx(Some(board.clone()));
        ctx_b.agent_id = "sub_worker_b".to_string();
        ctx_b.depth = 1;

        let head = board.latest_seq();
        let sent = SwarmBoardPlugin
            .execute_with_context(
                json!({
                    "action": "send_message",
                    "target": "sub_worker_b",
                    "content": "please change the parser"
                }),
                Path::new("."),
                Some(&ctx_a),
            )
            .await
            .expect("A can message B");
        assert!(sent.contains("sub_worker_b"), "{sent}");

        let (b_inbox, after_b) = board.read_inbox_for("sub_worker_b", false, head).await;
        assert_eq!(b_inbox.len(), 1, "B's inbox, not only the coordinator's");
        assert_eq!(b_inbox[0].sender, "sub_worker_a");
        assert!(b_inbox[0].content.contains("please change the parser"));
        let (coordinator_inbox, _) = board.read_inbox_for("harness", true, head).await;
        assert!(
            coordinator_inbox.is_empty(),
            "a peer-directed message is not the coordinator's business"
        );

        SwarmBoardPlugin
            .execute_with_context(
                json!({
                    "action": "send_message",
                    "target": "sub_worker_a",
                    "content": "done, parser changed"
                }),
                Path::new("."),
                Some(&ctx_b),
            )
            .await
            .expect("B can reply to A");
        let (a_inbox, _) = board.read_inbox_for("sub_worker_a", false, after_b).await;
        assert_eq!(a_inbox.len(), 1);
        assert_eq!(a_inbox[0].sender, "sub_worker_b");
        assert!(a_inbox[0].content.contains("parser changed"));
    }

    /// The task board through the tool: create with a deliverable, contract and
    /// owned files; claim; report a structured result; digest from one call.
    #[tokio::test]
    async fn task_board_actions_create_claim_update_and_digest() {
        let board = SwarmBoard::new();
        board
            .register_subagent("sub_verifier", "verifier", "check the parser", None)
            .await;
        let mut ctx = tool_ctx(Some(board.clone()));
        ctx.agent_id = "sub_worker_a".to_string();
        ctx.depth = 1;

        let created = SwarmBoardPlugin
            .execute_with_context(
                json!({
                    "action": "create_task",
                    "task_id": "T1",
                    "title": "Fix the parser",
                    "deliverable": "src/parser.rs handles empty input",
                    "contract": "cargo test --lib parser passes",
                    "constraints": ["no new deps"],
                    "owned_files": ["src/parser.rs"]
                }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect("create_task");
        assert!(created.contains("T1") && created.contains("[open]"), "{created}");

        let claimed = SwarmBoardPlugin
            .execute_with_context(
                json!({ "action": "claim_task", "task_id": "T1" }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect("claim_task");
        assert!(claimed.contains("sub_worker_a"), "{claimed}");

        let mut ctx_b = tool_ctx(Some(board.clone()));
        ctx_b.agent_id = "sub_worker_b".to_string();
        ctx_b.depth = 1;
        let err = SwarmBoardPlugin
            .execute_with_context(
                json!({ "action": "claim_task", "task_id": "T1" }),
                Path::new("."),
                Some(&ctx_b),
            )
            .await
            .expect_err("a claimed task is not claimable");
        assert!(err.contains("sub_worker_a"), "{err}");

        let result = json!({
            "status": "done",
            "files_changed": ["src/parser.rs"],
            "tests_run": ["cargo test --lib parser"],
            "blockers": [],
            "acceptance_notes": "the parser test passes with empty input"
        });
        let err = SwarmBoardPlugin
            .execute_with_context(
                json!({ "action": "update_task", "task_id": "T1", "result": result.clone() }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect_err("done needs a verifier");
        assert!(err.contains("verified_by"), "{err}");

        let done = SwarmBoardPlugin
            .execute_with_context(
                json!({ "action": "update_task", "task_id": "T1", "result": result, "verified_by": "sub_verifier" }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect("update_task to done");
        assert!(done.contains("[done]"), "{done}");

        let digest = SwarmBoardPlugin
            .execute_with_context(
                json!({ "action": "list_tasks" }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect("list_tasks");
        assert!(digest.contains("1/1 done"), "{digest}");
        assert!(
            !digest.contains("T1 ["),
            "a terminal task is a count, not a line: {digest}"
        );

        let detail = SwarmBoardPlugin
            .execute_with_context(
                json!({ "action": "list_tasks", "task_id": "T1" }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect("list_tasks detail");
        assert!(detail.contains("deliverable:") && detail.contains("contract:"), "{detail}");
        assert!(detail.contains("notes: the parser test passes"), "{detail}");
        assert!(detail.contains("owner: sub_worker_a"), "{detail}");
        assert!(detail.contains("verified by: sub_verifier"), "{detail}");
    }

    /// `complete_job` and the task board share ids: a job may not be marked done
    /// while the task of the same id has an unchecked contract, and the refusal
    /// leaves the job open too.
    #[tokio::test]
    async fn complete_job_cannot_close_a_task_without_a_checked_contract() {
        let board = SwarmBoard::new();
        board
            .register_subagent("sub_verifier", "verifier", "check the release", None)
            .await;
        let ctx = tool_ctx(Some(board.clone()));

        SwarmBoardPlugin
            .execute_with_context(
                json!({ "action": "create_job", "job_tag": "release", "title": "Release" }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect("create_job");
        SwarmBoardPlugin
            .execute_with_context(
                json!({
                    "action": "create_task",
                    "task_id": "release",
                    "title": "Release v2",
                    "deliverable": "v2 is shipped",
                    "contract": "cargo test passes",
                    "owned_files": ["src/release.rs"]
                }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect("create_task");
        SwarmBoardPlugin
            .execute_with_context(
                json!({ "action": "claim_task", "task_id": "release" }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect("claim_task");

        let err = SwarmBoardPlugin
            .execute_with_context(
                json!({ "action": "complete_job", "job_tag": "release" }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect_err("no result, no done");
        assert!(err.contains("result"), "{err}");
        assert_eq!(
            board.get_job("release").await.unwrap().status,
            "open",
            "the job must stay open when the task contract is not checked"
        );

        let result = json!({
            "status": "done",
            "files_changed": ["src/release.rs"],
            "tests_run": ["cargo test"],
            "blockers": [],
            "acceptance_notes": "the suite is green"
        });
        let err = SwarmBoardPlugin
            .execute_with_context(
                json!({ "action": "complete_job", "job_tag": "release", "result": result.clone() }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect_err("a result without a verifier is not checked");
        assert!(err.contains("verified_by"), "{err}");

        let out = SwarmBoardPlugin
            .execute_with_context(
                json!({
                    "action": "complete_job",
                    "job_tag": "release",
                    "result": result,
                    "verified_by": "sub_verifier"
                }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect("a checked task closes its job");
        assert!(out.contains("marked done"), "{out}");
        assert_eq!(board.get_task("release").await.unwrap().status, "done");
        assert_eq!(board.get_job("release").await.unwrap().status, "done");
    }

    /// `files` on a spawn used to be advisory: a worker could start over files
    /// an active task already owns. The spawn is now refused, naming the task.
    #[tokio::test]
    async fn invoke_subagent_refuses_files_owned_by_an_active_task() {
        let board = SwarmBoard::new();
        let ctx = tool_ctx(Some(board.clone()));
        SwarmBoardPlugin
            .execute_with_context(
                json!({
                    "action": "create_task",
                    "task_id": "T1",
                    "title": "Parser",
                    "deliverable": "the parser is fixed",
                    "contract": "parser tests pass",
                    "owned_files": ["src/parser.rs"]
                }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect("create_task");
        SwarmBoardPlugin
            .execute_with_context(
                json!({ "action": "claim_task", "task_id": "T1" }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect("claim_task");

        let err = InvokeSubagentPlugin
            .execute_with_context(
                json!({
                    "role": "worker",
                    "prompt": "edit the parser",
                    "files": ["src/parser.rs"],
                    "wait": true
                }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect_err("an active task's files are not advisory");
        assert!(err.contains("T1"), "{err}");
        assert!(err.contains("src/parser.rs"), "{err}");

        // Read-only scouts do not take ownership, so they may still look.
        assert!(!spawn_takes_ownership(true, &["src/parser.rs".to_string()]));
        assert!(spawn_takes_ownership(false, &["src/parser.rs".to_string()]));
        assert!(!spawn_takes_ownership(false, &[]));
    }

    /// F5: the delete action is the orchestrator's, and only for terminal
    /// tasks - history, not live work.
    #[tokio::test]
    async fn delete_task_reclaims_terminal_history_through_the_tool() {
        let board = SwarmBoard::new();
        board
            .register_subagent("sub_verifier", "verifier", "check", None)
            .await;
        let mut ctx = tool_ctx(Some(board.clone()));
        SwarmBoardPlugin
            .execute_with_context(
                json!({
                    "action": "create_task",
                    "task_id": "T1",
                    "title": "Work",
                    "deliverable": "done",
                    "contract": "checked",
                    "owned_files": ["src/a.rs"]
                }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect("create_task");
        SwarmBoardPlugin
            .execute_with_context(
                json!({
                    "action": "update_task",
                    "task_id": "T1",
                    "status": "done",
                    "result_status": "done",
                    "files_changed": ["src/a.rs"],
                    "tests_run": ["cargo test --lib"],
                    "acceptance_notes": "the suite passes",
                    "verified_by": "sub_verifier"
                }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect("update_task to done");

        // A worker cannot delete, even a terminal task.
        ctx.depth = 1;
        let err = SwarmBoardPlugin
            .execute_with_context(
                json!({ "action": "delete_task", "task_id": "T1" }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect_err("workers do not delete tasks");
        assert!(err.contains("orchestrator"), "{err}");

        ctx.depth = 0;
        let out = SwarmBoardPlugin
            .execute_with_context(
                json!({ "action": "delete_task", "task_id": "T1" }),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect("the orchestrator deletes a terminal task");
        assert!(out.contains("Deleted task 'T1'"), "{out}");
        assert!(board.get_task("T1").await.is_none());
    }

    /// F8: an absolute claim is folded into the workspace-relative spelling,
    /// so it meets the relative one at the same file.
    #[tokio::test]
    async fn create_task_folds_absolute_claims_into_the_workspace_spelling() {
        let board = SwarmBoard::new();
        let ctx = tool_ctx(Some(board.clone()));
        let sandbox = std::env::temp_dir().join(format!("harness_claims_{}", std::process::id()));
        let absolute = sandbox.join("src").join("a.rs");

        SwarmBoardPlugin
            .execute_with_context(
                json!({
                    "action": "create_task",
                    "task_id": "T1",
                    "title": "Absolute",
                    "deliverable": "d",
                    "contract": "c",
                    "owned_files": [absolute.to_string_lossy()]
                }),
                &sandbox,
                Some(&ctx),
            )
            .await
            .expect("create_task");

        let task = board.get_task("T1").await.unwrap();
        assert_eq!(task.owned_files, vec!["src/a.rs".to_string()]);
        // A second task with the relative spelling is the same claim.
        let err = SwarmBoardPlugin
            .execute_with_context(
                json!({
                    "action": "create_task",
                    "task_id": "T2",
                    "title": "Relative",
                    "deliverable": "d",
                    "contract": "c",
                    "owned_files": ["src/a.rs"]
                }),
                &sandbox,
                Some(&ctx),
            )
            .await
            .expect_err("same claim, different spelling");
        assert!(err.contains("T1") && err.contains("T2"), "{err}");
    }

    fn scratch_sandbox(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "harness_scratch_{}_{}",
            tag,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ctx_with_events(
        swarm: Option<SwarmBoard>,
    ) -> (SessionToolContext, mpsc::Receiver<HarnessEvent>) {
        let (tx, rx) = mpsc::channel(16);
        let mut ctx = tool_ctx(swarm);
        ctx.event_tx = Some(tx);
        (ctx, rx)
    }

    /// Subagent output is for the main agent, not the user: it lands in the
    /// worker's scratch dir with no board record and no ArtifactCreated card.
    #[tokio::test]
    async fn subagent_output_lands_in_scratch_without_any_event() {
        let sandbox = scratch_sandbox("output");
        let board = SwarmBoard::new();
        let (mut ctx, mut rx) = ctx_with_events(Some(board.clone()));
        ctx.session_id = "ses_Main-1".to_string();

        let rel = record_subagent_output_artifact(
            &ctx,
            &sandbox,
            "sub_Worker-9",
            "researcher",
            "the full findings body",
        )
        .await
        .expect("the scratch output is recorded");

        assert_eq!(rel, ".harness/scratch/ses_main_1/sub_worker_9/output.md");
        let body = std::fs::read_to_string(
            sandbox
                .join(".harness/scratch/ses_main_1/sub_worker_9/output.md"),
        )
        .expect("the output file exists at the scratch path");
        assert!(body.contains("# Subagent Output: sub_Worker-9 (researcher)"), "{body}");
        assert!(body.contains("the full findings body"), "{body}");
        assert!(
            matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)),
            "no event may reach the parent for scratch output"
        );
        assert!(
            board.list_artifacts().await.is_empty(),
            "no inspector record for scratch output"
        );
        assert!(
            !sandbox.join(".harness_artifacts").exists(),
            "the public artifacts dir is not created for scratch output"
        );

        let _ = std::fs::remove_dir_all(&sandbox);
    }

    /// Hostile session/agent ids collapse to slugs INSIDE the scratch dir -
    /// a `../` id must never climb out of it.
    #[tokio::test]
    async fn subagent_output_sanitizes_hostile_ids_inside_the_scratch_dir() {
        let sandbox = scratch_sandbox("hostile");
        let (mut ctx, _rx) = ctx_with_events(None);
        ctx.session_id = "../../etc/evil".to_string();

        let rel = record_subagent_output_artifact(
            &ctx,
            &sandbox,
            "..\\..\\escape",
            "worker",
            "body",
        )
        .await
        .expect("hostile ids still record, sanitized");

        assert_eq!(rel, ".harness/scratch/etcevil/escape/output.md", "{rel}");
        assert!(!rel.contains(".."), "no traversal survives in {rel}");
        let full = sandbox.join(&rel);
        assert!(
            full.starts_with(sandbox.join(".harness").join("scratch")),
            "the file stays inside the scratch dir: {}",
            full.display()
        );
        assert!(full.exists(), "the sanitized file exists");

        let _ = std::fs::remove_dir_all(&sandbox);
    }

    /// A worker's create_artifact (depth > 0) is scratch-silent: same dir as
    /// its output record, no event, no board record, no /api/artifacts/ url.
    #[tokio::test]
    async fn worker_create_artifact_writes_scratch_silently_without_a_url() {
        let sandbox = scratch_sandbox("worker-artifact");
        let board = SwarmBoard::new();
        let (mut ctx, mut rx) = ctx_with_events(Some(board.clone()));
        ctx.session_id = "ses_WaveX".to_string();
        ctx.agent_id = "sub_Worker-2".to_string();
        ctx.depth = 1;

        let out = CreateArtifactPlugin
            .execute_with_context(
                json!({ "title": "Findings", "content": "# hi", "filename": "notes.md" }),
                &sandbox,
                Some(&ctx),
            )
            .await
            .expect("a worker artifact is written");

        let rel = ".harness/scratch/ses_wavex/sub_worker_2/notes.md";
        assert!(out.contains(rel), "the result carries the scratch path: {out}");
        assert!(!out.contains("/api/artifacts/"), "no public url for scratch: {out}");
        assert!(
            !out.contains(".harness_artifacts/"),
            "no public path for scratch: {out}"
        );
        assert_eq!(
            std::fs::read_to_string(sandbox.join(rel)).unwrap(),
            "# hi"
        );
        assert!(
            matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)),
            "no ArtifactCreated card for a worker artifact"
        );
        assert!(board.list_artifacts().await.is_empty(), "no inspector record");
        assert!(!sandbox.join(".harness_artifacts").exists());

        let _ = std::fs::remove_dir_all(&sandbox);
    }

    /// Depth 0 is unchanged: the main agent's create_artifact still lands in
    /// the public dir, carries the /api/artifacts/ url, and emits the card.
    #[tokio::test]
    async fn main_agent_create_artifact_still_publishes_publicly() {
        let sandbox = scratch_sandbox("main-artifact");
        let (ctx, mut rx) = ctx_with_events(None);
        assert_eq!(ctx.depth, 0);

        let out = CreateArtifactPlugin
            .execute_with_context(
                json!({ "title": "Plan", "content": "the plan", "filename": "check.md" }),
                &sandbox,
                Some(&ctx),
            )
            .await
            .expect("a main-agent artifact is written");

        assert!(out.contains(".harness_artifacts/check.md"), "{out}");
        assert!(out.contains("/api/artifacts/check.md"), "{out}");
        assert!(sandbox.join(".harness_artifacts/check.md").exists());
        match tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv()).await {
            Ok(Some(HarnessEvent::ArtifactCreated { path, .. })) => {
                assert_eq!(path, ".harness_artifacts/check.md");
            }
            other => panic!("the main-agent artifact must emit its card, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&sandbox);
    }

    /// The forwarder collects scratch paths from the child's create_artifact
    /// finishes (failed and public results ignored, duplicates collapsed) and
    /// the completion text handed to the main agent carries them, capped.
    #[tokio::test]
    async fn forwarder_collects_scratch_paths_and_appends_them_to_the_result() {
        let sandbox = scratch_sandbox("forwarder");
        let (mut ctx, _rx) = ctx_with_events(None);
        ctx.session_id = "ses_Fwd".to_string();
        ctx.agent_id = "sub_Fwd-1".to_string();
        ctx.depth = 1;

        // A real worker finish, exactly as the child loop would report it.
        let worker_out = CreateArtifactPlugin
            .execute_with_context(
                json!({ "title": "Data", "content": "rows", "filename": "data.md" }),
                &sandbox,
                Some(&ctx),
            )
            .await
            .expect("worker artifact");
        let public_out = "Artifact created:\n{\n  \"path\": \".harness_artifacts/x.md\",\n  \"url\": \"/api/artifacts/x.md\"\n}";

        let mut paths: Vec<String> = Vec::new();
        collect_scratch_artifact(&mut paths, "create_artifact", true, &worker_out);
        collect_scratch_artifact(&mut paths, "create_artifact", true, &worker_out);
        collect_scratch_artifact(&mut paths, "create_artifact", false, &worker_out);
        collect_scratch_artifact(&mut paths, "create_artifact", true, public_out);
        collect_scratch_artifact(&mut paths, "write_file", true, &worker_out);
        assert_eq!(
            paths,
            vec![".harness/scratch/ses_fwd/sub_fwd_1/data.md".to_string()],
            "only the successful scratch finish is collected, once"
        );

        let result = append_scratch_artifacts("worker finished", &paths);
        assert!(
            result.contains("Artifacts: .harness/scratch/ses_fwd/sub_fwd_1/data.md"),
            "the main agent learns the path: {result}"
        );

        // The digest budgets for both suffixes, so neither is compacted away.
        let digest = format_completion_digest(
            &"summary text ".repeat(40),
            Some(".harness/scratch/ses_fwd/sub_fwd_1/output.md"),
            &paths,
        );
        assert!(digest.contains("[full: .harness/scratch/ses_fwd/sub_fwd_1/output.md]"), "{digest}");
        assert!(digest.contains("Artifacts:"), "{digest}");
        assert!(digest.chars().count() <= MAX_SWARM_DIGEST_CHARS, "{digest}");

        // The list is capped with an honest remainder.
        let many: Vec<String> = (0..7)
            .map(|i| format!(".harness/scratch/s/a/f{}.md", i))
            .collect();
        let note = format_scratch_artifacts(&many);
        assert!(note.contains("f4.md") && !note.contains("f5.md"), "{note}");
        assert!(note.contains("(+2 more)"), "{note}");

        let _ = std::fs::remove_dir_all(&sandbox);
    }

    /// The `[full: <path>]` pointer is only honest if the main agent can read
    /// it back: read_file reaches the scratch output with no special allowance.
    #[tokio::test]
    async fn read_file_can_read_a_subagent_scratch_output() {
        use crate::plugins::file_ops::ReadFilePlugin;

        let sandbox = scratch_sandbox("scratch-read");
        let (ctx, _rx) = ctx_with_events(None);
        let rel = record_subagent_output_artifact(
            &ctx,
            &sandbox,
            "sub_Reader-1",
            "researcher",
            "readable scratch body",
        )
        .await
        .expect("the scratch output is recorded");

        let out = ReadFilePlugin
            .execute(json!({ "path": rel }), &sandbox)
            .await
            .expect("read_file reads the scratch path");
        assert!(out.contains("readable scratch body"), "{out}");

        let _ = std::fs::remove_dir_all(&sandbox);
    }

    fn event_log_spec(prompt: &str) -> SubagentSpec {
        SubagentSpec {
            role: "worker".into(),
            prompt: prompt.into(),
            task_digest: prompt.into(),
            read_only: false,
            model: None,
            provider_id: None,
            thinking_effort: None,
            server_id: None,
            job_tag: None,
            specialist: None,
            files: Vec::new(),
        }
    }

    /// A fake child run (mock model) leaves its whole event log behind:
    /// the synthesized task first, then the real thought/tool/message
    /// events with args and output intact - the material the old digest
    /// threw away. The run also retires the worker, so this reads the
    /// retired record's log, not a live handle.
    #[tokio::test]
    async fn the_forwarder_records_the_childs_full_event_log_for_a_fake_run() {
        let sandbox = scratch_sandbox("eventlog");
        let board = SwarmBoard::new();
        let (tx, mut rx) = mpsc::channel(256);
        let mut ctx = tool_ctx(Some(board.clone()));
        ctx.event_tx = Some(tx);
        ctx.config.mock_mode = true;

        let outcome = run_subagent_task(
            ctx,
            sandbox.clone(),
            event_log_spec("summarize this repo"),
            true,
            None,
        )
        .await;
        assert!(outcome.success, "the fake run itself must succeed");

        // Forwarding kept working alongside recording.
        let mut forwarded = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            forwarded.push(evt);
        }
        assert!(
            forwarded.iter().any(|e| matches!(
                e,
                HarnessEvent::SubagentCompleted { .. }
            )),
            "no completion reached the parent stream"
        );

        let (events, truncated) = board.subagent_events(&outcome.subagent_id).await;
        assert!(!truncated, "a short fake run must not truncate: {events:?}");
        match &events[0] {
            HarnessEvent::UserMessage { content, .. } => {
                assert_eq!(content, "summarize this repo", "the task opens the log")
            }
            other => panic!("expected the synthesized task first, got {other:?}"),
        }
        assert!(
            events
                .iter()
                .any(|e| matches!(e, HarnessEvent::ThoughtDelta { .. })),
            "thoughts are recorded: {events:?}"
        );
        let started = events.iter().find_map(|e| match e {
            HarnessEvent::ToolCallStarted { tool, args, .. } => Some((tool, args)),
            _ => None,
        });
        let (tool, args) = started.expect("the tool call start is recorded");
        assert!(
            args.to_string().contains("echo mock"),
            "the {tool} call keeps its full args: {args}"
        );
        let finished = events.iter().find_map(|e| match e {
            HarnessEvent::ToolCallFinished { output, .. } => Some(output),
            _ => None,
        });
        let output = finished.expect("the tool call finish is recorded");
        assert!(
            !output.trim().is_empty(),
            "the {tool} call keeps its output, not just its duration"
        );

        let _ = std::fs::remove_dir_all(&sandbox);
    }

    /// A log already at its cap drops its oldest events and keeps going:
    /// the run completes and the completion still reaches the parent.
    /// Recording is a passenger on the forward path, never its driver.
    #[tokio::test]
    async fn a_full_event_log_never_breaks_forwarding() {
        let sandbox = scratch_sandbox("eventlog-full");
        let board = SwarmBoard::new();
        let handle = board.register_subagent("sub_full", "worker", "t", None).await;
        // The cap mirrors server_runs: 500 events.
        for i in 0..500 {
            board
                .record_subagent_event(
                    "sub_full",
                    HarnessEvent::ThoughtDelta {
                        delta: format!("prefill{i}"),
                    },
                )
                .await;
        }
        let cancel = handle.cancel_notify.clone();

        let (tx, mut rx) = mpsc::channel(256);
        let mut ctx = tool_ctx(Some(board.clone()));
        ctx.event_tx = Some(tx);
        ctx.config.mock_mode = true;

        let outcome = run_subagent_task(
            ctx,
            sandbox.clone(),
            event_log_spec("still finishes"),
            true,
            Some(("sub_full".into(), cancel)),
        )
        .await;
        assert!(outcome.success, "a saturated log must not fail the run");

        let mut forwarded = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            forwarded.push(evt);
        }
        assert!(
            forwarded.iter().any(|e| matches!(
                e,
                HarnessEvent::SubagentCompleted {
                    subagent_id,
                    ..
                } if subagent_id == "sub_full"
            )),
            "the completion still forwarded: {forwarded:?}"
        );

        let (events, truncated) = board.subagent_events("sub_full").await;
        assert!(truncated, "overflow is reported, not silent");
        assert_eq!(events.len(), 500, "the log stays at its cap");

        let _ = std::fs::remove_dir_all(&sandbox);
    }
}
