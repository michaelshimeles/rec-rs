//! X live chat through the X Activity API: a subscription to the person's
//! broadcast chat, and one long response that carries its events. That
//! response is the app's, not the person's, so it needs the app's bearer
//! token.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Backoff, Badge, Kind, Message, Nudge, Objects, Sink, Status};
use crate::accounts::{Accounts, Service, http, x::api};

const ME: Service = Service::X;
const EVENTS: [&str; 2] = ["broadcast.chat", "broadcast.chat.remove"];

/// X sends an empty line about every 20 s when nothing happens.
const SILENCE: Duration = Duration::from_secs(50);

pub fn run(a: &Accounts, sink: &Sink, stop: &AtomicBool, nudge: &Nudge) {
    let mut backoff = Backoff(0);
    let mut seen = false;
    while !stop.load(Ordering::SeqCst) && a.signed_in(ME) {
        let Some(bearer) = a.bearer(ME) else {
            sink.status(ME, Status::Setup("Add your X app's bearer token in Settings to see X chat".into()));
            return;
        };
        let began = Instant::now();
        let e = match connection(a, &bearer, sink, stop, &mut seen) {
            Ok(()) => return,
            Err(e) => e,
        };
        if stop.load(Ordering::SeqCst) {
            return;
        }
        if began.elapsed() > Duration::from_secs(60) {
            backoff = Backoff(0);
        }
        sink.status(ME, Status::Down(format!("{e:#}")));
        nudge.wait(backoff.next());
    }
}

fn connection(a: &Accounts, bearer: &str, sink: &Sink, stop: &AtomicBool, seen: &mut bool) -> Result<()> {
    subscribe(a, bearer)?;
    let auth = format!("Bearer {bearer}");
    let agent = http::agent(None);
    let mut resp = agent.get(api("activity/stream")).header("Authorization", &auth).call().context("can't reach X")?;
    if resp.status().as_u16() != 200 {
        let status = resp.status().as_u16();
        let json = serde_json::from_str(&resp.body_mut().read_to_string().unwrap_or_default()).unwrap_or(Value::Null);
        bail!("X chat: {}", http::Response { status, json }.message());
    }
    if std::mem::replace(seen, true) {
        sink.add(Message::event(ME, "X chat reconnected. Messages sent in between may be missing."));
    }
    sink.status(ME, Status::On);
    // Read on another thread: a connection that died without a word would
    // otherwise be waited for forever.
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut body = resp.body_mut().as_reader();
        let mut buf = [0; 8192];
        while let Ok(n) = body.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut objects = Objects::default();
    let mut heard = Instant::now();
    loop {
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(bytes) => {
                heard = Instant::now();
                for text in objects.feed(&bytes) {
                    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                    event(sink, &v["data"]);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) if heard.elapsed() > SILENCE => bail!("X went quiet"),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("X closed the chat"),
        }
    }
}

/// Subscribe to the person's broadcast chat, once: X keeps subscriptions.
fn subscribe(a: &Accounts, bearer: &str) -> Result<()> {
    let (me, _) = a.channel(ME).context("sign in to X first")?;
    let headers = [("Authorization", format!("Bearer {bearer}"))];
    let have = http::send("GET", &api("activity/subscriptions"), &headers, None)?.ok().context("X chat")?;
    let have = have["data"].as_array().cloned().unwrap_or_default();
    for (i, kind) in EVENTS.into_iter().enumerate() {
        // One that goes to a webhook doesn't come through here.
        if have.iter().any(|s| s["event_type"] == kind && s["filter"]["user_id"] == me.as_str() && s["webhook_id"].is_null()) {
            continue;
        }
        let r = a.call(ME, "POST", &api("activity/subscriptions"), Some(&json!({"event_type": kind, "filter": {"user_id": me}, "tag": "rec"})))?;
        // Without removals the chat still works.
        if i == 0 {
            r.ok().context("X chat")?;
        }
    }
    Ok(())
}

fn event(sink: &Sink, d: &Value) {
    let p = &d["payload"];
    match d["event_type"].as_str().unwrap_or("") {
        "broadcast.chat" => sink.add(message(p)),
        "broadcast.chat.remove" => {
            let id = p["message_id"].as_str().unwrap_or("").to_string();
            sink.remove(|m| m.service == ME && m.id == id);
        }
        _ => {}
    }
}

fn message(p: &Value) -> Message {
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let who = &p["author"]["data"];
    let badges = [("is_moderator", Badge::Moderator), ("is_subscriber", Badge::Member)];
    Message {
        service: ME,
        id: text(&p["message_id"]),
        user: text(&who["username"]),
        user_id: text(&who["id"]),
        color: None,
        badges: badges.into_iter().filter(|(k, _)| p[*k] == true).map(|(_, b)| b).collect(),
        text: text(&p["message"]),
        kind: Kind::Text,
        at: SystemTime::now(),
        removed: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sample payload from X's documentation, shortened.
    #[test]
    fn messages() {
        let p = json!({"broadcast_id": "1mGPaZaAdNqJN", "message_id": "2090000000000000004", "message": "test", "is_subscriber": true, "is_moderator": false,
            "author": {"data": {"id": "1111111111111111111", "username": "ExampleUser", "name": "Example User"}}});
        let m = message(&p);
        assert_eq!((m.id.as_str(), m.user.as_str(), m.text.as_str()), ("2090000000000000004", "ExampleUser", "test"));
        assert_eq!(m.badges, [Badge::Member]);
    }

    /// Events come one per line, with empty lines in between.
    #[test]
    fn lines() {
        let mut o = Objects::default();
        assert_eq!(o.feed(b"\r\n{\"data\": {\"a\": 1}}\r\n\r\n{\"data\""), ["{\"data\": {\"a\": 1}}"]);
        assert_eq!(o.feed(b": 2}\r\n"), ["{\"data\": 2}"]);
    }
}
