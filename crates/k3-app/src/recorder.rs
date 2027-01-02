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

use crate::{
    AudioPlayer, MonitorConfig, MonitorControl, MonitorTap,
    audio_config::{self, Endpoint, RecordingRoute},
    monitor::Monitor,
    rodio_player::{PlaybackStart, StreamEpoch},
};

#[cfg(windows)]
mod asio;
#[cfg(any(windows, test))]
mod asio_route;
#[cfg(windows)]
pub(crate) use asio::try_start as try_duplex;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::try_start as try_duplex;
mod calibration;
#[cfg(any(windows, target_os = "linux", test))]
mod duplex_clock;
mod timeline;
pub use calibration::{Calibration, CalibrationError, calibrate_recording_route};
use timeline::{CaptureLog, Change, Stamp};

const WRITER_QUEUE_DEPTH: usize = 64;

/// Frame counts pass through the duplex queue with the next good block.
#[derive(Clone, Copy, Default)]
struct MissedFrames {
    clock: u64,
    pool: u64,
}

#[derive(Default)]
struct CaptureLoss {
    clock: AtomicU64,
    pool: AtomicU64,
    writer: AtomicU64,
}

impl CaptureLoss {
    fn total(&self) -> u64 {
        self.clock.load(Ordering::Relaxed)
            + self.pool.load(Ordering::Relaxed)
            + self.writer.load(Ordering::Relaxed)
    }

    fn warning(&self, error: Option<String>) -> Option<String> {
        if self.total() == 0 {
            return error;
        }
        let reason = format!(
            "Dropped recording frames (device clock {}, capture queue {}, disk queue {})",
            self.clock.load(Ordering::Relaxed),
            self.pool.load(Ordering::Relaxed),
            self.writer.load(Ordering::Relaxed),
        );
        Some(match error {
            Some(error) => format!("{reason}. {error}"),
            None => reason,
        })
    }
}

enum WriterMessage {
    Samples(Vec<f32>, Stamp),
    Finish,
}

// Estimate frame zero from several packets, never from microphone amplitudes.
// The callback is the sole writer. Stop reads these only after closing the stream.
const CLOCK_PACKETS: usize = 9;
#[derive(Default)]
struct CaptureTimes {
    estimates: [OnceLock<Instant>; CLOCK_PACKETS],
    packets: AtomicU64,
    stop: OnceLock<Instant>,
    drained: AtomicBool,
}

impl CaptureTimes {
    fn median(&self) -> Option<Instant> {
        let mut times: Vec<_> = self
            .estimates
            .iter()
            .filter_map(OnceLock::get)
            .copied()
            .collect();
        times.sort_unstable();
        times.get(times.len() / 2).copied()
    }
}

// Keep packets captured before a pause even when delivered after the command.
// The timeline trims any packet straddling the actual pause boundary.
struct PauseGate {
    origin: Instant,
    cutoff_ns: AtomicU64,
}

impl Default for PauseGate {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
            cutoff_ns: AtomicU64::new(u64::MAX),
        }
    }
}

impl PauseGate {
    fn elapsed_ns(&self, time: Instant) -> u64 {
        u64::try_from(time.saturating_duration_since(self.origin).as_nanos())
            .unwrap_or(u64::MAX - 1)
    }

    fn set(&self, at: Option<Instant>) {
        self.cutoff_ns.store(
            at.map_or(u64::MAX, |time| self.elapsed_ns(time)),
            Ordering::Release,
        );
    }

    fn skips(&self, time: Instant) -> bool {
        let cutoff = self.cutoff_ns.load(Ordering::Acquire);
        cutoff != u64::MAX && self.elapsed_ns(time) >= cutoff
    }
}

struct CaptureState {
    epoch: Option<StreamEpoch>,
    first_capture: Arc<CaptureTimes>,
    sender: SyncSender<WriterMessage>,
    loss: Arc<CaptureLoss>,
    captured_samples: Arc<AtomicU64>,
    pause: Arc<PauseGate>,
    stream_error: Arc<Mutex<Option<String>>>,
}

pub struct RecordingSummary {
    pub timing: RecordingTiming,
    pub device: String,
    pub duration: Duration,
    pub warning: Option<String>,
}

