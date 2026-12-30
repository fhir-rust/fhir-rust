#!/usr/bin/env python3
"""Write the Scoop manifest of the `fhir` command.

    scripts/release-scoop.py ../scoop-bucket          # version of fhir/fhir-cli/Cargo.toml
    scripts/release-scoop.py ../scoop-bucket 0.3.2    # explicit published version
    cd ../scoop-bucket && git add bucket/fhir.json && git commit && git push

Writes `bucket/fhir.json` into a checkout of `fhir-rust/scoop-bucket` (or any
output directory). The manifest names the Windows zips (`windows-x86_64` and
`windows-arm64`) that .github/workflows/fhir-cli-release.yml attached to the
GitHub release `fhir-cli-v<version>`, with the SHA-256 of each after
release-apt.py's `download` has verified the release checksums.
.github/workflows/fhir-cli-scoop.yml installs and verifies this manifest on
Windows x64 and Arm64 and can push it to `fhir-rust/scoop-bucket`. Needs gh
and Python 3.

HL7 and FHIR are the registered trademarks of Health Level Seven
International and their use does not constitute an endorsement by HL7.
"""

import hashlib
import json
import pathlib
import runpy
import sys
import tempfile

apt = runpy.run_path(str(pathlib.Path(__file__).with_name("release-apt.py")))

PACKAGE_NAME = "fhir"
PLATFORMS = {"64bit": "windows-x86_64", "arm64": "windows-arm64"}
REPOSITORY = "https://github.com/fhir-rust/fhir-rust"


def manifest(version, sums):
    """Return the Scoop manifest JSON text. `sums` maps platform -> hex SHA-256."""
    release = f"{REPOSITORY}/releases/download/fhir-cli-v{version}"
    data = {
        "version": version,
        "description": (
            "Command-line tool for fake FHIR data. HL7 and FHIR are the "
            "registered trademarks of Health Level Seven International and "
            "their use does not constitute an endorsement by HL7."
        ),
        "homepage": REPOSITORY,
        "license": (
            "MIT OR Apache-2.0 OR BSD-3-Clause OR GPL-2.0-only OR "
            "GPL-3.0-only OR OGL-UK-3.0 OR CC-BY-SA-4.0"
        ),
        "architecture": {
            arch: {
                "url": f"{release}/fhir-{version}-{platform}.zip",
                "hash": sums[platform].lower(),
            }
            for arch, platform in PLATFORMS.items()
        },
        "bin": "fhir.exe",
        "checkver": {
            "url": "https://api.github.com/repos/fhir-rust/fhir-rust/releases",
            "regex": r"fhir-cli-v([\d.]+)",
        },
        "autoupdate": {
            "architecture": {
                arch: {
                    "url": f"{REPOSITORY}/releases/download/fhir-cli-v$version/fhir-$version-{platform}.zip",
                }
                for arch, platform in PLATFORMS.items()
            },
            "hash": {
                "url": "$baseurl/SHA256SUMS",
            },
        },
    }
    return json.dumps(data, indent=4) + "\n"


def main():
    if len(sys.argv) not in (2, 3):
        sys.exit("usage: release-scoop.py <scoop-bucket checkout> [version]")
    version = sys.argv[2] if len(sys.argv) == 3 else apt["crate_version"]()
    with tempfile.TemporaryDirectory() as scratch:
        sums = {
            platform: hashlib.sha256(
                apt["download"](version, platform, scratch).read_bytes()
            ).hexdigest()
            for platform in PLATFORMS.values()
        }
    bucket_dir = pathlib.Path(sys.argv[1]).resolve() / "bucket"
    bucket_dir.mkdir(parents=True, exist_ok=True)
    out = bucket_dir / f"{PACKAGE_NAME}.json"
    out.write_bytes(manifest(version, sums).encode("utf-8"))
    print(f"Scoop manifest written to {out}")


if __name__ == "__main__":
    main()
