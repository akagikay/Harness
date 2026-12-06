// A faithful, dependency-free port of the compaction path in
// `src/engine/context.rs`, so a task's compaction count can be MEASURED before
// any model is called. Same reason `estimate-context.mjs` exists: compaction
// fires on an ESTIMATE, so the estimate can be replayed offline.
//
// What is ported 1:1 (line-for-line, same order, same constants):
//   weighted_text_units            -> weightedUnits
//   estimate_message_tokens         -> estimateMessageTokens
//   truncate_tool_output            -> truncateToolOutput
//   smart_prune_tool_output         -> smartPruneToolOutput
//   partition_atomic_group_ranges   -> partitionAtomicGroupRanges
//   compact_messages_with_extra     -> compactMessages  (tiers 0-2, pair-safe
//                                     fold, the wave-8E-1d recent-window
//                                     escape hatch, and the Some()/None gate)
//   trigger_tokens_for              -> triggerTokens
//
// TWO documented approximations, both of which err toward FEWER simulated
// compactions (so a task that clears 50 here clears 50 for real):
//
//  1. `build_working_memory_block` is modelled as "always hits the 1200-char
//     cap". The real block is capped at WORKING_MEMORY_MAX_CHARS = 1200 and its
//     buckets (4 goals @140, 6 files, 8 tools, 5 open-context @110) overflow
//     that cap in every read-loop we care about, so the cap is the norm. Modelling
//     the cap over-states the summary's token cost, which under-states the
//     tokens each fold reclaims.
//  2. `json_aware_prune` is modelled as "never fires". Every long-horizon
//     fixture this sim is used on is deliberately NON-JSON prose, and the sim
//     asserts that `JSON.parse` fails on each file before using its numbers, so
//     the approximation is never consulted for a task it grades.
//
// Deliberately NOT modelled: the model's own reasoning traces (tier 0 deletes
// old ones, and they only appear if the runtime stores them), the API's real
// tokenizer, and the system prompt (a `--system-tokens` scalar is added instead).
import { Buffer } from "node:buffer";

export const WORKING_MEMORY_PREFIX = "[COMPRESSED WORKING MEMORY]";
export const ALT_WORKING_MEMORY_PREFIX = "[COMPACTED WORKING MEMORY]";
export const WORKING_MEMORY_MAX_CHARS = 1200;
export const SUPERSEDED_TOMBSTONE = "[Superseded by later identical call]";
export const MESSAGE_TOKEN_OVERHEAD = 6;

// ---------------------------------------------------------------- helpers ----
export function blen(s) {
  return Buffer.byteLength(s, "utf8");
}

export function weightedUnits(s) {
  const bytes = blen(s);
  if (bytes === 0) return 0;
  const chars = [...s].length;
  if (bytes === chars) return chars;
  return Math.ceil((chars + bytes) / 2);
}

export function estimateMessageTokens(msg) {
  let units = weightedUnits(msg.role);
  if (msg.content) units += weightedUnits(msg.content);
  let mediaTokens = 0;
  for (const att of msg.attachments || []) {
    if (att.text_content != null) {
      units += weightedUnits(att.text_content) + weightedUnits(att.name || "");
    } else {
      mediaTokens += att.kind === "video" ? 1024 : att.kind === "audio" ? 512 : att.kind === "image" ? 256 : 64;
    }
  }
  if (msg.reasoning_content) units += weightedUnits(msg.reasoning_content);
  if (msg.tool_call_id) units += weightedUnits(msg.tool_call_id);
  if (msg.tool_calls && msg.tool_calls.length) {
    // serde_json::to_string(&Vec<ToolCall>) key order: id, type, function{name, arguments}
    units += weightedUnits(JSON.stringify(msg.tool_calls));
  }
  return Math.ceil((units * 2) / 7) + mediaTokens + MESSAGE_TOKEN_OVERHEAD;
}

export function estimateMessagesTokens(messages) {
  return messages.reduce((a, m) => a + estimateMessageTokens(m), 0);
}

export function isWorkingMemoryMsg(msg) {
  const c = msg.content;
  return c != null && (c.startsWith(WORKING_MEMORY_PREFIX) || c.startsWith(ALT_WORKING_MEMORY_PREFIX));
}

