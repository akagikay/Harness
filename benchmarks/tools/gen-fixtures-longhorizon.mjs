// Generate the workspace fixtures AND the expected answers for the ten
// long-horizon tasks in benchmarks/tasks-longhorizon.json.
//
// Deterministic: a seeded PRNG, so the harness run and the opencode run get
// byte-identical inputs. Same contract as gen-fixtures.mjs.
//
//   node benchmarks/tools/gen-fixtures-longhorizon.mjs           # write fixtures-longhorizon.json
//   node benchmarks/tools/gen-fixtures-longhorizon.mjs --check   # verify only, write nothing
//
// The sizing rule these fixtures are built to, measured by sim-compaction.mjs:
//
//   * EVERY file is sized just under the harness's tier-2 prune limit
//     (prune_tool_outputs_over_bytes = 2048 bytes). A tool result over that
//     limit is pruned to head+tail on its first compaction, which COLLAPSES the
//     conversation instead of folding it - a task whose reads get pruned
//     compacts once or twice, not fifty times. A read of <=2047 bytes is never
//     pruned, so every read stays live until the fold path reclaims it.
//   * ONE read per turn. The recent window (preserve_recent_messages = 8, with
//     the pair-safe rewind) exempts an in-flight batch from pruning AND folding,
//     and each fold then overshoots far below the trigger, so a batched read
//     loop compacts every ~23 reads instead of every ~2 (measured: 420 reads of
//     2,040 bytes = 107 compactions one-at-a-time, 14 compactions eight-at-a-
//     time). Every prompt below therefore says "one file at a time" on purpose.
//   * 2,040 bytes ASCII ~= 628 estimated tokens per (assistant call + tool
//     result) pair. trigger = floor(262144 * 78 / 100) = 204,472; minus the
//     7,140-token tool schema the budget is 197,332, so the first compaction
//     lands at read ~312 and one more follows every ~2 reads after that.
import fs from "node:fs";
import path from "node:path";
import { BENCH } from "../paths.mjs";
import { SimContext, sys, user, asst, tool, readCall, truncateToolOutput } from "./lib-context-sim.mjs";

const TASKS_FILE = path.join(BENCH, "tasks-longhorizon.json");
const OUT = path.join(BENCH, "fixtures-longhorizon.json");
const CHECK_ONLY = process.argv.includes("--check");
const FILL_TASKS = process.argv.includes("--fill-tasks");

const TASKS = JSON.parse(fs.readFileSync(TASKS_FILE, "utf8"));

// The estimator's constants, so the arithmetic below is the runtime's, not ours.
const MAX_CONTEXT_TOKENS = 262144; // the 256k window the benchmark measures at
const TRIGGER_PCT = 78; // MemoryConfig::auto_compact_threshold_pct
const SCHEMA_TOKENS = 7140; // the trimmed tool array, measured in docs/benchmark/README.md
const TRIGGER_TOKENS = Math.floor((MAX_CONTEXT_TOKENS * TRIGGER_PCT) / 100);
const CONV_BUDGET = TRIGGER_TOKENS - SCHEMA_TOKENS;

// A tiny seeded PRNG so the corpus is reproducible across processes. Same
// implementation as gen-fixtures.mjs, so both generators agree on "seed N".
function mulberry32(seed) {
  let a = seed >>> 0;
  return function () {
    a |= 0;
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t) ^ t) | 0;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const WORDS = "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november oscar papa quebec romeo sierra tango uniform victor whiskey xray yankee zulu".split(" ");

function sentence(r, n) {
  const out = [];
  for (let i = 0; i < n; i++) out.push(WORDS[Math.floor(r() * WORDS.length)]);
  return out.join(" ");
}

const blen = (s) => Buffer.byteLength(s, "utf8");
const PRUNE_LIMIT = 2048; // MemoryConfig::prune_tool_outputs_over_bytes
const TARGET_BYTES = 2040; // strictly inside the limit, so NEVER pruned
const MAX_FILE_BYTES = PRUNE_LIMIT - 1;

/**
 * One fixture file: prose filler of ~TARGET_BYTES bytes with the payload lines
 * spliced in at seeded slots, so the payload is never at a predictable offset
 * (every prompt forbids skimming for exactly that reason).
 */
