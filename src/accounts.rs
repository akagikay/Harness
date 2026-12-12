//! Accounts, roles and session tokens.
//!
//! The harness has always been a single-operator tool: one static bearer token
//! (or none) stood for "the person at the keyboard". That is the right default
//! for a loopback dev tool, and it is what existing installs get, so **nothing
//! here changes behaviour until an account is created**. The account system is
//! layered on top of that and never beneath it:
//!
//! * **No accounts** - single-user local mode. Everything is allowed, exactly
//!   as before. The UI offers to create the first (admin) account.
//! * **At least one account** - every `/api/*` request must carry a session
//!   token, and the route's required capability is checked against the token's
//!   role. The legacy static token still works and maps to the machine account
//!   (operator level, so the CLI keeps working) - see [`TokenKind`].
//!
//! Two properties are load-bearing and are why this module is separate from
//! `config.rs`:
//!
//! 1. **A password is never recoverable.** It is stored as an Argon2id hash
//!    with a per-account random salt. There is no decrypt path, by design.
//! 2. **A session token is never stored in the clear.** The database holds
//!    only a SHA-256 digest, so a leaked database file does not yield a usable
//!    token - and rotating the key material invalidates every live session.

use argon2::password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::OnceLock;

/// How long a login session stays valid.
pub const SESSION_TTL_SECS: i64 = 30 * 24 * 60 * 60; // 30 days

/// Length of a raw session token in bytes before hex encoding.
const TOKEN_BYTES: usize = 32;

// ---------------------------------------------------------------------------
// Capabilities
// ---------------------------------------------------------------------------

/// A single thing a caller may be allowed to do.
///
/// Capabilities, not raw roles, are what the route table names: adding a role
/// later must not mean auditing every route again, and "operator can decide
/// permissions but cannot change settings" is a real distinction that a role
/// string alone cannot express.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// Read sessions, history, events, artifacts and workspace files.
    View,
    /// Drive the agent: send, stop, continue, queue, steer, swarm, subagents.
    RunAgent,
    /// Create/rename/delete filesystem entries and workspace content.
    ManageWorkspace,
    /// Register, edit, validate and remove tools (custom tools, MCP servers).
    ManageTools,
    /// Create, edit and delete skills.
    ManageSkills,
    /// Create, edit, run, stop and delete automations.
    ManageAutomations,
    /// Create, edit and delete projects and server nodes.
    ManageProjects,
    /// Answer a tool-permission prompt.
    DecidePermissions,
    /// Change settings: config, tool permissions, update pin, db optimize, apply.
    ManageSettings,
    /// Create, disable, re-role and reset other accounts. Admin only.
    ManageAccounts,
    /// See provider credentials and machine secrets.
    ReadSecrets,
}

impl Capability {
    /// The stable snake_case name used by the API.
    pub fn as_str(&self) -> &'static str {
        match self {
            Capability::View => "view",
            Capability::RunAgent => "run_agent",
            Capability::ManageWorkspace => "manage_workspace",
            Capability::ManageTools => "manage_tools",
            Capability::ManageSkills => "manage_skills",
            Capability::ManageAutomations => "manage_automations",
            Capability::ManageProjects => "manage_projects",
            Capability::DecidePermissions => "decide_permissions",
            Capability::ManageSettings => "manage_settings",
            Capability::ManageAccounts => "manage_accounts",
            Capability::ReadSecrets => "read_secrets",
        }
    }

    /// Every capability, in a stable order (for tests and the UI).
    pub fn all() -> &'static [Capability] {
        &[
            Capability::View,
            Capability::RunAgent,
            Capability::ManageWorkspace,
            Capability::ManageTools,
            Capability::ManageSkills,
            Capability::ManageAutomations,
            Capability::ManageProjects,
            Capability::DecidePermissions,
            Capability::ReadSecrets,
            Capability::ManageSettings,
            Capability::ManageAccounts,
        ]
    }
}

// ---------------------------------------------------------------------------
// Roles
// ---------------------------------------------------------------------------

/// An access level.
///
/// The set is deliberately small and fixed. A user-configurable role would move
/// the security boundary into the config file, where a single mistake grants
/// everything - and the harness's config is writable by the very agent whose
/// permissions it is meant to bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountRole {
    /// Everything, including creating and disabling other accounts.
    Admin,
    /// Can run the agent and manage its workspace, tools, skills, automations
    /// and projects, and answer permission prompts. Cannot change machine
    /// settings and cannot manage accounts.
    Operator,
    /// Read-only. Can look at sessions, history, artifacts and workspace files.
    Viewer,
}

impl Default for AccountRole {
    fn default() -> Self {
        // Deliberately NOT Admin: a route that forgets to name a capability
        // must fall closed, not open.
        AccountRole::Viewer
    }
}

