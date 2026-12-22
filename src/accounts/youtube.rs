//! YouTube: signing in through the browser, a broadcast with its title and
//! stream key, and viewers.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use super::http::{self, Response};
use super::{Accounts, Client, Service, Tokens, quota};

/// Manage broadcasts and take part in their chat.
const SCOPE: &str = "https://www.googleapis.com/auth/youtube.force-ssl";

pub fn api(path: &str) -> String {
    format!("{}/{path}", http::base("youtube", "https://www.googleapis.com/youtube/v3"))
}

fn token_url() -> String {
    http::base("google-token", "https://oauth2.googleapis.com/token")
}

/// Google's flow for desktop apps: its page sends the browser back to a
/// port Rec listens on, with a code that only works with the secret made
/// here (PKCE).
pub fn sign_in(a: &Accounts, c: &Client, attempt: u64, open: fn(&str)) -> Result<Tokens> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let redirect = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    let (verifier, state) = (http::random(48), http::random(16));
    let challenge = http::base64url(&http::sha256(verifier.as_bytes()));
    let url = format!(
        "{}?{}",
        http::base("google-auth", "https://accounts.google.com/o/oauth2/v2/auth"),
        http::query(&[
            ("client_id", &c.id),
            ("redirect_uri", &redirect),
            ("response_type", "code"),
            ("scope", SCOPE),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", &state),
            // A refresh token, also when signing in again.
            ("access_type", "offline"),
            ("prompt", "consent"),
        ])
    );
    a.waiting(Service::YouTube, attempt, &url, None);
    open(&url);
    let code = wait_for_code(&listener, &state, || a.current(Service::YouTube, attempt))?;
    let fields = [
        ("client_id", c.id.as_str()),
        ("client_secret", &c.secret),
        ("code", &code),
        ("code_verifier", &verifier),
        ("grant_type", "authorization_code"),
        ("redirect_uri", &redirect),
    ];
    let mut t = Tokens::from_json(&http::form(&token_url(), &fields)?.ok().context("Google")?, None)?;
    let headers = [("Authorization", format!("Bearer {}", t.access))];
    let me = http::send("GET", &api("channels?part=snippet&mine=true"), &headers, None)?.ok().context("YouTube")?;
    let ch = &me["items"][0];
    t.user = ch["id"].as_str().context("this Google account has no YouTube channel")?.into();
    t.name = ch["snippet"]["title"].as_str().unwrap_or("YouTube").into();
    Ok(t)
}

/// The code from the browser's visit to our port.
fn wait_for_code(listener: &TcpListener, state: &str, wanted: impl Fn() -> bool) -> Result<String> {
    listener.set_nonblocking(true)?;
    let end = Instant::now() + Duration::from_secs(600);
    loop {
        if !wanted() {
            bail!("cancelled");
        }
        if Instant::now() > end {
            bail!("nobody finished signing in to Google");
        }
        let Ok((mut c, _)) = listener.accept() else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        c.set_nonblocking(false)?;
        c.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut req = vec![];
        let mut buf = [0; 2048];
        while !req.windows(4).any(|w| w == b"\r\n\r\n") && req.len() < 16_384 {
            match c.read(&mut buf) {
                Ok(n) if n > 0 => req.extend_from_slice(&buf[..n]),
                _ => break,
            }
        }
        let answer = parse_redirect(&String::from_utf8_lossy(&req), state);
        let text = match &answer {
            Some(Ok(_)) => "Rec is signed in to YouTube. You can close this page.",
            Some(Err(_)) => "Rec isn't signed in. You can close this page and try again in Rec.",
            // The browser also asks for an icon.
            None => "",
        };
        let body = format!("<!doctype html><meta charset=utf-8><title>Rec</title><body style=\"font:17px system-ui;margin:4em auto;max-width:30em\"><p>{text}");
        let status = if answer.is_some() { "200 OK" } else { "404 Not Found" };
        let _ = write!(c, "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        if let Some(a) = answer {
            return a;
        }
    }
}

/// The code (or refusal) in the redirect's request. None for other requests
/// and for a visit that isn't from the sign-in started here.
fn parse_redirect(request: &str, state: &str) -> Option<Result<String>> {
    let target = request.lines().next()?.split(' ').nth(1)?;
    let (_, q) = target.split_once('?')?;
    let get = |k: &str| q.split('&').filter_map(|p| p.split_once('=')).find(|(n, _)| *n == k).map(|(_, v)| http::decode(v));
    if get("state")? != state {
        return None;
    }
    if let Some(e) = get("error") {
        return Some(Err(anyhow!("{}", if e == "access_denied" { "you didn't allow Rec to use YouTube".into() } else { e })));
    }
    get("code").map(Ok)
}

pub fn refresh(c: &Client, token: &str) -> Result<Response> {
    http::form(&token_url(), &[("client_id", &c.id), ("client_secret", &c.secret), ("grant_type", "refresh_token"), ("refresh_token", token)])
}

pub fn revoke(token: &str) -> Result<Response> {
    http::form(&http::base("google-revoke", "https://oauth2.googleapis.com/revoke"), &[("token", token)])
}