export function truncateToolOutput(raw, maxToolOutputBytes) {
  const limit = Math.max(maxToolOutputBytes, 64);
  if (blen(raw) <= limit) return raw;
  const half = Math.max(Math.floor(limit / 2), 1);
  const head = sliceBytes(raw, 0, half);
  const tail = sliceBytes(raw, blen(raw) - half, blen(raw));
  const omitted = blen(raw) - blen(head) - blen(tail);
  return (
    head +
    "\n\n[... Harness notice: " +
    omitted +
    " bytes truncated for resource efficiency ...]\n\n" +
    tail
  );
}

function sliceBytes(s, from, to) {
  // All fixture text is ASCII; this is exact for it and safe (never splits a
  // code point) for anything else, which is what floor/ceil_char_boundary does.
  if (from >= to) return "";
  let i = 0;
  let start = -1;
  for (const ch of s) {
    const next = i + blen(ch);
    if (start < 0 && next > from) start = i;
    if (next >= to) return s.slice(charIndex(s, start), charIndex(s, i + blen(ch)));
    i = next;
  }
  return start >= 0 ? s.slice(charIndex(s, start)) : "";
}
function charIndex(s, byteOffset) {
  let bytes = 0;
  let idx = 0;
  for (const ch of s) {
    if (bytes >= byteOffset) return idx;
    bytes += blen(ch);
    idx += ch.length;
  }
  return s.length;
}

// ------------------------------------------------------- prune (tier 2) ------
function snapCleanEnd(line, budget) {
  if (line.length <= budget) return line.length;
  const cut = line.lastIndexOf(" ", budget);
  return cut > 0 ? cut : budget;
}
function snapCleanStart(line, budget) {
  if (line.length <= budget) return 0;
  const cut = line.indexOf(" ", budget);
  return cut >= 0 ? cut + 1 : budget;
}

function splitLines(raw) {
  // Rust's str::lines(): split on '\n', drop a trailing '\r'.
  const out = raw.split("\n");
  if (out.length && out[out.length - 1] === "") out.pop();
  return out.map((l) => (l.endsWith("\r") ? l.slice(0, -1) : l));
}

export function smartPruneToolOutput(raw, pruneLimit) {
  if (blen(raw) <= pruneLimit) return null;
  // Approximation 2: json_aware_prune never fires (asserted by the caller).
  const keepBudget = Math.min(Math.max(pruneLimit, 80), 900);
  const headBudget = Math.floor(keepBudget / 2);
  const tailBudget = keepBudget - headBudget;

  const lines = splitLines(raw);
  const totalLines = lines.length;
  let head;
  let tail;
  let keptLines;
  if (totalLines >= 4) {
    const headLines = [];
    let headBytes = 0;
    let headEndLine = 0;
    for (let idx = 0; idx < lines.length; idx++) {
      const line = lines[idx];
      const needed = blen(line) + (headLines.length > 0 ? 1 : 0);
      if (headLines.length === 0 || headBytes + needed <= headBudget) {
        if (blen(line) > headBudget && headLines.length === 0) {
          headLines.push(line.slice(0, snapCleanEnd(line, headBudget)));
          headEndLine = idx + 1;
          break;
        }
        headLines.push(line);
        headBytes += needed;
        headEndLine = idx + 1;
      } else break;
    }
    const tailLinesRev = [];
    let tailBytes = 0;
    for (let idx = lines.length - 1; idx >= 0; idx--) {
      if (idx < headEndLine) break;
      const line = lines[idx];
      const needed = blen(line) + (tailLinesRev.length > 0 ? 1 : 0);
      if (tailLinesRev.length === 0 || tailBytes + needed <= tailBudget) {
        if (blen(line) > tailBudget && tailLinesRev.length === 0) {
          tailLinesRev.push(line.slice(snapCleanStart(line, blen(line) - tailBudget)));
          break;
        }
        tailLinesRev.push(line);
        tailBytes += needed;
      } else break;
    }
    tailLinesRev.reverse();
    keptLines = headLines.length + tailLinesRev.length;
    head = headLines.join("\n");
    tail = tailLinesRev.join("\n");
  } else {
    let headEnd = snapCleanEnd(raw, Math.min(headBudget, blen(raw)));
    let tailStart = snapCleanStart(raw, Math.max(0, blen(raw) - tailBudget));
    if (headEnd >= tailStart) return null;
    if (raw.indexOf("\n") >= 0 && raw.indexOf("\n") < headBudget) headEnd = Math.max(headEnd, raw.indexOf("\n"));
    const lastNl = raw.lastIndexOf("\n");
    if (lastNl >= 0 && blen(raw) - lastNl < tailBudget) tailStart = Math.min(tailStart, lastNl + 1);
    if (headEnd >= tailStart) return null;
    head = raw.slice(0, headEnd).replace(/\r+$/, "");
    tail = raw.slice(tailStart).replace(/^\r+/, "");
    keptLines = splitLines(head).length + splitLines(tail).length;
  }
  const omittedBytes = blen(raw) - blen(head) - blen(tail);
  const omittedLines = totalLines - keptLines;
  const compacted = head + "\n[Tool output compacted: omitted " + omittedBytes + " bytes, " + omittedLines + " lines]\n" + tail;
  return blen(compacted) < blen(raw) ? compacted : null;
}

