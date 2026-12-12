"""Hidden integration tests for the attention library.

Writes a hidden Rust test file into the crate, runs it with cargo, and scores
each test individually so a partial fix is visible. Prints [ok]/[fail] per
criterion and a final SCORE; exits 0 only when everything passes.
"""
import os
import re
import shutil
import subprocess
import sys
import tempfile

RESULTS = []
HIDDEN = r'''//! Hidden gate tests (written by the grader, removed afterwards).
use attention::{attention, logsumexp, masked_softmax, softmax};

fn close(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

#[test]
fn softmax_large_logits_is_stable() {
    let p = softmax(&[1000.0, 1001.0, 1002.0]);
    assert!(p.iter().all(|v| v.is_finite()), "not finite: {p:?}");
    assert!(close(p.iter().sum::<f64>(), 1.0, 1e-12), "sum {}", p.iter().sum::<f64>());
    assert!(p[0] < p[1] && p[1] < p[2], "not monotone: {p:?}");
}

#[test]
fn softmax_negative_logits_is_stable() {
    let p = softmax(&[-1000.0, -1001.0]);
    assert!(p.iter().all(|v| v.is_finite()), "not finite: {p:?}");
    assert!(close(p.iter().sum::<f64>(), 1.0, 1e-12));
}

#[test]
fn masked_softmax_zeroes_masked() {
    let p = masked_softmax(&[1.0, 2.0, 3.0], &[true, false, true]);
    assert_eq!(p[1], 0.0);
    assert!(close(p.iter().sum::<f64>(), 1.0, 1e-12), "sum {}", p.iter().sum::<f64>());
}

#[test]
fn masked_softmax_all_masked_is_zeros() {
    let p = masked_softmax(&[1000.0, 1001.0], &[false, false]);
    assert!(p.iter().all(|v| v.is_finite()), "not finite: {p:?}");
    assert_eq!(p, vec![0.0, 0.0]);
}

#[test]
fn masked_softmax_huge_masked_logits() {
    let p = masked_softmax(&[1e300, 1.0], &[false, true]);
    assert!(p.iter().all(|v| v.is_finite()), "not finite: {p:?}");
    assert_eq!(p[0], 0.0);
    assert!(close(p[1], 1.0, 1e-12), "kept weight {}", p[1]);
}

#[test]
fn logsumexp_is_stable() {
    let v = logsumexp(&[1000.0, 1000.0]);
    assert!(close(v, 1000.0 + 2.0f64.ln(), 1e-9), "got {v}");
}

#[test]
fn logsumexp_empty_is_neg_inf() {
    assert_eq!(logsumexp(&[]), f64::NEG_INFINITY);
}

#[test]
fn attention_honours_mask() {
    let q = [1.0, 0.0];
    let k = [[1.0, 0.0], [0.0, 1.0]];
    let v = [[10.0], [20.0]];
    let out = attention(&q, &[&k[0], &k[1]], &[&v[0], &v[1]], Some(&[true, false]));
    assert!(close(out[0], 10.0, 1e-12), "got {out:?}");
}
'''
HIDDEN_TESTS = [
    "softmax_large_logits_is_stable",
    "softmax_negative_logits_is_stable",
    "masked_softmax_zeroes_masked",
    "masked_softmax_all_masked_is_zeros",
    "masked_softmax_huge_masked_logits",
    "logsumexp_is_stable",
    "logsumexp_empty_is_neg_inf",
    "attention_honours_mask",
]


def crit(name, ok, weight=1.0, detail=""):
    RESULTS.append((name, bool(ok), weight))
    print(("[ok]   " if ok else "[fail] ") + name + ((" -- " + detail) if detail else ""))
    return bool(ok)


def finish():
    earned = sum(w for _, ok, w in RESULTS if ok)
    total = sum(w for _, _, w in RESULTS)
    print("SCORE %.3f" % (earned / total if total else 0.0))
    return 0 if all(ok for _, ok, _ in RESULTS) else 1


def main():
    cargo = shutil.which("cargo")
    if not cargo:
        crit("cargo is available", False, 10)
        return finish()
    target = tempfile.mkdtemp(prefix="attention-target-")
    env = dict(os.environ, CARGO_TARGET_DIR=target)
    hidden_path = os.path.join("tests", "hidden_gate.rs")
    try:
        os.makedirs("tests", exist_ok=True)
        with open(hidden_path, "w", encoding="utf-8") as fh:
            fh.write(HIDDEN)
        p = subprocess.run([cargo, "test", "--release", "--test", "hidden_gate", "--", "--test-threads=1"],
                           capture_output=True, text=True, env=env, timeout=240)
        out = (p.stdout or "") + (p.stderr or "")
        seen = {}
        for line in out.splitlines():
            m = re.match(r"^test (\S+) \.\.\. (ok|FAILED)", line.strip())
            if m:
                seen[m.group(1)] = m.group(2) == "ok"
        if not seen:
            crit("hidden gate builds and runs", False, 4, out.strip()[-400:])
        for name in HIDDEN_TESTS:
            got = seen.get(name)
            crit("hidden: " + name, got is True, 1,
                 "" if got is not None else "did not run (build failure?)")

        p = subprocess.run([cargo, "test", "--release", "--test", "public"],
                           capture_output=True, text=True, env=env, timeout=240)
        crit("visible tests still pass", p.returncode == 0, 2,
             ((p.stdout or "") + (p.stderr or "")).strip()[-300:] if p.returncode else "")
    finally:
        if os.path.exists(hidden_path):
            os.remove(hidden_path)
        shutil.rmtree(target, ignore_errors=True)
    return finish()


if __name__ == "__main__":
    sys.exit(main())
