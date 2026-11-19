//! S7 alt-spike: the welcome form in Leptos (CSR).
//!
//! A size-measurement harness, not a port. It has the shape of
//! `web/src/screens/welcome.ts`: a name field, a meeting-ID field, a Random ID
//! button that fills the ID field, and a create button that reports an empty
//! name. State is reactive signals, not static markup.

use leptos::prelude::*;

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
fn App() -> impl IntoView {
    let (name, set_name) = signal(String::new());
    let (room, set_room) = signal(String::new());
    let (error, set_error) = signal(None::<String>);

    let on_random = move |_| {
        set_room.set(random_room_id());
        set_error.set(None);
    };
    let on_create = move |_| {
        if name.get().trim().is_empty() {
            set_error.set(Some("Enter your name first.".into()));
        } else if room.get().trim().is_empty() {
            set_error.set(Some("Enter a meeting ID.".into()));
        } else {
            set_error.set(None);
        }
    };

    view! {
        <section class="card">
            <h1>"Start a meeting"</h1>
            <p class="hint">"You become the host. The ID is yours to choose."</p>

            <label for="f-name">"Your name"</label>
            <input
                id="f-name"
                type="text"
                placeholder="How others will see you"
                prop:value=move || name.get()
                on:input=move |ev| set_name.set(event_target_value(&ev))
            />

            <label for="f-new-room">"Meeting ID"</label>
            <div class="row">
                <input
                    id="f-new-room"
                    type="text"
                    placeholder="e.g. Rust-Sync#2026"
                    prop:value=move || room.get()
                    on:input=move |ev| set_room.set(event_target_value(&ev))
                />
                <button id="b-random" type="button" on:click=on_random>
                    "Random ID"
                </button>
            </div>

            <button id="b-create" type="button" on:click=on_create>
                "Create and share"
            </button>

            <p id="welcome-error" class="error">
                {move || error.get().unwrap_or_default()}
            </p>
        </section>
    }
}

/// Mount into the page's `<div id="app">`. `wasm_bindgen(start)` runs this when
/// `init()` resolves on the JS side.
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    use wasm_bindgen::JsCast;
    let root = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id("app"))
        .expect("#app is missing")
        .dyn_into::<web_sys::HtmlElement>()
        .expect("#app is not an element");
    leptos::mount::mount_to(root, || view! { <App/> }).forget();
}