function buildFile(r, header, payloadLines, minIdx = 6) {
  const fillers = [];
  while (blen([header, ...fillers].join("\n")) < TARGET_BYTES) {
    fillers.push(sentence(r, 16 + Math.floor(r() * 6)));
    if (fillers.length > 600) throw new Error("filler loop runaway");
  }
  // Payload slots stop five lines short of the end, so the line a size trim
  // shortens is ALWAYS prose and a payload can never be cut in half.
  const lastSlot = Math.max(minIdx + 1, fillers.length - 6);
  const span = Math.max(1, lastSlot - minIdx);
  const want = Math.min(payloadLines.length, span);
  const slots = new Set();
  while (slots.size < want) slots.add(minIdx + Math.floor(r() * span));
  const ordered = [...slots].sort((a, b) => a - b);
  const lines = [header];
  let pi = 0;
  for (let i = 0; i < fillers.length; i++) {
    if (ordered.length && ordered[0] === i) {
      ordered.shift();
      lines.push(payloadLines[pi++]);
    }
    lines.push(fillers[i]);
  }
  let body = lines.join("\n") + "\n";
  if (blen(body) > MAX_FILE_BYTES) {
    // Shorten the trailing filler line (never a payload: the five-line guard
    // above keeps payloads well inside the file) to land just under the prune
    // limit. When the final line is itself short, popping it makes no progress,
    // so pop again until there is real room.
    let room = MAX_FILE_BYTES - blen(lines.slice(0, -1).join("\n") + "\n") - 1;
    while (room < 32 && lines.length > payloadLines.length + 6) {
      lines.pop();
      room = MAX_FILE_BYTES - blen(lines.slice(0, -1).join("\n") + "\n") - 1;
    }
    const last = lines.pop();
    body = lines.join("\n") + "\n" + last.slice(0, Math.max(0, room)) + "\n";
  }
  if (blen(body) > MAX_FILE_BYTES) throw new Error("file is " + blen(body) + " bytes, over the prune limit");
  if (blen(body) < MAX_FILE_BYTES - 200) throw new Error("file is " + blen(body) + " bytes, unexpectedly small");
  // Every payload line must survive the trim: a payload cut in half would make
  // the task unanswerable, and the fixtures are the oracle.
  for (const p of payloadLines) {
    if (!body.includes(p)) throw new Error("payload line was trimmed away: " + JSON.stringify(p));
  }
  return body;
}

const fixtures = {};
const problems = [];

