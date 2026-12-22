//! AVAssetWriter sink: constant-frame-rate video pacing plus audio tracks.
//!
//! Video is emitted on an exact `1/fps` grid (what editors expect, like OBS),
//! repeating the newest screen frame when ScreenCaptureKit delivers nothing
//! (it only sends frames when pixels change). All timestamps stay on the host
//! clock, which ScreenCaptureKit audio/video and AVCapture camera share, so
//! audio is appended untouched and stays in sync.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_av_foundation::*;
use objc2_core_foundation::CFRetained;
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferPool, kCVPixelBufferHeightKey,
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey,
};
use objc2_foundation::NSURL;

use crate::bars::Bars;
use crate::compose::{Compositor, Scene};
use crate::mixer::{Fader, Mixer, Volume};
use crate::util::*;

pub const TIMESCALE: i32 = 60000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Codec {
    H264,
    Hevc,
    /// Apple ProRes 422 (intra-frame, large files, smoothest editing).
    Prores,
}

#[derive(Clone, Debug)]
pub struct VideoSpec {
    pub width: usize,
    pub height: usize,
    pub fps: u32,
    pub codec: Codec,
    pub bitrate: u64,
    /// Pixel format of buffers handed to the encoder.
    pub pixel_format: u32,
}

/// Audio track layout when both system audio and mic are recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AudioLayout {
    /// Track 1 = system+mic mix (what players use), tracks 2-3 = system and mic
    /// stems for editors. QuickTime plays only the mix.
    Both,
    /// Only the system+mic mix (like OBS's default single track).
    Mix,
    /// Separate system and mic tracks only.
    Stems,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AudioKind {
    System,
    Mic,
}

#[derive(Default, Debug, Clone)]
pub struct Stats {
    pub screen_frames_in: u64,
    pub cam_frames_in: u64,
    pub video_frames_out: u64,
    pub video_dups: u64,
    pub video_drops: u64,
    pub audio_sys_buffers: u64,
    pub audio_mic_buffers: u64,
    pub audio_drops: u64,
    pub audio_mix_buffers: u64,
    pub audio_clipped_samples: u64,
    /// Audio gaps (late start, dropped device buffers) filled with silence.
    pub audio_gaps_filled: u64,
    /// Frames written to the screen's and the camera's own files
    /// (`--separate`), and frames either of them failed to take.
    pub separate_frames: [u64; 2],
    pub separate_drops: u64,
    /// Pacer passes that waited for a busy encoder.
    pub video_retries: u64,
    /// The longest pacer pass, in seconds. The capture threads wait for it
    /// (it holds the sink), so a long one delays their frames.
    pub pacer_max: f64,
    /// Grid slots skipped while paused.
    pub paused_slots: u64,
    /// Arrival latency (host now - capture pts), max and sum, in seconds.
    pub screen_latency_max: f64,
    pub screen_latency_sum: f64,
    pub cam_latency_max: f64,
    pub cam_latency_sum: f64,
    /// Seconds of silence written for a source that sent nothing.
    pub silence_secs: f64,
    /// Every file written, once the recording is finished.
    pub files: Vec<PathBuf>,
}

/// Pause spans on the real frame grid, in slot indices `[pause, resume)`.
/// Everything captured inside a span is dropped and everything after it is
/// shifted earlier by the span's length, so the output has no gap. Spans are
/// whole slots, which keeps the video grid exact across pauses.
#[derive(Default, Debug, Clone)]
pub struct Pauses {
    spans: Vec<(i64, Option<i64>)>,
}

impl Pauses {
    pub fn is_paused(&self) -> bool {
        self.spans.last().is_some_and(|s| s.1.is_none())
    }

    /// Pause from `slot` on. Returns false if already paused.
    pub fn pause(&mut self, slot: i64) -> bool {
        if self.is_paused() {
            return false;
        }
        let floor = self.spans.last().and_then(|s| s.1).unwrap_or(0);
        self.spans.push((slot.max(floor), None));
        true
    }

    /// Resume at `slot`. Returns false if not paused.
    pub fn resume(&mut self, slot: i64) -> bool {
        let Some(last) = self.spans.last_mut() else { return false };
        if last.1.is_some() {
            return false;
        }
        if slot <= last.0 {
            self.spans.pop(); // resumed before the pause took effect
        } else {
            last.1 = Some(slot);
        }
        true
    }

    /// Slots to shift a capture at real grid position `slot` (fractional for
    /// audio), or None if it falls inside a pause and must be dropped.
    pub fn offset_at(&self, slot: f64) -> Option<i64> {
        let mut off = 0;
        for &(p, r) in &self.spans {
            if slot < p as f64 {
                break;
            }
            match r {
                Some(r) if slot >= r as f64 => off += r - p,
                _ => return None,
            }
        }
        Some(off)
    }

    /// The longest part of a capture spanning real slots `[a, b)` that lies
    /// outside pauses: `(from, to, offset)`. None if it is entirely paused.
    pub fn keep(&self, a: f64, b: f64) -> Option<(f64, f64, i64)> {
        let mut best: Option<(f64, f64, i64)> = None;
        let mut from = f64::NEG_INFINITY;
        let mut off = 0;
        let mut consider = |lo: f64, hi: f64, off: i64| {
            let (x, y) = (lo.max(a), hi.min(b));
            if y > x && best.is_none_or(|(p, q, _)| y - x > q - p) {
                best = Some((x, y, off));
            }
        };
        for &(p, r) in &self.spans {
            consider(from, p as f64, off);
            match r {
                Some(r) => {
                    off += r - p;
                    from = r as f64;
                }
                None => return best,
            }
        }
        consider(from, f64::INFINITY, off);
        best
    }

    /// Total paused slots (closed spans only).
    #[cfg(test)]
    pub fn total(&self) -> i64 {
        self.spans.iter().filter_map(|&(p, r)| r.map(|r| r - p)).sum()
    }
}

type Pb = SendBox<CFRetained<CVPixelBuffer>>;
/// A camera frame and the black bars to crop off it.
type CamFrame = (Pb, Bars);

/// Receives every emitted (composited) video frame, throttled to ~30 fps.
pub type PreviewFn = std::sync::Arc<dyn Fn(CFRetained<CVPixelBuffer>) + Send + Sync>;

/// The file being written (absent for preview-only sessions).
/// See `Sink::wait_for_camera`.
struct CamGate {
    settle: f64,
    /// The newest screen frame held back meanwhile.
    pending: Option<Pb>,
    /// Host time the camera is ready (first frame + settle).
    ready_at: Option<f64>,
    give_up: f64,
}

/// Start without the camera if it delivers nothing for this long.
const CAMERA_TIMEOUT_SECS: f64 = 3.0;

struct Out {
    path: PathBuf,
    writer: Retained<AVAssetWriter>,
    video: Retained<AVAssetWriterInput>,
    adaptor: Retained<AVAssetWriterInputPixelBufferAdaptor>,
    sys: Option<Retained<AVAssetWriterInput>>,
    mic: Option<Retained<AVAssetWriterInput>>,
    mix_input: Option<Retained<AVAssetWriterInput>>,
    /// Seconds of audio each track [system, mic, mix] refused and still
    /// owes (see `append_audio`).
    owed: [std::cell::Cell<f64>; 3],
}

impl Out {
    /// Audio track `k`: 0 system, 1 mic, 2 mix.
    fn track(&self, k: usize) -> Option<&AVAssetWriterInput> {
        [&self.sys, &self.mic, &self.mix_input][k].as_deref()
    }
}

/// The files of one part of a split recording: the composed video, and the
/// screen's and the camera's own files.
struct Part {
    out: Option<Out>,
    sep: Option<(Out, Out)>,
}

impl Part {
    fn outs(&self) -> impl Iterator<Item = &Out> {
        self.out.iter().chain(self.sep.iter().flat_map(|(s, c)| [s, c]))
    }

    fn into_outs(self) -> Vec<Out> {
        self.out.into_iter().chain(self.sep.into_iter().flat_map(|(s, c)| [s, c])).collect()
    }
}

/// Splitting a recording into parts. The next part's files open in the
/// background ahead of time, so the change costs no frame: the video moves
/// over at an exact frame, and the audio is cut at that same instant.
struct Split {
    /// Length of a part in frame slots.
    every: i64,
    base: PathBuf,
    spec: VideoSpec,
    layout: AudioLayout,
    /// The current part's number, from 1.
    number: u32,
    /// Output slot where the next part starts.
    at: i64,
    next: Option<Part>,
    opening: Option<mpsc::Receiver<Result<SendBox<Part>>>>,
}

/// A part whose video is complete, waiting for the last of its audio.
struct Closing {
    outs: Vec<Out>,
    /// Its end on the output timeline, in TIMESCALE units.
    end: i64,
    /// Audio tracks [system, mic, mix] that have reached the end.
    past: [bool; 3],
    /// Host time the video left it.
    since: f64,
}

/// A file being finalized: it is complete when the message arrives.
type Finishing = (Out, mpsc::Receiver<()>);

/// The next part's files open this long before it starts.
const OPEN_AHEAD_SECS: i64 = 5;

/// A finished part waits this long for audio that is still on its way.
const AUDIO_TAIL_SECS: f64 = 3.0;

/// A source that sends no audio for this long gets silence instead, up to
/// one second ago, so tracks and streams stay whole while it is away.
const AUDIO_AWAY_SECS: f64 = 2.0;

/// As above for a source that hasn't sent anything yet (a Bluetooth mic
/// takes a while to start).
const AUDIO_START_SECS: f64 = 5.0;

/// End `o` at `end` and finalize it in the background.
fn finalize(o: Out, end: i64) -> Finishing {
    unsafe {
        o.writer.endSessionAtSourceTime(CMTime::new(end, TIMESCALE));
        o.video.markAsFinished();
        for a in [&o.sys, &o.mic, &o.mix_input].into_iter().flatten() {
            a.markAsFinished();
        }
        let (tx, rx) = mpsc::channel();
        let block = RcBlock::new(move || {
            let _ = tx.send(());
        });
        o.writer.finishWritingWithCompletionHandler(&block);
        (o, rx)
    }
}

/// Wait for a finalized file. A recording of many hours can take a while,
/// so this only gives up on a writer that stopped working.
fn wait_finalized((o, rx): Finishing) -> std::result::Result<(), String> {
    let began = std::time::Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(()) => break,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if unsafe { o.writer.status() } != AVAssetWriterStatus::Writing || began.elapsed() > FINALIZE_MAX {
                    break;
                }
            }
        }
    }
    if unsafe { o.writer.status() } == AVAssetWriterStatus::Completed {
        return Ok(());
    }
    Err(format!("{}: {}", file_name(&o.path), err_text(&o.writer)))
}

const FINALIZE_MAX: Duration = Duration::from_secs(30 * 60);

/// Append audio buffer `b` to track `k` of `o`. AVAssetWriter lays a
/// track's buffers end to end, so one the track refuses (input busy) would
/// pull everything after it earlier, in that file only. The track owes it
/// instead and gets that much silence before its next buffer.
fn append_audio(o: &Out, k: usize, b: &CMSampleBuffer) -> bool {
    let Some(input) = o.track(k) else { return true };
    unsafe {
        let n = b.num_samples().max(0) as f64;
        let rate = b
            .format_description()
            .and_then(|f| objc2_core_media::CMAudioFormatDescriptionGetStreamBasicDescription(&f).as_ref().map(|d| d.mSampleRate))
            .filter(|r| *r > 0.0)
            .unwrap_or(48000.0);
        let owed = o.owed[k].get();
        let mut ok = input.isReadyForMoreMediaData();
        if ok && owed > 0.0 {
            let at = b.presentation_time_stamp().subtract(CMTime::new((owed * TIMESCALE as f64).round() as i64, TIMESCALE));
            ok = silence_like(b, (owed * rate).round() as usize, at).is_some_and(|s| input.appendSampleBuffer(&s));
            if ok {
                o.owed[k].set(0.0);
            }
        }
        ok = ok && input.isReadyForMoreMediaData() && input.appendSampleBuffer(b);
        if !ok {
            o.owed[k].set(o.owed[k].get() + n / rate);
        }
        ok
    }
}

/// The screen and the camera in files of their own (`--separate`), on
/// the composed file's clock, frame grid, pauses and length.
struct Separate {
    screen: Out,
    cam: CamFile,
}

/// The camera's file. Its size is the camera picture's, known from the
/// camera's frames, so it opens when the recording starts.
struct CamFile {
    path: PathBuf,
    /// Codec and frame rate; the size is set when it opens.
    spec: VideoSpec,
    out: Option<Out>,
    render: crate::separate::CamRender,
    /// Mirrored like the overlay (`PipSpec::mirror`), live.
    mirror: bool,
}

