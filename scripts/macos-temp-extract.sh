#!/bin/sh
# macOS 零修改官方微信取钥辅助脚本（v0.8.0）
# 绝不修改 /Applications/WeChat.app，绝不重置官方微信 TCC 权限（保护截图、自动更新与系统授权）。
# 仅在用户明确确认后，将微信只读复制到独立临时目录完成一次性取钥，退出时自动删除全部临时副本。
set -eu

APP="/Applications/WeChat.app"
WX="${WX:-$HOME/.local/bin/wx}"
MODE="check"
HOOK_SECONDS="180"

while [ $# -gt 0 ]; do
    case "$1" in
        --check) MODE="check" ;;
        --dry-run) MODE="dry-run" ;;
        --run) MODE="run" ;;
        --hook-seconds)
            shift
            HOOK_SECONDS="${1:-}"
            ;;
        -h|--help)
            echo "用法: sh scripts/macos-temp-extract.sh [--check|--dry-run|--run] [--hook-seconds N]"
            exit 0
            ;;
        *)
            echo "未知参数: $1" >&2
            echo "用法: sh scripts/macos-temp-extract.sh [--check|--dry-run|--run] [--hook-seconds N]" >&2
            exit 2
            ;;
    esac
    shift
done

case "$HOOK_SECONDS" in
    ''|*[!0-9]*)
        echo "--hook-seconds 必须为正整数" >&2
        exit 2
        ;;
esac

if [ "$MODE" = "check" ]; then
    echo "官方微信路径: $APP（全程只读，绝不原地重签名）"
    if [ ! -d "$APP" ]; then
        echo "错误: 未找到 $APP" >&2
        exit 1
    fi
    if [ ! -x "$WX" ]; then
        echo "提示: 未在 $WX 找到 wx，可通过 WX=/path/to/wx 指定"
    else
        echo "wx 二进制: $WX"
    fi
    if pgrep -x WeChat >/dev/null 2>&1; then
        echo "微信进程: 运行中（执行 --run 前需先退出官方微信）"
    else
        echo "微信进程: 未运行（可直接执行 --run）"
    fi
    echo "提示: 官方微信的截图和系统权限不会被修改。可执行 --dry-run 预览命令，或 --run 开始隔离副本一次性取钥。"
    exit 0
fi

if [ "$MODE" = "dry-run" ]; then
    echo "以下仅列出隔离临时副本取钥步骤，不执行任何操作（绝不触碰 /Applications/WeChat.app）："
    echo "1. 确认官方 WeChat 已退出（pgrep -x WeChat）"
    echo "2. mktemp -d /tmp/wechatcli-extract-XXXXXX，解析为 /private/tmp 下的真实路径，再 chmod 700 <TMP_DIR>"
    echo "3. ditto /Applications/WeChat.app <TMP_DIR>/WeChat.app"
    echo "4. xattr -dr com.apple.quarantine <TMP_DIR>/WeChat.app"
    echo "5. codesign -d --entitlements - --xml $APP > <TMP_DIR>/ent.plist && codesign --force --deep --sign - --entitlements <TMP_DIR>/ent.plist <TMP_DIR>/WeChat.app   # 仅签临时副本并保留官方 entitlements（沙盒等），绝不签官方包"
    echo "6. open -n <TMP_DIR>/WeChat.app   # 必须经 LaunchServices 启动，直接执行二进制会崩溃"
    echo "7. sudo \"$WX\" key extract --hook-seconds $HOOK_SECONDS --emit-keys-stdout | \"$WX\" key import --stdin     # 临时副本停在登录界面时启动；hook 就绪后再登录并浏览图片"
    echo "8. trap 自动退出临时副本进程并 rm -rf <TMP_DIR>"
    echo "9. \"$WX\" keychain authorize && \"$WX\" daemon stop && \"$WX\" doctor --json   # 停掉缓存旧密钥的 daemon"
    echo "10. 正常重新打开官方 /Applications/WeChat.app（截图等功能完全不受影响）"
    exit 0
fi

if [ ! -d "$APP" ]; then
    echo "错误: 未找到 $APP" >&2
    exit 1
fi
if [ ! -x "$WX" ]; then
    echo "错误: 未找到可执行 wx: $WX" >&2
    exit 1
fi
if pgrep -x WeChat >/dev/null 2>&1; then
    echo "错误: 检测到官方微信正在运行，请先完全退出微信（⌘Q）后再运行 --run。" >&2
    exit 1
fi

printf "即将只读复制 %s 到临时目录完成一次性取钥，不会修改官方微信或 TCC 权限。继续？ [y/N] " "$APP"
read -r ans
case "$ans" in
    y|Y) ;;
    *)
        echo "已取消。"
        exit 0
        ;;
