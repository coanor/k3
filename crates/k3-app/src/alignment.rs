use symphonia_core::dsp::{complex::Complex, fft::Fft};

/// Read-only troubleshooting. Never used to choose the recording offset.
pub(crate) fn diagnose_bleed(
    dry: &[f32],
    channels: usize,
    mut backing: impl Iterator<Item = f32>,
    rate: u32,
) -> Option<i32> {
    let limit = (dry.len() / channels).min(rate as usize * 12);
    let intro: Vec<_> = backing.by_ref().take(limit * 2).collect();
    acoustic_offset_ms(&dry[..limit * channels], channels, &intro, rate)
        .or_else(|| weak_bleed_offset_ms(dry, channels, intro.into_iter().chain(backing), rate))
}

/// Compare one-second sections of microphone bleed with the rendered backing.
/// Require agreement across independent windows so a sung note or a single
/// transient cannot override the device timestamps.
fn acoustic_offset_ms(dry: &[f32], channels: usize, backing: &[f32], rate: u32) -> Option<i32> {
    let block = (rate as usize / 2_000).max(1);
    let second = rate as usize / block;
    if second < 1_000 || backing.len() / 2 < 4 * second * block {
        return None;
    }
    let mic = differences(dry.iter().copied(), block * channels);
    let reference = differences(backing.iter().copied(), block * 2);
    let mut matches = Vec::new();
    for (index, window) in mic.chunks_exact(second).enumerate().skip(1) {
        let start = (index - 1) * second;
        let Some(search) = reference.get(start..start + 3 * second) else {
            break;
        };
        if let Some(peak) = correlation_peak(window, search)
            && peak.score >= 0.14
            && peak.runner_up < peak.score * 0.98
        {
            matches.push((peak.offset_ms(second, block, rate)?, peak.score));
        }
    }
    let &(best, score) = matches.iter().max_by(|a, b| a.1.total_cmp(&b.1))?;
    let agreeing = matches
        .iter()
        .filter(|(ms, _)| ms.abs_diff(best) <= 2)
        .count();
    (score >= 0.25 && agreeing >= 2 && agreeing * 2 > matches.len()).then_some(best)
}

/// A quiet intro can hide the bleed. Rank windows across the take by the
/// backing-to-microphone energy ratio, then check a bounded number at higher
/// resolution. Keep only downsampled signals during this second pass.
fn weak_bleed_offset_ms(
    dry: &[f32],
    channels: usize,
    backing: impl Iterator<Item = f32>,
    rate: u32,
) -> Option<i32> {
    // Keep high-frequency detail in faint bleed. A three-second search
    // still fits in a 32768-point FFT at any input sample rate.
    let block = (rate as usize).div_ceil(10_000).max(1);
    let second = rate as usize / block;
    if second < 1_000 || dry.len() / channels < second * block * 5 {
        return None;
    }
    let mic = differences(dry.iter().copied(), block * channels);
    let reference = differences(backing.take(dry.len() / channels * 2), block * 2);
    let mut candidates = Vec::new();
    for (index, window) in mic.chunks(second).enumerate() {
        let origin = index * second;
        if window.len() < second / 2 || origin >= reference.len() {
            break;
        }
        // At the boundaries, search only the available lags. The last
        // seconds after singing stops can be the only usable evidence.
        let start = origin.saturating_sub(second);
        let end = (origin + window.len() + second).min(reference.len());
        let search = &reference[start..end];
        if search.len() < window.len() + second / 2 {
            continue;
        }
        let mic_energy = energy(window);
        let reference_energy = energy(search);
        if mic_energy > 0.0 && reference_energy > 0.0 {
            let ratio = reference_energy / mic_energy
                * f64::from(u32::try_from(window.len()).ok()?)
                / f64::from(u32::try_from(search.len()).ok()?);
            candidates.push((ratio, window, search, origin - start));
        }
    }
    candidates.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
    let mut offsets = Vec::new();
    for (_, window, search, zero_lag) in candidates.into_iter().take(12) {
        let Some(peak) = correlation_peak(window, search) else {
            continue;
        };
        // Weak peaks must stand out both from the correlation noise floor
        // and from competing delays caused by repeated notes.
        if peak.score >= 0.08 && peak.score >= 4.0 * peak.rms && peak.runner_up < 0.90 * peak.score
        {
            offsets.push((
                peak.offset_ms(zero_lag, block, rate)?,
                peak.score >= 6.0 * peak.rms,
            ));
        }
    }
    offsets.sort_unstable();
    let median = offsets.get(offsets.len() / 2)?.0;
    let total = offsets.len();
    offsets.retain(|(ms, _)| ms.abs_diff(median) <= 2);
    let clear = offsets.iter().filter(|(_, clear)| *clear).count();
    let reliable = clear >= 2 || (clear >= 1 && offsets.len() >= 3);
    (reliable && offsets.len() * 2 > total).then_some(median)
}

// Summing each block downmixes and low-pass filters before decimation. The
// first difference reduces the influence of bass and DC on the correlation.
fn differences(samples: impl Iterator<Item = f32>, block: usize) -> Vec<f32> {
    let mut sum = 0.0;
    let mut previous = None;
    let mut result = Vec::new();
    for (index, value) in samples.enumerate() {
        sum += value;
        if (index + 1) % block == 0 {
            if let Some(last) = previous.replace(sum) {
                result.push(sum - last);
            }
            sum = 0.0;
        }
    }
    result
}

