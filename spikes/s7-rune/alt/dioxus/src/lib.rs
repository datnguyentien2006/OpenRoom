//! S7 alt-spike: the welcome form in Dioxus (web).
//!
//! A size-measurement harness, not a port. It has the shape of
//! `web/src/screens/welcome.ts`: a name field, a meeting-ID field, a Random ID
//! button that fills the ID field, and a create button that reports an empty
//! name. State is reactive signals, not static markup.

use dioxus::prelude::*;

const WORDS: [&str; 6] = ["Rust", "Sync", "Node", "Huddle", "Meet", "Relay"];
const SYMBOLS: [char; 6] = ['#', '!', '@', '%', '^', '&'];
const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";

/// A readable ID with a special character in it, mirroring `randomRoomId()` in
/// the TypeScript app.
fn random_room_id() -> String {
    let pick = |n: usize| (js_sys::Math::random() * n as f64) as usize;
    let block = |len: usize| -> String {
        (0..len).map(|_| ALPHABET[pick(ALPHABET.len())] as char).collect()
    };
    format!(
        "{}-{}{}{}",
        WORDS[pick(WORDS.len())],
        block(4),
        SYMBOLS[pick(SYMBOLS.len())],
        block(3),
    )
}

#[component]
fn App() -> Element {
    let mut name = use_signal(String::new);
    let mut room = use_signal(String::new);
    let mut error = use_signal(|| Option::<String>::None);

    rsx! {
        section { class: "card",
            h1 { "Start a meeting" }
            p { class: "hint", "You become the host. The ID is yours to choose." }

            label { r#for: "f-name", "Your name" }
            input {
                id: "f-name",
                r#type: "text",
                placeholder: "How others will see you",
                value: "{name}",
                oninput: move |ev| name.set(ev.value()),
            }

            label { r#for: "f-new-room", "Meeting ID" }
            div { class: "row",
                input {
                    id: "f-new-room",
                    r#type: "text",
                    placeholder: "e.g. Rust-Sync#2026",
                    value: "{room}",
                    oninput: move |ev| room.set(ev.value()),
                }
                button {
                    id: "b-random",
                    r#type: "button",
                    onclick: move |_| {
                        room.set(random_room_id());
                        error.set(None);
                    },
                    "Random ID"
                }
            }

            button {
                id: "b-create",
                r#type: "button",
                onclick: move |_| {
                    if name().trim().is_empty() {
                        error.set(Some("Enter your name first.".into()));
                    } else if room().trim().is_empty() {
                        error.set(Some("Enter a meeting ID.".into()));
                    } else {
                        error.set(None);
                    }
                },
                "Create and share"
            }

            p { id: "welcome-error", class: "error", {error().unwrap_or_default()} }
        }
    }
}

/// Mount into the page's `<div id="app">`. `wasm_bindgen(start)` runs this when
/// `init()` resolves on the JS side.
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    dioxus::LaunchBuilder::web()
        .with_cfg(dioxus_web::Config::new().rootname("app"))
        .launch(App);
}
