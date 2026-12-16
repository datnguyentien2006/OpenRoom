//! Persisted user settings: the settings file, its load/save, and the pure
//! precedence helpers the UI and the media startup resolve through.
//!
//! The file holds the choices the settings UI writes — the picked mic,
//! speaker and camera (`null` means "follow the OS default", the
//! [`DeviceSelection::Default`] instruction), the RNNoise and AEC3 toggles,
//! and the hardware-video policy — so a choice survives a restart instead of
//! living only in the session. It is one JSON object, written manually
//! through `serde_json::Value`: `serde`'s derive is not a direct dependency
//! of this crate and this module adds none. A missing, corrupt or
//! wrong-version file loads as [`UserSettings::default`] (one `tracing`
//! warning for every failure except a simply-absent file), and a save is
//! atomic: write a sibling `settings.json.tmp.<pid>`, then rename it over
//! the target, so a crash mid-write cannot leave a half-written file.
//!
//! Precedence, per key, is **environment > file > shipped default**,
//! resolved once at load/join. This module stores the *file* values and
//! owns only the hardware-policy half of that resolution
//! ([`resolve_hw_choice`], [`hw_env_override_active`]); the AEC/NS keys keep
//! resolving through `media`'s existing pure `aec_choice`/`suppressor_for`,
//! so the store never re-parses `OPENROOM_AEC`/`OPENROOM_NS` itself. An env override
//! therefore re-wins on the next launch over whatever the UI persisted,
//! which the UI badges via [`hw_env_override_active`] (and its peers in
//! `media`) instead of silently ignoring the toggle.
//!
//! [`DeviceSelection::Default`]: openroom_client_media::device_select::DeviceSelection::Default

#![allow(dead_code)] // consumed by the settings UI (Track B); exercised by the unit tests below until it lands

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use openroom_client_media::device_select::{DeviceId, DeviceSelection};
use openroom_client_media::hw_codec::{HwPolicy, parse_hw_policy};

/// The hardware-encode choice the settings UI offers: the persisted,
/// three-way spelling of [`HwPolicy`]. `Hardware` is `HardwareOnly` (the
/// hardware encoder or an error, never a silent software encode) and
/// `Software` is `SoftwareOnly`; `Auto` is the shipped default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HwEncodeChoice {
    /// Try hardware, fall back to software on any failure (the default).
    #[default]
    Auto,
    /// Hardware only: a hardware encoder or an error.
    Hardware,
    /// Software only: never try the hardware path.
    Software,
}

impl HwEncodeChoice {
    /// Stable code for [`HwPolicyAtomic`]: `Auto`.
    pub const AUTO: u8 = 0;
    /// Stable code for [`HwPolicyAtomic`]: `Hardware`.
    pub const HARDWARE: u8 = 1;
    /// Stable code for [`HwPolicyAtomic`]: `Software`.
    pub const SOFTWARE: u8 = 2;

    /// The [`HwPolicy`] this choice names.
    pub fn to_policy(self) -> HwPolicy {
        match self {
            Self::Auto => HwPolicy::Auto,
            Self::Hardware => HwPolicy::HardwareOnly,
            Self::Software => HwPolicy::SoftwareOnly,
        }
    }

    /// The choice naming `policy` (the inverse of [`Self::to_policy`]).
    pub fn from_policy(policy: HwPolicy) -> Self {
        match policy {
            HwPolicy::Auto => Self::Auto,
            HwPolicy::HardwareOnly => Self::Hardware,
            HwPolicy::SoftwareOnly => Self::Software,
        }
    }

    /// The stable [`HwPolicyAtomic`] code for this choice.
    pub fn code(self) -> u8 {
        match self {
            Self::Auto => Self::AUTO,
            Self::Hardware => Self::HARDWARE,
            Self::Software => Self::SOFTWARE,
        }
    }

    /// The choice for a [`HwPolicyAtomic`] code; an unknown code is `Auto`,
    /// the shipped default, never a forced mode.
    pub fn from_code(code: u8) -> Self {
        match code {
            Self::HARDWARE => Self::Hardware,
            Self::SOFTWARE => Self::Software,
            _ => Self::Auto,
        }
    }

