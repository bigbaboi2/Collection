//! Windows media keys and the system "now playing" overlay.
use crate::engine::{Cmd, State};
use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, PlatformConfig, SeekDirection,
};
use std::sync::mpsc::Sender;

pub struct Media {
    controls: MediaControls,
    last: Option<(String, bool)>,
}

impl Media {
    pub fn new(cc: &eframe::CreationContext<'_>, tx: Sender<Cmd>) -> Option<Self> {
        let RawWindowHandle::Win32(h) = cc.window_handle().ok()?.as_raw() else {
            return None;
        };
        let mut controls = MediaControls::new(PlatformConfig {
            dbus_name: "ducktune",
            display_name: "DuckTune",
            hwnd: Some(h.hwnd.get() as *mut std::ffi::c_void),
        })
        .ok()?;
        let ctx: egui::Context = cc.egui_ctx.clone();
        controls
            .attach(move |e| {
                let cmd = match e {
                    MediaControlEvent::Play => Cmd::Play,
                    MediaControlEvent::Pause => Cmd::Pause,
                    MediaControlEvent::Toggle => Cmd::Toggle,
                    MediaControlEvent::Next => Cmd::Next,
                    MediaControlEvent::Previous => Cmd::Prev,
                    MediaControlEvent::Stop => Cmd::Stop,
                    MediaControlEvent::SetPosition(p) => Cmd::Seek(p.0.as_millis() as u64),
                    MediaControlEvent::Seek(SeekDirection::Forward)
                    | MediaControlEvent::Seek(SeekDirection::Backward) => return,
                    _ => return,
                };
                let _ = tx.send(cmd);
                ctx.request_repaint();
            })
            .ok()?;
        Some(Self {
            controls,
            last: None,
        })
    }

    pub fn update(&mut self, state: &State) {
        let Some(t) = state.library.queue.current() else {
            return;
        };
        let now = (t.id.clone(), state.status.playing);
        if self.last.as_ref() == Some(&now) {
            return;
        }
        if self.last.as_ref().map(|l| &l.0) != Some(&now.0) {
            let _ = self.controls.set_metadata(MediaMetadata {
                title: Some(&t.title),
                artist: Some(&t.artist),
                cover_url: t.art_url.as_deref(),
                duration: Some(std::time::Duration::from_millis(state.status.duration_ms)),
                album: None,
            });
        }
        // Don't report Paused while loading/decoding the next track, otherwise
        // Windows SMTC / Bluetooth headsets can echo a Pause event back.
        if !state.status.loading {
            let _ = self.controls.set_playback(if now.1 {
                MediaPlayback::Playing { progress: None }
            } else {
                MediaPlayback::Paused { progress: None }
            });
            self.last = Some(now);
        } else {
            self.last = Some((t.id.clone(), true));
        }
    }
}
