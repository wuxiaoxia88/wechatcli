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
 if '-r-' in sys.argv: print('designated => cdhash H"abcd"',file=sys.stderr)
 print('flags=0x10000('+os.environ.get('SIGN','runtime')+')',file=sys.stderr)
 sys.exit(int(os.environ.get('SIGN_FAIL','0')))
elif name=='find':
 if os.environ.get('QUAR'): sys.stdout.write('/合成文件\\0')
elif name=='pgrep':
 print('123')
 sys.exit(int(os.environ.get('PROCESS','1')))
elif name=='ps': print(os.environ.get('PARENT','1'))
elif name=='sqlite3':
 if os.environ.get('TCC_FAIL'): sys.exit(1)
 if os.environ.get('TCC'): print('2|'+os.environ['TCC'].encode().hex())
elif name=='csreq': print(sys.stdin.buffer.read().decode())
elif name=='wx':
 if os.environ.get('KEYCHAIN_FAIL'):
  print(json.dumps({'data':[{'name':'钥匙串访问','ok':False}]}))
  sys.exit(1)
 print(json.dumps({'data':[{'name':'关键分片密钥','ok':not bool(os.environ.get('GAP')),'detail':'SECRET'},{'name':'SECRET','ok':False}] if os.environ.get('GAP') else []}))
 sys.exit(int(os.environ.get('WX_FAIL','0')))
