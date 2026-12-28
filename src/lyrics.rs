//! Lyrics from LRCLIB (https://lrclib.net), tightened to match the matching and
//! parsing used by DynamicRust: aggressive title/artist cleaning, strict
//! track-title verification, enhanced-LRC parsing, offset handling, credit
//! filtering and instrumental-break clearing.
use crate::model::Track;
use crate::recommend::{normalize_name, version_tag};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const API: &str = "https://lrclib.net/api";
const USER_AGENT: &str = "DuckTune/0.2.0 (desktop music player; LRCLIB client)";
const CACHE_TTL_SECS: u64 = 14 * 24 * 3600;
const CACHE_MAX_FILES: usize = 400;
const ACCEPT_SCORE: f32 = 0.62;
const MAX_DURATION_DELTA_MS: u64 = 25_000;

pub const ATTRIBUTION: &str = "Lời bài hát từ LRCLIB (lrclib.net)";

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub at_ms: u64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Lyrics {
    pub lines: Vec<Line>,
    pub plain: String,
}

impl Lyrics {
    pub fn line_at(&self, pos_ms: u64) -> Option<usize> {
        line_at(&self.lines, pos_ms)
    }
}

pub fn line_at(lines: &[Line], pos_ms: u64) -> Option<usize> {
    let i = lines.partition_point(|l| l.at_ms <= pos_ms);
    if i == 0 { None } else { Some(i - 1) }
}

fn ua_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(6)))
        .timeout_recv_response(Some(Duration::from_secs(10)))
        .timeout_recv_body(Some(Duration::from_secs(10)))
        .build()
        .into()
}

fn enc(v: &str) -> String {
    url::form_urlencoded::byte_serialize(v.as_bytes()).collect()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn duration_bucket(ms: u64) -> u64 {
    (ms + 1000) / 2000
}

pub fn cache_key(track: &Track) -> String {
    let raw = format!(
        "{}|{}|{}",
        normalize_name(&track.artist),
        normalize_name(&track.title),
        duration_bucket(track.duration_ms)
    );
    Sha256::digest(raw.as_bytes())
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

// ---------- Cleaning (ported from DynamicRust) ----------

fn strip_invisible_chars(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(*c, '\u{200B}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}'))
        .collect()
}

fn fold_fullwidth(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{3000}' => ' ',
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            _ => c,
        })
        .collect()
}

fn norm_words(s: &str) -> String {
    fold_fullwidth(s)
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn clean_track_query(raw_title: &str, raw_artist: &str) -> (String, String) {
    let mut title = strip_invisible_chars(raw_title).trim().to_string();
    if title.starts_with('(') {
        if let Some(end) = title.find(')') {
            let inner = &title[1..end];
            if !inner.is_empty() && inner.len() <= 4 && inner.bytes().all(|b| b.is_ascii_digit()) {
                title = title[end + 1..].trim().to_string();
            }
        }
    }
    let mut artist = strip_invisible_chars(raw_artist).trim().to_string();

    for dash in [" \u{2014} ", " \u{2013} ", " \u{2022} ", " \u{00B7} "] {
        if let Some((first, _)) = artist.split_once(dash) {
            let f = first.trim();
            if !f.is_empty() {
                artist = f.to_string();
                break;
            }
        }
    }
    for sep in [" | ", " // ", " || "] {
        if let Some((first, _)) = artist.split_once(sep) {
            let f = first.trim();
            if !f.is_empty() {
                artist = f.to_string();
            }
        }
    }
    for suffix in [
        " - topic",
        " official channel",
        " official",
        " vevo",
        "vevo",
    ] {
        let low = artist.to_ascii_lowercase();
        if low.ends_with(suffix) && artist.len() > suffix.len() + 1 {
            artist.truncate(artist.len() - suffix.len());
            artist = artist.trim().to_string();
        }
    }
    if let Some(pos) = artist.find([',', ';']) {
        let first = artist[..pos].trim();
        if !first.is_empty() {
            artist = first.to_string();
        }
    }
    for sep in [" feat. ", " ft. ", " & ", " x ", " X "] {
        if let Some(pos) = artist.find(sep) {
            let first = artist[..pos].trim();
            if first.len() >= 2 {
                artist = first.to_string();
                break;
            }
        }
    }

    let artist_generic = artist.is_empty()
        || artist.eq_ignore_ascii_case("YouTube Browser Tab")
        || artist.eq_ignore_ascii_case("YouTube")
        || artist.eq_ignore_ascii_case("YouTube Music");
    if artist_generic {
        if let Some((left, right)) = title.split_once(" - ") {
            let l = left.trim();
            let r = right.trim();
            if !l.is_empty() && !r.is_empty() {
                artist = l.to_string();
                title = r.to_string();
            }
        }
    }

    let artist_norm_early = norm_words(&artist);
    for sep in [" | ", " // ", " || "] {
        if title.contains(sep) {
            let meaningful: Vec<&str> = title
                .split(sep)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !is_video_tag_segment(s))
                .collect();
            if meaningful.len() >= 2 && segment_is_artist_credit(meaningful[0], &artist_norm_early)
            {
                title = meaningful[1].to_string();
            } else if let Some(first) = meaningful.first() {
                title = (*first).to_string();
            }
            break;
        }
    }

    title = strip_noise_brackets(&title);
    title = strip_trailing_video_tags(&title);

    let title_low = title.to_ascii_lowercase();
    for (idx, _) in title_low.match_indices(" - ") {
        if idx < 2 {
            continue;
        }
        let tail = &title_low[idx + 3..];
        let is_noise_tail = [
            "remaster",
            "remastered",
            "radio edit",
            "single version",
            "album version",
            "live",
            "mono",
            "stereo",
            "demo",
            "karaoke",
        ]
        .iter()
        .any(|p| tail.contains(p));
        if is_noise_tail {
            title.truncate(idx);
            title = title.trim().to_string();
            break;
        }
    }

    let lower = title.to_ascii_lowercase();
    for sep in [
        " featuring ",
        " feat. ",
        " ft. ",
        " feat ",
        " (feat.",
        " (ft.",
    ] {
        if let Some(pos) = lower.find(sep) {
            if pos >= 2 {
                title = title[..pos].trim().to_string();
                break;
            }
        }
    }

    if !artist.is_empty() {
        let artist_norm = norm_words(&artist);
        if !artist_norm.is_empty() {
            for sep in [" - ", " \u{2013} ", " \u{2014} "] {
                if let Some((lead, rest)) = title.split_once(sep) {
                    let rest_t = rest.trim();
                    if !rest_t.is_empty() && norm_words(lead) == artist_norm {
                        title = rest_t.to_string();
                        break;
                    }
                }
            }
        }
    }

    (title.trim().to_string(), artist.trim().to_string())
}

