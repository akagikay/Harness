//! HTTP hardening middleware: bearer-token auth, DNS-rebinding guard, and
//! conservative CORS.
//!
//! Threat model: the harness binds loopback by default but exposes a fully
//! privileged API (config with credentials, tool execution, filesystem browse).
//! Without protection, any page in the user's browser could `fetch()` it.
//!
//! Layers applied here:
//! * **Host allowlist** — rejects requests whose `Host` is not a loopback name
//!   when the server is bound to loopback. Blocks DNS-rebinding attacks.
//! * **Optional bearer auth** — when `HARNESS_AUTH_TOKEN` (or `config.auth_token`)
//!   is set, every `/api/*` request must present it. Static UI assets are exempt
//!   so the page can load and prompt for the token.
//! * **No permissive CORS** — the UI is same-origin; cross-origin reads are denied.

use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};

use std::sync::Arc;

use crate::accounts::{Capability, Principal};
pub use crate::accounts::Capability as RouteCapability;

/// Shared HTTP hardening settings, derived from config + environment at startup.
#[derive(Clone, Default)]
pub struct HttpSecurity {
    /// When `Some`, `/api/*` requires this token.
    pub auth_token: Option<String>,
    /// When true, only loopback `Host` values are accepted.
    pub require_loopback_host: bool,
    /// Live token source, when one is installed: the middleware re-reads it on
    /// every request so a rotated token takes effect immediately.
    token_source: Option<TokenSource>,
    /// The account database, when one is installed. `None` means the account
    /// system is off entirely and the pre-account rules apply unchanged.
    db: Option<std::sync::Arc<crate::db::HarnessDb>>,
}

/// A source of the *current* auth token.
///
/// The token is rotatable at runtime through `POST /api/config`, so an
/// `HttpSecurity` built once at router construction would keep the old (possibly
/// leaked) token valid until restart - and `/api/security/status` would report
/// a rotation that never happened. Returning `None` means "could not read the
/// live value" (the config write lock is held); the middleware then falls back
/// to the snapshot token instead of disabling auth.
pub type TokenSource = Arc<dyn Fn() -> Option<String> + Send + Sync>;

impl HttpSecurity {
    /// Build from an explicit token (config) falling back to `HARNESS_AUTH_TOKEN`.
    pub fn from_config(config_token: &str, bind_host: &str) -> Self {
        let env_token = std::env::var("HARNESS_AUTH_TOKEN").ok();
        let token = [Some(config_token.trim().to_string()), env_token]
            .into_iter()
            .flatten()
            .find(|t| !t.is_empty());
        Self {
            auth_token: token,
            require_loopback_host: is_loopback_bind(bind_host),
            token_source: None,
            db: None,
        }
    }

    /// Install a live token source; the middleware then re-reads the token per request.
    pub fn with_live_token(mut self, source: TokenSource) -> Self {
        self.token_source = Some(source);
        self
    }

    /// The token in force right now (live when a source is installed).
    pub fn effective_token(&self) -> Option<String> {
        match &self.token_source {
            Some(source) => source().or_else(|| self.auth_token.clone()),
            None => self.auth_token.clone(),
        }
    }

    pub fn auth_enabled(&self) -> bool {
        self.effective_token().is_some_and(|t| !t.is_empty())
    }

    /// How many accounts exist, read live.
    ///
    /// Zero is the single-user local mode and is the answer that decides whether
    /// the account system is enforcing at all, so it is read per request rather
    /// than snapshotted at router construction - otherwise creating the first
    /// account would not take effect until a restart, and the first account is
    /// precisely the one that must be protected.
    pub fn account_count(&self) -> usize {
        self.db.as_ref().map(|d| d.count_accounts().unwrap_or(0)).unwrap_or(0)
    }

    /// Resolve the caller's principal. See [`resolve_principal`].
    ///
    /// There is deliberately no `token_is_known` alongside this: that helper used
    /// to answer "is this credential good?" by looking the session up, and then
    /// the middleware looked it up again to decide "who is this?". One lookup
    /// answering both questions is what makes them unable to disagree.
    pub fn resolve_principal(&self, token: Option<&str>) -> Principal {
        resolve_principal(self, self.db.as_deref(), token)
    }

    /// Resolve the caller's principal, reusing a count the caller already has.
    ///
    /// The middleware used to answer "does this install have accounts?" and then
    /// call `resolve_principal`, which answered the same question again - and
    /// `token_is_known` looked the session up a third time, so a single request
    /// cost two `COUNT(*)` queries and two joins. The principal already carries
    /// everything the identification step needs (an account means the token
    /// resolved, `Anonymous` means it did not, `LocalTrusted` means there are no
    /// accounts at all), so the answer can be derived from it rather than
    /// recomputed.
    pub fn resolve_principal_with(&self, token: Option<&str>, accounts_exist: bool) -> Principal {
        resolve_principal_inner(self, self.db.as_deref(), token, accounts_exist)
    }
}

impl HttpSecurity {
    /// Install the database the account system reads.
    pub fn with_accounts(mut self, db: std::sync::Arc<crate::db::HarnessDb>) -> Self {
        self.db = Some(db);
        self
    }
}