pub struct Sink {
    out: Option<Out>,
    /// The screen's and the camera's own files, when written.
    sep: Option<Separate>,
    /// The newest camera frame's size and bars (with `sep`): the camera's
    /// file takes its size from it.
    cam_seen: Option<(usize, usize, Bars)>,
    /// Compositor output pool when there is no writer adaptor pool.
    own_pool: Option<CFRetained<CVPixelBufferPool>>,
    preview: Option<PreviewFn>,
    last_preview: f64,
    mixer: Option<Mixer>,
    /// Sources in the mix [system, mic].
    mix_sources: [bool; 2],
    /// Each source's fader, applied before anything uses its audio: the
    /// mix, its own track, the live encode and the level meter.
    faders: [Fader; 2],
    /// Fader gains without mute, for the meters (a muted source still
    /// shows its level).
    meter_gain: [f32; 2],
    fps: i64,
    /// Session start on the host clock, in TIMESCALE units.
    t0: Option<i64>,
    next_slot: i64,
    /// Next slot on the output timeline (real slots minus paused ones).
    out_slot: i64,
    pauses: Pauses,
    scene: Scene,
    /// Stop writing after this many output slots (exact `--duration`).
    limit: Option<i64>,
    /// Output-timeline position (seconds) where each audio stem continues.
    audio_next: [Option<f64>; 2],
    /// Seconds added to [system, mic] audio timestamps.
    audio_offset: [f64; 2],
    /// Audio that arrived before the first video frame set the clock.
    preroll: VecDeque<(AudioKind, SendBox<CFRetained<CMSampleBuffer>>)>,
    /// Decaying peak arrival latency [screen, camera] and when it was set.
    latency_peak: [f64; 2],
    latency_at: [f64; 2],
    /// Shared live encode (replay buffer, streams).
    live: Option<std::sync::Arc<crate::live::Live>>,
    screen_q: VecDeque<(f64, Pb)>,
    screen_last: Option<Pb>,
    /// `screen_last` changed since the last slot (see `cap`).
    screen_new: bool,
    cam_q: VecDeque<(f64, CamFrame)>,
    cam_last: Option<CamFrame>,
    compositor: Option<Compositor>,
    /// Scales native-size screen frames to the output size.
    scaler: Option<crate::scale::FrameScaler>,
    /// Fills a window capture's transparent corners (see `CornerFill`).
    corner_fill: Option<crate::compose::CornerFill>,
    /// Hold the start until the camera is ready (see `wait_for_camera`).
    cam_gate: Option<CamGate>,
    /// Output-size buffers for scaled screen frames fed to the compositor.
    scaled_pool: Option<CFRetained<CVPixelBufferPool>>,
    /// Output size and pixel format (for a pool created later).
    out_spec: (usize, usize, u32),
    pub stats: Stats,
    failed: Option<String>,
    levels: [f32; 2],
    /// Host time up to which each source [system, mic] has sent audio.
    audio_seen: [Option<f64>; 2],
    /// Each source's first format. Its own track keeps it: audio in another
    /// one (another mic took over) is converted.
    stem_format: [Option<objc2_core_audio_types::AudioStreamBasicDescription>; 2],
    stem_resampler: [Option<crate::mixer::Resampler>; 2],
    /// Covers the picture and silences the mic while set.
    card: Option<crate::card::Card>,
    card_painter: Option<crate::card::Painter>,
    volumes: [Volume; 2],
    split: Option<Split>,
    closing: Option<Closing>,
    finishing: Vec<Finishing>,
    /// The files of every part, in order.
    files: Vec<PathBuf>,
}

unsafe impl Send for Sink {}

/// Minimum distance behind real time that emission runs, so late-arriving
/// frames still land in their own slot.
pub const LAG_SECS: f64 = 0.05;

/// Frames buffered per source before some are dropped. ScreenCaptureKit's
/// queue depth is 8: hold at most 7, which covers the emission lag at 60 fps
/// up to about 115 ms of continuous motion. Further behind, the picture runs
/// at a lower frame rate (see `Sink::cap`).
const QUEUE_MAX: usize = 7;

/// How far behind its time a frame slot may fall while the encoder is busy
/// before it is dropped. Below this the slot is retried on the next pacer
/// pass (with its own timestamp), so brief encoder stalls cost no frames.
pub const MAX_BACKLOG_SECS: f64 = 0.5;

/// Audio timestamp jitter tolerated before a stem is padded or trimmed.
pub const SNAP_SECS: f64 = 0.0015;

fn video_settings(v: &VideoSpec) -> Retained<Dict> {
    unsafe {
        let mut compression = vec![
            (AVVideoAverageBitRateKey.unwrap(), num_i(v.bitrate as i64)),
            (AVVideoExpectedSourceFrameRateKey.unwrap(), num_i(v.fps as i64)),
            (AVVideoMaxKeyFrameIntervalDurationKey.unwrap(), num_f(2.0)),
            (AVVideoAllowFrameReorderingKey.unwrap(), num_b(false)),
        ];
        let codec = match v.codec {
            Codec::H264 => {
                compression.push((
                    AVVideoProfileLevelKey.unwrap(),
                    obj(AVVideoProfileLevelH264HighAutoLevel.unwrap()),
                ));
                AVVideoCodecTypeH264.unwrap()
            }
            Codec::Hevc => AVVideoCodecTypeHEVC.unwrap(),
            Codec::Prores => AVVideoCodecTypeAppleProRes422.unwrap(),
        };
        let color = dict(vec![
            (AVVideoColorPrimariesKey.unwrap(), obj(AVVideoColorPrimaries_ITU_R_709_2.unwrap())),
            (AVVideoTransferFunctionKey.unwrap(), obj(AVVideoTransferFunction_ITU_R_709_2.unwrap())),
            (AVVideoYCbCrMatrixKey.unwrap(), obj(AVVideoYCbCrMatrix_ITU_R_709_2.unwrap())),
        ]);
        let mut settings = vec![
            (AVVideoCodecKey.unwrap(), obj(codec)),
            (AVVideoWidthKey.unwrap(), num_i(v.width as i64)),
            (AVVideoHeightKey.unwrap(), num_i(v.height as i64)),
            (AVVideoColorPropertiesKey.unwrap(), obj(&*color)),
        ];
        // ProRes is fixed-quality intra-frame: no bitrate/GOP settings.
        if v.codec != Codec::Prores {
            settings.push((AVVideoCompressionPropertiesKey.unwrap(), obj(&*dict(compression))));
        }
        dict(settings)
    }
}

pub fn audio_settings(channels: i64, bitrate: i64) -> Retained<Dict> {
    // Key constants live in AVFAudio; their values equal their names.
    dict(vec![
        (&*ns("AVFormatIDKey"), num_i(fourcc(b"aac ") as i64)),
        (&*ns("AVSampleRateKey"), num_f(48000.0)),
        (&*ns("AVNumberOfChannelsKey"), num_i(channels)),
        (&*ns("AVEncoderBitRateKey"), num_i(bitrate)),
    ])
}

/// Video bitrate for a `w`x`h` frame at `fps` when none is set: bits per
/// pixel per frame tuned for screen content (sharp text).
pub fn auto_bitrate(codec: Codec, w: usize, h: usize, fps: u32) -> u64 {
    let bpp = match codec {
        Codec::H264 => 0.16,
        Codec::Hevc => 0.10,
        Codec::Prores => 0.0, // fixed quality; bitrate unused
    };
    (((w * h) as f64 * fps as f64 * bpp) as u64).clamp(1_000_000, 400_000_000)
}

fn file_name(p: &Path) -> String {
    p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned()
}

