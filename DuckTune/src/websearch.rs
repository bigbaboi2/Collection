//! Fast search through the same endpoints the YouTube and SoundCloud web pages use.
//! Unofficial and may change; callers fall back to yt-dlp when these fail.
use crate::model::{Source, Track};
use crate::{api, net, store};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::HashSet;

fn enc(v: &str) -> String {
    url::form_urlencoded::byte_serialize(v.as_bytes()).collect()
}

/// "3:25" or "1:02:03" -> milliseconds.
fn clock_ms(t: &str) -> u64 {
    let secs = t.split(':').try_fold(0u64, |acc, p| {
        p.trim().parse::<u64>().ok().map(|n| acc * 60 + n)
    });
    secs.unwrap_or(0) * 1000
}

fn collect<'a>(v: &'a Value, keys: &[&str], out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(m) => {
            for (k, child) in m {
                if keys.contains(&k.as_str()) {
                    out.push(child);
                } else {
                    collect(child, keys, out);
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|c| collect(c, keys, out)),
        _ => {}
    }
}

fn text(v: &Value) -> Option<&str> {
    v["simpleText"]
        .as_str()
        .or_else(|| v["runs"][0]["text"].as_str())
}

fn youtube_tracks(v: &Value, keys: &[&str]) -> Vec<Track> {
    let mut found = Vec::new();
    collect(v, keys, &mut found);
    let mut seen = HashSet::new();
    found
        .into_iter()
        .filter_map(|r| {
            let id = r["videoId"].as_str()?;
            let title = text(&r["title"])?;
            let channel = ["ownerText", "longBylineText", "shortBylineText"]
                .iter()
                .find_map(|k| text(&r[*k]))
                .unwrap_or_default();
            // Live streams have no length: skip them.
            let ms = clock_ms(text(&r["lengthText"])?);
            (ms > 0 && seen.insert(id)).then(|| api::youtube_track(id, title, channel, ms))
        })
        .collect()
}

pub fn parse_youtube(v: &Value) -> Vec<Track> {
    youtube_tracks(v, &["videoRenderer"])
}

/// Mix ("radio") and sidebar suggestions of a watch page.
pub fn parse_related(v: &Value) -> Vec<Track> {
    youtube_tracks(v, &["playlistPanelVideoRenderer", "compactVideoRenderer"])
}

fn youtube_post(endpoint: &str, mut body: Value) -> Result<Value> {
    body["context"] = json!({"client": {"clientName": "WEB", "clientVersion": "2.20250101.00.00", "hl": "vi", "gl": "VN"}});
    let mut r = net::agent()
        .post(format!(
            "https://www.youtube.com/youtubei/v1/{endpoint}?prettyPrint=false"
        ))
        .header("Content-Type", "application/json")
        .send_json(&body)?;
    if !r.status().is_success() {
        bail!("YouTube HTTP {}", r.status());
    }
    Ok(r.body_mut().read_json()?)
}

pub fn youtube(q: &str) -> Result<Vec<Track>> {
    // `params` limits results to videos (no channels / playlists).
    let tracks = parse_youtube(&youtube_post(
        "search",
        json!({"query": q, "params": "EgIQAQ%3D%3D"}),
    )?);
    if tracks.is_empty() {
        bail!("YouTube không trả kết quả");
    }
    Ok(tracks)
}

pub fn youtube_related(id: &str) -> Result<Vec<Track>> {
    let v = youtube_post(
        "next",
        json!({"videoId": id, "playlistId": format!("RD{id}")}),
    )?;
    let mut tracks = parse_related(&v);
    tracks.retain(|t| t.id != id);
    if tracks.is_empty() {
        bail!("YouTube không có bài liên quan");
    }
    Ok(tracks)
}

fn is_sc_drm(t: &Value) -> bool {
    if matches!(t["policy"].as_str(), Some("BLOCK" | "SNIP")) {
        return true;
    }
    let Some(trans) = t["media"]["transcodings"].as_array() else {
        return false;
    };
    !trans.is_empty()
        && trans.iter().all(|tr| {
            tr["format"]["protocol"]
                .as_str()
                .is_some_and(|p| p.contains("encrypted"))
        })
}

