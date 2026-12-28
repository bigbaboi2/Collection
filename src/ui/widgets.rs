//! Custom-painted widgets that give DuckTune its own, consistent look:
//! buttons, chips, switches, cards, list rows, sliders, skeletons, toasts.
use crate::art::Art;
use crate::model::{Source, Track, fmt_time};
use crate::ui::icons::{self, Icon};
use crate::ui::theme;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Layout, Margin, Pos2, Rect,
    Response, RichText, Sense, Stroke, StrokeKind, Ui, Vec2,
};

// ---------- low level painters ----------

/// Rounded outline of a rectangle, sampled clockwise (used for gradient meshes).
fn rounded_outline(rect: Rect, r: f32) -> Vec<Pos2> {
    let r = r.min(rect.width() / 2.0).min(rect.height() / 2.0).max(0.0);
    if r <= 0.01 {
        return vec![
            rect.left_top(),
            rect.right_top(),
            rect.right_bottom(),
            rect.left_bottom(),
        ];
    }
    let corners = [
        (
            Pos2::new(rect.left() + r, rect.top() + r),
            180.0_f32,
            270.0_f32,
        ),
        (
            Pos2::new(rect.right() - r, rect.top() + r),
            270.0_f32,
            360.0_f32,
        ),
        (
            Pos2::new(rect.right() - r, rect.bottom() - r),
            0.0_f32,
            90.0_f32,
        ),
        (
            Pos2::new(rect.left() + r, rect.bottom() - r),
            90.0_f32,
            180.0_f32,
        ),
    ];
    let mut pts = Vec::with_capacity(4 * 7);
    for (c, a0, a1) in corners {
        for i in 0..=6 {
            let a = (a0 + (a1 - a0) * i as f32 / 6.0).to_radians();
            pts.push(Pos2::new(c.x + r * a.cos(), c.y + r * a.sin()));
        }
    }
    pts
}

/// Smooth two-colour gradient inside a rounded rectangle.
pub fn gradient_rect(
    p: &egui::Painter,
    rect: Rect,
    radius: u8,
    c0: Color32,
    c1: Color32,
    vertical: bool,
) {
    if rect.width() < 1.0 || rect.height() < 1.0 {
        return;
    }
    let pts = rounded_outline(rect, radius as f32);
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.center(), theme::mix(c0, c1, 0.5));
    for pt in &pts {
        let t = if vertical {
            (pt.y - rect.top()) / rect.height()
        } else {
            (pt.x - rect.left()) / rect.width()
        };
        mesh.colored_vertex(*pt, theme::mix(c0, c1, t));
    }
    for i in 0..pts.len() {
        let a = 1 + i as u32;
        let b = 1 + ((i + 1) % pts.len()) as u32;
        mesh.add_triangle(0, a, b);
    }
    p.add(egui::Shape::mesh(mesh));
}

