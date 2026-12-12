use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use crate::config::HarnessConfig;
use crate::engine::context::{format_attachments_as_text, ChatMessage, ToolCall, ToolFunctionCall};
use crate::engine::events::HarnessEvent;
use super::capabilities::{infer_model_modalities, resolve_effective_reasoning, EffectiveReasoningAction};
use super::{ModelAdapter, ModelTurnResult};

/// The longest single SSE line the parser will hold before giving up.
///
/// A well-formed provider sends short JSON lines. This is generous enough for
/// a huge tool-call argument blob, and small enough that a broken or hostile
/// provider cannot OOM the process by streaming one endless line.
const MAX_SSE_LINE_BYTES: usize = 8 * 1024 * 1024;

/// Prefix on the error a stream read failure carries once deltas were already
/// delivered to the transcript.
///
/// A retry after that point is not a retry: the next attempt re-streams the
/// whole answer into the same bubble and the same history entry, so the
/// operator sees the prefix two to six times. The runner checks this marker
/// and fails the call honestly instead.
pub(crate) const PARTIAL_STREAM_ERROR: &str = "Stream read error after partial output: ";

/// Whether `err` came from a stream that failed after it had already emitted.
pub fn is_partial_stream_error(err: &str) -> bool {
    err.starts_with(PARTIAL_STREAM_ERROR)
}

tokio::task_local! {
    /// The instant by which the CURRENT model call must be finished.
    ///
    /// Set by the runner around `stream_completion` so the client's retry
    /// sleeps and the runner's own backoffs share ONE budget: each layer
    /// retrying on its own multiplied into minutes on a persistent 429,
    /// contradicting the "tens of seconds" contract. Unset means unbounded
    /// (direct callers and tests).
    pub static MODEL_CALL_DEADLINE_AT: Instant;
}

/// Serialize internal `ChatMessage` items to OpenAI Chat Completions JSON,
/// emitting multimodal `content` arrays when images/video/audio are attached on supported models.
///
/// `reasoning_content` is deliberately NOT serialized. It stays on the stored
/// message so the transcript can show it, but every past reasoning trace
/// re-sent is billed again on every later request - unbounded and compounding -
/// and some OpenAI-compatible providers reject the unknown field outright.
pub fn build_openai_api_messages(model_id: &str, messages: &[ChatMessage]) -> Vec<Value> {
    let modalities = infer_model_modalities(model_id, None);
    let mut out = Vec::with_capacity(messages.len());

    for msg in messages {
        if msg.attachments.is_empty() {
            let mut obj = serde_json::Map::new();
            obj.insert("role".into(), json!(msg.role));
            if let Some(ref c) = msg.content {
                obj.insert("content".into(), json!(c));
            }
            if let Some(ref tc) = msg.tool_calls {
                obj.insert("tool_calls".into(), json!(tc));
            }
            if let Some(ref id) = msg.tool_call_id {
                obj.insert("tool_call_id".into(), json!(id));
            }
            out.push(Value::Object(obj));
            continue;
        }

        let mut text_parts = Vec::new();
        if let Some(ref c) = msg.content {
            if !c.trim().is_empty() {
                text_parts.push(c.clone());
            }
        }
        let attached_txt = format_attachments_as_text(&msg.attachments, false);
        if !attached_txt.is_empty() {
            text_parts.push(attached_txt);
        }

        let mut media_parts: Vec<Value> = Vec::new();
        for att in &msg.attachments {
            if att.text_content.is_some() {
                continue;
            }
            let kind = att.kind.to_ascii_lowercase();
            let has_data = att.data_url.as_deref().is_some_and(|u| !u.is_empty());
            if kind == "image" && modalities.vision && has_data {
                if let Some(ref url) = att.data_url {
                    media_parts.push(json!({
                        "type": "image_url",
                        "image_url": { "url": url }
                    }));
                }
            } else if kind == "video" && modalities.video && has_data {
                if let Some(ref url) = att.data_url {
                    media_parts.push(json!({
                        "type": "video_url",
                        "video_url": { "url": url }
                    }));
                }
            } else if kind == "audio" && modalities.audio && has_data {
                if let Some(ref url) = att.data_url {
                    if let Some((meta, b64)) = url.split_once(";base64,") {
                        let fmt = meta
                            .strip_prefix("data:audio/")
                            .unwrap_or("mp3")
                            .split(';')
                            .next()
                            .unwrap_or("mp3");
                        media_parts.push(json!({
                            "type": "input_audio",
                            "input_audio": { "data": b64, "format": fmt }
                        }));
                    }
                }
            } else if att.mime_type == "application/pdf" && modalities.pdf && has_data {
                if let Some(ref url) = att.data_url {
                    media_parts.push(json!({
                        "type": "file",
                        "file": { "filename": att.name, "file_data": url }
                    }));
                }
            } else {
                text_parts.push(format!(
                    "[Attachment omitted: {} ({}, {} bytes) — active model {} lacks native {} input]",
                    att.name, att.mime_type, att.size_bytes, model_id, kind
                ));
            }
        }

        let merged_text = text_parts.join("\n\n");
        let content_val = if media_parts.is_empty() {
            json!(merged_text)
        } else {
            let mut arr = Vec::with_capacity(media_parts.len() + 1);
            if !merged_text.trim().is_empty() {
                arr.push(json!({ "type": "text", "text": merged_text }));
            }
            arr.extend(media_parts);
            Value::Array(arr)
        };

        let mut msg_obj = serde_json::Map::new();
        msg_obj.insert("role".into(), json!(msg.role));
        msg_obj.insert("content".into(), content_val);
        if let Some(ref tc) = msg.tool_calls {
            msg_obj.insert("tool_calls".into(), json!(tc));
        }
        if let Some(ref id) = msg.tool_call_id {
            msg_obj.insert("tool_call_id".into(), json!(id));
        }
        out.push(Value::Object(msg_obj));
    }

    out
}

