//! Splitting credentials out of `HarnessConfig` so they can be encrypted at rest.
//!
//! `app_config.config_json` stores the configuration with every credential
//! blanked; the credentials themselves live in `app_secrets` encrypted with the
//! master key (see [`crate::crypto`]). This keeps the readable config free of
//! secrets while leaving all call sites working with a fully-populated config.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::config::{is_local_provider_endpoint, HarnessConfig};
use crate::secret_redaction::looks_secret_key;

/// All credential material from a `HarnessConfig`, keyed by stable ids so the
/// blob survives reordering of providers/servers.
///
/// Every field is `serde(default)` so a blob written by an older build still
/// deserializes: a missing field is "no stored value", never a parse error.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SecretsBlob {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub api_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tinyfish_api_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub auth_token: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub search_tinyfish_api_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub search_tavily_api_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub search_brave_api_key: String,
    /// Global Discord webhook. The URL itself is the bearer token, so it is a
    /// credential exactly like `api_key`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub discord_webhook_url: String,
    /// provider id -> api_key
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub provider_keys: BTreeMap<String, String>,
    /// server id -> api_token
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub server_tokens: BTreeMap<String, String>,
    /// mcp server id -> (env key -> value), credential-looking keys only
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mcp_env: BTreeMap<String, BTreeMap<String, String>>,
    /// project id -> the project's Discord webhook
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub project_discord_webhooks: BTreeMap<String, String>,
}

/// Does this MCP env name hold a credential?
///
/// [`looks_secret_key`] is the shared heuristic, but a webhook URL is a
/// credential whose whole value is the token and whose name need not contain
/// any of the shared needles (`DISCORD_WEBHOOK_URL` has none). So webhook names
/// count here too. Kept as an add-on rather than folded into the shared
/// predicate, which also drives API redaction: that predicate should grow the
/// same needle so a GET cannot echo the value back in clear text.
fn looks_secret_env_key(name: &str) -> bool {
    looks_secret_key(name) || name.to_ascii_uppercase().contains("WEBHOOK")
}

impl SecretsBlob {
    pub fn is_empty(&self) -> bool {
        self.api_key.is_empty()
            && self.tinyfish_api_key.is_empty()
            && self.auth_token.is_empty()
            && self.search_tinyfish_api_key.is_empty()
            && self.search_tavily_api_key.is_empty()
            && self.search_brave_api_key.is_empty()
            && self.discord_webhook_url.is_empty()
            && self.provider_keys.is_empty()
            && self.server_tokens.is_empty()
            && self.mcp_env.is_empty()
            && self.project_discord_webhooks.is_empty()
    }
}

impl HarnessConfig {
    /// Move every credential out of `self` (leaving empty strings) and return it.
    pub fn extract_secrets(&mut self) -> SecretsBlob {
        let mut blob = SecretsBlob {
            api_key: std::mem::take(&mut self.api_key),
            tinyfish_api_key: std::mem::take(&mut self.tinyfish_api_key),
            auth_token: std::mem::take(&mut self.auth_token),
            search_tinyfish_api_key: std::mem::take(&mut self.search.tinyfish_api_key),
            search_tavily_api_key: std::mem::take(&mut self.search.tavily_api_key),
            search_brave_api_key: std::mem::take(&mut self.search.brave_api_key),
            discord_webhook_url: std::mem::take(&mut self.discord_webhook_url),
            ..Default::default()
        };
        for p in self.custom_providers.iter_mut() {
            // Local providers (Ollama/vLLM) use placeholder keys; nothing to encrypt.
            // `is_local_provider_endpoint` compares the parsed HOST exactly, so a
            // lookalike like `https://localhost.evil.com` is not local and its key
            // is moved into the encrypted blob like any other remote credential.
            if is_local_provider_endpoint(&p.api_base) {
                continue;
            }
            let key = std::mem::take(&mut p.api_key);
            if !key.is_empty() {
                blob.provider_keys.insert(p.id.clone(), key);
            }
        }
        for s in self.servers.iter_mut() {
            let token = std::mem::take(&mut s.api_token);
            if !token.is_empty() {
                blob.server_tokens.insert(s.id.clone(), token);
            }
        }
        for m in self.mcp_servers.iter_mut() {
            let mut env = BTreeMap::new();
            let secret_keys: Vec<String> = m
                .env
                .keys()
                .filter(|k| looks_secret_env_key(k))
                .cloned()
                .collect();
            for k in secret_keys {
                if let Some(v) = m.env.remove(&k) {
                    if !v.is_empty() {
                        env.insert(k, v);
                    }
                }
            }
            if !env.is_empty() {
                blob.mcp_env.insert(m.id.clone(), env);
            }
        }
        for p in self.projects.iter_mut() {
            let hook = std::mem::take(&mut p.defaults.discord_webhook_url);
            if !hook.is_empty() {
                blob.project_discord_webhooks.insert(p.id.clone(), hook);
            }
        }
        blob
    }

