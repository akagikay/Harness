// MEASURE how many compaction events a task forces, without running it.
//
//   node benchmarks/tools/sim-compaction.mjs                       # the manifests below
//   node benchmarks/tools/sim-compaction.mjs longhor-deepread-50  # one task
//   node benchmarks/tools/sim-compaction.mjs --schema 7140 --system-tokens 2000
//
// Unlike estimate-context.mjs (which answers "does the conversation REACH the
// trigger?" on the no-compaction path), this replays the real compaction
// algorithm from src/engine/context.rs on every push, so it answers the question
// the long-horizon set is actually about: HOW MANY TIMES does compaction fire
// before the task ends?
//
// It reads the same shapes the runner does: tasks from a manifest, workspace
// bytes from the matching fixtures file. Files whose text parses as JSON are
// REJECTED with a loud note, because this sim's one approximation (see
// lib-context-sim.mjs) is the JSON-aware prune path, and a silent wrong number
// is worse than a refusal.
import fs from "node:fs";
import path from "node:path";
import { BENCH } from "../paths.mjs";
import { SimContext, sys, user, asst, tool, readCall, truncateToolOutput, isWorkingMemoryMsg } from "./lib-context-sim.mjs";

const argv = process.argv.slice(2);
function arg(name, dflt) {
  const i = argv.indexOf("--" + name);
  return i >= 0 ? Number(argv[i + 1]) : dflt;
}

const MANIFESTS = [
  { tasks: path.join(BENCH, "tasks.json"), fixtures: path.join(BENCH, "fixtures.json") },
  { tasks: path.join(BENCH, "tasks-longhorizon.json"), fixtures: path.join(BENCH, "fixtures-longhorizon.json") },
];

const SCHEMA_TOKENS = arg("schema", 7140);
const SYSTEM_TOKENS = arg("system-tokens", 0);
const MAX_TOOL_OUTPUT_BYTES = arg("max-tool-output-bytes", 16 * 1024);
const MAX_CONTEXT_TOKENS = arg("max-context-tokens", 262144);
const BATCH = Math.max(1, arg("batch", 1));
const only = argv.filter((a) => !a.startsWith("--") && !argv[argv.indexOf(a) - 1]?.startsWith("--"));

// A stand-in for the real system prompt: SYSTEM_TOKENS of the same weighting the
// estimator uses, so the conversation-only default stays comparable with
// estimate-context.mjs.
function systemStub() {
  const target = Math.floor((SYSTEM_TOKENS - 6) * 7 / 2);
  return "s".repeat(Math.max(0, target));
}

const rows = [];
let rejected = 0;
let rejectedNewManifest = 0;
let deepTasks = 0;
let deepUnder50 = 0;
let considered = 0;