impl Sink {
    /// `path` None = preview-only session (nothing is written).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        path: Option<&Path>,
        v: &VideoSpec,
        system_audio: bool,
        mic: bool,
        layout: AudioLayout,
        volumes: [Volume; 2],
        compositor: Option<Compositor>,
        scene: Scene,
        preview: Option<PreviewFn>,
    ) -> Result<Self> {
        let out = match path {
            Some(p) => Some(open_output(p, v, system_audio, mic, layout)?),
            None => None,
        };
        let files = path.map(Path::to_path_buf).into_iter().collect();
        let own_pool = if out.is_none() && compositor.is_some() {
            Some(make_pool(v.width, v.height, v.pixel_format))
        } else {
            None
        };
        Ok(Sink {
            out,
            sep: None,
            cam_seen: None,
            own_pool,
            preview,
            last_preview: 0.0,
            mixer: None,
            mix_sources: [system_audio, mic],
            faders: volumes.map(|v| Fader::new(v.gain())),
            meter_gain: volumes.map(Volume::fader_gain),
            fps: v.fps as i64,
            t0: None,
            next_slot: 0,
            out_slot: 0,
            pauses: Pauses::default(),
            scene: if compositor.is_some() { scene } else { Scene::Screen },
            limit: None,
            audio_next: [None; 2],
            preroll: VecDeque::new(),
            live: None,
            latency_peak: [0.0; 2],
            latency_at: [0.0; 2],
            audio_offset: [0.0; 2],
            screen_q: VecDeque::new(),
            screen_last: None,
            screen_new: false,
            cam_q: VecDeque::new(),
            cam_last: None,
            compositor,
            scaler: None,
            corner_fill: None,
            cam_gate: None,
            scaled_pool: None,
            out_spec: (v.width, v.height, v.pixel_format),
            stats: Stats::default(),
            failed: None,
            levels: [0.0; 2],
            audio_seen: [None; 2],
            stem_format: [None; 2],
            stem_resampler: [None, None],
            card: None,
            card_painter: None,
            volumes,
            split: None,
            closing: None,
            finishing: vec![],
            files,
        })
    }

    /// Start a new file every `secs` of output, named after `base` (see
    /// `separate::part`), with nothing lost or repeated between them.
    pub fn split_every(&mut self, secs: f64, base: &Path, v: &VideoSpec, layout: AudioLayout) {
        let every = ((secs * self.fps as f64).round() as i64).max(self.fps);
        self.split = Some(Split { every, base: base.to_path_buf(), spec: v.clone(), layout, number: 1, at: every, next: None, opening: None });
    }

    /// Every file written so far, in order.
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    /// Peak levels [system, mic] since the last call (linear, 0..1),
    /// after the faders but before mute.
    pub fn take_levels(&mut self) -> [f32; 2] {
        std::mem::take(&mut self.levels)
    }

    /// Move the faders: the new levels apply to everything captured from
    /// now on, in every track and the live encode.
    pub fn set_volumes(&mut self, volumes: [Volume; 2]) {
        self.volumes = volumes;
        for (i, v) in volumes.into_iter().enumerate() {
            // Nobody is heard from behind a card.
            let covered = i == AudioKind::Mic as usize && self.card.is_some();
            self.faders[i].set(if covered { 0.0 } else { v.gain() });
            self.meter_gain[i] = v.fader_gain();
        }
    }

    /// Cover the picture with a card, or uncover it.
    pub fn set_card(&mut self, card: Option<crate::card::Card>) {
        self.card = card;
        self.set_volumes(self.volumes);
    }

    /// Get ready for camera scenes in a session that began without a camera.
    /// Its buffers can be Y'CbCr, which the compositor draws into as well.
    pub fn add_compositor(&mut self, pip: crate::compose::PipSpec, adjust: &crate::look::Adjust) {
        let (w, h, f) = self.out_spec;
        let mut c = Compositor::new(w, h, pip);
        c.set_adjust(adjust);
        self.compositor = Some(c);
        if self.out.is_none() && self.own_pool.is_none() {
            self.own_pool = Some(make_pool(w, h, f));
        }
        if self.scaler.is_some() {
            self.scaled_pool = Some(make_pool(w, h, f));
        }
    }

    /// Current emission lag: webcams deliver frames ~70-90 ms after capture,
    /// so wait for the slowest source seen (plus margin) before emitting a
    /// slot, keeping the overlay in sync with audio.
    pub fn lag(&self) -> f64 {
        let worst = self.latency_peak[0].max(self.latency_peak[1]);
        (worst + 0.025).clamp(LAG_SECS, 0.3)
    }

    /// Track arrival latency as a peak that decays by 50 ms per second, so
    /// one stall (a busy main thread, a device starting) doesn't keep the
    /// output delayed for the rest of the session.
    fn note_latency(&mut self, i: usize, lat: f64, at: f64) {
        let p = &mut self.latency_peak[i];
        let decayed = (*p - 0.05 * (at - self.latency_at[i]).max(0.0)).max(0.0);
        *p = decayed.max(lat);
        self.latency_at[i] = at;
    }

    pub fn started(&self) -> bool {
        self.t0.is_some()
    }

    pub fn failure(&self) -> Option<&str> {
        self.failed.as_deref()
    }

    fn slot_ticks(&self, slot: i64) -> i64 {
        self.t0.unwrap() + slot * self.tps()
    }

    /// TIMESCALE ticks per frame slot (fps divides TIMESCALE).
    fn tps(&self) -> i64 {
        TIMESCALE as i64 / self.fps
    }

    /// First grid slot at or after host time `t` (seconds).
    fn slot_at(&self, t: f64) -> i64 {
        let ticks = t * TIMESCALE as f64 - self.t0.unwrap() as f64;
        (ticks / self.tps() as f64).ceil() as i64
    }

    /// Switch scenes live. Scenes with the camera need a compositor (the
    /// session was started with a webcam); returns false otherwise.
    pub fn set_scene(&mut self, scene: Scene) -> bool {
        if self.compositor.is_none() && scene != Scene::Screen {
            return false;
        }
        self.scene = scene;
        true
    }

    /// Pause at host time `now`: nothing captured from the next frame slot on
    /// is written until `resume`. The preview keeps running.
    pub fn pause(&mut self, now: f64) -> bool {
        if self.t0.is_none() {
            return false;
        }
        let slot = self.slot_at(now).max(self.next_slot);
        self.pauses.pause(slot)
    }

    pub fn resume(&mut self, now: f64) -> bool {
        if self.t0.is_none() {
            return false;
        }
        let slot = self.slot_at(now).max(self.next_slot);
        self.pauses.resume(slot)
    }

    pub fn is_paused(&self) -> bool {
        self.pauses.is_paused()
    }

    /// Screen frames arrive at their native size: scale them to the output.
    pub fn set_scaler(&mut self, scaler: crate::scale::FrameScaler) {
        let (w, h, f) = self.out_spec;
        if self.out.is_none() && self.own_pool.is_none() {
            self.own_pool = Some(make_pool(w, h, f));
        }
        if self.compositor.is_some() {
            self.scaled_pool = Some(make_pool(w, h, f));
        }
        self.scaler = Some(scaler);
    }

    /// Start only once the camera has delivered a frame and then run for
    /// `settle` seconds (its exposure settling). Gives up after a few
    /// seconds without camera frames rather than never starting.
    pub fn wait_for_camera(&mut self, settle: f64) {
        let now = secs(host_now());
        self.cam_gate = Some(CamGate { settle, pending: None, ready_at: None, give_up: now + settle + CAMERA_TIMEOUT_SECS });
    }

    /// Screen frames are a single window's: fill its transparent corners.
    pub fn fill_window_corners(&mut self) {
        self.corner_fill = Some(crate::compose::CornerFill::new());
    }

    /// Also write the screen and the camera to files of their own, `screen`
    /// at the output size (`v`) and `cam` at the camera picture's size, in
    /// the same codec, with the same audio: every track of `layout` with
    /// the screen, the mix (or the one source) with the camera. On failure
    /// nothing is left behind, the composed file included.
    pub fn write_separate(&mut self, screen: &Path, cam: &Path, v: &VideoSpec, layout: AudioLayout, mirror: bool) -> Result<()> {
        let [sys, mic] = self.mix_sources;
        let opened = match [screen, cam].into_iter().find(|p| p.exists()) {
            Some(p) => Err(anyhow!("{} already exists", p.display())),
            None => open_output(screen, v, sys, mic, layout),
        };
        let screen = match opened {
            Ok(o) => o,
            Err(e) => {
                if let Some(o) = &self.out {
                    unsafe { o.writer.cancelWriting() };
                }
                return Err(e);
            }
        };
        self.files.extend([screen.path.clone(), cam.to_path_buf()]);
        let cam = CamFile { path: cam.to_path_buf(), spec: v.clone(), out: None, render: crate::separate::CamRender::new(), mirror };
        self.sep = Some(Separate { screen, cam });
        Ok(())
    }

    /// Every file being written: the composed one, the screen's and the
    /// camera's.
    fn outs(&self) -> impl Iterator<Item = &Out> {
        let sep = self.sep.iter().flat_map(|s| std::iter::once(&s.screen).chain(s.cam.out.iter()));
        self.out.iter().chain(sep)
    }

    /// Every file can take a video frame now (true when there are none).
    fn video_ready(&self) -> bool {
        self.outs().all(|o| unsafe { o.video.isReadyForMoreMediaData() })
    }

    /// Open the camera's file at the size of the newest camera frame's
    /// picture (see `separate::camera_size`).
    fn open_cam_file(&mut self) {
        let [sys, mic] = self.mix_sources;
        let Some(c) = self.sep.as_mut().map(|s| &mut s.cam) else { return };
        let (width, height) = crate::separate::camera_size(self.cam_seen);
        let spec = VideoSpec {
            width,
            height,
            bitrate: auto_bitrate(c.spec.codec, width, height, c.spec.fps),
            pixel_format: PIX_BGRA,
            ..c.spec.clone()
        };
        // Later parts keep the size the first one starts with.
        c.spec = spec.clone();
        // One audio track: the mix, or the only source.
        match open_output(&c.path, &spec, sys, mic, AudioLayout::Mix) {
            Ok(o) => c.out = Some(o),
            Err(e) => self.failed = Some(format!("camera file: {e:#}")),
        }
    }

    /// The camera file's frame for the current slot, drawn into a buffer of
    /// its own (None if the camera file isn't open or no buffer is free).
    fn separate_cam_frame(&mut self) -> Option<CFRetained<CVPixelBuffer>> {
        let cam = self.cam_last.as_ref().map(|(b, bars)| (b.0.clone(), *bars));
        let c = &mut self.sep.as_mut()?.cam;
        let o = c.out.as_ref()?;
        let alloc = || {
            let pool = unsafe { o.adaptor.pixelBufferPool() }?;
            let mut buf = std::ptr::null_mut();
            unsafe { CVPixelBufferPool::create_pixel_buffer(None, &pool, std::ptr::NonNull::from(&mut buf)) };
            std::ptr::NonNull::new(buf).map(|b| unsafe { CFRetained::from_raw(b) })
        };
        c.render.frame(cam.as_ref().map(|(b, bars)| (b, *bars)), c.mirror, alloc)
    }

    /// Write slot `pts` to the screen's file (`screen`, at the output size)
    /// and the camera's (`cam`, from `separate_cam_frame`). `composed` is
    /// whether the composed file took the slot, if there is one. Every file
    /// takes the slot or none does: a file that refuses a frame the others
    /// took would no longer match them, so that fails the recording.
    fn write_separate_frame(&mut self, screen: &CVPixelBuffer, cam: &CVPixelBuffer, pts: CMTime, fresh: bool, composed: Option<bool>) {
        let Some(sep) = &self.sep else { return };
        let Some(cam_out) = &sep.cam.out else { return };
        let ok = unsafe {
            [
                sep.screen.adaptor.appendPixelBuffer_withPresentationTime(screen, pts),
                cam_out.adaptor.appendPixelBuffer_withPresentationTime(cam, pts),
            ]
        };
        let refused = [(&sep.screen.path, ok[0]), (&cam_out.path, ok[1])].into_iter().find(|(_, ok)| !ok).map(|(p, _)| file_name(p));
        for (i, ok) in ok.into_iter().enumerate() {
            if ok {
                self.stats.separate_frames[i] += 1;
            } else {
                self.stats.separate_drops += 1;
            }
        }
        // Without the composed file, the screen's file is the recording.
        if composed.is_none() && ok[0] {
            self.stats.video_frames_out += 1;
            if !fresh {
                self.stats.video_dups += 1;
            }
        }
        let all: Vec<bool> = composed.into_iter().chain(ok).collect();
        if all.iter().all(|&o| o) {
            return;
        }
        self.check_writer();
        if self.failed.is_none() && all.iter().any(|&o| o) {
            let name = refused.unwrap_or_else(|| self.out.as_ref().map(|o| file_name(&o.path)).unwrap_or_default());
            self.failed = Some(format!("{name} refused a frame the other files took"));
        }
    }

    pub fn set_live(&mut self, live: std::sync::Arc<crate::live::Live>) {
        self.live = Some(live);
    }

    /// Change the camera overlay live (no-op without a webcam).
    pub fn set_pip(&mut self, pip: crate::compose::PipSpec) {
        if let Some(s) = self.sep.as_mut() {
            s.cam.mirror = pip.mirror;
        }
        if let Some(c) = self.compositor.as_mut() {
            c.set_pip(pip);
        }
    }

    /// Change the camera's software adjustments live: in the composed
    /// frame and the camera's own file alike.
    pub fn set_cam_adjust(&mut self, adjust: &crate::look::Adjust) {
        if let Some(c) = self.compositor.as_mut() {
            c.set_adjust(adjust);
        }
        if let Some(s) = self.sep.as_mut() {
            s.cam.render.set_adjust(adjust);
        }
    }

    /// Aspect ratio of the camera, once frames arrive.
    pub fn cam_aspect(&self) -> Option<f64> {
        self.compositor.as_ref().map(|c| c.cam_aspect())
    }

    /// Shift [system, mic] audio later by these seconds: the output device's
    /// latency for system audio (captured when mixed, heard later), plus
    /// any user sync offsets.
    pub fn set_audio_offsets(&mut self, offsets: [f64; 2]) {
        self.audio_offset = offsets;
    }

    /// Write at most `secs` of output (rounded to whole frames).
    pub fn limit_secs(&mut self, secs: Option<f64>) {
        self.limit = secs.map(|d| (d * self.fps as f64).round() as i64);
    }

    /// Seconds of output written so far (excludes paused time).
    pub fn output_secs(&self) -> f64 {
        self.out_slot as f64 / self.fps as f64
    }

    pub fn push_screen(&mut self, pts: CMTime, pb: CFRetained<CVPixelBuffer>) {
        self.stats.screen_frames_in += 1;
        if self.t0.is_none()
            && let Some(g) = &mut self.cam_gate
        {
            let now = secs(pts);
            if g.ready_at.is_none_or(|r| now < r) && now < g.give_up {
                // Kept: a still screen sends no more frames, so this one
                // starts the file when the camera is ready.
                g.pending = Some(SendBox(pb));
                return;
            }
            self.cam_gate = None;
        }
        let pts_s = secs(pts);
        let lat = secs(host_now()) - pts_s;
        self.stats.screen_latency_max = self.stats.screen_latency_max.max(lat);
        self.note_latency(0, lat, pts_s);
        self.stats.screen_latency_sum += lat;
        if self.t0.is_none() {
            let t0 = (pts_s * TIMESCALE as f64).round() as i64;
            self.t0 = Some(t0);
            self.open_cam_file();
            // Every file starts at the same instant.
            let mut mix = false;
            for o in self.outs() {
                unsafe { o.writer.startSessionAtSourceTime(CMTime::new(t0, TIMESCALE)) };
                mix |= o.mix_input.is_some();
            }
            if mix {
                let act = self.mix_sources;
                self.mixer = Some(Mixer::new(t0 as f64 / TIMESCALE as f64, act[0], act[1]));
            }
        }
        for (kind, sb) in std::mem::take(&mut self.preroll) {
            self.push_audio(kind, &sb.0);
        }
        let pb = match self.corner_fill.as_mut() {
            Some(f) => f.fill(&pb).unwrap_or(pb),
            None => pb,
        };
        self.screen_q.push_back((pts_s, SendBox(pb)));
        // Never hold more than a few ScreenCaptureKit surfaces (its queue
        // depth is 8).
        let due = self.due_time();
        self.screen_new |= Self::cap(&mut self.screen_q, &mut self.screen_last, QUEUE_MAX, due);
    }

    /// A camera frame captured at `pts`, with the black bars to crop off it.
    pub fn push_cam(&mut self, pts: CMTime, pb: CFRetained<CVPixelBuffer>, bars: Bars) {
        self.stats.cam_frames_in += 1;
        if self.sep.is_some() {
            self.cam_seen = Some((objc2_core_video::CVPixelBufferGetWidth(&pb), objc2_core_video::CVPixelBufferGetHeight(&pb), bars));
        }
        if let Some(g) = &mut self.cam_gate {
            let ready = *g.ready_at.get_or_insert(secs(pts) + g.settle);
            if secs(pts) >= ready.min(g.give_up)
                && let Some(screen) = g.pending.take()
            {
                // The waiting screen frame starts the file now.
                self.cam_gate = None;
                self.push_screen(pts, screen.0);
            }
        }
        let lat = secs(host_now()) - secs(pts);
        self.stats.cam_latency_max = self.stats.cam_latency_max.max(lat);
        self.note_latency(1, lat, secs(pts));
        self.stats.cam_latency_sum += lat;
        self.cam_q.push_back((secs(pts), (SendBox(pb), bars)));
        let due = self.due_time();
        Self::cap(&mut self.cam_q, &mut self.cam_last, QUEUE_MAX, due);
    }

    pub fn push_audio(&mut self, kind: AudioKind, sb: &CMSampleBuffer) {
        let Some(t0) = self.t0 else {
            // Keep it until the clock starts; the part after t0 is used.
            let sb = unsafe { CFRetained::retain(std::ptr::NonNull::from(sb)) };
            self.preroll.push_back((kind, SendBox(sb)));
            if self.preroll.len() > 400 {
                self.preroll.pop_front();
            }
            return;
        };
        let pts = unsafe { sb.presentation_time_stamp() };
        let i = (kind == AudioKind::Mic) as usize;
        let sent = secs(pts) + unsafe { sb.num_samples() } as f64 / crate::mixer::pcm_format(sb).map_or(48000.0, |f| f.mSampleRate);
        self.audio_seen[i] = Some(self.audio_seen[i].map_or(sent, |s| s.max(sent)));
        // When the sound was heard (see `set_audio_offsets`).
        let real_s = secs(pts);
        let pts_s = real_s + self.audio_offset[i];
        let mut decoded = crate::mixer::decode(sb);
        if let Some((_, _, frames)) = &decoded {
            let peak = frames.iter().fold(0f32, |m, f| m.max(f[0].abs()).max(f[1].abs()));
            self.levels[i] = self.levels[i].max(peak * self.meter_gain[i]);
        }
        let n = unsafe { sb.num_samples() } as usize;
        let rate = decoded.as_ref().map_or(48000.0, |d| d.1);
        // One gain curve for the whole buffer, used by the mix, the live
        // encode and this source's track alike.
        let env = self.faders[i].envelope(n, rate);
        if let (Some(env), Some((_, _, frames))) = (&env, &mut decoded) {
            for (f, g) in frames.iter_mut().zip(env) {
                f[0] *= g;
                f[1] *= g;
            }
        }
        if let (Some(l), Some((_, rate, frames))) = (&self.live, &decoded)
            && l.active()
        {
            l.audio(kind, pts_s, *rate, frames.clone());
        }
        // Cut the buffer at pause boundaries (sample-accurate: AVAssetWriter
        // lays audio buffers end to end, so a dropped or overlapping piece
        // would shift everything after it).
        let to_slot = |t: f64| (t * TIMESCALE as f64 - t0 as f64) / self.tps() as f64;
        let (a, b) = (to_slot(pts_s), to_slot(pts_s + n as f64 / rate));
        let Some((x, y, off)) = self.pauses.keep(a, b) else { return };
        // Nothing before the session start (slot 0).
        let x = x.max(0.0);
        if y <= x {
            return;
        }
        let slot_secs = 1.0 / self.fps as f64;
        let mut i0 = (((x - a) * slot_secs * rate).round() as usize).min(n);
        let mut i1 = (((y - a) * slot_secs * rate).round() as usize).min(n);
        if (x, y) == (a, b) {
            (i0, i1) = (0, n);
        }
        if i1 <= i0 {
            return;
        }
        let shift = off * self.tps();
        let out_s = pts_s + i0 as f64 / rate - shift as f64 / TIMESCALE as f64;
        let mut stem_frames = decoded.map(|(_, _, frames)| frames[i0.min(frames.len())..i1.min(frames.len())].to_vec());
        if let Some(m) = self.mixer.as_mut()
            && let Some(frames) = &stem_frames
        {
            m.push(kind, out_s, rate, frames.clone());
            self.drain_mix(false);
        }
        // This source's track, in every file that has one.
        let k = i;
        if !self.outs().any(|o| o.track(k).is_some()) {
            return;
        }
        let stem_frames = stem_frames.take();
        // The track gets the faded audio in the device's own format, or in
        // the first device's when another one took over.
        let (own, mut i0, mut i1, mut out_s, mut real_s, mut rate) = (sb, i0, i1, out_s, real_s, rate);
        let made;
        let format = crate::mixer::pcm_format(own);
        let first = *self.stem_format[i].get_or_insert_with(|| format.unwrap_or_else(crate::mixer::stereo_asbd));
        let sb = if let (Some(f), Some(frames)) = (format, stem_frames)
            && !crate::mixer::same_pcm(&f, &first)
        {
            let to = first.mSampleRate;
            let (at, frames) = if f.mSampleRate == to {
                (out_s, frames)
            } else {
                self.stem_resampler[i].get_or_insert_with(|| crate::mixer::Resampler::new(rate, to, out_s)).push(out_s, rate, frames)
            };
            let pts = unsafe { CMTime::with_seconds(at, 1_000_000_000) };
            let Some(b) = crate::mixer::pcm_in(&first, &frames, pts) else { return };
            (i0, i1, out_s, real_s, rate) = (0, frames.len(), at, at, to);
            made = b;
            &*made
        } else {
            self.stem_resampler[i] = None;
            match &env {
                Some(env) => match crate::mixer::scaled(own, env) {
                    Some(b) => {
                        made = b;
                        &*made
                    }
                    None => {
                        self.stats.audio_drops += 1;
                        return;
                    }
                },
                None => own,
            }
        };
        // AVAssetWriter lays audio buffers end to end whatever their
        // timestamps say, so keep the track on the capture clock here: fill
        // a gap (late start, dropped device buffer) with silence and trim
        // an overlap, both sample-accurate. Error stays under SNAP_SECS.
        let start = self.audio_next[i].unwrap_or(t0 as f64 / TIMESCALE as f64);
        let gap = out_s - start;
        let mut pad = 0usize;
        if gap > SNAP_SECS {
            pad = (gap * rate).round() as usize;
        } else if gap < -SNAP_SECS {
            i0 += (-gap * rate).round() as usize;
            if i0 >= i1 {
                return;
            }
        }
        let at = |t: f64| unsafe { CMTime::new((t * TIMESCALE as f64).round() as i64, TIMESCALE) };
        // Each buffer with the time the writer packs it at, whatever its
        // timestamp.
        let mut bufs = vec![];
        if pad > 0 {
            match silence_like(sb, pad, at(start)) {
                Some(b) => bufs.push((start, b)),
                None => {
                    self.stats.audio_drops += 1;
                    return;
                }
            }
            self.stats.audio_gaps_filled += 1;
        }
        let body_start = start + pad as f64 / rate;
        match retime(sb, i0, i1, ((real_s + i0 as f64 / rate - body_start) * TIMESCALE as f64).round() as i64) {
            Some(b) => bufs.push((body_start, b)),
            None => {
                self.stats.audio_drops += 1;
                return;
            }
        }
        self.audio_next[i] = Some(body_start + (i1 - i0) as f64 / rate);
        for (start, b) in bufs {
            if self.write_audio(k, &b, start, rate) {
                match kind {
                    AudioKind::System => self.stats.audio_sys_buffers += 1,
                    AudioKind::Mic => self.stats.audio_mic_buffers += 1,
                }
            } else {
                self.stats.audio_drops += 1;
                self.check_writer();
            }
        }
    }

    /// Append `b`, which starts at `start` on the output timeline, to track
    /// `k` of every file. At a split it is cut on the exact sample: the
    /// part that ended, the current one and the next each get their own
    /// stretch of it.
    fn write_audio(&mut self, k: usize, b: &CMSampleBuffer, start: f64, rate: f64) -> bool {
        let n = unsafe { b.num_samples() } as usize;
        let cut = |t: f64| (((t - start) * rate).round().max(0.0) as usize).min(n);
        let from = self.closing.as_ref().map_or(0, |c| cut(c.end as f64 / TIMESCALE as f64));
        let to = match &self.split {
            Some(s) if s.next.is_some() => cut(self.slot_ticks(s.at) as f64 / TIMESCALE as f64),
            _ => n,
        };
        let mut ok = true;
        let piece = |i0: usize, i1: usize| if (i0, i1) == (0, n) { None } else { Some(retime(b, i0, i1, 0)) };
        let mut write = |i0: usize, i1: usize, outs: &mut dyn Iterator<Item = &Out>| {
            if i1 <= i0 {
                return;
            }
            match piece(i0, i1) {
                None => outs.for_each(|o| ok &= append_audio(o, k, b)),
                Some(Some(p)) => outs.for_each(|o| ok &= append_audio(o, k, &p)),
                Some(None) => ok = false,
            }
        };
        if let Some(c) = &self.closing {
            write(0, from, &mut c.outs.iter());
        }
        write(from, to.max(from), &mut self.outs());
        if let Some(p) = self.split.as_ref().and_then(|s| s.next.as_ref()) {
            write(to.max(from), n, &mut p.outs());
        }
        if let Some(c) = &mut self.closing
            && from < n
        {
            c.past[k] = true;
        }
        ok
    }

    /// Give each source that has sent nothing for a while silence up to a
    /// second ago: its track, the mix and the streams stay whole while the
    /// screen capture restarts or a microphone is away.
    fn fill_silence(&mut self, until: f64) {
        for (i, kind) in [AudioKind::System, AudioKind::Mic].into_iter().enumerate() {
            if !self.mix_sources[i] {
                continue;
            }
            let start = self.t0.unwrap() as f64 / TIMESCALE as f64;
            let away = if self.stem_format[i].is_some() { AUDIO_AWAY_SECS } else { AUDIO_START_SECS };
            let from = self.audio_seen[i].unwrap_or(start);
            if until - from <= away {
                continue;
            }
            let format = self.stem_format[i].unwrap_or_else(crate::mixer::stereo_asbd);
            let mut t = from;
            while t < until - 1.0 - 1e-6 {
                let n = ((until - 1.0 - t).min(1.0) * format.mSampleRate).round() as usize;
                let pts = unsafe { CMTime::with_seconds(t, 1_000_000_000) };
                let Some(b) = crate::mixer::pcm_in(&format, &vec![[0.0; 2]; n], pts) else { break };
                self.push_audio(kind, &b);
                t += n as f64 / format.mSampleRate;
                self.stats.silence_secs += n as f64 / format.mSampleRate;
            }
        }
    }

    /// Open the next part's files ahead of time, and finish the last part
    /// once its audio is in.
    fn tend_parts(&mut self, now: f64) {
        if let Some(c) = &self.closing {
            let tracks = |k: usize| c.outs.iter().any(|o| o.track(k).is_some());
            if (0..3).all(|k| c.past[k] || !tracks(k)) || now - c.since > AUDIO_TAIL_SECS {
                let c = self.closing.take().unwrap();
                self.finishing.extend(c.outs.into_iter().map(|o| finalize(o, c.end)));
            }
        }
        // Let go of finished files that are fine; `finish` reports the rest.
        self.finishing.retain(|(o, _)| unsafe { o.writer.status() } != AVAssetWriterStatus::Completed);
        let [sys, mic] = self.mix_sources;
        let (fps, slot, t0) = (self.fps, self.out_slot, self.t0.unwrap());
        let tps = self.tps();
        let (composed, cam) = (self.out.is_some(), self.sep.as_ref().map(|s| s.cam.spec.clone()));
        let Some(s) = &mut self.split else { return };
        if s.next.is_some() {
            return;
        }
        match s.opening.as_ref().map(|rx| rx.try_recv()) {
            None if slot >= s.at - OPEN_AHEAD_SECS * fps => {
                let (tx, rx) = mpsc::channel();
                let (base, spec, layout) = (crate::separate::part(&s.base, s.number + 1), s.spec.clone(), s.layout);
                let open = move || -> Result<Part> {
                    let out = if composed { Some(open_output(&base, &spec, sys, mic, layout)?) } else { None };
                    let sep = match cam {
                        Some(cam) => {
                            let [screen_path, cam_path] = crate::separate::paths(&base);
                            Some((open_output(&screen_path, &spec, sys, mic, layout)?, open_output(&cam_path, &cam, sys, mic, AudioLayout::Mix)?))
                        }
                        None => None,
                    };
                    Ok(Part { out, sep })
                };
                std::thread::spawn(move || {
                    let _ = tx.send(objc2::rc::autoreleasepool(|_| open()).map(SendBox));
                });
                s.opening = Some(rx);
            }
            Some(Ok(Ok(part))) => {
                s.opening = None;
                // Audio runs ahead of the video, so the change is at least a
                // second away.
                s.at = s.at.max(slot + fps);
                for o in part.0.outs() {
                    unsafe { o.writer.startSessionAtSourceTime(CMTime::new(t0 + s.at * tps, TIMESCALE)) };
                }
                s.next = Some(part.0);
            }
            Some(Ok(Err(e))) => {
                // The current file goes on; the next split tries again.
                eprintln!("rec: could not start part {}: {e:#}; staying in the same file", s.number + 1);
                s.opening = None;
                s.at = slot + s.every;
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => s.opening = None,
            _ => {}
        }
    }

    /// The video has reached the next part: it goes there from this slot on.
    fn change_part(&mut self, now: f64) {
        let Some(s) = &mut self.split else { return };
        if self.out_slot < s.at {
            return;
        }
        let Some(part) = s.next.take() else { return };
        s.number += 1;
        let at = s.at;
        s.at += s.every;
        self.files.extend(part.outs().map(|o| o.path.clone()));
        let end = self.slot_ticks(at);
        let mut outs: Vec<Out> = std::mem::replace(&mut self.out, part.out).into_iter().collect();
        if let (Some(sep), Some((screen, cam))) = (&mut self.sep, part.sep) {
            outs.push(std::mem::replace(&mut sep.screen, screen));
            outs.extend(sep.cam.out.replace(cam));
        }
        // Parts are at least a second long, so an earlier one still waiting
        // for audio has waited long enough.
        if let Some(c) = self.closing.take() {
            self.finishing.extend(c.outs.into_iter().map(|o| finalize(o, c.end)));
        }
        self.closing = Some(Closing { outs, end, past: [false; 3], since: now });
    }

    fn drain_mix(&mut self, flush: bool) {
        if !self.outs().any(|o| o.mix_input.is_some()) {
            return;
        }
        let Some(m) = self.mixer.as_mut() else { return };
        let mut bufs = vec![];
        while let Some(buf) = m.pull(flush) {
            bufs.push(buf);
        }
        self.stats.audio_clipped_samples = m.clipped;
        for buf in bufs {
            let start = secs(unsafe { buf.presentation_time_stamp() });
            if self.write_audio(2, &buf, start, crate::mixer::RATE) {
                self.stats.audio_mix_buffers += 1;
            } else {
                self.stats.audio_drops += 1;
            }
        }
        self.check_writer();
    }

    /// Latest capture time the next slot to be emitted may show.
    fn due_time(&self) -> f64 {
        match self.t0 {
            Some(_) => self.slot_ticks(self.next_slot) as f64 / TIMESCALE as f64 + 0.5 / self.fps as f64,
            None => f64::INFINITY,
        }
    }

    /// Bound a frame queue. Frames that are due by the next slot go first:
    /// the newest of them is the current one. If the queue is still too long,
    /// emission runs further behind than it can hold. It is then thinned out
    /// where frames lie closest together, so the picture goes on at a lower
    /// frame rate. (Dropping the oldest would drop every frame just before
    /// its time, and the picture would stand still.) No frame is ever shown
    /// before its time. Returns whether the current frame changed.
    fn cap<T>(q: &mut VecDeque<(f64, T)>, last: &mut Option<T>, max: usize, due: f64) -> bool {
        let mut changed = false;
        while q.len() > max {
            if q[0].0 <= due || last.is_none() {
                *last = q.pop_front().map(|x| x.1);
                changed = true;
                continue;
            }
            // Never the first, which is shown next, nor the newest, which the
            // ones that follow are measured from.
            let gap = |i: usize| q[i + 1].0 - q[i - 1].0;
            let i = (1..q.len() - 1).min_by(|&a, &b| gap(a).total_cmp(&gap(b))).unwrap_or(0);
            q.remove(i);
        }
        changed
    }

    /// Pick the newest queued frame captured at or before `t`.
    fn pick<T>(q: &mut VecDeque<(f64, T)>, last: &mut Option<T>, t: f64) {
        while let Some((pts, _)) = q.front() {
            if *pts <= t {
                *last = q.pop_front().map(|x| x.1);
            } else {
                break;
            }
        }
    }

    fn new_output_buffer(&self) -> Option<CFRetained<CVPixelBuffer>> {
        let mut buf = std::ptr::null_mut();
        unsafe {
            match (&self.out, &self.own_pool) {
                (Some(o), _) => {
                    let pool = o.adaptor.pixelBufferPool()?;
                    CVPixelBufferPool::create_pixel_buffer(None, &pool, std::ptr::NonNull::from(&mut buf));
                }
                (None, Some(pool)) => {
                    CVPixelBufferPool::create_pixel_buffer(None, pool, std::ptr::NonNull::from(&mut buf));
                }
                (None, None) => return None,
            }
            std::ptr::NonNull::new(buf).map(|b| CFRetained::from_raw(b))
        }
    }

    /// Emit every grid slot whose time is at or before `until` (host seconds).
    // `compositor.unwrap()` follows an `is_some` check because the output
    // buffer must be taken (borrowing self) before the compositor is borrowed.
    #[allow(clippy::unnecessary_unwrap)]
    pub fn emit_until(&mut self, until: f64) {
        if self.t0.is_none() || self.failed.is_some() {
            return;
        }
        self.fill_silence(until);
        self.tend_parts(until);
        let half = 0.5 / self.fps as f64;
        loop {
            let slot = self.next_slot;
            let slot_t = self.slot_ticks(slot) as f64 / TIMESCALE as f64;
            if slot_t > until {
                break;
            }
            // Only for a frame that will be written: the last one may be the
            // last of its part.
            if self.pauses.offset_at(slot as f64).is_some() && self.limit.is_none_or(|l| self.out_slot < l) {
                self.change_part(until);
            }
            // Encoder busy (e.g. a GPU load spike): retry this slot later
            // unless it is already too far behind.
            if self.pauses.offset_at(slot as f64).is_some() && !self.video_ready() && slot_t > until - MAX_BACKLOG_SECS {
                self.stats.video_retries += 1;
                break;
            }
            let before = self.screen_q.len();
            Self::pick(&mut self.screen_q, &mut self.screen_last, slot_t + half);
            // A full queue may have moved on to a new frame already.
            let fresh = std::mem::take(&mut self.screen_new) | (self.screen_q.len() != before);
            Self::pick(&mut self.cam_q, &mut self.cam_last, slot_t + half);
            self.next_slot += 1;
            let write = self.pauses.offset_at(slot as f64).is_some() && self.limit.is_none_or(|l| self.out_slot < l);
            if !write {
                self.stats.paused_slots += 1;
            }
            let want_preview = self.preview.is_some() && slot_t - self.last_preview >= 1.0 / 30.0;
            // The replay buffer and streams get every frame, paused or not.
            let want_live = self.live.as_ref().is_some_and(|l| l.active());
            if !write && !want_preview && !want_live {
                continue;
            }
            let mut write = write;
            let mut screen = self.screen_last.as_ref().map(|s| s.0.clone());
            // A native-size capture going through the compositor: scale it
            // first (the compositor then draws it 1:1).
            if let (Some(sc), Some(pool), Some(src)) = (self.scaler.as_mut(), &self.scaled_pool, screen.as_deref())
                && sc.needed(src)
            {
                let mut buf = std::ptr::null_mut();
                unsafe { CVPixelBufferPool::create_pixel_buffer(None, pool, std::ptr::NonNull::from(&mut buf)) };
                if let Some(b) = std::ptr::NonNull::new(buf) {
                    let b: CFRetained<CVPixelBuffer> = unsafe { CFRetained::from_raw(b) };
                    if sc.scale(src, &b) {
                        screen = Some(b);
                    }
                }
            }
            if screen.is_none() && self.scene != Scene::Cam && self.card.is_none() {
                continue;
            }
            // A slot one file can't take is dropped from all of them, so
            // they keep the same frames.
            if write && !self.video_ready() {
                self.stats.video_drops += 1;
                self.out_slot += 1;
                self.check_writer();
                write = false;
                if !want_preview && !want_live {
                    continue;
                }
            }
            // With separate files, their frames are ready before any file
            // takes the slot, so the slot goes to all of them or to none.
            let cam_frame = if write && self.sep.is_some() {
                let f = if screen.is_some() { self.separate_cam_frame() } else { None };
                if f.is_none() {
                    self.stats.video_drops += 1;
                    self.out_slot += 1;
                    write = false;
                    if !want_preview && !want_live {
                        continue;
                    }
                }
                f
            } else {
                None
            };
            // The scene, composed: for the composed file, the preview and the
            // live encode (only for those two with separate files alone).
            let compose = self.out.is_some() || self.sep.is_none() || want_preview || want_live;
            let covered = self.card.is_some() && compose;
            let card = match &self.card {
                Some(c) if compose => self.card_painter.get_or_insert_default().frame(c, slot_t, self.out_spec),
                _ => None,
            };
            let frame: Option<CFRetained<CVPixelBuffer>> = if !compose {
                None
            } else if covered {
                // Without a card to show, nothing: never what it covers.
                card
            } else if self.compositor.is_some() {
                let Some(buf) = self.new_output_buffer() else {
                    if write {
                        self.stats.video_drops += 1;
                        self.out_slot += 1;
                    }
                    continue;
                };
                let cam = self.cam_last.as_ref().map(|(b, bars)| (b.0.clone(), *bars));
                let scene = self.scene;
                let cam = cam.as_ref().map(|(b, bars)| (&**b, *bars));
                self.compositor.as_mut().unwrap().render(scene, screen.as_deref(), cam, &buf);
                Some(buf)
            } else if self.scaled_pool.is_none()
                && let Some(sc) = &self.scaler
                && sc.needed(screen.as_deref().unwrap())
            {
                let Some(buf) = self.new_output_buffer() else {
                    if write {
                        self.stats.video_drops += 1;
                        self.out_slot += 1;
                    }
                    continue;
                };
                self.scaler.as_mut().unwrap().scale(screen.as_deref().unwrap(), &buf);
                Some(buf)
            } else {
                screen.clone()
            };
            if write {
                let pts = unsafe { CMTime::new(self.slot_ticks(self.out_slot), TIMESCALE) };
                self.out_slot += 1;
                let mut composed = None;
                if let (Some(o), Some(frame)) = (&self.out, &frame) {
                    let ok = unsafe { o.adaptor.appendPixelBuffer_withPresentationTime(frame, pts) };
                    if ok {
                        self.stats.video_frames_out += 1;
                        if !fresh {
                            self.stats.video_dups += 1;
                        }
                    } else {
                        self.stats.video_drops += 1;
                        self.check_writer();
                    }
                    composed = Some(ok);
                } else if self.sep.is_none() {
                    self.stats.video_frames_out += 1;
                }
                if let (Some(screen), Some(cam)) = (screen.as_deref(), cam_frame.as_deref()) {
                    self.write_separate_frame(screen, cam, pts, fresh, composed);
                }
            }
            if want_live && let (Some(l), Some(frame)) = (&self.live, &frame) {
                l.video(frame, slot_t, self.fps as u32);
            }
            if want_preview && let (Some(p), Some(frame)) = (&self.preview, frame) {
                self.last_preview = slot_t;
                p(frame);
            }
        }
    }

    fn check_writer(&mut self) {
        if self.failed.is_some() {
            return;
        }
        let several = self.outs().count() > 1;
        let failed = self.outs().find(|o| unsafe { o.writer.status() } == AVAssetWriterStatus::Failed);
        if let Some(o) = failed {
            let e = err_text(&o.writer);
            self.failed = Some(if several { format!("{}: {e}", file_name(&o.path)) } else { e });
        }
    }

    /// Flush video up to `end` (host seconds), trim all tracks there, and
    /// finalize the file. Blocks until the movie is written. Preview-only
    /// sessions just return their stats.
    pub fn finish(mut self, end: f64) -> Result<Stats> {
        if self.outs().next().is_none() {
            return Ok(self.stats.clone());
        }
        if self.t0.is_none() {
            for o in self.outs() {
                unsafe { o.writer.cancelWriting() };
            }
            bail!("no screen frames were captured, nothing written");
        }
        self.preview = None;
        self.emit_until(end);
        self.drain_mix(true);
        // Every file ends on the same frame. They are finalized together.
        let end_t = self.slot_ticks(self.out_slot);
        // A part that was opened for later has nothing in it.
        if let Some(s) = self.split.take() {
            let unused = s.next.or_else(|| s.opening.and_then(|rx| rx.recv().ok()).and_then(|r| r.ok()).map(|p| p.0));
            for o in unused.into_iter().flat_map(Part::into_outs) {
                unsafe { o.writer.cancelWriting() };
                let _ = std::fs::remove_file(&o.path);
            }
        }
        if let Some(c) = self.closing.take() {
            self.finishing.extend(c.outs.into_iter().map(|o| finalize(o, c.end)));
        }
        let mut pending = std::mem::take(&mut self.finishing);
        let sep = self.sep.take().into_iter().flat_map(|s| [Some(s.screen), s.cam.out]).flatten();
        pending.extend(self.out.take().into_iter().chain(sep).map(|o| finalize(o, end_t)));
        self.stats.files = std::mem::take(&mut self.files);
        let failures: Vec<String> = pending.into_iter().filter_map(|f| wait_finalized(f).err()).collect();
        if !failures.is_empty() {
            bail!("writing failed: {}", failures.join("; "));
        }
        // A failure that left the files that opened intact (the camera's
        // file couldn't open, a file refused a frame): they are finished
        // and kept, and the recording still reports the failure.
        if let Some(e) = self.failed.take() {
            bail!("{e} (the other files were saved)");
        }
        Ok(self.stats.clone())
    }
}

