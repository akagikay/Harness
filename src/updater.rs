//! GitHub-based auto-update.
//!
//! Flow:
//! 1. [`check`] asks the GitHub Releases API for the latest release and compares
//!    its tag with the running `CARGO_PKG_VERSION`.
//! 2. [`download`] / [`download_with_progress`] fetch the platform binary asset
//!    into a temp file and verify its digest against `SHA256SUMS` (streamed so
//!    the UI can show progress). A release that does not publish checksums is
//!    refused: the downloaded file is executed on the next step, so an unsigned
//!    payload is never installed.
//! 3. [`apply_and_restart`] swaps the running executable and relaunches it with
//!    the *same* command-line arguments, so a port/db override survives updates.
//!
//! Updates can be fully automatic: see [`super::auto_update`] and the
//! `auto_update_apply` config flag.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

/// Default repository that publishes harness releases.
pub const DEFAULT_REPO: &str = "akagikay/Harness";
const USER_AGENT: &str = "harness-updater";

/// Why an update step failed, and what the caller should do about it.
///
/// The helpers used to answer with a bare `String`, so the auto-update loop
/// could only guess and retried EVERY failure on the ten-minute timer: a
/// checksum mismatch, or a release that publishes no `SHA256SUMS`, was fetched
/// again and again while the real reason scrolled past in the log. The category
/// is part of the answer, not a prefix in the message:
///
/// * [`Transient`](UpdateError::Transient) - the request may succeed if sent
///   again: timeout, connection reset, GitHub 5xx/429.
/// * [`Permanent`](UpdateError::Permanent) - the same request can never
///   succeed: invalid pin, no matching asset, missing checksums, digest
///   mismatch. Retrying only repeats the reason.
/// * [`Touched`](UpdateError::Touched) - the executable may already have been
///   swapped, so a retry could install twice; callers keep their install
///   marker instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    Transient(String),
    Permanent(String),
    Touched(String),
}

impl UpdateError {
    /// The human-readable reason, without the category.
    pub fn message(&self) -> &str {
        match self {
            UpdateError::Transient(m) | UpdateError::Permanent(m) | UpdateError::Touched(m) => m,
        }
    }

    /// True when sending the same request again may succeed.
    pub fn is_transient(&self) -> bool {
        matches!(self, UpdateError::Transient(_))
    }

    /// Prefix the reason with what was being attempted, keeping the category.
    fn context(self, prefix: &str) -> Self {
        let wrap = |m: String| format!("{prefix}: {m}");
        match self {
            UpdateError::Transient(m) => UpdateError::Transient(wrap(m)),
            UpdateError::Permanent(m) => UpdateError::Permanent(wrap(m)),
            UpdateError::Touched(m) => UpdateError::Touched(wrap(m)),
        }
    }
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for UpdateError {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub available: bool,
    pub html_url: String,
    pub notes: String,
    pub published_at: String,
    /// Asset matching the running executable, when the release has one.
    pub asset: Option<ReleaseAsset>,
    /// `SHA256SUMS` asset, when published.
    pub checksums: Option<ReleaseAsset>,
    /// True when the target came from an explicit version pin rather than
    /// `releases/latest`. A pin may point at an *older* release (rollback).
    #[serde(default)]
    pub pinned: bool,
}

/// Progress of an in-flight update, mirrored for the UI (and logs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdatePhase {
    /// Nothing has happened yet.
    Idle,
    /// Asking GitHub whether a newer release exists.
    Checking,
    /// A newer release was found but not downloaded yet.
    Available,
    /// Streaming the new binary.
    Downloading,
    /// Comparing the downloaded digest with `SHA256SUMS`.
    Verifying,
    /// Downloaded and verified; waiting for running work to settle.
    WaitingForIdle,
    /// Swapping the executable on disk.
    Installing,
    /// The new binary has been launched; this process is on the way out.
    Restarting,
    /// Already running the newest release.
    UpToDate,
    /// The pipeline stopped with an error.
    Failed,
}

impl Default for UpdatePhase {
    fn default() -> Self {
        UpdatePhase::Idle
    }
}

/// Live, cloneable snapshot of the update pipeline (safe to expose to the UI).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateStatus {
    pub phase: UpdatePhase,
    pub current_version: String,
    pub target_version: String,
    #[serde(default)]
    pub downloaded_bytes: u64,
    #[serde(default)]
    pub total_bytes: u64,
    /// 0-100 when the total size is known.
    #[serde(default)]
    pub percent: Option<u8>,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub notes: String,
    /// True when the failure is temporary (network hiccup, GitHub 5xx) and the
    /// pipeline retries on its own. Lets the UI soften the wording.
    #[serde(default)]
    pub transient: bool,
    /// Wall-clock (unix seconds) of the last change.
    #[serde(default)]
    pub updated_at: u64,
}

impl UpdateStatus {
    pub fn touch(&mut self) {
        self.updated_at = chrono::Utc::now().timestamp().max(0) as u64;
    }

    pub fn progress_phase(&mut self, phase: UpdatePhase, message: impl Into<String>) {
        self.phase = phase;
        self.message = message.into();
        self.error = None;
        self.transient = false;
        self.touch();
    }

    pub fn fail(&mut self, error: impl Into<String>) {
        self.phase = UpdatePhase::Failed;
        self.error = Some(error.into());
        self.message = self.error.clone().unwrap_or_default();
        self.transient = false;
        self.touch();
    }

    /// A failure the pipeline retries by itself (GitHub 5xx, rate limit,
    /// DNS/timeout). Rendered gently so a blip does not look like a crash.
    pub fn fail_transient(&mut self, error: impl Into<String>) {
        self.fail(error);
        self.transient = true;
    }
}

/// The file name of the running executable (`harness.exe` on Windows).
pub fn current_exe_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| {
            if cfg!(windows) {
                "harness.exe".to_string()
            } else {
                "harness".to_string()
            }
        })
}

/// True when `candidate` is STRICTLY OLDER than `current`, i.e. installing it
/// would be a downgrade.
///
/// `available` is deliberately true for any pinned release that differs from the
/// running build, so `POST /api/update/apply` needs this to refuse the
/// older-than-running direction (round-11 updater P1-1: two unauthenticated
/// requests replaced the executable and relaunched the process twice, moving
/// 1.1.4 -> 1.1.5 and back, reinstating whatever the older release was missing).
pub fn is_downgrade(candidate: &str, current: &str) -> bool {
    if normalize_version(candidate) == normalize_version(current) {
        return false;
    }
    !is_newer(candidate, current)
}

/// Compare dotted versions; `true` when `candidate` is newer than `current`.
///
/// Pre-release suffixes follow semver ordering rather than being ignored: a
/// release is newer than its own pre-release (`1.2.3` > `1.2.3-beta`), which is
/// what lets a build that shipped as a beta ever update to the final one.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    /// Numeric core plus the pre-release identifiers, in semver order.
    fn parts(v: &str) -> (Vec<u64>, Vec<String>) {
        let v = v.trim().trim_start_matches('v').trim_start_matches('V');
        let (core, pre) = match v.split_once('-') {
            Some((a, b)) => (a, b),
            None => (v, ""),
        };
        // Build metadata is ignored, as semver says.
        let core = core.split('+').next().unwrap_or(core);
        let numeric = core
            .split('.')
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect();
        let pre = pre
            .split('+')
            .next()
            .unwrap_or("")
            .split('.')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect();
        (numeric, pre)
    }
    let (a_num, a_pre) = parts(candidate);
    let (b_num, b_pre) = parts(current);
    let len = a_num.len().max(b_num.len());
    for i in 0..len {
        let x = *a_num.get(i).unwrap_or(&0);
        let y = *b_num.get(i).unwrap_or(&0);
        if x != y {
            return x > y;
        }
    }
    match (a_pre.is_empty(), b_pre.is_empty()) {
        (true, true) => false,
        // No pre-release is newer than any pre-release of the same core.
        (true, false) => true,
        (false, true) => false,
        (false, false) => {
            for (x, y) in a_pre.iter().zip(b_pre.iter()) {
                match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(x), Ok(y)) if x != y => return x > y,
                    (Ok(_), Ok(_)) => {}
                    // Numeric identifiers sort before alphanumeric ones.
                    (Ok(_), Err(_)) => return false,
                    (Err(_), Ok(_)) => return true,
                    (Err(_), Err(_)) if x != y => return x.as_str() > y.as_str(),
                    _ => {}
                }
            }
            // A longer identifier list wins when it is a prefix of the other.
            a_pre.len() > b_pre.len()
        }
    }
}

