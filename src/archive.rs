//! Internet Archive optional discovery provider: public-domain & Creative
//! Commons audio items via Advanced Search + Metadata API.
use crate::model::{Source, Track};
use crate::net;
use anyhow::{Result, bail};
use serde_json::Value;

fn enc(v: &str) -> String {
    url::form_urlencoded::byte_serialize(v.as_bytes()).collect()
}

/// Percent-encode one path segment. `byte_serialize` is form encoding and turns
/// spaces into `+`, which is a literal plus inside a URL path — Archive then
/// finds no such file.
fn enc_path(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for b in v.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'!' | b'$'
            | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'=' | b':' | b'@' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Archive reports a file as `private` with `true` or the string "true";
/// an empty or missing flag means the file is served publicly.
fn is_private(f: &Value) -> bool {
    match &f["private"] {
        Value::Bool(b) => *b,
        Value::String(s) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// An item counts as restricted when Archive itself reports it as dark
/// (`download` refused) or all of its files are flagged private. Archive then
/// answers 401/403 instead of audio, so the track is hidden by default.
fn is_restricted(doc: &Value) -> bool {
    if doc["access-restricted-item"].as_bool() == Some(true) {
        return true;
    }
    let Some(files) = doc["files"].as_array() else {
        return false;
    };
    let mut any_audio = false;
    for f in files {
        let name = f["name"].as_str().unwrap_or("");
        let lower = name.to_ascii_lowercase();
        if !(lower.ends_with(".mp3")
            || lower.ends_with(".m4a")
            || lower.ends_with(".ogg")
            || lower.ends_with(".flac")
            || lower.ends_with(".wav"))
        {
            continue;
        }
        any_audio = true;
        if !is_private(f) {
            return false;
        }
    }
    any_audio
}

pub fn parse_search(v: &Value) -> Vec<Track> {
    v["response"]["docs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|doc| {
            let id = doc["identifier"].as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let title = doc["title"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id);
            let artist = doc["creator"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    doc["creator"]
                        .as_array()
                        .and_then(|a| a.first())
                        .and_then(|x| x.as_str())
                        .map(str::trim)
                })
                .unwrap_or("Internet Archive");
            let license = doc["licenseurl"]
                .as_str()
                .or_else(|| doc["rights"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let mut subj: Vec<&str> = Vec::new();
            if let Some(s) = doc["subject"].as_str() {
                subj.push(s);
            } else if let Some(arr) = doc["subject"].as_array() {
                for x in arr {
                    if let Some(s) = x.as_str() {
                        subj.push(s);
                    }
                }
            }
            let genres = crate::model::collect_genres(&subj, 6);
            Some(Track {
                source: Source::Archive,
                id: id.to_string(),
                title: title.to_string(),
                artist: artist.to_string(),
                duration_ms: 0,
                art_url: Some(format!("https://archive.org/services/img/{id}")),
                url: format!("https://archive.org/details/{id}"),
                license,
                attribution: Some(format!("Internet Archive · {artist}")),
                genres,
                drm_restricted: is_restricted(doc),
            })
        })
        .collect()
}

/// Select the best direct audio file from an Archive `/metadata/{id}` payload.
/// Files Archive marks `private` are never served, so they are skipped here;
/// a `private` flag reading as an empty string (common in the JSON API) still
/// counts as not private.
pub fn pick_audio_file(v: &Value, identifier: &str) -> Option<(String, u64)> {
    let files = v["files"].as_array()?;
    let priority = |fmt: &str, name: &str| -> Option<u8> {
        let f = fmt.to_ascii_lowercase();
        let n = name.to_ascii_lowercase();
        if f.contains("vbr mp3") || (f == "mp3" && n.ends_with(".mp3")) {
            Some(0)
        } else if n.ends_with(".mp3") {
            Some(1)
        } else if n.ends_with(".m4a") || n.ends_with(".aac") {
            Some(2)
        } else if n.ends_with(".ogg") || f.contains("ogg") {
            Some(3)
        } else if n.ends_with(".flac") {
            Some(4)
        } else if n.ends_with(".wav") {
            Some(5)
        } else {
            None
        }
    };

    let mut best: Option<(u8, String, u64)> = None;
    for f in files {
        let name = match f["name"].as_str() {
            Some(n) if !n.is_empty() => n,
            _ => continue,
        };
        if is_private(f) {
            continue;
        }
        let fmt = f["format"].as_str().unwrap_or("");
        let Some(prio) = priority(fmt, name) else {
            continue;
        };
        let dur_ms = f["length"]
            .as_str()
            .and_then(|s| s.parse::<f64>().ok())
            .or_else(|| f["length"].as_f64())
            .map(|s| (s * 1000.0) as u64)
            .unwrap_or(0);
        let replace = match &best {
            None => true,
            Some((bp, _, _)) => prio < *bp,
        };
        if replace {
            let encoded_name: String = name
                .split('/')
                .map(enc_path)
                .collect::<Vec<_>>()
                .join("/");
            best = Some((
                prio,
                format!(
                    "https://archive.org/download/{}/{}",
                    enc_path(identifier),
                    encoded_name
                ),
                dur_ms,
            ));
        }
    }
    best.map(|(_, url, dur)| (url, dur))
}

pub fn search(q: &str, limit: usize) -> Result<Vec<Track>> {
    let q = q.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let query = format!("mediatype:(audio) AND ({q})");
    let url = format!(
        "https://archive.org/advancedsearch.php?q={}&fl[]=identifier,title,creator,licenseurl,rights,subject,access-restricted-item&rows={}&page=1&output=json",
        enc(&query),
        limit.clamp(1, 30)
    );
    let mut r = net::agent().get(&url).call()?;
    if !r.status().is_success() {
        bail!("Internet Archive HTTP {}", r.status());
    }
    let v: Value = r.body_mut().read_json()?;
    let mut tracks = parse_search(&v);
    if tracks.is_empty() {
        bail!("Internet Archive không trả kết quả");
    }
    // The search index never carries per-file flags, so confirm each hit really
    // has a playable file before it reaches the list. Unplayable items are kept
    // but flagged, so the "show hidden" switch can reveal them.
    flag_unplayable(&mut tracks);
    Ok(tracks)
}

/// Mark tracks whose Archive metadata has no servable audio file.
fn flag_unplayable(tracks: &mut [Track]) {
    let jobs: Vec<String> = tracks
        .iter()
        .filter(|t| !t.drm_restricted)
        .map(|t| t.id.clone())
        .collect();
    if jobs.is_empty() {
        return;
    }
    let fns: Vec<Box<dyn FnOnce(&std::sync::atomic::AtomicBool) -> bool + Send>> = jobs
        .into_iter()
        .map(|id| {
            Box::new(move |_: &std::sync::atomic::AtomicBool| {
                item_has_playable_audio(&id).unwrap_or(true)
            }) as Box<dyn FnOnce(&std::sync::atomic::AtomicBool) -> bool + Send>
        })
        .collect();
    let results = crate::recommend::run_parallel(fns, 6, std::time::Duration::from_secs(6));
    let mut results = results.into_iter();
    for t in tracks.iter_mut() {
        if t.drm_restricted {
            continue;
        }
        match results.next() {
            Some(false) => t.drm_restricted = true,
            // A timed-out or failed probe keeps the track visible.
            _ => {}
        }
    }
}

/// Whether the item's metadata lists at least one public audio file.
pub fn item_has_playable_audio(identifier: &str) -> Result<bool> {
    let url = format!("https://archive.org/metadata/{}", enc(identifier));
    let mut r = net::agent().get(&url).call()?;
    if !r.status().is_success() {
        return Ok(false);
    }
    let v: Value = r.body_mut().read_json()?;
    if v["is_dark"].as_bool() == Some(true) {
        return Ok(false);
    }
    Ok(pick_audio_file(&v, identifier).is_some())
}

pub fn resolve_stream(identifier: &str) -> Result<(String, u64)> {
    let url = format!("https://archive.org/metadata/{}", enc(identifier));
    let mut r = net::agent().get(&url).call()?;
    if !r.status().is_success() {
        bail!("Internet Archive metadata HTTP {}", r.status());
    }
    let v: Value = r.body_mut().read_json()?;
    if v["is_dark"].as_bool() == Some(true) {
        bail!("Archive không cho phép phát âm thanh này (item đang bị khóa)");
    }
    let pick = pick_audio_file(&v, identifier);
    match pick {
        Some(p) => Ok(p),
        None => {
            let all_private = v["files"]
                .as_array()
                .map(|files| {
                    files.iter().any(|f| {
                        f["private"].as_bool() == Some(true)
                            && f["name"]
                                .as_str()
                                .unwrap_or("")
                                .to_ascii_lowercase()
                                .ends_with(".mp3")
                    })
                })
                .unwrap_or(false);
            if all_private {
                bail!("Archive không cho phép phát âm thanh này (file bị đặt riêng tư)");
            }
            bail!("Không tìm thấy file audio phát được trong item {identifier}")
        }
    }
}

/// Pull the HTTP status out of a stream error message (`HTTP 401` / `HTTP 403 ở byte N`).
pub fn stream_status(err: &anyhow::Error) -> Option<u16> {
    let text = format!("{err:#}");
    let pos = text.find("HTTP ")?;
    let rest = &text[pos + 5..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Turn a transport-level status from Archive into a message that says why.
pub fn explain_stream_error(status: u16) -> &'static str {
    match status {
        401 => "Archive không cho phép phát âm thanh này (cần đăng nhập hoặc file riêng tư)",
        403 => "Archive không cho phép phát âm thanh này (item đã bị gỡ hoặc hạn chế)",
        404 => "Archive không tìm thấy file âm thanh của item này",
        429 => "Archive đang giới hạn tần suất, thử lại sau ít phút",
        _ => "Archive không cho phép phát âm thanh này",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn flags_restricted_items_and_keeps_public_ones() {
        let v = json!({
            "response": { "docs": [
                { "identifier": "dark", "title": "Locked", "access-restricted-item": true },
                { "identifier": "private-mp3", "title": "Private", "files": [
                    { "name": "a.mp3", "private": true }
                ]},
                { "identifier": "public", "title": "Open", "files": [
                    { "name": "a.mp3", "private": false }
                ]}
            ]}
        });
        let t = parse_search(&v);
        assert_eq!(t.len(), 3);
        assert!(t[0].drm_restricted);
        assert!(t[1].drm_restricted);
        assert!(!t[2].drm_restricted);
    }

    #[test]
    fn restricted_errors_name_the_reason() {
        assert!(explain_stream_error(401).contains("không cho phép"));
        assert!(explain_stream_error(403).contains("không cho phép"));
    }

    #[test]
    fn parses_archive_search_and_license() {
        let v = json!({
            "response": {
                "docs": [{
                    "identifier": "test-live-1999",
                    "title": "Live Session",
                    "creator": ["Band X"],
                    "licenseurl": "https://creativecommons.org/licenses/by/4.0/"
                }]
            }
        });
        let tracks = parse_search(&v);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].source, Source::Archive);
        assert_eq!(tracks[0].artist, "Band X");
        assert_eq!(
            tracks[0].license.as_deref(),
            Some("https://creativecommons.org/licenses/by/4.0/")
        );
    }

    #[test]
    fn picks_mp3_over_flac_and_skips_non_audio() {
        let v = json!({
            "files": [
                {"name": "cover.jpg", "format": "JPEG"},
                {"name": "01.flac", "format": "Flac", "length": "210.5"},
                {"name": "01.mp3", "format": "VBR MP3", "length": "210.5"}
            ]
        });
        let (url, dur) = pick_audio_file(&v, "item1").unwrap();
        assert_eq!(url, "https://archive.org/download/item1/01.mp3");
        assert_eq!(dur, 210_500);
    }
}