fn open_output(path: &Path, v: &VideoSpec, system_audio: bool, mic: bool, layout: AudioLayout) -> Result<Out> {
    if path.exists() {
        bail!("{} already exists", path.display());
    }
    let abs = std::path::absolute(path)?;
    let file_type = match path.extension().and_then(|e| e.to_str()) {
        Some("mp4") | Some("m4v") => unsafe { AVFileTypeMPEG4 }.unwrap(),
        _ => unsafe { AVFileTypeQuickTimeMovie }.unwrap(),
    };
    unsafe {
        let url = NSURL::fileURLWithPath(&ns(abs.to_str().context("non-UTF8 path")?));
        let writer = AVAssetWriter::initWithURL_fileType_error(AVAssetWriter::alloc(), &url, file_type)
            .map_err(|e| anyhow!("AVAssetWriter: {}", e.localizedDescription()))?;
        // Fragmented writing: a crash or power loss leaves a playable file
        // up to the last fragment (at most 2 s, one keyframe interval, old).
        writer.setMovieFragmentInterval(CMTime::new(2 * TIMESCALE as i64, TIMESCALE));

        let video = AVAssetWriterInput::initWithMediaType_outputSettings(
            AVAssetWriterInput::alloc(),
            AVMediaTypeVideo.unwrap(),
            Some(&video_settings(v)),
        );
        video.setExpectsMediaDataInRealTime(true);
        video.setMediaTimeScale(TIMESCALE);
        let attrs = dict(vec![
            (cf_ns(kCVPixelBufferPixelFormatTypeKey), num_i(v.pixel_format as i64)),
            (cf_ns(kCVPixelBufferWidthKey), num_i(v.width as i64)),
            (cf_ns(kCVPixelBufferHeightKey), num_i(v.height as i64)),
            (cf_ns(kCVPixelBufferIOSurfacePropertiesKey), obj(&*dict(vec![]))),
        ]);
        let adaptor = AVAssetWriterInputPixelBufferAdaptor::initWithAssetWriterInput_sourcePixelBufferAttributes(
            AVAssetWriterInputPixelBufferAdaptor::alloc(),
            &video,
            Some(&attrs),
        );
        if !writer.canAddInput(&video) {
            bail!("cannot add video input (unsupported codec/size {}x{}?)", v.width, v.height);
        }
        writer.addInput(&video);

        let media_audio = AVMediaTypeAudio.unwrap();
        let mk_audio = |ch: i64, br: i64| -> Result<Retained<AVAssetWriterInput>> {
            let a = AVAssetWriterInput::initWithMediaType_outputSettings(
                AVAssetWriterInput::alloc(),
                media_audio,
                Some(&audio_settings(ch, br)),
            );
            a.setExpectsMediaDataInRealTime(true);
            if !writer.canAddInput(&a) {
                bail!("cannot add audio input");
            }
            writer.addInput(&a);
            Ok(a)
        };
        // Track order (documented in README): mix, system, mic.
        let both = system_audio && mic;
        let want_mix = both && layout != AudioLayout::Stems;
        let want_stems = !both || layout != AudioLayout::Mix;
        let mix_input = if want_mix { Some(mk_audio(2, 256_000)?) } else { None };
        let sys = if system_audio && want_stems { Some(mk_audio(2, 256_000)?) } else { None };
        let mic = if mic && want_stems { Some(mk_audio(1, 192_000)?) } else { None };
        if let (Some(mixi), true) = (&mix_input, want_stems) {
            // One alternate group, mix as default: QuickTime/AVPlayer play
            // only the mix; editors still see every track.
            let mut members: Vec<&AVAssetWriterInput> = vec![mixi];
            members.extend(sys.as_deref());
            members.extend(mic.as_deref());
            let arr = objc2_foundation::NSArray::from_slice(&members);
            let group =
                AVAssetWriterInputGroup::initWithInputs_defaultInput(AVAssetWriterInputGroup::alloc(), &arr, Some(mixi));
            if writer.canAddInputGroup(&group) {
                writer.addInputGroup(&group);
            } else {
                bail!("cannot add audio track group");
            }
        }
        if !writer.startWriting() {
            bail!("startWriting failed: {}", err_text(&writer));
        }
        Ok(Out { path: path.to_path_buf(), writer, video, adaptor, sys, mic, mix_input, owed: Default::default() })
    }
}

