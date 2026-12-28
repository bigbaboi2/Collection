//! Jamendo API v3.0 adapter: independent Creative Commons catalog with direct
//! MP3 streaming (`audio` field) and per-track license/attribution metadata.
//! Docs: https://developer.jamendo.com/v3.0/docs
use crate::model::{Source, Track};
use crate::net;
use crate::store::Settings;
use anyhow::{Result, bail};
use serde_json::Value;

const API: &str = "https://api.jamendo.com/v3.0";

/// Resolve Jamendo client_id from Settings or `DUCKTUNE_JAMENDO_CLIENT_ID`.
pub fn client_id(st: &Settings) -> Option<String> {
    let s = st.jamendo_client_id.trim();
    if !s.is_empty() {
        return Some(s.to_string());
    }
    std::env::var("DUCKTUNE_JAMENDO_CLIENT_ID")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn enc(v: &str) -> String {
    url::form_urlencoded::byte_serialize(v.as_bytes()).collect()
}

fn license_label(url: &str) -> String {
    let lower = url.to_ascii_lowercase();
    if let Some(pos) = lower.find("/licenses/") {
        let rest = &lower[pos + "/licenses/".len()..];
        let code = rest
            .split('/')
            .take(2)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !code.is_empty() {
            return format!("CC {}", code.to_uppercase());
        }
    }
    "Creative Commons".to_string()
}

pub fn parse_tracks(v: &Value) -> Vec<Track> {
    v["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let id = t["id"]
                .as_str()
                .map(String::from)
                .or_else(|| t["id"].as_u64().map(|n| n.to_string()))?;
            let title = t["name"].as_str()?.trim();
            if title.is_empty() {
                return None;
            }
            let artist = t["artist_name"].as_str().unwrap_or("Unknown").trim();
            let duration_ms = t["duration"].as_u64().unwrap_or(0) * 1000;
            let art_url = t["album_image"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| t["image"].as_str().filter(|s| !s.is_empty()))
                .map(String::from);
            let stream_url = t["audio"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| t["shareurl"].as_str().filter(|s| !s.is_empty()))?
                .to_string();
            let license_url = t["license_ccurl"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let lic_tag = license_url
                .as_deref()
                .map(license_label)
                .unwrap_or_else(|| "Creative Commons".to_string());
            let attribution = Some(format!("Jamendo · {artist} ({lic_tag})"));
            let mut raw_tags: Vec<&str> = Vec::new();
            if let Some(arr) = t["musicinfo"]["tags"]["genres"].as_array() {
                for g in arr {
                    if let Some(s) = g.as_str() {
                        raw_tags.push(s);
                    }
                }
            }
            if let Some(arr) = t["musicinfo"]["tags"]["vartags"].as_array() {
                for g in arr {
                    if let Some(s) = g.as_str() {
                        raw_tags.push(s);
                    }
                }
            }
            let genres = crate::model::collect_genres(&raw_tags, 6);

            Some(Track {
                source: Source::Jamendo,
                id,
                title: title.to_string(),
                artist: artist.to_string(),
                duration_ms,
                art_url,
                url: stream_url,
                license: license_url,
                attribution,
                genres,
                drm_restricted: false,
            })
        })
        .collect()
}

fn check_api_response(r: ureq::http::Response<ureq::Body>) -> Result<Value> {
    let status = r.status().as_u16();
    if status == 429 {
        bail!("Jamendo đang giới hạn tần suất (HTTP 429)");
    }
    if status == 401 || status == 403 {
        bail!("Jamendo client_id không hợp lệ hoặc bị từ chối (HTTP {status})");
    }
    if status >= 400 {
        bail!("Jamendo HTTP {status}");
    }
    let mut body = r.into_body();
    let v: Value = body.read_json()?;
    if v["headers"]["status"].as_str() == Some("failed") {
        let msg = v["headers"]["error_message"]
            .as_str()
            .unwrap_or("Lỗi API Jamendo");
        bail!("Jamendo: {msg}");
    }
    Ok(v)
}

pub fn search(cid: &str, q: &str, limit: usize) -> Result<Vec<Track>> {
    let cid = cid.trim();
    if cid.is_empty() {
        bail!("Chưa cấu hình Jamendo client_id trong Cài đặt");
    }
    let q = q.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let url = format!(
        "{API}/tracks/?client_id={}&format=json&limit={}&namesearch={}&audioformat=mp32&include=licenses+musicinfo",
        enc(cid),
        limit.clamp(1, 50),
        enc(q)
    );
    let r = net::agent().get(&url).call()?;
    let v = check_api_response(r)?;
    let tracks = parse_tracks(&v);
    if tracks.is_empty() {
        bail!("Jamendo không trả kết quả");
    }
    Ok(tracks)
}

pub fn related(cid: &str, seed: &Track, limit: usize) -> Result<Vec<Track>> {
    let cid = cid.trim();
    if cid.is_empty() {
        bail!("Chưa cấu hình Jamendo client_id");
    }
    let mut out = if !seed.artist.trim().is_empty() {
        let url = format!(
            "{API}/tracks/?client_id={}&format=json&limit={}&artist_name={}&audioformat=mp32&include=licenses+musicinfo",
            enc(cid),
            limit.clamp(1, 25),
            enc(&seed.artist)
        );
        net::agent()
            .get(&url)
            .call()
            .ok()
            .and_then(|r| check_api_response(r).ok())
            .map(|v| parse_tracks(&v))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    out.retain(|t| t.id != seed.id);
    if out.is_empty() {
        let url = format!(
            "{API}/tracks/?client_id={}&format=json&limit={}&order=popularity_week&audioformat=mp32&include=licenses+musicinfo",
            enc(cid),
            limit.clamp(1, 25)
        );
        let r = net::agent().get(&url).call()?;
        let v = check_api_response(r)?;
        out = parse_tracks(&v);
        out.retain(|t| t.id != seed.id);
    }
    Ok(out)
}

pub fn resolve_stream_url(cid: &str, track_id: &str, current_url: &str) -> Result<String> {
    if current_url.starts_with("http")
        && (current_url.contains("mp3")
            || current_url.contains("storage.jamendo.com")
            || current_url.contains("/track/stream"))
    {
        return Ok(current_url.to_string());
    }
    let cid = cid.trim();
    if cid.is_empty() {
        bail!("Chưa cấu hình Jamendo client_id để phát bài này");
    }
    let url = format!(
        "{API}/tracks/?client_id={}&format=json&id={}&audioformat=mp32",
        enc(cid),
        enc(track_id)
    );
    let r = net::agent().get(&url).call()?;
    let v = check_api_response(r)?;
    parse_tracks(&v)
        .into_iter()
        .next()
        .map(|t| t.url)
        .ok_or_else(|| anyhow::anyhow!("Jamendo không có URL stream cho bài {track_id}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_tracks_with_license_and_attribution() {
        let v = json!({
            "headers": { "status": "success" },
            "results": [{
                "id": "12345",
                "name": "Morning Breeze",
                "artist_name": "Indie Artist",
                "duration": 185,
                "album_image": "https://img.jamendo.com/123.jpg",
                "audio": "https://prod-1.storage.jamendo.com/?trackid=12345&format=mp32",
                "license_ccurl": "http://creativecommons.org/licenses/by-nc-sa/3.0/"
            }]
        });
        let tracks = parse_tracks(&v);
        assert_eq!(tracks.len(), 1);
        let t = &tracks[0];
        assert_eq!(t.source, Source::Jamendo);
        assert_eq!(t.id, "12345");
        assert_eq!(t.duration_ms, 185_000);
        assert_eq!(
            t.license.as_deref(),
            Some("http://creativecommons.org/licenses/by-nc-sa/3.0/")
        );
        assert!(
            t.attribution
                .as_deref()
                .unwrap_or("")
                .contains("CC BY-NC-SA 3.0")
        );
    }

    #[test]
    fn missing_client_id_returns_clear_error() {
        let err = search("", "lofi", 10).unwrap_err();
        assert!(err.to_string().contains("client_id"));
    }

    #[test]
    fn resolve_keeps_direct_stream_url() {
        let direct = "https://prod-1.storage.jamendo.com/?trackid=1&format=mp32";
        let got = resolve_stream_url("", "1", direct).unwrap();
        assert_eq!(got, direct);
    }
}
