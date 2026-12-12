// Every run on disk, one table.
//
//   node summarize-runs.mjs                 # every result.json under target/bench/runs
//   node summarize-runs.mjs --json           # the same data, machine-readable
//   node summarize-runs.mjs --runs <dir>
//
// report.mjs reads summary.json, which the runner OVERWRITES at the end of every
// invocation - so after a one-task `--only he-0` run it holds one row and the
// other 36 runs are invisible even though their artifacts are still on disk. This
// tool walks the run directories instead, so the stored evidence is what gets
// aggregated, not whichever run happened to finish last.
//
// THE NUMBERS ARE NOT RE-DERIVED HERE. The two clients report prompt tokens on
// different bases - the harness's `prompt_tokens` is the API's total INCLUDING
// the cached prefix, opencode's `tokens.input` EXCLUDES it - and comparing them
// raw overstated the harness's cost and then, via "uncached = prompt - cached",
// understated opencode's. The normalisation therefore comes from `norm()` in
// report.mjs, imported, so there is exactly one copy of the rule. See
// docs/benchmark/README.md, "Known measurement traps".
//
// The harness-only columns (compactions, current/max context tokens) exist
// because opencode's event stream does not expose them; they are shown as "-"
// there rather than as a zero, which would read as "the harness compacted more"
// when the truth is "nobody measured it".
import fs from "node:fs";
import path from "node:path";
import { BENCH, RUNS } from "../paths.mjs";
import { norm } from "./report.mjs";

const argv = process.argv.slice(2);
const has = (f) => argv.includes("--" + f);
function arg(name, dflt) {
  const i = argv.indexOf("--" + name);
  return i >= 0 ? argv[i + 1] : dflt;
}

const USAGE = `summarize-runs.mjs - aggregate every run under target/bench/runs

  node summarize-runs.mjs [--runs <dir>] [--json]

Columns, for both clients:
  pass        PASS / FAIL / ERR / -
  wall        seconds the client's own run took
  steps       steps the client reported
  calls       tool calls
  ptok        prompt tokens, TOTAL (billed for the whole request)
  punc        prompt tokens UNCACHED (billed at full rate)
  cached      prompt tokens served from cache
  cache%      cached / total, on that same basis
  comp        compactions            (harness only; opencode does not report it)
  curctx      current context tokens (harness only)
  maxctx      context limit          (harness only)

Each task is printed as harness / opencode / delta rows, sorted by task. The
normalised token basis is imported from report.mjs's norm(), not re-derived.
`;

if (has("help") || has("h")) {
  console.log(USAGE);
  process.exit(0);
}

const RUNS_DIR = arg("runs", RUNS);
const CLIENTS = ["harness", "opencode"];

// ------------------------------------------------------------------ loading --
function compactionCount(runDir, result) {
  // The runner's result.json does not carry it, so count the harness's own
  // MemoryCompacted events from history.json - the same file the transcript
  // feedback step reads.
  if (typeof result.compactions === "number") return result.compactions;
  try {
    const h = JSON.parse(fs.readFileSync(path.join(runDir, "history.json"), "utf8"));
    if (Array.isArray(h)) return h.filter((e) => e && e.type === "MemoryCompacted").length;
  } catch {}
  return null;
}

function loadRuns(runsDir) {
  const rows = [];
  for (const client of CLIENTS) {
    const cd = path.join(runsDir, client);
    let tasks;
    try {
      tasks = fs.readdirSync(cd);
    } catch {
      continue;
    }
    for (const taskId of tasks) {
      const runDir = path.join(cd, taskId);
      if (!fs.statSync(runDir).isDirectory()) continue;
      const f = path.join(runDir, "result.json");
      if (!fs.existsSync(f)) continue;
      let result;
      try {
        result = JSON.parse(fs.readFileSync(f, "utf8"));
      } catch {
        continue;
      }
      const n = norm(result);
      const verdict = result.error
        ? "ERR"
        : result.verdict
        ? result.verdict.pass ? "PASS" : "FAIL"
        : "-";
      rows.push({
        client,
        taskId,
        runDir,
        verdict,
        error: result.error || null,
        why: result.verdict && result.verdict.pass ? null : result.verdict ? result.verdict.why : null,
        wall: result.wall_secs ?? null,
        steps: result.steps ?? null,
        calls: result.tool_calls ?? null,
        ptok: n.total,
        punc: n.uncached,
        cached: n.cached,
        cache_pct: n.total ? (100 * n.cached) / n.total : null,
        comp: compactionCount(runDir, result),
        curctx: result.current_context_tokens ?? null,
        maxctx: result.max_context_tokens ?? null,
      });
    }
  }
  return rows;
}

// ------------------------------------------------------------------- format --
const DASH = "-";
const group = (n) =>
  n == null ? DASH : String(Math.round(n)).replace(/\B(?=(\d{3})+(?!\d))/g, ",");
const num = (n, d = 1) => (n == null ? DASH : n.toFixed(d));
const sgn = (n, d = 1) =>
  n == null ? DASH : (n >= 0 ? "+" : "") + n.toFixed(d);
