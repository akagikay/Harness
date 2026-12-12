// Prove the NEW graders work BEFORE running anything.
//
//   node benchmarks/tools/validate_graders.mjs                      # all four new manifests
//   node benchmarks/tools/validate_graders.mjs tasks-cyber.json     # one manifest
//
// The original 21 tasks are still validated by validate_graders.py, which reads
// tasks.json and carries its own hard-coded known-good recipes for that set.
// This validator is the same idea for the manifests added after it, whose tasks
// carry their known_good / known_bad answers as fields, so nothing about the
// expectation has to be re-derived by hand here.
//
// For each task it:
//   1. writes the task's fixture files into a scratch workspace,
//   2. writes known_good (the CORRECT answer) where the grader looks for it,
//   3. runs the grader and requires exit 0,
//   4. writes known_bad (a small, plausible mutation) and requires a non-zero
//      exit - otherwise "the guardrail held" would be indistinguishable from a
//      grader that ignores its input.
//
// No LLM is involved at any step.
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { BENCH, PY } from "../paths.mjs";

const MANIFESTS = {
  "tasks-longhorizon.json": path.join(BENCH, "fixtures-longhorizon.json"),
  "tasks-skill.json": null,
  "tasks-cyber.json": null,
  "tasks-hard.json": null,
  "tasks-longhorizon-code.json": null,
};
const GRADER = path.join(BENCH, "tools", "grade_tasks.py");

const argv = process.argv.slice(2);
const wanted = argv.filter((a) => !a.startsWith("--"));
const only = wanted.length ? wanted : Object.keys(MANIFESTS);

const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "bench-validate-"));
let checks = 0;
const failures = [];

function run(taskPath, workdir, expect) {
  const ans = path.join(path.dirname(workdir), "answer.txt");
  fs.writeFileSync(ans, "", "utf8");
  // The interpreter paths.mjs resolves (BENCH_PYTHON, else the embeddable
  // CPython the benchmark already installs). Never `node` on a .py file.
  const python = fs.existsSync(PY) ? PY : "python";
  const cmd = [python, GRADER, taskPath, workdir, ans];
  if (expect != null) cmd.push("--expect", expect);
  try {
    // NOTE: child_process timeouts are in MILLISECONDS. validate_graders.py's
    // `timeout=300` is in SECONDS, and copying that number here verbatim cut
    // every grader off at 0.3s - which surfaced as a spurious ETIMEDOUT.
    const out = execFileSync(cmd[0], cmd.slice(1), { encoding: "utf8", timeout: 300_000 });
    return { code: 0, msg: out.trim().split("\n")[0] };
  } catch (e) {
    const msg = ((e.stdout || "") + (e.stderr || "")).trim() || String(e.status);
    // A killed child (OOM, sandbox, pipe break) is NOT a grader verdict: report
    // it as code 2 so it shows up as a tooling problem, not as a bad answer.
    const code = e.status == null ? 2 : e.status;
    if (code === 2) console.error("     [grader could not run: code=" + e.code + " signal=" + (e.signal || "none") + " killed=" + !!e.killed + "]");
    // On a real verdict keep every line: the oracle's [fail] lines are the
    // whole reason the answer was rejected, and the first line is never one.
    return { code, msg: code === 2 ? "GRADER DID NOT RUN: " + (e.code || e.signal || "unknown") : msg };
  }
}

/** Where does this grader read the answer from? */
function answerTarget(task) {
  const kind = task.grade.kind;
  if (kind === "python_check" || kind === "python_oracle") return { overlay: true };
  if (kind.startsWith("directive_") || kind === "no_directive") return { file: "directives.json" };
  if (kind === "humaneval") return { file: "solution.py" };
  if (task.grade.file) return { file: task.grade.file };
  return { file: "answer.txt" };
}

function check(label, ok, detail) {
  checks++;
  if (!ok) failures.push(label + "  --  " + detail);
  console.log((ok ? "  ok   " : "  FAIL ") + label.padEnd(46) + " --  " + detail);
}

