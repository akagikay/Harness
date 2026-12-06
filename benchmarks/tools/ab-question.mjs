// Ask the model what the harness should change.
//
//   node ab-question.mjs --client harness --only longhor-deepread-50
//   node ab-question.mjs                       # every run under target/bench/runs
//   node ab-question.mjs --dry-run            # build the prompt, print it, no API call
//   node ab-question.mjs --self-test          # prove the 429-retry path, zero API calls
//
// After a benchmark run the operator gets a table: pass/fail, tokens, seconds.
// What that table does not carry is the part only the model saw - the moment it
// needed something the harness did not give it and worked around the gap. Those
// are exactly the changes worth making, and they are invisible in the metrics,
// so this step asks the model directly and keeps the answers as data:
//
//   target/bench/runs/<client>/<taskId>/feedback.json   one run, one answer
//   target/bench/runs/feedback.md                       the roll-up
//
// The endpoint enforces a CONCURRENCY limit of 3 on the key (an observed
// failure: `429 {"error":{"message":"API key concurrent request limit exceeded
// (limit=3, usage=3)"}}`, which also surfaces as `Warning: Transient model
// stream error` in the harness's own history.json). Two consequences are built
// in here rather than discovered during a run:
//
//   1. at most 3 requests are in flight at once (--jobs), so this tool cannot
//      trip its own limit;
//   2. a 429 is RETRIED with exponential backoff - a rate-limited benchmark
//      step must not be recorded as a failure of the harness being measured.
//      `isRetryable` is read from the error body when the gateway provides it,
//      and `Retry-After` is honoured when it does.
//
// --self-test proves those paths against a local mock server that really does
// answer 429 first, so the retry code is exercised without spending a single
// token of the benchmark key.
import fs from "node:fs";
import path from "node:path";
import http from "node:http";
import { BENCH, CACHE, RUNS } from "../paths.mjs";
import { norm } from "./report.mjs";
import { acquire, releaseOnExit, sleep } from "./runlock.mjs";

const DEFAULT_MODEL = "qwen4-35b-a3b";
const DEFAULT_BASE = "https://api.schizodev.com/v1";

const argv = process.argv.slice(2);
const has = (f) => argv.includes("--" + f);
function arg(name, dflt) {
  const i = argv.indexOf("--" + name);
  return i >= 0 ? argv[i + 1] : dflt;
}

const USAGE = `ab-question.mjs - ask the model what the harness should change

  node ab-question.mjs [options]

Options
  --help                 this text
  --client <c>           harness | opencode | both        (default both)
  --only <taskId> ...    restrict to these task ids (space separated)
  --runs <dir>           run root                         (default target/bench/runs)
  --model <id>           ${DEFAULT_MODEL}
  --base <url>           ${DEFAULT_BASE}
  --jobs <n>             max concurrent requests          (default 3 = the key's limit)
  --max-attempts <n>     attempts per run before giving up (default 6)
  --base-delay <ms>      first backoff                    (default 1500)
  --max-delay <ms>       backoff ceiling                  (default 30000)
  --timeout <ms>         per-request timeout              (default 120000)
  --strict-retryable     retry a 429 ONLY when the body says isRetryable: true
  --force                re-ask runs that already have a feedback.json
  --dry-run              build everything, print one sample, write nothing
  --self-test            local mock 429s then 200; proves the retry path, 0 API calls
  --no-lock              skip the cross-process lock (other tools hold it while running)

Writes
  target/bench/runs/<client>/<taskId>/feedback.json
  target/bench/runs/feedback.md
`;

// ------------------------------------------------------------------ helpers --
const nowIso = () => new Date().toISOString();
const clip = (s, n) => (s == null ? "" : String(s).replace(/\s+/g, " ").trim().slice(0, n));
const group = (n) => String(Math.round(n)).replace(/\B(?=(\d{3})+(?!\d))/g, ",");

function readKey() {
  if (process.env.BENCH_KEY) return process.env.BENCH_KEY;
  if (process.env.BENCH_KEY_FILE) {
    try {
      return fs.readFileSync(process.env.BENCH_KEY_FILE, "utf8").trim();
    } catch (e) {
      throw new Error("BENCH_KEY_FILE " + process.env.BENCH_KEY_FILE + " unreadable: " + e.message);
    }
  }
  return null;
}

