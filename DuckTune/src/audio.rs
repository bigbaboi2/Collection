//! Output device selection shared by the rodio playback path and the librespot
//! Spotify backend. Everything that drives a speaker goes through here, so a
//! chosen device, a hot-plugged headset and a vanished default endpoint are all
//! handled in one place instead of silently sticking to the first stream opened.
use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait};
use rodio::OutputStream;
use std::sync::{Arc, Mutex, OnceLock};

/// One selectable physical output endpoint.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    /// Stable key for the UI and settings: the endpoint name plus its ordinal
    /// when Windows reports several outputs with the same name.
    pub key: String,
    /// Name as the Windows device list shows it.
    pub name: String,
    pub index: usize,
    pub is_default: bool,
}

impl DeviceInfo {
    /// "Speakers (Realtek(R) Audio)" for the first match, with " #2" for twins.
    pub fn label(&self) -> String {
        if self.key == self.name {
            self.name.clone()
        } else {
            format!("{} #{}", self.name, self.index + 1)
        }
    }
}

static DEVICE_CACHE: OnceLock<Mutex<Vec<cpal::Device>>> = OnceLock::new();

fn cache() -> &'static Mutex<Vec<cpal::Device>> {
    DEVICE_CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

/// Every output endpoint the OS currently exposes, in a stable order.
pub fn list() -> Vec<DeviceInfo> {
    let host = cpal::default_host();
    let default_name = host
        .default_output_device()
        .and_then(|d| d.name().ok());
    let mut seen: Vec<String> = Vec::new();
    let mut infos = Vec::new();
    let mut devices = Vec::new();
    let Ok(outputs) = host.output_devices() else {
        return infos;
    };
    for device in outputs {
        let name = device.name().unwrap_or_else(|_| "Thiết bị không tên".into());
        let index = seen.iter().filter(|n| **n == name).count();
        seen.push(name.clone());
        let key = if index == 0 {
            name.clone()
        } else {
            format!("{name} #{}", index + 1)
        };
        infos.push(DeviceInfo {
            is_default: default_name.as_deref() == Some(name.as_str()) && index == 0,
            key,
            name,
            index,
        });
        devices.push(device);
    }
    *cache().lock().unwrap_or_else(|e| e.into_inner()) = devices;
    infos
}

/// Key of the endpoint Windows currently treats as the default output.
pub fn default_key() -> Option<String> {
    list().into_iter().find(|d| d.is_default).map(|d| d.key)
}

/// Human readable name of an endpoint key, for status lines and logs.
pub fn label_of(key: &str) -> String {
    list()
        .into_iter()
        .find(|d| d.key == key)
        .map(|d| d.label())
        .unwrap_or_else(|| key.to_string())
}

/// Which endpoint should be used right now. `wanted` is the user's pick; when the
/// user follows the system default (`follow`), or the pick is gone, the current
/// default is used instead of the first stream that happened to work at launch.
pub fn target(wanted: Option<&str>, follow: bool) -> Option<(cpal::Device, String)> {
    let infos = list();
    if infos.is_empty() {
        return None;
    }
    if !follow {
        if let Some(key) = wanted {
            if let Some(idx) = infos.iter().position(|d| d.key == key) {
                let devices = cache().lock().unwrap_or_else(|e| e.into_inner());
                if let Some(device) = devices.get(idx).cloned() {
                    return Some((device, key.to_string()));
                }
            }
            crate::diagnostics::log(
                "audio",
                format!("Thiết bị “{key}” không còn, dùng thiết bị mặc định"),
            );
        }
    }
    let found = infos.iter().position(|d| d.is_default).unwrap_or(0);
    let key = infos[found].key.clone();
    let devices = cache().lock().unwrap_or_else(|e| e.into_inner());
    devices.get(found).cloned().map(|d| (d, key))
}

/// Open a stream on one endpoint, falling back to any configuration it supports.
pub fn open<P>(device: &cpal::Device, on_error: P) -> Result<OutputStream>
where
    P: FnMut(cpal::StreamError) + Send + Clone + 'static,
{
    let name = device.name().unwrap_or_else(|_| "?".into());
    let builder = rodio::OutputStreamBuilder::from_device(device.clone())
        .map_err(|e| anyhow!("Không dựng được luồng âm thanh cho “{name}”: {e}"))?;
    let mut stream = builder
        .with_error_callback(on_error)
        .open_stream_or_fallback()
        .with_context(|| format!("Không mở được thiết bị âm thanh “{name}”"))?;
    stream.log_on_drop(false);
    Ok(stream)
}

/// Whether `key` is still among the endpoints the OS reports.
pub fn exists(key: &str) -> bool {
    list().iter().any(|d| d.key == key)
}

/// Try endpoints in order until one opens. The caller's pick comes first, then
/// the OS default, then everything else, so pulling a headset mid-song lands on
/// the speakers instead of going silent.
pub fn open_first_available(
    preferred: Option<&str>,
    mut on_error: impl FnMut(&str, &anyhow::Error) + Send + 'static,
) -> Result<(OutputStream, String)> {
    let mut order: Vec<String> = Vec::new();
    if let Some(p) = preferred {
        order.push(p.to_string());
    }
    for d in list() {
        if !order.contains(&d.key) {
            order.push(d.key);
        }
    }
    let mut last: Option<anyhow::Error> = None;
    for key in order {
        let Some((device, real_key)) = target(Some(&key), false) else {
            continue;
        };
        match open(&device, |_| {}) {
            Ok(stream) => return Ok((stream, real_key)),
            Err(e) => {
                on_error(&key, &e);
                last = Some(e);
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow!("Không tìm thấy thiết bị âm thanh")))
}

/// Shared "what did the OS default look like last time" tracker, so a hot-plug
/// can be noticed from the engine tick without re-implementing the poll.
#[derive(Clone, Default)]
pub struct DefaultWatcher(Arc<Mutex<Option<String>>>);

impl DefaultWatcher {
    /// Records the current default; returns true when it changed since the last
    /// successful call. The first call only establishes the baseline.
    pub fn changed(&self) -> bool {
        let now = default_key();
        let mut last = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if *last == now {
            return false;
        }
        let changed = last.is_some();
        *last = now;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_disambiguate_equal_names() {
        let a = DeviceInfo {
            key: "Speakers".into(),
            name: "Speakers".into(),
            index: 0,
            is_default: true,
        };
        let b = DeviceInfo {
            key: "Speakers #2".into(),
            name: "Speakers".into(),
            index: 1,
            is_default: false,
        };
        assert_eq!(a.label(), "Speakers");
        assert_eq!(b.label(), "Speakers #2");
    }

    #[test]
    fn missing_device_falls_back_to_default() {
        // Whatever hardware is attached, asking for a device that cannot exist
        // must never fail when the machine has at least one output.
        if !list().is_empty() {
            assert!(target(Some("no-such-device-xyz"), false).is_some());
        }
    }

    #[test]
    fn default_watcher_ignores_first_sample() {
        let w = DefaultWatcher::default();
        assert!(!w.changed());
        assert!(!w.changed());
    }
}