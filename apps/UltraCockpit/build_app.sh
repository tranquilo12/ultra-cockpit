#!/usr/bin/env bash
# Build, sign and install Ultra Cockpit as a versioned release.
#
#   <root>/releases/<release-id>/{ultra-daemon,ultra,UltraCockpit.app}
#   <root>/current            -> <root>/releases/<release-id>
#   <root>/UltraCockpit.app   -> current/UltraCockpit.app
#
# <root> is ~/.local/share/ultra-cockpit, or .build/staging with --no-install.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
STATE_DIR="$HOME/.local/share/ultra-cockpit"
DB_PATH="$STATE_DIR/cockpit.db"
LAUNCH_AGENTS_DIR="$HOME/Library/LaunchAgents"
DAEMON_LABEL="local.ultra-cockpit.daemon"
MENUBAR_LABEL="local.ultra-cockpit.menubar"
# A daemon drains its accepted requests when it ends, so launchd gives it longer than the 20 s
# default. The waits of this script are longer than that, so that launchd ends it first.
EXIT_TIMEOUT_S=30
STOP_WAIT_S=35
TEAM_ID="G79P94VFF2"
# Apple Development certificate of team G79P94VFF2.
DEFAULT_SIGN_IDENTITY="2892CAA0B06A388DFCBE876A5121388B4AE0909F"
UID_NUM="$(id -u)"
APPLICATION=/Applications/UltraCockpit.app
REGISTER=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister

usage() {
  cat <<'USAGE'
Usage: build_app.sh [--release-id ID] [--sign-identity ID | --adhoc-sign] [--skip-rust] [--no-install]
       build_app.sh --rollback RELEASE_ID --restore-backup BACKUP_DB

  --release-id ID        Release name (default: UTC time and short commit).
  --sign-identity ID     Signing identity (default: $ULTRA_SIGN_IDENTITY or the team certificate).
  --adhoc-sign           Ad hoc signature without hardened runtime. Needs --no-install.
  --skip-rust            Use the Rust binaries that are in target/release-staging.
  --no-install           Stage into .build/staging. Do not change LaunchAgents or live state.
  --rollback ID          Activate an installed release again. Needs --restore-backup.
  --restore-backup PATH  Ledger backup to restore during --rollback.
USAGE
}

die() {
  echo "ERROR: $*" >&2
  exit 1
}

usage_error() {
  echo "ERROR: $*" >&2
  usage >&2
  exit 2
}

# The id becomes a directory name, so it cannot hold a path separator or start with a dot.
valid_id() {
  [[ "$1" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]]
}

RELEASE_ID=""
SIGN_IDENTITY="${ULTRA_SIGN_IDENTITY:-$DEFAULT_SIGN_IDENTITY}"
ADHOC_SIGN=0
SKIP_RUST=0
NO_INSTALL=0
ROLLBACK_ID=""
RESTORE_BACKUP=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --release-id | --sign-identity | --rollback | --restore-backup)
      [[ $# -ge 2 && -n "$2" && "$2" != --* ]] || usage_error "$1 needs a value"
      case "$1" in
        --release-id) RELEASE_ID="$2" ;;
        --sign-identity) SIGN_IDENTITY="$2" ;;
        --rollback) ROLLBACK_ID="$2" ;;
        --restore-backup) RESTORE_BACKUP="$2" ;;
      esac
      shift 2
      ;;
    --adhoc-sign)
      ADHOC_SIGN=1
      shift
      ;;
    --skip-rust)
      SKIP_RUST=1
      shift
      ;;
    --no-install)
      NO_INSTALL=1
      shift
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *) usage_error "unknown option: $1" ;;
  esac
done

if [[ -n "$ROLLBACK_ID$RESTORE_BACKUP" ]]; then
  [[ -n "$ROLLBACK_ID" && -n "$RESTORE_BACKUP" ]] ||
    usage_error "--rollback and --restore-backup go together"
  [[ "$NO_INSTALL$ADHOC_SIGN$SKIP_RUST" == "000" && -z "$RELEASE_ID" ]] ||
    usage_error "--rollback does not accept build options"
  valid_id "$ROLLBACK_ID" || usage_error "invalid release id: $ROLLBACK_ID"
