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
    echo "2. mktemp -d /tmp/wechatcli-extract-XXXXXX && chmod 700 <TMP_DIR>"
    echo "3. ditto /Applications/WeChat.app <TMP_DIR>/WeChat.app"
    echo "4. xattr -dr com.apple.quarantine <TMP_DIR>/WeChat.app"
    echo "5. codesign --force --deep --sign - <TMP_DIR>/WeChat.app   # 仅签临时副本，绝不签官方包"
    echo "6. 启动 <TMP_DIR>/WeChat.app/Contents/MacOS/WeChat（继承终端权限，不改 TCC）"
    echo "7. sudo \"$WX\" key extract --hook-seconds $HOOK_SECONDS    # 登录临时副本捕获密钥"
    echo "8. trap 自动退出临时副本进程并 rm -rf <TMP_DIR>"
    echo "9. \"$WX\" keychain authorize && \"$WX\" doctor --json"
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
chmod 700 "$TMP_DIR"
TEMP_PID=""

cleanup() {
    if [ -n "$TEMP_PID" ]; then
        kill "$TEMP_PID" >/dev/null 2>&1 || true
        sleep 1
        kill -9 "$TEMP_PID" >/dev/null 2>&1 || true
    fi
    rm -rf "$TMP_DIR"
    echo "[temp-extract] 已清理临时目录，官方 /Applications/WeChat.app 未作任何修改。"
}
trap cleanup EXIT INT TERM

echo "[temp-extract] 正在只读复制官方微信到临时目录..."
ditto "$APP" "$TMP_DIR/WeChat.app"
xattr -dr com.apple.quarantine "$TMP_DIR/WeChat.app" >/dev/null 2>&1 || true

echo "[temp-extract] 仅对临时副本执行 ad-hoc 签名（官方包保持原样）..."
codesign --force --deep --sign - "$TMP_DIR/WeChat.app"

echo "[temp-extract] 启动临时副本（停留在登录界面，先不要点击登录）..."
"$TMP_DIR/WeChat.app/Contents/MacOS/WeChat" >/dev/null 2>&1 &
TEMP_PID=$!
sleep 3

# 先让微信把库加载进内存，再扫描：冷启动时内存里没有密钥，过早扫描会一无所获。
echo ""
echo "[temp-extract] 请在刚弹出的【临时微信】窗口中完成以下操作："
echo "  1) 扫码登录；"
echo "  2) 打开 2~3 个有图片的聊天，点开几张图片看大图；"
echo "  3) 再往上翻一些旧的图片消息并点开（触发图片资源库解密）。"
echo "  完成后回到本终端按回车，开始扫描密钥。"
printf "[temp-extract] 登录并浏览完图片后按回车继续... "
# 从控制终端读取，避免受脚本 stdin 影响；非交互环境下回退为等待一段时间。
if [ -r /dev/tty ]; then
    read -r _ < /dev/tty || true
else
    sleep 60
fi

echo "[temp-extract] 启动密钥提取（内存扫描 + LLDB 冷分片兜底）..."
sudo "$WX" key extract --hook-seconds "$HOOK_SECONDS"

echo "[temp-extract] 停止临时副本并迁入登录钥匙串..."
if [ -n "$TEMP_PID" ]; then
    kill "$TEMP_PID" >/dev/null 2>&1 || true
    TEMP_PID=""
fi
"$WX" keychain authorize || true
"$WX" doctor --json || true
echo "[temp-extract] 完成！现在可以正常双击启动原版官方微信（截图与官方权限完好无损）。"
