//! Windows reports the interface name for each default endpoint. Only use
//! ASIO when both endpoints identify the same interface and one driver fits.

pub(super) fn driver_index<'a>(
    input: &str,
    output: &str,
    drivers: impl Iterator<Item = &'a str>,
) -> Option<usize> {
    let interface = input.trim().to_ascii_lowercase();
    if !interface.eq_ignore_ascii_case(output.trim()) {
        return None;
    }
    let base = interface.strip_suffix(" audio").unwrap_or(&interface);
    if !base
        .split_whitespace()
        .any(|word| !matches!(word, "usb" | "audio" | "device" | "driver" | "asio"))
    {
        return None;
    }

    // The ASIO registry and Windows endpoint APIs have no shared device ID.
    // Compare whole names, never a vendor substring or the first installed driver.
    let mut matches = drivers.enumerate().filter(|(_, name)| {
        let name = name.trim().to_ascii_lowercase();
        let name = name.strip_suffix(" driver").unwrap_or(&name);
        let name = name
            .strip_prefix("asio ")
            .or_else(|| name.strip_suffix(" asio"))
            .unwrap_or(name);
        name == interface || name == base
    });
    let (index, _) = matches.next()?;
    matches.next().is_none().then_some(index)
}

/// A larger interface may have a different default channel pair. Keep the
/// Windows endpoint route in that case instead of guessing physical ports.
pub(super) fn input_channels((inputs, outputs): (i32, i32)) -> Option<u16> {
    match (inputs, outputs) {
        (1, 2) => Some(1),
        (2, 2) => Some(2),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_default_pair_across_driver_naming_conventions() {
        let drivers = ["ASIO Delta 8", "Orchid USB ASIO", "Maple ASIO Driver"];
        for (endpoint, index) in [("Delta 8", 0), ("Orchid USB Audio", 1), ("Maple", 2)] {
            assert_eq!(
                driver_index(endpoint, &endpoint.to_lowercase(), drivers.into_iter()),
                Some(index)
            );
        }
    }

    #[test]
    fn keeps_shared_audio_for_split_devices_or_uncertain_identity() {
        for (mic, speakers, drivers) in [
            ("Maple", "Headset", ["Maple ASIO", "Headset ASIO"]),
            ("Maple", "Maple", ["Maple ASIO", "ASIO Maple"]),
            ("Maple 1", "Maple 1", ["Maple 12 ASIO", "Maple ASIO"]),
            (
                "USB Audio Device",
                "USB Audio Device",
                ["USB Audio Device ASIO", "Maple"],
            ),
            ("", "", ["ASIO", "Maple"]),
        ] {
            assert_eq!(driver_index(mic, speakers, drivers.into_iter()), None);
        }
    }

    #[test]
    fn preserves_mono_and_stereo_capture_without_guessing_extra_ports() {
        assert_eq!(input_channels((1, 2)), Some(1));
        assert_eq!(input_channels((2, 2)), Some(2));
        for layout in [(0, 2), (-1, 2), (1, 1), (8, 2), (2, 4)] {
            assert_eq!(input_channels(layout), None);
        }
    }
}
