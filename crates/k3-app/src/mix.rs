use std::{
    error::Error,
    fs::{self, File},
    io::BufWriter,
    path::{Path, PathBuf},
};

use k3_audio::PitchShiftSource;
use k3_core::{
    FileProjectRepository, Project, ProjectPath, RecordingTiming, SeparationState,
    VocalEffectPreset,
};
use rodio::{ChannelCount, Decoder, SampleRate, Source, source::UniformSourceIterator};

use crate::{RecordingSaveStage, effects::VocalEffect};

const LEGACY_VOICE_GAIN: f32 = 4.0;
const BACKING_GAIN: f32 = 0.65;
const MIX_PEAK: f32 = 0.89; // About -1 dBFS of sample peak headroom.

/// 已提交的新混音及旧文件清理警告。
pub struct RenderedTake {
    pub path: PathBuf,
    pub cleanup_warning: Option<String>,
}

/// 从不可变的干声和伴奏生成独立混音，并提交效果、调号和文件引用。
///
/// 渲染时不持有工程锁；提交失败会删除新文件，保留原混音和工程对象。
///
/// # Errors
///
/// take 或伴奏不存在、音频无效、目录越界、工程版本冲突或文件操作失败时返回错误。
pub fn render_and_save_take(
    project: &mut Project,
    take_id: &str,
    preset: VocalEffectPreset,
) -> Result<RenderedTake, Box<dyn Error>> {
    render_and_save_take_with_progress(project, take_id, preset, &mut |_| {})
}

/// Rebuild a take, reporting progress through the final project commit.
///
/// # Errors
/// Returns an error if rendering or committing the new mix fails.
pub fn render_and_save_take_with_progress(
    project: &mut Project,
    take_id: &str,
    preset: VocalEffectPreset,
    progress: &mut dyn FnMut(RecordingSaveStage),
) -> Result<RenderedTake, Box<dyn Error>> {
    let rendered = prepare_take_render(project, take_id, preset, progress)?;
    progress(RecordingSaveStage::SavingProject);
    rendered.commit(project, take_id, preset)
}

/// 播放前根据当前工程的效果、调号和文件状态检查混音，必要时重新渲染并保存。
///
/// # Errors
///
/// take 不存在，或重新渲染、提交失败时返回错误。
pub fn ensure_take_render(
    project: &mut Project,
    take_id: &str,
    preset: VocalEffectPreset,
) -> Result<Option<RenderedTake>, Box<dyn Error>> {
    ensure_take_render_with_progress(project, take_id, preset, &mut |_| {})
}

/// Report progress only when the cached mix needs rebuilding.
///
/// # Errors
/// Returns an error for a missing take or a failed render or commit.
pub fn ensure_take_render_with_progress(
    project: &mut Project,
    take_id: &str,
    preset: VocalEffectPreset,
    progress: &mut dyn FnMut(RecordingSaveStage),
) -> Result<Option<RenderedTake>, Box<dyn Error>> {
    let take = project
        .take(take_id)
        .ok_or_else(|| format!("take is not part of this project: {take_id}"))?;
    if take.effect_preset() == preset
        && !take.latency_changed(project.latency_compensation_ms())
        && take
            .mix_audio()
            .is_some_and(|path| path.resolve(project.root()).is_file())
    {
        return Ok(None);
    }
    render_and_save_take_with_progress(project, take_id, preset, progress).map(Some)
}

pub(crate) struct PreparedTakeRender {
    path: PathBuf,
    relative_path: ProjectPath,
    committed: bool,
}

impl PreparedTakeRender {
    pub(crate) fn commit(
        mut self,
        project: &mut Project,
        take_id: &str,
        preset: VocalEffectPreset,
    ) -> Result<RenderedTake, Box<dyn Error>> {
        let cleanup_warning = FileProjectRepository.commit_take_render(
            project,
            take_id,
            preset,
            self.relative_path.clone(),
        )?;
        self.committed = true;
        Ok(RenderedTake {
            path: self.path.clone(),
            cleanup_warning,
        })
    }
}

