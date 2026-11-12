"""Synthetic end-to-end checks of acceptance exit status and redaction."""
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import tempfile
from unittest.mock import patch
import sys

sys.path.insert(0, str(Path(__file__).parent))
import acceptance
from disk_watch import snapshot

with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    binary = root/"wx"
    tools = [row["name"] for row in json.loads(
        (Path(__file__).parent.parent/"docs/schema/mcp-tools.json").read_text())]
    binary.write_text("""#!/usr/bin/env python3
import json, sys
TOOLS = """+repr(tools)+"""
def envelope():
    return dict(data=[], meta=dict(complete=True, warnings=[]), next_cursor="synthetic")
if sys.argv[1] != "mcp":
    value = envelope()
    if sys.argv[1:3] == ["asr", "status"]:
        value["data"] = [dict(installed=False)]
    if sys.argv[1] == "contacts" and "partial" in sys.argv[0]:
        value["meta"]["complete"] = False
        value["meta"]["warnings"] = [dict(message="PRIVATE_MARKER")]
    print(json.dumps(value))
else:
    for line in sys.stdin:
        request = json.loads(line)
        if "id" not in request:
            continue
        method = request["method"]
        result = {}
        if method == "tools/list":
            result = dict(tools=[dict(name=name) for name in TOOLS])
        if method == "tools/call":
            value = envelope()
            failed = request["params"]["name"] == "transcribe_voice"
            if failed:
                value = dict(error=dict(code="message_not_found", message="PRIVATE_MARKER"))
            result = dict(content=[dict(type="text", text=json.dumps(value))],
                          structuredContent=value, isError=failed)
        print(json.dumps(dict(jsonrpc="2.0", id=request["id"], result=result)), flush=True)
""")
    binary.chmod(0o755)
    (root/".wechatcli").mkdir()
    (root/"source").mkdir()
    (root/".wechatcli"/"config.json").write_text(json.dumps(dict(db_dir=str(root/"source"))))
    for partial in (False, True):
        active = root/("partial-wx" if partial else "wx")
        if partial:
            active.write_bytes(binary.read_bytes())
            active.chmod(0o755)
        output = io.StringIO()
        with patch.object(sys, "argv", ["acceptance", str(active), "--chat", "synthetic",
                                       "--group", "synthetic"]), patch.object(
                acceptance.Path, "home", return_value=root), contextlib.redirect_stdout(output):
            code = acceptance.main()
        assert code == int(partial), output.getvalue()
        assert "PRIVATE_MARKER" not in output.getvalue()
    (root/".wechatcli"/"unknown").symlink_to(root)
    assert snapshot(root/".wechatcli")["unexpected_file_count"] == 1
print("synthetic checks: 3 passed")

# Disk sampler: read a synthetic journal, reject data-directory output, preserve data.
import sqlite3
import subprocess
with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    data = root/"data"
    data.mkdir()
    with sqlite3.connect(data/"state.db") as conn:
        conn.execute("CREATE TABLE journal(seq INTEGER PRIMARY KEY)")
        conn.executemany("INSERT INTO journal VALUES (?)", [(1,), (2,)])
    assert snapshot(data)["journal_rows"] == 2
    script = Path(__file__).with_name("disk_watch.py")
    output = root/"measurements.jsonl"
    result = subprocess.run([sys.executable, str(script), "--data-dir", str(data),
                             "--samples", "1", "--output", str(output)], capture_output=True)
    assert result.returncode == 0
    rows = [json.loads(line) for line in output.read_text().splitlines()]
    assert rows[0]["journal_rows"] == 2 and rows[-1]["sample_count"] == 1
    bad = subprocess.run([sys.executable, str(script), "--data-dir", str(data),
                          "--samples", "1", "--output", str(data/"bad")], capture_output=True)
    assert bad.returncode == 1 and not (data/"bad").exists()

# Uninstall uses a temporary HOME and fake wx only; no actual account or Keychain access.
import os
with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    binary = root/".local/bin/wx"
    binary.parent.mkdir(parents=True)
    binary.write_text("#!/bin/sh\n[ \"$1\" = daemon ] && [ \"$2\" = stop ]\n")
    binary.chmod(0o755)
    data = root/".wechatcli"
    data.mkdir()
    (data/"state.db").write_bytes(b"synthetic")
    script = Path(__file__).with_name("uninstall.sh")
    env = dict(os.environ, HOME=str(root))
    dry = subprocess.run(["sh", str(script), "--dry-run"], env=env, capture_output=True)
    assert dry.returncode == 0 and binary.exists()
    cancel = subprocess.run(["sh", str(script), "--keep-data"], env=env,
                            input=b"n\n", capture_output=True)
    assert cancel.returncode == 1 and binary.exists()
    keep = subprocess.run(["sh", str(script), "--keep-data"], env=env,
                          input=b"y\n", capture_output=True)
    assert keep.returncode == 0 and not binary.exists() and (data/"state.db").exists()
print("disk/uninstall synthetic checks: 6 passed")
