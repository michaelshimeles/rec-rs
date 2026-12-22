//! App settings, persisted as JSON in ~/Library/Application Support/rec-rs.
//! The app turns them into the same `record` arguments the CLI takes, so
//! both share one code path (`crate::prepare`).

use std::collections::BTreeMap;
use std::path::PathBuf;

use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::camera::CamResolution;
use crate::compose::{PipSpec, Place, Scene, Shape};
use crate::look::Adjust;
use crate::mixer::Volume;
use crate::uvc::Control;
use crate::writer::{AudioLayout, Codec};

pub const RESOLUTIONS: [(&str, &str); 5] =
    [("720p", "720p"), ("1080p", "1080p"), ("1440p", "1440p"), ("4K", "4k"), ("Native", "native")];
pub const FPS: [u32; 5] = [24, 25, 30, 50, 60];

/// An app left out of display recordings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HiddenApp {
    /// Empty for an app without one; then `name` picks it.
    pub bundle_id: String,
    pub name: String,
}

/// A window left out of display recordings, and how the app names it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HiddenWindow {
    pub id: u32,
    pub label: String,
}

/// A stream destination: a service id from `live::SERVICES` or an rtmp(s)://
/// or WHIP http(s):// URL. Its key lives in the Keychain, never here.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamDest {
    pub dest: String,
    /// Go Live streams to every enabled destination at once.
    pub enabled: bool,
    /// The server to use for a service that gives each user their own (X).
    /// Empty = the service's usual one.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub server: String,
}

impl StreamDest {
    pub fn new(dest: &str, enabled: bool) -> StreamDest {
        StreamDest { dest: dest.into(), enabled, server: String::new() }
    }

    /// What to call it: the service's name, else the server's host.
    pub fn name(&self) -> String {
        match crate::live::SERVICES.iter().find(|(id, ..)| *id == self.dest) {
            Some((_, name, _)) => name.to_string(),
            None => crate::live::destination_name(&self.url()),
        }
    }

    /// The platform whose limits apply: the service's, whatever its server.
    pub fn platform(&self) -> crate::live::Platform {
        crate::live::platform(&if self.is_service() { crate::live::destination_url(&self.dest) } else { self.url() })
    }

    /// The ingest URL.
    pub fn url(&self) -> String {
        match self.server.trim() {
            "" => crate::live::destination_url(&self.dest),
            server => server.to_string(),
        }
    }

    pub fn is_service(&self) -> bool {
        crate::live::SERVICES.iter().any(|(id, ..)| *id == self.dest)
    }
}

/// One camera's picture settings. Saved per camera by its name: a USB
/// camera's unique ID includes the port it is plugged into.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CameraLook {
    /// Applied by Rec to the camera picture, in the preview and the
    /// recording alike.
    pub adjust: Adjust,
    /// Preview-only guides, never recorded: stripes over overexposed areas
    /// and a rule-of-thirds grid.
    pub zebras: bool,
    pub grid: bool,
    /// Set on the camera over USB (`uvc`) whenever it is attached; controls
    /// left out keep the camera's own value.
    pub hardware: BTreeMap<Control, i32>,
}

