//! egui layout of the main window and the settings window.

use std::sync::atomic::{AtomicBool, Ordering};

use egui::{Align, Color32, CornerRadius, Layout, Margin, RichText, Sense, Stroke, Ui, vec2};

use super::theme::{self, BODY, SECONDARY, TOOLBAR_H, TRAFFIC_LIGHTS_W};
use super::widgets::{self as w, Icon};
use super::{Cmd, Meter, State, Stream};
use crate::camera::CamResolution;
use crate::compose::{self, Corner, Place, Scene, Shape};
use crate::look;
use crate::mixer::{MAX_DB, MIN_DB};
use crate::accounts::{Service, State as Account, youtube::Visibility};
use crate::settings::CameraLook;
use crate::settings::{FPS, RESOLUTIONS};
use crate::settings::{Settings, StreamDest};
use crate::uvc::Control;
use crate::writer::{AudioLayout, Codec};

const RED: Color32 = Color32::from_rgb(0xff, 0x3b, 0x30);
const SIDEBAR_W: f32 = 304.0;

static DRAG: AtomicBool = AtomicBool::new(false);

/// Whether the toolbar asked to drag the window this frame.
pub fn take_drag_request() -> bool {
    DRAG.swap(false, Ordering::Relaxed)
}

/// A path with the home folder shown as `~`.
fn tilde(p: &std::path::Path) -> String {
    match std::env::var_os("HOME").map(std::path::PathBuf::from) {
        Some(h) if p.starts_with(&h) => format!("~/{}", p.strip_prefix(&h).unwrap().display()),
        _ => p.display().to_string(),
    }
}

fn section(ui: &mut Ui, title: &str) {
    ui.add_space(10.0);
    ui.label(RichText::new(title).font(theme::semibold(SECONDARY)).color(theme::pal(ui).secondary));
    ui.add_space(2.0);
}

/// Toolbar strip: empty space drags the window.
pub(super) fn toolbar(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let rect = ui.max_rect();
    let bg = ui.interact(rect, ui.id().with("drag"), Sense::click_and_drag());
    if bg.drag_started() {
        DRAG.store(true, Ordering::Relaxed);
    }
    ui.horizontal_centered(|ui| {
        ui.add_space(TRAFFIC_LIGHTS_W);
        add(ui);
    });
    let p = theme::pal(ui);
    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, p.separator));
}

fn pill(ui: &mut Ui, text: &str, fill: Color32, fg: Color32) {
    let galley = ui.painter().layout_no_wrap(text.to_string(), theme::semibold(SECONDARY), fg);
    let (rect, _) = ui.allocate_exact_size(galley.size() + vec2(16.0, 6.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(9), fill);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, fg);
}

pub fn main_window(ui: &mut Ui, st: &mut State) {
    let p = theme::pal(ui);
    let recording = st.recording.is_some();
    egui::Panel::top("toolbar")
        .exact_size(TOOLBAR_H)
        .frame(egui::Frame::NONE.fill(p.window).inner_margin(Margin::symmetric(12, 0)))
        .show(ui, |ui| {
            toolbar(ui, |ui| {
                ui.label(RichText::new("Rec").font(theme::semibold(BODY)));
                ui.add_space(6.0);
                if st.finishing {
                    pill(ui, "SAVING…", p.control, p.secondary);
                } else if st.is_paused() {
                    pill(ui, &format!("PAUSED  {}", st.clock()), Color32::from_rgb(0xff, 0x95, 0x00), Color32::WHITE);
                } else if recording {
                    pill(ui, &format!("● REC  {}", st.clock()), RED, Color32::WHITE);
                } else if st.preview.is_some() {
                    pill(ui, "PREVIEW", p.control, p.secondary);
                }
                if st.cover.is_some() {
                    ui.add_space(4.0);
                    pill(ui, "CARD ON", Color32::from_rgb(0xff, 0x95, 0x00), Color32::WHITE);
                }
                if st.muted_live() {
                    ui.add_space(4.0);
                    pill(ui, "MIC MUTED", Color32::from_rgb(0xff, 0x95, 0x00), Color32::WHITE);
                }
                if st.interrupted.is_some() {
                    ui.add_space(4.0);
                    pill(ui, "SCREEN LOST, RETRYING", Color32::from_rgb(0xff, 0x95, 0x00), Color32::WHITE);
                }
                let live = st.streams.iter().filter(|s| s.status.as_ref().is_some_and(|s| s.live)).count();
                if live > 0 {
                    ui.add_space(4.0);
                    let text = if live == st.streams.len() { "LIVE".to_string() } else { format!("LIVE {live}/{}", st.streams.len()) };
                    let text = st.viewers().map_or(text.clone(), |n| format!("{text}  {n} watching"));
                    pill(ui, &text, RED, Color32::WHITE);
                }
                if let Some((text, at)) = &st.notice
                    && at.elapsed().as_secs_f32() < 4.0
                {
                    ui.add_space(6.0);
                    // Cut to fit, leaving room for the buttons on the right.
                    let w = (ui.available_width() - 160.0).max(40.0);
                    ui.allocate_ui(vec2(w, ui.available_height()), |ui| {
                        ui.add(egui::Label::new(RichText::new(text).size(SECONDARY).color(p.secondary)).truncate()).on_hover_text(text);
                    });
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Settings…").on_hover_text("Output, codec, resolution, audio (⌘,)").clicked() {
                        st.cmds.push(Cmd::ShowSettings);
                    }
                    if ui.button("Chat").on_hover_text("YouTube, Twitch, Kick and X chat in one window. Viewers don't see it (⌘J)").clicked() {
                        st.cmds.push(Cmd::ShowChat);
                    }
                    if !st.hotkey_ok {
                        ui.label(RichText::new("⇧⌘R unavailable").color(p.secondary));
                    }
                });
            });
        });
    egui::Panel::bottom("controls")
        .exact_size(84.0)
        .frame(egui::Frame::NONE.fill(p.window).inner_margin(Margin::symmetric(16, 10)))
        .show(ui, |ui| controls(ui, st));
    egui::Panel::right("sources")
        .exact_size(SIDEBAR_W)
        .frame(egui::Frame::NONE.fill(p.sidebar).stroke(Stroke::new(1.0, p.separator)))
        .show(ui, |ui| {
            // Lay the contents out in a child of exactly the panel's
            // size: a too-wide widget (a long device name) would otherwise
            // widen the panel past the window edge, under the preview.
            let rect = ui.max_rect();
            let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)));
            inner.set_clip_rect(rect.intersect(ui.clip_rect()));
            egui::ScrollArea::vertical().auto_shrink(false).show(&mut inner, |ui| {
                // 16 pt gutters; the floating scroll bar sits in the right one.
                egui::Frame::NONE.inner_margin(Margin { left: 16, right: 16, top: 0, bottom: 16 }).show(ui, |ui| {
                    ui.set_max_width(SIDEBAR_W - 32.0);
                    ui.set_min_width(SIDEBAR_W - 32.0);
                    ui.spacing_mut().interact_size.y = 24.0;
                    ui.spacing_mut().button_padding = vec2(10.0, 4.0);
                    sources(ui, st)
                });
            });
        });
    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(p.window).inner_margin(Margin::same(16)))
        .show(ui, |ui| preview(ui, st));
    // Keyboard: ⌘, settings, ⌘W close (handled as hide by the app), space
    // does nothing (avoid accidental recordings).
    if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Comma)) {
        st.cmds.push(Cmd::ShowSettings);
    }
}

fn preview(ui: &mut Ui, st: &mut State) {
    let p = theme::pal(ui);
    if let Some(err) = st.error.clone() {
        egui::Frame::NONE
            .fill(Color32::from_rgba_unmultiplied(0xff, 0x3b, 0x30, 30))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(err).color(p.text));
                    if st.permissions_missing && ui.button("Request Permissions").clicked() {
                        crate::tcc::request_all(true, true, true, std::time::Duration::from_secs(0));
                    }
                    if ui.button("Dismiss").clicked() {
                        st.error = None;
                    }
                });
            });
        ui.add_space(10.0);
    }
    let avail = ui.available_size();
    let ppp = ui.ctx().pixels_per_point();
    // The scaler renders frames at exactly this many pixels (aspect kept).
    super::preview::set_target((avail.x * ppp).floor() as u32, (avail.y * ppp).floor() as u32);
    let aspect = st.preview_aspect.max(0.1);
    let mut size = vec2(avail.x, avail.x / aspect);
    if size.y > avail.y {
        size = vec2(avail.y * aspect, avail.y);
    }
    // Show the frame at its own pixel size when it fits (1:1, no second
    // scaling), e.g. always on Retina, except in low-power mode.
    let px = vec2(st.preview_px[0] as f32, st.preview_px[1] as f32) / ppp;
    if px.x > 0.0 && px.x <= avail.x + 0.5 && px.y <= avail.y + 0.5 && !st.settings.preview_low_power {
        size = px;
    }
    ui.vertical_centered(|ui| {
        ui.add_space(((avail.y - size.y) / 2.0).max(0.0));
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        // Snap to the pixel grid so texels land on pixels.
        let rect = egui::Rect::from_min_size(
            egui::pos2((rect.min.x * ppp).round() / ppp, (rect.min.y * ppp).round() / ppp),
            rect.size(),
        );
        // REC_DEBUG_PREVIEW: where the preview is, in window pixels (for
        // comparing it against a screenshot of the screen).
        if std::env::var_os("REC_DEBUG_PREVIEW").is_some() {
            eprintln!(
                "rec: preview rect {} {} {} {}",
                (rect.min.x * ppp).round(),
                (rect.min.y * ppp).round(),
                (rect.width() * ppp).round(),
                (rect.height() * ppp).round()
            );
        }
        // Square and edge to edge: rounded corners would show the backdrop
        // (black corners), and the frame already has the source's shape.
        let r = CornerRadius::ZERO;
        let live = st.recording.is_some() || st.preview.is_some();
        match &st.preview_tex {
            Some(id) if live => {
                egui::Image::new((*id, size)).paint_at(ui, rect);
            }
            _ => {
                ui.painter().rect_filled(rect, CornerRadius::same(10), theme::pal(ui).control);
                let msg = if st.finishing { "Saving…" } else { "No preview" };
                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, msg, egui::FontId::proportional(BODY), Color32::GRAY);
            }
        }
        if st.recording.is_some() {
            let border = if st.is_paused() { Color32::from_rgb(0xff, 0x95, 0x00) } else { RED };
            // Around the picture, not over its edges.
            ui.painter().rect_stroke(rect, r, Stroke::new(2.0, border), egui::StrokeKind::Outside);
        }
        camera_guides(ui, st, rect, live);
        if live && st.settings.scene == Scene::ScreenCam {
            drag_overlay(ui, st, rect);
        }
    });
}

