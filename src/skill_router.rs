//! Deterministic, dependency-free skill router.
//!
//! Given a user message plus the skills the current workspace exposes, the router
//! returns a ranked list of skill matches so a matched skill's instructions can be
//! injected as a labelled `[SYSTEM COMMAND DIRECTIVE /<skill>]` block without the
//! user having to type `/skill-name` by hand.
//!
//! Design goals:
//! - **Explainable.** Every match reports the terms that produced its score, and
//!   the score is a plain weighted sum (see [`SCORE_DENOMINATOR`], the weight
//!   constants below). No hidden state, no model calls, no randomness.
//! - **Safe.** A skill is only ever injected when its confidence clears
//!   [`DEFAULT_MIN_CONFIDENCE`]; the leader must also beat the runner-up by
//!   [`DEFAULT_MIN_MARGIN`] before it is treated as a single, dominant intent.
//!   Multi-intent messages get at most [`DEFAULT_MAX_SKILLS`] skills, and an
//!   explicit `/slash` command always wins (the caller never routes when a slash
//!   command is present).
//! - **Cheap.** Word stemming + set membership only, so routing costs nothing at
//!   runtime and is fully testable.

use crate::config::SkillDefinition;

/// Minimum confidence (0.0..=1.0) for a skill to be injected at all.
pub const DEFAULT_MIN_CONFIDENCE: f32 = 0.35;
/// Maximum number of skills injected for one message (multi-intent cap).
pub const DEFAULT_MAX_SKILLS: usize = 2;
/// Confidence gap the leader must hold over the next-best match before it is
/// treated as one dominant intent instead of an ambiguous multi-intent message.
pub const DEFAULT_MIN_MARGIN: f32 = 0.05;
/// Hard safety cap: never inject more than this many skills, whatever the config
/// says, so a misconfigured value cannot flood the context.
pub const MAX_INJECTABLE_SKILLS: usize = 4;

/// Confidence saturation constant: `confidence = raw / (raw + SCORE_DENOMINATOR)`.
/// Chosen so a single trigger hit (1.2) lands at ~0.32 (below the default gate)
/// while two trigger hits (~0.48) or one hit plus a name match (~0.46) clear it:
/// routing needs more than one signal.
const SCORE_DENOMINATOR: f32 = 2.6;

/// Weight of one matched trigger keyword.
const TRIGGER_HIT_WEIGHT: f32 = 1.2;
/// Trigger matches above this count add nothing (one strong skill rarely needs more).
const MAX_TRIGGER_HITS: usize = 3;
/// Weight of matching the whole skill name (every name part is present).
const NAME_HIT_WEIGHT: f32 = 1.0;
/// Weight of matching one `-`/`_` separated part of the skill name.
const NAME_PART_WEIGHT: f32 = 0.5;
/// Weight of one low-signal hint (description/body keyword). Hints alone can never
/// reach the default confidence gate: [`MAX_HINT_HITS`] of them score 1.05 (~0.29).
const HINT_HIT_WEIGHT: f32 = 0.35;
const MAX_HINT_HITS: usize = 3;
/// Weight of an `@tool` mention the skill actually references. A hint only: it can
/// lift a skill over the gate, but a missing mention never blocks a match.
const TOOL_HINT_WEIGHT: f32 = 0.5;
const MAX_TOOL_HINTS: usize = 2;
/// Keywords shorter than this are ignored entirely.
///
/// Public because `builtin_skills`'s routing-policy test walks the same
/// expansion the router performs, and it needs the real constant rather than a
/// copy that can drift out of step with the router.
pub const MIN_KEYWORD_LEN: usize = 3;
/// A keyword this long also matches by prefix (`research` ~ `researcher`).
/// A keyword shorter than this must match a stem exactly; prefix matching only
/// kicks in at 5+ characters (see [`keyword_matches`]).
const PREFIX_MATCH_MIN_LEN: usize = 5;

/// Low-signal words that carry no routing information on their own.
const STOPWORDS: &[&str] = &[
    "the", "and", "for", "are", "but", "not", "you", "all", "any", "can", "her", "was", "one",
    "our", "out", "get", "has", "him", "his", "how", "its", "new", "now", "old", "see", "two",
    "who", "did", "she", "too", "use", "that", "this", "with", "have", "from", "they", "know",
    "want", "been", "good", "much", "some", "time", "very", "when", "just", "like", "long",
    "make", "many", "more", "only", "over", "such", "take", "than", "them", "well", "what",
    "will", "your", "about", "after", "again", "being", "below", "between", "both", "could",
    "does", "done", "down", "each", "else", "even", "ever", "every", "here", "into", "let",
    "lets", "made", "most", "must", "need", "next", "once", "other", "please", "really",
    "same", "should", "since", "still", "then", "there", "these", "those", "under", "until",
    "upon", "also", "away", "back", "because", "before", "best", "better", "cant", "doing",
    "don", "few", "give", "going", "gone", "got", "great", "had", "hard", "help", "hi", "hey",
    "hello", "huh", "isnt", "keep", "kind", "last", "later", "least", "left", "less", "lot",
    "maybe", "mean", "might", "mine", "near", "never", "off", "ok", "okay", "own", "per",
    "put", "rather", "right", "said", "say", "says", "seem", "seen", "set", "shall", "sure",
    "thanks", "thank", "thx", "yes", "yep", "no", "nope", "yo", "sup", "lol", "th", "us", "we",
    "why", "yet", "thing", "things", "stuff", "way", "ways", "able", "ask", "asks", "try",
    "tries", "tried", "using", "used", "uses", "via", "etc", "im", "ive", "id", "youre",
    "youll", "youve", "ur", "pls", "would", "may", "dont", "wont", "arent", "wasnt", "got",
];

/// Ordinary engineering words any coding turn contains, which must never ride
/// the corpus-uniqueness bonus in [`score_skill`].
///
/// That bonus answers "is this word that skill's subject matter?" for a trigger
/// claimed by exactly one skill in the corpus. A word like `check` has no such
/// answer: `reviewer` is the only skill claiming it because nobody else bothers,
/// and the word is in nearly every message. Charging it for that uniqueness put
/// a bare "check" at 1.2 + 0.28 = 1.48 -> confidence 0.36, which cleared the
/// 0.35 gate on ONE ordinary verb and injected the `reviewer` skill for
/// "/etc/hosts check" - a file path, not a skill request.
///
/// The generalists - `code`, `reviewer`, `web-research` - may still claim these
/// words as triggers, because the project WANTS "check this diff" to reach
/// `reviewer`: the distinctive word is the second signal (`check` + `diff` =
/// 2.4 -> 0.48) and the ordinary verb only ever contributes the first one. What
/// is withheld is the bonus, never the trigger.
///
/// The single source of truth for the list (the words themselves are asserted
/// against every skill by `builtin_skills`'s routing-policy test).
pub const GENERIC_TRIGGER_WORDS: &[&str] = &[
    // The verbs that caused it. `read` and `write` are what an ordinary
    // coding turn is made of, so any skill claiming them competes with
    // `code`, `codebase-analysis` and `web-research` on every message.
    "read", "reads", "write", "writes", "fix", "fixes", "make", "makes",
    "check", "checks", "run", "runs", "build", "builds", "update", "updates",
    "change", "changes", "help", "use", "using", "used",
];

/// True when a trigger is one of [`GENERIC_TRIGGER_WORDS`].
///
/// Compared the way the router matches - by stem, tolerating a silent trailing
/// `e` - so an inflected or plural claim (`checks`, `fixes`, `building`) is
/// judged as the same ordinary word rather than slipping past as a specialist
/// noun.
fn is_generic_trigger(keyword: &str) -> bool {
    let lower = keyword.to_ascii_lowercase();
    if GENERIC_TRIGGER_WORDS.contains(&lower.as_str()) {
        return true;
    }
    let stemmed = stem(&lower);
    GENERIC_TRIGGER_WORDS
        .iter()
        .any(|w| stem_eq(&stem(w), &stemmed))
}

/// Routing knobs, derived from `HarnessConfig`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RouterSettings {
    /// Minimum confidence before a skill may be injected.
    pub min_confidence: f32,
    /// Maximum skills injected for one message (capped by [`MAX_INJECTABLE_SKILLS`]).
    pub max_skills: usize,
    /// Confidence gap that marks the leader as a single, dominant intent.
    pub min_margin: f32,
}

impl Default for RouterSettings {
    fn default() -> Self {
        Self {
            min_confidence: DEFAULT_MIN_CONFIDENCE,
            max_skills: DEFAULT_MAX_SKILLS,
            min_margin: DEFAULT_MIN_MARGIN,
        }
    }
}

impl RouterSettings {
    /// Clamp untrusted config values into a sane, finite range.
    pub fn clamped(&self) -> Self {
        let min_confidence = if self.min_confidence.is_finite() {
            self.min_confidence.clamp(0.0, 1.0)
        } else {
            DEFAULT_MIN_CONFIDENCE
        };
        let min_margin = if self.min_margin.is_finite() {
            self.min_margin.clamp(0.0, 1.0)
        } else {
            DEFAULT_MIN_MARGIN
        };
        let max_skills = self.max_skills.min(MAX_INJECTABLE_SKILLS);
        Self { min_confidence, max_skills, min_margin }
    }
}

/// A skill in the shape the router scores it: high-signal `triggers` plus
/// low-signal `hints`.
#[derive(Debug, Clone, PartialEq)]
pub struct RoutableSkill {
    pub name: String,
    pub description: String,
    pub content: String,
    pub path: String,
    /// High-signal keywords (skill name parts plus a curated list).
    pub triggers: Vec<String>,
    /// Low-signal keywords (description/body words) that only add small weight.
    pub hints: Vec<String>,
}

impl RoutableSkill {
    /// Build a routable view of a shipped built-in skill.
    pub fn from_builtin(skill: &crate::builtin_skills::BuiltinSkill) -> Self {
        let mut triggers = name_parts(&skill.name);
        for t in skill.triggers {
            triggers.push((*t).to_string());
        }
        let mut hints = keywords(&skill.description, 8);
        hints.extend(frequent_keywords(&skill.content, 6));
        Self {
            name: skill.name.to_string(),
            description: skill.description.to_string(),
            content: skill.content.to_string(),
            path: format!("builtin://{}", skill.name),
            triggers: expand_keywords(triggers),
            hints: dedupe(hints),
        }
    }

