//! An MCP (Model Context Protocol) SERVER for this harness: the mirror image of
//! [`deepseek_harness_rs::plugins::mcp`], which is the harness's CLIENT half
//! (it consumes other people's MCP servers). Here, external MCP clients -
//! Claude Desktop, Cursor, other agents - connect over stdio and drive THIS
//! harness: start conversations, check status, hand work to a subagent-shaped
//! conversation, select a model, read cost.
//!
//! # Security: why this server refuses to start without a token
//!
//! This binary is a NEW local caller that is not the tray. The red-team review
//! of this feature concluded that the only credential it may use is the
//! existing scoped per-account API key, and that it must never run without
//! one:
//!
//!   * The harness treats a credential-less LOOPBACK caller as a full admin
//!     (`src/web/security.rs`: "Nothing presented. Loopback is the operator's
//!     own machine." -> `Principal::LocalTrusted`). A server that simply
//!     omitted a token would therefore be an unauthenticated admin door wired
//!     to stdio - any process able to spawn it would own the install.
//!   * So: `HARNESS_MCP_TOKEN` absent or blank => print the reason on stderr
//!     and exit non-zero. No fallback, no "loopback means trusted" logic.
//!
//! Both the base URL and the token come from the ENVIRONMENT
//! (`HARNESS_MCP_URL`, `HARNESS_MCP_TOKEN`), never from argv: Windows process
//! listings expose command lines to every user on the box, so a token passed
//! on a command line is a leaked token.
//!
//! Every tool call is authorised by that key against the same capability
//! checks the web UI goes through. An HTTP 403 from the harness is surfaced
//! as a JSON-RPC-level error saying the connected key lacks the capability -
//! never a panic, never a silent empty result.
//!
//! This server spawns NO child processes, so there is no child environment to
//! scrub; the harness's own subprocess spawning (which strips credential-like
//! variables - see `build_stdio_command` in src/plugins/mcp.rs) stays on the
//! harness side of the wire. The token is never echoed to stderr either.
//!
//! # Protocol
//!
//! JSON-RPC 2.0, newline-delimited, on stdin/stdout. Stdout carries ONLY
//! JSON-RPC frames; every diagnostic goes to stderr. Lines that are not JSON
//! objects are skipped, never fatal - the same filter the harness's own MCP
//! client applies when reading servers (`read_next_json_line` in
//! src/plugins/mcp.rs). protocolVersion "2024-11-05", matching that client.

use deepseek_harness_rs::api::{ApiError, HarnessClient};
use serde_json::{json, Value};
// Plain blocking stdio on purpose: tokio's `io-std` feature (which provides
// `tokio::io::stdin/stdout`) is NOT enabled in this crate's Cargo.toml, and a
// stdio server has no reason to want it - the main loop blocks on stdin
// anyway, and the tokio runtime is driven explicitly around the async tool
// handlers. See `main`.
use std::io::{BufRead, Write};

/// The protocol revision this server speaks. Matches the version the harness's
/// own MCP client requests (src/plugins/mcp.rs), so the two halves of this
/// repo can talk to each other over the same wire.
const PROTOCOL_VERSION: &str = "2024-11-05";

/// The name clients see in `initialize`.
const SERVER_NAME: &str = "harness";

/// Environment variables. The URL has a loopback default; the TOKEN has none,
/// on purpose - see the module doc for the admin-door trap this closes.
const ENV_URL: &str = "HARNESS_MCP_URL";
const ENV_TOKEN: &str = "HARNESS_MCP_TOKEN";

// JSON-RPC 2.0 standard error codes.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
/// Implementation-defined code (the -32000..-32099 band is reserved for
/// server errors): the connected API key lacks the capability the tool needs.
/// Distinct from the transport/shape codes so a client can tell "your key is
/// too small" from "the harness is unreachable".
const CAPABILITY_REFUSED: i64 = -32001;

// ------------------------------------------------------------------ config ---

/// Where to reach the harness, and the scoped key to present to it.
///
/// Both are resolved from the environment, never from argv (see module doc).
#[derive(Debug)]
struct ServerConfig {
    base_url: String,
    token: String,
}

impl ServerConfig {
    fn from_env() -> Result<Self, String> {
        Self::resolve(std::env::var(ENV_URL).ok(), std::env::var(ENV_TOKEN).ok())
    }

    /// The pure seam the tests exercise: resolution must be decidable without
    /// mutating the process environment, which is global state and would race
    /// across parallel tests.
    fn resolve(url: Option<String>, token: Option<String>) -> Result<Self, String> {
        let default_url = deepseek_harness_rs::api::DEFAULT_BASE;
        let base_url = url
            .map(|u| u.trim().trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| default_url.to_string());

        // A blank token is treated as absent, exactly like `with_token` does in
        // src/api.rs: a whitespace credential is worse than none, because a
        // server that thinks it authenticated cannot explain the refusals.
        let token = token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let Some(token) = token else {
            return Err(format!(
                "refusing to start: {ENV_TOKEN} is not set (or is blank).\n\
                 \n\
                 This server drives the harness over its HTTP API and must present a \
                 SCOPED API KEY - it must never run credential-less. A credential-less \
                 caller from loopback is treated as a full admin by the harness (see \
                 src/web/security.rs), so a server that simply omitted the token would \
                 be an unauthenticated admin door wired to stdio. That fallback is the \
                 exact trap this refusal exists to close.\n\
                 \n\
                 Mint a key first: sign in to the harness, then POST /api/auth/keys \
                 with the capabilities the MCP client should have (the harness CLI and \
                 HarnessClient::create_api_key both do this). Then start this server \
                 with:\n\
                 \n\
                 \x20   Windows:  set {ENV_TOKEN}=<the key>\n\
                 \x20   POSIX:    export {ENV_TOKEN}=<the key>\n\
                 \n\
                 {ENV_URL} optionally points at the harness (default: {default_url})."
            ));
        };

        Ok(Self { base_url, token })
    }
}

