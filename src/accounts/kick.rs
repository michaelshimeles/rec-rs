//! Kick: signing in through the browser, the stream key, the title, viewers
//! and chat messages. Kick sends its chat only to a public web address, so
//! it comes through a relay (`relay/`), where this Mac has a room of its own.

use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::http::{self, Response};
use super::{Accounts, Client, Service, Tokens, loopback};
use crate::live::keychain;

const ME: Service = Service::Kick;

/// Read who signed in and their channel, set the title, read the stream key,
/// and read and send chat.
const SCOPES: &str = "user:read channel:read channel:write streamkey:read chat:write events:subscribe";

/// Kick compares redirect URLs to the letter, so the port is fixed.
pub const CALLBACK_PORT: u16 = 43118;

/// By name: Kick's sign-in page changes 127.0.0.1 to localhost.
pub fn callback() -> String {
    format!("http://localhost:{CALLBACK_PORT}/callback")
}

fn id_url(path: &str) -> String {
    format!("{}/{path}", http::base("kick-id", "https://id.kick.com/oauth"))
}

pub fn api(path: &str) -> String {
    format!("{}/{path}", http::base("kick-api", "https://api.kick.com/public/v1"))
}

pub fn sign_in(a: &Accounts, c: &Client, attempt: u64, open: fn(&str)) -> Result<Tokens> {
    let page = loopback::Page::open(CALLBACK_PORT).context("another app uses the port Kick sends you back to")?;
    let redirect = callback();
    let url = format!(
        "{}?{}",
        id_url("authorize"),
        http::query(&[
            ("response_type", "code"),
            ("client_id", &c.id),
            ("redirect_uri", &redirect),
            ("scope", SCOPES),
            ("state", &page.state),
            ("code_challenge", &page.challenge()),
            ("code_challenge_method", "S256"),
        ])
    );
    a.waiting(ME, attempt, &url, None);
    open(&url);
    let code = page.wait("Kick", || a.current(ME, attempt))?;
    let fields = [
        ("grant_type", "authorization_code"),
        ("client_id", c.id.as_str()),
        ("client_secret", &c.secret),
        ("redirect_uri", &redirect),
        ("code_verifier", &page.verifier),
        ("code", &code),
    ];
    let mut t = Tokens::from_json(&http::form(&id_url("token"), &fields)?.ok().context("Kick")?, None)?;
    let headers = [("Authorization", format!("Bearer {}", t.access))];
    let me = http::send("GET", &api("users"), &headers, None)?.ok().context("Kick")?;
    t.user = me["data"][0]["user_id"].as_u64().context("Kick didn't say who signed in")?.to_string();
    t.name = me["data"][0]["name"].as_str().unwrap_or("Kick").into();
    Ok(t)
}

pub fn refresh(c: &Client, token: &str) -> Result<Response> {
    http::form(&id_url("token"), &[("grant_type", "refresh_token"), ("client_id", &c.id), ("client_secret", &c.secret), ("refresh_token", token)])
}

/// Ends the sign-in: Kick drops the access token along with the refresh token.
pub fn revoke(c: &Client, token: &str) -> Result<Response> {
    let auth = format!("Basic {}", http::base64(format!("{}:{}", c.id, c.secret).as_bytes()));
    http::form_with(&id_url("revoke"), &[("Authorization", auth)], &[("token", token), ("token_type_hint", "refresh_token")])
}

/// The channel's ID, which Kick's API takes as a number.
pub fn channel(a: &Accounts) -> Result<u64> {
    a.channel(ME).and_then(|(id, _)| id.parse().ok()).context("sign in to Kick first")
}

/// The signed-in person's channel, with its stream.
fn mine(a: &Accounts) -> Result<Value> {
    let mut r = a.call(ME, "GET", &api("channels"), None)?.ok().context("Kick channel")?;
    Ok(r["data"][0].take())
}

/// The stream key, after setting the title if there is one.
pub fn go_live(a: &Accounts, title: &str) -> Result<String> {
    if !title.is_empty() {
        set_title(a, title)?;
    }
    mine(a)?["stream"]["key"].as_str().filter(|k| !k.is_empty()).map(str::to_string).context("Kick sent no stream key")
}

pub fn set_title(a: &Accounts, title: &str) -> Result<()> {
    a.call(ME, "PATCH", &api("channels"), Some(&json!({"stream_title": title})))?.ok().context("Kick title").map(drop)
}

/// People watching, or None while Kick doesn't show the stream yet.
pub fn viewers(a: &Accounts) -> Result<Option<u64>> {
    let stream = &mine(a)?["stream"];
    Ok(stream["viewer_count"].as_u64().filter(|_| stream["is_live"] == true))
}

/// Send a chat message as the signed-in person, and return its ID.
pub fn say(a: &Accounts, text: &str) -> Result<String> {
    let r = a.call(ME, "POST", &api("chat"), Some(&json!({"type": "user", "broadcaster_user_id": channel(a)?, "content": text})))?.ok()?;
    if r["data"]["is_sent"] == false {
        bail!("Kick didn't accept the message");
    }
    Ok(r["data"]["message_id"].as_str().unwrap_or("").to_string())
}

/// Where the relay runs. Whoever builds Rec names it (`relay/README.md`).
fn relay() -> Option<String> {
    let url = http::base("relay", option_env!("REC_RELAY_URL").unwrap_or(""));
    (!url.is_empty()).then(|| url.trim_end_matches('/').to_string())
}

pub fn has_relay() -> bool {
    relay().is_some()
}

/// What opens this Mac's room at the relay, made the first time.
fn secret() -> Result<String> {
    const NAME: &str = "kick relay";
    // The settings window and the chat can both be first.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = keychain::read(keychain::ACCOUNT, NAME) {
        return Ok(s);
    }
    let s = http::random(32);
    keychain::write(keychain::ACCOUNT, NAME, &s)?;
    Ok(s)
}

/// The room's name follows from its secret and not the other way around, so
/// someone who sees the webhook URL can't read the chat with it.
fn room(secret: &str) -> String {
    http::base64url(&http::sha256(secret.as_bytes()))
}

/// The address to give Kick as the app's webhook URL.
pub fn webhook_url() -> Result<String> {
    let relay = relay().context("this build of Rec has no relay for Kick chat")?;
    Ok(format!("{relay}/kick/{}", room(&secret()?)))
}

/// The WebSocket the chat arrives on, and the secret it wants.
pub fn listen() -> Result<(String, String)> {
    let relay = relay().context("this build of Rec has no relay for Kick chat")?;
    Ok((format!("{}/listen", relay.replacen("http", "ws", 1)), secret()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `relay/src/index.ts` works out the same name.
    #[test]
    fn rooms() {
        let s = "A".repeat(43);
        assert_eq!(room(&s), "DwBzhbb51LfusnSGBa_hqYSgo7-j8BTQnip4TOnlzRo");
        assert_eq!(room(&http::random(32)).len(), 43);
        assert_eq!(http::random(32).len(), 43);
    }
}