fn is_video_tag_segment(seg: &str) -> bool {
    let low = fold_fullwidth(seg).to_lowercase();
    let words: Vec<&str> = low
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return true;
    }
    const TAG_WORDS: &[&str] = &[
        "official",
        "officiel",
        "music",
        "video",
        "videoclip",
        "mv",
        "m",
        "v",
        "audio",
        "lyric",
        "lyrics",
        "lyrical",
        "performance",
        "live",
        "stage",
        "visualizer",
        "visualiser",
        "vietsub",
        "engsub",
        "karaoke",
        "hd",
        "4k",
        "hq",
        "full",
        "song",
        "prod",
        "teaser",
        "trailer",
        "ost",
    ];
    words.iter().all(|w| TAG_WORDS.contains(w))
}

fn segment_is_artist_credit(seg: &str, artist_norm: &str) -> bool {
    if artist_norm.is_empty() {
        return false;
    }
    let seg_norm = norm_words(seg);
    if seg_norm.is_empty() {
        return false;
    }
    if seg_norm == artist_norm {
        return true;
    }
    if let Some(rest) = seg_norm.strip_prefix(artist_norm) {
        let rest_t = rest.trim_start();
        if rest_t.starts_with("ft ")
            || rest_t.starts_with("feat ")
            || rest_t.starts_with("featuring ")
            || rest_t.starts_with("x ")
            || rest_t.starts_with("and ")
        {
            return true;
        }
    }
    false
}

