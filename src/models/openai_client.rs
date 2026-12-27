use async_trait::async_trait;
use base64::Engine as _;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use crate::config::HarnessConfig;
use crate::engine::context::{format_attachments_as_text, ChatAttachment, ChatMessage, ToolCall, ToolFunctionCall};
use crate::engine::events::HarnessEvent;
use super::capabilities::{infer_model_modalities, resolve_effective_reasoning, EffectiveReasoningAction};
use super::{ModelAdapter, ModelTurnResult};

/// The longest single SSE line the parser will hold before giving up.
///
/// A well-formed provider sends short JSON lines. This is generous enough for
/// a huge tool-call argument blob, and small enough that a broken or hostile
/// provider cannot OOM the process by streaming one endless line.
const MAX_SSE_LINE_BYTES: usize = 8 * 1024 * 1024;

/// Marker carried by a model-call error when the provider rejected the
/// credential (HTTP 401/403, or an auth error inside a 200 stream).
///
/// The engine and turn runner use [`is_model_auth_error`] to turn these into a
/// non-fatal, actionable warning instead of a fatal task failure.
pub const MODEL_AUTH_ERROR_MARKER: &str = "Model API auth error";

/// True when a model-call error is an authentication rejection rather than a
/// generic transport/provider failure.
pub fn is_model_auth_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    err.contains(MODEL_AUTH_ERROR_MARKER)
        || lower.contains("status 401")
        || lower.contains("status 403")
        || lower.contains("unauthorized")
        || lower.contains("invalid api key")
        || lower.contains("incorrect api key")
        || lower.contains("invalid_api_key")
        || lower.contains("authentication failed")
}

/// Extract the cached-prompt token count from any provider's `usage` shape.
///
/// Providers disagree on both the spelling and the nesting (`cached_tokens` in
/// `prompt_tokens_details`, DeepSeek's `prompt_cache_hit_tokens`, Anthropic's
/// `cache_read_input_tokens`, Google's `cachedContentTokenCount`, ...). Walk
/// the usage object and accept any cache-READ/HIT token field, keeping the
/// largest value seen (a stream may report cumulative and per-event counts).
fn usage_cached_tokens(usage: &Value) -> Option<usize> {
    fn numeric(v: &Value) -> Option<usize> {
        let n = v
            .as_u64()
            .or_else(|| v.as_f64().filter(|f| f.is_finite() && *f >= 0.0).map(|f| f as u64))
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))?;
        Some(usize::try_from(n).unwrap_or(usize::MAX))
    }
    fn is_cache_read_key(key: &str) -> bool {
        let norm: String = key
            .chars()
            .filter(|c| *c != '_' && *c != '-' && *c != ' ')
            .flat_map(|c| c.to_lowercase())
            .collect();
        if norm.contains("creation") || norm.contains("write") {
            return false;
        }
        let mentions_cache = norm.contains("cache");
        let mentions_read = norm.contains("read")
            || norm.contains("hit")
            || norm.contains("cached");
        (mentions_cache && mentions_read)
            || norm == "cachedtokens"
            || norm == "cachedinputtokens"
            || norm.starts_with("cached")
    }
    fn walk(v: &Value, depth: u8, best: &mut Option<usize>) {
        if depth > 4 {
            return;
        }
        match v {
            Value::Object(map) => {
                for (k, val) in map {
                    if is_cache_read_key(k) {
                        if let Some(n) = numeric(val) {
                            *best = Some(best.map_or(n, |b| b.max(n)));
                        }
                    }
                    walk(val, depth + 1, best);
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    walk(item, depth + 1, best);
                }
            }
            _ => {}
        }
    }
    let mut best = None;
    walk(usage, 0, &mut best);
    best
}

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

const THINK_OPEN_TAG: &str = "<think>";
const THINK_CLOSE_TAG: &str = "</think>";

/// One classified piece of streamed content.
#[derive(Debug, PartialEq, Eq)]
enum ContentSegment {
    Answer(String),
    Reasoning(String),
}

/// The text of a `delta.content` value.
///
/// The OpenAI schema says string, but several OpenAI-compatible gateways send
/// the parts array (`[{"type":"text","text":"..."}]`) instead. Reading only
/// `as_str()` dropped every such delta, so the answer arrived empty.
fn delta_content_text(delta: &Value) -> Option<String> {
    match delta.get("content")? {
        Value::String(s) => Some(s.clone()),
        Value::Array(parts) => {
            let mut out = String::new();
            for part in parts {
                if let Some(s) = part.as_str() {
                    out.push_str(s);
                } else if let Some(t) = part.get("text").and_then(|t| t.as_str()) {
                    out.push_str(t);
                }
            }
            Some(out)
        }
        _ => None,
    }
}

/// Length of the longest suffix of `s` that is a proper prefix of `tag`.
///
/// A tag can be split across two network chunks (`"<thi"` + `"nk>"`). Without
/// holding the first half back it is emitted as answer text: the tag leaks and
/// the reasoning it opens is lost. Byte comparison on purpose - a matched
/// suffix of an ASCII tag is ASCII, and slicing a String at a guessed char
/// index can panic.
fn held_tag_prefix_len(s: &str, tag: &str) -> usize {
    let bytes = s.as_bytes();
    let tag_bytes = tag.as_bytes();
    let limit = tag_bytes.len().min(bytes.len() + 1);
    for len in (1..limit).rev() {
        if bytes[bytes.len() - len..] == tag_bytes[..len] {
            return len;
        }
    }
    0
}

