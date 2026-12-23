//! Signing in to YouTube, Twitch, Kick and X, so Rec can fetch stream keys,
//! set the title and show the chat. Tokens live in the Keychain and are
//! renewed as they expire.
//!
//! Each platform wants an app registered with it. A build can carry the
//! registrations (`REC_TWITCH_CLIENT_ID`, `REC_GOOGLE_CLIENT_ID` and
//! `REC_GOOGLE_CLIENT_SECRET` at compile time). X charges an app's owner for
//! its calls, and Kick's apps have a real secret and one address for their
//! chat, so everyone brings their own there. Without them, or to use your own,
//! they are entered in the settings window and kept in the Keychain.

pub mod http;
pub mod kick;
mod loopback;
pub mod quota;
pub mod twitch;
pub mod x;
pub mod youtube;

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::live::keychain;
use http::Response;

/// How many services there are.
pub const COUNT: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Service {
    YouTube,
    Twitch,
    Kick,
    X,
}

impl Service {
    pub const ALL: [Service; COUNT] = [Service::YouTube, Service::Twitch, Service::Kick, Service::X];

    /// The service of a stream destination (`live::SERVICES`).
    pub fn of(dest: &str) -> Option<Service> {
        Service::ALL.into_iter().find(|s| s.id() == dest)
    }

    pub fn id(self) -> &'static str {
        match self {
            Service::YouTube => "youtube",
            Service::Twitch => "twitch",
            Service::Kick => "kick",
            Service::X => "x",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Service::YouTube => "YouTube",
            Service::Twitch => "Twitch",
            Service::Kick => "Kick",
            Service::X => "X",
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// An app registration. Google's desktop apps have a "secret" that isn't
/// one, and Kick's have a real one; Twitch's public ones and X's native ones
/// have none.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Client {
    pub id: String,
    #[serde(default)]
    pub secret: String,
    /// X's token for the app itself, which its chat comes through.
    #[serde(default)]
    pub bearer: String,
}

impl Client {
    fn built_in(s: Service) -> Option<Client> {
        let (id, secret) = match s {
            Service::YouTube => (option_env!("REC_GOOGLE_CLIENT_ID"), option_env!("REC_GOOGLE_CLIENT_SECRET")),
            Service::Twitch => (option_env!("REC_TWITCH_CLIENT_ID"), None),
            Service::Kick | Service::X => (None, None),
        };
        id.filter(|i| !i.is_empty()).map(|id| Client { id: id.into(), secret: secret.unwrap_or("").into(), bearer: String::new() })
    }

