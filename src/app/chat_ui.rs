//! The chat window: every signed-in platform's chat in one list, and a
//! reply box. It floats over other apps, and like all of Rec's windows it is
//! left out of the recording and the streams.

use egui::text::{LayoutJob, TextFormat};
use egui::{Align, Color32, CornerRadius, FontId, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke, Ui, vec2};

use super::State;
use super::theme::{self, BODY, SECONDARY, TOOLBAR_H};
use super::ui::toolbar;
use crate::accounts::Service;
use crate::chat::{Badge, Kind, Message, Status, To};

/// The platforms' colors.
fn brand(s: Service) -> Color32 {
    match s {
        Service::YouTube => Color32::from_rgb(0xff, 0x00, 0x33),
        Service::Twitch => Color32::from_rgb(0x91, 0x46, 0xff),
        Service::Kick => Color32::from_rgb(0x53, 0xfc, 0x18),
        Service::X => Color32::from_rgb(0x0f, 0x14, 0x19),
    }
}

/// A small mark for the platform a message came from: a play triangle for
/// YouTube, a speech bubble for Twitch, a K for Kick, a cross for X.
fn mark(ui: &Ui, at: Pos2, size: f32, s: Service, faded: bool) {
    let fade = |c: Color32| if faded { c.gamma_multiply(0.45) } else { c };
    let p = ui.painter();
    let r = Rect::from_min_size(at, vec2(size, size));
    match s {
        Service::YouTube => {
            let r = r.shrink2(vec2(0.0, size * 0.14));
            p.rect_filled(r, CornerRadius::same((size * 0.22) as u8), fade(brand(s)));
            let (c, k) = (r.center(), size * 0.2);
            let tri = vec![c + vec2(-k * 0.75, -k), c + vec2(k, 0.0), c + vec2(-k * 0.75, k)];
            p.add(egui::Shape::convex_polygon(tri, fade(Color32::WHITE), Stroke::NONE));
        }
        Service::Twitch => {
            p.rect_filled(r, CornerRadius::same((size * 0.22) as u8), fade(brand(s)));
            for x in [0.32, 0.57] {
                let bar = Rect::from_min_size(r.min + vec2(size * x, size * 0.28), vec2(size * 0.11, size * 0.32));
                p.rect_filled(bar, CornerRadius::ZERO, fade(Color32::WHITE));
            }
        }
        Service::Kick => {
            p.rect_filled(r, CornerRadius::same((size * 0.22) as u8), fade(brand(s)));
            let q = r.shrink2(vec2(size * 0.3, size * 0.24));
            let line = Stroke::new(size * 0.14, fade(Color32::BLACK));
            p.line_segment([q.left_top(), q.left_bottom()], line);
            p.line_segment([q.left_center(), q.right_top()], line);
            p.line_segment([q.left_center(), q.right_bottom()], line);
        }
        Service::X => {
            p.rect(r, CornerRadius::same((size * 0.22) as u8), fade(brand(s)), Stroke::new(1.0, Color32::from_gray(90)), egui::StrokeKind::Inside);
            let q = r.shrink(size * 0.29);
            let line = Stroke::new(size * 0.11, fade(Color32::WHITE));
            p.line_segment([q.left_top(), q.right_bottom()], line);
            p.line_segment([q.right_top(), q.left_bottom()], line);
        }
    }
}

/// `c` made light (or dark) enough to read on the window's background.
fn readable(c: [u8; 3], dark: bool) -> Color32 {
    let lum = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let mut v = c.map(|x| x as f32 / 255.0);
    let to = if dark { 1.0 } else { 0.0 };
    for _ in 0..20 {
        let l = lum(v);
        if (dark && l > 0.45) || (!dark && l < 0.4) {
            break;
        }
        v = v.map(|x| x + (to - x) * 0.12);
    }
    let [r, g, b] = v.map(|x| (x * 255.0).round() as u8);
    Color32::from_rgb(r, g, b)
}

/// A color for a name that has none, the same one every time.
fn color_of(user: &str) -> [u8; 3] {
    const COLORS: [[u8; 3]; 10] = [
        [0xff, 0x6b, 0x6b], [0xff, 0x9f, 0x43], [0xfe, 0xca, 0x57], [0x1d, 0xd1, 0xa1], [0x48, 0xdb, 0xfb],
        [0x54, 0xa0, 0xff], [0xa2, 0x9b, 0xfe], [0xff, 0x9f, 0xf3], [0x00, 0xd2, 0xd3], [0xc8, 0xd6, 0xe5],
    ];
    let h = user.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    COLORS[h as usize % COLORS.len()]
}

