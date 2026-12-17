//! Reassembly of a board snapshot delivered in numbered chunks.
//!
//! A late joiner (or a client whose sticky state went stale) receives the
//! board as `total_chunks` payloads tagged with a `snapshot_id` and the
//! board `revision` the snapshot was taken at. Chunks arrive out of order
//! and may be retransmitted, so [`SnapshotAssembler`] is duplicate-safe:
//! the same chunk twice is a no-op, a *different* payload for a chunk
//! index already held is refused and the original kept. A newer
//! `snapshot_id` preempts whatever assembly is in flight and resets it;
//! an older id can never displace a newer one.
//!
//! Caps (from the wire contract): at most
//! [`MAX_SNAPSHOT_CHUNKS`] chunks and at most
//! `MAX_SNAPSHOT_CHUNKS * MAX_SNAPSHOT_CHUNK_BYTES` assembled bytes.
//! [`SnapshotAssembler::is_stale`] is the delta gate: any delta whose
//! revision is less than or equal to the snapshot's revision has already
//! been folded into the snapshot and must be dropped.

use openroom_proto::canvas::{MAX_SNAPSHOT_CHUNK_BYTES, MAX_SNAPSHOT_CHUNKS};

/// Why a snapshot operation was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotError {
    /// `total_chunks` was 0 or above [`MAX_SNAPSHOT_CHUNKS`].
    InvalidTotalChunks,
    /// A `begin` named a snapshot older than the assembly in flight.
    StaleSnapshotId,
    /// A chunk arrived before any successful `begin`.
    NoActiveSnapshot,
    /// `chunk_idx >= total_chunks`.
    BadChunkIndex,
    /// One payload exceeded [`MAX_SNAPSHOT_CHUNK_BYTES`].
    ChunkTooLarge,
    /// Accepting the payload would pass the assembled-size cap.
    AssembledTooLarge,
    /// A chunk index already held arrived with different bytes. The
    /// original is kept; the duplicate is refused.
    ConflictingDuplicate,
}

/// Collects snapshot chunks until [`SnapshotAssembler::assemble`] can
/// hand back the whole snapshot. State survives completion (so
/// [`SnapshotAssembler::is_stale`] keeps working for late deltas) until
/// [`SnapshotAssembler::reset`] or a newer snapshot's
/// [`SnapshotAssembler::begin`] replaces it.
#[derive(Clone, Debug, Default)]
pub struct SnapshotAssembler {
    snapshot_id: Option<u32>,
    revision: u64,
    total_chunks: u16,
    chunks: Vec<Option<Vec<u8>>>,
    assembled_len: usize,
}

impl SnapshotAssembler {
    /// Most bytes an assembled snapshot may hold.
    pub const MAX_ASSEMBLED_BYTES: usize = MAX_SNAPSHOT_CHUNKS as usize * MAX_SNAPSHOT_CHUNK_BYTES;

