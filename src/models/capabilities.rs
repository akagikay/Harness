use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningSupport {
    /// Model exposes user-selectable reasoning/thinking effort levels.
    Configurable,
    /// Model always reasons internally and does not expose selectable effort levels.
    Fixed,
    /// Standard model that does not expose reasoning effort controls.
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelReasoningSpec {
    pub support: ReasoningSupport,
    /// Exact ordered levels supported by the model (e.g. ["low", "medium", "high"]).
    /// Empty when `support` is `Fixed` or `None`.
    pub levels: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_level: Option<String>,
    /// Where capability detection came from: "api_metadata", "model_family", or "default".
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectiveReasoningAction {
    /// Model does not support configurable reasoning parameters; omit parameter completely.
    Omit,
    /// Model supports disabling reasoning explicitly (requested "none").
    Disable,
    /// Send the selected effort level (guaranteed to belong to the model's exposed levels).
    Effort(String),
}

fn normalize_level(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" | "disabled" | "false" => "none".to_string(),
        "med" => "medium".to_string(),
        "min" => "minimal".to_string(),
        other => other.to_string(),
    }
}

fn push_unique_levels(raw_levels: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw_levels {
        if let Some(s) = item.as_str() {
            let norm = normalize_level(s);
            if !norm.is_empty() && !out.iter().any(|existing: &String| existing == &norm) {
                out.push(norm);
            }
        }
    }
    out
}

fn extract_explicit_api_levels(item: &Value) -> Option<Vec<String>> {
    let candidate_arrays = [
        item.get("reasoning_effort_levels"),
        item.get("supported_reasoning_efforts"),
        item.get("thinking_levels"),
        item.get("reasoning").and_then(|r| r.get("levels")),
        item.get("reasoning").and_then(|r| r.get("efforts")),
        item.get("thinking").and_then(|t| t.get("levels")),
    ];

    for arr_opt in candidate_arrays {
        if let Some(arr) = arr_opt.and_then(|v| v.as_array()) {
            let levels = push_unique_levels(arr);
            if !levels.is_empty() {
                return Some(levels);
            }
        }
    }
    None
}

fn infer_family_spec(model_id: &str) -> ModelReasoningSpec {
    let lower = model_id.trim().to_ascii_lowercase();
    let short = lower.rsplit('/').next().unwrap_or(&lower);

    // 1. Fixed always-on reasoning models (never expose selectable effort levels)
    let is_fixed_r1 = short.contains("deepseek-r1")
        || short.ends_with("-r1")
        || short == "r1"
        || short.starts_with("qwq")
        || short.contains("marco-o1")
        || short.contains("skywork-o1");
    if is_fixed_r1 {
        return ModelReasoningSpec {
            support: ReasoningSupport::Fixed,
            levels: Vec::new(),
            default_level: None,
            source: "model_family".to_string(),
        };
    }

    // 2. Grok 3 Mini exposes strictly ["low", "high"]
    if short.contains("grok-3-mini") {
        return ModelReasoningSpec {
            support: ReasoningSupport::Configurable,
            levels: vec!["low".into(), "high".into()],
            default_level: Some("high".into()),
            source: "model_family".to_string(),
        };
    }

    // 3. GPT-5.1 / GPT-5.2 series expose none..high
    if short.starts_with("gpt-5.1") || short.starts_with("gpt-5.2") || short.contains("gpt-5.1") || short.contains("gpt-5.2") {
        return ModelReasoningSpec {
            support: ReasoningSupport::Configurable,
            levels: vec!["none".into(), "minimal".into(), "low".into(), "medium".into(), "high".into()],
            default_level: Some("medium".into()),
            source: "model_family".to_string(),
        };
    }

    // 4. GPT-5 series expose ["minimal", "low", "medium", "high"] (no "none")
    if short.starts_with("gpt-5") || short.contains("gpt-5-") {
        return ModelReasoningSpec {
            support: ReasoningSupport::Configurable,
            levels: vec!["minimal".into(), "low".into(), "medium".into(), "high".into()],
            default_level: Some("medium".into()),
            source: "model_family".to_string(),
        };
    }

    // 5. OpenAI o-series & gpt-oss expose strictly ["low", "medium", "high"] (no "none")
    let is_openai_low_med_high = short == "o1"
        || short.starts_with("o1-")
        || short == "o3"
        || short.starts_with("o3-")
        || short == "o4"
        || short.starts_with("o4-")
        || short.contains("codex-mini")
        || short.contains("gpt-oss");
    if is_openai_low_med_high {
        return ModelReasoningSpec {
            support: ReasoningSupport::Configurable,
            levels: vec!["low".into(), "medium".into(), "high".into()],
            default_level: Some("medium".into()),
            source: "model_family".to_string(),
        };
    }

    // 6. Gemini 2.5 Pro & Gemini 3 Pro expose strictly ["low", "medium", "high"]
    if short.contains("gemini-2.5-pro") || short.contains("gemini-3-pro") || short.contains("gemini-3.") {
        return ModelReasoningSpec {
            support: ReasoningSupport::Configurable,
            levels: vec!["low".into(), "medium".into(), "high".into()],
            default_level: Some("medium".into()),
            source: "model_family".to_string(),
        };
    }

    // 7. Toggleable + budgeted reasoning models:
    //    Gemini 2.5 Flash / 2.0 Thinking, Claude 3.7 / 4+, Qwen3 (unless explicit -instruct non-thinking),
    //    DeepSeek V3.1/V3.2/Reasoner, Nemotron reasoning/nano models, Kimi thinking, Magistral, Step-5
    let is_non_thinking_qwen = short.contains("qwen3") && short.contains("-instruct");
    let is_toggleable_reasoning = (!is_non_thinking_qwen && short.contains("qwen3"))
        || short.contains("gemini-2.5-flash")
        || short.contains("gemini-2.0-flash-thinking")
        || short.contains("claude-3-7")
        || short.contains("claude-3.7")
        || short.contains("claude-sonnet-4")
        || short.contains("claude-opus-4")
        || short.contains("claude-haiku-4")
        || short.contains("claude-4")
        || short.contains("deepseek-reasoner")
        || short.contains("deepseek-v3.1")
        || short.contains("deepseek-v3.2")
        || short.contains("deepseek-v4")
        || short.contains("magistral")
        || short.contains("kimi-k2-thinking")
        || short.contains("glm-4.5")
        || short.contains("glm-z1")
        || (short.contains("nemotron") && (short.contains("reasoning") || short.contains("nano") || short.contains("super") || short.contains("ultra")))
        || short.contains("thinking")
        || short.ends_with("-reasoning")
        || short.contains("step-5");

    if is_toggleable_reasoning {
        return ModelReasoningSpec {
            support: ReasoningSupport::Configurable,
            levels: vec!["none".into(), "low".into(), "medium".into(), "high".into()],
            default_level: Some("high".into()),
            source: "model_family".to_string(),
        };
    }

    // 8. Standard non-reasoning models (Gemma, Llama, Mistral Large, Mixtral, GPT-4o, DeepSeek Chat/V3 base, MiniMax, etc.)
    ModelReasoningSpec {
        support: ReasoningSupport::None,
        levels: Vec::new(),
        default_level: None,
        source: "model_family".to_string(),
    }
}

/// Modality & tool capabilities detected from provider metadata and model family.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelModalityCaps {
    pub text: bool,
    pub vision: bool,
    pub video: bool,
    pub audio: bool,
    pub files: bool,
    pub pdf: bool,
    pub tools: bool,
    pub source: String,
}

/// Combined model capabilities (reasoning controls, context window, and modalities).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelCapabilities {
    pub reasoning: ModelReasoningSpec,
    pub max_context_tokens: usize,
    pub modalities: ModelModalityCaps,
}

const DEFAULT_CONTEXT_WINDOW: usize = 128_000;
const MIN_PLAUSIBLE_CONTEXT_WINDOW: usize = 1024;
/// Upper bound for a context window a provider reports.
///
/// 1M-token windows are ordinary now (Gemini, Claude `1m`, Qwen `1m`) and 2M is
/// the largest one a shipping model states (Gemini 1.5 Pro), so a figure above
/// 2M is far more likely to be a byte count, a vocabulary size or a stray u64
/// than a token window. The family table below is deliberately NOT filtered by
/// this: it is a guess keyed on an id, not a claim the provider made.
const MAX_PLAUSIBLE_CONTEXT_WINDOW: usize = 2_097_152;

fn parse_plausible_context_len(val: &Value) -> Option<usize> {
    let raw = if let Some(n) = val.as_u64() {
        usize::try_from(n).ok()
    } else if let Some(n) = val.as_i64() {
        usize::try_from(n).ok()
    } else if let Some(f) = val.as_f64() {
        // Providers also spell a window as a JSON float (`1048576.0`); only
        // an integral one is a token count.
        if !f.is_finite() || f < 0.0 || f.fract() != 0.0 {
            None
        } else {
            Some(f as usize)
        }
    } else if let Some(s) = val.as_str() {
        // `"1,048,576"`, `"1_048_576"`, `"128k"` and `"1m"` are all spellings
        // providers use for the same number; a suffix must still land whole.
        let cleaned: String = s.chars().filter(|c| *c != ',' && *c != '_').collect();
        let cleaned = cleaned.trim();
        let (num_part, multiplier) = if let Some(stripped) = cleaned.strip_suffix(['k', 'K']) {
            (stripped, 1_000.0)
        } else if let Some(stripped) = cleaned.strip_suffix(['m', 'M']) {
            (stripped, 1_000_000.0)
        } else {
            (cleaned, 1.0)
        };
        let parsed: f64 = num_part.trim().parse().ok()?;
        if !parsed.is_finite() || parsed < 0.0 {
            None
        } else {
            let scaled = parsed * multiplier;
            let rounded = scaled.round();
            ((scaled - rounded).abs() < 1e-6 && rounded >= 0.0)
                .then_some(rounded as usize)
        }
    } else {
        None
    }?;
    (MIN_PLAUSIBLE_CONTEXT_WINDOW..=MAX_PLAUSIBLE_CONTEXT_WINDOW)
        .contains(&raw)
        .then_some(raw)
}