/// Split buffered content into answer/reasoning segments, stripping
/// `<think>` / `</think>` tags that may be split across chunks.
///
/// `pending` carries the bytes not yet classified. When `flush` is false a
/// suffix that could be half of the active tag stays behind for the next
/// chunk; when true (stream ended) everything is classified.
fn drain_content_segments(
    pending: &mut String,
    in_think_tag: &mut bool,
    flush: bool,
) -> Vec<ContentSegment> {
    let mut out = Vec::new();
    loop {
        if pending.is_empty() {
            break;
        }
        let (tag, opening) = if *in_think_tag {
            (THINK_CLOSE_TAG, false)
        } else {
            (THINK_OPEN_TAG, true)
        };
        let make = |text: String| {
            if opening {
                ContentSegment::Answer(text)
            } else {
                ContentSegment::Reasoning(text)
            }
        };
        if let Some(idx) = pending.find(tag) {
            if idx > 0 {
                out.push(make(pending[..idx].to_string()));
            }
            *in_think_tag = opening;
            pending.drain(..idx + tag.len());
            continue;
        }
        let hold = if flush { 0 } else { held_tag_prefix_len(pending, tag) };
        let take = pending.len() - hold;
        if take > 0 {
            out.push(make(pending[..take].to_string()));
            pending.drain(..take);
        }
        break;
    }
    out
}

/// Append classified segments to the turn's accumulators and stream them out.
async fn emit_content_segments(
    segments: Vec<ContentSegment>,
    full_content: &mut String,
    full_reasoning: &mut String,
    emitted_any: &mut bool,
    event_tx: &mpsc::Sender<HarnessEvent>,
) {
    for segment in segments {
        match segment {
            ContentSegment::Answer(text) => {
                *emitted_any = true;
                full_content.push_str(&text);
                let _ = event_tx
                    .send(HarnessEvent::MessageDelta { delta: text })
                    .await;
            }
            ContentSegment::Reasoning(text) => {
                *emitted_any = true;
                full_reasoning.push_str(&text);
                let _ = event_tx
                    .send(HarnessEvent::ThoughtDelta { delta: text })
                    .await;
            }
        }
    }
}

/// A deadline that slides with observed activity: the model call is cut when
/// it goes this long WITHOUT a single event, not when a total elapsed time
/// runs out.
///
/// Shared through the `MODEL_CALL_DEADLINE_AT` task-local so both retry
/// layers spend ONE budget: the runner resets it on every event it forwards
/// and enforces it around the call; the client clamps its retry sleeps to
/// what is left of the silence window. Clones share the same instant - the
/// struct is a handle, not a copy.
#[derive(Debug, Clone)]
pub struct IdleDeadline {
    /// The cut instant in milliseconds since [`idle_base`], monotonic.
    deadline_ms: Arc<AtomicI64>,
    /// The silence window this clock was built with; `reset` re-arms to it.
    window: Duration,
}

impl IdleDeadline {
    /// A clock that cuts after `window` of silence from now.
    pub fn new(window: Duration) -> Self {
        Self {
            deadline_ms: Arc::new(AtomicI64::new(
                idle_now_ms() + window.as_millis().try_into().unwrap_or(i64::MAX),
            )),
            window,
        }
    }

    /// Push the cut out by the clock's own window from now: one event's worth
    /// of life. The window is fixed at construction, so an idle-based clock
    /// built with 150ms (a test) re-arms to 150ms rather than to the
    /// production 600s.
    pub fn reset(&self) {
        self.deadline_ms.store(
            idle_now_ms() + self.window.as_millis().try_into().unwrap_or(i64::MAX),
            Ordering::Relaxed,
        );
    }

    /// What is left of the silence window; zero once it is spent.
    pub fn remaining(&self) -> Duration {
        let left = self.deadline_ms.load(Ordering::Relaxed) - idle_now_ms();
        Duration::from_millis(left.max(0) as u64)
    }

    /// True once the silence window is spent: no event for a full window.
    pub fn expired(&self) -> bool {
        self.remaining().is_zero()
    }
}

/// The monotonic epoch the shared clock counts from. One `Instant` for the
/// process, because the deadline must be shareable through an atom.
fn idle_base() -> &'static Instant {
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now)
}

fn idle_now_ms() -> i64 {
    idle_base().elapsed().as_millis().try_into().unwrap_or(i64::MAX)
}

tokio::task_local! {
    /// The idle deadline of the CURRENT model call: the instant by which the
    /// call must show its NEXT sign of life, sliding forward with every event.
    ///
    /// Set by the runner around `stream_completion` so the client's retry
    /// sleeps and the runner's own backoffs share ONE budget: each layer
    /// retrying on its own multiplied into minutes on a persistent 429.
    /// The cut is on SILENCE, not elapsed time - the runner resets the clock
    /// on every event it forwards, and the client clamps its retry sleeps to
    /// what is left of the silence window. Unset means unbounded (direct
    /// callers and tests).
    pub static MODEL_CALL_DEADLINE_AT: IdleDeadline;
}

/// Characters that continue an `@mention` token (the filename alphabet).
fn is_mention_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.')
}

