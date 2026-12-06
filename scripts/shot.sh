#!/usr/bin/env bash
# Headless screenshot: scripts/shot.sh out.png [seconds] ['xdotool cmd' ...]
# Runs target/debug/benchlab under Xvfb, waits, optionally sends input, captures a PNG.
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=${1:-/tmp/benchlab.png}; WAIT=${2:-4}; shift 2 || true
cargo build -q --example xwd2png
export BENCHLAB_CONFIG_DIR=${BENCHLAB_CONFIG_DIR:-$(mktemp -d)}

# Let Xvfb pick a free display number (no collisions between parallel runs).
FD_FILE=$(mktemp)
Xvfb -displayfd 3 -screen 0 1400x900x24 3>"$FD_FILE" >/dev/null 2>&1 & XPID=$!
for _ in $(seq 50); do [ -s "$FD_FILE" ] && break; sleep 0.1; done
DISP=:$(tr -d '\n' < "$FD_FILE"); rm -f "$FD_FILE"
trap 'kill ${APID:-} $XPID 2>/dev/null || true' EXIT

DISPLAY=$DISP WAYLAND_DISPLAY= WGPU_BACKEND=${WGPU_BACKEND:-gl} ${BENCHLAB_BIN:-target/debug/benchlab} ${BENCHLAB_ARGS:-} >/tmp/benchlab-shot.log 2>&1 & APID=$!
sleep "$WAIT"
DISPLAY=$DISP xdotool search --name BenchLab windowfocus >/dev/null 2>&1 || true
for c in "$@"; do DISPLAY=$DISP bash -c "$c"; sleep 0.8; done

XWD=$(mktemp)
DISPLAY=$DISP xwd -root -silent > "$XWD"
target/debug/examples/xwd2png "$XWD" "$OUT"
rm -f "$XWD"
echo "saved $OUT"
