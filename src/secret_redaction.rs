//! Secret redaction for API responses.
//!
//! `GET` endpoints must never return stored credentials. But the UI re-POSTs the
//! whole config, so a redacted value that comes back on input must be recognized
//! as "unchanged" rather than overwriting the stored secret with a placeholder.
//!
//! Contract:
//! * [`SECRET_REDACTED`] is returned in place of any non-empty secret.
//! * An empty secret stays empty (no credential configured).
//! * On input, a field equal to [`SECRET_REDACTED`] restores the stored value.
//! * An empty input keeps the stored value for fields a turn cannot run
//!   without (keys, tokens, search keys - see `restore_value`) and clears
//!   optional ones (the Discord webhooks - see `restore_marker_only`).
//! * A marker is never persisted as a credential: with nothing stored to
//!   restore it becomes empty, and a stored value that is itself the marker is
//!   treated as "nothing stored".

use crate::config::{
    CustomProvider, HarnessConfig, McpServerConfig, ProjectDefaults, SearchConfig,
    ServerNodeConfig,
};

/// Placeholder returned instead of a secret value.
pub const SECRET_REDACTED: &str = "__harness_redacted__";

/// Heuristic: does this environment-variable name hold a credential?
///
/// `WEBHOOK` is here because a webhook URL's whole value is the token and its
/// name need contain none of the other needles (`DISCORD_WEBHOOK_URL` has
/// none). The same predicate drives at-rest extraction and read redaction, so
/// a name it recognises is both sealed in the blob and masked on the way out -
/// one needle, not two drifting copies.
pub fn looks_secret_key(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    const NEEDLES: [&str; 9] = [
        "KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL", "AUTH", "PRIVATE", "WEBHOOK",
    ];
    NEEDLES.iter().any(|n| upper.contains(n))
}

fn redact_value(value: &mut String) {
    if !value.is_empty() {
        *value = SECRET_REDACTED.to_string();
    }
}

/// True when `value` is the redaction marker, whitespace aside.
///
/// `crate::config::is_redaction_marker` already tolerates surrounding
/// whitespace when it refuses to store a marker as a provider key; a round trip
/// that recognised only the exact literal would happily persist
/// `"  __harness_redacted__"` as the credential instead.
fn is_marker(value: &str) -> bool {
    value.trim() == SECRET_REDACTED
}

/// A stored value that is itself the marker is not a credential.
///
/// The marker-as-secret round trip is the exact failure this module exists to
/// prevent, but it has happened before (see `AccountProviderSummary`). Treating
/// such a stored value as empty lets the next round trip heal it instead of
/// re-persisting the placeholder forever.
fn stored_value(existing: &str) -> &str {
    if is_marker(existing) {
        ""
    } else {
        existing
    }
}

fn restore_value(value: &mut String, existing: &str) {
    let stored = stored_value(existing);
    if is_marker(value) {
        // A placeholder with no matching stored secret (e.g. a renamed provider)
        // must never be persisted or sent upstream - clear it instead.
        *value = stored.to_string();
        return;
    }
    // An EMPTY incoming value must not wipe a stored secret either. `POST
    // /api/config` sends the whole config back, and any client that does not
    // echo the redacted placeholder (curl, a script, a form that was never
    // filled in) would otherwise silently delete the provider key and break
    // every later turn with "No model provider configured".
    if value.is_empty() && !stored.is_empty() {
        *value = stored.to_string();
    }
}

/// Restore a marker, but let an empty incoming value CLEAR the stored one.
///
/// The webhook is an optional notification target, not something a turn
/// depends on, so "off" has to be expressible through the same whole-config
/// POST that everything else uses. A stale client that omits the field clears
/// it - the price of a switch that can actually be turned off.
fn restore_marker_only(value: &mut String, existing: &str) {
    if is_marker(value) {
        *value = stored_value(existing).to_string();
    }
}

impl SearchConfig {
    pub fn redact_secrets(&mut self) {
        redact_value(&mut self.tinyfish_api_key);
        redact_value(&mut self.tavily_api_key);
        redact_value(&mut self.brave_api_key);
    }