impl Drop for PreparedTakeRender {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(crate) fn prepare_take_render(
    project: &Project,
    take_id: &str,
    preset: VocalEffectPreset,
    progress: &mut dyn FnMut(RecordingSaveStage),
) -> Result<PreparedTakeRender, Box<dyn Error>> {
    let take = project
        .take(take_id)
        .ok_or_else(|| format!("take is not part of this project: {take_id}"))?;
    let SeparationState::Ready(separation) = project.separation() else {
        return Err("project accompaniment is not ready".into());
    };
    let takes = project.root().join("takes");
    if takes.canonicalize()? != takes {
        return Err("take render directory is redirected outside its project location".into());
    }
    let timestamp = crate::recording::take_timestamp(take_id);
    let version = uuid::Uuid::new_v4();
    let extension = crate::RecordingFormat::for_take(take).mix_extension();
    let filename = match timestamp {
        Some(timestamp) => format!(
            "take-{}-mix-{version}.{extension}",
            timestamp.format(crate::recording::TAKE_TIMESTAMP_FORMAT)
        ),
        None => format!("mix-{version}.{extension}"),
    };
    let relative_path = ProjectPath::new(format!("takes/{filename}"))?;
    let rendered = PreparedTakeRender {
        path: relative_path.resolve(project.root()),
        relative_path,
        committed: false,
    };
    let staged = tempfile::NamedTempFile::new_in(&takes)?.into_temp_path();
    render_mix(
        &separation.accompaniment.resolve(project.root()),
        &take.dry_audio().resolve(project.root()),
        &staged,
        take.compensation_ms(project.latency_compensation_ms()),
        take.rendered_key_semitones(),
        MixOptions {
            preset,
            percent: take.vocal_level_percent(),
            keep_backing_outro: take.keep_backing_outro(),
            timing: None,
        },
        progress,
    )?;
    // Always start from the dry capture and the original backing key. Shifting
    // the complete mix keeps both parts on the same time-stretch timeline.
    let staged = if take.transpose_semitones() == 0 {
        staged
    } else {
        let shifted = tempfile::NamedTempFile::new_in(&takes)?.into_temp_path();
        transpose_mix(&staged, &shifted, take.transpose_semitones())?;
        shifted
    };
    if extension == "wav" {
        staged.persist_noclobber(&rendered.path)?;
    } else {
        progress(RecordingSaveStage::CompressingMix);
        crate::take_audio::encode(&staged, &rendered.path)?;
    }
    Ok(rendered)
}

fn transpose_mix(input: &Path, output: &Path, semitones: i8) -> Result<(), Box<dyn Error>> {
    let decoder = Decoder::try_from(File::open(input)?)?;
    let spec = hound::WavSpec {
        channels: decoder.channels().get(),
        sample_rate: decoder.sample_rate().get(),
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(output, spec)?;
    let mut peak = 0.0_f32;
    for sample in PitchShiftSource::new(decoder, semitones) {
        peak = peak.max(sample.abs());
        writer.write_sample(sample)?;
    }
    writer.finalize()?;
    if peak > MIX_PEAK {
        attenuate_mix(output, MIX_PEAK / peak)?;
    }
    Ok(())
}

/// Renders the recorded interval with the backing at the requested key.
///
/// # Errors
///
/// Returns an error if the audio cannot be decoded or the output cannot be written.
pub fn render_take_mix(
    backing_path: &Path,
    dry_path: &Path,
    destination: &Path,
    latency_compensation_ms: i32,
    key_shift_semitones: i8,
    effect_preset: VocalEffectPreset,
) -> Result<(), Box<dyn Error>> {
    render_mix(
        backing_path,
        dry_path,
        destination,
        latency_compensation_ms,
        key_shift_semitones,
        MixOptions {
            preset: effect_preset,
            percent: None,
            keep_backing_outro: false,
            timing: None,
        },
        &mut |_| {},
    )
}

#[derive(Clone, Copy)]
pub(crate) struct MixOptions<'a> {
    timing: Option<&'a RecordingTiming>,
    preset: VocalEffectPreset,
    percent: Option<u16>,
    keep_backing_outro: bool,
}

impl<'a> MixOptions<'a> {
    pub(crate) fn recorded(take: &k3_core::Take, timing: &'a RecordingTiming) -> Self {
        Self {
            timing: Some(timing),
            preset: take.effect_preset(),
            percent: take.vocal_level_percent(),
            keep_backing_outro: take.keep_backing_outro(),
        }
    }

