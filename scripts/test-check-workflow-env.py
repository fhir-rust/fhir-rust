#!/usr/bin/env python3
"""Self-test for scripts/check-workflow-env.py (T11.10).

HL7 and FHIR are the registered trademarks of Health Level Seven
International and their use does not constitute an endorsement by HL7.
"""

import os
import pathlib
import subprocess
import sys
import tempfile

SCRIPT = pathlib.Path(__file__).resolve().with_name("check-workflow-env.py")


def main():
    failures = []
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    with tempfile.TemporaryDirectory() as scratch:
        root = pathlib.Path(scratch)
        subprocess.run(["git", "init", "-q"], cwd=root, env=env, check=True)
        workflow = root / ".github/workflows/ci.yml"
        workflow.parent.mkdir(parents=True)

        def expect(label, setting, files, passes):
            workflow.write_text(f"jobs:\n  test:\n    env:\n      {setting}\n")
            for name, text in files.items():
                (root / name).write_text(text)
            done = subprocess.run(
                [sys.executable, str(SCRIPT), str(root)],
                env=env, capture_output=True, text=True,
            )
            for name in files:
                (root / name).unlink()
            said = done.stdout + done.stderr
            if (done.returncode == 0) != passes or (not passes and "FHIR_X_Y" not in said):
                failures.append(f"{label}: exit {done.returncode}\n{said}")
            else:
                print(f"ok   {label}")

        key = 'FHIR_X_Y: "1"'
        expect("nothing reads it", key, {}, False)
        expect("a test reads it", key, {"t.rs": 'env::var("FHIR_X_Y")\n'}, True)
        expect("a script expands it", key, {"s.sh": 'echo "${FHIR_X_Y:-1}"\n'}, True)
        expect("only a document names it", key, {"d.md": 'Set "FHIR_X_Y".\n'}, False)
        expect("only a comment names it", key, {"t.rs": '// env::var("FHIR_X_Y")\n'}, False)
        expect("only a longer name is read", key, {"t.rs": 'env::var("FHIR_X_YZ")\n'}, False)
        expect("built from a prefix", key, {"t.rs": 'format!("{prefix}_Y")\n'}, True)
        expect("another suffix built from a prefix", key,
               {"t.rs": 'format!("{prefix}_Z")\n'}, False)
        expect("set by a shell line", "run: export FHIR_X_Y=1", {}, False)
        expect("set and read by the workflow",
               'FHIR_X_Y: "1"\n    steps:\n      - run: echo $FHIR_X_Y', {}, True)

    if failures:
        print("\n".join(f"FAIL {f}" for f in failures), file=sys.stderr)
        sys.exit(1)
    print("OK: check-workflow-env.py finds settings that nothing reads.")


if __name__ == "__main__":
    main()
