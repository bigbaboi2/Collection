//! Design tokens, typography and global egui styling for DuckTune.
//!
//! Everything the interface paints pulls its colours, radii and font sizes
//! from here, so the whole app keeps one consistent, commercial-grade look.
use crate::model::Source;
use eframe::egui::{self, Color32, FontFamily, FontId, Stroke, TextStyle};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

// ---------- Palette ----------

/// Window / page background.
pub const BG: Color32 = Color32::from_rgb(9, 9, 13);
/// Sidebar and player bar.
pub const BG_RAISED: Color32 = Color32::from_rgb(13, 13, 18);
/// Cards, panels.
pub const SURFACE: Color32 = Color32::from_rgb(18, 18, 25);
/// Inputs, nested blocks.
pub const SURFACE_2: Color32 = Color32::from_rgb(23, 23, 32);
/// Buttons, hovered cards.
pub const SURFACE_3: Color32 = Color32::from_rgb(31, 31, 42);
/// Hover layer.
pub const HOVER: Color32 = Color32::from_rgb(39, 39, 53);
/// Hairline borders.
pub const LINE: Color32 = Color32::from_rgb(38, 38, 51);

pub const TEXT: Color32 = Color32::from_rgb(243, 243, 249);
pub const TEXT_DIM: Color32 = Color32::from_rgb(163, 163, 180);
pub const TEXT_FAINT: Color32 = Color32::from_rgb(126, 126, 146);

pub const ACCENT: Color32 = Color32::from_rgb(255, 179, 38);
pub const ACCENT_HI: Color32 = Color32::from_rgb(255, 205, 105);
pub const ACCENT_LO: Color32 = Color32::from_rgb(226, 120, 24);
pub const ON_ACCENT: Color32 = Color32::from_rgb(26, 17, 2);

pub const SUCCESS: Color32 = Color32::from_rgb(64, 214, 156);
pub const DANGER: Color32 = Color32::from_rgb(248, 116, 116);
pub const INFO: Color32 = Color32::from_rgb(112, 168, 255);

pub const SPOTIFY: Color32 = Color32::from_rgb(30, 215, 96);
pub const SOUNDCLOUD: Color32 = Color32::from_rgb(255, 119, 40);
pub const YOUTUBE: Color32 = Color32::from_rgb(255, 84, 74);

// ---------- Radii & metrics ----------

pub const R_SM: u8 = 9;
pub const R_MD: u8 = 12;
pub const R_LG: u8 = 16;
pub const R_XL: u8 = 22;

pub const RAIL_W: f32 = 238.0;
pub const PLAYER_H: f32 = 92.0;
pub const TOPBAR_H: f32 = 62.0;
pub const CONTENT_MAX: f32 = 1320.0;

// ---------- Colour helpers ----------

pub fn alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_premultiplied(
        (c.r() as u32 * a as u32 / 255) as u8,
        (c.g() as u32 * a as u32 / 255) as u8,
        (c.b() as u32 * a as u32 / 255) as u8,
        a,
    )
}

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

pub fn source_color(s: Source) -> Color32 {
    match s {
        Source::Spotify => SPOTIFY,
        Source::Audius => Color32::from_rgb(162, 56, 255),
        Source::SoundCloud => SOUNDCLOUD,
        Source::YouTube => YOUTUBE,
        Source::Jamendo => Color32::from_rgb(228, 76, 128),
        Source::Archive => Color32::from_rgb(120, 178, 224),
    }
}

/// Duotone gradient pair for cover placeholder, seeded by a hash.
pub const PALETTES: [(Color32, Color32); 8] = [
    (
        Color32::from_rgb(92, 48, 122),
        Color32::from_rgb(34, 20, 58),
    ),
    (
        Color32::from_rgb(24, 92, 108),
        Color32::from_rgb(12, 34, 52),
    ),
    (
        Color32::from_rgb(142, 82, 28),
        Color32::from_rgb(52, 26, 14),
    ),
    (Color32::from_rgb(38, 96, 68), Color32::from_rgb(14, 38, 32)),
    (
        Color32::from_rgb(126, 44, 68),
        Color32::from_rgb(48, 18, 34),
    ),
    (
        Color32::from_rgb(44, 64, 134),
        Color32::from_rgb(18, 24, 58),
    ),
    (Color32::from_rgb(90, 88, 40), Color32::from_rgb(34, 32, 16)),
    (Color32::from_rgb(70, 70, 86), Color32::from_rgb(24, 24, 34)),
];

pub fn palette(seed: u64) -> (Color32, Color32) {
    PALETTES[(seed % PALETTES.len() as u64) as usize]
}

