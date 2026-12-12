//! Fully automatic updates.
//!
//! [`spawn`] runs a background loop that:
//! 1. asks GitHub for the latest release,
//! 2. streams the new binary while publishing progress into
//!    [`AppState::update_status`] (so the UI can show a real progress bar),
//! 3. verifies the SHA-256 digest against `SHA256SUMS`,
//! 4. waits until no conversation, automation, subagent or remote run is busy,
//! 5. replaces the running executable and relaunches it with the *same*
//!    arguments.
//!
//! Any failure is recorded in the status (never panics, never blocks startup).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;

use crate::state::AppState;
use crate::updater::{self, UpdateInfo, UpdatePhase};

/// How often to re-check once the first pass has finished.
const RECHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
/// A transient failure (GitHub 5xx, rate limit, network) retries much sooner.
const RETRY_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// Give the server time to come up before the first network call.
const INITIAL_DELAY: Duration = Duration::from_secs(3);
/// Wait this long for running work to settle before installing.
const IDLE_GRACE: Duration = Duration::from_secs(30 * 60);

/// Kick off the background auto-update loop (standalone/UI mode only).
///
/// The repo/flags are read from the *live* config on every pass: `main` builds
/// `AppState::with_db(config)` from CLI/env defaults, and a stale local snapshot
/// would ignore whatever the user saved in Settings.
pub fn spawn(state: Arc<AppState>, current_version: &'static str) {
    tokio::spawn(async move {
        tokio::time::sleep(INITIAL_DELAY).await;
        loop {
            let (repo, pin, do_check, do_install) = {
                let conf = state.config.read().await;
                (
                    conf.update_repo.clone(),
                    conf.update_pin_version.clone(),
                    conf.auto_update_check,
                    conf.auto_update_apply,
                )
            };
            // A transient network/GitHub failure retries in minutes, not 6 hours.
            let transient = if do_check {
                run_once(&state, &repo, &pin, current_version, do_install).await
            } else {
                false
            };
            tokio::time::sleep(if transient { RETRY_INTERVAL } else { RECHECK_INTERVAL }).await;
        }
    });
}

/// One check + (optionally) install pass. Returns `true` when the pass failed
/// for a retryable reason (network/GitHub), so the caller can retry sooner.
async fn run_once(
    state: &AppState,
    repo: &str,
    pin: &str,
    current_version: &'static str,
    auto_install: bool,
) -> bool {
    state
        .set_update_status(|s| {
            s.current_version = current_version.to_string();
            s.progress_phase(UpdatePhase::Checking, "Checking for updates...");
        })
        .await;

    let info = match updater::check_pinned(repo, current_version, pin).await {
        Ok(info) => info,
        Err(e) => {
            // The updater already decided whether the same request can
            // succeed again: a network/GitHub blip is retried on the short
            // timer, a bad pin or a missing release is not.
            let retry = e.is_transient();
            let msg = e.to_string();
            state
                .set_update_status(|s| {
                    if retry {
                        s.fail_transient(msg.clone())
                    } else {
                        s.fail(msg.clone())
                    }
                })
                .await;
            eprintln!(
                "[harness-update] check failed ({}): {msg}",
                if retry { "will retry" } else { "not retrying soon" }
            );
            return retry;
        }
    };

    if !info.available {
        // Running the newest release: forget any previous install marker so a
        // later release can be installed again.
        let stale = {
            let conf = state.config.read().await;
            marker_is_stale(&conf.last_auto_update_target, &info.latest_version)
        };
        if stale {
            clear_install_marker(state).await;
        }
        state
            .set_update_status(|s| {
                s.phase = UpdatePhase::UpToDate;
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
            })
            .await;
        return false;
    }

    state
        .set_update_status(|s| {
            s.progress_phase(
                UpdatePhase::Available,
                if info.pinned {
                    format!("v{} available (pinned)", info.latest_version)
                } else {
                    format!("v{} available", info.latest_version)
                },
            );
            s.target_version = info.latest_version.clone();
            s.html_url = info.html_url.clone();
            s.notes = info.notes.clone();
        })
        .await;

    if !auto_install {
        eprintln!(
            "[harness-update] v{} available at {} (set auto_update_apply = true to install automatically)",
            info.latest_version, info.html_url
        );
        return false;
    }

    // Never re-install the same target forever: a release whose binary reports
    // an older internal version than its tag would otherwise loop endlessly.
    //
    // The guard is also what stops an *alternating* pin from oscillating the
    // install: flipping `update_pin_version` between two old tags used to rewrite
    // `last_auto_update_target` on every pass, so each pass saw a "new" target and
    // downloaded and installed - downgrade, upgrade, downgrade, forever. The
    // marker is only treated as new when the pin itself is unchanged since the
    // last install, so a deliberate change is still honoured once and then stops.
    let already_installed = {
        let conf = state.config.read().await;
        marker_covers(
            &conf.last_auto_update_target,
            &conf.last_auto_update_pin,
            &info.latest_version,
            pin,
        )
    };
    if already_installed {
        state
            .set_update_status(|s| {
                s.progress_phase(
                    UpdatePhase::Available,
                    format!("v{} available (awaiting a fixed release)", info.latest_version),
                );
                s.touch();
            })
            .await;
        return false;
    }

    // One install at a time: the loop and the explicit
    // `POST /api/update/apply` share this process, and two concurrent runs
    // would write the same staged file and then both swap the executable.
    // Claimed before the marker is written so a busy pass leaves both alone.
    let Some(slot) = begin_install() else {
        return false;
    };

    // Mark the target first, so even a crash mid-install cannot loop.
    {
        let mut conf = state.config.write().await;
        conf.last_auto_update_target = info.latest_version.clone();
        conf.last_auto_update_pin = pin.to_string();
    }
    state.persist_config().await;

    if let Err(failure) = install_locked(state, &info, slot).await {
        return fail_install(state, failure).await;
    }
    false
}

