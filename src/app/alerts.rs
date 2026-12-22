//! Telling the person when a recording or a stream is in trouble while they
//! look at something else: a macOS notification with a sound, and a
//! bouncing Dock icon in case notifications are off.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use objc2::MainThreadMarker;
use objc2::runtime::Bool;
use objc2_app_kit::{NSApplication, NSRequestUserAttentionType};
use objc2_foundation::{NSBundle, NSError};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationRequest, UNNotificationSound, UNUserNotificationCenter,
};

use crate::util::ns;

/// The notification center, which only exists for an app bundle (asking for
/// it from a bare binary crashes). Self-tests don't notify anyone.
fn center() -> Option<objc2::rc::Retained<UNUserNotificationCenter>> {
    if std::env::var_os("REC_GUI_SELFTEST").is_some() {
        return None;
    }
    NSBundle::mainBundle().bundlePath().to_string().ends_with(".app").then(UNUserNotificationCenter::currentNotificationCenter)
}

/// Ask once whether Rec may show notifications; macOS remembers.
pub fn authorize() {
    if let Some(c) = center() {
        let done = block2::RcBlock::new(|_ok: Bool, _e: *mut NSError| {});
        c.requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound, &done);
    }
}

pub fn send(title: &str, body: &str) {
    eprintln!("rec: alert: {title}: {body}");
    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
        if !app.isActive() {
            app.requestUserAttention(NSRequestUserAttentionType::CriticalRequest);
        }
    }
    let Some(c) = center() else { return };
    let content = UNMutableNotificationContent::new();
    content.setTitle(&ns(title));
    content.setBody(&ns(body));
    content.setSound(Some(&UNNotificationSound::defaultSound()));
    let id = format!("rec-{:?}", Instant::now());
    let req = UNNotificationRequest::requestWithIdentifier_content_trigger(&ns(&id), &content, None);
    c.addNotificationRequest_withCompletionHandler(&req, None);
}

/// Things that can go down and come back. Each outage is told once, after a
/// grace period, and so is its end.
#[derive(Default)]
pub struct Outages {
    down: HashMap<String, (Instant, bool)>,
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum News {
    Down,
    Back,
}

impl Outages {
    /// `what` is up or down now. Returns what to tell, if anything.
    pub fn update(&mut self, what: &str, up: bool, grace: Duration, now: Instant) -> Option<News> {
        if up {
            return self.down.remove(what).filter(|(_, told)| *told).map(|_| News::Back);
        }
        let (since, told) = self.down.entry(what.to_string()).or_insert((now, false));
        if *told || now.duration_since(*since) < grace {
            return None;
        }
        *told = true;
        Some(News::Down)
    }

    /// Forget the ones that `keep` rejects (a stream that was stopped).
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.down.retain(|k, _| keep(k));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_each_outage_once_after_a_while() {
        let mut o = Outages::default();
        let t = Instant::now();
        let at = |s: u64| t + Duration::from_secs(s);
        let grace = Duration::from_secs(5);
        assert_eq!(o.update("YouTube", true, grace, at(0)), None);
        assert_eq!(o.update("YouTube", false, grace, at(1)), None);
        // A blip within the grace period is never mentioned.
        assert_eq!(o.update("YouTube", true, grace, at(3)), None);
        assert_eq!(o.update("YouTube", false, grace, at(10)), None);
        assert_eq!(o.update("Twitch", false, grace, at(12)), None);
        assert_eq!(o.update("YouTube", false, grace, at(15)), Some(News::Down));
        assert_eq!(o.update("YouTube", false, grace, at(60)), None);
        assert_eq!(o.update("YouTube", true, grace, at(61)), Some(News::Back));
        // A stream that was stopped isn't an outage.
        o.retain(|k| k != "Twitch");
        assert_eq!(o.update("Twitch", true, grace, at(70)), None);
    }
}
