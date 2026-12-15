use async_trait::async_trait;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::{mpsc, Notify};

use crate::config::HarnessConfig;
use crate::engine::events::HarnessEvent;
use crate::engine::swarm::SwarmBoard;
use crate::models::ModelAdapter;
use crate::state::AppState;

pub mod automation_tool;
pub mod bash;
pub mod browser_ui;
pub mod contract;
pub mod custom_tool;
pub mod file_ops;
pub mod github_link;
pub mod send_image;
pub mod mcp;
pub mod meta_tools;
pub mod mode_tool;
pub mod path_access_tool;
pub mod search;
pub mod skill_tool;
pub mod swarm_tools;
pub mod sys_info;
pub mod web_fetch;
pub mod web_search;

const BUILTIN_TOOL_NAMES: &[&str] = &[
    "bash",
    "read_file",
    "write_file",
    "edit_file",
    "list_dir",
    "grep_search",
    "sys_info",
    "web_search",
    "web_fetch",
    "browser_ui",
    "invoke_subagent",
    "swarm_board",
    "create_artifact",
    "manage_tools",
    "request_mode_switch",
    "undo_read",
    "goal_control",
    "create_skill",
    "read_skill",
    "manage_automations",
    "request_path_access",
    "github_link",
    "send_image",
];

pub fn is_builtin_tool_name(name: &str) -> bool {
    BUILTIN_TOOL_NAMES.contains(&name) || name.starts_with("mcp_")
}

/// The builtin tool names a text references, in order of first appearance.
///
/// Tokenised on non-identifier characters, so `read_file{path}`, `@bash` and
/// a bare `` `swarm_board` `` all count, and a longer word that merely
/// contains a tool name as a substring does not. The skill router's hint
/// filter reads this: only a skill whose body actually names a tool is a
/// tool-usage playbook worth offering.
pub(crate) fn tool_names_referenced_in(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for raw in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        if raw.is_empty() {
            continue;
        }
        let lower = raw.to_ascii_lowercase();
        if BUILTIN_TOOL_NAMES.contains(&lower.as_str()) && !found.contains(&lower) {
            found.push(lower);
        }
    }
    found
}

/// Returns whether a tool may be advertised and executed inside a standalone Knowledge-Work
/// conversation (no project workspace attached: read/write/shell tools are disabled).
pub fn is_tool_allowed_in_knowledge_mode(
    name: &str,
    contract: Option<&contract::ToolContract>,
) -> bool {
    if matches!(
        name,
        "bash"
            | "read_file"
            | "write_file"
            | "edit_file"
            | "list_dir"
            | "grep_search"
            | "manage_tools"
            | "create_artifact"
            | "browser_ui"
            // Both publish something that only exists in a project workspace:
            // an image file to send, and a git remote to link to.
            | "send_image"
            | "github_link"
    ) || name.starts_with("mcp_filesystem")
    {
        return false;
    }
    if let Some(c) = contract {
        if matches!(c.category.as_str(), "filesystem" | "shell") {
            return false;
        }
        if c.permission_level == contract::ToolPermission::WorkspaceWrite {
            return false;
        }
    }
    true
}

/// The tools a Modify-mode session may use: tool management, and the request
/// that leaves the mode. This is the WHOLE advertised surface and the execution
/// guard's allowlist - one list, so prompt, schema and guard cannot disagree.
pub const MODIFY_MODE_TOOL_ALLOWLIST: &[&str] = &["manage_tools", "request_mode_switch"];

/// Whether a tool may be advertised and executed in Modify mode.
pub fn is_tool_allowed_in_modify_mode(name: &str) -> bool {
    MODIFY_MODE_TOOL_ALLOWLIST.contains(&name)
}

#[derive(Clone)]
pub struct SessionToolContext {
    pub session_id: String,
    pub agent_id: String,
    #[allow(dead_code)]
    pub parent_id: Option<String>,
    pub depth: usize,
    pub max_depth: usize,
    pub state: Option<AppState>,
    pub swarm: Option<SwarmBoard>,
    pub event_tx: Option<mpsc::Sender<HarnessEvent>>,
    pub config: HarnessConfig,
    pub registry: PluginRegistry,
    pub model: Arc<dyn ModelAdapter>,
    pub cancel_notify: Arc<Notify>,
    /// Every workspace folder the session may access (project folders, primary
    /// first). Falls back to the single `sandbox` argument when empty.
    pub sandbox_roots: Vec<std::path::PathBuf>,
    /// Queue of context eviction requests scheduled by `undo_read` during a tool batch.
    pub pending_context_evictions: Option<Arc<std::sync::Mutex<Vec<crate::engine::context::ContextEvictionRequest>>>>,
}