/// `frames` of silence in the same format as `like`, starting at `pts`.
fn silence_like(like: &CMSampleBuffer, frames: usize, pts: CMTime) -> Option<CFRetained<CMSampleBuffer>> {
    use objc2_core_media::*;
    unsafe {
        let fmt = like.format_description()?;
        let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(&fmt).as_ref()?;
        let non_inter = asbd.mFormatFlags & objc2_core_audio_types::kAudioFormatFlagIsNonInterleaved != 0;
        let per_frame = asbd.mBytesPerFrame as usize * if non_inter { asbd.mChannelsPerFrame as usize } else { 1 };
        let bytes = frames * per_frame;
        if bytes == 0 {
            return None;
        }
        let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
        if CMBlockBuffer::create_with_memory_block(
            None,
            std::ptr::null_mut(),
            bytes,
            None,
            std::ptr::null(),
            0,
            bytes,
            kCMBlockBufferAssureMemoryNowFlag,
            std::ptr::NonNull::from(&mut block),
        ) != 0
        {
            return None;
        }
        let block = CFRetained::from_raw(std::ptr::NonNull::new(block)?);
        CMBlockBuffer::fill_data_bytes(0, &block, 0, bytes);
        let mut out: *mut CMSampleBuffer = std::ptr::null_mut();
        let fd: &CMAudioFormatDescription = &*(&*fmt as *const CMFormatDescription as *const CMAudioFormatDescription);
        if CMAudioSampleBufferCreateReadyWithPacketDescriptions(
            None,
            &block,
            fd,
            frames as isize,
            pts,
            std::ptr::null(),
            std::ptr::NonNull::from(&mut out),
        ) != 0
        {
            return None;
        }
        std::ptr::NonNull::new(out).map(|b| CFRetained::from_raw(b))
    }
}