fn has_delimited_token(s: &str, token: &str) -> bool {
    s.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| part == token)
}

/// Infer a model's context window (in tokens) from live API metadata first, falling back to model family.
/// The context window a PROVIDER actually reported for a model, if it did.
///
/// `infer_model_context_window` guesses for anything it does not recognise, and
/// that guess used to be serialised into `/api/models/*` as if the provider had
/// said it - so the picker showed "128.0k" for models whose window nobody knows.
/// A guess is still the right number for the internal compaction budget, so it
/// stays available through `infer_model_context_window`; this is what the API
/// reports, and it is `None` whenever the answer is not a fact.
///
/// BOTH readers below (`reported_model_context_window` and
/// `infer_known_model_context_window`) call `extract_reported_context_window`,
/// so there is exactly one place that knows where a provider states a window.
pub fn reported_model_context_window(api_item: Option<&Value>) -> Option<usize> {
    api_item.and_then(extract_reported_context_window)
}

/// The keys a provider has used, at the TOP level of a `/v1/models` entry, to
/// state a model's context window. Order is the precedence: it is the order the
/// original flat-only reader used, and it must stay first so every existing
/// answer is byte-for-byte the same.
const FLAT_CONTEXT_KEYS: &[&str] = &[
    "context_length",
    "max_context_length",
    "context_window",
    "max_model_len",
    "input_token_limit",
    "max_input_tokens",
];

/// Objects providers nest metadata in. NVIDIA NIM's entries in particular carry
/// `metadata` (and sometimes `model_info`, `capabilities`, ...), and the real
/// window sits in there under a name the flat list above never looked at.
const NESTED_CONTEXT_OBJECTS: &[&str] = &[
    "metadata",
    "model_info",
    "provider",
    "capabilities",
    "spec",
    "properties",
    "info",
    "details",
    "attributes",
    "config",
    "settings",
    "meta",
    "model_metadata",
    "model_config",
    "parameters",
    "defaults",
    "limits",
    "limit",
];

/// Extra spellings for the same idea, read INSIDE the nested objects and inside
/// `limits`-style arrays. Never read at the top level: adding them to the flat
/// list would risk changing answers that only ever had the flat keys to look at.
const WIDE_CONTEXT_KEYS: &[&str] = &[
    "max_sequence_length",
    "max_seq_len",
    "max_position_embeddings",
    "context_size",
    "max_context_tokens",
    "inputTokenLimit",
    "max_ctx",
    "max_context",
    "token_limit",
    // Additional provider spellings (Hugging Face, llama.cpp, vLLM, gateways).
    "max_model_length",
    "model_max_length",
    "max_context_window",
    "context_window_size",
    "max_context_size",
    "context_token_limit",
    "context_limit",
    "max_prompt_tokens",
    "prompt_token_limit",
    "max_input_length",
    "max_input_context",
    "input_context_window",
    "max_position",
    "n_ctx",
    "num_ctx",
    "seq_len",
    "sequence_length",
    "max_sequence",
];

/// Keys that hold an array of `{"key"|"name": ..., "value"|"maximum": ...}`
/// limit descriptors. Looked for at the top level and inside every nested
/// object above.
const LIMITS_ARRAY_KEYS: &[&str] = &[
    "limits",
    "limits_sequences",
    "quota",
    "limit",
    "context_limits",
    "token_limits",
    "limits_tokens",
];

/// Compare a JSON key against a known spelling, ignoring separators and case so
/// `maxModelLen`, `max-model-len` and `max_model_len` all match one entry.
fn key_matches_known(known: &str, actual: &str) -> bool {
    let normalize = |s: &str| -> String {
        s.chars()
            .filter(|c| *c != '_' && *c != '-')
            .flat_map(|c| c.to_lowercase())
            .collect()
    };
    normalize(known) == normalize(actual)
}

/// Read one `{key|name, value|maximum}` descriptor list, e.g. NVIDIA's
/// `"limits": [{"key": "max_model_len", "value": 1048576}]`.
fn context_from_limits_array(arr: &Value) -> Option<usize> {
    let entries = arr.as_array()?;
    for entry in entries.iter().filter_map(|e| e.as_object()) {
        let key = entry
            .get("key")
            .and_then(|v| v.as_str())
            .or_else(|| entry.get("name").and_then(|v| v.as_str()))
            .or_else(|| entry.get("type").and_then(|v| v.as_str()))
            .or_else(|| entry.get("id").and_then(|v| v.as_str()));
        let value = entry
            .get("value")
            .or_else(|| entry.get("maximum"))
            .or_else(|| entry.get("limit"))
            .or_else(|| entry.get("max"))
            .or_else(|| entry.get("count"))
            .or_else(|| entry.get("tokens"));
        let (key, value) = match (key, value) {
            (Some(k), Some(v)) => (k, v),
            _ => continue,
        };
        let wanted = WIDE_CONTEXT_KEYS
            .iter()
            .chain(FLAT_CONTEXT_KEYS.iter())
            .any(|known| key_matches_known(known, key));
        if !wanted {
            continue;
        }
        if let Some(len) = parse_plausible_context_len(value) {
            return Some(len);
        }
    }
    None
}

/// Read a context window out of ONE object (top level, or a nested metadata
/// object): flat keys first in their established order, then the widened
/// spellings.
fn context_from_object(obj: &Value) -> Option<usize> {
    for key in FLAT_CONTEXT_KEYS.iter().chain(WIDE_CONTEXT_KEYS.iter()) {
        if let Some(v) = obj.get(*key) {
            if let Some(len) = parse_plausible_context_len(v) {
                return Some(len);
            }
        }
    }
    // Providers also spell the same keys in camelCase (`maxModelLen`). Only
    // after every exact spelling has been tried, so no existing answer moves.
    let map = obj.as_object()?;
    for known in FLAT_CONTEXT_KEYS.iter().chain(WIDE_CONTEXT_KEYS.iter()) {
        for (actual, v) in map {
            if key_matches_known(known, actual) {
                if let Some(len) = parse_plausible_context_len(v) {
                    return Some(len);
                }
            }
        }
    }
    None
}

/// The context window a provider actually stated, wherever it stated it.
///
/// Order, deliberately: the flat keys exactly as they were (so nothing that
/// already worked changes), then the nested metadata objects, then
/// `limits`-style arrays. NVIDIA NIM nests the real figure (`metadata.max_model_len`,
/// `metadata.context_length`, `metadata.max_position_embeddings`,
/// `metadata.max_sequence_length`, ...) and that figure must win over the
/// family guess further down this file - a guess keyed on the substring
/// "nemotron" is not a number the provider told us.
///
/// Every candidate still goes through `parse_plausible_context_len`, so an
/// implausible value is skipped rather than accepted.
fn extract_reported_context_window(item: &Value) -> Option<usize> {
    // (a) The existing flat keys, in their existing order - so every answer the
    //     flat-only reader gave stays byte-for-byte the same.
    if let Some(len) = context_from_object(item) {
        return Some(len);
    }
    // ...and only then the nested `top_provider` pairing, which was the LAST
    // candidate in the original reader. It used to sit first here, silently
    // flipping precedence for providers that state both. The whole object is
    // read, not just `context_length`: OpenRouter states the window there
    // under the wide spellings too.
    if let Some(tp) = item.get("top_provider") {
        if let Some(len) = context_from_object(tp) {
            return Some(len);
        }
    }

    // (b) Nested metadata objects, including a few levels deep: gateways wrap
    // the upstream model entry in `data`/`info`/`attributes` objects.
    if let Some(len) = search_nested_context(item, 3) {
        return Some(len);
    }

    // (c) `limits`-style arrays, at the top level and inside nested objects.
    if let Some(len) = search_nested_limits(item, 3) {
        return Some(len);
    }

    None
}

fn search_nested_context(v: &Value, depth: u8) -> Option<usize> {
    let obj = v.as_object()?;
    if depth == 0 {
        return None;
    }
    for name in NESTED_CONTEXT_OBJECTS {
        if let Some(nested) = obj.get(*name) {
            if let Some(len) = context_from_object(nested) {
                return Some(len);
            }
            if let Some(len) = search_nested_context(nested, depth - 1) {
                return Some(len);
            }
        }
    }
    None
}

fn search_nested_limits(v: &Value, depth: u8) -> Option<usize> {
    let obj = v.as_object()?;
    if depth == 0 {
        return None;
    }
    for name in LIMITS_ARRAY_KEYS {
        if let Some(arr) = obj.get(*name) {
            if let Some(len) = context_from_limits_array(arr) {
                return Some(len);
            }
        }
    }
    for name in NESTED_CONTEXT_OBJECTS {
        if let Some(nested) = obj.get(*name) {
            if let Some(len) = search_nested_limits(nested, depth - 1) {
                return Some(len);
            }
        }
    }
    None
}

/// What a model is for: it can hold a turn (`Conversational`), it exists to
/// serve other models (`Auxiliary` - embeddings, rankers, rerankers, ...), or
/// nothing recognisable was said (`Unknown`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelKind {
    Conversational,
    Auxiliary,
    Unknown,
}

