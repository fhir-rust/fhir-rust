#!/usr/bin/env python3
"""Write the Chocolatey package source of the `fhir` command.

    scripts/release-choco.py dist/choco            # version of fhir/fhir-cli/Cargo.toml
    scripts/release-choco.py dist/choco 0.3.2      # explicit published version
    choco pack dist/choco/fhir/fhir.nuspec --out dist/choco
    choco push dist/choco/fhir.<version>.nupkg --source https://push.chocolatey.org/

Writes `fhir.nuspec`, `tools/chocolateyinstall.ps1`, `tools/VERIFICATION.txt`,
and `tools/LICENSE.txt` under `<out>/fhir/`. The install script downloads the
Windows zip (`windows-x86_64` or `windows-arm64`) that
.github/workflows/fhir-cli-release.yml attached to the GitHub release
`fhir-cli-v<version>`, verified against the SHA-256 computed after
release-apt.py's `download` has verified the release checksums.
.github/workflows/fhir-cli-choco.yml packs, installs, verifies, and optionally
publishes the package on Windows x64 and Arm64. Needs gh and Python 3.

HL7 and FHIR are the registered trademarks of Health Level Seven
International and their use does not constitute an endorsement by HL7.
"""

import hashlib
import pathlib
import runpy
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
apt = runpy.run_path(str(pathlib.Path(__file__).with_name("release-apt.py")))

PACKAGE_ID = "fhir"
PLATFORMS = {"x64": "windows-x86_64", "arm64": "windows-arm64"}
REPOSITORY = "https://github.com/fhir-rust/fhir-rust"
LICENSE_PATH = ROOT / "fhir/fhir-cli/LICENSE.md"


def package_files(version, sums, license_text=None):
    """Relative file path to UTF-8 text. `sums` maps platform -> lowercase hex SHA-256."""
    release = f"{REPOSITORY}/releases/download/fhir-cli-v{version}"
    x64_url = f"{release}/fhir-{version}-windows-x86_64.zip"
    arm64_url = f"{release}/fhir-{version}-windows-arm64.zip"
    x64_sum = sums["windows-x86_64"].lower()
    arm64_sum = sums["windows-arm64"].lower()

    if license_text is None:
        license_text = LICENSE_PATH.read_text(encoding="utf-8")

    nuspec = f"""<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://schemas.microsoft.com/packaging/2015/06/nuspec.xsd">
  <metadata>
    <id>{PACKAGE_ID}</id>
    <version>{version}</version>
    <title>fhir (FHIR CLI)</title>
    <authors>Joel Parker Henderson</authors>
    <owners>fhir-rust</owners>
    <projectUrl>{REPOSITORY}</projectUrl>
    <projectSourceUrl>{REPOSITORY}</projectSourceUrl>
    <packageSourceUrl>{REPOSITORY}/blob/fhir-cli-v{version}/scripts/release-choco.py</packageSourceUrl>
    <docsUrl>https://fhir-rust.github.io/</docsUrl>
    <bugTrackerUrl>{REPOSITORY}/issues</bugTrackerUrl>
    <licenseUrl>{REPOSITORY}/blob/fhir-cli-v{version}/fhir/fhir-cli/LICENSE.md</licenseUrl>
    <requireLicenseAcceptance>false</requireLicenseAcceptance>
    <releaseNotes>{REPOSITORY}/releases/tag/fhir-cli-v{version}</releaseNotes>
    <tags>fhir hl7 healthcare cli test-data portable</tags>
    <summary>Command-line tool for fake FHIR data</summary>
    <description>Generates seeded, reproducible, fake (random) FHIR resources and message Bundles that pass structural validation. Not clinically plausible records.

HL7 and FHIR are the registered trademarks of Health Level Seven International and their use does not constitute an endorsement by HL7.</description>
  </metadata>
  <files>
    <file src="tools\\**" target="tools" />
  </files>
</package>
"""

    install_ps1 = f"""$ErrorActionPreference = 'Stop'

$toolsDir = "$(Split-Path -Parent $MyInvocation.MyCommand.Definition)"

# Chocolatey can run as an emulated x64 process on Arm64 Windows, where the
# process environment and .NET both say x64. The machine's own value is here.
$machine = (Get-ItemProperty -Path 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment' -Name PROCESSOR_ARCHITECTURE).PROCESSOR_ARCHITECTURE

if ($machine -eq 'ARM64') {{
  $url = '{arm64_url}'
  $checksum = '{arm64_sum}'
}} else {{
  $url = '{x64_url}'
  $checksum = '{x64_sum}'
}}

$packageArgs = @{{
  packageName    = $env:ChocolateyPackageName
  unzipLocation  = $toolsDir
  url64bit       = $url
  checksum64     = $checksum
  checksumType64 = 'sha256'
}}

Install-ChocolateyZipPackage @packageArgs
"""

    verification = f"""VERIFICATION

Verification is intended to assist the Chocolatey moderators and community in
verifying that this package's contents are trustworthy.

The binaries are downloaded directly from the official GitHub release for tag
`fhir-cli-v{version}` built by `.github/workflows/fhir-cli-release.yml`:

- x64 zip:   {x64_url}
  SHA-256:   {x64_sum}
- Arm64 zip: {arm64_url}
  SHA-256:   {arm64_sum}

Verify against the release's `SHA256SUMS` file at:
  {release}/SHA256SUMS

Source repository: {REPOSITORY}
"""

    return {
        f"{PACKAGE_ID}.nuspec": nuspec,
        "tools/chocolateyinstall.ps1": install_ps1,
        "tools/VERIFICATION.txt": verification,
        "tools/LICENSE.txt": license_text,
    }


def main():
    if len(sys.argv) not in (2, 3):
        sys.exit("usage: release-choco.py <output directory> [version]")
    version = sys.argv[2] if len(sys.argv) == 3 else apt["crate_version"]()
    with tempfile.TemporaryDirectory() as scratch:
        sums = {
            platform: hashlib.sha256(
                apt["download"](version, platform, scratch).read_bytes()
            ).hexdigest()
            for platform in PLATFORMS.values()
        }
    into = pathlib.Path(sys.argv[1]).resolve() / PACKAGE_ID
    (into / "tools").mkdir(parents=True, exist_ok=True)
    for rel, text in package_files(version, sums).items():
        path = into / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(text.encode("utf-8"))
    print(f"Chocolatey package source written to {into}")
    print(f"Next: choco pack {into / (PACKAGE_ID + '.nuspec')} --out {into.parent}")


if __name__ == "__main__":
    main()
