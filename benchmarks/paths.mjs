// Where the benchmark's parts live, and why there are two roots.
//
// BENCH is the TRACKED source of truth: this repo's code, the task manifest,
// the fixtures, and the small corpora (HumanEval, MIT, 209 KB). It is what a
// reviewer reads.
//
// CACHE is the gitignored, re-downloadable half: the opencode CLI install, the
// embeddable Python, the big benchmark clones (terminal-bench is 145 MB), and
// the run artifacts. None of it is hand-written, and all of it has a one-line
// download recorded in docs/benchmark/README.md.
//
// Sending everything to one root was the first mistake: with `/target`
// gitignored, 800 MB of benchmark work was invisible to git and could not be
// reviewed, re-run, or trusted.
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
export const ROOT = path.resolve(HERE, "..");

export const BENCH = process.env.BENCH_ROOT ? path.resolve(process.env.BENCH_ROOT) : HERE;
export const CACHE = process.env.BENCH_CACHE ? path.resolve(process.env.BENCH_CACHE) : path.join(ROOT, "target", "bench");

// The toolchain, which is not tracked because it is installable, not authored.
export const PY = process.env.BENCH_PYTHON || path.join(CACHE, "python", "python.exe");
export const OPENCODE = process.env.BENCH_OPENCODE ||
  path.join(CACHE, "oc", "node_modules", "opencode-ai", "bin", "opencode.exe");

export const RUNS = path.join(CACHE, "runs");
export const CORPORA = path.join(CACHE, "data");