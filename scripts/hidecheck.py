#!/usr/bin/env python3
"""Check a recording made by the app's hide self-test (REC_GUI_SELFTEST=hide).

The fixture (scripts/hidetest.swift) shows a magenta and a cyan window of one
app. The self-test hides the app at HIDE seconds into the recording, then shows
it again and hides only the magenta window at SWAP seconds. So:

- before HIDE, both windows are in the picture;
- from HIDE + SETTLE to SWAP, neither is;
- from SWAP + SETTLE to the end, the cyan one is and the magenta one isn't.

It prints how long each change took to reach the file. Only pixel counts are
printed, never the picture.

Usage: hidecheck.py FILE HIDE SWAP [--settle 0.5]
"""
import argparse
import subprocess
import sys

W = 320  # frames are scaled to this width; the windows stay ~60 px wide
VISIBLE = 0.5  # % of the frame a window covers when it shows (~4% at 1080p)
GONE = 0.02


def frames(path, fps):
    """(time, magenta %, cyan %) for each frame at `fps`."""
    probe = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height",
                            "-of", "csv=p=0", path], capture_output=True, text=True, check=True)
    w, h = map(int, probe.stdout.strip().split(",")[:2])
    fh = round(h * W / w / 2) * 2
    raw = subprocess.run(["ffmpeg", "-v", "error", "-i", path, "-vf", f"fps={fps},scale={W}:{fh}:flags=neighbor",
                          "-f", "rawvideo", "-pix_fmt", "rgb24", "-"], capture_output=True, check=True).stdout
    size = W * fh * 3
    out = []
    for n in range(len(raw) // size):
        f = raw[n * size:(n + 1) * size]
        mag = cyan = 0
        for i in range(0, size, 3):
            r, g, b = f[i], f[i + 1], f[i + 2]
            if b > 200:
                if r > 200 and g < 60:
                    mag += 1
                elif r < 60 and g > 200:
                    cyan += 1
        out.append((n / fps, 100 * mag / (W * fh), 100 * cyan / (W * fh)))
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("file")
    ap.add_argument("hide", type=float)
    ap.add_argument("swap", type=float)
    ap.add_argument("--settle", type=float, default=0.5)
    ap.add_argument("--fps", type=float, default=10)
    a = ap.parse_args()
    fs = frames(a.file, a.fps)
    end = fs[-1][0]
    shown = lambda m, c: m > VISIBLE and c > VISIBLE
    hidden = lambda m, c: m < GONE and c < GONE
    one = lambda m, c: m < GONE and c > VISIBLE
    phases = [
        ("both windows show before hiding", 0.5, a.hide, shown),
        ("app hidden: neither window shows", a.hide + a.settle, a.swap, hidden),
        ("window hidden: only the other one shows", a.swap + a.settle, end - 0.2, one),
    ]
    ok = True
    for name, t0, t1, want in phases:
        span = [(t, m, c) for t, m, c in fs if t0 <= t < t1]
        bad = [(t, m, c) for t, m, c in span if not want(m, c)]
        ok &= bool(span) and not bad
        worst = bad[0] if bad else None
        print(f"{'ok  ' if span and not bad else 'FAIL'} {name}: {len(span) - len(bad)}/{len(span)} frames "
              f"({t0:.1f}-{t1:.1f} s)" + (f", first bad at {worst[0]:.1f} s: magenta {worst[1]:.2f}% cyan {worst[2]:.2f}%" if worst else ""))
    for name, t0, want in [("hiding the app", a.hide, hidden), ("hiding only the window", a.swap, one)]:
        took = next((t - t0 for t, m, c in fs if t >= t0 and want(m, c)), None)
        print(f"     {name} reached the file after {took * 1000:.0f} ms" if took is not None else f"     {name} never reached the file")
        ok &= took is not None
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
