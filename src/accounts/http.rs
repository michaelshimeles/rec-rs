//! JSON over HTTPS for the platforms' APIs.

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

/// Self-test hook: REC_TEST_API=http://127.0.0.1:PORT sends every API call
/// to a stand-in server (`scripts/fakeapis.py`), under /NAME.
pub fn base(name: &str, real: &str) -> String {
    match std::env::var("REC_TEST_API") {
        Ok(test) => format!("{test}/{name}"),
        Err(_) => real.to_string(),
    }
}

pub fn agent(timeout: Option<Duration>) -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).build())
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(timeout)
        .build()
        .into()
}

pub struct Response {
    pub status: u16,
    pub json: Value,
}

/// The API said no, and asking the same again won't change that (unlike a
/// failed connection or a server in trouble).
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

impl Response {
    /// The body, or the API's own words for what went wrong (`Refused` if
    /// it is for good).
    pub fn ok(self) -> Result<Value> {
        match self.status {
            200..300 => Ok(self.json),
            400..500 if !matches!(self.status, 408 | 409 | 425 | 429) => Err(Refused(self.message()).into()),
            _ => Err(anyhow!("{}", self.message())),
        }
    }

    pub fn message(&self) -> String {
        let j = &self.json;
        let text = [&j["error"]["message"], &j["error_description"], &j["message"], &j["detail"], &j["error"], &j["title"]].into_iter().find_map(Value::as_str);
        // Google's messages can carry links.
        let text = text.map(strip_tags).filter(|t| !t.is_empty());
        text.unwrap_or_else(|| format!("the server answered {}", self.status))
    }

    /// Google's reason for an error, such as `liveStreamingNotEnabled`.
    pub fn reason(&self) -> &str {
        self.json["error"]["errors"][0]["reason"].as_str().unwrap_or("")
    }
}

fn strip_tags(text: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in text.chars() {
        match c {
            '<' => tag = true,
            '>' => tag = false,
            c if !tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// One request. `body` is sent as JSON.
pub fn send(method: &str, url: &str, headers: &[(&str, String)], body: Option<&Value>) -> Result<Response> {
    let mut req = ureq::http::Request::builder().method(method).uri(url);
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    let text = body.map(Value::to_string).unwrap_or_default();
    if body.is_some() {
        req = req.header("Content-Type", "application/json");
    }
    finish(req.body(text)?, url)
}

/// POST form fields, as OAuth wants them.
pub fn form(url: &str, fields: &[(&str, &str)]) -> Result<Response> {
    form_with(url, &[], fields)
}

pub fn form_with(url: &str, headers: &[(&str, String)], fields: &[(&str, &str)]) -> Result<Response> {
    let mut req = ureq::http::Request::post(url).header("Content-Type", "application/x-www-form-urlencoded");
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    finish(req.body(query(fields))?, url)
}

fn finish(req: ureq::http::Request<String>, url: &str) -> Result<Response> {
    let host = url.split('/').nth(2).unwrap_or(url).to_string();
    let mut resp = agent(Some(Duration::from_secs(20))).run(req).with_context(|| format!("can't reach {host}"))?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    Ok(Response { status, json: serde_json::from_str(&text).unwrap_or(Value::Null) })
}

/// `a=1&b=2`, percent-encoded.
pub fn query(fields: &[(&str, &str)]) -> String {
    fields.iter().map(|(k, v)| format!("{}={}", encode(k), encode(v))).collect::<Vec<_>>().join("&")
}

pub fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (vec![], 0);
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() && hex(b[i + 1]).is_some() && hex(b[i + 2]).is_some() => {
                out.push(hex(b[i + 1]).unwrap() << 4 | hex(b[i + 2]).unwrap());
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Base64 as in HTTP's Basic authentication.
pub fn base64(data: &[u8]) -> String {
    let s = base64url(data).replace('-', "+").replace('_', "/");
    let pad = (4 - s.len() % 4) % 4;
    s + &"=".repeat(pad)
}

/// Base64 for URLs, without padding.
pub fn base64url(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() {
            out.push(ABC[(n >> (18 - 6 * i)) as usize & 63] as char);
        }
    }
    out
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    unsafe extern "C" {
        // CommonCrypto, in libSystem.
        fn CC_SHA256(data: *const u8, len: u32, md: *mut u8) -> *mut u8;
    }
    let mut out = [0; 32];
    unsafe { CC_SHA256(data.as_ptr(), data.len() as u32, out.as_mut_ptr()) };
    out
}

pub fn random(bytes: usize) -> String {
    let mut b = vec![0; bytes];
    getrandom::fill(&mut b).expect("random bytes");
    base64url(&b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings() {
        assert_eq!(query(&[("title", "Rust & Rec: día 1"), ("x", "a+b")]), "title=Rust%20%26%20Rec%3A%20d%C3%ADa%201&x=a%2Bb");
        assert_eq!(decode("4%2F0Ab+c%zz"), "4/0Ab c%zz");
        // The example of RFC 7636 (PKCE), appendix B.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(base64url(&sha256(verifier.as_bytes())), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert_eq!(base64(b"client:secret?>"), "Y2xpZW50OnNlY3JldD8+");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(random(32).len(), 43);
        assert_ne!(random(32), random(32));
    }

    #[test]
    fn errors_use_the_apis_words() {
        let r = |status, text: &str| Response { status, json: serde_json::from_str(text).unwrap_or(Value::Null) };
        let google = r(403, r#"{"error": {"code": 403, "message": "The user is not <a href=\"/x\">enabled</a> for live streaming.", "errors": [{"reason": "liveStreamingNotEnabled"}]}}"#);
        assert_eq!(google.reason(), "liveStreamingNotEnabled");
        assert_eq!(google.message(), "The user is not enabled for live streaming.");
        assert_eq!(r(400, r#"{"status": 400, "message": "Invalid refresh token"}"#).message(), "Invalid refresh token");
        assert_eq!(r(400, r#"{"error": "invalid_grant"}"#).message(), "invalid_grant");
        assert_eq!(r(502, "<html>").message(), "the server answered 502");
        assert!(r(204, "").ok().is_ok());
        let refused = |s| r(s, "").ok().unwrap_err().context("X").downcast_ref::<Refused>().is_some();
        assert!(refused(400) && refused(404) && !refused(429) && !refused(503) && !refused(409));
    }
}