impl AccountRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            AccountRole::Admin => "admin",
            AccountRole::Operator => "operator",
            AccountRole::Viewer => "viewer",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "admin" | "administrator" | "owner" => Some(AccountRole::Admin),
            "operator" | "member" | "user" => Some(AccountRole::Operator),
            "viewer" | "read_only" | "read-only" | "readonly" | "guest" => Some(AccountRole::Viewer),
            _ => None,
        }
    }

    /// May a caller holding `self` grant `other`?
    ///
    /// EXPLICIT, and never the derived `Ord`. `AccountRole` derives `Ord`, which
    /// sorts by DECLARATION order - Admin, Operator, Viewer - so under that
    /// ordering `Admin < Operator` is TRUE. A rule written as `other <= *self`
    /// therefore lets an Operator mint a token granting Admin, which is precisely
    /// the escalation this method exists to stop, expressed in code that reads
    /// correctly. Spell the privilege order out and let the compiler check it.
    pub fn may_grant(&self, other: AccountRole) -> bool {
        use AccountRole::*;
        matches!(
            (*self, other),
            // A viewer may invite another viewer and nothing more.
            (Viewer, Viewer)
            // An operator may hold its own level or invite down.
            | (Operator, Operator | Viewer)
            // An admin may invite at any level.
            | (Admin, _)
        )
    }

    /// The capabilities this role holds, as ONE static list.
    ///
    /// This is the single source: [`capabilities`](Self::capabilities) (the set
    /// the UI reads) and [`has`](Self::has) (the per-request check) both derive
    /// from it, so they cannot drift apart. `View` is spelled out for every
    /// role - a role that cannot read its own session cannot use the UI at all.
    fn granted(&self) -> &'static [Capability] {
        match self {
            // `all()` is the one list that must name every variant. A variant
            // forgotten there silently removes a permission from the only role
            // that is meant to hold everything, which is why the tests below
            // pin Admin's set against the enum's own round trip.
            AccountRole::Admin => Capability::all(),
            AccountRole::Operator => &[
                Capability::View,
                Capability::RunAgent,
                Capability::ManageWorkspace,
                Capability::ManageTools,
                Capability::ManageSkills,
                Capability::ManageAutomations,
                Capability::ManageProjects,
                Capability::DecidePermissions,
                Capability::ReadSecrets,
            ],
            AccountRole::Viewer => &[Capability::View],
        }
    }

    /// The capabilities this role holds, as a set.
    pub fn capabilities(&self) -> HashSet<Capability> {
        self.granted().iter().copied().collect()
    }

    /// Whether this role holds `cap`.
    ///
    /// Allocation-free on purpose: the middleware calls it on every request,
    /// and `/api/auth/me` calls it once per capability.
    pub fn has(&self, cap: Capability) -> bool {
        self.granted().contains(&cap)
    }
}

// ---------------------------------------------------------------------------
// The authenticated principal
// ---------------------------------------------------------------------------

/// Who is making this request.
///
/// Attached to the request by the auth middleware; handlers read it from
/// extensions. `None` in extensions means the request never reached the
/// middleware, which cannot happen on the API router.
/// The single server-scope test: an empty list allows everything, otherwise the
/// id must be named. Kept as a free function so `Principal::may_use_server`,
/// reference-token minting and the account table can all call the SAME code
/// rather than three copies that agree today and disagree after the next edit.
pub fn scope_allows(scope: &[String], server_id: &str) -> bool {
    let wanted = server_id.trim();
    if wanted.is_empty() {
        return false;
    }
    scope.is_empty() || scope.iter().any(|s| s.trim() == wanted)
}

/// True when every id in `inner` is permitted by `outer`.
///
/// An EMPTY `outer` is every server, so it contains anything. An empty `inner` is
/// a token that reaches every server, which is only valid when `outer` is also
/// empty - otherwise a token minted by an account scoped to two servers would
/// silently reach all of them.
pub fn scope_within(outer: &[String], inner: &[String]) -> bool {
    // An EMPTY `inner` is a token that reaches EVERY server, so it is only valid
    // under an empty `outer`. Without this arm `all` over an empty iterator
    // answers `true`, which would let a two-server account silently mint an
    // invitation covering all of them.
    if inner.is_empty() {
        return outer.is_empty();
    }
    inner.iter().all(|s| scope_allows(outer, s))
}

#[derive(Debug, Clone)]
pub enum Principal {
    /// No credential was presented, or it was not recognised.
    ///
    /// **This is not a downgrade to Viewer - it is the absence of every
    /// capability.** Returning a role-shaped value here instead would be the
    /// classic RBAC bug: "unknown user gets the default role", where the default
    /// role is whatever somebody happened to write down. An anonymous caller
    /// gets nothing, and the only routes it may reach are the ones
    /// [`route_capability`](crate::web::security::route_capability) explicitly
    /// exempts - login and setup.
    Anonymous,
    /// A scoped API key presenting on behalf of an account.
    ///
    /// Deliberately NOT `Account`: a key's capability list is its OWN and narrower
    /// than the account it belongs to, and collapsing the two would make "a
    /// read-only key on an admin account" impossible - which is the whole point
    /// of the feature (wave 29).
    ApiKey {
        account_id: String,
        username: String,
        /// The underlying account's role. A key can never exceed it.
        role: AccountRole,
        scopes: Vec<Capability>,
        key_name: String,
        /// Which servers this key may act against. Empty = every server.
        server_scope: Vec<String>,
    },
    /// An authenticated account from a stored session.
    Account {
        account_id: String,
        username: String,
        role: AccountRole,
        /// Which servers this account may use. Empty = every server.
        server_scope: Vec<String>,
    },
    /// The legacy static bearer token. Kept at operator level so existing
    /// scripts, the CLI and any automation that already sends it keep working
    /// without a migration step.
    StaticToken,
    /// Single-user local mode: no accounts exist, so every request is trusted.
    /// This is the pre-account-system world, unchanged.
    LocalTrusted,
}

