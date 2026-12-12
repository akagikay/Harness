// The benchmark runner: one task, two clients, one grader.
//
//   node benchmarks/tools/harness-drive.mjs --client harness   --only he-0
//   node benchmarks/tools/harness-drive.mjs --client opencode  --only he-0
//   node benchmarks/tools/harness-drive.mjs --client both               # the full A/B
//   node benchmarks/tools/harness-drive.mjs --client both --no-serialize # (see "--serialize" below)
//
// --serialize is ON by default: only one runner at a time, across PROCESSES.
// The endpoint enforces a concurrency limit of 3 on the key - an observed
// failure is `429 {"error":{"message":"API key concurrent request limit
// exceeded (limit=3, usage=3)"}}`, which shows up in a run's history.json as
// `Warning: Transient model stream error` - and two runners side by side spend
// that budget on each other: both crawl, both start failing steps for reasons
// that have nothing to do with what is being measured, and the numbers look
// like a product regression when they are a queueing artefact. They also delete
// each other's artifacts, because a run directory is rm -rf'd before it is
// written. A second invocation therefore WAITS for the lock
// (target/bench/bench-run.lock, held by name and pid) and, if it cannot wait,
// fails naming the holder - it never silently runs alongside. Use
// --lock-timeout <seconds> to bound the wait (0, the default, waits forever).
//
// Both clients get BYTE-IDENTICAL workspace contents (from fixtures.json, which
// was generated from a seeded PRNG), the same model, and the same prompt. Only
// the client differs. Every metric is pulled from the client's own telemetry:
//
//   harness   HarnessEvent::TokenUsageUpdate (prompt/completion/cached/cache_hit_pct/
//              current_context) + SessionCompleted (steps, duration)
//   opencode  step_finish tokens {input, output, reasoning, cache.read/write}
//
// Results land under target/bench/runs/<client>/<taskId>/result.json.
import fs from "node:fs";
import path from "node:path";
import { execFileSync, spawn } from "node:child_process";
import { ROOT, BENCH, CACHE, PY, OPENCODE, RUNS } from "../paths.mjs";
import { acquire, releaseOnExit } from "./runlock.mjs";

const argv = process.argv.slice(2);
function arg(name, dflt) {
  const i = argv.indexOf("--" + name);
  return i >= 0 ? argv[i + 1] : dflt;
}
const has = (f) => argv.includes("--" + f);
const MANIFEST = arg("manifest", "tasks.json");
const FIXTURES_FILE = arg("fixtures", MANIFEST === "tasks-longhorizon.json" ? "fixtures-longhorizon.json" : "fixtures.json");
const TASKS = JSON.parse(fs.readFileSync(path.join(BENCH, MANIFEST), "utf8"));
const FIX_PATH = path.join(BENCH, FIXTURES_FILE);
const FIX = fs.existsSync(FIX_PATH) ? JSON.parse(fs.readFileSync(FIX_PATH, "utf8")) : {};

// The benchmark key lives in a GITIGNORED file, never in `benchmarks/`, which is
// tracked. An earlier round put the NVIDIA key in the runner itself and it would
// have been committed; `target/` is not, so the key goes there. The endpoint and
// the model are the SAME for both clients - that is the whole point of an A/B -
// so they are read from the environment with the values that were verified
// end-to-end before the first run as the defaults.
const KEY =
  process.env.BENCH_KEY ||
  (process.env.BENCH_KEY_FILE
    ? fs.readFileSync(process.env.BENCH_KEY_FILE, "utf8").trim()
    : (() => { throw new Error("set BENCH_KEY or BENCH_KEY_FILE - a benchmark with no key measures nothing"); })());

// Verified: GET /v1/models on this key answers exactly one model, and the chat
// completion returns 200 with prompt_tokens_details.cached_tokens = 24 of 28,
// i.e. the gateway DOES serve a prefix cache. That last number is what makes
// cache-hit-rate a measurable axis here; the previous endpoint (NVIDIA) served
// no prefix cache at all, so every cache comparison against it was structurally
// meaningless.
const MODEL = process.env.BENCH_MODEL || "qwen4-35b-a3b";
const BASE = process.env.BENCH_BASE || "https://api.schizodev.com/v1";
// The provider alias both clients use. It is NOT the real account name; it is a
// short handle so `provider/model` survives opencode's first-slash split.
const PROVIDER_ALIAS = process.env.BENCH_PROVIDER || "sd";
const PROVIDER_NAME = process.env.BENCH_PROVIDER_NAME || "SchizoDev";
const PORT_BASE = Number(process.env.BENCH_PORT_BASE || 8730);

