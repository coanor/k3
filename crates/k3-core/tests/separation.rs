mod support;

use std::{fs, path::Path};

use k3_core::{
    CheckpointSha256, FileProjectRepository, ModelProvenance, ProjectMutation, ProjectPath,
    ProjectRepository, SeparationFailure, SeparationManifest, SeparationProfile, SeparationState,
    SongPreparation, StemSeparator,
};

struct SuccessfulSeparator;

impl StemSeparator for SuccessfulSeparator {
    fn separate(
        &mut self,
        input: &Path,
        profile: SeparationProfile,
    ) -> Result<SeparationManifest, SeparationFailure> {
        assert!(input.ends_with("source/song.wav"));
        assert_eq!(profile, SeparationProfile::Quality);
        Ok(SeparationManifest {
            vocals: Some(ProjectPath::new("stems/vocals.wav").unwrap()),
            accompaniment: ProjectPath::new("stems/accompaniment.wav").unwrap(),
            backing_vocals: None,
            provenance: ModelProvenance {
                provider: "local-worker".into(),
                architecture: "mel-band-roformer".into(),
                checkpoint_id: "vocals-v1".into(),
                checkpoint_sha256: CheckpointSha256::new("a".repeat(64)).unwrap(),
                profile,
                backing_vocals_model: None,
            },
        })
    }
}

struct FailingSeparator;

struct VersionedSeparator;

impl StemSeparator for VersionedSeparator {
    fn separate(
        &mut self,
        _input: &Path,
        profile: SeparationProfile,
    ) -> Result<SeparationManifest, SeparationFailure> {
        Ok(SeparationManifest {
            vocals: Some(ProjectPath::new("stems/vocals-new.wav").unwrap()),
            accompaniment: ProjectPath::new("stems/accompaniment-new.wav").unwrap(),
            backing_vocals: None,
            provenance: ModelProvenance {
                provider: "local-worker".into(),
                architecture: "mel-band-roformer".into(),
                checkpoint_id: "vocals-v2".into(),
                checkpoint_sha256: CheckpointSha256::new("d".repeat(64)).unwrap(),
                profile,
                backing_vocals_model: None,
            },
        })
    }
}

impl StemSeparator for FailingSeparator {
    fn separate(
        &mut self,
        _input: &Path,
        _profile: SeparationProfile,
    ) -> Result<SeparationManifest, SeparationFailure> {
        Err(SeparationFailure::Worker("model crashed".into()))
    }
}

struct InvalidManifestSeparator;

impl StemSeparator for InvalidManifestSeparator {
    fn separate(
        &mut self,
        _input: &Path,
        profile: SeparationProfile,
    ) -> Result<SeparationManifest, SeparationFailure> {
        Ok(SeparationManifest {
            vocals: Some(ProjectPath::new("stems/vocals.wav").unwrap()),
            accompaniment: ProjectPath::new("exports/not-a-stem.wav").unwrap(),
            backing_vocals: None,
            provenance: ModelProvenance {
                provider: "broken".into(),
                architecture: "broken".into(),
                checkpoint_id: "broken".into(),
                checkpoint_sha256: CheckpointSha256::new("b".repeat(64)).unwrap(),
                profile,
                backing_vocals_model: None,
            },
        })
    }
}

#[test]
fn preparation_records_stems_and_model_provenance() {
    let mut project = support::project_fixture();
    let mut preparation = SongPreparation::new(SuccessfulSeparator);

    preparation
        .prepare(&mut project, SeparationProfile::Quality)
        .unwrap();

    let SeparationState::Ready(manifest) = project.separation() else {
        panic!("expected prepared project")
    };
    assert_eq!(manifest.accompaniment.as_str(), "stems/accompaniment.wav");
    assert_eq!(
        manifest.provenance.checkpoint_sha256.as_str(),
        "a".repeat(64)
    );
}

#[test]
fn preparation_failure_preserves_the_source_and_records_failure() {
    let mut project = support::project_fixture();
    let source = project.source_path();
    let mut preparation = SongPreparation::new(FailingSeparator);

    let error = preparation
        .prepare(&mut project, SeparationProfile::Balanced)
        .unwrap_err();

    assert!(error.to_string().contains("model crashed"));
    assert_eq!(project.source_path(), source);
    assert_eq!(
        project.separation(),
        &SeparationState::Failed {
            message: "model crashed".into()
        }
    );
}

#[test]
fn invalid_worker_manifest_is_recorded_as_a_failure() {
    let mut project = support::project_fixture();
    let mut preparation = SongPreparation::new(InvalidManifestSeparator);

    preparation
        .prepare(&mut project, SeparationProfile::Balanced)
        .unwrap_err();

    assert!(matches!(
        project.separation(),
        SeparationState::Failed { .. }
    ));
}

