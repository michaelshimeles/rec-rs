#!/bin/sh
# Record and stream for hours while things go wrong, then check the file and
# the stream. The generated screen, camera and mic need no privacy grants.
# The capture stops every INTERRUPT seconds, as macOS sometimes does, and the
# stream's server restarts every RESTART seconds.
# Usage: scripts/longrun.sh SECONDS OUTDIR [record args...]
# Needs mediamtx, ffmpeg and ffprobe. Watch OUTDIR/progress; OUTDIR/report
# has the result.
set -eu
cd "$(dirname "$0")/.."
DUR=$1; OUT=$2; shift 2
REC=${REC:-dist/rec-rs}
mkdir -p "$OUT"
cat >"$OUT/mediamtx.yml" <<YML
logLevel: info
rtsp: false
hls: false
srt: false
moq: false
webrtc: false
rtmpAddress: :19361
api: yes
apiAddress: 127.0.0.1:19362
paths:
  all_others:
YML
serve() { (cd "$OUT" && exec mediamtx mediamtx.yml >>server.log 2>&1) & server=$!; }
serve
trap 'kill $server 2>/dev/null || true' EXIT
sleep 2
REC_DEBUG=1 REC_STREAM_KEY=soak REC_SYNTH_INTERRUPT_EVERY="${INTERRUPT:-2700}" "$REC" record --test-pattern --test-mic --test-camera -t "$DUR" \
  -o "$OUT/long.mov" --stream rtmp://127.0.0.1:19361/live "$@" >"$OUT/rec.out" 2>"$OUT/rec.err" &
rec=$!
echo "t_s cpu_pct rss_mb file_mb free_gb stream_bytes" >"$OUT/progress"
t=0
while kill -0 $rec 2>/dev/null; do
  sleep 30; t=$((t+30))
  # The recorder may be a child of the process started here.
  p=$(pgrep -f -- "-o $OUT/long.mov" | tail -1 || true)
  [ -n "$p" ] || continue
  usage=$(ps -o %cpu=,rss= -p "$p" | awk '{printf "%.1f %.0f", $1, $2/1024}' || true)
  bytes=$(curl -s --max-time 3 http://127.0.0.1:19362/v3/paths/get/live/soak | sed -n 's/.*"bytesReceived":\([0-9]*\).*/\1/p' || true)
  echo "$t ${usage:-0 0} $(du -m "$OUT/long.mov" 2>/dev/null | cut -f1) $(df -g "$OUT" | tail -1 | awk '{print $4}') ${bytes:-down}" >>"$OUT/progress"
  if [ $((t % ${RESTART:-6000})) -eq 0 ]; then kill $server; wait $server 2>/dev/null || true; sleep 20; serve; fi
done
code=0; wait $rec || code=$?
{
  echo "recorder exit $code after about $t s"
  tr '\r' '\n' <"$OUT/rec.err" | grep -E "stopped:|back after|reconnecting|saved|debug|error|warning" || true
  scripts/longcheck.py "$OUT/long.mov" "$DUR" "$OUT/progress" "$(tr '\r' '\n' <"$OUT/rec.err" | grep -c 'capture is back')"
} >"$OUT/report" 2>&1 || true
echo done >>"$OUT/report"
