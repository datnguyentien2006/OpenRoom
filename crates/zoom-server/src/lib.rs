//! The Zoom-Rust server.
//!
//! One [`Server`] owns the store and the set of live sessions. Each connection
//! is handled on its own thread: a reader thread decodes requests and dispatches
//! them, while a writer thread drains a channel that carries both the replies
//! and the events pushed by *other* sessions. That split is what lets a client
//! receive a chat message while it is idle waiting for its own reply.

mod dispatch;
mod session;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use zoom_core::clock::{Clock, SystemClock};
use zoom_proto::Frame;
use zoom_store::Store;
use zoom_transport::{memory_pair, MemoryTransport, Transport};

use session::Session;

/// Shared server state behind one lock.
pub(crate) struct State {
    pub(crate) store: Store,
    pub(crate) sessions: std::collections::HashMap<u64, Session>,
}

pub(crate) struct Inner {
    pub(crate) state: Mutex<State>,
    pub(crate) clock: Arc<dyn Clock>,
    next_session: AtomicU64,
    persistence: Option<PathBuf>,
    next_token: AtomicU64,
}

/// The server. Cheap to clone: every clone shares the same state.
#[derive(Clone)]
pub struct Server {
    inner: Arc<Inner>,
}

impl Default for Server {
    fn default() -> Self {
        Self::new()
    }
}

impl Server {
    /// A server with the system clock and no persistence.
    pub fn new() -> Server {
        Server::with_clock(Arc::new(SystemClock))
    }

    pub fn with_clock(clock: Arc<dyn Clock>) -> Server {
        Server {
            inner: Arc::new(Inner {
                state: Mutex::new(State {
                    store: Store::new(),
                    sessions: std::collections::HashMap::new(),
                }),
                clock,
                next_session: AtomicU64::new(1),
                persistence: None,
                next_token: AtomicU64::new(1),
            }),
        }
    }

    /// A server that loads its store from `path` on construction and can be
    /// saved back with [`Server::save`].
    pub fn open(path: impl Into<PathBuf>) -> Server {
        let path = path.into();
        let store = Store::load_from(&path).unwrap_or_else(|e| {
            panic!("cannot load the store at {}: {e}", path.display());
        });
        let mut server = Server::new();
        {
            let inner = Arc::get_mut(&mut server.inner).expect("freshly built");
            inner.state.lock().expect("unpoisoned").store = store;
            inner.persistence = Some(path);
        }
        server
    }

    /// Write the current store back to the file it was opened from.
    pub fn save(&self) -> std::io::Result<()> {
        let inner = &self.inner;
        let path = inner
            .persistence
            .as_ref()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::Other, "no store file configured"))?;
        let state = lock(&inner.state);
        state.store.save_to(path)
    }

    /// Handle one connection on a new thread.
    pub fn attach(&self, transport: Box<dyn Transport>) {
        let id = self.inner.next_session.fetch_add(1, Ordering::SeqCst);
        let server = self.clone();
        std::thread::spawn(move || server.serve_connection(id, transport));
    }

    /// Bind `addr` and serve every accepted connection on its own thread.
    /// Returns the address actually bound, which matters when the caller asked
    /// for port 0 and the operating system chose the port.
    pub fn listen(&self, addr: impl std::net::ToSocketAddrs) -> std::io::Result<std::net::SocketAddr> {
        let listener = std::net::TcpListener::bind(addr)?;
        let local = listener.local_addr()?;
        let server = self.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(stream) => {
                        server.attach(Box::new(zoom_transport::TcpTransport::new(stream)));
                    }
                    // One failed accept (a peer that vanished mid-handshake) is
                    // not a reason to stop serving everyone else.
                    Err(_) => continue,
                }
            }
        });
        Ok(local)
    }

    /// Create an in-process client end wired to this server. Used by the tests
    /// and by the CLI's local mode.
    pub fn connect_local(&self) -> MemoryTransport {
        let (client, server_end) = memory_pair();
        self.attach(Box::new(server_end));
        client
    }

    /// A snapshot of the store, for a caller that holds the server directly.
    pub fn snapshot(&self) -> Store {
        lock(&self.inner.state).store.clone()
    }

    /// Number of live sessions. Useful in tests.
    pub fn session_count(&self) -> usize {
        lock(&self.inner.state).sessions.len()
    }

    pub(crate) fn next_token(&self) -> u64 {
        self.inner.next_token.fetch_add(1, Ordering::SeqCst)
    }

    fn serve_connection(&self, id: u64, transport: Box<dyn Transport>) {
        let (mut source, mut sink) = transport.split();
        let (tx, rx) = std::sync::mpsc::channel::<Frame>();

        // The writer thread owns the sink so the reader can push replies and
        // any other session can push events, all through one serialised path.
        let writer = std::thread::spawn(move || {
            while let Ok(frame) = rx.recv() {
                if sink.send(&frame).is_err() {
                    break;
                }
            }
        });

        {
            let mut state = lock(&self.inner.state);
            state.sessions.insert(id, Session::new(tx.clone()));
        }

        loop {
            match source.recv() {
                Ok(Some(Frame::Request(request))) => {
                    let closing = matches!(request.method, zoom_proto::Method::Goodbye);
                    let reply = self.dispatch(id, request);
                    if tx.send(Frame::Reply(reply)).is_err() {
                        break;
                    }
                    if closing {
                        break;
                    }
                }
                // A stray reply or event from a client is ignored: the protocol
                // is one-way per direction.
                Ok(Some(_)) => continue,
                Ok(None) | Err(_) => break,
            }
        }

        // Depart cleanly: leave every meeting this session had joined.
        self.close_session(id);
        drop(tx);
        let _ = writer.join();
    }

    /// Mark the session's participant left in each meeting it had joined, then
    /// drop the session.
    fn close_session(&self, id: u64) {
        use zoom_core::participant::ParticipationState;
        let mut state = lock(&self.inner.state);
        let sender = match state.sessions.get(&id) {
            Some(session) => session.sender_id(id).as_str().to_string(),
            None => return,
        };
        let joined: Vec<zoom_core::id::MeetingNumber> = state
            .sessions
            .get(&id)
            .map(|s| s.joined.iter().copied().collect())
            .unwrap_or_default();
        for number in joined {
            if let Some(roster) = state.store.roster_mut(number) {
                for p in roster.iter_mut() {
                    if p.state == ParticipationState::Joined
                        && p.user.as_ref().map(|u| u.as_str()) == Some(sender.as_str())
                    {
                        p.state = ParticipationState::Left;
                    }
                }
            }
        }
        state.sessions.remove(&id);
    }
}

/// Lock a mutex, tolerating a poisoned lock rather than propagating a panic
/// that a single bad request should not cause.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}
