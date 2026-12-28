//! Search across platforms and "related tracks" recommendations.
use crate::auth::Service;
use crate::model::{Source, Track};
use crate::store::{PreferenceProfile, Settings};
use crate::{api, archive, audius, jamendo, provider, websearch, ytdlp};
use anyhow::{Result, anyhow};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub type Exclude = HashSet<(Source, String)>;

/// Upper bound for one cross-platform search.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(8);
/// Upper bound for the whole `related` work (native + cross-platform).
const RELATED_TIMEOUT: Duration = Duration::from_secs(12);
/// Upper bound for the whole home feed (all seeds together).
const HOME_FEED_TIMEOUT: Duration = Duration::from_secs(14);

pub fn search_one(source: Source, q: &str, st: &Settings) -> Result<Vec<Track>> {
    match source {
        Source::Spotify => api::spotify_search(st, q),
        Source::Audius => audius::search(q),
        Source::Jamendo => {
            let cid = jamendo::client_id(st).unwrap_or_default();
            jamendo::search(&cid, q, 25)
        }
        Source::Archive => archive::search(q, 20),
        Source::SoundCloud if Service::SoundCloud.logged_in() => api::soundcloud_search(st, q),
        // Fast web endpoints first; yt-dlp only if they fail.
        Source::SoundCloud => websearch::soundcloud(q).or_else(|_| ytdlp::search(source, q, 20)),
        Source::YouTube => websearch::youtube(q).or_else(|_| ytdlp::search(source, q, 20)),
    }
}

fn search_one_cancel(
    source: Source,
    q: &str,
    st: &Settings,
    cancel: &AtomicBool,
) -> Result<Vec<Track>> {
    if cancel.load(Ordering::Relaxed) {
        return Err(anyhow!("Đã hủy tìm kiếm"));
    }
    match source {
        Source::Spotify => api::spotify_search(st, q),
        Source::Audius => audius::search(q),
        Source::Jamendo => {
            let cid = jamendo::client_id(st).unwrap_or_default();
            jamendo::search(&cid, q, 25)
        }
        Source::Archive => archive::search(q, 20),
        Source::SoundCloud if Service::SoundCloud.logged_in() => api::soundcloud_search(st, q),
        Source::SoundCloud => {
            websearch::soundcloud(q).or_else(|_| ytdlp::search_cancel(source, q, 20, cancel))
        }
        Source::YouTube => {
            websearch::youtube(q).or_else(|_| ytdlp::search_cancel(source, q, 20, cancel))
        }
    }
}

/// Round-robin merge, dropping duplicates.
pub fn interleave(lists: Vec<Vec<Track>>) -> Vec<Track> {
    let mut iters: Vec<_> = lists.into_iter().map(Vec::into_iter).collect();
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    loop {
        let mut any = false;
        for it in &mut iters {
            if let Some(t) = it.next() {
                any = true;
                if seen.insert((t.source, t.id.clone())) {
                    out.push(t);
                }
            }
        }
        if !any {
            return out;
        }
    }
}

/// One platform, or all of them mixed into a single list (`scope = None`).
pub fn search(scope: Option<Source>, q: &str, st: &Settings) -> Result<Vec<Track>> {
    search_filtered(scope, q, st, None)
}

/// Every platform or one of them, keeping tracks that would normally be hidden
/// per `hidden` (blocked / DRM-restricted items). `None` hides nothing.
pub fn search_filtered(
    scope: Option<Source>,
    q: &str,
    st: &Settings,
    hidden: Option<HiddenFilter>,
) -> Result<Vec<Track>> {
    let mut out = search_all_sources(scope, q, st)?;
    if let Some(hidden) = hidden {
        out.retain(|t| hidden.keep(t));
    }
    Ok(out)
}

/// Which tracks a search result list should leave out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HiddenFilter {
    pub show_drm: bool,
    pub show_archive_restricted: bool,
}

impl HiddenFilter {
    /// Show everything: used when the user turns the "hidden" switch on.
    pub const ALL: HiddenFilter = HiddenFilter {
        show_drm: true,
        show_archive_restricted: true,
    };

    pub fn keep(&self, t: &Track) -> bool {
        if !t.drm_restricted {
            return true;
        }
        if t.source == Source::Archive {
            self.show_archive_restricted
        } else {
            self.show_drm
        }
    }
}