impl CameraLook {
    /// A DJI Osmo Pocket 3 as a studio webcam, after a camera consultant's
    /// settings: white balance at `kelvin` (5600 K daylight, sometimes
    /// 5000 K), tint, exposure, contrast and saturation ("Color: Normal")
    /// neutral, sharpness -1, autofocus, zebras and the grid on. Their
    /// noise reduction -1 means less than the camera's own, which Rec can't
    /// take away, so Rec's stays off. Zoom and roll (framing) are kept.
    pub fn osmo_studio(&self, kelvin: f64) -> CameraLook {
        let mut hardware = self.hardware.clone();
        hardware.remove(&Control::Focus);
        hardware.insert(Control::FocusAuto, 1);
        CameraLook {
            adjust: Adjust { temperature: kelvin, sharpness: -1.0, noise_reduction: 0.0, ..Adjust::NEUTRAL },
            zebras: true,
            grid: true,
            hardware,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub output_dir: PathBuf,
    /// "mov" or "mp4".
    pub container: String,
    /// The composed video, the screen and the camera as separate files, or
    /// both. Separate files need a camera scene.
    pub files: crate::separate::Files,
    /// Start a new file every this many minutes of recording; 0 = one file.
    pub split_minutes: u32,
    /// None = automatic (H.264 up to 1080p, HEVC above).
    pub codec: Option<Codec>,
    pub resolution: String,
    pub fps: u32,
    /// Mb/s; None = automatic.
    pub bitrate_mbps: Option<f64>,
    /// 1-based display number (`screen::displays` order).
    pub display: usize,
    /// `display` counts from the main display. False for a file from before
    /// 0.2.0, whose number is a place in macOS's own list, until the app has
    /// seen the displays and looked up the new number.
    pub main_display_first: bool,
    pub scene: Scene,
    /// Camera unique ID; None = system default.
    pub camera: Option<String>,
    /// The camera picture size to ask for.
    pub camera_resolution: CamResolution,
    /// Picture settings per camera, by camera name. Cameras at their
    /// defaults aren't listed.
    pub camera_looks: BTreeMap<String, CameraLook>,
    pub mic_enabled: bool,
    /// Microphone unique ID; None = system default.
    pub mic: Option<String>,
    /// The mic's display name, to find it again if its unique ID changes.
    pub mic_name: Option<String>,
    pub system_audio: bool,
    pub audio_tracks: AudioLayout,
    /// Fader levels in dB (`mixer::MIN_DB` is silence) and mutes. They
    /// change live, also while recording.
    pub system_gain_db: f32,
    pub mic_gain_db: f32,
    pub system_muted: bool,
    pub mic_muted: bool,
    pub pip_size: f64,
    pub pip_place: Place,
    pub pip_shape: Shape,
    pub pip_roundness: f64,
    pub pip_border: f64,
    pub pip_border_color: [u8; 3],
    pub pip_shadow: bool,
    pub mirror: bool,
    pub cursor: bool,
    pub clicks: bool,
    /// Preview at half resolution and 15 fps.
    pub preview_low_power: bool,
    /// Keep the last `replay_secs` of the live encode in memory.
    pub replay_enabled: bool,
    pub replay_secs: u32,
    /// Every service, then any custom servers. Go Live starts the enabled
    /// ones, all fed by the one live encode.
    pub stream_dests: Vec<StreamDest>,
    /// The stream's title, for the signed-in accounts.
    pub stream_title: String,
    pub youtube_visibility: crate::accounts::youtube::Visibility,
    /// Announce an X broadcast in a post, as X does by default.
    pub x_post: bool,
    /// The YouTube broadcast that is on, to go on with it if Rec quits
    /// before ending it.
    pub open_broadcast: Option<String>,
    /// The words on the cards, and how long "Starting soon" counts down
    /// (0 = it doesn't).
    pub soon_title: String,
    pub soon_minutes: u32,
    pub back_title: String,
    pub back_line: String,
    /// Go live behind the "Starting soon" card.
    pub start_with_card: bool,
    /// The chat window: over other apps, its text size, where replies go,
    /// and whether it was open.
    pub chat_on_top: bool,
    pub chat_size: f32,
    pub chat_to: crate::chat::To,
    pub chat_open: bool,
    /// Go Live also starts a recording, and Stop Streaming stops it.
    pub record_streams: bool,
    /// One live encode for every destination, at the lowest of their
    /// limits, instead of one for each quality.
    pub stream_shared: bool,
    /// Live encode (replay buffer and streams).
    pub live_resolution: String,
    pub stream_bitrate_kbps: u32,
    /// Use the platform's recommended bitrate (`live::preset`) instead of
    /// `stream_bitrate_kbps`.
    pub stream_bitrate_auto: bool,
    /// "auto" (HEVC for YouTube, else H.264), "h264" or "hevc".
    pub stream_codec: String,
    pub keyframe_secs: f64,
    pub stream_cbr: bool,
    pub stream_audio_kbps: u32,
    /// Window to record (ID from `rec-rs devices`); not persisted because
    /// window IDs change between launches.
    #[serde(skip)]
    pub window: Option<u32>,
    /// Apps left out of display recordings while they stay on screen.
    /// Changes apply live, also while recording.
    pub hidden_apps: Vec<HiddenApp>,
    /// Windows left out the same way; not persisted (see `window`).
    #[serde(skip)]
    pub hidden_windows: Vec<HiddenWindow>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            output_dir: default_output_dir(),
            container: "mov".into(),
            files: crate::separate::Files::Composed,
            split_minutes: 0,
            codec: None,
            resolution: "1080p".into(),
            fps: 60,
            bitrate_mbps: None,
            display: 1,
            main_display_first: true,
            scene: Scene::Screen,
            camera: None,
            camera_resolution: CamResolution::Hd720,
            camera_looks: BTreeMap::new(),
            mic_enabled: true,
            mic: None,
            mic_name: None,
            system_audio: true,
            audio_tracks: AudioLayout::Both,
            system_gain_db: 0.0,
            mic_gain_db: 0.0,
            system_muted: false,
            mic_muted: false,
            pip_size: PipSpec::default().size,
            pip_place: PipSpec::default().place,
            pip_shape: PipSpec::default().shape,
            pip_roundness: PipSpec::default().roundness,
            pip_border: 0.0,
            pip_border_color: [255, 255, 255],
            pip_shadow: false,
            mirror: true,
            cursor: true,
            clicks: false,
            preview_low_power: false,
            replay_enabled: false,
            replay_secs: 60,
            stream_dests: crate::live::SERVICES.iter().map(|(id, ..)| StreamDest::new(id, *id == "youtube")).collect(),
            stream_title: String::new(),
            youtube_visibility: Default::default(),
            x_post: true,
            open_broadcast: None,
            soon_title: "Starting soon".into(),
            soon_minutes: 5,
            back_title: "Be right back".into(),
            back_line: String::new(),
            start_with_card: false,
            chat_on_top: true,
            chat_size: 14.0,
            chat_to: Default::default(),
            chat_open: false,
            record_streams: false,
            stream_shared: false,
            live_resolution: "1080p".into(),
            stream_bitrate_kbps: 6000,
            stream_bitrate_auto: true,
            stream_codec: "auto".into(),
            keyframe_secs: 2.0,
            stream_cbr: true,
            stream_audio_kbps: 192,
            window: None,
            hidden_apps: vec![],
            hidden_windows: vec![],
        }
    }
}

/// `PREFIX-YYYY-MM-DD-HHMMSS.EXT` in local time.
pub fn timestamped(prefix: &str, ext: &str) -> String {
    let mut buf = [0u8; 64];
    let n = unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        libc::strftime(buf.as_mut_ptr() as *mut _, buf.len(), c"%Y-%m-%d-%H%M%S".as_ptr(), &tm)
    };
    format!("{prefix}-{}.{ext}", String::from_utf8_lossy(&buf[..n]))
}

pub fn default_output_dir() -> PathBuf {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Movies")).unwrap_or_default()
}

fn value<T: ValueEnum>(v: T) -> String {
    v.to_possible_value().map(|p| p.get_name().to_string()).unwrap_or_default()
}