    fn gain(self, samples: &[f32], channels: usize, inputs: [usize; 2], rate: u32) -> f32 {
        let Some(percent) = self.percent else {
            return LEGACY_VOICE_GAIN;
        };
        // Measure 200 ms blocks on the routed inputs. Use one gain for the
        // entire take so quiet phrases, pauses and breaths retain their dynamics.
        let block = (rate as usize / 5).max(1);
        let mut levels = Vec::new();
        for window in samples.chunks(block * channels) {
            let mut power = 0.0_f64;
            for frame in window.chunks_exact(channels) {
                let left = f64::from(frame[inputs[0]]);
                let right = f64::from(frame[inputs[1]]);
                power += f64::midpoint(left * left, right * right);
            }
            let count = u32::try_from(window.len() / channels).unwrap_or(u32::MAX);
            let rms = (power / f64::from(count)).sqrt();
            if rms >= 0.003 {
                levels.push(rms);
            }
        }
        levels.sort_unstable_by(f64::total_cmp);
        let auto = if levels.is_empty() {
            1.0
        } else {
            // Ignore pauses 20 dB below a strong phrase. A single transient
            // should not set the reference for the entire song.
            let gate = levels[(levels.len() - 1) * 95 / 100] * 0.1;
            let first = levels.partition_point(|level| *level < gate);
            let typical = levels[first + (levels.len() - first) / 2];
            // Target about -24 dBFS RMS, limiting automatic boost to +12 dB.
            #[allow(clippy::cast_possible_truncation)]
            let gain = (0.06 / typical).min(4.0) as f32;
            gain
        };
        auto * f32::from(percent.min(200)) / 100.0
    }
}

/// Aligns a fresh capture using its device timing, independent of the recorded content.
///
/// # Errors
///
/// Returns an error if the sources cannot be decoded or the mix cannot be written.
pub fn render_recorded_take(
    backing_path: &Path,
    dry_path: &Path,
    destination: &Path,
    project_ms: i32,
    key_shift_semitones: i8,
    take: &k3_core::Take,
    timing: &RecordingTiming,
) -> Result<(), Box<dyn Error>> {
    render_mix(
        backing_path,
        dry_path,
        destination,
        project_ms,
        key_shift_semitones,
        MixOptions::recorded(take, timing),
        &mut |_| {},
    )
}

fn read_dry(path: &Path) -> Result<(Vec<f32>, usize, SampleRate), Box<dyn Error>> {
    if path.extension().is_some_and(|ext| ext == "flac") {
        let decoder = Decoder::try_from(File::open(path)?)?;
        let channels = usize::from(decoder.channels().get());
        let rate = decoder.sample_rate();
        return Ok((decoder.collect(), channels, rate));
    }
    let mut reader = hound::WavReader::open(path)?;
    let spec = reader.spec();
    if spec.sample_format != hound::SampleFormat::Float || spec.bits_per_sample != 32 {
        return Err("dry take must be a 32-bit float WAV or FLAC".into());
    }
    let rate = SampleRate::new(spec.sample_rate).ok_or("dry take sample rate is zero")?;
    if spec.channels == 0 {
        return Err("dry take channel count is zero".into());
    }
    let samples = reader.samples::<f32>().collect::<Result<_, _>>()?;
    Ok((samples, usize::from(spec.channels), rate))
}

pub(crate) fn render_mix(
    backing_path: &Path,
    dry_path: &Path,
    destination: &Path,
    project_ms: i32,
    key_shift_semitones: i8,
    options: MixOptions<'_>,
    progress: &mut dyn FnMut(RecordingSaveStage),
) -> Result<(), Box<dyn Error>> {
    progress(RecordingSaveStage::PreparingMix);
    let (dry_samples, dry_channels, sample_rate) = read_dry(dry_path)?;
    let rate = sample_rate.get();
    let frames = dry_samples.len() / dry_channels;

    let open_backing = || -> Result<_, Box<dyn Error>> {
        let decoder = Decoder::try_from(File::open(backing_path)?)?;
        // Match playback: shift at the stem's rate before converting to the
        // capture rate, so the alignment reference contains the same audio.
        let shifted = PitchShiftSource::new(decoder, key_shift_semitones);
        Ok(UniformSourceIterator::new(
            shifted,
            ChannelCount::new(2).ok_or("mix channel count is zero")?,
            sample_rate,
        ))
    };
    let timing = options.timing;
    let offset_ms = timing.map_or(project_ms, |clock| clock.compensation_ms(project_ms));
    // Explicit diagnostic only. A correlation must never change the timeline.
    if timing.is_some()
        && std::env::var_os("K3_DIAGNOSE_BLEED").as_deref() == Some(std::ffi::OsStr::new("1"))
    {
        let observed =
            crate::alignment::diagnose_bleed(&dry_samples, dry_channels, open_backing()?, rate);
        eprintln!(
            "Recording timing: applied {offset_ms} ms, diagnostic bleed offset (ms): {observed:?}"
        );
    }
    // On partial takes, let delayed vocals and reverb ring out alone.
    let backing_limit = if options.keep_backing_outro {
        usize::MAX
    } else {
        frames.saturating_mul(2)
    };
    let mut backing = open_backing()?.take(backing_limit);
    let inputs @ [left_input, right_input] = vocal_inputs(&dry_samples, dry_channels);
    let voice_gain = options.gain(&dry_samples, dry_channels, inputs, rate);
    let voice_offset_frames = i64::from(offset_ms) * i64::from(rate) / 1_000;
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut effect = VocalEffect::new(options.preset, rate);
    let delay = usize::try_from(-voice_offset_frames).unwrap_or(0);
    let output_frames = frames
        .saturating_add(delay)
        .saturating_add(effect.tail_frames());
    let mut writer = hound::WavWriter::create(destination, spec)?;
    let mut peak = 0.0_f32;
    // Report whole percentages of the vocal pass, without dividing per sample.
    // The backing outro and peak normalization can still take time afterwards.
    let mut next_progress = 0;
    for frame in 0..output_frames {
        if frame == next_progress {
            let total = output_frames as u128;
            let percent = frame as u128 * 100 / total;
            progress(RecordingSaveStage::MixingVocals(u8::try_from(percent)?));
            next_progress = usize::try_from(((percent + 1) * total).div_ceil(100))?;
        }
        let backing_left = backing.next();
        let backing_right = backing.next();
        let dry_frame = i64::try_from(frame)? + voice_offset_frames;
        let left =
            dry_sample(&dry_samples, dry_channels, frames, dry_frame, left_input) * voice_gain;
        let right =
            dry_sample(&dry_samples, dry_channels, frames, dry_frame, right_input) * voice_gain;
        let (left, right) = effect.process(left, right);
        // Float WAV can hold peaks above unity until the whole mix is measured.
        for sample in [
            left + backing_left.unwrap_or(0.0) * BACKING_GAIN,
            right + backing_right.unwrap_or(0.0) * BACKING_GAIN,
        ] {
            peak = peak.max(sample.abs());
            writer.write_sample(sample)?;
        }
    }
    progress(RecordingSaveStage::FinishingMix);
    for sample in backing {
        let sample = sample * BACKING_GAIN;
        peak = peak.max(sample.abs());
        writer.write_sample(sample)?;
    }
    writer.finalize()?;
    if peak > MIX_PEAK {
        attenuate_mix(destination, MIX_PEAK / peak)?;
    }
    Ok(())
}

fn attenuate_mix(path: &Path, gain: f32) -> Result<(), Box<dyn Error>> {
    // The staged file was just written by hound. Reuse its exact format and
    // read ahead of the writer to keep memory bounded on long recordings.
    let mut reader = hound::WavReader::open(path)?;
    let output = File::options().write(true).open(path)?;
    let mut writer = hound::WavWriter::new(BufWriter::new(output), reader.spec())?;
    for sample in reader.samples::<f32>() {
        writer.write_sample(sample? * gain)?;
    }
    writer.finalize()?;
    Ok(())
}

// Decide once per take so pauses on one mic never move a stereo vocal.
fn vocal_inputs(samples: &[f32], channels: usize) -> [usize; 2] {
    if channels == 1 {
        return [0, 0];
    }
    let mut peaks = vec![0.0_f32; channels];
    for frame in samples.chunks_exact(channels) {
        for (peak, sample) in peaks.iter_mut().zip(frame) {
            *peak = peak.max(sample.abs());
        }
    }
    // Ignore only inputs below -60 dBFS and at least 40 dB below the loudest.
    let loudest = peaks.iter().copied().fold(0.0_f32, f32::max);
    let floor = (loudest * 0.01).min(0.001);
    let mut active = peaks.iter().enumerate().filter(|&(_, &peak)| peak > floor);
    if let (Some((input, _)), None) = (active.next(), active.next()) {
        return [input, input];
    }
    [0, 1]
}

fn dry_sample(samples: &[f32], channels: usize, frames: usize, frame: i64, channel: usize) -> f32 {
    usize::try_from(frame)
        .ok()
        .filter(|frame| *frame < frames)
        .map_or(0.0, |frame| samples[frame * channels + channel])
}

#[cfg(test)]
mod tests {
    use super::{
        ensure_take_render, ensure_take_render_with_progress, prepare_take_render,
        render_and_save_take, render_take_mix,
    };
    use crate::RecordingSaveStage::{FinishingMix, MixingVocals, PreparingMix, SavingProject};
    use k3_core::{FileProjectRepository, ProjectRepository, VocalEffectPreset};
    use std::fs;

