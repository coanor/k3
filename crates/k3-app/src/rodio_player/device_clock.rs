//! Map the next submitted frame onto the Windows performance counter.
use rodio::cpal::{OutputStreamTimestamp, StreamInstant};
use std::time::Duration;

pub(super) struct RenderPosition {
    rate: u32,
    frequency: u64,
    written: u64,
}

impl RenderPosition {
    pub(super) fn new(rate: u32, frequency: u64) -> Self {
        Self {
            rate,
            frequency,
            written: 0,
        }
    }

    // Count only frames successfully submitted to this exact render client.
    pub(super) fn submitted(&mut self, frames: u32) {
        self.written += u64::from(frames);
    }

    pub(super) fn timestamp(&self, position: u64, qpc: u64) -> Option<OutputStreamTimestamp> {
        // WASAPI positions are in IAudioClock units, not necessarily frames.
        // A stationary device at startup cannot predict when sound will start.
        if position == 0 || qpc == 0 {
            return None;
        }
        let elapsed = |ticks: u64, frequency: u64| {
            (u128::from(ticks) * 1_000_000_000).checked_div(u128::from(frequency))
        };
        let next = elapsed(self.written, u64::from(self.rate))?;
        let played = elapsed(position, self.frequency)?;
        let delay = Duration::from_nanos(u64::try_from(next.checked_sub(played)?).ok()?);
        if delay > Duration::from_secs(1) {
            return None;
        }
        // GetPosition returns QPC in 100 ns units. The CPAL microphone uses
        // the same counter, even if the callback is scheduled much later.
        let callback = StreamInstant::new(0, 0).add(Duration::from_nanos(qpc.checked_mul(100)?))?;
        Some(OutputStreamTimestamp {
            callback,
            playback: callback.add(delay)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focusrite_position_uses_clock_units_and_only_previous_writes() {
        let mut cursor = RenderPosition::new(48_000, 384_000);
        // Initial silence is submitted while the device clock is stationary.
        for frames in [1056, 480, 480, 480, 480] {
            assert!(cursor.timestamp(0, 12_000_000).is_none());
            cursor.submitted(frames);
        }
        // The sixth callback observed 80 frames played, expressed in clock ticks.
        let t = cursor.timestamp(640, 12_000_000).unwrap();
        assert_eq!(t.callback, StreamInstant::new(1, 200_000_000));
        assert_eq!(
            t.playback.duration_since(&t.callback),
            Some(Duration::from_nanos(60_333_334))
        );
        cursor.submitted(480);
        let next = cursor.timestamp(4480, 12_100_000).unwrap();
        assert_eq!(
            next.playback.duration_since(&t.playback),
            Some(Duration::from_millis(10))
        );
    }

    #[test]
    fn another_device_has_its_own_lead_and_nonzero_epoch() {
        let mut cursor = RenderPosition::new(44_100, 44_100);
        cursor.submitted(1323);
        let t = cursor.timestamp(882, 32_310_881_072).unwrap();
        assert_eq!(
            t.playback.duration_since(&t.callback),
            Some(Duration::from_millis(10))
        );
        assert_eq!(t.callback, StreamInstant::new(3231, 88_107_200));
        assert!(cursor.timestamp(883, 0).is_none());
        assert!(cursor.timestamp(1500, 32_310_981_072).is_none());
        assert!(RenderPosition::new(48000, 0).timestamp(1, 1).is_none());
    }
}