fn search_all_sources(scope: Option<Source>, q: &str, st: &Settings) -> Result<Vec<Track>> {
    if let Some(s) = scope {
        return search_one(s, q, st);
    }
    let sources = provider::search_sources(st);
    let n_workers = sources.len().max(1);
    let jobs: Vec<Box<dyn FnOnce(&AtomicBool) -> Result<Vec<Track>> + Send>> = sources
        .iter()
        .map(|&s| {
            let q = q.to_string();
            let st = st.clone();
            Box::new(move |cancel: &AtomicBool| search_one_cancel(s, &q, &st, cancel))
                as Box<dyn FnOnce(&AtomicBool) -> Result<Vec<Track>> + Send>
        })
        .collect();
    let results = run_parallel(jobs, n_workers, SEARCH_TIMEOUT);
    let (mut ok, mut err) = (Vec::new(), None);
    for r in results {
        match r {
            Ok(v) => ok.push(v),
            Err(e) => err = err.or(Some(e)),
        }
    }
    if ok.is_empty() {
        return Err(err.unwrap_or_else(|| anyhow!("Không có kết quả")));
    }
    Ok(interleave(ok))
}

fn youtube_related(id: &str) -> Result<Vec<Track>> {
    websearch::youtube_related(id).or_else(|_| {
        // yt-dlp can read the same "Mix" playlist.
        let mut v = ytdlp::from_url(&format!("https://www.youtube.com/watch?v={id}&list=RD{id}"))?;
        v.retain(|t| t.id != id);
        v.truncate(40);
        Ok(v)
    })
}

fn fold_vietnamese(c: char) -> char {
    match c {
        'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ầ' | 'ấ' | 'ẩ'
        | 'ẫ' | 'ậ' => 'a',
        'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ' => 'e',
        'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị' => 'i',
        'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ờ' | 'ớ' | 'ở'
        | 'ỡ' | 'ợ' => 'o',
        'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự' => 'u',
        'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ' => 'y',
        'đ' => 'd',
        other => other,
    }
}

pub(crate) fn normalize_name(s: &str) -> String {
    s.to_lowercase()
        .chars()
        // Decomposed (NFD) input carries combining marks; drop them before
        // folding so both forms map to the same searchable text.
        .filter(|c| !matches!(c, '\u{0300}'..='\u{036f}' | '\u{200b}'..='\u{200d}' | '\u{feff}'))
        .map(fold_vietnamese)
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn tokens(s: &str) -> Vec<String> {
    normalize_name(s)
        .split_whitespace()
        .map(String::from)
        .collect()
}

fn recall(wanted: &[String], have: &[String]) -> f32 {
    if wanted.is_empty() {
        return 1.0;
    }
    let hits = wanted.iter().filter(|w| have.contains(w)).count();
    hits as f32 / wanted.len() as f32
}

/// Kind of recording named in the title. Two tracks with different kinds
/// (studio vs live vs remix vs cover ...) must never be merged.
pub(crate) fn version_tag(title: &str) -> &'static str {
    let n = normalize_name(title);
    let has = |w: &str| n.split_whitespace().any(|t| t == w);
    if has("live") {
        "live"
    } else if has("remix") {
        "remix"
    } else if has("cover") {
        "cover"
    } else if has("karaoke") {
        "karaoke"
    } else if has("instrumental") {
        "instrumental"
    } else if has("acoustic") {
        "acoustic"
    } else if has("nightcore") {
        "nightcore"
    } else if has("sped") || (has("speed") && has("up")) {
        "sped"
    } else if has("demo") {
        "demo"
    } else {
        "studio"
    }
}

