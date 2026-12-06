#!/bin/sh
set -eu
deployed=false
[ ! -f "$HOME/.wechatcli/config.json" ] || deployed=true
certificate=
case "${1-}" in
  --sign) [ "$#" -eq 2 ] || { echo 'Usage: scripts/install.sh [--sign certificate]' >&2; exit 2; }; certificate=$2 ;;
  '') ;;
  *) echo 'Usage: scripts/install.sh [--sign certificate]' >&2; exit 2 ;;
esac
[ "$(uname -s)" = Darwin ] || { echo 'Requires macOS' >&2; exit 1; }
case "$(uname -m)" in arm64|x86_64) ;; *) echo 'Unsupported architecture' >&2; exit 1;; esac
command -v cargo >/dev/null
command -v rustc >/dev/null
cargo --version >/dev/null
rustc --version >/dev/null
xcode-select -p >/dev/null
xcrun --find clang >/dev/null
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/Library/Caches/wechatcli-target}"
case "$CARGO_TARGET_DIR" in /*) ;; *) CARGO_TARGET_DIR="$PWD/$CARGO_TARGET_DIR" ;; esac
for cached_lib in "$CARGO_TARGET_DIR"/sherpa-onnx-prebuilt/*/lib; do
  [ -d "$cached_lib" ] && [ ! -L "$cached_lib" ] && [ ! -L "${cached_lib%/lib}" ] || continue
  # Leave nonempty directories alone, even if they contain only other files.
  if [ -z "$(ls -A "$cached_lib")" ]; then
    echo "修复 sherpa-onnx 空缓存：$cached_lib" >&2
    rmdir "$cached_lib"
    cargo clean -p sherpa-onnx-sys --release
  fi
done
cargo build --release --locked
mkdir -p "$HOME/.local/bin"
destination="$HOME/.local/bin/wx"
staged=$(mktemp "$HOME/.local/bin/.wx.new.XXXXXX")
trap 'rm -f "$staged"' EXIT
trap 'exit 1' HUP INT TERM
cp "$CARGO_TARGET_DIR/release/wx" "$staged"
chmod +x "$staged"
if [ -n "$certificate" ]; then
  scripts/dev-sign.sh "$certificate" "$staged"
fi
version=$("$staged" --version)
if [ -n "$certificate" ]; then
  codesign -v "$staged"
fi
# Reject directories, including symlinks to directories, before publishing.
[ ! -d "$destination" ]
mv -f "$staged" "$destination"
status=$("$destination" daemon status --json)
if printf '%s\n' "$status" | grep -Eq '"running"[[:space:]]*:[[:space:]]*true'; then
  "$destination" daemon stop
  echo '已停止旧 daemon，下次调用会启动新版本。'
fi
case ":${PATH}:" in *":$HOME/.local/bin:"*) ;; *)
  echo '请自行在 shell 配置中添加：export PATH="$HOME/.local/bin:$PATH"' ;;
esac
if [ "$deployed" = true ]; then
  echo "升级完成：$version"
  if [ -n "$certificate" ]; then
    echo '已使用 --sign 签名。'
  else
    echo '未使用 --sign：每次改代码重编译都要重新授权钥匙串。'
    echo '建议使用 scripts/install.sh --sign "<certificate>"；详见 docs/dev-signing.md。'
  fi
  echo '建议运行："$HOME/.local/bin/wx" doctor --json'
  exit 0
fi
cat <<'NEXT'
安装完成。下一步由你在本机操作（详见 README 和 docs/deploy-new-mac.md）：
1. 授予终端“完全磁盘访问权限”。
2. 若需取钥，切勿原地重签名 /Applications/WeChat.app，请运行 sh scripts/macos-temp-extract.sh --run。
3. "$HOME/.local/bin/wx" keychain authorize
4. "$HOME/.local/bin/wx" asr install（可选，语音转文字）
5. "$HOME/.local/bin/wx" ocr install（可选，PaddleOCR 图片识别）
6. 按 docs/integrations.md 配置 Agent，使用 wx 的绝对路径。
NEXT
