#!/usr/bin/env python3
"""Publish the `fhir` command to the Homebrew tap fhir-rust/homebrew-tap.

    scripts/release-apt.py ../apt                # first: its Linux binaries are reused
    scripts/release-brew.py ../homebrew-tap ../apt
    cd ../homebrew-tap && git add -A && git commit && git push

Builds the published fhir-cli crate for both Macs, repacks the Linux binaries
from the .deb files, uploads one archive per platform to the GitHub release
fhir-cli-v<version>, and writes Formula/fhir.rb. Needs rustup, cargo and gh.

HL7 and FHIR are the registered trademarks of Health Level Seven
International and their use does not constitute an endorsement by HL7.
"""

import hashlib
import io
import pathlib
import runpy
import subprocess
import sys
import tarfile
import tempfile

apt = runpy.run_path(str(pathlib.Path(__file__).with_name("release-apt.py")))
ROOT, tar_gz = apt["ROOT"], apt["tar_gz"]
MACS = {"macos-arm64": "aarch64-apple-darwin", "macos-x86_64": "x86_64-apple-darwin"}
LINUXES = {"linux-arm64": "arm64", "linux-x86_64": "amd64"}


def from_deb(path):
    """The program inside a .deb that release-apt.py wrote."""
    blob, at = path.read_bytes(), 8
    while at < len(blob):
        name, size = blob[at:at + 16].decode().strip(), int(blob[at + 48:at + 58])
        if name == "data.tar.gz":
            body = io.BytesIO(blob[at + 60:at + 60 + size])
            with tarfile.open(fileobj=body, mode="r:gz") as tar:
                return tar.extractfile("./usr/bin/fhir").read()
        at += 60 + size + size % 2
    raise ValueError(f"{path}: no data.tar.gz")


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
    if len(sys.argv) != 3:
        sys.exit("usage: release-brew.py <homebrew-tap checkout> <apt checkout>")
    tap, pool = pathlib.Path(sys.argv[1]).resolve(), pathlib.Path(sys.argv[2]).resolve()
    version = apt["crate_version"]()
    licence = (ROOT / "fhir/fhir-cli/LICENSE.md").read_bytes()
    out = ROOT / "target/brew"
    out.mkdir(parents=True, exist_ok=True)

    programs = {
        platform: from_deb(pool / f"pool/main/f/fhir/fhir_{version}-1_{arch}.deb")
        for platform, arch in LINUXES.items()
    }
    with tempfile.TemporaryDirectory() as scratch:
        for platform, target in MACS.items():
            binary = apt["build"](version, target, pathlib.Path(scratch) / platform)
            programs[platform] = binary.read_bytes()

    sums, archives = {}, []
    for platform, program in programs.items():
        path = out / f"fhir-{version}-{platform}.tar.gz"
        path.write_bytes(tar_gz([("fhir", program, 0o755), ("LICENSE.md", licence, 0o644)]))
        sums[platform] = hashlib.sha256(path.read_bytes()).hexdigest()
        archives.append(str(path))

    # No --clobber: a released archive never changes under a formula's checksum.
    subprocess.run(["gh", "release", "upload", f"fhir-cli-v{version}", *archives,
                    "--repo", "fhir-rust/fhir-rust"], check=True)
    (tap / "Formula/fhir.rb").write_text(formula(version, sums))
    print(f"formula written for {version}")


if __name__ == "__main__":
    main()
