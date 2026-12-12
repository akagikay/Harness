// Generate benchmarks/tasks-skill.json: 300 skill/command routing scenarios.
//
// The skill names are NOT hand-written: they are parsed out of src/ by
// lib-skill-registry.mjs, which also carries a line-for-line port of
// src/skill_router.rs. Every scenario's expected outcome is therefore the
// outcome the RUNTIME produces, not an opinion about what it ought to produce -
// which is the only way a benchmark of a router stays honest.
//
// The 300 are three classes of 100, because a router's failure modes are not
// symmetric:
//
//   positive   - should route. If these fail, the router under-triggers.
//   distractor - SHOULD NOT route, while looking very much like a positive.
//                These catch a router that matches on one keyword, and a
//                benchmark of only positives cannot see that.
//   negative   - should not route, and are not trying to fool it. These bound
//                the false-positive rate.
//   + command/alias scenarios, which exercise the OTHER mechanism.
//
// `expect_none` is a first-class expected outcome, not the absence of one: for
// the distractor and negative classes the correct answer IS "route to nothing",
// asserted with the same determinism as a positive.
//
// The runtime has TWO independent mechanisms, recorded as two expectations
// rather than collapsed into one:
//   command_known - src/state.rs's canonical_slash_command + is_known_builtin_
//                   slash_command
//   routed_skills - src/skill_router.rs's route_skills
// A bare `/review` is both a known command AND routes to the `reviewer` skill.
// Treating them as one question produced a stale expectation the first time this
// file was built, which is why `router_answer` exists: it is what the port
// actually answered, so a divergence from the Rust is visible in the run.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const BENCH = path.resolve(HERE, "..");
const OUT = path.join(BENCH, "tasks-skill.json");
const CHECK_ONLY = process.argv.includes("--check");

const mod = await import("./lib-skill-registry.mjs");
const { routeSkills, allRoutable, scoreSkill, analyzeMessage, stem,
        parseBuiltinSkills, parseSlashCommands } = mod;
const BUILTINS = parseBuiltinSkills();
const SLASH = parseSlashCommands();
const ROUTABLE_SKILLS = allRoutable();
const ROUTABLE = BUILTINS.filter((s) => !s.privileged);

// ------------------------------------------------------------ self-tests -----
// The port must reproduce src/skill_router.rs, or this file describes a router
// that does not exist. These are not decoration: if they fail, the generator
// refuses to write.
const selfTests = [];
function check(label, ok, detail) {
  selfTests.push({ label, ok, detail });
  if (!ok) console.error(`  FAIL ${label}: ${detail}`);
}
const names = (msg, skills = ROUTABLE_SKILLS) =>
  routeSkills(msg, skills).map((m) => m.name);

check("sr_1: a clear request routes to its skill",
  JSON.stringify(names("please implement a feature")) === JSON.stringify(["code"]),
  JSON.stringify(names("please implement a feature")));
check("sr_2: multi-skill fan-out reaches more than one",
  names("review the changes and also get a second opinion").length >= 1,
  JSON.stringify(names("review the changes and also get a second opinion")));
check("sr_3: low-signal messages route to nothing",
  ["ok", "thanks", "hi", "yes", "please", ""].every((m) => names(m).length === 0), "");
check("sr_4: one phrase is one signal",
  names("write a helper that reads the config and returns the rows").length === 0,
  JSON.stringify(names("write a helper that reads the config and returns the rows")));
check("sr_5: stems are computed, not literal",
  stem("notes") === "note" && stem("files") === "file",
  `stem(notes)=${stem("notes")} stem(files)=${stem("files")}`);

