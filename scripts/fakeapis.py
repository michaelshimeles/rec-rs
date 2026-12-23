#!/usr/bin/env python3
"""A stand-in for the YouTube, Google, Twitch, Kick and X APIs that Rec uses, and
for the relay that Kick's chat comes through (`relay/`), for self-tests without
accounts. Start Rec with REC_TEST_API=http://127.0.0.1:PORT.

It keeps to the rules that matter: PKCE is checked, access tokens expire,
Twitch's refresh tokens work once, a YouTube broadcast goes live only after
its video would have, YouTube's chat stream ends every few seconds and goes
on from the page token, and Twitch's chat needs a subscription within 10 s.

Every call is a line of JSON in LOG. Drive it with POST /control:
  {"chat": "twitch"|"youtube"|"kick"|"x", "user": "ann", "text": "hi", "id": "m1"}
  {"delete": "twitch"|"youtube"|"x", "id": "m1"}
  {"ban": "ann"}          Kick bans her
  {"kick": TYPE, "event": {}}  any other event of Kick's
  {"drop": true}          close Twitch's, Kick's and X's chat connections
  {"reconnect": true}     ask Twitch's chat client to move to a new connection
  {"expire": true}        every access token stops working
  {"revoke": "twitch"|"youtube"}  the refresh token stops working too

Usage: fakeapis.py PORT LOG
"""
import base64, hashlib, json, queue, struct, sys, threading, time, zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlencode, urlsplit

PORT, LOG = int(sys.argv[1]), sys.argv[2]
lock = threading.RLock()
log = open(LOG, "a", buffering=1)
S = {
    "n": 0, "polls": 0, "challenge": {}, "expires_in": 3600,
    "access": {"twitch": None, "youtube": None, "kick": None, "x": None}, "refresh": {"twitch": None, "youtube": None, "kick": None, "x": None},
    "kick_subs": [], "relay": [],
    "x_sources": {}, "x_broadcasts": {}, "x_subs": [], "x_lines": [], "x_open": 0,
    "title": {"twitch": "old title"}, "streams": [], "broadcasts": {}, "yt_chat": [], "sockets": [], "deleted": [],
}


def fresh(what):
    with lock:
        S["n"] += 1
        return f"{what}-{S['n']}"


def tokens(service, rotate=True):
    with lock:
        S["access"][service] = fresh(f"{service}-access")
        out = {"access_token": S["access"][service], "expires_in": S["expires_in"], "token_type": "bearer"}
        if rotate:
            S["refresh"][service] = out["refresh_token"] = fresh(f"{service}-refresh")
        return out


def yt_error(status, reason, message):
    return status, {"error": {"code": status, "message": message, "errors": [{"reason": reason, "message": message}]}}


def x_error(status, kind, detail):
    return status, {"type": kind if kind == "about:blank" else f"https://api.x.com/2/problems/{kind}", "title": "Error", "detail": detail, "status": status}


class Socket:
    """The server's end of a WebSocket."""

    def __init__(self, h):
        self.h, self.id, self.subs, self.out, self.open = h, fresh("session"), [], queue.Queue(), True

    def frame(self, op, data):
        n = len(data)
        head = bytes([0x80 | op]) + (bytes([n]) if n < 126 else bytes([126]) + struct.pack(">H", n))
        self.h.wfile.write(head + data)
        self.h.wfile.flush()

    def message(self, kind, payload, **meta):
        m = {"metadata": {"message_id": fresh("msg"), "message_type": kind, "message_timestamp": "2026-12-21T00:00:00Z", **meta}, "payload": payload}
        self.out.put(json.dumps(m))

    def session(self, **more):
        return {"session": {"id": self.id, "status": "connected", "keepalive_timeout_seconds": 10, "reconnect_url": None, **more}}

    def run(self):
        self.message("session_welcome", self.session())
        start, idle = time.time(), time.time()
        while self.open:
            try:
                text = self.out.get(timeout=0.2)
            except queue.Empty:
                if not self.subs and time.time() - start > 10:
                    self.frame(8, struct.pack(">H", 4003))
                    return
                if time.time() - idle > 5:
                    self.message("session_keepalive", {})
                    idle = time.time()
                continue
            self.frame(1, text.encode())
            idle = time.time()


