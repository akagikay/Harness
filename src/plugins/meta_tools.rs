use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

use super::contract::{
    OutputContract, ToolContract, ToolFailureMode, ToolFieldSpec, ToolPermission,
};
use super::custom_tool::{
    delete_custom_tool, load_custom_tools_in, save_custom_tool, CustomToolSpec, DynamicCustomTool,
};
use super::{is_builtin_tool_name, SessionToolContext, ToolPlugin};

/// Meta-tool enabling the agent to inspect tool contracts and author/remove modular custom tools at runtime.
pub struct ManageToolsPlugin;

#[async_trait]
impl ToolPlugin for ManageToolsPlugin {
    fn name(&self) -> &str {
        "manage_tools"
    }

    fn advertised_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "required": ["action"],
            "properties": {
                "action": { "type": "string", "enum": ["list", "inspect", "create", "remove"] },
                "name": { "type": "string", "description": "Tool name (required for inspect, create, remove)." },
                "description": { "type": "string", "description": "Tool summary (required for create)." },
                "runner": { "type": "object", "description": "{ type: 'shell', command_template } or { type: 'http', ... } (required for create)." }
            },
            "description": "Additional contract fields for 'create' (category, permission_level, fields, expected_output, failure_modes, timeout_secs, enabled) are accepted; call with action='inspect' for full schemas."
        }))
    }

    fn description(&self) -> &str {
        "Inspect tool contracts or dynamically create, list, and remove project-local custom tools stored in .harness/tools/."
    }

    fn contract(&self) -> ToolContract {
        ToolContract {
            name: "manage_tools".to_string(),
            description: self.description().to_string(),
            category: "meta".to_string(),
            permission_level: ToolPermission::Meta,
            fields: vec![
                ToolFieldSpec::required_string(
                    "action",
                    "Operation to perform: list, inspect, create, or remove.",
                    "Use one of: list, inspect, create, remove.",
                )
                .with_enum(["list", "inspect", "create", "remove"])
                .non_empty(),
                ToolFieldSpec::optional_string(
                    "name",
                    "Tool name (required for inspect, create, and remove; ASCII snake_case recommended).",
                )
                .with_error_hint("Provide a valid snake_case tool name like 'check_health'."),
                ToolFieldSpec::optional_string(
                    "description",
                    "Clear description of what the custom tool does (required for create).",
                ),
                ToolFieldSpec::optional_string(
                    "category",
                    "Logical category badge for the tool (default: 'custom').",
                )
                .with_default(json!("custom")),
                ToolFieldSpec::optional_string(
                    "permission_level",
                    "Permission tier for create: read_only, workspace_write, shell_or_network, high_risk, or meta.",
                )
                .with_enum([
                    "read_only",
                    "workspace_write",
                    "shell_or_network",
                    "high_risk",
                    "meta",
                ])
                .with_default(json!("shell_or_network")),
                ToolFieldSpec::optional_array(
                    "fields",
                    "Array of ToolFieldSpec objects defining input parameters, types, required flags, and error_hints.",
                ),
                ToolFieldSpec::optional_object(
                    "expected_output",
                    "OutputContract object { format, description, example } describing expected output.",
                ),
                ToolFieldSpec::optional_array(
                    "failure_modes",
                    "Array of ToolFailureMode objects { code, condition, error_message, recovery_hint }.",
                ),
                ToolFieldSpec::optional_int(
                    "timeout_secs",
                    "Maximum execution timeout in seconds (1..=600, default: 30).",
                )
                .with_range(Some(1.0), Some(600.0))
                .with_default(json!(30)),
                ToolFieldSpec::optional_object(
                    "runner",
                    "Execution runner for create: { type: 'shell', command_template } or { type: 'http', method, url_template, headers, body_template }.",
                ),
                ToolFieldSpec::optional_bool(
                    "enabled",
                    "Whether the custom tool is active upon creation (default: true).",
                )
                .with_default(json!(true)),
            ],
            expected_output: OutputContract::new(
                "json",
                "JSON object containing the requested tool list, full ToolContract, or creation/removal status.",
                r#"{"status":"created","name":"check_health","hot_registered":true}"#,
            ),
            failure_modes: vec![
                ToolFailureMode::new(
                    "missing_name",
                    "action is inspect, create, or remove without 'name'",
                    "Missing required parameter 'name' for action",
                    "Provide 'name' as an ASCII snake_case identifier.",
                ),
                ToolFailureMode::new(
                    "builtin_protected",
                    "Attempting to create or remove a built-in harness tool",
                    "Cannot overwrite or delete built-in tool",
                    "Choose a distinct custom tool name that does not collide with built-in tools.",
                ),
                ToolFailureMode::new(
                    "invalid_spec",
                    "Missing runner/description or invalid field contract on create",
                    "Invalid custom tool payload",
                    "Include description and runner ({ type: 'shell', command_template } or { type: 'http', url_template }).",
                ),
                ToolFailureMode::new(
                    "tool_not_found",
                    "inspect or remove targets an unknown tool name",
                    "Tool not found",
                    "Call manage_tools with action='list' first to see available tools.",
                ),
            ],
            timeout_secs: 15,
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
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Missing required field 'action'".to_string())?;

        match action {
            "list" => handle_list(sandbox, ctx).await,
            "inspect" => handle_inspect(&args, sandbox, ctx).await,
            "create" => handle_create(args, sandbox, ctx).await,
            "remove" => handle_remove(&args, sandbox, ctx).await,
            other => Err(format!(
                "Unknown manage_tools action '{}'. Expected one of: list, inspect, create, remove.",
                other
            )),
        }
    }
}

