"""Exercise the release binary against the local OS using only the standard library."""

import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile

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
# Exercise the platform's real listener table using a private, ephemeral socket.
with socket.socket() as listener:
    listener.bind(("127.0.0.1", 0))
    listener.listen()
    port = listener.getsockname()[1]
    rows = json.loads(run("--json", "--port", str(port), "-f", f"pid:{os.getpid()}"))["processes"]
    assert [row["pid"] for row in rows] == [os.getpid()]
    assert any(item["port"] == port for item in rows[0]["ports"])
    others = json.loads(run("--port", str(port), "--json", "-f", f"-pid:{os.getpid()}"))["processes"]
    assert all(row["pid"] != os.getpid() for row in others)
for view in ("projects", "agents"):
    assert json.loads(run("--view", view, "--top", "0", "--json")) == {view: []}

if os.name == "posix":
    # A Python process started in a nested directory should resolve to its
    # nearest project, including when the temp root is a symlink on macOS.
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        (root / "pyproject.toml").touch()
        (root / "src").mkdir()
        worker = subprocess.Popen(
            [sys.executable, "-c", "import time;time.sleep(45)"], cwd=root / "src"
        )
        try:
            projects = json.loads(run("--projects", "--filter", f"pid:{worker.pid}", "--json"))["projects"]
            assert len(projects) == 1 and worker.pid in projects[0]["pids"]
            assert Path(projects[0]["folder"]).samefile(root)
        finally:
            worker.terminate()
            worker.wait(timeout=5)

print("Snapshot checks passed")