/// Soft drop shadow painted behind a card.
pub fn soft_shadow(p: &egui::Painter, rect: Rect, radius: u8, strength: f32) {
    if strength <= 0.01 {
        return;
    }
    for i in 0..4 {
        let grow = 1.0 + i as f32 * 3.5;
        let a = (26.0 * strength / (1.0 + i as f32 * 0.9)).round() as u8;
        p.rect_filled(
            rect.expand(grow)
                .translate(egui::vec2(0.0, 2.0 + i as f32 * 2.0)),
            CornerRadius::same(radius),
            Color32::from_rgba_unmultiplied(0, 0, 0, a),
        );
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

// ---------- keyboard focus ----------

const KB_NAV_ID: &str = "ducktune_kb_nav";

/// Remember whether the user is navigating with the keyboard (Tab / arrows)
/// rather than the mouse, so focus rings only show for keyboard users.
pub fn update_keyboard_nav(ctx: &egui::Context) {
    let (pointer, key) = ctx.input(|i| {
        (
            i.pointer.any_click() || i.pointer.any_pressed(),
            i.key_pressed(egui::Key::Tab)
                || i.key_pressed(egui::Key::ArrowUp)
                || i.key_pressed(egui::Key::ArrowDown)
                || i.key_pressed(egui::Key::ArrowLeft)
                || i.key_pressed(egui::Key::ArrowRight),
        )
    });
    if pointer {
        ctx.data_mut(|d| d.insert_temp(egui::Id::new(KB_NAV_ID), false));
    } else if key {
        ctx.data_mut(|d| d.insert_temp(egui::Id::new(KB_NAV_ID), true));
    }
}

pub fn keyboard_nav(ctx: &egui::Context) -> bool {
    ctx.data(|d| {
        d.get_temp::<bool>(egui::Id::new(KB_NAV_ID))
            .unwrap_or(false)
    })
}

/// Visible focus ring for a widget that has keyboard focus.
pub fn focus_ring(ui: &Ui, rect: Rect, radius: u8, resp: &Response) {
    if resp.has_focus() && keyboard_nav(ui.ctx()) {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            CornerRadius::same(radius.saturating_add(2)),
            Stroke::new(2.0_f32, theme::ACCENT_HI),
            StrokeKind::Inside,
        );
    }
}

// ---------- buttons ----------

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Btn {
    Primary,
    Secondary,
    Ghost,
    Danger,
    Link,
}

/// Full-featured button. Returns the click response.
pub fn button_ex(
    ui: &mut Ui,
    label: &str,
    icon: Option<Icon>,
    kind: Btn,
    height: f32,
    enabled: bool,
) -> Response {
    let font = theme::font_m(13.5);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), Color32::WHITE);
    let pad_x = match kind {
        Btn::Primary | Btn::Secondary | Btn::Danger => 16.0,
        Btn::Ghost | Btn::Link => 10.0,
    };
    let icon_size = if icon.is_some() { 16.0 } else { 0.0 };
    let gap = if icon.is_some() && !label.is_empty() {
        7.0
    } else {
        0.0
    };
    let text_w = if label.is_empty() {
        0.0
    } else {
        galley.size().x
    };
    let w = (pad_x * 2.0 + icon_size + gap + text_w).max(height);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, height), sense);
    let hovered = resp.hovered() && enabled;
    let t = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("hov"), hovered, 0.12);
    let pressed = resp.is_pointer_button_down_on() && enabled;
    let p = ui.painter().clone();
    let r = CornerRadius::same(theme::R_SM);

    let mut fg = theme::TEXT;
    match kind {
        Btn::Primary => {
            let bg = theme::mix(theme::ACCENT, theme::ACCENT_HI, t * 0.75);
            let bg = if pressed {
                theme::mix(bg, theme::ACCENT_LO, 0.25)
            } else {
                bg
            };
            p.rect_filled(rect, r, bg);
            fg = theme::ON_ACCENT;
        }
        Btn::Secondary => {
            p.rect_filled(rect, r, theme::mix(theme::SURFACE_3, theme::HOVER, t));
            p.rect_stroke(
                rect,
                r,
                Stroke::new(
                    1.0_f32,
                    theme::mix(theme::LINE, Color32::from_rgb(76, 76, 98), t),
                ),
                StrokeKind::Inside,
            );
        }
        Btn::Ghost => {
            if t > 0.01 {
                p.rect_filled(rect, r, theme::alpha(theme::HOVER, (t * 235.0) as u8));
            }
            fg = theme::mix(theme::TEXT_DIM, theme::TEXT, 0.35 + 0.65 * t);
        }
        Btn::Danger => {
            p.rect_filled(
                rect,
                r,
                theme::alpha(theme::DANGER, (14.0 + 34.0 * t) as u8),
            );
            p.rect_stroke(
                rect,
                r,
                Stroke::new(1.0_f32, theme::alpha(theme::DANGER, 92)),
                StrokeKind::Inside,
            );
            fg = theme::DANGER;
        }
        Btn::Link => {
            fg = theme::mix(theme::ACCENT, theme::ACCENT_HI, t);
        }
    }
    if !enabled {
        fg = theme::alpha(fg, 96);
    }
    let mut x = rect.left() + pad_x;
    if let Some(ic) = icon {
        let c = Pos2::new(x + icon_size / 2.0, rect.center().y);
        let col = if !enabled { theme::alpha(fg, 96) } else { fg };
        icons::paint_at(&p, c, icon_size, ic, col);
        x += icon_size + gap;
    }
    let g = p.layout_no_wrap(label.to_owned(), font, fg);
    p.galley(Pos2::new(x, rect.center().y - g.size().y / 2.0), g, fg);
    if kind == Btn::Link && hovered {
        p.line_segment(
            [
                Pos2::new(x, rect.center().y + 10.0),
                Pos2::new(x + text_w, rect.center().y + 10.0),
            ],
            Stroke::new(1.0_f32, fg),
        );
    }
    focus_ring(ui, rect, theme::R_SM, &resp);
    if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Circular, pro-audio style icon button for the bottom playback bar.
/// Active state uses accent colour and a subtle indicator dot underneath.
pub fn bar_icon_button(ui: &mut Ui, icon: Icon, tip: &str, active: bool, size: f32) -> bool {
    bar_icon_button_ex(ui, icon, tip, active, size, true).clicked()
}

pub fn bar_icon_button_ex(
    ui: &mut Ui,
    icon: Icon,
    tip: &str,
    active: bool,
    size: f32,
    enabled: bool,
) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(size, size), sense);
    let hovered = resp.hovered() && enabled;
    let t = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("hov"), hovered, 0.12);
    let pressed = resp.is_pointer_button_down_on() && enabled;
    let p = ui.painter().clone();
    let r = size * 0.48;
    if active {
        let a = (24.0 + 18.0 * t) as u8;
        p.circle_filled(rect.center(), r, theme::alpha(theme::ACCENT, a));
    } else if t > 0.01 {
        let a = if pressed { 240 } else { (t * 210.0) as u8 };
        p.circle_filled(rect.center(), r, theme::alpha(theme::HOVER, a));
    }
    let mut col = if active {
        theme::ACCENT
    } else {
        theme::mix(theme::TEXT_DIM, theme::TEXT, t)
    };
    if !enabled {
        col = theme::alpha(col, 72);
    }
    let icon_pad = size * 0.25 + if pressed { 0.8 } else { 0.0 };
    icons::paint(&p, rect.shrink(icon_pad), icon, col);
    if active && enabled {
        p.circle_filled(
            Pos2::new(rect.center().x, rect.bottom() - 2.2),
            1.8,
            theme::ACCENT,
        );
    }
    focus_ring(ui, rect, (size * 0.5) as u8, &resp);
    let resp = if !tip.is_empty() {
        resp.on_hover_text(tip)
    } else {
        resp
    };
    if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        resp
    }
}

pub fn icon_button(ui: &mut Ui, icon: Icon, tip: &str, active: bool, size: f32) -> bool {
    icon_button_ex(ui, icon, tip, active, size, true).clicked()
}

