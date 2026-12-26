//! The input and output halves of a single duplex callback have a common
//! frame index. Callback scheduling jitter must not change their separation.
use super::frame_duration;
use std::time::Instant;

pub(super) struct DuplexClock {
    rate: u32,
    input: u64,
    output: u64,
    origin: Option<Instant>,
    next: u64,
    previous: Option<(u64, u64)>,
}

impl DuplexClock {
    pub fn new(rate: u32, input: u64, output: u64) -> Self {
        Self {
            rate,
            input,
            output,
            origin: None,
            next: 0,
            previous: None,
        }
    }

    pub fn switch(
        &mut self,
        now: Instant,
        position: Option<u64>,
        frames: u64,
    ) -> (Instant, Instant, u64) {
        let origin = *self.origin.get_or_insert(now);
        let missed = position
            .zip(self.previous)
            .map_or(0, |(at, (last, previous_frames))| {
                at.saturating_sub(last).saturating_sub(previous_frames)
            });
        // A reset or a nonsensical driver counter must not create an
        // unbounded recording. The stream owner handles reset notifications.
        let missed = if missed <= u64::from(self.rate) {
            missed
        } else {
            0
        };
        self.previous = position.map(|at| (at, frames));
        let current = self.next + missed;
        self.next = current + frames;
        let at = origin + frame_duration(current, self.rate);
        let capture = at
            .checked_sub(frame_duration(self.input, self.rate))
            .unwrap_or(at);
        (capture, at + frame_duration(self.output, self.rate), missed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn asio_matches_driver_delays_without_an_extra_buffer() {
        for (rate, input, output, block) in [(48000, 412, 460, 192), (44100, 63, 180, 64)] {
            let mut clock = DuplexClock::new(rate, input, output);
            let now = Instant::now();
            let (mic, play, _) = clock.switch(now, Some(5000), block);
            let (later, next, gap) =
                clock.switch(now + Duration::from_millis(27), Some(5000 + block), block);
            assert_eq!(gap, 0);
            assert_eq!(
                play.duration_since(mic),
                frame_duration(input, rate) + frame_duration(output, rate)
            );
            assert_eq!(later.duration_since(mic), frame_duration(block, rate));
            assert_eq!(next.duration_since(play), frame_duration(block, rate));
        }
    }
    #[test]
    fn skipped_buffers_and_missing_timestamps_keep_both_sides_in_step() {
        let mut clock = DuplexClock::new(48000, 96, 48);
        let now = Instant::now();
        let (a, _, _) = clock.switch(now, Some(0), 192);
        let (b, _, gap) = clock.switch(now, Some(576), 192);
        assert_eq!(gap, 384);
        assert_eq!(b.duration_since(a), Duration::from_millis(12));
        let (c, _, _) = clock.switch(now, None, 192);
        assert_eq!(c.duration_since(b), Duration::from_millis(4));
    }

    #[test]
    fn a_new_graph_quantum_does_not_look_like_dropped_audio() {
        let mut clock = DuplexClock::new(48_000, 80, 240);
        let now = Instant::now();
        let (first, _, _) = clock.switch(now, Some(0), 512);
        let (second, _, missed) = clock.switch(now, Some(512), 128);
        assert_eq!(missed, 0);
        assert_eq!(second.duration_since(first), frame_duration(512, 48_000));
        assert_eq!(clock.switch(now, Some(640), 256).2, 0);
    }

    #[test]
    fn saved_dry_track_matches_a_return_after_the_driver_round_trip() {
        use super::super::timeline::{CaptureLog, Stamp, place};

        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("raw.wav");
        let dry = dir.path().join("dry.wav");
        let mut writer = hound::WavWriter::create(
            &raw,
            hound::WavSpec {
                channels: 1,
                sample_rate: 48_000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        let mut log = CaptureLog::default();
        let mut clock = DuplexClock::new(48_000, 412, 460);
        let now = Instant::now();
        // The backing starts 37 frames into the fourth buffer. A later
        // impulse returns after the reported round trip, with no early voice.
        let start = 3 * 192 + 37;
        let mut zero = None;
        for n in 0..18 {
            let arrival = now + Duration::from_millis(n * 4 + n % 3);
            let (capture, output, lost_frames) = clock.switch(arrival, Some(n * 192), 192);
            if n == 3 {
                zero = Some(output + frame_duration(37, 48_000));
            }
            log.push(
                Stamp {
                    capture: Some(capture),
                    arrival,
                    lost_frames,
                    resumed: false,
                },
                192,
            );
            for frame in n * 192..(n + 1) * 192 {
                let sample = if frame == start + 412 + 460 + 701 {
                    0.5_f32
                } else {
                    0.0
                };
                writer.write_sample(sample).unwrap();
            }
        }
        writer.finalize().unwrap();
        let zero = zero.unwrap();
        place(
            &raw,
            &dry,
            &log,
            zero,
            &[],
            zero + Duration::from_millis(30),
        )
        .unwrap();
        let mut reader = hound::WavReader::open(dry).unwrap();
        assert_eq!(reader.duration(), 1440);
        assert_eq!(
            reader.samples::<f32>().position(|v| v.unwrap() > 0.25),
            Some(701)
        );
    }
}