for (const t of TASKS) {
  const spec = t.fixture_spec;
  if (!spec) {
    problems.push(t.id + ": no fixture_spec");
    continue;
  }
  const r = mulberry32(spec.seed);
  const files = {};
  let expect;

  switch (spec.payload) {
    case "marker": {
      const markers = [];
      const seen = new Set();
      for (let i = 0; i < spec.count; i++) {
        let m;
        do {
          m = "MKRD-" + String(10000 + Math.floor(r() * 89999));
        } while (seen.has(m));
        seen.add(m);
        markers.push(m);
        files[spec.dir + "/probe_" + String(i).padStart(3, "0") + ".txt"] = buildFile(
          r,
          "# survey probe " + String(i).padStart(3, "0") + " - field notes",
          [m],
        );
      }
      expect = markers.slice().sort().join("\n");
      break;
    }
    case "amount": {
      let grand = 0;
      for (let i = 0; i < spec.count; i++) {
        const amts = [];
        for (let k = 0; k < 3; k++) {
          const cents = 250 + Math.floor(r() * 49750);
          amts.push("AMT T" + i + "-" + k + " " + cents);
          grand += cents;
        }
        files[spec.dir + "/tome_" + String(i).padStart(3, "0") + ".txt"] = buildFile(
          r,
          "# ledger tome " + String(i).padStart(3, "0"),
          amts,
        );
      }
      expect = String(grand);
      break;
    }
    case "region": {
      const regions = ["north", "south", "east", "west", "central"];
      const totals = {};
      for (let i = 0; i < spec.count; i++) {
        const lines = [];
        for (let k = 0; k < 4; k++) {
          const region = regions[Math.floor(r() * regions.length)];
          const cents = 500 + Math.floor(r() * 49500);
          lines.push("TXN " + (7000 + i * 4 + k) + " " + region + " " + cents);
          totals[region] = (totals[region] || 0) + cents;
        }
        files[spec.dir + "/day_" + String(i).padStart(3, "0") + ".txt"] = buildFile(
          r,
          "# closing ledger day " + String(i).padStart(3, "0"),
          lines,
        );
      }
      expect = Object.keys(totals).sort().map((x) => x + "=" + totals[x]).join("\n");
      break;
    }
    case "district": {
      const districts = ["northgate", "saltmere", "eastwick", "harborough", "westleigh", "redcliff", "stonebrook", "millend", "foggybottom", "cranemouth"];
      const sums = {};
      for (let i = 0; i < spec.count; i++) {
        const district = districts[Math.floor(r() * districts.length)];
        const population = 400 + Math.floor(r() * 9600);
        sums[district] = (sums[district] || 0) + population;
        files[spec.dir + "/rec_" + String(i).padStart(3, "0") + ".txt"] = buildFile(
          r,
          "# census return " + String(i).padStart(3, "0"),
          ["DISTRICT " + district, "POPULATION " + population],
        );
      }
      const sorted = {};
      for (const d of Object.keys(sums).sort()) sorted[d] = sums[d];
      expect = JSON.stringify(sorted);
      break;
    }
    case "chain": {
      const n = spec.count;
      const order = [];
      for (let i = 0; i < n; i++) order.push(i);
      for (let i = n - 1; i > 0; i--) {
        const j = Math.floor(r() * (i + 1));
        const tmp = order[i];
        order[i] = order[j];
        order[j] = tmp;
      }
      const nodeFile = (k) => "node_" + String(k).padStart(3, "0") + ".txt";
      const values = [];
      for (let pos = 0; pos < n; pos++) {
        const k = order[pos];
        const token = "TOK-" + String(10000 + Math.floor(r() * 89999));
        values.push(token);
        const next = pos === n - 1 ? "END" : nodeFile(order[pos + 1]);
        files[spec.dir + "/" + nodeFile(k)] = buildFile(
          r,
          "# courier record " + String(k).padStart(3, "0"),
          ["VALUE: " + token, "NEXT: " + next],
        );
      }
      files[spec.dir + "/start.txt"] = "NEXT: " + nodeFile(order[0]) + "\n";
      expect = values.join("\n");
      break;
    }
    case "max": {
      let best = -1;
      let bestFile = "";
      for (let i = 0; i < spec.count; i++) {
        const value = 1000 + Math.floor(r() * 899999);
        if (value > best) {
          best = value;
          bestFile = spec.dir + "/peak_" + String(i).padStart(3, "0") + ".txt";
        }
        files[spec.dir + "/peak_" + String(i).padStart(3, "0") + ".txt"] = buildFile(
          r,
          "# gauge reading " + String(i).padStart(3, "0"),
          ["PEAK " + value],
        );
      }
      expect = "MAX=" + best + "\nFILE=" + bestFile;
      break;
    }
    case "gap": {
      const gap = Math.floor(r() * spec.count);
      for (let i = 0; i < spec.count; i++) {
        const payload = i === gap ? ["# this sheet carries no sweep tag"] : ["SWEEP " + String(1000 + Math.floor(r() * 8999))];
        files[spec.dir + "/sheet_" + String(i).padStart(3, "0") + ".txt"] = buildFile(
          r,
          "# inspection sheet " + String(i).padStart(3, "0"),
          payload,
        );
      }
      expect = spec.dir + "/sheet_" + String(gap).padStart(3, "0") + ".txt";
      break;
    }
    case "checksum": {
      let sum = 0;
      for (let i = 0; i < spec.count; i++) {
        const seq = 1 + Math.floor(r() * 9999);
        const value = 100 + Math.floor(r() * 8999);
        sum += seq * value;
        files[spec.dir + "/tile_" + String(i).padStart(3, "0") + ".txt"] = buildFile(
          r,
          "# checksum tile " + String(i).padStart(3, "0"),
          ["SEQ " + seq, "VAL " + value],
        );
      }
      expect = String(sum);
      break;
    }
    case "seqorder": {
      const rows = [];
      for (let i = 0; i < spec.count; i++) {
        const seq = 1 + Math.floor(r() * 999999);
        const token = "RANK-" + String(10000 + Math.floor(r() * 89999));
        rows.push({ seq, token });
        files[spec.dir + "/rank_" + String(i).padStart(3, "0") + ".txt"] = buildFile(
          r,
          "# rank slip " + String(i).padStart(3, "0"),
          ["ORDER " + seq, "SLIP " + token],
        );
      }
      rows.sort((a, b) => a.seq - b.seq);
      expect = rows.map((x) => x.token).join("\n");
      break;
    }
    case "negcount": {
      let neg = 0;
      for (let i = 0; i < spec.count; i++) {
        const lines = [];
        const hits = Math.floor(r() * 3);
        for (let k = 0; k < hits; k++) {
          lines.push("NEGATIVE " + (100 + Math.floor(r() * 899)));
          neg++;
        }
        files[spec.dir + "/audit_" + String(i).padStart(3, "0") + ".txt"] = buildFile(
          r,
          "# audit trail " + String(i).padStart(3, "0"),
          lines.length ? lines : ["POSITIVE 1"],
        );
      }
      expect = String(neg);
      break;
    }
    default:
      problems.push(t.id + ": unknown payload kind " + spec.payload);
      continue;
  }

  // The invariant the whole long-horizon set rests on: no tool result may exceed
  // the tier-2 prune limit, or compaction prunes instead of folds and the count
  // collapses.
  for (const [name, content] of Object.entries(files)) {
    const bytes = blen(content);
    if (bytes > MAX_FILE_BYTES) problems.push(t.id + "/" + name + " is " + bytes + " bytes, over the prune limit");
    // start.txt is the chain's entry pointer and is deliberately tiny.
    if (bytes < 1024 && !name.endsWith("/start.txt")) problems.push(t.id + "/" + name + " is " + bytes + " bytes, too small to matter");
  }
  // `known_good` is only checked once the task declares it as a real string;
  // null means "not authored yet", so the generator is free to fill it in.
  if (typeof t.known_good === "string" && t.known_good !== expect) {
    problems.push(
      t.id + ": known_good drift - declared " + JSON.stringify(String(t.known_good).slice(0, 40)) +
        " but regenerated " + JSON.stringify(String(expect).slice(0, 40)),
    );
  }
  fixtures[t.id] = {
    files,
    expect,
    sim: simulateReadLoop(files, t.prompt, 1),
    // The counter-example that makes the one-read-per-turn rule measurable
    // rather than folklore: the same corpus, read eight at a time.
    sim_batched: simulateReadLoop(files, t.prompt, 8),
  };
}

