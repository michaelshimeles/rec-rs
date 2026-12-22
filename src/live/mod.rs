//! Live outputs: encodes of the composited output for the replay buffer and
//! the streams (RTMP, WHIP). Outputs that want the same encode share it, and
//! one that wants another size or bitrate gets its own, so a platform with
//! low limits doesn't hold the others back.
//!
//! The capture session feeds every output frame and every audio buffer in
//! (on the host clock, independent of recording pauses). Nothing is encoded
//! while no live output is active.

pub mod audio;
pub mod keychain;
pub mod replay;
pub mod rtmp;
pub mod video;
pub mod whip;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use anyhow::Result;
use objc2_core_video::{CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth};

use crate::mixer::Mixer;
use crate::writer::AudioKind;
use audio::{AudioCodec, AudioEncoder, AudioPacket};
use video::{VideoConfig, VideoEncoder, VideoPacket};

/// Settings of a live encode.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveConfig {
    /// Encode size (frames of another size are scaled by VideoToolbox).
    pub width: usize,
    pub height: usize,
    /// Video bits per second.
    pub bitrate: u64,
    pub keyframe_secs: f64,
    pub cbr: bool,
    /// AAC bits per second (Opus for WHIP uses the same).
    pub audio_bitrate: u32,
    /// Prefer HEVC (used when every stream accepts it, else H.264).
    pub hevc: bool,
}

impl Default for LiveConfig {
    fn default() -> Self {
        LiveConfig { width: 1920, height: 1080, bitrate: 6_000_000, keyframe_secs: 2.0, cbr: true, audio_bitrate: 160_000, hevc: false }
    }
}

#[derive(Clone)]
pub enum Packet {
    Video(VideoPacket),
    Audio(AudioPacket),
}

/// Codec configuration the outputs need (sequence headers).
#[derive(Clone, Default)]
pub struct Formats {
    /// The current video is HEVC (else H.264).
    pub hevc: bool,
    /// Parameter set NAL units (SPS/PPS, or VPS/SPS/PPS for HEVC).
    pub param_sets: Vec<Vec<u8>>,
    /// Decoder configuration record (`avcC` / `hvcC`).
    pub record: Vec<u8>,
    pub aac_cookie: Vec<u8>,
}

/// A stream destination fed with packets.
pub trait Output: Send {
    fn packet(&mut self, p: &Packet, f: &Formats);
    fn status(&self) -> OutputStatus;
    /// Wants Opus audio (WebRTC) instead of AAC.
    fn wants_opus(&self) -> bool {
        false
    }
    /// Can take HEVC (otherwise the shared encode uses H.264).
    fn accepts_hevc(&self) -> bool {
        false
    }
    /// Asked for a keyframe (just connected or reconnected).
    fn take_keyframe_request(&mut self) -> bool {
        false
    }
    fn stop(&mut self);
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutputStatus {
    pub name: String,
    pub state: String,
    pub live: bool,
    /// Measured send rate over the last seconds, bits per second.
    pub bitrate: f64,
    pub dropped_frames: u64,
    pub reconnects: u64,
    /// Seconds since the stream started.
    pub duration: f64,
    pub error: Option<String>,
}

#[derive(Default)]
struct Hub {
    formats: Formats,
    replay: Option<replay::Replay>,
    outputs: Vec<(u64, Box<dyn Output>)>,
}

impl Hub {
    fn dispatch(&mut self, p: Packet) {
        match &p {
            Packet::Video(v) => {
                if v.key
                    && (self.formats.param_sets.is_empty() || self.formats.hevc != v.hevc)
                    && let Some(sets) = video::parameter_sets(&v.format.0)
                {
                    self.formats.hevc = v.hevc;
                    self.formats.param_sets = sets;
                    self.formats.record = video::config_record(&v.format.0).unwrap_or_default();
                }
                if let Some(r) = &mut self.replay {
                    r.push_video(v.clone());
                }
            }
            Packet::Audio(a) => {
                if a.codec == AudioCodec::Aac
                    && let Some(r) = &mut self.replay
                {
                    r.push_audio(a.clone());
                }
            }
        }
        for (_, o) in &mut self.outputs {
            o.packet(&p, &self.formats);
        }
    }
}

struct Encoders {
    /// The settings the encoders were made for.
    cfg: LiveConfig,
    video: Option<VideoEncoder>,
    aac: Option<AudioEncoder>,
    opus: Option<AudioEncoder>,
    mixer: Option<Mixer>,
    /// [system, mic] captured by the current session.
    sources: [bool; 2],
    /// Without any audio source, silence is generated up to here.
    silence_t: Option<f64>,
    /// A video encoder is being created in the background.
    creating: bool,
    /// Last frame encoded and its time, repeated over short gaps (a
    /// capture session being swapped) so streams see no hole.
    last_frame: Option<(f64, crate::util::SendBox<objc2_core_foundation::CFRetained<CVPixelBuffer>>)>,
    /// End time of the audio encoded so far; short gaps get silence.
    audio_end: Option<f64>,
    /// Scaler to the encode size, its output pool and (width, height,
    /// pixel format).
    scaler: Option<(crate::scale::FrameScaler, crate::util::SendBox<objc2_core_foundation::CFRetained<objc2_core_video::CVPixelBufferPool>>, (usize, usize, u32))>,
}

/// Encode size: the frame fitted into the configured size, never larger
/// than the frame (no upscaling), even dimensions.
fn enc_size(cfg: &LiveConfig, frame: &CVPixelBuffer) -> (usize, usize) {
    let (fw, fh) = (CVPixelBufferGetWidth(frame) as f64, CVPixelBufferGetHeight(frame) as f64);
    let s = (cfg.width as f64 / fw).min(cfg.height as f64 / fh).min(1.0);
    (((fw * s).round() as usize).max(16) & !1, ((fh * s).round() as usize).max(16) & !1)
}

/// Gaps up to this long are filled (repeated frame, silence); longer ones
/// restart the timeline.
const MAX_FILL: f64 = 3.0;

type Made = Arc<Mutex<Option<Result<VideoEncoder>>>>;

/// One encode and the outputs it feeds.
///
/// VideoToolbox can make a caller wait, for seconds when the Mac is busy, to
/// encode a frame and also to end a session. So only the encode's own thread
/// (`Worker`) locks `enc`; other threads leave it a note.
struct Encode {
    hub: Arc<Mutex<Hub>>,
    /// A video encoder finished in the background.
    made: Made,
    enc: Mutex<Encoders>,
    cfg: Mutex<LiveConfig>,
    active: AtomicBool,
    /// An output was added: it needs a keyframe.
    want_key: AtomicBool,
}

impl Encoders {
    /// End the encoders; the next frame makes new ones.
    fn reset(&mut self) {
        self.video = None;
        self.aac = None;
        self.opus = None;
        self.last_frame = None;
        self.audio_end = None;
    }
}

impl Default for Encode {
    fn default() -> Self {
        Encode {
            hub: Arc::default(),
            enc: Mutex::new(Encoders {
                cfg: LiveConfig::default(),
                video: None,
                aac: None,
                opus: None,
                mixer: None,
                sources: [false; 2],
                silence_t: None,
                creating: false,
                last_frame: None,
                audio_end: None,
                scaler: None,
            }),
            made: Arc::default(),
            cfg: Mutex::new(LiveConfig::default()),
            active: AtomicBool::new(false),
            want_key: AtomicBool::new(false),
        }
    }
}

impl Encode {
    /// Something consumes the encode (replay buffer or a stream).
    fn active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    fn update_active(&self) {
        let hub = self.hub.lock().unwrap();
        self.active.store(hub.replay.is_some() || !hub.outputs.is_empty(), Ordering::Relaxed);
    }

