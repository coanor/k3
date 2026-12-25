use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use chrono::{DateTime, FixedOffset, Local};
use k3_core::{
    FileProjectRepository, Project, ProjectPath, ProjectRepository, RecordingSession,
    SeparationState, Take, VocalEffectPreset,
};

pub(crate) const TAKE_TIMESTAMP_FORMAT: &str = "%Y-%m-%d_%H-%M-%S%.3f%z";

use crate::{
    AudioRecorder, PlaybackCommand, PlaybackSnapshot, PlaybackStatus, RecordingSummary,
    SessionPlayback, SessionTrackKind, render_recorded_take,
};

/// GUI 开始录音后可立即展示的信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuiRecordingStarted {
    pub device: String,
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
    levels: RecordingLevels,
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
    #[must_use]
    pub fn is_recording(&self) -> bool {
        self.active.is_some()
    }

    pub fn set_levels(&mut self, levels: RecordingLevels) {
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
        let project = FileProjectRepository.open(project_root)?;
        let paths = RecordingPaths::new(&project)?;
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

        let mut recorder =
            AudioRecorder::start(&paths.dry_temporary_path, playback.monitor_player(), false)?;
        recorder.calibrate(corrections);
        recorder.set_monitor_level(self.levels.monitor);
        recorder.set_monitoring(monitoring);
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
        let Some(active) = self.active.take() else {
            return Err("no recording is active".into());
        };
        finish_recording(active, self.levels.vocal)
    }

    /// 放弃当前录音并清理临时 WAV。
    pub fn abort(&mut self) {
        let Some(active) = self.active.take() else {
            return;
        };
        let temporary = active.paths.dry_temporary_path.clone();
        let _ = active.recorder.stop();
        let _ = fs::remove_file(temporary);
    }
}

fn cleanup_failed_start(recorder: AudioRecorder, temporary: &Path) {
    let _ = recorder.stop();
    let _ = fs::remove_file(temporary);
}

fn finish_recording(
    active: ActiveRecording,
    vocal_percent: u16,
) -> Result<GuiRecordingResult, Box<dyn Error>> {
    let ActiveRecording {
        recorder,
        mut session,
        playback: _,
        master: _,
        paths,
        effect_preset,
    } = active;
    let summary = recorder.stop_on_timeline(&paths.dry_final_path)?;
    save_completed_recording(&mut session, paths, summary, effect_preset, vocal_percent)
}

fn save_completed_recording(
    session: &mut RecordingSession,
    paths: RecordingPaths,
    summary: RecordingSummary,
    effect_preset: VocalEffectPreset,
    vocal_percent: u16,
) -> Result<GuiRecordingResult, Box<dyn Error>> {
    let RecordingSummary {
        device,
        duration,
        warning,
        timing,
    } = summary;
    let dry_path = ProjectPath::new(paths.dry_relative_path)?;
    let mut take = Take::new(paths.id.clone(), dry_path)
        .with_effect_preset(effect_preset)
        .with_vocal_level(vocal_percent);
    let mix_result = match session.project().separation() {
        SeparationState::Ready(manifest) => render_recorded_take(
            &manifest.accompaniment.resolve(session.project().root()),
            &paths.dry_final_path,
            &paths.mix_temporary_path,
            session.project().latency_compensation_ms(),
            session.project().key_shift_semitones(),
            &take,
            &timing,
        )
        .and_then(|()| {
            fs::rename(&paths.mix_temporary_path, &paths.mix_final_path).map_err(Into::into)
        }),
        _ => Err("project accompaniment is unavailable".into()),
    };
    let mix_warning = match mix_result {
        Ok(()) => {
            take = take.with_mix_audio_at_key(
                ProjectPath::new(paths.mix_relative_path)?,
                session.project().key_shift_semitones(),
            );
            None
        }
        Err(error) => {
            let _ = fs::remove_file(&paths.mix_temporary_path);
            Some(format!("cannot render mix preview: {error}"))
        }
    };
    session
        .stop(take.with_recording_timing(timing, session.project().latency_compensation_ms()))?;
    FileProjectRepository.save(session.project_mut())?;
    let warning = match (warning, mix_warning) {
        (Some(recording), Some(mix)) => Some(format!("{recording}; {mix}")),
        (Some(recording), None) => Some(recording),
        (None, Some(mix)) => Some(mix),
        (None, None) => None,
    };
    Ok(GuiRecordingResult {
        take_id: paths.id,
        timing,
        applied_ms: timing.compensation_ms(session.project().latency_compensation_ms()),
        dry_path: paths.dry_final_path,
        duration,
        device,
        warning,
    })
}

/// Temporary and final paths for a new recording and its mix.
pub struct RecordingPaths {
    pub id: String,
    pub dry_relative_path: String,
    pub dry_temporary_path: PathBuf,
    pub dry_final_path: PathBuf,
    pub mix_relative_path: String,
    pub mix_temporary_path: PathBuf,
    pub mix_final_path: PathBuf,
}

impl RecordingPaths {
    /// Names a take using the local date, time, and UTC offset at recording start.
    ///
    /// # Errors
    /// Returns an error if the project already has this take or one of its paths is occupied.
    pub fn new(project: &Project) -> Result<Self, Box<dyn Error>> {
        Self::at(project, Local::now().fixed_offset())
    }

    fn at(project: &Project, timestamp: DateTime<FixedOffset>) -> Result<Self, Box<dyn Error>> {
        let id = format!("take-{}", timestamp.format(TAKE_TIMESTAMP_FORMAT));
        let dry_relative_path = format!("takes/{id}-dry.wav");
        let dry_final_path = project.root().join(&dry_relative_path);
        let dry_temporary_path = project.root().join(format!("takes/.{id}-dry.wav.partial"));
        let mix_relative_path = format!("takes/{id}-mix.wav");
        let mix_final_path = project.root().join(&mix_relative_path);
        let mix_temporary_path = project.root().join(format!("takes/.{id}-mix.wav.partial"));
        if project.take(&id).is_some()
            || [
                &dry_final_path,
                &dry_temporary_path,
                &mix_final_path,
                &mix_temporary_path,
            ]
            .into_iter()
            .any(|path| path.exists())
        {
            return Err(format!("recording destination already exists for {id}").into());
        }
        Ok(Self {
            id,
            dry_relative_path,
            dry_temporary_path,
            dry_final_path,
            mix_relative_path,
            mix_temporary_path,
            mix_final_path,
        })
    }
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
        let paths = RecordingPaths::at(&project, timestamp).unwrap();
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
            VocalEffectPreset::Church,
            85,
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

    fn write_wav(path: &std::path::Path, channels: u16, samples: &[f32]) {
        let spec = hound::WavSpec {
            channels,
            sample_rate: 1_000,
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
