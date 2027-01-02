use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use chrono::{DateTime, FixedOffset, Local};
use k3_core::{
    FileProjectRepository, LyricsTimeline, Project, ProjectPath, ProjectRepository,
    RecordingSession, SeparationState, Take, VocalEffectPreset,
};

pub(crate) const TAKE_TIMESTAMP_FORMAT: &str = "%Y-%m-%d_%H-%M-%S%.3f%z";

use crate::{
    AudioRecorder, PlaybackCommand, PlaybackSnapshot, PlaybackStatus, RecordingFormat,
    RecordingSummary, SessionPlayback, SessionTrackKind,
    mix::{MixOptions, render_mix},
};

pub(crate) fn take_timestamp(id: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_str(id.strip_prefix("take-")?, TAKE_TIMESTAMP_FORMAT).ok()
}

/// Recording start times survive copying the project and rendering new mixes.
pub(crate) fn recorded_at(project: &Project, take: &Take) -> Option<SystemTime> {
    if let Some(timestamp) = take_timestamp(take.id()) {
        return Some(timestamp.into());
    }
    // Older K3 releases used milliseconds since the Unix epoch.
    if let Some(id) = take.id().strip_prefix("take-")
        && id.len() == 13
        && let Ok(millis) = id.parse()
    {
        return UNIX_EPOCH.checked_add(Duration::from_millis(millis));
    }
    fs::metadata(take.dry_audio().resolve(project.root()))
        .ok()?
        .modified()
        .ok()
}

/// GUI 开始录音后可立即展示的信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuiRecordingStarted {
    pub device: String,
}

/// Current work while saving a new take. Only the vocal pass has a known length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingSaveStage {
    Aligning,
    CompressingVocals,
    PreparingMix,
    MixingVocals(u8),
    FinishingMix,
    CompressingMix,
    SavingProject,
}

/// GUI 停止并保存录音后返回的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuiRecordingResult {
    pub take_id: String,
    pub timing: k3_core::RecordingTiming,
    pub applied_ms: i32,
    pub dry_path: PathBuf,
    pub duration: Duration,
    pub device: String,
    pub warning: Option<String>,
}

/// The two monitoring levels are independent of the saved vocal trim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RecordingLevels {
    pub backing: u16,
    pub vocal: u16,
    pub monitor: u16,
}

impl Default for RecordingLevels {
    fn default() -> Self {
        Self {
            backing: 100,
            vocal: 100,
            monitor: 100,
        }
    }
}

impl RecordingLevels {
    fn backing_volume(self, master: f32) -> f32 {
        master * f32::from(self.backing.min(100)) / 100.0
    }
}

/// 拥有一次 GUI 录音所需的播放、麦克风和工程事务。
///
/// GUI 只负责在后台线程调用此接口，不直接接触音频设备回调。
#[derive(Default)]
pub struct GuiRecordingController {
    active: Option<ActiveRecording>,
    preview: Option<crate::recorder::MicPreview>,
    levels: RecordingLevels,
    format: RecordingFormat,
    monitor_input: crate::MonitorInput,
}

struct ActiveRecording {
    recorder: AudioRecorder,
    session: RecordingSession,
    playback: SessionPlayback,
    master: f32,
    paths: RecordingPaths,
    effect_preset: VocalEffectPreset,
}

impl GuiRecordingController {
    /// Replace or close the rehearsal monitor without creating a take.
    ///
    /// # Errors
    ///
    /// Returns an error if recording is active or a device cannot be opened.
    pub fn set_preview(
        &mut self,
        config: Option<crate::MonitorConfig>,
    ) -> Result<(), Box<dyn Error>> {
        self.preview = None;
        if let Some(config) = config {
            if self.active.is_some() {
                return Err("a recording is already active".into());
            }
            self.preview = Some(crate::recorder::MicPreview::open(config)?);
        }
        Ok(())
    }

    pub fn take_preview_error(&mut self) -> Option<String> {
        let error = self.preview.as_ref()?.error()?;
        self.preview = None;
        Some(error)
    }