pub fn icon_button_ex(
    ui: &mut Ui,
    icon: Icon,
    tip: &str,
    active: bool,
    size: f32,
    enabled: bool,
) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(size, size), sense);
    let hovered = resp.hovered() && enabled;
    let t = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("hov"), hovered, 0.12);
    let p = ui.painter().clone();
    let r = CornerRadius::same(theme::R_SM);
    if active {
        p.rect_filled(rect, r, theme::alpha(theme::ACCENT, 30));
        p.rect_stroke(
            rect,
            r,
            Stroke::new(1.0_f32, theme::alpha(theme::ACCENT, 80)),
            StrokeKind::Inside,
        );
    } else if t > 0.01 {
        p.rect_filled(rect, r, theme::alpha(theme::HOVER, (t * 230.0) as u8));
    }
    let mut col = if active {
        theme::ACCENT
    } else {
        theme::mix(theme::TEXT_DIM, theme::TEXT, t)
    };
    if !enabled {
        col = theme::alpha(col, 80);
    }
    icons::paint(&p, rect.shrink(size * 0.24), icon, col);
    focus_ring(ui, rect, theme::R_SM, &resp);
    let resp = if !tip.is_empty() {
        resp.on_hover_text(tip)
    } else {
        resp
    };
    if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Pill-shaped filter/tab chip.
pub fn chip(ui: &mut Ui, label: &str, selected: bool, tint: Color32) -> bool {
    let font = theme::font_m(12.5);
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), Color32::WHITE);
    let w = g.size().x + 28.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 32.0), Sense::click());
    let t = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("hov"), resp.hovered(), 0.10);
    let p = ui.painter().clone();
    let r = CornerRadius::same(16);
    if selected {
        let bg = theme::mix(theme::alpha(tint, 44), theme::alpha(tint, 58), t);
        p.rect_filled(rect, r, bg);
        p.rect_stroke(
            rect,
            r,
            Stroke::new(1.0_f32, theme::alpha(tint, 140)),
            StrokeKind::Inside,
        );
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            font,
            theme::mix(tint, Color32::WHITE, 0.25),
        );
    } else {
        p.rect_filled(rect, r, theme::mix(theme::SURFACE_2, theme::HOVER, t));
        p.rect_stroke(
            rect,
            r,
            Stroke::new(
                1.0_f32,
                theme::mix(theme::LINE, Color32::from_rgb(63, 63, 82), t),
            ),
            StrokeKind::Inside,
        );
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            font,
            theme::mix(theme::TEXT_DIM, theme::TEXT, t),
        );
    }
    focus_ring(ui, rect, 16, &resp);
    resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

/// Small on/off switch. Returns the new value.
pub fn switch(ui: &mut Ui, on: &mut bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(42.0, 24.0), Sense::click());
    let t = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("sw"), *on, 0.14);
    let p = ui.painter().clone();
    let bg = theme::mix(theme::SURFACE_3, theme::ACCENT, t);
    p.rect_filled(rect, CornerRadius::same(12), bg);
    if t > 0.02 {
        p.rect_stroke(
            rect,
            CornerRadius::same(12),
            Stroke::new(1.0_f32, theme::alpha(theme::ACCENT_HI, (60.0 * t) as u8)),
            StrokeKind::Inside,
        );
    }
    let cx = lerp(rect.left() + 12.0, rect.right() - 12.0, t);
    p.circle_filled(
        Pos2::new(cx, rect.center().y),
        9.0,
        theme::mix(theme::TEXT_FAINT, Color32::WHITE, t),
    );
    focus_ring(ui, rect, 12, &resp);
    if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
        *on = !*on;
        return true;
    }
    false
}

/// Small rounded text badge.
pub fn badge(p: &egui::Painter, pos: Pos2, text: &str, fg: Color32, bg: Color32) -> Rect {
    let g = p.layout_no_wrap(text.to_owned(), theme::font_m(10.5), fg);
    let size = g.size() + egui::vec2(14.0, 7.0);
    let rect = Rect::from_min_size(pos, size);
    p.rect_filled(rect, CornerRadius::same(7), bg);
    p.galley(rect.min + egui::vec2(7.0, 3.5), g, fg);
    rect
}

// ---------- sliders ----------

pub enum SeekOut {
    Drag(f32),
    Seek(f32),
}

/// Custom seek bar with hover preview. Returns drag/seek events in ms.
pub fn seek_bar(ui: &mut Ui, width: f32, pos: f32, dur: f32, enabled: bool) -> Option<SeekOut> {
    let sense = if enabled {
        Sense::click_and_drag()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 22.0), sense);
    let p = ui.painter().clone();
    let x0 = rect.left();
    let x1 = rect.right();
    let cy = rect.center().y;
    let hovered = resp.hovered() || resp.dragged();
    let t = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("hov"), hovered && enabled, 0.10);
    let frac = if dur > 0.0 {
        (pos / dur).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let fx = lerp(x0, x1, frac);
    let th = lerp(3.0, 5.0, t);
    // track
    p.rect_filled(
        Rect::from_min_max(Pos2::new(x0, cy - th / 2.0), Pos2::new(x1, cy + th / 2.0)),
        CornerRadius::same((th / 2.0).round() as u8),
        theme::alpha(theme::TEXT, 34),
    );
    if frac > 0.0005 {
        p.rect_filled(
            Rect::from_min_max(Pos2::new(x0, cy - th / 2.0), Pos2::new(fx, cy + th / 2.0)),
            CornerRadius::same((th / 2.0).round() as u8),
            theme::ACCENT,
        );
    }
    // knob
    let hover_x = resp
        .hover_pos()
        .filter(|_| enabled)
        .map(|q| q.x.clamp(x0, x1))
        .unwrap_or(fx);
    let kx = if enabled && (hovered || resp.dragged()) {
        hover_x
    } else {
        fx
    };
    let kr = lerp(4.0, 6.5, t);
    if enabled {
        if hovered {
            p.circle_filled(Pos2::new(kx, cy), kr + 5.0, theme::alpha(theme::ACCENT, 46));
        }
        p.circle_filled(Pos2::new(kx, cy), kr, Color32::WHITE);
    }
    // hover preview bubble
    if enabled && dur > 0.0 && hovered {
        if let Some(hp) = resp.hover_pos() {
            let frac_h = ((hp.x - x0) / (x1 - x0)).clamp(0.0, 1.0) as f32;
            let label = fmt_time((frac_h * dur) as u64);
            let g = p.layout_no_wrap(label, theme::font_m(11.0), theme::TEXT);
            let size = g.size() + egui::vec2(14.0, 6.0);
            let bx = (hp.x - size.x / 2.0).clamp(x0, x1 - size.x);
            let brect = Rect::from_min_size(Pos2::new(bx, rect.top() - size.y - 2.0), size);
            p.rect_filled(brect, CornerRadius::same(7), theme::SURFACE_3);
            p.rect_stroke(
                brect,
                CornerRadius::same(7),
                Stroke::new(1.0_f32, theme::LINE),
                StrokeKind::Inside,
            );
            p.galley(brect.min + egui::vec2(7.0, 3.0), g, theme::TEXT);
        }
    }
    if !enabled || dur <= 0.0 {
        return None;
    }
    let value_at = |x: f32| -> f32 { (((x - x0) / (x1 - x0)).clamp(0.0, 1.0) * dur).round() };
    if resp.dragged() {
        if let Some(q) = resp.interact_pointer_pos() {
            return Some(SeekOut::Drag(value_at(q.x)));
        }
    } else if resp.drag_stopped() || resp.clicked() {
        if let Some(q) = resp.interact_pointer_pos() {
            return Some(SeekOut::Seek(value_at(q.x)));
        }
    }
    None
}

