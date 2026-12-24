# rec-rs

A simple, fast, reliable screen and camera recorder for macOS, written in Rust, as an alternative
to OBS for recording YouTube videos. It records the screen, system audio, microphone and webcam
into one `.mov` or `.mp4` that plays in QuickTime and imports into Final Cut, Premiere and
DaVinci Resolve. It can also keep a **replay buffer** of the last seconds and **stream** over
RTMP/RTMPS (YouTube, Twitch, Kick, X, any server) or WHIP (WebRTC) to as many destinations as you
like at once, each at its platform's quality, with or without recording.

It can also write the screen and the camera as **separate files** at the same time, in sync, to
edit them apart later.

It uses only Apple frameworks:

- **ScreenCaptureKit** for display and window capture, system audio and the microphone. Frames
  are IOSurface-backed `CVPixelBuffer`s that are never copied. The screen is captured at its
  native resolution (a 5K display at 5120x2880) and scaled to the output by a Lanczos filter in
  Metal Performance Shaders, which is much sharper than ScreenCaptureKit's own scaling (see
  [Picture quality](PERFORMANCE.md#picture-quality-2026-10-12)).
- **AVCaptureSession** for the webcam, and optionally the microphone.
- **CoreImage on Metal** for compositing: webcam picture-in-picture and scenes.
- **VideoToolbox through AVAssetWriter** for hardware H.264, HEVC or ProRes 422, plus AAC
  audio.
- **VideoToolbox and AudioConverter directly** for the live encode (H.264, AAC, Opus) that feeds
  the replay buffer and streams. RTMP is a built-in client (TLS through the system's
  Security framework); WHIP uses [str0m](https://github.com/algesten/str0m) (MIT/Apache) for
  WebRTC with Apple CryptoKit. Stream keys live in the macOS Keychain.

There is no FFmpeg, OBS or Electron at runtime. The UI is egui on wgpu in the paper-rs style:
transparent titlebar and the Inter font.

It needs macOS 15 or later, and the download runs on Apple Silicon and Intel. It was developed
and tested on macOS 27 on an M4 Pro MacBook Pro.

The code is a clean-room implementation, licensed MIT OR Apache-2.0. OBS (GPL-2.0) was studied
for its architecture only and no OBS code was copied. See
[analysis/OBS_ARCHITECTURE.md](analysis/OBS_ARCHITECTURE.md).

## Screenshots

![Rec main window: live preview of the recorded screen, scene picker, sources, record button and level meters](docs/screenshots/main.png)

*The main window: a live preview of exactly what gets recorded (here a window showing a test
card), the scene picker (Screen, Screen + Cam, Camera), sources, audio, replay buffer and
stream, record/pause, the timer and level meters.*

| Screen + Cam, squircle with a white border | Screen + Cam, circle moved off the corner |
|---|---|
| ![Camera overlay as a squircle with a white border, snapped to the bottom-right corner](docs/screenshots/cam-squircle.png) | ![Camera overlay as a circle with a yellow border, dragged to a custom position](docs/screenshots/cam-circle.png) |

*Drag the camera anywhere in the preview, or snap it to a corner. It can be a circle, rounded
rectangle, square, pill or squircle, with adjustable roundness, border and shadow. Every change
is live and baked into the recording. The camera here is a virtual camera with a blank feed
(these two are from an earlier build; the overlay controls are unchanged).*

| Settings | Menu bar |
|---|---|
| ![Settings window: output folder, format, resolution, frame rate, codec, bitrate, audio and camera options](docs/screenshots/settings.png) | ![Menu bar menu: Start Recording (⇧⌘R), Pause, Show Rec Window, Settings, Reveal Last Recording, Open Recordings Folder, Quit](docs/screenshots/menu.png) |

<img src="docs/screenshots/hide.png" width="300" alt="Hide from recording in the Screen card: Notes is hidden, with a Show button and a menu to hide another app or window">

*Hide from recording: Notes stays on your screen to read from, but Rec leaves it out of the
preview, the recording and streams.*

## Reverse-engineered origin

rec-rs is an independent, clean-room-style reimplementation. It was reverse engineered from
[OBS Studio](https://obsproject.com) by studying its architecture and behavior with
[REA](https://github.com/morluto/rea) and Claude Code. It is not affiliated with or endorsed by
the OBS Project. No original OBS code or assets are included in this repository.

## Build

```sh
./scripts/build.sh          # cargo build --release, then assemble and sign dist/Rec.app
dist/rec-rs --help          # dist/rec is a short alias
```

Build output goes to `~/.cache/rec-rs-target` (`CARGO_TARGET_DIR`), never into the repo,
because the repo is synced between machines. The script signs `dist/Rec.app` with your Apple
Development identity, so the macOS privacy grants survive rebuilds. Override it with
`REC_SIGN_IDENTITY`. The build is named **Rec Dev** (`com.heyfabrika.rec.dev`), so its grants
stay apart from those of an installed release, which is signed with another certificate.

`scripts/release-macos.sh` builds the universal (Apple Silicon + Intel) app for macOS 15 and
later, signs it with a Developer ID certificate, notarizes it and packages `Rec.dmg`, plus the
zip and signed `appcast.xml` that installed copies update from (one-time credential setup is at
the top of the script). Installed copies check that feed once a day through
[Sparkle](https://sparkle-project.org) and offer to install a newer release; Rec › Check for
Updates…, also in the menu bar item's menu, checks at once.

Sparkle can't replace a copy on the disk image, or one that macOS runs from a temporary
read-only folder. macOS does that to a downloaded app that was opened where it landed and never
moved in Finder (App Translocation). Rec checks for both when it starts and offers to fix it:
it clears the download's quarantine flag on a copy already in Applications, or moves itself
there, and reopens. Until then Sparkle stays off, and Check for Updates… makes the same offer.

Tests:

```sh
cargo test                       # unit tests: pause timeline, mixer, CLI, settings, scenes
scripts/selftest.sh              # records through every pipeline and verifies each file
scripts/selftest.sh --no-screen  # skip the cases that need Screen Recording
scripts/soak.sh 1800             # 30-minute 4K60 soak with CPU/memory sampling and ffprobe checks
scripts/synccheck.py FILE        # A/V offset of a flash + beep recording
scripts/trackcheck.py SCREEN CAMERA  # frame-by-frame sync of a --separate recording's two files
scripts/levelcheck.py FILE --expect 0,-12,mute,0  # beep levels of a test-pattern recording
python3 -m doctest scripts/levelcheck.py           # the level checker's own tests
```

Test recordings go to `~/Movies/rec-rs-tests/`.

## Permissions (one time)

```sh
dist/rec-rs permissions --request
```

Then enable **Rec Dev** (or **Rec**, for the installed app) under **System Settings → Privacy &
Security → Screen & System Audio Recording**. Microphone and camera are approved from the
system prompts. Requesting again, here or with the app's Request Permissions button, first clears
any earlier Screen Recording decision so that macOS asks again.

- `rec-rs` re-launches itself with responsibility disclaimed. macOS therefore asks about and
  remembers the signed **Rec** app rather than your terminal.
- If macOS asks whether Rec may "bypass the system private window picker", click **Allow**.
- `dist/rec-rs permissions` shows the current status.

## The app

```sh
open dist/Rec.app          # or: dist/rec-rs   (or: dist/rec-rs gui [--settings] [--start-recording] [--window ID])
```

The **main window** contains:

- **Live preview** of exactly what will be recorded, including the webcam overlay, edge to
  edge in the source's shape. Rec's own windows are excluded from capture. It is rendered at
  the preview's exact size in pixels (2x on Retina) with the Lanczos scaler and drawn 1:1,
  without copying frames through the CPU. Settings has a low-power option (half resolution, 15 fps),
  and nothing is drawn while the window is hidden or the screen is locked.
- **Scene**:
  - Screen.
  - Screen + Cam: the webcam as an overlay. **Drag it in the preview** to place it anywhere;
    released near a corner, it snaps there and stays in that corner when you resize it.
    Shape: circle, rounded rectangle, square, pill or squircle, with a roundness slider for
    the rounded, square and squircle shapes. Size, border (width and color), drop shadow and
    mirroring are in the sidebar and the settings window.
  - All overlay changes apply live, including while recording. They are baked into the
    recorded video by the CoreImage compositor, so there is no extra encode. The shape mask,
    border and shadow are rendered once per size and style; moving the overlay only changes a
    transform.
  - Camera: the webcam full frame.

  You can switch scenes live, also while recording. If the recording began without a camera, the
  first camera scene starts it, which takes about a second.
- **Cards** cover the picture in the stream, the recording and the preview, and turn your mic off:
  **Starting soon** with a countdown, and **Be right back** (⇧⌘B from anywhere while streaming).
  Click the card again to go back. Their words are yours to change. With **Go live behind a
  card** a stream starts with Starting soon, so nobody sees your screen before you are ready.
- **Camera adjustments** (with a camera scene), saved per camera:
  - Resolution: 720p (the default) or 1080p, the camera's closest landscape format.
  - Picture, applied by Rec: white balance in kelvin (5600 K keeps the camera's color, lower
    is cooler, higher warmer) and tint, exposure in stops, brightness, contrast, saturation,
    sharpness (below 0 softens) and noise reduction. They apply live, also while recording,
    to the preview, the file and the stream alike. At their neutral values no filter runs.
  - Lens, set on the camera itself over USB: zoom, roll, autofocus and manual focus, shown
    only for the controls a USB (UVC) camera answers for. A DJI Osmo Pocket 3 has zoom (1x to
    4x), roll and focus, but no white balance, exposure, shutter or ISO over USB.
  - Guides for the preview only, never recorded or streamed: zebras over overexposed areas
    (95% and up) and a rule-of-thirds grid.
  - Presets: Osmo studio (5600K) and a 5000K version (sharpness -1, autofocus, zebras and
    the grid on), and Reset.
- **Sources**:
  - Display.
  - Entire display, or a single window.
  - **Hide from recording**, with the entire display: pick apps or windows to leave out of the
    preview, the recording and streams while they stay on your screen, such as a script you
    read from. Changes apply live, also while recording, and reach the file within a quarter
    of a second. Hiding an app leaves out its sound too. Hiding one window keeps its app's
    other windows and its sound. Rec remembers hidden apps between launches, but hidden
    windows only until it quits, because window IDs change. A hidden app that opens during a
    recording can show for up to a quarter of a second before Rec leaves it out.
  - Camera.
  - Microphone.
  - System audio.
- **Record / Stop** (⇧⌘R from anywhere), **Pause / Resume** and the recording timer.
- **Audio mixer**: for system audio and the mic, a level meter with peak hold above a fader,
  a mute button and the level in dB.
  - The fader runs from −∞ to +24 dB, with 0 dB marked. Drag it, click the track to jump,
    scroll for fine steps, double-click for 0 dB, or click the value and type one.
  - Changes apply at once, also while recording, to every track of the file and to the replay
    buffer and streams.
  - The meters show the level after the fader. A muted source's meter turns grey and keeps
    moving, so you can see the mic still hears you.
- **Separate files**, in the Output card. With a camera scene, a recording writes the screen and
  the camera to files of their own, `NAME-screen.mov` and `NAME-camera.mov`, in sync. See
  [Separate screen and camera files](#separate-screen-and-camera-files). **Composed video too**
  keeps the usual video of the scene as well. The preview, the replay buffer and streams still
  show the scene.
- **Reveal Last** and **Open Folder**. Reveal Last selects every file of the recording.
- **Space for**, in the Output card: how long you can record before the disk is full, at the
  current settings. It counts the bitrate as set, and a quiet screen uses less.
- **Replay buffer**: keep the last 15–300 s (default 60) in memory, shown with its memory use.
  **Save Replay** or **⇧⌘S** from anywhere writes it to an MP4 in the output folder without
  stopping anything. ⇧⌘S is only taken while the buffer is on, because it is Save As in most
  apps.
- **Stream**: a switch for each of YouTube, Twitch, Kick and X, plus **Add Server** for any other
  RTMP/RTMPS server or WHIP endpoint. **Go Live** streams to every destination that's on at
  once, and **Stop Streaming** stops them all. If one can't start (a missing key, say), none
  start. Each destination's stream key is typed once and stored in the Keychain (per
  destination URL), never in the settings file or logs. While live, each destination shows its
  duration, bitrate and dropped frames, or its reconnect state and last error. The LIVE badge
  reads LIVE 2/3 when only some of them are up.

  Each platform gets the best it takes: YouTube its 4K HEVC while Twitch gets 1080p H.264 at 6
  Mb/s. Destinations that want the same quality share one encode. The card says what each gets
  and what your upload needs. **One encode for every platform**, in the settings, sends them all
  the lowest quality among them, which is less work for the Mac.

  While you are live you can turn a destination on or off without touching the others. With a
  signed-in account the card also shows how many people are watching.

  **Sign in** to YouTube, Twitch, Kick or X and Rec fetches the stream key by itself, and sets the title
  you type at the top of the card, also while you are live. For YouTube, Rec makes the broadcast
  (public, unlisted or private) and ends it when you stop. If Rec or the Mac crashes, the next Go
  Live goes on in the same broadcast, so its viewers stay. See [Accounts](#accounts).

  **Chat** in the toolbar (⌘J) shows the chats in a window of their own. See
  [Chat](#chat).

  With an X account signed in, Go Live also starts the broadcast on X, announced in a post
  unless you turn that off, and Stop Streaming ends it. Without one, X needs a source: make one in [Live Studio](https://x.com/i/live-studio) and copy its key, and
  its server URL if that differs from the one Rec fills in. (Sources from before November 2026
  have another server.) X shows the stream once you also press Go Live there. It takes H.264 up to
  40 Mb/s and at most 128 kb/s of audio, so Rec keeps to that.

  **Record when I go live** starts a recording with the stream, and Stop Streaming saves it.

  The replay buffer and the stream run with or without a recording. Starting or stopping a
  recording, or closing the window, doesn't interrupt them: the capture keeps running for them
  and short gaps while the app swaps capture sessions are bridged (the last frame repeats,
  silence fills the audio).

The **settings window** (⌘, or the Settings… button) covers:

- Output folder and container (`.mov` or `.mp4`), and the files a recording writes: one video of
  the scene, the screen and the camera separately, or both.
- **New file**: one file, or a new one every 30 minutes, hour, 2 hours or 4 hours. See
  [Long recordings and streams](#long-recordings-and-streams).
- Resolution: 720p, 1080p, 1440p, 4K or native. The frame always has the shape of the display
  or window (4K of a 16:10 display is 3456x2160): no black bars, nothing cropped.
- Frame rate, codec (auto, H.264, HEVC, ProRes) and bitrate.
- Cursor and click highlighting.
- Audio devices and track layout. Levels are set with the faders in the main window.
- Camera device and resolution (720p or 1080p), plus the overlay: shape, roundness, size,
  border, shadow, corner presets and mirroring.
- Live encode for the replay buffer and streams: resolution, video bitrate, CBR, keyframe
  interval and audio bitrate (locked while streaming).

Settings persist in `~/Library/Application Support/rec-rs/settings.json`.

Rec is a regular app with a Dock icon and an app menu (Settings… ⌘,, Hide ⌘H, Quit ⌘Q, Window ▸
Minimize, Close, Show Rec Window). Closing the main window keeps Rec running, in the Dock and the
menu bar, and stops the preview. Clicking the Dock icon brings the window back. Quitting from
the Dock, the menu or a logout finalizes a running recording first.

The **menu bar item** shows a red dot and the elapsed time while recording. Its menu has
Start/Stop, Pause/Resume, Save Replay, Go Live/Stop Streaming, Show Window, Settings, Reveal
Last, Open Folder and Quit. While streaming without recording it shows LIVE.

You can also control a running recording, from the app or the CLI, from any shell:

```sh
rec-rs pause      # SIGUSR1
rec-rs resume     # SIGUSR2
rec-rs stop       # finalizes, prints the file
rec-rs save-replay  # SIGINFO: write the replay buffer to an MP4
```

Quitting the app or sending it SIGTERM mid-recording finalizes the file first.

⇧⌘R is registered system-wide while Rec runs. A browser's hard reload therefore won't see it
until Rec quits. If another app already owns the shortcut, the UI says so.

## Command line

```sh
# the canonical example
rec-rs record --display 1 --mic default --system-audio --cam --out file.mp4 --duration 10

# 4K60 HEVC, screen + webcam, Ctrl-C (or `rec-rs stop`) to finish
rec-rs record -r 4k --cam

# one window at native resolution, camera-only scene, ProRes
rec-rs record --window "Safari" -r native --codec prores

# the whole screen without your notes, which stay on your screen to read from
rec-rs record --hide-app com.apple.Notes
rec-rs record --scene cam -o talking-head.mov

# screen and webcam as two files in sync: talk-screen.mov and talk-camera.mov
rec-rs record --cam --separate -o talk.mov
rec-rs record --cam --separate --composed -o talk.mov   # and talk.mov, the composed video
```

The default output is `~/Movies/rec-YYYY-MM-DD-HHMMSS.mov`. A live status line shows the
recorded time, frame counts and peak levels. `--duration` is exact: it is counted in output
frames, and pauses don't count.

| Option | Default | Notes |
|---|---|---|
| `-o, --out, --output` | `~/Movies/rec-….mov` | `.mov` or `.mp4`. |
| `-d, --display N` | `1` | Display number from `rec-rs devices` (1 = main). |
| `--window W` | | Window ID or app/title substring. |
| `--region X,Y,W,H` | | Crop a display region (points from top-left). |
| `--hide-app APP` | | Leave an app out of the recording while it stays on screen: bundle ID or name (`rec-rs devices` lists them). Rec leaves out its sound too. Repeat for more apps. |
| `--hide-window W` | | Leave one window out: window ID or app/title substring. Its app's other windows and sound stay in. Repeat for more windows. |
| `-r, --resolution` | `1080p` | `720p`, `1080p`, `1440p`, `4k`, `native`, `WxH`: the largest frame with the display's (or window's) shape that fits that size, e.g. 1670x1080 for a 4112x2658 display. Never black bars, never cropped, never upscaled. |
| `-f, --fps` | `60` | 24, 25, 30, 50, 60, 120. |
| `--codec` | auto | `h264` up to 1080p, `hevc` above, `prores` (422, `.mov`). |
| `--bitrate` | auto | Mb/s. About 20 for 1080p60 H.264, about 50 for 4K60 HEVC. |
| `--system-audio` / `--no-system-audio` | on | |
| `--mic DEVICE` / `--no-mic` | `default` | Unique ID or name substring. |
| `-w, --cam, --webcam [DEVICE]` | off | `default` or ID or name. Turns on the Screen + Cam scene. |
| `--scene` | `screen-cam` with a camera, else `screen` | `screen`, `screen-cam`, `cam`. |
| `--cam-resolution` | `720p` | `720p` or `1080p`: the camera's closest landscape format at 30 fps. |
| `--cam-adjust KEY=VALUE,...` | neutral | Adjust the camera picture: `temperature` (kelvin; 5600 keeps the color, lower is cooler), `tint` (−100 green to 100 magenta), `exposure` (stops, −2 to 2), `brightness`, `contrast`, `saturation` (−100 to 100), `sharpness` (−2 soft to 2 sharp), `noise` (noise reduction, 0 to 2). |
| `--pip-size`, `--pip-corner`, `--pip-shape`, `--no-mirror` | `0.22`, bottom-right, rounded | Shape: `circle`, `rounded`, `square`, `pill`, `squircle` (or `rect`). |
| `--pip-pos X,Y` | | Center the overlay anywhere, as fractions of the frame from the top-left (overrides `--pip-corner`). |
| `--pip-roundness`, `--pip-border`, `--pip-border-color`, `--pip-shadow` | `0.2`, `0`, `ffffff`, off | Roundness 0–1; border width in pixels at 1080p; hex color; soft drop shadow. |
| `--audio-tracks` | `both` | `both` = mix plus system and mic stems; `mix`; `stems`. |
| `--system-gain`, `--mic-gain` | `0` | Level in dB on every track and the stream. −60 or lower is silence, and +24 is the top. |
| `--system-audio-offset-ms`, `--mic-offset-ms` | output latency, `0` | Sync offsets. System audio is shifted by the output device's latency by default (see Output format). |
| `--no-cursor`, `--clicks` | cursor shown | |
| `-t, --duration` | | Seconds of output. |
| `--mic-backend` | `sck` | `sck` (ScreenCaptureKit) or `avcapture`. |
| `--separate` | off | Write the screen and the camera to two files in sync instead of one composed video: `NAME-screen.mov` and `NAME-camera.mov` next to `-o NAME.mov`. Turns the webcam on. See [Separate screen and camera files](#separate-screen-and-camera-files). |
| `--composed` | | With `--separate`: also write the composed video (the scene) to `NAME.mov`. |
| `--test-pattern [--noise]` | | Synthetic source: the frame flashes white and the "system audio" beeps once a second, for self-tests and sync checks. Each frame also carries its capture time as a row of black and white blocks. |
| `--test-camera[=letterbox]` | | A generated camera instead of the webcam (no Camera permission needed): 1280x720 at 30 fps, flashing white with the test pattern and carrying the same time code. `letterbox` sends a 720x1280 frame with a 16:9 picture and black bars, like a DJI Osmo Pocket 3 on a portrait format. |
| `--replay SECS` | off | Keep the last 15–300 s of the live encode in memory; `rec-rs save-replay` writes them to an MP4 next to the output. |
| `--stream DEST` | | Stream to `youtube`, `twitch`, `kick`, `x`, an `rtmp://`/`rtmps://` URL or a WHIP `http(s)://` URL. Repeatable: each gets its platform's quality, and those that want the same share an encode. |
| `--split MINUTES` | off | Start a new file every so many minutes of recording: `NAME.mov`, `NAME-part2.mov` and so on, with nothing lost between them. |
| `--no-record` | | Write no file (replay buffer and/or streaming only). |
| `--live-resolution` | `1080p` | Live encode bounding size: the frame keeps its shape and is never above the capture. |
| `--one-encode` | off | Stream one encode to every destination, at the lowest of their limits. |
| `--stream-bitrate` | platform preset | Live video kb/s. By default the platform's recommendation for the size and frame rate: YouTube 2160p60 45 Mb/s H.264 or 35 HEVC (2160p30 35/25, 1440p 24/16, 1080p 12/10); Twitch at most 6 Mb/s and 1080p; Kick at most 8 Mb/s and 1080p; X H.264 up to 40 Mb/s; others like YouTube.  |
| `--stream-codec` | `auto` | `auto` (HEVC when every destination is YouTube), `h264` or `hevc` (HEVC Main10 over enhanced RTMP or WHIP H.265; a server that refuses it gets H.264). |
| `--keyframe` | `2` | Live keyframe interval in seconds (0.5–4). |
| `--vbr` | CBR | Average bitrate instead of constant. |
| `--audio-bitrate` | `192` | Live AAC/Opus kb/s, at most 128 when X is among the destinations. |

Other commands:

- `rec-rs devices` lists displays, windows, cameras and mics.
- `rec-rs camera-controls [DEVICE] [--set zoom=200]` lists a USB camera's hardware controls
  (zoom, roll, autofocus, focus) with their ranges, or sets them.
- `rec-rs probe FILE` checks a file with AVFoundation, QuickTime's engine, and decodes every
  sample.
- `rec-rs permissions [--request]` shows or requests the privacy grants.
- `rec-rs stop`, `rec-rs pause` and `rec-rs resume` control a running recording.
- `rec-rs save-replay` saves the replay buffer of the running recorder (CLI or app).
- `rec-rs stream-key DEST [--delete]` stores a stream key in the Keychain (read from the
  terminal with echo off). `REC_STREAM_KEY` overrides it for one run. The app reads and writes
  the same keys.

### Replay buffer and streaming

```sh
rec-rs stream-key youtube                         # once per destination; key goes to the Keychain
rec-rs record --stream youtube --replay 60        # record, stream and keep a replay buffer
rec-rs record --stream youtube --stream twitch --stream kick   # three platforms at once
rec-rs record --no-record --stream rtmp://localhost/live --stream http://localhost:8889/live/whip
```

- **One encode per quality.** Every composited frame goes through a real-time VideoToolbox session,
  together with its own audio mix (AAC; Opus for WHIP). Streams that want the same quality share
  one, the replay buffer uses the best, and they keep running while a recording is paused.
  - Video is H.264 High or HEVC Main10, with no B-frames, a keyframe every 2 s, and CBR or
    average bitrate. The bitstream carries BT.709 limited-range tags.
  - A live size smaller than the capture (record 4K, stream 1080p) is scaled with the same
    Lanczos scaler.
  - HEVC goes out as enhanced RTMP (`hvc1`), as YouTube accepts, or as WHIP H.265. If any
    destination can't take HEVC, the encode switches to H.264.
- **Replay buffer.** Packets are kept from a keyframe, trimmed a GOP at a time. A saved clip
  passes the video through and re-encodes the audio from the decoded AAC, so QuickTime and
  ffmpeg agree on its sync. 60 s at 6 Mb/s uses about 45 MB.
- **RTMP/RTMPS.** Handshake, AMF0 connect/publish, FLV tags, TLS for `rtmps://`. When the
  network falls behind, video is dropped a GOP at a time (queue over 3 s). Reconnects with
  backoff (1 s up to 30 s).
- **WHIP.** SDP offer POSTed with the key as a Bearer token, ICE/DTLS/SRTP on one UDP socket,
  H.264 + Opus. Packets are sent at their capture time and the session starts with audio and
  video aligned, so servers that time tracks by arrival (like MediaMTX) stay in sync. The
  session is DELETEd on stop; a server silent for 5 s triggers a reconnect.
- **Tested** against a local MediaMTX (`brew install mediamtx`), RTMP, RTMPS and WHIP at
  once from one encode: A/V offset in the server's own recordings −0.5 ms (RTMP) and within
  −13 ms (WHIP, of which 6.5 ms is the Opus pre-skip MediaMTX writes into its MP4). Restarting
  the server reconnects within a few seconds. In the app, one Go Live streams to two RTMP paths
  and a WHIP endpoint at once and keeps all three across a window close and a recording.
  `scripts/selftest.sh` runs these checks when `mediamtx` is installed. YouTube, Twitch,
  Kick and X use the same RTMPS path but were not streamed to in testing.

### Accounts

Signing in goes through an app registered with each platform. A build can carry the registrations
(`REC_TWITCH_CLIENT_ID`, `REC_GOOGLE_CLIENT_ID` and `REC_GOOGLE_CLIENT_SECRET` in its
environment). Otherwise you make your own, once, and paste it in Settings under Accounts:

- **Twitch.** [Register an app](https://dev.twitch.tv/console/apps/create) with `http://localhost`
  as its redirect URL and Public as its client type. Rec needs its client ID. It asks to read and
  send chat, read the stream key and set the title.
- **YouTube.** In the [Google Cloud console](https://console.cloud.google.com/apis/credentials),
  make a project, turn on the YouTube Data API v3 and create an OAuth client of the type Desktop
  app. Rec needs its ID and secret. While the project's status is Testing, add yourself as a test
  user, and Google ends the sign-in after 7 days. Set the status to In production to keep it. For
  your own use that needs no review, and Google shows a warning page that you can pass.

- **X.** In the [X developer console](https://console.x.com), make an app of the type Native App
  with read and write permission and `http://127.0.0.1:43117/callback` as its callback URL. Rec
  needs its client ID, and its bearer token if you want X chat. X charges the app's owner for API
  use, though not for chat messages, and it may have to approve the app for its Livestream API first.
  Streaming with a key from Live Studio needs none of this.
- **Kick.** In your [Kick settings](https://kick.com/settings/developer) under Developer, which wants
  two-factor authentication on, make an app with `http://localhost:43118/callback` as its redirect
  URL. Turn on webhooks and paste the address that **Copy Webhook URL** in Rec's settings gives you.
  Rec needs the app's client ID and secret.

Rec keeps the registrations and the sign-ins in the Keychain. It renews them as they expire, and
signing out also cancels them with the platform. Live streaming has to be on for your YouTube
channel, which can take a day the first time.

### Chat

The chat window has the YouTube, Twitch, Kick and X chats of the accounts you signed in to, in one list. A
mark shows where each message comes from, with badges for moderators, members and VIPs, amounts
for Super Chats, cheers and Kicks, and lines for new members, subs and raids. Messages that a moderator
removes are struck out. Type a reply and press Return to send it to all of them, or pick one.

- **Viewers don't see it.** Like every Rec window it is left out of display recordings and
  streams. That also fits Twitch's rules, which allow combining chats for your own use but not
  showing the combination on a Twitch stream.
- It floats over other apps, full-screen ones included, unless you turn **On top** off.
- **YouTube's daily limit.** Google gives a project 10,000 units a day, and a chat connection
  costs 5 units about every 10 seconds, which would last about 5.5 hours. Rec reads the chat at
  once while people write and less often while nobody does, up to 15 s apart. When 60% of the
  day's units are gone it spreads the rest over the next 6 hours. No message is lost, they only
  come later.
- **When a connection drops,** Rec connects again. YouTube's chat goes on from where it was.
  Twitch, Kick and X don't repeat what was said meanwhile, so a line in the list says so.
- **Kick's chat comes through a relay.** Kick only sends chat to a public web address, so a small
  server passes it on to your Mac. It checks that each message is from Kick and stores none. See
  [relay/README.md](relay/README.md). Kick reports people who are banned or timed out, but not single
  messages that a moderator removes, so those stay in the list.
- **Tested against stand-ins.** The sign-ins and chats follow each platform's documentation and
  are tested against `scripts/fakeapis.py`, not against real accounts yet.

### Long recordings and streams

A recording or a stream of many hours has to survive what happens on a Mac meanwhile.

- **The screen capture stops.** macOS ends a capture now and then, when a display is unplugged or
  goes to sleep for example. Rec starts it again, for as long as it takes. The file and the
  streams hold the last picture meanwhile, with silence, so nothing ends and nothing shifts. Rec
  waits for the same display to come back and never shows another one instead, unless you pick
  one. If you choose Stop Sharing in macOS's own menu, Rec saves the recording, ends the streams and
  doesn't start again by itself.
- **The recording fails.** The streams carry on.
- **The disk fills up.** Rec refuses to start with less than a minute of room, warns at 30 and 10
  minutes left, and stops while there is still 1 GB, so the file is saved.
- **The display sleeps.** Rec keeps it awake while recording or streaming.
- **A mic or camera is unplugged.** In the app, another mic takes over, in the same track. Your
  own comes back when you plug it in again. A camera's picture freezes until it is back.
- **The Mac is too busy to encode.** Each live encode runs on a thread of its own. One that falls
  behind skips stream frames, which the card counts, and never holds up the recording.
- **You're not looking at Rec.** A macOS notification with a sound says when a recording stops,
  when a stream or the screen has been down for 5 seconds, and when it is back. It also says so when you talk
  into a muted mic while live.
- **Splitting** (`--split MINUTES`, or New file in the settings) starts `NAME-part2.mov`,
  `NAME-part3.mov` and so on. No frame is lost or repeated between them, and the audio is cut on
  the exact sample, so parts placed end to end play as one.

`scripts/longrun.sh SECONDS OUTDIR` records and streams for hours with generated sources while it
stops the capture and restarts the server on a schedule, then checks the result. A 6-hour run is in
[PERFORMANCE.md](PERFORMANCE.md#6-hour-runs-2026-12-22).

## Output format

| Track | Contents |
|---|---|
| 1 video | H.264 High, HEVC Main (`hvc1`) or ProRes 422. Constant frame rate, BT.709 tagged, keyframe every 2 s. |
| 2 audio | **Mix** of system and mic: AAC-LC 48 kHz stereo, 256 kb/s. The default track, so players and uploaders use it. |
| 3 audio | System audio stem: AAC 48 kHz stereo, 256 kb/s. |
| 4 audio | Mic stem: AAC 48 kHz mono, 192 kb/s. |

- **Track grouping.** With one audio source there is a single audio track. The audio tracks
  share an alternate group with the mix as default, so QuickTime plays the mix and editors see
  every track.
- **Constant frame rate.** ScreenCaptureKit only sends a frame when pixels change. rec-rs
  writes on an exact 1/fps grid and repeats the newest frame when needed. Measured frame spacing
  is exactly 16.667 ms.
- **Single clock.** Screen, system audio, mic and webcam are all stamped on the host clock, and
  audio is never stretched. The flash/beep sync test measures 0.0 ms between video and audio in
  the file, including across pauses.
- **Levels.** Each source's fader and mute apply before anything else uses its audio, so the
  mix, the source's own track and the live encode get the same level. A change takes at most
  20 ms to complete, so moving a fader or muting doesn't click. At 0 dB a source's own track
  keeps the device's samples untouched.
- **System audio latency.** ScreenCaptureKit captures system audio when it is mixed, which is
  one output latency before you hear it. rec-rs shifts it later by the output device's latency,
  read from CoreAudio (about 27 ms on built-in speakers, more on Bluetooth), so the audio lines
  up with the picture you saw. `rec-rs devices` prints the latency.
- **Webcam sync.** Emission runs a little behind real time, so the webcam frame captured at each
  instant is the one used. Webcams deliver frames 70–120 ms late, and the lag adapts to the
  slowest source.
- **Crash-safe.** Movie fragments are written every 2 s, so a crash or power loss leaves a
  playable file up to the last fragment. A normal stop finalizes a regular movie
  (`ftyp wide mdat moov`).
- **Edge to edge.** The frame has the source's aspect ratio, so the picture fills it with no
  letterbox or pillarbox bars. A single window's transparent rounded corners are filled with
  the window's own edge color instead of encoding as black.
- **Camera.** In the app the running camera passes from the preview to the recording and
  back, so a recording starts with the exposure already settled. A camera started cold (CLI)
  is given 2 s to settle before the file starts, so it never opens on black or dark frames.
  Rec picks the camera's format itself: landscape, 30 fps, 1280x720 (or 1920x1080 when set
  to 1080p) when the camera has it.
  Some cameras still send black bars around the picture (a DJI Osmo Pocket 3 can put its
  16:9 picture in a portrait frame). Rec checks for bars twice a second and crops them once
  they hold for 1.5 s, so the overlay has the picture's shape. Dark scenes don't count as
  bars.
- **Audio quality.** System audio and the mic are captured at 48 kHz; a device at another rate
  (44.1 kHz USB, 16/24 kHz Bluetooth) is resampled with a windowed-sinc filter that is
  continuous across buffers. The mix runs through a limiter that keeps it under −1 dBFS
  instead of clipping. Measured with a sweep, tones and noise played as system audio: flat
  within 0.1 dB from 50 Hz to 20 kHz, no clicks.
- **Separate files.** See [below](#separate-screen-and-camera-files).
- **Pause.** Pauses cut whole frame slots out of the timeline. Audio is cut at the exact sample
  and shifted with the video, so there is no gap and no drift.

## Separate screen and camera files

`--separate`, or Separate files in the app, records the screen and the camera to two files at
the same time. Edit them apart later: move, resize or cut the camera in an editor.

| File | Contents |
|---|---|
| `NAME-screen.mov` | The screen at the output size, without the camera. It has every audio track the composed video would have, per `--audio-tracks`. |
| `NAME-camera.mov` | The camera's picture at the size the camera sends it, 1280x720 for most cameras, with any black bars cropped off. One audio track, the mix of system audio and the mic, or the one source that is on. |
| `NAME.mov` | The composed video of the scene, written only with `--composed` (Composed video too in the app). It is the same file a recording without `--separate` writes. |

- **In sync by construction.** One session writes all the files, on one host clock and one
  frame grid. Each frame slot goes to every file with the same timestamp. The files start on
  the same instant and have the same number of frames and the same length. A pause cuts the same
  slots from all of them. If one file's encoder can't take a frame, Rec drops that slot from all
  of them. If a file refuses a frame the others took, the recording stops with an error and
  keeps the files. Put both files at the same point on an editor's timeline and they line up.
  They also carry the same audio, so an editor that syncs clips by waveform lines them up too.
  An audio track that refuses a buffer gets that much silence before its next one, so it keeps
  its timing. The composed video does the same.
- **Measured.** The test sources draw each frame's capture time into the picture, and
  `scripts/trackcheck.py` reads it back from both files. Over a 10-minute take the screen and the
  camera were 0.000 ms apart at the start and at the end, and no frame was lost. See
  [PERFORMANCE.md](PERFORMANCE.md#separate-screen-and-camera-files-2026-11-24).
- **Audio.** The screen's file gets every track, as the composed video would, so it is a
  complete recording by itself. The camera's file gets the mix as well. It plays with sound on
  its own, and either file can be synced by waveform. Both hold the same samples, so mute one in
  the editor.
- **The camera's picture.** This is the camera's own frame, not the overlay. It has no shape,
  border or shadow, and Rec doesn't crop it to the overlay's aspect ratio. Rec does crop black
  bars off, as it does for the overlay. The file keeps the size the picture has when the
  recording starts, so the camera's 720p or 1080p setting sets it. If the crop changes
  mid-take, Rec scales the picture to fit that size. A camera started cold gets 2 s for its crop
  to settle before the files start. The picture follows the Mirror switch, like the composed
  video, and Mirror is on by default. Turn it off for an unmirrored camera file.
- **The camera's look.** The camera file gets the same software adjustments as the preview and
  the composed video: white balance and tint, exposure, brightness, contrast, saturation,
  sharpness and noise reduction, also when they change mid-take. It goes through the same
  CoreImage path, so the camera looks the same in every file. A neutral look adds no filter.
  The zebras and the grid stay in the preview and never reach a file.
- **Frame rate and codec.** Both files use the output frame rate, codec and container. Cameras
  send 30 fps, so in a 60 fps recording each camera frame shows for two frames, as in the
  composed video. The camera's file gets a bitrate for its own size. Each file has its own
  encoder session.
- **Composed video.** `--separate` writes the two files instead of it, unless `--composed` is
  on too. The preview, the replay buffer and streams still show the scene. A recording without
  `--separate` is the same as before.

## Feature comparison with OBS (macOS)

| Feature | OBS 32 | rec-rs |
|---|---|---|
| Display capture | ✅ | ✅ ScreenCaptureKit, zero-copy |
| Window capture | ✅ | ✅ |
| Region / crop | ✅ crop filter | ✅ `--region` (CLI) |
| Application capture (all windows of an app) | ✅ | ❌ |
| Scenes | ✅ unlimited, free layout, transitions | ✅ three fixed scenes (screen, screen + cam, cam) and two cards (starting soon, be right back), switchable live, cut only |
| Multiple displays/sources at once | ✅ | ❌ one screen source plus the webcam |
| System audio | ✅ | ✅ |
| Microphone | ✅ | ✅ |
| Webcam overlay | ✅ any layout | ✅ drag anywhere with corner snapping; circle, rounded, square, pill or squircle; roundness, border, shadow, mirror; live while recording |
| Separate audio tracks | ✅ up to 6 | ✅ mix plus system and mic stems |
| Per-source gain | ✅ | ✅ live faders from −∞ to +24 dB and mute, also while recording |
| Audio filters (noise suppression, compressor) | ✅ | ❌ |
| Hardware H.264 / HEVC | ✅ | ✅ |
| ProRes | ✅ | ✅ 422 |
| 10-bit / HDR | ✅ | ❌ 8-bit SDR, BT.709 |
| Constant frame rate | ✅ | ✅ exact grid |
| Crash-safe files | ✅ hybrid/fragmented MP4 | ✅ fragments every 2 s |
| Pause / resume | ✅ | ✅ sample-accurate, app and CLI; the pause is cut from the file, audio stays in sync |
| Replay buffer | ✅ | ✅ 15–300 s in memory, ⇧⌘S or `save-replay` writes an MP4 without stopping, memory use shown |
| Streaming | ✅ RTMP, WHIP, SRT, multitrack | ✅ RTMP/RTMPS (YouTube, Twitch, Kick, X, custom) and WHIP, any number at once from one encode and one Go Live, H.264 or HEVC Main10 (enhanced RTMP), platform bitrate presets up to 4K60, auto-reconnect, live status; key in the Keychain |
| Screen scaling | GPU bilinear/bicubic/Lanczos | ✅ native capture, Metal Lanczos per plane (5K→4K VMAF 100 vs 90 for ScreenCaptureKit) |
| Live preview | ✅ | ✅ |
| Level meters | ✅ | ✅ peak with hold, after the fader |
| Global hotkey | ✅ configurable | ✅ ⇧⌘R record, ⇧⌘S save replay, ⇧⌘B be right back (fixed) |
| Menu bar control | ❌ | ✅ menu bar item plus Dock app |
| Headless CLI | ❌ (obs-cli via websocket) | ✅ `rec-rs record …`, `stop`, `pause`, `resume` |
| Footprint | about 300 MB app | about 22 MB app; about 6% of one core at 4K60 screen-only, about 34% with the webcam overlay (see [PERFORMANCE.md](PERFORMANCE.md)) |
| Encoder input | frames copied back to the CPU for encoding | IOSurface passed straight to VideoToolbox |

## Known gaps

- **Scenes.** There are three fixed scenes and two cards, with no free layout editor and no
  transitions.
- **Capture sources.** There is no application capture or multi-display capture. Region capture
  is CLI-only.
- **Missing features.** There are no audio filters, and the hotkeys aren't configurable.
- **Streaming.** RTMP/RTMPS (with enhanced-RTMP HEVC) and WHIP only, with no SRT or
  multitrack. The live encode is never larger than the
  recording size, so a 4K stream needs the 4K output setting. Changing the live encode settings needs
  streaming stopped. HEVC to YouTube was tested only against a local
  server, not YouTube itself.
- **8-bit SDR only.** HDR displays are tone-mapped by ScreenCaptureKit.
- **Webcam overlay.** The overlay is burned into the composed video. To edit the camera apart,
  record with `--separate`, which writes it to a file of its own.
- **Separate files.** There is no timecode track. Line the files up at their start or by their
  audio. The camera's file runs at the output frame rate, repeating camera frames.
- **Output latency read once.** It is read when recording starts. Switching output devices
  mid-recording (to AirPods, say) leaves the old offset in place.
- **Mix track resampling.** A mic that isn't 48 kHz is resampled linearly per buffer for the mix
  track. The mic stem is converted by AVFoundation.
- **Re-confirmation prompt.** macOS periodically asks you to re-confirm screen recording for
  apps that bypass the system picker. This happens to every recorder.

## Layout

| Path | Contents |
|---|---|
| `src/main.rs` | CLI |
| `src/app/` | App: windows and UI (`ui.rs`), menu bar item and app menu, Dock quit/reopen hooks, preview scaler, theme, macOS chrome, Sparkle updates and moving into Applications (`install.rs`) |
| `src/settings.rs` | Persisted settings → record arguments |
| `src/hotkey.rs` | Global hotkey (Carbon `RegisterEventHotKey`; needs no Accessibility permission) |
| `src/record.rs` | Sessions, pacing thread, signals, `stop`/`pause`/`resume` |
| `src/writer.rs` | AVAssetWriter sink, constant-frame-rate grid, pause timeline, track layout |
| `src/screen.rs` | ScreenCaptureKit capture, displays and windows |
| `src/capture.rs` | Keeps the screen source running: starts it again when macOS stops it |
| `src/card.rs` | The cards that cover the picture |
| `src/disk.rs` | Room on the disk: time left, warnings, stopping in time |
| `src/awake.rs` | Keeps the display awake while recording or streaming |
| `src/camera.rs` | Webcam (and its format) and AVCapture mic, device lists |
| `src/look.rs` | Camera picture adjustments: white balance, exposure, color, sharpness and noise reduction in CoreImage |
| `src/uvc.rs` | USB (UVC) camera controls through IOKit: zoom, roll, focus |
| `src/bars.rs` | Black bars around a camera's picture: measuring them and deciding when to crop |
| `src/compose.rs` | CoreImage scenes and webcam overlay |
| `src/separate.rs` | Separate screen and camera files: naming, the camera file's size and picture |
| `src/mixer.rs` | Real-time audio mixer, faders (level, mute, gain ramps) |
| `src/chat/` | The chats of the signed-in platforms: Twitch EventSub, YouTube's chat stream, Kick's events through the relay, X's activity stream, the shared list |
| `src/accounts/` | YouTube, Twitch, Kick and X sign-ins: tokens, stream keys, titles, broadcasts |
| `src/live/` | Shared live encode (VideoToolbox H.264, AAC/Opus), replay buffer, RTMP/RTMPS and WHIP outputs, Keychain |
| `src/tcc.rs` | Permissions and responsibility disclaim |
| `src/probe.rs` | AVFoundation verification |
| `src/synth.rs` | Test pattern with flash + beep, the generated test camera, and the time code both draw |
| `src/scale.rs` | Native-resolution screen scaling (Metal Performance Shaders Lanczos, VideoToolbox fallback) |
| `testdata/` | Test fixtures: a DJI Osmo Pocket 3's USB configuration descriptor |
| `scripts/` | Build, self-test, soak, hours-long runs with failures (`longrun.sh`), split checks (`partscheck.py`), a stand-in for the platforms' APIs (`fakeapis.py`) and the chat check that uses it (`chatcheck.py`), a whole stream checked from the servers' side (`golivecheck.py`), sync checks (`synccheck.py` with ffmpeg, `avsync.swift` with AVFoundation), level checks (`levelcheck.py`) and quality metrics (`quality.sh`, `encquality.sh`, `testcard.swift`) |
| `relay/` | Passes Kick's chat on to Rec: a Cloudflare Worker (see [relay/README.md](relay/README.md)) |
| `site/` | Download page: SvelteKit, deployed to Vercel (see [site/README.md](site/README.md)) |
| `AGENTS.md`, `.agents/skills/` | Agent workflow, checks and skills from [michaelshimeles/skills](https://github.com/michaelshimeles/skills); `.claude/skills/` links to the same skills |
| `analysis/OBS_ARCHITECTURE.md` | OBS study |
