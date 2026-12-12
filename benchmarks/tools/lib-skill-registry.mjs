// The skill + slash-command registry, and a LEGACY APPROXIMATION of the router
// that decides what to inject.
//
// The registry half is real: the skill list, each skill's triggers and body,
// and the slash-command list are PARSED OUT OF src/ at run time, so a renamed
// or deleted skill breaks this file loudly instead of silently leaving a
// benchmark full of skill names that do not exist.
//
//   src/builtin_skills.rs        BUILTIN_SKILLS: name, description, triggers,
//                                content (raw string), privileged
//   src/state.rs                 is_known_builtin_slash_command() + the aliases in
//                                canonical_slash_command()
//   src/skill_router.rs          route_skills / score_skill / analyze_message -
//                                the port below has DRIFTED from this file
//
// The router half is NOT trustworthy any more. It was a line-for-line port when
// it was written; src/skill_router.rs has moved on since, and
// gen-tasks-skill-300.mjs --check now disagrees with the Rust on several
// scenarios. Treat routeSkills()/scoreSkill() as a legacy approximation that
// MUST be re-derived from the Rust router before its answers are cited as the
// runtime's. Do not patch one failing case at a time: re-derive the port from the
// current source.
//
// It is still used by gen-tasks-skill.mjs and gen-tasks-skill-300.mjs to CHECK
// the scenarios they author; a disagreement is reported, never silently
// accepted.
//
// Known registry gap: the body regex only recognises `r#"..."#,`, so a skill
// whose content uses `r##` (theme-authoring today) is skipped - the parsed list
// is one shorter than src/builtin_skills.rs.
import fs from "node:fs";
import path from "node:path";
import { ROOT } from "../paths.mjs";

const SRC = path.join(ROOT, "src");

// ------------------------------------------------------------------ parse -----
function readSrc(rel) {
  return fs.readFileSync(path.join(SRC, rel), "utf8");
}

// Remove Rust line and block comments, but never a marker inside a string
// literal. Needed because a trigger list carries a prose comment that itself
// quotes example triggers ("rows read", "write a helper that reads the config"),
// and a parser that does not strip comments lifts those quotes into the registry.
function stripRustComments(s) {
  let out = "";
  let i = 0;
  let inStr = false;
  while (i < s.length) {
    const c = s[i];
    if (inStr) {
      if (c === "\\") {
        out += s.slice(i, i + 2);
        i += 2;
        continue;
      }
      if (c === '"') inStr = false;
      out += c;
      i++;
      continue;
    }
    if (c === '"') {
      inStr = true;
      out += c;
      i++;
      continue;
    }
    if (c === "/" && s[i + 1] === "/") {
      while (i < s.length && s[i] !== "\n") i++;
      continue;
    }
    if (c === "/" && s[i + 1] === "*") {
      i += 2;
      while (i < s.length && !(s[i] === "*" && s[i + 1] === "/")) i++;
      i += 2;
      continue;
    }
    out += c;
    i++;
  }
  return out;
}

/** Every `BuiltinSkill { ... }` literal in src/builtin_skills.rs, in file order. */
export function parseBuiltinSkills() {
  const src = readSrc("builtin_skills.rs");
  const out = [];
  // Split on the struct literal, not on the file's prose, so a code block in a
  // comment cannot manufacture a skill.
  const parts = src.split("BuiltinSkill {");
  for (const part of parts.slice(1)) {
    const chunk = part.slice(0, 40_000);
    // Take the raw-string body out FIRST: it legitimately contains `//`, `"`
    // and Rust-looking prose that comment stripping would damage.
    const content = /content:\s*r#"([\s\S]*?)"#,/.exec(chunk);
    if (!content) continue;
    const rest = stripRustComments(chunk.replace(content[0], "\n"));
    const name = /(?:^|\n)\s*name:\s*"([^"]*)"/.exec(rest);
    const description = /description:\s*"((?:[^"\\]|\\.)*)"/.exec(rest);
    const triggersBlock = /triggers:\s*&\[([\s\S]*?)\]/.exec(rest);
    const privileged = /privileged:\s*(true|false)/.exec(rest);
    if (!name) continue;
    const triggers = [];
    if (triggersBlock) {
      for (const m of triggersBlock[1].matchAll(/"((?:[^"\\]|\\.)*)"/g)) triggers.push(m[1]);
    }
    out.push({
      name: name[1],
      description: description ? description[1] : "",
      triggers,
      content: content[1],
      privileged: privileged ? privileged[1] === "true" : false,
    });
  }
  return out;
}

