//! Unified provider metadata & capabilities registry.
//!
//! Centralizes what each `Source` supports (search, related, direct stream,
//! playlists, auth, optional/license requirements) so `engine.rs`, `recommend.rs`,
//! and UI filters don't scatter ad-hoc capability checks.
use crate::model::{Source, Track};
use crate::store::Settings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderCapabilities {
    pub search: bool,
    pub related: bool,
    pub direct_stream: bool,
    pub playlists: bool,
    pub requires_auth_or_key: bool,
    pub optional: bool,
    pub license_required: bool,
}

pub fn capabilities(source: Source) -> ProviderCapabilities {
    match source {
        Source::Audius => ProviderCapabilities {
            search: true,
            related: true,
            direct_stream: true,
            playlists: false,
            requires_auth_or_key: false,
            optional: false,
            license_required: false,
        },
        Source::SoundCloud => ProviderCapabilities {
            search: true,
            related: true,
            direct_stream: true,
            playlists: true,
            requires_auth_or_key: false,
            optional: false,
            license_required: false,
        },
        Source::YouTube => ProviderCapabilities {
            search: true,
            related: true,
            direct_stream: false,
            playlists: true,
            requires_auth_or_key: false,
            optional: false,
            license_required: false,
        },
        Source::Spotify => ProviderCapabilities {
            search: true,
            related: false,
            direct_stream: false,
            playlists: true,
            requires_auth_or_key: true,
            optional: true,
            license_required: false,
        },
        Source::Jamendo => ProviderCapabilities {
            search: true,
            related: true,
            direct_stream: true,
            playlists: false,
            requires_auth_or_key: true,
            optional: false,
            license_required: true,
        },
        Source::Archive => ProviderCapabilities {
            search: true,
            related: false,
            direct_stream: true,
            playlists: false,
            requires_auth_or_key: false,
            optional: true,
            license_required: true,
        },
    }
}

/// Whether a provider is currently enabled and configured for cross-platform search.
pub fn is_active_for_search(source: Source, st: &Settings) -> bool {
    match source {
        Source::Audius | Source::SoundCloud | Source::YouTube => true,
        // Temporarily disabled pending Jamendo app access verification.
        Source::Jamendo => false,
        Source::Archive => st.enable_archive,
        Source::Spotify => false,
    }
}

/// Ordered list of active sources for "Tất cả" search. Jamendo stays disabled until its API access is verified.
pub fn search_sources(st: &Settings) -> Vec<Source> {
    let mut out = vec![Source::Audius, Source::YouTube, Source::SoundCloud];
    if is_active_for_search(Source::Archive, st) {
        out.push(Source::Archive);
    }
    out
}

/// Format a concise attribution string if the track carries license/attribution metadata.
pub fn attribution_line(track: &Track) -> Option<String> {
    match (&track.attribution, &track.license) {
        (Some(a), Some(l)) if !a.is_empty() && !l.is_empty() => Some(format!("{a} · {l}")),
        (Some(a), _) if !a.is_empty() => Some(a.clone()),
        (_, Some(l)) if !l.is_empty() => Some(format!("Giấy phép: {l}")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jamendo_and_archive_capabilities_are_declared() {
        let j = capabilities(Source::Jamendo);
        assert!(j.search && j.direct_stream && j.license_required && j.requires_auth_or_key);
        let a = capabilities(Source::Archive);
        assert!(a.search && a.direct_stream && a.optional && a.license_required);
    }

    #[test]
    fn jamendo_is_temporarily_disabled_even_if_client_id_exists() {
        let mut st = Settings::default();
        st.jamendo_client_id = "configured-id".into();
        assert!(!is_active_for_search(Source::Jamendo, &st));
        assert!(!search_sources(&st).contains(&Source::Jamendo));
    }

    #[test]
    fn search_sources_respects_config() {
        let mut st = Settings::default();
        st.jamendo_client_id.clear();
        st.enable_archive = false;
        let base = search_sources(&st);
        assert!(!base.contains(&Source::Archive));

        st.jamendo_client_id = "test_client_id".into();
        st.enable_archive = true;
        let all = search_sources(&st);
        assert!(!all.contains(&Source::Jamendo));
        assert!(all.contains(&Source::Archive));
    }
}
