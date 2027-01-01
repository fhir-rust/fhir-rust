#!/usr/bin/env python3
"""Is a Windows program built for the named architecture?

    scripts/check-pe-machine.py <file.exe> <X64|ARM64>

`fhir --version` cannot tell: Windows on Arm runs x64 programs, so the
Chocolatey job passed while installing the x64 program there (audit
2026-12-31, finding 6). This reads the machine type from the file's header.
The names are those of GitHub's RUNNER_ARCH.

HL7 and FHIR are the registered trademarks of Health Level Seven
International and their use does not constitute an endorsement by HL7.
"""

import pathlib
import struct
import sys

MACHINES = {"X64": 0x8664, "ARM64": 0xAA64}


def machine(data):
    """The COFF machine type of a PE file, or ValueError."""
    if data[:2] != b"MZ" or len(data) < 0x40:
        raise ValueError("not a Windows program")
    offset = struct.unpack_from("<I", data, 0x3C)[0]
    if data[offset:offset + 4] != b"PE\0\0" or len(data) < offset + 6:
        raise ValueError("no PE header")
    return struct.unpack_from("<H", data, offset + 4)[0]


def main():
    if len(sys.argv) != 3 or sys.argv[2] not in MACHINES:
        sys.exit("usage: check-pe-machine.py <file.exe> <X64|ARM64>")
    try:
        found = machine(pathlib.Path(sys.argv[1]).read_bytes())
    except (OSError, ValueError) as error:
        sys.exit(f"FAIL: {sys.argv[1]}: {error}")
    if found != MACHINES[sys.argv[2]]:
        sys.exit(f"FAIL: {sys.argv[1]} is machine {found:#06x}, not {sys.argv[2]}")
    print(f"OK: {sys.argv[1]} is {sys.argv[2]}.")


if __name__ == "__main__":
    main()
