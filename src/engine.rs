//! Playback controller on its own thread. It owns the queue, so tracks keep
//! advancing while the window is minimised. The UI and media keys send `Cmd`s.
use crate::model::{Source, Track};
use crate::queue::Repeat;
use crate::recommend;
use crate::spotify::{self, PlayerEvent};
use crate::store::{self, Library, Settings};
use crate::stream::{FirstByteHook, HttpStream};
use crate::{archive, jamendo, websearch};
use crate::ytdlp::{self, Resolved};
use anyhow::{Context, Result, anyhow};
use rodio::{Decoder, OutputStream, OutputStreamBuilder, Sink, Source as _};
use std::collections::HashMap;
use std::io::BufReader;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

type BoxSource = Box<dyn rodio::Source<Item = f32> + Send>;

struct MatchCacheEntry {
    at: Instant,
    url: String,
}

static MATCH_CACHE: OnceLock<Mutex<HashMap<String, MatchCacheEntry>>> = OnceLock::new();

pub enum Cmd {
    PlayList(Vec<Track>, usize),
    Jump(usize),
    Toggle,
    Play,
    Pause,
    Stop,
    Next,
    Prev,
    Seek(u64),
    SetVolume(f32),
    ToggleShuffle,
    CycleRepeat,
    Enqueue(Track),
    PlayNext(Track),
    Remove(usize),
    ClearQueue,
    ToggleFavorite(Track),
    Dislike(Track),
    MoreSimilar,
    Settings(Settings),
    ResetSpotify,
    StartRadio(Track),
    /// Re-route playback to another output endpoint (`None` = system default).
    SetOutputDevice(Option<String>),
    /// Rebuild the output stream on the same endpoint (used by diagnostics and
    /// after a device error card).
    RestartOutput,
    // Internal
    AudioEvent(AudioEvent),
    OutputMoved(OutputMoved),
    Notice(String),
    AutoMore(u64, Result<Vec<Track>>),
    AutoAppend(u64, Result<Vec<Track>>),
    PreDecoded((Source, String), Ready),
    Ready(u64, Result<Ready>),
    Spotify(u64, PlayerEvent),
    Quit(Sender<()>),
}

pub enum Ready {
    Audio {
        source: BoxSource,
        note: &'static str,
        duration_ms: u64,
    },
    Spotify,
}

/// A stream error or a lost endpoint, reported from the audio thread.
#[derive(Clone, Debug)]
pub enum AudioEvent {
    /// The OS reported an error on the open stream (e.g. headset unplugged).
    StreamError(String),
}

/// Result of a quiet background re-route: the track and where it should resume.
#[derive(Debug)]
pub struct OutputMoved {
    pub track: (Source, String),
    pub position_ms: u64,
    pub note: String,
    pub error: Option<String>,
}

#[derive(Default, Clone)]
pub struct Diag {
    pub resolve_ms: u64,
    pub first_byte_ms: u64,
    pub decoder_ready_ms: u64,
    pub playback_started_ms: u64,
    pub recent_errors: Vec<String>,
}

#[derive(Default, Clone)]
pub struct Status {
    pub playing: bool,
    pub loading: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub error: Option<String>,
    /// How the current track is being played.
    pub note: &'static str,
}

#[derive(Default)]
pub struct State {
    pub library: Library,
    pub status: Status,
    pub diag: Diag,
}

pub type Shared = Arc<Mutex<State>>;
pub type Notify = Arc<dyn Fn() + Send + Sync>;

pub fn lock(s: &Shared) -> MutexGuard<'_, State> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(PartialEq)]
enum Backend {
    None,
    Sink,
    Spotify,
}

struct Engine {
    tx: Sender<Cmd>,
    shared: Shared,
    settings: Settings,
    output: Option<OutputStream>,
    /// Endpoint key the open stream is bound to (see `crate::audio`). `None`
    /// while no stream is open.
    output_key: Option<String>,
    /// Last default-endpoint sample, for hot-plug detection.
    default_watch: crate::audio::DefaultWatcher,
    /// Set while a rebuild is in flight, so the tick does not advance the queue.
    restoring: bool,
    sink: Option<Sink>,
    spotify: Arc<Mutex<Option<spotify::Connection>>>,
    backend: Backend,
    /// Incremented for every load; stale results are ignored.
    generation: u64,
    load_started: Option<Instant>,
    cancel: Arc<AtomicBool>,
    pre_resolve_cancel: Arc<AtomicBool>,
    pre_resolved_key: Option<(Source, String)>,
    pre_decode_cancel: Arc<AtomicBool>,
    pre_decoded_key: Option<(Source, String)>,
    prepared_next: Option<((Source, String), Ready)>,
    auto_prefetch_for: Option<(Source, String)>,
    listen_recorded: bool,
    failures: u32,
    want_playing: bool,
    playback_timed: bool,
    spotify_deadline: Option<Instant>,
    notify: Notify,
}

pub fn start(shared: Shared, settings: Settings, notify: Notify) -> Sender<Cmd> {
    let (tx, rx) = channel();
    let engine_tx = tx.clone();
    std::thread::spawn(move || {
        let mut queue = std::mem::take(&mut lock(&shared).library.queue);
        queue.set_shuffle(queue.shuffle);
        lock(&shared).library.queue = queue;
        Engine {
            tx: engine_tx,
            shared,
            settings,
            output: None,
            output_key: None,
            default_watch: Default::default(),
            restoring: false,
            sink: None,
            spotify: Arc::default(),
            backend: Backend::None,
            generation: 0,
            load_started: None,
            cancel: Arc::default(),
            pre_resolve_cancel: Arc::default(),
            pre_resolved_key: None,
            pre_decode_cancel: Arc::default(),
            pre_decoded_key: None,
            prepared_next: None,
            auto_prefetch_for: None,
            listen_recorded: false,
            failures: 0,
            want_playing: false,
            playback_timed: false,
            spotify_deadline: None,
            notify,
        }
        .run(rx);
    });
    tx
}

fn gain(volume: f32) -> f32 {
    volume.clamp(0.0, 1.0).powi(3)
}

fn decoder<R: std::io::Read + std::io::Seek + Send + Sync + 'static>(
    data: R,
    len: u64,
    ext: &str,
) -> Result<BoxSource> {
    let d = Decoder::builder()
        .with_data(data)
        .with_byte_len(len)
        .with_seekable(true)
        .with_hint(ext)
        .build()
        .context("Không giải mã được âm thanh")?;
    Ok(Box::new(d))
}

fn ext_from_content_type(ct: &str, url: &str) -> String {
    let ct = ct.to_ascii_lowercase();
    if ct.contains("mp4") || ct.contains("m4a") || ct.contains("aac") {
        "m4a".to_string()
    } else if ct.contains("ogg") || ct.contains("opus") || ct.contains("vorbis") {
        "ogg".to_string()
    } else if ct.contains("wav") {
        "wav".to_string()
    } else if ct.contains("flac") {
        "flac".to_string()
    } else {
        let u = url.to_ascii_lowercase();
        if u.contains(".m4a") || u.contains(".mp4") || u.contains("mp4") {
            "m4a".to_string()
        } else if u.contains(".ogg") || u.contains(".opus") {
            "ogg".to_string()
        } else if u.contains(".wav") {
            "wav".to_string()
        } else if u.contains(".flac") {
            "flac".to_string()
        } else {
            "mp3".to_string()
        }
    }
}

/// Records the first real audio byte at the moment the stream worker receives it.
fn first_byte_hook(
    cancel: Arc<AtomicBool>,
    load_started: Instant,
    shared: Shared,
) -> FirstByteHook {
    Box::new(move || {
        if !cancel.load(Ordering::Relaxed) {
            let ms = load_started.elapsed().as_millis() as u64;
            crate::diagnostics::log("stream", format!("Nhận byte đầu tiên sau {ms} ms"));
            let mut st = lock(&shared);
            st.diag.first_byte_ms = ms;
        }
    })
}