/// Whether the install marker already covers this target and pin.
///
/// The pin is compared after [`updater::normalize_version`], the same way
/// `check_pinned` resolves it: rewriting `v1.1.3` as `1.1.3` (or adding
/// padding) targets the identical release and must not look like a new
/// install request, or the same binary is downloaded and applied again.
fn marker_covers(last_target: &str, last_pin: &str, target: &str, pin: &str) -> bool {
    last_target == target
        && updater::normalize_version(last_pin) == updater::normalize_version(pin)
}

/// Whether a stored marker names a release other than `latest`.
fn marker_is_stale(last_target: &str, latest: &str) -> bool {
    !last_target.is_empty() && last_target != latest
}

/// Forget the install marker, target and pin together.
///
/// The pair is written together and only means anything together: an empty
/// target beside a surviving pin is a marker no comparison can interpret.
async fn clear_install_marker(state: &AppState) {
    let changed = {
        let mut conf = state.config.write().await;
        let changed =
            !conf.last_auto_update_target.is_empty() || !conf.last_auto_update_pin.is_empty();
        conf.last_auto_update_target.clear();
        conf.last_auto_update_pin.clear();
        changed
    };
    if changed {
        state.persist_config().await;
    }
}

/// Why an install stopped, and whether the executable may already be swapped.
#[derive(Debug)]
enum InstallFailure {
    /// Nothing on disk changed and the same attempt may succeed: short retry.
    Transient(String),
    /// Nothing on disk changed but the same attempt cannot succeed (bad
    /// checksum, unsigned release, no asset): no short retry.
    Permanent(String),
    /// `apply_and_restart` was attempted and failed: the binary may already be
    /// the new one, so the auto-update loop guard must stay set.
    Touched(String),
}

impl From<updater::UpdateError> for InstallFailure {
    fn from(e: updater::UpdateError) -> Self {
        match e {
            updater::UpdateError::Transient(m) => InstallFailure::Transient(m),
            updater::UpdateError::Permanent(m) => InstallFailure::Permanent(m),
            updater::UpdateError::Touched(m) => InstallFailure::Touched(m),
        }
    }
}

impl InstallFailure {
    fn message(&self) -> &str {
        match self {
            InstallFailure::Transient(m) | InstallFailure::Permanent(m) | InstallFailure::Touched(m) => m,
        }
    }

