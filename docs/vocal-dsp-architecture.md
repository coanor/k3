# Live vocal DSP in K3

**Design baseline at `0763c88`.** Let a singer hear the selected
vocal effect while recording. Keep the original microphone channels available
for later remixes. REAPER can provide a listening reference. K3 needs no plugin
host or external audio application.

Use one stereo processor per audio stream. On ASIO and JACK, process the
microphone in the same callback that fills the output buffer. Only independent
input and output callbacks need a monitor queue. A separate processor renders
the saved take from the aligned dry track.

## Implementation status

The first implementation uses [`k3-dsp`](../crates/k3-dsp/src/lib.rs) for
all six presets. [Live](../crates/k3-dsp/src/live.rs) adds an 80 Hz high-pass
filter, a 2 dB presence boost at 3 kHz, linked compression, and a high-band
detector for de-essing before the Studio room. These settings are starting
points for listening tests. The original presets keep their existing sound.

The desktop [Custom FX editor](../crates/k3-gui/src/app/vocal_fx.rs)
adds a configurable chain based on Live. The [custom processor](../crates/k3-dsp/src/live/custom.rs)
applies input gain, linked downward expansion, warmth EQ, the high-pass
and presence filters, compression and de-essing, Studio room and echo,
then a stereo sample-peak limiter. Bypass returns the original frame and
adds no render tail. Headphone gain, mix balance and final mix peak control
remain downstream.

The preview control thread computes coefficients at the negotiated rate.
A triple buffer publishes the latest complete parameter set to the audio
reader. The reader can skip intermediate edits while crossfading over
10 ms. Both filter paths feed one set of room and delay lines during the
transition. Refreshing a custom preview requires no device reopen, lock
or allocation in the callback. Switching between a built-in and Custom
still replaces the preview stream.

Named presets live in GUI settings. A custom take stores the full
`{"custom": {...}}` value in `effect_preset`. Render reuse compares the
whole value. Replacing a named preset cannot change an existing mix.
Older K3 builds that only accept string presets cannot open projects
containing custom takes.

The design below records the initial proposal. The shipped interface differs
in these ways.

* Device selection belongs to the audio backend. The processor only receives
  the negotiated sample rate and stereo frames. A mono microphone supplies
  both lanes. A wider stream supplies its first pair. No hardware monitoring
  feature is required. [Windows ASIO selection](../crates/k3-app/src/recorder/asio_route.rs)
  requires a unique driver name match for both default endpoints, one or two
  inputs, and stereo output. Other configurations use the Windows defaults.
* Desktop mic preview is opt-in and independent of the saved recording
  preference. It can run with the transport paused or playing. It owns
  a JACK graph on Linux when available, otherwise a CPAL input and output.
  It never creates a recording or starts a disk writer. Changing input or
  built-in preset reopens preview. Recording and calibration release it first.
* Mic preview, [`MonitorConfig`](../crates/k3-app/src/monitor.rs) and the
  saved take share one preset. Capture snapshots it even with monitoring
  disabled. Both processors receive the routed dry samples before level
  adjustments. The TUI starts with monitoring disabled. Input selection
  only affects monitoring. Offline mixes retain automatic routing.
* GUI and library settings store `recording.default_effect`. Older settings
  with `recording.monitor_effect` use that value on load so the next mix
  matches the auditioned sound. Each saved take retains its own preset.
* [`begin_capture_with_monitor`](../crates/k3-app/src/session_playback.rs)
  prepares one chain at the negotiated capture rate. Preset constructors
  take a nonzero rate. All current processors have zero lookahead.
* The control handle ramps level changes. Mute cuts the voice immediately
  and invalidates buffered audio and effect state. Re-enabling fades in
  new samples. Presets stay fixed during a take. The custom limiter acts
  on the vocal before mix gain. The real-time audit below remains open.

The GUI samples atomic peaks every 50 ms. The selected mic feeds the input
meter before mute and processing. The compressor reports its gain separately
from the gate, limiter and monitor volume. Stream counters distinguish monitor
starvation or overflow from lost recording frames. Capture diagnostics split
the latter by device clock discontinuities, an empty capture pool and a full
writer queue. The next packet still carries the total gap for timeline repair.

JACK and ASIO compute the playback time origin once per block and carry
fractional nanoseconds between frames. JACK reserves capture storage before
starting. CPAL still allocates dry packets. With split clocks the monitor tap
publishes complete batches. After each starvation the consumer reserves
one more packet of input, up to 20 ms, without reducing a larger configured
prefill. Muting resets the prefill.

