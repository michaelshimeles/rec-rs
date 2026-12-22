#!/usr/bin/env python3
"""Check an hours-long `scripts/longrun.sh` recording without reading it all
at once: every packet's time, the length of each audio track, the audio's
offset from the picture in windows spread over the file, and the recorder's
memory over time.

Usage: longcheck.py FILE SECONDS PROGRESS [CAPTURE_STOPS]
CAPTURE_STOPS: how often the run stopped the capture on purpose. The picture
stands still for about a second at each, and nowhere else.
Exit status 1 if any check fails.
"""
import array, json, subprocess, sys

import stillcheck
import synccheck as sc


def sync(path, fps, dur):
    """Audio minus picture, in ms, in 13 places from the start to the end.

    The audio is decoded once from the start. Cutting pieces out of an AAC
    track instead can be off by one of its frames, 21.3 ms. Seeking is exact
    for the picture, whose frames sit on a fixed grid."""
    rate, secs = 48000, 4
    p = subprocess.Popen(["ffmpeg", "-v", "error", "-i", path, "-map", "0:a:1", "-ac", "1", "-f", "f32le", "-"], stdout=subprocess.PIPE)
    out, pos = [], 0
    for k in range(13):
        at = int(min(k * dur / 12, dur - secs - 1))
        while pos < at * rate:
            b = p.stdout.read(min(4 * (at * rate - pos), 1 << 22))
            if not b:
                break
            pos += len(b) // 4
        heard = array.array("f", p.stdout.read(4 * secs * rate))
        pos += len(heard)
        beeps, last = [], -rate
        for i, v in enumerate(heard):
            if abs(v) > 0.1:
                if i - last > 0.2 * rate:
                    beeps.append(i / rate)
                last = i
        raw = sc.run(["ffmpeg", "-v", "error", "-ss", str(at), "-i", path, "-map", "0:v:0", "-t", str(secs), "-vf", "scale=32:18,format=gray",
                      "-fps_mode", "passthrough", "-f", "rawvideo", "-"])
        n = 32 * 18
        lum = [sum(raw[i:i + n]) / n for i in range(0, len(raw) - n + 1, n)]
        flashes = [i / fps for i in range(1, len(lum)) if lum[i] > 180 and lum[i - 1] < 140]
        pairs = [1000 * (min(beeps, key=lambda x: abs(x - t)) - t) for t in flashes if beeps]
        pairs = [x for x in pairs if abs(x) < 400]
        out.append((at, max(pairs, key=abs) if pairs else None))
    p.kill()
    return out


def main():
    path, want, progress = sys.argv[1], float(sys.argv[2]), sys.argv[3]
    stops = int(sys.argv[4]) if len(sys.argv) > 4 else 0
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
    _, repeated, stills, _ = stillcheck.stills(path, 12)
    worst = max((r for _, r in stills), default=0) / fps
    print(f"      {repeated} frames repeat the one before ({100 * repeated / int(v['nb_frames']):.2f}%), {len(stills)} stills over 0.2 s, {stops} capture stops")
    print("      stills: " + ", ".join(f"{t / 3600:.3f} h {r / fps:.2f} s" for t, r in stills[:40]))
    check(len(stills) <= stops and worst < 2, f"the picture stands still only when the capture stops, {worst:.2f} s at most")
    offsets = sync(path, fps, dur)
    print("      audio minus picture: " + ", ".join(f"{a / 3600:.1f} h {'none' if o is None else f'{o:+.2f} ms'}" for a, o in offsets))
    got = [o for _, o in offsets if o is not None]
    check(len(got) == len(offsets), f"flashes and beeps found in {len(got)} of {len(offsets)} places")
    check(got and max(map(abs, got)) < 5, f"audio within {max(map(abs, got)):.2f} ms of the picture throughout" if got else "no sync to measure")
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
