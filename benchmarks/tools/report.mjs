// Turn summary.json into the A/B report.
//
//   node report.mjs [path-to-summary.json]
//
// Reports both TOTAL prompt tokens and UNCACHED prompt tokens. They tell
// different stories: a client that re-sends a big stable prefix can look
// wasteful on the first number and fine on the second, because the provider
// discounts the cached part. Reporting only one of them is how a benchmark
// accidentally hides a 5x regression.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

// True only when THIS file is the entry point. `norm` below is the ONE normalised
// basis the two clients are reported on, and tools/summarize-runs.mjs imports it
// instead of keeping a second copy of the same rule (that duplication is exactly
// how the two clients came to be compared on unlike bases once already). An
// import of this module must not also print a report.
function isMain() {
  if (!process.argv[1]) return false;
  try {
    return fs.realpathSync(process.argv[1]) === fs.realpathSync(fileURLToPath(import.meta.url));
  } catch {
    return false;
  }
}

// The two clients do NOT report the same thing, and the first version of this
// report silently compared unlike quantities.
//
//   harness   prompt_tokens = the API's usage.prompt_tokens, i.e. the TOTAL for
//             that request, cached part included. cached_tokens is reported
//             separately.
//   opencode  step_finish.tokens.input is the request's prompt WITHOUT the
//             cached part. Proof: one step reported input=3,731 together with
//             cache.read=4,336, and cached cannot exceed total.
//
// So opencode's "prompt tokens" was already net of cache, and the previous
// "uncached = prompt - cached" line then subtracted the cache a SECOND time,
// understating opencode. Meanwhile the harness's figure still included cache,
// which overstated the gap against it.
//
// Both are normalised here:
//   total    = what the provider billed for the whole request
//   uncached = the part the provider charged at full rate

import { BENCH, RUNS } from "../paths.mjs";

const ok = (r) => r && !r.error;
const mean = (a) => (a.length ? a.reduce((x, y) => x + y, 0) / a.length : 0);
const pct = (n, d) => (d ? (100 * n) / d : 0);

// THE ONE NORMALISED BASIS both clients are reported on, imported by
// tools/summarize-runs.mjs rather than re-derived there. A second copy of this
// rule is precisely how the two clients came to be compared on unlike bases in
// the first place, so it lives in exactly one place.
export function norm(r) {
  // total and uncached, on the same basis for both clients.
  if (r.client === "opencode") {
    const uncached = r.prompt_tokens || 0;            // tokens.input excludes cache
    const total = uncached + (r.cached_tokens || 0); // + the cumulative cache.read
    return { total, uncached, cached: r.cached_tokens || 0 };
  }
  const total = r.prompt_tokens || 0;                 // includes the cached part
  const nearestCached = Math.min(total, r.cached_tokens || 0);
  return { total, uncached: Math.max(0, total - nearestCached), cached: nearestCached };
}

