//! The network worker: one thread, one blocking call at a time, no executor.
//!
//! The UI never opens a socket. [`Handle::spawn`] starts a thread that owns a
//! `openroom-client-core` [`Api`], waits on a `std::sync::mpsc` channel for
//! commands, and answers on a `futures` channel that iced streams into the
//! message queue. That gives three properties the ADR asks for:
//!
//! - **A stalled socket cannot stall a frame.** The UI posts a command and
//!   returns; the answer arrives as a message.
//! - **No async runtime.** The thread blocks on `recv`, then on a socket. The
//!   only futures in the app are the channel that wakes iced.
//! - **Every failure is a value.** A refused join carries the server's own
//!   sentence ([`openroom_client_core::join::JoinFailure`]); a dead socket carries
//!   the transport error. Neither becomes a panic or a silent no-op.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};

use iced::futures::Stream;
use iced::futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use openroom_client_core::http::{Api, ApiError, TcpTransport, TransportError};
use openroom_client_core::join::JoinFailure;
use openroom_client_core::secret::Secret;
use openroom_proto::api::{CreateRoom, Issued, JoinRoom, Mode, SharePolicy};

/// What the UI asks the worker to do. One variant per call the M1 screens make.
#[derive(Debug)]
pub enum Command {
    /// `GET /api/mode`, at boot and on "try again".
    Mode,
    /// `POST /api/rooms` — the welcome screen's create button. The `u64` is
    /// the app's join sequence for this request, echoed on the answer so a
    /// reply to a request the user has since abandoned can be recognised
    /// and dropped.
    Create(u64, CreateRoom),
    /// `POST /api/rooms/{id}/join`.
    Join {
        seq: u64,
        room_id: String,
        body: JoinRoom,
    },
    /// A host/co-host moderation call. The credential is carried as a
    /// [`Secret`], so the derived `Debug` on this enum redacts it instead of
    /// printing the bytes.
    Moderate {
        room_id: String,
        token: Secret,
        action: ModAction,
    },
}

/// One host/co-host moderation action. Each variant maps to one HTTP route in
/// `openroom-http`; the room's own fan-out is the state the UI follows, so this is
/// carried mainly so a refusal can be shown to the moderator.
#[derive(Clone, Debug)]
pub enum ModAction {
    /// `POST /lock` - lock or unlock the room.
    Lock(bool),
    /// `POST /mute` - force a participant's microphone down.
    Mute(String),
    /// `POST /release` - lift a host mute.
    Release(String),
    /// `POST /remove` - remove a participant.
    Remove(String),
    /// `POST /host` - transfer the host role.
    MakeHost(String),
    /// `POST /co-host` - appoint or revoke a co-host.
    MakeCoHost {
        participant_id: String,
        co_host: bool,
    },
    /// `POST /share-policy` - narrow or reopen who may share.
    SharePolicy(SharePolicy),
    /// `POST /stop-share` - end a presenter's share, naming them: a moderator
    /// stopping someone else's share.
    StopShare(String),
}

/// What came back.
#[derive(Clone, Debug)]
pub enum Event {
    Mode(Result<Mode, ApiError>),
    Created(u64, Result<Issued, ApiError>),
    Joined(u64, Result<Issued, ApiError>),
    /// A moderation call's answer. A success needs no UI of its own, because the
    /// room fans the resulting state change back out; a refusal is shown to the
    /// moderator as one line on the meeting screen.
    Moderated(Result<(), ApiError>),
}

