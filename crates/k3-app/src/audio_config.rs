use std::fs;

use rodio::cpal::{self, BufferSize, SupportedBufferSize, traits::DeviceTrait};

const NATIVE_LOW_LATENCY_FRAMES: u32 = 512;
const NATIVE_MONITOR_PREFILL_MS: usize = 5;
const WSL_MONITOR_PREFILL_MS: usize = 100;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputMode {
    Playback,
    Recording,
}

pub(crate) fn output_buffer_size(mode: OutputMode) -> Option<BufferSize> {
    if is_wsl() {
        None
    } else if cfg!(target_os = "linux") && mode == OutputMode::Playback {
        // CPAL's ALSA buffer holds two periods. Allow ~80 ms at 48 kHz
        // without increasing capture, live monitoring or calibration latency.
        Some(BufferSize::Fixed(1920))
    } else {
        Some(BufferSize::Fixed(NATIVE_LOW_LATENCY_FRAMES))
    }
}

pub(crate) fn input_buffer_size(supported: &SupportedBufferSize) -> BufferSize {
    if is_wsl() {
        return BufferSize::Default;
    }

    match supported {
        SupportedBufferSize::Range { min, max } => {
            BufferSize::Fixed(NATIVE_LOW_LATENCY_FRAMES.clamp(*min, *max))
        }
        SupportedBufferSize::Unknown => BufferSize::Default,
    }
}

pub(crate) fn monitor_prefill_ms() -> usize {
    if is_wsl() {
        WSL_MONITOR_PREFILL_MS
    } else {
        NATIVE_MONITOR_PREFILL_MS
    }
}

fn is_wsl() -> bool {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .is_ok_and(|release| release.to_ascii_lowercase().contains("microsoft"))
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Endpoint {
    id: String,
    name: String,
    rate: u32,
    channels: u16,
}

impl Endpoint {
    pub(crate) fn new(device: &cpal::Device, config: &cpal::StreamConfig) -> Option<Self> {
        Some(Self {
            id: device.id().ok()?.to_string(),
            name: device.description().ok()?.name().to_owned(),
            rate: config.sample_rate,
            channels: config.channels,
        })
    }

    // Residual calibration depends on how the playback timestamp was
    // measured. Keep older estimates available for the CPAL fallback.
    pub(crate) fn render_clock(mut self, active: Option<bool>) -> Self {
        // The settings screen can inspect the default pair without opening
        // another stream. Remember whether this device needed the fallback.
        static LAST_OUTPUT: std::sync::Mutex<Option<(Endpoint, bool)>> =
            std::sync::Mutex::new(None);
        let mut last = LAST_OUTPUT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let use_position = if let Some(enabled) = active {
            *last = Some((self.clone(), enabled));
            enabled
        } else {
            last.as_ref()
                .filter(|(device, _)| device == &self)
                .map_or(cfg!(windows), |(_, enabled)| *enabled)
        };
        if use_position {
            self.id.push_str("/iaudioclock");
        }
        self
    }

    pub(crate) fn paired_with(&self, output: &Self) -> RecordingRoute {
        RecordingRoute {
            key: format!(
                "{:?}/{}/{}->{:?}/{}/{}",
                self.id, self.rate, self.channels, output.id, output.rate, output.channels
            ),
            label: format!(
                "{} ({} Hz) → {} ({} Hz)",
                self.name, self.rate, output.name, output.rate
            ),
        }
    }
}

/// Stable key for device-specific recording calibration, kept outside song projects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingRoute {
    pub key: String,
    pub label: String,
}

#[cfg(test)]
mod tests {
    use super::Endpoint;
    #[test]
    fn calibration_follows_both_device_ids_and_rates() {
        let endpoint = |id: &str, rate| Endpoint {
            id: id.into(),
            name: "USB".into(),
            rate,
            channels: 2,
        };
        let mic = endpoint("in", 48000);
        let out = endpoint("out", 48000);
        let key = mic.paired_with(&out).key;
        assert_ne!(key, endpoint("in", 44100).paired_with(&out).key);
        assert_ne!(key, mic.paired_with(&endpoint("out", 44100)).key);
        assert_ne!(key, mic.paired_with(&endpoint("other", 48000)).key);
        assert_ne!(key, endpoint("other", 48000).paired_with(&out).key);
        let native = mic.paired_with(&out.clone().render_clock(Some(true))).key;
        assert_ne!(key, native);
        assert_eq!(native, mic.paired_with(&out.clone().render_clock(None)).key);
        assert_eq!(
            key,
            mic.paired_with(&out.clone().render_clock(Some(false))).key
        );
        assert_eq!(key, mic.paired_with(&out.render_clock(None)).key);
    }
}
