//! Fill missing backgrounds for the complete library, independent of the search filter.

use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use k3_app::ProjectSummary;
use k3_core::background::{self, FillResult};
use slint::ComponentHandle;

use super::{AppData, K3Window, checked_project, load_background};
use crate::{app::BackgroundProgress, logging::DiagnosticLog};

pub(super) fn install(ui: &K3Window, data: &Arc<Mutex<AppData>>) {
    let weak = ui.as_weak();
    let data = Arc::clone(data);
    let stop = Arc::new(AtomicBool::new(false));
    ui.on_fill_backgrounds(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_filling_backgrounds() {
            stop.store(true, Ordering::Release);
            return;
        }
        if ui.get_background_busy() {
            return;
        }
        let Some((root, rows)) = data.lock().ok().and_then(|state| {
            Some((
                state.settings.projects_root.clone()?,
                state.projects.clone(),
            ))
        }) else {
            return;
        };
        let counts = BackgroundProgress {
            total: i32::try_from(rows.len()).unwrap_or(i32::MAX),
            ..BackgroundProgress::default()
        };
        ui.set_background_progress(counts.clone());
        ui.set_background_busy(true);
        ui.set_filling_backgrounds(true);
        stop.store(false, Ordering::Release);
        let stop = Arc::clone(&stop);
        let weak = weak.clone();
        thread::spawn(move || {
            let final_counts = fill(&weak, &root, &rows, &stop, counts);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_background_progress(final_counts);
                ui.set_background_busy(false);
                ui.set_filling_backgrounds(false);
            });
        });
    });
}

fn fill(
    weak: &slint::Weak<K3Window>,
    root: &Path,
    rows: &[ProjectSummary],
    stop: &AtomicBool,
    mut counts: BackgroundProgress,
) -> BackgroundProgress {
    let mut updated = Instant::now();
    for row in rows {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let result = checked_project(root, row).and_then(|(project, _lock)| {
            background::fill_missing(&project).map_err(|error| error.to_string())
        });
        let mut refresh = None;
        match result {
            Ok(FillResult::Created) => {
                counts.added += 1;
                refresh = Some((row.id.to_string(), row.path.clone()));
            }
            Ok(FillResult::Existing) => counts.existing += 1,
            Ok(FillResult::NoCover) => counts.missing += 1,
            Err(error) => {
                counts.failed += 1;
                if let Ok(log) = DiagnosticLog::initialize() {
                    log.record(format!(
                        "Cannot fill background for {}: {error}",
                        row.path.display()
                    ));
                }
            }
        }
        if refresh.is_some() || updated.elapsed() >= Duration::from_millis(100) {
            let progress = counts.clone();
            if weak
                .upgrade_in_event_loop(move |ui| {
                    ui.set_background_progress(progress);
                    if let Some((id, path)) = refresh
                        && ui.get_current_project_id() == id.as_str()
                    {
                        load_background(&ui, Some(path));
                    }
                })
                .is_err()
            {
                break;
            }
            updated = Instant::now();
        }
    }
    counts
}
