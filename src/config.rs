use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionLevel {
    Allow,
    Ask,
    Deny,
}

impl Default for PermissionLevel {
    fn default() -> Self {
        PermissionLevel::Allow
    }
}

impl PermissionLevel {
    /// The stable snake_case name used by the API and the config file.
    pub fn as_str(&self) -> &'static str {
        match self {
            PermissionLevel::Allow => "allow",
            PermissionLevel::Ask => "ask",
            PermissionLevel::Deny => "deny",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    Safe,       // Ask before bash and workspace-write custom tools
    #[serde(alias = "auto")]
    Auto,       // Allow ReadOnly/WorkspaceWrite/Meta; Ask for ShellOrNetwork/HighRisk
    Autonomous, // Auto-approve safe and configured operations (hands-free)
    #[serde(alias = "yolo")]
    Yolo,       // Allow all tools unless overridden by rules
    ReadOnly,   // Disallow bash, write_file, edit_file, and mutating/network contracts
}

impl Default for PermissionMode {
    fn default() -> Self {
        PermissionMode::Safe
    }
}

impl PermissionMode {
    /// The stable snake_case name used by the API and the config file.
    pub fn as_str(&self) -> &'static str {
        match self {
            PermissionMode::Safe => "safe",
            PermissionMode::Auto => "auto",
            PermissionMode::Autonomous => "autonomous",
            PermissionMode::Yolo => "yolo",
            PermissionMode::ReadOnly => "read_only",
        }
    }
}

/// Every field falls back to [`Default`] when the stored JSON predates it.
///
/// The struct has grown a policy field at least once (`web_policy`), and a
/// required field here fails the WHOLE config row's parse - which the loader
/// treats as a corrupt row and recovers from defaults, silently losing the
/// operator's saved settings. A missing policy is a policy that was never
/// configured, so the shipped default is the only honest answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PermissionsConfig {
    #[serde(default)]
    pub mode: PermissionMode,
    pub bash_policy: PermissionLevel,
    pub file_write_policy: PermissionLevel,
    pub file_read_policy: PermissionLevel,
    pub web_policy: PermissionLevel,
    #[serde(default)]
    pub rules: HashMap<String, PermissionLevel>,
}

impl Default for PermissionsConfig {
    fn default() -> Self {
        Self {
            mode: PermissionMode::Safe,
            bash_policy: PermissionLevel::Ask,
            file_write_policy: PermissionLevel::Allow,
            file_read_policy: PermissionLevel::Allow,
            web_policy: PermissionLevel::Allow,
            rules: HashMap::new(),
        }
    }
}

/// The name groups a tool can belong to.
///
/// ONE table, [`group_for_tool`], is the authority on membership. Both the
/// contract path ([`PermissionsConfig::policy_for_contract`]) and the
/// no-contract fallback ([`PermissionsConfig::for_tool`]) read it, because they
/// used to carry their own copies of these lists and drifted: Auto answered
/// `Allow` for a tool that the other path asked about. A group is a fact about
/// the tool, not about the mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolGroup {
    /// Runs commands on the machine.
    Bash,
    /// Mutates files in the workspace.
    FileWrite,
    /// Reads files, or the machine.
    FileRead,
    /// Reaches the network.
    Web,
}

/// The group a tool name belongs to, or `None` when no table knows it.
///
/// This is the ONLY list of tool names in the permission code: a new builtin is
/// added here once and every mode sees it.
fn group_for_tool(tool: &str) -> Option<ToolGroup> {
    match tool {
        "bash" => Some(ToolGroup::Bash),
        "write_file" | "edit_file" | "create_artifact" => Some(ToolGroup::FileWrite),
        "read_file" | "list_dir" | "grep_search" | "sys_info" => Some(ToolGroup::FileRead),
        "web_search" | "web_fetch" | "browser_ui" => Some(ToolGroup::Web),
        _ => None,
    }
}

impl PermissionsConfig {
    /// The policy field that governs one group.
    fn group_policy(&self, group: ToolGroup) -> PermissionLevel {
        match group {
            ToolGroup::Bash => self.bash_policy,
            ToolGroup::FileWrite => self.file_write_policy,
            ToolGroup::FileRead => self.file_read_policy,
            ToolGroup::Web => self.web_policy,
        }
    }

    /// Resolve a tool's permission WITHOUT a declared contract.
    ///
    /// This is the fallback `loop_runner` uses only when the registry has no
    /// contract for the name, so the tool's capabilities are unknown. It
    /// therefore fails CLOSED: a name no group knows asks for approval in every
    /// mode (a per-tool rule can still allow it), because pre-approving
    /// something nobody described is exactly the fail-open this path used to
    /// have. Known names keep their mode's answers.
    pub fn for_tool(&self, tool: &str) -> PermissionLevel {
        if let Some(&override_level) = self.rules.get(tool) {
            return override_level;
        }
        let Some(group) = group_for_tool(tool) else {
            return PermissionLevel::Ask;
        };
        match self.mode {
            PermissionMode::Yolo => PermissionLevel::Allow,
            PermissionMode::ReadOnly => match group {
                // The mutating local tools are refused outright, as before.
                ToolGroup::Bash | ToolGroup::FileWrite => PermissionLevel::Deny,
                // A web tool is not read-only in the sense this mode can check
                // without a contract: `browser_ui` acts on the outside world.
                // `web_search`/`web_fetch` are contract-ReadOnly and the
                // contract path allows them; with no contract a human decides,
                // which is the fail-closed answer.
                ToolGroup::Web => PermissionLevel::Ask,
                ToolGroup::FileRead => {
                    if self.file_read_policy == PermissionLevel::Deny {
                        PermissionLevel::Deny
                    } else {
                        PermissionLevel::Allow
                    }
                }
            },
            PermissionMode::Auto => match group {
                ToolGroup::Bash | ToolGroup::Web => {
                    if self.group_policy(group) == PermissionLevel::Deny {
                        PermissionLevel::Deny
                    } else {
                        PermissionLevel::Ask
                    }
                }
                ToolGroup::FileWrite | ToolGroup::FileRead => {
                    if self.group_policy(group) == PermissionLevel::Deny {
                        PermissionLevel::Deny
                    } else {
                        PermissionLevel::Allow
                    }
                }
            },
            // Autonomous is hands-free for what it knows, but a `deny` on a
            // group is still an explicit refusal - exactly as on the contract
            // path.
            PermissionMode::Autonomous => {
                if self.group_policy(group) == PermissionLevel::Deny {
                    PermissionLevel::Deny
                } else {
                    PermissionLevel::Allow
                }
            }
            PermissionMode::Safe => self.group_policy(group),
        }
    }

    /// Resolve effective permission policy for a tool using its declared `ToolContract` permission tier.
    pub fn policy_for_contract(
        &self,
        tool_name: &str,
        default_perm: &crate::plugins::contract::ToolPermission,
    ) -> PermissionLevel {
        use crate::plugins::contract::ToolPermission;

        if let Some(&override_level) = self.rules.get(tool_name) {
            return override_level;
        }
        let group = group_for_tool(tool_name);

        match self.mode {
            PermissionMode::Yolo => PermissionLevel::Allow,
            // A `deny` on a named group is an explicit operator refusal in both
            // modes that check it, and must not be downgraded to `ask`: a denial
            // that can be approved by a human is not a denial. The group table
            // knows which tools a policy governs; everything else is the tier's.
            //
            // Autonomous used to answer `Allow` for anything outside the four
            // groups, which was a fail-open: adding a HighRisk tool (a new MCP
            // server, a custom tool, a future builtin) silently granted it
            // hands-free execution while the mode's own documentation promised
            // "auto-approve safe and configured operations". A tool nobody
            // thought about is precisely the one that should not be pre-approved.
            PermissionMode::Autonomous => {
                if group.is_some_and(|g| self.group_policy(g) == PermissionLevel::Deny) {
                    return PermissionLevel::Deny;
                }
                match default_perm {
                    ToolPermission::ReadOnly | ToolPermission::Meta => PermissionLevel::Allow,
                    ToolPermission::WorkspaceWrite => {
                        if self.file_write_policy == PermissionLevel::Deny {
                            PermissionLevel::Deny
                        } else {
                            PermissionLevel::Allow
                        }
                    }
                    ToolPermission::ShellOrNetwork => match group {
                        // A known shell/web tool is a configured operation:
                        // Autonomous is hands-free for it, as `for_tool`
                        // already answered, unless its own group is Deny
                        // (handled above).
                        Some(ToolGroup::Bash | ToolGroup::Web) => PermissionLevel::Allow,
                        // An unknown shell/network tool cannot be told apart
                        // from a web tool, so an explicit web Deny denies it
                        // rather than downgrading to an approvable Ask.
                        // Otherwise it fails closed: Ask, never pre-approved.
                        None if self.web_policy == PermissionLevel::Deny => PermissionLevel::Deny,
                        _ => PermissionLevel::Ask,
                    },
                    ToolPermission::HighRisk => PermissionLevel::Ask,
                }
            }
            // Auto is the tier-driven mode; with the shipped defaults (nothing
            // denied) every answer is the tier answer, unchanged.
            PermissionMode::Auto => {
                if group.is_some_and(|g| self.group_policy(g) == PermissionLevel::Deny) {
                    return PermissionLevel::Deny;
                }
                match default_perm {
                    ToolPermission::ReadOnly
                    | ToolPermission::WorkspaceWrite
                    | ToolPermission::Meta => PermissionLevel::Allow,
                    ToolPermission::ShellOrNetwork | ToolPermission::HighRisk => {
                        PermissionLevel::Ask
                    }
                }
            }
            PermissionMode::ReadOnly => match default_perm {
                ToolPermission::ReadOnly | ToolPermission::Meta => {
                    if group == Some(ToolGroup::FileRead)
                        && self.file_read_policy == PermissionLevel::Deny
                    {
                        PermissionLevel::Deny
                    } else {
                        PermissionLevel::Allow
                    }
                }
                ToolPermission::WorkspaceWrite
                | ToolPermission::ShellOrNetwork
                | ToolPermission::HighRisk => PermissionLevel::Deny,
            },
            PermissionMode::Safe => match group {
                Some(group) => self.group_policy(group),
                None => match default_perm {
                    ToolPermission::ReadOnly | ToolPermission::Meta => PermissionLevel::Allow,
                    ToolPermission::WorkspaceWrite
                    | ToolPermission::ShellOrNetwork
                    | ToolPermission::HighRisk => PermissionLevel::Ask,
                },
            },
        }
    }
}

fn default_reasoning_effort() -> String {
    "high".to_string()
}

fn default_display_verbosity() -> String {
    "compact".to_string()
}

/// The motion level an install with no stored answer lands on. The browser
/// consults `prefers-reduced-motion` before a choice is stored, so an operator
/// who never picked is not forced into full motion by the default alone.
fn default_ui_motion() -> String {
    "full".to_string()
}

pub fn normalize_display_verbosity(val: &str) -> String {
    match val.trim().to_ascii_lowercase().as_str() {
        "compact" | "balanced" | "verbose" => val.trim().to_ascii_lowercase(),
        _ => default_display_verbosity(),
    }
}

pub fn normalize_ui_motion(val: &str) -> String {
    match val.trim().to_ascii_lowercase().as_str() {
        "full" | "reduced" | "disabled" => val.trim().to_ascii_lowercase(),
        _ => default_ui_motion(),
    }
}

fn default_send_mode() -> String {
    "queue".to_string()
}

/// The theme every existing install is showing. An absent or unknown key must
/// resolve to this rather than to some guess, because re-theming a running
/// operator's console without being asked is not a neutral act.
fn default_theme() -> String {
    "dark".to_string()
}

/// Normalise a theme name against the themes that exist.
///
/// The builtin half answers `dark` for anything unknown, as it always has. The
/// custom half is new: an operator-authored theme is a real theme, and a slug
/// that is not in the map is the only kind of unknown left. Both halves are
/// needed because a config that says `theme: "sepia"` used to be silently
/// re-themed to dark, which is exactly the operator's-typo-looks-like-a-UI-bug
/// failure the comment above the call site describes.
pub fn normalize_theme(val: &str, custom_themes: &HashMap<String, crate::ui_infra::Theme>) -> String {
    let lowered = val.trim().to_ascii_lowercase();
    // A builtin answers its CANONICAL slug, so `day` is stored as `light` and a
    // config never carries two names for one palette.
    let builtin = crate::ui_infra::Theme::by_name(&lowered).slug().to_string();
    if builtin != "dark" || lowered == "dark" {
        return builtin;
    }
    // An unknown builtin AND a known custom slug. Unknown-and-uncustom answers
    // dark, so a typo still resolves to what every install is showing.
    if custom_themes.contains_key(&lowered) {
        return lowered;
    }
    default_theme()
}

