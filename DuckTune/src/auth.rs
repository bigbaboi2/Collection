//! OAuth 2 authorization code + PKCE through the system browser and a loopback port.
use crate::net;
use crate::store::{self, Settings, Token};
use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::Rng;
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, PartialEq)]
pub enum Service {
    Spotify,
    Google,
    SoundCloud,
}

struct Config {
    name: &'static str,
    auth_url: &'static str,
    token_url: &'static str,
    port: u16,
    scope: &'static str,
    client_id: String,
    client_secret: String,
}

impl Service {
    pub fn redirect_uri(self) -> &'static str {
        match self {
            Service::Spotify => "http://127.0.0.1:8897/callback",
            Service::Google => "http://127.0.0.1:8896/callback",
            Service::SoundCloud => "http://127.0.0.1:8899/callback",
        }
    }

    fn config(self, s: &Settings) -> Config {
        match self {
            Service::Spotify => Config {
                name: "spotify",
                auth_url: "https://accounts.spotify.com/authorize",
                token_url: "https://accounts.spotify.com/api/token",
                port: 8897,
                scope: "user-library-read playlist-read-private playlist-read-collaborative",
                client_id: s.spotify_client_id.trim().into(),
                client_secret: String::new(),
            },
            Service::Google => Config {
                name: "google",
                auth_url: "https://accounts.google.com/o/oauth2/v2/auth",
                token_url: "https://oauth2.googleapis.com/token",
                port: 8896,
                scope: "https://www.googleapis.com/auth/youtube.readonly",
                client_id: s.yt_client_id.trim().into(),
                client_secret: s.yt_client_secret.trim().into(),
            },
            Service::SoundCloud => Config {
                name: "soundcloud",
                auth_url: "https://secure.soundcloud.com/authorize",
                token_url: "https://secure.soundcloud.com/oauth/token",
                port: 8899,
                scope: "",
                client_id: s.sc_client_id.trim().into(),
                client_secret: s.sc_client_secret.trim().into(),
            },
        }
    }

    pub fn token_name(self) -> &'static str {
        match self {
            Service::Spotify => "spotify",
            Service::Google => "google",
            Service::SoundCloud => "soundcloud",
        }
    }

    pub fn logged_in(self) -> bool {
        store::has_token(self.token_name())
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn random_b64(n: usize) -> String {
    let mut b = vec![0u8; n];
    rand::rng().fill(&mut b[..]);
    URL_SAFE_NO_PAD.encode(b)
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Blocking: opens the browser and waits (max 5 minutes) for the redirect.
pub fn login(service: Service, settings: &Settings) -> Result<()> {
    let c = service.config(settings);
    if c.client_id.is_empty() {
        bail!("Chưa nhập Client ID");
    }
    let listener = TcpListener::bind(("127.0.0.1", c.port))
        .with_context(|| format!("Cổng {} đang bị chiếm", c.port))?;
    listener.set_nonblocking(true)?;

    let verifier = random_b64(48);
    let state = random_b64(16);
    let mut url = url::Url::parse(c.auth_url)?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", &c.client_id)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", service.redirect_uri())
            .append_pair("state", &state)
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &challenge(&verifier));
        if !c.scope.is_empty() {
            q.append_pair("scope", c.scope);
        }
        if service == Service::Google {
            q.append_pair("access_type", "offline")
                .append_pair("prompt", "consent");
        }
    }
    open::that(url.as_str()).context("Không mở được trình duyệt")?;

    let code = wait_for_code(&listener, &state)?;
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("redirect_uri", service.redirect_uri()),
        ("client_id", c.client_id.as_str()),
        ("code_verifier", verifier.as_str()),
    ];
    if !c.client_secret.is_empty() {
        form.push(("client_secret", c.client_secret.as_str()));
    }
    let token = request_token(c.token_url, &form, None)?;
    if !store::save_token(c.name, &token) {
        bail!("Không lưu được token");
    }
    Ok(())
}

/// Returns Ok(Some(code)) for the real callback, Ok(None) for unrelated requests.
fn parse_callback(request_line: &str, state: &str) -> Result<Option<String>> {
    let path = request_line.split_whitespace().nth(1).unwrap_or("");
    let url = url::Url::parse("http://127.0.0.1")?.join(path)?;
    if url.path() != "/callback" {
        return Ok(None);
    }
    let get = |k: &str| {
        url.query_pairs()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.into_owned())
    };
    if get("state").as_deref() != Some(state) {
        return Ok(None);
    }
    if let Some(e) = get("error") {
        bail!("Đăng nhập bị từ chối: {e}");
    }
    Ok(get("code"))
}

fn wait_for_code(listener: &TcpListener, state: &str) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(300);
    while Instant::now() < deadline {
        let Ok((mut stream, _)) = listener.accept() else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut line = String::new();
        if BufReader::new(&stream).read_line(&mut line).is_err() {
            continue;
        }
        let result = parse_callback(&line, state);
        let body = match &result {
            Ok(Some(_)) => "Đăng nhập xong. Bạn có thể đóng tab này và quay lại DuckTune.",
            _ => "DuckTune: yêu cầu không hợp lệ.",
        };
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        if let Some(code) = result? {
            return Ok(code);
        }
    }
    bail!("Hết thời gian chờ đăng nhập")
}

fn request_token(url: &str, form: &[(&str, &str)], old_refresh: Option<String>) -> Result<Token> {
    let mut r = net::agent()
        .post(url)
        .header("Accept", "application/json")
        .send_form(form.iter().copied())?;
    let status = r.status();
    let v: serde_json::Value = r.body_mut().read_json().unwrap_or_default();
    if !status.is_success() {
        bail!(
            "Lỗi lấy token ({status}): {}",
            v["error_description"]
                .as_str()
                .or(v["error"].as_str())
                .unwrap_or("?")
        );
    }
    Ok(Token {
        access: v["access_token"]
            .as_str()
            .ok_or_else(|| anyhow!("Thiếu access_token"))?
            .into(),
        refresh: v["refresh_token"]
            .as_str()
            .map(String::from)
            .or(old_refresh),
        expires: now() + v["expires_in"].as_u64().unwrap_or(3600),
    })
}

/// A valid access token, refreshed if needed.
pub fn access_token(service: Service, settings: &Settings) -> Result<String> {
    // Serialised: SoundCloud refresh tokens are single-use.
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let c = service.config(settings);
    let t = store::load_token(c.name).ok_or_else(|| anyhow!("Chưa đăng nhập"))?;
    if t.expires > now() + 60 {
        return Ok(t.access);
    }
    let refresh = t
        .refresh
        .clone()
        .context("Phiên hết hạn, hãy đăng nhập lại")?;
    let mut form = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh.as_str()),
        ("client_id", c.client_id.as_str()),
    ];
    if !c.client_secret.is_empty() {
        form.push(("client_secret", c.client_secret.as_str()));
    }
    let new = request_token(c.token_url, &form, Some(refresh.clone()))?;
    store::save_token(c.name, &new);
    Ok(new.access)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_rfc7636_vector() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn callback_checks_state_and_path() {
        let ok = parse_callback("GET /callback?code=abc&state=s HTTP/1.1", "s").unwrap();
        assert_eq!(ok.as_deref(), Some("abc"));
        assert!(
            parse_callback("GET /callback?code=abc&state=x HTTP/1.1", "s")
                .unwrap()
                .is_none()
        );
        assert!(
            parse_callback("GET /favicon.ico HTTP/1.1", "s")
                .unwrap()
                .is_none()
        );
        assert!(parse_callback("GET /callback?error=access_denied&state=s HTTP/1.1", "s").is_err());
    }
}
