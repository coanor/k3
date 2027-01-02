use std::{f32::consts::TAU, num::NonZeroU32};

use k3_dsp::{VocalChain, VocalSettings};

#[test]
fn clean_is_a_sample_exact_bypass() {
    let mut chain = VocalChain::default();
    assert_eq!(chain.tail_frames(), 0);
    for frame in [[0.0, -0.0], [-0.23, 0.65], [1.3, -1.05]] {
        assert_eq!(
            chain.process(frame).map(f32::to_bits),
            frame.map(f32::to_bits)
        );
    }
}

#[test]
fn reset_removes_every_tail_and_envelope() {
    for rate in [44_100, 48_000, 96_000].map(|hz| NonZeroU32::new(hz).unwrap()) {
        for build in [
            VocalChain::studio,
            VocalChain::ktv,
            VocalChain::theater,
            VocalChain::church,
            VocalChain::live,
        ] {
            let mut voice = build(rate);
            for _ in 0..rate.get() / 3 {
                let _ = voice.process([0.5, -0.25]);
            }
            voice.reset();
            let mut fresh = build(rate);
            for i in 0..=voice.tail_frames() {
                let frame = if i == 0 { [0.25, -0.125] } else { [0.0; 2] };
                assert_eq!(voice.process(frame), fresh.process(frame));
            }
        }
    }
}

// Measure the steady-state response against Studio, which has the same room.
fn relative_gain(hz: f32, amplitude: f32) -> f32 {
    let rate = NonZeroU32::new(48000).unwrap();
    let mut live = VocalChain::live(rate);
    let mut studio = VocalChain::studio(rate);
    let mut wet = 0.0;
    let mut reference = 0.0;
    for i in 0..24_000_u16 {
        let input = [amplitude * (TAU * hz * f32::from(i) / 48_000.0).sin(); 2];
        let a = live.process(input)[0];
        let b = studio.process(input)[0];
        if i >= 12_000 {
            wet += a * a;
            reference += b * b;
        }
    }
    (wet / reference).sqrt()
}

#[test]
fn live_reduces_rumble_and_compresses_loud_and_sibilant_signals() {
    assert!(relative_gain(20.0, 0.02) < 0.1);
    assert!(relative_gain(3000.0, 0.02) > 1.15);
    let quiet = relative_gain(500.0, 0.02);
    assert!((0.95..1.05).contains(&quiet));
    let loud = relative_gain(500.0, 0.7);
    assert!(loud < quiet * 0.6);
    assert!(relative_gain(9000.0, 0.7) < loud * 0.75);
}

fn neutral() -> VocalSettings {
    VocalSettings {
        gate_db: -80,
        clarity_db: 0,
        compression: 0,
        de_ess: 0,
        reverb: 0,
        delay: 0,
        ..VocalSettings::default()
    }
}

fn power(settings: VocalSettings, hz: f32, amplitude: f32) -> f32 {
    let mut chain = VocalChain::custom(NonZeroU32::new(48_000).unwrap(), settings);
    let mut sum = 0.0;
    for i in 0..24_000_u16 {
        let sample = amplitude * (TAU * hz * f32::from(i) / 48_000.0).sin();
        let y = chain.process([sample; 2])[0];
        if i >= 12_000 {
            sum += y * y;
        }
    }
    sum
}

#[test]
fn custom_eq_and_dynamics_act_on_the_selected_band_and_level() {
    let base = neutral();
    let ratio = |settings, hz, amplitude| {
        (power(settings, hz, amplitude) / power(base, hz, amplitude)).sqrt()
    };
    let eq = VocalSettings {
        clarity_db: 6,
        clarity_hz: 4200,
        clarity_q_tenths: 25,
        ..base
    };
    assert!(ratio(eq, 4200.0, 0.01) > 1.95);
    assert!(ratio(eq, 1000.0, 0.01) < 1.05);
    assert!(
        ratio(
            VocalSettings {
                warmth_db: -6,
                ..base
            },
            220.0,
            0.05
        ) < 0.55
    );
    assert!(
        ratio(
            VocalSettings {
                input_db: 6,
                ..base
            },
            800.0,
            0.01
        ) > 1.95
    );
    let gate = VocalSettings {
        gate_db: -40,
        ..base
    };
    assert!(ratio(gate, 500.0, 0.001) < 0.11);
    assert!(ratio(gate, 500.0, 0.1) > 0.99);
    assert!(
        ratio(
            VocalSettings {
                compression: 100,
                ..base
            },
            500.0,
            0.6
        ) < 0.5
    );
    assert!(
        ratio(
            VocalSettings {
                de_ess: 100,
                ..base
            },
            9000.0,
            0.6
        ) < 0.5
    );
}

#[test]
fn custom_bypass_limiter_and_time_effects_work_at_device_rates() {
    for rate in [16_000, 44_100, 48_000, 96_000].map(|hz| NonZeroU32::new(hz).unwrap()) {
        let mut dry = VocalChain::custom(
            rate,
            VocalSettings {
                bypass: true,
                ..VocalSettings::default()
            },
        );
        let frame = [1.23, -0.56];
        assert_eq!(
            dry.process(frame).map(f32::to_bits),
            frame.map(f32::to_bits)
        );
        assert_eq!(dry.tail_frames(), 0);
        let mut limited = VocalChain::custom(
            rate,
            VocalSettings {
                input_db: 12,
                ceiling_db: -6,
                ..neutral()
            },
        );
        let [l, r] = limited.process([1.0, -0.5]);
        assert!((l - 10_f32.powf(-6.0 / 20.0)).abs() < 1e-6);
        assert!((l + r * 2.0).abs() < 1e-6);
        for (reverb, delay) in [(80, 0), (0, 80)] {
            let mut room = VocalChain::custom(
                rate,
                VocalSettings {
                    reverb,
                    delay,
                    ..neutral()
                },
            );
            let _ = room.process([0.5; 2]);
            let mut peak = 0.0_f32;
            for i in 1..room.tail_frames() {
                let [left, _] = room.process([0.0; 2]);
                if i > rate.get() as usize / 40 {
                    peak = peak.max(left.abs());
                }
            }
            assert!(peak > 0.01);
            room.reset();
            assert_eq!(room.process([0.0; 2]), [0.0; 2]);
        }
    }
}
