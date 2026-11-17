//! The `zoom` command interpreter.
//!
//! One [`Session`] wraps a connected [`Client`] and interprets command lines.
//! The same interpreter backs both the interactive REPL and `--script` runs, so
//! a scripted session is exactly a typed one without the typing.

use std::collections::HashMap;
use std::io::{self, Write};
use std::time::Duration;

use zoom_client::{by_name, by_user, ChatTarget, Client};
use zoom_core::id::{CallId, ClipId, MeetingNumber, NoteId, UserId};
use zoom_core::meeting::MeetingOptions;

use crate::args::Args;
use crate::render;

/// Whether the interpreter should keep reading commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Continue,
    Quit,
}

/// What a session remembers between commands. Nothing here is required for
/// correctness  -  the server is the source of truth  -  it only lets commands omit
/// the meeting number once one is current, lets `mute-self` keep the other half
/// of the mic/camera pair, and labels the prompt.
pub struct Session {
    client: Client,
    media: HashMap<MeetingNumber, (bool, bool)>,
    signed_in_as: Option<String>,
    /// The meeting this session most recently started, opened or joined.
    current: Option<MeetingNumber>,
}

impl Session {
    pub fn new(client: Client) -> Session {
        Session {
            client,
            media: HashMap::new(),
            signed_in_as: None,
            current: None,
        }
    }

    /// Access the underlying client, for a caller that wants typed calls.
    pub fn client(&mut self) -> &mut Client {
        &mut self.client
    }

    /// Send `goodbye` and stop the connection's reader thread.
    pub fn close(self) {
        self.client.close();
    }

    /// Print every event received but not yet shown.
    pub fn drain_events(&mut self, out: &mut dyn Write) -> io::Result<()> {
        for event in self.client.pending_events() {
            writeln!(out, "{}", render::event(&event))?;
        }
        out.flush()
    }

    /// Interpret one command line.
    pub fn run_line(&mut self, line: &str, out: &mut dyn Write) -> io::Result<Control> {
        let Some(args) = Args::parse(line) else {
            return Ok(Control::Continue);
        };
        let control = self.dispatch(&args, out)?;
        out.flush()?;
        Ok(control)
    }

