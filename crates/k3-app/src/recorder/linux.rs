//! Use the `PipeWire` JACK interface or an already running JACK server. Only
//! recording and mic preview use this graph. The paused ALSA player stays available until
//! the first duplex packet, so a failed connection can safely fall back.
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

use jack::{
    AudioIn, AudioOut, Client, ClientOptions, Control, LatencyType, Port, PortFlags, ProcessScope,
};
use k3_core::DuplexTiming;
use rodio::{cpal, mixer::MixerSource};
use rtrb::{Consumer, Producer, RingBuffer};

use super::{
    AudioPlayer, AudioRecorder, CaptureState, InputStream, Monitor, duplex_clock::DuplexClock,
    packet_sink,
};
use crate::rodio_player::OutputClock;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const QUEUE: usize = 32;
const MAX_FRAMES: usize = 8192;

struct Route {
    inputs: Vec<String>,
    outputs: [String; 2],
}

// PipeWire orders default physical ports first. Never combine a mono mic
// with a second device or record a monitor of the playback bus.
fn channels(ports: Vec<String>) -> Vec<String> {
    let mut ports = ports.into_iter().filter(|p| {
        p.rsplit_once(':')
            .is_some_and(|(_, name)| !name.to_ascii_lowercase().starts_with("monitor"))
    });
    let Some(first) = ports.next() else {
        return vec![];
    };
    let device = first.rsplit_once(':').expect("filtered port").0;
    let second = ports.find(|p| p.rsplit_once(':').is_some_and(|(d, _)| d == device));
    std::iter::once(first).chain(second).collect()
}

impl Route {
    fn default_ports(client: &Client) -> Option<Self> {
        let physical = |direction| {
            channels(client.ports(
                None,
                Some("32 bit float mono audio"),
                PortFlags::IS_PHYSICAL | direction,
            ))
        };
        let inputs = physical(PortFlags::IS_OUTPUT);
        let outputs = physical(PortFlags::IS_INPUT).try_into().ok()?;
        (!inputs.is_empty()).then_some(Self { inputs, outputs })
    }
}

struct Block {
    samples: Vec<f32>,
    capture: Instant,
    missed: super::MissedFrames,
}

struct Render {
    samples: MixerSource,
    clock: Arc<OutputClock>,
    monitor: Option<Monitor>,
    timeline: DuplexClock,
    rate: u32,
    free: Consumer<Vec<f32>>,
    send: Producer<Block>,
    missed: super::MissedFrames,
    last: Option<u32>,
    position: u64,
}

impl Render {
    fn render(
        &mut self,
        ps: &ProcessScope,
        inputs: &[Port<AudioIn>],
        left: &mut [f32],
        right: &mut [f32],
    ) {
        let frames = ps.n_frames();
        let at = ps.last_frame_time();
        if let Some(last) = self.last.replace(at) {
            self.position += u64::from(at.wrapping_sub(last));
        }
        let (capture, output, gap) =
            self.timeline
                .switch(Instant::now(), Some(self.position), u64::from(frames));
        self.missed.clock += gap;
        if let Ok(mut samples) = self.free.pop() {
            let first = inputs[0].as_slice(ps);
            if inputs.len() == 1 {
                samples.clear();
                samples.extend_from_slice(first);
            } else {
                let second = inputs[1].as_slice(ps);
                samples.resize(first.len() * 2, 0.0);
                for ((frame, &l), &r) in samples
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .zip(first)
                    .zip(second)
                {
                    *frame = [l, r];
                }
            }
            // One slot per vector in the pool, so a free vector always
            // implies that there is space in the outgoing queue.
            let _ = self.send.push(Block {
                samples,
                capture,
                missed: std::mem::take(&mut self.missed),
            });
        } else {
            self.missed.pool += u64::from(frames);
        }
        let mic_left = inputs[0].as_slice(ps);
        let mic_right = inputs[inputs.len() - 1].as_slice(ps);
        let mut cursor = self.clock.block(output, self.rate);
        for (i, (l, r)) in left.iter_mut().zip(right).enumerate() {
            cursor.mark_frame();
            let backing = [
                self.samples.next().unwrap_or_default(),
                self.samples.next().unwrap_or_default(),
            ];
            [*l, *r] = match &mut self.monitor {
                Some(monitor) => monitor.mix(backing, [mic_left[i], mic_right[i]]),
                None => backing,
            };
        }
    }
}

