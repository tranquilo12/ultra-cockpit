#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
STATE_DIR="$HOME/.local/share/ultra-cockpit"
APP_DIR="$STATE_DIR/UltraCockpit.app"
LAUNCH_AGENTS_DIR="$HOME/Library/LaunchAgents"
DAEMON_LABEL="local.ultra-cockpit.daemon"
MENUBAR_LABEL="local.ultra-cockpit.menubar"

SKIP_RUST=0
NO_INSTALL=0
for arg in "$@"; do
  case "$arg" in
    --skip-rust) SKIP_RUST=1 ;;
    --no-install) NO_INSTALL=1 ;;
    *)
      echo "Unknown option: $arg (supported: --skip-rust, --no-install)" >&2
      exit 2
      ;;
  esac
done

if [[ "$NO_INSTALL" -eq 1 ]]; then
  # launchd runs the normal target/release binary. Never replace it during staging.
  export CARGO_TARGET_DIR="$REPO_ROOT/target/r1-offline"
  APP_DIR="$SCRIPT_DIR/.build/staging/UltraCockpit.app"
else
  mkdir -p "$STATE_DIR"
  chmod 700 "$STATE_DIR"
fi

if [[ "$SKIP_RUST" -eq 0 ]]; then
  echo "[build] Compiling ultra and ultra-daemon (release)..."
  (cd "$REPO_ROOT" && cargo build --locked --release --bin ultra --bin ultra-daemon)
fi

echo "[build] Compiling UltraCockpit (release)..."
(cd "$SCRIPT_DIR" && swift build -c release)
BIN_DIR="$(cd "$SCRIPT_DIR" && swift build -c release --show-bin-path)"
BIN_PATH="$BIN_DIR/UltraCockpit"
if [[ ! -x "$BIN_PATH" ]]; then
  echo "ERROR: release binary not found at $BIN_PATH" >&2
  exit 1
fi

echo "[package] Packaging $APP_DIR..."
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
cp "$BIN_PATH" "$APP_DIR/Contents/MacOS/UltraCockpit"
chmod +x "$APP_DIR/Contents/MacOS/UltraCockpit"

cat > "$APP_DIR/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>en</string>
	<key>CFBundleExecutable</key>
	<string>UltraCockpit</string>
	<key>CFBundleIdentifier</key>
	<string>local.ultra-cockpit.menubar</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>UltraCockpit</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>1.1</string>
	<key>CFBundleVersion</key>
	<string>2</string>
	<key>LSMinimumSystemVersion</key>
	<string>26.0</string>
	<key>LSUIElement</key>
	<true/>
	<key>NSHighResolutionCapable</key>
	<true/>
</dict>
</plist>
PLIST

codesign --force --deep --sign - "$APP_DIR"

if [[ "$NO_INSTALL" -eq 1 ]]; then
  echo "[done] Packaged $APP_DIR (--no-install skipped LaunchAgent installation)"
  exit 0
fi

mkdir -p "$LAUNCH_AGENTS_DIR"
UID_NUM="$(id -u)"

install_agent() {
  local label="$1"
  local src_plist="$2"
  local dst_plist="$LAUNCH_AGENTS_DIR/$label.plist"

  sed \
    -e "s|/Users/shriramsunder/Projects/ultra-cockpit|$REPO_ROOT|g" \
    -e "s|/Users/shriramsunder|$HOME|g" \
    "$src_plist" > "$dst_plist"

  if launchctl print "gui/$UID_NUM/$label" >/dev/null 2>&1; then
    launchctl bootout "gui/$UID_NUM/$label" >/dev/null 2>&1 || true
    for _ in 1 2 3 4 5 6 7 8 9 10; do
      launchctl print "gui/$UID_NUM/$label" >/dev/null 2>&1 || break
      sleep 0.25
    done
  fi
  launchctl bootstrap "gui/$UID_NUM" "$dst_plist"
  launchctl kickstart -k "gui/$UID_NUM/$label"
}

echo "[launchd] Installing & starting $DAEMON_LABEL..."
install_agent "$DAEMON_LABEL" "$REPO_ROOT/launchd/$DAEMON_LABEL.plist"

# Wait briefly for daemon.sock before launching menu bar HUD
for _ in 1 2 3 4 5 6 7 8 9 10; do
  if [[ -S "$STATE_DIR/daemon.sock" ]]; then
    break
  fi
  sleep 0.2
done

echo "[launchd] Installing & starting $MENUBAR_LABEL..."
install_agent "$MENUBAR_LABEL" "$REPO_ROOT/launchd/$MENUBAR_LABEL.plist"

echo "[done] UltraCockpit.app installed & running via $DAEMON_LABEL and $MENUBAR_LABEL"