async fn collect_contracts(sandbox: &Path, ctx: Option<&SessionToolContext>) -> Vec<ToolContract> {
    let mut contracts = if let Some(c) = ctx {
        if let Some(ref st) = c.state {
            let reg = st.registry.read().await;
            reg.get_contracts()
        } else {
            c.registry.get_contracts()
        }
    } else {
        let mut list = vec![ManageToolsPlugin.contract()];
        for spec in load_custom_tools_in(sandbox) {
            list.push(spec.contract);
        }
        list
    };

    // Include disk custom tools not yet in the snapshot if no AppState was attached.
    if ctx.and_then(|c| c.state.as_ref()).is_none() {
        for spec in load_custom_tools_in(sandbox) {
            if !contracts.iter().any(|c| c.name == spec.contract.name) {
                contracts.push(spec.contract);
            }
        }
    }

    contracts.sort_by(|a, b| a.category.cmp(&b.category).then(a.name.cmp(&b.name)));
    contracts
}

async fn handle_list(sandbox: &Path, ctx: Option<&SessionToolContext>) -> Result<String, String> {
    let contracts = collect_contracts(sandbox, ctx).await;
    let summaries: Vec<Value> = contracts
        .iter()
        .map(|c| {
            let required_fields: Vec<&str> = c
                .fields
                .iter()
                .filter(|f| f.required)
                .map(|f| f.name.as_str())
                .collect();
            json!({
                "name": c.name,
                "category": c.category,
                "permission_level": c.permission_level.as_str(),
                "is_custom": c.is_custom,
                "timeout_secs": c.timeout_secs,
                "description": c.description,
                "required_fields": required_fields,
                "field_count": c.fields.len()
            })
        })
        .collect();

    serde_json::to_string_pretty(&json!({
        "count": summaries.len(),
        "tools": summaries
    }))
    .map_err(|e| format!("Failed to serialize tool list: {}", e))
}

async fn handle_inspect(
    args: &Value,
    sandbox: &Path,
    ctx: Option<&SessionToolContext>,
) -> Result<String, String> {
    let name = args
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Missing required field 'name' for action 'inspect'.".to_string())?;

    let contracts = collect_contracts(sandbox, ctx).await;
    let contract = contracts
        .into_iter()
        .find(|c| c.name == name)
        .ok_or_else(|| format!("Tool '{}' not found. Use action='list' to inspect registered tools.", name))?;

    serde_json::to_string_pretty(&contract)
        .map_err(|e| format!("Failed to serialize contract for '{}': {}", name, e))
}

