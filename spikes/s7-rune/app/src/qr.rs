//! QR codes: byte mode, error-correction level M, versions 1 to 40.
//!
//! The tables are the standard's (ISO/IEC 18004), written out as in
//! `qrcode-generator` 1.4.4 by Kazuhiko Arase (MIT) — the encoder the
//! TypeScript UI uses — so both sides produce the same class of symbol for the
//! same text: byte mode, the smallest version that fits, level M. Mask choice
//! follows the standard's four penalty rules; two encoders may pick different
//! (equally valid) masks, which is why the spike checks the result with a
//! decoder rather than by comparing matrices.

/// Error-correction blocks for level M, per version: `[count, total, data]`,
/// repeated for a second group when a version splits into two block sizes.
const BLOCKS_M: [&[u16]; 40] = [
    &[1, 26, 16],
    &[1, 44, 28],
    &[1, 70, 44],
    &[2, 50, 32],
    &[2, 67, 43],
    &[4, 43, 27],
    &[4, 49, 31],
    &[2, 60, 38, 2, 61, 39],
    &[3, 58, 36, 2, 59, 37],
    &[4, 69, 43, 1, 70, 44],
    &[1, 80, 50, 4, 81, 51],
    &[6, 58, 36, 2, 59, 37],
    &[8, 59, 37, 1, 60, 38],
    &[4, 64, 40, 5, 65, 41],
    &[5, 65, 41, 5, 66, 42],
    &[7, 73, 45, 3, 74, 46],
    &[10, 74, 46, 1, 75, 47],
    &[9, 69, 43, 4, 70, 44],
    &[3, 70, 44, 11, 71, 45],
    &[3, 67, 41, 13, 68, 42],
    &[17, 68, 42],
    &[17, 74, 46],
    &[4, 75, 47, 14, 76, 48],
    &[6, 73, 45, 14, 74, 46],
    &[8, 75, 47, 13, 76, 48],
    &[19, 74, 46, 4, 75, 47],
    &[22, 73, 45, 3, 74, 46],
    &[3, 73, 45, 23, 74, 46],
    &[21, 73, 45, 7, 74, 46],
    &[19, 75, 47, 10, 76, 48],
    &[2, 74, 46, 29, 75, 47],
    &[10, 74, 46, 23, 75, 47],
    &[14, 74, 46, 21, 75, 47],
    &[14, 74, 46, 23, 75, 47],
    &[12, 75, 47, 26, 76, 48],
    &[6, 75, 47, 34, 76, 48],
    &[29, 74, 46, 14, 75, 47],
    &[13, 74, 46, 32, 75, 47],
    &[40, 75, 47, 7, 76, 48],
    &[18, 75, 47, 31, 76, 48],
];

/// Alignment-pattern centres per version (empty for version 1).
const ALIGN: [&[u8]; 40] = [
    &[],
    &[6, 18],
    &[6, 22],
    &[6, 26],
    &[6, 30],
    &[6, 34],
    &[6, 22, 38],
    &[6, 24, 42],
    &[6, 26, 46],
    &[6, 28, 50],
    &[6, 30, 54],
    &[6, 32, 58],
    &[6, 34, 62],
    &[6, 26, 46, 66],
    &[6, 26, 48, 70],
    &[6, 26, 50, 74],
    &[6, 30, 54, 78],
    &[6, 30, 56, 82],
    &[6, 30, 58, 86],
    &[6, 34, 62, 90],
    &[6, 28, 50, 72, 94],
    &[6, 26, 50, 74, 98],
    &[6, 30, 54, 78, 102],
    &[6, 28, 54, 80, 106],
    &[6, 32, 58, 84, 110],
    &[6, 30, 58, 86, 114],
    &[6, 34, 62, 90, 118],
    &[6, 26, 50, 74, 98, 122],
    &[6, 30, 54, 78, 102, 126],
    &[6, 26, 52, 78, 104, 130],
    &[6, 30, 56, 82, 108, 134],
    &[6, 34, 60, 86, 112, 138],
    &[6, 30, 58, 86, 114, 142],
    &[6, 34, 62, 90, 118, 146],
    &[6, 30, 54, 78, 102, 126, 150],
    &[6, 24, 50, 76, 102, 128, 154],
    &[6, 28, 54, 80, 106, 132, 158],
    &[6, 32, 58, 84, 110, 136, 162],
    &[6, 26, 54, 82, 110, 138, 166],
    &[6, 30, 58, 86, 114, 142, 170],
];

/// A drawn symbol: `size` modules a side, row-major, dark modules set.
pub struct Code {
    pub version: u8,
    pub size: usize,
    dark: Vec<bool>,
}

