//! A duplex callback owns the monitor directly. Independent devices pass
//! complete frames to a Rodio source that owns the same processor.
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicUsize, Ordering::Relaxed},
    },
    time::Duration,
};

use k3_core::VocalEffectPreset;
use k3_dsp::{PreparedVoice, Stereo, VocalChain, VocalSettings};
use rodio::{ChannelCount, SampleRate, Source};

const MONITOR_BUFFER_MS: usize = 250;
const MAX_MONITOR_PERCENT: u16 = 400;

/// Selects which side of a stereo interface to hear. Mono devices supply
/// the same sample on both sides. Recording always retains every channel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorInput {
    #[default]
    Stereo,
    Left,
    Right,
}

impl MonitorInput {
    fn route(self, input: Stereo) -> Stereo {
        match self {
            Self::Stereo => input,
            Self::Left => [input[0]; 2],
            Self::Right => [input[1]; 2],
        }
        .map(|x| if x.is_finite() { x } else { 0.0 })
    }
}

/// Peaks since the last meter read. Counters cover the entire stream.
#[derive(Clone, Copy, Debug, Default)]
pub struct VocalMeter {
    pub input_peak: f32,
    pub compression_db: f32,
    pub capture_frames_lost: u64,
    pub monitor_frames_lost: usize,
    pub monitor_underruns: usize,
}

/// Positive finite floats sort by their unsigned bits. Avoid a contended
/// read-modify-write on frames below the most recent peak.
#[derive(Default)]
struct Peak(AtomicU32);

impl Peak {
    fn observe(&self, amplitude: f32) {
        let bits = amplitude.to_bits();
        if bits > self.0.load(Relaxed) {
            self.0.fetch_max(bits, Relaxed);
        }
    }