    /// Record the failure in the shared status, with the transient flag only
    /// when the loop really intends to retry.
    fn record(&self, status: &mut updater::UpdateStatus) {
        match self {
            InstallFailure::Transient(m) => status.fail_transient(m.clone()),
            InstallFailure::Permanent(m) | InstallFailure::Touched(m) => status.fail(m.clone()),
        }
    }
}

/// Record a failed install and answer whether to retry on the short timer.
///
/// Only a transient failure is retried, and it clears the loop guard: the
/// marker is written before the install starts, so leaving it set would make
/// the "will retry" log line a lie - the next pass matched [`marker_covers`]
/// and skipped the release forever.
///
/// A touched failure keeps the marker: the executable may already be the new
/// one, and re-installing it every ten minutes is exactly the loop the marker
/// exists to stop. A permanent failure also clears it - the reason is kept in
/// the status, but the normal six-hour recheck may try again if a human fixes
/// the release, and it must not be blocked by the marker forever.
async fn fail_install(state: &AppState, failure: InstallFailure) -> bool {
    let retry = matches!(failure, InstallFailure::Transient(_));
    let keep_marker = matches!(failure, InstallFailure::Touched(_));
    let message = failure.message().to_string();
    if !keep_marker {
        clear_install_marker(state).await;
    }
    let shown = message.clone();
    state
        .set_update_status(|s| failure.record(s))
        .await;
    eprintln!(
        "[harness-update] auto-update failed ({}): {shown}",
        if retry {
            "will retry"
        } else {
            "not retrying this release"
        }
    );
    retry
}

/// True while some task in this process owns the install pipeline.
static INSTALL_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

/// Proof that the caller owns [`INSTALL_IN_PROGRESS`]; released on drop.
struct InstallSlot;

impl Drop for InstallSlot {
    fn drop(&mut self) {
        INSTALL_IN_PROGRESS.store(false, Ordering::SeqCst);
    }
}

/// Claim the process-wide install pipeline, or `None` when it is busy.
fn begin_install() -> Option<InstallSlot> {
    INSTALL_IN_PROGRESS
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .ok()
        .map(|_| InstallSlot)
}

/// Download (with live progress), verify, wait for idle, install, relaunch.
///
/// Also called by the explicit `POST /api/update/apply`, so it claims the
/// process-wide install slot itself: one install at a time, whichever entry
/// point asked for it.
pub async fn install(state: &AppState, info: &UpdateInfo) -> Result<(), String> {
    let Some(slot) = begin_install() else {
        return Err("An update is already in progress".to_string());
    };
    install_locked(state, info, slot)
        .await
        .map_err(|failure| failure.message().to_string())
}

