#!/bin/sh
# 微信升级后检查与恢复脚本（v0.8.0 零修改官方微信版）
# 绝不对 /Applications/WeChat.app 执行原地重签名，也绝不重置官方微信 TCC 权限。
# 仅依赖 python3 和 macOS 自带命令；禁止回显外部命令的原始输出或隐私数据。
if ! command -v python3 >/dev/null 2>&1; then
    echo "缺少 python3；请安装 Python 3 后重试，或按部署清单手动检查。" >&2
    exit 1
fi
exec python3 - "$@" <<'PY'
import json
import os
import re
import subprocess
import sys

APP = '/Applications/WeChat.app'
WX = os.environ.get('WX', os.path.expanduser('~/.local/bin/wx'))
mode = sys.argv[1:] or ['--check']
if mode not in (['--check'], ['--fix'], ['--dry-run']):
    print('用法：sh wechat-after-upgrade.sh [--check|--fix|--dry-run]')
    sys.exit(2)

def run(args, allowed=(0,)):
    try:
        p = subprocess.run(args, capture_output=True, text=True)
    except OSError:
        raise RuntimeError('命令不可用；请检查相关工具是否已安装，并在系统自带“终端”中重试。')
    if p.returncode not in allowed:
        raise RuntimeError('命令失败；请参照 docs/deploy-new-mac.md 手动排查后重试。')
    return p

def running():
    return run(['pgrep', '-x', 'WeChat'], (0, 1)).returncode == 0

def system_started():
    pids = run(['pgrep', '-x', 'WeChat'], (0, 1))
    if pids.returncode == 1:
        return False
    for pid in pids.stdout.split():
        if not pid.isdecimal():
            raise RuntimeError('进程检查返回格式无效；请手动检查微信启动方式。')
        parent = run(['ps', '-p', pid, '-o', 'ppid=']).stdout.strip()
        if parent == '1':
            return True
    return False

def signature():
    value = run(['codesign', '-dv', APP]).stderr
    flags = re.search(r'flags=0x[0-9a-fA-F]+\(([^)]*)\)', value)
    if not flags:
        raise RuntimeError('无法识别微信签名；请手动检查签名后重试。')
    return flags.group(1).split(',')

def doctor():
    p = run([WX, 'doctor', '--json'], (0, 1))
    try:
        rows = json.loads(p.stdout)['data']
        if not isinstance(rows, list) or any(not isinstance(r.get('ok'), bool) or not isinstance(r.get('name'), str) for r in rows):
            raise ValueError()
    except (ValueError, KeyError, TypeError, AttributeError):
        raise RuntimeError('诊断返回格式无效；请检查 wx 安装后重试。')
    known = {
        '配置文件', '微信数据目录', '微信进程', 'Keychain', '关键分片密钥', 'daemon socket',
        '磁盘配额', '磁盘白名单', '语音模型', '完全磁盘访问权限', 'WeChat 进程', 'SIP',
        'WeChat 签名', 'lldb', 'config.json', '钥匙串访问', '微信版本变化', '数据库密钥',
        '旁路库密钥', 'SQLCipher 在线打开', 'message_fts 密钥', '密钥覆盖/消息',
        '密钥覆盖/会话', '密钥覆盖/联系人', '密钥覆盖/语音(media)',
    }
    failed = [r['name'] for r in rows if not r['ok']]
    print('诊断失败项：' + ('、'.join(n if n in known else '其他检查项' for n in failed) or '无'))
    if '关键分片密钥' in failed or '数据库密钥' in failed:
        print('取钥指引（零修改官方微信）：切勿原地重签名 /Applications/WeChat.app（会破坏截图与官方权限）。')
        print('请先退出官方微信，在系统自带“终端”运行：sh scripts/macos-temp-extract.sh --run')
        print('脚本仅复制临时副本取钥并在退出时自动删除，官方微信保持原样。')
    if os.environ.get('SSH_CONNECTION') or os.environ.get('SSH_TTY'):
        print('SSH 会话中钥匙串相关检查必然失败，属于正常现象；钥匙串访问失败不计入退出状态，请在本机终端验收。')
        failed = [name for name in failed if name not in ('钥匙串访问', 'Keychain')]
    if p.returncode and not failed and not any(not r['ok'] for r in rows):
        raise RuntimeError('诊断退出异常；请检查 wx 安装后重试。')
    return not failed

def confirm(text):
    print(text + ' [y/N]', flush=True)
    with open('/dev/tty', encoding='utf-8') as tty:
        return tty.readline().strip().lower() == 'y'

def main():
    if mode == ['--dry-run']:
        print('以下仅列出零修改检查与恢复命令，不执行（绝不修改 /Applications/WeChat.app 或重置 TCC）：')
        print('1. codesign -dv /Applications/WeChat.app  # 仅核验官方签名保持完整')
        print('2. "$WX" daemon stop                      # 刷新后台 daemon 连接缓存')
        print('3. "$WX" doctor --json                    # 验证既有钥匙串密钥是否仍可读取所有关键分片')
        print('4. 若出现缺失密钥，再手动运行隔离副本取钥：sh scripts/macos-temp-extract.sh --run')
        return
    if mode == ['--check']:
        active = running()
        normal = active and system_started()
        version = run(['/usr/libexec/PlistBuddy', '-c', 'Print :CFBundleShortVersionString', APP + '/Contents/Info.plist']).stdout.strip()
        print('微信版本：' + (version if re.fullmatch(r'[0-9.]+', version) else '无法识别'))
        flags = signature()
        if 'runtime' in flags:
            print('签名：runtime（官方完整签名，截图与系统权限正常；切勿原地重签名）')
        elif 'adhoc' in flags:
            print('签名：adhoc（检测到历史原地重签名；建议重新安装官方微信以恢复截图等内置功能，日常取钥请改用 scripts/macos-temp-extract.sh）')
        else:
            print('签名：其他；请手动检查')
        print('微信进程：' + ('正在运行，由系统 launchd 启动。' if normal else '正在运行，从终端直接运行。' if active else '未运行。'))
        if not doctor():
            sys.exit(1)
        return
    # --fix：不改动微信安装文件，也不重置 TCC；仅重启 daemon 并执行诊断，按需指引临时副本取钥
    if confirm('是否停止旧 wx-daemon 以刷新加密库连接？'):
        run([WX, 'daemon', 'stop'], (0, 1))
    if confirm('是否运行 wx 诊断？仅输出失败项名称（不修改微信文件）。'):
        if not doctor():
            sys.exit(1)

try:
    main()
except (RuntimeError, OSError):
    message = sys.exc_info()[1]
    print(str(message) if isinstance(message, RuntimeError) else '操作失败；请检查权限并按部署清单手动处理。')
    sys.exit(1)
PY
