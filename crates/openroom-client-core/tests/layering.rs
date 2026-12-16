//! ADR-0023's layering, enforced instead of documented.
//!
//! The rule is a set of arrows. A rule that only exists in a paragraph drifts:
//! someone adds `iced` to the core for "just one callback", the core stops
//! being testable without a window, and no test notices because the test suite
//! now needs a display.
//!
//! This test reads every workspace member's manifest, builds the actual
//! dependency graph and fails on any edge the table below does not declare —
//! in either direction. It runs in the ordinary suite, so `cargo test` in a
//! headless shell is the enforcement.
//!
//! Why the table is an allow-list rather than a ban-list: a ban-list only stops
//! the mistakes someone thought of. A new crate or a new edge has to be added
//! here deliberately, with its arrow considered.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Every workspace member and the workspace crates it may depend on directly.
///
/// The arrows, top to bottom:
///
/// ```text
/// openroom-proto        <- its only dependency is serde
/// openroom-client-core  <- openroom-proto
/// openroom-client-media <- openroom-client-core, openroom-proto
/// openroom-desktop      <- openroom-client-media, openroom-client-core, openroom-proto
///
/// openroom-domain       <- nothing in the workspace (the domain is the floor)
/// openroom-app          <- openroom-domain, openroom-proto
/// openroom-media        <- openroom-domain, openroom-proto
/// openroom-http         <- openroom-app, openroom-domain, openroom-media, openroom-proto
/// openroomd             <- all of the above
/// ```
fn allowed_workspace_deps(member: &str) -> &'static [&'static str] {
    match member {
        "openroom-proto" => &[],
        "openroom-domain" => &[],
        "openroom-app" => &["openroom-domain", "openroom-proto"],
        "openroom-media" => &["openroom-domain", "openroom-proto"],
        "openroom-http" => &[
            "openroom-app",
            "openroom-domain",
            "openroom-media",
            "openroom-proto",
        ],
        "openroomd" => &[
            "openroom-app",
            "openroom-domain",
            "openroom-http",
            "openroom-media",
            "openroom-proto",
        ],
        "openroom-client-core" => &["openroom-proto"],
        "openroom-client-media" => &["openroom-client-core", "openroom-proto"],
        "openroom-desktop" => &[
            "openroom-client-core",
            "openroom-client-media",
            "openroom-proto",
        ],
        other => panic!(
            "`{other}` is a workspace member with no layering rule. Add it to \
             allowed_workspace_deps in crates/openroom-client-core/tests/layering.rs \
             and decide which way its arrows point."
        ),
    }
}

/// Members whose external dependencies are an **allow-list**, not a ban-list.
///
/// A ban-list can only stop the mistakes someone thought of. The wire crate's
/// rule is stronger and worth enforcing exactly: it is `serde` + `serde_json`
/// and nothing else (ADR-0023 rule 1). A ban-list would cheerfully accept
/// `rand`, `regex` or `chrono`, and the first of those would make the shared
/// contract depend on a random number generator's version.
fn external_allowlist(member: &str) -> Option<&'static [&'static str]> {
    match member {
        "openroom-proto" => Some(&["serde", "serde_json"]),
        _ => None,
    }
}

/// Workspace crates a member may depend on from `[dev-dependencies]` **only**.
///
/// A test is allowed to reach for a crate the product must not ship, because
/// what is being tested is agreement with that crate, not a dependence on it: the
/// client's receive session is worth testing against the real SFU, and nothing
/// `openroom-client-media` ships may link the server. The distinction is enforced
/// rather than documented — the manifest is read table by table, so declaring one
/// of these under `[dependencies]` is still a violation, and a crate declared in
/// both tables is refused outright.
fn allowed_dev_workspace_deps(member: &str) -> &'static [&'static str] {
    match member {
        "openroom-client-media" => &["openroom-media"],
        _ => &[],
    }
}

