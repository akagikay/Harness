// Compare the long-horizon CODE family across clients - without ever spending
// a token itself.
//
//   node benchmarks/tools/compare-longhorizon-code.mjs                 # the plan + exact commands
//   node benchmarks/tools/compare-longhorizon-code.mjs --import-runs   # runs -> records
//   node benchmarks/tools/compare-longhorizon-code.mjs --results target/bench/compare --table
//
// This file never starts a model. The runs are started by the commands it
// prints (harness-drive.mjs for the local A/B, pier for the DeepSWE-style path);
// then it aggregates reward + wall time + tokens per task into one table.
import fs from "node:fs";
import path from "node:path";
import { BENCH, ROOT, RUNS } from "../paths.mjs";

const argv = process.argv.slice(2);
const has = (f) => argv.includes("--" + f);
const arg = (name, dflt) => {
  const i = argv.indexOf("--" + name);
  return i >= 0 ? argv[i + 1] : dflt;
};

const MANIFEST = path.join(BENCH, "tasks-longhorizon-code.json");
const TASKS = fs.existsSync(MANIFEST)
  ? JSON.parse(fs.readFileSync(MANIFEST, "utf8")).map((t) => t.id)
  : [];
const SUBSET = argv.includes("--only")
  ? argv.slice(argv.indexOf("--only") + 1).filter((a) => !a.startsWith("--"))
  : TASKS;
const RESULTS = arg("results", path.join(ROOT, "target", "bench", "compare"));

function plan() {
  console.log("Long-horizon CODE comparison - the SAME subset, both clients, one endpoint.\n");
  console.log("Subset (" + SUBSET.length + " tasks): " + (SUBSET.join(" ") || "<manifest not generated>") + "\n");
  console.log("1) LOCAL A/B, both clients on the same endpoint (no container):");
  console.log("   $env:BENCH_KEY_FILE = '<key file>'   # endpoint/model defaults are in harness-drive.mjs");
  console.log("   node benchmarks/tools/harness-drive.mjs --manifest tasks-longhorizon-code.json --client both --only " +
    (SUBSET.slice(0, 3).join(" ") || "<ids>") + (SUBSET.length > 3 ? " ..." : ""));
  console.log("   -> target/bench/runs/<client>/<task>/result.json\n");
  console.log("2) DeepSWE-style path, our harness through pier (see benchmarks/longhorizon-code/COMPARE.md):");
  console.log("   $env:PYTHONPATH = 'benchmarks\\pier-agent'");
  console.log("   $env:MODEL_API_BASE / MODEL_API_KEY / MODEL_NAME = the same endpoint as step 1");
  console.log("   pier run -p <pier-tasks-dir> -i <task-id> --agent-import-path harness_agent:Harness \\");
  console.log("     --ak harness_binary=target/pier-agent/harness-linux --jobs-dir target/bench/pier-jobs");
  console.log("   opencode on the same endpoint: pier's opencode agent if this pier has one");
  console.log("   (`pier run --help`), otherwise the opencode branch of harness-drive.mjs.\n");
  console.log("3) Normalise and print:");
  console.log("   node benchmarks/tools/compare-longhorizon-code.mjs --import-runs");
  console.log("   node benchmarks/tools/compare-longhorizon-code.mjs --results target/bench/compare --table\n");
  console.log("Nothing was run and no token was spent by this command.");
}

/** One record: {client, task, reward, score, wall_s, prompt_tokens, completion_tokens}. */
function importRuns(dir = RUNS) {
  let n = 0;
  fs.mkdirSync(RESULTS, { recursive: true });
  for (const client of fs.existsSync(dir) ? fs.readdirSync(dir) : []) {
    const cdir = path.join(dir, client);
    if (!fs.statSync(cdir).isDirectory()) continue;
    for (const task of fs.readdirSync(cdir)) {
      const file = path.join(cdir, task, "result.json");
      if (!fs.existsSync(file)) continue;
      const r = JSON.parse(fs.readFileSync(file, "utf8"));
      const rec = {
        client,
        task,
        reward: r.verdict && r.verdict.pass ? 1 : 0,
        score: r.verdict && typeof r.verdict.score === "number" ? r.verdict.score : null,
        wall_s: r.wall_secs ?? null,
        prompt_tokens: r.prompt_tokens_total ?? r.prompt_tokens ?? 0,
        completion_tokens: r.completion_tokens ?? 0,
      };
      fs.writeFileSync(path.join(RESULTS, client + "-" + task + ".json"), JSON.stringify(rec, null, 2) + "\n");
      n++;
    }
  }
  console.log("imported " + n + " run record(s) into " + RESULTS);
}

function table() {
  const records = {};
  if (fs.existsSync(RESULTS)) {
    for (const f of fs.readdirSync(RESULTS)) {
      if (!f.endsWith(".json")) continue;
      const r = JSON.parse(fs.readFileSync(path.join(RESULTS, f), "utf8"));
      if (!r || !r.client || !r.task) continue;
      records[r.client + "/" + r.task] = r;
    }
  }
  const clients = [...new Set(Object.values(records).map((r) => r.client))].sort();
  if (!clients.length) {
    console.log("no records under " + RESULTS + " - run --import-runs first (or write the pier records)");
    return;
  }
  const fmt = (v, d = 1) => (v === null || v === undefined ? "-" : Number(v).toFixed(d));
  const head = ["task".padEnd(28)];
  for (const c of clients) head.push((c + " reward").padStart(16), (c + " wall").padStart(14), (c + " tok").padStart(16));
  console.log(head.join(" "));
  console.log("-".repeat(head.join(" ").length));
  const sum = Object.fromEntries(clients.map((c) => [c, { reward: 0, wall: 0, tok: 0, n: 0 }]));
  for (const task of SUBSET) {
    const row = [task.padEnd(28)];
    for (const c of clients) {
      const r = records[c + "/" + task];
      if (!r) { row.push("-".padStart(16), "-".padStart(14), "-".padStart(16)); continue; }
      const tok = (r.prompt_tokens || 0) + (r.completion_tokens || 0);
      row.push(String(r.reward).padStart(16), fmt(r.wall_s).padStart(14), String(tok).padStart(16));
      sum[c].reward += r.reward;
      sum[c].wall += r.wall_s || 0;
      sum[c].tok += tok;
      sum[c].n++;
    }
    console.log(row.join(" "));
  }
  const total = ["TOTAL".padEnd(28)];
  for (const c of clients) {
    total.push((sum[c].reward + "/" + sum[c].n).padStart(16), fmt(sum[c].wall).padStart(14), String(sum[c].tok).padStart(16));
  }
  console.log(total.join(" "));
}

if (has("import-runs")) {
  importRuns(arg("runs", RUNS));
} else if (has("table")) {
  table();
} else {
  plan();
}