    fn dispatch(&mut self, args: &Args, out: &mut dyn Write) -> io::Result<Control> {
        match args.command.as_str() {
            "help" | "?" => {
                write!(out, "{}", HELP)?;
            }

            // -- accounts -------------------------------------------------
            "register" => {
                let (Some(email), Some(password)) = (args.get(0), args.get(1)) else {
                    return self.usage(out, "register <email> <password> [--name <display name>]");
                };
                let name = args.flag("name").unwrap_or_else(|| local_part(email));
                match self.client.register(email, name, password) {
                    Ok(user) => {
                        self.signed_in_as = Some(user.display_name.clone());
                        writeln!(out, "{}", render::user(&user))?;
                    }
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "login" => {
                let (Some(email), Some(password)) = (args.get(0), args.get(1)) else {
                    return self.usage(out, "login <email> <password>");
                };
                match self.client.login(email, password) {
                    Ok(user) => {
                        self.signed_in_as = Some(user.display_name.clone());
                        writeln!(out, "{}", render::user(&user))?;
                    }
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "logout" => match self.client.logout() {
                Ok(()) => {
                    self.signed_in_as = None;
                    writeln!(out, "ok signed out")?;
                }
                Err(e) => self.problem(out, &e)?,
            },
            "whoami" => match self.client.whoami() {
                Ok(user) => writeln!(out, "{}", render::user(&user))?,
                Err(e) => self.problem(out, &e)?,
            },
            "profile" => {
                let name = args.get(0);
                let email = args.flag("email");
                if name.is_none() && email.is_none() {
                    return self.usage(out, "profile [<display name>] [--email <address>]");
                }
                match self.client.update_profile(name, email) {
                    Ok(user) => {
                        self.signed_in_as = Some(user.display_name.clone());
                        writeln!(out, "{}", render::user(&user))?;
                    }
                    Err(e) => self.problem(out, &e)?,
                }
            }

            // -- meetings --------------------------------------------------
            "meetings" => match self.client.list_meetings() {
                Ok(list) => {
                    for m in &list {
                        writeln!(out, "{}", render::meeting(m))?;
                    }
                    writeln!(out, "ok {} meeting(s)", list.len())?;
                }
                Err(e) => self.problem(out, &e)?,
            },
            "start" => {
                if args.is_empty() {
                    return self.usage(
                        out,
                        "start <topic> [--passcode <code>] [--<option> on|off]",
                    );
                }
                let topic = args.rest_from(0);
                let options = options_from(args);
                let passcode = args.flag("passcode");
                match self.client.start_instant_meeting(&topic, passcode, options) {
                    Ok((meeting, me)) => {
                        self.media
                            .insert(meeting.number, (me.muted, me.video_on));
                        self.current = Some(meeting.number);
                        writeln!(out, "{}", render::meeting(&meeting))?;
                        writeln!(out, "{}", render::participant(&me))?;
                    }
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "schedule" => {
                if args.is_empty() {
                    return self.usage(
                        out,
                        "schedule <topic> [--at <unix millis>] [--minutes N] [--passcode <code>]",
                    );
                }
                let topic = args.rest_from(0);
                let options = options_from(args);
                let minutes = match optional_u32(args, "minutes", 60) {
                    Ok(v) => v,
                    Err(message) => return self.usage_note(out, &message),
                };
                let at = match optional_i64(args, "at", 0) {
                    Ok(v) => v,
                    Err(message) => return self.usage_note(out, &message),
                };
                match self
                    .client
                    .schedule_meeting(&topic, args.flag("passcode"), at, minutes, options)
                {
                    Ok(meeting) => writeln!(out, "{}", render::meeting(&meeting))?,
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "get" => {
                let number = match self.number(args.get(0)) {
                    Ok(n) => n,
                    Err(message) => return self.usage_note(out, &message),
                };
                match self.client.get_meeting(number) {
                    Ok((meeting, roster)) => {
                        writeln!(out, "{}", render::meeting(&meeting))?;
                        for p in &roster {
                            writeln!(out, "{}", render::participant(p))?;
                        }
                        writeln!(out, "ok {} participant(s)", roster.len())?;
                    }
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "open" | "begin" => {
                let number = match self.number(args.get(0)) {
                    Ok(n) => n,
                    Err(message) => return self.usage_note(out, &message),
                };
                match self.client.start_meeting(number) {
                    Ok((meeting, me)) => {
                        self.media
                            .insert(meeting.number, (me.muted, me.video_on));
                        self.current = Some(meeting.number);
                        writeln!(out, "{}", render::meeting(&meeting))?;
                        writeln!(out, "{}", render::participant(&me))?;
                    }
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "join" => {
                let number = match self.number(args.get(0)) {
                    Ok(n) => n,
                    Err(message) => return self.usage_note(out, &message),
                };
                match self
                    .client
                    .join_meeting(number, args.flag("passcode"), args.flag("name"))
                {
                    Ok((me, waiting)) => {
                        self.media.insert(number, (me.muted, me.video_on));
                        self.current = Some(number);
                        writeln!(out, "{}", render::participant(&me))?;
                        if waiting {
                            writeln!(out, "ok waiting for the host to admit you")?;
                        } else {
                            writeln!(out, "ok joined")?;
                        }
                    }
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "leave" => {
                let number = match self.number(args.get(0)) {
                    Ok(n) => n,
                    Err(message) => return self.usage_note(out, &message),
                };
                match self.client.leave_meeting(number) {
                    Ok(()) => {
                        if self.current == Some(number) {
                            self.current = None;
                        }
                        writeln!(out, "ok left #{number}")?;
                    }
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "roster" | "participants" => {
                let number = match self.number(args.get(0)) {
                    Ok(n) => n,
                    Err(message) => return self.usage_note(out, &message),
                };
                match self.client.list_participants(number) {
                    Ok(roster) => {
                        for p in &roster {
                            writeln!(out, "{}", render::participant(p))?;
                        }
                        writeln!(out, "ok {} participant(s)", roster.len())?;
                    }
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "end" => {
                let number = match self.number(args.get(0)) {
                    Ok(n) => n,
                    Err(message) => return self.usage_note(out, &message),
                };
                match self.client.end_meeting(number) {
                    Ok(meeting) => {
                        if self.current == Some(number) {
                            self.current = None;
                        }
                        writeln!(out, "{}", render::meeting(&meeting))?;
                    }
                    Err(e) => self.problem(out, &e)?,
                }
            }

            // -- moderation ------------------------------------------------
            "admit" => {
                let (number, peer) = match self.number_and_peer(args) {
                    Ok(pair) => pair,
                    Err(message) => return self.usage_note(out, &message),
                };
                match self.client.admit(number, peer) {
                    Ok(p) => writeln!(out, "{}", render::participant(&p))?,
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "remove" | "kick" => {
                let (number, peer) = match self.number_and_peer(args) {
                    Ok(pair) => pair,
                    Err(message) => return self.usage_note(out, &message),
                };
                match self.client.remove_participant(number, peer) {
                    Ok(()) => writeln!(out, "ok removed")?,
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "mute" => {
                let (number, peer) = match self.number_and_peer(args) {
                    Ok(pair) => pair,
                    Err(message) => return self.usage_note(out, &message),
                };
                match self.client.mute_participant(number, peer, true) {
                    Ok(p) => writeln!(out, "{}", render::participant(&p))?,
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "unmute" => {
                let (number, peer) = match self.number_and_peer(args) {
                    Ok(pair) => pair,
                    Err(message) => return self.usage_note(out, &message),
                };
                match self.client.mute_participant(number, peer, false) {
                    Ok(p) => writeln!(out, "{}", render::participant(&p))?,
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "mute-self" | "self-mute" => {
                let number = match self.number(args.get(0)) {
                    Ok(n) => n,
                    Err(message) => return self.usage_note(out, &message),
                };
                let muted = !matches!(args.bool_flag("off"), Some(true));
                self.set_media(number, Some(muted), None, out)?;
            }
            "video" => {
                let number = match self.number(args.get(0)) {
                    Ok(n) => n,
                    Err(message) => return self.usage_note(out, &message),
                };
                let on = !matches!(args.bool_flag("off"), Some(true));
                self.set_media(number, None, Some(on), out)?;
            }
            "hand" => {
                let number = match self.number(args.get(0)) {
                    Ok(n) => n,
                    Err(message) => return self.usage_note(out, &message),
                };
                let raised = !matches!(args.bool_flag("down"), Some(true));
                match self.client.raise_hand(number, raised) {
                    Ok(p) => writeln!(out, "{}", render::participant(&p))?,
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "share" => {
                let number = match self.number(args.get(0)) {
                    Ok(n) => n,
                    Err(message) => return self.usage_note(out, &message),
                };
                let sharing = !matches!(args.bool_flag("off"), Some(true));
                match self.client.set_screen_share(number, sharing) {
                    Ok(p) => writeln!(out, "{}", render::participant(&p))?,
                    Err(e) => self.problem(out, &e)?,
                }
            }

            // -- in-meeting chat ------------------------------------------
            "say" | "chat-send" => {
                let (number, at) = match self.meeting_prefix(args) {
                    Ok(v) => v,
                    Err(message) => return self.usage_note(out, &message),
                };
                let body = args.rest_from(at);
                if body.trim().is_empty() {
                    return self.usage(out, "say [<meeting number>] <message...>");
                }
                match self.client.send_chat(number, ChatTarget::Everyone, &body) {
                    Ok(m) => writeln!(out, "{}", render::message(&m))?,
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "dm" => {
                let (number, at) = match self.meeting_prefix(args) {
                    Ok(v) => v,
                    Err(message) => return self.usage_note(out, &message),
                };
                let Some(who) = args.get(at) else {
                    return self.usage(out, "dm [<meeting number>] <user id> <message...>");
                };
                let target = match UserId::parse(who) {
                    Ok(id) => id,
                    Err(e) => return self.usage_note(out, &e.to_string()),
                };
                let body = args.rest_from(at + 1);
                if body.trim().is_empty() {
                    return self.usage(out, "dm [<meeting number>] <user id> <message...>");
                }
                match self.client.send_chat(number, ChatTarget::Direct(target), &body) {
                    Ok(m) => writeln!(out, "{}", render::message(&m))?,
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "chat" | "history" => {
                let number = match self.number(args.get(0)) {
                    Ok(n) => n,
                    Err(message) => return self.usage_note(out, &message),
                };
                match self.client.list_chat(number) {
                    Ok(messages) => {
                        for m in &messages {
                            writeln!(out, "{}", render::message(m))?;
                        }
                        writeln!(out, "ok {} message(s)", messages.len())?;
                    }
                    Err(e) => self.problem(out, &e)?,
                }
            }

            // -- notes -----------------------------------------------------
            "note" => {
                let body = args.rest_from(0);
                if body.trim().is_empty() {
                    return self.usage(out, "note <text...> [--meeting <number>]");
                }
                let meeting = match self.optional_number(args.flag("meeting")) {
                    Ok(m) => m,
                    Err(message) => return self.usage_note(out, &message),
                };
                match self.client.create_note(meeting, &body) {
                    Ok(n) => writeln!(out, "{}", render::note(&n))?,
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "notes" => match self.client.list_notes() {
                Ok(notes) => {
                    for n in &notes {
                        writeln!(out, "{}", render::note(n))?;
                    }
                    writeln!(out, "ok {} note(s)", notes.len())?;
                }
                Err(e) => self.problem(out, &e)?,
            },
            "edit-note" => {
                let (Some(id), body) = (args.get(0), args.rest_from(1)) else {
                    return self.usage(out, "edit-note <note id> <text...>");
                };
                let id = match NoteId::parse(id) {
                    Ok(id) => id,
                    Err(e) => return self.usage_note(out, &e.to_string()),
                };
                if body.trim().is_empty() {
                    return self.usage(out, "edit-note <note id> <text...>");
                }
                match self.client.edit_note(id, &body) {
                    Ok(n) => writeln!(out, "{}", render::note(&n))?,
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "rm-note" | "delete-note" => {
                let Some(id) = args.get(0) else {
                    return self.usage(out, "rm-note <note id>");
                };
                let id = match NoteId::parse(id) {
                    Ok(id) => id,
                    Err(e) => return self.usage_note(out, &e.to_string()),
                };
                match self.client.delete_note(id) {
                    Ok(()) => writeln!(out, "ok note deleted")?,
                    Err(e) => self.problem(out, &e)?,
                }
            }

            // -- clips -----------------------------------------------------
            "clip" => {
                let title = args.rest_from(0);
                if title.trim().is_empty() {
                    return self.usage(out, "clip <title...> [--meeting <number>]");
                }
                let meeting = match self.optional_number(args.flag("meeting")) {
                    Ok(m) => m,
                    Err(message) => return self.usage_note(out, &message),
                };
                match self.client.start_clip(meeting, &title) {
                    Ok(c) => writeln!(out, "{}", render::clip(&c))?,
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "clips" => match self.client.list_clips() {
                Ok(clips) => {
                    for c in &clips {
                        writeln!(out, "{}", render::clip(c))?;
                    }
                    writeln!(out, "ok {} clip(s)", clips.len())?;
                }
                Err(e) => self.problem(out, &e)?,
            },
            "clip-get" => {
                let Some(id) = args.get(0) else {
                    return self.usage(out, "clip-get <clip id>");
                };
                let id = match ClipId::parse(id) {
                    Ok(id) => id,
                    Err(e) => return self.usage_note(out, &e.to_string()),
                };
                match self.client.get_clip(id) {
                    Ok(c) => writeln!(out, "{}", render::clip(&c))?,
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "clip-stop" => {
                let Some(id) = args.get(0) else {
                    return self.usage(
                        out,
                        "clip-stop <clip id> [--seconds N] [--bytes N]",
                    );
                };
                let id = match ClipId::parse(id) {
                    Ok(id) => id,
                    Err(e) => return self.usage_note(out, &e.to_string()),
                };
                let seconds = match optional_u32(args, "seconds", 0) {
                    Ok(v) => v,
                    Err(message) => return self.usage_note(out, &message),
                };
                let bytes = match optional_u64(args, "bytes", 0) {
                    Ok(v) => v,
                    Err(message) => return self.usage_note(out, &message),
                };
                match self.client.stop_clip(id, seconds, bytes) {
                    Ok(c) => writeln!(out, "{}", render::clip(&c))?,
                    Err(e) => self.problem(out, &e)?,
                }
            }

            // -- phone -----------------------------------------------------
            "call" => {
                let Some(peer) = args.get(0) else {
                    return self.usage(out, "call <number or extension>");
                };
                match self.client.place_call(peer) {
                    Ok(call) => writeln!(out, "{}", render::call(&call))?,
                    Err(e) => self.problem(out, &e)?,
                }
            }
            "calls" => match self.client.list_calls() {
                Ok(calls) => {
                    for c in &calls {
                        writeln!(out, "{}", render::call(c))?;
                    }
                    writeln!(out, "ok {} call(s)", calls.len())?;
                }
                Err(e) => self.problem(out, &e)?,
            },
            "answer" | "decline" | "hangup" | "transfer" => {
                let Some(id) = args.get(0) else {
                    return self.usage(out, "answer|decline|hangup <call id> / transfer <call id> <number>");
                };
                let id = match CallId::parse(id) {
                    Ok(id) => id,
                    Err(e) => return self.usage_note(out, &e.to_string()),
                };
                let result = match args.command.as_str() {
                    "answer" => self.client.answer_call(id),
                    "decline" => self.client.decline_call(id),
                    "hangup" => self.client.hang_up_call(id),
                    _ => match args.get(1) {
                        Some(to) => self.client.transfer_call(id, to),
                        None => return self.usage(out, "transfer <call id> <number>"),
                    },
                };
                match result {
                    Ok(call) => writeln!(out, "{}", render::call(&call))?,
                    Err(e) => self.problem(out, &e)?,
                }
            }

            // -- events ----------------------------------------------------
            "events" => self.drain_events(out)?,
            "wait" => {
                let seconds = match optional_u32(args, "seconds", 5) {
                    Ok(v) => v,
                    Err(message) => return self.usage_note(out, &message),
                };
                // Show what is already queued, then block for a while.
                self.drain_events(out)?;
                let deadline = std::time::Instant::now() + Duration::from_secs(seconds as u64);
                let mut seen = 0;
                while std::time::Instant::now() < deadline {
                    let left = deadline.saturating_duration_since(std::time::Instant::now());
                    match self.client.poll_event(left) {
                        Some(event) => {
                            writeln!(out, "{}", render::event(&event))?;
                            seen += 1;
                        }
                        None => break,
                    }
                }
                writeln!(out, "ok {seen} event(s) in {seconds}s")?;
            }

            "quit" | "exit" | "bye" => return Ok(Control::Quit),

            other => {
                writeln!(out, "error: unknown command `{other}` (try `help`)")?;
            }
        }
        Ok(Control::Continue)
    }

    /// Apply a change to the caller's own mic or camera, remembering the pair so
    /// the other half can be left alone.
    fn set_media(
        &mut self,
        number: MeetingNumber,
        muted: Option<bool>,
        video: Option<bool>,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        let (m, v) = self.media.get(&number).copied().unwrap_or((false, false));
        let next = (muted.unwrap_or(m), video.unwrap_or(v));
        match self.client.set_own_media(number, next.0, next.1) {
            Ok(p) => {
                self.media.insert(number, (p.muted, p.video_on));
                writeln!(out, "{}", render::participant(&p))?;
            }
            Err(e) => self.problem(out, &e)?,
        }
        Ok(())
    }

    /// The meeting commands default to: the last one this session started, opened
    /// or joined.
    pub fn current_meeting(&self) -> Option<MeetingNumber> {
        self.current
    }

    fn number(&self, text: Option<&str>) -> Result<MeetingNumber, String> {
        match text {
            Some(text) => MeetingNumber::parse(text).map_err(|e| e.to_string()),
            None => self
                .current
                .ok_or_else(|| "a meeting number is required".to_string()),
        }
    }

    /// Read an optional leading meeting number and say where the remaining
    /// command text starts. Omitting the number is allowed once a meeting is
    /// current, which is what makes `say hello` work straight after `start`.
    fn meeting_prefix(&self, args: &Args) -> Result<(MeetingNumber, usize), String> {
        match args.get(0) {
            Some(first) => match MeetingNumber::parse(first) {
                Ok(number) => Ok((number, 1)),
                Err(e) => match self.current {
                    Some(current) => Ok((current, 0)),
                    None => Err(e.to_string()),
                },
            },
            None => self
                .current
                .map(|current| (current, 0))
                .ok_or_else(|| "a meeting number is required".to_string()),
        }
    }

    fn optional_number(&self, text: Option<&str>) -> Result<Option<MeetingNumber>, String> {
        match text {
            None => Ok(None),
            Some(t) if t.eq_ignore_ascii_case("none") => Ok(None),
            Some(t) => MeetingNumber::parse(t).map(Some).map_err(|e| e.to_string()),
        }
    }

    /// Read `<meeting number> <user id or "display name">`.
    fn number_and_peer(
        &self,
        args: &Args,
    ) -> Result<(MeetingNumber, zoom_proto::ParticipantRef), String> {
        let number = self.number(args.get(0))?;
        let who = args
            .get(1)
            .ok_or_else(|| "a user id or a quoted display name is required".to_string())?;
        let peer = match UserId::parse(who) {
            Ok(id) => by_user(id),
            Err(_) => by_name(who),
        };
        Ok((number, peer))
    }

    fn problem(&self, out: &mut dyn Write, error: &zoom_proto::ProtoError) -> io::Result<()> {
        writeln!(out, "error: {error}")
    }

    fn usage(&self, out: &mut dyn Write, usage: &str) -> io::Result<Control> {
        writeln!(out, "usage: {usage}")?;
        Ok(Control::Continue)
    }

    fn usage_note(&self, out: &mut dyn Write, message: &str) -> io::Result<Control> {
        writeln!(out, "error: {message}")?;
        Ok(Control::Continue)
    }

    /// The display name this session most recently used, if any.
    pub fn signed_in_as(&self) -> Option<&str> {
        self.signed_in_as.as_deref()
    }
}

/// The text before `@` in an address, used as the default display name.
fn local_part(email: &str) -> &str {
    email.split('@').next().unwrap_or(email)
}

/// A `--<option> on|off` switch: the flag name and an accessor for the field it
/// sets.
type Switch = (&'static str, fn(&mut MeetingOptions) -> &mut bool);

/// Build meeting options from the `--<option> on|off` flags, each defaulting to
/// the value [`MeetingOptions::default`] gives it.
fn options_from(args: &Args) -> MeetingOptions {
    let mut options = MeetingOptions::default();
    let switches: [Switch; 10] = [
        ("waiting-room", |o| &mut o.waiting_room),
        ("mute-on-entry", |o| &mut o.mute_on_entry),
        ("require-passcode", |o| &mut o.require_passcode),
        ("join-before-host", |o| &mut o.join_before_host),
        ("screen-share", |o| &mut o.allow_screen_share),
        ("chat", |o| &mut o.allow_chat),
        ("record", |o| &mut o.allow_recording),
        ("auto-record", |o| &mut o.auto_record),
        ("host-video", |o| &mut o.host_video),
        ("participant-video", |o| &mut o.participant_video),
    ];
    // The library default requires a passcode, which is the safe default for a
    // caller building meetings programmatically. A person typing `start Standup`
    // does not expect to be told a passcode is mandatory, so the CLI derives it
    // from whether one was actually given; `--require-passcode on` still forces
    // the strict behaviour.
    options.require_passcode = args.flag("passcode").is_some();
    for (name, field) in switches {
        if let Some(value) = args.bool_flag(name) {
            *field(&mut options) = value;
        }
    }
    options
}

fn optional_u32(args: &Args, name: &str, default: u32) -> Result<u32, String> {
    match args.flag(name) {
        None => Ok(default),
        Some(text) => text
            .parse()
            .map_err(|_| format!("`{text}` is not a whole number for --{name}")),
    }
}

fn optional_u64(args: &Args, name: &str, default: u64) -> Result<u64, String> {
    match args.flag(name) {
        None => Ok(default),
        Some(text) => text
            .parse()
            .map_err(|_| format!("`{text}` is not a whole number for --{name}")),
    }
}

fn optional_i64(args: &Args, name: &str, default: i64) -> Result<i64, String> {
    match args.flag(name) {
        None => Ok(default),
        Some(text) => text
            .parse()
            .map_err(|_| format!("`{text}` is not a whole number for --{name}")),
    }
}

/// Conversation starters, printed by `help`.
pub const HELP: &str = "\
accounts
  register <email> <password> [--name <display name>]
  login <email> <password>            logout            whoami
  profile [<display name>] [--email <address>]

meetings
  start <topic> [--passcode <code>] [--waiting-room on|off] [--mute-on-entry on|off]
                [--join-before-host on|off] [--screen-share on|off] [--chat on|off]
                [--record on|off] [--host-video on|off] [--participant-video on|off]
  schedule <topic> [--at <unix millis>] [--minutes N] [--passcode <code>] [options...]
  open <number>          get [<number>]         join <number> [--passcode <code>] [--name <name>]
  leave [<number>]       roster [<number>]      end [<number>]       meetings
  starting, opening or joining a meeting makes it current, so later meeting
  commands may leave the number out

moderation
  admit [<number>] <user id|\"name\">   remove [<number>] <user id|\"name\">
  mute [<number>] <user id|\"name\">    unmute [<number>] <user id|\"name\">
  mute-self [<number>] [--off]       video [<number>] [--off]
  hand [<number>] [--down]           share [<number>] [--off]

in-meeting chat
  say [<number>] <message...>          dm [<number>] <user id> <message...>
  chat [<number>]

notes and clips
  note <text...> [--meeting <number>]  notes        edit-note <note id> <text...>
  rm-note <note id>
  clip <title...> [--meeting <number>] clip-stop <clip id> [--seconds N] [--bytes N]
  clips                              clip-get <clip id>

phone
  call <number>     answer <call id>    decline <call id>
  hangup <call id>  transfer <call id> <number>   calls

events
  events            wait [--seconds N]           quit
";

#[cfg(test)]
mod tests {
    use super::*;
    use zoom_core::participant::MeetingRole;

    #[test]
    fn an_option_set_is_read_off_the_flags() {
        let args = Args::parse("start Standup --waiting-room off --chat off --passcode abc").unwrap();
        let options = options_from(&args);
        assert!(!options.waiting_room);
        assert!(!options.allow_chat);
        assert!(options.require_passcode);
        assert!(options.allow_recording == MeetingOptions::default().allow_recording);
    }

    #[test]
    fn a_passcode_is_required_only_when_one_was_given() {
        let bare = Args::parse("start Standup").unwrap();
        assert!(!options_from(&bare).require_passcode);

        let with = Args::parse("start Standup --passcode abcd").unwrap();
        assert!(options_from(&with).require_passcode);

        let forced = Args::parse("start Standup --require-passcode on").unwrap();
        assert!(options_from(&forced).require_passcode);
    }

    #[test]
    fn the_display_name_defaults_to_the_local_part_of_an_address() {
        assert_eq!(local_part("ann.smith@example.com"), "ann.smith");
        assert_eq!(local_part("no-at-sign"), "no-at-sign");
    }

    #[test]
    fn the_default_name_for_a_role_is_read_from_the_address() {
        let args = Args::parse("register ann@example.com hunter2").unwrap();
        assert_eq!(args.get(0), Some("ann@example.com"));
        assert_eq!(local_part(args.get(0).unwrap()), "ann");
    }

    #[test]
    fn a_bad_number_is_reported_rather_than_panicking() {
        let args = Args::parse("say abc hello").unwrap();
        let session_less: Result<MeetingNumber, String> =
            MeetingNumber::parse(args.get(0).unwrap()).map_err(|e| e.to_string());
        assert!(session_less.is_err());
    }

    #[test]
    fn a_meeting_role_round_trips_through_its_string() {
        assert_eq!(MeetingRole::parse("host").unwrap(), MeetingRole::Host);
        assert_eq!(MeetingRole::Host.as_str(), "host");
    }

    fn local_session() -> Session {
        Session::new(zoom_client::Client::connect(Box::new(
            zoom_server::Server::new().connect_local(),
        )))
    }

    fn run(session: &mut Session, line: &str) -> String {
        let mut out: Vec<u8> = Vec::new();
        session.run_line(line, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_started_meeting_becomes_current_so_the_number_can_be_left_out() {
        let mut session = local_session();
        run(&mut session, "register ann@example.com correcthorse --name Ann");
        let started = run(&mut session, "start Standup");
        let number = session.current_meeting().expect("a meeting is current");
        assert!(started.contains(&format!("#{number}")), "{started}");

        // No number here: it goes to the meeting `start` just opened.
        let said = run(&mut session, "say hello all");
        assert!(said.contains("hello all"), "{said}");
        assert!(said.contains("everyone"), "{said}");

        // Neither here: the roster is that same meeting's.
        let roster = run(&mut session, "roster");
        assert!(roster.contains("ok 1 participant(s)"), "{roster}");
    }

    #[test]
    fn leaving_forgets_the_current_meeting() {
        let mut session = local_session();
        run(&mut session, "register ann@example.com correcthorse");
        run(&mut session, "start Standup");
        assert!(session.current_meeting().is_some());

        run(&mut session, "leave");
        assert!(session.current_meeting().is_none());

        // With nothing current, the number is required again.
        let refused = run(&mut session, "roster");
        assert!(refused.starts_with("error: "), "{refused}");
    }

    #[test]
    fn chat_without_a_meeting_is_refused() {
        let mut session = local_session();
        let out = run(&mut session, "say hello all");
        assert!(out.starts_with("error: "), "{out}");
    }

    #[test]
    fn an_explicit_number_wins_over_the_current_meeting() {
        let mut session = local_session();
        run(&mut session, "register ann@example.com correcthorse");
        run(&mut session, "start Standup");
        let current = session.current_meeting().unwrap();

        let explicit = Args::parse("say 123456789 hi").unwrap();
        assert_eq!(
            session.meeting_prefix(&explicit).unwrap(),
            (MeetingNumber::new(123_456_789).unwrap(), 1)
        );

        let bare = Args::parse("say hi there").unwrap();
        assert_eq!(session.meeting_prefix(&bare).unwrap(), (current, 0));
    }
}
