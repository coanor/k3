//! Project actions in the library and settings.

mod fill_backgrounds;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::SystemTime,
};

use chrono::{DateTime, Local};
use k3_app::{
    PlaybackCommand, PlaybackService, PlaybackSnapshot, PlaybackStatus, ProjectLibrary,
    ProjectSummary,
};
use k3_core::{
    FileProjectRepository, Project, ProjectRepository, SeparationProfile, SeparationState,
    background,
};
use lofty::file::AudioFile;
use slint::{ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer, SharedString};
use walkdir::WalkDir;

use super::{
    AppData, BackgroundAction, K3Window, Overlay, ProjectDetails, ProjectItem, RecordingState,
    SettingsWriterHandle, TrackSelection, apply_project_snapshot, apply_transport_snapshot,
    invalidate_lyrics_context, path_text, publish_projects, show_error,
};

const CHANGED: &str = "The project has changed. Refresh the project list and try again.";
const BUSY: &str = "The project is busy. Try again when it is idle.";
const OUTSIDE: &str = "Only projects directly inside the projects folder can be modified.";

// Resolve the native path from the library, never from a displayed or typed string.
fn target(state: &AppData, item: &ProjectItem) -> Option<ProjectSummary> {
    let id = uuid::Uuid::parse_str(&item.id).ok()?;
    state
        .projects
        .iter()
        .find(|row| {
            row.id == id && path_text(&row.path) == item.path && row.title == item.title.as_str()
        })
        .cloned()
}

pub(super) fn install(
    ui: &K3Window,
    data: &Arc<Mutex<AppData>>,
    playback: &Arc<PlaybackService>,
    writer: &SettingsWriterHandle,
) {
    let weak = ui.as_weak();
    let library = Arc::clone(data);
    ui.on_open_project_folder(move |item| {
        let weak = weak.clone();
        let Some(row) = library.lock().ok().and_then(|state| target(&state, &item)) else {
            if let Some(ui) = weak.upgrade() {
                show_error(&ui, CHANGED);
            }
            return;
        };
        thread::spawn(move || {
            let result = row.path.canonicalize().and_then(|path| {
                if !path.is_dir() {
                    return Err(std::io::Error::from(std::io::ErrorKind::NotADirectory));
                }
                open::that(path)
            });
            if let Err(error) = result {
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    show_error(&ui, format!("Cannot open project folder: {error}"));
                });
            }
        });
    });

    let weak = ui.as_weak();
    let library = Arc::clone(data);
    ui.on_inspect_project(move |item| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(row) = library.lock().ok().and_then(|state| target(&state, &item)) else {
            ui.set_overlay(Overlay::None);
            show_error(&ui, CHANGED);
            return;
        };
        ui.set_details_loading(true);
        let weak = weak.clone();
        thread::spawn(move || {
            let result = details(&row);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let current = ui.get_action_project();
                if ui.get_overlay() != Overlay::ProjectDetails
                    || current.id != item.id
                    || current.path != item.path
                {
                    return;
                }
                ui.set_details_loading(false);
                match result {
                    Ok(details) => ui.set_project_details(details),
                    Err(error) => {
                        ui.set_overlay(Overlay::None);
                        show_error(&ui, format!("Cannot read project details: {error}"));
                    }
                }
            });
        });
    });
    install_background(ui, data);
    fill_backgrounds::install(ui, data);
    install_reseparation(ui, data);
    install_delete(ui, data, playback, writer);
}

fn idle_target(
    ui: &K3Window,
    state: &AppData,
    item: &ProjectItem,
) -> Result<ProjectSummary, &'static str> {
    let row = target(state, item).ok_or(CHANGED)?;
    if ui.get_recording_state() != RecordingState::Idle
        || ui.get_loading()
        || state.pending_open_id.is_some()
        || state.take_operation_running
        || state.project_is_separating(row.id)
        || state
            .queued_separations
            .iter()
            .any(|job| job.project == row.path)
        || state.reopen_after_separation == Some(row.id)
    {
        return Err(BUSY);
    }
    Ok(row)
}

// A late decode must not replace the artwork of a newer song or manual selection.
pub(super) fn load_background(ui: &K3Window, root: Option<PathBuf>) {
    let generation = ui.get_background_generation().wrapping_add(1);
    ui.set_background_generation(generation);
    ui.set_lyrics_background(Image::default());
    let Some(root) = root else { return };
    let weak = ui.as_weak();
    thread::spawn(move || {
        let Ok(image) = background::read(&root.join(background::FILE_NAME)) else {
            return;
        };
        let preview = image.thumbnail(320, 320).fast_blur(3.0).into_rgb8();
        let pixels = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
            preview.as_raw(),
            preview.width(),
            preview.height(),
        );
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if ui.get_background_generation() == generation {
                ui.set_lyrics_background(Image::from_rgb8(pixels));
            }
        });
    });
}