const CLIENT = arg("client", "both");
const FAMILY = arg("family", null);
const ONLY = argv.includes("--only") ? argv.slice(argv.indexOf("--only") + 1).filter((a) => !a.startsWith("--")) : null;
// Serialisation: on unless overruled. 0 = wait for the holder indefinitely
// rather than give up mid-wait; a bounded wait that expires fails with a message
// naming the holder, never by starting anyway.
const SERIALIZE = !has("no-serialize");
const LOCK_TIMEOUT_MS = Math.max(0, Number(arg("lock-timeout", 0)) * 1000);
const LOCK_PATH = path.join(CACHE, "bench-run.lock");

// ------------------------------------------------------------------ helpers --
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function post(url, body, headers = {}) {
  const r = await fetch(url, {
    method: "POST",
    headers: { "content-type": "application/json", ...headers },
    body: JSON.stringify(body),
  });
  const txt = await r.text();
  let json;
  try { json = JSON.parse(txt); } catch { json = { raw: txt }; }
  return { status: r.status, body: json };
}
async function get(url, headers = {}) {
  const r = await fetch(url, { headers });
  const txt = await r.text();
  let json;
  try { json = JSON.parse(txt); } catch { json = { raw: txt }; }
  return { status: r.status, body: json };
}

function writeFixtures(dir, task) {
  const fx = FIX[task.id] || { files: {} };
  fs.mkdirSync(dir, { recursive: true });
  for (const [name, content] of Object.entries(fx.files || {})) {
    const target = path.join(dir, name);
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, content, "utf8");
  }
  for (const [name, content] of Object.entries(task.files || {})) {
    const target = path.join(dir, name);
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, content, "utf8");
  }
  return dir;
}