#[async_trait]
pub trait ToolPlugin: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn contract(&self) -> contract::ToolContract;

    fn parameter_schema(&self) -> Value {
        self.contract().to_json_schema()
    }

    /// A COMPACT schema to advertise instead of the full one.
    ///
    /// The advertised array is a fixed cost on every single request - measured at
    /// ~5,676 tokens for the default registry, of which `browser_ui` alone is
    /// ~1,095. Two-phase discovery keeps the tool fully available while only
    /// shrinking what the model is shown: whatever this returns is what is sent,
    /// and `manage_tools` with `action: "inspect"` still answers with the FULL
    /// contract, field by field.
    ///
    /// This is safe for calls, and that is not an accident of the design:
    /// `PluginRegistry::execute_with_context` validates the arguments against
    /// `tool.contract()`, which is the full contract, never against what is
    /// advertised. So a field that is not advertised can still be passed, and a
    /// field that is advertised is still validated exactly as before. The only
    /// thing a compact form costs is discoverability, and the description is
    /// required to say where the detail lives.
    ///
    /// Returning `None` (the default) advertises the full schema; every
    /// built-in tool overrides this with a compact form.
    fn advertised_schema(&self) -> Option<Value> {
        None
    }

    /// The schema actually sent to the model: the advertised form when the tool
    /// declares one, otherwise the tool's parameter schema (`parameter_schema()`,
    /// which defaults to `self.contract().to_json_schema()` unless overridden).
    fn schema_for_advertising(&self) -> Value {
        self.advertised_schema()
            .unwrap_or_else(|| self.parameter_schema())
    }

    async fn execute(&self, args: Value, sandbox: &Path) -> Result<String, String>;

    async fn execute_with_context(
        &self,
        args: Value,
        sandbox: &Path,
        _ctx: Option<&SessionToolContext>,
    ) -> Result<String, String> {
        self.execute(args, sandbox).await
    }
}

/// One memoised tool schema: what was built, for which mode, and the exact tool
/// map it was built from.
///
/// The map is held STRONGLY, and that is load-bearing rather than an oversight.
/// The cache key is map identity (`Arc::ptr_eq`), and an identity check is only
/// sound while the cached map cannot be freed: a freed map's address can be
/// handed to a new allocation (ABA), and the cache would then answer with the
/// old schema for a different tool set. Keeping the map alive keeps its address
/// occupied, so an identity match really is the same map. The cost is one extra
/// map reference per registry until the next schema is built.
struct SchemaCacheEntry {
    tools: Arc<HashMap<String, Arc<dyn ToolPlugin>>>,
    allow_subagents: bool,
    knowledge_only: bool,
    schema: Arc<Value>,
    tokens: usize,
}

#[derive(Clone)]
pub struct PluginRegistry {
    tools: Arc<HashMap<String, Arc<dyn ToolPlugin>>>,
    /// The last schema this registry built, keyed by the IDENTITY of `tools` and
    /// the two mode flags the schema is a function of.
    ///
    /// Wave 14, the performance round. `get_tools_schema_for_mode` rebuilds the
    /// whole tool schema - every name, every description, every parameter schema,
    /// serialised into one JSON value and then sorted - and the agent loop calls
    /// it on EVERY iteration. The loop deliberately re-reads the registry each
    /// iteration so an agent that creates a tool sees it immediately, so the
    /// snapshot is not the problem; the REBUILD is, and it grows with the tool
    /// count, which an agent can increase at runtime.
    ///
    /// The key is the `Arc`'s identity rather than a counter, and that is the
    /// whole trick: every mutation in this registry (`register`, `unregister`,
    /// `register_custom_tool`, `unregister_mcp_server_tools`, ...) installs a NEW
    /// `Arc` rather than mutating in place, so a changed registry has a different
    /// identity and the cache misses by itself. No invalidation to forget, and no
    /// way for the cache to go stale - a stale tool schema would send the model a
    /// tool list that no longer matches what it can call.
    ///
    /// Each entry also holds the map it was built from (`SchemaCacheEntry`), so
    /// the address being compared can never be reused by a later allocation
    /// between the time it was cached and the time it is checked.
    schema_cache: std::sync::Arc<std::sync::Mutex<Option<SchemaCacheEntry>>>,
}

impl PluginRegistry {
    pub fn new(config: &HarnessConfig) -> Self {
        let mut registry = Self {
            tools: Arc::new(HashMap::new()),
            schema_cache: std::sync::Arc::new(std::sync::Mutex::new(None)),
        };
        registry.register_defaults(config);
        registry
    }

    pub fn register(&mut self, tool: Arc<dyn ToolPlugin>) {
        let name = tool.name().to_string();
        // ALWAYS a new `Arc`, never an in-place `Arc::get_mut` write.
        //
        // This is an INVARIANT, and it is load-bearing for
        // `get_tools_schema_for_mode`'s memoisation, whose cache key is the
        // identity of this `Arc`: a mutation that changed the map without
        // changing the identity would leave a stale tool schema in place, and a
        // stale schema sends the model a tool list that no longer matches what
        // it can call - a tool it can no longer run, or one it has never seen.
        // The clone is cheaper than that and it is not on a hot path: mutation
        // happens when the tool set changes (an agent creating a tool, an MCP
        // server registering), not per iteration.
        //
        // The first version of this fix kept `Arc::get_mut` and was wrong for
        // exactly that reason, and a test -
        // `a_changed_registry_is_not_a_stale_schema` - caught it rather than
        // the reasoning did.
        let mut map = (*self.tools).clone();
        map.insert(name, tool);
        self.tools = Arc::new(map);
    }

    pub fn unregister(&mut self, name: &str) -> bool {
        // Same invariant as `register`: always a new `Arc`, so the identity moves
        // and a memoised schema cannot outlive the tool set it was built from.
        let mut map = (*self.tools).clone();
        let removed = map.remove(name).is_some();
        if removed {
            self.tools = Arc::new(map);
        }
        removed
    }