/// Compact 0..1 slider used for volume. Returns true when the value changed.
pub fn volume_bar(ui: &mut Ui, width: f32, v: &mut f32) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 20.0), Sense::click_and_drag());
    let p = ui.painter().clone();
    let x0 = rect.left();
    let x1 = rect.right();
    let cy = rect.center().y;
    let t = ui.ctx().animate_bool_with_time(
        resp.id.with("hov"),
        resp.hovered() || resp.dragged(),
        0.10,
    );
    let th = lerp(3.0, 5.0, t);
    let mut changed = false;
    if (resp.dragged() || resp.clicked()) && resp.interact_pointer_pos().is_some() {
        if let Some(q) = resp.interact_pointer_pos() {
            let nv = ((q.x - x0) / (x1 - x0)).clamp(0.0, 1.0);
            if (nv - *v).abs() > 0.002 {
                *v = nv;
                changed = true;
            }
        }
    }
    let fx = lerp(x0, x1, v.clamp(0.0, 1.0));
    p.rect_filled(
        Rect::from_min_max(Pos2::new(x0, cy - th / 2.0), Pos2::new(x1, cy + th / 2.0)),
        CornerRadius::same((th / 2.0).round() as u8),
        theme::alpha(theme::TEXT, 34),
    );
    if *v > 0.001 {
        p.rect_filled(
            Rect::from_min_max(Pos2::new(x0, cy - th / 2.0), Pos2::new(fx, cy + th / 2.0)),
            CornerRadius::same((th / 2.0).round() as u8),
            theme::TEXT,
        );
    }
    let r = lerp(4.0, 6.0, t);
    p.circle_filled(Pos2::new(fx, cy), r, Color32::WHITE);
    resp.on_hover_cursor(CursorIcon::PointingHand);
    changed
}

/// Vertical 0..1 volume slider (bottom = 0.0, top = 1.0). Returns true when changed.
pub fn vertical_volume_bar(ui: &mut Ui, height: f32, v: &mut f32) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(24.0, height), Sense::click_and_drag());
    let p = ui.painter().clone();
    let y_top = rect.top() + 6.0;
    let y_bot = rect.bottom() - 6.0;
    let cx = rect.center().x;
    let t = ui.ctx().animate_bool_with_time(
        resp.id.with("hov"),
        resp.hovered() || resp.dragged(),
        0.10,
    );
    let th = lerp(4.0, 5.5, t);
    let mut changed = false;
    if (resp.dragged() || resp.clicked()) && resp.interact_pointer_pos().is_some() {
        if let Some(q) = resp.interact_pointer_pos() {
            let nv = ((y_bot - q.y) / (y_bot - y_top)).clamp(0.0, 1.0);
            if (nv - *v).abs() > 0.002 {
                *v = nv;
                changed = true;
            }
        }
    }
    let fy = lerp(y_bot, y_top, v.clamp(0.0, 1.0));
    p.rect_filled(
        Rect::from_min_max(
            Pos2::new(cx - th / 2.0, y_top),
            Pos2::new(cx + th / 2.0, y_bot),
        ),
        CornerRadius::same((th / 2.0).round() as u8),
        theme::alpha(theme::TEXT, 34),
    );
    if *v > 0.001 {
        p.rect_filled(
            Rect::from_min_max(
                Pos2::new(cx - th / 2.0, fy),
                Pos2::new(cx + th / 2.0, y_bot),
            ),
            CornerRadius::same((th / 2.0).round() as u8),
            theme::ACCENT,
        );
    }
    let r = lerp(5.0, 6.5, t);
    p.circle_filled(Pos2::new(cx, fy), r, Color32::WHITE);
    resp.on_hover_cursor(CursorIcon::PointingHand);
    changed
}