/// Who can watch a broadcast.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Visibility {
    #[default]
    Public,
    Unlisted,
    Private,
}

impl Visibility {
    pub const ALL: [(Visibility, &str); 3] = [(Visibility::Public, "Public"), (Visibility::Unlisted, "Unlisted"), (Visibility::Private, "Private")];

    fn id(self) -> &'static str {
        match self {
            Visibility::Public => "public",
            Visibility::Unlisted => "unlisted",
            Visibility::Private => "private",
        }
    }
}

/// A broadcast ready for its video.
#[derive(Clone, Debug, PartialEq)]
pub struct Broadcast {
    /// Also the video's ID.
    pub id: String,
    pub chat: Option<String>,
    pub url: String,
    pub key: String,
    /// The stream goes on in a broadcast from before.
    pub resumed: bool,
}

/// The ingest stream Rec makes once and uses for every broadcast.
const STREAM_TITLE: &str = "Rec";

/// YouTube titles hold 100 characters.
pub const TITLE_MAX: usize = 100;

/// The day's units are gone.
#[derive(Debug)]
pub struct OutOfUnits;

impl std::fmt::Display for OutOfUnits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let left = quota::secs_to_reset(super::now());
        write!(f, "your Google project has used up YouTube's daily limit. It starts over in {}", crate::disk::duration(left as f64))
    }
}

impl std::error::Error for OutOfUnits {}

fn check_units(r: &Response) -> Result<()> {
    if matches!(r.reason(), "quotaExceeded" | "dailyLimitExceeded") {
        quota::exhausted();
        return Err(OutOfUnits.into());
    }
    Ok(())
}

fn call(a: &Accounts, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
    quota::spend(quota::cost(method, path));
    let r = a.call(Service::YouTube, method, &api(path), body)?;
    check_units(&r)?;
    if r.reason() == "liveStreamingNotEnabled" {
        bail!("live streaming isn't on for this channel yet. Turn it on at youtube.com/features (it can take a day)");
    }
    r.ok().context("YouTube")
}

/// Make a broadcast that starts by itself when the video arrives. It
/// doesn't end by itself: YouTube would do that after a minute without
/// video, and a stream should outlive a longer network failure. `end` does.
///
/// `open` is a broadcast Rec never got to end (it crashed, say). If it is
/// still going, the stream goes on in it, so its viewers stay.
pub fn go_live(a: &Accounts, title: &str, visibility: Visibility, open: Option<&str>) -> Result<Broadcast> {
    let (stream, url, key) = ingest(a)?;
    if let Some(id) = open
        && let Some(chat) = still_open(a, id, &stream)
    {
        if !title.is_empty() {
            let _ = set_title(a, id, title);
        }
        return Ok(Broadcast { id: id.into(), chat, url, key, resumed: true });
    }
    let title: String = if title.is_empty() { "Live stream".into() } else { title.chars().take(TITLE_MAX).collect() };
    let body = json!({
        "snippet": {"title": title, "scheduledStartTime": rfc3339(super::now())},
        "status": {"privacyStatus": visibility.id(), "selfDeclaredMadeForKids": false},
        "contentDetails": {"enableAutoStart": true, "enableAutoStop": false, "enableDvr": true},
    });
    let b = call(a, "POST", "liveBroadcasts?part=snippet,status,contentDetails", Some(&body))?;
    let id = b["id"].as_str().context("YouTube made no broadcast")?.to_string();
    let bound = call(a, "POST", &format!("liveBroadcasts/bind?id={id}&part=id,snippet&streamId={stream}"), None);
    if let Err(e) = bound {
        // Don't leave an empty broadcast on the channel.
        let _ = discard(a, &id);
        return Err(e);
    }
    Ok(Broadcast { chat: b["snippet"]["liveChatId"].as_str().map(str::to_string), id, url, key, resumed: false })
}

/// Whether broadcast `id` still takes video from our stream; then, its chat.
fn still_open(a: &Accounts, id: &str, stream: &str) -> Option<Option<String>> {
    let b = call(a, "GET", &format!("liveBroadcasts?part=snippet,status,contentDetails&id={id}"), None).ok()?;
    let b = &b["items"][0];
    let going = matches!(b["status"]["lifeCycleStatus"].as_str(), Some("ready" | "testing" | "testStarting" | "liveStarting" | "live"));
    (going && b["contentDetails"]["boundStreamId"] == stream).then(|| b["snippet"]["liveChatId"].as_str().map(str::to_string))
}

/// Remove a broadcast that never got its video.
pub fn discard(a: &Accounts, id: &str) -> Result<()> {
    call(a, "DELETE", &format!("liveBroadcasts?id={id}"), None).map(drop)
}

/// End a broadcast.
pub fn end(a: &Accounts, id: &str) -> Result<()> {
    call(a, "POST", &format!("liveBroadcasts/transition?broadcastStatus=complete&id={id}&part=id"), None).map(drop)
}

