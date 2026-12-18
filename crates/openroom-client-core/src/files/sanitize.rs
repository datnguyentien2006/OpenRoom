//! File-name sanitising and the small path helpers a download needs.
//!
//! A file's name is chosen by the sender, so nothing in it is trusted.
//! [`sanitize_filename`] reduces any string to one basename component:
//! separators and drive prefixes are gone, `..` cannot survive, Windows
//! device names are defused, control characters and characters NTFS
//! refuses are removed, and the result fits the wire's
//! [`MAX_FILENAME_BYTES`] cap with its extension kept. Nothing here touches
//! the network or the clock; only [`resolve_non_colliding_path`] asks the
//! filesystem anything, and only whether a name is taken.

use std::io;
use std::path::{Path, PathBuf};

use super::MAX_FILENAME_BYTES;

/// Names Windows reserves for devices, matched case-insensitively against
/// the stem before the first `.`.
const RESERVED_STEMS: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Extensions that run code (or open a shell) when double-clicked, so a UI
/// can warn before the user opens one. Matched case-insensitively.
const DANGEROUS_EXTENSIONS: [&str; 25] = [
    "exe", "bat", "cmd", "ps1", "msi", "msp", "scr", "vbs", "vbe", "js", "jse", "wsf", "wsh",
    "com", "pif", "lnk", "hta", "dll", "cpl", "reg", "jar", "sh", "dmg", "pkg", "appimage",
];

/// Highest `name (n).ext` suffix [`resolve_non_colliding_path`] tries.
const MAX_COLLISION_SUFFIX: u32 = 999;

/// Reduce `raw` to a single safe basename.
///
/// In order: keep the text after the last `/` or `\`; drop a leading drive
/// prefix (`C:`); remove `..`; remove NUL, control characters and the
/// Windows-forbidden `< > : " / \ | ? *`; trim whitespace and trailing
/// dots; prefix `_` to a reserved device name; truncate to
/// [`MAX_FILENAME_BYTES`] bytes on a UTF-8 boundary with the extension
/// kept; fall back to `unnamed_file` when nothing is left.
pub fn sanitize_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let base = strip_drive_prefix(base).replace("..", "");
    let mut cleaned = String::with_capacity(base.len());
    for ch in base.chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            continue;
        }
        cleaned.push(ch);
    }
    let mut name = cleaned
        .trim_start()
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
        .to_string();
    if is_reserved_stem(&name) {
        name.insert(0, '_');
    }
    let name = truncate_preserving_extension(&name, MAX_FILENAME_BYTES);
    if name.is_empty() {
        "unnamed_file".to_string()
    } else {
        name
    }
}

/// Whether `safe_name`'s extension is one that runs code when opened.
///
/// Case-insensitive; a name with no extension (or a bare leading dot) is
/// not dangerous. The input is expected to be an already-sanitised
/// basename.
pub fn is_dangerous_extension(safe_name: &str) -> bool {
    let Some((_, extension)) = safe_name.rsplit_once('.') else {
        return false;
    };
    DANGEROUS_EXTENSIONS
        .iter()
        .any(|dangerous| extension.eq_ignore_ascii_case(dangerous))
}

/// Pick a path under `dir` for `safe_name` that does not exist yet.
///
/// `report.pdf`, then `report (1).pdf`, `report (2).pdf`, ... up to
/// `report (999).pdf`; a name without an extension gets `notes (1)`.
/// Existence is checked with [`Path::try_exists`], so an I/O error other
/// than "not found" is propagated instead of being mistaken for a free
/// name. After 999 taken suffixes the search fails with
/// [`io::ErrorKind::AlreadyExists`] rather than overwriting anything.
pub fn resolve_non_colliding_path(dir: &Path, safe_name: &str) -> io::Result<PathBuf> {
    let candidate = dir.join(safe_name);
    if !candidate.try_exists()? {
        return Ok(candidate);
    }
    let path = Path::new(safe_name);
    let stem = path
        .file_stem()
        .map_or_else(String::new, |stem| stem.to_string_lossy().into_owned());
    let extension = path
        .extension()
        .filter(|extension| !extension.is_empty())
        .map(|extension| extension.to_string_lossy().into_owned());
    for suffix in 1..=MAX_COLLISION_SUFFIX {
        let name = match &extension {
            Some(extension) => format!("{stem} ({suffix}).{extension}"),
            None => format!("{stem} ({suffix})"),
        };
        let candidate = dir.join(name);
        if !candidate.try_exists()? {
            return Ok(candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "no free name for `{safe_name}` in `{}` after {MAX_COLLISION_SUFFIX} suffixes",
            dir.display()
        ),
    ))
}

/// Render a byte count with binary units: `512 B`, `1.5 KiB`, `8.0 MiB`.
///
/// Values below 1 KiB are shown in whole bytes; larger ones with one
/// decimal, carrying into the next unit when rounding would print
/// `1024.0`.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1023.95 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let unit_name = UNITS[unit];
    format!("{value:.1} {unit_name}")
}

/// The text after a leading `X:` drive prefix, if there is one.
fn strip_drive_prefix(name: &str) -> &str {
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(drive), Some(':')) if drive.is_ascii_alphabetic() => chars.as_str(),
        _ => name,
    }
}

