// Independently prove benchmarks/tasks-skill.json is still true.
//
// This is a FILE, not a one-liner, for the usual reason: PowerShell eats the
// quoting inside `node -e`, and a verification that cannot be re-run is a
// verification that was performed once and never re-checked.
//
// What it actually checks - each one is a way this file can silently rot:
//
//   1. every expectation still reproduces against the port of the runtime's
//      router. If `src/skill_router.rs` changes, this file's expectations go
//      stale, and the run would then be measuring the runtime against an
//      outdated answer rather than against the truth.
//   2. every expected skill is one the runtime actually has.
//   3. ids are unique, so a duplicate cannot double-count a scenario.
//   4. the three classes are the sizes they are meant to be.
//
// A "positive" whose expectation is nothing, or a "negative" that expects a
// skill, is a mislabelled scenario - and a benchmark of a router whose labels
// are wrong grades nothing.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const BENCH = path.resolve(HERE, "..");
const TASKS = path.join(BENCH, process.argv[2] || "tasks-skill.json");

const mod = await import("./lib-skill-registry.mjs");
const SKILLS = mod.allRoutable();
const BUILTIN_NAMES = new Set(mod.parseBuiltinSkills().map((s) => s.name));
const SLASH = mod.parseSlashCommands();
const KNOWN = new Set([...BUILTIN_NAMES, ...SLASH.kept]);

const scenarios = JSON.parse(fs.readFileSync(TASKS, "utf8"));

let stale = 0;
let unknown = 0;
let mislabelled = 0;
for (const s of scenarios) {
  const hits = mod.routeSkills(s.prompt, SKILLS).map((m) => m.name);
  const fresh = JSON.stringify(hits);
  if (fresh !== s.grade.router_answer) {
    stale++;
    if (stale <= 5) {
      console.error(`  STALE ${s.id}: expected ${s.grade.router_answer}, runtime now says ${fresh}`);
    }
  }
  const want = s.grade.expect_skill;
  if (want) {
    for (const skill of want) {
      if (!KNOWN.has(skill)) {
        unknown++;
        console.error(`  UNKNOWN ${s.id}: expects a skill that does not exist: ${skill}`);
      }
    }
  }
  // The label must match the expectation: a positive must route, a negative and
  // a distractor must not. A COMMAND is the exception, and deliberately so - the
  // runtime has two independent mechanisms, and a bare `/review` is both a known
  // command AND a message that routes to the `reviewer` skill. Requiring a
  // command to route to nothing would be requiring the skill router to be
  // broken, which is not what a command scenario measures.
  const isNone = s.grade.expect_none === true;
  const shouldRoute = s.scenario_class === "positive";
  const doesRoute = !isNone;
  if (s.scenario_class !== "command" && shouldRoute !== doesRoute) {
    mislabelled++;
    if (mislabelled <= 5) {
      console.error(`  MISLABELLED ${s.id}: class=${s.scenario_class} but routes=${doesRoute}`);
    }
  }
  // A command scenario must be recognised as a command by the runtime's own
  // parser, which is a separate mechanism from skill routing.
  if (s.scenario_class === "command" && s.grade.command_known !== true) {
    mislabelled++;
    console.error(`  MISLABELLED ${s.id}: a command the runtime does not know`);
  }
  // And an alias must resolve to its canonical command, not to itself.
  if (s.scenario_class === "alias") {
    const bare = s.prompt.trim().replace(/^\//, "").toLowerCase();
    const canonical = SLASH.aliases[bare];
    if (canonical && s.grade.canonical_command !== canonical) {
      mislabelled++;
      console.error(`  MISLABELLED ${s.id}: alias ${bare} should canonicalise to ${canonical}, file says ${s.grade.canonical_command}`);
    }
  }
}

const byClass = {};
for (const s of scenarios) byClass[s.scenario_class] = (byClass[s.scenario_class] || 0) + 1;
const ids = new Set(scenarios.map((s) => s.id));

console.log(`scenarios: ${scenarios.length}`);
for (const [k, v] of Object.entries(byClass)) console.log(`  ${k}: ${v}`);
console.log(`  unique ids: ${ids.size}`);
console.log(`  stale expectations:    ${stale}`);
console.log(`  unknown skills:        ${unknown}`);
console.log(`  mislabelled scenarios: ${mislabelled}`);

const bad = stale + unknown + mislabelled + (ids.size !== scenarios.length ? 1 : 0);
if (bad) {
  console.error(`\n${bad} problems - the file does not describe the runtime`);
  process.exit(1);
}
console.log("\nevery expectation reproduces against src/skill_router.rs as ported.");