#!/bin/sh
# Record short clips through every pipeline and verify them with AVFoundation
# (rec probe) and ffmpeg. Usage: scripts/selftest.sh [--no-screen]
set -eu
cd "$(dirname "$0")/.."
REC=dist/rec-rs
# Test recordings never go inside the (synced) repo.
OUT="${REC_TEST_DIR:-$HOME/Movies/rec-rs-tests}/selftest"
rm -rf "$OUT"; mkdir -p "$OUT"
pass=0; fail=0; skip=0
PERMS=$("$REC" permissions)
has() { echo "$PERMS" | grep -q "^$1 *: granted"; }
skipped() { echo "SKIP  $1  ($2 permission not granted)"; skip=$((skip+1)); }
check() {
  name=$1; shift
  case "$name" in *.mp4) f="$OUT/$name"; name=${name%.mp4} ;; *) f="$OUT/$name.mov" ;; esac
  if "$REC" record -q -o "$f" "$@" >/dev/null 2>"$OUT/$name.log" \
     && "$REC" probe "$f" >"$OUT/$name.probe" 2>&1 \
     && { ! command -v ffmpeg >/dev/null || ffmpeg -v error -i "$f" -f null - 2>>"$OUT/$name.log"; }; then
    frames=$(awk '/vide/{getline; print $3; exit}' "$OUT/$name.probe" | tr -d '(')
    tracks=$(grep -c '^track' "$OUT/$name.probe")
    echo "PASS  $name  ($tracks tracks, $frames video frames)"; pass=$((pass+1))
  else
    echo "FAIL  $name  (see $OUT/$name.log / .probe)"; fail=$((fail+1))
  fi
}
check pattern-1080-h264   --test-pattern -t 3 --no-mic
check pattern-4k-hevc     --test-pattern --noise -r 4k -t 3 --no-mic
check pattern-prores      --test-pattern -t 2 --codec prores --no-mic
if has camera && has microphone; then check pattern-webcam-mic --test-pattern --webcam -t 3; else skipped pattern-webcam-mic "camera/microphone"; fi
if has camera; then check pattern-cam-scene --test-pattern --scene cam -t 2 --no-mic; else skipped pattern-cam-scene camera; fi
# A/V sync: the test pattern flashes white and beeps at the same instant.
if "$REC" record -q --test-pattern --no-mic -t 5 -o "$OUT/sync.mov" >/dev/null 2>"$OUT/sync.log" \
   && scripts/synccheck.py "$OUT/sync.mov" --max-ms 1 >"$OUT/sync.check" 2>&1; then
  echo "PASS  sync  ($(grep -m1 'audio 0' "$OUT/sync.check" | sed 's/.*offset //'))"; pass=$((pass+1))
else
  echo "FAIL  sync  (see $OUT/sync.check)"; fail=$((fail+1))
fi
# A glitching device (every 50th audio buffer lost) must not shift audio.
if REC_SYNTH_DROP_AUDIO=50 "$REC" record -q --test-pattern --no-mic -t 5 -o "$OUT/gaps.mov" >/dev/null 2>"$OUT/gaps.log" \
   && scripts/synccheck.py "$OUT/gaps.mov" --max-ms 1 >"$OUT/gaps.check" 2>&1; then
  echo "PASS  audio-gaps  (dropped device buffers filled, still in sync)"; pass=$((pass+1))
else
  echo "FAIL  audio-gaps  (see $OUT/gaps.check)"; fail=$((fail+1))
fi
# Pause/resume: 5 s of output with a pause in the middle, still in sync.
"$REC" record -q --test-pattern --no-mic -t 5 -o "$OUT/pause.mov" >/dev/null 2>"$OUT/pause.log" &
sleep 2.3; "$REC" pause || true; sleep 2; "$REC" resume || true; wait || true
if scripts/synccheck.py "$OUT/pause.mov" --max-ms 1 >"$OUT/pause.check" 2>&1 \
   && [ "$(ffprobe -v error -select_streams v -show_entries stream=nb_frames -of csv=p=0 "$OUT/pause.mov")" = 300 ]; then
  echo "PASS  pause-resume  (300 frames, audio in sync across the pause)"; pass=$((pass+1))
else
  echo "FAIL  pause-resume  (see $OUT/pause.check)"; fail=$((fail+1))
