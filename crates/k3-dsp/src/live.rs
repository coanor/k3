use std::{
    f32::consts::{FRAC_1_SQRT_2, TAU},
    num::NonZeroU32,
};

use crate::Stereo;

mod custom;
pub(super) use custom::Tuner;
pub use custom::{PreparedVoice, VocalSettings};

/// A linked detector applies the same gain to both channels so a loud
/// consonant on one microphone cannot move the stereo image.
#[derive(Clone, Copy)]
pub(super) struct Dynamics {
    rumble: Biquad,
    presence: Biquad,
    sibilance: Biquad,
    compressor: Envelope,
    de_esser: Envelope,
    compression: f32,
    pub(super) compressor_gain: f32,
    de_ess_limit: f32,
}

impl Dynamics {
    pub(super) fn new(rate: NonZeroU32) -> Self {
        #[allow(clippy::cast_precision_loss)]
        let hz = rate.get() as f32;
        Self {
            rumble: Biquad::high_pass(80.0, hz),
            presence: Biquad::peak(hz, 3000.0, 1.0, 2.0),
            sibilance: Biquad::high_pass(5_500.0, hz),
            compressor: Envelope::new(hz, 0.008, 0.120),
            de_esser: Envelope::new(hz, 0.001, 0.060),
            compression: 2.0 / 3.0,
            compressor_gain: 1.0,
            de_ess_limit: 0.5,
        }
    }

    pub(super) fn reset(&mut self) {
        self.rumble.reset();
        self.presence.reset();
        self.sibilance.reset();
        self.compressor.peak = 0.0;
        self.compressor_gain = 1.0;
        self.de_esser.peak = 0.0;
    }

    pub(super) fn process(&mut self, input: Stereo) -> Stereo {
        let voice = self.presence.process(self.rumble.process(input));
        let high = self.sibilance.process(voice);
        // Live defaults to 3:1 above -18 dBFS and up to 6 dB of de-essing.
        let level = self.compressor.follow(voice);
        let gain = if level > 0.126 {
            (0.126 / level).powf(self.compression)
        } else {
            1.0
        };
        self.compressor_gain = gain;
        let hiss = self.de_esser.follow(high);
        let de_ess = (0.1 / hiss.max(0.1)).max(self.de_ess_limit);
        voice.map(|x| x * gain * de_ess)
    }
}

#[derive(Clone, Copy)]
struct Envelope {
    attack: f32,
    release: f32,
    peak: f32,
}

impl Envelope {
    fn new(rate: f32, attack: f32, release: f32) -> Self {
        let step = |seconds: f32| {
            if seconds == 0.0 {
                1.0
            } else {
                1.0 - (-1.0 / (rate * seconds)).exp()
            }
        };
        Self {
            attack: step(attack),
            release: step(release),
            peak: 0.0,
        }
    }

    fn follow(&mut self, [l, r]: Stereo) -> f32 {
        let input = l.abs().max(r.abs());
        let step = if input > self.peak {
            self.attack
        } else {
            self.release
        };
        self.peak += step * (input - self.peak);
        if self.peak < 1e-20 {
            self.peak = 0.0;
        }
        self.peak
    }
}

// Transposed direct form II. Normalize the coefficients once at stream setup.
#[derive(Clone, Copy)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z1: Stereo,
    z2: Stereo,
}

impl Biquad {
    fn new(b: [f32; 3], [a0, a1, a2]: [f32; 3]) -> Self {
        Self {
            b: b.map(|v| v / a0),
            a: [a1 / a0, a2 / a0],
            z1: [0.0; 2],
            z2: [0.0; 2],
        }
    }

    fn high_pass(freq: f32, rate: f32) -> Self {
        let (sin, cos) = (TAU * (freq / rate).min(0.45)).sin_cos();
        let alpha = sin * FRAC_1_SQRT_2;
        let b = 1.0_f32.midpoint(cos);
        Self::new([b, -2.0 * b, b], [1.0 + alpha, -2.0 * cos, 1.0 - alpha])
    }

    fn peak(rate: f32, frequency: f32, q: f32, db: f32) -> Self {
        let (sin, cos) = (TAU * (frequency / rate).min(0.45)).sin_cos();
        let alpha = sin / (2.0 * q);
        let gain = 10_f32.powf(db / 40.0);
        Self::new(
            [1.0 + alpha * gain, -2.0 * cos, 1.0 - alpha * gain],
            [1.0 + alpha / gain, -2.0 * cos, 1.0 - alpha / gain],
        )
    }

    fn reset(&mut self) {
        self.z1 = [0.0; 2];
        self.z2 = [0.0; 2];
    }

    fn process(&mut self, mut frame: Stereo) -> Stereo {
        let [b0, b1, b2] = self.b;
        let [a1, a2] = self.a;
        for (i, x) in frame.iter_mut().enumerate() {
            let y = *x * b0 + self.z1[i];
            self.z1[i] = *x * b1 - y * a1 + self.z2[i];
            self.z2[i] = *x * b2 - y * a2;
            *x = y;
        }
        frame
    }
}
