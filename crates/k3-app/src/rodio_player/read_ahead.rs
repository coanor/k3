//! Decode and pitch-shift on one worker per loaded track. Only the playback
//! control thread waits for priming, seeks or shutdown. The render callback
//! consumes interleaved PCM from a bounded single-producer ring.

use std::{
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use rodio::{ChannelCount, SampleRate, Source, source::SeekError};
use rtrb::{Consumer, RingBuffer};

// Prime 80 ms before starting, then keep up to 240 ms ahead. This queue is
// upstream of the transport, so pause, volume and monitoring stay immediate.
const BLOCK_MS: u32 = 20;
const PRIME_BLOCKS: usize = 4;
const CAPACITY_BLOCKS: usize = 12;

enum Request {
    Seek(Duration, mpsc::Sender<Result<BufferedTrack, SeekError>>),
    Stop,
}

pub(super) struct Decoder {
    requests: mpsc::Sender<Request>,
    worker: Option<JoinHandle<()>>,
    position: Mutex<Position>,
    rate: SampleRate,
    channels: ChannelCount,
}

#[derive(Clone, Default)]
struct Position {
    offset: Duration,
    frames: Arc<AtomicU64>,
}

impl Decoder {
    pub(super) fn start(
        input: impl Source + Send + 'static,
        position: Duration,
    ) -> Result<(Self, BufferedTrack), Box<dyn Error>> {
        let rate = input.sample_rate();
        let channels = input.channels();
        let (requests, receiver) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("k3-decode".into())
            .spawn(move || decode(input, &receiver))?;
        let decoder = Self {
            requests,
            rate,
            channels,
            worker: Some(worker),
            position: Mutex::default(),
        };
        let track = decoder.seek(position)?;
        Ok((decoder, track))
    }

    pub(super) fn same_format(&self, other: &Self) -> bool {
        self.rate == other.rate && self.channels == other.channels
    }

    pub(super) fn seek(&self, position: Duration) -> Result<BufferedTrack, Box<dyn Error>> {
        let (reply, result) = mpsc::channel();
        self.requests
            .send(Request::Seek(position, reply))
            .map_err(|_| "Audio decoder stopped")?;
        let track = result.recv().map_err(|_| "Audio decoder stopped")??;
        *self.position.lock().unwrap() = track.position.clone();
        Ok(track)
    }

    pub(super) fn position(&self) -> Duration {
        let position = self.position.lock().unwrap();
        let frames = position.frames.load(Ordering::Relaxed);
        let rate = u64::from(self.rate.get());
        position
            .offset
            .saturating_add(Duration::from_secs(frames / rate))
            .saturating_add(Duration::from_nanos((frames % rate) * 1_000_000_000 / rate))
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.requests.send(Request::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn decode(mut input: impl Source, requests: &mpsc::Receiver<Request>) {
    let mut first = true;
    let mut request = requests.recv().ok();
    while let Some(Request::Seek(position, reply)) = request {
        if (!first || !position.is_zero())
            && let Err(error) = input.try_seek(position)
        {
            let _ = reply.send(Err(error));
            request = requests.recv().ok();
            continue;
        }
        first = false;
        let channels = input.channels();
        let rate = input.sample_rate();
        let block = (rate.get().div_ceil(1000 / BLOCK_MS) as usize) * usize::from(channels.get());
        let (mut writer, samples) = RingBuffer::new(block * CAPACITY_BLOCKS);
        let prime = block * PRIME_BLOCKS;
        let count = writer
            .write_chunk_uninit(prime)
            .unwrap()
            .fill_from_iter(&mut input);
        let track = BufferedTrack {
            samples,
            channels,
            rate,
            duration: input.total_duration(),
            position: Position {
                offset: position,
                ..Position::default()
            },
            frames: 0,
            channel: 0,
            silence: 0,
        };
        // A short clip must already signal EOF when the caller receives it.
        let writer = (count == prime).then_some(writer);
        if reply.send(Ok(track)).is_err() {
            return;
        }
        request = if let Some(writer) = writer {
            stream(&mut input, writer, block, requests)
        } else {
            requests.recv().ok()
        };
    }
}

fn stream(
    input: &mut impl Source,
    mut writer: rtrb::Producer<f32>,
    block: usize,
    requests: &mpsc::Receiver<Request>,
) -> Option<Request> {
    loop {
        // Backpressure must not prevent seeking or closing a paused track.
        let timeout = if writer.slots() < block {
            Duration::from_millis(u64::from(BLOCK_MS))
        } else {
            Duration::ZERO
        };
        match requests.recv_timeout(timeout) {
            Ok(next) => return Some(next),
            Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if let Ok(chunk) = writer.write_chunk_uninit(block)
            && chunk.fill_from_iter(&mut *input) < block
        {
            // Signal EOF after the consumer drains the remaining samples.
            drop(writer);
            return requests.recv().ok();
        }
    }
}

pub(super) struct BufferedTrack {
    samples: Consumer<f32>,
    channels: ChannelCount,
    rate: SampleRate,
    duration: Option<Duration>,
    position: Position,
    frames: u64,
    channel: u16,
    silence: u16,
}

impl Iterator for BufferedTrack {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.silence > 0 {
            self.silence -= 1;
            return Some(0.0);
        }
        let sample = match self.samples.pop() {
            Ok(sample) => sample,
            // Recheck after observing EOF in case the last write raced the pop.
            Err(_) if self.samples.is_abandoned() => self.samples.pop().ok()?,
            Err(_) => {
                // Never wait on the decoder, split a stereo frame or advance lyrics
                // over missing samples if the system stalls beyond the reserve.
                self.silence = self.channels.get() - 1;
                return Some(0.0);
            }
        };
        self.channel += 1;
        if self.channel == self.channels.get() {
            self.channel = 0;
            self.frames += 1;
            self.position.frames.store(self.frames, Ordering::Relaxed);
        }
        Some(sample)
    }
}

impl Source for BufferedTrack {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        self.channels
    }
    fn sample_rate(&self) -> SampleRate {
        self.rate
    }
    fn total_duration(&self) -> Option<Duration> {
        self.duration
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use rodio::buffer::SamplesBuffer;

    use super::*;

    fn stereo(frames: u16) -> SamplesBuffer {
        let data: Vec<_> = (0..frames)
            .flat_map(|i| [f32::from(i), -f32::from(i)])
            .collect();
        SamplesBuffer::new(
            ChannelCount::new(2).unwrap(),
            SampleRate::new(1000).unwrap(),
            data,
        )
    }

    #[test]
    fn short_track_ends_exactly_and_can_seek_after_eof() {
        let (decoder, track) = Decoder::start(stereo(10), Duration::ZERO).unwrap();
        assert_eq!(decoder.position(), Duration::ZERO);
        assert!(track.eq(stereo(10)));
        assert_eq!(decoder.position(), Duration::from_millis(10));
        let tail = decoder.seek(Duration::from_millis(5)).unwrap();
        assert_eq!(decoder.position(), Duration::from_millis(5));
        assert!(tail.eq(stereo(10).skip(10)));
    }

    #[test]
    fn full_paused_buffer_allows_seeking_and_shutdown() {
        let (decoder, mut old) = Decoder::start(stereo(1000), Duration::from_millis(500)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while old.samples.slots() < old.samples.buffer().capacity() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(decoder.position(), Duration::from_millis(500));
        let mut new = decoder.seek(Duration::ZERO).unwrap();
        assert!(old.by_ref().take(2).eq([500.0, -500.0]));
        assert_eq!(decoder.position(), Duration::ZERO);
        assert!(new.by_ref().take(2).eq([0.0, 0.0]));
        assert_eq!(decoder.position(), Duration::from_millis(1));
        drop(decoder);
        assert!(new.samples.is_abandoned());
    }

    #[test]
    fn underrun_fills_a_whole_stereo_frame_without_advancing_lyrics() {
        let (decoder, mut track) = Decoder::start(stereo(0), Duration::ZERO).unwrap();
        let (mut writer, reader) = RingBuffer::new(2);
        track.samples = reader;
        assert_eq!(track.next(), Some(0.0));
        writer.push(0.25).unwrap();
        writer.push(-0.25).unwrap();
        assert_eq!(track.next(), Some(0.0));
        assert_eq!(decoder.position(), Duration::ZERO);
        drop(writer);
        assert!(track.eq([0.25, -0.25]));
        assert_eq!(decoder.position(), Duration::from_millis(1));
    }
}