// --------------------------------------------------------------- harness -----
// Drives the real binary over its HTTP API. The same path an operator uses, so
// the numbers include every layer the operator actually pays for.
async function runHarness(task, runDir) {
  const idx = TASKS.findIndex((t) => t.id === task.id);
  const port = PORT_BASE + ((idx >= 0 ? idx : 0) % 40);
  const db = path.join(runDir, "h.db");
  const sandbox = path.join(runDir, "sandbox");
  // The harness's workspace root is <sandbox>/Project; the task files live
  // there, and opencode gets the SAME directory via --dir.
  const ws = path.join(sandbox, "Project");
  writeFixtures(ws, task);
  fs.writeFileSync(path.join(runDir, "server-stderr.log"), "");

  const server = spawn(ROOT + "\\target\\debug\\harness.exe", [
    "--port", String(port), "--db", db, "--sandbox", sandbox,
  ], {
    cwd: ROOT,
    env: {
      ...process.env,
      HARNESS_ALLOW_PRIVILEGED_SHELL: "1", // fair comparison: bash is off by default
      HARNESS_TRAY: "0",
      HARNESS_DISABLE_AUTO_UPDATE: "1",
      HARNESS_SERVER_MODE: "1",
    },
    stdio: ["ignore", "pipe", "pipe"],
  });
  fs.writeFileSync(path.join(runDir, "pid.txt"), String(server.pid));
  // THE SERVER'S STDERR, ACTUALLY WRITTEN OUT.
  //
  // This was captured and then thrown away. Two lines truncated
  // `server-stderr.log` to an empty string and nothing ever appended to it, so
  // every run produced a 0-byte file - and the one diagnostic this benchmark has
  // for cache-prefix stability (`HARNESS_PREFIX_PROBE=1`, which prints
  // `[PREFIX-PROBE] step=... sys=... tools=... fps=...` per model request) went
  // to a file that was always empty. That is why a probe run produced nothing:
  // not because the probe did not fire, but because there was nowhere for it to
  // land. It cost a whole subagent a 429 and a wasted dispatch to find out.
  //
  // It is appended on exit - including every early-return path below, because a
  // run that fails is exactly the run whose stderr matters - and the 20 KB cap
  // keeps a runaway trace from filling the disk.
  let stderr = "";
  server.stderr.on("data", (d) => { stderr += d.toString(); if (stderr.length > 20000) stderr = stderr.slice(-20000); });
  const flushStderr = () => {
    if (!stderr) return;
    try { fs.appendFileSync(path.join(runDir, "server-stderr.log"), stderr); } catch { /* the run dir is gone; nothing to report to */ }
    // The buffer is APPENDED, not consumed: without clearing it every later
    // flush wrote the same lines again and the log became N copies of the
    // first stderr burst instead of one account of what the server said.
    stderr = "";
  };
  server.on("exit", flushStderr);

  const base = `http://127.0.0.1:${port}`;
  try {
    // wait for the API to answer
    let up = false;
    for (let i = 0; i < 60; i++) {
      try { await get(base + "/api/health"); up = true; break; } catch { await sleep(500); }
    }
    flushStderr();
    if (!up) return { client: "harness", taskId: task.id, error: "server never came up", stderr };

    const login = await post(base + "/api/auth/login", { username: "admin", password: process.env.BENCH_ADMIN_PASS || "bootstrap-pass-1" });
    // On a brand-new install there is no account yet: `POST /api/auth/setup` is
    // the first-account bootstrap, and it is the door the login needs.
    if (!login.body.token) {
      const pw = process.env.BENCH_ADMIN_PASS || "bootstrap-pass-1";
      const user = "bench-" + Math.random().toString(36).slice(2, 8);
      await post(base + "/api/auth/setup", { username: user, password: pw, confirm: pw });
      const again = await post(base + "/api/auth/login", { username: user, password: pw });
      flushStderr();
      if (!again.body.token) return { client: "harness", taskId: task.id, error: "login failed after setup: " + JSON.stringify(again.body).slice(0, 300), stderr };
      var token = again.body.token;
    } else {
      var token = login.body.token;
    }
    const h = { authorization: "Bearer " + token };
    flushStderr();
    if (!token) return { client: "harness", taskId: task.id, error: "no token", stderr };

    // Set the provider in ONE call with a real key. A read-modify-write of
    // /api/config stores the literal __harness_redacted__ marker as the key,
    // which is the shape that cost an hour in 1.5.4. The field names matter:
    // `id` and `default_model`, not `name` and `model`.
    //
    // The id is derived from the provider alias rather than hard-coded to a
    // vendor: switching the benchmark endpoint must not leave the harness dialling
    // the old one through a stale `bench-nvidia` id that the API still accepts.
    const provId = "bench-" + PROVIDER_ALIAS;
    const provRes = await post(base + "/api/providers", {
      id: provId, name: "Bench " + PROVIDER_NAME,
      api_key: KEY, api_base: BASE, default_model: MODEL,
    }, h);
    if (provRes.status >= 400) {
      flushStderr();
      return { client: "harness", taskId: task.id, error: "provider add failed " + provRes.status + ": " + JSON.stringify(provRes.body).slice(0, 300), stderr };
    }
    // Selecting it is a separate route, and it is the one that actually makes
    // the model available to a session.
    const actRes = await post(base + "/api/providers/active", { provider_id: provId }, h);
    if (actRes.status >= 400) {
      flushStderr();
      return { client: "harness", taskId: task.id, error: "provider activate failed " + actRes.status + ": " + JSON.stringify(actRes.body).slice(0, 300), stderr };
    }

    const t0 = Date.now();
    const created = await post(base + "/api/sessions", { task: task.prompt }, h);
    const sid = created.body.session_id;
    flushStderr();
    if (!sid) return { client: "harness", taskId: task.id, error: "session create failed: " + JSON.stringify(created.body).slice(0, 300), stderr };

    // poll the session's own event log until it completes
    let hist = [];
    const deadline = t0 + (task.budget_secs || 300) * 1000;
    const answered = new Set();
    let permPrompts = 0;
    while (Date.now() < deadline) {
      await sleep(2000);
      const r = await get(base + "/api/sessions/" + sid + "/history", h);
      hist = Array.isArray(r.body) ? r.body : (r.body.events || []);
      // A privileged tool blocks on a human approval. Standing in for the
      // operator: approve, and "always allow" so the session is not re-prompted
      // for the same tool. Without this the agent spins on denials, which is
      // exactly the 300s token-burning loop the first run showed.
      for (const e of hist) {
        if (e.type !== "PermissionRequested") continue;
        const id = e.data && e.data.perm_id;
        if (!id || answered.has(id)) continue;
        answered.add(id);
        permPrompts++;
        const d = await post(base + "/api/permissions/" + id + "/decision", { approved: true, always_allow: true }, h);
        if (d.status >= 400) {
          flushStderr();
          return { client: "harness", taskId: task.id, error: "permission decision failed " + d.status + ": " + JSON.stringify(d.body).slice(0, 200), stderr, ws };
        }
      }
      if (hist.some((e) => e.type === "SessionCompleted" || e.type === "SessionFailed" || e.type === "Error")) break;
    }
    const wall = (Date.now() - t0) / 1000;
    const done = hist.find((e) => e.type === "SessionCompleted");
    const failed = hist.find((e) => e.type === "SessionFailed" || (e.type === "Error" && e.data && e.data.fatal));
    const usage = [...hist].reverse().find((e) => e.type === "TokenUsageUpdate");
    const tools = hist.filter((e) => e.type === "ToolCallFinished").length;
    fs.writeFileSync(path.join(runDir, "history.json"), JSON.stringify(hist, null, 1), "utf8");
    flushStderr();
    return {
      client: "harness",
      taskId: task.id,
      wall_secs: wall,
      steps: done && done.data ? done.data.total_steps : null,
      duration_secs: done && done.data ? done.data.duration_secs : null,
      tool_calls: tools,
      permission_prompts: permPrompts,
      final_answer: done && done.data ? done.data.final_answer : null,
      failed: failed ? JSON.stringify(failed.data || failed).slice(0, 300) : null,
      prompt_tokens: usage ? usage.data.prompt_tokens : 0,
      completion_tokens: usage ? usage.data.completion_tokens : 0,
      total_tokens: usage ? usage.data.total_tokens : 0,
      cached_tokens: usage ? usage.data.cached_tokens : 0,
      cache_hit_pct: usage ? usage.data.cache_hit_rate_pct : 0,
      // The SAME one basis the opencode branch reports, spelled out rather than
      // assumed. The harness's `prompt_tokens` ALREADY includes the cached
      // prefix - it is the whole prompt - so the uncached figure is what has to
      // be derived here, not the inclusive one.
      prompt_tokens_total: usage ? usage.data.prompt_tokens : 0,
      prompt_tokens_uncached: usage ? usage.data.prompt_tokens - usage.data.cached_tokens : 0,
      current_context_tokens: usage ? usage.data.current_context_tokens : 0,
      max_context_tokens: usage ? usage.data.max_context_tokens : 0,
      ws,
      stderr,
    };
  } finally {
    try { server.kill("SIGKILL"); } catch {}
  }
}