    fn take(&self) -> f32 {
        f32::from_bits(self.0.swap(0, Relaxed))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MonitorConfig {
    pub enabled: bool,
    pub level: u16,
    pub preset: VocalEffectPreset,
    pub input: MonitorInput,
}

impl MonitorConfig {
    #[must_use]
    pub const fn dry(enabled: bool) -> Self {
        Self {
            enabled,
            level: MAX_MONITOR_PERCENT,
            preset: VocalEffectPreset::Clean,
            input: MonitorInput::Stereo,
        }
    }
}

struct Controls {
    input_peak: Peak,
    reduction: Peak,
    packet_frames: AtomicUsize,
    // Only control-side writers share this lock. The callback owns the reader.
    tuning: Option<(SampleRate, Mutex<triple_buffer::Input<PreparedVoice>>)>,
    // Odd generations are enabled. A fast off/on must also discard old audio.
    generation: AtomicUsize,
    closed: AtomicBool,
    percent: AtomicU16,
    dropped: AtomicUsize,
    underruns: AtomicUsize,
}

#[derive(Clone)]
pub struct MonitorControl(Arc<Controls>);

impl MonitorControl {
    #[must_use]
    pub fn take_meter(&self) -> VocalMeter {
        let gain = 1.0 - self.0.reduction.take();
        VocalMeter {
            input_peak: self.0.input_peak.take(),
            compression_db: -20.0 * gain.max(1e-6).log10(),
            capture_frames_lost: 0,
            monitor_frames_lost: self.dropped_frames(),
            monitor_underruns: self.underruns(),
        }
    }

    pub(crate) fn tune(&self, settings: VocalSettings) {
        if let Some((rate, writer)) = &self.0.tuning
            && let Ok(mut writer) = writer.lock()
        {
            writer.write(PreparedVoice::new(*rate, settings));
        }
    }

    pub fn set_level(&self, percent: u16) {
        self.0
            .percent
            .store(percent.min(MAX_MONITOR_PERCENT), Relaxed);
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.0.generation.update(Relaxed, Relaxed, |n| {
            if n % 2 == usize::from(enabled) {
                n
            } else {
                n.wrapping_add(1)
            }
        });
    }

    pub fn close(&self) {
        self.set_enabled(false);
        self.0.closed.store(true, Relaxed);
    }

    fn gain(&self) -> f32 {
        f32::from(self.0.percent.load(Relaxed)) / 100.0
    }

    #[must_use]
    pub fn dropped_frames(&self) -> usize {
        self.0.dropped.load(Relaxed)
    }

    #[must_use]
    pub fn underruns(&self) -> usize {
        self.0.underruns.load(Relaxed)
    }
}

pub(crate) struct Monitor {
    tuning: Option<triple_buffer::Output<PreparedVoice>>,
    pub(crate) control: MonitorControl,
    generation: usize,
    rate: SampleRate,
    chain: VocalChain,
    input: MonitorInput,
    gain: f32,
    step: f32,
}

impl Monitor {
    pub(crate) fn new(config: MonitorConfig, rate: SampleRate) -> Self {
        let generation = usize::from(config.enabled);
        let (writer, tuning) = match config.preset {
            VocalEffectPreset::Custom(settings) => {
                let (tx, rx) = triple_buffer::triple_buffer(&PreparedVoice::new(rate, settings));
                (Some((rate, Mutex::new(tx))), Some(rx))
            }
            _ => (None, None),
        };
        let control = MonitorControl(Arc::new(Controls {
            input_peak: Peak::default(),
            reduction: Peak::default(),
            packet_frames: AtomicUsize::new(0),
            tuning: writer,
            generation: AtomicUsize::new(generation),
            closed: AtomicBool::new(false),
            percent: AtomicU16::new(config.level.min(MAX_MONITOR_PERCENT)),
            dropped: AtomicUsize::new(0),
            underruns: AtomicUsize::new(0),
        }));
        // Slew by one unit of linear gain per 5 ms.
        let ramp = u16::try_from(rate.get() / 200).unwrap_or(u16::MAX).max(1);
        Self {
            tuning,
            gain: control.gain(),
            generation,
            control,
            rate,
            chain: crate::effects::prepare(config.preset, rate),
            input: config.input,
            step: 1.0 / f32::from(ramp),
        }
    }

    fn sync(&mut self) -> bool {
        let generation = self.control.0.generation.load(Relaxed);
        if self.generation == generation {
            return false;
        }
        self.generation = generation;
        self.chain.reset();
        self.gain = 0.0;
        true
    }

    fn process(&mut self, input: Stereo) -> Stereo {
        if let Some(reader) = &mut self.tuning
            && self.chain.ready_to_retune()
            && reader.update()
        {
            self.chain.retune(*reader.output_buffer());
        }
        let target = self.control.gain();
        self.gain += (target - self.gain).clamp(-self.step, self.step);
        let voice = self.chain.process(input);
        self.control
            .0
            .reduction
            .observe(1.0 - self.chain.compressor_gain());
        voice.map(|sample| (sample * self.gain).clamp(-1.0, 1.0))
    }

    #[cfg(any(windows, target_os = "linux", test))]
    pub(crate) fn mix(&mut self, backing: Stereo, input: Stereo) -> Stereo {
        self.sync();
        let input = self.input.route(input);
        self.control
            .0
            .input_peak
            .observe(input[0].abs().max(input[1].abs()));
        if self.generation.is_multiple_of(2) {
            return backing;
        }
        let [l, r] = self.process(input);
        [
            (backing[0] + l).clamp(-1.0, 1.0),
            (backing[1] + r).clamp(-1.0, 1.0),
        ]
    }
}

/// Capture-side handle. The dry writer keeps all original input channels.
pub struct MonitorTap {
    producer: rtrb::Producer<(usize, Stereo)>,
    input: MonitorInput,
    channels: usize,
    control: MonitorControl,
}

impl MonitorTap {
    pub fn send(&mut self, samples: &[f32]) {
        self.send_typed(samples);
    }

    pub(crate) fn send_typed<T: Copy>(&mut self, samples: &[T])
    where
        f32: rodio::cpal::FromSample<T>,
    {
        use rodio::cpal::Sample;
        let generation = self.control.0.generation.load(Relaxed);
        let mut peak = 0.0_f32;
        let mut frames = samples.chunks_exact(self.channels).map(|frame| {
            let pair = [frame[0], frame[self.channels.min(2) - 1]].map(f32::from_sample);
            let routed = self.input.route(pair);
            peak = peak.max(routed[0].abs()).max(routed[1].abs());
            (generation, routed)
        });
        if !generation.is_multiple_of(2) && frames.len() > 0 {
            self.control.0.packet_frames.store(frames.len(), Relaxed);
            // Publish one contiguous batch per callback, including at ring wrap.
            let count = frames.len().min(self.producer.slots());
            if let Ok(chunk) = self.producer.write_chunk_uninit(count) {
                chunk.fill_from_iter(&mut frames);
            }
            if frames.len() > 0 {
                self.control.0.dropped.fetch_add(frames.len(), Relaxed);
            }
        }
        // Keep capture metering independent of playback, mute and queue capacity.
        frames.for_each(drop);
        self.control.0.input_peak.observe(peak);
    }
}

pub(crate) struct LiveMonitorSource {
    consumer: rtrb::Consumer<(usize, Stereo)>,
    monitor: Monitor,
    prefill: usize,
    initial_prefill: usize,
    started: bool,
    right: Option<f32>,
    dropped: usize,
}

pub(crate) fn queued(
    channels: u16,
    monitor: Monitor,
    prefill_ms: usize,
) -> (MonitorTap, LiveMonitorSource) {
    let rate = monitor.rate.get() as usize;
    let capacity = (rate * MONITOR_BUFFER_MS / 1000).max(1);
    let prefill = (rate * prefill_ms.min(MONITOR_BUFFER_MS) / 1000).clamp(1, capacity);
    let (producer, consumer) = rtrb::RingBuffer::new(capacity);
    let tap = MonitorTap {
        producer,
        input: monitor.input,
        channels: usize::from(channels.max(1)),
        control: monitor.control.clone(),
    };
    (
        tap,
        LiveMonitorSource {
            consumer,
            monitor,
            prefill,
            initial_prefill: prefill,
            started: false,
            right: None,
            dropped: 0,
        },
    )
}

impl LiveMonitorSource {
    fn frame(&mut self) -> Stereo {
        if self.monitor.sync() {
            self.started = false;
            self.prefill = self.initial_prefill;
        }
        let generation = self.monitor.generation;
        let dropped = self.monitor.control.dropped_frames();
        if dropped != self.dropped {
            self.dropped = dropped;
            self.started = false;
            self.monitor.chain.reset();
            // A full queue contains old audio. Bound recovery to one snapshot.
            let skip = self.consumer.slots().saturating_sub(self.prefill);
            if let Ok(chunk) = self.consumer.read_chunk(skip) {
                chunk.commit_all();
            }
        }
        if !self.started {
            // Skip only frames from before a mute, including a racing producer.
            for _ in 0..self.consumer.slots() {
                if self.consumer.peek().is_ok_and(|s| s.0 == generation) {
                    break;
                }
                let _ = self.consumer.pop();
            }
            if generation.is_multiple_of(2) || self.consumer.slots() < self.prefill {
                return [0.0; 2];
            }
            self.started = true;
        }
        match self.consumer.pop() {
            Ok((epoch, frame)) if epoch == generation => self.monitor.process(frame),
            Ok(_) => {
                self.started = false;
                [0.0; 2]
            }
            Err(_) => {
                self.monitor.control.0.underruns.fetch_add(1, Relaxed);
                // Allow one more packet of jitter on each retry, even for
                // short packets. Never lower an explicit larger prefill.
                let packet = self.monitor.control.0.packet_frames.load(Relaxed);
                let limit = self
                    .initial_prefill
                    .max(self.monitor.rate.get() as usize / 50);
                self.prefill = self.prefill.max(packet).saturating_add(packet).min(limit);
                self.monitor.chain.reset();
                self.started = false;
                [0.0; 2]
            }
        }
    }
}

impl Iterator for LiveMonitorSource {
    type Item = f32;
    fn next(&mut self) -> Option<Self::Item> {
        if let Some(right) = self.right.take() {
            return Some(right);
        }
        if self.monitor.control.0.closed.load(Relaxed) {
            return None;
        }
        let [left, right] = self.frame();
        self.right = Some(right);
        Some(left)
    }
}

impl Source for LiveMonitorSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        ChannelCount::new(2).unwrap()
    }
    fn sample_rate(&self) -> SampleRate {
        self.monitor.rate
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(preset: VocalEffectPreset, input: MonitorInput) -> Monitor {
        Monitor::new(
            MonitorConfig {
                enabled: true,
                level: 100,
                preset,
                input,
            },
            SampleRate::new(48_000).unwrap(),
        )
    }

    fn frame(source: &mut LiveMonitorSource) -> Stereo {
        [source.next().unwrap(), source.next().unwrap()]
    }

    #[test]
    fn raw_input_meter_follows_the_route_even_with_monitoring_off() {
        let mut direct = monitor(VocalEffectPreset::Live, MonitorInput::Right);
        direct.control.set_enabled(false);
        assert_eq!(direct.mix([0.25; 2], [1.0, -0.125]), [0.25; 2]);
        let reading = direct.control.take_meter();
        assert_eq!(reading.input_peak.to_bits(), 0.125_f32.to_bits());
        assert!(reading.compression_db.abs() < f32::EPSILON);
        assert_eq!(direct.control.take_meter().input_peak.to_bits(), 0);

        let (mut tap, mut source) = queued(4, direct, 0);
        tap.send_typed(&[0i16, 32767, 0, 0, 0, 1, 0, 0]);
        assert!(tap.control.take_meter().input_peak >= 32767.0 / 32768.0);
        tap.send(&[1.0, f32::NAN, 1.0, 1.0]);
        assert_eq!(tap.control.take_meter().input_peak.to_bits(), 0);
        assert_eq!(frame(&mut source), [0.0; 2]);
        assert_eq!(tap.control.underruns(), 0);
    }

    #[test]
    fn compressor_readout_excludes_volume_and_bypass() {
        for preset in [
            VocalEffectPreset::Live,
            VocalEffectPreset::Clean,
            VocalEffectPreset::Custom(VocalSettings::default()),
            VocalEffectPreset::Custom(VocalSettings {
                bypass: true,
                ..VocalSettings::default()
            }),
        ] {
            let mut mic = monitor(preset, MonitorInput::Stereo);
            mic.control.set_level(0);
            for n in 0..4800 {
                let input = if n % 100 < 50 { 0.75 } else { -0.75 };
                let _ = mic.mix([0.0; 2], [input; 2]);
            }
            let reading = mic.control.take_meter();
            assert_eq!(reading.input_peak.to_bits(), 0.75_f32.to_bits());
            if matches!(
                preset,
                VocalEffectPreset::Live
                    | VocalEffectPreset::Custom(VocalSettings { bypass: false, .. })
            ) {
                assert!((8.0..13.0).contains(&reading.compression_db));
            } else {
                assert!(reading.compression_db.abs() < f32::EPSILON);
            }
            assert!(mic.control.take_meter().compression_db.abs() < f32::EPSILON);
        }
    }

    #[test]
    fn queued_starvation_adds_headroom_until_the_next_unmute() {
        let mic = monitor(VocalEffectPreset::Clean, MonitorInput::Stereo);
        let (mut tap, mut source) = queued(1, mic, 1);
        tap.send(&[0.25; 64]);
        for _ in 0..64 {
            assert_eq!(frame(&mut source), [0.25; 2]);
        }
        assert_eq!(frame(&mut source), [0.0; 2]);
        tap.send(&[0.5; 64]);
        assert_eq!(frame(&mut source), [0.0; 2]);
        tap.send(&[0.125; 64]);
        assert_eq!(frame(&mut source), [0.5; 2]);
        assert_eq!(tap.control.take_meter().monitor_underruns, 1);
        tap.control.set_enabled(false);
        tap.control.set_enabled(true);
        tap.send(&[0.375; 64]);
        assert!(frame(&mut source)[0] > 0.0);
    }

    #[test]
    fn short_packets_increase_the_reserve_only_up_to_twenty_ms() {
        let mic = monitor(VocalEffectPreset::Clean, MonitorInput::Stereo);
        let (mut tap, mut source) = queued(1, mic, 5);
        // At 48 kHz the initial 5 ms needs four 64-frame packets.
        // After each gap, wait one more packet up to 20 ms (15 packets).
        for packets in (4..=15).chain([15, 15]) {
            for _ in 1..packets {
                tap.send(&[0.25; 64]);
                assert_eq!(frame(&mut source), [0.0; 2]);
            }
            tap.send(&[0.25; 64]);
            for _ in 0..packets * 64 {
                assert_eq!(frame(&mut source), [0.25; 2]);
            }
            assert_eq!(frame(&mut source), [0.0; 2]);
        }
    }

    #[test]
    fn rapid_tuning_reaches_the_latest_setting_and_bypass_returns_dry_audio() {
        let initial = VocalSettings {
            bypass: true,
            ..VocalSettings::default()
        };
        let mut voice = monitor(VocalEffectPreset::Custom(initial), MonitorInput::Stereo);
        let input = [0.4, -0.2];
        let dry = voice.mix([0.0; 2], input);
        voice.control.tune(VocalSettings::default());
        let first = voice.mix([0.0; 2], input);
        assert!((first[0] - dry[0]).abs() < 0.01);
        for _ in 0..600 {
            let _ = voice.mix([0.0; 2], input);
        }
        assert!(voice.mix([0.0; 2], input)[0].abs() < 0.05);
        for reverb in 0..=100 {
            voice.control.tune(VocalSettings {
                reverb,
                ..VocalSettings::default()
            });
            let _ = voice.mix([0.0; 2], input);
        }
        voice.control.tune(initial);
        for _ in 0..1000 {
            let _ = voice.mix([0.0; 2], input);
        }
        assert_eq!(voice.mix([0.0; 2], input), dry);
    }

    #[test]
    fn duplex_adds_the_current_input_once_and_leaves_backing_on_mute() {
        let mut voice = monitor(VocalEffectPreset::Clean, MonitorInput::Right);
        let backing = [0.25, -0.5];
        let input = [-0.5, 0.125];
        assert_eq!(voice.mix(backing, input), [0.375, -0.375]);
        voice.control.set_enabled(false);
        assert_eq!(voice.mix(backing, input), backing);
        voice.control.set_enabled(true);
        for _ in 0..250 {
            let _ = voice.mix(backing, input);
        }
        assert_eq!(voice.mix(backing, input), [0.375, -0.375]);
    }

    #[test]
    fn live_uses_the_device_rate_and_centers_a_single_mic_for_any_saved_route() {
        for hz in [16_000, 44_100, 48_000, 96_000] {
            let rate = SampleRate::new(hz).unwrap();
            for input in [
                MonitorInput::Left,
                MonitorInput::Right,
                MonitorInput::Stereo,
            ] {
                let voice = Monitor::new(
                    MonitorConfig {
                        enabled: true,
                        level: 100,
                        preset: VocalEffectPreset::Live,
                        input,
                    },
                    rate,
                );
                let (mut tap, mut source) = queued(1, voice, 0);
                let mut reference = VocalChain::live(rate);
                assert_eq!(source.sample_rate(), rate);
                tap.send_typed(&[8192_i16, 0, -8192]);
                for sample in [0.25, 0.0, -0.25] {
                    assert_eq!(frame(&mut source), reference.process([sample; 2]));
                }
            }
        }
    }

    #[test]
    fn multichannel_streams_keep_the_first_pair_in_frame_order() {
        let voice = monitor(VocalEffectPreset::Clean, MonitorInput::Stereo);
        let (mut tap, mut source) = queued(4, voice, 0);
        tap.send(&[0.5, 0.25, 1.0, -1.0, -0.5, -0.25, -1.0, 1.0]);
        assert_eq!(frame(&mut source), [0.5, 0.25]);
        assert_eq!(frame(&mut source), [-0.5, -0.25]);
    }

    #[test]
    fn live_monitor_can_be_toggled_and_applies_monitor_gain() {
        let voice = monitor(VocalEffectPreset::Clean, MonitorInput::Stereo);
        let control = voice.control.clone();
        let (mut tap, mut source) = queued(1, voice, 0);
        tap.send(&[0.5; 500]);
        assert_eq!(source.next(), Some(0.5));
        control.set_level(50);
        assert_eq!(source.next(), Some(0.5));
        let [l, r] = frame(&mut source);
        assert!(l > 0.25 && l < 0.5);
        assert_eq!(l.to_bits(), r.to_bits());
        for _ in 0..125 {
            frame(&mut source);
        }
        assert_eq!(frame(&mut source), [0.25; 2]);
        control.set_enabled(false);
        tap.send(&[0.8; 5]);
        assert_eq!(frame(&mut source), [0.0; 2]);
        control.set_enabled(true);
        tap.send(&[0.0; 10]);
        assert_eq!(frame(&mut source), [0.0; 2]);
    }

    #[test]
    fn live_monitor_ends_when_recording_closes() {
        let voice = monitor(VocalEffectPreset::Studio, MonitorInput::Stereo);
        let control = voice.control.clone();
        let (mut tap, mut source) = queued(2, voice, 0);
        tap.send(&[0.25, -0.25]);
        control.close();
        assert_eq!(source.next(), None);
    }

    #[test]
    fn live_monitor_prefills_before_playing_input() {
        let voice = monitor(VocalEffectPreset::Clean, MonitorInput::Stereo);
        let control = voice.control.clone();
        let (mut tap, mut source) = queued(1, voice, 1);
        tap.send(&[0.125; 47]);
        assert_eq!(frame(&mut source), [0.0; 2]);
        tap.send(&[0.5]);
        for _ in 0..47 {
            assert_eq!(frame(&mut source), [0.125; 2]);
        }
        assert_eq!(frame(&mut source), [0.5; 2]);
        assert_eq!(frame(&mut source), [0.0; 2]);
        assert_eq!(control.underruns(), 1);
        tap.send(&[0.125; 47]);
        assert_eq!(frame(&mut source), [0.0; 2]);
    }

    #[test]
    fn overflow_and_fast_mute_never_replay_old_voices_or_split_frames() {
        let voice = monitor(VocalEffectPreset::Ktv, MonitorInput::Stereo);
        let control = voice.control.clone();
        let (mut tap, mut source) = queued(2, voice, 0);
        tap.send(&[0.25, -0.125].repeat(12_010));
        assert_eq!(control.dropped_frames(), 10);
        assert_eq!(frame(&mut source), [0.22, -0.11]);
        tap.send(&[0.25, -0.125].repeat(300));
        control.set_enabled(false);
        control.set_enabled(true);
        for _ in 0..120 {
            tap.send(&[0.0; 128]);
            for _ in 0..64 {
                assert_eq!(frame(&mut source), [0.0; 2]);
            }
        }
    }

    #[test]
    fn both_transports_match_the_offline_voice_including_the_tail() {
        let mut direct = monitor(VocalEffectPreset::Live, MonitorInput::Left);
        let (mut tap, mut source) =
            queued(2, monitor(VocalEffectPreset::Live, MonitorInput::Left), 0);
        let mut offline = VocalChain::live(SampleRate::new(48_000).unwrap());
        for i in 0..=offline.tail_frames() {
            let x = if i == 0 { 0.25 } else { 0.0 };
            let raw = [x, -0.5];
            tap.send(&raw);
            let expected = offline.process([x, x]);
            assert_eq!(frame(&mut source), expected);
            assert_eq!(direct.mix([0.0; 2], raw), expected);
        }
    }
}
