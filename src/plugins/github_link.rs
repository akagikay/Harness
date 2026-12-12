//! Links to the repository, a file, or a pull request on GitHub.
//!
//! The workspace is a git checkout far more often than not, and "where is that file
//! on GitHub?" used to be a manual trip through `git remote -v`, a branch name, and
//! a URL assembled by hand. One tool answers all three shapes (repo, file with
//! optional line range, PR) from the repository the active project actually lives in,
//! and an endpoint exposes the same to the UI so the file viewer can offer
//! "Copy GitHub link" / "Open on GitHub".

use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;

use super::contract::{
    OutputContract, ToolContract, ToolFailureMode, ToolFieldSpec, ToolPermission,
};
use super::ToolPlugin;

pub struct GithubLinkPlugin;

fn git(repo: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// `git@github.com:owner/repo.git`, `https://github.com/owner/repo.git`,
/// `ssh://git@github.com/owner/repo`, or a GitHub Enterprise host -> `https://host/owner/repo`.
fn parse_remote(remote: &str) -> Option<(String, String, String)> {
    let r = remote.trim();
    let (host, path) = if let Some(rest) = r.strip_prefix("git@") {
        // git@github.com:owner/repo.git
        let (host, path) = rest.split_once(':')?;
        (host.to_string(), path.to_string())
    } else if let Some(rest) = r.strip_prefix("ssh://") {
        // ssh://git@github.com/owner/repo.git - and the port, if the SSH daemon
        // listens somewhere other than 22, never carries over to the web URL.
        let after_at = rest.split_once('@').map(|(_, p)| p).unwrap_or(rest);
        let (host, path) = after_at.split_once('/')?;
        (
            host.split(':').next().unwrap_or(host).to_string(),
            path.to_string(),
        )
    } else if let Some(rest) = r.strip_prefix("https://").or_else(|| r.strip_prefix("http://")) {
        let (host, path) = rest.split_once('/')?;
        (
            host.split(':').next().unwrap_or(host).to_string(),
            path.to_string(),
        )
    } else {
        return None;
    };
    let path = path.trim_start_matches('/').trim_end_matches(".git").to_string();
    let mut parts = path.splitn(2, '/');
    let owner = parts.next()?.to_string();
    let repo = parts.next()?.to_string();
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some((host, owner, repo))
}

fn default_branch(repo: &Path) -> String {
    // `origin/HEAD` is the most accurate when the remote sets it; fall back to
    // `main`, then `master`, then the current branch.
    if let Some(head) = git(repo, &["symbolic-ref", "refs/remotes/origin/HEAD"]) {
        if let Some((_, branch)) = head.trim().rsplit_once('/') {
            return branch.to_string();
        }
    }
    for candidate in ["main", "master"] {
        if git(repo, &["rev-parse", "--verify", candidate]).is_some() {
            return candidate.to_string();
        }
    }
    git(repo, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_else(|| "main".to_string())
}

/// The repository root of `from`, or the nearest ancestor that is one.
fn repo_root(from: &Path) -> Option<std::path::PathBuf> {
    let out = git(from, &["rev-parse", "--show-toplevel"])?;
    Some(std::path::PathBuf::from(out))
}

/// Strip any `user:password@` / `user@` credentials from a remote URL before it
/// is echoed back in an error message. A remote like
/// `https://user:ghp_token@github.com/owner/repo.git` is ordinary git config,
/// and this tool's error bodies are served to the browser - so a read-only tool
/// must not repeat a token it was never asked about.
fn redact_remote(remote: &str) -> String {
    let Some(at) = remote.rfind('@') else {
        return remote.to_string();
    };
    let (before, after) = remote.split_at(at);
    let Some(scheme_end) = before.find("://").map(|i| i + 3) else {
        return remote.to_string();
    };
    let scheme = &before[..scheme_end].to_ascii_lowercase();
    let userinfo = &before[scheme_end..];
    // Over http(s) the userinfo is how a token reaches GitHub, so it always goes.
    if scheme.starts_with("http") {
        return format!("{}***{}", &before[..scheme_end], after);
    }
    // Over SSH the conventional user is literally `git` and carries no secret;
    // only a `user:password@` form does, and redacting a bare `git@` would make
    // the error message wrong (which is a bug of its own).
    if userinfo.contains(':') {
        return format!("{}***{}", &before[..scheme_end], after);
    }
    remote.to_string()
}

/// The repository the active project lives in: (root, host, owner, repo).
fn resolve_repo(sandbox: &Path) -> Result<(std::path::PathBuf, String, String, String), String> {
    let root = repo_root(sandbox).ok_or_else(|| {
        "No git repository found for this workspace. github_link works inside a git checkout."
            .to_string()
    })?;
    let remote = git(&root, &["remote", "get-url", "origin"])
        .or_else(|| git(&root, &["config", "--get", "remote.origin.url"]))
        .ok_or_else(|| {
            "This git repository has no 'origin' remote, so there is no URL to build."
                .to_string()
        })?;
    let (host, owner, repo) = parse_remote(&remote).ok_or_else(|| {
        format!(
            "The 'origin' remote '{}' is not a GitHub URL (git@github.com:owner/repo.git, \
             https://github.com/owner/repo.git, or a GitHub Enterprise host).",
            redact_remote(&remote)
        )
    })?;
    Ok((root, host, owner, repo))
}

#[async_trait::async_trait]
impl ToolPlugin for GithubLinkPlugin {
    fn name(&self) -> &str {
        "github_link"
    }

    fn description(&self) -> &str {
        "Build a GitHub URL for this workspace: the repository itself, a file with an \
         optional line range, a branch, or a pull request. Answers the question \
         'where is that on GitHub?' without assembling the URL by hand."
    }

    fn advertised_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "required": ["kind"],
            "properties": {
                "kind": {
                    "type": "string",
                    "enum": ["repo", "file", "branch", "pull_request"],
                    "description": "What to link."
                },
                "path": { "type": "string", "description": "For 'file': path inside the repo." },
                "line": { "type": "integer", "description": "For 'file': first line." },
                "end_line": { "type": "integer", "description": "For 'file': last line." },
                "number": { "type": "integer", "description": "For 'pull_request': PR number." },
                "branch": { "type": "string", "description": "For 'branch': branch name." }
            }
        }))
    }

    fn contract(&self) -> ToolContract {
        ToolContract {
            name: self.name().to_string(),
            description: self.description().to_string(),
            category: "dev".to_string(),
            permission_level: ToolPermission::ReadOnly,
            fields: vec![
                ToolFieldSpec::required_string(
                    "kind",
                    "What to link: 'repo', 'file', 'branch', or 'pull_request'.",
                    "Use exactly one of: repo, file, branch, pull_request.",
                )
                .with_enum_values(vec![
                    "repo".to_string(),
                    "file".to_string(),
                    "branch".to_string(),
                    "pull_request".to_string(),
                ]),
                ToolFieldSpec::optional_string(
                    "path",
                    "For kind='file': the path, absolute or relative to the repo root.",
                ),
                ToolFieldSpec::optional_int("line", "First line to highlight (kind='file')."),
                ToolFieldSpec::optional_int("end_line", "Last line to highlight (kind='file')."),
                ToolFieldSpec::optional_int("number", "The PR number (kind='pull_request')."),
                ToolFieldSpec::optional_string("branch", "The branch name (kind='branch')."),
            ],
            expected_output: OutputContract::new(
                "json",
                "The resolved URL and what it refers to.",
                "{\"url\":\"https://github.com/owner/repo/blob/main/src/main.rs#L10-L20\",\"kind\":\"file\",\"repo\":\"owner/repo\",\"branch\":\"main\"}",
            ),
            failure_modes: vec![
                ToolFailureMode::new(
                    "not_a_git_repo",
                    "The workspace is not inside a git checkout",
                    "No git repository found for this workspace.",
                    "Run this from a folder that is a git checkout, or use web_search to locate the repository.",
                ),
                ToolFailureMode::new(
                    "no_remote",
                    "The repository has no 'origin' remote",
                    "This git repository has no 'origin' remote, so there is no URL to build.",
                    "Add an origin remote, or open the repository in a browser by hand.",
                ),
            ],
            timeout_secs: 10,
            is_custom: false,
        }
    }

    async fn execute(&self, args: Value, sandbox: &Path) -> Result<String, String> {
        let kind = args
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if kind.is_empty() {
            return Err("Missing required parameter 'kind' (repo, file, branch, pull_request)."
                .to_string());
        }

        let (root, host, owner, repo) = resolve_repo(sandbox)?;
        let base = if host == "github.com" {
            "https://github.com".to_string()
        } else {
            // Any other host (GitHub Enterprise Server, or another git forge):
            // the URL is built on that host, and the host is reported back so
            // the caller can see it is not github.com.
            format!("https://{}", host)
        };
        let repo_path = format!("{}/{}", owner, repo);

        let (url, out_kind, extra) = match kind.as_str() {
            "repo" => (format!("{}/{}", base, repo_path), "repo", json!({})),
            "branch" => {
                let branch = args
                    .get("branch")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| default_branch(&root));
                (
                    format!("{}/{}/tree/{}", base, repo_path, branch),
                    "branch",
                    json!({ "branch": branch }),
                )
            }
            "file" => {
                let raw = args
                    .get("path")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        "kind='file' needs a 'path'. Kind='repo' needs nothing else."
                            .to_string()
                    })?;
                let p = Path::new(raw);
                // A `..` in a RELATIVE path is checked before the path is joined:
                // `sandbox.join("a/../../x")` still matches the sandbox lexically
                // while pointing somewhere else entirely, so without this the
                // tool happily emitted `.../blob/main/../../../etc/passwd`.
                // An absolute path is left alone here - it is resolved and then
                // containment-checked against the canonical root below.
                if !p.is_absolute() {
                    for comp in p.components() {
                        if matches!(comp, std::path::Component::ParentDir) {
                            return Err(format!(
                                "'{}' walks above the repository, so it has no GitHub URL.",
                                raw
                            ));
                        }
                    }
                }
                let absolute = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    sandbox.join(p)
                };
                // The path must be inside the repository, expressed relative to the
                // repo root. A path that only resolves through a symlink, or one
                // relative to the CWD rather than the repo root, is retried after
                // canonicalising.
                let rel: String = match absolute.strip_prefix(&root) {
                    Ok(r) => r.to_string_lossy().replace('\\', "/"),
                    Err(_) => match absolute.canonicalize() {
                        Ok(canon) => match canon.strip_prefix(&root) {
                            Ok(r) => r.to_string_lossy().replace('\\', "/"),
                            Err(_) => {
                                return Err(format!(
                                    "'{}' is outside the git repository at {}, so it has no GitHub URL.",
                                    raw,
                                    root.display()
                                ))
                            }
                        },
                        Err(_) => {
                            return Err(format!(
                                "'{}' is outside the git repository at {}, so it has no GitHub URL.",
                                raw,
                                root.display()
                            ))
                        }
                    },
                };
                let mut rel = rel;
                if rel.is_empty() {
                    return Err("A file path is required for kind='file'.".to_string());
                }
                let branch = default_branch(&root);
                let mut frag = String::new();
                let line = args.get("line").and_then(|v| v.as_i64());
                let end = args.get("end_line").and_then(|v| v.as_i64());
                match (line, end) {
                    (Some(l), Some(e)) if e > l => frag = format!("#L{}-L{}", l, e),
                    (Some(l), _) => frag = format!("#L{}", l),
                    _ => {}
                }
                rel = rel.trim_start_matches('/').to_string();
                (
                    format!("{}/{}/blob/{}/{}{}", base, repo_path, branch, rel, frag),
                    "file",
                    json!({ "branch": branch, "path": rel }),
                )
            }
            "pull_request" => {
                let n = args
                    .get("number")
                    .and_then(|v| v.as_i64())
                    .filter(|n| *n > 0)
                    .ok_or_else(|| {
                        "kind='pull_request' needs a positive 'number' (the PR number).".to_string()
                    })?;
                (
                    format!("{}/{}/pull/{}", base, repo_path, n),
                    "pull_request",
                    json!({ "number": n }),
                )
            }
            other => {
                return Err(format!(
                    "Unknown kind '{}'. Use repo, file, branch or pull_request.",
                    other
                ))
            }
        };

        serde_json::to_string_pretty(&json!({
            "url": url,
            "kind": out_kind,
            "repo": repo_path,
            "host": host,
            "extra": extra,
        }))
        .map_err(|e| format!("Failed to serialize the link: {}", e))
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_github_remote_shape() {
        for remote in [
            "https://github.com/owner/repo.git",
            "https://github.com/owner/repo",
            "http://github.com/owner/repo.git",
            "git@github.com:owner/repo.git",
            "git@github.com:owner/repo",
            "ssh://git@github.com/owner/repo.git",
            "ssh://git@github.com/owner/repo",
            "  https://github.com/owner/repo.git  ",
        ] {
            let (host, owner, repo) = parse_remote(remote)
                .unwrap_or_else(|| panic!("'{}' should parse", remote));
            assert_eq!(host, "github.com", "host from {}", remote);
            assert_eq!(owner, "owner", "owner from {}", remote);
            assert_eq!(repo, "repo", "repo from {}", remote);
        }
    }

    #[test]
    fn parses_github_enterprise_hosts() {
        // The Enterprise remote keeps its own host and drops the SSH port.
        let (host, owner, repo) = parse_remote("ssh://git@git.corp.example:2222/owner/repo.git")
            .expect("an enterprise remote must parse");
        assert_eq!(host, "git.corp.example");
        assert_eq!(owner, "owner");
        assert_eq!(repo, "repo");

        let (host, owner, repo) = parse_remote("https://git.corp.example/owner/repo.git")
            .expect("an enterprise https remote must parse");
        assert_eq!(host, "git.corp.example");
        assert_eq!(owner, "owner");
        assert_eq!(repo, "repo");
    }

    #[test]
    fn refuses_garbage_and_incomplete_remotes() {
        for bad in [
            "",
            "not a url",
            "https://github.com/owner",     // no repo segment
            "https://github.com//repo.git", // no owner segment
            "git@github.com:owner/",        // no repo segment
            "git@github.com:",              // nothing at all
            "/local/path/only.git",        // a local path remote, not a URL
        ] {
            assert!(parse_remote(bad).is_none(), "'{}' must be refused", bad);
        }
    }

    #[test]
    fn a_foreign_forge_yields_that_host_not_github() {
        // Not a refusal: the URL the model would hand a user has to be the one
        // that works, and the host is reported back so the answer can say so.
        let (host, owner, repo) = parse_remote("https://gitlab.com/owner/repo.git")
            .expect("a well-formed remote on another host still parses");
        assert_eq!(host, "gitlab.com");
        assert_eq!(owner, "owner");
        assert_eq!(repo, "repo");
    }

    #[test]
    fn credentials_are_never_echoed_in_a_failure() {
        // Ordinary shapes must survive untouched.
        assert_eq!(
            redact_remote("git@github.com:owner/repo.git"),
            "git@github.com:owner/repo.git"
        );
        assert_eq!(
            redact_remote("https://github.com/owner/repo.git"),
            "https://github.com/owner/repo.git"
        );
        assert_eq!(
            redact_remote("ssh://git@github.com/owner/repo.git"),
            "ssh://git@github.com/owner/repo.git"
        );
        // A token in the userinfo must not come back: this string ends up in an
        // error body served to the browser.
        assert_eq!(
            redact_remote("https://user:ghp_realtoken@github.com/owner/repo.git"),
            "https://***@github.com/owner/repo.git"
        );
        assert_eq!(
            redact_remote("https://ghp_token@github.com/owner/repo.git"),
            "https://***@github.com/owner/repo.git"
        );
    }
}