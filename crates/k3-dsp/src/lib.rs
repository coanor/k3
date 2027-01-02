//! Stereo vocal effects shared by live monitoring and offline rendering.
use std::{num::NonZeroU32, time::Duration};

mod live;
use live::Dynamics;
pub use live::{PreparedVoice, VocalSettings};

const COMB_DELAYS_MS: [f32; 4] = [29.7, 37.1, 41.1, 43.7];

pub type Stereo = [f32; 2];

/// Own one chain per stream. Construction allocates the delay lines up front.
#[derive(Default)]
pub struct VocalChain {
    engine: Option<StereoReverb>,
    dynamics: Option<Dynamics>,
    tuner: Option<Box<live::Tuner>>,
    tail_frames: usize,
}

impl VocalChain {
    fn room(rate: NonZeroU32, settings: EffectSettings) -> Self {
        Self {
            engine: Some(StereoReverb::new(settings, rate.get())),
            dynamics: None,
            tuner: None,
            tail_frames: milliseconds_to_frames(settings.tail_ms, rate.get()),
        }
    }

    #[must_use]
    pub fn studio(rate: NonZeroU32) -> Self {
        Self::room(
            rate,
            EffectSettings {
                dry: 0.92,
                wet: 0.16,
                feedback: 0.48,
                damping: 0.35,
                pre_delay_ms: 8.0,
                room_scale: 0.72,
                echo_ms: 70.0,
                echo_gain: 0.04,
                tail_ms: 300.0,
            },
        )
    }

    #[must_use]
    pub fn ktv(rate: NonZeroU32) -> Self {
        Self::room(
            rate,
            EffectSettings {
                dry: 0.88,
                wet: 0.28,
                feedback: 0.57,
                damping: 0.40,
                pre_delay_ms: 18.0,
                room_scale: 0.90,
                echo_ms: 110.0,
                echo_gain: 0.18,
                tail_ms: 650.0,
            },
        )
    }

    #[must_use]
    pub fn theater(rate: NonZeroU32) -> Self {
        Self::room(
            rate,
            EffectSettings {
                dry: 0.82,
                wet: 0.38,
                feedback: 0.68,
                damping: 0.50,
                pre_delay_ms: 28.0,
                room_scale: 1.25,
                echo_ms: 160.0,
                echo_gain: 0.10,
                tail_ms: 1_100.0,
            },
        )
    }

    #[must_use]
    pub fn church(rate: NonZeroU32) -> Self {
        Self::room(
            rate,
            EffectSettings {
                dry: 0.75,
                wet: 0.52,
                feedback: 0.82,
                damping: 0.58,
                pre_delay_ms: 45.0,
                room_scale: 1.55,
                echo_ms: 240.0,
                echo_gain: 0.08,
                tail_ms: 2_000.0,
            },
        )
    }

    #[must_use]
    pub fn live(rate: NonZeroU32) -> Self {
        Self {
            dynamics: Some(Dynamics::new(rate)),
            ..Self::studio(rate)
        }
    }

    #[must_use]
    pub fn custom(rate: NonZeroU32, settings: VocalSettings) -> Self {
        let voice = PreparedVoice::new(rate, settings);
        Self {
            tail_frames: voice.tail_frames(),
            tuner: Some(Box::new(live::Tuner::new(rate, voice))),
            ..Self::studio(rate)
        }
    }

    /// Accept the next prepared sound once the previous crossfade finishes.
    #[must_use]
    pub fn ready_to_retune(&self) -> bool {
        self.tuner.as_ref().is_some_and(|tuner| tuner.ready())
    }

    pub fn retune(&mut self, voice: PreparedVoice) {
        if let Some(tuner) = &mut self.tuner {
            self.tail_frames = voice.tail_frames();
            tuner.change(voice);
        }
    }

    /// Linear compressor gain for the last frame, excluding the gate, de-esser and limiter.
    #[must_use]
    pub fn compressor_gain(&self) -> f32 {
        match (&self.tuner, &self.dynamics) {
            (Some(tuner), _) => tuner.compressor_gain(),
            (_, Some(dynamics)) => dynamics.compressor_gain,
            _ => 1.0,
        }
    }

    /// No lookahead. Delay and reverb affect only the wet path.
    #[must_use]
    pub fn process(&mut self, mut input: Stereo) -> Stereo {
        if let Some(dynamics) = &mut self.dynamics {
            input = dynamics.process(input);
        }
        match (&mut self.engine, &mut self.tuner) {
            (Some(engine), Some(tuner)) => tuner.process(input, engine),
            (Some(engine), None) => [
                engine.left.process(input[0]),
                engine.right.process(input[1]),
            ],
            (None, _) => input,
        }
    }

    /// Discard all history without clearing sample buffers on the audio thread.
    pub fn reset(&mut self) {
        if let Some(tuner) = &mut self.tuner {
            tuner.reset();
        }
        if let Some(engine) = &mut self.engine {
            engine.left.reset();
            engine.right.reset();
        }
        if let Some(dynamics) = &mut self.dynamics {
            dynamics.reset();
        }
    }

    #[must_use]
    pub const fn tail_frames(&self) -> usize {
        self.tail_frames
    }
}

