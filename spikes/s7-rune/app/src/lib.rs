//! S7 spike: the Zoom Rust welcome and share screens, drawn by Rune.
//!
//! This is a measurement harness, not a port. It carries the two screens the
//! spike has to reproduce (welcome: start or join; share: ID, passcode, link
//! and QR) plus a joined-meeting screen whose video tile is the rectangle the
//! hybrid DOM `<video>` overlay is aligned to. `window.__zr` publishes the
//! model and every element's drawn rectangle so a Playwright probe can click
//! and assert against a canvas that has no DOM of its own.

mod qr;

use rune::tok::{self, type_};
use rune::{AppSpec, Cx, El, Live, Pixels, TextEdit, TextStyle, col, el, row, text, text_input};

/// Meeting-ID rules, as the deployment reports them (`mode.room_id`).
const ROOM_MIN: usize = 4;
const ROOM_MAX: usize = 64;
const DISPLAY_NAME_MAX: usize = 64;

const VI_SAMPLE: &str = "Tiếng Việt: ẮẰẲẴẶ ắằẳẵặ ẤẦẨẪẬ ấầẩẫậ ẾỀỂỄỆ ếềểễệ ỐỒỔỖỘ ốồổỗộ ỚỜỞỠỢ ớờởỡợ ỨỪỬỮỰ ứừửữự ỲỶỸ ỵỷỹ Đđ";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Welcome,
    Share,
    Meeting,
}

impl Screen {
    fn name(self) -> &'static str {
        match self {
            Screen::Welcome => "welcome",
            Screen::Share => "share",
            Screen::Meeting => "meeting",
        }
    }
}

/// One live rectangle per element the probe has to find by geometry.
struct Rects {
    name: Live<[f32; 4]>,
    new_room: Live<[f32; 4]>,
    new_pass: Live<[f32; 4]>,
    random: Live<[f32; 4]>,
    create: Live<[f32; 4]>,
    join_room: Live<[f32; 4]>,
    join_pass: Live<[f32; 4]>,
    join: Live<[f32; 4]>,
    qr: Live<[f32; 4]>,
    tile: Live<[f32; 4]>,
    enter: Live<[f32; 4]>,
    back: Live<[f32; 4]>,
    copy_link: Live<[f32; 4]>,
}

impl Default for Rects {
    fn default() -> Self {
        let rect = || Live::new([0.0f32; 4]);
        Rects {
            name: rect(),
            new_room: rect(),
            new_pass: rect(),
            random: rect(),
            create: rect(),
            join_room: rect(),
            join_pass: rect(),
            join: rect(),
            qr: rect(),
            tile: rect(),
            enter: rect(),
            back: rect(),
            copy_link: rect(),
        }
    }
}

struct State {
    screen: Screen,
    name: TextEdit,
    new_room: TextEdit,
    new_pass: TextEdit,
    join_room: TextEdit,
    join_pass: TextEdit,
    error: Option<String>,
    /// The room this tab created, exactly as typed (the server stores the ID it was given).
    room: String,
    passcode: String,
    link: String,
    qr: Pixels,
    qr_text: String,
    qr_version: u8,
    qr_modules: usize,
    /// The symbol's modules, rows joined by `/`, so a probe can decode what was drawn.
    qr_matrix: String,
    host: String,
    prefilled: bool,
    rects: Rects,
}

impl Default for State {
    fn default() -> Self {
        State {
            screen: Screen::Welcome,
            name: TextEdit::new(""),
            new_room: TextEdit::new(""),
            new_pass: TextEdit::new(""),
            join_room: TextEdit::new(""),
            join_pass: TextEdit::new(""),
            error: None,
            room: String::new(),
            passcode: String::new(),
            link: String::new(),
            qr: Pixels::new(),
            qr_text: String::new(),
            qr_version: 0,
            qr_modules: 0,
            qr_matrix: String::new(),
            host: String::new(),
            prefilled: false,
            rects: Rects::default(),
        }
    }
}

fn init() -> State {
    let mut s = State::default();
    if let Some((room, passcode)) = parse_fragment(&hooks::location().hash) {
        s.join_room = TextEdit::new(room);
        s.join_pass = TextEdit::new(passcode);
        s.prefilled = true;
        // The passcode lives in the fragment so it never reaches the server; clear it
        // from the address bar as soon as it has been read.
        hooks::clear_hash();
    }
    s
}