    /// Build a routable view of a discovered workspace skill. Workspace skills
    /// carry no explicit trigger list, so their name parts and description/body
    /// keywords act as signals.
    pub fn from_definition(def: &SkillDefinition) -> Self {
        let mut raw_triggers = name_parts(&def.name);
        if def.triggers.is_empty() && !def.path.starts_with("builtin://") {
            // Workspace skills without explicit frontmatter `triggers:` still auto-route
            // cleanly by promoting up to 4 distinctive description keywords.
            raw_triggers.extend(keywords(&def.description, 4));
        } else {
            for t in &def.triggers {
                let clean = t.trim().to_ascii_lowercase();
                if !clean.is_empty() {
                    raw_triggers.push(clean);
                }
            }
        }
        Self {
            name: def.name.clone(),
            description: def.description.clone(),
            content: def.content.clone(),
            path: def.path.clone(),
            triggers: expand_keywords(raw_triggers),
            hints: dedupe(
                keywords(&def.description, 8)
                    .into_iter()
                    .chain(frequent_keywords(&def.content, 6))
                    .collect(),
            ),
        }
    }

    /// Build a routable view of a discovered definition, merging in the matching
    /// built-in's curated `triggers` when one shares its name and the definition
    /// does not already specify custom triggers.
    pub fn from_definition_merged(
        def: &SkillDefinition,
        builtins: &[crate::builtin_skills::BuiltinSkill],
    ) -> Self {
        let mut merged = Self::from_definition(def);
        if def.triggers.is_empty() {
            if let Some(builtin) = builtins.iter().find(|b| b.name == def.name) {
                let mut triggers = name_parts(&def.name);
                triggers.extend(builtin.triggers.iter().map(|s| s.to_string()));
                merged.triggers = expand_keywords(triggers);
            }
        }
        merged
    }
}

/// One routed skill plus the evidence that produced the decision.
#[derive(Debug, Clone, PartialEq)]
pub struct SkillMatch {
    pub name: String,
    pub path: String,
    pub description: String,
    pub content: String,
    /// Saturated 0.0..=1.0 confidence: `raw / (raw + SCORE_DENOMINATOR)`.
    pub confidence: f32,
    /// The raw weighted sum behind `confidence`.
    pub score: f32,
    /// Trigger/name keywords that matched the message.
    pub matched_terms: Vec<String>,
    /// `@tool` mentions the skill references.
    pub tool_hints: Vec<String>,
}

/// Case-insensitive, stem-friendly view of a user message.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MessageFeatures {
    /// Stems of the meaningful words in the message.
    pub stems: Vec<String>,
    /// `@tool` mentions (without the `@`), e.g. `bash`, `browser_ui`.
    pub tool_mentions: Vec<String>,
}

/// Strip fenced code blocks (```...```) so pasted logs, HTML, or JSON payloads
/// do not pollute natural-language intent routing.
///
/// Fences are removed by segment, not by line: an inline ```cargo test``` in
/// the middle of a sentence keeps the prose on both sides, and a line that
/// merely starts with a fence no longer swallows everything after it. A space
/// is left where each segment was removed so the surrounding words stay apart.
fn strip_fenced_code_blocks(message: &str) -> String {
    if !message.contains("```") {
        return message.to_string();
    }
    let mut out = String::with_capacity(message.len());
    let mut in_fence = false;
    let mut rest = message;
    while let Some(idx) = rest.find("```") {
        if !in_fence {
            out.push_str(&rest[..idx]);
        }
        out.push(' ');
        rest = &rest[idx + 3..];
        in_fence = !in_fence;
    }
    if !in_fence {
        out.push_str(rest);
    }
    if out.trim().is_empty() {
        // If the entire prompt was a fenced block, fall back to the raw text.
        message.to_string()
    } else {
        out
    }
}

/// Tokenize a message into stems plus `@tool` mentions.
pub fn analyze_message(message: &str) -> MessageFeatures {
    const TRIM: &[char] = &[
        '.', ',', ';', ':', '!', '?', '(', ')', '[', ']', '{', '}', '"', '\'', '`', '*', '<',
        '>', '=', '|', '\\', '/', '~', '#', '$', '%', '^', '&', '+',
    ];
    const NEGATORS: &[&str] = &[
        "dont", "don't", "not", "without", "skip", "never", "avoid", "no",
    ];
    let prose = strip_fenced_code_blocks(message);
    let mut stems: Vec<String> = Vec::new();
    let mut tool_mentions: Vec<String> = Vec::new();
    // Tool mentions and prose stems are separate namespaces: `@bash` and the
    // word "bash" must both survive, and neither may suppress the other.
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut seen_tools: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut negate_window: usize = 0;

    for raw in prose.split_whitespace() {
        let cleaned = raw.trim_matches(|c| TRIM.contains(&c));
        if cleaned.is_empty() {
            continue;
        }
        let lower_raw = cleaned.to_ascii_lowercase();
        if NEGATORS.contains(&lower_raw.as_str()) {
            negate_window = 2;
            continue;
        }
        if let Some(rest) = cleaned.strip_prefix('@') {
            let name = rest.trim_matches(|c| TRIM.contains(&c));
            // An @mention is a routing hint, never a requirement.
            if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                && !name.is_empty()
            {
                push_unique(&mut tool_mentions, &mut seen_tools, &name.to_ascii_lowercase());
            }
            negate_window = 0;
            continue;
        }
        if negate_window > 0 {
            negate_window -= 1;
            // Skip the directly negated token unless it ends a clause.
            if raw.ends_with('.') || raw.ends_with(',') || raw.ends_with(';') {
                negate_window = 0;
            }
            continue;
        }
        // Keep the whole token (`read_file`) and split compound separators &
        // camelCase boundaries so `SSRF/CRLF`, `fetcher.py`, and `verifyJwt`
        // trigger the right skill keywords without losing whole identifiers.
        push_token(cleaned, &mut stems, &mut seen);
        for part in cleaned.split(|c| matches!(c, '_' | '-' | '/' | '.' | ':' | '+')) {
            if part.len() >= MIN_KEYWORD_LEN {
                push_token(part, &mut stems, &mut seen);
            }
            for sub in split_camel_case(part) {
                if sub.len() >= MIN_KEYWORD_LEN {
                    push_token(sub, &mut stems, &mut seen);
                }
            }
        }
    }

    MessageFeatures { stems, tool_mentions }
}

fn split_camel_case(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    if bytes.len() < 4 || !s.is_ascii() {
        return Vec::new();
    }
    let mut parts = Vec::new();
    let mut start = 0;
    for i in 1..bytes.len() {
        if bytes[i].is_ascii_uppercase() && bytes[i - 1].is_ascii_lowercase() {
            parts.push(&s[start..i]);
            start = i;
        }
    }
    if start > 0 {
        parts.push(&s[start..]);
    }
    parts
}

fn push_token(
    raw: &str,
    stems: &mut Vec<String>,
    seen: &mut std::collections::HashSet<String>,
) {
    let lower = raw.to_ascii_lowercase();
    // Stopwords are checked on the raw token as well as the stem: `this` ->
    // `thi` and `does` -> `doe` are not stopwords, but the words are. The
    // possessive form is checked too, so `this's` does not sneak through.
    if STOPWORDS.contains(&lower.as_str()) || STOPWORDS.contains(&strip_possessive(&lower)) {
        return;
    }
    let stemmed = stem(&lower);
    if stemmed.len() < MIN_KEYWORD_LEN || STOPWORDS.contains(&stemmed.as_str()) {
        return;
    }
    push_unique(stems, seen, &stemmed);
}

fn push_unique(
    out: &mut Vec<String>,
    seen: &mut std::collections::HashSet<String>,
    value: &str,
) {
    if seen.insert(value.to_string()) {
        out.push(value.to_string());
    }
}

/// Very small suffix stemmer: `researching` -> `research`, `tests` -> `test`.
/// It is intentionally lossy and symmetric, which is all the router needs.
/// Compound words containing `-` or `_` are left whole: `read_file` must stay a
/// tool name, not become `read_file`.
///
/// A trailing possessive apostrophe is not part of the word: `page's` is
/// `page`, `pages'` is `pages`. Stripped before any other rule runs so a
/// possessive cannot fool the suffix logic (or leak an apostrophe into a stem).
fn strip_possessive(word: &str) -> &str {
    word.strip_suffix("'s")
        .or_else(|| word.strip_suffix("\u{2019}s"))
        .or_else(|| word.strip_suffix('\''))
        .or_else(|| word.strip_suffix('\u{2019}'))
        .unwrap_or(word)
}