// ------------------------------------------------------------- dedupe -------
function isDeduplicatableReadonlyCall(name) {
  return name === "read_file" || name === "grep_search" || name === "list_dir" || name === "web_search";
}
function canonicalToolArgs(rawArgs) {
  // canonical_json_value sorts object keys; JSON.parse keeps insertion order, so
  // sort explicitly.
  return JSON.stringify(sortKeys(JSON.parse(rawArgs)));
}
function sortKeys(v) {
  if (Array.isArray(v)) return v.map(sortKeys);
  if (v && typeof v === "object") {
    const out = {};
    for (const k of Object.keys(v).sort()) out[k] = sortKeys(v[k]);
    return out;
  }
  return v;
}

export function partitionAtomicGroupRanges(items, messages) {
  const groups = [];
  let i = 0;
  while (i < items.length) {
    const msg = messages[items[i]];
    if (msg.role === "assistant" && msg.tool_calls && msg.tool_calls.length) {
      let end = i + 1;
      while (end < items.length && messages[items[end]].role === "tool") end++;
      groups.push([i, end]);
      i = end;
    } else if (msg.role === "tool") {
      if (groups.length) groups[groups.length - 1][1] = i + 1;
      else groups.push([i, i + 1]);
      i++;
    } else {
      groups.push([i, i + 1]);
      i++;
    }
  }
  return groups;
}

// ------------------------------------------------------------- compaction ----
export function triggerTokens(mem) {
  return Math.max(Math.floor((mem.max_context_tokens * Math.min(Math.max(mem.auto_compact_threshold_pct, 1), 100)) / 100), 1);
}

export const DEFAULT_MEMORY_CONFIG = {
  max_context_tokens: 262144,
  auto_compact_threshold_pct: 78,
  preserve_recent_messages: 8,
  prune_tool_outputs_over_bytes: 2048,
  summarize_compacted_turns: true,
  enable_working_memory: true,
};

function buildWorkingMemoryBlock() {
  // Approximation 1: the block always lands on the 1200-char cap.
  return WORKING_MEMORY_PREFIX + "\n" + "x".repeat(WORKING_MEMORY_MAX_CHARS);
}

/**
 * Port of `compact_messages_with_extra`. Mutates `messages` in place.
 * Returns a CompactionReport or null.
 */