fn create(s: &mut State) {
    let name = s.name.text.trim().to_string();
    if name.is_empty() {
        s.error = Some("Enter your name first.".into());
        return;
    }
    if name.chars().count() > DISPLAY_NAME_MAX {
        s.error = Some(format!("A name is at most {DISPLAY_NAME_MAX} characters."));
        return;
    }
    let room = s.new_room.text.trim().to_string();
    let bad = check_room(&room);
    if let Some(message) = bad {
        s.error = Some(message);
        return;
    }
    s.error = None;
    s.host = name;
    s.room = room;
    s.passcode = s.new_pass.text.clone();
    s.build_invite();
    s.screen = Screen::Share;
}

fn join(s: &mut State) {
    let name = s.name.text.trim().to_string();
    if name.is_empty() {
        s.error = Some("Enter your name first.".into());
        return;
    }
    let room = s.join_room.text.trim().to_string();
    if let Some(message) = check_room(&room) {
        s.error = Some(message);
        return;
    }
    s.error = None;
    s.host = name;
    s.room = room;
    s.passcode = s.join_pass.text.clone();
    s.screen = Screen::Meeting;
}

fn check_room(room: &str) -> Option<String> {
    if room.is_empty() {
        return Some("Enter a meeting ID.".into());
    }
    let len = room.chars().count();
    if len < ROOM_MIN || len > ROOM_MAX {
        return Some(format!("A meeting ID is {ROOM_MIN}-{ROOM_MAX} characters."));
    }
    if room.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Some("A meeting ID has no spaces or invisible controls.".into());
    }
    None
}