/// True when `host` denotes the local machine.
///
/// The check parses the value instead of matching a string prefix: a *name*
/// that merely starts with `127.` (`127.0.0.1.evil.com`) is exactly the
/// DNS-rebinding shape, so only an exact loopback IP (127.0.0.0/8 or `::1`) or
/// the literal name `localhost` is accepted.
pub fn is_loopback_host(host: &str) -> bool {
    let h = host.trim();
    // IPv6 literals arrive bracketed (`[::1]:8080`).
    let unbracketed = match h.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(rest),
        None => h,
    };
    // Drop a `:port` suffix. A bare (unbracketed) IPv6 literal has more than one
    // colon, so it is left alone for `parse` to judge.
    let name = match unbracketed.rsplit_once(':') {
        Some((head, tail))
            if !head.is_empty()
                && !head.contains(':')
                && tail.chars().all(|c| c.is_ascii_digit()) =>
        {
            head
        }
        _ => unbracketed,
    };
    // A trailing dot (`localhost.`) is the same name to a resolver.
    let name = name.strip_suffix('.').unwrap_or(name);

    if name.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match name.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(std::net::IpAddr::V6(v6)) => v6.is_loopback(),
        // Any other name is refused: the rebinding attack is precisely a name
        // that *resolves* to 127.0.0.1 on the attacker's DNS.
        Err(_) => false,
    }
}

/// Reject a cross-origin state-changing request.
///
/// The app is served same-origin, so a state-changing request with an `Origin`
/// that is not this server is always an attempt to drive the UI from another
/// page: DNS rebinding (a page on `evil.com` whose A-record points at
/// `127.0.0.1`) or an ordinary CSRF. The loopback `Host` rule does NOT catch
/// this - the browser sends the correct `Host: 127.0.0.1:8290` for a rebound
/// request, so the check passes. `Sec-Fetch-Site: same-origin` is the modern
/// signal and is what current browsers send; `Origin` is the portable one.
///
/// This is deliberately independent of CORS: today the protection is an
/// accident (the `Json` extractor's content-type check forces a preflight that
/// no `CorsLayer` answers, so the browser blocks the request). Adding a
/// permissive `CorsLayer` for a legitimate reason - it is one line, and the
/// dependency is already enabled - would instantly hand any website the ability
/// to enable an unjailed shell, flip the permission policy to yolo, or overwrite
/// a run. The boundary should not depend on an extractor detail.
///
/// Returns `Some(origin)` when the request must be refused.
pub fn cross_origin_state_change(req: &Request<Body>) -> Option<String> {
    let headers = req.headers();
    // `Sec-Fetch-Site` is authoritative when present, but ONLY `same-origin` is
    // acceptable. `same-site` is NOT: for a localhost app, every other localhost
    // port is same-site (ports are not part of a site), so accepting `same-site`
    // let a page on `http://127.0.0.1:9999` flip `POST /api/security/

    if let Some(site) = headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase())
    {
        if site == "same-origin" {
            return None;
        }
        return Some(format!("Sec-Fetch-Site: {site}"));
    }
    let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase())
    else {
        // No Origin and no Sec-Fetch-Site: a non-browser client (curl, the harness
        // client/server, tests). The bearer-token rule still applies.
        return None;
    };
    if origin.is_empty() || origin == "null" {
        return Some("opaque Origin".to_string());
    }
    // A same-origin request's Origin is exactly the server's own origin: the
    // `Host` we are serving, on whichever scheme the bind uses.
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if host.is_empty() {
        // No Host to compare against: nothing can prove same-origin, and this is
        // a state-changing request, so refuse rather than trust.
        return Some(origin);
    }
    if origin == format!("http://{host}") || origin == format!("https://{host}") {
        return None;
    }
    Some(origin)
}

/// True when a *bind* address is loopback-only (so a rebinding guard applies).
pub fn is_loopback_bind(host: &str) -> bool {
    is_loopback_host(host)
}

