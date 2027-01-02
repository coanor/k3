use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io::Write,
    ops::RangeInclusive,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use thiserror::Error;
use uuid::Uuid;

const PROJECT_FILE: &str = "project.json";
const PROJECT_DIRECTORIES: [&str; 5] = ["source", "stems", "takes", "lyrics", "exports"];

/// Supported pitch shifts in semitones for playback and take mixes.
pub const KEY_SHIFT_RANGE: RangeInclusive<i8> = -12..=6;

fn validate_key_shift(semitones: i8) -> Result<(), ProjectError> {
    if !KEY_SHIFT_RANGE.contains(&semitones) {
        return Err(ProjectError::Invalid(format!(
            "key shift must be between {} and {:+} semitones",
            KEY_SHIFT_RANGE.start(),
            KEY_SHIFT_RANGE.end()
        )));
    }
    Ok(())
}

/// Immutable identity of the exact project document read or committed by the repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRevision(Arc<[u8]>);

impl ProjectRevision {
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl From<Vec<u8>> for ProjectRevision {
    fn from(document: Vec<u8>) -> Self {
        Self(document.into())
    }
}

/// A path stored relative to a project directory.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProjectPath(String);

impl ProjectPath {
    /// Creates a normalized, safe project-relative path.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectError::UnsafePath`] for empty, absolute, or traversing paths.
    pub fn new(path: impl Into<String>) -> Result<Self, ProjectError> {
        let path = path.into();
        let candidate = Path::new(&path);
        let is_safe = !path.is_empty()
            && !path.contains(['\\', ':'])
            && !candidate.is_absolute()
            && candidate
                .components()
                .all(|part| matches!(part, Component::Normal(_)));
        if !is_safe {
            return Err(ProjectError::UnsafePath(path));
        }
        Ok(Self(path))
    }

    /// Returns the serialized relative path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Resolves this safe relative path below a project root.
    #[must_use]
    pub fn resolve(&self, root: &Path) -> PathBuf {
        root.join(&self.0)
    }
}

impl Serialize for ProjectPath {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ProjectPath {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(de::Error::custom)
    }
}

/// Validated lowercase-or-uppercase hexadecimal SHA-256 digest.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CheckpointSha256(String);

impl CheckpointSha256 {
    /// Parses a checkpoint digest.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectError::Invalid`] unless the input contains exactly 64 hexadecimal bytes.
    pub fn new(value: impl Into<String>) -> Result<Self, ProjectError> {
        let value = value.into();
        if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(ProjectError::Invalid(
                "checkpoint SHA-256 must contain 64 hexadecimal characters".into(),
            ));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Serialize for CheckpointSha256 {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for CheckpointSha256 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(de::Error::custom)
    }
}

/// Quality/cost profile requested from a separation adapter.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SeparationProfile {
    Fast,
    #[default]
    Balanced,
    Quality,
    Compatible,
}

/// Exact model identity used to produce cached stems.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ModelProvenance {
    pub provider: String,
    pub architecture: String,
    pub checkpoint_id: String,
    pub checkpoint_sha256: CheckpointSha256,
    pub profile: SeparationProfile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backing_vocals_model: Option<Box<BackingVocalModelProvenance>>,
}

/// Exact secondary model identity used to split lead and backing vocals.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct BackingVocalModelProvenance {
    pub provider: String,
    pub architecture: String,
    pub checkpoint_id: String,
    pub checkpoint_sha256: CheckpointSha256,
}

/// Settings for the current stems. The worker can resolve different defaults
/// for the primary pass and the optional backing-vocal pass.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SeparationSettings {
    pub device: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_segment_size: Option<u32>,
    pub autocast: bool,
    pub preserve_backing_vocals: bool,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub runtime_options: serde_json::Map<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub backing_vocals_runtime_options: serde_json::Map<String, serde_json::Value>,
}

/// Files produced by a two-stem separation run.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SeparationManifest {
    pub vocals: ProjectPath,
    pub accompaniment: ProjectPath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backing_vocals: Option<ProjectPath>,
    pub provenance: ModelProvenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<Box<SeparationSettings>>,
}