/// One message as wrapped text: badges, the name, what they said. The first
/// line leaves room for the platform's mark.
fn job(m: &Message, size: f32, dark: bool, p: &theme::Palette) -> LayoutJob {
    let mut j = LayoutJob::default();
    let strike = if m.removed { Stroke::new(1.0, p.tertiary) } else { Stroke::NONE };
    let text = |color: Color32| TextFormat { font_id: FontId::proportional(size), color, strikethrough: strike, valign: Align::Center, ..Default::default() };
    let strong = |color: Color32| TextFormat { font_id: theme::semibold(size), ..text(color) };
    let small = |fg: Color32, bg: Color32| TextFormat { font_id: theme::semibold(size * 0.72), background: bg, expand_bg: 2.0, ..text(fg) };
    let mut lead = size * 1.5;
    if m.kind == Kind::Event {
        j.append(&m.text, lead, TextFormat { italics: true, ..text(p.secondary) });
        return j;
    }
    for b in &m.badges {
        let (label, bg) = match b {
            Badge::Owner => ("HOST", Color32::from_rgb(0xe9, 0x19, 0x16)),
            Badge::Moderator => ("MOD", Color32::from_rgb(0x00, 0x8a, 0x3e)),
            Badge::Vip => ("VIP", Color32::from_rgb(0xc7, 0x00, 0xa3)),
            Badge::Member => ("MEMBER", Color32::from_rgb(0x2b, 0x6c, 0xd9)),
        };
        j.append(label, lead, small(Color32::WHITE, if m.removed { p.tertiary } else { bg }));
        lead = 7.0;
    }
    let name = if m.removed { p.tertiary } else { readable(m.color.unwrap_or_else(|| color_of(&m.user)), dark) };
    j.append(&m.user, lead, strong(name));
    if let Kind::Paid(amount) = &m.kind {
        j.append(amount, 7.0, small(Color32::BLACK, Color32::from_rgb(0xff, 0xca, 0x28)));
    }
    if !m.text.is_empty() {
        j.append(&m.text, 7.0, text(if m.removed { p.tertiary } else { p.text }));
    }
    j
}

fn time_of(m: &Message) -> String {
    let t = m.at.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    format!("{} at {:02}:{:02}:{:02}", m.service.name(), tm.tm_hour, tm.tm_min, tm.tm_sec)
}

pub fn window(ui: &mut Ui, st: &mut State) {
    let p = theme::pal(ui);
    let dark = ui.visuals().dark_mode;
    let mut s = st.settings.clone();
    let (status, error) = st.chat.view(|l| (l.status.clone(), l.error.clone()));
    egui::Panel::top("chat-toolbar")
        .exact_size(TOOLBAR_H)
        .frame(egui::Frame::NONE.fill(p.window).inner_margin(Margin::symmetric(12, 0)))
        .show(ui, |ui| {
            toolbar(ui, |ui| {
                ui.label(RichText::new("Chat").font(theme::semibold(BODY)));
                if let Some(n) = st.viewers() {
                    ui.add_space(6.0);
                    ui.label(RichText::new(format!("{n} watching")).size(SECONDARY).color(p.secondary));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let pin = egui::Button::selectable(s.chat_on_top, "On top");
                    if ui.add(pin).on_hover_text("Keep this window over other apps").clicked() {
                        s.chat_on_top = !s.chat_on_top;
                    }
                    if ui.button("A+").on_hover_text("Larger text").clicked() {
                        s.chat_size = (s.chat_size + 1.0).min(28.0);
                    }
                    if ui.button("A-").on_hover_text("Smaller text").clicked() {
                        s.chat_size = (s.chat_size - 1.0).max(10.0);
                    }
                });
            });
        });
    egui::Panel::bottom("chat-reply")
        .frame(egui::Frame::NONE.fill(p.window).inner_margin(Margin::symmetric(12, 10)))
        .show(ui, |ui| reply(ui, st, &mut s, error));
    egui::CentralPanel::default().frame(egui::Frame::NONE.fill(p.sidebar).inner_margin(Margin { left: 12, right: 8, top: 6, bottom: 4 })).show(ui, |ui| {
        for service in Service::ALL.into_iter().filter(|s| st.accounts.signed_in(*s)) {
            connection(ui, service, &status[service as usize]);
        }
        sign_ins(ui, st);
        let size = s.chat_size;
        egui::ScrollArea::vertical().auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = (size * 0.42).round();
            ui.set_width(ui.available_width() - 6.0);
            st.chat.view(|l| {
                if l.messages.is_empty() {
                    ui.add_space(24.0);
                    ui.vertical_centered(|ui| ui.label(RichText::new("Messages show up here.").color(p.secondary)));
                }
                for m in &l.messages {
                    let r = ui.add(egui::Label::new(job(m, size, dark, &p)).wrap().selectable(true));
                    mark(ui, r.rect.min + vec2(0.0, size * 0.12), size * 1.05, m.service, m.removed || m.kind == Kind::Event);
                    if m.kind == Kind::Event || matches!(m.kind, Kind::Paid(_)) {
                        let c = if m.kind == Kind::Event { p.separator } else { Color32::from_rgb(0xff, 0xca, 0x28) };
                        ui.painter().vline(r.rect.left() - 7.0, r.rect.y_range(), Stroke::new(2.0, c));
                    }
                    r.on_hover_text_at_pointer(if m.removed { format!("{}, removed by a moderator", time_of(m)) } else { time_of(m) });
                }
            });
        });
    });
    if s != st.settings {
        st.settings = s;
        let _ = st.settings.save();
    }
}

