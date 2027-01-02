use std::sync::{Arc, Mutex};

use k3_app::GuiRecordingController;
use k3_core::{VocalEffectPreset, VocalSettings};
use slint::{ComponentHandle, SharedString, VecModel};

use super::{AppData, K3Window, VoiceMeter, VoiceTuning, effect_index};
use crate::settings::{RecordingSettings, SettingsWriterHandle};

impl From<VocalSettings> for VoiceTuning {
    fn from(value: VocalSettings) -> Self {
        let value = value.bounded();
        Self {
            input_db: i32::from(value.input_db),
            gate_db: i32::from(value.gate_db),
            warmth_db: i32::from(value.warmth_db),
            clarity_db: i32::from(value.clarity_db),
            clarity_hz: i32::from(value.clarity_hz),
            clarity_q_tenths: i32::from(value.clarity_q_tenths),
            compression: i32::from(value.compression),
            de_ess: i32::from(value.de_ess),
            reverb: i32::from(value.reverb),
            delay: i32::from(value.delay),
            ceiling_db: i32::from(value.ceiling_db),
            bypass: value.bypass,
        }
    }
}

impl From<VoiceTuning> for VocalSettings {
    fn from(value: VoiceTuning) -> Self {
        Self {
            input_db: i8::try_from(value.input_db).unwrap_or_default(),
            gate_db: i8::try_from(value.gate_db).unwrap_or_default(),
            warmth_db: i8::try_from(value.warmth_db).unwrap_or_default(),
            clarity_db: i8::try_from(value.clarity_db).unwrap_or_default(),
            clarity_hz: u16::try_from(value.clarity_hz).unwrap_or_default(),
            clarity_q_tenths: u8::try_from(value.clarity_q_tenths).unwrap_or_default(),
            compression: u8::try_from(value.compression).unwrap_or_default(),
            de_ess: u8::try_from(value.de_ess).unwrap_or_default(),
            reverb: u8::try_from(value.reverb).unwrap_or_default(),
            delay: u8::try_from(value.delay).unwrap_or_default(),
            ceiling_db: i8::try_from(value.ceiling_db).unwrap_or_default(),
            bypass: value.bypass,
        }
        .bounded()
    }
}

pub(super) fn current(settings: &RecordingSettings) -> VocalSettings {
    match settings.default_effect {
        VocalEffectPreset::Custom(voice) => voice,
        _ => settings.last_custom.unwrap_or_default(),
    }
}

pub(super) fn configure(ui: &K3Window, settings: &RecordingSettings) {
    ui.set_voice_tuning(current(settings).into());
    ui.set_voice_presets(VecModel::from_slice(
        &settings
            .vocal_presets
            .keys()
            .map(|name| SharedString::from(name.as_str()))
            .collect::<Vec<_>>(),
    ));
}

pub(super) fn install(
    ui: &K3Window,
    data: &Arc<Mutex<AppData>>,
    recording: &Arc<Mutex<GuiRecordingController>>,
    writer: &SettingsWriterHandle,
) {
    install_meter(ui, Arc::clone(recording));
    ui.set_voice_writable(data.lock().is_ok_and(|state| state.settings_writable));
    ui.on_voice_defaults(|| VocalSettings::default().into());
    let shared = Arc::clone(data);
    ui.on_load_voice(move |name| {
        shared
            .lock()
            .ok()
            .and_then(|state| {
                state
                    .settings
                    .recording
                    .vocal_presets
                    .get(name.as_str())
                    .copied()
            })
            .unwrap_or_default()
            .into()
    });
    let shared = Arc::clone(data);
    let weak = ui.as_weak();
    let saver = writer.clone();
    ui.on_save_voice(move |name| {
        let Some(ui) = weak.upgrade() else { return -1 };
        let name = name.trim();
        if name.is_empty() {
            return -1;
        }
        if let Ok(mut state) = shared.lock()
            && state.settings_writable
        {
            let settings = &mut state.settings.recording;
            settings
                .vocal_presets
                .insert(name.to_owned(), ui.get_voice_tuning().into());
            configure(&ui, settings);
            let index = settings.vocal_presets.keys().position(|key| key == name);
            saver.persist(state.settings.clone());
            return index.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1);
        }
        -1
    });

    let data = Arc::clone(data);
    let recording = Arc::clone(recording);
    let writer = writer.clone();
    let weak = ui.as_weak();
    ui.on_edit_voice(move |save| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_recording_state() != super::RecordingState::Idle {
            return;
        }
        let voice = ui.get_voice_tuning().into();
        let effect = VocalEffectPreset::Custom(voice);
        let previous = {
            let Ok(mut state) = data.lock() else { return };
            let previous = state.settings.recording.default_effect;
            state.settings.recording.default_effect = effect;
            state.settings.recording.last_custom = None;
            if save && state.settings_writable {
                writer.persist(state.settings.clone());
            }
            previous
        };
        ui.set_mic_effect_index(effect_index(effect));
        if previous != effect && ui.get_preview_active() {
            if !matches!(previous, VocalEffectPreset::Custom(_)) {
                ui.invoke_set_preview(true);
            } else if !ui.get_preview_busy()
                && let Ok(controller) = recording.lock()
            {
                controller.tune_preview(voice);
            }
        }
    });
}

fn install_meter(ui: &K3Window, recording: Arc<Mutex<GuiRecordingController>>) {
    let weak = ui.as_weak();
    ui.on_read_meter(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(meter) = recording
            .try_lock()
            .ok()
            .and_then(|controller| controller.take_meter())
        else {
            return;
        };
        let last = ui.get_voice_meter();
        // Display -60..0 dBFS with immediate attack, 3 dB release per tick and
        // a one-second full-scale hold. Include the positive maximum of signed 16-bit PCM.
        let input = 60.0 + 20.0 * meter.input_peak.clamp(0.001, 1.0).log10();
        ui.set_voice_meter(VoiceMeter {
            input: input.max(last.input - 3.0).max(0.0),
            reduction: meter.compression_db.max(last.reduction - 3.0).max(0.0),
            clip_ticks: if meter.input_peak >= 32767.0 / 32768.0 {
                20
            } else {
                (last.clip_ticks - 1).max(0)
            },
            capture_gap: meter.capture_frames_lost != 0,
            monitor_gap: meter.monitor_frames_lost != 0 || meter.monitor_underruns != 0,
        });
    });
}
