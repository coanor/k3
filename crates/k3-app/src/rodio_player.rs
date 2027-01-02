use std::{
    error::Error,
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use k3_audio::PitchShiftSource;
use rodio::{
    ChannelCount, DeviceSinkBuilder, MixerDeviceSink, Player, SampleRate, Source, cpal,
    cpal::{
        SampleFormat,
        traits::{DeviceTrait, HostTrait, StreamTrait},
    },
    mixer::{Mixer, mixer},
};

use crate::audio_config::{self, OutputMode};

#[cfg(any(windows, test))]
mod device_clock;
mod read_ahead;
#[cfg(windows)]
mod wasapi_output;

/// Owns the operating-system audio stream and one controllable decoded track.
///
/// This adapter deliberately knows nothing about the TUI or project format.
pub struct AudioPlayer {
    device: Output,
    decoder: Option<read_ahead::Decoder>,
    mode: OutputMode,
    pub(crate) start: Arc<PlaybackStart>,
    player: Player,
    duration: Option<Duration>,
    stream_error: Arc<Mutex<Option<String>>>,
}

#[derive(Default)]
pub(crate) struct PlaybackStart {
    pub command: OnceLock<Instant>,
    pub output: OnceLock<Instant>,
}

// The first unpaused frame can fall anywhere in the output buffer. Store
// its predicted presentation time relative to a monotonic process clock.
#[derive(Clone, Copy)]
pub(crate) struct StreamEpoch {
    pub device: cpal::StreamInstant,
    pub process: Instant,
}

impl StreamEpoch {
    pub fn translate(self, time: cpal::StreamInstant) -> Option<Instant> {
        if let Some(delta) = time.duration_since(&self.device) {
            self.process.checked_add(delta)
        } else {
            self.process.checked_sub(self.device.duration_since(&time)?)
        }
    }
}

pub(crate) struct OutputClock {
    epoch: OnceLock<StreamEpoch>,
    origin: Instant,
    frame_ns: AtomicU64,
}

impl OutputClock {
    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) fn set_frame(&self, at: Instant) {
        let ns =
            u64::try_from(at.saturating_duration_since(self.origin).as_nanos()).unwrap_or(u64::MAX);
        self.frame_ns.store(ns, Ordering::Relaxed);
    }

    fn new() -> Self {
        Self {
            epoch: OnceLock::new(),
            origin: Instant::now(),
            frame_ns: AtomicU64::new(u64::MAX),
        }
    }

    fn presentation_ns(&self, time: cpal::OutputStreamTimestamp) -> Option<u64> {
        let now = Instant::now();
        let lead = time.playback.duration_since(&time.callback)?;
        if lead > Duration::from_secs(1) {
            return None;
        }
        // WASAPI capture and playback timestamps share the performance counter.
        // Keep a single mapping even when a driver's callback timestamp repeats.
        let presentation = if cfg!(windows) && time.callback > cpal::StreamInstant::new(0, 0) {
            self.epoch
                .get_or_init(|| StreamEpoch {
                    device: time.callback,
                    process: now,
                })
                .translate(time.playback)?
        } else {
            now.checked_add(lead)?
        };
        u64::try_from(presentation.checked_duration_since(self.origin)?.as_nanos()).ok()
    }

    fn mark_source<S: Source>(
        self: &Arc<Self>,
        source: S,
        start: Arc<PlaybackStart>,
    ) -> impl Source + use<S> {
        let clock = Arc::clone(self);
        // Rodio calls this on the first pull, including for leading silence.
        source.periodic_access(Duration::MAX, move |_| {
            let ns = clock.frame_ns.load(Ordering::Relaxed);
            if ns != u64::MAX {
                let _ = start.output.set(clock.origin + Duration::from_nanos(ns));
            }
        })
    }
}

enum RenderStream {
    // The recorder owns the duplex stream so it closes immediately on stop.
    #[cfg(any(windows, target_os = "linux"))]
    Duplex,
    Cpal {
        _stream: cpal::Stream,
    },
    #[cfg(windows)]
    Wasapi {
        _stream: wasapi_output::Stream,
    },
}

