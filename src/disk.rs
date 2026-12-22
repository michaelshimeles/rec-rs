//! Room on the disk for a recording. A full disk would break the file being
//! written, so Rec knows how long it can record and stops in time to save it.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::separate::Files;
use crate::writer::{AudioLayout, Codec, auto_bitrate};

/// Free space a recording always leaves.
const RESERVE: u64 = 1_000_000_000;

/// The reserve also covers this long at the recording's own rate.
const RESERVE_SECS: f64 = 15.0;

/// A recording needs room for at least this long to start.
const START_SECS: f64 = 60.0;

/// Times left at which Rec warns, in seconds.
const WARN_SECS: [f64; 2] = [30.0 * 60.0, 10.0 * 60.0];

/// Free bytes on the disk that holds `path` (the folder may not exist yet).
pub fn free(path: &Path) -> Option<u64> {
    let abs = std::path::absolute(path).ok()?;
    let dir = abs.ancestors().find(|p| p.exists())?;
    let c = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statfs(c.as_ptr(), &mut st) } == 0).then(|| st.f_bavail * st.f_bsize as u64)
}

/// Bytes per second a recording can use at most: its video at the set
/// bitrate and its audio. Quiet screens use much less.
#[allow(clippy::too_many_arguments)]
pub fn rate(size: (usize, usize), camera: (usize, usize), fps: u32, codec: Codec, bitrate: u64, files: Files, layout: AudioLayout, sources: usize) -> f64 {
    let video = |(w, h): (usize, usize), bitrate: u64| match codec {
        // Apple's ProRes 422 target: 147 Mb/s at 1080p29.97.
        Codec::Prores => 2.37 * (w * h) as f64 * fps as f64,
        _ => bitrate as f64,
    };
    // AAC at 256 kb/s a track (the mic's is 192).
    let tracks = match (sources, layout) {
        (2, AudioLayout::Both) => 3,
        (2, AudioLayout::Mix) => 1,
        (n, _) => n,
    };
    let mut bits = 0.0;
    if files.composed() {
        bits += video(size, bitrate) + tracks as f64 * 256_000.0;
    }
    if files.separate() {
        bits += video(size, bitrate) + tracks as f64 * 256_000.0;
        bits += video(camera, auto_bitrate(codec, camera.0, camera.1, fps)) + 256_000.0;
    }
    bits / 8.0
}

/// How long a recording at `rate` bytes per second can go on with `free`
/// bytes on the disk, in seconds.
pub fn secs_left(free: u64, rate: f64) -> f64 {
    let reserve = (RESERVE as f64).max(RESERVE_SECS * rate);
    ((free as f64 - reserve) / rate.max(1.0)).max(0.0)
}

/// Why a recording at `rate` can't start in `dir`, if it can't.
pub fn too_full(dir: &Path, rate: f64) -> Option<String> {
    let free = free(dir)?;
    (secs_left(free, rate) < START_SECS).then(|| format!("not enough disk space: {} free leaves less than a minute of recording at these settings", size(free)))
}

pub fn size(bytes: u64) -> String {
    let gb = bytes as f64 / 1e9;
    if gb >= 10.0 { format!("{gb:.0} GB") } else { format!("{gb:.1} GB") }
}

/// A time left, rounded down: "14 h", "2 h 30 min", "25 min".
pub fn duration(secs: f64) -> String {
    let min = (secs / 60.0) as u64;
    match (min / 60, min % 60) {
        (0, m) => format!("{m} min"),
        (h, m) if h < 10 && m >= 30 => format!("{h} h 30 min"),
        (h, _) if h >= 100 => "over 100 h".into(),
        (h, _) => format!("{h} h"),
    }
}

/// Watches the disk while a recording runs.
pub struct Watch {
    rate: f64,
    warned: usize,
}

#[derive(Debug, PartialEq)]
pub enum Room {
    Fine,
    /// Passed one of the warning marks.
    Low(f64),
    /// Stop now, while the file can still be saved.
    Full,
}

impl Watch {
    pub fn new(rate: f64) -> Watch {
        Watch { rate, warned: 0 }
    }

    pub fn check(&mut self, free: u64) -> Room {
        let left = secs_left(free, self.rate);
        if left <= 0.0 {
            return Room::Full;
        }
        let passed = WARN_SECS.iter().filter(|w| left < **w).count();
        if passed > self.warned {
            self.warned = passed;
            return Room::Low(left);
        }
        Room::Fine
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;

    #[test]
    fn rates_match_the_readme() {
        let r = |size, codec, files| rate(size, (1280, 720), 60, codec, auto_bitrate(codec, size.0, size.1, 60), files, AudioLayout::Both, 2) * 3600.0 / 1e9;
        // GB per hour at the default settings.
        assert!((r((1920, 1080), Codec::H264, Files::Composed) - 9.3).abs() < 0.2);
        assert!((r((3840, 2160), Codec::Hevc, Files::Composed) - 22.7).abs() < 0.3);
        // The screen again and the camera's own file.
        assert!(r((1920, 1080), Codec::H264, Files::Both) > 2.0 * r((1920, 1080), Codec::H264, Files::Composed));
        assert!(r((1920, 1080), Codec::Prores, Files::Composed) > 100.0);
    }

    #[test]
    fn stops_before_the_disk_is_full_and_warns_first() {
        let rate = 2.5e6; // 9 GB an hour
        let mut w = Watch::new(rate);
        assert_eq!(w.check(100 * GB), Room::Fine);
        // 4.5 GB is half an hour, above the reserve.
        assert!(matches!(w.check(5 * GB), Room::Low(s) if s < 1800.0));
        assert_eq!(w.check(5 * GB), Room::Fine, "each mark warns once");
        assert!(matches!(w.check(2 * GB), Room::Low(_)));
        assert_eq!(w.check(RESERVE), Room::Full);
        assert_eq!(w.check(0), Room::Full);
        // ProRes 4K60 writes about 150 MB/s: 15 s of that is the reserve.
        assert_eq!(Watch::new(1.5e8).check(2 * GB), Room::Full);
    }

    #[test]
    fn free_space_of_a_folder_that_is_not_there_yet() {
        let dir = std::env::temp_dir();
        assert!(free(&dir).unwrap() > 0);
        assert!(free(&dir.join("rec-rs-not-yet/deeper")).unwrap() > 0);
        assert!(too_full(&dir, 1e15).unwrap().contains("not enough disk space"));
        assert_eq!(too_full(&dir, 1.0), None);
    }

    #[test]
    fn durations() {
        assert_eq!(duration(25.0 * 60.0 + 59.0), "25 min");
        assert_eq!(duration(2.6 * 3600.0), "2 h 30 min");
        assert_eq!(duration(14.9 * 3600.0), "14 h");
        assert_eq!(duration(1e6), "over 100 h");
    }
}
