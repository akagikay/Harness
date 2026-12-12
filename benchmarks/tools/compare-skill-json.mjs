// Compare the two 300-scenario skill files on DATA, not on whose they are.
//
// This exists because two workers built the same benchmark and each wrote
// `tasks-skill.json`. Judging by the file's name would have settled nothing, so
// this grades both against the runtime's own router and reports the class
// distributions. The output decides which is merged, or whether both are.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const BENCH = path.resolve(HERE, "..");
const mod = await import("./lib-skill-registry.mjs");
const SKILLS = mod.allRoutable();
const KNOWN = new Set([...mod.parseBuiltinSkills().map((s) => s.name), ...mod.parseSlashCommands().kept]);

const files = process.argv.slice(2);
if (files.length === 0) {
  console.error("usage: node benchmarks/tools/compare-skill-json.mjs <tasks-skill.json> [other.json]");
  process.exit(2);
}
for (const f of files) {
  const p = path.isAbsolute(f) ? f : path.join(BENCH, f);
  let j;
  try {
    j = JSON.parse(fs.readFileSync(p, "utf8"));
  } catch (e) {
    console.log(`  ${f}: UNREADABLE (${e.code})`);
    // An unreadable input is not "one file to skip": a comparison that
    // silently omits it reads as if it had been compared and found equal.
    process.exitCode = 2;
    continue;
  }
  const routes = (msg) => mod.routeSkills(msg, SKILLS).length > 0;
  const byClass = {};
  for (const s of j) {
    const cls = s.scenario_class || s.scenario || "(none)";
    byClass[cls] = (byClass[cls] || 0) + 1;
  }
  let stale = 0, unknown = 0, routesWhenShouldNot = 0, silentWhenShould = 0;
  for (const s of j) {
    const hits = mod.routeSkills(s.prompt, SKILLS).map((x) => x.name);
    const cls = s.scenario_class || s.scenario || "(none)";
    // `expect_skill` is an ARRAY on one of the two files and a string on the
    // other, and comparing an array to a string reports every scenario as stale.
    // Normalise to the first expected skill, which is what a routing scenario
    // grades on.
    const rawWant = s.expect_skill;
    const want = Array.isArray(rawWant) ? (rawWant[0] ?? null) : (rawWant ?? null);
    const first = hits[0] || null;
    if (want !== first) stale++;
    if (want && !KNOWN.has(want)) unknown++;
    if (cls === "positive" || cls === "near_miss" || cls === "distractor") {
      if ((cls === "positive") !== routes(s.prompt)) {
        if (cls === "positive") silentWhenShould++; else routesWhenShouldNot++;
      }
    }
  }
  console.log(`  === ${f} ===`);
  console.log(`  scenarios: ${j.length}`);
  for (const [k, v] of Object.entries(byClass)) console.log(`    ${k}: ${v}`);
  console.log(`    stale vs the runtime's router: ${stale}`);
  console.log(`    unknown skill names:           ${unknown}`);
  console.log(`    positives that do NOT route:   ${silentWhenShould}`);
  console.log(`    near-misses/distractors that DO route: ${routesWhenShouldNot}`);
  const hasCmd = j.some((s) => (s.scenario_class || s.scenario) === "command" || (s.scenario_class || s.scenario) === "alias");
  console.log(`    exercises slash commands/aliases: ${hasCmd ? "yes" : "NO"}`);
  const hasRouterAnswer = j.some((s) => s.grade && "router_answer" in s.grade);
  const hasCommandKnown = j.some((s) => s.grade && "command_known" in s.grade);
  console.log(`    records router_answer (staleness detectable): ${hasRouterAnswer ? "yes" : "NO"}`);
  console.log(`    separates command parse from skill routing:   ${hasCommandKnown ? "yes" : "NO"}`);
  console.log("");
}