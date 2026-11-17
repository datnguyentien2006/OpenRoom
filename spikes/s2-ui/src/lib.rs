//! S2 UI spike, Rust side: the gallery state machine that drives a meeting's
//! participant grid, compiled to wasm and writing the DOM through web-sys.
//!
//! The point of the spike is the cost of the language boundary and of doing
//! DOM work from wasm, so the state machine here is deliberately identical to
//! the plain-JS one in `web/gallery.js`: same tile model, same update rule,
//! same number of DOM writes per tick. Only the runtime differs.
//!
//! Per tick, for `n` tiles:
//!   * the speaking ring moves one tile (every 3rd tick),
//!   * one tile toggles mute, another toggles the raised hand,
//!   * every tile's quality class and bitrate text are refreshed (the bitrate
//!     text changes every tick for every tile).

use wasm_bindgen::prelude::*;

fn class_of(speaking: bool, muted: bool, hand: bool, quality: u8) -> String {
    let mut class = String::from("tile q");
    class.push((b'0' + quality) as char);
    if speaking {
        class.push_str(" speaking");
    }
    if muted {
        class.push_str(" muted");
    }
    if hand {
        class.push_str(" hand");
    }
    class
}

struct Tile {
    root: web_sys::Element,
    rate_el: web_sys::Element,
    speaking: bool,
    muted: bool,
    hand: bool,
    quality: u8,
    last_rate: u32,
}

impl Tile {
    fn refresh_class(&mut self) {
        let class = class_of(self.speaking, self.muted, self.hand, self.quality);
        self.root.set_class_name(&class);
    }
}

#[wasm_bindgen]
pub struct Gallery {
    tiles: Vec<Tile>,
    speaking: usize,
    dom_writes: u64,
}

#[wasm_bindgen]
impl Gallery {
    /// Build `n` tiles under `root`. Each tile: a video slot, a name, a mute
    /// badge, a hand badge and a bitrate readout; state classes live on the
    /// tile root.
    #[wasm_bindgen(constructor)]
    pub fn new(root: &web_sys::Element, n: usize) -> Gallery {
        let doc = web_sys::window().unwrap().document().unwrap();
        let mut tiles = Vec::with_capacity(n);
        for i in 0..n {
            let tile = doc.create_element("div").unwrap();
            tile.set_class_name("tile q0");

            let slot = doc.create_element("div").unwrap();
            slot.set_class_name("slot");
            tile.append_child(&slot).unwrap();

            let name = doc.create_element("span").unwrap();
            name.set_class_name("name");
            name.set_text_content(Some(&format!("p{i:03}")));
            tile.append_child(&name).unwrap();

            let mute = doc.create_element("span").unwrap();
            mute.set_class_name("badge mute");
            mute.set_text_content(Some("m"));
            tile.append_child(&mute).unwrap();

            let hand = doc.create_element("span").unwrap();
            hand.set_class_name("badge hand");
            hand.set_text_content(Some("H"));
            tile.append_child(&hand).unwrap();

            let rate = doc.create_element("span").unwrap();
            rate.set_class_name("rate");
            rate.set_text_content(Some("0 kbps"));
            tile.append_child(&rate).unwrap();

            root.append_child(&tile).unwrap();
            tiles.push(Tile {
                root: tile,
                rate_el: rate,
                speaking: false,
                muted: false,
                hand: false,
                quality: 0,
                last_rate: 0,
            });
        }
        Gallery {
            tiles,
            speaking: usize::MAX,
            dom_writes: 0,
        }
    }

    /// One UI tick: rotate the speaker, toggle two badges, refresh every
    /// tile's quality class and bitrate text. Writes only on change, exactly
    /// like the JS variant. (u32, not u64: u64 crosses the boundary as
    /// BigInt, and no real UI tick counter ever needs that.)
    pub fn tick(&mut self, n: u32) {
        let t = self.tiles.len() as u32;

        // The speaking ring moves every 3rd tick.
        let speaker = ((n / 3) % t) as usize;
        if speaker != self.speaking {
            if self.speaking < self.tiles.len() {
                let old = &mut self.tiles[self.speaking];
                old.speaking = false;
                old.refresh_class();
                self.dom_writes += 1;
            }
            let new = &mut self.tiles[speaker];
            new.speaking = true;
            new.refresh_class();
            self.dom_writes += 1;
            self.speaking = speaker;
        }

        // One mute toggle, one hand toggle per tick.
        let m = ((n * 7) % t) as usize;
        let h = ((n * 13) % t) as usize;
        let tile = &mut self.tiles[m];
        tile.muted = !tile.muted;
        tile.refresh_class();
        self.dom_writes += 1;
        let tile = &mut self.tiles[h];
        tile.hand = !tile.hand;
        tile.refresh_class();
        self.dom_writes += 1;

        // Every tile: quality class + bitrate text. The bitrate changes every
        // tick for every tile, so the text writes are the bulk of the work.
        for i in 0..self.tiles.len() {
            let iu = i as u32;
            let quality = ((n + iu) % 5) as u8;
            let rate = (250_000u32 + (n * 1_000 + iu * 137) % 2_000_000) as u32;
            let tile = &mut self.tiles[i];
            if quality != tile.quality {
                tile.quality = quality;
                tile.refresh_class();
                self.dom_writes += 1;
            }
            if rate != tile.last_rate {
                tile.last_rate = rate;
                tile.rate_el.set_text_content(Some(&format!("{} kbps", rate / 1000)));
                self.dom_writes += 1;
            }
        }
    }

    /// Total DOM writes performed (the identical-write guarantee is checkable).
    /// u32 export: u64 crosses the boundary as BigInt, which JSON chokes on.
    pub fn dom_writes(&self) -> u32 {
        self.dom_writes as u32
    }

    /// wasm linear memory in 64 KiB pages.
    pub fn heap_pages(&self) -> u32 {
        core::arch::wasm32::memory_size::<0>() as u32
    }
}