/// Whether `text` names `name` as an `@mention` on a token boundary.
///
/// Both sides are boundary-checked so `@image` does not match `image.png` and
/// an address like `foo@image.png` is not a mention. A trailing sentence dot
/// is deliberately NOT a boundary: a dot can continue a filename, and
/// labelling the wrong image is worse than a plain label.
fn mentions_attachment(text: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let needle = format!("@{name}");
    let mut from = 0;
    while let Some(pos) = text[from..].find(&needle) {
        let start = from + pos;
        let end = start + needle.len();
        let before_ok = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_mention_char(c));
        let after_ok = text[end..]
            .chars()
            .next()
            .is_none_or(|c| !is_mention_char(c));
        if before_ok && after_ok {
            return true;
        }
        from = end;
    }
    false
}

/// Pixel dimensions of an image data URL, when its header is readable.
///
/// Only the first few KB are decoded: the header sits at the front, and
/// decoding an 18 MB payload just to read four bytes of width would be waste.
fn data_url_image_dimensions(data_url: Option<&str>) -> Option<(u32, u32)> {
    let b64 = data_url?.split_once(";base64,")?.1;
    // Slice BYTES, not the str: base64 is ASCII by definition, but the payload
    // comes from the operator (or a hand-edited session) and a multibyte
    // character straddling the cut would panic a str slice at a non-char
    // boundary - inside the turn task, so the turn would die instead of
    // returning an error.
    let raw = b64.as_bytes();
    let prefix_len = raw.len().min(8192) & !3;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&raw[..prefix_len])
        .ok()?;
    crate::plugins::send_image::image_dimensions(&bytes)
}