    /// An assembler with nothing in flight.
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget everything, including the remembered revision (after a
    /// reset, [`SnapshotAssembler::is_stale`] is false for every delta).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Start assembling snapshot `snapshot_id` at board `revision`,
    /// expecting `total_chunks` chunks.
    ///
    /// A `snapshot_id` greater than the one in flight preempts and
    /// resets — including over a completed assembly. Re-beginning the
    /// *same* id with the same revision and chunk count is an idempotent
    /// no-op (chunks already received stay). The same id with different
    /// parameters resets. An older id is
    /// [`SnapshotError::StaleSnapshotId`] and changes nothing.
    /// `total_chunks` outside `1..=MAX_SNAPSHOT_CHUNKS` is
    /// [`SnapshotError::InvalidTotalChunks`] and changes nothing.
    pub fn begin(
        &mut self,
        snapshot_id: u32,
        revision: u64,
        total_chunks: u16,
    ) -> Result<(), SnapshotError> {
        if total_chunks == 0 || total_chunks > MAX_SNAPSHOT_CHUNKS {
            return Err(SnapshotError::InvalidTotalChunks);
        }
        if let Some(current) = self.snapshot_id {
            if snapshot_id < current {
                return Err(SnapshotError::StaleSnapshotId);
            }
            if snapshot_id == current
                && revision == self.revision
                && total_chunks == self.total_chunks
            {
                return Ok(());
            }
        }
        self.snapshot_id = Some(snapshot_id);
        self.revision = revision;
        self.total_chunks = total_chunks;
        self.chunks = vec![None; usize::from(total_chunks)];
        self.assembled_len = 0;
        Ok(())
    }

    /// Take one chunk payload. Duplicate-safe as documented on the
    /// module: an identical retransmission is accepted silently; a
    /// conflicting one is refused and the held bytes stay. Payloads over
    /// [`MAX_SNAPSHOT_CHUNK_BYTES`] and assemblies over
    /// `MAX_ASSEMBLED_BYTES` (on the assembler) are refused without storing.
    pub fn chunk(&mut self, chunk_idx: u16, payload: &[u8]) -> Result<(), SnapshotError> {
        if self.snapshot_id.is_none() {
            return Err(SnapshotError::NoActiveSnapshot);
        }
        if chunk_idx >= self.total_chunks {
            return Err(SnapshotError::BadChunkIndex);
        }
        if payload.len() > MAX_SNAPSHOT_CHUNK_BYTES {
            return Err(SnapshotError::ChunkTooLarge);
        }
        let idx = usize::from(chunk_idx);
        if let Some(existing) = &self.chunks[idx] {
            return if existing.as_slice() == payload {
                Ok(())
            } else {
                Err(SnapshotError::ConflictingDuplicate)
            };
        }
        if self.assembled_len + payload.len() > Self::MAX_ASSEMBLED_BYTES {
            return Err(SnapshotError::AssembledTooLarge);
        }
        self.chunks[idx] = Some(payload.to_vec());
        self.assembled_len += payload.len();
        Ok(())
    }

    /// The assembled snapshot bytes, in chunk order, once every chunk
    /// has arrived. `None` while incomplete (or before any `begin`).
    pub fn assemble(&self) -> Option<Vec<u8>> {
        if self.snapshot_id.is_none() || self.chunks.is_empty() {
            return None;
        }
        let mut out = Vec::with_capacity(self.assembled_len);
        for chunk in &self.chunks {
            out.extend_from_slice(chunk.as_ref()?);
        }
        Some(out)
    }

    /// Whether every expected chunk has arrived.
    pub fn is_complete(&self) -> bool {
        self.snapshot_id.is_some()
            && !self.chunks.is_empty()
            && self.chunks.iter().all(Option::is_some)
    }

    /// How many distinct chunks are currently held.
    pub fn received_chunks(&self) -> usize {
        self.chunks.iter().filter(|chunk| chunk.is_some()).count()
    }

    /// Expected chunk count of the snapshot in flight, or 0 if none.
    pub fn total_chunks(&self) -> u16 {
        self.total_chunks
    }

    /// Id of the snapshot in flight, if any.
    pub fn snapshot_id(&self) -> Option<u32> {
        self.snapshot_id
    }

    /// Board revision the snapshot in flight was taken at (0 if none).
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether a board delta at `revision` is already folded into the
    /// snapshot in flight: `revision <= snapshot.revision` is stale.
    /// With no snapshot in flight nothing is stale by this measure.
    pub fn is_stale(&self, revision: u64) -> bool {
        self.snapshot_id.is_some() && revision <= self.revision
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_out_of_order_chunks_assemble_in_index_order() {
        let mut asm = SnapshotAssembler::new();
        assert_eq!(asm.assemble(), None);
        asm.begin(7, 100, 3).expect("begin");
        asm.chunk(2, b"cc").unwrap();
        asm.chunk(0, b"aa").unwrap();
        assert_eq!(asm.assemble(), None, "incomplete until chunk 1 arrives");
        assert!(!asm.is_complete());
        asm.chunk(1, b"bb").unwrap();
        assert!(asm.is_complete());
        assert_eq!(asm.received_chunks(), 3);
        assert_eq!(asm.assemble().as_deref(), Some(b"aabbcc".as_slice()));
        // assemble is repeatable and does not consume the state.
        assert_eq!(asm.assemble().as_deref(), Some(b"aabbcc".as_slice()));
    }

    #[test]
    fn snapshot_duplicate_same_payload_ok_conflicting_refused() {
        let mut asm = SnapshotAssembler::new();
        asm.begin(7, 100, 2).unwrap();
        asm.chunk(0, b"aa").unwrap();
        // Identical retransmission: accepted, counted once.
        asm.chunk(0, b"aa").unwrap();
        assert_eq!(asm.received_chunks(), 1);
        // Different bytes for a held index: refused, original kept.
        assert_eq!(
            asm.chunk(0, b"zz"),
            Err(SnapshotError::ConflictingDuplicate)
        );
        asm.chunk(1, b"bb").unwrap();
        assert_eq!(asm.assemble().as_deref(), Some(b"aabb".as_slice()));
    }

    #[test]
    fn snapshot_newer_id_preempts_and_older_id_is_refused() {
        let mut asm = SnapshotAssembler::new();
        asm.begin(7, 100, 3).unwrap();
        asm.chunk(0, b"old").unwrap();
        // Newer id resets: the held chunk is gone.
        asm.begin(8, 101, 2).unwrap();
        assert_eq!(asm.snapshot_id(), Some(8));
        assert_eq!(asm.received_chunks(), 0);
        assert_eq!(asm.assemble(), None);
        // Re-beginning the same id with matching parameters keeps state.
        asm.chunk(0, b"n1").unwrap();
        asm.begin(8, 101, 2).unwrap();
        assert_eq!(asm.received_chunks(), 1);
        // An older id never displaces the assembly in flight.
        assert_eq!(asm.begin(7, 999, 1), Err(SnapshotError::StaleSnapshotId));
        assert_eq!(asm.snapshot_id(), Some(8));
        asm.chunk(1, b"n2").unwrap();
        assert_eq!(asm.assemble().as_deref(), Some(b"n1n2".as_slice()));
    }

    #[test]
    fn snapshot_caps_and_bad_indices_are_refused() {
        let mut asm = SnapshotAssembler::new();
        assert_eq!(asm.chunk(0, b"x"), Err(SnapshotError::NoActiveSnapshot));
        assert_eq!(asm.begin(1, 0, 0), Err(SnapshotError::InvalidTotalChunks));
        assert_eq!(
            asm.begin(1, 0, MAX_SNAPSHOT_CHUNKS + 1),
            Err(SnapshotError::InvalidTotalChunks)
        );
        asm.begin(1, 0, MAX_SNAPSHOT_CHUNKS).unwrap();
        assert_eq!(
            asm.chunk(MAX_SNAPSHOT_CHUNKS, b"x"),
            Err(SnapshotError::BadChunkIndex)
        );
        let oversized = vec![0u8; MAX_SNAPSHOT_CHUNK_BYTES + 1];
        assert_eq!(asm.chunk(0, &oversized), Err(SnapshotError::ChunkTooLarge));
        // A payload of exactly the per-chunk cap is accepted.
        let exact = vec![7u8; MAX_SNAPSHOT_CHUNK_BYTES];
        asm.chunk(0, &exact).unwrap();
        assert_eq!(asm.received_chunks(), 1);
    }

    #[test]
    fn snapshot_stale_revision_gate() {
        let mut asm = SnapshotAssembler::new();
        assert!(!asm.is_stale(0), "no snapshot in flight: nothing is stale");
        asm.begin(3, 100, 1).unwrap();
        assert!(asm.is_stale(99));
        assert!(
            asm.is_stale(100),
            "delta at the snapshot revision is folded in"
        );
        assert!(!asm.is_stale(101));
        // The gate still applies after assembly completes.
        asm.chunk(0, b"x").unwrap();
        assert!(asm.assemble().is_some());
        assert!(asm.is_stale(100));
        asm.reset();
        assert!(!asm.is_stale(100));
        assert_eq!(asm.assemble(), None);
    }
}
