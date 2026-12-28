//! Audius public catalogue: no key, no login. Tracks are streamable directly
//! via `/v1/tracks/{id}/stream`, so playback does not need yt-dlp.
use crate::model::{Source, Track};
use crate::net;
use anyhow::{Result, bail};
use serde_json::Value;

pub fn parse(v: &Value) -> Vec<Track> {
    v["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            // Skip tracks Audius will not serve as audio.
            if t["is_streamable"].as_bool() == Some(false) {
                return None;
            }
            let id = t["id"].as_str()?;
            let title = t["title"].as_str()?;
            let artist = t["user"]["name"].as_str().unwrap_or_default();
            let duration_ms = t["duration"].as_u64().unwrap_or(0) * 1000;
            let art_url = t["artwork"]["480x480"]
                .as_str()
                .map(String::from)
                .or_else(|| t["artwork"]["150x150"].as_str().map(String::from));
            let genre = t["genre"].as_str().unwrap_or_default();
            let mood = t["mood"].as_str().unwrap_or_default();
            let tags = t["tags"].as_str().unwrap_or_default();
            let genres = crate::model::collect_genres(&[genre, mood, tags], 6);
            Some(Track {
                source: Source::Audius,
                id: id.to_string(),
                title: title.into(),
                artist: artist.into(),
                duration_ms,
                art_url,
                url: format!(
                    "https://api.audius.co/v1/tracks/{}/stream?app_name=DuckTune",
                    id
                ),
                license: None,
                attribution: None,
                genres,
                drm_restricted: false,
            })
        })
        .collect()
}

pub fn search(q: &str) -> Result<Vec<Track>> {
    let q: String = url::form_urlencoded::byte_serialize(q.as_bytes()).collect();
    let url = format!(
        "https://api.audius.co/v1/tracks/search?query={}&app_name=DuckTune&limit=30",
        q
    );
    let mut r = net::agent().get(&url).call()?;
    if !r.status().is_success() {
        bail!("Audius HTTP {}", r.status());
    }
    let v: Value = r.body_mut().read_json()?;
    if let Some(e) = v["error"].as_str() {
        bail!("Audius: {e}");
    }
    let tracks = parse(&v);
    if tracks.is_empty() {
        bail!("Audius không trả kết quả");
    }
    Ok(tracks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_search() {
        let v = json!({"data":[{"id":"abc","title":"Bài A","duration":201,"user":{"name":"Ca sĩ"},"artwork":{"480x480":"https://x/y.jpg"},"is_streamable":true}]});
        let t = parse(&v);
        assert_eq!(t.len(), 1);
        assert_eq!(
            (t[0].id.as_str(), t[0].duration_ms, t[0].artist.as_str()),
            ("abc", 201_000, "Ca sĩ")
        );
        assert!(t[0].url.contains("/tracks/abc/stream"));
    }
}