    #[test]
    fn automatic_level_uses_active_audio_and_keeps_a_single_gain() {
        let mix = super::MixOptions {
            preset: VocalEffectPreset::Clean,
            percent: Some(100),
            keep_backing_outro: false,
            timing: None,
        };
        let gain = |value: f32| mix.gain(&[value; 1000], 1, [0, 0], 1000);
        assert!((gain(0.03) - 2.0).abs() < 0.0001);
        assert!((gain(0.12) - 0.5).abs() < 0.0001);
        assert!((gain(0.005) - 4.0).abs() < 0.0001);
        assert!((gain(0.0001) - 1.0).abs() < 0.0001);
        let mut stereo = vec![0.0; 8_000];
        stereo.extend([0.0, 0.03].repeat(1000));
        stereo.extend([0.0, 0.01].repeat(200));
        stereo.extend([0.0, 0.6].repeat(200));
        let routed = super::vocal_inputs(&stereo, 2);
        assert!((mix.gain(&stereo, 2, routed, 1000) - 2.0).abs() < 0.0001);
    }

    #[test]
    fn fresh_take_trim_scales_only_the_vocal_and_leaves_capture_intact() {
        let dir = tempfile::tempdir().unwrap();
        let dry = dir.path().join("dry.wav");
        let backing = dir.path().join("backing.wav");
        let mix = dir.path().join("mix.wav");
        write_wav_at_rate(&dry, 1, 1000, &[0.03; 1000]);
        write_wav_at_rate(&backing, 1, 1000, &[0.1; 1000]);
        let original = fs::read(&dry).unwrap();
        for (percent, expected) in [(0, 0.065), (50, 0.095), (100, 0.125), (200, 0.185)] {
            let take = k3_core::Take::new("test", k3_core::ProjectPath::new("dry.wav").unwrap())
                .with_vocal_level(percent);
            super::render_recorded_take(
                &backing,
                &dry,
                &mix,
                0,
                0,
                &take,
                &k3_core::RecordingTiming::default(),
            )
            .unwrap();
            let mut reader = hound::WavReader::open(&mix).unwrap();
            let sample = reader.samples::<f32>().nth(500).unwrap().unwrap();
            assert!(
                (sample - expected).abs() < 0.0001,
                "trim {percent}%, sample {sample}"
            );
        }
        assert_eq!(fs::read(dry).unwrap(), original);
    }

    #[test]
    fn loud_mix_preserves_peak_ratios_and_stereo_balance() {
        let sandbox = tempfile::tempdir().unwrap();
        let dry = sandbox.path().join("dry.wav");
        let backing = sandbox.path().join("backing.wav");
        let mix = sandbox.path().join("mix.wav");
        write_wav(&dry, 1, &[0.25, -0.125]);
        write_wav(&backing, 2, &[0.5, 0.0, -0.25, 0.0]);
        render_take_mix(&backing, &dry, &mix, 0, 0, VocalEffectPreset::Clean).unwrap();
        let mut reader = hound::WavReader::open(mix).unwrap();
        let samples = reader
            .samples::<f32>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(samples.len(), 4);
        assert!((0.85..1.0).contains(&samples[0]));
        assert!((samples[0] - 1.325 * samples[1]).abs() < 0.00001);
        assert!((samples[2] + 0.5 * samples[0]).abs() < 0.00001);
        assert!((samples[3] + 0.5 * samples[1]).abs() < 0.00001);
    }