/// The preview-only guides over the camera's part of the preview: zebras
/// (drawn by the preview worker on its copy of the frame) and the
/// rule-of-thirds grid (drawn here). Neither reaches the recording.
fn camera_guides(ui: &mut Ui, st: &State, preview: egui::Rect, live: bool) {
    let look = st.camera_in_use.as_ref().filter(|_| live).map(|(_, name)| st.settings.look(name));
    let spec = st.settings.pip_spec();
    let cam = match (st.settings.scene, &look) {
        (Scene::Cam, Some(_)) => Some((preview, Shape::Rect, 0.0, 0.0)),
        (Scene::ScreenCam, Some(_)) => Some((overlay_ui_rect(st, &spec, preview), spec.shape, spec.roundness, spec.border)),
        _ => None,
    };
    let (Some(look), Some((r, shape, roundness, border))) = (look, cam) else {
        super::preview::set_zebras(None);
        return;
    };
    super::preview::set_zebras(look.zebras.then(|| {
        let f = |v: f32, o: f32, len: f32| ((v - o) / len) as f64;
        super::preview::Zebras {
            rect: [
                f(r.min.x, preview.min.x, preview.width()),
                f(r.min.y, preview.min.y, preview.height()),
                (r.width() / preview.width()) as f64,
                (r.height() / preview.height()) as f64,
            ],
            shape,
            roundness,
            border,
        }
    }));
    if look.grid {
        thirds(ui, r, shape, roundness);
    }
}

/// Rule-of-thirds lines inside `r`, kept inside the overlay's `shape`.
fn thirds(ui: &Ui, r: egui::Rect, shape: Shape, roundness: f64) {
    let (w, h) = (r.width() as f64, r.height() as f64);
    // The part of a line inside the shape, as fractions 0..1 along it.
    let span = |at: &dyn Fn(f64) -> (f64, f64)| {
        if shape == Shape::Rect {
            return Some((0.0, 1.0));
        }
        let inside: Vec<f64> = (0..=64)
            .map(|i| i as f64 / 64.0)
            .filter(|&t| {
                let (x, y) = at(t);
                compose::coverage(shape, w, h, roundness, x, y) > 0.5
            })
            .collect();
        Some((*inside.first()?, *inside.last()?))
    };
    let painter = ui.painter().with_clip_rect(r);
    let light = Stroke::new(1.0, Color32::from_white_alpha(140));
    let dark = Stroke::new(1.0, Color32::from_black_alpha(70));
    for k in [1.0 / 3.0, 2.0 / 3.0] {
        if let Some((a, b)) = span(&|t| (w * k, h * t)) {
            let x = r.left() + (w * k) as f32;
            let ys = r.top() + (h * a) as f32..=r.top() + (h * b) as f32;
            painter.vline(x + 1.0, ys.clone(), dark);
            painter.vline(x, ys, light);
        }
        if let Some((a, b)) = span(&|t| (w * t, h * k)) {
            let y = r.top() + (h * k) as f32;
            let xs = r.left() + (w * a) as f32..=r.left() + (w * b) as f32;
            painter.hline(xs.clone(), y + 1.0, dark);
            painter.hline(xs, y, light);
        }
    }
}

/// Output-pixel frame the overlay geometry is computed in (any size with
/// the preview's aspect ratio; positions are fractions of it).
fn frame_size(st: &State) -> (f64, f64) {
    (3840.0, (3840.0 / st.preview_aspect.max(0.1) as f64).round())
}

fn overlay_ui_rect(st: &State, spec: &compose::PipSpec, preview: egui::Rect) -> egui::Rect {
    let (w, h) = frame_size(st);
    let [x, y, ow, oh] = compose::overlay_rect(spec, w, h, st.cam_aspect);
    let (sx, sy) = (preview.width() as f64 / w, preview.height() as f64 / h);
    egui::Rect::from_min_size(
        preview.min + vec2((x * sx) as f32, (y * sy) as f32),
        vec2((ow * sx) as f32, (oh * sy) as f32),
    )
}

/// Drag the camera overlay in the preview. It moves live (in the preview
/// and the recording) and snaps to a corner when released near one.
fn drag_overlay(ui: &mut Ui, st: &mut State, preview: egui::Rect) {
    const SNAP: f64 = 0.05;
    let spec = st.settings.pip_spec();
    let ov = overlay_ui_rect(st, &spec, preview);
    let resp = ui.interact(ov, ui.id().with("pip-drag"), Sense::drag());
    let accent = theme::accent();
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(if resp.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
        ui.painter().rect_stroke(ov, CornerRadius::same(4), Stroke::new(1.5, accent), egui::StrokeKind::Outside);
    }
    if resp.dragged() {
        let d = resp.drag_delta();
        let (cx, cy) = ((ov.center().x - preview.min.x) / preview.width(), (ov.center().y - preview.min.y) / preview.height());
        let at = [(cx + d.x / preview.width()).clamp(0.0, 1.0) as f64, (cy + d.y / preview.height()).clamp(0.0, 1.0) as f64];
        st.settings.pip_place = Place::At(at);
        // Show where it would snap.
        let (w, h) = frame_size(st);
        if let Some(c) = compose::snap_corner(&st.settings.pip_spec(), w, h, st.cam_aspect, SNAP) {
            let ghost = overlay_ui_rect(st, &compose::PipSpec { place: Place::Corner(c), ..st.settings.pip_spec() }, preview);
            ui.painter().rect_stroke(ghost, CornerRadius::same(4), Stroke::new(1.0, accent.gamma_multiply(0.7)), egui::StrokeKind::Outside);
        }
        st.apply_pip();
    }
    if resp.drag_stopped() {
        let (w, h) = frame_size(st);
        if let Some(c) = compose::snap_corner(&st.settings.pip_spec(), w, h, st.cam_aspect, SNAP) {
            st.settings.pip_place = Place::Corner(c);
        }
        st.apply_pip();
        let _ = st.settings.save();
    }
}

/// A small icon of `shape` (with the current roundness).
fn shape_icon(ui: &Ui, rect: egui::Rect, shape: Shape, roundness: f64, color: Color32) {
    let c = rect.center();
    let (w, h) = if shape.is_square() { (16.0, 16.0) } else { (22.0, 13.0) };
    let r = egui::Rect::from_center_size(c, vec2(w, h));
    let painter = ui.painter();
    let stroke = Stroke::new(1.5, color);
    match shape {
        Shape::Circle => {
            painter.circle_stroke(c, 8.0, stroke);
        }
        Shape::Squircle => {
            let n = compose::squircle_exponent(roundness);
            let pts: Vec<egui::Pos2> = (0..64)
                .map(|i| {
                    let t = i as f64 / 64.0 * std::f64::consts::TAU;
                    let (ct, s) = (t.cos(), t.sin());
                    let x = ct.signum() * ct.abs().powf(2.0 / n) * 8.0;
                    let y = s.signum() * s.abs().powf(2.0 / n) * 8.0;
                    c + vec2(x as f32, y as f32)
                })
                .collect();
            painter.add(egui::Shape::closed_line(pts, stroke));
        }
        _ => {
            let rad = match shape {
                Shape::Pill => h / 2.0,
                Shape::Rect => 0.0,
                _ => roundness as f32 * h / 2.0,
            };
            painter.rect_stroke(r, CornerRadius::same(rad.round() as u8), stroke, egui::StrokeKind::Middle);
        }
    }
}

/// Camera overlay look and position. Live: also while recording.
fn overlay_controls(ui: &mut Ui, s: &mut Settings) {
    let p = theme::pal(ui);
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let n = Shape::PICKER.len() as f32;
        let bw = ((ui.available_width() - 6.0 * (n - 1.0)) / n).max(28.0);
        for shape in Shape::PICKER {
            let sel = s.pip_shape == shape;
            let (rect, resp) = ui.allocate_exact_size(vec2(bw, 32.0), Sense::click());
            let fill = if sel { theme::accent().gamma_multiply(0.18) } else if resp.hovered() { p.hover } else { Color32::TRANSPARENT };
            ui.painter().rect_filled(rect, CornerRadius::same(7), fill);
            let stroke = if sel { Stroke::new(1.5, theme::accent()) } else { Stroke::new(1.0, p.control_border) };
            ui.painter().rect_stroke(rect, CornerRadius::same(7), stroke, egui::StrokeKind::Inside);
            shape_icon(ui, rect.shrink(2.0), shape, s.pip_roundness, if sel { theme::accent() } else { p.secondary });
            if resp.on_hover_text(shape.label()).clicked() {
                s.pip_shape = shape;
            }
        }
    });
    ui.add_space(4.0);
    // Label column, slider, then a fixed-width value so sliders line up.
    const LABEL_W: f32 = 72.0;
    const VALUE_W: f32 = 40.0;
    let slider = |ui: &mut Ui, value: &mut f64, range: std::ops::RangeInclusive<f64>, fmt: &dyn Fn(f64) -> String, enabled: bool, extra: f32| -> bool {
        ui.spacing_mut().slider_width = (ui.available_width() - VALUE_W - extra - 8.0).max(40.0);
        let changed = ui.add_enabled(enabled, egui::Slider::new(value, range).show_value(false)).changed();
        w::slot(ui, VALUE_W, Align::Max, RichText::new(fmt(*value)).size(SECONDARY + 1.0).color(p.secondary));
        changed
    };
    w::field(ui, "Size", LABEL_W, |ui| {
        let mut pct = s.pip_size * 100.0;
        if slider(ui, &mut pct, 10.0..=50.0, &|v| format!("{v:.0}%"), true, 0.0) {
            s.pip_size = pct.round() / 100.0;
        }
    });
    w::field(ui, "Roundness", LABEL_W, |ui| {
        let mut pct = s.pip_roundness * 100.0;
        let on = s.pip_shape.uses_roundness();
        if slider(ui, &mut pct, 0.0..=100.0, &|v| format!("{v:.0}%"), on, 0.0) {
            s.pip_roundness = pct.round() / 100.0;
        }
    });
    w::field(ui, "Border", LABEL_W, |ui| {
        // The color swatch shares the row.
        let mut b = s.pip_border;
        if slider(ui, &mut b, 0.0..=20.0, &|v| format!("{v:.0} px"), true, 30.0) {
            s.pip_border = b.round();
        }
        ui.add_enabled_ui(s.pip_border > 0.0, |ui| {
            ui.spacing_mut().interact_size = vec2(22.0, 18.0);
            ui.color_edit_button_srgb(&mut s.pip_border_color);
        });
    });
    w::field(ui, "Position", LABEL_W, |ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (c, label, tip) in [
            (Corner::TopLeft, "↖", "Top left"),
            (Corner::TopRight, "↗", "Top right"),
            (Corner::BottomLeft, "↙", "Bottom left"),
            (Corner::BottomRight, "↘", "Bottom right"),
        ] {
            let sel = s.pip_place == Place::Corner(c);
            if ui.add(egui::Button::selectable(sel, label).min_size(vec2(28.0, 24.0)).corner_radius(6)).on_hover_text(tip).clicked() {
                s.pip_place = Place::Corner(c);
            }
        }
        if matches!(s.pip_place, Place::At(_)) {
            ui.label(RichText::new("custom").size(SECONDARY).color(p.secondary));
        }
    });
    w::divider(ui);
    w::row(ui, "Shadow", |ui| w::switch(ui, &mut s.pip_shadow, true));
    w::row(ui, "Mirror", |ui| w::switch(ui, &mut s.mirror, true));
    w::divider(ui);
    w::hint(ui, "Drag the camera in the preview to move it; it snaps to corners.");
    ui.add_space(2.0);
}

