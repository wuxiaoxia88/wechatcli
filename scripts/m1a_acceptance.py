#!/usr/bin/env python3
"""Opt-in real-data acceptance. Payloads and source paths stay in memory.
Run after release build: python3 scripts/m1a_acceptance.py
Only counts, exit codes, durations and allowed data-directory file lists are emitted.
"""
import json
import os
from pathlib import Path
import subprocess
import time


def snapshot(root):
    return {str(p.relative_to(root)): p.stat().st_size for p in root.rglob('*') if not p.is_dir()}


def count(value, field=None):
    if isinstance(value, list):
        return len(value)
    if isinstance(value, dict):
        if field and isinstance(value.get(field), list):
            return len(value[field])
        for key in ('data', 'sessions', 'contacts', 'messages', 'results', 'checks'):
            if isinstance(value.get(key), list):
                return len(value[key])
    return 0


def main():
    home = Path.home()
    data = home / '.wechatcli'
    old = home / '.wx-cli'
    cfg_path = data / 'config.json'
    if not cfg_path.exists():
        cfg_path = old / 'config.json'
    cfg = json.loads(cfg_path.read_bytes())
    source = Path(cfg['db_dir'])
    before_source = snapshot(source)
    before_data = snapshot(data)
    # Avoid persisting an identifier even in the generated command label.
    binary = str(Path('target/release/wx').resolve())
    rows = []
    contract_failures = 0

    def run(label, args, field=None):
        nonlocal contract_failures
        start = time.monotonic()
        try:
            proc = subprocess.run([binary] + args, stdout=subprocess.PIPE,
                                  stderr=subprocess.DEVNULL, timeout=180)
            code = proc.returncode
            try:
                value = json.loads(proc.stdout)
            except (ValueError, UnicodeError):
                value = None
        except subprocess.TimeoutExpired:
            code, value = 124, None
        if '--json' in args:
            valid = isinstance(value, dict) and isinstance(value.get('data'), list) and isinstance(value.get('meta'), dict)
            valid = valid and isinstance(value['meta'].get('complete'), bool) and isinstance(value['meta'].get('warnings'), list) and isinstance(value['meta'].get('sources'), dict) and 'next_cursor' in value
            if valid:
                for item in value['data']:
                    message = item.get('message', item) if isinstance(item, dict) else None
                    if args[0] in ('history', 'search', 'timeline', 'new-messages'):
                        valid = valid and isinstance(message, dict) and isinstance(message.get('key'), str) and isinstance(message.get('server_id'), int) and isinstance(message.get('create_time'), int)
            contract_failures += int(not valid)
        rows.append({'command': label, 'exit_code': code, 'count': count(value, field),
                     'seconds': round(time.monotonic() - start, 3)})
        return value

    run('doctor --json', ['doctor', '--json'])
    run('doctor --disk --json', ['doctor', '--disk', '--json'])
    sessions = run('sessions --json -n 5', ['sessions', '--json', '-n', '5'])
    run('contacts --json -n 5', ['contacts', '--json', '-n', '5'])
    run('favorites --json -n 5', ['favorites', '--json', '-n', '5'])
    run('sns-feed --json -n 5', ['sns-feed', '--json', '-n', '5'])
    group_sessions = run('sessions <group-scan> --json', ['sessions', '--json', '-n', '10000'])
    groups = (group_sessions or {}).get('data', []) if isinstance(group_sessions, dict) else []
    group = next((s.get('chat', {}).get('username') for s in groups
                  if s.get('chat', {}).get('kind') == 'group'), None)
    if group:
        run('members <recent-group> --json', ['members', group, '--json'])
    else:
        rows.append({'command': 'members <recent-group> --json', 'exit_code': 125,
                     'count': 0, 'seconds': 0})
    session_list = sessions if isinstance(sessions, list) else (sessions or {}).get('data', [])
    chat = session_list[0].get('chat', {}).get('username') if session_list else None
    if chat:
        page = run('history <recent> --json -n 5', ['history', chat, '--json', '-n', '5'])
        if page and page.get('next_cursor'):
            second = run('history <cursor> --json -n 5', ['history', chat, '--json', '-n', '5', '--cursor', page['next_cursor']])
            if second:
                first_keys = {m.get('key') for m in page.get('data', [])}
                second_keys = {m.get('key') for m in second.get('data', [])}
                contract_failures += int(bool(first_keys & second_keys))
    else:
        # SQLCipher helper selects the identifier in memory if daemon startup failed.
        helper = Path(os.environ.get('CARGO_TARGET_DIR', '/tmp/wechatcli-target')) / 'debug/examples/m1a_recent_history'
        if helper.exists():
            proc = subprocess.run([str(helper)], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=180)
            summary = json.loads(proc.stdout)
            rows.append({'command': 'history <recent> --json -n 5',
                         'exit_code': summary.get('exit_code', 1), 'count': summary.get('count', 0),
                         'seconds': round(summary.get('seconds', 0), 3)})
        else:
            rows.append({'command': 'history <recent> --json -n 5', 'exit_code': 125,
                         'count': 0, 'seconds': 0})
    run('search <common-character> --json -n 5', ['search', '的', '--json', '-n', '5'])
    run('new-messages --json', ['new-messages', '--json'])
    run('daemon stop', ['daemon', 'stop'])
    # Give daemon shutdown a bounded chance to remove IPC files.
    for _ in range(20):
        if not (data / 'daemon.sock').exists():
            break
        time.sleep(.1)
    after_data = snapshot(data)
    after_source = snapshot(source)
    # Synchronization point: crates/wx-core/src/disk.rs::ALLOWED.
    allowed = {'config.json', 'pending_keys.json', 'state.db', 'state.db-wal', 'state.db-shm',
               'logs', 'models', 'daemon.pid', 'daemon.lock', 'daemon.status', 'daemon.sock', 'last_check.json',
               'watch_state.json', 'shard-meta.json'}
    unexpected = [p for p in after_data if Path(p).parts[0] not in allowed]
    # Only counts for source-directory changes; never expose account paths or identifiers.
    result = {'commands': rows, 'before_file_count': len(before_data), 'after_file_count': len(after_data),
              'contract_failure_count': contract_failures,
              'unexpected_file_count': len(unexpected),
              'cache_directory_count': sum(p.exists() for p in (old / 'cache', data / 'cache')),
              'source_changed_file_count': sum(before_source.get(p) != after_source.get(p)
                                               for p in before_source.keys() | after_source.keys())}
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return int(bool(contract_failures) or bool(unexpected) or result['cache_directory_count'] > 0 or
               result['source_changed_file_count'] > 0 or any(r['exit_code'] for r in rows))


if __name__ == '__main__':
    try:
        raise SystemExit(main())
    except (OSError, ValueError, KeyError):
        # Fixed error message: Python tracebacks can expose private paths.
        print('{"exit_code": 1, "count": 0}')
        raise SystemExit(1)