fi
# Separate files: the screen and a generated camera (no Camera permission
# needed) in files of their own. Same frames and start, in sync: the test
# pattern and the test camera draw their capture time on every frame and
# scripts/trackcheck.py reads it back from both files.
separate() {
  name=$1; frames=$2; want=$3; shift 3
  base="$OUT/$name.mov"
  if "$REC" record -q --test-pattern --no-mic --separate -o "$base" "$@" >/dev/null 2>"$OUT/$name.log" \
     && "$REC" probe "$OUT/$name-screen.mov" >"$OUT/$name.probe" 2>&1 \
     && "$REC" probe "$OUT/$name-camera.mov" >>"$OUT/$name.probe" 2>&1 \
     && scripts/trackcheck.py "$OUT/$name-screen.mov" "$OUT/$name-camera.mov" --frames "$frames" --window 2 >"$OUT/$name.check" 2>&1 \
     && size=$(ffprobe -v error -select_streams v -show_entries stream=width,height -of csv=s=x:p=0 "$OUT/$name-camera.mov") \
     && [ "$size" = "$want" ] \
     && { case " $* " in *" --composed "*) "$REC" probe "$base" >>"$OUT/$name.probe" 2>&1 ;; *) [ ! -e "$base" ] ;; esac; }; then
    echo "PASS  $name  ($frames frames in each file, camera $size, $(grep -m1 'whole take' "$OUT/$name.check" | sed 's/.*take: //;s/,.*//'))"; pass=$((pass+1))
  else
    echo "FAIL  $name  (see $OUT/$name.log, .probe, .check)"; fail=$((fail+1))
  fi
}
separate separate 300 1280x720 --test-camera -t 5
separate separate-letterbox 240 720x400 --test-camera=letterbox --composed -t 4
separate separate-1080p 180 1920x1080 --test-camera --cam-resolution 1080p -t 3
"$REC" record -q --test-pattern --no-mic --test-camera --separate -t 5 -o "$OUT/sep-pause.mov" >/dev/null 2>"$OUT/sep-pause.log" &
sleep 2.3; "$REC" pause || true; sleep 2; "$REC" resume || true; wait || true
if scripts/trackcheck.py "$OUT/sep-pause-screen.mov" "$OUT/sep-pause-camera.mov" --frames 300 --window 1 >"$OUT/sep-pause.check" 2>&1 \
   && grep -q "pause cut" "$OUT/sep-pause.check"; then
  echo "PASS  separate-pause  (300 frames in each file, the same pause cut from both)"; pass=$((pass+1))
else
  echo "FAIL  separate-pause  (see $OUT/sep-pause.check)"; fail=$((fail+1))
fi
# Split: parts of 3 s hold every frame, and the audio of all three tracks
# goes on at the exact sample.
if "$REC" record -q --test-pattern --test-mic --split 0.05 -t 8 -o "$OUT/split.mov" >/dev/null 2>"$OUT/split.log" \
   && scripts/partscheck.py "$OUT/split.mov" "$OUT/split-part2.mov" "$OUT/split-part3.mov" --frames 480 --tone-track 2 >"$OUT/split.check" 2>&1; then
  echo "PASS  split  (480 frames in 3 parts, audio continuous)"; pass=$((pass+1))
else
  echo "FAIL  split  (see $OUT/split.log, $OUT/split.check)"; fail=$((fail+1))
fi
# The screen capture stops by itself after 4 s, as macOS does to it: the
# same file goes on, at full length and in sync.
if REC_SYNTH_INTERRUPT_EVERY=4 "$REC" record -q --test-pattern --test-mic -t 10 -o "$OUT/interrupt.mov" >/dev/null 2>"$OUT/interrupt.log" \
   && grep -q 'screen capture is back' "$OUT/interrupt.log" \
   && scripts/synccheck.py "$OUT/interrupt.mov" --audio 1 --max-ms 1 >"$OUT/interrupt.check" 2>&1 \
   && [ "$(ffprobe -v error -select_streams v -show_entries stream=nb_frames -of csv=p=0 "$OUT/interrupt.mov")" = 600 ]; then
  echo "PASS  interrupt  (the capture stopped twice; one file of 600 frames, in sync)"; pass=$((pass+1))
else
  echo "FAIL  interrupt  (see $OUT/interrupt.log, $OUT/interrupt.check)"; fail=$((fail+1))