/// Whether `name`'s stem (before the first `.`) is a reserved device
/// name.
fn is_reserved_stem(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    RESERVED_STEMS
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

/// The longest prefix of `s` that fits `max_bytes` without splitting a
/// character.
fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Truncate `name` to `max_bytes`, keeping the extension when one fits.
fn truncate_preserving_extension(name: &str, max_bytes: usize) -> String {
    if name.len() <= max_bytes {
        return name.to_string();
    }
    if let Some(dot) = name.rfind('.') {
        let (stem, extension) = name.split_at(dot);
        if !stem.is_empty() && extension.len() < max_bytes {
            let stem = truncate_utf8(stem, max_bytes - extension.len()).trim_end();
            if !stem.is_empty() {
                return format!("{stem}{extension}");
            }
        }
    }
    truncate_utf8(name, max_bytes)
        .trim_end_matches(['.', ' '])
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

    /// A unique directory under the system temp dir, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let serial = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "openroom-files-{tag}-{}-{serial}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn sanitize_gauntlet_paths_become_safe_basenames() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(
            sanitize_filename("C:\\Windows\\System32\\cmd.exe"),
            "cmd.exe"
        );
        assert_eq!(sanitize_filename("\\\\server\\share\\a.txt"), "a.txt");
        assert_eq!(sanitize_filename("C:relative.txt"), "relative.txt");
        for raw in [
            "../../etc/passwd",
            "C:\\Windows\\System32\\cmd.exe",
            "\\\\server\\share\\a.txt",
            "..\\..\\..\\boot.ini",
            "a<b>c:d\"e|f?g*.txt",
        ] {
            let name = sanitize_filename(raw);
            assert!(!name.is_empty(), "{raw:?}");
            assert!(name.len() <= MAX_FILENAME_BYTES, "{raw:?} -> {name:?}");
            assert!(
                !name.chars().any(|c| c.is_control()
                    || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')),
                "{raw:?} -> {name:?}"
            );
            assert!(
                !name.ends_with('.') && !name.ends_with(' '),
                "{raw:?} -> {name:?}"
            );
        }
    }

    #[test]
    fn sanitize_reserved_device_names_get_an_underscore() {
        assert_eq!(sanitize_filename("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_filename("nul"), "_nul");
        assert_eq!(sanitize_filename("LPT9.pdf"), "_LPT9.pdf");
        assert_eq!(sanitize_filename("Com1.tar.gz"), "_Com1.tar.gz");
        // Only the stem before the first dot is a device name.
        assert_eq!(sanitize_filename("console.txt"), "console.txt");
        assert_eq!(sanitize_filename("COM0.txt"), "COM0.txt");
    }

    #[test]
    fn sanitize_strips_junk_and_trims_edges() {
        assert_eq!(sanitize_filename("evil.exe...   "), "evil.exe");
        assert_eq!(sanitize_filename("a\u{0}b\u{1}c\u{7f}.txt"), "abc.txt");
        assert_eq!(sanitize_filename("re<po>rt:\"|?*.pdf"), "report.pdf");
        assert_eq!(sanitize_filename("   "), "unnamed_file");
        assert_eq!(sanitize_filename(".."), "unnamed_file");
        assert_eq!(sanitize_filename("///"), "unnamed_file");
        assert_eq!(sanitize_filename("C:"), "unnamed_file");
    }

    #[test]
    fn sanitize_truncates_utf8_to_the_byte_cap_with_extension() {
        let stem = "báo cáo họp nhóm ".repeat(30);
        let raw = format!("{stem}.pdf");
        assert!(raw.len() > 200);
        let name = sanitize_filename(&raw);
        assert!(name.len() <= MAX_FILENAME_BYTES);
        assert!(name.len() > 100);
        assert!(name.ends_with(".pdf"));
        assert!(name.starts_with("báo"));
        assert!(!name.contains('\u{FFFD}'));
        // Two-byte characters: the cap itself lands on a boundary.
        let no_extension = sanitize_filename(&"é".repeat(200));
        assert_eq!(no_extension.len(), MAX_FILENAME_BYTES);
    }

    #[test]
    fn dangerous_extensions_are_flagged_case_insensitively() {
        for name in [
            "a.exe",
            "A.EXE",
            "setup.PS1",
            "x.bat",
            "y.lnk",
            "z.cmd",
            "w.vbs",
            "m.msi",
        ] {
            assert!(is_dangerous_extension(name), "{name}");
        }
        for name in [
            "a.pdf",
            "a.png",
            "a.rs",
            "a.zip",
            "a.txt",
            "a.docx",
            "noextension",
            "archive.tar.gz",
            ".bashrc",
        ] {
            assert!(!is_dangerous_extension(name), "{name}");
        }
    }

    #[test]
    fn resolve_non_colliding_path_never_overwrites() {
        let dir = TempDir::new("collision");
        fs::write(dir.path().join("report.pdf"), b"one").expect("write");
        let first = resolve_non_colliding_path(dir.path(), "report.pdf").expect("first");
        assert_eq!(first, dir.path().join("report (1).pdf"));
        fs::write(&first, b"two").expect("write");
        let second = resolve_non_colliding_path(dir.path(), "report.pdf").expect("second");
        assert_eq!(second, dir.path().join("report (2).pdf"));
        assert_eq!(
            fs::read(dir.path().join("report.pdf")).expect("read"),
            b"one".to_vec()
        );
        assert_eq!(fs::read(&first).expect("read"), b"two".to_vec());
        // No extension: the suffix goes at the end.
        fs::write(dir.path().join("notes"), b"x").expect("write");
        assert_eq!(
            resolve_non_colliding_path(dir.path(), "notes").expect("notes"),
            dir.path().join("notes (1)")
        );
    }

    #[test]
    fn human_size_uses_binary_units() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1024), "1.0 KiB");
        assert_eq!(human_size(1536), "1.5 KiB");
        assert_eq!(human_size(8 * 1024 * 1024), "8.0 MiB");
        // Rounds up across the unit boundary instead of printing `1024.0`.
        assert_eq!(human_size(1024 * 1024 - 1), "1.0 MiB");
    }
}