/// Single-line label that truncates normally and smoothly scrolls (marquee) on hover
/// when the text is wider than `width`.
pub fn marquee_label(ui: &mut Ui, width: f32, text: &str, font: FontId, color: Color32) {
    let full = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font.clone(), color);
    let h = full.size().y.max(16.0);
    if full.size().x <= width {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, h), Sense::hover());
        ui.painter().galley(rect.left_top(), full, color);
        return;
    }

    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, h), Sense::hover());
    let hovered = resp.hovered() || ui.rect_contains_pointer(rect);
    let id = resp.id.with("marquee_t0");
    let now = ui.ctx().input(|i| i.time);
    if hovered {
        let t0 = ui.ctx().data_mut(|d| {
            let v = d.get_temp::<f64>(id).unwrap_or(now);
            d.insert_temp(id, v);
            v
        });
        let elapsed = (now - t0 - 0.25).max(0.0) as f32;
        let gap = 36.0;
        let cycle = full.size().x + gap;
        let offset = (elapsed * 48.0) % cycle;
        let painter = ui.painter().with_clip_rect(rect);
        painter.galley(
            Pos2::new(rect.left() - offset, rect.top()),
            full.clone(),
            color,
        );
        if rect.left() - offset + full.size().x < rect.right() {
            painter.galley(
                Pos2::new(rect.left() - offset + cycle, rect.top()),
                full,
                color,
            );
        }
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(16));
    } else {
        ui.ctx().data_mut(|d| d.remove::<f64>(id));
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(Layout::left_to_right(Align::Center)),
        );
        child.add(
            egui::Label::new(RichText::new(text).font(font).color(color))
                .truncate()
                .selectable(false),
        );
    }
}

// ---------- text ----------

pub fn clipped_label(ui: &mut Ui, rect: Rect, text: &str, font: FontId, color: Color32, tip: bool) {
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
    let resp = child.add(
        egui::Label::new(RichText::new(text).font(font).color(color))
            .truncate()
            .selectable(false),
    );
    if tip && !text.is_empty() {
        resp.on_hover_text(text);
    }
}

pub fn wrapped_label(ui: &mut Ui, rect: Rect, text: &str, font: FontId, color: Color32) {
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::top_down(Align::Min)),
    );
    child.spacing_mut().item_spacing = egui::vec2(0.0, 2.0);
    child.add(egui::Label::new(RichText::new(text).font(font).color(color)).selectable(false));
}

// ---------- section headers, skeletons, empty states ----------

pub fn section_header(ui: &mut Ui, title: &str, action: Option<(&str, Icon)>) -> bool {
    let mut clicked = false;
    let w = ui.available_width();
    ui.allocate_ui_with_layout(
        egui::vec2(w, 36.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.label(
                RichText::new(title)
                    .font(theme::font_m(19.0))
                    .color(theme::TEXT),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some((label, icon)) = action {
                    clicked = button_ex(ui, label, Some(icon), Btn::Ghost, 30.0, true).clicked();
                }
            });
        },
    );
    clicked
}

pub fn skeleton_pulse(ctx: &egui::Context) -> Color32 {
    let time = ctx.input(|i| i.time) as f32;
    let a = 16.0 + 10.0 * (time * 2.4).sin();
    theme::alpha(theme::TEXT, a.max(8.0) as u8)
}

pub fn skeleton_rect(ui: &mut Ui, size: Vec2, radius: u8) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let c = skeleton_pulse(ui.ctx());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(radius), c);
}

pub fn skeleton_cards(ui: &mut Ui, cols: usize, card_w: f32, rows: usize) {
    for _ in 0..rows {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            for _ in 0..cols {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    skeleton_rect(ui, egui::vec2(card_w, card_w), theme::R_MD);
                    skeleton_rect(ui, egui::vec2(card_w * 0.72, 12.0), 6);
                    skeleton_rect(ui, egui::vec2(card_w * 0.46, 10.0), 5);
                });
            }
        });
        ui.add_space(10.0);
    }
}

pub fn skeleton_rows(ui: &mut Ui, count: usize) {
    for _ in 0..count {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            skeleton_rect(ui, egui::vec2(44.0, 44.0), 8);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                ui.add_space(4.0);
                skeleton_rect(ui, egui::vec2(ui.available_width() * 0.42, 13.0), 6);
                skeleton_rect(ui, egui::vec2(ui.available_width() * 0.26, 11.0), 5);
            });
        });
        ui.add_space(12.0);
    }
}

pub fn empty_state(ui: &mut Ui, icon: Icon, title: &str, body: &str) {
    ui.add_space(48.0);
    ui.vertical_centered(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(64.0, 64.0), Sense::hover());
        ui.painter()
            .circle_filled(rect.center(), 32.0, theme::SURFACE_2);
        ui.painter()
            .circle_stroke(rect.center(), 32.0, Stroke::new(1.0_f32, theme::LINE));
        icons::paint(
            &ui.painter().clone(),
            rect.shrink(18.0),
            icon,
            theme::TEXT_FAINT,
        );
        ui.add_space(14.0);
        ui.label(
            RichText::new(title)
                .font(theme::font_m(17.0))
                .color(theme::TEXT),
        );
        ui.add_space(2.0);
        ui.add(
            egui::Label::new(
                RichText::new(body)
                    .font(theme::font(13.0))
                    .color(theme::TEXT_DIM),
            )
            .wrap(),
        );
    });
}

// ---------- track rows & cards ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ItemAction {
    Play,
    PlayNext,
    Enqueue,
    Radio,
    Open,
    Favorite,
    Dislike,
    Remove,
}

pub fn menu_body(ui: &mut Ui, in_queue: bool, action: &mut Option<ItemAction>) {
    let mut item = |ui: &mut Ui, text: &str, a: ItemAction| {
        if ui.button(text).clicked() {
            *action = Some(a);
            ui.close();
        }
    };
    item(ui, "Phát tiếp theo", ItemAction::PlayNext);
    item(ui, "Thêm vào hàng đợi", ItemAction::Enqueue);
    item(ui, "Tạo radio từ bài này", ItemAction::Radio);
    item(ui, "Mở trong trình duyệt", ItemAction::Open);
    item(ui, "Không thích / Ẩn bài này", ItemAction::Dislike);
    if in_queue {
        item(ui, "Xóa khỏi hàng đợi", ItemAction::Remove);
    }
}

