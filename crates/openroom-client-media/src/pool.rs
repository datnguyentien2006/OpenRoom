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
    /// A recycled buffer comes back with the length and capacity it held when it
    /// was released, and its previous contents are left in place: the caller
    /// `resize`s or `extend`s it before writing. Returning it uncleared lets an
    /// exact-size request skip the zero-fill a `clear` would force on every
    /// frame of a steady-state stream. The caller must fill it to exactly `len`
    /// before releasing it, because the pool keys free buffers by the length
    /// they held at release.
    pub fn acquire(&self, len: usize) -> Vec<u8> {
        let mut inner = self.lock();
        inner.live += 1;
        if let Some(buf) = Self::take_free(&mut inner, len) {
            debug_assert!(buf.capacity() >= len, "a pooled buffer cannot shrink");
            inner.hits += 1;
            return buf;
        }
        inner.misses += 1;
        // Allocate after dropping the guard so the pool is not held across a
        // heap allocation.
        drop(inner);
        Vec::with_capacity(len)
    }

    /// Take a free buffer able to hold `len` bytes, preferring the exact bucket.
    ///
    /// A buffer released shorter than its capacity (a truncated or error path)
    /// parks in the bucket of its release length, so an exact-key lookup would
    /// miss it forever. When no exact bucket has a buffer, fall back to the
    /// buffer with the smallest capacity that still holds `len`, breaking ties
    /// by the smallest key, so the tightest fit is spent first.
    fn take_free(inner: &mut Inner, len: usize) -> Option<Vec<u8>> {
        if let Some(bucket) = inner.free.get_mut(&len)
            && let Some(buf) = bucket.pop()
        {
            return Some(buf);
        }
        // Scan every buffer, not just each bucket's last: a sufficient buffer
        // can be buried under a smaller one released after it.
        let mut best: Option<(usize, usize, usize)> = None;
        for (&key, bucket) in &inner.free {
            for (index, buf) in bucket.iter().enumerate() {
                let capacity = buf.capacity();
                if capacity >= len {
                    let candidate = (capacity, key, index);
                    if best.is_none_or(|current| candidate < current) {
                        best = Some(candidate);
                    }
                }
            }
        }
        best.map(|(_, key, index)| {
            inner
                .free
                .get_mut(&key)
                .expect("the bucket was just scanned")
                .swap_remove(index)
        })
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
/// `OPENROOM_FRAME_POOL_CAP` when set, else [`DEFAULT_CAP_PER_SIZE`].
pub fn global() -> &'static Arc<FrameBufferPool> {
    static POOL: OnceLock<Arc<FrameBufferPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        let cap = std::env::var("OPENROOM_FRAME_POOL_CAP")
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
        assert_eq!(
            second.len(),
            len,
            "a reused buffer keeps the length it was released at"
        );
        assert_eq!(second[0], 7, "and its previous contents are left in place");
        second.resize(len, 9);
        pool.release(second);
        let after = pool.stats();
        assert_eq!(after.hits, before.hits + 1, "the second acquire reused");
        assert_eq!(after.misses, before.misses, "and did not allocate");
        assert_eq!(after.live, 0, "nothing is checked out");
    }

    #[test]
    fn a_buffer_released_shorter_than_its_capacity_still_serves_a_larger_acquire() {
        let pool = FrameBufferPool::new(4);
        // Released at 256 bytes while still holding a 512-byte allocation (a
        // truncated or error path): it parks in the 256 bucket, so an exact-key
        // lookup of 512 would miss it forever.
        let mut buf = pool.acquire(512);
        buf.resize(512, 1);
        buf.truncate(256);
        pool.release(buf);

        let before = pool.stats();
        let served = pool.acquire(512);
        let after = pool.stats();
        assert_eq!(
            after.hits,
            before.hits + 1,
            "the stranded buffer served the larger acquire"
        );
        assert_eq!(after.misses, before.misses, "and no allocation happened");
        assert!(
            served.capacity() >= 512,
            "its capacity was sufficient for 512"
        );
        pool.release(served);
    }

    #[test]
    fn a_buried_buffer_still_serves_a_larger_acquire() {
        let pool = FrameBufferPool::new(8);
        // Both buffers checked out first, then released into the same 256
        // bucket: the 512-capacity one first, the 256-capacity one on top of
        // it. An acquire of 512 must find the buried buffer, not just the top.
        let mut big = pool.acquire(512);
        big.resize(512, 1);
        let mut small = pool.acquire(256);
        small.resize(256, 2);
        big.truncate(256);
        pool.release(big);
        pool.release(small);

        let before = pool.stats();
        let served = pool.acquire(512);
        let after = pool.stats();
        assert_eq!(
            after.hits,
            before.hits + 1,
            "the buried buffer served the larger acquire"
        );
        assert_eq!(after.misses, before.misses, "and no allocation happened");
        assert!(
            served.capacity() >= 512,
            "its capacity was sufficient for 512"
        );
        pool.release(served);
    }

    #[test]
    fn concurrent_acquire_release_cycles_keep_the_counters_balanced() {
        let pool = Arc::new(FrameBufferPool::new(4));
        let threads: Vec<_> = (0..4)
            .map(|t| {
                let pool = Arc::clone(&pool);
                std::thread::spawn(move || {
                    for i in 0..200 {
                        let len = if (i + t) % 2 == 0 { 256 } else { 512 };
                        let mut buf = pool.acquire(len);
                        buf.resize(len, 0);
                        pool.release(buf);
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let stats = pool.stats();
        assert_eq!(stats.live, 0, "every buffer was returned");
        assert_eq!(
            stats.hits + stats.misses,
            800,
            "every acquire was counted once"
        );
        assert_eq!(
            stats.recycled + stats.dropped,
            800,
            "every release was counted once"
        );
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
