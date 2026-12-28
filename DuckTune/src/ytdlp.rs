//! yt-dlp (+ Deno) helper processes: search, resolve audio, install.
use crate::model::{Source, Track};
use crate::{api, net, store};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn bin_dir() -> PathBuf {
    store::data_dir().join("bin")
}

/// Look next to the app, then in the app data folder, then in PATH.
pub fn find_tool(exe: &str) -> Option<PathBuf> {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from));
    beside
        .into_iter()
        .chain([bin_dir()])
        .chain(
            std::env::var_os("PATH")
                .iter()
                .flat_map(std::env::split_paths),
        )
        .map(|d| d.join(exe))
        .find(|p| p.is_file())
}

fn command() -> Result<Command> {
    let exe = find_tool("yt-dlp.exe")
        .ok_or_else(|| anyhow!("Chưa có yt-dlp. Vào Cài đặt → “Tải công cụ phát nhạc”."))?;
    let mut c = Command::new(exe);
    c.creation_flags(CREATE_NO_WINDOW).args([
        "--no-warnings",
        "--encoding",
        "utf-8",
        "--ignore-config",
        "--socket-timeout",
        "20",
    ]);
    if let Some(deno) = find_tool("deno.exe") {
        c.arg("--js-runtimes")
            .arg(format!("deno:{}", deno.display()));
    }
    Ok(c)
}

fn run(mut c: Command) -> Result<String> {
    let out = c.output().context("Không chạy được yt-dlp")?;
    parse_output(out)
}

fn parse_output(out: std::process::Output) -> Result<String> {
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    // With --ignore-errors a partial result is still useful.
    if !out.status.success() && !stdout.trim_start().starts_with('{') {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!(
            "yt-dlp: {}",
            err.lines()
                .rev()
                .find(|l| l.contains("ERROR"))
                .unwrap_or("lỗi không rõ")
        );
    }
    Ok(stdout)
}

/// Run yt-dlp while allowing a newer track selection to cancel the old one.
/// `Command::output` cannot be cancelled, which used to leave several heavy
/// yt-dlp processes alive when the user clicked through a list quickly.
pub(crate) fn kill_process_tree(pid: u32) {
    // yt-dlp may start Deno for YouTube JS challenges. Killing only the
    // parent leaves that helper burning CPU after a new song is selected.
    let _ = Command::new("taskkill")
        .creation_flags(CREATE_NO_WINDOW)
        .arg("/PID")
        .arg(pid.to_string())
        .args(["/T", "/F"])
        .status();
}