    pub fn restore_secrets(&mut self, existing: &SearchConfig) {
        restore_value(&mut self.tinyfish_api_key, &existing.tinyfish_api_key);
        restore_value(&mut self.tavily_api_key, &existing.tavily_api_key);
        restore_value(&mut self.brave_api_key, &existing.brave_api_key);
    }
}

impl McpServerConfig {
    /// Redact credential-looking `env` values; leave non-secret env untouched.
    pub fn redact_secrets(&mut self) {
        for (k, v) in self.env.iter_mut() {
            if looks_secret_key(k) {
                redact_value(v);
            }
        }
    }

    pub fn restore_secrets(&mut self, existing: &McpServerConfig) {
        for (k, v) in self.env.iter_mut() {
            if is_marker(v) {
                // An env key the stored server does not have (renamed, or added
                // while its value field still showed the marker) has nothing to
                // restore. Keeping the marker would persist it and later hand
                // it to the MCP process as if it were the credential.
                *v = existing
                    .env
                    .get(k)
                    .map(|orig| stored_value(orig).to_string())
                    .unwrap_or_default();
            }
        }
    }
}

impl ServerNodeConfig {
    pub fn redact_secrets(&mut self) {
        redact_value(&mut self.api_token);
    }

    pub fn restore_secrets(&mut self, existing: &ServerNodeConfig) {
        restore_value(&mut self.api_token, &existing.api_token);
    }
}

impl CustomProvider {
    pub fn redact_secrets(&mut self) {
        redact_value(&mut self.api_key);
    }

    pub fn restore_secrets(&mut self, existing: &CustomProvider) {
        restore_value(&mut self.api_key, &existing.api_key);
    }
}

impl ProjectDefaults {
    /// A project-level Discord webhook is a credential too: it carries a token
    /// that can post into the operator's channel, so every project response
    /// answers it as [`SECRET_REDACTED`].
    pub fn redact_secrets(&mut self) {
        redact_value(&mut self.discord_webhook_url);
    }

    pub fn restore_secrets(&mut self, existing: &ProjectDefaults) {
        restore_marker_only(&mut self.discord_webhook_url, &existing.discord_webhook_url);
    }
}

impl HarnessConfig {
    /// Replace every stored credential with [`SECRET_REDACTED`] for API output.
    pub fn redact_secrets(&mut self) {
        redact_value(&mut self.api_key);
        redact_value(&mut self.tinyfish_api_key);
        redact_value(&mut self.auth_token);
        redact_value(&mut self.discord_webhook_url);
        self.search.redact_secrets();
        for p in self.custom_providers.iter_mut() {
            p.redact_secrets();
        }
        for m in self.mcp_servers.iter_mut() {
            m.redact_secrets();
        }
        for s in self.servers.iter_mut() {
            s.redact_secrets();
        }
        for p in self.projects.iter_mut() {
            p.defaults.redact_secrets();
        }
    }

    /// Undo [`HarnessConfig::redact_secrets`] on an incoming payload by restoring
    /// redacted placeholders from `existing`. Entries are matched by `id` (and
    /// provider id) so reordered lists still round-trip.
    pub fn restore_secrets(&mut self, existing: &HarnessConfig) {
        restore_value(&mut self.api_key, &existing.api_key);
        restore_value(&mut self.tinyfish_api_key, &existing.tinyfish_api_key);
        restore_value(&mut self.auth_token, &existing.auth_token);
        restore_marker_only(&mut self.discord_webhook_url, &existing.discord_webhook_url);
        self.search.restore_secrets(&existing.search);

        for p in self.custom_providers.iter_mut() {
            match existing.custom_providers.iter().find(|o| o.id == p.id) {
                Some(old) => p.restore_secrets(old),
                // New or renamed provider: a placeholder is not a real key.
                None => {
                    if is_marker(&p.api_key) {
                        p.api_key.clear();
                    }
                }
            }
        }
        for m in self.mcp_servers.iter_mut() {
            match existing.mcp_servers.iter().find(|o| o.id == m.id) {
                Some(old) => m.restore_secrets(old),
                None => {
                    for v in m.env.values_mut() {
                        if is_marker(v) {
                            v.clear();
                        }
                    }
                }
            }
        }
        for s in self.servers.iter_mut() {
            match existing.servers.iter().find(|o| o.id == s.id) {
                Some(old) => s.restore_secrets(old),
                None => {
                    if is_marker(&s.api_token) {
                        s.api_token.clear();
                    }
                }
            }
        }
        for p in self.projects.iter_mut() {
            match existing.projects.iter().find(|o| o.id == p.id) {
                Some(old) => p.defaults.restore_secrets(&old.defaults),
                // A project that does not exist yet has no stored webhook: a
                // placeholder echoed for it is not a credential and must not be
                // persisted as one.
                None => p.defaults.restore_secrets(&ProjectDefaults::default()),
            }
        }
    }