/// Constant-time-ish comparison to avoid trivial token timing leaks.
fn tokens_match(provided: &str, expected: &str) -> bool {
    let a = provided.as_bytes();
    let b = expected.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Paths exempt from bearer auth: the static UI shell, so the page can load.
fn is_public_path(path: &str) -> bool {
    path == "/"
        || path == "/static/app.js"
        || path == "/static/style.css"
        || path == "/favicon.ico"
}

/// True for the server-sent-event routes (`/api/sessions/<id>/events`,
/// `/api/server/runs/<id>/events`).
///
/// `EventSource` cannot set request headers, so these are the only paths where a
/// token may ride in the query string. Everywhere else a query token is ignored
/// (and the request is rejected) so the secret does not end up in URLs, browser
/// history, or access logs.
fn is_event_stream_path(path: &str) -> bool {
    (path.starts_with("/api/sessions/") || path.starts_with("/api/server/runs/"))
        && path.ends_with("/events")
}

/// Pull a token from `Authorization: Bearer`, `X-Harness-Token`, or `?token=`.
fn extract_token(req: &Request<Body>) -> Option<String> {
    if let Some(v) = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
    {
        if let Some(tok) = v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")) {
            return Some(tok.trim().to_string());
        }
    }
    if let Some(v) = req
        .headers()
        .get("x-harness-token")
        .and_then(|h| h.to_str().ok())
    {
        return Some(v.trim().to_string());
    }
    // The login-session cookie. An `EventSource` cannot send an `Authorization`
    // header, and the token used to be appended to the URL instead - which put a
    // full 30-day role-bearing token into every proxy access log, HAR export and
    // bug-report screenshot (round-24 red team P3-1). The login now sets the
    // token as an `HttpOnly; SameSite=Strict` cookie, the browser attaches it to
    // same-origin requests by itself, and this is where it is read back.
    if let Some(v) = req
        .headers()
        .get(header::COOKIE)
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
    // EventSource cannot set headers; a query token is honoured ONLY on the SSE
    // routes, never on a JSON endpoint. This is now the legacy static-token path
    // only - the account session travels as a cookie.
    if is_event_stream_path(req.uri().path()) {
        if let Some(q) = req.uri().query() {
            for pair in q.split('&') {
                if let Some(val) = pair.strip_prefix("token=") {
                    return Some(percent_decode(val));
                }
            }
        }
    }
    None
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

// ---------------------------------------------------------------------------
// Accounts, roles and the route capability table (wave 16)
// ---------------------------------------------------------------------------

/// The capability a route requires, by method and path.
///
/// **Deny by default**: a path that is not in this table resolves to
/// `Some(Capability::View)` on a read and `Some(ManageSettings)` on a write,
/// which is deliberately strict. A new route therefore starts locked down and
/// is opened by naming its capability, rather than starting open and hoping
/// somebody remembers to close it - the failure mode that has burned every
/// RBAC system ever written.
///
/// `None` is reserved for the login/logout/setup routes themselves, which must
/// be reachable by an unauthenticated caller or the account system could never
/// be bootstrapped.
pub fn route_capability(method: &axum::http::Method, path: &str) -> Option<Capability> {
    use Capability::*;
    let read = matches!(*method, axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS);

    // --- Unauthenticated by design: the login surface ---------------------
    // Login cannot require a token (there is none yet), and setup cannot
    // require an account (there is none yet). These are the ONLY paths a caller
    // with no credential may reach.
    //
    // `POST /api/auth/setup` is public on purpose and is the one genuinely
    // delicate entry: it is the request that creates the FIRST administrator.
    // It is safe precisely because the handler refuses once any account exists
    // (409), and because before that moment there is nobody to authenticate as.
    // `POST /api/auth/login` is self-evidently public. `logout`, `me` and the
    // account routes are NOT in this list - every one of them needs a session.
    match path {
        // Exactly the routes that exist (see `web/mod.rs`): `POST
        // /api/auth/setup` is the first-account bootstrap, `GET /api/auth/setup`
        // is the UI's "do I need to show a login form?" probe, and `POST
        // /api/auth/login` is the login itself. A `check-setup` arm used to be
        // listed here for a route that is mounted nowhere, which is how an
        // exempt list becomes a place a future route can quietly hide
        // (round-24 red team P3-4).
        "/api/auth/login" | "/api/auth/setup" => return None,
        _ => {}
    }
    let _ = (read, path);

    // Exact paths first, because the prefixes below would shadow them.
    let exact = match path {
        // Read-only observation of the running agent.
        "/api/metrics" => Some(View),
        "/api/security/status" => Some(View),
        // `me` and `logout` need a session and nothing more. Both fall to
        // `View`, which every role holds - if either fell through to the
        // catch-all write rule below it would demand `manage_settings`, and a
        // viewer or operator would be unable to sign out of an installation
        // they are already signed into.
        "/api/auth/me" => Some(View),
        "/api/auth/logout" => Some(View),
        // Changing the SIGNED-IN account's own password is not a settings change
        // and not an account-administration action - it is the caller's own
        // credential, and it already requires the current password inside the
        // handler. Gating it at `ManageSettings` would make it admin-only, which
        // was the whole point of the feature.
        "/api/auth/password" => Some(View),
        "/api/auth/keys" => Some(View),
        // The audit trail names which accounts changed what, so reading it is
        // itself a privileged read.
        "/api/audit" => Some(ManageAccounts),
        "/api/onboarding" => Some(View),
        "/api/server/info" => Some(View),
        "/api/server/runs" if read => Some(View),
        "/api/automations" if read => Some(View),
        "/api/automation/logs" => Some(View),
        "/api/projects" if read => Some(View),
        "/api/servers" if read => Some(View),
        "/api/models/all" => Some(View),
        "/api/models/reasoning" => Some(View),
        "/api/models/capabilities" => Some(View),
        "/api/tools" if read => Some(View),
        "/api/mcp" if read => Some(View),
        "/api/skills" if read => Some(View),
        "/api/permissions" => Some(View),
        "/api/accounts" if read => Some(ManageAccounts),
        "/api/search/test" => Some(ManageTools),
        // `/api/sessions` WITHOUT the trailing slash is its own route
        // (`GET`/`POST` in `web/mod.rs:83`), and the prefix arms below all
        // require the slash - so without this arm it fell past every prefix and
        // into the trailing catch-all, which gated a POST at `ManageSettings`.
        // That made the composer's FIRST prompt on a brand-new conversation
        // admin-only: an operator could open a chat and not talk to it
        // (round-24 red team P2-1a). It is the same capability as
        // `/api/sessions/create`, because it is the same operation reached by a
        // different URL.
        "/api/sessions" if read => Some(View),
        "/api/sessions" if !read => Some(RunAgent),

        // Anything an operator drives.
        "/api/sessions/create" => Some(RunAgent),
        "/api/server/runs" if !read => Some(RunAgent),
        "/api/projects" if !read => Some(ManageProjects),
        "/api/servers" if !read => Some(ManageProjects),
        "/api/tools" if !read => Some(ManageTools),
        "/api/mcp" if !read => Some(ManageTools),
        "/api/skills" if !read => Some(ManageSkills),
        "/api/accounts" if !read => Some(ManageAccounts),

        // Machine-wide settings.
        "/api/config" => Some(ManageSettings),
        // Reading the resolved policy is safe - it is a description, not a decision -
        // so a viewer may look at it. WRITING it is `ManageSettings` below.
        "/api/security/permissions" if read => Some(View),
        "/api/security/permissions" => Some(ManageSettings),
        "/api/security/update-pin" => Some(ManageSettings),
        "/api/security/token" => Some(ManageSettings),
        "/api/db/optimize" => Some(ManageSettings),
        "/api/update/check" => Some(ManageSettings),
        "/api/update/status" => Some(View),
        "/api/update/apply" => Some(ManageSettings),
        "/api/providers/active" => Some(ManageSettings),
        "/api/models/remote" => Some(ManageSettings),
        "/api/automations" if !read => Some(ManageAutomations),
        // `/api/automation/logs` (singular) is deliberately NOT here: it is a
        // read-only list view of automation run history, and it is matched
        // unconditionally above. Having a second, method-dependent arm here
        // would be unreachable - and an unreachable arm is how a route ends up
        // gated by whatever the fallback below happens to say.

        // Workspace and artifact access.
        "/api/artifacts" => Some(View),
        "/api/workspace/tree" => Some(View),
        "/api/workspace/file" => Some(View),
        "/api/link/preview" => Some(View),
        "/api/filesystem/browse" => Some(View),
        "/api/filesystem/mkdir" => Some(ManageWorkspace),
        "/api/filesystem/rename" => Some(ManageWorkspace),
        "/api/filesystem/delete" => Some(ManageWorkspace),

        _ => None,
    };
    if exact.is_some() {
        return exact;
    }

    // Prefixed routes.
    if let Some(rest) = path.strip_prefix("/api/sessions/") {
        if rest.ends_with("/events") || rest.ends_with("/history") || rest.ends_with("/queue") {
            return Some(View);
        }
        if rest.ends_with("/swarm") && read {
            return Some(View);
        }
        if rest.ends_with("/message")
            || rest.ends_with("/stop")
            || rest.ends_with("/continue")
            || rest.ends_with("/compact")
            || rest.ends_with("/undo")
            || rest.ends_with("/fork")
        {
            return Some(RunAgent);
        }
        if rest.ends_with("/swarm") || rest.ends_with("/swarm/post") {
            return Some(RunAgent);
        }
        if rest.contains("/queue/") {
            return Some(RunAgent);
        }
        if rest.contains("/subagents/") {
            return Some(RunAgent);
        }
        // An unnamed session sub-route is a WRITE to stored workspace history,
        // not a read. `PATCH`/`DELETE /api/sessions/:id` rename, re-project,
        // re-model and permanently delete a session (`handlers.rs:4205`,
        // `handlers.rs:4258`), and they used to land here - which handed a
        // role documented as "read-only" the ability to destroy every session on
        // the install (round-24 red team P2-1b).
        //
        // `ManageWorkspace` rather than `RunAgent`: operating an agent's turn
        // and administrating the stored sessions are different permissions, and
        // a viewer may read history without being able to run or destroy it.
        if read {
            return Some(View);
        }
        return Some(ManageWorkspace);
    }
    if path.starts_with("/api/skills/") {
        return Some(ManageSkills);
    }
    if path.starts_with("/api/tools/") {
        return Some(ManageTools);
    }
    if path.starts_with("/api/mcp/") {
        return Some(ManageTools);
    }
    if path.starts_with("/api/permissions/") {
        return Some(DecidePermissions);
    }
    if path.starts_with("/api/automations/") {
        return if read {
            Some(ManageAutomations)
        } else {
            Some(ManageAutomations)
        };
    }
    if path.starts_with("/api/projects/") {
        return Some(ManageProjects);
    }
    if path.starts_with("/api/servers/") {
        return Some(ManageProjects);
    }
    if path.starts_with("/api/server/runs/") {
        return if read { Some(View) } else { Some(RunAgent) };
    }
    if path.starts_with("/api/accounts/") {
        return Some(ManageAccounts);
    }
    // Managing your OWN API keys is not account administration: every role does
    // it. Gating revoke at `ManageAccounts` would make a scoped key revocable
    // only by an admin, which defeats the purpose of minting one. The account
    // scope is enforced in the handler's WHERE clause, so one account cannot
    // revoke another's key by guessing an id.
    if path.starts_with("/api/auth/keys/") {
        return Some(View);
    }

    // Unrecognised `/api/*`: reads need a login at least, writes need full
    // settings authority. Nothing unlisted is silently public.
    if path.starts_with("/api/") {
        return Some(if read { View } else { ManageSettings });
    }
    None
}

/// Resolve who a request is, from the token it presented.
///
/// The ordering matters and is the whole security argument:
///
/// 1. **No accounts configured** - single-user local mode, unchanged
///    (`LocalTrusted`). This is what every pre-account install is, so nothing
///    here breaks an existing setup.
/// 2. **Accounts exist and a token was presented** - a stored session token
///    wins over the static token, because a session is the more specific claim
///    and it carries a role.
/// 3. **Accounts exist and the static token matched** - operator level. The
///    legacy token keeps exactly the access it has today and gains none.
/// 4. **Anything else** - `Anonymous`, which holds NO capability at all.
///
/// Step 4 is the one that must never be softened. "No credential", "a
/// credential that expired", "a credential for a disabled account" and "a
/// credential nobody has heard of" are all the same answer to a capability
/// question, and none of them is a role.
pub fn resolve_principal(
    security: &HttpSecurity,
    db: Option<&crate::db::HarnessDb>,
    token: Option<&str>,
) -> Principal {
    let account_count = db.map(|d| d.count_accounts().unwrap_or(0)).unwrap_or(0);
    resolve_principal_inner(security, db, token, account_count > 0)
}

/// The resolution itself, with the "are there accounts" answer supplied by the
/// caller so it is not asked twice (see `HttpSecurity::resolve_principal_with`).
fn resolve_principal_inner(
    security: &HttpSecurity,
    db: Option<&crate::db::HarnessDb>,
    token: Option<&str>,
    accounts_exist: bool,
) -> Principal {
    if !accounts_exist {
        return Principal::LocalTrusted;
    }

    let Some(tok) = token.filter(|t| !t.trim().is_empty()) else {
        return Principal::Anonymous;
    };

    if let Some(db) = db {
        if let Ok(Some(acct)) = db.find_account_by_session_token(tok) {
            if !acct.disabled {
                return Principal::Account {
                    account_id: acct.id,
                    username: acct.username,
                    role: acct.role,
                };
            }
            // A disabled account's sessions were deleted with the disable, so
            // reaching here at all means a stale digest - treat it as unknown.
            return Principal::Anonymous;
        }
        // THEN a scoped API key. The order matters: a key presents on the same
        // bearer header as a session, and a key is the narrower, more specific
        // claim, so it is resolved second only because the session lookup is the
        // common case.
        if let Ok(Some((acct, scopes, key_name))) = db.find_account_by_api_key(tok) {
            if !acct.disabled {
                return Principal::ApiKey {
                    account_id: acct.id,
                    username: acct.username,
                    role: acct.role,
                    scopes,
                    key_name,
                };
            }
            return Principal::Anonymous;
        }
    }

    if security.auth_enabled() {
        if let Some(expected) = security.effective_token() {
            if tokens_match(tok, &expected) {
                return Principal::StaticToken;
            }
        }
    }

    Principal::Anonymous
}

/// Middleware enforcing [`HttpSecurity`].
pub async fn security_middleware(
    State(security): State<HttpSecurity>,
    mut req: Request<Body>,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let is_state_change = !matches!(*req.method(), axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS);

    // 1) Cross-origin state-changing requests are refused outright. The app is
    //    same-origin, so an Origin/Sec-Fetch-Site that says otherwise is a
    //    rebinding page or a CSRF trying to flip a security boundary (enable the
    //    unjailed shell, set yolo, overwrite a run). See `cross_origin_state_change`.
    if is_state_change {
        if let Some(origin) = cross_origin_state_change(&req) {
            return crate::web::handlers::ApiError::from((
                StatusCode::FORBIDDEN,
                format!("Rejected: cross-origin request ({origin}). The Harness UI must be driven from its own origin."),
            ))
            .into_response();
        }
    }

    // 2) DNS-rebinding guard: only accept loopback Host headers on loopback binds.
    if security.require_loopback_host {
        // `is_loopback_host` parses the value (brackets, port, IP), so a raw
        // `Host` of `127.0.0.1.evil.com:80` is rejected as it must be.
        // A missing `Host` used to pass silently. The comment claimed HTTP/2 leniency,
        // but HTTP/2 carries `:authority` and axum/hyper does not surface it as
        // `Host`, so the leniency bought nothing and simply removed the guard for
        // any raw client that omits the header. A request with no Host at all on a
        // loopback bind is refused.
        let host_ok = match req.headers().get(header::HOST).and_then(|h| h.to_str().ok()) {
            Some(host) => is_loopback_host(host),
            None => false,
        };
        if !host_ok {
            return crate::web::handlers::ApiError::from((
                StatusCode::FORBIDDEN,
                "Rejected: unexpected Host header (DNS rebinding protection).".to_string(),
            ))
            .into_response();
        }
    }

    // 2) Bearer auth for API routes.
    //
    // Two independent gates, deliberately kept apart because they answer
    // different questions: "who are you" (below) and "may you do this"
    // (step 3). Folding them into one check is how a system ends up with an
    // authenticated caller who can still do anything.
    //
    // `route_capability` returning `None` is the "no credential needed" signal,
    // and it is what makes login and setup reachable. Resolving the requirement
    // FIRST is what keeps that working: an auth system whose own login endpoint
    // requires a token can never be bootstrapped.
    let presented = extract_token(&req);
    let required = route_capability(req.method(), &path);
    if path.starts_with("/api/") && !is_public_path(&path) && required.is_some() {
        // An empty token is the ABSENCE of a token, not a token that happens to be
        // empty. `effective_token` hands back `Some("")` when the config field
        // and the environment variable are both unset, and treating that as
        // "a credential is configured" would lock every token-less install out
        // of its own API - which is exactly what the pre-account default is
        // supposed to be.
        let expected = security
            .effective_token()
            .filter(|t| !t.trim().is_empty());
        // ONE count, and the principal is resolved from it directly - the
        // identification step used to look the session up a second and third
        // time (see `resolve_principal_with`).
        let accounts_exist = security.account_count() > 0;
        let principal = security.resolve_principal_with(presented.as_deref(), accounts_exist);

        // 2a) Identification.
        //
        // `Anonymous` is the only "not authenticated" answer, and the principal
        // is authoritative: `Account` means the session token resolved,
        // `StaticToken` means the configured bearer did, and `LocalTrusted` means
        // this install has no accounts at all (single-user mode). So the check is
        // a single pattern match rather than a second opinion on the same tokens.
        let authenticated = if accounts_exist {
            !matches!(principal, Principal::Anonymous)
        } else {
            // Single-user local mode: no accounts, so the static token is the
            // only thing there can be, and it is optional exactly as before.
            match (expected.as_deref(), presented.as_deref()) {
                (Some(e), Some(t)) => tokens_match(t, e),
                (Some(_), None) => false,
                (None, _) => true,
            }
        };
        if !authenticated {
            let msg = if accounts_exist {
                "Missing or invalid session. Sign in to continue."
            } else {
                "Missing or invalid harness auth token."
            };
            let mut resp = crate::web::handlers::ApiError::from((StatusCode::UNAUTHORIZED, msg.to_string()))
                .into_response();
            resp.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer realm=\"harness\""),
            );
            return resp;
        }

        // 2b) Authorisation, against the same principal the identification step used -
        // one lookup, one answer, and no way for the two to disagree.
        if let Some(needed) = required {
            if !principal.can(needed) {
                return crate::web::handlers::ApiError::from((
                    StatusCode::FORBIDDEN,
                    format!(
                        "Your access level does not allow this action ({} required).",
                        needed.as_str()
                    ),
                ))
                .into_response();
            }
        }
        // Attached unconditionally: handlers use it to explain who is acting
        // even on routes that need no specific capability.
        req.extensions_mut().insert(principal);
    }

    next.run(req).await
}

