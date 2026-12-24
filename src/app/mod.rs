//! The app: a main window (live preview, sources, record/pause, timer,
//! level meters), a settings window and a menu bar item, in egui on wgpu
//! with a transparent titlebar and Inter (the paper-rs look). ⇧⌘R toggles
//! recording from anywhere; ⇧⌘S saves the replay buffer while it is on.
//!
//! One live encode (`crate::live`) is attached to every capture session:
//! it feeds the replay buffer and the streams, so they keep running across
//! preview and recording sessions and while the window is closed.

mod alerts;
mod chat_ui;
mod dock;
mod golive;
mod install;
mod macos;
mod menubar;
mod preview;
mod shot;
mod theme;
mod ui;
mod updater;
mod widgets;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowId};

use crate::compose::Scene;
use crate::record::{self, Session};
use crate::settings::Settings;
use crate::writer::Stats;

/// Things that happen to the app from menus, the hotkey, signals and
/// buttons; handled on the main thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    ToggleRecording,
    TogglePause,
    ShowWindow,
    ShowSettings,
    ShowChat,
    RevealLast,
    OpenFolder,
    SaveReplay,
    ToggleStream,
    /// Put up a card, or take it down.
    Cover(Option<Cover>),
    /// ⇧⌘B: "Be right back", or back.
    ToggleBack,
    /// Destinations were turned on or off while live.
    SyncStreams,
    /// Send the new title to everything that is live.
    UpdateTitle,
    /// Start Sparkle, queued at launch so it doesn't hold up the first frame.
    StartUpdater,
    CheckForUpdates,
    Quit,
}

/// Hotkey registration IDs.
const HOTKEY_RECORD: u32 = 1;
const HOTKEY_REPLAY: u32 = 2;
const HOTKEY_BACK: u32 = 3;

/// The cards that can cover the picture (see `card`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cover {
    /// "Starting soon", counting down to this host time in milliseconds
    /// (0 = no countdown).
    Soon(u64),
    /// "Be right back".
    Back,
}

static QUEUE: Mutex<Vec<Cmd>> = Mutex::new(Vec::new());
static PROXY: OnceLock<Mutex<EventLoopProxy<()>>> = OnceLock::new();
/// A capture device was plugged in or removed.
static DEVICES_CHANGED: AtomicBool = AtomicBool::new(false);

/// REC_GUI_BACKGROUND: open windows without taking focus from the app in
/// use (scripted runs and screenshots while someone works).
fn background() -> bool {
    std::env::var_os("REC_GUI_BACKGROUND").is_some()
}

/// Wake the event loop (from any thread).
fn wake() {
    if let Some(p) = PROXY.get() {
        let _ = p.lock().unwrap().send_event(());
    }
}

pub fn push(c: Cmd) {
    QUEUE.lock().unwrap().push(c);
    wake();
}

/// SIGINT (`rec-rs stop`) stops the recording; SIGTERM/SIGHUP quit after
/// saving it. SIGUSR1/2 (`rec-rs pause`/`resume`) use record's flags.
static SIG_STOP: AtomicBool = AtomicBool::new(false);
static SIG_QUIT: AtomicBool = AtomicBool::new(false);
extern "C" fn on_sigint(_: libc::c_int) {
    SIG_STOP.store(true, Ordering::SeqCst);
}
extern "C" fn on_sigterm(_: libc::c_int) {
    SIG_QUIT.store(true, Ordering::SeqCst);
}

/// One OS window rendered with egui.
struct Win {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    egui: egui_winit::State,
    ctx: egui::Context,
    renderer: egui_wgpu::Renderer,
    repaint_at: Option<Instant>,
    /// Fully covered, minimized or the screen locked: nothing would be
    /// presented, so don't draw.
    occluded: bool,
}

struct Gpu {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
}

/// Level meter state for one source.
#[derive(Default, Clone, Copy)]
pub struct Meter {
    /// Displayed level in dBFS (decays smoothly).
    pub db: f32,
    pub peak_db: f32,
    pub peak_at: Option<Instant>,
}

impl Meter {
    fn feed(&mut self, linear: f32, dt: f32) {
        let db = if linear <= 1e-5 { -90.0 } else { 20.0 * linear.log10() };
        self.db = db.max(self.db - 24.0 * dt).max(-90.0);
        if db >= self.peak_db || self.peak_at.is_none_or(|t| t.elapsed() > Duration::from_millis(1500)) {
            self.peak_db = db;
            self.peak_at = Some(Instant::now());
        }
    }
}

#[derive(Clone)]
pub struct Device {
    pub id: String,
    pub name: String,
}

/// A running stream to one destination.
pub struct Stream {
    /// Output ID in the live hub.
    pub id: u64,
    pub dest: crate::settings::StreamDest,
    pub url: String,
    pub status: Option<crate::live::OutputStatus>,
    /// It has been live at least once.
    pub was_live: bool,
    /// The YouTube broadcast Rec made for it.
    pub broadcast: Option<crate::accounts::youtube::Broadcast>,
    /// People watching, for signed-in accounts.
    pub viewers: Option<u64>,
    /// With an X account: the source, and the broadcast once it is on.
    x_source: Option<String>,
    pub x_broadcast: Option<String>,
    x_asked: bool,
    /// Set when this stream ends.
    stopped: Arc<AtomicBool>,
}

impl Stream {
    fn new(id: u64, r: golive::Ready) -> Stream {
        Stream {
            id,
            dest: r.dest,
            url: r.url,
            status: None,
            was_live: false,
            broadcast: r.broadcast,
            viewers: None,
            x_source: r.x_source,
            x_broadcast: None,
            x_asked: false,
            stopped: Arc::default(),
        }
    }

    /// X has the video, and its broadcast is still being started.
    pub fn starting_on_x(&self) -> bool {
        self.x_source.is_some() && self.x_broadcast.is_none()
    }
}

/// Everything the UI shows and edits.
pub struct State {
    pub settings: Settings,
    pub recording: Option<Session>,
    pub preview: Option<Session>,
    /// A running camera between sessions (preview -> recording -> preview),
    /// handed over so it never restarts dark (see `Session::take_camera`).
    spare_cam: Option<crate::camera::Camera>,
    /// Settings the running preview session was started with.
    preview_settings: Option<Settings>,
    pub finishing: bool,
    pub last_file: Option<PathBuf>,
    pub error: Option<String>,
    pub meters: [Meter; 2],
    pub displays: Vec<String>,
    pub windows: Vec<(u32, String)>,
    /// Other apps' titled windows and the apps with windows on screen, to
    /// pick from for "Hide from recording" (Rec's own are never recorded).
    pub hideable_windows: Vec<(u32, String)>,
    pub hideable_apps: Vec<crate::settings::HiddenApp>,
    pub cameras: Vec<Device>,
    pub mics: Vec<Device>,
    pub hotkey_ok: bool,
    /// The preview frame as a native (IOSurface-backed) egui texture.
    pub preview_tex: Option<egui::TextureId>,
    /// Its size in pixels.
    pub preview_px: [u32; 2],
    pub preview_aspect: f32,
    /// Preview frames shown (for the self-test).
    frames_shown: u64,
    /// UI requests handled after the frame.
    pub cmds: Vec<Cmd>,
    pub refresh_devices: bool,
    /// Overlay last sent to the running session.
    pip_applied: Option<crate::compose::PipSpec>,
    /// Audio levels last sent to the running session.
    volumes_applied: Option<[crate::mixer::Volume; 2]>,
    /// Camera adjustments last sent to the running session.
    adjust_applied: Option<crate::look::Adjust>,
    /// Hidden apps and windows last sent to the running session.
    hide_applied: Option<crate::screen::Hide>,
    /// The running session's camera: (unique ID, name).
    pub camera_in_use: Option<(String, String)>,
    /// The system's default camera's name (for "Default camera").
    pub default_camera: Option<String>,
    /// The running camera's hardware controls over USB.
    pub uvc: crate::uvc::Hardware,
    /// Camera aspect ratio from the running session (for drag hit-testing).
    pub cam_aspect: f64,
    pub permissions_missing: bool,
    /// The shared live encode (replay buffer, streams).
    pub live: Arc<crate::live::Live>,
    /// Replay buffer (seconds held, bytes) when on.
    pub replay_stats: Option<(f64, usize)>,
    /// ⇧⌘S is registered (it is only held while the replay buffer is on).
    pub replay_hotkey: Option<bool>,
    replay_saves: Vec<std::thread::JoinHandle<Result<PathBuf>>>,
    /// One per destination enabled at Go Live; empty when not streaming.
    pub streams: Vec<Stream>,
    /// Go Live is getting the destinations ready.
    pub going_live: bool,
    /// The title the live platforms show.
    pub title_sent: String,
    /// The YouTube and Twitch sign-ins.
    pub accounts: crate::accounts::Accounts,
    /// The card on screen, and what was last sent to the session.
    pub cover: Option<Cover>,
    card_applied: Option<Option<crate::card::Card>>,
    /// ⇧⌘B is registered (it is only held while streaming).
    pub back_hotkey: Option<bool>,
    /// The muted mic has been hearing someone talk for this long.
    muted_talk: f32,
    /// The platforms' chats, and the reply being typed.
    pub chat: crate::chat::Chat,
    pub chat_text: String,
    /// The IDs of `displays`, and the one the settings' number stands for: a
    /// number means another display once one is unplugged.
    display_ids: Vec<u32>,
    display_picked: Option<(usize, u32)>,
    /// App registrations being typed in the settings.
    pub client_inputs: [crate::accounts::Client; crate::accounts::COUNT],
    /// The service whose app registration is being replaced.
    pub client_edit: Option<crate::accounts::Service>,
    /// Stream keys being typed, by destination URL; moved to the Keychain
    /// on save and cleared.
    pub key_inputs: std::collections::HashMap<String, String>,
    /// Whether the Keychain has a key, by destination URL.
    key_saved: std::collections::HashMap<String, bool>,
    /// A short confirmation (replay saved) and when it was shown.
    pub notice: Option<(String, Instant)>,
    /// The mic the running session opened (None = system default), and the
    /// device fallback warning last shown, so it isn't repeated on restarts.
    mic_in_use: Option<Option<String>>,
    mic_warned: Option<String>,
    /// The device that mic is, while it is connected.
    mic_device: Option<String>,
    /// The recording's camera was unplugged.
    camera_away: bool,
    /// Why the screen capture is down, while it is (see `capture`).
    pub interrupted: Option<String>,
    /// Recording time left on the output disk at the current settings.
    pub disk_left: Option<f64>,
}

impl State {
    /// Whether the Keychain holds a stream key for the destination `url`
    /// (looked up once per URL).
    pub fn has_stream_key(&mut self, url: &str) -> bool {
        if url.is_empty() {
            return false;
        }
        *self.key_saved.entry(url.to_string()).or_insert_with(|| crate::live::keychain::get(url).is_some())
    }

    /// Whether a destination can start: its account is signed in, or its key
    /// is saved (a WHIP server may need none).
    pub fn can_stream_to(&mut self, d: &crate::settings::StreamDest) -> bool {
        let account = crate::accounts::Service::of(&d.dest).is_some_and(|s| self.accounts.signed_in(s));
        account || d.url().starts_with("http") || std::env::var_os("REC_STREAM_KEY").is_some() || self.has_stream_key(&d.url())
    }

    /// Store the key typed for `url` in the Keychain and forget it.
    pub fn save_stream_key(&mut self, url: &str) {
        let key = self.key_inputs.remove(url).unwrap_or_default();
        let key = key.trim();
        if url.is_empty() || key.is_empty() {
            return;
        }
        match crate::live::keychain::set(url, key) {
            Ok(()) => {
                self.key_saved.insert(url.to_string(), true);
            }
            Err(e) => self.error = Some(format!("Could not save the stream key: {e:#}")),
        }
    }

    pub fn delete_stream_key(&mut self, url: &str) {
        let _ = crate::live::keychain::delete(url);
        self.key_saved.insert(url.to_string(), false);
    }

    /// "Starting soon", counting down from now.
    pub fn soon(&self) -> Cover {
        let min = self.settings.soon_minutes as f64;
        Cover::Soon(if min > 0.0 { ((crate::util::secs(crate::util::host_now()) + min * 60.0) * 1000.0) as u64 } else { 0 })
    }

    /// The card to show, with the words from the settings.
    pub fn card(&self) -> Option<crate::card::Card> {
        let s = &self.settings;
        Some(match self.cover? {
            Cover::Soon(until) => {
                crate::card::Card { title: s.soon_title.clone(), line: String::new(), until: (until > 0).then_some(until as f64 / 1000.0) }
            }
            Cover::Back => crate::card::Card { title: s.back_title.clone(), line: s.back_line.clone(), until: None },
        })
    }

    /// Send the card to the running session if it changed.
    fn apply_card(&mut self) {
        let card = self.card();
        let Some(sess) = self.recording.as_ref().or(self.preview.as_ref()) else {
            self.card_applied = None;
            return;
        };
        if self.card_applied.as_ref() != Some(&card) {
            sess.set_card(card.clone());
            self.card_applied = Some(card);
        }
    }

    /// Everyone watching the streams that say, if any do.
    pub fn viewers(&self) -> Option<u64> {
        self.streams.iter().filter_map(|s| s.viewers).reduce(|a, b| a + b)
    }

    /// The mic is on in the settings but muted while people could hear it.
    pub fn muted_live(&self) -> bool {
        (self.streaming() || self.recording.is_some()) && self.settings.mic_enabled && self.settings.mic_muted && self.cover.is_none()
    }