fi
# A frame that arrives 220 ms late, which a busy Mac causes, leaves the
# picture moving: it used to stand still for seconds afterwards.
# Rec's own count of repeated frames must agree with the pictures.
if REC_SYNTH_LATE_MS=220 "$REC" record --test-pattern --no-mic -t 12 -o "$OUT/late.mov" >/dev/null 2>"$OUT/late.log" \
   && scripts/stillcheck.py "$OUT/late.mov" --max-frames 20 >"$OUT/late.check" 2>&1 \
   && counted=$(sed -n 's/.*video frames, \([0-9]*\) duplicated.*/\1/p' "$OUT/late.log") \
   && seen=$(sed -n '1s/.*frames, \([0-9]*\) repeat.*/\1/p' "$OUT/late.check") \
   && [ $((counted - seen)) -le 3 ] && [ $((seen - counted)) -le 3 ]; then
  echo "PASS  late-frame  ($(head -1 "$OUT/late.check"))"; pass=$((pass+1))
else
  echo "FAIL  late-frame  (see $OUT/late.log, $OUT/late.check)"; fail=$((fail+1))
fi
# The app with Separate files on: one recording writes both files.
mkdir -p "$OUT/guisep"
echo '{"scene": "screen-cam", "files": "separate", "mic_enabled": false}' >"$OUT/guisep/settings.json"
if REC_GUI_SELFTEST=separate REC_TEST_PATTERN=1 REC_TEST_CAMERA=1 REC_GUI_BACKGROUND=1 REC_OUTPUT_DIR="$OUT/guisep" \
     REC_SETTINGS="$OUT/guisep/settings.json" "$REC" gui >"$OUT/guisep.log" 2>&1 \
   && s=$(ls "$OUT"/guisep/rec-*-screen.mov 2>/dev/null | head -1) && [ -n "$s" ] \
   && c=${s%-screen.mov}-camera.mov && [ -f "$c" ] && [ ! -e "${s%-screen.mov}.mov" ] \
   && grep -q "selftest: saved=Some(\"$s\") files=\[\"$s\", \"$c\"\]" "$OUT/guisep.log" \
   && scripts/trackcheck.py "$s" "$c" --window 1 >"$OUT/guisep.check" 2>&1; then
  echo "PASS  gui-separate  (the app wrote the screen and camera files, in sync)"; pass=$((pass+1))
else
  echo "FAIL  gui-separate  (see $OUT/guisep.log, $OUT/guisep.check)"; fail=$((fail+1))
fi
# Levels: --system-gain reaches the system audio's own track (here the only
# one). In the app, the system fader moves while recording (0 dB, -12 dB,
# muted, 0 dB) and the file and the replay buffer follow it.
if "$REC" record -q --test-pattern --no-mic --system-gain=-12 -t 3 -o "$OUT/gain.mov" >/dev/null 2>"$OUT/gain.log" \
   && scripts/levelcheck.py "$OUT/gain.mov" --ref=-6 --expect=-12 >"$OUT/gain.check" 2>&1; then
  echo "PASS  gain  (--system-gain -12 on the system audio track)"; pass=$((pass+1))
else
  echo "FAIL  gain  (see $OUT/gain.check)"; fail=$((fail+1))
fi
mkdir -p "$OUT/guilevels"
echo '{"scene": "screen", "mic_enabled": false, "replay_enabled": true, "replay_secs": 30}' >"$OUT/guilevels/settings.json"
if REC_GUI_SELFTEST=levels REC_TEST_PATTERN=1 REC_GUI_BACKGROUND=1 REC_OUTPUT_DIR="$OUT/guilevels" \
     REC_SETTINGS="$OUT/guilevels/settings.json" "$REC" gui >"$OUT/guilevels.log" 2>&1 \
   && f=$(sed -n 's/.*selftest: saved=Some("\(.*\)").*/\1/p' "$OUT/guilevels.log") && [ -n "$f" ] \
   && r=$(sed -n 's/.*replay saved=Some("\(.*\)") error.*/\1/p' "$OUT/guilevels.log") && [ -n "$r" ] \
   && scripts/levelcheck.py "$f" --expect 0,-12,mute,0 >"$OUT/guilevels.check" 2>&1 \
   && scripts/levelcheck.py "$r" --tail --expect 0,-12,mute,0 >>"$OUT/guilevels.check" 2>&1; then
  echo "PASS  gui-levels  (fader moved while recording: file and replay at 0, -12 dB, muted, 0)"; pass=$((pass+1))
else
  echo "FAIL  gui-levels  (see $OUT/guilevels.log, $OUT/guilevels.check)"; fail=$((fail+1))