// --------------------------------------------------------------- tool errors ---

/// Why a tool call did not produce a payload.
///
/// The split exists because the two cases must reach the client differently:
/// a capability refusal is a JSON-RPC-level error (a client must never read
/// it as "the call worked, there was nothing to report"), while argument and
/// transport failures are ordinary isError tool results, which is the shape
/// MCP clients know how to render.
#[derive(Debug)]
enum ToolFailure {
    /// The harness answered HTTP 403: the connected API key lacks the
    /// capability this tool needs.
    Forbidden(ApiError),
    /// Anything else: bad arguments, transport failure, unexpected shape.
    Other(String),
}

impl ToolFailure {
    fn from_api(err: ApiError) -> Self {
        match &err {
            ApiError::Status { status: 403, .. } => ToolFailure::Forbidden(err),
            _ => ToolFailure::Other(err.to_string()),
        }
    }
}

/// The message for a capability refusal. It has to say THREE things: the key
/// (not the server) is what lacks the capability, which credential to fix,
/// and how to fix it. A bare "403" would leave a client retrying forever.
fn forbidden_message(err: &ApiError) -> String {
    format!(
        "the connected API key lacks the capability this tool needs: the harness \
         refused with {err}. HARNESS_MCP_TOKEN must carry the capability for this \
         operation - mint a scoped key that does (POST /api/auth/keys, or \
         HarnessClient::create_api_key) and restart this server with it."
    )
}

// ------------------------------------------------------------------ frames ----

fn serialize_frame(frame: Value) -> String {
    // These frames are assembled by this server from values it controls, so
    // serialization cannot fail in practice; the fallback keeps stdout valid
    // JSON-RPC even in the impossible case, instead of killing the server.
    serde_json::to_string(&frame).unwrap_or_else(|_| {
        format!(
            r#"{{"jsonrpc":"2.0","id":null,"error":{{"code":{INTERNAL_ERROR},"message":"internal serialization error"}}}}"#
        )
    })
}

fn rpc_result(id: Value, result: Value) -> String {
    serialize_frame(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn rpc_error(id: Value, code: i64, message: &str) -> String {
    serialize_frame(json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    }))
}

// ------------------------------------------------------------------- tools ----

/// The full tool inventory, in the shape MCP clients expect: `name`,
/// `description`, `inputSchema` - mirroring `McpToolDefinition` from
/// src/plugins/mcp.rs, which is the exact shape this repo's own MCP client
/// parses off a server's `tools/list`.
fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "whoami",
            "description": "Report who the connected harness account is and what the \
API key in HARNESS_MCP_TOKEN may do: principal, username, role and the capability \
list the harness enforces. Call this first when a later tool answers with a \
capability refusal - it shows exactly which key is connected.",
            "inputSchema": { "type": "object", "properties": {} },
        }),
        json!({
            "name": "list_sessions",
            "description": "List the sessions on this install as the harness reports \
them (ids, states, recency). Take a session id from here and use it with \
send_message, session_status, stop_session or compact_session.",
            "inputSchema": { "type": "object", "properties": {} },
        }),
        json!({
            "name": "start_conversation",
            "description": "Start a new conversation: creates a session AND begins \
its first turn with `task`. This is the core 'start a convo' tool. The response \
carries the new session id to use with send_message / session_status. If the \
connected key lacks session-spawn capability the harness answers HTTP 403 and \
this surfaces as an explicit capability error, not an empty success.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": {
                        "type": "string",
                        "minLength": 1,
                        "description": "The opening task: what the harness agent \
should work on. Starts the first turn immediately."
                    },
                },
                "required": ["task"],
            },
        }),
        json!({
            "name": "send_message",
            "description": "Send a follow-up message into an existing session. \
mode 'queue' (default) appends to the session's prompt queue; mode 'steer' \
redirects the turn currently in flight.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "The session to message (from \
start_conversation or list_sessions)."
                    },
                    "content": {
                        "type": "string",
                        "minLength": 1,
                        "description": "The follow-up message text."
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["queue", "steer"],
                        "default": "queue",
                        "description": "'queue' appends to the session's prompt \
queue; 'steer' redirects the turn currently in flight."
                    },
                },
                "required": ["session_id", "content"],
            },
        }),
        json!({
            "name": "session_status",
            "description": "Check on a session in ONE call: history, queue, swarm \
board and cost together, so a client can poll a turn without four round trips. \
Each section is either the harness's answer or {\"error\": ...} if that \
particular read failed; a 403 on ANY section refuses the whole call loudly, so \
a partial status is never mistaken for 'everything is fine'.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "The session to inspect."
                    },
                },
                "required": ["session_id"],
            },
        }),
        json!({
            "name": "stop_session",
            "description": "Stop the turn currently running in a session. The \
session itself remains; this cancels the in-flight work.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "The session \
whose running turn should be stopped." },
                },
                "required": ["session_id"],
            },
        }),
        json!({
            "name": "compact_session",
            "description": "Ask the harness to compact a session's context: \
summarize/prune the history so the session keeps working within its context \
budget.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "The session \
to compact." },
                },
                "required": ["session_id"],
            },
        }),
        json!({
            "name": "spawn_subagent",
            "description": "Hand a piece of work to a subagent. HONESTY NOTE: this \
harness exposes NO HTTP route that injects a subagent into an existing session's \
swarm - the swarm board is populated by the harness agent's own invoke_subagent \
tool, and the swarm routes are read/post only. This tool therefore does what the \
API actually allows: it starts a NEW conversation whose task is the subagent's \
work, and returns that session plus the PARENT session's swarm board so the \
caller can see which subagents ARE registered there. It does not modify the \
parent's swarm, and it does not pretend to.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "The PARENT session the work was requested \
from. Used for correlation and to fetch that session's swarm board; the parent's \
swarm is NOT modified."
                    },
                    "role": {
                        "type": "string",
                        "minLength": 1,
                        "description": "The subagent's role, e.g. 'researcher' or \
'reviewer'."
                    },
                    "prompt": {
                        "type": "string",
                        "minLength": 1,
                        "description": "The work the subagent should do."
                    },
                },
                "required": ["session_id", "role", "prompt"],
            },
        }),
        json!({
            "name": "list_models",
            "description": "List the models available to this install (providers \
and their models), as the harness reports them. Pair with select_model to change \
what runs.",
            "inputSchema": { "type": "object", "properties": {} },
        }),
        json!({
            "name": "select_model",
            "description": "Select the model this install will use: activates \
`model` on `provider_id` (the harness's active-provider route). New conversations \
then run on it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "provider_id": {
                        "type": "string",
                        "description": "The provider to activate (see list_models \
or the harness config)."
                    },
                    "model": {
                        "type": "string",
                        "description": "The model to activate on that provider."
                    },
                },
                "required": ["provider_id", "model"],
            },
        }),
        json!({
            "name": "install_cost",
            "description": "The install-wide token and cost ledger: per-session and \
process-lifetime totals, as the harness's cost route reports them.",
            "inputSchema": { "type": "object", "properties": {} },
        }),
        json!({
            "name": "session_cost",
            "description": "One session's token, cost and compaction summary.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "The session \
whose cost should be read." },
                },
                "required": ["session_id"],
            },
        }),
    ]
}

