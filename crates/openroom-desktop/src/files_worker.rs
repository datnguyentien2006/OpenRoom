//! The file-transfer worker: hashing, chunk serving and the download half.
//!
//! A `std` thread named `zr-files`, mirroring [`crate::media`]'s worker shape:
//! commands in over an `mpsc` channel, answers out over the iced futures
//! channel the app streams into its message queue ([`Handle::subscription`]),
//! and no async runtime anywhere (ADR-0023).
//!
//! The worker owns every blocking file operation of a transfer:
//!
//! - **Hashing** a file the user picked: a streaming SHA-256 in 64 KiB blocks
//!   ([`HASH_BLOCK_BYTES`]), so a 50 MiB offer never sits in memory.
//! - **Serving** an upload: [`Command::ServeChunk`] reads one 32 KiB chunk from
//!   the bound source ([`Command::BindUpload`]) and answers
//!   [`Event::ChunkReady`] with its bytes and whether it is the last one.
//! - **Receiving** a download: [`Command::WriteChunk`] appends to a `.part`
//!   file, hashing as it writes; the final chunk verifies the digest, picks a
//!   non-colliding destination ([`resolve_non_colliding_path`]) and renames the
//!   part into place atomically on the same volume.
//!
//! A `.part` file never outlives its transfer: [`PartGuard`] owns the path and
//! the open handle, and removes the file on every error, cancel and drop - a
//! worker thread that exits mid-download still leaves no partial file behind.
//!
//! The credit/ack state machines are *not* here: they are pure and live in
//! `openroom_client_core::files`; this thread only does what it is told
//! (read these bytes, write those bytes) and reports facts back.
//!
//! ## Where downloads land
//!
//! [`download_dir`] is `OPENROOM_DOWNLOAD_DIR` when set, else
//! `Downloads/OpenRoom` under the user's profile ([`download_dir_from`]).
//! On Windows `%USERPROFILE%\Downloads` may be OneDrive-redirected (a
//! reparse point); the directory is created with `create_dir_all` and never
//! canonicalised, so the redirected location is honoured as the user set it.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use iced::futures::Stream;
use iced::futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};

use openroom_client_core::files::{resolve_non_colliding_path, sanitize_filename};
use openroom_proto::files::{FILE_CHUNK_SIZE, MAX_FILE_SIZE_BYTES, MIN_FILE_SIZE_BYTES};
use sha2::{Digest, Sha256};

/// Bytes per SHA-256 update while hashing an offered file. One block is a
/// cache-friendly read and keeps the hasher's state small; the file is never
/// held in memory whole.
pub const HASH_BLOCK_BYTES: usize = 64 * 1024;

/// What the app asks the worker to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Hash `path` and answer [`Event::OfferHashed`] (or
    /// [`Event::OfferFailed`] when it cannot be read or is outside the
    /// transfer size limits).
    OfferFile { path: PathBuf },
    /// Bind the offered file `path` to the running upload `transfer_id`, so
    /// later [`Self::ServeChunk`] commands for it read from that file. The
    /// transfer id is the receiver's, so only this binding can connect the
    /// two ends.
    BindUpload { transfer_id: u64, path: PathBuf },
    /// Read one chunk of an upload and answer [`Event::ChunkReady`].
    ServeChunk { transfer_id: u64, chunk_idx: u32 },
    /// Create the `.part` file for a download and start hashing it.
    StartDownload {
        transfer_id: u64,
        file_id: u64,
        sender_id: u64,
        size: u64,
        sha256: [u8; 32],
        name: String,
        dir: PathBuf,
    },
    /// Append one received chunk; the final one verifies and renames.
    WriteChunk {
        transfer_id: u64,
        chunk_idx: u32,
        is_final: bool,
        data: Vec<u8>,
    },
    /// Abandon a download: the `.part` is removed ([`Event::PartDeleted`]).
    CancelDownload { transfer_id: u64 },
    /// Forget an upload's bound source.
    CancelUpload { transfer_id: u64 },
    /// Exit the worker loop now; the `.part` files of running downloads are
    /// removed as the state drops.
    Shutdown,
}

