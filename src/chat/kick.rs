//! Kick chat. Kick posts each event to a web address, the relay's, and the
//! relay passes it on over a WebSocket.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tungstenite::Message as Frame;
use tungstenite::client::IntoClientRequest;

use super::{Backoff, Badge, Kind, Message, Nudge, Sink, Status, hex, wait_at_most};
use crate::accounts::{Accounts, Service, kick, kick::api};

const ME: Service = Service::Kick;

/// Kick has no event for a single message that a moderator removes, only for
/// people who are banned or timed out.
const EVENTS: [&str; 6] =
    ["chat.message.sent", "channel.subscription.new", "channel.subscription.renewal", "channel.subscription.gifts", "kicks.gifted", "moderation.banned"];

/// The relay answers a ping at once.
const PING: Duration = Duration::from_secs(20);
const SILENCE: Duration = Duration::from_secs(50);

pub fn run(a: &Accounts, sink: &Sink, stop: &AtomicBool, nudge: &Nudge) {
    if !kick::has_relay() {
        sink.status(ME, Status::Setup("This build of Rec can't show Kick chat: it has no relay for it".into()));
        return;
    }
    let mut backoff = Backoff(0);
    let mut seen = false;
    while !stop.load(Ordering::SeqCst) && a.signed_in(ME) {
        let began = Instant::now();
        let e = match connection(a, sink, stop, &mut seen) {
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

/// One connection to the relay. `Ok` when stopped. `seen`: an earlier one
/// was up.
fn connection(a: &Accounts, sink: &Sink, stop: &AtomicBool, seen: &mut bool) -> Result<()> {
    let me = kick::channel(a)?;
    let (url, secret) = kick::listen()?;
    let mut request = url.into_client_request()?;
    request.headers_mut().insert("Authorization", format!("Bearer {secret}").parse()?);
    let (mut ws, _) = tungstenite::connect(request).context("can't reach the relay for Kick chat")?;
    // Short, to notice a stop soon.
    wait_at_most(&ws, Duration::from_millis(500))?;
    // Listening comes first, so that nothing said after this is missed.
    subscribe(a, me)?;
    if std::mem::replace(seen, true) {
        // The relay keeps nothing.
        sink.add(Message::event(ME, "Kick chat reconnected. Messages sent in between are missing."));
    }
    sink.status(ME, Status::On);
    let (mut heard, mut asked) = (Instant::now(), Instant::now());
    loop {
        if stop.load(Ordering::SeqCst) {
            let _ = ws.close(None);
            return Ok(());
        }
        if asked.elapsed() > PING {
            ws.send(Frame::text("ping")).context("the relay for Kick chat")?;
            asked = Instant::now();
        }
        let text = match ws.read() {
            Ok(Frame::Text(t)) => t.to_string(),
            Ok(Frame::Close(_)) => bail!("the relay closed the connection"),
            Ok(_) => continue,
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                if heard.elapsed() > SILENCE {
                    bail!("the relay went quiet");
                }
                continue;
            }
            Err(e) => return Err(e).context("the relay for Kick chat"),
        };
        heard = Instant::now();
        // Not an event: the answer to a ping.
        let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
        // Any Kick app can be pointed at any address, so the relay's word
        // that Kick sent it doesn't make it this channel's.
        if v["body"]["broadcaster"]["user_id"] == me {
            event(sink, v["type"].as_str().unwrap_or(""), v["id"].as_str().unwrap_or(""), &v["body"]);
        }
    }
}

/// Ask Kick for the channel's events. It remembers, but forgets an app whose
/// address didn't answer for a day.
fn subscribe(a: &Accounts, me: u64) -> Result<()> {
    let have = a.call(ME, "GET", &api("events/subscriptions"), None)?.ok().context("Kick chat")?;
    let have = have["data"].as_array().cloned().unwrap_or_default();
    let missing: Vec<Value> = EVENTS
        .into_iter()
        .filter(|e| !have.iter().any(|s| s["event"] == *e && s["broadcaster_user_id"] == me))
        .map(|e| json!({"name": e, "version": 1}))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let r = a.call(ME, "POST", &api("events/subscriptions"), Some(&json!({"method": "webhook", "events": missing})))?.ok().context("Kick chat")?;
    // Each has its own answer. The messages are what matters; the rest is
    // extra.
    let chat = r["data"].as_array().into_iter().flatten().find(|s| s["name"] == EVENTS[0]);
    if let Some(e) = chat.and_then(|s| s["error"].as_str()).filter(|e| !e.is_empty()) {
        bail!("Kick chat: {e}");
    }
    Ok(())
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

/// Kick's IDs are numbers, and null for people who stay anonymous.
fn id_of(who: &Value) -> String {
    who["user_id"].as_u64().map(|n| n.to_string()).unwrap_or_default()
}

fn event(sink: &Sink, kind: &str, id: &str, e: &Value) {
    let name = |who: &Value| who["username"].as_str().unwrap_or("Someone").to_string();
    let say = |what: String| sink.add(Message { id: id.into(), ..Message::event(ME, what) });
    match kind {
        "chat.message.sent" => sink.add(message(e)),
        "channel.subscription.new" => say(format!("{} subscribed", name(&e["subscriber"]))),
        "channel.subscription.renewal" => say(match e["duration"].as_u64() {
            Some(n) if n > 1 => format!("{} subscribed for {n} months", name(&e["subscriber"])),
            _ => format!("{} subscribed again", name(&e["subscriber"])),
        }),
        "channel.subscription.gifts" => say(match e["giftees"].as_array().map_or(0, Vec::len) {
            1 => format!("{} gave {} a sub", name(&e["gifter"]), name(&e["giftees"][0])),
            n => format!("{} gave {n} subs", name(&e["gifter"])),
        }),
        "kicks.gifted" => sink.add(Message {
            id: id.into(),
            user: name(&e["sender"]),
            user_id: id_of(&e["sender"]),
            text: plain(e["gift"]["message"].as_str().unwrap_or("")),
            kind: Kind::Paid(format!("{} Kicks", e["gift"]["amount"].as_u64().unwrap_or(0))),
            ..Message::event(ME, "")
        }),
        "moderation.banned" => {
            let who = id_of(&e["banned_user"]);
            sink.remove(|m| m.service == ME && !who.is_empty() && m.user_id == who);
        }
        _ => {}
    }
}

fn message(e: &Value) -> Message {
    let who = &e["sender"];
    let mut badges: Vec<Badge> = who["identity"]["badges"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| match b["type"].as_str()? {
            "broadcaster" => Some(Badge::Owner),
            "moderator" => Some(Badge::Moderator),
            "vip" => Some(Badge::Vip),
            "subscriber" | "founder" => Some(Badge::Member),
            _ => None,
        })
        .collect();
    badges.dedup();
    Message {
        service: ME,
        id: text(&e["message_id"]),
        user: text(&who["username"]),
        user_id: id_of(who),
        color: hex(who["identity"]["username_color"].as_str().unwrap_or("")),
        badges,
        text: plain(e["content"].as_str().unwrap_or("")),
        kind: Kind::Text,
        at: SystemTime::now(),
        removed: false,
    }
}

/// Kick writes an emote as `[emote:37226:KEKW]`. Its name says it better.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("[emote:") {
        let (before, from) = rest.split_at(i);
        out.push_str(before);
        let name = from.find(']').and_then(|end| Some((end, from["[emote:".len()..end].split_once(':')?.1)));
        match name {
            Some((end, name)) => {
                out.push_str(name);
                rest = &from[end + 1..];
            }
            None => {
                out.push('[');
                rest = &from[1..];
            }
        }
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::Chat;

    /// The sample payload from Kick's documentation, shortened.
    #[test]
    fn messages() {
        let e = json!({"message_id": "unique_message_id_123", "content": "Hello [emote:4148074:HYPERCLAP] [emote:37226:KEKW]",
            "broadcaster": {"user_id": 123456789, "username": "broadcaster_name"},
            "sender": {"is_anonymous": false, "user_id": 987654321, "username": "sender_name", "identity": {"username_color": "#FF5733", "badges": [
                {"text": "Moderator", "type": "moderator"}, {"text": "Sub Gifter", "type": "sub_gifter", "count": 5}, {"text": "Subscriber", "type": "subscriber", "count": 3}]}}});
        let m = message(&e);
        assert_eq!((m.id.as_str(), m.user.as_str(), m.user_id.as_str()), ("unique_message_id_123", "sender_name", "987654321"));
        assert_eq!((m.text.as_str(), m.color), ("Hello HYPERCLAP KEKW", Some([0xff, 0x57, 0x33])));
        assert_eq!(m.badges, [Badge::Moderator, Badge::Member]);
    }

    #[test]
    fn emotes() {
        assert_eq!(plain("no emotes [here] at all"), "no emotes [here] at all");
        assert_eq!(plain("[emote:1:a]b[emote:2:c]"), "abc");
        // Cut off, or made up by someone.
        assert_eq!(plain("x [emote:12"), "x [emote:12");
        assert_eq!(plain("[emote:] é [emote:3:ok]"), "[emote:] é ok");
    }

    #[test]
    fn events() {
        let c = Chat::new(|| {});
        let says = |kind: &str, id: &str, e: Value| event(&c.sink, kind, id, &e);
        let ann = json!({"user_id": 7, "username": "Ann"});
        says("channel.subscription.new", "1", json!({"subscriber": ann, "duration": 1}));
        says("channel.subscription.renewal", "2", json!({"subscriber": ann, "duration": 3}));
        says("channel.subscription.gifts", "3", json!({"gifter": {"is_anonymous": true, "user_id": null, "username": null}, "giftees": [ann, ann]}));
        says("channel.subscription.gifts", "4", json!({"gifter": ann, "giftees": [{"username": "Bob"}]}));
        says("kicks.gifted", "5", json!({"sender": ann, "gift": {"amount": 500, "message": "w"}}));
        // Kick may send one twice.
        says("kicks.gifted", "5", json!({"sender": ann, "gift": {"amount": 500, "message": "w"}}));
        says("chat.message.sent", "6", json!({"message_id": "m", "content": "rude", "sender": {"user_id": 8, "username": "Bob"}}));
        says("moderation.banned", "7", json!({"banned_user": {"user_id": 8}}));
        let got: Vec<_> = c.view(|l| l.messages.iter().map(|m| (m.text.clone(), m.kind.clone(), m.removed)).collect());
        let event = |t: &str| (t.to_string(), Kind::Event, false);
        assert_eq!(got[..4], [event("Ann subscribed"), event("Ann subscribed for 3 months"), event("Someone gave 2 subs"), event("Ann gave Bob a sub")]);
        assert_eq!(got[4..], [("w".to_string(), Kind::Paid("500 Kicks".into()), false), ("rude".to_string(), Kind::Text, true)]);
    }
}
