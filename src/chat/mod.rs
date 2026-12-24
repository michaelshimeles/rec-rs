//! The chats of the signed-in platforms in one list. Each platform has a
//! thread that keeps its connection up and hands over what arrives.

mod kick;
mod twitch;
mod x;
mod youtube;

use std::collections::VecDeque;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use tungstenite::WebSocket;
use tungstenite::stream::MaybeTlsStream;

use crate::accounts::{Accounts, COUNT, Service, kick as kick_api, twitch as twitch_api, x as x_api, youtube as youtube_api};

type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

/// Messages kept; older ones go.
const KEEP: usize = 1000;

/// How long Kick may take to show a message that Rec sent.
const ECHO: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    Owner,
    Moderator,
    /// A Twitch VIP.
    Vip,
    /// A YouTube member or a Twitch, Kick or X subscriber.
    Member,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Text,
    /// Money came with it: the amount as the platform writes it.
    Paid(String),
    /// Something that happened: a new member, a raid, a gap in the chat.
    Event,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub service: Service,
    pub id: String,
    pub user: String,
    /// The platform's ID for them, to take back their messages.
    pub user_id: String,
    /// The name's color, where the platform has one.
    pub color: Option<[u8; 3]>,
    pub badges: Vec<Badge>,
    pub text: String,
    pub kind: Kind,
    pub at: SystemTime,
    /// A moderator removed it.
    pub removed: bool,
}

impl Message {
    fn event(service: Service, text: impl Into<String>) -> Message {
        Message {
            service,
            id: String::new(),
            user: String::new(),
            user_id: String::new(),
            color: None,
            badges: vec![],
            text: text.into(),
            kind: Kind::Event,
            at: SystemTime::now(),
            removed: false,
        }
    }
}

/// A platform's connection, for the UI.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Status {
    #[default]
    Off,
    /// Signed in, with no stream to read the chat of.
    NoStream,
    Connecting,
    On,
    /// Something is missing in the settings.
    Setup(String),
    /// Down for this reason; it keeps trying.
    Down(String),
}

#[derive(Default)]
pub struct Log {
    pub messages: VecDeque<Message>,
    /// By `Service`.
    pub status: [Status; COUNT],
    /// Why the last reply wasn't sent.
    pub error: Option<String>,
}

/// What a feed can do: add to the list, take back, say how it is doing.
pub struct Sink {
    log: Mutex<Log>,
    changed: fn(),
}

impl Sink {
    fn edit(&self, f: impl FnOnce(&mut Log)) {
        let mut l = self.log.lock().unwrap();
        f(&mut l);
        drop(l);
        (self.changed)();
    }

    /// Add a message, unless it is here already (a feed that reconnects can
    /// repeat some).
    fn add(&self, m: Message) {
        self.edit(|l| {
            if !m.id.is_empty() && l.messages.iter().rev().take(200).any(|x| x.service == m.service && x.id == m.id) {
                return;
            }
            l.messages.push_back(m);
            while l.messages.len() > KEEP {
                l.messages.pop_front();
            }
        });
    }

    fn remove(&self, hit: impl Fn(&Message) -> bool) {
        self.edit(|l| l.messages.iter_mut().filter(|m| m.kind != Kind::Event && hit(m)).for_each(|m| m.removed = true));
    }

