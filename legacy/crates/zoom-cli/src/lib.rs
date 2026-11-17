//! The Zoom-Rust command-line surface.
//!
//! Two binaries are built from this crate: `zoomd` runs a server, and `zoom`
//! drives one. Both share the pieces here  -  the tokenizer in [`args`], the
//! one-line renderings in [`render`], and the command interpreter in [`cli`]  - 
//! so a scripted session behaves exactly like a typed one.

pub mod args;
pub mod cli;
pub mod identity;
pub mod render;

pub use args::{tokenize, Args};
pub use cli::{Control, Session, HELP};
pub use identity::{version, CLIENT_BIN, DISPLAY_NAME, SERVER_BIN};

/// The wall clock in Unix milliseconds, which is what the wire protocol uses for
/// every timestamp.
pub fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Prefix already-separated process arguments with the program name, which is
/// what [`Args::from_words`] expects as its first word.
pub fn program_words(program: &str, args: &[String]) -> Vec<String> {
    let mut words = Vec::with_capacity(args.len() + 1);
    words.push(program.to_string());
    words.extend(args.iter().cloned());
    words
}

/// Print a `help`-style usage line for a process argument error.
pub fn usage_line(program: &str, usage: &str) {
    eprintln!("{program}: {usage}");
}