    pub fn register_defaults(&mut self, config: &HarnessConfig) {
        // `bash` is NOT sandboxed: it runs a real shell with the harness
        // process's full rights, so it can read `harness.key`, the database,
        // or anything else on the machine. It is opt-in and absent by default;
        // the file tools enforce the workspace roots instead.
        if config.allow_privileged_shell {
            self.register(Arc::new(bash::BashPlugin));
        }
        self.register(Arc::new(file_ops::ReadFilePlugin));
        self.register(Arc::new(file_ops::WriteFilePlugin));
        self.register(Arc::new(file_ops::EditFilePlugin));
        self.register(Arc::new(file_ops::ListDirPlugin));
        self.register(Arc::new(search::GrepSearchPlugin));
        self.register(Arc::new(sys_info::SysInfoPlugin));
        self.register(Arc::new(web_search::WebSearchPlugin::new(config.search.clone())));
        self.register(Arc::new(web_fetch::WebFetchPlugin::new(
            config.tinyfish_api_key.clone(),
        )));
        self.register(Arc::new(browser_ui::BrowserUiPlugin::new()));
        self.register(Arc::new(swarm_tools::InvokeSubagentPlugin));
        self.register(Arc::new(swarm_tools::SwarmBoardPlugin));
        self.register(Arc::new(swarm_tools::CreateArtifactPlugin));
        self.register(Arc::new(meta_tools::ManageToolsPlugin));
        self.register(Arc::new(mode_tool::RequestModeSwitchPlugin));
        self.register(Arc::new(meta_tools::UndoReadPlugin));
        self.register(Arc::new(meta_tools::GoalControlPlugin));
        self.register(Arc::new(skill_tool::CreateSkillPlugin));
        self.register(Arc::new(skill_tool::ReadSkillPlugin));
        self.register(Arc::new(automation_tool::ManageAutomationsPlugin));
        self.register(Arc::new(path_access_tool::RequestPathAccessPlugin));
        // Links to the repo / a file / a PR on GitHub, from the project's own remote.
        self.register(Arc::new(github_link::GithubLinkPlugin));
        // Send an image the agent already has back to the user.
        self.register(Arc::new(send_image::SendImagePlugin));

        self.load_custom_tools_from(&config.sandbox_root);

        for srv in &config.mcp_servers {
            if srv.enabled && srv.transport == "builtin" {
                for def in mcp::builtin_mcp_tools(srv) {
                    self.register_mcp_tool(
                        srv.clone(),
                        def.name,
                        def.description,
                        def.input_schema,
                    );
                }
            }
        }
    }

    pub fn load_custom_tools_from(&mut self, sandbox: &Path) {
        for spec in custom_tool::load_custom_tools_in(sandbox) {
            if spec.enabled && !self.is_builtin(&spec.contract.name) {
                self.register(Arc::new(custom_tool::DynamicCustomTool::new(spec)));
            }
        }
    }

    pub fn register_custom_tool(&mut self, mut spec: custom_tool::CustomToolSpec) -> Result<(), String> {
        spec.normalize();
        spec.validate_spec()?;
        if self.is_builtin(&spec.contract.name) {
            return Err(format!(
                "Cannot overwrite built-in tool '{}'.",
                spec.contract.name
            ));
        }
        let name = spec.contract.name.clone();
        if spec.enabled {
            self.register(Arc::new(custom_tool::DynamicCustomTool::new(spec)));
        } else {
            self.unregister(&name);
        }
        Ok(())
    }

    pub fn is_builtin(&self, name: &str) -> bool {
        if is_builtin_tool_name(name) {
            return true;
        }
        self.tools
            .get(name)
            .map(|t| !t.contract().is_custom)
            .unwrap_or(false)
    }

    pub fn get_contracts(&self) -> Vec<contract::ToolContract> {
        let mut contracts: Vec<contract::ToolContract> =
            self.tools.values().map(|t| t.contract()).collect();
        contracts.sort_by(|a, b| a.category.cmp(&b.category).then(a.name.cmp(&b.name)));
        contracts
    }

    pub fn get_contract(&self, name: &str) -> Option<contract::ToolContract> {
        self.tools.get(name).map(|t| t.contract())
    }

    pub fn get_tools_schema(&self) -> Value {
        self.get_tools_schema_filtered(true)
    }

    pub fn get_tools_schema_filtered(&self, allow_subagents: bool) -> Value {
        self.get_tools_schema_for_mode(allow_subagents, false)
    }

    pub fn get_tools_schema_for_mode(&self, allow_subagents: bool, knowledge_only: bool) -> Value {
        let (arc_val, _) = self.get_tools_schema_for_mode_cached(allow_subagents, knowledge_only);
        (*arc_val).clone()
    }

