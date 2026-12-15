pub mod handlers;
pub mod link_preview;
pub mod security;

use axum::{
    body::Body,
    extract::DefaultBodyLimit,
    http::header,
    middleware,
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post},
    Router,
};
use tower_http::compression::CompressionLayer;

use std::sync::Arc;

use crate::state::AppState;
use security::HttpSecurity;

/// Rewrite the residual `text/plain` error responses into the app's one shape.
///
/// The middleware rejections in [`security`] used to answer `text/plain`, and so
/// does axum's `Json` extractor: a malformed body on `POST /api/providers/active`
/// is a 400 whose body reads "Failed to parse the request body as JSON: ..." with
/// `content-type: text/plain`, so a client doing `JSON.parse` on the response
/// throws instead of reading the message. An extractor's rejection is not
/// reachable from inside a handler, so the envelope is applied here instead
/// (round-11 architecture finding #3).
///
/// Only 4xx/5xx `text/plain` bodies are touched, and only after buffering them:
/// a successful response, an SSE stream and a binary download are passed through
/// byte-for-byte.
async fn json_error_envelope(resp: Response) -> Response {
    let status = resp.status();
    if !status.is_client_error() && !status.is_server_error() {
        return resp;
    }
    let is_plain = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.starts_with("text/plain"))
        .unwrap_or(false);
    if !is_plain {
        return resp;
    }
    let (parts, body) = resp.into_parts();
    let bytes = match axum::body::to_bytes(body, 64 * 1024).await {
        Ok(b) => b,
        Err(_) => return Response::from_parts(parts, Body::empty()),
    };
    let raw = String::from_utf8_lossy(&bytes).trim().to_string();
    let message = if raw.is_empty() {
        status
            .canonical_reason()
            .unwrap_or("Request failed")
            .to_string()
    } else {
        raw
    };
    handlers::ApiError::from((status, message)).into_response()
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        // Embedded UI assets
        .route("/", get(handlers::get_index))
        .route("/static/style.css", get(handlers::get_style))
        .route("/static/app.js", get(handlers::get_script))
        // Accounts: login and setup are public by design (see `route_capability`),
        // everything after them is gated by the middleware.
        .route("/api/auth/setup", get(handlers::auth_needs_setup).post(handlers::auth_setup))
        .route("/api/auth/login", post(handlers::auth_login))
        // The owner code: redeem it for an owner session, read it back on the
        // machine that generated it, and generate a new one.
        .route("/api/auth/owner", post(handlers::auth_owner))
        .route("/api/auth/owner-code", get(handlers::auth_owner_code))
        .route("/api/auth/owner-code/generate", post(handlers::auth_owner_generate))
        .route("/api/auth/logout", post(handlers::auth_logout))
        .route("/api/auth/me", get(handlers::auth_me))
        .route("/api/auth/password", post(handlers::change_own_password))
        // Scoped per-account API keys: a key holds exactly the capabilities it
        // was minted with, capped to the account that minted it.
        .route("/api/auth/keys", get(handlers::list_api_keys).post(handlers::create_api_key))
        .route("/api/auth/keys/:id/revoke", post(handlers::revoke_api_key))
        // Scoped invitations: a bounded grant minted by an account that already
        // holds the authority it hands out, spendable from anywhere the install
        // is reachable, with an explicit use limit. NOT the owner code, which is
        // standing local ownership, loopback-only and single-use.
        .route("/api/auth/reference-tokens", get(handlers::list_reference_tokens).post(handlers::mint_reference_token))
        .route("/api/auth/reference-tokens/:id/revoke", post(handlers::revoke_reference_token))
        .route("/api/auth/reference", post(handlers::redeem_reference_token))
        .route("/api/accounts", get(handlers::list_accounts).post(handlers::create_account))
        .route(
            "/api/accounts/:id",
            post(handlers::update_account).delete(handlers::delete_account),
        )
        // A provider that belongs to ONE account, with the install-wide one in
        // `custom_providers` as the fallback. Gated at `ManageAccounts` by the
        // `/api/accounts/` prefix arm in `route_capability`, which is where the
        // other account routes are gated - so an operator may set ANOTHER
        // account's provider, which is the point of a pre-configured shared
        // fallback being owner-managed.
        //
        // `GET` returns NO KEY FIELD AT ALL (see `get_account_provider` for why
        // a redacted value is worse than an absent one), which is also why
        // `POST` requires a fresh key in the body every time.
        .route(
            "/api/accounts/:id/provider",
            get(handlers::get_account_provider)
                .post(handlers::set_account_provider)
                .delete(handlers::delete_account_provider),
        )
        // The audit trail is admin-only: it names which accounts changed what, so
        // it is itself sensitive.
        .route("/api/audit", get(handlers::list_audit))
        // API routes
        .route("/api/sessions", get(handlers::list_sessions).post(handlers::create_session))
        .route("/api/sessions/create", post(handlers::create_idle_conversation))
        .route(
            "/api/sessions/:id",
            patch(handlers::update_session_meta_handler).delete(handlers::delete_session_handler),
        )
        .route("/api/sessions/:id/events", get(handlers::stream_session_events))
        .route("/api/sessions/:id/history", get(handlers::get_session_history))
        .route("/api/sessions/:id/stop", post(handlers::stop_session))
        .route("/api/sessions/:id/continue", post(handlers::continue_session_turn))
        .route("/api/sessions/:id/compact", post(handlers::compact_session))
        .route("/api/sessions/:id/message", post(handlers::send_session_message))
        .route("/api/sessions/:id/modify-mode", post(handlers::set_modify_mode))
        .route(
            "/api/sessions/:id/mode-switch/:request_id/decision",
            post(handlers::decide_mode_switch),
        )
        .route("/api/sessions/:id/queue", get(handlers::get_session_queue))
        .route("/api/sessions/:id/queue/:queue_id", delete(handlers::delete_queued_prompt))
        .route("/api/sessions/:id/queue/:queue_id/steer", post(handlers::steer_queued_prompt))
        .route("/api/sessions/:id/undo", post(handlers::undo_session_turn))
        .route("/api/sessions/:id/fork", post(handlers::fork_session))
        .route("/api/sessions/:id/swarm", get(handlers::get_session_swarm))
        .route("/api/sessions/:id/swarm/post", post(handlers::post_session_swarm))
    .route("/api/sessions/:id/context", get(handlers::get_session_context))
        .route("/api/sessions/:id/subagents/:sub_id/stop", post(handlers::stop_subagent))
        // One worker's sub-conversation: read-only, View capability.
        .route(
            "/api/sessions/:id/subagents/:sub_id",
            get(handlers::get_subagent_conversation),
        )
        .route("/api/artifacts/*path", get(handlers::get_artifact))
        .route("/api/workspace/tree", get(handlers::get_workspace_tree))
        .route("/api/workspace/file", get(handlers::get_workspace_file))
        .route(
            "/api/workspace/github-link",
            get(handlers::get_workspace_github_link),
        )
        // A link clicked in a message is fetched server-side and shown in the
        // inspector pane: the harness needs the page text to have somewhere to
        // put it, and the handler owns the host policy (see `link_preview`).
        .route("/api/link/preview", get(handlers::get_link_preview))
        .route("/api/skills", get(handlers::list_skills).post(handlers::save_skill))
        .route("/api/skills/route", post(handlers::route_skills_dry_run))
        .route("/api/skills/:name/toggle", post(handlers::toggle_skill))
        .route("/api/skills/:name", delete(handlers::delete_skill))
        .route("/api/filesystem/browse", get(handlers::browse_filesystem))
        .route("/api/filesystem/mkdir", post(handlers::create_directory))
        .route("/api/filesystem/rename", post(handlers::rename_path))
        .route("/api/filesystem/delete", post(handlers::delete_path))
        .route("/api/permissions/:perm_id/decision", post(handlers::decide_permission))
        .route("/api/metrics", get(handlers::get_metrics))
        // The live child-process view, and the one action on it. The registry
        // sits on AppState, so this answers for the shells the agent actually
        // spawned - not a second, guessed list.
        .route("/api/processes", get(handlers::get_processes))
        .route("/api/processes/:id/stop", post(handlers::stop_process))
        .route("/api/ui/tokens", get(handlers::get_ui_tokens))
        // Cost visibility (wave 8I): the per-session and install-wide token,
        // cache and compaction aggregate that used to exist only as a stream
        // event, plus the reporting half of a cost ceiling. Read-only, over
        // state that already exists.
        .route("/api/cost", get(handlers::get_cost))
        .route("/api/sessions/:id/cost", get(handlers::get_session_cost))
        .route("/api/config", get(handlers::get_config).post(handlers::update_config))
        .route("/api/themes", get(handlers::list_themes))
        .route("/api/themes/validate", post(handlers::validate_theme))
        .route("/api/db/optimize", post(handlers::db_optimize))
        .route("/api/update/check", get(handlers::check_update))
        .route("/api/update/status", get(handlers::update_status_handler))
        .route("/api/update/apply", post(handlers::apply_update))
        .route("/api/security/status", get(handlers::security_status))
        .route("/api/security/token", post(handlers::rotate_auth_token))
        .route("/api/permissions", get(handlers::list_pending_permissions))
        .route(
            "/api/security/permissions",
            get(handlers::list_effective_policies).post(handlers::update_permissions),
        )
        .route("/api/security/update-pin", post(handlers::update_pin))
        .route(
            "/api/security/privileged-shell",
            post(handlers::set_privileged_shell),
        )
        .route("/api/onboarding", get(handlers::onboarding_state))
        .route(
            "/api/onboarding/complete",
            post(handlers::complete_onboarding),
        )
        .route(
            "/api/automations",
            get(handlers::list_automations).post(handlers::save_automation),
        )
        .route("/api/automation/logs", get(handlers::automation_logs_handler))
        .route(
            "/api/automations/:id",
            patch(handlers::update_automation_handler).delete(handlers::delete_automation),
        )
        .route("/api/automations/:id/logs", get(handlers::automation_logs_for_handler))
        .route("/api/automations/:id/run", post(handlers::run_automation_now))
        .route("/api/automations/:id/stop", post(handlers::stop_automation_handler))
        .route("/api/models/remote", get(handlers::list_remote_models).post(handlers::list_remote_models_post))
        .route("/api/models/all", get(handlers::list_all_provider_models))
        .route("/api/models/reasoning", get(handlers::get_model_reasoning))
        .route("/api/models/capabilities", get(handlers::get_model_capabilities))
        .route("/api/tools", get(handlers::list_tools).post(handlers::create_custom_tool))
        .route("/api/tools/:name", delete(handlers::delete_custom_tool_handler))
        .route("/api/tools/:name/validate", post(handlers::validate_tool_args))
        .route("/api/mcp", get(handlers::list_mcp_servers).post(handlers::save_mcp_server))
        .route("/api/mcp/:id", delete(handlers::delete_mcp_server))
        .route("/api/mcp/:id/test", post(handlers::test_mcp_server_endpoint))
        .route("/api/search/test", post(handlers::test_search))
        .route("/api/providers/active", post(handlers::activate_provider))
        .route("/api/providers/presets", get(handlers::list_provider_presets))
        .route("/api/providers/test", post(handlers::test_provider_connection))
        .route(
            "/api/providers",
            get(handlers::list_providers).post(handlers::add_provider),
        )
        .route(
            "/api/providers/:id",
            get(handlers::get_provider)
                .patch(handlers::update_provider)
                .delete(handlers::delete_provider),
        )
        // The standing objective, read and written on its own (wave 12).
        //
        // It is ONE sentence in the config and it is injected into every turn, so
        // it gets its own resource rather than hiding in a whole-config snapshot -
        // the same reasoning the provider routes follow.
        .route("/api/goal", get(handlers::get_goal).post(handlers::set_goal))
        // Subagent DEFINITIONS (wave 8F) - not the live subagents of a session,
        // which live under `/api/sessions/:id/subagents/...`. Persisted in
        // `HarnessConfig.orchestrator.subagent_profiles`, which is the store
        // the spawn path already reads, so a definition is spawnable by name
        // on the next turn.
        .route(
            "/api/subagents",
            get(handlers::list_subagents).post(handlers::save_subagent),
        )
        .route("/api/subagents/:id", delete(handlers::delete_subagent))
        .route("/api/projects", get(handlers::list_projects).post(handlers::save_project))
        .route("/api/projects/:id/active", post(handlers::set_active_project))
        .route("/api/projects/:id/defaults", patch(handlers::update_project_defaults))
        .route("/api/projects/:id", delete(handlers::delete_project))
        // Client Server-Directory & Remote Execution Server APIs
        .route("/api/servers", get(handlers::list_servers).post(handlers::save_server))
        .route("/api/servers/:id", delete(handlers::delete_server))
        .route("/api/servers/:id/active", post(handlers::set_active_server))
        .route("/api/servers/:id/health", get(handlers::check_server_health))
        .route("/api/server/info", get(handlers::server_info))
        .route("/api/server/runs", post(handlers::start_server_run))
        .route("/api/server/runs/:run_id/events", get(handlers::stream_server_run_events))
        .route("/api/server/runs/:run_id/stop", post(handlers::stop_server_run))
        .route("/api/server/runs/:run_id/steer", post(handlers::steer_server_run))
        // High efficiency layers & 32MB attachment upload allowance.
        // No permissive CORS: the UI is same-origin, so cross-origin reads are denied.
        .layer(DefaultBodyLimit::max(32 * 1024 * 1024))
        .layer(CompressionLayer::new())
        .layer(middleware::from_fn_with_state(
            security_for(&state),
            security::security_middleware,
        ))
        .layer(middleware::from_fn(security::security_headers))
        // Body-less 404/405 finish the one-error-shape work: axum's defaults
        // answer both with an empty body, so the client's
        // `err.error || 'HTTP ' + status` had nothing to fall back to.
        .method_not_allowed_fallback(handlers::method_not_allowed)
        .fallback(handlers::route_not_found)
        // Outermost, so it sees the final body. The `Json` extractor's rejection
        // is not reachable from a handler, and axum renders it as `text/plain`
        // (round-11 architecture finding #3).
        .layer(middleware::map_response(json_error_envelope))
        .with_state(state)
}

