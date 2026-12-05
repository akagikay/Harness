// Bisect WHY opencode's request gets a plain 404 from NVIDIA when a hand-built
// request to the identical URL returns 200.
//
// Method: replay the exact captured body, toggling ONE variable at a time, and
// record the status each variant gets. The variable that turns a 404 into a 200
// is the cause.
import fs from "node:fs";
import https from "node:https";

const KEY = fs.readFileSync(process.env.NVIDIA_KEY_FILE, "utf8").trim();
const CAPTURED = fs.readFileSync(process.env.PROXY_DUMP, "utf8");

// Pull the first captured JSON block out of the dump file.
function firstBlock() {
  const re = /=====[^\n]*=====\n([\s\S]*?)\n=====/g;
  let m;
  const blocks = [];
  while ((m = re.exec(CAPTURED)) !== null) blocks.push(m[1]);
  if (!blocks.length) {
    // single trailing block
    const i = CAPTURED.indexOf("=====");
    if (i >= 0) {
      const nl = CAPTURED.indexOf("\n", i);
      blocks.push(CAPTURED.slice(nl + 1).trim());
    }
  }
  // prefer the smallest block (the no-tools one)
  return blocks.sort((a, b) => a.length - b.length)[0];
}

const base = JSON.parse(firstBlock());

function post(body, headers, label) {
  return new Promise((resolve) => {
    const payload = JSON.stringify(body);
    const h = { "content-type": "application/json", authorization: "Bearer " + KEY, ...headers };
    const req = https.request(
      {
        method: "POST",
        hostname: "integrate.api.nvidia.com",
        port: 443,
        path: "/v1/chat/completions",
        headers: { ...h, "content-length": Buffer.byteLength(payload) },
      },
      (r) => {
        const chunks = [];
        r.on("data", (c) => chunks.push(c));
        r.on("end", () => {
          const txt = Buffer.concat(chunks).toString("utf8");
          const usage = (() => {
            try { return JSON.stringify(JSON.parse(txt).usage); } catch { return ""; }
          })();
          console.log(
            `${String(r.statusCode).padStart(4)}  ${label.padEnd(46)} ${usage ? "usage=" + usage : txt.slice(0, 60)}`
          );
          resolve(r.statusCode);
        });
      }
    );
    req.on("error", (e) => { console.log(`ERR   ${label.padEnd(46)} ${e.message}`); resolve(0); });
    req.end(payload);
  });
}

console.log("captured body keys:", Object.keys(base).join(", "));
console.log("captured model     :", base.model);
console.log("captured max_tokens:", base.max_tokens);
console.log("captured n_messages:", base.messages.length);
console.log("\n=== one variable at a time ===");

const variants = [];
variants.push(["control: exactly as captured", base, {}]);
variants.push(["max_tokens: 8", { ...base, max_tokens: 8 }, {}]);
variants.push(["max_tokens: 4096", { ...base, max_tokens: 4096 }, {}]);
variants.push(["no max_tokens at all", (() => { const b = { ...base }; delete b.max_tokens; return b; })(), {}]);
variants.push(["stream: false", { ...base, stream: false }, {}]);
variants.push(["opencode's extra headers", base, {
  "user-agent": "opencode/1.19.6 ai-sdk/provider-utils/4.0.23 runtime/bun/1.4.4",
  "http-referer": "https://opencode.ai/",
  "x-billing-invoke-origin": "OpenCode",
  "x-title": "opencode",
}]);
variants.push(["accept-encoding br,zstd", base, { "accept-encoding": "gzip, deflate, br, zstd" }]);
variants.push(["model -> stepfun-ai/step-5-preview", { ...base, model: "stepfun-ai/step-5-preview" }, {}]);
variants.push(["only 1 user message, no system", { ...base, messages: [{ role: "user", content: "Reply with exactly: PING" }], max_tokens: 8 }, {}]);

for (const [label, body, headers] of variants) {
  await post(body, headers, label);
}