fn score_candidate(cand: &Track, target: &Track) -> f32 {
    let wt = tokens(&target.title);
    let wa = tokens(&target.artist);
    let ct = tokens(&cand.title);
    let ca = tokens(&cand.artist);
    let title_recall = recall(&wt, &ct);
    let artist_recall = if wa.is_empty() { 1.0 } else { recall(&wa, &ca) };
    let dur_score = if target.duration_ms > 0 && cand.duration_ms > 0 {
        let diff = cand.duration_ms.abs_diff(target.duration_ms);
        (1.0 - (diff as f32 / target.duration_ms as f32).min(1.0)).max(0.0)
    } else {
        0.5
    };
    let playable = if !cand.url.is_empty() { 1.0 } else { 0.0 };
    let mut score = title_recall * 0.45 + artist_recall * 0.25 + dur_score * 0.2 + playable * 0.1;
    if !target.genres.is_empty() && !cand.genres.is_empty() {
        let overlap = cand
            .genres
            .iter()
            .filter(|g| target.genres.iter().any(|tg| tg == *g))
            .count();
        if overlap > 0 {
            score += (overlap as f32 * 0.08).min(0.16);
        }
    }
    let low = cand.title.to_lowercase();
    if [
        "cover",
        "karaoke",
        "live",
        "remix",
        "sped up",
        "speed up",
        "nightcore",
        "instrumental",
    ]
    .iter()
    .any(|k| low.contains(k))
    {
        score *= 0.6;
    }
    score
}

/// Same song and same kind of recording, close enough in length to be the
/// same audio across platforms.
fn same_recording(a: &Track, b: &Track) -> bool {
    if normalize_name(&a.title) != normalize_name(&b.title) {
        return false;
    }
    if version_tag(&a.title) != version_tag(&b.title) {
        return false;
    }
    if normalize_name(&a.artist) != normalize_name(&b.artist) {
        return false;
    }
    match (a.duration_ms, b.duration_ms) {
        (0, 0) => true,
        (x, y) if x > 0 && y > 0 => x.abs_diff(y) <= 3_000,
        _ => false,
    }
}

/// Limit repeated tracks from the same artist in the head of a recommendation
/// list while preserving relative score order.
pub fn diversify_by_artist(
    tracks: Vec<Track>,
    max_per_artist: usize,
    limit: usize,
) -> Vec<Track> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut head = Vec::new();
    let mut tail = Vec::new();
    for tr in tracks {
        let key = normalize_name(&tr.artist);
        if key.is_empty() {
            head.push(tr);
            continue;
        }
        let c = counts.entry(key).or_insert(0);
        if *c < max_per_artist {
            *c += 1;
            head.push(tr);
        } else {
            tail.push(tr);
        }
    }
    head.extend(tail);
    head.truncate(limit);
    head
}

/// Cross-platform dedup helper for queue auto-more.
pub fn same_title_key(t: &Track) -> String {
    format!("{}|{}", normalize_name(&t.title), version_tag(&t.title))
}
/// Deduplicate across platforms, keeping only the best score per recording.
/// Live/remix/cover versions and different recordings stay separate.
fn dedup_candidates(candidates: Vec<(f32, Track)>, target: &(Source, String)) -> Vec<(f32, Track)> {
    let mut kept: Vec<(f32, Track)> = Vec::new();
    let mut seen_id: HashSet<(Source, String)> = HashSet::new();
    for (score, tr) in candidates {
        let key = (tr.source, tr.id.clone());
        if key == *target || !seen_id.insert(key) {
            continue;
        }
        if let Some(slot) = kept.iter_mut().find(|(_, k)| same_recording(k, &tr)) {
            if score > slot.0 {
                *slot = (score, tr);
            }
        } else {
            kept.push((score, tr));
        }
    }
    kept
}

/// Run jobs in parallel with a concurrency limit and a real timeout.
/// When the deadline passes, `cancel` is set so workers that check it stop,
/// and workers waiting for a slot exit without running at all.
pub(crate) fn run_parallel<T, F>(jobs: Vec<F>, limit: usize, timeout: Duration) -> Vec<T>
where
    T: Send + 'static,
    F: FnOnce(&AtomicBool) -> T + Send + 'static,
{
    use std::sync::{Arc, Condvar, Mutex};
    let (tx, rx) = std::sync::mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let state = Arc::new((Mutex::new(0usize), Condvar::new()));
    let total = jobs.len();
    let limit = limit.max(1);
    if total == 0 {
        return Vec::new();
    }
    for job in jobs {
        let tx = tx.clone();
        let state = state.clone();
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            {
                let (lock, cvar) = &*state;
                let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    if *count < limit {
                        *count += 1;
                        break;
                    }
                    count = cvar
                        .wait_timeout(count, Duration::from_millis(10))
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
            }
            let res = job(&cancel);
            {
                let (lock, cvar) = &*state;
                let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
                *count = count.saturating_sub(1);
                cvar.notify_one();
            }
            let _ = tx.send(res);
        });
    }
    drop(tx);
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    while out.len() < total {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining) {
            Ok(v) => out.push(v),
            Err(_) => break,
        }
    }
    // Stop cooperating workers and wake any worker still waiting for a slot.
    cancel.store(true, Ordering::Relaxed);
    {
        let (lock, cvar) = &*state;
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        cvar.notify_all();
    }
    out
}