impl Settings {
    /// $REC_SETTINGS, else ~/Library/Application Support/rec-rs/settings.json.
    pub fn path() -> PathBuf {
        if let Some(p) = std::env::var_os("REC_SETTINGS") {
            return PathBuf::from(p);
        }
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        home.join("Library/Application Support/rec-rs/settings.json")
    }

    pub fn load() -> Self {
        let mut s = std::fs::read_to_string(Self::path()).ok().and_then(|t| Self::from_json(&t)).unwrap_or_default();
        // 160 kb/s was the default live audio bitrate; 192 is now.
        if s.stream_audio_kbps == 160 {
            s.stream_audio_kbps = 192;
        }
        // REC_OUTPUT_DIR overrides the folder (self-tests keep files out of ~/Movies).
        if let Some(d) = std::env::var_os("REC_OUTPUT_DIR") {
            s.output_dir = PathBuf::from(d);
        }
        s
    }

    /// Parse a settings file. Files from before multi-destination streaming
    /// name one `stream_dest` ("youtube", "twitch" or "custom" with
    /// `stream_custom_url`): that one becomes the only enabled destination.
    /// Every service is listed, in `live::SERVICES` order, before any
    /// custom servers. A custom server that is X's becomes X.
    fn from_json(text: &str) -> Option<Settings> {
        let v: serde_json::Value = serde_json::from_str(text).ok()?;
        let mut s: Settings = serde_json::from_value(v.clone()).ok()?;
        if v.get("display").is_some() && v.get("main_display_first").is_none() {
            s.main_display_first = false;
        }
        if v.get("stream_dests").is_none()
            && let Some(old) = v.get("stream_dest").and_then(|d| d.as_str())
        {
            let custom = v.get("stream_custom_url").and_then(|u| u.as_str()).unwrap_or("").trim();
            for d in &mut s.stream_dests {
                d.enabled = d.dest == old;
            }
            if old == "custom" && !custom.is_empty() {
                s.stream_dests.push(StreamDest::new(custom, true));
            }
        }
        let mut dests: Vec<StreamDest> = crate::live::SERVICES
            .iter()
            .map(|(id, ..)| {
                s.stream_dests.iter().find(|d| d.dest == *id).cloned().unwrap_or_else(|| StreamDest::new(id, false))
            })
            .collect();
        let has_x = s.stream_dests.iter().any(|d| d.dest == "x");
        for d in s.stream_dests.iter().filter(|d| !d.is_service()) {
            let x = dests.iter_mut().find(|x| x.dest == "x" && x.server.is_empty() && !x.enabled && !has_x);
            match x.filter(|_| crate::live::platform(&d.dest) == crate::live::Platform::X) {
                // Its key is stored under this URL.
                Some(x) => (x.server, x.enabled) = (d.dest.trim().to_string(), d.enabled),
                None => dests.push(d.clone()),
            }
        }
        s.stream_dests = dests;
        Some(s)
    }

    pub fn save(&self) -> std::io::Result<()> {
        let p = Self::path();
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(p, serde_json::to_string_pretty(self).unwrap_or_default())
    }

    /// The camera overlay these settings describe.
    pub fn pip_spec(&self) -> PipSpec {
        PipSpec {
            size: self.pip_size,
            place: self.pip_place,
            shape: self.pip_shape,
            roundness: self.pip_roundness,
            border: self.pip_border,
            border_color: self.pip_border_color,
            shadow: self.pip_shadow,
            mirror: self.mirror,
        }
    }

    /// The picture settings of the camera called `name`.
    pub fn look(&self, name: &str) -> CameraLook {
        self.camera_looks.get(name).cloned().unwrap_or_default()
    }

    /// Save the picture settings of the camera called `name` (a camera at
    /// the defaults is taken off the list).
    pub fn set_look(&mut self, name: &str, look: CameraLook) {
        if look == CameraLook::default() {
            self.camera_looks.remove(name);
        } else {
            self.camera_looks.insert(name.to_string(), look);
        }
    }

    /// The [system, mic] fader levels.
    pub fn volumes(&self) -> [Volume; 2] {
        [
            Volume { db: self.system_gain_db, muted: self.system_muted },
            Volume { db: self.mic_gain_db, muted: self.mic_muted },
        ]
    }

    /// What a display capture leaves out (`--hide-app`, `--hide-window`).
    pub fn hide(&self) -> crate::screen::Hide {
        crate::screen::Hide {
            apps: self.hidden_apps.iter().map(|a| if a.bundle_id.is_empty() { a.name.clone() } else { a.bundle_id.clone() }).collect(),
            windows: self.hidden_windows.iter().map(|w| w.id).collect(),
        }
    }

    /// The settings that need a new capture session when they change. The
    /// overlay's look and position, the camera adjustments, the audio
    /// levels and the hidden apps and windows are applied live instead.
    pub fn capture_key(&self) -> Settings {
        let d = Settings::default();
        Settings {
            system_gain_db: d.system_gain_db,
            mic_gain_db: d.mic_gain_db,
            system_muted: d.system_muted,
            mic_muted: d.mic_muted,
            pip_size: d.pip_size,
            pip_place: d.pip_place,
            pip_shape: d.pip_shape,
            pip_roundness: d.pip_roundness,
            pip_border: d.pip_border,
            pip_border_color: d.pip_border_color,
            pip_shadow: d.pip_shadow,
            mirror: d.mirror,
            camera_looks: d.camera_looks.clone(),
            preview_low_power: d.preview_low_power,
            // Only recordings write files; the preview is the same.
            files: d.files,
            split_minutes: d.split_minutes,
            output_dir: d.output_dir.clone(),
            record_streams: d.record_streams,
            soon_title: d.soon_title.clone(),
            soon_minutes: d.soon_minutes,
            back_title: d.back_title.clone(),
            back_line: d.back_line.clone(),
            start_with_card: d.start_with_card,
            chat_on_top: d.chat_on_top,
            chat_size: d.chat_size,
            chat_to: d.chat_to,
            chat_open: d.chat_open,
            stream_title: d.stream_title.clone(),
            youtube_visibility: d.youtube_visibility,
            x_post: d.x_post,
            open_broadcast: d.open_broadcast.clone(),
            replay_enabled: d.replay_enabled,
            replay_secs: d.replay_secs,
            stream_dests: d.stream_dests.clone(),
            stream_shared: d.stream_shared,
            live_resolution: d.live_resolution.clone(),
            stream_bitrate_kbps: d.stream_bitrate_kbps,
            stream_bitrate_auto: d.stream_bitrate_auto,
            stream_codec: d.stream_codec.clone(),
            keyframe_secs: d.keyframe_secs,
            stream_cbr: d.stream_cbr,
            stream_audio_kbps: d.stream_audio_kbps,
            hidden_apps: d.hidden_apps.clone(),
            hidden_windows: d.hidden_windows.clone(),
            ..self.clone()
        }
    }