fi
if [[ "$ADHOC_SIGN" -eq 1 ]]; then
  [[ "$NO_INSTALL" -eq 1 ]] || usage_error "--adhoc-sign is for staging only; add --no-install"
  SIGN_IDENTITY="-"
fi

if [[ "$NO_INSTALL" == 0 ]]; then
  [[ -w /Applications ]] || die "This account needs write access to /Applications."
  [[ ! -L "$APPLICATION" ]] || die "Refusing to replace a link at $APPLICATION"
  if [[ -e "$APPLICATION" ]]; then
    verify_id="$(plutil -extract CFBundleIdentifier raw "$APPLICATION/Contents/Info.plist")"
    [[ "$verify_id" == "$MENUBAR_LABEL" ]] || die "Another app uses $APPLICATION"
  fi
fi

# --- Verification ------------------------------------------------------------

sql() {
  sqlite3 -batch -bail -noheader -list -init /dev/null "$@"
}

assert_integrity() {
  local result
  result="$(sql "$1" 'PRAGMA integrity_check;')" || die "cannot read database: $1"
  [[ "$result" == "ok" ]] || die "integrity check failed: $1: $result"
}

verify_signature() {
  local info
  codesign --verify --deep --strict "$1" || die "signature verification failed: $1"
  if [[ "$ADHOC_SIGN" -eq 0 ]]; then
    info="$(codesign --display --verbose=4 "$1" 2>&1)" || die "cannot read signature: $1"
    grep -qx "TeamIdentifier=$TEAM_ID" <<<"$info" || die "TeamIdentifier is not $TEAM_ID: $1"
  fi
}

verify_release() {
  local item
  for item in ultra-daemon ultra UltraCockpit.app; do
    [[ -e "$1/$item" ]] || die "release is incomplete: $1/$item"
    verify_signature "$1/$item"
  done
}

# --- Ledger schema -----------------------------------------------------------

# The schema version that the sources of this build write.
source_schema_version() {
  local version
  version="$(sed -n 's/^pub const CURRENT_SCHEMA_VERSION: i64 = \([0-9][0-9]*\);$/\1/p' \
    "$REPO_ROOT/crates/ultra-store/src/migrations.rs")"
  [[ "$version" =~ ^[0-9]+$ ]] || die "cannot read CURRENT_SCHEMA_VERSION"
  echo "$version"
}

# The highest ledger schema that an installed release can open. A release records it. An older
# release does not, so read the migration names that its daemon carries.
release_schema_version() {
  local release="$1" version=""
  if [[ -f "$release/schema_version" ]]; then
    version="$(tr -d '[:space:]' <"$release/schema_version")"
  else
    version="$(LC_ALL=C grep -a -o -E \
      '000[0-9]_(initial|live_telemetry|frontier_indexes|colab_monitor|multi_account|runtime_control|agy_account_identity|gce_compute)' \
      "$release/ultra-daemon" | cut -c1-4 | sort -u | tail -n 1 | sed 's/^0*//')" || version=""
  fi
  [[ "$version" =~ ^[0-9]+$ ]] || die "cannot tell the schema version of release: $release"
  echo "$version"
}

# --- Activation --------------------------------------------------------------

# `mv -h` renames over the old link in one step and does not follow it into its directory.
flip_link() {
  local target="$1" link="$2"
  [[ -L "$link" || ! -e "$link" ]] || die "not a symbolic link: $link"
  ln -sfn "$target" "$link.next"
  mv -fh "$link.next" "$link"
}

