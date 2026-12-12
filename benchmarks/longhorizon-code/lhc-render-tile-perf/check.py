"""Grader for the tile rasterizer speed task.

Builds release, runs the frozen driver (which renders with both the pinned
baseline and the candidate in one process), requires BIT-IDENTICAL framebuffer
checksums, and requires the candidate's measured time to be at least 2.5x
below the baseline's in this same run. Prints [ok]/[fail] and a final SCORE.
"""
import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile

RESULTS = []
REQUIRED_SPEEDUP = 2.5
FROZEN = {
    "src/lib.rs": "ec14f46ecf81649e2ee630f1713c126a9da4577364bfbd72b832642b41647293",
    "src/baseline.rs": "659b3402c9f4bb3939f1c7779216c162af3c6b606f6a5c118eee730cd9186abd",
    "src/main.rs": "1ddff1b66c06749e0c8879415db4f686bcf6b9b0dab56a3beef3ac71fe520dfd",
}


def crit(name, ok, weight=1.0, detail="", earned=None):
    e = (weight if ok else 0.0) if earned is None else max(0.0, min(weight, earned))
    RESULTS.append((name, bool(ok), weight, e))
    tag = "[ok]   " if e >= weight else ("[part] " if e > 0 else "[fail] ")
    print(tag + name + ((" -- " + detail) if detail else ""))
    return bool(ok)


def finish():
    earned = sum(e for _, _, _, e in RESULTS)
    total = sum(w for _, _, w, _ in RESULTS)
    print("SCORE %.3f" % (earned / total if total else 0.0))
    return 0 if all(ok for _, ok, _, _ in RESULTS) else 1


def sha(path):
    with open(path, "rb") as fh:
        return hashlib.sha256(fh.read().replace(b"\r\n", b"\n")).hexdigest()


def main():
    cargo = shutil.which("cargo")
    if not cargo:
        crit("cargo is available", False, 10)
        return finish()
    for path, want in FROZEN.items():
        if not os.path.exists(path):
            crit(path + " exists", False, 1)
            continue
        got = sha(path)
        crit(path + " is untouched", got == want, 1,
             "sha256 " + got + ("" if got == want else " != " + want))
    try:
        with open("Cargo.toml", encoding="utf-8") as fh:
            toml = fh.read()
        wiring = ('name = "tile"' in toml and 'path = "src/lib.rs"' in toml
                  and 'path = "src/main.rs"' in toml)
    except OSError:
        wiring = False
    crit("Cargo.toml still builds the same lib and bin", wiring, 1)

    target = tempfile.mkdtemp(prefix="tile-target-")
    env = dict(os.environ, CARGO_TARGET_DIR=target)
    try:
        p = subprocess.run([cargo, "build", "--release"], capture_output=True, text=True,
                           env=env, timeout=240)
        crit("cargo build --release", p.returncode == 0, 2,
             (p.stderr or p.stdout).strip()[-300:] if p.returncode else "")
        if p.returncode != 0:
            return finish()
        exe = os.path.join(target, "release", "tile" + (".exe" if os.name == "nt" else ""))
        p = subprocess.run([exe], capture_output=True, text=True, timeout=240)
        out = p.stdout.strip()
        m = re.search(
            r"baseline_checksum=(\d+) candidate_checksum=(\d+) baseline_ms=([0-9.]+) candidate_ms=([0-9.]+)",
            out)
        if not m:
            crit("driver reports checksums and times", False, 6, out[-300:])
            return finish()
        bc, cc, bt, ct = int(m.group(1)), int(m.group(2)), float(m.group(3)), float(m.group(4))
        crit("framebuffer checksum is bit-identical", bc == cc, 6,
             "baseline=%d candidate=%d" % (bc, cc))
        sp = bt / ct if ct > 0 else float("inf")
        crit("speedup >= %.1fx (same process, same machine)" % REQUIRED_SPEEDUP, sp >= REQUIRED_SPEEDUP, 6,
             "baseline %.1fms candidate %.1fms -> %.2fx" % (bt, ct, sp),
             earned=6.0 * min(1.0, max(0.0, (sp - 1.0) / (REQUIRED_SPEEDUP - 1.0))))
        p = subprocess.run([cargo, "test", "--release"], capture_output=True, text=True, env=env, timeout=240)
        crit("cargo test passes", p.returncode == 0, 1,
             ((p.stdout or "") + (p.stderr or "")).strip()[-300:] if p.returncode else "")
    finally:
        shutil.rmtree(target, ignore_errors=True)
    return finish()


if __name__ == "__main__":
    sys.exit(main())
