//! `zoomd`  -  run a Zoom-Rust server.
//!
//! ```text
//! zoomd [--bind <address>] [--store <file>] [--persist <seconds>] [--no-persist]
//! ```
//!
//! The store is kept in memory and written to `--store` every `--persist`
//! seconds (five by default), so a server that is killed rather than asked to
//! stop loses at most that window of activity.

use std::process::ExitCode;
use std::time::Duration;

use zoom_cli::args::Args;
use zoom_cli::{program_words, usage_line};
use zoom_server::Server;

const USAGE: &str = "zoomd [--bind <address>] [--store <file>] [--persist <seconds>] [--no-persist] [--verbose]";

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let args = match Args::from_words(program_words("zoomd", &raw)) {
        Some(args) => args,
        None => {
            usage_line("zoomd", USAGE);
            return ExitCode::FAILURE;
        }
    };

    if args.has("help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }

    if args.has("version") {
        println!("{}", zoom_cli::version("zoomd"));
        return ExitCode::SUCCESS;
    }

    let bind = args.flag("bind").unwrap_or("127.0.0.1:7777");
    let verbose = args.has("verbose");
    let persist = match args.flag("persist") {
        Some(text) => match text.parse::<u64>() {
            Ok(seconds) => seconds,
            Err(_) => {
                eprintln!("zoomd: `{text}` is not a number of seconds");
                return ExitCode::FAILURE;
            }
        },
        None => 5,
    };

    let server = match args.flag("store") {
        Some(path) => Server::open(path),
        None => Server::new(),
    };

    let local = match server.listen(bind) {
        Ok(addr) => addr,
        Err(e) => {
            eprintln!("zoomd: cannot bind {bind}: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!("listening on {local}");

    if let Some(path) = args.flag("store") {
        if !args.has("no-persist") {
            let saver = server.clone();
            let path = path.to_string();
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(persist.max(1)));
                match saver.save() {
                    Ok(()) => {
                        if verbose {
                            println!("saved {path}");
                        }
                    }
                    Err(e) => eprintln!("zoomd: cannot save {path}: {e}"),
                }
            });
        }
    }

    // The accept loop runs on its own thread; this one only has to stay alive.
    loop {
        std::thread::park();
    }
}
