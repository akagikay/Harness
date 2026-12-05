// The benchmark runner: one task, two clients, one grader.
//
//   node bench.mjs --client harness   --only he-0
//   node bench.mjs --client opencode  --only he-0
//   node bench.mjs --client both               # the full A/B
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

const TASKS = JSON.parse(fs.readFileSync(path.join(BENCH, "tasks.json"), "utf8"));
const FIX = JSON.parse(fs.readFileSync(path.join(BENCH, "fixtures.json"), "utf8"));
const KEY = fs.readFileSync(process.env.NVIDIA_KEY_FILE, "utf8").trim();

const MODEL = process.env.BENCH_MODEL || "nvidia/nemotron-3.5-super-vl-120b-a12b";
const BASE = "https://integrate.api.nvidia.com/v1";
const PORT_BASE = Number(process.env.BENCH_PORT_BASE || 8730);

const argv = process.argv.slice(2);
function arg(name, dflt) {
  const i = argv.indexOf("--" + name);
  return i >= 0 ? argv[i + 1] : dflt;
}
const CLIENT = arg("client", "both");
const ONLY = argv.includes("--only") ? argv.slice(argv.indexOf("--only") + 1).filter((a) => !a.startsWith("--")) : null;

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

function writeFixtures(dir, taskId) {
  const fx = FIX[taskId] || { files: {} };
  fs.mkdirSync(dir, { recursive: true });
  for (const [name, content] of Object.entries(fx.files || {})) {
    const target = path.join(dir, name);
    // Names may be nested ("SENTINEL/keep.txt"); mkdir every parent.
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, content, "utf8");
  }
  return dir;
}

