use std::path::PathBuf;

use k3_core::VocalEffectPreset;
use k3_gui::settings::{
    GuiLanguage, GuiQualityModel, GuiSeparationProfile, GuiSettings, GuiTheme, RecordingSettings,
    WindowSize,
};

#[test]
fn gui_settings_round_trip_without_reusing_tui_configuration() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("gui.json");
    let expected = GuiSettings {
        projects_root: Some(PathBuf::from("/music/k3-projects")),
        volume: 0.72,
        project_order: k3_app::ProjectOrder::RecordedNewest,
        recording: RecordingSettings {
            default_effect: VocalEffectPreset::Church,
            last_custom: Some(k3_core::VocalSettings::default()),
            vocal_presets: [("My voice".into(), k3_core::VocalSettings::default())].into(),
            format: k3_app::RecordingFormat::Lossless,
            monitoring: false,
            monitor_input: k3_app::MonitorInput::Right,
            pipewire_stable: true,
            device_corrections_ms: [("input-output".into(), 47)].into(),
            levels: k3_app::RecordingLevels {
                backing: 60,
                vocal: 115,
                monitor: 150,
            },
        },
        separation_profile: GuiSeparationProfile::Compatible,
        separation_quality_model: GuiQualityModel::BsRoformer1297,
        language: GuiLanguage::TraditionalChinese,
        theme: GuiTheme::Light,
        window: WindowSize {
            width: 1280,
            height: 800,
        },
        last_project_id: None,
        ..GuiSettings::default()
    };

    expected.save_to(&path).unwrap();

    assert_eq!(GuiSettings::load_from(&path).unwrap(), expected);
}

#[test]
fn updating_a_named_sound_keeps_the_selected_custom_values() {
    let mut settings: RecordingSettings = serde_json::from_str(
        r#"{"default_effect":{"custom":{"gate_db":-52,"reverb":21}},
            "vocal_presets":{"Studio A":{"reverb":21}}}"#,
    )
    .unwrap();
    settings.vocal_presets.get_mut("Studio A").unwrap().reverb = 64;
    let saved = serde_json::to_string(&settings).unwrap();
    let loaded: RecordingSettings = serde_json::from_str(&saved).unwrap();
    assert_eq!(loaded.vocal_presets["Studio A"].reverb, 64);
    assert_eq!(
        loaded.default_effect,
        VocalEffectPreset::Custom(k3_core::VocalSettings {
            gate_db: -52,
            reverb: 21,
            ..Default::default()
        })
    );
}

#[test]
fn split_recording_settings_migrate_to_the_auditioned_preset() {
    let settings: RecordingSettings = serde_json::from_str(
        r#"{"monitoring":false,"default_effect":"ktv","monitor_effect":"live"}"#,
    )
    .unwrap();
    assert_eq!(settings.default_effect, VocalEffectPreset::Live);
    assert!(!settings.monitoring);
    let saved = serde_json::to_value(&settings).unwrap();
    assert_eq!(saved["default_effect"], "live");
    assert!(saved.get("monitor_effect").is_none());
    assert_eq!(
        serde_json::from_value::<RecordingSettings>(saved).unwrap(),
        settings
    );
}

#[test]
fn existing_gui_settings_default_to_clean_recordings_with_monitoring() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("gui.json");
    std::fs::write(
        &path,
        r#"{"schema_version":1,"projects_root":null,"volume":1.0,"recording":{},"window":{"width":1280,"height":800},"last_project_id":null}"#,
    )
    .unwrap();

    let settings = GuiSettings::load_from(&path).unwrap();
    assert_eq!(settings.project_order, k3_app::ProjectOrder::NameAscending);
    assert_eq!(settings.recording.default_effect, VocalEffectPreset::Clean);
    assert_eq!(
        settings.recording.levels,
        k3_app::RecordingLevels::default()
    );
    assert_eq!(settings.recording.format, k3_app::RecordingFormat::Compact);
    assert!(settings.recording.monitoring);
    assert!(!settings.recording.pipewire_stable);
    assert!(GuiSettings::default().recording.monitoring);
    assert_eq!(settings.separation_profile, GuiSeparationProfile::Quality);
    assert_eq!(
        settings.separation_quality_model,
        GuiQualityModel::RuntimeDefault
    );
    assert_eq!(settings.language, GuiLanguage::English);
    assert_eq!(settings.theme, GuiTheme::System);
}
