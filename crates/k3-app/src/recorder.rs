use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use k3_core::RecordingTiming;
use rodio::cpal::{
    self, FromSample, I24, Sample, SampleFormat, SizedSample, U24,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};

use crate::{AudioPlayer, MonitorControl, MonitorTap, audio_config, rodio_player::PlaybackStart};

const WRITER_QUEUE_DEPTH: usize = 64;

enum WriterMessage {
    Samples(Vec<f32>),
    Finish,
}

struct CaptureState {
    first_capture: Arc<OnceLock<Option<Instant>>>,
    sender: SyncSender<WriterMessage>,
    overrun: Arc<AtomicBool>,
    captured_samples: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
    stream_error: Arc<Mutex<Option<String>>>,
}

pub struct RecordingSummary {
    pub timing: RecordingTiming,
    pub device: String,
    pub duration: Duration,
    pub warning: Option<String>,
}

// CPAL stream clocks can have different origins. Translate each timestamp
// relative to its own callback before comparing them on the process clock.
fn capture_time(
    now: Instant,
    timestamp: cpal::InputStreamTimestamp,
    previous_frames: u64,
    rate: u32,
) -> Option<Instant> {
    let age = timestamp.callback.duration_since(&timestamp.capture)?;
    if age > Duration::from_secs(1) {
        return None;
    }
    now.checked_sub(age)?
        .checked_sub(frame_duration(previous_frames, rate))
}

fn frame_duration(frames: u64, rate: u32) -> Duration {
    let rate = u64::from(rate);
    Duration::from_secs(frames / rate)
        + Duration::from_nanos((frames % rate) * 1_000_000_000 / rate)
}

