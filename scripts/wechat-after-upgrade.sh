#!/bin/sh
# 独立脚本；仅依赖 python3 和 macOS 自带命令。禁止回显外部命令的原始输出。
if ! command -v python3 >/dev/null 2>&1; then
    echo "缺少 python3；请安装 Python 3 后重试，或按部署清单手动恢复。" >&2
    exit 1
fi
exec python3 - "$@" <<'PY'
import json
import os
import re
import stat
import subprocess
import sys
import time

APP = '/Applications/WeChat.app'
TCC = '/Library/Application Support/com.apple.TCC/TCC.db'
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
        raise RuntimeError('命令失败；请参照 docs/deploy-new-mac.md 第 2、3 节手动处理后重试。')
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

def cdhashes(text):
    return set(v.lower() for v in re.findall(r'cdhash\s+H"([0-9a-fA-F]+)"', text))

def tcc_status(reference=False):
    suffix = '（仅供参考）' if reference else ''
    query = "SELECT auth_value,hex(csreq) FROM access WHERE service='kTCCServiceSystemPolicyAllFiles' AND client='com.tencent.xinWeChat';"
    try:
        rows = run(['sqlite3', '-readonly', TCC, query]).stdout.splitlines()
    except RuntimeError:
        print('完全磁盘访问权限：无法检查' + suffix + '；可在本机终端手动核验。')
        return False
    if not rows:
        print('完全磁盘访问权限：没有登记' + suffix)
        return False
    # designated requirement 是实际接受的 cdhash 集合；不使用候选 CDHash 字段。
    current = None
    valid = False
    for row in rows:
        try:
            auth, blob = row.split('|')
            requirement = bytes.fromhex(blob)
            p = subprocess.run(['csreq', '-r-', '-t'], input=requirement, capture_output=True)
            if p.returncode:
                raise ValueError()
            req = p.stdout.decode('utf-8')
            hashes = cdhashes(req)
            if hashes:
                if current is None:
                    result = run(['codesign', '-d', '-r-', APP])
                    current = cdhashes(result.stdout + result.stderr)
                if not current:
                    kind = 'cdhash 无法核验当前版本'
                elif hashes & current:
                    kind = 'cdhash 匹配当前版本'
                    valid = valid or auth == '2'
                else:
                    kind = 'cdhash 与当前版本不匹配（需删掉条目重新添加）'
            else:
                kind = '官方证书要求（对重签名版本不生效）' if 'certificate' in req or 'anchor apple' in req else '未知签名要求'
            print('完全磁盘访问权限：已登记，授权值=' + (auth if auth in ('0', '1', '2', '3') else '未知') + '，' + kind + suffix)
        except (ValueError, OSError, UnicodeError, RuntimeError):
            print('完全磁盘访问权限：已登记，但签名要求无法检查' + suffix + '；请在本机手动核验。')
    return valid

def signature():
    value = run(['codesign', '-dv', APP]).stderr
    flags = re.search(r'flags=0x[0-9a-fA-F]+\(([^)]*)\)', value)
    if not flags:
        raise RuntimeError('无法识别微信签名；请手动检查签名后重试。')
    return flags.group(1).split(',')

def quarantined():
    # find 使用 NUL 分隔，支持只读文件、空格、换行及符号链接。
    p = run(['find', APP, '-xattrname', 'com.apple.quarantine', '-print0'])
    return [v for v in p.stdout.split('\0') if v]

def doctor():
    p = run([WX, 'doctor', '--json'], (0, 1))
    try:
        rows = json.loads(p.stdout)['data']
        if not isinstance(rows, list) or any(not isinstance(r.get('ok'), bool) or not isinstance(r.get('name'), str) for r in rows):
            raise ValueError()
    except (ValueError, KeyError, TypeError, AttributeError):
        raise RuntimeError('诊断返回格式无效；请检查 wx 安装后重试。')
    # 仅输出内置检查名称，拒绝输出未知字段或外部返回的任意文本。
    known = {'配置文件', '微信数据目录', '微信进程', 'Keychain', '关键分片密钥', 'daemon socket', '磁盘配额', '磁盘白名单', '语音模型', '完全磁盘访问权限', 'WeChat 进程', 'SIP', 'WeChat 签名', 'lldb', 'config.json', '钥匙串访问', '微信版本变化', '数据库密钥', '旁路库密钥', 'SQLCipher 在线打开', 'message_fts 密钥', '密钥覆盖/消息', '密钥覆盖/会话', '密钥覆盖/联系人', '密钥覆盖/语音(media)'}
    failed = [r['name'] for r in rows if not r['ok']]
    print('诊断失败项：' + ('、'.join(n if n in known else '其他检查项' for n in failed) or '无'))
    if '关键分片密钥' in failed:
        print('取钥指引：见 docs/deploy-new-mac.md 第 3 节。先停在登录界面，在终端手动运行：')
        print('sudo "$WX" key extract --hook-seconds 180（WX 指向 wx；默认 ~/.local/bin/wx）')
        print('看到“LLDB 正在附加，等待 180s（到期自动 detach）…”后登录（仅表示子进程已启动，若随后报错需处理后重试）；再以普通用户运行 wx key list --json 迁入钥匙串。冷分片用 600 秒等待并翻旧记录、播放语音；不自动取钥。')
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

def wait_enter():
    print('完成后按回车继续。', flush=True)
    with open('/dev/tty', encoding='utf-8') as tty:
        if not tty.readline():
            raise RuntimeError('终端输入已关闭；请在系统自带“终端”重试。')