/// Lowercase + drop separators, so `"nv-embed"`, `"nv_embed"` and `"nvEmbed"`
/// compare alike.
fn canonical_model_type(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| *c != '_' && *c != '-')
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn decoded_model_kind(raw: &str) -> ModelKind {
    let canonical = canonical_model_type(raw);
    if canonical.is_empty() {
        return ModelKind::Unknown;
    }
    // Auxiliary first: `ranking-vlm` and `nv-embed` are NVIDIA's spellings for
    // non-turn models even though they contain a conversational word.
    if AUXILIARY_TYPE_TOKENS
        .iter()
        .any(|token| canonical.contains(token))
    {
        return ModelKind::Auxiliary;
    }
    if CONVERSATIONAL_TYPE_TOKENS
        .iter()
        .any(|token| canonical.contains(token))
    {
        return ModelKind::Conversational;
    }
    ModelKind::Unknown
}

/// Model-type vocabulary (`model_type` / `type` / nested equivalents) that
/// names something which does not take a turn, plus the families providers
/// declare there instead of in the id. Compared against `canonical_model_type`,
/// so separators are already gone (`dall-e` is `dalle`, `e5-` is `e5`).
const AUXILIARY_TYPE_TOKENS: &[&str] = &[
    "embed",
    "rank",
    "rerank",
    "retrieval",
    "grounding",
    // Speech / audio in, audio out.
    "whisper",
    "tts",
    "speech",
    "transcribe",
    "audio",
    // Image / video generators.
    "dalle",
    "stablediffusion",
    "flux",
    "sora",
    "veo",
    "imagen",
    "midjourney",
    "seedance",
    "seedream",
    "kling",
    "pika",
    "cosmos",
    "lumina",
    "skyreels",
    "cogvideo",
    "diffusion",
    // Moderation / guard rails.
    "moderation",
    "guard",
    "shield",
    // Decision / classification models. `judge` is only listed here: the
    // directive is to drop it when metadata says so, not on the name alone.
    "classifier",
    "router",
    "judge",
    // Embedding families that name themselves instead of saying "embedding".
    "bge",
    "e5",
    "gte",
];

/// Markers in a model id (the last path segment) that name a non-turn model.
///
/// Long markers are matched as substrings of the separator-free name, so
/// `stable-diffusion` (`stablediffusion`) and `dall-e` (`dalle`) match however
/// the provider spells them. Short markers are matched as whole tokens only:
/// `tts` must never fire on a chat model that merely has those letters inside
/// another word.
const AUXILIARY_NAME_SUBSTRINGS: &[&str] = &[
    // The original five stay substrings: their answers must not move.
    "embed",
    "rank",
    "rerank",
    "retrieval",
    "grounding",
    "whisper",
    "speech",
    "transcribe",
    "audio",
    "moderation",
    "guard",
    "shield",
    "classifier",
    "router",
    "dalle",
    "stablediffusion",
    "imagen",
    "midjourney",
    // `stablediffusion` above covers the concatenated spelling; this one
    // catches every other diffusion generator however it is spelled.
    "diffusion",
];
// Delimited only, never substrings: a generator family's name as a whole
// token (`seedance-1.0`, `kling-v2`) is auxiliary, but those letters inside
// an unrelated chat id must not hide it. Declared metadata and pipeline
// tags are still consulted first, so a vision model that outputs text
// stays conversational whatever its name carries.
const AUXILIARY_NAME_TOKENS: &[&str] = &[
    "tts",
    "bge",
    "e5",
    "gte",
    "flux",
    "sora",
    "veo",
    "seedance",
    "seedream",
    "kling",
    "pika",
    "cosmos",
    "lumina",
    "skyreels",
    "cogvideo",
    // The shipped spelling is CogVideoX; the token above is the family stem.
    "cogvideox",
];
const CONVERSATIONAL_TYPE_TOKENS: &[&str] = &[
    "chat", "vlm", "completion", "qa", "instruct", "llm", "code", "reasoning", "base",
];

/// `pipeline_tag` / `pipeline` spellings that mean "produces text for a caller".
const CONVERSATIONAL_PIPELINE_TAGS: &[&str] = &[
    "textgeneration",
    "text2text",
    "chat",
    "completion",
    "instruct",
    "summarization",
    "translation",
    "conversational",
];
/// `pipeline_tag` / `pipeline` spellings that mean "scores or embeds for other
/// models" (the embedding / reranking / classifying end of the catalogue).
const AUXILIARY_PIPELINE_TAGS: &[&str] = &[
    "featureextraction",
    "sentencesimilarity",
    "similarity",
    "embedding",
    "embed",
    "ranking",
    "rerank",
    "classification",
    "fillmask",
    "masked",
    "clustering",
    "retrieval",
    // Speech / audio / generation tasks are not text turns either.
    "texttospeech",
    "speech",
    "audio",
    "texttoimage",
    "texttovideo",
    "imagegeneration",
    "videogeneration",
    "moderation",
];

/// Where a provider may state a model's type, most specific first.
fn declared_model_type_scopes(item: &Value) -> Vec<String> {
    let mut scopes: Vec<String> = Vec::new();
    for key in ["model_type", "type"] {
        if let Some(v) = item.get(key) {
            if let Some(s) = v.as_str() {
                scopes.push(s.to_string());
            }
        }
    }
    for container in ["metadata", "model_info", "capabilities", "provider"] {
        if let Some(nested) = item.get(container) {
            if let Some(s) = nested.get("model_type").and_then(|v| v.as_str()) {
                scopes.push(s.to_string());
            }
            if let Some(s) = nested.get("type").and_then(|v| v.as_str()) {
                scopes.push(s.to_string());
            }
        }
    }
    if let Some(arch) = item.get("architecture") {
        if let Some(s) = arch.get("model_type").and_then(|v| v.as_str()) {
            scopes.push(s.to_string());
        }
        if let Some(s) = arch.get("type").and_then(|v| v.as_str()) {
            scopes.push(s.to_string());
        }
    }
    scopes
}

/// Map a `pipeline_tag` / `pipeline` value to a kind.
///
/// Auxiliary is checked FIRST, and for the same reason `decoded_model_kind`
/// checks it first: several auxiliary pipelines carry a conversational-looking
/// name. HuggingFace spells an embedding model `feature-extraction` and a
/// reranker `sentence-similarity`, and a tag like `text-classification` is a
/// classifier, not something you can hold a turn with. An unrecognised tag is
/// `Unknown`, which callers treat as selectable - a wrongly hidden model is a
/// worse bug than a wrongly listed one.
fn decoded_pipeline_kind(raw: &str) -> ModelKind {
    let canonical = canonical_model_type(raw);
    if canonical.is_empty() {
        return ModelKind::Unknown;
    }
    if AUXILIARY_PIPELINE_TAGS
        .iter()
        .any(|token| canonical.contains(token))
    {
        return ModelKind::Auxiliary;
    }
    if CONVERSATIONAL_PIPELINE_TAGS
        .iter()
        .any(|token| canonical.contains(token))
    {
        return ModelKind::Conversational;
    }
    ModelKind::Unknown
}

/// Name-only fallback for `classify_model_kind`: long markers anywhere in the
/// separator-free name, short ones as whole tokens.
fn name_is_auxiliary(short: &str) -> bool {
    let canonical = canonical_model_type(short);
    if AUXILIARY_NAME_SUBSTRINGS
        .iter()
        .any(|token| canonical.contains(token))
    {
        return true;
    }
    AUXILIARY_NAME_TOKENS
        .iter()
        .any(|token| has_delimited_token(short, token))
}

/// Classify a model from provider metadata, then from its name as a last resort.
///
/// Precedence: provider-declared type field (top level or nested under
/// `metadata` / `model_info` / `capabilities` / `provider` /
/// `architecture.model_type`) -> `pipeline_tag` / `pipeline` ->
/// `architecture.modality` / `output_modalities` (must name `text` on the output
/// side) -> the id's own name. Anything unrecognised returns `Unknown`, and
/// callers treat `Unknown` as selectable: a wrongly hidden model is a worse bug
/// than a wrongly listed one.
pub fn classify_model_kind(model_id: &str, api_item: Option<&Value>) -> ModelKind {
    if let Some(item) = api_item {
        // 1. Provider-declared model type.
        for scope in declared_model_type_scopes(item) {
            let kind = decoded_model_kind(&scope);
            if kind != ModelKind::Unknown {
                return kind;
            }
        }

        // 2. Pipeline tags.
        for key in ["pipeline_tag", "pipeline"] {
            if let Some(v) = item.get(key).and_then(|v| v.as_str()) {
                let kind = decoded_pipeline_kind(v);
                if kind != ModelKind::Unknown {
                    return kind;
                }
            }
        }

        // 3. Architecture modality: text must appear on the OUTPUT side.
        let modality = item
            .pointer("/architecture/modality")
            .and_then(|v| v.as_str())
            .or_else(|| item.get("modality").and_then(|v| v.as_str()))
            .or_else(|| item.pointer("/architecture/modalities").and_then(|v| v.as_str()))
            .or_else(|| item.get("modalities").and_then(|v| v.as_str()));
        if let Some(modality) = modality {
            for side in modality.split("->").skip(1) {
                let out = canonical_model_type(side);
                if out.is_empty() {
                    continue;
                }
                if out.contains("text") {
                    return ModelKind::Conversational;
                }
                return ModelKind::Auxiliary;
            }
        }

        // 3b. Output modalities listed as an array: text-only output can hold a
        // turn, a model that emits images / audio / video cannot.
        let output_modalities = item
            .get("output_modalities")
            .or_else(|| item.pointer("/architecture/output_modalities"))
            .or_else(|| item.pointer("/capabilities/output_modalities"));
        if let Some(arr) = output_modalities.and_then(|v| v.as_array()) {
            let outputs: Vec<String> = arr
                .iter()
                .filter_map(|v| v.as_str())
                .map(canonical_model_type)
                .filter(|s| !s.is_empty())
                .collect();
            if !outputs.is_empty() {
                return if outputs.iter().all(|out| out.contains("text")) {
                    ModelKind::Conversational
                } else {
                    ModelKind::Auxiliary
                };
            }
        }
    }

    // 4. Name / id heuristic, and only when it says something recognisable.
    let lower = model_id.trim().to_ascii_lowercase();
    let short = lower.rsplit('/').next().unwrap_or(&lower);
    if name_is_auxiliary(short) {
        return ModelKind::Auxiliary;
    }
    ModelKind::Unknown
}

