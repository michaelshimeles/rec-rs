//! Twitch chat over EventSub: a WebSocket that Twitch sends events on, once
//! Rec has subscribed to them through the API.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message as Frame, WebSocket};

use super::{Backoff, Badge, Kind, Message, Nudge, Sink, Status, hex};
use crate::accounts::{Accounts, Service, http, twitch::api};

type Socket = WebSocket<MaybeTlsStream<std::net::TcpStream>>;

const ME: Service = Service::Twitch;

/// Events of the channel's chat, all allowed by `user:read:chat`.
const EVENTS: [&str; 5] = [
    "channel.chat.message",
    "channel.chat.notification",
    "channel.chat.message_delete",
    "channel.chat.clear_user_messages",
    "channel.chat.clear",
];

pub fn run(a: &Accounts, sink: &Sink, stop: &AtomicBool, nudge: &Nudge) {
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

/// One connection, with the moves to new servers that Twitch asks for.
/// `Ok` when stopped. `seen`: an earlier connection was up.
fn connection(a: &Accounts, sink: &Sink, stop: &AtomicBool, seen: &mut bool) -> Result<()> {
    let url = http::base("twitch-ws", "wss://eventsub.wss.twitch.tv/ws").replacen("http:", "ws:", 1);
    let (mut ws, session, mut silence) = open(&url)?;
    subscribe(a, &session)?;
    if std::mem::replace(seen, true) {
        // Twitch doesn't repeat what was said meanwhile.
        sink.add(Message::event(ME, "Twitch chat reconnected. Messages sent in between are missing."));
    }
    sink.status(ME, Status::On);
    let mut heard = Instant::now();
    loop {
        if stop.load(Ordering::SeqCst) {
            let _ = ws.close(None);
            return Ok(());
        }
        let text = match ws.read() {
            Ok(Frame::Text(t)) => t.to_string(),
            Ok(Frame::Close(c)) => bail!("Twitch closed the chat ({})", c.map_or("no reason".into(), |c| c.code.to_string())),
            Ok(_) => continue,
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                // Twitch sends something at least this often.
                if heard.elapsed() > silence {
                    bail!("Twitch went quiet");
                }
                continue;
            }
            Err(e) => return Err(e).context("Twitch chat"),
        };
        heard = Instant::now();
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        match v["metadata"]["message_type"].as_str().unwrap_or("") {
            "notification" => event(sink, v["metadata"]["subscription_type"].as_str().unwrap_or(""), &v["payload"]["event"]),
            // Twitch moves us to another server: the new connection has the
            // same subscriptions, and the old one works until it is up.
            "session_reconnect" => {
                let to = v["payload"]["session"]["reconnect_url"].as_str().context("Twitch sent no address to move to")?;
                let (new, _, quiet) = open(to)?;
                let _ = ws.close(None);
                (ws, silence) = (new, quiet);
            }
            "revocation" => bail!("Twitch ended the chat: {}", v["payload"]["subscription"]["status"].as_str().unwrap_or("revoked")),
            _ => {}
        }
    }
}

/// Connect and wait for the welcome: (socket, session ID, how long silence
/// may last).
fn open(url: &str) -> Result<(Socket, String, Duration)> {
    let (mut ws, _) = tungstenite::connect(url).context("can't reach Twitch chat")?;
    let tcp = match ws.get_ref() {
        MaybeTlsStream::Plain(s) => s,
        MaybeTlsStream::NativeTls(s) => s.get_ref(),
        _ => bail!("unknown connection"),
    };
    tcp.set_read_timeout(Some(Duration::from_secs(10)))?;
    let welcome = loop {
        match ws.read().context("Twitch chat didn't answer")? {
            Frame::Text(t) => break serde_json::from_str::<Value>(&t)?,
            Frame::Close(_) => bail!("Twitch closed the chat"),
            _ => {}
        }
    };
    let tcp = match ws.get_ref() {
        MaybeTlsStream::Plain(s) => s,
        MaybeTlsStream::NativeTls(s) => s.get_ref(),
        _ => bail!("unknown connection"),
    };
    // Short, to notice a stop soon.
    tcp.set_read_timeout(Some(Duration::from_millis(500)))?;
    let s = &welcome["payload"]["session"];
    let id = s["id"].as_str().context("Twitch sent no session")?.to_string();
    Ok((ws, id, Duration::from_secs(s["keepalive_timeout_seconds"].as_u64().unwrap_or(10) + 10)))
}