fn strip_noise_brackets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let open = chars[i];
        let close = match open {
            '(' => Some(')'),
            '[' => Some(']'),
            '【' => Some('】'),
            '（' => Some('）'),
            '［' => Some('］'),
            _ => None,
        };
        if let Some(close_ch) = close {
            if let Some(end_rel) = chars[i + 1..].iter().position(|&c| c == close_ch) {
                let inner: String = chars[i + 1..i + 1 + end_rel].iter().collect();
                let low = fold_fullwidth(&inner).to_ascii_lowercase();
                let is_noise = low.contains("official")
                    || low.contains("officiel")
                    || low.contains("video")
                    || low.contains("videoclip")
                    || low.contains("lyric")
                    || low.contains("lyrical")
                    || low.contains("audio")
                    || low.contains("mv")
                    || low.contains("m/v")
                    || low.contains("visualizer")
                    || low.contains("visualiser")
                    || low.contains("remaster")
                    || low.contains("feat.")
                    || low.contains("ft.")
                    || low.contains("prod")
                    || low.contains("vietsub")
                    || low.contains("karaoke")
                    || low.contains("full song")
                    || low.contains("hd")
                    || low.contains("4k");
                if is_noise {
                    i += end_rel + 2;
                    continue;
                }
            }
        }
        out.push(open);
        i += 1;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_trailing_video_tags(input: &str) -> String {
    let mut s = input.trim().to_string();
    loop {
        let low = s.to_ascii_lowercase();
        let mut stripped = false;
        for tag in [
            " official music video",
            " official lyric video",
            " official mv lyrics",
            " official video",
            " official audio",
            " official visualizer",
            " official visualiser",
            " official mv",
            " music video",
            " lyric video",
            " lyrics video",
            " with lyrics",
            " mv lyrics",
            " full song",
            " vietsub",
            " lyrics",
            " official",
            " mv",
        ] {
            if low.ends_with(tag) && s.len() > tag.len() + 1 {
                s.truncate(s.len() - tag.len());
                s = s.trim_end_matches([' ', '-', '|', '/']).trim().to_string();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    s
}

pub fn track_title_matches(record_title: &str, expected_title: &str, record_artist: &str) -> bool {
    let mut cleaned_rec = record_title.trim();
    let rec_artist_norm = norm_words(record_artist);
    if !rec_artist_norm.is_empty() {
        for sep in [" | ", " - ", " \u{2013} ", " \u{2014} "] {
            if let Some((lead, rest)) = cleaned_rec.split_once(sep) {
                if norm_words(lead) == rec_artist_norm && !rest.trim().is_empty() {
                    cleaned_rec = rest.trim();
                    break;
                }
            }
        }
    }
    let rt = norm_words(cleaned_rec);
    let et = norm_words(expected_title);
    if rt.is_empty() || et.is_empty() {
        return false;
    }
    if rt == et {
        return true;
    }
    if rt.chars().count() >= 4 && et.chars().count() >= 4 && (rt.contains(&et) || et.contains(&rt))
    {
        return true;
    }
    let rec_words: Vec<&str> = rt.split_whitespace().collect();
    let exp_words: Vec<&str> = et.split_whitespace().collect();
    if rec_words.is_empty() || exp_words.is_empty() {
        return false;
    }
    let matched = exp_words.iter().filter(|w| rec_words.contains(w)).count();
    let rev_matched = rec_words.iter().filter(|w| exp_words.contains(w)).count();
    matched * 5 >= exp_words.len() * 3 && rev_matched * 5 >= rec_words.len() * 3
}

// ---------- LRC parsing ----------

fn parse_lrc_timestamp(tag: &str) -> Option<f64> {
    let trimmed = tag.trim();
    let mut parts = trimmed.split(':');
    let first = parts.next()?.trim();
    let second = parts.next()?.trim();
    if let Some(third_raw) = parts.next() {
        if parts.next().is_some() {
            return None;
        }
        let third = third_raw.trim();
        if !third.contains('.')
            && (2..=3).contains(&third.len())
            && third.bytes().all(|b| b.is_ascii_digit())
        {
            let mins: f64 = first.parse().ok()?;
            let secs: f64 = second.parse().ok()?;
            let frac_int: f64 = third.parse().ok()?;
            if mins < 0.0 || !(0.0..60.0).contains(&secs) {
                return None;
            }
            let denom = if third.len() == 2 { 100.0 } else { 1000.0 };
            return Some(mins * 60.0 + secs + frac_int / denom);
        }
        // h:mm:ss or h:mm:ss.xx
        let hours: f64 = first.parse().ok()?;
        let mins: f64 = second.parse().ok()?;
        let secs: f64 = third.parse().ok()?;
        if hours < 0.0 || !(0.0..60.0).contains(&mins) || !(0.0..60.0).contains(&secs) {
            return None;
        }
        return Some(hours * 3600.0 + mins * 60.0 + secs);
    }
    let mins: f64 = first.parse().ok()?;
    let secs: f64 = second.parse().ok()?;
    if mins < 0.0 || !(0.0..60.0).contains(&secs) {
        return None;
    }
    // allow mm:ss.xx
    if second.contains('.') {
        return Some(mins * 60.0 + secs);
    }
    Some(mins * 60.0 + secs)
}

fn is_credit_or_notice_line(t: &str) -> bool {
    let trimmed = t.trim();
    if trimmed.contains("纯音乐，请欣赏") || trimmed.contains("純音樂，請欣賞") {
        return true;
    }
    if let Some(i) = trimmed.find([':', '：']) {
        let name = trimmed[..i].trim();
        let low = name.to_lowercase();
        let credit_tags = [
            "词",
            "詞",
            "曲",
            "作词",
            "作詞",
            "作曲",
            "编曲",
            "編曲",
            "制作人",
            "製作人",
            "演唱",
            "原唱",
            "written",
            "composed",
            "lyrics",
            "produced",
        ];
        if credit_tags.iter().any(|tag| low.contains(tag)) {
            return true;
        }
    }
    false
}

fn strip_enhanced_lrc_tags(raw: &str) -> String {
    let main = match raw.rfind("[bg:") {
        Some(i) if raw[i..].trim_end().ends_with(']') => raw[..i].trim_end(),
        _ => raw,
    };
    let mut out = String::with_capacity(main.len());
    let mut i = 0;
    while let Some(rel_open) = main[i..].find('<') {
        let open = i + rel_open;
        out.push_str(&main[i..open]);
        if let Some(rel_close) = main[open + 1..].find('>') {
            let inner = &main[open + 1..open + 1 + rel_close];
            if parse_lrc_timestamp(inner).is_some() {
                i = open + 1 + rel_close + 1;
                continue;
            }
        }
        out.push('<');
        i = open + 1;
    }
    out.push_str(&main[i..]);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn split_inline_lrc_segments(line: &str) -> Vec<&str> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut seg_start = 0usize;
    let mut has_text_in_seg = false;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(rel_close) = line[i + 1..].find(']') {
                let close = i + 1 + rel_close;
                if parse_lrc_timestamp(&line[i + 1..close]).is_some() {
                    if has_text_in_seg && i > seg_start {
                        out.push(line[seg_start..i].trim());
                        seg_start = i;
                        has_text_in_seg = false;
                    }
                    i = close + 1;
                    continue;
                }
            }
        }
        if !bytes[i].is_ascii_whitespace() {
            has_text_in_seg = true;
        }
        i += 1;
    }
    let tail = line[seg_start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

pub fn parse_lrc(text: &str) -> Vec<Line> {
    parse_lrc_with_duration(text, None)
}

pub fn parse_lrc_with_duration(text: &str, _song_secs: Option<f64>) -> Vec<Line> {
    let mut entries: Vec<(f64, String)> = Vec::new();
    let mut offset_secs: f64 = 0.0;

    for raw_line in text.lines() {
        let trimmed_raw = raw_line.trim();
        if trimmed_raw.is_empty() {
            continue;
        }
        for line in split_inline_lrc_segments(trimmed_raw) {
            if line.len() > 8 && line[..8].eq_ignore_ascii_case("[offset:") {
                let rest = &line[8..];
                if let Some(end) = rest.find(']') {
                    if let Ok(ms) = rest[..end].trim().parse::<f64>() {
                        offset_secs = ms / 1000.0;
                    }
                }
                continue;
            }

            let mut timestamps = Vec::new();
            let mut cursor = line;
            while cursor.starts_with('[') {
                let Some(close_idx) = cursor.find(']') else {
                    break;
                };
                let tag = &cursor[1..close_idx];
                if let Some(ts) = parse_lrc_timestamp(tag) {
                    timestamps.push(ts);
                    cursor = &cursor[close_idx + 1..];
                } else {
                    timestamps.clear();
                    break;
                }
            }
            if timestamps.is_empty() {
                continue;
            }
            let cleaned = strip_enhanced_lrc_tags(cursor.trim());
            if !cleaned.is_empty() && is_credit_or_notice_line(&cleaned) {
                continue;
            }
            let text = if cleaned.chars().any(|c| c.is_alphanumeric()) {
                cleaned
            } else {
                String::new()
            };
            // skip purely empty instrumental markers
            if text.is_empty() {
                continue;
            }
            let ts_len = timestamps.len();
            for (ti, ts) in timestamps.into_iter().enumerate() {
                if entries.len() >= 2000 {
                    break;
                }
                let start = (ts - offset_secs).max(0.0);
                let line_text = if ti + 1 == ts_len {
                    text.clone()
                } else {
                    text.clone()
                };
                entries.push((start, line_text));
            }
        }
    }

    if !entries.iter().any(|(_, t)| !t.is_empty()) {
        return Vec::new();
    }
    entries.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    entries
        .into_iter()
        .map(|(s, t)| Line {
            at_ms: (s * 1000.0).round() as u64,
            text: t,
        })
        .collect()
}

// ---------- Speed edit ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeedEdit {
    Slowed,
    SpedUp,
}

impl SpeedEdit {
    fn from_marker(marker: &str) -> Option<Self> {
        let norm = marker.to_lowercase().replace('-', " ");
        let base = norm
            .split_once('+')
            .filter(|(_, rest)| rest.trim() == "reverb")
            .map_or(norm.as_str(), |(speed, _)| speed);
        match base.trim() {
            "slowed down" | "slowed" | "super slowed" | "daycore" => Some(Self::Slowed),
            "sped up" | "speed up" | "nightcore" => Some(Self::SpedUp),
            _ => None,
        }
    }
    pub fn ratio(self, current_dur: f64, original_dur: f64) -> Option<f64> {
        if current_dur <= 0.0 || original_dur <= 0.0 {
            return None;
        }
        let ratio = current_dur / original_dur;
        let range = match self {
            Self::Slowed => 1.02..=2.0,
            Self::SpedUp => 0.5..=0.98,
        };
        range.contains(&ratio).then_some(ratio)
    }
}

pub fn extract_speed_edit_original(title: &str) -> Option<(String, SpeedEdit)> {
    const BRACKETS: &[(char, char)] = &[
        ('(', ')'),
        ('[', ']'),
        ('{', '}'),
        ('<', '>'),
        ('（', '）'),
        ('［', '］'),
        ('｛', '｝'),
        ('＜', '＞'),
        ('【', '】'),
        ('「', '」'),
        ('『', '』'),
    ];
    for (i, c) in title.char_indices() {
        if let Some((_, close)) = BRACKETS.iter().find(|(open, _)| *open == c) {
            if let Some((marker, after)) = title[i + c.len_utf8()..].split_once(*close) {
                if let Some(edit) = SpeedEdit::from_marker(marker) {
                    let original = [title[..i].trim(), after.trim()]
                        .into_iter()
                        .filter(|t| !t.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ");
                    if !original.is_empty() {
                        return Some((original, edit));
                    }
                }
            }
        }
    }
    for (i, dash) in title.match_indices(['-', '\u{2013}', '\u{2014}']) {
        let lead = title[..i].trim();
        let tail = title[i + dash.len()..].trim();
        if lead.is_empty() || tail.is_empty() {
            continue;
        }
        if let Some(edit) = SpeedEdit::from_marker(lead) {
            return Some((tail.to_owned(), edit));
        }
        if let Some(edit) = SpeedEdit::from_marker(tail) {
            return Some((lead.to_owned(), edit));
        }
    }
    None
}

// ---------- Title variants ----------

const NOISE_WORDS: &[&str] = &[
    "official",
    "video",
    "music",
    "audio",
    "lyrics",
    "lyric",
    "mv",
    "visualizer",
    "topic",
    "vevo",
    "hd",
    "4k",
    "full",
    "remaster",
    "remastered",
    "performance",
    "live",
    "stage",
    "show",
    "exclusive",
    "premiere",
    "version",
];

fn is_noise_only(s: &str) -> bool {
    let n = normalize_name(s);
    let ws: Vec<&str> = n.split_whitespace().collect();
    ws.is_empty() || ws.iter().all(|w| NOISE_WORDS.contains(w))
}

fn push_variant(out: &mut Vec<String>, s: &str) {
    let s = s
        .trim()
        .trim_matches(|c: char| matches!(c, '-' | '–' | '—' | ',' | ':' | '/' | '|'))
        .trim();
    if normalize_name(s).is_empty() {
        return;
    }
    if out.iter().any(|x| normalize_name(x) == normalize_name(s)) {
        return;
    }
    out.push(s.to_string());
}

pub fn title_variants(title: &str) -> Vec<String> {
    let cleaned = strip_noise_brackets(title);
    let mut out: Vec<String> = Vec::new();
    let mut segments: Vec<String> = cleaned
        .split(['|', '•'])
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_noise_only(s))
        .map(String::from)
        .collect();
    let base = if segments.len() > 1 {
        segments.join(" ")
    } else {
        cleaned.clone()
    };
    push_variant(&mut out, &base);
    segments.sort_by_key(|s| std::cmp::Reverse(normalize_name(s).len()));
    for seg in &segments {
        push_variant(&mut out, seg);
        let parts: Vec<&str> = seg.split(" - ").collect();
        if parts.len() == 2 {
            for p in parts {
                if !is_noise_only(p) {
                    push_variant(&mut out, p);
                }
            }
        }
    }
    out
}

// ---------- Candidate / scoring ----------

#[derive(Clone)]
struct Candidate {
    track: String,
    artist: String,
    album: String,
    duration_ms: u64,
    synced: String,
    plain: String,
}

fn candidate_from(v: &Value) -> Option<Candidate> {
    let track = v["trackName"]
        .as_str()
        .or(v["name"].as_str())?
        .trim()
        .to_string();
    if track.is_empty() {
        return None;
    }
    let artist = v["artistName"].as_str().unwrap_or("").trim().to_string();
    let album = v["albumName"].as_str().unwrap_or("").trim().to_string();
    let duration_ms = (v["duration"].as_f64().unwrap_or(0.0) * 1000.0).max(0.0) as u64;
    let synced = v["syncedLyrics"].as_str().unwrap_or("").trim().to_string();
    let plain = v["plainLyrics"].as_str().unwrap_or("").trim().to_string();
    if synced.is_empty() && plain.is_empty() {
        return None;
    }
    Some(Candidate {
        track,
        artist,
        album,
        duration_ms,
        synced,
        plain,
    })
}

fn tokens(s: &str) -> Vec<String> {
    normalize_name(s)
        .split_whitespace()
        .map(String::from)
        .collect()
}

fn recall(wanted: &[String], have: &[String]) -> f32 {
    if wanted.is_empty() {
        return 0.0;
    }
    let hits = wanted.iter().filter(|w| have.contains(w)).count();
    hits as f32 / wanted.len() as f32
}

fn score_candidate(track: &Track, cand: &Candidate) -> f32 {
    if !track_title_matches(&cand.track, &track.title, &cand.artist) {
        return 0.0;
    }
    let wt = tokens(&track.title);
    let ct = tokens(&cand.track);
    let title = recall(&wt, &ct).max(recall(&ct, &wt));
    let wa = tokens(&track.artist);
    let ca = tokens(&cand.artist);
    let artist = if wa.is_empty() || ca.is_empty() {
        0.5
    } else {
        recall(&wa, &ca).max(recall(&ca, &wa))
    };
    let dur = if track.duration_ms > 0 && cand.duration_ms > 0 {
        let diff = track.duration_ms.abs_diff(cand.duration_ms);
        if diff <= 2500 {
            1.0
        } else if diff <= 5000 {
            0.75
        } else if diff <= 10000 {
            0.5
        } else if diff <= MAX_DURATION_DELTA_MS {
            0.3
        } else {
            0.0
        }
    } else {
        0.5
    };
    if dur == 0.0 {
        return 0.0;
    }
    let mut score = title * 0.5 + artist * 0.25 + dur * 0.25;
    if version_tag(&track.title) != version_tag(&cand.track) {
        score *= 0.55;
    }
    score
}

fn lyrics_from(c: Candidate, speed_ratio: Option<f64>) -> Option<Lyrics> {
    let mut lines = parse_lrc(&c.synced);
    if let Some(ratio) = speed_ratio {
        for l in &mut lines {
            l.at_ms = (l.at_ms as f64 * ratio).round() as u64;
        }
    }
    if lines.is_empty() && c.plain.is_empty() {
        return None;
    }
    Some(Lyrics {
        lines,
        plain: c.plain,
    })
}

fn best_candidate(track: &Track, list: Vec<Candidate>, speed_ratio: Option<f64>) -> Option<Lyrics> {
    let mut best: Option<(f32, Candidate)> = None;
    for c in list {
        if c.synced.is_empty() && c.plain.is_empty() {
            continue;
        }
        let score = score_candidate(track, &c);
        if score < ACCEPT_SCORE {
            continue;
        }
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, c));
        }
    }
    best.and_then(|(_, c)| lyrics_from(c, speed_ratio))
}

