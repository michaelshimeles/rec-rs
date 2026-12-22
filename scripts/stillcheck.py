#!/usr/bin/env python3
"""Find where the picture of a test-pattern recording stands still. Every
frame of the pattern carries its capture time (see trackcheck.py), so a frame
that shows the same time as the one before it is a repeat. A recorder can
write every frame, drop none, and still have shown one picture for seconds.

Usage: stillcheck.py FILE [--max-frames 6] [--allow N]
--allow: this many longer stills are expected (planned capture stops).
Exit status 1 if there are more.
"""
import argparse, subprocess, sys

import trackcheck as tc


def stills(path, longer_than):
    """(frames, repeated frames, [(seconds, length in frames)] of the stills
    longer than `longer_than`). Reads the file as a stream, since hours of
    frames don't fit in memory."""
    v, _ = tc.streams(path)
    w, fps = int(v["width"]), tc.fps_of(v)
    b = max(4, w // 48)
    vf = f"crop={tc.BLOCKS * b}:{2 * b}:{b}:{b},scale={tc.BLOCKS}:1:flags=area,format=gray"
    # In software: three times as fast here as copying every frame back from
    # the hardware decoder.
    p = subprocess.Popen(["ffmpeg", "-v", "error", "-threads", "4", "-i", path, "-map", "0:v:0", "-vf", vf, "-fps_mode", "passthrough", "-f", "rawvideo", "-"],
                         stdout=subprocess.PIPE, bufsize=1 << 20)
    n = repeated = run = 0
    prev, out = None, []
    while len(raw := p.stdout.read(tc.BLOCKS)) == tc.BLOCKS:
        code = bytes(x > 128 for x in raw)
        if code == prev:
            repeated += 1
            run += 1
        else:
            if run > longer_than:
                out.append(((n - run) / fps, run))
            run = 1
        prev = code
        n += 1
    if run > longer_than:
        out.append(((n - run) / fps, run))
    return n, repeated, out, fps


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("file")
    ap.add_argument("--max-frames", type=int, default=6)
    ap.add_argument("--allow", type=int, default=0)
    a = ap.parse_args()
    n, repeated, long, fps = stills(a.file, a.max_frames)
    longest = max((r for _, r in long), default=0)
    print(f"{n} frames, {repeated} repeat the one before, {len(long)} stills over {a.max_frames} frames" + (f", the longest {longest / fps:.2f} s" if long else ""))
    for t, r in long[:20]:
        print(f"  {int(t) // 3600}:{int(t) // 60 % 60:02}:{t % 60:05.2f}  {r / fps:.2f} s")
    ok = n > 0 and len(long) <= a.allow
    print("STILLS OK" if ok else "STILLS FAIL")
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
