use crate::config::MemoryConfig;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

const WORKING_MEMORY_PREFIX: &str = "[COMPRESSED WORKING MEMORY]";
const ALT_WORKING_MEMORY_PREFIX: &str = "[COMPACTED WORKING MEMORY]";
const WORKING_MEMORY_MAX_CHARS: usize = 3600;
const SUPERSEDED_TOMBSTONE: &str = "[Superseded by later identical call]";
const MODIFIED_READ_TOMBSTONE: &str = "[Superseded read: file subsequently modified cleanly]";
const EVICTED_READ_PREFIX: &str = "[EVICTED via undo_read:";
const MESSAGE_TOKEN_OVERHEAD: usize = 6;

#[derive(Debug, Clone, Default)]
pub struct ContextEvictionRequest {
    pub mode: String,
    pub call_ids: Vec<String>,
    pub paths: Vec<String>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub r#type: String,
    pub function: ToolFunctionCall,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolFunctionCall {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatAttachment {
    /// "image" | "video" | "audio" | "file"
    pub kind: String,
    pub name: String,
    pub mime_type: String,
    #[serde(default)]
    pub size_bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_content: Option<String>,
}

/// Render text/code file attachments (and optional fallback stubs for media) cleanly as plain text.
pub fn format_attachments_as_text(attachments: &[ChatAttachment], include_media_stubs: bool) -> String {
    let mut blocks = Vec::new();
    for att in attachments {
        if let Some(ref txt) = att.text_content {
            if !txt.is_empty() {
                blocks.push(format!(
                    "<attached_file name=\"{}\" mime=\"{}\">\n{}\n</attached_file>",
                    att.name, att.mime_type, txt
                ));
                continue;
            }
        }
        if include_media_stubs {
            blocks.push(format!(
                "[Attached {}: {} ({}, {} bytes)]",
                att.kind, att.name, att.mime_type, att.size_bytes
            ));
        }
    }
    blocks.join("\n\n")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<ChatAttachment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: Some(content.into()),
            attachments: Vec::new(),
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: Some(content.into()),
            attachments: Vec::new(),
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn user_with_attachments(
        content: impl Into<String>,
        attachments: Vec<ChatAttachment>,
    ) -> Self {
        Self {
            role: "user".into(),
            content: Some(content.into()),
            attachments,
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn assistant(
        content: Option<String>,
        reasoning: Option<String>,
        tool_calls: Option<Vec<ToolCall>>,
    ) -> Self {
        Self {
            role: "assistant".into(),
            content,
            attachments: Vec::new(),
            reasoning_content: reasoning,
            tool_calls,
            tool_call_id: None,
        }
    }

    pub fn tool(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: "tool".into(),
            content: Some(content.into()),
            attachments: Vec::new(),
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: Some(call_id.into()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompactionReport {
    pub before_tokens: usize,
    pub after_tokens: usize,
    pub messages_folded: usize,
    pub pruned_outputs: usize,
    /// For an index in the PRE-fold vector, where that message lives in the
    /// post-fold one (or `None` when the fold removed it). One extra sentinel
    /// entry maps `old_len` to `new_len`, so a checkpoint recorded at the very
    /// end of a turn has a home too.
    ///
    /// Empty when nothing was rebuilt (pruning and tombstoning keep every
    /// index). The checkpoint list is the only thing that remembers where a
    /// turn began, and it indexes `llm_messages` - the vector this fold
    /// rewrites. Without the map, Undo after a folded turn truncates at a
    /// stale offset: it can keep the summary of the very turns being undone,
    /// or cut an assistant call away from its tool replies.
    pub kept_index_map: Vec<Option<usize>>,
}

#[derive(Debug, Clone)]
pub struct ConversationContext {
    pub messages: Vec<ChatMessage>,
    pub max_tool_output_bytes: usize,
    /// The ONE budget policy for this context, in TOKENS.
    ///
    /// Wave 8E 1b: this struct used to also carry `max_context_chars` - a 128KB
    /// character budget written at construction and READ BY NOTHING anywhere in
    /// the repo. The model's real window is resolved per turn by
    /// `capabilities::effective_max_context_tokens` and written into
    /// `memory_config.max_context_tokens` by the caller (`loop_runner`,
    /// `state::compact_session_memory`), so the char field was a second,
    /// contradictory budget in a different unit that no code path consulted.
    /// It is removed rather than wired up: there is exactly one budget now,
    /// and it is the one the API counts against.
    pub memory_config: MemoryConfig,
    pub compactions_count: usize,
    /// EWMA calibration factor (`actual_prompt_tokens / estimated_tokens`) learned
    /// from real provider SSE usage reports, clamped to `[0.75, 1.60]`.
    pub token_calibration: f32,
}

impl ConversationContext {
    pub fn new(max_tool_output_bytes: usize) -> Self {
        Self {
            messages: Vec::with_capacity(32),
            max_tool_output_bytes,
            memory_config: MemoryConfig::default(),
            compactions_count: 0,
            token_calibration: 1.0,
        }
    }

    /// Reconstruct a `ConversationContext` from saved prior messages for multi-turn continuation or forking.
    pub fn from_messages(messages: Vec<ChatMessage>, max_tool_output_bytes: usize) -> Self {
        Self {
            messages,
            max_tool_output_bytes,
            memory_config: MemoryConfig::default(),
            compactions_count: 0,
            token_calibration: 1.0,
        }
    }

    pub fn with_memory_config(mut self, mem: MemoryConfig) -> Self {
        self.memory_config = mem;
        self
    }

    pub fn push(&mut self, msg: ChatMessage) {
        self.messages.push(msg);
        let _ = self.compact_if_needed();
    }

    pub fn truncate_tool_output(&self, raw: &str) -> (String, bool) {
        // Guard against a 0/1-byte limit, and reserve room for the notice: the
        // head and tail are only half each, and the notice itself is ~90 bytes,
        // so without the reserve the "truncated" result exceeded the limit it
        // is meant to enforce.
        let limit = self.max_tool_output_bytes.max(64);
        if raw.len() <= limit {
            return (raw.to_string(), false);
        }

        const NOTICE_RESERVE: usize = 96;
        let keep = limit.saturating_sub(NOTICE_RESERVE).max(2);
        let half = (keep / 2).max(1);
        let head_end = floor_char_boundary(raw, half.min(raw.len()));
        let tail_start = ceil_char_boundary(raw, raw.len().saturating_sub(half));
        let head = &raw[..head_end];
        let tail = &raw[tail_start..];
        let omitted = raw.len().saturating_sub(head.len() + tail.len());

        let compacted = format!(
            "{}\n\n[... Harness notice: {} bytes truncated for resource efficiency ...]\n\n{}",
            head, omitted, tail
        );
        (compacted, true)
    }

    /// Automatic two-tier compaction triggered when estimated tokens exceed the configured threshold.
    pub fn compact_if_needed(&mut self) -> Option<CompactionReport> {
        self.run_compaction(false, 0)
    }

    /// [`compact_if_needed`], counting `extra_tokens` of non-conversation payload
    /// (the tool schemas that ride every request) against the trigger - so the
    /// threshold is evaluated against the same number the API will count
    /// (wave 8E 1c, round-17 critic P2).
    pub fn compact_if_needed_with_extra_tokens(
        &mut self,
        extra_tokens: usize,
    ) -> Option<CompactionReport> {
        self.run_compaction(false, extra_tokens)
    }

    /// [`compact_if_needed_with_extra_tokens`], holding `pins` out of the fold
    /// (see [`compact_messages_with_extra_and_pins`]).
    pub fn compact_if_needed_with_extra_tokens_and_pins(
        &mut self,
        extra_tokens: usize,
        pins: &[usize],
    ) -> Option<CompactionReport> {
        self.run_compaction_with_pins(false, extra_tokens, pins)
    }

    /// Force two-tier compaction (used by manual compact endpoint or explicit memory pressure handling).
    pub fn force_compact(&mut self) -> Option<CompactionReport> {
        self.run_compaction(true, 0)
    }

    /// Force two-tier compaction while accounting for non-conversation payload tokens (tool schemas).
    pub fn force_compact_with_extra_tokens(
        &mut self,
        extra_tokens: usize,
    ) -> Option<CompactionReport> {
        self.run_compaction(true, extra_tokens)
    }

    /// [`force_compact_with_extra_tokens`], holding `pins` out of the fold.
    pub fn force_compact_with_extra_tokens_and_pins(
        &mut self,
        extra_tokens: usize,
        pins: &[usize],
    ) -> Option<CompactionReport> {
        self.run_compaction_with_pins(true, extra_tokens, pins)
    }

    /// Update the token estimator calibration factor from an observed provider `prompt_tokens`
    /// count so code/JSON-heavy contexts trigger compaction accurately before hitting 400 limits.
    pub fn record_provider_prompt_tokens(&mut self, actual_prompt_tokens: usize, extra_tokens: usize) {
        if actual_prompt_tokens < 200 {
            return;
        }
        let raw_est = estimate_messages_tokens(&self.messages).saturating_add(extra_tokens);
        if raw_est < 200 {
            return;
        }
        let observed = (actual_prompt_tokens as f32 / raw_est as f32).clamp(0.75, 1.60);
        self.token_calibration = (self.token_calibration * 0.70 + observed * 0.30).clamp(0.75, 1.60);
    }

    fn run_compaction(&mut self, force: bool, extra_tokens: usize) -> Option<CompactionReport> {
        self.run_compaction_with_pins(force, extra_tokens, &[])
    }

    fn run_compaction_with_pins(
        &mut self,
        force: bool,
        extra_tokens: usize,
        pins: &[usize],
    ) -> Option<CompactionReport> {
        // Scale extra_tokens and budget check using our calibrated ratio when > 1.0
        // so code-heavy conversations don't under-estimate and overshoot the provider window.
        let scale = self.token_calibration.clamp(0.75, 1.60);
        let effective_extra = if (scale - 1.0).abs() > 0.02 {
            let raw_conv = estimate_messages_tokens(&self.messages);
            let calibrated_total = ((raw_conv.saturating_add(extra_tokens)) as f32 * scale).round() as usize;
            calibrated_total.saturating_sub(raw_conv)
        } else {
            extra_tokens
        };
        let report = compact_messages_with_extra_and_pins(
            &mut self.messages,
            &self.memory_config,
            force,
            effective_extra,
            pins,
        );
        if report.is_some() {
            self.compactions_count += 1;
        }
        report
    }

    /// Estimate token usage across all messages using char/byte-aware weighting (~3.5 chars/token + overhead),
    /// calibrated against observed provider prompt token counts.
    pub fn estimate_tokens(&self) -> usize {
        let raw = estimate_messages_tokens(&self.messages);
        if (self.token_calibration - 1.0).abs() > 0.02 {
            ((raw as f32) * self.token_calibration).round() as usize
        } else {
            raw
        }
    }

    /// Reclaim context immediately by replacing matching read-only `tool` message
    /// outputs with a concise tombstone while keeping assistant/tool pairing intact.
    /// Returns `(evicted_count, freed_bytes)`.
    pub fn apply_evictions(&mut self, reqs: &[ContextEvictionRequest]) -> (usize, usize) {
        if reqs.is_empty() || self.messages.is_empty() {
            return (0, 0);
        }
        // Build lookup map from tool_call_id -> (msg_index, tool_name, target_path)
        let mut call_meta: HashMap<String, (usize, String, Option<String>)> = HashMap::new();
        let mut last_tool_msg_idx = 0usize;
        for (idx, msg) in self.messages.iter().enumerate() {
            if msg.role == "assistant" {
                if let Some(ref tcs) = msg.tool_calls {
                    for tc in tcs {
                        let path_opt = extract_path_arg(&tc.function.arguments);
                        call_meta.insert(tc.id.clone(), (idx, tc.function.name.clone(), path_opt));
                    }
                }
            } else if msg.role == "tool" {
                last_tool_msg_idx = idx;
            }
        }

        // Preserve at least the most recent 4 messages intact for `"stale"` mode so
        // the turn-in-progress never loses what it just inspected unless asked
        // explicitly by `call_ids` or `paths`.
        let stale_cutoff = self.messages.len().saturating_sub(4);
        let mut evicted = 0usize;
        let mut freed = 0usize;

        for req in reqs {
            let mode = req.mode.trim().to_ascii_lowercase();
            let note_suffix = if req.note.trim().is_empty() {
                String::new()
            } else {
                format!(" ({})", cap_chars(&collapse_ws(&req.note), 80))
            };
            let norm_paths: Vec<String> = req
                .paths
                .iter()
                .map(|p| normalize_rel_path(p))
                .filter(|p| !p.is_empty())
                .collect();

            for (idx, msg) in self.messages.iter_mut().enumerate() {
                if msg.role != "tool" {
                    continue;
                }
                let Some(call_id) = msg.tool_call_id.as_deref() else {
                    continue;
                };
                let Some(ref mut content) = msg.content else {
                    continue;
                };
                if content.starts_with(EVICTED_READ_PREFIX) || content == SUPERSEDED_TOMBSTONE {
                    continue;
                }
                let meta = call_meta.get(call_id);
                let tool_name = meta.map(|(_, n, _)| n.as_str()).unwrap_or("");
                let call_path = meta.and_then(|(_, _, p)| p.as_deref());
                let is_readonly = matches!(
                    tool_name,
                    "read_file" | "grep_search" | "list_dir" | "web_fetch" | "web_search"
                );

                let should_evict = match mode.as_str() {
                    "call_ids" => req.call_ids.iter().any(|id| id == call_id),
                    "paths" => {
                        if let Some(cp) = call_path {
                            let ncp = normalize_rel_path(cp);
                            // A path matches itself or a path under it. Plain
                            // `ends_with` matched "mylib.rs" for "lib.rs" -
                            // evicting a different file's result.
                            norm_paths.iter().any(|want| {
                                ncp == *want || ncp.ends_with(&format!("/{}", want))
                            })
                        } else {
                            false
                        }
                    }
                    "all_reads" => is_readonly && idx < last_tool_msg_idx && content.len() > 256,
                    _ => is_readonly && idx < stale_cutoff && content.len() > 512,
                };

                if should_evict {
                    let orig_len = content.len();
                    let label = call_path.unwrap_or(if tool_name.is_empty() { call_id } else { tool_name });
                    let replacement = format!(
                        "{} {}{} - freed {} bytes]",
                        EVICTED_READ_PREFIX, label, note_suffix, orig_len
                    );
                    if replacement.len() < orig_len {
                        freed += orig_len - replacement.len();
                        *content = replacement;
                        evicted += 1;
                    }
                }
            }
        }
        (evicted, freed)
    }
}

fn trigger_tokens_for(memory_config: &MemoryConfig) -> usize {
    let max_tokens = memory_config.max_context_tokens.max(1);
    let pct = (memory_config.auto_compact_threshold_pct as usize).clamp(1, 100);
    (max_tokens.saturating_mul(pct) / 100).max(1)
}

/// Compact a message vector in place according to `memory_config` using tiered pruning and pair-safe folding.
pub fn compact_messages_with_config(
    messages: &mut Vec<ChatMessage>,
    memory_config: &MemoryConfig,
    force: bool,
) -> Option<CompactionReport> {
    compact_messages_with_extra(messages, memory_config, force, 0)
}

/// [`compact_messages_with_config`], with `extra_tokens`: the tokens of payload
/// that rides along with every request but is not part of the conversation -
/// the tool schemas (round-17 critic P2).
///
/// The auto-compact trigger and the fold target are both evaluated against
/// `conversation + extra` - the same number the API will count - so a window
/// the schemas nearly fill on their own compacts the conversation down to what
/// is left of the budget, instead of measuring the conversation alone and
/// overshooting the window forever (wave 8E 1c).
pub fn compact_messages_with_extra(
    messages: &mut Vec<ChatMessage>,
    memory_config: &MemoryConfig,
    force: bool,
    extra_tokens: usize,
) -> Option<CompactionReport> {
    compact_messages_with_extra_and_pins(messages, memory_config, force, extra_tokens, &[])
}

/// [`compact_messages_with_extra`], holding `pin_indices` out of the fold.
///
/// A pin is a message the caller knows the run cannot lose - the CURRENT
/// turn's request. The first user request and the newest RSI directive are
/// already held out; the turn's own request was not, so once enough tool
/// traffic pushed it past the recent window a fold summarized it away and
/// the model kept working from a paraphrase of what it was asked.
///
/// Pins are re-emitted between the summary and the unfolded tail (so the
/// summary stays in front of them and an Undo at the request keeps it), and
/// they are removed from the atomic groups, so no group can fold them
/// together with a neighbouring tool pair.
pub fn compact_messages_with_extra_and_pins(
    messages: &mut Vec<ChatMessage>,
    memory_config: &MemoryConfig,
    force: bool,
    extra_tokens: usize,
    pin_indices: &[usize],
) -> Option<CompactionReport> {
        // A fold is the single most expensive thing this engine does and the
        // one a crash is most likely to be inside, so it is recorded.
        crate::crash_report::note_event(format!(
            "compaction: {} messages, forced={}",
            messages.len(),
            force
        ));

    // Per-message estimates are computed once per mutation phase and reused by
    // the fold loop below, which used to re-estimate the WHOLE vector (re-
    // serializing every tool_calls array with serde_json) once per candidate
    // fold count - quadratic in the number of groups (wave 8E part 2).
    let mut per_msg: Vec<usize> = messages.iter().map(estimate_message_tokens).collect();
    let before_tokens: usize = per_msg.iter().sum();
    let trigger_tokens = trigger_tokens_for(memory_config);
    // What the conversation may use after the non-compactable payload is paid.
    let conv_budget = trigger_tokens.saturating_sub(extra_tokens);
    if !force && before_tokens.saturating_add(extra_tokens) <= trigger_tokens {
        return None;
    }
    if messages.is_empty() {
        return None;
    }

    let start_idx = if messages
        .first()
        .is_some_and(|m| m.role == "system" && !is_working_memory_msg(m))
    {
        1
    } else {
        0
    };

    let preserve = memory_config.preserve_recent_messages;
    let mut recent_start = if preserve == 0 {
        messages.len()
    } else {
        messages.len().saturating_sub(preserve).max(start_idx)
    };

    // Pair-safe boundary: never start the recent window on a `tool` message without its preceding `assistant` `tool_calls`.
    //
    // The rewind is CAPPED. Before this it walked every index it needed, and when
    // the recent window landed inside a run of `tool` messages - which happens
    // every time one assistant message carries more than `preserve_recent_messages`
    // calls, i.e. exactly the parallel-batch case the runtime now encourages - the
    // walk rewound to the very first `assistant`, which can collapse the whole
    // foldable middle to the header messages. That is how `preserve_recent_messages
    // = 8` produced a 3-message fold zone containing the task prompt itself.
    let pair_safe_floor = start_idx + 1;
    while recent_start > pair_safe_floor
        && recent_start < messages.len()
        && messages[recent_start].role == "tool"
    {
        recent_start -= 1;
    }
    // Never leave `recent_start` pointing at a `tool` message (which would orphan tool results
    // if the owning `assistant` message sits in the foldable middle). If the rewind hit
    // `pair_safe_floor` on a `tool` message, either include its immediately preceding `assistant`
    // if that doesn't swallow `start_idx`, or advance past the dangling `tool` run so the entire
    // atomic tool-call group stays together in `middle_idx`.
    if recent_start < messages.len() && messages[recent_start].role == "tool" {
        if recent_start > start_idx
            && messages[recent_start - 1].role == "assistant"
            && messages[recent_start - 1]
                .tool_calls
                .as_ref()
                .is_some_and(|t| !t.is_empty())
        {
            recent_start -= 1;
        } else {
            while recent_start < messages.len() && messages[recent_start].role == "tool" {
                recent_start += 1;
            }
        }
    }

    // The USER'S ORIGINAL REQUEST is never foldable.
    //
    // This is the defect a long-horizon benchmark run proved: the first user
    // message ("find the one line in each of 50 files whose entire text is
    // `MKRD-` followed by five digits; write `found.txt`") survived compaction only
    // as a 140-character echo in the `Goals` bucket, cut at a mid-word boundary -
    // "…whose entire te" - which destroyed both the marker spec and the name of the
    // output file. The model then reconstructed a plausible but wrong task from the
    // truncated sentence and spent 35 of its 38 remaining steps serving it.
    //
    // A 140-char summary of the one thing every turn exists to serve is not a
    // safety margin, it is a single point of failure, and it fails silently. So the
    // request is held live for the whole session, at roughly 150 tokens of context
    // against the 160k-200k a fold reclaims.
    //
    // Prior compaction summaries are excluded: a working-memory message is merged
    // into the NEW block (that is what `merged_existing_wm` is for), so holding it
    // out would leave two summaries in one conversation.
    let user_request_idx = messages[start_idx..recent_start]
        .iter()
        .position(|m| m.role == "user" && !is_working_memory_msg(m))
        .map(|p| p + start_idx);
    let middle_start = match user_request_idx {
        Some(i) => i + 1,
        None => start_idx,
    };

    // The NEWEST RSI directive is never foldable either: it is the run's
    // standing instruction and its safety stop, and a fold that keeps only its
    // header silently retires both. Older copies are superseded by the newest
    // and may fold. Searched from `middle_start` so the pin never duplicates a
    // copy that already sits in the held-out prefix.
    let rsi_pin_idx = (middle_start..recent_start)
        .rev()
        .find(|&i| is_rsi_directive_msg(&messages[i]));

    // The caller's pins (the current turn's request) join the hold-out list.
    // Only messages the fold could actually reach are pinned - a pin already
    // in the held-out prefix or the recent window is kept anyway - and a
    // working-memory block is never pinned: it is merged into the new block,
    // and pinning it too would leave two summaries in one conversation.
    let mut turn_pin_idx: Vec<usize> = Vec::new();
    for &i in pin_indices {
        if i >= middle_start
            && i < recent_start
            && Some(i) != rsi_pin_idx
            && !turn_pin_idx.contains(&i)
            && !is_working_memory_msg(&messages[i])
        {
            turn_pin_idx.push(i);
        }
    }
    turn_pin_idx.sort_unstable();
    // A pin must never split a pair. The only caller pins a user request, but
    // the helper is public: a pinned assistant call takes its replies with it.
    let mut scan = 0usize;
    while scan < turn_pin_idx.len() {
        let idx = turn_pin_idx[scan];
        if messages[idx].role == "assistant"
            && messages[idx]
                .tool_calls
                .as_ref()
                .is_some_and(|t| !t.is_empty())
        {
            let mut j = idx + 1;
            while j < recent_start && messages[j].role == "tool" {
                if !turn_pin_idx.contains(&j) {
                    turn_pin_idx.push(j);
                }
                j += 1;
            }
        }
        scan += 1;
    }
    turn_pin_idx.sort_unstable();
    let is_pinned = |i: usize| Some(i) == rsi_pin_idx || turn_pin_idx.contains(&i);

    // The held-out originals, by index, so the rebuild can also record where
    // each of them lands (a checkpoint may point at one).
    let held_out_idx: Vec<usize> = (start_idx..middle_start)
        .filter(|&i| !is_working_memory_msg(&messages[i]))
        .collect();
    let held_sum: usize = held_out_idx.iter().map(|&i| per_msg[i]).sum();

    let mut pruned_outputs = 0usize;
    let prune_limit = memory_config.prune_tool_outputs_over_bytes;

    // Phase 0: clear old reasoning traces + tombstone trivial / superseded reads in [start_idx, recent_start).
    for msg in &mut messages[start_idx..recent_start] {
        if msg.reasoning_content.is_some() {
            msg.reasoning_content = None;
        }
    }

    // Tier 1: deduplicate stale repeated read-only tool calls superseded by a later
    // identical call OR a later write/edit to the same normalized path.
    let mut call_info_by_id: HashMap<String, (String, String, Option<String>, usize)> = HashMap::new();
    let mut latest_readonly_seq: HashMap<(String, String), usize> = HashMap::new();
    let mut latest_write_path_seq: HashMap<String, usize> = HashMap::new();
    let mut seq_order = 0usize;

    for msg in &messages[start_idx..] {
        if msg.role == "assistant" {
            if let Some(ref tcs) = msg.tool_calls {
                for tc in tcs {
                    seq_order += 1;
                    let norm_path = extract_path_arg(&tc.function.arguments).map(|p| normalize_rel_path(&p));
                    if is_deduplicatable_readonly_call(&tc.function.name, &tc.function.arguments) {
                        let canon = canonical_tool_args(&tc.function.arguments);
                        let key = (tc.function.name.clone(), canon.clone());
                        latest_readonly_seq.insert(key, seq_order);
                        call_info_by_id.insert(
                            tc.id.clone(),
                            (tc.function.name.clone(), canon, norm_path, seq_order),
                        );
                    } else if matches!(tc.function.name.as_str(), "edit_file" | "write_file" | "patch_file") {
                        if let Some(p) = norm_path {
                            latest_write_path_seq.insert(p, seq_order);
                        }
                    }
                }
            }
        }
    }

    for msg in &mut messages[start_idx..recent_start] {
        if msg.role != "tool" {
            continue;
        }
        if let Some(call_id) = msg.tool_call_id.as_deref() {
            if let Some((name, canon_args, norm_path_opt, call_seq)) = call_info_by_id.get(call_id) {
                if latest_readonly_seq
                    .get(&(name.clone(), canon_args.clone()))
                    .is_some_and(|&latest| latest > *call_seq)
                {
                    if let Some(ref mut c) = msg.content {
                        if c != SUPERSEDED_TOMBSTONE && c.len() > SUPERSEDED_TOMBSTONE.len() {
                            *c = SUPERSEDED_TOMBSTONE.to_string();
                            pruned_outputs += 1;
                            continue;
                        }
                    }
                }
                if name == "read_file" {
                    if let Some(ref p) = norm_path_opt {
                        if latest_write_path_seq
                            .get(p)
                            .is_some_and(|&wseq| wseq > *call_seq)
                        {
                            if let Some(ref mut c) = msg.content {
                                if c != MODIFIED_READ_TOMBSTONE
                                    && !c.starts_with(EVICTED_READ_PREFIX)
                                    && c.len() > MODIFIED_READ_TOMBSTONE.len()
                                {
                                    *c = MODIFIED_READ_TOMBSTONE.to_string();
                                    pruned_outputs += 1;
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
        }

        // Phase 1: soft line/anchor-aware pruning for oversized older tool outputs.
        if let Some(ref mut c) = msg.content {
            if c != SUPERSEDED_TOMBSTONE
                && c != MODIFIED_READ_TOMBSTONE
                && !c.starts_with(EVICTED_READ_PREFIX)
                && c.len() > prune_limit
            {
                if let Some(compacted) = smart_prune_tool_output(c, prune_limit) {
                    *c = compacted;
                    pruned_outputs += 1;
                }
            }
        }
    }

    // Re-estimate ONLY the mutated zone [start_idx, recent_start).
    for i in start_idx..recent_start {
        per_msg[i] = estimate_message_tokens(&messages[i]);
    }
    let mut post_stage1_tokens: usize = per_msg.iter().sum();

    // Phase 2 (Progressive pre-fold compression): before discarding turns into
    // working memory, compress medium-zone & oldest-middle tool outputs cleanly so
    // decisions, files, and recent context stay verbatim longer.
    let target_budget_check = if force {
        conv_budget
    } else {
        trigger_tokens.saturating_sub(extra_tokens)
    };
    if post_stage1_tokens > target_budget_check && recent_start > middle_start {
        let phase2_limit = (prune_limit / 2).clamp(180, 480);
        let old_cutoff = middle_start + ((recent_start - middle_start) * 60) / 100;
        let phase2b_limit = (prune_limit / 4).clamp(120, 240);
        let mut p2_changed = false;

        for i in middle_start..recent_start {
            let msg = &mut messages[i];
            if msg.role != "tool" {
                continue;
            }
            let Some(ref mut c) = msg.content else { continue };
            if c == SUPERSEDED_TOMBSTONE
                || c == MODIFIED_READ_TOMBSTONE
                || c.starts_with(EVICTED_READ_PREFIX)
            {
                continue;
            }
            let cap = if i < old_cutoff { phase2b_limit } else { phase2_limit };
            if c.len() > cap {
                if let Some(compacted) = smart_prune_tool_output(c, cap) {
                    *c = compacted;
                    per_msg[i] = estimate_message_tokens(&messages[i]);
                    pruned_outputs += 1;
                    p2_changed = true;
                }
            }
        }
        if p2_changed {
            post_stage1_tokens = per_msg.iter().sum();
        }
    }

    // Stage 2 (Merge working memory + pair-safe atomic group fold).
    //
    // The middle zone is walked BY INDEX from here on. The old version cloned
    // every middle message into a Vec and then cloned them all again into
    // atomic groups, and re-estimated the ENTIRE vector once per candidate
    // fold count - quadratic in the number of groups. Index ranges + prefix
    // sums make each iteration O(1) arithmetic (plus the working-memory build,
    // which is bounded by WORKING_MEMORY_MAX_CHARS on output).
    let suffix_len = messages.len().saturating_sub(recent_start);
    let mut existing_wms: Vec<String> = Vec::new();
    let mut existing_wm_idx: Vec<usize> = Vec::new();
    let mut middle_idx: Vec<usize> = Vec::new();
    // Collect any EXISTING working-memory summary from the whole prunable range,
    // starting at `start_idx` and not `middle_start`: the held-out region is
    // exactly where a prior session summary sits, and it must be merged into the
    // new block rather than dropped on the floor. `middle_idx` stays from
    // `middle_start`, so the held-out originals are never foldable.
    for i in start_idx..recent_start {
        if is_working_memory_msg(&messages[i]) {
            if let Some(ref c) = messages[i].content {
                existing_wms.push(c.clone());
                existing_wm_idx.push(i);
            }
        } else if i >= middle_start && !is_pinned(i) {
            middle_idx.push(i);
        }
    }

    let rsi_pin: Vec<usize> = rsi_pin_idx.into_iter().collect();
    let pinned_sum: usize = rsi_pin
        .iter()
        .chain(turn_pin_idx.iter())
        .map(|&i| per_msg[i])
        .sum();

    let merged_existing_wm = if existing_wms.is_empty() {
        None
    } else {
        Some(existing_wms.join("\n"))
    };

    let groups = partition_atomic_group_ranges(&middle_idx, messages);
    let mut messages_folded = 0usize;

    let fold_target_budget = if force {
        conv_budget
    } else {
        // Reclaim ~25% headroom on auto-compaction to preserve KV prefix cache across turns.
        ((conv_budget as u128 * 75) / 100) as usize
    };
    let should_fold = !groups.is_empty()
        && (post_stage1_tokens.saturating_add(extra_tokens) > trigger_tokens
            || (force && groups.len() > 2));
    // Merging is itself a fold of summaries. With working memory disabled there
    // is nothing to merge them INTO, and the rebuild below would delete every
    // existing summary message - history the operator never asked to drop.
    let should_merge_redundant_wm =
        memory_config.enable_working_memory && existing_wms.len() > 1;

    // Where every old index went, filled by whichever rebuild runs below.
    let mut kept_index_map: Vec<Option<usize>> = Vec::new();

    if should_fold {
        let min_fold = if force && groups.len() > 2 {
            groups.len() - 2
        } else {
            1
        };

        // prefix[i] = sum of per_msg[0..i]; any contiguous range is O(1).
        //
        // It has per_msg.len() + 1 entries, not per_msg.len(): the leading 0 is
        // prefix[0] = the sum of nothing, and it is what makes `prefix[len]` the
        // sum of ALL messages addressable. Without it the last element of the
        // vec is `prefix[len - 1]` and line 448's `prefix[messages.len()]` indexes
        // one past the end - an out-of-bounds panic on the shortest conversations,
        // which is exactly where the pair-safe fold runs first.
        let mut prefix: Vec<usize> = Vec::with_capacity(per_msg.len() + 1);
        prefix.push(0usize);
        let mut acc = 0usize;
        for &t in per_msg.iter() {
            acc += t;
            prefix.push(acc);
        }
        let system_sum = prefix[start_idx] + held_sum + pinned_sum;
        let suffix_sum = prefix[messages.len()] - prefix[recent_start];
        let mut group_sums: Vec<usize> = Vec::with_capacity(groups.len());
        for &(ga, gb) in groups.iter() {
            let mut s = 0usize;
            for &mi in middle_idx[ga..gb].iter() {
                s += per_msg[mi];
            }
            group_sums.push(s);
        }
        let mut group_suffix_sums: Vec<usize> = vec![0usize; group_sums.len() + 1];
        for g in (0..group_sums.len()).rev() {
            group_suffix_sums[g] = group_suffix_sums[g + 1] + group_sums[g];
        }

        // Phase 3: O(G) fold count jump — find the exact minimum `fold_count` using
        // prefix sums + constant WM overhead estimate BEFORE calling
        // `build_working_memory_block`, so we build the summary string AT MOST ONCE
        // (or twice if exact WM size pushes slightly over target).
        let approx_wm_tokens = if memory_config.enable_working_memory { 360 } else { 0 };
        let mut fold_count = min_fold.min(groups.len());
        while fold_count < groups.len() {
            let est = system_sum + group_suffix_sums[fold_count] + suffix_sum + approx_wm_tokens;
            if est <= fold_target_budget {
                break;
            }
            fold_count += 1;
        }

        let mut candidate: Option<ChatMessage> = None;
        if memory_config.enable_working_memory {
            loop {
                let folded: Vec<&ChatMessage> = groups[..fold_count]
                    .iter()
                    .flat_map(|&(ga, gb)| middle_idx[ga..gb].iter())
                    .map(|&mi| &messages[mi])
                    .collect();
                let wm = ChatMessage::user(build_working_memory_block(
                    merged_existing_wm.as_deref(),
                    &folded,
                    memory_config.summarize_compacted_turns,
                ));
                let est = system_sum
                    + group_suffix_sums[fold_count]
                    + suffix_sum
                    + estimate_message_tokens(&wm);
                candidate = Some(wm);
                if est <= fold_target_budget || fold_count >= groups.len() {
                    break;
                }
                fold_count += 1;
            }
        }

        messages_folded = groups[..fold_count].iter().map(|&(ga, gb)| gb - ga).sum();

        // The rebuild is also the only moment where the OLD index of every
        // surviving message is known. Record it: the checkpoint list indexes
        // this vector, and a fold that is not reflected there is an Undo that
        // truncates at a boundary which no longer means what it meant.
        let mut rebuilt: Vec<ChatMessage> = Vec::with_capacity(messages.len());
        let mut map: Vec<Option<usize>> = vec![None; messages.len() + 1];
        for i in 0..start_idx {
            map[i] = Some(rebuilt.len());
            rebuilt.push(messages[i].clone());
        }
        for &i in held_out_idx.iter() {
            map[i] = Some(rebuilt.len());
            rebuilt.push(messages[i].clone());
        }
        for &i in rsi_pin.iter() {
            map[i] = Some(rebuilt.len());
            rebuilt.push(messages[i].clone());
        }
        if memory_config.enable_working_memory {
            let wm_new_idx = rebuilt.len();
            // The old blocks MERGE into this one: only the first still has a
            // slot of its own, the rest were folded into it. Mapping them all
            // onto the merged index made the map many-to-one while its
            // contract promises one old message, one new slot.
            for (n, &i) in existing_wm_idx.iter().enumerate() {
                map[i] = if n == 0 { Some(wm_new_idx) } else { None };
            }
            match candidate {
                Some(wm) => rebuilt.push(wm),
                None => {
                    let folded: Vec<&ChatMessage> = groups[..fold_count]
                        .iter()
                        .flat_map(|&(ga, gb)| middle_idx[ga..gb].iter())
                        .map(|&mi| &messages[mi])
                        .collect();
                    rebuilt.push(ChatMessage::user(build_working_memory_block(
                        merged_existing_wm.as_deref(),
                        &folded,
                        memory_config.summarize_compacted_turns,
                    )));
                }
            }
        } else {
            // No summary is produced in this mode, so an earlier one must not
            // be folded away: it is the only record of history that is already
            // gone. Keep the blocks verbatim instead of deleting them.
            for (wm, &i) in existing_wms.iter().zip(existing_wm_idx.iter()) {
                map[i] = Some(rebuilt.len());
                rebuilt.push(ChatMessage::user(wm.clone()));
            }
        }
        // The turn's own request sits after the summary on purpose: an Undo at
        // this checkpoint must keep the summary (the goal, the open file) and
        // drop the turn.
        for &i in turn_pin_idx.iter() {
            map[i] = Some(rebuilt.len());
            rebuilt.push(messages[i].clone());
        }
        for &(ga, gb) in groups[fold_count..].iter() {
            for &mi in middle_idx[ga..gb].iter() {
                map[mi] = Some(rebuilt.len());
                rebuilt.push(messages[mi].clone());
            }
        }
        for i in recent_start..messages.len() {
            map[i] = Some(rebuilt.len());
            rebuilt.push(messages[i].clone());
        }
        // A checkpoint recorded at the very end of the vector has a home too.
        map[messages.len()] = Some(rebuilt.len());
        *messages = rebuilt;
        kept_index_map = map;
    } else if should_merge_redundant_wm {
        let mut rebuilt: Vec<ChatMessage> = Vec::with_capacity(messages.len());
        let mut map: Vec<Option<usize>> = vec![None; messages.len() + 1];
        for i in 0..start_idx {
            map[i] = Some(rebuilt.len());
            rebuilt.push(messages[i].clone());
        }
        for &i in held_out_idx.iter() {
            map[i] = Some(rebuilt.len());
            rebuilt.push(messages[i].clone());
        }
        for &i in rsi_pin.iter() {
            map[i] = Some(rebuilt.len());
            rebuilt.push(messages[i].clone());
        }
        let wm_new_idx = rebuilt.len();
        // As above: one merged block, one old block that owns it.
        for (n, &i) in existing_wm_idx.iter().enumerate() {
            map[i] = if n == 0 { Some(wm_new_idx) } else { None };
        }
        rebuilt.push(ChatMessage::user(build_working_memory_block(
            merged_existing_wm.as_deref(),
            &[],
            memory_config.summarize_compacted_turns,
        )));
        for &i in turn_pin_idx.iter() {
            map[i] = Some(rebuilt.len());
            rebuilt.push(messages[i].clone());
        }
        for &mi in middle_idx.iter() {
            map[mi] = Some(rebuilt.len());
            rebuilt.push(messages[mi].clone());
        }
        for i in recent_start..messages.len() {
            map[i] = Some(rebuilt.len());
            rebuilt.push(messages[i].clone());
        }
        map[messages.len()] = Some(rebuilt.len());
        *messages = rebuilt;
        kept_index_map = map;
    }

    let mut after_tokens: usize = if should_fold || should_merge_redundant_wm {
        messages.iter().map(estimate_message_tokens).sum()
    } else {
        post_stage1_tokens
    };

    // Wave 8E 1d ("overshot with no way back"): tiers 0-2 and the fold only
    // ever touched [start_idx, recent_start). When the PRESERVED recent window
    // alone (system + working memory + the last `preserve` messages) is over
    // the conversation budget - typically one huge tool result inside it -
    // compaction used to run every turn, fold everything foldable, and still
    // land over the trigger: no way back under the window. Give it one: prune
    // oversized tool outputs inside the recent window too. Only `content` is
    // touched, never message structure, so tool-call pairs stay intact.
    if suffix_len > 0 && after_tokens.saturating_add(extra_tokens) > trigger_tokens {
        let recent_from = messages.len().saturating_sub(suffix_len);
        let mut recent_pruned = 0usize;
        for msg in &mut messages[recent_from..] {
            if msg.role != "tool" {
                continue;
            }
            if let Some(ref mut c) = msg.content {
                if c != SUPERSEDED_TOMBSTONE && c.len() > prune_limit {
                    if let Some(compacted) = smart_prune_tool_output(c, prune_limit) {
                        *c = compacted;
                        recent_pruned += 1;
                    }
                }
            }
        }
        if recent_pruned > 0 {
            pruned_outputs += recent_pruned;
            after_tokens = messages.iter().map(estimate_message_tokens).sum();
        }
    }

    if pruned_outputs > 0 || messages_folded > 0 || after_tokens < before_tokens {
        Some(CompactionReport {
            before_tokens,
            after_tokens,
            messages_folded,
            pruned_outputs,
            kept_index_map,
        })
    } else {
        None
    }
}

/// Estimate token usage for a single message (role + content + serialized tool_calls + overhead).
///
/// `reasoning_content` is deliberately not counted: it stays on the stored
/// message for the transcript, but `build_openai_api_messages` never sends it,
/// so billing it here would over-state every request and compact early.
pub fn estimate_message_tokens(msg: &ChatMessage) -> usize {
    let mut units = weighted_text_units(&msg.role);
    if let Some(ref c) = msg.content {
        units += weighted_text_units(c);
    }
    let mut media_tokens = 0usize;
    for att in &msg.attachments {
        if let Some(ref txt) = att.text_content {
            units += weighted_text_units(txt) + weighted_text_units(&att.name);
        } else {
            media_tokens += match att.kind.as_str() {
                "video" => 1024,
                "audio" => 512,
                "image" => 256,
                _ => 64,
            };
        }
    }
    if let Some(ref id) = msg.tool_call_id {
        units += weighted_text_units(id);
    }
    if let Some(ref tcs) = msg.tool_calls {
        for tc in tcs {
            units += weighted_text_units(&tc.id)
                + weighted_text_units(&tc.r#type)
                + weighted_text_units(&tc.function.name)
                + weighted_text_units(&tc.function.arguments)
                + 28;
        }
    }
    units.saturating_mul(2).div_ceil(7) + media_tokens + MESSAGE_TOKEN_OVERHEAD
}

fn estimate_messages_tokens(messages: &[ChatMessage]) -> usize {
    messages.iter().map(estimate_message_tokens).sum()
}

/// Estimated tokens for a tool schema, the same weighting the message estimate
/// uses.
///
/// The tool list is sent with every request but was counted by NOTHING, so the
/// budget was measured over the conversation alone while the wire request was
/// conversation + system prompt + this. With a small configured window the
/// harness therefore shipped requests several times its own limit, and no
/// amount of compaction could bring the estimate down to it, because the part
/// being left out was the part that could not be compacted (round-17 critic P2:
/// a 2000-token window shipped ~10,900-token requests forever).
pub fn estimate_tool_schema_tools(tools_schema: &serde_json::Value) -> usize {
    // Serialize to the shape actually sent, then weight the text with the same ratio as messages.
    let text = tools_schema.to_string();
    weighted_text_units(&text).saturating_mul(2).div_ceil(7)
}

fn weighted_text_units(s: &str) -> usize {
    let bytes = s.len();
    if bytes == 0 {
        return 0;
    }
    if s.is_ascii() {
        bytes
    } else {
        let chars = s.chars().count();
        (chars + bytes).div_ceil(2)
    }
}

fn extract_path_arg(raw_args: &str) -> Option<String> {
    let val = serde_json::from_str::<Value>(raw_args).ok()?;
    let obj = val.as_object()?;
    for key in ["path", "file", "target_file", "url"] {
        if let Some(s) = obj.get(key).and_then(|v| v.as_str()) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn normalize_rel_path(p: &str) -> String {
    p.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_string()
}

fn is_working_memory_msg(msg: &ChatMessage) -> bool {
    msg.content.as_deref().is_some_and(|c| {
        c.starts_with(WORKING_MEMORY_PREFIX) || c.starts_with(ALT_WORKING_MEMORY_PREFIX)
    })
}

/// Whether `msg` is a working-memory summary block (public form of
/// [`is_working_memory_msg`], for the state layer that owns checkpoints).
pub fn is_working_memory_message(msg: &ChatMessage) -> bool {
    is_working_memory_msg(msg)
}

/// The RSI directive is a run's standing instruction and its safety stop, not a
/// turn's chatter. A fold that keeps only its header retires the goal and the
/// cap silently, so the newest copy is held out of compaction like the first
/// user request.
fn is_rsi_directive_msg(msg: &ChatMessage) -> bool {
    msg.role == "system"
        && msg
            .content
            .as_deref()
            .is_some_and(|c| c.starts_with("[SYSTEM COMMAND DIRECTIVE /rsi]"))
}

fn is_deduplicatable_readonly_call(name: &str, raw_args: &str) -> bool {
    match name {
        "read_file" | "grep_search" | "list_dir" | "web_search" | "web_fetch" => true,
        _ if name.starts_with("mcp_google_ai_search_") => true,
        "browser_ui" => serde_json::from_str::<Value>(raw_args)
            .ok()
            .and_then(|v| {
                v.get("action")
                    .and_then(|a| a.as_str())
                    .map(|a| matches!(a, "snapshot" | "inspect_dom"))
            })
            .unwrap_or(false),
        _ => false,
    }
}

fn canonical_json_value(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut sorted = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.clone(), canonical_json_value(v));
            }
            let mut out = serde_json::Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonical_json_value).collect()),
        other => other.clone(),
    }
}

fn canonical_tool_args(raw_args: &str) -> String {
    if let Ok(val) = serde_json::from_str::<Value>(raw_args) {
        let canon = canonical_json_value(&val);
        if let Ok(s) = serde_json::to_string(&canon) {
            return s;
        }
    }
    raw_args.trim().to_string()
}

fn smart_prune_tool_output(raw: &str, prune_limit: usize) -> Option<String> {
    if raw.len() <= prune_limit {
        return None;
    }

    // A STRUCTURED payload - a JSON object or array - is not a file dump, and the
    // head+tail cut below is wrong for it: a tool result whose useful field sits
    // in the middle (an `error`, a `summary`, a single `result` beside a long
    // `items` list) had that field dropped on the floor. Rebuild it as a
    // shape-preserving summary instead.
    if let Some(json_pruned) = json_aware_prune(raw, prune_limit) {
        return Some(json_pruned);
    }

    let keep_budget = prune_limit.clamp(80, 900);
    let head_budget = keep_budget / 2;
    let tail_budget = keep_budget - head_budget;

    let lines: Vec<&str> = raw.lines().collect();
    let total_lines = lines.len();

    let (head, tail, kept_lines) = if total_lines >= 4 {
        let mut head_lines: Vec<&str> = Vec::new();
        let mut head_bytes = 0usize;
        let mut head_end_line = 0usize;

        for (idx, line) in lines.iter().enumerate() {
            let needed = line.len() + usize::from(!head_lines.is_empty());
            if head_lines.is_empty() || head_bytes + needed <= head_budget {
                if line.len() > head_budget && head_lines.is_empty() {
                    let end = snap_clean_end(line, head_budget);
                    head_lines.push(&line[..end]);
                    head_end_line = idx + 1;
                    break;
                }
                head_lines.push(line);
                head_bytes += needed;
                head_end_line = idx + 1;
            } else {
                break;
            }
        }

        let mut tail_lines_rev: Vec<&str> = Vec::new();
        let mut tail_bytes = 0usize;
        let mut tail_start_line = total_lines;
        for (idx, line) in lines.iter().enumerate().rev() {
            if idx < head_end_line {
                break;
            }
            let needed = line.len() + usize::from(!tail_lines_rev.is_empty());
            if tail_lines_rev.is_empty() || tail_bytes + needed <= tail_budget {
                if line.len() > tail_budget && tail_lines_rev.is_empty() {
                    let start = snap_clean_start(line, line.len().saturating_sub(tail_budget));
                    tail_lines_rev.push(&line[start..]);
                    tail_start_line = idx;
                    break;
                }
                tail_lines_rev.push(line);
                tail_bytes += needed;
                tail_start_line = idx;
            } else {
                break;
            }
        }
        tail_lines_rev.reverse();

        let mut kept = head_lines.len() + tail_lines_rev.len();
        let mut head_str = head_lines.join("\n");
        if head_end_line + 4 < tail_start_line {
            let mut anchors: Vec<String> = Vec::new();
            let mut anchor_bytes = 0usize;
            for (idx, line) in lines[head_end_line..tail_start_line].iter().enumerate() {
                let lt = line.trim();
                if lt.is_empty() || lt.starts_with("//") || lt.starts_with('#') {
                    continue;
                }
                let is_anchor = lt.starts_with("pub fn ")
                    || lt.starts_with("fn ")
                    || lt.starts_with("async fn ")
                    || lt.starts_with("pub async fn ")
                    || lt.starts_with("pub struct ")
                    || lt.starts_with("struct ")
                    || lt.starts_with("impl ")
                    || lt.starts_with("def ")
                    || lt.starts_with("class ")
                    || lt.starts_with("export ")
                    || lt.contains("error[")
                    || lt.contains("FAILED")
                    || lt.contains("panicked");
                if is_anchor {
                    let item = format!("  L{}: {}", head_end_line + idx + 1, cap_chars(lt, 96));
                    if anchor_bytes + item.len() > 260 || anchors.len() >= 4 {
                        break;
                    }
                    anchor_bytes += item.len() + 1;
                    anchors.push(item);
                    kept += 1;
                }
            }
            if !anchors.is_empty() {
                head_str.push_str("\n[Key anchors in omitted middle:]\n");
                head_str.push_str(&anchors.join("\n"));
            }
        }
        (head_str, tail_lines_rev.join("\n"), kept)
    } else {
        // Single huge line or very few lines (e.g. minified JSON or long line + header/footer)
        let mut head_end = snap_clean_end(raw, head_budget.min(raw.len()));
        let mut tail_start = snap_clean_start(raw, raw.len().saturating_sub(tail_budget));
        if head_end >= tail_start {
            return None;
        }

        // Preserve short first/last lines if present
        if let Some(first_nl) = raw.find('\n') {
            if first_nl < head_budget {
                head_end = head_end.max(first_nl);
            }
        }
        if let Some(last_nl) = raw.rfind('\n') {
            if raw.len().saturating_sub(last_nl) < tail_budget {
                tail_start = tail_start.min(last_nl + 1);
            }
        }
        if head_end >= tail_start {
            return None;
        }

        let head_str = raw[..head_end].trim_end_matches('\r');
        let tail_str = raw[tail_start..].trim_start_matches('\r');
        let kept = head_str.lines().count() + tail_str.lines().count();
        (head_str.to_string(), tail_str.to_string(), kept)
    };

    let omitted_bytes = raw.len().saturating_sub(head.len() + tail.len());
    let omitted_lines = total_lines.saturating_sub(kept_lines);

    let compacted = format!(
        "{}\n[Tool output compacted: omitted {} bytes, {} lines]\n{}",
        head, omitted_bytes, omitted_lines, tail
    );

    (compacted.len() < raw.len()).then_some(compacted)
}

/// Detail ladder for the structured prune: how many characters a value may keep
/// VERBATIM, and how many characters a longer value keeps before it collapses to
/// a size marker. Walked most-detailed first; the first rung whose rebuilt
/// payload fits the budget ships, so the summary that reaches the model is the
/// richest one that fits - which is why a short `answer` sitting beside a long
/// `items` survives the cut while the bulk does not.
const JSON_LADDER: [(usize, usize); 6] = [
    (192, 64),
    (128, 48),
    (96, 32),
    (64, 24),
    (48, 16),
    (32, 0),
];
/// A JSON array longer than this keeps its head and tail and marks the middle.
const JSON_ARRAY_HEAD_ITEMS: usize = 4;
const JSON_ARRAY_TAIL_ITEMS: usize = 4;

/// Structure-aware prune for a JSON tool result: keep the shape, drop the bulk.
///
/// The head+tail cut is right for a 10,000-line file read and wrong for
/// structured output, where the field the agent needs (`error`, `summary`,
/// `answer`) routinely sits between two long spans of bulk. Rebuild the payload
/// instead: EVERY key survives, short values survive verbatim (which is where
/// tool answers live), long values keep a prefix and a size marker, and long
/// arrays keep their head and tail with a count marker between them.
///
/// Returns `None` when the payload is not JSON, or when the rebuilt summary is no
/// smaller than the original - the caller then falls back to the head+tail cut,
/// which stays correct for unstructured output.
fn json_aware_prune(raw: &str, prune_limit: usize) -> Option<String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('{') && !trimmed.starts_with('[') {
        return None;
    }
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let keep = prune_limit.clamp(80, 900);

    let mut best: Option<String> = None;
    for &(verbatim_up_to, prefix_chars) in JSON_LADDER.iter() {
        let Ok(rebuilt) = serde_json::to_string(&shrink_json_value(&val, verbatim_up_to, prefix_chars))
        else {
            continue;
        };
        // Rungs get monotonically terser, so the last attempt is the shortest;
        // track the minimum anyway rather than trust the ladder.
        if best.as_ref().map(|b| rebuilt.len() < b.len()).unwrap_or(true) {
            best = Some(rebuilt);
        }
        if best.as_ref().map(|b| b.len() <= keep).unwrap_or(false) {
            break;
        }
    }

    let summary = best?;
    if summary.len() >= raw.len() {
        return None;
    }
    Some(format!(
        "{}\n[Tool output compacted: omitted {} bytes - JSON keys preserved, long values collapsed to a size marker]",
        summary,
        raw.len().saturating_sub(summary.len())
    ))
}

/// Rebuild a JSON value as a bounded summary.
///
/// * objects keep every key (an agent needs to know what a result CONTAINS, not
///   read a byte prefix of it);
/// * string values up to `verbatim_up_to` characters are kept exactly - a tool's
///   answer is nearly always a short string next to a long one;
/// * longer values keep `prefix_chars` characters and the count of what followed;
/// * arrays keep their head and tail and mark the omitted middle.
fn shrink_json_value(val: &Value, verbatim_up_to: usize, prefix_chars: usize) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                out.insert(k.clone(), shrink_json_value(v, verbatim_up_to, prefix_chars));
            }
            Value::Object(out)
        }
        Value::Array(arr) => {
            let bulk_head = JSON_ARRAY_HEAD_ITEMS;
            let bulk_tail = JSON_ARRAY_TAIL_ITEMS;
            if arr.len() <= bulk_head + bulk_tail {
                Value::Array(
                    arr.iter()
                        .map(|v| shrink_json_value(v, verbatim_up_to, prefix_chars))
                        .collect(),
                )
            } else {
                let mut out: Vec<Value> = arr
                    .iter()
                    .take(bulk_head)
                    .map(|v| shrink_json_value(v, verbatim_up_to, prefix_chars))
                    .collect();
                out.push(Value::String(format!(
                    "... {} more items omitted ...",
                    arr.len() - bulk_head - bulk_tail
                )));
                out.extend(
                    arr.iter()
                        .skip(arr.len() - bulk_tail)
                        .map(|v| shrink_json_value(v, verbatim_up_to, prefix_chars)),
                );
                Value::Array(out)
            }
        }
        Value::String(s) => {
            let n = char_len(s);
            if n <= verbatim_up_to {
                Value::String(s.clone())
            } else {
                Value::String(format!(
                    "{}[+{} chars]",
                    take_chars(s, prefix_chars.min(n)),
                    n.saturating_sub(prefix_chars.min(n))
                ))
            }
        }
        other => other.clone(),
    }
}

fn char_len(s: &str) -> usize {
    s.chars().count()
}

/// First `n` characters of `s`, never splitting a char boundary.
fn take_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn snap_clean_end(s: &str, max_bytes: usize) -> usize {
    let limit = floor_char_boundary(s, max_bytes.min(s.len()));
    let window_start = floor_char_boundary(s, limit.saturating_sub(24));
    if let Some(rel) = s[window_start..limit].rfind(|c: char| matches!(c, '\n' | ',' | '}' | ']' | ';' | ' ')) {
        let candidate = window_start + rel + 1;
        if candidate > 0 {
            return candidate;
        }
    }
    limit
}

fn snap_clean_start(s: &str, min_bytes: usize) -> usize {
    let start = ceil_char_boundary(s, min_bytes.min(s.len()));
    let window_end = ceil_char_boundary(s, (start + 24).min(s.len()));
    if let Some(rel) = s[start..window_end].find(|c: char| matches!(c, '\n' | ',' | '{' | '[' | ' ')) {
        let candidate = start + rel + 1;
        if candidate < s.len() {
            return candidate;
        }
    }
    start
}

/// Partition the middle-zone messages - given as indices into the full vector,
/// working-memory blocks excluded - into atomic GROUP RANGES `(start, end)`
/// over `items`, so an `assistant` with `tool_calls` and all its trailing
/// `tool` response messages always move or fold together.
///
/// Wave 8E part 2: this replaces a version returning cloned
/// `Vec<Vec<ChatMessage>>`, which cloned the whole middle zone twice per
/// compaction just so the fold loop could sum it. The walk - and therefore the
/// grouping, including orphan-tool absorption - is identical; the caller reads
/// messages by reference and sums precomputed per-message estimates.
fn partition_atomic_group_ranges(items: &[usize], messages: &[ChatMessage]) -> Vec<(usize, usize)> {
    let mut groups: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < items.len() {
        let msg = &messages[items[i]];
        if msg.role == "assistant" && msg.tool_calls.as_ref().is_some_and(|t| !t.is_empty()) {
            let mut end = i + 1;
            while end < items.len() && messages[items[end]].role == "tool" {
                end += 1;
            }
            groups.push((i, end));
            i = end;
        } else if msg.role == "tool" {
            // Orphan tool result: absorb into the preceding group when there is
            // one (groups tile items[0..i], so the last group ends exactly at
            // `i`), otherwise it stands alone - exactly like the old version.
            if let Some(last) = groups.last_mut() {
                last.1 = i + 1;
            } else {
                groups.push((i, i + 1));
            }
            i += 1;
        } else {
            groups.push((i, i + 1));
            i += 1;
        }
    }
    groups
}

/// The bookkeeping line every working-memory block carries: how many messages
/// went into it. The block is the ONLY thing that survives a fold, so it has to
/// say that it is a summary rather than the conversation, and say how much
/// history it replaced. The old block reported the count only when every bucket
/// came out empty, so an ordinary compaction emitted a block that read as if it
/// were the live transcript.
///
/// The prefix is deliberately stable so `parse_existing_working_memory` can
/// recognise this line on the next compaction and re-emit it instead of
/// quietly re-filing it as `Open Context`.
const WM_FOLD_LINE_PREFIX: &str = "Compacted ";

/// Render the fold-accounting line.
fn working_memory_fold_line(count: usize, summarize_turns: bool) -> String {
    if summarize_turns {
        format!(
            "{WM_FOLD_LINE_PREFIX}{count} earlier messages into this summary; the folded turns are no longer live turns."
        )
    } else {
        format!(
            "{WM_FOLD_LINE_PREFIX}{count} earlier messages; turn summarisation is disabled, so their content was dropped."
        )
    }
}

/// Per-section character budgets for the working-memory block.
///
/// The block used to be assembled and then cut to `WORKING_MEMORY_MAX_CHARS`
/// from the tail, so a busy `Files`/`Tools` list silently truncated whatever
/// came last - the newest decisions, the open questions, the next step. Each
/// section now has its own cap and their sum stays under the block cap, so the
/// skeleton is stable across folds and nothing important is cut mid-section.
const WM_GOALS_CAP: usize = 560;
const WM_CONSTRAINTS_CAP: usize = 560;
const WM_DECISIONS_CAP: usize = 400;
const WM_FILES_CAP: usize = 400;
const WM_TOOLS_CAP: usize = 220;
const WM_OPEN_CAP: usize = 520;
const WM_NEXT_CAP: usize = 260;

fn build_working_memory_block(
    existing_wm: Option<&str>,
    folded: &[&ChatMessage],
    summarize_turns: bool,
) -> String {
    let new_msg_count: usize = folded.len();

    let mut out = String::from(WORKING_MEMORY_PREFIX);
    out.push('\n');
    out.push_str(&working_memory_fold_line(new_msg_count, summarize_turns));

    if !summarize_turns {
        return cap_chars(&out, WORKING_MEMORY_MAX_CHARS);
    }

    let mut goals: Vec<String> = Vec::new();
    let mut constraints: Vec<String> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut tools: Vec<String> = Vec::new();
    let mut decisions: Vec<String> = Vec::new();
    let mut open_context: Vec<String> = Vec::new();
    let mut next_step: Vec<String> = Vec::new();

    if let Some(prev) = existing_wm {
        parse_existing_working_memory(
            prev,
            &mut goals,
            &mut constraints,
            &mut files,
            &mut tools,
            &mut decisions,
            &mut open_context,
            &mut next_step,
        );
    }

    // The last thing the run was doing, so the summary says where to resume
    // rather than only what happened.
    let mut last_state_note: Option<String> = None;

    for msg in folded {
        match msg.role.as_str() {
            "user" => {
                if let Some(ref c) = msg.content {
                    let clean = collapse_ws(c);
                    if !clean.is_empty()
                        && !clean.starts_with(WORKING_MEMORY_PREFIX)
                        && !clean.starts_with(ALT_WORKING_MEMORY_PREFIX)
                    {
                        if looks_like_constraint(&clean) {
                            push_unique(&mut constraints, cap_chars(&clean, 160));
                        }
                        push_unique(&mut goals, cap_chars(&clean, 200));
                    }
                }
            }
            "assistant" => {
                if let Some(ref tcs) = msg.tool_calls {
                    for tc in tcs {
                        if let Some(file_entry) =
                            extract_file_activity(&tc.function.name, &tc.function.arguments)
                        {
                            push_unique(&mut files, file_entry);
                        }
                        let arg_hint = extract_tool_arg_hint(&tc.function.arguments);
                        let entry = if arg_hint.is_empty() {
                            tc.function.name.clone()
                        } else {
                            format!("{}({})", tc.function.name, arg_hint)
                        };
                        push_unique(&mut tools, entry);
                    }
                }
                if let Some(ref c) = msg.content {
                    let clean = collapse_ws(c);
                    if !clean.is_empty() {
                        if is_decision_or_outcome(&clean) {
                            push_unique(&mut decisions, cap_chars(&clean, 160));
                        } else {
                            push_unique(&mut open_context, cap_chars(&clean, 180));
                        }
                        last_state_note = Some(cap_chars(&clean, 160));
                    }
                }
            }
            "tool" => {
                if let Some(ref c) = msg.content {
                    let clean = collapse_ws(c);
                    if !clean.is_empty()
                        && clean != SUPERSEDED_TOMBSTONE
                        && clean != MODIFIED_READ_TOMBSTONE
                        && !clean.starts_with(EVICTED_READ_PREFIX)
                        && !is_low_signal_tool_ack(&clean)
                    {
                        if is_decision_or_outcome(&clean) {
                            push_unique(&mut decisions, cap_chars(&clean, 160));
                        } else {
                            push_unique(&mut open_context, cap_chars(&clean, 180));
                        }
                        last_state_note = Some(cap_chars(&clean, 140));
                    }
                }
            }
            "system" => {
                if let Some(ref c) = msg.content {
                    let clean = collapse_ws(c);
                    if clean.starts_with("[STANDING GOAL]") {
                        push_unique(&mut goals, cap_chars(&clean, 240));
                    } else if clean.starts_with("[SYSTEM COMMAND DIRECTIVE") {
                        let header = clean.split(']').next().unwrap_or(&clean);
                        push_unique(&mut decisions, format!("{}]", cap_chars(header, 120)));
                    }
                }
            }
            _ => {}
        }
    }

    if let Some(note) = last_state_note {
        push_unique(&mut next_step, note);
    }

    trim_bucket_keep_origin(&mut goals, 4);
    trim_bucket_keep_origin(&mut constraints, 4);
    trim_bucket_keep_origin(&mut files, 10);
    trim_bucket_keep_origin(&mut tools, 8);
    trim_vec_tail(&mut decisions, 6);
    trim_vec_tail(&mut open_context, 8);
    trim_vec_tail(&mut next_step, 2);

    // A fixed skeleton, in a fixed order: every fold re-parses the previous
    // block and re-emits it, so a section that only appears when it has items
    // makes the block (and the model's idea of the contract) change shape from
    // fold to fold. The six contract-bearing sections are always present.
    push_wm_section(&mut out, "Goals", &goals, " | ", WM_GOALS_CAP);
    push_wm_section(&mut out, "Constraints", &constraints, " | ", WM_CONSTRAINTS_CAP);
    push_wm_section(&mut out, "Decisions", &decisions, " | ", WM_DECISIONS_CAP);
    push_wm_section(&mut out, "Files", &files, ", ", WM_FILES_CAP);
    if !tools.is_empty() {
        push_wm_section(&mut out, "Tools", &tools, ", ", WM_TOOLS_CAP);
    }
    push_wm_section(&mut out, "Open Context", &open_context, " | ", WM_OPEN_CAP);
    push_wm_section(&mut out, "Next", &next_step, " | ", WM_NEXT_CAP);

    cap_chars(&out, WORKING_MEMORY_MAX_CHARS)
}

/// Append one labelled section, capped on its own so it cannot push a later
/// section out of the block.
fn push_wm_section(out: &mut String, label: &str, items: &[String], sep: &str, cap: usize) {
    out.push('\n');
    out.push_str(label);
    out.push(':');
    if !items.is_empty() {
        out.push(' ');
        out.push_str(&cap_chars(&items.join(sep), cap));
    }
}

/// Whether a user line reads like a standing constraint rather than a task
/// statement. The `Goals` bucket keeps the task; this one exists so "never
/// delete the ledger" is still visible fifty folds later instead of competing
/// with every ordinary note for the tail of `Open Context`.
fn looks_like_constraint(clean: &str) -> bool {
    let lower = clean.to_ascii_lowercase();
    [
        "must",
        "never",
        "do not",
        "don't",
        "only ",
        "required",
        "constraint",
        "at most",
        "no more than",
        "avoid ",
        // Standing rules are usually phrased as an instruction to keep or
        // respect something, not as a prohibition. Without these "respect the
        // 30-minute cap" landed in Goals only, where the 4-slot trim can
        // evict it on a long run.
        "keep ",
        "respect ",
        "always ",
        "ensure ",
        "make sure",
    ]
    .iter()
    .any(|k| lower.contains(k))
}

fn extract_file_activity(tool_name: &str, raw_args: &str) -> Option<String> {
    let verb = match tool_name {
        "read_file" | "list_dir" | "grep_search" => "read",
        "write_file" | "edit_file" | "patch_file" | "create_file" | "delete_file" => "edited",
        _ => return None,
    };
    let val = serde_json::from_str::<Value>(raw_args).ok()?;
    let obj = val.as_object()?;
    for key in ["path", "file", "target_file"] {
        if let Some(p) = obj.get(key).and_then(|v| v.as_str()) {
            let clean = collapse_ws(p);
            if !clean.is_empty() {
                return Some(format!("{} ({})", cap_chars(&clean, 48), verb));
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn parse_existing_working_memory(
    prev: &str,
    goals: &mut Vec<String>,
    constraints: &mut Vec<String>,
    files: &mut Vec<String>,
    tools: &mut Vec<String>,
    decisions: &mut Vec<String>,
    open_context: &mut Vec<String>,
    next_step: &mut Vec<String>,
) {
    for line in prev.lines() {
        let t = line.trim();
        if t.is_empty() || t == WORKING_MEMORY_PREFIX || t == ALT_WORKING_MEMORY_PREFIX {
            continue;
        }
        // The block's own bookkeeping line: re-emitted by the builder with the
        // new count, never re-parsed as conversation. It used to fall through
        // to the catch-all below and get filed as `Open Context`, so a second
        // compaction presented "Compacted 12 earlier messages..." as if it were
        // a thing the user had said.
        if t.starts_with(WM_FOLD_LINE_PREFIX) {
            continue;
        }
        // Every section is accepted under its current label and its historical
        // one: a block written by an older build is still in a live session.
        if let Some(rest) = t.strip_prefix("Goals:").or_else(|| t.strip_prefix("Goal:")) {
            for item in rest.split(" | ") {
                let s = item.trim();
                if !s.is_empty() {
                    push_unique(goals, s.to_string());
                }
            }
        } else if let Some(rest) = t.strip_prefix("Constraints:") {
            for item in rest.split(" | ") {
                let s = item.trim();
                if !s.is_empty() {
                    push_unique(constraints, s.to_string());
                }
            }
        } else if let Some(rest) = t.strip_prefix("Files:") {
            for item in rest.split(", ") {
                let s = item.trim();
                if !s.is_empty() {
                    push_unique(files, s.to_string());
                }
            }
        } else if let Some(rest) = t.strip_prefix("Tools:") {
            for item in rest.split(", ") {
                let s = item.trim();
                if !s.is_empty() {
                    push_unique(tools, s.to_string());
                }
            }
        } else if let Some(rest) = t.strip_prefix("Decisions:") {
            for item in rest.split(" | ") {
                let s = item.trim();
                if !s.is_empty() {
                    push_unique(decisions, s.to_string());
                }
            }
        } else if let Some(rest) = t
            .strip_prefix("Next:")
            .or_else(|| t.strip_prefix("Next step:"))
        {
            for item in rest.split(" | ") {
                let s = item.trim();
                if !s.is_empty() {
                    push_unique(next_step, s.to_string());
                }
            }
        } else if let Some(rest) = t
            .strip_prefix("Open Context:")
            .or_else(|| t.strip_prefix("Open Questions:"))
            .or_else(|| t.strip_prefix("Results:"))
        {
            for item in rest.split(" | ") {
                let s = item.trim();
                if !s.is_empty() {
                    push_unique(open_context, s.to_string());
                }
            }
        } else {
            push_unique(open_context, cap_chars(t, 120));
        }
    }
}

fn is_decision_or_outcome(clean: &str) -> bool {
    let lower = clean.to_ascii_lowercase();
    lower.contains("passed")
        || lower.contains("failed")
        || lower.contains("fixed")
        || lower.contains("verified")
        || lower.contains("created ")
        || lower.contains("updated ")
        || lower.contains("decision:")
        || lower.contains("error:")
}

fn extract_tool_arg_hint(raw_args: &str) -> String {
    if let Ok(val) = serde_json::from_str::<Value>(raw_args) {
        if let Some(obj) = val.as_object() {
            for key in ["path", "file", "command", "query", "url", "action", "name", "pattern"] {
                if let Some(v) = obj.get(key).and_then(|x| x.as_str()) {
                    return cap_chars(&collapse_ws(v), 40);
                }
            }
        }
    }
    cap_chars(&collapse_ws(raw_args), 36)
}

fn is_low_signal_tool_ack(clean: &str) -> bool {
    let lower = clean.to_ascii_lowercase();
    matches!(lower.as_str(), "ok" | "done" | "success" | "true")
}

fn push_unique(vec: &mut Vec<String>, item: String) {
    if !item.is_empty() && !vec.iter().any(|existing| existing == &item) {
        vec.push(item);
    }
}

fn trim_vec_tail(vec: &mut Vec<String>, max_len: usize) {
    if vec.len() > max_len {
        let drop = vec.len() - max_len;
        vec.drain(0..drop);
    }
}

/// Keep the FIRST entry of `vec` plus the `max_len - 1` most recent ones.
///
/// The first entry of a goals/files/tools bucket is its origin - the original
/// user request, or the first file opened - and dropping it is the one loss the
/// fold does not need: the recent tail shows where the work is now, the origin
/// shows what the work is. Oldest-instead-of-first is dropped, never index 0.
fn trim_bucket_keep_origin(vec: &mut Vec<String>, max_len: usize) {
    if max_len == 0 {
        vec.clear();
        return;
    }
    if vec.len() > max_len {
        let drop = vec.len() - max_len;
        vec.drain(1..=drop);
    }
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn cap_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let keep = max_chars.saturating_sub(3);
    let mut out: String = s.chars().take(keep).collect();
    out.push_str("...");
    out
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn ceil_char_boundary(s: &str, mut idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Round-17 critic P2: the tool schemas are sent with every request and were
    /// counted by nothing, so the budget was measured over the conversation alone
    /// and a small window was silently overshot forever with no way to compact
    /// back under it.
    #[test]
    fn tool_schema_tokens_are_counted_in_the_budget() {
        let empty = serde_json::json!([]);
        // `[]` still carries its two characters of envelope, so the floor is the
        // envelope's own weight rather than exactly zero.
        assert!(estimate_tool_schema_tools(&empty) < 3);

        // A realistic tool list has real weight.
        let tools = serde_json::json!([
            {
                "type": "function",
                "function": {
                    "name": "read_file",
                    "description": "Read a file from the workspace and return its contents.",
                    "parameters": { "type": "object", "properties": { "path": { "type": "string" } } }
                }
            }
        ]);
        let n = estimate_tool_schema_tools(&tools);
        assert!(n > 10, "a tool list must have measurable weight, got {n}");
        // And an empty name/description contributes nothing beyond the envelope.
        let hollow = serde_json::json!([{ "type": "function", "function": {} }]);
        assert!(estimate_tool_schema_tools(&hollow) < n);
    }

    fn tc(id: &str, name: &str, args: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            r#type: "function".to_string(),
            function: ToolFunctionCall {
                name: name.to_string(),
                arguments: args.to_string(),
            },
        }
    }

    #[test]
    fn test_estimate_message_tokens_includes_all_fields_and_overhead() {
        let m = ChatMessage::assistant(
            Some("hello world".into()),
            Some("thinking trace".into()),
            Some(vec![tc("c1", "read_file", r#"{"path":"src/main.rs"}"#)]),
        );
        let tok = estimate_message_tokens(&m);
        assert!(tok > MESSAGE_TOKEN_OVERHEAD);

        let cjk = ChatMessage::user("你好世界测试文本");
        assert!(estimate_message_tokens(&cjk) >= MESSAGE_TOKEN_OVERHEAD + 4);
    }

    /// Reasoning is transcript-only: it is kept on the message and never sent,
    /// so it must not be billed against the context budget either.
    #[test]
    fn reasoning_is_kept_on_the_message_but_not_billed() {
        let plain = ChatMessage::assistant(Some("same".into()), None, None);
        let with_reasoning = ChatMessage::assistant(
            Some("same".into()),
            Some("a very long private chain of thought ".repeat(50)),
            None,
        );
        assert_eq!(
            estimate_message_tokens(&plain),
            estimate_message_tokens(&with_reasoning),
            "reasoning is not sent, so it must not be counted"
        );
        assert!(
            with_reasoning.reasoning_content.is_some(),
            "and it stays on the stored message for the transcript"
        );
    }

    #[test]
    fn test_tier1_deduplicates_identical_readonly_calls() {
        let mut msgs = vec![
            ChatMessage::system("System prompt"),
            ChatMessage::user("Check files"),
            ChatMessage::assistant(
                None,
                None,
                Some(vec![
                    tc("call_old_read", "read_file", r#"{"path": "a.rs", "start": 1}"#),
                    tc("call_old_snap", "browser_ui", r#"{"action": "snapshot"}"#),
                ]),
            ),
            ChatMessage::tool("call_old_read", "OLD FILE CONTENT ".repeat(20)),
            ChatMessage::tool("call_old_snap", "OLD SNAPSHOT ".repeat(20)),
            ChatMessage::assistant(
                None,
                None,
                Some(vec![
                    tc("call_new_read", "read_file", r#"{"start":1,"path":"a.rs"}"#),
                    tc("call_new_snap", "browser_ui", r#"{"action":"snapshot"}"#),
                ]),
            ),
            ChatMessage::tool("call_new_read", "FRESH CONTENT"),
            ChatMessage::tool("call_new_snap", "FRESH SNAPSHOT"),
        ];

        let cfg = MemoryConfig {
            max_context_tokens: 128_000,
            auto_compact_threshold_pct: 80,
            preserve_recent_messages: 3,
            prune_tool_outputs_over_bytes: 2048,
            summarize_compacted_turns: true,
            enable_working_memory: true,
            ..MemoryConfig::default()
        };

        let report = compact_messages_with_config(&mut msgs, &cfg, true)
            .expect("force compaction should deduplicate older calls");
        assert_eq!(report.pruned_outputs, 2);
        assert_eq!(
            msgs.iter()
                .find(|m| m.tool_call_id.as_deref() == Some("call_old_read"))
                .and_then(|m| m.content.as_deref()),
            Some(SUPERSEDED_TOMBSTONE)
        );
        assert_eq!(
            msgs.iter()
                .find(|m| m.tool_call_id.as_deref() == Some("call_old_snap"))
                .and_then(|m| m.content.as_deref()),
            Some(SUPERSEDED_TOMBSTONE)
        );
        assert_eq!(
            msgs.iter()
                .find(|m| m.tool_call_id.as_deref() == Some("call_new_read"))
                .and_then(|m| m.content.as_deref()),
            Some("FRESH CONTENT")
        );
    }

    #[test]
    fn test_tier2_smart_line_aware_pruning_and_wm_merge() {
        let multi_line: String = (0..40)
            .map(|i| format!("line_{:02}: some structured output payload value_{}", i, i))
            .collect::<Vec<_>>()
            .join("\n");

        let mut msgs = vec![
            ChatMessage::system("System"),
            ChatMessage::user("[COMPACTED WORKING MEMORY]\nGoals: Initial goal"),
            ChatMessage::user("Second goal"),
            ChatMessage::assistant(
                None,
                None,
                Some(vec![tc("c1", "write_file", r#"{"path":"src/lib.rs"}"#)]),
            ),
            ChatMessage::tool("c1", multi_line),
            ChatMessage::assistant(Some("Updated lib.rs".into()), None, None),
            ChatMessage::user("Final recent check"),
        ];

        let cfg = MemoryConfig {
            max_context_tokens: 200,
            auto_compact_threshold_pct: 50,
            preserve_recent_messages: 1,
            prune_tool_outputs_over_bytes: 200,
            summarize_compacted_turns: true,
            enable_working_memory: true,
            ..MemoryConfig::default()
        };

        let report = compact_messages_with_config(&mut msgs, &cfg, false).unwrap();
        assert!(report.after_tokens < report.before_tokens);
        // Only a single merged working memory block should exist
        let wm_count = msgs.iter().filter(|m| is_working_memory_msg(m)).count();
        assert_eq!(wm_count, 1);
        // Found by kind, not by position: the held-out original request now comes
        // first, so the summary is no longer the message that follows the system
        // prompt. This is the same index-by-position assumption the request fix
        // removed, in the mirror.
        let wm_text = is_working_memory_msg_index(&msgs)
            .and_then(|i| msgs[i].content.clone())
            .unwrap_or_default();
        // And the operator's own request survives as a LIVE message, not only as a
        // 140-char summary.
        assert!(
            msgs.iter().any(|m| {
                !is_working_memory_msg(m) && m.content.as_deref() == Some("Second goal")
            }),
            "the operator's own request must survive compaction as a live message, not only as a 140-char summary: {msgs:?}"
        );
        assert!(wm_text.contains("Initial goal"));
        // "Second goal" is deliberately NOT asserted here: it is the operator's
        // request, so it is held live above rather than folded into a 140-char
        // summary. Asserting it in the block would assert the behaviour that
        // destroyed a long-horizon task.
        assert!(wm_text.contains("Files: src/lib.rs (edited)"));
        assert!(wm_text.contains("Open Context:"));
    }

    #[test]
    fn test_preserve_zero_does_not_panic() {
        let mut ctx = ConversationContext::from_messages(
            vec![
                ChatMessage::system("Sys"),
                ChatMessage::user("Do task"),
                ChatMessage::assistant(Some("Done".into()), None, None),
            ],
            4096,
        )
        .with_memory_config(MemoryConfig {
            max_context_tokens: 10,
            auto_compact_threshold_pct: 50,
            preserve_recent_messages: 0,
            prune_tool_outputs_over_bytes: 100,
            summarize_compacted_turns: true,
            enable_working_memory: true,
            ..MemoryConfig::default()
        });

        let report = ctx.compact_if_needed();
        assert!(report.is_some());
    }

    // ===================================================================
    // Wave 8G: compaction QUALITY. Each test below was written to fail
    // against the pre-wave-8G tree (or to document an invariant the old
    // tree already held, in which case that is said in its comment), then
    // the fix was made. Order follows the spec's priority list.
    // ===================================================================

    /// Deterministic pseudo-random generator: the stress test must be
    /// reproducible, and the lib has no `rand` dependency to lean on.
    struct Lcg(u64);
    impl Lcg {
        fn next_u32(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) as u32
        }
        fn below(&mut self, n: usize) -> usize {
            self.next_u32() as usize % n.max(1)
        }
    }

    /// The API rejects a request when an assistant `tool_calls` entry has no
    /// matching `tool` result, or a `tool` result has no matching call. Both
    /// directions are checked, because compaction can break either.
    fn assert_tool_pairs_intact(msgs: &[ChatMessage]) {
        use std::collections::HashSet;
        let calls: HashSet<&str> = msgs
            .iter()
            .filter(|m| m.role == "assistant")
            .flat_map(|m| m.tool_calls.iter().flatten())
            .map(|t| t.id.as_str())
            .collect();
        let results: HashSet<&str> = msgs
            .iter()
            .filter(|m| m.role == "tool")
            .map(|m| {
                m.tool_call_id
                    .as_deref()
                    .expect("a tool message must carry its call id")
            })
            .collect();
        for r in &results {
            assert!(
                calls.contains(r),
                "ORPHANED tool result {r} survived compaction"
            );
        }
        for c in &calls {
            assert!(
                results.contains(c),
                "tool call {c} lost its result in compaction"
            );
        }
    }

    /// Priority 1: the SYSTEM PROMPT is the first message and it defines the
    /// agent. A fold that swallows it changes the agent and nothing else in
    /// the tree would notice.
    #[test]
    fn system_prompt_survives_aggressive_fold() {
        const SYSTEM: &str =
            "You are Harness, an autonomous agent runtime. NEVER delete files without asking first.";
        let mut msgs = vec![ChatMessage::system(SYSTEM)];
        for i in 0..8 {
            msgs.push(ChatMessage::user(format!("step {i}: keep going")));
            msgs.push(ChatMessage::assistant(
                None,
                Some(format!("deliberating about step {i}")),
                Some(vec![
                    tc(&format!("call_{i}_a"), "read_file", r#"{"path":"a.rs"}"#),
                    tc(&format!("call_{i}_b"), "grep_search", r#"{"pattern":"needle"}"#),
                ]),
            ));
            msgs.push(ChatMessage::tool(
                format!("call_{i}_a"),
                "output a ".repeat(120),
            ));
            msgs.push(ChatMessage::tool(
                format!("call_{i}_b"),
                "output b ".repeat(120),
            ));
            msgs.push(ChatMessage::assistant(
                Some(format!("finished step {i}")),
                None,
                None,
            ));
        }

        let cfg = MemoryConfig {
            max_context_tokens: 800,
            auto_compact_threshold_pct: 50,
            preserve_recent_messages: 2,
            prune_tool_outputs_over_bytes: 400,
            summarize_compacted_turns: true,
            enable_working_memory: true,
            ..MemoryConfig::default()
        };

        // Four successive compactions: the second one folds a vector that
        // ALREADY contains a working-memory block, which is the case that
        // used to be least exercised.
        let mut folded_total = 0usize;
        for _ in 0..4 {
            if let Some(rep) = compact_messages_with_config(&mut msgs, &cfg, false) {
                folded_total += rep.messages_folded;
            }
            assert_eq!(msgs[0].role, "system");
        }
        assert!(folded_total > 0, "this conversation must actually fold");
        assert_eq!(
            msgs[0].content.as_deref(),
            Some(SYSTEM),
            "the system prompt must survive compaction byte-for-byte"
        );
    }

    /// Priority 2: pair integrity under a spread of budgets, not one hand
    /// picked case. 40 conversations x 5 compactions each, auto and forced.
    #[test]
    fn compaction_never_orphans_a_tool_result() {
        let mut rng = Lcg(0x5eed_1234);
        for trial in 0..40 {
            let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("system prompt")];
            let turns = 4 + rng.below(8);
            let mut call_seq = 0usize;
            for _ in 0..turns {
                match rng.below(3) {
                    0 => msgs.push(ChatMessage::user(format!("user turn {}", rng.below(1000)))),
                    1 => msgs.push(ChatMessage::assistant(
                        Some(format!("a note {}", rng.below(100))),
                        None,
                        None,
                    )),
                    _ => {
                        let n = 1 + rng.below(3);
                        let mut calls = Vec::new();
                        let mut ids = Vec::new();
                        for _ in 0..n {
                            call_seq += 1;
                            let id = format!("call_{trial}_{call_seq}");
                            calls.push(tc(&id, "read_file", r#"{"path":"a.rs"}"#));
                            ids.push(id);
                        }
                        msgs.push(ChatMessage::assistant(None, None, Some(calls)));
                        for id in ids {
                            msgs.push(ChatMessage::tool(
                                id,
                                "result payload ".repeat(5 + rng.below(200)),
                            ));
                        }
                    }
                }
            }
            assert_tool_pairs_intact(&msgs);

            let cfg = MemoryConfig {
                max_context_tokens: 60 + rng.below(400),
                auto_compact_threshold_pct: (20 + rng.below(60)) as u8,
                preserve_recent_messages: rng.below(6),
                prune_tool_outputs_over_bytes: 80 + rng.below(600),
                summarize_compacted_turns: rng.below(2) == 0,
                enable_working_memory: true,
                ..MemoryConfig::default()
            };
            for _ in 0..5 {
                let _ = compact_messages_with_config(&mut msgs, &cfg, rng.below(3) == 0);
                assert_tool_pairs_intact(&msgs);
                assert_eq!(msgs[0].content.as_deref(), Some("system prompt"));
            }
        }
    }

    /// Priority 3: the fold throws away history it did not need to throw away.
    /// The ORIGINAL user request is the statement of intent every folded turn
    /// was serving, and a file opened early is usually the file still open;
    /// a wholesale `trim_vec_tail` of each bucket dropped both.
    #[test]
    fn folded_memory_keeps_the_original_goal_and_open_file() {
        const ORIGIN_GOAL: &str = "GOAL: migrate the database schema";
        let mut msgs = vec![ChatMessage::system("system prompt")];
        msgs.push(ChatMessage::user(ORIGIN_GOAL));
        for i in 0..8 {
            msgs.push(ChatMessage::user(format!("follow-up goal {i}")));
            msgs.push(ChatMessage::assistant(
                None,
                None,
                Some(vec![tc(
                    &format!("c{i}"),
                    "read_file",
                    &format!(r#"{{"path":"src/mod{i}.rs"}}"#),
                )]),
            ));
            msgs.push(ChatMessage::tool(
                format!("c{i}"),
                format!("read result {i} ").repeat(30),
            ));
            msgs.push(ChatMessage::assistant(
                Some(format!("inspected mod{i}")),
                None,
                None,
            ));
        }

        let cfg = MemoryConfig {
            max_context_tokens: 400,
            auto_compact_threshold_pct: 50,
            preserve_recent_messages: 2,
            prune_tool_outputs_over_bytes: 400,
            summarize_compacted_turns: true,
            enable_working_memory: true,
            ..MemoryConfig::default()
        };

        let report = compact_messages_with_config(&mut msgs, &cfg, false)
            .expect("this conversation must trigger compaction");
        assert!(report.messages_folded > 6, "most turns should fold");

        // The original request survives as a LIVE message, byte for byte.
        //
        // This test used to assert that the request survived as a line inside the
        // working-memory block - which is precisely the behaviour that cost a
        // long-horizon benchmark run its task. The `Goals` bucket caps an entry at
        // 140 characters, so the statement of intent arrived truncated:
        // "…whose entire te" instead of "…whose entire text is `MKRD-` followed by
        // five digits; write `found.txt`". The marker spec and the output filename
        // were both gone, the model reconstructed a plausible wrong task from the
        // fragment, and it spent 35 of its 38 remaining steps serving that.
        //
        // A 140-character summary of the one thing every turn exists to serve is a
        // single point of failure, and it fails silently. So it is held live.
        let origin = msgs
            .iter()
            .find(|m| m.content.as_deref() == Some(ORIGIN_GOAL) && !is_working_memory_msg(m))
            .unwrap_or_else(|| {
                panic!("the original request must survive the fold as a live message, got: {msgs:?}")
            });
        assert_eq!(
            origin.content.as_deref(),
            Some(ORIGIN_GOAL),
            "the original request must survive BYTE FOR BYTE, not as a truncation"
        );

        // And the summary still carries the rest: the first-opened file and the
        // fold count. The block's position is no longer "right after the system
        // prompt" - the held-out request comes first - so it is found by kind.
        let wm = is_working_memory_msg_index(&msgs)
            .and_then(|i| msgs[i].content.clone())
            .unwrap_or_default();
        assert!(
            wm.contains("src/mod0.rs"),
            "a file opened first is usually still open; it must survive the fold, got:\n{wm}"
        );
        // Sanity: the summary does stay bounded.
        assert!(wm.chars().count() <= WORKING_MEMORY_MAX_CHARS);
    }

    /// The RSI directive is the run's standing instruction AND its safety stop.
    /// A fold used to keep only its header, so in a long run the goal and the
    /// cap fell out of the model's view while the loop kept going. It is now
    /// held live like the first user request, and the newest copy is the one
    /// held: an older one is superseded and may fold.
    #[test]
    fn a_fold_never_drops_the_newest_rsi_directive() {
        const OLD_RSI: &str = "[SYSTEM COMMAND DIRECTIVE /rsi] old directive: wave cap 10";
        const NEW_RSI: &str = "[SYSTEM COMMAND DIRECTIVE /rsi] MANDATORY ORCHESTRATOR + SWARM MODE: \
            the goal is the end condition; 10 waves is the SAFETY STOP for this turn; \
            at the cap report PARTIAL, never done.";

        fn conversation(new_rsi: &str) -> Vec<ChatMessage> {
            let mut msgs = vec![ChatMessage::system("system prompt")];
            msgs.push(ChatMessage::user("ORIGIN: make the RSI loop safe"));
            msgs.push(ChatMessage::system(OLD_RSI));
            for i in 0..6 {
                msgs.push(ChatMessage::user(format!("follow-up {i}")));
                msgs.push(ChatMessage::assistant(
                    None,
                    None,
                    Some(vec![tc(&format!("c{i}"), "read_file", r#"{"path":"a.rs"}"#)]),
                ));
                msgs.push(ChatMessage::tool(format!("c{i}"), "read result ".repeat(40)));
            }
            msgs.push(ChatMessage::system(new_rsi));
            for i in 0..4 {
                msgs.push(ChatMessage::user(format!("later {i}")));
                msgs.push(ChatMessage::assistant(Some(format!("answer {i}")), None, None));
            }
            msgs
        }

        // Both fold modes: with working memory the directive would otherwise be
        // summarized as a header; without it the fold still rebuilds the vector.
        for enable_working_memory in [true, false] {
            let mut msgs = conversation(NEW_RSI);
            let cfg = MemoryConfig {
                max_context_tokens: 500,
                auto_compact_threshold_pct: 50,
                preserve_recent_messages: 2,
                prune_tool_outputs_over_bytes: 400,
                summarize_compacted_turns: true,
                enable_working_memory,
                ..MemoryConfig::default()
            };
            let mut folded = 0usize;
            for _ in 0..3 {
                if let Some(rep) = compact_messages_with_config(&mut msgs, &cfg, false) {
                    folded += rep.messages_folded;
                }
                assert!(
                    msgs.iter().any(|m| m.content.as_deref() == Some(NEW_RSI)),
                    "the newest RSI directive must survive the fold byte for byte \
                     (working_memory={enable_working_memory}): {msgs:?}"
                );
            }
            assert!(folded > 0, "this conversation must actually fold");
        }
    }

    /// Index of the working-memory message, if any.
    fn is_working_memory_msg_index(msgs: &[ChatMessage]) -> Option<usize> {
        msgs.iter().position(|m| is_working_memory_msg(m))
    }

    /// Priority 4: `smart_prune_tool_output` kept a head and a tail and dropped
    /// the middle, which is right for a 10,000-line file read and wrong for a
    /// structured result - a JSON blob, a diff, an error trace - where the
    /// answer is a short value sitting in the middle.
    #[test]
    fn prune_structured_json_keeps_the_answer_in_the_middle() {
        let mut lines: Vec<String> = vec!["{".to_string()];
        for i in 0..18 {
            lines.push(format!(
                "  \"item_{i}\": \"{}\",",
                "filler ".repeat(24)
            ));
        }
        // The value an agent would actually ask for: short, in the MIDDLE.
        lines.push("  \"answer\": \"the magic number is 4471\",".to_string());
        for i in 0..18 {
            lines.push(format!("  \"tail_{i}\": \"{}\",", "filler ".repeat(24)));
        }
        lines.push("  \"z_last\": \"end of payload\"".to_string());
        lines.push("}".to_string());

        let raw = lines.join("\n");
        assert!(raw.len() > 900, "the payload must exceed the prune budget");

        let pruned = smart_prune_tool_output(&raw, 900)
            .expect("an oversized structured payload must be pruned");
        assert!(
            pruned.contains("\"answer\""),
            "pruning a structured result dropped the key it was asked for, got:\n{pruned}"
        );
        assert!(
            pruned.contains("4471"),
            "pruning dropped the value behind the key, got:\n{pruned}"
        );
        assert!(pruned.len() < raw.len(), "pruning must shrink the payload");
        assert!(
            pruned.contains("omitted"),
            "the agent must be told the payload was compacted"
        );
    }

    /// A minified single-line JSON blob is the worst case for a head+tail cut:
    /// the whole payload is ONE line, so keeping a head and a tail of lines keeps
    /// only the first and last ~450 bytes of a single string and everything
    /// between them - including the field the agent wanted - is gone.
    #[test]
    fn prune_minified_json_keeps_the_answer_in_the_middle() {
        // Keys deliberately sorted the way `serde_json` serialises a Map, with
        // the wanted field in the MIDDLE of the byte stream.
        let mut json = String::from("{");
        for i in 0..20 {
            json.push_str(&format!("\"a_pad_{i:02}\":\"{}\",", "p".repeat(120)));
        }
        json.push_str("\"m_answer\":\"the magic number is 4471\",");
        for i in 0..20 {
            json.push_str(&format!("\"z_pad_{i:02}\":\"{}\"{}", "p".repeat(120), if i == 19 { "" } else { "," }));
        }
        json.push('}');
        assert!(json.len() > 900);

        let pruned = smart_prune_tool_output(&json, 900).expect("must prune");
        assert!(
            pruned.contains("4471"),
            "minified JSON pruning lost the middle value, got:\n{pruned}"
        );
        assert!(pruned.contains("\"m_answer\""), "the key itself must survive, got:\n{pruned}");
        // The shape a model needs to reason about the payload must survive.
        assert!(
            pruned.contains("\"a_pad_00\"") && pruned.contains("\"z_pad_19\""),
            "the surviving summary should still show the payload's shape, got:\n{pruned}"
        );
        assert!(pruned.len() < json.len());
    }

    /// Priority 5: the working-memory block is the ONLY thing that survives a
    /// fold, so it has to be readable as a summary rather than as a live turn:
    /// it must say what it is and how many messages were folded. The old block
    /// reported the fold count only when every bucket came out empty.
    #[test]
    fn working_memory_filters_trivial_acks_and_preserves_findings() {
        let mut folded: Vec<ChatMessage> = vec![
            ChatMessage::user("Audit 60 ledger shards"),
            ChatMessage::assistant(Some("Computed checkpoint balance=6550 for acct_a".into()), None, None),
        ];
        for i in 0..8 {
            folded.push(ChatMessage::tool(format!("ack_{i}"), "ok"));
        }
        let refs: Vec<&ChatMessage> = folded.iter().collect();
        let block = build_working_memory_block(None, &refs, true);
        assert!(block.contains("balance=6550"), "expected finding to survive, got:\n{block}");
        assert!(block.chars().count() <= WORKING_MEMORY_MAX_CHARS);
    }

    #[test]
    fn working_memory_block_states_how_many_messages_were_folded() {
        let folded: Vec<ChatMessage> = vec![
            ChatMessage::user("do the thing"),
            ChatMessage::assistant(
                None,
                None,
                Some(vec![tc("c1", "read_file", r#"{"path":"src/a.rs"}"#)]),
            ),
            ChatMessage::tool("c1", "contents of a.rs"),
        ];
        let folded_refs: Vec<&ChatMessage> = folded.iter().collect();

        let block = build_working_memory_block(None, &folded_refs, true);
        assert!(
            block.starts_with(WORKING_MEMORY_PREFIX) || block.starts_with(ALT_WORKING_MEMORY_PREFIX),
            "the block must be tagged as compacted memory, got:\n{block}"
        );
        assert!(
            block.contains("3 earlier messages"),
            "a summarized fold must still state how many messages went into it, got:\n{block}"
        );
        assert!(
            block.contains("not live turns") || block.contains("no longer live"),
            "the block must say the folded turns are gone, not merely older, got:\n{block}"
        );

        // The same for the do-not-summarize path.
        let plain = build_working_memory_block(None, &folded_refs, false);
        assert!(
            plain.contains("3 earlier messages"),
            "the un-summarised path must also state the fold count, got:\n{plain}"
        );

        // A block is re-parsed on the next compaction; its metadata line must
        // not leak into the buckets (it used to land in Open Context).
        let merged = build_working_memory_block(Some(&block), &[], true);
        assert!(
            merged.lines().filter(|l| l.trim_start().starts_with("Compacted ")).count() == 1,
            "the fold-count line must be re-emitted once, not accumulate, got:\n{merged}"
        );
        let open_line = merged
            .lines()
            .find(|l| l.trim_start().starts_with("Open Context:"))
            .expect("the earlier turn's own buckets should survive");
        assert!(
            !open_line.contains("earlier messages"),
            "the metadata line must not be re-parsed as conversation, got:\n{open_line}"
        );
    }

    #[test]
    fn undo_read_evicts_selected_paths_while_preserving_pairing() {
        let mut ctx = ConversationContext::new(4096);
        let big_body = "fn alpha() {}\n".repeat(120);
        ctx.messages.push(ChatMessage::user("inspect src/alpha.rs"));
        ctx.messages.push(ChatMessage::assistant(
            None,
            None,
            Some(vec![ToolCall {
                id: "call_r1".into(),
                r#type: "function".into(),
                function: ToolFunctionCall {
                    name: "read_file".into(),
                    arguments: r#"{"path":"src/alpha.rs"}"#.into(),
                },
            }]),
        ));
        ctx.messages.push(ChatMessage::tool("call_r1", big_body.clone()));
        ctx.messages.push(ChatMessage::user("recent question"));

        let before = ctx.estimate_tokens();
        let (evicted, freed) = ctx.apply_evictions(&[ContextEvictionRequest {
            mode: "paths".into(),
            call_ids: vec![],
            paths: vec!["src/alpha.rs".into()],
            note: "alpha checked".into(),
        }]);
        assert_eq!(evicted, 1);
        assert!(freed > 800);
        assert!(ctx.estimate_tokens() < before);
        assert_eq!(ctx.messages[2].tool_call_id.as_deref(), Some("call_r1"));
        assert!(ctx.messages[2]
            .content
            .as_deref()
            .unwrap()
            .contains("[EVICTED via undo_read: src/alpha.rs (alpha checked)"));
    }

    #[test]
    fn write_supersession_compacts_prior_read_output() {
        let mut msgs = vec![
            ChatMessage::system("system"),
            ChatMessage::user("edit foo.rs"),
            ChatMessage::assistant(
                None,
                None,
                Some(vec![ToolCall {
                    id: "c_read".into(),
                    r#type: "function".into(),
                    function: ToolFunctionCall {
                        name: "read_file".into(),
                        arguments: r#"{"path":"src/foo.rs"}"#.into(),
                    },
                }]),
            ),
            ChatMessage::tool("c_read", "old content line\n".repeat(80)),
            ChatMessage::assistant(
                None,
                None,
                Some(vec![ToolCall {
                    id: "c_edit".into(),
                    r#type: "function".into(),
                    function: ToolFunctionCall {
                        name: "edit_file".into(),
                        arguments: r#"{"path":"src/foo.rs","target":"a","replacement":"b"}"#.into(),
                    },
                }]),
            ),
            ChatMessage::tool("c_edit", "edited ok"),
            ChatMessage::user("latest 1"),
            ChatMessage::assistant(Some("ok".into()), None, None),
        ];
        let mut cfg = MemoryConfig::default();
        cfg.preserve_recent_messages = 2;
        let rep = compact_messages_with_config(&mut msgs, &cfg, true).unwrap();
        assert!(rep.pruned_outputs >= 1);
        assert_eq!(msgs[3].content.as_deref(), Some(MODIFIED_READ_TOMBSTONE));
    }

    /// A working-memory block is the only record of turns that are already
    /// gone. With working memory disabled, a fold must not delete the summaries
    /// earlier folds left behind - it produces no replacement for them.
    #[test]
    fn a_fold_never_deletes_an_existing_summary_when_memory_is_disabled() {
        let mut msgs = vec![
            ChatMessage::system("system"),
            ChatMessage::user("[COMPRESSED WORKING MEMORY]\nEARLIER SUMMARY CONTENT"),
            ChatMessage::user("do the next thing"),
            ChatMessage::assistant(
                None,
                None,
                Some(vec![tc("c1", "read_file", r#"{"path":"a.rs"}"#)]),
            ),
            ChatMessage::tool("c1", "result payload ".repeat(100)),
            ChatMessage::user("and another"),
            ChatMessage::assistant(Some("a final note".into()), None, None),
        ];
        let cfg = MemoryConfig {
            max_context_tokens: 10,
            auto_compact_threshold_pct: 50,
            preserve_recent_messages: 1,
            prune_tool_outputs_over_bytes: 400,
            summarize_compacted_turns: true,
            enable_working_memory: false,
            ..MemoryConfig::default()
        };

        let _ = compact_messages_with_config(&mut msgs, &cfg, true);
        assert!(
            msgs.iter().any(|m| m
                .content
                .as_deref()
                .is_some_and(|c| c.contains("EARLIER SUMMARY CONTENT"))),
            "the only record of folded history was deleted: {msgs:?}"
        );
        assert_tool_pairs_intact(&msgs);
    }

    /// `max_tool_output_bytes` is the contract of `truncate_tool_output`: the
    /// notice is part of the result, so it must be part of the budget.
    #[test]
    fn truncated_tool_output_respects_its_byte_limit() {
        let ctx = ConversationContext::new(200);
        let (out, truncated) = ctx.truncate_tool_output(&"x".repeat(10_000));
        assert!(truncated);
        assert!(out.len() <= 200, "the limit is a limit: {} bytes", out.len());

        // Multi-byte payloads are cut on char boundaries and still fit.
        let cjk = "你好世界".repeat(500);
        let (out, truncated) = ctx.truncate_tool_output(&cjk);
        assert!(truncated);
        assert!(out.len() <= 200, "multibyte: {} bytes", out.len());

        assert_eq!(
            ctx.truncate_tool_output("short"),
            ("short".to_string(), false),
            "a payload under the limit is passed through untouched"
        );
    }

    /// A path eviction names a path, not any string that ends with it:
    /// "lib.rs" must not evict the result of "src/mylib.rs".
    #[test]
    fn path_eviction_matches_a_path_not_a_suffix_of_a_different_one() {        let mut ctx = ConversationContext::new(4096);
        for (id, path) in [("c_lib", "src/lib.rs"), ("c_mylib", "src/mylib.rs")] {
            ctx.messages.push(ChatMessage::assistant(
                None,
                None,
                Some(vec![ToolCall {
                    id: id.into(),
                    r#type: "function".into(),
                    function: ToolFunctionCall {
                        name: "read_file".into(),
                        arguments: format!(r#"{{"path":"{}"}}"#, path),
                    },
                }]),
            ));
            ctx.messages.push(ChatMessage::tool(id, "content ".repeat(200)));
        }

        let (evicted, _) = ctx.apply_evictions(&[ContextEvictionRequest {
            mode: "paths".into(),
            call_ids: vec![],
            paths: vec!["lib.rs".into()],
            note: String::new(),
        }]);
        assert_eq!(evicted, 1, "exactly the named file's result");
        assert!(ctx.messages[1]
            .content
            .as_deref()
            .unwrap()
            .starts_with(EVICTED_READ_PREFIX));
        assert!(!ctx.messages[3]
            .content
            .as_deref()
            .unwrap()
            .starts_with(EVICTED_READ_PREFIX));
    }

    // ===================================================================
    // Long-horizon memory: pins, the checkpoint index map, and the
    // working-memory skeleton.
    // ===================================================================

    /// `rounds` of read/tool/assistant traffic with fat outputs, so a fold
    /// actually has something to reclaim.
    fn long_conversation(rounds: usize, start: usize) -> Vec<ChatMessage> {
        let mut msgs = Vec::new();
        for i in start..start + rounds {
            msgs.push(ChatMessage::user(format!("follow-up {i}: keep auditing")));
            msgs.push(ChatMessage::assistant(
                None,
                None,
                Some(vec![tc(
                    &format!("c{i}"),
                    "read_file",
                    &format!(r#"{{"path":"src/mod{i}.rs"}}"#),
                )]),
            ));
            msgs.push(ChatMessage::tool(
                format!("c{i}"),
                format!("read result {i} ").repeat(40),
            ));
            msgs.push(ChatMessage::assistant(
                Some(format!("inspected mod{i}")),
                None,
                None,
            ));
        }
        msgs
    }

    /// The current turn's request is an instruction, not chatter: once tool
    /// traffic pushes it out of the recent window the fold used to summarize it
    /// away, and the model kept working from a paraphrase of what it was asked.
    /// Pinned, it survives verbatim.
    #[test]
    fn the_current_turn_request_is_never_folded_once_it_leaves_the_recent_window() {
        const TURN_REQUEST: &str =
            "CURRENT TURN: patch only src/engine/context.rs and re-run the memory tests";
        let mut base = vec![
            ChatMessage::system("system prompt"),
            ChatMessage::user("ORIGIN: audit the memory system"),
        ];
        base.extend(long_conversation(14, 0));
        base.push(ChatMessage::user(TURN_REQUEST));
        base.extend(long_conversation(10, 100));

        let cfg = MemoryConfig {
            max_context_tokens: 600,
            auto_compact_threshold_pct: 50,
            preserve_recent_messages: 4,
            prune_tool_outputs_over_bytes: 4096,
            summarize_compacted_turns: true,
            enable_working_memory: true,
            ..MemoryConfig::default()
        };

        // Control: without the pin the fold reaches the request. This is the
        // behaviour the pin exists to prevent, asserted so the test would not
        // pass for a fold that simply never got there.
        let mut unpinned = base.clone();
        compact_messages_with_config(&mut unpinned, &cfg, true).expect("must fold");
        assert!(
            !unpinned
                .iter()
                .any(|m| !is_working_memory_msg(m) && m.content.as_deref() == Some(TURN_REQUEST)),
            "control: the unpinned request is folded away"
        );

        let mut pinned = base;
        let pin = pinned
            .iter()
            .rposition(|m| m.content.as_deref() == Some(TURN_REQUEST))
            .expect("the request is in the conversation");
        compact_messages_with_extra_and_pins(&mut pinned, &cfg, true, 0, &[pin])
            .expect("must fold");
        assert!(
            pinned
                .iter()
                .any(|m| !is_working_memory_msg(m) && m.content.as_deref() == Some(TURN_REQUEST)),
            "the turn's request must survive the fold verbatim: {pinned:?}"
        );
        assert_tool_pairs_intact(&pinned);

        // A pinned assistant call keeps its replies: a pin must never be able
        // to split a pair, even though the only caller pins a user message.
        let mut pair_msgs = vec![ChatMessage::system("system prompt")];
        pair_msgs.push(ChatMessage::user("ORIGIN: start"));
        for i in 0..6 {
            pair_msgs.push(ChatMessage::assistant(
                None,
                None,
                Some(vec![tc(&format!("p{i}"), "read_file", r#"{"path":"a.rs"}"#)]),
            ));
            pair_msgs.push(ChatMessage::tool(format!("p{i}"), "payload ".repeat(80)));
            pair_msgs.push(ChatMessage::assistant(Some(format!("note {i}")), None, None));
        }
        let assistant_pin = pair_msgs
            .iter()
            .position(|m| {
                m.role == "assistant" && m.tool_calls.as_ref().is_some_and(|t| !t.is_empty())
            })
            .unwrap();
        compact_messages_with_extra_and_pins(&mut pair_msgs, &cfg, true, 0, &[assistant_pin])
            .expect("must fold");
        assert_tool_pairs_intact(&pair_msgs);
    }

    /// The rebuild is the only moment the old index of every survivor is
    /// known. The map it reports must be exact - the checkpoint remap trusts
    /// it to move Undo boundaries - and injective, since two old messages can
    /// never become one new message.
    #[test]
    fn a_fold_reports_where_every_surviving_message_moved() {
        let mut msgs = vec![
            ChatMessage::system("system prompt"),
            ChatMessage::user("ORIGIN: keep this"),
        ];
        msgs.extend(long_conversation(12, 0));
        let old = msgs.clone();
        let cfg = MemoryConfig {
            // Big enough that the progressive phase-2 pruner does not touch
            // anything: every surviving message must come back BYTE-IDENTICAL,
            // so the map can be checked exactly. `force` still folds.
            max_context_tokens: 200_000,
            auto_compact_threshold_pct: 50,
            preserve_recent_messages: 3,
            prune_tool_outputs_over_bytes: 1_000_000,
            summarize_compacted_turns: true,
            enable_working_memory: true,
            ..MemoryConfig::default()
        };
        let rep = compact_messages_with_config(&mut msgs, &cfg, true).expect("must fold");

        assert_eq!(
            rep.kept_index_map.len(),
            old.len() + 1,
            "one entry per old message plus the end sentinel"
        );
        assert_eq!(
            rep.kept_index_map[old.len()],
            Some(msgs.len()),
            "the end sentinel maps to the new end"
        );

        let mut seen = std::collections::HashSet::new();
        let mut none_count = 0;
        for (i, slot) in rep.kept_index_map.iter().enumerate().take(old.len()) {
            match slot {
                Some(j) => {
                    assert!(*j < msgs.len(), "index {i} mapped out of range");
                    assert!(seen.insert(*j), "index {j} is claimed by two old messages");
                    assert_eq!(
                        serde_json::to_string(&msgs[*j]).unwrap(),
                        serde_json::to_string(&old[i]).unwrap(),
                        "message {i} was reported at {j} but that slot holds a different message"
                    );
                }
                None => none_count += 1,
            }
        }
        assert!(none_count > 0, "this conversation must have folded something");
    }

    /// Two existing summary blocks merge into ONE new block. The map is
    /// old-index -> new-slot: claiming the merged slot for both old blocks is a
    /// lie the checkpoint remap would trust. The first block owns the merged
    /// slot; the rest were folded into it and map to nothing.
    #[test]
    fn a_merged_working_memory_block_owns_one_old_index() {
        let mut msgs = vec![
            ChatMessage::system("system prompt"),
            ChatMessage::user("ORIGIN: keep this"),
            ChatMessage::user(format!(
                "{WORKING_MEMORY_PREFIX}\nGoals: first {}",
                "detail ".repeat(30)
            )),
            ChatMessage::user(format!(
                "{WORKING_MEMORY_PREFIX}\nGoals: second {}",
                "detail ".repeat(30)
            )),
        ];
        msgs.extend(long_conversation(12, 0));
        let old = msgs.clone();
        let cfg = MemoryConfig {
            max_context_tokens: 200_000,
            auto_compact_threshold_pct: 50,
            preserve_recent_messages: 3,
            prune_tool_outputs_over_bytes: 1_000_000,
            summarize_compacted_turns: true,
            enable_working_memory: true,
            ..MemoryConfig::default()
        };
        let rep = compact_messages_with_config(&mut msgs, &cfg, true).expect("must fold");

        let wm_old: Vec<usize> = (0..old.len())
            .filter(|&i| is_working_memory_message(&old[i]))
            .collect();
        assert_eq!(wm_old.len(), 2, "the fixture must carry two old blocks");
        let survivors = wm_old
            .iter()
            .filter(|&&i| rep.kept_index_map[i].is_some())
            .count();
        assert_eq!(
            survivors, 1,
            "one merged block cannot be the destination of two old messages"
        );

        let mut seen = std::collections::HashSet::new();
        for (i, slot) in rep.kept_index_map.iter().enumerate().take(old.len()) {
            if let Some(j) = slot {
                assert!(seen.insert(*j), "old index {i} claims slot {j} twice");
            }
        }
    }

    /// The constraint classifier is a keyword net, and it is lossy in both
    /// directions: a standing rule phrased without any keyword lands only in
    /// Goals, where the origin-plus-recent trim can evict it on a long run.
    /// These are the documented cases, not an oracle.
    #[test]
    fn constraint_classification_recognises_keep_and_respect_phrasing() {
        assert!(looks_like_constraint("respect the 30-minute cap"));
        assert!(looks_like_constraint("always keep the ledger intact"));
        assert!(looks_like_constraint("ensure found.txt is written last"));
        assert!(looks_like_constraint("never delete the ledger"));
        // The known gap: no keyword, so no constraint bucket - it stays a Goal.
        assert!(!looks_like_constraint("the ledger stays intact"));
    }

    /// The block is the only thing that outlives a fold, and it is re-parsed
    /// and re-emitted by every later fold. It must keep a stable skeleton -
    /// goal, constraints, decisions, files, open questions, next step - or a
    /// 300-turn run slowly loses its contract one re-parse at a time.
    #[test]
    fn the_working_memory_keeps_its_skeleton_and_contract_across_many_folds() {
        const ORIGIN: &str = "ORIGIN GOAL: reconcile the ledger and write found.txt";
        const CONSTRAINT: &str = "CONSTRAINT: never delete the ledger file; only append to it";
        const OPEN_FILE: &str = "src/ledger_core.rs";
        let mut msgs = vec![
            ChatMessage::system("system prompt"),
            ChatMessage::user(ORIGIN),
            ChatMessage::user(CONSTRAINT),
            ChatMessage::assistant(
                None,
                None,
                Some(vec![tc(
                    "c_open",
                    "read_file",
                    &format!(r#"{{"path":"{OPEN_FILE}"}}"#),
                )]),
            ),
            ChatMessage::tool("c_open", "ledger contents ".repeat(60)),
        ];
        msgs.extend(long_conversation(16, 0));
        msgs.push(ChatMessage::assistant(
            Some("Next I will verify the ledger checksum".into()),
            None,
            None,
        ));

        let cfg = MemoryConfig {
            max_context_tokens: 700,
            auto_compact_threshold_pct: 50,
            preserve_recent_messages: 4,
            prune_tool_outputs_over_bytes: 4096,
            summarize_compacted_turns: true,
            enable_working_memory: true,
            ..MemoryConfig::default()
        };

        for round in 0..4 {
            // Each round adds fresh conversation, so every round must fold
            // again - the point is the re-parse/re-emit cycle, not one fold.
            msgs.extend(long_conversation(6, 1000 + round * 10));
            let rep = compact_messages_with_config(&mut msgs, &cfg, true)
                .unwrap_or_else(|| panic!("round {round} must fold"));
            assert!(rep.messages_folded > 0);

            // The origin request is held live, byte for byte, every time.
            assert!(
                msgs.iter()
                    .any(|m| !is_working_memory_msg(m) && m.content.as_deref() == Some(ORIGIN)),
                "round {round}: the origin goal was folded away: {msgs:?}"
            );

            let wm = is_working_memory_msg_index(&msgs)
                .and_then(|i| msgs[i].content.clone())
                .unwrap_or_default();
            // The constraint and the first-opened file survive the re-parse.
            assert!(
                wm.contains("never delete the ledger"),
                "round {round}: the constraint was lost, got:\n{wm}"
            );
            assert!(
                wm.contains(OPEN_FILE),
                "round {round}: the open file was lost, got:\n{wm}"
            );
            // The skeleton is complete and in a fixed order.
            let labels = [
                "Goals:",
                "Constraints:",
                "Decisions:",
                "Files:",
                "Open Context:",
                "Next:",
            ];
            let mut last = 0usize;
            for label in labels {
                let needle = format!("\n{label}");
                let pos = wm
                    .find(&needle)
                    .unwrap_or_else(|| panic!("round {round}: missing {label} in:\n{wm}"));
                assert!(
                    pos >= last,
                    "round {round}: {label} moved out of the skeleton's order"
                );
                last = pos;
            }
            // The next step is carried forward, not silently emptied.
            assert!(
                wm.lines()
                    .any(|l| l.starts_with("Next: ") && l.len() > "Next: ".len()),
                "round {round}: no next step, got:\n{wm}"
            );
            // And the block stays bounded, with its bookkeeping line emitted once.
            assert!(wm.chars().count() <= WORKING_MEMORY_MAX_CHARS);
            assert_eq!(
                wm.lines()
                    .filter(|l| l.trim_start().starts_with(WM_FOLD_LINE_PREFIX))
                    .count(),
                1,
                "round {round}: the fold line must not accumulate"
            );
        }
    }

    /// A section is capped on its own so it cannot push a later section out of
    /// the block: the old block was assembled whole and cut from the tail,
    /// which is exactly where the newest decisions and the next step live.
    #[test]
    fn a_busy_section_does_not_truncate_the_sections_after_it() {
        let mut folded: Vec<ChatMessage> = Vec::new();
        // Every bucket filled past the point where their sum exceeds the block
        // cap, so the old tail cut would land inside the open context.
        for i in 0..12 {
            folded.push(ChatMessage::user(format!(
                "goal {i} {}",
                "scope ".repeat(50)
            )));
            folded.push(ChatMessage::assistant(
                None,
                None,
                Some(vec![tc(
                    &format!("f{i}"),
                    "read_file",
                    &format!(r#"{{"path":"src/very/deep/module_{i}.rs"}}"#),
                )]),
            ));
            folded.push(ChatMessage::assistant(
                Some(format!("fixed {i} {}", "outcome ".repeat(40))),
                None,
                None,
            ));
            folded.push(ChatMessage::assistant(
                Some(format!("note {i} {}", "context ".repeat(40))),
                None,
                None,
            ));
        }
        folded.push(ChatMessage::assistant(
            Some("FINAL NEXT STEP: re-run the ledger checksum".into()),
            None,
            None,
        ));
        let refs: Vec<&ChatMessage> = folded.iter().collect();
        let block = build_working_memory_block(None, &refs, true);
        assert!(
            block.contains("FINAL NEXT STEP"),
            "the newest note was cut off the tail of the block:\n{block}"
        );
        assert!(block.contains("\nNext: "));
        assert!(block.chars().count() <= WORKING_MEMORY_MAX_CHARS);
    }
}
