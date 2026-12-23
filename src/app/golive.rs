//! Getting destinations ready for Go Live off the main thread: with a
//! signed-in account Rec sets the title and fetches the stream key itself,
//! and makes a YouTube broadcast. Otherwise the saved stream key is used.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use anyhow::{Context, Result};

use crate::accounts::{Accounts, Service, http::Refused, kick, twitch, x, youtube};
use crate::settings::StreamDest;

/// A destination with everything its output needs.
pub struct Ready {
    pub dest: StreamDest,
    pub url: String,
    pub key: String,
    pub broadcast: Option<youtube::Broadcast>,
    /// The X source whose broadcast starts once the video arrives.
    pub x_source: Option<String>,
}

/// What Go Live asks of the signed-in accounts.
#[derive(Clone)]
pub struct Request {
    pub dests: Vec<StreamDest>,
    pub title: String,
    pub visibility: youtube::Visibility,
    /// A broadcast that was never ended (see `youtube::go_live`).
    pub open_broadcast: Option<String>,
}

/// Destinations being made ready in the background.
pub struct Preparing {
    rx: mpsc::Receiver<Result<Vec<Ready>>>,
    cancelled: Arc<AtomicBool>,
}

impl Preparing {
    pub fn start(req: Request, accounts: Accounts) -> Preparing {
        let (tx, rx) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        std::thread::spawn(move || {
            let r = prepare(&req, &accounts, &stop);
            // Cancelled meanwhile: nobody wants the broadcast.
            if stop.load(Ordering::SeqCst) {
                discard(&accounts, r.into_iter().flatten());
                return;
            }
            let _ = tx.send(r);
            super::wake();
        });
        Preparing { rx, cancelled }
    }

    pub fn poll(&self) -> Option<Result<Vec<Ready>>> {
        self.rx.try_recv().ok()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }
}

/// All or nothing, like Go Live itself.
fn prepare(req: &Request, a: &Accounts, stop: &AtomicBool) -> Result<Vec<Ready>> {
    let mut ready = vec![];
    for d in &req.dests {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        match one(d, req, a) {
            Ok(r) => ready.push(r),
            Err(e) => {
                discard(a, ready);
                return Err(e.context(format!("Could not go live on {}", d.name())));
            }
        }
    }
    Ok(ready)
}

fn one(d: &StreamDest, req: &Request, a: &Accounts) -> Result<Ready> {
    let ready = |url: String, key: String, broadcast| Ready { dest: d.clone(), url, key, broadcast, x_source: None };
    Ok(match Service::of(&d.dest).filter(|s| a.signed_in(*s)) {
        Some(Service::Twitch) => ready(d.url(), twitch::go_live(a, &req.title)?, None),
        Some(Service::Kick) => ready(d.url(), kick::go_live(a, &req.title)?, None),
        Some(Service::YouTube) => {
            let b = youtube::go_live(a, &req.title, req.visibility, req.open_broadcast.as_deref())?;
            // A server set by hand wins (self-tests).
            let url = if d.server.is_empty() { b.url.clone() } else { d.url() };
            ready(url, b.key.clone(), Some(b))
        }
        Some(Service::X) => {
            let s = x::source(a)?;
            let url = if d.server.is_empty() { s.url } else { d.url() };
            Ready { x_source: Some(s.id), ..ready(url, s.key, None) }
        }
        None => {
            let (url, key) = crate::live::resolve_destination(&d.url())?;
            ready(url, key, None)
        }
    })
}

pub fn discard(a: &Accounts, ready: impl IntoIterator<Item = Ready>) {
    for b in ready.into_iter().filter_map(|r| r.broadcast).filter(|b| !b.resumed) {
        let _ = youtube::discard(a, &b.id);
    }
}