// --------------------------------------------------------------- the digest --
// What the model gets to review. Bounded on purpose: a full history.json is
// far larger than the answer is worth, and the point is to give the model the
// SHAPE of the run (what it called, what it was denied, what failed, what it
// had to work around), not a replay.
function digestHarness(runDir, result) {
  const hist = [];
  try {
    const h = JSON.parse(fs.readFileSync(path.join(runDir, "history.json"), "utf8"));
    if (Array.isArray(h)) hist.push(...h);
  } catch {}
  const d = {
    client: "harness",
    steps: result.steps ?? null,
    tool_calls: result.tool_calls ?? null,
    permission_prompts: result.permission_prompts ?? null,
    wall_secs: result.wall_secs ?? null,
    verdict: result.verdict || null,
    failed: result.failed || null,
    error: result.error || null,
    tokens: norm(result),
  };
  const toolHist = {};
  const failedCalls = [];
  const perms = [];
  const warnings = [];
  const seq = [];
  let compactions = 0;
  let finalAnswer = null;
  for (const e of hist) {
    const data = (e && e.data) || {};
    switch (e.type) {
      case "ToolCallStarted":
        seq.push(data.tool || "?");
        toolHist[data.tool || "?"] = toolHist[data.tool || "?"] || { calls: 0, failed: 0 };
        toolHist[data.tool || "?"].calls++;
        break;
      case "ToolCallFinished":
        toolHist[data.tool || "?"] = toolHist[data.tool || "?"] || { calls: 0, failed: 0 };
        if (data.success === false) {
          toolHist[data.tool || "?"].failed++;
          if (failedCalls.length < 8) {
            failedCalls.push({
              tool: data.tool,
              args: clip(JSON.stringify(data.args || {}), 200),
              output: clip(data.output, 300),
              ms: data.duration_ms ?? null,
            });
          }
        }
        break;
      case "PermissionRequested":
        // The operator auto-approved these; a denied/blocked tool is one of the
        // things worth asking the model about, so keep the descriptions.
        if (perms.length < 10) perms.push({ tool: data.tool, what: clip(data.description, 200) });
        break;
      case "MemoryCompacted":
        compactions++;
        break;
      case "Warning":
        if (warnings.length < 8) warnings.push(clip(data.message, 300));
        break;
      case "Error":
        if (warnings.length < 8) warnings.push(clip(JSON.stringify(data), 300));
        break;
      case "SessionCompleted":
        finalAnswer = data.final_answer ?? finalAnswer;
        break;
      default:
        break;
    }
  }
  d.compactions = compactions;
  d.tools_used = toolHist;
  d.tool_sequence = seq.slice(0, 80);
  if (seq.length > 80) d.tool_sequence_truncated = seq.length;
  d.failed_tool_calls = failedCalls;
  d.permission_prompts_seen = perms;
  d.warnings = warnings;
  d.final_answer_excerpt = clip(finalAnswer, 600);
  return d;
}

function digestOpencode(runDir, result) {
  const events = [];
  try {
    for (const line of fs.readFileSync(path.join(runDir, "events.jsonl"), "utf8").split(/\r?\n/)) {
      const s = line.trim();
      if (!s.startsWith("{")) continue;
      try {
        events.push(JSON.parse(s));
      } catch {}
    }
  } catch {}
  const d = {
    client: "opencode",
    steps: result.steps ?? null,
    tool_calls: result.tool_calls ?? null,
    wall_secs: result.wall_secs ?? null,
    exit_code: result.exit_code ?? null,
    verdict: result.verdict || null,
    failed: result.failed || null,
    error: result.error || null,
    tokens: norm(result),
  };
  const toolHist = {};
  const failedCalls = [];
  const seq = [];
  let answer = "";
  for (const e of events) {
    const p = e.part || {};
    if (e.type === "tool_use") {
      const name = p.tool || "?";
      seq.push(name);
      toolHist[name] = toolHist[name] || { calls: 0, failed: 0 };
      toolHist[name].calls++;
      const st = p.state || {};
      if (st.status && st.status !== "completed") {
        toolHist[name].failed++;
        if (failedCalls.length < 8) {
          failedCalls.push({
            tool: name,
            args: clip(JSON.stringify(st.input || {}), 200),
            output: clip(st.output ?? st.error, 300),
          });
        }
      }
    }
    if (e.type === "text" && typeof p.text === "string") answer += p.text;
    if (e.type === "error") {
      if (failedCalls.length < 8) failedCalls.push({ error: clip(JSON.stringify(p.error || p), 300) });
    }
  }
  d.tools_used = toolHist;
  d.tool_sequence = seq.slice(0, 80);
  d.failed_tool_calls = failedCalls;
  d.final_answer_excerpt = clip(answer, 600);
  return d;
}

// --------------------------------------------------------------- the prompt --
const SYSTEM = `You are reviewing ONE automated benchmark run of "the Harness": a
Rust agent runtime that drives an LLM over an HTTP API. The run was performed by
the model you are (or a model like you) inside that runtime, against the task in
"task". What follows is the run's own telemetry and a transcript DIGEST - it is
not a replay, so do not speculate about events that are not in it.

Answer ONLY with a single JSON object and no prose outside it:

{
  "missing": ["what the harness could have provided and did not", "..."],
  "annoying": ["what was annoying or had to be worked around", "..."],
  "changes": [{"area": "tool_surface|prompt|compaction|context|permissions|other",
               "change": "the concrete change",
               "evidence": "the line in the digest that motivates it"}],
  "one_line": "the single most valuable change, in one sentence"
}

Be concrete and cite the digest. At most 6 items per list; use [] where there is
nothing to say. Prefer changes to the RUNTIME (tools, prompt, compaction,
context handling), not to the model's own behaviour.`;

