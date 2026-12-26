//! Event-driven, shared-mode playback. Keep the render client and its clock
//! on the same thread and consume the same Rodio mixer as the CPAL path.
use std::{
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use super::{OutputClock, device_clock::RenderPosition};
use rodio::{
    cpal::{self, traits::DeviceTrait},
    mixer::MixerSource,
};
use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode};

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

struct Renderer {
    id: String,
    config: cpal::StreamConfig,
    clock: Arc<OutputClock>,
    samples: MixerSource,
    stop: Arc<AtomicBool>,
    ready: Option<mpsc::SyncSender<()>>,
}

impl Stream {
    pub(super) fn start(
        device: &cpal::Device,
        config: &cpal::StreamConfig,
        clock: Arc<OutputClock>,
        samples: MixerSource,
        errors: Arc<Mutex<Option<String>>>,
    ) -> Option<Self> {
        let (tx, rx) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let mut renderer = Renderer {
            id: device.id().ok()?.1,
            config: config.clone(),
            clock,
            samples,
            stop: Arc::clone(&stop),
            ready: Some(tx),
        };
        let worker = thread::Builder::new()
            .name("K3 WASAPI output".into())
            .spawn(move || {
                if wasapi::initialize_mta().is_err() {
                    return;
                }
                let result = renderer.run();
                // All COM interfaces are local to run() and have now been released.
                wasapi::deinitialize();
                if let Err(error) = result
                    && renderer.ready.is_none()
                    && !renderer.stop.load(Ordering::Acquire)
                    && let Ok(mut state) = errors.lock()
                {
                    *state = Some(format!("WASAPI playback failed: {error}"));
                }
            })
            .ok()?;
        let stream = Self {
            stop,
            worker: Some(worker),
        };
        // An unsupported device, stalled clock or startup error falls back to
        // CPAL before a source is connected or any audio has been consumed.
        rx.recv_timeout(Duration::from_millis(750)).ok()?;
        Some(stream)
    }
}

impl Renderer {
    fn run(&mut self) -> Result<(), Box<dyn Error>> {
        let device = DeviceEnumerator::new()?.get_device(&self.id)?;
        let mut client = device.get_iaudioclient()?;
        let format = client.get_mixformat()?;
        let rate = self.config.sample_rate;
        let channels = self.config.channels;
        if format.get_samplespersec() != rate
            || format.get_nchannels() != channels
            || format.get_subformat()? != SampleType::Float
            || format.get_bitspersample() != 32
            || format.get_blockalign() != 4 * u32::from(channels)
        {
            return Err("Unsupported WASAPI mix format".into());
        }
        let buffer_duration_hns = match self.config.buffer_size {
            cpal::BufferSize::Fixed(n) => i64::from(n) * 10_000_000 / i64::from(rate),
            cpal::BufferSize::Default => 0,
        };
        client.initialize_client(
            &format,
            &Direction::Render,
            &StreamMode::EventsShared {
                autoconvert: true,
                buffer_duration_hns,
            },
        )?;
        let event = client.set_get_eventhandle()?;
        let render = client.get_audiorenderclient()?;
        let clock = client.get_audioclock()?;
        let mut position = RenderPosition::new(rate, clock.get_frequency()?);
        let capacity = client.get_buffer_size()?;
        let stride = usize::from(channels) * size_of::<f32>();
        let mut data = vec![0u8; usize::try_from(capacity)? * stride];
        let frame_ns = 1_000_000_000 / u64::from(rate);
        let mut next_frame = None;
        client.start_stream()?;
        while !self.stop.load(Ordering::Acquire) {
            event.wait_for_event(250)?;
            let padding = client.get_current_padding()?;
            let count = capacity
                .checked_sub(padding)
                .ok_or("Invalid WASAPI padding")?;
            if count == 0 {
                continue;
            }
            let bytes = &mut data[..usize::try_from(count)? * stride];
            let (played, qpc) = clock.get_position()?;
            let timestamp = position
                .timestamp(played, qpc)
                .and_then(|t| self.clock.presentation_ns(t));
            // During startup, keep submitting silence until the playhead moves.
            // Never advance the backing while the render clock is unprimed.
            if timestamp.is_some() || self.ready.is_none() {
                // Preserve the previous packet's end across a transient bad
                // position report. Do not extrapolate past an underrun.
                let mut ns = timestamp
                    .or_else(|| {
                        next_frame
                            .filter(|&at| self.clock.origin.elapsed().as_nanos() <= u128::from(at))
                    })
                    .unwrap_or(u64::MAX);
                for frame in bytes.chunks_exact_mut(stride) {
                    self.clock.frame_ns.store(ns, Ordering::Relaxed);
                    for sample in frame.as_chunks_mut::<4>().0 {
                        sample.copy_from_slice(&self.samples.next().unwrap_or(0.0).to_le_bytes());
                    }
                    ns = ns.saturating_add(frame_ns);
                }
                next_frame = (ns != u64::MAX).then_some(ns);
            }
            render.write_to_device(count as usize, bytes, None)?;
            position.submitted(count);
            if timestamp.is_some()
                && let Some(ready) = self.ready.take()
            {
                let _ = ready.send(());
            }
        }
        client.stop_stream()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::rodio_player::{AudioPlayer, Output, RenderStream};
    use std::time::Duration;

    #[test]
    #[ignore = "requires a Windows render device and submits silence"]
    fn silent_playback_uses_the_real_render_clock() {
        let player = AudioPlayer::calibration(vec![0.0; 24_000], 48_000, 1.0).unwrap();
        assert!(matches!(
            player.device,
            Output::Timed {
                _stream: RenderStream::Wasapi { .. },
                ..
            }
        ));
        assert!(player.epoch().is_some());
        assert!(player.start.output.get().is_none());
        player.toggle();
        std::thread::sleep(Duration::from_millis(220));
        let command = *player.start.command.get().unwrap();
        let first = *player.start.output.get().unwrap();
        let cursor = player.presentation_cursor().unwrap();
        println!(
            "First frame after play: {:?}, rendered span: {:?}",
            first.duration_since(command),
            cursor.duration_since(first)
        );
        assert!(first >= command && cursor > first);
        assert!(player.take_stream_error().is_none());
    }
}
