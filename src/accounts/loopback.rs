//! The end of a browser sign-in: the platform sends the browser back to a
//! port on this Mac that Rec listens on, with a code that only works with
//! the secret made here (PKCE).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};

use super::http;

pub struct Page {
    listener: TcpListener,
    /// Tells our sign-in from anyone else's visit.
    pub state: String,
    pub verifier: String,
}

impl Page {
    /// Listen on `port` (0 = any).
    pub fn open(port: u16) -> Result<Page> {
        Ok(Page { listener: TcpListener::bind(("127.0.0.1", port))?, state: http::random(16), verifier: http::random(48) })
    }

    pub fn port(&self) -> Result<u16> {
        Ok(self.listener.local_addr()?.port())
    }

    pub fn challenge(&self) -> String {
        http::base64url(&http::sha256(self.verifier.as_bytes()))
    }

    /// The code from the browser's visit.
    pub fn wait(&self, service: &str, wanted: impl Fn() -> bool) -> Result<String> {
        self.listener.set_nonblocking(true)?;
        let end = Instant::now() + Duration::from_secs(600);
        loop {
            if !wanted() {
                bail!("cancelled");
            }
            if Instant::now() > end {
                bail!("nobody finished signing in to {service}");
            }
            let Ok((mut c, _)) = self.listener.accept() else {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            };
            c.set_nonblocking(false)?;
            c.set_read_timeout(Some(Duration::from_secs(3)))?;
            let mut req = vec![];
            let mut buf = [0; 2048];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") && req.len() < 16_384 {
                match c.read(&mut buf) {
                    Ok(n) if n > 0 => req.extend_from_slice(&buf[..n]),
                    _ => break,
                }
            }
            let answer = parse(&String::from_utf8_lossy(&req), &self.state, service);
            let text = match &answer {
                Some(Ok(_)) => format!("Rec is signed in to {service}. You can close this page."),
                Some(Err(_)) => "Rec isn't signed in. You can close this page and try again in Rec.".into(),
                // The browser also asks for an icon.
                None => String::new(),
            };
            let body = format!("<!doctype html><meta charset=utf-8><title>Rec</title><body style=\"font:17px system-ui;margin:4em auto;max-width:30em\"><p>{text}");
            let status = if answer.is_some() { "200 OK" } else { "404 Not Found" };
            let _ = write!(c, "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            if let Some(a) = answer {
                return a;
            }
        }
    }
}

/// The code (or refusal) in the redirect's request. None for other requests
/// and for a visit that isn't from the sign-in started here.
fn parse(request: &str, state: &str, service: &str) -> Option<Result<String>> {
    let target = request.lines().next()?.split(' ').nth(1)?;
    let (_, q) = target.split_once('?')?;
    let get = |k: &str| q.split('&').filter_map(|p| p.split_once('=')).find(|(n, _)| *n == k).map(|(_, v)| http::decode(v));
    if get("state")? != state {
        return None;
    }
    if let Some(e) = get("error") {
        return Some(Err(anyhow!("{}", if e == "access_denied" { format!("you didn't allow Rec to use {service}") } else { e })));
    }
    get("code").map(Ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects() {
        let ok = "GET /?state=abc&code=4%2F0AeanS&scope=x HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        assert_eq!(parse(ok, "abc", "X").unwrap().unwrap(), "4/0AeanS");
        // Someone else's code is never taken.
        assert!(parse(ok, "other", "X").is_none());
        assert!(parse("GET /callback?code=4 HTTP/1.1", "abc", "X").is_none());
        assert!(parse("GET /favicon.ico HTTP/1.1", "abc", "X").is_none());
        let no = parse("GET /?error=access_denied&state=abc HTTP/1.1", "abc", "X").unwrap();
        assert_eq!(no.unwrap_err().to_string(), "you didn't allow Rec to use X");
    }
}