fn packet_origin(
    epoch: Option<StreamEpoch>,
    now: Instant,
    timestamp: cpal::InputStreamTimestamp,
    frames: u64,
    rate: u32,
) -> Option<Instant> {
    if let Some(anchor) = epoch {
        let capture = anchor.translate(timestamp.capture)?;
        let age = now.checked_duration_since(capture)?;
        if age > Duration::from_secs(1) {
            return None;
        }
        return capture.checked_sub(frame_duration(frames, rate));
    }
    capture_time(now, timestamp, frames, rate)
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
        let rounded = |span: Duration| i32::try_from((span.as_micros() + 500) / 1000).ok();
        let forward = rounded(to.saturating_duration_since(from))?;
        let backward = rounded(from.saturating_duration_since(to))?;
        Some(forward - backward)
    };
    // Round the end-to-end interval once, even when the command falls between frames.
    let before = capture.zip(command).and_then(signed_ms);
    let total = capture.zip(output).and_then(signed_ms);
    RecordingTiming {
        capture_to_play_command_ms: before,
        play_command_to_output_ms: total
            .zip(before)
            .and_then(|(ms, pre)| ms.checked_sub(pre))
            .or_else(|| command.zip(output).and_then(signed_ms)),
        device_correction_ms: Some(0),
        timeline_aligned: false,
        asio: None,
        jack: None,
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

enum InputStream {
    Cpal {
        _stream: cpal::Stream,
    },
    #[cfg(windows)]
    Asio {
        _stream: asio::Stream,
        timing: k3_core::AsioTiming,
    },
    #[cfg(target_os = "linux")]
    Jack {
        _stream: linux::Stream,
        timing: k3_core::DuplexTiming,
    },
}

/// 从默认输入设备采集音频，并在专用线程中写入 float WAV。
///
/// 音频设备回调不会执行文件系统 I/O。
pub struct AudioRecorder {
    first_capture: Arc<CaptureTimes>,
    playback_start: Option<Arc<PlaybackStart>>,
    route: Option<RecordingRoute>,
    correction_ms: i32,
    stream: InputStream,
    sender: SyncSender<WriterMessage>,
    writer: JoinHandle<Result<CaptureLog, String>>,
    changes: Vec<Change>,
    loss: Arc<CaptureLoss>,
    stream_error: Arc<Mutex<Option<String>>>,
    device: String,
    sample_rate: u32,
    channels: u16,
    destination: PathBuf,
    monitor_control: Option<MonitorControl>,
    captured_samples: Arc<AtomicU64>,
    pause: Arc<PauseGate>,
}

/// Inspects the default endpoints without opening audio streams.
#[must_use]
pub fn default_recording_route() -> Option<RecordingRoute> {
    let host = cpal::default_host();
    let input = host.default_input_device()?;
    let output = host.default_output_device()?;
    let mic = Endpoint::new(&input, &input_config(&input).ok()?.config())?;
    let config = output.default_output_config().ok()?;
    let endpoint = Endpoint::new(&output, &config.config())?;
    let endpoint = if config.sample_format() == SampleFormat::F32 {
        endpoint.render_clock(None)
    } else {
        endpoint
    };
    Some(mic.paired_with(&endpoint))
}

fn spool_capture(
    mut writer: hound::WavWriter<std::io::BufWriter<fs::File>>,
    receiver: &mpsc::Receiver<WriterMessage>,
    channels: u16,
) -> Result<CaptureLog, String> {
    let mut log = CaptureLog::default();
    while let Ok(WriterMessage::Samples(samples, stamp)) = receiver.recv() {
        let frames = samples.len() / usize::from(channels);
        for sample in samples {
            writer
                .write_sample(sample)
                .map_err(|error| error.to_string())?;
        }
        log.push(stamp, frames as u64);
    }
    writer.finalize().map_err(|error| error.to_string())?;
    Ok(log)
}

impl AudioRecorder {
    pub(crate) fn calibrate(&mut self, corrections: &std::collections::BTreeMap<String, i32>) {
        self.correction_ms = self
            .route
            .as_ref()
            .and_then(|route| corrections.get(&route.key))
            .copied()
            .unwrap_or(0)
            .clamp(-1000, 1000);
    }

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
        Self::start_configured(
            destination,
            monitor_player,
            MonitorConfig::dry(monitor_enabled),
        )
    }

    pub(crate) fn start_configured(
        destination: &Path,
        monitor_player: Option<&AudioPlayer>,
        monitoring: MonitorConfig,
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
        let route = Endpoint::new(&device, &config)
            .zip(monitor_player.and_then(AudioPlayer::endpoint))
            .map(|(mic, output)| mic.paired_with(output));
        Self::open_capture(
            destination,
            monitor_player,
            monitoring,
            &config,
            format!(
                "{device_name} ({} Hz, {} ch, {sample_format})",
                config.sample_rate, config.channels
            ),
            route,
            |state, monitor| {
                let monitor = monitor_player.zip(monitor).map(|(player, monitor)| {
                    player.attach_monitor(
                        config.channels,
                        monitor,
                        audio_config::monitor_prefill_ms(),
                    )
                });
                let stream = build_stream(
                    &device,
                    &config,
                    sample_format,
                    InputMode::Capture(state),
                    monitor,
                )?;
                stream.play()?;
                Ok(InputStream::Cpal { _stream: stream })
            },
        )
    }

    fn open_capture(
        destination: &Path,
        monitor_player: Option<&AudioPlayer>,
        monitoring: MonitorConfig,
        config: &cpal::StreamConfig,
        device: String,
        route: Option<RecordingRoute>,
        start: impl FnOnce(CaptureState, Option<Monitor>) -> Result<InputStream, Box<dyn Error>>,
    ) -> Result<Self, Box<dyn Error>> {
        let channels = config.channels;
        let sample_rate = config.sample_rate;
        let rate = rodio::SampleRate::new(sample_rate).ok_or("invalid capture sample rate")?;
        let monitor = monitor_player.map(|_| Monitor::new(monitoring, rate));
        let monitor_control = monitor.as_ref().map(|m| m.control.clone());
        let spec = hound::WavSpec {
            channels,
            sample_rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let writer = hound::WavWriter::create(destination, spec)?;
        let (sender, receiver) = mpsc::sync_channel(WRITER_QUEUE_DEPTH);
        let writer_thread = thread::spawn(move || spool_capture(writer, &receiver, channels));

        let loss = Arc::new(CaptureLoss::default());
        let captured_samples = Arc::new(AtomicU64::new(0));
        let pause = Arc::new(PauseGate::default());
        let stream_error = Arc::new(Mutex::new(None));
        let first_capture = Arc::new(CaptureTimes::default());
        let stream = match start(
            CaptureState {
                epoch: monitor_player.and_then(AudioPlayer::epoch),
                first_capture: Arc::clone(&first_capture),
                sender: sender.clone(),
                loss: Arc::clone(&loss),
                captured_samples: Arc::clone(&captured_samples),
                pause: Arc::clone(&pause),
                stream_error: Arc::clone(&stream_error),
            },
            monitor,
        ) {
            Ok(stream) => stream,
            Err(error) => {
                if let Some(control) = &monitor_control {
                    control.close();
                }
                let _ = sender.send(WriterMessage::Finish);
                let _ = writer_thread.join();
                let _ = fs::remove_file(destination);
                return Err(error);
            }
        };
        Ok(Self {
            first_capture,
            route,
            correction_ms: 0,
            playback_start: monitor_player.map(|player| Arc::clone(&player.start)),
            stream,
            sender,
            writer: writer_thread,
            changes: Vec::new(),
            loss,
            stream_error,
            device,
            sample_rate,
            channels,
            destination: destination.to_path_buf(),
            monitor_control,
            captured_samples,
            pause,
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

    pub(crate) fn take_meter(&self) -> crate::VocalMeter {
        let mut meter = self
            .monitor_control
            .as_ref()
            .map(MonitorControl::take_meter)
            .unwrap_or_default();
        meter.capture_frames_lost = self.loss.total();
        meter
    }

    pub fn set_monitoring(&self, enabled: bool) {
        if let Some(control) = &self.monitor_control {
            control.set_enabled(enabled);
        }
    }

    /// Prime both streams while the backing is paused. An open but silent
    /// microphone is ready as soon as packets arrive, regardless of amplitude.
    pub(crate) fn prime(&self, player: &AudioPlayer) {
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if player.output_ready() && self.first_capture.packets.load(Ordering::Acquire) >= 3 {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// Record pause, resume and seek boundaries on the same clock as frame zero.
    pub fn mark_transport(&mut self, player: Option<&AudioPlayer>, position: Option<Duration>) {
        let now = Instant::now();
        let at = player
            .and_then(AudioPlayer::presentation_cursor)
            .filter(|time| *time >= now && *time <= now + Duration::from_secs(1))
            .unwrap_or(now);
        self.changes.push(Change { at, position });
        self.pause.set(position.is_none().then_some(at));
    }

    /// 暂停或继续把麦克风样本写入当前 take；实时监听不受影响。
    pub fn set_paused(&self, paused: bool) {
        self.pause.set(paused.then(Instant::now));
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
        self.finish(None)
    }

    /// Finalize a synchronized dry recording on the backing timeline.
    ///
    /// # Errors
    ///
    /// Returns an error if playback never started, or the WAV cannot be saved.
    pub fn stop_on_timeline(self, destination: &Path) -> Result<RecordingSummary, Box<dyn Error>> {
        self.finish(Some(destination))
    }

    fn finish(self, destination: Option<&Path>) -> Result<RecordingSummary, Box<dyn Error>> {
        let stop = Instant::now();
        // Give the stream a chance to deliver the last in-flight capture packet.
        // The output is cropped at the original stop time, never at callback arrival.
        if destination.is_some() {
            let _ = self.first_capture.stop.set(stop);
            while stop.elapsed() < Duration::from_millis(500)
                && !self.first_capture.drained.load(Ordering::Acquire)
            {
                thread::sleep(Duration::from_millis(1));
            }
        }
        let (asio, jack) = match &self.stream {
            InputStream::Cpal { .. } => (None, None),
            #[cfg(windows)]
            InputStream::Asio { timing, .. } => (Some(*timing), None),
            #[cfg(target_os = "linux")]
            InputStream::Jack { timing, .. } => (None, Some(*timing)),
        };
        drop(self.stream);
        if let Some(control) = &self.monitor_control {
            control.close();
        }
        self.sender.send(WriterMessage::Finish)?;
        drop(self.sender);
        let log = self
            .writer
            .join()
            .map_err(|_| "recording writer thread panicked")?
            .map_err(|error| format!("cannot finalize recording: {error}"))?;
        if log.frames == 0 && destination.is_none() {
            let _ = fs::remove_file(&self.destination);
            return Err("microphone produced no audio samples".into());
        }

        let mut duration = frame_duration(log.frames, self.sample_rate);
        let stream_error = self
            .stream_error
            .lock()
            .map_err(|_| "recording error state is poisoned")?
            .take();
        let mut warning = self.loss.warning(stream_error);
        let mut timing =
            recording_timing(self.first_capture.median(), self.playback_start.as_deref());
        timing.asio = asio;
        timing.jack = jack;
        timing.device_correction_ms = Some(self.correction_ms);
        if let Some(path) = destination {
            let zero = self
                .playback_start
                .as_deref()
                .and_then(|s| timeline::start_time(s, asio.is_some() || jack.is_some()))
                .ok_or("recording has no playback start time")?;
            duration = timeline::place(&self.destination, path, &log, zero, &self.changes, stop)?;
            timing.timeline_aligned = true;
            if log.frames == 0 && warning.is_none() {
                warning =
                    Some("No microphone packets received; the dry track contains silence".into());
            }
        }
        Ok(RecordingSummary {
            timing,
            device: self.device,
            duration,
            warning,
        })
    }
}

enum InputMode {
    Capture(CaptureState),
    Preview(Arc<Mutex<Option<String>>>),
}

enum PreviewStream {
    #[cfg(target_os = "linux")]
    Jack(linux::Graph),
    Cpal {
        _input: cpal::Stream,
        output: Box<AudioPlayer>,
        errors: Arc<Mutex<Option<String>>>,
    },
}

/// A live mic path independent of song playback. No writer or recording timeline.
pub(crate) struct MicPreview {
    stream: PreviewStream,
    pub(crate) control: MonitorControl,
}

impl MicPreview {
    pub(crate) fn open(config: MonitorConfig) -> Result<Self, Box<dyn Error>> {
        #[cfg(target_os = "linux")]
        if let Some((graph, control)) = linux::Graph::preview(config) {
            return Ok(Self {
                stream: PreviewStream::Jack(graph),
                control,
            });
        }
        let device = cpal::default_host()
            .default_input_device()
            .ok_or("no default audio input device is available")?;
        let supported = input_config(&device)?;
        let mut settings = supported.config();
        settings.buffer_size = audio_config::input_buffer_size(supported.buffer_size());
        let rate =
            rodio::SampleRate::new(settings.sample_rate).ok_or("invalid microphone sample rate")?;
        let monitor = Monitor::new(config, rate);
        let control = monitor.control.clone();
        let output = Box::new(AudioPlayer::open_output()?);
        let tap = output.attach_monitor(
            settings.channels,
            monitor,
            audio_config::monitor_prefill_ms(),
        );
        let errors = Arc::default();
        let input = build_stream(
            &device,
            &settings,
            supported.sample_format(),
            InputMode::Preview(Arc::clone(&errors)),
            Some(tap),
        )?;
        input.play()?;
        Ok(Self {
            stream: PreviewStream::Cpal {
                _input: input,
                output,
                errors,
            },
            control,
        })
    }

    pub(crate) fn error(&self) -> Option<String> {
        match &self.stream {
            #[cfg(target_os = "linux")]
            PreviewStream::Jack(graph) => {
                (!graph.is_connected()).then(|| "JACK microphone preview disconnected".into())
            }
            PreviewStream::Cpal { output, errors, .. } => output
                .take_stream_error()
                .or_else(|| errors.lock().ok()?.take()),
        }
    }
}

fn build_stream(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: SampleFormat,
    state: InputMode,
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
    state: InputMode,
    mut monitor: Option<MonitorTap>,
) -> Result<cpal::Stream, Box<dyn Error>>
where
    T: Sample + SizedSample + Copy,
    f32: FromSample<T>,
{
    let rate = config.sample_rate;
    let (epoch, error_state, mut submit) = match state {
        InputMode::Capture(state) => (
            state.epoch,
            Arc::clone(&state.stream_error),
            Some(packet_sink(state, u64::from(config.channels), rate)),
        ),
        InputMode::Preview(errors) => (None, errors, None),
    };
    Ok(device.build_input_stream(
        config,
        move |data: &[T], info| {
            if data.is_empty() {
                return;
            }
            let Some(submit) = &mut submit else {
                if let Some(monitor) = &mut monitor {
                    monitor.send_typed(data);
                }
                return;
            };
            let arrival = Instant::now();
            let capture = packet_origin(epoch, arrival, info.timestamp(), 0, rate);
            let samples: Vec<f32> = data.iter().copied().map(f32::from_sample).collect();
            if let Some(monitor) = &mut monitor {
                monitor.send(&samples);
            }
            submit(samples, capture, arrival, MissedFrames::default());
        },
        move |error| {
            if let Ok(mut state) = error_state.lock() {
                *state = Some(error.to_string());
            }
        },
        None,
    )?)
}

// Keep pause boundaries, dropped packets and stop draining identical for
// both device backends. Only the timestamp source differs.
fn packet_sink(
    state: CaptureState,
    channels: u64,
    rate: u32,
) -> impl FnMut(Vec<f32>, Option<Instant>, Instant, MissedFrames) {
    let CaptureState {
        first_capture,
        sender,
        loss,
        captured_samples,
        pause,
        ..
    } = state;
    let mut collected = 0;
    let mut lost_frames = 0;
    let mut resumed = false;
    move |samples, capture, arrival, skipped| {
        if skipped.clock != 0 || skipped.pool != 0 {
            lost_frames += skipped.clock + skipped.pool;
            collected = CLOCK_PACKETS;
            loss.clock.fetch_add(skipped.clock, Ordering::Relaxed);
            loss.pool.fetch_add(skipped.pool, Ordering::Relaxed);
        }
        let stamp = Stamp {
            capture,
            arrival,
            lost_frames,
            resumed,
        };
        if pause.skips(capture.unwrap_or(arrival)) {
            if first_capture.stop.get().is_some() {
                first_capture.drained.store(true, Ordering::Release);
            }
            collected = CLOCK_PACKETS;
            resumed = true;
            lost_frames = 0;
            return;
        }
        let sample_count = u64::try_from(samples.len()).unwrap_or(u64::MAX);
        match sender.try_send(WriterMessage::Samples(samples, stamp)) {
            Ok(()) => {
                resumed = false;
                lost_frames = 0;
                if collected < CLOCK_PACKETS
                    && let Some(time) = capture.and_then(|at| {
                        at.checked_sub(frame_duration(
                            captured_samples.load(Ordering::Relaxed) / channels,
                            rate,
                        ))
                    })
                {
                    let _ = first_capture.estimates[collected].set(time);
                    collected += 1;
                }
                captured_samples.fetch_add(sample_count, Ordering::Relaxed);
                first_capture.packets.fetch_add(1, Ordering::Release);
                if let Some(stop) = first_capture.stop.get() {
                    let end = capture.map_or(arrival, |at| {
                        at + frame_duration(sample_count / channels, rate)
                    });
                    if end >= *stop {
                        first_capture.drained.store(true, Ordering::Release);
                    }
                }
            }
            Err(TrySendError::Full(_)) => {
                collected = CLOCK_PACKETS;
                lost_frames += sample_count / channels;
                loss.writer
                    .fetch_add(sample_count / channels, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }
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
    fn separate_loss_counts_preserve_the_total_gap_on_the_next_packet() {
        use super::{CaptureLoss, CaptureState, MissedFrames, WriterMessage, packet_sink};
        use std::sync::{Arc, mpsc};
        let (sender, receiver) = mpsc::sync_channel(1);
        let loss = Arc::new(CaptureLoss::default());
        let state = CaptureState {
            first_capture: Arc::default(),
            epoch: None,
            sender,
            loss: Arc::clone(&loss),
            captured_samples: Arc::default(),
            pause: Arc::default(),
            stream_error: Arc::default(),
        };
        let mut submit = packet_sink(state, 2, 48_000);
        let now = Instant::now();
        submit(vec![0.0; 8], None, now, MissedFrames::default());
        assert!(loss.warning(None).is_none());
        submit(
            vec![0.0; 8],
            None,
            now,
            MissedFrames {
                clock: 128,
                pool: 64,
            },
        );
        let _ = receiver.recv().unwrap();
        submit(vec![0.0; 8], None, now, MissedFrames::default());
        let WriterMessage::Samples(_, stamp) = receiver.recv().unwrap() else {
            panic!()
        };
        assert_eq!(stamp.lost_frames, 196);
        assert_eq!(loss.total(), 196);
        let message = loss.warning(Some("device offline".into())).unwrap();
        assert!(message.contains("device clock 128, capture queue 64, disk queue 4"));
        assert!(message.contains("device offline"));
    }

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
    fn pause_gate_retains_in_flight_packets_until_the_output_boundary() {
        let gate = super::PauseGate::default();
        let boundary = gate.origin + Duration::from_millis(20);
        gate.set(Some(boundary));
        assert!(!gate.skips(gate.origin + Duration::from_millis(19)));
        assert!(gate.skips(boundary));
        gate.set(None);
        assert!(!gate.skips(boundary + Duration::from_secs(1)));
    }

    #[test]
    fn shared_clock_ignores_stale_callback_times_and_rejects_startup_outliers() {
        let now = Instant::now();
        let epoch = super::StreamEpoch {
            device: StreamInstant::new(10, 0),
            process: now,
        };
        let times = super::CaptureTimes::default();
        assert_eq!(times.median(), None);
        for (slot, frame) in [45, 10, 20, 30, 40].into_iter().enumerate() {
            let packet = InputStreamTimestamp {
                callback: StreamInstant::new(0, 0),
                capture: epoch.device.add(Duration::from_millis(frame)).unwrap(),
            };
            let origin = super::packet_origin(
                Some(epoch),
                now + Duration::from_millis(100),
                packet,
                u64::try_from(slot).unwrap() * 480,
                48000,
            )
            .unwrap();
            times.estimates[slot].set(origin).unwrap();
        }
        assert_eq!(times.median(), Some(now));
        let start = PlaybackStart::default();
        start
            .command
            .set(now + Duration::from_micros(6600))
            .unwrap();
        start
            .output
            .set(now + Duration::from_micros(16200))
            .unwrap();
        assert_eq!(
            recording_timing(times.median(), Some(&start)).compensation_ms(0),
            16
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