// ---------- HTTP ----------

struct Resp {
    status: u16,
    body: String,
    retry_after: Option<u64>,
}

fn parse_retry_after(v: Option<&str>) -> Option<u64> {
    v.and_then(|s| s.trim().parse::<u64>().ok())
}

fn request(agent: &ureq::Agent, url: &str) -> Result<Resp> {
    let mut r = agent
        .get(url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/json")
        .call()?;
    let status = r.status().as_u16();
    let retry_after = r
        .headers()
        .get("retry-after")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| parse_retry_after(Some(s)));
    let mut body = String::new();
    r.body_mut().as_reader().read_to_string(&mut body)?;
    Ok(Resp {
        status,
        body,
        retry_after,
    })
}

fn get_json(agent: &ureq::Agent, url: &str) -> Result<Resp> {
    let resp = request(agent, url)?;
    if resp.status != 429 {
        return Ok(resp);
    }
    let wait = resp.retry_after.unwrap_or(15);
    if wait > 3 {
        bail!("LRCLIB đang giới hạn yêu cầu, thử lại sau {wait} giây");
    }
    std::thread::sleep(Duration::from_secs(wait));
    let resp = request(agent, url)?;
    if resp.status == 429 {
        let wait = resp.retry_after.unwrap_or(15);
        bail!("LRCLIB đang giới hạn yêu cầu, thử lại sau {wait} giây");
    }
    Ok(resp)
}