fi
# Opened where it can't update itself, the app makes itself updatable and reopens. macOS runs a
# quarantined copy that was never moved in Finder from a read-only folder (App Translocation);
# the flag 00c1 is a download the user already opened. A disk image is read-only. In an
# Applications folder the app clears the flag in place; elsewhere it moves into Applications. The
# reopened copy keeps the command line it was started with.
reopens() {
  name=$1; dir=$2; app=$3; plan=$4; shift 4
  open -W -g --stdout "$dir/first.log" --stderr "$dir/first.log" --env REC_GUI_SELFTEST=move --env REC_TEST_PATTERN=1 \
    --env REC_GUI_HIDDEN=1 --env REC_OUTPUT_DIR="$dir" --env REC_SETTINGS="$dir/settings.json" \
    --env REC_MOVE_TO="$dir/Applications" "$app" --args gui --window 7
  i=0; while [ ! -f "$dir/relaunched.txt" ] && [ $i -lt 40 ]; do sleep 0.5; i=$((i+1)); done
  if grep -q "selftest: $plan" "$dir/first.log" \
     && grep -qx "exe=$dir/Applications/Rec.app/Contents/MacOS/rec-rs" "$dir/relaunched.txt" \
     && grep -qx "needs_move=false" "$dir/relaunched.txt" && grep -qx "args=gui --window 7" "$dir/relaunched.txt" \
     && ! xattr -p com.apple.quarantine "$dir/Applications/Rec.app" >/dev/null 2>&1 && "$@"; then
    echo "PASS  $name  ($plan, reopened from Applications without the quarantine flag)"; pass=$((pass+1))
  else
    echo "FAIL  $name  (see $dir/first.log, $dir/relaunched.txt)"; fail=$((fail+1))
  fi
}
M="$OUT/move"
mkdir -p "$M/fix/Applications" "$M/download/Downloads" "$M/dmg/src"
for d in fix download dmg; do echo '{"mic_enabled": false}' >"$M/$d/settings.json"; done
ditto dist/Rec.app "$M/fix/Applications/Rec.app"
xattr -w com.apple.quarantine '00c1;00000000;;' "$M/fix/Applications/Rec.app"
reopens app-fix-translocated "$M/fix" "$M/fix/Applications/Rec.app" Clear true
ditto dist/Rec.app "$M/download/Downloads/Rec.app"
xattr -w com.apple.quarantine '00c1;00000000;;' "$M/download/Downloads/Rec.app"
reopens app-move-download "$M/download" "$M/download/Downloads/Rec.app" Move \
  sh -c '[ ! -e "$1/Downloads/Rec.app" ] && [ -d "$1/Trash/0-Rec.app" ]' sh "$M/download"
ditto dist/Rec.app "$M/dmg/src/Rec.app"
if hdiutil create -quiet -volname Rec -srcfolder "$M/dmg/src" -format UDZO "$M/dmg/Rec.dmg" \
   && hdiutil attach -quiet -readonly -nobrowse -noautoopen -mountpoint "$M/dmg/mnt" "$M/dmg/Rec.dmg"; then
  reopens app-move-dmg "$M/dmg" "$M/dmg/mnt/Rec.app" Move test -d "$M/dmg/mnt/Rec.app"
  hdiutil detach -quiet "$M/dmg/mnt" || true
else
  echo "FAIL  app-move-dmg  (could not make the disk image)"; fail=$((fail+1))
fi
# Replay buffer: no file recorded, `rec-rs save-replay` mid-run writes the
# last seconds to an MP4 that is in sync.
mkdir -p "$OUT/replay"
"$REC" record -q --test-pattern --no-mic --no-record --replay 15 -t 9 -o "$OUT/replay/none.mov" >/dev/null 2>"$OUT/replay.log" &
sleep 7; "$REC" save-replay >/dev/null 2>&1 || true; wait || true
sleep 1
r=$(ls "$OUT"/replay/replay-*.mp4 2>/dev/null | head -1 || true)
if [ -n "$r" ] && "$REC" probe "$r" >"$OUT/replay.probe" 2>&1 \
   && scripts/synccheck.py "$r" --max-ms 1 >"$OUT/replay.check" 2>&1 \
   && [ ! -e "$OUT/replay/none.mov" ]; then
  echo "PASS  replay  (saved without stopping, $(grep -m1 'audio 0' "$OUT/replay.check" | sed 's/.*offset //'))"; pass=$((pass+1))