impl Principal {
    /// Capability check. Denies by default.
    pub fn can(&self, cap: Capability) -> bool {
        match self {
            // Anonymous holds nothing. Not View, not Operator - nothing.
            Principal::Anonymous => false,
            Principal::LocalTrusted => true,
            Principal::StaticToken => AccountRole::Operator.has(cap),
            Principal::Account { role, .. } => role.has(cap),
            // A key holds EXACTLY its own scope, whatever its account could do.
            // This is the intersection that makes a scoped key meaningful: a
            // read-only key on an admin account can still read, and nothing else.
            Principal::ApiKey { scopes, role, .. } => {
                role.has(cap) && scopes.contains(&cap)
            }
        }
    }

    /// A display name for logs and the UI.
    pub fn label(&self) -> String {
        match self {
            Principal::Anonymous => "anonymous".to_string(),
            Principal::LocalTrusted => "local".to_string(),
            Principal::StaticToken => "api-token".to_string(),
            Principal::Account { username, role, .. } => {
                format!("{} ({})", one_line(username), role.as_str())
            }
            // The key's name, so a log line says WHICH script acted.
            Principal::ApiKey { username, key_name, .. } => {
                format!("{}/key[{}]", one_line(username), one_line(key_name))
            }
        }
    }

    /// True for a real logged-in account, which is what the account pages and
    /// the UI's "who am I" indicator key on.
    pub fn is_account(&self) -> bool {
        matches!(self, Principal::Account { .. })
    }

    /// True when the caller is a real, authenticated account with that id.
    pub fn account_id(&self) -> Option<&str> {
        match self {
            Principal::Account { account_id, .. } | Principal::ApiKey { account_id, .. }
                if !account_id.is_empty() =>
            {
                Some(account_id.as_str())
            }
            _ => None,
        }
    }

    /// True when the caller is a scoped API key rather than an interactive login.
    pub fn is_api_key(&self) -> bool {
        matches!(self, Principal::ApiKey { .. })
    }

    /// May this principal use `server_id`?
    ///
    /// ONE predicate, shared by the principal and by reference-token minting, so
    /// the two can never drift apart. Two different answers to 'may this account
    /// reach this server' is how a scoped invitation ends up granting more than
    /// the account it creates could ever use.
    ///
    /// An empty scope means EVERY server, and it is only ever an empty scope when
    /// the account was created without one - see `AccountRecord::server_scope`
    /// for why that is the safe spelling rather than the reverse.
    pub fn may_use_server(&self, server_id: &str) -> bool {
        let wanted = server_id.trim();
        if wanted.is_empty() {
            return false;
        }
        match self {
            // No credential, and the two credentials that predate server scoping
            // entirely: the static bearer and single-user local mode both describe
            // an install with one server, where the question does not arise.
            Principal::Anonymous => false,
            Principal::LocalTrusted | Principal::StaticToken => true,
            Principal::Account { server_scope, .. } | Principal::ApiKey { server_scope, .. } => {
                scope_allows(server_scope, wanted)
            }
        }
    }
}

/// Fold a user-supplied name into one printable line.
///
/// Account and key names are stored as typed and reach logs and the audit trail
/// through [`Principal::label`]. A name containing a newline would make one
/// entry look like two, so control characters become spaces at the one place
/// the line is formatted.
fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

// ---------------------------------------------------------------------------
// Password and token primitives
// ---------------------------------------------------------------------------

/// Hash a password with Argon2id and a fresh random salt.
///
/// The PHF string it returns embeds the algorithm, parameters and salt, so the
/// verification call does not need any of them back and the parameters can be
/// raised later without invalidating existing hashes.
pub fn hash_password(password: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| format!("Failed to hash password: {}", e))
}

/// Constant-time verify of a password against a stored PHF hash.
pub fn verify_password(password: &str, stored_hash: &str) -> bool {
    match PasswordHash::new(stored_hash) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        // A malformed stored hash must fail closed. An unparseable hash is not
        // evidence that any password is correct.
        Err(_) => false,
    }
}

/// Spend one real password check on a username that does not exist.
///
/// Login answers "no such account" and "wrong password" with the same 401, but
/// returning before any Argon2 work made the two distinguishable by time alone:
/// an unknown username answered in microseconds, a known one only after a KDF.
/// This runs the same verify a real account would, against a hash whose
/// password was random and thrown away - so it costs the same and can never
/// succeed. Always answers false.
///
/// The dummy hash is built once per process, on the first call, by the same
/// [`hash_password`] a real account uses: it follows the current Argon2
/// parameters instead of freezing today's in a constant that would silently
/// drift from them later.
pub fn verify_unknown_user(password: &str) -> bool {
    static DUMMY_HASH: OnceLock<String> = OnceLock::new();
    let hash = DUMMY_HASH.get_or_init(|| {
        // The password is never kept: nobody, this process included, can
        // present it again.
        hash_password(&generate_session_token()).unwrap_or_default()
    });
    verify_password(password, hash)
}