# Stage a real bundle on the destination volume. Leave the release intact for rollback.
publish_app() {
  local release="$1" stage
  stage="$(mktemp -d /Applications/.UltraCockpit.XXXXXXXX)"
  ditto "$release/UltraCockpit.app" "$stage/UltraCockpit.app"
  verify_signature "$stage/UltraCockpit.app"
  if [[ -d "$APPLICATION" ]]; then mv "$APPLICATION" "$stage/previous"; fi
  if ! mv "$stage/UltraCockpit.app" "$APPLICATION"; then
    if [[ -d "$stage/previous" ]]; then mv "$stage/previous" "$APPLICATION"; fi
    die "Cannot install $APPLICATION"
  fi
  rm -rf "$stage"
  "$REGISTER" -f "$APPLICATION"
  mkdir -p "$HOME/.local/bin"
  local cli="$HOME/.local/bin/ultra"
  if [[ ! -e "$cli" && ! -L "$cli" ]]; then
    ln -s "$STATE_DIR/current/ultra" "$cli"
  elif [[ "$(readlink "$cli" || true)" != "$STATE_DIR/current/ultra" ]]; then
    echo "Kept the existing $cli. Use $STATE_DIR/current/ultra."
  fi
}

activate_release() {
  local root="$1" id="$2"
  local app="$1/UltraCockpit.app"
  # An older install left a real directory here. `ln -sfn` would put the link inside it.
  if [[ -d "$app" && ! -L "$app" ]]; then
    if [[ "$root" == "$STATE_DIR" ]]; then
      mkdir -p "$STATE_DIR/legacy"
      mv "$app" "$STATE_DIR/legacy/UltraCockpit.app.$(date -u +%Y%m%dT%H%M%SZ)"
    else
      rm -rf "$app"
    fi
  fi
  if [[ "$root" == "$STATE_DIR" ]]; then publish_app "$root/releases/$id"; fi
  flip_link "$root/releases/$id" "$root/current"
  flip_link "current/UltraCockpit.app" "$app"
}

# --- LaunchAgents and live ledger --------------------------------------------

agent_loaded() {
  launchctl print "gui/$UID_NUM/$1" >/dev/null 2>&1
}

agent_pid() {
  launchctl print "gui/$UID_NUM/$1" 2>/dev/null |
    awk '$1 == "pid" && $2 == "=" { print $3; exit }' || true
}

stop_agent() {
  local label="$1" deadline
  agent_loaded "$label" || return 0
  launchctl bootout "gui/$UID_NUM/$label" >/dev/null 2>&1 || true
  deadline=$((SECONDS + STOP_WAIT_S))
  while agent_loaded "$label"; do
    ((SECONDS < deadline)) || die "LaunchAgent is still loaded after $STOP_WAIT_S s: $label"
    sleep 0.1
  done
}

# The menu bar app can start the daemon, so it stops first.
stop_agents() {
  local pid deadline
  pid="$(agent_pid "$DAEMON_LABEL")"
  stop_agent "$MENUBAR_LABEL"
  stop_agent "$DAEMON_LABEL"
  if [[ -n "$pid" ]]; then
    deadline=$((SECONDS + STOP_WAIT_S))
    while kill -0 "$pid" 2>/dev/null; do
      ((SECONDS < deadline)) || die "ultra-daemon (pid $pid) did not exit within $STOP_WAIT_S s"
      sleep 0.1
    done
  fi
}

# Catches a daemon that launchd does not manage, also an old one without the ledger lock. A
# daemon that still drains gets the same time as one that launchd stops.
assert_ledger_closed() {
  local holders deadline=$((SECONDS + STOP_WAIT_S))
  while true; do
    holders="$(/usr/sbin/lsof -t -- "$DB_PATH" 2>/dev/null || true)"
    [[ -n "$holders" ]] || return 0
    ((SECONDS < deadline)) || break
    sleep 0.1
  done
  die "cockpit.db is still open after $STOP_WAIT_S s by pid: ${holders//$'\n'/ }"
}

