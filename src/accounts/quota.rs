//! YouTube gives each app a number of units a day, and a chat connection
//! costs some every few seconds. This counts what Rec has used, so the chat
//! can slow down before the day's units run out instead of stopping.

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// Units a new Google project gets each day.
const DAILY: u32 = 10_000;

/// Kept for going live, titles and viewer counts.
const KEPT: u32 = 500;

/// Units for a call, from Google's table.
pub fn cost(method: &str, path: &str) -> u32 {
    let name = path.split('?').next().unwrap_or("");
    match (method, name) {
        (_, "liveChat/messages/stream") => 5,
        ("POST", "liveChat/messages") => 20,
        _ => 1,
    }
}

#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
struct Used {
    /// Days since 1970 in California, where YouTube's day starts.
    day: u64,
    units: u32,
}

static USED: Mutex<Option<Used>> = Mutex::new(None);

fn file() -> PathBuf {
    crate::settings::Settings::path().with_file_name("youtube-quota.json")
}

/// Seconds California is behind UTC at Unix time `t`: 7 h from the second
/// Sunday of March to the first of November, else 8.
fn pacific_offset(t: u64) -> u64 {
    // The civil date of a day number (Howard Hinnant's algorithm).
    let days = (t - 8 * 3600) / 86_400;
    let z = days + 719_468;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    // Sunday is 0; day 0 was a Thursday. The latest Sunday up to today:
    let sunday = d as i64 - ((days + 4) % 7) as i64;
    let summer = match m {
        4..=10 => true,
        3 => sunday >= 8,
        11 => sunday < 1,
        _ => false,
    };
    if summer { 7 * 3600 } else { 8 * 3600 }
}

fn day(t: u64) -> u64 {
    (t - pacific_offset(t)) / 86_400
}

/// Seconds until the units come back.
pub fn secs_to_reset(t: u64) -> u64 {
    86_400 - (t - pacific_offset(t)) % 86_400
}

fn with<R>(t: u64, f: impl FnOnce(&mut Used) -> R) -> R {
    let mut u = USED.lock().unwrap_or_else(|e| e.into_inner());
    let used = u.get_or_insert_with(|| std::fs::read_to_string(file()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default());
    if used.day != day(t) {
        *used = Used { day: day(t), units: 0 };
    }
    f(used)
}

/// Count a call.
pub fn spend(units: u32) {
    with(super::now(), |u| {
        u.units += units;
        let _ = serde_json::to_string(u).map(|t| std::fs::write(file(), t));
    });
}

/// YouTube says there are none left.
pub fn exhausted() {
    with(super::now(), |u| u.units = u.units.max(DAILY));
}

fn left() -> u32 {
    with(super::now(), |u| DAILY.saturating_sub(u.units))
}

/// How long to wait before the next chat connection: `quiet` connections in
/// a row brought no message. An active chat reconnects at once. A quiet one
/// waits up to 15 s. Once most of the day's units are gone, the rest are
/// spread over the next 6 hours, or until they come back.
pub fn chat_wait(quiet: u32) -> f64 {
    wait_for(quiet, left(), secs_to_reset(super::now()))
}

fn wait_for(quiet: u32, left: u32, to_reset: u64) -> f64 {
    let idle = [0.0, 0.0, 2.0, 5.0, 10.0, 15.0][quiet.min(5) as usize];
    if left > DAILY * 4 / 10 {
        return idle;
    }
    let connections = (left.saturating_sub(KEPT) / 5).max(1) as f64;
    // YouTube holds each connection for about 10 s itself.
    let pace = to_reset.min(6 * 3600) as f64 / connections - 10.0;
    idle.max(pace).clamp(0.0, 120.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_start_at_midnight_in_california() {
        // 2026-12-22T07:59:59Z and 08:00:00Z: winter, UTC-8.
        let t = 1_797_926_400;
        assert_eq!(day(t) - day(t - 1), 1);
        assert_eq!((secs_to_reset(t - 1), secs_to_reset(t)), (1, 86_400));
        // 2026-07-01T07:00:00Z: summer, UTC-7.
        let t = 1_782_889_200;
        assert_eq!((secs_to_reset(t - 1), secs_to_reset(t)), (1, 86_400));
        // The changes of 2026: 8 March and 1 November.
        for (t, offset) in [(1_772_870_400, 8), (1_773_043_200, 7), (1_793_430_000, 7), (1_793_620_800, 8)] {
            assert_eq!(pacific_offset(t), offset * 3600, "{t}");
        }
    }

    #[test]
    fn chat_slows_down_before_the_units_run_out() {
        let day = 20 * 3600;
        // Plenty left: at once while people talk, slower when nobody does.
        assert_eq!(wait_for(0, 9000, day), 0.0);
        assert_eq!(wait_for(1, 9000, day), 0.0);
        assert_eq!(wait_for(9, 9000, day), 15.0);
        // Low: spread over 6 hours, also when people talk.
        let w = wait_for(0, 3500, day);
        assert!((w - 26.0).abs() < 0.1, "{w}");
        // The units left last that long: 600 connections of w + 10 s.
        assert!(600.0 * (w + 10.0) >= 6.0 * 3600.0 - 1.0);
        // They come back in ten minutes: no need to save.
        assert_eq!(wait_for(0, 1500, 600), 0.0);
        assert_eq!(wait_for(0, 0, day), 120.0);
    }

    #[test]
    fn costs() {
        assert_eq!(cost("GET", "liveChat/messages/stream?liveChatId=x"), 5);
        assert_eq!(cost("POST", "liveChat/messages?part=snippet"), 20);
        assert_eq!(cost("GET", "videos?id=x"), 1);
    }
}