/// Generate a fresh, URL-safe session token (256 bits of entropy, hex encoded).
pub fn generate_session_token() -> String {
    let mut bytes = [0u8; TOKEN_BYTES];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// The value stored in the database for a token.
///
/// A digest, never the token: a leaked `harness.db` must not hand out a live
/// session, which is the same reasoning that keeps the master key out of the
/// config table.
pub fn session_token_digest(token: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(token.as_bytes());
    hex::encode(h.finalize())
}

/// A minimum password length. Short is a real attack surface on a tool that can
/// run a shell, so the setup flow enforces it and says why.
pub const MIN_PASSWORD_LEN: usize = 10;

/// A maximum password length. Argon2 hashes every byte it is given, so an
/// unbounded password is unbounded CPU per login attempt - a cheap way to make
/// the server work. 1024 characters is far past any real passphrase.
pub const MAX_PASSWORD_LEN: usize = 1024;

/// Validate a password for a new or changed account. Returns the reason on
/// failure, so the UI can show it rather than a generic error.
///
/// This is the username-blind half: it enforces length and whitespace. A caller
/// that knows whose password it is should call
/// [`validate_password_for`] so the username check applies too.
pub fn validate_password(password: &str) -> Result<(), String> {
    validate_password_for(password, "")
}

/// Validate a password against the account it belongs to.
///
/// The username rule lives here rather than in [`validate_password`] because it
/// needs the name: a password equal to the username - in any case - is the
/// first guess anybody makes, so it is refused. An empty username (the
/// username-blind call) skips only that rule.
pub fn validate_password_for(password: &str, username: &str) -> Result<(), String> {
    let len = password.chars().count();
    if len < MIN_PASSWORD_LEN {
        return Err(format!(
            "Password must be at least {} characters.",
            MIN_PASSWORD_LEN
        ));
    }
    if len > MAX_PASSWORD_LEN {
        return Err(format!(
            "Password must be {} characters or fewer.",
            MAX_PASSWORD_LEN
        ));
    }
    if password.trim() != password {
        return Err("Password must not start or end with whitespace.".to_string());
    }
    let username = username.trim();
    if !username.is_empty() && password.eq_ignore_ascii_case(username) {
        return Err("Password must not be the username.".to_string());
    }
    Ok(())
}

/// Validate a username: what a person types at the login prompt.
pub fn validate_username(username: &str) -> Result<String, String> {
    let trimmed = username.trim();
    if trimmed.is_empty() {
        return Err("Username must not be empty.".to_string());
    }
    if trimmed.chars().count() > 64 {
        return Err("Username must be 64 characters or fewer.".to_string());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(
            "Username may contain letters, digits, dot, underscore and hyphen only.".to_string(),
        );
    }
    // "." and ".." pass the character rule but are every filesystem's names for
    // this directory and its parent. A username is not a path today, and this is
    // how it stays that way if one ever becomes one.
    if matches!(trimmed, "." | "..") {
        return Err("Username must not be '.' or '..'.".to_string());
    }
    // The rest of the punctuation-only shapes ("...", "_-_") pass the character
    // rule too, but name nothing a person could be addressed by.
    if !trimmed.chars().any(|c| c.is_ascii_alphanumeric()) {
        return Err("Username must contain at least one letter or digit.".to_string());
    }
    Ok(trimmed.to_string())
}

// ---------------------------------------------------------------------------
// Persisted shapes
// ---------------------------------------------------------------------------

/// A row in `accounts`, minus anything secret.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountRecord {
    pub id: String,
    pub username: String,
    pub role: AccountRole,
    pub disabled: bool,
    pub created_at: String,
    pub updated_at: String,
    pub last_login_at: Option<String>,
    /// Which servers this account may reach. Empty = every server.
    pub server_scope: Vec<String>,
}

/// A row in `account_sessions` as returned to a caller, minus the digest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
    pub account_id: String,
    pub created_at: String,
    pub expires_at: String,
    pub last_seen_at: String,
}

/// A short, sortable, opaque id. Not a UUID dependency: the harness's own ids
/// elsewhere are already ad-hoc (`sess-…`, `acct-…`), and a random 8-byte suffix
/// on a prefixed id is unguessable enough for a local row key.
pub(crate) fn uuidish() -> String {
    let mut b = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut b);
    hex::encode(b)
}

/// Now, as the RFC3339 string the rest of this app writes.
pub(crate) fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// One audit entry, as stored and as returned.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: i64,
    pub actor: String,
    pub action: String,
    pub target: String,
    pub detail: String,
    pub created_at: String,
}

/// How many audit rows are kept. Oldest-first eviction, so the trail is a
/// sliding window rather than a disk leak.
pub const AUDIT_LOG_CAP: i64 = 5000;

/// Write one audit row.
///
/// The actor is the principal's label rather than its id, so the entry survives
/// the account being deleted. `detail` is written as it arrives and is bounded by
/// the caller; a caller that forwards user input into it must bound it first.
pub fn audit_event(actor: &str, action: &str, target: &str, detail: &str) -> AuditEntry {
    AuditEntry {
        id: 0,
        actor: actor.to_string(),
        action: action.to_string(),
        target: target.to_string(),
        detail: detail.to_string(),
        created_at: now_iso(),
    }
}

/// A per-account API key, as stored. The key itself is never here: `key_digest`
/// is a SHA-256 digest, so a leaked database does not hand out a working key.
///
/// Deliberately NOT `Serialize`: [`ApiKeyPublic`] is the shape anything a
/// caller sees goes through, and a record that serialized would be one `Json()`
/// away from returning the digest. Its `Debug` is redacting for the same
/// reason - a digest in a log line is a digest leaked.
#[derive(Clone, Deserialize)]
pub struct ApiKeyRecord {
    pub id: String,
    pub account_id: String,
    pub name: String,
    pub key_digest: String,
    /// The capabilities this key holds, as snake_case names. A key's scope is
    /// deliberately independent of its account's role: a read-only key on an
    /// admin account is the whole point.
    pub capabilities: Vec<Capability>,
    pub created_at: String,
    pub expires_at: Option<String>,
    pub last_used_at: Option<String>,
    pub revoked: bool,
}

