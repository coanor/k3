#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

fn main() {
    #[cfg(target_os = "linux")]
    k3_app::prepare_pipewire(|| {
        k3_gui::settings::GuiSettings::load()
            .is_ok_and(|settings| settings.recording.pipewire_stable)
    });
    k3_gui::launch();
}
