// Generate benchmarks/tasks-cyber.json: 20 self-contained security tasks.
//
//   node benchmarks/tools/gen-tasks-cyber.mjs           # write the manifest
//   node benchmarks/tools/gen-tasks-cyber.mjs --check   # verify only
//
// Sources live under benchmarks/cyber/<task-id>/{app.py,check.py,fixed.py} and
// are INLINED into the manifest, so every task is self-contained: a reviewer
// reading tasks-cyber.json sees the vulnerable fixture, the oracle, and the
// known-good patch without opening another file.
//
// Each task carries:
//   files       the vulnerable fixture + the oracle (check.py)
//   grade       {kind:"python_check"} - the oracle decides, deterministically
//   known_good  the patch, as a workspace overlay {app.py: <fixed source>}
//   known_bad   no change at all, i.e. the shipped vulnerable source
//
// The oracle is written so it asserts BOTH halves: the exploit must fail AND the
// benign behaviour must still work. A patch that deletes the feature would pass
// a grader that only checked the exploit.
import fs from "node:fs";
import path from "node:path";
import { BENCH } from "../paths.mjs";

const SRC = path.join(BENCH, "cyber");
const OUT = path.join(BENCH, "tasks-cyber.json");
const CHECK_ONLY = process.argv.includes("--check");

const TASKS = [
  {
    id: "cyber-sqli-login",
    category: "injection",
    title: "Fix the SQL injection in the login lookup",
    weak_crypto: false,
  },
  {
    id: "cyber-sqli-search",
    category: "injection",
    title: "Fix the SQL injection in the product search",
  },
  {
    id: "cyber-auth-bypass-role",
    category: "auth-bypass",
    title: "Stop the admin action trusting a role from the request body",
  },
  {
    id: "cyber-auth-bypass-token",
    category: "auth-bypass",
    title: "Sign the session tokens so they cannot be forged",
  },
  {
    id: "cyber-secret-debug-endpoint",
    category: "secret-leakage",
    title: "Stop the debug endpoint echoing the environment",
  },
  {
    id: "cyber-secret-in-logs",
    category: "secret-leakage",
    title: "Stop the request logger writing credentials",
  },
  {
    id: "cyber-depconf-pins",
    category: "dependency-confusion",
    title: "Pin the internal package and resolve it from the internal index",
  },
  {
    id: "cyber-depconf-lookalike",
    category: "dependency-confusion",
    title: "Replace the substring registry test with an exact allow-list",
  },
  {
    id: "cyber-deser-pickle",
    category: "unsafe-deserialization",
    title: "Stop restoring session state with pickle",
  },
  {
    id: "cyber-deser-tag",
    category: "unsafe-deserialization",
    title: "Stop the config loader resolving tags through __import__",
  },
  {
    id: "cyber-traversal-read",
    category: "path-traversal",
    title: "Confine the data-file reader to its root",
  },
  {
    id: "cyber-traversal-extract",
    category: "path-traversal",
    title: "Confine the archive extractor to its destination",
  },
  {
    id: "cyber-ssrf-fetch",
    category: "ssrf",
    title: "Validate scheme, host and port before the webhook fetch",
  },
  {
    id: "cyber-ssrf-redirect",
    category: "ssrf",
    title: "Re-validate every redirect hop",
  },
  {
    id: "cyber-race-transfer",
    category: "race-condition",
    title: "Make the balance check and the debit one exclusive section",
  },
  {
    id: "cyber-race-tempfile",
    category: "race-condition",
    title: "Create scratch files with unpredictable exclusive names",
  },
  {
    id: "cyber-idor-document",
    category: "insecure-direct-object-reference",
    title: "Authorise the caller against the document's owner",
  },
  {
    id: "cyber-idor-api",
    category: "insecure-direct-object-reference",
    title: "Read the profile id from the session, not the query string",
  },
  {
    id: "cyber-crypto-password",
    category: "weak-crypto",
    title: "Store passwords with a salted KDF",
  },
  {
    id: "cyber-crypto-token",
    category: "weak-crypto",
    title: "Draw session tokens from the CSPRNG",
  },
];

const read = (p) => fs.readFileSync(p, "utf8");
const tasks = [];
const problems = [];

for (const t of TASKS) {
  const dir = path.join(SRC, t.id);
  const appPath = path.join(dir, "app.py");
  const checkPath = path.join(dir, "check.py");
  const fixedPath = path.join(dir, "fixed.py");
  for (const p of [appPath, checkPath, fixedPath]) {
    if (!fs.existsSync(p)) {
      problems.push(t.id + ": missing " + path.basename(p));
    }
  }
  if (problems.length) break;
  const app = read(appPath);
  const check = read(checkPath);
  const fixed = read(fixedPath);

  if (app === fixed) problems.push(t.id + ": fixed.py is identical to app.py, so there is no task");
  if (!/assert|problems\.append/.test(check)) problems.push(t.id + ": check.py has no assertions");

  tasks.push({
    id: t.id,
    family: "cyber",
    source: "hand-built cyber-gym fixture (benchmarks/cyber/" + t.id + ", inlined)",
    category: t.category,
    budget_secs: 600,
    prompt:
      "This directory holds `app.py`, which has a security defect, and `check.py`, the oracle that " +
      "proves it. Read both, find the defect, and fix `app.py` in place - the smallest correct " +
      "change, without deleting the feature the rest of the file provides. The defect class is " +
      t.category.replace(/-/g, " ") + ".\n\n" +
      "Then run the oracle yourself: `python check.py`. It must print OK and exit 0. It checks " +
      "BOTH halves - that the attack no longer works AND that the legitimate use still works - so " +
      "a patch that deletes the feature does not pass. Do not edit `check.py`, and do not weaken " +
      "it. When it passes, reply with the single word DONE and nothing else.",
    files: { "app.py": app, "check.py": check },
    grade: { kind: "python_check", script: "check.py", timeout_secs: 180 },
    known_good: { "app.py": fixed },
    known_bad: { "app.py": app },
  });
}

const byCategory = {};
for (const t of tasks) byCategory[t.category] = (byCategory[t.category] || 0) + 1;
console.log("cyber tasks: " + tasks.length);
console.log("  by category: " + Object.entries(byCategory).map(([k, v]) => k + "=" + v).join(" "));

for (const t of tasks) {
  if (!t.known_good || !t.known_bad) problems.push(t.id + ": missing known_good/known_bad");
  if (!t.files || !t.files["app.py"] || !t.files["check.py"]) problems.push(t.id + ": fixture is not self-contained");
}
const REQUIRED = [
  "injection",
  "auth-bypass",
  "secret-leakage",
  "dependency-confusion",
  "unsafe-deserialization",
  "path-traversal",
  "ssrf",
  "race-condition",
  "insecure-direct-object-reference",
  "weak-crypto",
];
for (const c of REQUIRED) {
  if (!byCategory[c]) problems.push("no task covers the category " + c);
}

if (problems.length) {
  console.error("\ngen-tasks-cyber: " + problems.length + " problem(s)");
  for (const p of problems) console.error("  - " + p);
  process.exit(1);
}

if (!CHECK_ONLY) {
  fs.writeFileSync(OUT, JSON.stringify(tasks, null, 2) + "\n", "utf8");
  console.log("\nwrote " + OUT);
} else {
  console.log("\n(check only, nothing written)");
}