/// What the worker reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// An offer finished hashing: the digest and size to put on the wire.
    OfferHashed {
        path: PathBuf,
        size: u64,
        sha256: [u8; 32],
    },
    /// An offer could not be hashed (unreadable, empty, oversized).
    OfferFailed { path: PathBuf, reason: String },
    /// One chunk of an upload, ready to be encoded and sent.
    ChunkReady {
        transfer_id: u64,
        chunk_idx: u32,
        is_final: bool,
        data: Vec<u8>,
    },
    /// Every chunk of an upload has been handed over.
    UploadDone { transfer_id: u64 },
    /// An upload could not be read; the transfer is over.
    UploadFailed { transfer_id: u64, reason: String },
    /// Bytes written so far for a download, for the catalog's progress bar.
    DownloadProgress {
        transfer_id: u64,
        received: u64,
        total: u64,
    },
    /// A download finished: the verified digest and where the file landed.
    DownloadDone {
        transfer_id: u64,
        saved_path: PathBuf,
        sha256: [u8; 32],
    },
    /// A download ended in error; `part_deleted` says the `.part` is gone.
    DownloadFailed {
        transfer_id: u64,
        reason: String,
        part_deleted: bool,
    },
    /// A `.part` file was removed, by cancel, error or shutdown.
    PartDeleted { path: PathBuf },
}

/// A cheap, shareable handle to the worker, in the shape of
/// [`crate::media::Handle`] so the two subscriptions are installed the same way.
#[derive(Clone)]
pub struct Handle {
    commands: Sender<Command>,
    events: Arc<Mutex<Option<UnboundedReceiver<Event>>>>,
    /// Every command this handle dispatched, in order. Test-only: the app
    /// tests that assert *which* command a control sends read this instead of
    /// trying to observe the worker thread, which may be gone by then.
    #[cfg(test)]
    sent: Arc<Mutex<Vec<Command>>>,
    id: u64,
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("files_worker::Handle")
            .finish_non_exhaustive()
    }
}