struct Peak {
    position: usize,
    score: f64,
    runner_up: f64,
    rms: f64,
}

impl Peak {
    fn offset_ms(&self, zero_lag: usize, block: usize, rate: u32) -> Option<i32> {
        let lag = i64::try_from(zero_lag).ok()? - i64::try_from(self.position).ok()?;
        let offset = lag * i64::try_from(block).ok()? * 1_000;
        let rate = i64::from(rate);
        i32::try_from((offset + offset.signum() * rate / 2) / rate).ok()
    }
}

fn energy(data: &[f32]) -> f64 {
    data.iter().map(|&x| f64::from(x).powi(2)).sum()
}

// Only the lags for which the entire window fits in the search are used.
// Those dot products never wrap, so padding to the search length suffices.
fn sliding_dots(window: &[f32], search: &[f32]) -> Vec<Complex> {
    let size = search.len().next_power_of_two();
    let fft = Fft::new(size);
    let spectrum = |samples: &[f32]| {
        let mut bins = vec![Complex::new(0.0, 0.0); size];
        for (bin, &sample) in bins.iter_mut().zip(samples) {
            bin.re = sample;
        }
        fft.fft_inplace(&mut bins);
        bins
    };
    let mut dots = spectrum(search);
    for (bin, mic) in dots.iter_mut().zip(spectrum(window)) {
        *bin *= mic.conj();
    }
    fft.ifft_inplace(&mut dots);
    dots
}

fn correlation_peak(window: &[f32], search: &[f32]) -> Option<Peak> {
    let mic_energy = energy(window);
    if mic_energy <= 0.0 {
        return None;
    }
    let dots = sliding_dots(window, search);
    // Do not amplify FFT roundoff when the candidate is effectively silent.
    let floor = energy(search) * 1e-9;
    let mut reference_energy = energy(&search[..window.len()]);
    let mut peaks = Vec::with_capacity(search.len() - window.len() + 1);
    for (index, candidate) in search.windows(window.len()).enumerate() {
        if index > 0 {
            reference_energy += f64::from(candidate[window.len() - 1]).powi(2)
                - f64::from(search[index - 1]).powi(2);
        }
        peaks.push(if reference_energy > floor {
            f64::from(dots[index].re.abs()) / (mic_energy * reference_energy).sqrt()
        } else {
            0.0
        });
    }
    let (position, &score) = peaks.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1))?;
    let runner_up = peaks
        .iter()
        .enumerate()
        .filter(|(index, _)| index.abs_diff(position) > 6)
        .map(|(_, &value)| value)
        .fold(0.0, f64::max);
    let mean_square = peaks.iter().map(|value| value * value).sum::<f64>()
        / f64::from(u32::try_from(peaks.len()).ok()?);
    Some(Peak {
        position,
        score,
        runner_up,
        rms: mean_square.sqrt(),
    })
}

/// Locate a known calibration burst in one microphone channel. Reject
/// ambiguous echoes, weak matches and peaks close to the noise floor.
pub(crate) fn probe_lag_ms(
    burst: &[f32],
    capture: &[f32],
    origin: usize,
    block: usize,
    rate: u32,
) -> Option<i32> {
    let peak = correlation_peak(burst, capture)?;
    if peak.score < 0.09 || peak.score < 6.0 * peak.rms || peak.runner_up > 0.8 * peak.score {
        return None;
    }
    peak.offset_ms(origin, block, rate)?.checked_neg()
}

#[cfg(test)]
mod tests {
    use super::{acoustic_offset_ms, weak_bleed_offset_ms};

    #[test]
    fn requires_two_independent_matches_even_at_the_end_of_a_take() {
        let mut state = 53_u32;
        let mut noise = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            if state < u32::MAX / 2 { -0.1 } else { 0.1 }
        };
        let reference: Vec<_> = (0..64_000).map(|_| noise()).collect();
        let stereo: Vec<_> = reference.iter().flat_map(|&x| [x, x]).collect();
        let mut mic: Vec<_> = (0..reference.len()).map(|_| noise()).collect();
        let detect = |mic: &[f32]| weak_bleed_offset_ms(mic, 1, stereo.iter().copied(), 8_000);
        assert_eq!(detect(&mic), None);
        for i in 56_000..64_000 {
            mic[i] += 0.15 * reference[i - 1_016];
        }
        assert_eq!(detect(&mic), None);
        for i in 48_000..56_000 {
            mic[i] += 0.15 * reference[i - 1_016];
        }
        assert_eq!(detect(&mic), Some(127));
    }

    #[test]
    fn silence_and_repeated_beats_do_not_supply_a_unique_offset() {
        let mut mic = vec![0.0; 6_000];
        let mut backing = vec![0.0; 12_000];
        assert_eq!(acoustic_offset_ms(&mic, 1, &backing, 1_000), None);
        assert_eq!(
            weak_bleed_offset_ms(&mic, 1, backing.iter().copied(), 1_000),
            None
        );
        for index in (0..6_000).step_by(100) {
            mic[index + 35] = 0.1;
            backing[2 * index] = 0.3;
        }
        assert_eq!(acoustic_offset_ms(&mic, 1, &backing, 1_000), None);
        assert_eq!(
            weak_bleed_offset_ms(&mic, 1, backing.iter().copied(), 1_000),
            None
        );
    }
}
