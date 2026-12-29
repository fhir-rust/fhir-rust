"""Check map sizes and search coverage directly from all 18 packaged maps."""

import argparse
import gzip
import json
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PORTS = ("postgresql", "sqlite", "mysql", "mariadb", "mssql", "oracle")
RELEASES = ("r3", "r4", "r5")
KINDS = (
    "Token", "Reference", "String", "Date", "Uri", "Quantity", "Number",
    "Composite", "Special",
)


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
    for port in PORTS:
        name = f"fhir-{port}"
        assets = ROOT / name / "crates" / f"{name}-map" / "assets"
        for release in RELEASES:
            path = assets / f"{name}-relmap-{release}.json.gz"
            with gzip.open(path) as stream:
                resources = json.load(stream)["resources"]
            tables = [t for resource in resources.values() for t in resource["tables"]]
            columns = sum(len(t["cols"]) for t in tables)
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
    return sizes, search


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
    args = parser.parse_args()
    sizes, search = read_maps()
    if args.deferred:
        for (resource, code), (kind, compiled) in sorted(search[args.deferred].items()):
            if not compiled:
                print(f"{resource}.{code}\t{kind}")
    check_table(ROOT / "BENCHMARKS.md", "map-sizes", sizes, args.write)
    check_table(
        ROOT / "doc/fhir-feature-support.md", "search-coverage", search_table(search), args.write
    )


if __name__ == "__main__":
    main()
