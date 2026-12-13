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

def classify_warnings(complete, *codes):
    return acceptance.classify({
        "data": [],
        "meta": {"complete": complete, "warnings": [{"code": code} for code in codes]},
    })[0]


assert classify_warnings(True, "xml_parse_failed") == "success"
assert classify_warnings(False, "missing_key", "xml_field_invalid") == "known_gap"
assert classify_warnings(False, "missing_key", "partial_read_failed", "xml_parse_failed") == "failure"
assert classify_warnings(False, "xml_parse_failed") == "failure"
assert acceptance.classify({
    "data": [],
    "meta": {"complete": False, "warnings": [
        {"code": "missing_key", "source": "message/message_0.db"},
        {"code": "xml_field_invalid", "source": "session/session.db"},
    ]},
}) == ("known_gap", ["message/message_0.db"])
print("warning classification checks: 5 passed")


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
    if sys.argv[1:] == ["attachments", "synthetic", "--kind", "image", "-n", "5", "--json"] and "ocr-" in sys.argv[0]:
        value["data"] = [dict(attachment_id="PRIVATE_MARKER"), dict(attachment_id="second")]
    if sys.argv[1:3] == ["asr", "status"]:
        value["data"] = [dict(installed=False)]
    if sys.argv[1] == "contacts" and "partial" in sys.argv[0]:
        value["meta"]["complete"] = False
        value["meta"]["warnings"] = [dict(message="PRIVATE_MARKER")]
    if sys.argv[1] == "contacts" and "gap" in sys.argv[0]:
        value["meta"] = dict(complete=False, warnings=[dict(code="missing_key", source="favorite/favorite.db")])
    if sys.argv[1] == "doctor" and "doctorgap" in sys.argv[0]:
        value["data"] = [dict(ok=False, known_key_gap=True, missing_sources=["message/biz_message_0.db"])]
    if sys.argv[1] == "doctor" and "stopped" in sys.argv[0]:
        value["data"] = [dict(name="daemon socket", ok=True, detail="not running; starts on query")]
    if sys.argv[1] == "doctor" and "badsocket" in sys.argv[0]:
        value["data"] = [dict(name="daemon socket", ok=False, detail="unresponsive")]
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
                value = dict(error=dict(code="message_not_found", message="PRIVATE_MARKER", details=None), meta=None)
            if request["params"]["name"] == "ocr_image":
                assert request["params"]["arguments"] == dict(chat="synthetic", message="PRIVATE_MARKER")
                if "ocr-rpc" in sys.argv[0]:
                    print(json.dumps(dict(jsonrpc="2.0", id=request["id"],
                        error=dict(code=-32603, message="PRIVATE_MARKER"))), flush=True)
                    continue
                failed = "ocr-error" in sys.argv[0]
                if failed:
                    value = dict(error=dict(code="missing_key", message="PRIVATE_MARKER"))
                else:
                    value["data"] = [dict(text="PRIVATE_MARKER")]
            result = dict(content=[dict(type="text", text=json.dumps(value))],
                          structuredContent=value, isError=failed)
        print(json.dumps(dict(jsonrpc="2.0", id=request["id"], result=result)), flush=True)
""")
    binary.chmod(0o755)
    (root/".wechatcli").mkdir()
    (root/"source").mkdir()
    (root/".wechatcli"/"config.json").write_text(json.dumps(dict(db_dir=str(root/"source"))))
    for name in ("wx", "partial-wx", "gap-wx", "doctorgap-wx", "stopped-wx", "badsocket-wx", "ocr-ok", "ocr-error", "ocr-rpc"):
        partial = name in ("partial-wx", "badsocket-wx", "ocr-error", "ocr-rpc")
        active = root/name
        if name != "wx":
            active.write_bytes(binary.read_bytes())
            active.chmod(0o755)
        output = io.StringIO()
        with patch.object(sys, "argv", ["acceptance", str(active), "--chat", "synthetic",
                                       "--group", "synthetic"]), patch.object(
                acceptance.Path, "home", return_value=root), contextlib.redirect_stdout(output):
            code = acceptance.main()
        assert code == int(partial), output.getvalue()
        assert "PRIVATE_MARKER" not in output.getvalue()
        records = [json.loads(line) for line in output.getvalue().splitlines()]
        ocr, = [row for row in records if row.get("tool") == "ocr_image"]
        if name == "ocr-ok":
            assert ocr["count"] == 1 and ocr["characters"] == len("PRIVATE_MARKER")
        elif name in ("ocr-error", "ocr-rpc"):
            assert ocr["error_code"] == ("missing_key" if name == "ocr-error" else "protocol_error")
            assert records[-1]["failure_count"] == 1
        else:
            assert ocr["status"] == "skipped"
    (root/".wechatcli"/"unknown").symlink_to(root)
    assert snapshot(root/".wechatcli")["unexpected_file_count"] == 1
print("synthetic checks: 10 passed")

# Disk sampler: read a synthetic journal, reject data-directory output, preserve data.
import sqlite3
import subprocess
with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    data = root/"data"
    data.mkdir()
    with contextlib.closing(sqlite3.connect(data/"state.db")) as conn, conn:
        conn.execute("CREATE TABLE journal(seq INTEGER PRIMARY KEY)")
        conn.executemany("INSERT INTO journal VALUES (?)", [(1,), (2,)])
    # Retain a reference so interpreter garbage collection cannot mask a leak.
    reader = sqlite3.connect((data/"state.db").as_uri()+"?mode=ro", uri=True)
    with patch("disk_watch.sqlite3.connect", return_value=reader):
        assert snapshot(data)["journal_rows"] == 2
    try:
        reader.execute("SELECT 1")
    except sqlite3.ProgrammingError:
        pass
    else:
        raise AssertionError("sampler left its SQLite connection open")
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

# Classification never exempts mixed failures or malformed envelopes.
gap = dict(data=[], meta=dict(complete=False, warnings=[dict(code="missing_key", source="message/biz_message_0.db")]))
assert acceptance.classify(gap)[0] == "known_gap"
assert acceptance.classify(dict(error=dict(code="missing_key", details=dict(source="favorite/favorite.db"))), 1)[0] == "known_gap"
gap["meta"]["warnings"].append(dict(code="partial_read_failed"))
assert acceptance.classify(gap)[0] == "failure"
for bad in ([], {}, dict(data=[], meta=dict(complete=False, warnings=[]))):
    assert acceptance.classify(bad)[0] == "failure"
print("classification synthetic checks: 6 passed")

# Nullable error details/meta/error must never crash classification or reporting.
assert acceptance.classify(dict(error=dict(code="internal", details=None)), 1) == ("failure", [])
assert acceptance.classify(dict(error=dict(code="missing_key", details=None)), 1) == ("known_gap", [])
assert acceptance.classify(dict(data=[], meta=None, error=None)) == ("failure", [])
assert acceptance.classify(dict(data=[], meta=dict(complete=True, warnings=None), error=None)) == ("success", [])
print("nullable diagnostics synthetic checks: 4 passed")