    /// The broadcasts Rec made, for their chats.
    fn broadcasts(&self) -> crate::chat::Broadcasts {
        crate::chat::Broadcasts {
            youtube: self.streams.iter().filter_map(|s| s.broadcast.as_ref()).find_map(|b| b.chat.clone()),
            x: self.streams.iter().find_map(|s| s.x_broadcast.clone()),
        }
    }

    /// Send a chat message.
    pub fn say(&self, to: crate::chat::To, text: String) {
        self.chat.say(&self.accounts, to, self.broadcasts(), text);
    }

    pub fn streaming(&self) -> bool {
        !self.streams.is_empty()
    }

    pub fn is_paused(&self) -> bool {
        self.recording.as_ref().is_some_and(|s| s.is_paused())
    }

    /// Recorded time (excluding pauses) of the running recording.
    pub fn clock(&self) -> String {
        self.recording.as_ref().map(|s| record::clock(s.recorded_secs())).unwrap_or_default()
    }

    /// Send the overlay settings to the running session if they changed:
    /// moving or restyling the camera is live in the preview and the file.
    pub fn apply_pip(&mut self) {
        let Some(sess) = self.recording.as_ref().or(self.preview.as_ref()) else {
            self.pip_applied = None;
            return;
        };
        if let Some(a) = sess.cam_aspect() {
            self.cam_aspect = a;
        }
        let spec = self.settings.pip_spec();
        if self.pip_applied.as_ref() != Some(&spec) {
            sess.set_pip(spec.clone());
            self.pip_applied = Some(spec);
        }
    }

    /// Send the fader levels to the running session if they changed: the
    /// preview's meters, the file and the live encode follow at once.
    pub fn apply_volumes(&mut self) {
        let Some(sess) = self.recording.as_ref().or(self.preview.as_ref()) else {
            self.volumes_applied = None;
            return;
        };
        let v = self.settings.volumes();
        if self.volumes_applied != Some(v) {
            sess.set_volumes(v);
            self.volumes_applied = Some(v);
        }
    }

    /// Send the hidden apps and windows to the running session if they
    /// changed: the preview, the file and the stream leave them out within
    /// a frame or two, without a restart.
    pub fn apply_hide(&mut self) {
        let Some(sess) = self.recording.as_ref().or(self.preview.as_ref()) else {
            self.hide_applied = None;
            return;
        };
        let h = self.settings.hide();
        if self.hide_applied.as_ref() != Some(&h) {
            sess.set_hide(&h);
            self.hide_applied = Some(h);
        }
    }

    /// Keep the running camera in step with its saved picture settings:
    /// the software adjustments go to the session (live in the preview,
    /// the file and the stream), and its hardware controls are opened (and
    /// saved values set) for the UI.
    pub fn apply_camera(&mut self) {
        let sess = self.recording.as_ref().or(self.preview.as_ref());
        self.camera_in_use = sess.and_then(|s| s.camera()).map(|(id, name)| (id.to_string(), name.to_string()));
        let (Some(sess), Some((id, name))) = (sess, &self.camera_in_use) else {
            self.adjust_applied = None;
            self.uvc.detach();
            return;
        };
        let look = self.settings.look(name);
        if self.adjust_applied != Some(look.adjust) {
            sess.set_cam_adjust(&look.adjust);
            self.adjust_applied = Some(look.adjust);
        }
        self.uvc.attach(id, &look.hardware);
    }

    /// The camera whose picture settings the app shows: the running one,
    /// else the selected one.
    pub fn look_camera(&self) -> Option<String> {
        if let Some((_, name)) = &self.camera_in_use {
            return Some(name.clone());
        }
        match &self.settings.camera {
            Some(id) => self.cameras.iter().find(|d| &d.id == id).map(|d| d.name.clone()),
            None => self.default_camera.clone(),
        }
    }

    /// Whether the recording can switch to `scene` at once. A camera scene in
    /// a recording that began without a camera starts it first (`add_camera`).
    pub fn can_switch_live(&self, scene: Scene) -> bool {
        !scene.uses_cam() || self.recording.as_ref().is_some_and(|s| s.has_camera())
    }
}

/// The setting keeps pointing at the display that was picked when the numbers
/// change: at its new number, or at 0 while it isn't connected. The running
/// capture goes on, since it is the same display.
fn renumber_display(st: &mut State) {
    let old = st.settings.display;
    let Some(now) = new_number(&st.display_ids, old, st.display_picked) else { return };
    st.settings.display = now;
    st.display_picked = st.display_picked.map(|(_, id)| (now, id));
    if let Some(p) = st.preview_settings.as_mut().filter(|p| p.display == old) {
        p.display = now;
    }
}

/// The number of the picked display in a new list, or 0 if it isn't there.
/// None: nothing to go by (no list, or another number was picked since).
fn new_number(ids: &[u32], old: usize, picked: Option<(usize, u32)>) -> Option<usize> {
    let (_, id) = picked.filter(|(n, _)| *n == old && !ids.is_empty())?;
    Some(ids.iter().position(|d| *d == id).map_or(0, |i| i + 1))
}

/// The number of the display that Rec up to 0.1.3 called `old`, its place in
/// macOS's list. An update must not switch anyone to another screen. `listed`
/// has those places in today's order. The number stays if it isn't connected.
fn number_from_listed(listed: &[usize], old: usize) -> usize {
    listed.iter().position(|l| *l == old).map_or(old, |i| i + 1)
}

/// The number (from 1) of the display to capture now: `wanted` as the person
/// picked it from `listed`, found again among the ones `connected` now (both
/// are IDs). `picked` is what an earlier capture settled on. None: it isn't
/// connected.
fn find_display(connected: &[u32], listed: &[u32], wanted: usize, picked: Option<(usize, u32)>) -> Option<(usize, u32)> {
    let id = match picked {
        Some((n, id)) if n == wanted => id,
        _ => *listed.get(wanted.checked_sub(1)?)?,
    };
    connected.iter().position(|c| *c == id).map(|i| (i + 1, id))
}

/// Follow someone talking into a muted mic: the seconds so far (negative
/// once told) with `dt` more at `db`, and whether to tell them now. Speech is
/// about -30 dB; a cough or a door doesn't last long enough.
fn muted_talk(so_far: f32, db: f32, dt: f32) -> (f32, bool) {
    if so_far < 0.0 {
        return (so_far, false);
    }
    let t = if db > -38.0 { so_far + dt } else { (so_far - dt * 0.5).max(0.0) };
    if t > 2.5 { (-1.0, true) } else { (t, false) }
}

/// `text` with its first letter in upper case.
fn capitalized(text: &str) -> String {
    let mut c = text.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// A finalized recording: (file, outcome).
type Finished = (PathBuf, Result<Stats, String>);

/// Rec's windows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Which {
    Main,
    Settings,
    Chat,
}

struct App {
    gpu: Option<Gpu>,
    main: Option<Win>,
    settings_win: Option<Win>,
    chat_win: Option<Win>,
    /// The chat window's place, applied when it changes.
    chat_floats: bool,
    main_visible: bool,
    st: State,
    menubar: Option<menubar::MenuBar>,
    _main_menu: Option<objc2::rc::Retained<menubar::Target>>,
    scaler: preview::Scaler,
    /// Textures of the last preview frames (egui may still draw them).
    preview_textures: std::collections::VecDeque<wgpu::Texture>,
    last_tick: Instant,
    last_meter: Instant,
    start_recording: bool,
    launched: Instant,
    menu_shown: bool,
    selftest: Option<SelfTest>,
    finished: Arc<Mutex<Option<Finished>>>,
    /// The recording being saved has let go of the screen and the camera.
    released: Arc<AtomicBool>,
    /// A capture that couldn't start is tried again from here on, after a
    /// wait that grows.
    retry_at: Instant,
    retry_wait: Duration,
    /// The error on screen is a capture that couldn't start.
    start_failed: bool,
    /// Screen sharing was stopped from macOS's menu: nothing captures again
    /// until the person dismisses the message or starts something.
    halted: bool,
    /// Go Live started the running recording.
    recording_the_stream: bool,
    /// Keeps the display awake while recording or streaming.
    awake: Option<crate::awake::DisplayAwake>,
    outages: alerts::Outages,
    disk_at: Option<Instant>,
    shot: Option<shot::Shot>,
    /// A camera starting for the recording that is running.
    late_camera: Option<std::sync::mpsc::Receiver<Result<record::LateCamera>>>,
    viewers_at: Option<Instant>,
    preparing: Option<golive::Preparing>,
    /// YouTube broadcasts that are being ended: never go on in one of them.
    ending: Vec<String>,
    /// Go Live put up the card that is on.
    card_by_golive: bool,
    /// The card that "Be right back" took the place of.
    under_back: Option<Cover>,
    /// Look for viewers more often until then.
    viewers_soon: Instant,
}

/// Longest wait between attempts to start a capture that failed.
const RETRY_MAX: Duration = Duration::from_secs(15);

/// A stream or the screen capture may be down this long before Rec says so.
const OUTAGE_GRACE: Duration = Duration::from_secs(5);

/// Fill the display picker, and keep the setting on the display it was on.
fn list_displays(st: &mut State, displays: &[crate::screen::DisplayInfo]) {
    st.displays = displays.iter().enumerate().map(|(i, d)| format!("Display {} — {}×{}", i + 1, d.pixels.0, d.pixels.1)).collect();
    st.display_ids = displays.iter().map(|d| d.id).collect();
    if !st.settings.main_display_first && !displays.is_empty() {
        let listed: Vec<usize> = displays.iter().map(|d| d.listed).collect();
        st.settings.display = number_from_listed(&listed, st.settings.display);
        st.settings.main_display_first = true;
        let _ = st.settings.save();
    }
    renumber_display(st);
}

fn load_devices(st: &mut State) {
    list_displays(st, &crate::screen::displays().unwrap_or_default());
    let windows = crate::screen::windows().unwrap_or_default();
    let label = |w: &crate::screen::WindowInfo| format!("{} — {}", w.app, w.title);
    st.windows = windows.iter().filter(|w| !w.title.is_empty()).map(|w| (w.id, label(w))).collect();
    let me = std::process::id() as i32;
    let others = || windows.iter().filter(|w| w.pid != me);
    st.hideable_windows = others().filter(|w| !w.title.is_empty()).map(|w| (w.id, label(w))).collect();
    st.hideable_apps.clear();
    for w in others().filter(|w| !w.app.is_empty()) {
        let app = crate::settings::HiddenApp { bundle_id: w.bundle_id.clone(), name: w.app.clone() };
        if !st.hideable_apps.contains(&app) {
            st.hideable_apps.push(app);
        }
    }
    st.hideable_apps.sort_by_key(|a| a.name.to_lowercase());
    st.cameras = crate::camera::cameras().into_iter().map(|d| Device { id: d.id, name: d.name }).collect();
    st.default_camera = crate::camera::Camera::find(None).ok().map(|d| d.name);
    st.mics = crate::camera::microphones().into_iter().map(|d| Device { id: d.id, name: d.name }).collect();
}

/// The banner for a preview that didn't start, and whether it failed for
/// missing privacy grants, which shows the Request Permissions button. The
/// CLI's wording names a `rec` command, and installing the app doesn't put one
/// on the PATH.
fn preview_error(e: &anyhow::Error) -> (String, bool) {
    match e.downcast_ref::<record::MissingPermissions>() {
        Some(m) => (
            format!(
                "Preview unavailable: Rec needs permission for {}. Click Request Permissions, then allow Rec when macOS asks or in System Settings > Privacy & Security.",
                m.0.join(", ")
            ),
            true,
        ),
        None => (format!("Preview unavailable: {e:#}"), false),
    }
}

impl App {
    fn new(start_recording: bool) -> App {
        let mut st = State {
            settings: Settings::load(),
            recording: None,
            preview: None,
            spare_cam: None,
            preview_settings: None,
            finishing: false,
            last_file: None,
            error: None,
            meters: Default::default(),
            displays: vec![],
            windows: vec![],
            hideable_windows: vec![],
            hideable_apps: vec![],
            cameras: vec![],
            mics: vec![],
            hotkey_ok: true,
            preview_tex: None,
            preview_px: [0, 0],
            preview_aspect: 16.0 / 9.0,
            frames_shown: 0,
            cmds: vec![],
            refresh_devices: false,
            permissions_missing: false,
            pip_applied: None,
            volumes_applied: None,
            adjust_applied: None,
            hide_applied: None,
            camera_in_use: None,
            default_camera: None,
            uvc: crate::uvc::Hardware::new(wake),
            cam_aspect: 16.0 / 9.0,
            live: crate::live::Live::new(),
            replay_stats: None,
            replay_hotkey: None,
            replay_saves: vec![],
            streams: vec![],
            going_live: false,
            title_sent: String::new(),
            accounts: crate::accounts::Accounts::new(wake),
            cover: None,
            card_applied: None,
            back_hotkey: None,
            muted_talk: 0.0,
            chat: crate::chat::Chat::new(wake),
            chat_text: String::new(),
            display_ids: vec![],
            display_picked: None,
            client_inputs: Default::default(),
            client_edit: None,
            key_inputs: Default::default(),
            key_saved: Default::default(),
            notice: None,
            mic_in_use: None,
            mic_warned: None,
            mic_device: None,
            camera_away: false,
            interrupted: None,
            disk_left: None,
        };
        st.live.set_config(st.settings.live_config());
        load_devices(&mut st);
        let changed = || {
            DEVICES_CHANGED.store(true, Ordering::SeqCst);
            wake();
        };
        crate::camera::on_device_change(changed);
        macos::on_screens_change(changed);
        App {
            gpu: None,
            main: None,
            settings_win: None,
            chat_win: None,
            chat_floats: false,
            main_visible: true,
            st,
            menubar: None,
            _main_menu: None,
            scaler: preview::Scaler::new(),
            preview_textures: Default::default(),
            last_tick: Instant::now(),
            last_meter: Instant::now(),
            start_recording,
            launched: Instant::now(),
            menu_shown: false,
            selftest: std::env::var_os("REC_GUI_SELFTEST").map(|_| SelfTest::default()),
            finished: Arc::new(Mutex::new(None)),
            released: Arc::new(AtomicBool::new(true)),
            retry_at: Instant::now(),
            retry_wait: Duration::ZERO,
            start_failed: false,
            halted: false,
            recording_the_stream: false,
            awake: None,
            outages: Default::default(),
            disk_at: None,
            shot: shot::Shot::from_env(),
            late_camera: None,
            viewers_at: None,
            preparing: None,
            ending: vec![],
            card_by_golive: false,
            under_back: None,
            viewers_soon: Instant::now(),
        }
    }