    pub fn tune_preview(&self, settings: k3_core::VocalSettings) {
        if let Some(preview) = &self.preview {
            preview.control.tune(settings);
        }
    }

    #[must_use]
    pub fn take_meter(&self) -> Option<crate::VocalMeter> {
        self.preview
            .as_ref()
            .map(|preview| preview.control.take_meter())
            .or_else(|| self.active.as_ref().map(|take| take.recorder.take_meter()))
    }

    #[must_use]
    pub fn is_recording(&self) -> bool {
        self.active.is_some()
    }

    pub fn set_format(&mut self, format: RecordingFormat) {
        self.format = format;
    }

    pub fn set_monitor_input(&mut self, input: crate::MonitorInput) {
        self.monitor_input = input;
    }

    pub fn set_levels(&mut self, levels: RecordingLevels) {
        if let Some(preview) = &self.preview {
            preview.control.set_level(levels.monitor);
        }
        if let Some(active) = &mut self.active {
            if levels.backing != self.levels.backing {
                active.playback.execute(PlaybackCommand::SetVolume(
                    levels.backing_volume(active.master),
                ));
            }
            active.recorder.set_monitor_level(levels.monitor);
        }
        self.levels = levels;
    }

    /// 从头播放伴奏并开始采集默认麦克风。
    ///
    /// # Errors
    ///
    /// 工程、伴奏、输入设备或输出设备不可用时返回错误。
    pub fn start(
        &mut self,
        project_root: &Path,
        monitoring: bool,
        volume: f32,
        effect_preset: VocalEffectPreset,
        corrections: &std::collections::BTreeMap<String, i32>,
    ) -> Result<GuiRecordingStarted, Box<dyn Error>> {
        if self.active.is_some() {
            return Err("a recording is already active".into());
        }
        self.preview = None;
        let project = FileProjectRepository.open(project_root)?;
        let paths = RecordingPaths::with_format(&project, self.format)?;
        let mut session = RecordingSession::new(project.clone());
        session.arm()?;

        let mut playback = SessionPlayback::open(&project);
        if !playback.has_track(SessionTrackKind::Accompaniment) {
            return Err("project accompaniment is unavailable".into());
        }
        playback.switch_track(SessionTrackKind::Accompaniment);
        playback.execute(PlaybackCommand::SetVolume(
            self.levels.backing_volume(volume),
        ));
        if let Some(error) = playback.error() {
            return Err(error.to_owned().into());
        }
        playback.prepare_recording()?;

        let mut recorder = playback.begin_capture_with_monitor(
            &paths.dry_temporary_path,
            crate::MonitorConfig {
                enabled: monitoring,
                level: self.levels.monitor,
                preset: effect_preset,
                input: self.monitor_input,
            },
        )?;
        recorder.calibrate(corrections);
        let device = recorder.device().to_owned();
        if let Err(error) = playback.start_recording_playback(&recorder) {
            cleanup_failed_start(recorder, &paths.dry_temporary_path);
            return Err(error);
        }
        if let Err(error) = session.start() {
            cleanup_failed_start(recorder, &paths.dry_temporary_path);
            return Err(error.into());
        }

        self.active = Some(ActiveRecording {
            recorder,
            session,
            playback,
            master: volume,
            paths,
            effect_preset,
        });
        Ok(GuiRecordingStarted { device })
    }

    pub fn set_monitoring(&self, enabled: bool) {
        if let Some(active) = &self.active {
            active.recorder.set_monitoring(enabled);
        }
    }