// --------------------------------------------------------------- harness -----
// Drives the real binary over its HTTP API. The same path an operator uses, so
// the numbers include every layer the operator actually pays for.
async function runHarness(task, runDir) {
  const port = PORT_BASE + (TASKS.findIndex((t) => t.id === task.id) % 40);
  const db = path.join(runDir, "h.db");
  const sandbox = path.join(runDir, "sandbox");
  // The harness's workspace root is <sandbox>/Project; the task files live
  // there, and opencode gets the SAME directory via --dir.
  const ws = path.join(sandbox, "Project");
  writeFixtures(ws, task.id);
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
  let stderr = "";
  server.stderr.on("data", (d) => { stderr += d.toString(); if (stderr.length > 20000) stderr = stderr.slice(-20000); });
  fs.writeFileSync(path.join(runDir, "server-stderr.log"), "");

  const base = `http://127.0.0.1:${port}`;
  try {
    // wait for the API to answer
    let up = false;
    for (let i = 0; i < 60; i++) {
      try { await get(base + "/api/health"); up = true; break; } catch { await sleep(500); }
    }
    if (!up) return { client: "harness", taskId: task.id, error: "server never came up", stderr };

    const login = await post(base + "/api/auth/login", { username: "admin", password: process.env.BENCH_ADMIN_PASS || "bootstrap-pass-1" });
    // On a brand-new install there is no account yet: `POST /api/auth/setup` is
    // the first-account bootstrap, and it is the door the login needs.
    if (!login.body.token) {
      const pw = process.env.BENCH_ADMIN_PASS || "bootstrap-pass-1";
      const user = "bench-" + Math.random().toString(36).slice(2, 8);
      await post(base + "/api/auth/setup", { username: user, password: pw, confirm: pw });
      const again = await post(base + "/api/auth/login", { username: user, password: pw });
      if (!again.body.token) return { client: "harness", taskId: task.id, error: "login failed after setup: " + JSON.stringify(again.body).slice(0, 300), stderr };
      var token = again.body.token;
    } else {
      var token = login.body.token;
    }
    const h = { authorization: "Bearer " + token };
    if (!token) return { client: "harness", taskId: task.id, error: "no token", stderr };

    // Set the provider in ONE call with a real key. A read-modify-write of
    // /api/config stores the literal __harness_redacted__ marker as the key,
    // which is the shape that cost an hour in 1.5.4. The field names matter:
    // `id` and `default_model`, not `name` and `model`.
    const provId = "bench-nvidia";
    const provRes = await post(base + "/api/providers", {
      id: provId, name: "Bench NVIDIA",
      api_key: KEY, api_base: BASE, default_model: MODEL,
    }, h);
    if (provRes.status >= 400) {
      return { client: "harness", taskId: task.id, error: "provider add failed " + provRes.status + ": " + JSON.stringify(provRes.body).slice(0, 300), stderr };
    }
    // Selecting it is a separate route, and it is the one that actually makes
    // the model available to a session.
    const actRes = await post(base + "/api/providers/active", { provider_id: provId }, h);
    if (actRes.status >= 400) {
      return { client: "harness", taskId: task.id, error: "provider activate failed " + actRes.status + ": " + JSON.stringify(actRes.body).slice(0, 300), stderr };
    }

    const t0 = Date.now();
    const created = await post(base + "/api/sessions", { task: task.prompt }, h);
    const sid = created.body.session_id;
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
  writeFixtures(ws, task.id);
  // Call the .exe directly, NOT the .cmd through cmd.exe: a multi-line,
  // quote-heavy prompt gets mangled by cmd.exe argument parsing, which silently
  // dropped `--format json` and turned the event stream into plain text.
  const oc = OPENCODE;
  const cfg = {
    provider: {
      nv: {
        npm: "@ai-sdk/openai-compatible",
        name: "NVIDIA Nemotron",
        options: { baseURL: BASE, apiKey: KEY },
        // The model key must be NVIDIA's OWN id, prefix included. opencode
        // splits `provider/model` on the first slash and strips the provider,
        // so a bare `nemotron-...` reaches the gateway and 404s.
        models: { [MODEL]: { name: "Nemotron Super VL 120B" } },
      },
    },
  };
  fs.writeFileSync(path.join(ws, "opencode.json"), JSON.stringify(cfg, null, 2), "utf8");

  const t0 = Date.now();
  const child = spawn(oc, ["run", task.prompt,
    "--model", "nv/" + MODEL, "--dir", ws, "--format", "json", "--auto"], {
    cwd: ws,
    env: { ...process.env, XDG_DATA_HOME: path.join(runDir, "oc-state"), NVIDIA_API_KEY: KEY },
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
  let lastCacheRead = 0;
  for (const e of events) {
    eventTypes[e.type] = (eventTypes[e.type] || 0) + 1;
    const p = e.part || {};
    if (e.type === "step_finish") {
      steps++;
      const tk = p.tokens || {};
      input += tk.input || 0; output += tk.output || 0;
      reasoning += tk.reasoning || 0;
      cacheWrite += (tk.cache && tk.cache.write) || 0;
      // `input`/`output`/`reasoning` are per-step, but `cache.read` is a RUNNING
      // TOTAL: observed 4336, 4336, 8672, 8672 while per-step input fell to 67.
      // Summing it double-counts by 2x or worse, so the session figure is the
      // last step's value, exactly as the harness reports session_cached_tokens.
      lastCacheRead = (tk.cache && tk.cache.read) || 0;
      if (lastCacheRead < cacheRead) lastCacheRead = cacheRead;
    }
    // Text arrives as parts; concatenate in order so a streamed answer and a
    // single-part answer are handled the same way.
    if (e.type === "text" && typeof p.text === "string") finalAnswer += p.text;
    if (String(e.type).includes("tool")) tools++;
  }
  cacheRead = lastCacheRead;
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
    cache_hit_pct: input ? (100 * cacheRead) / input : 0,
    last_step_tokens: ctx,
    event_types: eventTypes,
    ws,
  };
}

// ------------------------------------------------------------------ grade ----
function grade(task, runDir, res, wsDir) {
  const ansPath = path.join(runDir, "answer.txt");
  fs.writeFileSync(ansPath, res.final_answer || "", "utf8");
  const expect = (FIX[task.id] || {}).expect;
  const cmd = [PY, path.join(BENCH, "tools", "grade.py"),
    path.join(BENCH, "tasks", task.id + ".json"), wsDir, ansPath,
    "--out", path.join(runDir, "grade.json")];
  if (expect != null) cmd.push("--expect", String(expect));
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

const toRun = ONLY ? TASKS.filter((t) => ONLY.includes(t.id)) : TASKS;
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
    if (!v.pass) console.log("      why: " + v.why.slice(0, 200));
  }
}
fs.writeFileSync(path.join(RUNS, "summary.json"), JSON.stringify(summary, null, 2), "utf8");
const pass = summary.filter((s) => s.verdict && s.verdict.pass).length;
console.log(`\n${pass}/${summary.length} tasks passed`);