    /// Returns `(Arc<tools_schema>, estimated_schema_tokens)` from the memoised cache
    /// without deep-cloning the ~35 KB JSON value or re-serialising it on every turn.
    pub fn get_tools_schema_for_mode_cached(
        &self,
        allow_subagents: bool,
        knowledge_only: bool,
    ) -> (Arc<Value>, usize) {
        // The memoisation, and why the entry pins the map it was built from: see
        // the doc comments on `schema_cache` and `SchemaCacheEntry`. Every mutation
        // installs a new `Arc`, so a changed registry has a different identity and
        // the cache misses on its own - there is nothing here to invalidate by
        // hand, and a stale schema (sending the model a tool list that no longer
        // matches what it can call) is not a state this can reach.
        if let Ok(guard) = self.schema_cache.lock() {
            if let Some(entry) = guard.as_ref() {
                if Arc::ptr_eq(&entry.tools, &self.tools)
                    && entry.allow_subagents == allow_subagents
                    && entry.knowledge_only == knowledge_only
                {
                    return (Arc::clone(&entry.schema), entry.tokens);
                }
            }
        }
        let built = self.build_tools_schema_for_mode(allow_subagents, knowledge_only);
        let tokens = crate::engine::context::estimate_tool_schema_tools(&built);
        let arc_built = Arc::new(built);
        if let Ok(mut guard) = self.schema_cache.lock() {
            *guard = Some(SchemaCacheEntry {
                tools: Arc::clone(&self.tools),
                allow_subagents,
                knowledge_only,
                schema: Arc::clone(&arc_built),
                tokens,
            });
        }
        (arc_built, tokens)
    }

    /// The tool schema in Modify mode: ONLY the tool-management surface.
    ///
    /// Deliberately bypasses `schema_cache`: the surface is two tools, and
    /// correctness (the allowlist is the whole surface) matters more than
    /// memoising a build this small. A cached entry keyed on the normal mode
    /// flags could otherwise answer with the full schema.
    pub fn get_tools_schema_for_modify_mode(&self) -> (Arc<Value>, usize) {
        let built = self
            .build_tools_schema_with(|name, _| is_tool_allowed_in_modify_mode(name));
        let tokens = crate::engine::context::estimate_tool_schema_tools(&built);
        (Arc::new(built), tokens)
    }

    /// The actual build, separated out so the memoising wrapper above stays short
    /// and the body of this one is exactly what it was before.
    fn build_tools_schema_for_mode(&self, allow_subagents: bool, knowledge_only: bool) -> Value {
        self.build_tools_schema_with(|name, contract| {
            if !allow_subagents && name == "invoke_subagent" {
                return false;
            }
            if knowledge_only && !is_tool_allowed_in_knowledge_mode(name, contract) {
                return false;
            }
            true
        })
    }

    /// Build the advertised array from a predicate over (name, contract).
    fn build_tools_schema_with(
        &self,
        keep: impl Fn(&str, Option<&contract::ToolContract>) -> bool,
    ) -> Value {
        let mut list: Vec<Value> = self
            .tools
            .values()
            .filter(|t| keep(t.name(), Some(&t.contract())))
            .map(|t| {
                serde_json::json!({
                    "type": "function",
                    "function": {
                        "name": t.name(),
                        "description": t.description(),
                        "parameters": t.schema_for_advertising()
                    }
                })
            })
            .collect();

        // Sort for deterministic prompt caching
        list.sort_by(|a, b| {
            let na = a
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
                .unwrap_or("");
            let nb = b
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
                .unwrap_or("");
            na.cmp(nb)
        });

        Value::Array(list)
    }

    #[allow(dead_code)]
    pub async fn execute(&self, name: &str, args: Value, sandbox: &Path) -> Result<String, String> {
        self.execute_with_context(name, args, sandbox, None).await
    }

    pub async fn execute_with_context(
        &self,
        name: &str,
        args: Value,
        sandbox: &Path,
        ctx: Option<&SessionToolContext>,
    ) -> Result<String, String> {

        // One line per tool execution: the tool, and how large the arguments
        // were. A crash inside a tool is the case where the harness had no way
        // to say WHICH tool it was in - and a large argument is exactly the
        // shape the operator reported crashing on a big write_file.
        let __harness_tool_args = args.to_string();
        crate::crash_report::note_event(format!(
            "tool {}: {} arg bytes",
            name,
            __harness_tool_args.len()
        ));
        let tool = self.tools.get(name).ok_or_else(|| {
            let mut names: Vec<&str> = self.tools.keys().map(|k| k.as_str()).collect();
            names.sort_unstable();
            format!(
                "Unknown tool '{}'. Available tools: {:?}",
                name,
                names
            )
        })?;
        let contract = tool.contract();
        let args = coerce_args_for_contract(&contract, args);
        contract.validate_args(&args)?;
        tool.execute_with_context(args, sandbox, ctx).await
    }

    pub fn register_mcp_tool(
        &mut self,
        server: crate::config::McpServerConfig,
        internal_name: String,
        description: String,
        schema: Value,
    ) {
        let tool = Arc::new(mcp::DynamicMcpTool::new(
            server,
            internal_name,
            description,
            schema,
        ));
        self.register(tool);
    }

    /// Unregister any dynamically registered MCP tools belonging to `server_id`.
    pub fn unregister_mcp_server_tools(&mut self, server_id: &str) {
        let prefix = format!("mcp_{}_", mcp::sanitize_mcp_identifier(server_id));
        let matching: Vec<String> = self
            .tools
            .keys()
            .filter(|name| name.starts_with(&prefix))
            .cloned()
            .collect();
        for name in matching {
            self.unregister(&name);
        }
    }

    /// Register all discovered tools from an `McpTestResult` when `res.success` and `server.enabled`.
    pub fn register_mcp_test_result(
        &mut self,
        server: &crate::config::McpServerConfig,
        res: &mcp::McpTestResult,
    ) -> usize {
        self.unregister_mcp_server_tools(&server.id);
        if !server.enabled || !res.success {
            return 0;
        }
        let mut count = 0;
        for def in &res.tools {
            self.register_mcp_tool(
                server.clone(),
                def.name.clone(),
                def.description.clone(),
                def.input_schema.clone(),
            );
            count += 1;
        }
        count
    }

