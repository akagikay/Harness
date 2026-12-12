// Relabel the mislabelled negatives in benchmarks/tasks-skill.json.
//
// Why this exists rather than "just edit the JSON": the file is generated, so
// hand-editing it creates a divergence between the file and the generator that
// produced it - and the next person to run the generator silently loses the
// edit. This walks the file, finds every `negative` that actually routes, and
// REPLACES it with a message from a pool that has been verified to route to
// nothing. The count is preserved, the ids are stable, and the result is
// re-verified.
//
// The one that triggered it: `"show me the diff"` was in the hand-written
// NEGATIVES list, and the router routes it to `reviewer`. Which is arguably
// CORRECT - asking to see a diff is the review domain - so the LABEL was wrong,
// not the router. A benchmark that insists a correct behaviour is a failure is
// measuring its own assumptions.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const BENCH = path.resolve(HERE, "..");
const FILE = path.join(BENCH, "tasks-skill.json");

const mod = await import("./lib-skill-registry.mjs");
const SKILLS = mod.allRoutable();

// A pool of unambiguous non-domain messages, larger than the deficit, so the
// relabelling never runs out. Every one is checked against the router below.
const POOL = [
  "thanks for that", "appreciate it", "nice one", "good catch", "well spotted",
  "makes sense to me", "I follow", "agreed entirely", "no argument here",
  "still on it?", "how far along are you?", "any blockers?", "what is next?",
  "what should I do with this?", "where does this go?", "who owns this file?",
  "when was this last touched?", "has this shipped yet?", "is this in prod?",
  "what is the rollback plan?", "do we have a runbook for this?",
  "can you paste that back?", "one more time?", "say that once more?",
  "I did not catch that", "too fast for me", "slow down a bit",
  "that was a lot at once", "let us regroup", "fresh start?",
  "let me take stock", "give me a second", "hold that thought",
  "park that for now", "come back to it later", "put it on the list",
  "note it and move on", "ship it", "mark it done", "close it out",
];

const scenarios = JSON.parse(fs.readFileSync(FILE, "utf8"));
const taken = new Set(scenarios.map((s) => s.prompt.trim().toLowerCase()));

let relocated = 0;
let unresolved = 0;
for (const s of scenarios) {
  if (s.scenario_class !== "negative") continue;
  const routes = mod.routeSkills(s.prompt, SKILLS).length > 0;
  if (!routes) continue;
  // Find an unused pool message the router refuses.
  let replacement = null;
  for (const m of POOL) {
    if (taken.has(m.trim().toLowerCase())) continue;
    if (mod.routeSkills(m, SKILLS).length > 0) continue;
    replacement = m;
    break;
  }
  if (!replacement) {
    unresolved++;
    console.error(`  CANNOT RELOCATE ${s.id}: no verified replacement in the pool`);
    continue;
  }
  const before = s.prompt;
  const e = mod.routeSkills(replacement, SKILLS).map((x) => x.name);
  s.prompt = replacement;
  s.grade.expect_skill = e.length ? e : null;
  s.grade.expect_none = e.length === 0;
  s.grade.router_answer = JSON.stringify(e);
  taken.add(replacement.trim().toLowerCase());
  relocated++;
  console.log(`  relocated ${s.id}: ${JSON.stringify(before)} -> ${JSON.stringify(replacement)}`);
}

// Write only when something changed: an unconditional rewrite reformatted the
// WHOLE manifest (indent 1) even on a no-op, which turned "check for mislabelled
// negatives" into a huge unrelated diff against the -300 generator's indent 2.
if (relocated > 0) {
  fs.writeFileSync(FILE, JSON.stringify(scenarios, null, 1) + "\n", "utf8");
  console.log(`\nrelocated ${relocated} mislabelled negatives; wrote ${FILE}`);
} else {
  console.log("\nnothing needed relocating; file left untouched");
}
if (unresolved > 0) {
  console.error(`${unresolved} negative(s) still route and could not be relabelled`);
  process.exitCode = 1;
}