fn client() -> Result<reqwest::Client, UpdateError> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| UpdateError::Permanent(format!("Failed to build the HTTP client: {e}")))
}

/// How many times a transient failure is retried before giving up.
const MAX_ATTEMPTS: u32 = 4;
/// Retro of transient failures (doubles each attempt).
const FIRST_RETRY_DELAY: Duration = Duration::from_millis(900);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(20);

/// Statuses that are worth retrying: GitHub returns 502/503/504 and 429 under
/// load, and a single one must not abort an otherwise valid update.
fn is_retryable_status(code: u16) -> bool {
    matches!(code, 408 | 425 | 429 | 500 | 502 | 503 | 504 | 511)
}

fn retryable_error(e: &reqwest::Error) -> bool {
    e.is_timeout() || e.is_connect()
}

/// Classify an HTTP status: GitHub overload (5xx, 429) heals on its own, any
/// other status is this request's final answer.
fn status_error(context: &str, status: reqwest::StatusCode) -> UpdateError {
    let message = format!("{context}: GitHub returned {}", status_phrase(status));
    if is_retryable_status(status.as_u16()) {
        UpdateError::Transient(message)
    } else {
        UpdateError::Permanent(message)
    }
}

/// Describe a response status the way a human wants to read it.
fn status_phrase(status: reqwest::StatusCode) -> String {
    if status == reqwest::StatusCode::FORBIDDEN {
        return "403 Forbidden (GitHub rate limit or blocked)".to_string();
    }
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return "429 Too Many Requests (GitHub rate limit)".to_string();
    }
    match status.canonical_reason() {
        Some(reason) => format!("{} {reason}", status.as_u16()),
        None => format!("{} (unexpected status)", status.as_u16()),
    }
}

/// GET with exponential backoff for transient network/server failures.
///
/// Returns the final response even when it is an error status, so callers can
/// decide what it means; only gives up after [`MAX_ATTEMPTS`] tries.
pub async fn get_with_retry(
    url: &str,
    accept: Option<&str>,
) -> Result<reqwest::Response, UpdateError> {
    // One client for every attempt: it pools the connection and the retries are
    // the same host anyway.
    let client = client()?;
    let mut attempt = 0;
    let mut delay = FIRST_RETRY_DELAY;
    loop {
        attempt += 1;
        let mut req = client.get(url);
        if let Some(a) = accept {
            req = req.header("Accept", a);
        }
        let sent = req.send().await;
        let resp = match sent {
            Ok(resp) => resp,
            Err(e) if retryable_error(&e) && attempt < MAX_ATTEMPTS => {
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(MAX_RETRY_DELAY);
                continue;
            }
            // A transport error is the one failure that is worth the short
            // retry: DNS, a reset connection or a timeout heals on its own.
            Err(e) => return Err(UpdateError::Transient(format!("Request to GitHub failed: {e}"))),
        };
        let status = resp.status();
        if is_retryable_status(status.as_u16()) && attempt < MAX_ATTEMPTS {
            let after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok())
                .map(|s| Duration::from_secs(s.min(60)));
            tokio::time::sleep(after.unwrap_or(delay)).await;
            delay = (delay * 2).min(MAX_RETRY_DELAY);
            continue;
        }
        return Ok(resp);
    }
}

/// Normalize a version/tag for comparison and URL use: strips whitespace and a
/// leading `v`/`V`. Returns `""` for an empty pin.
pub fn normalize_version(v: &str) -> String {
    v.trim()
        .trim_start_matches('v')
        .trim_start_matches('V')
        .to_string()
}

/// True when `version` is a well-formed dotted version (plus optional
/// `-prerelease` / `+build` metadata).
///
/// The pin is interpolated straight into a GitHub API path
/// (`/releases/tags/v{pin}`), so an unvalidated value can re-shape the request -
/// `/`, `?`, `#`, `..` and `%2f` are all meaningful to a URL parser. Newlines and
/// control characters are rejected upstream, so this is an input-validation and
/// API-abuse gap rather than a host pivot, but a pin is also *authoritative*:
/// accepting arbitrary text there widens the surface for nothing.
pub fn is_valid_version_pin(v: &str) -> bool {
    let core = v
        .trim()
        .trim_start_matches('v')
        .trim_start_matches('V');
    if core.is_empty() {
        return false;
    }
    // Build metadata is interpolated into the URL too, so validate it instead
    // of discarding it: `1.2.3+anything` used to be accepted whole.
    let (core, build) = match core.split_once('+') {
        Some((a, b)) => (a, Some(b)),
        None => (core, None),
    };
    let (numeric, pre) = match core.split_once('-') {
        Some((a, b)) => (a, Some(b)),
        None => (core, None),
    };
    let valid_meta = |m: &str| {
        !m.is_empty()
            && m.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    };
    if !build.map(valid_meta).unwrap_or(true) || !pre.map(valid_meta).unwrap_or(true) {
        return false;
    }
    !numeric.is_empty()
        && numeric
            .split('.')
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// Query the latest GitHub release and compare it with the running version.
pub async fn check(repo: &str, current_version: &str) -> Result<UpdateInfo, UpdateError> {
    check_for_exe(repo, current_version, &current_exe_name()).await
}

/// Like [`check`] but honors an explicit version pin. An empty pin behaves
/// exactly like [`check`]; a non-empty pin targets that exact release, even if
/// it is older than the running build (a supported rollback/downgrade).
pub async fn check_pinned(
    repo: &str,
    current_version: &str,
    pin: &str,
) -> Result<UpdateInfo, UpdateError> {
    check_for_exe_pinned(repo, current_version, &current_exe_name(), pin).await
}

/// Like [`check`] but targets an explicit asset file name. Falls back to
/// `harness.exe` when the running binary was renamed (e.g. a test harness).
pub async fn check_for_exe(
    repo: &str,
    current_version: &str,
    exe_name: &str,
) -> Result<UpdateInfo, UpdateError> {
    check_for_exe_pinned(repo, current_version, exe_name, "").await
}

/// The full check implementation, optionally pinned to one release tag.
pub async fn check_for_exe_pinned(
    repo: &str,
    current_version: &str,
    exe_name: &str,
    pin: &str,
) -> Result<UpdateInfo, UpdateError> {
    let repo = if repo.trim().is_empty() { DEFAULT_REPO } else { repo.trim() };
    let raw_pin = pin.trim().to_string();
    // Fail closed on a malformed pin rather than interpolating it into a URL:
    // `/`, `?`, `#`, `..` and `%2f` would let a caller re-shape the request path.
    if !raw_pin.is_empty() && !is_valid_version_pin(&raw_pin) {
        // Permanent: the pin text decides the URL, so the same pin can never
        // resolve no matter how often it is retried - the operator must fix it.
        return Err(UpdateError::Permanent(format!(
            "Invalid update pin '{raw_pin}': expected a dotted version such as 1.2.3 (optionally v-prefixed)."
        )));
    }
    let pin = normalize_version(&raw_pin);
    let pinned = !pin.is_empty();
    // Tags in the wild are split between `1.2.3` and `v1.2.3`; try the
    // canonical `v` form first, then the bare one.
    let mut tag_candidates: Vec<String> = if pinned {
        vec![format!("v{pin}"), pin.clone()]
    } else {
        vec!["latest".to_string()]
    };
    let mut body: Option<serde_json::Value> = None;
    let mut last_status = None;
    for tag in tag_candidates.drain(..) {
        let endpoint = if pinned {
            format!("https://api.github.com/repos/{repo}/releases/tags/{tag}")
        } else {
            format!("https://api.github.com/repos/{repo}/releases/{tag}")
        };
        let resp = get_with_retry(&endpoint, Some("application/vnd.github+json"))
            .await
            .map_err(|e| e.context("Update check failed"))?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            last_status = Some(status);
            continue;
        }
        if !status.is_success() {
            return Err(status_error("Update check failed", status));
        }
        body = Some(resp.json().await.map_err(|e| {
            // A body that is not the API's JSON is usually a proxy/captcha page
            // or a dropped transfer, not a statement about this release.
            UpdateError::Transient(format!("Invalid GitHub response: {e}"))
        })?);
        break;
    }
    let body = match body {
        Some(b) => b,
        // Permanent: the tag does not exist (or the repo has no releases), so
        // the same URL will answer the same way forever.
        None if pinned => {
            return Err(UpdateError::Permanent(format!(
                "Pinned release v{pin} was not found in {repo} (HTTP {}).",
                last_status.map(|s| s.as_u16()).unwrap_or(404)
            )));
        }
        None => {
            return Err(UpdateError::Permanent(format!(
                "No published releases found for {repo}"
            )))
        }
    };

    Ok(info_from_release(&body, current_version, exe_name, pinned))
}

