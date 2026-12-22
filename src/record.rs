//! Recording session orchestration.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use crate::camera::{self, Camera, Mic};
use crate::capture::{Capture, Spec};
use crate::synth::TestCamera;
use crate::compose::{Compositor, PipSpec, Scene};
use crate::screen::{self, ScreenConfig};
use crate::tcc::{self, Status};
use crate::util::*;
use crate::writer::{AudioLayout, Codec, PreviewFn, Sink, Stats, VideoSpec};

type OnInterrupted = Box<dyn Fn(String) + Send>;

pub struct Shared {
    pub sink: Mutex<Option<Sink>>,
    pub error: Mutex<Option<String>>,
    /// Set when the session must end (error from a capture source/writer).
    pub stop: Arc<AtomicBool>,
    /// The person ended the capture from macOS's screen sharing menu: it
    /// must not start again by itself.
    pub stopped_by_user: AtomicBool,
    on_interrupted: Mutex<Option<OnInterrupted>>,
}

impl Shared {
    pub fn new(sink: Option<Sink>) -> Shared {
        Shared {
            sink: Mutex::new(sink),
            error: Mutex::new(None),
            stop: Arc::new(AtomicBool::new(false)),
            stopped_by_user: AtomicBool::new(false),
            on_interrupted: Mutex::new(None),
        }
    }

    /// `f` hears why the screen source stopped (see `capture`).
    pub fn on_interrupted(&self, f: impl Fn(String) + Send + 'static) {
        *self.on_interrupted.lock().unwrap() = Some(Box::new(f));
    }

    /// The screen source stopped by itself: start it again, or end the
    /// session if nothing can.
    pub fn interrupted(&self, msg: String) {
        match &*self.on_interrupted.lock().unwrap() {
            Some(f) => f(msg),
            None => self.fail(msg),
        }
    }

    pub fn with(&self, f: impl FnOnce(&mut Sink)) {
        if let Some(s) = self.sink.lock().unwrap().as_mut() {
            f(s);
        }
    }
    pub fn fail(&self, msg: String) {
        let mut e = self.error.lock().unwrap();
        if e.is_none() {
            *e = Some(msg);
        }
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Set by SIGINT/SIGTERM/SIGHUP in CLI mode.
static STOP: AtomicBool = AtomicBool::new(false);
/// Pause/resume requests (SIGUSR1/SIGUSR2 from `rec-rs pause`/`resume`).
pub static PAUSE_REQ: AtomicBool = AtomicBool::new(false);
pub static RESUME_REQ: AtomicBool = AtomicBool::new(false);
/// Save-replay request (SIGINFO from `rec-rs save-replay`).
pub static REPLAY_REQ: AtomicBool = AtomicBool::new(false);

extern "C" fn on_info_signal(_: libc::c_int) {
    REPLAY_REQ.store(true, Ordering::SeqCst);
}

pub extern "C" fn on_pause_signal(sig: libc::c_int) {
    if sig == libc::SIGUSR1 {
        PAUSE_REQ.store(true, Ordering::SeqCst);
    } else {
        RESUME_REQ.store(true, Ordering::SeqCst);
    }
}

pub fn install_pause_signals() {
    unsafe {
        libc::signal(libc::SIGUSR1, on_pause_signal as *const () as usize);
        libc::signal(libc::SIGUSR2, on_pause_signal as *const () as usize);
        libc::signal(libc::SIGINFO, on_info_signal as *const () as usize);
    }
}
static SIGNALS: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
    // A second Ctrl-C while finalizing aborts immediately.
    if SIGNALS.fetch_add(1, Ordering::SeqCst) >= 1 {
        unsafe { libc::_exit(130) };
    }
}

pub struct Options {
    pub output: PathBuf,
    pub size: (usize, usize),
    /// The capture target's native pixel size. Larger targets are captured
    /// at this size and scaled with `scale::FrameScaler` (ScreenCaptureKit's
    /// own downscale is soft).
    pub native: (usize, usize),
    pub fps: u32,
    pub codec: Codec,
    pub bitrate: u64,
    pub system_audio: bool,
    pub mic: Option<Option<String>>,
    /// Set when the requested mic isn't connected and the default is used.
    pub mic_warning: Option<String>,
    pub webcam: Option<Option<String>>,
    /// The camera picture size to ask for.
    pub cam_resolution: camera::CamResolution,
    /// Software adjustments to the camera picture (`look`), in the preview
    /// and the recording alike; `Session::set_cam_adjust` changes them live.
    pub cam_adjust: crate::look::Adjust,
    pub pip: PipSpec,
    /// Apps and windows left out of a display capture; `Session::set_hide`
    /// changes them live.
    pub hide: crate::screen::Hide,
    pub cursor: bool,
    pub clicks: bool,
    pub duration: Option<f64>,
    pub quiet: bool,
    /// Replace the screen with a generated pattern (Some(noise)).
    pub test_pattern: Option<bool>,
    /// Which files to write: the composed video, the screen and the camera
    /// separately, or both (`--separate`, `--composed`).
    pub files: crate::separate::Files,
    /// A generated microphone instead of the real one.
    pub test_mic: bool,
    /// A generated camera instead of the webcam (Some(letterbox)).
    pub test_camera: Option<bool>,
    pub audio_layout: AudioLayout,
    /// [system, mic] fader levels at the start; `Session::set_volumes`
    /// changes them live.
    pub volumes: [crate::mixer::Volume; 2],
    pub mic_backend: MicBackend,
    /// Initial scene (only Screen without a webcam).
    pub scene: Scene,
    /// System audio offset in ms; None = the output device's latency.
    pub system_offset_ms: Option<f64>,
    /// Microphone offset in ms.
    pub mic_offset_ms: f64,
    /// Write the recording file (false: replay buffer / streams only).
    pub write: bool,
    /// Start a new file every this many seconds of output.
    pub split: Option<f64>,
    /// A card that covers the picture from the first frame.
    pub card: Option<crate::card::Card>,
    /// Shared live encode for the replay buffer and streams.
    pub live: Option<Arc<crate::live::Live>>,
    /// Stream destinations (URL, key, encode) to start with the session.
    pub streams: Vec<(String, String, crate::live::LiveConfig)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum MicBackend {
    /// ScreenCaptureKit microphone capture (same clock/stream as the screen).
    Sck,
    /// AVCaptureSession audio input.
    Avcapture,
}

/// The privacy grants a session needs and doesn't have. It displays as the CLI's
/// error. The app writes its own banner, which points at its Request
/// Permissions button.
#[derive(Debug)]
pub struct MissingPermissions(pub Vec<&'static str>);

impl std::fmt::Display for MissingPermissions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "missing permission(s): {}\n  run `rec permissions --request`, then enable Rec in System Settings > Privacy & Security",
            self.0.join(", ")
        )
    }
}