/// Pure Execution Server Router (no Web UI / client history DB endpoints — tools & runs only).
pub fn build_server_router(state: AppState) -> Router {
    Router::new()
        .route("/api/server/info", get(handlers::server_info))
        // The one place an operator most needs the posture summary: a headless
        // execution server has no UI, so these were 404ing there while the round-9
        // commit that added them claimed both routers had them.
        .route("/api/security/status", get(handlers::security_status))
        .route("/api/permissions", get(handlers::list_pending_permissions))
        .route("/api/server/runs", post(handlers::start_server_run))
        .route("/api/server/runs/:run_id/events", get(handlers::stream_server_run_events))
        .route("/api/server/runs/:run_id/stop", post(handlers::stop_server_run))
        .route("/api/server/runs/:run_id/steer", post(handlers::steer_server_run))
        .route("/api/permissions/:perm_id/decision", post(handlers::decide_permission))
        .route("/api/tools", get(handlers::list_tools).post(handlers::create_custom_tool))
        .route("/api/tools/:name", delete(handlers::delete_custom_tool_handler))
        .route("/api/tools/:name/validate", post(handlers::validate_tool_args))
        .route("/api/workspace/tree", get(handlers::get_workspace_tree))
        .route("/api/workspace/file", get(handlers::get_workspace_file))
        .route(
            "/api/workspace/github-link",
            get(handlers::get_workspace_github_link),
        )
        .route("/api/filesystem/browse", get(handlers::browse_filesystem))
        .route("/api/filesystem/mkdir", post(handlers::create_directory))
        .route("/api/filesystem/rename", post(handlers::rename_path))
        .route("/api/filesystem/delete", post(handlers::delete_path))
        .route("/api/metrics", get(handlers::get_metrics))
        .route("/api/processes", get(handlers::get_processes))
        .route("/api/processes/:id/stop", post(handlers::stop_process))
        .route("/api/ui/tokens", get(handlers::get_ui_tokens))
        // Cost visibility (wave 8I), on the headless router too: an execution
        // server has no UI, so a run's spend would otherwise be invisible.
        .route("/api/cost", get(handlers::get_cost))
        .route("/api/sessions/:id/cost", get(handlers::get_session_cost))
        .layer(DefaultBodyLimit::max(32 * 1024 * 1024))
        .layer(CompressionLayer::new())
        .layer(middleware::from_fn_with_state(
            security_for(&state),
            security::security_middleware,
        ))
        .layer(middleware::from_fn(security::security_headers))
        // Body-less 404/405 finish the one-error-shape work: axum's defaults
        // answer both with an empty body, so the client's
        // `err.error || 'HTTP ' + status` had nothing to fall back to.
        .method_not_allowed_fallback(handlers::method_not_allowed)
        .fallback(handlers::route_not_found)
        // Outermost, so it sees the final body. The `Json` extractor's rejection
        // is not reachable from a handler, and axum renders it as `text/plain`
        // (round-11 architecture finding #3).
        .layer(middleware::map_response(json_error_envelope))
        .with_state(state)
}