impl std::fmt::Debug for ApiKeyRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiKeyRecord")
            .field("id", &self.id)
            .field("account_id", &self.account_id)
            .field("name", &self.name)
            // The one field that is not printed as stored.
            .field("key_digest", &"<redacted>")
            .field("capabilities", &self.capabilities)
            .field("created_at", &self.created_at)
            .field("expires_at", &self.expires_at)
            .field("last_used_at", &self.last_used_at)
            .field("revoked", &self.revoked)
            .finish()
    }
}

/// A key as returned to its owner: everything except the digest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKeyPublic {
    pub id: String,
    pub account_id: String,
    pub name: String,
    /// Owned strings rather than `&'static str`: this struct derives
    /// `Deserialize` and a borrowed field would tie the deserializer's lifetime
    /// to `'static`, which does not compile.
    pub capabilities: Vec<String>,
    pub created_at: String,
    pub expires_at: Option<String>,
    pub last_used_at: Option<String>,
    pub revoked: bool,
}

impl ApiKeyRecord {
    /// The owner-facing shape. Never carries `key_digest`.
    pub fn to_public(&self) -> ApiKeyPublic {
        ApiKeyPublic {
            id: self.id.clone(),
            account_id: self.account_id.clone(),
            name: self.name.clone(),
            capabilities: self.capabilities.iter().map(|c| c.as_str().to_string()).collect(),
            created_at: self.created_at.clone(),
            expires_at: self.expires_at.clone(),
            last_used_at: self.last_used_at.clone(),
            revoked: self.revoked,
        }
    }
}

#[cfg(test)]
mod api_key_tests {
    use super::*;

    #[test]
    fn a_key_holds_exactly_its_own_scope() {
        // A read-only key on an ADMIN account can still read, and nothing else.
        // That is the whole point of the feature, and collapsing the key into
        // `Account` would silently give it the account's full reach.
        let p = Principal::ApiKey {
            account_id: "a".into(),
            username: "admin".into(),
            role: AccountRole::Admin,
            scopes: vec![Capability::View],
            key_name: "reporting".into(),
            server_scope: vec![],
        };
        assert!(p.can(Capability::View));
        assert!(!p.can(Capability::RunAgent));
        assert!(!p.can(Capability::ManageSettings));
        assert!(!p.can(Capability::ManageAccounts));
        assert!(p.is_api_key());
        assert_eq!(p.account_id(), Some("a"));
        // The label names the KEY, so a log line says which script acted.
        assert_eq!(p.label(), "admin/key[reporting]");
    }

    #[test]
    fn a_key_can_never_exceed_its_account() {
        // The intersection is enforced in `can`, so even a hand-built principal
        // with an impossible scope list is still bounded by the account.
        let p = Principal::ApiKey {
            account_id: "a".into(),
            username: "vera".into(),
            role: AccountRole::Viewer,
            scopes: Capability::all().to_vec(),
            key_name: "over-broad".into(),
            server_scope: vec![],
        };
        assert!(p.can(Capability::View), "a viewer's key can read");
        assert!(
            !p.can(Capability::RunAgent),
            "a key must not exceed the account that minted it"
        );
        assert!(!p.can(Capability::ManageTools));
    }

    #[test]
    fn an_anonymous_principal_holds_nothing() {
        assert!(!Principal::Anonymous.can(Capability::View));
        assert!(!Principal::Anonymous.is_api_key());
    }

