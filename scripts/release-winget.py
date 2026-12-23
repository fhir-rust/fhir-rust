#!/usr/bin/env python3
"""Write the winget manifests of the `fhir` command.

    scripts/release-winget.py ../winget-pkgs   # version of fhir/fhir-cli/Cargo.toml
    winget validate --manifest ../winget-pkgs/manifests/f/fhir-rust/fhir/<version>

The directory is a checkout of a fork of microsoft/winget-pkgs, or any other
place: the files go under manifests/f/fhir-rust/fhir/<version>/. A pull request
to microsoft/winget-pkgs publishes them. The manifests name the Windows zips
that .github/workflows/fhir-cli-release.yml attached to the GitHub release
fhir-cli-v<version>, with the checksum of each after release-apt.py's
`download` has verified it. .github/workflows/fhir-cli-winget.yml installs from
these manifests on Windows x64 and Arm64: run it before the pull request. Needs
gh and Python 3.

HL7 and FHIR are the registered trademarks of Health Level Seven
International and their use does not constitute an endorsement by HL7.
"""

import hashlib
import pathlib
import runpy
import sys
import tempfile

apt = runpy.run_path(str(pathlib.Path(__file__).with_name("release-apt.py")))
# Permanent: winget knows an installed package by this name.
IDENTIFIER = "fhir-rust.fhir"
SCHEMA = "1.28.0"
PLATFORMS = {"x64": "windows-x86_64", "arm64": "windows-arm64"}
REPOSITORY = "https://github.com/fhir-rust/fhir-rust"


def manifest(kind, version, body):
    return f"""# yaml-language-server: $schema=https://aka.ms/winget-manifest.{kind}.{SCHEMA}.schema.json

PackageIdentifier: {IDENTIFIER}
PackageVersion: {version}
{body.strip()}
ManifestType: {kind}
ManifestVersion: {SCHEMA}
"""


def manifests(version, sums):
    """File name to text. `sums` maps each platform to its zip's SHA-256."""
    release = f"{REPOSITORY}/releases/download/fhir-cli-v{version}"
    installers = "\n".join(
        f"""- Architecture: {cpu}
  InstallerUrl: {release}/fhir-{version}-{platform}.zip
  InstallerSha256: {sums[platform].upper()}"""
        for cpu, platform in PLATFORMS.items()
    )
    return {
        f"{IDENTIFIER}.yaml": manifest("version", version, "DefaultLocale: en-US"),
        f"{IDENTIFIER}.installer.yaml": manifest("installer", version, f"""
InstallerType: zip
NestedInstallerType: portable
NestedInstallerFiles:
- RelativeFilePath: fhir.exe
  PortableCommandAlias: fhir
Commands:
- fhir
Installers:
{installers}
"""),
        f"{IDENTIFIER}.locale.en-US.yaml": manifest("defaultLocale", version, f"""
PackageLocale: en-US
Publisher: fhir-rust
PublisherUrl: https://github.com/fhir-rust
PublisherSupportUrl: {REPOSITORY}/issues
PackageName: fhir
PackageUrl: {REPOSITORY}
License: MIT OR Apache-2.0 OR BSD-3-Clause OR GPL-2.0-only OR GPL-3.0-only OR OGL-UK-3.0 OR CC-BY-SA-4.0
LicenseUrl: {REPOSITORY}/blob/fhir-cli-v{version}/fhir/fhir-cli/LICENSE.md
ShortDescription: Command-line tool for fake FHIR data
Description: |-
  Generates seeded, reproducible, fake (random) FHIR resources and message
  Bundles that pass structural validation. Not clinically plausible records.

  HL7 and FHIR are the registered trademarks of Health Level Seven
  International and their use does not constitute an endorsement by HL7.
Moniker: fhir
Tags:
- cli
- fhir
- healthcare
- hl7
- test-data
ReleaseNotesUrl: {REPOSITORY}/releases/tag/fhir-cli-v{version}
"""),
    }


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: release-winget.py <winget-pkgs checkout>")
    version = apt["crate_version"]()
    with tempfile.TemporaryDirectory() as scratch:
        sums = {
            platform: hashlib.sha256(
                apt["download"](version, platform, scratch).read_bytes()
            ).hexdigest()
            for platform in PLATFORMS.values()
        }
    into = pathlib.Path(sys.argv[1]).resolve() / "manifests/f/fhir-rust/fhir" / version
    into.mkdir(parents=True, exist_ok=True)
    for name, text in manifests(version, sums).items():
        (into / name).write_bytes(text.encode())
    print(f"manifests written to {into}")


if __name__ == "__main__":
    main()