function buildMessages(digest, taskPrompt) {
  const brief = { ...digest };
  if (taskPrompt) brief.task = clip(taskPrompt, 500);
  const user =
    "One benchmark run, as JSON. Review it and answer with the JSON object the " +
    "system prompt asks for.\n\n" +
    "```json\n" +
    JSON.stringify(brief, null, 1).slice(0, 7000) +
    "\n```";
  return [
    { role: "system", content: SYSTEM },
    { role: "user", content: user },
  ];
}

// ------------------------------------------------------- HTTP with backoff ---
// A 429 here is a QUEUEING artefact, not a verdict on the harness being
// measured, so it is retried rather than recorded. `isRetryable` is honoured
// when the gateway supplies it; --strict-retryable makes it the only accepted
// reason to retry. Everything else (5xx, a dropped socket) is also transient and
// gets the same treatment, with the attempts recorded in feedback.json so a
// reviewer can see what happened.
function isRetryableFlag(json) {
  if (!json || typeof json !== "object") return null;
  if (typeof json.isRetryable === "boolean") return json.isRetryable;
  const e = json.error;
  if (e && typeof e === "object" && typeof e.isRetryable === "boolean") return e.isRetryable;
  return null;
}

function backoffMs(attempt, base, cap) {
  const raw = Math.min(cap, base * Math.pow(2, attempt - 1));
  const jittered = raw + raw * 0.25 * (Math.random() * 2 - 1); // +/-25%, so parallel callers do not sync
  return Math.max(50, Math.round(jittered));
}

function retryAfterMs(res, fallbackMs) {
  try {
    const h = res.headers.get("retry-after");
    if (!h) return fallbackMs;
    const secs = Number(h);
    if (Number.isFinite(secs)) return Math.max(secs * 1000, fallbackMs);
    const when = Date.parse(h);
    if (!Number.isNaN(when)) return Math.max(when - Date.now(), fallbackMs);
  } catch {}
  return fallbackMs;
}

export async function chatCompletion(o) {
  const {
    base,
    key,
    model,
    messages,
    temperature = 0.2,
    maxTokens = 1200,
    timeoutMs = 120000,
    maxAttempts = 6,
    baseDelayMs = 1500,
    maxDelayMs = 30000,
    strictRetryable = false,
    log = () => {},
  } = o;
  const url = base.replace(/\/+$/, "") + "/chat/completions";
  const headers = { "content-type": "application/json", authorization: "Bearer " + key };
  const body = { model, messages, temperature, max_tokens: maxTokens };
  const http = [];
  const backoff = [];

  for (let attempt = 1; attempt <= maxAttempts; attempt++) {
    const t0 = Date.now();
    let res;
    let raw;
    try {
      res = await fetch(url, {
        method: "POST",
        headers,
        body: JSON.stringify(body),
        signal: AbortSignal.timeout(timeoutMs),
      });
      raw = await res.text();
    } catch (e) {
      const msg = String((e && e.message) || e);
      http.push({ attempt, status: 0, error: msg, ms: Date.now() - t0 });
      if (attempt >= maxAttempts) {
        return { ok: false, error: `transport error after ${attempt} attempts: ${msg}`, http, backoff };
      }
      const wait = backoffMs(attempt, baseDelayMs, maxDelayMs);
      backoff.push(wait);
      log(`attempt ${attempt}: transport error (${msg}); retry in ${wait}ms`);
      await sleep(wait);
      continue;
    }

    let json = null;
    try {
      json = JSON.parse(raw);
    } catch {}
    if (res.status === 200) {
      return { ok: true, body: json, raw, attempts: attempt, http, backoff, ms: Date.now() - t0 };
    }

    http.push({ attempt, status: res.status, ms: Date.now() - t0, body: clip(raw, 400) });
    const flag = isRetryableFlag(json);
    const transient = res.status === 429 || res.status >= 500;
    const allowed = strictRetryable ? flag === true : true;
    const last = attempt >= maxAttempts;

    if (!transient) {
      return {
        ok: false,
        error: `HTTP ${res.status} (not retryable): ${clip(raw, 300)}`,
        http,
        backoff,
        body: json,
      };
    }
    if (!allowed) {
      return {
        ok: false,
        error: `HTTP ${res.status} with isRetryable:false - not retried: ${clip(raw, 300)}`,
        http,
        backoff,
        body: json,
      };
    }
    if (last) {
      return {
        ok: false,
        error: `gave up after ${attempt} attempts, last HTTP ${res.status}: ${clip(raw, 300)}`,
        http,
        backoff,
        body: json,
      };
    }
    const wait = Math.min(maxDelayMs, retryAfterMs(res, backoffMs(attempt, baseDelayMs, maxDelayMs)));
    backoff.push(wait);
    log(`attempt ${attempt}: HTTP ${res.status} (isRetryable=${flag}); retry in ${wait}ms`);
    await sleep(wait);
  }
  return { ok: false, error: "unreachable", http, backoff };
}