fn recording_timing(capture: Option<Instant>, start: Option<&PlaybackStart>) -> RecordingTiming {
    let command = start.and_then(|start| start.command.get()).copied();
    let output = start.and_then(|start| start.output.get()).copied();
    let signed_ms = |(from, to): (Instant, Instant)| {
        let forward = i32::try_from(to.saturating_duration_since(from).as_millis()).ok()?;
        let backward = i32::try_from(from.saturating_duration_since(to).as_millis()).ok()?;
        Some(forward - backward)
    };
    RecordingTiming {
        capture_to_play_command_ms: capture.zip(command).and_then(signed_ms),
        play_command_to_output_ms: command.zip(output).and_then(signed_ms),
        acoustic_offset_ms: None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordingTimelineAnchor {
    pub capture_frame: u64,
    pub song_position: Duration,
}

/// 按录音期间的播放位置锚点，把连续采集的人声放回歌曲时间轴。
///
/// 后录制的片段会覆盖相同歌曲位置上的旧片段，用于录音中回退重唱。
///
/// # Errors
///
/// WAV 读取、时间轴换算、目标写入或源文件删除失败时返回错误。
pub fn place_recording_on_timeline(
    source: &Path,
    destination: &Path,
    anchors: &[RecordingTimelineAnchor],
) -> Result<(), Box<dyn Error>> {
    if anchors.is_empty() {
        return Err("recording timeline has no initial anchor".into());
    }
    if anchors.len() == 1 && anchors[0].capture_frame == 0 && anchors[0].song_position.is_zero() {
        fs::rename(source, destination)?;
        return Ok(());
    }

    let mut reader = hound::WavReader::open(source)?;
    let spec = reader.spec();
    let channels = usize::from(spec.channels);
    let input = reader.samples::<f32>().collect::<Result<Vec<_>, _>>()?;
    drop(reader);
    let input_frames = input.len() / channels;
    let mut output = Vec::<f32>::new();

    for (index, anchor) in anchors.iter().enumerate() {
        let source_start = usize::try_from(anchor.capture_frame)
            .unwrap_or(usize::MAX)
            .min(input_frames);
        let source_end = anchors
            .get(index + 1)
            .and_then(|next| usize::try_from(next.capture_frame).ok())
            .unwrap_or(input_frames)
            .clamp(source_start, input_frames);
        let segment_frames = source_end - source_start;
        let target_start = duration_to_frames(anchor.song_position, spec.sample_rate)?;
        let target_end = target_start
            .checked_add(segment_frames)
            .ok_or("recording timeline is too long")?;
        let output_samples = target_end
            .checked_mul(channels)
            .ok_or("recording timeline is too large")?;
        output.resize(output.len().max(output_samples), 0.0);

        for frame in 0..segment_frames {
            let source_offset = (source_start + frame) * channels;
            let target_offset = (target_start + frame) * channels;
            output[target_offset..target_offset + channels]
                .copy_from_slice(&input[source_offset..source_offset + channels]);
        }
    }

    let mut writer = hound::WavWriter::create(destination, spec)?;
    for sample in output {
        writer.write_sample(sample)?;
    }
    writer.finalize()?;
    fs::remove_file(source)?;
    Ok(())
}

fn duration_to_frames(duration: Duration, sample_rate: u32) -> Result<usize, Box<dyn Error>> {
    let frames = duration
        .as_nanos()
        .checked_mul(u128::from(sample_rate))
        .ok_or("recording position is too large")?
        / 1_000_000_000;
    Ok(usize::try_from(frames)?)
}

/// 从默认输入设备采集音频，并在专用线程中写入 float WAV。
///
/// 音频设备回调不会执行文件系统 I/O。
pub struct AudioRecorder {
    first_capture: Arc<OnceLock<Option<Instant>>>,
    playback_start: Option<Arc<PlaybackStart>>,
    stream: cpal::Stream,
    sender: SyncSender<WriterMessage>,
    writer: JoinHandle<Result<u64, String>>,
    overrun: Arc<AtomicBool>,
    stream_error: Arc<Mutex<Option<String>>>,
    device: String,
    sample_rate: u32,
    channels: u16,
    destination: PathBuf,
    monitor_control: Option<MonitorControl>,
    captured_samples: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
}

impl AudioRecorder {
    /// 启动默认麦克风采集，可选地把实时监听接入已有播放器。
    ///
    /// # Errors
    ///
    /// 输入设备、流或 WAV 写入器无法建立时返回错误。
    pub fn start(
        destination: &Path,
        monitor_player: Option<&AudioPlayer>,
        monitor_enabled: bool,
    ) -> Result<Self, Box<dyn Error>> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or("no default audio input device is available")?;
        let device_name = device.description()?.to_string();
        let supported = input_config(&device)?;
        let sample_format = supported.sample_format();
        let supported_buffer_size = *supported.buffer_size();
        let mut config: cpal::StreamConfig = supported.into();
        config.buffer_size = audio_config::input_buffer_size(&supported_buffer_size);
        let channels = config.channels;
        let sample_rate = config.sample_rate;

        let spec = hound::WavSpec {
            channels,
            sample_rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let writer = hound::WavWriter::create(destination, spec)?;
        let (sender, receiver) = mpsc::sync_channel(WRITER_QUEUE_DEPTH);
        let writer_thread = thread::spawn(move || {
            let mut writer = writer;
            let mut samples_written = 0_u64;
            while let Ok(message) = receiver.recv() {
                match message {
                    WriterMessage::Samples(samples) => {
                        for sample in samples {
                            writer
                                .write_sample(sample)
                                .map_err(|error| error.to_string())?;
                            samples_written += 1;
                        }
                    }
                    WriterMessage::Finish => break,
                }
            }
            writer.finalize().map_err(|error| error.to_string())?;
            Ok(samples_written)
        });

        let overrun = Arc::new(AtomicBool::new(false));
        let captured_samples = Arc::new(AtomicU64::new(0));
        let paused = Arc::new(AtomicBool::new(false));
        let stream_error = Arc::new(Mutex::new(None));
        let (monitor_tap, monitor_control) = monitor_player.map_or((None, None), |player| {
            let (tap, control) = player.live_monitor(
                channels,
                sample_rate,
                monitor_enabled,
                audio_config::monitor_prefill_ms(),
            );
            (Some(tap), Some(control))
        });
        let first_capture = Arc::new(OnceLock::new());
        let stream = match build_stream(
            &device,
            &config,
            sample_format,
            CaptureState {
                first_capture: Arc::clone(&first_capture),
                sender: sender.clone(),
                overrun: Arc::clone(&overrun),
                captured_samples: Arc::clone(&captured_samples),
                paused: Arc::clone(&paused),
                stream_error: Arc::clone(&stream_error),
            },
            monitor_tap,
        ) {
            Ok(stream) => stream,
            Err(error) => {
                let _ = sender.send(WriterMessage::Finish);
                let _ = writer_thread.join();
                let _ = fs::remove_file(destination);
                return Err(error);
            }
        };
        if let Err(error) = stream.play() {
            let _ = sender.send(WriterMessage::Finish);
            let _ = writer_thread.join();
            let _ = fs::remove_file(destination);
            return Err(error.into());
        }

        Ok(Self {
            first_capture,
            playback_start: monitor_player.map(|player| Arc::clone(&player.start)),
            stream,
            sender,
            writer: writer_thread,
            overrun,
            stream_error,
            device: format!("{device_name} ({sample_rate} Hz, {channels} ch, {sample_format})"),
            sample_rate,
            channels,
            destination: destination.to_path_buf(),
            monitor_control,
            captured_samples,
            paused,
        })
    }

    #[must_use]
    pub fn device(&self) -> &str {
        &self.device
    }

    pub fn set_monitor_level(&self, percent: u16) {
        if let Some(control) = &self.monitor_control {
            control.set_level(percent);
        }
    }

    pub fn set_monitoring(&self, enabled: bool) {
        if let Some(control) = &self.monitor_control {
            control.set_enabled(enabled);
        }
    }

    /// 暂停或继续把麦克风样本写入当前 take；实时监听不受影响。
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    #[must_use]
    pub fn captured_frames(&self) -> u64 {
        self.captured_samples.load(Ordering::Relaxed) / u64::from(self.channels)
    }

    /// 停止采集并等待 WAV 写入器完成。
    ///
    /// # Errors
    ///
    /// 未采集到样本或写入器失败时返回错误。
    pub fn stop(self) -> Result<RecordingSummary, Box<dyn Error>> {
        drop(self.stream);
        if let Some(control) = &self.monitor_control {
            control.close();
        }
        self.sender.send(WriterMessage::Finish)?;
        drop(self.sender);
        let samples = self
            .writer
            .join()
            .map_err(|_| "recording writer thread panicked")?
            .map_err(|error| format!("cannot finalize recording: {error}"))?;
        if samples == 0 {
            let _ = fs::remove_file(&self.destination);
            return Err("microphone produced no audio samples".into());
        }

        let frames = samples / u64::from(self.channels);
        let duration = frame_duration(frames, self.sample_rate);
        let stream_error = self
            .stream_error
            .lock()
            .map_err(|_| "recording error state is poisoned")?
            .take();
        let warning = match (
            self.overrun.load(Ordering::Relaxed),
            stream_error.as_deref(),
        ) {
            (true, Some(error)) => Some(format!("audio buffers were dropped; {error}")),
            (true, None) => {
                Some("audio buffers were dropped because disk writing fell behind".into())
            }
            (false, Some(error)) => Some(error.to_owned()),
            (false, None) => None,
        };
        Ok(RecordingSummary {
            timing: recording_timing(
                self.first_capture.get().copied().flatten(),
                self.playback_start.as_deref(),
            ),
            device: self.device,
            duration,
            warning,
        })
    }
}

fn build_stream(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: SampleFormat,
    state: CaptureState,
    monitor: Option<MonitorTap>,
) -> Result<cpal::Stream, Box<dyn Error>> {
    macro_rules! stream {
        ($sample:ty) => {
            build_typed_stream::<$sample>(device, config, state, monitor)
        };
    }
    match format {
        SampleFormat::I8 => stream!(i8),
        SampleFormat::I16 => stream!(i16),
        SampleFormat::I24 => stream!(I24),
        SampleFormat::I32 => stream!(i32),
        SampleFormat::I64 => stream!(i64),
        SampleFormat::U8 => stream!(u8),
        SampleFormat::U16 => stream!(u16),
        SampleFormat::U24 => stream!(U24),
        SampleFormat::U32 => stream!(u32),
        SampleFormat::U64 => stream!(u64),
        SampleFormat::F32 => stream!(f32),
        SampleFormat::F64 => stream!(f64),
        unsupported => Err(format!("unsupported microphone sample format: {unsupported}").into()),
    }
}

fn build_typed_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    state: CaptureState,
    mut monitor: Option<MonitorTap>,
) -> Result<cpal::Stream, Box<dyn Error>>
where
    T: Sample + SizedSample + Copy,
    f32: FromSample<T>,
{
    let CaptureState {
        first_capture,
        sender,
        overrun,
        captured_samples,
        paused,
        stream_error: error_state,
    } = state;
    let channels = u64::from(config.channels);
    let rate = config.sample_rate;
    Ok(device.build_input_stream(
        config,
        move |data: &[T], info| {
            // Some drivers supply an invalid first timestamp. Work back from
            // the first valid packet, but never across a gap in the recording.
            let first = if !data.is_empty() && first_capture.get().is_none() {
                let frames = captured_samples.load(Ordering::Relaxed) / channels;
                capture_time(Instant::now(), info.timestamp(), frames, rate)
            } else {
                None
            };
            let samples: Vec<f32> = data.iter().copied().map(f32::from_sample).collect();
            if let Some(monitor) = &mut monitor {
                monitor.send(&samples);
            }
            if paused.load(Ordering::Acquire) {
                let _ = first_capture.set(None);
                return;
            }
            let sample_count = u64::try_from(samples.len()).unwrap_or(u64::MAX);
            match sender.try_send(WriterMessage::Samples(samples)) {
                Ok(()) => {
                    if let Some(time) = first {
                        let _ = first_capture.set(Some(time));
                    }
                    captured_samples.fetch_add(sample_count, Ordering::Relaxed);
                }
                Err(TrySendError::Full(_)) => {
                    let _ = first_capture.set(None);
                    overrun.store(true, Ordering::Relaxed);
                }
                Err(TrySendError::Disconnected(_)) => {}
            }
        },
        move |error| {
            if let Ok(mut state) = error_state.lock() {
                *state = Some(error.to_string());
            }
        },
        None,
    )?)
}

fn input_config(
    device: &cpal::Device,
) -> Result<cpal::SupportedStreamConfig, cpal::DefaultStreamConfigError> {
    let default_config = device.default_input_config()?;
    // The device mix format already carries the full precision of our f32 WAVs.
    if default_config.sample_format().is_float() {
        return Ok(default_config);
    }
    let supported_ranges: Vec<cpal::SupportedStreamConfigRange> = device
        .supported_input_configs()
        .map(Iterator::collect)
        .unwrap_or_default();
    Ok(select_input_config(default_config, &supported_ranges))
}

fn select_input_config(
    default: cpal::SupportedStreamConfig,
    supported: &[cpal::SupportedStreamConfigRange],
) -> cpal::SupportedStreamConfig {
    // Keep the endpoint's clock and input layout. A lower rate or a mono
    // alternative can introduce resampling or lose a physical mic input.
    let precision = |format: SampleFormat| {
        (
            format == SampleFormat::F32,
            format.is_float(),
            format.bits_per_sample().min(32),
        )
    };
    supported
        .iter()
        .filter(|range| range.channels() == default.channels())
        .filter(|range| precision(range.sample_format()) > precision(default.sample_format()))
        .filter_map(|range| range.try_with_sample_rate(default.sample_rate()))
        .max_by_key(|config| precision(config.sample_format()))
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::{
        PlaybackStart, RecordingTimelineAnchor, capture_time, place_recording_on_timeline,
        recording_timing,
    };
    use rodio::cpal::{InputStreamTimestamp, StreamInstant};
    use std::time::{Duration, Instant};

    #[test]
    fn capture_keeps_the_device_rate_and_channels_at_high_precision() {
        use rodio::cpal::{
            SampleFormat, SupportedBufferSize, SupportedStreamConfig, SupportedStreamConfigRange,
        };

        let default =
            SupportedStreamConfig::new(2, 48_000, SupportedBufferSize::Unknown, SampleFormat::F32);
        let range = |channels, rate, format| {
            SupportedStreamConfigRange::new(
                channels,
                rate,
                rate,
                SupportedBufferSize::Unknown,
                format,
            )
        };
        let supported = [
            range(2, 44_100, SampleFormat::I16),
            range(1, 48_000, SampleFormat::I16),
            range(2, 48_000, SampleFormat::I16),
            range(2, 48_000, SampleFormat::F32),
        ];
        let selected = super::select_input_config(default, &supported);
        assert_eq!(selected.sample_rate(), 48_000);
        assert_eq!(selected.channels(), 2);
        assert_eq!(selected.sample_format(), SampleFormat::F32);

        let low =
            SupportedStreamConfig::new(2, 96_000, SupportedBufferSize::Unknown, SampleFormat::I16);
        let high = [range(2, 96_000, SampleFormat::I24)];
        let upgraded = super::select_input_config(low.clone(), &high);
        assert_eq!(upgraded.sample_format(), SampleFormat::I24);
        let fallback = super::select_input_config(low, &supported);
        assert_eq!(fallback.sample_rate(), 96_000);
        assert_eq!(fallback.sample_format(), SampleFormat::I16);
    }

    #[test]
    fn derives_signed_offset_from_each_recordings_first_frames() {
        let now = Instant::now();
        let callback = StreamInstant::new(10, 0);
        let capture = capture_time(
            now,
            InputStreamTimestamp {
                callback,
                capture: callback.sub(Duration::from_millis(30)).unwrap(),
            },
            0,
            48_000,
        );
        let start = PlaybackStart::default();
        start
            .command
            .set(now.checked_sub(Duration::from_millis(20)).unwrap())
            .unwrap();
        start.output.set(now + Duration::from_millis(5)).unwrap();
        let timing = recording_timing(capture, Some(&start));
        assert_eq!(timing.capture_to_play_command_ms, Some(10));
        assert_eq!(timing.play_command_to_output_ms, Some(25));
        assert_eq!(timing.compensation_ms(0), 35);
        let late = recording_timing(Some(now + Duration::from_millis(15)), Some(&start));
        assert_eq!(late.compensation_ms(0), -10);
        assert_eq!(recording_timing(None, Some(&start)).compensation_ms(0), 0);
        assert_eq!(recording_timing(capture, None).compensation_ms(0), 0);
        assert!(
            capture_time(
                now,
                InputStreamTimestamp {
                    callback,
                    capture: StreamInstant::new(0, 0),
                },
                0,
                48_000,
            )
            .is_none()
        );
    }

    #[test]
    fn later_capture_timestamp_includes_already_written_frames() {
        let now = Instant::now();
        let callback = StreamInstant::new(10, 0);
        let valid = InputStreamTimestamp {
            callback,
            capture: callback.sub(Duration::from_millis(8)).unwrap(),
        };
        let start = capture_time(now, valid, 882, 44_100).unwrap();
        assert_eq!(now.duration_since(start), Duration::from_millis(28));
    }

    #[test]
    fn later_segment_overwrites_revisited_song_position() {
        let sandbox = tempfile::tempdir().unwrap();
        let raw = sandbox.path().join("raw.wav");
        let aligned = sandbox.path().join("aligned.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 2,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(&raw, spec).unwrap();
        for sample in [1.0_f32, 2.0, 3.0, 4.0, 5.0, 6.0] {
            writer.write_sample(sample).unwrap();
        }
        writer.finalize().unwrap();

        place_recording_on_timeline(
            &raw,
            &aligned,
            &[
                RecordingTimelineAnchor {
                    capture_frame: 0,
                    song_position: Duration::ZERO,
                },
                RecordingTimelineAnchor {
                    capture_frame: 4,
                    song_position: Duration::from_secs(1),
                },
            ],
        )
        .unwrap();

        let mut reader = hound::WavReader::open(aligned).unwrap();
        assert_eq!(
            reader
                .samples::<f32>()
                .collect::<Result<Vec<_>, _>>()
                .unwrap(),
            vec![1.0, 2.0, 5.0, 6.0]
        );
        assert!(!raw.exists());
    }
}