impl SeparationManifest {
    pub(crate) fn validate(&self) -> Result<(), String> {
        for path in [&self.vocals, &self.accompaniment]
            .into_iter()
            .chain(self.backing_vocals.iter())
        {
            if !path.as_str().starts_with("stems/") {
                return Err(format!("stem is outside stems/: {}", path.as_str()));
            }
        }
        for (name, value) in [
            ("provider", self.provenance.provider.as_str()),
            ("architecture", self.provenance.architecture.as_str()),
            ("checkpoint ID", self.provenance.checkpoint_id.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(format!("model {name} cannot be empty"));
            }
        }
        if let Some(model) = &self.provenance.backing_vocals_model {
            for (name, value) in [
                ("backing-vocal provider", model.provider.as_str()),
                ("backing-vocal architecture", model.architecture.as_str()),
                ("backing-vocal checkpoint ID", model.checkpoint_id.as_str()),
            ] {
                if value.trim().is_empty() {
                    return Err(format!("model {name} cannot be empty"));
                }
            }
        }
        if self.backing_vocals.is_some() != self.provenance.backing_vocals_model.is_some() {
            return Err("backing-vocal stem and model provenance must both be present".into());
        }
        Ok(())
    }
}

/// Persistent song-preparation state.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "status", content = "details", rename_all = "snake_case")]
pub enum SeparationState {
    #[default]
    NotRequested,
    Running,
    Ready(SeparationManifest),
    Failed {
        message: String,
    },
}

impl fmt::Display for SeparationState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::NotRequested => "not requested",
            Self::Running => "running",
            Self::Ready(_) => "ready",
            Self::Failed { .. } => "failed",
        };
        formatter.write_str(label)
    }
}

/// Stable user-facing vocal-effect choices persisted with each take.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VocalEffectPreset {
    #[default]
    Clean,
    Studio,
    Ktv,
    Theater,
    Church,
}

impl VocalEffectPreset {
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Clean => Self::Studio,
            Self::Studio => Self::Ktv,
            Self::Ktv => Self::Theater,
            Self::Theater => Self::Church,
            Self::Church => Self::Clean,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Studio => "studio",
            Self::Ktv => "ktv",
            Self::Theater => "theater",
            Self::Church => "church",
        }
    }
}

/// Driver values used to place the original duplex input on the backing timeline.
/// These are diagnostic values only. Mixing must not apply them a second time.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct DuplexTiming {
    pub sample_rate: u32,
    pub buffer_frames: u32,
    pub input_latency_frames: u64,
    pub output_latency_frames: u64,
}

pub type AsioTiming = DuplexTiming;

/// Signed offsets on the recording timeline, in milliseconds.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct RecordingTiming {
    pub capture_to_play_command_ms: Option<i32>,
    pub play_command_to_output_ms: Option<i32>,
    /// Used only to preserve the alignment of previously saved takes.
    pub acoustic_offset_ms: Option<i32>,
    /// Additional signed correction for this recording's device pair.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_correction_ms: Option<i32>,
    /// Frame zero of the dry WAV is already aligned to the backing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timeline_aligned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asio: Option<AsioTiming>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jack: Option<DuplexTiming>,
}

impl RecordingTiming {
    /// An explicit project correction takes precedence over the measured total.
    #[must_use]
    pub fn compensation_ms(self, project_ms: i32) -> i32 {
        if project_ms != 0 {
            return project_ms;
        }
        if self.timeline_aligned {
            return self.device_correction_ms.unwrap_or(0).clamp(-1000, 1000);
        }
        if self.device_correction_ms.is_none()
            && let Some(legacy) = self
                .acoustic_offset_ms
                .filter(|ms| (-1000..=1000).contains(ms))
        {
            return legacy;
        }
        let measured = self
            .capture_to_play_command_ms
            .zip(self.play_command_to_output_ms)
            .and_then(|(capture, output)| capture.checked_add(output))
            .filter(|ms| (-1000..=1000).contains(ms))
            .unwrap_or(0);
        measured + self.device_correction_ms.unwrap_or(0).clamp(-1000, 1000)
    }
}

