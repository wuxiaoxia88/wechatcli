"""所有子进程均重定向到临时 PATH stub，禁止真实系统操作。"""
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SOURCE = Path(__file__).with_name('wechat-after-upgrade.sh').read_text().split("<<'PY'\n", 1)[1].rsplit('\nPY', 1)[0]
TEMP_SCRIPT = Path(__file__).with_name('macos-temp-extract.sh')
REAL_RUN = subprocess.run


class RecoveryTests(unittest.TestCase):
    def execute(self, mode='--check', **settings):
        with tempfile.TemporaryDirectory() as tmp:
            stub = Path(tmp) / 'stub'
            stub.write_text('''#!/usr/bin/env python3
import os,sys,json
name=os.path.basename(sys.argv[0])
with open(os.environ['CALLS'],'a') as f: f.write(name+'\\n')
if name=='PlistBuddy': print('4.2.0')
elif name=='codesign':
 print('flags=0x10000('+os.environ.get('SIGN','runtime')+')',file=sys.stderr)
 sys.exit(int(os.environ.get('SIGN_FAIL','0')))
elif name=='pgrep':
 print('123')
 sys.exit(int(os.environ.get('PROCESS','1')))
elif name=='ps': print(os.environ.get('PARENT','1'))
elif name=='wx':
 if 'daemon' in sys.argv:
  sys.exit(0)
 if os.environ.get('KEYCHAIN_FAIL'):
  print(json.dumps({'data':[{'name':'钥匙串访问','ok':False}]}))
  sys.exit(1)
 print(json.dumps({'data':[{'name':'关键分片密钥','ok':not bool(os.environ.get('GAP')),'detail':'SECRET'},{'name':'SECRET','ok':False}] if os.environ.get('GAP') else []}))
 sys.exit(int(os.environ.get('WX_FAIL','0')))
else: sys.exit(99)
''')
            stub.chmod(0o755)
            for name in ('PlistBuddy', 'codesign', 'pgrep', 'ps', 'wx', 'sudo', 'tccutil', 'open', 'osascript', 'xattr'):
                (Path(tmp) / name).symlink_to(stub)
            calls = Path(tmp) / 'calls'
            env = dict(
                {k: v for k, v in os.environ.items() if k not in ('SSH_CONNECTION', 'SSH_TTY')},
                PATH=tmp + os.pathsep + os.environ['PATH'],
                WX=str(Path(tmp) / 'wx'),
                CALLS=str(calls),
                **settings,
            )

            def safe_run(args, **kwargs):
                args = [Path(args[0]).name, *args[1:]]
                return REAL_RUN(args, **kwargs)

            output = io.StringIO()
            code = 0
            with patch.dict(os.environ, env, clear=True), patch.object(sys, 'argv', ['script', mode]), patch('subprocess.run', safe_run), contextlib.redirect_stdout(output):
                try:
                    exec(compile(SOURCE, 'recovery', 'exec'), {})
                except SystemExit as e:
                    code = e.code
            return output.getvalue(), code, calls.read_text().splitlines() if calls.exists() else []

    def test_check_never_mutates_wechat_or_tcc(self):
        for sign in ('runtime', 'adhoc'):
            for process in ('0', '1'):
                with self.subTest(sign=sign, process=process):
                    out, code, calls = self.execute(SIGN=sign, PROCESS=process)
                    self.assertEqual(code, 0)
                    self.assertIn('签名：' + sign, out)
                    self.assertFalse(set(calls) & {'sudo', 'tccutil', 'open', 'osascript', 'xattr'})

    def test_runtime_signature_warns_against_in_place_resign(self):
        out, code, _ = self.execute(SIGN='runtime')
        self.assertEqual(code, 0)
        self.assertIn('切勿原地重签名', out)

    def test_doctor_failure_privacy_and_temp_extract_guidance(self):
        out, code, _ = self.execute(GAP='1', WX_FAIL='1')
        self.assertEqual(code, 1)
        self.assertIn('关键分片密钥', out)
        self.assertIn('macos-temp-extract.sh', out)
        self.assertNotIn('SECRET', out)

    def test_command_failure_stops(self):
        out, code, calls = self.execute(SIGN_FAIL='1')
        self.assertEqual(code, 1)
        self.assertNotIn('wx', calls)
        self.assertIn('手动排查', out)

    def test_fix_only_restarts_daemon_and_runs_doctor(self):
        for accept in (True, False):
            namespace = {}
            with patch.object(sys, 'argv', ['script', '--dry-run']), contextlib.redirect_stdout(io.StringIO()):
                exec(compile(SOURCE, 'recovery', 'exec'), namespace)
            calls = []
            namespace.update(
                mode=['--fix'],
                confirm=lambda _: accept,
                run=lambda args, allowed=(0,): calls.append(args),
                doctor=lambda: calls.append(['doctor']) or True,
            )
            with contextlib.redirect_stdout(io.StringIO()):
                namespace['main']()
            if accept:
                self.assertEqual(len(calls), 2)
                self.assertIn('daemon', calls[0])
                self.assertEqual(calls[1], ['doctor'])
            else:
                self.assertEqual(calls, [])

    def test_ssh_keychain_failure(self):
        for key in ('SSH_CONNECTION', 'SSH_TTY'):
            out, code, _ = self.execute(KEYCHAIN_FAIL='1', **{key: 'synthetic'})
            self.assertEqual(code, 0)
            self.assertIn('属于正常现象', out)
        self.assertEqual(self.execute(KEYCHAIN_FAIL='1')[1], 1)
        self.assertEqual(self.execute(GAP='1', WX_FAIL='1', SSH_TTY='synthetic')[1], 1)

    def test_dry_run_never_mentions_in_place_resign(self):
        out, code, calls = self.execute('--dry-run')
        self.assertEqual((code, calls), (0, []))
        self.assertIn('macos-temp-extract.sh', out)
        self.assertIn('doctor --json', out)
        self.assertNotIn('sudo codesign --force --deep --sign - /Applications/WeChat.app', out)
        self.assertNotIn('tccutil reset', out)

    def test_temp_extract_script_dry_run_and_safety(self):
        res = REAL_RUN(['sh', str(TEMP_SCRIPT), '--dry-run'], capture_output=True, text=True)
        self.assertEqual(res.returncode, 0)
        self.assertIn('绝不触碰 /Applications/WeChat.app', res.stdout)
        self.assertIn('ditto /Applications/WeChat.app <TMP_DIR>/WeChat.app', res.stdout)
        self.assertIn('/private/tmp', res.stdout)
        self.assertIn('open -n <TMP_DIR>/WeChat.app', res.stdout)
        self.assertIn('临时副本停在登录界面时启动；hook 就绪后再登录', res.stdout)
        self.assertIn('codesign --force --deep --sign - --entitlements <TMP_DIR>/ent.plist <TMP_DIR>/WeChat.app', res.stdout)
        self.assertNotIn('codesign --force --deep --sign - /Applications/WeChat.app', res.stdout)
        self.assertNotIn('tccutil reset', TEMP_SCRIPT.read_text())


if __name__ == '__main__':
    unittest.main()
