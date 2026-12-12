#!/usr/bin/env bash
set -euo pipefail

CRATE_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORKSPACE_DIR="$(cd "$CRATE_DIR/../.." && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-$WORKSPACE_DIR/target}"

RUNS="${RUNS:-3}"
PORT="${PORT:-0}"
ADDR="${ADDR:-127.0.0.1}"
CONNECTIONS="${CONNECTIONS:-16}"
DURATION="${DURATION:-10}"
WORKERS="${WORKERS:-1}"
PIN_SERVER="${PIN_SERVER:-}"
PIN_CLIENT="${PIN_CLIENT:-}"
CLIENT="${CLIENT:-auto}"
BINS="${BINS:-silent_httpd hyper_tokio monoio_server glommio_server}"
DRY_RUN="${DRY_RUN:-0}"

STAMP="$(date +%Y%m%d-%H%M%S)"
OUT_DIR="${OUT_DIR:-$CRATE_DIR/target/bench-$STAMP}"

echo "building release binaries"
cargo build --manifest-path "$CRATE_DIR/Cargo.toml" --release -p silent-bench --bins

BENCH_REPORT="$TARGET_DIR/release/bench-report"
ARGS=(
  --addr "$ADDR"
  --port "$PORT"
  --runs "$RUNS"
  --connections "$CONNECTIONS"
  --duration "$DURATION"
  --workers "$WORKERS"
  --client "$CLIENT"
  --out "$OUT_DIR"
)
if [[ -n "$PIN_SERVER" ]]; then
  ARGS+=(--pin-server "$PIN_SERVER")
fi
if [[ -n "$PIN_CLIENT" ]]; then
  ARGS+=(--pin-client "$PIN_CLIENT")
fi

for binary in $BINS; do
  ARGS+=(--bin "$binary=$TARGET_DIR/release/$binary")
done

if [[ "$DRY_RUN" == "1" ]]; then
  ARGS+=(--dry-run)
fi

"$BENCH_REPORT" "${ARGS[@]}"

echo
echo "report: $OUT_DIR/report.md"
echo "json:   $OUT_DIR/report.json"