    /// Free the hardware encoder when nothing needs it.
    fn rest(&self) {
        if !self.active() {
            let mut e = self.enc.lock().unwrap();
            e.reset();
            e.mixer = None;
        }
    }

    fn config(&self) -> LiveConfig {
        self.cfg.lock().unwrap().clone()
    }

    /// Change the encode: it restarts with a keyframe at the next frame.
    fn set_config(&self, c: LiveConfig) {
        *self.cfg.lock().unwrap() = c;
    }

    /// Restart the encoders if the settings changed. The replay buffer starts
    /// over (a clip holds one set of parameter sets).
    fn apply_config(&self) -> LiveConfig {
        let cfg = self.config();
        let mut e = self.enc.lock().unwrap();
        if e.cfg != cfg {
            e.cfg = cfg.clone();
            e.reset();
            self.made.lock().unwrap().take();
            e.creating = false;
            let mut hub = self.hub.lock().unwrap();
            hub.formats = Formats::default();
            if let Some(r) = &mut hub.replay {
                r.clear();
            }
        }
        cfg
    }

    /// A capture session starts: which audio sources it delivers (already
    /// through their faders).
    fn begin_session(&self, system: bool, mic: bool) {
        let mut e = self.enc.lock().unwrap();
        e.sources = [system, mic];
        e.mixer = None;
        e.silence_t = None;
    }

    /// One composited output frame at host time `t` (seconds).
    fn video(&self, frame: &CVPixelBuffer, t: f64, fps: u32) {
        if !self.active() {
            return;
        }
        let cfg = self.apply_config();
        let (want_key, hevc) = {
            let mut hub = self.hub.lock().unwrap();
            let key = hub.outputs.iter_mut().fold(false, |k, (_, o)| o.take_keyframe_request() | k);
            (key | self.want_key.swap(false, Ordering::SeqCst), cfg.hevc && hub.outputs.iter().all(|(_, o)| o.accepts_hevc()))
        };
        let mut e = self.enc.lock().unwrap();
        if e.video.as_ref().is_some_and(|v| v.cfg.hevc != hevc) {
            // An output can't take HEVC (or can again): switch codec.
            e.video = None;
            self.made.lock().unwrap().take();
            e.creating = false;
        }
        if e.video.as_ref().is_some_and(|v| v.broken()) {
            eprintln!("rec: the live video encoder stopped working; starting another");
            e.video = None;
        }
        let vc = VideoConfig {
            width: enc_size(&cfg, frame).0,
            height: enc_size(&cfg, frame).1,
            fps,
            bitrate: cfg.bitrate,
            keyframe_secs: cfg.keyframe_secs,
            cbr: cfg.cbr,
            hevc,
        };
        if e.video.as_ref().is_some_and(|v| v.cfg.fps == fps) {
            // One that was started for settings from before came too late.
            self.made.lock().unwrap().take();
        } else {
            // Creating a hardware session takes ~100 ms: do it off the
            // capture path (frames until then are skipped).
            if !e.creating {
                e.creating = true;
                let vc = vc.clone();
                let hub = self.hub.clone();
                let made = self.made.clone();
                std::thread::spawn(move || {
                    let r = VideoEncoder::new(vc, Box::new(move |p| hub.lock().unwrap().dispatch(Packet::Video(p))));
                    *made.lock().unwrap() = Some(r);
                });
            }
            let ready = self.made.lock().unwrap().take();
            match ready {
                Some(Ok(v)) if v.cfg == vc => {
                    e.video = Some(v);
                    e.creating = false;
                }
                Some(Ok(_)) => e.creating = false, // settings changed meanwhile
                Some(Err(err)) => {
                    eprintln!("rec: live video encoder: {err:#}");
                    e.creating = false;
                    return;
                }
                None => return,
            }
        }
        let last = e.last_frame.take();
        // A smaller live encode than the capture: scale with the same
        // Lanczos scaler as the recording, not inside the encoder.
        let size = e.video.as_ref().map(|v| (v.cfg.width, v.cfg.height));
        let scaled = size.and_then(|sz| {
            if (CVPixelBufferGetWidth(frame), CVPixelBufferGetHeight(frame)) == sz {
                return None;
            }
            let fmt = objc2_core_video::CVPixelBufferGetPixelFormatType(frame);
            if e.scaler.as_ref().is_none_or(|s| s.2 != (sz.0, sz.1, fmt)) {
                let sc = crate::scale::FrameScaler::new(sz.0, sz.1)?;
                e.scaler = Some((sc, crate::util::SendBox(crate::util::make_pool(sz.0, sz.1, fmt)), (sz.0, sz.1, fmt)));
            }
            let (sc, pool, _) = e.scaler.as_mut()?;
            let mut buf = std::ptr::null_mut();
            unsafe { objc2_core_video::CVPixelBufferPool::create_pixel_buffer(None, &pool.0, std::ptr::NonNull::from(&mut buf)) };
            let out: objc2_core_foundation::CFRetained<CVPixelBuffer> = unsafe { objc2_core_foundation::CFRetained::from_raw(std::ptr::NonNull::new(buf)?) };
            sc.scale(frame, &out).then_some(out)
        });
        let frame: &CVPixelBuffer = scaled.as_deref().unwrap_or(frame);
        if let Some(v) = e.video.as_mut() {
            if want_key {
                v.force_keyframe();
            }
            // A short hole (sessions swapped): repeat the last frame on the
            // frame grid up to this one.
            let step = 1.0 / fps.max(1) as f64;
            if let Some((lt, lf)) = &last
                && t - lt > 1.5 * step
                && t - lt < MAX_FILL
            {
                let mut ft = lt + step;
                while ft < t - 0.5 * step {
                    v.encode(&lf.0, ft);
                    ft += step;
                }
            }
            v.encode(frame, t);
            e.last_frame = Some((t, crate::util::SendBox(objc2_core_foundation::Type::retain(frame))));
        }
        // No audio source: keep a silent track so players and services
        // that require audio accept the stream.
        if e.sources == [false, false] {
            let from = e.silence_t.unwrap_or(t);
            let n = ((t - from) * audio::RATE).round() as usize;
            if n > 0 || e.silence_t.is_none() {
                e.silence_t = Some(from + n as f64 / audio::RATE);
                drop(e);
                self.encode_audio(from, &vec![[0.0f32; 2]; n]);
            }
        }
    }

