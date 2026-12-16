//! Choosing which microphone, speaker and camera a meeting uses, and what a
//! meeting does when the chosen one goes away.
//!
//! This module is pure: it holds no OS handle and calls nothing. The backends
//! enumerate the machine's real devices into [`DeviceInfo`]s and open one by its
//! [`DeviceId`]; the pick type and the picker's data model live here so they run
//! on any host and are tested without hardware (the gate is Linux, the product
//! is Windows). The fallback *policy* is applied where the device is opened —
//! `openroom-desktop`'s switch engine — which decides by whether the open succeeds,
//! not by a stale enumeration: a device can vanish between the picker's list and
//! the open, and only the open can tell.

use std::collections::HashMap;
use std::fmt;

/// A device's stable identifier, exactly as the OS reports it.
///
/// The id is opaque to this module: it is compared, stored, and handed back to
/// the backend that produced it, never parsed. Windows uses the Media Foundation
/// symbolic link for a camera and cpal's own device id for an audio endpoint;
/// Linux uses the `/dev/videoN` path or the ALSA/Pulse name. Two devices are the
/// same device iff their ids are equal.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct DeviceId(String);

impl DeviceId {
    /// Wrap a backend's own identifier string.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// The identifier string, for a backend that has to reconstruct its own
    /// handle or for a diagnostic line.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What the user picked for one device kind.
///
/// `Default` is not "the device the OS defaulted to at start-up": it is a live
/// instruction to follow the OS default, re-resolved on every open. That is what
/// lets a headset plugged in mid-meeting become the microphone with no click, the
/// same way the OS itself would pick it up.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum DeviceSelection {
    /// Follow the OS default, re-resolved on every open.
    #[default]
    Default,
    /// A specific device, by its stable id.
    Specific(DeviceId),
}

impl DeviceSelection {
    /// The specific id, or `None` for [`DeviceSelection::Default`].
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Default => None,
            Self::Specific(id) => Some(id.as_str()),
        }
    }

    /// Whether this follows the OS default.
    pub fn is_default(&self) -> bool {
        matches!(self, Self::Default)
    }
}

/// Which kind of device a picker section, a switch or a notice is about.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeviceKind {
    Mic,
    Speaker,
    Camera,
}

impl DeviceKind {
    /// A short lowercase key, for a log line or a test id.
    pub fn key(self) -> &'static str {
        match self {
            Self::Mic => "mic",
            Self::Speaker => "speaker",
            Self::Camera => "camera",
        }
    }
}

/// One selectable device, as the picker shows it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DeviceInfo {
    /// The stable id, passed straight back to the backend to open it.
    pub id: DeviceId,
    /// The human-readable name, already disambiguated if two devices shared a
    /// name (see [`sanitize_devices`]).
    pub label: String,
    /// Whether the OS currently reports this as the default for its kind.
    pub is_default: bool,
}

/// Everything the device picker can show, in one value.
///
/// "System Default" is not a stored entry: it is the [`DeviceSelection::Default`]
/// row the picker always draws first for each kind, re-resolved on every open.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct DeviceInventory {
    pub mics: Vec<DeviceInfo>,
    pub speakers: Vec<DeviceInfo>,
    pub cameras: Vec<DeviceInfo>,
}

/// Why a switch landed somewhere other than the device the user picked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FallbackReason {
    /// The device was present and is now gone (an unplug).
    Lost,
    /// The device is listed but could not be opened (held by another app, for
    /// instance).
    OpenFailed,
    /// The kind has no device left at all.
    NoDevices,
}

/// Turn a backend's raw `(id, label, is_default)` rows into a clean, deterministic
/// device list.
///
/// Rows with no id are dropped (a handle with nothing to reopen is not a device).
/// A blank label falls back to the id, so a device with no friendly name is still
/// selectable. Two devices that share a label are disambiguated by appending a
/// short, stable suffix drawn from each id, so a picker never shows two identical
/// rows. When several rows claim to be the default, the first keeps the flag so
/// the picker's default row is deterministic.
pub fn sanitize_devices(raw: Vec<(String, String, bool)>) -> Vec<DeviceInfo> {
    // Keep order (the backend's enumeration order is the user's), drop empty ids.
    let mut kept: Vec<(String, String, bool)> = raw
        .into_iter()
        .filter(|(id, _, _)| !id.trim().is_empty())
        .collect();
    // A blank friendly name is not a reason to hide a device: name it by its id
    // tail so it is still pickable and distinguishable.
    for (id, label, _) in &mut kept {
        if label.trim().is_empty() {
            *label = short_id(id);
        }
    }
    // Count labels so only the duplicates are disambiguated.
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (_, label, _) in &kept {
        *counts.entry(label.clone()).or_default() += 1;
    }
    // Enforce one default per list: only the first flagged row keeps the flag.
    let mut seen_default = false;
    let mut out = Vec::with_capacity(kept.len());
    for (id, label, is_default) in kept {
        let label = if counts.get(&label).copied().unwrap_or(0) > 1 {
            format!("{label} ({})", short_id(&id))
        } else {
            label
        };
        let is_default = is_default && !seen_default;
        seen_default |= is_default;
        out.push(DeviceInfo {
            id: DeviceId::new(id),
            label,
            is_default,
        });
    }
    out
}

