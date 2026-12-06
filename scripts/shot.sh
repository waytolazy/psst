#!/usr/bin/env bash
# Headless screenshot: scripts/shot.sh out.png [seconds] [xdotool commands...]
# Runs target/debug/terax under Xvfb, waits, optionally sends keys, captures.
set -euo pipefail
OUT=${1:-/tmp/terax.png}; WAIT=${2:-4}; shift 2 || true
DISP=:$((90 + RANDOM % 400))
export TERAX_CONFIG_DIR=${TERAX_CONFIG_DIR:-$(mktemp -d)}
Xvfb $DISP -screen 0 1400x900x24 >/dev/null 2>&1 & XPID=$!
trap 'kill $APID $XPID 2>/dev/null || true' EXIT
sleep 0.5
DISPLAY=$DISP WAYLAND_DISPLAY= WGPU_BACKEND=${WGPU_BACKEND:-gl} ${TERAX_BIN:-target/debug/terax} ${TERAX_ARGS:-} >/tmp/terax-shot.log 2>&1 & APID=$!
sleep "$WAIT"
for c in "$@"; do DISPLAY=$DISP bash -c "$c"; sleep 0.8; done
DISPLAY=$DISP xwd -root -silent > /tmp/terax-shot.xwd
python3 - "$OUT" <<'PY'
import sys
import struct
from PIL import Image
d=open('/tmp/terax-shot.xwd','rb').read()
h=struct.unpack('>25I',d[:100])
hsize,w,ht,bo,bpp,bpl,ncol=h[0],h[4],h[5],h[7],h[11],h[12],h[19]
off=hsize+ncol*12
raw=d[off:off+bpl*ht]
mode='BGRX' if bo==0 else 'XRGB'
Image.frombytes('RGB',(w,ht),raw,'raw',mode,bpl).save(sys.argv[1])
PY
echo "saved $OUT"