/// Copy of a sample buffer with timestamps moved `shift` ticks
/// (1/TIMESCALE s) earlier.
pub fn shifted(sb: &CMSampleBuffer, shift: i64) -> Option<CFRetained<CMSampleBuffer>> {
    let n = unsafe { sb.num_samples() } as usize;
    retime(sb, 0, n, shift)
}

/// Copy samples `[i0, i1)` of an audio buffer with timestamps moved `shift`
/// ticks earlier.
fn retime(sb: &CMSampleBuffer, i0: usize, i1: usize, shift: i64) -> Option<CFRetained<CMSampleBuffer>> {
    unsafe {
        let part;
        let sb = if (i0, i1) == (0, sb.num_samples() as usize) {
            sb
        } else {
            let mut out: *mut CMSampleBuffer = std::ptr::null_mut();
            let range = objc2_core_foundation::CFRange { location: i0 as _, length: (i1 - i0) as _ };
            if CMSampleBuffer::copy_sample_buffer_for_range(None, sb, range, std::ptr::NonNull::from(&mut out)) != 0 {
                return None;
            }
            part = CFRetained::from_raw(std::ptr::NonNull::new(out)?);
            &*part
        };
        let pts = sb.presentation_time_stamp().subtract(CMTime::new(shift, TIMESCALE));
        let n = sb.num_samples().max(1);
        let dur = sb.duration();
        let per = CMTime::new(dur.value / n as i64, dur.timescale);
        let timing = objc2_core_media::CMSampleTimingInfo {
            duration: per,
            presentationTimeStamp: pts,
            decodeTimeStamp: objc2_core_media::kCMTimeInvalid,
        };
        let mut out: *mut CMSampleBuffer = std::ptr::null_mut();
        if CMSampleBuffer::create_copy_with_new_timing(None, sb, 1, &timing, std::ptr::NonNull::from(&mut out)) != 0 {
            return None;
        }
        std::ptr::NonNull::new(out).map(|b| CFRetained::from_raw(b))
    }
}

fn err_text(w: &AVAssetWriter) -> String {
    unsafe {
        w.error()
            .map(|e| {
                let mut s = e.localizedDescription().to_string();
                if let Some(r) = e.localizedFailureReason() {
                    s.push_str(&format!(" ({r})"));
                }
                s.push_str(&format!(" [{} {}]", e.domain(), e.code()));
                s
            })
            .unwrap_or_else(|| "unknown error".into())
    }
}

