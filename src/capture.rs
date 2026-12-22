//! Keeps the screen source of a session running for hours. macOS ends a
//! ScreenCaptureKit stream now and then (a display unplugged or asleep, its
//! capture service restarting). The session stays up through that: the file
//! and the streams hold the last frame, with silence, while the source here
//! starts again.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use crate::record::Shared;
use crate::screen::{self, Hide, ScreenCapture, ScreenConfig, Target};
use crate::synth::Synth;

/// How to start the source, also after an interruption.
pub enum Spec {
    Screen(ScreenConfig),
    /// The generated test pattern.
    Pattern { width: usize, height: usize, fps: u32, pixel_format: u32, noise: bool, audio: bool, mic: bool },
}

enum Source {
    Screen(ScreenCapture),
    Pattern(Synth),
}

impl Source {
    fn start(spec: &Spec, shared: &Arc<Shared>) -> Result<Source> {
        Ok(match spec {
            Spec::Screen(cfg) => Source::Screen(ScreenCapture::start(cfg, shared.clone())?),
            Spec::Pattern { width, height, fps, pixel_format, noise, audio, mic } => {
                Source::Pattern(Synth::start(*width, *height, *fps, *pixel_format, *noise, *audio, *mic, shared.clone()))
            }
        })
    }

    fn stop(self) -> Result<()> {
        match self {
            Source::Screen(mut s) => s.stop(),
            Source::Pattern(mut s) => {
                s.stop();
                Ok(())
            }
        }
    }
}

struct Inner {
    spec: Mutex<Spec>,
    source: Mutex<Option<Source>>,
    shared: Arc<Shared>,
    stop: AtomicBool,
    /// Why the source stopped, until it runs again.
    lost: Mutex<Option<Lost>>,
    wake: Condvar,
}

struct Lost {
    why: String,
    since: Instant,
    /// It stopped once more while it was being started again.
    again: bool,
}

/// Waits between attempts to start the source again; the last one repeats.
const RETRY: [f64; 5] = [0.2, 0.5, 1.0, 2.0, 5.0];

/// A recorded window that can't be found for this long was closed.
const WINDOW_GONE: Duration = Duration::from_secs(10);