/// One immutable dry vocal recording plus mutable render choices.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Take {
    id: String,
    dry_audio: ProjectPath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mix_audio: Option<ProjectPath>,
    #[serde(default)]
    effect_preset: VocalEffectPreset,
    #[serde(default)]
    rendered_key_semitones: i8,
    // Relative to the performance, including its original backing key.
    #[serde(default)]
    transpose_semitones: i8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recording_timing: Option<RecordingTiming>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rendered_latency_ms: Option<i32>,
    // Absent on legacy takes, which used a fixed vocal gain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vocal_level_percent: Option<u16>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    keep_backing_outro: bool,
}

impl Take {
    #[must_use]
    pub fn new(id: impl Into<String>, dry_audio: ProjectPath) -> Self {
        Self {
            id: id.into(),
            dry_audio,
            mix_audio: None,
            effect_preset: VocalEffectPreset::Clean,
            rendered_key_semitones: 0,
            transpose_semitones: 0,
            recording_timing: None,
            rendered_latency_ms: None,
            vocal_level_percent: None,
            keep_backing_outro: false,
        }
    }

    #[must_use]
    pub fn with_mix_audio(mut self, mix_audio: ProjectPath) -> Self {
        self.mix_audio = Some(mix_audio);
        self
    }

    #[must_use]
    pub fn with_mix_audio_at_key(mut self, mix_audio: ProjectPath, semitones: i8) -> Self {
        self.mix_audio = Some(mix_audio);
        self.rendered_key_semitones = semitones;
        self
    }

    #[must_use]
    pub fn with_effect_preset(mut self, effect_preset: VocalEffectPreset) -> Self {
        self.effect_preset = effect_preset;
        self
    }

    #[must_use]
    pub fn with_vocal_level(mut self, percent: u16) -> Self {
        self.vocal_level_percent = Some(percent.min(200));
        self
    }

    /// Preserve the original decision even if lyrics change before a remix.
    #[must_use]
    pub fn with_backing_outro(mut self, keep: bool) -> Self {
        self.keep_backing_outro = keep;
        self
    }

    #[must_use]
    pub fn keep_backing_outro(&self) -> bool {
        self.keep_backing_outro
    }

    #[must_use]
    pub fn vocal_level_percent(&self) -> Option<u16> {
        self.vocal_level_percent
    }

    #[must_use]
    pub fn with_recording_timing(mut self, timing: RecordingTiming, project_ms: i32) -> Self {
        self.recording_timing = Some(timing);
        self.rendered_latency_ms = self
            .mix_audio
            .as_ref()
            .map(|_| timing.compensation_ms(project_ms));
        self
    }

    #[must_use]
    pub fn compensation_ms(&self, project_ms: i32) -> i32 {
        self.recording_timing
            .unwrap_or_default()
            .compensation_ms(project_ms)
    }

    #[must_use]
    pub fn latency_changed(&self, project_ms: i32) -> bool {
        self.rendered_latency_ms
            .is_some_and(|ms| ms != self.compensation_ms(project_ms))
    }

    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    #[must_use]
    pub fn dry_audio(&self) -> &ProjectPath {
        &self.dry_audio
    }

    #[must_use]
    pub fn mix_audio(&self) -> Option<&ProjectPath> {
        self.mix_audio.as_ref()
    }

    #[must_use]
    pub fn effect_preset(&self) -> VocalEffectPreset {
        self.effect_preset
    }

    #[must_use]
    pub fn rendered_key_semitones(&self) -> i8 {
        self.rendered_key_semitones
    }

    #[must_use]
    pub fn transpose_semitones(&self) -> i8 {
        self.transpose_semitones
    }
}

/// Persisted karaoke project plus its location on disk.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Project {
    #[serde(skip)]
    root: PathBuf,
    #[serde(skip)]
    loaded_document: Option<ProjectRevision>,
    schema_version: u32,
    id: Uuid,
    title: String,
    source: ProjectPath,
    lyrics: Option<ProjectPath>,
    separation: SeparationState,
    takes: Vec<Take>,
    latency_compensation_ms: i32,
    #[serde(default)]
    key_shift_semitones: i8,
    effects_schema_version: u32,
}