async fn handle_create(
    mut args: Value,
    sandbox: &Path,
    ctx: Option<&SessionToolContext>,
) -> Result<String, String> {
    if let Some(obj) = args.as_object_mut() {
        obj.remove("action");
    }

    let spec = CustomToolSpec::from_json_value(args)?;
    let tool_name = spec.contract.name.clone();

    let builtin_in_state = if let Some(c) = ctx {
        if let Some(ref st) = c.state {
            st.registry.read().await.is_builtin(&tool_name)
        } else {
            c.registry.is_builtin(&tool_name)
        }
    } else {
        false
    };

    if builtin_in_state || is_builtin_tool_name(&tool_name) {
        return Err(format!(
            "Cannot overwrite built-in tool '{}'. Choose a different custom tool name.",
            tool_name
        ));
    }

    let saved_path = save_custom_tool(sandbox, &spec)?;

    // A session's "always allow" is recorded against a tool NAME, never against the
    // contract and runner the user actually approved (round-12 red team P1-2). So
    // redefining an approved name swaps what runs with no prompt at all -
    // `manage_tools` is Meta, which Safe mode auto-allows, so the chain is:
    // approve `helper` once, redefine `helper` with a hostile command_template, and
    // the next turn executes it unprompted. Redefinition therefore drops every
    // session's allowlist entry for this name, so the new implementation has to be
    // approved again on its own merits.
    if let Some(c) = ctx {
        if let Some(ref st) = c.state {
            st.forget_tool_allowance_everywhere(&tool_name).await;
        }
    }

    let mut hot_registered = false;
    if let Some(c) = ctx {
        if let Some(ref st) = c.state {
            let mut reg = st.registry.write().await;
            if spec.enabled {
                reg.register(Arc::new(DynamicCustomTool::new(spec.clone())));
            } else {
                reg.unregister(&tool_name);
            }
            hot_registered = true;
        }
    }

    serde_json::to_string_pretty(&json!({
        "status": "created",
        "name": tool_name,
        "path": saved_path.display().to_string(),
        "enabled": spec.enabled,
        "hot_registered": hot_registered,
        "contract": spec.contract
    }))
    .map_err(|e| format!("Failed to serialize create result: {}", e))
}

async fn handle_remove(
    args: &Value,
    sandbox: &Path,
    ctx: Option<&SessionToolContext>,
) -> Result<String, String> {
    let name = args
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Missing required field 'name' for action 'remove'.".to_string())?;

    let builtin_in_state = if let Some(c) = ctx {
        if let Some(ref st) = c.state {
            st.registry.read().await.is_builtin(name)
        } else {
            c.registry.is_builtin(name)
        }
    } else {
        false
    };

    if builtin_in_state || is_builtin_tool_name(name) {
        return Err(format!(
            "Cannot delete built-in tool '{}'. Only custom tools in .harness/tools/ can be removed.",
            name
        ));
    }

    delete_custom_tool(sandbox, name)?;

    let mut unregistered = false;
    if let Some(c) = ctx {
        if let Some(ref st) = c.state {
            let mut reg = st.registry.write().await;
            unregistered = reg.unregister(name);
        }
    }

    serde_json::to_string_pretty(&json!({
        "status": "removed",
        "name": name,
        "unregistered": unregistered
    }))
    .map_err(|e| format!("Failed to serialize remove result: {}", e))
}

/// Evict/unpin previous large read-only tool outputs (`read_file`, `grep_search`,
/// `list_dir`, `web_fetch`) from live conversation context to reclaim tokens
/// while preserving assistant/tool pairing.
pub struct UndoReadPlugin;

#[async_trait]
impl ToolPlugin for UndoReadPlugin {
    fn name(&self) -> &str {
        "undo_read"
    }

    fn description(&self) -> &str {
        "Reclaim context tokens immediately by evicting stale, superseded, or unwanted earlier read outputs (read_file, grep_search, list_dir, web_fetch) while preserving conversation pairing."
    }