    /// Put credentials back into `self`.
    pub fn apply_secrets(&mut self, blob: &SecretsBlob) {
        self.api_key = blob.api_key.clone();
        self.tinyfish_api_key = blob.tinyfish_api_key.clone();
        self.auth_token = blob.auth_token.clone();
        self.search.tinyfish_api_key = blob.search_tinyfish_api_key.clone();
        self.search.tavily_api_key = blob.search_tavily_api_key.clone();
        self.search.brave_api_key = blob.search_brave_api_key.clone();
        // The webhook fields are newer than the blob format: an old blob has no
        // entry for them while `config_json` still holds the only copy. An empty
        // stored value therefore keeps what is already there instead of wiping a
        // legacy plaintext webhook during the upgrade. (Extract never stores an
        // empty value, so this cannot resurrect one the operator cleared.)
        if !blob.discord_webhook_url.is_empty() {
            self.discord_webhook_url = blob.discord_webhook_url.clone();
        }
        for p in self.custom_providers.iter_mut() {
            if let Some(v) = blob.provider_keys.get(&p.id) {
                p.api_key = v.clone();
            }
        }
        for s in self.servers.iter_mut() {
            if let Some(v) = blob.server_tokens.get(&s.id) {
                s.api_token = v.clone();
            }
        }
        for m in self.mcp_servers.iter_mut() {
            if let Some(env) = blob.mcp_env.get(&m.id) {
                for (k, v) in env {
                    m.env.insert(k.clone(), v.clone());
                }
            }
        }
        for p in self.projects.iter_mut() {
            if let Some(v) = blob.project_discord_webhooks.get(&p.id) {
                if !v.is_empty() {
                    p.defaults.discord_webhook_url = v.clone();
                }
            }
        }
    }