/// Build the public [`UpdateInfo`] from a GitHub release body.
///
/// Pure so asset/checksum selection and the version comparison can be tested
/// without the network.
fn info_from_release(
    body: &serde_json::Value,
    current_version: &str,
    exe_name: &str,
    pinned: bool,
) -> UpdateInfo {
    let tag = body
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    // Same normalization as every other comparison, so `V1.2.3` is `1.2.3`.
    let latest = normalize_version(tag);
    let wanted = exe_name.to_ascii_lowercase();
    // Prefer the exact running binary; otherwise fall back to the unified one.
    let fallback = "harness.exe";

    let mut asset = None;
    let mut fallback_asset = None;
    let mut checksums = None;
    if let Some(items) = body.get("assets").and_then(|v| v.as_array()) {
        for item in items {
            let name = item.get("name").and_then(|v| v.as_str()).unwrap_or_default();
            let url = item
                .get("browser_download_url")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let size = item.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            if url.is_empty() {
                continue;
            }
            let lowered = name.to_ascii_lowercase();
            if lowered == wanted {
                asset = Some(ReleaseAsset {
                    name: name.to_string(),
                    url: url.to_string(),
                    size,
                });
            } else if lowered == fallback {
                fallback_asset = Some(ReleaseAsset {
                    name: name.to_string(),
                    url: url.to_string(),
                    size,
                });
            } else if lowered == "sha256sums" || lowered == "sha256sums.txt" {
                checksums = Some(ReleaseAsset {
                    name: name.to_string(),
                    url: url.to_string(),
                    size,
                });
            }
        }
    }

    UpdateInfo {
        current_version: current_version.to_string(),
        available: if latest.is_empty() {
            false
        } else if pinned {
            // A pin is authoritative: install that release even when it is
            // older than the running build.
            latest != normalize_version(current_version)
        } else {
            is_newer(&latest, current_version)
        },
        latest_version: latest,
        pinned,
        html_url: body
            .get("html_url")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        notes: body
            .get("body")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .chars()
            .take(4000)
            .collect(),
        published_at: body
            .get("published_at")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        asset: asset.or(fallback_asset),
        checksums,
    }
}

/// Expected digest for `asset_name` from a `SHA256SUMS` file.
///
/// Deliberately liberal about format, because a mismatched release file must
/// never block an update: accepts `sha256sum` order (`<hex>  <name>`), binary
/// mode (`<hex> *<name>`), reversed order (`<name> <hex>`), and CRLF endings.
fn digest_for(sums: &str, asset_name: &str) -> Option<String> {
    fn is_hex(s: &str) -> bool {
        let s = s.trim_start_matches('*');
        s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
    }
    for line in sums.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        // A junk line (one token, or a comment without `#`) must be skipped,
        // not abort the whole file: the real digest may be further down.
        let (Some(first), Some(second)) = (parts.next(), parts.next()) else {
            continue;
        };
        // Determine which token is the digest and which is the file name.
        let (hex, name) = if is_hex(first) {
            (first, second)
        } else if is_hex(second) {
            (second, first)
        } else {
            continue;
        };
        let name = name.trim_start_matches('*');
        if name.eq_ignore_ascii_case(asset_name) {
            return Some(hex.to_ascii_lowercase());
        }
    }
    None
}

/// Download the release binary to `dest_dir`, verifying its checksum against the
/// release's `SHA256SUMS`. A release without checksums is refused (fail closed).
/// Returns the written path.
pub async fn download(info: &UpdateInfo, dest_dir: &Path) -> Result<PathBuf, UpdateError> {
    download_with_progress(info, dest_dir, |_, _| {}).await
}

/// Removes a staged `.part` file when dropped, unless it was renamed into place.
///
/// Every early return in the download pipeline used to leak the partial file
/// (stream error, write error, missing checksums, digest mismatch, rename
/// failure), so a few failed updates filled the temp directory with truncated
/// binaries.
struct PartFileGuard {
    path: PathBuf,
    armed: bool,
}

impl PartFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    /// The file is where it belongs; leave it alone.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PartFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Like [`download`], but streams the payload so `on_progress(done, total)`
/// can drive a progress bar. The digest is computed incrementally and verified
/// against `SHA256SUMS` before the file is swapped into place.
pub async fn download_with_progress<F>(
    info: &UpdateInfo,
    dest_dir: &Path,
    mut on_progress: F,
) -> Result<PathBuf, UpdateError>
where
    F: FnMut(u64, Option<u64>),
{
    // Permanent: the release simply does not carry a binary for this platform,
    // and no number of retries adds one.
    let asset = info.asset.as_ref().ok_or_else(|| {
        UpdateError::Permanent(format!(
            "Release {} has no asset named {}",
            info.latest_version,
            current_exe_name()
        ))
    })?;
    std::fs::create_dir_all(dest_dir)
        .map_err(|e| UpdateError::Permanent(format!("Failed to prepare the update directory: {e}")))?;

    let resp = get_with_retry(&asset.url, None)
        .await
        .map_err(|e| e.context("Download failed"))?;
    let status = resp.status();
    let resp = resp
        .error_for_status()
        .map_err(|_| status_error("Download failed", status))?;

    let total = if asset.size > 0 {
        Some(asset.size)
    } else {
        resp.content_length()
    };

    let dest = dest_dir.join(&asset.name);
    let part = dest_dir.join(format!("{}.part", asset.name));
    // Declared before `file` so the handle drops first on an early return.
    let mut part_guard = PartFileGuard::new(part.clone());
    // Local-disk failures are permanent: the operator has to free space or fix
    // permissions, and retrying the same write only repeats the error.
    let mut file = tokio::fs::File::create(&part)
        .await
        .map_err(|e| UpdateError::Permanent(format!("Failed to create update file: {e}")))?;
    let mut hasher = Sha256::new();
    let mut done: u64 = 0;
    let mut stream = resp.bytes_stream();
    on_progress(0, total);
    while let Some(chunk) = stream.next().await {
        // A dropped connection mid-stream is transient; the next attempt
        // re-reads the payload from the start.
        let chunk = chunk.map_err(|e| UpdateError::Transient(format!("Download failed: {e}")))?;
        file.write_all(&chunk)
            .await
            .map_err(|e| UpdateError::Permanent(format!("Failed to write update: {e}")))?;
        hasher.update(&chunk);
        done += chunk.len() as u64;
        on_progress(done, total);
    }
    file.flush()
        .await
        .map_err(|e| UpdateError::Permanent(format!("Failed to flush update: {e}")))?;
    // Nothing reads the handle after this; close it before the rename.
    drop(file);

    // Guard against a truncated or swapped payload. `total` is the published
    // asset size, or Content-Length when the API reported 0.
    if let Some(expected) = total {
        if expected > 0 && done != expected {
            // Usually a body cut short by the network, so retrying is fair;
            // the checksum below still refuses anything that arrives wrong.
            return Err(UpdateError::Transient(format!(
                "Downloaded size {done} does not match expected size {expected}"
            )));
        }
    }

    // Fail closed: a release with no `SHA256SUMS` (or an asset URL that redirects
    // somewhere the checksums never mention) is an unsigned binary. There is no
    // signature anywhere else in the chain, and the next step here executes the
    // file, so it is never installed.
    //
    // No explicit cleanup below: `part_guard` deletes the partial file on every
    // `return Err` and is disarmed only once it has been renamed into place.
    // Permanent: an unsigned release stays unsigned until a human re-publishes
    // it, and the next step would execute this file.
    let Some(sums_asset) = &info.checksums else {
        return Err(UpdateError::Permanent(format!(
            "Release {} publishes no SHA256SUMS; refusing to install an unverified {}",
            info.latest_version, asset.name
        )));
    };
    let sums = get_with_retry(&sums_asset.url, None)
        .await
        .map_err(|e| e.context("Checksum download failed"))?
        .text()
        .await
        .map_err(|e| {
            UpdateError::Transient(format!("Checksum download failed: {e}"))
        })?;
    match digest_for(&sums, &asset.name) {
        Some(expected) => {
            let actual = hex::encode(hasher.finalize());
            if actual != expected {
                // Permanent: the bytes on offer do not match what was
                // published, so downloading them again cannot help.
                return Err(UpdateError::Permanent(format!(
                    "Checksum mismatch for {}: expected {expected}, got {actual}",
                    asset.name
                )));
            }
        }
        None => {
            return Err(UpdateError::Permanent(format!(
                "{} missing from SHA256SUMS",
                asset.name
            )))
        }
    }

    // Only now is the payload trusted; publish it under its final name.
    tokio::fs::rename(&part, &dest)
        .await
        .map_err(|e| UpdateError::Permanent(format!("Failed to stage update: {e}")))?;
    part_guard.disarm();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755));
    }
    Ok(dest)
}

