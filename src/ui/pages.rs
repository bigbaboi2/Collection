//! Page layouts: Home, Search, Library, Favorites, Queue, History, Settings.
use super::icons::{self, Icon};
use super::theme;
use super::widgets::{self, Btn, ItemAction, ToastKind};
use super::{App, LyricsState, Msg, SearchMatch, Snap, View, idx, source_idx};
use crate::auth::{self, Service};
use crate::engine::{Cmd, lock};
use crate::lyrics::{self, Lyrics};
use crate::model::{Playlist, Source, Track, fmt_time};
use crate::store::{self, Settings};
use crate::{spotify, ytdlp};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, Layout, Margin, Pos2, Rect, RichText,
    Sense, Stroke, StrokeKind, Ui,
};

fn greeting() -> &'static str {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let hour = (secs / 3600 + 7) % 24;
    match hour {
        5..=10 => "Chào buổi sáng",
        11..=13 => "Chào buổi trưa",
        14..=17 => "Chào buổi chiều",
        _ => "Chào buổi tối",
    }
}

fn pill(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) {
    let g = ui
        .painter()
        .layout_no_wrap(text.to_owned(), theme::font_m(11.0), fg);
    let size = g.size() + egui::vec2(18.0, 8.0);
    let (r, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter()
        .rect_filled(r, CornerRadius::same((size.y / 2.0) as u8), bg);
    ui.painter().galley(r.min + egui::vec2(9.0, 4.0), g, fg);
}

fn kv(ui: &mut Ui, k: &str, v: &str) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(k)
                .font(theme::font(12.5))
                .color(theme::TEXT_FAINT),
        );
        ui.add_space(4.0);
        ui.label(RichText::new(v).font(theme::font(12.5)).color(theme::TEXT));
    });
}

fn redirect_row(ui: &mut Ui, uri: &str) -> bool {
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Redirect URI")
                .font(theme::font(12.5))
                .color(theme::TEXT_FAINT),
        );
        ui.add_space(2.0);
        ui.label(
            RichText::new(uri)
                .font(egui::FontId::new(12.0, egui::FontFamily::Monospace))
                .color(theme::TEXT_DIM),
        );
        if widgets::button_ex(ui, "Sao chép", None, Btn::Ghost, 26.0, true).clicked() {
            clicked = true;
        }
    });
    clicked
}

fn source_logged_in(s: Source) -> bool {
    match s {
        Source::Spotify => Service::Spotify.logged_in() || spotify::logged_in(),
        Source::SoundCloud => Service::SoundCloud.logged_in(),
        Source::YouTube => Service::Google.logged_in(),
        Source::Audius | Source::Jamendo | Source::Archive => true,
    }
}

fn interleave_by_source(tracks: &[Track]) -> Vec<Track> {
    // Group by source, preserving each provider's own ranking inside the group,
    // then take one result at a time from each source so the list is mixed
    // instead of one whole source followed by the next.
    let mut groups: Vec<(Source, Vec<Track>)> = Vec::new();
    for t in tracks {
        if let Some(g) = groups.iter_mut().find(|(s, _)| *s == t.source) {
            g.1.push(t.clone());
        } else {
            groups.push((t.source, vec![t.clone()]));
        }
    }
    let order: [Source; 3] = Source::ALL;
    groups.sort_by_key(|(s, _)| order.iter().position(|x| *x == *s).unwrap_or(usize::MAX));
    let mut result = Vec::with_capacity(tracks.len());
    let mut idxs = vec![0usize; groups.len()];
    let mut remaining = tracks.len();
    while remaining > 0 {
        for g in 0..groups.len() {
            if idxs[g] < groups[g].1.len() {
                result.push(groups[g].1[idxs[g]].clone());
                idxs[g] += 1;
                remaining -= 1;
            }
        }
    }
    result
}

impl App {
    pub fn page(&mut self, ui: &mut Ui, snap: &Snap) {
        // The queue is a drawer drawn on top of this page, so the page
        // underneath stays visible and unchanged.
        match self.view {
            View::Home => self.home_page(ui, snap),
            View::Search => self.search_page(ui, snap),
            View::Library => self.library_page(ui, snap),
            View::Favorites => self.favorites_page(ui, snap),
            View::Queue => self.queue_page(ui, snap),
            View::History => self.history_page(ui, snap),
            View::NowPlaying => self.now_playing_page(ui, snap),
            View::Settings => self.settings_page(ui, snap),
        }
    }