    /// True when the config currently holds any credential.
    pub fn has_secrets(&self) -> bool {
        !self.api_key.is_empty()
            || !self.tinyfish_api_key.is_empty()
            || !self.auth_token.is_empty()
            || !self.search.tinyfish_api_key.is_empty()
            || !self.search.tavily_api_key.is_empty()
            || !self.search.brave_api_key.is_empty()
            || !self.discord_webhook_url.is_empty()
            || self
                .custom_providers
                .iter()
                .any(|p| !is_local_provider_endpoint(&p.api_base) && !p.api_key.is_empty())
            || self.servers.iter().any(|s| !s.api_token.is_empty())
            || self
                .mcp_servers
                .iter()
                .any(|m| m.env.iter().any(|(k, v)| looks_secret_env_key(k) && !v.is_empty()))
            || self
                .projects
                .iter()
                .any(|p| !p.defaults.discord_webhook_url.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CustomProvider, McpServerConfig, ServerNodeConfig};

    fn provider(id: &str, api_base: &str, api_key: &str) -> CustomProvider {
        CustomProvider {
            id: id.into(),
            name: id.into(),
            api_base: api_base.into(),
            api_key: api_key.into(),
            default_model: "m".into(),
            is_active: false,
            enabled: true,
        }
    }

    fn mcp(id: &str, env: &[(&str, &str)]) -> McpServerConfig {
        McpServerConfig {
            id: id.into(),
            name: id.into(),
            transport: "stdio".into(),
            command: "x".into(),
            args: vec![],
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            url: String::new(),
            enabled: true,
        }
    }

    fn sample() -> HarnessConfig {
        let mut cfg = HarnessConfig::default();
        cfg.api_key = "top-secret".into();
        cfg.tinyfish_api_key = "tf".into();
        cfg.auth_token = "auth".into();
        cfg.search.tavily_api_key = "tv".into();
        cfg.discord_webhook_url = "https://discord.com/api/webhooks/global".into();
        cfg.projects[0].defaults.discord_webhook_url =
            "https://discord.com/api/webhooks/project".into();
        cfg.custom_providers.push(provider("acme", "http://x/v1", "acme-key"));
        cfg.servers.push(ServerNodeConfig {
            id: "n1".into(),
            name: "N1".into(),
            url: "http://n".into(),
            api_token: "tok".into(),
            enabled: true,
            is_default: false,
        });
        cfg.mcp_servers.push(mcp(
            "m1",
            &[
                ("GEMINI_API_KEY", "gem"),
                ("GOOGLE_AI_MODEL", "gemini-2.5-flash"),
                ("DISCORD_WEBHOOK_URL", "https://discord.com/api/webhooks/mcp"),
            ],
        ));
        cfg
    }

    #[test]
    fn extract_then_apply_round_trips_every_credential() {
        let mut cfg = sample();
        assert!(cfg.has_secrets());
        let blob = cfg.extract_secrets();

        // Nothing secret may remain in the config.
        assert!(cfg.api_key.is_empty());
        assert!(cfg.tinyfish_api_key.is_empty());
        assert!(cfg.auth_token.is_empty());
        assert!(cfg.search.tavily_api_key.is_empty());
        assert!(cfg.discord_webhook_url.is_empty());
        assert!(cfg
            .projects
            .iter()
            .all(|p| p.defaults.discord_webhook_url.is_empty()));
        // Non-local providers are blanked; local ones (Ollama placeholder) are not secrets.
        assert!(cfg
            .custom_providers
            .iter()
            .filter(|p| !is_local_provider_endpoint(&p.api_base))
            .all(|p| p.api_key.is_empty()));
        assert!(cfg.servers.iter().all(|s| s.api_token.is_empty()));
        assert!(cfg
            .mcp_servers
            .iter()
            .all(|m| !m.env.contains_key("GEMINI_API_KEY")));
        assert!(cfg
            .mcp_servers
            .iter()
            .all(|m| !m.env.contains_key("DISCORD_WEBHOOK_URL")));
        // Non-secret env survives in the plain config.
        assert_eq!(
            cfg.mcp_servers.iter().find(|m| m.id == "m1").unwrap().env["GOOGLE_AI_MODEL"],
            "gemini-2.5-flash"
        );
        assert!(!cfg.has_secrets());

        assert_eq!(blob.api_key, "top-secret");
        assert_eq!(blob.tinyfish_api_key, "tf");
        assert_eq!(blob.auth_token, "auth");
        assert_eq!(blob.search_tavily_api_key, "tv");
        assert_eq!(blob.discord_webhook_url, "https://discord.com/api/webhooks/global");
        assert_eq!(
            blob.project_discord_webhooks.get("project").map(String::as_str),
            Some("https://discord.com/api/webhooks/project")
        );

        cfg.apply_secrets(&blob);
        assert_eq!(cfg.api_key, "top-secret");
        assert_eq!(cfg.tinyfish_api_key, "tf");
        assert_eq!(cfg.auth_token, "auth");
        assert_eq!(cfg.search.tavily_api_key, "tv");
        assert_eq!(cfg.discord_webhook_url, "https://discord.com/api/webhooks/global");
        assert_eq!(
            cfg.projects[0].defaults.discord_webhook_url,
            "https://discord.com/api/webhooks/project"
        );
        assert_eq!(
            cfg.custom_providers.iter().find(|p| p.id == "acme").unwrap().api_key,
            "acme-key"
        );
        assert_eq!(
            cfg.servers.iter().find(|s| s.id == "n1").unwrap().api_token,
            "tok"
        );
        assert_eq!(
            cfg.mcp_servers.iter().find(|m| m.id == "m1").unwrap().env["GEMINI_API_KEY"],
            "gem"
        );
        assert_eq!(
            cfg.mcp_servers.iter().find(|m| m.id == "m1").unwrap().env["DISCORD_WEBHOOK_URL"],
            "https://discord.com/api/webhooks/mcp"
        );
        assert!(cfg.has_secrets());
    }

    #[test]
    fn serialized_config_contains_no_secret_values() {
        let mut cfg = sample();
        cfg.extract_secrets();
        let json = serde_json::to_string(&cfg).unwrap();
        for needle in [
            "top-secret",
            "acme-key",
            "\"tok\"",
            "\"gem\"",
            "\"tv\"",
            "\"tf\"",
            "discord.com/api/webhooks/global",
            "discord.com/api/webhooks/project",
            "discord.com/api/webhooks/mcp",
        ] {
            assert!(!json.contains(needle), "config JSON leaked {needle}");
        }
    }

    #[test]
    fn blob_omits_empty_fields() {
        let mut cfg = HarnessConfig::default();
        let blob = cfg.extract_secrets();
        assert!(blob.is_empty());
        let json = serde_json::to_string(&blob).unwrap();
        assert_eq!(json, "{}", "empty blob should serialize to an empty object");
    }

    /// A host that merely CONTAINS `localhost` is not the local machine. The
    /// substring version treated `https://localhost.evil.com` as local and left
    /// its key in plaintext in `config_json`.
    #[test]
    fn a_localhost_lookalike_is_not_treated_as_local() {
        for hostile in [
            "https://localhost.evil.com/v1",
            "https://evil.example/v1#localhost",
            "https://notlocalhost.example.com/v1",
            "https://user@localhost@evil.example/v1",
        ] {
            let mut cfg = HarnessConfig::default();
            cfg.custom_providers.push(provider("p", hostile, "sk-real"));
            assert!(cfg.has_secrets(), "{hostile} must hold a protectable credential");
            let blob = cfg.extract_secrets();
            assert_eq!(
                blob.provider_keys.get("p").map(String::as_str),
                Some("sk-real"),
                "{hostile} must not be treated as local"
            );
            assert!(
                cfg.custom_providers[0].api_key.is_empty(),
                "{hostile} left the key in the plain config"
            );
        }
    }

    #[test]
    fn a_genuinely_local_endpoint_keeps_its_placeholder_key() {
        for local in ["http://localhost:11434/v1", "http://127.0.0.1:8000/v1"] {
            let mut cfg = HarnessConfig::default();
            cfg.custom_providers.push(provider("ollama", local, "ollama"));
            let blob = cfg.extract_secrets();
            assert!(blob.provider_keys.is_empty(), "{local} is local");
            assert_eq!(
                cfg.custom_providers[0].api_key, "ollama",
                "the local placeholder has nothing to encrypt"
            );
        }
    }

    #[test]
    fn webhooks_are_split_out_and_restored() {
        let mut cfg = HarnessConfig::default();
        cfg.discord_webhook_url = "https://discord.com/api/webhooks/g".into();
        cfg.projects[0].defaults.discord_webhook_url =
            "https://discord.com/api/webhooks/p".into();
        assert!(cfg.has_secrets());

        let blob = cfg.extract_secrets();
        assert_eq!(blob.discord_webhook_url, "https://discord.com/api/webhooks/g");
        assert_eq!(
            blob.project_discord_webhooks.get("project").map(String::as_str),
            Some("https://discord.com/api/webhooks/p")
        );
        assert!(cfg.discord_webhook_url.is_empty());
        assert!(cfg.projects[0].defaults.discord_webhook_url.is_empty());
        assert!(!cfg.has_secrets(), "a webhook alone must count as a secret");

        cfg.apply_secrets(&blob);
        assert_eq!(cfg.discord_webhook_url, "https://discord.com/api/webhooks/g");
        assert_eq!(
            cfg.projects[0].defaults.discord_webhook_url,
            "https://discord.com/api/webhooks/p"
        );
    }

    #[test]
    fn project_webhooks_follow_the_project_id_not_its_position() {
        let mut cfg = HarnessConfig::default();
        cfg.projects[0].id = "a".into();
        cfg.projects[0].defaults.discord_webhook_url = "https://discord.com/api/webhooks/a".into();
        let mut second = cfg.projects[0].clone();
        second.id = "b".into();
        second.defaults.discord_webhook_url = "https://discord.com/api/webhooks/b".into();
        cfg.projects.push(second);

        let blob = cfg.extract_secrets();
        assert_eq!(blob.project_discord_webhooks.len(), 2);

        // Reorder before applying: the map is keyed by id, not index.
        cfg.projects.reverse();
        cfg.apply_secrets(&blob);
        assert_eq!(
            cfg.projects[0].defaults.discord_webhook_url,
            "https://discord.com/api/webhooks/b"
        );
        assert_eq!(
            cfg.projects[1].defaults.discord_webhook_url,
            "https://discord.com/api/webhooks/a"
        );
    }

    #[test]
    fn provider_keys_follow_the_provider_id_not_its_position() {
        let mut cfg = HarnessConfig::default();
        cfg.custom_providers.push(provider("a", "https://a.example/v1", "key-a"));
        cfg.custom_providers.push(provider("b", "https://b.example/v1", "key-b"));
        let blob = cfg.extract_secrets();
        cfg.custom_providers.reverse();
        cfg.apply_secrets(&blob);
        assert_eq!(cfg.custom_providers[0].api_key, "key-b");
        assert_eq!(cfg.custom_providers[1].api_key, "key-a");
    }

    /// A blob written before the webhook fields existed deserializes with empty
    /// defaults. Applying it must not erase the plaintext webhook the old code
    /// left in `config_json` - that value is the only copy.
    #[test]
    fn an_old_blob_keeps_a_legacy_plaintext_webhook() {
        let old: SecretsBlob = serde_json::from_str(r#"{"api_key":"stored-key"}"#).unwrap();
        assert!(old.discord_webhook_url.is_empty());
        assert!(old.project_discord_webhooks.is_empty());

        let mut cfg = HarnessConfig::default();
        cfg.discord_webhook_url = "https://discord.com/api/webhooks/legacy".into();
        cfg.projects[0].defaults.discord_webhook_url =
            "https://discord.com/api/webhooks/legacy-project".into();
        cfg.apply_secrets(&old);
        assert_eq!(cfg.api_key, "stored-key");
        assert_eq!(cfg.discord_webhook_url, "https://discord.com/api/webhooks/legacy");
        assert_eq!(
            cfg.projects[0].defaults.discord_webhook_url,
            "https://discord.com/api/webhooks/legacy-project"
        );
    }

    /// Webhook URLs are bearer credentials even though the key name contains
    /// none of `looks_secret_key`'s needles.
    #[test]
    fn mcp_webhook_env_is_extracted_like_a_credential() {
        let mut cfg = HarnessConfig::default();
        cfg.mcp_servers.push(mcp(
            "hooks",
            &[
                ("DISCORD_WEBHOOK_URL", "https://discord.com/api/webhooks/x"),
                ("SLACK_WEBHOOK", "https://hooks.slack.com/services/y"),
                ("GOOGLE_AI_MODEL", "gemini-2.5-flash"),
            ],
        ));
        assert!(cfg.has_secrets());
        let blob = cfg.extract_secrets();
        let stored = &blob.mcp_env["hooks"];
        assert_eq!(stored["DISCORD_WEBHOOK_URL"], "https://discord.com/api/webhooks/x");
        assert_eq!(stored["SLACK_WEBHOOK"], "https://hooks.slack.com/services/y");
        let hooks = |c: &HarnessConfig| c.mcp_servers.iter().find(|m| m.id == "hooks").unwrap().env.clone();
        assert_eq!(hooks(&cfg)["GOOGLE_AI_MODEL"], "gemini-2.5-flash");
        assert!(!hooks(&cfg).contains_key("DISCORD_WEBHOOK_URL"));

        cfg.apply_secrets(&blob);
        assert_eq!(
            hooks(&cfg)["DISCORD_WEBHOOK_URL"],
            "https://discord.com/api/webhooks/x"
        );
    }

    /// Empty means "nothing configured": extract stores nothing and apply
    /// leaves an empty field empty (there is no secret to resurrect).
    #[test]
    fn empty_webhooks_are_not_stored() {
        let mut cfg = HarnessConfig::default();
        let blob = cfg.extract_secrets();
        assert!(blob.discord_webhook_url.is_empty());
        assert!(blob.project_discord_webhooks.is_empty());
        cfg.apply_secrets(&blob);
        assert!(cfg.discord_webhook_url.is_empty());
        assert!(cfg.projects[0].defaults.discord_webhook_url.is_empty());
    }
}