On Linux, [`scripts/verify-monitor.sh 128`](../scripts/verify-monitor.sh)
runs release tests on a private PipeWire server with two virtual sinks.
The JACK probe sends an impulse into input two, compares the stereo return
with the offline processor and reports the first audible return in frames
and microseconds for preview and recording. This interval includes virtual
routing. Physical round-trip latency requires a hardware loopback.

## Where the audio goes

```text
Microphone at device rate
  ├─ all input channels + timestamps → dry writer → timeline → dry take
  └─ fixed input route → [queue only for split clocks] → live VocalChain
                                                         ↓ monitor level
                                      playback track → sum → device

Dry take → input route → fresh VocalChain → saved vocal gain → processed vocal
                                                                 ↓
Accompaniment → key shift → rate conversion → backing gain ────→ sum → peak control → mix
```

The processed vocal includes the direct voice and the effects. An optional
vocal stem would tap this point before the accompaniment. The first release
keeps the existing dry and mix files. Rendering a stem later cannot reproduce
headphone volume, a live track switch, or a discarded rehearsal during pause.
Recording the exact live output would require a separate capture path.

## Decision 1. Choose the transport by clock

At the baseline, [begin_capture](../crates/k3-app/src/session_playback.rs) tried
[ASIO](../crates/k3-app/src/recorder/asio.rs) on Windows or
[JACK](../crates/k3-app/src/recorder/linux.rs) on Linux. Both callbacks sent
samples to `MonitorTap` only after obtaining a free recording buffer. Both
then pulled the Rodio mixer. When the worker stopped returning buffers, the
callback also stopped feeding the monitor.

Three designs preserve a dry branch and reuse the same effect code.

| Design | Shared clock | Split clocks | Integration cost |
| --- | --- | --- | --- |
| A. Process after a queue everywhere | Existing prefill can delay the voice | Consumer can handle gaps before DSP | Smallest change to Rodio |
| B. Direct duplex, queued fallback | Uses current frame even if the dry pool is empty | Uses A's consumer | Changes two backend loops and monitor setup |
| C. Process on input, queue processed frames | Same callback if the queue drains immediately | Drops can discard processed tails | Adds a queue to duplex and DSP work to capture |

Choose B. C makes a live processed tap convenient, but a duplex callback
would enqueue and dequeue its own output. Keep C's whole-frame transfer for
the split route. Never attach a Rodio monitor source to a direct route.

An isolated impulse probe compared these designs using the current Ktv
effect at 48 kHz. Each simulated callback supplied one stereo block before
pulling an equal number of frames. A used the existing native 5 ms prefill.
B processed each frame directly. C enqueued one processed block and drained
it immediately. The table gives the zero-based index of the first output
signal. All five runs agreed. After alignment, the overlapping samples
matched the offline processor exactly, including the decay.

| Frames per block | A | B | C |
| ---: | ---: | ---: | ---: |
| 64 | 192 | 0 | 0 |
| 128 | 128 | 0 | 0 |
| 256 | 0 | 0 | 0 |

The queue starts once it holds 240 frames. With 64-frame blocks, the first
three reads return silence because the fourth write crosses that threshold.
Reducing prefill can remove this delay on duplex devices, but still requires
the redundant queue. The probe excludes drivers, scheduling, and decoding.

### Shared clock

Read the driver inputs while the callback owns them. Copy all channels to
the existing recording pool when a block is available. Route the voice
directly from the driver inputs, even on pool exhaustion. Keep the existing
missed-frame accounting for the dry track. Advance `OutputClock::set_frame`
before pulling each stereo backing frame. Add the processed monitor exactly
once after that pull. Leave the player volume on the backing path.

[DuplexClock](../crates/k3-app/src/recorder/duplex_clock.rs) already relates
input and output to one frame index. Preserve its reported device latencies.
Keep the first presented backing frame as time zero, including leading silence.
Neither monitor prefill nor reverb pre-delay belongs in
[RecordingTiming::compensation_ms](../crates/k3-core/src/project.rs).

### Split clocks

Keep CPAL input and the existing timed output, including Windows WASAPI,
or the fallback Rodio sink. Replace the scalar monitor ring with a bounded
`rtrb` queue of stereo frames. The producer routes complete frames. The
consumer runs DSP at capture rate and advertises two channels to Rodio.
One call to `next` computes both samples and caches the right sample for
the next call. Never change gain, mute, or configuration between those calls.

* Start in `Priming`. Emit silence until the configured prefill is available.
  In `Playing`, consume one frame at a time. On starvation, count the gap,
  fade to silence, discard stale effect history, and return to `Priming`.