fn expired(deadline: Instant, cancel: &AtomicBool) -> bool {
    cancel.load(Ordering::Relaxed) || Instant::now() >= deadline
}

/// Same-platform suggestions, running inside the shared deadline.
fn native_candidates(t: &Track, cancel: &AtomicBool, deadline: Instant) -> Vec<(f32, Track)> {
    let mut out = Vec::new();
    let push = |v: Vec<Track>, out: &mut Vec<(f32, Track)>| {
        for tr in v {
            out.push((score_candidate(&tr, t), tr));
        }
    };
    match t.source {
        Source::YouTube => {
            if !expired(deadline, cancel) {
                if let Ok(v) = youtube_related(&t.id) {
                    push(v, &mut out);
                }
            }
        }
        Source::SoundCloud => {
            if !expired(deadline, cancel) {
                if let Ok(v) = websearch::soundcloud_related(&t.id) {
                    push(v, &mut out);
                }
            }
        }
        Source::Audius => {
            if !expired(deadline, cancel) {
                if let Ok(v) = audius::search(&t.artist) {
                    push(v, &mut out);
                }
            }
            if out.len() < 8 && !expired(deadline, cancel) {
                if let Ok(v) = audius::search(&format!("{} {}", t.artist, t.title)) {
                    push(v, &mut out);
                }
            }
            if out.len() < 5 && !expired(deadline, cancel) {
                if let Ok(found) = websearch::youtube(&format!("{} {}", t.artist, t.title)) {
                    if let Some(best) = ytdlp::best_match(&found, t) {
                        if !expired(deadline, cancel) {
                            if let Ok(v) = youtube_related(&best.id) {
                                push(v, &mut out);
                            }
                        }
                    }
                }
            }
        }
        Source::Jamendo => {
            let st: Settings = crate::store::load("settings.json");
            if let Some(cid) = jamendo::client_id(&st) {
                if !expired(deadline, cancel) {
                    if let Ok(v) = jamendo::related(&cid, t, 15) {
                        push(v, &mut out);
                    }
                }
            }
        }
        Source::Archive | Source::Spotify => {
            if !expired(deadline, cancel) {
                if let Ok(found) = websearch::youtube(&format!("{} {}", t.artist, t.title)) {
                    if let Some(best) = ytdlp::best_match(&found, t) {
                        if !expired(deadline, cancel) {
                            if let Ok(v) = youtube_related(&best.id) {
                                push(v, &mut out);
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

fn related_until(
    t: &Track,
    deadline: Instant,
    prefs: Option<&PreferenceProfile>,
) -> Result<Vec<Track>> {
    let st: Settings = crate::store::load("settings.json");
    let tkey = (t.source, t.id.clone());
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(anyhow!("Hết thời gian tìm bài đề xuất"));
    }

    let mut jobs: Vec<Box<dyn FnOnce(&AtomicBool) -> Vec<(f32, Track)> + Send>> = Vec::new();
    // Native, same-platform recommendations.
    {
        let target = t.clone();
        jobs.push(Box::new(move |cancel: &AtomicBool| {
            native_candidates(&target, cancel, deadline)
        }));
    }
    // Cross-platform: search the other active providers by artist + title so a track
    // playing on one platform can surface matching tracks elsewhere.
    let q = format!("{} {}", t.artist, t.title);
    let sources: Vec<Source> = provider::search_sources(&st)
        .into_iter()
        .filter(|s| *s != t.source && *s != Source::Archive)
        .collect();
    for src in sources {
        let q = q.clone();
        let st = st.clone();
        let target = t.clone();
        jobs.push(Box::new(move |cancel: &AtomicBool| {
            if expired(deadline, cancel) {
                return Vec::new();
            }
            search_one_cancel(src, &q, &st, cancel)
                .unwrap_or_default()
                .into_iter()
                .map(|tr| (score_candidate(&tr, &target), tr))
                .collect()
        }));
    }

    let remaining = deadline.saturating_duration_since(Instant::now());
    let results = if remaining.is_zero() {
        Vec::new()
    } else {
        run_parallel(jobs, 4, remaining)
    };
    let mut candidates: Vec<(f32, Track)> = results
        .into_iter()
        .flatten()
        .filter(|(_, tr)| !tr.drm_restricted && !prefs.is_some_and(|p| p.is_blocked(tr.source, &tr.id)))
        .collect();
    if let Some(p) = prefs {
        for (score, tr) in &mut candidates {
            *score += p.preference_bonus(tr);
        }
    }
    let mut scored = dedup_candidates(candidates, &tkey);
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let raw: Vec<Track> = scored.into_iter().map(|(_, tr)| tr).collect();
    if raw.is_empty() {
        return Err(anyhow!("Không tìm thấy bài đề xuất"));
    }
    Ok(diversify_by_artist(raw, 2, 40))
}

/// Tracks similar to `t`, from any platform. Bounded by `RELATED_TIMEOUT`.
pub fn related(t: &Track) -> Result<Vec<Track>> {
    related_until(t, Instant::now() + RELATED_TIMEOUT, None)
}

/// Tracks similar to `t`, scored with local `PreferenceProfile` and excluding
/// blocked/recent tracks.
pub fn related_for_prefs(
    t: &Track,
    prefs: Option<&PreferenceProfile>,
) -> Result<Vec<Track>> {
    related_until(t, Instant::now() + RELATED_TIMEOUT, prefs)
}

/// Tracks that show up in several lists come first, then by best position.
pub fn merge_ranked(lists: Vec<Vec<Track>>, exclude: &Exclude, limit: usize) -> Vec<Track> {
    let mut rows: Vec<(usize, usize, Track)> = Vec::new();
    let mut index: HashMap<(Source, String), usize> = HashMap::new();
    for list in lists {
        for (rank, t) in list.into_iter().enumerate() {
            let key = (t.source, t.id.clone());
            if exclude.contains(&key) {
                continue;
            }
            match index.get(&key) {
                Some(&i) => {
                    rows[i].0 += 1;
                    rows[i].1 = rows[i].1.min(rank);
                }
                None => {
                    index.insert(key, rows.len());
                    rows.push((1, rank, t));
                }
            }
        }
    }
    rows.sort_by_key(|(count, rank, _)| (std::cmp::Reverse(*count), *rank));
    rows.into_iter().take(limit).map(|r| r.2).collect()
}

struct HomeCache {
    at: Instant,
    tracks: Vec<Track>,
}

static HOME_CACHE: OnceLock<Mutex<Option<HomeCache>>> = OnceLock::new();
const HOME_CACHE_TTL: Duration = Duration::from_secs(20 * 60);

pub fn invalidate_home_cache() {
    if let Some(c) = HOME_CACHE.get() {
        if let Ok(mut g) = c.lock() {
            *g = None;
        }
    }
}

/// Home feed: related tracks of what the user played and liked.
/// Without any listening history, a mixed search of popular music.
pub fn home_feed(seeds: &[Track], exclude: &Exclude, st: &Settings) -> Result<Vec<Track>> {
    home_feed_with_prefs(seeds, exclude, st, None, false)
}

pub fn home_feed_with_prefs(
    seeds: &[Track],
    exclude: &Exclude,
    st: &Settings,
    prefs: Option<&PreferenceProfile>,
    force_refresh: bool,
) -> Result<Vec<Track>> {
    if !force_refresh {
        if let Some(c) = HOME_CACHE.get() {
            if let Ok(g) = c.lock() {
                if let Some(hit) = g.as_ref() {
                    if hit.at.elapsed() < HOME_CACHE_TTL {
                        let filtered: Vec<Track> = hit
                            .tracks
                            .iter()
                            .filter(|t| !t.drm_restricted && !prefs.is_some_and(|p| p.is_blocked(t.source, &t.id)))
                            .cloned()
                            .collect();
                        if !filtered.is_empty() {
                            return Ok(filtered);
                        }
                    }
                }
            }
        }
    }

    let raw = if seeds.is_empty() {
        search(None, "nhạc hot", st)?
            .into_iter()
            .filter(|t| !t.drm_restricted && !prefs.is_some_and(|p| p.is_blocked(t.source, &t.id)))
            .take(36)
            .collect()
    } else {
        let deadline = Instant::now() + HOME_FEED_TIMEOUT;
        let prefs_owned = prefs.cloned();
        let jobs: Vec<Box<dyn FnOnce(&AtomicBool) -> Result<Vec<Track>> + Send>> = seeds
            .iter()
            .map(|s| {
                let s = s.clone();
                let p = prefs_owned.clone();
                Box::new(move |cancel: &AtomicBool| {
                    if expired(deadline, cancel) {
                        return Err(anyhow!("Hết thời gian tải đề xuất"));
                    }
                    related_until(&s, deadline, p.as_ref())
                }) as Box<dyn FnOnce(&AtomicBool) -> Result<Vec<Track>> + Send>
            })
            .collect();
        let remaining = deadline.saturating_duration_since(Instant::now());
        let results = run_parallel(jobs, 4, remaining);
        let (mut lists, mut err) = (Vec::new(), None);
        for r in results {
            match r {
                Ok(v) => lists.push(v),
                Err(e) => err = err.or(Some(e)),
            }
        }
        if lists.is_empty() {
            return Err(err.unwrap_or_else(|| anyhow!("Không có đề xuất")));
        }
        let mut combined = merge_ranked(lists, exclude, 64);
        combined.retain(|t| !t.drm_restricted && !prefs.is_some_and(|p| p.is_blocked(t.source, &t.id)));
        if let Some(p) = prefs {
            combined.sort_by(|a, b| {
                p.preference_bonus(b)
                    .total_cmp(&p.preference_bonus(a))
            });
        }
        diversify_by_artist(combined, 2, 48)
    };

    let cache = HOME_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(mut g) = cache.lock() {
        *g = Some(HomeCache {
            at: Instant::now(),
            tracks: raw.clone(),
        });
    }
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(source: Source, id: &str, title: &str, artist: &str, duration_ms: u64) -> Track {
        Track {
            source,
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            duration_ms,
            art_url: None,
            url: "u".into(),
            license: None,
            attribution: None,
            genres: vec![],
            drm_restricted: false,
        }
    }
    fn t(source: Source, id: &str) -> Track {
        track(source, id, id, "", 1)
    }
    fn ids(v: &[Track]) -> Vec<&str> {
        v.iter().map(|t| t.id.as_str()).collect()
    }

    #[test]
    fn interleave_alternates_platforms_and_drops_duplicates() {
        let y = vec![
            t(Source::YouTube, "y1"),
            t(Source::YouTube, "y2"),
            t(Source::YouTube, "y3"),
        ];
        let s = vec![t(Source::SoundCloud, "s1"), t(Source::YouTube, "y2")];
        assert_eq!(ids(&interleave(vec![y, s])), ["y1", "s1", "y2", "y3"]);
    }

    #[test]
    fn score_prefers_matching_title_artist() {
        let target = track(Source::YouTube, "t", "Hello World", "Artist", 200_000);
        let good = track(Source::SoundCloud, "g", "Hello World", "Artist", 201_000);
        let bad = track(Source::SoundCloud, "b", "Other Song", "Someone", 300_000);
        assert!(score_candidate(&good, &target) > score_candidate(&bad, &target));
    }

    #[test]
    fn normalize_handles_case_accents_and_decomposed_unicode() {
        let composed = "Đừng Làm Anh Khóc";
        // "Đừng" written as decomposed combining marks.
        let decomposed = "Đu\u{031b}\u{0300}ng La\u{0300}m Anh Kho\u{0301}c";
        assert_eq!(normalize_name(composed), "dung lam anh khoc");
        assert_eq!(normalize_name(composed), normalize_name(decomposed));
        assert_eq!(normalize_name("  Hello,  World!! "), "hello world");
    }

    #[test]
    fn dedup_keeps_versions_and_different_recordings_apart() {
        let studio = track(Source::YouTube, "yt", "Song A", "Artist", 200_000);
        let live = track(Source::SoundCloud, "sc", "Song A (Live)", "Artist", 201_000);
        let remix = track(
            Source::SoundCloud,
            "rm",
            "Song A (Remix)",
            "Artist",
            200_000,
        );
        let cover = track(
            Source::SoundCloud,
            "cv",
            "Song A (Cover)",
            "Artist",
            200_500,
        );
        let same = track(Source::Audius, "au", "Song A", "Artist", 202_000);
        let other = track(Source::Audius, "au2", "Song A", "Artist", 260_000);
        let target = (Source::Audius, "target".to_string());
        let got = dedup_candidates(
            vec![
                (0.9, studio),
                (0.95, live),
                (0.94, remix),
                (0.93, cover),
                (0.99, same),
                (0.7, other),
            ],
            &target,
        );
        let got_ids: Vec<&str> = got.iter().map(|(_, t)| t.id.as_str()).collect();
        // same replaces studio (same recording), others stay separate.
        assert!(got_ids.contains(&"au"));
        assert!(!got_ids.contains(&"yt"));
        for id in ["sc", "rm", "cv", "au2"] {
            assert!(got_ids.contains(&id), "missing {id} in {got_ids:?}");
        }
        assert_eq!(got.len(), 5);
    }

    #[test]
    fn dedup_merges_same_recording_across_platforms() {
        let a = track(
            Source::YouTube,
            "yt",
            "Đừng Làm Anh Khóc",
            "Artist",
            200_000,
        );
        let b = track(
            Source::SoundCloud,
            "sc",
            "Dung lam anh khoc",
            "Artist",
            202_500,
        );
        let target = (Source::Audius, "target".to_string());
        let got = dedup_candidates(vec![(0.8, a), (0.9, b)], &target);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1.id, "sc");
    }

    #[test]
    fn run_parallel_times_out_and_cancels_workers() {
        let observed = std::sync::Arc::new(AtomicBool::new(false));
        let observer = observed.clone();
        let jobs: Vec<Box<dyn FnOnce(&AtomicBool) + Send>> = vec![Box::new(move |cancel| {
            let start = Instant::now();
            while !cancel.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(2) {
                std::thread::sleep(Duration::from_millis(5));
            }
            if cancel.load(Ordering::Relaxed) {
                observer.store(true, Ordering::Relaxed);
            }
        })];
        let started = Instant::now();
        let out = run_parallel(jobs, 1, Duration::from_millis(50));
        assert!(out.is_empty());
        assert!(started.elapsed() < Duration::from_millis(500));
        let wait = Instant::now();
        while !observed.load(Ordering::Relaxed) && wait.elapsed() < Duration::from_millis(500) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            observed.load(Ordering::Relaxed),
            "worker did not see the cancel flag"
        );
    }

    #[test]
    fn ranking_prefers_repeats_and_honours_exclusions() {
        let y = |i| t(Source::YouTube, i);
        let lists = vec![vec![y("a"), y("b"), y("c")], vec![y("c"), y("d")]];
        assert_eq!(
            ids(&merge_ranked(lists.clone(), &Exclude::new(), 10)),
            ["c", "a", "b", "d"]
        );
        let ex: Exclude = [(Source::YouTube, "b".to_string())].into();
        assert_eq!(ids(&merge_ranked(lists.clone(), &ex, 2)), ["c", "a"]);
        // Same id on another platform is a different track.
        let mixed = vec![vec![t(Source::SoundCloud, "c")], lists[1].clone()];
        assert_eq!(merge_ranked(mixed, &Exclude::new(), 10).len(), 3);
    }

    #[test]
    fn diversify_by_artist_limits_head_repeats() {
        let a1 = track(Source::YouTube, "1", "S1", "SameArtist", 100);
        let a2 = track(Source::YouTube, "2", "S2", "SameArtist", 100);
        let a3 = track(Source::YouTube, "3", "S3", "SameArtist", 100);
        let b1 = track(Source::YouTube, "4", "S4", "OtherArtist", 100);
        let got = diversify_by_artist(vec![a1, a2, a3, b1], 2, 3);
        assert_eq!(ids(&got), ["1", "2", "4"]);
    }

    #[test]
    fn score_candidate_boosts_matching_genres() {
        let mut target = track(Source::Audius, "t", "Night Walk", "Artist A", 200_000);
        target.genres = vec!["lofi".into(), "chill".into()];
        let mut same_genre = track(Source::SoundCloud, "c1", "Evening Rain", "Artist B", 200_000);
        same_genre.genres = vec!["lofi".into()];
        let mut diff_genre = track(Source::SoundCloud, "c2", "Evening Rain", "Artist B", 200_000);
        diff_genre.genres = vec!["metal".into()];
        assert!(score_candidate(&same_genre, &target) > score_candidate(&diff_genre, &target));
    }
}