    /// The persisted spelling in `settings.json` (`"auto"` / `"hardware"` /
    /// `"software"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Hardware => "hardware",
            Self::Software => "software",
        }
    }
}

/// Parse a persisted `hw_video_policy` value. The canonical spellings
/// [`HwEncodeChoice::as_str`] writes are accepted, plus the `OPENROOM_HW_VIDEO`
/// hardware/software aliases (`hw`/`force`, `sw`); anything else is `None`
/// so the caller falls back to the shipped `Auto` for that field alone.
fn hw_choice_from_file_str(raw: &str) -> Option<HwEncodeChoice> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" => Some(HwEncodeChoice::Auto),
        "hardware" | "hw" | "force" => Some(HwEncodeChoice::Hardware),
        "software" | "sw" => Some(HwEncodeChoice::Software),
        _ => None,
    }
}

/// The shared hardware-policy cell the UI writes and an encoder factory
/// reads: `Arc<AtomicU8>` over [`HwEncodeChoice::code`], so a flip is one
/// relaxed store with no lock and no allocation on the media side.
pub type HwPolicyAtomic = Arc<AtomicU8>;

/// A fresh [`HwPolicyAtomic`] holding `choice`.
pub fn hw_policy_atomic(choice: HwEncodeChoice) -> HwPolicyAtomic {
    Arc::new(AtomicU8::new(choice.code()))
}

/// The choice currently held in `atomic` (an unknown code reads as `Auto`).
pub fn choice_from_atomic(atomic: &AtomicU8) -> HwEncodeChoice {
    HwEncodeChoice::from_code(atomic.load(Ordering::Relaxed))
}

/// Whether an env value counts as *set* for precedence purposes: present
/// and not all-whitespace. Blank is unset, so `OPENROOM_HW_VIDEO=` in a launch
/// script cannot shadow the file with `Auto`.
pub fn env_nonempty(value: Option<&str>) -> bool {
    matches!(value, Some(value) if !value.trim().is_empty())
}

/// Resolve the effective hardware-encode choice at startup:
/// `OPENROOM_HW_VIDEO` (when set and non-blank) over the file value, mirroring
/// the per-key env > file > default precedence. The env half goes through
/// [`parse_hw_policy`], so a present-but-unrecognised value — a typo, or
/// `1` — resolves to `Auto` and *wins over the file*: that is the pinned
/// behaviour, matching how the env var alone has always behaved.
pub fn resolve_hw_choice(env: Option<&str>, file: HwEncodeChoice) -> HwEncodeChoice {
    if env_nonempty(env) {
        HwEncodeChoice::from_policy(parse_hw_policy(env))
    } else {
        file
    }
}

/// Whether `OPENROOM_HW_VIDEO` is set (non-blank) right now, i.e. whether the
/// env half of [`resolve_hw_choice`] would override the persisted choice.
/// The settings UI uses this to badge the hardware row "set by env".
pub fn hw_env_override_active() -> bool {
    env_nonempty(std::env::var("OPENROOM_HW_VIDEO").ok().as_deref())
}

/// The persisted choices. `None` device ids mean "follow the OS default"
/// ([`DeviceSelection::Default`], re-resolved on every open); `Some` is the
/// backend's stable device id string, handed straight back to the backend
/// that produced it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserSettings {
    /// On-disk schema version. Only `1` is understood; any other version
    /// loads as the whole-file defaults (see [`load`]).
    pub version: u32,
    /// The picked camera's device id, or `None` for the OS default.
    pub camera: Option<String>,
    /// The picked microphone's device id, or `None` for the OS default.
    pub microphone: Option<String>,
    /// The picked speaker's device id, or `None` for the OS default.
    pub speaker: Option<String>,
    /// Whether RNNoise noise suppression runs (the file half of `OPENROOM_NS`).
    pub rnnoise_enabled: bool,
    /// Whether AEC3 echo cancellation runs (the file half of `OPENROOM_AEC`).
    pub aec3_enabled: bool,
    /// The persisted hardware-encode choice (see [`resolve_hw_choice`]).
    pub hw_video_policy: HwEncodeChoice,
}