impl std::error::Error for MissingPermissions {}

pub fn check_permissions(o: &Options) -> Result<()> {
    let mut missing = vec![];
    if o.test_pattern.is_none() && tcc::screen_status() != Status::Granted {
        missing.push("Screen & System Audio Recording");
    }
    if o.mic.is_some() && !o.test_mic && tcc::mic_status() != Status::Granted {
        missing.push("Microphone");
    }
    if o.webcam.is_some() && o.test_camera.is_none() && tcc::camera_status() != Status::Granted {
        missing.push("Camera");
    }
    if !missing.is_empty() {
        return Err(MissingPermissions(missing).into());
    }
    Ok(())
}

/// A running capture session: recording to a file, or preview-only.
pub struct Session {
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    pacer: Option<std::thread::JoinHandle<()>>,
    /// The screen (or the test pattern), kept running.
    screen: Option<Capture>,
    test_cam: Option<TestCamera>,
    cam: Option<Camera>,
    av_mic: Option<Mic>,
    /// Keeps App Nap and timer coalescing off while capturing.
    activity: Option<SendBox<objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>>>>,
    /// Watches the disk while a file is written.
    disk: Option<std::thread::JoinHandle<()>>,
    room: Arc<Mutex<DiskRoom>>,
    pub output: Option<PathBuf>,
    /// The files the recording starts with, `output` first (see `separate::outputs`).
    pub outputs: Vec<PathBuf>,
    pub started: Instant,
    pub description: String,
}

/// What the disk watch found.
#[derive(Default, Clone, Copy, Debug)]
pub struct DiskRoom {
    /// Recording time left, in seconds.
    pub left: Option<f64>,
    /// Set when it passes a warning mark, until `Session::take_low_disk`.
    low: Option<f64>,
}

impl Options {
    /// The most the recording can write per second, in bytes.
    pub fn bytes_per_sec(&self) -> f64 {
        let sources = self.system_audio as usize + self.mic.is_some() as usize;
        let (w, h) = self.cam_resolution.size();
        crate::disk::rate(self.size, (w as usize, h as usize), self.fps, self.codec, self.bitrate, self.files, self.audio_layout, sources)
    }
}

/// A camera started for a session that is already running.
pub enum LateCamera {
    Real(Camera),
    Test(TestCamera),
}

/// How often the disk watch looks.
const DISK_EVERY: Duration = Duration::from_secs(1);

/// How long a freshly started camera needs before its exposure is close to
/// settled (measured on a MacBook Pro camera: about 94% of the final
/// brightness after 1.5 s, 98% after 2 s).
const CAMERA_SETTLE_SECS: f64 = 2.0;

