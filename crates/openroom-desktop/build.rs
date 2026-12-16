//! Stamp the commit the binary was built from into the binary itself.
//!
//! `openroom-desktop --version` prints this string, and the gate's `binary-sha`
//! step compares it with `git rev-parse HEAD` for *both* release binaries the
//! browser and native tiers boot: a warm target dir can hold a `openroom-desktop`
//! from an older commit, and "the native gate passed" must describe the code
//! that was committed, not whatever was last built there. `OPENROOM_GIT_SHA`
//! overrides the lookup so a hermetic or non-repo build can state its identity
//! (and so the override path itself is testable).
//!
//! The stamp used to go stale on a warm `target/`: the script watched only the
//! `OPENROOM_GIT_SHA` environment variable and `build.rs`, so a new commit left the
//! script un-run and the old SHA baked into the binary. It now also watches the
//! files a commit writes — `.git/HEAD`, the symbolic ref it points at
//! (`refs/heads/...`, resolved through `git rev-parse --git-path` so worktrees
//! and a `commondir` are handled) and `packed-refs`, the only file that changes
//! for a branch whose ref is packed. Cargo treats a watched file that does not
//! exist yet as changing when it appears, so watching `packed-refs` is safe on a
//! repo that has not packed. On a host with no git, or a non-repo build, nothing
//! extra is emitted and the stamp stays `unknown`, not a build failure.

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=OPENROOM_GIT_SHA");
    println!("cargo:rerun-if-changed=build.rs");

    // Re-run when a commit moves the repository, not only when the variable or
    // this script changes. Each watch is best-effort: a git-less build emits
    // none of them and keeps the `unknown` stamp.
    for path in git_watch_paths() {
        println!("cargo:rerun-if-changed={path}");
    }

    let sha = std::env::var("OPENROOM_GIT_SHA")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(git_head)
        .unwrap_or_else(|| "unknown".to_string());

    println!("cargo:rustc-env=OPENROOM_GIT_SHA={sha}");
}

/// The repository files a commit writes, resolved through git so a worktree and
/// its `commondir` are handled: `.git/HEAD`, the symbolic ref HEAD points at
/// when it is a branch, and `packed-refs`. Empty when git is absent or the tree
/// is not a repository — the caller then emits no extra watch.
fn git_watch_paths() -> Vec<String> {
    let mut paths = Vec::new();
    if let Some(head) = git_path("HEAD") {
        paths.push(head);
    }
    if let Some(git_ref) = git_output(&["symbolic-ref", "-q", "HEAD"])
        && let Some(resolved) = git_path(&git_ref)
    {
        paths.push(resolved);
    }
    if let Some(packed) = git_path("packed-refs") {
        paths.push(packed);
    }
    paths
}

/// `git rev-parse --git-path <name>` in this crate's directory: the real on-disk
/// path of `HEAD`, `packed-refs`, or a ref under `refs/`. None when git is
/// absent, the tree is not a repository, or the query fails.
fn git_path(name: &str) -> Option<String> {
    git_output(&["rev-parse", "--git-path", name])
}

/// Run `git <args>` in this crate's directory and return its trimmed stdout. None
/// on any failure — a missing git, a non-repo tree, or a non-zero exit — so every
/// caller degrades to "emit nothing" rather than failing the build.
fn git_output(args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() { None } else { Some(text) }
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