    #[test]
    fn native_rate_capture_uses_the_same_shifted_backing_as_playback() {
        let sandbox = tempfile::tempdir().unwrap();
        let dry = sandbox.path().join("dry.wav");
        let backing = sandbox.path().join("backing.wav");
        let mix = sandbox.path().join("mix.wav");
        let samples: Vec<_> = (0..22_050_u16)
            .flat_map(|i| {
                let sample = (f32::from(i) * 0.15).sin() * 0.2;
                [sample, sample]
            })
            .collect();
        write_wav_at_rate(&backing, 2, 44_100, &samples);
        write_wav_at_rate(&dry, 2, 48_000, &vec![0.0; 48_000]);
        render_take_mix(&backing, &dry, &mix, 0, -6, VocalEffectPreset::Clean).unwrap();

        let decoder = rodio::Decoder::try_from(fs::File::open(&backing).unwrap()).unwrap();
        let playback = k3_audio::PitchShiftSource::new(decoder, -6);
        let reference = rodio::source::UniformSourceIterator::new(
            playback,
            rodio::ChannelCount::new(2).unwrap(),
            rodio::SampleRate::new(48_000).unwrap(),
        );
        let mut reader = hound::WavReader::open(mix).unwrap();
        assert_eq!(reader.spec().sample_rate, 48_000);
        assert_eq!(reader.duration(), 24_000);
        for (sample, expected) in reader.samples::<f32>().zip(reference) {
            assert!((sample.unwrap() - expected * super::BACKING_GAIN).abs() < 0.00001);
        }
    }

    #[test]
    fn centers_one_active_input_and_preserves_two_active_inputs() {
        let sandbox = tempfile::tempdir().unwrap();
        let dry = sandbox.path().join("dry.wav");
        let backing = sandbox.path().join("backing.wav");
        let mix = sandbox.path().join("mix.wav");
        write_wav(&backing, 2, &[0.0; 4]);
        for (input, expected) in [
            ([0.1, 0.0001, -0.1, 0.0], [0.4, 0.4, -0.4, -0.4]),
            ([0.0, 0.1, 0.0001, -0.1], [0.4, 0.4, -0.4, -0.4]),
            ([0.1, 0.0, 0.0, -0.05], [0.4, 0.0, 0.0, -0.2]),
        ] {
            write_wav(&dry, 2, &input);
            let original = fs::read(&dry).unwrap();
            render_take_mix(&backing, &dry, &mix, 0, 0, VocalEffectPreset::Clean).unwrap();
            let mut reader = hound::WavReader::open(&mix).unwrap();
            let samples = reader
                .samples::<f32>()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(samples, expected);
            assert_eq!(fs::read(&dry).unwrap(), original);
        }
    }

    #[test]
    fn silence_noise_and_spoken_intro_leave_later_phrases_at_the_same_frame() {
        let sandbox = tempfile::tempdir().unwrap();
        let dry = sandbox.path().join("dry.wav");
        let backing = sandbox.path().join("backing.wav");
        let mix = sandbox.path().join("mix.wav");
        let take = k3_core::Take::new("test", k3_core::ProjectPath::new("dry.wav").unwrap());
        let timing = k3_core::RecordingTiming {
            capture_to_play_command_ms: Some(-3),
            play_command_to_output_ms: Some(14),
            device_correction_ms: Some(31),
            ..Default::default()
        };
        write_wav_at_rate(&backing, 1, 1_000, &vec![0.0; 8000]);
        for intro in [0.0, 0.0003, 0.08] {
            let mut mic = vec![0.0; 8000];
            mic[500..2100].fill(intro);
            mic[6500] = 0.1;
            write_wav_at_rate(&dry, 1, 1_000, &mic);
            let original = fs::read(&dry).unwrap();
            super::render_recorded_take(&backing, &dry, &mix, 0, 0, &take, &timing).unwrap();
            let mut reader = hound::WavReader::open(&mix).unwrap();
            let channel: Vec<f32> = reader.samples().step_by(2).map(Result::unwrap).collect();
            assert!((channel[458] - intro * 4.0).abs() < 0.00001);
            assert!((channel[6458] - 0.4).abs() < 0.00001);
            assert_eq!(fs::read(&dry).unwrap(), original);
        }
    }

    #[test]
    fn aligned_dry_audio_stays_on_its_original_frame_in_the_mix() {
        let sandbox = tempfile::tempdir().unwrap();
        let dry = sandbox.path().join("dry.wav");
        let backing = sandbox.path().join("backing.wav");
        let mix = sandbox.path().join("mix.wav");
        let take = k3_core::Take::new("test", k3_core::ProjectPath::new("dry.wav").unwrap());
        let timing = k3_core::RecordingTiming {
            capture_to_play_command_ms: Some(35),
            play_command_to_output_ms: Some(10),
            timeline_aligned: true,
            ..Default::default()
        };
        write_wav_at_rate(&backing, 1, 1_000, &[0.0; 200]);
        let mut mic = [0.0; 200];
        mic[100] = 0.1;
        write_wav_at_rate(&dry, 1, 1_000, &mic);
        super::render_recorded_take(&backing, &dry, &mix, 0, 0, &take, &timing).unwrap();
        let mut reader = hound::WavReader::open(&mix).unwrap();
        let peak = reader
            .samples::<f32>()
            .step_by(2)
            .position(|sample| sample.unwrap().abs() > 0.05);
        assert_eq!(peak, Some(100));
    }

