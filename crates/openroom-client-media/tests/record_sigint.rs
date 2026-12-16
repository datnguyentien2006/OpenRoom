//! The recorder's SIGINT guard: the ordinary way a measurement ends is Ctrl-C,
//! and the taps must still be finalized so the claimed `tap.drops.txt` exists.
//!
//! Before the guard, `timeout`/Ctrl-C killed the process before the media
//! thread's tail called `Recorder::finish`, so the `.f32` taps were on disk but
//! their summary — the per-stage dropped/capped counts that make the tap's cost
//! checkable — was not. This runs the recorder in a child process, raises
//! SIGINT at it exactly as Ctrl-C does, and requires the file to be there.
//!
//! The child is the same test binary, told to take the child role by an env var;
//! the parent (the ordinary test run) spawns it and judges the exit code and the
//! files. Unix only: the guard is a signal handler on the unix path, and a
//! non-unix build keeps the old behaviour by design.
#![cfg(unix)]

use std::path::PathBuf;
use std::time::Duration;

#[test]
fn a_sigint_still_writes_the_drops_file() {
    // Child role: build a recorder, tap a little audio, then interrupt.
    if let Ok(dir) = std::env::var("OPENROOM_REC_SIGINT_CHILD") {
        let r =
            openroom_client_media::record::Recorder::create(PathBuf::from(dir), 8 * 1024 * 1024)
                .expect("recorder");
        openroom_client_media::record::install_exit_hook(r.clone());
        r.tap_send(&vec![0.01f32; 960], 48_000, 1);
        // Let the drainer thread write the block before the signal lands.
        std::thread::sleep(Duration::from_millis(250));
        unsafe extern "C" {
            fn raise(sig: i32) -> i32;
        }
        // SAFETY: `raise` with SIGINT (2) is the Ctrl-C this test is about.
        unsafe { raise(2) };
        // The guard's waiter thread finalizes and exits 130. Reaching here means
        // it did not: fail loudly on its own timer rather than hang.
        std::thread::sleep(Duration::from_secs(3));
        std::process::exit(97);
    }

    let dir = std::env::temp_dir().join(format!("zr-rec-sigint-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let exe = std::env::current_exe().expect("test binary path");
    let status = std::process::Command::new(exe)
        .args([
            "--exact",
            "a_sigint_still_writes_the_drops_file",
            "--nocapture",
        ])
        .env("OPENROOM_REC_SIGINT_CHILD", &dir)
        .status()
        .expect("spawn the child test process");

    // 130 = 128 + SIGINT, the guard's own exit. A signal death would report no
    // code at all and 97 means the guard never fired.
    assert_eq!(
        status.code(),
        Some(130),
        "the SIGINT guard must finalize and exit 130, not die on the signal"
    );
    let drops = dir.join("tap.drops.txt");
    assert!(drops.exists(), "tap.drops.txt must exist after a SIGINT");
    let text = std::fs::read_to_string(&drops).expect("read tap.drops.txt");
    assert!(
        text.contains("tap.send"),
        "the drops summary names the send stage:\n{text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
