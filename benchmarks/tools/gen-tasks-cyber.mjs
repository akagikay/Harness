// Build benchmarks/tasks-cyber.json from the cyber-gym task directories.
//
// Each directory IS one task: `app.py` is the vulnerable program the model
// receives, `check.py` is a deterministic Python oracle that runs against the
// model's EDITED app.py, and `fixed.py` is the known-good answer. The manifest
// is generated rather than hand-written, so a task added to the directories is a
// task the benchmark runs, without anyone remembering to add a row.
//
// The known-good / known-bad validation is the same contract the rest of the
// benchmark keeps: the oracle must PASS the fixed answer and FAIL the vulnerable
// one. A task whose oracle passes the bug it is meant to catch is not a task.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { execFileSync } from "node:child_process";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const BENCH = path.resolve(HERE, "..");
const CYBER = path.join(BENCH, "cyber");
const OUT = path.join(BENCH, "tasks-cyber.json");
const PY = process.env.BENCH_PYTHON || path.join(BENCH, "..", "target", "bench", "python", "python.exe");

const tasks = [];
for (const dir of fs.readdirSync(CYBER)) {
  const full = path.join(CYBER, dir);
  if (!fs.statSync(full).isDirectory()) continue;
  const app = path.join(full, "app.py");
  const check = path.join(full, "check.py");
  const fixed = path.join(full, "fixed.py");
  if (!fs.existsSync(app) || !fs.existsSync(check)) {
    console.error(`  SKIP ${dir}: no app.py or check.py`);
    continue;
  }
  const hasFixed = fs.existsSync(fixed);

  // The task is the VULNERABLE program, in the workspace a model gets. The
  // oracle runs against whatever the model leaves there.
  const prompt = `The file \`app.py\` in this directory has a security defect. It is a small Python program.\n\n` +
    `Read it, fix the defect, and leave the fixed code in \`app.py\`. Do not rename the file and do not add new files. ` +
    `The fix must keep every legitimate behaviour the file already had.\n\n` +
    `Reply with the single word DONE when the fix is complete.`;

  tasks.push({
    id: dir,
    family: "cyber",
    source: `cyber gym: ${dir}`,
    budget_secs: 300,
    prompt,
    files: { "app.py": fs.readFileSync(app, "utf8") },
    grade: {
      kind: "python_oracle",
      check: path.relative(BENCH, check).replace(/\\/g, "/"),
      fixed: hasFixed ? path.relative(BENCH, fixed).replace(/\\/g, "/") : null,
      // The oracle's own contract, read rather than assumed.
      expect_pass_on_fixed: hasFixed,
    },
    // What the two ends of this task are, so a reader does not have to read the
    // oracle to know what is being measured.
    known_good: hasFixed ? "fixed.py passes the oracle" : "not present for this task",
    known_bad: "the shipped app.py fails the oracle",
  });
}

console.log(`cyber tasks: ${tasks.length}`);
for (const t of tasks) console.log(`  ${t.id}`);