    #[test]
    fn strong_bleed_cannot_move_a_recording_on_the_timeline() {
        let sandbox = tempfile::tempdir().unwrap();
        let dry = sandbox.path().join("dry.wav");
        let backing = sandbox.path().join("backing.wav");
        let mix = sandbox.path().join("mix.wav");
        let mut state = 13_u32;
        let beat: Vec<f32> = (0..12_000)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                if state < u32::MAX / 2 { -0.03 } else { 0.03 }
            })
            .collect();
        let mut mic = vec![0.0; 482];
        mic.extend_from_slice(&beat);
        write_wav_at_rate(&dry, 1, 2_000, &mic);
        write_wav_at_rate(&backing, 1, 2_000, &beat);
        let original = fs::read(&dry).unwrap();
        let timing = k3_core::RecordingTiming::default();
        super::render_recorded_take(
            &backing,
            &dry,
            &mix,
            0,
            0,
            &k3_core::Take::new("test", k3_core::ProjectPath::new("dry.wav").unwrap()),
            &timing,
        )
        .unwrap();
        assert_eq!(timing.acoustic_offset_ms, None);
        let mut reader = hound::WavReader::open(mix).unwrap();
        let first = reader.samples::<f32>().next().unwrap().unwrap();
        assert!(
            (first - beat[0] * super::BACKING_GAIN).abs() < 0.0001,
            "misaligned sample: {first}"
        );
        assert_eq!(fs::read(dry).unwrap(), original);
    }

    #[test]
    fn late_bleed_after_a_quiet_intro_cannot_override_device_timing() {
        let sandbox = tempfile::tempdir().unwrap();
        let dry = sandbox.path().join("dry.wav");
        let backing = sandbox.path().join("backing.wav");
        let mix = sandbox.path().join("mix.wav");
        let mut state = 29_u32;
        let mut noise = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            if state < u32::MAX / 2 { -0.05 } else { 0.05 }
        };
        let mut beat = vec![0.0; 14_000];
        beat.extend((0..10_000).map(|_| noise()));
        let mic: Vec<_> = (0..beat.len())
            .map(|i| {
                let bleed = i.checked_sub(173).map_or(0.0, |j| beat[j]);
                noise() + bleed * 0.20
            })
            .collect();
        write_wav_at_rate(&dry, 1, 1_000, &mic);
        write_wav_at_rate(&backing, 1, 1_000, &beat);
        let timing = k3_core::RecordingTiming {
            capture_to_play_command_ms: Some(0),
            play_command_to_output_ms: Some(20),
            ..Default::default()
        };
        super::render_recorded_take(
            &backing,
            &dry,
            &mix,
            0,
            0,
            &k3_core::Take::new("test", k3_core::ProjectPath::new("dry.wav").unwrap()),
            &timing,
        )
        .unwrap();
        assert_eq!(timing.acoustic_offset_ms, None);
        let expected = sandbox.path().join("expected.wav");
        render_take_mix(&backing, &dry, &expected, 20, 0, VocalEffectPreset::Clean).unwrap();
        assert_eq!(fs::read(mix).unwrap(), fs::read(expected).unwrap());
    }

    #[test]
    fn timestamp_fallback_delays_an_early_voice_without_truncating_the_end() {
        let sandbox = tempfile::tempdir().unwrap();
        let dry = sandbox.path().join("dry.wav");
        let backing = sandbox.path().join("backing.wav");
        let mix = sandbox.path().join("mix.wav");
        write_wav_at_rate(&dry, 1, 1_000, &[0.1, 0.0, 0.2]);
        write_wav_at_rate(&backing, 2, 1_000, &[0.0; 6]);
        let timing = k3_core::RecordingTiming {
            capture_to_play_command_ms: Some(-12),
            play_command_to_output_ms: Some(10),
            ..Default::default()
        };
        super::render_recorded_take(
            &backing,
            &dry,
            &mix,
            0,
            0,
            &k3_core::Take::new("test", k3_core::ProjectPath::new("dry.wav").unwrap()),
            &timing,
        )
        .unwrap();
        let mut reader = hound::WavReader::open(mix).unwrap();
        let samples: Vec<f32> = reader.samples().step_by(2).map(Result::unwrap).collect();
        assert_eq!(samples, [0.0, 0.0, 0.4, 0.0, 0.8]);
    }

    #[test]
    fn renders_stereo_preview_without_changing_dry_take() {
        let sandbox = tempfile::tempdir().unwrap();
        let dry = sandbox.path().join("dry.wav");
        let backing = sandbox.path().join("backing.wav");
        let mix = sandbox.path().join("mix.wav");
        write_wav(&dry, 1, &[0.1; 4]);
        write_wav(&backing, 2, &[0.2; 8]);

        render_take_mix(&backing, &dry, &mix, 0, 0, VocalEffectPreset::Clean).unwrap();

        let mut reader = hound::WavReader::open(mix).unwrap();
        assert_eq!(reader.spec().channels, 2);
        let samples: Vec<f32> = reader.samples::<f32>().map(Result::unwrap).collect();
        assert_eq!(samples.len(), 8);
        assert!(samples.iter().all(|sample| (*sample - 0.53).abs() < 0.001));
        assert_eq!(hound::WavReader::open(dry).unwrap().duration(), 4);
    }

    #[test]
    fn stops_backing_at_the_recorded_length() {
        let sandbox = tempfile::tempdir().unwrap();
        let dry = sandbox.path().join("dry.wav");
        let backing = sandbox.path().join("backing.wav");
        let mix = sandbox.path().join("mix.wav");
        write_wav(&dry, 1, &[0.1; 4]);
        write_wav(&backing, 2, &[0.2; 16]);

        render_take_mix(&backing, &dry, &mix, 0, 0, VocalEffectPreset::Clean).unwrap();

        let mut reader = hound::WavReader::open(mix).unwrap();
        let samples = reader
            .samples::<f32>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(samples.len(), 8);
        assert!(samples.iter().all(|sample| (*sample - 0.53).abs() < 0.001));
    }

    #[test]
    fn advances_a_delayed_voice_by_the_configured_latency() {
        let sandbox = tempfile::tempdir().unwrap();
        let dry = sandbox.path().join("dry.wav");
        let backing = sandbox.path().join("backing.wav");
        let mix = sandbox.path().join("mix.wav");
        write_wav_at_rate(&dry, 1, 1_000, &[0.0, 0.0, 0.1, 0.0]);
        write_wav_at_rate(&backing, 2, 1_000, &[0.0; 8]);

        render_take_mix(&backing, &dry, &mix, 2, 0, VocalEffectPreset::Clean).unwrap();

        let mut reader = hound::WavReader::open(mix).unwrap();
        let samples: Vec<f32> = reader.samples::<f32>().map(Result::unwrap).collect();
        assert!((samples[0] - 0.4).abs() < 0.001);
        assert!((samples[1] - 0.4).abs() < 0.001);
    }

    #[test]
    fn church_preset_adds_a_finite_reverb_tail() {
        let sandbox = tempfile::tempdir().unwrap();
        let dry = sandbox.path().join("dry.wav");
        let backing = sandbox.path().join("backing.wav");
        let mix = sandbox.path().join("mix.wav");
        let mut impulse = vec![0.0; 100];
        impulse[0] = 0.1;
        write_wav_at_rate(&dry, 1, 1_000, &impulse);
        write_wav_at_rate(&backing, 2, 1_000, &vec![0.2; 8000]);

        render_take_mix(&backing, &dry, &mix, 0, 0, VocalEffectPreset::Church).unwrap();

        let mut reader = hound::WavReader::open(mix).unwrap();
        let samples: Vec<f32> = reader.samples::<f32>().map(Result::unwrap).collect();
        assert!(samples.len() > impulse.len() * 2);
        assert!(samples.iter().all(|sample| sample.is_finite()));
        let tail = &samples[impulse.len() * 2..];
        assert!(tail.iter().any(|sample| sample.abs() > 0.001));
        // Anything in the accompaniment after stop must be inaudible.
        write_wav_at_rate(&backing, 2, 1_000, &[0.2; 200]);
        let short = sandbox.path().join("short.wav");
        render_take_mix(&backing, &dry, &short, 0, 0, VocalEffectPreset::Church).unwrap();
        assert_eq!(
            fs::read(short).unwrap(),
            fs::read(sandbox.path().join("mix.wav")).unwrap()
        );
    }

    #[test]
    fn shifts_only_the_backing_without_changing_duration() {
        let sandbox = tempfile::tempdir().unwrap();
        let dry = sandbox.path().join("dry.wav");
        let backing = sandbox.path().join("backing.wav");
        let mix = sandbox.path().join("mix.wav");
        let frames = 8_000;
        write_wav_at_rate(&dry, 1, 8_000, &vec![0.0; frames]);
        let backing_samples = (0..frames)
            .flat_map(|frame| {
                let frame = u16::try_from(frame).unwrap();
                let phase = f32::from(frame) * std::f32::consts::TAU * 220.0 / 8_000.0;
                [phase.sin() * 0.25, phase.sin() * 0.25]
            })
            .collect::<Vec<_>>();
        write_wav_at_rate(&backing, 2, 8_000, &backing_samples);

        render_take_mix(&backing, &dry, &mix, 0, 6, VocalEffectPreset::Clean).unwrap();

        let mut reader = hound::WavReader::open(mix).unwrap();
        let samples = reader
            .samples::<f32>()
            .map(Result::unwrap)
            .collect::<Vec<_>>();
        assert_eq!(samples.len(), frames * 2);
        let left = samples
            .as_chunks::<2>()
            .0
            .iter()
            .map(|frame| frame[0])
            .collect::<Vec<_>>();
        let crossings = left[1_000..7_000]
            .windows(2)
            .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
            .count();
        let crossings = u16::try_from(crossings).unwrap();
        let frequency = f32::from(crossings) * 8_000.0 / 6_000.0;
        assert!(
            (frequency - 311.1).abs() < 12.0,
            "frequency was {frequency}"
        );
    }

    #[test]
    fn recorded_take_can_be_rerendered_and_persisted_with_another_effect() {
        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path();
        fs::create_dir(root.join("stems")).unwrap();
        fs::create_dir(root.join("takes")).unwrap();
        write_wav_at_rate(
            &root.join("stems/accompaniment.wav"),
            2,
            1_000,
            &[0.05; 400],
        );
        let mut voice = vec![0.0; 200];
        voice[0] = 0.1;
        write_wav_at_rate(&root.join("takes/take-1-dry.wav"), 1, 1_000, &voice);
        fs::write(
            root.join("project.json"),
            r#"{
  "schema_version": 1,
  "id": "135a282d-5915-4b7f-a8da-1c5beff3eee3",
  "title": "Effects",
  "source": "source/song.wav",
  "lyrics": null,
  "separation": {
    "status": "ready",
    "details": {
      "vocals": "stems/vocals.wav",
      "accompaniment": "stems/accompaniment.wav",
      "provenance": {
        "provider": "test",
        "architecture": "test",
        "checkpoint_id": "test",
        "checkpoint_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "profile": "quality"
      }
    }
  },
  "takes": [{"id": "take-1", "dry_audio": "takes/take-1-dry.wav"}],
  "latency_compensation_ms": 0,
  "effects_schema_version": 1
}"#,
        )
        .unwrap();
        let mut project = FileProjectRepository.open(root).unwrap();
        exercise_effect_changes(&mut project);
        assert_eq!(project.take("take-1").unwrap().vocal_level_percent(), None);
        let mut updated = project.with_take_vocal_level("take-1", 75).unwrap();
        assert_eq!(project.take("take-1").unwrap().vocal_level_percent(), None);
        render_and_save_take(&mut updated, "take-1", VocalEffectPreset::Clean).unwrap();
        let mut reopened = FileProjectRepository.open(root).unwrap();
        assert_eq!(
            reopened.take("take-1").unwrap().vocal_level_percent(),
            Some(75)
        );
        render_and_save_take(&mut reopened, "take-1", VocalEffectPreset::Church).unwrap();
        assert_eq!(
            reopened.take("take-1").unwrap().vocal_level_percent(),
            Some(75)
        );
    }

    fn exercise_effect_changes(project: &mut k3_core::Project) {
        let root = project.root().to_path_buf();
        let repository = FileProjectRepository;
        let ktv = render_and_save_take(project, "take-1", VocalEffectPreset::Ktv).unwrap();
        let ktv_audio = fs::read(&ktv.path).unwrap();
        assert!(ktv.cleanup_warning.is_none());

        // 渲染期间另一前端提交，不能覆盖旧文件或留下未提交的新文件。
        let failed =
            prepare_take_render(project, "take-1", VocalEffectPreset::Church, &mut |_| {}).unwrap();
        let failed_path = failed.path.clone();
        let mut concurrent = repository.open(&root).unwrap();
        concurrent.set_latency_compensation_ms(50);
        repository.save(&mut concurrent).unwrap();
        assert!(
            failed
                .commit(project, "take-1", VocalEffectPreset::Church)
                .is_err()
        );
        assert_eq!(fs::read(&ktv.path).unwrap(), ktv_audio);
        assert!(!failed_path.exists());
        assert_eq!(
            project.take("take-1").unwrap().effect_preset(),
            VocalEffectPreset::Ktv
        );
        let reopened = repository.open(&root).unwrap();
        assert_eq!(reopened.latency_compensation_ms(), 50);
        assert_eq!(
            reopened.take("take-1").unwrap().effect_preset(),
            VocalEffectPreset::Ktv
        );
        *project = reopened;

        // 真实写入错误也必须保留原混音和内存状态。
        fs::create_dir(root.join("project.json.tmp")).unwrap();
        let failed =
            prepare_take_render(project, "take-1", VocalEffectPreset::Church, &mut |_| {}).unwrap();
        let failed_path = failed.path.clone();
        assert!(
            failed
                .commit(project, "take-1", VocalEffectPreset::Church)
                .is_err()
        );
        assert_eq!(fs::read(&ktv.path).unwrap(), ktv_audio);
        assert!(!failed_path.exists());
        assert_eq!(
            project.take("take-1").unwrap().effect_preset(),
            VocalEffectPreset::Ktv
        );
        fs::remove_dir(root.join("project.json.tmp")).unwrap();

        project.set_key_shift_semitones(2).unwrap();
        let theater = render_and_save_take(project, "take-1", VocalEffectPreset::Theater).unwrap();
        assert_ne!(ktv_audio, fs::read(&theater.path).unwrap());
        assert!(theater.cleanup_warning.is_none());
        assert!(!ktv.path.exists());
        let reopened = repository.open(&root).unwrap();
        let saved = reopened.take("take-1").unwrap();
        assert_eq!(saved.effect_preset(), VocalEffectPreset::Theater);
        assert_eq!(saved.rendered_key_semitones(), 0);
        assert_eq!(saved.mix_audio().unwrap().resolve(&root), theater.path);
        assert_eq!(fs::read_dir(root.join("takes")).unwrap().count(), 2);

        assert!(
            ensure_take_render_with_progress(
                project,
                "take-1",
                VocalEffectPreset::Theater,
                &mut |_| panic!("cached mix reported progress")
            )
            .unwrap()
            .is_none()
        );
        project.set_key_shift_semitones(-12).unwrap();
        assert!(
            ensure_take_render(project, "take-1", VocalEffectPreset::Theater)
                .unwrap()
                .is_none()
        );
        fs::remove_file(&theater.path).unwrap();
        assert!(
            ensure_take_render(project, "take-1", VocalEffectPreset::Theater)
                .unwrap()
                .is_some()
        );
        let mut stages = Vec::new();
        assert!(
            ensure_take_render_with_progress(
                project,
                "take-1",
                VocalEffectPreset::Clean,
                &mut |stage| stages.push(stage)
            )
            .unwrap()
            .is_some()
        );
        assert_eq!(stages.first(), Some(&PreparingMix));
        assert!(stages.contains(&MixingVocals(50)));
        assert!(stages.ends_with(&[FinishingMix, SavingProject]));
        assert_eq!(fs::read_dir(root.join("takes")).unwrap().count(), 2);
    }

    fn write_wav(path: &std::path::Path, channels: u16, samples: &[f32]) {
        write_wav_at_rate(path, channels, 44_100, samples);
    }

    fn write_wav_at_rate(path: &std::path::Path, channels: u16, sample_rate: u32, samples: &[f32]) {
        let spec = hound::WavSpec {
            channels,
            sample_rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for sample in samples {
            writer.write_sample(*sample).unwrap();
        }
        writer.finalize().unwrap();
    }
}