/// Content-Security-Policy for the embedded UI document.
///
/// `script-src` is `'self'` with NO 'unsafe-inline': every button the UI renders
/// is wired through a delegated listener on `data-*` attributes (see the
/// delegation block at the bottom of app.js), so an injected inline script or
/// handler attribute cannot execute. `style-src` keeps 'unsafe-inline' because
/// the markup still uses `style="..."` layout attributes; styles cannot execute,
/// so that is a cosmetic exception.
pub const UI_CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; \
     style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; \
     connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; \
     form-action 'self'";

/// The harness never uses these device APIs; refuse them for every origin.
pub const PERMISSIONS_POLICY: &str = "camera=(), microphone=(), geolocation=(), payment=(), \
     usb=(), serial=(), display-capture=(), midi=()";

/// Add conservative security headers to every response.
pub async fn security_headers(req: Request<Body>, next: Next) -> Response {
    let is_api = req.uri().path().starts_with("/api/");
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        "x-frame-options",
        HeaderValue::from_static("DENY"),
    );
    headers.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    // The harness never uses these device APIs; refuse them for any origin.
    headers.insert(
        "permissions-policy",
        HeaderValue::from_static(PERMISSIONS_POLICY),
    );
    if !is_api {
        // The embedded UI: same-origin scripts only, no remote code, no framing.
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(UI_CONTENT_SECURITY_POLICY),
        );
        // Assets are compiled into the binary, so an update can change HTML and
        // JS at the same URLs. Never let the browser mix an old app.js with new
        // markup (or vice versa); always revalidate from the running binary.
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store, max-age=0"),
        );
        headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    }
    resp
}