impl State {
    /// The invitation link and the QR for it: the same fragment the TypeScript
    /// UI builds, with the passcode in the fragment so it never reaches a server.
    fn build_invite(&mut self) {
        let loc = hooks::location();
        let base = loc.base();
        let mut link = format!("{base}#join={}", form_encode(&self.room));
        if !self.passcode.is_empty() {
            link.push_str("&passcode=");
            link.push_str(&form_encode(&self.passcode));
        }
        self.link = link.clone();
        match qr::encode(link.as_bytes()) {
            Some(code) => {
                let (w, h, rgba) = code.rgba(6, 4);
                self.qr.set(w, h, rgba);
                self.qr_version = code.version;
                self.qr_modules = code.size;
                self.qr_matrix = (0..code.size)
                    .map(|y| {
                        (0..code.size)
                            .map(|x| if code.module(x, y) { '1' } else { '0' })
                            .collect::<String>()
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                self.qr_text = link;
            }
            None => {
                self.error = Some("The invitation link is too long for a QR code.".into());
                self.qr_text.clear();
            }
        }
    }

    fn report(&self) {
        let mut rects = String::new();
        let mut first = true;
        for (name, live) in self.rect_list() {
            if !first {
                rects.push(',');
            }
            first = false;
            let [x, y, w, h] = live.get();
            rects.push_str(&format!("\"{name}\":[{x:.1},{y:.1},{w:.1},{h:.1}]"));
        }
        let json = format!(
            "{{\"state\":{{\"screen\":\"{}\",\"name\":\"{}\",\"new_room\":\"{}\",\"new_pass\":\"{}\",\
             \"join_room\":\"{}\",\"join_pass\":\"{}\",\"error\":{},\"room\":\"{}\",\"passcode\":\"{}\",\
             \"link\":\"{}\",\"host\":\"{}\",\"prefilled\":{}}},\
             \"rects\":{{{rects}}},\
             \"qr\":{{\"text\":\"{}\",\"version\":{},\"modules\":{},\"matrix\":\"{}\"}}}}",
            self.screen.name(),
            js(&self.name.text),
            js(&self.new_room.text),
            js(&self.new_pass.text),
            js(&self.join_room.text),
            js(&self.join_pass.text),
            self.error.as_deref().map(|e| format!("\"{}\"", js(e))).unwrap_or("null".into()),
            js(&self.room),
            js(&self.passcode),
            js(&self.link),
            js(&self.host),
            self.prefilled,
            js(&self.qr_text),
            self.qr_version,
            self.qr_modules,
            self.qr_matrix,
        );
        hooks::report(&json);
    }

    fn rect_list(&self) -> [(&'static str, &Live<[f32; 4]>); 13] {
        [
            ("f-name", &self.rects.name),
            ("f-new-room", &self.rects.new_room),
            ("f-passcode", &self.rects.new_pass),
            ("b-random", &self.rects.random),
            ("b-create", &self.rects.create),
            ("f-room", &self.rects.join_room),
            ("f-join-passcode", &self.rects.join_pass),
            ("b-join", &self.rects.join),
            ("share-qr", &self.rects.qr),
            ("video-tile", &self.rects.tile),
            ("b-enter", &self.rects.enter),
            ("b-share-back", &self.rects.back),
            ("b-copy-link", &self.rects.copy_link),
        ]
    }
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    let dark = cx.system_dark();
    let t = tok::theme(dark);
    let [top, right, bottom, left] = cx.safe_area();
    let body = match s.screen {
        Screen::Welcome => welcome(s, dark),
        Screen::Share => share(s, dark),
        Screen::Meeting => meeting(s, dark),
    };
    col()
        .w_full()
        .h_full()
        .pt(20.0 + top)
        .pr(20.0 + right)
        .pb(20.0 + bottom)
        .pl(20.0 + left)
        .gap(14.0)
        .fill(t.bg)
        .child(body)
}

fn heading(s: impl Into<String>, size: f32) -> El {
    text(s.into()).font(TextStyle::new(size, 600.0))
}

fn field(label: &str, hint: &str) -> (El, El) {
    (heading(label, 12.0), heading(hint, 11.0))
}

fn button(label: &str, accent: bool, dark: bool) -> El {
    let t = tok::theme(dark);
    el()
        .h(42.0)
        .px(16.0)
        .radius(10.0)
        .center()
        .focusable(true)
        .fill(if accent { oklch_accent() } else { t.control_off })
        .child(text(label.to_string()).font(type_::LABEL).color(if accent { t.knob } else { t.text }))
}

fn oklch_accent() -> rune::Color {
    rune::oklch(0.60, 0.17, 258.0)
}

fn welcome(s: &State, dark: bool) -> El {
    let t = tok::theme(dark);
    let error = s.error.as_ref().map(|message| {
        text(message.clone()).font(type_::LABEL).color(rune::oklch(0.66, 0.19, 25.0))
    });
    let name_field = text_input(&s.name, type_::BODY)
        .key("f-name")
        .label("Your name")
        .placeholder("How others will see you", t.text_secondary)
        .color(t.text)
        .single_line()
        .w_full()
        .h(42.0)
        .padding(10.0)
        .radius(10.0)
        .fill(t.control_track)
        .drawn_rect_into(&s.rects.name)
        .on_edit(|s: &mut State| &mut s.name)
        .on_submit(|_s: &mut State, _tx: &mut rune::Tx| {});

    let (room_label, room_hint) = field("Meeting ID", "4-64 characters, no spaces");
    let create_card = col()
        .w(400.0)
        .padding(18.0)
        .gap(8.0)
        .radius(16.0)
        .fill(t.card)
        .child(heading("Start a meeting", 18.0))
        .child(
            text("You become the host. The ID is yours to choose; a passcode is optional.".to_string())
                .font(type_::LABEL)
                .color(t.text_secondary),
        )
        .child(room_label)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    text_input(&s.new_room, type_::BODY)
                        .key("f-new-room")
                        .label("Meeting ID")
                        .placeholder("e.g. Rust-Sync#2026", t.text_secondary)
                        .color(t.text)
                        .single_line()
                        .grow(1.0)
                        .h(42.0)
                        .padding(10.0)
                        .radius(10.0)
                        .fill(t.control_track)
                        .drawn_rect_into(&s.rects.new_room)
                        .on_edit(|s: &mut State| &mut s.new_room),
                )
                .child(
                    button("Random ID", false, dark)
                        .key("b-random")
                        .drawn_rect_into(&s.rects.random)
                        .on_press(|s: &mut State| {
                            s.new_room = TextEdit::new(random_room_id());
                            s.error = None;
                        }),
                ),
        )
        .child(room_hint)
        .child(
            text_input(&s.new_pass, type_::BODY)
                .key("f-passcode")
                .label("Passcode")
                .placeholder("optional", t.text_secondary)
                .color(t.text)
                .single_line()
                .secure()
                .w_full()
                .h(42.0)
                .padding(10.0)
                .radius(10.0)
                .fill(t.control_track)
                .drawn_rect_into(&s.rects.new_pass)
                .on_edit(|s: &mut State| &mut s.new_pass),
        )
        .child(
            button("Create and share", true, dark)
                .key("b-create")
                .drawn_rect_into(&s.rects.create)
                .on_press(|s: &mut State| create(s)),
        );

    let join_card = col()
        .w(400.0)
        .padding(18.0)
        .gap(8.0)
        .radius(16.0)
        .fill(t.card)
        .child(heading("Join a meeting", 18.0))
        .child(
            text("Type the meeting ID you were given, or open the invitation link.".to_string())
                .font(type_::LABEL)
                .color(t.text_secondary),
        )
        .child(heading("Meeting ID", 12.0))
        .child(
            text_input(&s.join_room, type_::BODY)
                .key("f-room")
                .label("Meeting ID")
                .placeholder("Rust-Sync#2026", t.text_secondary)
                .color(t.text)
                .single_line()
                .w_full()
                .h(42.0)
                .padding(10.0)
                .radius(10.0)
                .fill(t.control_track)
                .drawn_rect_into(&s.rects.join_room)
                .on_edit(|s: &mut State| &mut s.join_room),
        )
        .child(
            text_input(&s.join_pass, type_::BODY)
                .key("f-join-passcode")
                .label("Passcode")
                .placeholder("optional", t.text_secondary)
                .color(t.text)
                .single_line()
                .secure()
                .w_full()
                .h(42.0)
                .padding(10.0)
                .radius(10.0)
                .fill(t.control_track)
                .drawn_rect_into(&s.rects.join_pass)
                .on_edit(|s: &mut State| &mut s.join_pass),
        )
        .child(
            button("Join", true, dark)
                .key("b-join")
                .drawn_rect_into(&s.rects.join)
                .on_press(|s: &mut State| join(s)),
        );

    let mut page = col().w_full().gap(12.0).child(heading("Start or join a meeting", 28.0)).child(
        text("No account needed. The host chooses the meeting ID and, if they want, a passcode.".to_string())
            .font(type_::BODY)
            .color(t.text_secondary),
    );
    if let Some(error) = error {
        page = page.child(error);
    }
    page = page
        .child(heading("Your name", 12.0))
        .child(name_field)
        .child(row().w_full().gap(14.0).child(create_card).child(join_card))
        .child(
            col()
                .w_full()
                .padding(12.0)
                .gap(4.0)
                .radius(12.0)
                .fill(t.card)
                .child(text(VI_SAMPLE.to_string()).font(type_::BODY).color(t.text))
                .child(
                    text("Sample text for glyph coverage; typing Vietnamese is measured on the fields above.".to_string())
                        .font(type_::LABEL)
                        .color(t.text_secondary),
                ),
        )
        .child(
            text(if s.prefilled { "Fragment link read: the join form is filled in." } else { "" }.to_string())
                .font(type_::LABEL)
                .color(t.text_secondary),
        );
    page
}

fn share(s: &State, dark: bool) -> El {
    let t = tok::theme(dark);
    let pass_block = if s.passcode.is_empty() {
        col().gap(2.0)
    } else {
        col()
            .gap(2.0)
            .child(text("Passcode".to_string()).font(type_::LABEL).color(t.text_secondary))
            .child(text(s.passcode.clone()).font(TextStyle::new(20.0, 500.0)).color(t.text))
    };
    let details = col()
        .w(380.0)
        .padding(18.0)
        .gap(10.0)
        .radius(16.0)
        .fill(t.card)
        .child(heading("Details", 18.0))
        .child(text("Meeting ID".to_string()).font(type_::LABEL).color(t.text_secondary))
        .child(text(s.room.clone()).font(TextStyle::new(26.0, 600.0)).color(t.text))
        .child(pass_block)
        .child(text("Invitation link".to_string()).font(type_::LABEL).color(t.text_secondary))
        .child(text(s.link.clone()).font(TextStyle::new(12.0, 400.0)).color(t.text).selectable(true))
        .child(
            text("The part after # is read by the browser alone: it never reaches the server.".to_string())
                .font(TextStyle::new(11.0, 400.0))
                .color(t.text_secondary),
        )
        .child(
            button("Copy link", false, dark)
                .key("b-copy-link")
                .drawn_rect_into(&s.rects.copy_link)
                .on_press_tx(|s: &mut State, tx: &mut rune::Tx| {
                    if !s.link.is_empty() {
                        tx.copy(s.link.clone());
                    }
                }),
        )
        .child(
            text(format!("Host: {}", s.host))
                .font(type_::LABEL)
                .color(t.text_secondary),
        )
        .child(
            row()
                .gap(8.0)
                .child(
                    button("Enter the meeting", true, dark)
                        .key("b-enter")
                        .drawn_rect_into(&s.rects.enter)
                        .on_press(|s: &mut State| s.screen = Screen::Meeting),
                )
                .child(
                    button("Done", false, dark)
                        .key("b-share-back")
                        .drawn_rect_into(&s.rects.back)
                        .on_press(|s: &mut State| s.screen = Screen::Welcome),
                ),
        );

    let qr_card = col()
        .padding(18.0)
        .gap(10.0)
        .radius(16.0)
        .fill(t.card)
        .child(heading("QR code", 18.0))
        .child(
            el()
                .key("share-qr")
                .size(240.0, 240.0)
                .radius(8.0)
                .fill(t.knob)
                .pixels(&s.qr)
                .drawn_rect_into(&s.rects.qr),
        )
        .child(
            text("Scanning this opens the meeting with the ID and passcode filled in.".to_string())
                .font(TextStyle::new(11.0, 400.0))
                .color(t.text_secondary),
        )
        .child(
            text(format!("{} modules, version {}", s.qr_modules, s.qr_version))
                .font(type_::LABEL)
                .color(t.text_secondary),
        );

    let mut page = col()
        .w_full()
        .gap(12.0)
        .child(heading("Share the meeting", 28.0))
        .child(
            text("Send the link or show the code. Download PNG and Print are browser features the canvas does not have."
                .to_string())
                .font(type_::BODY)
                .color(t.text_secondary),
        )
        .child(row().w_full().gap(14.0).child(details).child(qr_card));
    if let Some(error) = &s.error {
        page = page.child(text(error.clone()).font(type_::LABEL).color(t.text_secondary));
    }
    page
}

fn meeting(s: &State, dark: bool) -> El {
    let t = tok::theme(dark);
    col()
        .w_full()
        .gap(12.0)
        .child(heading(format!("In {} — {}", s.room, s.host), 24.0))
        .child(
            text("The rectangle below is where a remote video has to appear. The canvas cannot decode one; in the hybrid probe a DOM <video> is aligned to it.".to_string())
                .font(type_::BODY)
                .color(t.text_secondary),
        )
        .child(
            el()
                .key("video-tile")
                .w_full()
                .h(360.0)
                .radius(14.0)
                .center()
                .fill(rune::oklch(0.10, 0.0, 0.0))
                .drawn_rect_into(&s.rects.tile)
                .child(text("remote video".to_string()).font(type_::BODY).color(t.text_secondary)),
        )
        .child(
            button("Back", false, dark)
                .key("b-share-back")
                .drawn_rect_into(&s.rects.back)
                .on_press(|s: &mut State| s.screen = Screen::Share),
        )
}

fn spec() -> AppSpec<State> {
    let mut spec = AppSpec::new("Zoom Rust — Rune spike", (1280.0, 800.0), init, view);
    spec.poll = Some(|s: &mut State, _t: f64, _tx: &mut rune::Tx| {
        s.report();
        false
    });
    spec
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen::prelude::wasm_bindgen(start))]
pub fn start() {
    #[cfg(target_arch = "wasm32")]
    {
        if let Err(e) = rune::App::new(spec()).canvas_id("app").full_viewport().try_run() {
            hooks::fail(&e);
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    rune::run(spec());
}

/// A minimal JSON string escaper: the probe parses this, so quotes and control
/// characters in a user-typed name or passcode must not break the object.
fn js(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Percent-encoding as `URLSearchParams` does it (space is `+`).
fn form_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => out.push(char::from(b)),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn form_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let high = char::from(bytes[i + 1]).to_digit(16);
                let low = char::from(bytes[i + 2]).to_digit(16);
                match (high, low) {
                    (Some(high), Some(low)) => {
                        out.push((high * 16 + low) as u8);
                        i += 3;
                    }
                    _ => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `#join=<room>&passcode=<pass>`, as the welcome screen's prefill reads it.
fn parse_fragment(hash: &str) -> Option<(String, String)> {
    let query = hash.trim_start_matches('#');
    if query.is_empty() {
        return None;
    }
    let mut join = None;
    let mut passcode = String::new();
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        match key {
            "join" => join = Some(form_decode(value)),
            "passcode" => passcode = form_decode(value),
            _ => {}
        }
    }
    join.map(|room| (room, passcode))
}

/// A readable ID with a special character in it, mirroring `randomRoomId()` in
/// the TypeScript app: the alphabet drops characters that read as each other.
fn random_room_id() -> String {
    const WORDS: [&str; 6] = ["Rust", "Sync", "Node", "Huddle", "Meet", "Relay"];
    const SYMBOLS: [char; 6] = ['#', '!', '@', '%', '^', '&'];
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let bytes = hooks::random(9);
    let block = |slice: &[u8]| -> String {
        slice.iter().map(|b| char::from(ALPHABET[usize::from(*b) % ALPHABET.len()])).collect()
    };
    format!(
        "{}-{}{}{}",
        WORDS[usize::from(bytes[0]) % WORDS.len()],
        block(&bytes[1..5]),
        SYMBOLS[usize::from(bytes[5]) % SYMBOLS.len()],
        block(&bytes[6..9]),
    )
}

#[cfg(target_arch = "wasm32")]
mod hooks {
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen(inline_js = "
export function s7_location() {
    return [location.origin, location.pathname, location.hash].join('\\n');
}
export function s7_report(json) {
    const zr = window.__zr || (window.__zr = { state: null, rects: {}, qr: null, reports: 0 });
    const parsed = JSON.parse(json);
    zr.state = parsed.state;
    zr.rects = parsed.rects;
    zr.qr = parsed.qr;
    zr.reports = (zr.reports || 0) + 1;
}
export function s7_random(n) {
    const bytes = new Uint8Array(n);
    crypto.getRandomValues(bytes);
    return Array.from(bytes).map(b => b.toString(16).padStart(2, '0')).join('');
}
export function s7_clear_hash() {
    history.replaceState(null, '', location.pathname + location.search);
}
export function s7_fail(message) {
    const status = document.createElement('div');
    status.id = 'rune-error';
    status.textContent = message;
    document.body.appendChild(status);
    console.error(message);
}
")]
    extern "C" {
        fn s7_location() -> String;
        fn s7_report(json: &str);
        fn s7_random(n: u32) -> String;
        fn s7_clear_hash();
        fn s7_fail(message: &str);
    }

    pub struct Location {
        pub origin: String,
        pub path: String,
        pub hash: String,
    }

    impl Location {
        /// The page's own address without the fragment: what an invite is built on.
        pub fn base(&self) -> String {
            if self.origin.is_empty() {
                // Native runs (headless snapshots) have no page; keep the shape.
                return "https://meet.invalid/".into();
            }
            format!("{}{}", self.origin, self.path)
        }
    }

    pub fn location() -> Location {
        let raw = s7_location();
        let mut lines = raw.lines();
        Location {
            origin: lines.next().unwrap_or_default().to_string(),
            path: lines.next().unwrap_or("/").to_string(),
            hash: lines.next().unwrap_or_default().to_string(),
        }
    }

    pub fn report(json: &str) {
        s7_report(json);
    }

    pub fn random(n: usize) -> Vec<u8> {
        let hex = s7_random(n as u32);
        let parsed: Vec<u8> = hex
            .as_bytes()
            .chunks(2)
            .filter_map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
            .collect();
        if parsed.len() == n { parsed } else { vec![0; n] }
    }

    /// Drop the fragment from the address bar once the passcode has been read.
    pub fn clear_hash() {
        s7_clear_hash();
    }

    pub fn fail(message: &str) {
        s7_fail(message);
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub mod hooks {
    pub struct Location {
        pub origin: String,
        pub path: String,
        pub hash: String,
    }

    impl Location {
        pub fn base(&self) -> String {
            "https://meet.invalid/".into()
        }
    }

    pub fn location() -> Location {
        Location { origin: String::new(), path: "/".into(), hash: String::new() }
    }

    pub fn report(_json: &str) {}

    pub fn random(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i as u8).wrapping_mul(37).wrapping_add(11)).collect()
    }

    pub fn clear_hash() {}

    pub fn fail(_message: &str) {}
}