/// The arguments this process was started with, minus the executable path.
///
/// Restarting without them would silently drop `--port`, `--db`, `--sandbox`,
/// `--mode`, ... and the updated process would come up somewhere else.
pub fn relaunch_args() -> Vec<String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    filter_relaunch_args(&args)
}

/// Drop the one-shot update flags (and the pin's value) from a relaunch.
///
/// `--update-pin` is a flag/value pair, so filtering the flag alone would leave
/// its version behind as a stray argument - and a surviving pin would keep the
/// relaunched process pinned to the version it just installed, ignoring every
/// later release forever.
fn filter_relaunch_args(args: &[String]) -> Vec<String> {
    let mut kept = Vec::with_capacity(args.len());
    let mut skip_value = false;
    for arg in args {
        if skip_value {
            skip_value = false;
            continue;
        }
        match arg.as_str() {
            "--update" | "--check-update" => {}
            "--update-pin" => skip_value = true,
            _ => kept.push(arg.clone()),
        }
    }
    kept
}

/// The Windows process-creation flag that stops a console window appearing.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Whether THIS process has a console of its own to hand to a child.
///
/// `GetConsoleWindow()` answers null for a process started without one - a GUI
/// launch, a service, a detached run. Non-null means the operator is reading this
/// process's output right now, and a relaunch that hides the window takes that
/// away from them mid-update.
#[cfg(windows)]
fn parent_has_console() -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetConsoleWindow() -> *mut std::ffi::c_void;
    }
    let hwnd = unsafe { GetConsoleWindow() };
    !hwnd.is_null()
}

/// The creation flags a relaunch should use, if any.
///
/// The PURE form of the decision, so the rule can be tested without a console
/// and without spawning anything. `None` means "set no flag at all", which is how
/// a child inherits the console its parent is already writing to.
///
/// The rule, and why it is a rule rather than a constant:
///
///   has console  ->  None. The relaunch shares the operator's cmd window. That
///                    is the whole point of launching from cmd: the output is
///                    where the operator is looking. cmd.exe owns the window, so
///                    it stays alive after this process exits and the child keeps
///                    writing to it.
///   no console   ->  CREATE_NO_WINDOW. There is nothing to inherit, and
///                    inventing a console for a GUI launch is the flash of an
///                    empty black box that the previous behaviour was avoiding.
///
/// What this replaces: an unconditional `creation_flags(CREATE_NO_WINDOW)`. It
/// hid the cmd window on EVERY update, so an operator who launched the harness
/// from a terminal watched the version bump happen, the process exit, and then
/// saw nothing - no restart log, no port line, no evidence the new binary had
/// started at all. The only way to tell an update had worked was to open the UI.
#[cfg(windows)]
fn console_flags(has_console: bool) -> Option<u32> {
    if has_console {
        None
    } else {
        Some(CREATE_NO_WINDOW)
    }
}

/// Spawn a fresh copy of `exe` (defaults to the current binary) with the given
/// arguments, detached from this process. Returns the child's PID.
pub fn spawn_detached(exe: Option<&Path>, args: &[String]) -> Result<u32, String> {
    let exe = match exe {
        Some(p) => p.to_path_buf(),
        None => std::env::current_exe().map_err(|e| format!("Cannot locate current exe: {e}"))?,
    };
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // The console a relaunch gets is decided by the console THIS process has,
        // never by a blanket flag. With a console, no flag is set and the child
        // inherits it; without one, CREATE_NO_WINDOW still stops the empty flash.
        if let Some(flags) = console_flags(parent_has_console()) {
            cmd.creation_flags(flags);
        }
    }
    let child = cmd
        .spawn()
        .map_err(|e| format!("Failed to launch {}: {e}", exe.display()))?;
    Ok(child.id())
}

/// Remove stale `*.old-*` backups next to `current` (best effort, keeps at most
/// the newest one).
fn prune_old_backups(current: &Path) {
    let Some(dir) = current.parent() else { return };
    let stem = current.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let prefix = format!("{stem}.old-");
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut olds: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().starts_with(&prefix))
                .unwrap_or(false)
        })
        .collect();
    if olds.len() <= 1 {
        return;
    }
    olds.sort();
    let keep = olds.pop();
    for old in olds {
        let _ = std::fs::remove_file(old);
    }
    drop(keep);
}

/// Replace the running executable with `new_exe` and relaunch.
///
/// On Windows a running executable cannot be overwritten but *can* be renamed,
/// so the current binary is moved aside first. The caller should exit right
/// after this returns `Ok`.
pub fn apply_and_restart(new_exe: &Path) -> Result<PathBuf, UpdateError> {
    let args = relaunch_args();
    apply_and_restart_with_args(new_exe, &args)
}

pub fn apply_and_restart_with_args(
    new_exe: &Path,
    args: &[String],
) -> Result<PathBuf, UpdateError> {
    let current = std::env::current_exe()
        .map_err(|e| UpdateError::Permanent(format!("Cannot locate current exe: {e}")))?;
    if !new_exe.is_file() {
        return Err(UpdateError::Permanent(format!(
            "Update file not found: {}",
            new_exe.display()
        )));
    }

    let stamp = chrono::Utc::now().format("%Y%m%d%H%M%S").to_string();
    let backup = install_binary(&current, new_exe, &stamp)?;

    // Relaunch the updated binary with the *same* arguments (port, db, sandbox).
    if let Err(e) = spawn_detached(Some(&current), args) {
        // The new binary is on disk but nothing is running it. Put the old one
        // back at the install path: otherwise this process keeps running from a
        // renamed `.old-*` file and the next attempt would install over THAT,
        // leaving the real launch path in a half-updated state.
        //
        // Touched either way: the executable WAS swapped, and even a successful
        // restore must not be retried blindly by the next pass.
        return Err(match restore_binary(&current, &backup) {
            Ok(()) => UpdateError::Touched(format!(
                "Update installed but restart failed: {e}; the previous executable was restored"
            )),
            Err(restore) => UpdateError::Touched(format!(
                "Update installed but restart failed: {e}; {restore}"
            )),
        });
    }
    prune_old_backups(&current);

    Ok(backup)
}

