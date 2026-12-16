//! Hard-KPI gate probes for the desktop binary (W2-L14).
//!
//! These tests are part of the bin-only `openroom-desktop` test binary because
//! `gpu::msaa` and the `screens` gallery helpers are not reachable from an
//! integration test. Every probe early-returns unless `OPENROOM_KPI=1` (the gate
//! runner sets it), so the normal workspace test steps stay no-ops and do not
//! double-run these as timing/counting probes. When the gate is enabled, a
//! failed assertion panics before the metric line is printed, so a missing
//! `KPI_METRIC` line is a gate failure rather than a silent pass.
//!
//! Metric ids and units match `docs/perf/kpi-thresholds.json`: all three
//! probes here are `bool1` gates with threshold `1`. The pagination probes
//! re-pin the W2-L13 invariants as gate metrics; the unit tests in
//! `screens::tests` remain the broader matrix.

use crate::screens::{
    gallery_clamped_page, gallery_page_size, gallery_page_window, gallery_total_pages,
};

/// Whether the KPI gate runner asked for these probes. Read-only: no test
/// sets the variable (edition 2024 makes `set_var` require the caller to
/// uphold aliasing rules), the runner does.
fn kpi_enabled() -> bool {
    std::env::var("OPENROOM_KPI").ok().as_deref() == Some("1")
}

/// Emit one gate metric line, exactly one `println!` per probe so the runner
/// captures the whole line per test.
fn emit_bool1(id: &str) {
    println!("KPI_METRIC {{\"id\":\"{id}\",\"value\":1,\"unit\":\"bool1\"}}");
}

#[test]
fn desktop_msaa_default_off() {
    if !kpi_enabled() {
        return;
    }
    // gpu.rs:78: `pub fn msaa(env: Option<&str>) -> bool` returns true only for
    // a trimmed, case-insensitive `4` / `1` / `on` / `true`. The default is
    // therefore `false` (no MSAAx4 sampling) for `None` and for blank values,
    // which is the FIX-L8 settings-path default this gate pins. The spellings
    // below mirror `gpu::tests::msaa_is_off_unless_explicitly_enabled`
    // (gpu.rs:128) instead of inventing a separate truth table.
    assert!(
        !crate::gpu::msaa(None),
        "gpu::msaa(None) selected 4x sampling by default"
    );
    assert!(
        !crate::gpu::msaa(Some("")),
        "a blank OPENROOM_MSAA selected 4x sampling"
    );
    assert!(
        !crate::gpu::msaa(Some("   ")),
        "a whitespace OPENROOM_MSAA selected 4x sampling"
    );
    // Opt-out / non-opt-in spellings: anything but an explicit opt-in leaves
    // MSAA off.
    assert!(!crate::gpu::msaa(Some("0")), "OPENROOM_MSAA=0 enabled MSAA");
    assert!(!crate::gpu::msaa(Some("2")), "OPENROOM_MSAA=2 enabled MSAA");
    assert!(
        !crate::gpu::msaa(Some("off")),
        "OPENROOM_MSAA=off enabled MSAA"
    );
    // The explicit opt-ins still select MSAAx4, so the `false` results above
    // are the pinned default-off semantics and not a stubbed-off function.
    assert!(
        crate::gpu::msaa(Some("4")),
        "OPENROOM_MSAA=4 did not enable MSAAx4"
    );
    assert!(
        crate::gpu::msaa(Some("1")),
        "OPENROOM_MSAA=1 did not enable MSAAx4"
    );
    assert!(
        crate::gpu::msaa(Some("on")),
        "OPENROOM_MSAA=on did not enable MSAAx4"
    );
    assert!(
        crate::gpu::msaa(Some("true")),
        "OPENROOM_MSAA=true did not enable MSAAx4"
    );
    assert!(
        crate::gpu::msaa(Some(" 4 ")),
        "a padded OPENROOM_MSAA=4 did not enable MSAAx4"
    );
    emit_bool1("desktop_msaa_default_off");
}

#[test]
fn desktop_pagination_le9_single_page() {
    if !kpi_enabled() {
        return;
    }
    // screens/mod.rs:622 `gallery_total_pages(total, size)` is always at
    // least 1; at the default page size of 9, rooms of 0..=9 cameras stay on
    // that single page. screens/mod.rs:605 `gallery_page_size(None)` is the
    // default 9 (DEFAULT_GALLERY_PAGE_SIZE, screens/mod.rs:599).
    for total in 0..=9usize {
        assert_eq!(
            gallery_total_pages(total, 9),
            1,
            "total={total} at page size 9 was not a single page"
        );
    }
    assert_eq!(gallery_page_size(None), 9);
    // screens/mod.rs:637 `gallery_page_window(page, size, total)`: page 5 of a
    // single-page room clamps back onto page 0 rather than past its end.
    assert_eq!(gallery_clamped_page(5, 9, 9), 0);
    assert_eq!(gallery_page_window(0, 9, 9), (0, 9));
    assert_eq!(gallery_page_window(5, 9, 9), (0, 9));
    emit_bool1("desktop_pagination_le9_single_page");
}

#[test]
fn desktop_pagination_25_pages() {
    if !kpi_enabled() {
        return;
    }
    // W2-L13 invariants re-pinned as a gate metric (the broader matrix stays
    // in `screens::tests::gallery_pages_and_windows_clamp_to_the_last_page`):
    // 25 cameras at page size 9 are 3 pages, the last window is (18, 25), and
    // a stored page past the end clamps onto that last page.
    assert_eq!(gallery_total_pages(25, 9), 3);
    assert_eq!(gallery_clamped_page(9, 9, 25), 2);
    assert_eq!(gallery_page_window(2, 9, 25), (18, 25));
    assert_eq!(gallery_page_window(9, 9, 25), (18, 25));
    emit_bool1("desktop_pagination_25_pages");
}
