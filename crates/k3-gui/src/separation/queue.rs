//! Persist work in the user's configuration, never take executable job requests
//! from an imported song or library. The running job stays first until it ends.
use std::{
    collections::{HashSet, VecDeque},
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

use k3_core::{FileProjectRepository, ProjectRepository, SeparationState};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct QueuedSeparation {
    pub project_id: Option<Uuid>,
    pub source: PathBuf,
    pub project: PathBuf,
    pub profile_index: i32,
    pub quality_model_index: i32,
    /// An import must never overwrite stems produced since it was queued.
    pub initial: bool,
}

impl QueuedSeparation {
    pub fn existing(path: PathBuf, id: Uuid, profile: i32, model: i32, initial: bool) -> Self {
        Self {
            project_id: Some(id),
            source: path.clone(),
            project: path,
            profile_index: profile,
            quality_model_index: model,
            initial,
        }
    }

    pub fn can_start(&self, root: &Path) -> bool {
        if self.project.parent() != Some(root) || self.project.is_symlink() {
            return false;
        }
        if let Some(id) = self.project_id {
            self.source == self.project
                && FileProjectRepository.open(&self.project).is_ok_and(|p| {
                    p.id() == id
                        && p.source_path().is_file()
                        && (!self.initial
                            || matches!(
                                p.separation(),
                                SeparationState::NotRequested | SeparationState::Failed { .. }
                            ))
                })
        } else {
            super::destination(&self.source, root)
                .is_ok_and(|(path, exists)| path == self.project && !exists)
        }
    }

    fn recover(mut self, root: &Path) -> Option<Self> {
        // A file import may have created its project just before shutdown.
        if self.project_id.is_none() && self.project.exists() {
            let (path, true) = super::destination(&self.source, root).ok()? else {
                return None;
            };
            if path != self.project {
                return None;
            }
            let project = super::retryable_project(&self.source, &path)?;
            self.project_id = Some(project.id());
            self.source = path;
            self.initial = true;
        }
        self.can_start(root).then_some(self)
    }
}

pub(crate) struct QueueStore {
    path: PathBuf,
    _lock: File,
    saved: VecDeque<QueuedSeparation>,
}

impl QueueStore {
    pub fn open(settings: &Path) -> io::Result<Self> {
        let path = settings.with_extension("separations.json");
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path.with_extension("lock"))?;
        lock.try_lock().map_err(io::Error::other)?;
        let saved = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => VecDeque::new(),
            Err(e) => return Err(e),
        };
        Ok(Self {
            path,
            _lock: lock,
            saved,
        })
    }

    pub fn restore(&mut self, root: &Path) -> VecDeque<QueuedSeparation> {
        let mut seen = HashSet::new();
        let (jobs, other) = self
            .saved
            .drain(..)
            .partition::<VecDeque<_>, _>(|job| job.project.parent() == Some(root));
        self.saved = other;
        jobs.into_iter()
            .filter_map(|job| job.recover(root))
            .filter(|job| seen.insert(job.project.clone()))
            .collect()
    }

    pub fn save(
        &self,
        active: Option<&QueuedSeparation>,
        waiting: &VecDeque<QueuedSeparation>,
    ) -> io::Result<()> {
        let jobs: Vec<_> = self.saved.iter().chain(active).chain(waiting).collect();
        let temporary = self.path.with_extension("tmp");
        let mut file = File::create(&temporary)?;
        file.write_all(&serde_json::to_vec_pretty(&jobs)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(temporary, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::separation::import_download;
    use k3_app::{ProjectLibrary, ProjectSeparation};

    fn import(root: &Path, name: &str) -> QueuedSeparation {
        let cache = root.join(".netease-audio/NetEase");
        fs::create_dir_all(&cache).unwrap();
        let audio = cache.join(format!("{name}.flac"));
        fs::write(&audio, b"original audio").unwrap();
        let (path, id) = import_download(&audio, root).unwrap();
        QueuedSeparation::existing(path, id, 2, 1, true)
    }

    #[test]
    fn cached_song_is_visible_before_separation_and_reuses_its_project() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let job = import(root, "Song");
        let again = import(root, "Song");
        assert_eq!(job.project_id, again.project_id);
        let rows = ProjectLibrary::scan(root).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Song");
        assert_eq!(rows[0].separation, ProjectSeparation::Original);
        assert!(rows[0].source_available);
    }

    #[test]
    fn interrupted_job_resumes_first_and_stopped_job_stays_removed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("gui.json");
        let mut first = import(root, "First");
        first.profile_index = 0;
        let second = import(root, "Second");
        let store = QueueStore::open(&path).unwrap();
        assert!(QueueStore::open(&path).is_err());
        store
            .save(
                Some(&first),
                &VecDeque::from([second.clone(), first.clone()]),
            )
            .unwrap();
        drop(store);
        let mut store = QueueStore::open(&path).unwrap();
        let mut jobs = store.restore(root);
        assert_eq!(jobs.len(), 2);
        let running = jobs.pop_front().unwrap();
        assert_eq!(running.project_id, first.project_id);
        assert_eq!((running.profile_index, running.quality_model_index), (0, 1));
        store.save(None, &jobs).unwrap();
        drop(store);
        let mut store = QueueStore::open(&path).unwrap();
        let remaining = store.restore(root);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].project_id, second.project_id);
    }

    #[test]
    fn restore_skips_replaced_projects_and_preserves_other_libraries() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("gui.json");
        let first = import(root, "First");
        let other = root.join("other");
        let second = import(&other, "Second");
        let mut store = QueueStore::open(&path).unwrap();
        store
            .save(Some(&first), &VecDeque::from([second.clone()]))
            .unwrap();
        drop(store);
        fs::rename(&first.project, root.join("old")).unwrap();
        import(root, "First");
        store = QueueStore::open(&path).unwrap();
        assert!(store.restore(root).is_empty());
        store.save(None, &VecDeque::new()).unwrap();
        drop(store);
        assert_eq!(
            QueueStore::open(&path).unwrap().restore(&other)[0].project_id,
            second.project_id
        );
    }
}
