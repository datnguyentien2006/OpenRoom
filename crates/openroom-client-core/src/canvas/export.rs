//! Software rasterisation and PNG export of a committed page.
//!
//! [`render_page`] draws a [`Page`] into an RGBA buffer at any size
//! (1920x1080 by default convention: [`EXPORT_WIDTH`] x
//! [`EXPORT_HEIGHT`]): white background, objects in z-order, freehand
//! strokes smoothed through quadratic Beziers on segment midpoints,
//! arrowheads as wing segments plus a filled triangle (the same geometry
//! [`super::hit_test`] tests against), rect borders as four stroked
//! edges, and text in a small built-in 5x7 bitmap font — lowercase folds
//! to the uppercase glyphs, unknown characters draw a hollow box. No
//! font files, no GPU, no platform text APIs.
//!
//! Anti-aliasing is 2x2 supersampling: everything is drawn at twice the
//! target resolution into a coverage layer (one object composited at a
//! time, so translucent highlighter stamps never double-blend over
//! themselves), then box-downsampled. Colours are the wire packing
//! `0xRRGGBBAA`; a colour whose alpha byte is 0 draws nothing.
//!
//! [`encode_png`] writes a minimal PNG (signature, IHDR, one zlib IDAT
//! via `flate2`, IEND, table CRC32). [`write_png_atomic`] writes
//! `<path>.openroom.part` and renames it over the destination, so a
//! crash mid-export cannot leave a half-written PNG at `path`.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use flate2::{Compression, write::ZlibEncoder};
use openroom_proto::canvas::{CanvasObjectData, NormPoint, StrokeStyle};

use super::hit_test::arrowhead_wings;
use super::scene::Page;

/// Default export width in pixels.
pub const EXPORT_WIDTH: u32 = 1920;
/// Default export height in pixels.
pub const EXPORT_HEIGHT: u32 = 1080;

const SUPERSAMPLE: usize = 2;
type Rgba = (u8, u8, u8, u8);
type Pt = (f32, f32);

fn unpack(color_rgba: u32) -> Rgba {
    (
        (color_rgba >> 24) as u8,
        (color_rgba >> 16) as u8,
        (color_rgba >> 8) as u8,
        color_rgba as u8,
    )
}

fn norm_px(p: NormPoint, w_px: usize, h_px: usize) -> Pt {
    let (x, y) = p.to_f32();
    (
        x * (w_px.saturating_sub(1)) as f32,
        y * (h_px.saturating_sub(1)) as f32,
    )
}

fn stroke_width_ss(style: StrokeStyle, ss_w: usize, ss_h: usize) -> f32 {
    (f32::from(style.width_bp) / 10_000.0 * ss_w.max(ss_h) as f32).max(1.0)
}

fn midpoint(a: Pt, b: Pt) -> Pt {
    ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0)
}

fn quad_bezier(a: Pt, c: Pt, b: Pt, t: f32) -> Pt {
    let u = 1.0 - t;
    (
        u * u * a.0 + 2.0 * u * t * c.0 + t * t * b.0,
        u * u * a.1 + 2.0 * u * t * c.1 + t * t * b.1,
    )
}

/// Midpoint quadratic smoothing: the curve runs from the first point
/// through a quadratic segment per interior point (that point as
/// control, the segment end at the next midpoint), then straight to the
/// last point. One and two point inputs pass through unchanged.
fn smooth_sample(pts: &[Pt]) -> Vec<Pt> {
    if pts.len() <= 2 {
        return pts.to_vec();
    }
    let mut out = vec![pts[0]];
    for i in 1..(pts.len() - 1) {
        let start = out[out.len() - 1];
        let control = pts[i];
        let end = midpoint(pts[i], pts[i + 1]);
        let approx = ((control.0 - start.0).powi(2) + (control.1 - start.1).powi(2)).sqrt()
            + ((end.0 - control.0).powi(2) + (end.1 - control.1).powi(2)).sqrt();
        let subdiv = (approx.ceil() as usize).clamp(2, 512);
        for s in 1..=subdiv {
            out.push(quad_bezier(start, control, end, s as f32 / subdiv as f32));
        }
    }
    out.push(pts[pts.len() - 1]);
    out
}