impl Code {
    pub fn module(&self, x: usize, y: usize) -> bool {
        self.dark[y * self.size + x]
    }

    /// The symbol as straight-alpha RGBA rows: black modules on white, with
    /// `quiet` modules of white margin on every side, each module `px` pixels.
    pub fn rgba(&self, px: u32, quiet: u32) -> (u32, u32, Vec<u8>) {
        let side_modules = self.size as u32 + quiet * 2;
        let side = side_modules * px;
        let mut rgba = vec![0xff; (side * side * 4) as usize];
        for y in 0..self.size {
            for x in 0..self.size {
                if !self.module(x, y) {
                    continue;
                }
                let x0 = (x as u32 + quiet) * px;
                let y0 = (y as u32 + quiet) * px;
                for dy in 0..px {
                    let row = ((y0 + dy) * side + x0) as usize * 4;
                    for dx in 0..px {
                        let at = row + dx as usize * 4;
                        rgba[at..at + 3].fill(0);
                    }
                }
            }
        }
        (side, side, rgba)
    }
}

/// The smallest symbol that holds `bytes` at level M, or `None` past version 40.
pub fn encode(bytes: &[u8]) -> Option<Code> {
    let version = (1u8..=40).find(|v| {
        let capacity = data_codewords(*v) * 8;
        let needed = 4 + count_bits(*v) + 8 * bytes.len() as u32;
        capacity >= needed
    })?;

    let mut bits: Vec<bool> = Vec::new();
    push_bits(&mut bits, 0b0100, 4);
    push_bits(&mut bits, bytes.len() as u32, count_bits(version));
    for &b in bytes {
        push_bits(&mut bits, u32::from(b), 8);
    }
    let capacity_bits = data_codewords(version) * 8;
    for _ in 0..(capacity_bits - bits.len() as u32).min(4) {
        bits.push(false);
    }
    while bits.len() % 8 != 0 {
        bits.push(false);
    }
    let mut data = Vec::with_capacity(capacity_bits as usize / 8);
    for chunk in bits.chunks(8) {
        data.push(chunk.iter().fold(0u8, |acc, &b| (acc << 1) | u8::from(b)));
    }
    let mut pad = [0xECu8, 0x11].into_iter().cycle();
    while data.len() < capacity_bits as usize / 8 {
        data.push(pad.next()?);
    }

    let groups = block_groups(version);
    let mut data_blocks: Vec<Vec<u8>> = Vec::new();
    let mut ecc_blocks: Vec<Vec<u8>> = Vec::new();
    let mut at = 0usize;
    for &(count, total, len) in &groups {
        for _ in 0..count {
            let len = len as usize;
            let block = &data[at..at + len];
            at += len;
            data_blocks.push(block.to_vec());
            ecc_blocks.push(reed_solomon(block, total as usize - len));
        }
    }
    let mut codewords = Vec::with_capacity(data.len() + ecc_blocks.iter().map(Vec::len).sum::<usize>());
    let widest = groups.iter().map(|&(_, _, len)| len as usize).max()?;
    for i in 0..widest {
        for block in &data_blocks {
            if let Some(&b) = block.get(i) {
                codewords.push(b);
            }
        }
    }
    let widest_ecc = groups.iter().map(|&(_, total, len)| (total - len) as usize).max()?;
    for i in 0..widest_ecc {
        for block in &ecc_blocks {
            if let Some(&b) = block.get(i) {
                codewords.push(b);
            }
        }
    }

    Some(draw(version, &codewords))
}

fn count_bits(version: u8) -> u32 {
    if version <= 9 { 8 } else { 16 }
}

/// `(block count, total codewords, data codewords)` per group, as the table lists
/// them. The count matters: version 4 is two 32-byte blocks, not one.
fn block_groups(version: u8) -> Vec<(u16, u16, u16)> {
    let row = BLOCKS_M[usize::from(version) - 1];
    row.chunks(3).map(|c| (c[0], c[1], c[2])).collect()
}

fn data_codewords(version: u8) -> u32 {
    block_groups(version)
        .iter()
        .map(|&(count, _, len)| u32::from(count) * u32::from(len))
        .sum()
}

fn push_bits(out: &mut Vec<bool>, value: u32, count: u32) {
    for i in (0..count).rev() {
        out.push((value >> i) & 1 == 1);
    }
}

/// Reed–Solomon over GF(2^8) with the QR primitive polynomial x^8+x^4+x^3+x^2+1.
fn gf_mul(a: u8, b: u8) -> u8 {
    let mut a = a;
    let mut b = b;
    let mut r = 0u8;
    while b != 0 {
        if b & 1 != 0 {
            r ^= a;
        }
        let high = a & 0x80 != 0;
        a <<= 1;
        if high {
            a ^= 0x1d;
        }
        b >>= 1;
    }
    r
}