fn faint_icon_button(ui: &mut Ui, icon: Icon, tip: &str, active: bool) -> bool {
    // Frameless icon button for use inside rows/cards.
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(30.0, 30.0), Sense::click());
    let t = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("f"), resp.hovered(), 0.10);
    let p = ui.painter().clone();
    if t > 0.01 {
        p.rect_filled(
            rect,
            CornerRadius::same(8),
            theme::alpha(theme::HOVER, (t * 230.0) as u8),
        );
    }
    let col = if active {
        theme::ACCENT
    } else {
        theme::mix(theme::TEXT_FAINT, theme::TEXT, t)
    };
    icons::paint(&p, rect.shrink(6.5), icon, col);
    focus_ring(ui, rect, 8, &resp);
    resp.on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(tip)
        .clicked()
}

/// One list row: index / cover / title-artist / badges / duration / actions.
pub fn track_row(
    ui: &mut Ui,
    art: &mut Art,
    t: &Track,
    index: Option<usize>,
    width: f32,
    fav: bool,
    current: bool,
    playing: bool,
    in_queue: bool,
) -> Option<ItemAction> {
    const H: f32 = 58.0;
    let mut action = None;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, H), Sense::click());
    let hov = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("hov"), resp.hovered(), 0.10);
    let p = ui.painter().clone();
    if current {
        p.rect_filled(
            rect,
            CornerRadius::same(theme::R_MD),
            theme::alpha(theme::ACCENT, 20),
        );
        p.rect_stroke(
            rect,
            CornerRadius::same(theme::R_MD),
            Stroke::new(1.0_f32, theme::alpha(theme::ACCENT, 70)),
            StrokeKind::Inside,
        );
    } else if hov > 0.01 {
        p.rect_filled(
            rect,
            CornerRadius::same(theme::R_MD),
            theme::alpha(theme::HOVER, (hov * 200.0) as u8),
        );
    }

    // cover
    let cover = Rect::from_min_size(
        Pos2::new(rect.left() + 10.0, rect.center().y - 21.0),
        egui::vec2(42.0, 42.0),
    );
    art.paint(
        ui,
        cover,
        t.art_url.as_deref(),
        theme::hash_str(&t.title),
        8,
    );

    // index / playing bars or index
    if let Some(i) = index {
        let ix = rect.left() + 10.0;
        if current && playing {
            // three animated bars
            let time = ui.ctx().input(|k| k.time) as f32;
            for b in 0..3 {
                let hgt = 5.0 + 9.0 * (time * 5.0 + b as f32 * 1.7).sin().abs();
                p.rect_filled(
                    Rect::from_min_size(
                        Pos2::new(ix + 4.0 + b as f32 * 6.0, rect.center().y + 9.0 - hgt),
                        egui::vec2(3.5, hgt),
                    ),
                    CornerRadius::same(2),
                    theme::ACCENT,
                );
            }
        } else {
            p.text(
                Pos2::new(ix + 17.0, rect.center().y),
                Align2::CENTER_CENTER,
                format!("{}", i + 1),
                theme::font(12.0),
                theme::TEXT_FAINT,
            );
        }
    }

    // text
    let text_x = cover.right() + 12.0;
    // Narrow rows (such as the queue drawer) use a tighter right cluster so
    // the title is clipped before the source label instead of under it.
    let compact = rect.width() < 440.0;
    let right_w = if compact { 186.0 } else { 226.0 };
    let text_w = (rect.right() - text_x - right_w - 8.0).max(0.0);
    let title_rect = Rect::from_min_size(
        Pos2::new(text_x, rect.top() + 10.0),
        egui::vec2(text_w, 20.0),
    );
    clipped_label(
        ui,
        title_rect,
        &t.title,
        theme::font_m(13.5),
        if current { theme::ACCENT } else { theme::TEXT },
        true,
    );
    let sub_rect = Rect::from_min_size(
        Pos2::new(text_x, rect.top() + 31.0),
        egui::vec2(text_w, 18.0),
    );
    // The badge sits inline after the artist so it never covers the name.
    let warn = if t.drm_restricted {
        Some(match t.source {
            Source::Archive => "Archive không cho phép phát",
            _ => "Bị khóa DRM",
        })
    } else {
        None
    };
    let artist_w = match warn {
        Some(text) => {
            let pad = 10.0;
            let badge_w = text.len() as f32 * 5.6 + pad;
            (text_w - badge_w - 6.0).max(0.0)
        }
        None => text_w,
    };
    clipped_label(
        ui,
        Rect::from_min_size(sub_rect.min, egui::vec2(artist_w, sub_rect.height())),
        &t.artist,
        theme::font(12.0),
        theme::TEXT_DIM,
        true,
    );
    if let Some(text) = warn {
        let badge_w = text.len() as f32 * 5.6 + 10.0;
        let badge = Rect::from_min_size(
            Pos2::new(sub_rect.left() + artist_w + 6.0, sub_rect.center().y - 6.5),
            egui::vec2(badge_w.min(text_w), 13.0),
        );
        ui.painter().rect_filled(
            badge,
            CornerRadius::same(4),
            theme::alpha(theme::DANGER, 28),
        );
        clipped_label(
            ui,
            badge.shrink2(egui::vec2(4.0, 0.0)),
            text,
            theme::font(10.0),
            theme::DANGER,
            false,
        );
    }

    // right cluster built as a child UI: [more][heart][duration][source]
    let right = Rect::from_min_max(
        Pos2::new(rect.right() - right_w, rect.top()),
        Pos2::new(rect.right() - 8.0, rect.bottom()),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(right)
            .layout(Layout::right_to_left(Align::Center)),
    );
    child.spacing_mut().item_spacing.x = if compact { 6.0 } else { 8.0 };
    // more menu (frameless look)
    child.scope(|ui| {
        ui.style_mut().visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        ui.style_mut().visuals.widgets.inactive.bg_fill = Color32::TRANSPARENT;
        ui.style_mut().visuals.widgets.hovered.weak_bg_fill = theme::HOVER;
        ui.style_mut().visuals.widgets.hovered.bg_fill = theme::HOVER;
        ui.style_mut().visuals.widgets.active.weak_bg_fill = theme::SURFACE_3;
        ui.style_mut().visuals.widgets.active.bg_fill = theme::SURFACE_3;
        ui.style_mut().spacing.button_padding = egui::vec2(6.0, 3.0);
        let menu = egui::containers::menu::MenuButton::from_button(
            egui::Button::new("")
                .min_size(egui::vec2(30.0, 30.0))
                .corner_radius(CornerRadius::same(theme::R_SM)),
        )
        .ui(ui, |ui| menu_body(ui, in_queue, &mut action));
        // Keep this menu icon vector based so its weight matches the other
        // controls at every DPI.
        icons::paint(
            &ui.painter().clone(),
            menu.0.rect.shrink(6.0),
            Icon::More,
            theme::TEXT_DIM,
        );
        focus_ring(ui, menu.0.rect, theme::R_SM, &menu.0);
        let _ = menu.0.on_hover_text("Tùy chọn");
    });
    if faint_icon_button(
        &mut child,
        if fav { Icon::HeartFill } else { Icon::Heart },
        "Yêu thích",
        fav,
    ) {
        action = Some(ItemAction::Favorite);
    }
    child.label(
        RichText::new(if t.duration_ms > 0 {
            fmt_time(t.duration_ms)
        } else {
            "--:--".into()
        })
        .font(theme::font(12.0))
        .color(theme::TEXT_FAINT),
    );
    let c = theme::source_color(t.source);
    child.label(
        RichText::new(t.source.label())
            .font(theme::font_m(11.0))
            .color(c),
    );
    if action.is_none() && (resp.clicked() || resp.double_clicked()) {
        action = Some(ItemAction::Play);
    }
    if let Some(a) = action {
        return Some(a);
    }
    if resp
        .context_menu(|ui| menu_body(ui, in_queue, &mut action))
        .is_some()
    {
        return action;
    }
    focus_ring(ui, rect, theme::R_MD, &resp);
    resp.on_hover_cursor(CursorIcon::PointingHand);
    action
}