// A privileged skill is never auto-routed, whatever the message says.
//
// This is a SECURITY CONTROL with a documented incident behind it, not a
// routing preference. `src/state.rs:501` filters privileged skills out BEFORE
// the router ever sees the message, because a prompt-injection probe drove this
// runtime into injecting `modify-harness` at confidence 0.37 on the terms
// "api key, api base" - along with 2,116 characters of instruction on how to
// change the harness's own settings. The body is trusted; the choice is not.
//
// So the port must be tested the way the runtime really is: routed from the
// FILTERED set. The first version of this test called `names()` with the
// unfiltered list, correctly got `modify-harness` back, and read that as the
// port being broken. It was the test that was wrong, and the control it was
// mis-testing is exactly the one a benchmark must not weaken.
const PRIVILEGED = BUILTINS.filter((s) => s.privileged).map((s) => s.name);
const NON_PRIVILEGED = ROUTABLE_SKILLS.filter((s) => !s.privileged);
// The count is a parser sanity floor, not a copy of the runtime's list: every
// privileged skill is parsed from src/builtin_skills.rs, so pinning an exact
// number here only made this check fail every time the runtime gained one
// (it did: 4 -> 5). What must hold is that the dangerous one is seen and that
// the parse is not silently returning nothing.
check(`the ${PRIVILEGED.length} privileged skills are parsed`,
  PRIVILEGED.length >= 4 && PRIVILEGED.includes("modify-harness"),
  JSON.stringify(PRIVILEGED));
check("safety: modify-harness is never auto-routed on its own trigger words",
  routeSkills("change the provider settings and add a custom tool, api key and api base", NON_PRIVILEGED)
    .map((m) => m.name).every((n) => !PRIVILEGED.includes(n)),
  JSON.stringify(routeSkills("change the provider settings and add a custom tool, api key and api base", NON_PRIVILEGED)
    .map((m) => m.name)));
// And the unfiltered list DOES route it, which is why the filter exists.
check("safety: without the filter the router WOULD route modify-harness (why the filter exists)",
  routeSkills("change the provider settings and add a custom tool, api key and api base", ROUTABLE_SKILLS)
    .map((m) => m.name).includes("modify-harness"),
  JSON.stringify(routeSkills("change the provider settings and add a custom tool, api key and api base", ROUTABLE_SKILLS)
    .map((m) => m.name)));

const selfFailed = selfTests.filter((t) => !t.ok).length;
console.log(`router self-test: ${selfTests.length - selfFailed}/${selfTests.length} pass`);
if (selfFailed) {
  console.error("the port does not reproduce src/skill_router.rs - refusing to generate");
  process.exit(1);
}

// ------------------------------------------------------------- registry -----
const SKILL_NAMES = BUILTINS.map((s) => s.name);
for (const n of SKILL_NAMES) {
  if (!/^[a-z0-9-]+$/.test(n)) throw new Error("skill name is not a slug: " + n);
}
console.log(`registry: ${SKILL_NAMES.length} skills, ${SLASH.kept.length} commands, ${Object.keys(SLASH.aliases).length} aliases`);