/**
 * Replay the read loop this task's prompt asks for, through the compaction port,
 * and report what it measured. The prompt the generator simulates is the prompt
 * in the task file, so the two cannot drift apart. `batch` models issuing that
 * many read_file calls in one turn instead of one.
 */
function simulateReadLoop(files, prompt, batch = 1) {
  const ctx = new SimContext(16 * 1024, { max_context_tokens: MAX_CONTEXT_TOKENS }, SCHEMA_TOKENS);
  ctx.push(user(prompt || ""));
  let bytes = 0;
  let firstCompactionAt = null;
  const entries = Object.entries(files);
  let pending = null;
  for (let i = 0; i < entries.length; i++) {
    const [name, content] = entries[i];
    bytes += blen(content);
    const callId = "call_" + (i + 1);
    const call = readCall(callId, name);
    if (batch <= 1) ctx.push(asst(null, null, [call]));
    else {
      if (!pending) pending = [];
      pending.push(call);
      if (pending.length === batch || i === entries.length - 1) {
        ctx.push(asst(null, null, pending));
        pending = null;
      }
    }
    const before = ctx.compactions_count;
    ctx.push(tool(callId, truncateToolOutput(content, 16 * 1024)));
    if (ctx.compactions_count > before && firstCompactionAt === null) firstCompactionAt = i + 1;
  }
  const meanBytes = Math.round(bytes / Math.max(1, entries.length));
  const perRead = Math.ceil((meanBytes * 2) / 7) + 6 + 43;
  return {
    reads: entries.length,
    bytes,
    mean_bytes_per_file: meanBytes,
    est_tokens_per_read: perRead,
    compactions: ctx.compactions_count,
    first_compaction_read: firstCompactionAt,
    messages_folded: ctx.reports.reduce((a, r) => a + r.messages_folded, 0),
    tokens_reclaimed: ctx.reports.reduce((a, r) => a + r.before_tokens - r.after_tokens, 0),
    end_tokens: ctx.estimateTokens(),
  };
}