    /// 在录音播放实例上执行音量或跳转命令，并在跳转后记录录音时间轴锚点。
    pub fn execute(&mut self, command: PlaybackCommand) -> Option<PlaybackSnapshot> {
        let active = self.active.as_mut()?;
        let was_playing = active.playback.snapshot().status == PlaybackStatus::Playing;
        let anchors_timeline = matches!(
            command,
            PlaybackCommand::SeekBy(_)
                | PlaybackCommand::SeekTo(_)
                | PlaybackCommand::Restart
                | PlaybackCommand::SwitchTrack(_)
                | PlaybackCommand::SetKeyShift(_)
        );
        let mut snapshot = match command {
            PlaybackCommand::SetVolume(volume) => {
                active.master = volume.clamp(0.0, 1.0);
                active.playback.execute(PlaybackCommand::SetVolume(
                    self.levels.backing_volume(active.master),
                ))
            }
            PlaybackCommand::SetKeyShift(semitones) => {
                if active.session.set_key_shift_semitones(semitones).is_ok() {
                    let _ = active.playback.set_key_shift(semitones);
                }
                active.playback.snapshot()
            }
            command => active.playback.execute(command),
        };
        let resumed = snapshot.status == PlaybackStatus::Playing && !was_playing;
        if snapshot.error.is_none() {
            if was_playing && snapshot.status == PlaybackStatus::Paused {
                active
                    .recorder
                    .mark_transport(active.playback.monitor_player(), None);
            } else if resumed || (anchors_timeline && snapshot.status == PlaybackStatus::Playing) {
                active
                    .recorder
                    .mark_transport(active.playback.monitor_player(), Some(snapshot.position));
            }
        }
        snapshot.volume = active.master;
        Some(snapshot)
    }

    /// 刷新并返回录音伴奏的播放快照。
    pub fn snapshot(&mut self) -> Option<PlaybackSnapshot> {
        let active = self.active.as_mut()?;
        active.playback.refresh_stream_error();
        let mut snapshot = active.playback.snapshot();
        snapshot.volume = active.master;
        Some(snapshot)
    }

    /// 停止采集、保存 dry take，并原子写回 `project.json`。
    ///
    /// # Errors
    ///
    /// WAV 完成、文件移动或工程保存失败时返回错误。
    pub fn stop(&mut self) -> Result<GuiRecordingResult, Box<dyn Error>> {
        self.stop_with_progress(|_| {})
    }

    /// Stop capture and report save progress on the calling thread.
    ///
    /// # Errors
    /// Returns the same capture and persistence errors as [`Self::stop`].
    pub fn stop_with_progress(
        &mut self,
        mut progress: impl FnMut(RecordingSaveStage),
    ) -> Result<GuiRecordingResult, Box<dyn Error>> {
        let Some(active) = self.active.take() else {
            return Err("no recording is active".into());
        };
        finish_recording(active, self.levels.vocal, &mut progress)
    }

