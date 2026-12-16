"""Exercise the release binary against the local OS using only the standard library."""

import json
import os
from pathlib import Path
import subprocess

exe = "qtop.exe" if os.name == "nt" else "qtop"
binary = Path(__file__).resolve().parents[1] / "target" / "release" / exe


def run(*args):
    return subprocess.check_output([binary, *args], timeout=30).decode("utf-8")


for flags in [("--top", "1", "--json"), ("--json", "--top", "1")]:
    assert len(json.loads(run(*flags))["processes"]) == 1

assert json.loads(run("--json", "--top", "0"))["processes"] == []
rows = json.loads(run("--json", "--sort", "pid"))["processes"]
pids = [row["pid"] for row in rows]
assert os.getpid() in pids
assert pids == sorted(pids, reverse=True)

dump = run("--top", "5", "--dump", "--sort", "pid")
table = dump.splitlines()
header = next(i for i, row in enumerate(table) if row.strip().startswith("PID "))
pids = [int(row.split()[0]) for row in table[header + 1:] if row.strip()]
assert 1 <= len(pids) <= 5
assert pids == sorted(pids, reverse=True)

filtered = json.loads(run("--json", "--filter", f"pid:{os.getpid()}"))
assert [row["pid"] for row in filtered["processes"]] == [os.getpid()]
print("Snapshot checks passed")
