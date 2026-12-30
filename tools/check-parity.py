#!/usr/bin/env python3
"""x86-64, x86-32 and AArch64 must have the same features.

Fails when a syscall, an arch-gated module, a platform module or a test
script exists for one architecture and not for another, unless
tools/parity-exceptions.txt explains why Linux itself differs there.
With --build it also builds every architecture.
"""
import pathlib, re, subprocess, sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
ARCHS = ("x86_64", "x86_32", "aarch64")
CFG = {"x86_64": "x86_64", "x86": "x86_32", "aarch64": "aarch64"}
TEST_WORDS = {
    "x86_64": r"x86_64|x86-64",
    "x86_32": r"i386|i686|x86_32|x86-32",
    "aarch64": r"aarch64|arm64",
}

def exceptions():
    out = set()
    for line in (ROOT / "tools/parity-exceptions.txt").read_text().splitlines():
        parts = line.split(None, 3)
        if len(parts) == 4 and not line.startswith("#"):
            out.add(tuple(parts[:3]))
    return out

def gaps(kind, present, allowed):
    found = []
    everything = set().union(*present.values())
    for name in sorted(everything):
        for arch in ARCHS:
            if name not in present[arch] and (kind, name, arch) not in allowed:
                have = ", ".join(a for a in ARCHS if name in present[a])
                found.append(f"{kind} {name}: missing on {arch} (present on {have})")
    return found

def syscalls():
    return {
        a: set(re.findall(r"Sys::([A-Za-z0-9_]+)", (ROOT / f"platforms/{a}/src/user.rs").read_text()))
        for a in ARCHS
    }

def gated_modules():
    present = {a: set() for a in ARCHS}
    pattern = re.compile(r'#\[cfg\(target_arch\s*=\s*"([a-z0-9_]+)"\)\]\s*(?:pub(?:\([a-z]+\))?\s+)?mod\s+([a-z0-9_]+)')
    for path in ROOT.rglob("*.rs"):
        if any(p in path.parts for p in ("target", "build", "node_modules", ".git")):
            continue
        for arch, module in pattern.findall(path.read_text(errors="ignore")):
            if arch in CFG:
                present[CFG[arch]].add(f"{path.parent.relative_to(ROOT)}/{module}")
    return present

def platform_modules():
    """The modules each kernel is built from, wherever their files are."""
    present = {}
    for arch in ARCHS:
        found, files = set(), [ROOT / f"platforms/{arch}/src/main.rs"]
        while files:
            path = files.pop()
            text = path.read_text()
            for where, name in re.findall(r'(?:#\[path = "([^"]+)"\]\s*)?^(?:pub )?mod (\w+);', text, re.M):
                found.add(name)
                if where:
                    files.append((path.parent / where).resolve())
        present[arch] = found
    return present

def tests():
    present = {a: set() for a in ARCHS}
    for path in sorted((ROOT / "tools/tests").glob("test-*")):
        if path.suffix not in (".sh", ".py"):
            continue
        text = path.read_text(errors="ignore")
        for arch in ARCHS:
            if re.search(TEST_WORDS[arch], text):
                present[arch].add(path.name)
    return present

def build():
    steps = [
        ["tools/build-all.sh"],
        ["cargo", "build", "--manifest-path", "apps/iron-browser/Cargo.toml", "-p", "iron-js", "--target", "x86_64-unknown-none"],
        ["cargo", "build", "--manifest-path", "apps/iron-browser/Cargo.toml", "-p", "iron-js", "--target", "aarch64-unknown-none"],
        ["cargo", "build", "--manifest-path", "apps/iron-browser/Cargo.toml", "-p", "iron-js", "--target", "i686-unknown-linux-gnu"],
    ]
    failed = []
    for step in steps:
        if subprocess.run(step, cwd=ROOT).returncode != 0:
            failed.append("build failed: " + " ".join(step))
    return failed

def main():
    allowed = exceptions()
    found = []
    found += gaps("syscall", syscalls(), allowed)
    found += gaps("module", gated_modules(), allowed)
    found += gaps("platform", platform_modules(), allowed)
    found += gaps("test", tests(), allowed)
    if "--build" in sys.argv:
        found += build()
    for line in found:
        print("FAIL:", line)
    if found:
        print(f"FAIL: {len(found)} parity gaps between x86-64, x86-32 and AArch64")
        return 1
    print("PASS: x86-64, x86-32 and AArch64 have the same features")
    return 0

if __name__ == "__main__":
    sys.exit(main())
