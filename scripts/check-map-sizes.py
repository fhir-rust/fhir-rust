"""Check or refresh the BENCHMARKS.md table directly from all 18 packaged maps."""

import argparse
import gzip
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PORTS = ("postgresql", "sqlite", "mysql", "mariadb", "mssql", "oracle")
START = "<!-- map-sizes -->"
END = "<!-- /map-sizes -->"


def table():
    yield "| Port | Release | Resources | Map tables | Columns | Gzip bytes |"
    yield "| --- | --- | ---: | ---: | ---: | ---: |"
    for port in PORTS:
        name = f"fhir-{port}"
        assets = ROOT / name / "crates" / f"{name}-map" / "assets"
        for release in ("r3", "r4", "r5"):
            path = assets / f"{name}-relmap-{release}.json.gz"
            with gzip.open(path) as stream:
                resources = json.load(stream)["resources"]
            tables = [t for resource in resources.values() for t in resource["tables"]]
            columns = sum(len(t["cols"]) for t in tables)
            yield (
                f"| {name} | {release.upper()} | {len(resources):,} | "
                f"{len(tables):,} | {columns:,} | {path.stat().st_size:,} |"
            )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write", action="store_true")
    args = parser.parse_args()
    page = ROOT / "BENCHMARKS.md"
    text = page.read_text(encoding="utf-8")
    before, rest = text.split(START)
    _, after = rest.split(END)
    updated = before + START + "\n\n" + "\n".join(table()) + "\n\n" + END + after
    if args.write:
        page.write_text(updated, encoding="utf-8")
    elif updated != text:
        raise SystemExit("Map sizes changed. Run python3 scripts/check-map-sizes.py --write and review.")


if __name__ == "__main__":
    main()
