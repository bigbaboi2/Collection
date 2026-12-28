//! Crisp vector icons drawn with the painter: no emoji lookups, same weight
//! at every DPI, fully consistent with the app's palette.
use crate::ui::theme;
use eframe::egui::{self, Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Play,
    Pause,
    Stop,
    Prev,
    Next,
    Shuffle,
    Repeat,
    RepeatOne,
    Heart,
    HeartFill,
    Search,
    Home,
    Library,
    Clock,
    Queue,
    Settings,
    Volume,
    VolumeLow,
    Mute,
    More,
    MoreVert,
    Plus,
    Check,
    ChevronLeft,
    ChevronRight,
    ChevronDown,
    ChevronUp,
    Refresh,
    Download,
    External,
    Trash,
    Music,
    Sparkle,
    Close,
    User,
    Grid,
    List,
    Radio,
    TrendUp,
    Lyrics,
}

fn arc_pts(center: Pos2, r: f32, a0: f32, a1: f32, n: usize, sx: f32, sy: f32) -> Vec<Pos2> {
    (0..=n)
        .map(|i| {
            let t = a0 + (a1 - a0) * i as f32 / n as f32;
            let a = t.to_radians();
            Pos2::new(center.x + sx * r * a.cos(), center.y + sy * r * a.sin())
        })
        .collect()
}

fn arrow_head(p: &Painter, tip: Pos2, dir_deg: f32, size: f32, color: Color32) {
    let a = dir_deg.to_radians();
    let back = Pos2::new(tip.x - a.cos() * size, tip.y - a.sin() * size);
    let n = egui::vec2(-a.sin() * size * 0.55, a.cos() * size * 0.55);
    p.add(Shape::convex_polygon(
        vec![tip, back + n, back - n],
        color,
        Stroke::NONE,
    ));
}

/// Filled polygon triangulated from a centre point (safe for star-shaped
/// outlines such as hearts and sparkles).
fn fill_fan(p: &Painter, pts: &[Pos2], center: Pos2, color: Color32) {
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(center, color);
    for pt in pts {
        mesh.colored_vertex(*pt, color);
    }
    for i in 0..pts.len() {
        let a = 1 + i as u32;
        let b = 1 + ((i + 1) % pts.len()) as u32;
        mesh.add_triangle(0, a, b);
    }
    p.add(Shape::mesh(mesh));
}

fn heart_pts(center: Pos2, size: f32, n: usize) -> Vec<Pos2> {
    let k = size / 24.0;
    (0..n)
        .map(|i| {
            let t = std::f32::consts::TAU * i as f32 / n as f32;
            let x = 16.0 * t.sin().powi(3);
            let y =
                13.0 * t.cos() - 5.0 * (2.0 * t).cos() - 2.0 * (3.0 * t).cos() - (4.0 * t).cos();
            // Screen space: y grows downward, so flip and gently recentre.
            Pos2::new(center.x + x * k * 0.74, center.y + (-y * 0.74 - 2.6) * k)
        })
        .collect()
}

/// Paint an icon inside `rect` (centred, sized to the smaller side).
pub fn paint(p: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let size = rect.width().min(rect.height());
    paint_at(p, rect.center(), size, icon, color);
}

