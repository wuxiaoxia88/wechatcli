#!/usr/bin/env python3
"""Statistics only; never traverse symlinks or print unexpected file names."""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import stat
import tempfile
import time

ALLOWED = frozenset(("config.json", "pending_keys.json", "keys.dpapi", "state.db", "state.db-wal",
                     "state.db-shm", "logs", "models", "daemon.pid", "daemon.lock", "quota.lock",
                     "daemon.status", "daemon.sock"))


def size(path):
    info = path.lstat()
    if stat.S_ISDIR(info.st_mode):
        return sum(size(child) for child in path.iterdir())
    return info.st_size


def snapshot(root):
    items = {name: 0 for name in sorted(ALLOWED)}
    unexpected = total = 0
    if root.is_symlink():
        raise ValueError("unsafe_root")
    for path in root.iterdir() if root.exists() else []:
        amount = size(path)
        total += amount
        if path.name in ALLOWED and not path.is_symlink():
            items[path.name] = amount
        else:
            unexpected += 1
    rows = largest = 0
    config = root / "config.json"
    if config.is_symlink():
        raise ValueError("unsafe_config")
    raw = json.loads(config.read_text(encoding="utf-8")) if config.exists() else {}
    if not isinstance(raw, dict) or not isinstance(raw.get("sync", {}), dict):
        raise ValueError("invalid_config")
    default = int(Path(__file__).with_name("journal_limit.txt").read_text())
    limit = raw.get("sync", {}).get("journal_limit", default)
    if type(limit) is not int or limit <= 0:
        raise ValueError("invalid_journal_limit")
    state = root / "state.db"
    if state.exists():
        if state.is_symlink():
            raise ValueError("unsafe_state")
        # mode=ro respects live WAL; immutable would silently miss WAL rows.
        with closing(sqlite3.connect(state.as_uri() + "?mode=ro", uri=True, timeout=5)) as conn:
            conn.execute("PRAGMA query_only=ON")
            conn.execute("PRAGMA temp_store=MEMORY")
            if conn.execute("SELECT 1 FROM sqlite_master WHERE name='journal_read'").fetchone():
                rows, largest = conn.execute(
                    "SELECT coalesce(sum(n),0),coalesce(max(n),0) FROM "
                    "(SELECT count(*) n FROM journal_read GROUP BY account_id)"
                ).fetchone()
            else:
                # Legacy databases without the dictionary view.
                columns = {col[1] for col in conn.execute("PRAGMA table_info(journal)")}
                group = " GROUP BY account_id" if "account_id" in columns else ""
                counts = [row[0] for row in conn.execute("SELECT count(*) FROM journal" + group)]
                rows, largest = sum(counts), max(counts, default=0)
    return dict(total_bytes=total, items=items, unexpected_file_count=unexpected,
                journal_rows=rows, logs_over_quota=items["logs"] > 20 * 1024**2,
                data_over_quota=total-items["models"] > 200 * 1024**2,
                journal_over_quota=largest > limit)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data-dir", type=Path, default=Path.home()/".wechatcli")
    parser.add_argument("--interval-minutes", type=float, default=60)
    parser.add_argument("--hours", type=float, default=24)
    parser.add_argument("--samples", type=int, help="override duration, including initial sample")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if args.interval_minutes <= 0 or args.hours < 0 or (args.samples is not None and args.samples < 1):
        parser.error("invalid sampling interval or count")
    root = args.data_dir.absolute()
    if root.is_symlink():
        raise ValueError("unsafe_root")
    output = args.output
    if output is None:
        fd, name = tempfile.mkstemp(prefix="wechatcli-disk-", suffix=".jsonl")
        os.close(fd)
        output = Path(name)
    resolved = output.resolve()
    if resolved == root.resolve() or root.resolve() in resolved.parents:
        raise ValueError("output_inside_data")
    count = args.samples if args.samples is not None else int(args.hours*60/args.interval_minutes)+1
    violations = 0
    with output.open("x" if args.output else "w") as stream:
        for index in range(count):
            value = snapshot(root)
            violations += int(value["unexpected_file_count"] > 0 or any(
                value[k] for k in ("logs_over_quota", "data_over_quota", "journal_over_quota")))
            stream.write(json.dumps(dict(sample=index, **value))+"\n")
            stream.flush()
            if index+1 < count:
                time.sleep(args.interval_minutes*60)
        summary = dict(sample_count=count, quota_failure_count=violations, exit_code=int(violations > 0))
        stream.write(json.dumps(summary)+"\n")
    print(json.dumps(summary))
    return summary["exit_code"]


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, ValueError, sqlite3.Error):
        print('{"error_code":"disk_watch_failed","exit_code":1}')
        raise SystemExit(1)
