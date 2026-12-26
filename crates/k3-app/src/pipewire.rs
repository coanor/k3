//! Linux audio preferences shared by the desktop and terminal entry points.
use std::{env, os::unix::process::CommandExt, process::Command};

/// Request a short `PipeWire` period before the first audio client is created.
/// Existing session or launcher choices take priority. The JACK callback
/// always uses the actual graph rate and size, even if this request is ignored.
///
/// Call only at executable startup, before creating threads or opening files.
/// A successful exec replaces this process with the same binary and arguments.
pub fn prepare_pipewire(stable: impl FnOnce() -> bool) {
    if env::var_os("K3_AUDIO_BACKEND").is_some_and(|v| v == "alsa")
        || ["PIPEWIRE_LATENCY", "PIPEWIRE_QUANTUM", "PIPEWIRE_RATE"]
            .iter()
            .any(|key| env::var_os(key).is_some())
    {
        return;
    }

    let latency = if stable() { "256/48000" } else { "128/48000" };
    // Rust 2024 forbids safe mutation of the live process environment.
    // Pass a latency request only to this process.
    // PIPEWIRE_LATENCY above prevents a second exec.
    let mut args = env::args_os();
    let mut command = Command::new("/proc/self/exe");
    if let Some(name) = args.next() {
        command.arg0(name);
    }
    let error = command.args(args).env("PIPEWIRE_LATENCY", latency).exec();
    eprintln!("Could not request PipeWire latency ({error}). Using system audio settings.");
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    #[test]
    fn process_latency_respects_launch_options() {
        // Run each case in a fresh process so this test never changes the
        // environment shared by other tests or opens a real device.
        const CASE: &str = "K3_TEST_PIPEWIRE_MODE";
        if let Ok(mode) = std::env::var(CASE) {
            super::prepare_pipewire(|| mode == "stable");
            let hint = std::env::var("PIPEWIRE_LATENCY").ok();
            let expected = match mode.as_str() {
                "default" => Some("128/48000"),
                "stable" => Some("256/48000"),
                "custom" => Some("512/44100"),
                _ => None,
            };
            assert_eq!(hint.as_deref(), expected);
            return;
        }

        for (mode, option) in [
            ("default", None),
            ("stable", None),
            ("custom", Some(("PIPEWIRE_LATENCY", "512/44100"))),
            ("quantum", Some(("PIPEWIRE_QUANTUM", "96/48000"))),
            ("rate", Some(("PIPEWIRE_RATE", "1/44100"))),
            ("alsa", Some(("K3_AUDIO_BACKEND", "alsa"))),
        ] {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "pipewire::tests::process_latency_respects_launch_options",
                ])
                .env(CASE, mode)
                .env_remove("K3_AUDIO_BACKEND")
                .env_remove("PIPEWIRE_LATENCY")
                .env_remove("PIPEWIRE_QUANTUM")
                .env_remove("PIPEWIRE_RATE");
            if let Some((name, value)) = option {
                command.env(name, value);
            }
            let result = command.output().unwrap();
            assert!(result.status.success(), "{mode}: {result:?}");
        }
    }
}