/// A cheap, shareable handle to the worker.
///
/// The `id` is what iced hashes to decide whether a subscription is the same
/// one it already runs; it is deliberately *not* derived from the fields, so
/// cloning the handle cannot restart the stream.
#[derive(Clone)]
pub struct Handle {
    commands: Sender<Command>,
    events: Arc<std::sync::Mutex<Option<UnboundedReceiver<Event>>>>,
    id: u64,
    base: String,
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("net::Handle")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl std::hash::Hash for Handle {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl Handle {
    /// Start the worker against `base` (`http://host:port[/prefix]`).
    ///
    /// A base URL this client cannot speak (https in M1, no host, a bad port) is
    /// refused here rather than at the first request: the welcome screen can
    /// then say why instead of failing on every button.
    pub fn spawn(base: &str) -> Result<Self, TransportError> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let transport = TcpTransport::parse(base)?;

        let (command_tx, command_rx) = mpsc::channel::<Command>();
        let (event_tx, event_rx) = iced::futures::channel::mpsc::unbounded::<Event>();

        std::thread::Builder::new()
            .name("zr-net".into())
            .spawn(move || run(transport, command_rx, event_tx))
            .expect("the signalling thread could not be started");

        Ok(Self {
            commands: command_tx,
            events: Arc::new(std::sync::Mutex::new(Some(event_rx))),
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            base: base.to_string(),
        })
    }

    /// The deployment this handle talks to, for the footer that tells a user
    /// which server they are on.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// Post a command. Fails only if the worker thread is gone, which cannot
    /// happen while this handle is alive.
    pub fn send(&self, command: Command) {
        if self.commands.send(command).is_err() {
            debug_assert!(
                false,
                "the signalling thread exited while the UI is running"
            );
        }
    }
    /// Take the answer stream once, without iced.
    ///
    /// [`subscription`] is the real caller; the end-to-end test takes the same
    /// receiver directly because it has no event loop to install a recipe into.
    /// Same single-consumer rule either way: whoever takes it first owns it.
    #[cfg(test)]
    pub(crate) fn take_events(&self) -> Option<UnboundedReceiver<Event>> {
        self.events.lock().expect("event receiver lock").take()
    }
}

/// The stream of answers, for `Subscription::run_with`.
///
/// iced calls this builder once for the lifetime of the recipe, which is the
/// process: the app always includes this subscription. A second call would find
/// an empty receiver and yield nothing, so it yields an empty stream rather than
/// panicking — but a test asserts the app builds one handle at boot.
fn listen(handle: &Handle) -> impl Stream<Item = Event> + use<> {
    crate::stream_once::take_or_spent(handle.events.lock().expect("event receiver lock").take())
}

/// The subscription the app installs once, at boot.
pub fn subscription(handle: &Handle) -> iced::Subscription<Event> {
    iced::Subscription::run_with(handle.clone(), listen)
}

fn run(
    mut transport: TcpTransport,
    commands: mpsc::Receiver<Command>,
    events: UnboundedSender<Event>,
) {
    // The transport is cloned per call by `Api`; a failing `request` does not
    // poison it, so one instance serves every command.
    transport = transport.with_timeout(std::time::Duration::from_secs(10));
    let api = Api::new(transport);

    while let Ok(command) = commands.recv() {
        let event = match command {
            Command::Mode => Event::Mode(api.mode()),
            Command::Create(seq, request) => Event::Created(seq, api.create(&request)),
            Command::Join { seq, room_id, body } => Event::Joined(seq, api.join(&room_id, &body)),
            Command::Moderate {
                room_id,
                token: credential,
                action,
            } => {
                let result = match &action {
                    ModAction::Lock(locked) => api.set_locked(&room_id, &credential, *locked),
                    ModAction::Mute(id) => api.mute(&room_id, &credential, id),
                    ModAction::Release(id) => api.release(&room_id, &credential, id),
                    ModAction::Remove(id) => api.remove(&room_id, &credential, id),
                    ModAction::MakeHost(id) => api.set_host(&room_id, &credential, id),
                    ModAction::MakeCoHost {
                        participant_id,
                        co_host,
                    } => api.set_co_host(&room_id, &credential, participant_id, *co_host),
                    ModAction::SharePolicy(policy) => {
                        api.set_share_policy(&room_id, &credential, *policy)
                    }
                    ModAction::StopShare(id) => api.stop_share(&room_id, &credential, id),
                };
                Event::Moderated(result)
            }
        };
        if events.unbounded_send(event).is_err() {
            // The subscription is gone: nothing will ever read another answer.
            return;
        }
    }
}

/// What a screen says about a failed call.
///
/// A refusal already carries the server's sentence; the screens show
/// `JoinFailure::code()` as the heading and the sentence as the detail, so this
/// helper only decides between "the server said no" and "nothing answered".
pub fn describe(error: &ApiError) -> JoinFailure {
    match error {
        ApiError::Transport(TransportError::Connect(_))
        | ApiError::Transport(TransportError::Io(_))
        | ApiError::Transport(TransportError::Malformed(_))
        | ApiError::Transport(TransportError::Unsupported(_)) => {
            JoinFailure::Network(error.to_string())
        }
        ApiError::Refused(failure) => failure.clone(),
        ApiError::Decode(detail) => JoinFailure::Refused {
            server_says: detail.clone(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_https_base_is_refused_before_the_window_opens() {
        let error = Handle::spawn("https://meet.example").unwrap_err();
        assert!(matches!(error, TransportError::Unsupported(_)));
    }

    #[test]
    fn a_transport_failure_becomes_a_retryable_client_failure() {
        let failure = describe(&ApiError::Transport(TransportError::Connect(
            "127.0.0.1:1: refused".into(),
        )));
        assert!(failure.is_retryable());
        assert_eq!(failure.code(), "join.network");
    }

    #[test]
    fn a_refusal_keeps_its_class_through_the_worker_boundary() {
        let failure = describe(&ApiError::Refused(JoinFailure::Locked {
            server_says: "the room is locked".into(),
        }));
        assert_eq!(failure.code(), "join.locked");
    }
}