    /// Queue drawer overlay: keeps the current page visible underneath.
    pub fn queue_drawer(&mut self, ctx: &egui::Context, snap: &Snap) {
        let screen = ctx.content_rect();
        let area_h = (screen.height() - theme::PLAYER_H).max(120.0);
        let drawer_w = 430.0_f32.min((screen.width() - 24.0).max(260.0));
        let drawer_h = (area_h - 24.0).max(100.0);
        let mut close = false;

        let backdrop = Rect::from_min_size(screen.min, egui::vec2(screen.width(), area_h));
        egui::Area::new(egui::Id::new("queue_drawer_backdrop"))
            .order(egui::Order::Foreground)
            .fixed_pos(backdrop.min)
            .show(ctx, |ui| {
                let (r, resp) = ui.allocate_exact_size(backdrop.size(), Sense::click());
                ui.painter()
                    .rect_filled(r, 0.0, Color32::from_black_alpha(110));
                if resp.clicked() {
                    close = true;
                }
            });

        let pos = Pos2::new(screen.right() - drawer_w - 12.0, screen.top() + 12.0);
        egui::Area::new(egui::Id::new("queue_drawer"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                let frame = egui::Frame::new()
                    .fill(theme::BG_RAISED)
                    .stroke(Stroke::new(1.0_f32, theme::LINE))
                    .corner_radius(CornerRadius::same(theme::R_LG))
                    .inner_margin(Margin::same(16));
                frame.show(ui, |ui| {
                    ui.set_width(drawer_w - 32.0);
                    ui.set_min_height(drawer_h - 32.0);
                    ui.set_max_height(drawer_h - 32.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Hàng đợi")
                                .font(theme::font_m(17.0))
                                .color(theme::TEXT),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if widgets::icon_button(
                                ui,
                                Icon::Close,
                                "Đóng hàng đợi (Esc)",
                                false,
                                34.0,
                            ) {
                                close = true;
                            }
                        });
                    });
                    ui.add_space(6.0);
                    let queue = snap.queue.clone();
                    self.queue_list(ui, &queue, snap);
                });
            });

        if close {
            self.queue_open = false;
        }
    }

    // ---------- shared building blocks ----------

    fn play_shuffled(&mut self, tracks: &[Track]) {
        if tracks.is_empty() {
            return;
        }
        let on = lock(&self.shared).library.queue.shuffle;
        if !on {
            self.send(Cmd::ToggleShuffle);
        }
        self.send(Cmd::PlayList(tracks.to_vec(), 0));
    }

    fn card_grid(&mut self, ui: &mut Ui, tracks: &[Track], snap: &Snap) {
        const GAP: f32 = 16.0;
        const MIN_CARD: f32 = 150.0;
        let w = ui.available_width();
        // Allow a single column on narrow viewports instead of forcing two
        // 150 px cards past the right edge.
        let cols = (((w + GAP) / (MIN_CARD + GAP)).floor() as usize).clamp(1, 8);
        let card_w = ((w - GAP * (cols.saturating_sub(1)) as f32) / cols as f32)
            .clamp(MIN_CARD.min(w), 196.0);
        let mut action: Option<(usize, ItemAction)> = None;
        for (row, chunk) in tracks.chunks(cols).enumerate() {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                for (k, t) in chunk.iter().enumerate() {
                    let i = row * cols + k;
                    let fav = snap.favorites.iter().any(|f| f.key() == t.key());
                    let current = snap.track.as_ref().is_some_and(|c| c.key() == t.key());
                    if let Some(a) = widgets::track_card(
                        ui,
                        &mut self.art,
                        t,
                        card_w,
                        fav,
                        current,
                        snap.status.playing,
                    ) {
                        action = Some((i, a));
                    }
                }
            });
            ui.add_space(12.0);
        }
        if let Some((i, a)) = action {
            self.apply_action(tracks, i, a, false);
        }
    }

    fn track_rows(
        &mut self,
        ui: &mut Ui,
        tracks: &[Track],
        snap: &Snap,
        in_queue: bool,
        numbered: bool,
    ) {
        let w = ui.available_width();
        let mut action: Option<(usize, ItemAction)> = None;
        ui.spacing_mut().item_spacing.y = 3.0;
        for (i, t) in tracks.iter().enumerate() {
            let fav = snap.favorites.iter().any(|f| f.key() == t.key());
            let current = snap.track.as_ref().is_some_and(|c| c.key() == t.key());
            if let Some(a) = widgets::track_row(
                ui,
                &mut self.art,
                t,
                if numbered { Some(i) } else { None },
                (w - 4.0).max(200.0),
                fav,
                current,
                snap.status.playing,
                in_queue,
            ) {
                action = Some((i, a));
            }
        }
        if let Some((i, a)) = action {
            self.apply_action(tracks, i, a, in_queue);
        }
    }

    fn tabs_row(&mut self, ui: &mut Ui, with_all: bool, counts: Option<[usize; 5]>) -> bool {
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.spacing_mut().item_spacing.y = 6.0;
            if with_all {
                if widgets::chip(ui, "Tất cả", self.search_all, theme::ACCENT) && !self.search_all
                {
                    self.search_all = true;
                    changed = true;
                }
            }
            let mut list: Vec<Source> = Source::ALL.to_vec();
            if with_all {
                list.push(Source::Jamendo);
                if self.settings.enable_archive || self.source == Source::Archive {
                    list.push(Source::Archive);
                }
            }
            for s in list {
                // Only YouTube and SoundCloud have account libraries.
                if !with_all && s == Source::Audius {
                    continue;
                }
                let on = self.source == s && !(with_all && self.search_all);
                let label = match counts {
                    Some(c) => format!("{} · {}", s.label(), c[source_idx(s)]),
                    None => s.label().to_string(),
                };
                if widgets::chip(ui, &label, on, theme::source_color(s)) {
                    if with_all {
                        self.search_all = false;
                    }
                    if self.source != s {
                        self.source = s;
                        changed = true;
                    }
                }
            }
        });
        changed
    }

    // ---------- Home ----------

    fn hero(&mut self, ui: &mut Ui, _snap: &Snap, tracks: &[Track]) {
        let w = ui.available_width();
        let h = 214.0;
        let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), Sense::hover());
        let p = ui.painter().clone();
        widgets::gradient_rect(
            &p,
            rect,
            theme::R_XL,
            Color32::from_rgb(66, 43, 11),
            Color32::from_rgb(20, 18, 27),
            false,
        );
        p.rect_stroke(
            rect,
            CornerRadius::same(theme::R_XL),
            Stroke::new(1.0_f32, theme::alpha(theme::ACCENT, 44)),
            StrokeKind::Inside,
        );
        // Ambient light blobs.
        p.circle_filled(
            Pos2::new(rect.right() - 80.0, rect.top() - 30.0),
            190.0,
            theme::alpha(theme::ACCENT, 16),
        );
        p.circle_filled(
            Pos2::new(rect.right() - 390.0, rect.bottom() + 70.0),
            150.0,
            theme::alpha(theme::ACCENT, 10),
        );

        let compact = w < 880.0;
        let big = if w < 640.0 { 22.0 } else { 30.0 };
        p.text(
            Pos2::new(rect.left() + 30.0, rect.top() + 42.0),
            Align2::LEFT_CENTER,
            "DÀNH RIÊNG CHO BẠN",
            theme::font_m(11.0),
            theme::ACCENT,
        );
        p.text(
            Pos2::new(rect.left() + 30.0, rect.top() + 78.0),
            Align2::LEFT_CENTER,
            format!("{}, nghe gì hôm nay?", greeting()),
            theme::font_m(big),
            theme::TEXT,
        );
        p.text(
            Pos2::new(rect.left() + 30.0, rect.top() + 114.0),
            Align2::LEFT_CENTER,
            "Một hàng đợi duy nhất cho YouTube, SoundCloud và Audius.",
            theme::font(13.0),
            theme::TEXT_DIM,
        );

        // collaged covers on the right
        if !compact {
            let base = Pos2::new(rect.right() - 344.0, rect.top() + 30.0);
            for (i, t) in tracks.iter().take(3).enumerate() {
                let dy = if i == 1 { 24.0 } else { 0.0 };
                let cr = Rect::from_min_size(
                    Pos2::new(base.x + i as f32 * 96.0, base.y + dy),
                    egui::vec2(124.0, 124.0),
                );
                widgets::soft_shadow(&p, cr, 14, 0.9);
                self.art
                    .paint(ui, cr, t.art_url.as_deref(), theme::hash_str(&t.title), 14);
                p.rect_stroke(
                    cr,
                    CornerRadius::same(14),
                    Stroke::new(1.0_f32, theme::alpha(Color32::WHITE, 34)),
                    StrokeKind::Inside,
                );
            }
        }

        // primary actions live in a child UI so they receive real input.
        let btn_rect = Rect::from_min_size(
            Pos2::new(rect.left() + 30.0, rect.top() + 140.0),
            egui::vec2((w - 60.0).max(120.0), 48.0),
        );
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(btn_rect)
                .layout(Layout::left_to_right(Align::Center)),
        );
        child.spacing_mut().item_spacing.x = 10.0;
        let has = !tracks.is_empty();
        if widgets::button_ex(
            &mut child,
            "Phát đề xuất",
            Some(Icon::Play),
            Btn::Primary,
            42.0,
            has,
        )
        .clicked()
        {
            self.play_tracks(tracks, 0);
        }
        if widgets::button_ex(
            &mut child,
            "Phát ngẫu nhiên",
            Some(Icon::Shuffle),
            Btn::Secondary,
            42.0,
            has,
        )
        .clicked()
        {
            self.play_shuffled(tracks);
        }
        if !tracks.is_empty() {
            child.add_space(4.0);
            child.label(
                RichText::new(format!(
                    "{} bài đề xuất · cập nhật theo lịch sử nghe",
                    tracks.len()
                ))
                .font(theme::font(12.0))
                .color(theme::TEXT_FAINT),
            );
        }
    }

    fn platform_tiles(&mut self, ui: &mut Ui) {
        let w = ui.available_width();
        let gap = 14.0;
        let tile_w = ((w - gap * 2.0) / 3.0).max(170.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for s in Source::ALL {
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(tile_w, 92.0), Sense::click());
                let t = ui
                    .ctx()
                    .animate_bool_with_time(resp.id.with("hov"), resp.hovered(), 0.12);
                let p = ui.painter().clone();
                let c = theme::source_color(s);
                widgets::gradient_rect(
                    &p,
                    rect,
                    theme::R_LG,
                    theme::mix(theme::SURFACE_2, c, 0.20 + 0.08 * t),
                    theme::SURFACE_2,
                    false,
                );
                p.rect_stroke(
                    rect,
                    CornerRadius::same(theme::R_LG),
                    Stroke::new(1.0_f32, theme::mix(theme::LINE, theme::alpha(c, 120), t)),
                    StrokeKind::Inside,
                );
                p.circle_filled(
                    Pos2::new(rect.left() + 36.0, rect.center().y),
                    17.0,
                    theme::alpha(c, 46),
                );
                icons::paint_at(
                    &p,
                    Pos2::new(rect.left() + 36.0, rect.center().y),
                    16.0,
                    Icon::Music,
                    c,
                );
                p.text(
                    Pos2::new(rect.left() + 64.0, rect.center().y - 10.0),
                    Align2::LEFT_CENTER,
                    s.label(),
                    theme::font_m(15.0),
                    theme::TEXT,
                );
                p.text(
                    Pos2::new(rect.left() + 64.0, rect.center().y + 10.0),
                    Align2::LEFT_CENTER,
                    "Mở tìm kiếm",
                    theme::font(12.0),
                    theme::TEXT_DIM,
                );
                icons::paint_at(
                    &p,
                    Pos2::new(rect.right() - 24.0, rect.center().y),
                    14.0,
                    Icon::ChevronRight,
                    theme::mix(theme::TEXT_FAINT, theme::TEXT, t),
                );
                if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    self.source = s;
                    self.search_all = false;
                    self.view = View::Search;
                    self.search_focus = true;
                }
            }
        });
    }

    fn home_page(&mut self, ui: &mut Ui, snap: &Snap) {
        let home = std::mem::take(&mut self.home_tracks);
        let recent = snap.recent.clone();
        let mut reload = false;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .id_salt("home_scroll")
            .show(ui, |ui| {
                self.hero(ui, snap, &home);
                ui.add_space(22.0);

                if !recent.is_empty() {
                    if widgets::section_header(ui, "Nghe lại", Some(("Tất cả", Icon::ChevronRight))) {
                        self.view = View::History;
                    }
                    ui.add_space(2.0);
                    egui::ScrollArea::horizontal()
                        .id_salt("recent_row")
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            let mut action: Option<(usize, ItemAction)> = None;
                            ui.horizontal_top(|ui| {
                                ui.spacing_mut().item_spacing.x = 16.0;
                                for (i, t) in recent.iter().enumerate() {
                                    let fav = snap.favorites.iter().any(|f| f.key() == t.key());
                                    let current =
                                        snap.track.as_ref().is_some_and(|c| c.key() == t.key());
                                    if let Some(a) = widgets::track_card(
                                        ui,
                                        &mut self.art,
                                        t,
                                        152.0,
                                        fav,
                                        current,
                                        snap.status.playing,
                                    ) {
                                        action = Some((i, a));
                                    }
                                }
                            });
                            if let Some((i, a)) = action {
                                self.apply_action(&recent, i, a, false);
                            }
                        });
                    ui.add_space(18.0);
                }

                if widgets::section_header(ui, "Dành cho bạn", Some(("Làm mới", Icon::Refresh))) {
                    reload = true;
                }
                ui.label(
                    RichText::new(if recent.is_empty() && snap.favorites.is_empty() {
                        "Nghe hoặc thả tim vài bài để nhận đề xuất riêng. Đang hiển thị nhạc phổ biến."
                    } else {
                        "Trộn đề xuất từ YouTube và SoundCloud dựa trên bài bạn đã nghe và yêu thích."
                    })
                    .font(theme::font(12.5))
                    .color(theme::TEXT_FAINT),
                );
                ui.add_space(8.0);
                if self.home_loading && home.is_empty() {
                    widgets::skeleton_cards(ui, (ui.available_width() / 190.0).max(1.0) as usize, 170.0, 2);
                } else if home.is_empty() {
                    widgets::empty_state(
                        ui,
                        Icon::Sparkle,
                        "Chưa có đề xuất",
                        "Thử nghe vài bài hoặc bấm Làm mới để tải đề xuất từ các nền tảng.",
                    );
                } else {
                    self.card_grid(ui, &home, snap);
                }

                ui.add_space(10.0);
                ui.label(
                    RichText::new("KHÁM PHÁ THEO NỀN TẢNG")
                        .font(theme::font_m(11.0))
                        .color(theme::TEXT_FAINT),
                );
                ui.add_space(4.0);
                self.platform_tiles(ui);
                ui.add_space(18.0);
            });
        self.home_tracks = home;
        if reload && !self.home_loading {
            self.load_home_ex(true);
        }
    }

    // ---------- Search ----------

    fn search_page(&mut self, ui: &mut Ui, snap: &Snap) {
        let now = self.now();
        if self.query != self.last_query {
            self.last_query = self.query.clone();
            if self.query.trim().is_empty() {
                self.searching = false;
                self.results.clear();
                self.search_seq += 1;
                self.debounce_pending = false;
            } else {
                self.last_typed = now;
                self.debounce_pending = true;
            }
        }
        if self.debounce_pending && now - self.last_typed >= 0.42 {
            self.search();
        }

        // big search field + filter button on the right
        let id = ui.make_persistent_id("page_search");
        let mut enter = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let filter_w = 112.0;
            let field_w = (ui.available_width() - filter_w).max(200.0);
            let (e, _) = App::search_field(
                ui,
                field_w,
                48.0,
                &mut self.query,
                self.search_focus,
                id,
                "Nhập tên bài hát, nghệ sĩ hoặc dán link YouTube / SoundCloud…",
            );
            enter = e;
            let label = match self.search_match {
                SearchMatch::Keyword => "Lọc: Từ khóa",
                SearchMatch::Partial => "Lọc: Một phần",
                SearchMatch::Full => "Lọc: Toàn bộ",
            };
            let btn = ui.add_sized(
                egui::vec2(filter_w, 48.0),
                egui::Button::new(RichText::new(label).font(theme::font_m(12.5)))
                    .fill(theme::SURFACE_2)
                    .stroke(Stroke::new(1.0, theme::LINE)),
            );
            egui::Popup::menu(&btn).show(|ui| {
                ui.set_min_width(210.0);
                let modes = [
                    (SearchMatch::Keyword, "Từ khóa (mặc định)"),
                    (SearchMatch::Partial, "Khớp một phần"),
                    (SearchMatch::Full, "Khớp toàn bộ"),
                ];
                for (mode, lbl) in modes {
                    if ui
                        .selectable_label(self.search_match == mode, lbl)
                        .clicked()
                    {
                        self.search_match = mode;
                        ui.close();
                    }
                }
                ui.separator();
                let drm_count = self.results.iter().filter(|t| t.drm_restricted).count();
                let drm_lbl = if drm_count > 0 && !self.show_drm_tracks {
                    format!("Hiện bài khóa DRM ({drm_count} ẩn)")
                } else {
                    "Hiện bài khóa DRM".to_string()
                };
                if ui.checkbox(&mut self.show_drm_tracks, drm_lbl).changed() {
                    ui.close();
                }
            });
        });
        self.search_focus = false;
        if enter && !self.query.trim().is_empty() {
            self.search();
        }
        ui.add_space(10.0);

        let mut counts = [0usize; 5];
        for t in &self.results {
            if t.drm_restricted && !self.show_drm_tracks {
                continue;
            }
            counts[source_idx(t.source)] += 1;
        }
        let tabs_changed = self.tabs_row(
            ui,
            true,
            if self.results.is_empty() {
                None
            } else {
                Some(counts)
            },
        );
        if tabs_changed && !self.query.trim().is_empty() {
            self.search_tab_switch();
        }
        ui.add_space(6.0);

        // Suggestions when nothing is typed yet.
        let suggestions: Vec<(String, String)> = snap
            .favorites
            .iter()
            .chain(snap.recent.iter())
            .take(8)
            .map(|t| (t.title.clone(), t.artist.clone()))
            .collect();
        let mut picked: Option<String> = None;
        let all_results = std::mem::take(&mut self.results);
        let q_lc = self.query.trim().to_lowercase();
        let filtered_results: Vec<Track> = all_results
            .iter()
            .filter(|t| self.search_all || t.source == self.source)
            .filter(|t| self.show_drm_tracks || !t.drm_restricted)
            .filter(|t| match self.search_match {
                SearchMatch::Keyword => true,
                SearchMatch::Partial => {
                    let hay = format!("{} {}", t.title, t.artist).to_lowercase();
                    hay.contains(&q_lc)
                }
                SearchMatch::Full => {
                    let title = t.title.to_lowercase();
                    let artist = t.artist.to_lowercase();
                    let hay = format!("{} {}", title, artist);
                    if q_lc.is_empty() {
                        true
                    } else if title == q_lc || artist == q_lc {
                        true
                    } else {
                        q_lc.split_whitespace().all(|w| hay.contains(w))
                    }
                }
            })
            .cloned()
            .collect();
        // In the "all" tab, interleave by source so results are not grouped
        // one source after another.
        let display_results: Vec<Track> = if self.search_all {
            interleave_by_source(&filtered_results)
        } else {
            filtered_results.clone()
        };
        let results = display_results;
        let q_empty = self.query.trim().is_empty();

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .id_salt("search_scroll")
            .show(ui, |ui| {
                if self.searching && results.is_empty() {
                    widgets::skeleton_rows(ui, 7);
                    return;
                }
                if q_empty {
                    if suggestions.is_empty() {
                        widgets::empty_state(
                            ui,
                            Icon::Search,
                            "Tìm nhạc trên cả ba nền tảng",
                            "Gõ tên bài hát hoặc nghệ sĩ. Bạn cũng có thể dán link YouTube / SoundCloud để phát ngay.",
                        );
                    } else {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("GỢI Ý TỪ THƯ VIỆN")
                                .font(theme::font_m(11.0))
                                .color(theme::TEXT_FAINT),
                        );
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
                            for (title, _artist) in &suggestions {
                                if widgets::chip(ui, title, false, theme::ACCENT) {
                                    picked = Some(title.clone());
                                }
                            }
                        });
                        ui.add_space(16.0);
                        widgets::empty_state(
                            ui,
                            Icon::Search,
                            "Bắt đầu tìm kiếm",
                            "Kết quả từ YT Music, SoundCloud và Audius sẽ hiện ở đây.",
                        );
                    }
                } else if results.is_empty() {
                    widgets::empty_state(
                        ui,
                        Icon::Search,
                        "Không tìm thấy kết quả",
                        "Thử từ khoá ngắn hơn, hoặc đổi sang tab nền tảng khác.",
                    );
                } else {
                    ui.label(
                        RichText::new(format!("{} kết quả", results.len()))
                            .font(theme::font(12.0))
                            .color(theme::TEXT_FAINT),
                    );
                    ui.add_space(4.0);
                    self.track_rows(ui, &results, snap, false, false);
                    ui.add_space(14.0);
                }
            });
        self.results = all_results;
        if let Some(q) = picked {
            self.query = q;
            self.search();
        }
    }

    // ---------- Library ----------

    fn playlist_card(ui: &mut Ui, p: &Playlist, width: f32) -> bool {
        let h = width + 56.0;
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, h), Sense::click());
        let t = ui
            .ctx()
            .animate_bool_with_time(resp.id.with("hov"), resp.hovered(), 0.14);
        let pnt = ui.painter().clone();
        let cover = Rect::from_min_size(
            Pos2::new(rect.left(), rect.top() - 4.0 * t),
            egui::vec2(width, width),
        );
        let (c0, c1) = theme::palette(theme::hash_str(&p.name));
        widgets::soft_shadow(&pnt, cover, theme::R_MD, t * 0.9);
        widgets::gradient_rect(&pnt, cover, theme::R_MD, c0, c1, true);
        icons::paint(
            &pnt,
            cover.shrink(width * 0.28),
            Icon::Library,
            theme::alpha(Color32::WHITE, 150),
        );
        if t > 0.02 {
            let fr = 20.0 * (0.72 + 0.28 * t);
            let fc = Pos2::new(cover.right() - 28.0, cover.bottom() - 28.0);
            pnt.circle_filled(fc, fr + 5.0 * t, theme::alpha(Color32::BLACK, 90));
            pnt.circle_filled(fc, fr, theme::mix(theme::ACCENT, theme::ACCENT_HI, t * 0.4));
            icons::paint_at(
                &pnt,
                fc + egui::vec2(1.0, 0.0),
                fr * 0.9,
                Icon::Play,
                theme::ON_ACCENT,
            );
        }
        let title_rect = Rect::from_min_size(
            Pos2::new(rect.left() + 2.0, cover.bottom() + 10.0),
            egui::vec2(width - 4.0, 20.0),
        );
        widgets::clipped_label(
            ui,
            title_rect,
            &p.name,
            theme::font_m(13.5),
            theme::TEXT,
            true,
        );
        let sub_rect = Rect::from_min_size(
            Pos2::new(rect.left() + 2.0, cover.bottom() + 30.0),
            egui::vec2(width - 4.0, 18.0),
        );
        let sub = match p.count {
            Some(c) => format!("{} · {c} bài", p.source.label()),
            None => format!("{} · Playlist", p.source.label()),
        };
        widgets::clipped_label(
            ui,
            sub_rect,
            &sub,
            theme::font(12.0),
            theme::TEXT_FAINT,
            false,
        );
        resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
    }

    fn library_page(&mut self, ui: &mut Ui, snap: &Snap) {
        if self.source == Source::Audius {
            self.source = Source::YouTube;
        }
        if let Some(name) = self.open_playlist.clone() {
            let mut back = false;
            ui.horizontal(|ui| {
                if widgets::button_ex(
                    ui,
                    "Quay lại",
                    Some(Icon::ChevronLeft),
                    Btn::Ghost,
                    32.0,
                    true,
                )
                .clicked()
                {
                    back = true;
                }
            });
            if back {
                self.open_playlist = None;
                return;
            }
            ui.add_space(4.0);
            // header
            let tracks = std::mem::take(&mut self.playlist_tracks);
            let (c0, c1) = theme::palette(theme::hash_str(&name));
            ui.horizontal(|ui| {
                let (cover, _) = ui.allocate_exact_size(egui::vec2(142.0, 142.0), Sense::hover());
                widgets::gradient_rect(ui.painter(), cover, theme::R_MD, c0, c1, true);
                icons::paint(
                    &ui.painter().clone(),
                    cover.shrink(44.0),
                    Icon::Music,
                    theme::alpha(Color32::WHITE, 140),
                );
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("PLAYLIST")
                            .font(theme::font_m(11.0))
                            .color(theme::ACCENT),
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(&name)
                                .font(theme::font_m(26.0))
                                .color(theme::TEXT),
                        )
                        .truncate(),
                    );
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(format!("{} bài hát", tracks.len()))
                            .font(theme::font(13.0))
                            .color(theme::TEXT_DIM),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let has = !tracks.is_empty();
                        if widgets::button_ex(
                            ui,
                            "Phát tất cả",
                            Some(Icon::Play),
                            Btn::Primary,
                            38.0,
                            has,
                        )
                        .clicked()
                        {
                            self.play_tracks(&tracks, 0);
                        }
                        if widgets::button_ex(
                            ui,
                            "Trộn",
                            Some(Icon::Shuffle),
                            Btn::Secondary,
                            38.0,
                            has,
                        )
                        .clicked()
                        {
                            self.play_shuffled(&tracks);
                        }
                    });
                });
            });
            ui.add_space(14.0);
            if self.loading_library {
                widgets::skeleton_rows(ui, 7);
            } else {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .id_salt("playlist_scroll")
                    .show(ui, |ui| {
                        self.track_rows(ui, &tracks, snap, false, true);
                        ui.add_space(14.0);
                    });
            }
            self.playlist_tracks = tracks;
            return;
        }

        let mut changed = false;
        ui.horizontal(|ui| {
            changed |= self.tabs_row(ui, false, None);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::button_ex(
                    ui,
                    if self.loading_library {
                        "Đang tải…"
                    } else {
                        "Tải / làm mới"
                    },
                    Some(Icon::Refresh),
                    Btn::Secondary,
                    34.0,
                    !self.loading_library,
                )
                .clicked()
                {
                    self.load_playlists();
                }
            });
        });
        if changed {
            self.library_seq += 1;
            self.loading_library = false;
        }
        ui.add_space(10.0);

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .id_salt("library_scroll")
            .show(ui, |ui| {
                if self.loading_library {
                    widgets::skeleton_cards(
                        ui,
                        (ui.available_width() / 190.0).max(1.0) as usize,
                        170.0,
                        2,
                    );
                    return;
                }
                if !source_logged_in(self.source) {
                    widgets::empty_state(
                        ui,
                        Icon::User,
                        &format!("Chưa đăng nhập {}", self.source.label()),
                        "Đăng nhập để xem playlist và thư viện của bạn trên nền tảng này.",
                    );
                    ui.add_space(6.0);
                    ui.vertical_centered(|ui| {
                        if widgets::button_ex(
                            ui,
                            "Mở Cài đặt tài khoản",
                            Some(Icon::Settings),
                            Btn::Secondary,
                            36.0,
                            true,
                        )
                        .clicked()
                        {
                            self.view = View::Settings;
                        }
                    });
                    return;
                }
                let list = self.playlists[idx(self.source)].clone();
                if list.is_empty() {
                    widgets::empty_state(
                        ui,
                        Icon::Library,
                        "Chưa có playlist",
                        "Bấm “Tải / làm mới” để lấy playlist từ tài khoản của bạn.",
                    );
                    return;
                }
                let w = ui.available_width();
                let gap = 16.0;
                let cols = (((w + gap) / (170.0 + gap)).floor() as usize).clamp(2, 8);
                let cw = ((w - gap * (cols - 1) as f32) / cols as f32).clamp(150.0, 210.0);
                let mut open: Option<Playlist> = None;
                for chunk in list.chunks(cols) {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for p in chunk {
                            if Self::playlist_card(ui, p, cw) {
                                open = Some(p.clone());
                            }
                        }
                    });
                    ui.add_space(12.0);
                }
                ui.add_space(10.0);
                if let Some(p) = open {
                    self.load_playlist(&p);
                }
            });
    }

    // ---------- Favorites ----------

    fn favorites_page(&mut self, ui: &mut Ui, snap: &Snap) {
        let favs = snap.favorites.clone();
        if favs.is_empty() {
            widgets::empty_state(
                ui,
                Icon::Heart,
                "Chưa có bài yêu thích",
                "Bấm trái tim trên thẻ bài hát để lưu vào đây.",
            );
            return;
        }
        ui.horizontal(|ui| {
            if widgets::button_ex(
                ui,
                "Phát tất cả",
                Some(Icon::Play),
                Btn::Primary,
                38.0,
                true,
            )
            .clicked()
            {
                self.play_tracks(&favs, 0);
            }
            if widgets::button_ex(ui, "Trộn", Some(Icon::Shuffle), Btn::Secondary, 38.0, true)
                .clicked()
            {
                self.play_shuffled(&favs);
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!("{} bài hát đã thả tim", favs.len()))
                    .font(theme::font(12.5))
                    .color(theme::TEXT_FAINT),
            );
        });
        ui.add_space(12.0);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .id_salt("fav_scroll")
            .show(ui, |ui| {
                self.card_grid(ui, &favs, snap);
                ui.add_space(16.0);
            });
    }

    // ---------- History ----------

    fn history_page(&mut self, ui: &mut Ui, snap: &Snap) {
        let hist = snap.history.clone();
        if hist.is_empty() {
            widgets::empty_state(
                ui,
                Icon::Clock,
                "Chưa nghe bài nào",
                "Lịch sử phát sẽ xuất hiện ở đây sau khi bạn nghe nhạc.",
            );
            return;
        }
        ui.horizontal(|ui| {
            if widgets::button_ex(
                ui,
                "Phát lại tất cả",
                Some(Icon::Play),
                Btn::Primary,
                38.0,
                true,
            )
            .clicked()
            {
                self.play_tracks(&hist, 0);
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!("{} bài gần đây", hist.len()))
                    .font(theme::font(12.5))
                    .color(theme::TEXT_FAINT),
            );
        });
        ui.add_space(10.0);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .id_salt("history_scroll")
            .show(ui, |ui| {
                self.track_rows(ui, &hist, snap, false, true);
                ui.add_space(16.0);
            });
    }

    // ---------- Now Playing Card & Lyrics ----------

    fn now_playing_stream_status(ui: &mut Ui, snap: &Snap, centered: bool) {
        let attr = snap
            .track
            .as_ref()
            .and_then(crate::provider::attribution_line);
        let (text, color) = if let Some(err) = &snap.status.error {
            (format!("Lỗi luồng phát: {err}"), theme::DANGER)
        } else if snap.status.loading {
            ("Đang kết nối và chuẩn bị luồng phát…".to_string(), theme::ACCENT)
        } else if !snap.status.note.is_empty() {
            (snap.status.note.to_string(), theme::TEXT_FAINT)
        } else if let Some(a) = attr.clone() {
            (a, theme::TEXT_FAINT)
        } else {
            return;
        };
        ui.add_space(4.0);
        let lbl = egui::Label::new(
            RichText::new(text)
                .font(theme::font(11.5))
                .color(color),
        )
        .truncate()
        .selectable(false);
        if centered {
            ui.vertical_centered(|ui| {
                ui.add(lbl);
            });
        } else {
            ui.add(lbl);
        }
        if !snap.status.note.is_empty() && snap.status.error.is_none() && !snap.status.loading {
            if let Some(a) = attr {
                let albl = egui::Label::new(
                    RichText::new(a)
                        .font(theme::font(11.0))
                        .color(theme::TEXT_FAINT),
                )
                .truncate()
                .selectable(false);
                if centered {
                    ui.vertical_centered(|ui| {
                        ui.add(albl);
                    });
                } else {
                    ui.add(albl);
                }
            }
        }
    }

    fn now_playing_page(&mut self, ui: &mut Ui, snap: &Snap) {
        let Some(t) = snap.track.clone() else {
            widgets::empty_state(
                ui,
                Icon::Music,
                "Chưa phát bài nào",
                "Chọn một bài ở Trang chủ hoặc Tìm kiếm để mở thẻ phát.",
            );
            return;
        };

        let avail = ui.available_size();
        let w = avail.x;
        let h = avail.y.max(240.0);
        let seed = theme::hash_str(&t.title);
        let split_t = ui.ctx().animate_bool_with_time(
            egui::Id::new("np_lyrics_split"),
            self.now_playing_lyrics,
            0.25,
        );

        let large_r = ((h * 0.44).clamp(160.0, 270.0).min(w * 0.44)) * 0.5;
        let left_w = (w * 0.36).clamp(240.0, 360.0);
        let small_r = (left_w * 0.38).clamp(76.0, 114.0);
        let disc_r = large_r + (small_r - large_r) * split_t;

        let mut src_btn_rect = Rect::NOTHING;
        if split_t < 0.02 {
            // Centered Now Playing Card with spinning disc
            let content_h = disc_r * 2.0 + 160.0;
            let top_pad = ((h - content_h) * 0.42).max(12.0);
            ui.vertical_centered(|ui| {
                ui.add_space(top_pad);
                let (disc_rect, _) = ui.allocate_exact_size(
                    egui::vec2(disc_r * 2.0 + 16.0, disc_r * 2.0 + 16.0),
                    Sense::hover(),
                );
                self.art.paint_disc(
                    ui,
                    disc_rect.center(),
                    disc_r,
                    t.art_url.as_deref(),
                    seed,
                    self.disc_angle,
                );
                ui.add_space(18.0);
                ui.set_max_width(580.0_f32.min(w - 32.0));
                ui.add(
                    egui::Label::new(
                        RichText::new(&t.title)
                            .font(theme::font_m(22.0))
                            .color(theme::TEXT),
                    )
                    .truncate()
                    .selectable(false),
                );
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(&t.artist)
                            .font(theme::font(14.5))
                            .color(theme::TEXT_DIM),
                    )
                    .truncate()
                    .selectable(false),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let badge_w = 130.0;
                    let pad = ((ui.available_width() - badge_w) / 2.0).max(0.0);
                    ui.add_space(pad);
                    pill(
                        ui,
                        t.source.label(),
                        theme::mix(theme::source_color(t.source), Color32::WHITE, 0.25),
                        theme::alpha(theme::source_color(t.source), 40),
                    );
                    if t.duration_ms > 0 {
                        ui.label(
                            RichText::new(fmt_time(t.duration_ms))
                                .font(theme::font(12.5))
                                .color(theme::TEXT_FAINT),
                        );
                    }
                });
                Self::now_playing_stream_status(ui, snap, true);
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let btns_w = 290.0;
                    let pad = ((ui.available_width() - btns_w) / 2.0).max(0.0);
                    ui.add_space(pad);
                    if widgets::button_ex(
                        ui,
                        if snap.fav {
                            "Đã thích"
                        } else {
                            "Yêu thích"
                        },
                        Some(if snap.fav {
                            Icon::HeartFill
                        } else {
                            Icon::Heart
                        }),
                        if snap.fav {
                            Btn::Primary
                        } else {
                            Btn::Secondary
                        },
                        36.0,
                        true,
                    )
                    .clicked()
                    {
                        self.send(Cmd::ToggleFavorite(t.clone()));
                    }
                    if widgets::button_ex(
                        ui,
                        "Hiện lời",
                        Some(Icon::Music),
                        Btn::Secondary,
                        36.0,
                        true,
                    )
                    .clicked()
                    {
                        self.now_playing_lyrics = true;
                    }
                    let src_resp = widgets::button_ex(
                        ui,
                        "Mở nguồn",
                        Some(Icon::External),
                        Btn::Ghost,
                        36.0,
                        true,
                    );
                    src_btn_rect = src_resp.rect;
                    if src_resp.clicked() {
                        self.source_menu_open = !self.source_menu_open;
                    }
                });
            });
        } else if w > 680.0 {
            // Split layout: collapsed disc card on the left, lyrics on the right
            let right_w = (w - left_w - 20.0).max(260.0);
            let panel_h = (h - 14.0).max(220.0);
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(left_w, panel_h),
                    Layout::top_down(Align::Center),
                    |ui| {
                        ui.set_width(left_w);
                        widgets::panel_frame().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.vertical_centered(|ui| {
                                ui.add_space(10.0);
                                let (disc_rect, _) = ui.allocate_exact_size(
                                    egui::vec2(disc_r * 2.0 + 12.0, disc_r * 2.0 + 12.0),
                                    Sense::hover(),
                                );
                                self.art.paint_disc(
                                    ui,
                                    disc_rect.center(),
                                    disc_r,
                                    t.art_url.as_deref(),
                                    seed,
                                    self.disc_angle,
                                );
                                ui.add_space(14.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&t.title)
                                            .font(theme::font_m(17.0))
                                            .color(theme::TEXT),
                                    )
                                    .truncate()
                                    .selectable(false),
                                );
                                ui.add_space(2.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&t.artist)
                                            .font(theme::font(13.0))
                                            .color(theme::TEXT_DIM),
                                    )
                                    .truncate()
                                    .selectable(false),
                                );
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    pill(
                                        ui,
                                        t.source.label(),
                                        theme::mix(
                                            theme::source_color(t.source),
                                            Color32::WHITE,
                                            0.25,
                                        ),
                                        theme::alpha(theme::source_color(t.source), 40),
                                    );
                                    if t.duration_ms > 0 {
                                        ui.label(
                                            RichText::new(fmt_time(t.duration_ms))
                                                .font(theme::font(12.0))
                                                .color(theme::TEXT_FAINT),
                                        );
                                    }
                                });
                                Self::now_playing_stream_status(ui, snap, false);
                                ui.add_space(12.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    if widgets::button_ex(
                                        ui,
                                        "Ẩn lời",
                                        Some(Icon::Music),
                                        Btn::Primary,
                                        34.0,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        self.now_playing_lyrics = false;
                                    }
                                    if widgets::icon_button(
                                        ui,
                                        if snap.fav {
                                            Icon::HeartFill
                                        } else {
                                            Icon::Heart
                                        },
                                        "Yêu thích",
                                        snap.fav,
                                        34.0,
                                    ) {
                                        self.send(Cmd::ToggleFavorite(t.clone()));
                                    }
                                    let src_resp = widgets::icon_button_ex(
                                        ui,
                                        Icon::External,
                                        "Mở nguồn",
                                        self.source_menu_open,
                                        34.0,
                                        true,
                                    );
                                    src_btn_rect = src_resp.rect;
                                    if src_resp.clicked() {
                                        self.source_menu_open = !self.source_menu_open;
                                    }
                                });
                                ui.add_space(6.0);
                            });
                        });
                    },
                );

                ui.add_space(20.0);

                ui.allocate_ui_with_layout(
                    egui::vec2(right_w, panel_h),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(right_w);
                        widgets::panel_frame().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.set_min_height((panel_h - 24.0).max(180.0));
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Lời bài hát")
                                        .font(theme::font_m(15.0))
                                        .color(theme::TEXT),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(lyrics::ATTRIBUTION)
                                            .font(theme::font(11.0))
                                            .color(theme::TEXT_FAINT),
                                    );
                                });
                            });
                            ui.add_space(6.0);
                            let r = ui.available_rect_before_wrap();
                            ui.painter().line_segment(
                                [Pos2::new(r.left(), r.top()), Pos2::new(r.right(), r.top())],
                                Stroke::new(1.0_f32, theme::LINE),
                            );
                            ui.add_space(6.0);
                            self.lyrics_panel_content(ui, snap);
                        });
                    },
                );
            });
        } else {
            // Narrow window fallback: compact disc header + lyrics below
            widgets::panel_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (disc_rect, _) =
                        ui.allocate_exact_size(egui::vec2(68.0, 68.0), Sense::hover());
                    self.art.paint_disc(
                        ui,
                        disc_rect.center(),
                        32.0,
                        t.art_url.as_deref(),
                        seed,
                        self.disc_angle,
                    );
                    ui.add_space(10.0);
                    ui.vertical(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&t.title)
                                    .font(theme::font_m(15.5))
                                    .color(theme::TEXT),
                            )
                            .truncate(),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(&t.artist)
                                    .font(theme::font(12.5))
                                    .color(theme::TEXT_DIM),
                            )
                            .truncate(),
                        );
                        Self::now_playing_stream_status(ui, snap, false);
                    });
                });
            });
            ui.add_space(10.0);
            self.lyrics_panel_content(ui, snap);
        }

        if self.source_menu_open && src_btn_rect != Rect::NOTHING {
            let pop_w = 200.0;
            let pop_h = 84.0;
            let screen = ui.ctx().content_rect();
            let pop_pos = Pos2::new(
                src_btn_rect
                    .center()
                    .x
                    .min(screen.right() - pop_w - 8.0)
                    .max(8.0),
                (src_btn_rect.top() - pop_h - 8.0).max(8.0),
            );
            let pop_resp = egui::Area::new(egui::Id::new("np_source_menu"))
                .order(egui::Order::Foreground)
                .fixed_pos(pop_pos)
                .show(ui.ctx(), |ui| {
                    egui::Frame::new()
                        .fill(theme::SURFACE)
                        .stroke(Stroke::new(1.0_f32, theme::LINE))
                        .corner_radius(CornerRadius::same(theme::R_MD))
                        .shadow(egui::Shadow {
                            offset: [0, 6],
                            blur: 18,
                            spread: 0,
                            color: Color32::from_rgba_unmultiplied(0, 0, 0, 140),
                        })
                        .inner_margin(Margin::same(6))
                        .show(ui, |ui| {
                            ui.set_width(pop_w - 12.0);
                            ui.spacing_mut().item_spacing.y = 4.0;
                            if widgets::button_ex(
                                ui,
                                "Sao chép link",
                                Some(Icon::Check),
                                Btn::Ghost,
                                32.0,
                                true,
                            )
                            .clicked()
                            {
                                ui.ctx().copy_text(t.url.clone());
                                self.toast(ToastKind::Ok, "Đã sao chép link bài hát");
                                self.source_menu_open = false;
                            }
                            if widgets::button_ex(
                                ui,
                                "Mở trong trình duyệt",
                                Some(Icon::External),
                                Btn::Ghost,
                                32.0,
                                true,
                            )
                            .clicked()
                            {
                                let _ = open::that(&t.url);
                                self.source_menu_open = false;
                            }
                        });
                })
                .response;
            if ui.ctx().input(|i| i.pointer.any_click()) {
                if let Some(pos) = ui.ctx().input(|i| i.pointer.interact_pos()) {
                    if !pop_resp.rect.contains(pos) && !src_btn_rect.contains(pos) {
                        self.source_menu_open = false;
                    }
                }
            }
        }
    }

    fn lyrics_panel_content(&mut self, ui: &mut Ui, snap: &Snap) {
        let state = std::mem::take(&mut self.lyrics_state);
        let mut retry = false;
        match &state {
            LyricsState::Idle | LyricsState::Loading => {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| {
                    ui.add(egui::Spinner::new().size(26.0));
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Đang tải lời bài hát…")
                            .font(theme::font(13.0))
                            .color(theme::TEXT_DIM),
                    );
                });
            }
            LyricsState::Failed(e) => {
                ui.add_space(28.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("Không tải được lời bài hát")
                            .font(theme::font_m(16.0))
                            .color(theme::TEXT),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(e.as_str())
                                .font(theme::font(12.5))
                                .color(theme::TEXT_DIM),
                        )
                        .wrap(),
                    );
                    ui.add_space(10.0);
                    if widgets::button_ex(
                        ui,
                        "Thử lại",
                        Some(Icon::Refresh),
                        Btn::Secondary,
                        34.0,
                        true,
                    )
                    .clicked()
                    {
                        retry = true;
                    }
                });
            }
            LyricsState::Ready(None) => {
                widgets::empty_state(
                    ui,
                    Icon::Lyrics,
                    "Chưa tìm thấy lời bài hát",
                    "LRCLIB chưa có lời cho bài này. Bạn có thể mở trang nguồn để xem thêm.",
                );
            }
            LyricsState::Ready(Some(ly)) => self.lyrics_body(ui, snap, ly),
        }
        self.lyrics_state = state;
        if retry {
            self.lyrics_key = None;
        }
    }

    fn lyrics_body(&mut self, ui: &mut Ui, snap: &Snap, ly: &Lyrics) {
        if ly.lines.is_empty() {
            let plain = ly.plain.replace("\r\n", "\n").replace('\r', "\n");
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .id_salt("lyrics_plain")
                .show(ui, |ui| {
                    ui.add_space(14.0);
                    ui.vertical_centered(|ui| {
                        ui.set_max_width(760.0_f32.min(ui.available_width() - 24.0));
                        ui.add(
                            egui::Label::new(
                                RichText::new(plain.trim())
                                    .font(theme::font(15.5))
                                    .color(theme::TEXT_DIM),
                            )
                            .wrap(),
                        );
                    });
                    ui.add_space(30.0);
                });
            return;
        }
        let pos = snap.status.position_ms;
        let cur = ly.line_at(pos);
        let want_scroll = self.lyrics_scroll_line != cur;
        let mut seek: Option<u64> = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .id_salt("lyrics_scroll")
            .show(ui, |ui| {
                ui.add_space(28.0);
                ui.vertical_centered(|ui| {
                    ui.set_max_width(760.0_f32.min(ui.available_width() - 24.0));
                    for (i, line) in ly.lines.iter().enumerate() {
                        let active = cur == Some(i);
                        let past = cur.is_some_and(|c| i < c);
                        let color = if active {
                            theme::ACCENT
                        } else if past {
                            theme::TEXT_FAINT
                        } else {
                            theme::TEXT_DIM
                        };
                        let font = if active {
                            theme::font_m(21.0)
                        } else {
                            theme::font_m(16.0)
                        };
                        ui.add_space(if active { 7.0 } else { 5.0 });
                        let resp = ui.add(
                            egui::Label::new(RichText::new(&line.text).font(font).color(color))
                                .wrap()
                                .sense(Sense::click()),
                        );
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        if resp.clicked() {
                            seek = Some(line.at_ms);
                        }
                        if want_scroll && active {
                            ui.scroll_to_rect(
                                resp.rect.expand2(egui::vec2(0.0, 140.0)),
                                Some(Align::Center),
                            );
                        }
                    }
                });
                ui.add_space(40.0);
            });
        self.lyrics_scroll_line = cur;
        if let Some(ms) = seek {
            self.send(Cmd::Seek(ms));
        }
    }

    // ---------- Queue ----------

    fn queue_page(&mut self, ui: &mut Ui, snap: &Snap) {
        let queue = snap.queue.clone();
        let w = ui.available_width();
        if w > 900.0 {
            ui.horizontal_top(|ui| {
                let left_w = 300.0;
                ui.allocate_ui_with_layout(
                    egui::vec2(left_w, 420.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(left_w);
                        self.now_playing_card(ui, snap);
                    },
                );
                ui.add_space(20.0);
                ui.vertical(|ui| {
                    ui.set_width((w - left_w - 20.0).max(300.0));
                    self.queue_list(ui, &queue, snap);
                });
            });
        } else {
            self.now_playing_card(ui, snap);
            ui.add_space(14.0);
            self.queue_list(ui, &queue, snap);
        }
    }

    fn now_playing_card(&mut self, ui: &mut Ui, snap: &Snap) {
        widgets::panel_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let w = ui.available_width();
            let (cover, _) = ui.allocate_exact_size(egui::vec2(w, w), Sense::hover());
            let seed = snap
                .track
                .as_ref()
                .map(|t| theme::hash_str(&t.title))
                .unwrap_or(3);
            self.art.paint(
                ui,
                cover,
                snap.track.as_ref().and_then(|t| t.art_url.as_deref()),
                seed,
                theme::R_MD,
            );
            ui.add_space(10.0);
            match &snap.track {
                Some(t) => {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&t.title)
                                .font(theme::font_m(17.0))
                                .color(theme::TEXT),
                        )
                        .truncate(),
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(&t.artist)
                                .font(theme::font(13.0))
                                .color(theme::TEXT_DIM),
                        )
                        .truncate(),
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        pill(
                            ui,
                            t.source.label(),
                            theme::mix(theme::source_color(t.source), Color32::WHITE, 0.25),
                            theme::alpha(theme::source_color(t.source), 40),
                        );
                        if t.duration_ms > 0 {
                            ui.label(
                                RichText::new(fmt_time(t.duration_ms))
                                    .font(theme::font(12.0))
                                    .color(theme::TEXT_FAINT),
                            );
                        }
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if widgets::icon_button(ui, Icon::Shuffle, "Trộn bài", snap.shuffle, 38.0)
                        {
                            self.send(Cmd::ToggleShuffle);
                        }
                        if widgets::icon_button(ui, Icon::Prev, "Bài trước", false, 38.0) {
                            self.send(Cmd::Prev);
                        }
                        let playing_btn = widgets::button_ex(
                            ui,
                            if snap.status.playing {
                                "Tạm dừng"
                            } else {
                                "Phát"
                            },
                            Some(if snap.status.playing {
                                Icon::Pause
                            } else {
                                Icon::Play
                            }),
                            Btn::Primary,
                            38.0,
                            true,
                        );
                        if playing_btn.clicked() {
                            self.send(Cmd::Toggle);
                        }
                        if widgets::icon_button(ui, Icon::Next, "Bài tiếp", false, 38.0) {
                            self.send(Cmd::Next);
                        }
                    });
                }
                None => {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Chưa phát bài nào")
                            .font(theme::font_m(15.0))
                            .color(theme::TEXT_DIM),
                    );
                    ui.label(
                        RichText::new("Chọn một bài ở Trang chủ hoặc Tìm kiếm để bắt đầu.")
                            .font(theme::font(12.5))
                            .color(theme::TEXT_FAINT),
                    );
                }
            }
        });
    }

    fn queue_list(&mut self, ui: &mut Ui, queue: &[Track], snap: &Snap) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("Tiếp theo ({})", queue.len()))
                    .font(theme::font_m(19.0))
                    .color(theme::TEXT),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !queue.is_empty()
                    && widgets::button_ex(ui, "Xóa hết", Some(Icon::Trash), Btn::Danger, 32.0, true)
                        .clicked()
                {
                    self.send(Cmd::ClearQueue);
                }
                if !queue.is_empty()
                    && widgets::button_ex(
                        ui,
                        "Thêm tương tự",
                        Some(Icon::Sparkle),
                        Btn::Secondary,
                        32.0,
                        true,
                    )
                    .clicked()
                {
                    self.send(Cmd::MoreSimilar);
                    self.toast(ToastKind::Info, "Đang tìm thêm bài tương tự…");
                }
            });
        });
        ui.add_space(6.0);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .id_salt("queue_scroll")
            .show(ui, |ui| {
                if queue.is_empty() {
                    widgets::empty_state(
                        ui,
                        Icon::Queue,
                        "Hàng đợi trống",
                        "Thêm bài bằng nút ⋯ trên thẻ bài hát hoặc phát một playlist.",
                    );
                } else {
                    // The row cover occupies the index gutter, so the queue draws
                    // no row numbers; the current track is marked by highlight.
                    self.track_rows(ui, queue, snap, true, false);
                }
                ui.add_space(14.0);
            });
    }

    // ---------- Settings ----------

    fn field(ui: &mut Ui, label: &str, value: &mut String, secret: bool, hint: &str) -> bool {
        ui.add_space(4.0);
        ui.label(
            RichText::new(label)
                .font(theme::font_m(11.5))
                .color(theme::TEXT_FAINT),
        );
        let r = ui.add(
            egui::TextEdit::singleline(value)
                .password(secret)
                .hint_text(RichText::new(hint).color(theme::TEXT_FAINT))
                .font(theme::font(13.0))
                .desired_width(f32::INFINITY)
                .margin(Margin::symmetric(10, 9)),
        );
        r.lost_focus()
    }

    fn output_device_row(ui: &mut Ui, settings: &mut Settings) -> bool {
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Thiết bị âm thanh")
                        .font(theme::font_m(13.5))
                        .color(theme::TEXT),
                );
                ui.label(
                    RichText::new("Chọn loa hay tai nghe; mặc định bám theo Windows")
                        .font(theme::font(12.0))
                        .color(theme::TEXT_FAINT),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // Empty value = follow the Windows default endpoint.
                let current = settings
                    .output_device
                    .as_deref()
                    .map(crate::audio::label_of)
                    .unwrap_or_else(|| "Mặc định hệ thống".into());
                let devices = crate::audio::list();
                egui::ComboBox::from_id_salt("output_device_pick")
                    .selected_text(RichText::new(current).font(theme::font(12.5)))
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(settings.output_device.is_none(), "Mặc định hệ thống")
                            .clicked()
                        {
                            if settings.output_device.take().is_some() {
                                changed = true;
                            }
                        }
                        for d in &devices {
                            let selected = settings.output_device.as_deref() == Some(d.key.as_str());
                            let label = if d.is_default {
                                format!("{} (mặc định)", d.label())
                            } else {
                                d.label()
                            };
                            if ui.selectable_label(selected, label).clicked()
                                && !selected
                            {
                                settings.output_device = Some(d.key.clone());
                                changed = true;
                            }
                        }
                    });
                if widgets::button_ex(ui, "⟳", None, Btn::Ghost, 28.0, true).clicked() {
                    // Re-probe so a newly plugged headset shows up immediately.
                    let _ = crate::audio::list();
                }
            });
        });
        changed
    }

    fn switch_row(ui: &mut Ui, title: &str, subtitle: &str, value: &mut bool) -> bool {
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(title)
                        .font(theme::font_m(13.5))
                        .color(theme::TEXT),
                );
                ui.label(
                    RichText::new(subtitle)
                        .font(theme::font(12.0))
                        .color(theme::TEXT_FAINT),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                changed = widgets::switch(ui, value);
            });
        });
        changed
    }

    fn card_head(ui: &mut Ui, color: Color32, title: &str, status: Option<(&str, bool)>) {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(egui::vec2(30.0, 30.0), Sense::hover());
            ui.painter()
                .circle_filled(r.center(), 15.0, theme::alpha(color, 44));
            icons::paint(&ui.painter().clone(), r.shrink(7.0), Icon::Music, color);
            ui.add_space(2.0);
            ui.label(
                RichText::new(title)
                    .font(theme::font_m(16.0))
                    .color(theme::TEXT),
            );
            if let Some((text, ok)) = status {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ok {
                        pill(ui, text, theme::SUCCESS, theme::alpha(theme::SUCCESS, 34));
                    } else {
                        pill(ui, text, theme::TEXT_DIM, theme::alpha(theme::TEXT, 22));
                    }
                });
            }
        });
    }

    fn login_row(
        &mut self,
        ui: &mut Ui,
        name: &'static str,
        logged_in: bool,
        login: impl FnOnce(Settings) -> anyhow::Result<()> + Send + 'static,
        logout: impl FnOnce(),
    ) {
        ui.horizontal(|ui| {
            if logged_in {
                pill(
                    ui,
                    "Đã kết nối",
                    theme::SUCCESS,
                    theme::alpha(theme::SUCCESS, 34),
                );
                ui.add_space(4.0);
                if widgets::button_ex(ui, "Đăng xuất", None, Btn::Danger, 32.0, true).clicked()
                {
                    logout();
                }
            } else {
                if widgets::button_ex(
                    ui,
                    &format!("Đăng nhập {name}"),
                    Some(Icon::External),
                    Btn::Secondary,
                    34.0,
                    !self.busy_login,
                )
                .clicked()
                {
                    self.save_settings();
                    self.busy_login = true;
                    self.toast(
                        ToastKind::Info,
                        "Hãy hoàn tất đăng nhập trong trình duyệt (chờ tối đa 5 phút)…",
                    );
                    let st = self.settings.clone();
                    self.spawn(move || Msg::LoggedIn(name, login(st)));
                }
            }
        });
    }

    fn settings_page(&mut self, ui: &mut Ui, snap: &Snap) {
        let _ = snap;
        let mut changed = false;
        let tools =
            ytdlp::find_tool("yt-dlp.exe").is_some() && ytdlp::find_tool("deno.exe").is_some();
        let ytdlp_ok = ytdlp::find_tool("yt-dlp.exe").is_some();
        let deno_ok = ytdlp::find_tool("deno.exe").is_some();

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .id_salt("settings_scroll")
            .show(ui, |ui| {
                ui.set_max_width(860.0);

                // ----- Tools -----
                widgets::panel_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    Self::card_head(
                        ui,
                        theme::ACCENT,
                        "Công cụ phát nhạc",
                        Some((if tools { "Sẵn sàng" } else { "Thiếu công cụ" }, tools)),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new("DuckTune dùng yt-dlp và Deno (tải từ GitHub chính thức, có kiểm tra SHA-256) để tìm và phát nhạc từ YouTube · SoundCloud. Audius phát trực tiếp không cần yt-dlp.")
                                .font(theme::font(12.5))
                                .color(theme::TEXT_DIM),
                        )
                        .wrap(),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        for (name, ok) in [("yt-dlp", ytdlp_ok), ("Deno", deno_ok)] {
                            let (fg, bg) = if ok {
                                (theme::SUCCESS, theme::alpha(theme::SUCCESS, 34))
                            } else {
                                (theme::TEXT_FAINT, theme::alpha(theme::TEXT, 20))
                            };
                            let label = if ok {
                                format!("{name} · đã có")
                            } else {
                                format!("{name} · chưa có")
                            };
                            pill(ui, &label, fg, bg);
                        }
                    });
                    if self.installing && !self.install_progress.is_empty() {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(&self.install_progress)
                                .font(theme::font(12.0))
                                .color(theme::ACCENT),
                        );
                    }
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        let label = if tools { "Cập nhật công cụ" } else { "Tải công cụ phát nhạc" };
                        let r = widgets::button_ex(
                            ui,
                            label,
                            Some(Icon::Download),
                            if tools { Btn::Secondary } else { Btn::Primary },
                            38.0,
                            !self.installing,
                        );
                        if r.clicked() {
                            self.installing = true;
                            self.install_progress.clear();
                            let (tx, ctx) = (self.msg_tx.clone(), self.ctx.clone());
                            self.spawn(move || {
                                Msg::Installed(ytdlp::install(|p| {
                                    let _ = tx.send(Msg::Progress(p.into()));
                                    ctx.request_repaint();
                                }))
                            });
                        }
                        if self.installing {
                            ui.add(egui::Spinner::new().size(18.0));
                        }
                    });
                });
                ui.add_space(14.0);

                // ----- Playback -----
                widgets::panel_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("Phát nhạc")
                            .font(theme::font_m(16.0))
                            .color(theme::TEXT),
                    );
                    ui.add_space(8.0);
                    changed |= Self::switch_row(
                        ui,
                        "Tự động phát tiếp",
                        "Hết hàng đợi thì tiếp tục với các bài đề xuất",
                        &mut self.settings.autoplay,
                    );
                    changed |= Self::switch_row(
                        ui,
                        "Chế độ chẩn đoán",
                        "Hiển thị RAM, CPU, thread và thời gian phát (có thể gây overhead)",
                        &mut self.settings.diagnostics,
                    );
                    ui.add_space(6.0);
                    changed |= Self::output_device_row(ui, &mut self.settings);
                    changed |= Self::switch_row(
                        ui,
                        "Luôn phát qua thiết bị đã chọn",
                        "Tắt: bám theo thiết bị mặc định của Windows khi cắm/rút tai nghe",
                        &mut self.settings.follow_system_device,
                    );
                    changed |= Self::switch_row(
                        ui,
                        "Chuyển sang loa khi mất tai nghe",
                        "Rút tai nghe hoặc tắt Bluetooth thì tự phát tiếp qua thiết bị còn lại",
                        &mut self.settings.fallback_on_disconnect,
                    );
                    changed |= Self::switch_row(
                        ui,
                        "Đóng cửa sổ sẽ ẩn xuống khay hệ thống",
                        "Nhạc tiếp tục phát nền và tiết kiệm RAM/CPU khi ẩn",
                        &mut self.settings.close_to_tray,
                    );
                    let prev_startup = self.settings.start_with_windows;
                    let prev_min = self.settings.start_minimized;
                    let startup_changed = Self::switch_row(
                        ui,
                        "Khởi động cùng Windows",
                        "Tự mở DuckTune khi đăng nhập vào Windows",
                        &mut self.settings.start_with_windows,
                    );
                    let min_changed = Self::switch_row(
                        ui,
                        "Khởi động và ẩn xuống khay",
                        "Mở ở chế độ nền dưới khay hệ thống khi khởi động",
                        &mut self.settings.start_minimized,
                    );
                    changed |= startup_changed || min_changed;
                    if (startup_changed || min_changed)
                        && (self.settings.start_with_windows != prev_startup
                            || (self.settings.start_with_windows
                                && self.settings.start_minimized != prev_min))
                    {
                        if let Err(e) = crate::tray::sync_startup(
                            self.settings.start_with_windows,
                            self.settings.start_minimized,
                        ) {
                            self.toast(ToastKind::Err, e);
                        }
                    }
                });
                ui.add_space(14.0);

                // ----- YT Music -----
                widgets::panel_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let yt = Service::Google.logged_in();
                    Self::card_head(
                        ui,
                        theme::YOUTUBE,
                        "YT Music",
                        Some((if yt { "Đã kết nối" } else { "Chưa kết nối" }, yt)),
                    );
                    ui.add_space(6.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new("Nghe và tìm kiếm không cần đăng nhập. Để xem playlist: bật “YouTube Data API v3” và tạo OAuth client loại Desktop.")
                                .font(theme::font(12.0))
                                .color(theme::TEXT_FAINT),
                        )
                        .wrap(),
                    );
                    ui.add_space(4.0);
                    ui.hyperlink_to(
                        "console.cloud.google.com/apis/credentials",
                        "https://console.cloud.google.com/apis/credentials",
                    );
                    changed |= Self::field(
                        ui,
                        "Client ID",
                        &mut self.settings.yt_client_id,
                        false,
                        "Chép Client ID của Google Cloud…",
                    );
                    changed |= Self::field(
                        ui,
                        "Client secret",
                        &mut self.settings.yt_client_secret,
                        true,
                        "Chép Client secret…",
                    );
                    ui.add_space(6.0);
                    self.login_row(
                        ui,
                        "Google",
                        yt,
                        |s| auth::login(Service::Google, &s),
                        || store::delete_token("google"),
                    );
                });
                ui.add_space(14.0);

                // ----- SoundCloud -----
                widgets::panel_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let sc = Service::SoundCloud.logged_in();
                    Self::card_head(
                        ui,
                        theme::SOUNDCLOUD,
                        "SoundCloud",
                        Some((if sc { "Đã kết nối" } else { "Chưa kết nối" }, sc)),
                    );
                    ui.add_space(6.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new("Nghe và tìm kiếm không cần đăng nhập. Đăng nhập cần khoá API (SoundCloud chỉ cấp cho tài khoản Artist Pro).")
                                .font(theme::font(12.0))
                                .color(theme::TEXT_FAINT),
                        )
                        .wrap(),
                    );
                    ui.add_space(4.0);
                    ui.hyperlink_to(
                        "developers.soundcloud.com/docs/api/register-app",
                        "https://developers.soundcloud.com/docs/api/register-app",
                    );
                    ui.add_space(4.0);
                    if redirect_row(ui, Service::SoundCloud.redirect_uri()) {
                        ui.ctx().copy_text(Service::SoundCloud.redirect_uri().into());
                        self.toast(ToastKind::Ok, "Đã sao chép Redirect URI.");
                    }
                    changed |= Self::field(
                        ui,
                        "Client ID",
                        &mut self.settings.sc_client_id,
                        false,
                        "Chép Client ID của SoundCloud…",
                    );
                    changed |= Self::field(
                        ui,
                        "Client secret",
                        &mut self.settings.sc_client_secret,
                        true,
                        "Chép Client secret…",
                    );
                    ui.add_space(6.0);
                    self.login_row(
                        ui,
                        "SoundCloud",
                        sc,
                        |s| auth::login(Service::SoundCloud, &s),
                        || store::delete_token("soundcloud"),
                    );
                });
                ui.add_space(14.0);

                // ----- Jamendo & Internet Archive -----
                widgets::panel_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let jam_ok = crate::jamendo::client_id(&self.settings).is_some();
                    Self::card_head(
                        ui,
                        theme::source_color(Source::Jamendo),
                        "Jamendo (Creative Commons)",
                        Some((
                            if jam_ok { "Đã cấu hình" } else { "Chưa có Client ID" },
                            jam_ok,
                        )),
                    );
                    ui.add_space(6.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new("Nhạc độc lập miễn phí có giấy phép Creative Commons. Đăng ký ứng dụng để lấy Client ID.")
                                .font(theme::font(12.0))
                                .color(theme::TEXT_FAINT),
                        )
                        .wrap(),
                    );
                    ui.add_space(4.0);
                    ui.hyperlink_to(
                        "devportal.jamendo.com",
                        "https://devportal.jamendo.com/",
                    );
                    changed |= Self::field(
                        ui,
                        "Client ID",
                        &mut self.settings.jamendo_client_id,
                        false,
                        "Nhập Jamendo Client ID…",
                    );
                    ui.add_space(10.0);
                    Self::card_head(
                        ui,
                        theme::source_color(Source::Archive),
                        "Internet Archive (Tùy chọn)",
                        Some((
                            if self.settings.enable_archive { "Đang bật" } else { "Đang tắt" },
                            self.settings.enable_archive,
                        )),
                    );
                    ui.add_space(4.0);
                    changed |= Self::switch_row(
                        ui,
                        "Bật tìm kiếm Internet Archive",
                        "Khám phá bản ghi âm công cộng / Creative Commons (không đưa vào feed chính)",
                        &mut self.settings.enable_archive,
                    );
                });
                ui.add_space(14.0);

                // ----- Diagnostics -----
                if self.settings.diagnostics {
                    widgets::panel_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let due = self
                            .diag_last
                            .map_or(true, |t| t.elapsed() >= std::time::Duration::from_secs(1));
                        if due {
                            self.diag_cache = Some(crate::diagnostics::collect());
                            // Stamp after collecting so a slow sample cannot
                            // trigger another one on the next frame.
                            self.diag_last = Some(std::time::Instant::now());
                        }
                        if let Some(diag) = &self.diag_cache {
                            ui.label(RichText::new(format!("RAM: {:.1} MB", diag.ram_mb)).font(theme::font_m(13.0)).color(theme::TEXT));
                            ui.add_space(4.0);
                            ui.label(RichText::new(format!("CPU: {:.1} %", diag.cpu_percent)).font(theme::font_m(13.0)).color(theme::TEXT));
                            ui.add_space(4.0);
                            ui.label(RichText::new(format!("Threads: {}", diag.threads)).font(theme::font_m(13.0)).color(theme::TEXT));
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!("yt-dlp đang chạy: {}", diag.ytdlp_running))
                                    .font(theme::font_m(13.0))
                                    .color(theme::TEXT),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!("Deno đang chạy: {}", diag.deno_running))
                                    .font(theme::font_m(13.0))
                                    .color(theme::TEXT),
                            );
                        }
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new("Thời gian giải mã/phát")
                                .font(theme::font_m(13.0))
                                .color(theme::TEXT),
                        );
                        ui.add_space(4.0);
                        let s = crate::engine::lock(&self.shared);
                        ui.label(RichText::new(format!("Giải mã: {} ms", s.diag.resolve_ms)));
                        ui.label(RichText::new(format!("First byte: {} ms", s.diag.first_byte_ms)));
                        ui.label(RichText::new(format!("Decoder: {} ms", s.diag.decoder_ready_ms)));
                        ui.label(RichText::new(format!("Phát: {} ms", s.diag.playback_started_ms)));
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!("Lỗi gần đây ({})", s.diag.recent_errors.len()))
                                .font(theme::font_m(13.0))
                                .color(theme::TEXT),
                        );
                        for e in s.diag.recent_errors.iter().rev().take(5) {
                            ui.label(RichText::new(e).font(theme::font(11.0)).color(theme::TEXT_DIM));
                        }
                        drop(s);
                        ui.add_space(10.0);
                        let logs = crate::diagnostics::recent_logs();
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("Nhật ký chi tiết ({})", logs.len()))
                                    .font(theme::font_m(13.0))
                                    .color(theme::TEXT),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if widgets::button_ex(
                                    ui,
                                    "Sao chép log",
                                    Some(Icon::Check),
                                    Btn::Ghost,
                                    26.0,
                                    !logs.is_empty(),
                                )
                                .clicked()
                                {
                                    ui.ctx().copy_text(logs.join("\n"));
                                    self.toast(ToastKind::Ok, "Đã sao chép nhật ký debug");
                                }
                            });
                        });
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical()
                            .id_salt("diag_debug_logs")
                            .max_height(180.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if logs.is_empty() {
                                    ui.label(
                                        RichText::new("Chưa có nhật ký nào.")
                                            .font(theme::font(11.5))
                                            .color(theme::TEXT_FAINT),
                                    );
                                } else {
                                    let log_text: String = logs
                                        .iter()
                                        .rev()
                                        .take(60)
                                        .cloned()
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                    let mut ro: &str = &log_text;
                                    ui.add(
                                        egui::TextEdit::multiline(&mut ro)
                                            .font(egui::FontId::new(
                                                11.5,
                                                egui::FontFamily::Monospace,
                                            ))
                                            .text_color(theme::TEXT_DIM)
                                            .frame(false)
                                            .desired_width(f32::INFINITY),
                                    );
                                }
                            });
                    });
                } else {
                    // placeholder when disabled, maybe show yt-dlp/Deno status
                }
                ui.add_space(18.0);
            });

        if changed {
            self.save_settings();
        }
    }
}