enum Job {
    Record(Box<Render>),
    Preview(Box<Monitor>),
}

struct Ports {
    inputs: Vec<Port<AudioIn>>,
    outputs: [Port<AudioOut>; 2],
    start: Consumer<Job>,
    render: Option<Job>,
}

impl jack::ProcessHandler for Ports {
    fn process(&mut self, _: &Client, ps: &ProcessScope) -> Control {
        let [a, b] = &mut self.outputs;
        let left = a.as_mut_slice(ps);
        let right = b.as_mut_slice(ps);
        if self.render.is_none() {
            self.render = self.start.pop().ok();
        }
        if let Some(render) = &mut self.render
            && ps.n_frames() as usize <= MAX_FRAMES
        {
            match render {
                Job::Record(take) => take.render(ps, &self.inputs, left, right),
                Job::Preview(monitor) => {
                    let first = self.inputs[0].as_slice(ps);
                    let last = self.inputs[self.inputs.len() - 1].as_slice(ps);
                    for (i, (l, r)) in left.iter_mut().zip(right).enumerate() {
                        [*l, *r] = monitor.mix([0.0; 2], [first[i], last[i]]);
                    }
                }
            }
        } else {
            left.fill(0.0);
            right.fill(0.0);
        }
        Control::Continue
    }
}

pub(super) struct Graph {
    active: jack::AsyncClient<(), Ports>,
    start: Producer<Job>,
    timing: DuplexTiming,
    links: Vec<(String, String)>,
}

impl Graph {
    fn open() -> Option<(Self, Route)> {
        if std::env::var_os("K3_AUDIO_BACKEND").is_some_and(|v| v == "alsa") {
            return None;
        }
        let (client, _) = Client::new("K3", ClientOptions::NO_START_SERVER).ok()?;
        let route = Route::default_ports(&client)?;
        Some((Self::connect(client, &route).ok()?, route))
    }

    pub(super) fn preview(config: crate::MonitorConfig) -> Option<(Self, crate::MonitorControl)> {
        let (mut graph, _) = Self::open()?;
        let control = graph.start_preview(config)?;
        Some((graph, control))
    }

    fn start_preview(&mut self, config: crate::MonitorConfig) -> Option<crate::MonitorControl> {
        let rate = rodio::SampleRate::new(self.timing.sample_rate)?;
        let monitor = Monitor::new(config, rate);
        let control = monitor.control.clone();
        self.start.push(Job::Preview(Box::new(monitor))).ok()?;
        Some(control)
    }

    pub(super) fn is_connected(&self) -> bool {
        connected(self.active.as_client(), &self.links)
    }