fn controls(ui: &mut Ui, st: &mut State) {
    let p = theme::pal(ui);
    let recording = st.recording.is_some();
    ui.horizontal_centered(|ui| {
        // Record / stop: a round button like a camera's.
        let (rect, resp) = ui.allocate_exact_size(vec2(44.0, 44.0), Sense::click());
        let c = rect.center();
        let painter = ui.painter();
        painter.circle_stroke(c, 21.0, Stroke::new(3.0, if resp.hovered() { p.text } else { p.secondary }));
        if st.finishing {
            painter.circle_filled(c, 15.0, p.tertiary);
        } else if recording {
            painter.rect_filled(egui::Rect::from_center_size(c, vec2(18.0, 18.0)), CornerRadius::same(4), RED);
        } else {
            painter.circle_filled(c, 16.0, RED);
        }
        let tip = if recording { "Stop recording (⇧⌘R)" } else { "Start recording (⇧⌘R)" };
        if resp.on_hover_text(tip).clicked() && !st.finishing {
            st.cmds.push(Cmd::ToggleRecording);
        }
        ui.add_space(6.0);
        let paused = st.is_paused();
        if ui
            .add_enabled(recording, egui::Button::new(if paused { "Resume" } else { "Pause" }).min_size(vec2(72.0, 26.0)))
            .clicked()
        {
            st.cmds.push(Cmd::TogglePause);
        }
        ui.add_space(10.0);
        let clock = if recording { st.clock() } else { "00:00".into() };
        let color = if paused { p.secondary } else if recording { RED } else { p.tertiary };
        ui.label(RichText::new(clock).font(egui::FontId::monospace(22.0)).color(color));
        ui.add_space(16.0);
        // The audio mixer: room is left for the buttons on the right.
        let width = (ui.available_width() - 210.0).clamp(250.0, 480.0);
        let mut s = st.settings.clone();
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            channel(ui, "System", st.meters[0], s.system_audio, &mut s.system_gain_db, &mut s.system_muted, width);
            channel(ui, "Mic", st.meters[1], s.mic_enabled, &mut s.mic_gain_db, &mut s.mic_muted, width);
        });
        if s != st.settings {
            st.settings = s;
            // At once, not on the next tick: the meters and the file follow
            // the fader while it moves.
            st.apply_volumes();
            let _ = st.settings.save();
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Open Folder").clicked() {
                st.cmds.push(Cmd::OpenFolder);
            }
            if st.last_file.is_some() && ui.button("Reveal Last").clicked() {
                st.cmds.push(Cmd::RevealLast);
            }
        });
    });
}

/// One channel of the audio mixer: the source's name, mute, a level meter
/// over its fader, and the level in dB (click to type one).
/// Changes apply live, also while recording.
fn channel(ui: &mut Ui, label: &str, m: Meter, on: bool, db: &mut f32, muted: &mut bool, width: f32) {
    const LABEL_W: f32 = 44.0;
    const VALUE_W: f32 = 62.0;
    let p = theme::pal(ui);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        w::slot(ui, LABEL_W, Align::Min, RichText::new(label).size(SECONDARY).color(p.secondary));
        let tip = if *muted { format!("Unmute {label}") } else { format!("Mute {label}") };
        w::mute_button(ui, muted, on).on_hover_text(tip);
        let bar = (width - LABEL_W - 22.0 - VALUE_W - 3.0 * 6.0).max(80.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            meter(ui, m, on, *muted, bar);
            w::fader(ui, db, bar, on, !*muted)
                .on_hover_text(format!("{label} level: drag, scroll for fine steps, double-click for 0 dB"));
        });
        ui.allocate_ui_with_layout(vec2(VALUE_W, 22.0), Layout::right_to_left(Align::Center), |ui| {
            if !on {
                ui.label(RichText::new("Off").size(SECONDARY).color(p.tertiary));
                return;
            }
            ui.spacing_mut().interact_size.x = VALUE_W;
            ui.spacing_mut().button_padding.x = 4.0;
            let value = egui::DragValue::new(db)
                .range(MIN_DB..=MAX_DB)
                .speed(0.1)
                .custom_formatter(|v, _| db_text(v as f32))
                .custom_parser(parse_db);
            ui.add(value).on_hover_text("Level in dB: click to type, drag to adjust");
        });
    });
}

/// A fader level: "-6.0 dB", "+3.0 dB", "-∞ dB" at the bottom.
fn db_text(db: f32) -> String {
    match db {
        d if d <= MIN_DB => "-∞ dB".into(),
        d if d.abs() < 0.05 => "0.0 dB".into(),
        d => format!("{d:+.1} dB"),
    }
}

/// A typed level: "-6", "-6 dB", "+3.5", or "-inf" / "-∞" / "off" for
/// silence (the range clamps the rest).
fn parse_db(text: &str) -> Option<f64> {
    let t = text.trim().to_lowercase().replace('−', "-");
    match t.trim_end_matches("db").trim() {
        "-inf" | "-∞" | "off" => Some(MIN_DB as f64),
        t => t.parse().ok(),
    }
}

/// Horizontal peak meter, -60..0 dBFS, green/yellow/red with a peak tick;
/// grey while the source is muted (it still shows the level).
fn meter(ui: &mut Ui, m: Meter, on: bool, muted: bool, width: f32) {
    let p = theme::pal(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 6.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(2), p.control);
    if !on {
        return;
    }
    let frac = |db: f32| ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let x = |f: f32| rect.left() + rect.width() * f;
    let level = frac(m.db);
    let zones = if muted {
        [p.tertiary; 3]
    } else {
        [Color32::from_rgb(0x34, 0xc7, 0x59), Color32::from_rgb(0xff, 0xcc, 0x00), RED]
    };
    for (lo, hi, col) in [(0.0, frac(-18.0), zones[0]), (frac(-18.0), frac(-6.0), zones[1]), (frac(-6.0), 1.0, zones[2])] {
        let hi = hi.min(level);
        if hi > lo {
            let r = egui::Rect::from_x_y_ranges(x(lo)..=x(hi), rect.y_range());
            painter.rect_filled(r, CornerRadius::same(2), col);
        }
    }
    if m.peak_db > -60.0 {
        let px = x(frac(m.peak_db));
        painter.vline(px, rect.y_range(), Stroke::new(2.0, if muted { p.secondary } else { p.text }));
    }
}

/// Mic choices; a saved mic that isn't connected stays listed as such.
fn mic_options(st: &State, s: &Settings) -> Vec<(Option<String>, String)> {
    let mut mics: Vec<(Option<String>, String)> = vec![(None, "Default microphone".into())];
    mics.extend(st.mics.iter().map(|d| (Some(d.id.clone()), d.name.clone())));
    if let Some(id) = &s.mic
        && !st.mics.iter().any(|d| &d.id == id)
    {
        let name = s.mic_name.clone().unwrap_or_else(|| id.clone());
        mics.push((Some(id.clone()), format!("{name} (not connected)")));
    }
    mics
}

/// Display name of the chosen mic (None for the system default).
fn mic_label(mics: &[(Option<String>, String)], id: &Option<String>) -> Option<String> {
    id.as_ref().and(mics.iter().find(|(v, _)| v == id).map(|(_, l)| l.trim_end_matches(" (not connected)").to_string()))
}

fn combo<T: Clone + PartialEq>(ui: &mut Ui, id: &str, value: &mut T, options: &[(T, String)], enabled: bool) -> bool {
    let current = options.iter().find(|(v, _)| v == value).map(|(_, l)| l.clone()).unwrap_or_default();
    let mut changed = false;
    // An explicit full-width slot: laid out bare, a combo with a short
    // label can come out narrower than the row.
    let full = ui.available_width();
    ui.allocate_ui_with_layout(vec2(full, 24.0), Layout::top_down(Align::Min), |ui| {
        ui.add_enabled_ui(enabled, |ui| {
            let resp = egui::ComboBox::from_id_salt(id)
                .width(full)
                .truncate()
                .icon(w::popup_chevrons)
                .selected_text(current.clone())
                .show_ui(ui, |ui| {
                    for (v, label) in options {
                        if ui.selectable_label(v == value, label).clicked() && v != value {
                            *value = v.clone();
                            changed = true;
                        }
                    }
                });
            // Long names are cut to fit; show the whole one on hover.
            resp.response.on_hover_text(current);
        });
    });
    changed
}