impl Default for UserSettings {
    /// The shipped defaults: schema `1`, every device following the OS
    /// default, RNNoise and AEC3 on, hardware policy `Auto`.
    fn default() -> Self {
        Self {
            version: 1,
            camera: None,
            microphone: None,
            speaker: None,
            rnnoise_enabled: true,
            aec3_enabled: true,
            hw_video_policy: HwEncodeChoice::Auto,
        }
    }
}

/// The [`DeviceSelection`] for one persisted id: `Some` ([`DeviceId::new`]
/// over the stored string) is [`DeviceSelection::Specific`], `None` is
/// [`DeviceSelection::Default`].
fn selection_from(id: &Option<String>) -> DeviceSelection {
    match id {
        Some(id) => DeviceSelection::Specific(DeviceId::new(id.clone())),
        None => DeviceSelection::Default,
    }
}

/// The persisted id for one [`DeviceSelection`]: [`DeviceSelection::id`]
/// for a specific device, `None` for the OS default.
fn id_from_selection(selection: &DeviceSelection) -> Option<String> {
    selection.id().map(str::to_string)
}

impl UserSettings {
    /// The persisted camera pick as a [`DeviceSelection`].
    pub fn camera_selection(&self) -> DeviceSelection {
        selection_from(&self.camera)
    }

    /// The persisted microphone pick as a [`DeviceSelection`].
    pub fn microphone_selection(&self) -> DeviceSelection {
        selection_from(&self.microphone)
    }

    /// The persisted speaker pick as a [`DeviceSelection`].
    pub fn speaker_selection(&self) -> DeviceSelection {
        selection_from(&self.speaker)
    }

    /// Record a camera pick: a specific device's id, or `None` (the OS
    /// default) for [`DeviceSelection::Default`].
    pub fn set_camera(&mut self, selection: &DeviceSelection) {
        self.camera = id_from_selection(selection);
    }

    /// Record a microphone pick (see [`Self::set_camera`]).
    pub fn set_microphone(&mut self, selection: &DeviceSelection) {
        self.microphone = id_from_selection(selection);
    }

    /// Record a speaker pick (see [`Self::set_camera`]).
    pub fn set_speaker(&mut self, selection: &DeviceSelection) {
        self.speaker = id_from_selection(selection);
    }

    /// This settings object as a JSON object: device ids as strings or
    /// `null`, the rest as their JSON scalars. Written by hand (no `serde`
    /// derive in this crate); [`load`] reads exactly this shape back.
    pub fn to_value(&self) -> serde_json::Value {
        fn device_value(id: &Option<String>) -> serde_json::Value {
            match id {
                Some(id) => serde_json::Value::String(id.clone()),
                None => serde_json::Value::Null,
            }
        }
        let mut map = serde_json::Map::new();
        map.insert(
            "version".to_string(),
            serde_json::Value::Number(u64::from(self.version).into()),
        );
        map.insert("camera".to_string(), device_value(&self.camera));
        map.insert("microphone".to_string(), device_value(&self.microphone));
        map.insert("speaker".to_string(), device_value(&self.speaker));
        map.insert(
            "rnnoise_enabled".to_string(),
            serde_json::Value::Bool(self.rnnoise_enabled),
        );
        map.insert(
            "aec3_enabled".to_string(),
            serde_json::Value::Bool(self.aec3_enabled),
        );
        map.insert(
            "hw_video_policy".to_string(),
            serde_json::Value::String(self.hw_video_policy.as_str().to_string()),
        );
        serde_json::Value::Object(map)
    }
}

/// The persisted id for `key`: a non-empty string is the pick; missing,
/// `null`, empty or wrong-typed falls back to `None` (the OS default) for
/// that field alone.
fn device_field(map: &serde_json::Map<String, serde_json::Value>, key: &str) -> Option<String> {
    match map.get(key) {
        Some(serde_json::Value::String(id)) if !id.is_empty() => Some(id.clone()),
        _ => None,
    }
}

/// The persisted bool for `key`, or `default` when missing or wrong-typed.
fn bool_field(map: &serde_json::Map<String, serde_json::Value>, key: &str, default: bool) -> bool {
    map.get(key)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(default)
}

