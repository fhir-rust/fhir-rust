"""Check map sizes and search coverage directly from all 18 packaged maps.

Also checks what other pages state about the schema (audit 2026-12-31, findings
19 and 38): table counts, and promises that no port keeps. With
--coverage-claims it checks the R5 search coverage they state too.
"""

import argparse
import gzip
import json
import os
import re
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PORTS = ("postgresql", "sqlite", "mysql", "mariadb", "mssql", "oracle")
RELEASES = ("r3", "r4", "r5")
KINDS = (
    "Token", "Reference", "String", "Date", "Uri", "Quantity", "Number",
    "Composite", "Special",
)

# Pages that record what was true on a date are not checked. The third pair
# quotes an old, wrong figure as an example of one.
UNCHECKED_DIRS = {"target", "node_modules", "tmp", "fhir", "fhir-rust.github.io",
                  "audits", "outreach"}
UNCHECKED_FILES = {"CHANGELOG.md", "NEWS.md", "tasks.md", "audit.md", "BENCHMARKS.md",
                   "benchmarks.md"}
QUOTES_OLD_COVERAGE = {"agents/documentation.md", "doc/tutorial-06-porting.md"}

# Pages that describe the schema to outsiders, and what they once promised of it
# that no port does (audit 2026-12-31, finding 19).
DESCRIPTIONS = (
    "CITATION.cff", "COMPARISONS.md", "NEWS.md", "README.md", "help/outreach/index.md",
    "fhir-postgresql/README.md", "fhir-rust.github.io/src/routes/+page.svelte",
    "fhir-skill/references/concepts.md", "fhir-skill/references/examples.md",
)
OVERCLAIMS = (
    (re.compile(r"keys,\s+(?:and\s+)?check\b"), "no port puts a check constraint on a code"),
    (re.compile(r"enum-backed"), "no port creates an enum type"),
    (re.compile(r"byte-identical(?:ly)?(?=,?\s+(?:on\s+read|including))"),
     "a round trip does not keep JSON key order"),
    (re.compile(r"\bbecomes?\s+(?:a\s+)?foreign\s+keys?"),
     "there are no foreign keys between resources"),
)

# "7,520 tables", "7,520 for R5", "a 7,520-table schema".
TABLE_CLAIM = re.compile(
    r"(?<![\d,])([3-9],\d{3})(?:\*\*)?"
    r"(?:\s+(?:(R[345])\s+)?(?:generated\s+|SQL\s+)?tables(?:\s+for\s+(R[345]))?"
    r"|\s+for\s+(R[345])|-table\b)"
)
APPROXIMATE = re.compile(r"(?:~|\babout\s+)\**\Z")
# Each pattern's named groups say which figure it states.
COVERAGE_CLAIMS = (
    re.compile(r"(?P<compiled>\d,\d{3})\*{0,2}\s+of\s+(?:R5's\s+)?(?P<total>1,9\d\d)"),
    re.compile(r"(?P<compiled>1,\d{3})\s+\(\*{0,2}(?P<percent>9\d\.\d)%"),
    re.compile(r"(?P<percent>9\d\.\d)%\*{0,2}\s+of\s+(?:FHIR\s+)?R5"),
)


def read_page(path):
    # Block quote marks would split a claim that wraps.
    return re.sub(r"(?m)^>[ \t]?", "", path.read_text(encoding="utf-8"))


def overclaims():
    for page in DESCRIPTIONS:
        path = ROOT / page
        if not path.exists():
            continue
        text = read_page(path)
        for pattern, why in OVERCLAIMS:
            for match in pattern.finditer(text):
                line = text.count("\n", 0, match.start()) + 1
                yield f"{page}:{line}: {' '.join(match[0].split())!r}: {why}"


def pages():
    for directory, subdirs, names in os.walk(ROOT):
        subdirs[:] = sorted(d for d in set(subdirs) - UNCHECKED_DIRS if not d.startswith("."))
        for name in sorted(names):
            if name.endswith(".md") and name not in UNCHECKED_FILES:
                path = Path(directory) / name
                yield path.relative_to(ROOT).as_posix(), read_page(path)