fn install_background(ui: &K3Window, data: &Arc<Mutex<AppData>>) {
    let weak = ui.as_weak();
    let data = Arc::clone(data);
    ui.on_change_background(move |item, action| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_background_busy() {
            return;
        }
        let request = data.lock().map_err(|_| BUSY).and_then(|state| {
            let row = idle_target(&ui, &state, &item)?;
            let root = state.settings.projects_root.clone().ok_or(CHANGED)?;
            Ok((root, row, state.settings.language))
        });
        let (root, row, language) = match request {
            Ok(request) => request,
            Err(error) => return show_error(&ui, error),
        };
        ui.set_background_busy(true);
        let weak = weak.clone();
        thread::spawn(move || {
            let result = change_background(&root, &row, action, language);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_background_busy(false);
                match result {
                    Ok(true) => {
                        super::clear_general_error(&ui);
                        if ui.get_current_project_id() == item.id {
                            load_background(&ui, Some(row.path));
                        }
                    }
                    Ok(false) => {}
                    Err(error) => show_error(&ui, error),
                }
            });
        });
    });
}

fn change_background(
    root: &Path,
    row: &ProjectSummary,
    action: BackgroundAction,
    language: super::GuiLanguage,
) -> Result<bool, String> {
    // Do not hold the project lock while the native picker is open.
    let image = match action {
        BackgroundAction::Choose => {
            let Some(path) = rfd::FileDialog::new()
                .add_filter(
                    super::i18n::message("Images", language),
                    &["jpg", "jpeg", "png", "webp"],
                )
                .pick_file()
            else {
                return Ok(false);
            };
            Some(background::read(&path).map_err(
                |_| "Cannot read the image. Choose a valid JPEG, PNG or WebP file up to 24 MiB.",
            )?)
        }
        BackgroundAction::Album => {
            let project = FileProjectRepository.open(&row.path).map_err(|_| CHANGED)?;
            if project.id() != row.id {
                return Err(CHANGED.into());
            }
            Some(
                background::album_cover(&project)
                    .ok_or("No usable album cover was found in the original audio.")?,
            )
        }
        BackgroundAction::Clear => None,
    };
    let (project, _lock) = checked_project(root, row)?;
    let result = if let Some(image) = image {
        background::save(&project, &image)
    } else {
        match fs::remove_file(project.root().join(background::FILE_NAME)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    };
    result.map_err(|error| format!("Cannot update lyrics background: {error}"))?;
    Ok(true)
}

fn install_reseparation(ui: &K3Window, data: &Arc<Mutex<AppData>>) {
    let weak = ui.as_weak();
    let data = Arc::clone(data);
    ui.on_reseparate_project(move |item| {
        let Some(ui) = weak.upgrade() else { return };
        let result = data.lock().map_err(|_| BUSY).and_then(|mut state| {
            let row = idle_target(&ui, &state, &item)?;
            if !state.separation_running && state.queued_separations.is_empty() {
                state.separation_completed = 0;
                state.separation_errors.clear();
            }
            state
                .queued_separations
                .push_back(super::QueuedSeparation::existing(
                    row.path,
                    row.id,
                    ui.get_separation_profile(),
                    ui.get_quality_model_index(),
                    false,
                ));
            if state.save_queue().is_err() {
                state.queued_separations.pop_back();
                return Err("Cannot save the separation queue");
            }
            Ok(())
        });
        if let Err(error) = result {
            show_error(&ui, error);
            return;
        }
        super::start_submitted_separations(&ui, &data, false);
    });
}

fn install_delete(
    ui: &K3Window,
    data: &Arc<Mutex<AppData>>,
    playback: &Arc<PlaybackService>,
    writer: &SettingsWriterHandle,
) {
    let weak = ui.as_weak();
    let data = Arc::clone(data);
    let playback = Arc::clone(playback);
    let writer = writer.clone();
    ui.on_delete_project(move |item| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_project_deleting() || ui.get_overlay() != Overlay::ConfirmProjectDelete {
            return;
        }
        let request = data.lock().map_err(|_| BUSY).and_then(|state| {
            let row = idle_target(&ui, &state, &item)?;
            let root = state.settings.projects_root.clone().ok_or(CHANGED)?;
            Ok((root, state.selected_id == Some(row.id), row))
        });
        match request {
            Ok((root, active, row)) => {
                ui.set_project_deleting(true);
                let weak = weak.clone();
                let data = Arc::clone(&data);
                let playback = Arc::clone(&playback);
                let writer = writer.clone();
                thread::spawn(move || {
                    // Drain any pending playback writes before taking the repository lock.
                    let mut unloaded = None;
                    let result = (|| {
                        if active {
                            unloaded = Some(unload(&playback)?);
                        }
                        let (project, _lock) = checked_project(&root, &row)?;
                        trash::delete(project.root()).map_err(|e| e.to_string())
                    })();
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        finish_delete(&ui, &data, &writer, &row, unloaded, result);
                    });
                });
            }
            Err(message) => {
                ui.set_overlay(Overlay::None);
                show_error(&ui, message);
            }
        }
    });
}