/// The two rules that keep a letter instead of throwing it away carry the
/// weight:
/// - `-es` keeps its `e` unless the stem already ends in a doubled sibilant
///   (`notes` -> `note`, `cases` -> `case`, `matches` -> `match`,
///   `classes` -> `class`). Stripping both letters turned `notes` into `not`,
///   which the stopword list then deleted outright, so the word vanished from
///   the message instead of routing anything.
/// - `-ed` rebuilds the silent `e` of the `-ate`/`-ize`/`-ise`/`-ute` families
///   (`isolated` -> `isolate`), because `isolat` can never match an `isolate`
///   trigger. Every other past tense still just loses the suffix, so
///   `rendered` -> `render` and `needed` -> `need` are unchanged.
///
/// A suffix is removed once, not repeatedly: `trim_end_matches` used to eat
/// `needed` down to `ne` and `exceeded` down to `exce`.
pub fn stem(word: &str) -> String {
    // Possessives first: "page's" -> "page", "pages'" -> "pages" -> "page".
    let lower = word.to_ascii_lowercase();
    let w = strip_possessive(&lower);
    if w.contains('-') || w.contains('_') {
        return w.to_string();
    }
    let strip = |suffix: &str| {
        w.strip_suffix(suffix)
            .map(|s| s.to_string())
            .unwrap_or_else(|| w.to_string())
    };
    // A plural of a word the later rules inflect must reach the same stem as
    // its singular: `strings` and `string` are one word, and stripping the bare
    // `s` first would stop `strings` at `string` while `string` itself became
    // `str`. Re-stem the singular instead of taking the short road.
    if w.len() > 3 && w.ends_with('s') && !w.ends_with("ss") {
        let singular = &w[..w.len() - 1];
        if singular.ends_with("ing") || singular.ends_with("ed") {
            return stem(singular);
        }
    }
    if w.len() > 4 && w.ends_with("ies") {
        return format!("{}y", &w[..w.len() - 3]);
    }
    if w.len() > 5 && w.ends_with("ing") {
        let base = &w[..w.len() - 3];
        // A base with no vowel is not an English stem: `string` is a noun, not
        // `str` + `ing`, and stripping it would split the word from its own
        // plural. Every real -ing base carries a vowel (`test`, `brows`, `runn`).
        if base.chars().any(|c| matches!(c, 'a' | 'e' | 'i' | 'o' | 'u' | 'y')) {
            return strip("ing");
        }
    }
    if w.len() > 4 && w.ends_with("ed") {
        let silent_e = ["ated", "ized", "ised", "uted"]
            .iter()
            .any(|family| w.len() > family.len() && w.ends_with(family));
        let base = strip("ed");
        return if silent_e { format!("{base}e") } else { base };
    }
    if w.len() > 4 && w.ends_with("es") {
        let base = &w[..w.len() - 2];
        // A doubled sibilant (or an `x`/`z`) really does lose the `e`
        // ("matches" -> "match", "classes" -> "class", "boxes" -> "box"); a
        // bare trailing `s` does not, because then the `e` belongs to the stem
        // ("cases" -> "case", "houses" -> "house").
        let sibilant = base.ends_with("ss")
            || base.ends_with("sh")
            || base.ends_with("ch")
            || base.ends_with('x')
            || base.ends_with('z');
        return if sibilant {
            base.to_string()
        } else {
            format!("{base}e")
        };
    }
    if w.len() > 3 && w.ends_with('s') && !w.ends_with("ss") {
        return strip("s");
    }
    w.to_string()
}

/// The full skill name plus each `-`/`_` separated part, longest first.
pub fn name_parts(name: &str) -> Vec<String> {
    let mut parts = vec![name.to_string()];
    for part in name.split(|c| c == '-' || c == '_') {
        if part.len() >= MIN_KEYWORD_LEN {
            parts.push(part.to_string());
        }
    }
    dedupe(parts)
}

/// First N meaningful words of a text, in order (for descriptions).
fn keywords(text: &str, limit: usize) -> Vec<String> {
    let features = analyze_message(text);
    features
        .stems
        .into_iter()
        .filter(|s| s.len() > 3)
        .take(limit)
        .collect()
}

/// The N most frequent meaningful words of a body, so workspace skills route on
/// their subject matter without an explicit trigger list.
fn frequent_keywords(text: &str, limit: usize) -> Vec<String> {
    let features = analyze_message(text);
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for s in features.stems {
        if s.len() <= 3 {
            continue;
        }
        if !counts.contains_key(&s) {
            order.push(s.clone());
        }
        *counts.entry(s).or_insert(0) += 1;
    }
    order.sort_by(|a, b| counts[b].cmp(&counts[a]).then_with(|| a.cmp(b)));
    order.into_iter().take(limit).collect()
}

fn dedupe(items: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    items
        .into_iter()
        .filter(|s| seen.insert(s.clone()))
        .collect()
}

/// Two stems are the same word when they differ at most by a silent trailing
/// `e`: `optimiz` ~ `optimize`, `trac` ~ `trace`, `profil` ~ `profile`. The
/// message stemmer must strip a silent `e` to match real `-ing`/`-e` verbs, and
/// without this the two sides of the comparison never line up either way.
fn stem_eq(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    a.strip_suffix('e') == Some(b) || b.strip_suffix('e') == Some(a)
}

/// Identity of a stem for "one signal per word" bookkeeping.
///
/// Matching treats a silent trailing `e` as the same word ([`stem_eq`]), so the
/// accounting that must not score one word twice has to use the same identity:
/// `optimize` and `optimiz` are one signal, not two.
fn signal_key(stemmed: &str) -> &str {
    stemmed.strip_suffix('e').unwrap_or(stemmed)
}

/// True when a message stem matches a keyword, exactly or by prefix.
///
/// Matching tolerates a silent trailing `e` in either direction, so `optimiz`
/// (from `optimizing`) matches `optimize` and vice versa. Prefix matching is
/// one-directional and single-word only: `refactor` matches `refactoring`, but
/// the phrase `refactor plan` never matches just `refactor` (a phrase trigger
/// is graded by [`phrase_match`]), and `skill-authoring` never matches just
/// `skill` (that is a name *part* hit).
///
/// Prefixes are only trusted at 5+ characters. A 4-letter abbreviation such as
/// `diff` (a `reviewer` trigger) is a *word*, not a stem family: letting it
/// prefix-match made `diff` fire on "different", which routed a plain
/// game-building task to the reviewer skill on a 0.37-confidence ghost match.
/// Short keywords must therefore match exactly.
fn keyword_matches(keyword: &str, stems: &[String]) -> bool {
    stem_matches(&stem(keyword), stems)
}

/// [`keyword_matches`] for a key that is already a stem.
///
/// [`phrase_words`] returns stems, so grading a phrase with `keyword_matches`
/// stemmed them a second time - and the stemmer is not idempotent: `browsing`
/// became `brows`, which `stem` then shortened to `brow`.
fn stem_matches(key: &str, stems: &[String]) -> bool {
    if key.len() < MIN_KEYWORD_LEN || key.contains(char::is_whitespace) {
        return false;
    }
    stems
        .iter()
        .any(|s| stem_eq(s, key) || (key.len() >= PREFIX_MATCH_MIN_LEN && s.starts_with(key)))
}

/// True when two stems are members of the same word family, in either
/// direction: `review`/`reviewer` and `create`/`created` are one word, while
/// `diff`/`different` is not.
///
/// Used where the *longer* side is the one being named - a one-word skill name
/// is named by the word the user typed for it (see [`score_skill`]). Trigger
/// matching stays one-directional, because there the shorter keyword is the
/// authored signal and the longer message stem is the guess.
fn same_word_family(a: &str, b: &str) -> bool {
    if stem_eq(a, b) {
        return true;
    }
    if a.len() < PREFIX_MATCH_MIN_LEN || b.len() < PREFIX_MATCH_MIN_LEN {
        return false;
    }
    a.starts_with(b) || b.starts_with(a)
}

/// Expand keywords into individually matchable terms.
///
/// A multi-word entry stays whole: [`phrase_match`] grades it as a phrase, so
/// `multi-agent review` is evidence when the message carries its words and is
/// worth nothing when it carries only `review`. Splitting a phrase into bare
/// words used to make each word a full-strength trigger of its own, which is how
/// `isolate the change` scored on a message that merely mentioned a
/// `changelog`, and how `rows returned` scored twice on "returns the rows".
/// Single-word entries (the common case: name parts, bare verbs) are unchanged.
fn expand_keywords<I: IntoIterator<Item = String>>(items: I) -> Vec<String> {
    let out: Vec<String> = items.into_iter().map(|i| i.to_ascii_lowercase()).collect();
    dedupe(out)
}

/// How much of a phrase trigger the message carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PhraseMatch {
    /// No attestable word is present.
    None,
    /// Some, but not all, attestable words are present: hint-strength evidence.
    Partial,
    /// Every attestable word is present: one trigger hit.
    Full,
}

/// The attestable word stems of a phrase: stopwords and sub-keyword-length
/// words are not evidence either way.
fn phrase_words(phrase: &str) -> Vec<String> {
    let mut words = Vec::new();
    for word in phrase.split_whitespace() {
        // Raw word first for the same reason as in `push_token`.
        let lower = word.to_ascii_lowercase();
        if STOPWORDS.contains(&lower.as_str()) || STOPWORDS.contains(&strip_possessive(&lower)) {
            continue;
        }
        let stemmed = stem(word);
        if stemmed.len() < MIN_KEYWORD_LEN || STOPWORDS.contains(&stemmed.as_str()) {
            continue;
        }
        words.push(stemmed);
    }
    words
}

/// Grade a phrase trigger against the message stems.
///
/// A word the router can never attest - shorter than [`MIN_KEYWORD_LEN`], or a
/// stopword - is not evidence either way, so "show me" cannot prove `me`. A
/// phrase left with a single attestable word is a phrase in name only and never
/// reaches [`PhraseMatch::Full`]: `link to` is worth a hint on the word `link`,
/// never a trigger hit.
fn phrase_match(phrase: &str, stems: &[String]) -> PhraseMatch {
    let words = phrase_words(phrase);
    if words.is_empty() {
        return PhraseMatch::None;
    }
    let present = words.iter().filter(|w| stem_matches(w, stems)).count();
    if words.len() == 1 {
        return if present > 0 {
            PhraseMatch::Partial
        } else {
            PhraseMatch::None
        };
    }
    if present == 0 {
        PhraseMatch::None
    } else if present == words.len() {
        PhraseMatch::Full
    } else {
        PhraseMatch::Partial
    }
}

/// Score every skill against a message and return the ones worth injecting,
/// ranked best-first.
pub fn route_skills(
    message: &str,
    skills: &[RoutableSkill],
    settings: RouterSettings,
) -> Vec<SkillMatch> {
    route_skills_detailed(message, skills, settings).0
}