    /// The most a recording with these settings writes per second, in bytes,
    /// for a screen of this shape (width / height).
    pub fn bytes_per_sec(&self, aspect: f64) -> f64 {
        use crate::writer::{Codec, auto_bitrate};
        let height = match self.resolution.as_str() {
            "720p" => 720.0,
            "1440p" => 1440.0,
            "4k" => 2160.0,
            "native" => 2880.0,
            _ => 1080.0f64,
        };
        let width = (height * 16.0 / 9.0).min(height * aspect.max(0.1));
        let size = (width as usize, (width / aspect.max(0.1)) as usize);
        let codec = self.codec.unwrap_or(if size.0 * size.1 > 1920 * 1080 { Codec::Hevc } else { Codec::H264 });
        let bitrate = self.bitrate_mbps.map_or_else(|| auto_bitrate(codec, size.0, size.1, self.fps), |m| (m * 1e6) as u64);
        let files = if self.scene.uses_cam() { self.files } else { crate::separate::Files::Composed };
        let (w, h) = self.camera_resolution.size();
        let sources = self.system_audio as usize + self.mic_enabled as usize;
        crate::disk::rate(size, (w as usize, h as usize), self.fps, codec, bitrate, files, self.audio_tracks, sources)
    }

    /// The enabled destinations, without blanks or repeated servers.
    pub fn stream_targets(&self) -> Vec<StreamDest> {
        let mut out: Vec<StreamDest> = vec![];
        for d in self.stream_dests.iter().filter(|d| d.enabled) {
            if !d.url().is_empty() && !out.iter().any(|o| o.url() == d.url()) {
                out.push(d.clone());
            }
        }
        out
    }

    /// Their ingest URLs.
    pub fn stream_urls(&self) -> Vec<String> {
        self.stream_targets().iter().map(StreamDest::url).collect()
    }

    /// The encode for one destination: within its platform's limits, or
    /// within everyone's when they share one.
    pub fn live_config_for(&self, d: &StreamDest) -> crate::live::LiveConfig {
        if self.stream_shared { self.shared_config() } else { self.config_within(&[d.platform()]) }
    }

    /// The one encode that suits every enabled destination.
    fn shared_config(&self) -> crate::live::LiveConfig {
        self.config_within(&self.stream_targets().iter().map(StreamDest::platform).collect::<Vec<_>>())
    }

    /// The replay buffer's encode: the best one the destinations get, so it
    /// costs nothing extra while streaming.
    pub fn live_config(&self) -> crate::live::LiveConfig {
        let all = self.stream_targets().into_iter().map(|d| self.live_config_for(&d));
        all.max_by_key(|c| (c.height, c.bitrate)).unwrap_or_else(|| self.config_within(&[]))
    }

    /// What the enabled destinations take to upload, in bits per second.
    pub fn upload_rate(&self) -> u64 {
        self.stream_targets().iter().map(|d| self.live_config_for(d)).map(|c| c.bitrate + c.audio_bitrate as u64).sum()
    }

    /// The live encode these settings describe (sizes above the capture
    /// are clamped to it by the encoder): the limits, codec and recommended
    /// bitrate that suit every one of `platforms`, unless set by hand.
    fn config_within(&self, platforms: &[crate::live::Platform]) -> crate::live::LiveConfig {
        use crate::live::shared_preset;
        let height = match self.live_resolution.as_str() {
            "720p" => 720,
            "1440p" => 1440,
            "4k" => 2160,
            _ => 1080,
        };
        let (kbps, height, hevc) = shared_preset(platforms, height, self.fps.min(60), &self.stream_codec);
        let bitrate = if self.stream_bitrate_auto { kbps } else { self.stream_bitrate_kbps.clamp(500, 80_000) };
        crate::live::LiveConfig {
            width: height * 16 / 9,
            height,
            bitrate: bitrate as u64 * 1000,
            keyframe_secs: self.keyframe_secs.clamp(0.5, 4.0),
            cbr: self.stream_cbr,
            audio_bitrate: crate::live::shared_audio_kbps(platforms, self.stream_audio_kbps.clamp(64, 320)) * 1000,
            hevc,
        }
    }

    /// A fresh timestamped file in the output folder.
    pub fn new_output_file(&self) -> PathBuf {
        let ext = if self.container == "mp4" && self.codec != Some(Codec::Prores) { "mp4" } else { "mov" };
        self.output_dir.join(timestamped("rec", ext))
    }