else
  echo "FAIL  replay  (see $OUT/replay.log / .check)"; fail=$((fail+1))
fi
# A private MediaMTX (spare ports) that records every path under $1/rec:
# streams are checked through the server's own recordings.
mediamtx_start() {
  mkdir -p "$1"
  cat >"$1/mediamtx.yml" <<YML
logLevel: warn
rtsp: false
hls: false
srt: false
moq: false
rtmpAddress: :19350
webrtcAddress: :18889
webrtcLocalUDPAddress: :18189
pathDefaults:
  record: yes
  recordPath: $1/rec/%path/%Y-%m-%d_%H-%M-%S-%f
  recordFormat: fmp4
paths:
  all_others:
YML
  (cd "$1" && exec mediamtx mediamtx.yml >"$1/server.log" 2>&1) &
  mpid=$!; sleep 2
}
mediamtx_stop() { sleep 2; kill "$mpid" 2>/dev/null || true; wait "$mpid" 2>/dev/null || true; }
# Streaming: RTMP and WHIP from one encode.
if command -v mediamtx >/dev/null; then
  M="$OUT/mediamtx"; mediamtx_start "$M"
  REC_STREAM_KEY=selftest "$REC" record -q --test-pattern --no-mic --no-record -t 10 -o "$M/none.mov" \
    --stream rtmp://127.0.0.1:19350/live --stream http://127.0.0.1:18889/whiptest/whip >/dev/null 2>"$OUT/stream.log" || true
  mediamtx_stop
  for kind in rtmp:live/selftest:1 whip:whiptest:20; do
    name=${kind%%:*}; rest=${kind#*:}; path=${rest%:*}; max=${rest##*:}
    f=$(ls "$M/rec/$path"/*.mp4 2>/dev/null | head -1 || true)
    if [ -n "$f" ] && scripts/synccheck.py "$f" --max-ms "$max" >"$OUT/stream-$name.check" 2>&1; then
      echo "PASS  stream-$name  ($(grep -m1 'audio 0' "$OUT/stream-$name.check" | sed 's/.*offset //'))"; pass=$((pass+1))
    else
      echo "FAIL  stream-$name  (see $OUT/stream.log, $OUT/stream-$name.check)"; fail=$((fail+1))
    fi
  done
else
  echo "SKIP  stream-rtmp, stream-whip  (install mediamtx: brew install mediamtx)"; skip=$((skip+1))
fi
# The app, streaming and recording: the screen capture stops (both carry
# on), or the recording fails (the stream carries on).
if command -v mediamtx >/dev/null; then
  for how in capture recording; do
    I="$OUT/interrupt-$how"; mkdir -p "$I"; mediamtx_start "$I/mediamtx"
    echo '{"scene": "screen", "mic_enabled": false, "stream_dests": [{"dest": "rtmp://127.0.0.1:19350/int", "enabled": true}]}' >"$I/settings.json"
    [ $how = capture ] && want='after t=.* recording=true .*error=None' || want='after t=.* recording=false .*capturing=true'
    if env $([ $how = recording ] && echo REC_SELFTEST_FAIL=1) REC_GUI_SELFTEST=interrupt REC_TEST_PATTERN=1 REC_GUI_BACKGROUND=1 \
         REC_STREAM_KEY=selftest REC_OUTPUT_DIR="$I" REC_SETTINGS="$I/settings.json" "$REC" gui >"$I/app.log" 2>&1 \
       && grep -q "$want" "$I/app.log" \
       && rate=$(sed -n 's/.*after stream live=true .*bitrate=\(.*\)Mb.*/\1/p' "$I/app.log") \
       && awk -v r="${rate:-0}" 'BEGIN { exit !(r > 1) }'; then
      echo "PASS  app-$how-stops  (the stream carried on at $rate Mb/s)"; pass=$((pass+1))
    else
      echo "FAIL  app-$how-stops  (see $I/app.log)"; fail=$((fail+1))
    fi
    mediamtx_stop
  done
else
  echo "SKIP  app-capture-stops, app-recording-stops  (install mediamtx)"; skip=$((skip+1))
fi
# Accounts and chat, against a stand-in for the platforms' APIs: sign in,
# go live with the fetched keys, and one chat window through expired tokens
# and dropped connections.
if command -v mediamtx >/dev/null; then
  if scripts/chatcheck.py "$REC" "$OUT/chat" >"$OUT/chat.check" 2>&1; then
    echo "PASS  app-chat  (YouTube, Twitch, Kick and X in one window, $(grep -c '^ok' "$OUT/chat.check") checks)"; pass=$((pass+1))
  else
    echo "FAIL  app-chat  (see $OUT/chat.check, $OUT/chat/app.log)"; fail=$((fail+1))
  fi
else
  echo "SKIP  app-chat  (install mediamtx)"; skip=$((skip+1))
fi
# A whole stream: two platforms at their own quality, cards, a camera that
# joins the recording, and one platform turned off and on.
if command -v mediamtx >/dev/null; then
  if scripts/golivecheck.py "$REC" "$OUT/golive" >"$OUT/golive.check" 2>&1; then
    echo "PASS  app-golive  ($(grep -c '^ok' "$OUT/golive.check") checks)"; pass=$((pass+1))
  else
    echo "FAIL  app-golive  (see $OUT/golive.check, $OUT/golive/app.log)"; fail=$((fail+1))
  fi
else
  echo "SKIP  app-golive  (install mediamtx)"; skip=$((skip+1))
fi
# Going live and stopping at awkward moments never leaves a stream or a card
# behind, or uncovers the screen.
if command -v mediamtx >/dev/null; then
  E="$OUT/edges"; mkdir -p "$E"; mediamtx_start "$E/mediamtx"
  echo '{"scene": "screen", "mic_enabled": false, "start_with_card": true, "stream_dests": [{"dest": "youtube", "enabled": true, "server": "rtmp://127.0.0.1:19350/a"},
    {"dest": "twitch", "enabled": true, "server": "rtmp://127.0.0.1:19350/b"}]}' >"$E/settings.json"
  echo '{"rec-rs stream key/rtmp://127.0.0.1:19350/a": "k", "rec-rs stream key/rtmp://127.0.0.1:19350/b": "k"}' >"$E/secrets.json"
  if REC_GUI_SELFTEST=edges REC_TEST_PATTERN=1 REC_GUI_BACKGROUND=1 REC_TEST_SECRETS="$E/secrets.json" REC_OUTPUT_DIR="$E" REC_SETTINGS="$E/settings.json" \
       "$REC" gui >"$E/app.log" 2>&1 && ! grep -q 'selftest: BAD' "$E/app.log" && [ "$(grep -c 'selftest: ok' "$E/app.log")" = 8 ]; then
    echo "PASS  app-edges  (8 awkward moments)"; pass=$((pass+1))
  else
    echo "FAIL  app-edges  (see $E/app.log)"; fail=$((fail+1))
  fi
  mediamtx_stop
