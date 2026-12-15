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
    extract::{ConnectInfo, Request, State},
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

/// Whether a request's peer address is the local machine.
///
/// This is the harness's outermost trust boundary, and it is decided from the
/// TCP peer address that `ConnectInfo` carries - NOT from any header. Nothing a
/// client sends (`X-Forwarded-For`, `X-Real-IP`, `Forwarded`) is consulted,
/// because those are freely forgeable: a request arriving over Tailscale could
/// otherwise claim to be from `127.0.0.1` and collect admin.
///
/// `::ffff:127.0.0.1` is handled explicitly. A loopback IPv4 connection carried
/// over a dual-stack socket arrives with that v4-mapped v6 form, and
/// `Ipv6Addr::is_loopback()` answers FALSE for it - so without the unwrap a
/// local browser would be treated as remote and locked out of its own install.
pub fn peer_is_loopback(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_loopback(),
        std::net::IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            // `::ffff:127.0.0.1` and friends: the loopback IPv4 the connection
            // was really made to.
            Some(v4) => v4.is_loopback(),
            None => v6.is_loopback(),
        },
    }
}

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

    //// True when the caller presented the configured legacy static bearer.
    ///
    /// The bearer no longer GRANTS anything: remotely it is refused (it is not an
    /// account), and locally loopback is already admin. What it is still good for
    /// is a precise denial. A remote caller who has spent their setup pointing at
    /// `HARNESS_AUTH_TOKEN` deserves to be told "that is the legacy local token,
    /// it is not an account" rather than "missing or invalid session" - the two
    /// send them to entirely different fixes.
    pub fn presented_static_bearer(&self, token: Option<&str>) -> bool {
        let Some(expected) = self.effective_token().filter(|t| !t.trim().is_empty()) else {
            return false;
        };
        token.is_some_and(|t| tokens_match(t, &expected))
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
    pub fn resolve_principal_with(
        &self,
        token: Option<&str>,
        accounts_exist: bool,
        from_loopback: bool,
    ) -> Principal {
        resolve_principal_inner(self, self.db.as_deref(), token, accounts_exist, from_loopback)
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
    // let a page on `http://127.0.0.1:9999` flip `POST /api/security/permissions`
    // to `yolo`.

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

/// The ONE constant-time comparison in the codebase.
///
/// `pub(crate)` because the owner code and the reference tokens verify through it
/// too. There must never be a second one: a timing-safe compare is easy to get
/// subtly wrong, and any caller with its own `==` on a secret is the actor with
/// the timing leak.
///
/// Constant-time-ish comparison to avoid trivial token timing leaks.
pub(crate) fn tokens_match(provided: &str, expected: &str) -> bool {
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

/// The server a request path names, when it names one.
///
/// `/api/servers/:id`, `/api/servers/:id/active` and `/api/servers/:id/health`
/// are the routes whose PATH is a server selection. The segment is decoded the
/// way axum decodes `Path`, so the id compared here is the id the handler would
/// have been given.
pub fn server_id_in_path(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/api/servers/")?;
    let raw = rest.split('/').next().unwrap_or("");
    if raw.is_empty() {
        return None;
    }
    Some(percent_decode(raw))
}

/// The server scope a principal carries, when it has one.
///
/// Only accounts and API keys carry a scope. The credentials that predate
/// server scoping (`LocalTrusted`, `StaticToken`) and `Anonymous` return `None`,
/// and their reach is already answered by [`Principal::may_use_server`].
fn principal_server_scope(principal: &Principal) -> Option<&[String]> {
    match principal {
        Principal::Account { server_scope, .. } | Principal::ApiKey { server_scope, .. } => {
            Some(server_scope.as_slice())
        }
        _ => None,
    }
}

/// Why `server_id` is out of reach for `principal`, or `None` when it is not.
///
/// This is the ONE server-scope decision in the web layer: the middleware calls
/// it for the routes whose path names a server, and the handlers that take a
/// server id in a body call it through `require_server_scope`. One predicate
/// (`Principal::may_use_server`, shared with invitation minting) and one message,
/// so two doors cannot disagree about the same account.
///
/// An EMPTY scope is every server - the documented pre-column behaviour - so it
/// never denies, and neither does a principal that carries no scope at all.
pub fn server_scope_denial(principal: &Principal, server_id: &str) -> Option<String> {
    if principal.may_use_server(server_id) {
        return None;
    }
    let server = server_id.trim();
    let scope = principal_server_scope(principal).unwrap_or(&[]);
    let allowed = if scope.is_empty() {
        "every server".to_string()
    } else {
        scope
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    };
    Some(format!(
        "Server '{}' is outside this account's server scope ({}). \
         Ask an administrator to widen the scope, or use one of those servers.",
        server, allowed
    ))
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
        // The owner door and its local display channel. Redeeming the code is
        // the credential itself, so it is public exactly like login is - but it
        // is throttled under a FIXED key (see `owner_throttle`), which is the
        // one thing that makes handing out 24 digits worth guessing at 10
        // attempts per 15 minutes rather than unbounded.
        "/api/auth/owner" => return None,
        // The invitation door. It is the credential itself, exactly like the
        // owner door and the login form, so it is public - and it is throttled
        // under a FIXED key (see `reference_throttle`), which is what keeps a
        // 35-character space from being guessable at an unbounded rate.
        "/api/auth/reference" => return None,
        // Not gated here because the capability table has no notion of a peer
        // address: the handler enforces loopback itself, and fails closed.
        "/api/auth/owner-code" => return None,
        _ => {}
    }
    let _ = (read, path);

    // Exact paths first, because the prefixes below would shadow them.
    let exact = match path {
        // Read-only observation of the running agent.
        "/api/metrics" => Some(View),
        // The live child-process view. Reading it is observation, like the
        // metrics above. Stopping one is the same authority as stopping a
        // session or a subagent (`RunAgent`): it is work the agent started,
        // and the capability that may start it is the one that may end it -
        // never a weaker door for a Viewer. The kill itself is by pid, and the
        // handler never builds a shell string out of the command.
        "/api/processes" => Some(if read { View } else { RunAgent }),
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
        // Minting, reading and revoking invitations.
        //
        // Gating the MINT at ManageAccounts was a real bug, caught before it
        // shipped: only an Admin holds that capability, and an admin may grant
        // any role - so the anti-escalation cap in `AccountRole::may_grant`
        // could never fire for anybody below admin. The whole point of an
        // invitation is that an OPERATOR MAY INVITE A VIEWER, which requires
        // the mint door to be reachable by a caller the cap can actually bound.
        // So minting sits at `View` - any authenticated principal - and
        // `may_grant` is the gate. READING and REVOKING stay admin-only: those
        // are views over every standing delegation on the install.
        "/api/auth/reference-tokens" => {
            return Some(if read { ManageAccounts } else { View });
        }
        // Issuing a new owner code is exactly as privileged as administrating
        // accounts: it mints a credential that issues admin sessions, and it
        // kills the only standing local proof of ownership.
        "/api/auth/owner-code/generate" => Some(ManageAccounts),
        // The audit trail names which accounts changed what, so reading it is
        // itself a privileged read.
        "/api/audit" => Some(ManageAccounts),
        "/api/onboarding" => Some(View),
        // Completing the wizard writes the one-way server-owned flag. The
        // deny-by-default fallback already says ManageSettings for a write;
        // named here so a later fallback change cannot silently reopen it.
        "/api/onboarding/complete" => Some(ManageSettings),
        // The per-run and install-wide cost rollups are read-only observations
        // of the agent, like `/api/metrics`.
        "/api/cost" => Some(View),
        "/api/ui/tokens" => Some(View),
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
        "/api/skills/route" => Some(View),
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

        // The theme catalog. Reading it is what the picker renders, so a
        // viewer needs it; WRITING a theme goes through `POST /api/config`,
        // which is `ManageSettings` - this route exists to keep the palette
        // single-sourced in Rust rather than duplicated in the frontend.
        "/api/themes" if read => Some(View),
        // Validating a pasted theme is exactly as private as the read: it
        // answers nothing the operator could not already see in their own
        // config. It is NOT a settings write.
        "/api/themes/validate" => Some(View),
        // Machine-wide settings.
        "/api/config" => Some(ManageSettings),
        // Reading the resolved policy is safe - it is a description, not a decision -
        // so a viewer may look at it. WRITING it is `ManageSettings` below.
        "/api/security/permissions" if read => Some(View),
        "/api/security/permissions" => Some(ManageSettings),
        "/api/security/update-pin" => Some(ManageSettings),
        "/api/security/token" => Some(ManageSettings),
        // Toggling the uncontained shell is a settings-level act; the explicit
        // arm is what keeps it so if the catch-all ever changes.
        "/api/security/privileged-shell" => Some(ManageSettings),
        "/api/db/optimize" => Some(ManageSettings),
        "/api/update/check" => Some(ManageSettings),
        "/api/update/status" => Some(View),
        "/api/update/apply" => Some(ManageSettings),
        "/api/providers/active" => Some(ManageSettings),
        "/api/providers/presets" => Some(View),
        "/api/providers/test" => Some(ManageSettings),
        // The install-wide provider surface (wave 8F).
        //
        // READING is `View`, not `ReadSecrets`: `GET /api/providers` answers no
        // key field at all - not a redacted one - so what it returns is ids,
        // names, bases, models and booleans. Gating a key-free listing at a
        // secrets capability would be a lie about what the route does.
        //
        // WRITING is `ManageSettings`, the same capability as
        // `POST /api/providers/active` and `POST /api/config`, because adding a
        // provider is the same class of act as choosing one: it decides where
        // the user's data goes next. An Operator or a Viewer may not do it.
        "/api/providers" => Some(if read { View } else { ManageSettings }),
        // The standing objective (wave 12). Reading it is a View: it is one
        // sentence about what this install is for, and a Viewer may see it.
        // Writing it is ManageSettings, because the goal changes what the AGENT
        // does on every turn - the same class of act as choosing a provider, and
        // not something a Viewer or an Operator should be able to redirect.
        "/api/goal" => Some(if read { View } else { ManageSettings }),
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
        "/api/workspace/github-link" => Some(View),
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
            // Reading one worker's sub-conversation is a View; the only write
            // under this prefix is the stop button, which stays RunAgent.
            return Some(if read { View } else { RunAgent });
        }
        // Answering an agent's mode-switch request mirrors the permission
        // decision route: it is the same "may decide what the agent is blocked
        // on" capability. Without this arm it would fall into the stored-session
        // fallthrough below and a Viewer could never answer the card.
        if rest.contains("/mode-switch/") {
            return Some(DecidePermissions);
        }
        // The direct Modify toggle writes stored session state (like a rename
        // or a re-model), so it is the session-config level, not a turn.
        if rest.ends_with("/modify-mode") {
            return Some(ManageWorkspace);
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
    // Reading an automation's logs is the same act as reading the global log
    // list (named at `View` above), so the per-id read must not be stricter: a
    // stricter route that the looser one shadows is false assurance, not a
    // boundary. Mutating one automation stays operator-level.
    if path.starts_with("/api/automations/") {
        return Some(if read { View } else { ManageAutomations });
    }
    // The route is `/api/artifacts/*path`, so the exact arm above never sees a
    // real request; this prefix is the one that decides.
    if path.starts_with("/api/artifacts/") {
        return Some(View);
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
    // `/api/processes/:id/stop` (and any later per-process sub-route): the
    // same read/write split as the collection itself.
    if path.starts_with("/api/processes/") {
        return Some(if read { View } else { RunAgent });
    }
    if path.starts_with("/api/accounts/") {
        return Some(ManageAccounts);
    }
    // `GET|DELETE /api/providers/:id`. The `active` route is matched by an EXACT
    // arm above and never reaches here; everything else under this prefix is a
    // single provider row, and reading one is a key-free listing while writing
    // one is settings authority.
    if path.starts_with("/api/providers/") {
        return Some(if read { View } else { ManageSettings });
    }
    // Subagent DEFINITIONS (wave 8F). `ManageTools`, not `View`: defining a
    // subagent is creating a standing configuration that an agent will run
    // under, which is the same class of act as registering a custom tool -
    // and a Viewer may not create tools, so a Viewer may not create the
    // standing agent configuration either.
    //
    // NOTE what is NOT here and cannot be: there is no `tools` field on a
    // definition. A definition narrows a child's toolset with `read_only`; it
    // can never widen one beyond the toolset of the session that spawns it.
    // That intersection is the bound, and it is why this route can sit at
    // `ManageTools` rather than at an admin capability.
    if path == "/api/subagents" {
        return Some(if read { View } else { ManageTools });
    }
    if path.starts_with("/api/subagents/") {
        return Some(ManageTools);
    }
    // Managing your OWN API keys is not account administration: every role does
    // it. Gating revoke at `ManageAccounts` would make a scoped key revocable
    // only by an admin, which defeats the purpose of minting one. The account
    // scope is enforced in the handler's WHERE clause, so one account cannot
    // revoke another's key by guessing an id.
    if path.starts_with("/api/auth/keys/") {
        return Some(View);
    }
    // Revoking an invitation is account administration, not key management: the
    // row being revoked is a standing delegation of somebody's authority, and
    // `/api/auth/keys/:id/revoke` stays at `View` because a key is its OWNER's
    // to withdraw.
    if path.starts_with("/api/auth/reference-tokens/") {
        return Some(ManageAccounts);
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
/// `from_loopback` is the peer's locality, and it is the FIRST discriminator -
/// ahead of the account count, ahead of every token. See
/// [`resolve_principal_inner`] for why that ordering is the whole rule.
///
/// This entry point treats an unknown peer as remote, which is the conservative
/// answer: a caller that did not tell us where the request came from gets the
/// remote rules, not admin.
pub fn resolve_principal(
    security: &HttpSecurity,
    db: Option<&crate::db::HarnessDb>,
    token: Option<&str>,
) -> Principal {
    let account_count = db.map(|d| d.count_accounts().unwrap_or(0)).unwrap_or(0);
    resolve_principal_inner(security, db, token, account_count > 0, false)
}

/// The resolution itself, with the "are there accounts" answer supplied by the
/// caller so it is not asked twice (see `HttpSecurity::resolve_principal_with`).
///
/// The ordering is the whole access rule, and it changed in wave 1:
///
/// 1. **A credential that resolves to a live session or API key** - that
///    account, with its role and its key's scopes. Checked first, and it applies
///    on BOTH loopback and remote, because a caller who has identified
///    themselves has said who they are and their role is the honest answer.
/// 2. **A credential that was PRESENTED but did not resolve** - `Anonymous`,
///    everywhere, loopback included. This is what keeps revocation meaningful:
///    a revoked or expired key that still works because the caller happened to
///    be on localhost would make "revoke" a cosmetic verb.
/// 3. **No credential at all, peer is loopback** - `LocalTrusted`, full admin.
///    Same-machine access with nothing presented is the operator at their own
///    machine, which is what every pre-account install has always been.
/// 4. **No credential at all, peer is remote** - `Anonymous`.
///
/// Step 4 is the change, and it closes a hole that was reachable before this
/// wave: on a non-loopback bind, a request from the internet with NO credential
/// at all used to resolve to `LocalTrusted`, which meant full admin over the
/// open internet on an install that had never been told it was exposed. The
/// static bearer was also accepted remotely, so the legacy token - a value that
/// lives in a config file, in `docker inspect` output and in shell history - was
/// enough to administer the harness from any address that could reach the port.
///
/// **A consequence I should name rather than bury.** The obvious shape of
/// "loopback is admin" is to return `LocalTrusted` before looking at any
/// credential. That silently voids the account system on localhost: a VIEWER
/// signing in over loopback would hold admin, a READ-ONLY API key would be able
/// to mint a broader one, and "a viewer must not read the audit trail" would
/// stop being true exactly where an operator is most likely to be working. So
/// the credential is resolved FIRST, and locality only decides the fallback for
/// a caller who presented nothing.
///
/// `Anonymous` still holds NO capability at all, and step 4 must never be
/// softened back: "no credential", "a credential that expired", "a credential
/// for a disabled account" and "a credential nobody has heard of" are all the
/// same answer to a capability question, and none of them is a role.
fn resolve_principal_inner(
    security: &HttpSecurity,
    db: Option<&crate::db::HarnessDb>,
    token: Option<&str>,
    accounts_exist: bool,
    from_loopback: bool,
) -> Principal {
    let presented = token.filter(|t| !t.trim().is_empty());

    if let Some(tok) = presented {
        if accounts_exist {
            if let Some(db) = db {
                // A session first: it is the more specific claim and it carries a
                // role. THEN a scoped API key, because a key presents on the same
                // bearer header as a session and the session lookup is the common
                // case.
                if let Ok(Some(acct)) = db.find_account_by_session_token(tok) {
                    if !acct.disabled {
                        return Principal::Account {
                            account_id: acct.id,
                            username: acct.username,
                            role: acct.role,
                            server_scope: acct.server_scope,
                        };
                    }
                    // A disabled account's sessions were deleted with the
                    // disable, so reaching here at all means a stale digest.
                    return Principal::Anonymous;
                }
                if let Ok(Some((acct, scopes, key_name))) = db.find_account_by_api_key(tok) {
                    if !acct.disabled {
                        return Principal::ApiKey {
                            account_id: acct.id,
                            username: acct.username,
                            role: acct.role,
                            scopes,
                            key_name,
                            server_scope: acct.server_scope,
                        };
                    }
                    return Principal::Anonymous;
                }
            }
        } else {
            // No account system: the legacy static bearer is the whole story, and
            // it is a LOCAL credential - it grants nothing remotely (step 4
            // applies to it exactly as it applies to accounts).
            //
            // Locally it resolves to `LocalTrusted`, NOT `StaticToken`. A caller
            // who proves the token was previously handed Operator - everything
            // except `ManageSettings` - where presenting NOTHING AT ALL got them
            // admin. A credential that costs you privileges is one nobody should
            // present. So a CORRECT bearer from loopback stays admin, exactly as
            // a credential-less loopback caller is.
            //
            // The check still has to exist, and this is why a WONG bearer is
            // refused rather than waved through: rule 2 - a presented credential
            // that does not resolve is refused everywhere, loopback included - is
            // what makes rotating the token mean anything. Loosening it here would
            // let a rotated-away token keep working on the operator's own
            // machine, which is where it matters most.
            if from_loopback {
                if !security.auth_enabled() {
                    return Principal::LocalTrusted;
                }
                if let Some(expected) = security.effective_token() {
                    if tokens_match(tok, &expected) {
                        return Principal::LocalTrusted;
                    }
                }
                // A bearer is configured and this one did not match it.
                return Principal::Anonymous;
            }
        }
        // A credential was presented and nothing accepted it. Refused everywhere,
        // loopback included - see step 2 in the doc comment.
        return Principal::Anonymous;
    }

    // Nothing presented. Loopback is the operator's own machine.
    if from_loopback {
        Principal::LocalTrusted
    } else {
        Principal::Anonymous
    }
}


/// Middleware enforcing [`HttpSecurity`].
pub async fn security_middleware(
    State(security): State<HttpSecurity>,
    peer: Option<ConnectInfo<std::net::SocketAddr>>,
    mut req: Request<Body>,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    // The trust boundary, decided from the TCP peer and from nothing the client
    // sent. See `peer_is_loopback` for why no forwarding header is consulted.
    //
    // The extractor is OPTIONAL because a router that was not built with
    // `into_make_service_with_connect_info` carries no peer, and every in-process
    // test router in this repo is exactly that. Refusing such a request outright
    // would turn a missing extension into a 500 on the whole app.
    //
    // The fallback is not "loopback", it is a sound derivation:
    //
    //   * The peer is known - trust `peer_is_loopback`.
    //   * The peer is unknown AND we are bound to loopback - the kernel only
    //     accepted a loopback connection, so the caller IS local.
    //   * The peer is unknown AND we are NOT bound to loopback - fail CLOSED, as
    //     remote. An unwired router on a reachable interface must not hand out
    //     admin because it forgot to carry an extension.
    let from_loopback = match peer {
        Some(ConnectInfo(addr)) => peer_is_loopback(addr.ip()),
        None => security.require_loopback_host,
    };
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
        // ONE count, and the principal is resolved from it directly - the
        // identification step used to look the session up a second and third
        // time (see `resolve_principal_with`).
        let accounts_exist = security.account_count() > 0;
        let principal =
            security.resolve_principal_with(presented.as_deref(), accounts_exist, from_loopback);

        // 2a) Identification.
        //
        // `Anonymous` is the only "not authenticated" answer, and the principal
        // is authoritative - so this is ONE pattern match rather than a second
        // opinion on the same tokens. `resolve_principal_inner` puts a loopback
        // caller with no credential at `LocalTrusted`, which is not `Anonymous`,
        // and a remote caller at `Anonymous` unless a session or a scoped key
        // resolved. That is the whole access rule, stated once.
        //
        // It used to be stated twice, and the second copy was wrong: with no
        // accounts configured the middleware said "no token is configured, so
        // anything goes", which on a non-loopback bind authenticated a remote
        // caller with no credential while the principal beside it said
        // `Anonymous`. There is now nothing for the two to disagree about.
        let authenticated = !matches!(principal, Principal::Anonymous);
        if !authenticated {
            // Only a REMOTE caller can get here: loopback always resolves to
            // `LocalTrusted`. So the message is always about accounts, and the
            // "no accounts at all" case is worth its own sentence - an operator
            // who exposed the port needs to know that, not "invalid session".
            let msg = if accounts_exist {
                // The most common way to arrive here with a credential in hand is
                // the legacy static bearer, and telling that caller to "sign in"
                // sends them to the wrong fix.
                if security.presented_static_bearer(presented.as_deref()) {
                    "The static auth token is not an account. This request came from a \
                     non-local address, which requires a signed-in account with a role - \
                     create one and sign in, or reach this install from localhost."
                } else {
                    "Missing or invalid session. Sign in to continue."
                }
            } else {
                "This installation is reachable from a non-local address and has no \
                 accounts configured. Open it from localhost to create an account \
                 before accessing it remotely."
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
        // 2c) Server scope, for the routes whose PATH selects a server.
        //
        // A capability says what kind of act a caller may perform; it says
        // nothing about WHICH server the act lands on. The scope is recorded on
        // the account and was carried onto the principal, but nothing read it on
        // a request, so an invitation scoped to s1 produced an account that
        // could drive s2. This is that read, in the one place every
        // path-selecting route passes through; the body-selecting handlers call
        // the same decision through `require_server_scope`.
        if let Some(server_id) = server_id_in_path(&path) {
            if let Some(denial) = server_scope_denial(&principal, &server_id) {
                return crate::web::handlers::ApiError::from((StatusCode::FORBIDDEN, denial))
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

    /// The owner door is public for exactly the reason login is: it IS the
    /// credential, and a door that requires a session before you can sign in is
    /// not a door. The local display channel is public in the TABLE because the
    /// table cannot express 'only from loopback' - the handler enforces that
    /// instead, and it fails closed.
    #[test]
    fn the_owner_door_is_public_but_generating_it_is_not() {
        assert_eq!(
            post("/api/auth/owner"),
            None,
            "redeeming the code is the credential itself"
        );
        assert_eq!(
            get("/api/auth/owner-code"),
            None,
            "the loopback channel is gated in the handler"
        );
        assert_eq!(
            post("/api/auth/owner-code/generate"),
            Some(Capability::ManageAccounts),
            "minting a new owner code is account administration"
        );
        assert!(
            !AccountRole::Operator.has(Capability::ManageAccounts),
            "an operator must not be able to generate the standing local credential"
        );
    }

    /// An authenticated caller must be able to identify and un-identify itself
    /// whatever their role.
    ///
    /// A viewer who cannot sign out is a real defect: they are stuck signed in
    /// on a shared machine, and the catch-all write rule below would demand
    /// `manage_settings` for a POST if these were not named explicitly.
    /// Invitations: the door is public, administering them is admin-only.
    ///
    /// A reference token is a bounded delegation of an account's authority, so
    /// the routes that ISSUE one are the same class of authority as the routes
    /// that create accounts. The door that SPENDS one is the credential itself
    /// and is therefore public, exactly like login.
    #[test]
    fn reference_tokens_are_public_to_spend_and_admin_only_to_issue() {
        assert_eq!(
            post("/api/auth/reference"),
            None,
            "redeeming an invitation is the credential itself, so it must be public"
        );
        assert_eq!(
            get("/api/auth/reference-tokens"),
            Some(Capability::ManageAccounts),
            "listing invitations is account administration"
        );
        assert_eq!(
            post("/api/auth/reference-tokens"),
            Some(Capability::View),
            "MINTING needs a login but not admin: `may_grant` is the gate, and it only bites if a non-admin can reach the door"
        );
        assert_eq!(
            post("/api/auth/reference-tokens/ref-abc123/revoke"),
            Some(Capability::ManageAccounts),
            "revoking one is account administration"
        );
        // And an operator or viewer holds none of it.
        assert!(!AccountRole::Operator.has(Capability::ManageAccounts));
        assert!(!AccountRole::Viewer.has(Capability::ManageAccounts));
    }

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

    /// The mode-switch decision is the permission decision's twin: whoever may
    /// answer a blocked agent's tool prompt may answer its mode request. The
    /// direct toggle writes stored session state, so it is the same level as
    /// renaming or re-modelling a session.
    #[test]
    fn mode_switch_routes_mirror_their_decision_levels() {
        assert_eq!(
            post("/api/sessions/s1/mode-switch/r1/decision"),
            Some(Capability::DecidePermissions),
            "answering a mode switch is a decision on a blocked agent"
        );
        assert_eq!(
            post("/api/sessions/s1/modify-mode"),
            Some(Capability::ManageWorkspace),
            "the direct toggle writes stored session state"
        );
        assert!(
            !AccountRole::Viewer.has(Capability::DecidePermissions),
            "a viewer cannot answer what it cannot run"
        );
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

    /// Every route wave 8F added is NAMED here (wave 8F, Part 4).
    ///
    /// Deny-by-default means an unnamed route resolves to `View` on a read and
    /// `ManageSettings` on a write - so an unnamed route is not *open*, but it
    /// is also not *decided*, and "decided by whatever the fallback happens to
    /// say" is the failure mode this table exists to prevent. These assertions
    /// are the decision, written down.
    #[test]
    fn every_wave_8f_route_names_its_capability() {
        // Reading a provider is a key-FREE listing, so it is not a secrets read.
        assert_eq!(get("/api/providers"), Some(Capability::View));
        assert_eq!(get("/api/providers/nvidia"), Some(Capability::View));
        // Writing one decides where the user's data goes next, so it is the
        // same capability as choosing one.
        assert_eq!(post("/api/providers"), Some(Capability::ManageSettings));
        assert_eq!(
            route_capability(&axum::http::Method::DELETE, "/api/providers/nvidia"),
            Some(Capability::ManageSettings)
        );
        // Unchanged by this wave, and asserted so a refactor cannot move it.
        assert_eq!(post("/api/providers/active"), Some(Capability::ManageSettings));

        // Subagent definitions are a standing agent configuration, so they sit
        // with tool creation rather than with running an agent.
        assert_eq!(get("/api/subagents"), Some(Capability::View));
        assert_eq!(post("/api/subagents"), Some(Capability::ManageTools));

        // The standing objective (wave 12): reading is a View - it is one sentence
        // about what this install is for - and writing is ManageSettings, because
        // it changes what the AGENT does on every turn.
        assert_eq!(get("/api/goal"), Some(Capability::View));
        assert_eq!(post("/api/goal"), Some(Capability::ManageSettings));
        assert_eq!(
            route_capability(&axum::http::Method::DELETE, "/api/subagents/research"),
            Some(Capability::ManageTools)
        );
        // The live-subagent routes under a session are UNCHANGED: they belong to
        // the session, not to the install.
        assert_eq!(
            post("/api/sessions/s1/subagents/sub_1/stop"),
            Some(Capability::RunAgent)
        );
        // Reading one worker's sub-conversation is a View - it is the same
        // history the session's own `/history` read exposes, narrowed to one
        // worker - while the stop button next to it stays RunAgent.
        assert_eq!(
            get("/api/sessions/s1/subagents/sub_1"),
            Some(Capability::View)
        );
    }

    /// The wave 8F capability answer, as a test (Part 4).
    ///
    /// THE QUESTION: may the agent's own model loop be the caller of these
    /// routes? THE ANSWER THIS TEST PINS: a caller must hold an ADMIN-level
    /// capability, and the two roles that run agents - Operator and Viewer -
    /// do not, so the loop cannot reach them through any account credential.
    /// What it CAN do is drive a generic tool at the loopback API, and that
    /// request presents no credential and resolves to `LocalTrusted`; that is
    /// the pre-existing trust rule, it applies to `POST /api/config` today,
    /// and this wave neither widens nor narrows it. The harness's own
    /// `web_fetch` tool refuses loopback, link-local and private addresses by
    /// default, so the HTTP tool the model is given cannot reach this API.
    ///
    /// If this test ever fails, one of those three statements has become false.
    #[test]
    fn the_model_loop_cannot_reach_the_wave_8f_routes_through_an_account() {
        // An Operator runs agents but may not administer the install.
        assert!(
            !AccountRole::Operator.has(Capability::ManageSettings),
            "an operator must not be able to add a provider"
        );
        assert!(
            !AccountRole::Viewer.has(Capability::ManageTools),
            "a viewer must not be able to define a subagent"
        );
        assert_eq!(AccountRole::Viewer.capabilities().len(), 1);
        // An admin may, and that is the whole of the grant.
        assert!(AccountRole::Admin.has(Capability::ManageSettings));
        assert!(AccountRole::Admin.has(Capability::ManageTools));
        // A scoped key holds EXACTLY its scopes, so a key minted without
        // `manage_settings` cannot add a provider even on an admin account.
        let scoped = Principal::ApiKey {
            account_id: "a1".to_string(),
            username: "op".to_string(),
            role: AccountRole::Admin,
            scopes: vec![Capability::View, Capability::RunAgent],
            key_name: "k".to_string(),
            server_scope: vec![],
        };
        assert!(
            !scoped.can(Capability::ManageSettings),
            "a key holds exactly its scopes, and `manage_settings` is not one of them"
        );
        assert!(
            !scoped.can(Capability::ManageTools),
            "a key holds exactly its scopes, and `manage_tools` is not one of them"
        );
        // And a credential-less REMOTE caller holds nothing at all.
        assert!(!Principal::Anonymous.can(Capability::ManageSettings));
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

    /// The same log data must not be one capability through one URL and a
    /// stricter one through another: a viewer could always read any
    /// automation's logs through `/api/automation/logs?automation_id=`, so the
    /// per-id route's operator gate was false assurance.
    #[test]
    fn automation_log_reads_share_one_capability() {
        assert_eq!(get("/api/automation/logs"), Some(Capability::View));
        assert_eq!(get("/api/automations/a1/logs"), Some(Capability::View));
        // Everything that changes an automation stays operator-level.
        assert_eq!(post("/api/automations/a1/run"), Some(Capability::ManageAutomations));
        assert_eq!(post("/api/automations/a1/stop"), Some(Capability::ManageAutomations));
        assert_eq!(
            route_capability(&axum::http::Method::PATCH, "/api/automations/a1"),
            Some(Capability::ManageAutomations)
        );
        assert_eq!(
            route_capability(&axum::http::Method::DELETE, "/api/automations/a1"),
            Some(Capability::ManageAutomations)
        );
    }

    /// Routes that used to be decided only by the deny-by-default fallback are
    /// now named, so a later fallback change cannot move them silently.
    #[test]
    fn every_mounted_route_names_a_capability() {
        assert_eq!(get("/api/artifacts/shot.png"), Some(Capability::View));
        assert_eq!(get("/api/workspace/github-link"), Some(Capability::View));
        assert_eq!(get("/api/cost"), Some(Capability::View));
        assert_eq!(get("/api/sessions/s1/cost"), Some(Capability::View));
        assert_eq!(
            post("/api/security/privileged-shell"),
            Some(Capability::ManageSettings)
        );
        assert_eq!(
            post("/api/onboarding/complete"),
            Some(Capability::ManageSettings)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    // =====================================================================
    // Wave 1 - the loopback-admin / remote-must-have-an-account boundary
    // =====================================================================

    /// `::ffff:127.0.0.1` must read as loopback.
    ///
    /// A loopback IPv4 connection carried over a dual-stack socket arrives with
    /// that v4-mapped v6 form, and `Ipv6Addr::is_loopback()` says FALSE for it.
    /// Without the unwrap, the operator's own browser would be treated as remote
    /// and - because remote now requires an account - locked out of its own
    /// install. That is the worst possible failure mode for this change: a
    /// correct-looking hardening that bricks the thing it was meant to protect.
    #[test]
    fn w1_a_mapped_loopback_address_is_still_loopback() {
        for accepted in [
            "127.0.0.1".parse::<std::net::IpAddr>().unwrap(),
            "127.0.0.2".parse::<std::net::IpAddr>().unwrap(),
            "::1".parse::<std::net::IpAddr>().unwrap(),
            "::ffff:127.0.0.1".parse::<std::net::IpAddr>().unwrap(),
            "::ffff:127.9.9.9".parse::<std::net::IpAddr>().unwrap(),
        ] {
            assert!(
                peer_is_loopback(accepted),
                "{accepted} is the local machine and must be trusted"
            );
        }
        for rejected in [
            "10.0.0.5".parse::<std::net::IpAddr>().unwrap(),
            "100.64.0.1".parse::<std::net::IpAddr>().unwrap(), // Tailscale range
            "192.168.1.20".parse::<std::net::IpAddr>().unwrap(),
            "8.8.8.8".parse::<std::net::IpAddr>().unwrap(),
            "::ffff:10.0.0.5".parse::<std::net::IpAddr>().unwrap(),
            "2001:db8::1".parse::<std::net::IpAddr>().unwrap(),
        ] {
            assert!(
                !peer_is_loopback(rejected),
                "{rejected} is NOT the local machine and must not be trusted"
            );
        }
    }

    /// Loopback is admin, whatever the account system says.
    ///
    /// This is the rule the user asked for and it is deliberately ahead of the
    /// account check: it is also what makes an install with no accounts usable
    /// at all, and what lets an operator reach their own install to create the
    /// first account.
    #[test]
    fn w1_loopback_is_admin_even_when_accounts_exist() {
        let sec = HttpSecurity::from_config("tok", "127.0.0.1");
        // No credential presented: the operator at their own machine.
        assert!(
            matches!(
                resolve_principal_inner(&sec, None, None, true, true),
                Principal::LocalTrusted
            ),
            "a loopback peer presenting NOTHING must be full admin"
        );
        // A credential that resolves is that account, NOT a downgrade to admin and
        // NOT an upgrade: a viewer stays a viewer on loopback, which is what keeps
        // the role model meaningful where the operator actually works.
        //
        // And a credential that FAILS to resolve is refused - loopback included.
        // This is the half that makes "revoke" a real verb: a revoked key that
        // still works because the caller is on localhost would be a cosmetic
        // revocation. `None` for the db means nothing can resolve here, so a
        // presented token is a presented-and-unresolved token.
        assert!(
            matches!(
                resolve_principal_inner(&sec, None, Some("garbage"), true, true),
                Principal::Anonymous
            ),
            "a PRESENTED-but-unresolved credential must be refused even on loopback"
        );
    }

    /// A REMOTE peer on an install with no accounts must be denied.
    ///
    /// This is the hole this wave closes, and it was reachable before it: the old
    /// ordering answered "are there accounts?" first and fell through to
    /// `LocalTrusted` when there were none. On a non-loopback bind that handed
    /// full admin to anyone who could reach the port - config with credentials,
    /// tool execution, filesystem browse - with no credential whatsoever.
    ///
    /// It is pinned at the resolution layer AND at the middleware's own
    /// "authenticated" decision, because those were two independent statements of
    /// the same rule and only one of them was wrong. The other said
    /// "no token is configured, so anything goes".
    #[test]
    fn w1_a_remote_peer_with_no_accounts_is_not_admin() {
        let sec = HttpSecurity::from_config("", "0.0.0.0");
        let p = resolve_principal_inner(&sec, None, None, false, false);
        assert!(
            matches!(p, Principal::Anonymous),
            "a remote peer with no account system must get NO capability, got {p:?}"
        );
        assert!(
            !p.can(RouteCapability::ManageSettings),
            "and that must include the config surface, which holds credentials"
        );

        // A configured static bearer does not rescue a remote peer either: it is
        // a legacy operator credential for the LOCAL install, and it used to be
        // enough to administer the harness from any address that could reach it.
        let armed = HttpSecurity::from_config("tok", "0.0.0.0");
        let p2 = resolve_principal_inner(&armed, None, Some("tok"), false, false);
        assert!(
            matches!(p2, Principal::Anonymous),
            "the static bearer must not grant REMOTE access, got {p2:?}"
        );
    }

    /// A remote peer must hold a real account.
    ///
    /// The static bearer is explicitly NOT an account: it cannot be revoked per
    /// user, it carries no role, and it lives in places that get copied around.
    #[test]
    fn w1_a_remote_static_bearer_is_not_an_account() {
        let sec = HttpSecurity::from_config("tok", "0.0.0.0");
        let p = resolve_principal_inner(&sec, None, Some("tok"), true, false);
        assert!(
            matches!(p, Principal::Anonymous),
            "a remote request proving only the static bearer must be refused, got {p:?}"
        );
        // A remote request proving NOTHING is the same answer.
        assert!(matches!(
            resolve_principal_inner(&sec, None, None, true, false),
            Principal::Anonymous
        ));
    }
}