/// The timestamped backup path beside `current`.
fn backup_path(current: &Path, stamp: &str) -> PathBuf {
    let stem = current
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "harness.exe".to_string());
    current
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!("{stem}.old-{stamp}"))
}

/// Move `current` aside and copy `new_exe` over it; returns the backup path.
///
/// A failed copy puts the old binary back, because a user must never be left
/// without one at the install path.
fn install_binary(current: &Path, new_exe: &Path, stamp: &str) -> Result<PathBuf, UpdateError> {
    let backup = backup_path(current, stamp);
    // Allowed on Windows even while the file is executing.
    std::fs::rename(current, &backup).map_err(|e| {
        // Nothing has been swapped yet, so a retry is safe - and a sharing
        // violation from a scanner usually clears on its own.
        UpdateError::Transient(format!("Failed to move current executable aside: {e}"))
    })?;
    if let Err(e) = std::fs::copy(new_exe, current) {
        return Err(match std::fs::rename(&backup, current) {
            // The old binary is back in place: a retry cannot make this worse.
            Ok(()) => UpdateError::Permanent(format!("Failed to install update: {e}")),
            // The install path is now in an unknown state - keep the marker.
            Err(rollback) => UpdateError::Touched(format!(
                "Failed to install update: {e}; also failed to restore the previous executable: {rollback}"
            )),
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(current, std::fs::Permissions::from_mode(0o755));
    }
    Ok(backup)
}

/// Undo [`install_binary`] when the relaunch fails: drop the new copy and put
/// the previous executable back at the install path.
fn restore_binary(current: &Path, backup: &Path) -> Result<(), String> {
    if let Err(e) = std::fs::remove_file(current) {
        if current.exists() {
            return Err(format!("failed to remove the new executable: {e}"));
        }
    }
    std::fs::rename(backup, current)
        .map_err(|e| format!("failed to restore the previous executable: {e}"))
}

/// Bind the UI listener, retrying for a while. The old process may still be
/// shutting down (or the freshly relaunched one may start before its parent
/// released the port), which used to make an update look like a crash.
pub async fn bind_with_retry(addr: std::net::SocketAddr, timeout: Duration) -> std::io::Result<tokio::net::TcpListener> {
    let deadline = std::time::Instant::now() + timeout;
    let mut attempt = 0;
    loop {
        match tokio::net::TcpListener::bind(addr).await {
            Ok(l) => return Ok(l),
            Err(e) => {
                if std::time::Instant::now() >= deadline || !is_addr_in_use(&e) {
                    return Err(e);
                }
                attempt += 1;
                if attempt == 1 {
                    println!("Waiting for port {addr} to be released...");
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    }
}

fn is_addr_in_use(err: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        err.raw_os_error() == Some(10048) // WSAEADDRINUSE
    }
    #[cfg(not(windows))]
    {
        err.kind() == std::io::ErrorKind::AddrInUse
    }
}

/// Convenience: check, download to `dest_dir`, and install.
pub async fn update_now(
    repo: &str,
    current_version: &str,
    dest_dir: &Path,
) -> Result<UpdateInfo, UpdateError> {
    update_now_pinned(repo, current_version, "", dest_dir).await
}

/// Like [`update_now`] but honors an explicit version pin, which may roll the
/// installation back to an older release.
pub async fn update_now_pinned(
    repo: &str,
    current_version: &str,
    pin: &str,
    dest_dir: &Path,
) -> Result<UpdateInfo, UpdateError> {
    let info = check_pinned(repo, current_version, pin).await?;
    if !info.available {
        return Ok(info);
    }
    let path = download(&info, dest_dir).await?;
    apply_and_restart(&path)?;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway directory removed when the test ends.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "harness-updater-{tag}-{}-{stamp}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A minimal HTTP/1.1 server for the download tests: `(path, status, body)`
    /// routes, one response per connection, then close.
    async fn serve(routes: Vec<(&'static str, u16, Vec<u8>)>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let routes = std::sync::Arc::new(
            routes
                .into_iter()
                .map(|(p, s, b)| (p.to_string(), s, b))
                .collect::<Vec<_>>(),
        );
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let routes = std::sync::Arc::clone(&routes);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]);
                    let path = request.split_whitespace().nth(1).unwrap_or("/");
                    let (status, body) = routes
                        .iter()
                        .find(|(p, _, _)| p.as_str() == path)
                        .map(|(_, s, b)| (*s, b.clone()))
                        .unwrap_or((404, Vec::new()));
                    let head = format!(
                        "HTTP/1.1 {status} {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        if status == 200 { "OK" } else { "Error" },
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        format!("http://{addr}")
    }

    fn update_info(
        asset_url: String,
        size: u64,
        checksums_url: Option<String>,
    ) -> UpdateInfo {
        UpdateInfo {
            current_version: "1.0.0".to_string(),
            latest_version: "1.0.1".to_string(),
            available: true,
            html_url: String::new(),
            notes: String::new(),
            published_at: String::new(),
            asset: Some(ReleaseAsset {
                name: "harness.exe".to_string(),
                url: asset_url,
                size,
            }),
            checksums: checksums_url.map(|url| ReleaseAsset {
                name: "SHA256SUMS".to_string(),
                url,
                size: 0,
            }),
            pinned: false,
        }
    }

    fn dir_entries(dir: &Path) -> usize {
        std::fs::read_dir(dir).map(|it| it.count()).unwrap_or(0)
    }

    #[test]
    fn version_comparison() {
        assert!(is_newer("0.4.0", "0.3.0"));
        assert!(is_newer("v0.4.0", "0.3.9"));
        assert!(is_newer("V0.4.0", "0.3.9"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(is_newer("0.3.1", "0.3.0"));
        assert!(!is_newer("0.3.0", "0.3.0"));
        assert!(!is_newer("0.2.9", "0.3.0"));
        assert!(!is_newer("garbage", "0.3.0"));
        // Build metadata never changes the order.
        assert!(!is_newer("1.0.0+build.2", "1.0.0+build.1"));
    }

    /// A final release is newer than its own pre-release, and pre-release
    /// identifiers follow semver: numeric before textual, longer after a
    /// shared prefix.
    #[test]
    fn prereleases_sort_below_their_release() {
        assert!(!is_newer("0.3.0-beta", "0.3.0"));
        assert!(is_newer("0.3.0", "0.3.0-beta"));
        assert!(is_newer("0.3.0-beta.2", "0.3.0-beta.1"));
        assert!(is_newer("0.3.0-beta", "0.3.0-alpha"));
        assert!(!is_newer("0.3.0-alpha", "0.3.0-beta"));
        assert!(is_newer("0.3.0-beta.1", "0.3.0-beta"));
        assert!(!is_newer("0.3.0-beta", "0.3.0-beta.1"));
    }

    #[test]
    fn the_downgrade_guard_only_refuses_the_older_direction() {
        assert!(!is_downgrade("v1.2.3", "1.2.3"));
        assert!(!is_downgrade("1.2.4", "1.2.3"));
        assert!(is_downgrade("1.2.2", "1.2.3"));
        // A final release is an upgrade from its pre-release, not a downgrade.
        assert!(!is_downgrade("1.2.3", "1.2.3-beta"));
        assert!(is_downgrade("1.2.3-beta", "1.2.3"));
    }

    #[test]
    fn version_pins_are_dotted_versions_only() {
        for ok in [
            "1.2.3",
            "v1.2.3",
            "V1.2.3",
            "1",
            "1.2",
            "1.2.3-beta",
            "1.2.3-beta.1",
            "1.2.3+build",
            "1.2.3-beta+build.2",
        ] {
            assert!(is_valid_version_pin(ok), "{ok:?} should be a valid pin");
        }
        for bad in [
            "",
            "v",
            "1.2.",
            ".1.2",
            "1..2",
            "1.2.3-",
            "1.2.3+",
            "1.2.3+bad meta",
            "1.2.3+bad!",
            "1.2.3/4",
            "1.2.3?x",
            "1.2.3#x",
            "1.2.3\n4",
            "latest",
        ] {
            assert!(!is_valid_version_pin(bad), "{bad:?} should be refused");
        }
    }

    #[test]
    fn parses_sha256sums_formats() {
        let sums = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  harness.exe\n\
                    e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 *harness-server.exe\n";
        assert_eq!(
            digest_for(sums, "harness.exe").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            digest_for(sums, "harness-server.exe").unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert!(digest_for(sums, "missing.exe").is_none());
    }

    /// A release file written as "<name> <hex>" (as v1.1.1 accidentally shipped)
    /// must still resolve - otherwise no update could ever install.
    #[test]
    fn parses_name_then_hash_order() {
        let sums = "harness.exe DD991C8E1B19DF15BE0039FEF4941A7882082CC1BCDC5925028F9F57653750B3\n\
                    harness-server.exe E8C73A077FEBBC4A3E68B5BE5B1383223B1381363608D389553EF1F912A68A37\n";
        assert_eq!(
            digest_for(sums, "harness.exe").unwrap(),
            "dd991c8e1b19df15be0039fef4941a7882082cc1bcdc5925028f9f57653750b3"
        );
        assert_eq!(
            digest_for(sums, "harness-server.exe").unwrap(),
            "e8c73a077febbc4a3e68b5be5b1383223b1381363608d389553ef1f912a68a37"
        );
    }

    /// CRLF endings (what `sha256sum | Out-File` produces on Windows) must work.
    #[test]
    fn parses_crlf_and_uppercase_digests() {
        let sums = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD  harness.exe\r\n";
        assert_eq!(
            digest_for(sums, "harness.exe").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    /// A file that is not a digest list must not be mistaken for one.
    #[test]
    fn rejects_non_digest_lines() {
        assert!(digest_for("not a digest at all\n", "harness.exe").is_none());
        // too short / wrong character set
        assert!(digest_for("abc123  harness.exe\n", "harness.exe").is_none());
    }

    /// The category, not the wording, is what callers act on: GitHub being
    /// busy must be retried, a 404/403 must not.
    #[test]
    fn http_statuses_map_to_transient_or_permanent() {
        use reqwest::StatusCode;
        for busy in [
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::BAD_GATEWAY,
        ] {
            assert!(
                matches!(
                    status_error("Download failed", busy),
                    UpdateError::Transient(_)
                ),
                "{busy} is GitHub under load and must be retried"
            );
        }
        for final_answer in [StatusCode::NOT_FOUND, StatusCode::FORBIDDEN] {
            assert!(
                matches!(
                    status_error("Download failed", final_answer),
                    UpdateError::Permanent(_)
                ),
                "{final_answer} will not change on a retry"
            );
        }
    }

    /// Display delegates to the reason, so the HTTP and CLI call sites that
    /// stringify the error read exactly as they did before.
    #[test]
    fn update_errors_display_only_the_reason() {
        let e = UpdateError::Permanent("Checksum mismatch".to_string());
        assert_eq!(e.to_string(), "Checksum mismatch");
        assert_eq!(e.message(), "Checksum mismatch");
        assert!(!e.is_transient());
        assert!(UpdateError::Transient("timeout".into()).is_transient());
    }

    /// Adding context to a message must not lose the category.
    #[test]
    fn context_prefixes_the_reason_without_changing_the_category() {
        let e = UpdateError::Transient("timeout".into()).context("Download failed");
        assert!(matches!(&e, UpdateError::Transient(m) if m == "Download failed: timeout"));
    }

    /// One malformed line must not hide a valid digest further down: the old
    /// parser returned `None` from the whole file on a one-token line.
    #[test]
    fn a_junk_line_does_not_hide_the_real_digest() {
        let sums = "a line with only one token\n\
                    ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  harness.exe\n";
        assert_eq!(
            digest_for(sums, "harness.exe").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    /// The invariant: a release without SHA256SUMS is refused, and the partial
    /// file is not left behind.
    #[tokio::test]
    async fn a_release_without_checksums_is_refused_and_leaves_nothing_staged() {
        let base = serve(vec![("/harness.exe", 200, b"payload".to_vec())]).await;
        let dir = TempDir::new("no-sums");
        let info = update_info(format!("{base}/harness.exe"), 7, None);
        let err = download(&info, dir.path()).await.unwrap_err();
        assert!(
            matches!(&err, UpdateError::Permanent(m) if m.contains("no SHA256SUMS")),
            "{err:?}"
        );
        assert_eq!(dir_entries(dir.path()), 0, "the .part file must be removed");
    }

    #[tokio::test]
    async fn a_checksum_mismatch_is_refused_and_leaves_nothing_staged() {
        let base = serve(vec![
            ("/harness.exe", 200, b"payload".to_vec()),
            (
                "/SHA256SUMS",
                200,
                b"0000000000000000000000000000000000000000000000000000000000000000  harness.exe\n"
                    .to_vec(),
            ),
        ])
        .await;
        let dir = TempDir::new("mismatch");
        let info = update_info(
            format!("{base}/harness.exe"),
            7,
            Some(format!("{base}/SHA256SUMS")),
        );
        let err = download(&info, dir.path()).await.unwrap_err();
        // A wrong digest is permanent: the same bytes will hash the same way.
        assert!(
            matches!(&err, UpdateError::Permanent(m) if m.contains("Checksum mismatch")),
            "{err:?}"
        );
        assert_eq!(dir_entries(dir.path()), 0);
    }

    /// A junk line before the real digest must not block an otherwise valid
    /// download, and the verified file lands under its final name.
    #[tokio::test]
    async fn a_verified_download_lands_under_its_final_name() {
        let payload = b"hello updater".to_vec();
        let digest = hex::encode(Sha256::digest(&payload));
        let sums = format!("junk line\n{digest}  harness.exe\n");
        let base = serve(vec![
            ("/harness.exe", 200, payload.clone()),
            ("/SHA256SUMS", 200, sums.into_bytes()),
        ])
        .await;
        let dir = TempDir::new("verified");
        let info = update_info(
            format!("{base}/harness.exe"),
            payload.len() as u64,
            Some(format!("{base}/SHA256SUMS")),
        );
        let staged = download(&info, dir.path()).await.unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), payload);
        assert_eq!(dir_entries(dir.path()), 1, "only the final file remains");
    }

    #[tokio::test]
    async fn a_truncated_download_is_refused_and_leaves_nothing_staged() {
        let base = serve(vec![("/harness.exe", 200, b"short".to_vec())]).await;
        let dir = TempDir::new("truncated");
        // The release says the asset is bigger than what the server sent.
        let info = update_info(format!("{base}/harness.exe"), 50, None);
        let err = download(&info, dir.path()).await.unwrap_err();
        // A short body is usually the connection dropping, so it is retried.
        assert!(
            matches!(&err, UpdateError::Transient(m) if m.contains("does not match expected size")),
            "{err:?}"
        );
        assert_eq!(dir_entries(dir.path()), 0);
    }

    /// A rename failure (the final name is a directory) must not leave the
    /// `.part` file behind either.
    #[tokio::test]
    async fn a_failed_stage_removes_the_part_file() {
        let payload = b"payload".to_vec();
        let digest = hex::encode(Sha256::digest(&payload));
        let sums = format!("{digest}  harness.exe\n");
        let base = serve(vec![
            ("/harness.exe", 200, payload.clone()),
            ("/SHA256SUMS", 200, sums.into_bytes()),
        ])
        .await;
        let dir = TempDir::new("failed-stage");
        // Occupying the destination with a directory makes the final rename fail.
        std::fs::create_dir(dir.path().join("harness.exe")).unwrap();
        let info = update_info(
            format!("{base}/harness.exe"),
            payload.len() as u64,
            Some(format!("{base}/SHA256SUMS")),
        );
        let err = download(&info, dir.path()).await.unwrap_err();
        assert!(
            matches!(&err, UpdateError::Permanent(m) if m.contains("Failed to stage update")),
            "{err:?}"
        );
        assert!(!dir.path().join("harness.exe.part").exists());
    }

    #[test]
    fn release_info_picks_the_running_asset_and_checksums() {
        let body = serde_json::json!({
            "tag_name": "V1.2.3",
            "html_url": "https://example.test/r",
            "body": "notes",
            "published_at": "2026-01-01T00:00:00Z",
            "assets": [
                {"name": "harness.exe", "browser_download_url": "https://example.test/harness.exe", "size": 10},
                {"name": "harness-server.exe", "browser_download_url": "https://example.test/harness-server.exe", "size": 20},
                {"name": "SHA256SUMS", "browser_download_url": "https://example.test/SHA256SUMS", "size": 30},
                {"name": "unnamed", "size": 1}
            ]
        });
        let info = info_from_release(&body, "1.0.0", "harness.exe", false);
        assert_eq!(
            info.latest_version, "1.2.3",
            "an uppercase V must normalize like every other comparison"
        );
        assert!(info.available);
        assert_eq!(
            info.asset.as_ref().unwrap().url,
            "https://example.test/harness.exe"
        );
        assert_eq!(info.checksums.as_ref().unwrap().name, "SHA256SUMS");
        assert_eq!(info.notes, "notes");
    }

    #[test]
    fn release_info_falls_back_to_the_unified_asset() {
        let body = serde_json::json!({
            "tag_name": "v1.2.3",
            "assets": [
                {"name": "HARNESS.EXE", "browser_download_url": "https://example.test/harness.exe", "size": 10}
            ]
        });
        let info = info_from_release(&body, "1.0.0", "renamed-test.exe", false);
        assert_eq!(info.asset.as_ref().unwrap().name, "HARNESS.EXE");
        // No SHA256SUMS published: download refuses this release.
        assert!(info.checksums.is_none());
    }

    #[test]
    fn a_pinned_release_is_available_even_when_it_is_older() {
        let body = serde_json::json!({"tag_name": "v1.0.0"});
        let info = info_from_release(&body, "1.2.0", "harness.exe", true);
        assert!(info.available, "a pin is authoritative in both directions");
        assert!(info.pinned);
        // A pin equal to the running version is not "available".
        assert!(!info_from_release(&body, "1.0.0", "harness.exe", true).available);
    }

    #[test]
    fn exe_name_is_non_empty() {
        assert!(!current_exe_name().is_empty());
    }

    /// A relaunch from a console INHERITS the operator's window.
    ///
    /// The bug this pins down: `creation_flags(CREATE_NO_WINDOW)` was set
    /// unconditionally, so every update relaunched invisibly. An operator who
    /// launched the harness from a terminal saw the version bump, the exit, and
    /// then nothing - no restart log, no port line, no evidence the new binary
    /// had started. `None` here means "set no flag", which is exactly how a child
    /// inherits the console its parent is already writing to.
    #[cfg(windows)]
    #[test]
    fn a_console_launch_inherits_the_operators_window() {
        assert_eq!(
            console_flags(true),
            None,
            "a relaunch from a console must share that console, not hide it"
        );
    }

    /// A relaunch with no console still does not invent one.
    ///
    /// This is the other half of the same rule, and the reason the fix is a
    /// decision rather than a deletion of the flag: a GUI launch has nothing to
    /// inherit, and creating a console for it flashes an empty black box.
    #[cfg(windows)]
    #[test]
    fn a_gui_launch_still_gets_no_phantom_window() {
        assert_eq!(console_flags(false), Some(CREATE_NO_WINDOW));
    }

    /// The live question, asked of this process rather than of a constant.
    ///
    /// This does NOT assert a particular answer, because the honest answer
    /// depends on where the tests are run from and this project runs them with
    /// piped stdout - measured, not assumed: under `cargo test` here,
    /// `GetConsoleWindow()` is null, `GetConsoleMode(stdout)` fails, and
    /// `IsTerminal` is false, all three agreeing that there is no console. A test
    /// asserting `true` would fail for that reason and teach nothing.
    ///
    /// What it asserts instead is that the FFI declaration is not silently
    /// broken: a `GetConsoleWindow` declared with the wrong signature or linkage
    /// returns null through an error rather than through an answer, and null is
    /// indistinguishable from "GUI launch". So the query is cross-checked against
    /// Rust's OWN `IsTerminal` on stdout - a second, independent implementation
    /// of the same question. If the two disagree, the declaration is wrong.
    #[cfg(windows)]
    #[test]
    fn parent_has_console_agrees_with_is_terminal() {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetStdHandle(which: u32) -> *mut std::ffi::c_void;
            fn GetConsoleMode(handle: *mut std::ffi::c_void, mode: *mut u32) -> i32;
        }
        let out = unsafe { GetStdHandle(0xFFFFFFF5) };
        let handle_is_console = if out.is_null() {
            false
        } else {
            let mut mode: u32 = 0;
            // Parenthesised: in statement position Rust reads a bare
            // `unsafe { ... }` as a block STATEMENT, and the `!=` after it is a
            // parse error rather than a comparison.
            (unsafe { GetConsoleMode(out, &mut mode) }) != 0
        };
        // Two independent answers to "is my stdout a console".
        assert_eq!(
            parent_has_console(),
            handle_is_console,
            "GetConsoleWindow and GetConsoleMode disagree - the FFI declaration \
             is broken, and a broken one answers null, which reads as GUI launch \
             and relaunches invisibly"
        );
    }

    /// The flag constants are the Windows ones, so a wrong number cannot silently
    /// mean something else.
    #[cfg(windows)]
    #[test]
    fn the_flag_constant_is_the_windows_one() {
        assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
    }

    /// The one-shot flags never reach the relaunched process, and the pin's
    /// VALUE goes with the pin: leaving `--update-pin 1.2.3` in place keeps the
    /// new process pinned to the version it just installed.
    #[test]
    fn relaunch_args_drop_one_shot_flags_and_the_pins_value() {
        let args: Vec<String> = [
            "--port",
            "8099",
            "--update-pin",
            "v1.2.3",
            "--update",
            "--check-update",
            "--db",
            "x.db",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            filter_relaunch_args(&args),
            vec!["--port", "8099", "--db", "x.db"]
        );
    }

    #[test]
    fn relaunch_args_keep_runtime_flags() {
        let args: Vec<String> = [
            "--port", "8099", "--db", "harness.db", "--sandbox", "C:/ws", "--mode", "server",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(filter_relaunch_args(&args), args);
    }

    /// A trailing pin with no value must not panic or swallow anything else.
    #[test]
    fn a_trailing_pin_is_dropped_too() {
        let args: Vec<String> = ["--port", "8099", "--update-pin"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(filter_relaunch_args(&args), vec!["--port", "8099"]);
    }

    #[test]
    fn status_tracks_progress() {
        let mut st = UpdateStatus::default();
        assert_eq!(st.phase, UpdatePhase::Idle);
        st.progress_phase(UpdatePhase::Downloading, "fetching harness.exe");
        assert_eq!(st.message, "fetching harness.exe");
        assert!(st.error.is_none());
        assert!(st.updated_at > 0);
        st.fail("network");
        assert_eq!(st.phase, UpdatePhase::Failed);
        assert_eq!(st.error.as_deref(), Some("network"));
        // Failed stays sticky until an explicit progress phase clears it.
        st.progress_phase(UpdatePhase::Checking, "retry");
        assert!(st.error.is_none());
    }

    #[tokio::test]
    async fn bind_with_retry_accepts_a_free_port() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let addr: std::net::SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let bound = bind_with_retry(addr, Duration::from_secs(3)).await;
        assert!(bound.is_ok(), "a free port must bind immediately");
    }

    #[tokio::test]
    async fn bind_with_retry_gives_up_on_a_busy_port() {
        // Hold a port, then assert the retry loop times out instead of hanging.
        let deadline_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = deadline_listener.local_addr().unwrap().port();
        let addr: std::net::SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let started = std::time::Instant::now();
        let res = bind_with_retry(addr, Duration::from_millis(400)).await;
        assert!(res.is_err(), "an in-use port must fail after the timeout");
        assert!(is_addr_in_use(res.as_ref().err().unwrap()));
        assert!(started.elapsed() >= Duration::from_millis(350));
        drop(deadline_listener);
    }

    /// A failed install (copy error) must leave the original binary in place.
    #[test]
    fn a_failed_install_keeps_the_original_binary() {
        let dir = TempDir::new("failed-install");
        let current = dir.path().join("harness.exe");
        std::fs::write(&current, b"old").unwrap();
        let missing = dir.path().join("missing.exe");
        let err = install_binary(&current, &missing, "20260101000000").unwrap_err();
        assert!(
            matches!(&err, UpdateError::Permanent(m) if m.contains("Failed to install update")),
            "{err:?}"
        );
        assert_eq!(std::fs::read(&current).unwrap(), b"old");
        assert!(!dir.path().join("harness.exe.old-20260101000000").exists());
    }

    /// Install moves the old binary to a backup; restore puts it back.
    #[test]
    fn install_and_restore_round_trip() {
        let dir = TempDir::new("install-restore");
        let current = dir.path().join("harness.exe");
        let new = dir.path().join("new.exe");
        std::fs::write(&current, b"old").unwrap();
        std::fs::write(&new, b"new").unwrap();

        let backup = install_binary(&current, &new, "20260101000000").unwrap();
        assert_eq!(std::fs::read(&current).unwrap(), b"new");
        assert_eq!(std::fs::read(&backup).unwrap(), b"old");

        restore_binary(&current, &backup).unwrap();
        assert_eq!(std::fs::read(&current).unwrap(), b"old");
        assert!(!backup.exists());
    }

    /// Old backups do not accumulate forever: only the newest survives.
    #[test]
    fn pruning_keeps_only_the_newest_backup() {
        let dir = TempDir::new("prune");
        let current = dir.path().join("harness.exe");
        std::fs::write(&current, b"live").unwrap();
        for stamp in ["20260101000000", "20260102000000", "20260103000000"] {
            std::fs::write(dir.path().join(format!("harness.exe.old-{stamp}")), b"old").unwrap();
        }
        prune_old_backups(&current);
        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.contains(".old-"))
            .collect();
        left.sort();
        assert_eq!(left, vec!["harness.exe.old-20260103000000"]);
    }

    /// A missing binary is reported, not panicked on.
    #[test]
    fn spawning_a_missing_binary_is_an_error() {
        let res = spawn_detached(
            Some(Path::new("definitely-not-a-real-binary-xyz")),
            &[],
        );
        assert!(res.is_err());
    }
}

#[cfg(test)]
mod live_tests {
    /// `spawn_detached` really launches a process, with whatever console flags
    /// this environment's rule selects.
    ///
    /// The marker file is the proof: a `spawn_detached` that returned a PID
    /// without the child having run would look exactly the same from the
    /// return value. The child writes the file, so this asserts the mechanism
    /// end-to-end rather than the return code.
    ///
    /// ## Why the budget grows per attempt
    ///
    /// The child is a real `cmd.exe` launched via `CreateProcess`, and how long
    /// that takes to be scheduled and write one file is a property of the
    /// machine, not of this code: under `cargo test --lib` there are twenty test
    /// threads plus whatever else the box is doing, and a 10s flat budget made
    /// this test FAIL in a full serial run while passing 0.12s later in
    /// isolation - the classic shape of a load-sensitive budget rather than a
    /// broken mechanism. So the deadline scales with the attempt number and the
    /// total is bounded, which keeps the assertion either way:
    ///
    /// * the marker appears -> the child really ran, and its content is asserted;
    /// * the marker never appears -> a bounded, named failure that says what was
    ///   waited for, for how long, and what the spawn itself reported.
    ///
    /// A budget that grows is honest here because the thing being measured is
    /// "did the OS honour a spawn", not "how fast is this disk".
    ///
    /// Windows-only: it launches `cmd.exe` with a `cmd` builtin.
    #[cfg(windows)]
    #[test]
    fn spawn_detached_launches_a_process_that_actually_runs() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let marker = std::env::temp_dir().join(format!("harness-spawn-probe-{stamp}.txt"));
        // cmd.exe /c with the redirect target unquoted: the temp directory has no
        // spaces, so no inner quoting is needed - and nested quoting is exactly
        // what broke the first version of this test, because Rust already wraps
        // the whole argv entry and cmd then sees a doubled quote pair it cannot
        // parse. `echo` is a cmd builtin, so the shell is required.
        let cmd = format!("echo ran > {}", marker.display());
        let pid = spawn_detached(
            Some(std::path::Path::new("C:\\Windows\\System32\\cmd.exe")),
            &["/c".to_string(), cmd.clone()],
        )
        .expect("spawn_detached should launch");
        assert!(pid > 0, "a launched process has a pid, got {pid}");

        // Attempt 1 gets SPAWN_PROBE_BASE_SECS, and each retry doubles it, so a
        // loaded box buys room to be scheduled without making the failure path
        // unbounded. Three attempts cap the total at 35s.
        const SPAWN_PROBE_BASE_SECS: u64 = 5;
        const SPAWN_PROBE_ATTEMPTS: u32 = 3;
        let started = std::time::Instant::now();
        for attempt in 1..=SPAWN_PROBE_ATTEMPTS {
            let budget = std::time::Duration::from_secs(
                SPAWN_PROBE_BASE_SECS.saturating_mul(1u64 << (attempt - 1)),
            );
            let deadline = started + budget;
            while std::time::Instant::now() < deadline {
                if marker.exists() {
                    let body = std::fs::read_to_string(&marker).unwrap_or_default();
                    let _ = std::fs::remove_file(&marker);
                    assert!(
                        body.to_lowercase().contains("ran"),
                        "the child ran but wrote the wrong thing: {body:?}"
                    );
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            // Not there yet: relaunch rather than give up, because a launch that
            // was merely slow is indistinguishable from one that never ran while
            // the marker is absent - and only the second one is a defect.
            if attempt < SPAWN_PROBE_ATTEMPTS {
                let _ = spawn_detached(
                    Some(std::path::Path::new("C:\\Windows\\System32\\cmd.exe")),
                    &["/c".to_string(), cmd.clone()],
                );
            }
        }

        // Every attempt ran out. The waits were bounded, the pid was real, and
        // the marker still is not there - so say exactly that, with the numbers
        // an operator would need to tell a slow machine from a dead mechanism.
        panic!(
            "spawn_detached returned pid {pid} but no attempt wrote {} within {}s \
             ({} attempts, doubled budgets) - the relaunch would look like it worked \
             and produce no process. Either the machine was too loaded to schedule \
             cmd.exe in that window, or spawn_detached is not launching children.",
            marker.display(),
            started.elapsed().as_secs(),
            SPAWN_PROBE_ATTEMPTS
        );
    }

    use super::*;

    /// Hits the real GitHub API. Run with:
    /// `cargo test --lib live_tests -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "requires network access to api.github.com"]
    async fn live_release_is_discoverable_with_asset_and_checksums() {
        let info = check_for_exe(DEFAULT_REPO, "0.0.1", "harness.exe")
            .await
            .expect("check should succeed");
        assert!(info.available, "0.0.1 should be older than the latest release");
        assert!(!info.latest_version.is_empty());
        let asset = info.asset.as_ref().expect("release must publish the platform binary");
        assert_eq!(asset.name, "harness.exe");
        assert!(asset.size > 0);
        let sums = info.checksums.as_ref().expect("release must publish SHA256SUMS");
        assert!(sums.url.contains("SHA256SUMS"));
    }
}