//! Window shell: sidebar navigation, top bar, playback bar, page router.
pub(crate) mod icons;
mod pages;
pub mod theme;
pub(crate) mod widgets;

use crate::art::Art;
use crate::auth::Service;
use crate::engine::{self, Cmd, Notify, Shared, Status, lock};
use crate::lyrics::{self, Lyrics};
use crate::media::Media;
use crate::model::{Playlist, Source, Track, fmt_time};
use crate::queue::Repeat;
use crate::store::{self, Settings};
use crate::{api, recommend, ytdlp};
use anyhow::Result;
use eframe::egui::{
    self, Align, Align2, CornerRadius, CursorIcon, Layout, Margin, Pos2, Rect, RichText, Sense,
    Stroke, StrokeKind,
};
use icons::Icon;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use widgets::{ItemAction, SeekOut, Toast, ToastKind};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Home,
    Search,
    Library,
    Favorites,
    Queue,
    History,
    NowPlaying,
    Settings,
}

#[derive(Copy, Clone, PartialEq, Eq, Default)]
pub(crate) enum SearchMatch {
    #[default]
    Keyword,
    Partial,
    Full,
}

#[derive(Default)]
pub(crate) enum LyricsState {
    #[default]
    Idle,
    Loading,
    Ready(Option<Lyrics>),
    Failed(String),
}

pub(crate) enum Msg {
    Found(u64, Result<Vec<Track>>),
    SearchProvider(u64, Source, Result<Vec<Track>>),
    SearchFinished(u64),
    Playlists(Source, Result<Vec<Playlist>>),
    PlaylistTracks(u64, Result<Vec<Track>>),
    LoggedIn(&'static str, Result<()>),
    Progress(String),
    Home(Result<Vec<Track>>),
    Installed(Result<()>),
    Lyrics(u64, Result<Option<Lyrics>>),
}

/// Immutable snapshot of shared state for one frame (no lock held while drawing).
pub struct Snap {
    pub track: Option<Track>,
    pub fav: bool,
    pub status: Status,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub favorites: Vec<Track>,
    pub queue: Vec<Track>,
    pub current: Option<usize>,
    pub history: Vec<Track>,
    pub history_len: usize,
    pub recent: Vec<Track>,
    pub queue_len: usize,
}

pub struct App {
    tx: Sender<Cmd>,
    shared: Shared,
    pub settings: Settings,
    msg_tx: Sender<Msg>,
    msg_rx: Receiver<Msg>,
    ctx: egui::Context,
    pub art: Art,
    media: Option<Media>,
    tray: crate::tray::TrayHandle,
    hidden_to_tray: bool,
    ui_hidden: Arc<std::sync::atomic::AtomicBool>,
    quitting: bool,
    pub view: View,
    pub source: Source,
    pub search_all: bool,
    pub show_drm_tracks: bool,
    pub search_match: SearchMatch,
    pub home_tracks: Vec<Track>,
    pub home_loading: bool,
    pub query: String,
    pub results: Vec<Track>,
    pub searching: bool,
    search_seq: u64,
    pub playlists: [Vec<Playlist>; 3],
    pub open_playlist: Option<String>,
    pub playlist_tracks: Vec<Track>,
    pub loading_library: bool,
    library_seq: u64,
    toasts: Vec<Toast>,
    pub busy_login: bool,
    pub installing: bool,
    pub install_progress: String,
    seek_drag: Option<f32>,
    muted_volume: Option<f32>,
    diag_cache: Option<crate::diagnostics::DiagInfo>,
    diag_last: Option<std::time::Instant>,
    search_focus: bool,
    search_statuses: std::collections::HashMap<Source, String>,
    searched_query: String,
    search_cache: Vec<(String, Vec<Track>, std::collections::HashMap<Source, String>)>,
    last_query: String,
    last_typed: f64,
    debounce_pending: bool,
    queue_open: bool,
    lyrics_key: Option<(Source, String)>,
    pub(crate) lyrics_state: LyricsState,
    lyrics_seq: u64,
    pub(crate) lyrics_scroll_line: Option<usize>,
    now_playing_prev: View,
    pub(crate) now_playing_lyrics: bool,
    pub(crate) disc_angle: f32,
    disc_last_time: Option<f64>,
    volume_popup_open: bool,
    options_popup_open: bool,
    pub(crate) source_menu_open: bool,
}

pub fn idx(s: Source) -> usize {
    match s {
        Source::Spotify | Source::Audius | Source::Jamendo | Source::Archive => 0,
        Source::SoundCloud => 1,
        Source::YouTube => 2,
    }
}

pub fn source_idx(s: Source) -> usize {
    match s {
        Source::Spotify | Source::Audius => 0,
        Source::SoundCloud => 1,
        Source::YouTube => 2,
        Source::Jamendo => 3,
        Source::Archive => 4,
    }
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, start_hidden: bool) -> Self {
        theme::install(&cc.egui_ctx);
        let settings: Settings = store::load("settings.json");
        let shared: Shared = Arc::default();
        lock(&shared).library = store::load("library.json");
        let repaint = cc.egui_ctx.clone();
        let ui_hidden = Arc::new(std::sync::atomic::AtomicBool::new(start_hidden));
        let ui_hidden_bg = ui_hidden.clone();
        let notify: Notify = Arc::new(move || {
            if !ui_hidden_bg.load(std::sync::atomic::Ordering::Relaxed) {
                repaint.request_repaint();
            }
        });
        let tx = engine::start(shared.clone(), settings.clone(), notify);
        let (msg_tx, msg_rx) = channel();
        let media = Media::new(cc, tx.clone());
        let main_hwnd = {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            cc.window_handle()
                .ok()
                .and_then(|h| match h.as_raw() {
                    RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
                    _ => None,
                })
                .unwrap_or(0)
        };
        let tray = crate::tray::TrayHandle::start(cc.egui_ctx.clone(), tx.clone(), main_hwnd);
        let tools_ready = ytdlp::find_tool("yt-dlp.exe").is_some();
        let view = if tools_ready {
            View::Home
        } else {
            View::Settings
        };
        let mut app = Self {
            tx,
            shared,
            settings,
            msg_tx,
            msg_rx,
            ctx: cc.egui_ctx.clone(),
            art: Art::new(cc.egui_ctx.clone()),
            media,
            tray,
            hidden_to_tray: start_hidden,
            ui_hidden,
            quitting: false,
            view,
            source: Source::YouTube,
            search_all: true,
            show_drm_tracks: false,
            search_match: SearchMatch::default(),
            home_tracks: Vec::new(),
            home_loading: false,
            query: String::new(),
            results: Vec::new(),
            searching: false,
            search_seq: 0,
            playlists: Default::default(),
            open_playlist: None,
            playlist_tracks: Vec::new(),
            loading_library: false,
            library_seq: 0,
            toasts: Vec::new(),
            busy_login: false,
            installing: false,
            install_progress: String::new(),
            seek_drag: None,
            muted_volume: None,
            diag_cache: None,
            diag_last: None,
            search_focus: false,
            search_statuses: std::collections::HashMap::new(),
            searched_query: String::new(),
            search_cache: Vec::new(),
            last_query: String::new(),
            last_typed: 0.0,
            debounce_pending: false,
            queue_open: false,
            lyrics_key: None,
            lyrics_state: LyricsState::Idle,
            lyrics_seq: 0,
            lyrics_scroll_line: None,
            now_playing_prev: View::Home,
            now_playing_lyrics: false,
            disc_angle: 0.0,
            disc_last_time: None,
            volume_popup_open: false,
            options_popup_open: false,
            source_menu_open: false,
        };
        if app.view == View::Home {
            app.load_home();
        }
        app
    }

