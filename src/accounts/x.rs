//! X: signing in through the browser, an ingest source, and a broadcast that
//! goes live with one click (the Livestream API). Without an account a
//! source's key can be pasted, and X's Live Studio starts the broadcast.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::http::{self, Refused, Response};
use super::{Accounts, Client, Service, Tokens, loopback};

const ME: Service = Service::X;

/// Sources, broadcasts and their chat, and a sign-in that lasts.
const SCOPES: &str = "broadcast.read broadcast.write tweet.read users.read offline.access";

/// X compares callback URLs to the letter, so the port is fixed.
pub const CALLBACK_PORT: u16 = 43117;

pub fn callback() -> String {
    format!("http://127.0.0.1:{CALLBACK_PORT}/callback")
}

pub fn api(path: &str) -> String {
    format!("{}/{path}", http::base("x-api", "https://api.x.com/2"))
}

/// Apps that can keep a secret send it; native apps have none.
fn auth(c: &Client) -> Vec<(&'static str, String)> {
    if c.secret.is_empty() {
        return vec![];
    }
    vec![("Authorization", format!("Basic {}", http::base64(format!("{}:{}", c.id, c.secret).as_bytes())))]
}

pub fn sign_in(a: &Accounts, c: &Client, attempt: u64, open: fn(&str)) -> Result<Tokens> {
    let page = loopback::Page::open(CALLBACK_PORT).context("another app uses the port X sends you back to")?;
    let redirect = callback();
    let url = format!(
        "{}?{}",
        http::base("x-auth", "https://x.com/i/oauth2/authorize"),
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
    let code = page.wait("X", || a.current(ME, attempt))?;
    let fields = [("client_id", c.id.as_str()), ("code", &code), ("code_verifier", &page.verifier), ("grant_type", "authorization_code"), ("redirect_uri", &redirect)];
    let mut t = Tokens::from_json(&http::form_with(&api("oauth2/token"), &auth(c), &fields)?.ok().context("X")?, None)?;
    let headers = [("Authorization", format!("Bearer {}", t.access))];
    let me = http::send("GET", &api("users/me"), &headers, None)?.ok().context("X")?;
    t.user = me["data"]["id"].as_str().context("X didn't say who signed in")?.into();
    t.name = format!("@{}", me["data"]["username"].as_str().unwrap_or("you"));
    Ok(t)
}

pub fn refresh(c: &Client, token: &str) -> Result<Response> {
    http::form_with(&api("oauth2/token"), &auth(c), &[("client_id", &c.id), ("grant_type", "refresh_token"), ("refresh_token", token)])
}

pub fn revoke(c: &Client, token: &str) -> Result<Response> {
    http::form_with(&api("oauth2/revoke"), &auth(c), &[("client_id", &c.id), ("token", token)])
}

fn call(a: &Accounts, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
    explain(a.call(ME, method, &api(path), body)?)
}

/// X's answer, or what its refusals mean for someone going live.
fn explain(r: Response) -> Result<Value> {
    match (r.status, r.json["type"].as_str().unwrap_or("")) {
        (403, t) if t.ends_with("client-forbidden") || t.ends_with("client-not-enrolled") => {
            Err(Refused("X hasn't given your app access to its Livestream API. Ask for it at developer.x.com, or sign out here and paste a key from Live Studio".into()).into())
        }
        (403, "about:blank") => Err(Refused("X doesn't let this account go live. It may need X Premium".into()).into()),
        (402, _) => Err(Refused("your X developer account has no credits left. Add some at console.x.com".into()).into()),
        _ => r.ok().context("X"),
    }
}

/// The ingest source Rec makes once and uses for every broadcast.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub id: String,
    pub url: String,
    pub key: String,
}

const SOURCE_NAME: &str = "Rec";