    /// Captured audio (decoded to stereo f32) of `kind` at host time `pts`.
    fn audio(&self, kind: AudioKind, pts: f64, rate: f64, frames: Vec<[f32; 2]>) {
        if !self.active() {
            return;
        }
        let mixed = {
            let mut e = self.enc.lock().unwrap();
            let sources = e.sources;
            let m = e.mixer.get_or_insert_with(|| Mixer::new(pts, sources[0], sources[1]));
            m.push(kind, pts, rate, frames);
            let mut out = vec![];
            while let Some(x) = m.pull_frames(false) {
                out.push(x);
            }
            out
        };
        for (t, frames) in mixed {
            self.encode_audio(t, &frames);
        }
    }

    fn encode_audio(&self, t: f64, frames: &[[f32; 2]]) {
        let cfg = self.apply_config();
        let wants_opus = self.hub.lock().unwrap().outputs.iter().any(|(_, o)| o.wants_opus());
        let mut packets = vec![];
        {
            let mut e = self.enc.lock().unwrap();
            // A short hole (sessions swapped): fill it with silence so the
            // audio timeline stays continuous.
            let mut t = t;
            let mut filled;
            let mut frames = frames;
            if let Some(end) = e.audio_end
                && t - end > 0.005
                && t - end < MAX_FILL
            {
                let n = ((t - end) * audio::RATE).round() as usize;
                filled = vec![[0.0f32; 2]; n];
                filled.extend_from_slice(frames);
                frames = &filled;
                t = end;
            }
            e.audio_end = Some(t + frames.len() as f64 / audio::RATE);
            if e.aac.is_none() {
                match AudioEncoder::new(AudioCodec::Aac, cfg.audio_bitrate) {
                    Ok(a) => e.aac = Some(a),
                    Err(err) => eprintln!("rec: live audio encoder: {err:#}"),
                }
            }
            if let Some(a) = e.aac.as_mut() {
                packets.extend(a.push(t, frames));
                if !a.cookie.is_empty() {
                    let mut hub = self.hub.lock().unwrap();
                    if hub.formats.aac_cookie.is_empty() {
                        hub.formats.aac_cookie = a.cookie.clone();
                    }
                }
            }
            if wants_opus {
                if e.opus.is_none() {
                    e.opus = AudioEncoder::new(AudioCodec::Opus, cfg.audio_bitrate.min(256_000)).ok();
                }
                if let Some(o) = e.opus.as_mut() {
                    packets.extend(o.push(t, frames));
                }
            } else {
                e.opus = None;
            }
        }
        let mut hub = self.hub.lock().unwrap();
        for p in packets {
            hub.dispatch(Packet::Audio(p));
        }
    }

    // --- Replay buffer -------------------------------------------------

    /// Keep the last `secs` seconds (None turns the buffer off).
    fn set_replay(&self, secs: Option<f64>) {
        {
            let mut hub = self.hub.lock().unwrap();
            match (secs, hub.replay.as_mut()) {
                (Some(s), Some(r)) => r.secs = s,
                (Some(s), None) => hub.replay = Some(replay::Replay::new(s)),
                (None, _) => hub.replay = None,
            }
        }
        self.update_active();
    }

    /// (seconds held, bytes held), if the replay buffer is on.
    fn replay_stats(&self) -> Option<(f64, usize)> {
        self.hub.lock().unwrap().replay.as_ref().map(|r| (r.held(), r.bytes()))
    }

    /// Save the buffer to `path` (an .mp4). It keeps running. Blocks: the
    /// frames still in the encoder belong in the clip.
    fn save_replay(&self, path: PathBuf) -> Result<PathBuf> {
        if let Some(v) = self.enc.lock().unwrap().video.as_ref() {
            v.flush();
        }
        let (v, a, cookie) = {
            let hub = self.hub.lock().unwrap();
            let r = hub.replay.as_ref().ok_or_else(|| anyhow::anyhow!("the replay buffer is off"))?;
            let (v, a) = r.snapshot();
            (v, a, hub.formats.aac_cookie.clone())
        };
        if v.is_empty() {
            anyhow::bail!("the replay buffer is still empty");
        }
        replay::write_mp4(&path, &v, &a, &cookie)
    }

    // --- Streams -------------------------------------------------------

    fn add_output(&self, id: u64, o: Box<dyn Output>) {
        self.hub.lock().unwrap().outputs.push((id, o));
        self.update_active();
        // A new viewer needs a keyframe and the codec headers.
        self.want_key.store(true, Ordering::SeqCst);
    }

    /// Take an output out.
    fn take_output(&self, id: u64) -> Option<Box<dyn Output>> {
        let removed = {
            let mut hub = self.hub.lock().unwrap();
            let i = hub.outputs.iter().position(|(i, _)| *i == id);
            i.map(|i| hub.outputs.remove(i).1)
        };
        self.update_active();
        removed
    }

    fn statuses(&self) -> Vec<(u64, OutputStatus)> {
        self.hub.lock().unwrap().outputs.iter().map(|(i, o)| (*i, o.status())).collect()
    }