export function compactMessages(messages, mem, force, extraTokens) {
  const pruneLimit = mem.prune_tool_outputs_over_bytes;
  const perMsg = messages.map(estimateMessageTokens);
  const beforeTokens = perMsg.reduce((a, b) => a + b, 0);
  const trigger = triggerTokens(mem);
  const convBudget = Math.max(0, trigger - extraTokens);
  if (!force && beforeTokens + extraTokens <= trigger) return null;
  if (messages.length === 0) return null;

  const startIdx = messages[0] && messages[0].role === "system" && !isWorkingMemoryMsg(messages[0]) ? 1 : 0;
  const preserve = mem.preserve_recent_messages;
  let recentStart = preserve === 0 ? messages.length : Math.max(messages.length - preserve, startIdx);
  const pairSafeFloor = startIdx + 1;
  while (recentStart > pairSafeFloor && recentStart < messages.length && messages[recentStart].role === "tool") {
    recentStart--;
  }

  let userRequestIdx = -1;
  for (let i = startIdx; i < recentStart; i++) {
    if (messages[i].role === "user" && !isWorkingMemoryMsg(messages[i])) {
      userRequestIdx = i;
      break;
    }
  }
  const middleStart = userRequestIdx >= 0 ? userRequestIdx + 1 : startIdx;
  const heldOut = messages.slice(startIdx, middleStart).filter((m) => !isWorkingMemoryMsg(m));
  const heldSum = heldOut.reduce((a, m) => a + estimateMessageTokens(m), 0);

  let prunedOutputs = 0;
  for (let i = startIdx; i < recentStart; i++) {
    if (messages[i].reasoning_content != null) messages[i].reasoning_content = null;
  }

  // Tier 1: dedupe stale identical read-only calls.
  const callInfoById = new Map();
  const latestReadonlySeq = new Map();
  let seqOrder = 0;
  for (let i = startIdx; i < messages.length; i++) {
    const msg = messages[i];
    if (msg.role !== "assistant" || !msg.tool_calls) continue;
    for (const tc of msg.tool_calls) {
      seqOrder++;
      if (isDeduplicatableReadonlyCall(tc.function.name)) {
        const canon = canonicalToolArgs(tc.function.arguments);
        latestReadonlySeq.set(tc.function.name + "\u0000" + canon, seqOrder);
        callInfoById.set(tc.id, { name: tc.function.name, canon, seq: seqOrder });
      }
    }
  }
  for (let i = startIdx; i < recentStart; i++) {
    const msg = messages[i];
    if (msg.role !== "tool" || !msg.tool_call_id) continue;
    const info = callInfoById.get(msg.tool_call_id);
    if (!info) continue;
    const latest = latestReadonlySeq.get(info.name + "\u0000" + info.canon);
    if (latest != null && latest > info.seq && msg.content != null && msg.content !== SUPERSEDED_TOMBSTONE && blen(msg.content) > blen(SUPERSEDED_TOMBSTONE)) {
      msg.content = SUPERSEDED_TOMBSTONE;
      prunedOutputs++;
    }
  }

  // Tier 2: line-aware head+tail prune of oversized older tool outputs.
  for (let i = startIdx; i < recentStart; i++) {
    const msg = messages[i];
    if (msg.content == null || msg.content === SUPERSEDED_TOMBSTONE) continue;
    if (blen(msg.content) > pruneLimit) {
      const compacted = smartPruneToolOutput(msg.content, pruneLimit);
      if (compacted) {
        msg.content = compacted;
        prunedOutputs++;
      }
    }
  }
  for (let i = startIdx; i < recentStart; i++) perMsg[i] = estimateMessageTokens(messages[i]);
  const postStage1 = perMsg.reduce((a, b) => a + b, 0);
  const suffixLen = messages.length - recentStart;

  const existingWms = [];
  const middleIdx = [];
  for (let i = startIdx; i < recentStart; i++) {
    if (isWorkingMemoryMsg(messages[i])) existingWms.push(messages[i].content);
    else if (i >= middleStart) middleIdx.push(i);
  }
  const mergedExistingWm = existingWms.length ? existingWms.join("\n") : null;
  const groups = partitionAtomicGroupRanges(middleIdx, messages);
  let messagesFolded = 0;
  const shouldFold =
    groups.length > 0 && (postStage1 + extraTokens > trigger || (force && groups.length > 2));
  const shouldMergeRedundantWm = existingWms.length > 1;

  if (shouldFold) {
    const minFold = force && groups.length > 2 ? groups.length - 2 : 1;
    const prefix = [0];
    for (const v of perMsg) prefix.push(prefix[prefix.length - 1] + v);
    const systemSum = prefix[startIdx] + heldSum;
    const suffixSum = prefix[messages.length] - prefix[recentStart];
    const groupSums = groups.map(([ga, gb]) => {
      let s = 0;
      for (let k = ga; k < gb; k++) s += perMsg[middleIdx[k]];
      return s;
    });
    const groupSuffix = new Array(groups.length + 1).fill(0);
    for (let g = groups.length - 1; g >= 0; g--) groupSuffix[g] = groupSuffix[g + 1] + groupSums[g];
    let foldCount = Math.min(minFold, groups.length);
    while (foldCount <= groups.length) {
      const candidate = mem.enable_working_memory ? { role: "user", content: buildWorkingMemoryBlock() } : null;
      const est =
        systemSum +
        groupSuffix[foldCount] +
        suffixSum +
        (candidate ? estimateMessageTokens(candidate) : 0);
      if (est <= convBudget || foldCount === groups.length) break;
      foldCount++;
    }
    messagesFolded = groups.slice(0, foldCount).reduce((a, [ga, gb]) => a + (gb - ga), 0);
    const rebuilt = [];
    for (const m of messages.slice(0, startIdx)) rebuilt.push(m);
    for (const m of heldOut) rebuilt.push(m);
    const wm = { role: "user", content: buildWorkingMemoryBlock() };
    if (mem.enable_working_memory) {
      rebuilt.push(wm);
    }
    for (let g = foldCount; g < groups.length; g++) {
      for (let k = groups[g][0]; k < groups[g][1]; k++) rebuilt.push(messages[middleIdx[k]]);
    }
    for (let i = recentStart; i < messages.length; i++) rebuilt.push(messages[i]);
    messages.length = 0;
    for (const m of rebuilt) messages.push(m);
  } else if (shouldMergeRedundantWm) {
    const rebuilt = [];
    for (const m of messages.slice(0, startIdx)) rebuilt.push(m);
    for (const m of heldOut) rebuilt.push(m);
    if (mem.enable_working_memory) rebuilt.push({ role: "user", content: buildWorkingMemoryBlock() });
    for (const mi of middleIdx) rebuilt.push(messages[mi]);
    for (let i = recentStart; i < messages.length; i++) rebuilt.push(messages[i]);
    messages.length = 0;
    for (const m of rebuilt) messages.push(m);
  }

  let afterTokens =
    shouldFold || shouldMergeRedundantWm ? estimateMessagesTokens(messages) : postStage1;

  if (!force && suffixLen > 0 && afterTokens + extraTokens > trigger) {
    const recentFrom = messages.length - suffixLen;
    let recentPruned = 0;
    for (let i = recentFrom; i < messages.length; i++) {
      const msg = messages[i];
      if (msg.role !== "tool" || msg.content == null) continue;
      if (msg.content !== SUPERSEDED_TOMBSTONE && blen(msg.content) > pruneLimit) {
        const compacted = smartPruneToolOutput(msg.content, pruneLimit);
        if (compacted) {
          msg.content = compacted;
          recentPruned++;
        }
      }
    }
    if (recentPruned > 0) {
      prunedOutputs += recentPruned;
      afterTokens = estimateMessagesTokens(messages);
    }
  }

  if (prunedOutputs > 0 || messagesFolded > 0 || afterTokens < beforeTokens) {
    return { before_tokens: beforeTokens, after_tokens: afterTokens, messages_folded: messagesFolded, pruned_outputs: prunedOutputs };
  }
  return null;
}

