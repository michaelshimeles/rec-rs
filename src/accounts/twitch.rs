//! Twitch: signing in with a code, the stream key, the title and viewers.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::http::{self, Response};
use super::{Accounts, Client, Service, Tokens};

/// Read and send chat, read the stream key, set the title.
const SCOPES: &str = "user:read:chat user:write:chat channel:read:stream_key channel:manage:broadcast";

fn id_url(path: &str) -> String {
    format!("{}/{path}", http::base("twitch-id", "https://id.twitch.tv/oauth2"))
}

pub fn api(path: &str) -> String {
    format!("{}/{path}", http::base("twitch-api", "https://api.twitch.tv/helix"))
}

/// The device code flow: Twitch's page shows the code already filled in, and
/// Rec asks until the person has approved it. It needs no client secret.
pub fn sign_in(a: &Accounts, c: &Client, attempt: u64, open: fn(&str)) -> Result<Tokens> {
    let d = http::form(&id_url("device"), &[("client_id", &c.id), ("scopes", SCOPES)])?.ok().context("Twitch")?;
    let field = |k: &str| d[k].as_str().with_context(|| format!("Twitch sent no {k}"));
    let (device, code, url) = (field("device_code")?, field("user_code")?, field("verification_uri")?);
    a.waiting(Service::Twitch, attempt, url, Some(code));
    open(url);
    let every = Duration::from_secs(d["interval"].as_u64().unwrap_or(5).max(1));
    let end = std::time::Instant::now() + Duration::from_secs(d["expires_in"].as_u64().unwrap_or(1800));
    let grant = "urn:ietf:params:oauth:grant-type:device_code";
    while std::time::Instant::now() < end {
        std::thread::sleep(every);
        if !a.current(Service::Twitch, attempt) {
            bail!("cancelled");
        }
        let r = http::form(&id_url("token"), &[("client_id", &c.id), ("scopes", SCOPES), ("device_code", device), ("grant_type", grant)]);
        // A dropped connection isn't an answer.
        let Ok(r) = r else { continue };
        if r.status == 200 {
            let mut t = Tokens::from_json(&r.json, None)?;
            let headers = [("Authorization", format!("Bearer {}", t.access)), ("Client-Id", c.id.clone())];
            let me = http::send("GET", &api("users"), &headers, None)?.ok()?;
            t.user = me["data"][0]["id"].as_str().context("Twitch didn't say who signed in")?.into();
            t.name = me["data"][0]["display_name"].as_str().unwrap_or("Twitch").into();
            return Ok(t);
        }
        if !r.message().contains("authorization_pending") && r.status < 500 {
            bail!("Twitch: {}", r.message());
        }
    }
    bail!("the Twitch code ran out before it was approved")
}

pub fn refresh(c: &Client, token: &str) -> Result<Response> {
    let mut f = vec![("client_id", c.id.as_str()), ("grant_type", "refresh_token"), ("refresh_token", token)];
    if !c.secret.is_empty() {
        f.push(("client_secret", &c.secret));
    }
    http::form(&id_url("token"), &f)
}

pub fn revoke(c: &Client, token: &str) -> Result<Response> {
    http::form(&id_url("revoke"), &[("client_id", &c.id), ("token", token)])
}

fn channel(a: &Accounts) -> Result<String> {
    a.channel(Service::Twitch).map(|(id, _)| id).context("sign in to Twitch first")
}

/// The stream key, after setting the title if there is one.
pub fn go_live(a: &Accounts, title: &str) -> Result<String> {
    let me = channel(a)?;
    if !title.is_empty() {
        set_title(a, title)?;
    }
    let r = a.call(Service::Twitch, "GET", &api(&format!("streams/key?broadcaster_id={me}")), None)?.ok().context("Twitch stream key")?;
    Ok(r["data"][0]["stream_key"].as_str().context("Twitch sent no stream key")?.to_string())
}

/// Twitch titles hold 140 characters.
pub const TITLE_MAX: usize = 140;

pub fn set_title(a: &Accounts, title: &str) -> Result<()> {
    let me = channel(a)?;
    let title: String = title.chars().take(TITLE_MAX).collect();
    a.call(Service::Twitch, "PATCH", &api(&format!("channels?broadcaster_id={me}")), Some(&json!({"title": title})))?.ok().context("Twitch title")?;
    Ok(())
}

/// People watching, or None while Twitch doesn't show the stream yet.
pub fn viewers(a: &Accounts) -> Result<Option<u64>> {
    let me = channel(a)?;
    let r = a.call(Service::Twitch, "GET", &api(&format!("streams?user_id={me}")), None)?.ok()?;
    Ok(r["data"][0]["viewer_count"].as_u64())
}

/// Send a chat message as the signed-in person.
pub fn say(a: &Accounts, text: &str) -> Result<()> {
    let me = channel(a)?;
    let r = a.call(Service::Twitch, "POST", &api("chat/messages"), Some(&json!({"broadcaster_id": me, "sender_id": me, "message": text})))?.ok()?;
    let sent: &Value = &r["data"][0];
    if sent["is_sent"].as_bool() == Some(false) {
        bail!("{}", sent["drop_reason"]["message"].as_str().unwrap_or("Twitch didn't accept the message"));
    }
    Ok(())
}