/** The `why_50_compactions` text, from the measured numbers rather than by hand. */
function whyText(t, sim, simBatched) {
  const mean = sim.mean_bytes_per_file;
  return (
    "MEASURED by tools/sim-compaction.mjs (a port of src/engine/context.rs), not estimated by hand: " +
    sim.compactions + " compaction events over " + sim.reads + " reads (" +
    (sim.compactions / 50).toFixed(1) + "x the 50-fold bar). " +
    "ARITHMETIC: trigger = floor(" + MAX_CONTEXT_TOKENS.toLocaleString("en-US") + " x " + TRIGGER_PCT + " / 100) = " +
    TRIGGER_TOKENS.toLocaleString("en-US") + " estimated tokens; the 7,140-token tool schema rides every request, so the " +
    "conversation budget is " + CONV_BUDGET.toLocaleString("en-US") + " tokens. Each turn adds one read_file call (~43 est " +
    "tokens) plus one tool result of " + mean.toLocaleString("en-US") + " bytes (~" + Math.ceil((mean * 2) / 7) + " est tokens) = " +
    "~" + sim.est_tokens_per_read + " tokens per read, so the budget is consumed at read ~" + (sim.first_compaction_read ?? "?") +
    " and every further ~2 reads cross it again: each fold reclaims one " + sim.est_tokens_per_read + "-token read pair and " +
    "replaces it with a 349-token working-memory block (WORKING_MEMORY_MAX_CHARS = 1200), so compaction fires every ~2 reads " +
    "rather than every ~40. Reads needed for 50 folds ~= " + (sim.first_compaction_read ?? 0) + " + 50 x 2 = ~" +
    ((sim.first_compaction_read ?? 0) + 100) + "; this task runs " + sim.reads + " reads of " + sim.bytes.toLocaleString("en-US") +
    " bytes and measures " + sim.compactions + ". WHY NOT MORE, AND WHY NOT COLLAPSED TO ONE: every fixture file is sized just " +
    "under prune_tool_outputs_over_bytes = 2048 bytes. A bigger read is pruned to head+tail on its FIRST compaction, which " +
    "collapses the conversation instead of folding it - longhor-deepread-50 measures exactly 1 compaction that way - while a " +
    "much smaller read never refills the budget fast enough. Two further design choices are load-bearing: the prompt forces ONE " +
    "read per turn, because an in-flight batch is exempt from pruning and folding (preserve_recent_messages = 8 plus the " +
    "pair-safe rewind) and each fold then overshoots far below the trigger - the same " + sim.reads + " reads batched eight at a " +
    "time measure " + simBatched.compactions + " compactions instead of " + sim.compactions + " (sim-compaction.mjs --batch 8) - " +
    "and the answer is an aggregate over every read, so a fold that loses an early read cannot be recovered by re-deriving it " +
    "from the files still in scope."
  );
}

if (problems.length) {
  console.error("gen-fixtures-longhorizon: " + problems.length + " problem(s)");
  for (const p of problems) console.error("  - " + p);
  process.exit(1);
}

const nFiles = Object.values(fixtures).reduce((a, f) => a + Object.keys(f.files).length, 0);
const nBytes = Object.values(fixtures).reduce((a, f) => a + Object.values(f.files).reduce((b, c) => b + blen(c), 0), 0);

/**
 * The known-BAD answer for a task: a SMALL, plausible mutation of the correct
 * one, so a grader that ignores its input or compares loosely cannot pass. Same
 * idea as validate_graders.py's bad_longhor(), and the same reason: a grader
 * that fails the correct answer measures nothing.
 */