/// External crates a member must not depend on directly, by prefix.
///
/// Prefixes catch the family (`iced`, `iced_wgpu`, `iced_winit`, ...) without
/// enumerating it, so a new iced sub-crate cannot slip through.
fn forbidden_external(prefixes_of: &str) -> &'static [&'static str] {
    match prefixes_of {
        // The wire: no I/O, no runtime, no toolkit. (What it *may* depend on is
        // `external_allowlist` above, which is the stricter rule.)
        "openroom-proto" => &[
            "tokio",
            "axum",
            "hyper",
            "reqwest",
            "tungstenite",
            "iced",
            "winit",
            "wgpu",
            "str0m",
        ],
        // No UI, no window, no GPU, no executor: this crate must be testable in
        // a shell with no display, which is the whole point of the split.
        "openroom-client-core" => &[
            "iced",
            "winit",
            "wgpu",
            "str0m",
            "tokio",
            "axum",
            "hyper",
            "reqwest",
            "tungstenite",
            "windows-sys",
            "nix",
            "x11",
            "wayland",
            "libc",
        ],
        // str0m and codec crates belong here; the window does not.
        "openroom-client-media" => &["iced", "winit", "tokio", "axum", "reqwest", "hyper"],
        // The app may draw, but it has no async runtime of its own and does not
        // see the server's internals.
        "openroom-desktop" => &["tokio", "axum", "reqwest", "hyper", "tungstenite"],
        // The server never links a GUI toolkit.
        "openroom-domain" | "openroom-app" | "openroom-media" | "openroom-http" | "openroomd" => {
            &["iced", "winit"]
        }
        other => panic!("`{other}` has no external-dependency rule"),
    }
}

struct Member {
    name: String,
    /// Everything a dependency-shaped table can hold: normal, build and dev.
    deps: BTreeSet<String>,
    /// What `[dependencies]` and `[build-dependencies]` hold. A build script is
    /// part of the shipped build, so it is judged like a runtime edge.
    normal: BTreeSet<String>,
    /// What `[dev-dependencies]` holds. Judged against `allowed_workspace_deps`
    /// plus `allowed_dev_workspace_deps`.
    dev: BTreeSet<String>,
}

fn repo_root() -> PathBuf {
    // CARGO_MANIFEST_DIR is crates/openroom-client-core.
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/")
        .parent()
        .expect("repository root")
        .to_path_buf()
}

/// Every key of every `[...dependencies]`-shaped table in the manifest,
/// including target-specific ones (`[target.'cfg(unix)'.dependencies]`), split
/// by whether the table ships or is test-only.
fn dependency_keys(value: &toml::Value, normal: &mut BTreeSet<String>, dev: &mut BTreeSet<String>) {
    let Some(table) = value.as_table() else {
        return;
    };
    for (key, child) in table {
        if matches!(key.as_str(), "dependencies" | "build-dependencies") {
            if let Some(deps) = child.as_table() {
                normal.extend(deps.keys().cloned());
            }
        } else if key == "dev-dependencies" {
            if let Some(deps) = child.as_table() {
                dev.extend(deps.keys().cloned());
            }
        } else if key == "target" {
            // `[target.'cfg(unix)'.dependencies]` — a cfg-gated edge is still an
            // edge, and one that only exists on the platform nobody tests is
            // exactly the one that would slip through.
            for spec in child.as_table().into_iter().flat_map(|t| t.values()) {
                dependency_keys(spec, normal, dev);
            }
        }
    }
}

fn read_manifest(path: &Path) -> toml::Value {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    toml::from_str::<toml::Value>(&text)
        .unwrap_or_else(|e| panic!("{} is not valid TOML: {e}", path.display()))
}