fn sources(ui: &mut Ui, st: &mut State) {
    let p = theme::pal(ui);
    let recording = st.recording.is_some() || st.finishing;
    let idle = !recording;
    let mut s = st.settings.clone();

    w::header(ui, Icon::Scene, "Scene");
    // While recording, only scenes the running session supports.
    let scenes: Vec<(Scene, &str, bool, &str)> = Scene::ALL
        .into_iter()
        .map(|scene| {
            let label = match scene {
                Scene::Screen => "Screen",
                Scene::ScreenCam => "Screen + Cam",
                Scene::Cam => "Camera",
            };
            (scene, label, true, "")
        })
        .collect();
    // A camera scene in a recording without a camera starts the camera
    // first, and the scene changes once it shows a picture.
    if w::segmented(ui, &mut s.scene, &scenes)
        && st.can_switch_live(s.scene)
        && let Some(r) = &st.recording
    {
        r.set_scene(s.scene);
    }
    cover_controls(ui, st, &mut s);

    w::header(ui, Icon::Display, "Screen");
    w::card(ui, |ui| {
        let mut displays: Vec<(usize, String)> = st.displays.iter().enumerate().map(|(i, d)| (i + 1, d.clone())).collect();
        if s.display == 0 {
            displays.push((0, "Your display (not connected)".into()));
        }
        combo(ui, "display", &mut s.display, &displays, idle);
        let mut targets: Vec<(Option<u32>, String)> = vec![(None, "Entire display".into())];
        targets.extend(st.windows.iter().map(|(id, l)| (Some(*id), l.clone())));
        ui.horizontal(|ui| {
            let bw = 26.0;
            ui.allocate_ui(vec2(ui.available_width() - bw - ui.spacing().item_spacing.x, 24.0), |ui| {
                combo(ui, "window", &mut s.window, &targets, idle);
            });
            // Tight padding so the button is exactly `bw` wide: a wider row
            // would widen every card below it.
            ui.spacing_mut().button_padding.x = 4.0;
            if ui.add_enabled(idle, egui::Button::new("↻").min_size(vec2(bw, 24.0))).on_hover_text("Refresh windows and devices").clicked() {
                st.refresh_devices = true;
            }
        });
        // Only a display capture can leave things out.
        if s.window.is_none() {
            w::divider(ui);
            hide_controls(ui, st, &mut s);
        }
    });

    w::header(ui, Icon::Camera, "Camera");
    w::card(ui, |ui| {
        let mut cams: Vec<(Option<String>, String)> = vec![(None, "Default camera".into())];
        cams.extend(st.cameras.iter().map(|d| (Some(d.id.clone()), d.name.clone())));
        combo(ui, "camera", &mut s.camera, &cams, idle && s.scene.uses_cam());
        if s.scene.uses_cam() {
            w::field(ui, "Resolution", 72.0, |ui| resolution_picker(ui, &mut s.camera_resolution, idle));
        } else {
            w::hint(ui, "Pick a camera scene to use the webcam.");
        }
    });
    if s.scene.uses_cam() {
        w::header(ui, Icon::Adjust, "Camera Adjustments");
        w::card(ui, |ui| camera_adjustments(ui, st, &mut s));
    }
    if s.scene == Scene::ScreenCam {
        w::header(ui, Icon::Overlay, "Camera Overlay");
        w::card(ui, |ui| overlay_controls(ui, &mut s));
    }

    w::header(ui, Icon::Audio, "Audio");
    w::card(ui, |ui| {
        w::row(ui, "System audio", |ui| w::switch(ui, &mut s.system_audio, idle));
        w::divider(ui);
        w::row(ui, "Microphone", |ui| w::switch(ui, &mut s.mic_enabled, idle));
        let mics = mic_options(st, &s);
        if combo(ui, "mic", &mut s.mic, &mics, idle && s.mic_enabled) {
            s.mic_name = mic_label(&mics, &s.mic);
        }
    });

    w::header(ui, Icon::Output, "Output");
    w::card(ui, |ui| {
        let codec = s.codec.map_or("Auto".to_string(), |c| format!("{c:?}").replace("H264", "H.264").replace("Hevc", "HEVC").replace("Prores", "ProRes 422"));
        let value = |ui: &mut Ui, text: String| {
            ui.add(egui::Label::new(RichText::new(&text).color(p.secondary)).truncate()).on_hover_text(text);
        };
        w::row(ui, "Format", |ui| value(ui, format!("{} · {} fps", s.resolution.to_uppercase(), s.fps)));
        w::divider(ui);
        w::row(ui, "Codec", |ui| value(ui, format!("{codec} · .{}", s.container)));
        w::divider(ui);
        w::row(ui, "Folder", |ui| value(ui, tilde(&s.output_dir)));
        w::divider(ui);
        if let Some(left) = st.disk_left {
            let low = left < 30.0 * 60.0;
            w::row(ui, "Space for", |ui| {
                let text = if left < 60.0 { "Disk full".to_string() } else { format!("{} of recording", crate::disk::duration(left)) };
                ui.label(RichText::new(text).color(if low { RED } else { p.secondary }))
            })
            .on_hover_text("At least this long at these settings. A quiet screen takes less room. Rec saves the file and stops before the disk is full.");
            w::divider(ui);
        }
        separate_controls(ui, &mut s, idle);
    });

    live_controls(ui, st, &mut s);

    if s != st.settings {
        st.settings = s;
        // Camera adjustments and hidden windows follow at once.
        st.apply_camera();
        st.apply_hide();
        let _ = st.settings.save();
    }
}

/// The cards that cover the picture: "Starting soon" and "Be right back".
fn cover_controls(ui: &mut Ui, st: &mut State, s: &mut Settings) {
    use super::Cover;
    let p = theme::pal(ui);
    ui.add_space(8.0);
    w::card(ui, |ui| {
        ui.horizontal(|ui| {
            let width = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
            let soon = matches!(st.cover, Some(Cover::Soon(_)));
            let back = st.cover == Some(Cover::Back);
            for (on, label, tip) in [(soon, "Starting soon", "A card with a countdown"), (back, "Be right back", "A card for a break (⇧⌘B while streaming)")] {
                let b = egui::Button::selectable(on, label).frame_when_inactive(true).min_size(vec2(width, 26.0));
                if ui.add_sized(vec2(width, 26.0), b).on_hover_text(tip).clicked() {
                    let next = match (on, label == "Starting soon") {
                        (true, _) => None,
                        (_, true) => Some(st.soon()),
                        (_, false) => Some(Cover::Back),
                    };
                    st.cmds.push(Cmd::Cover(next));
                }
            }
        });
        if st.cover.is_some() {
            w::hint(ui, "Viewers see the card, and your mic is off. Click it again to go back.");
        }
        let edit = egui::CollapsingHeader::new(RichText::new("Words and countdown").size(SECONDARY).color(p.secondary)).id_salt("cards");
        edit.show_unindented(ui, |ui| {
            let line = |ui: &mut Ui, label: &str, text: &mut String, hint: &str| {
                w::field(ui, label, 72.0, |ui| {
                    ui.add(egui::TextEdit::singleline(text).hint_text(hint).char_limit(80).margin(vec2(8.0, 4.0)).desired_width(ui.available_width()));
                });
            };
            line(ui, "Start", &mut s.soon_title, "Starting soon");
            w::field(ui, "Counts", 72.0, |ui| {
                ui.spacing_mut().slider_width = (ui.available_width() - 58.0).max(40.0);
                ui.add(egui::Slider::new(&mut s.soon_minutes, 0..=30).show_value(false));
                let text = if s.soon_minutes == 0 { "Off".to_string() } else { format!("{} min", s.soon_minutes) };
                w::slot(ui, 50.0, Align::Max, RichText::new(text).size(SECONDARY + 1.0).color(p.secondary));
            });
            line(ui, "Break", &mut s.back_title, "Be right back");
            line(ui, "", &mut s.back_line, "A line under it (optional)");
        });
        w::divider(ui);
        w::row(ui, "Go live behind a card", |ui| w::switch(ui, &mut s.start_with_card, true))
            .on_hover_text("Go Live starts with \"Starting soon\", so nobody sees your screen until you're ready");
    });
}

/// Apps and windows left out of the recording while they stay on screen,
/// such as a script to read from. Changes apply live, also while recording,
/// to the preview, the file and streams.
fn hide_controls(ui: &mut Ui, st: &mut State, s: &mut Settings) {
    use crate::settings::HiddenWindow;
    let p = theme::pal(ui);
    w::subhead(ui, "Hide from recording", None);
    // Every row is drawn, then the one whose Show was clicked goes.
    let mut show_app = None;
    for (i, a) in s.hidden_apps.iter().enumerate() {
        if hidden_row(ui, &a.name, "App", "Every window of this app, and its sound") {
            show_app = Some(i);
        }
    }
    let mut show_window = None;
    for (i, h) in s.hidden_windows.iter().enumerate() {
        if hidden_row(ui, &h.label, "Window", "This window only; its app's sound stays in") {
            show_window = Some(i);
        }
    }
    if let Some(i) = show_app {
        s.hidden_apps.remove(i);
    }
    if let Some(i) = show_window {
        s.hidden_windows.remove(i);
    }
    let apps: Vec<_> = st.hideable_apps.iter().filter(|a| !s.hidden_apps.contains(a)).cloned().collect();
    let windows: Vec<_> =
        st.hideable_windows.iter().filter(|(id, _)| !s.hidden_windows.iter().any(|h| h.id == *id)).cloned().collect();
    let full = ui.available_width();
    let opened = ui
        .allocate_ui_with_layout(vec2(full, 24.0), Layout::top_down(Align::Min), |ui| {
            egui::ComboBox::from_id_salt("hide")
                .width(full)
                .truncate()
                .icon(w::popup_chevrons)
                .selected_text(RichText::new("Hide an app or window…").color(p.secondary))
                .show_ui(ui, |ui| {
                    let group = |ui: &mut Ui, title: &str| {
                        ui.label(RichText::new(title).font(theme::semibold(SECONDARY)).color(p.secondary));
                    };
                    group(ui, "Apps");
                    for a in &apps {
                        if ui.selectable_label(false, &a.name).clicked() {
                            s.hidden_apps.push(a.clone());
                        }
                    }
                    ui.separator();
                    group(ui, "Windows");
                    for (id, label) in &windows {
                        if ui.selectable_label(false, label).clicked() {
                            s.hidden_windows.push(HiddenWindow { id: *id, label: label.clone() });
                        }
                    }
                })
                .response
                .clicked()
        })
        .inner;
    // Opening the menu lists apps and windows opened since the last look.
    if opened {
        st.refresh_devices = true;
    }
    if s.hidden_apps.is_empty() && s.hidden_windows.is_empty() {
        w::hint(ui, "Read a script or notes while you record: what you hide stays on your screen but not in the recording.");
    }
}

/// A hidden app or window: its name, what it is, and Show to record it
/// again. True when Show was clicked.
fn hidden_row(ui: &mut Ui, label: &str, kind: &str, tip: &str) -> bool {
    let width = ui.available_width();
    ui.allocate_ui_with_layout(vec2(width, w::ROW_H), Layout::right_to_left(Align::Center), |ui| {
        ui.set_min_size(vec2(width, w::ROW_H));
        let show = ui.button("Show").on_hover_text("Record it again").clicked();
        w::tag(ui, kind, false, tip);
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.add(egui::Label::new(label).truncate()).on_hover_text(label);
        });
        show
    })
    .inner
}

