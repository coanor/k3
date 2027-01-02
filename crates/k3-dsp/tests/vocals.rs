use std::{f32::consts::TAU, num::NonZeroU32};

use k3_dsp::VocalChain;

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