/// The install pipeline; `_slot` holds [`INSTALL_IN_PROGRESS`] until this
/// returns (the success path exits the process instead of returning).
async fn install_locked(
    state: &AppState,
    info: &UpdateInfo,
    _slot: InstallSlot,
) -> Result<(), InstallFailure> {
    let dest_dir = std::env::temp_dir().join("harness-update");

    state
        .set_update_status(|s| {
            s.progress_phase(
                UpdatePhase::Downloading,
                format!("Downloading v{}...", info.latest_version),
            );
            s.downloaded_bytes = 0;
            s.total_bytes = info.asset.as_ref().map(|a| a.size).unwrap_or(0);
            s.percent = None;
        })
        .await;

    // The download callback is sync and runs inside an async future, so it must
    // never await a tokio lock. It parks byte counts in a channel that a
    // short-lived poller task stitches into `update_status` instead.
    let (ui_tx, mut ui_rx) = mpsc::unbounded_channel::<(u64, Option<u64>)>();
    let shared_status = Arc::clone(&state.update_status);
    let mut last_total = info.asset.as_ref().map(|a| a.size);
    let download = updater::download_with_progress(info, Path::new(&dest_dir), move |done, total| {
        last_total = total.or(last_total);
        let _ = ui_tx.send((done, last_total));
    });
    let poller = tokio::spawn(async move {
        while let Some((done, total)) = ui_rx.recv().await {
            let mut guard = shared_status.write().await;
            guard.phase = UpdatePhase::Downloading;
            guard.downloaded_bytes = done;
            guard.total_bytes = total.unwrap_or(0);
            guard.percent = total
                .filter(|t| *t > 0)
                .map(|t| ((done * 100) / t).min(100) as u8);
            guard.touch();
        }
    });

    let staged = download.await;
    let _ = poller.await;
    let staged = match staged {
        Ok(p) => p,
        Err(e) => {
            // The updater's category is the whole point: a checksum mismatch
            // must not be retried like a network blip.
            let failure = InstallFailure::from(e);
            state.set_update_status(|s| failure.record(s)).await;
            return Err(failure);
        }
    };

    state
        .set_update_status(|s| {
            s.progress_phase(UpdatePhase::Verifying, "Verifying checksum...");
        })
        .await;

    // Let running work finish so an install never truncates a live turn.
    wait_until_idle(state).await;
    state
        .set_update_status(|s| {
            s.progress_phase(UpdatePhase::Installing, "Installing update...");
        })
        .await;

    // Brief pause so the UI can paint the "installing" state before we exit.
    tokio::time::sleep(Duration::from_millis(600)).await;

    // From here on the executable may already be renamed aside even if this
    // returns an error, so the caller must keep the loop guard. `apply`
    // classifies its own failures: anything after the swap is `Touched`.
    let backup = updater::apply_and_restart(&staged).map_err(InstallFailure::from)?;
    eprintln!(
        "[harness-update] installed v{}; previous binary kept at {}",
        info.latest_version,
        backup.display()
    );
    state
        .set_update_status(|s| {
            s.phase = UpdatePhase::Restarting;
            s.message = format!("Updated to v{} - restarting...", info.latest_version);
            s.percent = Some(100);
            s.touch();
        })
        .await;

    // The staged copy is already installed; drop the temp file.
    let _ = std::fs::remove_file(&staged);

    // Hand over to the new process: this one MUST exit, otherwise it keeps
    // holding the listening port and the relaunched binary can never bind.
    // The short delay lets the UI poll the "Restarting" status once.
    tokio::time::sleep(Duration::from_millis(700)).await;
    std::process::exit(0);
}