    fn gpu(&mut self, surface: &wgpu::Surface<'static>) -> &Gpu {
        if self.gpu.is_none() {
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
            let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(surface),
                ..Default::default()
            }))
            .expect("no compatible GPU adapter");
            let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("rec-rs"),
                required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
                ..Default::default()
            }))
            .expect("create device");
            self.gpu = Some(Gpu { instance, adapter, device, queue });
        }
        self.gpu.as_ref().unwrap()
    }

    fn open_window(&mut self, el: &ActiveEventLoop, title: &str, size: (f64, f64), min: (f64, f64)) -> Win {
        use winit::platform::macos::WindowAttributesExtMacOS;
        let attrs = Window::default_attributes()
            .with_title(title)
            .with_inner_size(winit::dpi::LogicalSize::new(size.0, size.1))
            .with_min_inner_size(winit::dpi::LogicalSize::new(min.0, min.1))
            .with_titlebar_transparent(true)
            .with_fullsize_content_view(true)
            .with_title_hidden(true);
        let window = Arc::new(el.create_window(attrs).expect("create window"));
        // A throwaway instance creates the first surface; the shared one
        // after that (surfaces must come from the adapter's instance).
        let surface = match &self.gpu {
            Some(g) => g.instance.create_surface(window.clone()).expect("surface"),
            None => {
                let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
                let s = instance.create_surface(window.clone()).expect("surface");
                let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    compatible_surface: Some(&s),
                    ..Default::default()
                }))
                .expect("no compatible GPU adapter");
                let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                    label: Some("rec-rs"),
                    required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
                    ..Default::default()
                }))
                .expect("create device");
                self.gpu = Some(Gpu { instance, adapter, device, queue });
                s
            }
        };
        let g = self.gpu(&surface);
        let caps = surface.get_capabilities(&g.adapter);
        let format = caps.formats.iter().copied().find(|f| !f.is_srgb()).unwrap_or(caps.formats[0]);
        let px = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: px.width.max(1),
            height: px.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            color_space: Default::default(),
        };
        surface.configure(&g.device, &config);
        let renderer = egui_wgpu::Renderer::new(&g.device, format, egui_wgpu::RendererOptions::default());
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let egui = egui_winit::State::new(
            ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(g.device.limits().max_texture_dimension_2d as usize),
        );
        let (x, y) = theme::TRAFFIC_LIGHTS;
        macos::inset_traffic_lights(&window, x, y);
        // egui and the preview are sRGB: let macOS convert them for the
        // display (wide-gamut panels otherwise show them oversaturated).
        macos::tag_layers_srgb(&window);
        window.request_redraw();
        Win { window, surface, config, egui, ctx, renderer, repaint_at: None, occluded: false }
    }

    fn show_main(&mut self, el: &ActiveEventLoop) {
        if self.main.is_none() {
            // REC_MAIN_SIZE=WxH or full: open at this size or fullscreen (layout checks).
            let size = std::env::var("REC_MAIN_SIZE")
                .ok()
                .and_then(|v| v.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))))
                .unwrap_or((1040.0, 660.0));
            let w = self.open_window(el, "Rec", size, (860.0, 560.0));
            if std::env::var("REC_MAIN_SIZE").as_deref() == Ok("full") {
                w.window.set_fullscreen(Some(winit::window::Fullscreen::Borderless(None)));
            }
            self.main = Some(w);
        }
        if let Some(w) = &self.main {
            w.window.set_visible(true);
            if !background() {
                w.window.focus_window();
            }
            w.window.request_redraw();
        }
        self.main_visible = true;
        preview::set_wanted(true);
        if !background() {
            macos::activate();
        }
        self.sync_preview();
    }

    fn hide_main(&mut self) {
        if let Some(w) = &self.main {
            w.window.set_visible(false);
        }
        self.main_visible = false;
        preview::set_wanted(false);
        self.sync_preview();
    }

    fn show_settings(&mut self, el: &ActiveEventLoop) {
        if self.settings_win.is_none() {
            let w = self.open_window(el, "Rec Settings", (520.0, 820.0), (460.0, 480.0));
            self.settings_win = Some(w);
        }
        if let Some(w) = &self.settings_win {
            if !background() {
                w.window.focus_window();
            }
            w.window.request_redraw();
        }
        if !background() {
            macos::activate();
        }
    }

    fn show_chat(&mut self, el: &ActiveEventLoop) {
        if self.chat_win.is_none() {
            let w = self.open_window(el, "Rec Chat", (380.0, 640.0), (280.0, 260.0));
            theme::add_world_font(&w.ctx);
            self.chat_win = Some(w);
            self.chat_floats = false;
            self.st.settings.chat_open = true;
            let _ = self.st.settings.save();
        }
        if let Some(w) = &self.chat_win {
            if !background() {
                w.window.focus_window();
            }
            w.window.request_redraw();
        }
    }

    /// Run the chats while their window is open, and keep it in its place.
    fn sync_chat(&mut self) {
        let live = self.st.broadcasts();
        self.st.chat.sync(&self.st.accounts, self.chat_win.is_some(), &live);
        if let Some(w) = &self.chat_win
            && self.chat_floats != self.st.settings.chat_on_top
        {
            self.chat_floats = self.st.settings.chat_on_top;
            macos::set_floating(&w.window, self.chat_floats);
        }
    }

    /// The window with this ID.
    fn win(&mut self, id: WindowId) -> Option<(Which, &mut Win)> {
        [(Which::Main, &mut self.main), (Which::Settings, &mut self.settings_win), (Which::Chat, &mut self.chat_win)]
            .into_iter()
            .find_map(|(which, w)| w.as_mut().filter(|w| w.window.id() == id).map(|w| (which, w)))
    }

    fn options(&mut self, output: Option<&std::path::Path>) -> Result<(record::Options, Option<crate::screen::Target>)> {
        let displays = crate::screen::displays().unwrap_or_default();
        // Nothing could be listed before Screen Recording was allowed.
        if self.st.display_ids.is_empty() {
            list_displays(&mut self.st, &displays);
        }
        // A display that was unplugged falls back to the main one.
        let mut settings = self.st.settings.clone();
        let mut warning = None;
        let connected: Vec<u32> = displays.iter().map(|d| d.id).collect();
        if !connected.is_empty() && settings.window.is_none() {
            match find_display(&connected, &self.st.display_ids, settings.display, self.st.display_picked) {
                Some((now, id)) => {
                    self.st.display_picked = Some((settings.display, id));
                    settings.display = now;
                }
                // Not while people are watching: another display isn't what
                // was picked to be seen.
                None if self.st.streaming() => anyhow::bail!("the display you picked isn't connected. Connect it, or pick another one"),
                None => {
                    warning = Some("The display you picked isn't connected; using display 1".to_string());
                    settings.display = 1;
                    eprintln!("rec: warning: {}", warning.as_deref().unwrap_or_default());
                }
            }
        }
        let mut args = settings.record_args(output);
        // The camera's saved adjustments, from its first frame (they follow
        // live changes through `apply_camera` after that).
        if settings.scene.uses_cam()
            && let Ok(cam) = crate::camera::Camera::find(settings.camera.as_deref())
        {
            let adjust = settings.look(&cam.name).adjust.to_arg();
            if !adjust.is_empty() {
                args.extend(["--cam-adjust".into(), adjust]);
            }
        }
        // REC_TEST_PATTERN: the CLI's synthetic source, for self-tests that
        // need no privacy grants.
        if std::env::var_os("REC_TEST_PATTERN").is_some() {
            args.push("--test-pattern".into());
        }
        // REC_TEST_CAMERA: the CLI's generated camera, in camera scenes.
        if std::env::var_os("REC_TEST_CAMERA").is_some() && settings.scene.uses_cam() {
            args.push("--test-camera".into());
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let (mut o, t) = crate::prepare(crate::parse_record_args(&refs)?)?;
        o.live = Some(self.st.live.clone());
        // Covered from the first frame, not after a glimpse of the screen.
        o.card = self.st.card();
        // With the mutes, which the CLI doesn't take.
        o.volumes = settings.volumes();
        // Fallbacks never block: say so once.
        let warning = [warning, o.mic_warning.clone()].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        let warning = Some(warning).filter(|w| !w.is_empty());
        if warning != self.st.mic_warned {
            if let Some(w) = &warning {
                self.st.notice = Some((w.clone(), Instant::now()));
            }
            self.st.mic_warned = warning;
        }
        self.st.mic_in_use = o.mic.clone();
        self.st.mic_device = o.mic.clone().and_then(|m| m.or_else(crate::camera::default_mic));
        self.st.camera_away = false;
        Ok((o, t))
    }

    /// After a device was plugged in or removed: refresh the lists, and
    /// restart the preview if the saved mic now resolves differently.
    fn devices_changed(&mut self) {
        load_devices(&mut self.st);
        // A camera plugged in again is a new USB device: reopen its controls.
        self.st.uvc.detach();
        self.follow_devices();
    }

    /// Keep the running session's mic and camera going when one is unplugged
    /// or comes back: another mic takes over, and the camera reopens. It
    /// says so in a notification if someone is recording or streaming.
    fn follow_devices(&mut self) {
        let busy = self.st.recording.is_some() || self.st.streaming();
        let tell = |title: &str, text: &str| {
            if busy {
                alerts::send(title, text);
            }
        };
        let Some(sess) = self.st.recording.as_mut().or(self.st.preview.as_mut()) else { return };
        let s = &self.st.settings;
        if let Some(chosen) = self.st.mic_in_use.clone() {
            let there = |id: &str| self.st.mics.iter().any(|m| m.id == id);
            let lost = self.st.mic_device.as_deref().is_none_or(|id| !there(id));
            // The mic picked in the settings, back again or on another port.
            let picked = s.mic.as_deref().or(chosen.as_deref()).and_then(|sel| crate::camera::pick_mic(sel, s.mic_name.as_deref()).id);
            let want = picked.or_else(|| if lost { crate::camera::default_mic() } else { self.st.mic_device.clone() });
            if want.is_some() && want != self.st.mic_device {
                let name = self.st.mics.iter().find(|m| Some(&m.id) == want.as_ref()).map_or("another microphone".into(), |m| m.name.clone());
                match sess.set_mic(want.as_deref()) {
                    Ok(()) => {
                        self.st.mic_device = want;
                        self.st.notice = Some((format!("Using {name} now"), Instant::now()));
                        if lost {
                            tell("Your microphone was disconnected", &format!("Rec is using {name} instead."));
                        }
                    }
                    Err(e) => eprintln!("rec: {e:#}"),
                }
            } else if want.is_none() && lost && self.st.mic_device.take().is_some() {
                tell("Your microphone was disconnected", "There is no other one, so the mic is silent until you connect it.");
            }
        }
        if let Some((id, name)) = sess.camera().map(|(i, n)| (i.to_string(), n.to_string())) {
            let there = self.st.cameras.iter().any(|c| c.id == id);
            if !there && !self.st.camera_away {
                self.st.camera_away = true;
                tell(&format!("{name} was disconnected"), "The camera picture is frozen until you connect it again.");
            } else if there && self.st.camera_away {
                match sess.reopen_camera() {
                    Ok(()) => {
                        self.st.camera_away = false;
                        self.st.notice = Some((format!("{name} is back"), Instant::now()));
                    }
                    Err(e) => eprintln!("rec: reopening {name}: {e:#}"),
                }
            }
        }
    }

    /// The disk's room, the display's sleep, and alerts about streams and
    /// captures that went down or came back.
    fn watch(&mut self) {
        let now = Instant::now();
        let busy = self.st.recording.is_some() || self.st.streaming();
        if busy != self.awake.is_some() {
            self.awake = busy.then(|| crate::awake::DisplayAwake::new("recording or streaming"));
        }
        let sess = self.st.recording.as_ref().or(self.st.preview.as_ref());
        self.st.interrupted = sess.and_then(|s| s.interruption()).map(|(why, _)| why);
        if let Some(left) = self.st.recording.as_ref().and_then(|s| s.take_low_disk()) {
            alerts::send("Your disk is filling up", &format!("There is room for about {} more of recording.", crate::disk::duration(left)));
        }
        if let Some(s) = &self.st.recording {
            self.st.disk_left = s.disk_left();
        } else if self.disk_at.is_none_or(|t| now.duration_since(t) > Duration::from_secs(5)) {
            self.disk_at = Some(now);
            let s = &self.st.settings;
            let free = crate::disk::free(&s.output_dir);
            self.st.disk_left = free.map(|f| crate::disk::secs_left(f, s.bytes_per_sec(self.st.preview_aspect as f64)));
        }
        if busy {
            let what = "screen";
            match self.outages.update(what, self.st.interrupted.is_none(), OUTAGE_GRACE, now) {
                Some(alerts::News::Down) => {
                    alerts::send("macOS stopped the screen capture", "Rec keeps trying to start it again. Viewers see the last picture.");
                }
                Some(alerts::News::Back) => alerts::send("The screen capture is back", "The recording and the stream carried on."),
                None => {}
            }
        }
        for s in &self.st.streams {
            let Some(st) = &s.status else { continue };
            let name = s.dest.name();
            match self.outages.update(&s.url, st.live, OUTAGE_GRACE, now) {
                Some(alerts::News::Down) => {
                    let why = st.error.clone().unwrap_or_else(|| st.state.clone());
                    alerts::send(&format!("{name} isn't getting your stream"), &format!("Rec keeps trying to connect. {why}"));
                }
                Some(alerts::News::Back) => alerts::send(&format!("{name} is getting your stream again"), "It reconnected."),
                None => {}
            }
        }
        let streams = &self.st.streams;
        self.outages.retain(|k| (k == "screen" && busy) || streams.iter().any(|s| s.url == k));
    }

    /// Start the camera for a recording that began without one, once the
    /// person picks a camera scene.
    fn sync_late_camera(&mut self) {
        let scene = self.st.settings.scene;
        let Some(sess) = self.st.recording.as_mut() else {
            self.late_camera = None;
            return;
        };
        match self.late_camera.as_ref().map(|rx| rx.try_recv()) {
            None if scene.uses_cam() && !sess.has_camera() => {
                let s = &self.st.settings;
                let test = std::env::var_os("REC_TEST_CAMERA").is_some();
                let start = sess.camera_starter(s.camera.clone(), s.camera_resolution, test);
                let (tx, rx) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let _ = tx.send(objc2::rc::autoreleasepool(|_| start()));
                    wake();
                });
                self.late_camera = Some(rx);
                self.st.notice = Some(("Starting the camera…".into(), Instant::now()));
            }
            Some(Ok(Ok(cam))) => {
                self.late_camera = None;
                sess.attach_camera(cam, scene, self.st.settings.pip_spec(), &Default::default());
                // The overlay and the camera's saved look follow next.
                self.st.pip_applied = None;
                self.st.adjust_applied = None;
            }
            Some(Ok(Err(e))) => {
                self.late_camera = None;
                self.st.settings.scene = Scene::Screen;
                self.st.error = Some(format!("Could not start the camera: {e:#}"));
            }
            _ => {}
        }
    }

    /// Ask the signed-in platforms how many people watch, twice a minute.
    fn sync_viewers(&mut self) {
        use crate::accounts::{Service, kick, twitch, x, youtube};
        if !self.st.streaming() {
            self.viewers_at = None;
            return;
        }
        // X's broadcast starts once it has our video.
        for s in self.st.streams.iter_mut().filter(|s| s.was_live && !s.x_asked) {
            s.x_asked = true;
            if let Some(source) = s.x_source.clone() {
                golive::start_x(&self.st.accounts, s.id, source, self.st.title_sent.clone(), self.st.settings.x_post, s.stopped.clone());
            }
        }
        // The first look comes too early for some: look more often at first.
        let every = if Instant::now() < self.viewers_soon { 10 } else { 30 };
        if self.viewers_at.is_some_and(|t| t.elapsed() < Duration::from_secs(every)) {
            return;
        }
        self.viewers_at = Some(Instant::now());
        for s in self.st.streams.iter().filter(|s| s.was_live) {
            let Some(service) = Service::of(&s.dest.dest).filter(|x| self.st.accounts.signed_in(*x)) else { continue };
            let broadcast = s.broadcast.as_ref().map(|b| b.id.clone()).or_else(|| s.x_broadcast.clone());
            let (a, id) = (self.st.accounts.clone(), s.id);
            std::thread::spawn(move || {
                let n = match (service, broadcast) {
                    (Service::Twitch, _) => twitch::viewers(&a),
                    (Service::Kick, _) => kick::viewers(&a),
                    (Service::YouTube, Some(b)) => youtube::viewers(&a, &b),
                    (Service::X, Some(b)) => x::viewers(&a, &b),
                    _ => return,
                };
                if let Ok(n) = n {
                    golive::post(golive::Note::Viewers(id, n));
                }
            });
        }
    }

    /// Say it once when someone talks into a muted mic while live.
    fn warn_muted(&mut self, dt: f32) {
        if !self.st.muted_live() {
            self.st.muted_talk = 0.0;
            return;
        }
        // The meter shows a muted mic's level.
        let (talk, tell) = muted_talk(self.st.muted_talk, self.st.meters[1].db, dt);
        self.st.muted_talk = talk;
        if tell {
            alerts::send("You're muted", "Rec hears you talking, but your mic is muted in the recording and the stream.");
        }
    }

    fn cover(&mut self, c: Option<Cover>) {
        self.card_by_golive = false;
        self.under_back = None;
        self.st.cover = c;
        self.st.apply_card();
    }

    /// Hold ⇧⌘B while streaming.
    fn sync_back_hotkey(&mut self) {
        match (self.st.streaming(), self.st.back_hotkey.is_some()) {
            (true, false) => {
                let r = crate::hotkey::register(HOTKEY_BACK, crate::hotkey::KEY_B, crate::hotkey::CMD | crate::hotkey::SHIFT, || push(Cmd::ToggleBack));
                self.st.back_hotkey = Some(r.is_ok());
            }
            (false, true) => {
                crate::hotkey::unregister(HOTKEY_BACK);
                self.st.back_hotkey = None;
            }
            _ => {}
        }
    }

    /// Whether the live encode needs a capture session (replay or stream).
    fn live_wanted(&self) -> bool {
        self.st.settings.replay_enabled || self.st.streaming()
    }

    /// Apply the replay and live-encode settings, and hold ⇧⌘S while the
    /// replay buffer is on (it is "Save As" in most apps otherwise).
    fn sync_live(&mut self) {
        let cfg = self.st.settings.live_config();
        // Not under a running stream: turning a destination on or off must
        // not restart the others' encode.
        if self.st.live.config() != cfg && !self.st.streaming() {
            self.st.live.set_config(cfg);
        }
        let want = self.st.settings.replay_enabled.then(|| self.st.settings.replay_secs.clamp(15, 300) as f64);
        let have = self.st.live.replay_stats().is_some();
        if want.is_some() || have {
            self.st.live.set_replay(want);
        }
        self.st.replay_stats = self.st.live.replay_stats();
        match (want.is_some(), self.st.replay_hotkey.is_some()) {
            (true, false) => {
                let ok = crate::hotkey::register(HOTKEY_REPLAY, crate::hotkey::KEY_S, crate::hotkey::CMD | crate::hotkey::SHIFT, || {
                    push(Cmd::SaveReplay)
                });
                if let Err(code) = ok {
                    eprintln!("rec: could not register ⇧⌘S (error {code}); use the Save Replay button");
                }
                self.st.replay_hotkey = Some(ok.is_ok());
            }
            (false, true) => {
                crate::hotkey::unregister(HOTKEY_REPLAY);
                self.st.replay_hotkey = None;
            }
            _ => {}
        }
        if self.st.streaming() {
            let statuses = self.st.live.statuses();
            for s in &mut self.st.streams {
                s.status = statuses.iter().find(|(i, _)| *i == s.id).map(|(_, st)| st.clone());
                s.was_live |= s.status.as_ref().is_some_and(|st| st.live);
            }
        }
    }

    fn save_replay(&mut self) {
        if self.st.replay_stats.is_none() {
            return;
        }
        let path = self.st.settings.output_dir.join(crate::settings::timestamped("replay", "mp4"));
        let r = std::fs::create_dir_all(&self.st.settings.output_dir)
            .map_err(anyhow::Error::from)
            .and_then(|_| self.st.live.save_replay(path));
        match r {
            Ok(h) => self.st.replay_saves.push(h),
            Err(e) => self.st.error = Some(format!("Replay: {e:#}")),
        }
    }

    /// Go live on every enabled destination, or stop them all. Starting is
    /// all or nothing: one that can't start (no key, bad URL) stops the
    /// rest, so a stream never runs on only some of them by accident.
    /// Network failures later show in each one's status instead.
    fn toggle_stream(&mut self) {
        if self.st.streaming() {
            self.cancel_preparing();
            for s in std::mem::take(&mut self.st.streams) {
                self.end_stream(s);
            }
            if std::mem::take(&mut self.recording_the_stream) && self.st.recording.is_some() {
                self.stop_recording();
            }
            // Nobody is watching the card any more.
            if self.st.recording.is_none() {
                self.cover(None);
            }
            return;
        }
        if self.cancel_preparing() {
            self.drop_golive_card();
            return;
        }
        let dests = self.st.settings.stream_targets();
        if dests.is_empty() {
            self.st.error = Some("Could not go live: turn on a destination in Stream first".into());
            return;
        }
        self.st.title_sent = self.st.settings.stream_title.trim().into();
        if self.st.settings.start_with_card && self.st.cover.is_none() {
            self.cover(Some(self.st.soon()));
            self.card_by_golive = true;
        }
        self.prepare(dests);
    }

    /// Give up on destinations that are being made ready. Returns whether
    /// there were any.
    fn cancel_preparing(&mut self) -> bool {
        self.st.going_live = false;
        self.preparing.take().inspect(|p| p.cancel()).is_some()
    }

    /// Go Live came to nothing: take its card down again, or it would cover
    /// whatever is recorded next.
    fn drop_golive_card(&mut self) {
        if self.card_by_golive && !self.st.streaming() {
            self.cover(None);
        }
    }

    /// Get `dests` ready in the background; `finish_going_live` starts them.
    fn prepare(&mut self, dests: Vec<crate::settings::StreamDest>) {
        let s = &self.st.settings;
        let req = golive::Request {
            dests,
            title: self.st.title_sent.clone(),
            visibility: s.youtube_visibility,
            open_broadcast: s.open_broadcast.clone().filter(|b| !self.ending.contains(b)),
        };
        self.preparing = Some(golive::Preparing::start(req, self.st.accounts.clone()));
        self.st.going_live = true;
    }

    /// Destinations were turned on or off while live: stop the ones that are
    /// off and start the ones that are on. The others go on untouched.
    fn sync_streams(&mut self) {
        let want = self.st.settings.stream_targets();
        if want.is_empty() {
            return self.toggle_stream();
        }
        let (keep, stop): (Vec<_>, Vec<_>) = std::mem::take(&mut self.st.streams).into_iter().partition(|s| want.contains(&s.dest));
        self.st.streams = keep;
        for s in stop {
            self.end_stream(s);
        }
        // One without a key waits for it (its row asks).
        let new: Vec<_> = want.into_iter().filter(|d| !self.st.streams.iter().any(|s| s.dest == *d) && self.st.can_stream_to(d)).collect();
        self.cancel_preparing();
        if !new.is_empty() {
            self.prepare(new);
        }
    }

    /// Stop one stream, and end its YouTube broadcast.
    fn end_stream(&mut self, s: Stream) {
        s.stopped.store(true, Ordering::SeqCst);
        self.st.live.remove_output(s.id);
        if let Some(b) = s.broadcast {
            self.ending.push(b.id.clone());
            // One from before a crash has a video, whatever this try did.
            golive::end_broadcast(&self.st.accounts, b.id, s.was_live || b.resumed);
        }
        if let Some(b) = s.x_broadcast {
            golive::end_x(&self.st.accounts, b);
        }
    }

    /// Start streaming once the destinations are ready.
    fn finish_going_live(&mut self) {
        let Some(r) = self.preparing.as_ref().and_then(|p| p.poll()) else { return };
        self.preparing = None;
        self.st.going_live = false;
        let first = !self.st.streaming();
        let s = &self.st.settings;
        let start = |r: &golive::Ready| Ok((crate::live::start_output(&r.url, &r.key)?, s.live_config_for(&r.dest)));
        let started = r.and_then(|ready| match self.st.live.add_outputs(&ready, |r| r.dest.name(), start) {
            Ok(ids) => Ok((ids, ready)),
            Err(e) => {
                let a = self.st.accounts.clone();
                std::thread::spawn(move || golive::discard(&a, ready));
                Err(e)
            }
        });
        match started {
            Ok((ids, ready)) => {
                self.st.streams.extend(std::iter::zip(ids, ready).map(|(id, r)| Stream::new(id, r)));
                self.viewers_soon = Instant::now() + Duration::from_secs(90);
                if let Some(b) = self.st.streams.iter().find_map(|s| s.broadcast.as_ref()) {
                    self.st.settings.open_broadcast = Some(b.id.clone());
                    let _ = self.st.settings.save();
                }
                self.clear_error();
                if !first {
                    return;
                }
                alerts::authorize();
                if self.st.settings.record_streams && self.st.recording.is_none() && !self.st.finishing {
                    self.start_recording();
                    self.recording_the_stream = self.st.recording.is_some();
                }
                self.sync_preview();
            }
            Err(e) => {
                self.st.error = Some(format!("{e:#}"));
                self.drop_golive_card();
                // A switch turned on while live goes back off.
                if !first {
                    let live: Vec<_> = self.st.streams.iter().map(|s| s.dest.clone()).collect();
                    self.st.settings.stream_dests.iter_mut().for_each(|d| d.enabled &= live.contains(d));
                }
            }
        }
    }

    /// What background work has to say.
    fn take_notes(&mut self) {
        for n in golive::notes() {
            match n {
                golive::Note::Error(e) => self.st.error = Some(e),
                golive::Note::Trouble(title, text) => {
                    alerts::send(&title, &text);
                    self.st.error = Some(text);
                }
                golive::Note::Notice(t) => self.st.notice = Some((t, Instant::now())),
                golive::Note::Viewers(id, n) => {
                    if let Some(s) = self.st.streams.iter_mut().find(|s| s.id == id) {
                        s.viewers = n;
                    }
                }
                golive::Note::XLive(id, b) => match self.st.streams.iter_mut().find(|s| s.id == id) {
                    Some(s) => s.x_broadcast = Some(b),
                    // Stopped just now.
                    None => golive::end_x(&self.st.accounts, b),
                },
                golive::Note::BroadcastOver(id) => {
                    self.ending.retain(|e| *e != id);
                    if self.st.settings.open_broadcast.as_deref() == Some(id.as_str()) {
                        self.st.settings.open_broadcast = None;
                        let _ = self.st.settings.save();
                    }
                }
            }
        }
    }

    fn update_title(&mut self) {
        let title = self.st.settings.stream_title.trim().to_string();
        let on = |s: crate::accounts::Service| self.st.streams.iter().find(|x| x.dest.dest == s.id()).filter(|_| self.st.accounts.signed_in(s));
        let twitch = on(crate::accounts::Service::Twitch).is_some();
        let kick = on(crate::accounts::Service::Kick).is_some();
        let youtube = on(crate::accounts::Service::YouTube).and_then(|s| s.broadcast.as_ref()).map(|b| b.id.clone());
        let x = self.st.streams.iter().find_map(|s| s.x_broadcast.clone());
        golive::set_title(&self.st.accounts, title.clone(), twitch, kick, youtube, x);
        self.st.title_sent = title;
    }

    /// The person acted on the error, or started something new.
    fn clear_error(&mut self) {
        self.st.error = None;
        self.halted = false;
        self.start_failed = false;
        self.retry_at = Instant::now();
        self.retry_wait = Duration::ZERO;
    }

    /// Run a preview session while the window is visible and nothing is
    /// recording; restart it when the settings change.
    fn sync_preview(&mut self) {
        // The replay buffer and streams keep a session running while the
        // window is closed.
        // A long recording takes a while to save: only wait for its capture.
        let saving = self.st.finishing && !self.released.load(Ordering::SeqCst);
        let want = (self.main_visible || self.live_wanted()) && self.st.recording.is_none() && !saving;
        // Overlay changes are applied live (`apply_pip`), not by restarting.
        let stale = self.st.preview_settings.as_ref().map(Settings::capture_key) != Some(self.st.settings.capture_key());
        if self.st.preview.is_some() && (!want || stale) {
            if let Some(mut s) = self.st.preview.take() {
                if want {
                    self.st.spare_cam = s.take_camera();
                }
                let _ = s.finish();
            }
            self.st.preview_settings = None;
        }
        if self.st.error.is_none() {
            self.halted = false;
        }
        // An error holds the preview back until it is dismissed. It never
        // holds back a stream or the replay buffer, which would freeze.
        let held = self.st.error.is_some() && (self.halted || !self.live_wanted());
        if want && self.st.preview.is_none() && !held && Instant::now() >= self.retry_at {
            let cb = preview::callback(Arc::new(wake));
            let cam = self.st.spare_cam.take();
            match self.options(None).and_then(|(o, t)| Session::start_with_camera(&o, t, false, Some(cb), cam)) {
                Ok(s) => {
                    self.st.pip_applied = Some(self.st.settings.pip_spec());
                    self.st.volumes_applied = Some(self.st.settings.volumes());
                    self.st.adjust_applied = None;
                    self.st.hide_applied = Some(self.st.settings.hide());
                    self.st.preview = Some(s);
                    self.st.permissions_missing = false;
                    self.retry_wait = Duration::ZERO;
                    if std::mem::take(&mut self.start_failed) {
                        self.st.error = None;
                    }
                }
                Err(e) => {
                    let (msg, missing) = preview_error(&e);
                    self.st.permissions_missing = missing;
                    self.st.error = Some(msg);
                    self.start_failed = true;
                    self.retry_wait = (self.retry_wait * 2).clamp(Duration::from_secs(1), RETRY_MAX);
                    self.retry_at = Instant::now() + self.retry_wait;
                }
            }
            self.st.preview_settings = Some(self.st.settings.clone());
        }
        // Nothing took the camera (window hidden, or a scene without it):
        // turn it off.
        if !self.st.finishing
            && let Some(c) = self.st.spare_cam.take()
        {
            c.stop();
        }
    }

    fn toggle_recording(&mut self) {
        if self.st.finishing {
            return;
        }
        if self.st.recording.is_some() {
            self.stop_recording();
        } else {
            self.start_recording();
        }
    }

    fn start_recording(&mut self) {
        // The stream holds its last picture while the capture is down. A new
        // session would take even that away.
        if self.st.streaming() && self.st.interrupted.is_some() {
            self.st.error = Some("Could not start recording: the screen capture is down. Try again once it is back".into());
            return;
        }
        // One capture session at a time: the recording feeds the preview,
        // and takes over its camera (already exposed for the room).
        let mut cam = self.st.spare_cam.take();
        if let Some(mut s) = self.st.preview.take() {
            cam = cam.or_else(|| s.take_camera());
            let _ = s.finish();
        }
        self.st.preview_settings = None;
        self.clear_error();
        self.recording_the_stream = false;
        alerts::authorize();
        let file = self.st.settings.new_output_file();
        let cb = preview::callback(Arc::new(wake));
        let r = std::fs::create_dir_all(&self.st.settings.output_dir)
            .map_err(anyhow::Error::from)
            .and_then(|_| self.options(Some(&file)))
            .and_then(|(o, t)| Session::start_with_camera(&o, t, true, Some(cb), cam));
        match r {
            Ok(sess) => {
                let _ = std::fs::write(record::pidfile_path(), record::pidfile_text(&sess.outputs));
                self.st.pip_applied = Some(self.st.settings.pip_spec());
                self.st.volumes_applied = Some(self.st.settings.volumes());
                self.st.adjust_applied = None;
                self.st.hide_applied = Some(self.st.settings.hide());
                self.st.recording = Some(sess);
                record::PAUSE_REQ.store(false, Ordering::SeqCst);
                record::RESUME_REQ.store(false, Ordering::SeqCst);
            }
            Err(e) => {
                eprintln!("rec: could not start recording: {e:#}");
                self.st.error = Some(format!("Could not start recording: {e:#}"));
                self.sync_preview();
            }
        }
    }

    fn stop_recording(&mut self) {
        let Some(mut sess) = self.st.recording.take() else { return };
        // The camera goes back to the preview once the file is finished.
        self.st.spare_cam = sess.take_camera();
        let file = sess.output.clone().unwrap_or_default();
        self.st.finishing = true;
        self.recording_the_stream = false;
        self.released.store(false, Ordering::SeqCst);
        let (done, released) = (self.finished.clone(), self.released.clone());
        // Finalizing can take a moment; keep the UI responsive.
        std::thread::spawn(move || {
            let let_go = || {
                released.store(true, Ordering::SeqCst);
                wake();
            };
            let r = objc2::rc::autoreleasepool(|_| sess.finish_with(let_go)).map_err(|e| format!("{e:#}"));
            released.store(true, Ordering::SeqCst);
            *done.lock().unwrap() = Some((file, r));
            let _ = std::fs::remove_file(record::pidfile_path());
            wake();
        });
    }

    /// `rec-rs stop` prints the files it finds in the pidfile: keep it up to
    /// date when the recording starts another part.
    fn sync_pidfile(&mut self) {
        let Some(s) = self.st.recording.as_mut().filter(|_| self.st.settings.split_minutes > 0) else { return };
        let files = s.files();
        if files.len() > s.outputs.len() {
            let _ = std::fs::write(record::pidfile_path(), record::pidfile_text(&files));
            s.outputs = files;
        }
    }

    fn toggle_pause(&mut self) {
        if let Some(s) = &self.st.recording {
            if s.is_paused() {
                s.resume();
            } else {
                s.pause();
            }
        }
    }

    fn quit(&mut self, el: &ActiveEventLoop) {
        if let Some(s) = self.st.recording.take() {
            let file = s.output.clone();
            let r = objc2::rc::autoreleasepool(|_| s.finish());
            if self.selftest.is_some() {
                println!("selftest: saved on quit={file:?} ok={}", r.is_ok());
            }
            let _ = std::fs::remove_file(record::pidfile_path());
        }
        while self.st.finishing && self.finished.lock().unwrap().is_none() {
            std::thread::sleep(Duration::from_millis(20));
        }
        if let Some(s) = self.st.preview.take() {
            let _ = s.finish();
        }
        self.cancel_preparing();
        self.st.live.stop_all();
        // End the broadcast now; it doesn't end by itself. If YouTube takes
        // too long, the next Go Live goes on in it.
        for s in std::mem::take(&mut self.st.streams) {
            s.stopped.store(true, Ordering::SeqCst);
            if let Some(b) = &s.x_broadcast {
                let _ = crate::accounts::x::end(&self.st.accounts, b);
            }
            if let Some(b) = s.broadcast {
                let h = golive::end_broadcast(&self.st.accounts, b.id, s.was_live || b.resumed);
                let end = Instant::now() + Duration::from_secs(5);
                while !h.is_finished() && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
        self.take_notes();
        for h in self.st.replay_saves.drain(..) {
            let _ = h.join();
        }
        dock::allow_terminate();
        el.exit();
    }

    fn handle(&mut self, el: &ActiveEventLoop, c: Cmd) {
        match c {
            Cmd::ToggleRecording => self.toggle_recording(),
            Cmd::TogglePause => self.toggle_pause(),
            Cmd::ShowWindow => self.show_main(el),
            Cmd::ShowSettings => self.show_settings(el),
            Cmd::ShowChat => self.show_chat(el),
            Cmd::RevealLast => {
                if let Some(f) = &self.st.last_file {
                    macos::reveal(f);
                }
            }
            Cmd::OpenFolder => macos::open_folder(&self.st.settings.output_dir),
            Cmd::SaveReplay => self.save_replay(),
            Cmd::ToggleStream => self.toggle_stream(),
            Cmd::Cover(c) => self.cover(c),
            // It never uncovers what another card covers.
            Cmd::ToggleBack if self.st.cover == Some(Cover::Back) => {
                let under = self.under_back;
                self.cover(under);
            }
            Cmd::ToggleBack => {
                let under = self.st.cover;
                self.cover(Some(Cover::Back));
                self.under_back = under;
            }
            Cmd::SyncStreams => self.sync_streams(),
            Cmd::UpdateTitle => self.update_title(),
            // Sparkle can't update a copy that needs moving: offer the move instead.
            Cmd::StartUpdater if install::needs_move() => {}
            Cmd::StartUpdater => updater::start(),
            Cmd::CheckForUpdates if install::needs_move() => {
                if install::offer_move() {
                    self.quit(el);
                }
            }
            Cmd::CheckForUpdates => updater::check_for_updates(),
            Cmd::Quit => self.quit(el),
        }
    }

    /// Periodic work: commands, signals, finished recordings, failures,
    /// menu bar, meters.
    fn tick(&mut self, el: &ActiveEventLoop) {
        // REC_SHOW_MENU: open the menu bar menu once, 3 s after launch
        // (for screenshots). It tracks modally until dismissed.
        if !self.menu_shown && std::env::var_os("REC_SHOW_MENU").is_some() && self.launched.elapsed() > Duration::from_secs(3) {
            self.menu_shown = true;
            if let Some(m) = &self.menubar {
                m.pop_up();
            }
        }
        if let Some(mut t) = self.selftest.take() {
            t.step(self);
            self.selftest = Some(t);
        }
        if let Some(shot) = self.shot.take_if(|s| self.launched.elapsed().as_secs_f64() > s.at)
            && let Some(gpu) = &self.gpu
        {
            let st = &mut self.st;
            if let Some(w) = &mut self.main {
                shot.take(gpu, w, "main", |ui| ui::main_window(ui, st));
            }
            if let Some(w) = &mut self.settings_win {
                shot.take(gpu, w, "settings", |ui| ui::settings_window(ui, st));
            }
            if let Some(w) = &mut self.chat_win {
                shot.take(gpu, w, "chat", |ui| chat_ui::window(ui, st));
            }
        }
        if SIG_QUIT.swap(false, Ordering::SeqCst) {
            self.quit(el);
            return;
        }
        if SIG_STOP.swap(false, Ordering::SeqCst) && self.st.recording.is_some() {
            self.stop_recording();
        }
        if self.st.recording.as_ref().is_some_and(|s| s.has_frames()) {
            if record::PAUSE_REQ.swap(false, Ordering::SeqCst) {
                self.st.recording.as_ref().unwrap().pause();
            }
            if record::RESUME_REQ.swap(false, Ordering::SeqCst) {
                self.st.recording.as_ref().unwrap().resume();
            }
        }
        // `rec-rs save-replay` (SIGINFO).
        if record::REPLAY_REQ.swap(false, Ordering::SeqCst) {
            push(Cmd::SaveReplay);
        }
        self.sync_live();
        self.finish_going_live();
        self.take_notes();
        let cmds: Vec<Cmd> = std::mem::take(&mut *QUEUE.lock().unwrap());
        let ui_cmds = std::mem::take(&mut self.st.cmds);
        for c in cmds.into_iter().chain(ui_cmds) {
            self.handle(el, c);
        }
        let (finished, running): (Vec<_>, Vec<_>) = self.st.replay_saves.drain(..).partition(|h| h.is_finished());
        self.st.replay_saves = running;
        for h in finished {
            match h.join() {
                Ok(Ok(p)) => {
                    eprintln!("rec: replay saved {}", p.display());
                    self.st.notice = Some((format!("Replay saved: {}", p.file_name().unwrap_or_default().to_string_lossy()), Instant::now()));
                    self.st.last_file = Some(p);
                }
                Ok(Err(e)) => self.st.error = Some(format!("Replay: {e:#}")),
                Err(_) => self.st.error = Some("Replay: the writer crashed".into()),
            }
        }
        let done = self.finished.lock().unwrap().take();
        if let Some((file, r)) = done {
            self.st.finishing = false;
            match r {
                Ok(_) => self.st.last_file = Some(file),
                Err(e) => self.st.error = Some(format!("Recording failed: {e}")),
            }
        }
        let failed = self.st.recording.as_ref().is_some_and(|s| s.failed());
        let by_user = self.st.recording.as_ref().or(self.st.preview.as_ref()).is_some_and(|s| s.failed() && s.stopped_by_user());
        if by_user {
            // They want nothing of the screen to go out.
            self.halted = true;
            self.cancel_preparing();
            for s in std::mem::take(&mut self.st.streams) {
                self.end_stream(s);
            }
            self.drop_golive_card();
        }
        if failed {
            let err = self.st.recording.as_ref().and_then(|s| s.error()).unwrap_or_default();
            self.stop_recording();
            self.st.error = Some(format!("Recording stopped: {err}"));
            let rest = if self.st.streaming() { " The stream goes on." } else { "" };
            alerts::send("The recording stopped", &format!("{}.{rest}", capitalized(&err)));
        }
        if self.st.preview.as_ref().is_some_and(|s| s.failed()) {
            let err = self.st.preview.as_ref().and_then(|s| s.error()).unwrap_or_default();
            if let Some(s) = self.st.preview.take() {
                let _ = s.finish();
            }
            self.st.error = Some(format!("Preview stopped: {err}"));
        }
        if self.st.refresh_devices {
            self.st.refresh_devices = false;
            load_devices(&mut self.st);
        }
        if DEVICES_CHANGED.swap(false, Ordering::SeqCst) {
            self.devices_changed();
        }
        // Meters.
        let dt = self.last_meter.elapsed().as_secs_f32();
        self.last_meter = Instant::now();
        let sess = self.st.recording.as_ref().or(self.st.preview.as_ref());
        let lv = sess.map(|s| s.poll().1).unwrap_or([0.0; 2]);
        for (m, l) in self.st.meters.iter_mut().zip(lv) {
            m.feed(l, dt);
        }
        self.warn_muted(dt);
        self.sync_preview();
        self.sync_chat();
        self.watch();
        self.sync_pidfile();
        self.sync_late_camera();
        self.sync_viewers();
        self.sync_back_hotkey();
        self.st.apply_card();
        self.st.apply_pip();
        self.st.apply_volumes();
        self.st.apply_hide();
        self.st.apply_camera();
        let clock = self.st.clock();
        let view = menubar::View {
            recording: self.st.recording.is_some(),
            paused: self.st.is_paused(),
            finishing: self.st.finishing,
            clock: &clock,
            has_last: self.st.last_file.is_some(),
            replay: self.st.replay_stats.is_some(),
            live: self.st.streaming(),
        };
        if let Some(m) = &mut self.menubar {
            m.update(&view);
        }
    }

    fn redraw(&mut self, which: WindowId) {
        let is_main = self.main.as_ref().is_some_and(|w| w.window.id() == which);
        let Some(gpu) = self.gpu.as_ref() else { return };
        preview::set_low_power(self.st.settings.preview_low_power);
        if is_main
            && let Some(f) = self.scaler.take(&gpu.device)
            && let Some(w) = self.main.as_mut()
        {
            self.st.preview_aspect = f.size[0] as f32 / f.size[1] as f32;
            self.st.preview_px = f.size;
            let view = f.texture.create_view(&Default::default());
            // Drawn pixel-aligned at its own size: nearest is exact, and
            // avoids a blur when the area is mid-resize.
            let filter = wgpu::FilterMode::Nearest;
            match self.st.preview_tex {
                Some(id) => w.renderer.update_egui_texture_from_wgpu_texture(&gpu.device, &view, filter, id),
                None => self.st.preview_tex = Some(w.renderer.register_native_texture(&gpu.device, &view, filter)),
            }
            self.preview_textures.push_back(f.texture);
            while self.preview_textures.len() > 2 {
                self.preview_textures.pop_front();
            }
            self.st.frames_shown += 1;
        }
        let windows = [(Which::Main, &mut self.main), (Which::Settings, &mut self.settings_win), (Which::Chat, &mut self.chat_win)];
        let Some((kind, win)) = windows.into_iter().find_map(|(k, w)| w.as_mut().filter(|w| w.window.id() == which).map(|w| (k, w))) else {
            return;
        };
        let input = win.egui.take_egui_input(&win.window);
        let st = &mut self.st;
        let out = win.ctx.run_ui(input, |ui| {
            match kind {
                Which::Main => ui::main_window(ui, st),
                Which::Settings => ui::settings_window(ui, st),
                Which::Chat => chat_ui::window(ui, st),
            }
        });
        win.egui.handle_platform_output(&win.window, out.platform_output);
        let delay = out.viewport_output.get(&egui::ViewportId::ROOT).map_or(Duration::MAX, |v| v.repaint_delay);
        win.repaint_at = if delay < Duration::from_secs(60) { Some(Instant::now() + delay) } else { None };
        let ppp = out.pixels_per_point;
        let prims = win.ctx.tessellate(out.shapes, ppp);
        let frame = match win.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            _ => {
                win.surface.configure(&gpu.device, &win.config);
                update_textures(gpu, win, &out.textures_delta);
                return;
            }
        };
        let (x, y) = theme::TRAFFIC_LIGHTS;
        macos::inset_traffic_lights(&win.window, x, y);
        let view = frame.texture.create_view(&Default::default());
        let px = [win.config.width, win.config.height];
        draw(gpu, win, &view, px, ppp, &prims, &out.textures_delta);
        win.window.pre_present_notify();
        gpu.queue.present(frame);
        // Drag the window by the toolbar (the titlebar is transparent).
        if ui::take_drag_request() {
            let _ = win.window.drag_window();
        }
    }
}

