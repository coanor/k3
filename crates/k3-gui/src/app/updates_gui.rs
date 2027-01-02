//! Release checks and verified update handoff for the About panel.

use std::{
    cell::RefCell,
    fs::OpenOptions,
    io::{self, BufRead, BufReader, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use k3_app::updates::{ReleaseStatus, check_release, release_repository};
use slint::ComponentHandle;

use super::{DiagnosticLog, K3Window, Overlay, UpgradePhase};

pub(super) fn install(ui: &K3Window) {
    ui.set_app_version(env!("CARGO_PKG_VERSION").into());
    let running = Arc::new(AtomicBool::new(false));
    let weak = ui.as_weak();
    ui.on_check_updates(move || start(weak.clone(), Arc::clone(&running)));
    let weak = ui.as_weak();
    ui.on_prepare_upgrade(move || {
        let Some(window) = weak.upgrade() else { return };
        if window.get_upgrade_blocked() || window.get_upgrade_phase() != UpgradePhase::Idle {
            return;
        }
        let version = window.get_upgrade_version().to_string();
        window.set_upgrade_phase(UpgradePhase::Preparing);
        let weak = weak.clone();
        std::thread::spawn(move || {
            if let Err(error) = prepare(&weak, &version) {
                let _ = weak.upgrade_in_event_loop(move |ui| report_failure(&ui, &error));
            }
        });
    });
    ui.on_open_release({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let url = ui.get_release_url();
            if url.is_empty() {
                return;
            }
            #[cfg(target_os = "windows")]
            let program = "explorer.exe";
            #[cfg(target_os = "macos")]
            let program = "open";
            #[cfg(not(any(target_os = "windows", target_os = "macos")))]
            let program = "xdg-open";
            if let Err(error) = Command::new(program).arg(url.as_str()).spawn() {
                ui.set_update_status(format!("Cannot open release page: {error}").into());
            }
        }
    });
    if std::env::var_os("K3_UPGRADE_FAILED").is_some() {
        ui.set_overlay(Overlay::About);
        ui.set_update_status(FAILURE.into());
    } else {
        ui.invoke_check_updates();
    }
}

const FAILURE: &str = "Upgrade failed. See the diagnostic log for details.";

fn online_installation() -> Option<(PathBuf, PathBuf)> {
    let root = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let python = root.join(if cfg!(windows) {
        "runtime/python/python.exe"
    } else {
        "runtime/python/bin/python3"
    });
    (python.is_file()
        && root.join("installation-state.json").is_file()
        && root.join("scripts/install-online.py").is_file())
    .then_some((root, python))
}

fn report_failure(ui: &K3Window, error: &io::Error) {
    if let Ok(log) = DiagnosticLog::initialize() {
        log.record(format!("Upgrade failed: {error}"));
    }
    ui.set_upgrade_phase(UpgradePhase::Idle);
    ui.set_update_status(FAILURE.into());
}

fn prepare(weak: &slint::Weak<K3Window>, version: &str) -> io::Result<()> {
    let (root, python) =
        online_installation().ok_or_else(|| io::Error::other("Missing online installer"))?;
    let log = OpenOptions::new()
        .append(true)
        .open(DiagnosticLog::initialize()?.path())?;
    let mut command = Command::new(python);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command
        .args(["-I", "-B"])
        .arg(root.join("scripts/install-online.py"))
        .arg("--prefix")
        .arg(&root)
        .arg("--repo")
        .arg(release_repository().map_err(io::Error::other)?)
        .arg("--gui-upgrade")
        .arg(version)
        .env_remove("K3_UPGRADE_FAILED")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(log)
        .spawn()?;
    let output = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Missing updater output"))?;
    for line in BufReader::new(output).lines() {
        let phase = match line?.as_str() {
            "READY" => UpgradePhase::Programs,
            "FULL" => UpgradePhase::Full,
            _ => continue,
        };
        // Closing the pipe without sending "apply" discards the staged files.
        let input = RefCell::new(child.stdin.take());
        let owner = weak.clone();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_upgrade_phase(phase);
            ui.on_finish_upgrade(move |apply| {
                let Some(ui) = owner.upgrade() else { return };
                if apply && ui.get_upgrade_blocked() {
                    return;
                }
                let Some(mut pipe) = input.take() else { return };
                if !apply {
                    ui.set_upgrade_phase(UpgradePhase::Idle);
                } else if let Err(error) = pipe.write_all(b"apply\n") {
                    report_failure(&ui, &error);
                } else {
                    let _ = slint::quit_event_loop();
                }
            });
        });
        child.wait()?;
        return Ok(());
    }
    let status = child.wait()?;
    Err(io::Error::other(format!(
        "Updater exited before handoff: {status}"
    )))
}

fn start(weak: slint::Weak<K3Window>, running: Arc<AtomicBool>) {
    if running.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Some(ui) = weak.upgrade() {
        ui.set_update_checking(true);
        ui.set_update_status("Checking for updates…".into());
    }
    std::thread::spawn(move || {
        let outcome =
            release_repository().and_then(|repo| check_release(&repo, env!("CARGO_PKG_VERSION")));
        running.store(false, Ordering::Release);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_update_checking(false);
            ui.set_upgrade_version(slint::SharedString::default());
            let (message, url) = match outcome {
                Ok(ReleaseStatus::Current) => ("K3 is up to date".into(), String::new()),
                Ok(ReleaseStatus::Available { version, url }) => {
                    if online_installation().is_some() {
                        ui.set_upgrade_version(version.as_str().into());
                    }
                    (format!("K3 {version} is available"), url)
                }
                Err(error) => (format!("Update check failed: {error}"), String::new()),
            };
            ui.set_update_status(message.into());
            ui.set_release_url(url.into());
        });
    });
}