/// The names of every exposed tool, derived from the inventory itself so the
/// "unknown tool" message can never drift from what `tools/list` answers.
fn tool_names() -> Vec<String> {
    tool_definitions()
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

// ------------------------------------------------------------------ server ----

struct McpServer {
    client: HarnessClient,
    /// Whether `initialize` has been seen. Tracked only to warn on stderr:
    /// refusing to serve a client that skipped the handshake would turn a
    /// protocol lapse into a dead server, and none of the methods below are
    /// unsafe without it.
    initialized: bool,
}

impl McpServer {
    /// Consume one stdin line and produce the response frame to write, if any.
    ///
    /// Returns `None` when nothing should be written: a notification, or a
    /// line that is not a JSON-RPC request at all. Mirrors the client side of
    /// this repo (`read_next_json_line` in src/plugins/mcp.rs): a line that is
    /// not a JSON object is skipped, never fatal - shell banners and stray log
    /// lines on stdin must not kill the server.
    async fn handle_line(&mut self, line: &str) -> Option<String> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        if !(trimmed.starts_with('{') && trimmed.ends_with('}')) {
            eprintln!(
                "[harness-mcp] skipping non-JSON line: {}",
                clip(trimmed, 120)
            );
            return None;
        }

        let value: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                // Object-shaped but unparseable. Answer with a parse error
                // rather than guess; the request id is unknown, so it is null
                // per JSON-RPC.
                return Some(rpc_error(
                    Value::Null,
                    PARSE_ERROR,
                    &format!("parse error: {e}"),
                ));
            }
        };
        let Some(obj) = value.as_object() else {
            // Starts with '{' and parsed, so this is an object in practice;
            // the branch keeps the matcher honest for odd shapes anyway.
            return Some(rpc_error(
                Value::Null,
                INVALID_REQUEST,
                "expected a JSON object",
            ));
        };

        let id = obj.get("id").cloned().unwrap_or(Value::Null);
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            if obj.contains_key("result") || obj.contains_key("error") {
                // A response frame from the client. This server never issues
                // requests, so there is nothing to correlate and nothing to
                // answer; staying silent is the graceful reading.
                return None;
            }
            return Some(rpc_error(
                id,
                INVALID_REQUEST,
                "request has no 'method'",
            ));
        };

        // JSON-RPC rule: a frame without an id is a notification and is NEVER
        // answered, known method or not. A tool call delivered as a
        // notification is refused too - running a side effect nobody will read
        // the answer to is worse than dropping it.
        let is_notification = !obj.contains_key("id");
        match method {
            "notifications/initialized" => None,
            _ if is_notification => {
                eprintln!("[harness-mcp] ignoring notification for method '{method}'");
                None
            }
            "initialize" => Some(self.on_initialize(id)),
            "ping" => Some(rpc_result(id, json!({}))),
            "tools/list" => Some(rpc_result(id, json!({ "tools": tool_definitions() }))),
            "tools/call" => Some(self.on_tools_call(obj, id).await),
            other => Some(rpc_error(
                id,
                METHOD_NOT_FOUND,
                &format!("unknown method: '{other}'"),
            )),
        }
    }

    fn on_initialize(&mut self, id: Value) -> String {
        self.initialized = true;
        rpc_result(
            id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": SERVER_NAME,
                    "version": env!("CARGO_PKG_VERSION"),
                },
            }),
        )
    }

    async fn on_tools_call(&self, obj: &serde_json::Map<String, Value>, id: Value) -> String {
        if !self.initialized {
            // Not fatal: some clients probe with tools/call directly.
            // Answering is more useful than refusing, but the lapse is logged.
            eprintln!("[harness-mcp] tools/call arrived before initialize");
        }
        let Some(params) = obj.get("params") else {
            return rpc_error(id, INVALID_PARAMS, "tools/call requires a params object");
        };
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return rpc_error(
                id,
                INVALID_PARAMS,
                "tools/call params require a string 'name'",
            );
        };
        let arguments = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
        if !arguments.is_object() {
            return rpc_error(
                id,
                INVALID_PARAMS,
                "tools/call 'arguments' must be a JSON object",
            );
        }

        match self.dispatch_tool(name, &arguments).await {
            Ok(payload) => rpc_result(
                id,
                json!({
                    "content": [{ "type": "text", "text": render_text(&payload) }],
                    "isError": false,
                }),
            ),
            // The capability refusal is a JSON-RPC-level error on purpose: a
            // client must be able to tell "your key is too small" from "the
            // tool ran and found nothing".
            Err(ToolFailure::Forbidden(api_err)) => rpc_error(
                id,
                CAPABILITY_REFUSED,
                &forbidden_message(&api_err),
            ),
            Err(ToolFailure::Other(msg)) => rpc_result(
                id,
                json!({
                    "content": [{ "type": "text", "text": msg }],
                    "isError": true,
                }),
            ),
        }
    }

    /// Route one tool call to the harness API. Nothing here spawns processes
    /// or touches the filesystem; every effect happens on the harness side,
    /// authorised by the connected key.
    async fn dispatch_tool(&self, name: &str, args: &Value) -> Result<Value, ToolFailure> {
        match name {
            "whoami" => self.client.me().await.map_err(ToolFailure::from_api),
            "list_sessions" => self
                .client
                .list_sessions()
                .await
                .map_err(ToolFailure::from_api),
            "start_conversation" => {
                let task = require_str(args, "task")?;
                self.client
                    .start_conversation(task)
                    .await
                    .map_err(ToolFailure::from_api)
            }
            "send_message" => {
                let session_id = require_str(args, "session_id")?;
                let content = require_str(args, "content")?;
                let mode = optional_enum(args, "mode", &["queue", "steer"], "queue")?;
                self.client
                    .send_message(session_id, content, &mode)
                    .await
                    .map_err(ToolFailure::from_api)
            }
            "session_status" => {
                let session_id = require_str(args, "session_id")?;
                self.session_status(session_id).await
            }
            "stop_session" => {
                let session_id = require_str(args, "session_id")?;
                self.client
                    .stop_session(session_id)
                    .await
                    .map_err(ToolFailure::from_api)
            }
            "compact_session" => {
                let session_id = require_str(args, "session_id")?;
                self.client
                    .compact_session(session_id)
                    .await
                    .map_err(ToolFailure::from_api)
            }
            "spawn_subagent" => self.spawn_subagent(args).await,
            "list_models" => self
                .client
                .list_models()
                .await
                .map_err(ToolFailure::from_api),
            "select_model" => {
                let provider_id = require_str(args, "provider_id")?;
                let model = require_str(args, "model")?;
                self.client
                    .activate_provider(provider_id, Some(model))
                    .await
                    .map_err(ToolFailure::from_api)
            }
            "install_cost" => self
                .client
                .install_cost()
                .await
                .map_err(ToolFailure::from_api),
            "session_cost" => {
                let session_id = require_str(args, "session_id")?;
                self.client
                    .session_cost(session_id)
                    .await
                    .map_err(ToolFailure::from_api)
            }
            other => {
                let available = tool_names().join(", ");
                Err(ToolFailure::Other(format!(
                    "unknown tool '{other}'. Available tools: {available}"
                )))
            }
        }
    }

    /// One call, four reads: history + queue + swarm + cost, so a client can
    /// check on a turn without four round trips. The reads run concurrently;
    /// a 403 on ANY section refuses the whole call, because a status with a
    /// hole the caller cannot distinguish from "empty" is worse than none.
    async fn session_status(&self, session_id: &str) -> Result<Value, ToolFailure> {
        let (history, queue, swarm, cost) = tokio::join!(
            self.client.history(session_id),
            self.client.session_queue(session_id),
            self.client.session_swarm(session_id),
            self.client.session_cost(session_id),
        );
        for part in [&history, &queue, &swarm, &cost] {
            if let Err(ApiError::Status { status: 403, body }) = part {
                return Err(ToolFailure::Forbidden(ApiError::Status {
                    status: 403,
                    body: body.clone(),
                }));
            }
        }
        Ok(json!({
            "session_id": session_id,
            "history": section(&history),
            "queue": section(&queue),
            "swarm": section(&swarm),
            "cost": section(&cost),
        }))
    }

    /// The harness has NO HTTP route that registers a subagent into an
    /// existing session's swarm: `/api/sessions/:id/swarm` is GET (the board),
    /// `/api/sessions/:id/swarm/post` posts messages FROM registered agents,
    /// and spawning is the harness agent's own `invoke_subagent` tool, not an
    /// API surface. So this tool is honest about what the API allows: it
    /// starts a NEW conversation whose task is the subagent's work, carries
    /// the parent session id in the task for correlation, and returns the
    /// parent's swarm board so the caller can see what IS registered there.
    async fn spawn_subagent(&self, args: &Value) -> Result<Value, ToolFailure> {
        let session_id = require_str(args, "session_id")?;
        let role = require_str(args, "role")?;
        let prompt = require_str(args, "prompt")?;

        let task = format!(
            "Subagent work for role '{role}', requested by parent session \
             {session_id}. Complete this task and report the result back to the \
             parent session:\n\n{prompt}"
        );
        let started = self
            .client
            .start_conversation(&task)
            .await
            .map_err(ToolFailure::from_api)?;

        // The parent's board is context, not the payload: if reading it fails,
        // the started conversation is still the answer, and the failure is
        // reported inline rather than discarding work that already happened.
        let parent_swarm = match self.client.session_swarm(session_id).await {
            Ok(board) => board,
            Err(e) => json!({ "error": e.to_string() }),
        };

        Ok(json!({
            "note": "This harness has no HTTP route that injects a subagent into \
                     an existing session's swarm; subagents are registered by the \
                     harness agent's own invoke_subagent tool. This tool started a \
                     NEW conversation carrying the subagent's task instead. The \
                     parent session's swarm board is included so the caller can \
                     see the subagents that ARE registered there.",
            "started_conversation": started,
            "parent_session_id": session_id,
            "parent_swarm": parent_swarm,
        }))
    }
}