/// True only when the model is positively a chat/completion/VLM model.
pub fn is_conversational_model(model_id: &str, api_item: Option<&Value>) -> bool {
    classify_model_kind(model_id, api_item) == ModelKind::Conversational
}

/// Whether the model may take part in a turn.
///
/// A model the user has already configured is never hidden, `Auxiliary` models
/// are, and everything else (including `Unknown`) stays listed.
pub fn is_model_selectable_for_turns(
    model_id: &str,
    api_item: Option<&Value>,
    user_selected: bool,
) -> bool {
    if user_selected {
        return true;
    }
    classify_model_kind(model_id, api_item) != ModelKind::Auxiliary
}

pub fn infer_model_context_window(model_id: &str, api_item: Option<&Value>) -> usize {
    infer_known_model_context_window(model_id, api_item).unwrap_or(DEFAULT_CONTEXT_WINDOW)
}

/// The context window ONLY when it is genuinely known: the provider reported it,
/// or one of the family rules below matched this model id. `None` means "nobody
/// has told us", and the caller must not state a number to a user in that case.
///
/// This exists because the family table ended in a flat 128000 default, so 28 of
/// 30 live NVIDIA models were reported as 128,000 - including ones whose real
/// window is 16k or 32k. A wrong number is worse than "ctx ?": the picker stated
/// it as fact on every row, and the compaction budget was sized by it.
pub fn infer_known_model_context_window(model_id: &str, api_item: Option<&Value>) -> Option<usize> {
    // The provider's own number first: it beats the family guess below.
    if let Some(item) = api_item {
        if let Some(len) = extract_reported_context_window(item) {
            return Some(len);
        }
    }

    let lower = model_id.trim().to_ascii_lowercase();
    let short = lower.rsplit('/').next().unwrap_or(&lower);


    // Gemma / Gemini
    if short.contains("gemma-3") {
        return Some(128_000);
    }
    if short.contains("gemini-1.5-pro") {
        return Some(2_097_152);
    }
    if short.contains("gemini-2.5")
        || short.contains("gemini-2.0")
        || short.contains("gemini-1.5")
        || short.contains("gemini-3")
    {
        return Some(1_048_576);
    }

    // Anthropic Claude (any claude-3 through claude-5, plus dated variants)
    if short.contains("claude-3")
        || short.contains("claude-4")
        || short.contains("claude-sonnet-4")
        || short.contains("claude-opus-4")
        || short.contains("claude-haiku-4")
        || short.contains("claude-4")
        || short.contains("claude-5")
        || short.contains("claude-sonnet-5")
        || short.contains("claude-opus-5")
        || short.contains("claude-haiku-5")
    {
        return Some(if has_delimited_token(short, "1m") {
            1_000_000
        } else {
            200_000
        });
    }

    // OpenAI
    if short.starts_with("gpt-5") || short.contains("gpt-5") {
        return Some(400_000);
    }
    if short.contains("gpt-4.1") {
        return Some(1_047_576);
    }
    if short == "o1"
        || short.starts_with("o1-")
        || short == "o3"
        || short.starts_with("o3-")
        || short == "o4"
        || short.starts_with("o4-")
    {
        return Some(200_000);
    }
    if short.contains("gpt-4o")
        || short.contains("gpt-oss")
        || short.contains("gpt-4-turbo")
        || short.contains("gpt-4.5")
        || short.contains("chatgpt-4o")
    {
        return Some(128_000);
    }
    if short.contains("gpt-3.5") {
        return Some(16_385);
    }

    // DeepSeek
    if short.contains("deepseek-r1")
        || short.contains("deepseek-v3")
        || short.contains("deepseek-v4")
        || short.contains("deepseek-chat")
        || short.contains("deepseek-reasoner")
    {
        return Some(128_000);
    }

    // NVIDIA Nemotron (check before Llama because some Nemotron variants have llama-3.x in their ID)
    //
    // These numbers stay exactly as they are: they are guesses keyed on the
    // substring "nemotron", and a number nobody can verify must not be restated
    // as fact. That is precisely why the API value is read FIRST, in
    // `extract_reported_context_window` above: NVIDIA NIM states the real window
    // in `metadata` / `model_info` / a `limits` array, and a provider's own
    // figure wins over this table. When the provider says nothing, the guess
    // below is still what the internal compaction budget uses.
    if short.contains("nemotron") {
        return Some(if short.contains("super") {
            262_144
        } else {
            128_000
        });
    }

    // Meta Llama
    if short.contains("llama-4-scout") || short.contains("llama4-scout") {
        return Some(10_000_000);
    }
    if short.contains("llama-4-maverick") || short.contains("llama4-maverick") {
        return Some(1_000_000);
    }
    if short.contains("llama-3.1")
        || short.contains("llama-3.2")
        || short.contains("llama-3.3")
        || short.contains("llama3.1")
        || short.contains("llama3.2")
        || short.contains("llama3.3")
    {
        return Some(128_000);
    }

    // Qwen
    if short.contains("qwen") || short.starts_with("qwq") {
        if has_delimited_token(short, "1m") {
            return Some(1_000_000);
        }
        if short.contains("qwen3-coder") {
            return Some(262_144);
        }
        if short.contains("qwen3")
            || short.starts_with("qwq")
            || short.contains("qwen2.5")
            || short.contains("qwen-2.5")
        {
            return Some(128_000);
        }
    }

    // Mistral
    if short.contains("devstral-2") {
        return Some(256_000);
    }
    if short.contains("mistral-large-4") {
        return Some(262_144);
    }
    if short.contains("mistral-large")
        || short.contains("codestral")
        || short.contains("devstral")
    {
        return Some(128_000);
    }

    // xAI Grok
    if short.contains("grok-4") {
        return Some(256_000);
    }
    if short.contains("grok-3") || short.contains("grok-2") || short.contains("grok-code") {
        return Some(131_072);
    }

    // Cohere Command
    if short.contains("command-r") {
        return Some(128_000);
    }
    if short.contains("command-a") {
        return Some(256_000);
    }

    // Kimi K2 long-context models
    if short.contains("kimi-k2") || short.contains("kimi-latest") {
        return Some(256_000);
    }

    // A delimited "1m" in an id no family above claimed is the provider
    // spelling "one million tokens" - the modern long-context models this
    // table would otherwise call unknown. Delimited, so a "1m" buried in a
    // parameter count does not count as a claim.
    if has_delimited_token(short, "1m") {
        return Some(1_000_000);
    }

    None
}

/// Resolve the active context window from auto-detection or explicit user configuration.
pub fn effective_max_context_tokens(
    model_id: &str,
    configured_max: usize,
    auto_detect: bool,
    api_item: Option<&Value>,
) -> usize {
    if auto_detect || configured_max == 0 {
        infer_model_context_window(model_id, api_item)
    } else {
        configured_max
    }
}