impl std::hash::Hash for Handle {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl Handle {
    /// Start the worker thread.
    pub fn start() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let (commands, command_rx) = mpsc::channel::<Command>();
        let (event_tx, event_rx) = iced::futures::channel::mpsc::unbounded::<Event>();
        std::thread::Builder::new()
            .name("zr-files".into())
            .spawn(move || run(command_rx, event_tx))
            .expect("the files worker thread could not be started");
        Self {
            commands,
            events: Arc::new(Mutex::new(Some(event_rx))),
            #[cfg(test)]
            sent: Arc::new(Mutex::new(Vec::new())),
            id: NEXT.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// A handle for a test model: no worker thread, and a command channel
    /// whose receiver is already gone, so every send is a silent no-op the
    /// way a command after a meeting ends is.
    #[cfg(test)]
    pub(crate) fn detached() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let (commands, _unused_receiver) = mpsc::channel::<Command>();
        let (event_tx, event_rx) = iced::futures::channel::mpsc::unbounded::<Event>();
        drop(event_tx);
        Self {
            commands,
            events: Arc::new(Mutex::new(Some(event_rx))),
            sent: Arc::new(Mutex::new(Vec::new())),
            id: NEXT.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Send one command. A closed channel means the worker exited, which a
    /// shutdown does on purpose; a command after that is not an error.
    pub fn send(&self, command: Command) {
        #[cfg(test)]
        if let Ok(mut sent) = self.sent.lock() {
            sent.push(command.clone());
        }
        let _ = self.commands.send(command);
    }

    /// Every command this handle dispatched, in order. Test-only (see the
    /// `sent` field).
    #[cfg(test)]
    pub fn sent_commands(&self) -> Vec<Command> {
        self.sent
            .lock()
            .map(|sent| sent.clone())
            .unwrap_or_default()
    }
}

/// The subscription the app installs for the worker's answers.
pub fn subscription(handle: &Handle) -> iced::Subscription<Event> {
    iced::Subscription::run_with(handle.clone(), listen)
}

fn listen(handle: &Handle) -> impl Stream<Item = Event> + use<> {
    crate::stream_once::take_or_spent(handle.events.lock().expect("event receiver lock").take())
}

/// The worker thread: one command at a time until the channel closes or a
/// [`Command::Shutdown`] arrives. Dropping the state at the end removes every
/// running download's `.part` (see [`PartGuard`]).
fn run(commands: Receiver<Command>, events: UnboundedSender<Event>) {
    tracing::debug!("files worker started");
    let mut state = WorkerState::default();
    while let Ok(command) = commands.recv() {
        if !state.handle(command, &events) {
            break;
        }
    }
    tracing::debug!(
        downloads = state.downloads.len(),
        uploads = state.uploads.len(),
        "files worker stopped"
    );
}

/// One bound upload source: an open file and its length at bind time.
struct UploadSource {
    file: File,
    size: u64,
}

/// The receiving half of one download: the part file, the hash of what was
/// written, and how far it has got.
struct Download {
    part: PartGuard,
    hasher: Sha256,
    expected_sha256: [u8; 32],
    declared_size: u64,
    received: u64,
    next_chunk_idx: u32,
    /// Already-sanitised destination basename.
    name: String,
    dir: PathBuf,
}

/// Everything the worker thread owns between commands.
#[derive(Default)]
struct WorkerState {
    uploads: HashMap<u64, UploadSource>,
    downloads: HashMap<u64, Download>,
}

impl WorkerState {
    /// Apply one command; `false` asks the loop to exit.
    fn handle(&mut self, command: Command, events: &UnboundedSender<Event>) -> bool {
        match command {
            Command::OfferFile { path } => self.offer(path, events),
            Command::BindUpload { transfer_id, path } => {
                self.bind_upload(transfer_id, path, events)
            }
            Command::ServeChunk {
                transfer_id,
                chunk_idx,
            } => self.serve_chunk(transfer_id, chunk_idx, events),
            Command::StartDownload {
                transfer_id,
                file_id,
                sender_id,
                size,
                sha256,
                name,
                dir,
            } => self.start_download(
                transfer_id,
                file_id,
                sender_id,
                size,
                sha256,
                &name,
                dir,
                events,
            ),
            Command::WriteChunk {
                transfer_id,
                chunk_idx,
                is_final,
                data,
            } => self.write_chunk(transfer_id, chunk_idx, is_final, &data, events),
            Command::CancelDownload { transfer_id } => self.cancel_download(transfer_id, events),
            Command::CancelUpload { transfer_id } => {
                self.uploads.remove(&transfer_id);
            }
            Command::Shutdown => return false,
        }
        true
    }

    /// Hash one picked file and report its size and digest.
    fn offer(&mut self, path: PathBuf, events: &UnboundedSender<Event>) {
        match hash_file(&path) {
            Ok((sha256, size)) => {
                tracing::debug!(
                    path = %path.display(),
                    size,
                    sha = %sha_prefix(&sha256),
                    "file offer hashed"
                );
                let _ = events.unbounded_send(Event::OfferHashed { path, size, sha256 });
            }
            Err(reason) => {
                tracing::debug!(path = %path.display(), error = %reason, "file offer refused");
                let _ = events.unbounded_send(Event::OfferFailed { path, reason });
            }
        }
    }

    /// Open the source of a running upload.
    fn bind_upload(&mut self, transfer_id: u64, path: PathBuf, events: &UnboundedSender<Event>) {
        match File::open(&path) {
            Ok(file) => {
                let size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
                self.uploads
                    .insert(transfer_id, UploadSource { file, size });
                tracing::debug!(
                    transfer_id,
                    size,
                    path = %path.display(),
                    "upload source bound"
                );
            }
            Err(error) => {
                let _ = events.unbounded_send(Event::UploadFailed {
                    transfer_id,
                    reason: format!("cannot open {}: {error}", path.display()),
                });
            }
        }
    }

    /// Read one chunk of a bound upload.
    fn serve_chunk(&mut self, transfer_id: u64, chunk_idx: u32, events: &UnboundedSender<Event>) {
        let Some(upload) = self.uploads.get_mut(&transfer_id) else {
            return;
        };
        match read_upload_chunk(upload, chunk_idx) {
            Ok((is_final, data)) => {
                tracing::debug!(
                    transfer_id,
                    chunk_idx,
                    bytes = data.len(),
                    is_final,
                    "file chunk served"
                );
                let _ = events.unbounded_send(Event::ChunkReady {
                    transfer_id,
                    chunk_idx,
                    is_final,
                    data,
                });
                if is_final {
                    let _ = events.unbounded_send(Event::UploadDone { transfer_id });
                }
            }
            Err(reason) => {
                tracing::debug!(transfer_id, chunk_idx, error = %reason, "upload read failed");
                let _ = events.unbounded_send(Event::UploadFailed {
                    transfer_id,
                    reason,
                });
                self.uploads.remove(&transfer_id);
            }
        }
    }

    /// Create the part file of a download.
    #[allow(clippy::too_many_arguments)] // one value per wire field, mirrors the proto frame
    fn start_download(
        &mut self,
        transfer_id: u64,
        file_id: u64,
        sender_id: u64,
        size: u64,
        sha256: [u8; 32],
        name: &str,
        dir: PathBuf,
        events: &UnboundedSender<Event>,
    ) {
        // Defense in depth: the catalog already holds a sanitised name, but a
        // peer-chosen string is never trusted twice.
        let name = sanitize_filename(name);
        if let Err(error) = std::fs::create_dir_all(&dir) {
            let _ = events.unbounded_send(Event::DownloadFailed {
                transfer_id,
                reason: format!("cannot create {}: {error}", dir.display()),
                part_deleted: false,
            });
            return;
        }
        let part_path = dir.join(format!("{name}.{transfer_id}.part"));
        match PartGuard::create(&part_path) {
            Ok(part) => {
                self.downloads.insert(
                    transfer_id,
                    Download {
                        part,
                        hasher: Sha256::new(),
                        expected_sha256: sha256,
                        declared_size: size,
                        received: 0,
                        next_chunk_idx: 0,
                        name,
                        dir,
                    },
                );
                tracing::debug!(
                    transfer_id,
                    file_id,
                    sender_id,
                    size,
                    part = %part_path.display(),
                    "file download started"
                );
            }
            Err(error) => {
                let _ = events.unbounded_send(Event::DownloadFailed {
                    transfer_id,
                    reason: format!("cannot create {}: {error}", part_path.display()),
                    part_deleted: false,
                });
            }
        }
    }

    /// Append one received chunk, finalising the transfer on the last one.
    fn write_chunk(
        &mut self,
        transfer_id: u64,
        chunk_idx: u32,
        is_final: bool,
        data: &[u8],
        events: &UnboundedSender<Event>,
    ) {
        let Some(mut download) = self.downloads.remove(&transfer_id) else {
            return;
        };
        let mut failure: Option<String> = None;
        if chunk_idx != download.next_chunk_idx {
            failure = Some(format!(
                "out-of-order chunk {chunk_idx}, expected {}",
                download.next_chunk_idx
            ));
        } else if download.received.saturating_add(data.len() as u64) > download.declared_size {
            failure = Some("chunk past the declared size".to_string());
        } else if let Err(error) = download.part.write_all(data) {
            failure = Some(format!("write failed: {error}"));
        } else {
            download.hasher.update(data);
            download.received += data.len() as u64;
            download.next_chunk_idx += 1;
            let _ = events.unbounded_send(Event::DownloadProgress {
                transfer_id,
                received: download.received,
                total: download.declared_size,
            });
            if is_final {
                failure = finalize_download(transfer_id, &mut download, events);
                if failure.is_none() {
                    return;
                }
            }
        }
        match failure {
            Some(reason) => {
                tracing::debug!(transfer_id, error = %reason, "file download failed");
                let deleted = download.part.discard();
                let _ = events.unbounded_send(Event::DownloadFailed {
                    transfer_id,
                    reason,
                    part_deleted: deleted.is_some(),
                });
                if let Some(path) = deleted {
                    let _ = events.unbounded_send(Event::PartDeleted { path });
                }
            }
            None => {
                self.downloads.insert(transfer_id, download);
            }
        }
    }

    /// Abandon a download and remove its part file.
    fn cancel_download(&mut self, transfer_id: u64, events: &UnboundedSender<Event>) {
        let Some(download) = self.downloads.remove(&transfer_id) else {
            return;
        };
        let deleted = download.part.discard();
        tracing::debug!(
            transfer_id,
            part_deleted = deleted.is_some(),
            "file download cancelled"
        );
        if let Some(path) = deleted {
            let _ = events.unbounded_send(Event::PartDeleted { path });
        }
    }
}

/// Verify and install a completed download. `None` means the file was
/// renamed into place and [`Event::DownloadDone`] was reported; `Some(reason)`
/// leaves the part guard for the caller to discard.
fn finalize_download(
    transfer_id: u64,
    download: &mut Download,
    events: &UnboundedSender<Event>,
) -> Option<String> {
    if download.received != download.declared_size {
        return Some("the final chunk arrived before every byte did".to_string());
    }
    let digest = digest_of(download.hasher.clone());
    if download.expected_sha256 != [0u8; 32] && digest != download.expected_sha256 {
        return Some("checksum mismatch".to_string());
    }
    if let Err(error) = download.part.sync() {
        return Some(format!("sync failed: {error}"));
    }
    let final_path = match resolve_non_colliding_path(&download.dir, &download.name) {
        Ok(path) => path,
        Err(error) => return Some(format!("no free destination name: {error}")),
    };
    if let Err(error) = download.part.finish(&final_path) {
        return Some(format!("cannot save the file: {error}"));
    }
    tracing::debug!(
        transfer_id,
        saved = %final_path.display(),
        sha = %sha_prefix(&digest),
        "file download complete"
    );
    let _ = events.unbounded_send(Event::DownloadDone {
        transfer_id,
        saved_path: final_path,
        sha256: digest,
    });
    None
}

/// Read one chunk from an upload source: seek to the chunk's offset and read
/// exactly the bytes the file still has there, capped at [`FILE_CHUNK_SIZE`].
/// Returns the bytes and whether this was the file's last chunk.
fn read_upload_chunk(upload: &mut UploadSource, chunk_idx: u32) -> Result<(bool, Vec<u8>), String> {
    let offset = u64::from(chunk_idx) * u64::from(FILE_CHUNK_SIZE);
    if offset >= upload.size {
        return Err(format!("chunk {chunk_idx} is past the end of the file"));
    }
    upload
        .file
        .seek(SeekFrom::Start(offset))
        .map_err(|error| format!("seek failed: {error}"))?;
    let want = (upload.size - offset).min(u64::from(FILE_CHUNK_SIZE)) as usize;
    let mut data = vec![0u8; want];
    upload
        .file
        .read_exact(&mut data)
        .map_err(|error| format!("read failed: {error}"))?;
    Ok((offset + want as u64 >= upload.size, data))
}

/// Whether a file of `size` bytes is inside the transfer limits.
fn size_within_limits(size: u64) -> bool {
    (MIN_FILE_SIZE_BYTES..=MAX_FILE_SIZE_BYTES).contains(&size)
}

/// Stream `path` through SHA-256 in [`HASH_BLOCK_BYTES`] blocks. Returns the
/// digest and the size actually read; a file that changed while it was read
/// (the size moved under us) is an error rather than an offer of stale bytes.
fn hash_file(path: &Path) -> Result<([u8; 32], u64), String> {
    let mut file = File::open(path).map_err(|error| format!("cannot open the file: {error}"))?;
    let size = file
        .metadata()
        .map_err(|error| format!("cannot read the file's metadata: {error}"))?
        .len();
    if !size_within_limits(size) {
        return Err(format!(
            "a file of {size} bytes cannot be transferred ({}..={})",
            MIN_FILE_SIZE_BYTES, MAX_FILE_SIZE_BYTES
        ));
    }
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; HASH_BLOCK_BYTES];
    let mut read_total = 0u64;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("read failed: {error}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        read_total += read as u64;
    }
    if read_total != size {
        return Err("the file changed while it was being read".to_string());
    }
    Ok((digest_of(hasher), size))
}

/// The 32-byte digest of a finished hasher.
fn digest_of(hasher: Sha256) -> [u8; 32] {
    let hashed = hasher.finalize();
    let mut digest = [0u8; 32];
    digest.copy_from_slice(&hashed);
    digest
}

/// The first four digest bytes as hex, for a log line that names a transfer
/// without printing the whole digest.
fn sha_prefix(sha256: &[u8; 32]) -> String {
    sha256
        .iter()
        .take(4)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The MIME type guessed from a file name's extension; empty when unknown,
/// which the wire allows (an offer may carry no type).
pub fn mime_for_name(name: &str) -> &'static str {
    let extension = match name.rsplit_once('.') {
        Some((_, extension)) => extension.to_ascii_lowercase(),
        None => return "",
    };
    match extension.as_str() {
        "pdf" => "application/pdf",
        "txt" | "md" | "log" => "text/plain",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "json" => "application/json",
        "zip" => "application/zip",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        _ => "",
    }
}

/// The folder a download is saved in: `OPENROOM_DOWNLOAD_DIR` when set,
/// else `Downloads/OpenRoom` under the user's profile.
pub fn download_dir() -> PathBuf {
    let env_override = std::env::var_os("OPENROOM_DOWNLOAD_DIR");
    // Windows sets USERPROFILE; Unix-style hosts set HOME. Trying both keeps
    // the helper honest on either without a cfg in the product path.
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    download_dir_from(env_override.as_deref(), home.as_deref())
}

/// The pure half of [`download_dir`], so the precedence is testable without
/// the process environment: a non-empty override wins outright; otherwise the
/// profile's `Downloads/OpenRoom`. With neither, the relative
/// `Downloads/OpenRoom` (the current directory), never an absolute guess.
///
/// On Windows `%USERPROFILE%\Downloads` may be OneDrive-redirected: the value
/// is used as given (a reparse point resolves at file creation), never
/// canonicalised here.
pub fn download_dir_from(
    env_override: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> PathBuf {
    if let Some(dir) = env_override.filter(|value| !value.is_empty()) {
        return Path::new(dir).to_path_buf();
    }
    let base = home
        .map(|home| Path::new(home).to_path_buf())
        .unwrap_or_default();
    base.join("Downloads").join("OpenRoom")
}

/// A `.part` file that removes itself on every path that does not complete:
/// an explicit [`Self::discard`], a dropped guard (worker exit, panic), or a
/// failed finalize. After [`Self::finish`] renamed it, the guard is inert.
struct PartGuard {
    path: PathBuf,
    file: Option<File>,
    finalized: bool,
}

impl PartGuard {
    /// Create (or truncate) the part file at `path`.
    fn create(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            file: Some(file),
            finalized: false,
        })
    }

    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        let Some(file) = &mut self.file else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the part file is already closed",
            ));
        };
        file.write_all(data)?;
        // "fsync-ish": every chunk reaches the OS cache now; only the final
        // rename pays for a real sync_all.
        file.flush()
    }

    /// Flush and sync the file before it is renamed into place.
    fn sync(&mut self) -> io::Result<()> {
        if let Some(file) = &mut self.file {
            file.flush()?;
            file.sync_all()?;
        }
        Ok(())
    }

    /// Sync, close and rename onto `final_path`; the guard then removes
    /// nothing.
    fn finish(&mut self, final_path: &Path) -> io::Result<()> {
        self.sync()?;
        self.file.take();
        std::fs::rename(&self.path, final_path)?;
        self.finalized = true;
        Ok(())
    }

    /// Remove the part file now, returning its path when it is gone.
    fn discard(mut self) -> Option<PathBuf> {
        self.file.take();
        let removed = match std::fs::remove_file(&self.path) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => true,
            Err(error) => {
                tracing::warn!(
                    path = %self.path.display(),
                    error = %error,
                    "cannot remove a part file"
                );
                false
            }
        };
        self.finalized = true;
        // Cloned, not moved: the guard implements Drop, so its fields cannot
        // be moved out; the Drop then sees `finalized` and touches nothing.
        removed.then(|| self.path.clone())
    }
}