/// A short, stable, human-plausible tag for an id: the last path-like segment's
/// alphanumerics, plus a digest of the *whole* id so two ids that share a tail
/// (two identical cameras whose Media Foundation path ends in `\global`) still
/// disambiguate distinctly.
fn short_id(id: &str) -> String {
    let tail = id
        .rsplit(['/', '\\', '.', ':', '{', '}'])
        .find(|s| !s.is_empty())
        .unwrap_or(id);
    let human: String = tail.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    let digest = id_digest(id);
    if human.is_empty() {
        digest
    } else {
        let head: String = human.chars().take(6).collect();
        format!("{head}-{digest}")
    }
}

/// FNV-1a over the whole id as six lowercase hex digits: stable across runs and
/// platforms, so a picker names and disambiguates the same device the same way.
fn id_digest(id: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:06x}", hash & 0x00ff_ffff)
}
#[cfg(test)]
mod tests {
    use super::*;

    fn raw(id: &str, label: &str, is_default: bool) -> (String, String, bool) {
        (id.to_string(), label.to_string(), is_default)
    }

    #[test]
    fn sanitize_drops_a_device_with_no_id() {
        let got = sanitize_devices(vec![raw("", "Ghost", false), raw("a", "Mic", false)]);
        assert_eq!(got.len(), 1, "a row with no id must not be a device");
        assert_eq!(got[0].id.as_str(), "a");
    }

    #[test]
    fn sanitize_names_a_device_whose_label_is_blank() {
        let got = sanitize_devices(vec![raw("/dev/video2", "   ", false)]);
        assert_eq!(got.len(), 1);
        assert!(
            !got[0].label.trim().is_empty(),
            "a blank label left an unnamed row"
        );
        assert!(
            got[0].label.contains("video2"),
            "the id tail must name it: {:?}",
            got[0].label
        );
    }

    #[test]
    fn sanitize_disambiguates_two_devices_with_one_name() {
        let got = sanitize_devices(vec![
            raw("alsa:hw:0,0", "USB Audio", false),
            raw("alsa:hw:1,0", "USB Audio", false),
        ]);
        assert_eq!(got.len(), 2);
        assert_ne!(
            got[0].label, got[1].label,
            "two identical rows reached the picker"
        );
        assert!(
            got[0].label.starts_with("USB Audio"),
            "the base name must remain"
        );
        assert!(got[1].label.starts_with("USB Audio"));
    }

    #[test]
    fn sanitize_keeps_only_the_first_default() {
        let got = sanitize_devices(vec![raw("a", "A", true), raw("b", "B", true)]);
        assert_eq!(got.iter().filter(|d| d.is_default).count(), 1);
        assert_eq!(got[0].id.as_str(), "a");
    }

    #[test]
    fn sanitize_disambiguates_two_cameras_that_share_a_tail() {
        // Two identical webcams: Media Foundation symbolic links that differ in
        // the instance path but both end in `\global`, so a tail-only tag would
        // collapse them to one name and break the picker's one-row guarantee.
        let got = sanitize_devices(vec![
            raw(
                r"\\?\usb#vid_046d&pid_0825&mi_00#7&307f4f4c&0&0000#{e5323777}&global",
                "USB Video Device",
                false,
            ),
            raw(
                r"\\?\usb#vid_046d&pid_0825&mi_00#6&2c1f2a3&0&0000#{e5323777}&global",
                "USB Video Device",
                false,
            ),
        ]);
        assert_eq!(got.len(), 2);
        assert_ne!(
            got[0].label, got[1].label,
            "two identical cameras reached the picker with one name"
        );
        assert!(got[0].label.starts_with("USB Video Device"));
        assert!(got[1].label.starts_with("USB Video Device"));
    }

    #[test]
    fn sanitize_is_deterministic_and_keeps_order() {
        let rows = vec![
            raw("a", "A", false),
            raw("b", "B", true),
            raw("c", "C", false),
        ];
        let a = sanitize_devices(rows.clone());
        let b = sanitize_devices(rows);
        assert_eq!(a, b, "the same rows must produce the same inventory");
        assert_eq!(
            a.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "b", "c"]
        );
    }
}