class Listener(Socket):
    """The relay's end: Kick's events as they come, and an answer to pings."""

    def pings(self):
        r = self.h.rfile
        while self.open and len(head := r.read(2)) == 2:
            mask, data = r.read(4), r.read(head[1] & 127)
            if bytes(c ^ mask[i % 4] for i, c in enumerate(data)) == b"ping":
                self.out.put("pong")

    def run(self):
        threading.Thread(target=self.pings, daemon=True).start()
        while self.open:
            try:
                self.frame(1, self.out.get(timeout=0.2).encode())
            except queue.Empty:
                pass


def kick_user(name):
    return {"is_anonymous": False, "user_id": 99 if name == "TestKick" else zlib.crc32(name.encode()), "username": name}


def kick_event(kind, event):
    """Kick sends what was asked for to the relay, which passes it on."""
    if any(s["event"] == kind for s in S["kick_subs"]):
        for s in S["relay"]:
            s.out.put(json.dumps({"type": kind, "id": fresh("event"), "body": {"broadcaster": kick_user("TestKick"), **event}}))


def kick_chat(user, text, mid, color="", badges=()):
    kick_event("chat.message.sent", {"message_id": mid, "content": text, "sender": {
        **kick_user(user), "identity": {"username_color": color, "badges": [{"text": b, "type": b} for b in badges]}}})


