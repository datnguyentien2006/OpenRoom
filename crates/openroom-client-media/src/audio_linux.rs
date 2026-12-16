//! Which Linux audio devices are real, and which are ALSA plugins or loopback
//! monitors wearing a device's name.
//!
//! The ALSA host is not a device list the way WASAPI's is. It enumerates every
//! name a user or a package could have defined — the `null` sink, the
//! rate-converting plugins (`lavrate`, `samplerate`, `speexrate`), the mixers
//! (`upmix`, `vdownmix`), the `jack`/`oss` bridges, and the S/PDIF outputs
//! (`iec958`, `hdmi`, `surround*`) — beside the machine's actual sound cards.
//! On a PulseAudio or PipeWire box it also enumerates each card's own output
//! looped back as a source: the `.monitor` devices. Offering any of those in a
//! picker is the Linux half of the "no microphone found" defect: the user picks
//! the first row, it is a monitor of their speaker, and the far end hears the
//! echo of itself.
//!
//! This module is the filter. It is **pure**: it holds no OS handle, opens
//! nothing and calls nothing, so it compiles and is tested on every host — the
//! gate host is Windows MSVC and the product's other target is Linux, and the
//! whole decision must be covered on both. The backend in `crate::device`
//! enumerates the real devices and routes its Linux list through
//! [`filter_inputs`] and [`filter_outputs`]; every other host keeps its
//! enumeration untouched.
//!
//! The rules are name-based because that is all the ALSA host gives: a device is
//! judged by its label and by its id, and it is kept only if **both** look like a
//! device. Matching is case-insensitive throughout, since the same plugin is
//! spelled `null`, `Null` and `NULL` by different tools.

/// The ALSA plugin and virtual names that are never a real device, for either
/// direction: the null sink, the rate converters, the channel mixers, and the
/// JACK and OSS bridges. Compared against the name's leading plugin token, so
/// `null` and `lavrate:CARD=x` both match.
const VIRTUAL_TOKENS: [&str; 8] = [
    "null",
    "lavrate",
    "samplerate",
    "speexrate",
    "upmix",
    "vdownmix",
    "jack",
    "oss",
];

/// The leading ALSA plugin token of a device name: everything before the first
/// `:` or `.`, trimmed. `surround21:CARD=X` -> `surround21`,
/// `hw:CARD=Y,DEV=0` -> `hw`,
/// `alsa_output.pci-0000_00_1f.3.analog-stereo.monitor` -> `alsa_output`, and a
/// bare `null` -> `null`. Returned as a borrowed slice, so the caller compares it
/// case-insensitively without allocating.
fn plugin_token(name: &str) -> &str {
    let name = name.trim();
    let end = name.find([':', '.']).unwrap_or(name.len());
    name[..end].trim()
}

/// Whether the name's leading plugin token is one of [`VIRTUAL_TOKENS`].
fn is_virtual(name: &str) -> bool {
    let token = plugin_token(name);
    VIRTUAL_TOKENS
        .iter()
        .any(|known| token.eq_ignore_ascii_case(known))
}

/// Whether `name` contains `needle` (already lowercase) anywhere,
/// case-insensitively, over an ASCII byte window -- no allocation.
fn contains_ascii_ci(name: &str, needle: &[u8]) -> bool {
    name.as_bytes().windows(needle.len()).any(|window| {
        window
            .iter()
            .zip(needle)
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
    })
}

/// Whether the name is a monitor source, case-insensitively: either the
/// `.monitor` suffix form or the human label form ("Monitor of Built-in
/// Audio", as PulseAudio/PipeWire present it). A monitor source is a card's
/// own playback looped back into a capture stream, so it is never a
/// microphone whatever else its name says. Inputs only: see name_is_usable.
fn is_monitor(name: &str) -> bool {
    contains_ascii_ci(name, b".monitor") || contains_ascii_ci(name, b"monitor of ")
}

/// Whether one name — a label or an id — passes the rules for the given
/// direction. `input` is true for the capture side.
fn name_is_usable(name: &str, input: bool) -> bool {
    if is_virtual(name) {
        return false;
    }
    let token = plugin_token(name);
    if !input {
        // dsnoop is ALSA's capture-sharing plugin; it is never a playback
        // device, so as an output it can only be a mislabelled capture row.
        return !token.eq_ignore_ascii_case("dsnoop");
    }
    // Playback-only plugin tokens offered as microphones: dmix is the
    // userspace mixing output plugin, and front/rear/center_lfe/side are
    // output channel configurations, not capture devices. Exact token
    // match (the part before the first colon or dot), case-insensitive.
    const INPUT_ONLY_TOKENS: [&str; 5] = ["dmix", "front", "rear", "center_lfe", "side"];
    if INPUT_ONLY_TOKENS
        .iter()
        .any(|known| token.eq_ignore_ascii_case(known))
    {
        return false;
    }
    // The remaining input-only exclusions: S/PDIF and surround outputs are
    // real devices, but they are playback-only and wrong as a mic, and a
    // monitor is a loopback of our own speaker.
    if token
        .get(..8)
        .is_some_and(|head| head.eq_ignore_ascii_case("surround"))
    {
        return false;
    }
    if token.eq_ignore_ascii_case("iec958") || token.eq_ignore_ascii_case("hdmi") {
        return false;
    }
    !is_monitor(name)
}

