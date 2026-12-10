#!/usr/bin/env bash
# RCA-ENF-5 (spec/rust-checked-arithmetic): production code does not saturate,
# wrap, discard overflow, or unwrap checked_* results. Test, bench, example
# and fuzz code is excluded.
set -euo pipefail
cd "$(dirname "$0")/.."

python3 - "${1:-}" <<'PY'
import pathlib, re, subprocess, sys

target = sys.argv[1]
if target:
    root = pathlib.Path(target)
    files = sorted(str(p.relative_to(root)) for p in root.rglob("*.rs"))
    base = root
else:
    files = subprocess.check_output(["git", "ls-files", "*.rs"], text=True).splitlines()
    base = pathlib.Path(".")

SAT_RE = re.compile(r"\b(?:saturating|wrapping|overflowing)_[A-Za-z0-9_]+\b")
CHECKED_RE = re.compile(r"\bchecked_[A-Za-z0-9_]+\s*\(")
UNWRAP_RE = re.compile(r"\s*\.(unwrap|expect|unwrap_unchecked|unwrap_or_default)\b")

def strip_comments_and_strings(src: str) -> str:
    """Replace comments and string/char literal bodies with spaces, preserving newlines."""
    out = list(src)
    n = len(src)
    i = 0
    while i < n:
        ch = src[i]
        # Line comment
        if ch == "/" and i + 1 < n and src[i + 1] == "/":
            out[i] = out[i + 1] = " "
            i += 2
            while i < n and src[i] != "\n":
                out[i] = " "
                i += 1
            continue
        # Nested block comment
        if ch == "/" and i + 1 < n and src[i + 1] == "*":
            depth = 1
            out[i] = out[i + 1] = " "
            i += 2
            while i < n and depth > 0:
                if src[i] == "/" and i + 1 < n and src[i + 1] == "*":
                    depth += 1
                    out[i] = out[i + 1] = " "
                    i += 2
                elif src[i] == "*" and i + 1 < n and src[i + 1] == "/":
                    depth -= 1
                    out[i] = out[i + 1] = " "
                    i += 2
                else:
                    if src[i] != "\n":
                        out[i] = " "
                    i += 1
            continue
        # Raw string literal: r"...", r#"..."# (or br/cr prefixes)
        if ch in ("r", "b", "c"):
            j = i
            if ch in ("b", "c") and j + 1 < n and src[j + 1] == "r":
                j += 1
            if src[j] == "r":
                k = j + 1
                hashes = 0
                while k < n and src[k] == "#":
                    hashes += 1
                    k += 1
                if k < n and src[k] == '"':
                    for idx in range(i, k + 1):
                        out[idx] = " "
                    i = k + 1
                    closing = '"' + "#" * hashes
                    while i < n:
                        if src.startswith(closing, i):
                            for idx in range(i, i + len(closing)):
                                out[idx] = " "
                            i += len(closing)
                            break
                        if src[i] != "\n":
                            out[i] = " "
                        i += 1
                    continue
        # Normal or byte string literal
        if ch == '"' or (ch == "b" and i + 1 < n and src[i + 1] == '"'):
            if ch == "b":
                out[i] = " "
                i += 1
            out[i] = " "
            i += 1
            while i < n:
                if src[i] == "\\" and i + 1 < n:
                    out[i] = " "
                    if src[i + 1] != "\n":
                        out[i + 1] = " "
                    i += 2
                    continue
                c = src[i]
                if c != "\n":
                    out[i] = " "
                i += 1
                if c == '"':
                    break
            continue
        # Char literal vs lifetime ('a)
        if ch == "'":
            if i + 1 < n and src[i + 1] == "\\":
                # Escaped char literal such as '\n', '\x7f', '\u{1234}'
                out[i] = " "
                i += 1
                while i < n:
                    c = src[i]
                    if src[i] == "\\" and i + 1 < n:
                        out[i] = out[i + 1] = " "
                        i += 2
                        continue
                    if c != "\n":
                        out[i] = " "
                    i += 1
                    if c == "'":
                        break
                continue
            if i + 2 < n and src[i + 2] == "'" and src[i + 1] != "\n":
                out[i] = out[i + 1] = out[i + 2] = " "
                i += 3
                continue
        i += 1
    return "".join(out)

failures = []
for f in files:
    parts = pathlib.Path(f).parts
    if any(seg in ("tests", "benches", "examples", "fuzz") for seg in parts):
        continue
    text = (base / f).read_text()
    cfg_idx = text.find("\n#[cfg(test)]")
    prod = text[:cfg_idx] if cfg_idx != -1 else text
    clean = strip_comments_and_strings(prod)

    for m in SAT_RE.finditer(clean):
        line = clean.count("\n", 0, m.start()) + 1
        failures.append(f"{f}:{line} [saturation]: {m.group(0)}")

    for m in CHECKED_RE.finditer(clean):
        depth = 1
        pos = m.end()
        n = len(clean)
        while pos < n and depth > 0:
            if clean[pos] == "(":
                depth += 1
            elif clean[pos] == ")":
                depth -= 1
            pos += 1
        if depth == 0:
            u = UNWRAP_RE.match(clean, pos)
            if u:
                line = clean.count("\n", 0, m.start()) + 1
                snippet = " ".join(prod[m.start() : u.end()].split())
                failures.append(f"{f}:{line} [unwrapped-checked]: {snippet}")

if failures:
    for item in failures:
        print(f"FAIL {item}", file=sys.stderr)
    print(
        "FAIL: use checked_* with explicit fallback or ? propagation (RCA-ENF-5).",
        file=sys.stderr,
    )
    sys.exit(1)

print("OK: no saturating, wrapping, overflowing, or unwrapped checked_* calls in production code.")
PY
