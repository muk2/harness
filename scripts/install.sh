#!/usr/bin/env bash
# harnessd installer (design doc §9).
#
#   curl -fsSL <host>/install.sh | sh
#
# Detects OS/arch, fetches the matching harnessd + harness-tui release, installs them
# to ~/.local/bin, writes a starter config, and (optionally) installs a service unit so
# the daemon stays alive across reboots. Idempotent: re-running upgrades in place.
#
# NOTE (M0/M1): no signed release binaries are published yet. Until the release job
# (.forgejo/workflows/release.yml) has run for a tag, this script falls back to building
# from source with cargo. That keeps `install.sh` honest rather than pretending a
# download exists.
set -euo pipefail

REPO_URL="${HARNESS_REPO:-http://100.113.110.34:3001/Muk/harness}"
PREFIX="${HARNESS_PREFIX:-$HOME/.local/bin}"
CONFIG_DIR_DEFAULT_LINUX="$HOME/.config/harnessd"
CONFIG_DIR_DEFAULT_MAC="$HOME/Library/Application Support/net.harness.harnessd"

log()  { printf '\033[36m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[33m!!\033[0m %s\n' "$*"; }
die()  { printf '\033[31mxx\033[0m %s\n' "$*" >&2; exit 1; }

detect() {
  OS="$(uname -s)"; ARCH="$(uname -m)"
  case "$OS" in
    Linux)  PLATFORM=linux;  CONFIG_DIR="$CONFIG_DIR_DEFAULT_LINUX" ;;
    Darwin) PLATFORM=macos;  CONFIG_DIR="$CONFIG_DIR_DEFAULT_MAC" ;;
    *) die "unsupported OS: $OS (Linux + macOS supported; Windows via WSL2)";;
  esac
  case "$ARCH" in
    x86_64|amd64) ARCH=x86_64 ;;
    arm64|aarch64) ARCH=aarch64 ;;
    *) die "unsupported arch: $ARCH";;
  esac
  log "detected $PLATFORM/$ARCH"
}

build_from_source() {
  command -v cargo >/dev/null 2>&1 || die "cargo not found — install Rust (https://rustup.rs) or wait for signed release binaries"
  log "building harnessd + harness-tui from source (this can take a few minutes)"
  local tmp; tmp="$(mktemp -d)"
  git clone --depth 1 "$REPO_URL" "$tmp/harness"
  ( cd "$tmp/harness" && cargo build --release --bin harnessd --bin harness-tui )
  mkdir -p "$PREFIX"
  install -m 0755 "$tmp/harness/target/release/harnessd"    "$PREFIX/harnessd"
  install -m 0755 "$tmp/harness/target/release/harness-tui" "$PREFIX/harness-tui"
  log "installed to $PREFIX"
}

install_service() {
  if [ "$PLATFORM" = linux ] && command -v systemctl >/dev/null 2>&1; then
    local unit="$HOME/.config/systemd/user/harnessd.service"
    mkdir -p "$(dirname "$unit")"
    cat > "$unit" <<EOF
[Unit]
Description=harness daemon
After=network-online.target

[Service]
ExecStart=$PREFIX/harnessd serve
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
EOF
    systemctl --user daemon-reload
    log "installed systemd user unit. Enable with: systemctl --user enable --now harnessd"
  elif [ "$PLATFORM" = macos ]; then
    local plist="$HOME/Library/LaunchAgents/net.harness.harnessd.plist"
    mkdir -p "$(dirname "$plist")"
    cat > "$plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>net.harness.harnessd</string>
  <key>ProgramArguments</key><array><string>$PREFIX/harnessd</string><string>serve</string></array>
  <key>KeepAlive</key><true/>
  <key>RunAtLoad</key><true/>
</dict></plist>
EOF
    log "installed launchd agent. Load with: launchctl load $plist"
  else
    warn "no supported service manager found — run 'harnessd serve' yourself"
  fi
}

main() {
  detect
  build_from_source
  log "writing starter config"
  "$PREFIX/harnessd" init || true
  install_service
  cat <<EOF

Done. Next steps:
  1) $PREFIX/harnessd doctor        # verify the environment
  2) $PREFIX/harnessd serve         # or enable the service unit above
  3) $PREFIX/harness-tui            # connect the TUI (same machine, no pairing)

Config dir: $CONFIG_DIR
Make sure $PREFIX is on your PATH.
EOF
}

main "$@"