// -------------------------------------------------------------- limit pool ---
// The key's concurrency limit is 3, so 3 is also this tool's fan-out. Anything
// higher would manufacture the very 429 the retry path exists to survive.
async function mapLimit(items, limit, fn) {
  const out = new Array(items.length);
  let i = 0;
  async function worker() {
    while (i < items.length) {
      const k = i++;
      out[k] = await fn(items[k], k);
    }
  }
  await Promise.all(Array.from({ length: Math.max(1, Math.min(limit, items.length)) }, worker));
  return out;
}

// ------------------------------------------------------------------- parse ---
export function parseAnswer(raw) {
  if (typeof raw !== "string" || !raw.trim()) return { parsed: null, why: "empty answer" };
  const first = raw.indexOf("{");
  const last = raw.lastIndexOf("}");
  if (first < 0 || last < first) return { parsed: null, why: "no JSON object in the reply", raw };
  try {
    return { parsed: JSON.parse(raw.slice(first, last + 1)) };
  } catch (e) {
    return { parsed: null, why: "unparseable JSON: " + e.message, raw };
  }
}

// ------------------------------------------------------------ discovering runs
function discover(runsDir, clientFilter, only, force) {
  const out = [];
  let clients;
  try {
    clients = fs.readdirSync(runsDir).filter((c) => fs.statSync(path.join(runsDir, c)).isDirectory());
  } catch {
    return out;
  }
  for (const client of clients) {
    if (clientFilter !== "both" && client !== clientFilter) continue;
    if (!["harness", "opencode"].includes(client)) continue;
    const cd = path.join(runsDir, client);
    for (const taskId of fs.readdirSync(cd)) {
      const runDir = path.join(cd, taskId);
      if (!fs.statSync(runDir).isDirectory()) continue;
      if (only && !only.includes(taskId)) continue;
      const rf = path.join(runDir, "result.json");
      if (!fs.existsSync(rf)) continue;
      if (!force && fs.existsSync(path.join(runDir, "feedback.json"))) continue;
      let result;
      try {
        result = JSON.parse(fs.readFileSync(rf, "utf8"));
      } catch {
        continue;
      }
      out.push({ client, taskId, runDir, result });
    }
  }
  return out.sort((a, b) => a.taskId.localeCompare(b.taskId) || a.client.localeCompare(b.client));
}

// ------------------------------------------------------------------ ask one --
async function askOne(run, cfg, tasksById) {
  const { client, taskId, runDir, result } = run;
  const digest =
    client === "harness"
      ? digestHarness(runDir, result)
      : digestOpencode(runDir, result);
  const task = tasksById.get(taskId);
  if (task && task.prompt) digest.task = clip(task.prompt, 500);
  const messages = buildMessages(digest);

  const fbPath = path.join(runDir, "feedback.json");
  const feedback = {
    schema: "ab-question/1",
    client,
    taskId,
    family: task ? task.family : null,
    model: cfg.model,
    endpoint: cfg.base.replace(/\/+$/, "") + "/chat/completions",
    asked_at: nowIso(),
    request: {
      jobs: cfg.jobs,
      max_attempts: cfg.maxAttempts,
      strict_retryable: cfg.strictRetryable,
      attempts: 0,
      retried_429: 0,
      http: [],
      backoff_ms: [],
    },
    digest,
    messages,
    answer: null,
  };

  if (cfg.dryRun) {
    feedback.dry_run = true;
    return { feedback, dry: true, messages };
  }

  const log = (m) => console.error("    " + m);
  const res = await chatCompletion({
    base: cfg.base,
    key: cfg.key,
    model: cfg.model,
    messages,
    maxAttempts: cfg.maxAttempts,
    baseDelayMs: cfg.baseDelayMs,
    maxDelayMs: cfg.maxDelayMs,
    timeoutMs: cfg.timeoutMs,
    strictRetryable: cfg.strictRetryable,
    log,
  });
  feedback.request.attempts = res.attempts || (res.http && res.http.length) || 0;
  feedback.request.http = res.http || [];
  feedback.request.backoff_ms = res.backoff || [];
  feedback.request.retried_429 = (res.http || []).filter(
    (h) => h.status === 429 && h.attempt < feedback.request.attempts
  ).length;
  feedback.wall_ms = res.ms != null ? res.ms : null;

  if (!res.ok) {
    feedback.error = res.error;
    return { feedback, ok: false, error: res.error };
  }
  const content =
    res.body && res.body.choices && res.body.choices[0] && res.body.choices[0].message
      ? res.body.choices[0].message.content
      : null;
  feedback.usage = res.body ? res.body.usage || null : null;
  feedback.answer_raw = content;
  const parsed = parseAnswer(content);
  feedback.answer = parsed.parsed;
  if (!parsed.parsed) feedback.answer_parse_error = parsed.why;
  return { feedback, ok: true };
}