fn shared_http_client() -> reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(30))
                .read_timeout(Duration::from_secs(120))
                .pool_max_idle_per_host(8)
                .tcp_keepalive(Duration::from_secs(60))
                .build()
                .unwrap_or_default()
        })
        .clone()
}

pub struct OpenAiClient {
    client: reqwest::Client,
    config: HarnessConfig,
}

impl OpenAiClient {
    pub fn new(config: HarnessConfig) -> Self {
        Self {
            client: shared_http_client(),
            config,
        }
    }

    fn endpoint_url(&self) -> String {
        let base = self.config.api_base.trim_end_matches('/');
        if base.ends_with("/chat/completions") {
            base.to_string()
        } else {
            format!("{}/chat/completions", base)
        }
    }
}

#[async_trait]
impl ModelAdapter for OpenAiClient {
    async fn stream_completion(
        &self,
        messages: &[ChatMessage],
        tools: &Value,
        event_tx: &mpsc::Sender<HarnessEvent>,
    ) -> Result<ModelTurnResult, String> {
        // Fail with an actionable message instead of sending an unauthenticated
        // request that comes back as a bare upstream 401.
        let base = self.config.api_base.trim();
        // Recorded so a crash dump can say what the harness was asking the
        // model for, and with which model, rather than only where it died.
        crate::crash_report::note_event(format!(
            "model call: {} msgs={} tools={}",
            if self.config.model.trim().is_empty() { "(no model)" } else { self.config.model.trim() },
            messages.len(),
            tools.as_array().map(|a| a.len()).unwrap_or(0)
        ));
        let is_local = crate::config::is_local_provider_endpoint(base);
        let key = self.config.api_key.trim();
        if base.is_empty() {
            return Err(
                "No model provider configured — add one in Settings → Providers.".to_string(),
            );
        }
        if key.is_empty() && !is_local {
            return Err(format!(
                "No API key for provider '{}'. Add one in Settings → Providers.",
                if self.config.provider.is_empty() {
                    base
                } else {
                    &self.config.provider
                }
            ));
        }
        if key == crate::secret_redaction::SECRET_REDACTED {
            return Err(
                "The stored API key was not sent with this request — re-enter it in \
                 Settings → Providers."
                    .to_string(),
            );
        }

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if !self.config.api_key.is_empty() {
            let auth_val = format!("Bearer {}", self.config.api_key);
            match HeaderValue::from_str(&auth_val) {
                Ok(hv) => {
                    headers.insert(AUTHORIZATION, hv);
                }
                Err(_) => {
                    return Err(
                        "API key contains non-visible-ASCII characters; cannot build Authorization header."
                            .to_string(),
                    );
                }
            }
        }

        let api_messages = build_openai_api_messages(&self.config.model, messages);
        let mut payload = json!({
            "model": self.config.model,
            "messages": api_messages,
            "stream": true,
            "temperature": self.config.temperature,
            "stream_options": { "include_usage": true },
        });

        // Model-capability-aware thinking / reasoning effort control
        let model_lower = self.config.model.to_lowercase();
        let base_lower = self.config.api_base.to_lowercase();

        match resolve_effective_reasoning(&self.config.model, &self.config.reasoning_effort, None) {
            EffectiveReasoningAction::Omit => {}
            EffectiveReasoningAction::Disable => {
                if model_lower.contains("claude") || base_lower.contains("anthropic") {
                    payload["thinking"] = json!({ "type": "disabled" });
                } else if model_lower.contains("gemini") {
                    payload["thinking_config"] = json!({ "thinking_budget": 0 });
                } else {
                    payload["reasoning_effort"] = json!("none");
                }
            }
            EffectiveReasoningAction::Effort(eff) => {
                if model_lower.contains("claude") || base_lower.contains("anthropic") {
                    let budget = match eff.as_str() {
                        "high" => 16384,
                        "medium" => 8192,
                        "low" => 2048,
                        "minimal" => 1024,
                        val => val.parse::<u64>().unwrap_or(4096),
                    };
                    payload["thinking"] = json!({ "type": "enabled", "budget_tokens": budget });
                } else if model_lower.contains("gemini") {
                    let budget = match eff.as_str() {
                        "high" => 8192,
                        "medium" => 4096,
                        "low" => 1024,
                        "minimal" => 512,
                        val => val.parse::<u64>().unwrap_or(2048),
                    };
                    payload["thinking_config"] = json!({ "thinking_budget": budget });
                } else {
                    payload["reasoning_effort"] = json!(eff);
                }
            }
        }

        if let Some(tool_arr) = tools.as_array() {
            if !tool_arr.is_empty() {
                payload["tools"] = tools.clone();
            }
        }

        let url = self.endpoint_url();
        const PRE_STREAM_RETRY_BACKOFF: Duration = Duration::from_millis(1200);
        const MAX_RATE_LIMIT_RETRIES: u32 = 3;
        let mut retry_attempts: u32 = 0;

        loop {
            if event_tx.is_closed() {
                return Err("Stream cancelled: event receiver dropped".to_string());
            }

            let mut res = match self.client.post(&url)
                .headers(headers.clone())
                .json(&payload)
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    if retry_attempts == 0 {
                        retry_attempts += 1;
                        sleep_with_cancel(PRE_STREAM_RETRY_BACKOFF, event_tx).await?;
                        continue;
                    }
                    return Err(format!("HTTP request error to {}: {}", url, e));
                }
            };