// -------------------------------------------------------------- opencode -----
async function runOpencode(task, runDir) {
  const ws = path.join(runDir, "ws");
  writeFixtures(ws, task);
  // Call the .exe directly, NOT the .cmd through cmd.exe: a multi-line,
  // quote-heavy prompt gets mangled by cmd.exe argument parsing, which silently
  // dropped `--format json` and turned the event stream into plain text.
  const oc = OPENCODE;
  const cfg = {
    provider: {
      [PROVIDER_ALIAS]: {
        npm: "@ai-sdk/openai-compatible",
        name: PROVIDER_NAME,
        options: { baseURL: BASE, apiKey: KEY },
        // The model key must be the gateway's OWN id. opencode splits
        // `provider/model` on the FIRST slash and strips the provider prefix, so
        // a model id that carries a vendor prefix of its own never survives the
        // trip and reaches the gateway in a shape it 404s on. `qwen4-35b-a3b`
        // has no such prefix; a model that does would need the alias trick the
        // previous round used for exactly this reason.
        models: { [MODEL]: { name: MODEL } },
      },
    },
  };
  fs.writeFileSync(path.join(ws, "opencode.json"), JSON.stringify(cfg, null, 2), "utf8");

  const t0 = Date.now();
  const child = spawn(oc, ["run", task.prompt,
    "--model", PROVIDER_ALIAS + "/" + MODEL, "--dir", ws, "--format", "json", "--auto"], {
    cwd: ws,
    // A per-run state dir, because opencode keeps a SQLite session store under
    // XDG_DATA_HOME and a dir shared across runs carries the previous run's
    // sessions into this one's telemetry.
    env: { ...process.env, XDG_DATA_HOME: path.join(runDir, "oc-state"), BENCH_API_KEY: KEY },
    stdio: ["ignore", "pipe", "pipe"],
  });
  let out = "", err = "";
  child.stdout.on("data", (d) => { out += d.toString(); });
  child.stderr.on("data", (d) => { err += d.toString(); });
  const timeout = (task.budget_secs || 300) * 1000;
  const code = await new Promise((resolve) => {
    const tm = setTimeout(() => { try { child.kill("SIGKILL"); } catch {} resolve("timeout"); }, timeout);
    child.on("exit", (c) => { clearTimeout(tm); resolve(c); });
  });
  const wall = (Date.now() - t0) / 1000;
  fs.writeFileSync(path.join(runDir, "events.jsonl"), out, "utf8");
  fs.writeFileSync(path.join(runDir, "stderr.log"), err, "utf8");

  const events = [];
  for (const line of out.split(/\r?\n/)) {
    const s = line.trim();
    if (!s || !s.startsWith("{")) continue;
    try { events.push(JSON.parse(s)); } catch {}
  }
  let input = 0, output = 0, reasoning = 0, cacheRead = 0, cacheWrite = 0, steps = 0, tools = 0;
  let finalAnswer = "";
  const eventTypes = {};
  for (const e of events) {
    eventTypes[e.type] = (eventTypes[e.type] || 0) + 1;
    const p = e.part || {};
    if (e.type === "step_finish") {
      steps++;
      const tk = p.tokens || {};
      // WHAT THESE FIELDS ACTUALLY MEAN, established by arithmetic rather than
      // by trusting the names. For one he-0 run the three step_finish events were:
      //
      //     {total:8830, input:7735, output:1095, cache:{read:0}}
      //     {total:9086, input:17,   output:240,  cache:{read:8829}}
      //     {total:9288, input:21,   output:182,  cache:{read:9085}}
      //
      // `total` is the SIZE OF THE CONTEXT OF THE NEXT REQUEST, which is the only
      // way to reconcile all three: 7735 + 0 + 1095 = 8830 exactly, 17 + 8829 +
      // 240 = 9086 exactly, 21 + 9085 + 182 = 9288 exactly. So a step's PROMPT is
      // `input + cache.read`, and `cache.read` is that step's OWN cached prefix,
      // not a running session total.
      //
      // The running-total reading - which this code believed until now - is what
      // published a cache_hit_pct of 116.9, because it divided a session-total
      // cache.read by a per-step SUM of input. Both fields are per-step, both are
      // summed, and anything above 100% is the tell: cache.read can never exceed
      // the prompt it is part of.
      input += tk.input || 0; output += tk.output || 0;
      reasoning += tk.reasoning || 0;
      cacheRead += (tk.cache && tk.cache.read) || 0;
      cacheWrite += (tk.cache && tk.cache.write) || 0;
    }
    // Text arrives as parts; concatenate in order so a streamed answer and a
    // single-part answer are handled the same way.
    if (e.type === "text" && typeof p.text === "string") finalAnswer += p.text;
    if (String(e.type).includes("tool")) tools++;
  }
  const lastSteps = events.filter((e) => e.type === "step_finish");
  const ctx = lastSteps.length && lastSteps[lastSteps.length - 1].part
    ? (lastSteps[lastSteps.length - 1].part.tokens || {}) : {};
  const errEvt = events.find((e) => e.type === "error");
  return {
    client: "opencode",
    taskId: task.id,
    wall_secs: wall,
    exit_code: code,
    steps, tool_calls: tools,
    final_answer: finalAnswer || null,
    failed: errEvt ? JSON.stringify(errEvt.error || errEvt).slice(0, 300) : null,
    prompt_tokens: input,
    completion_tokens: output,
    reasoning_tokens: reasoning,
    total_tokens: input + output,
    cached_tokens: cacheRead,
    cache_write_tokens: cacheWrite,
    // The ONE BASIS both clients are reported on. The harness's `prompt_tokens`
    // counts the whole prompt INCLUDING the cached prefix, and its
    // `cache_hit_pct` is `cached / prompt`. opencode's `input` excludes the
    // cached prefix, so the comparable figure is `input + cache.read` and the
    // comparable ratio is `cache.read / (input + cache.read)`. Comparing the
    // harness's inclusive number against opencode's exclusive one understated
    // opencode by roughly a third, in the harness's favour, for no reason other
    // than that the two fields have the same name.
    prompt_tokens_total: input + cacheRead,
    prompt_tokens_uncached: input,
    cache_hit_pct: (input + cacheRead) ? (100 * cacheRead) / (input + cacheRead) : 0,
    last_step_tokens: ctx,
    event_types: eventTypes,
    ws,
  };
}

