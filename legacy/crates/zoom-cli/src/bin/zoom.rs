//! `zoom`  -  drive a Zoom-Rust server from the command line.
//!
//! ```text
//! zoom (--addr <host:port> | --local) [--script <file>] [-c <command>]... [--quiet]
//! ```
//!
//! With no `--script` and no `-c`, it reads commands from standard input, one per
//! line, printing a prompt only when standard input is a terminal. Events pushed
//! by the server are printed after every command, so a session that waits is
//! still told what happened.

use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;

use zoom_cli::args::Args;
use zoom_cli::{program_words, usage_line, Control, Session};
use zoom_client::Client;
use zoom_server::Server;
use zoom_transport::{connect, MemoryTransport, Transport};

const USAGE: &str =
    "zoom (--addr <host:port> | --local) [--script <file>] [-c <command>]... [--quiet]";

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let args = match Args::from_words(program_words("zoom", &raw)) {
        Some(args) => args,
        None => {
            usage_line("zoom", USAGE);
            return ExitCode::FAILURE;
        }
    };
    if args.has("help") {
        println!("{USAGE}");
        println!("\ncommands:\n{}", zoom_cli::HELP);
        return ExitCode::SUCCESS;
    }
    if args.has("version") {
        println!("{}", zoom_cli::version("zoom"));
        return ExitCode::SUCCESS;
    }

    let quiet = args.has("quiet");
    let transport: Box<dyn Transport> = match (args.flag("addr"), args.has("local")) {
        (Some(addr), _) => match connect(addr) {
            Ok(t) => Box::new(t),
            Err(e) => {
                eprintln!("zoom: cannot connect to {addr}: {e}");
                return ExitCode::FAILURE;
            }
        },
        (None, true) => {
            // An in-process server, for trying things without a second process.
            let local: MemoryTransport = Server::new().connect_local();
            Box::new(local)
        }
        (None, false) => {
            usage_line("zoom", USAGE);
            return ExitCode::FAILURE;
        }
    };

    let mut session = Session::new(Client::connect(transport));
    let mut out = std::io::stdout();

    // Scripts and `-c` commands run in order, then the session ends.
    let scripted: Vec<String> = if let Some(path) = args.flag("script") {
        match std::fs::read_to_string(path) {
            Ok(text) => text.lines().map(str::to_string).collect(),
            Err(e) => {
                eprintln!("zoom: cannot read {path}: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        Vec::new()
    };

    // `-c` may be repeated, so every occurrence is run in order. `--quiet`
    // suppresses the prompt in interactive mode and nothing else: replies and
    // events are the point of the program and are always printed.
    let inline: Vec<String> = args.all("c").iter().map(|s| s.to_string()).collect();

    let mut status = ExitCode::SUCCESS;
    if !scripted.is_empty() || !inline.is_empty() {
        for line in inline.into_iter().chain(scripted) {
            match run(&mut session, &line, &mut out) {
                Ok(Control::Quit) => break,
                Ok(Control::Continue) => {}
                Err(e) => {
                    eprintln!("zoom: {e}");
                    status = ExitCode::FAILURE;
                    break;
                }
            }
        }
        session.close();
        return status;
    }

    // Interactive mode.
    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal();
    let mut reader = stdin.lock();
    loop {
        // Show anything the server pushed while the user was thinking.
        if let Err(e) = session.drain_events(&mut out) {
            eprintln!("zoom: {e}");
            return ExitCode::FAILURE;
        }
        if interactive && !quiet {
            print!("{} ", prompt(&session));
            let _ = out.flush();
        }
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                eprintln!("zoom: {e}");
                return ExitCode::FAILURE;
            }
        }
        match run(&mut session, line.trim_end(), &mut out) {
            Ok(Control::Quit) => break,
            Ok(Control::Continue) => {}
            Err(e) => {
                eprintln!("zoom: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    let _ = session.drain_events(&mut out);
    session.close();
    status
}

/// Run one command and echo any events it produced.
fn run(session: &mut Session, line: &str, out: &mut dyn Write) -> std::io::Result<Control> {
    let control = session.run_line(line, out)?;
    session.drain_events(out)?;
    Ok(control)
}

/// The prompt shows who the session is signed in as, when it knows.
fn prompt(session: &Session) -> String {
    match session.signed_in_as() {
        Some(name) => format!("{name}>"),
        None => "zoom>".to_string(),
    }
}
