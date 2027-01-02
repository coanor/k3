//! A duplex callback owns the monitor directly. Independent devices pass
//! complete frames to a Rodio source that owns the same processor.
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering::Relaxed},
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
        let routed = match self.input {
            MonitorInput::Stereo => input,
            MonitorInput::Left => [input[0]; 2],
            MonitorInput::Right => [input[1]; 2],
        };
        self.chain
            .process(routed.map(|x| if x.is_finite() { x } else { 0.0 }))
            .map(|sample| (sample * self.gain).clamp(-1.0, 1.0))
    }

    #[cfg(any(windows, target_os = "linux", test))]
    pub(crate) fn mix(&mut self, backing: Stereo, input: Stereo) -> Stereo {
        self.sync();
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
        if generation.is_multiple_of(2) {
            return;
        }
        let mut frames = samples.chunks_exact(self.channels);
        while let Some(frame) = frames.next() {
            let stereo = [frame[0], frame[self.channels.min(2) - 1]].map(f32::from_sample);
            if self.producer.push((generation, stereo)).is_err() {
                self.control.0.dropped.fetch_add(1 + frames.len(), Relaxed);
                break;
            }
        }
    }
}

pub(crate) struct LiveMonitorSource {
    consumer: rtrb::Consumer<(usize, Stereo)>,
    monitor: Monitor,
    prefill: usize,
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
        channels: usize::from(channels.max(1)),
        control: monitor.control.clone(),
    };
    (
        tap,
        LiveMonitorSource {
            consumer,
            monitor,
            prefill,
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