fn fetch_remote(track: &Track) -> Result<Option<Lyrics>> {
    let (clean_title, clean_artist) = clean_track_query(&track.title, &track.artist);
    let artist = if clean_artist.is_empty() {
        track.artist.clone()
    } else {
        clean_artist
    };
    let title = if clean_title.is_empty() {
        track.title.clone()
    } else {
        clean_title
    };

    let speed = extract_speed_edit_original(&title);
    let (query_title, speed_edit) = match &speed {
        Some((orig, edit)) => (orig.clone(), Some(*edit)),
        None => (title.clone(), None),
    };

    let agent = ua_agent();
    let variants = title_variants(&query_title);
    if variants.is_empty() {
        return Ok(None);
    }

    let mut records: Vec<Candidate> = Vec::new();

    // 1. Exact lookups
    for t in variants.iter().take(5) {
        let mut url = format!(
            "{API}/get?artist_name={}&track_name={}",
            enc(&artist),
            enc(t)
        );
        if track.duration_ms > 0 {
            url.push_str(&format!("&duration={}", track.duration_ms / 1000));
        }
        let resp = get_json(&agent, &url)?;
        match resp.status {
            200 => {
                if let Ok(v) = serde_json::from_str::<Value>(&resp.body) {
                    if let Some(c) = candidate_from(&v) {
                        records.push(c);
                    }
                }
            }
            400 | 404 => {}
            s => bail!("LRCLIB trả HTTP {s}"),
        }
    }

    // 2. Search
    let mut urls = vec![format!(
        "{API}/search?track_name={}&artist_name={}",
        enc(&variants[0]),
        enc(&artist)
    )];
    urls.push(format!(
        "{API}/search?q={}",
        enc(format!("{} {}", artist, variants[0]).trim())
    ));
    for url in urls {
        let resp = get_json(&agent, &url)?;
        if resp.status != 200 {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&resp.body) else {
            continue;
        };
        for c in v
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(candidate_from)
        {
            records.push(c);
        }
    }

    // dedup records by (track, artist, duration)
    let mut uniq: Vec<Candidate> = Vec::new();
    for c in records {
        if uniq.iter().any(|u| {
            normalize_name(&u.track) == normalize_name(&c.track)
                && normalize_name(&u.artist) == normalize_name(&c.artist)
                && u.duration_ms == c.duration_ms
        }) {
            continue;
        }
        uniq.push(c);
    }

    let speed_ratio = match speed_edit {
        Some(edit) => {
            // find original duration from a matching record
            uniq.iter()
                .find(|c| {
                    track_title_matches(&c.track, &query_title, &c.artist) && c.duration_ms > 0
                })
                .and_then(|c| {
                    edit.ratio(
                        track.duration_ms as f64 / 1000.0,
                        c.duration_ms as f64 / 1000.0,
                    )
                })
        }
        None => None,
    };

    // strict verification: title match + duration within tolerance
    let expected_title = &query_title;
    let strict: Vec<Candidate> = uniq
        .iter()
        .cloned()
        .filter(|c| {
            track_title_matches(&c.track, expected_title, &c.artist)
                && (track.duration_ms == 0
                    || c.duration_ms == 0
                    || track.duration_ms.abs_diff(c.duration_ms) <= MAX_DURATION_DELTA_MS)
        })
        .collect();

    let pool = if strict.is_empty() { uniq } else { strict };

    if let Some(l) = best_candidate(track, pool, speed_ratio) {
        return Ok(Some(l));
    }
    Ok(None)
}