else
  echo "SKIP  app-edges  (install mediamtx)"; skip=$((skip+1))
fi
# Quit like the Dock does (-[NSApp terminate:]) mid-recording: the app must
# finalize the file first. Screen only, no mic or camera.
if [ "${1:-}" != "--no-screen" ] && has "screen recording"; then
  mkdir -p "$OUT/term"; echo '{"mic_enabled": false, "scene": "screen"}' >"$OUT/term/settings.json"
  if REC_GUI_SELFTEST=terminate REC_OUTPUT_DIR="$OUT/term" REC_SETTINGS="$OUT/term/settings.json" \
       "$REC" gui >"$OUT/term.log" 2>&1 \
     && f=$(sed -n 's/.*saved on quit=Some("\(.*\)") ok=true.*/\1/p' "$OUT/term.log") && [ -n "$f" ] \
     && "$REC" probe "$f" >"$OUT/term.probe" 2>&1; then
    echo "PASS  app-dock-quit  (quit via terminate: mid-recording saved a playable file)"; pass=$((pass+1))
  else
    echo "FAIL  app-dock-quit  (see $OUT/term.log)"; fail=$((fail+1))
  fi
  # Hide from recording, changed live mid-recording: an app, then only one of
  # its windows. The fixture's windows must be on display 1.
  if command -v swiftc >/dev/null && command -v ffmpeg >/dev/null; then
    H="$OUT/hide"; mkdir -p "$H/HideTest.app/Contents/MacOS"
    echo '{"mic_enabled": false, "system_audio": false, "scene": "screen", "resolution": "720p", "fps": 30}' >"$H/settings.json"
    plutil -create xml1 "$H/HideTest.app/Contents/Info.plist"
    for kv in CFBundleIdentifier=dev.rec.hidetest CFBundleName=HideTest CFBundleExecutable=HideTest CFBundlePackageType=APPL; do
      plutil -insert "${kv%%=*}" -string "${kv#*=}" "$H/HideTest.app/Contents/Info.plist"
    done
    swiftc -O scripts/hidetest.swift -o "$H/HideTest.app/Contents/MacOS/HideTest" 2>"$H/swiftc.log"
    "$H/HideTest.app/Contents/MacOS/HideTest" & fixture=$!
    sleep 2
    if REC_GUI_SELFTEST=hide REC_HIDE_APP=dev.rec.hidetest REC_HIDE_WINDOW="Hide Test Script" REC_GUI_BACKGROUND=1 \
         REC_OUTPUT_DIR="$H" REC_SETTINGS="$H/settings.json" "$REC" gui >"$H/app.log" 2>&1 \
       && f=$(sed -n 's/.*selftest: saved=Some("\(.*\)") error=None.*/\1/p' "$H/app.log") && [ -n "$f" ] \
       && hide=$(sed -n 's/.*selftest: hide app at \(.*\)/\1/p' "$H/app.log") \
       && swap=$(sed -n 's/.*hide window found=true at \(.*\)/\1/p' "$H/app.log") && [ -n "$swap" ] \
       && scripts/hidecheck.py "$f" "$hide" "$swap" >"$H/check" 2>&1; then
      echo "PASS  app-hide  (live: app hidden, then only one window; $(grep -c ' ms$' "$H/check") changes reached the file)"; pass=$((pass+1))
    else
      echo "FAIL  app-hide  (see $H/app.log, $H/check)"; fail=$((fail+1))
    fi
    kill "$fixture" 2>/dev/null; wait "$fixture" 2>/dev/null || true
  else
    echo "SKIP  app-hide  (needs swiftc and ffmpeg)"; skip=$((skip+1))
  fi