/**
 * A conversation that compacts on every push, exactly like
 * `ConversationContext::push`.
 */
export class SimContext {
  constructor(maxToolOutputBytes = 16 * 1024, mem = DEFAULT_MEMORY_CONFIG, extraTokens = 0) {
    this.maxToolOutputBytes = maxToolOutputBytes;
    this.memoryConfig = { ...DEFAULT_MEMORY_CONFIG, ...mem };
    this.extraTokens = extraTokens;
    this.messages = [];
    this.compactions_count = 0;
    this.reports = [];
  }
  push(msg) {
    this.messages.push(msg);
    const report = compactMessages(this.messages, this.memoryConfig, false, this.extraTokens);
    if (report) {
      this.compactions_count++;
      this.reports.push(report);
    }
    return report;
  }
  estimateTokens() {
    return estimateMessagesTokens(this.messages);
  }
}

// Message constructors mirroring ChatMessage::{system,user,assistant,tool}.
export const sys = (content) => ({ role: "system", content, attachments: [] });
export const user = (content) => ({ role: "user", content, attachments: [] });
export const asst = (content, reasoning, toolCalls) => ({
  role: "assistant",
  content: content ?? undefined,
  reasoning_content: reasoning ?? undefined,
  tool_calls: toolCalls ?? undefined,
});
export const tool = (callId, content) => ({ role: "tool", content, tool_call_id: callId });

export function readCall(callId, path) {
  return {
    id: callId,
    type: "function",
    function: { name: "read_file", arguments: JSON.stringify({ path }) },
  };
}