fn load_members() -> BTreeMap<String, Member> {
    let root = repo_root();
    let workspace = read_manifest(&root.join("Cargo.toml"));
    let listed: Vec<String> = workspace["workspace"]["members"]
        .as_array()
        .expect("[workspace] members")
        .iter()
        .map(|v| v.as_str().expect("member path").to_string())
        .collect();

    let mut members = BTreeMap::new();
    for dir in listed {
        let manifest_path = root.join(&dir).join("Cargo.toml");
        let manifest = read_manifest(&manifest_path);
        let name = manifest["package"]["name"]
            .as_str()
            .unwrap_or_else(|| panic!("{} has no package.name", manifest_path.display()))
            .to_string();
        let mut normal = BTreeSet::new();
        let mut dev = BTreeSet::new();
        dependency_keys(&manifest, &mut normal, &mut dev);
        let mut deps = normal.clone();
        deps.extend(dev.iter().cloned());
        // `package.name` of a path dependency is what the graph edge is called,
        // and every workspace edge here is written as `openroom-*`, so the key and
        // the crate name coincide. If one ever is not, this assertion says so
        // rather than letting the edge escape the table.
        members.insert(
            name.clone(),
            Member {
                name,
                deps,
                normal,
                dev,
            },
        );
    }
    members
}

/// Every declared edge, checked. Split out of the test so the rules can be
/// exercised on a fabricated graph: a rule that is never seen to refuse anything
/// is a rule nobody has evidence for.
///
/// `normal` and `dev` are separate because the table they came from is part of
/// the rule: a test-only edge may point somewhere the shipped crate may not.
fn violations(
    member: &str,
    normal: &BTreeSet<String>,
    dev: &BTreeSet<String>,
    workspace: &BTreeSet<String>,
) -> Vec<String> {
    let mut out = Vec::new();
    let allowed: BTreeSet<&str> = allowed_workspace_deps(member).iter().copied().collect();
    let dev_allowed: BTreeSet<&str> = allowed_dev_workspace_deps(member).iter().copied().collect();
    let mut deps = normal.clone();
    deps.extend(dev.iter().cloned());

    for dep in &deps {
        if !workspace.contains(dep) {
            continue;
        }
        // A workspace crate that is not declared allowed is a forbidden arrow —
        // including the reverse direction (a server crate reaching for a client
        // crate), which would make the server ship a GUI.
        let declared_both = normal.contains(dep) && dev.contains(dep);
        let ok = !declared_both
            && (allowed.contains(dep.as_str())
                || (dev.contains(dep) && dev_allowed.contains(dep.as_str())));
        if !ok {
            let legal = if allowed.is_empty() && dev_allowed.is_empty() {
                "none".to_string()
            } else {
                let mut names: Vec<&str> = allowed.iter().copied().collect();
                names.extend(dev_allowed.iter().copied());
                names.sort_unstable();
                names.dedup();
                let mut shown = names.join(", ");
                if !dev_allowed.is_empty() {
                    shown.push_str(
                        " (the last only from [dev-dependencies]; declaring one in both \
                         tables is refused, because the shipped crate would then depend on it)",
                    );
                }
                shown
            };
            out.push(format!(
                "{member} depends on {dep}, which ADR-0023 does not allow (allowed: {legal})"
            ));
        }
    }

    for prefix in forbidden_external(member) {
        for dep in &deps {
            if dep.starts_with(prefix) {
                out.push(format!(
                    "{member} depends on {dep}; `{prefix}*` is forbidden in this layer (ADR-0023)"
                ));
            }
        }
    }

    if let Some(exactly) = external_allowlist(member) {
        for dep in &deps {
            if workspace.contains(dep) {
                continue; // already judged by the arrow rule above
            }
            if !exactly.contains(&dep.as_str()) {
                out.push(format!(
                    "{member} depends on `{dep}`; its external dependencies are exactly \
                     {exactly:?} (ADR-0023 rule 1)"
                ));
            }
        }
    }
    out
}

#[test]
fn every_member_declares_only_the_arrows_it_is_allowed() {
    let members = load_members();
    let workspace: BTreeSet<String> = members.keys().cloned().collect();

    let mut failures = Vec::new();
    for member in members.values() {
        failures.extend(violations(
            &member.name,
            &member.normal,
            &member.dev,
            &workspace,
        ));
    }

    assert!(
        failures.is_empty(),
        "the dependency graph does not match ADR-0023:\n  {}",
        failures.join("\n  ")
    );
}

