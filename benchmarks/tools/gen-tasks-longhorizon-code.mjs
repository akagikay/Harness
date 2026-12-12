// Generate benchmarks/tasks-longhorizon-code.json: the long-horizon CODE family.
//
//   node benchmarks/tools/gen-tasks-longhorizon-code.mjs
//
// Each task is a directory under benchmarks/longhorizon-code/<id>/ carrying:
//   task.json     metadata (source, budget, language, difficulty, tags, timeout)
//   prompt.md     the instruction the agent sees (goal + acceptance criteria)
//   check.py      the programmatic grader (RUN by grade_tasks.py, never shown
//                 to the agent; it prints one [ok]/[fail] line per criterion
//                 and a final `SCORE <0..1>` line so partial progress is
//                 recorded, and exits 0 only when every criterion passed)
//   repo/         the multi-file repository skeleton the agent starts from
//   reference/    the reference solution, overlaid on repo/ (known_good)
//   bad/          a plausible partial solution, overlaid on repo/ (known_bad)
//
// The generated manifest embeds all of it, exactly like tasks-hard.json, so a
// run is one self-contained file. `node benchmarks/tools/validate_graders.mjs
// tasks-longhorizon-code.json` then proves, with no LLM involved, that every
// grader rejects the skeleton+known_bad and accepts known_good.
import fs from "node:fs";
import path from "node:path";
import { BENCH } from "../paths.mjs";

const FAMILY_DIR = path.join(BENCH, "longhorizon-code");
const OUT = path.join(BENCH, "tasks-longhorizon-code.json");
const CHECK_PREFIX = "longhorizon-code/";

/** rel path -> utf8 content, sorted, for every file under dir. */
function tree(dir) {
  const out = {};
  if (!fs.existsSync(dir)) return out;
  const walk = (abs, rel) => {
    for (const name of fs.readdirSync(abs).sort()) {
      const a = path.join(abs, name);
      const r = rel ? rel + "/" + name : name;
      if (fs.statSync(a).isDirectory()) walk(a, r);
      else out[r] = fs.readFileSync(a, "utf8");
    }
  };
  walk(dir, "");
  return out;
}

const ids = fs
  .readdirSync(FAMILY_DIR)
  .filter((d) => fs.statSync(path.join(FAMILY_DIR, d)).isDirectory())
  .sort();

const tasks = ids.map((id) => {
  const dir = path.join(FAMILY_DIR, id);
  const meta = JSON.parse(fs.readFileSync(path.join(dir, "task.json"), "utf8"));
  const repo = tree(path.join(dir, "repo"));
  const reference = tree(path.join(dir, "reference"));
  const bad = tree(path.join(dir, "bad"));
  if (!Object.keys(repo).length) throw new Error(id + ": empty repo skeleton");
  if (!Object.keys(reference).length) throw new Error(id + ": no reference solution");
  if (!Object.keys(bad).length) throw new Error(id + ": no known_bad answer");
  if (!fs.existsSync(path.join(dir, "check.py"))) throw new Error(id + ": no check.py");
  return {
    id,
    family: meta.family || "longhorizon_code",
    source: meta.source,
    budget_secs: meta.budget_secs,
    language: meta.language,
    difficulty: meta.difficulty,
    estimated_steps: meta.estimated_steps,
    tags: meta.tags,
    prompt: fs.readFileSync(path.join(dir, "prompt.md"), "utf8").trim(),
    files: repo,
    grade: {
      kind: "python_check",
      check: CHECK_PREFIX + id + "/check.py",
      timeout_secs: meta.timeout_secs || 240,
    },
    skeleton_must_fail: true,
    known_good: reference,
    known_bad: bad,
  };
});

fs.writeFileSync(OUT, JSON.stringify(tasks, null, 2) + "\n", "utf8");
console.log("wrote " + path.relative(BENCH, OUT) + ": " + tasks.length + " tasks");
for (const t of tasks) {
  const n = (o) => Object.keys(o).length;
  console.log(
    "  " + t.id.padEnd(28) + t.language.padEnd(8) + t.difficulty.padEnd(8) +
    " repo=" + n(t.files) + " ref=" + n(t.known_good) + " bad=" + n(t.known_bad)
  );
}
