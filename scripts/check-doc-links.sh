#!/usr/bin/env bash
# Does every relative link in a tracked Markdown file point at something?
#
# A newcomer follows links. On 2026-12-11 eight of them pointed at
# `fhir-loco/`, a directory renamed five days earlier, and nothing noticed.
# This checks that the file or directory a relative link names exists. A
# `#fragment` on a link to a Markdown file must match a heading there, by
# GitHub's slug rule. Reference-style links are checked the same way at their
# definition, and `[text][label]` must have a definition in the same file. It
# does not fetch URLs.
#
# Not checked: fenced code and inline code (a link there is an example),
# `fhir/fhir.md` (a generated transcript), and `fhir-rust.github.io/`, whose
# pages are synced copies resolved by the site's router, not by the file tree.
#
#   scripts/check-doc-links.sh
#
# Exits non-zero, listing each file and target, if any link is broken.
set -euo pipefail
cd "$(dirname "$0")/.."

git ls-files -z -co --exclude-standard '*.md' | python3 -c '
import re, sys, pathlib, collections

def strip_fences(t):
    out, op = [], None
    for l in t.split("\n"):
        m = re.match(r"^ {0,3}(`{3,}|~{3,})(.*)$", l)
        if m and op is None and not (m.group(1)[0] == "`" and "`" in m.group(2)):
            op = m.group(1); continue
        if m and op is not None and m.group(1)[0] == op[0] and len(m.group(1)) >= len(op) and not m.group(2).strip():
            op = None; continue
        if op is None:
            out.append(l)
    return "\n".join(out)

cache = {}
def slugs(p):
    if p not in cache:
        t = p.read_text(errors="replace"); s = set(); seen = collections.Counter()
        for m in re.finditer(r"^#{1,6}\s+(.*?)\s*#*\s*$", strip_fences(t), re.M):
            h = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", m.group(1))
            g = re.sub(r"[^\w\- ]", "", re.sub(r"[`*]", "", h).strip().lower()).replace(" ", "-")
            s.add(g if seen[g] == 0 else f"{g}-{seen[g]}"); seen[g] += 1
        s.update(re.findall(r"\b(?:id|name)=\"([^\"]+)\"", t))
        cache[p] = s
    return cache[p]

def label(s):
    return " ".join(s.split()).casefold()

bad = collections.defaultdict(list); n = 0

def resolve(f, p, u):
    global n
    if re.match(r"[a-z][a-z0-9+.-]*:", u) or u[0] == "<" or "::" in u:
        return
    n += 1
    path, _, frag = u.partition("#")
    path = path.split("?")[0]
    tgt = p if not path else (pathlib.Path(path.lstrip("/")) if path.startswith("/") else p.parent / path)
    if not tgt.exists():
        bad[f].append(u)
    elif frag and tgt.is_file() and tgt.suffix == ".md" and frag.lower() not in slugs(tgt.resolve()):
        bad[f].append(u + "  (no such heading)")

DEFINITION = r"^ {0,3}\[(?!\^)([^\[\]]+)\]:[ \t]+<?([^\s>]+)>?(?:[ \t]+(?:\"[^\"]*\"|\x27[^\x27]*\x27|\([^)]*\)))?[ \t]*$"

for f in sys.stdin.buffer.read().decode().split("\0"):
    if not f or f.startswith("fhir-rust.github.io/") or f == "fhir/fhir.md":
        continue
    p = pathlib.Path(f)
    if not p.is_file():
        continue
    # Inline code is an example, not a link. Its text stays, without brackets,
    # because a reference label may be written in code.
    t = re.sub(r"`([^`\n]*)`", lambda m: "\x01" + re.sub(r"[\[\]()]", "", m.group(1)) + "\x01",
               strip_fences(p.read_text(errors="replace")))
    for m in re.finditer(r"\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)", t):
        resolve(f, p, m.group(1))
    defined = set()
    for m in re.finditer(DEFINITION, t, re.M):
        defined.add(label(m.group(1)))
        resolve(f, p, m.group(2))
    for m in re.finditer(r"\[([^\[\]]+)\]\[([^\[\]]*)\]", t):
        name = m.group(2) or m.group(1)
        if not name.startswith("^") and label(name) not in defined:
            bad[f].append("[" + name.replace("\x01", "`") + "]  (no definition for this reference)")
if bad:
    for f, v in sorted(bad.items()):
        for u in v:
            print(f"BROKEN: {f} -> {u}", file=sys.stderr)
    sys.exit(f"FAIL: {sum(map(len, bad.values()))} broken relative link(s) in {len(bad)} file(s).")
print(f"OK: {n} relative links in Markdown resolve, anchors included.")
'
