use super::{AppData, K3Window, SettingsWriterHandle};
use k3_core::StemCleanup;
use slint::{ComponentHandle, SharedString};
use std::{
    sync::{Arc, Mutex},
    thread,
};
use walkdir::WalkDir;

fn size(bytes: u64) -> SharedString {
    let tenths = bytes.saturating_mul(10).div_ceil(1 << 20);
    format!("{}.{} MiB", tenths / 10, tenths % 10).into()
}

#[derive(Default)]
struct Preview {
    plans: Vec<StemCleanup>,
    failures: i32,
    counts: [i32; 2],
    bytes: [u64; 2],
    total: u64,
}

impl Preview {
    fn show(&self, ui: &K3Window) {
        ui.set_storage_leads(self.counts[0]);
        ui.set_storage_backs(self.counts[1]);
        ui.set_lead_size(size(self.bytes[0]));
        ui.set_back_size(size(self.bytes[1]));
        ui.set_both_size(size(self.bytes.iter().sum()));
        ui.set_storage_total(size(self.total));
        ui.set_storage_failures(self.failures);
    }
}

pub(super) fn install(ui: &K3Window, data: &Arc<Mutex<AppData>>, writer: &SettingsWriterHandle) {
    let state = Arc::clone(data);
    let writer = writer.clone();
    ui.on_save_vocals_changed(move |enabled| {
        if let Ok(mut state) = state.lock() {
            state.settings.save_vocal_track = enabled;
            if state.settings_writable {
                writer.persist(state.settings.clone());
            }
        }
    });
    let preview = Arc::new(Mutex::new(Preview::default()));
    let cache = Arc::clone(&preview);
    let weak = ui.as_weak();
    let data = Arc::clone(data);
    ui.on_scan_storage(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some((rows, root)) = data.lock().ok().and_then(|state| {
            Some((
                state.projects.clone(),
                state.settings.projects_root.clone()?,
            ))
        }) else {
            return;
        };
        ui.set_storage_busy(true);
        ui.set_storage_done(false);
        ui.set_storage_projects(i32::try_from(rows.len()).unwrap_or(i32::MAX));
        Preview::default().show(&ui);
        let cache = Arc::clone(&cache);
        let weak = weak.clone();
        thread::spawn(move || {
            let mut scan = Preview::default();
            for row in rows {
                if row.path.parent() != Some(root.as_path()) || row.path.is_symlink() {
                    scan.failures += 1;
                    continue;
                }
                scan.total += WalkDir::new(&row.path)
                    .into_iter()
                    .filter_map(Result::ok)
                    .filter(|p| p.file_type().is_file())
                    .filter_map(|p| p.metadata().ok())
                    .map(|m| m.len())
                    .sum::<u64>();
                let Ok(plan) = StemCleanup::scan(&row.path) else {
                    scan.failures += 1;
                    continue;
                };
                for (i, n) in plan.bytes().into_iter().enumerate() {
                    scan.counts[i] += i32::from(n > 0);
                    scan.bytes[i] += n;
                }
                scan.plans.push(plan);
            }
            let _ = weak.upgrade_in_event_loop(move |ui| {
                scan.show(&ui);
                if let Ok(mut cache) = cache.lock() {
                    *cache = scan;
                }
                ui.set_storage_busy(false);
            });
        });
    });
    install_cleanup(ui, &preview);
}

fn install_cleanup(ui: &K3Window, preview: &Arc<Mutex<Preview>>) {
    let preview = Arc::clone(preview);
    let weak = ui.as_weak();
    ui.on_clean_storage(move |lead, back| {
        let Some(ui) = weak.upgrade() else { return };
        if !ui.get_confirm_cleanup() || ui.get_storage_busy() {
            return;
        }
        let Ok(mut preview) = preview.lock() else {
            return;
        };
        let scan = std::mem::take(&mut *preview);
        ui.set_storage_busy(true);
        ui.set_confirm_cleanup(false);
        let weak = weak.clone();
        thread::spawn(move || {
            let mut removed = 0;
            let mut failures = scan.failures;
            for plan in scan.plans {
                if !plan
                    .bytes()
                    .into_iter()
                    .zip([lead, back])
                    .any(|(n, yes)| yes && n > 0)
                {
                    continue;
                }
                match plan.remove([lead, back]) {
                    Ok(result) => {
                        removed += result.removed_bytes;
                        failures += i32::try_from(result.failures).unwrap_or(1);
                    }
                    Err(_) => failures += 1,
                }
            }
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_storage_busy(false);
                ui.set_storage_done(true);
                ui.set_storage_failures(failures);
                ui.set_removed_size(size(removed));
                ui.invoke_refresh_library();
                if !ui.get_current_project_id().is_empty() {
                    ui.invoke_open_project(ui.get_current_project_id());
                }
            });
        });
    });
}