/// The 5x7 miniature font. Each glyph is 7 rows; bit 4 (16) is the
/// leftmost column, bit 0 (1) the rightmost.
fn glyph_for(ch: char) -> [u8; 7] {
    let c = ch.to_ascii_uppercase();
    match c {
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'B' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
        'C' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        'D' => [
            0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110,
        ],
        'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'G' => [
            0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110,
        ],
        'H' => [
            0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'I' => [
            0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'J' => [
            0b00111, 0b00010, 0b00010, 0b00010, 0b00010, 0b10010, 0b01100,
        ],
        'K' => [
            0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001,
        ],
        'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        'M' => [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
        'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'Q' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101,
        ],
        'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'V' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
        'W' => [
            0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b10101, 0b01010,
        ],
        'X' => [
            0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b01010, 0b10001,
        ],
        'Y' => [
            0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'Z' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111,
        ],
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
        ],
        '3' => [
            0b11111, 0b00010, 0b00100, 0b00010, 0b00001, 0b10001, 0b01110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        '.' => [0, 0, 0, 0, 0, 0, 0b00100],
        ',' => [0, 0, 0, 0, 0, 0b00100, 0b01000],
        '!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0, 0b00100],
        '?' => [0b01110, 0b10001, 0b00001, 0b00110, 0b00100, 0, 0b00100],
        ':' => [0, 0, 0b00100, 0, 0, 0b00100, 0],
        ';' => [0, 0, 0b00100, 0, 0, 0b00100, 0b01000],
        '\'' => [0b00100, 0b00100, 0, 0, 0, 0, 0],
        '"' => [0b01010, 0b01010, 0, 0, 0, 0, 0],
        '-' => [0, 0, 0, 0b01110, 0, 0, 0],
        '_' => [0, 0, 0, 0, 0, 0, 0b11111],
        '+' => [0, 0, 0b00100, 0b11111, 0b00100, 0, 0],
        '(' => [
            0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010,
        ],
        ')' => [
            0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000,
        ],
        ' ' => [0; 7],
        _ => [
            0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11111,
        ],
    }
}

/// The supersampled drawing surface: a committed canvas plus one
/// coverage layer for the object currently being drawn.
struct Rasterizer {
    canvas: Vec<u8>,
    layer: Vec<u8>,
    touched: Vec<u32>,
    ss_w: usize,
    ss_h: usize,
}

impl Rasterizer {
    fn new(final_w: usize, final_h: usize) -> Self {
        let ss_w = final_w * SUPERSAMPLE;
        let ss_h = final_h * SUPERSAMPLE;
        Self {
            canvas: vec![255u8; ss_w * ss_h * 4],
            layer: vec![0u8; ss_w * ss_h * 4],
            touched: Vec::new(),
            ss_w,
            ss_h,
        }
    }

    fn plot(&mut self, x: i64, y: i64, color: Rgba) {
        if x < 0 || y < 0 || x >= self.ss_w as i64 || y >= self.ss_h as i64 {
            return;
        }
        let idx = y as usize * self.ss_w + x as usize;
        let base = idx * 4;
        if self.layer[base + 3] == 0 {
            self.touched.push(idx as u32);
        }
        self.layer[base] = color.0;
        self.layer[base + 1] = color.1;
        self.layer[base + 2] = color.2;
        self.layer[base + 3] = color.3;
    }

    fn stamp_disc(&mut self, cx: f32, cy: f32, radius: f32, color: Rgba) {
        if color.3 == 0 || !cx.is_finite() || !cy.is_finite() || !radius.is_finite() {
            return;
        }
        let r2 = radius * radius;
        let x0 = (cx - radius).floor() as i64;
        let x1 = (cx + radius).ceil() as i64;
        let y0 = (cy - radius).floor() as i64;
        let y1 = (cy + radius).ceil() as i64;
        for y in y0..=y1 {
            for x in x0..=x1 {
                let dx = x as f32 + 0.5 - cx;
                let dy = y as f32 + 0.5 - cy;
                if dx * dx + dy * dy <= r2 {
                    self.plot(x, y, color);
                }
            }
        }
    }

