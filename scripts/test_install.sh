#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
fixture=$(mktemp -d)
trap 'rm -rf "$fixture"' EXIT
export HOME="$fixture/home with spaces"
export CARGO_TARGET_DIR="$fixture/target override"
export PATH="$fixture/bin:$PATH"
export INSTALL_TEST_LOG="$fixture/actions"
mkdir -p "$fixture/bin" "$HOME/.local/bin" "$CARGO_TARGET_DIR/release"
for tool in rustc xcode-select xcrun; do
  printf '#!/bin/sh\nexit 0\n' > "$fixture/bin/$tool"
done
cat > "$fixture/bin/uname" <<'FAKE'
#!/bin/sh
case "$1" in -s) echo Darwin ;; -m) echo arm64 ;; *) exit 1 ;; esac
FAKE
cat > "$fixture/bin/cargo" <<'FAKE'
#!/bin/sh
printf '%s\n' "$*" >> "$INSTALL_TEST_LOG"
FAKE
chmod +x "$fixture/bin/"*
destination="$HOME/.local/bin/wx"
printf '%s\n' old > "$destination"
printf '#!/bin/sh\nexit 9\n' > "$CARGO_TARGET_DIR/release/wx"
if sh "$root/scripts/install.sh" > "$fixture/output" 2>&1; then
  echo 'Expected --version validation to fail' >&2
  exit 1
fi
test "$(cat "$destination")" = old
test -z "$(find "$HOME/.local/bin" -name '.wx.new.*' -print)"

cache="$CARGO_TARGET_DIR/sherpa-onnx-prebuilt"
mkdir -p "$cache/empty/lib" "$cache/intact/lib"
touch "$cache/intact/lib/synthetic.a"
cat > "$CARGO_TARGET_DIR/release/wx" <<'FAKE'
#!/bin/sh
case "$*" in
  --version) echo 'wx 0.7.0' ;;
  'daemon status --json') echo '{"data":[{"running":true}]}' ;;
  'daemon stop') echo 'stopped' >> "$INSTALL_TEST_LOG" ;;
  *) exit 1 ;;
esac
FAKE
cat > "$fixture/bin/codesign" <<'FAKE'
#!/bin/sh
case "$1" in
  --force) test "$#" = 6 && test "$3" = 'synthetic certificate' && test -x "$6" ;;
  -v) test "$#" = 2 && test -x "$2" && test "${INSTALL_TEST_SIGNATURE_OK:-0}" = 1 ;;
  *) exit 1 ;;
esac
FAKE
chmod +x "$fixture/bin/codesign"
if sh "$root/scripts/install.sh" --sign 'synthetic certificate' > "$fixture/output" 2>&1; then
  echo 'Expected signature validation to fail' >&2
  exit 1
fi
test "$(cat "$destination")" = old
test -z "$(find "$HOME/.local/bin" -name '.wx.new.*' -print)"

INSTALL_TEST_SIGNATURE_OK=1 sh "$root/scripts/install.sh" --sign 'synthetic certificate' > "$fixture/output" 2>&1
test "$("$destination" --version)" = 'wx 0.7.0'
test -z "$(find "$HOME/.local/bin" -name '.wx.new.*' -print)"
test ! -d "$cache/empty/lib"
test -f "$cache/intact/lib/synthetic.a"
test "$(grep -cFx 'clean -p sherpa-onnx-sys --release' "$INSTALL_TEST_LOG")" = 1
grep -qx 'stopped' "$INSTALL_TEST_LOG"
echo 'Installer rollback, atomic replacement, empty cache recovery and daemon stop passed.'
