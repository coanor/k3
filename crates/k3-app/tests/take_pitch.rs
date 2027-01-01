use std::{fs, path::Path, sync::mpsc, time::Duration};

use k3_app::{
    AudioCommand, AudioSnapshot, LoadedProject, PlaybackBackend, PlaybackCommand, PlaybackEngine,
    PlaybackService, PlaybackStatus, TrackKind, render_and_save_take,
};
use k3_core::{FileProjectRepository, ProjectMutation, ProjectRepository, VocalEffectPreset};

struct Monitor(mpsc::Sender<i8>, AudioSnapshot);

impl PlaybackBackend for Monitor {
    fn execute(&mut self, command: AudioCommand) -> Result<AudioSnapshot, String> {
        if let AudioCommand::Load {
            key_shift_semitones,
            position,
            should_play,
            ..
        } = command
        {
            self.0.send(key_shift_semitones).unwrap();
            self.1.position = position;
            self.1.status = if should_play {
                PlaybackStatus::Playing
            } else {
                PlaybackStatus::Paused
            };
        }
        Ok(self.1.clone())
    }
}

fn fixture(root: &Path) -> LoadedProject {
    fs::create_dir(root.join("takes")).unwrap();
    fs::create_dir(root.join("stems")).unwrap();
    // Separate the two tones by channel so the saved mix can be measured directly.
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 8_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut voice = hound::WavWriter::create(root.join("takes/dry.wav"), spec).unwrap();
    let mut backing = hound::WavWriter::create(root.join("stems/backing.wav"), spec).unwrap();
    for frame in 0..16_000_u16 {
        let phase = f32::from(frame) * std::f32::consts::TAU / 8_000.0;
        voice.write_sample((phase * 220.0).sin() * 0.05).unwrap();
        voice.write_sample(0.002_f32).unwrap();
        backing.write_sample(0.0_f32).unwrap();
        backing.write_sample((phase * 440.0).sin() * 0.3).unwrap();
    }
    voice.finalize().unwrap();
    backing.finalize().unwrap();
    fs::write(root.join("project.json"), r#"{
        "schema_version":1,"id":"135a282d-5915-4b7f-a8da-1c5beff3eee3","title":"Key",
        "source":"stems/backing.wav","key_shift_semitones":3,
        "separation":{"status":"ready","details":{
            "vocals":"stems/vocals.wav","accompaniment":"stems/backing.wav",
            "provenance":{"provider":"test","architecture":"test","checkpoint_id":"test",
                "checkpoint_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "profile":"quality"}}},
        "takes":[{"id":"first","dry_audio":"takes/dry.wav","rendered_key_semitones":-2},
                 {"id":"other","dry_audio":"takes/dry.wav"}],
        "latency_compensation_ms":0,"effects_schema_version":1
    }"#).unwrap();
    let mut project = FileProjectRepository.open(root).unwrap();
    render_and_save_take(&mut project, "first", VocalEffectPreset::Clean).unwrap();
    LoadedProject::from_project_with_lyrics_for_take(&project, "first").unwrap()
}

fn check_mix(root: &Path, shift: i8) {
    let project = FileProjectRepository.open(root).unwrap();
    assert_eq!(project.key_shift_semitones(), 3);
    assert_eq!(project.take("other").unwrap().transpose_semitones(), 0);
    let take = project.take("first").unwrap();
    assert_eq!(take.rendered_key_semitones(), -2);
    assert_eq!(take.transpose_semitones(), shift);
    let path = take.mix_audio().unwrap().resolve(root);
    let mut reader = hound::WavReader::open(path).unwrap();
    assert_eq!(reader.duration(), 16_000);
    let samples: Vec<f32> = reader.samples().map(Result::unwrap).collect();
    for (channel, base) in [220.0, 440.0 * 2_f32.powf(-2.0 / 12.0)]
        .into_iter()
        .enumerate()
    {
        let frames = samples.as_chunks::<2>().0;
        let crossings = frames[4000..12001]
            .windows(2)
            .filter(|w| w[0][channel] <= 0.0 && w[1][channel] > 0.0)
            .count();
        let hz = f32::from(u16::try_from(crossings).unwrap());
        let expected = base * 2_f32.powf(f32::from(shift) / 12.0);
        assert!(
            (hz - expected).abs() < 9.0,
            "channel {channel}: {hz} Hz, expected {expected}"
        );
    }
}

#[test]
fn preview_and_saved_mix_follow_the_take_without_changing_speed_or_project_key() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let loaded = fixture(root);
    let dry = fs::read(root.join("takes/dry.wav")).unwrap();
    let (tx, rx) = mpsc::channel();
    let mut engine = PlaybackEngine::new(Monitor(tx, AudioSnapshot::default()));
    let position = Duration::from_millis(400);
    engine.execute(PlaybackCommand::LoadTakeAt {
        project: loaded,
        position,
        should_play: true,
    });
    assert_eq!(rx.try_recv().unwrap(), 0);
    for (target, delta) in [(4, 4), (-3, -7), (0, 3)] {
        let preview = engine.execute(PlaybackCommand::SetKeyShift(target));
        assert_eq!(rx.try_recv().unwrap(), delta);
        assert_eq!(preview.status, PlaybackStatus::Playing);
        assert_eq!(preview.position, position);
        assert_eq!(preview.key_shift_semitones, target);
        let committed = engine.save_take_shift(true).unwrap().unwrap();
        check_mix(root, target);
        let loaded = LoadedProject::from_project_with_lyrics_for_take(&committed, "first").unwrap();
        let reopened = engine.execute(PlaybackCommand::LoadTakeAt {
            project: loaded,
            position,
            should_play: true,
        });
        assert_eq!(reopened.key_shift_semitones, target);
        assert_eq!(rx.try_recv().unwrap(), 0);
    }
    let backing = engine.execute(PlaybackCommand::SwitchTrack(TrackKind::Accompaniment));
    assert_eq!(backing.key_shift_semitones, 3);
    assert_eq!(rx.try_recv().unwrap(), 3);
    assert_eq!(fs::read(root.join("takes/dry.wav")).unwrap(), dry);
}

#[test]
fn idle_playback_commits_the_shift_without_restarting_the_track() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let loaded = fixture(root);
    let (tx, rx) = mpsc::channel();
    let service = PlaybackService::start(Monitor(tx, AudioSnapshot::default()));
    let snapshots = service.subscribe().unwrap();
    service.execute(PlaybackCommand::LoadTake(loaded)).unwrap();
    let preview = service.execute(PlaybackCommand::SetKeyShift(2)).unwrap();
    assert!(preview.saving_take_key);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = snapshots
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .unwrap();
        assert!(snapshot.error.is_none(), "{:?}", snapshot.error);
        if snapshot.key_shift_semitones == 2 && !snapshot.saving_take_key {
            assert_eq!(snapshot.status, PlaybackStatus::Playing);
            break;
        }
    }
    assert_eq!(rx.try_iter().collect::<Vec<_>>(), [0, 2]);
    check_mix(root, 2);
    let mut project = FileProjectRepository.open(root).unwrap();
    render_and_save_take(&mut project, "first", VocalEffectPreset::Studio).unwrap();
    render_and_save_take(&mut project, "first", VocalEffectPreset::Clean).unwrap();
    check_mix(root, 2);
}

#[test]
fn closing_flushes_only_the_last_preview_and_failed_saves_preserve_the_mix() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let loaded = fixture(root);
    let (tx, _rx) = mpsc::channel();
    let service = PlaybackService::start(Monitor(tx.clone(), AudioSnapshot::default()));
    service.execute(PlaybackCommand::LoadTake(loaded)).unwrap();
    for _ in 0..3 {
        service
            .dispatch(PlaybackCommand::AdjustKeyShift(-1))
            .unwrap();
    }
    drop(service);
    check_mix(root, -3);
    let project = FileProjectRepository.open(root).unwrap();
    let loaded = LoadedProject::from_project_with_lyrics_for_take(&project, "first").unwrap();
    let mut engine = PlaybackEngine::new(Monitor(tx, AudioSnapshot::default()));
    engine.execute(PlaybackCommand::LoadTake(loaded));
    engine.execute(PlaybackCommand::SetKeyShift(2));
    FileProjectRepository
        .apply(root, ProjectMutation::SetLatencyCompensation(50))
        .unwrap();
    assert!(engine.save_take_shift(true).is_err());
    check_mix(root, -3);
    assert_eq!(fs::read_dir(root.join("takes")).unwrap().count(), 2);
}