* On overflow, drop complete new monitor frames and increment a counter.
  The consumer skips stale backlog to the target fill with a bounded discard.
  Do not block the producer or change the dry packet timestamps.
* Rodio converts nominal rates. Independent clocks can still drift. Track
  queue depth and corrections over long takes. Initially recover at the
  watermarks above. If repeated corrections are audible, evaluate a bounded
  adaptive resampler on this branch alone. Never resample the dry file to
  correct monitor drift.

## Decision 2. Share processing code and isolate state

Keep [`k3-core`](../crates/k3-core/src/project.rs) responsible for the
persisted `VocalEffectPreset` and `Take`. Keep
[`k3-audio`](../crates/k3-audio/src/lib.rs) responsible for backing pitch
shift. The processor in `crates/k3-dsp` depends on the standard library
and Serde. The core uses its serializable settings type and `k3-app`
owns the processors. Signal tests run without audio devices or a UI.

The proposed public interface uses one frame as the unit of work. These
signatures omit implementations. A caller can loop over any block length.

```rust
pub type Stereo = [f32; 2];

impl VocalChain {
	pub fn prepare(rate: SampleRate, settings: Settings) -> Self { todo!() }
	pub fn process(&mut self, input: Stereo) -> Stereo { todo!() }
	pub fn latency_frames(&self) -> usize { todo!() }
	pub fn tail_frames(&self) -> usize { todo!() }
}
```

`SampleRate` wraps a validated nonzero frequency in Hz. `Settings` has
private fields and checked constructors. Reject unsupported rates, nonfinite
values, unstable feedback, and invalid frequencies before allocating state.
Prepare delay storage off the callback thread. The initial chain has zero
lookahead. Its direct signal can appear immediately. Its tail is the finite
number of zero-input frames to render after the last vocal frame.

| Owner | Responsibility |
| --- | --- |
| [`k3-app/src/effects.rs`](../crates/k3-app/src/effects.rs) | Map six built-ins and the stored custom settings to processors. Preserve Clean bypass and existing reverb, echo, and tail values. |
| `k3-dsp::VocalChain` | Own filter, envelope, echo, and reverb state. Move the current reverb here first. Keep a fixed order. |
| [`recorder.rs`](../crates/k3-app/src/recorder.rs) | Resolve the input route, select the transport, prepare state, and return the control handle. Keep dry packets independent of monitor availability. |
| Duplex callback or `LiveMonitorSource` | Sole mutable owner of the live chain, gain ramp, and metering accumulators. Publish counters and peaks for control-side polling. |
| [`mix.rs`](../crates/k3-app/src/mix.rs) | Own a fresh chain per render, sample alignment, vocal gain, backing duration, tail flush, and whole-file peak attenuation. |

### Input and control API

Replace the internal boolean-only capture request with a capture configuration.
`InputChannel` names a physical input using a one-based channel number.
Resolve its index after negotiating the input format. A mono route duplicates the selected
sample into both lanes before stereo reverb. A stereo route preserves the pair.

```rust
pub enum InputRoute {
	Auto,
	Mono(InputChannel),
	Stereo { left: InputChannel, right: InputChannel },
}

pub enum MonitorSound {
	Dry,
	FollowPreset(VocalEffectPreset),
}

pub struct CaptureConfig {
	pub monitoring: bool,
	pub monitor_level: MonitorPercent,
	pub monitor_sound: MonitorSound,
	pub route: InputRoute,
}

impl SessionPlayback {
	pub fn begin_capture_with_config(
		&mut self,
		destination: &Path,
		config: CaptureConfig,
	) -> Result<AudioRecorder, Box<dyn Error>> { todo!() }
}
```

Resolve `Auto` once into a pair of validated indices in the prepared stream.
Use the sole channel or the first pair for live input.
A singer with one mic on a two-input
interface needs an explicit mono selection to hear it centered. For example,
input two maps to indices `[1, 1]` while the dry file still holds both
channels. Reject a missing channel before starting the stream. Keep the
existing whole-take `vocal_inputs` analysis for automatic offline routing.
Before exposing explicit selection, persist it on new takes so re-rendering
uses the same channel. Never guess from a short silence. Validate the route
again on fallback or device change.

Both [GUI recording](../crates/k3-app/src/recording.rs) and the
[TUI](../crates/k3-cli/src/tui.rs) pass the initial monitor level and sound
before starting capture. Initialize the gain before unmuting. Today the
monitor starts at the maximum of 400 percent and the GUI sets its own level
before enabling it. Preserve each frontend's existing defaults. Keep
the public boolean entry points as dry-monitor callers where compatibility
requires them. Expose the same configuration through a headless entry point
for device tests. Leave [calibration](../crates/k3-app/src/recorder/calibration.rs)
outside DSP.