/// Score every skill and return `(selected, all_scored_candidates)` for both
/// live routing and the dry-run `/api/skills/route` inspection endpoint.
pub fn route_skills_detailed(
    message: &str,
    skills: &[RoutableSkill],
    settings: RouterSettings,
) -> (Vec<SkillMatch>, Vec<SkillMatch>) {
    let settings = settings.clamped();
    let features = analyze_message(message);
    if features.stems.is_empty() {
        return (Vec::new(), Vec::new());
    }

    // Corpus document frequency: how many skills claim each trigger stem. A
    // stem claimed by exactly one skill in the corpus is that skill's subject
    // matter, so it earns a specificity bonus (see score_skill). Phrases carry
    // no df: a phrase hit is already one signal, not a bag of words.
    let mut trigger_df: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for skill in skills {
        let mut skill_stems: std::collections::HashSet<String> = std::collections::HashSet::new();
        for kw in &skill.triggers {
            if !kw.contains(char::is_whitespace) {
                // Key by the same identity matching uses: `optimize` and
                // `optimizing` are one claimed word, not two unique ones.
                skill_stems.insert(signal_key(&stem(kw)).to_string());
            }
        }
        for st in skill_stems {
            *trigger_df.entry(st).or_insert(0) += 1;
        }
    }

    let mut scored: Vec<SkillMatch> = skills
        .iter()
        .filter_map(|skill| score_skill(&features, skill, &trigger_df, skills.len()))
        .collect();
    // Rank by confidence, then by name so equal scores are stable.
    scored.sort_by(|a, b| {
        b.confidence
            .partial_cmp(&a.confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });

    if settings.max_skills == 0 {
        return (Vec::new(), scored);
    }

    let Some(leader) = scored.first() else {
        return (Vec::new(), scored);
    };
    // Absolute gate: a low-signal message never injects anything.
    if leader.confidence < settings.min_confidence {
        return (Vec::new(), scored);
    }
    // Relative gate: only a clear leader is a single intent. A near-tie means the
    // message carries several intents, so the top candidates are injected together.
    let dominant = scored
        .get(1)
        .map(|runner_up| leader.confidence - runner_up.confidence >= settings.min_margin)
        .unwrap_or(true);
    if dominant {
        return (vec![leader.clone()], scored);
    }

    let selected = scored
        .iter()
        .filter(|m| m.confidence >= settings.min_confidence)
        .take(settings.max_skills)
        .cloned()
        .collect();
    (selected, scored)
}

/// True when `needle` occurs in `haystack` as a whole word.
///
/// A tool hint is evidence only when the tool name is the word, not a fragment
/// of one: `@read` must not count as a reference to a skill whose body says
/// `thread`. `_` counts as a word character, so `read` does not match
/// `read_file` either - they are different tools.
fn contains_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    haystack.match_indices(needle).any(|(start, _)| {
        let end = start + needle.len();
        let before = haystack[..start].chars().next_back();
        let after = haystack[end..].chars().next();
        before.map_or(true, |c| !(c.is_alphanumeric() || c == '_'))
            && after.map_or(true, |c| !(c.is_alphanumeric() || c == '_'))
    })
}