def clear_quarantine():
    for path in quarantined():
        info = os.lstat(path)
        link = stat.S_ISLNK(info.st_mode)
        original = stat.S_IMODE(info.st_mode)
        changed = not link and not original & stat.S_IWUSR
        try:
            if changed:
                os.chmod(path, original | stat.S_IWUSR)
            run(['xattr'] + (['-s'] if link else []) + ['-d', 'com.apple.quarantine', path])
        finally:
            if changed:
                os.chmod(path, original)
    if quarantined():
        raise RuntimeError('隔离标记未清除干净；请参照部署清单第 2.3 节手动处理。')

def main():
    if mode == ['--dry-run']:
        print('以下仅列出恢复命令，不执行；每一步实际执行前均需确认：')
        print('pgrep -x WeChat\nosascript -e \'quit app "WeChat"\'\npgrep -x WeChat（等待退出，最多 30 秒）')
        print('codesign -dv /Applications/WeChat.app\nsudo codesign --force --deep --sign - /Applications/WeChat.app（已是 adhoc 则跳过）\n验证登记签名：codesign -d -r- /Applications/WeChat.app')
        print('find /Applications/WeChat.app -xattrname com.apple.quarantine -print0')
        print('chmod u+w <只读文件>\nxattr -d com.apple.quarantine <文件>\nxattr -s -d com.apple.quarantine <符号链接>\nchmod <原权限> <只读文件>（即使失败也恢复）')
        print('隔离标记为 0 时跳过清除；授权值为 2 且 cdhash 匹配时默认跳过重置，可选择执行。')
        print('tccutil reset SystemPolicyAllFiles com.tencent.xinWeChat\nopen "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles"')
        print('手动删除 WeChat 条目，再点 + 重新添加并打开开关；按回车继续。')
        print('open -a WeChat\n等待 8 秒\npgrep -x WeChat\n"$WX" doctor --json（默认 ~/.local/bin/wx）')
        return
    if mode == ['--check']:
        active = running()
        normal = active and system_started()
        version = run(['/usr/libexec/PlistBuddy', '-c', 'Print :CFBundleShortVersionString', APP + '/Contents/Info.plist']).stdout.strip()
        print('微信版本：' + (version if re.fullmatch(r'[0-9.]+', version) else '无法识别'))
        flags = signature()
        print('签名：' + ('adhoc' if 'adhoc' in flags else 'runtime' if 'runtime' in flags else '其他；请手动检查'))
        print('下一步：' + ('签名无需处理。' if 'adhoc' in flags else '使用 --fix 确认重签名。'))
        print('微信进程：' + ('正在运行，由系统 launchd 启动。' if normal else '正在运行，从终端直接运行；这种方式不能证明双击可用。' if active else '未运行；请先双击启动一次，再重跑 --check。'))
        if normal:
            print('微信当前由系统正常启动，隔离标记和权限无需处理。')
        print('隔离标记文件数：' + str(len(quarantined())) + '（仅供参考）')
        tcc_status(reference=normal)
        if not normal:
            print('下一步：先确认双击启动是否失败；只有启动失败时才建议使用 --fix 修复隔离标记和权限。')
        if not doctor():
            sys.exit(1)
        return
    if running():
        if confirm('请先手动退出微信；是否请求微信正常退出？'):
            run(['osascript', '-e', 'quit app "WeChat"'])
        for _ in range(30):
            if not running():
                break
            time.sleep(1)
        if running():
            raise RuntimeError('微信仍在运行；请手动退出后重试。')
    if 'adhoc' in signature():
        print('已经是 adhoc 签名，跳过重签名。')
    elif confirm('重签名将替换官方签名，可能影响自动更新；恢复需重装官方微信。是否继续？'):
        run(['sudo', 'codesign', '--force', '--deep', '--sign', '-', APP])
        if 'adhoc' not in signature():
            raise RuntimeError('重签名验证失败；请参照部署清单第 2.2 节手动处理。')
    if not quarantined():
        print('隔离标记数为 0，跳过清除。')
    elif confirm('是否清除隔离标记？将临时增加只读文件写权限并恢复原权限。'):
        clear_quarantine()
    valid = tcc_status()
    if valid:
        print('当前登记有效，跳过；仍可选择执行重置。')
    if confirm('当前登记有效，是否仍要重置微信完全磁盘访问权限？' if valid else '是否重置微信完全磁盘访问权限并打开系统设置？'):
        run(['tccutil', 'reset', 'SystemPolicyAllFiles', 'com.tencent.xinWeChat'])
        run(['open', 'x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles'])
        print('删掉 WeChat 条目后点 + 重新添加并打开开关。')
        wait_enter()
    if confirm('是否启动微信并等待 8 秒验证？'):
        run(['open', '-a', 'WeChat'])
        time.sleep(8)
        if not running():
            raise RuntimeError('微信未保持运行；请回到权限登记步骤。临时启动：/Applications/WeChat.app/Contents/MacOS/WeChat')
        print('微信启动验证成功。')
    if confirm('是否运行 wx 诊断？仅输出失败项名称。'):
        if not doctor():
            sys.exit(1)

try:
    main()
except (RuntimeError, OSError):
    # 不输出异常路径、外部 stderr 或账号信息。
    message = sys.exc_info()[1]
    print(str(message) if isinstance(message, RuntimeError) else '操作失败；请检查权限并按部署清单手动处理。')
    sys.exit(1)
PY