fi
if [ "${1:-}" != "--no-screen" ] && ! { has camera && has microphone; }; then
  echo "SKIP  screen and app cases  (they record the mic and webcam; grant both first)"; skip=$((skip+1))
elif [ "${1:-}" != "--no-screen" ]; then
  check screen-1080-all   -t 3
  check screen-4k-webcam  -r 4k --webcam -t 3
  check screen-mix.mp4    -t 2 --audio-tracks mix
  # The faders on real devices, in their own sample formats: the file plays,
  # and the mic at the bottom of its fader leaves its track (the third) silent.
  if "$REC" record -q -t 2 --system-gain=-12 --mic-gain=-60 -o "$OUT/screen-levels.mov" >/dev/null 2>"$OUT/screen-levels.log" \
     && "$REC" probe "$OUT/screen-levels.mov" >"$OUT/screen-levels.probe" 2>&1 \
     && [ "$(grep -c '^track' "$OUT/screen-levels.probe")" = 4 ] \
     && scripts/levelcheck.py "$OUT/screen-levels.mov" --audio 2 --expect mute >"$OUT/screen-levels.check" 2>&1; then
    echo "PASS  screen-levels  (system -12 dB, mic at the bottom of its fader: mic track silent)"; pass=$((pass+1))
  else
    echo "FAIL  screen-levels  (see $OUT/screen-levels.log, .probe, .check)"; fail=$((fail+1))
  fi
  # App: scripted preview -> record (the hotkey's command) -> pause/resume
  # -> stop -> settings window -> hide window -> quit.
  mkdir -p "$OUT/gui"; echo '{"scene": "screen-cam"}' >"$OUT/gui/settings.json"
  if REC_GUI_SELFTEST=1 REC_OUTPUT_DIR="$OUT/gui" REC_SETTINGS="$OUT/gui/settings.json" \
       "$REC" gui >"$OUT/gui.log" 2>&1 \
     && grep -q 'idle preview session=true frame_shown=true' "$OUT/gui.log" \
     && grep -q 'paused=true' "$OUT/gui.log" \
     && grep -q 'settings window=true' "$OUT/gui.log" \
     && grep -q 'overlay change live=true applied=true' "$OUT/gui.log" \
     && grep -q 'camera adjust live=true applied=true' "$OUT/gui.log" \
     && f=$(sed -n 's/.*saved=Some("\(.*\)").*/\1/p' "$OUT/gui.log") && [ -n "$f" ] \
     && "$REC" probe "$f" >"$OUT/gui.probe" 2>&1 \
     && python3 - "$OUT/gui.log" "$f" <<'PY'
