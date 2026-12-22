"""Text helpers for the source gates in this directory. Not a Rust parser."""

import re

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


CFG_TEST_RE = re.compile(r"#\[cfg\((?:test|all\(\s*test\b[^\]]*)\)\]")
ATTRIBUTE_RE = re.compile(r"\s*#\[")
# Items that end at a semicolon even when their value contains braces.
TO_SEMICOLON_RE = re.compile(
    r"\s*(?:pub(?:\([^)]*\))?\s+)?(?:use|const(?!\s+fn\b)|static|type|let|extern\s+crate)\b"
)
ITEM_RE = re.compile(
    r"\s*(?:pub(?:\([^)]*\))?\s+)?"
    r"(?:const\s+fn|async|unsafe|extern|fn|mod|struct|enum|union|trait|impl|macro_rules)\b"
)


def item_end(clean: str, at: int) -> int:
    """The index just past the item, field, arm or statement starting at `at`."""
    to_semicolon = TO_SEMICOLON_RE.match(clean, at) is not None
    is_item = to_semicolon or ITEM_RE.match(clean, at) is not None
    depth = 0
    for i in range(at, len(clean)):
        ch = clean[i]
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            if depth == 0:
                return i  # the enclosing block closed: a last field or arm
            depth -= 1
            if ch == "}" and depth == 0 and not to_semicolon:
                return i + 1
        elif depth == 0 and (ch == ";" or (ch == "," and not is_item)):
            return i + 1
    return len(clean)


def without_test_items(src: str) -> str:
    """Blank every `#[cfg(test)]` item, keeping length and newlines.

    Everything after the item is kept: production code may follow a test
    module, and a gate that stops at the first one never reads it (F-209).
    """
    clean = strip_comments_and_strings(src)
    if re.match(r"\s*#!\[cfg\(test\)\]", clean):
        return re.sub(r"[^\n]", " ", src)
    out = list(src)
    at = 0
    while m := CFG_TEST_RE.search(clean, at):
        end = m.end()
        while a := ATTRIBUTE_RE.match(clean, end):
            depth, end = 1, a.end()
            while end < len(clean) and depth:
                depth += {"[": 1, "]": -1}.get(clean[end], 0)
                end += 1
        end = item_end(clean, end)
        for i in range(m.start(), end):
            if out[i] != "\n":
                out[i] = " "
        at = max(end, m.end())
    return "".join(out)
