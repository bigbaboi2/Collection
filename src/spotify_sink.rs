//! `librespot_playback::audio_backend::Sink` built on DuckTune's own device
//! layer, so Spotify output honors the device the user picked and survives a
//! pulled headset instead of `unwrap()`-ing inside the upstream backend.
use crate::audio;
use cpal::traits::DeviceTrait;
use librespot::playback::audio_backend::{Sink, SinkError, SinkResult};
use librespot::playback::convert::Converter;
use librespot::playback::decoder::AudioPacket;
use librespot::playback::{NUM_CHANNELS, SAMPLE_RATE};
use rodio::OutputStream;
use std::thread;
use std::time::Duration;

pub struct AppSink {
    device: Option<String>,
    follow_default: bool,
    stream: Option<OutputStream>,
    sink: Option<rodio::Sink>,
    key: Option<String>,
}

impl AppSink {
    pub fn new(device: Option<String>, follow_default: bool) -> Self {
        Self {
            device,
            follow_default,
            stream: None,
            sink: None,
            key: None,
        }
    }

    fn refresh_device(&mut self, device: Option<String>, follow: bool) {
        self.device = device;
        self.follow_default = follow;
    }

    fn open(&mut self) -> SinkResult<()> {
        let wanted = if self.follow_default {
            None
        } else {
            self.device.as_deref()
        };
        let Some((dev, key)) = audio::target(wanted, self.follow_default) else {
            return Err(SinkError::ConnectionRefused(
                "Không tìm thấy thiết bị âm thanh".into(),
            ));
        };
        let name = dev.name().unwrap_or_else(|_| "?".into());
        let stream = audio::open(&dev, |_| {}).map_err(|e| {
            SinkError::OnWrite(format!("Không mở được thiết bị “{name}”: {e:#}"))
        })?;
        self.sink = Some(rodio::Sink::connect_new(stream.mixer()));
        self.stream = Some(stream);
        self.key = Some(key);
        Ok(())
    }
}

impl Sink for AppSink {
    fn start(&mut self) -> SinkResult<()> {
        if self.sink.is_none() {
            self.open()?;
        }
        if let Some(s) = &self.sink {
            s.play();
        }
        Ok(())
    }

    fn stop(&mut self) -> SinkResult<()> {
        if let Some(s) = &self.sink {
            s.pause();
        }
        self.sink = None;
        self.stream = None;
        self.key = None;
        Ok(())
    }

    fn write(&mut self, packet: AudioPacket, converter: &mut Converter) -> SinkResult<()> {
        if self.sink.is_none() {
            self.open()?;
        }
        let samples = packet
            .samples()
            .map_err(|e| SinkError::OnWrite(e.to_string()))?;
        let samples_f32 = converter.f64_to_f32(samples);
        let source = rodio::buffer::SamplesBuffer::new(
            NUM_CHANNELS as cpal::ChannelCount,
            SAMPLE_RATE,
            samples_f32.to_vec(),
        );
        let Some(sink) = &self.sink else {
            return Err(SinkError::OnWrite("Thiết bị âm thanh đã đóng".into()));
        };
        sink.append(source);
        // Roughly half a second of buffer, same as librespot's own rodio sink.
        while sink.len() > 26 {
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}

impl AppSink {
    pub fn set_device(&mut self, device: Option<String>, follow_default: bool) {
        self.refresh_device(device, follow_default);
        // Force a rebind on the next write so a device switch takes effect
        // without restarting the Spotify session.
        if let Some(key) = self.key.clone() {
            let wanted = if self.follow_default {
                audio::default_key()
            } else {
                Some(key.clone())
            };
            if wanted.as_deref() != Some(key.as_str()) || !audio::exists(&key) {
                self.sink = None;
                self.stream = None;
            }
        }
    }
}