    fn load(s: Service) -> Option<Client> {
        keychain::read(keychain::ACCOUNT, &format!("{} app", s.id())).and_then(|t| serde_json::from_str(&t).ok()).or_else(|| Client::built_in(s))
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Tokens {
    access: String,
    refresh: String,
    /// Unix time the access token ends.
    expires: u64,
    /// The channel: its ID and name.
    pub user: String,
    pub name: String,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Tokens {
    /// From a token endpoint's answer. A renewal may leave the refresh token
    /// and never names the channel: those carry over from `old`.
    fn from_json(j: &Value, old: Option<&Tokens>) -> Result<Tokens> {
        let access = j["access_token"].as_str().context("the sign-in returned no token")?.to_string();
        let refresh = j["refresh_token"].as_str().map(str::to_string).or_else(|| old.map(|o| o.refresh.clone())).unwrap_or_default();
        let old = old.cloned().unwrap_or_default();
        Ok(Tokens { access, refresh, expires: now() + j["expires_in"].as_u64().unwrap_or(3600), user: old.user, name: old.name })
    }
}

/// What the UI shows for a service.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    /// No app registration: the settings window asks for one.
    #[default]
    NoClient,
    SignedOut,
    /// Waiting for the person in their browser. Twitch shows a code to
    /// compare with the page.
    SigningIn { url: String, code: Option<String> },
    SignedIn { name: String },
}

#[derive(Default)]
struct Slot {
    state: Mutex<State>,
    error: Mutex<Option<String>>,
    /// Held while tokens are read or renewed: Twitch's refresh tokens work
    /// once, so two threads must not both use one.
    tokens: Mutex<Option<Tokens>>,
    /// The channel's ID and name, apart: `tokens` can be held for as long
    /// as a renewal takes, and the UI asks for this all the time.
    channel: Mutex<Option<(String, String)>>,
    /// Counts sign-in attempts: a newer one, or Cancel, ends an older one.
    attempt: Mutex<u64>,
}

/// The signed-in accounts, shared by the UI and the threads that call APIs.
#[derive(Clone)]
pub struct Accounts {
    slots: Arc<[Slot; COUNT]>,
    /// Called when something the UI shows has changed.
    changed: fn(),
}

impl Accounts {
    /// Loads saved sign-ins in the background (the Keychain may ask).
    pub fn new(changed: fn()) -> Accounts {
        let a = Accounts { slots: Arc::default(), changed };
        let b = a.clone();
        std::thread::spawn(move || {
            for s in Service::ALL {
                b.reload(s);
            }
        });
        a
    }

    fn slot(&self, s: Service) -> &Slot {
        &self.slots[s.index()]
    }

    fn reload(&self, s: Service) {
        let saved = keychain::read(keychain::ACCOUNT, s.id()).and_then(|t| serde_json::from_str::<Tokens>(&t).ok());
        let state = match (&saved, Client::load(s)) {
            (Some(t), Some(_)) => State::SignedIn { name: t.name.clone() },
            (None, Some(_)) => State::SignedOut,
            (_, None) => State::NoClient,
        };
        self.keep(s, saved);
        self.set(s, state);
    }

    fn keep(&self, s: Service, t: Option<Tokens>) {
        *self.slot(s).channel.lock().unwrap() = t.as_ref().map(|t| (t.user.clone(), t.name.clone()));
        *self.slot(s).tokens.lock().unwrap() = t;
    }

    fn set(&self, s: Service, state: State) {
        *self.slot(s).state.lock().unwrap() = state;
        (self.changed)();
    }

    pub fn state(&self, s: Service) -> State {
        self.slot(s).state.lock().unwrap().clone()
    }

    pub fn signed_in(&self, s: Service) -> bool {
        matches!(self.state(s), State::SignedIn { .. })
    }

    pub fn error(&self, s: Service) -> Option<String> {
        self.slot(s).error.lock().unwrap().clone()
    }

    fn set_error(&self, s: Service, e: Option<String>) {
        *self.slot(s).error.lock().unwrap() = e;
        (self.changed)();
    }

    /// Use another app registration (None: the built-in one, if any). It
    /// signs out, since tokens belong to the app they were given to.
    pub fn set_client(&self, s: Service, client: Option<Client>) -> Result<()> {
        let attempt = self.new_attempt(s);
        self.forget(s, attempt);
        let name = format!("{} app", s.id());
        match client {
            Some(c) => keychain::write(keychain::ACCOUNT, &name, &serde_json::to_string(&c)?)?,
            None => drop(keychain::remove(keychain::ACCOUNT, &name)),
        }
        self.reload(s);
        Ok(())
    }

    fn client(&self, s: Service) -> Result<Client> {
        Client::load(s).ok_or_else(|| anyhow!("add your {} app in Settings first", s.name()))
    }

    /// Start signing in: opens the platform's page and waits for it in the
    /// background. `state` follows along.
    pub fn sign_in(&self, s: Service, open: fn(&str)) {
        let attempt = self.new_attempt(s);
        self.set_error(s, None);
        let me = self.clone();
        std::thread::spawn(move || {
            let r = me.client(s).and_then(|c| match s {
                Service::Twitch => twitch::sign_in(&me, &c, attempt, open),
                Service::YouTube => youtube::sign_in(&me, &c, attempt, open),
                Service::Kick => kick::sign_in(&me, &c, attempt, open),
                Service::X => x::sign_in(&me, &c, attempt, open),
            });
            if !me.current(s, attempt) {
                return;
            }
            match r.and_then(|t| me.save(s, t)) {
                Ok(name) => me.set(s, State::SignedIn { name }),
                Err(e) => {
                    me.forget(s, attempt);
                    me.set(s, State::SignedOut);
                    me.set_error(s, Some(format!("{e:#}")));
                }
            }
        });
    }

    fn new_attempt(&self, s: Service) -> u64 {
        let mut a = self.slot(s).attempt.lock().unwrap();
        *a += 1;
        *a
    }

    /// Whether sign-in attempt `n` is still wanted.
    fn current(&self, s: Service, n: u64) -> bool {
        *self.slot(s).attempt.lock().unwrap() == n
    }

    fn waiting(&self, s: Service, attempt: u64, url: &str, code: Option<&str>) {
        if self.current(s, attempt) {
            self.set(s, State::SigningIn { url: url.into(), code: code.map(str::to_string) });
        }
    }

    pub fn cancel_sign_in(&self, s: Service) {
        // As signing out: tokens from before may still be waiting to go.
        self.sign_out(s);
    }

    fn save(&self, s: Service, t: Tokens) -> Result<String> {
        keychain::write(keychain::ACCOUNT, s.id(), &serde_json::to_string(&t)?)?;
        let name = t.name.clone();
        self.keep(s, Some(t));
        Ok(name)
    }

    /// Signed out at once for the UI and the feeds; the tokens go as soon as
    /// nothing is using them.
    pub fn sign_out(&self, s: Service) {
        let attempt = self.new_attempt(s);
        self.set_error(s, None);
        self.set(s, State::SignedOut);
        *self.slot(s).channel.lock().unwrap() = None;
        // At once, in case Rec quits next. `forget` does it again after a
        // renewal that is under way and saves its tokens.
        let _ = keychain::remove(keychain::ACCOUNT, s.id());
        let me = self.clone();
        std::thread::spawn(move || me.forget(s, attempt));
    }

    fn forget(&self, s: Service, attempt: u64) {
        let mut slot = self.slot(s).tokens.lock().unwrap();
        // Signed in again meanwhile.
        if !self.current(s, attempt) {
            return;
        }
        let old = slot.take();
        let _ = keychain::remove(keychain::ACCOUNT, s.id());
        drop(slot);
        // Tell the platform too, so the tokens stop working.
        if let (Some(t), Ok(c)) = (old, self.client(s)) {
            let last = if t.refresh.is_empty() { t.access.clone() } else { t.refresh.clone() };
            std::thread::spawn(move || {
                let _ = match s {
                    Service::Twitch => twitch::revoke(&c, &t.access),
                    Service::YouTube => youtube::revoke(&last),
                    Service::Kick => kick::revoke(&c, &last),
                    Service::X => x::revoke(&c, &last),
                };
            });
        }
    }

    /// The app's own token, if it was entered (X).
    pub fn bearer(&self, s: Service) -> Option<String> {
        Client::load(s).map(|c| c.bearer).filter(|b| !b.is_empty())
    }

    /// The channel's ID and name.
    pub fn channel(&self, s: Service) -> Option<(String, String)> {
        self.slot(s).channel.lock().unwrap().clone()
    }

    /// A working access token, renewed if it is about to end (or if it is
    /// `rejected`, one the API just refused).
    pub fn token(&self, s: Service, rejected: Option<&str>) -> Result<String> {
        let mut slot = self.slot(s).tokens.lock().unwrap();
        let t = slot.as_ref().ok_or_else(|| anyhow!("sign in to {} first", s.name()))?;
        if t.expires > now() + 60 && rejected != Some(t.access.as_str()) {
            return Ok(t.access.clone());
        }
        let client = self.client(s)?;
        let r = match s {
            Service::Twitch => twitch::refresh(&client, &t.refresh)?,
            Service::YouTube => youtube::refresh(&client, &t.refresh)?,
            Service::Kick => kick::refresh(&client, &t.refresh)?,
            Service::X => x::refresh(&client, &t.refresh)?,
        };
        // Only a refusal ends the sign-in, not a server having trouble.
        if matches!(r.status, 400 | 401) {
            *slot = None;
            drop(slot);
            *self.slot(s).channel.lock().unwrap() = None;
            let _ = keychain::remove(keychain::ACCOUNT, s.id());
            self.set(s, State::SignedOut);
            let e = format!("your {} sign-in ended ({}). Sign in again", s.name(), r.message());
            self.set_error(s, Some(e.clone()));
            bail!(e);
        }
        let new = Tokens::from_json(&r.ok().with_context(|| format!("renewing the {} sign-in", s.name()))?, slot.as_ref())?;
        // Saved before anything uses it: the old refresh token is spent.
        keychain::write(keychain::ACCOUNT, s.id(), &serde_json::to_string(&new)?)?;
        let access = new.access.clone();
        *slot = Some(new);
        Ok(access)
    }

    /// Call an API as the signed-in person. A refused token is renewed once.
    pub fn call(&self, s: Service, method: &str, url: &str, body: Option<&Value>) -> Result<Response> {
        let client = self.client(s)?.id;
        let mut token = self.token(s, None)?;
        for last in [false, true] {
            let mut headers = vec![("Authorization", format!("Bearer {token}"))];
            if s == Service::Twitch {
                headers.push(("Client-Id", client.clone()));
            }
            let r = http::send(method, url, &headers, body)?;
            if r.status != 401 || last {
                return Ok(r);
            }
            token = self.token(s, Some(&token))?;
        }
        unreachable!()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_renewal_keeps_what_it_does_not_mention() {
        let first = serde_json::json!({"access_token": "a1", "refresh_token": "r1", "expires_in": 14000});
        let mut t = Tokens::from_json(&first, None).unwrap();
        (t.user, t.name) = ("42".into(), "Rec".into());
        // Google's renewals carry no refresh token, Twitch's a new one.
        let google = Tokens::from_json(&serde_json::json!({"access_token": "a2", "expires_in": 3599}), Some(&t)).unwrap();
        assert_eq!((google.access.as_str(), google.refresh.as_str(), google.name.as_str()), ("a2", "r1", "Rec"));
        let twitch = Tokens::from_json(&serde_json::json!({"access_token": "a3", "refresh_token": "r2", "expires_in": 14000}), Some(&t)).unwrap();
        assert_eq!((twitch.refresh.as_str(), twitch.user.as_str()), ("r2", "42"));
        assert!(twitch.expires > now() + 13_000);
        assert!(Tokens::from_json(&serde_json::json!({"error": "x"}), Some(&t)).is_err());
    }

    #[test]
    fn services_match_the_stream_destinations() {
        for s in Service::ALL {
            assert!(crate::live::SERVICES.iter().any(|(id, name, _)| *id == s.id() && *name == s.name()));
            assert_eq!(Service::of(s.id()), Some(s));
        }
        assert_eq!(Service::of("rtmp://localhost/live"), None);
    }
}