/// Paint an icon at `center` on a 24x24 grid scaled to `size`.
pub fn paint_at(p: &Painter, center: Pos2, size: f32, icon: Icon, color: Color32) {
    let k = size / 24.0;
    let pt = |x: f32, y: f32| Pos2::new(center.x + (x - 12.0) * k, center.y + (y - 12.0) * k);
    let w = (size * 0.088).clamp(1.15, 2.4);
    let st = Stroke::new(w, color);
    let line = |a: (f32, f32), b: (f32, f32)| {
        p.line_segment([pt(a.0, a.1), pt(b.0, b.1)], st);
    };
    let poly = |pts: &[(f32, f32)]| {
        p.add(Shape::convex_polygon(
            pts.iter().map(|(x, y)| pt(*x, *y)).collect(),
            color,
            Stroke::NONE,
        ))
    };
    let path = |pts: &[(f32, f32)]| {
        p.add(Shape::line(
            pts.iter().map(|(x, y)| pt(*x, *y)).collect::<Vec<_>>(),
            st,
        ));
    };
    let dot = |cx: f32, cy: f32, r: f32| {
        p.circle_filled(pt(cx, cy), r * k, color);
    };
    let ring = |cx: f32, cy: f32, r: f32| {
        p.circle_stroke(pt(cx, cy), r * k, Stroke::new(w, color));
    };
    let rrect = |x0: f32, y0: f32, x1: f32, y1: f32, r: f32| {
        p.rect_filled(
            Rect::from_min_max(pt(x0, y0), pt(x1, y1)),
            CornerRadius::same((r * k).round() as u8),
            color,
        );
    };
    match icon {
        Icon::Play => {
            poly(&[(8.2, 5.0), (19.4, 12.0), (8.2, 19.0)]);
        }
        Icon::Pause => {
            rrect(6.8, 5.2, 10.6, 18.8, 1.4);
            rrect(13.4, 5.2, 17.2, 18.8, 1.4);
        }
        Icon::Stop => rrect(6.4, 6.4, 17.6, 17.6, 2.2),
        Icon::Prev => {
            poly(&[(18.4, 5.2), (8.4, 12.0), (18.4, 18.8)]);
            rrect(5.4, 5.2, 7.6, 18.8, 1.2);
        }
        Icon::Next => {
            poly(&[(5.6, 5.2), (15.6, 12.0), (5.6, 18.8)]);
            rrect(16.4, 5.2, 18.6, 18.8, 1.2);
        }
        Icon::Shuffle => {
            path(&[(3.6, 7.0), (7.6, 7.0), (16.4, 17.0), (20.0, 17.0)]);
            path(&[(3.6, 17.0), (7.6, 17.0), (16.4, 7.0), (20.0, 7.0)]);
            arrow_head(p, pt(20.6, 17.0), 0.0, 3.2 * k, color);
            arrow_head(p, pt(20.6, 7.0), 0.0, 3.2 * k, color);
        }
        Icon::Repeat | Icon::RepeatOne => {
            path(&[(5.0, 10.6), (5.0, 7.2), (8.0, 7.2), (16.6, 7.2)]);
            arrow_head(p, pt(19.4, 7.2), 0.0, 3.4 * k, color);
            path(&[(19.0, 13.4), (19.0, 16.8), (16.0, 16.8), (7.4, 16.8)]);
            arrow_head(p, pt(4.6, 16.8), 180.0, 3.4 * k, color);
            if icon == Icon::RepeatOne {
                p.text(
                    pt(12.0, 12.0),
                    egui::Align2::CENTER_CENTER,
                    "1",
                    theme::font_m((size * 0.34).max(8.0)),
                    color,
                );
            }
        }
        Icon::Heart => {
            let mut pts = heart_pts(center, size, 44);
            // Drop the two cusp vertices (top notch and bottom point) so the
            // tessellator does not emit a miter spike through the icon.
            if pts.len() > 4 {
                pts.remove(0);
                pts.remove(pts.len() / 2);
            }
            // Slightly heavier outline so the empty heart reads clearly.
            p.add(Shape::closed_line(pts, Stroke::new(w * 1.2, color)));
        }
        Icon::HeartFill => {
            let mut pts = heart_pts(center, size, 44);
            if pts.len() > 4 {
                pts.remove(0);
                pts.remove(pts.len() / 2);
            }
            let c = pt(12.0, 11.2);
            fill_fan(p, &pts, c, color);
        }
        Icon::Search => {
            ring(10.6, 10.6, 6.1);
            p.line_segment(
                [pt(15.2, 15.2), pt(19.6, 19.6)],
                Stroke::new(w * 1.1, color),
            );
        }
        Icon::Home => {
            path(&[(3.4, 11.2), (12.0, 4.0), (20.6, 11.2)]);
            path(&[(5.8, 10.4), (5.8, 19.8), (18.2, 19.8), (18.2, 10.4)]);
            path(&[(9.8, 19.8), (9.8, 14.2), (14.2, 14.2), (14.2, 19.8)]);
        }
        Icon::Library => {
            rrect(4.2, 5.0, 6.6, 19.2, 1.4);
            rrect(9.4, 5.0, 11.8, 19.2, 1.4);
            poly(&[(14.4, 5.2), (18.0, 4.2), (20.6, 18.2), (17.2, 19.2)]);
        }
        Icon::Clock => {
            ring(12.0, 12.0, 8.0);
            path(&[(12.0, 7.4), (12.0, 12.0), (15.6, 14.0)]);
        }
        Icon::Queue => {
            for y in [7.0, 12.0, 17.0] {
                p.line_segment([pt(4.0, y), pt(20.0, y)], st);
            }
        }
        Icon::Settings => {
            // Gear: thick teeth around a ring with a centre hole.
            for i in 0..8 {
                let a = (i as f32 * 45.0).to_radians();
                let (s, c) = a.sin_cos();
                p.line_segment(
                    [
                        Pos2::new(
                            pt(12.0, 12.0).x + c * 6.0 * k,
                            pt(12.0, 12.0).y + s * 6.0 * k,
                        ),
                        Pos2::new(
                            pt(12.0, 12.0).x + c * 9.4 * k,
                            pt(12.0, 12.0).y + s * 9.4 * k,
                        ),
                    ],
                    Stroke::new(w * 2.1, color),
                );
            }
            ring(12.0, 12.0, 6.6);
            ring(12.0, 12.0, 2.6);
        }
        Icon::Volume | Icon::VolumeLow => {
            poly(&[
                (3.8, 9.4),
                (7.4, 9.4),
                (11.8, 5.6),
                (11.8, 18.4),
                (7.4, 14.6),
                (3.8, 14.6),
            ]);
            let c = pt(12.4, 12.0);
            p.add(Shape::line(
                arc_pts(c, 4.4 * k, -52.0, 52.0, 10, 1.0, 1.0),
                st,
            ));
            if icon == Icon::Volume {
                p.add(Shape::line(
                    arc_pts(c, 7.6 * k, -52.0, 52.0, 12, 1.0, 1.0),
                    st,
                ));
            }
        }
        Icon::Mute => {
            poly(&[
                (3.8, 9.4),
                (7.4, 9.4),
                (11.8, 5.6),
                (11.8, 18.4),
                (7.4, 14.6),
                (3.8, 14.6),
            ]);
            line((15.4, 9.4), (20.6, 14.6));
            line((20.6, 9.4), (15.4, 14.6));
        }
        Icon::More => {
            dot(6.2, 12.0, 1.5);
            dot(12.0, 12.0, 1.5);
            dot(17.8, 12.0, 1.5);
        }
        Icon::MoreVert => {
            dot(12.0, 6.2, 1.5);
            dot(12.0, 12.0, 1.5);
            dot(12.0, 17.8, 1.5);
        }
        Icon::Plus => {
            line((12.0, 5.0), (12.0, 19.0));
            line((5.0, 12.0), (19.0, 12.0));
        }
        Icon::Check => path(&[(5.0, 12.6), (9.8, 17.4), (19.0, 7.4)]),
        Icon::ChevronLeft => path(&[(14.6, 6.2), (9.0, 12.0), (14.6, 17.8)]),
        Icon::ChevronRight => path(&[(9.4, 6.2), (15.0, 12.0), (9.4, 17.8)]),
        Icon::ChevronDown => path(&[(6.2, 9.4), (12.0, 15.0), (17.8, 9.4)]),
        Icon::ChevronUp => path(&[(6.2, 14.6), (12.0, 9.0), (17.8, 14.6)]),
        Icon::Refresh => {
            p.add(Shape::line(
                arc_pts(pt(12.0, 12.0), 7.0 * k, -70.0, 240.0, 22, 1.0, 1.0),
                st,
            ));
            let tip = pt(12.0 + 7.0 * 0.34, 12.0 - 7.0 * 0.94);
            arrow_head(p, tip, 18.0, 3.4 * k, color);
        }
        Icon::Download => {
            line((12.0, 4.0), (12.0, 15.4));
            line((7.2, 11.0), (12.0, 15.8));
            line((16.8, 11.0), (12.0, 15.8));
            line((4.8, 19.6), (19.2, 19.6));
        }
        Icon::External => {
            path(&[
                (18.4, 12.8),
                (18.4, 19.4),
                (4.6, 19.4),
                (4.6, 5.6),
                (11.4, 5.6),
            ]);
            line((13.6, 10.4), (19.6, 4.4));
            arrow_head(p, pt(20.2, 3.8), -45.0, 3.6 * k, color);
        }
        Icon::Trash => {
            line((4.2, 7.2), (19.8, 7.2));
            path(&[(9.4, 7.2), (9.4, 4.6), (14.6, 4.6), (14.6, 7.2)]);
            path(&[(6.4, 7.2), (7.4, 19.6), (16.6, 19.6), (17.6, 7.2)]);
            line((10.4, 10.6), (10.7, 16.4));
            line((13.6, 10.6), (13.3, 16.4));
        }
        Icon::Music => {
            dot(7.0, 17.2, 2.3);
            dot(16.2, 15.6, 2.3);
            line((9.3, 17.2), (9.3, 6.2));
            line((18.5, 15.6), (18.5, 4.6));
            line((9.3, 6.2), (18.5, 4.6));
        }
        Icon::Sparkle => {
            let pts = vec![
                pt(12.0, 3.2),
                pt(13.8, 10.2),
                pt(20.8, 12.0),
                pt(13.8, 13.8),
                pt(12.0, 20.8),
                pt(10.2, 13.8),
                pt(3.2, 12.0),
                pt(10.2, 10.2),
            ];
            fill_fan(p, &pts, pt(12.0, 12.0), color);
        }
        Icon::Close => {
            line((6.0, 6.0), (18.0, 18.0));
            line((18.0, 6.0), (6.0, 18.0));
        }
        Icon::User => {
            ring(12.0, 8.4, 3.7);
            p.add(Shape::line(
                arc_pts(pt(12.0, 20.6), 6.8 * k, 196.0, 344.0, 14, 1.0, 1.0),
                st,
            ));
        }
        Icon::Grid => {
            for (x, y) in [(4.4, 4.4), (13.4, 4.4), (4.4, 13.4), (13.4, 13.4)] {
                rrect(x, y, x + 6.2, y + 6.2, 1.4);
            }
        }
        Icon::List => {
            for y in [7.0, 12.0, 17.0] {
                dot(5.6, y, 1.3);
                p.line_segment([pt(9.2, y), pt(19.6, y)], st);
            }
        }
        Icon::Radio => {
            ring(12.0, 13.0, 7.4);
            dot(12.0, 13.0, 2.4);
            line((8.6, 6.2), (16.8, 2.8));
        }
        Icon::TrendUp => {
            path(&[(4.0, 16.4), (9.0, 11.4), (13.0, 14.6), (20.0, 7.4)]);
            arrow_head(p, pt(20.8, 6.6), -46.0, 3.6 * k, color);
        }
        Icon::Lyrics => {
            // Microphone: capsule, cradle arc, stem and base.
            rrect(9.2, 3.2, 14.8, 12.6, 2.8);
            p.add(Shape::line(
                arc_pts(pt(12.0, 11.4), 5.4 * k, 8.0, 172.0, 14, 1.0, 1.0),
                st,
            ));
            line((12.0, 16.8), (12.0, 20.4));
            line((8.6, 20.6), (15.4, 20.6));
        }
    }
}

const APP_ICON_PNG: &[u8] = include_bytes!("../../assets/app_icon.png");

/// Paint the DuckTune brand icon from the embedded PNG inside `rect`.
pub fn paint_app_icon(ui: &egui::Ui, rect: Rect) {
    static TEX: std::sync::OnceLock<egui::TextureHandle> = std::sync::OnceLock::new();
    let tex = TEX.get_or_init(|| {
        let img = image::load_from_memory(APP_ICON_PNG)
            .expect("valid embedded app_icon.png")
            .to_rgba8();
        let size = [img.width() as usize, img.height() as usize];
        let color_img = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
        ui.ctx()
            .load_texture("ducktune_app_icon", color_img, egui::TextureOptions::LINEAR)
    });
    egui::Image::new(tex).paint_at(ui, rect);
}

/// Decode the embedded PNG as the window/taskbar icon for DuckTune.
pub fn app_icon_data() -> egui::IconData {
    let img = image::load_from_memory(APP_ICON_PNG)
        .expect("valid embedded app_icon.png")
        .to_rgba8();
    let (width, height) = img.dimensions();
    egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    }
}
