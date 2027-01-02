//! UI-independent application workflows shared by K3 frontends.

use std::{
    fs, io,
    ops::Range,
    path::PathBuf,
    time::{Duration, SystemTime},
};

pub use k3_core::ProjectRevision;
use k3_core::{
    FileProjectRepository, LyricsTimeline, Project, ProjectError, ProjectRepository,
    SeparationState,
};
use thiserror::Error;
use uuid::Uuid;

mod alignment;
mod audio_config;
mod effects;
mod lyrics_download;
mod mix;
#[cfg(target_os = "linux")]
mod pipewire;
#[cfg(target_os = "linux")]
pub use pipewire::prepare_pipewire;
mod playback;
mod recorder;
mod recording;
mod rodio_backend;
mod rodio_player;
mod session_playback;
mod take_audio;
mod take_pitch;
pub mod updates;

pub use audio_config::RecordingRoute;
pub use lyrics_download::{
    LyricsChoice, LyricsProgress, LyricsSaved, LyricsSearch, default_lyrics_query,
    default_project_lyrics_query, find_lyrics_again, find_missing_lyrics, find_project_lyrics,
    save_lyrics_choice, save_project_lyrics,
};
pub use mix::{
    ensure_take_render, ensure_take_render_with_progress, render_and_save_take,
    render_and_save_take_with_progress, render_recorded_take, render_take_mix,
};
pub use playback::{
    AudioCommand, AudioSnapshot, PlaybackBackend, PlaybackCommand, PlaybackEngine, PlaybackService,
    PlaybackServiceError, PlaybackSnapshot, PlaybackStatus,
};
pub use recorder::{
    AudioRecorder, Calibration, CalibrationError, RecordingSummary, RecordingTimelineAnchor,
    calibrate_recording_route, default_recording_route, place_recording_on_timeline,
};
pub use recording::{
    GuiRecordingController, GuiRecordingResult, GuiRecordingStarted, RecordingLevels,
    RecordingPaths, RecordingSaveStage,
};
pub use rodio_backend::RodioBackend;
pub use rodio_player::{AudioPlayer, MonitorControl, MonitorTap};
pub use session_playback::{SessionPlayback, SessionTrackKind};
pub use take_audio::RecordingFormat;

/// The synchronized lyric rows a frontend should present around the playback position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LyricWindow {
    pub range: Range<usize>,
    pub current: Option<usize>,
}

/// A short cue for the next lyric line, capped at three seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LyricCountdown {
    pub index: usize,
    pub seconds: u8,
}

/// Keeps a small amount of lyric history while reserving most rows for upcoming lines.
#[must_use]
pub fn lyric_window(
    timeline: &LyricsTimeline,
    position: Duration,
    visible_rows: usize,
) -> LyricWindow {
    let total = timeline.lines().len();
    let current = timeline.active_index(position, 0);
    if total == 0 || visible_rows == 0 {
        return LyricWindow {
            range: 0..0,
            current,
        };
    }
    let look_behind = (visible_rows / 4).min(2);
    let mut start = current.map_or(0, |current| current.saturating_sub(look_behind));
    let end = start.saturating_add(visible_rows).min(total);
    start = end.saturating_sub(visible_rows).min(start);
    LyricWindow {
        range: start..end,
        current,
    }
}

/// Returns a visual countdown during the final three seconds before the next lyric.
///
/// Intervals shorter than one second are ignored so rapid lyrics do not flicker continuously.
#[must_use]
pub fn lyric_countdown(timeline: &LyricsTimeline, position: Duration) -> Option<LyricCountdown> {
    let next = timeline.lines().partition_point(|line| line.at <= position);
    let next_line = timeline.lines().get(next)?;
    let interval_start = next
        .checked_sub(1)
        .map_or(Duration::ZERO, |index| timeline.lines()[index].at);
    if next_line.at.saturating_sub(interval_start) < Duration::from_secs(1) {
        return None;
    }

    let remaining = next_line.at.saturating_sub(position);
    if remaining.is_zero() || remaining > Duration::from_secs(3) {
        return None;
    }
    let seconds = remaining.as_nanos().div_ceil(1_000_000_000);
    Some(LyricCountdown {
        index: next,
        seconds: u8::try_from(seconds).ok()?,
    })
}

/// A project row ready for presentation by any K3 frontend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectSummary {
    pub id: Uuid,
    pub title: String,
    pub path: PathBuf,
    pub source_available: bool,
    pub separation: ProjectSeparation,
    pub created_at: Option<SystemTime>,
    pub take_count: usize,
    pub last_recorded_at: Option<SystemTime>,
    pub document_revision: Option<ProjectRevision>,
}

/// Saved state, independent of the current session's work queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectSeparation {
    Original,
    Ready,
    Failed,
}