/// Read the settings object `map` with per-field fallbacks: a missing or
/// wrong-typed field defaults individually (see [`device_field`]), unknown
/// keys are ignored, and an unrecognised `hw_video_policy` is the shipped
/// `Auto`. The caller has already established `version == 1`.
fn from_object(map: &serde_json::Map<String, serde_json::Value>) -> UserSettings {
    let defaults = UserSettings::default();
    UserSettings {
        version: 1,
        camera: device_field(map, "camera"),
        microphone: device_field(map, "microphone"),
        speaker: device_field(map, "speaker"),
        rnnoise_enabled: bool_field(map, "rnnoise_enabled", defaults.rnnoise_enabled),
        aec3_enabled: bool_field(map, "aec3_enabled", defaults.aec3_enabled),
        hw_video_policy: map
            .get("hw_video_policy")
            .and_then(serde_json::Value::as_str)
            .and_then(hw_choice_from_file_str)
            .unwrap_or_default(),
    }
}

/// The settings file's path: `OPENROOM_SETTINGS_PATH` when set and non-blank
/// (used verbatim), else `%APPDATA%\openroom\settings.json` on Windows,
/// `$XDG_CONFIG_HOME/openroom/settings.json` then
/// `$HOME/.config/openroom/settings.json` on Linux, else
/// `temp_dir()/openroom/settings.json` — the same override-then-platform
/// shape as `logging::log_dir`.
pub fn resolve_settings_path() -> PathBuf {
    if let Ok(value) = std::env::var("OPENROOM_SETTINGS_PATH")
        && env_nonempty(Some(&value))
    {
        return PathBuf::from(value);
    }
    #[cfg(windows)]
    if let Some(dir) = std::env::var_os("APPDATA")
        && !dir.is_empty()
    {
        return PathBuf::from(dir).join("openroom").join("settings.json");
    }
    #[cfg(target_os = "linux")]
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME")
        && !dir.is_empty()
    {
        return PathBuf::from(dir).join("openroom").join("settings.json");
    }
    #[cfg(target_os = "linux")]
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join(".config")
            .join("openroom")
            .join("settings.json");
    }
    std::env::temp_dir().join("openroom").join("settings.json")
}

/// Load the settings at `path`. A missing file is a fresh install: the
/// defaults, silently. A read or parse failure, a non-object document, or
/// a `version` other than `1` (missing or wrong-typed included) is the
/// defaults plus exactly one `tracing` warning — the file is the user's
/// data, so one bad save must never wedge or panic the launch. Within a
/// version-1 object each field falls back individually (see
/// [`from_object`]) and unknown keys are ignored.
pub fn load(path: &Path) -> UserSettings {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return UserSettings::default();
        }
        Err(error) => {
            tracing::warn!(path = %path.display(), error = %error, "settings unreadable; using defaults");
            return UserSettings::default();
        }
    };
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(path = %path.display(), error = %error, "settings corrupt; using defaults");
            return UserSettings::default();
        }
    };
    let Some(map) = value.as_object() else {
        tracing::warn!(path = %path.display(), "settings is not an object; using defaults");
        return UserSettings::default();
    };
    if map.get("version").and_then(serde_json::Value::as_u64) != Some(1) {
        tracing::warn!(path = %path.display(), "settings version unsupported; using defaults");
        return UserSettings::default();
    }
    from_object(map)
}