install_agent() {
  local label="$1"
  local plist="$LAUNCH_AGENTS_DIR/$label.plist"
  sed -e "s|/Users/shriramsunder|$HOME|g" "$REPO_ROOT/launchd/$label.plist" >"$plist"
  # The daemon finishes its accepted requests before it ends. launchd kills it after this time.
  if [[ "$label" == "$DAEMON_LABEL" ]]; then
    plutil -replace ExitTimeOut -integer "$EXIT_TIMEOUT_S" "$plist"
  fi
  launchctl bootstrap "gui/$UID_NUM" "$plist"
  # RunAtLoad starts the job once.
}

start_agents() {
  local socket="$STATE_DIR/daemon.sock"
  mkdir -p "$LAUNCH_AGENTS_DIR"
  # A socket that an old daemon left would satisfy the wait below.
  rm -f "$socket"
  echo "[launchd] Starting $DAEMON_LABEL..."
  install_agent "$DAEMON_LABEL"
  for _ in $(seq 1 100); do
    [[ -S "$socket" ]] && break
    sleep 0.1
  done
  [[ -S "$socket" ]] || die "daemon.sock did not appear; see $STATE_DIR/daemon.stderr.log"
  echo "[launchd] Starting $MENUBAR_LABEL..."
  install_agent "$MENUBAR_LABEL"
  # The socket can appear before the daemon accepts requests.
  for _ in $(seq 1 25); do
    if [[ -n "$(agent_pid "$MENUBAR_LABEL")" ]] &&
       "$STATE_DIR/current/ultra" --socket "$socket" status >/dev/null 2>&1; then return 0; fi
    sleep 0.2
  done
  die "ultra status failed; see $STATE_DIR/daemon.stderr.log"
}

backup_ledger() {
  local dir="$1"
  (umask 077 && mkdir -p "$dir")
  (umask 077 && sql -cmd '.timeout 5000' "$DB_PATH" ".backup '$dir/cockpit.db'") ||
    die "ledger backup failed"
  [[ -s "$dir/cockpit.db" ]] || die "ledger backup is empty: $dir/cockpit.db"
  assert_integrity "$dir/cockpit.db"
  echo "[backup] $dir/cockpit.db"
}

# A rollback would drop the work that the live ledger still holds: leases that are not released,
# and since schema v6 also the deletes of runtimes that appeared again after their release.
assert_no_open_leases() {
  local db="${1:-$DB_PATH}" v6_tables gce_tables count query
  [[ -f "$db" ]] || return 0
  query="SELECT (SELECT COUNT(*) FROM leases WHERE state NOT IN ('RELEASED','VOIDED'))"
  v6_tables="$(sql -cmd '.timeout 5000' "$db" \
    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('runtimes','effect_outbox');")" ||
    die "cannot read the ledger schema; rollback refused"
  if [[ "$v6_tables" == "2" ]]; then
    # A delete that failed is retried, so each row that is not acknowledged counts. These are
    # the three kinds of stop effect that the daemon acts on.
    query+=" + (SELECT COUNT(*) FROM effect_outbox
                WHERE status IN ('PENDING','DISPATCHED','FAILED')
                  AND effect_kind IN ('STOP_RUNTIME','EMERGENCY_KILL','UNASSIGN_RUNTIME'))
             + (SELECT COUNT(*) FROM runtimes WHERE state = 'STOPPING')"
  fi
  gce_tables="$(sql -cmd '.timeout 5000' "$db" \
    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('gce_leases','gce_outbox');")" ||
    die "cannot read the GCE schema; rollback refused"
  if [[ "$gce_tables" == "2" ]]; then
    query+=" + (SELECT COUNT(*) FROM gce_leases WHERE state NOT IN ('SETTLED','VOIDED'))
             + (SELECT COUNT(*) FROM gce_outbox
                WHERE status IN ('PENDING','DISPATCHED','FAILED')
                  AND effect_kind IN ('CREATE_INSTANCE','DELETE_INSTANCE'))"
  fi
  count="$(sql -cmd '.timeout 5000' "$db" "$query;")" ||
    die "cannot read the lease table; rollback refused"
  [[ "$count" == "0" ]] ||
    die "rollback refused: $count lease(s), intent(s) or runtime(s) are still open in $db"
}

