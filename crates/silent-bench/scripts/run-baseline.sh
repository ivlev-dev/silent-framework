#!/usr/bin/env bash
set -euo pipefail

CRATE_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORKSPACE_DIR="$(cd "$CRATE_DIR/../.." && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-$WORKSPACE_DIR/target}"

ADDR="${ADDR:-127.0.0.1}"
PORT="${PORT:-0}"
CONNECTIONS="${CONNECTIONS:-8}"
REQUESTS="${REQUESTS:-100000}"
WARMUP="${WARMUP:-1000}"
RUNS="${RUNS:-1}"
PIN_CPU="${PIN_CPU:-}"
WORKERS="${WORKERS:-1}"

STAMP="$(date +%Y%m%d-%H%M%S)"
OUT_DIR="${OUT_DIR:-$CRATE_DIR/target/baseline-$STAMP}"
mkdir -p "$OUT_DIR"

echo "building release binaries"
cargo build --manifest-path "$CRATE_DIR/Cargo.toml" --release -p silent-bench --bins

LOADGEN="$TARGET_DIR/release/loadgen"
PREFIX=()
if [[ -n "$PIN_CPU" ]]; then
  if command -v taskset >/dev/null 2>&1; then
    PREFIX=(taskset -c "$PIN_CPU")
  else
    echo "warning: taskset not found, running without CPU pinning" >&2
  fi
  if (( WORKERS > 1 )); then
    echo "warning: WORKERS=$WORKERS pinned to CPU $PIN_CPU by PIN_CPU" >&2
  fi
fi

read_rss_kb() {
  local pid="$1"
  awk '/^VmRSS:/ { print $2 }' "/proc/$pid/status" 2>/dev/null || echo 0
}

run_one() {
  local binary="$1"
  local path="$TARGET_DIR/release/$binary"
  local log="$OUT_DIR/$binary.server.log"
  local err="$OUT_DIR/$binary.server.err"
  local result="$OUT_DIR/$binary.loadgen.txt"
  local rss_file="$OUT_DIR/$binary.rss_kb"
  local status=0

  echo
  echo "=== $binary ==="
  if [[ ! -x "$path" ]]; then
    echo "skip: $path not found"
    return 1
  fi

  ADDR="$ADDR" PORT="$PORT" WORKERS="$WORKERS" "${PREFIX[@]}" "$path" >"$log" 2>"$err" &
  local pid=$!
  local addr=""
  for _ in $(seq 1 200); do
    if ! kill -0 "$pid" 2>/dev/null; then
      break
    fi
    addr="$(sed -n 's/^listening on \(.*\)$/\1/p' "$log" | tail -n 1)"
    if [[ -n "$addr" ]]; then
      break
    fi
    sleep 0.05
  done

  if [[ -z "$addr" ]]; then
    echo "failed to start $binary" >&2
    sed -n '1,20p' "$err" >&2 || true
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    return 1
  fi

  local host="${addr%:*}"
  local port="${addr##*:}"
  echo "addr=$addr pid=$pid"

  echo 0 >"$rss_file"
  : >"$result"
  (
    maximum=0
    while kill -0 "$pid" 2>/dev/null; do
      current="$(read_rss_kb "$pid")"
      if [[ "$current" =~ ^[0-9]+$ ]] && (( current > maximum )); then
        maximum="$current"
        echo "$maximum" >"$rss_file"
      fi
      sleep 0.05
    done
  ) &
  local sampler=$!

  for run in $(seq 1 "$RUNS"); do
    echo "run $run/$RUNS"
    if ! "$LOADGEN" \
      --addr "$host" \
      --port "$port" \
      --connections "$CONNECTIONS" \
      --requests "$REQUESTS" \
      --warmup "$WARMUP" | tee -a "$result"; then
      status=1
    fi
  done

  kill "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  wait "$sampler" 2>/dev/null || true

  local rss_kb
  rss_kb="$(cat "$rss_file" 2>/dev/null || echo 0)"
  echo "peak_rss_kb=$rss_kb"
  return "$status"
}

STATUS=0
for binary in hyper_tokio monoio_server glommio_server silent_httpd; do
  if ! run_one "$binary"; then
    STATUS=1
  fi
done

echo
echo "results: $OUT_DIR"
exit "$STATUS"