// ----------------------------------------------------------------- helpers ----

fn require_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolFailure> {
    match args.get(key).and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => Ok(s),
        Some(_) => Err(ToolFailure::Other(format!(
            "argument '{key}' must be a non-empty string"
        ))),
        None => Err(ToolFailure::Other(format!(
            "missing required argument '{key}'"
        ))),
    }
}

fn optional_enum(
    args: &Value,
    key: &str,
    allowed: &[&str],
    default: &str,
) -> Result<String, ToolFailure> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default.to_string()),
        Some(v) => match v.as_str() {
            Some(s) if allowed.contains(&s) => Ok(s.to_string()),
            Some(s) => {
                let list = allowed.join(" | ");
                Err(ToolFailure::Other(format!(
                    "argument '{key}' must be one of {list}, got '{s}'"
                )))
            }
            None => Err(ToolFailure::Other(format!(
                "argument '{key}' must be a string"
            ))),
        },
    }
}

/// One section of a `session_status` answer: the harness's value, or an
/// explicit error object. Never a silent null - a caller polling a turn has
/// to be able to tell "empty" from "this read failed".
fn section(result: &Result<Value, ApiError>) -> Value {
    match result {
        Ok(v) => v.clone(),
        Err(e) => json!({ "error": e.to_string() }),
    }
}