            // Fallback retry if the model endpoint rejected thinking or stream_options parameters
            if res.status().as_u16() == 400 && (payload.get("reasoning_effort").is_some() || payload.get("thinking").is_some() || payload.get("thinking_config").is_some() || payload.get("stream_options").is_some()) {
                let err_body = res.text().await.unwrap_or_default();
                if err_body.contains("reasoning_effort") || err_body.contains("thinking") || err_body.contains("stream_options") || err_body.contains("Extra inputs") || err_body.contains("unexpected") || err_body.contains("Additional properties") {
                    if let Some(obj) = payload.as_object_mut() {
                        obj.remove("reasoning_effort");
                        obj.remove("thinking");
                        obj.remove("thinking_config");
                        obj.remove("stream_options");
                    }
                    res = match self.client.post(&url)
                        .headers(headers.clone())
                        .json(&payload)
                        .send()
                        .await
                    {
                        Ok(r) => r,
                        Err(e) => {
                            if retry_attempts == 0 {
                                retry_attempts += 1;
                                sleep_with_cancel(PRE_STREAM_RETRY_BACKOFF, event_tx).await?;
                                continue;
                            }
                            return Err(format!("HTTP request error to {}: {}", url, e));
                        }
                    };
                } else {
                    return Err(format!("Model API error (status 400): {}", err_body));
                }
            }

            if !res.status().is_success() {
                let status = res.status();
                let status_code = status.as_u16();
                let retry_delay = compute_transient_retry_delay(res.headers(), status_code, retry_attempts);
                let err_body = res.text().await.unwrap_or_default();
                let allow_retry = (status_code == 429 && retry_attempts < MAX_RATE_LIMIT_RETRIES)
                    || (retry_attempts == 0 && is_transient_status(status_code));
                if allow_retry {
                    retry_attempts += 1;
                    sleep_with_cancel(retry_delay, event_tx).await?;
                    continue;
                }
                return Err(format!("Model API error (status {}): {}", status, err_body));
            }

            let mut stream = res.bytes_stream();
            let mut full_content = String::new();
            let mut full_reasoning = String::new();
            let mut tool_calls_builder: HashMap<usize, (String, String, String)> = HashMap::new(); // index -> (id, name, args)
            let mut tool_call_index_by_id: HashMap<String, usize> = HashMap::new();
            let mut next_tool_call_index = 0usize;
            let mut last_tool_call_index = 0usize;
            let mut finish_reason: Option<String> = None;
            let mut raw_buffer = SseLineBuffer::new();
            let mut is_done = false;
            let mut in_think_tag = false;
            let mut prompt_tokens = 0usize;
            let mut completion_tokens = 0usize;
            let mut cached_tokens = 0usize;
            let mut emitted_any = false;
            let mut retry_pre_stream = false;
            // Set once the stream has ended and its final, newline-less
            // remainder has been fed through the parser. Prevents the
            // synthesized newline from being processed twice.
            let mut flushed_tail = false;