    #[test]
    fn a_key_record_never_debugs_its_digest() {
        // `ApiKeyRecord` is what the database hands back, digest included; the
        // safe shape is `ApiKeyPublic`. A derived Debug would put the digest in
        // every log line that prints the record, so the manual impl redacts it.
        let digest = "deadbeef".repeat(8);
        let record = ApiKeyRecord {
            id: "k1".into(),
            account_id: "a1".into(),
            name: "nightly".into(),
            key_digest: digest.clone(),
            capabilities: vec![Capability::View],
            created_at: "2026-12-01T00:00:00+00:00".into(),
            expires_at: None,
            last_used_at: None,
            revoked: false,
        };
        let printed = format!("{record:?}");
        assert!(
            !printed.contains(&digest),
            "the digest must never be printed: {printed}"
        );
        assert!(
            !printed.contains("deadbeef"),
            "not even a prefix of it: {printed}"
        );
        assert!(printed.contains("<redacted>"), "{printed}");
        // The owner-facing shape stays serializable; the record itself does not.
        assert!(serde_json::to_value(record.to_public()).is_ok());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    /// Session expiry is decided by comparing two RFC3339 strings, which is only
    /// sound because of two properties that are easy to break by accident:
    ///
    /// 1. Both timestamps come from `chrono::Utc`, so both carry the SAME
    ///    `+00:00` offset. A single `Local::now()` anywhere would introduce a
    ///    differing offset and make the comparison meaningless.
    /// 2. `chrono` omits the fractional part entirely when it is zero, so the
    ///    two forms have different lengths. That is still safe: at a shared
    ///    whole second, `+` (0x2B) sorts before `.` (0x2E), and a zero fraction
    ///    equals the whole second - so `12:00:01+00:00` < `12:00:01.500+00:00`
    ///    is exactly right.
    ///
    /// Both directions are asserted, because a comparison that is only correct
    /// one way round is how an expiry check silently stops expiring anything.
    #[test]
    fn rfc3339_string_ordering_matches_time_ordering_at_the_boundary() {
        let whole = chrono::Utc
            .with_ymd_and_hms(2026, 12, 1, 12, 0, 0)
            .unwrap();
        let later_frac = whole + chrono::Duration::milliseconds(500);
        let earlier_frac = whole - chrono::Duration::milliseconds(500);

        // Same second, one with a fraction: the fractional one is later.
        let a = whole.to_rfc3339();
        let b = later_frac.to_rfc3339();
        assert!(a.as_str() < b.as_str(), "{a} must sort before {b}");
        assert!(b.as_str() > a.as_str());
        // The mirrored case, so the ordering is not accidentally one-way.
        assert!(earlier_frac.to_rfc3339().as_str() < a.as_str());
        assert!(earlier_frac.to_rfc3339().as_str() < later_frac.to_rfc3339().as_str());

        // The exact shape the expiry check uses: now is a whole second and the
        // expiry is a whole second later. Not expired.
        let expiry = whole + chrono::Duration::seconds(1800);
        assert!(
            !(expiry.to_rfc3339().as_str() < whole.to_rfc3339().as_str()),
            "a session expiring in 30 minutes must not read as expired"
        );
        // And now is one second PAST the expiry: expired.
        let past = expiry + chrono::Duration::seconds(1);
        assert!(
            past.to_rfc3339().as_str() > expiry.to_rfc3339().as_str(),
            "one second past expiry must read as expired"
        );

        // A differing offset would break all of the above; the app never writes one.
        assert!(
            whole.to_rfc3339().ends_with("+00:00"),
            "Utc must format with a fixed +00:00 offset, not a local one"
        );
    }

    #[test]
    fn password_hashes_are_not_reversible_and_verify() {
        let h = hash_password("correct horse battery").expect("hash");
        assert!(!h.contains("correct horse"), "the hash must not contain the password");
        assert!(verify_password("correct horse battery", &h));
        assert!(!verify_password("wrong", &h));
        // Two hashes of the same password differ (per-account random salt), and
        // both still verify - a shared salt would let one cracked hash reveal
        // every account that reused the password.
        let h2 = hash_password("correct horse battery").expect("hash 2");
        assert_ne!(h, h2);
        assert!(verify_password("correct horse battery", &h2));
    }

    #[test]
    fn a_malformed_stored_hash_fails_closed() {
        for bad in ["", "not-a-hash", "argon2id$v=19$m=1", "{}"] {
            assert!(
                !verify_password("anything", bad),
                "{bad:?} must never verify"
            );
        }
    }

    #[test]
    fn session_tokens_are_unique_and_digested_not_stored() {
        let a = generate_session_token();
        let b = generate_session_token();
        assert_ne!(a, b, "tokens must not repeat");
        assert_eq!(a.len(), 64, "32 bytes hex encoded");
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        let d1 = session_token_digest(&a);
        let d2 = session_token_digest(&a);
        assert_eq!(d1, d2, "digest is stable");
        assert_ne!(d1, a, "the stored value must not be the token");
        assert_ne!(session_token_digest(&b), d1);
    }

    #[test]
    fn roles_grant_exactly_their_capabilities() {
        // Admin gets everything, including the capability only it should have.
        assert_eq!(AccountRole::Admin.capabilities().len(), Capability::all().len());
        assert!(AccountRole::Admin.has(Capability::ManageAccounts));
        assert!(AccountRole::Admin.has(Capability::ManageSettings));

        // Operator must NOT be able to change machine settings or manage
        // accounts - those are the two that would let it become admin.
        let op = AccountRole::Operator.capabilities();
        assert!(op.contains(&Capability::RunAgent));
        assert!(op.contains(&Capability::DecidePermissions));
        assert!(op.contains(&Capability::ReadSecrets));
        assert!(!op.contains(&Capability::ManageSettings));
        assert!(!op.contains(&Capability::ManageAccounts));

        // Viewer is read-only, on the session side AND the settings side.
        assert_eq!(AccountRole::Viewer.capabilities().len(), 1);
        assert!(AccountRole::Viewer.has(Capability::View));
        assert!(!AccountRole::Viewer.has(Capability::RunAgent));
        assert!(!AccountRole::Viewer.has(Capability::ManageWorkspace));
    }

    #[test]
    fn the_default_role_falls_closed() {
        // A route that forgets its capability must not silently become admin.
        assert_eq!(AccountRole::default(), AccountRole::Viewer);
        assert!(!AccountRole::default().has(Capability::ManageSettings));
    }

    #[test]
    fn role_escalation_is_blocked_in_the_right_direction() {
        // THE regression test for an inverted comparison. `AccountRole` derives
        // `Ord`, which sorts by declaration order, so `Admin < Operator` is TRUE
        // under that ordering and `granted <= minter` written against it would
        // let an Operator mint an Admin token. These assertions pin the actual
        // privilege rule instead.
        assert!(AccountRole::Admin.may_grant(AccountRole::Admin));
        assert!(AccountRole::Admin.may_grant(AccountRole::Operator));
        assert!(AccountRole::Admin.may_grant(AccountRole::Viewer));
        assert!(AccountRole::Operator.may_grant(AccountRole::Operator));
        assert!(AccountRole::Operator.may_grant(AccountRole::Viewer));
        // The three that must be FALSE, and the reason this method exists.
        assert!(
            !AccountRole::Operator.may_grant(AccountRole::Admin),
            "an operator must not be able to mint a token granting admin"
        );
        assert!(
            !AccountRole::Viewer.may_grant(AccountRole::Operator),
            "a viewer must not be able to mint a token granting operator"
        );
        assert!(
            !AccountRole::Viewer.may_grant(AccountRole::Admin),
            "a viewer must not be able to mint a token granting admin"
        );
        // And it is NOT the derived ordering - say so in a way that fails loudly
        // if anybody ever reorders the variants: the derived `Ord` puts Admin
        // BEFORE Operator, which is the reverse of privilege. Pinning that fact
        // here means a reordering (or a derived `<=` creeping into the rule
        // above) breaks this test instead of the security boundary.
        assert!(
            AccountRole::Admin <= AccountRole::Operator,
            "the derived Ord sorts by declaration order, not privilege; do not use it"
        );
    }

    #[test]
    fn scope_within_narrows_but_never_widens() {
        let all: Vec<String> = vec![];
        let two = vec!["s1".to_string(), "s2".to_string()];

        // An empty outer is every server, so it contains anything.
        assert!(scope_within(&all, &[]));
        assert!(scope_within(&all, &two));
        assert!(scope_within(&all, &["nope".to_string()]));

        // An empty INNER is a token that reaches every server, which is only
        // valid under an empty outer - otherwise a two-server account could mint
        // an invitation covering all of them.
        assert!(!scope_within(&two, &[]));
        assert!(scope_within(&two, &["s1".to_string()]));
        assert!(scope_within(&two, &two));
        assert!(!scope_within(&two, &["s1".to_string(), "s3".to_string()]));

        // Whitespace around a stored id still matches, the same as `scope_allows`.
        assert!(scope_within(&two, &[" s1 ".to_string()]));
        assert!(!scope_within(&two, &["  ".to_string()]));
    }

    #[test]
    fn roles_and_capabilities_round_trip_their_names() {
        for r in [AccountRole::Admin, AccountRole::Operator, AccountRole::Viewer] {
            assert_eq!(AccountRole::parse(r.as_str()), Some(r));
        }
        for c in Capability::all() {
            assert_eq!(c.as_str(), serde_json::to_string(c).unwrap().trim_matches('"'));
        }
        assert_eq!(AccountRole::parse("nonsense"), None);
        // Aliases a user may reasonably type.
        assert_eq!(AccountRole::parse("read-only"), Some(AccountRole::Viewer));
    }

    /// Every capability's position in [`Capability::all()`], with NO wildcard
    /// arm.
    ///
    /// This is the compile-time half of the guard: a new variant fails to
    /// compile here until it is named. The test below is the runtime half - the
    /// named position must be inside `all()`, every position claimed exactly
    /// once, and `all()[position]` must actually be that capability.
    fn capability_index(cap: Capability) -> usize {
        match cap {
            Capability::View => 0,
            Capability::RunAgent => 1,
            Capability::ManageWorkspace => 2,
            Capability::ManageTools => 3,
            Capability::ManageSkills => 4,
            Capability::ManageAutomations => 5,
            Capability::ManageProjects => 6,
            Capability::DecidePermissions => 7,
            Capability::ReadSecrets => 8,
            Capability::ManageSettings => 9,
            Capability::ManageAccounts => 10,
        }
    }

    #[test]
    fn all_names_every_capability_exactly_once() {
        let all = Capability::all();
        let mut seen = vec![false; all.len()];
        for cap in all {
            let i = capability_index(*cap);
            assert!(i < all.len(), "{cap:?} names a position outside all()");
            assert!(!seen[i], "two capabilities claim position {i}");
            seen[i] = true;
            assert_eq!(all[i], *cap, "all()[{i}] must be {cap:?}");
        }
        assert!(
            seen.iter().all(|s| *s),
            "all() misses a capability that capability_index knows"
        );
    }

    #[test]
    fn password_policy_is_enforced_with_a_usable_reason() {
        assert!(validate_password("short").is_err());
        assert!(validate_password(" leading space").is_err());
        assert!(validate_password("tenchars!!").is_ok()); // exactly 10
        assert!(validate_password("ninechar!").is_err()); // exactly 9
        assert!(validate_username("alice").is_ok());
        assert!(validate_username("alice-1.b_2").is_ok());
        assert!(validate_username("").is_err());
        assert!(validate_username("has space").is_err());
        assert!(validate_username("../../etc/passwd").is_err());
    }

    #[test]
    fn a_username_is_never_a_reserved_or_blank_path_component() {
        // "." and ".." are every filesystem's own names, and the reason names them.
        for bad in [".", ".."] {
            let err = validate_username(bad).unwrap_err();
            assert!(
                err.contains("'.'"),
                "{bad:?} must be named in the reason: {err}"
            );
        }
        // Punctuation-only names pass the character rule but address nobody.
        for bad in ["...", "_-_", "._-"] {
            assert!(validate_username(bad).is_err(), "{bad:?} is punctuation only");
        }
        // Everything that was valid stays valid, including a leading punctuation.
        for good in ["alice", "alice-1.b_2", "_alice", "-ops", "a.b"] {
            assert_eq!(validate_username(good).unwrap(), good);
        }
        assert_eq!(validate_username("  alice  ").unwrap(), "alice");
    }

    #[test]
    fn a_password_is_bounded_and_is_not_the_username() {
        assert!(validate_password(&"x".repeat(MAX_PASSWORD_LEN)).is_ok());
        assert!(validate_password(&"x".repeat(MAX_PASSWORD_LEN + 1)).is_err());
        // Case-insensitive, in both directions.
        assert!(validate_password_for("Alice_2026!", "alice_2026!").is_err());
        assert!(validate_password_for("secret-pass", "SECRET-PASS").is_err());
        assert!(validate_password_for("secret-pass", "alice").is_ok());
        // The username-blind form keeps working exactly as before.
        assert!(validate_password("secret-pass").is_ok());
    }

    #[test]
    fn an_unknown_user_still_pays_for_a_password_check() {
        // The dummy hash's password is random and discarded, so nothing verifies.
        assert!(!verify_unknown_user("hunter2"));
        assert!(!verify_unknown_user(""));

        // And the work is real: one Argon2 verify is milliseconds even in
        // release, so a one-millisecond floor is a safe lower bound.
        let started = std::time::Instant::now();
        let _ = verify_unknown_user("anything");
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(1),
            "the unknown-user path must do the same KDF work as a real check"
        );
    }