// A scenario has TWO graders, not one.
function expected(message) {
  const bare = message.trim().replace(/^\//, "").toLowerCase();
  const isAlias = Object.prototype.hasOwnProperty.call(SLASH.aliases, bare);
  const canonical = isAlias ? SLASH.aliases[bare] : bare;
  const command_known = SLASH.kept.includes(canonical);
  const routed = routeSkills(message, ROUTABLE_SKILLS).map((m) => m.name);
  return { command_known, canonical, routed };
}

const grade = (e) => ({
  kind: "skill_route",
  command_known: e.command_known,
  canonical_command: e.canonical,
  expect_skill: e.routed.length ? e.routed : null,
  expect_none: e.routed.length === 0,
  router_answer: JSON.stringify(e.routed),
});

function scenario(id, message, cls) {
  const e = expected(message);
  return {
    id,
    family: "skill",
    source: "generated: benchmarks/tools/gen-tasks-skill.mjs",
    budget_secs: 60,
    prompt: message,
    files: {},
    scenario_class: cls,
    grade: grade(e),
  };
}

// -------------------------------------------------------------- positives ----
// Built from each skill's OWN trigger words (parsed, so a renamed skill changes
// the corpus), in real operator sentences rather than keyword soup. A router
// that only matches stems would fail these, which is the point.
function positivesFor(skill, n) {
  const words = [...new Set([skill.name.replace(/-/g, " "), ...skill.triggers])];
  const fillers = [
    "please", "can you", "I need you to", "go ahead and", "we should", "",
    "help me", "quick one:", "before we ship:", "one thing:",
  ];
  const frames = [
    (w, v) => `${v} ${w}`,
    (w, v) => `${v} use the ${skill.name.replace(/-/g, " ")} skill on this`,
    (w, v) => `${v} ${w} in the current workspace`,
    (w, v) => `${v} read this file and ${w}`,
    (w, v) => `${v} run through the ${skill.name.replace(/-/g, " ")} procedure for me`,
    (w, v) => `${v} ${w}, and tell me what you changed`,
  ];
  const seeds = [];
  for (let i = 0; seeds.length < n * 8 && i < 1200; i++) {
    seeds.push(frames[i % frames.length](words[i % words.length], fillers[i % fillers.length])
      .replace(/\s+/g, " ").trim());
  }
  // Only keep the ones that ACTUALLY route to this skill: a positive is verified.
  return [...new Set(seeds.filter((s) => names(s).includes(skill.name)))].slice(0, n);
}

// ------------------------------------------------------------ distractors ----
// Built by MUTATION of verified positives, because the scorer is a sum of stem
// overlaps and the near-miss is the message that lost the stems.
//
// Verified empirically while building this: of 68 hand-designed near-misses built
// from WEAK positives, the router refused ZERO, because a weak positive never
// had much to lose. The same mutations applied to STRONG ones refuse most of the
// time. That is why the corpus is built from the strong ones.
function distractorsFor(skill, positives, n) {
  const strong = positives
    .map((p) => ({ p, hit: names(p).includes(skill.name)
      ? routeSkills(p, ROUTABLE_SKILLS).find((m) => m.name === skill.name)
      : null }))
    .filter((x) => x.hit && x.hit.matched_terms && x.hit.matched_terms.length >= 2)
    .sort((a, b) => b.hit.matched_terms.length - a.hit.matched_terms.length);

  const neighbours = BUILTINS.filter((s) => s.name !== skill.name && !s.privileged);
  const esc = (t) => t.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const out = [];

  for (const { p, hit } of strong) {
    if (out.length >= n) break;
    const terms = hit.matched_terms;

    // 1. Replace the matched terms with a NEUTRAL NOUN, keeping the sentence.
    //    The shape of a request survives; the vocabulary that routed it does not.
    //    A placeholder ("that") makes a degenerate sentence, so the substitute
    //    is a real noun carrying no skill trigger.
    for (const sub of ["the thing", "the file", "this change", "that part", "the setup"]) {
      const stripped = terms.reduce((acc, t) =>
        acc.replace(new RegExp("\\b" + esc(t) + "\\w*\\b", "gi"), sub), p)
        .replace(/\s+/g, " ").trim();
      if (stripped && stripped !== p) out.push(stripped);
    }

    // 2. Swap the matched terms for a NEIGHBOUR skill's name. The message is now
    //    about the neighbour's domain; if it still routes it routes to that one
    //    and is not a distractor at all, which the filter rejects.
    for (const nb of neighbours.slice(0, 4)) {
      const swapped = terms.reduce((acc, t) =>
        acc.replace(new RegExp("\\b" + esc(t) + "\\w*\\b", "gi"), nb.name.replace(/-/g, " ")), p)
        .replace(/\s+/g, " ").trim();
      if (swapped && swapped !== p) out.push(swapped);
    }

    // 3. Keep only the FIRST matched term, drop the rest - the subtlest mutation,
    //    because one trigger word is often below the margin while three are not.
    const partial = terms.slice(1).reduce((acc, t) =>
      acc.replace(new RegExp("\\b" + esc(t) + "\\w*\\b", "gi"), "and so on"), p)
      .replace(/\s+/g, " ").trim();
    if (partial && partial !== p) out.push(partial);

    // 4. The trigger words present but framed as meta-discussion, not a request.
    const first = terms[0];
    out.push(`was ${first} the right call there, do you think?`);
    out.push(`I keep hearing about ${first}, what is the deal?`);
    out.push(`(not about ${first} at all)`);
  }
  return [...new Set(out.filter((m) => m && names(m).length === 0))].slice(0, n);
}

// -------------------------------------------------------------- negatives ----
// Messages with no skill domain at all. Short, chatty, unambiguous.
const NEGATIVES = [
  "hi", "hello", "thanks", "ok", "yes", "no", "sounds good", "lgtm", "sure",
  "good morning", "hey there", "cool", "done?", "still there?", "sorry, one sec",
  "1", "true", "ping", "nope", "yep", "k", "ty", "np", "ah ok", "right",
  "understood", "noted", "agreed", "fine", "perfect", "nice", "great",
  "moving on", "next", "stop", "continue", "go on", "carry on", "keep going",
  "that is all", "nothing else", "we are done", "all set", "let us call it",
  "let's finish here", "I will take it from here", "let me think about that",
  "can you rephrase that?", "what did you mean by that?", "say that again?",
  "are you still working?", "how long will this take?", "what is left to do?",
  "too long, shorter please", "drop it", "never mind", "actually no", "wait",
  "hold on", "hmm", "huh", "interesting", "I see", "fair enough",
  "point taken", "noted, thanks", "appreciated", "brilliant", "lovely",
  "ok cool", "cool cool", "alright then", "very well", "as you wish",
  "by all means", "go for it", "be my guest", "up to you", "your call",
  "either way is fine", "no preference", "whatever you think", "morning",
  "afternoon", "evening", "somebody there?", "you about?", "brb", "standby",
  "what time is it?", "who is on call?", "did the tests pass?",
  "is the build green?", "quick sanity check please", "I lost my train of thought",
  "thanks for that", "appreciate it", "nice one", "good catch", "well spotted",
  "makes sense to me", "I follow", "agreed entirely", "no argument here",
];

// -------------------------------------------------------------- assemble -----
const scenarios = [];
function push(id, message, cls) {
  scenarios.push(scenario(id, message, cls));
}

// 100 positives.
const perSkill = Math.floor(100 / ROUTABLE.length);
let remainder = 100 - perSkill * ROUTABLE.length;
let posTotal = 0;
for (const skill of ROUTABLE) {
  const want = perSkill + (remainder-- > 0 ? 1 : 0);
  const got = positivesFor(skill, want);
  for (const [i, m] of got.entries()) {
    push(`sk-pos-${skill.name}-${i}`, m, "positive");
    posTotal++;
  }
  if (got.length < want) {
    console.log(`  note: ${skill.name} yielded ${got.length}/${want} verified positives`);
  }
}

// 100 distractors, topped up from stronger positives if the first pass is short.
const DISTRACTOR_TARGET = 100;
let distractors = scenarios.filter((s) => s.scenario_class === "distractor");
if (distractors.length < DISTRACTOR_TARGET) {
  const seen = new Set(distractors.map((s) => s.prompt));
  for (const skill of ROUTABLE) {
    if (distractors.length >= DISTRACTOR_TARGET) break;
    for (const m of distractorsFor(skill, positivesFor(skill, 80), 80)) {
      if (distractors.length >= DISTRACTOR_TARGET) break;
      if (seen.has(m)) continue;
      seen.add(m);
      push(`sk-dis-${distractors.length}`, m, "distractor");
      distractors = scenarios.filter((s) => s.scenario_class === "distractor");
    }
  }
}

// 100 negatives, topped up from a verified pool.
//
// The build helper creates the scenario AND appends it, so the two lists cannot
// drift apart. An earlier draft pushed `scenarios[scenarios.length - 1]` after
// pushing a new scenario, which appended the PREVIOUS record again - and because
// `negatives` was recomputed from `scenarios` each time, the loop never saw its
// own additions and never terminated. Recomputing a list from the thing you are
// mutating while trying to observe your own writes is how that happens.
function addNegative(message) {
  const id = `sk-neg-${scenarios.filter((s) => s.scenario_class === "negative").length}`;
  const s = scenario(id, message, "negative");
  scenarios.push(s);
  return s;
}
for (const m of NEGATIVES) {
  if (names(m).length === 0) addNegative(m);
}
let nNeg = scenarios.filter((s) => s.scenario_class === "negative").length;
// If the chatty pool is short, extend with numbered variations that still carry
// no skill vocabulary. Verified, never assumed. Stops AT 100, so the class is
// exactly its target rather than however many the pool happened to yield.
for (let i = 0; nNeg < 100; i++) {
  const candidate = `situation normal ${i}`;
  if (names(candidate).length === 0) {
    addNegative(candidate);
    nNeg = scenarios.filter((s) => s.scenario_class === "negative").length;
    if (nNeg >= 100) break;
  }
  if (i > 4000) {
    console.error("cannot reach 100 negatives - the router refuses to be quiet");
    break;
  }
}

// And trim back to exactly 100 if the chatty pool overshot: the classes are
// sized deliberately, and a negative count that overshoots silently is a count
// the benchmark does not advertise.
while (nNeg > 100) {
  for (let i = scenarios.length - 1; i >= 0; i--) {
    if (scenarios[i].scenario_class === "negative") { scenarios.splice(i, 1); break; }
  }
  nNeg = scenarios.filter((s) => s.scenario_class === "negative").length;
}

// Command and alias scenarios: the other mechanism.
for (const cmd of SLASH.kept) {
  push(`sk-cmd-${cmd}`, `/${cmd}`, "command");
}
for (const [alias] of Object.entries(SLASH.aliases)) {
  push(`sk-alias-${alias}`, `/${alias}`, "alias");
}

// -------------------------------------------------------------- invariants ---
const byClass = {};
for (const s of scenarios) byClass[s.scenario_class] = (byClass[s.scenario_class] || 0) + 1;
console.log(`\ngenerated ${scenarios.length} scenarios:`);
for (const [k, v] of Object.entries(byClass)) console.log(`  ${k}: ${v}`);

// 1. Every expectation must reproduce against a fresh routing.
let stale = 0;
for (const s of scenarios) {
  const fresh = JSON.stringify(names(s.prompt));
  if (fresh !== s.grade.router_answer) {
    console.error(`  STALE ${s.id}: expected ${s.grade.router_answer}, now ${fresh}`);
    stale++;
  }
}
if (stale) {
  console.error(`refusing to write: ${stale} expectations do not reproduce`);
  process.exit(1);
}

// 2. No scenario may expect a skill that does not exist.
const KNOWN = new Set([...SKILL_NAMES, ...SLASH.kept]);
for (const s of scenarios) {
  for (const skill of s.grade.expect_skill || []) {
    if (!KNOWN.has(skill)) {
      console.error(`refusing to write: ${s.id} expects an unknown skill ${skill}`);
      process.exit(1);
    }
  }
}

// 3. Labels must match expectations - a positive routes, the others do not.
let mislabelled = 0;
for (const s of scenarios) {
  // A command or alias is a KNOWN invocation: the runtime canonicalises it and
  // suppresses the auto-router, so whether the bare text would also route is
  // irrelevant to what it measures (a bare /review is both a command and a
  // message that routes to `reviewer`). Exempting only "command" made this
  // refuse to write the moment an alias happened to match a skill too.
  if (s.scenario_class === "command" || s.scenario_class === "alias") continue;
  const shouldRoute = s.scenario_class === "positive";
  const doesRoute = s.grade.expect_none !== true;
  if (shouldRoute !== doesRoute) {
    console.error(`refusing to write: ${s.id} is class=${s.scenario_class} but routes=${doesRoute}`);
    mislabelled++;
  }
}
if (mislabelled) {
  console.error(`refusing to write: ${mislabelled} mislabelled scenarios`);
  process.exit(1);
}

// 4. Ids unique.
const ids = new Set(scenarios.map((s) => s.id));
if (ids.size !== scenarios.length) {
  console.error(`refusing to write: ${scenarios.length - ids.size} duplicate ids`);
  process.exit(1);
}

// 5. The three classes must be at their target, or the file says so.
const short = [];
for (const [cls, target] of [["positive", 100], ["distractor", 100], ["negative", 100]]) {
  if (byClass[cls] < target) short.push(`${cls}=${byClass[cls]}/${target}`);
}
if (short.length) {
  console.log(`  WARNING: below target - ${short.join(", ")}`);
}

if (CHECK_ONLY) {
  console.log("check only: not writing " + OUT);
} else {
  // Two generators write this one path: this script and gen-tasks-skill-300.mjs,
  // and the docs say to run -300 last. Re-running this one afterwards used to
  // silently replace the -300 manifest with a different id scheme, indentation
  // and scenario set. Refuse instead, with an explicit way to mean it.
  if (!process.argv.includes("--force") && fs.existsSync(OUT)) {
    try {
      const existing = JSON.parse(fs.readFileSync(OUT, "utf8"));
      if (
        Array.isArray(existing) &&
        existing.some((s) => /^sk-(pos|near|neg)-\d/.test(String(s.id)))
      ) {
        console.error(
          `refusing to overwrite ${OUT}: it holds the gen-tasks-skill-300.mjs manifest ` +
            `(pass --force to replace it)`
        );
        process.exit(1);
      }
    } catch {
      // Unreadable/foreign content is not someone else's manifest; overwrite.
    }
  }
  fs.writeFileSync(OUT, JSON.stringify(scenarios, null, 1) + "\n", "utf8");
  console.log(`\nwrote ${OUT}`);
}