enum Output {
    Timed {
        _stream: RenderStream,
        mixer: Mixer,
        clock: Arc<OutputClock>,
        endpoint: Option<crate::audio_config::Endpoint>,
    },
    Fallback(MixerDeviceSink),
}

impl Output {
    fn mixer(&self) -> &Mixer {
        match self {
            Self::Timed { mixer, .. } => mixer,
            Self::Fallback(sink) => sink.mixer(),
        }
    }

    // Keep Rodio's mixer but get presentation times from the render client.
    // Prefer the device playhead on Windows, then use CPAL callback timing.
    fn open_timed(errors: &Arc<Mutex<Option<String>>>, mode: OutputMode) -> Option<Self> {
        let device = cpal::default_host().default_output_device()?;
        let supported = device.default_output_config().ok()?;
        let mut config = supported.config();
        if let Some(size) = audio_config::output_buffer_size(mode) {
            config.buffer_size = size;
        }
        #[cfg(windows)]
        if supported.sample_format() == SampleFormat::F32 {
            let (mixer, samples) = mixer(
                ChannelCount::new(config.channels)?,
                SampleRate::new(config.sample_rate)?,
            );
            let clock = Arc::new(OutputClock::new());
            if let Some(stream) = wasapi_output::Stream::start(
                &device,
                &config,
                Arc::clone(&clock),
                samples,
                Arc::clone(errors),
            ) {
                return Some(Self::Timed {
                    _stream: RenderStream::Wasapi { _stream: stream },
                    endpoint: audio_config::Endpoint::new(&device, &config)
                        .map(|endpoint| endpoint.render_clock(Some(true))),
                    mixer,
                    clock,
                });
            }
        }
        macro_rules! stream {
            ($sample:ty) => {
                Self::build_timed::<$sample>(&device, &config, Arc::clone(errors))
            };
        }
        match supported.sample_format() {
            SampleFormat::F32 => stream!(f32),
            SampleFormat::F64 => stream!(f64),
            SampleFormat::I8 => stream!(i8),
            SampleFormat::I16 => stream!(i16),
            SampleFormat::I24 => stream!(cpal::I24),
            SampleFormat::I32 => stream!(i32),
            SampleFormat::I64 => stream!(i64),
            SampleFormat::U8 => stream!(u8),
            SampleFormat::U16 => stream!(u16),
            SampleFormat::U24 => stream!(cpal::U24),
            SampleFormat::U32 => stream!(u32),
            SampleFormat::U64 => stream!(u64),
            _ => None,
        }
    }

    fn build_timed<T>(
        device: &cpal::Device,
        config: &cpal::StreamConfig,
        errors: Arc<Mutex<Option<String>>>,
    ) -> Option<Self>
    where
        T: cpal::SizedSample + cpal::FromSample<f32>,
    {
        let (mixer, mut samples) = mixer(
            ChannelCount::new(config.channels)?,
            SampleRate::new(config.sample_rate)?,
        );
        let clock = Arc::new(OutputClock::new());
        let cursor = Arc::clone(&clock);
        let channels = usize::from(config.channels);
        let frame_ns = 1_000_000_000 / u64::from(config.sample_rate);
        let stream = device
            .build_output_stream(
                config,
                move |data: &mut [T], info| {
                    let mut presentation_ns =
                        cursor.presentation_ns(info.timestamp()).unwrap_or(u64::MAX);
                    for frame in data.chunks_mut(channels) {
                        cursor.frame_ns.store(presentation_ns, Ordering::Relaxed);
                        for sample in frame {
                            *sample = T::from_sample(samples.next().unwrap_or(0.0));
                        }
                        presentation_ns = presentation_ns.saturating_add(frame_ns);
                    }
                },
                move |error| record_stream_error(&errors, &error),
                None,
            )
            .ok()?;
        stream.play().ok()?;
        Some(Self::Timed {
            _stream: RenderStream::Cpal { _stream: stream },
            endpoint: audio_config::Endpoint::new(device, config)
                .map(|endpoint| endpoint.render_clock(Some(false))),
            mixer,
            clock,
        })
    }
}

