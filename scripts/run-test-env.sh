#!/usr/bin/env bash
# Launch a my-jcloud test instance with the standard IRL-test parameters.
#
# Usage: scripts/run-test-env.sh [DATA_DIR_NAME]
#
#   DATA_DIR_NAME defaults to data-test-YYYYMMDD. A missing directory is
#   created (fresh database, empty file tree, new SSH host key); an existing
#   one is reused and its log appended to.
#
# All settings are injected through MYJCLOUD_* environment variables, so the
# instance behaves exactly like the documented dev setup: port 8081, external
# URL http://localhost:8081, request tracing, and its SSH host key inside the
# data directory. The web UI uses the built-in login page (local-login auth);
# the former `dev_user` no-credential fallback has been removed — the first
# login claims the admin account, after which admins manage accounts from the
# Admin Console. Whatever currently holds port 8081 is stopped first (the
# SSH/rsync listener on 2222 belongs to the same binary and dies with it).
#
# The server runs as a release build (opt-level 3, no debug assertions) and
# sqlx query logging is off by default: both were measured to matter during
# large transfers (see docs/history/IRL_TESTS.md, "CPU during large transfers").
# RUST_LOG can still be overridden from the environment if more detail is
# needed for a test round.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO"

PORT=8081
DATA_DIR_NAME="${1:-data-test-$(date +%Y%m%d)}"
DATA_DIR="$REPO/$DATA_DIR_NAME"
LOG="$DATA_DIR/my-jcloud.log"

# Stop whatever currently holds the HTTP port. SIGTERM first, give it five
# seconds to drain connections, then escalate to SIGKILL — a wedged instance
# (e.g. stuck mid-transfer) must not keep the port hostage.
pids="$(ss -ltnp "sport = :$PORT" 2>/dev/null \
  | grep -oE 'pid=[0-9]+' | grep -oE '[0-9]+' | sort -u || true)"
for pid in $pids; do
  echo "stopping process on :$PORT (pid $pid)"
  kill "$pid" 2>/dev/null || echo "warning: could not signal pid $pid" >&2
done
for _ in 1 2 3 4 5; do
  ss -ltn "sport = :$PORT" 2>/dev/null | grep -q ":$PORT" || break
  sleep 1
done
if ss -ltn "sport = :$PORT" 2>/dev/null | grep -q ":$PORT"; then
  echo "port $PORT still held after SIGTERM grace period; sending SIGKILL" >&2
  for pid in $pids; do
    kill -9 "$pid" 2>/dev/null || true
  done
  for _ in 1 2 3 4 5; do
    ss -ltn "sport = :$PORT" 2>/dev/null | grep -q ":$PORT" || break
    sleep 1
  done
fi
if ss -ltn "sport = :$PORT" 2>/dev/null | grep -q ":$PORT"; then
  echo "warning: port $PORT is still occupied; startup may fail" >&2
fi

if [ -d "$DATA_DIR" ]; then
  echo "reusing data dir $DATA_DIR (log will append)"
else
  echo "creating fresh data dir $DATA_DIR"
fi
mkdir -p "$DATA_DIR"
{
  echo "=== run-test-env $(date -u +%FT%TZ) data_dir=$DATA_DIR_NAME port=$PORT ==="
} | tee -a "$LOG"

# sqlx=warn (not debug): ~10 logged queries per request dominated CPU during
# bulk transfers. Override RUST_LOG externally if a round needs query detail.
export RUST_LOG="${RUST_LOG:-my_jcloud=trace,sqlx=warn,actix_web=info,actix_http=off,actix_server=off,mio=off}"
export MYJCLOUD_SERVER__PORT="$PORT"
export MYJCLOUD_SERVER__DATA_DIR="$DATA_DIR"
export MYJCLOUD_SERVER__EXTERNAL_URL="http://localhost:$PORT"
export MYJCLOUD_SSH_RSYNC__HOST_KEY_PATH="$DATA_DIR/ssh_host_ed25519_key"

echo "data dir : $DATA_DIR"
echo "log      : $LOG"
echo "web UI   : http://localhost:$PORT/files"
echo "WebDAV   : http://localhost:$PORT/remote.php/dav/files/${USER}"
echo

cargo run --release 2>&1 | tee -a "$LOG"