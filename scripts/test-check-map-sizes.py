"""Exercise search inventory drift with tiny packaged maps (P6.1, T11.10)."""

import gzip
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


class MapInventory(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.script = self.root / "scripts/check-map-sizes.py"
        self.script.parent.mkdir()
        shutil.copyfile(Path(__file__).with_name(self.script.name), self.script)
        self.guide = self.root / "doc/fhir-feature-support.md"
        self.guide.parent.mkdir()
        self.guide.write_text("<!-- search-coverage -->\n<!-- /search-coverage -->\n")
        (self.root / "BENCHMARKS.md").write_text("<!-- map-sizes -->\n<!-- /map-sizes -->\n")
        for engine in ("postgresql", "sqlite", "mysql", "mariadb", "mssql", "oracle"):
            for release in ("r3", "r4", "r5"):
                self.write_map(engine, release, "family")
        self.check("--write")

    def write_map(self, engine, release, compiled, tables=0, extra=0):
        name = f"fhir-{engine}"
        assets = self.root / name / "crates" / f"{name}-map" / "assets"
        assets.mkdir(parents=True, exist_ok=True)
        params = [
            {"code": code, "ty": "String", "targets": [{}] if code == compiled else []}
            for code in ("family", "given")
        ]
        params += [{"code": f"p{n}", "ty": "String", "targets": [{}]} for n in range(extra)]
        data = {"resources": {"Patient": {"tables": [{"cols": []}] * tables, "search": params}}}
        path = assets / f"{name}-relmap-{release}.json.gz"
        path.write_bytes(gzip.compress(json.dumps(data).encode()))

    def check(self, *args, error=None):
        result = subprocess.run(
            [sys.executable, self.script, *args], text=True, capture_output=True
        )
        if error is None:
            self.assertEqual(result.returncode, 0, result.stderr)
        else:
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(error, result.stderr)
        return result.stdout

    def test_equal_totals_cannot_hide_a_changed_filter(self):
        self.write_map("oracle", "r4", "given")
        self.check("--write", error="r4 Patient.family differs between postgresql")

    def test_report_and_refresh(self):
        self.assertEqual(self.check("--deferred", "r5"), "Patient.given\tString\n")
        original = self.guide.read_text()
        row = "| String | 1/2 | 1/2 | 1/2 |"
        self.assertIn(row, original)
        self.guide.write_text(original.replace(row, "stale"))
        self.check(error="fhir-feature-support.md is stale")
        self.check("--write")
        self.assertEqual(self.guide.read_text(), original)

    def write_maps(self, tables=(0, 0, 0), extra=0):
        for engine in ("postgresql", "sqlite", "mysql", "mariadb", "mssql", "oracle"):
            for release, count in zip(("r3", "r4", "r5"), tables):
                self.write_map(engine, release, "family", count, extra)
        self.check("--write")

    def test_a_stated_table_count_must_be_the_maps(self):
        self.write_maps(tables=(3866, 5810, 7520))
        page = self.root / "README.md"
        page.write_text("7,520 tables for R5, about 7,500 tables, 5,810 for R4.\n"
                        "> A **7,520\n> for R5** schema of 3,866 SQL tables.\n")
        (self.root / "CHANGELOG.md").write_text("7,355 tables for R5\n")
        self.check()
        for stale in ("7,355 for R5", "a 7,355-table schema", "7,520 tables for R4",
                      "~7,400 tables", "7,500 tables"):
            page.write_text(stale + "\n")
            self.check(error="README.md:1:")

    def test_descriptions_may_not_promise_what_no_port_does(self):
        page = self.root / "COMPARISONS.md"
        page.write_text("Child tables and foreign keys, losslessly. No check constraints.\n"
                        "The shared core is byte-identical in all six.\n")
        self.check()
        for claim in ("foreign keys, check\nconstraints", "> foreign keys, and check\n> x",
                      "enum-backed value sets", "reconstructed byte-identically on\nread",
                      "gives them back byte-identical, including decimals",
                      "references become foreign\nkeys"):
            page.write_text(claim + "\n")
            self.check(error="COMPARISONS.md:1:")

    def test_stated_coverage_is_checked_on_request(self):
        self.write_maps(extra=18)  # 19 of 20 R5 parameters compile
        page = self.root / "README.md"
        page.write_text("95.0% of R5 search parameters.\n")
        self.check("--coverage-claims")
        page.write_text("92.5% of R5 search parameters.\n")
        self.check()
        self.check("--coverage-claims", error="README.md:1:")


if __name__ == "__main__":
    unittest.main()
