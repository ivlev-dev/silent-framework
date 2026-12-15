#!/usr/bin/env bash
set -euo pipefail
IFS=$'\n\t'

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MAX_GB=20
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"
CHECK_ONLY=0

log() { printf '[target-guard] %s\n' "$*"; }

while [ "$#" -gt 0 ]; do
  case "$1" in
    -h|--help)
      printf 'Usage: scripts/target-guard.sh [--max-gb N] [--target DIR] [--check]\n'
      exit 0
      ;;
    --max-gb)
      [ "$#" -ge 2 ] || { log "ERROR: --max-gb requires a value"; exit 2; }
      MAX_GB="$2"
      shift 2
      ;;
    --max-gb=*)
      MAX_GB="${1#--max-gb=}"
      shift
      ;;
    --target)
      [ "$#" -ge 2 ] || { log "ERROR: --target requires a path"; exit 2; }
      TARGET="$2"
      shift 2
      ;;
    --target=*)
      TARGET="${1#--target=}"
      shift
      ;;
    --check)
      CHECK_ONLY=1
      shift
      ;;
    *)
      log "ERROR: unknown argument: $1"
      exit 2
      ;;
  esac
done

case "$MAX_GB" in
  ''|*[!0-9]*|0)
    log "ERROR: --max-gb must be a positive integer"
    exit 2
    ;;
esac

MAX_BYTES=$((MAX_GB * 1024 * 1024 * 1024))

target_bytes() {
  if [ ! -d "$TARGET" ]; then
    printf '0\n'
    return
  fi
  du -sb "$TARGET" 2>/dev/null | awk '{print $1}'
}

report() {
  local bytes="$1"
  local label="$2"
  awk -v b="$bytes" -v max="$MAX_GB" -v label="$label" 'BEGIN { printf "[target-guard] %s: %.2f GiB (limit %s GiB)\n", label, b / 1073741824, max }'
}

if [ ! -d "$TARGET" ]; then
  log "target directory does not exist: $TARGET"
  exit 0
fi

BYTES="$(target_bytes)"
report "$BYTES" "current size"
if [ "$BYTES" -le "$MAX_BYTES" ]; then
  exit 0
fi

if [ "$CHECK_ONLY" -eq 1 ]; then
  log "OVER LIMIT: $TARGET exceeds ${MAX_GB} GiB"
  exit 1
fi

log "target exceeds ${MAX_GB} GiB — pruning disposable caches"
find "$TARGET" -type d -name incremental -prune -exec rm -rf {} + 2>/dev/null || true
BYTES="$(target_bytes)"
report "$BYTES" "after removing incremental caches"
if [ "$BYTES" -le "$MAX_BYTES" ]; then
  exit 0
fi

log "still over limit — removing build artifacts older than 7 days"
find "$TARGET" -mindepth 1 -mtime +7 -delete 2>/dev/null || true
BYTES="$(target_bytes)"
report "$BYTES" "after removing old artifacts"
if [ "$BYTES" -le "$MAX_BYTES" ]; then
  exit 0
fi

log "still over limit — clearing $TARGET to enforce the hard cap"
find "$TARGET" -mindepth 1 -maxdepth 1 -exec rm -rf {} + 2>/dev/null || true
BYTES="$(target_bytes)"
report "$BYTES" "final size"