/// How long after its first frame a camera's black-bar crop has settled
/// (`bars` crops once 4 measurements 0.5 s apart agree). The camera's own
/// file takes its size from that crop.
const CROP_SETTLE_SECS: f64 = 2.0;

/// Size ScreenCaptureKit delivers: the native size when it is larger than
/// the output (scaled down here with a high-quality filter), else the output
/// size. `REC_SCALER=sck` keeps ScreenCaptureKit's own scaling.
fn capture_size(o: &Options) -> (usize, usize) {
    let (w, h) = o.size;
    let (nw, nh) = o.native;
    let sck = std::env::var("REC_SCALER").as_deref() == Ok("sck");
    if o.test_pattern.is_none() && !sck && nw * nh > w * h { (nw, nh) } else { (w, h) }
}

impl Session {
    /// Start capturing. `write` false = preview-only (nothing written).
    pub fn start(o: &Options, target: Option<screen::Target>, write: bool, preview: Option<PreviewFn>) -> Result<Session> {
        Self::start_with_camera(o, target, write, preview, None)
    }

    /// `start`, taking over a running camera (from `take_camera`) when it is
    /// the one this session wants: it keeps its settled exposure instead of
    /// restarting dark. Otherwise it is stopped.
    pub fn start_with_camera(
        o: &Options,
        target: Option<screen::Target>,
        write: bool,
        preview: Option<PreviewFn>,
        cam: Option<Camera>,
    ) -> Result<Session> {
        let (w, h) = o.size;
        // BGRA for the compositor, and for a window, whose transparent
        // rounded corners are filled before encoding (420v has no alpha).
        let window = matches!(target, Some(screen::Target::Window(_)));
        let pixel_format = if o.webcam.is_some() || window { PIX_BGRA } else { PIX_420V };
        let spec = VideoSpec { width: w, height: h, fps: o.fps, codec: o.codec, bitrate: o.bitrate, pixel_format };
        let compositor = o.webcam.as_ref().map(|_| {
            let mut c = Compositor::new(w, h, o.pip.clone());
            c.set_adjust(&o.cam_adjust);
            c
        });
        let path = write.then_some(o.output.as_path());
        if let Some(p) = path
            && let Some(e) = crate::disk::too_full(p, o.bytes_per_sec())
        {
            bail!(e);
        }
        // The composed video, unless only the separate files are wanted.
        let file = path.filter(|_| o.files.composed());
        let mut sink = Sink::new(file, &spec, o.system_audio, o.mic.is_some(), o.audio_layout, o.volumes, compositor, o.scene, preview)?;
        if capture_size(o) != (w, h)
            && let Some(sc) = crate::scale::FrameScaler::new(w, h)
        {
            sink.set_scaler(sc);
        }
        if window && o.test_pattern.is_none() {
            sink.fill_window_corners();
        }
        sink.limit_secs(o.duration);
        sink.set_card(o.card.clone());
        let outputs = if write { crate::separate::outputs(&o.output, o.files) } else { vec![] };
        if let Some(secs) = o.split.filter(|_| write) {
            sink.split_every(secs, &o.output, &spec, o.audio_layout);
        }
        if write && o.files.separate() {
            let [screen, cam] = crate::separate::paths(&o.output);
            sink.write_separate(&screen, &cam, &spec, o.audio_layout, o.pip.mirror)?;
            sink.set_cam_adjust(&o.cam_adjust);
        }
        // System audio from ScreenCaptureKit is captured when mixed and heard
        // one output latency later; the synthetic source needs no shift.
        let sys_ms = match (o.system_offset_ms, o.test_pattern) {
            (Some(ms), _) => ms,
            (None, Some(_)) => 0.0,
            (None, None) => crate::outlatency::output_latency().unwrap_or(0.0) * 1000.0,
        };
        if std::env::var_os("REC_DEBUG").is_some() {
            eprintln!("rec: debug: audio offsets: system {sys_ms:+.1} ms, mic {:+.1} ms", o.mic_offset_ms);
        }
        sink.set_audio_offsets([sys_ms / 1000.0, o.mic_offset_ms / 1000.0]);
        if let Some(l) = &o.live {
            l.begin_session(o.system_audio, o.mic.is_some());
            sink.set_live(l.clone());
        }
        let shared = Arc::new(Shared::new(Some(sink)));
        let stop = shared.stop.clone();
        let mut sess = Session {
            shared: shared.clone(),
            stop: stop.clone(),
            pacer: None,
            screen: None,
            test_cam: None,
            cam: None,
            av_mic: None,
            activity: None,
            disk: None,
            room: Arc::default(),
            output: outputs.first().cloned(),
            outputs: outputs.clone(),
            started: Instant::now(),
            description: String::new(),
        };
        // On any start failure, tear down what was started and remove the file.
        match sess.start_sources(o, target, pixel_format, cam) {
            Ok(()) => {}
            Err(e) => {
                sess.stop_sources();
                if let Some(s) = shared.sink.lock().unwrap().take() {
                    let _ = s.finish(0.0);
                }
                for f in &outputs {
                    let _ = std::fs::remove_file(f);
                }
                return Err(e);
            }
        }
        // Pacer: emit constant-frame-rate video a little behind real time.
        let pacer_shared = shared.clone();
        let pacer_stop = stop.clone();
        let fps = o.fps;
        sess.pacer = Some(std::thread::spawn(move || {
            let period = Duration::from_secs_f64(1.0 / fps as f64 / 2.0);
            while !pacer_stop.load(Ordering::SeqCst) {
                let now = secs(host_now());
                // Plain threads have no autorelease pool; without one every
                // autoreleased CoreImage/AVFoundation object would leak.
                objc2::rc::autoreleasepool(|_| {
                    let mut failure = None;
                    pacer_shared.with(|s| {
                        let t = Instant::now();
                        s.emit_until(now - s.lag());
                        s.stats.pacer_max = s.stats.pacer_max.max(t.elapsed().as_secs_f64());
                        failure = s.failure().map(str::to_string);
                    });
                    if let Some(f) = failure {
                        pacer_shared.fail(format!("writer failed: {f}"));
                    }
                });
                std::thread::sleep(period);
            }
        }));
        // Stop while the file can still be saved, not when the disk is full.
        if write {
            let (shared, stop, room, dir) = (shared.clone(), stop.clone(), sess.room.clone(), o.output.clone());
            let rate = o.bytes_per_sec();
            sess.disk = Some(std::thread::spawn(move || {
                let mut watch = crate::disk::Watch::new(rate);
                while !stop.load(Ordering::SeqCst) {
                    if let Some(free) = crate::disk::free(&dir) {
                        let state = watch.check(free);
                        let mut r = room.lock().unwrap();
                        r.left = Some(crate::disk::secs_left(free, rate));
                        match state {
                            crate::disk::Room::Fine => {}
                            crate::disk::Room::Low(left) => {
                                eprintln!("rec: warning: the disk has room for about {} more", crate::disk::duration(left));
                                r.low = Some(left);
                            }
                            crate::disk::Room::Full => shared.fail(format!("the disk is almost full ({} free), so Rec saved the file", crate::disk::size(free))),
                        }
                    }
                    crate::util::sleep_unless_stopped(&stop, DISK_EVERY);
                }
            }));
        }
        use objc2_foundation::{NSActivityOptions, NSProcessInfo};
        let token = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
            NSActivityOptions::UserInitiated | NSActivityOptions::LatencyCritical,
            &ns("screen recording"),
        );
        sess.activity = Some(SendBox(token));
        sess.started = Instant::now();
        Ok(sess)
    }

    fn start_sources(&mut self, o: &Options, target: Option<screen::Target>, pixel_format: u32, cam: Option<Camera>) -> Result<()> {
        // --test-camera: a generated camera stands in for the webcam. Its
        // picture needs no time to settle, only a letterbox crop does.
        if let Some(letterbox) = o.test_camera {
            if let Some(c) = cam {
                c.stop();
            }
            if self.output.is_some() {
                let settle = if letterbox { CROP_SETTLE_SECS } else { 0.0 };
                self.shared.with(|s| s.wait_for_camera(settle));
            }
            self.test_cam = Some(TestCamera::start(letterbox, o.cam_resolution, self.shared.clone()));
            return self.start_screen(o, target, pixel_format);
        }
        let mut cam = cam;
        if let Some(sel) = &o.webcam {
            // The same camera at the same size keeps running; anything else
            // is stopped first, so the camera can switch formats.
            let reuse = cam.take_if(|c| c.connected() && c.resolution == o.cam_resolution && Camera::resolve(sel.as_deref()).is_ok_and(|id| id == c.id));
            if reuse.is_none()
                && let Some(c) = cam.take()
            {
                c.stop();
            }
            let c = match reuse {
                Some(c) => {
                    c.retarget(self.shared.clone());
                    c
                }
                None => Camera::start(sel.as_deref(), o.cam_resolution, self.shared.clone())?,
            };
            // Start the file once the camera shows a picture and has had
            // time to settle its exposure, so it doesn't open on black or
            // dark frames (a preview just shows them).
            if self.output.is_some() && (o.scene.uses_cam() || o.files.separate()) {
                let settle = (CAMERA_SETTLE_SECS - c.started.elapsed().as_secs_f64()).max(0.0);
                let fresh = c.started.elapsed().as_secs_f64() < CROP_SETTLE_SECS;
                let settle = if o.files.separate() && fresh { settle.max(CROP_SETTLE_SECS) } else { settle };
                self.shared.with(|s| s.wait_for_camera(settle));
            }
            self.cam = Some(c);
        }
        if let Some(c) = cam {
            c.stop();
        }
        self.start_screen(o, target, pixel_format)
    }

    /// Start the screen (or the test pattern) and the microphone.
    fn start_screen(&mut self, o: &Options, target: Option<screen::Target>, pixel_format: u32) -> Result<()> {
        let (w, h) = o.size;
        let sck_mic = if o.mic_backend == MicBackend::Sck { o.mic.clone() } else { None };
        if o.mic_backend == MicBackend::Avcapture
            && !o.test_mic
            && let Some(sel) = &o.mic
        {
            self.av_mic = Some(Mic::start(sel.as_deref(), self.shared.clone())?);
        }
        match (o.test_pattern, target) {
            (Some(noise), _) => {
                let mic = o.test_mic && o.mic.is_some();
                let spec = Spec::Pattern { width: w, height: h, fps: o.fps, pixel_format, noise, audio: o.system_audio, mic };
                self.screen = Some(Capture::start(spec, self.shared.clone())?);
                self.description = format!("test pattern{}", if noise { " (noise)" } else { "" });
            }
            (None, Some(target)) => {
                self.description = target.describe();
                let (cw, ch) = capture_size(o);
                let cfg = ScreenConfig {
                    target,
                    hide: o.hide.clone(),
                    width: cw,
                    height: ch,
                    fps: o.fps,
                    pixel_format,
                    cursor: o.cursor,
                    clicks: o.clicks,
                    system_audio: o.system_audio,
                    mic: sck_mic,
                };
                self.screen = Some(Capture::start(Spec::Screen(cfg), self.shared.clone())?);
            }
            (None, None) => bail!("internal: no capture target"),
        }
        Ok(())
    }

    fn stop_sources(&mut self) -> Option<anyhow::Error> {
        let err = self.screen.take().and_then(|mut s| s.stop().err());
        if let Some(mut c) = self.test_cam.take() {
            c.stop();
        }
        if let Some(c) = self.cam.take() {
            c.stop();
        }
        if let Some(m) = self.av_mic.take() {
            m.stop();
        }
        err
    }

    /// Take the camera out of this session, still running, for the next
    /// one (`start_with_camera`).
    pub fn take_camera(&mut self) -> Option<Camera> {
        self.cam.take()
    }

    /// Open the camera again after it was unplugged and came back.
    pub fn reopen_camera(&mut self) -> Result<()> {
        let Some(c) = self.cam.take() else { return Ok(()) };
        c.stop();
        let new = Camera::start(Some(&c.id), c.resolution, self.shared.clone());
        // Kept on failure, to try again when it next appears.
        self.cam = Some(match new {
            Ok(n) => n,
            Err(e) => {
                self.cam = Some(c);
                return Err(e);
            }
        });
        Ok(())
    }

    pub fn camera_name(&self) -> Option<&str> {
        self.cam.as_ref().map(|c| c.name.as_str())
    }

    /// The running camera's (unique ID, name).
    pub fn camera(&self) -> Option<(&str, &str)> {
        self.cam.as_ref().map(|c| (c.id.as_str(), c.name.as_str()))
    }

    /// True once a source or the writer failed (see `error`).
    pub fn failed(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().unwrap().clone()
    }

    pub fn has_frames(&self) -> bool {
        let mut ok = false;
        self.shared.with(|s| ok = s.started());
        ok
    }

    pub fn pause(&self) -> bool {
        let mut ok = false;
        self.shared.with(|s| ok = s.pause(secs(host_now())));
        ok
    }

    pub fn resume(&self) -> bool {
        let mut ok = false;
        self.shared.with(|s| ok = s.resume(secs(host_now())));
        ok
    }

    pub fn is_paused(&self) -> bool {
        let mut p = false;
        self.shared.with(|s| p = s.is_paused());
        p
    }

    /// Recorded (output) seconds so far, excluding pauses.
    pub fn recorded_secs(&self) -> f64 {
        let mut t = 0.0;
        self.shared.with(|s| t = s.output_secs());
        t
    }

    /// Cover the picture with a card, or uncover it, in the file, the
    /// preview and the streams. The mic is silent under a card.
    pub fn set_card(&self, card: Option<crate::card::Card>) {
        self.shared.with(|s| s.set_card(card));
    }

    /// Whether a camera scene needs `start_camera` first.
    pub fn has_camera(&self) -> bool {
        self.cam.is_some() || self.test_cam.is_some()
    }

    /// Start a camera for this session, which began without one. It takes a
    /// second, so call it off the main thread, then `attach_camera`.
    pub fn camera_starter(&self, sel: Option<String>, res: camera::CamResolution, test: bool) -> impl FnOnce() -> Result<LateCamera> + Send + use<> {
        let shared = self.shared.clone();
        move || {
            Ok(if test {
                LateCamera::Test(TestCamera::start(false, res, shared))
            } else {
                LateCamera::Real(Camera::start(sel.as_deref(), res, shared)?)
            })
        }
    }

    /// Show the started camera: `scene` can switch live from now on.
    pub fn attach_camera(&mut self, cam: LateCamera, scene: Scene, pip: PipSpec, adjust: &crate::look::Adjust) {
        match cam {
            LateCamera::Real(c) => self.cam = Some(c),
            LateCamera::Test(c) => self.test_cam = Some(c),
        }
        self.shared.with(|s| {
            s.add_compositor(pip, adjust);
            s.set_scene(scene);
        });
    }

    /// Move or restyle the camera overlay live; also applies to the file.
    pub fn set_pip(&self, pip: PipSpec) {
        self.shared.with(|s| s.set_pip(pip));
    }

    /// Change the camera's software adjustments live; also applies to the
    /// file and the live encode.
    pub fn set_cam_adjust(&self, adjust: &crate::look::Adjust) {
        self.shared.with(|s| s.set_cam_adjust(adjust));
    }

    /// Move the audio faders [system, mic] live: every track of the file
    /// and the live encode follow.
    pub fn set_volumes(&self, volumes: [crate::mixer::Volume; 2]) {
        self.shared.with(|s| s.set_volumes(volumes));
    }

    /// Change the apps and windows left out of a display capture live; the
    /// preview, the file and the live encode all follow.
    pub fn set_hide(&self, hide: &crate::screen::Hide) {
        if let Some(s) = &self.screen {
            s.set_hide(hide);
        }
    }

    /// Record another microphone from now on (None = the system default).
    pub fn set_mic(&mut self, id: Option<&str>) -> Result<()> {
        if let Some(m) = self.av_mic.take() {
            m.stop();
            self.av_mic = Some(Mic::start(id, self.shared.clone())?);
        }
        self.screen.as_ref().map_or(Ok(()), |s| s.set_mic(id))
    }

    /// Why the screen source is down and for how long, while it is. The
    /// file and the streams hold the last frame until it is back.
    pub fn interruption(&self) -> Option<(String, Duration)> {
        self.screen.as_ref().and_then(|s| s.interruption())
    }

    /// The person ended the capture from macOS's screen sharing menu.
    pub fn stopped_by_user(&self) -> bool {
        self.shared.stopped_by_user.load(Ordering::SeqCst)
    }

    /// Self-test hook: end the session as a failed writer would.
    pub fn fail(&self, why: &str) {
        self.shared.fail(why.into());
    }

    /// Recording time left on the disk, in seconds.
    pub fn disk_left(&self) -> Option<f64> {
        self.room.lock().unwrap().left
    }

    /// The time left, once each time it passes a warning mark.
    pub fn take_low_disk(&self) -> Option<f64> {
        self.room.lock().unwrap().low.take()
    }

    /// Every file written so far (more than `outputs` when it splits).
    pub fn files(&self) -> Vec<PathBuf> {
        let mut f = vec![];
        self.shared.with(|s| f = s.files().to_vec());
        f
    }

    pub fn cam_aspect(&self) -> Option<f64> {
        let mut a = None;
        self.shared.with(|s| a = s.cam_aspect());
        a
    }

    pub fn set_scene(&self, scene: Scene) -> bool {
        let mut ok = false;
        self.shared.with(|s| ok = s.set_scene(scene));
        ok
    }

    /// (stats, peak levels [system, mic] since last call).
    pub fn poll(&self) -> (Stats, [f32; 2]) {
        let mut st = Stats::default();
        let mut lv = [0f32; 2];
        self.shared.with(|s| {
            st = s.stats.clone();
            lv = s.take_levels();
        });
        (st, lv)
    }

    /// Stop capture and finalize the file (if any). Blocks until written.
    pub fn finish(self) -> Result<Stats> {
        self.finish_with(|| {})
    }

    /// `finish`, calling `released` once the capture has stopped and
    /// another session may start. A long recording takes a while to save,
    /// and a stream can't wait for that.
    pub fn finish_with(mut self, released: impl FnOnce()) -> Result<Stats> {
        let end = secs(host_now());
        self.stop.store(true, Ordering::SeqCst);
        if let Some(p) = self.pacer.take() {
            let _ = p.join();
        }
        let stop_err = self.stop_sources();
        if let Some(d) = self.disk.take() {
            let _ = d.join();
        }
        released();
        if let Some(t) = self.activity.take() {
            unsafe { objc2_foundation::NSProcessInfo::processInfo().endActivity(&t.0) };
        }
        let sink = self.shared.sink.lock().unwrap().take();
        let result = match sink {
            Some(s) => objc2::rc::autoreleasepool(|_| s.finish(end)),
            None => bail!("internal: sink missing"),
        };
        if let Some(e) = self.shared.error.lock().unwrap().take() {
            eprintln!("rec: error during recording: {e}");
        }
        if let Some(e) = stop_err {
            eprintln!("rec: warning: stopping screen capture: {e}");
        }
        result
    }
}