    /// `rec-rs record` arguments for these settings (`output` None = preview).
    pub fn record_args(&self, output: Option<&std::path::Path>) -> Vec<String> {
        let mut a: Vec<String> = vec!["-q".into(), "-r".into(), self.resolution.clone()];
        a.extend(["--fps".into(), self.fps.to_string()]);
        a.extend(["--display".into(), self.display.to_string()]);
        if let Some(w) = self.window {
            a.extend(["--window".into(), w.to_string()]);
        } else {
            let hide = self.hide();
            for app in hide.apps {
                a.extend(["--hide-app".into(), app]);
            }
            for id in hide.windows {
                a.extend(["--hide-window".into(), id.to_string()]);
            }
        }
        if let Some(c) = self.codec {
            a.extend(["--codec".into(), value(c)]);
        }
        if let Some(b) = self.bitrate_mbps {
            a.extend(["--bitrate".into(), format!("{b}")]);
        }
        if let Some(o) = output {
            a.extend(["-o".into(), o.to_string_lossy().into_owned()]);
            if self.split_minutes > 0 {
                a.extend(["--split".into(), self.split_minutes.to_string()]);
            }
        }
        if self.scene.uses_cam() && self.files.separate() {
            a.push("--separate".into());
            if self.files.composed() {
                a.push("--composed".into());
            }
        }
        a.extend(["--scene".into(), value(self.scene)]);
        if self.scene.uses_cam() {
            a.extend(["--webcam".into(), self.camera.clone().unwrap_or_else(|| "default".into())]);
            a.extend(["--cam-resolution".into(), value(self.camera_resolution)]);
        }
        if !self.mic_enabled {
            a.push("--no-mic".into());
        } else if let Some(m) = &self.mic {
            a.extend(["--mic".into(), m.clone()]);
            if let Some(n) = &self.mic_name {
                a.extend(["--mic-name".into(), n.clone()]);
            }
        }
        if !self.system_audio {
            a.push("--no-system-audio".into());
        }
        a.extend(["--audio-tracks".into(), value(self.audio_tracks)]);
        a.extend(["--system-gain".into(), format!("{}", self.system_gain_db)]);
        a.extend(["--mic-gain".into(), format!("{}", self.mic_gain_db)]);
        a.extend(["--pip-size".into(), format!("{}", self.pip_size)]);
        match self.pip_place {
            Place::Corner(c) => a.extend(["--pip-corner".into(), value(c)]),
            Place::At([x, y]) => a.extend(["--pip-pos".into(), format!("{},{}", x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))]),
        }
        a.extend(["--pip-shape".into(), value(self.pip_shape)]);
        a.extend(["--pip-roundness".into(), format!("{}", self.pip_roundness)]);
        a.extend(["--pip-border".into(), format!("{}", self.pip_border)]);
        let [r, g, b] = self.pip_border_color;
        a.extend(["--pip-border-color".into(), format!("{r:02x}{g:02x}{b:02x}")]);
        if self.pip_shadow {
            a.push("--pip-shadow".into());
        }
        if !self.mirror {
            a.push("--no-mirror".into());
        }
        if !self.cursor {
            a.push("--no-cursor".into());
        }
        if self.clicks {
            a.push("--clicks".into());
        }
        a
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_roundtrip_and_defaults_for_missing_fields() {
        let mut s = Settings { codec: Some(Codec::Hevc), scene: Scene::Cam, bitrate_mbps: Some(40.0), ..Default::default() };
        s.window = Some(7);
        let t = serde_json::to_string(&s).unwrap();
        assert!(t.contains("\"hevc\"") && t.contains("\"cam\""));
        let back: Settings = serde_json::from_str(&t).unwrap();
        assert_eq!(back.window, None, "window IDs are not persisted");
        assert_eq!(Settings { window: None, ..s }, back);
        let partial: Settings = serde_json::from_str(r#"{"fps": 30}"#).unwrap();
        assert_eq!(partial.fps, 30);
        assert_eq!(partial.resolution, "1080p");
    }

    #[test]
    fn record_args_parse_with_the_cli() {
        let s = Settings {
            codec: Some(Codec::Prores),
            scene: Scene::ScreenCam,
            mic: Some("BuiltInMic".into()),
            system_gain_db: -6.0,
            window: Some(42),
            ..Default::default()
        };
        let args = s.record_args(Some(std::path::Path::new("/tmp/x.mov")));
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        crate::parse_record_args(&refs).expect("settings produce valid CLI arguments");
        assert!(args.windows(2).any(|w| w == ["--webcam", "default"]));
        assert!(args.windows(2).any(|w| w == ["--codec", "prores"]));
        assert!(args.windows(2).any(|w| w == ["--window", "42"]));
    }

    #[test]
    fn hidden_apps_and_windows_reach_the_cli_and_apply_live() {
        let s = Settings {
            hidden_apps: vec![
                HiddenApp { bundle_id: "com.apple.Notes".into(), name: "Notes".into() },
                HiddenApp { bundle_id: String::new(), name: "Teleprompter".into() },
            ],
            hidden_windows: vec![HiddenWindow { id: 77, label: "Chrome — Script".into() }],
            ..Default::default()
        };
        let args = s.record_args(None);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        crate::parse_record_args(&refs).expect("hide flags parse");
        assert!(args.windows(2).any(|w| w == ["--hide-app", "com.apple.Notes"]), "{args:?}");
        assert!(args.windows(2).any(|w| w == ["--hide-app", "Teleprompter"]), "{args:?}");
        assert!(args.windows(2).any(|w| w == ["--hide-window", "77"]), "{args:?}");
        assert_eq!(s.hide(), crate::screen::Hide { apps: vec!["com.apple.Notes".into(), "Teleprompter".into()], windows: vec![77] });
        // Changing them doesn't restart the capture: they're applied live.
        assert_eq!(s.capture_key(), Settings::default().capture_key());
        // Recording one window: nothing to hide, and --window takes no hide flags.
        let one = Settings { window: Some(5), ..s.clone() };
        let args = one.record_args(None);
        assert!(!args.iter().any(|a| a.starts_with("--hide")), "{args:?}");
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        crate::parse_record_args(&refs).unwrap();
        // Apps are kept across launches; window IDs are not.
        let back = Settings::from_json(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.hidden_apps, s.hidden_apps);
        assert!(back.hidden_windows.is_empty());
    }

    #[test]
    fn overlay_settings_round_trip_through_the_cli() {
        let s = Settings {
            scene: Scene::ScreenCam,
            pip_place: Place::At([0.3, 0.6]),
            pip_shape: Shape::Pill,
            pip_roundness: 0.7,
            pip_border: 6.0,
            pip_border_color: [10, 200, 30],
            pip_shadow: true,
            mirror: false,
            ..Default::default()
        };
        let args = s.record_args(None);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let opts = crate::parse_record_args(&refs).unwrap();
        assert_eq!(opts.pip_pos.as_deref(), Some("0.3,0.6"));
        assert_eq!(opts.pip_border_color, "0ac81e");
        assert!(opts.pip_shadow && opts.no_mirror);
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""pip_place":{"at":[0.3,0.6]}"#), "{json}");
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.pip_spec(), s.pip_spec());
    }