#[derive(Clone, Copy)]
struct EffectSettings {
    dry: f32,
    wet: f32,
    feedback: f32,
    damping: f32,
    pre_delay_ms: f32,
    room_scale: f32,
    echo_ms: f32,
    echo_gain: f32,
    tail_ms: f32,
}

struct StereoReverb {
    left: ReverbChannel,
    right: ReverbChannel,
}

impl StereoReverb {
    fn new(settings: EffectSettings, sample_rate: u32) -> Self {
        Self {
            left: ReverbChannel::new(settings, sample_rate, 0.0),
            right: ReverbChannel::new(settings, sample_rate, 1.3),
        }
    }
}

struct ReverbChannel {
    settings: EffectSettings,
    pre_delay: DelayLine,
    combs: Vec<CombFilter>,
    diffusers: [AllPassFilter; 2],
    echo: FeedbackDelay,
}

impl ReverbChannel {
    fn reset(&mut self) {
        self.pre_delay.valid = 0;
        self.echo.delay.valid = 0;
        for comb in &mut self.combs {
            comb.delay.valid = 0;
            comb.filtered = 0.0;
        }
        for diffuser in &mut self.diffusers {
            diffuser.delay.valid = 0;
        }
    }

    fn new(settings: EffectSettings, sample_rate: u32, stereo_spread_ms: f32) -> Self {
        let combs = COMB_DELAYS_MS
            .into_iter()
            .map(|delay_ms| {
                CombFilter::new(
                    milliseconds_to_frames(
                        delay_ms * settings.room_scale + stereo_spread_ms,
                        sample_rate,
                    ),
                    settings.feedback,
                    settings.damping,
                )
            })
            .collect();
        Self {
            settings,
            pre_delay: DelayLine::new(milliseconds_to_frames(
                settings.pre_delay_ms + stereo_spread_ms,
                sample_rate,
            )),
            combs,
            diffusers: [
                AllPassFilter::new(milliseconds_to_frames(5.0 + stereo_spread_ms, sample_rate)),
                AllPassFilter::new(milliseconds_to_frames(1.7 + stereo_spread_ms, sample_rate)),
            ],
            echo: FeedbackDelay::new(
                milliseconds_to_frames(settings.echo_ms + stereo_spread_ms, sample_rate),
                0.28,
            ),
        }
    }

    fn process(&mut self, input: f32) -> f32 {
        let [wet, echo] = self.returns(input);
        input * self.settings.dry + wet * self.settings.wet + echo * self.settings.echo_gain
    }

    fn returns(&mut self, input: f32) -> Stereo {
        let room_input = self.pre_delay.process(input);
        let mut wet = self
            .combs
            .iter_mut()
            .map(|comb| comb.process(room_input))
            .sum::<f32>()
            / 4.0;
        for diffuser in &mut self.diffusers {
            wet = diffuser.process(wet);
        }
        let echo = self.echo.process(input);
        [wet, echo]
    }
}

struct DelayLine {
    samples: Vec<f32>,
    valid: usize,
    cursor: usize,
}

impl DelayLine {
    fn new(frames: usize) -> Self {
        Self {
            samples: vec![0.0; frames.max(1)],
            cursor: 0,
            valid: 0,
        }
    }

    fn read(&self) -> f32 {
        if self.valid == self.samples.len() {
            self.samples[self.cursor]
        } else {
            0.0
        }
    }

    fn process(&mut self, input: f32) -> f32 {
        let output = self.read();
        self.valid = (self.valid + 1).min(self.samples.len());
        self.samples[self.cursor] = input;
        self.cursor = (self.cursor + 1) % self.samples.len();
        output
    }
}

struct CombFilter {
    delay: DelayLine,
    feedback: f32,
    damping: f32,
    filtered: f32,
}

impl CombFilter {
    fn new(frames: usize, feedback: f32, damping: f32) -> Self {
        Self {
            delay: DelayLine::new(frames),
            feedback,
            damping,
            filtered: 0.0,
        }
    }

    fn process(&mut self, input: f32) -> f32 {
        let delayed = self.delay.read();
        self.filtered = delayed * (1.0 - self.damping) + self.filtered * self.damping;
        self.delay.process(input + self.filtered * self.feedback);
        delayed
    }
}

struct AllPassFilter {
    delay: DelayLine,
}

impl AllPassFilter {
    fn new(frames: usize) -> Self {
        Self {
            delay: DelayLine::new(frames),
        }
    }

    fn process(&mut self, input: f32) -> f32 {
        let delayed = self.delay.read();
        let output = delayed - input;
        self.delay.process(input + delayed * 0.5);
        output
    }
}

struct FeedbackDelay {
    delay: DelayLine,
    feedback: f32,
}

impl FeedbackDelay {
    fn new(frames: usize, feedback: f32) -> Self {
        Self {
            delay: DelayLine::new(frames),
            feedback,
        }
    }

    fn process(&mut self, input: f32) -> f32 {
        let delayed = self.delay.read();
        self.delay.process(input + delayed * self.feedback);
        delayed
    }
}

fn milliseconds_to_frames(milliseconds: f32, sample_rate: u32) -> usize {
    let duration = Duration::from_secs_f32(milliseconds / 1_000.0);
    let frames = duration.as_nanos().saturating_mul(u128::from(sample_rate)) / 1_000_000_000;
    usize::try_from(frames).unwrap_or(usize::MAX).max(1)
}
