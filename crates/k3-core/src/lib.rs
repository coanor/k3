//! Domain modules for K3.

pub mod background;
pub use project::storage::{CleanupResult, StemCleanup};
mod lyrics;
mod project;
mod recording;
mod separation;

pub use lyrics::{LyricWord, LyricsLine, LyricsTimeline};
pub use project::{
    AsioTiming, BackingVocalModelProvenance, CheckpointSha256, CreateProject, DuplexTiming,
    FileProjectRepository, KEY_SHIFT_RANGE, ModelProvenance, Project, ProjectError,
    ProjectMutation, ProjectPath, ProjectRepository, ProjectRevision, RecordingTiming,
    SeparationManifest, SeparationProfile, SeparationState, Take, TakeDeletion, VocalEffectPreset,
};
pub use recording::{RecordingError, RecordingSession, RecordingState};
pub use separation::{SeparationFailure, SongPreparation, StemSeparator};