#[test]
fn preparation_rejects_incomplete_model_provenance() {
    struct IncompleteProvenance;
    impl StemSeparator for IncompleteProvenance {
        fn separate(
            &mut self,
            _input: &Path,
            profile: SeparationProfile,
        ) -> Result<SeparationManifest, SeparationFailure> {
            Ok(SeparationManifest {
                vocals: Some(ProjectPath::new("stems/vocals.wav").unwrap()),
                accompaniment: ProjectPath::new("stems/accompaniment.wav").unwrap(),
                backing_vocals: None,
                provenance: ModelProvenance {
                    provider: String::new(),
                    architecture: "model".into(),
                    checkpoint_id: "v1".into(),
                    checkpoint_sha256: CheckpointSha256::new("c".repeat(64)).unwrap(),
                    profile,
                    backing_vocals_model: None,
                },
            })
        }
    }

    let mut project = support::project_fixture();
    let mut preparation = SongPreparation::new(IncompleteProvenance);

    preparation
        .prepare(&mut project, SeparationProfile::Balanced)
        .unwrap_err();

    assert!(matches!(
        project.separation(),
        SeparationState::Failed { .. }
    ));
}

#[test]
fn preparation_cannot_restart_a_completed_project() {
    let mut project = support::project_fixture();
    let mut preparation = SongPreparation::new(SuccessfulSeparator);
    preparation
        .prepare(&mut project, SeparationProfile::Quality)
        .unwrap();

    let error = preparation
        .prepare(&mut project, SeparationProfile::Quality)
        .unwrap_err();

    assert!(matches!(error, SeparationFailure::InvalidState(_)));
    assert!(matches!(project.separation(), SeparationState::Ready(_)));
}

#[test]
fn repreparation_replaces_a_ready_manifest() {
    let mut project = support::project_fixture();
    let mut preparation = SongPreparation::new(SuccessfulSeparator);
    preparation
        .prepare(&mut project, SeparationProfile::Quality)
        .unwrap();

    preparation
        .reprepare(&mut project, SeparationProfile::Quality)
        .unwrap();

    assert!(matches!(project.separation(), SeparationState::Ready(_)));
}

#[test]
fn failed_repreparation_restores_the_ready_manifest() {
    let mut project = support::project_fixture();
    SongPreparation::new(SuccessfulSeparator)
        .prepare(&mut project, SeparationProfile::Quality)
        .unwrap();
    let previous = project.separation().clone();

    let error = SongPreparation::new(FailingSeparator)
        .reprepare(&mut project, SeparationProfile::Balanced)
        .unwrap_err();

    assert!(error.to_string().contains("model crashed"));
    assert_eq!(project.separation(), &previous);
}

#[test]
fn concurrent_project_change_cannot_pair_old_manifest_with_replaced_stems() {
    let repository = FileProjectRepository;
    let mut stale_separation = support::project_fixture();
    fs::write(
        stale_separation.root().join("stems/vocals.wav"),
        b"old vocals",
    )
    .unwrap();
    fs::write(
        stale_separation.root().join("stems/accompaniment.wav"),
        b"old accompaniment",
    )
    .unwrap();
    SongPreparation::new(SuccessfulSeparator)
        .prepare(&mut stale_separation, SeparationProfile::Quality)
        .unwrap();
    repository.save(&mut stale_separation).unwrap();

    repository
        .apply(stale_separation.root(), ProjectMutation::SetKeyShift(2))
        .unwrap();
    fs::write(
        stale_separation.root().join("stems/vocals-new.wav"),
        b"new vocals",
    )
    .unwrap();
    fs::write(
        stale_separation.root().join("stems/accompaniment-new.wav"),
        b"new accompaniment",
    )
    .unwrap();
    SongPreparation::new(VersionedSeparator)
        .reprepare(&mut stale_separation, SeparationProfile::Quality)
        .unwrap();

    assert!(repository.save(&mut stale_separation).is_err());
    let reopened = repository.open(stale_separation.root()).unwrap();
    let SeparationState::Ready(manifest) = reopened.separation() else {
        panic!("expected previous ready separation")
    };
    assert_eq!(
        manifest.vocals.as_ref().unwrap().as_str(),
        "stems/vocals.wav"
    );
    assert_eq!(reopened.key_shift_semitones(), 2);
    assert_eq!(
        fs::read(
            reopened
                .root()
                .join(manifest.vocals.as_ref().unwrap().as_str())
        )
        .unwrap(),
        b"old vocals"
    );
}