import re, subprocess, sys
log = open(sys.argv[1]).read()
rec, wall = map(float, re.search(r"recorded=([\d.]+)s wall=([\d.]+)s", log).groups())
dur = float(subprocess.run(["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", sys.argv[2]],
                           capture_output=True, text=True).stdout)
# The 1.5 s pause must be cut out of the file, and the file must match
# the recorded clock (it keeps running a few frames until the stop).
ok = dur < wall - 1.2 and abs(dur - rec) < 0.4
print(f"pause check: file {dur:.2f}s, recorded clock {rec:.2f}s, wall {wall:.2f}s -> {'ok' if ok else 'FAIL'}")
sys.exit(0 if ok else 1)
PY
  then
    echo "PASS  gui-app  (preview, record, pause, saved and probed, pause cut from file, settings window, live overlay and camera changes)"; pass=$((pass+1))
  else
    echo "FAIL  gui-app  (see $OUT/gui.log)"; fail=$((fail+1))
  fi
fi
# App: replay buffer kept across window close and a recording, saved with
# the hotkey's command. With mediamtx, one Go Live also streams to three
# destinations at once (two RTMP, one WHIP; YouTube listed but off), and
# they keep going across the window close and the recording.
if [ "${1:-}" != "--no-screen" ] && has "screen recording"; then
  G="$OUT/guilive"; mkdir -p "$G"
  dests='[]'
  if command -v mediamtx >/dev/null; then
    mediamtx_start "$G/mediamtx"
    dests='[{"dest": "youtube", "enabled": false}, {"dest": "rtmp://127.0.0.1:19350/gui1", "enabled": true},
      {"dest": "rtmp://127.0.0.1:19350/gui2", "enabled": true}, {"dest": "http://127.0.0.1:18889/guiwhip/whip", "enabled": true}]'
  fi
  echo "{\"scene\": \"screen\", \"mic_enabled\": false, \"replay_enabled\": true, \"replay_secs\": 15, \"stream_dests\": $dests}" >"$G/settings.json"
  ok=0
  REC_GUI_SELFTEST=live REC_GUI_BACKGROUND=1 REC_STREAM_KEY=selftest REC_OUTPUT_DIR="$G" REC_SETTINGS="$G/settings.json" \
    "$REC" gui >"$OUT/guilive.log" 2>&1 || ok=1
  [ "$dests" = '[]' ] || mediamtx_stop
  if [ $ok = 0 ] \
     && grep -q 'window hidden, live session=true' "$OUT/guilive.log" \
     && grep -q 'after recording live session=true' "$OUT/guilive.log" \
     && f=$(sed -n 's/.*replay saved=Some("\(.*\)") held.*/\1/p' "$OUT/guilive.log") && [ -n "$f" ] \
     && "$REC" probe "$f" >"$OUT/guilive.probe" 2>&1; then
    echo "PASS  gui-replay  (kept across window close and a recording, saved with the hotkey's command)"; pass=$((pass+1))
  else
    echo "FAIL  gui-replay  (see $OUT/guilive.log)"; fail=$((fail+1))
  fi
  if [ "$dests" != '[]' ]; then
    # Each path has video and audio for most of the ~9 s the app streamed.
    got=""
    for path in gui1/selftest gui2/selftest guiwhip; do
      r=$(ls "$G/mediamtx/rec/$path"/*.mp4 2>/dev/null | head -1 || true)
      [ -n "$r" ] || continue
      kinds=$(ffprobe -v error -show_entries stream=codec_type -of csv=p=0 "$r" | sort -u | tr '\n' ' ')
      dur=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$r")
      [ "$kinds" = "audio video " ] && awk -v d="$dur" 'BEGIN { exit !(d > 6) }' && got="$got $path"
    done
    if grep -q 'live on 3 of 3 destinations, window open' "$OUT/guilive.log" \
       && [ "$(grep -c 'selftest: stream .* live=true' "$OUT/guilive.log")" = 3 ] \
       && [ "$got" = " gui1/selftest gui2/selftest guiwhip" ]; then
      echo "PASS  gui-stream-all  (one Go Live streamed to 3 destinations, all kept across window close and a recording)"; pass=$((pass+1))
    else
      echo "FAIL  gui-stream-all  (received:$got; see $OUT/guilive.log)"; fail=$((fail+1))
    fi
  fi
fi
echo "$pass passed, $fail failed, $skip skipped"
[ "$fail" -eq 0 ]