/// Rec's ingest stream: (ID, RTMPS URL, key).
fn ingest(a: &Accounts) -> Result<(String, String, String)> {
    let list = call(a, "GET", "liveStreams?part=id,snippet,cdn,contentDetails&mine=true&maxResults=50", None)?;
    let ours = |s: &&Value| s["snippet"]["title"] == STREAM_TITLE && s["contentDetails"]["isReusable"] != false && s["cdn"]["ingestionType"] == "rtmp";
    let found = list["items"].as_array().and_then(|l| l.iter().find(ours)).cloned();
    let s = match found {
        Some(s) => s,
        None => {
            let body = json!({
                "snippet": {"title": STREAM_TITLE},
                "cdn": {"ingestionType": "rtmp", "resolution": "variable", "frameRate": "variable"},
                "contentDetails": {"isReusable": true},
            });
            call(a, "POST", "liveStreams?part=snippet,cdn,contentDetails", Some(&body))?
        }
    };
    let info = &s["cdn"]["ingestionInfo"];
    let get = |v: &Value| v.as_str().map(str::to_string);
    let url = get(&info["rtmpsIngestionAddress"]).or_else(|| get(&info["ingestionAddress"])).context("YouTube sent no server")?;
    Ok((get(&s["id"]).context("YouTube sent no stream")?, url, get(&info["streamName"]).context("YouTube sent no stream key")?))
}

/// Change the running broadcast's title. YouTube wants the start time back.
pub fn set_title(a: &Accounts, id: &str, title: &str) -> Result<()> {
    let b = call(a, "GET", &format!("liveBroadcasts?part=snippet&id={id}"), None)?;
    let start = b["items"][0]["snippet"]["scheduledStartTime"].clone();
    let title: String = title.chars().take(TITLE_MAX).collect();
    let body = json!({"id": id, "snippet": {"title": title, "scheduledStartTime": start}});
    call(a, "PUT", "liveBroadcasts?part=snippet", Some(&body)).map(drop)
}

/// People watching, or None while YouTube doesn't show the stream yet.
pub fn viewers(a: &Accounts, id: &str) -> Result<Option<u64>> {
    let v = call(a, "GET", &format!("videos?part=liveStreamingDetails&id={id}"), None)?;
    let n = &v["items"][0]["liveStreamingDetails"]["concurrentViewers"];
    Ok(n.as_u64().or_else(|| n.as_str().and_then(|s| s.parse().ok())))
}

/// The chat of a broadcast that is live on the channel, whoever made it.
pub fn live_chat(a: &Accounts) -> Result<Option<String>> {
    let b = call(a, "GET", "liveBroadcasts?part=snippet&broadcastStatus=active&broadcastType=all", None)?;
    Ok(b["items"][0]["snippet"]["liveChatId"].as_str().map(str::to_string))
}

/// Open a response that keeps growing (the chat).
pub fn stream(a: &Accounts, url: &str) -> Result<ureq::http::Response<ureq::Body>> {
    quota::spend(quota::cost("GET", "liveChat/messages/stream"));
    let mut token = a.token(Service::YouTube, None)?;
    for last in [false, true] {
        // YouTube ends it after about 10 s, and says 30 at most.
        let agent = http::agent(Some(Duration::from_secs(45)));
        let mut r = agent.get(url).header("Authorization", &format!("Bearer {token}")).call().context("can't reach YouTube")?;
        let status = r.status().as_u16();
        if status == 200 {
            return Ok(r);
        }
        if status == 401 && !last {
            token = a.token(Service::YouTube, Some(&token))?;
            continue;
        }
        let json: Value = serde_json::from_str(&r.body_mut().read_to_string().unwrap_or_default()).unwrap_or(Value::Null);
        // Streamed errors come in an array.
        let r = Response { status, json: if json.is_array() { json[0].clone() } else { json } };
        check_units(&r)?;
        bail!("YouTube chat: {}", r.message());
    }
    unreachable!()
}

/// Send a chat message as the signed-in person.
pub fn say(a: &Accounts, chat: &str, text: &str) -> Result<()> {
    let body = json!({"snippet": {"liveChatId": chat, "type": "textMessageEvent", "textMessageDetails": {"messageText": text}}});
    call(a, "POST", "liveChat/messages?part=snippet", Some(&body)).map(drop)
}

/// A Unix time as `2026-12-21T19:30:00Z`.
fn rfc3339(t: u64) -> String {
    let t = t as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::gmtime_r(&t, &mut tm) };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects() {
        let ok = "GET /?state=abc&code=4%2F0AeanS&scope=x HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        assert_eq!(parse_redirect(ok, "abc").unwrap().unwrap(), "4/0AeanS");
        // Someone else's code is never taken.
        assert!(parse_redirect(ok, "other").is_none());
        assert!(parse_redirect("GET /?code=4 HTTP/1.1", "abc").is_none());
        assert!(parse_redirect("GET /favicon.ico HTTP/1.1", "abc").is_none());
        let no = parse_redirect("GET /?error=access_denied&state=abc HTTP/1.1", "abc").unwrap();
        assert!(no.unwrap_err().to_string().contains("didn't allow"));
    }

    #[test]
    fn times() {
        assert_eq!(rfc3339(1_798_000_000), "2026-12-23T04:26:40Z");
    }
}
