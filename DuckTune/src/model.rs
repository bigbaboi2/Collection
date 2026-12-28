use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Source {
    Spotify,
    SoundCloud,
    YouTube,
    #[serde(alias = "Deezer")]
    Audius,
    Jamendo,
    Archive,
}

impl Source {
    pub const ALL: [Source; 3] = [Source::Audius, Source::SoundCloud, Source::YouTube];

    pub fn label(self) -> &'static str {
        match self {
            Source::Spotify => "Spotify",
            Source::SoundCloud => "SoundCloud",
            Source::YouTube => "YT Music",
            Source::Audius => "Audius",
            Source::Jamendo => "Jamendo",
            Source::Archive => "Archive",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub source: Source,
    /// Spotify: URI "spotify:track:…". Others: platform id.
    pub id: String,
    pub title: String,
    pub artist: String,
    pub duration_ms: u64,
    pub art_url: Option<String>,
    /// Web page of the track (what yt-dlp resolves), or direct stream URL.
    pub url: String,
    /// Creative Commons / license URL or identifier when provided by the source.
    #[serde(default)]
    pub license: Option<String>,
    /// Human-readable attribution line (e.g. Jamendo / Internet Archive).
    #[serde(default)]
    pub attribution: Option<String>,
    /// Genre / mood / tag keywords reported by the source or inferred from title.
    #[serde(default)]
    pub genres: Vec<String>,
    /// True when the provider marks this track as DRM/Go+ preview-only (`BLOCK`/`SNIP`).
    #[serde(default)]
    pub drm_restricted: bool,
}

/// Extract normalized lowercase genre/tag strings from raw values (deduped, capped).
pub fn collect_genres(items: &[&str], limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    for raw in items {
        for part in raw.split([',', ';', '|', '#']) {
            let g = part.trim().to_ascii_lowercase();
            if g.len() >= 2 && g.len() <= 32 && !out.contains(&g) {
                out.push(g);
                if out.len() >= limit {
                    return out;
                }
            }
        }
    }
    out
}

/// Infer common music genre/vibe keywords from a track title (useful for YouTube).
pub fn infer_title_genres(title: &str) -> Vec<String> {
    const KEYWORDS: &[&str] = &[
        "ballad", "lofi", "lo-fi", "acoustic", "remix", "edm", "rap", "hiphop", "hip-hop",
        "indie", "rock", "pop", "jazz", "blues", "r&b", "rnb", "chill", "ost", "bolero",
        "cover", "live", "piano", "guitar", "instrumental", "trap", "house", "techno", "synth",
    ];
    let low = title.to_ascii_lowercase();
    let mut out = Vec::new();
    for &kw in KEYWORDS {
        if low.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '&').any(|w| w == kw) {
            let norm = if kw == "lo-fi" {
                "lofi"
            } else if kw == "hip-hop" {
                "hiphop"
            } else if kw == "rnb" {
                "r&b"
            } else {
                kw
            };
            let s = norm.to_string();
            if !out.contains(&s) {
                out.push(s);
                if out.len() >= 4 {
                    break;
                }
            }
        }
    }
    out
}

impl Track {
    pub fn key(&self) -> (Source, &str) {
        (self.source, &self.id)
    }
}

#[derive(Clone, Debug)]
pub struct Playlist {
    pub source: Source,
    pub id: String,
    pub name: String,
    pub count: Option<u64>,
}

pub fn fmt_time(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}