/// The text part that names a media attachment right before its media part.
///
/// The model receives images as anonymous parts; with several attached there
/// was nothing tying the operator's `@image.png` to the right picture. A plain
/// text part - accepted by every provider, unlike a made-up image field - names
/// the file, its type and its dimensions. The `@` is kept only when the prompt
/// mentions the file, so the label reads back exactly what was typed.
fn media_part_label(att: &ChatAttachment, mentioned: bool) -> String {
    let kind = if att.kind.is_empty() {
        "file".to_string()
    } else {
        att.kind.to_ascii_lowercase()
    };
    let named = if mentioned {
        format!("@{}", att.name)
    } else {
        att.name.clone()
    };
    let mut detail = att.mime_type.clone();
    if let Some((w, h)) = data_url_image_dimensions(att.data_url.as_deref()) {
        detail.push_str(&format!(", {w}x{h}"));
    }
    if att.size_bytes > 0 {
        detail.push_str(&format!(", {} bytes", att.size_bytes));
    }
    if detail.is_empty() {
        format!("[{kind}: {named}]")
    } else {
        format!("[{kind}: {named} ({detail})]")
    }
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
        let prompt_text = msg.content.as_deref().unwrap_or("");
        for att in &msg.attachments {
            if att.text_content.is_some() {
                continue;
            }
            let kind = att.kind.to_ascii_lowercase();
            let has_data = att.data_url.as_deref().is_some_and(|u| !u.is_empty());
            let media_part = if kind == "image" && modalities.vision && has_data {
                att.data_url.as_ref().map(|url| json!({
                    "type": "image_url",
                    "image_url": { "url": url }
                }))
            } else if kind == "video" && modalities.video && has_data {
                att.data_url.as_ref().map(|url| json!({
                    "type": "video_url",
                    "video_url": { "url": url }
                }))
            } else if kind == "audio" && modalities.audio && has_data {
                att.data_url.as_ref().and_then(|url| {
                    let (meta, b64) = url.split_once(";base64,")?;
                    let fmt = meta
                        .strip_prefix("data:audio/")
                        .unwrap_or("mp3")
                        .split(';')
                        .next()
                        .unwrap_or("mp3");
                    Some(json!({
                        "type": "input_audio",
                        "input_audio": { "data": b64, "format": fmt }
                    }))
                })
            } else if att.mime_type == "application/pdf" && modalities.pdf && has_data {
                att.data_url.as_ref().map(|url| json!({
                    "type": "file",
                    "file": { "filename": att.name, "file_data": url }
                }))
            } else {
                text_parts.push(format!(
                    "[Attachment omitted: {} ({}, {} bytes) — active model {} lacks native {} input]",
                    att.name, att.mime_type, att.size_bytes, model_id, kind
                ));
                None
            };
            if let Some(part) = media_part {
                // The label goes immediately before its own media part, so two
                // images with two @mentions still map one-to-one by order.
                let mentioned = mentions_attachment(prompt_text, &att.name);
                media_parts.push(json!({ "type": "text", "text": media_part_label(att, mentioned) }));
                media_parts.push(part);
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
        let key = self.config.api_key.trim();
        if base.is_empty() {
            return Err(
                "No model provider configured — add one in Settings → Providers.".to_string(),
            );
        }
        // Keys are OPTIONAL. A keyless remote provider is a legitimate setup:
        // the request goes out without an Authorization header and, if the
        // endpoint rejects it, the 401/403 below becomes a soft, actionable
        // auth error instead of blocking the call up front.
        if key == crate::secret_redaction::SECRET_REDACTED {
            return Err(
                "The stored API key was not sent with this request — re-enter it in \
                 Settings → Providers."
                    .to_string(),
            );
        }

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if !key.is_empty() {
            let auth_val = format!("Bearer {}", key);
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
                if status_code == 401 || status_code == 403 {
                    // A rejected/absent credential is NOT retried and is NOT a
                    // fatal crash: the marker lets the runner surface a soft
                    // warning that points the user at provider settings.
                    let detail = err_body.trim();
                    return Err(if detail.is_empty() {
                        format!("{} (status {})", MODEL_AUTH_ERROR_MARKER, status)
                    } else {
                        format!("{} (status {}): {}", MODEL_AUTH_ERROR_MARKER, status, detail)
                    });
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
            // Content not yet classified: it may end with half of a think tag.
            let mut pending_content = String::new();
            // The event being assembled: SSE fields accumulate until a blank
            // line dispatches them, as the format defines. The old line-by-line
            // heuristic guessed at multi-line JSON and could mis-join it.
            let mut sse_event = SseEvent::default();
            // An error object sent inside a 200 stream. It used to be ignored,
            // turning a provider failure into an "empty answer" turn.
            let mut stream_error: Option<String> = None;
            let mut prompt_tokens = 0usize;
            let mut completion_tokens = 0usize;
            let mut cached_tokens = 0usize;
            let mut emitted_any = false;
            let mut retry_pre_stream = false;
            // Set once the stream has ended and its final remainder has been
            // fed through the parser. Prevents the synthesized terminators
            // from being processed twice.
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
                        // newline, or without the blank line that ends the
                        // last event (and without `[DONE]`). Feed the
                        // remainder through the SAME parser: complete the
                        // partial line, then send the blank line that
                        // dispatches the event. The reduced second parser
                        // that used to handle this dropped tool calls and
                        // leaked think tags.
                        if flushed_tail || retry_pre_stream || is_done {
                            break;
                        }
                        flushed_tail = true;
                        if !raw_buffer.tail().is_empty() {
                            raw_buffer.push(b"\n");
                        }
                        raw_buffer.push(b"\n");
                    }
                }

                while let Some(line) = raw_buffer.next_line() {
                    // A blank line dispatches the event. `event:`, `id:`,
                    // `retry:` and comments are consumed by the assembler
                    // without disturbing the accumulated data.
                    let Some(event) = sse_event.push_line(&line) else {
                        continue;
                    };
                    let SseEvent { data, event: event_type, id, retry, .. } = event;
                    // The OpenAI stream's payload is all in `data`; the other
                    // fields are parsed and recorded for protocol completeness.
                    let _recorded = (event_type, id, retry);
                    let data = data.trim();
                    if data == "[DONE]" {
                        is_done = true;
                        break;
                    }

                    if let Ok(val) = serde_json::from_str::<Value>(data) {
                        // A provider error can ride a 200 stream as a JSON
                        // object; recording it keeps the failure visible.
                        if let Some(err) = val.get("error").filter(|e| !e.is_null()) {
                            stream_error = Some(
                                err.get("message")
                                    .and_then(|m| m.as_str())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| err.to_string()),
                            );
                        }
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
                            if let Some(cached) = usage_cached_tokens(usage) {
                                cached_tokens = cached_tokens.max(cached);
                            }
                        }

                        if let Some(choices) = val.get("choices").and_then(|c| c.as_array()) {
                            if let Some(first) = choices.first() {
                                if let Some(fr) = first.get("finish_reason").and_then(|r| r.as_str()) {
                                    finish_reason = Some(fr.to_string());
                                }

                                if let Some(delta) = first.get("delta") {
                                    // 1. Explicit reasoning fields (DeepSeek, NVIDIA, Groq, OpenRouter, Gemini).
                                    // Each key is tried as a STRING: a provider that sends
                                    // `reasoning_content: null` next to a real `reasoning`
                                    // used to stop the chain at the null.
                                    let explicit_reasoning: Option<String> =
                                        ["reasoning_content", "reasoning", "thought"]
                                            .iter()
                                            .find_map(|key| {
                                                delta
                                                    .get(*key)
                                                    .and_then(|r| r.as_str())
                                                    .map(str::to_string)
                                            })
                                            .or_else(|| {
                                                delta
                                                    .get("reasoning_details")
                                                    .and_then(|d| d.as_array())
                                                    .map(|parts| {
                                                        parts
                                                            .iter()
                                                            .filter_map(|p| {
                                                                p.get("text")
                                                                    .and_then(|t| t.as_str())
                                                            })
                                                            .collect::<String>()
                                                    })
                                                    .filter(|text| !text.is_empty())
                                            });

                                    if let Some(reasoning) =
                                        explicit_reasoning.filter(|r| !r.is_empty())
                                    {
                                        emitted_any = true;
                                        full_reasoning.push_str(&reasoning);
                                        let _ = event_tx.send(HarnessEvent::ThoughtDelta {
                                            delta: reasoning,
                                        }).await;
                                    }

                                    // 2. Standard content stream with dynamic <think> tag extraction
                                    if let Some(content) = delta_content_text(delta) {
                                        if !content.is_empty() {
                                            pending_content.push_str(&content);
                                            let segments = drain_content_segments(
                                                &mut pending_content,
                                                &mut in_think_tag,
                                                false,
                                            );
                                            emit_content_segments(
                                                segments,
                                                &mut full_content,
                                                &mut full_reasoning,
                                                &mut emitted_any,
                                                event_tx,
                                            ).await;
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

            // Classify what the last chunk left behind: a held tag prefix is
            // real text once the stream is over.
            let tail_segments =
                drain_content_segments(&mut pending_content, &mut in_think_tag, true);
            emit_content_segments(
                tail_segments,
                &mut full_content,
                &mut full_reasoning,
                &mut emitted_any,
                event_tx,
            )
            .await;

            // An error object that rode the 200 stream is a failed call, not
            // an empty answer. Once deltas went out a retry would duplicate
            // them, so it carries the partial marker the runner checks.
            if let Some(err) = stream_error {
                if is_model_auth_error(&err) {
                    return Err(format!("{}: {}", MODEL_AUTH_ERROR_MARKER, err));
                }
                return Err(if emitted_any {
                    format!("{}{}", PARTIAL_STREAM_ERROR, err)
                } else {
                    format!("Model API stream error: {}", err)
                });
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
///
/// A line ends at LF, CR, or CRLF. A CR that ends the buffer is held until the
/// next byte arrives: only then is it known whether it pairs with an LF.
struct SseLineBuffer {
    bytes: Vec<u8>,
    consumed: usize,
    scanned: usize,
    /// No line has been returned yet: a UTF-8 BOM at the head is byte-order
    /// noise, not content.
    at_start: bool,
}

impl SseLineBuffer {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            consumed: 0,
            scanned: 0,
            at_start: true,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
    }

    /// The next complete line, without its terminator, if one is buffered.
    fn next_line(&mut self) -> Option<String> {
        let rel = match self.bytes[self.scanned..]
            .iter()
            .position(|&b| b == b'\n' || b == b'\r')
        {
            Some(rel) => rel,
            None => {
                // Remember how far the scan got: the next chunk only has to
                // look at the bytes appended after this.
                self.scanned = self.bytes.len();
                return None;
            }
        };
        let end = self.scanned + rel;
        let skip = match self.bytes[end] {
            b'\n' => 1,
            // A CR at the very end cannot be classified yet: it may be the
            // first half of a CRLF. Hold the line, not the whole scan.
            _ if end + 1 == self.bytes.len() => {
                self.scanned = end;
                return None;
            }
            // CRLF is one terminator, not a line ending plus an empty line.
            _ if self.bytes[end + 1] == b'\n' => 2,
            _ => 1,
        };
        let line = self.take_line(end);
        self.consumed = end + skip;
        self.scanned = self.consumed;
        Some(line)
    }

    /// The line ending at `end`, minus the BOM if this is the first one.
    fn take_line(&mut self, end: usize) -> String {
        let mut start = self.consumed;
        if self.at_start {
            self.at_start = false;
            if self.bytes[start..end].starts_with(&[0xEF, 0xBB, 0xBF]) {
                start += 3;
            }
        }
        String::from_utf8_lossy(&self.bytes[start..end]).into_owned()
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

/// One SSE event, assembled from its field lines until a blank line
/// dispatches it.
///
/// This is the event state machine: `data:` values are joined with newlines
/// in arrival order, `event:`/`id:`/`retry:` are recorded, comments are
/// ignored without splitting the event, and only the blank line ends it.
#[derive(Debug, Default)]
struct SseEvent {
    /// `data:` values in arrival order, joined with newlines.
    data: String,
    /// The `event:` type, if one was named.
    event: Option<String>,
    /// The `id:` of the event, if one was sent.
    id: Option<String>,
    /// The `retry:` reconnection hint in milliseconds, when numeric.
    retry: Option<u64>,
    /// Whether a `data:` line was seen at all - an event with none is not
    /// dispatched, per the SSE spec.
    has_data: bool,
    /// The event outgrew the line cap: hold no more data until the blank
    /// line resets it.
    dropped: bool,
}

impl SseEvent {
    /// Feed one line, terminator already stripped. Returns the event when the
    /// line was the blank one that ends it.
    fn push_line(&mut self, line: &str) -> Option<SseEvent> {
        if line.is_empty() {
            if !self.has_data || self.dropped {
                *self = SseEvent::default();
                return None;
            }
            return Some(std::mem::take(self));
        }
        if line.starts_with(':') {
            // Comment / keep-alive: ignored, and it must not split an event.
            return None;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "data" => {
                if self.dropped {
                    return None;
                }
                let sep = usize::from(self.has_data);
                if self.data.len() + sep + value.len() > MAX_SSE_LINE_BYTES {
                    // As broken as one endless line: drop it rather than
                    // grow without bound.
                    self.data.clear();
                    self.has_data = false;
                    self.dropped = true;
                    return None;
                }
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(value);
                self.has_data = true;
            }
            "event" => self.event = Some(value.to_string()),
            "id" => self.id = Some(value.to_string()),
            "retry" => {
                if let Ok(ms) = value.parse::<u64>() {
                    self.retry = Some(ms);
                }
            }
            // Unknown fields are ignored, per the SSE spec.
            _ => {}
        }
        None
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

/// What is left of the current model call's silence window, if the runner set one.
fn model_call_budget() -> Option<Duration> {
    MODEL_CALL_DEADLINE_AT.try_with(|idle| idle.remaining()).ok()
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
    // Never sleep past the model call's shared silence window: the runner and
    // this client both retry, and each spending its own budget multiplied into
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
        // A string argument is already the JSON the tool expects. Calling
        // `to_string()` on it re-encodes it as a quoted JSON string, so the
        // tool received "\"{\\\"k\\\":1}\"" instead of {"k":1}.
        let args = match val.get("arguments").or_else(|| val.get("args")) {
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
            None => "{}".to_string(),
        };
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

    /// A rejected (or absent) credential is a soft, classified error: it is not
    /// retried, and a keyless provider still reaches the endpoint instead of
    /// failing up front with "No API key".
    #[tokio::test]
    async fn test_auth_rejection_is_a_soft_marker_and_not_retried() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = calls.clone();

        tokio::spawn(async move {
            loop {
                let Some((mut socket, _)) = accept_one(&listener).await else { break; };
                calls_srv.fetch_add(1, Ordering::SeqCst);
                read_http_request(&mut socket).await;
                let body = "{\"error\":{\"message\":\"Incorrect API key provided\"}}";
                let resp = format!(
                    "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            }
        });

        let mut cfg = test_config(format!("http://{}", addr));
        cfg.api_key = String::new();
        let client = OpenAiClient::new(cfg);
        let (tx, _rx) = mpsc::channel(16);
        let err = client
            .stream_completion(&[], &json!([]), &tx)
            .await
            .unwrap_err();
        assert!(
            is_model_auth_error(&err),
            "a 401 must be classified as an auth error: {err}"
        );
        assert!(err.contains("401"), "the status is preserved: {err}");
        assert!(
            !err.contains("No API key"),
            "a keyless provider must reach the endpoint: {err}"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "an auth rejection must not be retried"
        );
    }

    /// Cached-token extraction accepts the providers' different spellings and
    /// nesting, counts only cache READS (never writes), and keeps the largest
    /// cumulative figure seen in the stream.
    #[test]
    fn test_cached_token_aliases_and_nested_shapes() {
        assert_eq!(
            usage_cached_tokens(&json!({"prompt_tokens_details": {"cached_tokens": 12}})),
            Some(12)
        );
        assert_eq!(
            usage_cached_tokens(&json!({"cache_read_input_tokens": 34})),
            Some(34)
        );
        assert_eq!(
            usage_cached_tokens(&json!({"cachedContentTokenCount": 56})),
            Some(56)
        );
        assert_eq!(
            usage_cached_tokens(&json!({"prompt_cache_hit_tokens": 78})),
            Some(78)
        );
        assert_eq!(
            usage_cached_tokens(&json!({"usage": {"details": {"cached_input_tokens": 90}}})),
            Some(90)
        );
        // Cache creation/writes are not reads.
        assert_eq!(
            usage_cached_tokens(&json!({"cache_creation_input_tokens": 99})),
            None
        );
        // The largest value wins.
        assert_eq!(
            usage_cached_tokens(&json!({
                "prompt_cache_hit_tokens": 10,
                "prompt_tokens_details": {"cached_tokens": 40}
            })),
            Some(40)
        );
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

    /// Run a byte stream through the same line buffer and event assembler
    /// the client uses, including the terminators it synthesizes at EOF.
    fn collect_sse_events(chunks: &[&[u8]]) -> Vec<SseEvent> {
        let mut buf = SseLineBuffer::new();
        let mut event = SseEvent::default();
        let mut events = Vec::new();
        for chunk in chunks {
            buf.push(chunk);
            while let Some(line) = buf.next_line() {
                if let Some(dispatched) = event.push_line(&line) {
                    events.push(dispatched);
                }
            }
            buf.compact();
        }
        if !buf.tail().is_empty() {
            buf.push(b"\n");
        }
        buf.push(b"\n");
        while let Some(line) = buf.next_line() {
            if let Some(dispatched) = event.push_line(&line) {
                events.push(dispatched);
            }
        }
        events
    }

    /// `event:`, `id:`, `retry:` and comments are SSE fields, not data.
    ///
    /// The old line-oriented parser only understood `data:`: the other
    /// fields were never consumed as fields, and a comment in the middle of
    /// an event was only harmless by accident. They must now be recorded
    /// (or ignored) without splitting the event's data.
    #[test]
    fn sse_event_id_retry_and_comment_fields_are_consumed() {
        let events = collect_sse_events(&[
            b": keep-alive\n",
            b"event: message\nid: 42\nretry: 1500\n",
            b"data: first\n: a comment mid-event must not split it\ndata: second\n\n",
            b"data: after\n\n",
        ]);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].data, "first\nsecond");
        assert_eq!(events[0].event.as_deref(), Some("message"));
        assert_eq!(events[0].id.as_deref(), Some("42"));
        assert_eq!(events[0].retry, Some(1500));
        assert_eq!(events[1].data, "after");
        assert_eq!(events[1].event, None, "fields must not carry into the next event");
        assert_eq!(events[1].id, None);
        assert_eq!(events[1].retry, None);
    }

    /// A multi-line event split across chunks joins the same way, whatever
    /// the line ending: CRLF may even be split between its two bytes.
    #[test]
    fn a_multi_line_event_split_across_chunks_is_joined() {
        let events = collect_sse_events(&[
            b"data: {\"choices\":[{\"delta\":{\"content\":\r",
            b"\ndata: \"split answer\"}}]}\r\n\r\n",
        ]);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].data,
            "{\"choices\":[{\"delta\":{\"content\":\n\"split answer\"}}]}"
        );

        // A lone CR is a line ending too.
        let events = collect_sse_events(&[b"data: one\rdata: two\r\r"]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "one\ntwo");
    }

    /// A UTF-8 BOM at the head of the stream is byte-order noise, not a field
    /// name: without stripping it the first line is "\u{feff}data: ..." and
    /// the whole first event is lost. It may also arrive split across chunks.
    #[test]
    fn a_bom_prefixed_stream_parses_its_first_event() {
        let split_bom: &[&[u8]] = &[&[0xEF], &[0xBB, 0xBF], b"data: hello\n\n"];
        let events = collect_sse_events(split_bom);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "hello");
    }

    /// A stream that ends without the blank line still dispatches its last
    /// event; the payload must not be dropped just because the provider
    /// omitted the terminator.
    #[test]
    fn an_event_interrupted_by_eof_is_flushed() {
        let events = collect_sse_events(&[b"data: first\ndata: second"]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "first\nsecond");

        // A complete line with no blank line after it is pending too.
        let events = collect_sse_events(&[b"data: complete\n"]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "complete");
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

    /// A think tag split across two chunks must not leak into the answer.
    ///
    /// The old per-chunk scanner only recognised a COMPLETE tag, so a chunk
    /// ending in "<thi" was emitted as answer text and the reasoning after it
    /// was appended to the answer instead.
    #[test]
    fn think_tags_split_across_chunks_are_held_then_classified() {
        let mut pending = String::new();
        let mut in_tag = false;
        let mut segments: Vec<ContentSegment> = Vec::new();

        fn feed(
            pending: &mut String,
            in_tag: &mut bool,
            chunk: &str,
            flush: bool,
            segments: &mut Vec<ContentSegment>,
        ) {
            pending.push_str(chunk);
            segments.extend(drain_content_segments(pending, in_tag, flush));
        }

        feed(&mut pending, &mut in_tag, "hello <thi", false, &mut segments);
        assert_eq!(
            segments,
            vec![ContentSegment::Answer("hello ".into())],
            "nothing after an incomplete tag may be emitted yet"
        );
        segments.clear();

        feed(&mut pending, &mut in_tag, "nk>inside</thi", false, &mut segments);
        assert_eq!(segments, vec![ContentSegment::Reasoning("inside".into())]);
        segments.clear();

        feed(&mut pending, &mut in_tag, "nk> after", false, &mut segments);
        assert_eq!(segments, vec![ContentSegment::Answer(" after".into())]);
        assert!(!in_tag);
        segments.clear();

        // A stream that ends mid-tag flushes the held bytes as plain text.
        feed(&mut pending, &mut in_tag, " tail <thi", false, &mut segments);
        assert_eq!(segments, vec![ContentSegment::Answer(" tail ".into())]);
        segments.clear();
        feed(&mut pending, &mut in_tag, "", true, &mut segments);
        assert_eq!(segments, vec![ContentSegment::Answer("<thi".into())]);
    }

    /// Some gateways stream `delta.content` as a parts array; reading only
    /// `as_str()` dropped the whole delta.
    #[test]
    fn delta_content_parts_arrays_are_concatenated() {
        assert_eq!(
            delta_content_text(&json!({ "content": "plain" })).as_deref(),
            Some("plain")
        );
        assert_eq!(
            delta_content_text(&json!({
                "content": [
                    { "type": "text", "text": "a" },
                    { "type": "text", "text": "b" },
                    "c"
                ]
            }))
            .as_deref(),
            Some("abc")
        );
        assert_eq!(delta_content_text(&json!({ "content": null })), None);
        assert_eq!(delta_content_text(&json!({})), None);
    }

    /// XML-fallback arguments that arrive as a JSON string must be passed
    /// through, not re-encoded into a quoted string.
    #[test]
    fn xml_tool_call_string_arguments_are_not_double_encoded() {
        let call = parse_xml_tool_call(
            "<tool_call>{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"a.rs\\\"}\"}</tool_call>",
        )
        .unwrap();
        assert_eq!(call.function.name, "read_file");
        assert_eq!(call.function.arguments, "{\"path\":\"a.rs\"}");
        assert_eq!(
            serde_json::from_str::<Value>(&call.function.arguments).unwrap(),
            json!({ "path": "a.rs" })
        );

        // Non-string arguments keep their JSON form.
        let obj = parse_xml_tool_call(
            "<tool_call>{\"name\":\"t\",\"arguments\":{\"k\":1}}</tool_call>",
        )
        .unwrap();
        assert_eq!(obj.function.arguments, "{\"k\":1}");
    }

    /// SSE joins an event's `data:` lines with newlines; one JSON object split
    /// over two lines must still be parsed, not silently dropped.
    #[tokio::test]
    async fn a_data_event_split_over_two_lines_is_parsed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let Some((mut socket, _)) = accept_one(&listener).await else {
                return;
            };
            read_http_request(&mut socket).await;
            let sse = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\n",
                "data: \"split answer\"}}]}\n\n",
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
        assert_eq!(result.content.as_deref(), Some("split answer"));
    }

    /// A provider error object inside a 200 stream is a failed call, not an
    /// empty answer.
    #[tokio::test]
    async fn an_error_object_in_a_200_stream_fails_the_call() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let Some((mut socket, _)) = accept_one(&listener).await else {
                return;
            };
            read_http_request(&mut socket).await;
            let sse = "data: {\"error\":{\"message\":\"rate limited\",\"type\":\"rate_limit\"}}\n\ndata: [DONE]\n\n";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            let _ = socket.write_all(resp.as_bytes()).await;
        });

        let client = OpenAiClient::new(test_config(format!("http://{}", addr)));
        let (tx, _rx) = mpsc::channel(16);
        let err = client
            .stream_completion(&[], &json!([]), &tx)
            .await
            .unwrap_err();
        assert!(err.contains("rate limited"), "unexpected err: {}", err);
        assert!(
            !is_partial_stream_error(&err),
            "nothing was emitted, so a retry is safe: {}",
            err
        );
    }

    /// A stream that ends inside a think tag keeps the held bytes.
    #[tokio::test]
    async fn a_stream_ending_mid_tag_keeps_the_held_text() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let Some((mut socket, _)) = accept_one(&listener).await else {
                return;
            };
            read_http_request(&mut socket).await;
            // No trailing newline, no [DONE]: ends right after "<thi".
            let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"x <thi\"}}]}";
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
        assert_eq!(result.content.as_deref(), Some("x <thi"));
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
                IdleDeadline::new(Duration::from_millis(50)),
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
                IdleDeadline::new(Duration::ZERO),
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

    /// A PNG header carrying real IHDR dimensions, as the data URL the
    /// browser would stage. Enough for the label to report width x height.
    fn png_data_url(width: u32, height: u32) -> String {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        )
    }

    fn image_attachment(name: &str, data_url: &str) -> crate::engine::context::ChatAttachment {
        crate::engine::context::ChatAttachment {
            name: name.into(),
            mime_type: "image/png".into(),
            kind: "image".into(),
            size_bytes: data_url.len(),
            data_url: Some(data_url.into()),
            text_content: None,
        }
    }

    #[test]
    fn mentions_match_on_token_boundaries() {
        assert!(mentions_attachment("look at @a.png please", "a.png"));
        assert!(mentions_attachment("@a.png", "a.png"));
        assert!(!mentions_attachment("@a.png.bak", "a.png"));
        assert!(!mentions_attachment("@nota.png", "a.png"));
        assert!(!mentions_attachment("mail me at foo@a.png", "a.png"));
        assert!(!mentions_attachment("", "a.png"));
        assert!(!mentions_attachment("@a.png", ""));
    }

    /// The @mention in the prompt is resolved to a text label immediately
    /// before its image part, and the image itself is passed through untouched.
    #[test]
    fn a_matching_mention_labels_its_image_part_and_keeps_the_bytes() {
        let url = png_data_url(640, 480);
        let msg = ChatMessage::user_with_attachments(
            "@shot.png what is wrong here?",
            vec![image_attachment("shot.png", &url)],
        );
        let payload = build_openai_api_messages("gpt-4o", std::slice::from_ref(&msg));
        let parts = payload[0]["content"]
            .as_array()
            .expect("a vision model gets a parts array");
        assert_eq!(parts.len(), 3, "{parts:?}");
        assert!(parts[0]["text"].as_str().unwrap().contains("@shot.png"));
        let label = parts[1]["text"].as_str().expect("a text label precedes the image");
        assert!(label.starts_with("[image: @shot.png"), "{label}");
        assert!(label.contains("image/png"), "{label}");
        assert!(label.contains("640x480"), "dimensions are read from the bytes: {label}");
        assert_eq!(parts[2]["type"], "image_url");
        assert_eq!(
            parts[2]["image_url"]["url"], url,
            "the image bytes must be unchanged"
        );
    }

    /// A mention of a file that was never attached is just prompt text: it is
    /// not consumed, and it labels nothing.
    #[test]
    fn a_mention_with_no_matching_attachment_stays_literal() {
        let url = png_data_url(2, 2);
        let msg = ChatMessage::user_with_attachments(
            "@ghost.png and what about this?",
            vec![image_attachment("real.png", &url)],
        );
        let payload = build_openai_api_messages("gpt-4o", std::slice::from_ref(&msg));
        let parts = payload[0]["content"].as_array().unwrap();
        let prompt = parts[0]["text"].as_str().unwrap();
        assert!(
            prompt.contains("@ghost.png"),
            "an unmatched mention is left in the prompt verbatim: {prompt}"
        );
        let label = parts[1]["text"].as_str().unwrap();
        assert!(label.starts_with("[image: real.png"), "{label}");
        assert!(!label.contains("ghost"), "{label}");
    }

    /// Two images and two mentions: each label sits directly before the image
    /// it names, in attachment order.
    #[test]
    fn two_images_with_two_mentions_map_one_to_one() {
        let first = png_data_url(10, 20);
        let second = png_data_url(30, 40);
        let msg = ChatMessage::user_with_attachments(
            "compare @first.png with @second.png",
            vec![
                image_attachment("first.png", &first),
                image_attachment("second.png", &second),
            ],
        );
        let payload = build_openai_api_messages("gpt-4o", &[msg]);
        let parts = payload[0]["content"].as_array().unwrap();
        // prompt, label 1, image 1, label 2, image 2
        assert_eq!(parts.len(), 5, "{parts:?}");
        let first_label = parts[1]["text"].as_str().unwrap();
        assert!(first_label.contains("@first.png") && first_label.contains("10x20"), "{first_label}");
        assert_eq!(parts[2]["image_url"]["url"], first);
        let second_label = parts[3]["text"].as_str().unwrap();
        assert!(second_label.contains("@second.png") && second_label.contains("30x40"), "{second_label}");
        assert_eq!(parts[4]["image_url"]["url"], second);
    }

    /// The dimension read decodes only a prefix of the base64 payload. That
    /// prefix is cut at a multiple of 4 BYTES; a multibyte character
    /// straddling the cut used to panic the str slice - inside the turn task,
    /// so a malformed attachment killed the turn instead of yielding None.
    #[test]
    fn a_non_ascii_data_url_does_not_panic_the_dimension_read() {
        // 'é' starts at byte 8191 and spans 8191..8193, so the 8192-byte cut
        // falls inside it.
        let payload = format!("{}é{}", "a".repeat(8191), "b".repeat(32));
        let url = format!("data:image/png;base64,{payload}");
        assert_eq!(data_url_image_dimensions(Some(&url)), None);
    }
}