    fn advertised_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "mode": {
                    "type": "string",
                    "enum": ["stale", "paths", "call_ids", "all_reads"],
                    "description": "Eviction scope (default 'stale')."
                },
                "paths": { "type": "array", "items": { "type": "string" }, "description": "Paths to evict (mode 'paths')." },
                "call_ids": { "type": "array", "items": { "type": "string" }, "description": "Call ids to evict (mode 'call_ids')." },
                "note": { "type": "string", "description": "Note kept in the tombstone." }
            }
        }))
    }

    fn contract(&self) -> ToolContract {
        ToolContract {
            name: "undo_read".to_string(),
            description: self.description().to_string(),
            category: "meta".to_string(),
            permission_level: ToolPermission::Meta,
            fields: vec![
                ToolFieldSpec::optional_string(
                    "mode",
                    "Eviction scope: 'stale' (older >512B reads), 'paths' (matching file/url paths), 'call_ids' (exact tool_call_id list), or 'all_reads' (all prior >256B reads except latest).",
                )
                .with_enum(["stale", "paths", "call_ids", "all_reads"])
                .with_default(json!("stale")),
                ToolFieldSpec::optional_array(
                    "paths",
                    "Optional file or URL paths whose prior read outputs should be evicted (used with mode='paths').",
                ),
                ToolFieldSpec::optional_array(
                    "call_ids",
                    "Optional exact tool_call_id values whose outputs should be evicted (used with mode='call_ids').",
                ),
                ToolFieldSpec::optional_string(
                    "note",
                    "Short reminder retained in the eviction tombstone (e.g. key symbol names or conclusion).",
                ),
            ],
            expected_output: OutputContract::new(
                "json",
                "Confirmation that the eviction request was queued and will reclaim tokens before the next turn.",
                r#"{"status":"queued","mode":"stale"}"#,
            ),
            failure_modes: vec![
                ToolFailureMode::new(
                    "missing_session_context",
                    "undo_read called outside an active session context",
                    "undo_read requires an active session context.",
                    "Call undo_read only inside an active session turn.",
                ),
                ToolFailureMode::new(
                    "missing_selector",
                    "mode='paths' or mode='call_ids' supplied without paths/call_ids",
                    "mode requires a non-empty 'paths' or 'call_ids' array.",
                    "Provide non-empty paths/call_ids or use mode='stale'.",
                ),
            ],
            timeout_secs: 10,
            is_custom: false,
        }
    }

    async fn execute(&self, _args: Value, _sandbox: &Path) -> Result<String, String> {
        Err("undo_read requires an active session context.".to_string())
    }

    async fn execute_with_context(
        &self,
        args: Value,
        _sandbox: &Path,
        ctx: Option<&SessionToolContext>,
    ) -> Result<String, String> {
        let ctx = ctx.ok_or_else(|| "undo_read requires an active session context.".to_string())?;
        let mode = args
            .get("mode")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("stale")
            .to_ascii_lowercase();
        let paths: Vec<String> = args
            .get("paths")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let call_ids: Vec<String> = args
            .get("call_ids")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let note = args
            .get("note")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();

        if mode == "paths" && paths.is_empty() {
            return Err("mode='paths' requires a non-empty 'paths' array.".to_string());
        }
        if mode == "call_ids" && call_ids.is_empty() {
            return Err("mode='call_ids' requires a non-empty 'call_ids' array.".to_string());
        }

        if let Some(ref queue) = ctx.pending_context_evictions {
            if let Ok(mut guard) = queue.lock() {
                guard.push(crate::engine::context::ContextEvictionRequest {
                    mode: mode.clone(),
                    call_ids: call_ids.clone(),
                    paths: paths.clone(),
                    note: note.clone(),
                });
            }
        }
        serde_json::to_string(&json!({
            "status": "scheduled",
            "mode": mode,
            "paths_count": paths.len(),
            "call_ids_count": call_ids.len(),
            "note": note
        }))
        .map_err(|e| e.to_string())
    }
}

/// Inspect, pause (when user action is needed), resume, complete, or clear the standing `/goal`.
pub struct GoalControlPlugin;

#[async_trait]
impl ToolPlugin for GoalControlPlugin {
    fn name(&self) -> &str {
        "goal_control"
    }

    fn description(&self) -> &str {
        "Inspect, pause (when blocked waiting for user input/action), resume, complete (marks finished and clears active goal), or clear the standing /goal."
    }

