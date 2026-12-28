//! Direct Spotify streaming through librespot (Premium only, unofficial).
use crate::store;
use anyhow::{Context, Result, anyhow, bail};
use librespot::core::{
    Session, SessionConfig, SpotifyUri, authentication::Credentials, cache::Cache,
};
use librespot::playback::config::{AudioFormat, Bitrate, PlayerConfig};
use librespot::playback::mixer::{Mixer, MixerConfig, softmixer::SoftMixer};
use librespot::playback::player::Player;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub use librespot::playback::player::PlayerEvent;

// librespot's own public client id and redirect (used for the "streaming" scope).
const CLIENT_ID: &str = "65b708073fc0480ea92a077233ca87bd";
const REDIRECT: &str = "http://127.0.0.1:8898/login";

fn cred_dir() -> PathBuf {
    store::data_dir().join("librespot")
}

fn cache() -> Result<Cache> {
    Ok(Cache::new(Some(cred_dir()), None, None, None)?)
}

pub fn logged_in() -> bool {
    cred_dir().join("credentials.json").is_file()
}

pub fn logout() {
    let _ = std::fs::remove_dir_all(cred_dir());
}

pub struct Connection {
    session: Session,
    /// RefCell-free ownership: the engine guard holds the whole `Connection`,
    /// so the player can simply be replaced when the output endpoint changes.
    pub player: Arc<Player>,
    mixer: Arc<SoftMixer>,
    runtime: tokio::runtime::Runtime,
    watcher: Option<tokio::task::JoinHandle<()>>,
    /// Output endpoint the sink follows (see `crate::audio`).
    device: (Option<String>, bool),
}

impl Connection {
    fn open(credentials: Credentials) -> Result<Self> {
        Self::open_on(credentials, None, true)
    }

    fn open_on(credentials: Credentials, device: Option<String>, follow: bool) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let guard = runtime.enter();
        let session = Session::new(SessionConfig::default(), Some(cache()?));
        runtime
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(20), session.connect(credentials, true))
                    .await
            })
            .context("Spotify không phản hồi")?
            .map_err(|e| anyhow!("Kết nối Spotify thất bại: {e}"))?;
        let mixer = Arc::new(SoftMixer::open(MixerConfig::default()).map_err(|e| anyhow!("{e}"))?);
        let config = PlayerConfig {
            bitrate: Bitrate::Bitrate320,
            position_update_interval: Some(Duration::from_millis(500)),
            ..Default::default()
        };
        let sink_device = device.clone();
        // Build the sink through DuckTune's own device layer instead of
        // `audio_backend::find(None)`: the upstream rodio backend ignores the
        // selected endpoint, matches devices by exact name and `unwrap()`s a
        // failed stream, which is why a pulled headset used to leave playback
        // stuck on the first device instead of moving to the speakers.
        let player = Player::new(config, session.clone(), Mixer::get_soft_volume(mixer.as_ref()), move || {
            Box::new(crate::spotify_sink::AppSink::new(
                sink_device.clone(),
                follow,
            ))
        });
        drop(guard);
        Ok(Self {
            session,
            player,
            mixer,
            runtime,
            watcher: None,
            device: (device, follow),
        })
    }

    /// Reconnect with the saved credentials.
    pub fn saved() -> Result<Self> {
        Self::saved_on(None, true)
    }

    /// Reconnect with the saved credentials on a specific endpoint.
    pub fn saved_on(device: Option<String>, follow: bool) -> Result<Self> {
        let creds = cache()?
            .credentials()
            .context("Chưa đăng nhập phát nhạc Spotify")?;
        Self::open_on(creds, device, follow)
    }

    /// Point the stream at another endpoint without dropping the session.
    pub fn set_device(&mut self, device: Option<String>, follow: bool) {
        if self.device == (device.clone(), follow) {
            return;
        }
        self.device = (device, follow);
        // librespot cannot swap the backend of a live `Player`, so rebuild it
        // on the same session; the queue position is restored by the caller.
        let (device, follow) = self.device.clone();
        let mixer = Mixer::get_soft_volume(self.mixer.as_ref());
        let session = self.session.clone();
        let config = PlayerConfig {
            bitrate: Bitrate::Bitrate320,
            position_update_interval: Some(Duration::from_millis(500)),
            ..Default::default()
        };
        self.player.stop();
        self.player = Player::new(config, session, mixer, move || {
            Box::new(crate::spotify_sink::AppSink::new(device.clone(), follow))
        });
    }

    /// Resume a Spotify track at `position_ms`, used after a device switch.
    pub fn load_at(&self, uri: &str, position_ms: u32) {
        let Ok(uri) = SpotifyUri::from_uri(uri) else {
            return;
        };
        self.player.load(uri, true, position_ms);
    }

    pub fn alive(&self) -> bool {
        !self.session.is_invalid() && !self.player.is_invalid()
    }

    pub fn set_volume(&self, v: f32) {
        self.mixer
            .set_volume((v.clamp(0.0, 1.0) * u16::MAX as f32) as u16);
    }

    pub fn load(&self, uri: &str) -> Result<()> {
        let Ok(uri) = SpotifyUri::from_uri(uri) else {
            bail!("URI Spotify không hợp lệ");
        };
        self.player.load(uri, true, 0);
        Ok(())
    }

    /// Forward player events until the player is gone.
    pub fn watch(&mut self, forward: impl Fn(PlayerEvent) + Send + 'static) {
        let mut events = self.player.get_player_event_channel();
        // One listener at a time: dropping the old receiver unsubscribes it.
        if let Some(old) = self.watcher.take() {
            old.abort();
        }
        self.watcher = Some(self.runtime.spawn(async move {
            while let Some(e) = events.recv().await {
                forward(e);
            }
        }));
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.player.stop();
        self.session.shutdown();
    }
}

/// Browser login for streaming; stores reusable credentials.
pub fn login() -> Result<()> {
    login_on(None, true)
}

/// Browser login for streaming; stores reusable credentials.
pub fn login_on(device: Option<String>, follow: bool) -> Result<()> {
    let token = librespot_oauth::OAuthClientBuilder::new(CLIENT_ID, REDIRECT, vec!["streaming"])
        .open_in_browser()
        .build()
        .map_err(|e| anyhow!("{e}"))?
        .get_access_token()
        .map_err(|e| anyhow!("Đăng nhập Spotify thất bại: {e}"))?;
    Connection::open_on(Credentials::with_access_token(token.access_token), device, follow)?;
    if !logged_in() {
        bail!("Không lưu được thông tin đăng nhập");
    }
    Ok(())
}