    pub fn now(&self) -> f64 {
        self.ctx.input(|i| i.time)
    }

    pub fn toast(&mut self, kind: ToastKind, text: impl Into<String>) {
        let now = self.now();
        widgets::push_toast(&mut self.toasts, kind, text, now);
    }

    pub fn send(&self, c: Cmd) {
        match &c {
            Cmd::PlayList(ts, i) => {
                crate::diagnostics::log("engine", format!("PlayList count={} start={i}", ts.len()))
            }
            Cmd::Toggle => crate::diagnostics::log("engine", "Toggle play/pause"),
            Cmd::Next => crate::diagnostics::log("engine", "Next track"),
            Cmd::Prev => crate::diagnostics::log("engine", "Prev track"),
            Cmd::Seek(ms) => crate::diagnostics::log("engine", format!("Seek {ms}ms")),
            _ => {}
        }
        let _ = self.tx.send(c);
    }

    pub fn spawn(&self, job: impl FnOnce() -> Msg + Send + 'static) {
        let (tx, ctx) = (self.msg_tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(job());
            ctx.request_repaint();
        });
    }

    fn receive(&mut self) {
        while let Ok(m) = self.msg_rx.try_recv() {
            match m {
                Msg::Found(seq, r) if seq == self.search_seq => {
                    self.searching = false;
                    match r {
                        Ok(t) => {
                            self.results = t;
                        }
                        Err(e) => {
                            self.toast(ToastKind::Err, format!("{e:#}"));
                        }
                    }
                }
                Msg::SearchProvider(seq, src, r) if seq == self.search_seq => match r {
                    Ok(v) => {
                        let n = v.len();
                        for t in v {
                            if !self
                                .results
                                .iter()
                                .any(|x| x.source == t.source && x.id == t.id)
                            {
                                self.results.push(t);
                            }
                        }
                        self.search_statuses.insert(src, format!("{} kết quả", n));
                    }
                    Err(e) => {
                        self.search_statuses.insert(
                            src,
                            format!(
                                "Lỗi: {}",
                                e.to_string().chars().take(40).collect::<String>()
                            ),
                        );
                    }
                },
                Msg::SearchFinished(seq) if seq == self.search_seq => {
                    self.searching = false;
                    let key = self.searched_query.to_lowercase();
                    if !key.is_empty() && !self.results.is_empty() {
                        self.search_cache.retain(|(k, _, _)| k != &key);
                        self.search_cache.insert(
                            0,
                            (key, self.results.clone(), self.search_statuses.clone()),
                        );
                        self.search_cache.truncate(10);
                    }
                }
                Msg::Playlists(src, r) => {
                    self.loading_library = false;
                    match r {
                        Ok(p) => self.playlists[idx(src)] = p,
                        Err(e) => self.toast(ToastKind::Err, format!("{e:#}")),
                    }
                }
                Msg::PlaylistTracks(seq, r) if seq == self.library_seq => {
                    self.loading_library = false;
                    match r {
                        Ok(t) => self.playlist_tracks = t,
                        Err(e) => self.toast(ToastKind::Err, format!("{e:#}")),
                    }
                }
                Msg::LoggedIn(name, r) => {
                    self.busy_login = false;
                    match r {
                        Ok(()) => self.toast(ToastKind::Ok, format!("Đã đăng nhập {name}.")),
                        Err(e) => self.toast(ToastKind::Err, format!("{name}: {e:#}")),
                    }
                }
                Msg::Home(r) => {
                    self.home_loading = false;
                    match r {
                        Ok(t) => self.home_tracks = t,
                        Err(e) => {
                            self.toast(ToastKind::Err, format!("Không tải được đề xuất: {e:#}"))
                        }
                    }
                }
                Msg::Lyrics(seq, r) if seq == self.lyrics_seq => {
                    self.lyrics_state = match r {
                        Ok(v) => LyricsState::Ready(v),
                        Err(e) => LyricsState::Failed(format!("{e:#}")),
                    };
                    self.lyrics_scroll_line = None;
                }
                Msg::Progress(p) => self.install_progress = p,
                Msg::Installed(r) => {
                    self.installing = false;
                    match r {
                        Ok(()) => {
                            self.install_progress.clear();
                            self.toast(ToastKind::Ok, "Đã cài công cụ phát nhạc.");
                        }
                        Err(e) => {
                            self.install_progress.clear();
                            self.toast(ToastKind::Err, format!("Cài đặt thất bại: {e:#}"));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    pub fn search(&mut self) {
        self.search_ex(false);
    }

    /// The "show hidden" switch only changes what is displayed: results are kept
    /// with their flags, so toggling never hits the network again.
    pub fn research_with_hidden(&mut self) {
        if self.search_cache.is_empty() {
            return;
        }
        if let Some((_, tracks, statuses)) = self
            .search_cache
            .iter()
            .find(|(k, _, _)| k == &self.searched_query.to_lowercase())
        {
            self.results = tracks.clone();
            self.search_statuses = statuses.clone();
        }
    }

    pub fn search_tab_switch(&mut self) {
        self.search_ex(true);
    }

    fn search_ex(&mut self, keep_existing: bool) {
        let q = self.query.trim().to_string();
        if q.is_empty() {
            return;
        }
        let is_url = q.starts_with("https://") || q.starts_with("http://");
        let same_query = self.searched_query.eq_ignore_ascii_case(&q);
        let st = self.settings.clone();
        let wanted_sources: Vec<Source> = if self.search_all {
            crate::provider::search_sources(&st)
        } else {
            vec![self.source]
        };

        // Check in-memory cache when switching tabs or re-running same/cached query.
        if !is_url {
            if same_query && keep_existing {
                let missing: Vec<Source> = wanted_sources
                    .iter()
                    .copied()
                    .filter(|s| !self.search_statuses.contains_key(s))
                    .collect();
                if missing.is_empty() {
                    return;
                }
                self.search_seq += 1;
                self.searching = true;
                self.debounce_pending = false;
                let seq = self.search_seq;
                for &s in &missing {
                    self.search_statuses.insert(s, "Đang tìm…".to_string());
                }
                self.spawn_search_sources(seq, q, st, missing);
                return;
            }
            let key = q.to_lowercase();
            if let Some(pos) = self.search_cache.iter().position(|(k, _, _)| k == &key) {
                let (_, cached_tracks, cached_statuses) = self.search_cache[pos].clone();
                let missing: Vec<Source> = wanted_sources
                    .iter()
                    .copied()
                    .filter(|s| !cached_statuses.contains_key(s))
                    .collect();
                self.results = cached_tracks;
                self.search_statuses = cached_statuses;
                self.searched_query = q.clone();
                self.debounce_pending = false;
                if missing.is_empty() {
                    self.searching = false;
                    return;
                }
                self.search_seq += 1;
                self.searching = true;
                let seq = self.search_seq;
                for &s in &missing {
                    self.search_statuses.insert(s, "Đang tìm…".to_string());
                }
                self.spawn_search_sources(seq, q, st, missing);
                return;
            }
        }

        self.search_seq += 1;
        self.searching = true;
        self.debounce_pending = false;
        self.searched_query = q.clone();
        self.results.clear();
        self.search_statuses.clear();
        let seq = self.search_seq;
        for &s in &wanted_sources {
            self.search_statuses.insert(s, "Đang tìm…".to_string());
        }

        // URL paste path keeps the old single-shot behaviour.
        if is_url {
            let msg_tx = self.msg_tx.clone();
            let ctx = self.ctx.clone();
            std::thread::spawn(move || {
                let r = if q.contains("open.spotify.com") {
                    Err(anyhow::anyhow!(
                        "Link Spotify: hãy mở playlist trong mục Thư viện."
                    ))
                } else {
                    ytdlp::from_url(&q)
                };
                let _ = msg_tx.send(Msg::Found(seq, r));
                ctx.request_repaint();
            });
            return;
        }

        self.spawn_search_sources(seq, q, st, wanted_sources);
    }

    fn spawn_search_sources(
        &self,
        seq: u64,
        q: String,
        st: Settings,
        sources: Vec<Source>,
    ) {
        let msg_tx = self.msg_tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let mut handles = Vec::new();
            for &src in &sources {
                let msg_tx = msg_tx.clone();
                let q = q.clone();
                let st = st.clone();
                handles.push(std::thread::spawn(move || {
                    let r = search_provider_with_timeout(
                        src,
                        &q,
                        &st,
                        std::time::Duration::from_secs(8),
                    );
                    let _ = msg_tx.send(Msg::SearchProvider(seq, src, r));
                }));
            }
            for h in handles {
                let _ = h.join();
            }
            let _ = msg_tx.send(Msg::SearchFinished(seq));
            ctx.request_repaint();
        });
    }

    pub fn load_home(&mut self) {
        self.load_home_ex(false);
    }

    pub fn load_home_ex(&mut self, force_refresh: bool) {
        use rand::seq::SliceRandom;
        self.home_loading = true;
        let (mut seeds, exclude, prefs) = {
            let s = lock(&self.shared);
            let lib = &s.library;
            let mut seen = recommend::Exclude::new();
            let seeds: Vec<Track> = lib
                .favorites
                .iter()
                .take(4)
                .chain(lib.history.iter().take(8))
                .filter(|t| !lib.prefs.is_blocked(t.source, &t.id))
                .filter(|t| seen.insert((t.source, t.id.clone())))
                .cloned()
                .collect();
            // Do not suggest what the user already knows or blocked.
            let mut known: recommend::Exclude = lib
                .favorites
                .iter()
                .chain(&lib.history)
                .map(|t| (t.source, t.id.clone()))
                .collect();
            known.extend(lib.prefs.blocked.iter().cloned());
            (seeds, known, lib.prefs.clone())
        };
        seeds.shuffle(&mut rand::rng());
        seeds.truncate(4);
        let st = self.settings.clone();
        self.spawn(move || {
            Msg::Home(recommend::home_feed_with_prefs(
                &seeds,
                &exclude,
                &st,
                Some(&prefs),
                force_refresh,
            ))
        });
    }

    pub fn load_playlists(&mut self) {
        self.loading_library = true;
        let (src, st) = (self.source, self.settings.clone());
        self.spawn(move || Msg::Playlists(src, api::playlists(&st, src)));
    }

    pub fn load_playlist(&mut self, p: &Playlist) {
        self.library_seq += 1;
        self.loading_library = true;
        self.playlist_tracks.clear();
        self.open_playlist = Some(p.name.clone());
        let (seq, src, id, st) = (
            self.library_seq,
            p.source,
            p.id.clone(),
            self.settings.clone(),
        );
        self.spawn(move || Msg::PlaylistTracks(seq, api::playlist_tracks(&st, src, &id)));
    }

    /// Start loading lyrics for the current track once per track while the
    /// Lyrics view is open. Search results are never prefetched.
    pub fn ensure_lyrics(&mut self, track: &Track) {
        let key = (track.source, track.id.clone());
        if self.lyrics_key.as_ref() == Some(&key) {
            return;
        }
        self.lyrics_key = Some(key);
        self.lyrics_seq += 1;
        let seq = self.lyrics_seq;
        self.lyrics_state = LyricsState::Loading;
        self.lyrics_scroll_line = None;
        crate::diagnostics::log(
            "lyrics",
            format!("Fetch '{}' - '{}'", track.title, track.artist),
        );
        let t = track.clone();
        self.spawn(move || Msg::Lyrics(seq, lyrics::fetch(&t)));
    }

    pub fn open_now_playing(&mut self) {
        if self.view == View::NowPlaying {
            self.view = self.now_playing_prev;
        } else {
            self.now_playing_prev = self.view;
            self.view = View::NowPlaying;
            self.now_playing_lyrics = false;
            self.queue_open = false;
        }
    }

    pub fn close_now_playing(&mut self) {
        if self.view == View::NowPlaying {
            self.view = self.now_playing_prev;
        }
    }

    pub fn open_lyrics(&mut self) {
        if self.view == View::NowPlaying {
            self.now_playing_lyrics = !self.now_playing_lyrics;
        } else {
            self.now_playing_prev = self.view;
            self.view = View::NowPlaying;
            self.now_playing_lyrics = true;
            self.queue_open = false;
        }
    }

    pub fn save_settings(&self) {
        store::save("settings.json", &self.settings);
        self.send(Cmd::Settings(self.settings.clone()));
    }

    pub fn set_volume(&mut self, v: f32) {
        self.settings.volume = v.clamp(0.0, 1.0);
        self.send(Cmd::SetVolume(self.settings.volume));
    }

    fn toggle_mute(&mut self) {
        match self.muted_volume.take() {
            Some(v) => self.set_volume(v),
            None => {
                self.muted_volume = Some(self.settings.volume);
                self.set_volume(0.0);
            }
        }
    }

    pub fn play_tracks(&mut self, tracks: &[Track], start: usize) {
        if tracks.is_empty() {
            return;
        }
        self.send(Cmd::PlayList(tracks.to_vec(), start.min(tracks.len() - 1)));
    }

    pub fn apply_action(
        &mut self,
        tracks: &[Track],
        index: usize,
        action: ItemAction,
        in_queue: bool,
    ) {
        if index >= tracks.len() {
            return;
        }
        match action {
            ItemAction::Play if in_queue => self.send(Cmd::Jump(index)),
            ItemAction::Play => self.send(Cmd::PlayList(tracks.to_vec(), index)),
            ItemAction::PlayNext => {
                self.send(Cmd::PlayNext(tracks[index].clone()));
                self.toast(ToastKind::Info, "Đã thêm vào vị trí phát tiếp theo");
            }
            ItemAction::Enqueue => {
                self.send(Cmd::Enqueue(tracks[index].clone()));
                self.toast(ToastKind::Info, "Đã thêm vào hàng đợi tiếp theo");
            }
            ItemAction::Favorite => self.send(Cmd::ToggleFavorite(tracks[index].clone())),
            ItemAction::Dislike => {
                let target = tracks[index].clone();
                self.home_tracks.retain(|t| t.key() != target.key());
                self.send(Cmd::Dislike(target));
                self.toast(ToastKind::Info, "Đã ẩn bài và cập nhật đề xuất");
            }
            ItemAction::Remove => self.send(Cmd::Remove(index)),
            ItemAction::Radio => self.send(Cmd::StartRadio(tracks[index].clone())),
            ItemAction::Open => {
                if tracks[index].url.starts_with("https://") {
                    let _ = open::that(&tracks[index].url);
                }
            }
        }
    }

    fn keyboard(&mut self, ctx: &egui::Context, status: &Status) {
        use egui::Key;
        if ctx.wants_keyboard_input() {
            return;
        }
        let (space, left, right, up, down, ctrl, slash, esc) = ctx.input(|i| {
            (
                i.key_pressed(Key::Space),
                i.key_pressed(Key::ArrowLeft),
                i.key_pressed(Key::ArrowRight),
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowDown),
                i.modifiers.ctrl,
                i.key_pressed(Key::Slash),
                i.key_pressed(Key::Escape),
            )
        });
        if space {
            self.send(Cmd::Toggle);
        }
        match (ctrl, left, right) {
            (true, true, _) => self.send(Cmd::Prev),
            (true, _, true) => self.send(Cmd::Next),
            (false, true, _) => self.send(Cmd::Seek(status.position_ms.saturating_sub(5000))),
            (false, _, true) => self.send(Cmd::Seek(status.position_ms + 5000)),
            _ => {}
        }
        if ctrl && (up || down) {
            self.set_volume(self.settings.volume + if up { 0.05 } else { -0.05 });
        }
        if slash {
            self.view = View::Search;
            self.search_focus = true;
        }
        if esc {
            if self.volume_popup_open {
                self.volume_popup_open = false;
            } else if self.options_popup_open {
                self.options_popup_open = false;
            } else if self.source_menu_open {
                self.source_menu_open = false;
            } else if self.queue_open {
                self.queue_open = false;
            } else if self.view == View::NowPlaying {
                self.close_now_playing();
            }
        }
    }

    // ---------- Navigation rail ----------

    fn nav_item(
        ui: &mut egui::Ui,
        icon: Icon,
        label: &str,
        active: bool,
        trailing: Option<String>,
    ) -> bool {
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 40.0), Sense::click());
        let t = ui
            .ctx()
            .animate_bool_with_time(resp.id.with("hov"), resp.hovered(), 0.12);
        let p = ui.painter().clone();
        if active {
            p.rect_filled(
                rect,
                CornerRadius::same(theme::R_SM + 1),
                theme::alpha(theme::ACCENT, 22),
            );
            let bar = Rect::from_min_size(
                Pos2::new(rect.left(), rect.center().y - 9.0),
                egui::vec2(3.0, 18.0),
            );
            p.rect_filled(bar, CornerRadius::same(2), theme::ACCENT);
        } else if t > 0.01 {
            p.rect_filled(
                rect,
                CornerRadius::same(theme::R_SM + 1),
                theme::alpha(theme::HOVER, (t * 200.0) as u8),
            );
        }
        let fg = if active {
            theme::ACCENT
        } else {
            theme::mix(theme::TEXT_DIM, theme::TEXT, t)
        };
        icons::paint_at(
            &p,
            Pos2::new(rect.left() + 26.0, rect.center().y),
            18.0,
            icon,
            fg,
        );
        let g = p.layout_no_wrap(label.to_owned(), theme::font_m(13.5), fg);
        p.galley(
            Pos2::new(rect.left() + 46.0, rect.center().y - g.size().y / 2.0),
            g,
            fg,
        );
        if let Some(tr) = trailing {
            let g = p.layout_no_wrap(tr, theme::font_m(11.0), theme::TEXT_FAINT);
            p.galley(
                Pos2::new(
                    rect.right() - g.size().x - 12.0,
                    rect.center().y - g.size().y / 2.0,
                ),
                g,
                theme::TEXT_FAINT,
            );
        }
        widgets::focus_ring(ui, rect, theme::R_SM + 1, &resp);
        resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
    }

    fn group_label(ui: &mut egui::Ui, text: &str) {
        ui.add_space(10.0);
        ui.label(
            RichText::new(text)
                .font(theme::font_m(10.5))
                .color(theme::TEXT_FAINT),
        );
        ui.add_space(2.0);
    }

    fn sidebar(&mut self, ctx: &egui::Context, snap: &Snap) {
        let frame = egui::Frame::new()
            .fill(theme::BG_RAISED)
            .inner_margin(Margin {
                left: 14,
                right: 14,
                top: 16,
                bottom: 14,
            });
        egui::SidePanel::left("nav")
            .resizable(false)
            .exact_width(theme::RAIL_W)
            .frame(frame)
            .show(ctx, |ui| {
                // Brand block
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(egui::vec2(38.0, 38.0), Sense::hover());
                    icons::paint_app_icon(ui, r);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(
                            RichText::new("DuckTune")
                                .font(theme::font_m(18.0))
                                .color(theme::TEXT),
                        );
                        let n_sources = crate::provider::search_sources(&self.settings).len();
                        ui.label(
                            RichText::new(format!("{n_sources} nguồn nhạc · {} bài chờ", snap.queue_len))
                                .font(theme::font(10.5))
                                .color(theme::TEXT_FAINT),
                        );
                    });
                });
                ui.add_space(14.0);

                Self::group_label(ui, "KHÁM PHÁ");
                let views = [
                    (View::Home, Icon::Home, "Trang chủ", None),
                    (View::Search, Icon::Search, "Tìm kiếm", None),
                ];
                for (v, icon, label, trailing) in views {
                    if Self::nav_item(ui, icon, label, self.view == v, trailing) {
                        self.view = v;
                        if v == View::Search {
                            self.search_focus = true;
                        }
                    }
                }

                Self::group_label(ui, "THƯ VIỆN");
                let lib_items = [
                    (View::Library, Icon::Library, "Playlist", None),
                    (
                        View::Favorites,
                        Icon::Heart,
                        "Yêu thích",
                        if snap.favorites.is_empty() {
                            None
                        } else {
                            Some(format!("{}", snap.favorites.len()))
                        },
                    ),
                    (
                        View::Queue,
                        Icon::Queue,
                        "Hàng đợi",
                        if snap.queue_len == 0 {
                            None
                        } else {
                            Some(format!("{}", snap.queue_len))
                        },
                    ),
                    (View::History, Icon::Clock, "Đã nghe", None),
                ];
                for (v, icon, label, trailing) in lib_items {
                    let active = if v == View::Queue {
                        self.queue_open
                    } else {
                        self.view == v
                    };
                    if Self::nav_item(ui, icon, label, active, trailing) {
                        if v == View::Queue {
                            self.queue_open = !self.queue_open;
                        } else {
                            self.view = v;
                            self.queue_open = false;
                        }
                    }
                }

                // Settings pinned to the bottom, with a small account/platform card.
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    if Self::nav_item(
                        ui,
                        Icon::Settings,
                        "Cài đặt",
                        self.view == View::Settings,
                        None,
                    ) {
                        self.view = View::Settings;
                    }
                    ui.add_space(4.0);
                    // Platform status card
                    egui::Frame::new()
                        .fill(theme::SURFACE)
                        .stroke(Stroke::new(1.0_f32, theme::LINE))
                        .corner_radius(CornerRadius::same(theme::R_MD))
                        .inner_margin(Margin::same(12))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new("ĐĂNG NHẬP NỀN TẢNG")
                                    .font(theme::font_m(10.0))
                                    .color(theme::TEXT_FAINT),
                            );
                            ui.add_space(4.0);
                            for (name, src, ok) in [
                                ("YT Music", Source::YouTube, Service::Google.logged_in()),
                                (
                                    "SoundCloud",
                                    Source::SoundCloud,
                                    Service::SoundCloud.logged_in(),
                                ),
                            ] {
                                let (r, _) = ui.allocate_exact_size(
                                    egui::vec2(ui.available_width(), 24.0),
                                    Sense::hover(),
                                );
                                let p = ui.painter().clone();
                                let c = theme::source_color(src);
                                p.circle_filled(Pos2::new(r.left() + 6.0, r.center().y), 4.0, c);
                                p.text(
                                    Pos2::new(r.left() + 18.0, r.center().y),
                                    Align2::LEFT_CENTER,
                                    name,
                                    theme::font(12.5),
                                    theme::TEXT,
                                );
                                p.text(
                                    Pos2::new(r.right() - 2.0, r.center().y),
                                    Align2::RIGHT_CENTER,
                                    if ok { "Đã kết nối" } else { "Chưa" },
                                    theme::font(11.0),
                                    if ok {
                                        theme::SUCCESS
                                    } else {
                                        theme::TEXT_FAINT
                                    },
                                );
                            }
                        });
                });
            });
    }

    // ---------- Top bar ----------

    fn search_field(
        ui: &mut egui::Ui,
        width: f32,
        height: f32,
        query: &mut String,
        focus: bool,
        id: egui::Id,
        placeholder: &str,
    ) -> (bool, bool) {
        // returns (enter pressed, clear clicked)
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, height), Sense::click());
        let focused = ui.memory(|m| m.has_focus(id)) || focus;
        // Request focus after the TextEdit is created below. Requesting it
        // before the child exists is unreliable when the view just changed.
        let wants_focus = focus || resp.clicked();
        let p = ui.painter().clone();
        let r = CornerRadius::same(theme::R_SM + 1);
        p.rect_filled(rect, r, theme::SURFACE_2);
        p.rect_stroke(
            rect,
            r,
            Stroke::new(
                1.0_f32,
                if focused {
                    theme::alpha(theme::ACCENT, 170)
                } else {
                    theme::LINE
                },
            ),
            StrokeKind::Inside,
        );
        icons::paint_at(
            &p,
            Pos2::new(rect.left() + 22.0, rect.center().y),
            17.0,
            Icon::Search,
            if focused {
                theme::ACCENT
            } else {
                theme::TEXT_FAINT
            },
        );
        let has_text = !query.is_empty();
        let right_pad = if has_text { 34.0 } else { 12.0 };
        let edit_rect = Rect::from_min_max(
            Pos2::new(rect.left() + 36.0, rect.top() + 3.0),
            Pos2::new(rect.right() - right_pad, rect.bottom() - 3.0),
        );
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(edit_rect)
                .layout(Layout::left_to_right(Align::Center)),
        );
        let edit = egui::TextEdit::singleline(query)
            .id(id)
            .frame(false)
            .hint_text(RichText::new(placeholder).color(theme::TEXT_FAINT))
            .font(theme::font(13.5))
            .desired_width(f32::INFINITY)
            .margin(Margin::symmetric(0, 0));
        let r = child.add(edit);
        if wants_focus {
            // Response::request_focus targets the actual TextEdit created in
            // this frame, so the caret survives a Home → Search transition.
            r.request_focus();
        }
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let mut clear = false;
        if has_text {
            let xr = Rect::from_min_size(
                Pos2::new(rect.right() - 32.0, rect.center().y - 12.0),
                egui::vec2(24.0, 24.0),
            );
            let xresp = ui.interact(xr, id.with("clear"), Sense::click());
            let col = if xresp.hovered() {
                theme::TEXT
            } else {
                theme::TEXT_FAINT
            };
            icons::paint(&p, xr.shrink(6.0), Icon::Close, col);
            if xresp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                query.clear();
                clear = true;
                ui.memory_mut(|m| m.request_focus(id));
            }
        }
        (enter, clear)
    }

    fn topbar(&mut self, ui: &mut egui::Ui, snap: &Snap) {
        let title = if self.queue_open {
            "Hàng đợi"
        } else {
            match self.view {
                View::Home => "Trang chủ",
                View::Search => "Tìm kiếm",
                View::Library => "Thư viện",
                View::Favorites => "Yêu thích",
                View::Queue => "Hàng đợi",
                View::History => "Đã nghe",
                View::NowPlaying => "Đang phát",
                View::Settings => "Cài đặt",
            }
        };
        let subtitle: String = match self.view {
            View::Home => "Đề xuất dành riêng cho bạn".to_string(),
            View::Search => "Audius · YouTube · SoundCloud".to_string(),
            View::Library => "Playlist của bạn".to_string(),
            View::Favorites => {
                if snap.favorites.is_empty() {
                    "Chưa có bài nào".to_string()
                } else {
                    format!("{} bài hát", snap.favorites.len())
                }
            }
            View::Queue => format!("{} bài trong hàng đợi", snap.queue_len),
            View::History => {
                if snap.history_len == 0 {
                    "Lịch sử phát gần đây".to_string()
                } else {
                    format!("{} bài đã nghe", snap.history_len)
                }
            }
            View::NowPlaying => match &snap.track {
                Some(t) => format!("{} · {}", t.artist, t.source.label()),
                None => "Chưa phát bài nào".to_string(),
            },
            View::Settings => "Công cụ, tài khoản và tùy chọn".to_string(),
        };
        let subtitle = subtitle.as_str();
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(
                    RichText::new(title)
                        .font(theme::font_m(21.0))
                        .color(theme::TEXT),
                );
                ui.label(
                    RichText::new(subtitle)
                        .font(theme::font(12.0))
                        .color(theme::TEXT_FAINT),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.view == View::NowPlaying {
                    if widgets::button_ex(
                        ui,
                        "Thu gọn",
                        Some(Icon::ChevronDown),
                        widgets::Btn::Ghost,
                        32.0,
                        true,
                    )
                    .clicked()
                    {
                        self.close_now_playing();
                    }
                    let ly_label = if self.now_playing_lyrics {
                        "Ẩn lời"
                    } else {
                        "Hiện lời"
                    };
                    if widgets::button_ex(
                        ui,
                        ly_label,
                        Some(Icon::Music),
                        if self.now_playing_lyrics {
                            widgets::Btn::Primary
                        } else {
                            widgets::Btn::Secondary
                        },
                        32.0,
                        snap.track.is_some(),
                    )
                    .clicked()
                    {
                        self.now_playing_lyrics = !self.now_playing_lyrics;
                    }
                }
                if self.view == View::Home
                    && widgets::icon_button(ui, Icon::Refresh, "Làm mới đề xuất", false, 36.0)
                {
                    if !self.home_loading {
                        self.load_home();
                    }
                }
            });
        });
        if self.view != View::Search && self.view != View::NowPlaying {
            ui.add_space(6.0);
            let id = ui.make_persistent_id("global_search");
            let home = self.view == View::Home;
            let width = if home {
                ui.available_width()
            } else {
                ui.available_width().clamp(220.0, 360.0)
            };
            let height = if home { 44.0 } else { 38.0 };
            let (enter, clear) = Self::search_field(
                ui,
                width,
                height,
                &mut self.query,
                self.search_focus,
                id,
                "Tìm bài hát, nghệ sĩ hoặc dán link…",
            );
            self.search_focus = false;
            if enter && !self.query.trim().is_empty() {
                self.view = View::Search;
                self.search_focus = true;
                self.search();
            } else if clear {
                self.results.clear();
                self.searching = false;
            }
        }
        ui.add_space(4.0);
    }

    // ---------- Playback bar ----------

    fn play_button(ui: &mut egui::Ui, playing: bool, loading: bool) -> egui::Response {
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), Sense::click());
        let t = ui
            .ctx()
            .animate_bool_with_time(resp.id.with("hov"), resp.hovered(), 0.12);
        let pressed = resp.is_pointer_button_down_on();
        let p = ui.painter().clone();
        if loading {
            p.circle_filled(rect.center(), 20.0, theme::alpha(theme::ACCENT, 44));
            ui.put(rect.shrink(9.0), egui::Spinner::new().size(22.0));
            return resp;
        }
        // Subtle glow/shadow under the primary transport button
        p.circle_filled(
            rect.center() + egui::vec2(0.0, 2.0),
            20.5 + t * 1.5,
            theme::alpha(theme::ACCENT, (24.0 + t * 28.0) as u8),
        );
        let bg = theme::mix(theme::ACCENT, theme::ACCENT_HI, t * 0.85);
        let bg = if pressed {
            theme::mix(bg, theme::ACCENT_LO, 0.25)
        } else {
            bg
        };
        let r = if pressed { 18.8 } else { 19.6 + t * 0.6 };
        p.circle_filled(rect.center(), r, bg);
        let mut icon_rect = rect.shrink(11.0);
        if !playing {
            // Optical center for play triangle
            icon_rect = icon_rect.translate(egui::vec2(1.2, 0.0));
        }
        icons::paint(
            &p,
            icon_rect,
            if playing { Icon::Pause } else { Icon::Play },
            theme::ON_ACCENT,
        );
        resp.on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(if playing {
                "Tạm dừng (Space)"
            } else {
                "Phát (Space)"
            })
    }

    fn player_bar(&mut self, ui: &mut egui::Ui, snap: &Snap) {
        let total = ui.available_width();
        let h = ui.available_height();
        let panel_rect = ui.max_rect().expand2(egui::vec2(18.0, 0.0));
        let p_top = panel_rect.top();

        // Click anywhere on the bar (except interactive buttons/sliders) to open/close Now Playing card.
        let bar_resp = ui.interact(panel_rect, ui.id().with("player_bar_open"), Sense::click());
        let bar_hov =
            ui.ctx()
                .animate_bool_with_time(ui.id().with("bar_bg_hov"), bar_resp.hovered(), 0.14);
        if bar_hov > 0.01 {
            ui.painter().rect_filled(
                panel_rect,
                CornerRadius::ZERO,
                theme::alpha(theme::HOVER, (bar_hov * 42.0) as u8),
            );
        }
        ui.painter().line_segment(
            [
                Pos2::new(panel_rect.left(), p_top),
                Pos2::new(panel_rect.right(), p_top),
            ],
            Stroke::new(1.0_f32, theme::LINE),
        );
        if bar_resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }

        let mut control_interacted = false;

        // Equal side columns keep the transport cluster dead-centre in the window.
        let side_w = (total * 0.27).clamp(220.0, 340.0);
        let right_w = side_w;
        let mid_w = (total - side_w - right_w - 24.0).max(300.0);

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;

            // ----- left: cover + track info + heart -----
            ui.allocate_ui_with_layout(
                egui::vec2(side_w, h),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_min_width(side_w);
                    ui.spacing_mut().item_spacing.x = 12.0;

                    let (crect, _) = ui.allocate_exact_size(egui::vec2(56.0, 56.0), Sense::hover());
                    let seed = snap
                        .track
                        .as_ref()
                        .map(|t| theme::hash_str(&t.title))
                        .unwrap_or(7);
                    self.art.paint(
                        ui,
                        crect,
                        snap.track.as_ref().and_then(|t| t.art_url.as_deref()),
                        seed,
                        theme::R_MD,
                    );
                    ui.painter().rect_stroke(
                        crect,
                        CornerRadius::same(theme::R_MD),
                        Stroke::new(1.0_f32, theme::alpha(egui::Color32::WHITE, 22)),
                        StrokeKind::Inside,
                    );
                    if bar_hov > 0.05 {
                        ui.painter().rect_filled(
                            crect,
                            CornerRadius::same(theme::R_MD),
                            theme::alpha(egui::Color32::BLACK, (bar_hov * 115.0) as u8),
                        );
                        let expand_ic = if self.view == View::NowPlaying {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronUp
                        };
                        icons::paint(
                            ui.painter(),
                            crect.shrink(17.0),
                            expand_ic,
                            theme::alpha(egui::Color32::WHITE, (bar_hov * 235.0) as u8),
                        );
                    }

                    let text_w = (side_w - 56.0 - 16.0).max(120.0);
                    ui.vertical(|ui| {
                        ui.set_max_width(text_w);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        match &snap.track {
                            Some(t) => {
                                widgets::marquee_label(
                                    ui,
                                    text_w,
                                    &t.title,
                                    theme::font_m(13.5),
                                    theme::TEXT,
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&t.artist)
                                            .font(theme::font(12.0))
                                            .color(theme::TEXT_DIM),
                                    )
                                    .truncate()
                                    .selectable(false),
                                );
                                let note = snap.status.note;
                                let label = if note.is_empty() {
                                    t.source.label().to_string()
                                } else {
                                    format!("{} · {}", t.source.label(), note)
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(label)
                                            .font(theme::font_m(10.5))
                                            .color(theme::source_color(t.source)),
                                    )
                                    .truncate()
                                    .selectable(false),
                                );
                            }
                            None => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new("Chưa phát bài nào")
                                            .font(theme::font_m(13.0))
                                            .color(theme::TEXT_FAINT),
                                    )
                                    .selectable(false),
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new("Chọn bài để bắt đầu")
                                            .font(theme::font(11.5))
                                            .color(theme::alpha(theme::TEXT_FAINT, 150)),
                                    )
                                    .selectable(false),
                                );
                            }
                        }
                    });
                },
            );

            // ----- middle: symmetric transport controls + seek bar -----
            ui.allocate_ui_with_layout(
                egui::vec2(mid_w, h),
                Layout::top_down(Align::Center),
                |ui| {
                    ui.set_width(mid_w);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    // Transport (40) + gap (5) + seek (20) = 65 -> center vertically in h
                    ui.add_space(((h - 65.0) / 2.0).max(4.0));

                    ui.allocate_ui_with_layout(
                        egui::vec2(mid_w, 40.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            // Symmetric 5-button cluster: 32 + 34 + 40 + 34 + 32 + 8*4 = 204
                            let group_w = 204.0;
                            let pad = ((mid_w - group_w) / 2.0).max(0.0);
                            if pad > 0.0 {
                                ui.add_space(pad);
                            }

                            if widgets::bar_icon_button(
                                ui,
                                Icon::Shuffle,
                                "Trộn bài",
                                snap.shuffle,
                                32.0,
                            ) {
                                control_interacted = true;
                                self.send(Cmd::ToggleShuffle);
                            }
                            if widgets::bar_icon_button(
                                ui,
                                Icon::Prev,
                                "Bài trước (Ctrl+←)",
                                false,
                                34.0,
                            ) {
                                control_interacted = true;
                                self.send(Cmd::Prev);
                            }
                            let pr =
                                Self::play_button(ui, snap.status.playing, snap.status.loading);
                            if pr.clicked() {
                                control_interacted = true;
                                self.send(Cmd::Toggle);
                            }
                            let has_track = snap.track.is_some();
                            if widgets::bar_icon_button_ex(
                                ui,
                                Icon::Next,
                                "Bài tiếp (Ctrl+→)",
                                false,
                                34.0,
                                has_track,
                            )
                            .clicked()
                            {
                                control_interacted = true;
                                self.send(Cmd::Next);
                            }
                            let repeat_on = snap.repeat != Repeat::Off;
                            let ric = if snap.repeat == Repeat::One {
                                Icon::RepeatOne
                            } else {
                                Icon::Repeat
                            };
                            if widgets::bar_icon_button(
                                ui,
                                ric,
                                "Lặp: tắt → tất cả → một bài",
                                repeat_on,
                                32.0,
                            ) {
                                control_interacted = true;
                                self.send(Cmd::CycleRepeat);
                            }
                        },
                    );

                    ui.add_space(5.0);

                    let seek_total_w = mid_w.min(600.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(mid_w, 20.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let seek_pad = ((mid_w - seek_total_w) / 2.0).max(0.0);
                            if seek_pad > 0.0 {
                                ui.add_space(seek_pad);
                            }
                            let dur = snap.status.duration_ms;
                            let pos = self
                                .seek_drag
                                .unwrap_or(snap.status.position_ms.min(dur.max(1)) as f32);

                            ui.allocate_ui_with_layout(
                                egui::vec2(38.0, 20.0),
                                Layout::right_to_left(Align::Center),
                                |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(fmt_time(pos as u64))
                                                .font(theme::font(11.0))
                                                .color(theme::TEXT_DIM),
                                        )
                                        .selectable(false),
                                    );
                                },
                            );

                            let bar_w = (seek_total_w - 38.0 * 2.0 - 16.0).max(120.0);
                            if let Some(ev) = widgets::seek_bar(
                                ui,
                                bar_w,
                                pos,
                                dur as f32,
                                dur > 0 && snap.track.is_some(),
                            ) {
                                control_interacted = true;
                                match ev {
                                    SeekOut::Drag(v) => self.seek_drag = Some(v),
                                    SeekOut::Seek(v) => {
                                        self.seek_drag = None;
                                        self.send(Cmd::Seek(v as u64));
                                    }
                                }
                            }

                            ui.allocate_ui_with_layout(
                                egui::vec2(38.0, 20.0),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(fmt_time(dur))
                                                .font(theme::font(11.0))
                                                .color(theme::TEXT_DIM),
                                        )
                                        .selectable(false),
                                    );
                                },
                            );
                        },
                    );
                },
            );

            // ----- right: [Volume] [Heart] [Lyrics (Music)] [Options (MoreVert)] -----
            let mut vol_btn_rect = Rect::NOTHING;
            let mut opt_btn_rect = Rect::NOTHING;
            ui.allocate_ui_with_layout(
                egui::vec2(right_w, h),
                Layout::right_to_left(Align::Center),
                |ui| {
                    ui.set_min_width(right_w);
                    ui.spacing_mut().item_spacing.x = 6.0;

                    // 4. Options (3 vertical dots) - rightmost
                    let opt_resp = widgets::bar_icon_button_ex(
                        ui,
                        Icon::MoreVert,
                        "Tùy chọn",
                        self.options_popup_open || self.queue_open,
                        34.0,
                        true,
                    );
                    opt_btn_rect = opt_resp.rect;
                    if opt_resp.clicked() {
                        control_interacted = true;
                        self.options_popup_open = !self.options_popup_open;
                        self.volume_popup_open = false;
                    }

                    // 3. Lyrics (Music note icon)
                    let lyrics_active = self.view == View::NowPlaying && self.now_playing_lyrics;
                    if widgets::bar_icon_button(ui, Icon::Music, "Lời bài hát", lyrics_active, 34.0)
                    {
                        control_interacted = true;
                        self.open_lyrics();
                    }

                    // 2. Heart (Favorite)
                    let heart_resp = widgets::bar_icon_button_ex(
                        ui,
                        if snap.fav {
                            Icon::HeartFill
                        } else {
                            Icon::Heart
                        },
                        "Yêu thích",
                        snap.fav,
                        34.0,
                        snap.track.is_some(),
                    );
                    if heart_resp.clicked() {
                        control_interacted = true;
                        if let Some(t) = &snap.track {
                            self.send(Cmd::ToggleFavorite(t.clone()));
                        }
                    }

                    // 1. Volume icon (click to open vertical slider upward)
                    let vol_icon = if self.settings.volume <= 0.001 {
                        Icon::Mute
                    } else if self.settings.volume < 0.5 {
                        Icon::VolumeLow
                    } else {
                        Icon::Volume
                    };
                    let vol_resp = widgets::bar_icon_button_ex(
                        ui,
                        vol_icon,
                        "Âm lượng",
                        self.volume_popup_open,
                        34.0,
                        true,
                    );
                    vol_btn_rect = vol_resp.rect;
                    if vol_resp.hovered() {
                        let scroll = ui.ctx().input(|i| i.raw_scroll_delta.y);
                        if scroll.abs() > 0.1 {
                            self.muted_volume = None;
                            self.set_volume(self.settings.volume + scroll * 0.001);
                        }
                    }
                    if vol_resp.clicked() {
                        control_interacted = true;
                        self.volume_popup_open = !self.volume_popup_open;
                        self.options_popup_open = false;
                    }
                },
            );

            // Vertical Volume Popup (opens upward above speaker icon)
            if self.volume_popup_open && vol_btn_rect != Rect::NOTHING {
                let pop_w = 48.0;
                let pop_h = 178.0;
                let pop_pos = Pos2::new(
                    (vol_btn_rect.center().x - pop_w * 0.5).max(8.0),
                    (vol_btn_rect.top() - pop_h - 10.0).max(8.0),
                );
                let pop_resp = egui::Area::new(egui::Id::new("bar_volume_popup"))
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
                                color: egui::Color32::from_rgba_unmultiplied(0, 0, 0, 140),
                            })
                            .inner_margin(Margin::symmetric(8, 10))
                            .show(ui, |ui| {
                                ui.set_width(pop_w - 16.0);
                                ui.vertical_centered(|ui| {
                                    let mut v = self.settings.volume;
                                    ui.label(
                                        RichText::new(format!("{}%", (v * 100.0).round() as u32))
                                            .font(theme::font_m(11.0))
                                            .color(theme::TEXT_DIM),
                                    );
                                    ui.add_space(4.0);
                                    if widgets::vertical_volume_bar(ui, 106.0, &mut v) {
                                        self.muted_volume = None;
                                        self.set_volume(v);
                                    }
                                    ui.add_space(4.0);
                                    let m_ic = if self.settings.volume <= 0.001 {
                                        Icon::Mute
                                    } else {
                                        Icon::Volume
                                    };
                                    if widgets::bar_icon_button(
                                        ui,
                                        m_ic,
                                        "Tắt / bật tiếng",
                                        self.settings.volume <= 0.001,
                                        26.0,
                                    ) {
                                        self.toggle_mute();
                                    }
                                });
                            });
                    })
                    .response;
                if ui.ctx().input(|i| i.pointer.any_click()) {
                    if let Some(pos) = ui.ctx().input(|i| i.pointer.interact_pos()) {
                        if !pop_resp.rect.contains(pos) && !vol_btn_rect.contains(pos) {
                            self.volume_popup_open = false;
                        }
                    }
                }
            }

            // Options Popup (3 vertical dots)
            if self.options_popup_open && opt_btn_rect != Rect::NOTHING {
                let pop_w = 200.0;
                let pop_h = if snap.track.is_some() { 126.0 } else { 52.0 };
                let pop_pos = Pos2::new(
                    (opt_btn_rect.right() - pop_w).max(8.0),
                    (opt_btn_rect.top() - pop_h - 10.0).max(8.0),
                );
                let pop_resp = egui::Area::new(egui::Id::new("bar_options_popup"))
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
                                color: egui::Color32::from_rgba_unmultiplied(0, 0, 0, 140),
                            })
                            .inner_margin(Margin::same(6))
                            .show(ui, |ui| {
                                ui.set_width(pop_w - 12.0);
                                ui.spacing_mut().item_spacing.y = 4.0;
                                let q_label = if self.queue_open {
                                    "Đóng hàng đợi"
                                } else {
                                    "Mở hàng đợi"
                                };
                                if widgets::button_ex(
                                    ui,
                                    q_label,
                                    Some(Icon::Queue),
                                    widgets::Btn::Ghost,
                                    32.0,
                                    true,
                                )
                                .clicked()
                                {
                                    self.queue_open = !self.queue_open;
                                    self.options_popup_open = false;
                                }
                                if let Some(t) = &snap.track {
                                    if widgets::button_ex(
                                        ui,
                                        "Sao chép link",
                                        Some(Icon::Check),
                                        widgets::Btn::Ghost,
                                        32.0,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        ui.ctx().copy_text(t.url.clone());
                                        self.toast(ToastKind::Ok, "Đã sao chép link bài hát");
                                        self.options_popup_open = false;
                                    }
                                    if widgets::button_ex(
                                        ui,
                                        "Mở trong trình duyệt",
                                        Some(Icon::External),
                                        widgets::Btn::Ghost,
                                        32.0,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        let _ = open::that(&t.url);
                                        self.options_popup_open = false;
                                    }
                                }
                            });
                    })
                    .response;
                if ui.ctx().input(|i| i.pointer.any_click()) {
                    if let Some(pos) = ui.ctx().input(|i| i.pointer.interact_pos()) {
                        if !pop_resp.rect.contains(pos) && !opt_btn_rect.contains(pos) {
                            self.options_popup_open = false;
                        }
                    }
                }
            }
        });

        if bar_resp.clicked() && !control_interacted {
            self.open_now_playing();
        }

        if snap.status.playing {
            // Smooth 30fps when the spinning disc is visible, 8fps otherwise.
            let ms = if self.view == View::NowPlaying {
                33
            } else {
                125
            };
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(ms));
        }
    }

    fn snapshot(&mut self) -> Snap {
        let s = lock(&self.shared);
        if let Some(m) = &mut self.media {
            m.update(&s);
        }
        let lib = &s.library;
        let track = lib.queue.current().cloned();
        Snap {
            fav: track.as_ref().is_some_and(|t| lib.is_favorite(t)),
            status: s.status.clone(),
            shuffle: lib.queue.shuffle,
            repeat: lib.queue.repeat,
            favorites: lib.favorites.clone(),
            queue: if self.queue_open || self.view == View::Queue {
                lib.queue.tracks.clone()
            } else {
                Vec::new()
            },
            current: lib.queue.current_index(),
            history: if self.view == View::History {
                lib.history.clone()
            } else {
                Vec::new()
            },
            history_len: lib.history.len(),
            recent: lib.history.iter().take(12).cloned().collect(),
            queue_len: lib.queue.tracks.len(),
            track,
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        // Handle system tray commands first (even while hidden).
        while let Some(cmd) = self.tray.try_recv() {
            match cmd {
                crate::tray::TrayCmd::Show => {
                    self.hidden_to_tray = false;
                    self.ui_hidden.store(false, std::sync::atomic::Ordering::Relaxed);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    ctx.request_repaint();
                }
                crate::tray::TrayCmd::TogglePlay => self.send(Cmd::Toggle),
                crate::tray::TrayCmd::Next => self.send(Cmd::Next),
                crate::tray::TrayCmd::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }

        // Intercept window close -> hide to tray when enabled.
        if self.settings.close_to_tray
            && !self.quitting
            && ctx.input(|i| i.viewport().close_requested())
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.hidden_to_tray = true;
            self.ui_hidden.store(true, std::sync::atomic::Ordering::Relaxed);
        }

        self.receive();

        // While hidden in tray: skip texture decoding, animations and UI layout
        // to minimize RAM and CPU usage. Only keep media metadata & playback alive.
        if self.hidden_to_tray {
            let s = lock(&self.shared);
            if let Some(m) = &mut self.media {
                m.update(&s);
            }
            return;
        }

        widgets::update_keyboard_nav(ctx);
        self.art.poll(ctx);
        let snap = self.snapshot();
        self.keyboard(ctx, &snap.status);
        let now = ctx.input(|i| i.time);
        if snap.status.playing {
            if let Some(prev) = self.disc_last_time {
                let dt = (now - prev).clamp(0.0, 0.1) as f32;
                self.disc_angle = (self.disc_angle + dt * 0.52) % std::f32::consts::TAU;
            }
            self.disc_last_time = Some(now);
        } else {
            self.disc_last_time = None;
        }
        if self.view == View::NowPlaying {
            if let Some(t) = snap.track.clone() {
                if self.now_playing_lyrics {
                    self.ensure_lyrics(&t);
                } else if self.lyrics_key.as_ref() != Some(&(t.source, t.id.clone())) {
                    self.lyrics_key = None;
                    self.lyrics_state = LyricsState::Idle;
                    self.lyrics_scroll_line = None;
                }
            } else if self.lyrics_key.is_some() {
                self.lyrics_key = None;
                self.lyrics_state = LyricsState::Idle;
                self.lyrics_scroll_line = None;
            }
        }

        // Bottom playback bar
        egui::TopBottomPanel::bottom("player")
            .exact_height(theme::PLAYER_H)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_RAISED)
                    .inner_margin(Margin::symmetric(18, 0)),
            )
            .show(ctx, |ui| {
                self.player_bar(ui, &snap);
            });

        // Navigation rail
        self.sidebar(ctx, &snap);

        // Content
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(Margin {
                left: 28,
                right: 28,
                top: 12,
                bottom: 8,
            }))
            .show(ctx, |ui| {
                self.topbar(ui, &snap);
                let max_w = theme::CONTENT_MAX.min(ui.available_width());
                let pad = ((ui.available_width() - max_w) / 2.0).max(0.0);
                if pad > 1.0 {
                    // Keep content readable on wide windows without collapsing the
                    // page height (a horizontal wrapper would clip the scroll area).
                    ui.with_layout(Layout::top_down(Align::Center), |ui| {
                        ui.set_width(max_w);
                        ui.add_space(4.0);
                        self.page(ui, &snap);
                    });
                } else {
                    ui.add_space(4.0);
                    self.page(ui, &snap);
                }
            });

        if self.queue_open {
            self.queue_drawer(ctx, &snap);
        }

        let now = ctx.input(|i| i.time);
        widgets::toasts_ui(ctx, &mut self.toasts, now);
        if self.debounce_pending {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_settings();
        let (done_tx, done_rx) = channel();
        self.send(Cmd::Quit(done_tx));
        let _ = done_rx.recv_timeout(std::time::Duration::from_secs(2));
    }
}

fn search_provider_with_timeout(
    src: Source,
    q: &str,
    st: &store::Settings,
    timeout: std::time::Duration,
) -> Result<Vec<Track>, anyhow::Error> {
    let (tx, rx) = std::sync::mpsc::channel();
    let q = q.to_string();
    let st = st.clone();
    std::thread::spawn(move || {
        let _ = tx.send(recommend::search_one(src, &q, &st));
    });
    match rx.recv_timeout(timeout) {
        Ok(r) => r,
        Err(_) => Err(anyhow::anyhow!("Hết thời gian tìm kiếm")),
    }
}