// ------------------------------------------------------------------ roll-up --
const AREAS = ["tool_surface", "prompt", "compaction", "context", "permissions", "other"];
// A naive tally, not an analysis: it tells the operator which words keep coming
// back, and the sections above it say what was actually meant.
const KEYWORDS = [
  "write_file", "read_file", "edit", "bash", "shell", "grep", "glob", "search",
  "todo", "subagent", "compaction", "compact", "context", "permission", "prompt",
  "token", "truncat", "retry", "rate limit", "429", "schema", "tool", "test",
  "sandbox", "output file", "timeout",
];

function listOf(v) {
  if (Array.isArray(v)) return v.filter((x) => typeof x === "string" && x.trim());
  if (typeof v === "string" && v.trim()) return [v];
  return [];
}

function loadAllFeedback(runsDir) {
  const out = [];
  let clients;
  try {
    clients = fs.readdirSync(runsDir).filter((c) => fs.statSync(path.join(runsDir, c)).isDirectory());
  } catch {
    return out;
  }
  for (const client of clients) {
    const cd = path.join(runsDir, client);
    let tasks;
    try {
      tasks = fs.readdirSync(cd);
    } catch {
      continue;
    }
    for (const taskId of tasks) {
      const f = path.join(cd, taskId, "feedback.json");
      if (!fs.existsSync(f)) continue;
      try {
        out.push({ client, taskId, fb: JSON.parse(fs.readFileSync(f, "utf8")) });
      } catch {}
    }
  }
  return out.sort((a, b) => a.taskId.localeCompare(b.taskId) || a.client.localeCompare(b.client));
}

function rollup(runsDir) {
  const all = loadAllFeedback(runsDir);
  const lines = [];
  const L = (s) => lines.push(s);
  const answered = all.filter((x) => x.fb.answer);
  const errored = all.filter((x) => !x.fb.answer);
  L("# What the model says to change");
  L("");
  L("Generated by `benchmarks/tools/ab-question.mjs` on " + nowIso() + ".");
  L("");
  L("- model: " + (all[0] ? all[0].fb.model : DEFAULT_MODEL) +
    (all[0] ? " (endpoint " + all[0].fb.endpoint + ")" : ""));
  L("- runs with an answer: " + answered.length + " (harness " +
    answered.filter((x) => x.client === "harness").length + ", opencode " +
    answered.filter((x) => x.client === "opencode").length + ")");
  L("- runs asked but unanswered: " + errored.length +
    (errored.length ? " (" + errored.map((x) => x.client + "/" + x.taskId).join(", ") + ")" : ""));
  L("");
  L("Every item below is the model's own words, tied to one run's telemetry. Read");
  L("them as leads to investigate, not as findings: no claim here has been checked");
  L("against the source, and a model explaining its own failure is a hypothesis.");
  L("");

  const tally = {};
  const areaTally = {};
  const bump = (obj, k) => {
    obj[k] = (obj[k] || 0) + 1;
  };

  for (const { client, taskId, fb } of all) {
    const a = fb.answer || {};
    const v = fb.digest && fb.digest.verdict;
    const verdict = v ? (v.pass ? "PASS" : "FAIL") : (fb.digest && fb.digest.error ? "ERR" : "?");
    const wall = fb.digest && fb.digest.wall_secs != null ? fb.digest.wall_secs.toFixed(1) + "s" : "-";
    L("## " + taskId + " / " + client + "  (" + verdict + ", " + wall +
      (fb.request && fb.request.attempts ? ", " + fb.request.attempts + " attempt(s)" : "") + ")");
    L("");
    if (fb.error) {
      L("**unanswered** - " + fb.error);
      L("");
      continue;
    }
    const missing = listOf(a.missing);
    const annoying = listOf(a.annoying);
    const changes = Array.isArray(a.changes) ? a.changes.filter((c) => c && typeof c === "object") : [];
    L("**What the harness could have provided and did not**");
    L("");
    if (missing.length) for (const m of missing) L("- " + m);
    else L("- (nothing)");
    L("");
    L("**What was annoying or had to be worked around**");
    L("");
    if (annoying.length) for (const m of annoying) L("- " + m);
    else L("- (nothing)");
    L("");
    L("**What it would change about the tool surface, the prompt, or the compaction**");
    L("");
    if (changes.length) {
      for (const c of changes) {
        const area = AREAS.includes(c.area) ? c.area : "other";
        bump(areaTally, area);
        L("- [" + area + "] " + (c.change || "(no change stated)") +
          (c.evidence ? "  \n  evidence: " + c.evidence : ""));
      }
    } else L("- (nothing)");
    L("");
    if (a.one_line) L("**One line:** " + a.one_line);
    L("");
    const text = [
      ...missing, ...annoying,
      ...changes.map((c) => [c.change, c.evidence].filter(Boolean).join(" ")),
      a.one_line || "",
    ].join(" ").toLowerCase();
    for (const k of KEYWORDS) if (text.includes(k)) bump(tally, k);
  }

  L("---");
  L("");
  L("## Recurring themes");
  L("");
  const areas = Object.entries(areaTally).sort((x, y) => y[1] - x[1]);
  if (areas.length) {
    L("By area (from the model's own `changes[].area`):");
    L("");
    for (const [k, n] of areas) L("- " + k + ": " + n + " of " + answered.length + " runs");
  } else {
    L("- no changes proposed");
  }
  L("");
  const words = Object.entries(tally).sort((x, y) => y[1] - x[1]);
  if (words.length) {
    L("By keyword (naive substring tally over the answers, " + answered.length + " runs):");
    L("");
    L("```");
    for (const [k, n] of words) L(k.padEnd(16) + n);
    L("```");
  }
  L("");
  L("---");
  L("");
  L("## How this was produced");
  L("");
  L("```");
  L("node benchmarks/tools/ab-question.mjs            # " + answered.length + " answered, " + errored.length + " unanswered");
  L("node benchmarks/tools/ab-question.mjs --dry-run  # inspect the prompt, spend nothing");
  L("node benchmarks/tools/ab-question.mjs --self-test  # prove the 429-retry path locally");
  L("```");
  L("");
  fs.writeFileSync(path.join(runsDir, "feedback.md"), lines.join("\n"), "utf8");
  return { all: all.length, answered: answered.length, errored: errored.length, file: path.join(runsDir, "feedback.md") };
}