    fn connect(client: Client, route: &Route) -> Result<Self> {
        let mut inputs = Vec::new();
        let mut links = Vec::new();
        for (i, source) in route.inputs.iter().enumerate() {
            let port = client.register_port(&format!("mic_{}", i + 1), AudioIn::default())?;
            links.push((source.clone(), port.name()?));
            inputs.push(port);
        }
        let outputs = [
            client.register_port("left", AudioOut::default())?,
            client.register_port("right", AudioOut::default())?,
        ];
        for (port, sink) in outputs.iter().zip(&route.outputs) {
            links.push((port.name()?, sink.clone()));
        }
        let (start, rx) = RingBuffer::new(1);
        let active = client.activate_async(
            (),
            Ports {
                inputs,
                outputs,
                start: rx,
                render: None,
            },
        )?;
        let client = active.as_client();
        for (from, to) in &links {
            client.connect_ports_by_name(from, to)?;
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        while !connected(client, &links) {
            if Instant::now() >= deadline {
                return Err("JACK ports did not connect".into());
            }
            thread::sleep(Duration::from_millis(5));
        }
        let rate = client.sample_rate();
        let block = client.buffer_size();
        if !(8000..=384_000).contains(&rate) || !(1..=MAX_FRAMES).contains(&(block as usize)) {
            return Err("Unsupported JACK sample rate or quantum".into());
        }
        // Ask the connected device ports for their path latencies. Each
        // value already includes any buffers reported by the graph.
        let latency = |names: &[String], mode| -> Result<u64> {
            let mut max = 0;
            for name in names {
                let port = client.port_by_name(name).ok_or("JACK device disappeared")?;
                max = max.max(port.get_latency_range(mode)?.1);
            }
            if max > rate {
                return Err("Invalid JACK port latency".into());
            }
            Ok(max.into())
        };
        let timing = DuplexTiming {
            sample_rate: rate,
            buffer_frames: block,
            input_latency_frames: latency(&route.inputs, LatencyType::Capture)?,
            output_latency_frames: latency(&route.outputs, LatencyType::Playback)?,
        };
        Ok(Self {
            active,
            start,
            timing,
            links,
        })
    }

    fn run(
        mut self,
        samples: MixerSource,
        clock: Arc<OutputClock>,
        state: CaptureState,
        monitor: Option<Monitor>,
    ) -> Result<Stream> {
        let rate = self.timing.sample_rate;
        let channels = self.links.len() - 2;
        let (mut recycle, free) = RingBuffer::new(QUEUE);
        let (send, mut blocks) = RingBuffer::<Block>::new(QUEUE);
        for _ in 0..QUEUE {
            let mut samples = Vec::with_capacity(channels * MAX_FRAMES);
            samples.resize(channels * self.timing.buffer_frames as usize, 0.0);
            let _ = recycle.push(samples);
        }
        let timeline = DuplexClock::new(
            rate,
            self.timing.input_latency_frames,
            self.timing.output_latency_frames,
        );
        let errors = Arc::clone(&state.stream_error);
        let mut submit = packet_sink(state, channels as u64, rate);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let (ready, rx) = mpsc::sync_channel(1);
        self.start
            .push(Job::Record(Box::new(Render {
                samples,
                clock,
                monitor,
                timeline,
                rate,
                free,
                send,
                missed: super::MissedFrames::default(),
                last: None,
                position: 0,
            })))
            .map_err(|_| "JACK callback unavailable")?;
        let worker = thread::Builder::new()
            .name("K3 JACK".into())
            .spawn(move || {
                let mut ready = Some(ready);
                let mut last = Instant::now();
                let mut check = last;
                let client = self.active.as_client();
                while !stopped.load(Ordering::Acquire) {
                    if check.elapsed() >= Duration::from_millis(250) {
                        if last.elapsed() > Duration::from_secs(1)
                            || client.sample_rate() != rate
                            || !connected(client, &self.links)
                        {
                            if let Ok(mut slot) = errors.lock() {
                                *slot = Some(
                                    "JACK stream stopped or the device configuration changed"
                                        .into(),
                                );
                            }
                            break;
                        }
                        check = Instant::now();
                    }
                    if let Ok(block) = blocks.pop() {
                        last = Instant::now();
                        submit(
                            block.samples.clone(),
                            Some(block.capture),
                            last,
                            block.missed,
                        );
                        let _ = recycle.push(block.samples);
                        if let Some(tx) = ready.take() {
                            let _ = tx.send(());
                        }
                    } else {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
                drop(self.active);
            })?;
        let stream = Stream {
            stop,
            worker: Some(worker),
        };
        rx.recv_timeout(Duration::from_secs(1))?;
        Ok(stream)
    }
}

fn connected(client: &Client, links: &[(String, String)]) -> bool {
    links.iter().all(|(a, b)| {
        client
            .port_by_name(a)
            .is_some_and(|p| p.is_connected_to(b).unwrap_or(false))
    })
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

pub(crate) fn try_start(
    destination: &Path,
    path: &Path,
    shift: i8,
    volume: f32,
    monitoring: crate::MonitorConfig,
) -> Option<(AudioPlayer, AudioRecorder)> {
    let (graph, route) = Graph::open()?;
    start(graph, &route, destination, path, shift, volume, monitoring).ok()
}

fn start(
    graph: Graph,
    route: &Route,
    destination: &Path,
    path: &Path,
    shift: i8,
    volume: f32,
    monitoring: crate::MonitorConfig,
) -> Result<(AudioPlayer, AudioRecorder)> {
    let timing = graph.timing;
    let rate = timing.sample_rate;
    let (mut player, samples, clock) =
        AudioPlayer::duplex(rate).ok_or("Invalid JACK sample rate")?;
    player.set_volume(volume);
    player.load(path, Duration::ZERO, false, shift)?;
    let config = cpal::StreamConfig {
        channels: u16::try_from(route.inputs.len())?,
        sample_rate: rate,
        buffer_size: cpal::BufferSize::Fixed(timing.buffer_frames),
    };
    let label = format!(
        "JACK · {} ({rate} Hz, {} frames, input {}, output {})",
        route.inputs[0],
        timing.buffer_frames,
        timing.input_latency_frames,
        timing.output_latency_frames
    );
    let recorder = AudioRecorder::open_capture(
        destination,
        Some(&player),
        monitoring,
        &config,
        label,
        None,
        move |state, monitor| {
            Ok(InputStream::Jack {
                _stream: graph.run(samples, clock, state, monitor)?,
                timing,
            })
        },
    )?;
    Ok((player, recorder))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_monitors_and_keeps_mono_mics_on_one_device() {
        let list = |s: &str| channels(s.split_whitespace().map(str::to_owned).collect());
        assert_eq!(
            list("sink:monitor_FL mic:capture_MONO usb:capture_FL"),
            ["mic:capture_MONO"]
        );
        assert_eq!(
            list("usb:capture_FL usb:capture_FR usb:capture_AUX"),
            ["usb:capture_FL", "usb:capture_FR"]
        );
        assert_eq!(
            list("sink:monitor_FL sink:monitor_FR"),
            Vec::<String>::new()
        );
    }

    fn test_track(dir: &Path, impulse: bool) -> std::path::PathBuf {
        let path = dir.join("backing.wav");
        let mut w = hound::WavWriter::create(
            &path,
            hound::WavSpec {
                channels: 2,
                sample_rate: 44_100,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for i in 0..88_200 {
            // A single left-channel impulse at 100 ms on the isolated graph.
            w.write_sample(if impulse && i == 8_820 { 2048i16 } else { 0 })
                .unwrap();
        }
        w.finalize().unwrap();
        path
    }

    #[test]
    #[ignore = "requires an isolated JACK dummy driver with a 256 frame period"]
    fn dummy_duplex() {
        assert!(
            std::env::var("JACK_DEFAULT_SERVER")
                .unwrap()
                .starts_with("k3dummy")
        );
        let dir = tempfile::tempdir().unwrap();
        let backing = test_track(dir.path(), false);
        let raw = dir.path().join("raw.wav");
        let (player, recorder) =
            try_start(&raw, &backing, 0, 1.0, crate::MonitorConfig::dry(false)).unwrap();
        recorder.prime(&player);
        player.toggle();
        thread::sleep(Duration::from_millis(300));
        let result = recorder
            .stop_on_timeline(&dir.path().join("dry.wav"))
            .unwrap();
        let t = result.timing.jack.unwrap();
        println!(
            "{} {:?} {:?}",
            result.device, result.duration, result.warning
        );
        assert_eq!(
            (t.input_latency_frames, t.output_latency_frames),
            (256, 512)
        );
        assert_eq!(result.timing.compensation_ms(0), 0);
        assert!(result.warning.is_none());
    }

    #[test]
    #[ignore = "requires the private PipeWire K3TestSource and K3TestSink nodes"]
    fn virtual_preview_hears_input_without_recording() {
        let dir = tempfile::tempdir().unwrap();
        let connect = |name, route: &Route| {
            let (client, _) = Client::new(name, ClientOptions::NO_START_SERVER).unwrap();
            Graph::connect(client, route).unwrap()
        };
        let route = Route {
            inputs: vec![
                "K3TestSink:monitor_FL".into(),
                "K3TestSink:monitor_FR".into(),
            ],
            outputs: [
                "K3TestSource:playback_FR".into(),
                "K3TestSource:playback_FL".into(),
            ],
        };
        let (probe, headphones) = start(
            connect("K3Probe", &route),
            &route,
            &dir.path().join("raw.wav"),
            &test_track(dir.path(), true),
            0,
            1.0,
            crate::MonitorConfig::dry(false),
        )
        .unwrap();
        let mut preview = connect(
            "K3Preview",
            &Route {
                inputs: vec![
                    "K3TestSource:monitor_FL".into(),
                    "K3TestSource:monitor_FR".into(),
                ],
                outputs: [
                    "K3TestSink:playback_FL".into(),
                    "K3TestSink:playback_FR".into(),
                ],
            },
        );
        let control = preview
            .start_preview(crate::MonitorConfig {
                enabled: true,
                level: 100,
                input: crate::MonitorInput::Right,
                preset: k3_core::VocalEffectPreset::Live,
            })
            .unwrap();
        headphones.prime(&probe);
        probe.toggle();
        thread::sleep(Duration::from_millis(450));
        let path = dir.path().join("headphones.wav");
        let result = headphones.stop_on_timeline(&path).unwrap();
        assert!(result.warning.is_none(), "{:?}", result.warning);
        assert!(control.take_meter().input_peak > 0.01);
        let reader = hound::WavReader::open(path).unwrap();
        let rate = reader.spec().sample_rate;
        let audio = reader
            .into_samples::<f32>()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        report_monitor_return(audio.as_chunks::<2>().0, rate, "preview");
    }

    // The probe generates its impulse 100 ms into its own transport. Its
    // aligned recording sees the return through the monitor and both virtual sinks.
    fn report_monitor_return(audio: &[[f32; 2]], rate: u32, mode: &str) {
        let arrival = audio
            .iter()
            .position(|s| s[0].abs() > 0.01 && s[1].abs() > 0.01)
            .expect("no microphone signal in both headphones");
        let offset = i64::try_from(arrival).unwrap() - i64::from(rate / 10);
        let micros = offset * 1_000_000 / i64::from(rate);
        println!("Virtual {mode} return at {rate} Hz: {offset} frames ({micros} us)");
    }

    #[test]
    #[ignore = "requires the private PipeWire K3TestSource and K3TestSink nodes"]
    fn virtual_processed_monitor_keeps_the_second_input_dry() {
        // The probe plays one impulse into input two and records both headphones.
        // Its own monitor stays off so there is no feedback path.
        let dir = tempfile::tempdir().unwrap();
        let probe_dir = tempfile::tempdir().unwrap();
        let open = |name, inputs: [&str; 2], outputs: [&str; 2], root: &Path, impulse, config| {
            let (client, _) = Client::new(name, ClientOptions::NO_START_SERVER).unwrap();
            let route = Route {
                inputs: inputs.map(str::to_owned).into(),
                outputs: outputs.map(str::to_owned),
            };
            let graph = Graph::connect(client, &route).unwrap();
            start(
                graph,
                &route,
                &root.join("raw.wav"),
                &test_track(root, impulse),
                0,
                1.0,
                config,
            )
            .unwrap()
        };
        let (probe, headphones) = open(
            "K3Probe",
            ["K3TestSink:monitor_FL", "K3TestSink:monitor_FR"],
            ["K3TestSource:playback_FR", "K3TestSource:playback_FL"],
            probe_dir.path(),
            true,
            crate::MonitorConfig::dry(false),
        );
        let (player, recorder) = open(
            "K3Voice",
            ["K3TestSource:monitor_FL", "K3TestSource:monitor_FR"],
            ["K3TestSink:playback_FL", "K3TestSink:playback_FR"],
            dir.path(),
            false,
            crate::MonitorConfig {
                enabled: true,
                level: 100,
                input: crate::MonitorInput::Right,
                preset: k3_core::VocalEffectPreset::Live,
            },
        );
        recorder.prime(&player);
        headphones.prime(&probe);
        player.toggle();
        probe.toggle();
        thread::sleep(Duration::from_millis(450));
        let peak = recorder.take_meter().input_peak;
        let read = |capture: AudioRecorder, root: &Path| {
            let path = root.join("aligned.wav");
            let result = capture.stop_on_timeline(&path).unwrap();
            assert!(result.warning.is_none(), "{:?}", result.warning);
            let mut reader = hound::WavReader::open(path).unwrap();
            let rate = reader.spec().sample_rate;
            let data = reader
                .samples::<f32>()
                .collect::<std::result::Result<Vec<_>, _>>()
                .unwrap();
            (rate, data)
        };
        let (rate, dry) = read(recorder, dir.path());
        let (_, wet) = read(headphones, probe_dir.path());
        let dry = dry.as_chunks::<2>().0;
        let wet = wet.as_chunks::<2>().0;
        report_monitor_return(wet, rate, "recording");
        assert!(dry.iter().all(|s| s[0].abs() < 1e-6));
        let dry_peak = dry.iter().map(|s| s[1].abs()).fold(0.0, f32::max);
        assert!((peak - dry_peak).abs() < 1e-6);
        let onset = dry.iter().position(|s| s[1].abs() > 1e-6).unwrap();
        let heard = wet.iter().position(|s| s[0].abs() > 1e-6).unwrap();
        let mut reference = k3_dsp::VocalChain::live(rodio::SampleRate::new(rate).unwrap());
        let count = rate as usize / 5;
        for (raw, actual) in dry[onset..onset + count]
            .iter()
            .zip(&wet[heard..heard + count])
        {
            let expected = reference.process([raw[1]; 2]);
            for (a, b) in actual.iter().zip(expected) {
                assert!((a - b).abs() < 1e-5, "monitor {a} != expected {b}");
            }
        }
        assert!(
            wet[heard + count / 4..heard + count]
                .iter()
                .any(|s| s[1].abs() > 1e-5)
        );
    }

    #[test]
    #[ignore = "requires the private PipeWire K3TestSource and K3TestSink nodes"]
    fn virtual_duplex() {
        let dir = tempfile::tempdir().unwrap();
        let path = test_track(dir.path(), true);
        let mut route = Route {
            inputs: vec!["K3TestSource:monitor_FL".into()],
            outputs: [
                "K3TestSink:playback_FL".into(),
                "K3TestSink:playback_FR".into(),
            ],
        };
        for loopback in [false, true] {
            if loopback {
                route.inputs = vec![
                    "K3TestSink:monitor_FL".into(),
                    "K3TestSink:monitor_FR".into(),
                ];
            }
            let (client, _) = Client::new(
                "K3Test",
                ClientOptions::NO_START_SERVER | ClientOptions::USE_EXACT_NAME,
            )
            .unwrap();
            let graph = Graph::connect(client, &route).unwrap();
            let timing = graph.timing;
            let raw = dir.path().join("mic.wav");
            let dry = dir.path().join("dry.wav");
            let (player, recorder) = start(
                graph,
                &route,
                &raw,
                &path,
                0,
                1.0,
                crate::MonitorConfig::dry(false),
            )
            .unwrap();
            recorder.prime(&player);
            assert!(player.start.output.get().is_none());
            player.toggle();
            thread::sleep(Duration::from_millis(400));
            let result = recorder.stop_on_timeline(&dry).unwrap();
            println!(
                "{} {:?} {:?}",
                result.device, result.duration, result.warning
            );
            assert!(result.warning.is_none());
            assert_eq!(result.timing.jack, Some(timing));
            assert!(result.timing.asio.is_none() && result.timing.timeline_aligned);
            assert_eq!(result.timing.compensation_ms(0), 0);
            assert!(
                (Duration::from_millis(300)..Duration::from_millis(550)).contains(&result.duration)
            );
            let mut reader = hound::WavReader::open(dry).unwrap();
            assert_eq!(reader.spec().sample_rate, timing.sample_rate);
            assert_eq!(usize::from(reader.spec().channels), route.inputs.len());
            let data = reader
                .samples::<f32>()
                .collect::<std::result::Result<Vec<_>, _>>()
                .unwrap();
            if loopback {
                let index = data
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .position(|f| f[0].abs() > 0.01)
                    .unwrap();
                let offset = index.abs_diff(timing.sample_rate as usize / 10);
                println!("Virtual loopback offset: {offset} frames");
                assert!(offset <= timing.buffer_frames as usize * 2 + 2);
                assert!(
                    data.as_chunks::<2>()
                        .0
                        .iter()
                        .all(|f| f[1].abs() < f32::EPSILON)
                );
            } else {
                assert!(data.iter().all(|v| v.abs() < f32::EPSILON));
            }
        }
    }
}