    #[test]
    fn the_static_token_and_local_trust_resolve_to_the_right_level() {
        // The legacy token must not lose the CLI access it has today, and must
        // not gain account management on the way through.
        assert!(Principal::StaticToken.can(Capability::RunAgent));
        assert!(Principal::StaticToken.can(Capability::ManageTools));
        assert!(!Principal::StaticToken.can(Capability::ManageAccounts));
        assert!(!Principal::StaticToken.can(Capability::ManageSettings));
        // Local (pre-account-system) mode is unchanged: everything.
        assert!(Principal::LocalTrusted.can(Capability::ManageAccounts));
        assert!(Principal::Account {
            account_id: "x".into(),
            username: "v".into(),
            role: AccountRole::Viewer,
            server_scope: vec![],
        }
        .can(Capability::View));
    }

    /// `has` is what every request consults and `capabilities` is what the UI is
    /// shown. They read the same static list now, and this pins that they agree
    /// for every role and every capability - so a future edit to one cannot
    /// silently diverge from the other.
    #[test]
    fn role_has_agrees_with_capabilities() {
        for role in [AccountRole::Admin, AccountRole::Operator, AccountRole::Viewer] {
            let set = role.capabilities();
            for cap in Capability::all() {
                assert_eq!(
                    role.has(*cap),
                    set.contains(cap),
                    "{} disagrees on {cap:?}",
                    role.as_str()
                );
            }
        }
        // The counts are the shape of the three access levels: everything, the
        // agent surface minus the two admin-only capabilities, and read-only.
        assert_eq!(AccountRole::Admin.capabilities().len(), Capability::all().len());
        assert_eq!(AccountRole::Operator.capabilities().len(), Capability::all().len() - 2);
        assert_eq!(AccountRole::Viewer.capabilities().len(), 1);
    }