// ------------------------------------------------------------------ grade ----
function grade(task, runDir, res, wsDir) {
  const ansPath = path.join(runDir, "answer.txt");
  fs.writeFileSync(ansPath, res.final_answer || "", "utf8");
  const expect = (FIX[task.id] || {}).expect ?? task.expect ?? null;
  const graderScript = fs.existsSync(path.join(BENCH, "tools", "grade_tasks.py")) ? "grade_tasks.py" : "grade.py";
  const cmd = [PY, path.join(BENCH, "tools", graderScript),
    path.join(BENCH, "tasks", task.id + ".json"), wsDir, ansPath,
    "--out", path.join(runDir, "grade.json")];
  if (expect != null) cmd.push("--expect", typeof expect === "string" ? expect : JSON.stringify(expect));
  try {
    execFileSync(cmd[0], cmd.slice(1), { encoding: "utf8", timeout: 240000 });
  } catch (e) {
    // grade.py exits 1 on a legitimate FAIL and 2 on a grader error; both
    // throw out of execFileSync, and calling both "crashed" claimed a genuine
    // wrong answer was tooling. It writes grade.json either way, so a missing
    // file is the only real crash.
    if (!fs.existsSync(path.join(runDir, "grade.json"))) {
      return { pass: false, why: "grader crashed: " + String(e.message).slice(0, 200) };
    }
  }
  try {
    return JSON.parse(fs.readFileSync(path.join(runDir, "grade.json"), "utf8"));
  } catch (e) {
    return { pass: false, why: "grader output unreadable: " + String(e.message).slice(0, 200) };
  }
}

