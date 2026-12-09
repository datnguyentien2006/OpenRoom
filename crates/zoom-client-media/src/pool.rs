//! A bounded, thread-safe pool of frame plane buffers.
//!
//! Every video pipeline allocates its planes somewhere. At 30 fps a decode loop
//! that allocates three fresh `Vec`s per frame churns megabytes a second through
//! the allocator, and the allocator's own work shows up in the frame budget.
//! This pool recycles plane buffers: a buffer taken for a frame is returned when
//! the frame is dropped, and the next frame of the same size takes it back
//! instead of asking the heap.
//!
//! # Bounded on purpose
//!
//! A pool that grows without limit turns a slow consumer into an out-of-memory
//! kill: frames pile up waiting to be recycled and the pool holds every one. So
//! each size bucket keeps at most `cap` free buffers. A release into a full
//! bucket frees the buffer instead of storing it, and the next acquire of that
//! size misses and allocates. Memory is bounded by `cap * buckets`, not by the
//! backlog.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// The default number of free buffers kept per distinct plane size.
pub const DEFAULT_CAP_PER_SIZE: usize = 8;

#[derive(Debug, Default)]
struct Inner {
    /// Free buffers, keyed by the length they held when they were released.
    free: HashMap<usize, Vec<Vec<u8>>>,
    hits: u64,
    misses: u64,
    recycled: u64,
    dropped: u64,
    live: u64,
}

/// A snapshot of a pool's counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolStats {
    /// Acquires served from a free buffer instead of the heap.
    pub hits: u64,
    /// Acquires that had to allocate.
    pub misses: u64,
    /// Releases stored back into the pool.
    pub recycled: u64,
    /// Releases dropped because their bucket was full.
    pub dropped: u64,
    /// Buffers currently checked out (acquired and not yet released).
    pub live: u64,
}

/// A bounded pool of plane buffers, safe to share across the media and UI
/// threads.
pub struct FrameBufferPool {
    cap_per_size: usize,
    inner: Mutex<Inner>,
}

impl FrameBufferPool {
    /// A pool that keeps at most `cap_per_size` free buffers per plane size.
    /// A zero cap is treated as one so the pool still recycles.
    pub fn new(cap_per_size: usize) -> Self {
        Self {
            cap_per_size: cap_per_size.max(1),
            inner: Mutex::new(Inner::default()),
        }
    }

    /// The per-size cap this pool was built with.
    pub fn cap_per_size(&self) -> usize {
        self.cap_per_size
    }

    /// Take a buffer to be filled to `len` bytes.
    ///
    /// A recycled buffer comes back with its length cleared but its capacity
    /// kept, so a caller that `resize`s or `extend`s reuses the allocation. The
    /// caller must fill it to exactly `len` before releasing it, because the
    /// pool keys free buffers by the length they held at release.
    pub fn acquire(&self, len: usize) -> Vec<u8> {
        let mut inner = self.lock();
        inner.live += 1;
        if let Some(bucket) = inner.free.get_mut(&len)
            && let Some(mut buf) = bucket.pop()
        {
            debug_assert!(buf.capacity() >= len, "a pooled buffer cannot shrink");
            buf.clear();
            inner.hits += 1;
            return buf;
        }
        inner.misses += 1;
        Vec::with_capacity(len)
    }

    /// Return a buffer. It is kept for reuse while its size bucket is under the
    /// cap, and freed otherwise.
    pub fn release(&self, buf: Vec<u8>) {
        let len = buf.len();
        let mut inner = self.lock();
        inner.live = inner.live.saturating_sub(1);
        let bucket = inner.free.entry(len).or_default();
        if bucket.len() < self.cap_per_size {
            bucket.push(buf);
            inner.recycled += 1;
        } else {
            inner.dropped += 1;
        }
    }

    /// The counters, for a receipt or a test.
    pub fn stats(&self) -> PoolStats {
        let inner = self.lock();
        PoolStats {
            hits: inner.hits,
            misses: inner.misses,
            recycled: inner.recycled,
            dropped: inner.dropped,
            live: inner.live,
        }
    }

