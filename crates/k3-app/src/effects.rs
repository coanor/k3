use std::num::NonZeroU32;

use k3_core::VocalEffectPreset;
use k3_dsp::VocalChain;

pub(crate) fn prepare(preset: VocalEffectPreset, rate: NonZeroU32) -> VocalChain {
    match preset {
        VocalEffectPreset::Clean => VocalChain::default(),
        VocalEffectPreset::Studio => VocalChain::studio(rate),
        VocalEffectPreset::Ktv => VocalChain::ktv(rate),
        VocalEffectPreset::Theater => VocalChain::theater(rate),
        VocalEffectPreset::Church => VocalChain::church(rate),
        VocalEffectPreset::Live => VocalChain::live(rate),
        VocalEffectPreset::Custom(settings) => VocalChain::custom(rate, settings),
    }
}
