#!/usr/bin/env python3
"""Check a whole stream as a person would run it (REC_GUI_SELFTEST=golive),
through the servers' own recordings: each platform gets its own quality, the
cards cover the right stretch and silence the mic, a camera can join a
recording that began without one, and turning one platform off and on leaves
the other's stream unbroken.

Usage: golivecheck.py REC OUTDIR   (needs mediamtx, ffmpeg and ffprobe)
Exit status 1 if any check fails.
"""
import glob, json, os, re, signal, subprocess, sys, time

REC, OUT = sys.argv[1], os.path.abspath(sys.argv[2])
ok = True


def check(cond, msg):
    global ok
    print(("ok    " if cond else "FAIL  ") + msg)
    ok &= bool(cond)


def run(*cmd):
    return subprocess.run(cmd, capture_output=True).stdout


def probe(path):
    j = json.loads(run("ffprobe", "-v", "error", "-show_streams", "-show_format", "-of", "json", path))
    v = next(s for s in j["streams"] if s["codec_type"] == "video")
    return v, float(j["format"]["duration"]), float(j["format"]["bit_rate"])


def luma(path, crop=None):
    """Mean brightness of every frame at 10 fps."""
    vf = (f"crop={crop}," if crop else "") + "fps=10,scale=1:1:flags=area,format=gray"
    return list(run("ffmpeg", "-v", "error", "-i", path, "-map", "0:v:0", "-vf", vf, "-f", "rawvideo", "-"))