/// Presentation order for a scanned project library.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectOrder {
    #[default]
    NameAscending,
    NameDescending,
    RecordedNewest,
    RecordedOldest,
    CreatedNewest,
    CreatedOldest,
}

/// Discovers durable K3 projects without exposing repository details to frontends.
pub struct ProjectLibrary;

impl ProjectLibrary {
    /// Scans one projects root and returns valid projects in stable title order.
    ///
    /// Directories that do not contain a readable K3 project are ignored. A project whose
    /// source media has disappeared remains visible and is marked unavailable.
    ///
    /// # Errors
    ///
    /// Returns an error when the root is not a directory or cannot be read.
    pub fn scan(root: &std::path::Path) -> Result<Vec<ProjectSummary>, LibraryError> {
        if !root.is_dir() {
            return Err(LibraryError::NotDirectory(root.to_path_buf()));
        }
        let repository = FileProjectRepository;
        let mut projects = Vec::new();
        for entry in fs::read_dir(root)? {
            let path = entry?.path();
            let Ok(project) = repository.open(&path) else {
                continue;
            };
            let source = fs::metadata(project.source_path()).ok();
            // project.json is replaced on each save. The directory and copied
            // source are independent of key changes, lyrics edits and remixes.
            let created_at = fs::metadata(project.root())
                .and_then(|metadata| metadata.created())
                .ok()
                .or_else(|| source.as_ref()?.modified().ok());
            projects.push(ProjectSummary {
                id: project.id(),
                title: project.title().to_owned(),
                source_available: source.is_some_and(|metadata| metadata.is_file()),
                separation: match project.separation() {
                    SeparationState::Ready(_) => ProjectSeparation::Ready,
                    SeparationState::Failed { .. } => ProjectSeparation::Failed,
                    SeparationState::NotRequested | SeparationState::Running => {
                        ProjectSeparation::Original
                    }
                },
                created_at,
                take_count: project.takes().len(),
                last_recorded_at: Self::last_recorded_at(&project),
                document_revision: project.document_revision().cloned(),
                path,
            });
        }
        projects.sort_by(|left, right| {
            left.title
                .to_lowercase()
                .cmp(&right.title.to_lowercase())
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(projects)
    }

    /// Returns the most recent recording start among the remaining takes.
    #[must_use]
    pub fn last_recorded_at(project: &Project) -> Option<SystemTime> {
        project
            .takes()
            .iter()
            .filter_map(|take| recording::recorded_at(project, take))
            .max()
    }

    /// Returns matching rows without changing the scanned library's title order.
    /// Stable date sorts keep ties in title order and unknown dates last.
    #[must_use]
    pub fn ordered<'a>(
        projects: &'a [ProjectSummary],
        query: &str,
        order: ProjectOrder,
    ) -> Vec<&'a ProjectSummary> {
        use std::cmp::Reverse;
        let mut rows = Self::filter(projects, query);
        match order {
            ProjectOrder::NameAscending => {}
            ProjectOrder::NameDescending => rows.reverse(),
            ProjectOrder::RecordedNewest => rows.sort_by_key(|p| Reverse(p.last_recorded_at)),
            ProjectOrder::RecordedOldest => {
                rows.sort_by_key(|p| (p.last_recorded_at.is_none(), p.last_recorded_at));
            }
            ProjectOrder::CreatedNewest => rows.sort_by_key(|p| Reverse(p.created_at)),
            ProjectOrder::CreatedOldest => {
                rows.sort_by_key(|p| (p.created_at.is_none(), p.created_at));
            }
        }
        rows
    }

    /// Filters a previously scanned library by a Unicode title substring.
    #[must_use]
    pub fn filter<'a>(projects: &'a [ProjectSummary], query: &str) -> Vec<&'a ProjectSummary> {
        let query = query.trim().to_lowercase();
        projects
            .iter()
            .filter(|project| query.is_empty() || project.title.to_lowercase().contains(&query))
            .collect()
    }
}

/// Audio sources a frontend may select for project playback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackKind {
    Original,
    Accompaniment,
    Vocals,
    Take,
}

impl TrackKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::Accompaniment => "Accompaniment",
            Self::Vocals => "Vocals",
            Self::Take => "Take",
        }
    }
}

/// One selectable project track, including unavailable tracks so a UI can explain them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectTrack {
    pub kind: TrackKind,
    pub path: Option<PathBuf>,
}

impl ProjectTrack {
    #[must_use]
    pub fn available(&self) -> bool {
        self.path.as_ref().is_some_and(|path| path.is_file())
    }
}

/// The take whose file is loaded, including the shift already baked into it.
#[derive(Clone, Debug)]
pub struct LoadedTake {
    pub id: String,
    pub transpose_semitones: i8,
}