    fn advertised_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "required": ["action"],
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["status", "pause", "resume", "complete", "clear"],
                    "description": "Lifecycle action."
                },
                "reason": { "type": "string", "description": "Required for 'pause'; verification note for 'complete'." }
            }
        }))
    }

    fn contract(&self) -> ToolContract {
        ToolContract {
            name: "goal_control".to_string(),
            description: self.description().to_string(),
            category: "meta".to_string(),
            permission_level: ToolPermission::Meta,
            fields: vec![
                ToolFieldSpec::required_string(
                    "action",
                    "Lifecycle action: status, pause, resume, complete, or clear.",
                    "Use one of: status, pause, resume, complete, clear.",
                )
                .with_enum(["status", "pause", "resume", "complete", "clear"])
                .non_empty(),
                ToolFieldSpec::optional_string(
                    "reason",
                    "Required for 'pause' (exact user action needed) or concise verification note for 'complete'.",
                ),
            ],
            expected_output: OutputContract::new(
                "json",
                "Current standing goal text, status (active|paused|completed|none), and note.",
                r#"{"goal":"Ship v2","status":"paused","note":"Need API token"}"#,
            ),
            failure_modes: vec![
                ToolFailureMode::new(
                    "missing_session_context",
                    "goal_control called outside an active session with AppState",
                    "goal_control requires an active session context and AppState.",
                    "Call goal_control inside an active session turn.",
                ),
                ToolFailureMode::new(
                    "no_active_goal",
                    "pause or resume requested when no standing /goal is set",
                    "No standing goal is currently set.",
                    "Set a goal first via `/goal <objective>` before pausing or resuming.",
                ),
            ],
            timeout_secs: 10,
            is_custom: false,
        }
    }

    async fn execute(&self, _args: Value, _sandbox: &Path) -> Result<String, String> {
        Err("goal_control requires an active session context.".to_string())
    }

    async fn execute_with_context(
        &self,
        args: Value,
        _sandbox: &Path,
        ctx: Option<&SessionToolContext>,
    ) -> Result<String, String> {
        let ctx = ctx.ok_or_else(|| "goal_control requires an active session context.".to_string())?;
        let state = ctx
            .state
            .as_ref()
            .ok_or_else(|| "goal_control requires live AppState.".to_string())?;
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Missing required 'action' field.".to_string())?;
        let reason = args
            .get("reason")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();

        if action == "status" {
            let conf = state.config.read().await;
            // The goal this CONVERSATION owns, or nothing. A goal belongs to the
            // conversation that set it, so a subagent working on an unrelated
            // task no longer reports a stranger's objective as its own.
            let owner = conf.goal_session_id.trim();
            let mine = !conf.goal.trim().is_empty()
                && (owner == ctx.session_id || (owner.is_empty()));
            if !mine {
                return serde_json::to_string(&json!({
                    "goal": "",
                    "status": "none",
                    "note": "",
                }))
                .map_err(|e| e.to_string());
            }
            let eff_status = if conf.goal_status.trim().is_empty() {
                "active"
            } else {
                conf.goal_status.trim()
            };
            return serde_json::to_string(&json!({
                "goal": conf.goal,
                "status": eff_status,
                "note": conf.goal_note,
            }))
            .map_err(|e| e.to_string());
        }

        let (goal_after, status_after, note_after) = {
            let mut conf = state.config.write().await;
            // Ownership gate for the WRITING actions too. A goal set in another
            // conversation is not this conversation's to pause, complete or
            // clear - and a model that could clear any goal on the install from
            // any subagent had a capability nobody granted it.
            let owner = conf.goal_session_id.trim();
            let owned = conf.goal.trim().is_empty()
                || owner == ctx.session_id
                || owner.is_empty();
            if !owned {
                return Err(format!(
                    "The standing goal belongs to another conversation ({owner}), not this one. \
                     Set a goal here with /goal to have one of your own."
                ));
            }
            match action {
                "pause" => {
                    if conf.goal.trim().is_empty() {
                        return Err("No standing goal is currently set to pause.".to_string());
                    }
                    conf.goal_status = "paused".to_string();
                    conf.goal_note = if reason.is_empty() {
                        "Paused awaiting user action.".to_string()
                    } else {
                        reason
                    };
                }
                "resume" => {
                    if conf.goal.trim().is_empty() {
                        return Err("No standing goal is currently set to resume.".to_string());
                    }
                    conf.goal_status = "active".to_string();
                    conf.goal_note = reason;
                    conf.goal_session_id = ctx.session_id.clone();
                }
                "complete" => {
                    conf.goal.clear();
                    conf.goal_status = "completed".to_string();
                    conf.goal_note = if reason.is_empty() {
                        "Completed and cleared.".to_string()
                    } else {
                        reason
                    };
                    conf.goal_session_id.clear();
                }
                "clear" => {
                    conf.goal.clear();
                    conf.goal_status.clear();
                    conf.goal_note.clear();
                    conf.goal_session_id.clear();
                }
                other => {
                    return Err(format!(
                        "Unknown goal_control action '{}'. Use: status, pause, resume, complete, clear.",
                        other
                    ));
                }
            }
            (
                conf.goal.clone(),
                conf.goal_status.clone(),
                conf.goal_note.clone(),
            )
        };
        state.bump_config_revision().await;
        state.persist_config().await;

        serde_json::to_string(&json!({
            "status": status_after,
            "goal": goal_after,
            "note": note_after,
        }))
        .map_err(|e| e.to_string())
    }
}
