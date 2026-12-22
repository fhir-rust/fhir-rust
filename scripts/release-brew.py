#!/usr/bin/env python3
"""Publish the `fhir` command to the Homebrew tap fhir-rust/homebrew-tap.

    scripts/release-brew.py ../homebrew-tap
    cd ../homebrew-tap && git add -A && git commit && git push

Writes Formula/fhir.rb from the archives that
.github/workflows/fhir-cli-release.yml attached to the GitHub release
fhir-cli-v<version>, recording the checksum of each after release-apt.py's
`download` has verified it. Needs gh and Python 3.

HL7 and FHIR are the registered trademarks of Health Level Seven
International and their use does not constitute an endorsement by HL7.
"""

import hashlib
import pathlib
import runpy
import sys
import tempfile

apt = runpy.run_path(str(pathlib.Path(__file__).with_name("release-apt.py")))
PLATFORMS = ("macos-arm64", "macos-x86_64", "linux-arm64", "linux-x86_64")


def formula(version, sums):
    def block(system, arm, intel):
        url = "https://github.com/fhir-rust/fhir-rust/releases/download"
        lines = [f"  on_{system} do"]
        for cpu, platform in (("arm", arm), ("intel", intel)):
            lines += [
                f"    on_{cpu} do",
                f'      url "{url}/fhir-cli-v{version}/fhir-{version}-{platform}.tar.gz"',
                f'      sha256 "{sums[platform]}"',
                "    end",
            ]
        return "\n".join(lines + ["  end"])

    return f"""class Fhir < Formula
  desc "Fake FHIR data on the command-line: resources and message Bundles"
  homepage "https://github.com/fhir-rust/fhir-rust"
  version "{version}"
  license any_of: [
    "MIT", "Apache-2.0", "BSD-3-Clause", "GPL-2.0-only", "GPL-3.0-only",
    "OGL-UK-3.0", "CC-BY-SA-4.0"
  ]

{block("macos", "macos-arm64", "macos-x86_64")}

{block("linux", "linux-arm64", "linux-x86_64")}

  def install
    bin.install "fhir"
  end

  test do
    assert_match version.to_s, shell_output("#{{bin}}/fhir --version")
    assert_match '"resourceType":"Patient"',
                 shell_output("#{{bin}}/fhir fake -q -s 1 -f ndjson Patient")
  end
end
"""


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: release-brew.py <homebrew-tap checkout>")
    tap = pathlib.Path(sys.argv[1]).resolve()
    version = apt["crate_version"]()
    with tempfile.TemporaryDirectory() as scratch:
        sums = {
            platform: hashlib.sha256(
                apt["download"](version, platform, scratch).read_bytes()
            ).hexdigest()
            for platform in PLATFORMS
        }
    (tap / "Formula/fhir.rb").write_text(formula(version, sums))
    print(f"formula written for {version}")


if __name__ == "__main__":
    main()