fn run_cancelable(mut c: Command, cancel: &std::sync::atomic::AtomicBool) -> Result<String> {
    let mut child = c
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("Không chạy được yt-dlp")?;
    // Drain both pipes on helper threads so a verbose yt-dlp invocation cannot
    // block while the controller is polling it for cancellation.
    let stdout = child.stdout.take().map(|mut r| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = r.read_to_end(&mut b);
            b
        })
    });
    let stderr = child.stderr.take().map(|mut r| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = r.read_to_end(&mut b);
            b
        })
    });
    loop {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            kill_process_tree(child.id());
            let _ = child.kill();
            let _ = child.wait();
            bail!("Đã hủy yêu cầu phát cũ");
        }
        if let Some(status) = child.try_wait()? {
            let out = std::process::Output {
                status,
                stdout: stdout
                    .map(|h| h.join().unwrap_or_default())
                    .unwrap_or_default(),
                stderr: stderr
                    .map(|h| h.join().unwrap_or_default())
                    .unwrap_or_default(),
            };
            return parse_output(out);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn entry_to_track(e: &Value) -> Option<Track> {
    let page = e["webpage_url"].as_str().or_else(|| e["url"].as_str())?;
    let title = e["title"].as_str()?;
    let artist = ["artist", "uploader", "channel"]
        .iter()
        .find_map(|k| e[*k].as_str())
        .unwrap_or_default();
    let ms = (e["duration"].as_f64().unwrap_or(0.0) * 1000.0) as u64;
    let id = e["id"].as_str().unwrap_or(page);
    if page.contains("soundcloud.com") {
        Some(Track {
            source: Source::SoundCloud,
            id: format!("soundcloud:tracks:{id}"),
            title: title.into(),
            artist: artist.into(),
            duration_ms: ms,
            art_url: e["thumbnail"].as_str().map(String::from),
            url: page.into(),
            license: None,
            attribution: None,
            genres: crate::model::infer_title_genres(title),
            drm_restricted: false,
        })
    } else if page.contains("youtube.com") || page.contains("youtu.be") {
        Some(api::youtube_track(id, title, artist, ms))
    } else {
        None
    }
}

fn tracks_from(json: &str) -> Result<Vec<Track>> {
    let v: Value = serde_json::from_str(json).context("yt-dlp trả dữ liệu lạ")?;
    Ok(match v["entries"].as_array() {
        Some(list) => list.iter().filter_map(entry_to_track).collect(),
        None => entry_to_track(&v).into_iter().collect(),
    })
}

fn search_command(source: Source, q: &str, limit: usize) -> Result<Command> {
    let mut c = command()?;
    match source {
        // SoundCloud flat results carry no titles, so extract each one.
        Source::SoundCloud => c.args([
            "--ignore-errors",
            "-J",
            "--",
            &format!("scsearch{}:{q}", limit.min(15)),
        ]),
        _ => c.args([
            "--flat-playlist",
            "-J",
            "--",
            &format!("ytsearch{limit}:{q}"),
        ]),
    };
    Ok(c)
}

pub fn search(source: Source, q: &str, limit: usize) -> Result<Vec<Track>> {
    tracks_from(&run(search_command(source, q, limit)?)?)
}

/// Like `search`, but stops the yt-dlp process tree when `cancel` is set.
pub fn search_cancel(
    source: Source,
    q: &str,
    limit: usize,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Vec<Track>> {
    let c = search_command(source, q, limit)?;
    tracks_from(&run_cancelable(c, cancel)?)
}

/// Tracks behind a pasted YouTube / SoundCloud link (single track or playlist).
pub fn from_url(url: &str) -> Result<Vec<Track>> {
    let mut c = command()?;
    let flat = !url.contains("soundcloud.com");
    if flat {
        c.arg("--flat-playlist");
    }
    c.args([
        "--ignore-errors",
        "--playlist-end",
        if flat { "300" } else { "50" },
        "-J",
        "--",
        url,
    ]);
    tracks_from(&run(c)?)
}

#[derive(Clone)]
pub enum Resolved {
    Http {
        url: String,
        headers: Vec<(String, String)>,
        ext: String,
        filesize: u64,
        format_id: String,
        info_json: Option<PathBuf>,
    },
    File(PathBuf),
}

struct ResolveCacheEntry {
    at: Instant,
    resolved: Resolved,
    duration_ms: u64,
}

static RESOLVE_CACHE: OnceLock<Mutex<HashMap<String, ResolveCacheEntry>>> = OnceLock::new();

// Only containers/codecs the built-in decoder supports (no Opus/WebM).
const FORMAT: &str = "bestaudio[ext=m4a][protocol=https]/bestaudio[ext=mp3][protocol^=http]/bestaudio[ext=m4a]/bestaudio[ext=mp3]/18";

pub fn invalidate_cache(page_url: &str) {
    if let Some(cache) = RESOLVE_CACHE.get() {
        cache.lock().unwrap().remove(page_url);
    }
}

pub fn pipe_from_info(
    info_json: Option<&std::path::Path>,
    format_id: &str,
    page_url: &str,
) -> Result<Command> {
    if let Some(p) = info_json {
        if p.is_file() && !format_id.is_empty() {
            let mut c = command()?;
            c.args([
                "-4",
                "--quiet",
                "--no-warnings",
                "--load-info-json",
            ])
            .arg(p)
            .args(["-f", format_id, "-o", "-"]);
            return Ok(c);
        }
    }
    pipe_command(page_url)
}

pub fn pipe_command(page_url: &str) -> Result<Command> {
    let mut c = command()?;
    c.args([
        "-4",
        "--no-playlist",
        "--quiet",
        "--no-warnings",
        "-f",
        FORMAT,
        "-o",
        "-",
        "--",
        page_url,
    ]);
    Ok(c)
}

pub fn download_to_cache(
    page_url: &str,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<PathBuf> {
    let name = Sha256::digest(page_url.as_bytes())
        .iter()
        .take(12)
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let path = store::cache_dir().join(format!("{name}.m4a"));
    if !path.is_file() {
        let mut c = command()?;
        c.args([
            "--no-playlist",
            "-f",
            FORMAT,
            "--fixup",
            "never",
            "--concurrent-fragments",
            "8",
            "-o",
        ])
        .arg(&path)
        .args(["--", page_url]);
        run_cancelable(c, cancel)?;
    }
    Ok(path)
}

/// Returns the audio location and its duration in ms (0 if unknown).
pub fn resolve(page_url: &str, cancel: &std::sync::atomic::AtomicBool) -> Result<(Resolved, u64)> {
    resolve_with_client(page_url, None, cancel)
}

/// Resolve using an optional yt-dlp YouTube `player_client` (e.g. `"android_vr"`).
pub fn resolve_with_client(
    page_url: &str,
    player_client: Option<&str>,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<(Resolved, u64)> {
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        bail!("Đã hủy yêu cầu phát cũ");
    }
    let cache = RESOLVE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let mut cache = cache.lock().unwrap();
        if let Some(entry) = cache.get_mut(page_url) {
            // Cached files on disk survive URL expiry, so they can be reused
            // much longer than direct HTTP links.
            let ttl = match &entry.resolved {
                Resolved::File(_) => Duration::from_secs(24 * 60 * 60),
                Resolved::Http { .. } => Duration::from_secs(5 * 60),
            };
            let still_valid = entry.at.elapsed() < ttl
                && match &entry.resolved {
                    Resolved::File(p) => p.is_file(),
                    Resolved::Http { .. } => true,
                };
            if still_valid {
                entry.at = Instant::now();
                let resolved = entry.resolved.clone();
                let duration_ms = entry.duration_ms;
                drop(cache);
                return Ok((resolved, duration_ms));
            }
        }
    }

    // If a cached file for this page already exists on disk, reuse it without
    // running yt-dlp again (avoids the multi-second -J resolve).
    let cached_name: String = Sha256::digest(page_url.as_bytes())
        .iter()
        .take(12)
        .map(|b| format!("{b:02x}"))
        .collect();
    for ext in ["m4a", "mp3", "ogg", "wav", "flac"] {
        let path = store::cache_dir().join(format!("{cached_name}.{ext}"));
        if path.is_file() {
            let mut cache = cache.lock().unwrap();
            cache.insert(
                page_url.to_string(),
                ResolveCacheEntry {
                    at: Instant::now(),
                    resolved: Resolved::File(path.clone()),
                    duration_ms: 0,
                },
            );
            drop(cache);
            return Ok((Resolved::File(path), 0));
        }
    }

    let mut c = command()?;
    c.args(["-4", "--no-playlist", "-f", FORMAT]);
    if let Some(client) = player_client {
        c.args(["--extractor-args", &format!("youtube:player_client={client}")]);
    }
    c.args(["-J", "--", page_url]);
    let json = run_cancelable(c, cancel)?;
    let v: Value = serde_json::from_str(&json).context("yt-dlp trả dữ liệu lạ")?;
    let ext = v["ext"].as_str().unwrap_or("m4a").to_string();
    let duration_ms = (v["duration"].as_f64().unwrap_or(0.0) * 1000.0) as u64;
    let resolved = if matches!(v["protocol"].as_str(), Some("https" | "http")) {
        let url = v["url"]
            .as_str()
            .context("Không có link âm thanh")?
            .to_string();
        let headers = v["http_headers"]
            .as_object()
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let filesize = v["filesize"]
            .as_u64()
            .or_else(|| v["filesize_approx"].as_u64())
            .unwrap_or(0);
        let format_id = v["format_id"].as_str().unwrap_or_default().to_string();
        let info_path = store::cache_dir().join(format!("{cached_name}.info.json"));
        let info_json = if std::fs::write(&info_path, json.as_bytes()).is_ok() {
            Some(info_path)
        } else {
            None
        };
        Resolved::Http {
            url,
            headers,
            ext,
            filesize,
            format_id,
            info_json,
        }
    } else {
        // Segmented (HLS) audio: let yt-dlp assemble it into a cache file.
        let name = Sha256::digest(page_url.as_bytes())
            .iter()
            .take(12)
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let path = store::cache_dir().join(format!("{name}.{ext}"));
        if !path.is_file() {
            let mut c = command()?;
            c.args([
                "--no-playlist",
                "-f",
                FORMAT,
                "--fixup",
                "never",
                "--concurrent-fragments",
                "8",
                "-o",
            ])
            .arg(&path)
            .args(["--", page_url]);
            run_cancelable(c, cancel)?;
        }
        Resolved::File(path)
    };
    let mut cache = cache.lock().unwrap();
    cache.insert(
        page_url.to_string(),
        ResolveCacheEntry {
            at: Instant::now(),
            resolved: resolved.clone(),
            duration_ms,
        },
    );
    if cache.len() > 128 {
        if let Some(key) = cache
            .iter()
            .min_by_key(|(_, e)| e.at)
            .map(|(k, _)| k.clone())
        {
            cache.remove(&key);
        }
    }
    Ok((resolved, duration_ms))
}

/// Keep the audio cache below `max` bytes, oldest files first.
pub fn trim_cache(max: u64) {
    let Ok(dir) = std::fs::read_dir(store::cache_dir()) else {
        return;
    };
    let mut files: Vec<_> = dir
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().ok()?, m.len(), e.path()))
        })
        .collect();
    files.sort();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    for (_, len, path) in files {
        if total <= max {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total -= len;
        }
    }
}