    /// Whether message `id` shows up within `d`.
    fn arrives(&self, s: Service, id: &str, d: Duration) -> bool {
        let end = Instant::now() + d;
        loop {
            if self.log.lock().unwrap().messages.iter().rev().any(|m| m.service == s && m.id == id) {
                return true;
            }
            if Instant::now() > end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    fn status(&self, s: Service, new: Status) {
        if self.log.lock().unwrap().status[s as usize] != new {
            self.edit(|l| l.status[s as usize] = new);
        }
    }
}

/// A feed's thread and what it is told.
struct Feed {
    stop: Arc<AtomicBool>,
    nudge: Arc<Nudge>,
    /// What it reads: a new one takes its place when this changes.
    key: String,
}

/// Wakes a feed that waits between connections.
#[derive(Default)]
pub struct Nudge(Mutex<bool>, Condvar);

impl Nudge {
    fn now(&self) {
        *self.0.lock().unwrap() = true;
        self.1.notify_all();
    }

    /// Wait `d`, or less when nudged. Returns whether it was.
    fn wait(&self, d: Duration) -> bool {
        let g = self.0.lock().unwrap();
        let (mut g, _) = self.1.wait_timeout_while(g, d, |n| !*n).unwrap();
        std::mem::take(&mut *g)
    }
}

pub struct Chat {
    sink: Arc<Sink>,
    feeds: [Option<Feed>; COUNT],
}

/// Where a reply goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum To {
    #[default]
    All,
    YouTube,
    Twitch,
    Kick,
    X,
}

/// The live broadcasts Rec made, which their chats belong to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Broadcasts {
    /// YouTube's chat ID.
    pub youtube: Option<String>,
    /// X's broadcast ID.
    pub x: Option<String>,
}

impl To {
    pub fn only(s: Service) -> To {
        match s {
            Service::YouTube => To::YouTube,
            Service::Twitch => To::Twitch,
            Service::Kick => To::Kick,
            Service::X => To::X,
        }
    }

    pub fn includes(self, s: Service) -> bool {
        self == To::All || self == To::only(s)
    }
}

impl Chat {
    pub fn new(changed: fn()) -> Chat {
        Chat { sink: Arc::new(Sink { log: Mutex::default(), changed }), feeds: Default::default() }
    }

    /// Read the chats of the signed-in platforms while `on`. Without a
    /// YouTube broadcast of Rec's, that feed looks for one that is live on
    /// the channel.
    pub fn sync(&mut self, a: &Accounts, on: bool, live: &Broadcasts) {
        let broadcast = live.youtube.as_deref();
        for s in Service::ALL {
            let want = (on && a.signed_in(s)).then(|| {
                let channel = a.channel(s).map(|(id, _)| id).unwrap_or_default();
                format!("{channel}/{}", if s == Service::YouTube { broadcast.unwrap_or("") } else { "" })
            });
            let slot = &mut self.feeds[s as usize];
            if slot.as_ref().map(|f| &f.key) == want.as_ref() {
                continue;
            }
            if let Some(old) = slot.take() {
                old.stop.store(true, Ordering::SeqCst);
                old.nudge.now();
                self.sink.status(s, Status::Off);
            }
            let Some(key) = want else { continue };
            let feed = Feed { stop: Arc::default(), nudge: Arc::default(), key };
            let (sink, a, stop, nudge) = (self.sink.clone(), a.clone(), feed.stop.clone(), feed.nudge.clone());
            let chat = broadcast.map(str::to_string);
            self.sink.status(s, Status::Connecting);
            std::thread::spawn(move || match s {
                Service::Twitch => twitch::run(&a, &sink, &stop, &nudge),
                Service::YouTube => youtube::run(&a, &sink, &stop, &nudge, chat),
                Service::Kick => kick::run(&a, &sink, &stop, &nudge),
                Service::X => x::run(&a, &sink, &stop, &nudge),
            });
            *slot = Some(feed);
        }
    }

    /// Send a reply in the background. What the platforms show comes back
    /// through the feeds.
    pub fn say(&self, a: &Accounts, to: To, live: Broadcasts, text: String) {
        let nudge = self.feeds[Service::YouTube as usize].as_ref().map(|f| f.nudge.clone());
        let (a, sink) = (a.clone(), self.sink.clone());
        sink.edit(|l| l.error = None);
        std::thread::spawn(move || {
            // Kick's ID for what it took.
            let mut kicks = None;
            let mut send = |s: Service| -> Result<()> {
                match s {
                    Service::Twitch => twitch_api::say(&a, &text),
                    Service::YouTube => {
                        let chat = live.youtube.clone().map_or_else(|| youtube_api::live_chat(&a), |c| Ok(Some(c)))?;
                        youtube_api::say(&a, &chat.context("no live stream to write to")?, &text)
                    }
                    Service::Kick => {
                        kicks = Some(kick_api::say(&a, &text)?);
                        Ok(())
                    }
                    Service::X => x_api::say(&a, live.x.as_deref().context("no live stream to write to")?, &text),
                }
            };
            let failed: Vec<String> = Service::ALL
                .into_iter()
                .filter(|s| to.includes(*s) && a.signed_in(*s))
                .filter_map(|s| send(s).err().map(|e| format!("{}: {e:#}", s.name())))
                .collect();
            if let Some(n) = nudge {
                n.now();
            }
            if !failed.is_empty() {
                sink.edit(|l| l.error = Some(format!("Not sent. {}", failed.join(" "))));
            }
            // Kick says nothing when its app has no webhook URL, or a wrong
            // one. A message that never comes back shows it.
            let on = sink.log.lock().unwrap().status[Service::Kick as usize] == Status::On;
            if let Some(id) = kicks.filter(|id| on && !id.is_empty())
                && !sink.arrives(Service::Kick, &id, ECHO)
            {
                sink.edit(|l| l.error = Some("Kick took your message, but its chat isn't reaching Rec. Check the webhook URL of your Kick app.".into()));
            }
        });
    }