/// Derive HTTP security settings from the live config + bind host.
///
/// The auth token is re-read **per request** (see
/// [`security::HttpSecurity::with_live_token`]): a rotation through
/// `POST /api/config` must take effect at once, otherwise a leaked token stays
/// valid until the next restart and `/api/security/status` reports a rotation
/// that never happened.
fn security_for(state: &AppState) -> HttpSecurity {
    let snapshot = match state.config.try_read() {
        Ok(conf) => HttpSecurity::from_config(&conf.auth_token, &conf.host),
        // Router construction can race a write; the live source below re-reads.
        Err(_) => HttpSecurity::from_config("", "127.0.0.1"),
    };
    let config = Arc::clone(&state.config);
    let with_accounts = match state.db.clone() {
        Some(db) => snapshot.with_accounts(Arc::new(db)),
        // No database (an in-memory/embedded run): the account system is off and
        // the pre-account rules apply unchanged, which is the correct answer for
        // a process that cannot persist anything.
        None => snapshot,
    };
    with_accounts.with_live_token(Arc::new(move || live_auth_token(&config)))
}

/// Token currently in force, read live from the config row.
///
/// Config wins over `HARNESS_AUTH_TOKEN` exactly as at startup. `None` means the
/// value could not be read (a writer holds the lock); the middleware then falls
/// back to the snapshot token rather than silently dropping auth.
fn live_auth_token(config: &tokio::sync::RwLock<crate::config::HarnessConfig>) -> Option<String> {
    let conf = config.try_read().ok()?;
    let token = conf.auth_token.trim().to_string();
    if !token.is_empty() {
        return Some(token);
    }
    Some(
        std::env::var("HARNESS_AUTH_TOKEN")
            .unwrap_or_default()
            .trim()
            .to_string(),
    )
}
