//! The Zoom-Rust repository.
//!
//! All server state lives in one [`Store`]. It is deliberately plain data with
//! no interior mutability and no I/O: the server wraps it in a mutex, and the
//! persistence layer lifts it to and from JSON. Keeping it dumb makes the
//! concurrency story one line long and the save/load story testable.

mod persist;
mod store;

pub use store::Store;
