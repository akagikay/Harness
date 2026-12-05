// A logging reverse proxy: opencode -> this -> NVIDIA.
// Purpose: capture the EXACT request opencode sends when a raw curl to the same
// URL succeeds, so a gateway rejection can be diagnosed from evidence.
//
// Two fixes over the first draft:
//   1. the request body is BUFFERED and re-sent with `end(body)`; the old code
//      drained the stream with async iteration and then called `req.pipe(out)`,
//      which pipes nothing and made the upstream reset with ECONNRESET
//   2. the upstream RESPONSE is streamed straight back, because the benchmark
//      measures time-to-first-token and buffering the SSE stream would hide it
import http from "node:http";
import https from "node:https";
import fs from "node:fs";
import { URL } from "node:url";

const LISTEN = Number(process.env.PROXY_PORT || 8765);
const UPSTREAM = process.env.PROXY_UPSTREAM || "https://integrate.api.nvidia.com/v1";

const server = http.createServer(async (req, res) => {
  const chunks = [];
  for await (const c of req) chunks.push(c);
  const body = Buffer.concat(chunks);
  const url = new URL(UPSTREAM + req.url);
  const stamp = new Date().toISOString();
  const safe = { ...req.headers };
  if (safe.authorization) safe.authorization = "Bearer ***" + String(safe.authorization).slice(-6);
  let parsed = null;
  try {
    parsed = JSON.parse(body.toString("utf8"));
  } catch {}
  const toolNames = parsed && Array.isArray(parsed.tools) ? parsed.tools.map((t) => t.function && t.function.name) : [];
  console.log(`\n=== [${stamp}] ${req.method} ${req.url} ${body.length}B ===`);
  if (process.env.PROXY_DUMP && body.length) {
    fs.appendFileSync(
      process.env.PROXY_DUMP,
      `\n=====${stamp} ${body.length}B=====\n${body.toString("utf8")}\n`
    );
    console.log("  (raw body dumped)");
  }
  if (parsed) {
    console.log(
      "  body:", JSON.stringify({
        model: parsed.model,
        max_tokens: parsed.max_tokens,
        stream: parsed.stream,
        n_tools: toolNames.length,
        tools: toolNames,
      })
    );
  }
  const headers = { ...req.headers, host: url.hostname, "content-length": body.length };
  const out = https.request(
    {
      method: req.method,
      hostname: url.hostname,
      port: 443,
      path: url.pathname + url.search,
      headers,
    },
    (r) => {
      console.log(`  --> upstream ${r.statusCode}  nvcf-error-source=${r.headers["nvcf-error-source"] || "-"}`);
      if (r.statusCode !== 200) {
        const eb = [];
        r.on("data", (c) => eb.push(c));
        r.on("end", () => console.log("  --> error body:", Buffer.concat(eb).toString("utf8").slice(0, 400)));
        r.on("end", () => res.writeHead(r.statusCode).end(Buffer.concat(eb)));
        return;
      }
      res.writeHead(r.statusCode, { "content-type": r.headers["content-type"] || "application/json" });
      r.pipe(res);
    }
  );
  out.on("error", (e) => {
    console.log("  --> upstream FAILED:", e.message);
    try { res.writeHead(502).end(JSON.stringify({ error: e.message })); } catch {}
  });
  out.end(body);
});

server.listen(LISTEN, "127.0.0.1", () => console.log(`proxy listening on http://127.0.0.1:${LISTEN}`));