fn rs_divisor(degree: usize) -> Vec<u8> {
    let mut result = vec![0u8; degree];
    result[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            result[j] = gf_mul(result[j], root);
            if j + 1 < degree {
                result[j] ^= result[j + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
    result
}

fn reed_solomon(data: &[u8], degree: usize) -> Vec<u8> {
    let divisor = rs_divisor(degree);
    let mut rem = vec![0u8; degree];
    for &b in data {
        let factor = b ^ rem[0];
        rem.remove(0);
        rem.push(0);
        for (i, &d) in divisor.iter().enumerate() {
            rem[i] ^= gf_mul(d, factor);
        }
    }
    rem
}

struct Grid {
    size: usize,
    dark: Vec<bool>,
    func: Vec<bool>,
}

impl Grid {
    fn new(version: u8) -> Grid {
        let size = usize::from(version) * 4 + 17;
        Grid { size, dark: vec![false; size * size], func: vec![false; size * size] }
    }

    fn set_func(&mut self, x: usize, y: usize, dark: bool) {
        self.dark[y * self.size + x] = dark;
        self.func[y * self.size + x] = true;
    }

    fn is_func(&self, x: usize, y: usize) -> bool {
        self.func[y * self.size + x]
    }

    fn draw_finder(&mut self, cx: isize, cy: isize) {
        for dy in -4isize..=4 {
            for dx in -4isize..=4 {
                let (x, y) = (cx + dx, cy + dy);
                if x < 0 || y < 0 || x >= self.size as isize || y >= self.size as isize {
                    continue;
                }
                let dist = dx.abs().max(dy.abs());
                self.set_func(x as usize, y as usize, dist != 2 && dist != 4);
            }
        }
    }

    fn draw_alignment(&mut self, cx: usize, cy: usize) {
        for dy in -2isize..=2 {
            for dx in -2isize..=2 {
                let (x, y) = (cx as isize + dx, cy as isize + dy);
                let dist = dx.abs().max(dy.abs());
                self.set_func(x as usize, y as usize, dist != 1);
            }
        }
    }

    fn draw_format(&mut self, mask: u8) {
        let size = self.size;
        // Level M is 00 in the format bits; the mask follows.
        let data = (0b00u32 << 3) | u32::from(mask);
        let mut rem = data;
        for _ in 0..10 {
            rem = (rem << 1) ^ ((rem >> 9) * 0x537);
        }
        let bits = ((data << 10) | rem) ^ 0x5412;
        let bit = |i: usize| (bits >> i) & 1 == 1;
        for i in 0..=5 {
            self.set_func(8, i, bit(i));
        }
        self.set_func(8, 7, bit(6));
        self.set_func(8, 8, bit(7));
        self.set_func(7, 8, bit(8));
        for i in 9..=14 {
            self.set_func(14 - i as usize, 8, bit(i));
        }
        for i in 0..=7 {
            self.set_func(size - 1 - i as usize, 8, bit(i));
        }
        for i in 8..=14 {
            self.set_func(8, size - 15 + i as usize, bit(i));
        }
        self.set_func(8, size - 8, true);
    }

    fn draw_version(&mut self, version: u8) {
        if version < 7 {
            return;
        }
        let mut rem = u32::from(version);
        for _ in 0..12 {
            rem = (rem << 1) ^ ((rem >> 11) * 0x1f25);
        }
        let bits = (u32::from(version) << 12) | rem;
        let size = self.size;
        for i in 0..18 {
            let dark = (bits >> i) & 1 == 1;
            let a = size - 11 + i % 3;
            let b = i / 3;
            self.set_func(a, b, dark);
            self.set_func(b, a, dark);
        }
    }

    fn apply_mask(&mut self, mask: u8) {
        for y in 0..self.size {
            for x in 0..self.size {
                if self.is_func(x, y) {
                    continue;
                }
                let (xu, yu) = (x as u32, y as u32);
                let invert = match mask {
                    0 => (xu + yu) % 2 == 0,
                    1 => yu % 2 == 0,
                    2 => xu % 3 == 0,
                    3 => (xu + yu) % 3 == 0,
                    4 => (xu / 3 + yu / 2) % 2 == 0,
                    5 => xu * yu % 2 + xu * yu % 3 == 0,
                    6 => (xu * yu % 2 + xu * yu % 3) % 2 == 0,
                    _ => ((xu + yu) % 2 + xu * yu % 3) % 2 == 0,
                };
                if invert {
                    self.dark[y * self.size + x] ^= true;
                }
            }
        }
    }

    fn penalty(&self) -> i32 {
        const N1: i32 = 3;
        const N2: i32 = 3;
        const N3: i32 = 40;
        const N4: i32 = 10;
        let size = self.size as isize;
        let mut result = 0;
        // Runs of one colour, and finder-like patterns, along rows then columns.
        for pass in 0..2 {
            for a in 0..size {
                let mut colour = false;
                let mut run = 0i32;
                let mut history = [0i32; 7];
                for b in 0..size {
                    let dark = if pass == 0 {
                        self.dark[(a * size + b) as usize]
                    } else {
                        self.dark[(b * size + a) as usize]
                    };
                    if dark == colour {
                        run += 1;
                        if run == 5 {
                            result += N1;
                        } else if run > 5 {
                            result += 1;
                        }
                    } else {
                        history_add(&mut run, &mut history, size);
                        if !colour {
                            result += count_patterns(&history) * N3;
                        }
                        colour = dark;
                        run = 1;
                    }
                }
                if colour {
                    history_add(&mut run, &mut history, size);
                    run = 0;
                }
                run += size as i32;
                history_add(&mut run, &mut history, size);
                result += count_patterns(&history) * N3;
            }
        }
        // 2×2 blocks of one colour.
        for y in 0..self.size - 1 {
            for x in 0..self.size - 1 {
                let c = self.dark[y * self.size + x];
                if c == self.dark[y * self.size + x + 1]
                    && c == self.dark[(y + 1) * self.size + x]
                    && c == self.dark[(y + 1) * self.size + x + 1]
                {
                    result += N2;
                }
            }
        }
        // Balance of dark and light.
        let dark = self.dark.iter().filter(|&&d| d).count() as i32;
        let total = (self.size * self.size) as i32;
        let k = (dark * 20 - total * 10).abs() + total - 1;
        result + (k / total - 1) * N4
    }
}

/// The standard's run-history bookkeeping: a light border of `size` is added to
/// the first and last run so a pattern at the edge still counts.
fn history_add(run: &mut i32, history: &mut [i32; 7], size: isize) {
    if history[0] == 0 {
        *run += size as i32;
    }
    history.copy_within(0..6, 1);
    history[0] = *run;
}

fn count_patterns(h: &[i32; 7]) -> i32 {
    let n = h[1];
    let core = n > 0 && h[2] == n && h[3] == n * 3 && h[4] == n && h[5] == n;
    i32::from(core && h[0] >= n * 4 && h[6] >= n) + i32::from(core && h[6] >= n * 4 && h[0] >= n)
}

fn draw(version: u8, codewords: &[u8]) -> Code {
    let mut grid = Grid::new(version);
    let size = grid.size;
    for i in 0..size {
        grid.set_func(6, i, i % 2 == 0);
        grid.set_func(i, 6, i % 2 == 0);
    }
    grid.draw_finder(3, 3);
    grid.draw_finder(size as isize - 4, 3);
    grid.draw_finder(3, size as isize - 4);
    let align = ALIGN[usize::from(version) - 1];
    let last = align.len() as isize - 1;
    for (i, &x) in align.iter().enumerate() {
        for (j, &y) in align.iter().enumerate() {
            if (i as isize == 0 && j as isize == 0)
                || (i as isize == 0 && j as isize == last)
                || (i as isize == last && j as isize == 0)
            {
                continue;
            }
            grid.draw_alignment(x as usize, y as usize);
        }
    }
    grid.draw_format(0);
    grid.draw_version(version);

    // Codeword bits, bottom-right upward in column pairs, skipping function modules.
    let mut bit = 0usize;
    for right in (1..size).rev().step_by(2) {
        let right = if right <= 6 { right - 1 } else { right };
        for vert in 0..size {
            for j in 0..2 {
                let x = right - j;
                let upward = ((right + 1) & 2) == 0;
                let y = if upward { size - 1 - vert } else { vert };
                if !grid.is_func(x, y) && bit < codewords.len() * 8 {
                    let dark = (codewords[bit / 8] >> (7 - bit % 8)) & 1 == 1;
                    grid.dark[y * size + x] = dark;
                    bit += 1;
                }
            }
        }
    }

    let mut best: Option<(i32, Grid)> = None;
    for mask in 0..8u8 {
        let mut candidate = Grid { size, dark: grid.dark.clone(), func: grid.func.clone() };
        candidate.apply_mask(mask);
        candidate.draw_format(mask);
        let score = candidate.penalty();
        if best.as_ref().is_none_or(|(s, _)| score < *s) {
            best = Some((score, candidate));
        }
    }
    let (_, grid) = best.expect("a mask always applies");
    Code { version, size, dark: grid.dark }
}