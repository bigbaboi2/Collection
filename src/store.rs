//! Settings, library and tokens on disk (%APPDATA%\DuckTune).
use crate::model::{Source, Track};
use crate::queue::Queue;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let d = base.join("DuckTune");
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn cache_dir() -> PathBuf {
    let d = data_dir().join("cache");
    let _ = std::fs::create_dir_all(&d);
    d
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub spotify_client_id: String,
    pub yt_client_id: String,
    pub yt_client_secret: String,
    pub sc_client_id: String,
    pub sc_client_secret: String,
    pub jamendo_client_id: String,
    pub enable_archive: bool,
    pub volume: f32,
    /// Play a Spotify track through YouTube when direct streaming fails.
    pub spotify_fallback: bool,
    /// When the queue ends, keep going with related tracks.
    pub autoplay: bool,
    /// Show diagnostics (RAM, CPU, timings) in settings.
    pub diagnostics: bool,
    /// Hide to system tray instead of exiting when closing the window.
    pub close_to_tray: bool,
    /// Register DuckTune in Windows startup (HKCU\...\Run).
    pub start_with_windows: bool,
    /// Start hidden in the system tray on launch.
    pub start_minimized: bool,
    /// Output endpoint the user picked (`audio::DeviceInfo::key`). `None` means
    /// "wherever Windows currently sends audio".
    pub output_device: Option<String>,
    /// Keep following the Windows default device when headphones are plugged or
    /// pulled, instead of staying on the endpoint chosen at play time.
    pub follow_system_device: bool,
    /// Move playback to the default output when the current device disappears.
    pub fallback_on_disconnect: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            spotify_client_id: String::new(),
            yt_client_id: String::new(),
            yt_client_secret: String::new(),
            sc_client_id: String::new(),
            sc_client_secret: String::new(),
            jamendo_client_id: String::new(),
            enable_archive: false,
            volume: 0.7,
            spotify_fallback: true,
            autoplay: true,
            diagnostics: false,
            close_to_tray: false,
            start_with_windows: false,
            start_minimized: false,
            output_device: None,
            follow_system_device: true,
            fallback_on_disconnect: true,
        }
    }
}

const MAX_ARTIST_PREFS: usize = 200;
const MAX_GENRE_PREFS: usize = 60;
const MAX_BLOCKED: usize = 500;

fn norm_pref_key(s: &str) -> String {
    s.trim().to_ascii_lowercase()
}

fn cap_score_map(map: &mut HashMap<String, f32>, cap: usize) {
    if map.len() <= cap {
        return;
    }
    let mut entries: Vec<(String, f32)> = map.drain().collect();
    entries.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
    entries.truncate(cap);
    for (k, v) in entries {
        map.insert(k, v * 0.9);
    }
}

/// Compact local preference profile learned from playback behavior.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PreferenceProfile {
    pub artist_scores: HashMap<String, f32>,
    pub genre_scores: HashMap<String, f32>,
    pub blocked: HashSet<(Source, String)>,
}

impl PreferenceProfile {
    pub fn is_blocked(&self, source: Source, id: &str) -> bool {
        self.blocked.iter().any(|(s, i)| *s == source && i == id)
    }

    pub fn record_signal(&mut self, t: &Track, delta: f32) {
        let artist = norm_pref_key(&t.artist);
        if !artist.is_empty() && artist != "unknown" {
            let e = self.artist_scores.entry(artist).or_insert(0.0);
            *e = (*e + delta).clamp(-10.0, 25.0);
            cap_score_map(&mut self.artist_scores, MAX_ARTIST_PREFS);
        }
        let mut tags = t.genres.clone();
        if tags.is_empty() {
            tags = crate::model::infer_title_genres(&t.title);
        }
        for g in tags {
            let k = norm_pref_key(&g);
            if k.is_empty() {
                continue;
            }
            let e = self.genre_scores.entry(k).or_insert(0.0);
            *e = (*e + delta * 0.7).clamp(-10.0, 25.0);
        }
        cap_score_map(&mut self.genre_scores, MAX_GENRE_PREFS);
    }

    pub fn block_track(&mut self, t: &Track) {
        if self.blocked.len() >= MAX_BLOCKED {
            if let Some(first) = self.blocked.iter().next().cloned() {
                self.blocked.remove(&first);
            }
        }
        self.blocked.insert((t.source, t.id.clone()));
        self.record_signal(t, -1.2);
    }