/// Square cover card used in grids and carousels.
pub fn track_card(
    ui: &mut Ui,
    art: &mut Art,
    t: &Track,
    width: f32,
    fav: bool,
    current: bool,
    playing: bool,
) -> Option<ItemAction> {
    let total_h = width + 72.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, total_h), Sense::click());
    let hov = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("hov"), resp.hovered(), 0.14);
    let p = ui.painter().clone();

    let art_rect = Rect::from_min_size(
        Pos2::new(rect.left(), rect.top() - 4.0 * hov),
        egui::vec2(width, width),
    );
    soft_shadow(&p, art_rect, theme::R_MD, hov * 0.9);
    art.paint(
        ui,
        art_rect,
        t.art_url.as_deref(),
        theme::hash_str(&t.title),
        theme::R_MD,
    );

    if current {
        p.rect_stroke(
            art_rect.shrink(1.0),
            CornerRadius::same(theme::R_MD),
            Stroke::new(2.0_f32, theme::ACCENT),
            StrokeKind::Inside,
        );
    }

    // source badge (top-left)
    let c = theme::source_color(t.source);
    let sc = badge(
        &p,
        art_rect.min + egui::vec2(8.0, 8.0),
        t.source.label(),
        theme::mix(c, Color32::WHITE, 0.2),
        theme::alpha(Color32::BLACK, 190),
    );
    let _ = sc;
    if current && playing {
        let time = ui.ctx().input(|k| k.time) as f32;
        let br = Rect::from_min_size(
            Pos2::new(art_rect.right() - 34.0, art_rect.top() + 8.0),
            egui::vec2(26.0, 20.0),
        );
        p.rect_filled(br, CornerRadius::same(8), theme::alpha(Color32::BLACK, 190));
        for b in 0..3 {
            let hgt = 4.0 + 9.0 * (time * 5.0 + b as f32 * 1.6).sin().abs();
            p.rect_filled(
                Rect::from_min_size(
                    Pos2::new(br.left() + 5.0 + b as f32 * 6.0, br.bottom() - 5.0 - hgt),
                    egui::vec2(3.5, hgt),
                ),
                CornerRadius::same(2),
                theme::ACCENT,
            );
        }
    }
    // duration badge (bottom-right)
    if t.duration_ms > 0 {
        let txt = fmt_time(t.duration_ms);
        let g = p.layout_no_wrap(txt.clone(), theme::font_m(10.5), theme::TEXT);
        let size = g.size() + egui::vec2(12.0, 6.0);
        let r = Rect::from_min_size(art_rect.max - size - egui::vec2(8.0, 8.0), size);
        p.rect_filled(r, CornerRadius::same(7), theme::alpha(Color32::BLACK, 190));
        p.galley(r.min + egui::vec2(6.0, 3.0), g, theme::TEXT);
    }
    // play FAB, animated on hover
    let fab_r = 21.0;
    let fab_c = Pos2::new(
        art_rect.right() - fab_r - 6.0,
        art_rect.bottom() - fab_r - 6.0,
    );
    if hov > 0.02 {
        let fr = fab_r * (0.72 + 0.28 * hov);
        p.circle_filled(fab_c, fr + 6.0 * hov, theme::alpha(Color32::BLACK, 90));
        p.circle_filled(
            fab_c,
            fr,
            theme::mix(theme::ACCENT, theme::ACCENT_HI, hov * 0.4),
        );
        icons::paint_at(
            &p,
            fab_c + egui::vec2(1.5, 0.0),
            fr * 0.95,
            Icon::Play,
            theme::ON_ACCENT,
        );
    }

    // title / artist
    let title_rect = Rect::from_min_size(
        Pos2::new(rect.left() + 2.0, art_rect.bottom() + 10.0),
        egui::vec2(width - 34.0, 20.0),
    );
    clipped_label(
        ui,
        title_rect,
        &t.title,
        theme::font_m(13.5),
        if current { theme::ACCENT } else { theme::TEXT },
        true,
    );
    let sub_rect = Rect::from_min_size(
        Pos2::new(rect.left() + 2.0, art_rect.bottom() + 31.0),
        egui::vec2(width - 34.0, 18.0),
    );
    clipped_label(
        ui,
        sub_rect,
        &t.artist,
        theme::font(12.0),
        theme::TEXT_DIM,
        true,
    );

    // heart button (bottom-right); only reacts to its own clicks
    let hrect = Rect::from_min_size(
        Pos2::new(rect.right() - 32.0, rect.bottom() - 32.0),
        egui::vec2(32.0, 32.0),
    );
    let hresp = ui.interact(
        hrect,
        ui.id().with(("fav", &t.id, &t.title)),
        Sense::click(),
    );
    let ht = ui
        .ctx()
        .animate_bool_with_time(hresp.id.with("h"), hresp.hovered(), 0.10);
    if ht > 0.01 {
        p.rect_filled(
            hrect,
            CornerRadius::same(8),
            theme::alpha(theme::HOVER, (ht * 220.0) as u8),
        );
    }
    icons::paint(
        &p,
        hrect.shrink(8.0),
        if fav { Icon::HeartFill } else { Icon::Heart },
        if fav {
            theme::ACCENT
        } else {
            theme::mix(theme::TEXT_FAINT, theme::TEXT, ht)
        },
    );
    focus_ring(ui, hrect, 8, &hresp);
    let hresp = hresp
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text("Yêu thích");
    if hresp.clicked() {
        return Some(ItemAction::Favorite);
    }

    let mut action = None;
    if resp.clicked() {
        action = Some(ItemAction::Play);
    }
    if action.is_none() {
        resp.context_menu(|ui| menu_body(ui, false, &mut action));
    }
    focus_ring(ui, rect, theme::R_MD, &resp);
    if action.is_none() {
        resp.on_hover_cursor(CursorIcon::PointingHand);
    }
    action
}