// -------------------------------------------------------------- self-test ----
// A local mock gateway that really answers 429 first, then 200. The retry path
// exercised here is the SAME function the real run calls; only the URL differs.
// No API call is made and no key is needed, so this is safe to run any time.
const SCENARIOS = {
  retryThenOk: { failures: 2, maxAttempts: 5 },
  givesUp: { failures: 99, maxAttempts: 3 },
  notRetryable: { failures: 99, retryable: false, strict: true, maxAttempts: 5 },
  transportThenOk: { failures: 1, drop: true, maxAttempts: 4 },
};

function mockGateway() {
  const hits = {};
  const server = http.createServer((req, res) => {
    const u = new URL(req.url, "http://127.0.0.1");
    const m = /^\/([^/]+)\/chat\/completions$/.exec(u.pathname);
    if (req.method !== "POST" || !m) {
      res.writeHead(404, { "content-type": "application/json" });
      res.end(JSON.stringify({ error: { message: "not found" } }));
      return;
    }
    const id = decodeURIComponent(m[1]);
    const scenario = SCENARIOS[id];
    hits[id] = (hits[id] || 0) + 1;
    if (scenario.drop && hits[id] <= (scenario.failures || 0)) {
      res.socket.destroy(); // the other transient shape: a dropped connection
      return;
    }
    if (hits[id] <= (scenario.failures || 0)) {
      // The real gateway's shape, including the concurrency-limit message.
      res.writeHead(429, {
        "content-type": "application/json",
        "retry-after": "0",
      });
      res.end(
        JSON.stringify({
          error: {
            code: null,
            message: "API key concurrent request limit exceeded (limit=3, usage=3)",
            param: null,
            type: "rate_limit_error",
          },
          isRetryable: scenario.retryable !== false,
        })
      );
      return;
    }
    res.writeHead(200, { "content-type": "application/json" });
    res.end(
      JSON.stringify({
        id: "chatcmpl-mock",
        choices: [
          {
            index: 0,
            message: {
              role: "assistant",
              content: JSON.stringify({
                missing: ["mock: no retry-after hint on the 429"],
                annoying: ["mock: nothing"],
                changes: [
                  { area: "tool_surface", change: "mock change", evidence: "mock" },
                ],
                one_line: "mock",
              }),
            },
            finish_reason: "stop",
          },
        ],
        usage: { prompt_tokens: 42, completion_tokens: 7, total_tokens: 49 },
      })
    );
  });
  return { server, hits };
}