    fn segment(&mut self, a: Pt, b: Pt, width: f32, color: Rgba) {
        let radius = (width / 2.0).max(0.5);
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let len = (dx * dx + dy * dy).sqrt();
        let steps = ((len / 0.75).ceil() as u32).max(1);
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            self.stamp_disc(a.0 + dx * t, a.1 + dy * t, radius, color);
        }
    }

    fn polyline_smooth(&mut self, pts: &[Pt], width: f32, color: Rgba) {
        if pts.is_empty() {
            return;
        }
        let sampled = smooth_sample(pts);
        if sampled.len() == 1 {
            let radius = (width / 2.0).max(0.5);
            self.stamp_disc(sampled[0].0, sampled[0].1, radius, color);
            return;
        }
        for w in sampled.windows(2) {
            self.segment(w[0], w[1], width, color);
        }
    }

    fn fill_triangle(&mut self, a: Pt, b: Pt, c: Pt, color: Rgba) {
        let x0 = a.0.min(b.0).min(c.0).floor() as i64;
        let x1 = a.0.max(b.0).max(c.0).ceil() as i64;
        let y0 = a.1.min(b.1).min(c.1).floor() as i64;
        let y1 = a.1.max(b.1).max(c.1).ceil() as i64;
        let edge = |p: Pt, u: Pt, v: Pt| (v.0 - u.0) * (p.1 - u.1) - (v.1 - u.1) * (p.0 - u.0);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let p = (x as f32 + 0.5, y as f32 + 0.5);
                let d1 = edge(p, a, b);
                let d2 = edge(p, b, c);
                let d3 = edge(p, c, a);
                let inside =
                    (d1 >= 0.0 && d2 >= 0.0 && d3 >= 0.0) || (d1 <= 0.0 && d2 <= 0.0 && d3 <= 0.0);
                if inside {
                    self.plot(x, y, color);
                }
            }
        }
    }

    fn fill_rect(&mut self, x0: f32, y0: f32, w: f32, h: f32, color: Rgba) {
        let xa = x0.floor() as i64;
        let xb = (x0 + w).ceil() as i64;
        let ya = y0.floor() as i64;
        let yb = (y0 + h).ceil() as i64;
        for y in ya..yb {
            for x in xa..xb {
                let cx = x as f32 + 0.5;
                let cy = y as f32 + 0.5;
                if cx >= x0 && cx < x0 + w && cy >= y0 && cy < y0 + h {
                    self.plot(x, y, color);
                }
            }
        }
    }

    fn draw_text(&mut self, origin: Pt, font_size_bp: u16, text: &str, color: Rgba) {
        let glyph_h = f32::from(font_size_bp) / 10_000.0 * self.ss_h as f32;
        if glyph_h <= 0.0 || !glyph_h.is_finite() {
            return;
        }
        let unit = glyph_h / 7.0;
        let line_height = glyph_h * 1.2;
        for (line_idx, line) in text.split('\n').enumerate() {
            let y0 = origin.1 + line_idx as f32 * line_height;
            let mut x_cursor = origin.0;
            for ch in line.chars() {
                let glyph = glyph_for(ch);
                for (row, bits) in glyph.iter().enumerate() {
                    for col in 0..5usize {
                        if bits & (1u8 << (4 - col)) != 0 {
                            self.fill_rect(
                                x_cursor + col as f32 * unit,
                                y0 + row as f32 * unit,
                                unit,
                                unit,
                                color,
                            );
                        }
                    }
                }
                x_cursor += unit * 6.0;
            }
        }
    }

    /// Composite the coverage layer over the canvas once per touched
    /// pixel, then reset the layer for the next object.
    fn composite(&mut self) {
        for i in 0..self.touched.len() {
            let idx = self.touched[i] as usize;
            let base = idx * 4;
            let (r, g, b, a) = (
                self.layer[base],
                self.layer[base + 1],
                self.layer[base + 2],
                self.layer[base + 3],
            );
            let af = f32::from(a) / 255.0;
            let inv = 1.0 - af;
            self.canvas[base] =
                (f32::from(r) * af + f32::from(self.canvas[base]) * inv).round() as u8;
            self.canvas[base + 1] =
                (f32::from(g) * af + f32::from(self.canvas[base + 1]) * inv).round() as u8;
            self.canvas[base + 2] =
                (f32::from(b) * af + f32::from(self.canvas[base + 2]) * inv).round() as u8;
            self.canvas[base + 3] = 255;
            self.layer[base..base + 4].copy_from_slice(&[0, 0, 0, 0]);
        }
        self.touched.clear();
    }

    fn downsample(&self, final_w: usize, final_h: usize) -> Vec<u8> {
        let mut out = vec![0u8; final_w * final_h * 4];
        for y in 0..final_h {
            for x in 0..final_w {
                let mut sums = [0u32; 4];
                for dy in 0..SUPERSAMPLE {
                    for dx in 0..SUPERSAMPLE {
                        let sidx =
                            ((y * SUPERSAMPLE + dy) * self.ss_w + (x * SUPERSAMPLE + dx)) * 4;
                        for c in 0..4 {
                            sums[c] += u32::from(self.canvas[sidx + c]);
                        }
                    }
                }
                let base = (y * final_w + x) * 4;
                for c in 0..4 {
                    out[base + c] = (sums[c] / 4) as u8;
                }
            }
        }
        out
    }
}

