//! Stamp the commit this harness was built from into the binary itself.
//!
//! `scripts/soak.ps1` may be told to skip the build (`-NoBuild`), and an
//! assumption nobody checks is how a receipt comes to describe a binary that is
//! not the tree it quotes. So the binary carries the answer: `s6-load --version`
//! prints this string, and the runner compares it against `git rev-parse HEAD`
//! (and now fails when it does not match). `OPENROOM_GIT_SHA` overrides the lookup so
//! a hermetic or non-repo build can state its identity.

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=OPENROOM_GIT_SHA");
    println!("cargo:rerun-if-changed=build.rs");

    let sha = std::env::var("OPENROOM_GIT_SHA")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(git_head)
        .unwrap_or_else(|| "unknown".to_string());

    println!("cargo:rustc-env=OPENROOM_GIT_SHA={sha}");
}

/// `git rev-parse HEAD` in this crate's directory. None when git is absent, the
/// tree is not a repository, or the revision cannot be read — an unversioned
/// build is `unknown`, not a build failure.
fn git_head() -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if sha.is_empty() { None } else { Some(sha) }
}
