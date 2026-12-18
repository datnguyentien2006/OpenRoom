//! The native file picker and the "show in folder" action.
//!
//! Both are OS chores, not app state: the picker blocks its caller in the
//! platform's own modal loop (so it runs on the UI thread, the only thread that
//! may own a window), and the reveal hands a path to the file manager.
//!
//! On Windows the picker is `GetOpenFileNameW` - the classic comdlg32 dialog,
//! no COM apartment, no shell item array - and the reveal is
//! `explorer /select,<path>`. Elsewhere the picker has no backend yet
//! ([`pick_file`] answers `None`, so the Attach control simply does nothing)
//! and the reveal opens the containing directory with `xdg-open`.

use std::io;
use std::path::{Path, PathBuf};

use crate::i18n::Lang;
#[cfg(any(windows, test))]
use crate::i18n::{self, K};

/// The file-name patterns offered beside the localised "documents" filter.
#[cfg(any(windows, test))]
const DOCUMENT_PATTERNS: &str = "*.txt;*.md;*.pdf;*.doc;*.docx";

/// The dialog's filter string: NUL-terminated label/pattern pairs closed by an
/// empty string ([`DOCUMENT_PATTERNS`] is the second pattern). The labels are
/// the app's own sentences in `lang`, so the bilingual product never shows an
/// English-only picker. Pure and tested off Windows too - hence the
/// `windows, test` gate: only the Windows picker and the tests read it.
#[cfg(any(windows, test))]
fn filter_string(lang: Lang) -> String {
    format!(
        "{}\0*.*\0{}\0{}\0",
        i18n::t(lang, K::FilePickerAll),
        i18n::t(lang, K::FilePickerDocs),
        DOCUMENT_PATTERNS,
    )
}

/// Ask the user for one existing file, or `None` when they cancel.
///
/// Blocks until the dialog closes: on Windows the modal runs its own message
/// loop, so the app's event loop is stopped for the duration, exactly like any
/// other native modal. `lang` is the app's language for the filter labels.
#[cfg(windows)]
pub fn pick_file(lang: Lang) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
        OPENFILENAMEW,
    };

    /// One file name, in UTF-16 units, with room for the terminating NUL.
    const NAME_CAPACITY: usize = 260;

    // The filter is a sequence of NUL-terminated label/pattern pairs closed by
    // the empty string `filter_string` ends with, so it must outlive the
    // dialog's borrow of it.
    let filter: Vec<u16> = filter_string(lang).encode_utf16().chain([0]).collect();
    let mut buffer = vec![0u16; NAME_CAPACITY];

    let mut ofn: OPENFILENAMEW = {
        // SAFETY: `OPENFILENAMEW` is a plain C struct of integers and pointers;
        // all-zero is its documented "unset" state, and every field read by
        // comdlg32 is either set below or zero ("none").
        unsafe { std::mem::zeroed() }
    };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buffer.as_mut_ptr();
    ofn.nMaxFile = buffer.len() as u32;
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_EXPLORER | OFN_NOCHANGEDIR;

    // SAFETY: `ofn` is a fully initialised OPENFILENAMEW whose pointers name
    // live locals (`filter`, `buffer`) for the whole call; comdlg32 fills
    // `buffer` up to `nMaxFile` UTF-16 units and writes nothing else through
    // the structure. Returns zero on cancel or error.
    let accepted = unsafe { GetOpenFileNameW(&mut ofn) };
    if accepted == 0 {
        return None;
    }
    let len = buffer.iter().position(|unit| *unit == 0)?;
    let name = OsString::from_wide(&buffer[..len]);
    if name.is_empty() {
        None
    } else {
        Some(PathBuf::from(name))
    }
}

/// Ask the user for one existing file, or `None` when they cancel.
///
/// No platform picker is wired on this target yet: the answer is always
/// `None`, so the caller's Attach control is a no-op rather than a wrong
/// dialog. `lang` is accepted for the same call shape as the Windows picker.
#[cfg(not(windows))]
pub fn pick_file(_lang: Lang) -> Option<PathBuf> {
    None
}

/// Show `path` selected in the OS file manager.
///
/// Windows hands Explorer the *selection* argument (`/select,<path>`): the file
/// is never executed, whatever its extension - the whole reason this goes
/// through the file manager and not through `Command::new(path)`.
pub fn reveal_in_folder(path: &Path) -> io::Result<()> {
    let (program, argument) = reveal_command(path);
    std::process::Command::new(program)
        .arg(argument)
        .spawn()
        .map(|_child| ())
}

/// The file-manager command that reveals `path`: Explorer with the selection
/// argument on Windows (`/select,<path>` - a reveal, never a run), `xdg-open`
/// on the containing directory elsewhere. Pure, so the argument shape is
/// testable without starting a file manager.
fn reveal_command(path: &Path) -> (&'static str, String) {
    #[cfg(windows)]
    {
        ("explorer", format!("/select,{}", path.display()))
    }
    #[cfg(not(windows))]
    {
        (
            "xdg-open",
            path.parent().unwrap_or(path).display().to_string(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn a_files_picker_with_no_backend_answers_none() {
        // The stub is the contract on targets without a picker: no dialog,
        // no path, and the caller's control simply does nothing.
        assert_eq!(pick_file(Lang::Vi), None);
    }

    #[test]
    fn the_files_picker_filter_is_localised_and_nul_terminated() {
        // The Win32 filter format: label NUL pattern NUL ... NUL NUL (the
        // picker appends the last NUL). Both languages carry their own
        // labels, and the document patterns ride the second pair.
        for lang in [Lang::Vi, Lang::En] {
            let filter = filter_string(lang);
            assert!(filter.ends_with('\0'), "{lang:?}: no terminating NUL");
            let units: Vec<&str> = filter.split('\0').collect();
            assert_eq!(units[0], i18n::t(lang, K::FilePickerAll), "{lang:?}");
            assert_eq!(units[1], "*.*", "{lang:?}");
            assert_eq!(units[2], i18n::t(lang, K::FilePickerDocs), "{lang:?}");
            assert_eq!(units[3], DOCUMENT_PATTERNS, "{lang:?}");
            // The picker appends the final NUL: what is left is the empty tail.
            assert_eq!(units[4], "", "{lang:?}: not terminated");
        }
        // The two languages really differ (the labels are translated).
        assert_ne!(filter_string(Lang::Vi), filter_string(Lang::En));
    }

    #[test]
    fn revealing_selects_the_path_instead_of_running_it() {
        // The reveal must never run the target itself: the command names the
        // file manager and passes the path as an argument to it. Checked here,
        // pure, so no file manager is actually started by the test.
        let path = Path::new("C:/downloads/report.pdf");
        let (program, argument) = reveal_command(path);
        #[cfg(windows)]
        {
            assert_eq!(program, "explorer");
            assert!(
                argument.starts_with("/select,") && argument.contains("report.pdf"),
                "Explorer was not asked to select the file: {argument}"
            );
        }
        #[cfg(not(windows))]
        {
            assert_eq!(program, "xdg-open");
            assert_eq!(argument, "C:/downloads");
        }
    }
}