async function selfTest() {
  const { server, hits } = mockGateway();
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  const port = server.address().port;
  const base = "http://127.0.0.1:" + port;
  const results = [];
  const key = "sk-self-test-not-a-real-key";

  for (const [id, sc] of Object.entries(SCENARIOS)) {
    const before = hits[id] || 0;
    const res = await chatCompletion({
      base: base + "/" + id,
      key,
      model: DEFAULT_MODEL,
      messages: [{ role: "user", content: "self-test" }],
      maxAttempts: sc.maxAttempts,
      baseDelayMs: 40,
      maxDelayMs: 200,
      timeoutMs: 4000,
      strictRetryable: !!sc.strict,
      log: (m) => console.error("      " + id + ": " + m),
    });
    results.push({ id, sc, res, used: (hits[id] || 0) - before });
  }

  const checks = [];
  const add = (name, pass, detail) => checks.push({ name, pass, detail });
  const r1 = results.find((r) => r.id === "retryThenOk");
  add(
    "429 (isRetryable:true) x2 then 200 -> the step succeeds",
    !!(r1.res.ok && r1.used === 3 && r1.res.backoff.length === 2),
    `ok=${r1.res.ok}, mock server saw ${r1.used} requests, backoff=[${r1.res.backoff}]ms`
  );
  add(
    "the backoff is EXPONENTIAL (each wait >= the previous one)",
    r1.res.backoff.length === 2 && r1.res.backoff[1] >= r1.res.backoff[0],
    "waits=[" + r1.res.backoff.join(",") + "]ms"
  );
  const r2 = results.find((r) => r.id === "givesUp");
  add(
    "a persistent 429 fails LOUDLY after max attempts (never hangs, never passes silently)",
    !r2.res.ok && r2.used === 3 && /gave up after 3 attempts/.test(r2.res.error),
    `ok=${r2.res.ok}, mock server saw ${r2.used}, error="${r2.res.error}"`
  );
  const r3 = results.find((r) => r.id === "notRetryable");
  add(
    "a 429 with isRetryable:false is NOT retried under --strict-retryable",
    !r3.res.ok && r3.used === 1 && /isRetryable:false/.test(r3.res.error),
    `ok=${r3.res.ok}, mock server saw ${r3.used}, error="${r3.res.error}"`
  );
  const r4 = results.find((r) => r.id === "transportThenOk");
  add(
    "a dropped socket is retried, then succeeds",
    !!(r4.res.ok && r4.used >= 2),
    `ok=${r4.res.ok}, mock server saw ${r4.used}`
  );
  const parsed = parseAnswer(r1.res.body.choices[0].message.content);
  add(
    "an answer parses into the feedback schema",
    !!parsed.parsed && Array.isArray(parsed.parsed.missing) && Array.isArray(parsed.parsed.changes),
    "one_line=" + JSON.stringify(parsed.parsed && parsed.parsed.one_line)
  );

  console.log("ab-question.mjs --self-test: 0 real API calls, local mock gateway on 127.0.0.1:" + port);
  let failed = 0;
  for (const c of checks) {
    console.log("  " + (c.pass ? "PASS" : "FAIL") + "  " + c.name + "\n        " + c.detail);
    if (!c.pass) failed++;
  }
  console.log(failed ? "\n" + failed + " CHECK(S) FAILED" : "\nall " + checks.length + " checks passed");
  // close() stops listening and closeAllConnections() drops the keep-alive
  // sockets; without BOTH the mock server keeps the event loop alive and the
  // self-test never exits, which looks exactly like a hung test.
  server.close();
  server.closeAllConnections();
  process.exitCode = failed ? 1 : 0;
}