    fn take_all(&self) -> Vec<Box<dyn Output>> {
        let outs = std::mem::take(&mut self.hub.lock().unwrap().outputs);
        self.update_active();
        outs.into_iter().map(|(_, o)| o).collect()
    }
}

type Frame = crate::util::SendBox<objc2_core_foundation::CFRetained<CVPixelBuffer>>;

enum Job {
    /// Nothing may need the encode any more.
    Rest,
    Begin(bool, bool),
    Video(Frame, f64, u32),
    Audio(AudioKind, f64, f64, Vec<[f32; 2]>),
}

/// Frames that may wait for an encode. ScreenCaptureKit has only a few
/// buffers to fill, so it can't be many.
const WAITING_MAX: usize = 4;

/// An encode on a thread of its own. VideoToolbox makes the caller wait when
/// the hardware falls behind, and the capture must never wait: it holds the
/// lock that the recording and the UI need too. A frame that comes while
/// `WAITING_MAX` are waiting is skipped, in the streams only.
struct Worker {
    encode: Arc<Encode>,
    jobs: mpsc::Sender<Job>,
    waiting: Arc<AtomicUsize>,
    skipped: AtomicU64,
}

impl Worker {
    fn new() -> Worker {
        let (jobs, rx) = mpsc::channel();
        let (encode, waiting) = (Arc::new(Encode::default()), Arc::new(AtomicUsize::new(0)));
        let (e, w) = (encode.clone(), waiting.clone());
        // It ends when the sender goes with the worker.
        let run = move || {
            for job in rx {
                objc2::rc::autoreleasepool(|_| match job {
                    Job::Rest => e.rest(),
                    Job::Begin(system, mic) => e.begin_session(system, mic),
                    Job::Video(f, t, fps) => {
                        e.video(&f.0, t, fps);
                        w.fetch_sub(1, Ordering::SeqCst);
                    }
                    Job::Audio(kind, pts, rate, frames) => e.audio(kind, pts, rate, frames),
                });
            }
        };
        std::thread::Builder::new().name("rec.live".into()).spawn(run).expect("spawn a live encode");
        Worker { encode, jobs, waiting, skipped: AtomicU64::new(0) }
    }

    fn send(&self, j: Job) {
        let _ = self.jobs.send(j);
    }

    fn video(&self, frame: &CVPixelBuffer, t: f64, fps: u32) {
        if !self.encode.active() {
            return;
        }
        if self.waiting.load(Ordering::SeqCst) >= WAITING_MAX {
            self.skipped.fetch_add(1, Ordering::SeqCst);
            return;
        }
        self.waiting.fetch_add(1, Ordering::SeqCst);
        self.send(Job::Video(crate::util::SendBox(objc2_core_foundation::Type::retain(frame)), t, fps));
    }

    fn audio(&self, kind: AudioKind, pts: f64, rate: f64, frames: Vec<[f32; 2]>) {
        if self.encode.active() {
            self.send(Job::Audio(kind, pts, rate, frames));
        }
    }

    /// Its outputs, with the frames skipped here among the dropped ones.
    fn statuses(&self) -> Vec<(u64, OutputStatus)> {
        let skipped = self.skipped.load(Ordering::SeqCst);
        let mut all = self.encode.statuses();
        all.iter_mut().for_each(|(_, s)| s.dropped_frames += skipped);
        all
    }
}

/// Every live encode. The replay buffer's is always there (and idle while
/// the buffer is off and nothing shares it); streams with other settings add
/// theirs while they run.
pub struct Live {
    /// The replay buffer's encode.
    main: Arc<Worker>,
    extra: Mutex<Vec<Arc<Worker>>>,
    next_id: Mutex<u64>,
    /// Audio sources of the running capture session, for new encodes.
    sources: Mutex<[bool; 2]>,
    /// Outputs saying goodbye to their servers.
    stopping: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

/// Streams get this long to end when Rec quits.
const GOODBYE: std::time::Duration = std::time::Duration::from_secs(3);

impl Live {
    pub fn new() -> Arc<Live> {
        Arc::new(Live { main: Arc::new(Worker::new()), extra: Mutex::default(), next_id: Mutex::new(1), sources: Mutex::default(), stopping: Mutex::default() })
    }

    fn extra(&self) -> Vec<Arc<Worker>> {
        self.extra.lock().unwrap().clone()
    }

    fn each(&self, mut f: impl FnMut(&Worker)) {
        f(&self.main);
        self.extra().iter().for_each(|e| f(e));
    }

    /// Something consumes an encode (replay buffer or a stream).
    pub fn active(&self) -> bool {
        self.main.encode.active() || self.extra.lock().unwrap().iter().any(|e| e.encode.active())
    }

    /// The replay buffer's encode.
    pub fn config(&self) -> LiveConfig {
        self.main.encode.config()
    }

    /// Change the replay buffer's encode (and that of the streams sharing
    /// it).
    pub fn set_config(&self, c: LiveConfig) {
        self.main.encode.set_config(c);
    }

    pub fn begin_session(&self, system: bool, mic: bool) {
        *self.sources.lock().unwrap() = [system, mic];
        self.each(|e| e.send(Job::Begin(system, mic)));
    }

    pub fn video(&self, frame: &CVPixelBuffer, t: f64, fps: u32) {
        self.each(|e| e.video(frame, t, fps));
    }

    pub fn audio(&self, kind: AudioKind, pts: f64, rate: f64, frames: Vec<[f32; 2]>) {
        for e in self.extra() {
            e.audio(kind, pts, rate, frames.clone());
        }
        self.main.audio(kind, pts, rate, frames);
    }

    pub fn set_replay(&self, secs: Option<f64>) {
        self.main.encode.set_replay(secs);
        if secs.is_none() {
            self.main.send(Job::Rest);
        }
    }

    pub fn replay_stats(&self) -> Option<(f64, usize)> {
        self.main.encode.replay_stats()
    }

    /// Save the replay buffer to `path` (an .mp4) in the background.
    pub fn save_replay(&self, path: PathBuf) -> Result<std::thread::JoinHandle<Result<PathBuf>>> {
        if self.replay_stats().is_none() {
            anyhow::bail!("the replay buffer is off");
        }
        let e = self.main.encode.clone();
        Ok(std::thread::spawn(move || objc2::rc::autoreleasepool(|_| e.save_replay(path))))
    }

    // --- Streams -------------------------------------------------------

    /// Feed `o` from an encode with settings `c`: a running one, or its own.
    pub fn add_output(&self, o: Box<dyn Output>, c: LiveConfig) -> u64 {
        let id = {
            let mut n = self.next_id.lock().unwrap();
            *n += 1;
            *n
        };
        if self.config() == c {
            self.main.encode.add_output(id, o);
            return id;
        }
        let mut extra = self.extra.lock().unwrap();
        let e = match extra.iter().find(|e| e.encode.config() == c) {
            Some(e) => e.clone(),
            None => {
                let e = Arc::new(Worker::new());
                e.encode.set_config(c);
                let [system, mic] = *self.sources.lock().unwrap();
                e.send(Job::Begin(system, mic));
                extra.push(e.clone());
                e
            }
        };
        e.encode.add_output(id, o);
        id
    }