fn render_text(payload: &Value) -> String {
    // Pretty JSON: MCP clients render text content to a model, and a compact
    // blob of a session history is much harder for a model to read.
    serde_json::to_string_pretty(payload).unwrap_or_else(|_| payload.to_string())
}

fn clip(raw: &str, max_chars: usize) -> String {
    let mut out: String = raw.chars().take(max_chars).collect();
    if raw.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// Refuse a command line this server cannot honour, in the shape every binary
/// in this crate shares: what is wrong, then the one command that fixes it.
fn refuse(problem: &str, fix: &str) -> ! {
    eprintln!("harness-mcp: {problem}");
    eprintln!("  {fix}");
    std::process::exit(2);
}

/// Plain Levenshtein distance over chars. Flags are short, so the table is tiny.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitute = prev[j] + usize::from(ca != cb);
            cur[j + 1] = substitute.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// The argument this binary knows that is closest to `raw`, so an unknown-flag
/// error names the fix and not only the mistake. Past two edits it is noise.
fn suggest_flag(raw: &str) -> Option<&'static str> {
    const KNOWN: &[&str] = &["--version", "-V", "--help", "-h"];
    let raw = raw.trim_start_matches('-');
    KNOWN
        .iter()
        .map(|known| (*known, edit_distance(raw, known.trim_start_matches('-'))))
        .filter(|(_, distance)| *distance <= 2)
        .min_by_key(|(_, distance)| *distance)
        .map(|(known, _)| known)
}

/// The one argument check this server has: `--help`/`--version` are answered
/// before it runs, so anything left is a mistake. Returns (problem, fix).
fn reject_unknown_args(args: &[String]) -> Result<(), (String, String)> {
    let Some(arg) = args.first() else {
        return Ok(());
    };
    if arg.starts_with('-') {
        let fix = match suggest_flag(arg) {
            Some(known) => format!(
                "did you mean '{known}'? Run `harness-mcp --help` for what this server accepts"
            ),
            None => "run `harness-mcp --help` for what this server accepts".to_string(),
        };
        return Err((format!("unknown option '{arg}'"), fix));
    }
    Err((
        format!("unexpected argument '{arg}'"),
        "this server takes no arguments; configuration is environment-only (see `harness-mcp --help`)"
            .to_string(),
    ))
}

