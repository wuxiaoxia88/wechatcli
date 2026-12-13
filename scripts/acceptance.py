#!/usr/bin/env python3
"""CLI and MCP acceptance; report counts/completeness/error codes only, never content.

MCP ocr_image uses the first image attachment, reports only aggregate metrics,
and skips chats without images. All OCR tool errors count as failures.
"""
import argparse
import json
import subprocess
import selectors
import os
import sqlite3
import time
from pathlib import Path
from disk_watch import snapshot


# Match the per-record hints recognized by wx-core's response metadata.
RECORD_HINTS = ("sender_unknown", "xml_parse_failed", "xml_field_invalid",
                "sns_unsupported_format", "sns_invalid_numeric_field")


def classify(value, code=0):
    """Return strict outcome and relative sources; never copy response messages."""
    if not isinstance(value, dict):
        return "failure", []
    meta = (value.get("meta", {}) or {})
    error = (value.get("error", {}) or {})
    warnings = (meta.get("warnings") or [])
    sources = [w.get("source") for w in warnings
               if isinstance(w, dict) and w.get("code") not in RECORD_HINTS]
    sources += [(error.get("details", {}) or {}).get("source")]
    sources = sorted({s for s in sources if isinstance(s, str)
                      and not s.startswith("/") and ".." not in s.split("/") and s.endswith(".db")})
    valid = isinstance(value.get("data"), list) and isinstance(meta.get("complete"), bool)
    # sessions_incomplete 由会话列表的 missing_key 传导而来（timeline）；只在同时存在 missing_key 时视为派生缺口。
    codes = [w.get("code") if isinstance(w, dict) else None for w in warnings]
    blocking_codes = [c for c in codes if c not in RECORD_HINTS]
    gap_only = ("missing_key" in blocking_codes
                and all(c in ("missing_key", "sessions_incomplete") for c in blocking_codes))
    if error.get("code") == "missing_key" or (valid and meta["complete"] is False
            and gap_only and not error):
        return "known_gap", sources
    return ("success" if valid and code == 0 and not error and meta["complete"] else "failure"), sources


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", help="absolute path to wx")
    parser.add_argument("--chat", required=True, help="chat name or username (kept in memory)")
    parser.add_argument("--group", required=True, help="group name or username")
    parser.add_argument("--voice-message", help="voice msg_key or server_id; required when model installed")
    args = parser.parse_args()
    if not args.binary.startswith("/"):
        parser.error("binary must be an absolute path")
    failures = 0
    known_key_gaps = []
    data_root = Path.home()/".wechatcli"
    config = json.loads((data_root/"config.json").read_bytes())
    source = Path(config["db_dir"])
    def source_stats():
        return {p: (p.stat().st_size, p.stat().st_mtime_ns)
                for p in source.rglob("*") if p.is_file() and not p.name.endswith("-shm")}
    before_source = source_stats()

    def check(value, code=0, command="unknown"):
        nonlocal failures
        valid = (isinstance(value, dict) and isinstance(value.get("data"), list)
                 and isinstance((value.get("meta", {}) or {}).get("complete"), bool))
        complete = (value.get("meta", {}) or {}).get("complete") if isinstance(value, dict) else None
        error = (value.get("error", {}) or {}).get("code") if isinstance(value, dict) else None
        outcome, sources = classify(value, code)
        failures += int(outcome == "failure")
        if command == "ocr_image" and outcome == "known_gap" and (error or code):
            failures += 1
        elif outcome == "known_gap":
            known_key_gaps.append(dict(command=command, sources=sources))
        return valid, complete, error

    def cli(label, command, json_flag=True):
        started = time.monotonic()
        result = subprocess.run([args.binary] + command + (["--json"] if json_flag else []),
                                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=180)
        try:
            value = json.loads(result.stdout)
        except (ValueError, UnicodeError):
            value = {}
        valid, complete, error = check(value, result.returncode, label)
        print(json.dumps(dict(command=label, count=len(value.get("data", [])) if valid else 0,
                              complete=complete, error_code=error, exit_code=result.returncode,
                              seconds=round(time.monotonic()-started, 3))))
        return value

    doctor = cli("doctor", ["doctor"])
    for row in doctor.get("data", []):
        if row.get("known_key_gap"):
            known_key_gaps.append(dict(command="doctor", sources=row.get("missing_sources", [])))
        elif row.get("ok") is not True:
            failures += 1
    disk = cli("disk", ["doctor", "--disk"])
    for row in disk.get("data", []):
        failures += int(bool(row.get("unexpected")) or row.get("logs_over_quota", False)
                        or row.get("data_over_quota", False))
    for command in ("sessions", "contacts", "unread", "favorites", "sns-feed", "sns-notifications",
                    "timeline", "new-messages", "biz-articles"):
        cli(command, [command, "-n", "5"])
    cli("members", ["members", args.group])
    cli("history", ["history", args.chat, "-n", "5"])
    cli("search", ["search", "的", "--in", args.chat, "-n", "5"])
    cli("sns-search", ["sns-search", "的", "-n", "5"])
    cli("attachments", ["attachments", args.chat, "-n", "5"])
    cli("export", ["export", args.chat, "-n", "5", "--format", "json"], json_flag=False)
    cli("stats", ["stats", args.chat])
    cli("key-list", ["key", "list"])
    cli("sync-status", ["sync", "status"])
    pulled = cli("sync-pull", ["sync", "pull", "--consumer", "m6-acceptance-cli", "--limit", "5"])
    cursor = pulled.get("next_cursor")
    if not cursor:
        failures += 1
    else:
        cli("sync-ack", ["sync", "ack", "--consumer", "m6-acceptance-cli", "--cursor", cursor])
    status = cli("asr-status", ["asr", "status"])
    installed = any(row.get("installed") for row in status.get("data", []))
    if installed:
        if not args.voice_message:
            raise RuntimeError("voice_required")
        cli("voice", ["voice", "transcribe", args.chat, args.voice_message])
    audit = snapshot(Path.home()/".wechatcli")
    failures += int(audit["unexpected_file_count"] > 0)

    process = subprocess.Popen([args.binary, "mcp"], stdin=subprocess.PIPE,
                               stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    selector = selectors.DefaultSelector()
    selector.register(process.stdout, selectors.EVENT_READ)
    sequence = 0
    buffer = b""

    def send(value):
        process.stdin.write((json.dumps(value) + "\n").encode())
        process.stdin.flush()

    def rpc(method, params):
        nonlocal sequence, buffer
        sequence += 1
        send(dict(jsonrpc="2.0", id=sequence, method=method, params=params))
        deadline = time.monotonic() + 180
        while time.monotonic() < deadline:
            while b"\n" not in buffer:
                if not selector.select(max(0, deadline-time.monotonic())):
                    raise RuntimeError("mcp_timeout")
                chunk = os.read(process.stdout.fileno(), 65536)
                if not chunk:
                    raise RuntimeError("mcp_process_exited")
                buffer += chunk
                if len(buffer) > 16*1024*1024:
                    raise RuntimeError("mcp_response_too_large")
            line, buffer = buffer.split(b"\n", 1)
            value = json.loads(line)
            if value.get("jsonrpc") != "2.0":
                raise RuntimeError("invalid_protocol")
            if value.get("id") == sequence:
                if "error" in value:
                    if method == "tools/call" and params.get("name") == "ocr_image":
                        return None
                    raise RuntimeError("protocol_error")
                return value["result"]
        raise RuntimeError("mcp_timeout")

    def call(name, arguments):
        started = time.monotonic()
        value = rpc("tools/call", dict(name=name, arguments=arguments))
        if value is None and name == "ocr_image":
            structured = dict(error=dict(code="protocol_error"))
            check(structured, 1, name)
            print(json.dumps(dict(tool=name, count=0, characters=0, complete=False,
                                  error_code="protocol_error")))
            return structured
        structured = value.get("structuredContent")
        if structured is None:
            structured = json.loads(value["content"][0]["text"])
        if json.loads(value["content"][0]["text"]) != structured:
            raise RuntimeError("envelope_mismatch")
        valid, complete, error = check(structured, int(bool(value.get("isError"))), name)
        if name == "ocr_image":
            rows = structured["data"] if valid else []
            print(json.dumps(dict(tool=name, count=len(rows),
                                  characters=sum(len(row["text"]) for row in rows),
                                  complete=complete, error_code=error)))
            return structured
        print(json.dumps(dict(seconds=round(time.monotonic()-started, 3), tool=name, count=len(structured.get("data", [])),
                              complete=(structured.get("meta", {}) or {}).get("complete"),
                              error_code=(structured.get("error", {}) or {}).get("code"))))
        return structured

    try:
        rpc("initialize", dict(protocolVersion="2025-03-26", capabilities={},
                               clientInfo=dict(name="m6-acceptance-mcp", version="1")))
        send(dict(jsonrpc="2.0", method="notifications/initialized"))
        listing = rpc("tools/list", {})
        print(json.dumps(dict(tool="tools/list", count=len(listing["tools"]))))
        calls = [
            ("wx_status", {}), ("list_sessions", {"limit": 5}),
            ("list_contacts", {"limit": 5}), ("get_chat_members", {"chat": args.group}),
            ("get_unread", {"limit": 5}),
            ("get_messages", {"chat": args.chat, "limit": 5}),
            ("search_messages", {"keyword": "test", "chat": args.chat, "limit": 5}),
            ("sync_status", {}),
            
        ]
        expected = {name for name, _ in calls} | {"new_messages", "sync_pull", "sync_ack", "transcribe_voice", "ocr_image"}
        if {tool["name"] for tool in listing["tools"]} != expected:
            raise RuntimeError("tool_list_mismatch")
        for name, parameters in calls:
            call(name, parameters)
        images = cli("image-attachments", ["attachments", args.chat, "--kind", "image", "-n", "5"])
        if images.get("data"):
            call("ocr_image", dict(chat=args.chat, message=images["data"][0]["attachment_id"]))
        elif images.get("data") == [] and not images.get("error"):
            print(json.dumps(dict(tool="ocr_image", status="skipped")))
        if installed:
            call("transcribe_voice", {"chat": args.chat,
                     "message": args.voice_message or "0"})
        if not installed:
            # Exercise tool error contract without downloading a model.
            value = rpc("tools/call", dict(name="transcribe_voice",
                        arguments=dict(chat=args.chat, message="0")))
            structured = value.get("structuredContent") or json.loads(value["content"][0]["text"])
            error = (structured.get("error", {}) or {}).get("code")
            failures += int(not value.get("isError") or not isinstance(error, str))
            print(json.dumps(dict(tool="transcribe_voice", count=0, complete=False, error_code=error)))
        pulled = call("sync_pull", dict(consumer="m6-acceptance-mcp", limit=5))
        if "error" not in pulled and pulled.get("next_cursor"):
            call("sync_ack", dict(consumer="m6-acceptance-mcp", cursor=pulled["next_cursor"]))
        else:
            failures += 1
    finally:
        selector.close()
        process.stdin.close()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()

    failures += int(process.returncode != 0)
    after_source = source_stats()
    changed = sum(before_source.get(p) != after_source.get(p)
                  for p in before_source.keys() | after_source.keys())
    failures += int(changed > 0)
    audit = snapshot(data_root)
    failures += int(audit["unexpected_file_count"] > 0 or audit["data_over_quota"]
                    or audit["logs_over_quota"] or audit["journal_over_quota"])
    print(json.dumps(dict(source_changed_file_count=changed,
                          unexpected_file_count=audit["unexpected_file_count"])))
    print(json.dumps(dict(known_key_gaps=known_key_gaps)))
    print(json.dumps(dict(failure_count=failures, exit_code=int(failures > 0))))
    return int(failures > 0)


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (RuntimeError, OSError, ValueError, KeyError, TypeError, IndexError,
            sqlite3.Error, subprocess.TimeoutExpired):
        # Do not print exceptions: malformed server responses may contain private data.
        print(json.dumps(dict(error_code="acceptance_failed")))
        raise SystemExit(1)