/// Whether a Linux capture device named `label` (id `id`) is usable as a mic.
///
/// A device is judged by both strings and kept only if both look like a real
/// input: an id that is one of the ALSA plugins drops the row even when the label
/// is clean, and vice versa.
pub fn is_usable_input(id: &str, label: &str) -> bool {
    name_is_usable(id, true) && name_is_usable(label, true)
}

/// Whether a Linux playback device named `label` (id `id`) is usable as a
/// speaker.
///
/// The plugin tokens are excluded here too; the input-only exclusions are not,
/// because `hdmi`, `iec958` and `surround*` are exactly the outputs a speaker
/// picker should offer.
pub fn is_usable_output(id: &str, label: &str) -> bool {
    name_is_usable(id, false) && name_is_usable(label, false)
}

/// Drop unusable capture devices from a `(id, label, is_default)` list, order
/// preserved.
pub fn filter_inputs(rows: Vec<(String, String, bool)>) -> Vec<(String, String, bool)> {
    rows.into_iter()
        .filter(|(id, label, _)| is_usable_input(id, label))
        .collect()
}

/// Drop unusable playback devices from a `(id, label, is_default)` list, order
/// preserved.
pub fn filter_outputs(rows: Vec<(String, String, bool)>) -> Vec<(String, String, bool)> {
    rows.into_iter()
        .filter(|(id, label, _)| is_usable_output(id, label))
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;

    /// One row of the backend's raw `(id, label, is_default)` shape.
    fn row(id: &str, label: &str, is_default: bool) -> (String, String, bool) {
        (id.to_string(), label.to_string(), is_default)
    }

    /// The plugin/virtual tokens, exercised both bare and as `plugin:CARD=x`.
    const VIRTUAL: [&str; 8] = [
        "null",
        "lavrate",
        "samplerate",
        "speexrate",
        "upmix",
        "vdownmix",
        "jack",
        "oss",
    ];

    #[test]
    fn input_rejects_every_alsa_plugin_token() {
        for token in VIRTUAL {
            assert!(
                !is_usable_input("card-1", token),
                "bare {token} label kept as a mic"
            );
            let named = format!("{token}:CARD=x");
            assert!(!is_usable_input("card-1", &named), "{named} kept as a mic");
        }
    }

    #[test]
    fn input_rejects_outputs_offered_as_mics() {
        for name in [
            "surround21",
            "surround21:CARD=X",
            "surround51:CARD=X",
            "iec958",
            "iec958:CARD=X",
            "hdmi",
            "hdmi:CARD=HDMI,DEV=0",
        ] {
            assert!(!is_usable_input("card-1", name), "{name} kept as a mic");
        }
    }

    #[test]
    fn input_rejects_monitor_sources() {
        // The monitor as the label...
        assert!(!is_usable_input(
            "alsa_input.pci-0000_00_1f.3.analog-stereo",
            "alsa_output.pci-0000_00_1f.3.analog-stereo.monitor"
        ));
        // ...and as the id, with a label that says nothing about it.
        assert!(!is_usable_input(
            "alsa_output.pci-0000_00_1f.3.analog-stereo.monitor",
            "Monitor of Built-in Audio"
        ));
    }

    #[test]
    fn input_rejects_playback_only_plugin_tokens() {
        for token in ["dmix", "front", "rear", "center_lfe", "side"] {
            assert!(
                !is_usable_input("card-1", token),
                "bare {token} kept as a mic"
            );
            let named = format!("{token}:CARD=x");
            assert!(!is_usable_input("card-1", &named), "{named} kept as a mic");
            assert!(
                !is_usable_input(&named, "Built-in Mic"),
                "{named} id kept as a mic"
            );
        }
        assert!(!is_usable_input("card-1", "DMIX:CARD=x"));
        assert!(!is_usable_input("card-1", "Front:CARD=x"));
    }

    #[test]
    fn dsnoop_is_a_capture_plugin_rejected_only_as_an_output() {
        assert!(is_usable_input("dsnoop:CARD=Generic,DEV=0", "dsnoop"));
        assert!(!is_usable_output("card-1", "dsnoop"));
        assert!(!is_usable_output(
            "dsnoop:CARD=Generic,DEV=0",
            "Built-in Audio"
        ));
        assert!(!is_usable_output("card-1", "DSNOOP:CARD=x"));
        // The playback-only input tokens remain valid outputs.
        for name in ["front:CARD=x", "dmix:CARD=x"] {
            assert!(
                is_usable_output("card-1", name),
                "{name} dropped as a speaker"
            );
        }
    }

    #[test]
    fn input_rejects_monitor_of_labels() {
        assert!(!is_usable_input(
            "hw:CARD=Generic,DEV=0",
            "Monitor of Built-in Audio Analog Stereo"
        ));
        assert!(!is_usable_input(
            "Monitor of Built-in Audio Analog Stereo",
            "Built-in Mic"
        ));
        assert!(!is_usable_input(
            "hw:CARD=X",
            "PipeWire monitor of Built-in Audio"
        ));
        // Inputs only, as with .monitor: the same words label nothing on
        // the playback side.
        assert!(is_usable_output(
            "hw:CARD=X",
            "Monitor of Built-in Audio Analog Stereo"
        ));
    }

    #[test]
    fn input_keeps_real_devices_and_generic_endpoints() {
        for (id, label) in [
            ("default", "default"),
            ("pipewire", "pipewire"),
            ("pulse", "pulse"),
            ("hw:CARD=Generic,DEV=0", "Built-in Audio Analog Stereo"),
            ("sysdefault:CARD=Generic", "sysdefault"),
            ("plughw:CARD=USB,DEV=0", "USB Audio"),
            ("dsnoop:CARD=Generic,DEV=0", "dsnoop"),
            ("CARD=Generic", "Generic"),
            ("alsa_input.usb-046d_0825-00.analog-mono", "USB Mic"),
        ] {
            assert!(is_usable_input(id, label), "{id} dropped as a mic");
        }
    }

    #[test]
    fn output_rejects_the_plugins_but_keeps_real_outputs() {
        for token in VIRTUAL {
            assert!(
                !is_usable_output("card-1", token),
                "bare {token} label kept as a speaker"
            );
            let named = format!("{token}:CARD=x");
            assert!(
                !is_usable_output("card-1", &named),
                "{named} kept as a speaker"
            );
        }
        // The input-only exclusions are real playback devices.
        for name in [
            "hdmi:CARD=HDMI,DEV=0",
            "iec958:CARD=X",
            "surround21:CARD=X",
            "surround51:CARD=X",
        ] {
            assert!(
                is_usable_output("card-1", name),
                "{name} dropped as a speaker"
            );
        }
        assert!(is_usable_output(
            "hdmi:CARD=HDMI,DEV=0",
            "HDMI Audio Output"
        ));
    }

    #[test]
    fn filters_preserve_order_and_drop_exactly_the_unusable_rows() {
        let inputs = vec![
            row("default", "default", true),
            row("null", "null", false),
            row("hw:CARD=Generic,DEV=0", "Built-in Mic", false),
            row(
                "alsa_input.pci-0000_00_1f.3.analog-stereo",
                "alsa_output.pci-0000_00_1f.3.analog-stereo.monitor",
                false,
            ),
            row("iec958:CARD=X", "S/PDIF", false),
        ];
        assert_eq!(
            filter_inputs(inputs),
            vec![
                row("default", "default", true),
                row("hw:CARD=Generic,DEV=0", "Built-in Mic", false),
            ]
        );

        let outputs = vec![
            row("null", "null", false),
            row("hdmi:CARD=HDMI,DEV=0", "HDMI", true),
            row("surround21:CARD=X", "Surround 2.1", false),
            row("oss", "OSS", false),
            row("hw:CARD=Generic,DEV=0", "Built-in Audio", false),
        ];
        assert_eq!(
            filter_outputs(outputs),
            vec![
                row("hdmi:CARD=HDMI,DEV=0", "HDMI", true),
                row("surround21:CARD=X", "Surround 2.1", false),
                row("hw:CARD=Generic,DEV=0", "Built-in Audio", false),
            ]
        );
    }

    #[test]
    fn filters_of_an_empty_list_are_empty() {
        assert!(filter_inputs(Vec::new()).is_empty());
        assert!(filter_outputs(Vec::new()).is_empty());
    }

    #[test]
    fn matching_is_case_insensitive() {
        assert!(!is_usable_input("card-1", "HDMI:CARD=X"));
        assert!(!is_usable_input("card-1", "Null"));
        assert!(!is_usable_input("card-1", "SURROUND21:CARD=X"));
        assert!(!is_usable_input(
            "card-1",
            "ALSA_OUTPUT.PCI-0000_00_1F.3.ANALOG-STEREO.MONITOR"
        ));
        assert!(!is_usable_output("Null", "Built-in Audio"));
        assert!(!is_usable_output("card-1", "JACK"));
        assert!(!is_usable_output("card-1", "LavRate:CARD=x"));
    }

    #[test]
    fn either_side_failing_drops_the_row() {
        // A clean label cannot rescue a virtual id...
        assert!(!is_usable_input("null", "Built-in Audio Analog Stereo"));
        assert!(!is_usable_output("oss", "Built-in Audio Analog Stereo"));
        // ...and a clean id cannot rescue a virtual label.
        assert!(!is_usable_input("alsa_input.hw", "upmix"));
        assert!(!is_usable_output("hw:CARD=X", "vdownmix:CARD=X"));
        // Clean on both sides is kept.
        assert!(is_usable_input(
            "hw:CARD=X,DEV=0",
            "Built-in Audio Analog Stereo"
        ));
    }
}
