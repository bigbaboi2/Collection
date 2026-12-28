//! Cover thumbnails, downloaded on background threads.
use crate::ui::icons::{self, Icon};
use crate::ui::{theme, widgets};
use eframe::egui;
use std::collections::HashMap;
use std::io::Read;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_ENTRIES: usize = 80;
const RETRY_COOLDOWN: Duration = Duration::from_secs(30);
const MAX_IMAGE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_DIMENSION: u32 = 4096;

enum CacheState {
    Loading,
    Loaded(egui::TextureHandle),
    Failed(Instant),
}

struct CacheEntry {
    state: CacheState,
    last_used: Instant,
}

pub struct Art {
    cache: HashMap<String, CacheEntry>,
    jobs: Sender<String>,
    done: Receiver<(String, Option<egui::ColorImage>)>,
}

fn load(url: &str) -> Option<egui::ColorImage> {
    let mut r = crate::net::agent().get(url).call().ok()?;
    if !r.status().is_success() {
        return None;
    }
    let content_type = r
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    if !content_type.is_empty() && !content_type.to_ascii_lowercase().starts_with("image/") {
        return None;
    }
    let mut buf = Vec::new();
    r.body_mut()
        .as_reader()
        .take(MAX_IMAGE_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    let img = image::load_from_memory(&buf).ok()?;
    if img.width() == 0
        || img.height() == 0
        || img.width() > MAX_DIMENSION
        || img.height() > MAX_DIMENSION
    {
        return None;
    }
    let side = img.width().min(img.height());
    let img = img
        .crop_imm(
            (img.width() - side) / 2,
            (img.height() - side) / 2,
            side,
            side,
        )
        .thumbnail(320, 320)
        .to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [img.width() as usize, img.height() as usize],
        img.as_raw(),
    ))
}