fn draw_object(raster: &mut Rasterizer, data: &CanvasObjectData) {
    let (ss_w, ss_h) = (raster.ss_w, raster.ss_h);
    match data {
        CanvasObjectData::Freehand { style, points, .. } => {
            let color = unpack(style.color_rgba);
            if color.3 == 0 || points.is_empty() {
                return;
            }
            let width = stroke_width_ss(*style, ss_w, ss_h);
            let pts: Vec<Pt> = points.iter().map(|p| norm_px(*p, ss_w, ss_h)).collect();
            raster.polyline_smooth(&pts, width, color);
        }
        CanvasObjectData::Arrow { style, start, end } => {
            let color = unpack(style.color_rgba);
            if color.3 == 0 {
                return;
            }
            let width = stroke_width_ss(*style, ss_w, ss_h);
            let s = norm_px(*start, ss_w, ss_h);
            let e = norm_px(*end, ss_w, ss_h);
            let dx = e.0 - s.0;
            let dy = e.1 - s.1;
            if (dx * dx + dy * dy).sqrt() <= f32::EPSILON {
                raster.stamp_disc(e.0, e.1, (width / 2.0).max(0.5), color);
                return;
            }
            raster.segment(s, e, width, color);
            let width_norm_px = width;
            let (w1, w2) = arrowhead_wings(s, e, width_norm_px);
            raster.fill_triangle(e, w1, w2, color);
            raster.segment(e, w1, width, color);
            raster.segment(e, w2, width, color);
        }
        CanvasObjectData::Rect { style, min, max } => {
            let color = unpack(style.color_rgba);
            if color.3 == 0 {
                return;
            }
            let width = stroke_width_ss(*style, ss_w, ss_h);
            let (ax, ay) = min.to_f32();
            let (bx, by) = max.to_f32();
            let lo = NormPoint::from_f32(ax.min(bx), ay.min(by));
            let hi = NormPoint::from_f32(ax.max(bx), ay.max(by));
            let c_tl = norm_px(lo, ss_w, ss_h);
            let c_tr = norm_px(NormPoint { x: hi.x, y: lo.y }, ss_w, ss_h);
            let c_br = norm_px(hi, ss_w, ss_h);
            let c_bl = norm_px(NormPoint { x: lo.x, y: hi.y }, ss_w, ss_h);
            raster.segment(c_tl, c_tr, width, color);
            raster.segment(c_tr, c_br, width, color);
            raster.segment(c_br, c_bl, width, color);
            raster.segment(c_bl, c_tl, width, color);
        }
        CanvasObjectData::Text {
            color_rgba,
            font_size_bp,
            pos,
            text,
        } => {
            let color = unpack(*color_rgba);
            if color.3 == 0 || text.is_empty() {
                return;
            }
            let origin = norm_px(*pos, ss_w, ss_h);
            raster.draw_text(origin, *font_size_bp, text, color);
        }
    }
}