fn unload(playback: &PlaybackService) -> Result<u64, String> {
    let snapshot = playback
        .execute(PlaybackCommand::Unload)
        .map_err(|e| e.to_string())?;
    if snapshot.status == PlaybackStatus::Error {
        return Err(snapshot
            .error
            .unwrap_or_else(|| "Could not unload audio".into()));
    }
    Ok(snapshot.project_generation)
}

fn checked_project(root: &Path, row: &ProjectSummary) -> Result<(Project, fs::File), String> {
    let directory = row.path.canonicalize().map_err(|_| CHANGED)?;
    let parent = root.canonicalize().map_err(|_| CHANGED)?;
    if row.path.parent() != Some(root)
        || directory.parent() != Some(parent.as_path())
        || directory.file_name() != row.path.file_name()
        || row.path.is_symlink()
    {
        return Err(OUTSIDE.into());
    }
    if !directory.join("project.json").is_file() {
        return Err(CHANGED.into());
    }
    // Respect an in-progress repository write, including one from another K3 process.
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join(".project.lock"))
        .map_err(|e| e.to_string())?;
    lock.try_lock().map_err(|_| BUSY)?;
    let project = FileProjectRepository
        .open(&directory)
        .map_err(|_| CHANGED)?;
    if project.id() != row.id || project.title() != row.title {
        return Err(CHANGED.into());
    }
    Ok((project, lock))
}

fn finish_delete(
    ui: &K3Window,
    data: &Mutex<AppData>,
    writer: &SettingsWriterHandle,
    row: &ProjectSummary,
    unloaded: Option<u64>,
    result: Result<(), String>,
) {
    ui.set_project_deleting(false);
    ui.set_overlay(Overlay::None);
    if let Ok(mut state) = data.lock() {
        if let Some(generation) = unloaded {
            state.discard_snapshots_through_generation = Some(generation);
        }
        if result.is_ok() {
            // An earlier scan must not put the trashed directory back in the list.
            state.scan_generation = state.scan_generation.wrapping_add(1);
            state.projects.retain(|project| project.path != row.path);
            let removed_effect = state
                .settings
                .recording
                .first_take_effects
                .remove(&row.id)
                .is_some();
            if unloaded.is_some() {
                state.selected_id = None;
                state.selected_document_revision = None;
                state.selected_take_id = None;
                state.takes.clear();
                invalidate_lyrics_context(&mut state);
                state.settings.last_project_id = None;
            }
            if state.settings_writable && (unloaded.is_some() || removed_effect) {
                writer.persist(state.settings.clone());
            }
        }
    }
    if let Err(error) = result {
        if unloaded.is_some() {
            ui.invoke_open_project(row.id.to_string().into());
        }
        show_error(ui, format!("Cannot move project to trash: {error}"));
        return;
    }
    if unloaded.is_some() {
        let empty = PlaybackSnapshot {
            volume: ui.get_volume(),
            ..PlaybackSnapshot::default()
        };
        apply_project_snapshot(ui, &empty);
        load_background(ui, None);
        apply_transport_snapshot(ui, &empty);
        ui.set_active_track(TrackSelection::Original);
        ui.set_current_project_id(SharedString::default());
        ui.set_take_options(slint::ModelRc::default());
        ui.set_selected_take_index(0);
        ui.set_effect_index(0);
        ui.set_take_effect_message(SharedString::default());
        ui.set_recording_message(SharedString::default());
        ui.set_project_changed(false);
    }
    publish_projects(ui, data, ui.get_search_query().as_str());
}