const NOISE: &[&str] = &[
    "official",
    "video",
    "audio",
    "lyrics",
    "hd",
    "4k",
    "remaster",
    "remastered",
    "mv",
    "music",
    "topic",
    "vevo",
    "visualizer",
    "clip",
    "full",
    "hq",
    "live",
];

fn clean_words(value: &str) -> Vec<String> {
    value
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .map(String::from)
        .filter(|w| !NOISE.contains(&w.as_str()))
        .collect()
}

fn norm_artist(value: &str) -> String {
    value
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// Recall of `wanted` tokens found in `have` (extra words in `have` don't hurt).
fn recall(wanted: &[String], have: &[String]) -> f32 {
    if wanted.is_empty() {
        return 1.0;
    }
    let hits = wanted.iter().filter(|w| have.contains(w)).count();
    hits as f32 / wanted.len() as f32
}

/// Choose a result with matching title and artist. Duration is only a tie
/// breaker; using it as the primary signal caused covers and adjacent songs
/// to win when a catalogue track was resolved through YouTube.
pub fn best_match<'a>(candidates: &'a [Track], target: &Track) -> Option<&'a Track> {
    let wanted_title = clean_words(&target.title);
    let wanted_artist = clean_words(&target.artist);
    let wanted_artist_norm = norm_artist(&target.artist);
    candidates
        .iter()
        .filter_map(|c| {
            let title = clean_words(&c.title);
            let artist = clean_words(&c.artist);
            let title_recall = recall(&wanted_title, &title);
            // If we have no title tokens to compare, accept anything non-empty.
            if !wanted_title.is_empty() && title_recall < 0.50 {
                return None;
            }
            let artist_ok = if wanted_artist.is_empty() || wanted_artist_norm.is_empty() {
                true
            } else {
                let artist_recall = recall(&wanted_artist, &artist);
                let cand_norm = norm_artist(&c.artist);
                artist_recall >= 0.25
                    || (!cand_norm.is_empty()
                        && (cand_norm.contains(&wanted_artist_norm)
                            || wanted_artist_norm.contains(&cand_norm)))
            };
            if !artist_ok {
                return None;
            }
            if target.duration_ms > 0 && c.duration_ms > 0 {
                let tol = (target.duration_ms as i64 * 20 / 100)
                    .max(20_000)
                    .min(60_000) as u64;
                if c.duration_ms.abs_diff(target.duration_ms) > tol {
                    return None;
                }
            }
            let lower = c.title.to_lowercase();
            let wanted = target.title.to_lowercase();
            let variant = [
                "live",
                "cover",
                "karaoke",
                "remix",
                "instrumental",
                "sped up",
                "nightcore",
                "8d",
            ]
            .iter()
            .any(|w| lower.contains(w) && !wanted.contains(w));
            let duration_penalty = if target.duration_ms == 0 || c.duration_ms == 0 {
                0.0
            } else {
                (c.duration_ms.abs_diff(target.duration_ms).min(120_000) as f32 / 120_000.0) * 0.25
            };
            let title_bonus = if clean_words(&c.title) == wanted_title && !wanted_title.is_empty() {
                0.10
            } else {
                0.0
            };
            let score = title_recall * 0.62
                + if wanted_artist.is_empty() {
                    0.0
                } else {
                    recall(&wanted_artist, &artist) * 0.28
                }
                + title_bonus
                - duration_penalty
                - if variant { 0.22 } else { 0.0 };
            Some((score, c))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, c)| c)
}