/// 720p or 1080p from the camera (a new capture session: not while
/// recording).
fn resolution_picker(ui: &mut Ui, res: &mut CamResolution, enabled: bool) -> bool {
    let opts: Vec<(CamResolution, &str, bool, &str)> =
        CamResolution::ALL.iter().map(|r| (*r, r.label(), enabled, "Stop recording to change the camera's resolution")).collect();
    w::segmented(ui, res, &opts)
}

/// A value for the camera sliders: signed, with "0" for neutral.
fn signed(v: f64, decimals: usize, unit: &str) -> String {
    if v.abs() < 0.5 * 10f64.powi(-(decimals as i32)) {
        return format!("0{unit}");
    }
    format!("{v:+.decimals$}{unit}")
}

/// The picture settings of the camera in use (or selected): Rec's software
/// adjustments, the camera's own hardware controls when it has any, the
/// preview guides, and presets. Live: also while recording.
fn camera_adjustments(ui: &mut Ui, st: &State, s: &mut Settings) {
    let p = theme::pal(ui);
    let Some(name) = st.look_camera() else {
        w::hint(ui, "No camera connected.");
        return;
    };
    let saved = s.look(&name);
    let mut lk = saved.clone();
    // The hardware controls belong to the camera that is running.
    let hw = st.uvc.snapshot();
    let running = st.camera_in_use.as_ref().filter(|(id, _)| hw.camera.as_deref() == Some(id.as_str())).is_some();
    const LABEL_W: f32 = 76.0;
    const VALUE_W: f32 = 50.0;
    let slider = |ui: &mut Ui, value: &mut f64, range: std::ops::RangeInclusive<f64>, step: f64, text: String, enabled: bool, tip: &str| -> bool {
        ui.spacing_mut().slider_width = (ui.available_width() - VALUE_W - 8.0).max(40.0);
        let resp = ui.add_enabled(enabled, egui::Slider::new(value, range).step_by(step).show_value(false));
        let resp = if tip.is_empty() {
            resp
        } else if enabled {
            resp.on_hover_text(tip)
        } else {
            resp.on_disabled_hover_text(tip)
        };
        w::slot(ui, VALUE_W, Align::Max, RichText::new(text).size(SECONDARY + 1.0).color(p.secondary));
        resp.changed()
    };

    w::subhead(ui, "Picture", Some(("Rec", true, "Adjusted by Rec: in the preview, the recording and the stream")));
    let a = &mut lk.adjust;
    w::field(ui, "White bal.", LABEL_W, |ui| {
        let t = a.temperature;
        let tip = "White balance in kelvin. 5600 K keeps the camera's color; lower is cooler, higher is warmer, as on a camera.";
        slider(ui, &mut a.temperature, look::KELVIN, 50.0, format!("{t:.0} K"), true, tip)
    });
    w::field(ui, "Tint", LABEL_W, |ui| {
        let t = a.tint;
        slider(ui, &mut a.tint, look::TINT, 1.0, signed(t, 0, ""), true, "Green (left) to magenta (right)")
    });
    w::field(ui, "Exposure", LABEL_W, |ui| {
        let e = a.exposure;
        slider(ui, &mut a.exposure, look::EXPOSURE, 0.1, signed(e, 1, " EV"), true, "In stops, applied by Rec")
    });
    for (label, v) in [("Brightness", &mut a.brightness), ("Contrast", &mut a.contrast), ("Saturation", &mut a.saturation)] {
        w::field(ui, label, LABEL_W, |ui| {
            let x = *v;
            slider(ui, v, look::PERCENT, 1.0, signed(x, 0, ""), true, "")
        });
    }
    w::field(ui, "Sharpness", LABEL_W, |ui| {
        let x = a.sharpness;
        slider(ui, &mut a.sharpness, look::SHARPNESS, 0.5, signed(x, 1, ""), true, "Below 0 softens, above 0 sharpens")
    });
    w::field(ui, "Denoise", LABEL_W, |ui| {
        let x = a.noise_reduction;
        let text = if x == 0.0 { "Off".into() } else { format!("{x:.1}") };
        slider(ui, &mut a.noise_reduction, look::NOISE, 0.5, text, true, "Noise reduction on top of the camera's own")
    });
    if running && hw.usb {
        w::hint(ui, "Rec can't set shutter speed or ISO over USB. Use Exposure instead.");
    }

    // Hardware controls the camera answers for.
    let mut hw_sets: Vec<(Control, i32)> = vec![];
    // An error (the camera couldn't be opened) shows here too.
    if running && (hw.probing || !hw.controls.is_empty() || hw.error.is_some()) {
        w::divider(ui);
        w::subhead(ui, "Lens", Some(("Camera", false, "Set on the camera itself over USB")));
        if hw.probing {
            w::hint(ui, "Reading the camera's controls…");
        }
        let auto = hw.get(Control::FocusAuto).map(|c| c.range.cur != 0);
        for c in Control::ALL {
            let Some(cs) = hw.get(c) else { continue };
            let r = cs.range;
            let mut v = r.cur as f64;
            let changed = match c {
                Control::FocusAuto => {
                    let mut on = r.cur != 0;
                    let resp = w::row(ui, "Autofocus", |ui| w::switch(ui, &mut on, true));
                    v = if on { 1.0 } else { 0.0 };
                    resp.changed()
                }
                _ => {
                    let (label, text, enabled) = match c {
                        // 100 is 1x on cameras whose zoom starts there.
                        Control::Zoom if r.min > 0 => ("Zoom", format!("{:.1}x", v / r.min as f64), true),
                        Control::Zoom => ("Zoom", format!("{v:.0}"), true),
                        Control::Roll => ("Roll", format!("{v:+.0}°").replace("+0°", "0°"), true),
                        _ => ("Focus", format!("{v:.0}"), auto != Some(true)),
                    };
                    let tip = match c {
                        Control::Focus if enabled => "Manual focus position (experimental)",
                        Control::Focus => "Turn off autofocus to focus by hand",
                        _ => "",
                    };
                    w::field(ui, label, LABEL_W, |ui| slider(ui, &mut v, r.min as f64..=r.max as f64, r.step as f64, text, enabled, tip))
                }
            };
            if changed && v.round() as i32 != r.cur {
                hw_sets.push((c, v.round() as i32));
            }
        }
        if let Some(e) = &hw.error {
            ui.add(egui::Label::new(RichText::new(e).size(SECONDARY).color(RED)).wrap());
        }
    }
    for &(c, v) in &hw_sets {
        st.uvc.set(c, v);
        lk.hardware.insert(c, v);
        if c == Control::FocusAuto && v != 0 {
            lk.hardware.remove(&Control::Focus);
        }
    }

    w::divider(ui);
    w::subhead(ui, "Guides", Some(("Preview", false, "Shown in the preview only, never recorded or streamed")));
    w::row(ui, "Zebras", |ui| w::switch(ui, &mut lk.zebras, true)).on_hover_text("Stripes over overexposed areas (95% and up)");
    w::row(ui, "Thirds grid", |ui| w::switch(ui, &mut lk.grid, true));

    w::divider(ui);
    // Presets share a row: the 5600 K one takes what the 5000 K one leaves.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let small = 64.0;
        let presets = [("Osmo studio (5600K)", 5600.0, ui.available_width() - small - 6.0), ("5000K", 5000.0, small)];
        for (label, k, width) in presets {
            let tip = format!("White balance {k:.0} K, sharpness -1, autofocus, zebras and grid on; noise reduction off (Rec can't lower the camera's own). Zoom and roll stay.");
            if ui.add(egui::Button::new(label).min_size(vec2(width, 24.0))).on_hover_text(tip).clicked() {
                lk = lk.osmo_studio(k);
                if running && hw.get(Control::FocusAuto).is_some() {
                    st.uvc.set(Control::FocusAuto, 1);
                }
            }
        }
    });
    let can_reset = lk != CameraLook::default() || (running && !hw.controls.is_empty());
    w::row(ui, "Defaults", |ui| {
        let tip = "Back to the camera's own picture: Rec's adjustments off, the camera's controls to their defaults, guides off";
        if ui.add_enabled(can_reset, egui::Button::new("Reset")).on_hover_text(tip).clicked() {
            lk = CameraLook::default();
            if running {
                st.uvc.reset();
            }
        }
    });
    if lk != saved {
        s.set_look(&name, lk);
    }
}

fn bytes_text(b: usize) -> String {
    if b >= 1 << 30 { format!("{:.1} GB", b as f64 / (1u64 << 30) as f64) } else { format!("{:.0} MB", b as f64 / (1u64 << 20) as f64) }
}

/// Separate files: the screen and the camera each in a file of its own,
/// with the composed video too if wanted. It needs a camera scene.
fn separate_controls(ui: &mut Ui, s: &mut Settings, idle: bool) {
    use crate::separate::Files;
    let cam = s.scene.uses_cam();
    let mut separate = s.files.separate();
    let mut composed = s.files == Files::Both;
    w::row(ui, "Separate files", |ui| w::switch(ui, &mut separate, idle && cam))
        .on_hover_text("Record the screen and the camera to two files, in sync, to edit apart");
    if !cam {
        w::hint(ui, "Pick a camera scene to record the camera separately.");
    } else if separate {
        w::hint(ui, "NAME-screen.mov and NAME-camera.mov start and stop together.");
        w::divider(ui);
        w::row(ui, "Composed video too", |ui| w::switch(ui, &mut composed, idle));
    }
    s.files = match (separate, composed) {
        (false, _) => Files::Composed,
        (true, false) => Files::Separate,
        (true, true) => Files::Both,
    };
}