function mutate(spec, expect) {
  const lines = (s) => s.split("\n");
  switch (spec.payload) {
    case "marker": {
      const l = lines(expect);
      l[0] = l[0].slice(0, -1) + String((Number(l[0].slice(-1)) + 1) % 10);
      return l.join("\n");
    }
    case "amount":
    case "checksum":
    case "negcount":
      return String(Number(expect) + 1);
    case "region": {
      const l = lines(expect);
      const i = l[0].indexOf("=");
      l[0] = l[0].slice(0, i + 1) + String(Number(l[0].slice(i + 1)) + 1);
      return l.join("\n");
    }
    case "district": {
      const o = JSON.parse(expect);
      delete o[Object.keys(o).sort()[0]];
      return JSON.stringify(o);
    }
    case "chain":
      return lines(expect).reverse().join("\n");
    case "max": {
      const l = lines(expect);
      const i = l[0].indexOf("=");
      l[0] = l[0].slice(0, i + 1) + String(Number(l[0].slice(i + 1)) - 1);
      l[1] = "FILE=" + spec.dir + "/peak_000.txt";
      return l.join("\n");
    }
    case "gap":
      return spec.dir + "/sheet_000.txt";
    case "seqorder": {
      const l = lines(expect);
      const t = l[0];
      l[0] = l[1];
      l[1] = t;
      return l.join("\n");
    }
    default:
      throw new Error("no mutation recipe for " + spec.payload);
  }
}

// fixtures-longhorizon.json carries only files + expect; the sim numbers live in
// the task file, where a reviewer reads them.
const FIXTURES_OUT = {};
for (const [id, f] of Object.entries(fixtures)) FIXTURES_OUT[id] = { files: f.files, expect: f.expect };

if (!CHECK_ONLY) {
  fs.writeFileSync(OUT, JSON.stringify(FIXTURES_OUT, null, 2), "utf8");
  console.log("wrote " + OUT);
}
console.log(
  "tasks=" + Object.keys(fixtures).length + " files=" + nFiles + " bytes=" + nBytes.toLocaleString("en-US") + (CHECK_ONLY ? "  (check only)" : ""),
);
for (const t of TASKS) {
  const f = fixtures[t.id];
  console.log(
    "  " + t.id.padEnd(20) + " files=" + String(Object.keys(f.files).length).padStart(4) +
      " compactions=" + String(f.sim.compactions).padStart(3) +
      " first=" + String(f.sim.first_compaction_read).padStart(3) +
      " expect=" + String(f.expect).slice(0, 34).replace(/\n/g, "\\n"),
  );
}

// --fill-tasks writes the measured known_good / known_bad / why_50_compactions
// back into the task manifest, so the numbers in the deliverable are the ones the
// generator and the sim produced rather than ones typed by hand.
if (FILL_TASKS) {
  const filled = TASKS.map((t) => {
    const f = fixtures[t.id];
    return {
      ...t,
      known_good: f.expect,
      known_bad: mutate(t.fixture_spec, f.expect),
      why_50_compactions: whyText(t, f.sim, f.sim_batched),
      measured: {
        tool: "benchmarks/tools/sim-compaction.mjs",
        reads: f.sim.reads,
        fixture_bytes: f.sim.bytes,
        mean_bytes_per_file: f.sim.mean_bytes_per_file,
        est_tokens_per_read: f.sim.est_tokens_per_read,
        compactions: f.sim.compactions,
        first_compaction_read: f.sim.first_compaction_read,
        messages_folded: f.sim.messages_folded,
        tokens_reclaimed: f.sim.tokens_reclaimed,
        trigger_tokens: TRIGGER_TOKENS,
        conversation_budget_tokens: CONV_BUDGET,
        schema_tokens: SCHEMA_TOKENS,
        max_context_tokens: MAX_CONTEXT_TOKENS,
      },
    };
  });
  fs.writeFileSync(TASKS_FILE, JSON.stringify(filled, null, 2) + "\n", "utf8");
  console.log("filled " + TASKS_FILE + " (known_good, known_bad, why_50_compactions, measured)");
}