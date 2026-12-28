//! Official web APIs of the three platforms: search and the signed-in library.
use crate::auth::{self, Service};
use crate::model::{Playlist, Source, Track};
use crate::net::get_json;
use crate::store::Settings;
use anyhow::{Context, Result};
use serde_json::Value;

/// Special playlist id for "liked" songs.
pub const LIKED: &str = "@liked";
const MAX_TRACKS: usize = 1000;

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn enc(v: &str) -> String {
    url::form_urlencoded::byte_serialize(v.as_bytes()).collect()
}

fn arr(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

// ---------- Spotify ----------

pub fn spotify_track(t: &Value) -> Option<Track> {
    let uri = t["uri"].as_str()?;
    let id = uri.strip_prefix("spotify:track:")?;
    Some(Track {
        source: Source::Spotify,
        id: uri.into(),
        title: s(&t["name"]),
        artist: arr(&t["artists"])
            .map(|a| s(&a["name"]))
            .collect::<Vec<_>>()
            .join(", "),
        duration_ms: t["duration_ms"].as_u64().unwrap_or(0),
        art_url: arr(&t["album"]["images"]).last().map(|i| s(&i["url"])),
        url: format!("https://open.spotify.com/track/{id}"),
        license: None,
        attribution: None,
        genres: vec![],
        drm_restricted: false,
    })
}

fn spotify_get(st: &Settings, path: &str) -> Result<Value> {
    let tok = auth::access_token(Service::Spotify, st)?;
    let url = if path.starts_with("https://api.spotify.com/") {
        path.to_string()
    } else {
        format!("https://api.spotify.com/v1{path}")
    };
    get_json(&url, &format!("Bearer {tok}"))
}

fn spotify_pages(st: &Settings, first: &str, mut each: impl FnMut(&Value)) -> Result<()> {
    let mut next = Some(first.to_string());
    let mut n = 0;
    while let Some(path) = next {
        let v = spotify_get(st, &path)?;
        for item in arr(&v["items"]) {
            each(item);
            n += 1;
        }
        next = v["next"]
            .as_str()
            .filter(|u| n < MAX_TRACKS && u.starts_with("https://api.spotify.com/"))
            .map(String::from);
    }
    Ok(())
}

pub fn spotify_search(st: &Settings, q: &str) -> Result<Vec<Track>> {
    // Development-mode apps get at most 10 results per request.
    let mut out = Vec::new();
    for offset in [0, 10, 20] {
        let v = spotify_get(
            st,
            &format!("/search?type=track&limit=10&offset={offset}&q={}", enc(q)),
        )?;
        out.extend(arr(&v["tracks"]["items"]).filter_map(spotify_track));
    }
    Ok(out)
}

// ---------- SoundCloud ----------

pub fn soundcloud_track(t: &Value) -> Option<Track> {
    let url = t["permalink_url"].as_str()?;
    let id = t["urn"]
        .as_str()
        .map(String::from)
        .or_else(|| t["id"].as_u64().map(|n| n.to_string()))?;
    Some(Track {
        source: Source::SoundCloud,
        id,
        title: s(&t["title"]),
        artist: s(&t["user"]["username"]),
        duration_ms: t["duration"].as_u64().unwrap_or(0),
        art_url: t["artwork_url"].as_str().map(String::from),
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
        drm_restricted: false,
    })
}

fn sc_pages(st: &Settings, first: &str, mut each: impl FnMut(&Value)) -> Result<()> {
    let mut next = Some(format!("https://api.soundcloud.com{first}"));
    let mut n = 0;
    while let Some(url) = next {
        let tok = auth::access_token(Service::SoundCloud, st)?;
        let v = get_json(&url, &format!("OAuth {tok}"))?;
        let list = if v.is_array() { &v } else { &v["collection"] };
        for item in arr(list) {
            each(item);
            n += 1;
        }
        next = v["next_href"]
            .as_str()
            .filter(|u| n < MAX_TRACKS && u.starts_with("https://api.soundcloud.com/"))
            .map(String::from);
    }
    Ok(())
}

pub fn soundcloud_search(st: &Settings, q: &str) -> Result<Vec<Track>> {
    let tok = auth::access_token(Service::SoundCloud, st)?;
    let url = format!(
        "https://api.soundcloud.com/tracks?limit=30&linked_partitioning=true&q={}",
        enc(q)
    );
    let v = get_json(&url, &format!("OAuth {tok}"))?;
    Ok(arr(&v["collection"]).filter_map(soundcloud_track).collect())
}

// ---------- YouTube ----------

/// "PT1H2M3S" -> milliseconds.
pub fn iso_duration_ms(d: &str) -> u64 {
    let (mut total, mut num) = (0u64, 0u64);
    for c in d.chars() {
        match c {
            '0'..='9' => num = num * 10 + c as u64 - '0' as u64,
            'D' | 'H' | 'M' | 'S' => {
                total += num
                    * match c {
                        'D' => 86400,
                        'H' => 3600,
                        'M' => 60,
                        _ => 1,
                    };
                num = 0;
            }
            _ => num = 0,
        }
    }
    total * 1000
}

pub fn youtube_track(id: &str, title: &str, channel: &str, ms: u64) -> Track {
    Track {
        source: Source::YouTube,
        id: id.into(),
        title: title.into(),
        artist: channel.trim_end_matches(" - Topic").into(),
        duration_ms: ms,
        art_url: Some(format!("https://i.ytimg.com/vi/{}/mqdefault.jpg", enc(id))),
        url: format!("https://music.youtube.com/watch?v={}", enc(id)),
        license: None,
        attribution: None,
        genres: crate::model::infer_title_genres(title),
        drm_restricted: false,
    }
}

fn yt_pages(st: &Settings, path: &str, mut each: impl FnMut(&Value)) -> Result<()> {
    let mut page = String::new();
    let mut n = 0;
    loop {
        let tok = auth::access_token(Service::Google, st)?;
        let url = format!("https://www.googleapis.com/youtube/v3/{path}&maxResults=50{page}");
        let v = get_json(&url, &format!("Bearer {tok}"))?;
        for item in arr(&v["items"]) {
            each(item);
            n += 1;
        }
        match v["nextPageToken"].as_str() {
            Some(t) if n < MAX_TRACKS => page = format!("&pageToken={}", enc(t)),
            _ => return Ok(()),
        }
    }
}

// ---------- Library ----------

pub fn playlists(st: &Settings, source: Source) -> Result<Vec<Playlist>> {
    let pl = |id: String, name: String, count: Option<u64>| Playlist {
        source,
        id,
        name,
        count,
    };
    let mut out = vec![pl(LIKED.into(), "Bài đã thích".into(), None)];
    match source {
        Source::Audius | Source::Jamendo | Source::Archive => out.clear(),
        Source::Spotify => spotify_pages(st, "/me/playlists?limit=50", |p| {
            let count = p["items"]["total"]
                .as_u64()
                .or(p["tracks"]["total"].as_u64());
            out.push(pl(s(&p["id"]), s(&p["name"]), count));
        })?,
        Source::SoundCloud => sc_pages(
            st,
            "/me/playlists?show_tracks=false&linked_partitioning=true&limit=50",
            |p| {
                let id = p["urn"]
                    .as_str()
                    .map(String::from)
                    .or_else(|| p["id"].as_u64().map(|n| n.to_string()));
                if let Some(id) = id {
                    out.push(pl(id, s(&p["title"]), p["track_count"].as_u64()));
                }
            },
        )?,
        Source::YouTube => yt_pages(st, "playlists?part=snippet,contentDetails&mine=true", |p| {
            out.push(pl(
                s(&p["id"]),
                s(&p["snippet"]["title"]),
                p["contentDetails"]["itemCount"].as_u64(),
            ));
        })?,
    }
    Ok(out)
}

pub fn playlist_tracks(st: &Settings, source: Source, id: &str) -> Result<Vec<Track>> {
    let mut out = Vec::new();
    match source {
        Source::Audius | Source::Jamendo | Source::Archive => {}
        Source::Spotify => {
            let path = if id == LIKED {
                "/me/tracks?limit=50".to_string()
            } else {
                format!("/playlists/{}/items?limit=50", enc(id))
            };
            spotify_pages(st, &path, |i| {
                let t = if i["item"].is_object() {
                    &i["item"]
                } else {
                    &i["track"]
                };
                out.extend(spotify_track(t));
            })
            .context("Spotify chỉ cho đọc playlist do bạn sở hữu hoặc cộng tác")?;
        }
        Source::SoundCloud => {
            let path = if id == LIKED {
                "/me/likes/tracks?limit=50&linked_partitioning=true".to_string()
            } else {
                format!(
                    "/playlists/{}/tracks?limit=50&linked_partitioning=true",
                    enc(id)
                )
            };
            sc_pages(st, &path, |t| out.extend(soundcloud_track(t)))?;
        }
        Source::YouTube if id == LIKED => {
            yt_pages(
                st,
                "videos?part=snippet,contentDetails&myRating=like",
                |v| {
                    let sn = &v["snippet"];
                    // Only the Music category (10), liked videos also contain non-music.
                    if sn["categoryId"] == "10" {
                        out.push(youtube_track(
                            &s(&v["id"]),
                            &s(&sn["title"]),
                            &s(&sn["channelTitle"]),
                            iso_duration_ms(&s(&v["contentDetails"]["duration"])),
                        ));
                    }
                },
            )?;
        }
        Source::YouTube => {
            yt_pages(
                st,
                &format!(
                    "playlistItems?part=snippet,contentDetails&playlistId={}",
                    enc(id)
                ),
                |i| {
                    let sn = &i["snippet"];
                    // Deleted and private videos have no owner channel.
                    if let Some(owner) = sn["videoOwnerChannelTitle"].as_str() {
                        out.push(youtube_track(
                            &s(&i["contentDetails"]["videoId"]),
                            &s(&sn["title"]),
                            owner,
                            0,
                        ));
                    }
                },
            )?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn durations() {
        assert_eq!(iso_duration_ms("PT3M25S"), 205_000);
        assert_eq!(iso_duration_ms("PT1H2S"), 3_602_000);
    }

    #[test]
    fn parses_platform_tracks() {
        let t = spotify_track(&json!({"uri":"spotify:track:abc","name":"N","duration_ms":5,
            "artists":[{"name":"A"},{"name":"B"}],"album":{"images":[{"url":"big"},{"url":"small"}]}}))
        .unwrap();
        assert_eq!(
            (t.artist.as_str(), t.art_url.as_deref()),
            ("A, B", Some("small"))
        );
        assert!(spotify_track(&json!({"uri":"spotify:episode:x"})).is_none());

        let t = soundcloud_track(
            &json!({"urn":"soundcloud:tracks:1","title":"T","duration":9,
            "user":{"username":"u"},"permalink_url":"https://soundcloud.com/u/t"}),
        )
        .unwrap();
        assert_eq!(t.id, "soundcloud:tracks:1");
        assert_eq!(
            youtube_track("x", "t", "Singer - Topic", 0).artist,
            "Singer"
        );
    }
}