fn timestamp(value: Option<SystemTime>) -> SharedString {
    value
        .map(|time| {
            DateTime::<Local>::from(time)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_default()
        .into()
}

fn details(row: &ProjectSummary) -> Result<ProjectDetails, String> {
    let project = FileProjectRepository
        .open(&row.path)
        .map_err(|e| e.to_string())?;
    if project.id() != row.id {
        return Err(CHANGED.into());
    }
    let duration = lofty::read_from_path(project.source_path())
        .ok()
        .map(|audio| {
            let seconds = audio.properties().duration().as_secs();
            format!("{}:{:02}", seconds / 60, seconds % 60)
        });
    let mut details = ProjectDetails {
        source: project.source().as_str().into(),
        duration: duration.unwrap_or_default().into(),
        created: timestamp(row.created_at),
        recorded: timestamp(ProjectLibrary::last_recorded_at(&project)),
        takes: i32::try_from(project.takes().len()).unwrap_or(i32::MAX),
        key_shift: i32::from(project.key_shift_semitones()),
        lyrics: project
            .lyrics()
            .map_or("", k3_core::ProjectPath::as_str)
            .into(),
        size: folder_size(project.root()).unwrap_or_default().into(),
        ..ProjectDetails::default()
    };
    if let SeparationState::Ready(manifest) = project.separation() {
        details.model = manifest.provenance.checkpoint_id.as_str().into();
        details.profile = match manifest.provenance.profile {
            SeparationProfile::Fast => "Fast",
            SeparationProfile::Balanced => "Balanced",
            SeparationProfile::Quality => "Quality",
            SeparationProfile::Compatible => "Compatible",
        }
        .into();
        if let Some(model) = &manifest.provenance.backing_vocals_model {
            details.backing_model = model.checkpoint_id.as_str().into();
        }
        if let Some(config) = manifest.config.as_deref() {
            details.device = config.device.as_str().into();
            details.backend = config
                .backend
                .as_deref()
                .unwrap_or_default()
                .to_ascii_uppercase()
                .into();
            details.autocast = config.autocast;
            details.segments = segment_sizes(config).into();
        }
    }
    Ok(details)
}

fn segment_sizes(config: &k3_core::SeparationSettings) -> String {
    let primary = config
        .runtime_options
        .get("segment_size")
        .and_then(serde_json::Value::as_u64)
        .or_else(|| config.requested_segment_size.map(u64::from));
    let backing = config
        .backing_vocals_runtime_options
        .get("segment_size")
        .and_then(serde_json::Value::as_u64);
    match (primary, backing) {
        (Some(first), Some(second)) => format!("{first} / {second}"),
        (Some(size), None) => size.to_string(),
        (None, Some(size)) => format!("— / {size}"),
        (None, None) => String::new(),
    }
}

fn folder_size(path: &Path) -> Option<String> {
    let bytes = WalkDir::new(path)
        .into_iter()
        .try_fold(0_u64, |total, entry| {
            let entry = entry.ok()?;
            if entry.file_type().is_file() {
                total.checked_add(entry.metadata().ok()?.len())
            } else {
                Some(total)
            }
        })?;
    let tenths = bytes.saturating_mul(10).div_ceil(1 << 20);
    Some(format!("{}.{} MiB", tenths / 10, tenths % 10))
}

#[cfg(test)]
mod tests {
    use super::{BUSY, CHANGED, OUTSIDE, checked_project};
    use k3_app::ProjectLibrary;
    use k3_core::{CreateProject, FileProjectRepository, ProjectRepository};

    #[test]
    fn trash_requires_an_idle_direct_child_with_the_original_identity() {
        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path();
        let source = root.join("example.wav");
        std::fs::write(&source, b"fixture").unwrap();
        FileProjectRepository
            .create(CreateProject {
                root: root.join("example"),
                song: source,
                lyrics: None,
                title: None,
            })
            .unwrap();
        let mut row = ProjectLibrary::scan(root).unwrap().remove(0);
        let (project, lock) = checked_project(root, &row).unwrap();
        let directory = project.root();
        assert_eq!(directory, row.path.canonicalize().unwrap());
        assert_eq!(checked_project(root, &row).unwrap_err(), BUSY);
        drop(lock);
        assert_eq!(checked_project(&row.path, &row).unwrap_err(), OUTSIDE);
        row.id = uuid::Uuid::new_v4();
        assert_eq!(checked_project(root, &row).unwrap_err(), CHANGED);
        assert!(directory.join("project.json").exists());
    }
}