pub fn parse_soundcloud(v: &Value) -> Vec<Track> {
    v["collection"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let drm_restricted = is_sc_drm(t);
            let url = t["permalink_url"].as_str()?;
            let id = t["id"].as_u64()?;
            let title = t["title"].as_str()?;
            Some(Track {
                source: Source::SoundCloud,
                // Same id format as yt-dlp results, so favorites stay consistent.
                id: format!("soundcloud:tracks:{id}"),
                title: title.into(),
                artist: t["user"]["username"].as_str().unwrap_or_default().into(),
                duration_ms: t["duration"].as_u64().unwrap_or(0),
                art_url: t["artwork_url"]
                    .as_str()
                    .map(|u| u.replace("-large.", "-t200x200.")),
                url: url.into(),
                license: None,
                attribution: None,
                genres: crate::model::collect_genres(
                    &[
                        t["genre"].as_str().unwrap_or_default(),
                        t["tag_list"].as_str().unwrap_or_default(),
                    ],
                    6,
                ),
                drm_restricted,
            })
        })
        .collect()
}

/// The public client id embedded in soundcloud.com's scripts (cached on disk).
pub fn soundcloud_client_id(refresh: bool) -> Result<String> {
    let cache = store::data_dir().join("sc_client_id.txt");
    if !refresh {
        if let Ok(id) = std::fs::read_to_string(&cache) {
            if !id.trim().is_empty() {
                return Ok(id.trim().into());
            }
        }
    }
    let page = net::agent()
        .get("https://soundcloud.com")
        .call()?
        .body_mut()
        .read_to_string()?;
    let scripts: Vec<&str> = page
        .split("src=\"")
        .skip(1)
        .filter_map(|s| s.split('"').next())
        .filter(|s| s.starts_with("https://a-v2.sndcdn.com/assets/") && s.ends_with(".js"))
        .collect();
    // The id lives in one of the last bundles.
    for src in scripts.iter().rev() {
        let js = net::agent().get(*src).call()?.body_mut().read_to_string()?;
        if let Some(id) = js
            .split("client_id:\"")
            .nth(1)
            .and_then(|s| s.split('"').next())
        {
            if id.len() >= 16 && id.chars().all(|c| c.is_ascii_alphanumeric()) {
                let _ = std::fs::write(&cache, id);
                return Ok(id.into());
            }
        }
    }
    bail!("Không lấy được client_id SoundCloud")
}

fn soundcloud_get(path: &str) -> Result<Value> {
    for refresh in [false, true] {
        let id = soundcloud_client_id(refresh)?;
        let sep = if path.contains('?') { '&' } else { '?' };
        let mut r = net::agent()
            .get(&format!(
                "https://api-v2.soundcloud.com{path}{sep}client_id={id}"
            ))
            .call()?;
        let status = r.status().as_u16();
        if matches!(status, 401 | 403) && !refresh {
            continue; // stale client id: fetch a new one once
        }
        if !r.status().is_success() {
            bail!("SoundCloud HTTP {status}");
        }
        return r
            .body_mut()
            .read_json()
            .context("SoundCloud trả dữ liệu lạ");
    }
    bail!("SoundCloud từ chối client_id")
}

fn non_empty(tracks: Vec<Track>) -> Result<Vec<Track>> {
    if tracks.is_empty() {
        bail!("SoundCloud không trả kết quả");
    }
    Ok(tracks)
}

pub fn soundcloud(q: &str) -> Result<Vec<Track>> {
    non_empty(parse_soundcloud(&soundcloud_get(&format!(
        "/search/tracks?q={}&limit=25",
        enc(q)
    ))?))
}

/// Try to get a direct (progressive) audio URL for a SoundCloud track.
/// Returns an HTTP URL that rodio can stream without yt-dlp, when the
/// platform still exposes one. Many tracks are HLS-only, in which case this
/// fails and the caller falls back to yt-dlp.
pub fn soundcloud_audio_url(track_id: &str) -> Result<String> {
    let n = track_id.rsplit(':').next().unwrap_or(track_id);
    if n.is_empty() || !n.chars().all(|c| c.is_ascii_digit()) {
        bail!("Mã bài SoundCloud không hợp lệ");
    }
    let v = soundcloud_get(&format!("/tracks/{n}"))?;
    let transcodings = v["media"]["transcodings"]
        .as_array()
        .context("SoundCloud không báo định dạng âm thanh")?;
    // Prefer a progressive (direct) stream; fall back to any http(s) url.
    let chosen = transcodings
        .iter()
        .find(|t| t["format"]["protocol"].as_str() == Some("progressive"))
        .or_else(|| {
            transcodings.iter().find(|t| {
                t["format"]["protocol"].as_str() == Some("http")
                    || t["format"]["protocol"].as_str() == Some("https")
            })
        })
        .context("SoundCloud chỉ có luồng HLS")?;
    let stream_endpoint = chosen["url"]
        .as_str()
        .context("SoundCloud không có link phát")?;
    let cid = soundcloud_client_id(false)?;
    let sep = if stream_endpoint.contains('?') {
        '&'
    } else {
        '?'
    };
    let full = format!("{stream_endpoint}{sep}client_id={cid}");
    let mut r = net::agent().get(&full).call()?;
    if !r.status().is_success() {
        bail!("SoundCloud HTTP {}", r.status());
    }
    let body: Value = r
        .body_mut()
        .read_json()
        .context("SoundCloud trả dữ liệu lạ")?;
    body["url"]
        .as_str()
        .map(String::from)
        .context("SoundCloud không trả link trực tiếp")
}

