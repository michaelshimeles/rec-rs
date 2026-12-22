//! Cards that cover the picture: "Starting soon" with a countdown, and "Be
//! right back". The stream, the recording and the preview all show the card
//! instead of the scene, and the mic is silent meanwhile.

use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_app_kit::{NSColor, NSFont, NSFontAttributeName, NSFontWeightRegular, NSFontWeightSemibold, NSForegroundColorAttributeName};
use objc2_core_foundation::{CFRetained, CGAffineTransform, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGColorSpace, kCGColorSpaceSRGB};
use objc2_core_image::{CIColor, CIContext, CIFilter, CIImage, CIVector};
use objc2_core_video::*;
use objc2_foundation::NSAttributedString;

use crate::util::*;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Card {
    pub title: String,
    /// The smaller line under it. With a countdown, the time left takes its
    /// place.
    pub line: String,
    /// Count down to this host time (seconds).
    pub until: Option<f64>,
}

impl Card {
    /// The small line at host time `t`.
    fn line_at(&self, t: f64) -> String {
        match self.until {
            None => self.line.clone(),
            Some(end) if end - t > 0.0 => {
                let left = (end - t).ceil() as u64;
                match left / 3600 {
                    0 => format!("{}:{:02}", left / 60, left % 60),
                    h => format!("{h}:{:02}:{:02}", left / 60 % 60, left % 60),
                }
            }
            Some(_) => "Any moment now".into(),
        }
    }
}

/// Size and pixel format of the buffers wanted.
type Shape = (usize, usize, u32);

/// Draws cards. The picture is kept until its words change.
pub struct Painter {
    ctx: Retained<CIContext>,
    cs: CFRetained<CGColorSpace>,
    last: Option<(String, String, Shape, SendBox<CFRetained<CVPixelBuffer>>)>,
}

impl Default for Painter {
    fn default() -> Self {
        Painter {
            ctx: unsafe { CIContext::context() },
            cs: CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB })).expect("sRGB"),
            last: None,
        }
    }
}

impl Painter {
    /// The card's frame at host time `t`.
    pub fn frame(&mut self, card: &Card, t: f64, shape: Shape) -> Option<CFRetained<CVPixelBuffer>> {
        let line = card.line_at(t);
        if let Some((title, l, s, b)) = &self.last
            && (title, l, *s) == (&card.title, &line, shape)
        {
            return Some(b.0.clone());
        }
        let (w, h, format) = shape;
        let pool = make_pool(w, h, format);
        let mut buf = std::ptr::null_mut();
        unsafe { CVPixelBufferPool::create_pixel_buffer(None, &pool, std::ptr::NonNull::from(&mut buf)) };
        let Some(buf) = std::ptr::NonNull::new(buf) else {
            // No memory for a new one: the last card, if it fits.
            return self.last.as_ref().filter(|l| l.2 == shape).map(|l| l.3.0.clone());
        };
        let out: CFRetained<CVPixelBuffer> = unsafe { CFRetained::from_raw(buf) };
        if format != PIX_BGRA {
            crate::scale::tag_bt709(&out);
        }
        self.draw(&card.title, &line, (w as f64, h as f64), &out);
        self.last = Some((card.title.clone(), line, shape, SendBox(out.clone())));
        Some(out)
    }

    fn draw(&self, title: &str, line: &str, (w, h): (f64, f64), out: &CVPixelBuffer) {
        let canvas = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: w, height: h } };
        let color = |r, g, b| unsafe { CIColor::colorWithRed_green_blue(r, g, b) };
        // Dark, a little lighter at the top (CoreImage's origin is bottom-left).
        let params = dict(vec![
            (&*ns("inputPoint0"), obj(&*unsafe { CIVector::vectorWithX_Y(0.0, 0.0) })),
            (&*ns("inputPoint1"), obj(&*unsafe { CIVector::vectorWithX_Y(0.0, h) })),
            (&*ns("inputColor0"), obj(&*color(0.055, 0.055, 0.07))),
            (&*ns("inputColor1"), obj(&*color(0.15, 0.15, 0.19))),
        ]);
        let mut img = unsafe {
            CIFilter::filterWithName_withInputParameters(&ns("CILinearGradient"), Some(&params))
                .and_then(|f| f.outputImage())
                .unwrap_or_else(|| CIImage::imageWithColor(&color(0.08, 0.08, 0.1)))
                .imageByCroppingToRect(canvas)
        };
        let two = !line.is_empty();
        let rows = [
            (title, h * 0.105, true, if two { h * 0.56 } else { h * 0.5 }, 1.0),
            (line, h * 0.055, false, h * 0.41, 0.72),
        ];
        for (text, size, strong, y, white) in rows {
            let Some(t) = text_image(text, size, strong, white) else { continue };
            unsafe {
                let e = t.extent();
                // Long words shrink to fit.
                let s = (w * 0.86 / e.size.width).min(1.0);
                let (tx, ty) = ((w - e.size.width * s) / 2.0 - e.origin.x * s, y - e.size.height * s / 2.0 - e.origin.y * s);
                let placed = t.imageByApplyingTransform(CGAffineTransform { a: s, b: 0.0, c: 0.0, d: s, tx, ty });
                img = placed.imageByCompositingOverImage(&img);
            }
        }
        unsafe { self.ctx.render_toCVPixelBuffer_bounds_colorSpace(&img, out, canvas, Some(&self.cs)) };
    }
}