/// Replay buffer and streaming: both use the shared live encode and run
/// with or without a recording.
fn live_controls(ui: &mut Ui, st: &mut State, s: &mut Settings) {
    let p = theme::pal(ui);
    w::header(ui, Icon::Replay, "Replay Buffer");
    w::card(ui, |ui| {
        w::row(ui, "Keep recent footage", |ui| w::switch(ui, &mut s.replay_enabled, true));
        w::field(ui, "Length", 72.0, |ui| {
            ui.spacing_mut().slider_width = (ui.available_width() - 48.0).max(40.0);
            ui.add(egui::Slider::new(&mut s.replay_secs, 15..=300).step_by(5.0).show_value(false));
            w::slot(ui, 40.0, Align::Max, RichText::new(format!("{} s", s.replay_secs)).size(SECONDARY + 1.0).color(p.secondary));
        });
        if let Some((held, bytes)) = st.replay_stats {
            w::divider(ui);
            ui.horizontal(|ui| {
                let tip = match st.replay_hotkey {
                    Some(true) => "Save the buffer to an MP4 without stopping (⇧⌘S)",
                    _ => "Save the buffer to an MP4 without stopping (⇧⌘S unavailable)",
                };
                if ui.add_enabled(held > 0.0, egui::Button::new("Save Replay")).on_hover_text(tip).clicked() {
                    st.cmds.push(Cmd::SaveReplay);
                }
                ui.label(RichText::new(format!("{held:.0} s · {} in memory", bytes_text(bytes))).size(SECONDARY).color(p.secondary));
            });
        }
    });

    w::header(ui, Icon::Stream, "Stream");
    w::card(ui, |ui| stream_controls(ui, st, s));
}

/// Every destination with a switch, and under each one that's on, its key
/// (or, while live, its status). One Go Live starts them all.
fn stream_controls(ui: &mut Ui, st: &mut State, s: &mut Settings) {
    let p = theme::pal(ui);
    let live = st.streaming();
    let mut on = 0;
    // Why Go Live can't start yet.
    let mut blocker: Option<String> = None;
    let mut remove = None;
    let busy = live || st.going_live;
    // A destination was turned on or off while live.
    let mut changed = false;
    title_field(ui, st, s);
    for (i, d) in s.stream_dests.iter_mut().enumerate() {
        if i > 0 {
            w::divider(ui);
        }
        let url = d.url();
        let x = d.dest == "x";
        if d.is_service() {
            let before = d.enabled;
            w::row(ui, &d.name(), |ui| w::switch(ui, &mut d.enabled, !st.going_live));
            changed |= live && d.enabled != before && (before || st.can_stream_to(d));
        } else {
            let width = ui.available_width();
            ui.allocate_ui_with_layout(vec2(width, w::ROW_H), Layout::right_to_left(Align::Center), |ui| {
                let before = d.enabled;
                w::switch(ui, &mut d.enabled, !st.going_live);
                changed |= live && d.enabled != before && (before || st.can_stream_to(d));
                if ui.add_enabled(!live, egui::Button::new("×").min_size(vec2(24.0, 24.0))).on_hover_text("Remove this server").clicked() {
                    remove = Some(i);
                }
                ui.add_enabled(
                    !live,
                    egui::TextEdit::singleline(&mut d.dest)
                        .id_salt(("stream-url", i))
                        .hint_text("rtmp://… or https://…/whip")
                        .margin(vec2(8.0, 4.0))
                        .desired_width(ui.available_width()),
                );
            });
        }
        if !d.enabled {
            continue;
        }
        on += 1;
        let running = st.streams.iter().find(|x| x.dest == *d);
        if live && (running.is_some() || st.going_live) {
            stream_status(ui, running);
            if x && running.is_some_and(|r| r.starting_on_x()) {
                w::hint(ui, "X has the video. Starting the broadcast…");
            } else if x && !st.accounts.signed_in(Service::X) {
                x_studio(ui, "X shows it once you press Go Live in Live Studio.");
            }
            continue;
        }
        if x && !st.accounts.signed_in(Service::X) {
            x_studio(ui, "Make a source in Live Studio, then copy its server URL and key.");
            let usual = crate::live::destination_url("x");
            let mut server = url.clone();
            let field = egui::TextEdit::singleline(&mut server).id_salt("x-server").margin(vec2(8.0, 4.0)).desired_width(ui.available_width());
            if ui.add(field).on_hover_text("The source's server (RTMPS) URL. Sources from before November 2026 have another one.").changed() {
                d.server = if server.trim() == usual { String::new() } else { server };
            }
        }
        if url.is_empty() {
            blocker.get_or_insert_with(|| "Enter the server's URL".into());
            continue;
        }
        // With a signed-in account Rec fetches the key itself.
        if let Some(service) = Service::of(&d.dest)
            && account_row(ui, st, service, !busy)
        {
            if service == Service::YouTube {
                w::field(ui, "Visible to", 72.0, |ui| {
                    let opts: Vec<(Visibility, String)> = Visibility::ALL.iter().map(|(v, l)| (*v, l.to_string())).collect();
                    combo(ui, "visibility", &mut s.youtube_visibility, &opts, !busy);
                });
            }
            if service == Service::X {
                w::row(ui, "Announce in a post", |ui| w::switch(ui, &mut s.x_post, !busy)).on_hover_text("X posts a link to the stream from your account");
            }
            continue;
        }
        // The key goes to the Keychain (per destination URL), never to settings.
        let whip = url.starts_with("http");
        if st.has_stream_key(&url) {
            let width = ui.available_width();
            ui.allocate_ui_with_layout(vec2(width, 24.0), Layout::left_to_right(Align::Center), |ui| {
                ui.label(RichText::new("Stream key in Keychain").size(SECONDARY).color(p.secondary));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Remove").clicked() {
                        st.delete_stream_key(&url);
                    }
                });
            });
        } else {
            if !whip {
                blocker.get_or_insert_with(|| format!("Save the stream key for {}", d.name()));
            }
            ui.horizontal(|ui| {
                let bw = 52.0;
                let input = st.key_inputs.entry(url.clone()).or_default();
                ui.add_sized(
                    vec2(ui.available_width() - bw - ui.spacing().item_spacing.x, 24.0),
                    egui::TextEdit::singleline(input)
                        .id_salt(("stream-key", i))
                        .password(true)
                        .margin(vec2(8.0, 4.0))
                        .hint_text(if whip { "Token (if the server needs one)" } else { "Stream key" }),
                );
                if ui.add_enabled(!input.trim().is_empty(), egui::Button::new("Save").min_size(vec2(bw, 24.0))).clicked() {
                    st.save_stream_key(&url);
                    changed |= live;
                }
            });
        }
    }
    if let Some(i) = remove {
        s.stream_dests.remove(i);
    }
    if changed {
        st.cmds.push(Cmd::SyncStreams);
    }
    w::divider(ui);
    if ui.add_enabled(!live, egui::Button::new("+ Add Server")).on_hover_text("Another platform's RTMP or RTMPS server, or a WHIP endpoint").clicked() {
        s.stream_dests.push(StreamDest::new("", true));
    }
    w::divider(ui);
    w::row(ui, "Record when I go live", |ui| w::switch(ui, &mut s.record_streams, !live))
        .on_hover_text("Go Live also starts a recording, and Stop Streaming stops and saves it");
    w::divider(ui);
    let ready = on > 0 && blocker.is_none();
    // Rows with the same server are one stream.
    let n = s.stream_urls().len();
    let label = match (live, n) {
        (true, _) => "Stop Streaming".to_string(),
        _ if st.going_live => "Going live… (click to cancel)".to_string(),
        (false, n) if n > 1 => format!("Go Live on {n} Destinations"),
        _ => "Go Live".to_string(),
    };
    let (fill, fg) = if live {
        (RED, Color32::WHITE)
    } else if ready {
        (theme::accent(), Color32::WHITE)
    } else {
        (p.control, p.secondary)
    };
    // Growable atoms on both sides center the label.
    let b = egui::Button::new((egui::Atom::grow(), RichText::new(label).font(theme::semibold(BODY)).color(fg), egui::Atom::grow())).fill(fill).corner_radius(7).min_size(vec2(ui.available_width(), 28.0));
    let resp = ui.add_enabled(live || ready, b);
    let resp = if ready || live { resp } else { resp.on_disabled_hover_text(blocker.unwrap_or_else(|| "Turn on a destination".into())) };
    if resp.clicked() {
        st.cmds.push(Cmd::ToggleStream);
    }
    if n > 0 {
        w::hint(ui, &quality_text(s));
    }
}

/// What each destination gets, and what that takes to upload.
fn quality_text(s: &Settings) -> String {
    let show = |c: &crate::live::LiveConfig| format!("{}p {} {:.0} Mb/s", c.height, if c.hevc { "HEVC" } else { "H.264" }, c.bitrate as f64 / 1e6);
    let mut groups: Vec<(crate::live::LiveConfig, Vec<String>)> = vec![];
    for d in s.stream_targets() {
        let c = s.live_config_for(&d);
        match groups.iter_mut().find(|g| g.0 == c) {
            Some(g) => g.1.push(d.name()),
            None => groups.push((c, vec![d.name()])),
        }
    }
    let each = match groups.as_slice() {
        [(c, _)] => format!("Up to {}.", show(c)),
        _ => groups.iter().map(|(c, names)| format!("{}: up to {}.", names.join(", "), show(c))).collect::<Vec<_>>().join(" "),
    };
    format!("{each} Your upload needs about {:.0} Mb/s.", (s.upload_rate() as f64 * 1.2 / 1e6).ceil())
}

/// The stream's title, when an account can set it. While live, a changed
/// title is sent with Update.
fn title_field(ui: &mut Ui, st: &mut State, s: &mut Settings) {
    let used = |d: &StreamDest| d.enabled && Service::of(&d.dest).is_some_and(|a| st.accounts.signed_in(a));
    if !s.stream_dests.iter().any(used) {
        return;
    }
    let changed = st.streaming() && s.stream_title.trim() != st.title_sent && !s.stream_title.trim().is_empty();
    ui.horizontal(|ui| {
        let bw = if changed { 62.0 } else { 0.0 };
        let gap = if changed { ui.spacing().item_spacing.x } else { 0.0 };
        let field = egui::TextEdit::singleline(&mut s.stream_title).id_salt("stream-title").margin(vec2(8.0, 4.0)).hint_text("Stream title").char_limit(140);
        ui.add_sized(vec2(ui.available_width() - bw - gap, 24.0), field).on_hover_text("The title on every platform you are signed in to (YouTube keeps the first 100 characters)");
        if changed && ui.add(egui::Button::new("Update").min_size(vec2(bw, 24.0))).clicked() {
            st.cmds.push(Cmd::UpdateTitle);
        }
    });
    w::divider(ui);
}