// -------------------------------------------------------------------- main ----

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("harness-mcp {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        let version = env!("CARGO_PKG_VERSION");
        let default_url = deepseek_harness_rs::api::DEFAULT_BASE;
        println!(
            "harness-mcp {version} - MCP server (stdio) for driving this harness\n\n\
             The server reads JSON-RPC 2.0 frames, one per line, from stdin and\n\
             writes JSON-RPC frames to stdout. All diagnostics go to stderr.\n\n\
             CONFIGURATION (environment only - never argv, because Windows\n\
             process listings expose command lines to every user):\n\
             \x20 HARNESS_MCP_URL    Harness base URL (default: {default_url})\n\
             \x20 HARNESS_MCP_TOKEN  Scoped API key. REQUIRED - the server\n\
             \x20                    refuses to start without it, because a\n\
             \x20                    credential-less loopback caller is a full\n\
             \x20                    admin on the harness and this server must\n\
             \x20                    never become an unauthenticated admin door.\n\
             \x20 Mint a key with POST /api/auth/keys (HarnessClient::create_api_key).\n\n\
             OPTIONS:\n\
             \x20 --version, -V  Print version and exit\n\
             \x20 --help, -h     Print this help and exit\n\
             \x20 No other arguments are accepted: configuration is environment-only.\n"
        );
        return;
    }

    // Anything else on the command line is a mistake: this server configures
    // itself from the environment, and a flag that is silently ignored is a
    // setting the operator believes took effect when it did not.
    if let Err((problem, fix)) = reject_unknown_args(&args) {
        refuse(&problem, &fix);
    }

    let config = match ServerConfig::from_env() {
        Ok(c) => c,
        Err(problem) => {
            // Refuse, loudly, and exit non-zero so a supervisor (Claude
            // Desktop, Cursor, a shell) sees the failure instead of a server
            // that starts and then answers nothing.
            eprintln!("harness-mcp: {problem}");
            std::process::exit(2);
        }
    };

    let client = match HarnessClient::new(config.base_url.clone()) {
        Ok(c) => c.with_token(Some(config.token.clone())),
        Err(e) => {
            eprintln!("harness-mcp: cannot build the HTTP client: {e}");
            std::process::exit(2);
        }
    };

    // Diagnostics on stderr only: stdout is the JSON-RPC channel and must
    // stay clean. The token is never printed.
    eprintln!(
        "harness-mcp: serving JSON-RPC 2.0 on stdio; harness at {} \
         (credentials from the environment, never argv)",
        client.base_url()
    );

    // The runtime drives the harness HTTP calls that tool handlers await.
    // The loop below is plain blocking stdio: tokio's `io-std` feature is not
    // enabled in this crate, and for a stdio server blocking reads are the
    // right shape anyway - one request at a time, frames answered in order.
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("harness-mcp: cannot start the async runtime: {e}");
            std::process::exit(2);
        }
    };

    let mut server = McpServer {
        client,
        initialized: false,
    };
    let stdin = std::io::stdin();
    // `BufRead::lines` consumes its reader, so the lock is moved into the
    // iterator; `stdin` must outlive it, which it does (same scope).
    let mut lines = stdin.lock().lines();
    let mut stdout = std::io::stdout();

    loop {
        let line = match lines.next() {
            Some(Ok(l)) => l,
            None => break, // stdin closed: the client went away.
            Some(Err(e)) => {
                eprintln!("harness-mcp: stdin read failed: {e}");
                break;
            }
        };
        let Some(frame) = runtime.block_on(server.handle_line(&line)) else {
            continue;
        };
        // std::io::Result has a real `and_then`; the write sequence is small
        // enough that a combinator chain reads clearer than three awaits.
        let write = stdout
            .write_all(frame.as_bytes())
            .and_then(|_| stdout.write_all(b"\n"))
            .and_then(|_| stdout.flush());
        if let Err(e) = write {
            eprintln!("harness-mcp: stdout write failed (client gone?): {e}");
            break;
        }
    }
}

// ------------------------------------------------------------------- tests ----

#[cfg(test)]
mod tests {
    use super::*;

    /// A server that will never talk to a real harness: the base URL points at
    /// a closed port and no test below triggers a request. `HarnessClient::new`
    /// only builds the reqwest client; nothing touches the network until a
    /// method is awaited, and none of the tested paths await one.
    fn test_server() -> McpServer {
        let client = HarnessClient::new("http://127.0.0.1:9")
            .expect("building a client for a fixed URL cannot fail")
            .with_token(Some("test-key".to_string()));
        McpServer {
            client,
            initialized: false,
        }
    }

    fn parse(frame: &str) -> Value {
        serde_json::from_str(frame).expect("every frame on stdout must be valid JSON")
    }