pub struct Capture {
    inner: Arc<Inner>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Capture {
    pub fn start(spec: Spec, shared: Arc<Shared>) -> Result<Capture> {
        let source = Source::start(&spec, &shared)?;
        let inner = Arc::new(Inner {
            spec: Mutex::new(spec),
            source: Mutex::new(Some(source)),
            shared: shared.clone(),
            stop: AtomicBool::new(false),
            lost: Mutex::new(None),
            wake: Condvar::new(),
        });
        let weak = Arc::downgrade(&inner);
        shared.on_interrupted(move |why| {
            if let Some(i) = weak.upgrade() {
                let mut lost = i.lost.lock().unwrap();
                match &mut *lost {
                    Some(l) => l.again = true,
                    None => *lost = Some(Lost { why, since: Instant::now(), again: false }),
                }
                drop(lost);
                i.wake.notify_all();
            }
        });
        let run = inner.clone();
        let thread = std::thread::Builder::new().name("rec.capture".into()).spawn(move || run.supervise())?;
        Ok(Capture { inner, thread: Some(thread) })
    }

    /// Why the source is down and for how long, while it is.
    pub fn interruption(&self) -> Option<(String, Duration)> {
        self.inner.lost.lock().unwrap().as_ref().map(|l| (l.why.clone(), l.since.elapsed()))
    }

    /// Change what a display capture leaves out, now and after a restart.
    pub fn set_hide(&self, hide: &Hide) {
        if let Spec::Screen(cfg) = &mut *self.inner.spec.lock().unwrap() {
            cfg.hide = hide.clone();
        }
        if let Some(Source::Screen(s)) = &*self.inner.source.lock().unwrap() {
            s.set_hide(hide.clone());
        }
    }

    /// Record another microphone from now on (None = the system default).
    /// Only for a source that captures the mic itself.
    pub fn set_mic(&self, id: Option<&str>) -> Result<()> {
        match &mut *self.inner.spec.lock().unwrap() {
            Spec::Screen(cfg) if cfg.mic.is_some() => cfg.mic = Some(id.map(str::to_string)),
            Spec::Screen(_) => return Ok(()),
            Spec::Pattern { .. } => {
                crate::synth::switch_mic();
                return Ok(());
            }
        }
        match &mut *self.inner.source.lock().unwrap() {
            Some(Source::Screen(s)) => s.set_mic(id),
            _ => Ok(()),
        }
    }

    pub fn stop(&mut self) -> Result<()> {
        {
            // Under the lock, so the thread can't miss it before it waits.
            let _lost = self.inner.lost.lock().unwrap();
            self.inner.stop.store(true, Ordering::SeqCst);
            self.inner.wake.notify_all();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let source = self.inner.source.lock().unwrap().take();
        source.map_or(Ok(()), Source::stop)
    }
}

impl Inner {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn supervise(&self) {
        loop {
            {
                let mut lost = self.lost.lock().unwrap();
                while lost.is_none() && !self.stopped() {
                    lost = self.wake.wait(lost).unwrap();
                }
            }
            if self.stopped() {
                return;
            }
            self.restart();
        }
    }

    /// Start the source again, for as long as it takes.
    fn restart(&self) {
        let why = self.lost.lock().unwrap().as_ref().map(|l| l.why.clone()).unwrap_or_default();
        eprintln!("rec: {why}; starting it again");
        if let Some(s) = self.source.lock().unwrap().take() {
            // It has stopped already, so this may report that.
            let _ = s.stop();
        }
        let began = Instant::now();
        let mut said = String::new();
        for wait in RETRY.into_iter().chain(std::iter::repeat(RETRY[RETRY.len() - 1])) {
            crate::util::sleep_unless_stopped(&self.stop, Duration::from_secs_f64(wait));
            if self.stopped() {
                return;
            }
            // The old source is stopped: from here on, a stop is the new one's.
            if let Some(l) = &mut *self.lost.lock().unwrap() {
                l.again = false;
            }
            match objc2::rc::autoreleasepool(|_| self.attempt()) {
                Ok(s) => {
                    let mut lost = self.lost.lock().unwrap();
                    if lost.as_ref().is_some_and(|l| l.again) {
                        // It came up and went down again already.
                        drop(lost);
                        let _ = s.stop();
                        continue;
                    }
                    *self.source.lock().unwrap() = Some(s);
                    *lost = None;
                    drop(lost);
                    eprintln!("rec: screen capture is back after {:.1} s", began.elapsed().as_secs_f64());
                    return;
                }
                Err(e) => {
                    let msg = format!("{e:#}");
                    if self.window() && began.elapsed() > WINDOW_GONE {
                        self.shared.fail(format!("the recorded window was closed ({msg})"));
                        return;
                    }
                    if msg != said {
                        eprintln!("rec: screen capture: {msg}; trying again");
                        said = msg;
                    }
                }
            }
        }
    }

    fn window(&self) -> bool {
        matches!(&*self.spec.lock().unwrap(), Spec::Screen(ScreenConfig { target: Target::Window(_), .. }))
    }

    fn attempt(&self) -> Result<Source> {
        let mut spec = self.spec.lock().unwrap();
        if let Spec::Screen(cfg) = &mut *spec {
            // The display's or window's object may be stale: look it up again.
            cfg.target = match &cfg.target {
                Target::Window(w) => Target::Window(screen::find_window(&w.id.to_string())?),
                Target::Display(d, region) => {
                    let mut displays = screen::displays()?;
                    // Never another display: its contents weren't chosen to
                    // be seen.
                    let Some(i) = displays.iter().position(|x| x.id == d.id) else {
                        bail!("the display is not connected or not awake");
                    };
                    Target::Display(displays.swap_remove(i), *region)
                }
            };
        }
        Source::start(&spec, &self.shared)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for(what: &str, secs: f64, mut ok: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs_f64(secs);
        while !ok() {
            assert!(Instant::now() < end, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The source is started again after it stops, and says why meanwhile.
    #[test]
    fn restarts_after_an_interruption() {
        let _one = crate::synth::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let shared = Arc::new(Shared::new(None));
        let spec = Spec::Pattern { width: 64, height: 36, fps: 30, pixel_format: crate::util::PIX_BGRA, noise: false, audio: false, mic: false };
        let mut c = Capture::start(spec, shared.clone()).unwrap();
        assert!(c.interruption().is_none());
        crate::synth::interrupt();
        wait_for("the interruption", 3.0, || c.interruption().is_some());
        assert!(c.interruption().unwrap().0.contains("screen capture stopped"));
        wait_for("the restart", 3.0, || c.interruption().is_none());
        assert!(!shared.stop.load(Ordering::SeqCst), "the session keeps running");
        // Down again and again: it still ends up running.
        for _ in 0..3 {
            crate::synth::interrupt();
            std::thread::sleep(Duration::from_millis(210));
        }
        std::thread::sleep(Duration::from_millis(100));
        wait_for("the last restart", 3.0, || c.interruption().is_none());
        c.stop().unwrap();
    }
}