    pub fn clear_error(&self) {
        self.sink.edit(|l| l.error = None);
    }

    /// Look at the list without copying it.
    pub fn view<R>(&self, f: impl FnOnce(&Log) -> R) -> R {
        f(&self.sink.log.lock().unwrap())
    }
}

/// Cuts a JSON array, or a line of JSON objects, that arrives in pieces into
/// its objects.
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
            // Between objects: the array's own brackets, commas and line ends.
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

/// Waits that grow while a feed can't connect: 1 s up to 30 s.
struct Backoff(u64);

impl Backoff {
    fn next(&mut self) -> Duration {
        self.0 = (self.0 * 2).clamp(1, 30);
        Duration::from_secs(self.0)
    }
}

/// Let a read of `ws` take no longer than `d`.
fn wait_at_most(ws: &Socket, d: Duration) -> Result<()> {
    let tcp = match ws.get_ref() {
        MaybeTlsStream::Plain(s) => s,
        MaybeTlsStream::NativeTls(s) => s.get_ref(),
        _ => bail!("unknown connection"),
    };
    Ok(tcp.set_read_timeout(Some(d))?)
}

/// `#RRGGBB`.
fn hex(s: &str) -> Option<[u8; 3]> {
    let n = u32::from_str_radix(s.strip_prefix('#').filter(|h| h.len() == 6)?, 16).ok()?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(service: Service, id: &str, user: &str) -> Message {
        Message { id: id.into(), user_id: user.into(), kind: Kind::Text, ..Message::event(service, id) }
    }

    #[test]
    fn repeats_removals_and_length() {
        let c = Chat::new(|| {});
        c.sink.add(msg(Service::Twitch, "1", "ann"));
        c.sink.add(msg(Service::Twitch, "1", "ann"));
        // The same ID on the other platform is another message.
        c.sink.add(msg(Service::YouTube, "1", "bob"));
        c.sink.add(Message::event(Service::Twitch, "raid"));
        assert_eq!(c.view(|l| l.messages.len()), 3);
        c.sink.remove(|m| m.service == Service::Twitch);
        assert_eq!(c.view(|l| l.messages.iter().map(|m| m.removed).collect::<Vec<_>>()), [true, false, false]);
        for i in 0..KEEP + 50 {
            c.sink.add(msg(Service::YouTube, &format!("n{i}"), "bob"));
        }
        assert_eq!(c.view(|l| (l.messages.len(), l.messages.back().unwrap().id.clone())), (KEEP, format!("n{}", KEEP + 49)));
    }

    #[test]
    fn nudges_cut_a_wait_short() {
        let n = Nudge::default();
        assert!(!n.wait(Duration::from_millis(5)));
        n.now();
        let t = std::time::Instant::now();
        assert!(n.wait(Duration::from_secs(5)) && t.elapsed() < Duration::from_secs(1));
        assert!(!n.wait(Duration::from_millis(5)), "one nudge, one wait");
    }

    #[test]
    fn colors() {
        assert_eq!(hex("#9146FF"), Some([0x91, 0x46, 0xff]));
        assert_eq!((hex(""), hex("#12"), hex("red")), (None, None, None));
    }
}