    /// Probe enabled external (stdio/SSE) MCP servers concurrently with bounded timeout and
    /// register their discovered tools without blocking or hanging startup.
    #[allow(dead_code)]
    pub async fn sync_external_mcp_servers(
        &mut self,
        servers: &[crate::config::McpServerConfig],
    ) -> Vec<mcp::McpTestResult> {
        let external: Vec<crate::config::McpServerConfig> = servers
            .iter()
            .filter(|s| s.enabled && s.transport != "builtin")
            .cloned()
            .collect();

        for s in servers {
            if !s.enabled && s.transport != "builtin" {
                self.unregister_mcp_server_tools(&s.id);
            }
        }

        if external.is_empty() {
            return Vec::new();
        }

        let probe_futures = external.into_iter().map(|srv| async move {
            let res = match tokio::time::timeout(
                std::time::Duration::from_secs(8),
                mcp::test_mcp_server(&srv),
            )
            .await
            {
                Ok(r) => r,
                Err(_) => mcp::McpTestResult {
                    success: false,
                    server_id: srv.id.clone(),
                    latency_ms: 8000,
                    tools: Vec::new(),
                    error: Some("Timed out probing external MCP server".to_string()),
                },
            };
            (srv, res)
        });

        let outcomes = futures_util::future::join_all(probe_futures).await;
        let mut results = Vec::with_capacity(outcomes.len());
        for (srv, res) in outcomes {
            if res.success {
                self.register_mcp_test_result(&srv, &res);
            }
            results.push(res);
        }
        results
    }

    #[allow(dead_code)]
    pub fn list_tools(&self) -> Vec<(String, String)> {
        self.tools
            .iter()
            .map(|(k, v)| (k.clone(), v.description().to_string()))
            .collect()
    }
}

/// Trim accidental whitespace in argument keys and safely coerce stringified JSON scalars
/// (integers, numbers, booleans, arrays, objects) to match declared contract `FieldType`s.
pub fn coerce_args_for_contract(contract: &contract::ToolContract, args: Value) -> Value {
    let Value::Object(raw_map) = args else {
        return args;
    };

    let field_types: HashMap<&str, contract::FieldType> = contract
        .fields
        .iter()
        .map(|f| (f.name.as_str(), f.field_type))
        .collect();

    // Trim whitespace in object keys without clobbering exact-match keys.
    let mut trimmed_map = serde_json::Map::with_capacity(raw_map.len());
    let mut deferred = Vec::new();
    for (k, v) in raw_map {
        let trimmed = k.trim();
        if trimmed == k {
            trimmed_map.insert(k, v);
        } else {
            deferred.push((trimmed.to_string(), v));
        }
    }
    for (k, v) in deferred {
        trimmed_map.entry(k).or_insert(v);
    }

    for (k, v) in trimmed_map.iter_mut() {
        let Some(&expected) = field_types.get(k.as_str()) else {
            continue;
        };
        coerce_value_for_field_type(expected, v);
    }

    Value::Object(trimmed_map)
}

fn coerce_value_for_field_type(expected: contract::FieldType, val: &mut Value) {
    use contract::FieldType;

    match expected {
        FieldType::Integer => {
            if let Value::String(s) = val {
                let t = s.trim();
                if let Ok(n) = t.parse::<i64>() {
                    *val = Value::Number(n.into());
                } else if let Ok(n) = t.parse::<u64>() {
                    *val = Value::Number(n.into());
                }
            } else if let Value::Number(n) = val {
                if !(n.is_i64() || n.is_u64()) {
                    if let Some(f) = n.as_f64() {
                        if f.is_finite() && f.fract() == 0.0 && f >= i64::MIN as f64 && f <= i64::MAX as f64 {
                            *val = Value::Number((f as i64).into());
                        }
                    }
                }
            }
        }
        FieldType::Number => {
            if let Value::String(s) = val {
                let t = s.trim();
                if let Ok(f) = t.parse::<f64>() {
                    if f.is_finite() {
                        if let Some(num) = serde_json::Number::from_f64(f) {
                            *val = Value::Number(num);
                        }
                    }
                }
            }
        }
        FieldType::Boolean => {
            if let Value::String(s) = val {
                match s.trim().to_ascii_lowercase().as_str() {
                    "true" => *val = Value::Bool(true),
                    "false" => *val = Value::Bool(false),
                    _ => {}
                }
            }
        }
        FieldType::Array => {
            if let Value::String(s) = val {
                let t = s.trim();
                if t.starts_with('[') {
                    if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(t) {
                        *val = Value::Array(arr);
                    }
                }
            }
        }
        FieldType::Object => {
            if let Value::String(s) = val {
                let t = s.trim();
                if t.starts_with('{') {
                    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(t) {
                        *val = Value::Object(obj);
                    }
                }
            }
        }
        FieldType::String => {}
    }
}