impl AudioPlayer {
    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) fn duplex(rate: u32) -> Option<(Self, rodio::mixer::MixerSource, Arc<OutputClock>)> {
        let (mixer, samples) = mixer(ChannelCount::new(2)?, SampleRate::new(rate)?);
        let player = Player::connect_new(&mixer);
        player.pause();
        let clock = Arc::new(OutputClock::new());
        let device = Output::Timed {
            _stream: RenderStream::Duplex,
            mixer,
            clock: Arc::clone(&clock),
            endpoint: None,
        };
        Some((
            Self {
                device,
                decoder: None,
                mode: OutputMode::Recording,
                player,
                duration: None,
                start: Arc::default(),
                stream_error: Arc::default(),
            },
            samples,
            clock,
        ))
    }

    #[cfg(all(test, windows))]
    pub(crate) fn append_silence(&self, clock: &Arc<OutputClock>, rate: u32) {
        let silence = rodio::buffer::SamplesBuffer::new(
            ChannelCount::new(2).unwrap(),
            SampleRate::new(rate).unwrap(),
            vec![0.0; 2 * rate as usize],
        );
        self.player
            .append(clock.mark_source(silence, Arc::clone(&self.start)));
    }

    /// Presentation cursor of the output buffer being filled. Use the
    /// command time if a backend provides no usable presentation clock.
    pub(crate) fn presentation_cursor(&self) -> Option<Instant> {
        let Output::Timed { clock, .. } = &self.device else {
            return None;
        };
        let ns = clock.frame_ns.load(Ordering::Relaxed);
        (ns != u64::MAX).then(|| clock.origin + Duration::from_nanos(ns))
    }

    pub(crate) fn output_ready(&self) -> bool {
        matches!(self.device, Output::Fallback(_)) || self.presentation_cursor().is_some()
    }

    pub(crate) fn epoch(&self) -> Option<StreamEpoch> {
        match &self.device {
            Output::Timed { clock, .. } => clock.epoch.get().copied(),
            Output::Fallback(_) => None,
        }
    }

    pub(crate) fn endpoint(&self) -> Option<&crate::audio_config::Endpoint> {
        match &self.device {
            Output::Timed { endpoint, .. } => endpoint.as_ref(),
            Output::Fallback(_) => None,
        }
    }

    /// Use the same paused player and output clock as a real take. Never
    /// fall back to an untimed device for a latency measurement.
    pub(crate) fn calibration(samples: Vec<f32>, rate: u32, volume: f32) -> Option<Self> {
        let stream_error = Arc::new(Mutex::new(None));
        let device = Output::open_timed(&stream_error, OutputMode::Recording)?;
        let Output::Timed { clock, .. } = &device else {
            return None;
        };
        let player = Player::connect_new(device.mixer());
        player.pause();
        player.set_volume(volume.clamp(0.0, 1.0));
        let start = Arc::default();
        let source = rodio::buffer::SamplesBuffer::new(
            ChannelCount::new(1)?,
            SampleRate::new(rate)?,
            samples,
        );
        player.append(clock.mark_source(source, Arc::clone(&start)));
        // Wait for the output clock before snapshotting its epoch for capture.
        let deadline = Instant::now() + Duration::from_millis(500);
        while clock.frame_ns.load(Ordering::Relaxed) == u64::MAX {
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Some(Self {
            device,
            decoder: None,
            mode: OutputMode::Recording,
            start,
            player,
            duration: None,
            stream_error,
        })
    }

    /// Opens a media file and starts playback immediately.
    ///
    /// # Errors
    ///
    /// Returns an audio device, file, decode, or seek error.
    pub fn open(path: &Path, key_shift_semitones: i8) -> Result<Self, Box<dyn Error>> {
        Self::open_with_state(path, key_shift_semitones, true, OutputMode::Playback)
    }

    /// Opens a media file without starting playback.
    ///
    /// # Errors
    ///
    /// Returns an audio device, file, decode, or seek error.
    pub fn open_paused(path: &Path, key_shift_semitones: i8) -> Result<Self, Box<dyn Error>> {
        Self::open_with_state(path, key_shift_semitones, false, OutputMode::Playback)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn open_for_recording(path: &Path, shift: i8) -> Result<Self, Box<dyn Error>> {
        Self::open_with_state(path, shift, false, OutputMode::Recording)
    }

    pub(crate) fn recording_output(&self) -> bool {
        self.mode == OutputMode::Recording
    }

    fn open_with_state(
        path: &Path,
        key_shift_semitones: i8,
        should_play: bool,
        mode: OutputMode,
    ) -> Result<Self, Box<dyn Error>> {
        let stream_error = Arc::new(Mutex::new(None));
        let device = if let Some(output) = Output::open_timed(&stream_error, mode) {
            output
        } else {
            let callback_state = Arc::clone(&stream_error);
            let mut builder = DeviceSinkBuilder::from_default_device()?;
            if let Some(buffer_size) = audio_config::output_buffer_size(mode) {
                builder = builder.with_buffer_size(buffer_size);
            }
            let mut sink = builder
                .with_error_callback(move |error| record_stream_error(&callback_state, &error))
                .open_sink_or_fallback()?;
            sink.log_on_drop(false);
            Output::Fallback(sink)
        };
        let player = Player::connect_new(device.mixer());
        let mut this = Self {
            device,
            decoder: None,
            mode,
            start: Arc::default(),
            player,
            duration: None,
            stream_error,
        };
        this.load(path, Duration::ZERO, should_play, key_shift_semitones)?;
        Ok(this)
    }

    /// Replaces the current source while choosing position, state, and key shift.
    ///
    /// # Errors
    ///
    /// Returns a file, decode, or seek error.
    pub fn load(
        &mut self,
        path: &Path,
        position: Duration,
        should_play: bool,
        key_shift_semitones: i8,
    ) -> Result<(), Box<dyn Error>> {
        let decoder = crate::take_audio::playback_source(path)?;
        let duration = decoder.total_duration();
        let source = PitchShiftSource::new(decoder, key_shift_semitones);
        let (decoder, track) = read_ahead::Decoder::start(source, position)?;
        self.player.clear();
        // Rodio's mixer keeps one converter per queue. Buffered tracks have an
        // unbounded span, so clearing that queue cannot change its input format.
        if self
            .decoder
            .as_ref()
            .is_some_and(|old| !old.same_format(&decoder))
        {
            let player = Player::connect_new(self.device.mixer());
            player.set_volume(self.player.volume());
            self.player = player;
        }
        self.start = Arc::default();
        self.append_source(track, should_play);
        self.decoder = Some(decoder);
        self.duration = duration;
        Ok(())
    }

    fn append_source(&self, source: read_ahead::BufferedTrack, should_play: bool) {
        if !should_play {
            self.player.pause();
        }
        if let Output::Timed { clock, .. } = &self.device {
            self.player
                .append(clock.mark_source(source, Arc::clone(&self.start)));
        } else {
            self.player.append(source);
        }
        if should_play {
            self.player.play();
        }
    }

    pub fn toggle(&self) {
        if self.player.is_paused() {
            let _ = self.start.command.set(Instant::now());
            self.player.play();
        } else {
            self.player.pause();
        }
    }

    pub fn play_prepared(&self) {
        self.player.play();
    }

    /// Moves relative to the current playback position.
    ///
    /// # Errors
    ///
    /// Returns an error when the decoder cannot seek to the target position.
    pub fn seek_by(&self, seconds: i64) -> Result<(), Box<dyn Error>> {
        let current = self.position();
        let target = if seconds.is_negative() {
            current.saturating_sub(Duration::from_secs(seconds.unsigned_abs()))
        } else {
            current.saturating_add(Duration::from_secs(seconds.unsigned_abs()))
        };
        self.seek_to(target)
    }

    /// Moves to an absolute playback position.
    ///
    /// # Errors
    ///
    /// Returns an error when the decoder cannot seek to the target position.
    pub fn seek_to(&self, position: Duration) -> Result<(), Box<dyn Error>> {
        if let Some(decoder) = &self.decoder {
            let position = self
                .duration
                .map_or(position, |duration| duration.min(position));
            let track = decoder.seek(position)?;
            let should_play = !self.player.is_paused();
            self.player.clear();
            self.append_source(track, should_play);
        } else {
            self.player.try_seek(position)?;
        }
        Ok(())
    }

    pub fn set_volume(&self, volume: f32) {
        self.player.set_volume(volume.clamp(0.0, 2.0));
    }

    pub fn adjust_volume(&self, delta: f32) {
        self.set_volume(self.volume() + delta);
    }

    pub fn position(&self) -> Duration {
        self.decoder
            .as_ref()
            .map_or_else(|| self.player.get_pos(), read_ahead::Decoder::position)
    }

    pub fn duration(&self) -> Option<Duration> {
        self.duration
    }

    pub fn volume(&self) -> f32 {
        self.player.volume()
    }

    pub fn is_paused(&self) -> bool {
        self.player.is_paused()
    }

    pub fn is_finished(&self) -> bool {
        self.player.empty()
    }

    pub fn take_stream_error(&self) -> Option<String> {
        self.stream_error.lock().ok()?.take()
    }

    /// Connects a microphone monitor to the same output mixer as playback.
    #[must_use]
    pub fn live_monitor(
        &self,
        channels: u16,
        sample_rate: u32,
        enabled: bool,
        prefill_ms: usize,
    ) -> (MonitorTap, MonitorControl) {
        let (tap, source) = live_monitor(channels, sample_rate, enabled, prefill_ms);
        let control = tap.control();
        self.device.mixer().add(source);
        (tap, control)
    }
}

const MONITOR_BUFFER_MS: usize = 250;
const MAX_MONITOR_PERCENT: u16 = 400;

/// Producer handle for microphone samples mixed into the active playback device.
pub struct MonitorTap {
    producer: rtrb::Producer<f32>,
    enabled: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    percent: Arc<AtomicU16>,
}

impl MonitorTap {
    pub fn send(&mut self, samples: &[f32]) {
        if self.enabled.load(Ordering::Relaxed) {
            let _ = self.producer.push_partial_slice(samples);
        }
    }

    fn control(&self) -> MonitorControl {
        MonitorControl {
            enabled: Arc::clone(&self.enabled),
            closed: Arc::clone(&self.closed),
            percent: Arc::clone(&self.percent),
        }
    }
}

/// Cloneable control handle for a live microphone monitor.
#[derive(Clone)]
pub struct MonitorControl {
    enabled: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    percent: Arc<AtomicU16>,
}

impl MonitorControl {
    pub fn set_level(&self, percent: u16) {
        self.percent
            .store(percent.min(MAX_MONITOR_PERCENT), Ordering::Relaxed);
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn close(&self) {
        self.enabled.store(false, Ordering::Relaxed);
        self.closed.store(true, Ordering::Relaxed);
    }
}

struct LiveMonitorSource {
    consumer: rtrb::Consumer<f32>,
    enabled: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    percent: Arc<AtomicU16>,
    channels: ChannelCount,
    sample_rate: SampleRate,
    prefill_samples: usize,
    started: bool,
}

impl Iterator for LiveMonitorSource {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if !self.enabled.load(Ordering::Relaxed) {
            while self.consumer.pop().is_ok() {}
            self.started = false;
            return (!self.closed.load(Ordering::Relaxed)).then_some(0.0);
        }

        if self.closed.load(Ordering::Relaxed) && self.consumer.is_empty() {
            return None;
        }
        if !self.started {
            if self.consumer.slots() < self.prefill_samples {
                return Some(0.0);
            }
            self.started = true;
        }

        match self.consumer.pop() {
            Ok(sample) => {
                let gain = f32::from(self.percent.load(Ordering::Relaxed)) / 100.0;
                Some((sample * gain).clamp(-1.0, 1.0))
            }
            Err(rtrb::PopError::Empty) => {
                self.started = false;
                Some(0.0)
            }
        }
    }
}

impl Source for LiveMonitorSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> SampleRate {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

fn live_monitor(
    channels: u16,
    sample_rate: u32,
    enabled: bool,
    prefill_ms: usize,
) -> (MonitorTap, LiveMonitorSource) {
    let samples_per_millisecond = sample_rate as usize * channels as usize / 1_000;
    let capacity = (samples_per_millisecond * MONITOR_BUFFER_MS).max(1);
    let prefill_samples = (samples_per_millisecond * prefill_ms).max(1);
    let (producer, consumer) = rtrb::RingBuffer::new(capacity);
    let enabled = Arc::new(AtomicBool::new(enabled));
    let closed = Arc::new(AtomicBool::new(false));
    let percent = Arc::new(AtomicU16::new(MAX_MONITOR_PERCENT));
    let tap = MonitorTap {
        percent: Arc::clone(&percent),
        producer,
        enabled: Arc::clone(&enabled),
        closed: Arc::clone(&closed),
    };
    let source = LiveMonitorSource {
        percent,
        consumer,
        enabled,
        closed,
        channels: ChannelCount::new(channels).expect("CPAL channel count is non-zero"),
        sample_rate: SampleRate::new(sample_rate).expect("CPAL sample rate is non-zero"),
        prefill_samples,
        started: false,
    };
    (tap, source)
}

fn record_stream_error(state: &Mutex<Option<String>>, error: &cpal::StreamError) {
    // WSLg can report a transient output underrun when its microphone stream starts.
    // CPAL keeps the stream alive, so treating this as fatal only corrupts the TUI.
    if *error == cpal::StreamError::BufferUnderrun {
        return;
    }
    if let Ok(mut state) = state.lock() {
        *state = Some(error.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::{OutputClock, PlaybackStart, live_monitor, record_stream_error};
    use rodio::{
        ChannelCount, Player, SampleRate, buffer::SamplesBuffer, cpal::StreamError, mixer::mixer,
    };
    use std::{
        sync::atomic::Ordering,
        sync::{Arc, Mutex},
        time::Duration,
    };

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn switching_track_formats_keeps_playback_at_real_time() {
        let dir = tempfile::tempdir().unwrap();
        for output_rate in [44_100, 48_000] {
            let (mut player, mut output, _) = super::AudioPlayer::duplex(output_rate).unwrap();
            player.set_volume(0.5);
            // Count output frames instead of sleeping. The whole clip fits in the
            // decoder's initial buffer, so scheduling cannot affect this clock.
            let samples_per_tick = (output_rate / 100 * 2) as usize;
            for (rate, channels) in [(44_100, 2), (48_000, 2), (44_100, 2), (44_100, 1)] {
                let path = dir.path().join(format!("{rate}-{channels}.wav"));
                let spec = hound::WavSpec {
                    channels,
                    sample_rate: rate,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                };
                let mut wav = hound::WavWriter::create(&path, spec).unwrap();
                for _ in 0..rate / 100 * 7 * u32::from(channels) {
                    wav.write_sample(16_384_i16).unwrap();
                }
                wav.finalize().unwrap();

                player.load(&path, Duration::ZERO, false, 0).unwrap();
                assert!(player.is_paused());
                assert!(output.by_ref().take(2 * samples_per_tick).all(|s| s == 0.0));
                assert_eq!(player.position(), Duration::ZERO);
                player.play_prepared();
                output.nth(2 * samples_per_tick - 1).unwrap();
                let start = player.position();
                assert!(
                    output
                        .by_ref()
                        .take(3 * samples_per_tick)
                        .all(|s| (s - 0.25).abs() < 0.001)
                );
                let elapsed = player.position().checked_sub(start).unwrap();
                assert!(
                    elapsed.abs_diff(Duration::from_millis(30)) < Duration::from_micros(100),
                    "{rate} Hz, {channels} channels on {output_rate} Hz output advanced {elapsed:?}"
                );
                output.nth(6 * samples_per_tick - 1).unwrap();
                assert!(player.is_finished());
            }
        }
    }

    #[test]
    fn timestamps_first_unpaused_source_frame_even_during_silence() {
        let channels = ChannelCount::new(2).unwrap();
        let rate = SampleRate::new(44_100).unwrap();
        let (mixer, mut output) = mixer(channels, rate);
        let player = Player::connect_new(&mixer);
        let clock = Arc::new(OutputClock::new());
        let start = Arc::new(PlaybackStart::default());
        let silent = SamplesBuffer::new(channels, rate, vec![0.0; 8_820]);
        player.pause();
        player.append(clock.mark_source(silent, Arc::clone(&start)));
        clock.frame_ns.store(1_000_000, Ordering::Relaxed);
        assert_eq!(output.by_ref().take(1_024).count(), 1_024);
        assert!(start.output.get().is_none());
        clock.frame_ns.store(37_000_000, Ordering::Relaxed);
        player.play();
        assert_eq!(output.by_ref().take(1_024).count(), 1_024);
        assert_eq!(
            start.output.get().copied(),
            Some(clock.origin + Duration::from_millis(37))
        );
    }

    #[test]
    fn ignores_recoverable_buffer_underrun() {
        let state = Mutex::new(None);
        record_stream_error(&state, &StreamError::BufferUnderrun);
        assert_eq!(*state.lock().unwrap(), None);
    }

    #[test]
    fn retains_fatal_stream_error() {
        let state = Mutex::new(None);
        record_stream_error(&state, &StreamError::DeviceNotAvailable);
        assert!(
            state
                .lock()
                .unwrap()
                .as_deref()
                .unwrap()
                .contains("no longer available")
        );
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn failed_render_stream_is_discarded_before_retry() {
        use crate::{AudioCommand, PlaybackBackend, RodioBackend};
        let (player, samples, _) = super::AudioPlayer::duplex(48_000).unwrap();
        drop(samples);
        let message = "WASAPI playback failed: Handle wait timed out";
        *player.stream_error.lock().unwrap() = Some(message.into());
        let mut backend = RodioBackend::default();
        backend.player = Some(player);
        assert_eq!(backend.execute(AudioCommand::Refresh).unwrap_err(), message);
        assert!(backend.player().is_none());
    }

    #[test]
    fn live_monitor_can_be_toggled_and_applies_monitor_gain() {
        let (mut tap, mut source) = live_monitor(1, 1_000, false, 100);
        tap.send(&[0.25]);
        assert_eq!(source.next(), Some(0.0));

        tap.enabled.store(true, Ordering::Relaxed);
        let mut samples = vec![0.0; 100];
        samples[0] = 0.125;
        samples[1] = -0.25;
        samples[2] = 0.5;
        samples[3] = -0.25;
        tap.send(&samples);
        assert_eq!(source.next(), Some(0.5));
        assert_eq!(source.next(), Some(-1.0));
        tap.control().set_level(50);
        assert_eq!(source.next(), Some(0.25));
        tap.control().set_level(0);
        assert_eq!(source.next(), Some(0.0));

        tap.enabled.store(false, Ordering::Relaxed);
        assert_eq!(source.next(), Some(0.0));
    }

    #[test]
    fn live_monitor_ends_when_recording_closes() {
        let (tap, mut source) = live_monitor(1, 44_100, true, 100);
        tap.control().close();
        assert_eq!(source.next(), None);
    }

    #[test]
    fn live_monitor_prefills_before_playing_input() {
        let (mut tap, mut source) = live_monitor(1, 1_000, true, 100);
        tap.send(&[0.125]);
        assert_eq!(source.next(), Some(0.0));

        tap.send(&vec![0.125; 99]);
        assert_eq!(source.next(), Some(0.5));
    }
}