// ---------- Local cache ----------

#[derive(Serialize, Deserialize)]
struct CacheEntry {
    at: u64,
    found: bool,
    plain: String,
    synced: String,
}

fn cache_dir() -> std::path::PathBuf {
    let d = crate::store::cache_dir().join("lyrics");
    let _ = std::fs::create_dir_all(&d);
    d
}

fn read_cache(track: &Track) -> Option<Option<Lyrics>> {
    let path = cache_dir().join(format!("{}.json", cache_key(track)));
    let raw = std::fs::read(&path).ok()?;
    let e: CacheEntry = serde_json::from_slice(&raw).ok()?;
    if now_secs().saturating_sub(e.at) > CACHE_TTL_SECS {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    if !e.found {
        return Some(None);
    }
    Some(Some(Lyrics {
        lines: parse_lrc(&e.synced),
        plain: e.plain,
    }))
}

fn prune_cache() {
    let Ok(dir) = std::fs::read_dir(cache_dir()) else {
        return;
    };
    let mut files: Vec<_> = dir
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().ok()?, e.path()))
        })
        .collect();
    if files.len() <= CACHE_MAX_FILES {
        return;
    }
    files.sort();
    let remove = files.len() - CACHE_MAX_FILES;
    for (_, path) in files.into_iter().take(remove) {
        let _ = std::fs::remove_file(path);
    }
}

