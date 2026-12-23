#!/usr/bin/env python3
"""Check Rec's chat window end to end without accounts: run the app against
`fakeapis.py`, send messages on every platform, and make trouble (expired
tokens, a dropped connection, a move to another server). Every message has to
arrive once, soon, and in the right state.

Usage: chatcheck.py REC OUTDIR   (needs mediamtx on the PATH)
Exit status 1 if any check fails.
"""
import json, os, re, signal, subprocess, sys, time, urllib.request

REC, OUT = sys.argv[1], os.path.abspath(sys.argv[2])
API = "http://127.0.0.1:19377"
HERE = os.path.dirname(os.path.abspath(__file__))
sent, ok = {}, True


def check(cond, msg):
    global ok
    print(("ok    " if cond else "FAIL  ") + msg)
    ok &= bool(cond)


def control(**b):
    urllib.request.urlopen(urllib.request.Request(API + "/control", json.dumps(b).encode(), {"Content-Type": "application/json"}), timeout=5)


def say(where, user, text, mid=None, **more):
    sent[(where, text)] = time.time()
    control(chat=where, user=user, text=text, id=mid or text, **more)


def main():
    os.makedirs(OUT + "/srv", exist_ok=True)
    with open(OUT + "/srv/m.yml", "w") as f:
        f.write("logLevel: warn\nrtsp: false\nhls: false\nsrt: false\nmoq: false\nwebrtc: false\nrtmpAddress: :19350\npaths:\n  all_others:\n")
    json.dump({"scene": "screen", "mic_enabled": False, "stream_title": "Chat test", "stream_dests": [
        {"dest": "youtube", "enabled": True, "server": "rtmp://127.0.0.1:19350/live2"},
        {"dest": "twitch", "enabled": True, "server": "rtmp://127.0.0.1:19350/app"},
        {"dest": "kick", "enabled": True, "server": "rtmp://127.0.0.1:19350/kick"},
        {"dest": "x", "enabled": True, "server": "rtmp://127.0.0.1:19350/x"}]}, open(OUT + "/settings.json", "w"))
    for f in ("api.log", "secrets.json", "youtube-quota.json"):
        if os.path.exists(f"{OUT}/{f}"):
            os.remove(f"{OUT}/{f}")
    server = subprocess.Popen(["mediamtx", "m.yml"], cwd=OUT + "/srv", stdout=open(OUT + "/srv/log", "w"), stderr=subprocess.STDOUT)
    api = subprocess.Popen([sys.executable, HERE + "/fakeapis.py", "19377", OUT + "/api.log"], stderr=open(OUT + "/api.err", "w"))
    time.sleep(1.5)
    env = dict(os.environ, REC_TEST_API=API, REC_TEST_SECRETS=OUT + "/secrets.json", REC_GUI_SELFTEST="chat", REC_TEST_PATTERN="1",
               REC_GUI_BACKGROUND="1", REC_OUTPUT_DIR=OUT, REC_SETTINGS=OUT + "/settings.json")
    log = open(OUT + "/app.log", "w+")
    # Rec starts itself again (see tcc.rs), so it is stopped as a group.
    app = subprocess.Popen([REC, "gui"], env=env, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
    read = lambda: open(OUT + "/app.log").read()

    def until(text, secs):
        end = time.time() + secs
        while time.time() < end:
            if text in read():
                return True
            time.sleep(0.1)
        return False

    try:
        check(until("chat on at", 40), "the four chats connect after signing in and going live")
        say("twitch", "Ann", "hi from twitch", badges=["moderator", "subscriber"], color="#0000FF")
        say("youtube", "Bob", "hi from youtube", badges=["member"])
        say("twitch", "Kenji", "こんにちは 你好 안녕 مرحبا 🎉")
        say("youtube", "Cleo", "take my money", type="superChatEvent", extra={"superChatDetails": {"amountDisplayString": "$5.00", "userComment": "take my money"}})
        say("youtube", "Dan", "Welcome to the crew, Dan!", type="newSponsorEvent")
        say("x", "Xena", "hi from x", badges=["member"])
        # An emote shows its name.
        sent[("kick", "hi from kick KEKW")] = time.time()
        control(chat="kick", user="Kim", text="hi from kick [emote:37226:KEKW]", id="k1", badges=["moderator", "subscriber"], color="#FF5733")
        # Kick may send an event twice, and someone else's app may use this address.
        control(chat="kick", user="Kim", text="hi from kick [emote:37226:KEKW]", id="k1")
        control(kick="chat.message.sent", event={"broadcaster": {"user_id": 5}, "message_id": "k2", "content": "another channel", "sender": {"user_id": 5, "username": "Zoe"}})
        control(kick="kicks.gifted", event={"sender": {"user_id": 6, "username": "Kai"}, "gift": {"amount": 500, "message": "for the stream"}})
        control(kick="channel.subscription.gifts", event={"gifter": {"user_id": None, "username": None}, "giftees": [{"username": "A"}, {"username": "B"}]})
        # Twitch may deliver an event twice.
        control(chat="twitch", user="Ann", text="hi from twitch", id="hi from twitch")
        time.sleep(1)
        control(delete="twitch", id="hi from twitch")
        say("youtube", "Rude", "something rude")
        say("x", "Rude", "rude on x")
        say("kick", "Rude", "rude on kick")
        time.sleep(1)
        control(delete="youtube", id="something rude")
        control(delete="x", id="rude on x")
        control(ban="Rude")
        say("youtube", "Eve", "say it")
        until("hello from Rec", 5)
        time.sleep(1)
        # A screenshot moment for people (REC_GUI_SHOT_AT).
        control(expire=True)
        time.sleep(5)
        say("youtube", "Fay", "after the tokens expired")
        control(reconnect=True)
        time.sleep(1.5)
        say("twitch", "Gus", "after the move")
        control(drop=True)
        until("Twitch chat reconnected", 20)
        until("X chat reconnected", 20)
        until("Kick chat reconnected", 20)
        say("twitch", "Hal", "after the drop")
        say("x", "Zed", "x after the drop")
        say("kick", "Kit", "kick after the drop")
        # Nobody talks for a while, then someone does.
        time.sleep(float(os.environ.get("QUIET", "12")))
        say("youtube", "Ivy", "after a quiet spell")
        until("after a quiet spell", 20)
        say("twitch", "Jo", "goodbye")
        try:
            app.wait(15)
        except subprocess.TimeoutExpired:
            pass
    finally:
        try:
            os.killpg(app.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        api.kill()
        server.kill()
    text = read()
    at = {}
    for t, service, said in re.findall(r"selftest: \+ ([\d.]+) (\w+) (.*)", text):
        at.setdefault((service.lower(), said), []).append(float(t))
    for key, t in sent.items():
        got = at.get(key, [])
        check(len(got) == 1, f"{key[0]}: {key[1]!r} arrived {len(got)} time(s)" + (f", {got[0] - t:.1f} s after it was sent" if got else ""))
    slow = {k: at[k][0] - t for k, t in sent.items() if k in at}
    check(max((v for k, v in slow.items() if "quiet" not in k[1] and "expired" not in k[1]), default=99) < 1.0, "messages show within a second while people talk")
    check(slow.get(("youtube", "after a quiet spell"), 99) < 16, "and within 15 s after a quiet spell")
    final = [l for l in text.splitlines() if re.match(r"selftest: (Twitch|YouTube|Kick|X) ", l)]
    line = lambda part: next((l for l in final if part in l), "")
    check("removed=true" in line("hi from twitch"), "a message removed on Twitch is struck out")
    check("removed=true" in line("something rude"), "a message removed on YouTube is struck out")
    check("removed=true" in line("rude on x"), "a message removed on X is struck out")
    check("removed=true" in line("rude on kick"), "messages of someone banned on Kick are struck out")
    check("another channel" not in text, "another channel's Kick chat stays out")
    check('Paid("500 Kicks")' in line("for the stream"), "a Kicks gift shows its amount")
    check("Someone gave 2 subs" in text, "and so do gifted subs, also from someone anonymous")
    check('Paid("$5.00")' in line("take my money"), "a Super Chat shows its amount")
    check("[Moderator, Member]" in line("hi from twitch") and "[Moderator, Member]" in line("hi from kick"), "badges come through")
    check(sum("hello from Rec" in l for l in final) == 4, "a reply goes to every chat")
    check("Messages sent in between are missing" in text, "a dropped Twitch connection says that messages are missing")
    check("reconnecting" not in text.split("goodbye")[0], "the streams stay connected meanwhile")
    check("status=[On, On, On, On] error=None" in text, "every chat is on at the end")
    calls = [json.loads(l) for l in open(OUT + "/api.log")]
    check(any(c["body"].get("grant_type") == "refresh_token" and c["path"] == "google-token" for c in calls), "an expired YouTube token is renewed")
    kept = json.load(open(OUT + "/secrets.json"))
    check("rec-rs account/twitch" not in kept and "rec-rs account/youtube" in kept, "signing out leaves nothing behind, also after a sign-in that was cancelled")
    check(any(c["path"] == "twitch-id/revoke" for c in calls), "and tells Twitch")
    check(sum(c["path"] == "twitch-api/chat/messages" for c in calls) == 1, "one message sent to Twitch")
    check(sum(c["path"] == "kick-api/chat" for c in calls) == 1, "one message sent to Kick")
    asked = [e["name"] for c in calls if c["path"] == "kick-api/events/subscriptions" and c["method"] == "POST" for e in c["body"]["events"]]
    check(len(asked) == len(set(asked)) == 6, "Rec asks Kick for each kind of event once")
    check(any(c["body"].get("grant_type") == "refresh_token" and c["path"] == "kick-id/token" for c in calls), "an expired Kick token is renewed")
    live = [c["body"] for c in calls if c["path"] == "x-api/broadcasts" and c["method"] == "POST"]
    check(live == [{"source_id": "9123456789012345678", "should_not_tweet": False, "title": "Chat test"}], "X goes live once, with the title, after it has the video")
    check([c["body"] for c in calls if c["path"].endswith("/state")] == [{"state": "END"}], "and its broadcast ends with the app")
    check(any(c["body"].get("grant_type") == "refresh_token" and c["path"] == "x-api/oauth2/token" for c in calls), "an expired X token is renewed")
    print("CHAT OK" if ok else "CHAT FAIL")
    sys.exit(0 if ok else 1)


main()
