use super::{Biquad, Dynamics, Envelope, NonZeroU32, Stereo};
use crate::StereoReverb;

/// A take stores these values by value, independent of named presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct VocalSettings {
    pub input_db: i8,
    pub gate_db: i8,
    pub warmth_db: i8,
    pub clarity_db: i8,
    pub clarity_hz: u16,
    pub clarity_q_tenths: u8,
    pub compression: u8,
    pub de_ess: u8,
    pub reverb: u8,
    pub delay: u8,
    pub ceiling_db: i8,
    pub bypass: bool,
}

impl Default for VocalSettings {
    fn default() -> Self {
        Self {
            input_db: 0,
            gate_db: -60,
            warmth_db: 0,
            clarity_db: 2,
            clarity_hz: 3000,
            clarity_q_tenths: 10,
            compression: 50,
            de_ess: 50,
            reverb: 16,
            delay: 4,
            ceiling_db: -1,
            bypass: false,
        }
    }
}

impl VocalSettings {
    #[must_use]
    pub fn bounded(self) -> Self {
        Self {
            input_db: self.input_db.clamp(-12, 12),
            gate_db: self.gate_db.clamp(-80, -24),
            warmth_db: self.warmth_db.clamp(-9, 9),
            clarity_db: self.clarity_db.clamp(-9, 9),
            clarity_hz: self.clarity_hz.clamp(1000, 8000),
            clarity_q_tenths: self.clarity_q_tenths.clamp(5, 30),
            compression: self.compression.min(100),
            de_ess: self.de_ess.min(100),
            reverb: self.reverb.min(100),
            delay: self.delay.min(100),
            ceiling_db: self.ceiling_db.clamp(-12, 0),
            bypass: self.bypass,
        }
    }
}

/// All coefficients are calculated on the control thread at the stream rate.
#[derive(Clone, Copy)]
pub struct PreparedVoice {
    dynamics: Dynamics,
    warmth: Biquad,
    gate: Envelope,
    threshold: f32,
    gain: f32,
    wet: f32,
    echo: f32,
    ceiling: f32,
    limiter: Envelope,
    bypass: bool,
    tail: usize,
}

impl PreparedVoice {
    #[must_use]
    pub fn new(rate: NonZeroU32, settings: VocalSettings) -> Self {
        let p = settings.bounded();
        #[allow(clippy::cast_precision_loss)]
        let hz = rate.get() as f32;
        let db = |value: i8| 10_f32.powf(f32::from(value) / 20.0);
        let mut dynamics = Dynamics::new(rate);
        dynamics.presence = Biquad::peak(
            hz,
            f32::from(p.clarity_hz),
            f32::from(p.clarity_q_tenths) / 10.0,
            f32::from(p.clarity_db),
        );
        // From unity through 3:1 at halfway to 5:1 at full compression.
        let ratio = 1.0 + 0.04 * f32::from(p.compression);
        dynamics.compression = 1.0 - 1.0 / ratio;
        dynamics.de_ess_limit = 0.5_f32.powf(f32::from(p.de_ess) / 50.0);
        Self {
            dynamics,
            warmth: Biquad::peak(hz, 220.0, 0.8, f32::from(p.warmth_db)),
            gate: Envelope::new(hz, 0.001, 0.120),
            threshold: if p.gate_db == -80 { 0.0 } else { db(p.gate_db) },
            gain: db(p.input_db),
            wet: f32::from(p.reverb) / 100.0,
            echo: f32::from(p.delay) / 100.0,
            ceiling: db(p.ceiling_db),
            limiter: Envelope::new(hz, 0.0, 0.080),
            bypass: p.bypass,
            tail: if p.bypass || (p.reverb == 0 && p.delay == 0) {
                0
            } else {
                // Ten repeats of the Studio echo decay below -100 dB.
                crate::milliseconds_to_frames(750.0, rate.get())
            },
        }
    }

    pub(crate) fn tail_frames(&self) -> usize {
        self.tail
    }

    fn reset(&mut self) {
        self.dynamics.reset();
        self.warmth.reset();
        self.gate.peak = 0.0;
        self.limiter.peak = 0.0;
    }

    fn voice(&mut self, input: Stereo) -> Stereo {
        let gained = input.map(|x| x * self.gain);
        let level = self.gate.follow(gained);
        // A linked 2:1 downward expander keeps breaths and avoids a hard cut.
        let expansion = if level < self.threshold {
            level / self.threshold
        } else {
            1.0
        };
        self.dynamics
            .process(self.warmth.process(gained.map(|x| x * expansion)))
    }

    fn output(&mut self, dry: Stereo, voice: Stereo, returns: [Stereo; 2]) -> Stereo {
        if self.bypass {
            return dry;
        }
        let mixed = std::array::from_fn(|i| {
            let [wet, echo] = returns[i];
            voice[i] * (1.0 - self.wet * 0.5) + wet * self.wet + echo * self.echo
        });
        let peak = self.limiter.follow(mixed);
        let gain = self.ceiling / peak.max(self.ceiling);
        mixed.map(|x| x * gain)
    }
}

/// Crossfade the two filter paths for 10 ms while sharing the room history.
pub(crate) struct Tuner {
    current: PreparedVoice,
    previous: Option<PreparedVoice>,
    blend: f32,
    step: f32,
}

impl Tuner {
    pub(crate) fn compressor_gain(&self) -> f32 {
        if self.current.bypass {
            1.0
        } else {
            self.current.dynamics.compressor_gain
        }
    }

    pub(crate) fn new(rate: NonZeroU32, current: PreparedVoice) -> Self {
        let frames = u16::try_from(rate.get() / 100).unwrap_or(u16::MAX).max(1);
        Self {
            current,
            previous: None,
            blend: 1.0,
            step: 1.0 / f32::from(frames),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.current.reset();
        self.previous = None;
    }

    pub(crate) fn ready(&self) -> bool {
        self.previous.is_none()
    }

    pub(crate) fn change(&mut self, mut next: PreparedVoice) {
        next.gate.peak = self.current.gate.peak;
        next.limiter.peak = self.current.limiter.peak;
        next.dynamics.compressor.peak = self.current.dynamics.compressor.peak;
        next.dynamics.de_esser.peak = self.current.dynamics.de_esser.peak;
        self.previous = Some(std::mem::replace(&mut self.current, next));
        self.blend = 0.0;
    }

    pub(crate) fn process(&mut self, input: Stereo, room: &mut StereoReverb) -> Stereo {
        let voice = self.current.voice(input);
        let mut send = |[l, r]: Stereo| [room.left.returns(l), room.right.returns(r)];
        let Some(previous) = &mut self.previous else {
            return self.current.output(input, voice, send(voice));
        };
        self.blend = (self.blend + self.step).min(1.0);
        let fade =
            |a: Stereo, b: Stereo| std::array::from_fn(|i| a[i] + (b[i] - a[i]) * self.blend);
        let old = previous.voice(input);
        let returns = send(fade(old, voice));
        let result = fade(
            previous.output(input, old, returns),
            self.current.output(input, voice, returns),
        );
        if self.blend >= 1.0 {
            self.previous = None;
        }
        result
    }
}