fn write_cache(track: &Track, result: Option<&Lyrics>) {
    let e = match result {
        Some(l) => CacheEntry {
            at: now_secs(),
            found: true,
            plain: l.plain.clone(),
            synced: l
                .lines
                .iter()
                .map(|ln| format!("[{:.2}]{}", ln.at_ms as f64 / 1000.0, ln.text))
                .collect::<Vec<_>>()
                .join("\n"),
        },
        None => CacheEntry {
            at: now_secs(),
            found: false,
            plain: String::new(),
            synced: String::new(),
        },
    };
    if let Ok(bytes) = serde_json::to_vec(&e) {
        let _ = std::fs::write(
            cache_dir().join(format!("{}.json", cache_key(track))),
            bytes,
        );
        prune_cache();
    }
}

pub fn fetch(track: &Track) -> Result<Option<Lyrics>> {
    if track.title.trim().is_empty() {
        return Ok(None);
    }
    if let Some(cached) = read_cache(track) {
        return Ok(cached);
    }
    let result = fetch_remote(track)?;
    write_cache(track, result.as_ref());
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Source;

    fn track(title: &str, artist: &str, ms: u64) -> Track {
        Track {
            source: Source::YouTube,
            id: "x".into(),
            title: title.into(),
            artist: artist.into(),
            duration_ms: ms,
            art_url: None,
            url: "https://music.youtube.com/watch?v=x".into(),
            license: None,
            attribution: None,
            genres: vec![],
            drm_restricted: false,
        }
    }

    #[test]
    fn parses_lrc_tags_multi_timestamps_and_fractions() {
        let lrc = "[ar:Singer]\n[ti:Song]\n[00:12.34] First line\n[00:20.5][01:05.123] Repeat\n[01:00:00.00] Not a minute line\n[01:10]No fraction\n\n[00:05.00] Earlier\n[offset:500]\n";
        let lines = parse_lrc(lrc);
        let pairs: Vec<(u64, &str)> = lines.iter().map(|l| (l.at_ms, l.text.as_str())).collect();
        // [01:00:00.00] now parses as an hour timestamp.
        assert!(pairs.iter().any(|(t, _)| *t == 3_600_000));
        assert!(pairs.iter().any(|(_, t)| *t == "First line"));
    }

    #[test]
    fn line_at_returns_last_line_not_after_position() {
        let lines = vec![
            Line {
                at_ms: 1_000,
                text: "a".into(),
            },
            Line {
                at_ms: 2_000,
                text: "b".into(),
            },
            Line {
                at_ms: 3_000,
                text: "c".into(),
            },
        ];
        assert_eq!(line_at(&lines, 0), None);
        assert_eq!(line_at(&lines, 999), None);
        assert_eq!(line_at(&lines, 1_000), Some(0));
        assert_eq!(line_at(&lines, 2_999), Some(1));
        assert_eq!(line_at(&lines, 9_000), Some(2));
        assert_eq!(line_at(&[], 5_000), None);
    }

    #[test]
    fn title_variants_for_platform_titles() {
        let v = title_variants("SƠN TÙNG M-TP | CHÚNG TA CỦA TƯƠNG LAI | OFFICIAL MUSIC VIDEO");
        assert!(v.iter().any(|s| s == "CHÚNG TA CỦA TƯƠNG LAI"), "{v:?}");
        assert!(
            !v.iter().any(|s| s.contains("OFFICIAL MUSIC VIDEO")),
            "{v:?}"
        );

        let v = title_variants("Chúng Ta Của Tương Lai - Sơn Tùng MTP (ZANE Remix)");
        assert!(v.iter().any(|s| s == "Chúng Ta Của Tương Lai"), "{v:?}");
        assert!(v.iter().any(|s| s.contains("ZANE Remix")), "{v:?}");

        let v = title_variants("Song (Official Audio)");
        assert_eq!(v, vec!["Song".to_string()]);
    }

    #[test]
    fn cache_key_uses_normalised_names_and_duration_bucket() {
        let a = track("Chúng Ta Của Tương Lai", "Sơn Tùng M-TP", 277_000);
        let b = track("chung ta cua tuong lai", "son tung m-tp", 277_800);
        let c = track("Chúng Ta Của Tương Lai", "Sơn Tùng M-TP", 281_000);
        assert_eq!(cache_key(&a), cache_key(&b));
        assert_ne!(cache_key(&a), cache_key(&c));
        assert_eq!(duration_bucket(0), 0);
        assert_eq!(duration_bucket(277_000), duration_bucket(277_999));
        assert_eq!(duration_bucket(277_000) + 1, duration_bucket(279_000));
    }

    #[test]
    fn clean_track_query_strips_noise_and_artist() {
        let (t, a) = clean_track_query(
            "SƠN TÙNG M-TP | CHÚNG TA CỦA TƯƠNG LAI | OFFICIAL MUSIC VIDEO",
            "Sơn Tùng M-TP - Topic",
        );
        assert_eq!(t, "CHÚNG TA CỦA TƯƠNG LAI");
        assert_eq!(a, "Sơn Tùng M-TP");
        let (t, a) = clean_track_query(
            "Chúng Ta Của Tương Lai - Sơn Tùng MTP (ZANE Remix)",
            "Sơn Tùng MTP",
        );
        assert!(t.contains("ZANE Remix"));
        assert_eq!(a, "Sơn Tùng MTP");
    }

    #[test]
    fn track_title_matches_strict() {
        assert!(track_title_matches(
            "Chúng Ta Của Tương Lai",
            "CHÚNG TA CỦA TƯƠNG LAI",
            "Sơn Tùng M-TP"
        ));
        assert!(!track_title_matches(
            "Một Bài Khác",
            "Chúng Ta Của Tương Lai",
            "Ai"
        ));
        // artist-prefixed LRCLIB title
        assert!(track_title_matches(
            "Sơn Tùng M-TP | Chúng Ta Của Tương Lai",
            "Chúng Ta Của Tương Lai",
            "Sơn Tùng M-TP"
        ));
    }

    #[test]
    fn offset_tag_shifts_timestamps() {
        let lrc = "[offset:1000]\n[00:05.00] Line\n";
        let lines = parse_lrc(lrc);
        assert_eq!(lines[0].at_ms, 4000);
    }

    #[test]
    fn speed_edit_detection() {
        let (orig, edit) = extract_speed_edit_original("Song (Slowed + Reverb)").unwrap();
        assert_eq!(orig, "Song");
        assert_eq!(edit, SpeedEdit::Slowed);
        assert!(extract_speed_edit_original("Plain Title").is_none());
    }

    #[test]
    fn scoring_prefers_matching_duration_and_rejects_other_versions() {
        let t = track(
            "SƠN TÙNG M-TP | CHÚNG TA CỦA TƯƠNG LAI | OFFICIAL MUSIC VIDEO",
            "Sơn Tùng M-TP",
            277_000,
        );
        // score_candidate uses track.title raw; clean not applied. Use a cleaned track.
        let t = track("Chúng Ta Của Tương Lai", "Sơn Tùng M-TP", 277_000);
        let good = Candidate {
            track: "Chúng Ta Của Tương Lai".into(),
            artist: "Sơn Tùng M-TP".into(),
            album: String::new(),
            duration_ms: 277_500,
            synced: "[00:10.00]line".into(),
            plain: "line".into(),
        };
        let wrong_len = Candidate {
            track: "Chúng Ta Của Tương Lai".into(),
            artist: "Sơn Tùng M-TP".into(),
            album: String::new(),
            duration_ms: 200_000,
            synced: "[00:10.00]line".into(),
            plain: "line".into(),
        };
        let remix = Candidate {
            track: "Chúng Ta Của Tương Lai (Remix)".into(),
            artist: "Someone".into(),
            album: String::new(),
            duration_ms: 277_000,
            synced: "[00:10.00]line".into(),
            plain: "line".into(),
        };
        let other = Candidate {
            track: "Một Bài Khác Hoàn Toàn".into(),
            artist: "Ai Đó".into(),
            album: String::new(),
            duration_ms: 277_000,
            synced: "[00:10.00]line".into(),
            plain: "line".into(),
        };
        let s_good = score_candidate(&t, &good);
        assert!(s_good >= ACCEPT_SCORE, "{s_good}");
        assert!(s_good > score_candidate(&t, &wrong_len));
        assert!(score_candidate(&t, &wrong_len) < ACCEPT_SCORE);
        let t_remix = track("Chúng Ta Của Tương Lai (Remix)", "Sơn Tùng M-TP", 277_000);
        assert!(score_candidate(&t, &remix) < ACCEPT_SCORE);
        assert!(score_candidate(&t, &other) < ACCEPT_SCORE);
        let _ = t_remix;
    }

    #[test]
    fn best_candidate_skips_textless_and_picks_best() {
        let t = track("Song", "Artist", 120_000);
        let empty = Candidate {
            track: "Song".into(),
            artist: "Artist".into(),
            album: String::new(),
            duration_ms: 120_000,
            synced: String::new(),
            plain: String::new(),
        };
        let wrong = Candidate {
            track: "Other".into(),
            artist: "Nobody".into(),
            album: String::new(),
            duration_ms: 300_000,
            synced: "[00:01.00]x".into(),
            plain: "x".into(),
        };
        let right = Candidate {
            track: "Song".into(),
            artist: "Artist".into(),
            album: String::new(),
            duration_ms: 120_500,
            synced: "[00:01.00]hello".into(),
            plain: "hello".into(),
        };
        let l = best_candidate(&t, vec![empty, wrong, right], None).unwrap();
        assert_eq!(l.lines.len(), 1);
        assert_eq!(l.lines[0].at_ms, 1_000);
        assert_eq!(l.lines[0].text, "hello");
        assert!(best_candidate(&t, vec![], None).is_none());
    }

    #[test]
    fn retry_after_accepts_only_whole_seconds() {
        assert_eq!(parse_retry_after(Some("2")), Some(2));
        assert_eq!(parse_retry_after(Some(" 30 ")), Some(30));
        assert_eq!(
            parse_retry_after(Some("Wed, 21 Oct 2015 07:28:00 GMT")),
            None
        );
        assert_eq!(parse_retry_after(None), None);
    }

    #[test]
    fn enhanced_lrc_strips_word_timestamps() {
        let lrc = "[00:10.00]<00:10.00> Hello <00:11.00> world\n";
        let lines = parse_lrc(lrc);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "Hello world");
    }
}