    /// Stop capture without rendering a mix or committing a take.
    ///
    /// # Errors
    ///
    /// Returns an error if the temporary recording could not be removed.
    pub fn abort(&mut self) -> std::io::Result<()> {
        let Some(active) = self.active.take() else {
            return Ok(());
        };
        // Wait for the writer to release the WAV even though its audio is unwanted.
        let _ = active.recorder.stop();
        match fs::remove_file(active.paths.dry_temporary_path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}

fn cleanup_failed_start(recorder: AudioRecorder, temporary: &Path) {
    let _ = recorder.stop();
    let _ = fs::remove_file(temporary);
}

fn finish_recording(
    active: ActiveRecording,
    vocal_percent: u16,
    progress: &mut dyn FnMut(RecordingSaveStage),
) -> Result<GuiRecordingResult, Box<dyn Error>> {
    let ActiveRecording {
        recorder,
        mut session,
        playback,
        master: _,
        paths,
        effect_preset,
    } = active;
    progress(RecordingSaveStage::Aligning);
    let summary = recorder.stop_on_timeline(&paths.dry_final_path)?;
    let lyrics = playback.snapshot().lyrics;
    drop(playback);
    save_completed_recording(
        &mut session,
        paths,
        summary,
        lyrics.as_deref(),
        effect_preset,
        vocal_percent,
        progress,
    )
}

fn save_completed_recording(
    session: &mut RecordingSession,
    paths: RecordingPaths,
    summary: RecordingSummary,
    lyrics: Option<&LyricsTimeline>,
    effect_preset: VocalEffectPreset,
    vocal_percent: u16,
    progress: &mut dyn FnMut(RecordingSaveStage),
) -> Result<GuiRecordingResult, Box<dyn Error>> {
    let (take, storage_warning) = paths.complete_with_progress(
        session.project(),
        &summary,
        lyrics,
        effect_preset,
        vocal_percent,
        progress,
    )?;
    let RecordingSummary {
        device,
        duration,
        warning,
        timing,
    } = summary;
    let dry_path = take.dry_audio().resolve(session.project().root());
    progress(RecordingSaveStage::SavingProject);
    session.stop(take)?;
    FileProjectRepository.save(session.project_mut())?;
    let warning = match (warning, storage_warning) {
        (Some(recording), Some(mix)) => Some(format!("{recording}; {mix}")),
        (Some(recording), None) => Some(recording),
        (None, Some(mix)) => Some(mix),
        (None, None) => None,
    };
    Ok(GuiRecordingResult {
        take_id: paths.id,
        timing,
        applied_ms: timing.compensation_ms(session.project().latency_compensation_ms()),
        dry_path,
        duration,
        device,
        warning,
    })
}

/// Temporary and final paths for a new recording and its mix.
pub struct RecordingPaths {
    pub id: String,
    format: RecordingFormat,
    pub dry_temporary_path: PathBuf,
    pub dry_final_path: PathBuf,
}

impl RecordingPaths {
    /// Names a take using the local date, time, and UTC offset at recording start.
    ///
    /// # Errors
    /// Returns an error if the project already has this take or one of its paths is occupied.
    pub fn new(project: &Project) -> Result<Self, Box<dyn Error>> {
        Self::with_format(project, RecordingFormat::default())
    }

    /// Reserves the naming scheme and format at the start of capture.
    ///
    /// # Errors
    /// Returns an error if an output path already exists.
    pub fn with_format(project: &Project, format: RecordingFormat) -> Result<Self, Box<dyn Error>> {
        Self::at(project, Local::now().fixed_offset(), format)
    }

    fn at(
        project: &Project,
        timestamp: DateTime<FixedOffset>,
        format: RecordingFormat,
    ) -> Result<Self, Box<dyn Error>> {
        let id = format!("take-{}", timestamp.format(TAKE_TIMESTAMP_FORMAT));
        let dry_relative_path = format!("takes/{id}-dry.wav");
        let dry_final_path = project.root().join(&dry_relative_path);
        let dry_temporary_path = project.root().join(format!("takes/.{id}-dry.wav.partial"));

        if project.take(&id).is_some()
            || [
                &dry_final_path,
                &dry_temporary_path,
                &dry_final_path.with_extension("flac"),
                &project.root().join(format!("takes/{id}-mix.wav")),
                &project
                    .root()
                    .join(format!("takes/{id}-mix.{}", format.mix_extension())),
            ]
            .into_iter()
            .any(|path| path.exists())
        {
            return Err(format!("recording destination already exists for {id}").into());
        }
        Ok(Self {
            id,
            format,
            dry_temporary_path,
            dry_final_path,
        })
    }

    /// Finalize a time-aligned capture for either frontend. Keep the original WAV
    /// whenever compression fails so a missing codec cannot lose a recording.
    ///
    /// # Errors
    /// Returns an error if a generated project path is invalid.
    pub fn complete(
        &self,
        project: &Project,
        summary: &RecordingSummary,
        lyrics: Option<&LyricsTimeline>,
        preset: VocalEffectPreset,
        vocal_percent: u16,
    ) -> Result<(Take, Option<String>), Box<dyn Error>> {
        self.complete_with_progress(project, summary, lyrics, preset, vocal_percent, &mut |_| {})
    }

    fn complete_with_progress(
        &self,
        project: &Project,
        summary: &RecordingSummary,
        lyrics: Option<&LyricsTimeline>,
        preset: VocalEffectPreset,
        vocal_percent: u16,
        progress: &mut dyn FnMut(RecordingSaveStage),
    ) -> Result<(Take, Option<String>), Box<dyn Error>> {
        let mut warnings = Vec::new();
        let mut format = self.format;
        let mut dry = ProjectPath::new(format!("takes/{}-dry.wav", self.id))?;
        if format != RecordingFormat::Original {
            progress(RecordingSaveStage::CompressingVocals);
            let flac = ProjectPath::new(format!("takes/{}-dry.flac", self.id))?;
            match crate::take_audio::encode(&self.dry_final_path, &flac.resolve(project.root())) {
                Ok(()) => {
                    dry = flac;
                    if let Err(error) = fs::remove_file(&self.dry_final_path) {
                        warnings.push(format!("cannot remove temporary dry WAV: {error}"));
                    }
                }
                Err(error) => {
                    warnings.push(format!("kept WAV recording: {error}"));
                    format = RecordingFormat::Original;
                }
            }
        }
        let timing = &summary.timing;
        let keep_outro = lyrics
            .and_then(|timeline| {
                timeline
                    .lines()
                    .iter()
                    .rev()
                    .find(|line| !line.text.trim().is_empty())
            })
            .is_some_and(|last| summary.duration >= last.at);
        let mut take = Take::new(self.id.clone(), dry)
            .with_backing_outro(keep_outro)
            .with_effect_preset(preset)
            .with_vocal_level(vocal_percent);
        match save_mix(project, &take, timing, format, &mut warnings, progress) {
            Ok(mix) => take = take.with_mix_audio_at_key(mix, project.key_shift_semitones()),
            Err(error) => warnings.push(format!("cannot render mix preview: {error}")),
        }
        let take = take.with_recording_timing(*timing, project.latency_compensation_ms());
        Ok((take, (!warnings.is_empty()).then(|| warnings.join("; "))))
    }
}

fn save_mix(
    project: &Project,
    take: &Take,
    timing: &k3_core::RecordingTiming,
    format: RecordingFormat,
    warnings: &mut Vec<String>,
    progress: &mut dyn FnMut(RecordingSaveStage),
) -> Result<ProjectPath, Box<dyn Error>> {
    let SeparationState::Ready(manifest) = project.separation() else {
        return Err("project accompaniment is unavailable".into());
    };
    let root = project.root();
    let staged = tempfile::NamedTempFile::new_in(root.join("takes"))?.into_temp_path();
    progress(RecordingSaveStage::PreparingMix);
    render_mix(
        &manifest.accompaniment.resolve(root),
        &take.dry_audio().resolve(root),
        &staged,
        project.latency_compensation_ms(),
        project.key_shift_semitones(),
        MixOptions::recorded(take, timing),
        &mut |percent| {
            progress(if percent == 100 {
                RecordingSaveStage::FinishingMix
            } else {
                RecordingSaveStage::MixingVocals(percent)
            });
        },
    )?;
    if format != RecordingFormat::Original {
        progress(RecordingSaveStage::CompressingMix);
        let mix = ProjectPath::new(format!(
            "takes/{}-mix.{}",
            take.id(),
            format.mix_extension()
        ))?;
        match crate::take_audio::encode(&staged, &mix.resolve(root)) {
            Ok(()) => return Ok(mix),
            Err(error) => warnings.push(format!("keeping WAV mix: {error}")),
        }
    }
    let wav = ProjectPath::new(format!("takes/{}-mix.wav", take.id()))?;
    staged.persist_noclobber(wav.resolve(root))?;
    Ok(wav)
}

#[cfg(test)]
mod tests {
    use super::{RecordingPaths, save_completed_recording};
    use crate::{LoadedProject, TrackKind, render_and_save_take};
    use k3_core::{FileProjectRepository, ProjectRepository, RecordingSession, VocalEffectPreset};
    use std::{fs, time::Duration};

    fn prepare_recording_project(root: &std::path::Path) {
        fs::create_dir(root.join("stems")).unwrap();
        fs::create_dir(root.join("takes")).unwrap();
        write_wav(&root.join("stems/accompaniment.wav"), 2, &[0.2; 8]);
        write_wav(&root.join("takes/dry.wav"), 1, &[0.0; 4]);
        fs::write(
            root.join("project.json"),
            r#"{
  "schema_version": 1,
  "id": "135a282d-5915-4b7f-a8da-1c5beff3eee3",
  "title": "Recording",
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
  "takes": [],
  "latency_compensation_ms": 0,
  "effects_schema_version": 1
}"#,
        )
        .unwrap();
    }

    #[test]
    fn backing_level_scales_the_master_independently_of_voice_and_monitor() {
        let levels = super::RecordingLevels {
            backing: 50,
            monitor: 400,
            vocal: 0,
        };
        assert!((levels.backing_volume(0.8) - 0.4).abs() < 0.0001);
        assert!((levels.backing_volume(0.0)).abs() < 0.0001);
    }

    #[test]
    fn saved_gui_take_contains_backing_audio() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        prepare_recording_project(root);
        let project = FileProjectRepository.open(root).unwrap();
        let timestamp =
            chrono::DateTime::parse_from_rfc3339("2026-12-13T14:30:05.123+08:00").unwrap();
        let paths =
            RecordingPaths::at(&project, timestamp, crate::RecordingFormat::Original).unwrap();
        fs::rename(root.join("takes/dry.wav"), &paths.dry_final_path).unwrap();
        let mut session = RecordingSession::new(project);
        session.arm().unwrap();
        session.start().unwrap();

        save_completed_recording(
            &mut session,
            paths,
            crate::RecordingSummary {
                device: "test microphone".into(),
                duration: Duration::from_millis(4),
                warning: None,
                timing: k3_core::RecordingTiming {
                    capture_to_play_command_ms: Some(4),
                    play_command_to_output_ms: Some(12),
                    ..Default::default()
                },
            },
            None,
            VocalEffectPreset::Church,
            85,
            &mut |_| {},
        )
        .unwrap();

        let mut saved = FileProjectRepository.open(root).unwrap();
        let take = saved.takes().last().unwrap();
        let take_id = "take-2026-12-13_14-30-05.123+0800";
        assert_eq!(take.id(), take_id);
        assert_eq!(
            take.dry_audio().as_str(),
            format!("takes/{take_id}-dry.wav")
        );
        assert_eq!(
            take.mix_audio().unwrap().as_str(),
            format!("takes/{take_id}-mix.wav")
        );
        assert_eq!(take.effect_preset(), VocalEffectPreset::Church);
        assert_eq!(take.vocal_level_percent(), Some(85));
        assert_eq!(take.compensation_ms(0), 16);
        assert_eq!(take.compensation_ms(50), 50);
        let mut dry_reader = hound::WavReader::open(take.dry_audio().resolve(root)).unwrap();
        assert!(
            dry_reader
                .samples::<f32>()
                .all(|sample| sample.unwrap() == 0.0)
        );
        let loaded = LoadedProject::open(root).unwrap();
        let take_path = loaded
            .track(TrackKind::Take)
            .unwrap()
            .path
            .as_ref()
            .unwrap();
        let mut reader = hound::WavReader::open(take_path).unwrap();
        let samples = reader
            .samples::<f32>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(
            samples.len() > 8,
            "church mix should include its reverb tail"
        );
        assert!(
            samples.iter().any(|sample| *sample > 0.1),
            "saved take has no backing audio: {samples:?}"
        );
        let rendered = render_and_save_take(&mut saved, take_id, VocalEffectPreset::Ktv).unwrap();
        assert_eq!(saved.take(take_id).unwrap().compensation_ms(0), 16);
        let mut calibrated = saved.with_take_correction(take_id, 33).unwrap();
        assert_eq!(calibrated.take(take_id).unwrap().compensation_ms(0), 49);
        assert_eq!(saved.take(take_id).unwrap().compensation_ms(0), 16);
        calibrated = calibrated.with_take_correction(take_id, -18).unwrap();
        render_and_save_take(&mut calibrated, take_id, VocalEffectPreset::Ktv).unwrap();
        let reopened = FileProjectRepository.open(root).unwrap();
        let updated = reopened.take(take_id).unwrap();
        assert_eq!(updated.compensation_ms(0), -2);
        assert_eq!(updated.compensation_ms(74), 74);
        assert_eq!(updated.vocal_level_percent(), Some(85));
        assert_eq!(updated.effect_preset(), VocalEffectPreset::Ktv);
        let filename = rendered.path.file_name().unwrap().to_str().unwrap();
        assert!(filename.starts_with(&format!("{take_id}-mix-")));
        assert_eq!(rendered.path.extension(), Some(std::ffi::OsStr::new("wav")));
    }

