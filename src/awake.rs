//! Keeps the display awake while recording or streaming. A sleeping display
//! sends no picture, and ScreenCaptureKit may stop with it. (Every capture
//! session already keeps the Mac itself from idling to sleep.)

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::{NSActivityOptions, NSObjectProtocol, NSProcessInfo};

use crate::util::ns;

pub struct DisplayAwake(Retained<ProtocolObject<dyn NSObjectProtocol>>);

impl DisplayAwake {
    pub fn new(why: &str) -> DisplayAwake {
        DisplayAwake(NSProcessInfo::processInfo().beginActivityWithOptions_reason(NSActivityOptions::IdleDisplaySleepDisabled, &ns(why)))
    }
}

impl Drop for DisplayAwake {
    fn drop(&mut self) {
        unsafe { NSProcessInfo::processInfo().endActivity(&self.0) };
    }
}
