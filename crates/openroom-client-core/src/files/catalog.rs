//! The offer catalog: every file a peer advertised, and where each one is
//! in its lifecycle.
//!
//! [`FileCatalog`] is keyed by file id and capped at [`MAX_OFFERS`]
//! entries overall and [`MAX_OFFERS_PER_SENDER`] per sender, so one peer
//! cannot flood the list by itself. Status moves forward only:
//! `Available -> Downloading -> Completed | Failed`, with `Withdrawn` and
//! `SenderLeft` as states a later metadata refresh never revives. A
//! re-broadcast of a known file refreshes its metadata and keeps its
//! status ([`FileCatalog::note_broadcast`]).

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::path::PathBuf;

use super::sanitize::is_dangerous_extension;

/// Most offers the catalog holds at once.
pub const MAX_OFFERS: usize = 100;
/// Most offers one sender may hold at once.
pub const MAX_OFFERS_PER_SENDER: usize = 20;

/// Where one advertised file is in its lifecycle.
#[derive(Clone, Debug, PartialEq)]
pub enum OfferStatus {
    /// Advertised and not being fetched.
    Available,
    /// A download is running; `progress` is `0.0..=1.0`.
    Downloading { progress: f32 },
    /// Saved to disk; the path is where it landed.
    Completed { saved_path: PathBuf },
    /// The download ended in error; the reason is for display.
    Failed { reason: String },
    /// The sender left the room before the transfer finished.
    SenderLeft,
    /// The sender took the offer back.
    Withdrawn,
}

/// One file a peer advertised, with the metadata the UI shows and the
/// state the download is in.
#[derive(Clone, Debug, PartialEq)]
pub struct FileOffer {
    pub file_id: u64,
    pub sender_id: u64,
    pub sender_name: String,
    pub name: String,
    pub mime: String,
    pub size_bytes: u64,
    pub sha256: [u8; 32],
    pub status: OfferStatus,
    pub dangerous: bool,
}

impl FileOffer {
    /// A fresh offer in [`OfferStatus::Available`] with no MIME type and
    /// no declared digest; the caller fills those from the broadcast.
    /// `dangerous` is derived from `name` with
    /// [`is_dangerous_extension`].
    pub fn new(
        file_id: u64,
        sender_id: u64,
        sender_name: &str,
        name: &str,
        size_bytes: u64,
    ) -> Self {
        Self {
            file_id,
            sender_id,
            sender_name: sender_name.to_string(),
            name: name.to_string(),
            mime: String::new(),
            size_bytes,
            sha256: [0; 32],
            status: OfferStatus::Available,
            dangerous: is_dangerous_extension(name),
        }
    }
}

/// Why an offer was not admitted to the catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogError {
    /// The catalog already holds [`MAX_OFFERS`].
    CatalogFull,
    /// The sender already holds [`MAX_OFFERS_PER_SENDER`].
    TooManyFromSender,
    /// The file id is already known; refresh it with
    /// [`FileCatalog::note_broadcast`].
    Duplicate,
}

/// The offers this client knows about, in file-id order.
#[derive(Clone, Debug, Default)]
pub struct FileCatalog {
    offers: BTreeMap<u64, FileOffer>,
}

impl FileCatalog {
    /// An empty catalog.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of offers held.
    pub fn len(&self) -> usize {
        self.offers.len()
    }

    /// Whether the catalog holds nothing.
    pub fn is_empty(&self) -> bool {
        self.offers.is_empty()
    }

    /// The offer for `file_id`, if known.
    pub fn get(&self, file_id: u64) -> Option<&FileOffer> {
        self.offers.get(&file_id)
    }

