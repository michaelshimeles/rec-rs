# Streaming to-do list

Work from top to bottom. Each part ships as its own PR.

## 1. Recordings and streams that last for hours

- [x] Restart screen capture when macOS stops it, and carry on in the same file and stream.
      Today `did_stop` in `src/screen.rs` ends the recording.
- [x] Keep the stream running when a recording fails. Today `sync_preview` in `src/app/mod.rs`
      won't start a new capture while an error is on screen, so the stream gets no new video
      until someone clicks Dismiss.
- [x] Check free disk space before recording and show the hours left. Warn when it runs low, and
      close the file before the disk fills.
- [x] Keep the display awake while recording or live. `src/record.rs` only stops the Mac from
      sleeping.
- [x] Move to another mic if the current one disconnects during a recording. `devices_changed`
      does nothing while recording.
- [x] Add an option to split a recording into parts, such as one file per hour, with no gap.
- [x] Wait as long as a big file needs to finish saving. `src/writer.rs` gives up after 60 s.
- [x] Add a "Record when I go live" switch.
- [x] Send a macOS notification when a recording or stream stops or reconnects.
- [ ] Record and stream for 6 hours with the screen, camera and mic. Check for gaps, audio sync
      and memory growth. The longest test so far is 30 minutes.
- [ ] Force each failure during a test: capture stopped, disk full, network lost, display
      unplugged, mic unplugged. The file must play and the stream must come back.

## 2. X

- [x] Add X next to YouTube, Twitch and Kick, with a field for its server URL and key.
- [x] Apply X's limits: H.264, 128 kb/s audio, at most 40 Mb/s video.
- [x] Remind the user to press Go Live in X's Live Studio too.
- [ ] Do a real test stream to X.

## 3. Sign in to YouTube and Twitch

- [x] Sign in to each from Rec, with the tokens in the Keychain.
- [x] Fetch the stream keys, so nobody has to paste them.
- [x] Set the title on both from one box.
- [ ] Do a private test stream to YouTube and a test stream to Twitch.

## 4. One chat window

- [x] Add a floating chat window that viewers can't see.
- [x] Read Twitch chat.
- [x] Read YouTube chat, with the user's own Google project at first (10,000 units a day).
- [x] Show both in one feed with a platform icon on each message, and reconnect after a drop.
- [x] Reply to one platform or both.
- [ ] Ask Google for more quota before releasing chat to everyone.

## 5. Easier to run a stream

- [x] Show viewer counts, and warn about a dropped stream or a muted mic.
- [x] Add "Starting soon" and "Be right back" scenes.
- [x] Switch to a camera scene during a recording that started without the camera.
- [x] Turn one destination on or off without stopping the others.
- [x] Give each platform its own quality, so Twitch doesn't lower YouTube's.

## 6. X with one click

- [x] Sign in to X, start and end the broadcast with Go Live and Stop Streaming, set the title.
- [x] Viewer count and chat from X, with replies.
- [ ] Try it with a real X developer app. X may have to approve the app for its Livestream API.

## Later

- [ ] Kick chat. It needs a small server, because Kick only sends chat to a public web address.