/// A line about a signed-in platform whose chat isn't running.
fn connection(ui: &mut Ui, service: Service, status: &Status) {
    let p = theme::pal(ui);
    let (text, color) = match status {
        Status::On => return,
        Status::Off | Status::Connecting => (format!("Connecting to {}…", service.name()), p.secondary),
        Status::Setup(what) => (what.clone(), p.secondary),
        Status::NoStream => (format!("{} chat starts when you go live", service.name()), p.secondary),
        Status::Down(why) => (format!("{} chat is down, trying again. {why}", service.name()), Color32::from_rgb(0xff, 0x95, 0x00)),
    };
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(14.0, 16.0), Sense::hover());
        mark(ui, r.min + vec2(0.0, 1.0), 14.0, service, true);
        ui.add(egui::Label::new(RichText::new(text).size(SECONDARY).color(color)).wrap());
    });
    ui.add_space(2.0);
}

/// One row with a button for each platform that isn't signed in.
fn sign_ins(ui: &mut Ui, st: &mut State) {
    use crate::accounts::State as Account;
    let p = theme::pal(ui);
    let missing: Vec<Service> = Service::ALL.into_iter().filter(|s| !st.accounts.signed_in(*s)).collect();
    if missing.is_empty() {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Sign in to see").size(SECONDARY).color(p.secondary));
        for service in missing {
            let state = st.accounts.state(service);
            let waiting = matches!(state, Account::SigningIn { .. });
            let tip = match state {
                Account::SigningIn { .. } => "Finish signing in in your browser",
                Account::NoClient => "Needs an app registered with it first: see Accounts in Settings",
                _ => "Sign in in your browser",
            };
            let button = egui::Button::new(RichText::new(service.name()).size(SECONDARY));
            if ui.add_enabled(!waiting, button).on_hover_text(tip).on_disabled_hover_text(tip).clicked() {
                if state == Account::NoClient {
                    st.cmds.push(super::Cmd::ShowSettings);
                } else {
                    st.accounts.sign_in(service, super::macos::open_url);
                }
            }
        }
    });
    ui.add_space(2.0);
}

/// The reply box. Return sends; it goes to every chat, or the one picked.
fn reply(ui: &mut Ui, st: &mut State, s: &mut crate::settings::Settings, error: Option<String>) {
    let p = theme::pal(ui);
    if let Some(e) = error {
        ui.horizontal(|ui| {
            let link = ui.add(egui::Label::new(RichText::new(e).size(SECONDARY).color(Color32::from_rgb(0xff, 0x3b, 0x30))).wrap().sense(Sense::click()));
            if link.on_hover_text("Click to dismiss").clicked() {
                st.chat.clear_error();
            }
        });
    }
    let on: Vec<Service> = Service::ALL.into_iter().filter(|x| st.accounts.signed_in(*x)).collect();
    let several = on.len() > 1;
    // One that was picked may be signed out now.
    let to = if on.iter().any(|x| s.chat_to == To::only(*x)) { s.chat_to } else { To::All };
    ui.horizontal(|ui| {
        if several {
            let label = |t: To| Service::ALL.into_iter().find(|s| t == To::only(*s)).map_or("All", Service::name);
            egui::ComboBox::from_id_salt("chat-to").width(84.0).icon(super::widgets::popup_chevrons).selected_text(label(to)).show_ui(ui, |ui| {
                for t in std::iter::once(To::All).chain(on.iter().map(|x| To::only(*x))) {
                    ui.selectable_value(&mut s.chat_to, t, label(t));
                }
            });
        }
        let ready = !on.is_empty();
        let hint = if ready { "Send a message" } else { "Sign in to send messages" };
        let field = egui::TextEdit::singleline(&mut st.chat_text)
            .id_salt("chat-text")
            .margin(vec2(8.0, 4.0))
            .hint_text(hint)
            // YouTube's limit; Twitch takes 500.
            .char_limit(200)
            .desired_width(ui.available_width());
        let r = ui.add_enabled(ready, field);
        let send = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let text = st.chat_text.trim().to_string();
        if send && !text.is_empty() {
            st.say(to, text);
            st.chat_text.clear();
        }
        if send {
            r.request_focus();
        }
    });
    if !several && !on.is_empty() {
        ui.label(RichText::new(format!("Goes to {}", on[0].name())).size(SECONDARY).color(p.tertiary));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_readable() {
        let lum = |c: Color32| (0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32) / 255.0;
        for c in [[0, 0, 255], [0, 0, 0], [0x8a, 0x2b, 0xe2], [255, 255, 255], [0xff, 0xff, 0]] {
            assert!(lum(readable(c, true)) > 0.4, "{c:?} on dark");
            assert!(lum(readable(c, false)) < 0.45, "{c:?} on light");
        }
        // A color that reads well is left alone.
        assert_eq!(readable([0xff, 0xca, 0x28], true), Color32::from_rgb(0xff, 0xca, 0x28));
        assert_eq!(color_of("ann"), color_of("ann"));
    }
}