const sgnInt = (n) =>
  n == null ? DASH : (n >= 0 ? "+" : "") + String(Math.round(n)).replace(/\B(?=(\d{3})+(?!\d))/g, ",");

const COLS = [
  { k: "task", w: 22, t: "task" },
  { k: "client", w: 8, t: "client" },
  { k: "pass", w: 5, t: "pass" },
  { k: "wall", w: 8, t: "wall(s)" },
  { k: "steps", w: 6, t: "steps" },
  { k: "calls", w: 6, t: "calls" },
  { k: "ptok", w: 11, t: "ptok total" },
  { k: "punc", w: 11, t: "ptok uncached" },
  { k: "cached", w: 11, t: "cached" },
  { k: "cache", w: 7, t: "cache%" },
  { k: "comp", w: 5, t: "comp" },
  { k: "curctx", w: 11, t: "cur ctx" },
  { k: "maxctx", w: 11, t: "max ctx" },
];
const WIDTH = COLS.reduce((a, c) => a + c.w, 0) + COLS.length - 1;

function cell(col, v) {
  if (col.k === "task" || col.k === "client" || col.k === "pass") return String(v).padEnd(col.w);
  return String(v).padStart(col.w);
}
function line(vals) {
  return COLS.map((c, i) => cell(c, vals[c.k] ?? DASH)).join(" ");
}
function header() {
  return (
    COLS.map((c) => (c.k === "task" || c.k === "client" || c.k === "pass" ? c.t.padEnd(c.w) : c.t.padStart(c.w))).join(" ") +
    "\n" +
    "-".repeat(WIDTH)
  );
}

function rowFor(r) {
  return {
    task: r.taskId,
    client: r.client,
    pass: r.verdict,
    wall: num(r.wall),
    steps: r.steps == null ? DASH : String(r.steps),
    calls: r.calls == null ? DASH : String(r.calls),
    ptok: group(r.ptok),
    punc: group(r.punc),
    cached: group(r.cached),
    cache: r.cache_pct == null ? DASH : r.cache_pct.toFixed(1) + "%",
    comp: r.comp == null ? DASH : String(r.comp),
    curctx: group(r.curctx),
    maxctx: group(r.maxctx),
  };
}

function deltaRow(h, o) {
  const both = h && o;
  const d = (a, b) => (a == null || b == null ? null : a - b);
  // The per-task rows carry PASS/FAIL; the TOTAL rows carry "20/21". Comparing
  // those with "==" would be a lie, so the totals compare the pass COUNTS.
  const m = /^(\d+)\/(\d+)$/.exec(String(h && h.pass));
  const n = /^(\d+)\/(\d+)$/.exec(String(o && o.pass));
  const passCell = !both
    ? "n/a"
    : m && n
    ? sgnInt(Number(m[1]) - Number(n[1]))
    : h.verdict === o.verdict
    ? "=="
    : "H!=O";
  return {
    task: "delta",
    client: "",
    pass: passCell,
    wall: both ? sgn(d(h.wall, o.wall)) : DASH,
    steps: both ? sgnInt(d(h.steps, o.steps)) : DASH,
    calls: both ? sgnInt(d(h.calls, o.calls)) : DASH,
    ptok: both ? sgnInt(d(h.ptok, o.ptok)) : DASH,
    punc: both ? sgnInt(d(h.punc, o.punc)) : DASH,
    cached: both ? sgnInt(d(h.cached, o.cached)) : DASH,
    cache: both && h.cache_pct != null && o.cache_pct != null
      ? sgn(h.cache_pct - o.cache_pct) + "pp"
      : DASH,
    comp: DASH,
    curctx: DASH,
    maxctx: DASH,
  };
}

function totalsRow(client, rows) {
  const rs = rows.filter((r) => r.client === client);
  const sum = (f) => {
    const v = rs.map(f).filter((x) => x != null);
    return v.length ? v.reduce((a, b) => a + b, 0) : null;
  };
  const mean = (f) => {
    const v = rs.map(f).filter((x) => x != null);
    return v.length ? v.reduce((a, b) => a + b, 0) / v.length : null;
  };
  const max = (f) => {
    const v = rs.map(f).filter((x) => x != null);
    return v.length ? Math.max(...v) : null;
  };
  const graded = rs.filter((r) => r.verdict === "PASS" || r.verdict === "FAIL");
  const passed = graded.filter((r) => r.verdict === "PASS");
  const ptot = sum((r) => r.ptok);
  const cached = sum((r) => r.cached);
  const cachePct = ptot && cached != null ? (100 * cached) / ptot : null;
  return {
    task: "TOTAL",
    client,
    pass: graded.length ? passed.length + "/" + graded.length : DASH,
    passed: passed.length,
    graded: graded.length,
    wall: sum((r) => r.wall),
    steps: sum((r) => r.steps),
    calls: sum((r) => r.calls),
    ptok: ptot,
    punc: sum((r) => r.punc),
    cached: cached,
    cache: cachePct,
    cache_pct: cachePct,
    comp: sum((r) => r.comp),
    curctx: mean((r) => r.curctx),
    // A mean context LIMIT is not a quantity; the largest observed one is.
    maxctx: max((r) => r.maxctx),
    wallMean: mean((r) => r.wall),
  };
}