/// Weighted scoring of one skill; `None` when nothing matched.
fn score_skill(
    features: &MessageFeatures,
    skill: &RoutableSkill,
    trigger_df: &std::collections::HashMap<String, usize>,
    corpus_size: usize,
) -> Option<SkillMatch> {
    let mut matched: Vec<String> = Vec::new();
    // Count each distinct keyword once: a keyword repeated in the trigger list
    // (the name and an explicit trigger often coincide) must not score twice.
    let mut seen_triggers: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut trigger_hits = 0usize;
    let mut unique_trigger_bonus = 0.0f32;
    // A fragment of a phrase trigger is only a hint, so it shares the hint
    // budget with the description/body keywords.
    let mut hint_hits = 0usize;
    // Every stem that already scored this call. A stem that counted as a
    // trigger hit must not score again as a name part or a hint, so one
    // surface form of a word is one signal, never three.
    let mut counted_stems: std::collections::HashSet<String> = std::collections::HashSet::new();
    for keyword in &skill.triggers {
        let stemmed = stem(keyword);
        if STOPWORDS.contains(&keyword.to_ascii_lowercase().as_str())
            || STOPWORDS.contains(&stemmed.as_str())
            || !seen_triggers.insert(signal_key(&stemmed).to_string())
        {
            continue;
        }
        if keyword.contains(char::is_whitespace) {
            // A phrase trigger is graded as a phrase, never as its bare words,
            // and whichever way it scores, its words are spent: they must not
            // score again as name parts or hints.
            match phrase_match(keyword, &features.stems) {
                PhraseMatch::Full => trigger_hits += 1,
                PhraseMatch::Partial => hint_hits += 1,
                PhraseMatch::None => continue,
            }
            for word in phrase_words(keyword) {
                if stem_matches(&word, &features.stems) {
                    counted_stems.insert(signal_key(&word).to_string());
                }
            }
            matched.push(keyword.clone());
            continue;
        }
        if keyword_matches(keyword, &features.stems) {
            trigger_hits += 1;
            counted_stems.insert(signal_key(&stemmed).to_string());
            // A trigger claimed by exactly one skill in the corpus is that
            // skill's subject matter, so it earns a modest specificity bonus:
            // one unambiguous signal clears the gate. Derived from the corpus
            // itself (no term whitelist) and capped as before. It is withheld
            // in tiny corpora, where an arbitrary "unique" verb says nothing -
            // a generalist verb unique in a tiny corpus must not clear the
            // gate. A trigger that doubles as the skill's name part qualifies
            // too: naming the subject ("graphql" for graphql-api) is the
            // strongest evidence there is, and the name-part path adds no score
            // of its own for the same stem (see `counted_stems`).
            //
            // The bonus is also withheld for [`GENERIC_TRIGGER_WORDS`]: it is
            // for unambiguous specialist nouns (kubernetes, graphql), not for the
            // ordinary verbs every turn is made of. Claimed by one skill or
            // not, "check" is not a skill request - "check this diff" routes
            // because `diff` is there as the second signal.
            if corpus_size >= 4
                && trigger_df.get(signal_key(&stemmed)).copied().unwrap_or(0) == 1
                && !is_generic_trigger(&stemmed)
            {
                unique_trigger_bonus = (unique_trigger_bonus + 0.28).min(0.45);
            }
            matched.push(keyword.clone());
        }
    }

    // Name matching: the full name (every part present) is worth more than a lone
    // part, so `skill` alone does not fully fire `skill-authoring`. A one-word
    // name is also *named* by any stem-family relative of it, so the word the
    // user actually typed for the skill counts: `review` names `reviewer`.
    // Without that, a compound name that merely contains a subject word outscored
    // the skill that word belongs to - `swarm-review` beat `reviewer` on every
    // message that said "review", and injected the fan-out skill for it.
    let parts: Vec<&str> = skill.name.split(|c| c == '-' || c == '_').collect();
    let name_stem = stem(&skill.name);
    let name_counted = counted_stems.contains(signal_key(&name_stem));
    // The one-word-name family rule plays by the same rule as the df bonus: it
    // only means something in a corpus wide enough to have contrast. In a
    // handful of generic one-word entries, "write" ~ "writer" is an accident of
    // morphology, not a naming signal, and must not clear the gate on its own.
    let single_word_named = parts.len() == 1
        && !name_counted
        && corpus_size >= 4
        && features
            .stems
            .iter()
            .any(|s| same_word_family(&stem(&skill.name), s));
    // A part that already scored as a trigger (or phrase) signal earns no
    // second signal: web-research's `research` counted as a trigger hit, so it
    // cannot also fire the `research` name part.
    let part_scored = |p: &str| {
        let key = stem(p);
        !counted_stems.contains(signal_key(&key)) && keyword_matches(p, &features.stems)
    };
    let whole_name = !name_counted
        && (keyword_matches(&skill.name, &features.stems)
            || single_word_named
            || (parts.len() > 1
                && parts.iter().all(|p| part_scored(p))));
    let part_hit = parts.iter().any(|p| part_scored(p)) || single_word_named;
    if whole_name || part_hit {
        // The name signal spends its stems too.
        for p in &parts {
            let key = stem(p);
            counted_stems.insert(signal_key(&key).to_string());
        }
        if parts.len() == 1 {
            counted_stems.insert(signal_key(&name_stem).to_string());
        }
        matched.push(skill.name.clone());
    }

    let mut seen_hints: std::collections::HashSet<String> = std::collections::HashSet::new();
    for keyword in &skill.hints {
        let stemmed = stem(keyword);
        let signal = signal_key(&stemmed).to_string();
        if STOPWORDS.contains(&keyword.to_ascii_lowercase().as_str())
            || STOPWORDS.contains(&stemmed.as_str())
            || counted_stems.contains(&signal)
            || !seen_hints.insert(signal)
        {
            continue;
        }
        if keyword_matches(keyword, &features.stems) {
            hint_hits += 1;
        }
    }

    let mut tool_hints: Vec<String> = Vec::new();
    if !features.tool_mentions.is_empty() {
        let haystack = skill.content.to_ascii_lowercase();
        for mention in &features.tool_mentions {
            let name = mention.to_ascii_lowercase();
            let referenced = name.len() >= MIN_KEYWORD_LEN
                && (contains_word(&haystack, &name)
                    || skill.triggers.iter().any(|t| *t == name));
            if referenced {
                tool_hints.push(mention.clone());
            }
        }
    }

    let name_score = if whole_name {
        NAME_HIT_WEIGHT
    } else if part_hit {
        NAME_PART_WEIGHT
    } else {
        0.0
    };
    let score = TRIGGER_HIT_WEIGHT * trigger_hits.min(MAX_TRIGGER_HITS) as f32
        + unique_trigger_bonus
        + name_score
        + HINT_HIT_WEIGHT * hint_hits.min(MAX_HINT_HITS) as f32
        + TOOL_HINT_WEIGHT * tool_hints.len().min(MAX_TOOL_HINTS) as f32;
    if score <= 0.0 || matched.is_empty() {
        return None;
    }

    Some(SkillMatch {
        name: skill.name.clone(),
        path: skill.path.clone(),
        description: skill.description.clone(),
        content: skill.content.clone(),
        confidence: score / (score + SCORE_DENOMINATOR),
        score,
        matched_terms: dedupe(matched),
        tool_hints,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic skill with no hints, so a test controls every signal.
    fn skill(name: &str, triggers: &[&str]) -> RoutableSkill {
        let mut all = name_parts(name);
        all.extend(triggers.iter().map(|s| s.to_string()));
        RoutableSkill {
            name: name.to_string(),
            description: format!("A {name} skill for testing."),
            content: "Body text with tools like bash and read_file mentioned.".to_string(),
            path: format!("builtin://{name}"),
            triggers: dedupe(all),
            hints: Vec::new(),
        }
    }

    fn research_and_code() -> Vec<RoutableSkill> {
        vec![
            skill(
                "web-research",
                &["research", "cite", "source", "web", "search"],
            ),
            skill(
                "implement-code",
                &["implement", "refactor", "fix", "bug", "build", "test"],
            ),
        ]
    }

    #[test]
    fn clear_match_routes_to_the_expected_skill() {
        let matches = route_skills(
            "Research the latest Rust async patterns and cite your sources",
            &research_and_code(),
            RouterSettings::default(),
        );
        assert_eq!(matches.len(), 1, "a clear message must inject exactly one skill");
        assert_eq!(matches[0].name, "web-research");
        assert!(matches[0].confidence >= DEFAULT_MIN_CONFIDENCE);
        assert!(matches[0].matched_terms.iter().any(|t| t == "research"));
        assert!(matches[0].matched_terms.iter().any(|t| t == "cite"));
    }

    #[test]
    fn low_signal_messages_route_to_nothing() {
        let skills = research_and_code();
        for msg in ["ok", "thanks", "hi", "yes", "please", "", "lol", "hey there", "sounds good"] {
            assert!(
                route_skills(msg, &skills, RouterSettings::default()).is_empty(),
                "'{msg}' must not route"
            );
        }
    }

    #[test]
    fn tool_mention_is_a_hint_not_a_requirement() {
        let skills = vec![
            skill(
                "implement-code",
                &["implement", "refactor", "fix", "bug", "build", "test"],
            ),
            skill("browser-ui-audit", &["browser", "browsing", "screenshot", "page"]),
        ];
        // Without any @mention the code skill still routes on its own keywords.
        let no_hint = route_skills(
            "Fix the failing build and refactor the parser",
            &skills,
            RouterSettings::default(),
        );
        assert_eq!(no_hint.len(), 1);
        assert_eq!(no_hint[0].name, "implement-code");
        assert!(no_hint[0].tool_hints.is_empty());

        // An @bash mention still routes, and the hint is recorded.
        let with_hint = route_skills(
            "Fix the failing build and refactor the parser, run @bash to check",
            &skills,
            RouterSettings::default(),
        );
        assert_eq!(with_hint.len(), 1);
        assert_eq!(with_hint[0].name, "implement-code");
        assert_eq!(with_hint[0].tool_hints, vec!["bash".to_string()]);

        // But a bare mention with no other signal must not force a match.
        assert!(route_skills("ping @bash", &skills, RouterSettings::default()).is_empty());
    }

    #[test]
    fn multi_intent_picks_top_two_up_to_the_cap() {
        // Two skills whose names never appear in the message, with disjoint and
        // equally strong triggers: a genuine multi-intent message.
        let skills = vec![
            skill("one", &["alpha", "beta"]),
            skill("two", &["gamma", "delta"]),
            skill("three", &["zebra"]),
        ];
        let matches = route_skills(
            "alpha beta gamma delta",
            &skills,
            RouterSettings::default(),
        );
        let names: Vec<&str> = matches.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names.len(), 2, "near-tie must be treated as multi-intent");
        assert!(names.contains(&"one"));
        assert!(names.contains(&"two"));

        // With the cap lowered to 1 only the leader survives.
        let capped = route_skills(
            "alpha beta gamma delta",
            &skills,
            RouterSettings { max_skills: 1, ..RouterSettings::default() },
        );
        assert_eq!(capped.len(), 1);
    }

    #[test]
    fn dominant_intent_injects_only_the_leader() {
        let skills = vec![
            skill(
                "web-research",
                &["research", "cite", "source", "web", "search", "paper"],
            ),
            skill("implement-code", &["implement", "refactor", "fix", "bug", "build", "test"]),
        ];
        // Research keywords dominate; the incidental word overlap is not a second intent.
        let matches = route_skills(
            "Research, cite and summarise the latest papers on async runtimes",
            &skills,
            RouterSettings::default(),
        );
        assert_eq!(matches.len(), 1, "incidental overlap must not add a skill");
        assert_eq!(matches[0].name, "web-research");
    }

    #[test]
    fn threshold_blocks_weak_matches() {
        let skills = vec![skill("web-research", &["research", "cite", "source"])];
        let msg = "cite the source of that research paper";
        assert_eq!(route_skills(msg, &skills, RouterSettings::default()).len(), 1);
        let strict = route_skills(
            msg,
            &skills,
            RouterSettings { min_confidence: 0.95, ..RouterSettings::default() },
        );
        assert!(strict.is_empty(), "a high threshold must block injection");
        // A zero cap (router disabled) also injects nothing.
        assert!(route_skills(
            msg,
            &skills,
            RouterSettings { max_skills: 0, ..RouterSettings::default() }
        )
        .is_empty());
    }

    #[test]
    fn margin_separates_single_intent_from_multi_intent() {
        // Skill names are chosen so no name-part bonus applies.
        let skills = vec![
            skill("one", &["alpha", "beta", "delta"]),
            skill("two", &["beta", "gamma", "delta"]),
        ];
        // Clear leader: three strong hits vs two, so the margin rule keeps it single.
        let single = route_skills("alpha beta delta", &skills, RouterSettings::default());
        assert_eq!(single.len(), 1, "a clear leader must not pull in the runner-up");
        assert_eq!(single[0].name, "one");
        // Exact tie on two strong hits each: multi intent.
        let tie = route_skills("beta delta", &skills, RouterSettings::default());
        assert_eq!(tie.len(), 2);
    }

    #[test]
    fn settings_are_clamped_and_finite() {
        let bad = RouterSettings {
            min_confidence: f32::NAN,
            max_skills: 99,
            min_margin: -1.0,
        };
        let fixed = bad.clamped();
        assert_eq!(fixed.min_confidence, DEFAULT_MIN_CONFIDENCE);
        assert_eq!(fixed.max_skills, MAX_INJECTABLE_SKILLS);
        assert_eq!(fixed.min_margin, 0.0);

        // Infinities fall back to the defaults rather than to the range bound:
        // a hand-edited config must not silently disable injection (the config
        // doc's promise), and `+inf` clamped to 1.0 would do exactly that.
        let inf = RouterSettings {
            min_confidence: f32::INFINITY,
            max_skills: 0,
            min_margin: f32::NEG_INFINITY,
        };
        let fixed = inf.clamped();
        assert_eq!(fixed.min_confidence, DEFAULT_MIN_CONFIDENCE);
        assert_eq!(fixed.min_margin, DEFAULT_MIN_MARGIN);
        assert_eq!(fixed.max_skills, 0, "zero is the off switch, not a value to clamp up");
    }

    #[test]
    fn stemming_matches_word_variants() {
        let features = analyze_message("researching refactoring tests browsers");
        assert!(features.stems.contains(&"research".to_string()));
        assert!(features.stems.contains(&"refactor".to_string()));
        assert!(keyword_matches("research", &features.stems));
        assert!(keyword_matches("refactor", &features.stems));
        assert!(keyword_matches("browser", &features.stems));
        assert!(!keyword_matches("zebra", &features.stems));
        assert!(analyze_message("hi ok").stems.is_empty());
    }

    #[test]
    fn real_builtin_skills_route_end_to_end() {
        let skills: Vec<RoutableSkill> = crate::builtin_skills::BUILTIN_SKILLS
            .iter()
            .map(RoutableSkill::from_builtin)
            .collect();
        let hit = route_skills(
            "Refactor the router and run the tests to verify it",
            &skills,
            RouterSettings::default(),
        );
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].name, "code");
        assert!(hit[0].confidence >= DEFAULT_MIN_CONFIDENCE);

        let ui = route_skills(
            "Audit the browser page for console errors and fix the layout bug",
            &skills,
            RouterSettings::default(),
        );
        assert_eq!(ui.len(), 1, "a dominant UI-intent message must stay single");
        assert_eq!(ui[0].name, "browser-ui-audit");

        // A genuine two-intent message routes to both, in rank order. The
        // one-signal-per-stem rule removed web-research's name-part echo of the
        // `research` trigger, so the two tie and rank alphabetically; the
        // assertion keeps the pair, not a particular order.
        let both = route_skills(
            "Research and cite the latest sources, then implement and test the fix",
            &skills,
            RouterSettings::default(),
        );
        let mut names: Vec<&str> = both.iter().map(|m| m.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, vec!["code", "web-research"]);

        assert!(route_skills("ok", &skills, RouterSettings::default()).is_empty());
    }

    #[test]
    fn new_builtin_skills_route_on_their_own_subject() {
        // The four skills added for the tuning / permissions / resource lenses must
        // each be reachable from a message that names their subject, and must NOT
        // be reachable from a message that names a different lens - otherwise they
        // only ever appear as noise on someone else's turn.
        let skills: Vec<RoutableSkill> = crate::builtin_skills::BUILTIN_SKILLS
            .iter()
            .map(RoutableSkill::from_builtin)
            .collect();
        let route = |msg: &str| -> Vec<String> {
            route_skills(msg, &skills, RouterSettings::default())
                .into_iter()
                .map(|m| m.name)
                .collect()
        };

        assert!(route("this sql query does a table scan, add an index")
            .contains(&"sql-tuning".to_string()));
        assert!(route("run a benchmark and measure the latency of this loop")
            .contains(&"benchmark-loop".to_string()));
        assert!(route("audit the permission model - which role can escalate")
            .contains(&"permissions-audit".to_string()));
        assert!(route("the web ui leaks memory, profile the request count")
            .contains(&"web-ui-perf".to_string()));

        // Off-subject messages must not pull them in.
        let off = route("Refactor the router and run the tests to verify it");
        for noise in ["sql-tuning", "permissions-audit", "web-ui-perf"] {
            assert!(!off.contains(&noise.to_string()), "{noise} fired on an off-subject message");
        }
    }

    #[test]
    fn definitions_and_builtins_both_route() {
        let builtin = RoutableSkill::from_builtin(&crate::builtin_skills::BUILTIN_SKILLS[0]);
        assert!(!builtin.triggers.is_empty());
        assert!(!builtin.hints.is_empty());
        assert!(builtin.path.starts_with("builtin://"));

        let def = SkillDefinition {
            name: "release-notes".to_string(),
            description: "Draft release notes from the changelog and tags".to_string(),
            content: "release notes changelog tags version".to_string(),
            path: ".harness/skills/release-notes.md".to_string(),
            enabled: true,
            privileged: false,
            triggers: Vec::new(),
        };
        let workspace = RoutableSkill::from_definition(&def);
        assert!(workspace.triggers.iter().any(|t| t == "release"));
        let matches = route_skills(
            "Draft the release notes for the new version",
            std::slice::from_ref(&workspace),
            RouterSettings::default(),
        );
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].name, "release-notes");
    }

    // ------------------------------------------------------------------------
    // sr_<n>_* - one test per routing defect fixed in this file. Each one fails
    // against the code it documents and passes after the fix.
    // ------------------------------------------------------------------------

    /// Every shipped skill, routed the way the harness routes it.
    fn builtin_router() -> Vec<RoutableSkill> {
        crate::builtin_skills::BUILTIN_SKILLS
            .iter()
            .map(RoutableSkill::from_builtin)
            .collect()
    }

    fn route_names(msg: &str, skills: &[RoutableSkill]) -> Vec<String> {
        route_skills(msg, skills, RouterSettings::default())
            .into_iter()
            .map(|m| m.name)
            .collect()
    }

    #[test]
    fn sr_1_a_phrase_fragment_is_only_a_hint_not_a_trigger() {
        let skills = builtin_router();
        // `isolate the change` used to expand into the bare word `change`, which
        // prefix-matched `changelog`: a changelog question routed to the
        // benchmarking skill.
        assert!(
            !route_names("explain the notes in the changelog", &skills)
                .contains(&"benchmark-loop".to_string()),
            "a changelog question must not reach the benchmark-loop skill"
        );
        // The phrase still fires when the message carries its words.
        assert!(route_names("isolate the change and measure again", &skills)
            .contains(&"benchmark-loop".to_string()));
    }

    #[test]
    fn sr_2_a_phrase_word_is_not_a_standalone_trigger() {
        let skills = builtin_router();
        // `link to` supplied the bare word `link`, so "link the two modules"
        // routed to the visual-delivery skill - which delivers images and GitHub
        // links, not code.
        assert!(!route_names("link the two modules in the import chain", &skills)
            .contains(&"visual-delivery".to_string()));
        // `where is` supplied `where`; a question about a coffee cup is not a
        // request to hand anything over.
        assert!(!route_names("where is my coffee", &skills)
            .contains(&"visual-delivery".to_string()));
    }

    #[test]
    fn sr_3_a_phrase_counts_once_not_once_per_word() {
        let skills = builtin_router();
        // `rows returned` expanded to `rows` + `returned`, and "returns the rows"
        // stems to both of them, so one phrase scored two trigger hits and a
        // database-tuning skill displaced the code skill it should have deferred
        // to - the same shape as the round-18 `rows read` regression.
        // The phrase must remain one signal: sql-tuning scores it once (1.2),
        // below the gate on its own. (`modify-harness` does clear the gate on
        // `config` since the df==1 specificity bonus - that is the specificity
        // rule working as specified, so the assertion targets sql-tuning.)
        let routed = route_names("write a helper that reads the config and returns the rows", &skills);
        assert!(
            !routed.iter().any(|n| n == "sql-tuning"),
            "one phrase is one signal, never two: {routed:?}"
        );
    }

    #[test]
    fn sr_4_review_names_the_reviewer_skill() {
        let skills = builtin_router();
        // `swarm-review` owns the *part* `review`, so a message that only says
        // "review" scored the fan-out skill above the reviewer skill and injected
        // `/swarm-review` for a plain review request. A one-word name is named by
        // the word the user typed for it, so `review` names `reviewer`.
        assert_eq!(route_names("please review", &skills), vec!["reviewer".to_string()]);
        assert_eq!(
            route_names("review the changes", &skills),
            vec!["reviewer".to_string()]
        );
        // A message that really does want the fan-out still gets it.
        assert!(route_names("get a second opinion from parallel reviewers on this risky change", &skills)
            .contains(&"swarm-review".to_string()));
    }

    #[test]
    fn sr_5_a_compound_name_is_never_named_by_one_part() {
        let skills = builtin_router();
        // The family rule must stay narrow: `browser-ui-audit` is not named by
        // "browse", so a repo-walk request earns no name bonus at all. The
        // `browsing` trigger still fires - that is a prefix hit, not a name hit.
        let msg = "browse the repo for the handler";
        let features = analyze_message(msg);
        let browser = skills
            .iter()
            .find(|s| s.name == "browser-ui-audit")
            .expect("skill present");
        let matched = score_skill(&features, browser, &std::collections::HashMap::new(), 0)
            .expect("the browsing trigger still fires on its own");
        assert_eq!(
            matched.score, TRIGGER_HIT_WEIGHT,
            "one part of a compound name must not earn the name bonus: {:?}",
            matched.matched_terms
        );
    }

    #[test]
    fn sr_6_plural_stem_keeps_the_silent_e() {
        for (word, want) in [
            ("notes", "note"),
            ("cases", "case"),
            ("files", "file"),
            ("sources", "source"),
            ("issues", "issue"),
            ("services", "service"),
            ("houses", "house"),
        ] {
            assert_eq!(stem(word), want, "{word} must stem to {want}");
        }
        // A doubled sibilant really does lose the `e`.
        for (word, want) in [
            ("matches", "match"),
            ("classes", "class"),
            ("boxes", "box"),
            ("watches", "watch"),
        ] {
            assert_eq!(stem(word), want, "{word} must stem to {want}");
        }
        // The word a plural adjective hides is gone: "notes" used to stem to
        // "not", which the stopword list deleted outright.
        let features = analyze_message("draft the release notes for the new version");
        assert!(
            features.stems.contains(&"note".to_string()),
            "{:?}",
            features.stems
        );
    }

    #[test]
    fn sr_7_past_tense_stem_keeps_the_silent_e() {
        for (word, want) in [
            ("isolated", "isolate"),
            ("created", "create"),
            ("updated", "update"),
            ("optimized", "optimize"),
            ("executed", "execute"),
            ("migrated", "migrate"),
        ] {
            assert_eq!(stem(word), want, "{word} must stem to {want}");
        }
        // Families with no silent `e` are untouched.
        for (word, want) in [("rendered", "render"), ("adjusted", "adjust")] {
            assert_eq!(stem(word), want, "{word} must stem to {want}");
        }
        // Recall win: the `isolate the change` phrase now matches "isolated".
        let skills = builtin_router();
        assert!(route_names("we isolated the change and measured again", &skills)
            .contains(&"benchmark-loop".to_string()));
    }

    #[test]
    fn sr_8_a_suffix_is_removed_once_not_repeatedly() {
        // `trim_end_matches` used to eat the suffix twice: `needed` -> `ne`,
        // `exceeded` -> `exce`, `succeeded` -> `succe`.
        assert_eq!(stem("needed"), "need");
        assert_eq!(stem("exceeded"), "exceed");
        assert_eq!(stem("succeeded"), "succeed");
    }

    #[test]
    fn sr_9_the_word_notes_survives_the_stopword_filter() {
        let def = SkillDefinition {
            name: "release-notes".to_string(),
            description: "Draft release notes from the changelog and tags".to_string(),
            content: "release notes changelog tags version".to_string(),
            path: ".harness/skills/release-notes.md".to_string(),
            enabled: true,
            privileged: false,
            triggers: Vec::new(),
        };
        let workspace = RoutableSkill::from_definition(&def);
        let matches = route_skills(
            "Draft the release notes for the new version",
            std::slice::from_ref(&workspace),
            RouterSettings::default(),
        );
        assert_eq!(matches.len(), 1);
        assert!(
            matches[0].matched_terms.iter().any(|t| t == "notes"),
            "the name part `notes` must be reported as evidence: {:?}",
            matches[0].matched_terms
        );
    }

    #[test]
    fn sr_10_phrase_matches_are_reported_like_any_other_term() {
        let skills = builtin_router();
        let by_name = |msg: &str, name: &str| -> SkillMatch {
            route_skills(msg, &skills, RouterSettings::default())
                .into_iter()
                .find(|m| m.name == name)
                .unwrap_or_else(|| panic!("{name} must route for {msg:?}"))
        };
        // A full phrase match reports the phrase, not the bare words.
        let swarm = by_name(
            "get a second opinion from parallel reviewers on this change",
            "swarm-review",
        );
        assert!(
            swarm.matched_terms.iter().any(|t| t == "second opinion" || t == "parallel review"),
            "{:?}",
            swarm.matched_terms
        );
        // A fragment reports the phrase too, at hint weight: nothing is hidden.
        // (`show me` was this skill's example until it was rewritten to `show
        // image`, which has two attestable words and so always grades Full - the
        // hint-only half of this test now borrows `github permalink`.)
        let delivery = by_name("send the github chart for last week's latency", "visual-delivery");
        assert!(
            delivery.matched_terms.iter().any(|t| t == "github permalink"),
            "{:?}",
            delivery.matched_terms
        );
        assert!(
            delivery.score < swarm.score,
            "a phrase fragment must score below a full phrase match"
        );
    }

    #[test]
    fn sr_11_a_unique_corpus_trigger_routes_without_a_whitelist() {
        // `kubernetes`, `graphql` and `wasm` were absent from the old hard-coded
        // technical-term whitelist, so a message naming only one of them never
        // cleared the gate, while `sqlite` (which was whitelisted) did. The bonus
        // now comes from the corpus itself: a trigger exactly one skill in the
        // corpus claims is that skill's subject.
        // `graphql` in `graphql-api` is a name part too; naming the subject is
        // the strongest case of all, not a self-reference to discount.
        let skills = vec![
            skill("k8s-deploys", &["kubernetes", "helm"]),
            skill("graphql-api", &["graphql", "schema"]),
            skill("wasm-build", &["wasm", "wasmtime"]),
            skill("notes", &["summary", "notes"]),
            skill("tickets", &["jira", "ticket"]),
        ];
        for (msg, want) in [
            ("kubernetes", "k8s-deploys"),
            ("graphql", "graphql-api"),
            ("wasm", "wasm-build"),
        ] {
            assert_eq!(
                route_names(msg, &skills),
                vec![want.to_string()],
                "a message naming only {msg:?} must route to the one skill that claims it"
            );
        }
    }

    #[test]
    fn sr_12_a_unique_verb_in_a_tiny_corpus_stays_below_the_gate() {
        // The whitelist existed so that a generalist verb which happens to be
        // unique *somewhere* cannot ride a tiny corpus to the gate on its own.
        // Uniqueness only means something once the corpus is wide enough.
        // `writer` is one stem away from `write`: before the corpus-size gate
        // on the one-word-name family rule, that accident of morphology alone
        // cleared the gate even with no df bonus to spend.
        let tiny = vec![
            skill("writer", &["write"]),
            skill("reader", &["read"]),
            skill("speaker", &["speak"]),
        ];
        assert!(
            route_skills("write a file please", &tiny, RouterSettings::default()).is_empty(),
            "a unique verb in a 3-skill corpus is not a routing signal"
        );
        // And an ordinary verb routes nothing in the real built-in corpus.
        assert!(route_names("write a file", &builtin_router()).is_empty());
    }

    #[test]
    fn sr_17_a_lone_generic_word_does_not_route_but_two_signals_do() {
        // The corpus-uniqueness change gave the df==1 bonus to any trigger claimed
        // by exactly one skill. `check` is claimed only by `reviewer`, so a bare
        // "check" scored 1.2 + 0.28 = 1.48 -> confidence 0.36 and cleared the 0.35
        // gate on ONE ordinary verb: the `/etc/hosts check` integration test saw a
        // phantom `reviewer` SystemCommand. A generic word is not a specialist
        // signal - `diff` is - so the bonus is withheld for it. The distinctive
        // word plus the same ordinary one is two signals, and that still routes.
        let skills = vec![
            skill("reviewer", &["review", "check", "diff", "feedback", "critique"]),
            skill("implement-code", &["implement", "refactor", "compile", "fix", "build", "run"]),
            skill("docs-writer", &["write", "draft", "prose", "readme"]),
            skill("file-audit", &["read", "inspect", "audit", "file"]),
            skill("sql-tuning", &["query", "index", "rows", "sql", "plan"]),
        ];
        // Each of these is claimed by exactly one skill in a five-skill corpus -
        // wide enough for uniqueness to mean something, which is exactly why the
        // bonus alone must not carry them over the gate.
        for word in ["check", "write", "read", "run", "build", "fix"] {
            assert!(
                route_skills(word, &skills, RouterSettings::default()).is_empty(),
                "the single generic word '{word}' must not route on its own"
            );
        }
        // ...and the same word with a distinctive one does.
        assert_eq!(
            route_names("check this diff", &skills),
            vec!["reviewer".to_string()],
            "check + diff is two signals: the ordinary verb contributes one, the distinctive word the other"
        );
        // The shipped corpus behaves the same way: a bare ordinary verb is a
        // message, not a skill request.
        let shipped = builtin_router();
        for word in ["check", "write", "read", "fix", "build"] {
            assert!(
                route_skills(word, &shipped, RouterSettings::default()).is_empty(),
                "'{word}' alone must not inject any built-in skill"
            );
        }
        assert_eq!(
            route_names("check this diff", &shipped),
            vec!["reviewer".to_string()],
            "the same ordinary word plus a distinctive one still routes"
        );
    }

    #[test]
    fn sr_18_a_phrase_word_is_stemmed_once() {
        // phrase_words already returns stems, and keyword_matches stemmed them
        // again. The stemmer is not idempotent, so a phrase containing such a
        // word could never reach Full against the message it was written for.
        // `browsing` stems to `brows`, which a second stem pass shortens to
        // `brow`; the message keeps `brows`.
        let browsing = analyze_message("browsing history for the week");
        assert_eq!(
            phrase_match("browsing history", &browsing.stems),
            PhraseMatch::Full,
            "{:?}",
            browsing.stems
        );
        // `housing` stems to `hous`, which a second pass shortens to `hou`.
        let housing = analyze_message("the housing market report");
        assert_eq!(
            phrase_match("housing market", &housing.stems),
            PhraseMatch::Full,
            "{:?}",
            housing.stems
        );
    }

    #[test]
    fn sr_19_tool_mentions_do_not_consume_prose_stems() {
        // Tool mentions and prose stems shared one `seen` set, so `bash` could
        // be recorded as a mention OR as a stem, never both: whichever came
        // first suppressed the other.
        let mention_first = analyze_message("@bash then bash");
        assert_eq!(mention_first.tool_mentions, vec!["bash".to_string()]);
        assert!(
            mention_first.stems.contains(&"bash".to_string()),
            "{:?}",
            mention_first.stems
        );

        let prose_first = analyze_message("bash then @bash");
        assert_eq!(prose_first.tool_mentions, vec!["bash".to_string()]);
        assert!(
            prose_first.stems.contains(&"bash".to_string()),
            "{:?}",
            prose_first.stems
        );
    }

    #[test]
    fn sr_20_a_tool_hint_matches_a_word_not_a_substring() {
        let threaded = RoutableSkill {
            name: "pool-tools".to_string(),
            description: "Pool tooling".to_string(),
            content: "Handle the thread pool carefully; call read_file if needed.".to_string(),
            path: "builtin://pool-tools".to_string(),
            triggers: vec!["pool".to_string()],
            hints: Vec::new(),
        };
        let features = analyze_message("@read the pool");
        let matched = score_skill(&features, &threaded, &std::collections::HashMap::new(), 1)
            .expect("pool is a trigger");
        assert!(
            matched.tool_hints.is_empty(),
            "`read` is only a fragment of `thread`/`read_file`: {:?}",
            matched.tool_hints
        );
        assert_eq!(matched.score, TRIGGER_HIT_WEIGHT);

        let bashy = RoutableSkill {
            content: "Run bash for this.".to_string(),
            ..threaded
        };
        let features = analyze_message("@bash the pool");
        let matched = score_skill(&features, &bashy, &std::collections::HashMap::new(), 1)
            .expect("pool is a trigger");
        assert_eq!(matched.tool_hints, vec!["bash".to_string()]);
    }

    #[test]
    fn sr_21_one_signal_per_word_family_inside_a_skill() {
        // `optimize` and `optimizing` are one word to the matcher (stem_eq),
        // but seen_triggers compared exact stems, so one message word scored
        // two trigger hits.
        let skills = vec![skill("toolbox", &["optimize", "optimizing"])];
        // Inspect the candidate, not the selection: one hit is below the gate.
        let (_, candidates) =
            route_skills_detailed("optimizing the loop", &skills, RouterSettings::default());
        let toolbox = candidates
            .iter()
            .find(|m| m.name == "toolbox")
            .expect("the optimize trigger matches");
        assert_eq!(
            toolbox.score, TRIGGER_HIT_WEIGHT,
            "one word must be one hit: {:?}",
            toolbox.matched_terms
        );
        assert_eq!(toolbox.matched_terms.len(), 1);
    }

    #[test]
    fn sr_22_corpus_uniqueness_counts_a_word_family() {
        // Two skills claiming two inflections of one word are not two unique
        // claimants: df must see the same equivalence the matcher does, or
        // both collect the specificity bonus for the same word.
        let skills = vec![
            skill("alpha", &["optimize"]),
            skill("beta", &["optimizing"]),
            skill("gamma", &["zebra"]),
            skill("delta", &["yak"]),
        ];
        assert!(
            route_skills("optimizing the loop", &skills, RouterSettings::default()).is_empty(),
            "one shared word family must not clear the gate twice"
        );
    }

    #[test]
    fn sr_23_a_plural_reaches_its_singulars_stem() {
        // The `-s` rule ran after `-ing`/`-ed`, so `strings` stopped at
        // `string` while `string` itself became `str`: one word, two stems.
        for (plural, singular) in [
            ("strings", "string"),
            ("springs", "spring"),
            ("settings", "setting"),
            ("speeds", "speed"),
            ("buildings", "building"),
        ] {
            assert_eq!(stem(plural), stem(singular), "{plural} vs {singular}");
        }
        // A base with no vowel is not an English stem: `string` is not
        // `str` + `ing`, and splitting it would lose `stringing`.
        assert_eq!(stem("string"), "string");
        assert!(keyword_matches("string", &analyze_message("stringing along").stems));
    }

    #[test]
    fn sr_24_inline_fences_keep_the_prose_around_them() {
        // Fences were stripped line by line, so a line that started with ```
        // swallowed everything after it - including the rest of the sentence.
        let inline = analyze_message("research ```x``` implement");
        assert!(inline.stems.contains(&"research".to_string()), "{:?}", inline.stems);
        assert!(inline.stems.contains(&"implement".to_string()), "{:?}", inline.stems);

        let block = analyze_message("```\nfn main() {}\n```\nresearch this");
        assert!(block.stems.contains(&"research".to_string()), "{:?}", block.stems);
        assert!(
            !block.stems.contains(&"main".to_string()),
            "fenced code leaked: {:?}",
            block.stems
        );

        // An unclosed fence still swallows what follows it.
        let unclosed = analyze_message("research ``` x implement");
        assert!(unclosed.stems.contains(&"research".to_string()), "{:?}", unclosed.stems);
        assert!(
            !unclosed.stems.contains(&"implement".to_string()),
            "{:?}",
            unclosed.stems
        );
    }

    #[test]
    fn sr_25_routing_is_deterministic() {
        let skills = builtin_router();
        let msg = "research the latest rust async patterns and cite sources";
        let first = route_skills(msg, &skills, RouterSettings::default());
        for _ in 0..3 {
            assert_eq!(
                route_skills(msg, &skills, RouterSettings::default()),
                first,
                "same input must give the same ranking and scores"
            );
        }
    }

    #[test]
    fn sr_13_one_signal_per_stem_web_page_does_not_route_web_research() {
        // `web` scored as web-research's trigger AND again as the `web` half of
        // its own name, lifting the skill over the gate on a message with no
        // research intent at all. A stem scores once per skill.
        let routed = route_names("build a web page", &builtin_router());
        assert!(
            !routed.contains(&"web-research".to_string()),
            "web-research must not ride `web` alone to the gate: {routed:?}"
        );
    }

    #[test]
    fn sr_14_ing_forms_meet_their_silent_e_base_verbs() {
        // `optimizing` stemmed to `optimiz`, which no trigger can match, so the
        // `-ize` verbs could never fire on the most natural phrasing. Matching
        // now tolerates a silent trailing `e` in either direction.
        for (ing, base) in [
            ("optimizing", "optimize"),
            ("profiling", "profile"),
            ("tracing", "trace"),
            ("compiling", "compile"),
        ] {
            let features = analyze_message(&format!("{ing} the hot path"));
            assert!(
                keyword_matches(base, &features.stems),
                "keyword {base:?} must match the {ing} stems {:?}",
                features.stems
            );
            let back = analyze_message(&format!("{base} the hot path"));
            assert!(
                keyword_matches(ing, &back.stems),
                "keyword {ing:?} must match the {base} stems {:?}",
                back.stems
            );
        }
        // End to end: the `optimize` trigger fires from the `-ing` form.
        assert!(
            route_names("we are optimizing the request loop", &builtin_router())
                .contains(&"benchmark-loop".to_string())
        );
    }

    #[test]
    fn sr_15_possessives_stem_to_the_base_noun() {
        // `page's` stemmed to `page'`, which no trigger can match, so the
        // possessive form silently vanished from routing.
        assert_eq!(stem("page's"), "page");
        assert_eq!(stem("pages'"), "page");
        let features = analyze_message("the page's form and the pages' forms");
        assert!(features.stems.contains(&"page".to_string()), "{:?}", features.stems);
        assert!(!features.stems.iter().any(|s| s.contains('\'')), "{:?}", features.stems);
        assert!(keyword_matches("page", &features.stems));
    }

    #[test]
    fn sr_16_stopwords_are_checked_before_stemming() {
        // `this` stemmed to `thi` and `does` to `doe`, so neither was caught by
        // the stopword list and ordinary function words leaked into matching.
        let features = analyze_message("this does these those");
        assert_eq!(features.stems, Vec::<String>::new(), "{:?}", features.stems);
        // The same hole existed on the phrase side of the stemmer.
        let routed = route_names("this does these those", &builtin_router());
        assert!(routed.is_empty(), "{routed:?}");
    }

    #[test]
    fn custom_frontmatter_triggers_and_compound_tokens_route() {
        let feat = analyze_message("Fix SSRF/CRLF in verifyJwt.py");
        assert!(feat.stems.iter().any(|s| s == "ssrf"), "stems={:?}", feat.stems);
        assert!(feat.stems.iter().any(|s| s == "crlf"), "stems={:?}", feat.stems);
        assert!(feat.stems.iter().any(|s| s == "jwt"), "stems={:?}", feat.stems);

        let def = SkillDefinition {
            name: "deploy-helper".to_string(),
            description: "Automates helm rollouts".to_string(),
            content: "Run bash to check helm rollout.".to_string(),
            path: ".harness/skills/deploy-helper.md".to_string(),
            enabled: true,
            privileged: false,
            triggers: vec!["kubernetes".to_string(), "helm".to_string(), "rollout".to_string()],
        };
        let routable = RoutableSkill::from_definition(&def);
        let matches = route_skills(
            "Check kubernetes/helm rollout status",
            &[routable],
            RouterSettings::default(),
        );
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].name, "deploy-helper");
    }

    // ------------------------------------------------------------------------
    // s3_* - the 2026-12-12 copy review of `builtin_skills.rs`: trigger wording
    // that read as coverage while routing nothing, or routed the wrong skill.
    // ------------------------------------------------------------------------

    /// A trigger that can never attest still reads as coverage.
    ///
    /// Two ways to write one. A keyword shorter than [`MIN_KEYWORD_LEN`] is
    /// refused outright by [`keyword_matches`] - `ui`, `ux`, `pr`, `fx` - and a
    /// stem that IS a stopword is dropped when the message is analysed, so a
    /// trigger built only of stopwords can never match: `news` stems to the
    /// stopword `new`, and `how does` and `who may` are stopword pairs.
    /// [`phrase_words`] applies both filters, so an empty result is a trigger
    /// entry that attests nothing at all - copy that inflates the list.
    #[test]
    fn no_builtin_trigger_is_dead_copy() {
        for s in crate::builtin_skills::BUILTIN_SKILLS {
            for trig in s.triggers.iter() {
                let words = phrase_words(trig);
                assert!(
                    !words.is_empty(),
                    "{}: trigger {:?} has no attestable word - it can never route",
                    s.name,
                    trig
                );
            }
        }
    }

    /// The two hint-only phrases the review flagged are now real triggers.
    ///
    /// `look up` and `show me` each kept ONE attestable word ("up" and "me" are
    /// both under [`MIN_KEYWORD_LEN`]), and [`phrase_match`] grades a
    /// one-attestable-word phrase Partial forever: a hint, never a trigger hit.
    /// The router's own doc comment uses `show me` as the canonical example. Both
    /// entries are rewritten so the router can actually grade them - `lookup` as
    /// a single full-strength word, `show image` with two attestable words.
    #[test]
    fn s3_1_hint_only_trigger_phrases_now_attest() {
        let builtin_triggers = |n: &str| -> Vec<String> {
            let s = crate::builtin_skills::BUILTIN_SKILLS
                .iter()
                .find(|s| s.name == n)
                .expect("skill present");
            s.triggers.iter().map(|t| (*t).to_string()).collect()
        };
        let research = builtin_triggers("web-research");
        assert!(
            research.iter().any(|t| t == "lookup"),
            "`look up` graded Partial forever; `lookup` matches exactly: {research:?}"
        );
        assert!(!research.iter().any(|t| t == "look up"), "{research:?}");
        assert!(!research.iter().any(|t| t == "news"), "`news` stems to the stopword `new`");

        let delivery = builtin_triggers("visual-delivery");
        assert!(
            delivery.iter().any(|t| t == "show image"),
            "`show me` could never reach Full; `show image` carries two attestable words: {delivery:?}"
        );
        assert!(!delivery.iter().any(|t| t == "show me"), "{delivery:?}");

        // The replacement is gradeable, not merely spelled differently.
        let features = analyze_message("show image of the latency graph");
        assert_eq!(
            phrase_match("show image", &features.stems),
            PhraseMatch::Full,
            "{:?}",
            features.stems
        );
    }

    /// A rewritten trigger must keep the skill reachable from its own phrasing.
    ///
    /// `walkthrough` replaces `how does` (both words stopwords), `git branch`
    /// replaces the bare `branch`, `show image` replaces `show me`. Tightening
    /// the list is only safe while the ordinary way of asking still lands.
    #[test]
    fn s3_2_the_replacement_wording_still_routes() {
        let skills = builtin_router();
        assert!(
            route_names("give me an architecture walkthrough of the router", &skills)
                .contains(&"codebase-analysis".to_string()),
            "`how does` was dead; `walkthrough` must still reach the skill"
        );
        assert!(
            route_names("git branch cleanup before the release", &skills)
                .contains(&"git-workflow".to_string()),
            "the discriminating phrase must still route the git skill"
        );
        assert!(
            route_names("show image of the latency chart", &skills)
                .contains(&"visual-delivery".to_string()),
            "`show image` must reach the delivery skill on its own"
        );
    }

    /// `schedule` on doc-reconciliation stole ordinary scheduling requests.
    ///
    /// The word is ordinary prose ("schedule a nightly backup"), and the skill
    /// that owns it - `automation-authoring` - is privileged, so it is never
    /// auto-routed. That left a document-merging skill as the only claimant, and
    /// the df bonus spent on one corpus-unique word cleared the gate. Dropping
    /// the trigger is the fix; sharing it would not be.
    #[test]
    fn s3_3_an_ordinary_schedule_request_is_not_document_reconciliation() {
        // Routed with the corpus the harness itself uses: privileged skills are
        // filtered out before routing (state.rs filters `enabled && !privileged`),
        // so `automation-authoring` - the rightful owner of `schedule` - was not
        // in the running. That left `schedule` claimed by exactly one skill, and
        // with df==1 the uniqueness bonus spent itself on one ordinary word:
        // 1.2 + 0.28 = 1.48 -> confidence 0.36, which clears the 0.35 gate. (In
        // the unfiltered corpus below, where both skills claim the word, the same
        // message stays below the gate - which is why the filter is part of the
        // test rather than incidental to it.)
        let routable: Vec<RoutableSkill> = crate::builtin_skills::BUILTIN_SKILLS
            .iter()
            .filter(|s| !s.privileged)
            .map(RoutableSkill::from_builtin)
            .collect();
        let routed = route_names("schedule a nightly build", &routable);
        assert!(
            !routed.iter().any(|n| n == "doc-reconciliation"),
            "a scheduling request must not route to a document skill: {routed:?}"
        );
    }

    /// Single ordinary words are not specialist triggers.
    ///
    /// `board`, `branch`, `figure`, `status`, `system` and `setup` were each
    /// claimed by exactly one skill, which is all the df bonus needs to spend a
    /// full-strength hit on an ordinary word and clear the gate. Each of them
    /// belongs to everyday engineering prose, not to the skill that claimed it.
    /// `visual` is the same shape one letter deeper: at 6 characters it is long
    /// enough to prefix-match, so "visualize the data" attested a BROWSER skill
    /// on a word `visual-delivery` owns outright.
    #[test]
    fn s3_4_ordinary_prose_words_do_not_route_a_specialist() {
        for (msg, skill) in [
            ("update the board component", "swarm-review"),
            ("add a branch to the parser", "git-workflow"),
            ("figure out the bug", "visual-delivery"),
            ("visualize the data", "browser-ui-audit"),
            ("check the build status", "workspace-audit"),
            ("fix the system prompt", "workspace-audit"),
            ("write a setup script", "workspace-audit"),
        ] {
            let routed = route_names(msg, &builtin_router());
            assert!(
                !routed.iter().any(|n| n == skill),
                "'{msg}' must not route to {skill}: {routed:?}"
            );
        }
    }
}