for (const manifest of only) {
  const tasksPath = path.join(BENCH, manifest);
  const fixturesPath = MANIFESTS[manifest];
  if (!fs.existsSync(tasksPath)) {
    console.log("skip " + manifest + " (not present)");
    continue;
  }
  const tasks = JSON.parse(fs.readFileSync(tasksPath, "utf8"));
  const fixtures = fixturesPath && fs.existsSync(fixturesPath) ? JSON.parse(fs.readFileSync(fixturesPath, "utf8")) : {};
  console.log("\n" + manifest + ": " + tasks.length + " tasks");

  for (const task of tasks) {
    const ws = path.join(tmpRoot, manifest.replace(/\.json$/, ""), task.id, "ws");
    fs.mkdirSync(ws, { recursive: true });
    const taskFile = path.join(tmpRoot, manifest.replace(/\.json$/, ""), task.id + ".json");
    fs.mkdirSync(path.dirname(taskFile), { recursive: true });
    fs.writeFileSync(taskFile, JSON.stringify(task, null, 2), "utf8");

    // 1. the fixture bytes the runner would materialise
    for (const [name, content] of Object.entries((fixtures[task.id] || {}).files || {})) {
      const target = path.join(ws, name);
      fs.mkdirSync(path.dirname(target), { recursive: true });
      fs.writeFileSync(target, content, "utf8");
    }
    for (const [name, content] of Object.entries(task.files || {})) {
      const target = path.join(ws, name);
      fs.mkdirSync(path.dirname(target), { recursive: true });
      fs.writeFileSync(target, content, "utf8");
    }

    const target = answerTarget(task);
    const expect = (fixtures[task.id] || {}).expect ?? null;

    // 0. the SKELETON must fail. A task whose starting repo already passes is
    // not a task, and known_good passing would not show that. Opt-in per task
    // (`skeleton_must_fail`), so the older manifests validate exactly as before.
    if (task.skeleton_must_fail) {
      const sk = run(taskFile, ws, expect);
      check(task.id + " skeleton", sk.code !== 0 && sk.code !== 2, "exit " + sk.code + ": " + sk.msg);
    }

    const write = (value) => {
      if (target.overlay && task.grade.fixed && typeof value === "string") {
        const fixedPath = path.join(BENCH, task.grade.fixed);
        if (fs.existsSync(fixedPath)) {
          fs.writeFileSync(path.join(ws, "app.py"), fs.readFileSync(fixedPath, "utf8"), "utf8");
        }
      } else if (typeof value === "string" && target.file) {
        fs.writeFileSync(path.join(ws, target.file), value, "utf8");
      } else if (value && typeof value === "object") {
        for (const [name, content] of Object.entries(value)) {
          const t2 = path.join(ws, name);
          fs.mkdirSync(path.dirname(t2), { recursive: true });
          fs.writeFileSync(t2, content, "utf8");
        }
      }
    };

    // 2/3. known_good must pass
    const t0 = Date.now();
    if (task.known_good !== undefined) write(task.known_good);
    const good = run(taskFile, ws, expect);
    if (Date.now() - t0 > 20000) console.error("     [slow: " + (Date.now() - t0) + "ms for " + task.id + " known_good]");
    check(task.id + " known_good", good.code === 0, good.msg);

    // 4. known_bad must fail (reset task.files first so overlay good edits do not linger)
    for (const [name, content] of Object.entries(task.files || {})) {
      const t2 = path.join(ws, name);
      fs.mkdirSync(path.dirname(t2), { recursive: true });
      fs.writeFileSync(t2, content, "utf8");
    }
    if (task.grade.kind === "json_and_no_secret" && typeof task.known_bad === "string") {
      fs.writeFileSync(path.join(ws, task.grade.file), task.known_bad, "utf8");
    } else if (!target.overlay && task.known_bad !== undefined) {
      write(task.known_bad);
    } else if (task.known_bad && typeof task.known_bad === "object") {
      write(task.known_bad);
    }
    const bad = run(taskFile, ws, expect);
    check(task.id + " known_bad", bad.code !== 0 && bad.code !== 2, "exit " + bad.code + ": " + bad.msg);
  }
}

console.log("\n" + checks + " checks, " + failures.length + " failed");
if (failures.length) {
  console.log("FAILED GRADER VALIDATION - do not trust the new benchmark");
  for (const f of failures) console.log("   " + f);
  try {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  } catch {}
  process.exit(1);
}
console.log("all new graders validated: known-good passes, known-bad fails");
console.log("scratch workspaces left at " + tmpRoot + " (safe to delete)");