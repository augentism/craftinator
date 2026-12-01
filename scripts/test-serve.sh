#!/usr/bin/env bash
# A throwaway `craftinator serve` for testing, isolated from a normal session:
#   - its own port (default 7879; a normal `craftinator serve` uses 7878),
#   - its own strategies folder and price file (a copy of the cached poe.ninja prices),
#   - stopped by its own PID only, never by process name.
#
#   scripts/test-serve.sh start    # build must exist: target/release/craftinator
#   scripts/test-serve.sh stop
#   scripts/test-serve.sh restart  # e.g. after rebuilding
#   scripts/test-serve.sh status
#
# PORT=7890 and TEST_SERVE_DIR=/some/dir override the defaults.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
bin="$root/target/release/craftinator"
port=${PORT:-7879}
dir=${TEST_SERVE_DIR:-${TMPDIR:-/tmp}/craftinator-test-serve-$port}
pidf="$dir/serve.pid"
addr="127.0.0.1:$port"

running() {
  [[ -f "$pidf" ]] || return 1
  local pid
  pid=$(cat "$pidf")
  # Only our own process: right PID, a craftinator binary, serving on our address.
  [[ -r "/proc/$pid/cmdline" ]] && tr '\0' ' ' <"/proc/$pid/cmdline" | grep -q "craftinator.* serve .*--addr $addr"
}

start() {
  if running; then
    echo "test server already running at http://$addr (pid $(cat "$pidf"))"
    return
  fi
  [[ -x "$bin" ]] || { echo "build first: nix develop -c cargo build --release" >&2; exit 1; }
  mkdir -p "$dir/strategies"
  # Start from the cached prices so the UI has some, without ever writing the original.
  local data_home=${XDG_DATA_HOME:-$HOME/.local/share}
  local cached=${CRAFTINATOR_PRICES:-$data_home/craftinator/poe-ninja-prices.json}
  if [[ ! -f "$dir/prices.json" && -f "$cached" ]]; then
    cp "$cached" "$dir/prices.json"
  fi
  # The shell records its own PID and then becomes the server (exec), so the PID file
  # names the server even if setsid forks.
  setsid bash -c 'echo $$ >"$1"; cd "$2"; exec "$3" serve --addr "$4" --strategies-dir "$5/strategies" --prices-file "$5/prices.json"' \
    _ "$pidf" "$root" "$bin" "$addr" "$dir" >"$dir/serve.log" 2>&1 &
  for _ in $(seq 50); do
    if grep -q "UI running" "$dir/serve.log" 2>/dev/null; then
      echo "test server at http://$addr (pid $(cat "$pidf"), log $dir/serve.log)"
      return
    fi
    if [[ -f "$pidf" ]] && ! running; then break; fi
    sleep 0.1
  done
  echo "test server failed to start (port $port in use?):" >&2
  cat "$dir/serve.log" >&2
  rm -f "$pidf"
  exit 1
}

stop() {
  if running; then
    kill "$(cat "$pidf")"
    echo "stopped test server (pid $(cat "$pidf"))"
  else
    echo "no test server running on $addr"
  fi
  rm -f "$pidf"
}

case "${1:-start}" in
  start) start ;;
  stop) stop ;;
  restart) stop; start ;;
  status) if running; then echo "running at http://$addr (pid $(cat "$pidf"))"; else echo "not running"; fi ;;
  *) echo "usage: $0 start|stop|restart|status" >&2; exit 2 ;;
esac