/// Rec's source, made the first time.
pub fn source(a: &Accounts) -> Result<Source> {
    let get = |v: &Value, what: &str| v.as_str().map(str::to_string).with_context(|| format!("X sent no {what}"));
    let list = call(a, "GET", "sources", None)?;
    if let Some(s) = list["data"].as_array().and_then(|l| l.iter().find(|s| s["name"] == SOURCE_NAME)) {
        let id = get(&s["id"], "source")?;
        let key = call(a, "GET", &format!("sources/{id}/stream_key"), None)?;
        return Ok(Source { url: get(&s["rtmps_url"], "server")?, key: get(&key["data"]["stream_key"], "stream key")?, id });
    }
    let region = call(a, "GET", "region", None).ok().and_then(|r| r["region"].as_str().map(str::to_string)).unwrap_or("us-east-1".into());
    let s = call(a, "POST", "sources", Some(&json!({"name": SOURCE_NAME, "region": region})))?;
    let s = &s["data"];
    Ok(Source { id: get(&s["id"], "source")?, url: get(&s["rtmps_url"], "server")?, key: get(&s["stream_key"], "stream key")? })
}

/// Go live from a source that is sending video, and return the broadcast. X
/// shows it to everyone at once. If the source is live already (Rec crashed,
/// say) X returns that broadcast. `post`: announce it in a post.
pub fn broadcast(a: &Accounts, source: &str, title: &str, post: bool, wanted: impl Fn() -> bool) -> Result<String> {
    let mut body = json!({"source_id": source, "should_not_tweet": !post});
    if !title.is_empty() {
        body["title"] = json!(title);
    }
    // X needs to have seen the video first, which takes it a few seconds.
    for _ in 0..30 {
        match call(a, "GET", &format!("sources/{source}"), None) {
            Ok(s) if s["data"]["is_stream_active"] == true => break,
            Err(e) if e.downcast_ref::<Refused>().is_some() => return Err(e),
            _ => {}
        }
        std::thread::sleep(Duration::from_secs(1));
        if !wanted() {
            bail!("cancelled");
        }
    }
    for wait in [2, 4, 8, 0] {
        let r = a.call(ME, "POST", &api("broadcasts"), Some(&body))?;
        // Not yet: no video, or X is busy.
        if matches!(r.status, 409 | 503) && wait > 0 {
            std::thread::sleep(Duration::from_secs(wait));
            continue;
        }
        return Ok(explain(r)?["data"]["id"].as_str().context("X made no broadcast")?.to_string());
    }
    unreachable!()
}

pub fn end(a: &Accounts, id: &str) -> Result<()> {
    call(a, "PUT", &format!("broadcasts/{id}/state"), Some(&json!({"state": "END"}))).map(drop)
}

pub fn set_title(a: &Accounts, id: &str, title: &str) -> Result<()> {
    call(a, "PUT", &format!("broadcasts/{id}"), Some(&json!({"title": title}))).map(drop)
}

/// People watching.
pub fn viewers(a: &Accounts, id: &str) -> Result<Option<u64>> {
    let b = call(a, "GET", &format!("broadcasts/{id}"), None)?;
    let n = &b["data"]["total_watching"];
    Ok(n.as_u64().or_else(|| n.as_str().and_then(|s| s.parse().ok())))
}

/// X's chat takes 140 characters.
const CHAT_MAX: usize = 140;

/// Send a chat message as the signed-in person.
pub fn say(a: &Accounts, id: &str, text: &str) -> Result<()> {
    if text.chars().count() > CHAT_MAX {
        bail!("X takes at most {CHAT_MAX} characters");
    }
    call(a, "POST", &format!("broadcasts/{id}/chat"), Some(&json!({"text": text}))).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_say_what_to_do() {
        let r = |status, json: Value| format!("{:#}", explain(Response { status, json }).unwrap_err());
        assert!(r(403, json!({"type": "https://api.twitter.com/2/problems/client-forbidden", "detail": "x"})).contains("Livestream API"));
        assert!(r(403, json!({"type": "about:blank", "title": "Forbidden"})).contains("Premium"));
        assert!(r(402, json!({})).contains("credits"));
        assert_eq!(r(400, json!({"type": "x", "title": "Invalid Request", "detail": "`region` isn't valid"})), "X: `region` isn't valid");
        assert!(explain(Response { status: 200, json: json!({"data": 1}) }).is_ok());
    }
}