The first version fixes the preset at capture start. Use the current
`MonitorControl` for enable, level, and close. Ramp level changes per frame.
On mute, fade out, invalidate queued frames and old tails, then prime fresh
audio on enable. Clear delay history incrementally with a fixed work bound
or invalidate it by resetting valid lengths. Pausing a take keeps monitoring
active. Seeking the backing never moves monitor samples into the dry timeline.

For later preset changes, prepare a replacement off-thread. Pass ownership
through a bounded queue, crossfade two equal-latency chains, and return
the old chain for destruction off-thread. Allow one switch in flight. Keep
only the latest pending request on the control thread. A live preview does
not rewrite a saved preset or record automation.

## Decision 3. Preserve existing renders

Keep [`RecordingPaths::complete`](../crates/k3-app/src/recording.rs) and
`render_mix` as the save path. The offline pass can measure the whole take
before choosing gain. The live pass cannot. Compare processors with identical
routed samples, gain, rate, settings, and initial state. Expect differences
between headphones and a saved mix after level adjustment and peak control.

Preserve the current dry format, key shift on backing only, partial-take
cutoff, outro policy, and staged mix replacement. Before changing the sound
of an existing preset, store a recipe revision alongside the take and include
it and the explicit route in `ensure_take_render` cache checks. Missing values
mean the original recipe and automatic routing. Commit render metadata and
the new file reference together through `commit_take_render`. Leave the old
mix intact if rendering or the project revision check fails.

## Real-time limits and failures

Keep allocation, destruction, file access, blocking locks, logging, and
unbounded loops out of the DSP path. This alone cannot guarantee a bounded
device callback. CPAL's `build_typed_stream` currently collects a `Vec`
per packet. Rodio pulls the decoder and pitch shifter during playback.
Move CPAL conversion into preallocated blocks with a recycle queue and run
`packet_sink` on a worker. For strict callback guarantees, feed prepared
backing frames from a worker too. Stamp presentation on consumption, discard
old frames on seek, and report backing starvation separately from mic loss.

On startup failure, retain the paused player for fallback. On device loss
mid-take, stop the stream, drain the writer, preserve recoverable dry audio,
and report the failure. Reopen and negotiate a fresh stream on the next
start. Do not splice a different device clock into the same take.

No new third-party library is required for the first extraction. The current
[manifest](../crates/k3-app/Cargo.toml) and [lockfile](../Cargo.lock) supply
Rodio and rtrb under MIT or Apache-2.0, CPAL and hound under Apache-2.0,
JACK bindings under MIT, and Symphonia core under MPL-2.0. The
[vendored ASIO host](../vendor/maolan-asio/Cargo.toml) declares BSD-2-Clause.
These are package declarations only. Defer new filter, graph, FFT, and
resampling dependencies until a measured need justifies a platform and
license review.

## Delivery and acceptance

1. Extract the existing processor. Compare impulse responses and tails for
   every preset across block boundaries. Require identical Clean samples
   and unchanged offline mixes. Check the dry file before and after remix.
2. Integrate direct duplex and queued fallback with dry monitoring first.
   Exercise mono on input two, stereo ordering, full queues, writer
   starvation, mute, pause, seek, device loss, and stop. Verify the dry
   timeline against [the existing placement tests](../crates/k3-app/src/recorder/timeline.rs).
3. Enable opt-in preset monitoring. Compare live and offline vocal output
   before mixing. Audit allocations and queue drops with playback and key
   shift active. Validate closing and rearming without stale tails.
4. Add a versioned vocal chain in stages. Start with a high-pass filter,
   parametric EQ, and linked compression. Evaluate expansion, de-essing,
   reverb, and delay separately. A master limiter must see the sum of voice
   and backing. The fallback Rodio source alone cannot enforce this ceiling.
   Require access to the final output before advertising master protection.

At 48 kHz, 64 and 128 frames allow 1.33 and 2.67 ms per callback.
The proposed DSP p99 budget is one quarter of each period, about 0.33 and
0.67 ms. Measure physical latency separately. Test 44.1,
48, and 96 kHz at supported periods of 32, 64, 128, 256, and 512 frames.
Record the negotiated values, deadline misses, queue occupancy, and dropped
frames. Use a physical loopback to check whether round-trip latency is below
10 ms for each device pair, backend and buffer setting. Disable hardware monitoring
if present. Include a built-in mic, a USB microphone with separate playback,
and a duplex audio interface in the test matrix.

The first implementation keeps the two existing files and makes the
processed monitor opt-in. A separately exported processed vocal file remains
a possible extension.