/** The kept built-in slash commands and their aliases, from src/state.rs. */
export function parseSlashCommands() {
  const src = readSrc("state.rs");
  const kept = /is_known_builtin_slash_command[\s\S]{0,400}?"([a-z]+)"\s*\|\s*"([a-z]+)"([\s\S]*?)"/.exec(src);
  const matchArms = /matches!\(\s*canonical_slash_command\(cmd\)\.as_str\(\),\s*([\s\S]*?)\)\s*\n\s*\}/.exec(src);
  const names = [];
  if (matchArms) {
    for (const m of matchArms[1].matchAll(/"([a-z-]+)"/g)) names.push(m[1]);
  }
  const aliases = {};
  const aliasFn = /pub fn canonical_slash_command[\s\S]*?match c\.as_str\(\) \{([\s\S]*?)\n\s{4}\}/.exec(src);
  if (aliasFn) {
    for (const m of aliasFn[1].matchAll(/"([a-z-]+)"\s*=>\s*"([a-z-]+)"\.to_string\(\)/g)) aliases[m[1]] = m[2];
  }
  return { kept: names, aliases, raw: kept ? kept[0] : "" };
}

// -------------------------------------------------------------- the router ---
// Port of src/skill_router.rs. Same constants, same order, same gates.
const DEFAULT_MIN_CONFIDENCE = 0.35;
const DEFAULT_MAX_SKILLS = 2;
const DEFAULT_MIN_MARGIN = 0.05;
const MAX_INJECTABLE_SKILLS = 4;
const SCORE_DENOMINATOR = 2.6;
const TRIGGER_HIT_WEIGHT = 1.2;
const MAX_TRIGGER_HITS = 3;
const NAME_HIT_WEIGHT = 1.0;
const NAME_PART_WEIGHT = 0.5;
const HINT_HIT_WEIGHT = 0.35;
const MAX_HINT_HITS = 3;
const TOOL_HINT_WEIGHT = 0.5;
const MAX_TOOL_HINTS = 2;
const MIN_KEYWORD_LEN = 3;
const PREFIX_MATCH_MIN_LEN = 5;

const STOPWORDS = new Set(
  ("the and for are but not you all any can her was one our out get has him his how its new now old see two who did she too use that this with have from they know want been good much some time very when just like long make many more only over such take than them well what will your about after again being below between both could does done down each else even ever every here into let lets made most must need next once other please really same should since still then there these those under until upon also away back because before best better cant doing don few give going gone got great had hard help hi hey hello huh isnt keep kind last later least left less lot maybe mean might mine near never off ok okay own per put rather right said say says seem seen set shall sure thanks thank thx yes yep no nope yo sup lol th us we why yet thing things stuff way ways able ask asks try tries tried using used uses via etc im ive id youre youll youve ur pls would may dont wont arent wasnt got")
    .split(" ")
    .filter(Boolean),
);

const TRIM = new Set([".", ",", ";", ":", "!", "?", "(", ")", "[", "]", "{", "}", '"', "'", "`", "*", "<", ">", "=", "|", "\\", "/", "~", "#", "$", "%", "^", "&", "+"]);

export function stem(word) {
  const w = word.toLowerCase();
  if (w.includes("-") || w.includes("_")) return w;
  const strip = (suffix) => (w.endsWith(suffix) ? w.slice(0, -suffix.length) : w);
  if (w.length > 4 && w.endsWith("ies")) return w.slice(0, -3) + "y";
  if (w.length > 5 && w.endsWith("ing")) return strip("ing");
  if (w.length > 4 && w.endsWith("ed")) {
    const silentE = ["ated", "ized", "ised", "uted"].some((f) => w.length > f.length && w.endsWith(f));
    const base = strip("ed");
    return silentE ? base + "e" : base;
  }
  if (w.length > 4 && w.endsWith("es")) {
    const base = w.slice(0, -2);
    const sibilant = /(ss|sh|ch|x|z)$/.test(base);
    return sibilant ? base : base + "e";
  }
  if (w.length > 3 && w.endsWith("s") && !w.endsWith("ss")) return strip("s");
  return w;
}

