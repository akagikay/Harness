// Estimate whether a task grows the harness conversation past the compaction
// trigger, WITHOUT running it. The longhor family exists to make compaction
// fire, and compaction fires on an ESTIMATE, so the estimate can be computed
// here from fixtures.json before any model is called.
//
// It mirrors src/engine/context.rs (read-only mirror - if that file changes,
// this file is stale):
//   - estimate_message_tokens: weighted units (chars for ASCII, (chars+bytes)/2
//     otherwise) x 2 / 7, ceiled, + 6 per message, tool_calls serialised as JSON
//   - truncate_tool_output: every tool result is capped at max_tool_output_bytes
//     (16 KB by default), head half + notice + tail half
//   - trigger: max_context_tokens x auto_compact_threshold_pct (78) / 100,
//     evaluated against conversation + tool-schema tokens
//
// What it does NOT model: the API's real tokenizer (the estimate is ~3.5
// chars/token by design), compaction firing mid-run (this simulates the
// no-compaction growth path, which is exactly the question: does the
// conversation REACH the trigger before the task ends?), and the system prompt
// (pass --system-tokens N to include it; default 0 reports conversation-only).
//
// Usage:
//   node benchmarks/tools/estimate-context.mjs               # all longhor tasks
//   node benchmarks/tools/estimate-context.mjs longhor-deepread-50
//   node benchmarks/tools/estimate-context.mjs --system-tokens 2000
import fs from "node:fs";
import path from "node:path";
import { BENCH } from "../paths.mjs";

const argv = process.argv.slice(2);
function arg(name, dflt) {
  const i = argv.indexOf("--" + name);
  return i >= 0 ? Number(argv[i + 1]) : dflt;
}

const TASKS = JSON.parse(fs.readFileSync(path.join(BENCH, "tasks.json"), "utf8"));
const FIX = JSON.parse(fs.readFileSync(path.join(BENCH, "fixtures.json"), "utf8"));

const MAX_TOOL_OUTPUT_BYTES = 16 * 1024; // config.rs default_max memory config
const TRIGGER_PCT = 78; // config.rs auto_compact_threshold_pct
const MAX_CONTEXT_TOKENS = 262144;
const SCHEMA_EXTRA_TOKENS = arg("schema", 7140); // trimmed tool schemas, README measurement
const SYSTEM_TOKENS = arg("system-tokens", 0);

const only = argv.filter((a) => !a.startsWith("--") && !argv[argv.indexOf(a) - 1]?.startsWith("--"));

// --- mirrors of context.rs -------------------------------------------------
function weightedUnits(s) {
  const bytes = Buffer.byteLength(s, "utf8");
  if (bytes === 0) return 0;
  const chars = [...s].length;
  if (bytes === chars) return chars;
  return Math.ceil((chars + bytes) / 2);
}
function msgTokens(role, content, extra) {
  let units = weightedUnits(role);
  if (content) units += weightedUnits(content);
  if (extra) units += weightedUnits(extra);
  return Math.ceil((units * 2) / 7) + 6;
}
function truncateToolOutput(raw) {
  const limit = Math.max(MAX_TOOL_OUTPUT_BYTES, 64);
  if (raw.length <= limit) return raw;
  const half = Math.max(Math.floor(limit / 2), 1);
  const head = raw.slice(0, half);
  const tail = raw.slice(raw.length - half);
  return head + "\n\n[... Harness notice: " + (raw.length - head.length - tail.length) + " bytes truncated ...]\n\n" + tail;
}

const trigger = Math.floor((MAX_CONTEXT_TOKENS * TRIGGER_PCT) / 100);
const convBudget = trigger - SCHEMA_EXTRA_TOKENS - SYSTEM_TOKENS;

let bad = 0;
let matched = 0;
for (const t of TASKS) {
  if (only.length && !only.includes(t.id)) continue;
  const fx = FIX[t.id];
  if (!fx) continue;
  matched++;
  // Simulate the intended loop: one assistant tool-call message + one tool
  // result per fixture file the prompt tells the agent to read individually.
  const files = Object.entries(fx.files || {}).filter(([, c]) => typeof c === "string" && c.length > 0);
  let conv = 0;
  let truncatedFiles = 0;
  let triggerRound = null;
  let round = 0;
  for (const [name, content] of files) {
    round++;
    if (Buffer.byteLength(content, "utf8") > MAX_TOOL_OUTPUT_BYTES) truncatedFiles++;
    const args = JSON.stringify({ path: name });
    conv += msgTokens("assistant", null, JSON.stringify([{ id: "call_" + round, type: "function", function: { name: "read_file", arguments: args } }]));
    conv += msgTokens("tool", truncateToolOutput(content), "call_" + round);
    if (triggerRound === null && conv >= convBudget) triggerRound = round;
  }
  const total = conv + SYSTEM_TOKENS + SCHEMA_EXTRA_TOKENS;
  const sizes = files.map(([, c]) => Buffer.byteLength(c, "utf8"));
  const min = sizes.length ? Math.min(...sizes) : 0;
  const max = sizes.length ? Math.max(...sizes) : 0;
  const fires = triggerRound !== null;
  if (t.family === "longhor" && t.id.startsWith("longhor-deep") && !fires) bad++;
  console.log(
    t.id.padEnd(22) +
      " files=" + String(files.length).padStart(3) +
      " size=" + String(min).padStart(6) + ".." + String(max).padStart(6) + "B" +
      (truncatedFiles ? "  !! " + truncatedFiles + " file(s) OVER the 16KB cap (read would truncate)" : "") +
      "  conv_est=" + String(conv).padStart(7) +
      "  trigger=" + trigger +
      (fires ? "  FIRES at read " + triggerRound + "/" + round + " (margin " + (conv - convBudget) + ")" : "  never fires"),
  );
}
if (bad) {
  console.error("\n" + bad + " depth task(s) would NOT trip the compaction trigger - resizes needed");
  process.exit(1);
}
// A selector that matches nothing is a typo or a task from the other manifest,
// not a clean run: exiting 0 with no output would read as "nothing to fix".
if (only.length && matched === 0) {
  console.error("no task matched: " + only.join(", "));
  process.exit(2);
}
console.log("\nconv_budget = trigger(" + trigger + ") - schema(" + SCHEMA_EXTRA_TOKENS + ") - system(" + SYSTEM_TOKENS + ") = " + convBudget);