    #[test]
    fn overlay_changes_do_not_restart_capture() {
        let a = Settings::default();
        let b = Settings { pip_place: Place::At([0.1, 0.1]), pip_shape: Shape::Circle, pip_shadow: true, ..a.clone() };
        assert_eq!(a.capture_key(), b.capture_key());
        let c = Settings { fps: 30, ..a.clone() };
        assert_ne!(a.capture_key(), c.capture_key());
    }

    fn enabled(s: &Settings) -> Vec<&str> {
        s.stream_dests.iter().filter(|d| d.enabled).map(|d| d.dest.as_str()).collect()
    }

    #[test]
    fn single_stream_dest_of_older_files_migrates() {
        let s = Settings::from_json(r#"{"stream_dest": "twitch", "stream_custom_url": "rtmp://old/live"}"#).unwrap();
        assert_eq!(enabled(&s), ["twitch"]);
        assert_eq!(s.stream_dests.len(), crate::live::SERVICES.len(), "an unused custom URL is not kept");
        let s = Settings::from_json(r#"{"stream_dest": "custom", "stream_custom_url": " rtmp://host/live "}"#).unwrap();
        assert_eq!(enabled(&s), ["rtmp://host/live"]);
        assert_eq!(s.stream_urls(), ["rtmp://host/live"]);
        // No stream settings at all: the defaults (YouTube on).
        assert_eq!(enabled(&Settings::from_json("{}").unwrap()), ["youtube"]);
        // Saved again, the old fields are gone and the list stays.
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("stream_dest\"") && !json.contains("stream_custom_url"), "{json}");
        assert_eq!(Settings::from_json(&json).unwrap(), s);
    }

    #[test]
    fn every_service_is_listed_before_custom_servers() {
        let s = Settings::from_json(r#"{"stream_dests": [{"dest": "rtmp://a/live", "enabled": true}, {"dest": "kick", "enabled": true}]}"#).unwrap();
        let dests: Vec<&str> = s.stream_dests.iter().map(|d| d.dest.as_str()).collect();
        assert_eq!(dests, ["youtube", "twitch", "kick", "x", "rtmp://a/live"]);
        assert_eq!(enabled(&s), ["kick", "rtmp://a/live"]);
    }

    /// X was a custom server before it had a row of its own. It keeps its
    /// server, where its key is stored.
    #[test]
    fn a_custom_x_server_becomes_x() {
        let s = Settings::from_json(
            r#"{"stream_dests": [{"dest": "youtube", "enabled": true}, {"dest": "rtmps://va.pscp.tv:443/x", "enabled": true}, {"dest": "rtmp://a/live"}]}"#,
        )
        .unwrap();
        assert_eq!(enabled(&s), ["youtube", "x"]);
        assert_eq!(s.stream_urls()[1], "rtmps://va.pscp.tv:443/x");
        assert_eq!(s.stream_dests.len(), 5, "the other custom server stays");
        // Saved and loaded again, nothing moves.
        assert_eq!(Settings::from_json(&serde_json::to_string(&s).unwrap()).unwrap(), s);
        // The usual server isn't written down, so it can change later.
        assert!(!serde_json::to_string(&Settings::default()).unwrap().contains("server"));
        assert_eq!(StreamDest::new("x", true).url(), "rtmps://a.live.x.com:443/x");
        assert_eq!(StreamDest { server: "rtmps://1.2.3.4/x".into(), ..StreamDest::new("x", true) }.name(), "X");
    }

    #[test]
    fn go_live_targets_every_enabled_destination_once() {
        let d = StreamDest::new;
        let s = Settings {
            stream_dests: vec![
                d("youtube", true),
                d("twitch", true),
                d("kick", false),
                d("  ", true),
                d("rtmp://a/live", true),
                d("rtmp://a/live", true),
                d("https://b/whip", false),
            ],
            ..Default::default()
        };
        assert_eq!(s.stream_urls(), ["rtmps://a.rtmps.youtube.com:443/live2", "rtmps://live.twitch.tv:443/app", "rtmp://a/live"]);
    }

    #[test]
    fn a_shared_live_encode_fits_every_enabled_destination() {
        let only = |ids: &[&str]| Settings {
            stream_shared: true,
            fps: 60,
            live_resolution: "4k".into(),
            stream_dests: ids.iter().map(|id| StreamDest::new(id, true)).collect(),
            ..Default::default()
        };
        let c = only(&["youtube"]).live_config();
        assert_eq!((c.height, c.bitrate, c.hevc), (2160, 35_000_000, true));
        let c = only(&["youtube", "twitch", "kick"]).live_config();
        assert_eq!((c.width, c.height, c.bitrate, c.hevc), (1920, 1080, 6_000_000, false));
        let c = only(&["youtube", "kick"]).live_config();
        assert_eq!((c.height, c.bitrate, c.hevc), (1080, 8_000_000, false));
        assert_eq!(c.audio_bitrate, 192_000);
        let c = only(&["youtube", "x"]).live_config();
        assert_eq!((c.height, c.bitrate, c.hevc, c.audio_bitrate), (2160, 40_000_000, false, 128_000));
    }

    /// Twitch's limits no longer reach YouTube.
    #[test]
    fn each_destination_gets_its_own_quality() {
        let d = |id: &str| StreamDest::new(id, true);
        let s = Settings { fps: 60, live_resolution: "4k".into(), stream_dests: vec![d("youtube"), d("twitch"), d("x")], ..Default::default() };
        let of = |id: &str| {
            let c = s.live_config_for(&d(id));
            (c.height, c.bitrate / 1_000_000, c.hevc, c.audio_bitrate / 1000)
        };
        assert_eq!(of("youtube"), (2160, 35, true, 192));
        assert_eq!(of("twitch"), (1080, 6, false, 192));
        assert_eq!(of("x"), (2160, 40, false, 128));
        assert_eq!(s.live_config(), s.live_config_for(&d("x")), "the replay buffer shares the best one");
        assert_eq!(s.upload_rate(), 81_000_000 + 512_000);
        // At 1080p YouTube and a custom server want the same codec-wise only
        // with H.264 picked, and then they share an encode.
        let s = Settings { stream_codec: "h264".into(), live_resolution: "1080p".into(), ..s };
        assert_eq!(s.live_config_for(&d("youtube")), s.live_config_for(&d("rtmp://a/live")));
    }

    #[test]
    fn audio_levels_do_not_restart_capture() {
        let a = Settings::default();
        let b = Settings { system_gain_db: -12.0, mic_gain_db: 6.0, mic_muted: true, ..a.clone() };
        assert_eq!(a.capture_key(), b.capture_key());
        assert_eq!(b.volumes(), [Volume { db: -12.0, muted: false }, Volume { db: 6.0, muted: true }]);
        // Settings saved before mute existed load unmuted.
        let old: Settings = serde_json::from_str(r#"{"mic_gain_db": 3.5}"#).unwrap();
        assert_eq!(old.volumes()[1], Volume { db: 3.5, muted: false });
    }

    #[test]
    fn display_numbers_from_before_0_2_0_are_marked() {
        assert!(!Settings::from_json(SETTINGS_0_1_2).unwrap().main_display_first);
        assert!(Settings::from_json(r#"{"scene": "screen"}"#).unwrap().main_display_first, "no display was saved");
        let new = serde_json::to_string(&Settings { display: 2, ..Default::default() }).unwrap();
        let new = Settings::from_json(&new).unwrap();
        assert!(new.main_display_first && new.display == 2);
    }

    /// A settings file written by Rec 0.1.2, before camera resolution and
    /// camera looks existed.
    const SETTINGS_0_1_2: &str = r#"{
  "output_dir": "/Users/someone/Movies",
  "container": "mov",
  "codec": null,
  "resolution": "1080p",
  "fps": 60,
  "bitrate_mbps": null,
  "display": 1,
  "scene": "screen-cam",
  "camera": "0x1000002ca30023",
  "mic_enabled": true,
  "mic": null,
  "mic_name": null,
  "system_audio": true,
  "audio_tracks": "both",
  "system_gain_db": 0.0,
  "mic_gain_db": -3.0,
  "system_muted": false,
  "mic_muted": false,
  "pip_size": 0.22,
  "pip_place": {"corner": "bottom-right"},
  "pip_shape": "rounded",
  "pip_roundness": 0.2,
  "pip_border": 0.0,
  "pip_border_color": [255, 255, 255],
  "pip_shadow": false,
  "mirror": true,
  "cursor": true,
  "clicks": false,
  "preview_low_power": false,
  "replay_enabled": false,
  "replay_secs": 60,
  "stream_dests": [{"dest": "youtube", "enabled": true}, {"dest": "twitch", "enabled": false}, {"dest": "kick", "enabled": false}],
  "live_resolution": "1080p",
  "stream_bitrate_kbps": 6000,
  "stream_bitrate_auto": true,
  "stream_codec": "auto",
  "keyframe_secs": 2.0,
  "stream_cbr": true,
  "stream_audio_kbps": 192
}"#;

    #[test]
    fn older_settings_files_load_with_camera_defaults() {
        let s = Settings::from_json(SETTINGS_0_1_2).expect("an older file still loads");
        assert_eq!(s.camera.as_deref(), Some("0x1000002ca30023"));
        assert_eq!(s.mic_gain_db, -3.0);
        assert_eq!(s.camera_resolution, CamResolution::Hd720, "720p, as before");
        assert!(s.camera_looks.is_empty());
        assert!(s.look("OsmoPocket3").adjust.is_neutral());
        // A look saved with only some fields fills in the rest.
        let s = Settings::from_json(r#"{"camera_looks": {"OsmoPocket3": {"grid": true, "adjust": {"sharpness": -1}}}}"#).unwrap();
        let look = s.look("OsmoPocket3");
        assert!(look.grid && !look.zebras && look.hardware.is_empty());
        assert_eq!(look.adjust, Adjust { sharpness: -1.0, ..Adjust::NEUTRAL });
    }

    #[test]
    fn camera_looks_are_kept_per_camera() {
        let mut s = Settings::default();
        let osmo = CameraLook { adjust: Adjust { temperature: 5000.0, ..Adjust::NEUTRAL }, zebras: true, ..Default::default() };
        s.set_look("OsmoPocket3", osmo.clone());
        let mut mac = CameraLook::default();
        mac.adjust.exposure = 0.7;
        mac.hardware.insert(Control::Zoom, 150);
        s.set_look("MacBook Pro Camera", mac.clone());
        s.camera_resolution = CamResolution::Hd1080;
        let json = serde_json::to_string_pretty(&s).unwrap();
        assert!(json.contains(r#""camera_resolution": "1080p""#), "{json}");
        assert!(json.contains(r#""zoom": 150"#), "hardware controls by name: {json}");
        let back = Settings::from_json(&json).unwrap();
        assert_eq!(back.look("OsmoPocket3"), osmo);
        assert_eq!(back.look("MacBook Pro Camera"), mac);
        assert_eq!(back.look("Some Other Camera"), CameraLook::default());
        assert_eq!(back, s);
        // Back to the defaults: off the list.
        s.set_look("OsmoPocket3", CameraLook::default());
        assert_eq!(s.camera_looks.keys().collect::<Vec<_>>(), ["MacBook Pro Camera"]);
    }

    #[test]
    fn osmo_studio_preset() {
        let mut framed = CameraLook::default();
        framed.hardware.insert(Control::Zoom, 180);
        framed.hardware.insert(Control::FocusAuto, 0);
        framed.hardware.insert(Control::Focus, 900);
        framed.adjust.exposure = 1.0;
        let p = framed.osmo_studio(5600.0);
        let a = p.adjust;
        assert_eq!((a.temperature, a.tint, a.exposure, a.contrast, a.saturation), (5600.0, 0.0, 0.0, 0.0, 0.0));
        assert_eq!((a.sharpness, a.noise_reduction, a.brightness), (-1.0, 0.0, 0.0));
        assert!(p.zebras && p.grid);
        // Autofocus on, manual focus dropped, framing (zoom) kept.
        assert_eq!(p.hardware, BTreeMap::from([(Control::FocusAuto, 1), (Control::Zoom, 180)]));
        // 5600 K is the camera's own color: only the softening runs.
        assert_eq!(a.steps(), [crate::look::Step::Soften(0.7)]);
        let warm = CameraLook::default().osmo_studio(5000.0);
        assert_eq!(warm.adjust.temperature, 5000.0);
        assert_eq!(warm.adjust.steps().len(), 2, "white balance and softening");
    }

    #[test]
    fn camera_settings_and_restarts() {
        // Picture settings are live; the resolution needs a new session.
        let a = Settings { scene: Scene::Cam, ..Default::default() };
        let mut b = a.clone();
        b.set_look("OsmoPocket3", CameraLook::default().osmo_studio(5600.0));
        assert_eq!(a.capture_key(), b.capture_key());
        let c = Settings { camera_resolution: CamResolution::Hd1080, ..a.clone() };
        assert_ne!(a.capture_key(), c.capture_key());
        // The resolution reaches the CLI arguments.
        let args = c.record_args(None);
        assert!(args.windows(2).any(|w| w == ["--cam-resolution", "1080p"]), "{args:?}");
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let opts = crate::parse_record_args(&refs).unwrap();
        assert_eq!(opts.cam_resolution, CamResolution::Hd1080);
        // No camera, no camera arguments.
        let args = Settings::default().record_args(None);
        assert!(!args.iter().any(|a| a == "--cam-resolution"));
    }

    #[test]
    fn files_setting_is_saved_and_older_files_keep_one_video() {
        use crate::separate::Files;
        // Settings saved before the option load with the composed video only.
        let old = Settings::from_json(r#"{"scene": "screen-cam", "fps": 30}"#).unwrap();
        assert_eq!(old.files, Files::Composed);
        assert_eq!(old.fps, 30);
        assert!(!old.record_args(None).contains(&"--separate".to_string()));
        for files in [Files::Composed, Files::Separate, Files::Both] {
            let s = Settings { files, ..Default::default() };
            let json = serde_json::to_string(&s).unwrap();
            assert_eq!(Settings::from_json(&json).unwrap().files, files, "{json}");
        }
        let json = serde_json::to_string(&Settings { files: Files::Both, ..Default::default() }).unwrap();
        assert!(json.contains(r#""files":"both""#), "{json}");
    }

    #[test]
    fn separate_files_reach_the_cli_with_a_camera_scene() {
        use crate::separate::Files;
        let parse = |s: &Settings| {
            let args = s.record_args(Some(std::path::Path::new("/tmp/x.mov")));
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let a = crate::parse_record_args(&refs).unwrap();
            (a.separate, a.composed)
        };
        let s = Settings { scene: Scene::ScreenCam, files: Files::Separate, ..Default::default() };
        assert_eq!(parse(&s), (true, false));
        assert_eq!(parse(&Settings { files: Files::Both, ..s.clone() }), (true, true));
        assert_eq!(parse(&Settings { scene: Scene::Cam, ..s.clone() }), (true, false));
        // The Screen scene has no camera: one video, as before.
        assert_eq!(parse(&Settings { scene: Scene::Screen, ..s.clone() }), (false, false));
        // Changing it restarts nothing (the preview is the same).
        assert_eq!(s.capture_key(), Settings { files: Files::Composed, ..s.clone() }.capture_key());
    }

    #[test]
    fn prores_forces_mov() {
        let s = Settings { container: "mp4".into(), codec: Some(Codec::Prores), ..Default::default() };
        assert!(s.new_output_file().extension().unwrap() == "mov");
        let s = Settings { container: "mp4".into(), ..Default::default() };
        assert!(s.new_output_file().extension().unwrap() == "mp4");
    }
}