/// Rasterise `page` to RGBA8 (`width * height * 4` bytes, row-major),
/// white background, objects in z-order. Zero dimensions yield an
/// empty buffer; sizes whose supersampled buffer would overflow yield
/// an empty buffer rather than panicking — real exports are 1920x1080.
pub fn render_page(page: &Page, width: u32, height: u32) -> Vec<u8> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let Some(ss_pixels) = (width as usize)
        .checked_mul(SUPERSAMPLE)
        .and_then(|w| w.checked_mul(height as usize))
        .and_then(|w| w.checked_mul(SUPERSAMPLE))
    else {
        return Vec::new();
    };
    if ss_pixels.checked_mul(4).is_none() {
        return Vec::new();
    }
    let mut raster = Rasterizer::new(width as usize, height as usize);
    for object in page.objects_in_z_order() {
        draw_object(&mut raster, &object.data);
        raster.composite();
    }
    raster.downsample(width as usize, height as usize)
}

fn crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    for (i, entry) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *entry = c;
    }
    table
}

fn crc32_update(table: &[u32; 256], mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = table[idx] ^ (crc >> 8);
    }
    crc
}

fn chunk_crc(typ: &[u8; 4], data: &[u8]) -> u32 {
    let table = crc32_table();
    let state = crc32_update(&table, 0xFFFF_FFFF, typ);
    let state = crc32_update(&table, state, data);
    state ^ 0xFFFF_FFFF
}

fn write_chunk(out: &mut Vec<u8>, typ: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(typ);
    out.extend_from_slice(data);
    out.extend_from_slice(&chunk_crc(typ, data).to_be_bytes());
}

const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

/// Encode an RGBA8 buffer as PNG: filter-0 scanlines, one zlib IDAT
/// (via `flate2`), IHDR colour type 6 (truecolour with alpha). A buffer
/// shorter than `width * height * 4` is zero-padded; extra bytes are
/// ignored.
pub fn encode_png(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let capacity = h
        .checked_mul(w.saturating_mul(4).saturating_add(1))
        .unwrap_or(0);
    let mut raw: Vec<u8> = Vec::with_capacity(capacity.min(1 << 26));
    for y in 0..h {
        raw.push(0);
        for x in 0..w {
            let idx = (y * w + x) * 4;
            for c in 0..4 {
                raw.push(rgba.get(idx + c).copied().unwrap_or(0));
            }
        }
    }
    let compressed = {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        let _ = encoder.write_all(&raw);
        encoder.finish().unwrap_or_default()
    };
    let mut ihdr: Vec<u8> = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // colour type RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    let mut png: Vec<u8> = Vec::new();
    png.extend_from_slice(&PNG_SIGNATURE);
    write_chunk(&mut png, b"IHDR", &ihdr);
    write_chunk(&mut png, b"IDAT", &compressed);
    write_chunk(&mut png, b"IEND", &[]);
    png
}

/// [`render_page`] + [`encode_png`] in one call.
pub fn render_page_png(page: &Page, width: u32, height: u32) -> Vec<u8> {
    let rgba = render_page(page, width, height);
    encode_png(&rgba, width, height)
}

/// Write `rgba` as PNG to `path` atomically: encode first, write
/// `<path>.openroom.part`, then rename over `path`. On rename failure
/// the part file is removed and the error returned; a leftover part file
/// from a crash is inert and overwritten by the next export.
pub fn write_png_atomic(path: &Path, rgba: &[u8], width: u32, height: u32) -> io::Result<()> {
    let png = encode_png(rgba, width, height);
    let mut part_os = path.as_os_str().to_os_string();
    part_os.push(".openroom.part");
    let part = PathBuf::from(part_os);
    std::fs::write(&part, &png)?;
    match std::fs::rename(&part, path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&part);
            Err(err)
        }
    }
}

