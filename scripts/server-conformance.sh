#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="/tmp/go-bin:$PATH"

H2SPEC="${H2SPEC:-h2spec}"
H3SPEC="${H3SPEC:-h3spec}"
TCP_PORT="${TCP_PORT:-24443}"
UDP_PORT="${UDP_PORT:-24444}"

if ! command -v "$H2SPEC" >/dev/null 2>&1; then
  echo "h2spec not found" >&2
  exit 1
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"; kill "${SERVER_PID:-0}" 2>/dev/null || true' EXIT
openssl req -x509 -newkey rsa:2048 -nodes -keyout "$TMP/key.pem" -out "$TMP/cert.pem" \
  -subj '/CN=localhost' -days 1 >/dev/null 2>&1

cargo build --manifest-path "$ROOT/Cargo.toml" --release -p silent-httpd --example full

TLS_CERT="$TMP/cert.pem" TLS_KEY="$TMP/key.pem" \
  "$ROOT/target/release/examples/full" "127.0.0.1:$TCP_PORT" "127.0.0.1:$UDP_PORT" \
  >"$TMP/server.log" 2>&1 &
SERVER_PID=$!
sleep 1

"$H2SPEC" -h 127.0.0.1 -p "$TCP_PORT" -t -k -o 10 || true

if command -v "$H3SPEC" >/dev/null 2>&1; then
  "$H3SPEC" 127.0.0.1 "$UDP_PORT" -n || true
else
  echo "h3spec not found; HTTP/3 conformance skipped" >&2
fi
