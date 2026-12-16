//! A stream that a subscription may claim exactly once.
//!
//! Both channels in the app ([`crate::net`]'s answers and [`crate::grid`]'s
//! frame clock) are single-consumer futures channels. iced calls a
//! subscription's builder when the recipe starts; if it ever starts the same
//! recipe twice, the receiver is gone and the honest outcome is a stream that
//! ends immediately, not a panic in the event loop and not a silent second
//! channel that nobody writes to.

use std::pin::Pin;
use std::task::{Context, Poll};

use iced::futures::Stream;

pub enum StreamOnce<S> {
    /// The receiver was still unclaimed and is being polled.
    Open(S),
    /// Somebody already took it (or it never existed): nothing will arrive.
    Spent,
}

pub fn take_or_spent<S: Stream + Unpin>(slot: Option<S>) -> StreamOnce<S> {
    match slot {
        Some(stream) => StreamOnce::Open(stream),
        None => StreamOnce::Spent,
    }
}

impl<S: Stream + Unpin> Stream for StreamOnce<S> {
    type Item = S::Item;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<S::Item>> {
        match self.get_mut() {
            Self::Open(stream) => Pin::new(stream).poll_next(cx),
            Self::Spent => Poll::Ready(None),
        }
    }
}