    pub fn unblock_track(&mut self, t: &Track) -> bool {
        self.blocked.remove(&(t.source, t.id.clone()))
    }

    pub fn preference_bonus(&self, t: &Track) -> f32 {
        let mut score = 0.0_f32;
        let artist = norm_pref_key(&t.artist);
        if let Some(&s) = self.artist_scores.get(&artist) {
            score += (s * 0.08).clamp(-0.6, 1.0);
        }
        let tags = if t.genres.is_empty() {
            crate::model::infer_title_genres(&t.title)
        } else {
            t.genres.clone()
        };
        let mut g_sum = 0.0_f32;
        let mut g_n = 0usize;
        for g in tags {
            if let Some(&s) = self.genre_scores.get(&norm_pref_key(&g)) {
                g_sum += (s * 0.06).clamp(-0.4, 0.7);
                g_n += 1;
            }
        }
        if g_n > 0 {
            score += (g_sum / g_n as f32).clamp(-0.4, 0.7);
        }
        score
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    pub favorites: Vec<Track>,
    pub history: Vec<Track>,
    pub queue: Queue,
    pub prefs: PreferenceProfile,
}

impl Library {
    pub fn is_favorite(&self, t: &Track) -> bool {
        self.favorites.iter().any(|f| f.key() == t.key())
    }

    pub fn toggle_favorite(&mut self, t: &Track) {
        if self.is_favorite(t) {
            self.favorites.retain(|f| f.key() != t.key());
        } else {
            self.favorites.insert(0, t.clone());
            self.prefs.record_signal(t, 2.0);
        }
    }

    pub fn add_history(&mut self, t: &Track) {
        self.history.retain(|h| h.key() != t.key());
        self.history.insert(0, t.clone());
        self.history.truncate(200);
    }
}

pub fn load<T: DeserializeOwned + Default>(name: &str) -> T {
    std::fs::read(data_dir().join(name))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save<T: Serialize>(name: &str, value: &T) {
    if let Ok(b) = serde_json::to_vec(value) {
        write_atomic(&data_dir().join(name), &b);
    }
}

fn write_atomic(path: &std::path::Path, bytes: &[u8]) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let tmp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
    let _ = std::fs::remove_file(&tmp);
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Token {
    pub access: String,
    pub refresh: Option<String>,
    /// Unix seconds.
    pub expires: u64,
}

pub fn load_token(name: &str) -> Option<Token> {
    let raw = std::fs::read(data_dir().join(format!("{name}.token"))).ok()?;
    serde_json::from_slice(&crypt(&raw, false)?).ok()
}

pub fn has_token(name: &str) -> bool {
    data_dir().join(format!("{name}.token")).is_file()
}

pub fn save_token(name: &str, t: &Token) -> bool {
    let Ok(plain) = serde_json::to_vec(t) else {
        return false;
    };
    let Some(sealed) = crypt(&plain, true) else {
        return false;
    };
    write_atomic(&data_dir().join(format!("{name}.token")), &sealed);
    true
}

pub fn delete_token(name: &str) {
    let _ = std::fs::remove_file(data_dir().join(format!("{name}.token")));
}

/// Windows DPAPI: the file is only readable by the same Windows user.
fn crypt(data: &[u8], encrypt: bool) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::*;
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: `input` outlives the call; `out` is allocated by DPAPI and freed below.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                &mut out,
            )
        };
        if ok == 0 {
            return None;
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData as _);
        Some(v)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn dpapi_round_trip() {
        let sealed = super::crypt(b"secret-token", true).unwrap();
        assert_ne!(sealed, b"secret-token");
        assert_eq!(super::crypt(&sealed, false).unwrap(), b"secret-token");
    }

    #[test]
    fn preference_profile_tracks_signals_and_blocks() {
        let mut p = super::PreferenceProfile::default();
        let t = crate::model::Track {
            source: crate::model::Source::YouTube,
            id: "t1".into(),
            title: "Lofi Beats".into(),
            artist: "Chill Artist".into(),
            duration_ms: 180_000,
            art_url: None,
            url: "https://music.youtube.com/watch?v=t1".into(),
            license: None,
            attribution: None,
            genres: vec!["lofi".into()],
            drm_restricted: false,
        };
        p.record_signal(&t, 2.0);
        assert!(p.preference_bonus(&t) > 0.0);
        p.block_track(&t);
        assert!(p.is_blocked(t.source, &t.id));
        assert!(p.unblock_track(&t));
        assert!(!p.is_blocked(t.source, &t.id));
    }
}