#[cfg(test)]
mod capability_tests {
    use super::*;
    use crate::accounts::AccountRole;

    fn get(path: &str) -> Option<Capability> {
        route_capability(&axum::http::Method::GET, path)
    }
    fn post(path: &str) -> Option<Capability> {
        route_capability(&axum::http::Method::POST, path)
    }

    /// The login surface is the one place a caller with no credential must reach.
    ///
    /// This is the test that catches "the login endpoint requires a token",
    /// which is self-defeating in the worst way: the machine can already be
    /// bootstrapped, so it only shows up as a support ticket from somebody who
    /// can no longer use their own install.
    #[test]
    fn the_login_surface_is_reachable_without_a_credential() {
        assert_eq!(get("/api/auth/login"), None, "the login status must be public");
        assert_eq!(post("/api/auth/login"), None, "logging in must not require a token");
        assert_eq!(get("/api/auth/setup"), None);
        assert_eq!(
            post("/api/auth/setup"),
            None,
            "the FIRST account must be creatable without any credential"
        );
    }

    /// An authenticated caller must be able to identify and un-identify itself
    /// whatever their role.
    ///
    /// A viewer who cannot sign out is a real defect: they are stuck signed in
    /// on a shared machine, and the catch-all write rule below would demand
    /// `manage_settings` for a POST if these were not named explicitly.
    #[test]
    fn me_and_logout_need_only_a_session_not_a_role() {
        assert_eq!(get("/api/auth/me"), Some(Capability::View));
        assert_eq!(post("/api/auth/logout"), Some(Capability::View));
        for role in [
            AccountRole::Admin,
            AccountRole::Operator,
            AccountRole::Viewer,
        ] {
            assert!(
                role.has(Capability::View),
                "{} must be able to sign out and ask who it is",
                role.as_str()
            );
        }
    }