fn open_resolved(
    resolved: Resolved,
    cancel: &Arc<AtomicBool>,
    load_started: Instant,
    shared: &Shared,
) -> Result<BoxSource> {
    match resolved {
        Resolved::Http {
            url,
            headers,
            ext,
            ..
        } => {
            let hook = first_byte_hook(cancel.clone(), load_started, shared.clone());
            let s = HttpStream::open_with_hook(url.clone(), headers, cancel.clone(), Some(hook))?;
            let len = s.len;
            let out = decoder(BufReader::new(s), len, &ext)?;
            if !cancel.load(Ordering::Relaxed) {
                let ms = load_started.elapsed().as_millis() as u64;
                crate::diagnostics::log(
                    "decode",
                    format!("Giải mã sẵn sàng sau {ms} ms (định dạng: {ext})"),
                );
                let mut st = lock(shared);
                st.diag.decoder_ready_ms = ms;
            }
            Ok(out)
        }
        Resolved::File(path) => {
            let f = std::fs::File::open(&path)?;
            let len = f.metadata()?.len();
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("m4a");
            let out = decoder(BufReader::new(f), len, ext)?;
            if !cancel.load(Ordering::Relaxed) {
                let ms = load_started.elapsed().as_millis() as u64;
                crate::diagnostics::log(
                    "decode",
                    format!("Giải mã file đệm sẵn sàng sau {ms} ms (định dạng: {ext})"),
                );
                let mut st = lock(shared);
                st.diag.decoder_ready_ms = ms;
            }
            Ok(out)
        }
    }
}

/// Blocking: turn a web page into a decodable source.
fn open_audio(
    page_url: &str,
    cancel: Arc<AtomicBool>,
    load_started: Instant,
    shared: Shared,
) -> Result<(BoxSource, u64)> {
    let (resolved, duration_ms) = ytdlp::resolve(page_url, &cancel)?;
    if !cancel.load(Ordering::Relaxed) {
        let ms = load_started.elapsed().as_millis() as u64;
        crate::diagnostics::log("resolve", format!("Tìm link phát xong sau {ms} ms"));
        let mut s = lock(&shared);
        s.diag.resolve_ms = ms;
    }
    let first_err = match open_resolved(resolved.clone(), &cancel, load_started, &shared) {
        Ok(src) => return Ok((src, duration_ms)),
        Err(e) => e,
    };

    let msg = format!("{first_err:#}");
    let is_http_forbidden = msg.contains("HTTP 403") || msg.contains("HTTP 410");
    if !is_http_forbidden || cancel.load(Ordering::Relaxed) {
        return Err(first_err);
    }

    ytdlp::invalidate_cache(page_url);
    if cancel.load(Ordering::Relaxed) {
        return Err(first_err);
    }
    let is_yt = page_url.contains("youtube.com") || page_url.contains("youtu.be");
    if is_yt {
        if let Resolved::Http {
            ext,
            filesize,
            format_id,
            info_json,
            ..
        } = &resolved
        {
            if *filesize > 0 {
                if let Ok(cmd) =
                    ytdlp::pipe_from_info(info_json.as_deref(), format_id, page_url)
                {
                    crate::diagnostics::log(
                        "resolve",
                        "Stream tăng dần qua yt-dlp (--load-info-json) dự phòng cho HTTP 403…",
                    );
                    let hook = first_byte_hook(cancel.clone(), load_started, shared.clone());
                    if let Ok(s) =
                        HttpStream::open_command(cmd, *filesize, cancel.clone(), Some(hook))
                    {
                        let len = s.len;
                        if let Ok(src) = decoder(BufReader::new(s), len, ext) {
                            if !cancel.load(Ordering::Relaxed) {
                                let ms = load_started.elapsed().as_millis() as u64;
                                crate::diagnostics::log(
                                    "decode",
                                    format!("Giải mã luồng dự phòng xong sau {ms} ms ({ext})"),
                                );
                                let mut st = lock(&shared);
                                st.diag.decoder_ready_ms = ms;
                            }
                            return Ok((src, duration_ms));
                        }
                    }
                    if cancel.load(Ordering::Relaxed) {
                        return Err(first_err);
                    }
                }
            }
        }
    } else {
        crate::diagnostics::log("resolve", "Làm mới link phát từ yt-dlp sau HTTP 403/410…");
        let (fresh, fresh_dur) = ytdlp::resolve(page_url, &cancel)?;
        let dur = if duration_ms > 0 { duration_ms } else { fresh_dur };
        if let Ok(src) = open_resolved(fresh, &cancel, load_started, &shared) {
            return Ok((src, dur));
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(first_err);
        }
    }
    crate::diagnostics::log("resolve", "Tải đệm qua yt-dlp làm dự phòng cho HTTP 403…");
    let path = ytdlp::download_to_cache(page_url, &cancel)?;
    let src = open_resolved(Resolved::File(path), &cancel, load_started, &shared)?;
    Ok((src, duration_ms))
}