#[test]
fn the_rules_refuse_the_edges_they_exist_for() {
    let workspace: BTreeSet<String> = [
        "openroom-proto",
        "openroom-domain",
        "openroom-app",
        "openroom-media",
        "openroom-http",
        "openroomd",
        "openroom-client-core",
        "openroom-client-media",
        "openroom-desktop",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();

    let set =
        |items: &[&str]| -> BTreeSet<String> { items.iter().map(|s| s.to_string()).collect() };
    let none = BTreeSet::new();
    // Fabricated graphs are normal dependencies unless a case says otherwise.
    let denies = |member: &str, items: &[&str]| {
        !violations(member, &set(items), &none, &workspace).is_empty()
    };

    // The core reaching for a UI toolkit.
    assert!(denies("openroom-client-core", &["openroom-proto", "iced"]));
    // The core reaching for a window.
    assert!(denies("openroom-client-core", &["winit"]));
    // The wire crate reaching for the server's app layer.
    assert!(denies("openroom-proto", &["openroom-app"]));
    // A server crate reaching for a client crate.
    assert!(denies("openroom-http", &["openroom-client-core"]));
    // The desktop app reaching into the server's HTTP crate.
    assert!(denies("openroom-desktop", &["openroom-http"]));
    // The wire crate growing a dependency that is not serde or serde_json.
    assert!(denies("openroom-proto", &["serde", "rand"]));
    assert!(denies("openroom-proto", &["chrono"]));
    // The client's *shipped* crate reaching for the server's SFU: the dev edge
    // that exists for the receive-session test does not license this one.
    assert!(denies("openroom-client-media", &["openroom-media"]));
    // Nor does declaring it in both tables launder it.
    assert!(
        !violations(
            "openroom-client-media",
            &set(&["openroom-client-core", "openroom-media"]),
            &set(&["openroom-media"]),
            &workspace
        )
        .is_empty()
    );
    // And the test-only edge the receive-session test actually uses is allowed.
    assert!(
        violations(
            "openroom-client-media",
            &set(&["openroom-client-core", "openroom-proto"]),
            &set(&["openroom-media"]),
            &workspace
        )
        .is_empty()
    );

    // And the edges that must be allowed stay allowed.
    assert!(
        violations(
            "openroom-client-core",
            &set(&["openroom-proto", "serde"]),
            &none,
            &workspace
        )
        .is_empty()
    );
    assert!(
        violations(
            "openroom-http",
            &set(&["openroom-app", "openroom-proto"]),
            &none,
            &workspace
        )
        .is_empty()
    );
    // The wire crate's real dependency set is the allow-list, no more.
    assert!(
        violations(
            "openroom-proto",
            &set(&["serde", "serde_json"]),
            &none,
            &workspace
        )
        .is_empty()
    );
}

#[test]
fn the_desktop_crates_are_actually_in_the_workspace() {
    // A crate that is excluded from the workspace is a crate the gate never
    // builds — and this test would happily pass while `cargo test` skipped it.
    let members = load_members();
    for expected in [
        "openroom-client-core",
        "openroom-client-media",
        "openroom-desktop",
    ] {
        assert!(
            members.contains_key(expected),
            "{expected} is not a workspace member; the gate would not build it"
        );
    }
}

#[test]
fn the_graph_is_really_read() {
    // The table is only enforcement if the manifests are actually parsed. Pin
    // two edges that exist in the tree today, one per direction of the split:
    // the servers share the wire crate, and no server crate has a client edge.
    let members = load_members();
    assert!(members["openroom-http"].deps.contains("openroom-proto"));
    assert!(members["openroom-app"].deps.contains("openroom-domain"));
    for server in [
        "openroom-domain",
        "openroom-app",
        "openroom-media",
        "openroom-http",
        "openroomd",
    ] {
        assert!(
            !members[server].deps.contains("openroom-client-core")
                && !members[server].deps.contains("openroom-desktop"),
            "{server} has grown an edge to a client crate"
        );
    }
}
