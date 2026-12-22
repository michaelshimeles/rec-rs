//! YouTube live chat. A connection brings messages as they are written, and
//! YouTube ends it after about 10 seconds; the next one goes on from where
//! it stopped. Each one costs some of the day's units (`accounts::quota`).

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::{Backoff, Badge, Kind, Message, Nudge, Sink, Status};
use crate::accounts::{Accounts, Service, http, quota, youtube as api};

const ME: Service = Service::YouTube;

/// How often to look for a broadcast when Rec didn't make one.
const LOOK_EVERY: Duration = Duration::from_secs(30);

pub fn run(a: &Accounts, sink: &Sink, stop: &AtomicBool, nudge: &Nudge, known: Option<String>) {
    let mut backoff = Backoff(0);
    let mut chat = known.clone();
    let mut page: Option<String> = None;
    let mut quiet = 0;
    while !stop.load(Ordering::SeqCst) && a.signed_in(ME) {
        let r = (|| -> Result<Duration> {
            if chat.is_none() {
                chat = api::live_chat(a)?;
                if chat.is_none() {
                    sink.status(ME, Status::NoStream);
                    return Ok(LOOK_EVERY);
                }
            }
            let end = connection(a, sink, stop, chat.as_deref().unwrap(), &mut page)?;
            if end.over {
                // Look for the next broadcast, unless Rec makes them.
                sink.status(ME, Status::NoStream);
                (chat, page) = (known.clone(), None);
                return Ok(LOOK_EVERY);
            }
            quiet = if end.messages > 0 { 0 } else { quiet + 1 };
            Ok(Duration::from_secs_f64(quota::chat_wait(quiet)))
        })();
        let wait = match r {
            Ok(w) => {
                backoff = Backoff(0);
                w
            }
            Err(e) => {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                sink.status(ME, Status::Down(format!("{e:#}")));
                if e.downcast_ref::<api::OutOfUnits>().is_some() { Duration::from_secs(600) } else { backoff.next() }
            }
        };
        if !wait.is_zero() && nudge.wait(wait) {
            // The person just wrote something: show it soon.
            quiet = 0;
        }
    }
}

struct End {
    messages: usize,
    /// The broadcast has ended.
    over: bool,
}

/// One connection: read until YouTube ends it.
fn connection(a: &Accounts, sink: &Sink, stop: &AtomicBool, chat: &str, page: &mut Option<String>) -> Result<End> {
    let mut url = api::api(&format!("liveChat/messages/stream?part=id,snippet,authorDetails&liveChatId={}", http::encode(chat)));
    if let Some(p) = page {
        url += &format!("&pageToken={}", http::encode(p));
    }
    let mut resp = api::stream(a, &url)?;
    sink.status(ME, Status::On);
    let mut end = End { messages: 0, over: false };
    let mut objects = Objects::default();
    let mut body = resp.body_mut().as_reader();
    let mut buf = [0; 16 * 1024];
    while !stop.load(Ordering::SeqCst) {
        let n = match body.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            // The next connection goes on from the last page.
            Err(e) if page.is_some() => {
                if e.kind() != std::io::ErrorKind::TimedOut {
                    eprintln!("rec: YouTube chat: {e}");
                }
                break;
            }
            Err(e) => return Err(e).context("YouTube chat"),
        };
        for text in objects.feed(&buf[..n]) {
            let v: Value = serde_json::from_str(&text).context("YouTube sent a broken message")?;
            if let Some(e) = v["error"]["message"].as_str() {
                bail!("YouTube chat: {e}");
            }
            for item in v["items"].as_array().into_iter().flatten() {
                end.messages += 1;
                end.over |= event(sink, item);
            }
            if let Some(p) = v["nextPageToken"].as_str() {
                *page = Some(p.to_string());
            }
            end.over |= v["offlineAt"].is_string();
        }
    }
    Ok(end)
}

/// Cuts a JSON array that arrives in pieces into its objects.
#[derive(Default)]
struct Objects {
    buf: Vec<u8>,
    depth: usize,
    text: bool,
    escaped: bool,
}

impl Objects {
    fn feed(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut out = vec![];
        for &b in bytes {
            // Between objects: the array's own brackets, commas and spaces.
            if self.depth == 0 && b != b'{' {
                continue;
            }
            self.buf.push(b);
            if self.text {
                match b {
                    _ if self.escaped => self.escaped = false,
                    b'\\' => self.escaped = true,
                    b'"' => self.text = false,
                    _ => {}
                }
                continue;
            }
            match b {
                b'"' => self.text = true,
                b'{' => self.depth += 1,
                b'}' => self.depth -= 1,
                _ => {}
            }
            if self.depth == 0 {
                out.push(String::from_utf8_lossy(&std::mem::take(&mut self.buf)).into_owned());
            }
        }
        out
    }
}

