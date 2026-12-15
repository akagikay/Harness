use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum HarnessEvent {
    SessionStarted {
        session_id: String,
        task: String,
    },
    IterationStep {
        step: usize,
        max_steps: usize,
    },
    ThoughtDelta {
        delta: String,
    },
    MessageDelta {
        delta: String,
    },
    PermissionRequested {
        perm_id: String,
        session_id: String,
        tool: String,
        description: String,
        args: serde_json::Value,
        /// The subagent asking, when the prompt comes from a background worker
        /// rather than the main agent. Six workers asking at once were all
        /// indistinguishable ("the agent"), so the card could not say which one
        /// would stall. Optional and skipped when absent: sessions replayed
        /// from before these fields existed still deserialize.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_role: Option<String>,
    },
    PermissionDecided {
        perm_id: String,
        tool: String,
        approved: bool,
        /// Whether the decision was "approve & always allow", so a REPLAYED prompt
        /// renders the same way the live one did. Round-10 UX P2-8: the client
        /// passed `alwaysAllow=false` unconditionally, so a replayed always-allow
        /// approval read "Approved" instead of "Approved - always allowed".
        #[serde(default)]
        always_allow: bool,
        /// Why it was not approved: "timeout" (no answer within 120s), "stopped"
        /// (the user stopped the turn), or None for a plain denial. A timeout or a
        /// stop is NOT a denial, and telling the user they denied something they
        /// never saw is a lie that costs them trust in every other prompt.
        #[serde(default)]
        reason: Option<String>,
    },
    /// The model is streaming a tool call and its name is already known, before
    /// the call is complete enough to run. The transcript uses this to name
    /// what the model is writing ("Writing edit_file"), which used to be a
    /// silent window between the answer starting and a finished card.
    ToolCallWriting {
        tool: String,
    },
    ToolCallStarted {
        call_id: String,
        tool: String,
        args: serde_json::Value,
    },
    ToolCallFinished {
        call_id: String,
        tool: String,
        success: bool,
        output: String,
        duration_ms: u64,
        truncated: bool,
    },
    MetricsUpdate {
        rss_memory_mb: f64,
        cpu_usage_pct: f32,
        total_tokens_est: usize,
        elapsed_secs: f64,
        tool_invocations: usize,
    },
    TokenUsageUpdate {
        current_context_tokens: usize,
        max_context_tokens: usize,
        prompt_tokens: usize,
        completion_tokens: usize,
        total_tokens: usize,
        cached_tokens: usize,
        cache_hit_rate_pct: f32,
        estimated_cost_usd: f64,
    },
    Warning {
        message: String,
    },
    Error {
        message: String,
        fatal: bool,
    },
    SessionCompleted {
        session_id: String,
        final_answer: String,
        total_steps: usize,
        duration_secs: f64,
    },
    SubagentSpawned {
        subagent_id: String,
        role: String,
        task: String,
        parent_id: Option<String>,
    },
    SubagentUpdate {
        subagent_id: String,
        role: String,
        status: String,
        delta_kind: String,
        content: String,
    },
    SubagentCompleted {
        subagent_id: String,
        role: String,
        success: bool,
        summary: String,
        duration_secs: f64,
    },
    SwarmBoardMessage {
        seq: usize,
        sender: String,
        target: Option<String>,
        content: String,
        timestamp: String,
    },
    ArtifactCreated {
        id: String,
        title: String,
        kind: String,
        path: String,
        preview: String,
    },
    BrowserSnapshot {
        url: String,
        title: String,
        screenshot_url: Option<String>,
        console_errors: Vec<String>,
        dom_summary: String,
    },
    UserMessage {
        turn_id: usize,
        content: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<crate::engine::context::ChatAttachment>,
        timestamp: String,
    },
    SystemCommand {
        turn_id: usize,
        command: String,
        args: String,
        icon: String,
        label: String,
        timestamp: String,
    },
    PromptQueued {
        queue_id: String,
        content: String,
        position: usize,
    },
    PromptDequeued {
        queue_id: String,
        content: String,
        mode: String,
    },
    QueueUpdated {
        queue: Vec<serde_json::Value>,
    },
    SteeringApplied {
        content: String,
    },
    MemoryCompacted {
        before_tokens: usize,
        after_tokens: usize,
        messages_folded: usize,
        reason: String,
    },
    ToolRetryScheduled {
        call_id: String,
        tool: String,
        attempt: usize,
        max_attempts: usize,
        reason: String,
    },
    /// Progress for the post-answer Swarm Guard wait. The loop can sit there
    /// for 24 x 25 s after the answer already looks finished; one event per
    /// wait slice keeps the transcript moving ("Waiting for swarm workers
    /// (3 running, 42s)"). `active: 0` is the final slice and clears the
    /// row; `elapsed_secs` spans every slice of the current guard, not just
    /// the last one.
    SwarmWaiting {
        active: usize,
        finished: usize,
        elapsed_secs: u64,
    },
    /// A memory fold is about to run, or ran without folding anything.
    /// `active: true` opens the "Compacting context…" state; the fold's own
    /// `MemoryCompacted` closes it, and `active: false` closes a no-op so the
    /// row never claims work that did not happen.
    CompactionPhase {
        active: bool,
        /// Conversation plus tool-schema estimate when the fold was
        /// announced; 0 on the closing event.
        estimated_tokens: usize,
    },
    /// The model request failed transiently and the loop is backing off
    /// before the next attempt. The `Warning` beside it says why; this event
    /// is the in-progress state, carrying the numbers a row needs to count
    /// down instead of parsing the prose.
    ModelRetryScheduled {
        /// 1-based number of the attempt about to start.
        attempt: usize,
        max_attempts: usize,
        delay_ms: u64,
        reason: String,
    },
    /// The agent asked to change the session's mode; a human must decide.
    /// The card names the target and the (bounded) reason, and the request id
    /// is what a decision and later replay match on.
    ModeSwitchRequested {
        request_id: String,
        session_id: String,
        /// "modify" or "normal".
        target_mode: String,
        #[serde(default)]
        reason: String,
        /// The mode the session was in when the request was made.
        current_mode: String,
    },
    /// A mode switch was answered - by a human, by the operator toggle, or by
    /// a timeout/cancel. `applied_mode` is empty when nothing was applied.
    ModeSwitchDecided {
        request_id: String,
        approved: bool,
        #[serde(default)]
        applied_mode: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// "operator" for the direct toggle, absent for an agent request.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::HarnessEvent;

    /// Replayed sessions and stored history predate the subagent fields, so
    /// their absence must deserialize to `None`; and a main-agent prompt must
    /// not grow empty keys on the wire.
    #[test]
    fn permission_requested_subagent_fields_are_optional() {
        let old = r#"{"type":"PermissionRequested","data":{"perm_id":"p1","session_id":"s1","tool":"bash","description":"run","args":{}}}"#;
        match serde_json::from_str::<HarnessEvent>(old).expect("old payload must still deserialize")
        {
            HarnessEvent::PermissionRequested {
                subagent_id,
                subagent_role,
                ..
            } => {
                assert!(subagent_id.is_none());
                assert!(subagent_role.is_none());
            }
            other => panic!("wrong variant: {other:?}"),
        }

        let worker = HarnessEvent::PermissionRequested {
            perm_id: "p2".into(),
            session_id: "s1".into(),
            tool: "bash".into(),
            description: "run".into(),
            args: serde_json::json!({}),
            subagent_id: Some("sub_verifier_1".into()),
            subagent_role: Some("verifier".into()),
        };
        let json = serde_json::to_string(&worker).unwrap();
        assert!(json.contains("\"subagent_id\":\"sub_verifier_1\""), "{json}");
        match serde_json::from_str::<HarnessEvent>(&json).unwrap() {
            HarnessEvent::PermissionRequested {
                subagent_id,
                subagent_role,
                ..
            } => {
                assert_eq!(subagent_id.as_deref(), Some("sub_verifier_1"));
                assert_eq!(subagent_role.as_deref(), Some("verifier"));
            }
            other => panic!("wrong variant: {other:?}"),
        }

        let main = HarnessEvent::PermissionRequested {
            perm_id: "p3".into(),
            session_id: "s1".into(),
            tool: "bash".into(),
            description: "run".into(),
            args: serde_json::json!({}),
            subagent_id: None,
            subagent_role: None,
        };
        let json = serde_json::to_string(&main).unwrap();
        assert!(
            !json.contains("subagent_id"),
            "None must be skipped on the wire: {json}"
        );
    }
}
