// Rebuild summary.json from whatever run dirs exist.
//
// Re-running a single task rewrites only that task's result.json, so the
// summary written by a full run goes stale. Collecting from the filesystem
// keeps the report honest about the last run of every task.
import fs from "node:fs";
import path from "node:path";
import { RUNS } from "../paths.mjs";

const out = [];
for (const client of ["harness", "opencode"]) {
  const dir = path.join(RUNS, client);
  if (!fs.existsSync(dir)) continue;
  for (const taskId of fs.readdirSync(dir)) {
    const p = path.join(dir, taskId, "result.json");
    if (!fs.existsSync(p)) continue;
    try { out.push(JSON.parse(fs.readFileSync(p, "utf8"))); } catch {}
  }
}
fs.writeFileSync(path.join(RUNS, "summary.json"), JSON.stringify(out, null, 2), "utf8");
console.log("collected " + out.length + " results into " + path.join(RUNS, "summary.json"));
const byClient = {};
for (const r of out) byClient[r.client] = (byClient[r.client] || 0) + 1;
console.log(JSON.stringify(byClient));