    /// True when at least one credential is configured (for `has_credentials` UI hints).
    ///
    /// Covers every field [`HarnessConfig::redact_secrets`] hides, so the hint
    /// cannot say "no credentials" about an install whose only credential is,
    /// say, an MCP env token or the auth token.
    pub fn has_any_credentials(&self) -> bool {
        !self.api_key.is_empty()
            || !self.tinyfish_api_key.is_empty()
            || !self.auth_token.is_empty()
            || !self.discord_webhook_url.is_empty()
            || !self.search.tinyfish_api_key.is_empty()
            || !self.search.tavily_api_key.is_empty()
            || !self.search.brave_api_key.is_empty()
            || self.custom_providers.iter().any(|p| !p.api_key.is_empty())
            || self
                .mcp_servers
                .iter()
                .any(|m| m.env.iter().any(|(k, v)| looks_secret_key(k) && !v.is_empty()))
            || self.servers.iter().any(|s| !s.api_token.is_empty())
            || self
                .projects
                .iter()
                .any(|p| !p.defaults.discord_webhook_url.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_then_restore_round_trips_secrets() {
        let mut existing = HarnessConfig::default();
        existing.api_key = "sk-live-1".into();
        existing.tinyfish_api_key = "tf-1".into();
        existing.auth_token = "auth-1".into();
        existing.search.tinyfish_api_key = "tf-search".into();
        existing.search.tavily_api_key = "tv-1".into();
        existing.search.brave_api_key = "bv-1".into();
        existing.custom_providers.push(CustomProvider {
            id: "acme".into(),
            name: "Acme".into(),
            api_base: "http://x/v1".into(),
            api_key: "acme-key".into(),
            default_model: "m".into(),
            is_active: false,
            enabled: true,
        });
        existing.servers.push(ServerNodeConfig {
            id: "node-1".into(),
            name: "Node".into(),
            url: "http://n".into(),
            api_token: "tok-1".into(),
            enabled: true,
            is_default: false,
        });
        existing.mcp_servers.push(McpServerConfig {
            id: "srv".into(),
            name: "srv".into(),
            transport: "stdio".into(),
            command: "x".into(),
            args: vec![],
            env: [
                ("GEMINI_API_KEY".to_string(), "gem-1".to_string()),
                ("GOOGLE_AI_MODEL".to_string(), "gemini-2.5-flash".to_string()),
            ]
            .into_iter()
            .collect(),
            url: String::new(),
            enabled: true,
        });
        existing.discord_webhook_url = "https://discord.com/api/webhooks/global".into();
        existing.projects[0].defaults.discord_webhook_url =
            "https://discord.com/api/webhooks/project".into();

        let mut out = existing.clone();
        out.redact_secrets();
        assert_eq!(out.api_key, SECRET_REDACTED);
        assert_eq!(out.tinyfish_api_key, SECRET_REDACTED);
        assert_eq!(out.auth_token, SECRET_REDACTED);
        assert_eq!(out.search.tinyfish_api_key, SECRET_REDACTED);
        assert_eq!(out.search.tavily_api_key, SECRET_REDACTED);
        assert_eq!(out.search.brave_api_key, SECRET_REDACTED);
        // A webhook is a credential: it carries a token that can post into the
        // operator's channel, at the global level and per project.
        assert_eq!(out.discord_webhook_url, SECRET_REDACTED);
        assert_eq!(out.projects[0].defaults.discord_webhook_url, SECRET_REDACTED);
        let acme = out.custom_providers.iter().find(|p| p.id == "acme").unwrap();
        assert_eq!(acme.api_key, SECRET_REDACTED);
        let node = out.servers.iter().find(|s| s.id == "node-1").unwrap();
        assert_eq!(node.api_token, SECRET_REDACTED);
        let srv = out.mcp_servers.iter().find(|m| m.id == "srv").unwrap();
        assert_eq!(srv.env["GEMINI_API_KEY"], SECRET_REDACTED);
        assert_eq!(srv.env["GOOGLE_AI_MODEL"], "gemini-2.5-flash");

        // Simulate the client re-POSTing the redacted snapshot unchanged.
        out.restore_secrets(&existing);
        assert_eq!(out.api_key, "sk-live-1");
        assert_eq!(out.tinyfish_api_key, "tf-1");
        assert_eq!(out.auth_token, "auth-1");
        assert_eq!(out.search.tinyfish_api_key, "tf-search");
        assert_eq!(out.search.tavily_api_key, "tv-1");
        assert_eq!(out.search.brave_api_key, "bv-1");
        assert_eq!(out.discord_webhook_url, "https://discord.com/api/webhooks/global");
        assert_eq!(
            out.projects[0].defaults.discord_webhook_url,
            "https://discord.com/api/webhooks/project"
        );
        let acme = out.custom_providers.iter().find(|p| p.id == "acme").unwrap();
        assert_eq!(acme.api_key, "acme-key");
        let node = out.servers.iter().find(|s| s.id == "node-1").unwrap();
        assert_eq!(node.api_token, "tok-1");
        let srv = out.mcp_servers.iter().find(|m| m.id == "srv").unwrap();
        assert_eq!(srv.env["GEMINI_API_KEY"], "gem-1");
    }

    #[test]
    fn empty_input_keeps_the_stored_credential() {
        let mut existing = HarnessConfig::default();
        existing.api_key = "sk-live-1".into();

        // An empty incoming value is preserved by the newer `restore_secrets` contract:
        // `POST /api/config` sends the whole config back, so a client that omits
        // the (redacted) key must not wipe the stored one and break every later
        // turn with "No model provider configured".
        let mut incoming = existing.clone();
        incoming.api_key = String::new();
        incoming.restore_secrets(&existing);
        assert_eq!(incoming.api_key, "sk-live-1");

        // Empty stays empty (no credential configured).
        let mut none = HarnessConfig::default();
        none.redact_secrets();
        assert_eq!(none.api_key, "");
    }

    #[test]
    fn non_secret_mcp_env_is_not_redacted() {
        let mut m = McpServerConfig {
            id: "s".into(),
            name: "s".into(),
            transport: "stdio".into(),
            command: "x".into(),
            args: vec![],
            env: [
                ("GOOGLE_AI_MODEL".to_string(), "gemini-2.5-flash".to_string()),
                ("MY_TOKEN".to_string(), "secret".to_string()),
            ]
            .into_iter()
            .collect(),
            url: String::new(),
            enabled: true,
        };
        m.redact_secrets();
        assert_eq!(m.env["GOOGLE_AI_MODEL"], "gemini-2.5-flash");
        assert_eq!(m.env["MY_TOKEN"], SECRET_REDACTED);
    }

    /// A webhook URL's whole value is the token and its name contains none of
    /// the other needles. At-rest extraction and read redaction share one
    /// predicate, so the GET surfaces cannot echo in clear what the blob seals.
    #[test]
    fn a_webhook_named_mcp_env_is_redacted() {
        let mut m = McpServerConfig {
            id: "s".into(),
            name: "s".into(),
            transport: "stdio".into(),
            command: "x".into(),
            args: vec![],
            env: [(
                "DISCORD_WEBHOOK_URL".to_string(),
                "https://discord.com/api/webhooks/x/y".to_string(),
            )]
            .into_iter()
            .collect(),
            url: String::new(),
            enabled: true,
        };
        m.redact_secrets();
        assert_eq!(m.env["DISCORD_WEBHOOK_URL"], SECRET_REDACTED);
    }

    #[test]
    fn a_webhook_marker_is_restored_but_empty_clears_it() {
        let mut existing = HarnessConfig::default();
        existing.discord_webhook_url = "https://discord.com/api/webhooks/g".into();
        existing.projects[0].defaults.discord_webhook_url =
            "https://discord.com/api/webhooks/p".into();

        // The settings UI echoes the masked value back: unchanged.
        let mut echo = existing.clone();
        echo.redact_secrets();
        echo.restore_secrets(&existing);
        assert_eq!(echo.discord_webhook_url, "https://discord.com/api/webhooks/g");
        assert_eq!(
            echo.projects[0].defaults.discord_webhook_url,
            "https://discord.com/api/webhooks/p"
        );

        // Turning notifications off must be expressible: an explicit empty
        // value clears, unlike api_key where empty means "keep the stored one".
        let mut cleared = existing.clone();
        cleared.discord_webhook_url = String::new();
        cleared.projects[0].defaults.discord_webhook_url = String::new();
        cleared.restore_secrets(&existing);
        assert_eq!(cleared.discord_webhook_url, "");
        assert_eq!(cleared.projects[0].defaults.discord_webhook_url, "");
    }

    #[test]
    fn placeholder_for_unknown_provider_is_cleared_not_persisted() {
        // A renamed/added provider echoes the redaction placeholder back; there is
        // no stored key for the new id, so it must be cleared rather than stored
        // and later sent upstream as a literal key.
        let existing = HarnessConfig::default();
        let mut incoming = HarnessConfig::default();
        incoming.custom_providers = vec![CustomProvider {
            id: "brand-new".into(),
            name: "Brand New".into(),
            api_base: "https://api.example.com/v1".into(),
            api_key: SECRET_REDACTED.into(),
            default_model: "m".into(),
            is_active: true,
            enabled: true,
        }];
        incoming.servers = vec![ServerNodeConfig {
            id: "new-node".into(),
            name: "New".into(),
            url: "https://n.example".into(),
            api_token: SECRET_REDACTED.into(),
            enabled: true,
            is_default: false,
        }];
        incoming.mcp_servers = vec![McpServerConfig {
            id: "new-mcp".into(),
            name: "New MCP".into(),
            transport: "stdio".into(),
            command: "x".into(),
            args: vec![],
            env: [("GEMINI_API_KEY".to_string(), SECRET_REDACTED.to_string())]
                .into_iter()
                .collect(),
            url: String::new(),
            enabled: true,
        }];
        incoming.projects[0].defaults.discord_webhook_url = SECRET_REDACTED.into();
        incoming.restore_secrets(&existing);
        assert_eq!(incoming.custom_providers[0].api_key, "");
        assert_eq!(incoming.servers[0].api_token, "");
        assert_eq!(incoming.mcp_servers[0].env["GEMINI_API_KEY"], "");
        assert_eq!(incoming.projects[0].defaults.discord_webhook_url, "");
    }

    #[test]
    fn mcp_marker_for_unknown_env_key_is_cleared_not_persisted() {
        // The stored server has GEMINI_API_KEY; the client renamed the entry
        // while the value field still showed the marker. There is nothing to
        // restore for the new name, so the marker must become empty - keeping
        // it would hand "__harness_redacted__" to the MCP process as the token.
        let mut existing = McpServerConfig {
            id: "srv".into(),
            name: "srv".into(),
            transport: "stdio".into(),
            command: "x".into(),
            args: vec![],
            env: [("GEMINI_API_KEY".to_string(), "gem-1".to_string())]
                .into_iter()
                .collect(),
            url: String::new(),
            enabled: true,
        };
        existing.env.insert("EMPTY_TOKEN".to_string(), String::new());
        let mut incoming = existing.clone();
        incoming.env.insert("GEMINI_API_KEY".to_string(), SECRET_REDACTED.to_string());
        incoming.env.insert("RENAMED_API_KEY".to_string(), SECRET_REDACTED.to_string());
        incoming.env.insert("EMPTY_TOKEN".to_string(), SECRET_REDACTED.to_string());

        incoming.restore_secrets(&existing);
        assert_eq!(incoming.env["GEMINI_API_KEY"], "gem-1");
        assert_eq!(incoming.env["RENAMED_API_KEY"], "");
        assert_eq!(incoming.env["EMPTY_TOKEN"], "");
    }

    #[test]
    fn marker_with_surrounding_whitespace_is_recognised() {
        // `config::is_redaction_marker` trims; a round trip that did not would
        // store the padded placeholder as the credential.
        let mut existing = HarnessConfig::default();
        existing.api_key = "sk-live-1".into();
        existing.discord_webhook_url = "https://discord.com/api/webhooks/g".into();

        let mut incoming = existing.clone();
        incoming.api_key = format!("  {SECRET_REDACTED}  ");
        incoming.discord_webhook_url = format!("\t{SECRET_REDACTED}\n");
        incoming.restore_secrets(&existing);
        assert_eq!(incoming.api_key, "sk-live-1");
        assert_eq!(incoming.discord_webhook_url, "https://discord.com/api/webhooks/g");
    }

    #[test]
    fn a_stored_marker_is_treated_as_no_credential() {
        // A database that already stored the placeholder (the documented past
        // failure) must heal on the next round trip, not re-store it forever.
        let mut existing = HarnessConfig::default();
        existing.api_key = SECRET_REDACTED.into();
        existing.discord_webhook_url = SECRET_REDACTED.into();

        let mut incoming = existing.clone();
        incoming.restore_secrets(&existing);
        assert_eq!(incoming.api_key, "");
        assert_eq!(incoming.discord_webhook_url, "");

        // A real key supplied by the client is never discarded.
        let mut fresh = existing.clone();
        fresh.api_key = "sk-real".into();
        fresh.restore_secrets(&existing);
        assert_eq!(fresh.api_key, "sk-real");
    }

    #[test]
    fn has_any_credentials_covers_every_redacted_field() {
        assert!(!HarnessConfig::default().has_any_credentials());
        let cases: Vec<fn(&mut HarnessConfig)> = vec![
            |c| c.api_key = "k".into(),
            |c| c.tinyfish_api_key = "k".into(),
            |c| c.auth_token = "k".into(),
            |c| c.discord_webhook_url = "k".into(),
            |c| c.search.tinyfish_api_key = "k".into(),
            |c| c.search.tavily_api_key = "k".into(),
            |c| c.search.brave_api_key = "k".into(),
            |c| {
                c.custom_providers.push(CustomProvider {
                    id: "p".into(),
                    name: "p".into(),
                    api_base: "http://x".into(),
                    api_key: "k".into(),
                    default_model: "m".into(),
                    is_active: false,
                    enabled: true,
                })
            },
            |c| {
                c.mcp_servers.push(McpServerConfig {
                    id: "m".into(),
                    name: "m".into(),
                    transport: "stdio".into(),
                    command: "x".into(),
                    args: vec![],
                    env: [("MY_TOKEN".to_string(), "k".to_string())]
                        .into_iter()
                        .collect(),
                    url: String::new(),
                    enabled: true,
                })
            },
            |c| {
                c.servers.push(ServerNodeConfig {
                    id: "s".into(),
                    name: "s".into(),
                    url: "http://n".into(),
                    api_token: "k".into(),
                    enabled: true,
                    is_default: false,
                })
            },
            |c| c.projects[0].defaults.discord_webhook_url = "k".into(),
        ];
        for (i, set) in cases.iter().enumerate() {
            let mut cfg = HarnessConfig::default();
            set(&mut cfg);
            assert!(cfg.has_any_credentials(), "credential case {i} not detected");
        }
    }

    #[test]
    fn no_providers_are_shipped_by_default() {
        let cfg = HarnessConfig::default();
        assert!(
            cfg.custom_providers.is_empty(),
            "the harness must ship with no configured provider"
        );
        assert_eq!(cfg.provider, "");
        assert_eq!(cfg.api_key, "");
        assert_eq!(cfg.api_base, "");
        assert!(!cfg.has_any_credentials());
    }
}