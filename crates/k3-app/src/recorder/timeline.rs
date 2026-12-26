//! Map captured frames to the actually presented backing, independently of sample values.
//! Only packet metadata is kept while recording. The worker spools audio to the raw WAV.

use std::{
    error::Error,
    fs,
    path::Path,
    time::{Duration, Instant},
};

use super::{PlaybackStart, frame_duration};

#[derive(Clone, Copy, Debug)]
pub(super) struct Stamp {
    pub capture: Option<Instant>,
    pub arrival: Instant,
    pub lost_frames: u64,
    pub resumed: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Packet {
    stamp: Stamp,
    source: u64,
    frames: u64,
}

#[derive(Default)]
pub(super) struct CaptureLog {
    pub frames: u64,
    packets: Vec<Packet>,
}

impl CaptureLog {
    pub fn push(&mut self, stamp: Stamp, frames: u64) {
        if frames != 0 {
            self.packets.push(Packet {
                stamp,
                source: self.frames,
                frames,
            });
            self.frames += frames;
        }
    }
}

/// A transport change takes effect on the output clock, even if its input
/// packet has not yet arrived. None closes the current segment for a pause.
pub(super) struct Change {
    pub at: Instant,
    pub position: Option<Duration>,
}

pub(super) fn start_time(start: &PlaybackStart, duplex: bool) -> Option<Instant> {
    let command = start.command.get().copied()?;
    // A duplex callback dates both input and output by graph frame number.
    // Clamping an early frame to wall time would shift just the backing.
    Some(
        start
            .output
            .get()
            .copied()
            .filter(|at| duplex || *at >= command)
            .unwrap_or(command),
    )
}

fn frames(span: Duration, rate: u32) -> i64 {
    i64::try_from((span.as_nanos() * u128::from(rate) + 500_000_000) / 1_000_000_000)
        .unwrap_or(i64::MAX)
}

fn relative(at: Instant, zero: Instant, rate: u32) -> i64 {
    frames(at.saturating_duration_since(zero), rate)
        - frames(zero.saturating_duration_since(at), rate)
}

#[derive(Clone, Copy, Debug)]
struct Span {
    source: i64,
    start: i64,
    end: i64,
}

fn count(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

// CPAL delivers packets in capture order. Use adjacent capture timestamps,
// never callback arrival intervals, to detect a discontinuity. A lone
// timestamp spike followed by a return to the original clock is not a gap.
fn gap(packets: &[Packet], i: usize, rate: u32) -> i64 {
    let current = packets[i];
    if current.stamp.lost_frames != 0 {
        return count(current.stamp.lost_frames);
    }
    let prev = packets[i - 1];
    let (Some(a), Some(b)) = (prev.stamp.capture, current.stamp.capture) else {
        return 0;
    };
    let tolerance = (i64::from(rate) / 500).max(1);
    let delta = relative(b, a, rate) - count(prev.frames);
    if delta <= tolerance {
        return 0;
    }
    if let Some(next) = packets.get(i + 1)
        && !next.stamp.resumed
        && let Some(c) = next.stamp.capture
        && relative(c, b, rate) + tolerance < count(current.frames)
    {
        return 0;
    }
    delta
}

// Estimate the first sample from a few timestamps. A late callback, or a
// missing timestamp at stream startup, must not shift the entire take.
fn origin(packets: &[Packet], zero: Instant, rate: u32) -> i64 {
    let mut estimates = Vec::new();
    let mut offset = 0;
    for (i, p) in packets.iter().take(super::CLOCK_PACKETS).enumerate() {
        if i > 0 && (p.stamp.resumed || gap(packets, i, rate) > 0) {
            break;
        }
        if let Some(at) = p.stamp.capture {
            estimates.push(relative(at, zero, rate) - offset);
        }
        offset += count(p.frames);
    }
    estimates.sort_unstable();
    estimates
        .get(estimates.len() / 2)
        .copied()
        .unwrap_or_else(|| {
            relative(packets[0].stamp.arrival, zero, rate) - count(packets[0].frames)
        })
}

fn spans(packets: &[Packet], zero: Instant, rate: u32) -> Vec<Span> {
    let mut result: Vec<Span> = Vec::new();
    let mut end = 0;
    let mut previous_stamp = None;
    for (i, p) in packets.iter().enumerate() {
        let start = if i == 0 || p.stamp.resumed {
            origin(&packets[i..], zero, rate)
        } else {
            let missing = gap(packets, i, rate);
            // Do not add silence after an isolated early timestamp. Both
            // adjacent timestamps and the running frame count must agree.
            let observed = p.stamp.capture.map(|t| relative(t, zero, rate));
            let confirmed = observed.is_some_and(|at| at - end >= missing / 2)
                && previous_stamp.is_none_or(|t: i64| t <= end + i64::from(rate) / 500);
            if p.stamp.lost_frames != 0 || confirmed {
                end + missing
            } else {
                end
            }
        };
        end = start + count(p.frames);
        previous_stamp = p
            .stamp
            .capture
            .map(|t| relative(t, zero, rate) + count(p.frames));
        if let Some(last) = result.last_mut()
            && last.end == start
        {
            last.end = end;
        } else {
            result.push(Span {
                source: count(p.source),
                start,
                end,
            });
        }
    }
    result
}

// Each uninterrupted pass maps an interval on the output clock to a song
// interval. A later pass takes precedence, including silence within it.
fn passes(zero: Instant, changes: &[Change], stop: Instant, rate: u32) -> Vec<Span> {
    let mut result = Vec::new();
    let mut previous = 0;
    let mut position = Some(Duration::ZERO);
    let finish = Change {
        at: stop,
        position: None,
    };
    for change in changes.iter().chain([&finish]) {
        let end = relative(change.at.min(stop), zero, rate).max(previous);
        if let Some(song) = position
            && end > previous
        {
            let start = frames(song, rate);
            result.push(Span {
                source: previous,
                start,
                end: start.saturating_add(end - previous),
            });
        }
        previous = end;
        position = change.position;
    }
    result
}

/// Stream raw sample ranges to disk. Memory usage depends on packet metadata,
/// not the size of the decoded recording.
pub(super) fn place(
    raw: &Path,
    destination: &Path,
    log: &CaptureLog,
    zero: Instant,
    changes: &[Change],
    stop: Instant,
) -> Result<Duration, Box<dyn Error>> {
    let mut reader = hound::WavReader::open(raw)?;
    let spec = reader.spec();
    let channels = i64::from(spec.channels);
    let rate = spec.sample_rate;
    let audio = spans(&log.packets, zero, rate);
    let passes = passes(zero, changes, stop, rate);
    let mut boundaries = vec![0];
    for pass in &passes {
        boundaries.extend([pass.start, pass.end]);
    }
    boundaries.sort_unstable();
    boundaries.dedup();
    let length = *boundaries.last().unwrap_or(&0);
    if length == 0 {
        return Err("playback stopped before the first recording frame".into());
    }
    if length > (i64::from(u32::MAX) - 128) / 4 / channels {
        return Err("recording exceeds WAV size limit".into());
    }
    let mut writer = hound::WavWriter::create(destination, spec)?;
    for pair in boundaries.windows(2) {
        let start = pair[0];
        let length = pair[1] - start;
        let mut written = 0;
        if let Some(pass) = passes
            .iter()
            .rev()
            .find(|p| p.start <= start && start < p.end)
        {
            let from = pass.source + (start - pass.start);
            for span in &audio {
                let a = span.start.max(from + written);
                let b = span.end.min(from + length);
                if a >= b {
                    continue;
                }
                for _ in 0..(a - from - written) * channels {
                    writer.write_sample(0.0_f32)?;
                }
                reader.seek(u32::try_from(span.source + (a - span.start))?)?;
                let mut input = reader.samples::<f32>();
                for _ in 0..(b - a) * channels {
                    writer.write_sample(input.next().ok_or("incomplete microphone packet")??)?;
                }
                written = b - from;
            }
        }
        for _ in 0..(length - written) * channels {
            writer.write_sample(0.0_f32)?;
        }
    }
    writer.finalize()?;
    drop(reader);
    fs::remove_file(raw)?;
    Ok(frame_duration(u64::try_from(length)?, rate))
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn first_presented_frame_is_zero_even_when_the_song_starts_silent() {
        let start = PlaybackStart::default();
        let now = Instant::now();
        assert!(start_time(&start, false).is_none());
        start.command.set(now).unwrap();
        assert_eq!(start_time(&start, false), Some(now));
        start.output.set(now + ms(35)).unwrap();
        assert_eq!(start_time(&start, false), Some(now + ms(35)));
    }

    #[test]
    fn duplex_keeps_the_shared_frame_even_if_the_host_command_arrives_later() {
        let start = PlaybackStart::default();
        let now = Instant::now();
        start.command.set(now + ms(4)).unwrap();
        start.output.set(now).unwrap();
        assert_eq!(start_time(&start, true), Some(now));
        assert_eq!(start_time(&start, false), Some(now + ms(4)));
    }

    // Each packet is ten stereo frames. The right channel is empty, and
    // samples on the left identify their index in the original raw file.
    fn render(
        packets: &[(Option<i32>, u64, u64, bool)],
        changes: &[(u64, Option<u64>)],
        stop: u64,
    ) -> Vec<i16> {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("raw.wav");
        let dest = dir.path().join("dry.wav");
        let base = Instant::now();
        let zero = base + ms(100);
        let mut log = CaptureLog::default();
        let mut writer = hound::WavWriter::create(
            &raw,
            hound::WavSpec {
                channels: 2,
                sample_rate: 1000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        let mut value = 0i16;
        for &(time, arrival, lost_frames, resumed) in packets {
            let capture = time.map(|t| base + ms(u64::try_from(100 + t).unwrap()));
            log.push(
                Stamp {
                    capture,
                    arrival: zero + ms(arrival),
                    lost_frames,
                    resumed,
                },
                10,
            );
            for _ in 0..10 {
                value += 1;
                writer.write_sample(f32::from(value) / 128.0).unwrap();
                writer.write_sample(0.0_f32).unwrap();
            }
        }
        writer.finalize().unwrap();
        let changes = changes
            .iter()
            .map(|&(at, pos)| Change {
                at: zero + ms(at),
                position: pos.map(ms),
            })
            .collect::<Vec<_>>();
        let duration = place(&raw, &dest, &log, zero, &changes, zero + ms(stop)).unwrap();
        assert!(!raw.exists());
        let mut reader = hound::WavReader::open(dest).unwrap();
        assert_eq!(duration, ms(u64::from(reader.duration())));
        let mut samples = Vec::new();
        let mut stream = reader.samples::<f32>();
        while let Some(sample) = stream.next() {
            let scaled = sample.unwrap() * 128.0;
            samples.push(
                (0..=value)
                    .find(|&v| (scaled - f32::from(v)).abs() < f32::EPSILON)
                    .unwrap(),
            );
            assert!(stream.next().unwrap().unwrap().abs() < f32::EPSILON);
        }
        samples
    }

    #[test]
    fn trims_preroll_preserves_delayed_packets_and_fills_only_the_clock_gap() {
        let audio = render(
            &[
                (Some(-5), 5, 0, false),
                (Some(5), 60, 0, false),
                (Some(25), 61, 0, false),
                (Some(35), 62, 0, false),
            ],
            &[],
            45,
        );
        assert_eq!(
            audio,
            (6..=20).chain([0; 10]).chain(21..=40).collect::<Vec<_>>()
        );
    }

    #[test]
    fn late_start_and_missing_tail_do_not_shorten_the_take() {
        let audio = render(&[(Some(12), 44, 0, false)], &[], 30);
        assert_eq!(
            audio,
            [0; 12]
                .into_iter()
                .chain(1..=10)
                .chain([0; 8])
                .collect::<Vec<_>>()
        );
        assert_eq!(render(&[], &[], 30), [0; 30]);
    }

    #[test]
    fn packet_loss_is_preserved_once_even_without_device_timestamps() {
        for capture in [None, Some(20)] {
            let audio = render(
                &[
                    (Some(0), 10, 0, false),
                    (capture, 45, 10, false),
                    (Some(30), 46, 0, false),
                ],
                &[],
                40,
            );
            assert_eq!(
                audio,
                (1..=10).chain([0; 10]).chain(11..=30).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn missing_initial_timestamp_and_callback_jitter_do_not_create_gaps() {
        let audio = render(
            &[
                (None, 30, 0, false),
                (Some(10), 31, 0, false),
                (Some(20), 33, 0, false),
                (Some(48), 60, 0, false),
                (Some(40), 61, 0, false),
            ],
            &[],
            50,
        );
        assert_eq!(audio, (1..=50).collect::<Vec<_>>());
        assert_eq!(
            render(&[(None, 10, 0, false), (None, 80, 0, false)], &[], 20),
            (1..=20).collect::<Vec<_>>()
        );
    }

    #[test]
    fn pause_excludes_wall_time_and_retake_replaces_only_the_revisited_range() {
        let audio = render(
            &[
                (Some(0), 11, 0, false),
                (Some(100), 112, 0, true),
                (Some(110), 125, 0, false),
            ],
            &[(10, None), (100, Some(10)), (110, Some(5))],
            120,
        );
        assert_eq!(
            audio,
            (1..=5).chain(21..=30).chain(16..=20).collect::<Vec<_>>()
        );
    }
}