/// CLI recording: run until Ctrl-C/SIGTERM, `rec stop`, duration, or error.
pub fn run(o: Options, target: Option<screen::Target>) -> Result<Stats> {
    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as usize);
        libc::signal(libc::SIGTERM, on_signal as *const () as usize);
        libc::signal(libc::SIGHUP, on_signal as *const () as usize);
    }
    let mic_desc = match &o.mic {
        None => "off".to_string(),
        Some(None) => "default".to_string(),
        Some(Some(id)) => camera::microphones().into_iter().find(|m| &m.id == id).map(|m| m.name).unwrap_or(id.clone()),
    };
    // Before starting: a pause requested during camera startup still applies.
    install_pause_signals();
    let pidfile = pidfile_path();
    let _ = std::fs::write(&pidfile, pidfile_text(&crate::separate::outputs(&o.output, o.files)));
    let mut stream_ids = vec![];
    if let Some(l) = &o.live {
        for (url, key, cfg) in &o.streams {
            match crate::live::start_output(url, key) {
                Ok(out) => stream_ids.push(l.add_output(out, cfg.clone())),
                Err(e) => {
                    let _ = std::fs::remove_file(&pidfile);
                    return Err(e);
                }
            }
        }
    }
    let sess = match Session::start(&o, target, o.write, None) {
        Ok(s) => s,
        Err(e) => {
            let _ = std::fs::remove_file(&pidfile);
            return Err(e);
        }
    };
    let (w, h) = o.size;
    if !o.quiet {
        eprintln!(
            "rec: {} {} -> {} ({}x{} @ {}fps {:?}{}, system audio {}, mic {}, webcam {})",
            if o.write { "recording" } else { "capturing" },
            sess.description,
            if o.write { sess.outputs.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(", ") } else { "no file".into() },
            w,
            h,
            o.fps,
            o.codec,
            if o.codec == Codec::Prores { String::new() } else { format!(" {} Mb/s", o.bitrate / 1_000_000) },
            if o.system_audio { "on" } else { "off" },
            mic_desc,
            sess.camera_name().unwrap_or(if o.test_camera.is_some() { "test camera" } else { "off" }),
        );
        eprintln!("rec: press Ctrl-C to stop");
    }


    let _awake = crate::awake::DisplayAwake::new("recording the screen");
    let mut files = sess.outputs.clone();
    let mut last_status = Instant::now();
    let mut warned_no_frames = false;
    let mut saves: Vec<std::thread::JoinHandle<Result<PathBuf>>> = vec![];
    while !STOP.load(Ordering::SeqCst) && !sess.failed() {
        std::thread::sleep(Duration::from_millis(20));
        // Requests wait for the first frame (the timeline starts there).
        if sess.has_frames() && PAUSE_REQ.swap(false, Ordering::SeqCst) && sess.pause() && !o.quiet {
            eprint!("\r\x1b[2Krec: paused (`rec-rs resume` to continue)\n");
        }
        if sess.has_frames() && RESUME_REQ.swap(false, Ordering::SeqCst) && sess.resume() && !o.quiet {
            eprint!("\r\x1b[2Krec: resumed\n");
        }
        if REPLAY_REQ.swap(false, Ordering::SeqCst)
            && let Some(l) = &o.live
        {
            let dir = o.output.parent().map(PathBuf::from).unwrap_or_default();
            match l.save_replay(dir.join(crate::settings::timestamped("replay", "mp4"))) {
                Ok(h) => saves.push(h),
                Err(e) => eprint!("\r\x1b[2Krec: replay: {e:#}\n"),
            }
        }
        for h in std::mem::take(&mut saves) {
            if h.is_finished() {
                match h.join() {
                    Ok(Ok(p)) => eprint!("\r\x1b[2Krec: replay saved {}\n", p.display()),
                    Ok(Err(e)) => eprint!("\r\x1b[2Krec: replay: {e:#}\n"),
                    Err(_) => eprint!("\r\x1b[2Krec: replay: writer panicked\n"),
                }
            } else {
                saves.push(h);
            }
        }
        let el = sess.started.elapsed().as_secs_f64();
        // --duration counts recorded time, so pauses extend the wall time
        // (and the wait for a camera to settle before the file starts).
        let rec_t = if sess.has_frames() { sess.recorded_secs() } else { 0.0 };
        if let Some(d) = o.duration
            && (rec_t >= d || (!sess.has_frames() && el >= d + CAMERA_SETTLE_SECS + 3.0))
        {
            break;
        }
        if !warned_no_frames && el > 3.0 && !sess.has_frames() {
            warned_no_frames = true;
            eprintln!("rec: warning: no screen frames after 3s (is Screen Recording permission granted?)");
        }
        if o.split.is_some() && last_status.elapsed() >= Duration::from_secs(1) {
            // `rec-rs stop` prints the files it finds here.
            let now = sess.files();
            if now != files {
                files = now;
                let _ = std::fs::write(&pidfile, pidfile_text(&files));
            }
        }
        if last_status.elapsed() >= Duration::from_secs(1) && o.quiet {
            last_status = Instant::now();
        }
        if !o.quiet && last_status.elapsed() >= Duration::from_secs(1) {
            last_status = Instant::now();
            let (st, lv) = sess.poll();
            let mut live = String::new();
            if let Some(l) = &o.live {
                if let Some((secs, bytes)) = l.replay_stats() {
                    live += &format!("  replay {:.0}s {:.1} MB", secs, bytes as f64 / 1e6);
                }
                for (_, s) in l.statuses() {
                    live += &format!("  {} {} {:.1} Mb/s drop {}", s.name, s.state, s.bitrate / 1e6, s.dropped_frames);
                }
            }
            eprint!(
                "\r\x1b[2K  {}{}  video {} fr ({} dup, {} drop)  sys {} dB  mic {} dB{live}  ",
                clock(rec_t),
                if sess.is_paused() { " PAUSED" } else { "" },
                st.video_frames_out,
                st.video_dups,
                st.video_drops,
                if o.system_audio { db(lv[0]) } else { "   off".into() },
                if o.mic.is_some() { db(lv[1]) } else { "   off".into() },
            );
        }
    }
    if !o.quiet {
        eprintln!("\nrec: stopping...");
    }
    let result = sess.finish();
    if let Some(l) = &o.live {
        for id in stream_ids {
            l.remove_output(id);
        }
        l.stop_all();
    }
    for h in saves {
        match h.join() {
            Ok(Ok(p)) => eprintln!("rec: replay saved {}", p.display()),
            Ok(Err(e)) => eprintln!("rec: replay: {e:#}"),
            Err(_) => {}
        }
    }
    let _ = std::fs::remove_file(&pidfile);
    result
}