// ------------------------------------------------------------------- main ----
// One task JSON per file: the grader subprocess reads a path, not stdin.
const TASKDIR = path.join(BENCH, "tasks");
fs.mkdirSync(TASKDIR, { recursive: true });
for (const t of TASKS) fs.writeFileSync(path.join(TASKDIR, t.id + ".json"), JSON.stringify(t), "utf8");

// Take the run lock BEFORE the first task, and hold it for the whole run: the
// concurrency limit is on the key, so a run that released it between tasks would
// still let a second invocation start inside the gap.
let lock = null;
if (SERIALIZE) {
  try {
    lock = await acquire({
      path: LOCK_PATH,
      timeoutMs: LOCK_TIMEOUT_MS,
      label: "harness-drive.mjs",
    });
  } catch (e) {
    console.error("harness-drive: " + e.message);
    process.exit(3);
  }
  releaseOnExit(lock);
  console.log("serialize: holding " + LOCK_PATH + " (pid " + process.pid + "), waiting for nothing");
} else {
  console.error(
    "harness-drive: --no-serialize given. If another runner is active, both will spend the " +
      "key's concurrency limit of 3 on each other and both will delete each other's run directories."
  );
}

const toRun = TASKS.filter((t) => (!ONLY || ONLY.includes(t.id)) && (!FAMILY || t.family === FAMILY));
const clients = CLIENT === "both" ? ["harness", "opencode"] : [CLIENT];
for (const c of clients) {
  if (!["harness", "opencode"].includes(c)) { console.error("unknown client " + c); process.exit(2); }
}
const summary = [];
for (const task of toRun) {
  for (const client of clients) {
    const runDir = path.join(RUNS, client, task.id);
    fs.rmSync(runDir, { recursive: true, force: true });
    fs.mkdirSync(runDir, { recursive: true });
    let res;
    try {
      res = client === "harness" ? await runHarness(task, runDir) : await runOpencode(task, runDir);
    } catch (e) {
      res = { client, taskId: task.id, error: String(e && e.message || e) };
    }
    if (!res.error) res.verdict = grade(task, runDir, res, res.ws);
    fs.writeFileSync(path.join(runDir, "result.json"), JSON.stringify(res, null, 2), "utf8");
    summary.push(res);
    const v = res.verdict || { pass: false, why: res.error || "no verdict" };
    console.log(
      [task.id.padEnd(24), client.padEnd(9), (v.pass ? "PASS" : "FAIL").padEnd(5),
      "wall=" + (res.wall_secs ? res.wall_secs.toFixed(1) : "-") + "s",
      "steps=" + (res.steps == null ? "-" : res.steps),
      "ptok=" + (res.prompt_tokens || 0),
      "ctok=" + (res.completion_tokens || 0),
      "cache%=" + (res.cache_hit_pct ? res.cache_hit_pct.toFixed(1) : "0"),
      "ctx=" + (res.current_context_tokens || "-"),
      ].join("  ")
    );
    if (!v.pass) console.log("      why: " + String(v.why || "no reason recorded").slice(0, 200));
  }
}
fs.writeFileSync(path.join(RUNS, "summary.json"), JSON.stringify(summary, null, 2), "utf8");
const pass = summary.filter((s) => s.verdict && s.verdict.pass).length;
console.log(`\n${pass}/${summary.length} tasks passed`);