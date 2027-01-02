//! A short, explicit acoustic round-trip measurement. No take or WAV is created.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    time::{Duration, Instant},
};

use super::{
    AudioPlayer, CaptureState, CaptureTimes, Endpoint, WRITER_QUEUE_DEPTH, WriterMessage,
    audio_config, build_stream, default_recording_route, input_config, recording_timing,
};
use rodio::cpal::{
    self,
    traits::{HostTrait, StreamTrait},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Calibration {
    pub round_trip_ms: i32,
    pub clock_ms: i32,
    pub correction_ms: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalibrationError {
    Device,
    RouteChanged,
    Unreliable,
    Cancelled,
}

// Independent, tapered pseudo-random bursts have a sharp correlation peak.
// Leave quiet gaps and a full second after the last burst for delayed returns.
const STARTS_MS: [usize; 3] = [500, 1200, 1900];
const BURST_MS: usize = 320;
const CAPTURE_MS: usize = 3400;

struct Probe {
    rate: u32,
    block: usize,
    bursts: Vec<(usize, Vec<f32>)>,
}

impl Probe {
    fn new(rate: u32) -> Self {
        let block = (rate as usize).div_ceil(8000).max(1);
        let blocks = |ms| rate as usize * ms / 1000 / block;
        let length = blocks(BURST_MS);
        let mut seed = 0x31d5_4b29_u32;
        let mut bursts = Vec::new();
        for start in STARTS_MS {
            let mut burst = Vec::with_capacity(length);
            for i in 0..length {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let sign = if seed < u32::MAX / 2 { -1.0 } else { 1.0 };
                let fade = u16::try_from(i.min(length - 1 - i).min(120)).unwrap_or(0);
                burst.push(sign * 0.10 * f32::from(fade) / 120.0);
            }
            bursts.push((blocks(start), burst));
        }
        Self {
            rate,
            block,
            bursts,
        }
    }

    fn samples(&self) -> Vec<f32> {
        let mut audio = vec![0.0; self.rate as usize * (STARTS_MS[2] + BURST_MS + 50) / 1000];
        for (offset, burst) in &self.bursts {
            for (i, pair) in burst.windows(2).enumerate() {
                let start = (offset + i) * self.block;
                for j in 0..self.block {
                    let fraction = f32::from(u16::try_from(j).unwrap_or(0))
                        / f32::from(u16::try_from(self.block).unwrap_or(1));
                    audio[start + j] = pair[0] + (pair[1] - pair[0]) * fraction;
                }
            }
        }
        audio
    }

    fn measure(&self, mic: &[f32], channels: usize, clock_ms: i32) -> Option<Calibration> {
        let mut observations = Vec::new();
        for channel in 0..channels {
            let signal: Vec<_> = mic
                .chunks_exact(self.block * channels)
                .map(|group| group[channel..].iter().step_by(channels).sum::<f32>())
                .collect();
            let diff = |x: &[f32]| x.windows(2).map(|v| v[1] - v[0]).collect::<Vec<_>>();
            let capture = diff(&signal);
            let mut matches = Vec::new();
            for (offset, burst) in &self.bursts {
                if capture.len() < offset + burst.len() {
                    return None;
                }
                if let Some(ms) = crate::alignment::probe_lag_ms(
                    &diff(burst),
                    &capture,
                    *offset,
                    self.block,
                    self.rate,
                ) {
                    matches.push(ms);
                }
            }
            // Two channels carrying the same single burst are not independent.
            if matches.len() >= 2 {
                observations.extend(matches);
            }
        }
        observations.sort_unstable();
        let round_trip_ms = *observations.get(observations.len() / 2)?;
        let correction_ms = round_trip_ms.checked_sub(clock_ms)?;
        if observations.iter().any(|x| x.abs_diff(round_trip_ms) > 3)
            || !(-1000..=1000).contains(&correction_ms)
        {
            return None;
        }
        Some(Calibration {
            round_trip_ms,
            clock_ms,
            correction_ms,
        })
    }
}

/// Plays three test sounds and measures their return through the selected
/// microphone. Run only on a worker thread after an explicit user action.
///
/// # Errors
///
/// Returns an error on cancellation, changed devices, incomplete timing or
/// insufficient agreement. Callers must retain the previous calibration then.
pub fn calibrate_recording_route(
    expected_key: &str,
    volume: f32,
    cancel: &AtomicBool,
) -> Result<Calibration, CalibrationError> {
    use CalibrationError::{Cancelled, Device, RouteChanged, Unreliable};
    if cancel.load(Ordering::Acquire) {
        return Err(Cancelled);
    }
    if !volume.is_finite() || volume <= 0.0 {
        return Err(Device);
    }
    let device = cpal::default_host().default_input_device().ok_or(Device)?;
    let supported = input_config(&device).map_err(|_| Device)?;
    let mut config = supported.config();
    config.buffer_size = audio_config::input_buffer_size(supported.buffer_size());
    if !(8000..=384_000).contains(&config.sample_rate) || !(1..=32).contains(&config.channels) {
        return Err(Device);
    }
    let probe = Probe::new(config.sample_rate);
    let player =
        AudioPlayer::calibration(probe.samples(), config.sample_rate, volume).ok_or(Device)?;
    let route = Endpoint::new(&device, &config)
        .ok_or(Device)?
        .paired_with(player.endpoint().ok_or(Device)?);
    if route.key != expected_key {
        return Err(RouteChanged);
    }
    let (sender, receiver) = mpsc::sync_channel(WRITER_QUEUE_DEPTH);
    let first_capture = Arc::new(CaptureTimes::default());
    let overrun = Arc::new(AtomicBool::new(false));
    let stream_error = Arc::new(Mutex::new(None));
    let state = CaptureState {
        first_capture: Arc::clone(&first_capture),
        epoch: player.epoch(),
        sender,
        overrun: Arc::clone(&overrun),
        captured_samples: Arc::default(),
        pause: Arc::default(),
        stream_error: Arc::clone(&stream_error),
    };
    let stream = build_stream(
        &device,
        &config,
        supported.sample_format(),
        super::InputMode::Capture(state),
        None,
    )
    .map_err(|_| Device)?;
    let channels = usize::from(config.channels);
    let count = config.sample_rate as usize * CAPTURE_MS / 1000 * channels;
    let mut mic = Vec::with_capacity(count);
    if cancel.load(Ordering::Acquire) {
        return Err(Cancelled);
    }
    stream.play().map_err(|_| Device)?;
    player.toggle();
    let deadline = Instant::now() + Duration::from_secs(5);
    while mic.len() < count {
        if cancel.load(Ordering::Acquire) {
            return Err(Cancelled);
        }
        if Instant::now() >= deadline || overrun.load(Ordering::Relaxed) {
            return Err(Device);
        }
        match receiver.recv_timeout(Duration::from_millis(25)) {
            Ok(WriterMessage::Samples(samples, _)) => mic.extend(samples),
            Err(RecvTimeoutError::Timeout) => (),
            _ => return Err(Device),
        }
    }
    drop(stream);
    if stream_error.lock().map_err(|_| Device)?.is_some() || player.take_stream_error().is_some() {
        return Err(Device);
    }
    let timing = recording_timing(first_capture.median(), Some(&player.start));
    drop(player);
    let clock_ms = timing
        .capture_to_play_command_ms
        .zip(timing.play_command_to_output_ms)
        .and_then(|(a, b)| a.checked_add(b))
        .filter(|v| (-1000..=1000).contains(v))
        .ok_or(Device)?;
    let result = probe
        .measure(&mic[..count], channels, clock_ms)
        .ok_or(Unreliable)?;
    if cancel.load(Ordering::Acquire) {
        return Err(Cancelled);
    }
    if default_recording_route().as_ref() != Some(&route) {
        return Err(RouteChanged);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::{CAPTURE_MS, Calibration, CalibrationError, Probe, calibrate_recording_route};
    use std::sync::atomic::AtomicBool;

    fn capture(probe: &Probe, delays: [Option<usize>; 3]) -> Vec<f32> {
        let rate = probe.rate as usize;
        let mut mic = vec![0.0; rate * CAPTURE_MS / 1000];
        let audio = probe.samples();
        for ((start, burst), delay) in probe.bursts.iter().zip(delays) {
            let Some(ms) = delay else {
                continue;
            };
            let lag = rate * ms / 1000;
            for i in (start * probe.block)..((start + burst.len()) * probe.block) {
                mic[i + lag] = -0.05 * audio[i];
            }
        }
        mic
    }

    #[test]
    fn subtracts_the_existing_clock_offset_across_rates_even_on_the_second_input() {
        for rate in [8000, 44100, 48000, 96000] {
            let probe = Probe::new(rate);
            let mut seed = 79_u32;
            let stereo = capture(&probe, [Some(250); 3])
                .into_iter()
                .flat_map(|x| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let noise = if seed < u32::MAX / 2 { 0.004 } else { -0.004 };
                    [0.0, x + noise]
                })
                .collect::<Vec<_>>();
            assert_eq!(
                probe.measure(&stereo, 2, 19),
                Some(Calibration {
                    round_trip_ms: 250,
                    clock_ms: 19,
                    correction_ms: 231,
                }),
                "rate {rate}"
            );
        }
    }

    #[test]
    fn requires_independent_consistent_returns_and_supports_negative_correction() {
        let probe = Probe::new(48000);
        let measure = |delays| probe.measure(&capture(&probe, delays), 1, 35);
        assert_eq!(
            measure([Some(12), None, Some(12)]).unwrap().correction_ms,
            -23
        );
        assert_eq!(measure([None; 3]), None);
        assert_eq!(measure([Some(48), Some(154), Some(48)]), None);
        let duplicate = capture(&probe, [None, Some(60), None])
            .into_iter()
            .flat_map(|x| [x, x])
            .collect::<Vec<_>>();
        assert_eq!(probe.measure(&duplicate, 2, 20), None);
        let first = capture(&probe, [Some(12); 3]);
        let second = capture(&probe, [Some(110); 3]);
        let echo = first
            .iter()
            .zip(second)
            .map(|(a, b)| a + b)
            .collect::<Vec<_>>();
        assert_eq!(probe.measure(&echo, 1, 20), None);
    }

    #[test]
    fn cancellation_and_mute_do_not_open_devices() {
        assert_eq!(
            calibrate_recording_route("", 1.0, &AtomicBool::new(true)),
            Err(CalibrationError::Cancelled)
        );
        assert_eq!(
            calibrate_recording_route("", 0.0, &AtomicBool::new(false)),
            Err(CalibrationError::Device)
        );
    }
}
