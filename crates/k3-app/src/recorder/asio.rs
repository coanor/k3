//! ASIO capture is opened only for a take. The same buffer
//! switch supplies both the recorded input and Rodio's backing output.
use std::{
    error::Error,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use super::{
    AudioPlayer, AudioRecorder, CaptureState, InputStream, Monitor, asio_route,
    duplex_clock::DuplexClock, packet_sink,
};
use crate::rodio_player::OutputClock;
use maolan_asio::{Driver, StreamConfig, abi, stream::event};
use rodio::{
    cpal::{
        self,
        traits::{DeviceTrait, HostTrait},
    },
    mixer::MixerSource,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn selected() -> Option<maolan_asio::DriverInfo> {
    let host = cpal::default_host();
    let input = host.default_input_device()?.description().ok()?;
    let output = host.default_output_device()?.description().ok()?;
    let mut drivers = maolan_asio::drivers().ok()?;
    let index = asio_route::driver_index(
        input.driver()?,
        output.driver()?,
        drivers.iter().map(|driver| driver.name.as_str()),
    )?;
    Some(drivers.swap_remove(index))
}

#[derive(Clone, Copy, Debug)]
struct Format {
    channels: u16,
    rate: u32,
    block: u32,
    input: u64,
    output: u64,
}

impl Format {
    fn read(driver: &Driver) -> Result<Self> {
        let channels = asio_route::input_channels(driver.channels()?)
            .ok_or("ASIO channel layout requires the Windows default audio path")?;
        let rate = driver.sample_rate()?;
        if rate.fract() != 0.0 || !(8000.0..=384_000.0).contains(&rate) {
            return Err("Invalid ASIO sample rate".into());
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let rate = rate as u32;
        let block = u32::try_from(driver.buffer_sizes()?.preferred)?;
        let (i, o) = driver.latencies()?;
        let (input, output) = (u64::try_from(i)?, u64::try_from(o)?);
        if !(1..=65_536).contains(&block) || !(1..=u64::from(rate)).contains(&(input + output)) {
            return Err("Invalid ASIO buffer size or latency".into());
        }
        Ok(Self {
            channels,
            rate,
            block,
            input,
            output,
        })
    }

    fn config(self) -> StreamConfig {
        StreamConfig {
            sample_rate: f64::from(self.rate),
            buffer_size: self.block as usize,
            num_inputs: usize::from(self.channels),
            num_outputs: 2,
        }
    }
}

pub(super) struct Stream {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}
impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Session {
    samples: MixerSource,
    clock: Arc<OutputClock>,
    capture: Option<CaptureState>,
    monitor: Option<Monitor>,
    ready: mpsc::SyncSender<()>,
}

struct Prepared {
    format: Format,
    session: mpsc::Sender<Session>,
    stream: Stream,
}

impl Prepared {
    fn open(info: maolan_asio::DriverInfo) -> Result<Self> {
        let (format_tx, format_rx) = mpsc::sync_channel(1);
        let (session, request) = mpsc::channel::<Session>();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("K3 ASIO".into())
            .spawn(move || {
                let run = || -> Result<()> {
                    let guard = maolan_asio::com::initialize()
                        .map_err(|e| std::io::Error::from_raw_os_error(e.0))?;
                    let mut driver = Driver::open(&info, &guard)?;
                    let format = Format::read(&driver)?;
                    format_tx.send(format)?;
                    let Ok(session) = request.recv_timeout(Duration::from_secs(3)) else {
                        return Ok(());
                    };
                    let errors = session
                        .capture
                        .as_ref()
                        .map(|c| Arc::clone(&c.stream_error));
                    if let Err(e) = run_duplex(&mut driver, format, session, &stopped)
                        && let Some(errors) = errors
                        && let Ok(mut slot) = errors.lock()
                    {
                        *slot = Some(format!("ASIO stopped: {e}"));
                    }
                    Ok(())
                };
                if let Err(e) = run() {
                    eprintln!("ASIO unavailable: {e}");
                }
            })?;
        let stream = Stream {
            stop,
            worker: Some(worker),
        };
        let format = format_rx.recv_timeout(Duration::from_secs(3))?;
        Ok(Self {
            format,
            session,
            stream,
        })
    }

    fn start(
        self,
        samples: MixerSource,
        clock: Arc<OutputClock>,
        capture: Option<CaptureState>,
        monitor: Option<Monitor>,
    ) -> Result<Stream> {
        let (ready, rx) = mpsc::sync_channel(1);
        self.session
            .send(Session {
                samples,
                clock,
                capture,
                monitor,
                ready,
            })
            .map_err(|_| "ASIO driver closed")?;
        rx.recv_timeout(Duration::from_secs(1))?;
        Ok(self.stream)
    }
}

struct Block {
    samples: Vec<f32>,
    capture: Instant,
    missed: super::MissedFrames,
}

fn run_duplex(
    driver: &mut Driver,
    format: Format,
    session: Session,
    stop: &AtomicBool,
) -> Result<()> {
    let Session {
        mut samples,
        clock,
        capture,
        mut monitor,
        ready,
    } = session;
    let read_input = capture.is_some();
    let channels = usize::from(format.channels);
    let mut submit = capture.map(|s| packet_sink(s, u64::from(format.channels), format.rate));
    let (mut recycle, mut free) = rtrb::RingBuffer::new(32);
    let (mut send, mut blocks) = rtrb::RingBuffer::new(32);
    let frames = format.block as usize;
    for _ in 0..32 {
        let _ = recycle.push(vec![0.0; channels * frames]);
    }
    let mut timeline = DuplexClock::new(format.rate, format.input, format.output);
    let mut dropped_frames = super::MissedFrames::default();
    let mut stream = driver.stream(&format.config(), move |mut ctx| {
        let position = ctx
            .time()
            .filter(|t| t.flags & abi::K_SAMPLE_POSITION_VALID != 0)
            .and_then(|t| u64::try_from(t.sample_position).ok());
        let (capture, output, missing) =
            timeline.switch(Instant::now(), position, u64::from(format.block));
        dropped_frames.clock += missing;
        if let Ok(mut input) = free.pop() {
            if read_input {
                for (i, frame) in input.chunks_exact_mut(channels).enumerate() {
                    for (channel, sample) in frame.iter_mut().enumerate() {
                        *sample = ctx.input(channel)[i];
                    }
                }
            }
            // Only the owner thread allocates WAV packets. Every vector
            // comes from this fixed pool, so the return queue has room.
            let _ = send.push(Block {
                samples: input,
                capture,
                missed: std::mem::take(&mut dropped_frames),
            });
        } else {
            dropped_frames.pool += u64::from(format.block);
        }
        let mut cursor = clock.block(output, format.rate);
        for i in 0..ctx.frames() {
            cursor.mark_frame();
            let backing = [samples.next().unwrap_or(0.0), samples.next().unwrap_or(0.0)];
            let [left, right] = match &mut monitor {
                Some(monitor) => {
                    monitor.mix(backing, [ctx.input(0)[i], ctx.input(channels - 1)[i]])
                }
                None => backing,
            };
            ctx.output(0)[i] = left;
            ctx.output(1)[i] = right;
        }
    })?;
    if stream.buffer_size != frames {
        return Err("ASIO buffer size changed during setup".into());
    }
    let (input, output) = stream.latencies()?;
    if (u64::try_from(input)?, u64::try_from(output)?) != (format.input, format.output) {
        return Err("ASIO latencies changed during setup".into());
    }
    stream.start()?;
    let mut ready = Some(ready);
    let mut last = Instant::now();
    while !stop.load(Ordering::Acquire) {
        let events = stream.take_events();
        if events
            & (event::RESET_REQUESTED
                | event::BUFFER_SIZE_CHANGED
                | event::SAMPLE_RATE_CHANGED
                | event::LATENCIES_CHANGED)
            != 0
        {
            return Err("ASIO configuration changed during recording".into());
        }
        if let Ok(block) = blocks.pop() {
            last = Instant::now();
            if let Some(write) = &mut submit {
                write(
                    block.samples.clone(),
                    Some(block.capture),
                    last,
                    block.missed,
                );
            }
            let _ = recycle.push(block.samples);
            if let Some(tx) = ready.take() {
                tx.send(())?;
            }
        } else {
            if last.elapsed() > Duration::from_secs(1) {
                return Err("ASIO callbacks timed out".into());
            }
            thread::sleep(Duration::from_millis(1));
        }
    }
    stream.stop()?;
    Ok(())
}

pub(crate) fn try_start(
    destination: &Path,
    path: &Path,
    shift: i8,
    volume: f32,
    monitoring: crate::MonitorConfig,
) -> Option<(AudioPlayer, AudioRecorder)> {
    let info = selected()?;
    let name = info.name.clone();
    let setup = Prepared::open(info).ok()?;
    let Format {
        channels,
        rate,
        block,
        input,
        output,
    } = setup.format;
    let (mut player, samples, clock) = AudioPlayer::duplex(rate)?;
    player.set_volume(volume);
    player.load(path, Duration::ZERO, false, shift).ok()?;
    let config = cpal::StreamConfig {
        channels,
        sample_rate: rate,
        buffer_size: cpal::BufferSize::Fixed(block),
    };
    let label = format!(
        "{name} ({rate} Hz, {channels} ch, {block} frames, input {input}, output {output})"
    );
    let recorder = AudioRecorder::open_capture(
        destination,
        Some(&player),
        monitoring,
        &config,
        label,
        None,
        move |state, monitor| {
            Ok(InputStream::Asio {
                _stream: setup.start(samples, clock, Some(state), monitor)?,
                timing: k3_core::AsioTiming {
                    sample_rate: rate,
                    buffer_frames: block,
                    input_latency_frames: input,
                    output_latency_frames: output,
                },
            })
        },
    )
    .ok()?;
    Some((player, recorder))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "queries the matching ASIO driver without starting it"]
    fn probe_default_driver() {
        let info = selected().expect("No unique ASIO driver for the Windows defaults");
        let prepared = Prepared::open(info).unwrap();
        println!("ASIO format: {:?}", prepared.format);
    }

    #[test]
    #[ignore = "requires a matching ASIO interface; plays silence and discards input"]
    fn silent_duplex() {
        let info = selected().expect("No unique ASIO driver for the Windows defaults");
        let prepared = Prepared::open(info).unwrap();
        println!("ASIO format: {:?}", prepared.format);
        let (player, samples, clock) = AudioPlayer::duplex(prepared.format.rate).unwrap();
        player.append_silence(&clock, prepared.format.rate);
        let stream = prepared.start(samples, clock, None, None).unwrap();
        thread::sleep(Duration::from_millis(40));
        let first = player.presentation_cursor().unwrap();
        assert!(player.start.output.get().is_none());
        player.toggle();
        thread::sleep(Duration::from_millis(800));
        let last = player.presentation_cursor().unwrap();
        drop(stream);
        println!("ASIO playhead advanced by {:?}", last.duration_since(first));
        let start = *player.start.output.get().unwrap();
        assert!(start >= first && start <= last);
        assert!(
            (Duration::from_millis(600)..Duration::from_secs(1))
                .contains(&last.duration_since(first))
        );
    }
}