    /// Start and add an output for every target, all or nothing: when one
    /// can't start, the ones added before it are removed again and the error
    /// has its `name`. Returns the outputs' IDs.
    pub fn add_outputs<T>(
        &self,
        targets: &[T],
        name: impl Fn(&T) -> String,
        start: impl Fn(&T) -> Result<(Box<dyn Output>, LiveConfig)>,
    ) -> Result<Vec<u64>> {
        let mut added = vec![];
        for t in targets {
            match start(t) {
                Ok((o, c)) => added.push(self.add_output(o, c)),
                Err(e) => {
                    for id in added {
                        self.remove_output(id);
                    }
                    return Err(e.context(format!("Could not go live on {}", name(t))));
                }
            }
        }
        Ok(added)
    }

    pub fn remove_output(&self, id: u64) {
        if let Some(o) = self.main.encode.take_output(id) {
            self.main.send(Job::Rest);
            return self.stop(o);
        }
        for e in self.extra() {
            if let Some(o) = e.encode.take_output(id) {
                self.stop(o);
                // An encode nobody watches ends, on its own thread.
                self.extra.lock().unwrap().retain(|e| e.encode.active());
                return;
            }
        }
    }

    pub fn statuses(&self) -> Vec<(u64, OutputStatus)> {
        let mut all = vec![];
        self.each(|e| all.extend(e.statuses()));
        all
    }

    /// End an output in the background: one that is connecting can take many
    /// seconds to notice.
    fn stop(&self, mut o: Box<dyn Output>) {
        let mut all = self.stopping.lock().unwrap();
        all.retain(|h| !h.is_finished());
        all.push(std::thread::spawn(move || o.stop()));
    }

    /// Stop every stream, and give them a moment to end properly.
    pub fn stop_all(&self) {
        self.each(|e| {
            e.encode.take_all().into_iter().for_each(|o| self.stop(o));
            e.send(Job::Rest);
        });
        let end = std::time::Instant::now() + GOODBYE;
        while self.stopping.lock().unwrap().iter().any(|h| !h.is_finished()) && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        self.extra.lock().unwrap().clear();
    }

    /// How many encodes are running.
    pub fn encodes(&self) -> usize {
        let mut n = 0;
        self.each(|e| n += e.encode.active() as usize);
        n
    }

    /// Wait until everything handed over is encoded.
    #[cfg(test)]
    fn settle(&self) {
        self.each(|e| {
            while e.waiting.load(Ordering::SeqCst) > 0 {
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        });
    }
}

/// Redact a secret (stream key) from text meant for logs and the UI.
pub fn redact(text: &str, secret: &str) -> String {
    if secret.len() < 4 { text.to_string() } else { text.replace(secret, "••••") }
}

/// Services: (id, name, RTMPS URL). YouTube, Twitch and Kick have one
/// ingest URL for everyone (Kick's is the one its help center gives for
/// every channel). X gives each source its server: this is the one new
/// sources get, and sources made before 31 October 2026 have another, so
/// the app lets you change it (`StreamDest::server`).
pub const SERVICES: [(&str, &str, &str); 4] = [
    ("youtube", "YouTube", "rtmps://a.rtmps.youtube.com:443/live2"),
    ("twitch", "Twitch", "rtmps://live.twitch.tv:443/app"),
    ("kick", "Kick", "rtmps://fa723fc1b171.global-contribute.live-video.net:443/app"),
    ("x", "X", "rtmps://a.live.x.com:443/x"),
];

/// Stream URL for a destination: a service id (`youtube`, `twitch`,
/// `kick`, `x`) expands to its RTMPS ingest URL; anything else is used as given.
pub fn destination_url(dest: &str) -> String {
    let dest = dest.trim();
    SERVICES.iter().find(|(id, ..)| dest.eq_ignore_ascii_case(id)).map_or_else(|| dest.to_string(), |(.., url)| url.to_string())
}

/// What to call a destination in the UI: its service's name, else the
/// server's host.
pub fn destination_name(url: &str) -> String {
    match SERVICES.iter().find(|(.., u)| *u == url) {
        Some((_, name, _)) => name.to_string(),
        None if platform(url) == Platform::X => "X".into(),
        None => host(url),
    }
}

/// A streaming platform, recognized from the ingest URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    YouTube,
    Twitch,
    Kick,
    X,
    Other,
}

fn host(url: &str) -> String {
    url.split("://").nth(1).unwrap_or(url).split(['/', ':']).next().unwrap_or("").to_lowercase()
}

pub fn platform(url: &str) -> Platform {
    let h = host(url);
    if h.ends_with("youtube.com") {
        Platform::YouTube
    } else if h == host(&destination_url("kick")) {
        // Before Twitch: both ingest on *.contribute.live-video.net.
        Platform::Kick
    } else if h.ends_with("twitch.tv") || h.ends_with("contribute.live-video.net") {
        Platform::Twitch
    } else if h.ends_with(".x.com") || h.ends_with(".pscp.tv") {
        // Older sources ingest on Periscope's servers.
        Platform::X
    } else {
        Platform::Other
    }
}

/// Encode limits and the recommended video bitrate (kb/s) for a platform
/// at an encode height and frame rate:
/// - YouTube (its live encoder settings): H.264 2160p60 45 Mb/s, 2160p30
///   35, 1440p 24/16, 1080p 12/10, 720p 7.5/5; HEVC (enhanced RTMP) about
///   a quarter less (2160p 35/25 Mb/s).
/// - Twitch: H.264 only, at most 1080p60 and 6 Mb/s (its ingest limits).
/// - Kick: H.264 only, at most 1080p60 and 8 Mb/s (its encoder requirements).
/// - X: H.264 only, at most 4K60 and 40 Mb/s, and it recommends 12 Mb/s for
///   1080p60 (Live Studio's encoder settings).
pub fn preset(p: Platform, height: usize, fps: u32, hevc: bool) -> (u32, usize, bool) {
    // [H.264 60 fps, H.264 30 fps, HEVC 60 fps, HEVC 30 fps]
    let row = match height {
        h if h > 1440 => [45_000, 35_000, 35_000, 25_000],
        h if h > 1080 => [24_000, 16_000, 18_000, 12_000],
        h if h > 720 => [12_000, 10_000, 9_000, 7_500],
        _ => [7_500, 5_000, 5_500, 3_500],
    };
    let i = usize::from(fps <= 30);
    match p {
        Platform::Twitch => (row[i].min(6_000), height.min(1080), false),
        Platform::Kick => (row[i].min(8_000), height.min(1080), false),
        Platform::X => (row[i].min(40_000), height.min(2160), false),
        _ if hevc => (row[2 + i], height, true),
        _ => (row[i], height, false),
    }
}

/// The one encode every destination accepts, as (kb/s, height, HEVC): the
/// lowest bitrate and height of their presets, and HEVC only if all of them
/// take it. `codec` is "auto" (HEVC when every destination is YouTube),
/// "h264" or "hevc". With no destinations (replay buffer only) it is the
/// generic preset.
pub fn shared_preset(platforms: &[Platform], height: usize, fps: u32, codec: &str) -> (u32, usize, bool) {
    let hevc = match codec {
        "hevc" => true,
        "h264" => false,
        _ => !platforms.is_empty() && platforms.iter().all(|p| *p == Platform::YouTube),
    };
    // One that takes only H.264 decides it for all, and the bitrate with it.
    let hevc = hevc && platforms.iter().all(|p| preset(*p, height, fps, true).2);
    platforms
        .iter()
        .map(|p| preset(*p, height, fps, hevc))
        .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2 && b.2))
        .unwrap_or_else(|| preset(Platform::Other, height, fps, hevc))
}

