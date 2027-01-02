//! Shared serde adapter for the flattened recording preset in GUI and library settings.

use k3_core::VocalEffectPreset;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Deserialize, Serialize)]
struct StoredEffect {
    #[serde(default)]
    default_effect: VocalEffectPreset,
    #[serde(skip_serializing_if = "Option::is_none")]
    monitor_effect: Option<VocalEffectPreset>,
}

/// Keep the sound the singer heard when migrating a split configuration.
///
/// # Errors
/// Returns the deserializer error for an invalid preset.
pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<VocalEffectPreset, D::Error> {
    let stored = StoredEffect::deserialize(input)?;
    Ok(stored.monitor_effect.unwrap_or(stored.default_effect))
}

/// Write a single preset for monitoring and new mixes.
///
/// # Errors
/// Returns the serializer error if writing the settings fails.
pub fn serialize<S: Serializer>(preset: &VocalEffectPreset, output: S) -> Result<S::Ok, S::Error> {
    StoredEffect {
        default_effect: *preset,
        monitor_effect: None,
    }
    .serialize(output)
}
