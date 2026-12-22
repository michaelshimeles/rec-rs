#!/usr/bin/env python3
"""Check that the parts of one `--split` recording join up with nothing lost,
repeated or shifted between them.

The recording must come from `--test-pattern` (every frame carries its
capture time, see trackcheck.py). With `--test-mic`, whose tone is locked to
the same clock, --tone-track checks the audio too: the tone's phase against
the picture's time code gives each part's audio offset to a few microseconds.

Usage: partscheck.py PART1 PART2... [--frames N] [--tone-track 2] [--tone 440] [--max-ms 0.1]
Exit status 1 if any check fails.
"""
import argparse, math, struct, sys

import trackcheck as tc


def tone_phase(path, track, hz, at, secs=0.05):
    """Phase (cycles) of the tone at time 0 of the file, measured over
    `secs` from `at`. None if the tone isn't there."""
    raw = tc.run(["ffmpeg", "-v", "error", "-ss", f"{at:.6f}", "-i", path, "-t", f"{secs + 0.02:.6f}", "-map", f"0:a:{track}",
                  "-ac", "1", "-ar", "48000", "-f", "f32le", "-"])
    s = struct.unpack(f"<{len(raw) // 4}f", raw)
    # Whole cycles, so the sums below don't leak.
    n = int(round(int(secs * hz) * 48000 / hz))
    if len(s) < n:
        return None
    a = sum(v * math.sin(2 * math.pi * hz * (at + i / 48000)) for i, v in enumerate(s[:n])) * 2 / n
    b = sum(v * math.cos(2 * math.pi * hz * (at + i / 48000)) for i, v in enumerate(s[:n])) * 2 / n
    if math.hypot(a, b) < 0.05:
        return None
    return math.atan2(b, a) / (2 * math.pi)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("parts", nargs="+")
    ap.add_argument("--frames", type=int, help="expected frames in all parts together")
    ap.add_argument("--tone-track", type=int, help="audio track with the test mic's tone")
    ap.add_argument("--tone", type=float, default=440.0)
    ap.add_argument("--max-ms", type=float, default=0.1, help="largest audio offset allowed between parts")
    a = ap.parse_args()
    ok = True

    def check(cond, msg):
        nonlocal ok
        print(("ok    " if cond else "FAIL  ") + msg)
        ok &= bool(cond)

    total, last, late, unread, first_code, base = 0, None, 0, 0, None, None
    for path in a.parts:
        v, audio = tc.streams(path)
        fps, n, dur = tc.fps_of(v), int(v["nb_frames"]), float(v["duration"])
        total += n
        print(f"{path}: {n} frames, {dur:.3f} s, {len(audio)} audio track(s)")
        check(abs(dur - n / fps) < 0.001, f"{n} frames fill its {dur:.3f} s")
        for i, s in enumerate(audio):
            d = float(s["duration"]) - dur
            check(abs(d) < 0.025, f"audio {i} ends {1000 * d:+.1f} ms from the picture")
        c, _, _ = tc.read_codes(path, v)
        step = round(tc.TIMESCALE / fps)
        unread += sum(x is None for x in c)
        if first_code is None:
            first_code = c[0]
        if last is not None:
            jump = tc.unwrap(c[0], last) if c[0] is not None else None
            check(jump == step, f"its first frame follows the last part's last one ({jump} ticks, one frame is {step})")
        prev = None
        for x in c:
            if x is not None and prev is not None:
                j = tc.unwrap(x, prev)
                if j != step:
                    late += 1
            prev = x if x is not None else prev
        last = prev
        if a.tone_track is not None:
            t0 = tc.unwrap(c[0], first_code) / tc.TIMESCALE
            got = []
            for at in (0.2, dur - 0.4):
                p = tone_phase(path, a.tone_track, a.tone, at)
                if p is None:
                    check(False, f"no {a.tone:g} Hz tone at {at:.1f} s")
                    continue
                # Phase left over once the tone's own clock is taken out.
                off = p - a.tone * t0
                if base is None:
                    base = off
                d = (off - base + 0.5) % 1 - 0.5
                got.append(1000 * d / a.tone)
            if got:
                check(max(map(abs, got)) <= a.max_ms, "audio offset from the first part: " + ", ".join(f"{g:+.4f}" for g in got) + " ms (start, end)")
    check(unread == 0, f"every frame's time code reads ({unread} don't)")
    check(late <= 0.01 * total, f"{late} of {total} slots repeat or skip a frame")
    if a.frames:
        check(total == a.frames, f"{total} frames in all (expected {a.frames})")
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
