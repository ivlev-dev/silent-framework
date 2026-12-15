#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT_DIR/target}"

MODE="${MODE:-smoke}"
BINS="${BINS:-silent_httpd hyper_tokio}"
RUNS="${RUNS:-1}"
DURATION="${DURATION:-1}"
CONNECTIONS="${CONNECTIONS:-8}"
WARMUP="${WARMUP:-100}"
WORKERS="${WORKERS:-1}"
CLIENT="${CLIENT:-loadgen}"
ADDR="${ADDR:-127.0.0.1}"
PORT="${PORT:-0}"
PIN_SERVER="${PIN_SERVER:-}"
PIN_CLIENT="${PIN_CLIENT:-}"
THREADS="${THREADS:-}"
STAMP="$(date -u +%Y%m%d-%H%M%S)"
OUT_DIR="${OUT_DIR:-$ROOT_DIR/target/bench-report-$STAMP}"

if [[ "$MODE" != "env-only" ]]; then
  echo "building release binaries"
  cargo build --manifest-path "$ROOT_DIR/Cargo.toml" --release -p silent-bench --bins
fi

BENCH_REPORT="$TARGET_DIR/release/bench-report"
ARGS=(--out "$OUT_DIR")

case "$MODE" in
  env-only)
    ARGS+=(--env-only)
    ;;
  smoke|dry-run)
    ARGS+=(--addr "$ADDR" --port "$PORT" --runs "$RUNS" --connections "$CONNECTIONS" --duration "$DURATION" --workers "$WORKERS" --warmup "$WARMUP" --client "$CLIENT")
    if [[ -n "$PIN_SERVER" ]]; then
      ARGS+=(--pin-server "$PIN_SERVER")
    fi
    if [[ -n "$PIN_CLIENT" ]]; then
      ARGS+=(--pin-client "$PIN_CLIENT")
    fi
    if [[ -n "$THREADS" ]]; then
      ARGS+=(--threads "$THREADS")
    fi
    if [[ "$MODE" == "dry-run" ]]; then
      ARGS+=(--dry-run)
    fi
    for binary in $BINS; do
      ARGS+=(--bin "$binary=$TARGET_DIR/release/$binary")
    done
    ;;
  *)
    echo "unknown MODE=$MODE (expected smoke, dry-run or env-only)" >&2
    exit 2
    ;;
esac

"$BENCH_REPORT" "${ARGS[@]}"

echo
echo "report: $OUT_DIR/report.md"
echo "json:   $OUT_DIR/report.json"