// ---------- cards & panels ----------

pub fn panel_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(theme::SURFACE)
        .stroke(Stroke::new(1.0_f32, theme::LINE))
        .corner_radius(CornerRadius::same(theme::R_LG))
        .inner_margin(Margin::same(18))
}

pub fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(theme::SURFACE_2)
        .stroke(Stroke::new(1.0_f32, theme::LINE))
        .corner_radius(CornerRadius::same(theme::R_MD))
        .inner_margin(Margin::same(14))
}

// ---------- toasts ----------

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Ok,
    Err,
}

pub struct Toast {
    pub text: String,
    pub kind: ToastKind,
    pub at: f64,
}

pub fn push_toast(list: &mut Vec<Toast>, kind: ToastKind, text: impl Into<String>, now: f64) {
    let text: String = text.into();
    if text.trim().is_empty() {
        return;
    }
    // Collapse duplicates so repeated messages do not stack up.
    if let Some(t) = list.iter_mut().rev().find(|t| t.text == text) {
        t.at = now;
        return;
    }
    list.push(Toast {
        text,
        kind,
        at: now,
    });
    if list.len() > 4 {
        list.remove(0);
    }
}

pub fn toasts_ui(ctx: &egui::Context, list: &mut Vec<Toast>, now: f64) {
    const LIFE: f64 = 4.4;
    list.retain(|t| now - t.at < LIFE);
    if list.is_empty() {
        return;
    }
    egui::Area::new(egui::Id::new("duck_tune_toasts"))
        .anchor(
            Align2::RIGHT_BOTTOM,
            egui::vec2(-20.0, -(theme::PLAYER_H + 16.0)),
        )
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            ui.with_layout(Layout::top_down(Align::Max), |ui| {
                for t in list.iter() {
                    let age = (now - t.at) as f32;
                    let alpha =
                        ((age / 0.16).min(1.0)) * (((LIFE as f32 - age) / 0.35).clamp(0.0, 1.0));
                    if alpha <= 0.01 {
                        continue;
                    }
                    let (accent, icon) = match t.kind {
                        ToastKind::Ok => (theme::SUCCESS, Icon::Check),
                        ToastKind::Err => (theme::DANGER, Icon::Close),
                        ToastKind::Info => (theme::INFO, Icon::Sparkle),
                    };
                    egui::Frame::new()
                        .fill(theme::alpha(theme::SURFACE_3, (alpha * 250.0) as u8))
                        .stroke(Stroke::new(
                            1.0_f32,
                            theme::alpha(theme::LINE, (alpha * 255.0) as u8),
                        ))
                        .corner_radius(CornerRadius::same(theme::R_MD))
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.set_max_width(360.0);
                            ui.horizontal(|ui| {
                                icons::paint_at(
                                    &ui.painter().clone(),
                                    ui.cursor().min + egui::vec2(8.0, 10.0),
                                    16.0,
                                    icon,
                                    theme::alpha(accent, (alpha * 255.0) as u8),
                                );
                                ui.add_space(18.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&t.text).font(theme::font(13.0)).color(
                                            theme::alpha(theme::TEXT, (alpha * 255.0) as u8),
                                        ),
                                    )
                                    .wrap(),
                                );
                            });
                        });
                    ui.add_space(6.0);
                }
            });
        });
}