impl From<&k3_core::Take> for LoadedTake {
    fn from(take: &k3_core::Take) -> Self {
        Self {
            id: take.id().to_owned(),
            transpose_semitones: take.transpose_semitones(),
        }
    }
}

/// Project data prepared for playback without exposing JSON or repository details.
#[derive(Clone, Debug)]
pub struct LoadedProject {
    pub id: Uuid,
    pub title: String,
    pub root: PathBuf,
    pub tracks: Vec<ProjectTrack>,
    pub lyrics: Option<LyricsTimeline>,
    pub key_shift_semitones: i8,
    pub take: Option<LoadedTake>,
    pub document_revision: Option<ProjectRevision>,
}

impl LoadedProject {
    /// Opens one durable project and resolves the media needed for presentation and playback.
    ///
    /// # Errors
    ///
    /// Returns an error when the project, lyrics, or referenced paths cannot be read.
    pub fn open(root: &std::path::Path) -> Result<Self, LoadProjectError> {
        let project = FileProjectRepository.open(root)?;
        Ok(Self::from_project_with_lyrics(&project)?)
    }

    /// Builds playback data from an already opened project, including its lyrics.
    ///
    /// # Errors
    ///
    /// Returns an error when the project's lyrics cannot be read.
    pub fn from_project_with_lyrics(project: &Project) -> Result<Self, io::Error> {
        let mut loaded = Self::from_project(project);
        loaded.lyrics = project
            .lyrics()
            .map(|lyrics| lyrics.resolve(project.root()))
            .filter(|path| path.is_file())
            .map(fs::read_to_string)
            .transpose()?
            .map(|text| LyricsTimeline::parse(&text));
        Ok(loaded)
    }

    /// Builds playback data for one existing take while keeping the project's other tracks.
    ///
    /// # Errors
    ///
    /// Returns an error when the take is missing or its lyrics cannot be read.
    pub fn from_project_with_lyrics_for_take(
        project: &Project,
        take_id: &str,
    ) -> Result<Self, LoadProjectError> {
        let take = project
            .take(take_id)
            .ok_or_else(|| ProjectError::TakeNotFound(take_id.to_owned()))?;
        let mut loaded = Self::from_project_with_lyrics(project)?;
        loaded.take = Some(take.into());
        let path = take
            .mix_audio()
            .unwrap_or_else(|| take.dry_audio())
            .resolve(project.root());
        if let Some(track) = loaded
            .tracks
            .iter_mut()
            .find(|track| track.kind == TrackKind::Take)
        {
            track.path = Some(path);
        }
        Ok(loaded)
    }

    /// Builds playback data from an already loaded project without another repository read.
    #[must_use]
    pub fn from_project(project: &Project) -> Self {
        let mut tracks = vec![ProjectTrack {
            kind: TrackKind::Original,
            path: Some(project.source_path()),
        }];
        let (accompaniment, vocals) = match project.separation() {
            SeparationState::Ready(manifest) => (
                Some(manifest.accompaniment.resolve(project.root())),
                Some(manifest.vocals.resolve(project.root())),
            ),
            _ => (None, None),
        };
        tracks.push(ProjectTrack {
            kind: TrackKind::Accompaniment,
            path: accompaniment,
        });
        tracks.push(ProjectTrack {
            kind: TrackKind::Vocals,
            path: vocals,
        });
        if let Some(path) = project
            .takes()
            .last()
            .map(|take| take.mix_audio().unwrap_or_else(|| take.dry_audio()))
            .map(|path| path.resolve(project.root()))
        {
            tracks.push(ProjectTrack {
                kind: TrackKind::Take,
                path: Some(path),
            });
        }
        Self {
            id: project.id(),
            title: project.title().to_owned(),
            root: project.root().to_path_buf(),
            tracks,
            lyrics: None,
            key_shift_semitones: project.key_shift_semitones(),
            take: project.takes().last().map(Into::into),
            document_revision: project.document_revision().cloned(),
        }
    }

    #[must_use]
    pub fn track(&self, kind: TrackKind) -> Option<&ProjectTrack> {
        self.tracks.iter().find(|track| track.kind == kind)
    }

    #[must_use]
    pub fn default_track(&self) -> Option<TrackKind> {
        [TrackKind::Accompaniment, TrackKind::Original]
            .into_iter()
            .find(|kind| self.track(*kind).is_some_and(ProjectTrack::available))
    }
}

#[derive(Debug, Error)]
pub enum LibraryError {
    #[error("projects root is not a readable directory: {0}")]
    NotDirectory(PathBuf),
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[derive(Debug, Error)]
pub enum LoadProjectError {
    #[error(transparent)]
    Project(#[from] ProjectError),
    #[error(transparent)]
    Io(#[from] io::Error),
}