    #[tokio::test]
    async fn initialize_produces_a_wellformed_response() {
        let mut server = test_server();
        let frame = server
            .handle_line(
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"0"}}}"#,
            )
            .await
            .expect("initialize is a request: it must be answered");
        let value = parse(&frame);
        assert_eq!(
            value["jsonrpc"].as_str(),
            Some("2.0"),
            "every frame carries the protocol version: {}",
            value
        );
        assert_eq!(
            value["id"].as_i64(),
            Some(1),
            "the response must correlate with the request id: {}",
            value
        );
        let result = &value["result"];
        assert_eq!(
            result["protocolVersion"].as_str(),
            Some(PROTOCOL_VERSION),
            "the negotiated version must match what this server speaks: {}",
            result
        );
        assert!(
            result["capabilities"]["tools"].is_object(),
            "the tools capability must be advertised, or no client will call tools: {}",
            result
        );
        assert_eq!(
            result["serverInfo"]["name"].as_str(),
            Some(SERVER_NAME),
            "serverInfo must identify this server: {}",
            result
        );
        assert!(
            result["serverInfo"]["version"].is_string(),
            "serverInfo must carry a version: {}",
            result
        );
    }

    #[tokio::test]
    async fn non_json_lines_are_skipped_not_fatal() {
        let mut server = test_server();
        assert!(
            server.handle_line("hello, this is not json").await.is_none(),
            "a banner on stdin must be skipped, not answered and not fatal"
        );
        assert!(
            server.handle_line("").await.is_none(),
            "an empty line must be skipped"
        );
        assert!(
            server.handle_line("[1,2,3]").await.is_none(),
            "a JSON array (batch shape) is not a request frame for this server"
        );
        // The server is still healthy afterwards: a real request still works.
        let frame = server
            .handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#)
            .await
            .expect("ping after garbage must still be answered");
        let value = parse(&frame);
        assert_eq!(
            value.get("result"),
            Some(&json!({})),
            "ping answers an empty result: {}",
            value
        );
    }

    #[tokio::test]
    async fn object_shaped_garbage_yields_a_parse_error_not_a_crash() {
        let mut server = test_server();
        let frame = server
            .handle_line(r#"{"method": }"#)
            .await
            .expect("an object-shaped line that fails to parse must be answered with an error");
        let value = parse(&frame);
        assert_eq!(
            value["error"]["code"].as_i64(),
            Some(PARSE_ERROR),
            "unparseable input is a parse error: {}",
            value
        );
        assert!(
            value["id"].is_null(),
            "the request id is unknown, so it stays null per JSON-RPC: {}",
            value
        );
    }

    #[tokio::test]
    async fn tools_list_returns_every_tool_with_a_name_description_and_schema() {
        let mut server = test_server();
        let frame = server
            .handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}"#)
            .await
            .expect("tools/list is a request: it must be answered");
        let value = parse(&frame);
        let tools = value["result"]["tools"]
            .as_array()
            .expect("tools/list must answer with a tools array");

        let expected = [
            "whoami",
            "list_sessions",
            "start_conversation",
            "send_message",
            "session_status",
            "stop_session",
            "compact_session",
            "spawn_subagent",
            "list_models",
            "select_model",
            "install_cost",
            "session_cost",
        ];
        let seen: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        for name in expected {
            assert!(
                seen.contains(&name),
                "the tool inventory must expose '{name}', or a client cannot use it: {seen:?}"
            );
        }
        assert_eq!(
            seen.len(),
            expected.len(),
            "no unexpected extra tools should appear: {seen:?}"
        );
        for tool in tools {
            assert!(
                tool["name"].as_str().is_some(),
                "every tool needs a name: {tool}"
            );
            assert!(
                !tool["description"]
                    .as_str()
                    .unwrap_or("")
                    .trim()
                    .is_empty(),
                "every tool needs a description - clients render it to the model: {tool}"
            );
            assert!(
                tool["inputSchema"].is_object(),
                "every tool needs an inputSchema object: {tool}"
            );
            assert_eq!(
                tool["inputSchema"]["type"].as_str(),
                Some("object"),
                "inputSchema must declare an object type: {tool}"
            );
        }
    }

    #[test]
    fn missing_or_blank_token_refuses_to_start() {
        // No credential at all: the refusal is the whole security property of
        // this binary, so it is tested at the resolution seam rather than by
        // mutating the process environment (global state, races across tests).
        let problem = ServerConfig::resolve(None, None)
            .expect_err("no credential must NOT start the server");
        assert!(
            problem.contains("HARNESS_MCP_TOKEN"),
            "the refusal must name the variable to set: {}",
            problem
        );
        assert!(
            problem.contains("API KEY") || problem.contains("scoped"),
            "the refusal must explain that a scoped API key is required: {}",
            problem
        );
        assert!(
            problem.contains("loopback") || problem.contains("admin"),
            "the refusal must explain the admin-door trap it is closing: {}",
            problem
        );

        let blank = ServerConfig::resolve(None, Some("   ".to_string()));
        assert!(
            blank.is_err(),
            "a whitespace token is not a credential and must not start the server: {:?}",
            blank
        );

        let ok = ServerConfig::resolve(None, Some("key-123".to_string()))
            .expect("a token must start the server");
        assert_eq!(ok.token, "key-123", "the token is taken as given");
        assert_eq!(
            ok.base_url,
            deepseek_harness_rs::api::DEFAULT_BASE,
            "the URL defaults to the loopback harness"
        );

        let custom = ServerConfig::resolve(
            Some("http://127.0.0.1:5000/".to_string()),
            Some("k".to_string()),
        )
        .expect("a token plus a URL must start the server");
        assert_eq!(
            custom.base_url, "http://127.0.0.1:5000",
            "a trailing slash is normalized away"
        );
    }

    #[tokio::test]
    async fn unknown_method_yields_minus_32601() {
        let mut server = test_server();
        let frame = server
            .handle_line(r#"{"jsonrpc":"2.0","id":42,"method":"resources/list"}"#)
            .await
            .expect("an unknown method is a request: it must be answered with an error");
        let value = parse(&frame);
        assert_eq!(
            value["error"]["code"].as_i64(),
            Some(METHOD_NOT_FOUND),
            "an unknown method must be a method-not-found error: {}",
            value
        );
        assert_eq!(
            value["id"].as_i64(),
            Some(42),
            "the error must correlate with the request: {}",
            value
        );
    }

    #[tokio::test]
    async fn tools_call_with_unknown_tool_yields_an_error_result_not_a_panic() {
        let mut server = test_server();
        let frame = server
            .handle_line(
                r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"rm_dash_rf","arguments":{}}}"#,
            )
            .await
            .expect("an unknown tool is answered, not panicked on");
        let value = parse(&frame);
        assert!(
            value.get("result").is_some(),
            "an unknown tool is an error RESULT in the tools/call shape: {}",
            value
        );
        assert_eq!(
            value["result"]["isError"].as_bool(),
            Some(true),
            "the result must be flagged as an error: {}",
            value
        );
        let text = value["result"]["content"][0]["text"]
            .as_str()
            .expect("the error result carries a text explanation");
        assert!(
            text.contains("unknown tool"),
            "the message must say what went wrong: {}",
            text
        );
        assert!(
            text.contains("start_conversation"),
            "the message should point the client at the real inventory: {}",
            text
        );
    }

    #[tokio::test]
    async fn notifications_get_no_response() {
        let mut server = test_server();
        assert!(
            server
                .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .await
                .is_none(),
            "the initialized notification must never be answered"
        );
        // A tool call delivered as a notification (no id) must not run: a
        // side effect nobody will read the answer to is worse than dropping it.
        assert!(
            server
                .handle_line(
                    r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"whoami"}}"#
                )
                .await
                .is_none(),
            "a notification must never be answered, even for tools/call"
        );
    }

    #[tokio::test]
    async fn a_json_object_that_is_not_a_request_is_refused_gracefully() {
        let mut server = test_server();
        assert!(
            server
                .handle_line(r#"{"jsonrpc":"2.0","id":9,"result":{}}"#)
                .await
                .is_none(),
            "a response frame from the client is ignored, not answered: we never issue requests"
        );
        let frame = server
            .handle_line(r#"{"jsonrpc":"2.0","id":10}"#)
            .await
            .expect("an object with neither method nor result must be answered with an error");
        let value = parse(&frame);
        assert_eq!(
            value["error"]["code"].as_i64(),
            Some(INVALID_REQUEST),
            "a frame that is not a request is an invalid request: {}",
            value
        );
    }

    #[test]
    fn a_403_maps_to_a_jsonrpc_error_saying_the_key_lacks_the_capability() {
        let err = ApiError::Status {
            status: 403,
            body: "capability 'sessions.spawn' required".to_string(),
        };
        let failure = ToolFailure::from_api(err);
        assert!(
            matches!(failure, ToolFailure::Forbidden(_)),
            "403 must be the capability-refused variant, not a generic error: {:?}",
            failure
        );

        // And the frame a client actually sees says WHOSE fault it is.
        let frame = rpc_error(
            Value::from(6),
            CAPABILITY_REFUSED,
            &forbidden_message(&ApiError::Status {
                status: 403,
                body: "capability 'sessions.spawn' required".to_string(),
            }),
        );
        let value = parse(&frame);
        assert_eq!(
            value["error"]["code"].as_i64(),
            Some(CAPABILITY_REFUSED),
            "the refusal uses the reserved server-error band: {}",
            value
        );
        let msg = value["error"]["message"]
            .as_str()
            .expect("the error carries a message");
        assert!(
            msg.contains("capability"),
            "the message must say the key lacks the capability: {}",
            msg
        );
        assert!(
            msg.contains("HARNESS_MCP_TOKEN"),
            "the message must name the credential to fix: {}",
            msg
        );
    }

    #[test]
    fn unknown_arguments_are_refused_with_a_suggestion() {
        let typo = vec!["--verison".to_string()];
        let (problem, fix) = reject_unknown_args(&typo).expect_err("a typo is refused");
        assert!(problem.contains("--verison"), "{problem}");
        assert!(fix.contains("--version"), "{fix}");

        let stray = vec!["stdio".to_string()];
        let (problem, fix) = reject_unknown_args(&stray).expect_err("a stray word is refused");
        assert!(problem.contains("stdio"), "{problem}");
        assert!(fix.contains("environment-only"), "{fix}");

        assert!(reject_unknown_args(&[]).is_ok(), "no arguments is the normal launch");
    }

    #[test]
    fn other_api_errors_are_not_mistaken_for_capability_refusals() {
        let transport = ToolFailure::from_api(ApiError::Transport("connection refused".into()));
        assert!(
            matches!(transport, ToolFailure::Other(_)),
            "a transport failure is an ordinary tool error, not a key problem: {:?}",
            transport
        );
        let other_status = ToolFailure::from_api(ApiError::Status {
            status: 404,
            body: "no such session".to_string(),
        });
        assert!(
            matches!(other_status, ToolFailure::Other(_)),
            "only 403 means 'the key is too small': {:?}",
            other_status
        );
    }

    #[test]
    fn argument_validation_rejects_missing_and_wrong_types() {
        // Each argument is bound to a name before it is read, because `require_str`
    // borrows from the value: passing `&json!({ ... })` directly borrows from a
    // temporary that dies at the end of the statement.
    let empty = json!({});
    let missing = require_str(&empty, "session_id");
    assert!(
        missing.is_err(),
        "a missing required argument must be refused, not sent as empty: {:?}",
        missing
    );
    let wrong = json!({ "session_id": 7 });
    let wrong_type = require_str(&wrong, "session_id");
    assert!(
        wrong_type.is_err(),
        "a non-string argument must be refused: {:?}",
        wrong_type
    );
    let good = json!({ "session_id": "abc" });
    let ok = require_str(&good, "session_id");
    assert_eq!(ok.expect("a present string is accepted"), "abc");

    let no_mode = json!({});
    let mode = optional_enum(&no_mode, "mode", &["queue", "steer"], "queue");
    assert_eq!(
        mode.expect("the default applies when mode is absent"),
        "queue"
    );
    let teleport = json!({ "mode": "teleport" });
    let bad_mode = optional_enum(&teleport, "mode", &["queue", "steer"], "queue");
    assert!(
        bad_mode.is_err(),
        "an enum value outside the allowed set must be refused: {:?}",
        bad_mode
    );
    }
}