/// Infer multimodal capabilities (`vision`, `video`, `audio`, `pdf`, `files`, `tools`)
/// from live API metadata first, combining with model-family knowledge when metadata omits fields.
pub fn infer_model_modalities(model_id: &str, api_item: Option<&Value>) -> ModelModalityCaps {
    let lower = model_id.trim().to_ascii_lowercase();
    let short = lower.rsplit('/').next().unwrap_or(&lower);

    let mut vision = false;
    let mut video = false;
    let mut audio = false;
    let mut pdf = false;
    let mut tools = true;
    // True once the provider itself declared whether tools are supported
    // (`supported_parameters`, or `capabilities.tools`). Only then may tools
    // stay on for a non-turn model.
    let mut tools_declared_by_provider = false;

    let is_gemini_mm = short.contains("gemini-1.5")
        || short.contains("gemini-2.0")
        || short.contains("gemini-2.5")
        || short.contains("gemini-3")
        || short.contains("gemini-4");
    let is_omni = short.contains("omni") || short.contains("qwen2.5-omni") || short.contains("qwen3-omni");
    let is_qwen_vl = short.contains("qwen2-vl")
        || short.contains("qwen2.5-vl")
        || short.contains("qwen3-vl")
        || short.contains("qvq");
    let is_claude_mm = short.contains("claude-3")
        || short.contains("claude-sonnet-4")
        || short.contains("claude-opus-4")
        || short.contains("claude-haiku-4")
        || short.contains("claude-4")
        || short.contains("claude-5");
    let is_openai_mm = short.contains("gpt-4o")
        || short.contains("gpt-4.1")
        || short.contains("gpt-4.5")
        || short.contains("gpt-4-turbo")
        || short.contains("gpt-5")
        || has_delimited_token(short, "o1")
        || has_delimited_token(short, "o3")
        || has_delimited_token(short, "o4");
    let is_gemma_mm = short.contains("gemma-3") && !short.contains("-1b");
    let is_llama_mm = short.contains("llama-4")
        || (short.contains("llama-3.2") && (short.contains("11b") || short.contains("90b") || short.contains("vision")));
    let is_explicit_vl = has_delimited_token(short, "vl")
        || short.contains("vision")
        || short.contains("multimodal")
        || short.contains("pixtral")
        || short.contains("llava")
        || short.contains("internvl")
        || short.contains("minicpm-v")
        || short.contains("molmo")
        || short.contains("kimi-vl")
        || short.contains("kimi-k2.5")
        || short.contains("grok-2-vision")
        || short.contains("grok-3")
        || short.contains("grok-4");

    if is_gemini_mm {
        vision = true;
        video = true;
        audio = true;
        pdf = true;
    } else if is_omni {
        vision = true;
        video = true;
        audio = true;
    } else if is_qwen_vl {
        vision = true;
        video = true;
    } else if is_claude_mm || is_openai_mm {
        vision = true;
        pdf = true;
        if short.contains("audio") || short.contains("realtime") {
            audio = true;
        }
    } else if is_gemma_mm || is_llama_mm || is_explicit_vl {
        vision = true;
        if short.contains("video") {
            video = true;
        }
    }

    let mut from_api = false;
    if let Some(item) = api_item {
        let mut saw_mod_list = false;
        let mod_arrays = [
            item.pointer("/architecture/input_modalities"),
            item.get("input_modalities"),
            item.pointer("/capabilities/input_modalities"),
        ];
        for arr in mod_arrays.into_iter().flatten().filter_map(|v| v.as_array()) {
            saw_mod_list = true;
            from_api = true;
            for entry in arr.iter().filter_map(|v| v.as_str()) {
                match entry.trim().to_ascii_lowercase().as_str() {
                    "image" | "images" | "vision" => vision = true,
                    "video" | "videos" => video = true,
                    "audio" => audio = true,
                    "file" | "files" | "document" | "pdf" => pdf = true,
                    _ => {}
                }
            }
        }

        if !saw_mod_list {
            if let Some(mod_str) = item
                .pointer("/architecture/modality")
                .and_then(|v| v.as_str())
                .or_else(|| item.get("modality").and_then(|v| v.as_str()))
            {
                let input_side = mod_str
                    .split("->")
                    .next()
                    .unwrap_or(mod_str)
                    .to_ascii_lowercase();
                if !input_side.trim().is_empty() {
                    from_api = true;
                    if input_side.contains("image") || input_side.contains("vision") || input_side.contains("multimodal") {
                        vision = true;
                    }
                    if input_side.contains("video") {
                        video = true;
                    }
                    if input_side.contains("audio") {
                        audio = true;
                    }
                    if input_side.contains("file") || input_side.contains("pdf") {
                        pdf = true;
                    }
                }
            }
        }

        if let Some(v) = item.get("vision").and_then(|v| v.as_bool()) {
            from_api = true;
            vision = v;
        }

        if let Some(caps) = item.get("capabilities").and_then(|v| v.as_object()) {
            if let Some(v) = caps.get("vision").and_then(|v| v.as_bool()) {
                from_api = true;
                vision = v;
            }
            if let Some(v) = caps.get("video").and_then(|v| v.as_bool()) {
                from_api = true;
                video = v;
            }
            if let Some(v) = caps.get("audio").and_then(|v| v.as_bool()) {
                from_api = true;
                audio = v;
            }
            if let Some(v) = caps.get("pdf").and_then(|v| v.as_bool()) {
                from_api = true;
                pdf = v;
            }
            if let Some(v) = caps.get("tools").and_then(|v| v.as_bool())
                .or_else(|| caps.get("function_calling").and_then(|v| v.as_bool()))
            {
                from_api = true;
                tools = v;
                tools_declared_by_provider = true;
            }
        }

        if let Some(params) = item.get("supported_parameters").and_then(|v| v.as_array()) {
            let param_strs: Vec<String> = params
                .iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.to_ascii_lowercase())
                .collect();
            if !param_strs.is_empty() {
                from_api = true;
                tools = param_strs.iter().any(|p| p == "tools" || p == "tool_choice" || p == "functions");
                tools_declared_by_provider = true;
            }
        }
    }

    // A model that exists to be called BY other models (embedding, ranking,
    // rerank) does not drive tools. The provider's own declaration wins over
    // this; a name heuristic alone never does.
    if !tools_declared_by_provider && classify_model_kind(model_id, api_item) == ModelKind::Auxiliary {
        tools = false;
    }

    ModelModalityCaps {
        text: true,
        vision,
        video,
        audio,
        files: true,
        pdf,
        tools,
        source: if from_api { "api_metadata" } else { "model_family" }.to_string(),
    }
}

/// Resolve reasoning capabilities, context window, and modalities for a model in one call.
pub fn resolve_model_capabilities(model_id: &str, api_item: Option<&Value>) -> ModelCapabilities {
    ModelCapabilities {
        reasoning: infer_model_reasoning_spec(model_id, api_item),
        // 0 means "nobody has told us": the picker shows "ctx ?" rather than a
        // number the model may not have. The internal budget still uses
        // `infer_model_context_window`, which keeps a working default.
        max_context_tokens: infer_known_model_context_window(model_id, api_item).unwrap_or(0),
        modalities: infer_model_modalities(model_id, api_item),
    }
}

/// Inspect live API model metadata first, falling back cleanly to well-known model family specs.
pub fn infer_model_reasoning_spec(model_id: &str, api_item: Option<&Value>) -> ModelReasoningSpec {
    let family = infer_family_spec(model_id);

    if let Some(item) = api_item {
        if let Some(explicit_levels) = extract_explicit_api_levels(item) {
            let def = explicit_levels
                .iter()
                .find(|l| l.as_str() == "medium" || l.as_str() == "high")
                .cloned()
                .or_else(|| explicit_levels.first().cloned());
            return ModelReasoningSpec {
                support: ReasoningSupport::Configurable,
                levels: explicit_levels,
                default_level: def,
                source: "api_metadata".to_string(),
            };
        }

        if let Some(params) = item.get("supported_parameters").and_then(|v| v.as_array()) {
            let has_reasoning_param = params.iter().filter_map(|v| v.as_str()).any(|p| {
                matches!(
                    p.to_ascii_lowercase().as_str(),
                    "reasoning" | "reasoning_effort" | "include_reasoning" | "thinking"
                )
            });

            if !has_reasoning_param && family.support != ReasoningSupport::Fixed {
                return ModelReasoningSpec {
                    support: ReasoningSupport::None,
                    levels: Vec::new(),
                    default_level: None,
                    source: "api_metadata".to_string(),
                };
            }

            if has_reasoning_param {
                return match family.support {
                    ReasoningSupport::Configurable => ModelReasoningSpec {
                        source: "api_metadata".to_string(),
                        ..family
                    },
                    ReasoningSupport::Fixed => ModelReasoningSpec {
                        support: ReasoningSupport::Configurable,
                        levels: vec!["low".into(), "medium".into(), "high".into()],
                        default_level: Some("medium".into()),
                        source: "api_metadata".to_string(),
                    },
                    ReasoningSupport::None => ModelReasoningSpec {
                        support: ReasoningSupport::Configurable,
                        levels: vec!["low".into(), "medium".into(), "high".into()],
                        default_level: Some("medium".into()),
                        source: "api_metadata".to_string(),
                    },
                };
            }
        }
    }

    family
}