/// Handle one chat item. Returns true when it says that the chat is over.
fn event(sink: &Sink, i: &Value) -> bool {
    let s = &i["snippet"];
    match s["type"].as_str().unwrap_or("") {
        "chatEndedEvent" => return true,
        "messageDeletedEvent" => {
            let id = s["messageDeletedDetails"]["deletedMessageId"].as_str().unwrap_or("").to_string();
            sink.remove(|m| m.service == ME && m.id == id);
        }
        "messageRetractedEvent" => {
            let id = s["messageRetractedDetails"]["retractedMessageId"].as_str().unwrap_or("").to_string();
            sink.remove(|m| m.service == ME && m.id == id);
        }
        "userBannedEvent" => {
            let id = s["userBannedDetails"]["bannedUserDetails"]["channelId"].as_str().unwrap_or("").to_string();
            sink.remove(|m| m.service == ME && m.user_id == id);
        }
        "tombstone" => {}
        _ => {
            if let Some(m) = message(i) {
                sink.add(m);
            }
        }
    }
    false
}

fn message(i: &Value) -> Option<Message> {
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let (s, who) = (&i["snippet"], &i["authorDetails"]);
    let kind = s["type"].as_str().unwrap_or("");
    let paid = |d: &Value| Kind::Paid(text(&d["amountDisplayString"]));
    let (kind, said) = match kind {
        "textMessageEvent" => (Kind::Text, text(&s["displayMessage"])),
        "superChatEvent" => (paid(&s["superChatDetails"]), text(&s["superChatDetails"]["userComment"])),
        "superStickerEvent" => (paid(&s["superStickerDetails"]), text(&s["superStickerDetails"]["superStickerMetadata"]["altText"])),
        // New members, milestones, gifts, polls: YouTube's own words.
        _ => (Kind::Event, text(&s["displayMessage"])),
    };
    if said.is_empty() && !matches!(kind, Kind::Paid(_)) {
        return None;
    }
    let is = |k: &str| who[k].as_bool() == Some(true);
    let badges = [("isChatOwner", Badge::Owner), ("isChatModerator", Badge::Moderator), ("isChatSponsor", Badge::Member)];
    Some(Message {
        service: ME,
        id: text(&i["id"]),
        user: text(&who["displayName"]).trim_start_matches('@').to_string(),
        user_id: text(&who["channelId"]),
        color: None,
        badges: badges.into_iter().filter(|(k, _)| is(k)).map(|(_, b)| b).collect(),
        text: said,
        kind,
        at: SystemTime::now(),
        removed: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn objects_from_any_pieces() {
        let all = "[{\"a\": \"}{ \\\" [\", \"n\": {\"x\": [1, {}]}}\n,\r\n{\"b\": \"día 🎉\"}]";
        for size in 1..all.len() {
            let mut o = Objects::default();
            let got: Vec<String> = all.as_bytes().chunks(size).flat_map(|c| o.feed(c)).collect();
            assert_eq!(got, ["{\"a\": \"}{ \\\" [\", \"n\": {\"x\": [1, {}]}}", "{\"b\": \"día 🎉\"}"], "pieces of {size}");
        }
    }

    #[test]
    fn messages() {
        let who = json!({"channelId": "UC7", "displayName": "@ann", "isChatOwner": false, "isChatModerator": true, "isChatSponsor": true});
        let m = message(&json!({"id": "1", "snippet": {"type": "textMessageEvent", "displayMessage": "hi"}, "authorDetails": who})).unwrap();
        assert_eq!((m.user.as_str(), m.text.as_str()), ("ann", "hi"));
        assert_eq!(m.badges, [Badge::Moderator, Badge::Member]);
        let m = message(&json!({"id": "2", "snippet": {"type": "superChatEvent", "displayMessage": "$5.00 from ann: \"nice\"",
            "superChatDetails": {"amountDisplayString": "$5.00", "userComment": "nice"}}, "authorDetails": who})).unwrap();
        assert_eq!((m.kind, m.text.as_str()), (Kind::Paid("$5.00".into()), "nice"));
        // A Super Chat needs no words; anything else does.
        assert!(message(&json!({"id": "3", "snippet": {"type": "superChatEvent", "superChatDetails": {"amountDisplayString": "$2.00"}}})).is_some());
        assert!(message(&json!({"id": "4", "snippet": {"type": "textMessageEvent"}})).is_none());
        let m = message(&json!({"id": "5", "snippet": {"type": "newSponsorEvent", "displayMessage": "Welcome to the crew!"}, "authorDetails": who})).unwrap();
        assert_eq!(m.kind, Kind::Event);
    }
}