def main():
    os.makedirs(OUT + "/srv", exist_ok=True)
    with open(OUT + "/srv/m.yml", "w") as f:
        f.write("logLevel: info\nrtsp: false\nhls: false\nsrt: false\nmoq: false\nwebrtc: false\nrtmpAddress: :19350\npathDefaults:\n  record: yes\n"
                f"  recordPath: {OUT}/srv/rec/%path/%Y-%m-%d_%H-%M-%S-%f\n  recordFormat: fmp4\npaths:\n  all_others:\n")
    json.dump({"scene": "screen", "mic_enabled": False, "start_with_card": True, "soon_minutes": 1, "stream_codec": "h264", "stream_dests": [
        {"dest": "youtube", "enabled": True, "server": "rtmp://127.0.0.1:19350/youtube"},
        {"dest": "twitch", "enabled": True, "server": "rtmp://127.0.0.1:19350/twitch"}]}, open(OUT + "/settings.json", "w"))
    server = subprocess.Popen(["mediamtx", "m.yml"], cwd=OUT + "/srv", stdout=open(OUT + "/srv/log", "w"), stderr=subprocess.STDOUT)
    time.sleep(1.5)
    env = dict(os.environ, REC_GUI_SELFTEST="golive", REC_TEST_PATTERN="1", REC_TEST_CAMERA="1", REC_STREAM_KEY="k", REC_GUI_BACKGROUND="1",
               REC_OUTPUT_DIR=OUT, REC_SETTINGS=OUT + "/settings.json")
    # Rec starts itself again (see tcc.rs), so it is stopped as a group.
    app = subprocess.Popen([REC, "gui"], env=env, stdout=open(OUT + "/app.log", "w"), stderr=subprocess.STDOUT, start_new_session=True)
    try:
        app.wait(75)
    except subprocess.TimeoutExpired:
        check(False, f"the app quits (its threads are in {OUT}/hang.sample)")
        pid = run("pgrep", "-g", str(app.pid), "-f", "rec-rs").split()[-1].decode()
        run("sample", pid, "1", "-file", OUT + "/hang.sample")
        os.killpg(app.pid, signal.SIGKILL)
    finally:
        time.sleep(1)
        server.kill()
    log = open(OUT + "/app.log").read()
    steps = {m[0]: m for m in re.findall(r"selftest: ([a-z ]+) recorded=([\d.]+) encodes=(\d) streams=(\d)", log)}
    check("error=None" in log and len(steps) == 10, "every step ran without an error")
    check(steps["record"][2:] == ("2", "2"), "two platforms get two encodes")
    check(steps["on"][2:] == ("1", "1"), "the one turned off takes its encode with it")

    yt, tw = sorted(glob.glob(OUT + "/srv/rec/youtube/k/*.mp4")), sorted(glob.glob(OUT + "/srv/rec/twitch/k/*.mp4"))
    check(len(yt) == 1, f"YouTube's stream is unbroken ({len(yt)} recording(s) on the server)")
    check(len(tw) == 2, f"Twitch's stopped and came back ({len(tw)} recordings)")
    v, dur, rate = probe(yt[0])
    frames = int(run("ffprobe", "-v", "error", "-select_streams", "v", "-count_packets", "-show_entries", "stream=nb_read_packets", "-of", "csv=p=0", yt[0]))
    # A Mac busy with other encodes skips stream frames rather than stall.
    check(dur > 32 and frames > 57 * dur, f"YouTube got {frames} frames in {dur:.1f} s")
    rates = [rate / 1e6, probe(tw[0])[2] / 1e6]
    check(rates[0] > 1.5 * rates[1] and rates[1] < 7, f"YouTube at {rates[0]:.1f} Mb/s, Twitch at {rates[1]:.1f}")
    # The stream begins with the card, never with the screen.
    first = luma(yt[0])
    card = next((i for i, x in enumerate(first) if x > 75), 0) / 10
    check(5.5 < card < 8.5 and max(first[:50]) < 75, f"the stream shows the card for its first {card:.1f} s, and no frame of the screen before it")

    f = re.search(r'saved=Some\("(.*?)"\)', log).group(1)
    v, dur, _ = probe(f)
    at = {k: float(m[1]) for k, m in steps.items()}
    check(abs(dur - at["stop recording"]) < 0.3 and int(v["nb_frames"]) == round(dur * 60), f"the recording is one file of {dur:.2f} s with every frame")
    y = luma(f)
    dark = lambda a, b: all(x < 75 for x in y[int(a * 10) + 3:int(b * 10) - 2])
    bright = lambda a, b: sum(x > 75 for x in y[int(a * 10) + 3:int(b * 10) - 2]) > 0.9 * (int(b * 10) - int(a * 10) - 5)
    check(dark(0, at["uncover"]) and bright(at["uncover"], at["break"]), "the recording has the card until it is taken down")
    check(dark(at["break"], at["back"]) and bright(at["back"], dur), "and for the break")
    # The camera's overlay sits in the bottom right corner. It is another
    # picture than the screen there, so that corner changes when it joins.
    corner = "iw*0.18:ih*0.18:iw*0.79:ih*0.77"
    still = lambda t: run("ffmpeg", "-v", "error", "-ss", f"{t}", "-i", f, "-frames:v", "1", "-vf", f"crop={corner},scale=32:18,format=gray", "-f", "rawvideo", "-")
    diff = lambda a, b: sum(abs(p - q) for p, q in zip(a, b)) / max(1, len(a))
    # The pattern repeats every 64 frames, so compare the same phase. It also
    # flashes white once a second: the middle of several pairs ignores that.
    p = 64 / 60
    mid = lambda xs: sorted(xs)[len(xs) // 2]
    bases = [at["uncover"] + 0.5 + i * 0.13 for i in range(5)]
    k = round((at["camera"] + 3 - bases[0]) / p)
    before = mid([diff(still(b), still(b + p)) for b in bases])
    later = mid([diff(still(b), still(b + k * p)) for b in bases])
    check(later > 12 and later > 3 * before, f"the camera joins the running recording (its corner changes by {later:.0f}, {before:.0f} without it)")
    print("GO LIVE OK" if ok else "GO LIVE FAIL")
    sys.exit(0 if ok else 1)


main()
