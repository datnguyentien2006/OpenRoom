// S2 UI spike, JS side: the SAME gallery state machine as src/lib.rs, in plain
// JavaScript — the "thin TS layer" candidate. Same tile model, same update
// rule, same write-only-on-change discipline, so the only difference from the
// wasm variant is the runtime doing the work.
//
// Exposed as window.GalleryJS with the same three methods the wasm build
// exports, so the harness page cannot tell them apart.

function classOf(speaking, muted, hand, quality) {
  let c = 'tile q' + quality;
  if (speaking) c += ' speaking';
  if (muted) c += ' muted';
  if (hand) c += ' hand';
  return c;
}

class Gallery {
  constructor(root, n) {
    const doc = document;
    this.tiles = [];
    this.speaking = -1;
    this.domWrites = 0;
    for (let i = 0; i < n; i++) {
      const tile = doc.createElement('div');
      tile.className = 'tile q0';

      const slot = doc.createElement('div');
      slot.className = 'slot';
      tile.appendChild(slot);

      const name = doc.createElement('span');
      name.className = 'name';
      name.textContent = 'p' + String(i).padStart(3, '0');
      tile.appendChild(name);

      const mute = doc.createElement('span');
      mute.className = 'badge mute';
      mute.textContent = 'm';
      tile.appendChild(mute);

      const hand = doc.createElement('span');
      hand.className = 'badge hand';
      hand.textContent = 'H';
      tile.appendChild(hand);

      const rate = doc.createElement('span');
      rate.className = 'rate';
      rate.textContent = '0 kbps';
      tile.appendChild(rate);

      root.appendChild(tile);
      this.tiles.push({
        root: tile, rateEl: rate,
        speaking: false, muted: false, hand: false, quality: 0, lastRate: 0,
      });
    }
  }

  tick(n) {
    const t = this.tiles.length;

    const speaker = Math.floor(n / 3) % t;
    if (speaker !== this.speaking) {
      if (this.speaking >= 0) {
        const old = this.tiles[this.speaking];
        old.speaking = false;
        old.root.className = classOf(old.speaking, old.muted, old.hand, old.quality);
        this.domWrites++;
      }
      const neu = this.tiles[speaker];
      neu.speaking = true;
      neu.root.className = classOf(neu.speaking, neu.muted, neu.hand, neu.quality);
      this.domWrites++;
      this.speaking = speaker;
    }

    const m = (n * 7) % t;
    const h = (n * 13) % t;
    this.tiles[m].muted = !this.tiles[m].muted;
    this.tiles[m].root.className = classOf(this.tiles[m].speaking, this.tiles[m].muted, this.tiles[m].hand, this.tiles[m].quality);
    this.domWrites++;
    this.tiles[h].hand = !this.tiles[h].hand;
    this.tiles[h].root.className = classOf(this.tiles[h].speaking, this.tiles[h].muted, this.tiles[h].hand, this.tiles[h].quality);
    this.domWrites++;

    for (let i = 0; i < this.tiles.length; i++) {
      const quality = (n + i) % 5;
      const rate = 250000 + ((n * 1000 + i * 137) % 2000000);
      const tile = this.tiles[i];
      if (quality !== tile.quality) {
        tile.quality = quality;
        tile.root.className = classOf(tile.speaking, tile.muted, tile.hand, tile.quality);
        this.domWrites++;
      }
      if (rate !== tile.lastRate) {
        tile.lastRate = rate;
        tile.rateEl.textContent = Math.floor(rate / 1000) + ' kbps';
        this.domWrites++;
      }
    }
  }

  domWrites_() { return this.domWrites; }

  heapPages() { return null; } // no linear memory on the JS side
}

window.GalleryJS = Gallery;