/// Save `settings` to `path` atomically: create the parent directory,
/// write `settings.json.tmp.<pid>` beside the target, flush (and
/// `sync_all`, best-effort), then rename over the target — removing the
/// target first only if the rename refuses because it exists (the Windows
/// case). A failed save leaves the previous file and reports an `io`
/// error; it never panics.
pub fn save(path: &Path, settings: &UserSettings) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    if !parent.as_os_str().is_empty() {
        fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(&settings.to_value())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("settings.json");
    let tmp_path = parent.join(format!("{file_name}.tmp.{}", std::process::id()));
    // Single-exit: every failure path below removes the tmp sibling, so a
    // failed write/flush/rename can never orphan `settings.json.tmp.<pid>`
    // next to the intact previous file.
    let result: io::Result<()> = (|| {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(text.as_bytes())?;
        file.flush()?;
        let _ = file.sync_all();
        drop(file);
        match fs::rename(&tmp_path, path) {
            Ok(()) => Ok(()),
            Err(error) => {
                if path.exists() {
                    // Rename-over-existing refused (Windows): remove the
                    // target and retry once.
                    fs::remove_file(path)?;
                    fs::rename(&tmp_path, path).map_err(|_| error)
                } else {
                    Err(error)
                }
            }
        }
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    /// A fresh per-test directory under the OS temp dir (no new dev-deps):
    /// pid + a process-local counter + a nanosecond stamp make parallel
    /// tests collision-free without touching the environment.
    fn test_dir(label: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let counter = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "openroom-settings-test-{label}-{}-{counter}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create per-test temp dir");
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = fs::remove_dir_all(dir);
    }

    fn write_file(dir: &Path, text: &str) -> PathBuf {
        let path = dir.join("settings.json");
        fs::write(&path, text).expect("write fixture settings");
        path
    }

    #[test]
    fn round_trip_preserves_specific_ids_and_choices() {
        let dir = test_dir("round-trip");
        let path = dir.join("settings.json");
        let settings = UserSettings {
            camera: Some(r"\\?\usb#vid_046d&pid_0825#{e5323777}&global".to_string()),
            microphone: Some("alsa:hw:0,0".to_string()),
            speaker: None,
            rnnoise_enabled: false,
            aec3_enabled: true,
            hw_video_policy: HwEncodeChoice::Hardware,
            ..UserSettings::default()
        };
        save(&path, &settings).expect("save must succeed");
        let written = fs::read_to_string(&path).expect("read back the written settings");
        assert!(
            written.contains("\"hw_video_policy\": \"hardware\""),
            "the persisted hw policy must be the canonical spelling:\n{written}"
        );
        assert_eq!(load(&path), settings, "save/load must round-trip exactly");
        cleanup(&dir);
    }

    #[test]
    fn missing_file_loads_defaults_silently() {
        let dir = test_dir("missing");
        let missing = dir.join("no-such-settings.json");
        assert_eq!(load(&missing), UserSettings::default());
        cleanup(&dir);
    }

    #[test]
    fn corrupt_json_loads_defaults_without_panicking() {
        let dir = test_dir("corrupt");
        let path = write_file(&dir, "{ this is not json");
        assert_eq!(load(&path), UserSettings::default());
        cleanup(&dir);
    }

    #[test]
    fn non_object_json_loads_defaults() {
        let dir = test_dir("non-object");
        let path = write_file(&dir, "[1, 2, 3]");
        assert_eq!(load(&path), UserSettings::default());
        cleanup(&dir);
    }

    #[test]
    fn version_mismatch_loads_whole_file_defaults() {
        let dir = test_dir("version");
        let path = write_file(
            &dir,
            r#"{"version": 2, "camera": "cam-1", "rnnoise_enabled": false}"#,
        );
        assert_eq!(
            load(&path),
            UserSettings::default(),
            "an unknown schema version must not half-apply stale fields"
        );
        cleanup(&dir);
    }

    #[test]
    fn unknown_keys_are_ignored() {
        let dir = test_dir("unknown-keys");
        let path = write_file(
            &dir,
            r#"{"version": 1, "camera": "cam-1", "future_key": {"nested": [1, 2]}}"#,
        );
        let got = load(&path);
        assert_eq!(got.camera.as_deref(), Some("cam-1"));
        assert_eq!(got.microphone, None);
        assert_eq!(got.speaker, None);
        assert!(got.rnnoise_enabled && got.aec3_enabled);
        assert_eq!(got.hw_video_policy, HwEncodeChoice::Auto);
        cleanup(&dir);
    }

    #[test]
    fn wrong_typed_fields_fall_back_per_field() {
        let dir = test_dir("wrong-types");
        let path = write_file(
            &dir,
            r#"{
                "version": 1,
                "camera": 123,
                "microphone": "mic-1",
                "speaker": null,
                "rnnoise_enabled": "yes",
                "aec3_enabled": false,
                "hw_video_policy": 42
            }"#,
        );
        let got = load(&path);
        assert_eq!(
            got.camera, None,
            "a numeric camera id defaults to the OS default"
        );
        assert_eq!(
            got.microphone.as_deref(),
            Some("mic-1"),
            "a good neighbour field must survive"
        );
        assert_eq!(got.speaker, None);
        assert!(got.rnnoise_enabled, "a string bool defaults to on");
        assert!(!got.aec3_enabled, "a well-typed false must survive");
        assert_eq!(
            got.hw_video_policy,
            HwEncodeChoice::Auto,
            "a numeric hw policy defaults to Auto"
        );
        cleanup(&dir);
    }

    #[test]
    fn overwrite_save_leaves_no_tmp_sibling() {
        let dir = test_dir("atomic-overwrite");
        let path = dir.join("settings.json");
        let first = UserSettings {
            microphone: Some("mic-first".to_string()),
            ..UserSettings::default()
        };
        let second = UserSettings {
            microphone: Some("mic-second".to_string()),
            rnnoise_enabled: false,
            ..UserSettings::default()
        };
        save(&path, &first).expect("first save must succeed");
        save(&path, &second).expect("overwrite save must succeed");
        assert_eq!(load(&path), second, "the second save must be the live file");
        let names: Vec<String> = fs::read_dir(&dir)
            .expect("list the settings dir")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().all(|name| !name.contains(".tmp.")),
            "no .tmp sibling may survive a save: {names:?}"
        );
        cleanup(&dir);
    }

    #[test]
    fn selections_convert_both_ways() {
        let mut settings = UserSettings::default();
        assert_eq!(settings.microphone_selection(), DeviceSelection::Default);
        settings.set_microphone(&DeviceSelection::Specific(DeviceId::new("mic-42")));
        assert_eq!(settings.microphone.as_deref(), Some("mic-42"));
        assert_eq!(
            settings.microphone_selection(),
            DeviceSelection::Specific(DeviceId::new("mic-42"))
        );
        settings.set_microphone(&DeviceSelection::Default);
        assert_eq!(settings.microphone, None);
        assert_eq!(settings.microphone_selection(), DeviceSelection::Default);
    }

    #[test]
    fn hw_choice_policy_and_atomic_mapping() {
        for (choice, policy, code) in [
            (HwEncodeChoice::Auto, HwPolicy::Auto, HwEncodeChoice::AUTO),
            (
                HwEncodeChoice::Hardware,
                HwPolicy::HardwareOnly,
                HwEncodeChoice::HARDWARE,
            ),
            (
                HwEncodeChoice::Software,
                HwPolicy::SoftwareOnly,
                HwEncodeChoice::SOFTWARE,
            ),
        ] {
            assert_eq!(choice.to_policy(), policy);
            assert_eq!(HwEncodeChoice::from_policy(policy), choice);
            assert_eq!(choice.code(), code);
            assert_eq!(HwEncodeChoice::from_code(code), choice);
            let atomic = hw_policy_atomic(choice);
            assert_eq!(choice_from_atomic(&atomic), choice);
            atomic.store(HwEncodeChoice::Auto.code(), Ordering::Relaxed);
            assert_eq!(choice_from_atomic(&atomic), HwEncodeChoice::Auto);
        }
        assert_eq!(
            HwEncodeChoice::from_code(99),
            HwEncodeChoice::Auto,
            "an unknown atomic code must read as the shipped default"
        );
    }

    #[test]
    fn resolve_hw_choice_env_wins_over_file() {
        use HwEncodeChoice::{Auto, Hardware, Software};
        // Env present and non-blank wins (the pinned garbage case included:
        // parse_hw_policy maps unknowns to Auto, and that Auto wins).
        assert_eq!(resolve_hw_choice(Some("0"), Hardware), Software);
        assert_eq!(resolve_hw_choice(Some("hw"), Software), Hardware);
        assert_eq!(resolve_hw_choice(Some("software"), Auto), Software);
        assert_eq!(
            resolve_hw_choice(Some("garbage"), Hardware),
            Auto,
            "present-but-unrecognised env parses Auto and still wins over the file"
        );
        // Env unset or blank: the file value stands.
        assert_eq!(resolve_hw_choice(None, Hardware), Hardware);
        assert_eq!(resolve_hw_choice(Some(""), Hardware), Hardware);
        assert_eq!(resolve_hw_choice(Some("   "), Software), Software);
        assert!(env_nonempty(Some(" hw ")));
        assert!(!env_nonempty(Some("  ")));
        assert!(!env_nonempty(None));
    }
}