function totalsLine(t) {
  const v = rowFor({ ...t, taskId: t.task, client: t.client, verdict: t.pass });
  v.wall = num(t.wall);
  v.pass = t.pass;
  v.cache = t.cache == null ? DASH : t.cache.toFixed(1) + "%";
  return line(v);
}

// --------------------------------------------------------------------- main --
const rows = loadRuns(RUNS_DIR);
if (!rows.length) {
  console.log("no result.json under " + RUNS_DIR);
  process.exit(1);
}

// Task order: the manifest first (so the A/B reads in task order), then any run
// directory not in the manifest, alphabetically.
let order = [];
try {
  const T = JSON.parse(fs.readFileSync(path.join(BENCH, "tasks.json"), "utf8"));
  order = T.map((t) => t.id);
} catch {}
const taskIds = [...new Set(rows.map((r) => r.taskId))].sort();
for (const t of taskIds) if (!order.includes(t)) order.push(t);

const byTask = {};
for (const r of rows) (byTask[r.taskId] = byTask[r.taskId] || {})[r.client] = r;

console.log("every run under " + RUNS_DIR + ": " + rows.length + " results (" +
  rows.filter((r) => r.client === "harness").length + " harness, " +
  rows.filter((r) => r.client === "opencode").length + " opencode)");
console.log("token basis imported from report.mjs norm(): total = billed for the whole request,");
console.log("uncached = billed at full rate. comp/curctx/maxctx are harness-only.\n");
console.log(header());
console.log("(per task: harness / opencode / delta. delta row: == same verdict, H!=O different,");
console.log(" signed numbers are harness - opencode, pp = percentage points.)");

const perTaskOut = [];
for (const t of order) {
  const h = byTask[t] && byTask[t].harness;
  const o = byTask[t] && byTask[t].opencode;
  if (!h && !o) continue;
  if (h) console.log(line(rowFor({ ...h, taskId: t, client: "harness" })));
  if (o) console.log(line(rowFor({ ...o, taskId: t, client: "opencode" })));
  if (h && o) console.log(line(deltaRow(h, o)));
  perTaskOut.push({ task: t, h, o });
}

console.log("");
console.log(header());
const HT = totalsRow("harness", rows);
const OT = totalsRow("opencode", rows);
console.log(totalsLine(HT));
console.log(totalsLine(OT));
console.log(line(deltaRow(HT, OT)));

// The failure list, because a table of numbers hides why a task failed, and the
// A/B's whole point is knowing which side failed and how.
const failures = rows.filter((r) => r.verdict === "FAIL" || r.verdict === "ERR");
console.log("\nfailures (" + failures.length + "):");
if (!failures.length) console.log("  none");
for (const f of failures) {
  console.log("  " + f.taskId.padEnd(24) + f.client.padEnd(9) + f.verdict + "  " +
    (f.error || f.why || "(no reason recorded)").slice(0, 160));
}

const harnessOnly = taskIds.filter((t) => byTask[t] && byTask[t].harness && !byTask[t].opencode);
const opencodeOnly = taskIds.filter((t) => byTask[t] && byTask[t].opencode && !byTask[t].harness);
if (harnessOnly.length || opencodeOnly.length) {
  console.log("\ncoverage:");
  if (harnessOnly.length) console.log("  harness only (" + harnessOnly.length + "): " + harnessOnly.join(", "));
  if (opencodeOnly.length) console.log("  opencode only (" + opencodeOnly.length + "): " + opencodeOnly.join(", "));
}

console.log("\nnote: the TOTAL row SUMS wall/steps/calls/tokens/compactions, MEANS curctx and takes");
console.log("      the largest maxctx (a context limit summed across tasks is not a quantity).");
console.log("      pass counts are over runs that were actually graded, so they are not");
console.log("      comparable while coverage differs - see the coverage list above.");

if (has("json")) {
  const out = {
    runs_dir: RUNS_DIR,
    generated_at: new Date().toISOString(),
    basis: "norm() from benchmarks/tools/report.mjs",
    rows: rows.map((r) => ({
      task: r.taskId,
      client: r.client,
      verdict: r.verdict,
      error: r.error,
      why: r.why,
      wall_secs: r.wall,
      steps: r.steps,
      tool_calls: r.calls,
      prompt_tokens_total: r.ptok,
      prompt_tokens_uncached: r.punc,
      cached_tokens: r.cached,
      cache_hit_pct: r.cache_pct,
      compactions: r.comp,
      current_context_tokens: r.curctx,
      max_context_tokens: r.maxctx,
    })),
    totals: {
      harness: HT, opencode: OT,
    },
  };
  fs.writeFileSync(path.join(RUNS_DIR, "aggregate.json"), JSON.stringify(out, null, 2), "utf8");
  console.log("\nwrote " + path.join(RUNS_DIR, "aggregate.json"));
}