/// Wait until nothing is running (capped by [`IDLE_GRACE`]).
async fn wait_until_idle(state: &AppState) {
    let deadline = std::time::Instant::now() + IDLE_GRACE;
    loop {
        if state.is_idle().await {
            return;
        }
        if std::time::Instant::now() >= deadline {
            eprintln!("[harness-update] work still running after grace period; installing anyway");
            return;
        }
        state
            .set_update_status(|s| {
                s.phase = UpdatePhase::WaitingForIdle;
                s.message = "Waiting for running work to finish...".into();
                s.touch();
            })
            .await;
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HarnessConfig;

    fn fresh_state() -> AppState {
        AppState::new(HarnessConfig::default())
    }

    async fn marker(state: &AppState) -> (String, String) {
        let conf = state.config.read().await;
        (
            conf.last_auto_update_target.clone(),
            conf.last_auto_update_pin.clone(),
        )
    }

    async fn set_marker(state: &AppState, target: &str, pin: &str) {
        let mut conf = state.config.write().await;
        conf.last_auto_update_target = target.to_string();
        conf.last_auto_update_pin = pin.to_string();
    }

    #[test]
    fn the_marker_matches_a_pin_written_differently() {
        // `check_pinned` normalizes the pin, so the guard must too: otherwise
        // rewriting `v1.1.3` as `1.1.3` looks like a new install and the same
        // release is downloaded and applied again.
        assert!(marker_covers("1.1.3", "v1.1.3", "1.1.3", "1.1.3"));
        assert!(marker_covers("1.1.3", " 1.1.3 ", "1.1.3", "1.1.3"));
        assert!(marker_covers("1.1.3", "", "1.1.3", ""));
        assert!(!marker_covers("1.1.3", "", "1.1.3", "1.1.4"));
        assert!(!marker_covers("1.1.2", "1.1.3", "1.1.3", "1.1.3"));
        assert!(!marker_covers("", "", "1.1.3", ""));
    }

    #[test]
    fn a_marker_for_another_release_is_stale() {
        assert!(marker_is_stale("1.1.2", "1.1.3"));
        assert!(!marker_is_stale("1.1.3", "1.1.3"));
        // An empty marker is "nothing recorded", not stale.
        assert!(!marker_is_stale("", "1.1.3"));
    }

    #[tokio::test]
    async fn a_network_error_is_retried() {
        let st = fresh_state();
        set_marker(&st, "1.1.3", "1.1.3").await;
        let retry = fail_install(&st, InstallFailure::Transient("network down".into())).await;
        assert!(retry, "a download failure must be retried");
        assert_eq!(
            marker(&st).await,
            (String::new(), String::new()),
            "keeping the marker would make the retry pass skip the release"
        );
        let status = st.update_status().await;
        assert_eq!(status.phase, UpdatePhase::Failed);
        assert!(status.transient);
        assert_eq!(status.error.as_deref(), Some("network down"));
    }

    #[tokio::test]
    async fn a_touched_failure_keeps_the_marker() {
        let st = fresh_state();
        set_marker(&st, "1.1.3", "1.1.3").await;
        let retry = fail_install(&st, InstallFailure::Touched("restart failed".into())).await;
        assert!(
            !retry,
            "re-installing a release that may already be applied is the loop the marker stops"
        );
        assert_eq!(
            marker(&st).await,
            ("1.1.3".to_string(), "1.1.3".to_string()),
            "the executable may already be the new one; the marker must survive"
        );
        assert!(!st.update_status().await.transient);
    }

    /// A checksum mismatch is not a network blip: no ten-minute retry, and the
    /// reason stays readable in the status instead of being re-downloaded.
    #[tokio::test]
    async fn a_checksum_mismatch_is_not_retried() {
        let st = fresh_state();
        set_marker(&st, "1.1.3", "1.1.3").await;
        let retry = fail_install(
            &st,
            InstallFailure::Permanent("Checksum mismatch for harness.exe".into()),
        )
        .await;
        assert!(!retry, "a wrong digest cannot heal by downloading it again");
        assert_eq!(
            marker(&st).await,
            (String::new(), String::new()),
            "the six-hour recheck may try again once a human fixes the release"
        );
        let status = st.update_status().await;
        assert_eq!(status.phase, UpdatePhase::Failed);
        assert!(!status.transient);
        assert_eq!(
            status.error.as_deref(),
            Some("Checksum mismatch for harness.exe")
        );
    }

    /// The updater's three categories land on the loop's three decisions.
    #[test]
    fn updater_errors_keep_their_category() {
        let transient: InstallFailure =
            updater::UpdateError::Transient("timeout".into()).into();
        let permanent: InstallFailure =
            updater::UpdateError::Permanent("bad digest".into()).into();
        let touched: InstallFailure = updater::UpdateError::Touched("swapped".into()).into();
        assert!(matches!(transient, InstallFailure::Transient(_)));
        assert!(matches!(permanent, InstallFailure::Permanent(_)));
        assert!(matches!(touched, InstallFailure::Touched(_)));
    }

    #[tokio::test]
    async fn an_invalid_pin_is_not_retried() {
        let st = fresh_state();
        // `check_pinned` rejects the pin before any network call, so this stays
        // offline while still exercising the real classification path.
        let retry = run_once(&st, "akagikay/Harness", "not/a/version", "1.0.0", true).await;
        assert!(!retry, "a malformed pin can never succeed on retry");
        let status = st.update_status().await;
        assert_eq!(status.phase, UpdatePhase::Failed);
        assert!(!status.transient);
        assert!(status
            .error
            .unwrap_or_default()
            .contains("Invalid update pin"));
    }

    #[test]
    fn only_one_install_owns_the_pipeline() {
        let first = begin_install().expect("the pipeline starts free");
        assert!(begin_install().is_none(), "a second install must be refused");
        drop(first);
        drop(begin_install().expect("the slot is released when the first install ends"));
    }
}