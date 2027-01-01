#!/usr/bin/env python3
"""Is every `FHIR_*` setting in a workflow read by something?

A setting that nothing reads looks like configuration and does nothing: the
SQL Server job set `FHIR_MSSQL_DDL_FULL` and installed two resource types,
and two jobs set a corpus limit no test of theirs reads (audit 2026-12-31,
findings 11 and 23).

A name is set by an `env:` key or a shell assignment in a workflow. It is read
by a string literal in a source file, by a `$NAME` expansion in a script, a
Containerfile or a workflow, or by a name built from a prefix, such as
`"{prefix}_CHAIN_KEY_ID"`. Markdown and comment lines do not count.

    scripts/check-workflow-env.py            # this repository
    scripts/check-workflow-env.py <root>     # another tree (the self-test)

HL7 and FHIR are the registered trademarks of Health Level Seven
International and their use does not constitute an endorsement by HL7.
"""

import pathlib
import re
import subprocess
import sys

SETTING = re.compile(r"^\s*(?:-\s+)?(?:export\s+)?(FHIR_[A-Z0-9_]+)\s*[:=]|(?:\s|\")(FHIR_[A-Z0-9_]+)=")
READ = re.compile(r"""["'](FHIR_[A-Z0-9_]+)["']|\$\{?(FHIR_[A-Z0-9_]+)""")
# `format!("{prefix}_SUFFIX")` reads SUFFIX for every engine prefix.
BUILT = re.compile(r"""["'](?:FHIR_)?\{\w*\}_([A-Z0-9_]+)["']""")
COMMENT = ("#", "//")


def lines(path):
    for number, line in enumerate(path.read_text(errors="replace").splitlines(), 1):
        if not line.strip().startswith(COMMENT):
            yield number, line


def main():
    root = pathlib.Path(
        sys.argv[1] if len(sys.argv) > 1 else pathlib.Path(__file__).resolve().parent.parent
    )
    tracked = subprocess.run(
        ["git", "ls-files", "-z", "-co", "--exclude-standard"],
        cwd=root, check=True, capture_output=True, text=True,
    ).stdout.split("\0")
    read, built, settings = set(), set(), []
    for name in filter(None, tracked):
        path = root / name
        if name.endswith(".md") or name.startswith("fhir-rust.github.io/") or not path.is_file():
            continue
        workflow = name.startswith(".github/workflows/")
        for number, line in lines(path):
            read.update(a or b for a, b in READ.findall(line))
            built.update(BUILT.findall(line))
            if workflow:
                found = SETTING.search(line)
                if found:
                    settings.append((name, number, found.group(1) or found.group(2)))
    def is_read(variable):
        return variable in read or any(
            re.fullmatch(f"FHIR_[A-Z]+_{suffix}", variable) for suffix in built
        )

    unread = [s for s in settings if not is_read(s[2])]
    for name, number, variable in unread:
        print(f"FAIL {name}:{number}: {variable} is set and nothing reads it", file=sys.stderr)
    if unread:
        sys.exit(1)
    print(f"OK: all {len({s[2] for s in settings})} FHIR_* settings in the workflows are read.")


if __name__ == "__main__":
    main()