# --- Cleanup -----------------------------------------------------------------

WORK_DIR=""
AGENTS_STOPPED=0
SAFETY_BACKUP=""

on_exit() {
  local status=$? label plist
  # Release the rollback's ledger lock before a daemon starts again.
  exec 9>&-
  if [[ -n "$WORK_DIR" ]]; then
    rm -rf "$WORK_DIR"
  fi
  if [[ "$status" -ne 0 && "$AGENTS_STOPPED" -eq 1 ]]; then
    echo "[recover] Starting the installed LaunchAgents again..." >&2
    for label in "$DAEMON_LABEL" "$MENUBAR_LABEL"; do
      plist="$LAUNCH_AGENTS_DIR/$label.plist"
      if [[ -f "$plist" ]] && ! agent_loaded "$label"; then
        launchctl bootstrap "gui/$UID_NUM" "$plist" ||
          echo "[recover] FAILED to start $label. Start it: launchctl bootstrap gui/$UID_NUM $plist" >&2
      fi
    done
    if [[ -n "$SAFETY_BACKUP" ]]; then
      echo "[recover] The ledger from before this rollback is in $SAFETY_BACKUP" >&2
    fi
  fi
}
trap on_exit EXIT

# --- Rollback ----------------------------------------------------------------

rollback() {
  local release="$STATE_DIR/releases/$ROLLBACK_ID" schema_rows backup_schema release_schema safety
  local ledger_kind

  [[ -d "$release" ]] || die "release is not installed: $release"
  # sqlite3 creates a missing file and then reports it as "ok", so examine the file first.
  [[ -s "$RESTORE_BACKUP" ]] || die "backup is missing or empty: $RESTORE_BACKUP"
  [[ ! -s "$RESTORE_BACKUP-wal" ]] || die "backup has a WAL file; make it with sqlite3 .backup"
  [[ ! "$RESTORE_BACKUP" -ef "$DB_PATH" ]] || die "backup is the live ledger"
  assert_integrity "$RESTORE_BACKUP"
  schema_rows="$(sql "$RESTORE_BACKUP" 'SELECT COUNT(*) FROM schema_migrations;')" ||
    die "backup is not a cockpit ledger: $RESTORE_BACKUP"
  [[ "$schema_rows" -gt 0 ]] || die "backup is not a cockpit ledger: $RESTORE_BACKUP"
  verify_release "$release"
  # A daemon refuses a ledger that is newer than its build, so check before anything stops.
  backup_schema="$(sql "$RESTORE_BACKUP" 'SELECT MAX(version) FROM schema_migrations;')" ||
    die "cannot read the schema version of the backup: $RESTORE_BACKUP"
  release_schema="$(release_schema_version "$release")"
  [[ "$backup_schema" -le "$release_schema" ]] || die \
    "rollback refused: the backup has schema $backup_schema, and $ROLLBACK_ID supports $release_schema"
  # Limit of schema v6 before its release: migration 0006 still changes, and two builds can both
  # report 6 with another checksum of it. A daemon refuses the ledger of the other build, and this
  # script compares numbers only. Restore the backup that was made when that release was replaced.
  if [[ "$backup_schema" -ge 6 ]]; then
    ledger_kind="$(sql "$RESTORE_BACKUP" 'SELECT ledger_kind FROM ledger_state WHERE id = 1;')" ||
      die "cannot read the ledger kind of the backup: $RESTORE_BACKUP"
    [[ "$ledger_kind" == "production" ]] ||
      die "rollback refused: the backup is not a production ledger: $RESTORE_BACKUP"
  fi
  assert_no_open_leases "$DB_PATH"
  assert_no_open_leases "$RESTORE_BACKUP"

  AGENTS_STOPPED=1
  stop_agents
  # Hold the daemon's own flock while the ledger changes.
  (umask 077 && : >>"$STATE_DIR/daemon.lock")
  exec 9>>"$STATE_DIR/daemon.lock"
  lockf -s -t 5 9 || die "another process holds the ledger lock"
  assert_ledger_closed
  # A lease can arrive between the first check and the stop.
  assert_no_open_leases "$DB_PATH"
  assert_no_open_leases "$RESTORE_BACKUP"

  if [[ -f "$DB_PATH" ]]; then
    safety="$STATE_DIR/backups/pre-rollback-$(date -u +%Y%m%dT%H%M%SZ)"
    backup_ledger "$safety"
    SAFETY_BACKUP="$safety/cockpit.db"
  fi
  cp "$RESTORE_BACKUP" "$DB_PATH.restore"
  chmod 600 "$DB_PATH.restore"
  # SQLite would apply the WAL of the replaced ledger to the restored file.
  rm -f "$DB_PATH-wal" "$DB_PATH-shm"
  mv -f "$DB_PATH.restore" "$DB_PATH"
  activate_release "$STATE_DIR" "$ROLLBACK_ID"

  exec 9>&-
  start_agents
  AGENTS_STOPPED=0
  echo "[done] Rolled back to $ROLLBACK_ID"
}