pub fn hash_str(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

// ---------- Typography ----------

static HAS_DISPLAY: AtomicBool = AtomicBool::new(false);

fn display_family() -> FontFamily {
    if HAS_DISPLAY.load(Ordering::Relaxed) {
        FontFamily::Name("display".into())
    } else {
        FontFamily::Proportional
    }
}

/// Regular UI text.
#[inline]
pub fn font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

/// Semi-bold text: titles, buttons, active labels.
#[inline]
pub fn font_m(size: f32) -> FontId {
    FontId::new(size, display_family())
}

fn read_font(dir: &str, names: &[&str]) -> Option<Vec<u8>> {
    names
        .iter()
        .find_map(|n| std::fs::read(format!("{dir}\\{n}")).ok())
        .filter(|b| b.len() > 1024)
}

/// Load a clean system font (Segoe UI on Windows, DejaVu elsewhere) so
/// Vietnamese diacritics render well, and register a semi-bold display face.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let windows = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let dir = format!("{windows}\\Fonts");
    let mut regular = read_font(&dir, &["segoeui.ttf", "arial.ttf", "tahoma.ttf"]);
    if regular.is_none() {
        for p in [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
        ] {
            if let Ok(b) = std::fs::read(p) {
                regular = Some(b);
                break;
            }
        }
    }
    if let Some(bytes) = regular {
        fonts
            .font_data
            .insert("body".into(), Arc::new(egui::FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "body".into());
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .push("body".into());
    }
    if let Some(bytes) = read_font(&dir, &["consola.ttf", "cour.ttf"]) {
        fonts
            .font_data
            .insert("mono".into(), Arc::new(egui::FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "mono".into());
    }
    let fallback = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let medium = read_font(
        &dir,
        &["seguisb.ttf", "seguisb.ttf", "segoeuib.ttf", "segoeui.ttf"],
    );
    if let Some(bytes) = medium {
        fonts.font_data.insert(
            "display".into(),
            Arc::new(egui::FontData::from_owned(bytes)),
        );
        let mut list = vec!["display".to_string()];
        list.extend(fallback.iter().cloned());
        fonts
            .families
            .insert(FontFamily::Name("display".into()), list);
        HAS_DISPLAY.store(true, Ordering::Relaxed);
    }
    ctx.set_fonts(fonts);
}

/// Apply the complete visual style. Call once at startup.
pub fn install(ctx: &egui::Context) {
    install_fonts(ctx);

    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = SURFACE;
    v.extreme_bg_color = SURFACE_2;
    v.faint_bg_color = SURFACE;
    v.window_stroke = Stroke::new(1.0_f32, LINE);
    v.window_corner_radius = egui::CornerRadius::same(R_MD);
    v.menu_corner_radius = egui::CornerRadius::same(R_SM);
    v.window_shadow = egui::Shadow {
        offset: [0, 10],
        blur: 32,
        spread: 0,
        color: Color32::from_black_alpha(110),
    };
    v.popup_shadow = egui::Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha(110),
    };
    v.selection.bg_fill = alpha(ACCENT, 56);
    v.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    v.hyperlink_color = ACCENT;
    v.override_text_color = None;
    // Rounded, flat, restrained chrome.
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = egui::CornerRadius::same(R_SM);
        w.expansion = 0.0;
    }
    v.widgets.noninteractive.bg_fill = SURFACE;
    v.widgets.noninteractive.weak_bg_fill = SURFACE;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.inactive.bg_fill = SURFACE_3;
    v.widgets.inactive.weak_bg_fill = SURFACE_2;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, LINE);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.hovered.bg_fill = HOVER;
    v.widgets.hovered.weak_bg_fill = HOVER;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(58, 58, 76));
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.active.bg_fill = SURFACE_3;
    v.widgets.active.weak_bg_fill = SURFACE_3;
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.open.bg_fill = SURFACE_3;
    v.widgets.open.weak_bg_fill = SURFACE_3;
    v.widgets.open.bg_stroke = Stroke::new(1.0_f32, LINE);

    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals(v);

    ctx.style_mut(|s| {
        s.text_styles = [
            (TextStyle::Heading, font_m(26.0)),
            (TextStyle::Body, font(14.0)),
            (TextStyle::Button, font_m(13.5)),
            (TextStyle::Small, font(12.0)),
            (
                TextStyle::Monospace,
                FontId::new(12.5, FontFamily::Monospace),
            ),
        ]
        .into();
        s.spacing.item_spacing = egui::vec2(8.0, 8.0);
        s.spacing.button_padding = egui::vec2(12.0, 7.0);
        s.spacing.window_margin = egui::Margin::same(14);
        s.spacing.menu_margin = egui::Margin::same(6);
        s.spacing.interact_size.y = 32.0;
        s.spacing.scroll = egui::style::ScrollStyle {
            floating: true,
            bar_width: 10.0,
            floating_width: 5.0,
            floating_allocated_width: 4.0,
            handle_min_length: 40.0,
            bar_inner_margin: 4.0,
            bar_outer_margin: 2.0,
            ..egui::style::ScrollStyle::thin()
        };
    });
}