/// Resolve the outbound API parameter behavior for the active model and requested effort level.
pub fn resolve_effective_reasoning(
    model_id: &str,
    requested_effort: &str,
    api_item: Option<&Value>,
) -> EffectiveReasoningAction {
    let spec = infer_model_reasoning_spec(model_id, api_item);
    if spec.support != ReasoningSupport::Configurable || spec.levels.is_empty() {
        return EffectiveReasoningAction::Omit;
    }

    let req = normalize_level(requested_effort);
    let chosen = if spec.levels.iter().any(|l| l == &req) {
        req
    } else {
        spec.default_level
            .unwrap_or_else(|| spec.levels.last().cloned().unwrap_or_default())
    };

    if chosen == "none" {
        EffectiveReasoningAction::Disable
    } else if chosen.is_empty() {
        EffectiveReasoningAction::Omit
    } else {
        EffectiveReasoningAction::Effort(chosen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_family_reasoning_levels() {
        let oss = infer_model_reasoning_spec("openai/gpt-oss-20b", None);
        assert_eq!(oss.support, ReasoningSupport::Configurable);
        assert_eq!(oss.levels, vec!["low", "medium", "high"]);

        let gemma = infer_model_reasoning_spec("google/gemma-3-12b-it", None);
        assert_eq!(gemma.support, ReasoningSupport::None);
        assert!(gemma.levels.is_empty());

        let r1 = infer_model_reasoning_spec("deepseek-ai/deepseek-r1", None);
        assert_eq!(r1.support, ReasoningSupport::Fixed);
        assert!(r1.levels.is_empty());

        let flash = infer_model_reasoning_spec("gemini-2.5-flash", None);
        assert_eq!(flash.support, ReasoningSupport::Configurable);
        assert_eq!(flash.levels, vec!["none", "low", "medium", "high"]);

        let mistral = infer_model_reasoning_spec("mistralai/mistral-large-4-1t-a52b", None);
        assert_eq!(mistral.support, ReasoningSupport::None);
    }

    #[test]
    fn test_api_metadata_overrides() {
        let meta = json!({
            "id": "custom/org-model",
            "reasoning_effort_levels": ["low", "high"]
        });
        let spec = infer_model_reasoning_spec("custom/org-model", Some(&meta));
        assert_eq!(spec.support, ReasoningSupport::Configurable);
        assert_eq!(spec.levels, vec!["low", "high"]);
        assert_eq!(spec.source, "api_metadata");

        let no_param_meta = json!({
            "id": "custom/chat-only",
            "supported_parameters": ["temperature", "tools"]
        });
        let none_spec = infer_model_reasoning_spec("custom/chat-only", Some(&no_param_meta));
        assert_eq!(none_spec.support, ReasoningSupport::None);
        assert_eq!(none_spec.source, "api_metadata");
    }

    #[test]
    fn test_resolve_effective_reasoning_clamps_invalid_none() {
        // gpt-oss does not expose "none"; falls back to its default ("medium")
        let act = resolve_effective_reasoning("openai/gpt-oss-20b", "none", None);
        assert_eq!(act, EffectiveReasoningAction::Effort("medium".into()));

        // gemma-3 omits parameter completely
        let none_act = resolve_effective_reasoning("google/gemma-3-12b-it", "high", None);
        assert_eq!(none_act, EffectiveReasoningAction::Omit);
    }

    #[test]
    fn test_infer_model_context_window_from_api_metadata() {
        let cases = [
            json!({ "context_length": 163_840 }),
            json!({ "max_context_length": 65_536 }),
            json!({ "context_window": 32_768 }),
            json!({ "max_model_len": 131_072 }),
            json!({ "input_token_limit": 1_048_576 }),
            json!({ "max_input_tokens": 200_000 }),
            json!({ "top_provider": { "context_length": 500_000 } }),
        ];
        let expected = [163_840, 65_536, 32_768, 131_072, 1_048_576, 200_000, 500_000];
        for (meta, exp) in cases.iter().zip(expected.iter()) {
            assert_eq!(infer_model_context_window("custom/model", Some(meta)), *exp);
        }

        // Implausible small integers (< 1024) are ignored and fall back to model family / default
        let tiny = json!({ "context_length": 512 });
        assert_eq!(infer_model_context_window("openai/gpt-5", Some(&tiny)), 400_000);
        assert_eq!(infer_model_context_window("unknown/model", Some(&tiny)), 128_000);
    }

    #[test]
    fn test_infer_model_context_window_by_family() {
        // Gemini & Gemma
        assert_eq!(infer_model_context_window("google/gemini-2.5-pro", None), 1_048_576);
        assert_eq!(infer_model_context_window("gemini-2.0-flash", None), 1_048_576);
        assert_eq!(infer_model_context_window("gemini-3-pro", None), 1_048_576);
        assert_eq!(infer_model_context_window("gemini-1.5-flash", None), 1_048_576);
        assert_eq!(infer_model_context_window("gemini-1.5-pro", None), 2_097_152);
        assert_eq!(infer_model_context_window("google/gemma-3-27b-it", None), 128_000);

        // Claude
        assert_eq!(infer_model_context_window("anthropic/claude-3-5-sonnet", None), 200_000);
        assert_eq!(infer_model_context_window("claude-3-7-sonnet", None), 200_000);
        assert_eq!(infer_model_context_window("claude-sonnet-4", None), 200_000);
        assert_eq!(infer_model_context_window("claude-opus-4-1m", None), 1_000_000);
        assert_eq!(infer_model_context_window("claude-5-sonnet:1m", None), 1_000_000);

        // OpenAI
        assert_eq!(infer_model_context_window("openai/gpt-5", None), 400_000);
        assert_eq!(infer_model_context_window("openai/gpt-4.1", None), 1_047_576);
        assert_eq!(infer_model_context_window("openai/o3-mini", None), 200_000);
        assert_eq!(infer_model_context_window("o4-mini", None), 200_000);
        assert_eq!(infer_model_context_window("o1", None), 200_000);
        assert_eq!(infer_model_context_window("gpt-4o", None), 128_000);
        assert_eq!(infer_model_context_window("openai/gpt-oss-120b", None), 128_000);
        assert_eq!(infer_model_context_window("gpt-4-turbo", None), 128_000);

        // DeepSeek
        assert_eq!(infer_model_context_window("deepseek-ai/deepseek-r1", None), 128_000);
        assert_eq!(infer_model_context_window("deepseek-v3", None), 128_000);
        assert_eq!(infer_model_context_window("deepseek-v4", None), 128_000);
        assert_eq!(infer_model_context_window("deepseek-chat", None), 128_000);
        assert_eq!(infer_model_context_window("deepseek-reasoner", None), 128_000);

        // Llama
        assert_eq!(infer_model_context_window("meta-llama/llama-4-scout-17b-16e", None), 10_000_000);
        assert_eq!(infer_model_context_window("meta-llama/llama-4-maverick-17b-128e", None), 1_000_000);
        assert_eq!(infer_model_context_window("meta-llama/llama-3.3-70b-instruct", None), 128_000);

        // Qwen
        assert_eq!(infer_model_context_window("qwen/qwen3-235b-a22b", None), 128_000);
        assert_eq!(infer_model_context_window("qwen/qwen3-coder-480b-a35b", None), 262_144);
        assert_eq!(infer_model_context_window("qwen/qwen2.5-72b-instruct-1m", None), 1_000_000);
        assert_eq!(infer_model_context_window("qwen/qwq-32b", None), 128_000);

        // Mistral
        assert_eq!(infer_model_context_window("mistralai/mistral-large-2411", None), 128_000);
        assert_eq!(infer_model_context_window("mistralai/codestral-2501", None), 128_000);
        assert_eq!(infer_model_context_window("mistralai/devstral-small", None), 128_000);
        assert_eq!(infer_model_context_window("mistralai/devstral-2", None), 256_000);
        assert_eq!(infer_model_context_window("mistralai/mistral-large-4-1t-a52b", None), 262_144);

        // NVIDIA & Grok & fallback
        assert_eq!(infer_model_context_window("nvidia/nemotron-3-nano", None), 128_000);
        assert_eq!(infer_model_context_window("nvidia/nemotron-3-super", None), 262_144);
        assert_eq!(infer_model_context_window("x-ai/grok-3", None), 131_072);
        assert_eq!(infer_model_context_window("x-ai/grok-4", None), 256_000);
        assert_eq!(infer_model_context_window("some-vendor/custom-model", None), 128_000);

        // A delimited "1m" in an id no family claimed is still a 1M claim.
        assert_eq!(infer_model_context_window("some-vendor/long-context-1m", None), 1_000_000);
        // ...but those letters inside a word are not a claim.
        assert_eq!(infer_model_context_window("some-vendor/gpt-1mini", None), 128_000);
    }

    /// A context window nested inside `metadata` must be read, because NVIDIA NIM
    /// puts the real number there and the flat reader has never looked.
    ///
    /// This is the whole answer to "why does opencode say 1M and this harness say
    /// 262k": `infer_known_model_context_window` only ever walked FLAT keys, so
    /// for `nvidia/nemotron-3.5-super-vl` the provider's declared 1_048_576 was in
    /// the response and simply never looked at - the answer came from the family
    /// table's substring match on "nemotron" instead. Pinned here so a refactor
    /// cannot quietly put the nested reader back behind the guess.
    #[test]
    fn ctx_1_context_window_from_nested_metadata() {
        let realistic = json!({
            "id": "nvidia/nemotron-3.5-super-vl",
            "owned_by": "nvidia",
            "metadata": {
                "max_model_len": 1_048_576,
                "context_length": 1_048_576,
                "max_position_embeddings": 1_048_576,
            },
            "model_info": { "max_model_len": 1_048_576 },
        });
        assert_eq!(
            reported_model_context_window(Some(&realistic)),
            Some(1_048_576),
            "the nested value must be read, not skipped for being one level down"
        );
        assert_eq!(
            infer_known_model_context_window("nvidia/nemotron-3.5-super-vl", Some(&realistic)),
            Some(1_048_576),
        );
        // And the win that matters: the API's number replaces the family guess.
        assert_eq!(
            infer_model_context_window("nvidia/nemotron-3.5-super-vl", Some(&realistic)),
            1_048_576,
            "a provider-declared window must beat the 262_144 the family table \
             guesses for anything containing 'nemotron'"
        );
    }

    /// The flat keys still win, and an implausible number is still ignored.
    ///
    /// The nested reader was added AFTER the flat list deliberately, so every
    /// existing answer is byte-for-byte unchanged. This pins that ordering rather
    /// than trusting it: a provider that states both must keep its flat answer,
    /// and `{"context_length": 12}` must not be believed just because it was
    /// present.
    #[test]
    fn ctx_2_flat_keys_still_take_precedence_and_implausible_values_are_ignored() {
        let both = json!({
            "context_length": 200_000,
            "metadata": { "max_model_len": 1_048_576 },
        });
        assert_eq!(
            reported_model_context_window(Some(&both)),
            Some(200_000),
            "the established flat keys must still be consulted first"
        );

        let absurd = json!({ "context_length": 12, "metadata": { "max_model_len": 1_048_576 } });
        assert_eq!(
            reported_model_context_window(Some(&absurd)),
            Some(1_048_576),
            "an implausible flat value must be ignored, and the plausible nested \
             one used instead - not the fallback default"
        );

        // Nested spellings the flat list never knew.
        let wide = json!({ "metadata": { "max_sequence_length": 512_000 } });
        assert_eq!(reported_model_context_window(Some(&wide)), Some(512_000));

        // Up to 2M is believed: 1M windows are shipping and Gemini states 2M.
        for value in [1_000_000usize, 1_048_576, 2_000_000, MAX_PLAUSIBLE_CONTEXT_WINDOW] {
            let item = json!({ "context_length": value });
            assert_eq!(
                reported_model_context_window(Some(&item)),
                Some(value),
                "{value} is a real token window and must be accepted"
            );
        }

        // Above the cap - and an absurd u64 - is not a window: reject it
        // rather than state it as fact.
        for value in [MAX_PLAUSIBLE_CONTEXT_WINDOW + 1, 10_000_000] {
            let item = json!({ "context_length": value });
            assert_eq!(
                reported_model_context_window(Some(&item)),
                None,
                "{value} is not a plausible token window"
            );
        }
        let absurd_u64 = json!({ "context_length": u64::MAX });
        assert_eq!(reported_model_context_window(Some(&absurd_u64)), None);

        // An empty object is still "nothing known", not a panic or a zero.
        assert_eq!(reported_model_context_window(Some(&json!({}))), None);
        assert_eq!(reported_model_context_window(None), None);
    }

    /// A non-chat model must not be offered for running turns.
    ///
    /// The picker currently lists whatever a provider advertises, which includes
    /// embeddings, rerankers, speech models, image generators, guard models and
    /// classifiers. Precedence is the provider's own declared type, then
    /// `pipeline_tag`, then the architecture modality / output modalities, then
    /// the name as a last resort. When in doubt the model is KEPT: a wrongly
    /// hidden model is a worse bug than a wrongly listed one.
    #[test]
    fn ctx_3_non_chat_models_are_not_selectable_for_turns() {
        let embedding = json!({ "id": "nvidia/nv-embed", "model_type": "embedding" });
        assert_eq!(classify_model_kind("nvidia/nv-embed", Some(&embedding)), ModelKind::Auxiliary);
        assert!(!is_conversational_model("nvidia/nv-embed", Some(&embedding)));
        assert!(!is_model_selectable_for_turns("nvidia/nv-embed", Some(&embedding), false));

        // A DECLARED chat type beats a name that looks auxiliary.
        let declared = json!({ "id": "weird-embed-looking", "model_type": "chat" });
        assert_eq!(classify_model_kind("weird-embed-looking", Some(&declared)), ModelKind::Conversational);
        assert!(is_model_selectable_for_turns("weird-embed-looking", Some(&declared), false));

        // A pipeline tag alone is enough.
        let piped = json!({ "id": "org/thing", "pipeline_tag": "feature-extraction" });
        assert_eq!(classify_model_kind("org/thing", Some(&piped)), ModelKind::Auxiliary);
        let piped2 = json!({ "id": "org/thing", "pipeline_tag": "text-generation" });
        assert_eq!(classify_model_kind("org/thing", Some(&piped2)), ModelKind::Conversational);
        let speech_pipe = json!({ "id": "org/thing", "pipeline_tag": "automatic-speech-recognition" });
        assert_eq!(classify_model_kind("org/thing", Some(&speech_pipe)), ModelKind::Auxiliary);

        // Unknown stays selectable: never hide on a guess.
        let unknown = json!({ "id": "org/mystery" });
        assert_eq!(classify_model_kind("org/mystery", Some(&unknown)), ModelKind::Unknown);
        assert!(
            is_model_selectable_for_turns("org/mystery", Some(&unknown), false),
            "an unrecognised model must still be selectable - hiding on a guess is \
             worse than listing something that turns out to be a chat model"
        );

        // And a model the user has already chosen is NEVER hidden, whatever it
        // looks like.
        assert!(is_model_selectable_for_turns("nvidia/nv-embed", Some(&embedding), true));
        assert!(is_model_selectable_for_turns("nvidia/nv-embed", None, true));

        // Name-only families, no metadata: the ones that are not turn models
        // must be auxiliary, case-insensitively, without touching the chat list
        // below.
        let excluded = [
            // Embeddings.
            "nvidia/nv-embed-v2",
            "BAAI/bge-large-en-v1.5",
            "intfloat/e5-large-v2",
            "Alibaba-NLP/gte-Qwen2-7B-instruct",
            // Rerankers / rankers.
            "BAAI/bge-reranker-v2-m3",
            "nvidia/ranking-vlm",
            // Speech / audio.
            "openai/whisper-large-v3",
            "coqui/tts-1",
            "fish-audio/fish-speech",
            "openai/gpt-4o-audio-preview",
            // Image / video generators.
            "black-forest-labs/FLUX.1-dev",
            "openai/dall-e-3",
            "stabilityai/stable-diffusion-xl-base-1.0",
            "openai/sora-2",
            "google/veo-3",
            "google/imagen-3",
            "midjourney/midjourney-v6",
            // Moderation / guard models.
            "openai/omni-moderation-latest",
            "meta-llama/Llama-Guard-3-8B",
            "nvidia/nemoguard-jailbreak",
            "org/safety-classifier",
            // Decision-style models.
            "org/model-router-7b",
        ];
        for id in excluded {
            assert_eq!(
                classify_model_kind(id, None),
                ModelKind::Auxiliary,
                "{id} is not a turn-taking LLM and must be classified auxiliary"
            );
            assert!(
                !is_model_selectable_for_turns(id, None, false),
                "{id} must not be offered in the picker"
            );
            assert!(
                is_model_selectable_for_turns(id, None, true),
                "{id} must still be usable once the user picks it"
            );
        }

        // Real chat models that MUST survive the heuristics. `command-r` and
        // `o1` are short names, `gemma-2` has a bare number, and
        // `watts-assistant` has "tts" inside a word - the last one is the pin
        // that token matching, not substring matching, decides TTS.
        let chat = [
            "command-r",
            "o1",
            "gemma-2",
            "llama-3.1-8b",
            "deepseek-chat",
            "qwen2.5-coder",
            "openai/gpt-4o",
            "anthropic/claude-sonnet-4",
            "mistralai/mistral-large-2411",
            "qwen/qwen3-235b-a22b",
            "google/gemini-2.5-flash",
            "openai/gpt-oss-20b",
            "acme/watts-assistant",
        ];
        for id in chat {
            assert_eq!(
                classify_model_kind(id, None),
                ModelKind::Unknown,
                "{id} is a chat model and must not be named auxiliary"
            );
            assert!(
                is_model_selectable_for_turns(id, None, false),
                "{id} must stay selectable"
            );
        }

        // Metadata still beats the name in both directions.
        let chat_named_speech = json!({ "id": "org/whisper-chat", "model_type": "chat" });
        assert_eq!(
            classify_model_kind("org/whisper-chat", Some(&chat_named_speech)),
            ModelKind::Conversational
        );
        let declared_judge = json!({ "id": "org/thing", "model_type": "judge" });
        assert_eq!(
            classify_model_kind("org/thing", Some(&declared_judge)),
            ModelKind::Auxiliary,
            "a decision model is dropped when its metadata says so"
        );

        // Output modalities, when present: text-only can hold a turn, anything
        // else cannot.
        let text_out = json!({ "id": "org/mystery", "output_modalities": ["text"] });
        assert_eq!(classify_model_kind("org/mystery", Some(&text_out)), ModelKind::Conversational);
        let image_out = json!({ "id": "org/mystery", "output_modalities": ["text", "image"] });
        assert_eq!(classify_model_kind("org/mystery", Some(&image_out)), ModelKind::Auxiliary);

        // A VLM pipeline still outputs text and must stay selectable.
        let vlm_pipe = json!({ "id": "org/thing", "pipeline_tag": "image-text-to-text" });
        assert!(
            is_model_selectable_for_turns("org/thing", Some(&vlm_pipe), false),
            "image-text-to-text is a chat pipeline, not a generator"
        );
    }

    #[test]
    fn test_known_vs_guessed_context_window() {
        // Known by a family rule: stated, and the budget uses the same number.
        let known_cases = [
            ("meta/llama-3.3-70b-instruct", 128_000usize),
            ("nvidia/llama-3.1-nemotron-70b-instruct", 128_000),
            ("google/gemma-3-12b-it", 128_000),
            ("mistralai/mistral-large-4-1t-a52b", 262_144),
        ];
        for (id, expected) in known_cases {
            assert_eq!(
                infer_known_model_context_window(id, None),
                Some(expected),
                "{} has a family rule, so its window must be reported",
                id
            );
            assert_eq!(
                infer_model_context_window(id, None),
                expected,
                "the budget uses the same number for {}",
                id
            );
        }
        // Unknown: NOT stated, but the budget still gets a number.
        for unknown in [
            "bigcode/starcoder2-15b",
            "nvidia/embed-qa-4",
            "some-vendor/model-nobody-knows",
        ] {
            assert_eq!(
                infer_known_model_context_window(unknown, None),
                None,
                "{} has no rule and no provider, so nothing may be stated",
                unknown
            );
            assert_eq!(
                infer_model_context_window(unknown, None),
                DEFAULT_CONTEXT_WINDOW,
                "the compaction budget keeps a working default for {}",
                unknown
            );
        }
        // A provider's own field wins over the table.
        assert_eq!(
            infer_known_model_context_window(
                "meta/llama-3.3-70b-instruct",
                Some(&json!({ "context_window": 65_536 }))
            ),
            Some(65_536)
        );
        assert_eq!(
            infer_model_context_window(
                "meta/llama-3.3-70b-instruct",
                Some(&json!({ "context_window": 65_536 }))
            ),
            65_536
        );
    }

    // Wave 8E 1a: this test existed but carried no `#[test]` attribute, so it
    // never ran (cargo reported "function is never used"). The assertions are
    // the contract: auto-detect overrides a smaller explicit config, a zero
    // config falls through to the inferred window, and an unrecognised model
    // reports 0 (unknown) rather than a made-up number.
    #[test]
    fn test_effective_max_context_tokens_and_capabilities() {
        assert_eq!(
            effective_max_context_tokens("openai/gpt-5", 128_000, true, None),
            400_000
        );
        assert_eq!(
            effective_max_context_tokens("openai/gpt-5", 64_000, false, None),
            64_000
        );
        assert_eq!(
            effective_max_context_tokens("openai/gpt-5", 0, false, None),
            400_000
        );

        let caps = resolve_model_capabilities("google/gemini-2.5-flash", None);
        assert_eq!(caps.max_context_tokens, 1_048_576);
        assert_eq!(caps.reasoning.support, ReasoningSupport::Configurable);

        // The experimental Google-Search-Model is gone, so an id nobody recognises
        // must resolve to "unknown" rather than to a number nobody reported.
        let unknown = resolve_model_capabilities("some-vendor/model-nobody-knows", None);
        assert_eq!(
            unknown.max_context_tokens, 0,
            "an unrecognised model must report 0 (unknown), not a stated window"
        );
        // ...while the internal budget still gets a working number.
        assert_eq!(
            infer_model_context_window("some-vendor/model-nobody-knows", None),
            DEFAULT_CONTEXT_WINDOW,
            "the compaction budget keeps a usable default"
        );
        // A provider-reported window is still a fact.
        let reported = resolve_model_capabilities(
            "some-vendor/model-nobody-knows",
            Some(&json!({ "context_length": 65_536 })),
        );
        assert_eq!(reported.max_context_tokens, 65_536);
    }

    /// Precedence inside the reported-context reader: the original flat keys
    /// stay first, `top_provider.context_length` stays last, and camelCase
    /// spellings of the known keys are read instead of ignored.
    #[test]
    fn ctx_4_window_precedence_and_key_spellings() {
        let both = json!({
            "context_length": 200_000,
            "top_provider": { "context_length": 32_768 },
        });
        assert_eq!(
            reported_model_context_window(Some(&both)),
            Some(200_000),
            "the flat key was the original first candidate and must stay first"
        );

        let camel = json!({ "metadata": { "maxModelLen": 1_048_576 } });
        assert_eq!(
            reported_model_context_window(Some(&camel)),
            Some(1_048_576),
            "camelCase is the same key with different separators"
        );

        let limits = json!({ "limits": [{ "key": "maxModelLen", "value": 524_288 }] });
        assert_eq!(reported_model_context_window(Some(&limits)), Some(524_288));

        // Exact spellings still win over fuzzy ones in the same object.
        let mixed = json!({ "metadata": { "max_model_len": 65_536, "maxModelLen": 1_048_576 } });
        assert_eq!(reported_model_context_window(Some(&mixed)), Some(65_536));

        // A flat 1M still beats top_provider, the way the original reader did.
        let million_flat = json!({
            "max_model_len": 1_048_576,
            "top_provider": { "context_length": 32_768 },
        });
        assert_eq!(reported_model_context_window(Some(&million_flat)), Some(1_048_576));

        // Case does not matter for the fuzzy pass either.
        let upper = json!({ "metadata": { "MAX_MODEL_LEN": 1_048_576 } });
        assert_eq!(reported_model_context_window(Some(&upper)), Some(1_048_576));
    }

    /// The current image/video generator families classify auxiliary by name,
    /// while a vision/chat id keeps its conversational standing: declared
    /// metadata and text output are consulted before the name, and no
    /// delimited generator token hides an ordinary chat model.
    #[test]
    fn ctx_5_new_generator_families_are_auxiliary_and_vision_stays_selectable() {
        let generators = [
            "bytedance/seedance-1.0-pro",
            "bytedance/seedream-4.0",
            "kuaishou/kling-v2.1",
            "pika/pika-2.2",
            "nvidia/cosmos-predict2-14b",
            "org/lumina-image-2.0",
            "org/skyreels-v2",
            "zhipu/cogvideox-5b",
            "stabilityai/stable-diffusion-3.5-large",
            "org/text-diffusion-v2",
        ];
        for id in generators {
            assert_eq!(
                classify_model_kind(id, None),
                ModelKind::Auxiliary,
                "{id} is a generator, not a turn-taking model"
            );
            assert!(
                !is_model_selectable_for_turns(id, None, false),
                "{id} must not be offered for turns"
            );
            assert!(
                is_model_selectable_for_turns(id, None, true),
                "{id} stays usable once the user has configured it"
            );
        }

        // A VLM with text output is conversational even when its name would
        // otherwise look like a generator: metadata precedence decides.
        let vlm_named_generator = json!({
            "id": "org/lumina-vl-chat",
            "model_type": "vlm",
            "pipeline_tag": "image-text-to-text",
        });
        assert_eq!(
            classify_model_kind("org/lumina-vl-chat", Some(&vlm_named_generator)),
            ModelKind::Conversational,
            "a declared vlm type outputs text and must stay conversational"
        );
        let omni_text_out = json!({
            "id": "org/cosmos-omni",
            "output_modalities": ["text"],
        });
        assert_eq!(
            classify_model_kind("org/cosmos-omni", Some(&omni_text_out)),
            ModelKind::Conversational,
            "a text-only output modality list beats the generator name"
        );

        // Ordinary vision/chat ids carry no generator token and stay listed.
        for id in [
            "qwen/qwen2.5-vl-72b-instruct",
            "openai/gpt-4o-vision-preview",
            "google/gemini-2.5-flash",
            "meta-llama/llama-3.2-11b-vision-instruct",
        ] {
            assert_ne!(
                classify_model_kind(id, None),
                ModelKind::Auxiliary,
                "{id} is a chat/VLM id and must not be filtered"
            );
            assert!(is_model_selectable_for_turns(id, None, false), "{id} stays selectable");
        }
    }

    /// Floats, grouped digits and k/m shorthand are the same number a
    /// provider means; the plausibility bounds still decide what is believed.
    #[test]
    fn ctx_6_context_len_accepts_float_comma_and_suffix_forms() {
        let floats = json!({ "context_length": 1_048_576.0 });
        assert_eq!(reported_model_context_window(Some(&floats)), Some(1_048_576));
        let fractional = json!({ "context_length": 131_072.5 });
        assert_eq!(
            reported_model_context_window(Some(&fractional)),
            None,
            "a non-integral float is not a token count"
        );

        for (raw, expected) in [
            ("1,048,576", 1_048_576usize),
            ("1_048_576", 1_048_576),
            ("131072.0", 131_072),
            ("128k", 128_000),
            ("128K", 128_000),
            ("262.144k", 262_144),
            ("1m", 1_000_000),
            ("2M", 2_000_000),
        ] {
            let item = json!({ "context_length": raw });
            assert_eq!(
                reported_model_context_window(Some(&item)),
                Some(expected),
                "{raw} must parse as {expected}"
            );
        }

        // Shorthand does not smuggle an implausible window past the bounds.
        for raw in ["512", "0.5k", "3m", "banana", "128kk"] {
            let item = json!({ "context_length": raw });
            assert_eq!(
                reported_model_context_window(Some(&item)),
                None,
                "{raw} is not a plausible context window"
            );
        }
    }

    /// `top_provider` is read with the wide spellings, and the added wide
    /// keys are read wherever the wide list applies.
    #[test]
    fn ctx_7_top_provider_wide_keys_and_new_spellings_read() {
        let tp_wide = json!({ "top_provider": { "max_model_len": 524_288 } });
        assert_eq!(reported_model_context_window(Some(&tp_wide)), Some(524_288));
        let tp_seq = json!({ "top_provider": { "max_sequence_length": 262_144 } });
        assert_eq!(reported_model_context_window(Some(&tp_seq)), Some(262_144));
        let tp_ctx = json!({ "top_provider": { "max_ctx": 131_072 } });
        assert_eq!(reported_model_context_window(Some(&tp_ctx)), Some(131_072));

        for (key, expected) in [
            ("max_ctx", 131_072usize),
            ("max_context", 65_536),
            ("token_limit", 32_768),
        ] {
            let item = json!({ "metadata": { key: expected } });
            assert_eq!(
                reported_model_context_window(Some(&item)),
                Some(expected),
                "metadata.{key} must be read"
            );
        }

        // The flat top-level keys still beat a wide top_provider spelling.
        let precedence = json!({
            "context_length": 200_000,
            "top_provider": { "max_model_len": 524_288 },
        });
        assert_eq!(reported_model_context_window(Some(&precedence)), Some(200_000));
    }

    /// Newer provider spellings, nested wrappers, and additional family ids.
    #[test]
    fn ctx_8_nested_and_wide_context_aliases() {
        for (item, expected) in [
            (json!({"metadata": {"max_model_length": 262_144usize}}), 262_144usize),
            (json!({"info": {"limits": {"context_token_limit": 131_072usize}}}), 131_072),
            (json!({"details": {"attributes": {"n_ctx": 32_768usize}}}), 32_768),
            (json!({"config": {"max_input_length": 65_536usize}}), 65_536),
            (
                json!({"spec": {"limits": [{"type": "context_length", "max": 16_384usize}]}}),
                16_384,
            ),
        ] {
            assert_eq!(
                reported_model_context_window(Some(&item)),
                Some(expected),
                "{item}"
            );
        }

        // Family coverage for newer Claude, Grok, Cohere, and Kimi ids.
        assert_eq!(
            infer_known_model_context_window("anthropic/claude-sonnet-4-6", None),
            Some(200_000)
        );
        assert_eq!(
            infer_known_model_context_window("x-ai/grok-code-fast-1", None),
            Some(131_072)
        );
        assert_eq!(
            infer_known_model_context_window("cohere/command-a-03-2025", None),
            Some(256_000)
        );
        assert_eq!(
            infer_known_model_context_window("moonshotai/kimi-k2", None),
            Some(256_000)
        );
    }
}