fn download(url: &str) -> Result<Vec<u8>> {
    let mut r = net::agent().get(url).call()?;
    if !r.status().is_success() {
        bail!("HTTP {} khi tải {url}", r.status());
    }
    let mut buf = Vec::new();
    r.body_mut()
        .as_reader()
        .take(200 * 1024 * 1024)
        .read_to_end(&mut buf)?;
    Ok(buf)
}

/// Does `sums` list the SHA-256 of `data`? (for `name`, when the file lists several)
pub fn checksum_ok(data: &[u8], sums: &str, name: Option<&str>) -> bool {
    let hash: String = Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    sums.lines()
        .filter(|l| name.is_none_or(|n| l.split_whitespace().last() == Some(n)))
        .flat_map(str::split_whitespace)
        .any(|w| w.eq_ignore_ascii_case(&hash))
}

/// Download yt-dlp and Deno from their official GitHub releases, verifying checksums.
pub fn install(progress: impl Fn(&str)) -> Result<()> {
    let dir = bin_dir();
    std::fs::create_dir_all(&dir)?;
    let base = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
    progress("Đang tải yt-dlp…");
    let exe = download(&format!("{base}/yt-dlp.exe"))?;
    let sums = String::from_utf8(download(&format!("{base}/SHA2-256SUMS"))?)?;
    if !checksum_ok(&exe, &sums, Some("yt-dlp.exe")) {
        bail!("yt-dlp: sai mã kiểm tra");
    }
    std::fs::write(dir.join("yt-dlp.exe"), exe)?;

    let base = "https://github.com/denoland/deno/releases/latest/download";
    let file = "deno-x86_64-pc-windows-msvc.zip";
    progress("Đang tải Deno (~45 MB)…");
    let zip = download(&format!("{base}/{file}"))?;
    let sums = String::from_utf8(download(&format!("{base}/{file}.sha256sum"))?)?;
    if !checksum_ok(&zip, &sums, None) {
        bail!("Deno: sai mã kiểm tra");
    }
    let zip_path = dir.join(file);
    std::fs::write(&zip_path, zip)?;
    // tar.exe (bsdtar, can read zip) ships with Windows 10 and later.
    let tar = std::env::var_os("SystemRoot")
        .map(|r| PathBuf::from(r).join("System32\\tar.exe"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| "tar.exe".into());
    let status = Command::new(tar)
        .creation_flags(CREATE_NO_WINDOW)
        .arg("-xf")
        .arg(&zip_path)
        .arg("-C")
        .arg(&dir)
        .status()?;
    let _ = std::fs::remove_file(zip_path);
    if !status.success() {
        bail!("Giải nén Deno thất bại");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_prefers_studio_version_with_close_duration() {
        let mk = |t: &str, ms| api::youtube_track(t, t, "a", ms);
        let target = mk("Song", 200_000);
        let c = [
            mk("Song (Live)", 200_000),
            mk("Song (Official)", 203_000),
            mk("Song", 400_000),
        ];
        assert_eq!(best_match(&c, &target).unwrap().title, "Song (Official)");
        assert!(best_match(&c[2..], &target).is_none());
    }

    #[test]
    fn checksum() {
        let h = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        assert!(checksum_ok(
            b"hello",
            &format!("{h}  a.exe\n"),
            Some("a.exe")
        ));
        assert!(!checksum_ok(
            b"hello",
            &format!("{h}  b.exe\n"),
            Some("a.exe")
        ));
        assert!(checksum_ok(
            b"hello",
            &format!("Hash : {}", h.to_uppercase()),
            None
        ));
        assert!(!checksum_ok(b"bye", h, None));
    }

    #[test]
    fn parses_flat_search() {
        let j = r#"{"entries":[{"id":"abc","title":"T","url":"https://www.youtube.com/watch?v=abc","channel":"C - Topic","duration":61.0}]}"#;
        let t = &tracks_from(j).unwrap()[0];
        assert_eq!(
            (t.artist.as_str(), t.duration_ms, t.source),
            ("C", 61_000, Source::YouTube)
        );
    }
}