/// A service's sign-in: who is signed in, or how to. True when signed in.
fn account_row(ui: &mut Ui, st: &mut State, service: Service, enabled: bool) -> bool {
    let p = theme::pal(ui);
    let state = st.accounts.state(service);
    let width = ui.available_width();
    let line = |ui: &mut Ui, text: String, button: &str, tip: &str| {
        ui.allocate_ui_with_layout(vec2(width, 24.0), Layout::right_to_left(Align::Center), |ui| {
            let clicked = ui.add_enabled(enabled, egui::Button::new(button)).on_hover_text(tip).clicked();
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(text).size(SECONDARY).color(p.secondary)).truncate());
            });
            clicked
        })
        .inner
    };
    let name = service.name();
    match &state {
        Account::SignedIn { name } => {
            if line(ui, format!("Signed in as {name}"), "Sign Out", "Rec forgets this account") {
                st.accounts.sign_out(service);
            }
        }
        Account::SigningIn { url, code } => {
            let text = match code {
                Some(c) => format!("Approve the code {c} in your browser"),
                None => "Finish signing in in your browser".into(),
            };
            if line(ui, text, "Cancel", "") {
                st.accounts.cancel_sign_in(service);
            }
            if ui.link(RichText::new("Open the page again").size(SECONDARY)).clicked() {
                super::macos::open_url(url);
            }
        }
        Account::SignedOut => {
            if line(ui, "Fetches your key, sets the title".into(), "Sign In…", &format!("Sign in to {name} in your browser")) {
                st.accounts.sign_in(service, super::macos::open_url);
            }
        }
        Account::NoClient => {
            if line(ui, "Sign in to skip the key".into(), "Set Up…", &format!("Rec needs an app registered with {name} first: see Accounts in Settings")) {
                st.cmds.push(Cmd::ShowSettings);
            }
        }
    }
    if let Some(e) = st.accounts.error(service) {
        ui.add(egui::Label::new(RichText::new(e).size(SECONDARY).color(RED)).wrap());
    }
    matches!(state, Account::SignedIn { .. })
}

/// What to do in X's Live Studio, and the way there.
fn x_studio(ui: &mut Ui, text: &str) {
    let width = ui.available_width();
    ui.allocate_ui_with_layout(vec2(width, 32.0), Layout::right_to_left(Align::Center), |ui| {
        if ui.add(egui::Button::new("Open").min_size(vec2(52.0, 24.0))).on_hover_text("Open Live Studio on x.com").clicked() {
            super::macos::open_url("https://x.com/i/live-studio");
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| w::hint(ui, text));
    });
}

/// A destination's status while live: time, rate and drops, or what it's
/// doing (connecting, reconnecting) and its last error.
fn stream_status(ui: &mut Ui, stream: Option<&Stream>) {
    let p = theme::pal(ui);
    let Some(stream) = stream else { return };
    let Some(status) = &stream.status else {
        w::hint(ui, "starting…");
        return;
    };
    if status.live {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label(RichText::new("●").size(SECONDARY).color(RED));
            let mut text = format!("{}  {:.1} Mb/s", crate::record::clock(status.duration), status.bitrate / 1e6);
            if status.dropped_frames > 0 {
                text += &format!("  {} dropped", status.dropped_frames);
            }
            if let Some(n) = stream.viewers {
                text += &format!("  {n} watching");
            }
            ui.label(RichText::new(text).size(SECONDARY).color(p.text));
        });
    } else {
        w::hint(ui, &status.state);
        if let Some(e) = &status.error {
            ui.add(egui::Label::new(RichText::new(e).size(SECONDARY).color(RED)).wrap());
        }
    }
}

/// A service in the settings window: its sign-in, and the app registration
/// it goes through when the build doesn't carry one.
fn account_settings(ui: &mut Ui, st: &mut State, service: Service) {
    let name = service.name();
    let idle = !st.streaming() && !st.going_live;
    ui.label(RichText::new(name).font(theme::semibold(BODY)));
    if st.accounts.state(service) != Account::NoClient && st.client_edit != Some(service) {
        account_row(ui, st, service, idle);
        let link = egui::Link::new(RichText::new("Use another app registration").size(SECONDARY));
        if ui.add_enabled(idle, link).on_hover_text("Saving another one signs you out").clicked() {
            st.client_edit = Some(service);
        }
        ui.add_space(8.0);
        return;
    }
    let (steps, page) = match service {
        Service::YouTube => (
            "In the Google Cloud console, make a project, turn on the YouTube Data API v3, and create an OAuth client of the type Desktop app. Add yourself as a test user. Then paste its ID and secret here.",
            "https://console.cloud.google.com/apis/credentials",
        ),
        Service::X => (
            "In X's developer console, make an app of the type Native App that can read and write, with http://127.0.0.1:43117/callback as its callback URL. Paste its client ID, and its bearer token if you want X chat. X charges you for what the app uses.",
            "https://console.x.com",
        ),
        Service::Kick => (
            "In your Kick settings under Developer, make an app with http://localhost:43118/callback as its redirect URL. Turn on its webhooks and paste the webhook URL that you copy here, which brings you the chat. Then paste its client ID and secret here.",
            "https://kick.com/settings/developer",
        ),
        Service::Twitch => (
            "In the Twitch developer console, register an app of the type Public, with http://localhost as its redirect URL. Then paste its client ID here.",
            "https://dev.twitch.tv/console/apps/create",
        ),
    };
    w::hint(ui, steps);
    if service == Service::Kick && crate::accounts::kick::has_relay() && ui.button("Copy Webhook URL").on_hover_text("The address Kick sends your chat to. It is yours alone").clicked() {
        match crate::accounts::kick::webhook_url() {
            Ok(url) => ui.ctx().copy_text(url),
            Err(e) => st.error = Some(format!("{e:#}")),
        }
    }
    // Its app has a secret that Rec needs.
    let secret = matches!(service, Service::YouTube | Service::Kick);
    let c = &mut st.client_inputs[service as usize];
    ui.horizontal(|ui| {
        let n = if service == Service::Twitch { 1.0 } else { 2.0 };
        let width = ((ui.available_width() - 160.0) / n - ui.spacing().item_spacing.x).max(80.0);
        let field = |ui: &mut Ui, text: &mut String, hint: &str, secret: bool| {
            ui.add_sized(vec2(width, 24.0), egui::TextEdit::singleline(text).hint_text(hint).password(secret).margin(vec2(8.0, 4.0)));
        };
        field(ui, &mut c.id, "Client ID", false);
        if secret {
            field(ui, &mut c.secret, "Client secret", true);
        }
        if service == Service::X {
            field(ui, &mut c.bearer, "Bearer token", true);
        }
        let full = !c.id.trim().is_empty() && (!secret || !c.secret.trim().is_empty());
        let save = ui.add_enabled(full, egui::Button::new("Save")).clicked();
        if ui.button("Open Console").on_hover_text(page).clicked() {
            super::macos::open_url(page);
        }
        if save {
            let client = crate::accounts::Client { id: c.id.trim().into(), secret: c.secret.trim().into(), bearer: c.bearer.trim().into() };
            *c = Default::default();
            st.client_edit = None;
            if let Err(e) = st.accounts.set_client(service, Some(client)) {
                st.error = Some(format!("{e:#}"));
            }
        }
    });
    ui.add_space(8.0);
}

pub fn settings_window(ui: &mut Ui, st: &mut State) {
    let p = theme::pal(ui);
    let idle = st.recording.is_none() && !st.finishing;
    egui::Panel::top("settings-toolbar")
        .exact_size(TOOLBAR_H)
        .frame(egui::Frame::NONE.fill(p.window).inner_margin(Margin::symmetric(12, 0)))
        .show(ui, |ui| {
            toolbar(ui, |ui| {
                ui.label(RichText::new("Settings").font(theme::semibold(BODY)));
            });
        });
    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(p.window).inner_margin(Margin::symmetric(20, 12)))
        .show(ui, |ui| {
            if !idle {
                ui.label(RichText::new("Settings are locked while recording.").color(p.secondary));
            }
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                ui.add_enabled_ui(idle, |ui| settings_form(ui, st));
                // The overlay stays editable while recording (applied live).
                section(ui, "CAMERA OVERLAY");
                let mut s = st.settings.clone();
                overlay_controls(ui, &mut s);
                if s != st.settings {
                    st.settings = s;
                    st.apply_pip();
                    let _ = st.settings.save();
                }
            });
        });
}

