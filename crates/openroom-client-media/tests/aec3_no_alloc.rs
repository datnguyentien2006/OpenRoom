//! The AEC3 canceller's zero-per-frame-allocation claim, measured.
//!
//! The send path calls [`Aec3Canceller::process`] on the media thread, where an
//! allocation can block the audio callback. sonora's own `tests/no_allocation.rs`
//! proves its steady-state processing is allocation-free; this checks the same
//! property for **our wrapper** — the four fixed `[f32; 480]` scratch buffers and
//! the 480-sample chunking in `src/aec3.rs`.
//!
//! The allocator counts `alloc` and `realloc` on the current thread only (frees
//! are not counted), so a parallel test cannot interfere and a lazily-initialised
//! buffer before the armed window is not a failure. Construction and a 1 s warm
//! up run with counting off; the following 4 s must allocate nothing.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use openroom_client_media::aec::EchoCanceller;
use openroom_client_media::aec3::Aec3Canceller;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

fn count() {
    if COUNTING.with(Cell::get) {
        ALLOCATIONS.with(|a| a.set(a.get() + 1));
    }
}

struct CountingAllocator;

// SAFETY: forwards every call unchanged to the system allocator and only counts
// calls. Same contract as sonora's own test allocator.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        // SAFETY: same contract as the caller's.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Deterministic noise in `[-amplitude, amplitude]` (xorshift64).
fn noise(n: usize, mut x: u64, amplitude: f32) -> Vec<f32> {
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let v = (x >> 40) as f32 / (1u64 << 23) as f32 - 1.0;
            v * amplitude
        })
        .collect()
}

#[test]
fn aec3_process_does_not_allocate_in_steady_state() {
    const FRAME: usize = 960; // 20 ms at 48 kHz
    const DELAY: usize = 2_880; // 60 ms
    const WARMUP: usize = 50; // 1 s
    const COUNT: usize = 200; // 4 s of counted processing
    const TOTAL: usize = WARMUP + COUNT;

    let n = TOTAL * FRAME;
    let far = noise(n, 0x1234_5678_9abc_def1, 0.3);
    let mic_noise = noise(n, 0x0bad_c0de_1234_5678, 0.001);
    let mut mic = vec![0.0f32; n];
    for t in 0..n {
        let echo = if t >= DELAY {
            0.5 * far[t - DELAY]
        } else {
            0.0
        };
        mic[t] = echo + mic_noise[t];
    }

    let mut c = Aec3Canceller::new(DELAY);

    // Warm up with counting off: AEC3's lazy initialisation is allowed to
    // allocate here, as sonora's own test allows.
    for f in 0..WARMUP {
        let i = f * FRAME;
        c.process(&mut mic[i..i + FRAME], &far[i..i + FRAME]);
    }

    ALLOCATIONS.with(|a| a.set(0));
    COUNTING.with(|c| c.set(true));
    for f in WARMUP..TOTAL {
        let i = f * FRAME;
        c.process(&mut mic[i..i + FRAME], &far[i..i + FRAME]);
    }
    COUNTING.with(|c| c.set(false));

    let allocations = ALLOCATIONS.with(Cell::get);
    assert_eq!(
        allocations, 0,
        "steady-state AEC3 processing allocated {allocations} times over {COUNT} frames"
    );
    // Keep the processed output observable so nothing above is optimised away.
    assert!(mic[TOTAL * FRAME - 1].is_finite());
}