def stale_table_claims(tables):
    for page, text in pages():
        for match in TABLE_CLAIM.finditer(text):
            release = match[2] or match[3] or match[4]
            current = {tables[release.lower()]} if release else set(tables.values())
            stated = int(match[1].replace(",", ""))
            # "~7,500" and "about 7,500" may be out by one part in a hundred.
            approximate = APPROXIMATE.search(text, 0, match.start())
            if not any(stated == n or (approximate and abs(stated - n) <= n // 100)
                       for n in current):
                want = " or ".join(f"{n:,}" for n in sorted(current))
                line = text.count("\n", 0, match.start()) + 1
                yield f"{page}:{line}: {match[1]} tables, the maps have {want}"


def stale_coverage_claims(params):
    compiled = sum(ok for _, ok in params.values())
    current = {
        "compiled": f"{compiled:,}",
        "total": f"{len(params):,}",
        "percent": f"{100 * compiled / len(params):.1f}",
    }
    for page, text in pages():
        if page in QUOTES_OLD_COVERAGE:
            continue
        for pattern in COVERAGE_CLAIMS:
            for match in pattern.finditer(text):
                if any(v != current[k] for k, v in match.groupdict().items()):
                    line = text.count("\n", 0, match.start()) + 1
                    stated = " ".join(match[0].split())
                    yield (f"{page}:{line}: {stated!r}, the R5 map compiles "
                           f"{current['compiled']}/{current['total']} ({current['percent']}%)")


def inventory(resources, path):
    params = {}
    for resource, rm in resources.items():
        for param in rm.get("search", []):
            key = (resource, param["code"])
            if key in params:
                raise SystemExit(f"{path}: duplicate parameter {key}")
            if param["ty"] not in KINDS:
                raise SystemExit(f"{path}: unknown search kind {param['ty']}")
            params[key] = (param["ty"], bool(param.get("targets")))
    if not params:
        raise SystemExit(f"{path}: empty search inventory")
    return params


def read_maps():
    sizes = [
        "| Port | Release | Resources | Map tables | Columns | Gzip bytes |",
        "| --- | --- | ---: | ---: | ---: | ---: |",
    ]
    search = {}
    table_counts = {}
    for port in PORTS:
        name = f"fhir-{port}"
        assets = ROOT / name / "crates" / f"{name}-map" / "assets"
        for release in RELEASES:
            path = assets / f"{name}-relmap-{release}.json.gz"
            with gzip.open(path) as stream:
                resources = json.load(stream)["resources"]
            tables = [t for resource in resources.values() for t in resource["tables"]]
            columns = sum(len(t["cols"]) for t in tables)
            # A dialect changes column types, not which tables there are.
            if table_counts.setdefault(release, len(tables)) != len(tables):
                raise SystemExit(f"{path}: {release} table count differs between ports")
            sizes.append(
                f"| {name} | {release.upper()} | {len(resources):,} | "
                f"{len(tables):,} | {columns:,} | {path.stat().st_size:,} |"
            )
            # Equal totals can hide a lost filter and an unrelated addition.
            actual = inventory(resources, path)
            expected = search.setdefault(release, actual)
            if actual == expected:
                continue
            key = min(k for k in actual.keys() | expected.keys()
                      if actual.get(k) != expected.get(k))
            raise SystemExit(
                f"{release} {key[0]}.{key[1]} differs between "
                f"{PORTS[0]} {expected.get(key)} and {port} {actual.get(key)}"
            )
    return sizes, search, table_counts


def search_table(search):
    yield "| Kind | R3 | R4 | R5 |"
    yield "| --- | ---: | ---: | ---: |"
    counts = [Counter(search[v].values()) for v in RELEASES]
    for kind in KINDS:
        cells = []
        for count in counts:
            compiled = count[kind, True]
            total = compiled + count[kind, False]
            cells.append(f"{compiled}/{total}" if total else "—")
        label = "URI" if kind == "Uri" else kind
        yield f"| {label} | " + " | ".join(cells) + " |"
    totals = []
    for release in RELEASES:
        params = search[release]
        compiled = sum(ok for _, ok in params.values())
        totals.append(f"**{compiled:,}/{len(params):,}**")
    yield "| **Total** | " + " | ".join(totals) + " |"


def check_table(page, marker, rows, write):
    start, end = f"<!-- {marker} -->", f"<!-- /{marker} -->"
    text = page.read_text(encoding="utf-8")
    before, rest = text.split(start)
    _, after = rest.split(end)
    updated = before + start + "\n\n" + "\n".join(rows) + "\n\n" + end + after
    if updated != text:
        if not write:
            raise SystemExit(
                f"{page} is stale. Run python3 scripts/check-map-sizes.py --write and review."
            )
        page.write_text(updated, encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write", action="store_true")
    parser.add_argument("--deferred", choices=RELEASES, help="list parameters without targets")
    parser.add_argument("--coverage-claims", action="store_true",
                        help="also check the R5 search coverage that other pages state")
    args = parser.parse_args()
    sizes, search, table_counts = read_maps()
    if args.deferred:
        for (resource, code), (kind, compiled) in sorted(search[args.deferred].items()):
            if not compiled:
                print(f"{resource}.{code}\t{kind}")
    check_table(ROOT / "BENCHMARKS.md", "map-sizes", sizes, args.write)
    check_table(
        ROOT / "doc/fhir-feature-support.md", "search-coverage", search_table(search), args.write
    )
    stale = list(stale_table_claims(table_counts)) + list(overclaims())
    if args.coverage_claims:
        stale += stale_coverage_claims(search["r5"])
    if stale:
        raise SystemExit("\n".join(stale))


if __name__ == "__main__":
    main()
