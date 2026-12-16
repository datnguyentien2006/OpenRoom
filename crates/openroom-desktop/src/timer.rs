//! A one-shot delay, delivered as a subscription.
//!
//! iced's executor here is the thread-pool backend, whose `iced::time` module is
//! empty — there is no `every` and no `sleep` (checked: `iced_futures` 0.14.0
//! `backend/native/thread_pool.rs`, `pub mod time {}`). The app has no async
//! runtime by decision, so the two clocks it needs are plain threads behind
//! `Subscription::run_with`: [`crate::grid::Ticker`] for the meeting's frame
//! rate, and this one for the copy button's two-second "Copied" label.
//!
//! The delay is started once, in `update`, and stored in the model: a
//! subscription builder runs on every frame, so a thread spawned there would be
//! one thread per frame. The recipe is keyed on the delay's `id`, so iced starts
//! the stream once and keeps it until the model drops the delay.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iced::Subscription;
use iced::futures::Stream;
use iced::futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};

/// A delay that fires exactly once, `after` from when it was started.
#[derive(Clone)]
pub struct Delay {
    id: u64,
    receiver: Arc<Mutex<Option<UnboundedReceiver<Instant>>>>,
}

impl std::fmt::Debug for Delay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Delay").field("id", &self.id).finish()
    }
}

impl std::hash::Hash for Delay {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl Delay {
    /// Start the clock. The thread sleeps once and then exits, whether or not
    /// the receiver is still there.
    pub fn start(after: Duration) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = iced::futures::channel::mpsc::unbounded::<Instant>();

        let started = std::thread::Builder::new()
            .name(format!("zr-delay-{id}"))
            .spawn(move || fire(after, tx));

        // A delay that cannot start is a label that never resets, not a reason
        // to lose the window: the next copy re-arms it.
        if let Err(error) = started {
            tracing::error!("copy-feedback timer did not start: {error}");
        }

        Self {
            id,
            receiver: Arc::new(Mutex::new(Some(rx))),
        }
    }

    pub fn subscription(&self) -> Subscription<Instant> {
        Subscription::run_with(self.clone(), listen)
    }
}

fn fire(after: Duration, tx: UnboundedSender<Instant>) {
    std::thread::sleep(after);
    let _ = tx.unbounded_send(Instant::now());
}

fn listen(delay: &Delay) -> impl Stream<Item = Instant> + use<> {
    crate::stream_once::take_or_spent(delay.receiver.lock().expect("delay receiver lock").take())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::{Hash, Hasher};

    #[test]
    fn the_delay_is_keyed_on_its_identity() {
        let a = Delay::start(Duration::from_secs(60));
        let b = Delay::start(Duration::from_secs(60));
        let mut ha = std::collections::hash_map::DefaultHasher::new();
        let mut hb = std::collections::hash_map::DefaultHasher::new();
        a.hash(&mut ha);
        b.hash(&mut hb);
        assert_ne!(ha.finish(), hb.finish(), "two delays share a recipe");
        // A clone is the same recipe: it must not restart the stream.
        let mut hc = std::collections::hash_map::DefaultHasher::new();
        a.clone().hash(&mut hc);
        assert_eq!(ha.finish(), hc.finish());
    }

    #[test]
    fn the_stream_contains_the_instant_it_fired_and_then_ends() {
        use iced::futures::StreamExt;
        use iced::futures::executor::block_on;

        let delay = Delay::start(Duration::from_millis(20));
        let received = block_on(async {
            let mut stream = Box::pin(listen(&delay));
            let first = stream.next().await;
            let second = stream.next().await;
            (first, second)
        });
        assert!(received.0.is_some(), "the delay fired nothing");
        assert!(received.1.is_none(), "a one-shot fired twice");
    }
}