// Everything below the guard is CLI behaviour. Reading summary.json up here
// instead would make even an IMPORT of this module depend on whatever argv the
// importing process happens to have - which is how one `--self-test` flag
// turned into an attempt to open a file literally named "--self-test".
if (isMain()) {
  const file = process.argv[2] || path.join(RUNS, "summary.json");
  const rows = JSON.parse(fs.readFileSync(file, "utf8"));

  function agg(client, family) {
    const rs = rows.filter((r) => r.client === client && ok(r) && (!family || r.family === family));
    const errs = rows.filter((r) => r.client === client && r.error && (!family || r.family === family));
    const n = rs.map(norm);
    // Completion, same trap as prompt tokens: the harness's `completion_tokens` is
    // the provider's `usage.completion_tokens`, which INCLUDES reasoning. opencode
    // reports `tokens.output` and `tokens.reasoning` separately, and `total =
    // input + output + reasoning + cache.read`. So opencode's output has to have
    // its reasoning added back or it is understated by roughly half.
    const ct = rs.map((r) =>
      r.client === "opencode"
        ? (r.completion_tokens || 0) + (r.reasoning_tokens || 0)
        : r.completion_tokens || 0
    );
    const graded = rs.filter((r) => r.verdict);
    const passed = graded.filter((r) => r.verdict.pass);
    const cachedSum = n.reduce((a, b) => a + b.cached, 0);
    const totalSum = n.reduce((a, b) => a + b.total, 0);
    return {
      n: rs.length,
      errors: errs.length,
      graded: graded.length,
      passed: passed.length,
      pass_pct: pct(passed.length, graded.length),
      wall: mean(rs.map((r) => r.wall_secs || 0)),
      steps: mean(rs.map((r) => r.steps || 0)),
      tools: mean(rs.map((r) => r.tool_calls || 0)),
      perms: mean(rs.map((r) => r.permission_prompts || 0)),
      pt: mean(n.map((x) => x.total)),
      ct: mean(ct),
      cached: mean(n.map((x) => x.cached)),
      uncached: mean(n.map((x) => x.uncached)),
      cache_pct: pct(cachedSum, totalSum),
      ctx: mean(rs.map((r) => r.current_context_tokens || 0).filter((x) => x > 0)),
    };
  }

  const families = [...new Set(rows.map((r) => r.family).filter(Boolean))];
  // Family is not carried on the result; recover it from the task manifest.
  const TASKS = JSON.parse(fs.readFileSync(path.join(BENCH, "tasks.json"), "utf8"));
  const famOf = new Map(TASKS.map((t) => [t.id, t.family]));
  for (const r of rows) r.family = famOf.get(r.taskId) || "?";

  function row(label, a) {
    return [label.padEnd(16),
    String(a.n).padStart(3),
    (a.passed + "/" + a.graded).padStart(7),
    (a.pass_pct.toFixed(0) + "%").padStart(5),
    a.wall.toFixed(1).padStart(8),
    a.steps.toFixed(1).padStart(7),
    a.pt.toFixed(0).padStart(9),
    a.ct.toFixed(0).padStart(8),
    a.uncached.toFixed(0).padStart(9),
    (a.cache_pct.toFixed(0) + "%").padStart(6),
    ].join(" ");
  }

  const HDR = ["client", "n", "pass", "pass%", "wall(s)", "steps", "ptok", "ctok", "uncached", "cache%"].map((h, i) => h.padStart([0, 3, 7, 6, 8, 6, 9, 8, 9, 6][i])).join(" ");

  console.log("BENCHMARK: nemotron-3.5-super-vl-120b-a12b  (uncached = prompt - cached)");
  console.log(HDR);
  console.log("-".repeat(HDR.length));
  for (const c of ["harness", "opencode"]) {
    console.log(row(c, agg(c)));
  }
  for (const f of families) {
    console.log("");
    console.log("-- " + f + " --");
    console.log(HDR);
    for (const c of ["harness", "opencode"]) console.log(row("  " + c, agg(c, f)));
  }

  // ---- the A/B deltas that matter -------------------------------------------
  const H = agg("harness"), O = agg("opencode");
  function delta(name, h, o, unit, lowerIsBetter = true) {
    const d = o && h ? (h - o) : null;
    const sign = d == null ? "n/a" : (d >= 0 ? "+" : "") + d.toFixed(1);
    const rel = d == null || !o ? "n/a" : ((100 * (h - o)) / o).toFixed(0) + "%";
    console.log("  " + name.padEnd(28) + " harness=" + h.toFixed(1) + unit + "  opencode=" + o.toFixed(1) + unit +
      "  delta=" + sign + unit + "  (" + rel + " " + (lowerIsBetter ? "harness-higher" : "difference") + ")");
  }
  console.log("\n=== A/B (positive delta = harness uses more) ===");
  delta("wall seconds", H.wall, O.wall, "s");
  delta("steps", H.steps, O.steps, "");
  delta("tool calls", H.tools, O.tools, "");
  delta("prompt tokens", H.pt, O.pt, "");
  delta("completion tokens", H.ct, O.ct, "");
  delta("UNCACHED prompt tokens", H.uncached, O.uncached, "");
  console.log("  cache hit%            harness=" + H.cache_pct.toFixed(0) + "%  opencode=" + O.cache_pct.toFixed(0) + "%");
  console.log("  final context tokens  harness=" + H.ctx.toFixed(0) + "  opencode=n/a (not exposed)");

  // ---- per-task detail -------------------------------------------------------
  console.log("\n=== per task ===");
  const byTask = {};
  for (const r of rows) { (byTask[r.taskId] = byTask[r.taskId] || {})[r.client] = r; }
  for (const t of TASKS) {
    const a = byTask[t.id] || {};
    const h = a.harness || {}, o = a.opencode || {};
    const hp = h.verdict ? (h.verdict.pass ? "PASS" : "FAIL") : (h.error ? "ERR" : "-");
    const op = o.verdict ? (o.verdict.pass ? "PASS" : "FAIL") : (o.error ? "ERR" : "-");
    console.log("  " + t.id.padEnd(24) + t.family.padEnd(10) +
      "harness=" + hp.padEnd(5) + "(" + (h.prompt_tokens || 0) + "pt, " + (h.wall_secs || 0).toFixed(0) + "s)".padEnd(20) +
      "opencode=" + op.padEnd(5) + "(" + (o.prompt_tokens || 0) + "pt, " + (o.wall_secs || 0).toFixed(0) + "s)");
    if (h.verdict && !h.verdict.pass) console.log("      harness: " + h.verdict.why.slice(0, 160));
    if (o.verdict && !o.verdict.pass) console.log("      opencode: " + o.verdict.why.slice(0, 160));
    if (h.error) console.log("      harness ERR: " + String(h.error).slice(0, 160));
    if (o.error) console.log("      opencode ERR: " + String(o.error).slice(0, 160));
  }
}