/// Upload every frame's textures, even when the frame itself is skipped, or
/// a later partial update targets a texture that was never allocated.
fn update_textures(gpu: &Gpu, win: &mut Win, delta: &egui::TexturesDelta) {
    for (id, deltas) in &delta.set {
        for d in deltas {
            win.renderer.update_texture(&gpu.device, &gpu.queue, *id, d);
        }
    }
    for id in &delta.free {
        win.renderer.free_texture(id);
    }
}

/// Draw one egui frame of `win` into `view`.
fn draw(gpu: &Gpu, win: &mut Win, view: &wgpu::TextureView, px: [u32; 2], ppp: f32, prims: &[egui::ClippedPrimitive], delta: &egui::TexturesDelta) {
    for (id, deltas) in &delta.set {
        for d in deltas {
            win.renderer.update_texture(&gpu.device, &gpu.queue, *id, d);
        }
    }
    let sd = egui_wgpu::ScreenDescriptor { size_in_pixels: px, pixels_per_point: ppp };
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    let extra = win.renderer.update_buffers(&gpu.device, &gpu.queue, &mut enc, prims, &sd);
    {
        let bg = theme::palette(win.ctx.theme() == egui::Theme::Dark).window;
        let [r, g, b, _] = bg.to_normalized_gamma_f32();
        let mut pass = enc
            .begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("egui"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: r as f64, g: g as f64, b: b as f64, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            })
            .forget_lifetime();
        win.renderer.render(&mut pass, prims, &sd);
    }
    gpu.queue.submit(extra.into_iter().chain([enc.finish()]));
    for id in &delta.free {
        win.renderer.free_texture(id);
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.menubar.is_some() {
            return;
        }
        // Opened where it was downloaded: move into Applications first, then reopen from there.
        if install::needs_move() && install::offer_move() {
            self.quit(el);
            return;
        }
        let mtm = objc2::MainThreadMarker::new().expect("main thread");
        let mb = menubar::MenuBar::new(mtm);
        let ok = crate::hotkey::register(HOTKEY_RECORD, crate::hotkey::KEY_R, crate::hotkey::CMD | crate::hotkey::SHIFT, || {
            push(Cmd::ToggleRecording)
        });
        if let Err(code) = ok {
            eprintln!("rec: could not register ⇧⌘R (error {code}); use the menu or the window instead");
            mb.hotkey_unavailable();
            self.st.hotkey_ok = false;
        }
        self.menubar = Some(mb);
        self._main_menu = Some(menubar::install_main_menu(mtm));
        macos::set_dock_icon();
        if std::env::var_os("REC_GUI_HIDDEN").is_some() {
            self.main_visible = false;
        } else {
            self.show_main(el);
        }
        if self.st.settings.chat_open && self.main_visible {
            self.show_chat(el);
        }
        if self.start_recording {
            push(Cmd::ToggleRecording);
        }
        if self.selftest.is_none() {
            push(Cmd::StartUpdater);
        }
        eprintln!("rec: app running (⇧⌘R toggles recording)");
    }

    fn user_event(&mut self, el: &ActiveEventLoop, _: ()) {
        self.tick(el);
        if let Some(w) = &self.main
            && self.main_visible
            && !w.occluded
        {
            w.window.request_redraw();
        }
        for w in [&self.settings_win, &self.chat_win].into_iter().flatten() {
            w.window.request_redraw();
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some((which, win)) = self.win(id) else { return };
        let resp = win.egui.on_window_event(&win.window, &event);
        match event {
            WindowEvent::CloseRequested => {
                match which {
                    Which::Main => self.hide_main(),
                    Which::Settings => self.settings_win = None,
                    Which::Chat => {
                        self.chat_win = None;
                        self.st.settings.chat_open = false;
                        let _ = self.st.settings.save();
                    }
                }
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                let s = win.window.inner_size();
                win.config.width = s.width.max(1);
                win.config.height = s.height.max(1);
                win.window.request_redraw();
                let win = match which {
                    Which::Main => &self.main,
                    Which::Settings => &self.settings_win,
                    Which::Chat => &self.chat_win,
                };
                if let (Some(g), Some(win)) = (&self.gpu, win) {
                    win.surface.configure(&g.device, &win.config);
                }
            }
            WindowEvent::Occluded(o) => {
                win.occluded = o;
                if !o {
                    win.window.request_redraw();
                }
                if which == Which::Main {
                    preview::set_wanted(self.main_visible && !o);
                }
            }
            WindowEvent::ThemeChanged(_) => {
                theme::set_accent(theme::system_accent());
                theme::apply(&win.ctx);
                if which == Which::Chat {
                    theme::add_world_font(&win.ctx);
                }
                win.window.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                self.redraw(id);
                if !self.st.cmds.is_empty() {
                    self.tick(el);
                }
            }
            _ => {
                if resp.repaint {
                    win.window.request_redraw();
                }
            }
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if self.last_tick.elapsed() >= Duration::from_millis(100) {
            self.last_tick = Instant::now();
            self.tick(el);
        }
        // Animate while capturing (preview, meters, timer); otherwise idle
        // with a slow tick for signals.
        let live = self.st.recording.is_some() || self.st.preview.is_some() || self.st.finishing || self.st.streaming();
        let now = Instant::now();
        let mut next = now + Duration::from_millis(if live { 100 } else { 250 });
        // The occlusion event only reports changes (not a window created
        // while the screen is locked): ask AppKit each pass.
        for (w, main) in [(self.main.as_mut(), true), (self.settings_win.as_mut(), false), (self.chat_win.as_mut(), false)] {
            if let Some(w) = w {
                let o = macos::is_occluded(&w.window);
                if o != w.occluded {
                    w.occluded = o;
                    if main {
                        preview::set_wanted(self.main_visible && !o);
                    }
                }
            }
        }
        for (w, animated) in [(self.main.as_mut(), true), (self.settings_win.as_mut(), true), (self.chat_win.as_mut(), false)] {
            let Some(w) = w else { continue };
            let visible = w.window.is_visible().unwrap_or(true) && !w.occluded;
            // The chat only changes when a message comes in, which wakes us.
            if live && visible && animated {
                // Timer, meters: ~15 fps; preview frames wake us on arrival.
                w.window.request_redraw();
            }
            if let Some(t) = w.repaint_at.filter(|_| !w.occluded) {
                if t <= now {
                    w.repaint_at = None;
                    w.window.request_redraw();
                } else {
                    next = next.min(t);
                }
            }
        }
        el.set_control_flow(ControlFlow::WaitUntil(next));
    }
}

/// REC_GUI_SELFTEST=1: drive the real app paths on a timer (preview,
/// record via the hotkey's command, pause/resume, stop, settings window,
/// close) and print what happened.
#[derive(Default)]
struct SelfTest {
    t0: Option<Instant>,
    step: u32,
    /// Start time of the preview session before an overlay change.
    session_before: Option<Instant>,
    /// Chat messages printed.
    seen: usize,
}

impl SelfTest {
    fn step(&mut self, app: &mut App) {
        let t = self.t0.get_or_insert_with(Instant::now).elapsed().as_secs_f64();
        // REC_GUI_SELFTEST=terminate: quit the way the Dock does
        // (-[NSApp terminate:]) mid-recording; the file must be finalized.
        // REC_GUI_SELFTEST=move: a copy started from a read-only volume moves itself to
        // REC_MOVE_TO and reopens from there (install::offer_move). The reopened copy says
        // where it runs, in relaunched.txt in the output folder, and quits.
        if std::env::var("REC_GUI_SELFTEST").as_deref() == Ok("move") {
            if self.step == 0 && t > 1.0 {
                let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
                let args: Vec<String> = std::env::args().skip(1).collect();
                let report = format!("exe={exe}\nneeds_move={}\nargs={}\n", install::needs_move(), args.join(" "));
                let _ = std::fs::write(app.st.settings.output_dir.join("relaunched.txt"), report);
                push(Cmd::Quit);
                self.step = 1;
            }
            return;
        }
        if std::env::var("REC_GUI_SELFTEST").as_deref() == Ok("terminate") {
            match self.step {
                0 if t > 2.0 => {
                    push(Cmd::ToggleRecording);
                    self.step = 1;
                }
                1 if t > 5.0 => {
                    println!("selftest: recording={} -> NSApp terminate:", app.st.recording.is_some());
                    let mtm = objc2::MainThreadMarker::new().unwrap();
                    objc2_app_kit::NSApplication::sharedApplication(mtm).terminate(None);
                    self.step = 2;
                }
                _ => {}
            }
            return;
        }
        // REC_GUI_SELFTEST=hide: while recording, hide the app REC_HIDE_APP
        // (a bundle ID), show it again and hide only its window titled
        // REC_HIDE_WINDOW, as the sidebar does. Each change prints the
        // recording's time, for scripts/hidecheck.py.
        if std::env::var("REC_GUI_SELFTEST").as_deref() == Ok("hide") {
            use crate::settings::{HiddenApp, HiddenWindow};
            let at = |app: &App| app.st.recording.as_ref().map_or(0.0, |r| r.recorded_secs());
            match self.step {
                0 if t > 2.0 => {
                    push(Cmd::ToggleRecording);
                    self.step = 1;
                }
                1 if t > 4.5 => {
                    let bundle_id = std::env::var("REC_HIDE_APP").unwrap_or_default();
                    app.st.settings.hidden_apps.push(HiddenApp { bundle_id, name: String::new() });
                    println!("selftest: hide app at {:.3}", at(app));
                    self.step = 2;
                }
                2 if t > 7.0 => {
                    let title = std::env::var("REC_HIDE_WINDOW").unwrap_or_default();
                    load_devices(&mut app.st);
                    let found = app.st.hideable_windows.iter().find(|(_, l)| l.ends_with(&format!(" — {title}"))).cloned();
                    app.st.settings.hidden_apps.clear();
                    if let Some((id, label)) = found.clone() {
                        app.st.settings.hidden_windows.push(HiddenWindow { id, label });
                    }
                    println!("selftest: show app, hide window found={} at {:.3}", found.is_some(), at(app));
                    self.step = 3;
                }
                3 if t > 9.5 => {
                    push(Cmd::ToggleRecording);
                    self.step = 4;
                }
                4 if !app.st.finishing && app.st.recording.is_none() => {
                    println!("selftest: saved={:?} error={:?}", app.st.last_file, app.st.error);
                    push(Cmd::Quit);
                    self.step = 5;
                }
                _ => {}
            }
            return;
        }
        // REC_GUI_SELFTEST=live: replay buffer and a stream to every enabled
        // destination keep running across window close and a recording;
        // then the replay is saved with the hotkey's command.
        if std::env::var("REC_GUI_SELFTEST").as_deref() == Ok("live") {
            let streaming = !app.st.settings.stream_urls().is_empty();
            let live = app.st.streams.iter().filter(|s| s.status.as_ref().is_some_and(|s| s.live)).count();
            // Go Live makes the streams in the background, so there are none
            // for a moment.
            let all_live = live == app.st.settings.stream_urls().len();
            match self.step {
                0 if t > 2.0 => {
                    println!("selftest: replay on={}", app.st.replay_stats.is_some());
                    if streaming {
                        push(Cmd::ToggleStream);
                    }
                    self.step = 1;
                }
                // The window stays open until t = 6 s, so the live state
                // can be looked at.
                1 if all_live || t > 6.0 => {
                    println!("selftest: live on {live} of {} destinations, window open, error={:?}", app.st.streams.len(), app.st.error);
                    self.step = 2;
                }
                2 if t > 6.0 => {
                    app.hide_main();
                    println!("selftest: window hidden, live session={}", app.st.preview.is_some());
                    push(Cmd::ToggleRecording);
                    self.step = 3;
                }
                3 if t > 9.0 => {
                    push(Cmd::ToggleRecording);
                    self.step = 4;
                }
                4 if t > 11.0 && !app.st.finishing => {
                    println!("selftest: after recording live session={} saved={:?}", app.st.preview.is_some(), app.st.last_file);
                    push(Cmd::SaveReplay);
                    self.step = 5;
                }
                5 if app.st.notice.is_some() || app.st.error.is_some() || t > 27.0 => {
                    let held = app.st.replay_stats.map_or(0.0, |r| r.0);
                    println!("selftest: replay saved={:?} held={held:.1}s error={:?}", app.st.last_file, app.st.error);
                    for s in &app.st.streams {
                        let Some(st) = &s.status else { continue };
                        println!(
                            "selftest: stream {} live={} state={} bitrate={:.1}Mb/s dropped={} reconnects={}",
                            s.dest.name(),
                            st.live,
                            st.state,
                            st.bitrate / 1e6,
                            st.dropped_frames,
                            st.reconnects
                        );
                    }
                    push(Cmd::Quit);
                    self.step = 6;
                }
                _ => {}
            }
            return;
        }
        // REC_GUI_SELFTEST=interrupt (with REC_TEST_PATTERN): stream and
        // record, then stop the capture the way macOS does. The recording
        // and the stream must both carry on. With REC_SELFTEST_FAIL the
        // recording fails instead, and only the stream carries on. With
        // "record_streams" in the settings, Go Live and Stop Streaming start
        // and stop the recording.
        if std::env::var("REC_GUI_SELFTEST").as_deref() == Ok("interrupt") {
            let report = |app: &App, what: &str| {
                let sess = app.st.recording.as_ref().or(app.st.preview.as_ref());
                println!(
                    "selftest: {what} t={t:.1} recording={} recorded={:.1} capturing={} error={:?}",
                    app.st.recording.is_some(),
                    app.st.recording.as_ref().map_or(0.0, |r| r.recorded_secs()),
                    sess.is_some(),
                    app.st.error
                );
                for s in &app.st.streams {
                    let Some(st) = &s.status else { continue };
                    println!("selftest: {what} stream live={} state={} bitrate={:.2}Mb/s", st.live, st.state, st.bitrate / 1e6);
                }
            };
            match self.step {
                0 if t > 2.0 => {
                    push(Cmd::ToggleStream);
                    self.step = 1;
                }
                1 if t > 4.0 => {
                    if !app.st.settings.record_streams {
                        push(Cmd::ToggleRecording);
                    }
                    self.step = 2;
                }
                2 if t > 9.0 => {
                    report(app, "before");
                    match &app.st.recording {
                        Some(r) if std::env::var_os("REC_SELFTEST_FAIL").is_some() => r.fail("the self-test failed it"),
                        _ => crate::synth::interrupt(),
                    }
                    self.step = 3;
                }
                3 if t > 19.0 => {
                    report(app, "after");
                    if app.st.settings.record_streams {
                        push(Cmd::ToggleStream);
                    } else if app.st.recording.is_some() {
                        push(Cmd::ToggleRecording);
                    }
                    self.step = 4;
                }
                4 if t > 21.0 && !app.st.finishing && app.st.recording.is_none() => {
                    println!("selftest: saved={:?} error={:?}", app.st.last_file, app.st.error);
                    push(Cmd::Quit);
                    self.step = 5;
                }
                _ => {}
            }
            return;
        }
        // REC_GUI_SELFTEST=accounts (with scripts/fakeapis.py as
        // REC_TEST_API): sign in to YouTube and Twitch, go live on both with
        // a title, change it, stop, and go live again.
        if std::env::var("REC_GUI_SELFTEST").as_deref() == Ok("accounts") {
            use crate::accounts::{Client, Service};
            let both = Service::ALL.iter().all(|s| app.st.accounts.signed_in(*s));
            let live = app.st.streams.iter().filter(|s| s.status.as_ref().is_some_and(|s| s.live)).count();
            match self.step {
                0 if t > 1.0 => {
                    for s in Service::ALL {
                        app.st.accounts.set_client(s, Some(Client { id: "test-app".into(), secret: "test-secret".into(), bearer: "test-bearer".into() })).unwrap();
                        app.st.accounts.sign_in(s, macos::open_url);
                    }
                    self.step = 1;
                }
                1 if both || t > 12.0 => {
                    for s in Service::ALL {
                        println!("selftest: {} {:?} error={:?}", s.name(), app.st.accounts.state(s), app.st.accounts.error(s));
                    }
                    push(Cmd::ToggleStream);
                    self.step = 2;
                }
                2 if (live == app.st.streams.len() && live > 0 && app.st.streams.iter().all(|s| !s.starting_on_x())) || t > 30.0 => {
                    println!("selftest: live on {live} of {} error={:?}", app.st.streams.len(), app.st.error);
                    println!("selftest: broadcast={:?}", app.st.settings.open_broadcast);
                    app.st.settings.stream_title = "Second title".into();
                    push(Cmd::UpdateTitle);
                    self.step = 3;
                    self.t0 = Some(Instant::now());
                }
                3 if t > 8.0 => {
                    push(Cmd::ToggleStream);
                    self.step = 4;
                }
                4 if t > 10.0 && (app.st.settings.open_broadcast.is_none() || t > 30.0) => {
                    println!("selftest: stopped streams={} broadcast={:?} error={:?}", app.st.streams.len(), app.st.settings.open_broadcast, app.st.error);
                    push(Cmd::Quit);
                    self.step = 5;
                }
                _ => {}
            }
            return;
        }
        // REC_GUI_SELFTEST=chat (with scripts/fakeapis.py): sign in, go live
        // with the chat window open, and print the chat as it changes. The
        // script that runs this sends the messages and the trouble. It ends
        // when a message says "goodbye".
        if std::env::var("REC_GUI_SELFTEST").as_deref() == Ok("chat") {
            use crate::accounts::{Client, Service};
            let both = Service::ALL.iter().all(|s| app.st.accounts.signed_in(*s));
            app.st.chat.view(|l| {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
                for m in l.messages.iter().skip(self.seen) {
                    println!("selftest: + {now:.2} {} {}", m.service.name(), m.text);
                }
                self.seen = l.messages.len();
            });
            match self.step {
                0 if t > 1.0 => {
                    push(Cmd::ShowChat);
                    for s in Service::ALL {
                        app.st.accounts.set_client(s, Some(Client { id: "test-app".into(), secret: "test-secret".into(), bearer: "test-bearer".into() })).unwrap();
                        app.st.accounts.sign_in(s, macos::open_url);
                    }
                    self.step = 1;
                }
                1 if both => {
                    push(Cmd::ToggleStream);
                    self.step = 2;
                }
                2 if app.st.chat.view(|l| l.status.iter().all(|s| *s == crate::chat::Status::On)) && app.st.streams.iter().all(|s| !s.starting_on_x()) => {
                    println!("selftest: chat on at {t:.1}");
                    self.step = 3;
                }
                3 if app.st.chat.view(|l| l.messages.iter().any(|m| m.text == "say it")) => {
                    app.st.say(crate::chat::To::All, "hello from Rec".into());
                    self.step = 4;
                }
                4 if app.st.chat.view(|l| l.messages.iter().any(|m| m.text == "goodbye")) => {
                    app.st.chat.view(|l| {
                        for m in &l.messages {
                            println!("selftest: {} {}: {} {:?} {:?} removed={}", m.service.name(), m.user, m.text, m.kind, m.badges, m.removed);
                        }
                        println!("selftest: status={:?} error={:?}", l.status, l.error);
                    });
                    // Signed out, then in again and changed their mind: no
                    // sign-in may be left.
                    app.st.accounts.sign_out(Service::Twitch);
                    app.st.accounts.sign_in(Service::Twitch, |_| {});
                    app.st.accounts.cancel_sign_in(Service::Twitch);
                    self.step = 5;
                    self.t0 = Some(Instant::now());
                }
                5 if t > 2.0 => {
                    push(Cmd::Quit);
                    self.step = 6;
                }
                _ => {}
            }
            return;
        }
        // REC_GUI_SELFTEST=edges: going live and stopping at awkward moments,
        // with the settings' two servers and a third (Kick) without a key.
        // Each line says what should be true.
        if std::env::var("REC_GUI_SELFTEST").as_deref() == Ok("edges") {
            let say = |app: &App, what: &str, ok: bool| {
                println!("selftest: {} {what} (streams={} going_live={} cover={:?} error={:?})", if ok { "ok" } else { "BAD" }, app.st.streams.len(), app.st.going_live, app.st.cover, app.st.error);
            };
            let kick = |app: &mut App, on: bool| app.st.settings.stream_dests.iter_mut().filter(|d| d.dest == "kick").for_each(|d| d.enabled = on);
            let soon = |c: Option<Cover>| matches!(c, Some(Cover::Soon(_)));
            if t < 2.0 + self.step as f64 * 1.5 {
                return;
            }
            self.step += 1;
            match self.step {
                1 => {
                    kick(app, true);
                    push(Cmd::ToggleStream);
                }
                2 => {
                    say(app, "a Go Live that fails leaves no card and no stream", app.st.cover.is_none() && !app.st.streaming() && app.st.error.is_some());
                    kick(app, false);
                    // Go Live, and Stop before it got anywhere.
                    push(Cmd::ToggleStream);
                    push(Cmd::ToggleStream);
                }
                3 => {
                    say(app, "one that is cancelled does neither", app.st.cover.is_none() && !app.st.streaming() && !app.st.going_live);
                    push(Cmd::ToggleStream);
                }
                4 => {
                    say(app, "Go Live starts behind the card", soon(app.st.cover) && app.st.streams.len() == 2);
                    push(Cmd::ToggleBack);
                }
                5 => {
                    say(app, "the break shortcut covers the countdown", app.st.cover == Some(Cover::Back));
                    push(Cmd::ToggleBack);
                }
                6 => {
                    say(app, "and gives it back instead of the screen", soon(app.st.cover));
                    app.st.settings.stream_dests.iter_mut().filter(|d| d.dest == "twitch").for_each(|d| d.enabled = false);
                    push(Cmd::SyncStreams);
                }
                7 => {
                    say(app, "one platform goes, the other stays", app.st.streams.len() == 1);
                    // On again, and Stop Streaming while it is getting ready.
                    app.st.settings.stream_dests.iter_mut().filter(|d| d.dest == "twitch").for_each(|d| d.enabled = true);
                    push(Cmd::SyncStreams);
                    push(Cmd::ToggleStream);
                }
                8 | 9 => say(app, "Stop Streaming stops the one that was coming, too", !app.st.streaming() && !app.st.going_live && app.st.cover.is_none()),
                10 => push(Cmd::Quit),
                _ => {}
            }
            return;
        }
        // REC_GUI_SELFTEST=golive: a stream the way people run one, for
        // scripts/golivecheck.py. Go live on two platforms behind a card,
        // record, uncover, turn on a camera the recording began without, take
        // a break, and turn one platform off and on again. Each step prints
        // the recording's time.
        if std::env::var("REC_GUI_SELFTEST").as_deref() == Ok("golive") {
            let steps: [(f64, &str); 10] =
                [(2.0, "live"), (5.0, "record"), (9.0, "uncover"), (12.0, "camera"), (17.0, "break"), (20.0, "back"), (23.0, "off"), (28.0, "on"), (34.0, "stop recording"), (36.0, "stop")];
            let Some(&(at, what)) = steps.get(self.step as usize) else {
                if self.step == 10 && t > 38.0 && !app.st.finishing {
                    println!("selftest: saved={:?} error={:?}", app.st.last_file, app.st.error);
                    push(Cmd::Quit);
                    self.step += 1;
                }
                return;
            };
            if t < at {
                return;
            }
            self.step += 1;
            let twitch = |app: &mut App, on: bool| {
                app.st.settings.stream_dests.iter_mut().filter(|d| d.dest == "twitch").for_each(|d| d.enabled = on);
                push(Cmd::SyncStreams);
            };
            println!(
                "selftest: {what} recorded={:.3} encodes={} streams={} viewers={:?} cover={:?}",
                app.st.recording.as_ref().map_or(0.0, |r| r.recorded_secs()),
                app.st.live.encodes(),
                app.st.streams.len(),
                app.st.viewers(),
                app.st.cover.is_some()
            );
            match what {
                "live" => push(Cmd::ToggleStream),
                "record" | "stop recording" => push(Cmd::ToggleRecording),
                "uncover" => push(Cmd::Cover(None)),
                "camera" => app.st.settings.scene = Scene::ScreenCam,
                "break" | "back" => push(Cmd::ToggleBack),
                "off" => twitch(app, false),
                "on" => twitch(app, true),
                _ => push(Cmd::ToggleStream),
            }
            return;
        }
        // REC_GUI_SELFTEST=separate: record about 3 s with the settings as
        // saved (the files option among them) and list the files written.
        if std::env::var("REC_GUI_SELFTEST").as_deref() == Ok("separate") {
            match self.step {
                0 if t > 2.0 => {
                    push(Cmd::ToggleRecording);
                    self.step = 1;
                }
                1 if t > 5.0 => {
                    println!("selftest: recording={} error={:?}", app.st.recording.is_some(), app.st.error);
                    push(Cmd::ToggleRecording);
                    self.step = 2;
                }
                2 if !app.st.finishing && app.st.recording.is_none() => {
                    let files = app.st.last_file.as_deref().map(crate::separate::recording_files).unwrap_or_default();
                    println!("selftest: saved={:?} files={files:?} error={:?}", app.st.last_file, app.st.error);
                    push(Cmd::Quit);
                    self.step = 3;
                }
                _ => {}
            }
            return;
        }
        // REC_GUI_SELFTEST=levels (with REC_TEST_PATTERN, whose beeps are the
        // system audio): move the system fader while recording, from 0 dB to
        // -12 dB, muted, then 0 dB again, and save the replay buffer.
        // scripts/levelcheck.py checks that both files follow the fader.
        if std::env::var("REC_GUI_SELFTEST").as_deref() == Ok("levels") {
            let s = &mut app.st.settings;
            let mut set = |db: f32, muted: bool| {
                (s.system_gain_db, s.system_muted) = (db, muted);
                println!("selftest: system fader {db} dB muted={muted} t={t:.2}");
            };
            match self.step {
                0 if t > 2.0 => {
                    push(Cmd::ToggleRecording);
                    self.step = 1;
                }
                1 if t > 4.5 => {
                    set(-12.0, false);
                    self.step = 2;
                }
                2 if t > 6.5 => {
                    set(-12.0, true);
                    self.step = 3;
                }
                3 if t > 8.5 => {
                    set(0.0, false);
                    self.step = 4;
                }
                4 if t > 10.5 => {
                    push(Cmd::ToggleRecording);
                    self.step = 5;
                }
                5 if !app.st.finishing && app.st.recording.is_none() => {
                    println!("selftest: saved={:?} error={:?}", app.st.last_file, app.st.error);
                    push(Cmd::SaveReplay);
                    self.step = 6;
                }
                6 if app.st.notice.is_some() || app.st.error.is_some() || t > 25.0 => {
                    println!("selftest: replay saved={:?} error={:?}", app.st.last_file, app.st.error);
                    push(Cmd::Quit);
                    self.step = 7;
                }
                _ => {}
            }
            return;
        }
        match self.step {
            0 if t > 3.0 => {
                println!("selftest: idle preview session={} frame_shown={}", app.st.preview.is_some(), app.st.frames_shown > 0);
                app.st.frames_shown = 0;
                push(Cmd::ToggleRecording);
                self.step = 1;
            }
            1 if t > 4.0 => {
                println!("selftest: recording={} error={:?}", app.st.recording.is_some(), app.st.error);
                push(Cmd::TogglePause);
                self.step = 2;
            }
            2 if t > 5.5 => {
                println!("selftest: paused={}", app.st.is_paused());
                push(Cmd::TogglePause);
                self.step = 3;
            }
            3 if t > 8.0 => {
                println!("selftest: preview during recording frame_shown={}", app.st.frames_shown > 0);
                println!(
                    "selftest: status title={:?} recorded={:.2}s wall={:.2}s",
                    app.menubar.as_ref().and_then(|m| m.title()),
                    app.st.recording.as_ref().map_or(0.0, |s| s.recorded_secs()),
                    app.st.recording.as_ref().map_or(0.0, |s| s.started.elapsed().as_secs_f64())
                );
                push(Cmd::ToggleRecording);
                self.step = 4;
            }
            4 if !app.st.finishing && app.st.recording.is_none() => {
                println!("selftest: saved={:?} error={:?}", app.st.last_file, app.st.error);
                push(Cmd::ShowSettings);
                self.step = 5;
            }
            5 if t > 9.0 && app.st.preview.is_some() => {
                // Move and restyle the overlay: must apply live, not restart.
                self.session_before = app.st.preview.as_ref().map(|s| s.started);
                app.st.settings.pip_place = crate::compose::Place::At([0.3, 0.4]);
                app.st.settings.pip_shape = crate::compose::Shape::Squircle;
                // Warm the camera's picture: also live.
                if let Some((_, name)) = app.st.camera_in_use.clone() {
                    let mut look = app.st.settings.look(&name);
                    look.adjust.temperature = 4000.0;
                    look.adjust.sharpness = -1.0;
                    app.st.settings.set_look(&name, look);
                }
                self.step = 6;
            }
            6 if t > 10.0 => {
                let now = app.st.preview.as_ref().map(|s| s.started);
                println!(
                    "selftest: overlay change live={} applied={}",
                    now.is_some() && now == self.session_before,
                    app.st.pip_applied.as_ref() == Some(&app.st.settings.pip_spec())
                );
                let look = app.st.camera_in_use.as_ref().map(|(_, name)| app.st.settings.look(name).adjust);
                println!(
                    "selftest: camera adjust live={} applied={}",
                    now.is_some() && now == self.session_before,
                    look.is_some_and(|a| !a.is_neutral() && app.st.adjust_applied == Some(a))
                );
                println!(
                    "selftest: settings window={} preview_restarted={}",
                    app.settings_win.is_some(),
                    app.st.preview.is_some()
                );
                app.hide_main();
                println!("selftest: after close preview_session={}", app.st.preview.is_some());
                push(Cmd::Quit);
                self.step = 7;
            }
            _ => {}
        }
    }
}

pub fn run(start_recording: bool, settings: bool, window: Option<u32>) -> Result<()> {
    use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
    unsafe {
        libc::signal(libc::SIGINT, on_sigint as *const () as usize);
        libc::signal(libc::SIGTERM, on_sigterm as *const () as usize);
        libc::signal(libc::SIGHUP, on_sigterm as *const () as usize);
    }
    record::install_pause_signals();
    let el = EventLoop::<()>::with_user_event()
        // A regular app: Dock icon (support/AppIcon.icns) and a menu bar.
        .with_activation_policy(ActivationPolicy::Regular)
        .with_default_menu(false)
        .build()?;
    let _ = PROXY.set(Mutex::new(el.create_proxy()));
    dock::install();
    let mut app = App::new(start_recording);
    app.st.settings.window = window;
    if settings {
        push(Cmd::ShowSettings);
    }
    el.run_app(&mut app)?;
    let _ = std::fs::remove_file(record::pidfile_path());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_update_keeps_the_same_display() {
        // macOS lists the external display first, the main one second.
        let listed = [2, 1, 3];
        assert_eq!(number_from_listed(&listed, 1), 2, "still the external one");
        assert_eq!(number_from_listed(&listed, 2), 1, "still the main one");
        assert_eq!(number_from_listed(&listed, 3), 3);
        assert_eq!(number_from_listed(&listed, 4), 4, "not connected");
        assert_eq!(number_from_listed(&[1], 1), 1);
    }

    #[test]
    fn a_display_keeps_its_identity() {
        let (external, laptop, tv) = (7, 1, 9);
        let listed = [external, laptop, tv];
        assert_eq!(find_display(&listed, &listed, 1, None), Some((1, external)));
        // The external one is unplugged: number 1 is the laptop's now, and
        // that isn't what was picked.
        assert_eq!(find_display(&[laptop, tv], &listed, 1, Some((1, external))), None);
        assert_eq!(find_display(&[laptop, tv], &[laptop, tv], 1, Some((1, external))), None, "also with a fresh list");
        // The others only change their numbers.
        assert_eq!(find_display(&[laptop, tv], &listed, 3, Some((3, tv))), Some((2, tv)));
        // Back again, in another order.
        assert_eq!(find_display(&[laptop, external], &listed, 1, Some((1, external))), Some((2, external)));
        // Picking another one from the list replaces it.
        assert_eq!(find_display(&[laptop, tv], &[laptop, tv], 2, Some((1, external))), Some((2, tv)));
        assert_eq!(find_display(&[laptop], &[laptop], 4, None), None);
        assert_eq!(find_display(&[], &[], 0, None), None);
        // The setting follows it: gone, back in another place, then picked anew.
        assert_eq!(new_number(&[laptop, tv], 1, Some((1, external))), Some(0));
        assert_eq!(find_display(&[laptop, tv], &[laptop, tv], 0, Some((0, external))), None);
        assert_eq!(new_number(&[laptop, tv, external], 0, Some((0, external))), Some(3));
        assert_eq!(new_number(&[laptop, tv], 2, Some((1, external))), None);
        assert_eq!(new_number(&[], 1, Some((1, external))), None, "the list couldn't be read");
    }

    #[test]
    fn talking_while_muted_is_told_once() {
        let run = |levels: &[(f32, f32)]| {
            let (mut t, mut told) = (0.0, 0);
            for &(db, secs) in levels {
                for _ in 0..(secs * 10.0) as usize {
                    let (next, tell) = muted_talk(t, db, 0.1);
                    t = next;
                    told += tell as u32;
                }
            }
            told
        };
        assert_eq!(run(&[(-60.0, 60.0)]), 0, "a quiet room");
        assert_eq!(run(&[(-20.0, 0.5), (-60.0, 5.0), (-10.0, 1.0), (-60.0, 5.0)]), 0, "a cough, then a door");
        assert_eq!(run(&[(-30.0, 1.5), (-60.0, 0.6), (-30.0, 2.0)]), 1, "talking with a pause");
        assert_eq!(run(&[(-30.0, 60.0)]), 1, "not again and again");
    }

    #[test]
    fn missing_permissions_banner_points_at_its_button() {
        let e = anyhow::Error::from(record::MissingPermissions(vec!["Screen & System Audio Recording", "Microphone"]));
        // The CLI keeps telling people to run `rec permissions --request`.
        assert!(format!("{e:#}").contains("run `rec permissions --request`"));
        let (msg, missing) = preview_error(&e);
        assert!(missing);
        assert_eq!(
            msg,
            "Preview unavailable: Rec needs permission for Screen & System Audio Recording, Microphone. Click Request Permissions, then allow Rec when macOS asks or in System Settings > Privacy & Security."
        );
        let (msg, missing) = preview_error(&anyhow::anyhow!("no displays"));
        assert!(!missing);
        assert_eq!(msg, "Preview unavailable: no displays");
    }
}