    /// The two capabilities that separate an operator from an admin.
    ///
    /// If either of these ever becomes reachable at operator level, the operator
    /// can promote itself - which is the whole point of the distinction.
    #[test]
    fn managing_accounts_and_settings_is_admin_only() {
        // The WRITE side of everything here is admin-only.
        for path in [
            "/api/accounts",
            "/api/config",
            "/api/security/permissions",
            "/api/security/token",
            "/api/security/update-pin",
            "/api/db/optimize",
            "/api/update/apply",
            "/api/providers/active",
        ] {
            assert!(
                matches!(
                    post(path),
                    Some(Capability::ManageSettings) | Some(Capability::ManageAccounts)
                ),
                "{path} must require an admin-level capability to write, got {:?}",
                post(path)
            );
        }
        // Reading the permission policy is deliberately NOT admin-only: it is a
        // description, not a decision, and a viewer is entitled to know what
        // their own tools are allowed to do. (Wave 17.)
        assert_eq!(
            get("/api/security/permissions"),
            Some(Capability::View),
            "reading the effective policy is safe"
        );
        assert!(!AccountRole::Operator.has(Capability::ManageAccounts));
        assert!(!AccountRole::Operator.has(Capability::ManageSettings));
        assert!(!AccountRole::Viewer.has(Capability::ManageAccounts));
        assert!(!AccountRole::Viewer.has(Capability::ManageSettings));
        assert!(!AccountRole::Viewer.has(Capability::ManageTools));
    }

