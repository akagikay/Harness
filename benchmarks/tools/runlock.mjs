// One benchmark at a time, enforced across PROCESSES, not just within one.
//
//   node harness-drive.mjs --client both        # holds the lock, blocks others
//   node harness-drive.mjs --client both        # waits, then runs
//
// Why this exists. The endpoint the A/B drives enforces a CONCURRENCY limit of
// 3 on the key (an observed failure is `429 {"error":{"message":"API key
// concurrent request limit exceeded (limit=3, usage=3)"}}`, and it shows up as
// `Warning: Transient model stream error` in the harness's own history.json).
// Two runners side by side spend the endpoint's whole budget on each other:
// both slow to a crawl, both start failing steps for reasons that have nothing
// to do with what is being measured, and the numbers look like a product
// regression when they are a queueing artefact.
//
// They also clobber each other on disk: the runner writes
// target/bench/runs/<client>/<taskId>/result.json and rm -rf's the directory
// first, so a second process deletes the first one's artifacts mid-run.
//
// So the default is SERIALIZE: the lock file is created atomically (O_CREAT|
// O_EXCL, so exactly one process wins the race), a second invocation WAITS
// until the holder finishes, and if it cannot wait that long it fails with a
// message naming the holder - it never silently runs alongside.
//
// The holder is recorded with its pid so a crashed runner does not leave the
// benchmark permanently locked: a lock whose pid is no longer alive is stale,
// is removed, and the wait resumes.
import fs from "node:fs";
import path from "node:path";
import os from "node:os";

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// Does this pid still exist? On Windows, signal 0 is an existence probe;
// EPERM means "exists but is not ours to signal", which still counts as alive.
export function pidAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  if (pid === process.pid) return true;
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return e && e.code === "EPERM";
  }
}

export function readLock(lockPath) {
  try {
    return JSON.parse(fs.readFileSync(lockPath, "utf8"));
  } catch {
    return null;
  }
}

function describe(info) {
  if (!info) return "an unreadable holder";
  const age = info.started ? Math.round((Date.now() - Date.parse(info.started)) / 1000) : null;
  return [
    "pid " + info.pid,
    info.label || "unknown command",
    info.cwd ? "in " + info.cwd : null,
    age != null ? "holding for " + age + "s" : null,
    info.host && info.host !== os.hostname() ? "on host " + info.host : null,
  ].filter(Boolean).join(", ");
}

/**
 * Acquire the lock, waiting for the current holder.
 *
 * The wait is checked at poll boundaries, so a bounded wait (timeoutMs > 0) can
 * overshoot by up to pollMs - by design, since the alternative is to abandon a
 * holder that is about to release.
 *
 * @param {object} o
 * @param {string} o.path      lock file, under target/bench/
 * @param {number} [o.timeoutMs] how long to wait before giving up. 0 = forever.
 * @param {number} [o.pollMs]   poll interval while waiting
 * @param {string} [o.label]    what is holding it, for the error message
 * @param {boolean}[o.quiet]    suppress the "waiting for holder" notice
 * @returns {Promise<{release: () => void, holder: object}>}
 * @throws if the lock cannot be acquired within timeoutMs - the message names
 *         the holder, its pid and its command line.
 */
export async function acquire(opts) {
  const {
    path: lockPath,
    timeoutMs = 0,
    pollMs = 2000,
    label = "a benchmark runner",
    quiet = false,
  } = opts;
  const deadline = timeoutMs > 0 ? Date.now() + timeoutMs : Infinity;
  let announced = false;
  let polls = 0;

  fs.mkdirSync(path.dirname(lockPath), { recursive: true });

  for (;;) {
    const holder = {
      pid: process.pid,
      ppid: process.ppid,
      host: os.hostname(),
      label,
      argv: process.argv.map((a) => path.basename(String(a))).join(" "),
      cwd: process.cwd(),
      started: new Date().toISOString(),
    };
    let fd = null;
    try {
      fd = fs.openSync(lockPath, "wx"); // atomic: exactly one winner
    } catch (e) {
      if (e.code !== "EEXIST") throw e;
      fd = null;
    }
    if (fd != null) {
      fs.writeSync(fd, JSON.stringify(holder, null, 2));
      fs.closeSync(fd);
      return {
        holder,
        release() {
          try {
            const cur = readLock(lockPath);
            if (cur && cur.pid === process.pid) fs.rmSync(lockPath, { force: true });
          } catch {}
        },
      };
    }

    // Someone holds it.
    const cur = readLock(lockPath);
    if (!pidAlive(cur && cur.pid)) {
      // A crashed runner must not wedge the benchmark forever. Note the theft
      // in the log so a mystery double-run is at least explainable afterwards.
      console.error(
        "runlock: removing a stale lock (holder " + describe(cur) + " is gone) - " + lockPath
      );
      try {
        fs.rmSync(lockPath, { force: true });
      } catch {}
      continue; // retry the create immediately
    }

    if (Date.now() >= deadline) {
      throw new Error(
        "another " +
          label +
          " is still running (" +
          describe(cur) +
          "); refusing to run alongside it and risk the key's concurrency limit. " +
          "Lock file: " +
          lockPath +
          ". Wait for it to finish, raise --lock-timeout, or pass --no-serialize to overrule this."
      );
    }
    if (!quiet) {
      if (!announced) {
        console.error("runlock: waiting - " + label + " is already running (" + describe(cur) + ")");
        announced = true;
      } else if (++polls % 15 === 0) {
        console.error("runlock: still waiting (" + describe(cur) + "), " +
          Math.round((Date.now() - (Date.parse(cur && cur.started) || Date.now())) / 1000) +
          "s so far");
      }
    }
    await sleep(pollMs);
  }
}

/**
 * Install the release hooks a long-lived process needs: normal exit, Ctrl+C
 * and terminate. Without the signal handlers a Ctrl+C during a task leaves the
 * lock behind until the stale-pid sweep removes it.
 */
export function releaseOnExit(lock, code = 0) {
  if (!lock) return;
  const done = () => {
    try {
      lock.release();
    } catch {}
  };
  process.on("exit", done);
  process.on("SIGINT", () => {
    done();
    process.exit(130);
  });
  process.on("SIGTERM", () => {
    done();
    process.exit(143);
  });
}