            loop {
                let chunk = match stream.next().await {
                    Some(Ok(c)) => Some(c),
                    Some(Err(e)) => {
                        if !emitted_any && retry_attempts == 0 {
                            retry_attempts += 1;
                            retry_pre_stream = true;
                            break;
                        }
                        if emitted_any {
                            return Err(format!("{}{}", PARTIAL_STREAM_ERROR, e));
                        }
                        return Err(format!("Stream read error: {}", e));
                    }
                    None => None,
                };
                match chunk {
                    Some(chunk) => raw_buffer.push(&chunk),
                    None => {
                        // A provider may close the stream without a final
                        // newline (and without `[DONE]`). Feed the remainder
                        // through the SAME parser by giving it the newline it
                        // never sent: the reduced second parser that used to
                        // handle this dropped tool calls and leaked think tags.
                        if flushed_tail || retry_pre_stream || is_done || raw_buffer.tail().is_empty() {
                            break;
                        }
                        flushed_tail = true;
                        raw_buffer.push(b"\n");
                    }
                }

                while let Some(line) = raw_buffer.next_line() {
                    let trimmed = line.trim();

                    if trimmed.is_empty() || trimmed.starts_with(':') {
                        continue;
                    }

                    if let Some(data) = trimmed.strip_prefix("data:") {
                        let data = data.trim_start();
                        if data == "[DONE]" {
                            is_done = true;
                            break;
                        }

                        if let Ok(val) = serde_json::from_str::<Value>(data) {
                            // Parse usage details if returned in stream (OpenAI, DeepSeek, Anthropic proxies)
                            if let Some(usage) = val.get("usage") {
                                if let Some(pt) = usage
                                    .get("prompt_tokens")
                                    .or_else(|| usage.get("input_tokens"))
                                    .and_then(|v| v.as_u64())
                                {
                                    prompt_tokens = pt as usize;
                                }
                                if let Some(ct) = usage
                                    .get("completion_tokens")
                                    .or_else(|| usage.get("output_tokens"))
                                    .and_then(|v| v.as_u64())
                                {
                                    completion_tokens = ct as usize;
                                }
                                let parsed_cached = usage
                                    .get("prompt_tokens_details")
                                    .and_then(|d| d.get("cached_tokens"))
                                    .and_then(|v| v.as_u64())
                                    .or_else(|| {
                                        usage
                                            .get("input_tokens_details")
                                            .and_then(|d| d.get("cached_tokens"))
                                            .and_then(|v| v.as_u64())
                                    })
                                    .or_else(|| {
                                        usage
                                            .get("prompt_cache_hit_tokens")
                                            .and_then(|v| v.as_u64())
                                    })
                                    .or_else(|| {
                                        usage
                                            .get("cache_read_input_tokens")
                                            .and_then(|v| v.as_u64())
                                    });
                                if let Some(cached) = parsed_cached {
                                    cached_tokens = cached_tokens.max(cached as usize);
                                }
                            }

                            if let Some(choices) = val.get("choices").and_then(|c| c.as_array()) {
                                if let Some(first) = choices.first() {
                                    if let Some(fr) = first.get("finish_reason").and_then(|r| r.as_str()) {
                                        finish_reason = Some(fr.to_string());
                                    }

                                    if let Some(delta) = first.get("delta") {
                                        // 1. Explicit reasoning fields (DeepSeek, NVIDIA, Groq, OpenRouter, Gemini)
                                        let explicit_reasoning = delta.get("reasoning_content")
                                            .or_else(|| delta.get("reasoning"))
                                            .or_else(|| delta.get("thought"))
                                            .and_then(|r| r.as_str());

                                        if let Some(reasoning) = explicit_reasoning {
                                            if !reasoning.is_empty() {
                                                emitted_any = true;
                                                full_reasoning.push_str(reasoning);
                                                let _ = event_tx.send(HarnessEvent::ThoughtDelta {
                                                    delta: reasoning.to_string(),
                                                }).await;
                                            }
                                        }

                                        // 2. Standard content stream with dynamic <think> tag extraction
                                        if let Some(content) = delta.get("content").and_then(|c| c.as_str()) {
                                            if !content.is_empty() {
                                                let mut remaining = content;
                                                while !remaining.is_empty() {
                                                    if in_think_tag {
                                                        if let Some(end_idx) = remaining.find("</think>") {
                                                            let think_part = &remaining[..end_idx];
                                                            if !think_part.is_empty() {
                                                                emitted_any = true;
                                                                full_reasoning.push_str(think_part);
                                                                let _ = event_tx.send(HarnessEvent::ThoughtDelta {
                                                                    delta: think_part.to_string(),
                                                                }).await;
                                                            }
                                                            in_think_tag = false;
                                                            remaining = &remaining[end_idx + 8..];
                                                        } else {
                                                            emitted_any = true;
                                                            full_reasoning.push_str(remaining);
                                                            let _ = event_tx.send(HarnessEvent::ThoughtDelta {
                                                                delta: remaining.to_string(),
                                                            }).await;
                                                            break;
                                                        }
                                                    } else if let Some(start_idx) = remaining.find("<think>") {
                                                        let normal_part = &remaining[..start_idx];
                                                        if !normal_part.is_empty() {
                                                            emitted_any = true;
                                                            full_content.push_str(normal_part);
                                                            let _ = event_tx.send(HarnessEvent::MessageDelta {
                                                                delta: normal_part.to_string(),
                                                            }).await;
                                                        }
                                                        in_think_tag = true;
                                                        remaining = &remaining[start_idx + 7..];
                                                    } else {
                                                        emitted_any = true;
                                                        full_content.push_str(remaining);
                                                        let _ = event_tx.send(HarnessEvent::MessageDelta {
                                                            delta: remaining.to_string(),
                                                        }).await;
                                                        break;
                                                    }
                                                }
                                            }
                                        }

                                        // 3. Tool calls stream
                                        if let Some(tc_array) = delta.get("tool_calls").and_then(|t| t.as_array()) {
                                            for tc in tc_array {
                                                emitted_any = true;
                                                let explicit_index = tc
                                                    .get("index")
                                                    .and_then(|i| i.as_u64())
                                                    .map(|i| i as usize);
                                                let id = tc
                                                    .get("id")
                                                    .and_then(|s| s.as_str())
                                                    .filter(|s| !s.is_empty());
                                                // `index` is what the OpenAI schema says identifies a
                                                // parallel call, but some providers omit it. Defaulting
                                                // it to 0 merged every parallel call into one entry and
                                                // concatenated their arguments into invalid JSON, so
                                                // when it is absent the id is the key: a new id gets a
                                                // fresh slot, a repeated id continues its own call.
                                                let idx = match explicit_index {
                                                    Some(i) => i,
                                                    None => match id {
                                                        Some(id) => {
                                                            if let Some(&i) =
                                                                tool_call_index_by_id.get(id)
                                                            {
                                                                i
                                                            } else {
                                                                let i = next_tool_call_index;
                                                                next_tool_call_index += 1;
                                                                tool_call_index_by_id
                                                                    .insert(id.to_string(), i);
                                                                i
                                                            }
                                                        }
                                                        // Neither index nor id: a fragment of the
                                                        // call that was touched last.
                                                        None => last_tool_call_index,
                                                    },
                                                };
                                                if let Some(id) = id {
                                                    tool_call_index_by_id
                                                        .entry(id.to_string())
                                                        .or_insert(idx);
                                                }
                                                if explicit_index.is_some() {
                                                    next_tool_call_index =
                                                        next_tool_call_index.max(idx + 1);
                                                }
                                                last_tool_call_index = idx;
                                                let entry = tool_calls_builder.entry(idx).or_insert_with(|| (
                                                    String::new(),
                                                    String::new(),
                                                    String::new()
                                                ));

                                                if let Some(id) = tc.get("id").and_then(|s| s.as_str()) {
                                                    if entry.0.is_empty() {
                                                        entry.0.push_str(id);
                                                    }
                                                }

                                                if let Some(func) = tc.get("function") {
                                                    if let Some(name) = func.get("name").and_then(|n| n.as_str()) {
                                                        if entry.1.is_empty() {
                                                            entry.1.push_str(name);
                                                            // The name is known but the arguments are still
                                                            // streaming, so the call cannot run yet. Say what
                                                            // the model is writing rather than leaving the
                                                            // transcript silent until the call is complete.
                                                            let _ = event_tx
                                                                .send(HarnessEvent::ToolCallWriting {
                                                                    tool: name.to_string(),
                                                                })
                                                                .await;
                                                        }
                                                    }
                                                    if let Some(args_val) = func.get("arguments") {
                                                        if let Some(args_str) = args_val.as_str() {
                                                            entry.2.push_str(args_str);
                                                        } else if !args_val.is_null() {
                                                            entry.2.push_str(&args_val.to_string());
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                raw_buffer.compact();

                // A line that never ends is not a line: the provider is
                // broken or hostile, and holding it would be an OOM with
                // extra steps. Fail with a named limit instead.
                if raw_buffer.is_overflowed() {
                    return Err(format!(
                        "Stream protocol error: one SSE line exceeded {} MiB without a newline; closing the stream.",
                        MAX_SSE_LINE_BYTES / (1024 * 1024)
                    ));
                }

                if is_done {
                    break;
                }
            }

            if retry_pre_stream {
                sleep_with_cancel(PRE_STREAM_RETRY_BACKOFF, event_tx).await?;
                continue;
            }

            // Convert accumulated tool calls
            let mut sorted_indices: Vec<usize> = tool_calls_builder.keys().cloned().collect();
            sorted_indices.sort();

            let mut tool_calls = Vec::new();
            for idx in sorted_indices {
                if let Some((id, name, args)) = tool_calls_builder.remove(&idx) {
                    let call_id = if id.is_empty() { format!("call_{}", idx) } else { id };
                    tool_calls.push(ToolCall {
                        id: call_id,
                        r#type: "function".to_string(),
                        function: ToolFunctionCall {
                            name,
                            arguments: args,
                        },
                    });
                }
            }

            // Fallback parser: XML or markdown formatted tool calls (e.g., <tool_call>...</tool_call>)
            if tool_calls.is_empty() && full_content.contains("<tool_call>") {
                if let Some(extracted) = parse_xml_tool_call(&full_content) {
                    tool_calls.push(extracted);
                }
            }

            let estimated_tokens = if completion_tokens > 0 { completion_tokens } else { (full_content.len() + full_reasoning.len()) / 4 };

            return Ok(ModelTurnResult {
                content: if full_content.is_empty() { None } else { Some(full_content) },
                reasoning_content: if full_reasoning.is_empty() { None } else { Some(full_reasoning) },
                tool_calls,
                finish_reason,
                estimated_tokens,
                prompt_tokens,
                completion_tokens,
                cached_tokens,
            });
        }
    }
}

/// Reassembles SSE lines out of network chunks.
///
/// Two offsets, because they answer different questions: `consumed` is the
/// prefix that belongs to lines already handed out, and `scanned` is how far
/// the newline search has looked. Without the second one every chunk
/// re-scanned the whole incomplete line from byte zero - the O(n²) half of the
/// endless-line bug; without the cap it was also an OOM.
struct SseLineBuffer {
    bytes: Vec<u8>,
    consumed: usize,
    scanned: usize,
}

impl SseLineBuffer {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            consumed: 0,
            scanned: 0,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
    }

    /// The next complete line, without its newline, if one is buffered.
    fn next_line(&mut self) -> Option<String> {
        match self.bytes[self.scanned..].iter().position(|&b| b == b'\n') {
            Some(rel) => {
                let end = self.scanned + rel;
                let line = String::from_utf8_lossy(&self.bytes[self.consumed..end]).into_owned();
                self.consumed = end + 1;
                self.scanned = self.consumed;
                Some(line)
            }
            None => {
                // Remember how far the scan got: the next chunk only has to
                // look at the bytes appended after this.
                self.scanned = self.bytes.len();
                None
            }
        }
    }

    /// Drop the lines already handed out so the buffer holds only the
    /// incomplete tail.
    fn compact(&mut self) {
        if self.consumed > 0 {
            self.bytes.drain(..self.consumed);
            self.scanned = self.scanned.saturating_sub(self.consumed);
            self.consumed = 0;
        }
    }

    /// The incomplete tail - the only thing left after `compact`.
    fn tail(&self) -> &[u8] {
        &self.bytes[self.consumed..]
    }

    /// Whether the incomplete tail has grown past the parser's cap.
    fn is_overflowed(&self) -> bool {
        self.tail().len() > MAX_SSE_LINE_BYTES
    }
}

fn is_transient_status(status_code: u16) -> bool {
    matches!(status_code, 429 | 502 | 503 | 504)
}

fn compute_transient_retry_delay(headers: &HeaderMap, status_code: u16, attempt: u32) -> Duration {
    if let Some(secs) = headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
    {
        return Duration::from_secs(secs.clamp(1, 15));
    }
    if status_code == 429 {
        let backoff_ms = 1200u64.saturating_mul(1u64 << attempt.min(3));
        return Duration::from_millis(backoff_ms.min(10_000));
    }
    Duration::from_millis(1200)
}

/// What is left of the current model call's deadline, if the runner set one.
fn model_call_budget() -> Option<Duration> {
    MODEL_CALL_DEADLINE_AT
        .try_with(|deadline| deadline.saturating_duration_since(Instant::now()))
        .ok()
}

fn model_deadline_error() -> String {
    "Model call deadline exceeded: the shared retry budget for this call is spent, so it is \
     failing now instead of sleeping again."
        .to_string()
}

async fn sleep_with_cancel(
    duration: Duration,
    event_tx: &mpsc::Sender<HarnessEvent>,
) -> Result<(), String> {
    if event_tx.is_closed() {
        return Err("Stream cancelled: event receiver dropped".to_string());
    }
    // Never sleep past the model call's shared deadline: the runner and this
    // client both retry, and each spending its own budget multiplied into
    // minutes on a persistent 429. The wait is clamped to what is left.
    let wait = match model_call_budget() {
        Some(remaining) => duration.min(remaining),
        None => duration,
    };
    if wait.is_zero() {
        return Err(model_deadline_error());
    }
    tokio::select! {
        _ = tokio::time::sleep(wait) => {
            if event_tx.is_closed() {
                Err("Stream cancelled: event receiver dropped".to_string())
            } else if model_call_budget().is_some_and(|remaining| remaining.is_zero()) {
                Err(model_deadline_error())
            } else {
                Ok(())
            }
        }
        _ = event_tx.closed() => {
            Err("Stream cancelled: event receiver dropped".to_string())
        }
    }
}

fn parse_xml_tool_call(text: &str) -> Option<ToolCall> {
    let start_tag = "<tool_call>";
    let end_tag = "</tool_call>";
    let start_idx = text.find(start_tag)? + start_tag.len();
    let end_idx = text[start_idx..].find(end_tag)? + start_idx;
    let snippet = text[start_idx..end_idx].trim();

    if let Ok(val) = serde_json::from_str::<Value>(snippet) {
        let name = val.get("name").and_then(|n| n.as_str())?.to_string();
        let args = val.get("arguments").or_else(|| val.get("args")).map(|a| a.to_string()).unwrap_or_else(|| "{}".to_string());
        return Some(ToolCall {
            id: "xml_call_1".into(),
            r#type: "function".into(),
            function: ToolFunctionCall {
                name,
                arguments: args,
            },
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn read_http_request(socket: &mut tokio::net::TcpStream) {
        let mut buf = [0u8; 4096];
        // Bounded, and named: a mock server that waits forever on a client that
        // never sent its request head is exactly the shape that hangs a suite
        // with a listener still LISTENING and no test failure to show for it.
        match tokio::time::timeout(Duration::from_secs(10), socket.read(&mut buf)).await {
            Ok(_) => {}
            Err(_) => eprintln!(
                "openai_client test server: timed out after 10s waiting for the HTTP \
                 request head on {} - the mock server is not replying, not hanging",
                socket.peer_addr().map(|a| a.to_string()).unwrap_or_else(|_| "the socket".to_string())
            ),
        }
    }

    /// Accept one connection, bounded. The loop this feeds exits when the client
    /// has gone quiet, instead of parking a thread on `accept()` forever.
    async fn accept_one(listener: &TcpListener) -> Option<(tokio::net::TcpStream, std::net::SocketAddr)> {
        match tokio::time::timeout(Duration::from_secs(30), listener.accept()).await {
            Ok(Ok(conn)) => Some(conn),
            Ok(Err(_)) => None,
            Err(_) => {
                eprintln!(
                    "openai_client test server: timed out after 30s waiting for a \
                     connection on {} - no client arrived",
                    listener.local_addr().map(|a| a.to_string()).unwrap_or_default()
                );
                None
            }
        }
    }

    fn test_config(base_url: String) -> HarnessConfig {
        HarnessConfig {
            api_base: base_url,
            api_key: "test-key".to_string(),
            model: "test-model".to_string(),
            ..HarnessConfig::default()
        }
    }

    #[tokio::test]
    async fn test_pre_stream_retry_on_503_then_success() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = calls.clone();

        tokio::spawn(async move {
            loop {
                let Some((mut socket, _)) = accept_one(&listener).await else { break; };
                let n = calls_srv.fetch_add(1, Ordering::SeqCst);
                read_http_request(&mut socket).await;
                if n == 0 {
                    let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy";
                    let _ = socket.write_all(resp.as_bytes()).await;
                } else {
                    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                }
            }
        });

        let client = OpenAiClient::new(test_config(format!("http://{}", addr)));
        let (tx, mut rx) = mpsc::channel(16);
        let result = client.stream_completion(&[], &json!([]), &tx).await.unwrap();
        assert_eq!(result.content.as_deref(), Some("ok"));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(matches!(rx.try_recv(), Ok(HarnessEvent::MessageDelta { delta }) if delta == "ok"));
    }

    #[tokio::test]
    async fn test_pre_stream_retry_on_stream_error_before_any_chunk() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = calls.clone();

        tokio::spawn(async move {
            loop {
                let Some((mut socket, _)) = accept_one(&listener).await else { break; };
                let n = calls_srv.fetch_add(1, Ordering::SeqCst);
                read_http_request(&mut socket).await;
                if n == 0 {
                    // Malformed chunked stream before any SSE data causes reqwest body decode error
                    let resp = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\nZZZ\r\n";
                    let _ = socket.write_all(resp.as_bytes()).await;
                } else {
                    let body = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}\n\ndata: [DONE]\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                }
            }
        });

        let client = OpenAiClient::new(test_config(format!("http://{}", addr)));
        let (tx, _rx) = mpsc::channel(16);
        let result = client.stream_completion(&[], &json!([]), &tx).await.unwrap();
        assert_eq!(result.reasoning_content.as_deref(), Some("think"));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn test_no_retry_after_emitted_chunk() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = calls.clone();

        tokio::spawn(async move {
            loop {
                let Some((mut socket, _)) = accept_one(&listener).await else { break; };
                calls_srv.fetch_add(1, Ordering::SeqCst);
                read_http_request(&mut socket).await;
                let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\nZZZ\r\n",
                    sse.len(),
                    sse
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            }
        });

        let client = OpenAiClient::new(test_config(format!("http://{}", addr)));
        let (tx, _rx) = mpsc::channel(16);
        let err = client.stream_completion(&[], &json!([]), &tx).await.unwrap_err();
        assert!(err.starts_with("Stream read error"), "unexpected err: {}", err);
        // The error is marked as post-emission so the runner does not retry it:
        // a retry would re-stream the whole answer into the same history entry.
        assert!(
            is_partial_stream_error(&err),
            "an error after emitted deltas must carry the partial marker: {}",
            err
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_pre_stream_retry_respects_cancellation() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = calls.clone();

        tokio::spawn(async move {
            loop {
                let Some((mut socket, _)) = accept_one(&listener).await else { break; };
                calls_srv.fetch_add(1, Ordering::SeqCst);
                read_http_request(&mut socket).await;
                let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy";
                let _ = socket.write_all(resp.as_bytes()).await;
            }
        });

        let client = OpenAiClient::new(test_config(format!("http://{}", addr)));
        let (tx, rx) = mpsc::channel(16);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(rx);
        });

        let start = std::time::Instant::now();
        let err = client.stream_completion(&[], &json!([]), &tx).await.unwrap_err();
        assert!(err.contains("cancelled"), "unexpected err: {}", err);
        assert!(start.elapsed() < Duration::from_millis(800));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_parses_deepseek_and_anthropic_cached_tokens_and_split_utf8() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let Some((mut socket, _)) = accept_one(&listener).await else {
                return;
            };
            read_http_request(&mut socket).await;
            let sse = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"你好🚀\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":25,\"prompt_cache_hit_tokens\":850}}\n\n",
                "data: {\"choices\":[],\"usage\":{\"input_tokens\":1000,\"output_tokens\":25,\"cache_read_input_tokens\":900}}"
            );
            let split = sse.find("好").unwrap() + 1; // split inside multi-byte UTF-8 char
            let resp_head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                sse.len()
            );
            let _ = socket.write_all(resp_head.as_bytes()).await;
            let _ = socket.write_all(&sse.as_bytes()[..split]).await;
            let _ = socket.flush().await;
            tokio::time::sleep(Duration::from_millis(15)).await;
            let _ = socket.write_all(&sse.as_bytes()[split..]).await;
            let _ = socket.flush().await;
        });

        let client = OpenAiClient::new(test_config(format!("http://{}", addr)));
        let (tx, _rx) = mpsc::channel(16);
        let result = client.stream_completion(&[], &json!([]), &tx).await.unwrap();
        assert_eq!(result.content.as_deref(), Some("你好🚀"));
        assert_eq!(result.prompt_tokens, 1000);
        assert_eq!(result.completion_tokens, 25);
        assert_eq!(result.cached_tokens, 900);
    }

    #[tokio::test]
    async fn test_pre_stream_retry_on_429_respects_retry_after_multi_attempt() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = calls.clone();

        tokio::spawn(async move {
            loop {
                let Some((mut socket, _)) = accept_one(&listener).await else { break; };
                let n = calls_srv.fetch_add(1, Ordering::SeqCst);
                read_http_request(&mut socket).await;
                if n < 2 {
                    let resp = "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 1\r\nContent-Length: 4\r\nConnection: close\r\n\r\nwait";
                    let _ = socket.write_all(resp.as_bytes()).await;
                } else {
                    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"recovered\"}}]}\n\ndata: [DONE]\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                }
            }
        });

        let mut headers = HeaderMap::new();
        headers.insert("retry-after", HeaderValue::from_static("4"));
        assert_eq!(
            compute_transient_retry_delay(&headers, 429, 0),
            Duration::from_secs(4)
        );
        assert_eq!(
            compute_transient_retry_delay(&HeaderMap::new(), 429, 2),
            Duration::from_millis(4800)
        );

        let client = OpenAiClient::new(test_config(format!("http://{}", addr)));
        let (tx, _rx) = mpsc::channel(16);
        let result = client.stream_completion(&[], &json!([]), &tx).await.unwrap();
        assert_eq!(result.content.as_deref(), Some("recovered"));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    /// The line buffer scans each byte once and refuses to grow forever.
    ///
    /// Both halves are the endless-line bug: re-scanning the accumulated tail
    /// on every chunk is O(n²), and letting it grow uncapped is an OOM. The
    /// scan offset is asserted directly because that is the property that
    /// makes the second chunk cheap - the line content alone cannot tell the
    /// two implementations apart.
    #[test]
    fn the_line_buffer_scans_incrementally_and_caps_the_tail() {
        let mut buf = SseLineBuffer::new();
        buf.push(b"data: first\n");
        assert_eq!(buf.next_line().as_deref(), Some("data: first"));
        assert_eq!(buf.next_line(), None);
        buf.compact();
        assert!(buf.tail().is_empty());

        buf.push(b"data: par");
        assert_eq!(buf.next_line(), None);
        assert_eq!(
            buf.scanned,
            buf.bytes.len(),
            "the failed scan must be remembered, not restarted at byte zero"
        );
        buf.push(b"tial\n");
        assert_eq!(buf.next_line().as_deref(), Some("data: partial"));
        buf.compact();
        assert!(buf.tail().is_empty());

        buf.push(&vec![b'x'; MAX_SSE_LINE_BYTES]);
        assert!(!buf.is_overflowed(), "exactly at the cap is still a line");
        buf.push(b"x");
        assert!(buf.is_overflowed(), "past the cap must be an error, not an OOM");
    }

    /// The last line of a stream gets the same parser as every other line.
    ///
    /// A provider that closes without a final newline used to land in a
    /// reduced second parser: no think-tag extraction (raw `</think>` leaked
    /// into the answer), no reasoning field, and tool calls dropped entirely.
    /// The remainder is now flushed with a synthetic newline through the one
    /// parser.
    #[tokio::test]
    async fn a_trailing_line_without_a_newline_uses_the_full_parser() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let Some((mut socket, _)) = accept_one(&listener).await else {
                return;
            };
            read_http_request(&mut socket).await;
            // No trailing newline, no [DONE]: the stream just ends.
            let sse = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"a  \u{3c}think\u{3e}b\u{3c}/think\u{3e} c\",",
                "\"tool_calls\":[{\"index\":0,\"id\":\"call_t\",\"function\":{\"name\":\"do_it\",\"arguments\":\"{\\\"k\\\":1}\"}}]}}]}"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            let _ = socket.write_all(resp.as_bytes()).await;
        });

        let client = OpenAiClient::new(test_config(format!("http://{}", addr)));
        let (tx, _rx) = mpsc::channel(16);
        let result = client.stream_completion(&[], &json!([]), &tx).await.unwrap();
        assert_eq!(
            result.content.as_deref(),
            Some("a   c"),
            "think tags must be stripped on the trailing line too"
        );
        assert_eq!(result.reasoning_content.as_deref(), Some("b"));
        assert_eq!(
            result.tool_calls.len(),
            1,
            "the trailing line's tool call must not be dropped"
        );
        assert_eq!(result.tool_calls[0].function.name, "do_it");
        assert_eq!(result.tool_calls[0].function.arguments, "{\"k\":1}");
    }

    /// Parallel tool calls are kept apart when the provider omits `index`.
    ///
    /// Defaulting the missing index to 0 merged every call into slot 0 and
    /// concatenated their arguments, producing invalid JSON. The id is the
    /// only stable key such a provider sends, so it decides the slot.
    #[tokio::test]
    async fn parallel_tool_calls_without_index_are_keyed_by_id() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let Some((mut socket, _)) = accept_one(&listener).await else {
                return;
            };
            read_http_request(&mut socket).await;
            let sse = concat!(
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"call_a\",\"function\":{\"name\":\"alpha\",\"arguments\":\"{\\\"x\\\":\"}}]}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"call_b\",\"function\":{\"name\":\"beta\",\"arguments\":\"{\\\"y\\\":\"}}]}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"call_a\",\"function\":{\"arguments\":\"1}\"}}]}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"call_b\",\"function\":{\"arguments\":\"2}\"}}]}}]}\n\n",
                "data: [DONE]\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            let _ = socket.write_all(resp.as_bytes()).await;
        });