    /// How many free buffers of size `len` are parked. Test accessor.
    pub fn free_count(&self, len: usize) -> usize {
        self.lock().free.get(&len).map_or(0, Vec::len)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl std::fmt::Debug for FrameBufferPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let stats = self.stats();
        f.debug_struct("FrameBufferPool")
            .field("cap_per_size", &self.cap_per_size)
            .field("stats", &stats)
            .finish()
    }
}

/// The process-wide pool every `YuvFrame::pooled` uses.
///
/// One pool rather than one per pipeline: the plane sizes are the frame sizes,
/// which are shared across camera, screen and decode, so a single pool lets a
/// camera plane be reused by the next decoded frame of the same size. The cap is
/// `ZR_FRAME_POOL_CAP` when set, else [`DEFAULT_CAP_PER_SIZE`].
pub fn global() -> &'static Arc<FrameBufferPool> {
    static POOL: OnceLock<Arc<FrameBufferPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        let cap = std::env::var("ZR_FRAME_POOL_CAP")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .filter(|cap| *cap > 0)
            .unwrap_or(DEFAULT_CAP_PER_SIZE);
        Arc::new(FrameBufferPool::new(cap))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_released_buffer_is_reused_rather_than_reallocated() {
        let pool = FrameBufferPool::new(8);
        let len = 1024;

        let mut first = pool.acquire(len);
        first.resize(len, 7);
        assert_eq!(first[0], 7);
        pool.release(first);

        let before = pool.stats();
        let mut second = pool.acquire(len);
        assert_eq!(second.len(), 0, "a reused buffer comes back cleared");
        second.resize(len, 9);
        pool.release(second);
        let after = pool.stats();
        assert_eq!(after.hits, before.hits + 1, "the second acquire reused");
        assert_eq!(after.misses, before.misses, "and did not allocate");
        assert_eq!(after.live, 0, "nothing is checked out");
    }

    #[test]
    fn steady_state_cycles_stop_allocating_and_keep_live_constant() {
        let pool = FrameBufferPool::new(8);
        let len = 512;

        for _ in 0..300 {
            let mut buf = pool.acquire(len);
            buf.resize(len, 1);
            pool.release(buf);
        }
        let stats = pool.stats();
        assert_eq!(stats.misses, 1, "only the first acquire allocated");
        assert_eq!(stats.hits, 299, "the other 299 reused");
        assert_eq!(stats.live, 0);
        assert_eq!(pool.free_count(len), 1, "steady state holds one buffer");
    }

    #[test]
    fn a_bucket_never_grows_past_the_cap() {
        let cap = 4;
        let pool = FrameBufferPool::new(cap);
        let len = 64;

        // Ten buffers checked out at once, then released: only `cap` fit in the
        // bucket, and the rest are freed rather than stored, so a stalled
        // consumer cannot grow the pool without limit.
        let mut buffers = Vec::new();
        for _ in 0..10 {
            let mut buf = pool.acquire(len);
            buf.resize(len, 0);
            buffers.push(buf);
        }
        for buf in buffers {
            pool.release(buf);
        }
        assert_eq!(pool.free_count(len), cap, "the bucket stops at the cap");
        let stats = pool.stats();
        assert_eq!(
            stats.dropped,
            10u64 - cap as u64,
            "the excess was freed, not stored"
        );
        assert_eq!(stats.live, 0);
    }

    #[test]
    fn distinct_sizes_get_distinct_buckets() {
        let pool = FrameBufferPool::new(8);
        let mut a = pool.acquire(100);
        a.resize(100, 0);
        let mut b = pool.acquire(200);
        b.resize(200, 0);
        pool.release(a);
        pool.release(b);
        assert_eq!(pool.free_count(100), 1);
        assert_eq!(pool.free_count(200), 1);
    }
}