def notify(kind, event):
    for s in list(S["sockets"]):
        if s.open and kind in s.subs:
            s.message("notification", {"subscription": {"type": kind}, "event": event}, subscription_type=kind)


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def answer(self, status, body=None, headers=()):
        data = b"" if body is None else json.dumps(body).encode()
        self.send_response(status)
        for k, v in headers:
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def handle_any(self):
        u = urlsplit(self.path)
        q = {k: v[0] for k, v in parse_qs(u.query).items()}
        raw = self.rfile.read(int(self.headers.get("Content-Length") or 0)).decode()
        if "form" in (self.headers.get("Content-Type") or ""):
            body = {k: v[0] for k, v in parse_qs(raw).items()}
        else:
            body = json.loads(raw) if raw else {}
        name = u.path.strip("/")
        if name != "control":
            log.write(json.dumps({"t": round(time.time(), 2), "method": self.command, "path": name, "query": q, "body": body}) + "\n")
        for prefix, f in (("control", self.control), ("twitch-ws", self.websocket), ("twitch-id/", self.twitch_id),
                          ("twitch-api/", self.twitch), ("kick-id/", self.kick_id), ("kick-api/", self.kick), ("relay/listen", self.relay), ("google-", self.google), ("youtube/", self.youtube), ("x-auth", self.x_auth), ("x-api/", self.x)):
            if name.startswith(prefix):
                return f(name[len(prefix):] if prefix.endswith("/") else name, q, body)
        self.answer(404, {"message": "no such path"})

    do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = handle_any

    def authorized(self, service):
        with lock:
            return S["access"][service] and self.headers.get("Authorization") == f"Bearer {S['access'][service]}"

    # ---- control

    def control(self, _, q, b):
        with lock:
            if b.get("chat") == "twitch":
                notify("channel.chat.message", {
                    "broadcaster_user_id": "42", "chatter_user_id": b["user"], "chatter_user_login": b["user"].lower(), "chatter_user_name": b["user"],
                    "message_id": b["id"], "message": {"text": b["text"], "fragments": [{"type": "text", "text": b["text"]}]},
                    "color": b.get("color", ""), "badges": [{"set_id": x, "id": "1", "info": ""} for x in b.get("badges", [])], "message_type": "text"})
            elif b.get("chat") == "youtube":
                S["yt_chat"].append({
                    "id": b["id"], "snippet": {"type": b.get("type", "textMessageEvent"), "liveChatId": "chat-1", "displayMessage": b["text"],
                                               "publishedAt": "2026-12-21T00:00:00Z", **b.get("extra", {})},
                    "authorDetails": {"channelId": b["user"], "displayName": b["user"], "isChatOwner": "owner" in b.get("badges", []),
                                      "isChatModerator": "moderator" in b.get("badges", []), "isChatSponsor": "member" in b.get("badges", [])}})
            elif b.get("chat") == "kick":
                kick_chat(b["user"], b["text"], b["id"], b.get("color", ""), b.get("badges", []))
            elif b.get("ban"):
                kick_event("moderation.banned", {"banned_user": kick_user(b["ban"])})
            elif b.get("kick"):
                kick_event(b["kick"], b["event"])
            elif b.get("chat") == "x":
                S["x_lines"].append({"event_type": "broadcast.chat", "filter": {"user_id": "77"}, "tag": "rec", "payload": {
                    "broadcast_id": "x-live-1", "message_id": b["id"], "message": b["text"], "is_subscriber": "member" in b.get("badges", []),
                    "is_moderator": "moderator" in b.get("badges", []), "author": {"data": {"id": b["user"], "username": b["user"], "name": b["user"]}}}})
            elif b.get("delete") == "x":
                S["x_lines"].append({"event_type": "broadcast.chat.remove", "payload": {"broadcast_id": "x-live-1", "message_id": b["id"]}})
            elif b.get("delete") == "twitch":
                notify("channel.chat.message_delete", {"broadcaster_user_id": "42", "message_id": b["id"], "target_user_id": "x"})
            elif b.get("delete") == "youtube":
                S["yt_chat"].append({"id": fresh("del"), "snippet": {"type": "messageDeletedEvent", "messageDeletedDetails": {"deletedMessageId": b["id"]}}})
            elif b.get("drop"):
                S["x_open"] += 1
                for s in S["sockets"] + S["relay"]:
                    s.open = False
                    try:
                        s.h.connection.shutdown(2)
                    except OSError:
                        pass  # it had moved on already
            elif b.get("reconnect"):
                for s in S["sockets"]:
                    if s.open:
                        s.message("session_reconnect", s.session(status="reconnecting", reconnect_url=f"ws://127.0.0.1:{PORT}/twitch-ws?moved={s.id}"))
            elif b.get("expire"):
                S["access"] = {k: "expired" for k in S["access"]}
            elif b.get("revoke"):
                S["access"][b["revoke"]] = S["refresh"][b["revoke"]] = "revoked"
        self.answer(200, {})

    # ---- Twitch

    def twitch_id(self, name, q, b):
        if name == "device":
            return self.answer(200, {"device_code": "dev-1", "user_code": "ABCDWXYZ", "verification_uri": f"http://127.0.0.1:{PORT}/twitch-id/activate?device-code=ABCDWXYZ",
                                     "interval": 1, "expires_in": 1800})
        if name == "activate":
            return self.answer(200, {})
        if name == "revoke":
            return self.answer(200)
        if b.get("grant_type") == "refresh_token":
            with lock:
                if b.get("refresh_token") != S["refresh"]["twitch"]:
                    return self.answer(400, {"status": 400, "message": "Invalid refresh token"})
                return self.answer(200, tokens("twitch"))
        S["polls"] += 1
        if S["polls"] < 3:
            return self.answer(400, {"status": 400, "message": "authorization_pending"})
        if "user:read:chat" not in b.get("scopes", ""):
            return self.answer(400, {"status": 400, "message": "missing scopes"})
        self.answer(200, tokens("twitch"))

    def twitch(self, name, q, b):
        if not self.authorized("twitch") or not self.headers.get("Client-Id"):
            return self.answer(401, {"status": 401, "message": "Invalid OAuth token"})
        if name == "users":
            return self.answer(200, {"data": [{"id": "42", "login": "testchannel", "display_name": "TestChannel"}]})
        if name == "streams/key":
            return self.answer(200, {"data": [{"stream_key": "twitch-key-1"}]})
        if name == "channels" and self.command == "PATCH":
            S["title"]["twitch"] = b["title"]
            return self.answer(204)
        if name == "streams":
            return self.answer(200, {"data": [{"viewer_count": 17, "title": S["title"]["twitch"]}]})
        if name == "chat/messages":
            if "forbidden" in b["message"]:
                return self.answer(200, {"data": [{"message_id": "", "is_sent": False, "drop_reason": {"code": "msg_rejected", "message": "Your message wasn't posted"}}]})
            mid = fresh("sent")
            notify("channel.chat.message", {"chatter_user_id": "42", "chatter_user_name": "TestChannel", "message_id": mid, "message": {"text": b["message"]},
                                            "color": "#9146FF", "badges": [{"set_id": "broadcaster", "id": "1", "info": ""}]})
            return self.answer(200, {"data": [{"message_id": mid, "is_sent": True}]})
        if name == "eventsub/subscriptions":
            for s in S["sockets"]:
                if s.id == b["transport"]["session_id"] and s.open:
                    s.subs.append(b["type"])
                    return self.answer(202, {"data": [{"status": "enabled"}]})
            return self.answer(400, {"status": 400, "message": "session does not exist"})
        self.answer(404, {"status": 404, "message": "not found"})

    def upgrade(self):
        accept = base64.b64encode(hashlib.sha1((self.headers["Sec-WebSocket-Key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()).decode()
        self.send_response(101)
        for k, v in (("Upgrade", "websocket"), ("Connection", "Upgrade"), ("Sec-WebSocket-Accept", accept)):
            self.send_header(k, v)
        self.end_headers()
        self.close_connection = True

    def websocket(self, _, q, b):
        self.upgrade()
        s = Socket(self)
        old = next((x for x in S["sockets"] if x.id == q.get("moved")), None)
        if old:
            s.subs = list(old.subs)
        S["sockets"].append(s)
        try:
            s.run()
        except OSError:
            pass
        s.open = False

    # ---- Kick

    def kick_id(self, name, q, b):
        if name == "authorize":
            # Kick wants the redirect to the letter, and turns 127.0.0.1 into localhost.
            if q.get("code_challenge_method") != "S256" or q.get("redirect_uri") != "http://localhost:43118/callback" or "events:subscribe" not in q["scope"]:
                return self.answer(400, {"error": "Invalid request"})
            S["challenge"]["kick-code"] = (q["code_challenge"], q["redirect_uri"])
            return self.answer(302, None, [("Location", q["redirect_uri"] + "?" + urlencode({"code": "kick-code", "state": q["state"]}))])
        if name == "revoke":
            ok = self.headers.get("Authorization") == "Basic " + base64.b64encode(b"test-app:test-secret").decode() and b.get("token")
            return self.answer(200) if ok else self.answer(400, {"error": "invalid_client"})
        if b.get("client_secret") != "test-secret":
            return self.answer(401, {"error": "invalid_client"})
        if b.get("grant_type") == "refresh_token":
            if b.get("refresh_token") != S["refresh"]["kick"]:
                return self.answer(400, {"error": "invalid_grant"})
            return self.answer(200, tokens("kick"))
        want, redirect = S["challenge"].pop(b.get("code"), (None, None))
        got = base64.urlsafe_b64encode(hashlib.sha256(b.get("code_verifier", "").encode()).digest()).decode().rstrip("=")
        if want != got or redirect != b.get("redirect_uri"):
            return self.answer(400, {"error": "invalid_grant"})
        self.answer(200, tokens("kick"))

    def kick(self, name, q, b):
        if not self.authorized("kick"):
            return self.answer(401, {"data": {}, "message": "Unauthorized"})
        if name == "users":
            return self.answer(200, {"data": [{"user_id": 99, "name": "TestKick", "email": ""}], "message": "OK"})
        if name == "channels" and self.command == "PATCH":
            S["title"]["kick"] = b["stream_title"]
            return self.answer(204)
        if name == "channels":
            stream = {"is_live": True, "viewer_count": 5, "key": "kick-key-1", "url": "rtmps://x.global-contribute.live-video.net"}
            return self.answer(200, {"data": [{"broadcaster_user_id": 99, "slug": "testkick", "stream_title": S["title"].get("kick", ""), "stream": stream}], "message": "OK"})
        if name == "events/subscriptions" and self.command == "GET":
            return self.answer(200, {"data": S["kick_subs"], "message": "OK"})
        if name == "events/subscriptions":
            if b.get("method") != "webhook":
                return self.answer(400, {"data": {}, "message": "Invalid request"})
            new = [{"id": fresh("sub"), "event": e["name"], "version": e["version"], "broadcaster_user_id": 99, "method": "webhook"} for e in b["events"]]
            S["kick_subs"] += new
            return self.answer(200, {"data": [{"name": s["event"], "version": s["version"], "subscription_id": s["id"]} for s in new], "message": "OK"})
        if name == "chat":
            if b.get("type") != "user" or b.get("broadcaster_user_id") != 99 or not 1 <= len(b.get("content", "")) <= 500:
                return self.answer(400, {"data": {}, "message": "Invalid request"})
            mid = fresh("kick-sent")
            kick_chat("TestKick", b["content"], mid, "#53FC18", ["broadcaster"])
            return self.answer(200, {"data": {"is_sent": True, "message_id": mid}, "message": "OK"})
        self.answer(404, {"data": {}, "message": "Not found"})

    def relay(self, _, q, b):
        if len(self.headers.get("Authorization") or "") != len("Bearer ") + 43:
            return self.answer(401)
        self.upgrade()
        s = Listener(self)
        S["relay"].append(s)
        try:
            s.run()
        except OSError:
            pass
        s.open = False
        S["relay"].remove(s)

    # ---- Google and YouTube

    def google(self, name, q, b):
        if name == "google-auth":
            if q.get("code_challenge_method") != "S256" or q.get("access_type") != "offline":
                return self.answer(400, {"error": "invalid_request"})
            S["challenge"]["g-code"] = (q["code_challenge"], q["redirect_uri"])
            return self.answer(302, None, [("Location", q["redirect_uri"] + "/?" + urlencode({"state": q["state"], "code": "g-code", "scope": q["scope"]}))])
        if name == "google-revoke":
            return self.answer(200, {})
        if b.get("grant_type") == "refresh_token":
            if b.get("refresh_token") != S["refresh"]["youtube"]:
                return self.answer(400, {"error": "invalid_grant", "error_description": "Token has been expired or revoked."})
            return self.answer(200, tokens("youtube", rotate=False))
        want, redirect = S["challenge"].pop(b.get("code"), (None, None))
        got = base64.urlsafe_b64encode(hashlib.sha256(b.get("code_verifier", "").encode()).digest()).decode().rstrip("=")
        if want != got or redirect != b.get("redirect_uri") or not b.get("client_secret"):
            return self.answer(400, {"error": "invalid_grant", "error_description": "Bad code or verifier."})
        self.answer(200, tokens("youtube"))

    def youtube(self, name, q, b):
        if not self.authorized("youtube"):
            return self.answer(*yt_error(401, "authError", "Invalid Credentials"))
        B = S["broadcasts"]
        if name == "channels":
            return self.answer(200, {"items": [{"id": "UC1", "snippet": {"title": "Test Channel"}}]})
        if name == "liveStreams":
            if self.command == "POST":
                b["id"] = fresh("stream")
                b["cdn"]["ingestionInfo"] = {"streamName": "yt-key-1", "ingestionAddress": "rtmp://x/live2", "rtmpsIngestionAddress": "rtmps://x:443/live2"}
                S["streams"].append(b)
                return self.answer(200, b)
            return self.answer(200, {"items": S["streams"]})
        if name == "liveBroadcasts/bind":
            B[q["id"]]["contentDetails"]["boundStreamId"] = q["streamId"]
            B[q["id"]]["bound"] = time.time()
            return self.answer(200, {"id": q["id"]})
        if name == "liveBroadcasts/transition":
            x = B.get(q["id"])
            # The video takes a moment to make it live.
            if not x or time.time() - x.get("bound", time.time()) < 4:
                return self.answer(*yt_error(403, "invalidTransition", "Invalid transition"))
            x["status"]["lifeCycleStatus"] = "complete"
            return self.answer(200, {"id": q["id"]})
        if name == "liveBroadcasts":
            if self.command == "POST":
                b["id"] = fresh("video")
                b["snippet"]["liveChatId"] = "chat-1"
                b["status"]["lifeCycleStatus"] = "ready"
                B[b["id"]] = b
                return self.answer(200, b)
            if self.command == "PUT":
                if not b["snippet"].get("scheduledStartTime"):
                    return self.answer(*yt_error(400, "scheduledStartTimeRequired", "Scheduled start time is required"))
                B[b["id"]]["snippet"].update(b["snippet"])
                return self.answer(200, B[b["id"]])
            if self.command == "DELETE":
                B.pop(q["id"], None)
                return self.answer(204)
            return self.answer(200, {"items": [B[q["id"]]] if q.get("id") in B else []})
        if name == "videos":
            return self.answer(200, {"items": [{"liveStreamingDetails": {"concurrentViewers": "25", "activeLiveChatId": "chat-1"}}]})
        if name == "liveChat/messages" and self.command == "POST":
            text = b["snippet"]["textMessageDetails"]["messageText"]
            S["yt_chat"].append({"id": fresh("sent"), "snippet": {"type": "textMessageEvent", "displayMessage": text},
                                 "authorDetails": {"channelId": "UC1", "displayName": "Test Channel", "isChatOwner": True}})
            return self.answer(200, {})
        if name == "liveChat/messages/stream":
            return self.chat_stream(int(q.get("pageToken") or 0))
        self.answer(*yt_error(404, "notFound", "not found"))

    def chat_stream(self, at):
        """A JSON array that grows for a few seconds, one response at a time."""
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()

        def chunk(text):
            data = text.encode()
            self.wfile.write(f"{len(data):x}\r\n".encode() + data + b"\r\n")
            self.wfile.flush()

        end, first = time.time() + 4, True
        while time.time() < end:
            items = S["yt_chat"][at:]
            if items or first:
                at += len(items)
                text = json.dumps({"kind": "youtube#liveChatMessageListResponse", "nextPageToken": str(at), "items": items})
                # Split in odd places, as a network does.
                text = ("[" if first else ",\n") + text
                chunk(text[:len(text) // 2])
                chunk(text[len(text) // 2:])
                first = False
            time.sleep(0.1)
        chunk("]")
        self.wfile.write(b"0\r\n\r\n")


    # ---- X

    def x_auth(self, name, q, b):
        if q.get("code_challenge_method") != "S256" or q.get("redirect_uri") != "http://127.0.0.1:43117/callback" or "offline.access" not in q["scope"]:
            return self.answer(400, {"error": "invalid_request"})
        S["challenge"]["x-code"] = (q["code_challenge"], q["redirect_uri"])
        self.answer(302, None, [("Location", q["redirect_uri"] + "?" + urlencode({"state": q["state"], "code": "x-code"}))])

    def x(self, name, q, b):
        if name == "oauth2/token":
            if b.get("grant_type") == "refresh_token":
                if b.get("refresh_token") != S["refresh"]["x"]:
                    return self.answer(400, {"error": "invalid_request", "error_description": "Value passed for the token was invalid."})
                return self.answer(200, tokens("x"))
            want, redirect = S["challenge"].pop(b.get("code"), (None, None))
            got = base64.urlsafe_b64encode(hashlib.sha256(b.get("code_verifier", "").encode()).digest()).decode().rstrip("=")
            if want != got or redirect != b.get("redirect_uri"):
                return self.answer(400, {"error": "invalid_request", "error_description": "Bad code or verifier."})
            return self.answer(200, tokens("x"))
        if name == "oauth2/revoke":
            return self.answer(200, {"revoked": True})
        # The event stream and the list of subscriptions are the app's.
        app = self.headers.get("Authorization") == "Bearer test-bearer"
        if name == "activity/stream":
            return self.x_stream() if app else self.answer(*x_error(403, "about:blank", "Forbidden"))
        if name == "activity/subscriptions" and self.command == "GET":
            return self.answer(200, {"data": S["x_subs"]}) if app else self.answer(*x_error(403, "about:blank", "Forbidden"))
        if not self.authorized("x"):
            return self.answer(*x_error(401, "about:blank", "Unauthorized"))
        if name == "users/me":
            return self.answer(200, {"data": {"id": "77", "name": "Test", "username": "testx"}})
        if name == "activity/subscriptions":
            S["x_subs"].append({"subscription_id": fresh("sub"), "event_type": b["event_type"], "filter": b["filter"]})
            return self.answer(200, {"data": {"subscription": S["x_subs"][-1]}})
        if name == "region":
            return self.answer(200, {"region": "us-west-2"})
        if name == "sources":
            if self.command == "GET":
                return self.answer(200, {"data": [{k: v for k, v in s.items() if k != "stream_key"} for s in S["x_sources"].values()]})
            if set(b) != {"name", "region"}:
                return self.answer(*x_error(400, "invalid-request", "unknown field"))
            s = {"id": "9123456789012345678", "name": b["name"], "region": b["region"], "rtmps_url": "rtmps://a.live.x.com:443/x", "stream_key": "x-key-1", "is_stream_active": False, "polls": 0}
            S["x_sources"][s["id"]] = s
            return self.answer(201, {"data": s})
        if name.startswith("sources/"):
            parts = name.split("/")
            s = S["x_sources"].get(parts[1])
            if not s:
                return self.answer(*x_error(404, "resource-not-found", "no such source"))
            if len(parts) > 2:
                return self.answer(200, {"data": {"id": s["id"], "stream_key": s["stream_key"]}})
            # X notices the video after a few seconds.
            s["polls"] += 1
            s["is_stream_active"] = s["polls"] >= 3
            return self.answer(200, {"data": {k: v for k, v in s.items() if k != "stream_key"}})
        if name == "broadcasts":
            s = S["x_sources"].get(b.get("source_id"))
            if not s:
                return self.answer(*x_error(400, "invalid-request", "The `source_id` value is not a source id."))
            if not s["is_stream_active"]:
                return self.answer(*x_error(409, "conflict", "The source isn't receiving video."))
            if not isinstance(b.get("should_not_tweet"), bool) or set(b) - {"source_id", "title", "should_not_tweet", "chat_option", "locale", "live_category_id"}:
                return self.answer(*x_error(400, "invalid-request", "bad body"))
            running = next((x for x in S["x_broadcasts"].values() if x["state"] == "RUNNING"), None)
            if running:
                return self.answer(200, {"data": running})
            x = {"id": "x-live-1", "broadcast_id": "x-live-1", "state": "RUNNING", "title": b.get("title", ""), "total_watching": "8", "share_url": "https://x.com/i/broadcasts/x-live-1"}
            S["x_broadcasts"][x["id"]] = x
            return self.answer(201, {"data": x})
        if name.startswith("broadcasts/"):
            parts = name.split("/")
            x = S["x_broadcasts"].get(parts[1])
            if not x:
                return self.answer(*x_error(404, "resource-not-found", "no such broadcast"))
            if parts[-1] == "state":
                if b != {"state": "END"} or x["state"] != "RUNNING":
                    return self.answer(*x_error(400, "invalid-request", "Only END is supported."))
                x["state"] = "ENDED"
                return self.answer(200, {"data": {"id": x["id"], "state": "ENDED"}})
            if parts[-1] == "chat":
                if not 1 <= len(b.get("text", "")) <= 140:
                    return self.answer(*x_error(400, "invalid-request", "text must be 1 to 140 characters"))
                mid = fresh("x-sent")
                S["x_lines"].append({"event_type": "broadcast.chat", "payload": {"broadcast_id": x["id"], "message_id": mid, "message": b["text"], "is_subscriber": False,
                                                                                "is_moderator": False, "author": {"data": {"id": "77", "username": "testx"}}}})
                return self.answer(200, {"data": {"timestamp": mid}})
            if self.command == "PUT":
                x.update(b)
            return self.answer(200, {"data": x})
        self.answer(*x_error(404, "resource-not-found", name))

    def x_stream(self):
        """Events one per line, an empty line now and then, until dropped."""
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()

        def chunk(data):
            self.wfile.write(f"{len(data):x}\r\n".encode() + data + b"\r\n")
            self.wfile.flush()

        mine, at, beat = S["x_open"], len(S["x_lines"]), time.time()
        chunk(b"\r\n")
        while S["x_open"] == mine:
            for line in S["x_lines"][at:]:
                data = json.dumps({"data": line}).encode() + b"\r\n"
                chunk(data[:9])
                chunk(data[9:])
                at += 1
            if time.time() - beat > 5:
                chunk(b"\r\n")
                beat = time.time()
            time.sleep(0.05)
        self.close_connection = True


class Server(ThreadingHTTPServer):
    daemon_threads = True


Server(("127.0.0.1", PORT), Handler).serve_forever()
