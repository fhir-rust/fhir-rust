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

    def write_map(self, engine, release, compiled):
        name = f"fhir-{engine}"
        assets = self.root / name / "crates" / f"{name}-map" / "assets"
        assets.mkdir(parents=True, exist_ok=True)
        params = [
            {"code": code, "ty": "String", "targets": [{}] if code == compiled else []}
            for code in ("family", "given")
        ]
        data = {"resources": {"Patient": {"tables": [], "search": params}}}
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


if __name__ == "__main__":
    unittest.main()