impl Project {
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the exact serialized document revision loaded or committed under the project lock.
    #[must_use]
    pub fn document_revision(&self) -> Option<&ProjectRevision> {
        self.loaded_document.as_ref()
    }

    #[must_use]
    pub fn id(&self) -> Uuid {
        self.id
    }

    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    #[must_use]
    pub fn source(&self) -> &ProjectPath {
        &self.source
    }

    #[must_use]
    pub fn source_path(&self) -> PathBuf {
        self.source.resolve(&self.root)
    }

    /// 更新 project 内部复制的原始音源路径。
    ///
    /// 调用方必须先把新音源放入 project 的 `source/` 目录；此方法只更新持久化引用，
    /// 不会触碰歌词、takes 或其他用户内容。
    ///
    /// # Errors
    ///
    /// 当路径不位于 `source/` 目录下时返回 [`ProjectError::Invalid`]。
    pub fn replace_source(&mut self, source: ProjectPath) -> Result<(), ProjectError> {
        if !source.as_str().starts_with("source/") {
            return Err(ProjectError::Invalid(
                "source must be stored below source/".into(),
            ));
        }
        self.source = source;
        Ok(())
    }

    #[must_use]
    pub fn lyrics(&self) -> Option<&ProjectPath> {
        self.lyrics.as_ref()
    }

    /// Attaches a synchronized lyric file stored inside the project `lyrics/` directory.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectError::Invalid`] when the path is outside `lyrics/`.
    pub fn set_lyrics(&mut self, lyrics: ProjectPath) -> Result<(), ProjectError> {
        if !lyrics.as_str().starts_with("lyrics/") {
            return Err(ProjectError::Invalid(
                "lyrics must be stored below lyrics/".into(),
            ));
        }
        self.lyrics = Some(lyrics);
        Ok(())
    }

    #[must_use]
    pub fn separation(&self) -> &SeparationState {
        &self.separation
    }

    #[must_use]
    pub fn takes(&self) -> &[Take] {
        &self.takes
    }

    #[must_use]
    pub fn take(&self, take_id: &str) -> Option<&Take> {
        self.takes.iter().find(|take| take.id == take_id)
    }

    #[must_use]
    pub fn latency_compensation_ms(&self) -> i32 {
        self.latency_compensation_ms
    }

    /// Sets how far a recorded voice is advanced when rendering a take mix.
    pub fn set_latency_compensation_ms(&mut self, milliseconds: i32) {
        self.latency_compensation_ms = milliseconds;
    }

    /// Returns the project-wide backing-track pitch shift in semitones.
    #[must_use]
    pub fn key_shift_semitones(&self) -> i8 {
        self.key_shift_semitones
    }

    /// Sets the project-wide pitch shift used for playback and rendered backing tracks.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectError::Invalid`] when the shift is outside [`KEY_SHIFT_RANGE`].
    pub fn set_key_shift_semitones(&mut self, semitones: i8) -> Result<(), ProjectError> {
        validate_key_shift(semitones)?;
        self.key_shift_semitones = semitones;
        Ok(())
    }

    /// Stages a level change on a copy for a subsequent atomic mix commit.
    ///
    /// # Errors
    ///
    /// Returns an error if the requested take is missing.
    pub fn with_take_vocal_level(&self, take_id: &str, percent: u16) -> Result<Self, ProjectError> {
        let mut updated = self.clone();
        let take = updated
            .takes
            .iter_mut()
            .find(|take| take.id == take_id)
            .ok_or_else(|| ProjectError::TakeNotFound(take_id.to_owned()))?;
        take.vocal_level_percent = Some(percent.min(200));
        Ok(updated)
    }

    /// Stages a replacement correction, leaving the original capture timestamps intact.
    ///
    /// # Errors
    ///
    /// Returns an error if the selected take is missing.
    pub fn with_take_correction(&self, take_id: &str, ms: i32) -> Result<Self, ProjectError> {
        let mut updated = self.clone();
        let take = updated
            .takes
            .iter_mut()
            .find(|take| take.id == take_id)
            .ok_or_else(|| ProjectError::TakeNotFound(take_id.to_owned()))?;
        let timing = take.recording_timing.get_or_insert_default();
        timing.device_correction_ms = Some(ms.clamp(-1000, 1000));
        timing.acoustic_offset_ms = None;
        Ok(updated)
    }