// -------------------------------------------------------------------- main ---
// Top-level await, like harness-drive.mjs: this is a script, not a library.
if (has("help") || has("h")) {
  console.log(USAGE);
} else if (has("self-test")) {
  await selfTest();
} else {
  const MODEL = arg("model", DEFAULT_MODEL);
  const BASE = arg("base", DEFAULT_BASE);
  const RUNS_DIR = arg("runs", RUNS);
  const CLIENT = arg("client", "both");
  const ONLY = argv.includes("--only")
    ? argv.slice(argv.indexOf("--only") + 1).filter((a) => !a.startsWith("--"))
    : null;
  const JOBS = Math.max(1, Number(arg("jobs", 3)));
  const MAX_ATTEMPTS = Math.max(1, Number(arg("max-attempts", 6)));
  const BASE_DELAY = Number(arg("base-delay", 1500));
  const MAX_DELAY = Number(arg("max-delay", 30000));
  const TIMEOUT = Number(arg("timeout", 120000));
  const STRICT = has("strict-retryable");
  const DRY = has("dry-run");
  const FORCE = has("force");
  const NOLOCK = has("no-lock");

  let key = null;
  try {
    key = readKey();
  } catch (e) {
    console.error("ab-question: " + e.message);
    process.exit(2);
  }
  if (!key && !DRY) {
    console.error(
      "ab-question: set BENCH_KEY or BENCH_KEY_FILE - asking a model with no key gets no answer"
    );
    process.exit(2);
  }

  // The task manifest is optional metadata: it supplies the family for the
  // roll-up and the task prompt for the digest. A run dir without a manifest
  // entry is still asked about.
  let tasksById = new Map();
  try {
    const T = JSON.parse(fs.readFileSync(path.join(BENCH, "tasks.json"), "utf8"));
    tasksById = new Map(T.map((t) => [t.id, t]));
  } catch {}

  const cfg = {
    model: MODEL,
    base: BASE,
    key,
    jobs: JOBS,
    maxAttempts: MAX_ATTEMPTS,
    baseDelayMs: BASE_DELAY,
    maxDelayMs: MAX_DELAY,
    timeoutMs: TIMEOUT,
    strictRetryable: STRICT,
    dryRun: DRY,
  };

  const runs = discover(RUNS_DIR, CLIENT, ONLY, FORCE);
  if (!runs.length) {
    const r = rollup(RUNS_DIR);
    console.log(
      "nothing to ask about (no result.json" +
        (FORCE ? "" : " without a feedback.json") +
        " under " + RUNS_DIR + "). Roll-up rebuilt: " + r.file +
        " (" + r.answered + " answered, " + r.errored + " unanswered)"
    );
  } else if (DRY) {
    // Everything is built and one sample is printed; nothing is written and no
    // request is sent, so the prompt can be reviewed before it costs anything.
    const first = runs[0];
    const { feedback, messages } = await askOne(first, cfg, tasksById);
    console.log("ab-question.mjs --dry-run: no request sent, nothing written\n");
    console.log("run: " + first.client + "/" + first.taskId + "  (" + runs.length + " run(s) would be asked)\n");
    console.log("--- system prompt ---\n" + messages[0].content + "\n");
    console.log("--- user prompt ---\n" + messages[1].content + "\n");
    console.log("--- feedback.json that would be written (minus the answer) ---");
    console.log(JSON.stringify({ ...feedback, messages: "[" + messages.length + " messages, printed above]" }, null, 1));
  } else {
    // The SAME lock the runner takes: it lives beside the key it protects
    // (target/bench), NOT next to --runs, because what must not overlap is use
    // of the key, not a directory. Two things talking to that key at once spend
    // its concurrency limit of 3 on each other.
    let lock = null;
    if (!NOLOCK) {
      try {
        lock = await acquire({
          path: path.join(CACHE, "bench-run.lock"),
          label: "ab-question.mjs (a benchmark key user)",
        });
      } catch (e) {
        console.error("ab-question: " + e.message);
        process.exit(3);
      }
      releaseOnExit(lock);
    }

    console.log(
      "asking " + MODEL + " at " + BASE + " about " + runs.length + " run(s)" +
        "  [jobs=" + JOBS + ", max_attempts=" + MAX_ATTEMPTS +
        (STRICT ? ", strict-retryable" : "") +
        (NOLOCK ? ", lock disabled]" : ", lock held]")
    );
    const t0 = Date.now();
    const out = await mapLimit(runs, JOBS, async (run) => ({ run, ...(await askOne(run, cfg, tasksById)) }));
    let answered = 0;
    for (const r of out) {
      if (!r || !r.feedback) continue;
      const fbPath = path.join(r.run.runDir, "feedback.json");
      fs.mkdirSync(path.dirname(fbPath), { recursive: true });
      fs.writeFileSync(fbPath, JSON.stringify(r.feedback, null, 2), "utf8");
      const a = r.feedback.answer || {};
      const tag = r.ok ? "ok" : "ERROR";
      if (r.ok) answered++;
      console.log(
        "  " + r.run.taskId.padEnd(24) + r.run.client.padEnd(9) + tag.padEnd(6) +
          (r.feedback.request.attempts || 1) + " attempt(s)" +
          (r.feedback.request.retried_429 ? ", " + r.feedback.request.retried_429 + " x 429 retried" : "") +
          "  -> " + fbPath
      );
      if (r.error) console.log("      " + r.error);
      if (a.one_line) console.log("      one_line: " + a.one_line);
    }
    const r = rollup(RUNS_DIR);
    console.log(
      "\n" + answered + "/" + runs.length + " run(s) answered in " +
        ((Date.now() - t0) / 1000).toFixed(1) + "s\n" +
        "roll-up: " + r.file + "  (" + r.answered + " answered, " + r.errored + " unanswered on disk)"
    );
    if (answered === 0) process.exitCode = 1;
  }
}