esac

TMP_DIR=$(mktemp -d /tmp/wechatcli-extract-XXXXXX)
# /tmp 是 /private/tmp 的符号链接；进程命令行里是真实路径，清理时按真实路径匹配。
TMP_DIR=$(cd "$TMP_DIR" && pwd -P)
chmod 700 "$TMP_DIR"
TEMP_PID=""

cleanup() {
    if [ -n "$TEMP_PID" ]; then
        kill "$TEMP_PID" >/dev/null 2>&1 || true
        sleep 1
        kill -9 "$TEMP_PID" >/dev/null 2>&1 || true
    fi
    # 微信会派生多个 helper 进程，按临时目录路径全部终止后再删除目录。
    pkill -f "$TMP_DIR/" >/dev/null 2>&1 || true
    sleep 1
    pkill -9 -f "$TMP_DIR/" >/dev/null 2>&1 || true
    rm -rf "$TMP_DIR"
    echo "[temp-extract] 已清理临时目录，官方 /Applications/WeChat.app 未作任何修改。"
}
trap cleanup EXIT INT TERM

echo "[temp-extract] 正在只读复制官方微信到临时目录..."
ditto "$APP" "$TMP_DIR/WeChat.app"
xattr -dr com.apple.quarantine "$TMP_DIR/WeChat.app" >/dev/null 2>&1 || true

echo "[temp-extract] 仅对临时副本执行 ad-hoc 签名并保留官方 entitlements（官方包保持原样）..."
# 剥离 entitlements（含 app-sandbox）会让微信 4.2+ 副本启动即崩溃或立即退出，因此必须原样保留。
if ! codesign -d --entitlements - --xml "$APP" > "$TMP_DIR/ent.plist" 2>/dev/null || [ ! -s "$TMP_DIR/ent.plist" ]; then
    echo "错误: 无法读取官方微信的 entitlements，已中止（不会回退到剥离 entitlements 的签名）。" >&2
    exit 1
fi
codesign --force --deep --sign - --entitlements "$TMP_DIR/ent.plist" "$TMP_DIR/WeChat.app"

echo "[temp-extract] 启动临时副本（停留在登录界面，先不要点击登录）..."
# 必须经 LaunchServices（open）启动；直接执行二进制会在图形初始化时 SIGSEGV。
open -n "$TMP_DIR/WeChat.app"
TEMP_PID=""
i=0
while [ $i -lt 15 ] && [ -z "$TEMP_PID" ]; do
    sleep 1
    TEMP_PID=$(pgrep -f "^$TMP_DIR/WeChat.app/Contents/MacOS/WeChat" | head -n 1)
    i=$((i + 1))
done
if [ -z "$TEMP_PID" ]; then
    echo "错误: 临时微信副本未能启动，已中止。" >&2
    exit 1
fi
sleep 3

# 必须在登录前启动 hook：微信在登录时打开各个数据库，库打开时的解密调用是取钥时机；
# 先登录再启动 hook 会错过已打开的库（4.2.1 上内存扫描匹配不到密钥，只能靠 hook）。
echo ""
echo "[temp-extract] 请让【临时微信】停留在扫码登录界面，先不要登录。"
echo "  回到本终端按回车并输入 sudo 密码；等出现“请现在在微信里操作”后，"
echo "  再扫码登录，打开几个有图片的聊天并点开大图。"
printf "[temp-extract] 保持在登录界面，按回车开始... "
# 从控制终端读取，避免受脚本 stdin 影响；非交互环境下不等待。
if [ -r /dev/tty ]; then
    read -r _ < /dev/tty || true
fi

echo "[temp-extract] 启动密钥提取（内存扫描 + LLDB 冷分片兜底）..."
if ! /bin/bash -o pipefail -c '
    sudo "$1" key extract --hook-seconds "$2" --emit-keys-stdout | "$1" key import --stdin
' wx-pipe "$WX" "$HOOK_SECONDS"; then
    echo "[temp-extract] 密钥提取或导入失败。" >&2
    exit 1
fi

echo "[temp-extract] 停止临时副本并迁入登录钥匙串..."
if [ -n "$TEMP_PID" ]; then
    kill "$TEMP_PID" >/dev/null 2>&1 || true
    TEMP_PID=""
fi
"$WX" keychain authorize || true
# 运行中的 daemon 缓存了旧密钥；停掉它，下次调用会用新密钥重新启动。
"$WX" daemon stop >/dev/null 2>&1 || true
"$WX" doctor --json || true
echo "[temp-extract] 完成！现在可以正常双击启动原版官方微信（截图与官方权限完好无损）。"
