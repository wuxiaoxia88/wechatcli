#!/usr/bin/env python3
"""Local MCP acceptance; report counts/completeness/error codes only, never content."""
import argparse
import json
import subprocess
import selectors
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", help="absolute path to wx")
    parser.add_argument("--chat", required=True, help="chat name or username (kept in memory)")
    parser.add_argument("--group", required=True, help="group name or username")
    parser.add_argument("--voice-message", required=True, help="voice msg_key or server_id")
    args = parser.parse_args()
    if not args.binary.startswith("/"):
        parser.error("binary must be an absolute path")
    process = subprocess.Popen([args.binary, "mcp"], stdin=subprocess.PIPE,
                               stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    selector = selectors.DefaultSelector()
    selector.register(process.stdout, selectors.EVENT_READ)
    sequence = 0

    def send(value):
        process.stdin.write((json.dumps(value) + "\n").encode())
        process.stdin.flush()

    def rpc(method, params):
        nonlocal sequence
        sequence += 1
        send(dict(jsonrpc="2.0", id=sequence, method=method, params=params))
        deadline = time.monotonic() + 180
        while time.monotonic() < deadline:
            if not selector.select(max(0, deadline-time.monotonic())):
                break
            line = process.stdout.readline()
            if not line:
                raise RuntimeError("mcp_process_exited")
            value = json.loads(line)
            if value.get("jsonrpc") != "2.0":
                raise RuntimeError("invalid_protocol")
            if value.get("id") == sequence:
                if "error" in value:
                    raise RuntimeError("protocol_error")
                return value["result"]
        raise RuntimeError("mcp_timeout")

    def call(name, arguments):
        value = rpc("tools/call", dict(name=name, arguments=arguments))
        structured = value.get("structuredContent")
        if structured is None:
            structured = json.loads(value["content"][0]["text"])
        if json.loads(value["content"][0]["text"]) != structured:
            raise RuntimeError("envelope_mismatch")
        print(json.dumps(dict(tool=name, count=len(structured.get("data", [])),
                              complete=structured.get("meta", {}).get("complete"),
                              error_code=structured.get("error", {}).get("code"))))
        return structured

    try:
        rpc("initialize", dict(protocolVersion="2025-03-26", capabilities={},
                               clientInfo=dict(name="m5-acceptance", version="1")))
        send(dict(jsonrpc="2.0", method="notifications/initialized"))
        listing = rpc("tools/list", {})
        print(json.dumps(dict(tool="tools/list", count=len(listing["tools"]))))
        for name, parameters in [
            ("wx_status", {}), ("list_sessions", {"limit": 5}),
            ("list_contacts", {"limit": 5}), ("get_chat_members", {"chat": args.group}),
            ("get_unread", {"limit": 5}),
            ("get_messages", {"chat": args.chat, "limit": 5}),
            ("search_messages", {"keyword": "test", "chat": args.chat, "limit": 5}),
            ("sync_status", {}),
            ("transcribe_voice", {"chat": args.chat, "message": args.voice_message}),
        ]:
            call(name, parameters)
        pulled = call("sync_pull", dict(consumer="m5-acceptance", limit=5))
        if "error" not in pulled and pulled.get("next_cursor"):
            call("sync_ack", dict(consumer="m5-acceptance", cursor=pulled["next_cursor"]))
    finally:
        selector.close()
        process.stdin.close()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, ValueError, KeyError):
        # Do not print exceptions: malformed server responses may contain private data.
        print(json.dumps(dict(error_code="acceptance_failed")))
        raise SystemExit(1)