impl Drop for PartGuard {
    fn drop(&mut self) {
        if self.finalized {
            return;
        }
        self.file.take();
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

    /// A unique directory under the storage temp dir, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let serial = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "openroom-files-worker-{tag}-{}-{serial}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn entries(&self) -> Vec<String> {
            let mut entries: Vec<String> = std::fs::read_dir(&self.0)
                .expect("read temp dir")
                .map(|entry| {
                    entry
                        .expect("dir entry")
                        .file_name()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
            entries.sort();
            entries
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The payload every test file is built from: varied bytes so a hash test
    /// is not passing on a constant.
    fn payload(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| seed.wrapping_add((i % 251) as u8))
            .collect()
    }

    fn sha_of(data: &[u8]) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(data);
        digest_of(hasher)
    }

    /// Run `commands` through a fresh worker state and collect every event.
    fn drive(commands: Vec<Command>) -> Vec<Event> {
        let (event_tx, mut event_rx) = iced::futures::channel::mpsc::unbounded::<Event>();
        let mut state = WorkerState::default();
        for command in commands {
            state.handle(command, &event_tx);
        }
        std::iter::from_fn(|| event_rx.try_recv().ok()).collect()
    }

    #[test]
    fn size_limits_match_the_wire_contract() {
        assert!(!size_within_limits(0));
        assert!(size_within_limits(MIN_FILE_SIZE_BYTES));
        assert!(size_within_limits(1024));
        assert!(size_within_limits(MAX_FILE_SIZE_BYTES));
        assert!(!size_within_limits(MAX_FILE_SIZE_BYTES + 1));
    }

    #[test]
    fn download_dir_prefers_the_override_and_defaults_to_the_profile() {
        use std::ffi::OsStr;
        let override_dir = OsStr::new("D:\\incoming");
        let home = OsStr::new("C:\\Users\\An");
        assert_eq!(
            download_dir_from(Some(override_dir), Some(home)),
            PathBuf::from("D:\\incoming")
        );
        // An empty override is "unset", exactly as an empty env var reads.
        assert_eq!(
            download_dir_from(Some(OsStr::new("")), Some(home)),
            PathBuf::from("C:\\Users\\An")
                .join("Downloads")
                .join("OpenRoom")
        );
        // No override, no profile: a relative default, never an absolute guess.
        assert_eq!(
            download_dir_from(None, None),
            PathBuf::from("Downloads").join("OpenRoom")
        );
    }

    #[test]
    fn mime_types_come_from_the_extension_and_unknown_is_empty() {
        assert_eq!(mime_for_name("report.pdf"), "application/pdf");
        assert_eq!(mime_for_name("NOTES.MD"), "text/plain");
        assert_eq!(mime_for_name("photo.PNG"), "image/png");
        assert_eq!(mime_for_name("archive.tar.gz"), "");
        assert_eq!(mime_for_name("no-extension"), "");
        assert_eq!(mime_for_name(".bashrc"), "");
        // Every guessed type fits the wire's MIME cap.
        for name in ["a.pdf", "a.png", "a.docx", "a.mp4"] {
            assert!(mime_for_name(name).len() <= openroom_proto::files::MAX_MIME_BYTES);
        }
    }

    #[test]
    fn hashing_streams_the_file_in_blocks() {
        let dir = TempDir::new("hash");
        let data = payload(HASH_BLOCK_BYTES * 2 + 123, 7);
        let path = dir.path().join("big.bin");
        std::fs::write(&path, &data).expect("write");
        let (digest, size) = hash_file(&path).expect("hash");
        assert_eq!(size, data.len() as u64);
        assert_eq!(digest, sha_of(&data));
    }

    #[test]
    fn an_empty_or_missing_file_is_refused_as_an_offer() {
        let dir = TempDir::new("offer-refused");
        let empty = dir.path().join("empty.bin");
        std::fs::write(&empty, b"").expect("write");
        let events = drive(vec![Command::OfferFile {
            path: empty.clone(),
        }]);
        assert!(matches!(
            events.as_slice(),
            [Event::OfferFailed { path, .. }] if path == &empty
        ));
        let missing = dir.path().join("missing.bin");
        let events = drive(vec![Command::OfferFile {
            path: missing.clone(),
        }]);
        assert!(matches!(
            events.as_slice(),
            [Event::OfferFailed { path, .. }] if path == &missing
        ));
    }

    #[test]
    fn an_offer_reports_its_size_and_digest() {
        let dir = TempDir::new("offer");
        let data = payload(1000, 3);
        let path = dir.path().join("report.pdf");
        std::fs::write(&path, &data).expect("write");
        let events = drive(vec![Command::OfferFile { path: path.clone() }]);
        assert_eq!(
            events,
            vec![Event::OfferHashed {
                path,
                size: 1000,
                sha256: sha_of(&data),
            }]
        );
    }

    #[test]
    fn serving_reads_32k_chunks_and_flags_the_last_one() {
        let dir = TempDir::new("serve");
        let data = payload(FILE_CHUNK_SIZE as usize + 5, 9);
        let path = dir.path().join("chunky.bin");
        std::fs::write(&path, &data).expect("write");
        let events = drive(vec![
            Command::BindUpload {
                transfer_id: 7,
                path,
            },
            Command::ServeChunk {
                transfer_id: 7,
                chunk_idx: 0,
            },
            Command::ServeChunk {
                transfer_id: 7,
                chunk_idx: 1,
            },
        ]);
        match events.as_slice() {
            [
                Event::ChunkReady {
                    chunk_idx: 0,
                    is_final: false,
                    data: first,
                    ..
                },
                Event::ChunkReady {
                    chunk_idx: 1,
                    is_final: true,
                    data: tail,
                    ..
                },
                Event::UploadDone { transfer_id: 7 },
            ] => {
                assert_eq!(first.len(), FILE_CHUNK_SIZE as usize);
                assert_eq!(first.as_slice(), &data[..FILE_CHUNK_SIZE as usize]);
                assert_eq!(tail.as_slice(), &data[FILE_CHUNK_SIZE as usize..]);
            }
            other => panic!("unexpected events: {other:?}"),
        }
    }

    #[test]
    fn serving_past_the_end_fails_the_upload() {
        let dir = TempDir::new("serve-past-end");
        let path = dir.path().join("small.bin");
        std::fs::write(&path, payload(10, 1)).expect("write");
        let events = drive(vec![
            Command::BindUpload {
                transfer_id: 3,
                path,
            },
            Command::ServeChunk {
                transfer_id: 3,
                chunk_idx: 9,
            },
        ]);
        assert!(matches!(
            events.as_slice(),
            [Event::UploadFailed { transfer_id: 3, .. }]
        ));
    }

    #[test]
    fn a_download_writes_verifies_and_renames_into_place() {
        let dir = TempDir::new("download");
        let data = payload(FILE_CHUNK_SIZE as usize + 10, 5);
        let sha = sha_of(&data);
        let saved_dir = dir.path().to_path_buf();
        let commands = vec![
            Command::StartDownload {
                transfer_id: 11,
                file_id: 1,
                sender_id: 2,
                size: data.len() as u64,
                sha256: sha,
                name: "report.pdf".to_string(),
                dir: saved_dir.clone(),
            },
            Command::WriteChunk {
                transfer_id: 11,
                chunk_idx: 0,
                is_final: false,
                data: data[..FILE_CHUNK_SIZE as usize].to_vec(),
            },
            Command::WriteChunk {
                transfer_id: 11,
                chunk_idx: 1,
                is_final: true,
                data: data[FILE_CHUNK_SIZE as usize..].to_vec(),
            },
        ];
        let events = drive(commands);
        let saved = events
            .iter()
            .find_map(|event| match event {
                Event::DownloadDone {
                    saved_path, sha256, ..
                } => Some((saved_path.clone(), *sha256)),
                _ => None,
            })
            .expect("no DownloadDone");
        assert_eq!(saved.0, saved_dir.join("report.pdf"));
        assert_eq!(saved.1, sha);
        assert_eq!(std::fs::read(&saved.0).expect("read"), data);
        // The part is gone; only the finished file remains.
        assert_eq!(dir.entries(), vec!["report.pdf".to_string()]);
        // Progress was reported per chunk, ending at the full size.
        let progress: Vec<u64> = events
            .iter()
            .filter_map(|event| match event {
                Event::DownloadProgress { received, .. } => Some(*received),
                _ => None,
            })
            .collect();
        assert_eq!(progress.last(), Some(&(data.len() as u64)));
    }

    #[test]
    fn a_download_with_the_wrong_digest_fails_and_deletes_the_part() {
        let dir = TempDir::new("download-mismatch");
        let data = payload(64, 2);
        let events = drive(vec![
            Command::StartDownload {
                transfer_id: 12,
                file_id: 2,
                sender_id: 3,
                size: data.len() as u64,
                sha256: [0xEE; 32],
                name: "bad.bin".to_string(),
                dir: dir.path().to_path_buf(),
            },
            Command::WriteChunk {
                transfer_id: 12,
                chunk_idx: 0,
                is_final: true,
                data,
            },
        ]);
        assert!(events.iter().any(|event| matches!(
            event,
            Event::DownloadFailed {
                transfer_id: 12,
                part_deleted: true,
                ..
            }
        )));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::PartDeleted { .. })),
            "no PartDeleted: {events:?}"
        );
        assert!(
            dir.entries().is_empty(),
            "the part survived: {:?}",
            dir.entries()
        );
    }

    #[test]
    fn cancelling_a_download_deletes_the_part() {
        let dir = TempDir::new("download-cancel");
        let data = payload(100, 4);
        let events = drive(vec![
            Command::StartDownload {
                transfer_id: 13,
                file_id: 3,
                sender_id: 4,
                size: data.len() as u64,
                sha256: sha_of(&data),
                name: "cancelled.bin".to_string(),
                dir: dir.path().to_path_buf(),
            },
            Command::WriteChunk {
                transfer_id: 13,
                chunk_idx: 0,
                is_final: false,
                data: data[..50].to_vec(),
            },
            Command::CancelDownload { transfer_id: 13 },
        ]);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::PartDeleted { .. }))
        );
        assert!(
            dir.entries().is_empty(),
            "the part survived: {:?}",
            dir.entries()
        );
    }

    #[test]
    fn an_out_of_order_chunk_fails_the_download_and_cleans_up() {
        let dir = TempDir::new("download-order");
        let data = payload(100, 6);
        let events = drive(vec![
            Command::StartDownload {
                transfer_id: 14,
                file_id: 4,
                sender_id: 5,
                size: data.len() as u64,
                sha256: sha_of(&data),
                name: "ordered.bin".to_string(),
                dir: dir.path().to_path_buf(),
            },
            Command::WriteChunk {
                transfer_id: 14,
                chunk_idx: 1,
                is_final: false,
                data: data[..50].to_vec(),
            },
        ]);
        assert!(events.iter().any(|event| matches!(
            event,
            Event::DownloadFailed {
                transfer_id: 14,
                part_deleted: true,
                ..
            }
        )));
        assert!(dir.entries().is_empty());
    }

    #[test]
    fn dropping_a_part_guard_removes_the_file() {
        let dir = TempDir::new("guard-drop");
        let path = dir.path().join("x.part");
        {
            let mut guard = PartGuard::create(&path).expect("create");
            guard.write_all(b"bytes").expect("write");
            assert!(path.exists());
        }
        assert!(!path.exists(), "the guard's drop left the part file");
    }
}