    /// Every offer, in file-id order.
    pub fn iter(&self) -> impl Iterator<Item = &FileOffer> + '_ {
        self.offers.values()
    }

    /// Admit a new offer.
    ///
    /// Refused with [`CatalogError::Duplicate`] when the file id is
    /// already known, [`CatalogError::CatalogFull`] at [`MAX_OFFERS`], or
    /// [`CatalogError::TooManyFromSender`] when that sender already holds
    /// [`MAX_OFFERS_PER_SENDER`]. Terminal entries keep counting against
    /// both caps: they still occupy the catalog.
    pub fn insert(&mut self, offer: FileOffer) -> Result<(), CatalogError> {
        let sender_full = self.sender_count(offer.sender_id) >= MAX_OFFERS_PER_SENDER;
        let catalog_full = self.offers.len() >= MAX_OFFERS;
        match self.offers.entry(offer.file_id) {
            Entry::Occupied(_) => Err(CatalogError::Duplicate),
            Entry::Vacant(slot) => {
                if catalog_full {
                    Err(CatalogError::CatalogFull)
                } else if sender_full {
                    Err(CatalogError::TooManyFromSender)
                } else {
                    slot.insert(offer);
                    Ok(())
                }
            }
        }
    }

    /// Record an announcement for a file.
    ///
    /// A known file keeps its status and sender but takes the new
    /// metadata (name, MIME type, size, digest, dangerous flag, sender
    /// display name); `Ok(false)` says it was a refresh. An unknown file
    /// is inserted under the same caps as [`Self::insert`] and `Ok(true)`
    /// says it is new.
    pub fn note_broadcast(&mut self, offer: FileOffer) -> Result<bool, CatalogError> {
        if let Some(existing) = self.offers.get_mut(&offer.file_id) {
            existing.sender_name = offer.sender_name;
            existing.name = offer.name;
            existing.mime = offer.mime;
            existing.size_bytes = offer.size_bytes;
            existing.sha256 = offer.sha256;
            existing.dangerous = offer.dangerous;
            Ok(false)
        } else {
            self.insert(offer)?;
            Ok(true)
        }
    }

    /// Move an available offer into [`OfferStatus::Downloading`] at
    /// progress 0. Returns whether it moved.
    pub fn mark_downloading(&mut self, file_id: u64) -> bool {
        let Some(offer) = self.offers.get_mut(&file_id) else {
            return false;
        };
        if !matches!(&offer.status, OfferStatus::Available) {
            return false;
        }
        offer.status = OfferStatus::Downloading { progress: 0.0 };
        true
    }

    /// Update a downloading offer's progress, clamped to `0.0..=1.0`
    /// (a NaN is stored as 0.0). Returns whether it was downloading.
    pub fn mark_progress(&mut self, file_id: u64, progress: f32) -> bool {
        let Some(offer) = self.offers.get_mut(&file_id) else {
            return false;
        };
        let OfferStatus::Downloading { progress: current } = &mut offer.status else {
            return false;
        };
        *current = if progress.is_nan() {
            0.0
        } else {
            progress.clamp(0.0, 1.0)
        };
        true
    }

    /// Move a downloading offer to [`OfferStatus::Completed`] with the
    /// path it was saved at. Returns whether it was downloading.
    pub fn mark_completed(&mut self, file_id: u64, saved_path: PathBuf) -> bool {
        let Some(offer) = self.offers.get_mut(&file_id) else {
            return false;
        };
        if !matches!(&offer.status, OfferStatus::Downloading { .. }) {
            return false;
        }
        offer.status = OfferStatus::Completed { saved_path };
        true
    }

    /// Move a downloading offer to [`OfferStatus::Failed`]. Returns
    /// whether it was downloading.
    pub fn mark_failed(&mut self, file_id: u64, reason: String) -> bool {
        let Some(offer) = self.offers.get_mut(&file_id) else {
            return false;
        };
        if !matches!(&offer.status, OfferStatus::Downloading { .. }) {
            return false;
        }
        offer.status = OfferStatus::Failed { reason };
        true
    }

    /// Mark every still-moving offer from `sender_id` as
    /// [`OfferStatus::SenderLeft`].
    ///
    /// Only `Available` and `Downloading` entries move: `Completed` keeps
    /// its saved path, `Failed` keeps its reason for display, and
    /// `Withdrawn`/`SenderLeft` are already settled. Returns how many
    /// entries changed.
    pub fn mark_sender_left(&mut self, sender_id: u64) -> usize {
        let mut changed = 0;
        for offer in self.offers.values_mut() {
            if offer.sender_id != sender_id {
                continue;
            }
            if matches!(
                &offer.status,
                OfferStatus::Available | OfferStatus::Downloading { .. }
            ) {
                offer.status = OfferStatus::SenderLeft;
                changed += 1;
            }
        }
        changed
    }

    /// Withdraw an available or downloading offer. Returns whether it
    /// moved; completed, failed and settled entries are left alone.
    pub fn withdraw(&mut self, file_id: u64) -> bool {
        let Some(offer) = self.offers.get_mut(&file_id) else {
            return false;
        };
        if !matches!(
            &offer.status,
            OfferStatus::Available | OfferStatus::Downloading { .. }
        ) {
            return false;
        }
        offer.status = OfferStatus::Withdrawn;
        true
    }

    /// Offers currently held from `sender_id`.
    fn sender_count(&self, sender_id: u64) -> usize {
        self.offers
            .values()
            .filter(|offer| offer.sender_id == sender_id)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(file_id: u64, sender_id: u64) -> FileOffer {
        FileOffer::new(
            file_id,
            sender_id,
            &format!("peer-{sender_id}"),
            &format!("file-{file_id}.pdf"),
            1024,
        )
    }

    #[test]
    fn catalog_caps_at_one_hundred_offers() {
        let mut catalog = FileCatalog::new();
        let per_sender = MAX_OFFERS_PER_SENDER as u64;
        for file_id in 0..MAX_OFFERS as u64 {
            let sender = file_id / per_sender;
            catalog
                .insert(offer(file_id, sender))
                .expect("under the cap");
        }
        assert_eq!(catalog.len(), MAX_OFFERS);
        assert_eq!(
            catalog.insert(offer(1_000, 99)),
            Err(CatalogError::CatalogFull)
        );
        assert_eq!(catalog.len(), MAX_OFFERS);
    }

    #[test]
    fn catalog_caps_twenty_per_sender() {
        let mut catalog = FileCatalog::new();
        for file_id in 0..MAX_OFFERS_PER_SENDER as u64 {
            catalog
                .insert(offer(file_id, 0))
                .expect("under the per-sender cap");
        }
        assert_eq!(
            catalog.insert(offer(100, 0)),
            Err(CatalogError::TooManyFromSender)
        );
        // A different sender still fits.
        catalog.insert(offer(101, 1)).expect("other sender");
        assert_eq!(catalog.len(), MAX_OFFERS_PER_SENDER + 1);
    }

    #[test]
    fn catalog_duplicate_ids_are_refused() {
        let mut catalog = FileCatalog::new();
        catalog.insert(offer(7, 0)).expect("first");
        assert_eq!(catalog.insert(offer(7, 1)), Err(CatalogError::Duplicate));
    }

    #[test]
    fn catalog_status_moves_forward_only() {
        let mut catalog = FileCatalog::new();
        catalog.insert(offer(1, 0)).expect("insert");
        assert!(catalog.mark_downloading(1));
        assert!(!catalog.mark_downloading(1), "already downloading");
        assert_eq!(
            catalog.get(1).map(|offer| &offer.status),
            Some(&OfferStatus::Downloading { progress: 0.0 })
        );
        assert!(catalog.mark_progress(1, 0.5));
        assert_eq!(
            catalog.get(1).map(|offer| &offer.status),
            Some(&OfferStatus::Downloading { progress: 0.5 })
        );
        assert!(catalog.mark_progress(1, 2.0));
        assert_eq!(
            catalog.get(1).map(|offer| &offer.status),
            Some(&OfferStatus::Downloading { progress: 1.0 })
        );
        assert!(catalog.mark_progress(1, -1.0));
        assert!(catalog.mark_progress(1, f32::NAN));
        assert_eq!(
            catalog.get(1).map(|offer| &offer.status),
            Some(&OfferStatus::Downloading { progress: 0.0 })
        );
        let saved = PathBuf::from("downloads/report.pdf");
        assert!(catalog.mark_completed(1, saved.clone()));
        assert_eq!(
            catalog.get(1).map(|offer| &offer.status),
            Some(&OfferStatus::Completed { saved_path: saved })
        );
        assert!(!catalog.mark_failed(1, "late".to_string()));
        assert!(!catalog.mark_downloading(1));
        assert!(!catalog.withdraw(1));
        // A failed download keeps its reason and cannot restart.
        catalog.insert(offer(2, 0)).expect("insert");
        assert!(catalog.mark_downloading(2));
        assert!(catalog.mark_failed(2, "timeout".to_string()));
        assert_eq!(
            catalog.get(2).map(|offer| &offer.status),
            Some(&OfferStatus::Failed {
                reason: "timeout".to_string()
            })
        );
        assert!(!catalog.mark_downloading(2));
    }

    #[test]
    fn catalog_withdraw_and_sender_left_settle_live_offers_only() {
        let mut catalog = FileCatalog::new();
        catalog.insert(offer(1, 0)).expect("insert");
        catalog.insert(offer(2, 0)).expect("insert");
        catalog.insert(offer(3, 1)).expect("insert");
        catalog.insert(offer(4, 0)).expect("insert");
        assert!(catalog.mark_downloading(4));
        assert!(catalog.mark_completed(4, PathBuf::from("done.bin")));
        assert!(catalog.withdraw(1));
        assert!(!catalog.withdraw(1), "already withdrawn");
        // Only offer 2 was still live from peer-a.
        assert_eq!(catalog.mark_sender_left(0), 1);
        assert_eq!(catalog.mark_sender_left(0), 0, "idempotent");
        assert_eq!(
            catalog.get(1).map(|offer| &offer.status),
            Some(&OfferStatus::Withdrawn)
        );
        assert_eq!(
            catalog.get(2).map(|offer| &offer.status),
            Some(&OfferStatus::SenderLeft)
        );
        assert_eq!(
            catalog.get(3).map(|offer| &offer.status),
            Some(&OfferStatus::Available)
        );
        assert_eq!(
            catalog.get(4).map(|offer| &offer.status),
            Some(&OfferStatus::Completed {
                saved_path: PathBuf::from("done.bin")
            })
        );
    }

    #[test]
    fn catalog_rebroadcast_refreshes_metadata_but_keeps_status() {
        let mut catalog = FileCatalog::new();
        catalog.insert(offer(1, 0)).expect("insert");
        assert!(catalog.mark_downloading(1));
        let mut update = offer(1, 0);
        update.name = "renamed.pdf".to_string();
        update.size_bytes = 2048;
        assert_eq!(catalog.note_broadcast(update), Ok(false));
        let held = catalog.get(1).expect("held");
        assert_eq!(held.name, "renamed.pdf");
        assert_eq!(held.size_bytes, 2048);
        assert_eq!(held.status, OfferStatus::Downloading { progress: 0.0 });
        // An unknown id inserts like `insert`.
        assert_eq!(catalog.note_broadcast(offer(2, 0)), Ok(true));
        assert_eq!(catalog.len(), 2);
    }

    #[test]
    fn catalog_iterates_in_file_id_order() {
        let mut catalog = FileCatalog::new();
        for file_id in [3, 1, 2] {
            catalog.insert(offer(file_id, 0)).expect("insert");
        }
        let ids: Vec<u64> = catalog.iter().map(|offer| offer.file_id).collect();
        assert_eq!(ids, vec![1, 2, 3]);
    }
}