    /// Stage a whole-performance shift for the next atomic mix commit.
    ///
    /// # Errors
    /// Returns an error for an unknown take or an out-of-range shift.
    pub fn with_take_transposition(&self, id: &str, semitones: i8) -> Result<Self, ProjectError> {
        validate_key_shift(semitones)?;
        let mut updated = self.clone();
        let take = updated
            .takes
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| ProjectError::TakeNotFound(id.to_owned()))?;
        take.transpose_semitones = semitones;
        Ok(updated)
    }

    /// Records a successfully rendered mix and the preset used to create it.
    ///
    /// # Errors
    ///
    /// Returns `ProjectError::TakeNotFound` when the ID is not part of the project.
    pub fn set_take_render(
        &mut self,
        take_id: &str,
        preset: VocalEffectPreset,
        mix_audio: ProjectPath,
    ) -> Result<(), ProjectError> {
        let take = self
            .takes
            .iter_mut()
            .find(|take| take.id == take_id)
            .ok_or_else(|| ProjectError::TakeNotFound(take_id.to_owned()))?;
        take.effect_preset = preset;
        take.mix_audio = Some(mix_audio);
        take.rendered_latency_ms = Some(take.compensation_ms(self.latency_compensation_ms));
        Ok(())
    }

    pub(crate) fn set_separation(&mut self, state: SeparationState) {
        self.separation = state;
    }

    pub(crate) fn add_take(&mut self, mut take: Take) {
        if take.mix_audio.is_none() {
            take.rendered_key_semitones = self.key_shift_semitones;
        }
        self.takes.push(take);
    }

    fn validate(&self) -> Result<(), ProjectError> {
        if self.schema_version != 1 {
            return Err(ProjectError::UnsupportedSchema(self.schema_version));
        }
        if self.title.trim().is_empty() {
            return Err(ProjectError::Invalid(
                "project title cannot be empty".into(),
            ));
        }
        validate_key_shift(self.key_shift_semitones)?;
        for take in &self.takes {
            validate_key_shift(take.rendered_key_semitones)?;
            validate_key_shift(take.transpose_semitones)?;
        }
        for path in self
            .takes
            .iter()
            .map(Take::dry_audio)
            .chain(self.takes.iter().filter_map(Take::mix_audio))
            .chain(self.lyrics.iter())
            .chain(std::iter::once(&self.source))
        {
            ProjectPath::new(path.as_str())?;
        }
        if let SeparationState::Ready(manifest) = &self.separation {
            manifest.validate().map_err(ProjectError::Invalid)?;
        }
        Ok(())
    }
}

/// Inputs needed to create a new local project.
#[derive(Clone, Debug)]
pub struct CreateProject {
    pub root: PathBuf,
    pub song: PathBuf,
    pub lyrics: Option<PathBuf>,
    pub title: Option<String>,
}

/// Persistence interface used by the application and its tests.
pub trait ProjectRepository {
    /// Creates a project without overwriting an existing directory.
    ///
    /// # Errors
    ///
    /// Returns an error when inputs are unreadable, the destination exists, or persistence fails.
    fn create(&self, request: CreateProject) -> Result<Project, ProjectError>;
    /// Opens and validates an existing project.
    ///
    /// # Errors
    ///
    /// Returns an error when the project cannot be read, decoded, or validated.
    fn open(&self, project_dir: &Path) -> Result<Project, ProjectError>;
    /// Atomically saves a valid project document.
    ///
    /// # Errors
    ///
    /// Returns an error when validation, serialization, or filesystem operations fail.
    fn save(&self, project: &mut Project) -> Result<(), ProjectError>;
}

/// JSON and filesystem implementation of [`ProjectRepository`].
#[derive(Clone, Copy, Debug, Default)]
pub struct FileProjectRepository;

/// 删除一条录音后的最新工程和文件清理结果。
#[derive(Debug)]
pub struct TakeDeletion {
    pub project: Project,
    pub cleanup_warning: Option<String>,
}