        let client = OpenAiClient::new(test_config(format!("http://{}", addr)));
        let (tx, _rx) = mpsc::channel(16);
        let result = client.stream_completion(&[], &json!([]), &tx).await.unwrap();
        assert_eq!(result.tool_calls.len(), 2, "two calls, not one merged call");
        assert_eq!(result.tool_calls[0].id, "call_a");
        assert_eq!(result.tool_calls[0].function.name, "alpha");
        assert_eq!(result.tool_calls[0].function.arguments, "{\"x\":1}");
        assert_eq!(result.tool_calls[1].id, "call_b");
        assert_eq!(result.tool_calls[1].function.name, "beta");
        assert_eq!(result.tool_calls[1].function.arguments, "{\"y\":2}");
    }

    /// Retry sleeps share the model call's one deadline.
    ///
    /// The runner sets it around the call; the client clamps every wait to
    /// what is left and fails once it is spent, instead of each layer spending
    /// its own budget and multiplying into minutes.
    #[tokio::test]
    async fn the_shared_model_deadline_bounds_retry_sleeps() {
        let (tx, _rx) = mpsc::channel(4);

        let start = Instant::now();
        let err = MODEL_CALL_DEADLINE_AT
            .scope(
                Instant::now() + Duration::from_millis(50),
                sleep_with_cancel(Duration::from_secs(30), &tx),
            )
            .await
            .unwrap_err();
        assert!(err.contains("deadline exceeded"), "unexpected err: {}", err);
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "the wait must be clamped to the shared deadline, took {:?}",
            start.elapsed()
        );

        // An already-spent budget fails without sleeping at all.
        let err = MODEL_CALL_DEADLINE_AT
            .scope(
                Instant::now() - Duration::from_millis(1),
                sleep_with_cancel(Duration::from_secs(30), &tx),
            )
            .await
            .unwrap_err();
        assert!(err.contains("deadline exceeded"), "unexpected err: {}", err);
    }

    /// Reasoning traces are transcript material, not request material.
    ///
    /// They are stored on the message so the UI can show them, and dropped from
    /// every serialized request: re-sending every past trace bills the whole
    /// chain again on every later turn, and some providers reject the field.
    #[test]
    fn reasoning_content_is_kept_for_the_transcript_but_not_sent() {
        let msg = ChatMessage::assistant(
            Some("the answer".into()),
            Some("a private chain of thought".into()),
            None,
        );
        let payload = build_openai_api_messages("test-model", std::slice::from_ref(&msg));
        assert_eq!(payload.len(), 1);
        assert!(
            payload[0].get("reasoning_content").is_none(),
            "reasoning must not be re-sent to the model: {}",
            payload[0]
        );
        assert_eq!(payload[0]["content"], "the answer");
        // The stored message still carries it for the transcript, which is what
        // the UI serializes.
        assert_eq!(
            msg.reasoning_content.as_deref(),
            Some("a private chain of thought")
        );
        let transcript = serde_json::to_value(&msg).unwrap();
        assert_eq!(transcript["reasoning_content"], "a private chain of thought");

        // The attachment branch drops it too.
        let mut with_att = ChatMessage::user_with_attachments(
            "look",
            vec![crate::engine::context::ChatAttachment {
                name: "notes.txt".into(),
                mime_type: "text/plain".into(),
                kind: "text".into(),
                size_bytes: 4,
                data_url: None,
                text_content: Some("body".into()),
            }],
        );
        with_att.reasoning_content = Some("hidden".into());
        let payload = build_openai_api_messages("test-model", &[with_att]);
        assert!(
            payload[0].get("reasoning_content").is_none(),
            "the attachment branch must drop reasoning too: {}",
            payload[0]
        );
    }
}
