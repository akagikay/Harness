use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::contract::{
    OutputContract, ToolContract, ToolFailureMode, ToolFieldSpec, ToolPermission,
};
use super::{SessionToolContext, ToolPlugin};
use crate::engine::events::HarnessEvent;

static MODE_SEQ: AtomicU64 = AtomicU64::new(1);

/// The most of a model-written reason the operator's card carries. The reason is
/// context, not a payload: one bounded line keeps the ask one line.
const MAX_REASON_CHARS: usize = 280;

/// Ask the operator to switch this session between Modify and normal mode.
///
/// The tool registers a waiter, emits the request, and BLOCKS until a human
/// answers (or the shared permission timeout fires) - exactly like a permission
/// prompt. The decision endpoint only resolves the waiter; the flag is applied
/// here, by the tool that knows the target, so there is one apply path.
pub struct RequestModeSwitchPlugin;

fn mode_name(modify: bool) -> &'static str {
    if modify {
        "modify"
    } else {
        "normal"
    }
}

fn bounded_reason(reason: &str) -> String {
    let trimmed = reason.trim();
    if trimmed.chars().count() <= MAX_REASON_CHARS {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(MAX_REASON_CHARS).collect();
    out.push('…');
    out
}

#[async_trait]
impl ToolPlugin for RequestModeSwitchPlugin {
    fn name(&self) -> &str {
        "request_mode_switch"
    }

    fn advertised_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "required": ["target_mode"],
            "properties": {
                "target_mode": {
                    "type": "string",
                    "enum": ["modify", "normal"],
                    "description": "Mode to switch to: 'modify' (tool management only) or 'normal' (full tool surface)."
                },
                "reason": {
                    "type": "string",
                    "description": "Why the switch is needed; shown to the operator (optional, bounded)."
                }
            }
        }))
    }

    fn description(&self) -> &str {
        "Request a switch between Modify mode (tool management only) and normal mode. The operator approves or denies; this call waits for the decision."
    }

    fn contract(&self) -> ToolContract {
        ToolContract {
            name: "request_mode_switch".to_string(),
            description: self.description().to_string(),
            category: "meta".to_string(),
            permission_level: ToolPermission::Meta,
            fields: vec![
                ToolFieldSpec::required_string(
                    "target_mode",
                    "Mode to switch to: modify or normal.",
                    "Use one of: modify, normal.",
                )
                .with_enum(["modify", "normal"])
                .non_empty(),
                ToolFieldSpec::optional_string(
                    "reason",
                    "Why the switch is needed; shown to the operator.",
                ),
            ],
            expected_output: OutputContract::new(
                "json",
                "The approved mode and a note that the tool surface changes on the next turn, or a named refusal.",
                r#"{"status":"approved","mode":"modify","note":"the tool surface changes on the next turn"}"#,
            ),
            failure_modes: vec![
                ToolFailureMode::new(
                    "missing_session_context",
                    "request_mode_switch called outside an active session with AppState",
                    "request_mode_switch requires an active session context.",
                    "Call request_mode_switch inside an active session turn.",
                ),
                ToolFailureMode::new(
                    "already_in_mode",
                    "the target mode is the session's current mode",
                    "The session is already in that mode.",
                    "Do not request a switch you are already in; continue the work instead.",
                ),
                ToolFailureMode::new(
                    "switch_pending",
                    "another mode switch request is already waiting for a decision",
                    "A mode switch request is already pending for this session.",
                    "Wait for the operator's decision on the pending request.",
                ),
                ToolFailureMode::new(
                    "switch_denied",
                    "the operator denied the request, or it timed out or was cancelled",
                    "The mode switch was not approved.",
                    "Continue in the current mode, or finish and explain why the switch was needed.",
                ),
            ],
            timeout_secs: 130,
            is_custom: false,
        }
    }

    async fn execute(&self, _args: Value, _sandbox: &Path) -> Result<String, String> {
        Err("request_mode_switch requires an active session context.".to_string())
    }

    async fn execute_with_context(
        &self,
        args: Value,
        _sandbox: &Path,
        ctx: Option<&SessionToolContext>,
    ) -> Result<String, String> {
        let ctx = ctx.ok_or_else(|| {
            "request_mode_switch requires an active session context.".to_string()
        })?;
        let state = ctx.state.as_ref().ok_or_else(|| {
            "request_mode_switch requires a live AppState.".to_string()
        })?;
        // The mode is session-level and the operator owns it: a worker asking
        // on behalf of the conversation it runs inside would be a second voice
        // for one decision, and its event would surface under another agent.
        if ctx.depth > 0 {
            return Err(
                "request_mode_switch is only available to the main agent; a subagent cannot change the session's mode."
                    .to_string(),
            );
        }
        let raw_target = args
            .get("target_mode")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Missing required 'target_mode' (modify or normal).".to_string())?;
        let target = raw_target.to_ascii_lowercase();
        if target != "modify" && target != "normal" {
            return Err(format!(
                "Unknown target_mode '{}'. Use 'modify' or 'normal'.",
                raw_target
            ));
        }
        let reason = bounded_reason(
            args.get("reason").and_then(|v| v.as_str()).unwrap_or(""),
        );

        let current_modify = state.session_modify_mode(&ctx.session_id).await.ok_or_else(
            || format!("Session '{}' is not loaded; cannot switch modes.", ctx.session_id),
        )?;
        let current = mode_name(current_modify);
        if target == current {
            return Err(format!(
                "Already in {} mode; no switch request was made.",
                current
            ));
        }
        if let Some(existing) = state.pending_mode_switch_for_session(&ctx.session_id).await {
            return Err(format!(
                "A mode switch request ({}) is already pending for this session; wait for the operator's decision.",
                existing
            ));
        }

        let event_tx = ctx.event_tx.as_ref().ok_or_else(|| {
            "request_mode_switch requires a live event stream.".to_string()
        })?;
        let seq = MODE_SEQ.fetch_add(1, Ordering::Relaxed);
        let request_id = format!("mode_{}_{}", ctx.session_id, seq);
        let (decision_tx, decision_rx) = tokio::sync::oneshot::channel();
        state
            .register_mode_switch(
                request_id.clone(),
                ctx.session_id.clone(),
                target.clone(),
                decision_tx,
            )
            .await?;

        let _ = event_tx
            .send(HarnessEvent::ModeSwitchRequested {
                request_id: request_id.clone(),
                session_id: ctx.session_id.clone(),
                target_mode: target.clone(),
                reason: reason.clone(),
                current_mode: current.to_string(),
            })
            .await;

        // Same wait shape as a permission prompt: Stop interrupts immediately,
        // a closed UI means nobody can answer, and the shared timeout bounds
        // the rest. A non-answer is never an approval.
        let decision = tokio::select! {
            _ = ctx.cancel_notify.notified() => {
                state.cancel_mode_switch(&request_id).await;
                let _ = event_tx.send(HarnessEvent::ModeSwitchDecided {
                    request_id: request_id.clone(),
                    approved: false,
                    applied_mode: String::new(),
                    reason: Some("cancelled".to_string()),
                    via: None,
                }).await;
                return Err("Mode switch cancelled: the turn was stopped.".to_string());
            }
            _ = event_tx.closed() => {
                state.cancel_mode_switch(&request_id).await;
                return Err("Mode switch cancelled: the UI is no longer connected.".to_string());
            }
            d = tokio::time::timeout(
                Duration::from_secs(crate::engine::loop_runner::PERMISSION_TIMEOUT_SECS),
                decision_rx,
            ) => d,
        };

        let approved = match decision {
            Ok(Ok(answer)) => answer.approved,
            // Timeout, or the waiter was dropped (session deleted).
            _ => {
                state.cancel_mode_switch(&request_id).await;
                let _ = event_tx.send(HarnessEvent::ModeSwitchDecided {
                    request_id: request_id.clone(),
                    approved: false,
                    applied_mode: String::new(),
                    reason: Some("timeout".to_string()),
                    via: None,
                }).await;
                return Err(
                    "Mode switch not answered in time; staying in the current mode."
                        .to_string(),
                );
            }
        };

        if !approved {
            let _ = event_tx.send(HarnessEvent::ModeSwitchDecided {
                request_id,
                approved: false,
                applied_mode: String::new(),
                reason: Some("denied".to_string()),
                via: None,
            }).await;
            return Err(format!(
                "The operator denied the switch to {} mode; continue in {} mode.",
                target, current
            ));
        }

        // Apply server-side, here: the decision endpoint resolves the waiter and
        // the tool that knows the target writes the flag.
        if !state
            .set_session_modify_mode(&ctx.session_id, target == "modify")
            .await
        {
            return Err(format!(
                "Session '{}' went away before the switch could be applied.",
                ctx.session_id
            ));
        }
        let _ = event_tx.send(HarnessEvent::ModeSwitchDecided {
            request_id,
            approved: true,
            applied_mode: target.clone(),
            reason: None,
            via: None,
        }).await;

        serde_json::to_string(&json!({
            "status": "approved",
            "mode": target,
            "note": "the tool surface changes on the NEXT turn",
        }))
        .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HarnessConfig;
    use crate::plugins::PluginRegistry;
    use crate::state::AppState;
    use std::sync::Arc;
    use tokio::sync::mpsc;

    async fn ctx_for(session_id: &str) -> (SessionToolContext, AppState, mpsc::Receiver<HarnessEvent>) {
        let cfg = HarnessConfig::default();
        let state = AppState::new(cfg.clone());
        state
            .create_session_with_options(
                session_id.to_string(),
                "mode".to_string(),
                "harness".to_string(),
                None,
                None,
                None,
                "idle",
            )
            .await;
        let (tx, rx) = mpsc::channel(32);
        let ctx = SessionToolContext {
            session_id: session_id.to_string(),
            agent_id: "coordinator".to_string(),
            parent_id: None,
            depth: 0,
            max_depth: 2,
            state: Some(state.clone()),
            swarm: None,
            event_tx: Some(tx),
            config: cfg.clone(),
            registry: PluginRegistry::new(&cfg),
            model: Arc::new(crate::models::mock_client::MockClient),
            cancel_notify: Arc::new(tokio::sync::Notify::new()),
            sandbox_roots: Vec::new(),
            pending_context_evictions: None,
        };
        (ctx, state, rx)
    }

    /// An already-in-mode request is a named error and registers nothing.
    #[tokio::test]
    async fn already_in_mode_is_refused_by_name() {
        let (ctx, state, _rx) = ctx_for("ses_mode_same").await;
        let err = RequestModeSwitchPlugin
            .execute_with_context(
                json!({"target_mode": "normal"}),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect_err("normal is the default mode");
        assert!(err.contains("Already in normal mode"), "{err}");
        assert!(
            state
                .pending_mode_switch_for_session("ses_mode_same")
                .await
                .is_none(),
            "a refused request must not register a waiter"
        );
    }

    /// A second request while one is pending is refused by name, and the first
    /// waiter is left alone.
    #[tokio::test]
    async fn a_second_pending_request_is_refused() {
        let (ctx, state, mut rx) = ctx_for("ses_mode_second").await;
        let ctx_clone = ctx.clone();
        let first = tokio::spawn(async move {
            RequestModeSwitchPlugin
                .execute_with_context(
                    json!({"target_mode": "modify", "reason": "tool work"}),
                    Path::new("."),
                    Some(&ctx_clone),
                )
                .await
        });
        // The request event is sent only after the waiter is registered.
        let requested = rx.recv().await.expect("a request event");
        let request_id = match requested {
            HarnessEvent::ModeSwitchRequested {
                request_id,
                target_mode,
                reason,
                current_mode,
                ..
            } => {
                assert_eq!(target_mode, "modify");
                assert_eq!(reason, "tool work");
                assert_eq!(current_mode, "normal");
                request_id
            }
            other => panic!("wrong event: {other:?}"),
        };

        let err = RequestModeSwitchPlugin
            .execute_with_context(
                json!({"target_mode": "modify"}),
                Path::new("."),
                Some(&ctx),
            )
            .await
            .expect_err("one pending switch per session");
        assert!(err.contains("already pending"), "{err}");

        // Approve the first: the flag flips and the tool reports the next turn.
        assert!(state.resolve_mode_switch(&request_id, true).await);
        let out = first.await.expect("join").expect("approved");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["mode"], "modify");
        assert!(v["note"].as_str().unwrap().contains("NEXT turn"));
        assert_eq!(state.session_modify_mode("ses_mode_second").await, Some(true));

        // Decided event follows with the applied mode, and the waiter is gone.
        let mut decided = None;
        while let Some(ev) = rx.recv().await {
            if let HarnessEvent::ModeSwitchDecided { approved, applied_mode, .. } = ev {
                decided = Some((approved, applied_mode));
                break;
            }
        }
        assert_eq!(decided, Some((true, "modify".to_string())));
        assert!(state.pending_mode_switch_for_session("ses_mode_second").await.is_none());
    }

    /// A denied request returns a named refusal and leaves no waiter behind.
    #[tokio::test]
    async fn deny_returns_a_refusal_and_cleans_the_waiter() {
        let (ctx, state, mut rx) = ctx_for("ses_mode_deny").await;
        let ctx_clone = ctx.clone();
        let run = tokio::spawn(async move {
            RequestModeSwitchPlugin
                .execute_with_context(json!({"target_mode": "modify"}), Path::new("."), Some(&ctx_clone))
                .await
        });
        let request_id = match rx.recv().await.expect("request event") {
            HarnessEvent::ModeSwitchRequested { request_id, .. } => request_id,
            other => panic!("wrong event: {other:?}"),
        };
        assert!(state.resolve_mode_switch(&request_id, false).await);
        let err = run.await.expect("join").expect_err("denied");
        assert!(err.contains("denied"), "{err}");
        assert_eq!(state.session_modify_mode("ses_mode_deny").await, Some(false));
        assert!(state.pending_mode_switch_for_session("ses_mode_deny").await.is_none());
    }

    /// A stop short-circuits the wait (the 120s timeout is not injectable, so
    /// the cancel path stands in for it) and drops the waiter.
    #[tokio::test]
    async fn cancel_cleans_up_the_waiter() {
        let (ctx, state, mut rx) = ctx_for("ses_mode_cancel").await;
        let cancel = ctx.cancel_notify.clone();
        let ctx_clone = ctx.clone();
        let run = tokio::spawn(async move {
            RequestModeSwitchPlugin
                .execute_with_context(json!({"target_mode": "modify"}), Path::new("."), Some(&ctx_clone))
                .await
        });
        match rx.recv().await.expect("request event") {
            HarnessEvent::ModeSwitchRequested { request_id, .. } => {
                assert_eq!(
                    state.mode_switch_session_for(&request_id).await.as_deref(),
                    Some("ses_mode_cancel")
                );
            }
            other => panic!("wrong event: {other:?}"),
        }
        cancel.notify_one();
        let err = run.await.expect("join").expect_err("cancelled");
        assert!(err.contains("cancelled"), "{err}");
        assert!(state.pending_mode_switch_for_session("ses_mode_cancel").await.is_none());
    }

    /// Plain `execute()` has no session, so it must say so instead of pretending.
    #[tokio::test]
    async fn plain_execute_is_a_named_error() {
        let err = RequestModeSwitchPlugin
            .execute(json!({"target_mode": "modify"}), Path::new("."))
            .await
            .expect_err("no context");
        assert!(err.contains("session context"), "{err}");
    }
}
