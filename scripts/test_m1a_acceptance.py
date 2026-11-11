"""Synthetic acceptance contract checks; no WeChat data or daemon required."""
import contextlib
import importlib.util
import io
import json
import tempfile
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
spec = importlib.util.spec_from_file_location('acceptance', Path(__file__).with_name('m1a_acceptance.py'))
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)

def scenario(malformed=False):
    with tempfile.TemporaryDirectory() as root:
        home = Path(root)
        (home / '.wechatcli').mkdir()
        (home / 'source').mkdir()
        (home / '.wechatcli/config.json').write_text(json.dumps({'db_dir': str(home / 'source')}))
        calls = []
        meta = {'complete': True, 'warnings': [], 'sources': {}}
        def run(args, **kwargs):
            calls.append(args)
            cmd = args[1]
            data = []
            response_meta = dict(meta)
            code = 0
            if cmd == 'sessions':
                data = [
                    {'chat': {'username': 'brandsessionholder', 'kind': 'folded'}, 'is_placeholder': True},
                    {'chat': {'username': 'synthetic_peer', 'kind': 'private'}, 'is_placeholder': False},
                    {'chat': {'username': 'gh_synthetic', 'kind': 'official'}, 'is_placeholder': False},
                    {'chat': {'username': 'synthetic@chatroom', 'kind': 'group'}, 'is_placeholder': False},
                ]
            if cmd == 'history':
                assert args[2] != 'brandsessionholder'
                response_meta = {'complete': False, 'warnings': [{'code': 'missing_key', 'source': 'message/biz_message_0.db'}], 'sources': {}}
            value = {'data': data, 'meta': response_meta, 'next_cursor': None}
            if cmd == 'favorites':
                value = {'error': {'code': 'missing_key', 'message': 'synthetic', 'details': {'source': 'favorite/favorite.db'}}}
                code = 1
            payload = b'bad output' if malformed and cmd == 'contacts' else json.dumps(value).encode()
            return SimpleNamespace(returncode=code, stdout=payload)
        output = io.StringIO()
        with patch.object(module.Path, 'home', return_value=home), patch.object(module.subprocess, 'run', side_effect=run), contextlib.redirect_stdout(output):
            code = module.main()
        result = json.loads(output.getvalue())
        assert result['contract_failure_count'] == int(malformed), result
        assert result['known_key_gaps']
        assert code == int(malformed), result
        assert any(c[1:3] == ['history', 'gh_synthetic'] for c in calls)
scenario()
scenario(True)
print('acceptance synthetic checks: 2 passed')
