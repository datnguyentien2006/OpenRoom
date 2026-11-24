//! Stamp the commit the binary was built from into the binary itself.
//!
//! The gate builds what it tests, and the binary has to be able to prove it:
//! `zoomd --version` prints this string, and a receipt that quotes a soak or an
//! e2e run can compare it against `git rev-parse HEAD` instead of trusting that
//! the file on disk is current. `ZR_GIT_SHA` overrides the lookup so a hermetic
//! or non-repo build can state its identity (and so the override path itself is
//! testable).

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=ZR_GIT_SHA");
    println!("cargo:rerun-if-changed=build.rs");

    let sha = std::env::var("ZR_GIT_SHA")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(git_head)
        .unwrap_or_else(|| "unknown".to_string());

    println!("cargo:rustc-env=ZR_GIT_SHA={sha}");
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
