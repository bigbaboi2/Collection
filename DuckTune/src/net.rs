//! Shared HTTP client (Windows SChannel TLS).
use anyhow::{Result, bail};
use std::sync::OnceLock;
use std::time::Duration;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

pub fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        ureq::Agent::config_builder()
            .tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::NativeTls)
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .build()
            .into()
    })
}

pub fn get_json(url: &str, auth: &str) -> Result<serde_json::Value> {
    let mut r = agent().get(url).header("Authorization", auth).call()?;
    let status = r.status();
    if !status.is_success() {
        let body = r.body_mut().read_to_string().unwrap_or_default();
        let short: String = body.chars().take(300).collect();
        bail!("HTTP {status}: {short}");
    }
    Ok(r.body_mut().read_json()?)
}