/// Render `page` and write it as PNG to `path` atomically (see
/// [`write_png_atomic`]). This is the export-the-chosen-page entry
/// point: the caller picks the page, this writes it.
pub fn write_page_png_atomic(path: &Path, page: &Page, width: u32, height: u32) -> io::Result<()> {
    let rgba = render_page(page, width, height);
    write_png_atomic(path, &rgba, width, height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::scene::{CanvasObject, Page};
    use openroom_proto::canvas::{ObjectId, ToolKind};

    fn pt(x: f32, y: f32) -> NormPoint {
        NormPoint::from_f32(x, y)
    }

    fn style(color_rgba: u32, width_bp: u16) -> StrokeStyle {
        StrokeStyle {
            color_rgba,
            width_bp,
        }
    }

    fn obj(seq: u32, z: u64, data: CanvasObjectData) -> CanvasObject {
        CanvasObject {
            id: ObjectId {
                author: 1001,
                local_seq: seq,
            },
            z_order: z,
            revision: z,
            data,
        }
    }

    fn sample_page() -> Page {
        let mut page = Page::new(0);
        // Pen zigzag.
        let pen_points: Vec<NormPoint> = (0..40)
            .map(|i| {
                let x = 0.05 + 0.9 * (i as f32 / 39.0);
                pt(x, if i % 2 == 0 { 0.18 } else { 0.30 })
            })
            .collect();
        assert!(page.insert(obj(
            1,
            1,
            CanvasObjectData::Freehand {
                tool: ToolKind::Pen,
                style: style(0xFF00_00FF, 20),
                points: pen_points,
            }
        )));
        // Translucent highlighter sweep.
        assert!(page.insert(obj(
            2,
            2,
            CanvasObjectData::Freehand {
                tool: ToolKind::Highlighter,
                style: style(0xFFFF_0080, 120),
                points: vec![pt(0.05, 0.55), pt(0.5, 0.52), pt(0.95, 0.55)],
            }
        )));
        // Arrow.
        assert!(page.insert(obj(
            3,
            3,
            CanvasObjectData::Arrow {
                style: style(0x0000_00FF, 60),
                start: pt(0.08, 0.80),
                end: pt(0.90, 0.86),
            }
        )));
        // Rect border.
        assert!(page.insert(obj(
            4,
            4,
            CanvasObjectData::Rect {
                style: style(0x00C0_00FF, 80),
                min: pt(0.62, 0.08),
                max: pt(0.94, 0.42),
            }
        )));
        // Text label.
        assert!(page.insert(obj(
            5,
            5,
            CanvasObjectData::Text {
                color_rgba: 0x0000_00FF,
                font_size_bp: 250,
                pos: pt(0.05, 0.62),
                text: "HELLO 123!".to_string(),
            }
        )));
        page
    }

    /// Independent (bit-at-a-time) CRC32, so the chunk check does not
    /// just re-run the encoder's table code.
    fn crc32_bitwise(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        crc ^ 0xFFFF_FFFF
    }

    /// Parse a PNG this module produced: assert the signature, verify
    /// every chunk CRC independently, and return (width, height, IDAT).
    fn parse_and_verify(png: &[u8]) -> (u32, u32, Vec<u8>) {
        assert_eq!(&png[..8], &PNG_SIGNATURE, "PNG signature");
        let mut pos = 8usize;
        let mut width = 0u32;
        let mut height = 0u32;
        let mut idat: Vec<u8> = Vec::new();
        let mut saw_iend = false;
        while pos + 12 <= png.len() {
            let len =
                u32::from_be_bytes([png[pos], png[pos + 1], png[pos + 2], png[pos + 3]]) as usize;
            let typ = &png[pos + 4..pos + 8];
            let data_start = pos + 8;
            let data_end = data_start + len;
            let crc_read = u32::from_be_bytes([
                png[data_end],
                png[data_end + 1],
                png[data_end + 2],
                png[data_end + 3],
            ]);
            let mut crc_input: Vec<u8> = typ.to_vec();
            crc_input.extend_from_slice(&png[data_start..data_end]);
            assert_eq!(crc_read, crc32_bitwise(&crc_input), "chunk CRC");
            match typ {
                b"IHDR" => {
                    width = u32::from_be_bytes([
                        png[data_start],
                        png[data_start + 1],
                        png[data_start + 2],
                        png[data_start + 3],
                    ]);
                    height = u32::from_be_bytes([
                        png[data_start + 4],
                        png[data_start + 5],
                        png[data_start + 6],
                        png[data_start + 7],
                    ]);
                }
                b"IDAT" => idat.extend_from_slice(&png[data_start..data_end]),
                b"IEND" => {
                    saw_iend = true;
                    break;
                }
                other => panic!("unexpected chunk {other:?}"),
            }
            pos = data_end + 4;
        }
        assert!(saw_iend, "IEND present");
        (width, height, idat)
    }

    #[test]
    fn render_blank_page_is_all_white() {
        let page = Page::new(0);
        let rgba = render_page(&page, 64, 48);
        assert_eq!(rgba.len(), 64 * 48 * 4);
        assert!(rgba.iter().all(|&b| b == 255));
    }

    #[test]
    fn encode_png_signature_ihdr_iend_and_crc() {
        let rgba = [
            255u8, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ];
        let png = encode_png(&rgba, 2, 2);
        let (w, h, idat) = parse_and_verify(&png);
        assert_eq!((w, h), (2, 2));
        // The canonical IEND trailer: length 0, "IEND", its well-known CRC.
        assert_eq!(
            &png[png.len() - 12..],
            &[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]
        );
        // Inflated scanlines carry the pixels with zero filter bytes.
        use std::io::Read as _;
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(&idat[..])
            .read_to_end(&mut raw)
            .expect("inflate");
        assert_eq!(
            raw,
            vec![
                0, 255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 0, 255, 255, 255, 255, 255, 255
            ]
        );
    }

    #[test]
    fn png_export_of_page_with_all_five_types_has_content() {
        let page = sample_page();
        let png = render_page_png(&page, 1920, 1080);
        let (w, h, idat) = parse_and_verify(&png);
        assert_eq!((w, h), (1920, 1080), "IHDR carries the export size");
        use std::io::Read as _;
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(&idat[..])
            .read_to_end(&mut raw)
            .expect("inflate IDAT");
        assert_eq!(raw.len(), 1080 * (1 + 1920 * 4));
        let mut non_white = 0usize;
        let mut saw_pure_red = false;
        let (rows, rest) = raw.as_chunks::<{ 1 + 1920 * 4 }>();
        assert!(rest.is_empty(), "whole scanlines");
        for row in rows {
            assert_eq!(row[0], 0, "filter byte 0");
            let (pixels, px_rest) = row[1..].as_chunks::<4>();
            assert!(px_rest.is_empty(), "whole pixels");
            for px in pixels {
                if px[0] != 255 || px[1] != 255 || px[2] != 255 {
                    non_white += 1;
                }
                if px[0] == 255 && px[1] == 0 && px[2] == 0 {
                    saw_pure_red = true;
                }
            }
        }
        assert!(non_white > 1000, "only {non_white} non-white pixels");
        assert!(saw_pure_red, "the opaque red pen survived rasterisation");
    }

    #[test]
    fn write_png_atomic_round_trip_and_no_part_left() {
        let mut page = Page::new(0);
        assert!(page.insert(obj(
            1,
            1,
            CanvasObjectData::Freehand {
                tool: ToolKind::Pen,
                style: style(0xFF00_00FF, 100),
                points: vec![pt(0.5, 0.5)],
            }
        )));
        let path = std::env::temp_dir().join(format!(
            "openroom-canvas-export-{}-atomic.png",
            std::process::id()
        ));
        write_page_png_atomic(&path, &page, 32, 24).expect("atomic write");
        let bytes = std::fs::read(&path).expect("read back");
        assert_eq!(&bytes[..8], &PNG_SIGNATURE);
        let (w, h, _) = parse_and_verify(&bytes);
        assert_eq!((w, h), (32, 24));
        let part = format!("{}.openroom.part", path.display());
        assert!(!Path::new(&part).exists(), "part file renamed away: {part}");
        let _ = std::fs::remove_file(&path);
    }
}