    /// An operator must keep everything it had before accounts existed, except
    /// the two admin-only capabilities above.
    #[test]
    fn an_operator_keeps_the_agent_surface() {
        let op = AccountRole::Operator.capabilities();
        for cap in [
            Capability::View,
            Capability::RunAgent,
            Capability::ManageWorkspace,
            Capability::ManageTools,
            Capability::ManageSkills,
            Capability::ManageAutomations,
            Capability::ManageProjects,
            Capability::DecidePermissions,
            Capability::ReadSecrets,
        ] {
            assert!(op.contains(&cap), "operator must keep {cap:?}");
        }
    }

    /// A viewer may look but not touch.
    #[test]
    fn a_viewer_can_only_look() {
        assert_eq!(AccountRole::Viewer.capabilities().len(), 1);
        assert!(!AccountRole::Viewer.has(Capability::RunAgent));
        assert!(!AccountRole::Viewer.has(Capability::DecidePermissions));
        assert!(!AccountRole::Viewer.has(Capability::ManageWorkspace));
    }

    /// Deny by default: an unlisted `/api/*` route must not be public.
    ///
    /// This is the property that lets a new route be added safely. If a route
    /// nobody remembered fell to `None`, it would be reachable by an
    /// unauthenticated caller the moment it was merged.
    #[test]
    fn an_unlisted_api_route_is_never_public() {
        for path in [
            "/api/brand-new-endpoint",
            "/api/sessions/abc/events",
            "/api/sessions/abc/message",
            "/api/sessions/abc/stop",
            "/api/sessions/abc/subagents/x/stop",
            "/api/tools/whatever",
            "/api/mcp/whatever",
            "/api/skills/whatever",
            "/api/permissions/p1/decision",
            "/api/automations/a1/run",
            "/api/projects/p1/active",
            "/api/servers/s1/active",
            "/api/server/runs/r1/events",
            "/api/filesystem/mkdir",
            "/api/filesystem/delete",
            "/api/workspace/tree",
        ] {
            for m in [axum::http::Method::GET, axum::http::Method::POST, axum::http::Method::DELETE] {
                let req = route_capability(&m, path);
                assert!(
                    req.is_some(),
                    "{m} {path} resolved to `None`, which means unauthenticated - it must name a capability"
                );
            }
        }
    }

    /// The static UI shell and the SSE token path are the only public paths,
    /// and they are checked by the middleware rather than here - this asserts
    /// the two lists agree on what is NOT an API route.
    #[test]
    fn non_api_paths_need_no_capability() {
        for path in ["/", "/static/app.js", "/static/style.css", "/favicon.ico"] {
            assert_eq!(get(path), None, "{path} is not an API route");
        }
    }