/// The live audio bitrate (kb/s) that every destination takes: `want`, or
/// less. X accepts at most 128.
pub fn shared_audio_kbps(platforms: &[Platform], want: u32) -> u32 {
    if platforms.contains(&Platform::X) { want.min(128) } else { want }
}

/// (URL, key) for a destination: the key comes from $REC_STREAM_KEY or the
/// Keychain. WHIP endpoints may have no key.
pub fn resolve_destination(dest: &str) -> Result<(String, String)> {
    let url = destination_url(dest);
    let key = std::env::var("REC_STREAM_KEY").ok().filter(|k| !k.is_empty()).or_else(|| keychain::get(&url));
    match key {
        Some(k) => Ok((url, k)),
        None if url.starts_with("http") => Ok((url, String::new())),
        None => anyhow::bail!("no stream key for {url}: set REC_STREAM_KEY or run `rec-rs stream-key {dest}`"),
    }
}

/// Start an output for `url` (rtmp://, rtmps:// or http(s):// WHIP).
pub fn start_output(url: &str, key: &str) -> Result<Box<dyn Output>> {
    if url.starts_with("rtmp://") || url.starts_with("rtmps://") {
        Ok(Box::new(rtmp::RtmpOutput::start(url, key)?))
    } else if url.starts_with("http://") || url.starts_with("https://") {
        Ok(Box::new(whip::WhipOutput::start(url, key)?))
    } else {
        anyhow::bail!("unsupported stream URL {url:?} (use rtmp://, rtmps:// or a WHIP http(s):// URL)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::*;

    /// Feed `secs` of 30 fps frames and audio through the hub. Every whole
    /// second the frame is white and the audio beeps, like the test pattern.
    fn feed(live: &Live, secs: f64, t0: f64) {
        feed_with(live, secs, t0, 30, 1600);
    }

    /// `chunk`: audio frames per call (audio arrives in pieces unrelated to
    /// video frames).
    fn feed_with(live: &Live, secs: f64, t0: f64, fps: usize, chunk: usize) {
        use objc2_core_video::*;
        let pool = make_pool(640, 360, PIX_BGRA);
        let n = (secs * fps as f64) as usize;
        let mut audio_done = 0usize;
        // The encoder starts in the background: let it come up first, as it
        // does while a real capture warms up.
        if live.main.encode.enc.lock().unwrap().video.is_none() {
            let mut buf = std::ptr::null_mut();
            unsafe { CVPixelBufferPool::create_pixel_buffer(None, &pool, std::ptr::NonNull::from(&mut buf)) };
            let pb: objc2_core_foundation::CFRetained<CVPixelBuffer> =
                unsafe { objc2_core_foundation::CFRetained::from_raw(std::ptr::NonNull::new(buf).unwrap()) };
            live.video(&pb, t0 - 1.0, fps as u32);
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
        for i in 0..n {
            let t = t0 + i as f64 / fps as f64;
            let flash = i % fps == 0;
            let mut buf = std::ptr::null_mut();
            unsafe { CVPixelBufferPool::create_pixel_buffer(None, &pool, std::ptr::NonNull::from(&mut buf)) };
            let pb: objc2_core_foundation::CFRetained<CVPixelBuffer> =
                unsafe { objc2_core_foundation::CFRetained::from_raw(std::ptr::NonNull::new(buf).unwrap()) };
            unsafe {
                CVPixelBufferLockBaseAddress(&pb, CVPixelBufferLockFlags(0));
                let base = CVPixelBufferGetBaseAddress(&pb) as *mut u8;
                std::ptr::write_bytes(base, if flash { 255 } else { 20 }, CVPixelBufferGetBytesPerRow(&pb) * 360);
                CVPixelBufferUnlockBaseAddress(&pb, CVPixelBufferLockFlags(0));
            }
            live.video(&pb, t, fps as u32);
            // Much faster than real time: wait for the encoder.
            live.settle();
            // Audio up to this frame's time, in `chunk`-sized pieces; a
            // 10 ms beep starts on every whole second.
            let until = ((i + 1) as f64 / fps as f64 * 48000.0) as usize;
            while audio_done + chunk <= until {
                let frames: Vec<[f32; 2]> = (audio_done..audio_done + chunk)
                    .map(|k| {
                        let in_sec = k % 48000;
                        let v = if in_sec < 480 { 0.5 * (in_sec as f32 * 0.13).sin() } else { 0.0 };
                        [v, v]
                    })
                    .collect();
                live.audio(AudioKind::System, t0 + audio_done as f64 / 48000.0, 48000.0, frames);
                audio_done += chunk;
            }
            if i % fps == 0 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn platform_presets() {
        assert_eq!(platform("rtmps://a.rtmps.youtube.com:443/live2"), Platform::YouTube);
        assert_eq!(platform("rtmps://live.twitch.tv:443/app"), Platform::Twitch);
        assert_eq!(platform("rtmp://localhost/live"), Platform::Other);
        // YouTube 4K: 30-50 Mb/s at 60 fps, 20-40 at 30, HEVC lower.
        assert_eq!(preset(Platform::YouTube, 2160, 60, false), (45_000, 2160, false));
        assert_eq!(preset(Platform::YouTube, 2160, 30, true), (25_000, 2160, true));
        assert_eq!(preset(Platform::YouTube, 1080, 60, false).0, 12_000);
        // Twitch: H.264, at most 1080p and 6 Mb/s.
        assert_eq!(preset(Platform::Twitch, 2160, 60, true), (6_000, 1080, false));
        // Kick: H.264, at most 1080p and 8 Mb/s.
        assert_eq!(preset(Platform::Kick, 2160, 60, true), (8_000, 1080, false));
    }

    #[test]
    fn services_expand_and_are_recognized() {
        for (id, name, url) in SERVICES {
            assert_eq!(destination_url(id), url);
            assert_eq!(destination_url(&format!(" {} ", id.to_uppercase())), url);
            assert_eq!(destination_name(url), name);
        }
        assert_eq!(platform(&destination_url("kick")), Platform::Kick);
        // X's servers, whichever region or age the source has.
        for url in ["rtmps://a.live.x.com:443/x", "rtmps://va.pscp.tv:443/x"] {
            assert_eq!(platform(url), Platform::X);
            assert_eq!(destination_name(url), "X");
        }
        assert_eq!(platform("rtmp://notx.com/live"), Platform::Other);
        // Twitch's own ingests on the same IVS domain stay Twitch.
        assert_eq!(platform("rtmps://ingest.global-contribute.live-video.net/app"), Platform::Twitch);
        assert_eq!(destination_url("rtmp://127.0.0.1/live"), "rtmp://127.0.0.1/live");
        assert_eq!(destination_name("rtmp://127.0.0.1:1935/live"), "127.0.0.1");
    }

    /// One encode feeds every destination, so it has to fit all of them.
    #[test]
    fn shared_preset_fits_every_destination() {
        use Platform::*;
        // Replay buffer only: YouTube's numbers, H.264.
        assert_eq!(shared_preset(&[], 1080, 60, "auto"), (12_000, 1080, false));
        // YouTube alone gets HEVC on auto, H.264 when asked.
        assert_eq!(shared_preset(&[YouTube], 2160, 60, "auto"), (35_000, 2160, true));
        assert_eq!(shared_preset(&[YouTube], 2160, 60, "h264"), (45_000, 2160, false));
        // With Twitch and Kick: 1080p H.264 at Twitch's 6 Mb/s.
        assert_eq!(shared_preset(&[YouTube, Twitch, Kick], 2160, 60, "auto"), (6_000, 1080, false));
        assert_eq!(shared_preset(&[YouTube, Kick], 1440, 60, "hevc"), (8_000, 1080, false));
        // X takes YouTube's H.264 numbers up to 40 Mb/s, never HEVC.
        assert_eq!(shared_preset(&[X], 1080, 60, "auto"), (12_000, 1080, false));
        assert_eq!(shared_preset(&[X, YouTube], 2160, 60, "hevc"), (40_000, 2160, false));
        assert_eq!(shared_preset(&[X], 2160, 60, "h264"), (40_000, 2160, false));
        assert_eq!(shared_audio_kbps(&[YouTube, X], 192), 128);
        assert_eq!(shared_audio_kbps(&[YouTube, X], 96), 96);
        assert_eq!(shared_audio_kbps(&[YouTube, Twitch], 192), 192);
        // A custom server with YouTube: auto stays H.264.
        assert_eq!(shared_preset(&[YouTube, Other], 1080, 30, "auto"), (10_000, 1080, false));
    }

    /// Records every packet's (is video, pts).
    struct Collect(Arc<Mutex<Vec<(bool, f64)>>>);

    impl Output for Collect {
        fn packet(&mut self, p: &Packet, _f: &Formats) {
            let item = match p {
                Packet::Video(v) => (true, v.pts),
                Packet::Audio(a) => (false, a.pts),
            };
            self.0.lock().unwrap().push(item);
        }
        fn status(&self) -> OutputStatus {
            OutputStatus::default()
        }
        fn stop(&mut self) {}
    }

    /// Named by its URL; notes when it is stopped.
    struct Probe(String, Arc<Mutex<Vec<String>>>);

    impl Output for Probe {
        fn packet(&mut self, _p: &Packet, _f: &Formats) {}
        fn status(&self) -> OutputStatus {
            OutputStatus { name: self.0.clone(), ..Default::default() }
        }
        fn stop(&mut self) {
            self.1.lock().unwrap().push(self.0.clone());
        }
    }

    /// Go Live is all or nothing: when a destination can't start, the ones
    /// before it are stopped and removed, and the ones after it never start.
    #[test]
    fn outputs_start_all_or_nothing() {
        let live = Live::new();
        let stopped = Arc::new(Mutex::new(vec![]));
        let tried = Mutex::new(vec![]);
        let start = |url: &str| -> Result<(Box<dyn Output>, LiveConfig)> {
            tried.lock().unwrap().push(url.to_string());
            if platform(url) == Platform::YouTube {
                anyhow::bail!("no stream key");
            }
            Ok((Box::new(Probe(url.to_string(), stopped.clone())), LiveConfig::default()))
        };
        let urls = ["rtmp://a/live".to_string(), destination_url("youtube"), "rtmp://c/live".to_string()];
        let name = |u: &String| destination_name(u);
        let e = live.add_outputs(&urls, name, |u| start(u)).unwrap_err();
        assert_eq!(format!("{e:#}"), "Could not go live on YouTube: no stream key");
        assert_eq!(*tried.lock().unwrap(), ["rtmp://a/live", "rtmps://a.rtmps.youtube.com:443/live2"]);
        let settled = || live.stopping.lock().unwrap().iter().all(|h| h.is_finished());
        while !settled() {
            std::thread::yield_now();
        }
        assert_eq!(*stopped.lock().unwrap(), ["rtmp://a/live"]);
        assert!(live.statuses().is_empty() && !live.active());

        let urls = ["rtmp://a/live".to_string(), "https://b/whip".to_string()];
        assert_eq!(live.add_outputs(&urls, name, |u| start(u)).unwrap().len(), 2);
        assert_eq!(live.statuses().into_iter().map(|(_, s)| s.name).collect::<Vec<_>>(), urls);
        assert!(live.active() && stopped.lock().unwrap().len() == 1);
        live.stop_all();
    }

    /// Streams that want the same encode share one; another size or bitrate
    /// gets its own, and it ends with its last stream. Each stream gets the
    /// frames of its encode, and the replay buffer goes on through it all.
    #[test]
    fn platforms_get_their_own_encode() {
        struct Sizes(Arc<Mutex<Vec<(usize, bool)>>>);
        impl Output for Sizes {
            fn packet(&mut self, p: &Packet, _f: &Formats) {
                self.0.lock().unwrap().push(match p {
                    Packet::Video(v) => (v.data.len(), true),
                    Packet::Audio(a) => (a.data.len(), false),
                });
            }
            fn status(&self) -> OutputStatus {
                OutputStatus::default()
            }
            fn stop(&mut self) {}
        }
        let live = Live::new();
        let cfg = |height: usize, bitrate| LiveConfig { width: height * 16 / 9, height, bitrate, keyframe_secs: 1.0, ..Default::default() };
        live.set_config(cfg(360, 1_000_000));
        live.set_replay(Some(15.0));
        live.begin_session(true, false);
        let got: Vec<_> = (0..3).map(|_| Arc::new(Mutex::new(vec![]))).collect();
        let add = |i: usize, c| live.add_output(Box::new(Sizes(got[i].clone())), c);
        let (a, b, c) = (add(0, cfg(360, 1_000_000)), add(1, cfg(180, 200_000)), add(2, cfg(180, 200_000)));
        assert_eq!(live.encodes(), 2, "the first shares the replay buffer's, the others share one");
        feed(&live, 2.0, 8000.0);
        live.remove_output(b);
        assert_eq!(live.encodes(), 2);
        live.remove_output(c);
        assert_eq!(live.encodes(), 1);
        feed(&live, 2.0, 8002.0);
        std::thread::sleep(std::time::Duration::from_millis(300));
        let frames = |i: usize| got[i].lock().unwrap().iter().filter(|p| p.1).count();
        assert!(frames(0) > 110, "{}", frames(0));
        assert!((45..=62).contains(&frames(1)) && frames(1) == frames(2), "{} {}", frames(1), frames(2));
        assert!(got[1].lock().unwrap().iter().any(|p| !p.1), "with audio");
        assert!(live.replay_stats().unwrap().0 > 3.5, "{:?}", live.replay_stats());
        live.remove_output(a);
        assert!(live.active() && live.encodes() == 1, "the replay buffer goes on");
        live.set_replay(None);
        assert!(!live.active());
    }

    /// An encoder that falls behind never makes the capture wait.
    #[test]
    fn a_slow_encode_skips_frames_instead_of_blocking() {
        use objc2_core_video::*;
        /// Holds up its encode's thread, as VideoToolbox does when busy.
        struct Slow;
        impl Output for Slow {
            fn packet(&mut self, _p: &Packet, _f: &Formats) {}
            fn status(&self) -> OutputStatus {
                OutputStatus::default()
            }
            fn take_keyframe_request(&mut self) -> bool {
                std::thread::sleep(std::time::Duration::from_millis(100));
                false
            }
            fn stop(&mut self) {}
        }
        let live = Live::new();
        live.begin_session(true, false);
        let id = live.add_output(Box::new(Slow), live.config());
        let pool = make_pool(320, 180, PIX_BGRA);
        let mut buf = std::ptr::null_mut();
        unsafe { CVPixelBufferPool::create_pixel_buffer(None, &pool, std::ptr::NonNull::from(&mut buf)) };
        let pb: objc2_core_foundation::CFRetained<CVPixelBuffer> = unsafe { objc2_core_foundation::CFRetained::from_raw(std::ptr::NonNull::new(buf).unwrap()) };
        let began = std::time::Instant::now();
        for i in 0..60 {
            live.video(&pb, 9000.0 + i as f64 / 60.0, 60);
            live.audio(AudioKind::System, 9000.0 + i as f64 / 60.0, 48000.0, vec![[0.0; 2]; 800]);
        }
        assert!(began.elapsed().as_millis() < 100, "{:?}", began.elapsed());
        assert!(live.main.skipped.load(Ordering::SeqCst) >= 50);
        live.remove_output(id);
    }

    /// Swapping capture sessions leaves a hole of a few hundred ms; the
    /// stream must stay continuous (repeated frame, silence).
    #[test]
    fn short_gaps_are_filled() {
        let live = Live::new();
        live.set_config(LiveConfig { width: 640, height: 360, bitrate: 1_000_000, keyframe_secs: 1.0, ..Default::default() });
        let got = Arc::new(Mutex::new(vec![]));
        live.add_output(Box::new(Collect(got.clone())), live.config());
        live.begin_session(true, false);
        feed(&live, 2.0, 7000.0);
        live.begin_session(true, false);
        feed(&live, 2.0, 7002.25);
        std::thread::sleep(std::time::Duration::from_millis(300));
        let got = got.lock().unwrap();
        let mut video: Vec<f64> = got.iter().filter(|p| p.0).map(|p| p.1).collect();
        video.sort_by(f64::total_cmp);
        let worst = video.windows(2).map(|w| w[1] - w[0]).fold(0.0, f64::max);
        assert!(video.len() > 110, "{} frames", video.len());
        // The new session's frames are on another phase of the frame grid:
        // at most one and a half frame intervals apart.
        assert!(worst <= 1.5 / 30.0 + 1e-6, "video gap {worst}");
        let audio: Vec<f64> = got.iter().filter(|p| !p.0).map(|p| p.1).collect();
        let worst = audio.windows(2).map(|w| w[1] - w[0]).fold(0.0, f64::max);
        assert!(worst < 1024.0 / 48000.0 + 0.001, "audio gap {worst}");
    }

    #[test]
    #[ignore]
    fn sync_probe_60fps_10ms_chunks() {
        let live = Live::new();
        live.set_config(LiveConfig { width: 640, height: 360, bitrate: 1_000_000, keyframe_secs: 1.0, ..Default::default() });
        live.begin_session(true, false);
        live.set_replay(Some(15.0));
        feed_with(&live, 12.0, 6000.0, 60, 480);
        let saved = live.save_replay(std::path::PathBuf::from("/tmp/rec_replay_60.mp4")).unwrap().join().unwrap().unwrap();
        println!("saved {}", saved.display());
    }

    #[test]
    fn replay_saves_a_playable_mp4() {
        let live = Live::new();
        live.set_config(LiveConfig { width: 640, height: 360, bitrate: 1_000_000, keyframe_secs: 1.0, ..Default::default() });
        live.begin_session(true, false);
        live.set_replay(Some(15.0));
        feed(&live, 20.0, 5000.0);
        let (held, bytes) = live.replay_stats().unwrap();
        assert!((15.0..17.0).contains(&held), "held {held}");
        assert!(bytes > 100_000);
        let dir = std::env::temp_dir().join(format!("rec-replay-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("replay.mp4");
        let saved = live.save_replay(path.clone()).unwrap().join().unwrap().unwrap();
        let out = std::process::Command::new("ffprobe")
            .args(["-v", "error", "-show_entries", "stream=codec_name,duration", "-of", "csv=p=0"])
            .arg(&saved)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        if std::env::var_os("REC_KEEP_REPLAY_TEST").is_some() {
            std::fs::copy(&saved, "/tmp/rec_replay_test.mp4").unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(text.contains("h264"), "{text}");
        assert!(text.contains("aac"), "{text}");
        let durs: Vec<f64> = text.lines().filter_map(|l| l.split(',').nth(1)?.parse().ok()).collect();
        assert!(durs.iter().all(|d| (14.5..17.5).contains(d)), "durations {durs:?}");
    }
}
