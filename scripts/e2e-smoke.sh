#!/usr/bin/env bash
# End-to-end smoke test: boot harnessd with the zero-key mock provider, then drive a
# full chat turn through the TUI's headless `--script` mode and assert the expected
# event stream comes back. This is the "daemon is testable headless" story from design
# doc §11.2 — agents (and CI) use it to self-verify a change end to end.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

echo "==> building harnessd + harness-tui"
cargo build --bin harnessd --bin harness-tui

TMP="$(mktemp -d)"
CONFIG="$TMP/harnessd.toml"
# Pick a free ephemeral port so concurrent CI runs (e.g. main + develop on the same
# self-hosted runner) never collide on a fixed port.
PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
BASE="http://127.0.0.1:$PORT"
echo "==> using port $PORT"

cat > "$CONFIG" <<EOF
user_name = "ci"
[server]
bind = "127.0.0.1:$PORT"
db_path = "harness.db"
[roles]
main = "mock"
[[providers]]
id = "mock"
kind = "mock"
model = "mock-1"
enabled = true
EOF

echo "==> starting daemon"
./target/debug/harnessd --config "$CONFIG" serve > "$TMP/daemon.log" 2>&1 &
DAEMON_PID=$!
trap 'kill $DAEMON_PID 2>/dev/null || true' EXIT

# Wait for the daemon to answer /v1/health.
for i in $(seq 1 30); do
  if curl -fsS "$BASE/v1/health" >/dev/null 2>&1; then break; fi
  sleep 0.3
done
curl -fsS "$BASE/v1/health" >/dev/null || { echo "daemon never became healthy"; cat "$TMP/daemon.log"; exit 1; }

echo "==> driving a chat turn via harness-tui --script"
OUT="$(./target/debug/harness-tui --url "$BASE" --script "smoke test hello")"
echo "$OUT"

# Assertions: the turn must produce the streaming + terminal events and finish idle.
for expected in "welcome:" "event: session.created" "event: user.message" \
                "event: assistant.delta" "event: assistant.message" \
                "event: usage.updated" "done (Idle)"; do
  echo "$OUT" | grep -qF "$expected" || { echo "MISSING: $expected"; exit 1; }
done

# Deeper live check (chat + the tool approval gate over a raw WebSocket). Requires the
# python `websockets` package; skipped gracefully if it isn't installed so CI stays green.
if python3 -c "import websockets" >/dev/null 2>&1; then
  echo "==> live-verify: chat + tool approval gate over WebSocket"
  python3 "$(dirname "$0")/live-verify.py" "$BASE" || { echo "live-verify FAILED"; exit 1; }
else
  echo "==> live-verify skipped (pip install websockets to enable)"
fi

echo "==> e2e smoke OK"
