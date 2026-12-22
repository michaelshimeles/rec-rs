#!/usr/bin/env python3
"""Check an hours-long `scripts/longrun.sh` recording without reading it all
at once: every packet's time, the length of each audio track, the audio's
offset from the picture in windows spread over the file, and the recorder's
memory over time.

Usage: longcheck.py FILE SECONDS PROGRESS
Exit status 1 if any check fails.
"""
import json, os, subprocess, sys, tempfile

import synccheck as sc


def main():
    path, want, progress = sys.argv[1], float(sys.argv[2]), sys.argv[3]
    ok = True

    def check(cond, msg):
        nonlocal ok
        print(("ok    " if cond else "FAIL  ") + msg)
        ok &= bool(cond)

    j = json.loads(sc.run(["ffprobe", "-v", "error", "-show_streams", "-show_format", "-of", "json", path]))
    v = next(s for s in j["streams"] if s["codec_type"] == "video")
    num, den = map(int, v["avg_frame_rate"].split("/"))
    fps = num / den
    dur = float(v["duration"])
    print(f"{int(j['format']['size']) / 1e9:.1f} GB, {v['codec_name']} {v['width']}x{v['height']}, {v['nb_frames']} frames, {dur / 3600:.3f} h")
    check(abs(dur - want) < 0.05, f"lasts {dur:.3f} s (asked for {want:.0f})")
    check(int(v["nb_frames"]) >= 0.999 * want * fps, f"{int(v['nb_frames'])} of {round(want * fps)} frames written")
    for i, s in enumerate(x for x in j["streams"] if x["codec_type"] == "audio"):
        check(abs(float(s["duration"]) - dur) < 0.05, f"audio {i} ends {1000 * (float(s['duration']) - dur):+.1f} ms from the picture")
    # Packet times, streamed: hours of them don't fit a pipe in one go.
    p = subprocess.Popen(["ffprobe", "-v", "error", "-select_streams", "v", "-show_entries", "packet=pts_time", "-of", "csv=p=0", path],
                         stdout=subprocess.PIPE, text=True)
    last, gaps, worst = None, 0, 0.0
    for line in p.stdout:
        t = float(line.strip().rstrip(","))
        if last is not None:
            worst = max(worst, t - last)
            gaps += t - last > 1.5 / fps
        last = t
    check(gaps <= 0.0001 * want * fps, f"{gaps} gaps in the picture, the longest step is {1000 * worst:.1f} ms")
    # Sync: 6 s windows from the start to the end, copied out first.
    offsets = []
    with tempfile.TemporaryDirectory() as d:
        for k in range(13):
            # On a whole second, which is on the frame grid: a cut between
            # frames would shift the picture by part of a frame.
            at = float(int(min(k * dur / 12, dur - 8)))
            clip = os.path.join(d, f"{k}.mov")
            sc.run(["ffmpeg", "-v", "error", "-ss", f"{at:.3f}", "-i", path, "-t", "7", "-map", "0:v:0", "-map", "0:a:1",
                    "-c:v", "libx264", "-preset", "ultrafast", "-vf", "scale=320:-2", "-c:a", "pcm_s16le", clip])
            f, _ = sc.flashes(clip, fps, 0.0, None)
            b = sc.onsets(clip, 0)
            pairs = [1000 * (min(b, key=lambda x: abs(x - t)) - t) for t in f[1:] if b]
            pairs = [x for x in pairs if abs(x) < 300]
            offsets.append((at, sum(pairs) / len(pairs) if pairs else None))
    print("      audio minus picture: " + ", ".join(f"{a / 3600:.1f} h {'none' if o is None else f'{o:+.1f} ms'}" for a, o in offsets))
    got = [o for _, o in offsets if o is not None]
    check(len(got) >= 11, f"flashes and beeps found in {len(got)} of 13 places")
    check(got and max(got) - min(got) < 20, f"sync drifts {max(got) - min(got):.1f} ms at most" if got else "no sync to measure")
    rows = [r.split() for r in open(progress).read().splitlines()[1:]]
    mem = [float(r[2]) for r in rows if len(r) > 3 and float(r[2]) > 0]
    q = max(1, len(mem) // 4)
    early, late = sum(mem[q:2 * q]) / q, sum(mem[-q:]) / q
    check(late < early * 1.3 + 20, f"memory {early:.0f} MB in the second quarter, {late:.0f} MB in the last, {max(mem):.0f} MB at most")
    cpu = [float(r[1]) for r in rows if len(r) > 3]
    print(f"      cpu mean {sum(cpu) / len(cpu):.0f}% of one core")
    print("LONG RUN OK" if ok else "LONG RUN FAILED")
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