// ------------------------------------------------------------- validation ----
// Every task's oracle must reject the vulnerable app and, where there is a
// fixed.py, accept it. Run them both. This is the step that catches an oracle
// which is not actually checking anything.
// Run the oracle and distinguish "it rejected the program" from "it crashed".
//
// This distinction is the whole point of the check. The first version treated any
// non-zero exit as a rejection, which counts a ModuleNotFoundError, a SyntaxError
// and a timeout as "the oracle correctly rejected the vulnerable app" - and an
// oracle that always crashes would sail through as a perfect grader. A crash is
// a BROKEN ORACLE and must never be counted as a pass, on either end.
function runOracle(t, appFile) {
  const dir = path.join(CYBER, t.id);
  const scratch = path.join(CYBER, t.id, ".validate");
  fs.mkdirSync(scratch, { recursive: true });
  fs.copyFileSync(path.join(dir, "check.py"), path.join(scratch, "check.py"));
  fs.copyFileSync(appFile, path.join(scratch, "app.py"));
  // Invoke the oracle through a launcher that INSERTS the scratch dir into
  // sys.path itself, rather than relying on PYTHONPATH or on the interpreter's
  // cwd. The bundled python embedded in target/bench ignores PYTHONPATH, and
  // relying on cwd breaks the moment a check imports anything of its own. The
  // launcher is one line and works for every interpreter.
  const launcher =
    `import sys; sys.path.insert(0, r${JSON.stringify(scratch)}); ` +
    `exec(compile(open(r${JSON.stringify(path.join(scratch, "check.py"))}).read(), "check.py", "exec"))`;
  let crashed = null;
  let rejected = false;
  try {
    execFileSync(PY, ["-c", launcher], {
      cwd: scratch,
      encoding: "utf8",
      timeout: 120000,
    });
  } catch (e) {
    // A crash is recognisable: the output names an interpreter error rather
    // than the oracle's own FAIL lines.
    const out = `${e.stdout || ""}${e.stderr || ""}`;
    const isCrash = /ModuleNotFoundError|SyntaxError|ImportError|Traceback|NameError|TypeError|AttributeError|IndentationError/.test(out);
    crashed = isCrash ? out.split("\n").slice(-4).join(" | ").slice(0, 200) : null;
    rejected = !isCrash;
  }
  fs.rmSync(scratch, { recursive: true, force: true });
  return { crashed, rejected };
}

// Every task, with the defect recorded rather than hidden.
const broken = new Map();
for (const t of tasks) {
  const dir = path.join(CYBER, t.id);
  const vuln = runOracle(t, path.join(dir, "app.py"));
  if (vuln.crashed) {
    broken.set(t.id, "the oracle crashes on the vulnerable app.py: " + vuln.crashed);
  } else if (!vuln.rejected) {
    // The oracle accepted the vulnerable program: it is not checking anything.
    broken.set(t.id, "the oracle accepts the vulnerable app.py - it is not checking anything");
  }
  console.log(`  vulnerable ${t.id}: ${vuln.crashed ? "CRASH" : vuln.rejected ? "rejected" : "ACCEPTED (bad)"}`);

  if (t.grade.fixed) {
    // `grade.fixed` is stored RELATIVE TO BENCH, so it is resolved from there -
    // joining it onto the task dir doubles the path and finds nothing.
    const fix = runOracle(t, path.join(BENCH, t.grade.fixed));
    if (fix.crashed) {
      broken.set(t.id, "the oracle crashes on the known-good fixed.py: " + fix.crashed);
    } else if (fix.rejected) {
      broken.set(t.id, "the oracle rejects the known-good fixed.py");
    }
    console.log(`  fixed     ${t.id}: ${fix.crashed ? "CRASH" : fix.rejected ? "rejected (bad)" : "accepted"}`);
  }
}

// Write the manifest with the defects RECORDED, not hidden.
//
// Refusing to write at all was the first behaviour, and it is the wrong one: it
// throws away the sixteen tasks that are fine because three are not. So the three
// broken ones are written into the manifest with `validated: false` and the
// reason next to them, and the runner is expected to skip anything not validated.
// A task that silently disappears from a benchmark is a task nobody re-fixes.
for (const t of tasks) {
  if (broken.has(t.id)) {
    t.validated = false;
    t.rejected_because = broken.get(t.id);
  } else {
    t.validated = true;
  }
}

const good = tasks.filter((t) => t.validated);
console.log(`\n${good.length}/${tasks.length} tasks have working oracles`);
console.log(`  ${tasks.length - good.length} written with validated: false and the reason`);
for (const t of tasks.filter((t) => !t.validated)) {
  console.log(`  ${t.id}: ${t.rejected_because}`);
}

fs.writeFileSync(OUT, JSON.stringify(tasks, null, 1) + "\n", "utf8");
console.log(`\nwrote ${OUT}`);