export function analyzeMessage(message) {
  const stems = [];
  const toolMentions = [];
  const seen = new Set();
  const pushUnique = (arr, v) => {
    if (!seen.has(v)) {
      seen.add(v);
      arr.push(v);
    }
  };
  for (const raw of message.split(/\s+/)) {
    let cleaned = raw;
    while (cleaned.length && TRIM.has(cleaned[0])) cleaned = cleaned.slice(1);
    while (cleaned.length && TRIM.has(cleaned[cleaned.length - 1])) cleaned = cleaned.slice(0, -1);
    if (!cleaned) continue;
    if (cleaned.startsWith("@")) {
      const name = cleaned.slice(1).replace(/[^\w-]/g, "");
      if (name && /^[\w-]+$/.test(name)) {
        pushUnique(toolMentions, name.toLowerCase());
        continue;
      }
    }
    const pushToken = (tok) => {
      const s = stem(tok);
      if (s.length < MIN_KEYWORD_LEN || STOPWORDS.has(s)) return;
      pushUnique(stems, s);
    };
    pushToken(cleaned);
    for (const part of cleaned.split(/[-_]/)) if (part.length >= MIN_KEYWORD_LEN) pushToken(part);
  }
  return { stems, tool_mentions: toolMentions };
}

function keywordMatches(keyword, stems) {
  const key = stem(keyword);
  if (key.length < MIN_KEYWORD_LEN || /\s/.test(key)) return false;
  return stems.some((s) => s === key || (key.length >= PREFIX_MATCH_MIN_LEN && s.startsWith(key)));
}

function sameWordFamily(a, b) {
  if (a === b) return true;
  if (a.length < PREFIX_MATCH_MIN_LEN || b.length < PREFIX_MATCH_MIN_LEN) return false;
  return a.startsWith(b) || b.startsWith(a);
}

function nameParts(name) {
  const parts = [name];
  for (const part of name.split(/[-_]/)) if (part.length >= MIN_KEYWORD_LEN) parts.push(part);
  return [...new Set(parts)];
}

function expandKeywords(items) {
  return [...new Set(items.map((i) => i.toLowerCase()))];
}

function phraseMatch(phrase, stems) {
  const words = [];
  for (const w of phrase.split(/\s+/)) {
    const s = stem(w);
    if (s.length < MIN_KEYWORD_LEN || STOPWORDS.has(s)) continue;
    words.push(s);
  }
  if (!words.length) return "none";
  const present = words.filter((w) => keywordMatches(w, stems)).length;
  if (words.length === 1) return present > 0 ? "partial" : "none";
  if (present === 0) return "none";
  return present === words.length ? "full" : "partial";
}

function keywords(text, limit) {
  return analyzeMessage(text).stems.filter((s) => s.length > 3).slice(0, limit);
}

function frequentKeywords(text, limit) {
  const { stems } = analyzeMessage(text);
  const counts = new Map();
  const order = [];
  for (const s of stems) {
    if (s.length <= 3) continue;
    if (!counts.has(s)) order.push(s);
    counts.set(s, (counts.get(s) || 0) + 1);
  }
  order.sort((a, b) => (counts.get(b) - counts.get(a)) || (a < b ? -1 : 1));
  return order.slice(0, limit);
}

function dedupe(items) {
  return [...new Set(items)];
}

/** RoutableSkill::from_builtin: name parts + curated triggers, hints from the
 *  description and the body's most frequent words. */
export function routableFromBuiltin(skill) {
  const triggers = expandKeywords([...nameParts(skill.name), ...skill.triggers]);
  const hints = dedupe([...keywords(skill.description, 8), ...frequentKeywords(skill.content, 6)]);
  return {
    name: skill.name,
    description: skill.description,
    content: skill.content,
    path: "builtin://" + skill.name,
    triggers,
    hints,
    privileged: skill.privileged,
  };
}

/** `score_skill`, exported so a scenario's score can be inspected, not just its
 *  gate outcome (the runtime's sr_5 test asserts on the raw score). */