    /// Resolving an unknown credential must produce NO capabilities, not the
    /// default role. This is the classic RBAC bug - "unknown user gets the
    /// default" - and it is one line away at all times.
    #[test]
    fn an_unknown_credential_has_no_capabilities_at_all() {
        assert!(!Principal::Anonymous.can(Capability::View));
        assert!(!Principal::Anonymous.can(Capability::RunAgent));
        assert_eq!(Principal::Anonymous.label(), "anonymous");
        assert!(Principal::Anonymous.account_id().is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::AccountRole;

    #[test]
    fn ui_csp_forbids_inline_script_but_allows_layout_styles() {
        // No 'unsafe-inline' for scripts: an injected inline handler or script
        // tag must not execute.
        assert!(
            UI_CONTENT_SECURITY_POLICY.contains("script-src 'self';"),
            "script-src must be 'self' only: {UI_CONTENT_SECURITY_POLICY}"
        );
        assert!(
            !UI_CONTENT_SECURITY_POLICY.contains("script-src 'self' 'unsafe-inline'"),
            "'unsafe-inline' must not return to script-src: {UI_CONTENT_SECURITY_POLICY}"
        );
        // Everything else that keeps the UI same-origin and unframed.
        for directive in [
            "default-src 'self'",
            "style-src 'self' 'unsafe-inline'",
            "connect-src 'self'",
            "frame-ancestors 'none'",
            "base-uri 'none'",
            "form-action 'self'",
        ] {
            assert!(
                UI_CONTENT_SECURITY_POLICY.contains(directive),
                "CSP must keep {directive}: {UI_CONTENT_SECURITY_POLICY}"
            );
        }
        // No remote origin may ever be loaded by the UI document.
        assert!(!UI_CONTENT_SECURITY_POLICY.contains("https://"));
    }

    #[test]
    fn permissions_policy_disables_device_apis() {
        for feature in [
            "camera=()",
            "microphone=()",
            "geolocation=()",
            "payment=()",
            "usb=()",
            "display-capture=()",
        ] {
            assert!(
                PERMISSIONS_POLICY.contains(feature),
                "Permissions-Policy must disable {feature}: {PERMISSIONS_POLICY}"
            );
        }
    }

    #[test]
    fn loopback_detection() {
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("::1"));
        assert!(!is_loopback_host("evil.example.com"));
        assert!(!is_loopback_host("10.0.0.5"));
        // Binding all interfaces is not a loopback bind.
        assert!(!is_loopback_bind("0.0.0.0"));
    }

    #[test]
    fn host_header_parsing() {
        // `is_loopback_host` handles the port and the brackets itself, so the
        // raw `Host` header value can be passed straight to it.
        assert_eq!(is_loopback_host("127.0.0.1:8080"), true);
        assert_eq!(is_loopback_host("localhost"), true);
        assert_eq!(is_loopback_host("[::1]:8080"), true);
        assert_eq!(is_loopback_host("evil.com:80"), false);
    }

    #[test]
    fn token_compare_is_exact() {
        assert!(tokens_match("abc", "abc"));
        assert!(!tokens_match("abc", "abd"));
        assert!(!tokens_match("ab", "abc"));
    }

    #[test]
    fn public_paths_exempt() {
        assert!(is_public_path("/"));
        assert!(is_public_path("/static/app.js"));
        assert!(!is_public_path("/api/config"));
    }

    #[test]
    fn token_from_env_or_config() {
        let sec = HttpSecurity::from_config("cfg-token", "127.0.0.1");
        assert_eq!(sec.auth_token.as_deref(), Some("cfg-token"));
        assert!(sec.require_loopback_host);

        let none = HttpSecurity::from_config("", "0.0.0.0");
        // A non-loopback bind must NOT apply the loopback Host guard.
        assert!(!none.require_loopback_host);
    }

    /// The rebinding guard must judge a *parsed* host, never a string prefix:
    /// `127.0.0.1.evil.com` starts with `127.` and resolves to the attacker.
    #[test]
    fn loopback_host_rejects_prefixed_lookalikes() {
        for accepted in [
            "127.0.0.1",
            "localhost",
            "LOCALHOST",
            "localhost.",
            "::1",
            "[::1]",
            "[::1]:8080",
            "127.0.0.1:8080",
            "127.0.0.2:9000",
            "127.255.255.254",
        ] {
            assert!(
                is_loopback_host(accepted),
                "{accepted} is loopback and must be accepted"
            );
        }
        for rejected in [
            "127.0.0.1.evil.com",
            "127.evil.com",
            "0.0.0.1.evil.com",
            "evil.example.com",
            "10.0.0.5",
            "0.0.0.0",
            "8.8.8.8",
            "2130706433",
            "::2",
            "localhost.evil.com",
            "not-a-host",
        ] {
            assert!(
                !is_loopback_host(rejected),
                "{rejected} must never be treated as loopback"
            );
        }
        // Whole `/8` is loopback; the rest of 127/8's neighbours are not.
        assert!(is_loopback_host("127.0.0.1"));
        assert!(!is_loopback_host("126.0.0.1"));
        assert!(!is_loopback_host("128.0.0.1"));
    }

    /// A query-string token is only honoured on the event-stream routes, so the
    /// secret cannot end up in URLs for JSON endpoints.
    #[test]
    fn query_tokens_are_limited_to_event_stream_routes() {
        for sse in [
            "/api/sessions/ses_123/events",
            "/api/server/runs/run_9/events",
            "/api/sessions/abc/events",
        ] {
            assert!(is_event_stream_path(sse), "{sse} must accept a query token");
        }
        for json_path in [
            "/api/config",
            "/api/security/status",
            "/api/sessions",
            "/api/workspace/file",
            "/api/update/apply",
            "/api/sessions/ses_1/history",
            "/api/server/runs/run_9/stop",
            "/",
        ] {
            assert!(
                !is_event_stream_path(json_path),
                "{json_path} must NOT accept a query token"
            );
        }
    }

    /// Rotation must be immediate: a live token source replaces the snapshot
    /// token for every request, and an unreadable live value falls back to the
    /// snapshot instead of silently disabling auth.
    #[test]
    fn effective_token_follows_the_live_source() {
        let rotated = std::sync::Arc::new(std::sync::Mutex::new("old-token".to_string()));
        let holder = std::sync::Arc::clone(&rotated);
        let sec = HttpSecurity::from_config("old-token", "127.0.0.1").with_live_token(Arc::new(
            move || Some(holder.lock().unwrap().clone()),
        ));
        assert_eq!(sec.effective_token().as_deref(), Some("old-token"));

        *rotated.lock().unwrap() = "new-token".to_string();
        assert_eq!(
            sec.effective_token().as_deref(),
            Some("new-token"),
            "a rotated token must take effect without a restart"
        );
        assert!(sec.auth_enabled());

        // Clearing the token disables auth (no fallback to the snapshot).
        *rotated.lock().unwrap() = String::new();
        assert_eq!(sec.effective_token().as_deref(), Some(""));
        assert!(!sec.auth_enabled());

        // A source that cannot read (None) keeps the snapshot token in force
        // rather than dropping auth.
        let sec = HttpSecurity::from_config("snapshot-token", "127.0.0.1")
            .with_live_token(Arc::new(|| None));
        assert_eq!(sec.effective_token().as_deref(), Some("snapshot-token"));
    }
}
