#!/usr/bin/env python3
"""Publish the `fhir` command to the Homebrew tap fhir-rust/homebrew-tap.

    scripts/release-brew.py ../homebrew-tap <new directory for the bottles>
    gh release create fhir-<version> <that directory>/* -R fhir-rust/homebrew-tap
    cd ../homebrew-tap && git add -A && git commit && git push

Writes Formula/fhir.rb from the archives that
.github/workflows/fhir-cli-release.yml attached to the GitHub release
fhir-cli-v<version>, recording the checksum of each after release-apt.py's
`download` has verified it. Needs gh and Python 3.

Also writes a bottle for each platform, holding the same binary. Without one
Homebrew treats the formula as a build from source, and refuses to install it on
a Mac whose Command Line Tools are out of date. The formula names the bottles,
so their release must exist before the formula is pushed. The same archives
always give the same bottles.

HL7 and FHIR are the registered trademarks of Health Level Seven
International and their use does not constitute an endorsement by HL7.
"""

import gzip
import hashlib
import io
import pathlib
import runpy
import sys
import tarfile
import tempfile

apt = runpy.run_path(str(pathlib.Path(__file__).with_name("release-apt.py")))
# Each platform with its bottle's tag. A macOS bottle also serves every later
# version of macOS; these are the oldest the binaries run on.
PLATFORMS = {
    "macos-arm64": "arm64_big_sur",
    "macos-x86_64": "big_sur",
    "linux-arm64": "arm64_linux",
    "linux-x86_64": "x86_64_linux",
}


def bottle(archive, version, source):
    """The bottle for a released archive; `source` is the formula it was made by."""
    keg = f"fhir/{version}"
    files = {f"{keg}/.brew/fhir.rb": (source.encode(), 0o644)}
    with tarfile.open(archive) as released:
        for member in released:
            name = pathlib.PurePosixPath(member.name).name
            if member.isfile():
                program = name == "fhir"
                files[f"{keg}/{'bin/' if program else ''}{name}"] = (
                    released.extractfile(member).read(),
                    0o755 if program else 0o644,
                )
    out = io.BytesIO()
    with gzip.GzipFile(fileobj=out, mode="wb", mtime=0) as packed:
        with tarfile.open(fileobj=packed, mode="w") as tar:
            for name, (content, mode) in sorted(files.items()):
                entry = tarfile.TarInfo(name)
                entry.size, entry.mode = len(content), mode
                tar.addfile(entry, io.BytesIO(content))
    return out.getvalue()


def bottle_block(version, bottles):
    root = "https://github.com/fhir-rust/homebrew-tap/releases/download"
    lines = ["  bottle do", f'    root_url "{root}/fhir-{version}"']
    width = max(map(len, bottles)) + 1
    for tag, content in bottles.items():
        digest = hashlib.sha256(content).hexdigest()
        lines.append(
            f'    sha256 cellar: :any_skip_relocation, {tag + ":":<{width}} "{digest}"'
        )
    return "\n".join(lines + ["  end", "", ""])


def formula(version, sums, bottle_lines=""):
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

{bottle_lines}{block("macos", "macos-arm64", "macos-x86_64")}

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
        sys.exit("usage: release-brew.py <homebrew-tap checkout> <new bottle directory>")
    tap = pathlib.Path(sys.argv[1]).resolve()
    directory = pathlib.Path(sys.argv[2]).resolve()
    directory.mkdir()
    version = apt["crate_version"]()
    with tempfile.TemporaryDirectory() as scratch:
        archives = {p: apt["download"](version, p, scratch) for p in PLATFORMS}
        sums = {
            p: hashlib.sha256(a.read_bytes()).hexdigest() for p, a in archives.items()
        }
        source = formula(version, sums)
        bottles = {
            tag: bottle(archives[p], version, source) for p, tag in PLATFORMS.items()
        }
    for tag, content in bottles.items():
        (directory / f"fhir-{version}.{tag}.bottle.tar.gz").write_bytes(content)
    text = formula(version, sums, bottle_block(version, bottles))
    (tap / "Formula/fhir.rb").write_text(text)
    print(f"formula and bottles written for {version}; create their release first:")
    print(f"gh release create fhir-{version} {directory}/* -R fhir-rust/homebrew-tap")


if __name__ == "__main__":
    main()