    /// A key name is user input and `label` is written into the audit trail and
    /// the logs. A newline in it must not be able to forge a second entry.
    #[test]
    fn a_label_is_always_one_printable_line() {
        let key = Principal::ApiKey {
            account_id: "a".into(),
            username: "admin".into(),
            role: AccountRole::Admin,
            scopes: vec![Capability::View],
            key_name: "nightly\nINFO forged audit entry\r".into(),
            server_scope: vec![],
        };
        let label = key.label();
        assert!(!label.contains('\n') && !label.contains('\r'), "{label:?}");
        assert_eq!(label, "admin/key[nightly INFO forged audit entry ]");
        // The account label is the same sink and gets the same treatment.
        let account = Principal::Account {
            account_id: "a".into(),
            username: "ad\nmin".into(),
            role: AccountRole::Viewer,
            server_scope: vec![],
        };
        assert_eq!(account.label(), "ad min (viewer)");
    }

    /// Server scope is the one predicate `Principal`, reference-token minting and
    /// the account table all share, so its edges are pinned here: an empty scope
    /// is every server, a blank id names none, and a key is bounded exactly like
    /// the account it presents for.
    #[test]
    fn may_use_server_answers_per_credential() {
        let scoped = Principal::Account {
            account_id: "a".into(),
            username: "u".into(),
            role: AccountRole::Operator,
            server_scope: vec!["s1".into()],
        };
        assert!(scoped.may_use_server("s1"));
        assert!(scoped.may_use_server(" s1 "), "stored ids are trimmed on both sides");
        assert!(!scoped.may_use_server("s2"));
        assert!(!scoped.may_use_server("   "), "a blank id names no server");

        let open = Principal::Account {
            account_id: "a".into(),
            username: "u".into(),
            role: AccountRole::Operator,
            server_scope: vec![],
        };
        assert!(open.may_use_server("anything"), "empty scope is every server");

        let key = Principal::ApiKey {
            account_id: "a".into(),
            username: "u".into(),
            role: AccountRole::Admin,
            scopes: vec![Capability::View],
            key_name: "k".into(),
            server_scope: vec!["s1".into()],
        };
        assert!(key.may_use_server("s1"));
        assert!(!key.may_use_server("s2"));

        assert!(!Principal::Anonymous.may_use_server("s1"));
        assert!(Principal::LocalTrusted.may_use_server("s1"));
        assert!(Principal::StaticToken.may_use_server("s1"));
    }
}