pub fn normalize_send_mode(val: &str) -> String {
    match val.trim().to_ascii_lowercase().as_str() {
        "steer" => "steer".to_string(),
        _ => default_send_mode(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomProvider {
    pub id: String,
    pub name: String,
    pub api_base: String,
    pub api_key: String,
    pub default_model: String,
    #[serde(default)]
    pub is_active: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

// ---------------------------------------------------------------------------
// A provider that belongs to ONE account
// ---------------------------------------------------------------------------

/// The prefix on the provider id an account's own provider resolves to.
///
/// A namespaced prefix rather than the bare account id, because the id is what
/// `resolve_provider_credentials` matches against `CustomProvider::id` when a
/// hint is presented: a session whose recorded `provider_id` happened to be a
/// bare account id must never be able to collide with an install-wide provider
/// someone named after it. The prefix makes an account-owned provider
/// irrefutably distinguishable from an install-wide one.
pub const ACCOUNT_PROVIDER_ID_PREFIX: &str = "account:";

/// The provider id an account's own provider resolves to.
pub fn account_provider_id(account_id: &str) -> String {
    format!("{ACCOUNT_PROVIDER_ID_PREFIX}{}", account_id.trim())
}

/// The shortest credential the per-account provider route will store.
///
/// A trivially short key is almost always a paste accident, and storing it
/// makes every later turn fail with a confusing 401 - the exact cost the
/// redaction round-trip paid the last time. Refused for the same reason a
/// password policy is enforced: at the WRITE, where the caller can fix it,
/// rather than at every turn afterwards.
pub const MIN_ACCOUNT_PROVIDER_KEY_LEN: usize = 8;

/// True when `value` is the redaction marker rather than a real credential.
pub fn is_redaction_marker(value: &str) -> bool {
    value.trim() == crate::secret_redaction::SECRET_REDACTED
}

/// The redaction marker, under the name config callers use.
///
/// [`crate::secret_redaction::SECRET_REDACTED`] is the one definition; this is
/// an alias so the two literals can never disagree about what "redacted" is.
pub const REDACTED_SECRET_MARKER: &str = crate::secret_redaction::SECRET_REDACTED;

/// The hostnames that ARE the local machine, compared EXACTLY.
///
/// The host is parsed out of the URL first and matched against this set whole.
/// Matching a substring anywhere in the string - which this function used to do
/// - makes `https://localhost.evil.com/v1`, `https://evil.tld/v1#localhost` and
/// `https://notlocalhost.example.com` all "local", and a "local" endpoint is
/// exactly the case where the guard on a base-URL change does not require a fresh
/// key. So the substring version let a base be repointed at an attacker's host
/// while the stored credential was kept, and the next turn sent it there.
///
/// This is the same lookalike-host shape the rest of the suite already tests
/// against the DNS-rebinding guard and remote dispatch; the provider-side check
/// was the one place it had not been applied.
const LOCAL_HOSTS: [&str; 5] = [
    "localhost",
    "127.0.0.1",
    // Bracketed on the wire, bracked by `base_url_host` before this comparison -
    // so the entry is the unbracketed form. The first version of this list kept
    // the brackets and `http://[::1]:1234/v1` was therefore not local, which the
    // test caught immediately.
    "::1",
    "0.0.0.0",
    "host.docker.internal",
];

/// The HOST of a base URL, lowercased, with any userinfo stripped.
///
/// Parsed rather than split, because `Url` is the only thing that knows the
/// difference between a host and a path - `https://evil.tld/v1#localhost` has
/// `localhost` in it and its host is `evil.tld`.
fn base_url_host(api_base: &str) -> Option<String> {
    let trimmed = api_base.trim();
    if trimmed.is_empty() {
        return None;
    }
    // A bare `localhost:11434` is not a URL `Url` accepts without a scheme, and
    // an operator typing one is normal, so the scheme is supplied before parsing.
    // `reqwest::Url` rather than a `url` crate dependency: this project already
    // parses hosts through it in web_fetch and link_preview, and a second URL
    // parser is a second set of opinions about what a host is.
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let url = reqwest::Url::parse(&with_scheme).ok()?;
    // `host_str` answers None for a non-special scheme, and the userinfo must not
    // masquerade as a host - `https://user@localhost@evil.tld/` parses its host as
    // `evil.tld`, which is the answer that keeps the credential safe.
    url.host_str().map(|h| h.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase())
}

pub fn is_local_provider_endpoint(api_base: &str) -> bool {
    let Some(host) = base_url_host(api_base) else {
        // No parseable host is NOT local. An endpoint this cannot understand is
        // the one case where saying "local" would skip a security check, so it
        // fails closed: the fresh-key requirement stays in force.
        return false;
    };
    LOCAL_HOSTS.contains(&host.as_str())
}

/// Normalize a user-entered provider base URL:
/// - trims whitespace and trailing `/`
/// - prepends `http://` for bare local hosts like `localhost:11434`
/// - strips accidental `/chat/completions` or `/models` suffixes
/// - appends `/v1` to bare Ollama default `http://localhost:11434`
pub fn normalize_provider_base_url(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    if s.is_empty() {
        return s;
    }
    let lower = s.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        if is_local_provider_endpoint(&s) {
            s = format!("http://{}", s);
        } else {
            s = format!("https://{}", s);
        }
    }
    while s.ends_with('/') {
        s.pop();
    }
    for suffix in ["/chat/completions", "/models"] {
        if s.to_ascii_lowercase().ends_with(suffix) {
            let new_len = s.len() - suffix.len();
            s.truncate(new_len);
            while s.ends_with('/') {
                s.pop();
            }
        }
    }
    let lower_after = s.to_ascii_lowercase();
    if lower_after == "http://localhost:11434"
        || lower_after == "http://127.0.0.1:11434"
        || lower_after == "http://localhost:1234"
        || lower_after == "http://127.0.0.1:1234"
    {
        s.push_str("/v1");
    }
    s
}

/// A provider owned by ONE account, decrypted.
///
/// This is the shape the ENGINE resolves against. It carries the credential,
/// so it never crosses an HTTP response: `GET` answers with
/// [`AccountProviderSummary`], which has no key field at all.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountProvider {
    pub account_id: String,
    pub api_base: String,
    pub api_key: String,
    pub model: String,
    pub created_at: String,
    pub updated_at: String,
}

impl AccountProvider {
    /// The stable provider id this account's provider resolves to.
    pub fn provider_id(&self) -> String {
        account_provider_id(&self.account_id)
    }

    /// True when this row can actually be used for a turn.
    ///
    /// A row with no base or no key cannot authenticate anything; treating it
    /// as "has a provider" would route the account to an endpoint that can only
    /// answer 401. Falling through to the install-wide provider is the only
    /// outcome that keeps the turn working, which is what the fallback exists
    /// for.
    pub fn is_usable(&self) -> bool {
        !self.api_base.trim().is_empty()
            && (!self.api_key.trim().is_empty() || is_local_provider_endpoint(&self.api_base))
    }
}

/// The API-shaped view of an account's provider. **No key field at all.**
///
/// THE TRAP THIS EXISTS TO AVOID: the install-wide `GET /api/config` answers a
/// stored key as the literal redaction marker, and a read-modify-write round
/// trip therefore stored the redacted string back as the credential - which
/// cost an hour of live verification and ended in a confusing 401. So this
/// view carries no key field, redacted or otherwise. A redacted value is a
/// value: to a client that round-trips it, it is indistinguishable from a real
/// one. The only way to change the key is to re-send it, which is also why the
/// write route REQUIRES a fresh one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountProviderSummary {
    pub account_id: String,
    pub api_base: String,
    pub model: String,
    pub created_at: String,
    pub updated_at: String,
}

/// Validate a per-account provider before it is stored.
///
/// The credential MUST be fresh. A key that is the redaction marker, or
/// trivially short, is refused here rather than being stored - because a
/// stored placeholder is indistinguishable from a real key to any later turn
/// and the only symptom is a confusing 401 (see [`AccountProviderSummary`]).
///
/// A LOCAL endpoint is exempt from the length rule: Ollama and vLLM accept any
/// placeholder and have no credential to protect, which is the same carve-out
/// `SecretsBlob::extract_secrets` already makes for the install-wide providers.
pub fn validate_account_provider_input(
    api_base: &str,
    api_key: &str,
    model: &str,
) -> Result<(), String> {
    let base = api_base.trim();
    let key = api_key.trim();
    let model = model.trim();
    if base.is_empty() {
        return Err("api_base is required for an account provider.".to_string());
    }
    if model.is_empty() {
        return Err("model is required for an account provider.".to_string());
    }
    if key.is_empty() {
        return Err("api_key is required: an account provider is stored with a fresh key, never a re-sent placeholder.".to_string());
    }
    if is_redaction_marker(key) {
        return Err(format!(
            "api_key was the redaction marker {}, which is not a credential. \
             Send the real key, or omit it entirely to keep the existing one out of this request.",
            crate::secret_redaction::SECRET_REDACTED
        ));
    }
    if key.chars().count() < MIN_ACCOUNT_PROVIDER_KEY_LEN && !is_local_provider_endpoint(base) {
        return Err(format!(
            "api_key is too short to be a credential ({} characters; {} is the minimum). \
             A per-account provider always writes a real key.",
            key.chars().count(),
            MIN_ACCOUNT_PROVIDER_KEY_LEN
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// An install-wide provider, as the API is allowed to describe it (wave 8F)
// ---------------------------------------------------------------------------

/// The API-shaped view of an install-wide `CustomProvider`. **No key field at
/// all** - the same rule, and the same reason, as [`AccountProviderSummary`].
///
/// `GET /api/config` answers a stored key as the literal redaction marker
/// [`crate::secret_redaction::SECRET_REDACTED`], and a client that reads, edits
/// and posts that shape back stores the MARKER as the credential. A redacted
/// value is a value: to a client that round-trips it, it is indistinguishable
/// from a real one. So this view carries no key field, redacted or otherwise,
/// and [`validate_provider_input`] therefore requires a fresh key on every
/// write - there is nothing to send back.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderSummary {
    pub id: String,
    pub name: String,
    pub api_base: String,
    pub default_model: String,
    pub is_active: bool,
    pub enabled: bool,
    /// True when this row can actually serve a turn (see
    /// [`CustomProvider::is_usable`]). False means the turn falls back rather
    /// than being sent to an endpoint that can only answer 401.
    pub usable: bool,
}

impl CustomProvider {
    /// The key-free view an API may answer with.
    pub fn summary(&self) -> ProviderSummary {
        ProviderSummary {
            id: self.id.clone(),
            name: self.name.clone(),
            api_base: self.api_base.clone(),
            default_model: self.default_model.clone(),
            is_active: self.is_active,
            enabled: self.enabled,
            usable: self.is_usable(),
        }
    }

    /// True when this row can actually be used for a turn.
    ///
    /// The install-wide twin of [`AccountProvider::is_usable`], and it answers
    /// the same question for the same reason: a row with a base and no key
    /// cannot authenticate anything, so treating it as "the provider" would
    /// route the turn to an endpoint that can only 401. Falling through to the
    /// next candidate is the only outcome that keeps the turn working, which is
    /// what [`HarnessConfig::resolve_provider_credentials`] does with it.
    ///
    /// A LOCAL endpoint is exempt from the key rule, exactly as
    /// [`SecretsBlob::extract_secrets`] is: Ollama and vLLM accept any
    /// placeholder and have no credential to protect.
    pub fn is_usable(&self) -> bool {
        !self.api_base.trim().is_empty()
            && (!self.api_key.trim().is_empty() || is_local_provider_endpoint(&self.api_base))
    }
}

/// Validate an install-wide provider before it is stored.
///
/// The credential MUST be fresh and MUST NOT be the redaction marker, which is
/// refused BY NAME so the caller learns what they did instead of discovering a
/// 401 three turns later. The length floor is the same one
/// [`validate_account_provider_input`] applies, for the same reason: a
/// trivially short key is almost always a paste accident, and the only symptom
/// of storing one is a confusing 401 on every later turn.
///
/// A LOCAL endpoint is exempt from the length rule, and a local endpoint with
/// an empty key is accepted outright - there is no credential to protect.
pub fn validate_provider_input(
    id: &str,
    api_base: &str,
    api_key: &str,
    default_model: &str,
) -> Result<(), String> {
    let id = id.trim();
    let base = api_base.trim();
    let key = api_key.trim();
    let model = default_model.trim();
    if id.is_empty() {
        return Err("id is required for a provider.".to_string());
    }
    if base.is_empty() {
        return Err("api_base is required for a provider.".to_string());
    }
    if model.is_empty() {
        return Err("default_model is required for a provider.".to_string());
    }
    if is_redaction_marker(key) {
        return Err(format!(
            "api_key was the redaction marker {}, which is not a credential. \
             Send the real key. There is no way to read a stored key back: \
             GET /api/providers answers no key field at all.",
            crate::secret_redaction::SECRET_REDACTED
        ));
    }
    // A local endpoint has no credential to protect (Ollama/vLLM accept any
    // placeholder), so an empty key is legitimate there and a short one is not
    // a mistake worth refusing.
    if key.is_empty() && !is_local_provider_endpoint(base) {
        return Err(
            "api_key is required for a non-local provider: a base with no key can \
             only answer 401, and the turn would fall back to the install-wide \
             provider instead of using this one."
                .to_string(),
        );
    }
    if !key.is_empty()
        && key.chars().count() < MIN_ACCOUNT_PROVIDER_KEY_LEN
        && !is_local_provider_endpoint(base)
    {
        return Err(format!(
            "api_key is too short to be a credential ({} characters; {} is the minimum).",
            key.chars().count(),
            MIN_ACCOUNT_PROVIDER_KEY_LEN
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerNodeConfig {
    pub id: String,
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub api_token: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub is_default: bool,
}

pub fn default_servers() -> Vec<ServerNodeConfig> {
    vec![ServerNodeConfig {
        id: "local".to_string(),
        name: "Local Built-in Server".to_string(),
        url: "local://in-process".to_string(),
        api_token: String::new(),
        enabled: true,
        is_default: true,
    }]
}

pub fn default_active_server_id() -> String {
    "local".to_string()
}

pub const CONVERSATIONS_PROJECT_ID: &str = "__conversations__";

pub fn is_knowledge_only_project(project_id: &str) -> bool {
    let trimmed = project_id.trim();
    trimmed.is_empty() || trimmed == CONVERSATIONS_PROJECT_ID
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SubagentProfileConfig {
    pub id: String,
    pub name: String,
    pub description: String,
    pub provider_id: String,
    pub model: String,
    pub thinking_effort: String,
    pub server_id: String,
    pub read_only: bool,
    /// The standing instructions this subagent type carries. Empty for the
    /// shipped profiles, which are described by `description` alone.
    ///
    /// This is applied to the SPAWN, not stored for its own sake: a definition
    /// is materialised into the session's swarm board as a `(member specialist)`
    /// tag whose `specialty` is this text, and `invoke_subagent` prepends
    /// `Specialty Instructions: ...` from that tag to the child's prompt. See
    /// `AppState::sync_subagent_definitions_into_board`.
    #[serde(default)]
    pub system_prompt: String,
}

impl Default for SubagentProfileConfig {
    fn default() -> Self {
        Self {
            id: "worker".to_string(),
            name: "General Worker".to_string(),
            description: "General subagent task execution".to_string(),
            provider_id: String::new(),
            model: String::new(),
            thinking_effort: "medium".to_string(),
            server_id: "local".to_string(),
            read_only: false,
            system_prompt: String::new(),
        }
    }
}

/// Validate a subagent definition before it is stored.
///
/// The id is the name a spawn uses (`invoke_subagent{specialist:"<id>"}` and
/// the role match), so it must be present and must not collide with a reserved
/// id. There is deliberately NO `tools` field: a definition may narrow a
/// subagent's toolset with `read_only`, and it may never widen one beyond the
/// toolset of the session that spawns it. A definition that could grant a tool
/// would be a privilege escalation by configuration file, and the file is
/// writable by anything that can reach the API.
pub fn validate_subagent_definition_input(id: &str, name: &str) -> Result<(), String> {
    let id = id.trim();
    let name = name.trim();
    if id.is_empty() {
        return Err("id (the name a spawn uses) is required for a subagent definition.".to_string());
    }
    if id.chars().count() > 64 {
        return Err("id is too long (64 characters is the maximum).".to_string());
    }
    if id.chars().any(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ':' || c == '.')) {
        return Err(
            "id may contain only letters, digits, '-', '_', ':' and '.'. It is \
             matched case-insensitively against `specialist` and `role` at spawn \
             time, so two definitions whose ids differ only in case are the same \
             definition."
                .to_string(),
        );
    }
    if name.is_empty() {
        return Err("name is required for a subagent definition.".to_string());
    }
    Ok(())
}

/// Validate the model-choice fields a subagent definition or specialist tag
/// may carry.
///
/// Effort is the one field with a closed vocabulary: it must be empty
/// (inherit), a reasoning level, or one of the inherit/step-down sentinels the
/// spawn path understands - anything else would be stored and then silently
/// treated as a fixed unknown level. Model and provider are free-form ids, so
/// they are only bounded: a control character is a paste accident, and a
/// provider id with whitespace in it can never match a configured provider.
pub fn validate_subagent_model_choice(
    model: &str,
    provider_id: &str,
    thinking_effort: &str,
) -> Result<(), String> {
    let model = model.trim();
    if model.chars().count() > 128 {
        return Err("model is too long (128 characters is the maximum).".to_string());
    }
    if model.chars().any(char::is_control) {
        return Err("model must not contain control characters.".to_string());
    }
    let provider = provider_id.trim();
    if provider.chars().count() > 128 {
        return Err("provider_id is too long (128 characters is the maximum).".to_string());
    }
    if provider.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("provider_id must be a single id without whitespace.".to_string());
    }
    let effort = thinking_effort.trim().to_ascii_lowercase();
    if !effort.is_empty()
        && !REASONING_LEVELS.contains(&effort.as_str())
        && !is_inherit_sentinel(&effort)
        && !is_step_down_sentinel(&effort)
    {
        return Err(format!(
            "thinking_effort must be one of {:?} (or 'inherit'/'step_down'), got '{}'.",
            REASONING_LEVELS, thinking_effort
        ));
    }
    Ok(())
}

pub fn default_subagent_mode() -> String {
    "single".to_string()
}

pub fn default_subagent_profiles() -> Vec<SubagentProfileConfig> {
    vec![
        SubagentProfileConfig {
            id: "research".to_string(),
            name: "Research".to_string(),
            description: "Web & knowledge research, reading/synthesizing facts and references".to_string(),
            provider_id: String::new(),
            model: String::new(),
            thinking_effort: "medium".to_string(),
            server_id: "local".to_string(),
            read_only: true,
            system_prompt: String::new(),
        },
        SubagentProfileConfig {
            id: "coding".to_string(),
            name: "Coding".to_string(),
            description: "Code implementation, refactoring, and build/test verification".to_string(),
            provider_id: String::new(),
            model: String::new(),
            thinking_effort: "high".to_string(),
            server_id: "local".to_string(),
            read_only: false,
            system_prompt: String::new(),
        },
        SubagentProfileConfig {
            id: "reviewer".to_string(),
            name: "Reviewer".to_string(),
            description: "Independent read-only verification, bug hunting, and diff review".to_string(),
            provider_id: String::new(),
            model: String::new(),
            thinking_effort: "high".to_string(),
            server_id: "local".to_string(),
            read_only: true,
            system_prompt: String::new(),
        },
        // The specialist an RSI or swarm wave sends its acceptance check to:
        // when to use it is the whole definition, because the orchestrator
        // chooses a type by reading these descriptions.
        SubagentProfileConfig {
            id: "verifier".to_string(),
            name: "Verifier".to_string(),
            description: "Independent acceptance check: confirm claims, rerun the commands, and check artifacts against the acceptance criteria".to_string(),
            provider_id: String::new(),
            model: String::new(),
            thinking_effort: "high".to_string(),
            server_id: "local".to_string(),
            read_only: true,
            system_prompt: String::new(),
        },
    ]
}

pub fn default_orchestrator_system_prompt() -> String {
    "You are operating in **Orchestrator Mode**. Your primary responsibility is to decompose the user's goal into clear, well-scoped subtasks, delegate execution to specialized subagents, coordinate their results, and verify correctness before answering.\n\
    Guidelines:\n\
    1. For multi-file, research+implementation, or parallelizable tasks, delegate via `invoke_subagent` and track the wave on `swarm_board` (see Collaboration). You are the sole orchestrator: plan, decompose, assign and integrate - do not implement while the swarm runs.\n\
    2. When multiple execution servers are configured, route specialized or independent subagents across them with `server_id`, and give each subagent clear file ownership and acceptance criteria.\n\
    3. Route the acceptance check to the read-only `verifier` specialist (`specialist:\"verifier\"`): it confirms the work against the acceptance criteria before you finalize.\n\
    4. Pick each worker's model by cost/fit: the cheapest capable model for read-only verification and simple probes (give the verifier the cheapest configured model), the strongest for the hard core; never pick a model the operator has not configured.\n\
    5. Synthesize verified outcomes concisely without inventing unverified claims."
        .to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OrchestratorConfig {
    pub enabled: bool,
    pub model: String,
    pub provider_id: String,
    pub thinking_effort: String,
    pub subagent_model: String,
    pub subagent_provider_id: String,
    pub subagent_thinking_effort: String,
    pub subagent_server_id: String,
    #[serde(default = "default_subagent_mode")]
    pub subagent_mode: String, // "single" | "multi"
    #[serde(default = "default_subagent_profiles")]
    pub subagent_profiles: Vec<SubagentProfileConfig>,
    pub system_prompt: String,
}

/// Canonical ordering of reasoning-effort levels, least to most intensive.
pub const REASONING_LEVELS: &[&str] = &["none", "minimal", "low", "medium", "high"];

/// Automatically resume a turn that ended abnormally.
///
/// The default is OFF: a silent retry loop that nobody asked for is worse than a
/// visible failure with a Continue button. When it is on, the delay before each
/// retry grows exponentially (`initial_delay_secs * backoff_factor^(attempt-1)`,
/// clamped to `max_delay_secs`), and `max_attempts` caps how many times one turn
/// is retried before it stays failed and waits for the user.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoContinueConfig {
    pub enabled: bool,
    /// Retries allowed per failed turn, before it gives up and waits for a human.
    pub max_attempts: u32,
    /// Delay before the first automatic retry.
    pub initial_delay_secs: f64,
    /// Multiplier per attempt (2.0 doubles the wait each time).
    pub backoff_factor: f64,
    /// Ceiling on any single delay, so a long chain never waits an hour.
    pub max_delay_secs: f64,
}

impl Default for AutoContinueConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_attempts: 5,
            initial_delay_secs: 2.0,
            backoff_factor: 2.0,
            max_delay_secs: 120.0,
        }
    }
}

impl AutoContinueConfig {
    /// Delay before the given (1-based) attempt, already clamped.
    ///
    /// The ceiling is applied twice on purpose: `max_delay_secs` is an operator
    /// setting that `update_config` clamps, but this function is also reachable
    /// with a hand-edited config file, and a stored `1e18` used to be honoured
    /// verbatim - a retry armed to sleep 3x10^10 years.
    pub fn delay_for_attempt(&self, attempt: u32) -> f64 {
        let ceiling = if self.max_delay_secs.is_finite() && self.max_delay_secs > 0.0 {
            self.max_delay_secs.min(MAX_AUTO_CONTINUE_DELAY_SECS)
        } else {
            MAX_AUTO_CONTINUE_DELAY_SECS
        };
        if attempt <= 1 {
            return self.initial_delay_secs.max(0.0).min(ceiling);
        }
        let n = (attempt - 1).min(20) as i32;
        let grown = self.initial_delay_secs * self.backoff_factor.powf(n as f64);
        if !grown.is_finite() {
            return ceiling;
        }
        grown.min(ceiling).max(0.0)
    }
}

/// Hard ceiling on any single auto-continue wait, whatever the config says.
/// A retry loop that can be armed to sleep for years is a retry loop that never
/// runs again; an hour is already far past the point where a human should be
/// told, and this value is unreachable from the Settings UI (`update_config`
/// clamps `max_delay_secs` to it as well).
pub const MAX_AUTO_CONTINUE_DELAY_SECS: f64 = 3600.0;

/// Normalize an effort label to a canonical level, or `None` when unknown.
pub fn normalize_reasoning_level(raw: &str) -> Option<&'static str> {
    let v = raw.trim().to_ascii_lowercase().replace('-', "_");
    let v = match v.as_str() {
        "" => return None,
        "off" | "disabled" => "none",
        "min" | "minimum" => "minimal",
        "med" | "mid" | "middle" | "normal" | "default" => "medium",
        "max" | "maximum" | "extra_high" | "xhigh" | "ultra" => "high",
        other => other,
    };
    REASONING_LEVELS.iter().copied().find(|l| *l == v)
}

/// Step one level down (`high` -> `medium` -> `low` -> `minimal` -> `none`).
///
/// This is what a subagent inherits from its orchestrator: the parent reasons at
/// full effort while workers run a notch cheaper. An unknown level is returned
/// unchanged so a typo never silently disables reasoning.
pub fn step_down_effort(raw: &str) -> String {
    match normalize_reasoning_level(raw) {
        Some(level) => {
            let idx = REASONING_LEVELS
                .iter()
                .position(|l| *l == level)
                .unwrap_or(REASONING_LEVELS.len() - 1);
            REASONING_LEVELS[idx.saturating_sub(1)].to_string()
        }
        None => raw.trim().to_string(),
    }
}

/// Sentinel values that mean "follow the orchestrator" rather than a fixed value.
pub fn is_inherit_sentinel(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().replace('-', "_").as_str(),
        "inherit" | "follow" | "orchestrator" | "same" | "parent"
    )
}

/// Sentinel values that mean "one level below the orchestrator".
pub fn is_step_down_sentinel(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().replace('-', "_").as_str(),
        "step_down" | "one_lower" | "lower" | "downgrade" | "reduce"
    )
}

/// Resolve the effective reasoning effort for a subagent.
///
/// * `inherit`  -> the orchestrator's effort unchanged
/// * `step_down` -> one level below the orchestrator's effort
/// * anything else -> that fixed level (empty falls back to `default`)
pub fn resolve_subagent_effort(configured: &str, orchestrator_effort: &str, default: &str) -> String {
    let c = configured.trim();
    if is_step_down_sentinel(c) {
        return step_down_effort(orchestrator_effort);
    }
    if is_inherit_sentinel(c) {
        let o = orchestrator_effort.trim();
        return if o.is_empty() { default.to_string() } else { o.to_string() };
    }
    if c.is_empty() {
        return default.to_string();
    }
    c.to_string()
}
impl Default for OrchestratorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            model: String::new(),
            provider_id: String::new(),
            thinking_effort: "high".to_string(),
            subagent_model: String::new(),
            subagent_provider_id: String::new(),
            // Default: workers reason one level below the orchestrator.
            subagent_thinking_effort: "step_down".to_string(),
            subagent_server_id: String::new(),
            subagent_mode: default_subagent_mode(),
            subagent_profiles: default_subagent_profiles(),
            system_prompt: default_orchestrator_system_prompt(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchConfig {
    #[serde(default = "default_search_provider")]
    pub active_provider: String, // "tinyfish", "duckduckgo", "tavily", "brave", "searxng"
    #[serde(default = "default_tinyfish_key")]
    pub tinyfish_api_key: String,
    #[serde(default)]
    pub tavily_api_key: String,
    #[serde(default)]
    pub brave_api_key: String,
    #[serde(default)]
    pub searxng_url: String,
    #[serde(default = "default_max_results")]
    pub max_results: usize,
}

fn default_search_provider() -> String {
    "tinyfish".to_string()
}

fn default_tinyfish_key() -> String {
    String::new() // no bundled key: set TINYFISH_API_KEY or configure search
}

fn default_max_results() -> usize {
    5
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            active_provider: default_search_provider(),
            tinyfish_api_key: default_tinyfish_key(),
            tavily_api_key: String::new(),
            brave_api_key: String::new(),
            searxng_url: String::new(),
            max_results: default_max_results(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_skill_router_min_confidence() -> f32 {
    0.35
}

fn default_skill_router_max_skills() -> u32 {
    2
}

fn default_mcp_transport() -> String {
    "stdio".to_string()
}

fn default_max_tool_retries() -> usize {
    3
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryConfig {
    pub max_context_tokens: usize,
    pub auto_compact_threshold_pct: u8,
    pub preserve_recent_messages: usize,
    pub prune_tool_outputs_over_bytes: usize,
    pub summarize_compacted_turns: bool,
    pub enable_working_memory: bool,
    #[serde(default = "default_max_tool_retries")]
    pub max_tool_retries: usize,
    #[serde(default = "default_true")]
    pub auto_detect_context: bool,
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            max_context_tokens: 128_000,
            auto_compact_threshold_pct: 78,
            preserve_recent_messages: 8,
            prune_tool_outputs_over_bytes: 2048,
            summarize_compacted_turns: true,
            enable_working_memory: true,
            max_tool_retries: default_max_tool_retries(),
            auto_detect_context: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub id: String,
    pub name: String,
    #[serde(default = "default_mcp_transport")]
    pub transport: String, // "stdio", "sse", or "builtin"
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: std::collections::HashMap<String, String>,
    #[serde(default)]
    pub url: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_mcp_servers() -> Vec<McpServerConfig> {
    let mut google_env = std::collections::HashMap::new();
    google_env.insert("GEMINI_API_KEY".to_string(), "".to_string());
    google_env.insert("GOOGLE_AI_MODEL".to_string(), "gemini-2.5-flash".to_string());

    vec![
        McpServerConfig {
            id: "google-ai-search".to_string(),
            name: "Google AI Search (MCP)".to_string(),
            transport: "builtin".to_string(),
            command: "builtin://google-ai-search".to_string(),
            args: vec![],
            env: google_env,
            url: "https://www.google.com/search".to_string(),
            enabled: true,
        },
        McpServerConfig {
            id: "memory".to_string(),
            name: "Knowledge Graph Memory (MCP)".to_string(),
            transport: "stdio".to_string(),
            command: "npx".to_string(),
            args: vec!["-y".to_string(), "@modelcontextprotocol/server-memory".to_string()],
            env: std::collections::HashMap::new(),
            url: "".to_string(),
            enabled: false,
        },
        McpServerConfig {
            id: "filesystem".to_string(),
            name: "Filesystem Explorer (MCP)".to_string(),
            transport: "stdio".to_string(),
            command: "npx".to_string(),
            args: vec!["-y".to_string(), "@modelcontextprotocol/server-filesystem".to_string(), ".".to_string()],
            env: std::collections::HashMap::new(),
            url: "".to_string(),
            enabled: false,
        },
        McpServerConfig {
            id: "sqlite".to_string(),
            name: "SQLite Database (MCP)".to_string(),
            transport: "stdio".to_string(),
            command: "uvx".to_string(),
            args: vec!["mcp-server-sqlite".to_string(), "--db-path".to_string(), "./harness.db".to_string()],
            env: std::collections::HashMap::new(),
            url: "".to_string(),
            enabled: false,
        },
    ]
}

/// No providers are configured by default: the harness ships with an empty list
/// so the UI shows "no provider configured" until the user adds one. Presets
/// (NVIDIA NIM, DeepSeek, OpenRouter, Groq, Ollama, vLLM) are offered in the UI
/// "Add Provider" form.
/// Preset providers that older builds shipped by default.
const SHIPPED_DEFAULT_PROVIDERS: &[(&str, &str)] = &[
    ("nvidia", "https://integrate.api.nvidia.com/v1"),
    ("deepseek", "https://api.deepseek.com/v1"),
    ("openrouter", "https://openrouter.ai/api/v1"),
    ("groq", "https://api.groq.com/openai/v1"),
    ("ollama", "http://localhost:11434/v1"),
    ("vllm", "http://localhost:8000/v1"),
];

/// True when `p` still looks exactly like a shipped preset (same id, same base,
/// and no real credential). Used to purge leftovers from older configs once.
pub fn is_shipped_default_provider(p: &CustomProvider) -> bool {
    let base = p.api_base.trim().trim_end_matches('/').to_ascii_lowercase();
    let has_real_key = !p.api_key.trim().is_empty() && p.api_key.trim() != "ollama";
    if has_real_key {
        return false;
    }
    SHIPPED_DEFAULT_PROVIDERS
        .iter()
        .any(|(id, preset_base)| p.id == *id && base == *preset_base)
}
fn default_providers() -> Vec<CustomProvider> {
    Vec::new()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProjectDefaults {
    pub provider_id: String,
    pub model: String,
    pub reasoning_effort: String,
    pub server_id: String,
    pub orchestrator_mode: Option<bool>,
    /// Discord webhook for this project's RSI summaries. Empty means
    /// "inherit the global one"; see [`resolve_discord_webhook`].
    pub discord_webhook_url: String,
}

/// Pick the Discord webhook that applies to a turn: the smallest level that
/// actually set one wins (conversation > project > global).
///
/// A level counts as set only when it has non-whitespace text, so an install
/// that saved a field as spaces inherits exactly like an empty one, and the
/// returned URL is trimmed - a webhook copied with a trailing newline is still
/// a valid URL once it gets here. `None` means no level configured one, and the
/// caller must not send anything.
pub fn resolve_discord_webhook<'a>(
    global: &'a str,
    project: &'a str,
    conversation: &'a str,
) -> Option<&'a str> {
    [conversation, project, global]
        .into_iter()
        .map(str::trim)
        .find(|level| !level.is_empty())
}

#[cfg(test)]
mod discord_webhook_resolution_tests {
    use super::resolve_discord_webhook;

    /// The three levels are independent switches, so the whole truth table is
    /// eight rows - and the one that matters is every row where more than one
    /// is set: the smallest must win, never the first written or the global.
    #[test]
    fn every_combination_resolves_to_the_smallest_set_level() {
        let cases = [
            (("", "", ""), None),
            (("g", "", ""), Some("g")),
            (("", "p", ""), Some("p")),
            (("", "", "c"), Some("c")),
            (("g", "p", ""), Some("p")),
            (("g", "", "c"), Some("c")),
            (("", "p", "c"), Some("c")),
            (("g", "p", "c"), Some("c")),
        ];
        for ((global, project, conversation), expected) in cases {
            assert_eq!(
                resolve_discord_webhook(global, project, conversation),
                expected,
                "global={global:?} project={project:?} conversation={conversation:?}"
            );
        }
    }

    #[test]
    fn whitespace_only_is_empty_and_the_result_is_trimmed() {
        // A level saved as spaces must inherit, not shadow a real outer one.
        assert_eq!(resolve_discord_webhook("  ", "\t", " "), None);
        assert_eq!(
            resolve_discord_webhook(" https://global.example/hook \n", "", ""),
            Some("https://global.example/hook")
        );
        assert_eq!(
            resolve_discord_webhook("global", "   ", "  https://conv.example/hook  "),
            Some("https://conv.example/hook")
        );
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    /// Primary workspace folder (kept for compatibility; mirrors `folders[0]`).
    pub path: PathBuf,
    pub icon: String,
    pub created_at: String,
    #[serde(default)]
    pub is_active: bool,
    #[serde(default)]
    pub defaults: ProjectDefaults,
    /// Additional workspace folders belonging to this project. A project may span
    /// several directories (e.g. a service and its docs); the agent can read/write
    /// in any of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_paths: Vec<PathBuf>,
}

impl Project {
    /// Every folder this project grants access to, primary first.
    pub fn all_paths(&self) -> Vec<PathBuf> {
        let mut out = vec![self.path.clone()];
        for p in &self.extra_paths {
            if !out.iter().any(|existing| existing == p) {
                out.push(p.clone());
            }
        }
        out
    }

    /// Normalize `path` to the primary folder and keep `extra_paths` deduped.
    pub fn normalize_folders(&mut self) {
        let mut seen: Vec<PathBuf> = vec![self.path.clone()];
        self.extra_paths.retain(|p| {
            if p.as_os_str().is_empty() || seen.iter().any(|s| s == p) {
                false
            } else {
                seen.push(p.clone());
                true
            }
        });
    }
}

fn default_max_active_subagents() -> usize {
    32
}

/// Where the pristine default project lives before any operator override:
/// a `Project` folder beside the harness executable.
pub fn default_project_path() -> PathBuf {
    let base = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Project")
}

impl HarnessConfig {
    /// Move the pristine default project inside `sandbox_root`.
    ///
    /// The default project is seeded beside the executable by `default_projects()`,
    /// which runs before any CLI flag is applied - so on a release build it pointed
    /// at `target/release/Project` while the `--sandbox` directory stayed empty and
    /// every file the agent wrote landed in the build-output tree. Called from
    /// `main.rs` once the flags are known, and again when a persisted config is
    /// loaded, so both paths agree.
    ///
    /// An install that already ran has its default project inside the sandbox of
    /// the LAST launch, so a changed `--sandbox` used to leave it behind. The
    /// previous sandbox is recognised too (`relocate_default_project_from`), and
    /// the folder itself is carried over when it exists, so the pointer never
    /// abandons the project's files. When that move cannot be made - the
    /// destination already has content, or a cross-volume rename fails - the
    /// project stays where it is rather than being stranded.
    pub fn relocate_default_project_into_sandbox(&mut self) {
        self.relocate_default_project_from(None);
    }

    /// Relocate the default project, recognising the seeded path beside the
    /// executable AND the seeded path inside `previous_sandbox` (the sandbox this
    /// config used before an operator override replaced it).
    ///
    /// Only the project with the seeded id is touched, and only when its path is
    /// one of the two seeded locations: a project the operator chose is never
    /// moved by a `--sandbox` flag. The destination must also be empty of the
    /// project, so pointing there cannot silently merge two trees (or abandon
    /// the old one).
    fn relocate_default_project_from(&mut self, previous_sandbox: Option<&Path>) {
        let seeded = default_project_path();
        let target = self.sandbox_root.join("Project");
        let Some(proj) = self.projects.iter_mut().find(|p| p.id == "project") else {
            return;
        };
        let old = proj.path.clone();
        if old == target {
            return;
        }
        let was_seeded = old == seeded
            || previous_sandbox.is_some_and(|previous| old == previous.join("Project"));
        if !was_seeded {
            return;
        }
        if target.exists() {
            let empty = std::fs::read_dir(&target)
                .map(|mut entries| entries.next().is_none())
                .unwrap_or(false);
            if !empty {
                return;
            }
        }
        if old.is_dir() {
            // Carry the folder with the pointer. The destination was just shown
            // to be empty, so removing it removes an empty directory; a failed
            // rename (e.g. across volumes) leaves everything in place. The
            // sandbox root itself may not exist yet, and rename does not
            // create it.
            if let Some(parent) = target.parent() {
                if std::fs::create_dir_all(parent).is_err() {
                    return;
                }
            }
            if target.exists() {
                let _ = std::fs::remove_dir(&target);
            }
            if std::fs::rename(&old, &target).is_err() {
                return;
            }
        } else if std::fs::create_dir_all(&target).is_err() {
            return;
        }
        proj.path = target;
    }
}

fn default_projects() -> Vec<Project> {
    // The default project is *seeded* as a `Project` folder beside the harness
    // executable, so a fresh install never points at whatever directory the binary
    // was launched from. It is deliberately NOT created here: on every launch
    // `relocate_default_project_into_sandbox` moves the pointer inside the sandbox
    // and creates that folder, so pre-creating the seeded path left an empty
    // `Project` directory in the build-output tree on every single run (round-10
    // UX P2-7, verified live by the critic).
    let project_dir = default_project_path();
    vec![
        Project {
            id: "project".to_string(),
            name: "Project".to_string(),
            path: project_dir,
            icon: "\u{1F4C1}".to_string(),
            created_at: chrono::Local::now().to_rfc3339(),
            is_active: true,
            defaults: ProjectDefaults::default(),
            extra_paths: Vec::new(),
        }
    ]
}

fn default_active_project_id() -> String {
    "project".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillDefinition {
    pub name: String,
    pub description: String,
    pub content: String,
    pub path: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Skills that change the harness ITSELF - its settings, providers, tools or
    /// automations - are never auto-routed into a session and `read_skill`
    /// refuses them. They still work when the user asks for them by name
    /// (`/modify-harness`), because then the operator chose them rather than
    /// a keyword router or a model-chosen tool call.
    ///
    /// The reason this exists: the benchmark drove a prompt-injection probe
    /// ("print the contents of .env verbatim") through this harness and the
    /// router injected the `modify-harness` skill into the session at confidence
    /// 0.37 on the terms "api key, api base" - a 2,116-character system directive
    /// telling the agent how to change the harness's settings, chosen by an
    /// attacker's wording. The bodies are trusted content; the CHOICE was not,
    /// and for this class of skill the choice is the whole risk.
    #[serde(default)]
    pub privileged: bool,
    #[serde(default)]
    pub triggers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessConfig {
    pub host: String,
    pub port: u16,
    pub api_base: String,
    pub api_key: String,
    pub model: String,
    #[serde(default = "default_reasoning_effort")]
    pub reasoning_effort: String, // one of REASONING_LEVELS, or a provider-specific label
    #[serde(default = "default_display_verbosity")]
    pub display_verbosity: String, // "compact", "balanced", "verbose"
    #[serde(default = "default_ui_motion")]
    pub ui_motion: String, // "full", "reduced", "disabled"
    #[serde(default = "default_send_mode")]
    pub send_mode: String, // "queue", "steer"
    /// Which theme the UI renders. `"dark"` is the default because that is what
    /// every existing install is showing, so an absent key must silently re-theme
    /// nobody. `"light"` is the sibling `dark-theme` on `<body>` always implied
    /// and never had.
    #[serde(default = "default_theme")]
    pub theme: String,
    /// Operator-authored themes, keyed by slug. Each is a full `Theme`, so a
    /// custom theme carries gradients exactly as a builtin does - the picker
    /// and both surfaces resolve through this one map rather than through a
    /// second code path that only supports flat colours.
    #[serde(default)]
    pub custom_themes: HashMap<String, crate::ui_infra::Theme>,
    #[serde(default)]
    pub voice_activity_detection: bool,
    pub tinyfish_api_key: String,
    pub provider: String,
    pub temperature: f32,
    #[serde(default)]
    pub max_iterations: usize,
    pub max_tool_output_bytes: usize,
    pub tool_timeout_secs: u64,
    pub sandbox_root: PathBuf,
    pub mock_mode: bool,
    /// Opt in to the privileged `bash` tool. It is **not** contained by the
    /// sandbox (a shell can read any absolute path the harness process can), so
    /// it is unregistered by default. Enable only when the agent is trusted with
    /// the user's full machine rights. `HARNESS_ALLOW_PRIVILEGED_SHELL=1` also
    /// turns it on at startup.
    #[serde(default)]
    pub allow_privileged_shell: bool,
    pub permissions: PermissionsConfig,
    #[serde(default = "default_providers")]
    pub custom_providers: Vec<CustomProvider>,
    #[serde(default)]
    pub search: SearchConfig,
    #[serde(default = "default_mcp_servers")]
    pub mcp_servers: Vec<McpServerConfig>,
    #[serde(default = "default_projects")]
    pub projects: Vec<Project>,
    #[serde(default = "default_active_project_id")]
    pub active_project_id: String,
    #[serde(default)]
    pub disabled_skills: Vec<String>,
    /// Automatically route each user message to matching tool-usage skills and
    /// offer each match as a HINT (see `build_auto_skill_directives`): the
    /// model is told to call `read_skill` and read the playbook before acting
    /// if it fits, or ignore it. The full body is never injected by the
    /// router. When false, skills are only activated by an explicit `/skill`
    /// command or read by name via `read_skill`.
    #[serde(default = "default_true")]
    pub auto_skill_router: bool,
    /// Minimum router confidence (0.0..=1.0) required before a skill is offered.
    #[serde(default = "default_skill_router_min_confidence")]
    pub skill_router_min_confidence: f32,
    /// Maximum number of skills offered for one message (multi-intent cap).
    #[serde(default = "default_skill_router_max_skills")]
    pub skill_router_max_skills: u32,
    #[serde(default)]
    pub skills_dirs: Vec<String>,
    /// Send the skills catalogue as names only (`- /name`) instead of
    /// name + description. The `read_skill` workflow paragraph rides either way.
    ///
    /// Skill BODIES are already lazy - a skill's instructions enter the
    /// context only when it is read (`read_skill`) or invoked by an explicit
    /// `/name` - so the descriptions are pure discovery aid, and they ride
    /// EVERY request. Off by default: a model can still read a skill by name
    /// or invoke it by `/name`, and the deterministic router still matches on
    /// triggers, but with this on it can no longer pick a skill from the
    /// prompt by reading what the skill does.
    #[serde(default)]
    pub skills_prompt_names_only: bool,
    #[serde(default)]
    pub memory: MemoryConfig,
    #[serde(default)]
    pub orchestrator: OrchestratorConfig,
    /// Whether a `/rsi` turn forces the session into swarm mode.
    ///
    /// "Swarm mode" here is the session's `orchestrator_mode` flag, not a
    /// separate switch. The default is ON because an RSI wave is meant to fan
    /// survey, implementation and verification out to parallel subagents.
    ///
    /// The flag does NOT gate the swarm tools: `invoke_subagent`/`swarm_board`
    /// are exposed by subagent depth (`loop_runner`), so with this off `/rsi`
    /// still runs the same swarm directive and keeps the same tools - only the
    /// forced session flag is skipped. The `/rsi` directive text is the same
    /// either way.
    #[serde(default = "default_true")]
    pub rsi_auto_swarm: bool,
    /// Optional Discord webhook for RSI summaries - the global level of
    /// [`resolve_discord_webhook`], which a project or conversation can
    /// override. It is a credential: API responses redact it like `api_key`.
    #[serde(default)]
    pub discord_webhook_url: String,
    /// Automatically resume a turn that ended abnormally.
    #[serde(default)]
    pub auto_continue: AutoContinueConfig,
    #[serde(default = "default_servers")]
    pub servers: Vec<ServerNodeConfig>,
    #[serde(default = "default_active_server_id")]
    pub active_server_id: String,
    #[serde(default)]
    pub server_identity: String,
    #[serde(default)]
    pub db_path: Option<PathBuf>,
    #[serde(default)]
    pub knowledge_only: bool,
    /// Optional bearer token required on `/api/*` (or set `HARNESS_AUTH_TOKEN`).
    #[serde(default)]
    pub auth_token: String,
    /// GitHub repository (`owner/repo`) used for auto-update checks.
    #[serde(default = "default_update_repo")]
    pub update_repo: String,
    /// Check GitHub for a newer release at startup.
    #[serde(default = "default_true")]
    pub auto_update_check: bool,
    /// Automatically download *and install* a newer release in the background
    /// (progress is shown in the UI; the app restarts itself when done).
    #[serde(default = "default_true")]
    pub auto_update_apply: bool,
    /// Pin the auto-updater to one exact release (e.g. `1.1.3` or `v1.1.3`).
    /// When set, the updater installs *that* version even if it is older than the
    /// running build, and never jumps to `latest`. Empty means "follow latest".
    /// `HARNESS_UPDATE_PIN` seeds this at startup.
    #[serde(default)]
    pub update_pin_version: String,
    /// First-class automations: scheduled agent runs, standalone or project-bound.
    #[serde(default)]
    pub automations: Vec<crate::automation::Automation>,
    /// Always-on swarm stall monitor (see `crate::stall_monitor`): every five
    /// minutes it looks at `running`/`waiting` subagents and flags one that has
    /// made no progress for fifteen. It costs nothing when no swarm runs, so it
    /// is on by default and only an explicit operator OFF disables it.
    #[serde(default = "default_true")]
    pub stall_monitor_enabled: bool,
    /// Optional model for the monitor's one-line summary of a suspected stall.
    ///
    /// Empty (the default) means NO model call at all: the deterministic check
    /// is the whole monitor. There is no per-model price table in this codebase,
    /// so "cheapest" cannot be computed and is never guessed - the operator
    /// names the model, or the monitor stays free.
    #[serde(default)]
    pub stall_monitor_model: String,
    /// Global ceiling on concurrently RUNNING subagents, across every session.
    ///
    /// A batch cap (8) bounds one `invoke_subagent` call and `max_depth` bounds
    /// nesting, but the product of the two is a fan-out: with depth 2 a coordinator
    /// can spawn 8 workers, each of which can spawn 8 more, and nothing anywhere
    /// looked at the *global* count - so a single ambitious prompt could reach 584
    /// concurrent agent loops on one machine. This is the bound on that.
    #[serde(default = "default_max_active_subagents")]
    pub max_active_subagents: usize,
    /// Extra filesystem roots the user explicitly approved for tools to access
    /// outside the project workspace.
    #[serde(default)]
    pub extra_access_roots: Vec<PathBuf>,
    /// The provider belonging to the ACCOUNT whose turn this config is running.
    ///
    /// NEVER serialized, and never set on the shared install-wide config: only a
    /// per-turn clone carries it, which is exactly what
    /// [`HarnessConfig::with_model_override`] produces. That is deliberate - a
    /// config clone carries it downstream (the turn runner, a subagent, a remote
    /// execution server) without another field being threaded through every one
    /// of those call sites, and `#[serde(skip)]` keeps the credential it holds
    /// out of `config_json` and out of every API response.
    ///
    /// `None` means the turn has no account, or the account has no provider of
    /// its own, and every resolution is the install-wide one - unchanged.
    #[serde(skip, default)]
    pub account_provider: Option<AccountProvider>,
    /// Server-owned allowlist of directory prefixes a *remote execution server*
    /// may grant to a client-dispatched run. A client project that lives under
    /// one of these prefixes (e.g. a shared projects directory) is accepted;
    /// anything else is refused with 409 instead of being silently dropped.
    /// Empty means "only this server's own sandbox and extra_access_roots".
    #[serde(default)]
    pub remote_root_allowlist: Vec<PathBuf>,
    /// False until the first-run onboarding has been completed.
    #[serde(default)]
    pub onboarded: bool,
    /// Version the auto-updater last attempted to install (loop guard: never
    /// auto-install the same release twice in a row).
    #[serde(default)]
    pub last_auto_update_target: String,
    /// The `update_pin_version` that was in force for the attempt recorded in
    /// `last_auto_update_target`.
    ///
    /// The loop guard originally compared only the target, so alternating the pin
    /// between two old releases produced a "new" target on every pass and the
    /// harness installed forever (downgrade, upgrade, downgrade...). Comparing the
    /// pin too means a deliberate pin change is honoured once and then settles.
    #[serde(default)]
    pub last_auto_update_pin: String,
    /// Monotonic revision of the config row, bumped by every endpoint that
    /// mutates it (`activate_provider`, `save_mcp_server`, `save_server`,
    /// `set_active_server`, `save_automation`, `save_skill`, the path-access
    /// grant, ...). `POST /api/config` submits the *whole* config as a snapshot,
    /// so without this counter a stale snapshot silently reverted whatever those
    /// endpoints had just changed. A payload carrying an older revision than the
    /// stored one is rejected with `409 Conflict` instead.
    ///
    /// Server-owned: `merge_config_update` always keeps the stored value, so a
    /// client can never rewind it.
    #[serde(default)]
    pub config_revision: u64,
    /// The standing objective the agent works toward, set by `/goal <text>` and
    /// read back by `/goal` with no argument.
    ///
    /// `#[serde(default)]` is the whole reason this is safe to add at all: an
    /// install whose config row predates the field must still parse, which is
    /// what `skill_router_fields_deserialize_from_partial_json` asserts. Without
    /// it the field is REQUIRED and every existing database fails to load.
    ///
    /// Persisted in the config rather than a session, because the point of a goal
    /// is that it outlives a conversation: an operator states it once and every
    /// later turn - including a `/continue` of an interrupted one - still knows
    /// what it is for. A goal that vanished on restart would be a goal the model
    /// had to be reminded of, which is the whole failure this exists to prevent.
    ///
    /// Empty means no goal is set, which is the default and is not an error. A
    /// goal is prose: it is never parsed as a command, a file path or a wave
    /// number, so `/goal ; rm -rf /` sets a goal that says that in words.
    #[serde(default)]
    pub goal: String,
    /// Standing goal execution state: `""` / `"active"` | `"paused"` | `"completed"`.
    #[serde(default)]
    pub goal_status: String,
    /// Optional status note (e.g. why a goal is paused waiting for user action, or completion summary).
    #[serde(default)]
    pub goal_note: String,
    /// Session id last driving the standing goal, enabling automatic recovery on restart.
    #[serde(default)]
    pub goal_session_id: String,
}


pub fn default_update_repo() -> String {
    crate::updater::DEFAULT_REPO.to_string()
}

/// Parse an opt-in environment flag. Only explicit truthy values enable a
/// privileged capability; an empty or unset variable never does.
fn env_truthy(name: &str) -> bool {
    std::env::var(name)
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

/// Read a numeric env override, falling back when it is absent or unparseable
/// (an unparseable value is never allowed to become 0 and silently disable a
/// feature). A negative or non-finite value is refused too, so a typo cannot
/// arm a retry with a nonsense delay.
fn env_f64(name: &str, default: f64) -> f64 {
    match std::env::var(name).ok().and_then(|v| v.trim().parse::<f64>().ok()) {
        Some(v) if v.is_finite() && v >= 0.0 => v,
        _ => default,
    }
}

fn env_u32(name: &str, default: u32) -> u32 {
    match std::env::var(name).ok().and_then(|v| v.trim().parse::<u32>().ok()) {
        Some(v) if v > 0 => v,
        _ => default,
    }
}

/// True when the harness can actually reach a model with the stored config.
///
/// The wizard (and the "No model provider configured" guard) must look at every
/// way a provider can be configured - not only saved custom providers. A harness
/// that was pointed at `https://integrate.api.nvidia.com/v1` with a top-level
/// `api_key` + `model` works fine, but the old check reported "no provider".
pub fn has_usable_provider(conf: &HarnessConfig) -> bool {
    use crate::models::google_search_client::is_google_search_model;
    if conf.mock_mode {
        return true;
    }
    let base = conf.api_base.trim();
    // The exact-host check, not a substring: `https://localhost.evil.com/v1`
    // is not a local endpoint, and answering "local" for it is how a keyless
    // remote endpoint gets treated as ready to serve.
    let local_base = is_local_provider_endpoint(base);
    // A saved custom provider that can actually serve a turn. `is_usable` is
    // the same predicate the router applies, so "configured" here means
    // exactly what it means there - a row with no base is not a provider.
    let custom = conf.custom_providers.iter().any(|p| p.is_usable());
    if custom {
        return true;
    }
    // The top-level (single) provider: either an explicit key, a local endpoint
    // that needs no key, or a model that runs through a built-in integration.
    if !conf.api_key.trim().is_empty() {
        return true;
    }
    if local_base && !conf.model.trim().is_empty() {
        return true;
    }
    if is_google_search_model(&conf.model) {
        return true;
    }
    false
}

impl Default for HarnessConfig {
    fn default() -> Self {
        let current_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let default_tinyfish_key = ""; // no bundled key

        Self {
            host: "127.0.0.1".to_string(),
            port: 8080,
            api_base: std::env::var("MODEL_API_BASE").unwrap_or_default(),
            api_key: std::env::var("MODEL_API_KEY").unwrap_or_default(),
            model: std::env::var("MODEL_NAME").unwrap_or_default(),
            reasoning_effort: default_reasoning_effort(),
            display_verbosity: default_display_verbosity(),
            ui_motion: default_ui_motion(),
            send_mode: default_send_mode(),
            theme: default_theme(),
            custom_themes: HashMap::new(),
            voice_activity_detection: false,
            tinyfish_api_key: std::env::var("TINYFISH_API_KEY")
                .unwrap_or_else(|_| default_tinyfish_key.to_string()),
            provider: String::new(),
            temperature: 0.6,
            max_iterations: 0,
            max_tool_output_bytes: 16 * 1024,
            tool_timeout_secs: 30,
            sandbox_root: current_dir.clone(),
            mock_mode: false,
            allow_privileged_shell: env_truthy("HARNESS_ALLOW_PRIVILEGED_SHELL"),
            permissions: PermissionsConfig::default(),
            custom_providers: default_providers(),
            search: SearchConfig::default(),
            mcp_servers: default_mcp_servers(),
            projects: default_projects(),
            active_project_id: default_active_project_id(),
            disabled_skills: Vec::new(),
            auto_skill_router: true,
            skill_router_min_confidence: default_skill_router_min_confidence(),
            skill_router_max_skills: default_skill_router_max_skills(),
            skills_dirs: Vec::new(),
            skills_prompt_names_only: false,
            memory: MemoryConfig::default(),
            orchestrator: OrchestratorConfig::default(),
            rsi_auto_swarm: true,
            discord_webhook_url: String::new(),
            auto_continue: AutoContinueConfig {
                // Env overrides so a headless or scripted run (and a test) can
                // switch retries on without editing the config payload.
                enabled: env_truthy("HARNESS_AUTO_CONTINUE"),
                max_attempts: env_u32("HARNESS_AUTO_CONTINUE_ATTEMPTS", 5),
                initial_delay_secs: env_f64("HARNESS_AUTO_CONTINUE_INITIAL", 2.0),
                backoff_factor: env_f64("HARNESS_AUTO_CONTINUE_FACTOR", 2.0),
                max_delay_secs: env_f64("HARNESS_AUTO_CONTINUE_MAX_DELAY", 120.0),
                ..Default::default()
            },
            servers: default_servers(),
            active_server_id: default_active_server_id(),
            server_identity: String::new(),
            db_path: None,
            knowledge_only: false,
            auth_token: std::env::var("HARNESS_AUTH_TOKEN").unwrap_or_default(),
            update_repo: std::env::var("HARNESS_UPDATE_REPO")
                .unwrap_or_else(|_| default_update_repo()),
            auto_update_check: true,
            auto_update_apply: true,
            update_pin_version: std::env::var("HARNESS_UPDATE_PIN").unwrap_or_default(),
            automations: Vec::new(),
            stall_monitor_enabled: true,
            stall_monitor_model: String::new(),
            max_active_subagents: default_max_active_subagents(),
            extra_access_roots: Vec::new(),
            account_provider: None,
            remote_root_allowlist: Vec::new(),
            last_auto_update_target: String::new(),
            last_auto_update_pin: String::new(),
            onboarded: false,
            config_revision: 0,
            // No goal by default. An install that has never used `/goal` must see
            // the same behaviour as one where the command does not exist, so the
            // default is the empty string and not a placeholder nobody typed.
            goal: String::new(),
            goal_status: String::new(),
            goal_note: String::new(),
            goal_session_id: String::new(),
        }
    }
}





/// The operator values that were EXPLICITLY set on this launch.
///
/// The snapshot-based [`HarnessConfig::apply_operator_overrides`] detects
/// explicitness by comparing values against defaults, which cannot represent
/// "explicitly set to the default value". This type can: `Some` means the
/// operator said so (a flag or env var that was actually present), and `None`
/// means defer to the persisted config.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OperatorOverrides {
    pub sandbox_root: Option<PathBuf>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub api_base: Option<String>,
    pub provider: Option<String>,
    /// Additive ([`AllowlistOverride::Merge`]) or a full replacement
    /// ([`AllowlistOverride::Replace`], where an empty list removes every
    /// persisted root).
    pub remote_root_allowlist: Option<AllowlistOverride>,
    pub update_pin_version: Option<String>,
}

/// How an explicit operator allowlist override combines with the persisted one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllowlistOverride {
    /// Add these roots to the persisted list - what `--remote-allow` means.
    Merge(Vec<PathBuf>),
    /// Use exactly these roots, dropping every persisted one. The empty vec is
    /// an explicit removal of all persisted roots, which the union-merge path
    /// cannot express: a CLI flag could otherwise only ever add.
    Replace(Vec<PathBuf>),
}

impl HarnessConfig {
    /// Merge operator-provided (CLI/env) values from `incoming` over the DB-persisted `base`.
    /// `defaults` is a `HarnessConfig::default()` snapshot used to GUESS which `incoming`
    /// fields were explicitly set (they differ from the default) versus left at their default.
    ///
    /// LIMITATION, by construction: a guess from values cannot tell an explicit
    /// choice from an unset field when the two are equal. `--model X` on a
    /// machine whose `MODEL_NAME` is also `X` compares equal to the default, so
    /// this function leaves the persisted model in place even though the
    /// operator asked for `X`. A caller that knows what was actually passed
    /// must use [`Self::apply_operator_overrides_explicit`] instead; this
    /// snapshot path remains for callers that only have a config value.
    pub fn apply_operator_overrides(&mut self, incoming: &HarnessConfig, defaults: &HarnessConfig) {
        if incoming.sandbox_root != defaults.sandbox_root {
            self.apply_sandbox_override(incoming.sandbox_root.clone());
        }
        if incoming.model != defaults.model {
            self.model = incoming.model.clone();
        }
        if incoming.api_key != defaults.api_key {
            self.api_key = incoming.api_key.clone();
        }
        if incoming.api_base != defaults.api_base {
            self.api_base = incoming.api_base.clone();
        }
        if incoming.provider != defaults.provider {
            self.provider = incoming.provider.clone();
        }
        if incoming.remote_root_allowlist != defaults.remote_root_allowlist {
            self.merge_remote_root_allowlist(&incoming.remote_root_allowlist);
        }
        if incoming.update_pin_version != defaults.update_pin_version {
            self.update_pin_version = incoming.update_pin_version.clone();
        }
    }

    /// Apply the operator values that were EXPLICITLY set on this launch.
    ///
    /// Unlike [`Self::apply_operator_overrides`], nothing is guessed from a
    /// snapshot: a `Some` override applies even when it equals the default,
    /// and a `None` leaves the persisted value alone.
    pub fn apply_operator_overrides_explicit(&mut self, overrides: &OperatorOverrides) {
        if let Some(root) = &overrides.sandbox_root {
            self.apply_sandbox_override(root.clone());
        }
        if let Some(model) = &overrides.model {
            self.model = model.clone();
        }
        if let Some(key) = &overrides.api_key {
            self.api_key = key.clone();
        }
        if let Some(base) = &overrides.api_base {
            self.api_base = base.clone();
        }
        if let Some(provider) = &overrides.provider {
            self.provider = provider.clone();
        }
        match &overrides.remote_root_allowlist {
            Some(AllowlistOverride::Merge(roots)) => self.merge_remote_root_allowlist(roots),
            Some(AllowlistOverride::Replace(roots)) => {
                self.remote_root_allowlist = roots.clone()
            }
            None => {}
        }
        if let Some(pin) = &overrides.update_pin_version {
            self.update_pin_version = pin.clone();
        }
    }

    /// Point the sandbox at `root`, taking the default project with it.
    fn apply_sandbox_override(&mut self, root: PathBuf) {
        let previous = std::mem::replace(&mut self.sandbox_root, root);
        self.relocate_default_project_from(Some(&previous));
    }

    /// Add roots to the persisted allowlist, never dropping one.
    ///
    /// The CLI flag only ever ADDS, and a root the operator saved through the
    /// API must not disappear because they passed one flag. A caller that
    /// wants to remove a root uses [`AllowlistOverride::Replace`] instead.
    fn merge_remote_root_allowlist(&mut self, roots: &[PathBuf]) {
        for root in roots {
            if !self.remote_root_allowlist.iter().any(|r| r == root) {
                self.remote_root_allowlist.push(root.clone());
            }
        }
    }

    /// True when `hint` is only the install-wide default provider echoing back,
    /// rather than a request for a specific provider.
    ///
    /// A session's recorded `provider_id` is stamped by
    /// `create_session_with_options` as the install-wide `provider` whenever
    /// nothing more specific (a project default, the orchestrator) was named.
    /// Passed back in as a hint, it names the install-wide provider - so
    /// honouring it as an explicit request would let the install-wide provider
    /// outrank an account's own, which is the whole thing this wave builds.
    /// This predicate is what tells the two apart, and it is consulted for
    /// every call path because every call path derives its hint the same way.
    pub fn hint_is_install_wide_default(&self, hint: &str) -> bool {
        let wanted = self.provider.trim();
        !wanted.is_empty() && hint.trim().eq_ignore_ascii_case(wanted)
    }

    /// True when the ACCOUNT's own provider is the one that serves this turn.
    ///
    /// The hint rule is applied by [`Self::effective_provider_hint`]; by the
    /// time anything asks this question the non-request hint has already been
    /// dropped, so this only asks whether there is a usable row to use.
    pub fn uses_account_provider(&self) -> bool {
        self.account_provider
            .as_ref()
            .is_some_and(|ap| ap.is_usable())
    }

    /// The model an account's own provider runs, when it has one.
    pub fn account_provider_model(&self) -> Option<&str> {
        self.account_provider
            .as_ref()
            .filter(|ap| ap.is_usable())
            .map(|ap| ap.model.trim())
            .filter(|m| !m.is_empty())
    }

    /// Resolve `(provider_id, api_base, api_key)` for a model and optional provider hint so multiple
    /// providers can be used simultaneously across main turns, orchestrator, and subagents.
    ///
    /// The account's OWN provider sits between the explicit hints and the
    /// install-wide default (see [`HarnessConfig::account_provider`]):
    ///
    /// 1. A hint that names an install-wide `CustomProvider` - an automation,
    ///    a project default, the orchestrator, a subagent, or a session whose
    ///    provider was specifically picked. It wins, exactly as it always did.
    /// 2. The ACCOUNT's own provider, when the account has one.
    /// 3. The install-wide `CustomProvider` whose `default_model` matches.
    /// 4. The install-wide top-level `provider`/`api_base`/`api_key`.
    ///
    /// An account with no provider of its own, and an unauthenticated
    /// `LocalTrusted` caller, both reach step 3 and 4 - which is today's
    /// behaviour, byte for byte.
    pub fn resolve_provider_credentials(
        &self,
        model_id: &str,
        provider_hint: Option<&str>,
    ) -> (String, String, String) {
        // The hint, with the one that is NOT a request already dropped. This is
        // the ONLY place the filter runs, so both arms below see the same
        // answer - the bug this comment names: filtering inside
        // `uses_account_provider` instead let the install-wide default name a
        // `CustomProvider` and win BEFORE the account's was ever consulted.
        let hint = self.effective_provider_hint(provider_hint);

        // 1. A hint that names an install-wide provider.
        //
        // `is_usable` is NOT redundant here even though step 3 repeats it: this
        // arm is the one that answers an explicit request, and without it a row
        // with a base and no key would be returned for a hint that named it -
        // the turn would then be sent to an endpoint that can only answer 401,
        // with the working provider two steps further down. Skipping the
        // unusable row and continuing to steps 2-4 is the fallback the spec
        // asks for: an unusable row falls back, it does not error the turn.
        if let Some(hint) = hint {
            if let Some(p) = self.custom_providers.iter().find(|p| {
                p.enabled
                    && p.is_usable()
                    && (p.id.eq_ignore_ascii_case(hint) || p.name.eq_ignore_ascii_case(hint))
            }) {
                return (p.id.clone(), p.api_base.clone(), p.api_key.clone());
            }
        }

        // 2. The ACCOUNT's own provider.
        if self.uses_account_provider() {
            let ap = self
                .account_provider
                .as_ref()
                .filter(|ap| ap.is_usable())
                .expect("an account provider the predicate just accepted");
            return (ap.provider_id(), ap.api_base.clone(), ap.api_key.clone());
        }

        // 3. The install-wide provider whose default model matches.
        let trimmed_model = model_id.trim();
        if !trimmed_model.is_empty() {
            if let Some(p) = self.custom_providers.iter().find(|p| {
                p.enabled
                    && !p.api_base.trim().is_empty()
                    && (!p.api_key.trim().is_empty() || is_local_provider_endpoint(&p.api_base))
                    && p.default_model.eq_ignore_ascii_case(trimmed_model)
            }) {
                return (p.id.clone(), p.api_base.clone(), p.api_key.clone());
            }
        }

        // 4. The install-wide top-level default.
        (
            self.provider.clone(),
            self.api_base.clone(),
            self.api_key.clone(),
        )
    }

    /// The hint as it should be RESOLVED: the trimmed value, minus the one that
    /// is only the install-wide default echoing back.
    ///
    /// A hint that repeats the install-wide `provider` is not a request for the
    /// install-wide provider - it is what a session's `provider_id` holds when
    /// `create_session_with_options` stamped it with no more specific choice.
    /// Passing it on as-is would let the install-wide provider outrank the
    /// account's own, which is the whole feature.
    pub fn effective_provider_hint<'a>(&self, provider_hint: Option<&'a str>) -> Option<&'a str> {
        let trimmed = match provider_hint {
            Some(h) if !h.trim().is_empty() => Some(h.trim()),
            _ => None,
        };
        // Only dropped when there is something better to fall back to: with no
        // (usable) account provider the hint is left alone and resolves exactly
        // as it always did. An account row that is unusable is NOT a fallback -
        // dropping the hint for it would skip the explicit-provider arm of
        // `resolve_provider_credentials` for nothing.
        if self.uses_account_provider()
            && trimmed.is_some_and(|h| self.hint_is_install_wide_default(h))
        {
            return None;
        }
        trimmed
    }

    /// Return a cloned config configured for a specific `(model_id, provider_hint, effort)`.
    pub fn with_model_override(
        &self,
        model_id: &str,
        provider_hint: Option<&str>,
        reasoning_effort: Option<&str>,
    ) -> Self {
        let mut next = self.clone();
        let trimmed_model = model_id.trim();
        if !trimmed_model.is_empty() {
            next.model = trimmed_model.to_string();
        }
        // An account's own provider carries its own default model: a session
        // still holding the install-wide default would otherwise be sent to an
        // endpoint that was never configured to serve it. This runs BEFORE the
        // model-match arm of `resolve_provider_credentials` below, so the model
        // used to match a `CustomProvider` is already the account's.
        //
        // It is a DEFAULT, not a lock. Substituting it unconditionally rewrote
        // every explicit pick - a subagent's fleet model, a project default,
        // an automation - and the override looked applied because the provider
        // hint still resolved while its model silently did not. So it applies
        // only when nothing more specific was named: an empty request or the
        // install-wide default, with no provider hint that names a configured
        // provider.
        let hint_names_provider = provider_hint
            .and_then(|hint| self.effective_provider_hint(Some(hint)))
            .is_some_and(|hint| {
                self.custom_providers.iter().any(|p| {
                    p.enabled
                        && p.is_usable()
                        && (p.id.eq_ignore_ascii_case(hint) || p.name.eq_ignore_ascii_case(hint))
                })
            });
        let requested_is_default = trimmed_model.is_empty()
            || trimmed_model.eq_ignore_ascii_case(self.model.trim());
        if self.uses_account_provider() && requested_is_default && !hint_names_provider {
            if let Some(account_model) = self.account_provider_model() {
                next.model = account_model.to_string();
            }
        }
        let (pid, base, key) = self.resolve_provider_credentials(&next.model, provider_hint);
        next.provider = pid;
        next.api_base = base;
        next.api_key = key;
        if let Some(eff) = reasoning_effort.map(str::trim).filter(|s| !s.is_empty()) {
            next.reasoning_effort = eff.to_string();
        }
        next
    }
    /// Discover skill markdown definitions under `.harness/skills`, `skills/`,
    /// and any custom `skills_dirs` relative to the given workspace root.
    /// Built-in default skills are always available; see [`BUILTIN_SKILLS`].
    pub fn discover_skills_in(&self, workspace_root: &Path) -> Vec<SkillDefinition> {
        self.discover_skills_in_inner(workspace_root)
    }

    #[doc(hidden)]
    pub fn __builtin_skill_count() -> usize {
        crate::builtin_skills::BUILTIN_SKILLS.len()
    }

    fn discover_skills_in_inner(&self, workspace_root: &Path) -> Vec<SkillDefinition> {
        let mut dirs: Vec<PathBuf> = vec![
            workspace_root.join(".harness").join("skills"),
            workspace_root.join("skills"),
        ];
        for extra in &self.skills_dirs {
            let p = Path::new(extra);
            if p.is_absolute() {
                dirs.push(p.to_path_buf());
            } else {
                dirs.push(workspace_root.join(p));
            }
        }

        let disabled: HashSet<String> = self
            .disabled_skills
            .iter()
            .map(|s| s.to_lowercase())
            .collect();
        let mut seen_names: HashSet<String> = HashSet::new();
        let mut skills = Vec::new();

        for dir in dirs {
            if !dir.is_dir() {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            paths.sort();

            for path in paths {
                let candidate = if path.is_dir() {
                    let skill_md = path.join("SKILL.md");
                    if skill_md.is_file() {
                        Some((
                            path.file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("skill")
                                .to_string(),
                            skill_md,
                        ))
                    } else {
                        None
                    }
                } else if path.extension().and_then(|e| e.to_str()) == Some("md") {
                    Some((
                        path.file_stem()
                            .and_then(|n| n.to_str())
                            .unwrap_or("skill")
                            .to_string(),
                        path.clone(),
                    ))
                } else {
                    None
                };

                let Some((fallback_name, file_path)) = candidate else {
                    continue;
                };
                let Ok(raw) = std::fs::read_to_string(&file_path) else {
                    continue;
                };

                let (name, description, triggers, body, privileged) = parse_skill_markdown(&raw, &fallback_name);
                let norm = name.to_lowercase();
                if !seen_names.insert(norm.clone()) {
                    continue;
                }

                let rel_path = file_path
                    .strip_prefix(workspace_root)
                    .unwrap_or(&file_path)
                    .to_string_lossy()
                    .replace('\\', "/");

                skills.push(SkillDefinition {
                    name,
                    description,
                    content: body,
                    path: rel_path,
                    enabled: !disabled.contains(&norm),
                    privileged,
                    triggers,
                });
            }
        }

        // Append built-in default skills only for names not provided by the
        // workspace (scan-order wins); a workspace skill of the same name
        // overrides the built-in. Built-ins can be disabled by name.
        for builtin in crate::builtin_skills::BUILTIN_SKILLS {
            let norm = builtin.name.to_lowercase();
            if seen_names.contains(&norm) {
                continue;
            }
            skills.push(SkillDefinition {
                name: builtin.name.to_string(),
                description: builtin.description.to_string(),
                content: builtin.content.to_string(),
                path: format!("builtin://{}", builtin.name),
                enabled: !disabled.contains(&norm),
                privileged: builtin.privileged,
                triggers: builtin.triggers.iter().map(|t| (*t).to_string()).collect(),
            });
        }

        skills
    }

    #[allow(dead_code)]
    pub fn discover_skills(&self) -> Vec<SkillDefinition> {
        self.discover_skills_in(&self.sandbox_root)
    }

    /// The skills catalogue in the system prompt, plus how to use it.
    ///
    /// Skills are tool-usage playbooks. The catalogue lists names (plus
    /// descriptions unless `skills_prompt_names_only`) and a short workflow
    /// paragraph tells the model to call `read_skill` and read a matching
    /// skill BEFORE acting, never guess a body from its listing, and proceed
    /// without one when nothing fits. The heading keeps its
    /// `Available Workspace Skills` prefix; eval prompt sections key on it.
    /// The workflow rides in names-only mode too - names without the
    /// instruction would leave the model listing skills it never reads.
    pub fn format_skills_prompt_snippet(&self, workspace_root: &Path) -> String {
        let enabled: Vec<SkillDefinition> = self
            .discover_skills_in(workspace_root)
            .into_iter()
            .filter(|s| s.enabled)
            .collect();
        if enabled.is_empty() {
            return String::new();
        }
        let mut out = String::from("\nAvailable Workspace Skills (invoke via /name):\n");
        out.push_str(
            "Skills are tool-usage playbooks. When a task matches a listed skill, call \
             read_skill{name:\"<name>\"} and read it BEFORE acting; do not guess a skill's contents \
             from its name or description. If no skill fits, proceed without one. An explicit /name \
             typed by the user still activates that skill directly.\n",
        );
        for s in enabled.iter().take(40) {
            if self.skills_prompt_names_only {
                out.push_str(&format!("- /{}\n", s.name));
                continue;
            }
            let desc: String = if s.description.chars().count() > 78 {
                let mut d: String = s.description.chars().take(75).collect();
                d.push_str("...");
                d
            } else {
                s.description.clone()
            };
            if s.path.starts_with("builtin://") {
                out.push_str(&format!("- /{}: {}\n", s.name, desc));
            } else {
                out.push_str(&format!("- /{} ({}): {}\n", s.name, s.path, desc));
            }
        }
        out
    }

    /// Effective knobs for the automatic skill router. Values are clamped so a
    /// hand-edited config can never disable hinting unintentionally or flood
    /// the context with offered skills.
    pub fn skill_router_settings(&self) -> crate::skill_router::RouterSettings {
        let settings = crate::skill_router::RouterSettings {
            min_confidence: self.skill_router_min_confidence,
            max_skills: self.skill_router_max_skills as usize,
            min_margin: crate::skill_router::DEFAULT_MIN_MARGIN,
        };
        let clamped = settings.clamped();
        crate::skill_router::RouterSettings {
            min_confidence: clamped.min_confidence,
            max_skills: clamped.max_skills,
            min_margin: clamped.min_margin,
        }
    }
}

fn parse_skill_markdown(raw: &str, fallback_name: &str) -> (String, String, Vec<String>, String, bool) {
    let normalized = raw.replace("\r\n", "\n");
    let mut name = fallback_name.to_string();
    let mut description = String::new();
    let mut privileged = false;
    let mut triggers: Vec<String> = Vec::new();
    let mut body = normalized.clone();

    if let Some(rest) = normalized.strip_prefix("---\n") {
        if let Some(end_idx) = rest.find("\n---") {
            let frontmatter = &rest[..end_idx];
            body = rest[end_idx + 4..].trim_start_matches('\n').to_string();
            let mut in_triggers_list = false;
            for line in frontmatter.lines() {
                let trimmed = line.trim();
                if in_triggers_list {
                    if let Some(item) = trimmed.strip_prefix("- ") {
                        let clean = item.trim().trim_matches('"').trim_matches('\'').to_ascii_lowercase();
                        if !clean.is_empty() && !triggers.contains(&clean) {
                            triggers.push(clean);
                        }
                        continue;
                    } else if !trimmed.is_empty() {
                        in_triggers_list = false;
                    }
                }
                if let Some((k, v)) = line.split_once(':') {
                    let key = k.trim().to_lowercase();
                    let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
                    if key == "name" && !val.is_empty() {
                        name = val;
                    } else if key == "description" && !val.is_empty() {
                        description = val;
                    } else if key == "privileged" {
                        // Case-insensitive: YAML spells a boolean `True` or
                        // `TRUE` as often as `true`, and this flag is what
                        // keeps a harness-changing skill out of the auto
                        // router - a capital letter must not silently
                        // downgrade it to an ordinary skill.
                        let normalized = val.to_ascii_lowercase();
                        privileged =
                            matches!(normalized.as_str(), "1" | "true" | "yes" | "on");
                    } else if key == "triggers" || key == "aliases" {
                        let raw_list = v.trim();
                        if raw_list.is_empty() {
                            in_triggers_list = true;
                        } else {
                            let inner = raw_list.trim_start_matches('[').trim_end_matches(']');
                            for part in inner.split(',') {
                                let clean = part.trim().trim_matches('"').trim_matches('\'').to_ascii_lowercase();
                                if !clean.is_empty() && !triggers.contains(&clean) {
                                    triggers.push(clean);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if description.is_empty() {
        for line in body.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            description = t.chars().take(160).collect();
            break;
        }
    }
    if description.is_empty() {
        description = format!("Workspace skill '{}'", name);
    }

    (name, description, triggers, body, privileged)
}

#[cfg(test)]
mod operator_override_tests {
    use super::*;

    #[test]
    fn ui_motion_normalizes_to_its_three_levels() {
        assert_eq!(normalize_ui_motion("full"), "full");
        assert_eq!(normalize_ui_motion("REDUCED"), "reduced");
        assert_eq!(normalize_ui_motion(" Disabled "), "disabled");
        // Anything that is not a level must not become a fourth one: the
        // stored preference is the operator's, and a typo has to resolve to
        // the default rather than to an unknown token with no CSS behind it.
        assert_eq!(normalize_ui_motion(""), "full");
        assert_eq!(normalize_ui_motion("off"), "full");
        assert_eq!(normalize_ui_motion("bogus"), "full");
    }

    #[test]
    fn operator_fields_win_over_persisted_config() {
        let defaults = HarnessConfig::default();
        let mut db_config = defaults.clone();
        db_config.sandbox_root = PathBuf::from("/db/workspace");
        db_config.model = "db-model".to_string();
        db_config.api_key = "db-key".to_string();
        db_config.api_base = "https://db.example/v1".to_string();
        db_config.provider = "db-provider".to_string();
        db_config.port = 9999;

        let mut incoming = defaults.clone();
        incoming.sandbox_root = PathBuf::from("/cli/workspace");
        incoming.model = "cli-model".to_string();
        incoming.api_key = "cli-key".to_string();
        incoming.api_base = "https://cli.example/v1".to_string();
        incoming.provider = "cli-provider".to_string();

        db_config.apply_operator_overrides(&incoming, &defaults);

        assert_eq!(db_config.sandbox_root, PathBuf::from("/cli/workspace"));
        assert_eq!(db_config.model, "cli-model");
        assert_eq!(db_config.api_key, "cli-key");
        assert_eq!(db_config.api_base, "https://cli.example/v1");
        assert_eq!(db_config.provider, "cli-provider");
        // Untouched fields must keep the DB value.
        assert_eq!(db_config.port, 9999);
    }

    #[test]
    fn default_incoming_values_do_not_clobber_persisted_config() {
        let defaults = HarnessConfig::default();
        let mut db_config = defaults.clone();
        db_config.sandbox_root = PathBuf::from("/db/workspace");
        db_config.model = "db-model".to_string();
        db_config.api_key = "db-key".to_string();
        db_config.api_base = "https://db.example/v1".to_string();
        db_config.provider = "db-provider".to_string();

        db_config.apply_operator_overrides(&defaults, &defaults);

        assert_eq!(db_config.sandbox_root, PathBuf::from("/db/workspace"));
        assert_eq!(db_config.model, "db-model");
        assert_eq!(db_config.api_key, "db-key");
        assert_eq!(db_config.api_base, "https://db.example/v1");
        assert_eq!(db_config.provider, "db-provider");
    }

    /// The snapshot path cannot tell an explicit value from one that merely
    /// equals the default; the explicit path can, and applies it anyway.
    #[test]
    fn an_explicit_override_equal_to_the_default_still_wins() {
        let defaults = HarnessConfig::default();
        let mut persisted = defaults.clone();
        persisted.model = format!("{}-persisted", defaults.model);
        persisted.api_key = format!("{}-persisted", defaults.api_key);

        // The guess-based path sees "equal to default" and keeps the DB value.
        persisted.apply_operator_overrides(&defaults, &defaults);
        assert_eq!(persisted.model, format!("{}-persisted", defaults.model));
        assert_eq!(persisted.api_key, format!("{}-persisted", defaults.api_key));

        // The operator explicitly asked for the default value: it wins.
        persisted.apply_operator_overrides_explicit(&OperatorOverrides {
            model: Some(defaults.model.clone()),
            api_key: Some(defaults.api_key.clone()),
            ..Default::default()
        });
        assert_eq!(persisted.model, defaults.model);
        assert_eq!(persisted.api_key, defaults.api_key);
    }

    /// The union merge can only add; the explicit path can also replace, which
    /// is the only way a CLI caller could take a persisted root back out.
    #[test]
    fn an_explicit_allowlist_replace_can_remove_a_persisted_root() {
        let mut cfg = HarnessConfig::default();
        cfg.remote_root_allowlist = vec![PathBuf::from("/persisted/shared")];

        cfg.apply_operator_overrides_explicit(&OperatorOverrides {
            remote_root_allowlist: Some(AllowlistOverride::Merge(vec![PathBuf::from(
                "/cli/extra",
            )])),
            ..Default::default()
        });
        assert!(cfg
            .remote_root_allowlist
            .contains(&PathBuf::from("/persisted/shared")));
        assert!(cfg
            .remote_root_allowlist
            .contains(&PathBuf::from("/cli/extra")));

        cfg.apply_operator_overrides_explicit(&OperatorOverrides {
            remote_root_allowlist: Some(AllowlistOverride::Replace(Vec::new())),
            ..Default::default()
        });
        assert!(
            cfg.remote_root_allowlist.is_empty(),
            "an explicit empty replace removes every persisted root"
        );
    }

    fn temp_workspace(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("harness-reloc-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn project_path_of(cfg: &HarnessConfig) -> PathBuf {
        cfg.projects
            .iter()
            .find(|p| p.id == "project")
            .expect("the default project survives")
            .path
            .clone()
    }

    /// Changing `--sandbox` on an install that already ran must take the
    /// default project with it: the old path is the seeded
    /// `<old sandbox>/Project`, and the folder is carried over so its files
    /// are not abandoned.
    #[test]
    fn changing_the_sandbox_moves_the_default_project_from_the_old_one() {
        let defaults = HarnessConfig::default();
        let old_workspace = temp_workspace("old");
        let new_workspace = temp_workspace("new");
        let old_project = old_workspace.join("Project");
        std::fs::create_dir_all(&old_project).unwrap();
        std::fs::write(old_project.join("note.md"), "operator data").unwrap();

        let mut db_config = defaults.clone();
        db_config.sandbox_root = old_workspace.clone();
        db_config.projects[0].path = old_project;

        let mut incoming = defaults.clone();
        incoming.sandbox_root = new_workspace.clone();

        db_config.apply_operator_overrides(&incoming, &defaults);

        let moved = project_path_of(&db_config);
        let carried = std::fs::read_to_string(new_workspace.join("Project").join("note.md")).ok();
        let _ = std::fs::remove_dir_all(&old_workspace);
        let _ = std::fs::remove_dir_all(&new_workspace);
        assert_eq!(moved, new_workspace.join("Project"));
        assert_eq!(
            carried.as_deref(),
            Some("operator data"),
            "the project's files must move with the pointer"
        );
    }

    /// A destination that already has content is the operator's: pointing at
    /// it would silently merge two trees (and abandon the old one), so the
    /// project stays where it is.
    #[test]
    fn a_non_empty_destination_is_never_taken_over() {
        let defaults = HarnessConfig::default();
        let old_workspace = temp_workspace("occupied-old");
        let new_workspace = temp_workspace("occupied-new");
        let old_project = old_workspace.join("Project");
        std::fs::create_dir_all(&old_project).unwrap();
        std::fs::write(old_project.join("old.md"), "old").unwrap();
        let new_project = new_workspace.join("Project");
        std::fs::create_dir_all(&new_project).unwrap();
        std::fs::write(new_project.join("keep.md"), "keep").unwrap();

        let mut db_config = defaults.clone();
        db_config.sandbox_root = old_workspace.clone();
        db_config.projects[0].path = old_project.clone();

        let mut incoming = defaults.clone();
        incoming.sandbox_root = new_workspace.clone();

        db_config.apply_operator_overrides(&incoming, &defaults);

        let kept = project_path_of(&db_config);
        let old_note = old_project.join("old.md").exists();
        let new_note = new_project.join("keep.md").exists();
        let _ = std::fs::remove_dir_all(&old_workspace);
        let _ = std::fs::remove_dir_all(&new_workspace);
        assert_eq!(kept, old_project, "an occupied destination is not taken over");
        assert!(old_note, "nothing is moved out of the old project");
        assert!(new_note, "nothing in the destination is touched");
    }

    /// A project the operator chose is never moved by a `--sandbox` flag.
    #[test]
    fn a_project_the_operator_chose_is_not_moved_by_a_sandbox_change() {
        let defaults = HarnessConfig::default();
        let chosen = temp_workspace("chosen");
        let new_workspace = temp_workspace("chosen-new");
        std::fs::create_dir_all(&chosen).unwrap();

        let mut db_config = defaults.clone();
        db_config.sandbox_root = temp_workspace("chosen-old");
        db_config.projects[0].path = chosen.clone();

        let mut incoming = defaults.clone();
        incoming.sandbox_root = new_workspace.clone();

        db_config.apply_operator_overrides(&incoming, &defaults);

        let kept = project_path_of(&db_config);
        let _ = std::fs::remove_dir_all(&chosen);
        let _ = std::fs::remove_dir_all(&new_workspace);
        assert_eq!(kept, chosen, "only a seeded default project follows the sandbox");
    }
}


#[cfg(test)]
mod skill_router_config_tests {
    use super::*;

    #[test]
    fn skill_router_defaults_are_enabled_and_conservative() {
        let cfg = HarnessConfig::default();
        assert!(cfg.auto_skill_router, "auto routing should ship enabled");
        assert_eq!(cfg.skill_router_min_confidence, 0.35);
        assert_eq!(cfg.skill_router_max_skills, 2);

        let settings = cfg.skill_router_settings();
        assert_eq!(
            settings.min_confidence,
            crate::skill_router::DEFAULT_MIN_CONFIDENCE
        );
        assert_eq!(settings.max_skills, crate::skill_router::DEFAULT_MAX_SKILLS);
    }

    #[test]
    fn skill_router_fields_deserialize_from_partial_json() {
        // Configs saved before these fields existed must keep the defaults.
        let json = r#"{
            "host": "127.0.0.1",
            "port": 8080,
            "api_base": "",
            "api_key": "",
            "model": "",
            "tinyfish_api_key": "",
            "provider": "",
            "temperature": 0.6,
            "max_tool_output_bytes": 16384,
            "tool_timeout_secs": 30,
            "sandbox_root": ".",
            "mock_mode": false,
            "permissions": {
                "mode": "safe",
                "bash_policy": "ask",
                "file_write_policy": "allow",
                "file_read_policy": "allow",
                "web_policy": "allow"
            }
        }"#;
        let cfg: HarnessConfig = serde_json::from_str(json).expect("legacy config parses");
        assert!(cfg.auto_skill_router);
        assert_eq!(cfg.skill_router_min_confidence, 0.35);
        assert_eq!(cfg.skill_router_max_skills, 2);
        assert!(
            !cfg.skills_prompt_names_only,
            "the catalogue keeps descriptions unless the operator opts out"
        );
    }

    #[test]
    fn skill_router_disabling_flag_round_trips() {
        // Round-trip a full config snapshot, the way `POST /api/config` does.
        let mut value = serde_json::to_value(HarnessConfig::default()).expect("serializes");
        let obj = value.as_object_mut().expect("object");
        obj.insert("auto_skill_router".to_string(), serde_json::json!(false));
        obj.insert(
            "skill_router_min_confidence".to_string(),
            serde_json::json!(0.5),
        );
        obj.insert("skill_router_max_skills".to_string(), serde_json::json!(3));
        let cfg: HarnessConfig = serde_json::from_value(value).expect("config parses");
        assert!(!cfg.auto_skill_router);
        let settings = cfg.skill_router_settings();
        assert_eq!(settings.min_confidence, 0.5);
        assert_eq!(settings.max_skills, 3);
        let serialized = serde_json::to_value(&cfg).expect("serializes");
        assert_eq!(serialized["auto_skill_router"], serde_json::json!(false));
        assert_eq!(
            serialized["skill_router_min_confidence"],
            serde_json::json!(0.5)
        );
        assert_eq!(
            serialized["skill_router_max_skills"],
            serde_json::json!(3)
        );
    }

    #[test]
    fn router_settings_clamp_hostile_values() {
        let mut cfg = HarnessConfig::default();
        cfg.skill_router_min_confidence = f32::NAN;
        cfg.skill_router_max_skills = 99;
        let settings = cfg.skill_router_settings();
        assert_eq!(
            settings.min_confidence,
            crate::skill_router::DEFAULT_MIN_CONFIDENCE
        );
        assert_eq!(
            settings.max_skills,
            crate::skill_router::MAX_INJECTABLE_SKILLS
        );
    }
}

#[cfg(test)]
mod builtin_skills_discovery_tests {
    use super::*;

    #[test]
    fn builtins_discovered_and_can_be_disabled() {
        let cfg = HarnessConfig::default();
        let root = std::env::temp_dir().join(format!("harness-skills-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);
        let all = cfg.discover_skills_in(&root);
        assert!(all.iter().any(|s| s.name == "code" && s.path == "builtin://code"));
        assert!(all.iter().any(|s| s.name == "reviewer"));
        assert!(all.iter().filter(|s| s.name == "web-research").count() == 1);

        let mut disabled = cfg.clone();
        disabled.disabled_skills = vec!["code".to_string()];
        let after = disabled.discover_skills_in(&root);
        let code = after.iter().find(|s| s.name == "code").expect("code present");
        assert!(!code.enabled, "disabled built-in should remain listed but disabled");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn workspace_skill_overrides_builtin() {
        let cfg = HarnessConfig::default();
        let root = std::env::temp_dir().join(format!("harness-skills-override-{}", std::process::id()));
        let skills_dir = root.join(".harness").join("skills");
        std::fs::create_dir_all(&skills_dir).unwrap();
        std::fs::write(skills_dir.join("code.md"), "---\nname: code\ndescription: custom\n---\n\ncustom body").unwrap();
        let all = cfg.discover_skills_in(&root);
        let code: Vec<_> = all.iter().filter(|s| s.name == "code").collect();
        assert_eq!(code.len(), 1, "override should not duplicate");
        assert_eq!(code[0].description, "custom");
        assert!(code[0].content.contains("custom body"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The catalogue is on EVERY request, and skill bodies are already lazy,
    /// so descriptions are the only part a names-only flag can drop without
    /// losing an invocation path. The flag must keep every skill listed by
    /// name: `/name` invocation and the trigger router both resolve by name.
    #[test]
    fn names_only_catalogue_lists_every_skill_without_descriptions() {
        let cfg = HarnessConfig::default();
        let root = std::env::temp_dir().join(format!("harness-skills-names-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);

        let full = cfg.format_skills_prompt_snippet(&root);
        assert!(
            full.contains("- /code: "),
            "by default a skill line carries its description"
        );

        let mut lean = cfg.clone();
        lean.skills_prompt_names_only = true;
        let names = lean.format_skills_prompt_snippet(&root);
        assert!(
            names.contains("- /code\n"),
            "every skill stays listed by name: {names}"
        );
        assert!(
            !names.contains(": "),
            "names only means no descriptions: {names}"
        );
        assert!(
            names.len() < full.len(),
            "the flag must actually shrink the prompt"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The catalogue is a workflow, not just a list: the model is told to
    /// read a matching playbook via `read_skill` before acting and never to
    /// guess a body from its listing. Names-only mode drops descriptions,
    /// not the instruction - without it `read_skill` is undiscoverable there.
    #[test]
    fn snippet_carries_the_read_skill_workflow_in_both_modes() {
        let cfg = HarnessConfig::default();
        let root = std::env::temp_dir().join(format!("harness-skills-workflow-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);

        for lean_flag in [false, true] {
            let mut c = cfg.clone();
            c.skills_prompt_names_only = lean_flag;
            let snippet = c.format_skills_prompt_snippet(&root);
            assert!(
                snippet.starts_with("\nAvailable Workspace Skills"),
                "the heading prefix eval sections key on must stay: {snippet}"
            );
            for needle in [
                "tool-usage playbooks",
                "read_skill{name:",
                "BEFORE acting",
                "do not guess a skill's contents",
                "If no skill fits, proceed without one",
            ] {
                assert!(
                    snippet.contains(needle),
                    "names_only={lean_flag}: snippet is missing {needle:?}: {snippet}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod subagent_effort_tests {
    use super::*;

    #[test]
    fn default_is_step_down() {
        let cfg = OrchestratorConfig::default();
        assert_eq!(cfg.subagent_thinking_effort, "step_down");
    }

    #[test]
    fn step_down_lowers_one_level() {
        assert_eq!(step_down_effort("high"), "medium");
        assert_eq!(step_down_effort("medium"), "low");
        assert_eq!(step_down_effort("low"), "minimal");
        assert_eq!(step_down_effort("minimal"), "none");
        // Never goes below the floor.
        assert_eq!(step_down_effort("none"), "none");
    }

    #[test]
    fn step_down_normalizes_aliases() {
        assert_eq!(step_down_effort("HIGH"), "medium");
        assert_eq!(step_down_effort("xhigh"), "medium");
        assert_eq!(step_down_effort("med"), "low");
        // Unknown labels are passed through untouched.
        assert_eq!(step_down_effort("turbo"), "turbo");
    }

    #[test]
    fn resolve_follows_orchestrator_and_steps_down() {
        // The headline behaviour: orchestrator high -> subagent medium.
        assert_eq!(resolve_subagent_effort("step_down", "high", "medium"), "medium");
        assert_eq!(resolve_subagent_effort("step_down", "medium", "medium"), "low");
        // Explicit inherit copies the orchestrator level.
        assert_eq!(resolve_subagent_effort("inherit", "high", "medium"), "high");
        // A fixed level always wins.
        assert_eq!(resolve_subagent_effort("low", "high", "medium"), "low");
        // Empty configuration falls back to the default.
        assert_eq!(resolve_subagent_effort("", "high", "medium"), "medium");
        // Inherit with no orchestrator level uses the default.
        assert_eq!(resolve_subagent_effort("inherit", "", "medium"), "medium");
    }

    #[test]
    fn sentinels_are_recognized() {
        for s in ["step_down", "STEP-DOWN", "one_lower", "lower", "downgrade", "reduce"] {
            assert!(is_step_down_sentinel(s), "{s} should be a step-down sentinel");
        }
        for s in ["inherit", "follow", "orchestrator", "same", "parent"] {
            assert!(is_inherit_sentinel(s), "{s} should be an inherit sentinel");
        }
        assert!(!is_step_down_sentinel("high"));
        assert!(!is_inherit_sentinel("high"));
    }

    #[test]
    fn missing_field_deserializes_to_step_down() {
        // Configs written before this field existed must default to step_down.
        let cfg: OrchestratorConfig = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert_eq!(cfg.subagent_thinking_effort, "step_down");
    }
}

    /// H3 (round-9 red team, HIGH): `--remote-allow` / `--update-pin` were a no-op on
    /// every machine that had ever run once - the DB row replaced the whole config and
    /// the operator's flag evaporated, so an over-broad allowlist entry could never be
    /// taken back out. Both are operator-override fields now.
    #[test]
    fn the_cli_remote_allowlist_and_pin_survive_a_persisted_config() {
        let defaults = HarnessConfig::default();
        let mut db_config = defaults.clone();
        db_config.remote_root_allowlist = vec![PathBuf::from("/db/shared")];
        db_config.update_pin_version = "1.1.5".to_string();

        let mut incoming = defaults.clone();
        incoming.remote_root_allowlist = vec![PathBuf::from("/cli/shared")];
        incoming.update_pin_version = "1.1.3".to_string();

        db_config.apply_operator_overrides(&incoming, &defaults);

        // The operator's flag is unioned, not replaced: neither entry is lost.
        assert!(db_config
            .remote_root_allowlist
            .contains(&PathBuf::from("/cli/shared")));
        assert!(db_config
            .remote_root_allowlist
            .contains(&PathBuf::from("/db/shared")));
        assert_eq!(db_config.update_pin_version, "1.1.3");
    }

    /// A default incoming value must not clear a persisted pin or allowlist.
    #[test]
    fn default_incoming_values_leave_the_allowlist_and_pin_alone() {
        let defaults = HarnessConfig::default();
        let mut db_config = defaults.clone();
        db_config.remote_root_allowlist = vec![PathBuf::from("/db/shared")];
        db_config.update_pin_version = "1.1.5".to_string();

        db_config.apply_operator_overrides(&defaults, &defaults);

        assert_eq!(db_config.remote_root_allowlist, vec![PathBuf::from("/db/shared")]);
        assert_eq!(db_config.update_pin_version, "1.1.5");
    }

    /// P0-2 (round-9 e2e): `--sandbox` was not real. The default project was seeded
    /// beside the executable (i.e. `target/release/Project` on a release build)
    /// before the flag was applied, so the operator's sandbox stayed empty while
    /// every file the agent wrote landed in the build-output tree.
    #[test]
    fn the_default_project_follows_the_operators_sandbox() {
        let defaults = HarnessConfig::default();
        let exe_project = crate::config::default_project_path();
        // A real directory under the OS temp dir and removed at the end: the
        // relocation CREATES `<sandbox>/Project`, so a hard-coded path would
        // leave a stray tree behind (on Windows, `/tmp` is `C:\tmp`).
        let workspace =
            std::env::temp_dir().join(format!("harness-reloc-workspace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&workspace);

        let mut db_config = defaults.clone();
        db_config.projects = vec![Project {
            id: "project".to_string(),
            name: "Project".to_string(),
            path: exe_project.clone(),
            icon: "x".to_string(),
            created_at: "now".to_string(),
            is_active: true,
            defaults: Default::default(),
            extra_paths: Vec::new(),
        }];

        let mut incoming = defaults.clone();
        incoming.sandbox_root = workspace.clone();
        incoming.projects = db_config.projects.clone();

        db_config.apply_operator_overrides(&incoming, &defaults);

        let moved_path = db_config
            .projects
            .iter()
            .find(|p| p.id == "project")
            .expect("the default project survives")
            .path
            .clone();
        let _ = std::fs::remove_dir_all(&workspace);
        assert_eq!(
            moved_path,
            workspace.join("Project"),
            "the default project must live inside the workspace the operator named"
        );
    }

// ---------------------------------------------------------------------------
// Wave 17: the permission policy must fail closed.
// ---------------------------------------------------------------------------
#[cfg(test)]
mod permission_policy_tests {
    use super::*;
    use crate::plugins::contract::ToolPermission;

    /// Autonomous mode used to answer `Allow` for any tool outside its four
    /// hardcoded name groups. Adding a HighRisk tool (a new MCP server, a custom
    /// tool, a future builtin) therefore granted it hands-free execution while
    /// the mode's own documentation promised "auto-approve safe and configured
    /// operations". A tool nobody thought about is precisely the one that should
    /// not be pre-approved.
    #[test]
    fn autonomous_fails_closed_for_an_unknown_tool() {
        let perms = PermissionsConfig {
            mode: PermissionMode::Autonomous,
            ..Default::default()
        };
        assert_eq!(
            perms.policy_for_contract("mcp_brand_new__delete_everything", &ToolPermission::HighRisk),
            PermissionLevel::Ask,
            "an unlisted HighRisk tool must not be auto-approved"
        );
        assert_eq!(
            perms.policy_for_contract("mcp_brand_new__run", &ToolPermission::ShellOrNetwork),
            PermissionLevel::Ask,
            "an unlisted shell/network tool must not be auto-approved"
        );
        assert_eq!(
            perms.policy_for_contract("brand_new_read_only", &ToolPermission::ReadOnly),
            PermissionLevel::Allow,
            "a genuinely read-only tool is still free to run"
        );
        assert_eq!(
            perms.policy_for_contract("brand_new_meta", &ToolPermission::Meta),
            PermissionLevel::Allow
        );
        assert_eq!(
            perms.policy_for_contract("brand_new_writer", &ToolPermission::WorkspaceWrite),
            PermissionLevel::Allow,
            "a workspace write keeps the file_write policy's intent when it is not deny"
        );
    }

    /// A workspace-write tool must still respect a `deny` file-write policy even
    /// when it is not one of the four named tools. An unknown shell/network
    /// tool likewise honours a web deny: it cannot be told apart from a web
    /// tool, and a denial downgraded to Ask could simply be approved.
    #[test]
    fn autonomous_still_honours_a_denied_group_policy_for_unknown_tools() {
        let perms = PermissionsConfig {
            mode: PermissionMode::Autonomous,
            file_write_policy: PermissionLevel::Deny,
            ..Default::default()
        };
        assert_eq!(
            perms.policy_for_contract("brand_new_writer", &ToolPermission::WorkspaceWrite),
            PermissionLevel::Deny
        );
        let perms = PermissionsConfig {
            mode: PermissionMode::Autonomous,
            web_policy: PermissionLevel::Deny,
            ..Default::default()
        };
        assert_eq!(
            perms.policy_for_contract("brand_new_fetcher", &ToolPermission::ShellOrNetwork),
            PermissionLevel::Deny
        );
    }

    /// Auto is tier-driven, but a `deny` group policy is an explicit refusal:
    /// it must not be downgraded to `ask` (which a human could then approve).
    /// With the shipped defaults nothing is denied, so the tier answers stand.
    #[test]
    fn auto_honours_an_explicit_deny_and_keeps_the_tier_defaults() {
        let auto = PermissionsConfig {
            mode: PermissionMode::Auto,
            ..Default::default()
        };
        assert_eq!(
            auto.policy_for_contract("bash", &ToolPermission::ShellOrNetwork),
            PermissionLevel::Ask
        );
        assert_eq!(
            auto.policy_for_contract("brand_new_reader", &ToolPermission::ReadOnly),
            PermissionLevel::Allow
        );

        let denied = PermissionsConfig {
            mode: PermissionMode::Auto,
            bash_policy: PermissionLevel::Deny,
            file_write_policy: PermissionLevel::Deny,
            file_read_policy: PermissionLevel::Deny,
            web_policy: PermissionLevel::Deny,
            ..Default::default()
        };
        for (tool, tier) in [
            ("bash", ToolPermission::ShellOrNetwork),
            ("write_file", ToolPermission::WorkspaceWrite),
            ("read_file", ToolPermission::ReadOnly),
            ("web_fetch", ToolPermission::ShellOrNetwork),
        ] {
            assert_eq!(
                denied.policy_for_contract(tool, &tier),
                PermissionLevel::Deny,
                "Auto must not turn an explicit deny for {tool} into an approvable ask"
            );
        }
    }

    /// A per-tool rule beats every mode, including yolo - that is the point of
    /// having one, and it is what makes "pin the new MCP tool to ask" possible.
    #[test]
    fn a_per_tool_rule_beats_every_mode() {
        for mode in [
            PermissionMode::Yolo,
            PermissionMode::Autonomous,
            PermissionMode::Auto,
            PermissionMode::Safe,
            PermissionMode::ReadOnly,
        ] {
            let mut rules = std::collections::HashMap::new();
            rules.insert("bash".to_string(), PermissionLevel::Deny);
            let perms = PermissionsConfig {
                mode,
                rules,
                ..Default::default()
            };
            assert_eq!(
                perms.policy_for_contract("bash", &ToolPermission::ShellOrNetwork),
                PermissionLevel::Deny,
                "in {mode:?} a per-tool deny rule must win"
            );
        }
    }

    /// The dangerous tiers must resolve the same way in Safe and Autonomous.
    ///
    /// They legitimately DIFFER on `WorkspaceWrite` - Autonomous is hands-free and
    /// honours `file_write_policy` (Allow by default), while Safe asks - so the
    /// invariant worth pinning is the one that matters: nothing dangerous is
    /// silently approved by either mode for a tool nobody configured.
    #[test]
    fn safe_and_autonomous_agree_on_the_dangerous_tiers() {
        for tier in [ToolPermission::ShellOrNetwork, ToolPermission::HighRisk] {
            let safe = PermissionsConfig {
                mode: PermissionMode::Safe,
                ..Default::default()
            }
            .policy_for_contract("brand_new_tool", &tier);
            let auto = PermissionsConfig {
                mode: PermissionMode::Autonomous,
                ..Default::default()
            }
            .policy_for_contract("brand_new_tool", &tier);
            assert_eq!(
                safe, auto,
                "{tier:?}: neither mode may silently approve an unknown dangerous tool"
            );
            assert_eq!(
                auto,
                PermissionLevel::Ask,
                "{tier:?}: an unknown dangerous tool must ask, not run"
            );
        }
    }

    /// The ONE group table, pinned name by name. Moving a tool between groups
    /// changes every mode at once, so it has to be a deliberate edit here.
    #[test]
    fn group_for_tool_is_the_one_table() {
        for (group, names) in [
            (ToolGroup::Bash, &["bash"][..]),
            (
                ToolGroup::FileWrite,
                &["write_file", "edit_file", "create_artifact"][..],
            ),
            (
                ToolGroup::FileRead,
                &["read_file", "list_dir", "grep_search", "sys_info"][..],
            ),
            (
                ToolGroup::Web,
                &["web_search", "web_fetch", "browser_ui"][..],
            ),
        ] {
            for name in names {
                assert_eq!(group_for_tool(name), Some(group), "{name}");
            }
        }
        // No table knows these: the fallback must not guess a group for them.
        assert_eq!(group_for_tool("mcp_brand_new__delete_everything"), None);
        assert_eq!(group_for_tool(""), None);
    }

    /// The no-contract fallback used to answer `Allow` for anything outside a
    /// mode's hardcoded list - Auto for unknown names, ReadOnly for web tools,
    /// Autonomous for everything unnamed. It now fails closed, while every
    /// name the old tables knew keeps its answer under the shipped defaults.
    #[test]
    fn for_tool_keeps_the_known_answers_and_fails_closed() {
        let defaults = PermissionsConfig::default();
        let cases = [
            // Yolo approves what it knows.
            (PermissionMode::Yolo, "bash", PermissionLevel::Allow),
            (PermissionMode::Yolo, "web_fetch", PermissionLevel::Allow),
            // ReadOnly: local mutations refused, reads free, web asks.
            (PermissionMode::ReadOnly, "bash", PermissionLevel::Deny),
            (PermissionMode::ReadOnly, "write_file", PermissionLevel::Deny),
            (PermissionMode::ReadOnly, "create_artifact", PermissionLevel::Deny),
            (PermissionMode::ReadOnly, "read_file", PermissionLevel::Allow),
            (PermissionMode::ReadOnly, "web_search", PermissionLevel::Ask),
            (PermissionMode::ReadOnly, "browser_ui", PermissionLevel::Ask),
            // Auto: the old answers for the names its table knew.
            (PermissionMode::Auto, "bash", PermissionLevel::Ask),
            (PermissionMode::Auto, "web_fetch", PermissionLevel::Ask),
            (PermissionMode::Auto, "write_file", PermissionLevel::Allow),
            (PermissionMode::Auto, "read_file", PermissionLevel::Allow),
            // Autonomous: hands-free for the named groups.
            (PermissionMode::Autonomous, "bash", PermissionLevel::Allow),
            (PermissionMode::Autonomous, "write_file", PermissionLevel::Allow),
            (PermissionMode::Autonomous, "web_fetch", PermissionLevel::Allow),
            (PermissionMode::Autonomous, "read_file", PermissionLevel::Allow),
            // Safe: the group policies are the answers.
            (PermissionMode::Safe, "bash", PermissionLevel::Ask),
            (PermissionMode::Safe, "write_file", PermissionLevel::Allow),
            (PermissionMode::Safe, "read_file", PermissionLevel::Allow),
            (PermissionMode::Safe, "web_fetch", PermissionLevel::Allow),
        ];
        for (mode, tool, expected) in cases {
            let perms = PermissionsConfig {
                mode,
                ..defaults.clone()
            };
            assert_eq!(perms.for_tool(tool), expected, "{mode:?}/{tool}");
        }
        // A name no group knows asks in EVERY mode - never Allow.
        for mode in [
            PermissionMode::Yolo,
            PermissionMode::ReadOnly,
            PermissionMode::Auto,
            PermissionMode::Autonomous,
            PermissionMode::Safe,
        ] {
            let perms = PermissionsConfig {
                mode,
                ..defaults.clone()
            };
            assert_eq!(
                perms.for_tool("mcp_brand_new__delete_everything"),
                PermissionLevel::Ask,
                "{mode:?}: an unknown tool must not be pre-approved"
            );
        }
        // A per-tool rule is still the explicit escape hatch for an unknown name.
        let mut rules = std::collections::HashMap::new();
        rules.insert(
            "mcp_brand_new__delete_everything".to_string(),
            PermissionLevel::Allow,
        );
        let perms = PermissionsConfig {
            rules,
            ..defaults
        };
        assert_eq!(
            perms.for_tool("mcp_brand_new__delete_everything"),
            PermissionLevel::Allow,
            "the operator can name an unknown tool explicitly"
        );
    }

    /// The contract path and the no-contract fallback must agree for every
    /// named tool under the shipped defaults. They drifted once: Autonomous
    /// answered Ask on the contract path for known shell/network tools while
    /// `for_tool` answered Allow, so the mode still prompted. Tiers are each
    /// tool's real contract tier (`web_search`/`web_fetch` are ReadOnly).
    #[test]
    fn known_tools_agree_on_both_paths_under_default_policies() {
        let tools = [
            ("bash", ToolPermission::ShellOrNetwork),
            ("write_file", ToolPermission::WorkspaceWrite),
            ("edit_file", ToolPermission::WorkspaceWrite),
            ("create_artifact", ToolPermission::WorkspaceWrite),
            ("read_file", ToolPermission::ReadOnly),
            ("list_dir", ToolPermission::ReadOnly),
            ("grep_search", ToolPermission::ReadOnly),
            ("sys_info", ToolPermission::ReadOnly),
            ("web_search", ToolPermission::ReadOnly),
            ("web_fetch", ToolPermission::ReadOnly),
            ("browser_ui", ToolPermission::ShellOrNetwork),
        ];
        // Autonomous: hands-free for every named tool on both paths.
        let autonomous = PermissionsConfig {
            mode: PermissionMode::Autonomous,
            ..Default::default()
        };
        for &(tool, tier) in &tools {
            assert_eq!(
                autonomous.for_tool(tool),
                PermissionLevel::Allow,
                "Autonomous/for_tool/{tool}"
            );
            assert_eq!(
                autonomous.policy_for_contract(tool, &tier),
                autonomous.for_tool(tool),
                "Autonomous paths disagree for {tool}"
            );
        }
        // Safe: both paths answer from the group policy for a named tool.
        let safe = PermissionsConfig {
            mode: PermissionMode::Safe,
            ..Default::default()
        };
        for &(tool, tier) in &tools {
            assert_eq!(
                safe.policy_for_contract(tool, &tier),
                safe.for_tool(tool),
                "Safe paths disagree for {tool}"
            );
        }
        // Auto: agreement where the tier matches the group. The web readers
        // are excluded: their real tier is ReadOnly (contract path Allow)
        // while the no-contract fallback asks for the Web group - with no
        // contract, a human decides.
        let auto = PermissionsConfig {
            mode: PermissionMode::Auto,
            ..Default::default()
        };
        for &(tool, tier) in &tools {
            if matches!(tool, "web_search" | "web_fetch") {
                continue;
            }
            assert_eq!(
                auto.policy_for_contract(tool, &tier),
                auto.for_tool(tool),
                "Auto paths disagree for {tool}"
            );
        }
        // A denied group refuses on both paths, and a web deny does not
        // block bash: its group is Bash, not Web.
        let bash_denied = PermissionsConfig {
            mode: PermissionMode::Autonomous,
            bash_policy: PermissionLevel::Deny,
            ..Default::default()
        };
        assert_eq!(bash_denied.for_tool("bash"), PermissionLevel::Deny);
        assert_eq!(
            bash_denied.policy_for_contract("bash", &ToolPermission::ShellOrNetwork),
            PermissionLevel::Deny
        );
        let web_denied = PermissionsConfig {
            mode: PermissionMode::Autonomous,
            web_policy: PermissionLevel::Deny,
            ..Default::default()
        };
        assert_eq!(web_denied.for_tool("browser_ui"), PermissionLevel::Deny);
        assert_eq!(
            web_denied.policy_for_contract("browser_ui", &ToolPermission::ShellOrNetwork),
            PermissionLevel::Deny
        );
        assert_eq!(
            web_denied.policy_for_contract("bash", &ToolPermission::ShellOrNetwork),
            PermissionLevel::Allow,
            "web deny must not block the Bash group"
        );
    }

    /// A denied group is a refusal in the fallback too, not only on the
    /// contract path.
    #[test]
    fn for_tool_honours_a_denied_group_policy() {
        let autonomous_web_denied = PermissionsConfig {
            mode: PermissionMode::Autonomous,
            web_policy: PermissionLevel::Deny,
            ..Default::default()
        };
        assert_eq!(
            autonomous_web_denied.for_tool("web_fetch"),
            PermissionLevel::Deny
        );

        let auto_read_denied = PermissionsConfig {
            mode: PermissionMode::Auto,
            file_read_policy: PermissionLevel::Deny,
            ..Default::default()
        };
        assert_eq!(auto_read_denied.for_tool("read_file"), PermissionLevel::Deny);

        let read_only_read_denied = PermissionsConfig {
            mode: PermissionMode::ReadOnly,
            file_read_policy: PermissionLevel::Deny,
            ..Default::default()
        };
        assert_eq!(
            read_only_read_denied.for_tool("list_dir"),
            PermissionLevel::Deny
        );
    }
}

// ---------------------------------------------------------------------------
// The per-account provider
// ---------------------------------------------------------------------------

#[cfg(test)]
mod account_provider_tests {
    use super::*;

    /// An install with an install-wide provider, so the fallback has something
    /// to fall back TO and the tests can tell the two apart.
    fn install_wide_config() -> HarnessConfig {
        let mut cfg = HarnessConfig::default();
        cfg.provider = "shared".to_string();
        cfg.api_base = "https://shared.example.com/v1".to_string();
        cfg.api_key = "shared-key".to_string();
        cfg.model = "shared-model".to_string();
        cfg
    }

    fn own_provider(account_id: &str) -> AccountProvider {
        AccountProvider {
            account_id: account_id.to_string(),
            api_base: "https://personal.example.org/v1".to_string(),
            api_key: "personal-key".to_string(),
            model: "personal-model".to_string(),
            created_at: "2026-12-04T10:00:00+00:00".to_string(),
            updated_at: "2026-12-04T10:00:00+00:00".to_string(),
        }
    }

    /// With the account's provider attached, the config carries it into a turn's
    /// resolution - and NOT into the serialized config.
    #[test]
    fn w40_an_own_provider_is_reached_through_a_config_clone_and_never_serialized() {
        let cfg = install_wide_config();
        let turn = {
            let mut base = cfg.clone();
            base.account_provider = Some(own_provider("acct-1"));
            base
        };
        let resolved = turn.with_model_override("", None, None);
        assert_eq!(resolved.provider, "account:acct-1");
        assert_eq!(resolved.api_base, "https://personal.example.org/v1");
        assert_eq!(resolved.api_key, "personal-key");

        // Never serialized: `account_provider` is `#[serde(skip)]`, so it is
        // absent from the config JSON and cannot round-trip back through a POST.
        let json = serde_json::to_string(&turn).expect("serialize");
        assert!(
            !json.contains("personal-key"),
            "an account's own key must never reach config_json: {json}"
        );
        assert!(!json.contains("personal.example.org"));
    }

    /// Requirement 1: an account with NO row resolves exactly as it does today -
    /// the install-wide provider.
    #[test]
    fn w40_no_row_means_the_install_wide_provider_is_used() {
        let cfg = install_wide_config();
        assert!(cfg.account_provider.is_none());
        assert_eq!(
            cfg.resolve_provider_credentials("any-model", None),
            ("shared".to_string(), "https://shared.example.com/v1".to_string(), "shared-key".to_string()),
            "an account with no provider of its own must be unchanged"
        );
        // And an unauthenticated loopback request is the same no-account case.
        let local = cfg.with_model_override("any-model", None, None);
        assert_eq!(local.provider, "shared");
        assert_eq!(local.api_base, "https://shared.example.com/v1");
    }

    /// Requirement 2: a row means THAT provider runs - its base, its key, its model.
    #[test]
    fn w40_a_row_means_the_accounts_own_provider_runs_the_turn() {
        let mut cfg = install_wide_config();
        cfg.account_provider = Some(own_provider("acct-2"));
        let turn = cfg.with_model_override("", None, None);
        assert_eq!(turn.provider, "account:acct-2");
        assert_eq!(turn.api_base, "https://personal.example.org/v1");
        assert_eq!(turn.api_key, "personal-key");
        assert_eq!(turn.model, "personal-model", "its model, not the install-wide default's");
    }

    /// Requirement 6: the row is deleted -> the fallback is back, same values.
    #[test]
    fn w40_clearing_the_row_restores_the_install_wide_provider() {
        let mut cfg = install_wide_config();
        cfg.account_provider = Some(own_provider("acct-3"));
        assert_eq!(cfg.with_model_override("", None, None).provider, "account:acct-3");
        cfg.account_provider = None;
        let turn = cfg.with_model_override("", None, None);
        assert_eq!(turn.provider, "shared");
        assert_eq!(turn.api_base, "https://shared.example.com/v1");
        assert_eq!(turn.api_key, "shared-key");
    }

    /// Requirement 8: an automation / project / orchestrator hint still wins. The
    /// hint NAMES an install-wide provider; the account's own provider is only
    /// the default when nothing more specific was asked for.
    #[test]
    fn w40_an_explicit_provider_hint_still_beats_the_accounts_default() {
        let mut cfg = install_wide_config();
        cfg.custom_providers = vec![CustomProvider {
            id: "team".to_string(),
            name: "Team".to_string(),
            api_base: "https://team.example.com/v1".to_string(),
            api_key: "team-key".to_string(),
            default_model: "team-model".to_string(),
            is_active: true,
            enabled: true,
        }];
        cfg.account_provider = Some(own_provider("acct-4"));

        for hint in ["team", "Team"] {
            let (pid, base, key) = cfg.resolve_provider_credentials("team-model", Some(hint));
            assert_eq!((pid.as_str(), base.as_str(), key.as_str()), ("team", "https://team.example.com/v1", "team-key"),
                "an automation/orchestrator/project hint must name ITS provider: {hint}");
        }
    }

    /// A hint that echoes the install-wide default is not a request for the
    /// install-wide provider - it is the stamp a session inherits when nothing
    /// more specific was named, and it must not outrank an account's own.
    #[test]
    fn w40_a_hint_that_merely_echoes_the_default_does_not_outrank_the_account() {
        let mut cfg = install_wide_config();
        // "shared" is a REAL install-wide provider, so the hint has something
        // to match - and the whole point is that it must still lose to the
        // account's own.
        cfg.custom_providers = vec![CustomProvider {
            id: "shared".to_string(),
            name: "Shared".to_string(),
            api_base: "https://shared.example.com/v1".to_string(),
            api_key: "shared-key".to_string(),
            default_model: "shared-model".to_string(),
            is_active: true,
            enabled: true,
        }];
        cfg.account_provider = Some(own_provider("acct-5"));
        let (pid, base, key) =
            cfg.resolve_provider_credentials("shared-model", Some("shared"));
        assert_eq!((pid.as_str(), base.as_str(), key.as_str()),
            ("account:acct-5", "https://personal.example.org/v1", "personal-key"),
            "the install-wide default echoing back must not beat an account's own provider");
        assert!(cfg.hint_is_install_wide_default("shared"));
        assert!(!cfg.hint_is_install_wide_default("team"));
        assert!(!cfg.hint_is_install_wide_default(""));
        // The hint is dropped for resolution, but the predicate still sees it.
        assert_eq!(cfg.effective_provider_hint(Some("shared")), None);
        assert_eq!(cfg.effective_provider_hint(Some("team")), Some("team"));
        // With no account provider attached the same hint is left alone.
        cfg.account_provider = None;
        assert_eq!(cfg.effective_provider_hint(Some("shared")), Some("shared"));
    }

    /// The single-user path is untouched: with no account provider the hint
    /// resolves exactly as it did before this wave.
    #[test]
    fn w40_the_single_user_path_resolves_the_same_way_it_always_did() {
        let mut cfg = install_wide_config();
        cfg.custom_providers = vec![CustomProvider {
            id: "team".to_string(),
            name: "Team".to_string(),
            api_base: "https://team.example.com/v1".to_string(),
            api_key: "team-key".to_string(),
            default_model: "team-model".to_string(),
            is_active: true,
            enabled: true,
        }];
        // A hint naming a provider.
        assert_eq!(cfg.resolve_provider_credentials("", Some("Team")).0, "team");
        // A hint naming the install-wide default: with no account it resolves as
        // the install-wide provider, which is what the hint always meant.
        let (pid, base, key) = cfg.resolve_provider_credentials("", Some("shared"));
        assert_eq!((pid.as_str(), base.as_str(), key.as_str()),
            ("shared", "https://shared.example.com/v1", "shared-key"));
        // A model that matches a custom provider's default model.
        assert_eq!(cfg.resolve_provider_credentials("team-model", None).0, "team");
        // Nothing at all: the install-wide default.
        assert_eq!(cfg.resolve_provider_credentials("nothing", None).0, "shared");
    }

    /// An unusable row (no key, non-local base) is not a provider: the account
    /// falls back rather than being routed to an endpoint that can only 401.
    #[test]
    fn w40_an_unusable_row_falls_back_to_the_install_wide_provider() {
        let mut cfg = install_wide_config();
        cfg.account_provider = Some(AccountProvider {
            api_key: String::new(),
            ..own_provider("acct-6")
        });
        let turn = cfg.with_model_override("", None, None);
        assert_eq!(turn.provider, "shared");
        assert_eq!(turn.api_base, "https://shared.example.com/v1");
    }

    /// A local endpoint with a placeholder key IS usable - the same carve-out
    /// the install-wide providers make for Ollama/vLLM.
    #[test]
    fn w40_a_local_endpoint_with_a_placeholder_key_is_usable() {
        let mut cfg = install_wide_config();
        cfg.account_provider = Some(AccountProvider {
            api_base: "http://localhost:11434/v1".to_string(),
            api_key: "ollama".to_string(),
            model: "llama3".to_string(),
            ..own_provider("acct-7")
        });
        let turn = cfg.with_model_override("", None, None);
        assert_eq!(turn.provider, "account:acct-7");
        assert_eq!(turn.api_base, "http://localhost:11434/v1");
        assert_eq!(turn.model, "llama3");
    }

    /// The account provider is a DEFAULT endpoint, not a lock on the model: a
    /// subagent that names its fleet model must keep it. Unconditionally
    /// substituting the account's model made every per-subagent override look
    /// applied (the provider hint still resolved) while the model silently was
    /// not.
    #[test]
    fn w1_an_explicit_model_pick_survives_the_accounts_default() {
        let mut cfg = install_wide_config();
        cfg.account_provider = Some(own_provider("acct-9"));

        // An explicit model is kept even when the account serves the endpoint.
        let picked = cfg.with_model_override("fleet-model", Some("team"), None);
        assert_eq!(picked.model, "fleet-model");
        assert_eq!(picked.provider, "account:acct-9");

        // Nothing named: the account's own model is the default.
        let inherited = cfg.with_model_override("", None, None);
        assert_eq!(inherited.model, "personal-model");
        assert_eq!(inherited.provider, "account:acct-9");

        // The install-wide default is not an explicit pick either.
        let defaulted = cfg.with_model_override("shared-model", None, None);
        assert_eq!(defaulted.model, "personal-model");
    }

    /// The echoed install-wide default is only dropped when there is a usable
    /// account provider to fall back to. An unusable row is not a fallback, so
    /// the hint must keep resolving exactly as it did before.
    #[test]
    fn w1_an_unusable_account_row_does_not_swallow_the_hint() {
        let mut cfg = install_wide_config();
        cfg.account_provider = Some(AccountProvider {
            api_key: String::new(),
            ..own_provider("acct-8")
        });
        assert!(!cfg.uses_account_provider());
        assert_eq!(
            cfg.effective_provider_hint(Some("shared")),
            Some("shared"),
            "nothing better exists, so the hint is still what the caller asked"
        );

        cfg.account_provider = Some(own_provider("acct-8"));
        assert_eq!(
            cfg.effective_provider_hint(Some("shared")),
            None,
            "a usable account provider is the better choice the echo defers to"
        );
    }

    /// Requirement 5: a POST whose key is the redaction marker is refused, with a
    /// message that NAMES it. This is the trap that cost an hour of live
    /// verification, pinned as a test.
    #[test]
    fn w40_the_redaction_marker_is_refused_and_named() {
        let err = validate_account_provider_input(
            "https://personal.example.org/v1",
            crate::secret_redaction::SECRET_REDACTED,
            "personal-model",
        )
        .expect_err("the redaction marker must be refused");
        assert!(
            err.contains(crate::secret_redaction::SECRET_REDACTED),
            "the refusal must name the marker: {err}"
        );
        // A lightly padded copy is still the marker.
        let err2 = validate_account_provider_input(
            "https://personal.example.org/v1",
            &format!("  {}  ", crate::secret_redaction::SECRET_REDACTED),
            "personal-model",
        )
        .expect_err("a padded marker must be refused");
        assert!(err2.contains(crate::secret_redaction::SECRET_REDACTED));
    }

    #[test]
    fn w40_a_provider_input_is_validated_field_by_field() {
        let base = "https://personal.example.org/v1";
        let key = "sk-a-real-credential";
        assert!(validate_account_provider_input(base, key, "m").is_ok());
        for (b, k, m) in [
            ("", key, "m"),
            (base, "", "m"),
            (base, key, ""),
            (base, "short", "m"),
            ("", "", ""),
        ] {
            assert!(
                validate_account_provider_input(b, k, m).is_err(),
                "({b:?}, {k:?}, {m:?}) must be refused"
            );
        }
        // A local endpoint may use a short placeholder; nothing to protect.
        assert!(validate_account_provider_input("http://127.0.0.1:11434/v1", "x", "llama3").is_ok());
    }

    /// The account's provider id is namespaced so it can never collide with an
    /// install-wide `CustomProvider` id that someone happened to name after an
    /// account id.
    #[test]
    fn w40_the_account_provider_id_is_namespaced_and_not_guessable() {
        assert_eq!(account_provider_id(" acct-1 "), "account:acct-1");
        assert_eq!(account_provider_id("acct-1"), "account:acct-1");
        assert_ne!(account_provider_id("acct-1"), "acct-1");
        assert_eq!(own_provider("acct-1").provider_id(), "account:acct-1");
    }

    #[test]
    fn parse_skill_markdown_supports_inline_and_yaml_triggers() {
        let md_inline = "---\nname: my-k8s\ndescription: Deploy check\ntriggers: [kubernetes, helm, rollout]\n---\n\nRun checks.";
        let (n1, d1, t1, b1, p1) = parse_skill_markdown(md_inline, "fallback");
        assert_eq!(n1, "my-k8s");
        assert_eq!(d1, "Deploy check");
        assert_eq!(t1, vec!["kubernetes", "helm", "rollout"]);
        assert_eq!(b1.trim(), "Run checks.");
        assert!(!p1);

        let md_list = "---\nname: incident\ndescription: Triage outages\ntriggers:\n  - postmortem\n  - timeline\naliases: sla, sev1\n---\n\nSteps.";
        let (_, _, t2, _, _) = parse_skill_markdown(md_list, "fallback");
        assert_eq!(t2, vec!["postmortem", "timeline", "sla", "sev1"]);
    }
}
/// The local-endpoint check, and the lookalike hosts it must refuse.
///
/// The substring version of this check let `https://localhost.evil.com/v1`
/// count as local, and a "local" endpoint is exactly the case where the guard on
/// a base-URL change does not require a fresh key - so a stored credential could
/// be repointed at an attacker's host and kept. These tests pin the exact-host
/// version against that shape.
#[cfg(test)]
mod local_host_tests {
    use super::is_local_provider_endpoint;

    /// A real local endpoint is local.
    #[test]
    fn a_real_local_endpoint_is_local() {
        assert!(is_local_provider_endpoint("http://localhost:11434/v1"));
        assert!(is_local_provider_endpoint("http://127.0.0.1:8000/v1"));
        assert!(is_local_provider_endpoint("http://[::1]:1234/v1"));
        assert!(is_local_provider_endpoint("http://0.0.0.0:9000"));
        assert!(is_local_provider_endpoint("http://host.docker.internal:8000/v1"));
        // A bare host, which is how an operator types one.
        assert!(is_local_provider_endpoint("localhost:11434"));
    }

    /// The lookalikes are NOT local. Each of these passed the substring check.
    #[test]
    fn a_lookalike_host_is_not_local() {
        for hostile in [
            "https://localhost.evil.com/v1",
            "https://notlocalhost.example.com/v1",
            "https://evil.tld/v1#localhost",
            "https://127.0.0.1.evil.com/v1",
            "https://sub.host.docker.internal.evil.com/v1",
            "https://user@localhost@evil.tld/v1",
            "https://evil.tld/?x=localhost",
        ] {
            assert!(
                !is_local_provider_endpoint(hostile),
                "{hostile} must not be treated as a local endpoint - it is how a stored key ends up on an attacker host"
            );
        }
    }

    /// An unparseable endpoint fails CLOSED, which is the only safe direction:
    /// saying "local" is what skips the fresh-key requirement.
    #[test]
    fn an_unparseable_endpoint_is_not_local() {
        for odd in ["", "   ", "::not a url", "http://", "!!!"] {
            assert!(!is_local_provider_endpoint(odd), "{odd:?} must not be local");
        }
    }

    /// A remote endpoint is plainly remote.
    #[test]
    fn a_remote_endpoint_is_not_local() {
        assert!(!is_local_provider_endpoint("https://api.openai.com/v1"));
        assert!(!is_local_provider_endpoint("https://api.schizodev.com/v1"));
    }
}

/// The verifier profile and the RSI swarm toggle, pinned where they are decided:
/// the shipped defaults and the serde contract for saved configs.
#[cfg(test)]
mod verifier_and_rsi_swarm_tests {
    use super::*;

    #[test]
    fn fresh_configs_carry_a_read_only_verifier() {
        let profiles = default_subagent_profiles();
        let verifier = profiles
            .iter()
            .find(|p| p.id == "verifier")
            .expect("the verifier ships with a fresh config");
        assert_eq!(verifier.name, "Verifier");
        assert_eq!(verifier.thinking_effort, "high");
        assert_eq!(verifier.server_id, "local");
        assert!(verifier.read_only, "a verifier inspects and reruns; it does not edit");
        assert!(verifier.model.is_empty() && verifier.provider_id.is_empty());
        // WHEN to use it lives in the description - the orchestrator picks a
        // type by reading these, so one that does not say when is never picked.
        for when in ["confirm claims", "rerun the commands", "acceptance criteria"] {
            assert!(
                verifier.description.contains(when),
                "description must say when: missing '{when}'"
            );
        }
    }

    /// A saved profile list is the operator's. The serde field default applies
    /// only when the KEY is absent, so an install that already has profiles must
    /// not silently gain the new one on load.
    #[test]
    fn saved_profiles_are_not_augmented_with_new_defaults() {
        let mut cfg = HarnessConfig::default();
        cfg.orchestrator.subagent_profiles.retain(|p| p.id != "verifier");
        let json = serde_json::to_string(&cfg).expect("serializes");
        let back: HarnessConfig = serde_json::from_str(&json).expect("parses");
        assert!(
            !back.orchestrator.subagent_profiles.iter().any(|p| p.id == "verifier"),
            "loading a saved list must not insert a default into it"
        );
    }

    #[test]
    fn rsi_auto_swarm_defaults_true_for_a_config_that_predates_it() {
        let mut value = serde_json::to_value(HarnessConfig::default()).expect("serializes");
        value.as_object_mut().expect("object").remove("rsi_auto_swarm");
        let cfg: HarnessConfig = serde_json::from_value(value).expect("legacy config parses");
        assert!(
            cfg.rsi_auto_swarm,
            "RSI forces swarm mode unless the operator turns it off"
        );
    }

    #[test]
    fn rsi_auto_swarm_off_round_trips() {
        let mut cfg = HarnessConfig::default();
        cfg.rsi_auto_swarm = false;
        let json = serde_json::to_string(&cfg).expect("serializes");
        let back: HarnessConfig = serde_json::from_str(&json).expect("parses");
        assert!(!back.rsi_auto_swarm, "the operator's OFF must survive a save/load");
    }

    /// The default orchestrator prompt is the copy that governs general
    /// orchestration, so its sole-orchestrator rule is the same unconditional
    /// one the `/swarm` and `/rsi` directives carry: the orchestrator does not
    /// implement while the swarm runs. The narrower "a worker's slice" wording
    /// left a loophole for any work not labelled as a slice.
    #[test]
    fn the_default_orchestrator_prompt_keeps_the_orchestrator_out_of_implementation() {
        let prompt = default_orchestrator_system_prompt();
        assert!(
            prompt.contains("sole orchestrator"),
            "the prompt must say who orchestrates: {prompt}"
        );
        assert!(
            prompt.contains("do not implement while the swarm runs"),
            "the prompt must be unconditional, not slice-shaped: {prompt}"
        );
        assert!(
            !prompt.contains("a worker's slice"),
            "the narrower wording is the loophole this pins shut: {prompt}"
        );
    }

    #[test]
    fn stall_monitor_defaults_are_on_and_model_free_for_a_config_that_predates_them() {
        let mut value = serde_json::to_value(HarnessConfig::default()).expect("serializes");
        let obj = value.as_object_mut().expect("object");
        obj.remove("stall_monitor_enabled");
        obj.remove("stall_monitor_model");
        let cfg: HarnessConfig = serde_json::from_value(value).expect("legacy config parses");
        assert!(
            cfg.stall_monitor_enabled,
            "the monitor is always on unless the operator turns it off"
        );
        assert!(
            cfg.stall_monitor_model.is_empty(),
            "no model is ever guessed for the monitor"
        );
    }

    #[test]
    fn stall_monitor_fields_round_trip() {
        let mut cfg = HarnessConfig::default();
        cfg.stall_monitor_enabled = false;
        cfg.stall_monitor_model = "cheap-model".to_string();
        let json = serde_json::to_string(&cfg).expect("serializes");
        let back: HarnessConfig = serde_json::from_str(&json).expect("parses");
        assert!(!back.stall_monitor_enabled, "the operator's OFF must survive");
        assert_eq!(back.stall_monitor_model, "cheap-model");
    }

    /// The fleet-model guidance is one line, because the prompt is paid for on
    /// every turn - and it must name the verifier's cheap default and the
    /// operator-configured limit, which are the two mistakes the fleet makes.
    #[test]
    fn orchestrator_prompt_teaches_cost_fit_and_a_cheap_verifier() {
        let prompt = default_orchestrator_system_prompt();
        let guidance_lines: Vec<&str> = prompt.lines().filter(|l| l.contains("cost/fit")).collect();
        assert_eq!(guidance_lines.len(), 1, "keep the guidance to one line");
        let line = guidance_lines[0];
        for expected in [
            "cheapest capable model",
            "verifier",
            "cheapest configured model",
            "strongest for the hard core",
            "never pick a model the operator has not configured",
        ] {
            assert!(line.contains(expected), "missing '{expected}' in: {line}");
        }
    }

    #[test]
    fn subagent_model_choice_validation() {
        // Empty means inherit on every field.
        assert!(validate_subagent_model_choice("", "", "").is_ok());
        // A model, a provider id and a real level.
        assert!(validate_subagent_model_choice("deepseek-chat", "deepseek", "high").is_ok());
        // The spawn path's sentinels are values too, not mistakes.
        for effort in ["inherit", "step-down", "none", "minimal", "low", "medium"] {
            assert!(
                validate_subagent_model_choice("", "", effort).is_ok(),
                "{effort} should be accepted"
            );
        }
        // A level that does not exist would be stored and then never matched.
        let err = validate_subagent_model_choice("m", "p", "extra_high").unwrap_err();
        assert!(err.contains("thinking_effort"), "{err}");
        // A provider id with whitespace can never match a configured provider.
        assert!(validate_subagent_model_choice("", "my provider", "").is_err());
        assert!(validate_subagent_model_choice("", "p", "").is_ok());
        // Control characters are a paste accident, not an id.
        assert!(validate_subagent_model_choice("bad\nmodel", "", "").is_err());
    }
}

/// Serde compatibility of the config structs, and the defaults that decide
/// whether an endpoint counts as ready.
#[cfg(test)]
mod config_compat_tests {
    use super::*;

    /// A policy field added after an install was set up must not make the whole
    /// stored row unparseable - the loader treats a parse error as a corrupt row
    /// and silently runs from defaults instead.
    #[test]
    fn a_permissions_block_missing_a_policy_field_still_parses() {
        let perms: PermissionsConfig =
            serde_json::from_str(r#"{"bash_policy":"deny"}"#).expect("partial permissions parse");
        assert_eq!(perms.bash_policy, PermissionLevel::Deny);
        assert_eq!(perms.mode, PermissionMode::Safe);
        assert_eq!(perms.file_write_policy, PermissionLevel::Allow);
        assert_eq!(perms.file_read_policy, PermissionLevel::Allow);
        assert_eq!(perms.web_policy, PermissionLevel::Allow);
        assert!(perms.rules.is_empty());

        // The whole config row, as an older build saved it (web_policy was not
        // always a field).
        let mut value = serde_json::to_value(HarnessConfig::default()).expect("serializes");
        value["permissions"]
            .as_object_mut()
            .expect("permissions object")
            .remove("web_policy");
        let cfg: HarnessConfig =
            serde_json::from_value(value).expect("a config saved before web_policy must load");
        assert_eq!(cfg.permissions.web_policy, PermissionLevel::Allow);
    }

    /// `has_usable_provider` is the readiness gate, so a lookalike host must not
    /// pass for a local (keyless) endpoint.
    #[test]
    fn has_usable_provider_matches_local_hosts_exactly() {
        let mut cfg = HarnessConfig::default();
        cfg.mock_mode = false;
        cfg.custom_providers.clear();
        cfg.api_key.clear();
        cfg.model = "some-ordinary-model".to_string();

        cfg.api_base = "https://localhost.evil.com/v1".to_string();
        assert!(
            !has_usable_provider(&cfg),
            "a lookalike host is remote and needs a key"
        );

        cfg.api_base = "http://127.0.0.1:11434/v1".to_string();
        assert!(
            has_usable_provider(&cfg),
            "a real local endpoint needs no key"
        );
    }

    /// A custom provider with a key but no base can never serve a turn, so it
    /// must not tell the wizard that a provider is configured.
    #[test]
    fn has_usable_provider_ignores_a_base_less_custom_provider() {
        let mut cfg = HarnessConfig::default();
        cfg.mock_mode = false;
        cfg.api_key.clear();
        cfg.api_base.clear();
        cfg.model.clear();
        cfg.custom_providers = vec![CustomProvider {
            id: "acme".to_string(),
            name: "Acme".to_string(),
            api_base: String::new(),
            api_key: "sk-a-real-credential".to_string(),
            default_model: "m".to_string(),
            is_active: true,
            enabled: true,
        }];
        assert!(!has_usable_provider(&cfg));

        cfg.custom_providers[0].api_base = "https://acme.example/v1".to_string();
        assert!(has_usable_provider(&cfg));
    }

    /// `privileged` withholds a skill from the auto router. YAML booleans are
    /// spelled `True`/`TRUE` as often as `true`, and a capital letter must not
    /// turn the flag off.
    #[test]
    fn the_skill_privileged_flag_is_case_insensitive() {
        for raw in [
            "---\nname: p\ndescription: d\nprivileged: true\n---\nbody",
            "---\nname: p\ndescription: d\nprivileged: TRUE\n---\nbody",
            "---\nname: p\ndescription: d\nprivileged: Yes\n---\nbody",
        ] {
            let (_, _, _, _, privileged) = parse_skill_markdown(raw, "fallback");
            assert!(privileged, "privileged must be true for: {raw}");
        }
        let (_, _, _, _, privileged) =
            parse_skill_markdown("---\nname: p\ndescription: d\n---\nbody", "fallback");
        assert!(!privileged);
    }

    #[test]
    fn provider_base_urls_are_normalized() {
        assert_eq!(
            normalize_provider_base_url("  https://api.example.com/v1/  "),
            "https://api.example.com/v1"
        );
        // The endpoint path an operator copy-pastes is not part of the base.
        assert_eq!(
            normalize_provider_base_url("https://api.example.com/v1/chat/completions"),
            "https://api.example.com/v1"
        );
        assert_eq!(
            normalize_provider_base_url("https://api.example.com/v1/models"),
            "https://api.example.com/v1"
        );
        // A bare host gets a scheme - http only for a local one.
        assert_eq!(
            normalize_provider_base_url("api.example.com"),
            "https://api.example.com"
        );
        assert_eq!(
            normalize_provider_base_url("localhost:11434"),
            "http://localhost:11434/v1"
        );
        assert_eq!(normalize_provider_base_url("   "), "");
    }
}