#[cfg(test)]
mod tests {
    /// Color levels through the encoder for BGRA frames untagged, tagged
    /// sRGB (the encoder converts those to the BT.709 curve: darker
    /// midtones) and BT.709 (a camera's tags). PROBE_CAM=1 sends them
    /// through the compositor as the camera first, PROBE_SCREEN=1 as the
    /// screen. Run with --ignored --nocapture; prints decoded levels.
    #[test]
    #[ignore]
    fn bgra_encode_levels() {
        use objc2_core_video::*;
        let vals = [32u8, 64, 128, 192, 235];
        let dir = std::env::temp_dir();
        unsafe {
            for (name, tag) in [
                ("untagged", None),
                ("sRGB", Some((kCVImageBufferColorPrimaries_ITU_R_709_2, kCVImageBufferTransferFunction_sRGB))),
                ("709", Some((kCVImageBufferColorPrimaries_ITU_R_709_2, kCVImageBufferTransferFunction_ITU_R_709_2))),
            ] {
                let path = dir.join(format!("rec-probe-{name}.mov"));
                let _ = std::fs::remove_file(&path);
                let spec = super::VideoSpec { width: 320, height: 64, fps: 30, codec: crate::writer::Codec::H264, bitrate: 20_000_000, pixel_format: crate::util::PIX_BGRA };
                let o = super::open_output(&path, &spec, false, false, super::AudioLayout::Both).unwrap();
                o.writer.startSessionAtSourceTime(objc2_core_media::CMTime::new(0, 30));
                let src = crate::compose::color_probe::stripes(320, 64, &vals, tag);
                // Through the compositor as the camera (full frame) or as is.
                let f = if std::env::var_os("PROBE_CAM").is_some() {
                    let out = crate::compose::color_probe::stripes(320, 64, &[0], None);
                    let pip = crate::compose::PipSpec { mirror: false, ..Default::default() };
                    let cam = Some((&*src, super::Bars::NONE));
                    crate::compose::Compositor::new(320, 64, pip).render(crate::compose::Scene::Cam, None, cam, &out);
                    let tf = out.attachment(kCVImageBufferTransferFunctionKey, std::ptr::null_mut());
                    println!("compositor output transfer tag: {:?}", tf);
                    out
                } else if std::env::var_os("PROBE_SCREEN").is_some() {
                    let out = crate::compose::color_probe::stripes(320, 64, &[0], None);
                    crate::compose::Compositor::new(320, 64, Default::default()).render(crate::compose::Scene::Screen, Some(&src), None, &out);
                    out
                } else {
                    src
                };
                for i in 0..10 {
                    while !o.video.isReadyForMoreMediaData() {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    assert!(o.adaptor.appendPixelBuffer_withPresentationTime(&f, objc2_core_media::CMTime::new(i, 30)));
                }
                o.video.markAsFinished();
                let (tx, rx) = std::sync::mpsc::channel();
                let block = block2::RcBlock::new(move || { let _ = tx.send(()); });
                o.writer.finishWritingWithCompletionHandler(&block);
                rx.recv().unwrap();
                let out = std::process::Command::new("ffmpeg")
                    .args(["-v", "error", "-i"]).arg(&path)
                    .args(["-frames:v", "1", "-vf", "extractplanes=y", "-f", "rawvideo", "-"])
                    .output().unwrap().stdout;
                let ys: Vec<u8> = (0..vals.len()).map(|i| out[32 * 320 + i * 64 + 32]).collect();
                println!("{name}: rgb {vals:?} -> Y {ys:?} (full-range equivalent of BT.709 limited: {:?})",
                    vals.iter().map(|&v| 16 + (v as u32 * 219 + 127) / 255).collect::<Vec<_>>());
            }
        }
    }

    use super::Pauses;

    #[test]
    fn no_pauses_means_no_offset() {
        let p = Pauses::default();
        assert_eq!(p.offset_at(0.0), Some(0));
        assert_eq!(p.offset_at(1e6), Some(0));
        assert!(!p.is_paused());
    }

    #[test]
    fn pause_drops_span_and_shifts_later_captures() {
        let mut p = Pauses::default();
        assert!(p.pause(100));
        assert!(!p.pause(120), "double pause is a no-op");
        assert!(p.is_paused());
        assert_eq!(p.offset_at(99.9), Some(0));
        assert_eq!(p.offset_at(100.0), None);
        assert_eq!(p.offset_at(5000.0), None, "open span drops everything after it");
        assert!(p.resume(160));
        assert_eq!(p.offset_at(159.5), None);
        assert_eq!(p.offset_at(160.0), Some(60));
        assert_eq!(p.total(), 60);
        assert!(p.pause(200));
        assert!(p.resume(230));
        assert_eq!(p.offset_at(180.0), Some(60));
        assert_eq!(p.offset_at(231.0), Some(90));
        assert_eq!(p.total(), 90);
    }

    #[test]
    fn output_slots_stay_contiguous_across_pauses() {
        let mut p = Pauses::default();
        p.pause(10);
        p.resume(25);
        p.pause(30);
        p.resume(31);
        let out: Vec<i64> = (0..40).filter_map(|s| p.offset_at(s as f64).map(|o| s - o)).collect();
        assert_eq!(out, (0..out.len() as i64).collect::<Vec<_>>());
        assert_eq!(out.len(), 40 - 15 - 1);
    }

    #[test]
    fn keep_cuts_captures_at_pause_boundaries() {
        let mut p = Pauses::default();
        assert_eq!(p.keep(1.0, 2.0), Some((1.0, 2.0, 0)));
        p.pause(10);
        assert_eq!(p.keep(9.4, 10.6), Some((9.4, 10.0, 0)), "tail inside the pause is cut");
        assert_eq!(p.keep(10.0, 11.0), None);
        p.resume(20);
        assert_eq!(p.keep(19.5, 20.7), Some((20.0, 20.7, 10)), "head inside the pause is cut");
        assert_eq!(p.keep(30.0, 31.0), Some((30.0, 31.0, 10)));
        // A capture spanning a whole pause keeps its longer side.
        assert_eq!(p.keep(9.0, 20.5), Some((9.0, 10.0, 0)));
    }

    /// Overflowing the frame queue while emission runs behind must never
    /// make a frame from the future the current one (shown early).
    #[test]
    fn queue_cap_never_shows_future_frames() {
        use super::{Pb, Sink};
        use objc2_core_foundation::CFRetained;
        let pool = crate::util::make_pool(16, 16, crate::util::PIX_BGRA);
        let mut q: std::collections::VecDeque<(f64, Pb)> = Default::default();
        let mut last: Option<Pb> = None;
        let mut ids = std::collections::HashMap::new();
        for i in 0..12 {
            let mut buf = std::ptr::null_mut();
            unsafe { objc2_core_video::CVPixelBufferPool::create_pixel_buffer(None, &pool, std::ptr::NonNull::from(&mut buf)) };
            let pb: CFRetained<objc2_core_video::CVPixelBuffer> = unsafe { CFRetained::from_raw(std::ptr::NonNull::new(buf).unwrap()) };
            ids.insert(CFRetained::as_ptr(&pb).as_ptr() as usize, i);
            q.push_back((i as f64, crate::util::SendBox(pb)));
            // Emission is at frame 2: nothing newer than 2.5 may become current.
            Sink::cap(&mut q, &mut last, 4, 2.5);
        }
        let cur = ids[&(CFRetained::as_ptr(&last.as_ref().unwrap().0).as_ptr() as usize)];
        assert_eq!(cur, 2, "current frame stays due, later ones are skipped");
        assert_eq!(q.len(), 4);
    }

    /// Show `n` frames of a 60 fps source while emission runs `lag` seconds
    /// behind it, as it does for seconds after one late frame. Returns the
    /// longest run of slots that showed the same picture, and how many
    /// pictures were shown.
    fn shown_behind(lag: f64, n: i64) -> (usize, usize) {
        use super::*;
        let v = VideoSpec { width: 64, height: 36, fps: 60, codec: Codec::H264, bitrate: 1_000_000, pixel_format: crate::util::PIX_BGRA };
        let seen = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
        let to = seen.clone();
        // The preview gets every other slot, which is enough to see it move.
        let show: PreviewFn = std::sync::Arc::new(move |b| to.lock().unwrap().push(CFRetained::as_ptr(&b).as_ptr() as usize));
        let vols = [Volume { db: 0.0, muted: false }; 2];
        let mut s = Sink::new(None, &v, false, false, AudioLayout::Both, vols, None, Scene::Screen, Some(show)).unwrap();
        // Kept, so that no buffer is used twice.
        let frames: Vec<_> = (0..n).map(|_| frame(64, 36)).collect();
        for (i, f) in frames.iter().enumerate() {
            s.push_screen(unsafe { CMTime::new(1000 * 60 + i as i64, 60) }, f.clone());
            s.emit_until(1000.0 + i as f64 / 60.0 - lag);
        }
        let seen = seen.lock().unwrap();
        let mut pictures = seen.clone();
        pictures.sort();
        pictures.dedup();
        (seen.chunk_by(|a, b| a == b).map(<[usize]>::len).max().unwrap() * 2, pictures.len())
    }

    /// One frame that arrives 200 ms late makes emission wait that long for a
    /// few seconds. The queue is shorter than that, and the picture used to
    /// stand still meanwhile.
    #[test]
    fn the_picture_keeps_moving_far_behind() {
        for lag in [0.05, 0.1, 0.125, 0.16, 0.225, 0.3] {
            let (still, pictures) = shown_behind(lag, 240);
            println!("{lag} s behind: {pictures} pictures in 4 s, each for at most {still} frames");
            assert!(still <= 6, "{lag} s behind, the picture stood still for {still} frames ({pictures} pictures in 4 s)");
        }
    }

    /// A BGRA test frame.
    fn frame(w: usize, h: usize) -> objc2_core_foundation::CFRetained<objc2_core_video::CVPixelBuffer> {
        let pool = crate::util::make_pool(w, h, crate::util::PIX_BGRA);
        let mut buf = std::ptr::null_mut();
        unsafe { objc2_core_video::CVPixelBufferPool::create_pixel_buffer(None, &pool, std::ptr::NonNull::from(&mut buf)) };
        unsafe { objc2_core_foundation::CFRetained::from_raw(std::ptr::NonNull::new(buf).unwrap()) }
    }

    /// Separate files on a 64x36 composited session, writing to `screen`
    /// and `cam`, fed screen and camera frames for `dur` seconds from
    /// t = 1000 s.
    fn separate_take(screen: &std::path::Path, cam: &std::path::Path, dur: f64) -> anyhow::Result<super::Stats> {
        use super::*;
        let v = VideoSpec { width: 64, height: 36, fps: 30, codec: Codec::H264, bitrate: 1_000_000, pixel_format: crate::util::PIX_BGRA };
        let comp = crate::compose::Compositor::new(64, 36, Default::default());
        let vols = [Volume { db: 0.0, muted: false }; 2];
        let mut s = Sink::new(None, &v, false, false, AudioLayout::Both, vols, Some(comp), Scene::ScreenCam, None)?;
        s.write_separate(screen, cam, &v, AudioLayout::Both, false)?;
        let n = (dur * 30.0) as i64;
        for i in 0..n {
            let t = unsafe { CMTime::new(1000 * 30 + i, 30) };
            s.push_cam(t, frame(64, 36), crate::bars::Bars::NONE);
            s.push_screen(t, frame(64, 36));
            // The encoders run in real time and the frames come much faster:
            // give them a moment to take each slot, as the pacer would.
            for _ in 0..500 {
                s.emit_until(1000.0 + i as f64 / 30.0);
                if s.next_slot > i || s.failed.is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        // Just before the next slot, so `dur` covers exactly n slots.
        s.finish(1000.0 + dur - 0.01)
    }

    /// A recording with system audio and a mic, fed `len` seconds from
    /// t = 1000 s; `each` runs before every frame.
    fn long_take(path: &std::path::Path, len: i64, split: Option<f64>, limit: Option<f64>, mut mic: impl FnMut(f64) -> Option<bool>) -> super::Stats {
        use super::*;
        let v = VideoSpec { width: 64, height: 36, fps: 30, codec: Codec::H264, bitrate: 1_000_000, pixel_format: crate::util::PIX_BGRA };
        let vols = [Volume { db: 0.0, muted: false }; 2];
        let mut s = Sink::new(Some(path), &v, true, true, AudioLayout::Both, vols, None, Scene::Screen, None).unwrap();
        if let Some(every) = split {
            s.split_every(every, path, &v, AudioLayout::Both);
        }
        s.limit_secs(limit);
        for i in 0..len * 30 {
            let t = 1000.0 + i as f64 / 30.0;
            s.push_screen(unsafe { CMTime::new(1000 * 30 + i, 30) }, frame(64, 36));
            // The audio of this frame's time, in 10 ms buffers.
            for k in (i * 100 + 29) / 30..((i + 1) * 100 + 29) / 30 {
                let at = 1000.0 + k as f64 / 100.0;
                let pts = unsafe { CMTime::new(1000 * 48000 + k * 480, 48000) };
                let beep = crate::synth::beep_samples(1000 * 48000 + k * 480, 480);
                s.push_audio(AudioKind::System, &crate::mixer::pcm_buffer(&crate::mixer::stereo_format(), beep, pts).unwrap());
                if let Some(other) = mic(at - 1000.0) {
                    s.push_audio(AudioKind::Mic, &crate::synth::mic_buffer(at, other).unwrap());
                }
            }
            for _ in 0..500 {
                s.emit_until(t);
                if s.next_slot > i || s.failed.is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            // Slower than the encoder, so the parts open in time.
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        s.finish(1000.0 + len as f64 - 0.01).unwrap()
    }

    /// (frames, duration of the video and of every audio track).
    fn lengths(path: &std::path::Path) -> (usize, Vec<f64>) {
        let out = std::process::Command::new("ffprobe")
            .args(["-v", "error", "-show_entries", "stream=nb_frames,duration,codec_type", "-of", "csv=p=0"])
            .arg(path)
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        let rows: Vec<Vec<&str>> = text.lines().map(|l| l.split(',').collect()).collect();
        let frames = rows.iter().find(|r| r[0] == "video").unwrap()[2].parse().unwrap();
        (frames, rows.iter().map(|r| r[1].parse().unwrap()).collect())
    }

    #[test]
    fn parts_hold_every_frame_and_all_the_audio() {
        let dir = std::env::temp_dir().join(format!("rec-split-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("t.mov");
        let st = long_take(&base, 10, Some(4.0), None, |_| Some(false));
        let names: Vec<String> = st.files.iter().map(|f| super::file_name(f)).collect();
        assert_eq!(names, ["t.mov", "t-part2.mov", "t-part3.mov"]);
        assert_eq!((st.video_frames_out, st.video_drops, st.audio_drops), (300, 0, 0));
        for (f, (frames, secs)) in st.files.iter().zip([(120, 4.0), (120, 4.0), (60, 2.0)]) {
            let (n, d) = lengths(f);
            assert_eq!(n, frames, "{f:?}");
            assert_eq!(d.len(), 4);
            for x in d {
                assert!((x - secs).abs() < 0.03, "{f:?}: {x} s, expected {secs}");
            }
        }
        assert_eq!(crate::separate::recording_files(&st.files[1]), st.files, "Reveal Last finds every part");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3, "nothing is left of a part that never started");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `--split 30 -t 3600`: two parts, and no third one without a frame.
    #[test]
    fn a_length_that_fills_its_parts_adds_no_empty_one() {
        let dir = std::env::temp_dir().join(format!("rec-splitlen-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // It runs on a little after the last frame, as a recording does.
        let st = long_take(&dir.join("t.mov"), 7, Some(3.0), Some(6.0), |_| Some(false));
        let got: Vec<_> = st.files.iter().map(|f| (super::file_name(f), lengths(f).0)).collect();
        assert_eq!(got, [("t.mov".to_string(), 90), ("t-part2.mov".to_string(), 90)]);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A mic that goes away leaves silence, and another one with a different
    /// format takes over: every track still lasts as long as the picture.
    #[test]
    fn a_mic_can_leave_and_another_take_over() {
        let dir = std::env::temp_dir().join(format!("rec-mics-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.mov");
        let st = long_take(&path, 9, None, None, |t| match t {
            t if t < 2.0 => Some(false),
            t if t < 7.0 => None,
            _ => Some(true),
        });
        assert_eq!(st.audio_drops, 0);
        // Written in steps of a second while it is away; its return pads the rest.
        assert!((st.silence_secs - 3.0).abs() < 0.2, "{}", st.silence_secs);
        let (n, d) = lengths(&path);
        assert_eq!(n, 270);
        assert!(d.iter().all(|x| (x - 9.0).abs() < 0.03), "{d:?}");
        // The mic's own track: the first tone, silence, the second one.
        let level = |from: f64, hz: f64| {
            let out = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-ss", &from.to_string(), "-i"]).arg(&path)
                .args(["-t", "0.5", "-map", "0:a:2", "-ac", "1", "-ar", "48000", "-f", "f32le", "-"])
                .output().unwrap().stdout;
            let s: Vec<f64> = out.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap()) as f64).collect();
            let sum = |f: fn(f64) -> f64| s.iter().enumerate().map(|(i, v)| v * f(std::f64::consts::TAU * hz * i as f64 / 48000.0)).sum::<f64>();
            sum(f64::sin).hypot(sum(f64::cos)) * 2.0 / s.len() as f64
        };
        let [a, b] = crate::synth::MIC_HZ;
        assert!((level(1.0, a) - 0.25).abs() < 0.03, "{}", level(1.0, a));
        assert!(level(4.0, a) < 0.005 && level(4.0, b) < 0.005);
        assert!((level(8.0, b) - 0.25).abs() < 0.03, "{}", level(8.0, b));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A session that began without a camera draws the overlay into its
    /// Y'CbCr buffers with the same colors as one with BGRA buffers.
    #[test]
    fn a_camera_added_later_looks_the_same() {
        use crate::compose::{Compositor, PipSpec, tests::paint};
        let screen = paint(640, 360, |x, y| [(x * 255 / 640) as u8, (y * 255 / 360) as u8, 90, 255]);
        let cam = paint(320, 180, |x, _| if x < 160 { [40, 90, 220, 255] } else { [200, 180, 40, 255] });
        let decoded = |format: u32| {
            let pool = crate::util::make_pool(640, 360, format);
            let mut buf = std::ptr::null_mut();
            unsafe { objc2_core_video::CVPixelBufferPool::create_pixel_buffer(None, &pool, std::ptr::NonNull::from(&mut buf)) };
            let out = unsafe { objc2_core_foundation::CFRetained::from_raw(std::ptr::NonNull::new(buf).unwrap()) };
            Compositor::new(640, 360, PipSpec::default()).render(crate::compose::Scene::ScreenCam, Some(&screen), Some((&cam, crate::bars::Bars::NONE)), &out);
            // Back to RGB by the buffer's own marks, as a player does.
            let rgb = crate::util::make_pool(640, 360, crate::util::PIX_BGRA);
            let mut buf = std::ptr::null_mut();
            unsafe { objc2_core_video::CVPixelBufferPool::create_pixel_buffer(None, &rgb, std::ptr::NonNull::from(&mut buf)) };
            let back = unsafe { objc2_core_foundation::CFRetained::from_raw(std::ptr::NonNull::new(buf).unwrap()) };
            assert!(crate::scale::FrameScaler::new(640, 360).unwrap().scale(&out, &back));
            pixels(&back)
        };
        let (a, b) = (decoded(crate::util::PIX_BGRA), decoded(crate::util::PIX_420V));
        // Away from the overlay's edges, where chroma is shared by 4 pixels.
        let mean = a.iter().zip(&b).map(|(a, b)| a.abs_diff(*b) as f64).sum::<f64>() / a.len() as f64;
        assert!(mean < 1.5, "colors differ by {mean} on average");
    }

    /// A card covers the picture and silences the mic, from one frame to the
    /// next and back, and nothing else changes.
    #[test]
    fn a_card_covers_the_picture_and_the_mic() {
        use super::*;
        let dir = std::env::temp_dir().join(format!("rec-card-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.mov");
        let v = VideoSpec { width: 640, height: 360, fps: 30, codec: Codec::H264, bitrate: 2_000_000, pixel_format: crate::util::PIX_420V };
        let vols = [Volume { db: 0.0, muted: false }; 2];
        let mut s = Sink::new(Some(&path), &v, false, true, AudioLayout::Both, vols, None, Scene::Screen, None).unwrap();
        let bright = crate::compose::color_probe::gray(230, None);
        for i in 0..90i64 {
            match i {
                30 => s.set_card(Some(crate::card::Card { title: "Be right back".into(), ..Default::default() })),
                60 => s.set_card(None),
                _ => {}
            }
            // A 420v frame of one gray, scaled up from the test's.
            let pool = make_pool(640, 360, PIX_420V);
            let mut buf = std::ptr::null_mut();
            unsafe { CVPixelBufferPool::create_pixel_buffer(None, &pool, std::ptr::NonNull::from(&mut buf)) };
            let f: CFRetained<CVPixelBuffer> = unsafe { CFRetained::from_raw(std::ptr::NonNull::new(buf).unwrap()) };
            assert!(crate::scale::FrameScaler::new(640, 360).unwrap().scale(&bright, &f));
            s.push_screen(unsafe { CMTime::new(1000 * 30 + i, 30) }, f);
            for k in (i * 100 + 29) / 30..((i + 1) * 100 + 29) / 30 {
                s.push_audio(AudioKind::Mic, &crate::synth::mic_buffer(1000.0 + k as f64 / 100.0, true).unwrap());
            }
            for _ in 0..500 {
                s.emit_until(1000.0 + i as f64 / 30.0);
                if s.next_slot > i {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        let st = s.finish(1000.0 + 3.0 - 0.01).unwrap();
        assert_eq!((st.video_frames_out, st.video_drops), (90, 0));
        let run = |args: &[&str]| std::process::Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(&path).args(args).arg("-").output().unwrap().stdout;
        let luma = run(&["-vf", "scale=1:1:flags=area,format=gray", "-f", "rawvideo"]);
        assert_eq!(luma.len(), 90);
        assert!(luma[..30].iter().chain(&luma[60..]).all(|l| *l > 200), "{luma:?}");
        assert!(luma[30..60].iter().all(|l| *l < 70), "{luma:?}");
        let pcm: Vec<f32> = run(&["-ac", "1", "-ar", "48000", "-f", "f32le"]).chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
        let peak = |a: f64, b: f64| pcm[(a * 48000.0) as usize..(b * 48000.0) as usize].iter().fold(0f32, |m, v| m.max(v.abs()));
        assert!(peak(0.2, 0.9) > 0.2 && peak(1.1, 1.9) < 0.001 && peak(2.1, 2.9) > 0.2, "{} {} {}", peak(0.2, 0.9), peak(1.1, 1.9), peak(2.1, 2.9));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn separate_files_have_the_same_frames() {
        let dir = std::env::temp_dir().join(format!("rec-sep-ok-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (screen, cam) = (dir.join("t-screen.mov"), dir.join("t-camera.mov"));
        let st = separate_take(&screen, &cam, 1.0).unwrap();
        assert_eq!(st.separate_frames, [30, 30]);
        assert!(screen.exists() && cam.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A camera file that can't be written fails the recording, after the
    /// screen's file is finished and kept.
    #[test]
    fn a_camera_file_that_cannot_open_fails_the_recording() {
        let dir = std::env::temp_dir().join(format!("rec-sep-fail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let screen = dir.join("t-screen.mov");
        let cam = dir.join("no-such-folder/t-camera.mov");
        let r = separate_take(&screen, &cam, 1.0);
        let err = r.err().map(|e| format!("{e:#}"));
        assert!(err.as_deref().is_some_and(|e| e.contains("camera file")), "finish returned {err:?}");
        assert!(screen.exists(), "the screen's file is kept");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A `w`x`h` BGRA frame painted by `f(x, y)`.
    fn painted(w: usize, h: usize, f: impl Fn(usize, usize) -> [u8; 4]) -> objc2_core_foundation::CFRetained<objc2_core_video::CVPixelBuffer> {
        use objc2_core_video::*;
        let b = frame(w, h);
        unsafe {
            CVPixelBufferLockBaseAddress(&b, CVPixelBufferLockFlags(0));
            let base = CVPixelBufferGetBaseAddress(&b) as *mut u8;
            let stride = CVPixelBufferGetBytesPerRow(&b);
            for y in 0..h {
                for x in 0..w {
                    std::ptr::copy_nonoverlapping(f(x, y).as_ptr(), base.add(y * stride + x * 4), 4);
                }
            }
            CVPixelBufferUnlockBaseAddress(&b, CVPixelBufferLockFlags(0));
        }
        b
    }

    /// The BGRA bytes of a frame, row by row.
    fn pixels(b: &objc2_core_video::CVPixelBuffer) -> Vec<u8> {
        use objc2_core_video::*;
        let (w, h) = (CVPixelBufferGetWidth(b), CVPixelBufferGetHeight(b));
        let mut out = Vec::with_capacity(w * h * 4);
        unsafe {
            CVPixelBufferLockBaseAddress(b, CVPixelBufferLockFlags::ReadOnly);
            let base = CVPixelBufferGetBaseAddress(b) as *const u8;
            for y in 0..h {
                out.extend_from_slice(std::slice::from_raw_parts(base.add(y * CVPixelBufferGetBytesPerRow(b)), w * 4));
            }
            CVPixelBufferUnlockBaseAddress(b, CVPixelBufferLockFlags::ReadOnly);
        }
        out
    }

    /// The camera's file gets the camera look (`look`, set live with
    /// `set_cam_adjust`), the same picture the composed video's Camera scene
    /// shows. Here both are 64x36, unmirrored, so they match pixel for pixel.
    #[test]
    fn camera_file_gets_the_camera_look() {
        use super::*;
        use crate::look::Adjust;
        let look = Adjust { temperature: 3200.0, exposure: 0.7, saturation: 40.0, ..Adjust::NEUTRAL };
        let cam = painted(64, 36, |x, y| [(40 + x * 3) as u8, (60 + y * 4) as u8, (200 - x * 2) as u8, 255]);
        // What the compositor draws for the Camera scene, with and without the look.
        let composed = |a: &Adjust| {
            let out = painted(64, 36, |_, _| [0, 255, 0, 255]);
            let mut c = crate::compose::Compositor::new(64, 36, crate::compose::PipSpec { mirror: false, ..Default::default() });
            c.set_adjust(a);
            c.render(Scene::Cam, None, Some((&cam, crate::bars::Bars::NONE)), &out);
            pixels(&out)
        };
        let (plain, adjusted) = (composed(&Adjust::NEUTRAL), composed(&look));
        assert!(plain.iter().zip(&adjusted).any(|(a, b)| a.abs_diff(*b) > 20), "the look changes the picture");

        let dir = std::env::temp_dir().join(format!("rec-sep-look-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let v = VideoSpec { width: 64, height: 36, fps: 30, codec: Codec::H264, bitrate: 1_000_000, pixel_format: crate::util::PIX_BGRA };
        let comp = crate::compose::Compositor::new(64, 36, crate::compose::PipSpec { mirror: false, ..Default::default() });
        let vols = [Volume { db: 0.0, muted: false }; 2];
        let mut s = Sink::new(None, &v, false, false, AudioLayout::Both, vols, Some(comp), Scene::Cam, None).unwrap();
        s.write_separate(&dir.join("l-screen.mov"), &dir.join("l-camera.mov"), &v, AudioLayout::Both, false).unwrap();
        s.set_cam_adjust(&look);
        let t = unsafe { CMTime::new(1000 * 30, 30) };
        s.push_cam(t, cam.clone(), crate::bars::Bars::NONE);
        s.push_screen(t, painted(64, 36, |_, _| [0, 0, 0, 255]));
        s.emit_until(1000.0);
        let file = pixels(&s.separate_cam_frame().expect("the camera file's frame"));
        let worst = file.iter().zip(&adjusted).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(worst <= 2, "the camera file differs from the composed camera by up to {worst}");
        let _ = s.finish(1000.0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn instant_resume_cancels_the_pause() {
        let mut p = Pauses::default();
        p.pause(50);
        assert!(p.resume(50));
        assert!(!p.is_paused());
        assert_eq!(p.offset_at(60.0), Some(0));
        assert!(!p.resume(70), "resume without pause is a no-op");
    }
}