if [[ -n "$ROLLBACK_ID" ]]; then
  rollback
  exit 0
fi

# --- Build -------------------------------------------------------------------

if [[ -z "$RELEASE_ID" ]]; then
  SHORT_SHA="$(git -C "$REPO_ROOT" rev-parse --short HEAD)" || die "cannot read the commit id"
  RELEASE_ID="$(date -u +%Y%m%dT%H%M%SZ)-$SHORT_SHA"
fi
valid_id "$RELEASE_ID" || usage_error "invalid release id: $RELEASE_ID"

if [[ "$NO_INSTALL" -eq 1 ]]; then
  ROOT="$SCRIPT_DIR/.build/staging"
else
  ROOT="$STATE_DIR"
  mkdir -p "$STATE_DIR"
  chmod 700 "$STATE_DIR"
fi
RELEASE_DIR="$ROOT/releases/$RELEASE_ID"
[[ ! -e "$RELEASE_DIR" ]] || die "release exists and is immutable: $RELEASE_DIR"

# A separate target directory: never replace binaries in target/release.
export CARGO_TARGET_DIR="$REPO_ROOT/target/release-staging"
if [[ "$SKIP_RUST" -eq 0 ]]; then
  echo "[build] Compiling ultra and ultra-daemon (release)..."
  (cd "$REPO_ROOT" && cargo build --locked --release --bin ultra --bin ultra-daemon)
fi
for bin in ultra ultra-daemon; do
  [[ -x "$CARGO_TARGET_DIR/release/$bin" ]] ||
    die "binary not found: $CARGO_TARGET_DIR/release/$bin"
done

echo "[build] Compiling UltraCockpit (release)..."
(cd "$SCRIPT_DIR" && swift build -c release)
BIN_DIR="$(cd "$SCRIPT_DIR" && swift build -c release --show-bin-path)"
BIN_PATH="$BIN_DIR/UltraCockpit"
[[ -x "$BIN_PATH" ]] || die "release binary not found at $BIN_PATH"

# --- Package and sign --------------------------------------------------------

echo "[package] Packaging release $RELEASE_ID..."
WORK_DIR="$ROOT/releases/.partial-$RELEASE_ID"
APP_DIR="$WORK_DIR/UltraCockpit.app"
rm -rf "$WORK_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
cp "$CARGO_TARGET_DIR/release/ultra-daemon" "$CARGO_TARGET_DIR/release/ultra" "$WORK_DIR/"
cp "$BIN_PATH" "$APP_DIR/Contents/MacOS/UltraCockpit"
cp "$SCRIPT_DIR/UltraCockpit.icns" "$APP_DIR/Contents/Resources/"
cp -R "$BIN_DIR/UltraCockpit_UltraCockpit.bundle" "$APP_DIR/Contents/Resources/"
chmod +x "$APP_DIR/Contents/MacOS/UltraCockpit"
# A rollback compares this with the schema of the ledger that it restores. With --skip-rust the
# binaries can be older than the sources, so read their own migration names then.
if [[ "$SKIP_RUST" -eq 0 ]]; then
  SCHEMA_VERSION="$(source_schema_version)"