/// Background results for the main thread.
pub enum Note {
    Error(String),
    /// An error worth a notification: its title and text.
    Trouble(String, String),
    Notice(String),
    /// People watching the stream with this output ID.
    Viewers(u64, Option<u64>),
    /// The X broadcast of the stream with this output ID is on.
    XLive(u64, String),
    /// This YouTube broadcast has been ended (or removed).
    BroadcastOver(String),
}

static NOTES: Mutex<Vec<Note>> = Mutex::new(Vec::new());

pub fn post(n: Note) {
    NOTES.lock().unwrap().push(n);
    super::wake();
}

pub fn notes() -> Vec<Note> {
    std::mem::take(&mut NOTES.lock().unwrap())
}

/// End a broadcast in the background; one that never showed a picture is
/// removed. YouTube refuses to end one it is still starting, so it is asked
/// a few times.
pub fn end_broadcast(a: &Accounts, id: String, was_live: bool) -> std::thread::JoinHandle<()> {
    let a = a.clone();
    std::thread::spawn(move || {
        let mut last = None;
        for wait in [0, 3, 5, 10] {
            std::thread::sleep(Duration::from_secs(wait));
            let r = if was_live { youtube::end(&a, &id) } else { youtube::discard(&a, &id) };
            match r {
                Ok(()) => return post(Note::BroadcastOver(id)),
                Err(e) => last = Some(e),
            }
        }
        if let Some(e) = last {
            post(Note::Error(format!("Could not end the YouTube broadcast: {e:#}. End it in YouTube Studio.")));
        }
    })
}

/// Start the X broadcast of stream `id`, which is sending video. `stopped`
/// is set when the stream ends, also while this is still at work.
pub fn start_x(a: &Accounts, id: u64, source: String, title: String, tell: bool, stopped: Arc<AtomicBool>) {
    let a = a.clone();
    std::thread::spawn(move || {
        let over = || stopped.load(Ordering::SeqCst);
        let mut told = false;
        for wait in [5, 10, 20].into_iter().chain(std::iter::repeat(30)) {
            let e = match x::broadcast(&a, &source, &title, tell, || !over()) {
                Ok(b) if over() => return end_x(&a, b),
                Ok(b) => return post(Note::XLive(id, b)),
                Err(e) => e,
            };
            if over() {
                return;
            }
            // Nobody sees the stream until this works, so say it, once.
            let refused = e.downcast_ref::<Refused>().is_some();
            if !std::mem::replace(&mut told, true) {
                let next = if refused { "" } else { " Rec keeps trying." };
                post(Note::Trouble("X isn't showing your stream".into(), format!("Could not go live on X: {e:#}.{next}")));
            }
            if refused {
                return;
            }
            crate::util::sleep_unless_stopped(&stopped, Duration::from_secs(wait));
        }
    });
}

/// End an X broadcast in the background.
pub fn end_x(a: &Accounts, id: String) {
    let a = a.clone();
    std::thread::spawn(move || {
        for wait in [0, 2, 5] {
            std::thread::sleep(Duration::from_secs(wait));
            if x::end(&a, &id).is_ok() {
                return;
            }
        }
        post(Note::Error("Could not end the X broadcast. End it in X's Live Studio.".into()));
    });
}

/// Change the title of everything that is live.
pub fn set_title(a: &Accounts, title: String, twitch: bool, kick: bool, youtube: Option<String>, x_broadcast: Option<String>) {
    let a = a.clone();
    std::thread::spawn(move || {
        let r = (|| -> Result<()> {
            if twitch {
                twitch::set_title(&a, &title)?;
            }
            if kick {
                kick::set_title(&a, &title)?;
            }
            if let Some(id) = youtube {
                youtube::set_title(&a, &id, &title)?;
            }
            if let Some(id) = x_broadcast {
                x::set_title(&a, &id, &title)?;
            }
            Ok(())
        })();
        post(match r.context("Could not change the title") {
            Ok(()) => Note::Notice("Title updated".into()),
            Err(e) => Note::Error(format!("{e:#}")),
        });
    });
}
