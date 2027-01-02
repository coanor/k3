//! A cleanup plan covers one exact revision. Slots are lead and backing vocals.
use super::{
    FileProjectRepository, Project, ProjectError, ProjectRepository, ProjectRevision,
    SeparationState, save_unlocked,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Debug, PartialEq, Eq)]
struct Candidate {
    path: PathBuf,
    bytes: u64,
    modified: SystemTime,
}

#[derive(Debug, PartialEq, Eq)]
pub struct StemCleanup {
    root: PathBuf,
    revision: ProjectRevision,
    files: [Option<Candidate>; 2],
}

#[derive(Default)]
pub struct CleanupResult {
    pub removed_bytes: u64,
    pub failures: usize,
}

impl StemCleanup {
    /// Inspect only managed, standalone vocal files in a local project.
    ///
    /// # Errors
    /// Returns an error for an unreadable or redirected project.
    pub fn scan(root: &Path) -> Result<Self, ProjectError> {
        if root.is_symlink() || root.join("project.json").is_symlink() {
            return Err(ProjectError::UnsafePath(root.display().to_string()));
        }
        let project = FileProjectRepository.open(root)?;
        Self::inspect(&project)
    }

    fn inspect(project: &Project) -> Result<Self, ProjectError> {
        let root = project.root();
        let mut files = [None, None];
        if let SeparationState::Ready(stems) = project.separation() {
            let dir = root.join("stems");
            if dir.is_symlink() || dir.canonicalize()? != dir {
                return Err(ProjectError::UnsafePath(dir.display().to_string()));
            }
            let references: Vec<_> = std::iter::once(&stems.accompaniment)
                .chain(stems.vocals.iter())
                .chain(stems.backing_vocals.iter())
                .chain(std::iter::once(project.source()))
                .chain(project.lyrics())
                .chain(
                    project
                        .takes()
                        .iter()
                        .flat_map(|take| std::iter::once(take.dry_audio()).chain(take.mix_audio())),
                )
                .map(|path| path.resolve(root))
                .collect();
            for (slot, (path, name)) in files.iter_mut().zip([
                (&stems.vocals, "vocals"),
                (&stems.backing_vocals, "backing-vocals"),
            ]) {
                let Some(path) = path else { continue };
                let full = path.resolve(root);
                let Some(base) = full.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if full.parent() != Some(dir.as_path())
                    || full.extension().is_none_or(|s| s != "wav")
                    || !(base == name || base.starts_with(&format!("{name}-")))
                    || full.is_symlink()
                    || !full.is_file()
                    || full.canonicalize()? != full
                {
                    continue;
                }
                if references
                    .iter()
                    .filter(|other| other.canonicalize().is_ok_and(|p| p == full))
                    .count()
                    != 1
                {
                    continue;
                }
                let meta = full.metadata()?;
                if meta.len() == 0 {
                    continue;
                }
                *slot = Some(Candidate {
                    path: full,
                    bytes: meta.len(),
                    modified: meta.modified()?,
                });
            }
        }
        Ok(Self {
            root: root.to_path_buf(),
            revision: project
                .document_revision()
                .cloned()
                .ok_or_else(|| ProjectError::ConcurrentModification(root.to_path_buf()))?,
            files,
        })
    }

    /// Bytes for lead and backing vocals, respectively.
    #[must_use]
    pub fn bytes(&self) -> [u64; 2] {
        self.files
            .each_ref()
            .map(|f| f.as_ref().map_or(0, |f| f.bytes))
    }

    /// Commit the new manifest under the project lock before unlinking selected files.
    ///
    /// # Errors
    /// Rejects busy projects, changes since preview, redirection and failed commits.
    pub fn remove(self, selected: [bool; 2]) -> Result<CleanupResult, ProjectError> {
        let root = &self.root;
        if root.join("project.json.tmp").try_exists()?
            || root.canonicalize()? != *root
            || [".project.lock", "project.json", "project.json.tmp"]
                .iter()
                .any(|name| root.join(name).is_symlink())
        {
            return Err(ProjectError::UnsafePath(root.display().to_string()));
        }
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join(".project.lock"))?;
        lock.try_lock()
            .map_err(|_| ProjectError::ConcurrentModification(root.clone()))?;
        let mut project = FileProjectRepository.open(root)?;
        if Self::inspect(&project)? != self {
            return Err(ProjectError::ConcurrentModification(root.clone()));
        }
        let mut result = CleanupResult::default();
        let SeparationState::Ready(stems) = &mut project.separation else {
            return Ok(result);
        };
        let mut remove = Vec::new();
        for ((path, candidate), chosen) in [&mut stems.vocals, &mut stems.backing_vocals]
            .into_iter()
            .zip(self.files)
            .zip(selected)
        {
            if chosen && let Some(file) = candidate {
                *path = None;
                remove.push(file);
            }
        }
        if remove.is_empty() {
            return Ok(result);
        }
        save_unlocked(&mut project)?;
        for file in remove {
            if file.path.canonicalize().is_ok_and(|path| path == file.path)
                && file.path.symlink_metadata().is_ok_and(|m| {
                    m.is_file() && m.len() == file.bytes && m.modified().ok() == Some(file.modified)
                })
                && fs::remove_file(&file.path).is_ok()
            {
                result.removed_bytes += file.bytes;
            } else {
                result.failures += 1;
            }
        }
        Ok(result)
    }
}