    #[test]
    fn failed_compression_keeps_the_wav_and_does_not_replace_an_existing_file() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        prepare_recording_project(root);
        let project = FileProjectRepository.open(root).unwrap();
        let paths = RecordingPaths::new(&project).unwrap();
        fs::rename(root.join("takes/dry.wav"), &paths.dry_final_path).unwrap();
        let occupied = paths.dry_final_path.with_extension("flac");
        fs::write(&occupied, b"other take").unwrap();
        let (take, warning) = paths
            .complete(
                &project,
                &crate::RecordingSummary {
                    device: "test microphone".into(),
                    duration: Duration::from_millis(4),
                    warning: None,
                    timing: k3_core::RecordingTiming::default(),
                },
                None,
                VocalEffectPreset::Clean,
                100,
            )
            .unwrap();
        assert!(warning.unwrap().contains("kept WAV recording"));
        assert_eq!(fs::read(occupied).unwrap(), b"other take");
        assert_eq!(take.dry_audio().resolve(root), paths.dry_final_path);
        assert!(paths.dry_final_path.is_file());
        assert_eq!(
            take.mix_audio().unwrap().resolve(root).extension().unwrap(),
            "wav"
        );
        assert_eq!(fs::read_dir(root.join("takes")).unwrap().count(), 3);
    }

    #[test]
    fn last_nonempty_lyric_keeps_the_outro_on_save_and_remix() {
        for (line, expected_frames) in [
            ("[00:00.005]Last", 4),
            ("[00:00.004]Last", 12),
            ("[00:00.003]Last", 12),
            ("[00:00.002]   ", 4),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            prepare_recording_project(root);
            write_wav(&root.join("stems/accompaniment.wav"), 2, &[0.2; 24]);
            let project = FileProjectRepository.open(root).unwrap();
            let paths =
                RecordingPaths::with_format(&project, crate::RecordingFormat::Original).unwrap();
            fs::rename(root.join("takes/dry.wav"), &paths.dry_final_path).unwrap();
            let mut session = RecordingSession::new(project);
            session.arm().unwrap();
            session.start().unwrap();
            let lyrics = k3_core::LyricsTimeline::parse(&format!("{line}\n[00:00.010]  "));
            let saved = save_completed_recording(
                &mut session,
                paths,
                crate::RecordingSummary {
                    device: "test microphone".into(),
                    duration: Duration::from_millis(4),
                    warning: None,
                    timing: k3_core::RecordingTiming::default(),
                },
                Some(&lyrics),
                VocalEffectPreset::Clean,
                100,
                &mut |_| {},
            )
            .unwrap();
            assert_eq!(saved.warning, None);
            assert_eq!(
                hound::WavReader::open(saved.dry_path).unwrap().duration(),
                4
            );
            let mut project = FileProjectRepository.open(root).unwrap();
            let check = |path| {
                let mut mix = hound::WavReader::open(path).unwrap();
                assert_eq!(mix.duration(), expected_frames, "{line}");
                assert!(mix.samples::<f32>().all(|sample| sample.unwrap() > 0.1));
            };
            check(
                project
                    .take(&saved.take_id)
                    .unwrap()
                    .mix_audio()
                    .unwrap()
                    .resolve(root),
            );
            let rebuilt =
                render_and_save_take(&mut project, &saved.take_id, VocalEffectPreset::Clean)
                    .unwrap();
            check(rebuilt.path);
        }
    }

    fn assert_save_progress(stages: &[super::RecordingSaveStage], format: crate::RecordingFormat) {
        use super::RecordingSaveStage::{
            CompressingMix, CompressingVocals, FinishingMix, MixingVocals, PreparingMix,
            SavingProject,
        };
        let mut expected = Vec::new();
        if format != crate::RecordingFormat::Original {
            expected.push(CompressingVocals);
        }
        expected.push(PreparingMix);
        expected.extend((0..100).map(MixingVocals));
        expected.push(FinishingMix);
        if format != crate::RecordingFormat::Original {
            expected.push(CompressingMix);
        }
        expected.push(SavingProject);
        assert_eq!(stages, expected);
    }

    #[test]
    fn saved_formats_remain_seekable_and_keep_their_length_on_remix() {
        use crate::{RecordingFormat, take_audio::playback_source};

        for (format, dry_ext, mix_ext) in [
            (RecordingFormat::Compact, "flac", "opus"),
            (RecordingFormat::Lossless, "flac", "flac"),
            (RecordingFormat::Original, "wav", "wav"),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            prepare_recording_project(root);
            let project = FileProjectRepository.open(root).unwrap();
            let paths = RecordingPaths::with_format(&project, format).unwrap();
            fs::remove_file(root.join("takes/dry.wav")).unwrap();
            // Stop well before the end of the backing, between Opus packets.
            let voice = (0..22_491_u16)
                .map(|i| (f32::from(i) * 0.05).sin() * 0.1)
                .collect::<Vec<_>>();
            write_at_rate(&paths.dry_final_path, 1, 44_100, &voice);
            write_at_rate(
                &root.join("stems/accompaniment.wav"),
                2,
                44_100,
                &vec![0.02; 176_400],
            );
            let mut session = RecordingSession::new(project);
            session.arm().unwrap();
            session.start().unwrap();
            let duration = Duration::from_millis(510);
            let mut stages = Vec::new();
            let saved = save_completed_recording(
                &mut session,
                paths,
                crate::RecordingSummary {
                    device: "test microphone".into(),
                    duration,
                    warning: None,
                    timing: k3_core::RecordingTiming::default(),
                },
                None,
                VocalEffectPreset::Clean,
                100,
                &mut |stage| stages.push(stage),
            )
            .unwrap();
            assert_save_progress(&stages, format);
            assert_eq!(saved.warning, None);
            assert_eq!(saved.dry_path.extension().unwrap(), dry_ext);
            let dry = fs::read(&saved.dry_path).unwrap();
            if dry_ext == "flac" {
                assert_eq!(&dry[..4], b"fLaC");
                // STREAMINFO packs the five bits of (bits per sample - 1) across two bytes.
                assert_eq!((dry[20] & 1) << 4 | dry[21] >> 4, 23);
                let samples = playback_source(&saved.dry_path)
                    .unwrap()
                    .collect::<Vec<_>>();
                assert_eq!(samples.len(), voice.len());
                assert!(
                    samples
                        .iter()
                        .zip(&voice)
                        .all(|(a, b)| (a - b).abs() < 0.000_001)
                );
            }
            let mut project = FileProjectRepository.open(root).unwrap();
            let first = project
                .take(&saved.take_id)
                .unwrap()
                .mix_audio()
                .unwrap()
                .resolve(root);
            assert_eq!(first.extension().unwrap(), mix_ext);
            assert_eq!(
                playback_source(&first).unwrap().total_duration(),
                Some(duration)
            );
            let rebuilt =
                render_and_save_take(&mut project, &saved.take_id, VocalEffectPreset::Clean)
                    .unwrap();
            assert!(!first.exists());
            assert_eq!(rebuilt.path.extension().unwrap(), mix_ext);
            assert_eq!(fs::read(saved.dry_path).unwrap(), dry);
            assert_eq!(fs::read_dir(root.join("takes")).unwrap().count(), 2);
            let mut preview = playback_source(&rebuilt.path).unwrap();
            assert_eq!(preview.total_duration(), Some(duration));
            preview.try_seek(Duration::from_millis(200)).unwrap();
            assert!(preview.take(1024).any(|sample| sample.abs() > 0.04));
        }
    }

    fn write_wav(path: &std::path::Path, channels: u16, samples: &[f32]) {
        write_at_rate(path, channels, 1_000, samples);
    }

    fn write_at_rate(path: &std::path::Path, channels: u16, rate: u32, samples: &[f32]) {
        let spec = hound::WavSpec {
            channels,
            sample_rate: rate,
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