export function scoreSkill(features, skill) {
  const matched = [];
  const seenTriggers = new Set();
  let triggerHits = 0;
  let hintHits = 0;
  for (const keyword of skill.triggers) {
    const s = stem(keyword);
    if (STOPWORDS.has(s) || seenTriggers.has(s)) continue;
    seenTriggers.add(s);
    if (/\s/.test(keyword)) {
      const m = phraseMatch(keyword, features.stems);
      if (m === "full") triggerHits++;
      else if (m === "partial") hintHits++;
      else continue;
      matched.push(keyword);
      continue;
    }
    if (keywordMatches(keyword, features.stems)) {
      triggerHits++;
      matched.push(keyword);
    }
  }

  const parts = skill.name.split(/[-_]/);
  const singleWordNamed =
    parts.length === 1 && features.stems.some((s) => sameWordFamily(stem(skill.name), s));
  const wholeName =
    keywordMatches(skill.name, features.stems) ||
    (parts.length > 1 && parts.every((p) => keywordMatches(p, features.stems))) ||
    singleWordNamed;
  const partHit = parts.some((p) => keywordMatches(p, features.stems)) || singleWordNamed;
  if (wholeName || partHit) matched.push(skill.name);

  const seenHints = new Set();
  for (const keyword of skill.hints) {
    const s = stem(keyword);
    if (STOPWORDS.has(s) || seenHints.has(s)) continue;
    seenHints.add(s);
    if (keywordMatches(keyword, features.stems)) hintHits++;
  }

  const toolHints = [];
  const haystack = skill.content.toLowerCase();
  for (const mention of features.tool_mentions) {
    const name = mention.toLowerCase();
    const referenced = name.length >= MIN_KEYWORD_LEN && (haystack.includes(name) || skill.triggers.includes(name));
    if (referenced) toolHints.push(mention);
  }

  const nameScore = wholeName ? NAME_HIT_WEIGHT : partHit ? NAME_PART_WEIGHT : 0;
  const score =
    TRIGGER_HIT_WEIGHT * Math.min(triggerHits, MAX_TRIGGER_HITS) +
    nameScore +
    HINT_HIT_WEIGHT * Math.min(hintHits, MAX_HINT_HITS) +
    TOOL_HINT_WEIGHT * Math.min(toolHints.length, MAX_TOOL_HINTS);
  if (score <= 0 || matched.length === 0) return null;
  return {
    name: skill.name,
    path: skill.path,
    description: skill.description,
    confidence: score / (score + SCORE_DENOMINATOR),
    score,
    matched_terms: dedupe(matched),
    tool_hints: toolHints,
  };
}

/** `route_skills`: the matches that WOULD be injected, best first. */
export function routeSkills(message, skills, settings = {}) {
  const minConfidence = settings.min_confidence ?? DEFAULT_MIN_CONFIDENCE;
  const maxSkills = Math.min(settings.max_skills ?? DEFAULT_MAX_SKILLS, MAX_INJECTABLE_SKILLS);
  const minMargin = settings.min_margin ?? DEFAULT_MIN_MARGIN;
  if (maxSkills === 0) return [];
  const features = analyzeMessage(message);
  if (!features.stems.length) return [];
  const scored = skills.map((s) => scoreSkill(features, s)).filter(Boolean);
  scored.sort((a, b) => b.confidence - a.confidence || (a.name < b.name ? -1 : 1));
  const leader = scored[0];
  if (!leader) return [];
  if (leader.confidence < minConfidence) return [];
  const dominant = scored[1] ? leader.confidence - scored[1].confidence >= minMargin : true;
  if (dominant) return [leader];
  return scored.filter((m) => m.confidence >= minConfidence).slice(0, maxSkills);
}

/**
 * `build_auto_skill_directives`: what the runtime injects for a plain prompt.
 * Privileged skills are never auto-routed (a message is attacker-controlled), so
 * a scenario that expects `modify-harness` from the ROUTER is always a near-miss
 * by construction; it can still be reached by an explicit `/modify-harness`.
 */
export function autoRoutedSkills(prompt, { builtins } = {}) {
  const skills = (builtins ?? parseBuiltinSkills())
    .filter((s) => !s.privileged)
    .map(routableFromBuiltin);
  return routeSkills(prompt, skills);
}

/** Every skill the registry exposes, privileged ones included. */
export function allRoutable() {
  return parseBuiltinSkills().map(routableFromBuiltin);
}

/** A `[SYSTEM COMMAND DIRECTIVE ...]`-shaped record, as the runner would capture. */
export function directiveRecord(kind, name, prompt) {
  return { kind, name, directive: "[SYSTEM COMMAND DIRECTIVE /" + name + "]" };
}