/// Words in the system font, `size` pixels tall.
fn text_image(text: &str, size: f64, strong: bool, white: f64) -> Option<Retained<CIImage>> {
    if text.trim().is_empty() {
        return None;
    }
    unsafe {
        let font = NSFont::systemFontOfSize_weight(size, if strong { NSFontWeightSemibold } else { NSFontWeightRegular });
        let color = NSColor::colorWithSRGBRed_green_blue_alpha(white, white, white, 1.0);
        let attrs = dict(vec![(NSFontAttributeName, obj(&*font)), (NSForegroundColorAttributeName, obj(&*color))]);
        let string = NSAttributedString::initWithString_attributes(NSAttributedString::alloc(), &ns(text), Some(&attrs));
        let params = dict(vec![(&*ns("inputText"), obj(&*string)), (&*ns("inputScaleFactor"), num_f(1.0))]);
        CIFilter::filterWithName_withInputParameters(&ns("CIAttributedTextImageGenerator"), Some(&params))?.outputImage()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdown() {
        let c = Card { title: "Starting soon".into(), line: "x".into(), until: Some(1000.0) };
        for (t, want) in [(700.0, "5:00"), (700.4, "5:00"), (939.0, "1:01"), (999.5, "0:01"), (1000.0, "Any moment now"), (-6321.0, "2:02:01")] {
            assert_eq!(c.line_at(t), want, "{t}");
        }
        assert_eq!(Card { until: None, ..c }.line_at(5.0), "x");
    }

    /// Mean brightness (0..255) of a band of rows across the picture.
    fn luma(b: &CVPixelBuffer, y0: usize, y1: usize) -> f64 {
        unsafe {
            CVPixelBufferLockBaseAddress(b, CVPixelBufferLockFlags(1));
            let planar = CVPixelBufferGetPixelFormatType(b) != PIX_BGRA;
            let (base, stride) = if planar {
                (CVPixelBufferGetBaseAddressOfPlane(b, 0) as *const u8, CVPixelBufferGetBytesPerRowOfPlane(b, 0))
            } else {
                (CVPixelBufferGetBaseAddress(b) as *const u8, CVPixelBufferGetBytesPerRow(b))
            };
            let w = CVPixelBufferGetWidth(b);
            let mut sum = 0.0;
            for y in y0..y1 {
                for x in 0..w {
                    // Limited-range luma to full range, or green.
                    sum += if planar { (*base.add(y * stride + x) as f64 - 16.0) * 255.0 / 219.0 } else { *base.add(y * stride + x * 4 + 1) as f64 };
                }
            }
            CVPixelBufferUnlockBaseAddress(b, CVPixelBufferLockFlags(1));
            sum / ((y1 - y0) * w) as f64
        }
    }

    /// Both pixel formats get the same picture: dark, with the words in the
    /// middle. The second drawing changes only when the words do.
    #[test]
    fn draws_words_in_both_formats() {
        let mut p = Painter::default();
        let c = Card { title: "Be right back".into(), line: "Getting water".into(), until: None };
        let mut seen = vec![];
        for format in [PIX_BGRA, PIX_420V] {
            let b = p.frame(&c, 0.0, (1280, 720, format)).unwrap();
            if format == PIX_BGRA {
                crate::compose::tests::save_png(&b, "card.png");
            }
            let (top, title, line, bottom) = (luma(&b, 0, 60), luma(&b, 280, 360), luma(&b, 400, 450), luma(&b, 640, 720));
            assert!(top < 45.0 && bottom < 25.0 && bottom < top, "{top} {bottom}");
            // The words stand out from the background between them.
            let (above, below) = (luma(&b, 180, 230), luma(&b, 480, 530));
            assert!(title > above + 10.0 && line > below + 4.0, "{title} {line} {above} {below}");
            seen.push([top, title, line, bottom]);
        }
        for (a, b) in std::iter::zip(seen[0], seen[1]) {
            assert!((a - b).abs() < 2.5, "{seen:?}");
        }
        let ptr = |b: &CFRetained<CVPixelBuffer>| CFRetained::as_ptr(b);
        let a = p.frame(&c, 1.0, (1280, 720, PIX_BGRA)).unwrap();
        assert_eq!(ptr(&a), ptr(&p.frame(&c, 2.0, (1280, 720, PIX_BGRA)).unwrap()));
        assert_ne!(ptr(&a), ptr(&p.frame(&Card::default(), 2.0, (1280, 720, PIX_BGRA)).unwrap()));
    }
}
