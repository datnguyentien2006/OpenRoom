//! Stopping the meeting on the way out of the process: Ctrl-C, and the window
//! close the app handles itself.
//!
//! F8's third arm. A meeting's camera lives on the media thread as a
//! [`CameraSupervisor`](../../openroom_client_media/camera_supervisor/struct.CameraSupervisor.html),
//! whose own shutdown is bounded: a device stuck inside a `frame()` pull is
//! detached and reported `Shutdown::TimedOut` rather than waited on forever, so
//! nothing here can block a leave past that bound. What this module adds is the
//! way to *reach* that shutdown from outside the thread when the process is
//! ending — a terminal Ctrl-C, whose default action would otherwise kill the
//! process with the device still open and the media thread's tail unrun.
//!
//! The interruption itself is handled in `openroom-client-media::record`'s guard
//! (on unix a self-pipe, whose write is the one piece of work that is
//! async-signal-safe; on Windows a console control handler); this module
//! registers the action that guard runs — stop the media thread and wait,
//! bounded, for the camera to close — and exposes the same action to the
//! window-close path, which reaches it through
//! [`app::Message::CloseRequested`](crate::app::Message::CloseRequested).

use std::sync::Mutex;
use std::time::Duration;

use crate::camera::SHUTDOWN_BOUND;
use crate::media::{Command, Handle};

/// The meeting's media handle, so an abrupt exit can stop it. `None` outside a
/// meeting, and `None` again after a clean leave (the thread was already told to
/// stop, and a second stop must not be sent to a thread that is gone).
static LIVE: Mutex<Option<Handle>> = Mutex::new(None);

fn live_slot() -> std::sync::MutexGuard<'static, Option<Handle>> {
    // A panic while a lock is held leaves it poisoned; the value inside is still
    // valid (an `Option<Handle>`), so recover it rather than propagate.
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Register the meeting's media handle for the exit paths. Called from
/// [`crate::app`] when the media thread starts.
pub fn register(handle: &Handle) {
    *live_slot() = Some(handle.clone());
}

/// Forget the handle: a clean leave already told the thread to stop.
pub fn clear() {
    *live_slot() = None;
}

/// Stop the meeting's media thread and wait, bounded, for it to close its camera.
///
/// The bound is the camera's own [`SHUTDOWN_BOUND`] plus a margin for the thread
/// to reach its shutdown. A healthy device closes well inside it; a hung pull is
/// detached at the camera's bound, so this returns instead of blocking an exit
/// past it.
pub fn stop_meeting() {
    if let Some(handle) = live_slot().take() {
        handle.send(Command::Stop);
        handle.wait_stopped(SHUTDOWN_BOUND + Duration::from_millis(200));
    }
}

/// Arm the process-wide exit guard and register this module's stop action.
///
/// Called once at startup. The guard is `openroom-client-media`'s process
/// interruption hook — a self-pipe SIGINT/SIGTERM handler on unix, a
/// `SetConsoleCtrlHandler` on Windows — which on an interrupt runs the
/// registered action and exits 130, so a Ctrl-C in a meeting closes the camera
/// the same way a leave does. The window close is a third path to the same
/// action, independent of the platform.
pub fn install_exit_guard() {
    openroom_client_media::record::set_exit_action(Box::new(stop_meeting));
    openroom_client_media::record::arm_signal_guard();
}