/// Audio for a catalogue-only track (Spotify without Premium): an exact
/// metadata match on YouTube, otherwise on SoundCloud.
fn matched_audio(
    t: &Track,
    cancel: Arc<AtomicBool>,
    load_started: Instant,
    shared: Shared,
) -> Result<(BoxSource, u64, &'static str)> {
    let q = format!("{} {}", t.artist, t.title);
    // Include the catalogue identity so two tracks with the same visible
    // metadata cannot share a stale resolved page.
    let key = format!(
        "{:?}|{}|{}|{}|{}",
        t.source, t.id, t.artist, t.title, t.duration_ms
    );
    let cache = MATCH_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let cached_page = {
        let mut cache = cache.lock().unwrap();
        cache.get_mut(&key).and_then(|hit| {
            if hit.at.elapsed() < Duration::from_secs(10 * 60) {
                hit.at = Instant::now();
                Some(hit.url.clone())
            } else {
                None
            }
        })
    };
    if let Some(page) = cached_page.clone() {
        match open_audio(&page, cancel.clone(), load_started, shared.clone()) {
            Ok((s, d)) => return Ok((s, d, "âm thanh đã lưu")),
            Err(_) => {
                cache.lock().unwrap().remove(&key);
            }
        }
    }
    let open_matched = |best: &Track, cancel: Arc<AtomicBool>| -> Result<(BoxSource, u64)> {
        if best.source == Source::SoundCloud {
            if let Ok(url) = websearch::soundcloud_audio_url(&best.id) {
                let hook = first_byte_hook(cancel.clone(), load_started, shared.clone());
                if let Ok(s) =
                    HttpStream::open_with_hook(url.clone(), vec![], cancel.clone(), Some(hook))
                {
                    let len = s.len;
                    let ext = ext_from_content_type(&s.content_type, &url);
                    if let Ok(src) = decoder(BufReader::new(s), len, &ext) {
                        return Ok((src, best.duration_ms));
                    }
                }
            }
        }
        open_audio(&best.url, cancel, load_started, shared.clone())
    };

    let mut first_err: Option<anyhow::Error> = None;
    // YouTube: fast web search first, then yt-dlp.
    for search in [
        websearch::youtube(&q),
        ytdlp::search(Source::YouTube, &q, 8),
    ] {
        if cancel.load(Ordering::Relaxed) {
            return Err(first_err
                .take()
                .unwrap_or_else(|| anyhow!("Đã hủy yêu cầu phát cũ")));
        }
        match search {
            Ok(found) => {
                if let Some(best) = ytdlp::best_match(&found, t) {
                    let best = best.clone();
                    let page = best.url.clone();
                    match open_matched(&best, cancel.clone()) {
                        Ok((s, d)) => {
                            let mut c = cache.lock().unwrap();
                            c.insert(
                                key.clone(),
                                MatchCacheEntry {
                                    at: Instant::now(),
                                    url: page,
                                },
                            );
                            if c.len() > 64 {
                                if let Some(k) =
                                    c.iter().min_by_key(|(_, e)| e.at).map(|(k, _)| k.clone())
                                {
                                    c.remove(&k);
                                }
                            }
                            return Ok((s, d, "âm thanh từ YouTube"));
                        }
                        Err(e) => {
                            if first_err.is_none() {
                                first_err = Some(e);
                            }
                        }
                    }
                }
            }
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(first_err
            .take()
            .unwrap_or_else(|| anyhow!("Đã hủy yêu cầu phát cũ")));
    }
    // SoundCloud fallback.
    for search in [
        websearch::soundcloud(&q),
        ytdlp::search(Source::SoundCloud, &q, 8),
    ] {
        if cancel.load(Ordering::Relaxed) {
            return Err(first_err
                .take()
                .unwrap_or_else(|| anyhow!("Đã hủy yêu cầu phát cũ")));
        }
        match search {
            Ok(found) => {
                if let Some(best) = ytdlp::best_match(&found, t) {
                    let best = best.clone();
                    let page = best.url.clone();
                    match open_matched(&best, cancel.clone()) {
                        Ok((s, d)) => {
                            let mut c = cache.lock().unwrap();
                            c.insert(
                                key.clone(),
                                MatchCacheEntry {
                                    at: Instant::now(),
                                    url: page,
                                },
                            );
                            if c.len() > 64 {
                                if let Some(k) =
                                    c.iter().min_by_key(|(_, e)| e.at).map(|(k, _)| k.clone())
                                {
                                    c.remove(&k);
                                }
                            }
                            return Ok((s, d, "âm thanh từ SoundCloud"));
                        }
                        Err(e) => {
                            if first_err.is_none() {
                                first_err = Some(e);
                            }
                        }
                    }
                }
            }
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }
    Err(first_err.unwrap_or_else(|| anyhow!("Không tìm thấy đúng bản nhạc")))
}

/// Persistent cache of an already opened stream per track, so a device
/// re-route can resume without resolving the URL again. A `BoxSource` cannot be
/// cloned, so the cached source is *moved out* of the cache and the entry is
/// re-filled by the next successful resolve or by the moved one.
struct StreamCacheEntry {
    at: Instant,
    source: BoxSource,
    note: &'static str,
    duration_ms: u64,
}

static STREAM_CACHE: OnceLock<Mutex<HashMap<(Source, String), StreamCacheEntry>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<(Source, String), StreamCacheEntry>> {
    STREAM_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn stream_cache_put(key: (Source, String), source: BoxSource, note: &'static str, duration_ms: u64) {
    let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= 8 {
        let oldest = guard
            .iter()
            .min_by_key(|(_, e)| e.at)
            .map(|(k, _)| k.clone());
        if let Some(k) = oldest {
            guard.remove(&k);
        }
    }
    guard.insert(
        key,
        StreamCacheEntry {
            at: Instant::now(),
            source,
            note,
            duration_ms,
        },
    );
}

/// Moves the cached decoder out; the caller plays it and puts it back.
fn take_stream(key: &(Source, String)) -> Option<(BoxSource, &'static str, u64)> {
    let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
    let fresh = guard
        .get(key)
        .is_some_and(|e| e.at.elapsed() < Duration::from_secs(30 * 60));
    if !fresh {
        guard.remove(key);
        return None;
    }
    guard.remove(key).map(|e| (e.source, e.note, e.duration_ms))
}

/// Re-open the current track on a freshly opened output stream, starting a
/// little before the position it reached (`resume_ms`). Used when the endpoint
/// changes; it tries a cached decoder first and falls back to a full resolve.
fn open_for_resume(
    track: &(Source, String),
    cancel: Arc<AtomicBool>,
    started: Instant,
    shared: Shared,
    resume_ms: u64,
) -> Result<(BoxSource, &'static str, u64)> {
    if let Some((mut src, note, duration_ms)) = take_stream(track) {
        if resume_ms > 0 {
            src.try_seek(Duration::from_millis(resume_ms))
                .map_err(|e| anyhow!("Không tua được luồng đệm: {e}"))?;
        }
        crate::diagnostics::log("audio", "Phát tiếp từ luồng đệm trên thiết bị mới");
        // Put it back so the next device change is just as quick.
        stream_cache_put(track.clone(), src, note, duration_ms);
        return match take_stream(track) {
            Some((src, note, duration_ms)) => Ok((src, note, duration_ms)),
            None => Err(anyhow!("Không lấy lại được luồng đệm")),
        };
    }
    let full = lock(&shared).library.queue.current().cloned();
    let Some(t) = full.filter(|t| (t.source, t.id.clone()) == *track) else {
        return Err(anyhow!("Bài đang phát không còn trong hàng đợi"));
    };
    let ready = open_non_spotify(&t, cancel.clone(), started, shared, "")?;
    let Ready::Audio { mut source, note, duration_ms } = ready else {
        return Err(anyhow!("Không dựng lại được luồng phát"));
    };
    if resume_ms > 0 {
        source
            .try_seek(Duration::from_millis(resume_ms))
            .map_err(|e| anyhow!("Không tua được luồng phát: {e}"))?;
    }
    Ok((source, note, duration_ms))
}

fn open_non_spotify(
    track: &Track,
    cancel: Arc<AtomicBool>,
    load_started: Instant,
    shared: Shared,
    jamendo_cid: &str,
) -> Result<Ready> {
    if track.source == Source::Audius {
        let hook = first_byte_hook(cancel.clone(), load_started, shared.clone());
        let s = HttpStream::open_with_hook(track.url.clone(), vec![], cancel.clone(), Some(hook))?;
        let len = s.len;
        let ext = ext_from_content_type(&s.content_type, &track.url);
        let src = decoder(BufReader::new(s), len, &ext)?;
        if !cancel.load(Ordering::Relaxed) {
            let ms = load_started.elapsed().as_millis() as u64;
            crate::diagnostics::log(
                "decode",
                format!("Giải mã trực tiếp Audius xong sau {ms} ms ({ext})"),
            );
            let mut st = lock(&shared);
            st.diag.decoder_ready_ms = ms;
            st.diag.resolve_ms = 0;
        }
        Ok(Ready::Audio {
            source: src,
            note: "trực tiếp từ Audius",
            duration_ms: track.duration_ms,
        })
    } else if track.source == Source::Jamendo {
        let url = jamendo::resolve_stream_url(jamendo_cid, &track.id, &track.url)?;
        if !cancel.load(Ordering::Relaxed) {
            let mut st = lock(&shared);
            st.diag.resolve_ms = load_started.elapsed().as_millis() as u64;
        }
        let hook = first_byte_hook(cancel.clone(), load_started, shared.clone());
        let s = HttpStream::open_with_hook(url.clone(), vec![], cancel.clone(), Some(hook))?;
        let len = s.len;
        let ext = ext_from_content_type(&s.content_type, &url);
        let src = decoder(BufReader::new(s), len, &ext)?;
        if !cancel.load(Ordering::Relaxed) {
            let ms = load_started.elapsed().as_millis() as u64;
            crate::diagnostics::log(
                "decode",
                format!("Giải mã trực tiếp Jamendo xong sau {ms} ms ({ext})"),
            );
            let mut st = lock(&shared);
            st.diag.decoder_ready_ms = ms;
        }
        Ok(Ready::Audio {
            source: src,
            note: "trực tiếp từ Jamendo",
            duration_ms: track.duration_ms,
        })
    } else if track.source == Source::Archive {
        let (url, resolved_ms) = archive::resolve_stream(&track.id)?;
        if !cancel.load(Ordering::Relaxed) {
            let mut st = lock(&shared);
            st.diag.resolve_ms = load_started.elapsed().as_millis() as u64;
        }
        let hook = first_byte_hook(cancel.clone(), load_started, shared.clone());
        let s = HttpStream::open_with_hook(url.clone(), vec![], cancel.clone(), Some(hook))
            .map_err(|e| match archive::stream_status(&e) {
                Some(status @ (401 | 403 | 404 | 429)) => {
                    anyhow!("{}", archive::explain_stream_error(status))
                }
                _ => e,
            })?;
        let len = s.len;
        let ext = ext_from_content_type(&s.content_type, &url);
        let src = decoder(BufReader::new(s), len, &ext)?;
        if !cancel.load(Ordering::Relaxed) {
            let ms = load_started.elapsed().as_millis() as u64;
            crate::diagnostics::log(
                "decode",
                format!("Giải mã trực tiếp Archive xong sau {ms} ms ({ext})"),
            );
            let mut st = lock(&shared);
            st.diag.decoder_ready_ms = ms;
        }
        let dur = if track.duration_ms > 0 {
            track.duration_ms
        } else {
            resolved_ms
        };
        Ok(Ready::Audio {
            source: src,
            note: "trực tiếp từ Archive",
            duration_ms: dur,
        })
    } else if track.source == Source::SoundCloud {
        let direct = (|| -> Result<(BoxSource, u64)> {
            let url = websearch::soundcloud_audio_url(&track.id)?;
            if !cancel.load(Ordering::Relaxed) {
                let mut st = lock(&shared);
                st.diag.resolve_ms = load_started.elapsed().as_millis() as u64;
            }
            let hook = first_byte_hook(cancel.clone(), load_started, shared.clone());
            let s = HttpStream::open_with_hook(url.clone(), vec![], cancel.clone(), Some(hook))?;
            let len = s.len;
            let ext = ext_from_content_type(&s.content_type, &url);
            let src = decoder(BufReader::new(s), len, &ext)?;
            if !cancel.load(Ordering::Relaxed) {
                let ms = load_started.elapsed().as_millis() as u64;
                crate::diagnostics::log(
                    "decode",
                    format!("Giải mã trực tiếp SoundCloud xong sau {ms} ms ({ext})"),
                );
                let mut st = lock(&shared);
                st.diag.decoder_ready_ms = ms;
            }
            Ok((src, track.duration_ms))
        })();
        match direct.or_else(|_| open_audio(&track.url, cancel.clone(), load_started, shared.clone())) {
            Ok((source, duration_ms)) => Ok(Ready::Audio {
                source,
                note: "",
                duration_ms,
            }),
            Err(e) => {
                let msg = format!("{e:#}");
                let drm = msg.contains("DRM") || msg.contains("Go+");
                if drm && !cancel.load(Ordering::Relaxed) {
                    crate::diagnostics::log(
                        "resolve",
                        "SoundCloud bị khóa DRM, đang tìm bản thay thế trên nền tảng khác…",
                    );
                    matched_audio(track, cancel, load_started, shared).map(
                        |(source, duration_ms, note)| Ready::Audio {
                            source,
                            note,
                            duration_ms,
                        },
                    )
                } else {
                    Err(e)
                }
            }
        }
    } else {
        open_audio(&track.url, cancel, load_started, shared).map(|(source, duration_ms)| {
            Ready::Audio {
                source,
                note: "",
                duration_ms,
            }
        })
    }
}

impl Engine {
    fn run(mut self, rx: Receiver<Cmd>) {
        loop {
            let busy = {
                let s = lock(&self.shared);
                s.status.playing || s.status.loading
            };
            let cmd = if busy {
                rx.recv_timeout(Duration::from_millis(250))
            } else {
                rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            match cmd {
                Ok(Cmd::Quit(done)) => {
                    self.stop();
                    self.save();
                    let _ = done.send(());
                    return;
                }
                Ok(c) => self.handle(c),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.tick();
            (self.notify)();
        }
    }

    fn save(&self) {
        store::save("library.json", &lock(&self.shared).library);
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::PlayList(tracks, i) => {
                self.record_skip_if_early();
                lock(&self.shared).library.queue.set(tracks, i);
                self.failures = 0;
                self.load();
            }
            Cmd::Jump(i) => {
                self.record_skip_if_early();
                lock(&self.shared).library.queue.jump(i);
                self.failures = 0;
                self.load();
            }
            Cmd::Toggle => {
                let loading = lock(&self.shared).status.loading;
                if self.backend == Backend::None && loading {
                    // While a new track is still resolving/decoding, keep or restore
                    // want_playing=true so pressing Space/Play ensures playback starts
                    // instead of silently pre-pausing the pending track.
                    self.want_playing = true;
                } else if self.want_playing {
                    self.set_paused(true);
                } else {
                    self.resume();
                }
            }
            Cmd::Play => self.resume(),
            Cmd::Pause => self.set_paused(true),
            Cmd::Stop => self.stop(),
            Cmd::Next => {
                self.record_skip_if_early();
                self.next(false);
            }
            Cmd::Prev => {
                let restart = lock(&self.shared).status.position_ms > 3000;
                if restart {
                    self.seek(0);
                } else {
                    lock(&self.shared).library.queue.back();
                    self.load();
                }
            }
            Cmd::Seek(ms) => self.seek(ms),
            Cmd::SetVolume(v) => {
                self.settings.volume = v;
                if let Some(s) = &self.sink {
                    s.set_volume(gain(v));
                }
                if let Ok(Some(c)) = self.spotify.try_lock().as_deref() {
                    c.set_volume(v);
                }
            }
            Cmd::ToggleShuffle => {
                {
                    let q = &mut lock(&self.shared).library.queue;
                    q.set_shuffle(!q.shuffle);
                }
                self.invalidate_next_prefetch();
                self.save();
            }
            Cmd::CycleRepeat => {
                {
                    let q = &mut lock(&self.shared).library.queue;
                    q.repeat = match q.repeat {
                        Repeat::Off => Repeat::All,
                        Repeat::All => Repeat::One,
                        Repeat::One => Repeat::Off,
                    };
                }
                self.invalidate_next_prefetch();
                self.save();
            }
            Cmd::Enqueue(t) => {
                let was_empty = {
                    let mut s = lock(&self.shared);
                    let empty = s.library.queue.tracks.is_empty();
                    s.library.queue.enqueue_manual(t);
                    empty
                };
                self.save();
                if was_empty && self.backend == Backend::None {
                    self.load();
                } else {
                    self.invalidate_next_prefetch();
                }
            }
            Cmd::PlayNext(t) => {
                let was_empty = {
                    let mut s = lock(&self.shared);
                    let empty = s.library.queue.tracks.is_empty();
                    s.library.queue.play_next(t);
                    empty
                };
                self.save();
                if was_empty && self.backend == Backend::None {
                    self.load();
                } else {
                    self.invalidate_next_prefetch();
                }
            }
            Cmd::Remove(i) => {
                let playing_removed = {
                    let q = &mut lock(&self.shared).library.queue;
                    let current = q.current_index() == Some(i);
                    q.remove(i);
                    current
                };
                self.save();
                if playing_removed && self.backend != Backend::None {
                    self.load();
                } else {
                    self.invalidate_next_prefetch();
                }
            }
            Cmd::ClearQueue => {
                self.stop();
                lock(&self.shared).library.queue.clear();
                self.save();
            }
            Cmd::ToggleFavorite(t) => {
                lock(&self.shared).library.toggle_favorite(&t);
                self.save();
            }
            Cmd::Dislike(t) => {
                let (is_current, remove_idx) = {
                    let mut s = lock(&self.shared);
                    s.library.prefs.block_track(&t);
                    let cur = s
                        .library
                        .queue
                        .current()
                        .is_some_and(|c| c.key() == t.key());
                    let idx = s
                        .library
                        .queue
                        .tracks
                        .iter()
                        .position(|c| c.key() == t.key());
                    if !cur {
                        if let Some(i) = idx {
                            s.library.queue.remove(i);
                        }
                    }
                    (cur, idx)
                };
                let _ = remove_idx;
                recommend::invalidate_home_cache();
                self.save();
                if is_current {
                    self.next(false);
                } else {
                    self.invalidate_next_prefetch();
                }
            }
            Cmd::MoreSimilar => {
                let (seed, prefs, generation) = {
                    let s = lock(&self.shared);
                    let seed = s
                        .library
                        .queue
                        .last_track()
                        .or_else(|| s.library.queue.current())
                        .cloned();
                    (seed, s.library.prefs.clone(), self.generation)
                };
                if let Some(seed) = seed {
                    let tx = self.tx.clone();
                    std::thread::spawn(move || {
                        let res = recommend::related_for_prefs(&seed, Some(&prefs));
                        let _ = tx.send(Cmd::AutoAppend(generation, res));
                    });
                }
            }
            Cmd::Settings(s) => self.apply_settings(s),
            Cmd::SetOutputDevice(device) => {
                let mut s = self.settings.clone();
                s.output_device = device.clone();
                s.follow_system_device = device.is_none();
                self.apply_settings(s);
            }
            Cmd::RestartOutput => self.restart_output(false, "phát lại luồng"),
            Cmd::AudioEvent(AudioEvent::StreamError(e)) => self.restart_output(true, &e),
            Cmd::OutputMoved(m) => self.accept_moved(m),
            Cmd::ResetSpotify => {
                if self.backend == Backend::Spotify {
                    self.stop();
                }
                if let Ok(mut c) = self.spotify.try_lock() {
                    *c = None;
                }
            }
            Cmd::StartRadio(t) => {
                lock(&self.shared).status.error = None;
                let prefs = lock(&self.shared).library.prefs.clone();
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(match recommend::related_for_prefs(&t, Some(&prefs)) {
                        Ok(mut v) if !v.is_empty() => {
                            v.insert(0, t);
                            Cmd::PlayList(v, 0)
                        }
                        Ok(_) => Cmd::Notice("Không tìm thấy bài tương tự.".into()),
                        Err(e) => Cmd::Notice(format!("Không tạo được radio: {e:#}")),
                    });
                });
            }
            Cmd::Notice(m) => lock(&self.shared).status.error = Some(m),
            Cmd::AutoMore(generation, r) => self.auto_more(generation, r),
            Cmd::AutoAppend(generation, r) => self.auto_append(generation, r),
            Cmd::PreDecoded(key, ready) => {
                let expected = lock(&self.shared)
                    .library
                    .queue
                    .peek_next()
                    .map(|t| (t.source, t.id.clone()));
                if expected.as_ref() == Some(&key)
                    && self.pre_decoded_key.as_ref() == Some(&key)
                    && !self.pre_decode_cancel.load(Ordering::Relaxed)
                {
                    self.prepared_next = Some((key, ready));
                }
            }
            Cmd::Ready(generation, result) => self.ready(generation, result),
            Cmd::Spotify(generation, e) => self.spotify_event(generation, e),
            Cmd::Quit(_) => {}
        }
    }

    fn record_skip_if_early(&mut self) {
        if self.listen_recorded || self.backend == Backend::None {
            return;
        }
        let mut s = lock(&self.shared);
        let pos = s.status.position_ms;
        let dur = s.status.duration_ms;
        if pos > 0 && pos < 20_000 && dur > 45_000 {
            if let Some(t) = s.library.queue.current().cloned() {
                s.library.prefs.record_signal(&t, -0.4);
                self.listen_recorded = true;
            }
        }
    }

    fn invalidate_next_prefetch(&mut self) {
        let next_key = lock(&self.shared)
            .library
            .queue
            .peek_next()
            .map(|t| (t.source, t.id.clone()));
        if self.pre_resolved_key != next_key {
            self.pre_resolve_cancel.store(true, Ordering::Relaxed);
            self.pre_resolve_cancel = Arc::default();
            self.pre_resolved_key = None;
        }
        if self.pre_decoded_key != next_key {
            self.pre_decode_cancel.store(true, Ordering::Relaxed);
            self.pre_decode_cancel = Arc::default();
            self.pre_decoded_key = None;
            self.prepared_next = None;
        }
    }

    /// Silence the current audio and invalidate pending work.
    fn halt(&mut self) {
        self.generation += 1;
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
        self.pre_resolve_cancel.store(true, Ordering::Relaxed);
        self.pre_resolve_cancel = Arc::default();
        self.pre_resolved_key = None;
        self.pre_decode_cancel.store(true, Ordering::Relaxed);
        self.pre_decode_cancel = Arc::default();
        self.pre_decoded_key = None;
        self.prepared_next = None;
        self.auto_prefetch_for = None;
        self.listen_recorded = false;
        self.playback_timed = false;
        self.spotify_deadline = None;
        if let Some(s) = self.sink.take() {
            s.stop();
        }
        if self.backend == Backend::Spotify {
            if let Ok(Some(c)) = self.spotify.try_lock().as_deref() {
                c.player.stop();
            }
        }
        self.backend = Backend::None;
    }

    fn stop(&mut self) {
        self.halt();
        self.want_playing = false;
        let status = &mut lock(&self.shared).status;
        status.playing = false;
        status.loading = false;
        status.position_ms = 0;
    }

    fn load(&mut self) {
        self.restoring = false;
        self.load_inner();
    }

    /// Build a fresh output stream, keeping the endpoint choice. The old stream
    /// is dropped first so Windows does not see two streams on one endpoint.
    fn rebuild_output(&mut self) -> Result<String> {
        if let Some(s) = self.sink.take() {
            s.stop();
        }
        self.output = None;
        let output = self.ensure_output()?;
        let _ = output.mixer();
        Ok(self.output_key.clone().unwrap_or_default())
    }

    fn load_inner(&mut self) {
        let current_key = lock(&self.shared)
            .library
            .queue
            .current()
            .map(|t| (t.source, t.id.clone()));
        let prepared = match (current_key, self.prepared_next.take()) {
            (Some(ck), Some((pk, r))) if ck == pk => {
                // Promote pre-decode cancellation token to active track token
                // before `halt()` cancels old tasks.
                let tok = std::mem::take(&mut self.pre_decode_cancel);
                self.pre_decoded_key = None;
                Some((r, tok))
            }
            _ => None,
        };
        self.halt();
        let track = {
            let mut s = lock(&self.shared);
            let t = s.library.queue.current().cloned();
            s.status = Status {
                loading: t.is_some(),
                duration_ms: t.as_ref().map_or(0, |t| t.duration_ms),
                ..Default::default()
            };
            s.diag.resolve_ms = 0;
            s.diag.first_byte_ms = 0;
            s.diag.decoder_ready_ms = 0;
            s.diag.playback_started_ms = 0;
            t
        };
        self.want_playing = track.is_some();
        self.save();
        let Some(track) = track else { return };
        self.load_started = Some(Instant::now());
        if let Some((ready, tok)) = prepared {
            self.cancel = tok;
            crate::diagnostics::log("play", "Dùng luồng đã pre-decode sẵn cho bài tiếp theo");
            let generation = self.generation;
            self.ready(generation, Ok(ready));
            return;
        }
        let (tx, generation, cancel) = (self.tx.clone(), self.generation, self.cancel.clone());
        let load_started = self.load_started.unwrap_or_else(Instant::now);
        let shared = self.shared.clone();
        let jamendo_cid = jamendo::client_id(&self.settings).unwrap_or_default();

        if track.source != Source::Spotify {
            std::thread::spawn(move || {
                let r = open_non_spotify(&track, cancel, load_started, shared, &jamendo_cid);
                let _ = tx.send(Cmd::Ready(generation, r));
            });
            return;
        }

        let conn = self.spotify.clone();
        let (fallback, volume) = (self.settings.spotify_fallback, self.settings.volume);
        let device = (self.settings.output_device.clone(), self.settings.follow_system_device);
        let load_started = self.load_started.unwrap_or_else(Instant::now);
        let shared = self.shared.clone();
        std::thread::spawn(move || {
            let direct = (|| -> Result<()> {
                let mut guard = conn.lock().unwrap_or_else(|e| e.into_inner());
                if !guard.as_ref().is_some_and(spotify::Connection::alive) {
                    *guard = None;
                    *guard = Some(spotify::Connection::saved_on(
                        device.0.clone(),
                        device.1,
                    )?);
                }
                if cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let c = guard.as_mut().context("Spotify chưa sẵn sàng")?;
                c.set_volume(volume);
                c.set_device(device.0.clone(), device.1);
                let events = tx.clone();
                c.watch(move |e| {
                    let _ = events.send(Cmd::Spotify(generation, e));
                });
                c.load(&track.id)
            })();
            let r = match direct {
                Ok(()) => Ok(Ready::Spotify),
                Err(e) if fallback => matched_audio(&track, cancel, load_started, shared.clone())
                    .map(|(source, duration_ms, note)| Ready::Audio {
                        source,
                        note,
                        duration_ms,
                    })
                    .map_err(|f| anyhow!("{e}; dự phòng: {f}")),
                Err(e) => Err(e),
            };
            let _ = tx.send(Cmd::Ready(generation, r));
        });
    }

    fn ready(&mut self, generation: u64, result: Result<Ready>) {
        if generation != self.generation {
            return;
        }
        match result {
            Ok(Ready::Audio {
                source,
                note,
                duration_ms,
            }) => {
                if duration_ms > 0 {
                    lock(&self.shared).status.duration_ms = duration_ms;
                }
                if let Err(e) = self.play_source(source, note) {
                    self.fail(e);
                }
            }
            Ok(Ready::Spotify) => {
                self.backend = Backend::Spotify;
                if !self.want_playing {
                    self.set_paused(true);
                }
                let mut s = lock(&self.shared);
                if !s.status.playing {
                    self.spotify_deadline = Some(Instant::now() + Duration::from_secs(12));
                }
                s.status.note = "trực tiếp từ Spotify";
            }
            Err(e) => self.fail(e),
        }
    }

    /// Open the output stream on the endpoint the user picked (or the OS
    /// default), falling back to any other endpoint that still works.
    fn ensure_output(&mut self) -> Result<&OutputStream> {
        // The user steering the device from the settings page should win over
        // "keep following the Windows default", otherwise the picker appears to
        // do nothing while playback stays on the system endpoint.
        if self.settings.output_device.is_some() && self.settings.follow_system_device {
            self.settings.follow_system_device = false;
        }
        if self.output.is_some() {
            return Ok(self.output.as_ref().expect("just checked"));
        }
        let preferred = self.settings.output_device.clone();
        let follow = self.settings.follow_system_device;
        let target = crate::audio::target(preferred.as_deref(), follow)
            .context("Không tìm thấy thiết bị âm thanh")?;
        let (device, key) = target;
        let tx = self.tx.clone();
        let mut opened = crate::audio::open(&device, move |e| {
            let _ = tx.send(Cmd::AudioEvent(AudioEvent::StreamError(e.to_string())));
        })
        .and_then(|stream| Ok((stream, key.clone())));
        if opened.is_err() && self.settings.fallback_on_disconnect {
            // The picked endpoint died (headset pulled, BT off): try the rest.
            let tx = self.tx.clone();
            opened = crate::audio::open_first_available(Some(&key), move |k, e| {
                crate::diagnostics::log("audio", format!("Không mở được “{k}”: {e:#}"));
                let _ = tx.send(Cmd::AudioEvent(AudioEvent::StreamError(e.to_string())));
            });
        }
        let (stream, key) = opened?;
        crate::diagnostics::log("audio", format!("Mở luồng âm thanh: {}", crate::audio::label_of(&key)));
        self.output = Some(stream);
        self.output_key = Some(key);
        self.default_watch.changed();
        Ok(self.output.as_ref().expect("just set"))
    }

    fn play_source(&mut self, source: BoxSource, note: &'static str) -> Result<()> {
        let output = self.ensure_output()?;
        let sink = Sink::connect_new(output.mixer());
        sink.set_volume(gain(self.settings.volume));
        let total = source.total_duration().map(|d| d.as_millis() as u64);
        sink.append(source);
        // Apply play/pause after the source is attached so rodio keeps the
        // requested state instead of starting paused.
        if self.want_playing {
            sink.play();
        } else {
            sink.pause();
        }
        self.sink = Some(sink);
        self.backend = Backend::Sink;
        self.failures = 0;
        let mut s = lock(&self.shared);
        s.status.loading = false;
        s.status.playing = self.want_playing;
        s.status.note = note;
        if s.status.duration_ms == 0 {
            s.status.duration_ms = total.unwrap_or(0);
        }
        if let Some(t) = s.library.queue.current().cloned() {
            s.library.add_history(&t);
        }
        Ok(())
    }

    fn fail(&mut self, e: anyhow::Error) {
        self.failures += 1;
        let message = {
            let s = lock(&self.shared);
            let title = s
                .library
                .queue
                .current()
                .map(|t| t.title.clone())
                .unwrap_or_default();
            format!("Không phát được “{title}”: {e:#}")
        };
        // Do not silently jump to another song after a resolve/network error.
        // That was especially confusing for catalogue tracks: the selected
        // song failed, then the queue appeared to play a random next item.
        self.stop();
        let mut s = lock(&self.shared);
        s.status.error = Some(message.clone());
        crate::diagnostics::log("error", &message);
        s.diag.recent_errors.push(message);
        if s.diag.recent_errors.len() > 10 {
            s.diag.recent_errors.remove(0);
        }
    }

    /// Settings changed: if the endpoint choice moved, follow it immediately
    /// instead of waiting for the next track.
    fn apply_settings(&mut self, s: Settings) {
        let device_changed = s.output_device != self.settings.output_device
            || s.follow_system_device != self.settings.follow_system_device;
        self.settings = s;
        if device_changed && self.backend != Backend::None {
            self.restart_output(false, "đổi thiết bị");
        }
    }

    /// Re-open the output stream and resume the current track where it stopped.
    /// `from_error` is set when the OS reported a dead stream, which is how a
    /// pulled headset used to leave DuckTune silently "playing" into nothing.
    fn restart_output(&mut self, from_error: bool, why: &str) {
        if self.restoring {
            return;
        }
        let (position_ms, track) = {
            let s = lock(&self.shared);
            (
                s.status.position_ms,
                s.library.queue.current().map(|t| (t.source, t.id.clone())),
            )
        };
        let Some(track) = track else {
            // Nothing loaded: just swap the stream so the next track opens on
            // the new endpoint.
            let _ = self.rebuild_output();
            return;
        };
        crate::diagnostics::log(
            "audio",
            format!("Dựng lại luồng âm thanh ({why}) tại {position_ms} ms"),
        );
        let playing = self.want_playing;
        // Drop the old sink/stream before the background thread opens the new one.
        self.halt();
        self.restoring = true;
        self.want_playing = playing;
        let _ = self.rebuild_output();
        let resume_at = position_ms.saturating_sub(300);
        let musical_cancel = Arc::new(AtomicBool::new(false));
        let cancel = musical_cancel.clone();
        let extra = (!from_error).then(|| why.to_string());
        let shared = self.shared.clone();
        let tx = self.tx.clone();
        let start = Instant::now();
        std::thread::spawn(move || {
            if track.0 == Source::Spotify {
                // Spotify reopens its own stream through `spotify::Connection`;
                // the engine drives that branch below, nothing to decode here.
                let _ = tx.send(Cmd::OutputMoved(OutputMoved {
                    track,
                    position_ms: resume_at,
                    note: String::new(),
                    error: None,
                }));
                return;
            }
            let moved = match open_for_resume(&track, cancel, start, shared, resume_at) {
                Ok((source, note, duration)) => {
                    // Park the decoder in the cache; `accept_moved` moves it out.
                    stream_cache_put(track.clone(), source, note, duration);
                    OutputMoved {
                        track,
                        position_ms: resume_at,
                        note: note.to_string(),
                        error: None,
                    }
                }
                Err(e) => OutputMoved {
                    track,
                    position_ms: resume_at,
                    note: String::new(),
                    error: Some(match extra {
                        Some(w) if !w.is_empty() => format!("{e:#} ({w})"),
                        _ => format!("{e:#}"),
                    }),
                },
            };
            let _ = tx.send(Cmd::OutputMoved(moved));
        });
    }

    fn accept_moved(&mut self, m: OutputMoved) {
        self.restoring = false;
        let current = lock(&self.shared)
            .library
            .queue
            .current()
            .map(|t| (t.source, t.id.clone()));
        if current.as_ref() != Some(&m.track) {
            return;
        }
        if let Some(e) = m.error {
            let mut s = lock(&self.shared);
            s.status.loading = false;
            s.status.playing = false;
            s.status.error = Some(format!("Không phát lại được sau khi đổi thiết bị: {e}"));
            return;
        }
        if m.track.0 == Source::Spotify {
            // Re-arm the Spotify player on the freshly opened stream.
            if let Ok(Some(c)) = self.spotify.try_lock().as_deref() {
                c.load_at(&m.track.1, m.position_ms as u32);
                if !self.want_playing {
                    c.player.pause();
                }
            }
        } else {
            // `open_for_resume` left the resumeable decoder in the cache.
            match take_stream(&m.track) {
                Some((source, _note, _duration)) => {
                    if let Err(e) = self.play_source(source, "đang phát") {
                        self.fail(e);
                        return;
                    }
                }
                None => {
                    // Nothing cached after all: resolve the track again.
                    self.restoring = false;
                    self.load();
                    return;
                }
            }
        }
        let key = self.output_key.clone().unwrap_or_default();
        let label = crate::audio::label_of(&key);
        {
            let mut s = lock(&self.shared);
            s.status.loading = false;
            s.status.error = None;
            s.status.playing = self.want_playing;
            s.status.position_ms = m.position_ms;
            s.status.note = "đang phát";
        }
        self.load_started = None;
        crate::diagnostics::log("audio", format!("Đã chuyển sang {label}"));
    }

    fn next(&mut self, auto: bool) {
        let more = lock(&self.shared).library.queue.advance(auto);
        if more {
            self.load();
        } else if !self.fetch_more() {
            self.stop();
        }
    }

    /// Queue ended: look for related tracks to keep playing. False if disabled.
    fn fetch_more(&mut self) -> bool {
        if !self.settings.autoplay {
            return false;
        }
        let (track, prefs) = {
            let s = lock(&self.shared);
            (
                s.library.queue.current().cloned(),
                s.library.prefs.clone(),
            )
        };
        let Some(track) = track else {
            return false;
        };
        self.halt();
        {
            let s = &mut lock(&self.shared).status;
            s.loading = true;
            s.playing = false;
            s.position_ms = 0;
        }
        let (tx, generation) = (self.tx.clone(), self.generation);
        std::thread::spawn(move || {
            let _ = tx.send(Cmd::AutoMore(
                generation,
                recommend::related_for_prefs(&track, Some(&prefs)),
            ));
        });
        true
    }

    fn filter_auto_tracks(&self, candidates: Vec<Track>, max_add: usize) -> Vec<Track> {
        let s = lock(&self.shared);
        let queue = &s.library.queue;
        let prefs = &s.library.prefs;
        let mut seen_titles: std::collections::HashSet<String> = queue
            .tracks
            .iter()
            .map(recommend::same_title_key)
            .collect();
        for h in s.library.history.iter().take(25) {
            seen_titles.insert(recommend::same_title_key(h));
        }
        let mut out = Vec::new();
        for t in candidates {
            if prefs.is_blocked(t.source, &t.id) {
                continue;
            }
            if queue.tracks.iter().any(|q| q.key() == t.key()) {
                continue;
            }
            if s.library.history.iter().take(25).any(|h| h.key() == t.key()) {
                continue;
            }
            if !seen_titles.insert(recommend::same_title_key(&t)) {
                continue;
            }
            out.push(t);
            if out.len() >= max_add {
                break;
            }
        }
        out
    }

    fn auto_more(&mut self, generation: u64, result: Result<Vec<Track>>) {
        if generation != self.generation {
            return;
        }
        let fresh = self.filter_auto_tracks(result.unwrap_or_default(), 8);
        if fresh.is_empty() {
            self.stop();
            lock(&self.shared).status.error =
                Some("Hết hàng đợi và không tìm được bài đề xuất.".into());
            return;
        }
        {
            let mut s = lock(&self.shared);
            for t in fresh {
                s.library.queue.push(t);
            }
            s.library.queue.advance(false);
        }
        self.load();
    }

    fn auto_append(&mut self, generation: u64, result: Result<Vec<Track>>) {
        if generation != self.generation {
            return;
        }
        let fresh = self.filter_auto_tracks(result.unwrap_or_default(), 6);
        if fresh.is_empty() {
            return;
        }
        let count = fresh.len();
        {
            let mut s = lock(&self.shared);
            for t in fresh {
                s.library.queue.push(t);
            }
        }
        self.save();
        crate::diagnostics::log("queue", format!("Đã tự động thêm {count} bài tương tự vào hàng đợi"));
    }

    fn set_paused(&mut self, paused: bool) {
        self.want_playing = !paused;
        match self.backend {
            Backend::Sink => {
                if let Some(s) = &self.sink {
                    if paused {
                        s.pause();
                    } else {
                        s.play();
                    }
                    lock(&self.shared).status.playing = !paused;
                }
            }
            Backend::Spotify => {
                if let Ok(Some(c)) = self.spotify.try_lock().as_deref() {
                    if paused {
                        c.player.pause();
                    } else {
                        c.player.play();
                    }
                }
            }
            Backend::None => {}
        }
    }

    fn resume(&mut self) {
        let loading = lock(&self.shared).status.loading;
        if self.backend == Backend::None && !loading {
            self.failures = 0;
            self.load();
        } else {
            self.set_paused(false);
        }
    }

    fn seek(&mut self, ms: u64) {
        match self.backend {
            Backend::Sink => {
                if let Some(s) = &self.sink {
                    match s.try_seek(Duration::from_millis(ms)) {
                        Ok(()) => lock(&self.shared).status.position_ms = ms,
                        Err(e) => {
                            lock(&self.shared).status.error = Some(format!("Không tua được: {e}"))
                        }
                    }
                }
            }
            Backend::Spotify => {
                if let Ok(Some(c)) = self.spotify.try_lock().as_deref() {
                    c.player.seek(ms as u32);
                }
            }
            Backend::None => {}
        }
    }

    fn spotify_failed(&mut self, why: &str) {
        let track = lock(&self.shared).library.queue.current().cloned();
        let Some(track) = track else { return };
        self.halt();
        if !self.settings.spotify_fallback {
            self.fail(anyhow!("{why}"));
            return;
        }
        {
            let mut s = lock(&self.shared);
            s.status.loading = true;
            s.status.playing = false;
        }
        let (tx, generation, cancel) = (self.tx.clone(), self.generation, self.cancel.clone());
        let load_started = self.load_started.unwrap_or_else(Instant::now);
        let shared = self.shared.clone();
        std::thread::spawn(move || {
            let r = matched_audio(&track, cancel, load_started, shared).map(
                |(source, duration_ms, note)| Ready::Audio {
                    source,
                    note,
                    duration_ms,
                },
            );
            let _ = tx.send(Cmd::Ready(generation, r));
        });
    }

    fn spotify_event(&mut self, generation: u64, e: PlayerEvent) {
        if generation != self.generation {
            return;
        }
        use PlayerEvent as E;
        match e {
            E::Playing { position_ms, .. } => {
                self.spotify_deadline = None;
                self.failures = 0;
                let mut s = lock(&self.shared);
                let first = s.status.loading;
                s.status.loading = false;
                s.status.playing = true;
                s.status.position_ms = position_ms.into();
                if first {
                    if let Some(t) = s.library.queue.current().cloned() {
                        s.library.add_history(&t);
                    }
                }
            }
            E::Paused { position_ms, .. } => {
                let mut s = lock(&self.shared);
                s.status.playing = false;
                s.status.loading = false;
                s.status.position_ms = position_ms.into();
            }
            E::PositionChanged { position_ms, .. }
            | E::PositionCorrection { position_ms, .. }
            | E::Seeked { position_ms, .. } => {
                lock(&self.shared).status.position_ms = position_ms.into()
            }
            E::EndOfTrack { .. } => self.next(true),
            E::Unavailable { .. } => self.spotify_failed("Spotify không cho phát bài này"),
            _ => {}
        }
    }

    /// Notice that headphones were plugged in or pulled. Windows changes the
/// default endpoint on hot-plug; a stream opened on the old endpoint keeps
/// "playing" silently, which is exactly the "only plays through headphones"
/// symptom. Called from the tick so it costs one device-list read per second.
    fn watch_output(&mut self) {
        if self.restoring || self.output_key.is_none() {
            return;
        }
        let key = self.output_key.clone().unwrap_or_default();
        let gone = !crate::audio::exists(&key);
        if gone {
            if self.settings.fallback_on_disconnect {
                self.restart_output(true, "mất thiết bị âm thanh");
            }
            return;
        }
        if self.default_watch.changed() && self.settings.output_device.is_none() {
            // The user follows the Windows default; a new headset became the
            // default, so move playback to it.
            if crate::audio::default_key().as_deref() != Some(key.as_str()) {
                self.restart_output(false, "Windows đổi thiết bị mặc định");
            }
        }
    }

    fn tick(&mut self) {
        self.watch_output();
        if self.spotify_deadline.is_some_and(|d| Instant::now() > d) {
            self.spotify_failed("Spotify không phát được (quá thời gian chờ)");
            return;
        }
        if self.restoring {
            return;
        }
        if self.backend != Backend::Sink {
            return;
        }
        let Some(sink) = &self.sink else { return };
        if sink.empty() {
            self.next(true);
        } else {
            let pos = sink.get_pos();
            let pos_ms = pos.as_millis() as u64;
            let mut pre_resolve_target: Option<((Source, String), String)> = None;
            let mut pre_decode_target: Option<Track> = None;
            let mut auto_more_seed: Option<(Track, crate::store::PreferenceProfile)> = None;
            {
                let mut s = lock(&self.shared);
                // Record playback start when the sink really advances, not when
                // the decoder source was appended.
                if pos > Duration::ZERO && !self.playback_timed {
                    self.playback_timed = true;
                    if let Some(start) = self.load_started {
                        let total_ms = start.elapsed().as_millis() as u64;
                        s.diag.playback_started_ms = total_ms;
                        let resolve_ms = s.diag.resolve_ms;
                        let first_byte_ms = s.diag.first_byte_ms;
                        let decoder_ms = s.diag.decoder_ready_ms;
                        let decode_to_play = total_ms.saturating_sub(decoder_ms);
                        crate::diagnostics::log(
                            "play",
                            format!(
                                "Phát thành công! resolve={resolve_ms} ms, first_byte={first_byte_ms} ms, decoder={decoder_ms} ms, play={total_ms} ms, decode_to_play={decode_to_play} ms"
                            ),
                        );
                    }
                }
                s.status.position_ms = pos_ms;

                // Record positive listen signal once the user passes 70% of the track.
                let dur = s.status.duration_ms;
                if !self.listen_recorded && dur > 15_000 && pos_ms * 10 >= dur * 7 {
                    if let Some(cur) = s.library.queue.current().cloned() {
                        s.library.prefs.record_signal(&cur, 1.0);
                        self.listen_recorded = true;
                    }
                }

                // Phase 1: pre-resolve next track once current track has played >= 4s.
                if pos_ms >= 4_000 {
                    if let Some(next) = s.library.queue.peek_next() {
                        let nk = (next.source, next.id.clone());
                        if matches!(next.source, Source::YouTube | Source::SoundCloud)
                            && !next.url.is_empty()
                            && self.pre_resolved_key.as_ref() != Some(&nk)
                        {
                            pre_resolve_target = Some((nk.clone(), next.url.clone()));
                        }
                        // Phase 2: pre-decode at most 1 next track during the last 15s.
                        if self.want_playing
                            && dur > 25_000
                            && pos_ms + 15_000 >= dur
                            && self.pre_decoded_key.as_ref() != Some(&nk)
                            && next.source != Source::Spotify
                        {
                            pre_decode_target = Some(next.clone());
                        }
                    }
                }

                // Proactive auto-more: fetch next batch before reaching the end.
                if self.settings.autoplay
                    && pos_ms >= 4_000
                    && s.library.queue.repeat == Repeat::Off
                    && s.library.queue.remaining_after_current() <= 1
                {
                    if let Some(seed) = s
                        .library
                        .queue
                        .last_track()
                        .or_else(|| s.library.queue.current())
                        .cloned()
                    {
                        let sk = (seed.source, seed.id.clone());
                        if self.auto_prefetch_for.as_ref() != Some(&sk) {
                            self.auto_prefetch_for = Some(sk);
                            auto_more_seed = Some((seed, s.library.prefs.clone()));
                        }
                    }
                }
            }
            if let Some((nk, url)) = pre_resolve_target {
                self.pre_resolve_cancel.store(true, Ordering::Relaxed);
                let cancel = Arc::new(AtomicBool::new(false));
                self.pre_resolve_cancel = cancel.clone();
                self.pre_resolved_key = Some(nk);
                std::thread::spawn(move || {
                    let _ = ytdlp::resolve(&url, &cancel);
                });
            }
            if let Some(next_track) = pre_decode_target {
                let nk = (next_track.source, next_track.id.clone());
                self.pre_decode_cancel.store(true, Ordering::Relaxed);
                let cancel = Arc::new(AtomicBool::new(false));
                self.pre_decode_cancel = cancel.clone();
                self.pre_decoded_key = Some(nk.clone());
                self.prepared_next = None;
                let tx = self.tx.clone();
                let shared = self.shared.clone();
                let jamendo_cid = jamendo::client_id(&self.settings).unwrap_or_default();
                std::thread::spawn(move || {
                    let started = Instant::now();
                    if let Ok(ready) =
                        open_non_spotify(&next_track, cancel.clone(), started, shared, &jamendo_cid)
                    {
                        if !cancel.load(Ordering::Relaxed) {
                            let _ = tx.send(Cmd::PreDecoded(nk, ready));
                        }
                    }
                });
            }
            if let Some((seed, prefs)) = auto_more_seed {
                let tx = self.tx.clone();
                let generation = self.generation;
                std::thread::spawn(move || {
                    let res = recommend::related_for_prefs(&seed, Some(&prefs));
                    let _ = tx.send(Cmd::AutoAppend(generation, res));
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// YouTube audio is fragmented MP4; seeking it must really move.
    #[test]
    fn seeks_fragmented_mp4_both_ways() {
        let data: &[u8] = include_bytes!("../tests/data/fragmented.m4a");
        let mut d = decoder(std::io::Cursor::new(data), data.len() as u64, "m4a").unwrap();
        let rate = (d.sample_rate() as usize * d.channels() as usize) as f64;
        d.try_seek(Duration::from_secs(4)).unwrap();
        let left = d.by_ref().count() as f64 / rate;
        assert!(
            (1.0..3.0).contains(&left),
            "after forward seek {left}s left"
        );
        d.try_seek(Duration::from_secs(1)).unwrap();
        let left = d.count() as f64 / rate;
        assert!(
            (4.0..6.0).contains(&left),
            "after backward seek {left}s left"
        );
    }

    #[test]
    #[ignore]
    fn live_youtube_open_audio_recovers_from_403() {
        let cancel = Arc::new(AtomicBool::new(false));
        let shared = Shared::default();
        let started = Instant::now();
        let res = open_audio(
            "https://music.youtube.com/watch?v=D2wOfvimw58",
            cancel,
            started,
            shared.clone(),
        );
        println!("logs={:#?}", crate::diagnostics::recent_logs());
        let (mut src, dur) = res.expect("open_audio should succeed with 403 recovery");
        let n = src.by_ref().take(4096).count();
        assert_eq!(n, 4096, "expected 4096 decoded samples");
        println!(
            "OK! dur={dur}ms elapsed={}ms logs={:?}",
            started.elapsed().as_millis(),
            crate::diagnostics::recent_logs()
        );
    }
}
