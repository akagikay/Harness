use async_trait::async_trait;
use serde_json::Value;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::sleep;

use crate::engine::context::{ChatMessage, ToolCall, ToolFunctionCall};
use crate::engine::events::HarnessEvent;
use super::{ModelAdapter, ModelTurnResult};

pub struct MockClient;

#[async_trait]
impl ModelAdapter for MockClient {
    async fn stream_completion(
        &self,
        messages: &[ChatMessage],
        _tools: &Value,
        event_tx: &mpsc::Sender<HarnessEvent>,
    ) -> Result<ModelTurnResult, String> {
        let has_tool_results = messages.iter().any(|m| m.role == "tool");

        if !has_tool_results {
            // Step 1: Simulate thinking and calling a tool.
            //
            // `bash` is called when it is actually registered, because it is the
            // one built-in tool that an operator can gate behind an approval
            // (`allow_privileged_shell` + `bash_policy: ask`). A mock that only
            // ever calls `sys_info` can never raise a `PermissionRequested`, which
            // meant the most safety-critical flow in the product - approve, deny,
            // always-allow, Stop mid-approval - had ZERO end-to-end coverage and
            // could not be exercised by a test or by an operator without a real
            // provider key. When bash is not registered, fall back to sys_info so
            // the default mock path is unchanged.
            // The tools schema is a bare JSON array of `{type, function:{name,...}}` entries
            // (`PluginRegistry::get_tools_schema_for_mode`), so look at the array
            // directly rather than a nested `tools` key.
            let tool_names: Vec<String> = _tools
                .as_array()
                .map(|tools| {
                    tools
                        .iter()
                        .filter_map(|t| {
                            t.get("function")
                                .and_then(|f| f.get("name"))
                                .and_then(|n| n.as_str())
                                .map(str::to_string)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let wants_shell = tool_names.iter().any(|n| n == "bash");
            let (tool_name, thought) = if wants_shell {
                (
                    "bash",
                    "Invoking 'bash' to verify the harness can drive a shell.\n",
                )
            } else {
                (
                    "sys_info",
                    "Invoking 'sys_info' to verify hardware specs and harness RSS memory footprint.\n",
                )
            };
            let thoughts = [
                "Analyzing user request and available workspace tools...\n",
                "DeepSeek Harness initialized in high-efficiency Rust runtime.\n",
                thought,
            ];

            for t in thoughts {
                let _ = event_tx.send(HarnessEvent::ThoughtDelta { delta: t.to_string() }).await;
                sleep(Duration::from_millis(40)).await;
            }

            let tool_call = ToolCall {
                id: "call_mock_1".into(),
                r#type: "function".into(),
                function: ToolFunctionCall {
                    name: tool_name.into(),
                    arguments: "{\"command\":\"echo mock\"}".into(),
                },
            };

            Ok(ModelTurnResult {
                content: None,
                reasoning_content: Some(thoughts.concat()),
                tool_calls: vec![tool_call],
                finish_reason: Some("tool_calls".into()),
                estimated_tokens: 120,
                ..Default::default()
            })
        } else {
            // Step 2: Tool result received -> stream final analysis
            let thoughts = [
                "Received system diagnostic information.\n",
                "Synthesizing final comprehensive report for user.\n",
            ];

            for t in thoughts {
                let _ = event_tx.send(HarnessEvent::ThoughtDelta { delta: t.to_string() }).await;
                sleep(Duration::from_millis(30)).await;
            }

            let response_chunks = [
                "### Harness - Execution Report\n\n",
                "The task executed successfully with the following highlights:\n\n",
                "- **Language & Architecture:** 100% Rust with zero-cost abstractions\n",
                "- **Resource Efficiency:** Zero runtime garbage collection, bounded memory buffers, HTTP compression\n",
                "- **Plugin System:** 'Everything is a Plugin' modular tool architecture matching DeepSeek Cordis\n",
                "- **Agent Loop:** Autonomous ReAct loop with self-correction on tool failures\n\n",
                "System diagnostics verified successfully.",
            ];

            for chunk in response_chunks {
                let _ = event_tx.send(HarnessEvent::MessageDelta { delta: chunk.to_string() }).await;
                sleep(Duration::from_millis(25)).await;
            }

            Ok(ModelTurnResult {
                content: Some(response_chunks.concat()),
                reasoning_content: Some(thoughts.concat()),
                tool_calls: vec![],
                finish_reason: Some("stop".into()),
                estimated_tokens: 280,
                ..Default::default()
            })
        }
    }
}