pub fn clock(secs: f64) -> String {
    let s = secs as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{:02}:{:02}", s / 60, s % 60) }
}

pub fn db(p: f32) -> String {
    if p <= 1e-5 { "  -inf".to_string() } else { format!("{:>6.1}", 20.0 * p.log10()) }
}

pub fn pidfile_path() -> PathBuf {
    std::env::temp_dir().join("rec.pid")
}

/// The pidfile: this process, then every file being written.
pub fn pidfile_text(files: &[PathBuf]) -> String {
    let mut t = format!("{}\n", std::process::id());
    for f in files {
        t += &format!("{}\n", f.display());
    }
    t
}

/// Send `sig` to the running recorder (SIGUSR1 pause, SIGUSR2 resume,
/// SIGINFO save replay).
pub fn signal_running(sig: libc::c_int) -> Result<()> {
    let text = std::fs::read_to_string(pidfile_path()).map_err(|_| anyhow::anyhow!("no recording in progress"))?;
    let pid: i32 = text.lines().next().unwrap_or("").trim().parse()?;
    if unsafe { libc::kill(pid, sig) } != 0 {
        bail!("no recording in progress (pid {pid} not running)");
    }
    Ok(())
}

/// Ask a running `rec record` to stop (like Ctrl-C) and wait for it to finish.
pub fn stop_running() -> Result<()> {
    let path = pidfile_path();
    let text = std::fs::read_to_string(&path).map_err(|_| anyhow::anyhow!("no recording in progress"))?;
    let mut lines = text.lines();
    let pid: i32 = lines.next().unwrap_or("").trim().parse()?;
    let files: Vec<&str> = lines.collect();
    if unsafe { libc::kill(pid, 0) } != 0 {
        let _ = std::fs::remove_file(&path);
        bail!("no recording in progress (stale pidfile removed)");
    }
    unsafe { libc::kill(pid, libc::SIGINT) };
    // Saving many hours of video can take minutes.
    let deadline = Instant::now() + Duration::from_secs(30 * 60);
    // Done when the recorder removes its pidfile (file finalized) or exits.
    while unsafe { libc::kill(pid, 0) } == 0 && path.exists() {
        if Instant::now() > deadline {
            bail!("recorder (pid {pid}) did not exit within 30 minutes");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    for f in files {
        println!("{f}");
    }
    Ok(())
}