for (const m of MANIFESTS) {
  const isNewManifest = path.basename(m.tasks) === "tasks-longhorizon.json";
  if (!fs.existsSync(m.tasks) || !fs.existsSync(m.fixtures)) continue;
  const TASKS = JSON.parse(fs.readFileSync(m.tasks, "utf8"));
  const FIX = JSON.parse(fs.readFileSync(m.fixtures, "utf8"));
  for (const t of TASKS) {
    if (only.length && !only.includes(t.id)) continue;
    const fx = FIX[t.id];
    if (!fx) continue;
    considered++;
    const files = Object.entries(fx.files || {}).filter(([, c]) => typeof c === "string" && c.length > 0);
    if (!files.length) continue;

    let jsonLike = 0;
    for (const [, c] of files) {
      const s = c.trim();
      if ((s.startsWith("{") && s.endsWith("}")) || (s.startsWith("[") && s.endsWith("]"))) {
        try {
          JSON.parse(s);
          jsonLike++;
        } catch {
          /* not JSON after all */
        }
      }
    }
    if (jsonLike) {
      console.log(
        t.id.padEnd(24) + " SKIPPED: " + jsonLike + " fixture file(s) parse as JSON; the JSON-aware prune path is not ported (lib-context-sim.mjs approximation 2). Rewrite them as prose.",
      );
      rejected++;
      if (isNewManifest) rejectedNewManifest++;
      continue;
    }

    const ctx = new SimContext(MAX_TOOL_OUTPUT_BYTES, { max_context_tokens: MAX_CONTEXT_TOKENS }, SCHEMA_TOKENS);
    if (SYSTEM_TOKENS > 0) ctx.push(sys(systemStub()));
    const prompt = t.prompt || "";
    ctx.push(user(prompt));

    let bytes = 0;
    let truncated = 0;
    let firstCompactionAt = null;
    let readIdx = 0;
    let pending = null;
    for (const [name, content] of files) {
      readIdx++;
      bytes += Buffer.byteLength(content, "utf8");
      const callId = "call_" + readIdx;
      // --batch N models a turn that issues N read_file calls at once: one
      // assistant message carrying N calls, then N results.
      if (BATCH <= 1) ctx.push(asst(null, null, [readCall(callId, name)]));
      else {
        if (!pending) pending = [];
        pending.push(readCall(callId, name));
        if (pending.length === BATCH || readIdx === files.length) {
          ctx.push(asst(null, null, pending));
          pending = null;
        }
      }
      const raw = truncateToolOutput(content, MAX_TOOL_OUTPUT_BYTES);
      if (raw !== content) truncated++;
      const before = ctx.compactions_count;
      ctx.push(tool(callId, raw));
      if (ctx.compactions_count > before && firstCompactionAt === null) firstCompactionAt = readIdx;
    }

    // Only the dedicated long-horizon manifest is HELD to the 50-compaction bar;
    // the original 21 tasks are reported informationally (the five longhor ones
    // there measure 0-1 compaction each, which is exactly why this set exists).
    const isDeep = path.basename(m.tasks) === "tasks-longhorizon.json";
    if (isDeep) {
      deepTasks++;
      if (ctx.compactions_count < 50) deepUnder50++;
    }
    rows.push({
      id: t.id,
      files: files.length,
      bytes,
      truncated,
      compactions: ctx.compactions_count,
      tokens: ctx.estimateTokens(),
      msgs: ctx.messages.length,
      firstCompactionAt,
      folded: ctx.reports.reduce((a, r) => a + r.messages_folded, 0),
      pruned: ctx.reports.reduce((a, r) => a + r.pruned_outputs, 0),
      reclaimed: ctx.reports.reduce((a, r) => a + r.before_tokens - r.after_tokens, 0),
    });
  }
}

const W = (s, n) => String(s).padStart(n);
// A selector that matches nothing is a typo or a task from another manifest,
// not a clean run: exiting 0 with an empty table would read as "all good".
// `considered`, not `rows`: a matched-but-skipped task already said why.
if (only.length && considered === 0) {
  console.error("no task matched: " + only.join(", "));
  process.exit(2);
}
for (const r of rows) {
  console.log(
    r.id.padEnd(26) +
      " files=" + W(r.files, 4) +
      " bytes=" + W(r.bytes.toLocaleString("en-US"), 12) +
      " trunc=" + W(r.truncated, 3) +
      " COMPACTIONS=" + W(r.compactions, 4) +
      " folded=" + W(r.folded, 5) +
      " pruned=" + W(r.pruned, 5) +
      " reclaimed=" + W(r.reclaimed.toLocaleString("en-US"), 12) +
      " end_tokens=" + W(r.tokens.toLocaleString("en-US"), 9) +
      " live_msgs=" + W(r.msgs, 4) +
      (r.firstCompactionAt ? "  first=" + r.firstCompactionAt : ""),
  );
}
console.log(
  "\nschema=" + SCHEMA_TOKENS + " system=" + SYSTEM_TOKENS + " max_tool_output_bytes=" + MAX_TOOL_OUTPUT_BYTES + " max_context_tokens=" + MAX_CONTEXT_TOKENS,
);
if (rejected) {
  console.error(
    "\n" + rejected + " task(s) skipped (JSON fixtures): the JSON-aware prune path is not ported (lib-context-sim.mjs approximation 2). Informational unless the task is in tasks-longhorizon.json, where it is a hard error.",
  );
  if (rejectedNewManifest) process.exitCode = 2;
}
if (deepTasks) {
  console.log("long-horizon tasks simulated: " + deepTasks + ", under 50 compactions: " + deepUnder50);
  if (deepUnder50) process.exitCode = 1;
}