else
  SCHEMA_VERSION="$(release_schema_version "$WORK_DIR")"
fi
echo "$SCHEMA_VERSION" >"$WORK_DIR/schema_version"

cat > "$APP_DIR/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>en</string>
	<key>CFBundleExecutable</key>
	<string>UltraCockpit</string>
	<key>CFBundleIconFile</key>
	<string>UltraCockpit.icns</string>
	<key>CFBundleDisplayName</key>
	<string>Ultra Cockpit</string>
	<key>NSHumanReadableCopyright</key>
	<string>© 2026 Ultra Cockpit contributors</string>
	<key>NSPrincipalClass</key>
	<string>NSApplication</string>
	<key>LSMultipleInstancesProhibited</key>
	<true/>
	<key>CFBundleIdentifier</key>
	<string>local.ultra-cockpit.menubar</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>UltraCockpit</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>2.0.0</string>
	<key>CFBundleVersion</key>
	<string>3</string>
	<key>LSMinimumSystemVersion</key>
	<string>26.0</string>
	<key>LSUIElement</key>
	<true/>
	<key>NSHighResolutionCapable</key>
	<true/>
</dict>
</plist>
PLIST

SIGN_ARGS=(--force --sign "$SIGN_IDENTITY")
if [[ "$ADHOC_SIGN" -eq 0 ]]; then
  SIGN_ARGS+=(--options runtime --timestamp=none)
fi
codesign "${SIGN_ARGS[@]}" "$WORK_DIR/ultra-daemon"
codesign "${SIGN_ARGS[@]}" "$WORK_DIR/ultra"
codesign "${SIGN_ARGS[@]}" --deep "$APP_DIR"
verify_release "$WORK_DIR"

# The release appears under its final name only when it is complete and verified.
mv "$WORK_DIR" "$RELEASE_DIR"
WORK_DIR=""

if [[ "$NO_INSTALL" -eq 1 ]]; then
  activate_release "$ROOT" "$RELEASE_ID"
  echo "[done] Staged $RELEASE_DIR (--no-install: LaunchAgents and live state not changed)"
  exit 0
fi

# --- Install -----------------------------------------------------------------

PREVIOUS_RELEASE="$(readlink "$STATE_DIR/current" 2>/dev/null || true)"
BACKUP_DIR="$STATE_DIR/backups/$RELEASE_ID"
(umask 077 && mkdir -p "$BACKUP_DIR")
# The first versioned install has no earlier release, so keep the installed plists too.
for label in "$DAEMON_LABEL" "$MENUBAR_LABEL"; do
  if [[ -f "$LAUNCH_AGENTS_DIR/$label.plist" ]]; then
    cp "$LAUNCH_AGENTS_DIR/$label.plist" "$BACKUP_DIR/"
  fi
done

AGENTS_STOPPED=1
stop_agents
assert_ledger_closed
if [[ -f "$DB_PATH" ]]; then
  backup_ledger "$BACKUP_DIR"
  if [[ -n "$PREVIOUS_RELEASE" ]]; then
    echo "[backup] Rollback command: $0 --rollback ${PREVIOUS_RELEASE##*/} --restore-backup $BACKUP_DIR/cockpit.db"
  fi
fi
activate_release "$STATE_DIR" "$RELEASE_ID"
start_agents
AGENTS_STOPPED=0

echo "[done] Release $RELEASE_ID installed & running via $DAEMON_LABEL and $MENUBAR_LABEL"