/// Wave 14, the performance round: the tool schema is memoised on the IDENTITY of
/// the registry's tool map, which means a changed registry invalidates itself.
/// These are the directions of that claim - it must not be stale, it must not be
/// needlessly rebuilt, and it must keep the map it was built from pinned so the
/// identity cannot be recycled (ABA).
#[cfg(test)]
mod schema_cache_tests {
    use super::*;

/// A tool that exists only so a test can give the registry a NEW name and watch
/// the memoised schema change. Wave 14.
#[cfg(test)]
struct ProbeTool;

#[async_trait]
impl ToolPlugin for ProbeTool {
    fn name(&self) -> &'static str {
        "probe_tool"
    }
    fn description(&self) -> &'static str {
        "A test-only tool."
    }
    fn contract(&self) -> contract::ToolContract {
        contract::ToolContract {
            name: self.name().to_string(),
            description: self.description().to_string(),
            category: "test".to_string(),
            permission_level: contract::ToolPermission::ReadOnly,
            fields: Vec::new(),
            expected_output: contract::OutputContract::default(),
            failure_modes: Vec::new(),
            timeout_secs: 60,
            is_custom: false,
        }
    }
    fn parameter_schema(&self) -> Value {
        serde_json::json!({"type": "object", "properties": {}})
    }
    async fn execute(&self, _args: Value, _sandbox: &Path) -> Result<String, String> {
        Ok("probe".to_string())
    }
}

    fn registry() -> PluginRegistry {
        let cfg = crate::config::HarnessConfig::default();
        PluginRegistry::new(&cfg)
    }

    /// Every tool the default registry registers must be a KNOWN builtin name.
    ///
    /// `is_builtin_tool_name` reads a static list and is what protects a builtin
    /// from being overwritten or deleted as a custom tool, and what accepts a
    /// permission rule for it. `github_link` was registered while missing from
    /// that list, so a permission rule naming it was refused as "not a known
    /// tool name". Deriving the check from the registry means a newly registered
    /// tool cannot be forgotten again.
    #[test]
    fn every_registered_default_tool_is_a_known_builtin_name() {
        for privileged in [false, true] {
            let mut cfg = crate::config::HarnessConfig::default();
            cfg.allow_privileged_shell = privileged;
            let registry = PluginRegistry::new(&cfg);
            for (name, _) in registry.list_tools() {
                assert!(
                    is_builtin_tool_name(&name),
                    "tool '{}' is registered by default but is not in BUILTIN_TOOL_NAMES",
                    name
                );
            }
            // The other direction: every static builtin name is actually
            // registered (the shell one only when the shell is enabled), so the
            // list cannot keep a name for a tool that was removed or renamed.
            // `mcp_*` names are dynamic and are not in the static list.
            for name in BUILTIN_TOOL_NAMES {
                if *name == "bash" && !privileged {
                    continue;
                }
                assert!(
                    registry.tools.contains_key(*name),
                    "BUILTIN_TOOL_NAMES lists '{}' but the registry does not register it",
                    name
                );
            }
        }
    }

    /// `read_skill` is text-only (meta tier, no filesystem/shell category,
    /// no workspace write), so the knowledge-mode gate lets it through: a
    /// Knowledge conversation can still read a playbook and follow it with
    /// the tools it does have. The deny list names the local tools; this one
    /// is not among them.
    #[test]
    fn read_skill_is_allowed_in_knowledge_mode() {
        let plugin = skill_tool::ReadSkillPlugin;
        let contract = plugin.contract();
        assert_eq!(contract.permission_level, contract::ToolPermission::Meta);
        assert!(
            is_tool_allowed_in_knowledge_mode("read_skill", Some(&contract)),
            "read_skill needs no local tool, so knowledge mode must admit it"
        );
        let found = tool_names_referenced_in("Use `read_file{path}` and @bash, never read_files.");
        assert_eq!(found, vec!["read_file".to_string(), "bash".to_string()]);
    }

    #[test]
    fn the_schema_is_memoised_for_a_repeat_of_the_same_mode() {
        let r = registry();
        let first = r.get_tools_schema_for_mode(true, false);
        let second = r.get_tools_schema_for_mode(true, false);
        assert_eq!(
            first, second,
            "the same registry in the same mode must hand back the same schema"
        );
    }

    #[test]
    fn a_different_mode_is_a_different_schema() {
        let r = registry();
        let with_subagents = r.get_tools_schema_for_mode(true, false);
        let without = r.get_tools_schema_for_mode(false, false);
        let names = |v: &Value| -> Vec<String> {
            v.as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|t| t["function"]["name"].as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        assert!(
            names(&with_subagents).contains(&"invoke_subagent".to_string()),
            "the subagent tool is offered when subagents are allowed"
        );
        assert!(
            !names(&without).contains(&"invoke_subagent".to_string()),
            "and filtered out when they are not"
        );
    }

    /// THE ONE THAT MATTERS. A stale tool schema sends the model a tool list that no
    /// longer matches what it can call, so the cache must go stale-never. The key
    /// makes that automatic - every mutation installs a new `Arc` - and this is the
    /// test that would catch the day someone makes a mutation in place.
    #[test]
    fn a_changed_registry_is_not_a_stale_schema() {
        let mut r = registry();
        let before = r.get_tools_schema_for_mode(true, false);
        let count_before = before.as_array().map(|a| a.len()).unwrap_or(0);

        // Mutate: an extra tool under a NEW name, which is exactly what an agent
        // creating a tool does mid-run. (Registering `read_file` would be a
        // REPLACEMENT of an existing name - same schema length, so the count
        // assertion would be measuring nothing, which is how this test first
        // failed: 19 -> 19 was the tool set not changing, not the cache lying.)
        r.register(std::sync::Arc::new(ProbeTool));
        let after = r.get_tools_schema_for_mode(true, false);
        let count_after = after.as_array().map(|a| a.len()).unwrap_or(0);
        assert_ne!(
            count_before, count_after,
            "a registry that gained a tool must produce a different schema, \
             not the cached one: {count_before} -> {count_after}"
        );

        // And the reverse: removing one must be visible too.
        r.unregister("probe_tool");
        let removed = r.get_tools_schema_for_mode(true, false);
        let count_removed = removed.as_array().map(|a| a.len()).unwrap_or(0);
        assert_ne!(
            count_after, count_removed,
            "a registry that lost a tool must lose it from the schema: \
             {count_after} -> {count_removed}"
        );
        assert_eq!(
            count_before, count_removed,
            "and it must end up back where it started: {count_before} -> {count_removed}"
        );
    }

    /// The cached entry must hold the tool map it was built from, not merely its
    /// address.
    ///
    /// An address key is an ABA hazard: mutate the registry, the old map is
    /// freed, the allocator hands the same address to a new map, and the cache
    /// answers with the old schema for a different tool set. Holding the map
    /// keeps its address occupied for as long as the entry lives, so an
    /// identity match is a map match. This test fails the day the entry goes
    /// back to storing a bare address: after the mutation the strong count
    /// would be 1 (only this test's clone), not 2.
    #[test]
    fn the_cache_pins_the_tool_map_it_was_built_from() {
        let mut r = registry();
        let _ = r.get_tools_schema_for_mode_cached(true, false);
        let built_from = r.tools.clone();

        {
            let guard = r.schema_cache.lock().expect("the cache lock is not poisoned");
            let entry = guard.as_ref().expect("a read must populate the cache");
            assert!(
                Arc::ptr_eq(&entry.tools, &built_from),
                "the entry must remember the exact map it built the schema from"
            );
        }

        r.register(Arc::new(ProbeTool));
        assert!(
            !Arc::ptr_eq(&built_from, &r.tools),
            "a mutation must install a new map"
        );
        assert!(
            Arc::strong_count(&built_from) >= 2,
            "the cache must keep the old map alive after the registry moved on; \
             without that pin its address could be reused and the cache could \
             hand back the old schema for a different tool set"
        );

        // A read for the new map rebuilds, and only then is the old map released.
        let (after, after_tokens) = r.get_tools_schema_for_mode_cached(true, false);
        let advertises_probe = after
            .as_array()
            .map(|a| {
                a.iter().any(|t| {
                    t.get("function").and_then(|f| f.get("name")).and_then(|n| n.as_str())
                        == Some("probe_tool")
                })
            })
            .unwrap_or(false);
        assert!(
            advertises_probe,
            "the read after the mutation must reflect the new tool set"
        );
        assert!(after_tokens > 0);
        assert_eq!(
            Arc::strong_count(&built_from),
            1,
            "once a newer schema is cached, the old map is released again"
        );
    }

    /// The token estimate and the schema are memoised together, so a repeated
    /// read must return the IDENTICAL number - not a re-estimate that happens
    /// to agree today but could drift if the estimator changes.
    #[test]
    fn a_repeated_cached_read_returns_the_identical_token_estimate() {
        let r = registry();
        let (first_schema, first_tokens) = r.get_tools_schema_for_mode_cached(true, false);
        let (second_schema, second_tokens) = r.get_tools_schema_for_mode_cached(true, false);
        assert!(
            Arc::ptr_eq(&first_schema, &second_schema),
            "a repeat must be served from the cache, not rebuilt"
        );
        assert_eq!(
            first_tokens, second_tokens,
            "the estimate must ride with the cached schema, not be recomputed"
        );
        assert!(
            first_tokens > 0,
            "a default registry advertises tools, so it costs tokens"
        );
    }

    /// A clone shares the cache, which is what makes the hot-reload path (a snapshot
    /// per iteration) memoise at all rather than rebuild once per clone.
    #[test]
    fn a_clone_shares_the_cache_rather_than_its_own() {
        let r = registry();
        let _ = r.get_tools_schema_for_mode(true, false);
        let snapshot = r.clone();
        let a = r.get_tools_schema_for_mode(true, false);
        let b = snapshot.get_tools_schema_for_mode(true, false);
        assert_eq!(a, b, "a clone of the registry reads the same schema");
    }

    /// The advertised tool surface is a fixed cost on EVERY request, and it is the
    /// single largest line in the prompt.
    ///
    /// Measured at this wave: 23 advertised schemas totalling ~5,838 tokens
    /// (20,432 bytes) for the default registry, where `browser_ui` alone is
    /// ~1,095 and the newest `request_mode_switch` is ~142. That is the largest
    /// single line in every prompt the harness sends, so it is the one thing
    /// worth measuring continuously rather than once.
    ///
    /// Run with `cargo test --lib advertised_tool_surface -- --nocapture` for the
    /// per-tool breakdown.
    #[test]
    fn the_advertised_tool_surface_is_measured_and_budgeted() {
        let r = registry();
        let schema = r.get_tools_schema_for_mode(true, false);
        let tools = schema.as_array().expect("the schema is an array");
        let json = schema.to_string();
        // The same estimator the engine uses for its own budget meter, so this
        // number and the number the runtime counts are the same number.
        let tokens = crate::engine::context::estimate_tool_schema_tools(&schema);

        eprintln!("advertised tools: {}  schema bytes: {}  est. tokens: {}", tools.len(), json.len(), tokens);
        let mut per: Vec<(String, usize)> = tools
            .iter()
            .map(|t| {
                let name = t
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|n| n.as_str())
                    .unwrap_or("?")
                    .to_string();
                let bytes = t.to_string().len();
                (name, bytes.div_ceil(4))
            })
            .collect();
        per.sort_by(|a, b| b.1.cmp(&a.1));
        for (name, t) in &per {
            eprintln!("    {:<28} ~{:>5} tokens  ~{:>6} bytes", name, t, t * 4);
        }

        // The budget. It is a regression pin, not a target: the point is that
        // anyone adding a tool with a long description hears about it here rather
        // than by noticing the prompt got bigger in production.
        assert!(
            tools.len() <= 23,
            "the harness advertises {} tools; the surface is a fixed per-request cost, so it must not grow silently: {per:?}",
            tools.len()
        );
        // Raised 5,600 -> 5,800 at the SKILLS wave on a MEASURED 5,676:
        // `read_skill` (~94 by the per-tool line above) plus the create_skill
        // tool-playbook guidance now in its description and schema. Measured,
        // not guessed; the next raise needs its own wave saying so.
        // Raised 5,800 -> 5,900 at the MODIFY wave on a MEASURED 5,838: the
        // `request_mode_switch` tool (~142 by the per-tool line above) is what
        // Modify mode exists to call; nothing else changed size.
        assert!(
            tokens <= 5_900,
            "the advertised schema costs ~{tokens} tokens on every request; it is the largest line in the prompt, so it must not grow without a wave that says so"
        );
    }

    /// Every advertised schema is a SUBSET of the contract it stands in for.
    ///
    /// Two-phase discovery is only safe because validation reads the full
    /// contract, so the advertised form may say LESS than the contract but never
    /// something the contract would reject: every advertised property must be a
    /// real contract field, with the same JSON type, the same top-level required
    /// set, and - where both declare one - enum values drawn from the contract's.
    /// A compact schema that invented a field or widened a type would hand the
    /// model a call the validator refuses, which is the one failure this pattern
    /// must not have.
    #[test]
    fn every_advertised_schema_is_a_subset_of_its_contract() {
        let mut cfg = crate::config::HarnessConfig::default();
        // Both sides of the privileged-shell switch, so `bash` is covered too.
        for privileged in [false, true] {
            cfg.allow_privileged_shell = privileged;
            let registry = PluginRegistry::new(&cfg);
            for tool in registry.tools.values() {
                let advertised = tool.schema_for_advertising();
                let contract = tool.contract();
                let full = contract.to_json_schema();
                assert_eq!(
                    advertised.get("type").and_then(|t| t.as_str()),
                    Some("object"),
                    "{}: advertised parameters must be an object schema",
                    tool.name()
                );
                let empty = serde_json::Map::new();
                let advertised_props = advertised
                    .get("properties")
                    .and_then(|p| p.as_object())
                    .unwrap_or(&empty);
                let contract_props = full
                    .get("properties")
                    .and_then(|p| p.as_object())
                    .unwrap_or(&empty);

                let required_set = |schema: &Value| -> Vec<String> {
                    let mut v: Vec<String> = schema
                        .get("required")
                        .and_then(|r| r.as_array())
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                        .unwrap_or_default();
                    v.sort();
                    v
                };
                assert_eq!(
                    required_set(&advertised),
                    required_set(&full),
                    "{}: the advertised required fields must match the contract's - a required field the model cannot see is a broken call",
                    tool.name()
                );
                for req in required_set(&advertised) {
                    assert!(
                        advertised_props.contains_key(&req),
                        "{}: required field '{}' is not advertised",
                        tool.name(),
                        req
                    );
                }

                for (name, prop) in advertised_props {
                    let field = contract
                        .fields
                        .iter()
                        .find(|f| &f.name == name)
                        .unwrap_or_else(|| {
                            panic!(
                                "{}: advertises '{}', which the contract does not declare",
                                tool.name(),
                                name
                            )
                        });
                    let advertised_type = prop
                        .get("type")
                        .and_then(|t| t.as_str())
                        .unwrap_or_else(|| {
                            panic!("{}: '{}' is advertised without a type", tool.name(), name)
                        });
                    assert_eq!(
                        advertised_type,
                        field.field_type.as_json_type(),
                        "{}: '{}' is advertised as {} but the contract validates {}",
                        tool.name(),
                        name,
                        advertised_type,
                        field.field_type
                    );
                    if let Some(advertised_enum) = prop.get("enum").and_then(|e| e.as_array()) {
                        let contract_enum = field.enum_values.as_ref().unwrap_or_else(|| {
                            panic!(
                                "{}: '{}' is advertised with an enum the contract does not declare",
                                tool.name(),
                                name
                            )
                        });
                        for value in advertised_enum {
                            let value = value.as_str().unwrap_or_default();
                            assert!(
                                contract_enum.iter().any(|c| c == value),
                                "{}: '{}' advertises enum value {:?}, which the contract rejects (allowed: {:?})",
                                tool.name(),
                                name,
                                value,
                                contract_enum
                            );
                        }
                    }
                }
                // A contract that requires a field it does not declare is a
                // contract bug, and the model would never see it.
                for req in required_set(&full) {
                    assert!(
                        contract_props.contains_key(&req),
                        "{}: contract requires '{}' but does not declare it",
                        tool.name(),
                        req
                    );
                }
            }
        }
    }
}
