//! Preview a take immediately. Render only after the user pauses between steps.
use std::{
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use k3_core::{FileProjectRepository, Project, ProjectRepository};

use crate::{
    PlaybackBackend, PlaybackEngine, PlaybackStatus, TrackKind,
    mix::{PreparedTakeRender, prepare_take_render},
};

type Render = Result<(Project, PreparedTakeRender), String>;

pub(crate) struct PendingShift {
    changed: Instant,
    worker: Option<(i8, JoinHandle<Render>)>,
}

impl<B: PlaybackBackend> PlaybackEngine<B> {
    pub(crate) fn preview_take_shift(&mut self, semitones: i8) -> Result<(), String> {
        if self
            .project
            .as_ref()
            .and_then(|p| p.take.as_ref())
            .is_none()
        {
            return Err("No saved take is loaded".into());
        }
        let previous = self.snapshot.key_shift_semitones;
        self.snapshot.key_shift_semitones = semitones;
        if let Err(error) = self.load_track(
            TrackKind::Take,
            self.snapshot.position,
            self.snapshot.status == PlaybackStatus::Playing,
        ) {
            self.snapshot.key_shift_semitones = previous;
            return Err(error.to_string());
        }
        let pending = self.pending_shift.get_or_insert_with(|| PendingShift {
            changed: Instant::now(),
            worker: None,
        });
        pending.changed = Instant::now();
        self.snapshot.saving_take_key = true;
        Ok(())
    }

    /// Poll a pending mix, or finish it before switching tracks or closing.
    /// The TUI takes ownership of the committed document for subsequent edits.
    ///
    /// # Errors
    /// The old mix remains in place if rendering or the revision check fails.
    pub fn save_take_shift(&mut self, wait: bool) -> Result<Option<Project>, String> {
        let Some(mut pending) = self.pending_shift.take() else {
            return Ok(None);
        };
        if self.snapshot.key_shift_semitones == self.saved_take_shift()
            && (wait
                || pending
                    .worker
                    .as_ref()
                    .is_none_or(|(_, job)| job.is_finished()))
        {
            if let Some((_, job)) = pending.worker {
                let _ = job.join();
            }
            self.snapshot.saving_take_key = false;
            return Ok(None);
        }
        let result = self.advance_shift(&mut pending, wait);
        if matches!(result, Ok(None)) {
            self.pending_shift = Some(pending);
        } else {
            self.snapshot.saving_take_key = false;
            if result.is_err() {
                self.snapshot.key_shift_semitones = self.saved_take_shift();
                let _ = self.load_track(
                    TrackKind::Take,
                    self.snapshot.position,
                    self.snapshot.status == PlaybackStatus::Playing,
                );
            }
        }
        result
    }

    pub(crate) fn saved_take_shift(&self) -> i8 {
        self.project
            .as_ref()
            .and_then(|p| p.take.as_ref())
            .map_or(0, |take| take.transpose_semitones)
    }

    fn advance_shift(
        &mut self,
        pending: &mut PendingShift,
        wait: bool,
    ) -> Result<Option<Project>, String> {
        let loaded = self.project.as_mut().ok_or("No project is loaded")?;
        let take = loaded.take.as_mut().ok_or("No take is loaded")?;
        let target = self.snapshot.key_shift_semitones;
        if let Some((_, job)) = &pending.worker
            && !wait
            && !job.is_finished()
        {
            return Ok(None);
        }
        // An obsolete render owns only temporary files. Drop it before committing.
        if pending
            .worker
            .as_ref()
            .is_some_and(|(key, _)| *key != target)
            && let Some((_, job)) = pending.worker.take()
        {
            let _ = job.join();
        }
        if pending.worker.is_none() {
            if !wait && pending.changed.elapsed() < Duration::from_millis(350) {
                return Ok(None);
            }
            let root = loaded.root.clone();
            let revision = loaded.document_revision.clone();
            let id = take.id.clone();
            let job = thread::Builder::new()
                .name("k3-take-pitch".into())
                .spawn(move || {
                    let project = FileProjectRepository
                        .open(&root)
                        .map_err(|e| e.to_string())?;
                    if project.document_revision() != revision.as_ref() {
                        return Err(
                            "Project changed. Reload it before changing the take key.".into()
                        );
                    }
                    let project = project
                        .with_take_transposition(&id, target)
                        .map_err(|e| e.to_string())?;
                    let preset = project.take(&id).ok_or("Take is missing")?.effect_preset();
                    let mix = prepare_take_render(&project, &id, preset, &mut |_| {})
                        .map_err(|e| e.to_string())?;
                    Ok((project, mix))
                })
                .map_err(|e| e.to_string())?;
            pending.worker = Some((target, job));
            if !wait {
                return Ok(None);
            }
        }
        let (_, job) = pending.worker.take().ok_or("Missing take render")?;
        let (mut project, mix) = job.join().map_err(|_| "Take render stopped")??;
        let preset = project
            .take(&take.id)
            .ok_or("Take is missing")?
            .effect_preset();
        let rendered = mix
            .commit(&mut project, &take.id, preset)
            .map_err(|e| e.to_string())?;
        if let Some(warning) = rendered.cleanup_warning {
            eprintln!("k3: warning: {warning}");
        }
        take.transpose_semitones = target;
        if let Some(track) = loaded.tracks.iter_mut().find(|t| t.kind == TrackKind::Take) {
            track.path = Some(rendered.path);
        }
        loaded.document_revision = project.document_revision().cloned();
        self.snapshot
            .document_revision
            .clone_from(&loaded.document_revision);
        self.snapshot.tracks.clone_from(&loaded.tracks);
        Ok(Some(project))
    }
}