impl Art {
    pub fn new(ctx: egui::Context) -> Self {
        let (jobs, job_rx) = channel::<String>();
        let (done_tx, done) = channel();
        let job_rx = Arc::new(Mutex::new(job_rx));
        for _ in 0..2 {
            let (rx, tx, ctx) = (job_rx.clone(), done_tx.clone(), ctx.clone());
            std::thread::spawn(move || {
                loop {
                    // Only hold the mutex while receiving; release it before the
                    // (possibly slow) download so the other worker can take jobs.
                    let url = {
                        let guard = match rx.lock() {
                            Ok(g) => g,
                            Err(e) => e.into_inner(),
                        };
                        guard.recv()
                    };
                    let Ok(url) = url else { return };
                    let img = load(&url);
                    if tx.send((url, img)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            });
        }
        Self {
            cache: HashMap::new(),
            jobs,
            done,
        }
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        let done: Vec<_> = self.done.try_iter().collect();
        for (url, img) in done {
            if let Some(entry) = self.cache.get_mut(&url) {
                entry.state = match img {
                    Some(i) => {
                        CacheState::Loaded(ctx.load_texture(&url, i, egui::TextureOptions::LINEAR))
                    }
                    None => CacheState::Failed(now + RETRY_COOLDOWN),
                };
                entry.last_used = now;
            } else {
                let state = match img {
                    Some(i) => {
                        CacheState::Loaded(ctx.load_texture(&url, i, egui::TextureOptions::LINEAR))
                    }
                    None => CacheState::Failed(now + RETRY_COOLDOWN),
                };
                if self.cache.len() >= MAX_ENTRIES {
                    self.evict_one();
                }
                self.cache.insert(
                    url,
                    CacheEntry {
                        state,
                        last_used: now,
                    },
                );
            }
        }
    }

    fn evict_one(&mut self) {
        if let Some(key) = self
            .cache
            .iter()
            .min_by_key(|(_, e)| e.last_used)
            .map(|(k, _)| k.clone())
        {
            self.cache.remove(&key);
        }
    }

    fn get_or_request(&mut self, url: Option<&str>) -> Option<egui::TextureHandle> {
        let url = url.filter(|u| u.starts_with("https://"))?;
        let now = Instant::now();
        let mut request = false;
        let mut tex_out = None;
        if let Some(entry) = self.cache.get_mut(url) {
            entry.last_used = now;
            match &entry.state {
                CacheState::Loaded(tex) => tex_out = Some(tex.clone()),
                CacheState::Loading => {}
                CacheState::Failed(retry) if now < *retry => {}
                CacheState::Failed(_) => {
                    entry.state = CacheState::Loading;
                    request = true;
                }
            }
        } else {
            if self.cache.len() >= MAX_ENTRIES {
                self.evict_one();
            }
            self.cache.insert(
                url.to_string(),
                CacheEntry {
                    state: CacheState::Loading,
                    last_used: now,
                },
            );
            request = true;
        }
        if request {
            let _ = self.jobs.send(url.to_string());
        }
        tex_out
    }

    /// Paint a square cover into `rect`, with a tasteful gradient placeholder
    /// (seeded per track) until the real image arrives.
    pub fn paint(
        &mut self,
        ui: &egui::Ui,
        rect: egui::Rect,
        url: Option<&str>,
        seed: u64,
        radius: u8,
    ) {
        if !ui.is_rect_visible(rect) {
            return;
        }
        if let Some(tex) = self.get_or_request(url) {
            egui::Image::new(&tex)
                .corner_radius(radius)
                .paint_at(ui, rect);
            return;
        }
        let painter = ui.painter().clone();
        let (c0, c1) = theme::palette(seed);
        widgets::gradient_rect(&painter, rect, radius, c0, c1, true);
        let size = rect.width().min(rect.height());
        icons::paint_at(
            &painter,
            rect.center(),
            (size * 0.32).max(12.0),
            Icon::Music,
            theme::alpha(egui::Color32::WHITE, 86),
        );
    }

    /// Paint a rotating circular vinyl disc with the track's cover art in the centre.
    pub fn paint_disc(
        &mut self,
        ui: &egui::Ui,
        center: egui::Pos2,
        radius: f32,
        url: Option<&str>,
        seed: u64,
        angle_rad: f32,
    ) {
        let rect = egui::Rect::from_center_size(center, egui::vec2(radius * 2.0, radius * 2.0));
        if !ui.is_rect_visible(rect) || radius < 8.0 {
            return;
        }
        let p = ui.painter().clone();
        let (c0, c1) = theme::palette(seed);

        // Soft ambient shadow / glow under the disc
        for i in 0..4 {
            let grow = 2.0 + i as f32 * 5.0;
            let a = (28.0 / (1.0 + i as f32 * 0.9)).round() as u8;
            p.circle_filled(
                center + egui::vec2(0.0, 4.0 + i as f32 * 2.0),
                radius + grow,
                egui::Color32::from_rgba_unmultiplied(0, 0, 0, a),
            );
        }
        p.circle_filled(center, radius + 3.0, theme::alpha(c0, 34));

        // Outer vinyl body
        let vinyl_bg = egui::Color32::from_rgb(16, 16, 22);
        p.circle_filled(center, radius, vinyl_bg);
        p.circle_stroke(
            center,
            radius,
            egui::Stroke::new(1.5_f32, theme::alpha(egui::Color32::WHITE, 32)),
        );

        // Subtle vinyl grooves
        for frac in [0.93, 0.87, 0.81] {
            p.circle_stroke(
                center,
                radius * frac,
                egui::Stroke::new(1.0_f32, theme::alpha(egui::Color32::WHITE, 14)),
            );
        }

        // Specular vinyl sheen (subtle opposite arcs)
        let sheen_r = radius * 0.88;
        for base_deg in [-55.0_f32, 125.0_f32] {
            let pts: Vec<egui::Pos2> = (0..=14)
                .map(|i| {
                    let deg = base_deg + i as f32 * 3.0;
                    let a = deg.to_radians();
                    egui::Pos2::new(center.x + sheen_r * a.cos(), center.y + sheen_r * a.sin())
                })
                .collect();
            p.add(egui::Shape::line(
                pts,
                egui::Stroke::new(2.0_f32, theme::alpha(egui::Color32::WHITE, 18)),
            ));
        }

        // Inner circular cover art
        let art_r = radius * 0.72;
        const SEGMENTS: usize = 64;
        if let Some(tex) = self.get_or_request(url) {
            let mut mesh = egui::Mesh::with_texture(tex.id());
            mesh.vertices.push(egui::epaint::Vertex {
                pos: center,
                uv: egui::pos2(0.5, 0.5),
                color: egui::Color32::WHITE,
            });
            for i in 0..SEGMENTS {
                let theta = std::f32::consts::TAU * i as f32 / SEGMENTS as f32;
                let uv_a = theta - angle_rad;
                mesh.vertices.push(egui::epaint::Vertex {
                    pos: egui::pos2(
                        center.x + art_r * theta.cos(),
                        center.y + art_r * theta.sin(),
                    ),
                    uv: egui::pos2(0.5 + 0.5 * uv_a.cos(), 0.5 + 0.5 * uv_a.sin()),
                    color: egui::Color32::WHITE,
                });
            }
            for i in 0..SEGMENTS {
                let a = 1 + i as u32;
                let b = 1 + ((i + 1) % SEGMENTS) as u32;
                mesh.add_triangle(0, a, b);
            }
            p.add(egui::Shape::mesh(mesh));
        } else {
            let mut mesh = egui::Mesh::default();
            mesh.colored_vertex(center, theme::mix(c0, c1, 0.5));
            for i in 0..SEGMENTS {
                let theta = std::f32::consts::TAU * i as f32 / SEGMENTS as f32;
                let t = 0.5 + 0.5 * (theta - angle_rad).sin();
                mesh.colored_vertex(
                    egui::pos2(
                        center.x + art_r * theta.cos(),
                        center.y + art_r * theta.sin(),
                    ),
                    theme::mix(c0, c1, t),
                );
            }
            for i in 0..SEGMENTS {
                let a = 1 + i as u32;
                let b = 1 + ((i + 1) % SEGMENTS) as u32;
                mesh.add_triangle(0, a, b);
            }
            p.add(egui::Shape::mesh(mesh));
            icons::paint_at(
                &p,
                center,
                (art_r * 0.52).max(16.0),
                Icon::Music,
                theme::alpha(egui::Color32::WHITE, 110),
            );
        }

        // Crisp ring around cover art
        p.circle_stroke(
            center,
            art_r,
            egui::Stroke::new(1.5_f32, theme::alpha(egui::Color32::BLACK, 120)),
        );

        // Center vinyl spindle
        let spindle_r = (radius * 0.085).clamp(7.0, 13.0);
        p.circle_filled(
            center,
            spindle_r + 3.0,
            egui::Color32::from_rgba_unmultiplied(10, 10, 14, 210),
        );
        p.circle_stroke(
            center,
            spindle_r + 3.0,
            egui::Stroke::new(1.2_f32, theme::alpha(theme::ACCENT, 170)),
        );
        p.circle_filled(center, spindle_r * 0.55, theme::BG);
    }
}