else: sys.exit(99)
''')
            stub.chmod(0o755)
            for name in ('PlistBuddy', 'codesign', 'find', 'pgrep', 'ps', 'sqlite3', 'csreq', 'wx', 'sudo', 'tccutil', 'open', 'osascript', 'xattr'):
                (Path(tmp) / name).symlink_to(stub)
            calls = Path(tmp) / 'calls'
            env = dict({k: v for k, v in os.environ.items() if k not in ('SSH_CONNECTION', 'SSH_TTY')}, PATH=tmp + os.pathsep + os.environ['PATH'], WX=str(Path(tmp) / 'wx'), CALLS=str(calls), **settings)

            def safe_run(args, **kwargs):
                # 包括绝对路径 PlistBuddy：强制使用 PATH stub。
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

    def test_check_matrix(self):
        for sign in ('runtime', 'adhoc'):
            for quarantine in ('', '1'):
                for tcc in ('', 'cdhash H"abcd"', 'anchor apple generic and certificate leaf'):
                    for process in ('0', '1'):
                        with self.subTest(sign=sign, quarantine=quarantine, tcc=tcc, process=process):
                            out, code, calls = self.execute(SIGN=sign, QUAR=quarantine, TCC=tcc, PROCESS=process)
                            self.assertEqual(code, 0)
                            self.assertIn('签名：' + sign, out)
                            self.assertIn('隔离标记文件数：' + ('1' if quarantine else '0'), out)
                            self.assertIn('正在运行' if process == '0' else '未运行', out)
                            self.assertIn('cdhash' if 'cdhash' in tcc else '官方证书要求' if tcc else '没有登记', out)
                            self.assertFalse(set(calls) & {'sudo', 'tccutil', 'open', 'osascript', 'xattr'})

    def test_unreadable_tcc(self):
        self.assertIn('无法检查', self.execute(TCC_FAIL='1')[0])

    def test_doctor_failure_privacy(self):
        out, code, _ = self.execute(GAP='1', WX_FAIL='1')
        self.assertEqual(code, 1)
        self.assertIn('关键分片密钥', out)
        self.assertIn('第 3 节', out)
        self.assertNotIn('SECRET', out)

    def test_command_failure_stops(self):
        out, code, calls = self.execute(SIGN_FAIL='1')
        self.assertEqual(code, 1)
        self.assertNotIn('wx', calls)
        self.assertIn('手动处理', out)

    def test_permission_restored_on_xattr_failure(self):
        namespace = {}
        with patch.object(sys, 'argv', ['script', '--dry-run']), contextlib.redirect_stdout(io.StringIO()):
            exec(compile(SOURCE, 'recovery', 'exec'), namespace)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / '合成只读文件'
            path.touch()
            path.chmod(0o444)
            namespace['quarantined'] = lambda: [str(path)]
            def fail(args):
                raise RuntimeError('合成失败')
            namespace['run'] = fail
            with self.assertRaises(RuntimeError):
                namespace['clear_quarantine']()
            self.assertEqual(path.stat().st_mode & 0o777, 0o444)

    def test_fix_order_and_skip(self):
        for accept in (True, False):
            namespace = {}
            with patch.object(sys, 'argv', ['script', '--dry-run']), contextlib.redirect_stdout(io.StringIO()):
                exec(compile(SOURCE, 'recovery', 'exec'), namespace)
            calls = []
            namespace.update(mode=['--fix'], running=lambda: False,
                             signature=lambda: ['adhoc'], confirm=lambda _: accept,
                             quarantined=lambda: ['synthetic'], tcc_status=lambda: False,
                             clear_quarantine=lambda: calls.append('quarantine'),
                             wait_enter=lambda: calls.append('enter'),
                             run=lambda args: calls.append(args[0]),
                             doctor=lambda: calls.append('doctor') or True)
            with contextlib.redirect_stdout(io.StringIO()), patch('time.sleep'):
                if accept:
                    with self.assertRaises(RuntimeError):
                        namespace['main']()  # 启动未存活立即停止，不继续诊断。
                    self.assertEqual(calls, ['quarantine', 'tccutil', 'open', 'enter', 'open'])
                else:
                    namespace['main']()
                    self.assertEqual(calls, [])

    def test_system_launch_is_authoritative(self):
        out, code, _ = self.execute(SIGN='adhoc', PROCESS='0', QUAR='1')
        self.assertEqual(code, 0)
        self.assertIn('微信当前由系统正常启动，隔离标记和权限无需处理', out)
        self.assertNotIn('请手动添加', out)
        self.assertIn('仅供参考', out)

    def test_terminal_launch(self):
        out, _, _ = self.execute(PROCESS='0', PARENT='123')
        self.assertIn('不能证明双击可用', out)

    def test_cdhash_comparison(self):
        for req, expected in [('cdhash H"ABCD" or cdhash H"eeee"', '匹配当前版本'),
                              ('cdhash H"eeee"', '与当前版本不匹配')]:
            out, code, calls = self.execute(TCC=req)
            self.assertEqual(code, 0)
            self.assertIn(expected, out)
            self.assertNotIn('ABCD', out)
            self.assertIn('codesign', calls)

    def test_ssh_keychain_failure(self):
        for key in ('SSH_CONNECTION', 'SSH_TTY'):
            out, code, _ = self.execute(KEYCHAIN_FAIL='1', **{key: 'synthetic'})
            self.assertEqual(code, 0)
            self.assertIn('属于正常现象', out)
        self.assertEqual(self.execute(KEYCHAIN_FAIL='1')[1], 1)
        self.assertEqual(self.execute(GAP='1', WX_FAIL='1', SSH_TTY='synthetic')[1], 1)

    def test_fix_unnecessary_steps(self):
        namespace = {}
        with patch.object(sys, 'argv', ['script', '--dry-run']), contextlib.redirect_stdout(io.StringIO()):
            exec(compile(SOURCE, 'recovery', 'exec'), namespace)
        prompts, calls = [], []
        namespace.update(mode=['--fix'], running=lambda: False,
                         signature=lambda: ['adhoc'], quarantined=lambda: [],
                         tcc_status=lambda: True,
                         confirm=lambda prompt: prompts.append(prompt) or False,
                         run=lambda args: calls.append(args))
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            namespace['main']()
        self.assertEqual(calls, [])
        self.assertFalse(any('清除隔离' in prompt for prompt in prompts))
        self.assertTrue(any('是否仍要重置' in prompt for prompt in prompts))
        self.assertIn('当前登记有效，跳过', out.getvalue())
        self.assertIn('隔离标记数为 0', out.getvalue())

    def test_dry_run(self):
        out, code, calls = self.execute('--dry-run')
        self.assertEqual((code, calls), (0, []))
        for command in ('sudo codesign', 'osascript', 'xattr -s -d', 'chmod', 'tccutil reset', 'open -a WeChat', 'doctor --json', 'pgrep', 'find'):
            self.assertIn(command, out)


if __name__ == '__main__':
    import sys
    unittest.main()