fn subscribe(a: &Accounts, session: &str) -> Result<()> {
    let (me, _) = a.channel(ME).context("sign in to Twitch first")?;
    for (i, kind) in EVENTS.into_iter().enumerate() {
        let body = json!({
            "type": kind, "version": "1",
            "condition": {"broadcaster_user_id": me, "user_id": me},
            "transport": {"method": "websocket", "session_id": session},
        });
        let r = a.call(ME, "POST", &api("eventsub/subscriptions"), Some(&body))?;
        // The messages are what matters; the rest is extra.
        if i == 0 {
            r.ok().context("Twitch chat")?;
        }
    }
    Ok(())
}

fn event(sink: &Sink, kind: &str, e: &Value) {
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    match kind {
        "channel.chat.message" => sink.add(message(e)),
        "channel.chat.notification" => {
            // A sub, a raid and so on, in Twitch's words, with what they wrote.
            sink.add(Message { id: text(&e["message_id"]), ..Message::event(ME, text(&e["system_message"])) });
            if !text(&e["message"]["text"]).is_empty() {
                sink.add(Message { id: format!("{}-text", text(&e["message_id"])), ..message(e) });
            }
        }
        "channel.chat.message_delete" => {
            let id = text(&e["message_id"]);
            sink.remove(|m| m.service == ME && m.id == id);
        }
        "channel.chat.clear_user_messages" => {
            let id = text(&e["target_user_id"]);
            sink.remove(|m| m.service == ME && m.user_id == id);
        }
        "channel.chat.clear" => sink.remove(|m| m.service == ME),
        _ => {}
    }
}

fn message(e: &Value) -> Message {
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let mut badges: Vec<Badge> = e["badges"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| match b["set_id"].as_str()? {
            "broadcaster" => Some(Badge::Owner),
            "moderator" | "lead_moderator" => Some(Badge::Moderator),
            "vip" => Some(Badge::Vip),
            "subscriber" | "founder" => Some(Badge::Member),
            _ => None,
        })
        .collect();
    badges.dedup();
    let bits = e["cheer"]["bits"].as_u64();
    Message {
        service: ME,
        id: text(&e["message_id"]),
        user: text(&e["chatter_user_name"]),
        user_id: text(&e["chatter_user_id"]),
        color: hex(e["color"].as_str().unwrap_or("")),
        badges,
        text: text(&e["message"]["text"]),
        kind: bits.map_or(Kind::Text, |b| Kind::Paid(format!("{b} bits"))),
        at: SystemTime::now(),
        removed: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages() {
        let e = json!({
            "chatter_user_id": "7", "chatter_user_login": "ann", "chatter_user_name": "Ann", "message_id": "m1",
            "message": {"text": "hello Kappa", "fragments": []}, "color": "#1E90FF", "cheer": {"bits": 100},
            "badges": [{"set_id": "moderator", "id": "1", "info": ""}, {"set_id": "subscriber", "id": "12", "info": "14"}, {"set_id": "glhf-pledge", "id": "1"}],
        });
        let m = message(&e);
        assert_eq!((m.user.as_str(), m.text.as_str(), m.color), ("Ann", "hello Kappa", Some([0x1e, 0x90, 0xff])));
        assert_eq!(m.badges, [Badge::Moderator, Badge::Member]);
        assert_eq!(m.kind, Kind::Paid("100 bits".into()));
        // Nobody has to pick a color.
        assert_eq!(message(&json!({"chatter_user_name": "Bob", "color": "", "message": {"text": "x"}})).color, None);
    }
}
