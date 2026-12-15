#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="/tmp/go-bin:$PATH"

H2SPEC="${H2SPEC:-h2spec}"
H3SPEC="${H3SPEC:-h3spec}"
TCP_PORT="${TCP_PORT:-24443}"
UDP_PORT="${UDP_PORT:-24444}"
WEBTRANSPORT_GO="${WEBTRANSPORT_GO:-webtransport-go}"
QUIC_GO_INTEROP="${QUIC_GO_INTEROP:-}"
WPT_DIR="${WPT_DIR:-}"
WPT_BROWSER="${WPT_BROWSER:-chrome}"
WT_TCP_PORT="${WT_TCP_PORT:-24445}"
WT_UDP_PORT="${WT_UDP_PORT:-24446}"
SILENT_WT_STRICT="${SILENT_WT_STRICT:-0}"
SILENT_WT_SKIP_BROWSER="${SILENT_WT_SKIP_BROWSER:-0}"

if ! command -v "$H2SPEC" >/dev/null 2>&1; then
  echo "h2spec not found" >&2
  exit 1
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"; for pid in "${SERVER_PID:-}" "${WT_SERVER_PID:-}"; do [ -n "$pid" ] && kill "$pid" 2>/dev/null; done; true' EXIT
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

if command -v curl >/dev/null 2>&1 && curl --version 2>/dev/null | grep -qi http3; then
  if curl -fs --http3 --max-time 10 -k "https://127.0.0.1:$UDP_PORT/hello" >/dev/null 2>&1; then
    echo "curl (external HTTP/3 client): ok"
  else
    echo "curl (external HTTP/3 client): failed; conformance continues" >&2
  fi
else
  echo "curl with HTTP/3 support not found; external HTTP/3 client check skipped" >&2
fi

echo "webtransport interop:"

WT_URL="https://127.0.0.1:$WT_UDP_PORT/"
WT_SERVER_OK=0
if [ -x "$ROOT/target/release/examples/full" ]; then
  TLS_CERT="$TMP/cert.pem" TLS_KEY="$TMP/key.pem" WT=1 WT_ORIGIN=any \
    "$ROOT/target/release/examples/full" "127.0.0.1:$WT_TCP_PORT" "127.0.0.1:$WT_UDP_PORT" \
    >"$TMP/wt-server.log" 2>&1 &
  WT_SERVER_PID=$!
  sleep 1
  if kill -0 "$WT_SERVER_PID" 2>/dev/null; then
    WT_SERVER_OK=1
  else
    echo "webtransport example server failed to start:" >&2
    tail -n 20 "$TMP/wt-server.log" >&2 || true
  fi
else
  echo "release example full not found; webtransport interop skipped" >&2
fi

if command -v "$WEBTRANSPORT_GO" >/dev/null 2>&1; then
  if [ "$WT_SERVER_OK" = "1" ]; then
    if "$WEBTRANSPORT_GO" "$WT_URL" >"$TMP/webtransport-go.log" 2>&1; then
      echo "webtransport-go: ok"
    else
      echo "webtransport-go: failed (see output above); conformance continues" >&2
      tail -n 20 "$TMP/webtransport-go.log" >&2 || true
    fi
  else
    echo "webtransport-go found; webtransport server unavailable, skipped" >&2
  fi
else
  echo "webtransport-go not found; webtransport-go interop skipped (override with WEBTRANSPORT_GO)" >&2
fi

if [ -n "$QUIC_GO_INTEROP" ]; then
  if command -v "$QUIC_GO_INTEROP" >/dev/null 2>&1; then
    if "$QUIC_GO_INTEROP" -url "https://127.0.0.1:$UDP_PORT/" >"$TMP/quic-go-interop.log" 2>&1; then
      echo "quic-go interop: ok"
    else
      echo "quic-go interop: failed (see output above); conformance continues" >&2
      tail -n 20 "$TMP/quic-go-interop.log" >&2 || true
    fi
  else
    echo "QUIC_GO_INTEROP=\"$QUIC_GO_INTEROP\" not found; quic-go interop skipped" >&2
  fi
else
  echo "QUIC_GO_INTEROP not set; quic-go interop skipped (set it to an interop client command)" >&2
fi

if [ -n "$WPT_DIR" ]; then
  if [ -x "$WPT_DIR/wpt" ] && command -v python3 >/dev/null 2>&1; then
    if (cd "$WPT_DIR" && python3 wpt run --no-pause --channel=stable "$WPT_BROWSER" webtransport) \
      >"$TMP/wpt.log" 2>&1; then
      echo "wpt webtransport: ok"
    else
      echo "wpt webtransport: failed (see output above); conformance continues" >&2
      tail -n 30 "$TMP/wpt.log" >&2 || true
    fi
  else
    echo "WPT_DIR=\"$WPT_DIR\" has no executable wpt or python3 is missing; WPT skipped" >&2
  fi
else
  echo "WPT_DIR not set; WPT webtransport suite skipped (set WPT_DIR=/path/to/web-platform-tests)" >&2
fi

WT_EXIT=0
if [ "$SILENT_WT_SKIP_BROWSER" = "1" ]; then
  echo "SILENT_WT_SKIP_BROWSER=1; chromium webtransport check skipped" >&2
elif [ "$WT_SERVER_OK" != "1" ]; then
  echo "webtransport server unavailable; chromium webtransport check skipped" >&2
elif ! command -v node >/dev/null 2>&1; then
  echo "node not found; chromium webtransport check skipped" >&2
elif ! command -v openssl >/dev/null 2>&1; then
  echo "openssl not found; chromium webtransport check skipped" >&2
else
  CERT_HASH="$(openssl x509 -in "$TMP/cert.pem" -pubkey -noout 2>/dev/null \
    | openssl pkey -pubin -outform der 2>/dev/null \
    | openssl dgst -sha256 -binary | openssl base64 2>/dev/null || true)"
  WT_ARGS=(--url "$WT_URL" --page "https://127.0.0.1:$WT_TCP_PORT/hello" --origin "https://127.0.0.1:$WT_TCP_PORT")
  if [ -n "$CERT_HASH" ]; then
    WT_ARGS+=(--cert-hash "$CERT_HASH")
  fi
  node "$ROOT/scripts/webtransport-interop.mjs" "${WT_ARGS[@]}" || WT_EXIT=$?
  case "$WT_EXIT" in
    0)
      echo "chromium webtransport: ok"
      ;;
    2)
      echo "chromium webtransport: skipped (browser or WebTransport API unavailable)"
      ;;
    *)
      if [ "$SILENT_WT_STRICT" = "1" ]; then
        echo "chromium webtransport: failed (SILENT_WT_STRICT=1)" >&2
        exit "$WT_EXIT"
      fi
      echo "chromium webtransport: failed; conformance continues (set SILENT_WT_STRICT=1 to fail)" >&2
      ;;
  esac
fi

if [ "$WT_SERVER_OK" = "1" ]; then
  kill "$WT_SERVER_PID" 2>/dev/null || true
  WT_SERVER_PID=""
fi