/// `id` is "soundcloud:tracks:123" or "123".
pub fn soundcloud_related(id: &str) -> Result<Vec<Track>> {
    let n = id.rsplit(':').next().unwrap_or_default();
    if n.is_empty() || !n.chars().all(|c| c.is_ascii_digit()) {
        bail!("Mã bài SoundCloud không hợp lệ");
    }
    non_empty(parse_soundcloud(&soundcloud_get(&format!(
        "/tracks/{n}/related?limit=25"
    ))?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock() {
        assert_eq!(
            (clock_ms("3:25"), clock_ms("1:02:03"), clock_ms("LIVE")),
            (205_000, 3_723_000, 0)
        );
    }

    #[test]
    fn youtube_results_found_at_any_depth_and_live_skipped() {
        let v = json!({"contents":{"x":[{"itemSectionRenderer":{"contents":[
            {"videoRenderer":{"videoId":"abc","title":{"runs":[{"text":"Bài A"}]},
              "ownerText":{"runs":[{"text":"Ca sĩ - Topic"}]},"lengthText":{"simpleText":"4:01"}}},
            {"videoRenderer":{"videoId":"live","title":{"runs":[{"text":"Live"}]}}},
            {"channelRenderer":{"title":"x"}},
            {"videoRenderer":{"videoId":"b2","title":{"runs":[{"text":"Bài B"}]},
              "ownerText":{"runs":[{"text":"K"}]},"lengthText":{"simpleText":"1:00:00"}}}
        ]}}]}});
        let t = parse_youtube(&v);
        assert_eq!(t.len(), 2);
        assert_eq!(
            (t[0].id.as_str(), t[0].artist.as_str(), t[0].duration_ms),
            ("abc", "Ca sĩ", 241_000)
        );
        assert_eq!(t[1].duration_ms, 3_600_000);
    }

    #[test]
    fn related_reads_mix_and_sidebar() {
        let v = json!({"a":{"playlist":{"contents":[
            {"playlistPanelVideoRenderer":{"videoId":"m1","title":{"simpleText":"Mix 1"},
              "longBylineText":{"runs":[{"text":"Nghệ sĩ"}]},"lengthText":{"simpleText":"3:00"}}},
            {"playlistPanelVideoRenderer":{"videoId":"m1","title":{"simpleText":"Mix 1 lặp"},
              "lengthText":{"simpleText":"3:00"}}}]}},
          "b":[{"compactVideoRenderer":{"videoId":"s1","title":{"simpleText":"Side"},
              "shortBylineText":{"runs":[{"text":"K"}]},"lengthText":{"simpleText":"2:10"}}}]});
        let t = parse_related(&v);
        assert_eq!(
            t.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(),
            ["m1", "s1"]
        );
        assert_eq!(t[0].artist, "Nghệ sĩ");
    }

    #[test]
    fn soundcloud_results() {
        let v = json!({"collection":[
            {"id":5,"title":"T","permalink_url":"https://soundcloud.com/u/t","duration":9000,
             "user":{"username":"u"},"artwork_url":"https://i1.sndcdn.com/a-large.jpg"},
            {"id":6,"title":"DRM","permalink_url":"https://soundcloud.com/u/drm","duration":9000,
             "policy":"ALLOW","user":{"username":"u"},
             "media":{"transcodings":[{"format":{"protocol":"cbc-encrypted-hls"}},{"format":{"protocol":"ctr-encrypted-hls"}}]}},
            {"kind":"user","id":7}]});
        let t = parse_soundcloud(&v);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].id, "soundcloud:tracks:5");
        assert_eq!(
            t[0].art_url.as_deref(),
            Some("https://i1.sndcdn.com/a-t200x200.jpg")
        );
        assert!(!t[0].drm_restricted);
        assert!(t[1].drm_restricted);
    }
}