fn settings_form(ui: &mut Ui, st: &mut State) {
    let mut s = st.settings.clone();
    let grid = |ui: &mut Ui, id: &str, add: &mut dyn FnMut(&mut Ui)| {
        egui::Grid::new(id).num_columns(2).spacing(vec2(12.0, 8.0)).min_col_width(110.0).show(ui, |ui| add(ui));
    };

    section(ui, "OUTPUT");
    grid(ui, "out", &mut |ui| {
        ui.label("Folder");
        ui.horizontal(|ui| {
            ui.label(RichText::new(tilde(&s.output_dir)).size(SECONDARY));
            if ui.button("Choose…").clicked()
                && let Some(d) = rfd::FileDialog::new().set_directory(&s.output_dir).pick_folder()
            {
                s.output_dir = d;
            }
        });
        ui.end_row();
        ui.label("Format");
        let opts = [("mov".to_string(), "QuickTime (.mov)".to_string()), ("mp4".to_string(), "MPEG-4 (.mp4)".to_string())];
        combo(ui, "container", &mut s.container, &opts, s.codec != Some(Codec::Prores));
        ui.end_row();
        ui.label("Files");
        use crate::separate::Files;
        let opts = vec![
            (Files::Composed, "One video (the scene)".to_string()),
            (Files::Separate, "Screen and camera, separately".to_string()),
            (Files::Both, "Both: the video and the two files".to_string()),
        ];
        combo(ui, "files", &mut s.files, &opts, st.recording.is_none() && !st.finishing);
        ui.end_row();
        ui.label("New file");
        let opts: Vec<(u32, String)> = [(0, "Never (one file)"), (30, "Every 30 minutes"), (60, "Every hour"), (120, "Every 2 hours"), (240, "Every 4 hours")]
            .iter()
            .map(|(m, l)| (*m, l.to_string()))
            .collect();
        combo(ui, "split", &mut s.split_minutes, &opts, st.recording.is_none());
        ui.end_row();
        if s.files.separate() && !s.scene.uses_cam() {
            ui.label("");
            ui.label(RichText::new("Separate files need a camera scene.").size(SECONDARY).color(theme::pal(ui).secondary));
            ui.end_row();
        }
    });

    section(ui, "VIDEO");
    grid(ui, "video", &mut |ui| {
        ui.label("Resolution");
        let opts: Vec<(String, String)> = RESOLUTIONS.iter().map(|(l, v)| (v.to_string(), l.to_string())).collect();
        combo(ui, "res", &mut s.resolution, &opts, true);
        ui.end_row();
        ui.label("Frame rate");
        let opts: Vec<(u32, String)> = FPS.iter().map(|f| (*f, format!("{f} fps"))).collect();
        combo(ui, "fps", &mut s.fps, &opts, true);
        ui.end_row();
        ui.label("Codec");
        let opts = vec![
            (None, "Auto (H.264 ≤1080p, HEVC above)".to_string()),
            (Some(Codec::H264), "H.264".to_string()),
            (Some(Codec::Hevc), "HEVC (H.265)".to_string()),
            (Some(Codec::Prores), "ProRes 422 (.mov)".to_string()),
        ];
        combo(ui, "codec", &mut s.codec, &opts, true);
        ui.end_row();
        ui.label("Bitrate");
        ui.horizontal(|ui| {
            let mut auto = s.bitrate_mbps.is_none();
            if ui.add_enabled(s.codec != Some(Codec::Prores), egui::Checkbox::new(&mut auto, "Auto")).changed() {
                s.bitrate_mbps = if auto { None } else { Some(30.0) };
            }
            if let Some(b) = &mut s.bitrate_mbps {
                ui.add(egui::Slider::new(b, 2.0..=200.0).suffix(" Mb/s").logarithmic(true).integer());
            }
        });
        ui.end_row();
        ui.label("Cursor");
        ui.horizontal(|ui| {
            ui.checkbox(&mut s.cursor, "Show");
            ui.add_enabled(s.cursor, egui::Checkbox::new(&mut s.clicks, "Highlight clicks"));
        });
        ui.end_row();
        ui.label("Preview");
        ui.checkbox(&mut s.preview_low_power, "Low power (half resolution, 15 fps)");
        ui.end_row();
    });

    section(ui, "AUDIO");
    grid(ui, "audio", &mut |ui| {
        ui.label("System audio");
        ui.checkbox(&mut s.system_audio, "Record");
        ui.end_row();
        ui.label("Microphone");
        let mics = mic_options(st, &s);
        ui.horizontal(|ui| {
            ui.checkbox(&mut s.mic_enabled, "");
            if combo(ui, "mic2", &mut s.mic, &mics, s.mic_enabled) {
                s.mic_name = mic_label(&mics, &s.mic);
            }
        });
        ui.end_row();
        ui.label("Tracks");
        let opts = vec![
            (AudioLayout::Both, "Mix + separate system & mic".to_string()),
            (AudioLayout::Mix, "Mix only".to_string()),
            (AudioLayout::Stems, "Separate only".to_string()),
        ];
        combo(ui, "tracks", &mut s.audio_tracks, &opts, true);
        ui.end_row();
        ui.label("Levels");
        ui.label(RichText::new("Set with the faders under the preview, also while recording.").size(SECONDARY).color(theme::pal(ui).secondary));
        ui.end_row();
    });

    section(ui, "LIVE ENCODE (REPLAY & STREAMING)");
    let streaming = st.streaming();
    ui.add_enabled_ui(!streaming, |ui| {
        grid(ui, "live", &mut |ui| {
            ui.label("Resolution");
            let opts: Vec<(String, String)> =
                [("720p", "720p"), ("1080p", "1080p"), ("1440p", "1440p"), ("4k", "4K")].iter().map(|(v, l)| (v.to_string(), l.to_string())).collect();
            combo(ui, "live-res", &mut s.live_resolution, &opts, true);
            ui.end_row();
            ui.label("Codec");
            let opts: Vec<(String, String)> = [("auto", "Auto (HEVC when streaming only to YouTube)"), ("h264", "H.264"), ("hevc", "HEVC (falls back to H.264)")]
                .iter()
                .map(|(v, l)| (v.to_string(), l.to_string()))
                .collect();
            combo(ui, "live-codec", &mut s.stream_codec, &opts, true);
            ui.end_row();
            ui.label("Video bitrate");
            ui.horizontal(|ui| {
                ui.checkbox(&mut s.stream_bitrate_auto, "Platform preset");
                if !s.stream_bitrate_auto {
                    ui.add(egui::Slider::new(&mut s.stream_bitrate_kbps, 1000..=60_000).suffix(" kb/s").step_by(500.0).logarithmic(true));
                }
            });
            ui.end_row();
            ui.label("Rate control");
            ui.checkbox(&mut s.stream_cbr, "Constant bitrate (CBR)");
            ui.end_row();
            ui.label("Keyframe every");
            ui.add(egui::Slider::new(&mut s.keyframe_secs, 1.0..=4.0).suffix(" s").step_by(0.5));
            ui.end_row();
            ui.label("Audio bitrate");
            let opts: Vec<(u32, String)> = [96, 128, 160, 192, 256, 320].iter().map(|k| (*k, format!("{k} kb/s"))).collect();
            combo(ui, "live-audio", &mut s.stream_audio_kbps, &opts, true);
            ui.end_row();
        });
    });
    // Below the grid: a long line in it would widen the whole column.
    ui.add_enabled(!streaming, egui::Checkbox::new(&mut s.stream_shared, "One encode for every platform"))
        .on_hover_text("Less work for the Mac, but everyone gets the lowest quality among them");
    let text = if s.stream_targets().is_empty() {
        let c = s.live_config();
        format!("The replay buffer keeps up to {}p at {:.1} Mb/s.", c.height, c.bitrate as f64 / 1e6)
    } else {
        quality_text(&s)
    };
    w::hint(ui, &format!("{text} The frame keeps its shape and is never larger than the recording."));
    if streaming {
        ui.label(RichText::new("Stop streaming to change the live encode.").size(SECONDARY).color(theme::pal(ui).secondary));
    }

    section(ui, "ACCOUNTS");
    for service in Service::ALL {
        account_settings(ui, st, service);
    }

    section(ui, "CAMERA");
    grid(ui, "cam", &mut |ui| {
        ui.label("Camera");
        let mut cams: Vec<(Option<String>, String)> = vec![(None, "Default camera".into())];
        cams.extend(st.cameras.iter().map(|d| (Some(d.id.clone()), d.name.clone())));
        combo(ui, "cam2", &mut s.camera, &cams, true);
        ui.end_row();
        ui.label("Resolution");
        let opts: Vec<(CamResolution, String)> = CamResolution::ALL.iter().map(|r| (*r, format!("{} (the camera's closest)", r.label()))).collect();
        combo(ui, "cam-res", &mut s.camera_resolution, &opts, true);
        ui.end_row();
        ui.label("");
        ui.label(RichText::new("Adjust the picture in the main window, under Camera Adjustments.").size(SECONDARY).color(theme::pal(ui).secondary));
        ui.end_row();
    });
    ui.add_space(12.0);
    if ui.button("Restore Defaults").clicked() {
        // Each camera's picture settings have their own Reset.
        s = crate::settings::Settings {
            output_dir: s.output_dir.clone(),
            stream_dests: s.stream_dests.clone(),
            camera_looks: s.camera_looks.clone(),
            ..Default::default()
        };
    }
    if s != st.settings {
        st.settings = s;
        let _ = st.settings.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The light segments `thirds` draws for a 300x180 camera at (10, 20).
    fn grid_lines(shape: Shape) -> Vec<[egui::Pos2; 2]> {
        let ctx = egui::Context::default();
        let r = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), vec2(300.0, 180.0));
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 300.0))), ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| thirds(ui, r, shape, 0.5));
        out.textures_delta.clear();
        out.shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::LineSegment { points, stroke } if stroke.color == Color32::from_white_alpha(140) => Some(*points),
                _ => None,
            })
            .collect()
    }

    /// Rule-of-thirds lines sit at a third and two thirds of the camera's
    /// rectangle, and stay inside a round overlay.
    #[test]
    fn thirds_grid() {
        let lines = grid_lines(Shape::Rect);
        assert_eq!(lines.len(), 4);
        let near = |a: f32, b: f32| (a - b).abs() < 0.01;
        let verticals: Vec<f32> = lines.iter().filter(|p| near(p[0].x, p[1].x)).map(|p| p[0].x).collect();
        let horizontals: Vec<f32> = lines.iter().filter(|p| near(p[0].y, p[1].y)).map(|p| p[0].y).collect();
        assert!(verticals.iter().any(|&x| near(x, 110.0)) && verticals.iter().any(|&x| near(x, 210.0)), "{verticals:?}");
        assert!(horizontals.iter().any(|&y| near(y, 80.0)) && horizontals.iter().any(|&y| near(y, 140.0)), "{horizontals:?}");
        for p in &lines {
            let len = (p[1] - p[0]).length();
            assert!(near(len, 180.0) || near(len, 300.0), "full-length lines: {p:?}");
        }
        // In a circle the lines are chords: shorter, still inside the box.
        for p in grid_lines(Shape::Circle) {
            let (len, full) = ((p[1] - p[0]).length(), if near(p[0].x, p[1].x) { 180.0 } else { 300.0 });
            assert!(len > 0.5 * full && len < full - 10.0, "{p:?}");
            assert!(p.iter().all(|q| q.x >= 10.0 && q.x <= 310.0 && q.y >= 20.0 && q.y <= 200.0), "{p:?}");
        }
    }

    #[test]
    fn camera_slider_values() {
        assert_eq!(signed(0.0, 0, ""), "0");
        assert_eq!(signed(-0.04, 1, " EV"), "0 EV");
        assert_eq!(signed(0.3, 1, " EV"), "+0.3 EV");
        assert_eq!(signed(-12.0, 0, ""), "-12");
    }

    #[test]
    fn levels_as_text_and_typed() {
        assert_eq!(db_text(MIN_DB), "-∞ dB");
        assert_eq!(db_text(-6.04), "-6.0 dB");
        assert_eq!(db_text(0.01), "0.0 dB");
        assert_eq!(db_text(3.5), "+3.5 dB");
        for (typed, db) in [("-6", -6.0), ("-6 dB", -6.0), ("−6.5dB", -6.5), ("+3", 3.0), ("4.0 db", 4.0), ("-inf", MIN_DB as f64), ("-∞ dB", MIN_DB as f64), ("Off", MIN_DB as f64)] {
            assert_eq!(parse_db(typed), Some(db), "{typed}");
        }
        assert_eq!(parse_db("loud"), None);
        assert_eq!(parse_db("inf"), Some(f64::INFINITY), "the top of the fader, once clamped");
        // What the field shows parses back.
        for db in [MIN_DB, -6.0, 0.0, 3.5] {
            assert_eq!(parse_db(&db_text(db)), Some(db as f64));
        }
    }
}