/// A narrow project change that can be safely applied to the latest on-disk document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectMutation {
    SetKeyShift(i8),
    SetLatencyCompensation(i32),
}

impl FileProjectRepository {
    /// 在短期工程锁内提交已完成的新混音，再清理不再引用的旧混音。
    ///
    /// 新混音必须使用独立文件；提交失败时工程对象和旧文件保持原样，调用方清理新文件。
    /// 返回的警告只表示提交成功后旧文件未能清理。
    ///
    /// # Errors
    ///
    /// 工程版本变化、take 不存在、新文件越界或不可读、工程保存失败时返回错误。
    pub fn commit_take_render(
        &self,
        project: &mut Project,
        take_id: &str,
        preset: VocalEffectPreset,
        mix_audio: ProjectPath,
    ) -> Result<Option<String>, ProjectError> {
        let previous = project
            .take(take_id)
            .ok_or_else(|| ProjectError::TakeNotFound(take_id.to_owned()))?
            .mix_audio()
            .cloned();
        if previous.as_ref() == Some(&mix_audio) {
            return Err(ProjectError::Invalid(
                "new mix must use an independent file".into(),
            ));
        }
        let new_file = checked_take_media_path(project.root(), &mix_audio)?;
        ensure_readable_file(&new_file)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(project.root.join(".project.lock"))?;
        lock.lock()?;
        let current = fs::read(project.root.join(PROJECT_FILE))?;
        if project.document_revision().map(ProjectRevision::as_bytes) != Some(current.as_slice()) {
            return Err(ProjectError::ConcurrentModification(project.root.clone()));
        }
        let mut updated = project.clone();
        updated.set_take_render(take_id, preset, mix_audio)?;
        save_unlocked(&mut updated)?;
        *project = updated;

        let cleanup =
            (|| -> Result<(), ProjectError> {
                let Some(previous) = previous else {
                    return Ok(());
                };
                if project.takes.iter().any(|take| {
                    take.dry_audio() == &previous || take.mix_audio() == Some(&previous)
                }) || project.source == previous
                    || project.lyrics.as_ref() == Some(&previous)
                {
                    return Ok(());
                }
                let old_file = checked_take_media_path(project.root(), &previous)?;
                match fs::remove_file(old_file) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
                    _ => Ok(()),
                }
            })();
        Ok(cleanup
            .err()
            .map(|error| format!("mix saved, but old mix cleanup failed: {error}")))
    }

    /// 在工程锁内删除指定 take，提交工程前暂存独占的 dry 与 mix 文件。
    ///
    /// 缺失的音频不妨碍移除记录；其他 take 共用的文件保留。提交失败时恢复暂存文件。
    ///
    /// # Errors
    ///
    /// 工程版本变化、take 不存在、文件越界或文件移动、工程保存失败时返回错误。
    pub fn delete_take(
        &self,
        project_dir: &Path,
        take_id: &str,
        expected_revision: Option<&ProjectRevision>,
    ) -> Result<TakeDeletion, ProjectError> {
        let root = project_dir.canonicalize()?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join(".project.lock"))?;
        lock.lock()?;
        let mut project = self.open(&root)?;
        if expected_revision.is_some_and(|expected| project.document_revision() != Some(expected)) {
            return Err(ProjectError::ConcurrentModification(root));
        }
        let index = project
            .takes
            .iter()
            .position(|take| take.id() == take_id)
            .ok_or_else(|| ProjectError::TakeNotFound(take_id.to_owned()))?;
        let removed = project.takes.remove(index);
        let mut media = Vec::new();
        for path in std::iter::once(removed.dry_audio()).chain(removed.mix_audio()) {
            if !path.as_str().starts_with("takes/") {
                return Err(ProjectError::Invalid(format!(
                    "cannot delete take media outside takes/: {}",
                    path.as_str()
                )));
            }
            if project
                .takes
                .iter()
                .any(|take| take.dry_audio() == path || take.mix_audio() == Some(path))
                || &project.source == path
                || project.lyrics.as_ref() == Some(path)
            {
                continue;
            }
            let full = path.resolve(&root);
            match fs::symlink_metadata(&full) {
                Ok(metadata) => {
                    if metadata.is_dir()
                        || !full
                            .parent()
                            .ok_or_else(|| ProjectError::UnsafePath(path.as_str().into()))?
                            .canonicalize()?
                            .starts_with(root.join("takes"))
                    {
                        return Err(ProjectError::UnsafePath(path.as_str().into()));
                    }
                    if !media.contains(&full) {
                        media.push(full);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        let staging = root.join(format!(".take-delete-{}", Uuid::new_v4()));
        fs::create_dir(&staging)?;
        let mut staged = Vec::new();
        let result = (|| -> Result<(), ProjectError> {
            for (index, original) in media.into_iter().enumerate() {
                let temporary = staging.join(index.to_string());
                fs::rename(&original, &temporary)?;
                staged.push((original, temporary));
            }
            save_unlocked(&mut project)
        })();
        if let Err(error) = result {
            let mut restore_failed = false;
            for (original, temporary) in staged.iter().rev() {
                restore_failed |= fs::rename(temporary, original).is_err();
            }
            if restore_failed {
                return Err(ProjectError::Invalid(format!(
                    "{error}; cannot restore all take files; recover them from {}",
                    staging.display()
                )));
            }
            let _ = fs::remove_dir(&staging);
            return Err(error);
        }
        let cleanup_warning = fs::remove_dir_all(&staging).err().map(|error| {
            format!(
                "take removed, but audio cleanup failed at {}: {error}",
                staging.display()
            )
        });
        Ok(TakeDeletion {
            project,
            cleanup_warning,
        })
    }

    /// Locks a project briefly, reloads its latest document, applies one narrow change, and saves.
    ///
    /// # Errors
    ///
    /// Returns an error when the project cannot be locked, opened, changed, or saved.
    pub fn apply(
        &self,
        project_dir: &Path,
        mutation: ProjectMutation,
    ) -> Result<Project, ProjectError> {
        self.apply_checked(project_dir, mutation, None)
            .map(|(project, _)| project)
    }

    /// Applies a narrow change and reports whether the locked document differed from a frontend's
    /// loaded revision.
    ///
    /// # Errors
    ///
    /// Returns an error when the project cannot be locked, opened, changed, or saved.
    pub fn apply_checked(
        &self,
        project_dir: &Path,
        mutation: ProjectMutation,
        expected_revision: Option<&ProjectRevision>,
    ) -> Result<(Project, bool), ProjectError> {
        let root = project_dir.canonicalize()?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join(".project.lock"))?;
        lock.lock()?;
        let current_document = fs::read(root.join(PROJECT_FILE))?;
        let changed_since_load = expected_revision
            .is_some_and(|expected| expected.as_bytes() != current_document.as_slice());
        let mut project = self.open(&root)?;
        match mutation {
            ProjectMutation::SetKeyShift(semitones) => {
                project.set_key_shift_semitones(semitones)?;
            }
            ProjectMutation::SetLatencyCompensation(milliseconds) => {
                project.set_latency_compensation_ms(milliseconds);
            }
        }
        save_unlocked(&mut project)?;
        Ok((project, changed_since_load))
    }
}

fn checked_take_media_path(root: &Path, path: &ProjectPath) -> Result<PathBuf, ProjectError> {
    if !path.as_str().starts_with("takes/") {
        return Err(ProjectError::UnsafePath(path.as_str().into()));
    }
    let full = path.resolve(root);
    if !full
        .parent()
        .ok_or_else(|| ProjectError::UnsafePath(path.as_str().into()))?
        .canonicalize()?
        .starts_with(root.join("takes"))
    {
        return Err(ProjectError::UnsafePath(path.as_str().into()));
    }
    Ok(full)
}

impl ProjectRepository for FileProjectRepository {
    fn create(&self, request: CreateProject) -> Result<Project, ProjectError> {
        if request.root.exists() {
            return Err(ProjectError::AlreadyExists(request.root));
        }
        ensure_readable_file(&request.song)?;
        if let Some(lyrics) = &request.lyrics {
            ensure_readable_file(lyrics)?;
        }

        for directory in PROJECT_DIRECTORIES {
            fs::create_dir_all(request.root.join(directory))?;
        }
        let root = request.root.canonicalize()?;
        let source = copy_media(&request.song, &root, "source")?;
        let lyrics = request
            .lyrics
            .as_deref()
            .map(|path| copy_media(path, &root, "lyrics"))
            .transpose()?;
        let inferred_title = request
            .song
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("Untitled")
            .to_owned();
        let mut project = Project {
            root,
            loaded_document: None,
            schema_version: 1,
            id: Uuid::new_v4(),
            title: request.title.unwrap_or(inferred_title),
            source,
            lyrics,
            separation: SeparationState::NotRequested,
            takes: Vec::new(),
            latency_compensation_ms: 0,
            key_shift_semitones: 0,
            effects_schema_version: 1,
        };
        project.validate()?;
        // Artwork is optional. A malformed tag must not block an audio import.
        let _ = crate::background::fill_missing(&project);
        self.save(&mut project)?;
        Ok(project)
    }

    fn open(&self, project_dir: &Path) -> Result<Project, ProjectError> {
        let root = project_dir.canonicalize()?;
        let input = fs::read(root.join(PROJECT_FILE))?;
        let mut project: Project = serde_json::from_slice(&input)?;
        project.root = root;
        project.loaded_document = Some(input.into());
        project.validate()?;
        Ok(project)
    }

    fn save(&self, project: &mut Project) -> Result<(), ProjectError> {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(project.root.join(".project.lock"))?;
        lock.lock()?;
        let destination = project.root.join(PROJECT_FILE);
        match (&project.loaded_document, fs::read(&destination)) {
            (Some(expected), Ok(current)) if current.as_slice() != expected.as_bytes() => {
                return Err(ProjectError::ConcurrentModification(project.root.clone()));
            }
            (None, Ok(_)) => {
                return Err(ProjectError::ConcurrentModification(project.root.clone()));
            }
            (None, Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {}
            (_, Err(error)) => return Err(error.into()),
            (Some(_), Ok(_)) => {}
        }
        save_unlocked(project)
    }
}

fn save_unlocked(project: &mut Project) -> Result<(), ProjectError> {
    project.validate()?;
    let destination = project.root.join(PROJECT_FILE);
    let temporary = project.root.join("project.json.tmp");
    let encoded = serde_json::to_vec_pretty(project)?;
    let mut file = File::create(&temporary)?;
    file.write_all(&encoded)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(temporary, destination)?;
    let mut loaded_document = encoded;
    loaded_document.push(b'\n');
    project.loaded_document = Some(loaded_document.into());
    Ok(())
}

#[derive(Debug, Error)]
pub enum ProjectError {
    #[error("project directory already exists: {0}")]
    AlreadyExists(PathBuf),
    #[error("project changed on disk while it was open: {0}")]
    ConcurrentModification(PathBuf),
    #[error("unsafe project-relative path: {0}")]
    UnsafePath(String),
    #[error("unsupported project schema version: {0}")]
    UnsupportedSchema(u32),
    #[error("invalid project: {0}")]
    Invalid(String),
    #[error("take is not part of this project: {0}")]
    TakeNotFound(String),
    #[error("media file is not readable: {0}")]
    MissingMedia(PathBuf),
    #[error("path is not valid UTF-8: {0}")]
    NonUtf8Path(PathBuf),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

fn ensure_readable_file(path: &Path) -> Result<(), ProjectError> {
    if !path.is_file() {
        return Err(ProjectError::MissingMedia(path.to_path_buf()));
    }
    File::open(path)?;
    Ok(())
}

fn copy_media(source: &Path, root: &Path, directory: &str) -> Result<ProjectPath, ProjectError> {
    let filename = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| ProjectError::NonUtf8Path(source.to_path_buf()))?;
    let relative = ProjectPath::new(format!("{directory}/{filename}"))?;
    let destination = relative.resolve(root);
    if destination.exists() {
        return Err(ProjectError::AlreadyExists(destination));
    }
    fs::copy(source, destination)?;
    Ok(relative)
}
