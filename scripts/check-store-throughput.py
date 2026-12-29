"""Compare a controlled release benchmark run on stdin with BENCHMARKS.md (T11.5)."""

import argparse
import re
import sys
from decimal import Decimal

# Compare at the precision printed by the benchmark. These are the original
# measured rates, without a machine-independent slowdown allowance.
BASELINES = {
    "postgresql": {"load": (100_000, Decimal("6146"))},
    "sqlite": {
        "single_put": (1_000, Decimal("4533.1")),
        "batch_transact(100)": (9_000, Decimal("21636")),
    },
}


def check(port, report):
    errors = []
    for label, (rows, floor) in BASELINES[port].items():
        samples = re.findall(
            rf"BENCH {re.escape(label)}: (\d+)/(\d+) (?:resources )?in [\d.]+s "
            r"(?:→ |\()([0-9]+(?:\.[0-9]+)?) res/s",
            report,
        )
        if len(samples) != 1:
            errors.append(f"{label} expected one sample, got {len(samples)}")
            continue
        done, attempted, rate = samples[0]
        if int(done) != rows or int(attempted) != rows:
            errors.append(f"{label} expected {rows} successful writes, got {done}/{attempted}")
        if Decimal(rate) < floor:
            errors.append(f"{label} measured {rate} res/s, below {floor} res/s")
    if errors:
        raise ValueError("\n".join(errors))


def self_test():
    pg = "BENCH load: 100000/100000 resources in 16.3s → 6146 res/s (12 workers)"
    single = "BENCH single_put: 1000/1000 in 0.221s (4533.1 res/s, median=0.18ms)"
    batch = "BENCH batch_transact(100): 9000/9000 in 0.416s (21636 res/s)"
    sqlite = single + "\n" + batch
    check("postgresql", pg)
    check("sqlite", sqlite)
    for port, report in [
        ("postgresql", ""),
        ("postgresql", pg + "\n" + pg),
        ("postgresql", pg.replace("100000", "0")),
        ("postgresql", pg.replace("6146", "6145")),
        ("sqlite", single),
        ("sqlite", sqlite.replace("4533.1", "4533.0")),
        ("sqlite", sqlite.replace("21636", "21635")),
        ("sqlite", sqlite.replace("9000/", "8999/")),
    ]:
        try:
            check(port, report)
        except ValueError:
            continue
        raise AssertionError(f"accepted invalid {port} report {report!r}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=[*BASELINES, "self-test"])
    mode = parser.parse_args().mode
    if mode == "self-test":
        self_test()
    else:
        report = sys.stdin.read()
        print(report, end="", flush=True)
        try:
            check(mode, report)
        except ValueError as error:
            sys.exit(str(error))
        print(f"{mode} met the recorded throughput baseline.")
