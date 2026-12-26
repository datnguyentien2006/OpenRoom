//! The tile path: planar planes uploaded as they are, one shader.
//!
//! This is ADR-0024's decision carried out. M1 measured the CPU conversion at
//! 10.5–11.5 ms of a 16.7 ms frame — 88 % of the grid's cost — and 23 MB of
//! RGBA uploaded per frame where the decoder had produced 8.6 MB. So the frame
//! now stays I420 all the way to the GPU: `YuvFrame`'s three `Vec<u8>`s are
//! uploaded as three single-channel textures with no repacking and no copy, and
//! the matrix the CPU used to walk runs in the fragment shader instead.
//!
//! The reference this has to agree with is [`YuvFrame::to_rgba`], which stays in
//! the media crate and stays tested. The coefficients below are the same
//! integers, and `the_shader_matches_the_cpu_reference` runs a float mirror of
//! the fragment shader over a frame and compares it to the CPU picture.
//!
//! Why one texture per plane rather than a packed YUV texture: the frame arrives
//! as three buffers, so three uploads are zero copies. Packing would mean
//! touching 1.5 bytes per pixel per frame on the CPU, which is the thing this
//! module exists to stop doing.
//!
//! Why the textures live in the [`shader::Pipeline`] and not in the primitive: iced
//! creates a primitive per tile per frame — 25 objects at 30 fps — and a texture
//! per primitive would be 750 GPU allocations a second. The pipeline is created
//! once per primitive *type*, so it owns one slot per tile id and re-uploads
//! into it; a slot is dropped when the screen that used it has been gone for
//! [`KEEP_FRAMES`] frames.
//!
//! W2-L11 adds the other two shapes a producer can hand the renderer without a
//! CPU conversion. `Nv12Frame` goes up as a luma plane plus one interleaved
//! `Rg8Unorm` chroma plane, so an NV12-native camera skips the CPU de-interleave;
//! a `PackedFrame` goes up as one RGBA texture. The Rec.601/709, limited/full
//! matrix the shader applies is chosen per frame by [`ColorMatrix`] and uploaded
//! as a uniform, so the coefficients live once, in the media crate. A slot is
//! recreated when a picture's size or pixel format changes.

use std::collections::HashMap;
use std::sync::Arc;

use iced::Rectangle;
use iced::mouse;
use iced::wgpu;
use iced::widget::shader::{self, Program, Viewport};
use openroom_client_media::frame::{ColorMatrix, Nv12Frame, PackedFrame, PackedOrder, YuvFrame};

/// How long a tile's textures survive after the last frame that drew them.
/// Long enough that a repaint storm does not churn textures, short enough that
/// leaving a meeting returns the memory while the app is still running.
const KEEP_FRAMES: u64 = 120;

/// The picture a tile shows, in whichever shape its producer had it, held by
/// `Arc` so the primitive is a pointer and the upload is the only copy.
///
/// The three variants are the shapes a producer can hand the renderer with no
/// CPU format conversion: planar I420, semi-planar NV12, and an already-packed
/// RGBA/BGRA picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoFrame {
    /// Three sequential planes: Y, U, V.
    I420(Arc<YuvFrame>),
    /// Luma, then one interleaved UV pair per 2x2 block. No live producer
    /// emits NV12 yet — the camera path still converts NV12 to I420 — so the
    /// variant is the renderer's declared input, exercised by the tests, and
    /// not yet constructed outside them.
    #[allow(dead_code)]
    Nv12(Arc<Nv12Frame>),
    /// An already-packed RGBA/BGRA picture, likewise not produced live yet.
    #[allow(dead_code)]
    Packed(Arc<PackedFrame>),
}

impl VideoFrame {
    /// The picture's width in pixels.
    pub fn width(&self) -> u32 {
        match self {
            VideoFrame::I420(f) => f.width,
            VideoFrame::Nv12(f) => f.width,
            VideoFrame::Packed(f) => f.width,
        }
    }

    /// The picture's height in pixels.
    pub fn height(&self) -> u32 {
        match self {
            VideoFrame::I420(f) => f.height,
            VideoFrame::Nv12(f) => f.height,
            VideoFrame::Packed(f) => f.height,
        }
    }

    /// Whether the picture's planes match its declared size. The renderer
    /// refuses a malformed frame in [`TilePipeline::upload`] rather than handing
    /// it to `write_texture`, which validates the extent against the data and
    /// would panic mid-frame on a short or over-long plane.
    pub fn is_valid(&self) -> bool {
        match self {
            VideoFrame::I420(f) => f.is_valid(),
            VideoFrame::Nv12(f) => f.is_valid(),
            VideoFrame::Packed(f) => f.is_valid(),
        }
    }
}

/// The fragment shader's arithmetic, in Rust: the CPU-side mirror the test
/// compares the shader's constants and its output against. Test-only, because
/// the shader is what runs; keeping it beside the shader source is what makes
/// "the two agree" a claim a test can make.
#[cfg(test)]
mod reference {
    use openroom_client_media::frame::ColorMatrix;

    /// The fragment shader's arithmetic, in Rust: a float mirror of the shader's
    /// `yuv_to_rgb`, driven by the same coefficients the renderer uploads as a
    /// uniform (from [`ColorMatrix::coefficients`]). The matrix product lives in
    /// the media crate and is tested there; this only proves the shader's family
    /// of operations matches it, matrix by matrix.
    ///
    /// Floats and no rounding bias, which is what the GPU does.
    /// [`YuvFrame::to_rgba`] rounds (`+128 >> 8`), so the two may differ by one
    /// least-significant bit — the test allows exactly that and no more.
    pub fn shade(y: u8, u: u8, v: u8, matrix: ColorMatrix) -> [u8; 3] {
        let c = matrix.coefficients();
        let yy = f32::from(y) - c.y_offset as f32;
        let uu = f32::from(u) - 128.0;
        let vv = f32::from(v) - 128.0;
        let gain = c.y_gain as f32;

        let channel = |value: f32| value.clamp(0.0, 255.0) as u8;

        [
            channel((gain * yy + c.rv as f32 * vv) / 256.0),
            channel((gain * yy - c.gu as f32 * uu - c.gv as f32 * vv) / 256.0),
            channel((gain * yy + c.bu as f32 * uu) / 256.0),
        ]
    }
}

/// The fragment shader. The coefficients it applies arrive as a uniform, read
/// from [`ColorMatrix::coefficients`]; the test-only `reference` mirror below is
/// compared against its arithmetic.
const SHADER_WGSL: &str = r#"
struct Uniforms {
    // uv_scale.x, uv_scale.y, uv_offset.x, uv_offset.y
    uv: vec4<f32>,
    // linearize, letterbox, format (0 I420, 1 NV12, 2 packed RGBA, 3 packed BGRA), spare
    flags: vec4<f32>,
    // y_gain, y_offset, rv, gu
    luma: vec4<f32>,
    // gv, bu, spare, spare
    chroma: vec4<f32>,
};

@group(0) @binding(0) var y_plane: texture_2d<f32>;
@group(0) @binding(1) var u_plane: texture_2d<f32>;
@group(0) @binding(2) var v_plane: texture_2d<f32>;
@group(0) @binding(3) var plane_sampler: sampler;
@group(0) @binding(4) var<uniform> uniforms: Uniforms;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOutput {
    // One triangle large enough to cover the clip volume: no vertex buffer, and
    // the viewport iced sets for this primitive is exactly the tile.
    var corners = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );

    let corner = corners[index];

    var out: VertexOutput;
    out.position = vec4<f32>(corner, 0.0, 1.0);
    // Clip space has +y up and a texture has +v down.
    out.uv = vec2<f32>((corner.x + 1.0) * 0.5, (1.0 - corner.y) * 0.5);
    return out;
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let low = c / 12.92;
    let high = pow((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    return select(low, high, c > vec3<f32>(0.04045));
}

// The matrix product, for a luma byte and two chroma bytes in 0..255. The
// coefficients arrive as a uniform, chosen from the frame's colour matrix on
// the CPU side, so BT.601 and BT.709, limited and full range, share this one
// instruction.
fn yuv_to_rgb(y: f32, u: f32, v: f32) -> vec3<f32> {
    let l = uniforms.luma;
    let yy = y * 255.0 - l.y;
    let uu = u * 255.0 - 128.0;
    let vv = v * 255.0 - 128.0;
    return clamp(
        vec3<f32>(
            (l.x * yy + l.z * vv),
            (l.x * yy - l.w * uu - uniforms.chroma.x * vv),
            (l.x * yy + uniforms.chroma.y * uu),
        ) / 256.0 / 255.0,
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    // The fit's transform about the cell's centre, plus the 1:1 pan offset.
    let uv_raw = (in.uv - vec2<f32>(0.5)) * uniforms.uv.xy
        + vec2<f32>(0.5)
        + uniforms.uv.zw;
    // A letterboxed fit samples outside the picture on the bars; those fragments
    // are painted black rather than smeared from the edge.
    let outside = uv_raw.x < 0.0 || uv_raw.x > 1.0 || uv_raw.y < 0.0 || uv_raw.y > 1.0;
    let uv = clamp(uv_raw, vec2<f32>(0.0), vec2<f32>(1.0));

    let format = uniforms.flags.z;
    var shaded: vec3<f32>;
    if format < 0.5 {
        // I420: three sequential planes.
        let y = textureSample(y_plane, plane_sampler, uv).r;
        let u = textureSample(u_plane, plane_sampler, uv).r;
        let v = textureSample(v_plane, plane_sampler, uv).r;
        shaded = yuv_to_rgb(y, u, v);
    } else if format < 1.5 {
        // NV12: luma, then one interleaved UV pair per 2x2 block.
        let y = textureSample(y_plane, plane_sampler, uv).r;
        let c = textureSample(u_plane, plane_sampler, uv).rg;
        shaded = yuv_to_rgb(y, c.r, c.g);
    } else if format < 2.5 {
        // Packed RGBA: already colour.
        shaded = textureSample(y_plane, plane_sampler, uv).rgb;
    } else {
        // Packed BGRA: swap red and blue.
        shaded = textureSample(y_plane, plane_sampler, uv).bgr;
    }

    let barred = outside && uniforms.flags.y > 0.5;
    shaded = select(shaded, vec3<f32>(0.0), barred);

    // An sRGB target applies its transfer function when the shader writes, so
    // the shader owes it light-linear values; a plain target takes the bytes as
    // they are. `linearize` is decided once, from the target format, and is the
    // same step for a YUV picture (gamma-encoded by the matrix) and a packed one
    // (gamma-encoded already).
    let out = mix(shaded, srgb_to_linear(shaded), uniforms.flags.x);
    return vec4<f32>(out, 1.0);
}
"#;

/// How a picture is fitted into the cell it was given.
///
/// M1 only ever cropped (the image widget's `ContentFit::Cover`); the Stage adds
/// the two shapes a shared screen needs — the whole picture, and one source
/// pixel per device pixel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Fit {
    /// Fill the cell and crop the overflow. Every grid tile is this.
    #[default]
    Cover,
    /// Show the whole picture, letterboxed with black bars on the short axis.
    Contain,
    /// One source pixel per device pixel, centred, with black around; the tile's
    /// `pan` shifts the view in source pixels.
    Native1to1,
}

impl Fit {
    /// One source pixel per device pixel, centred: the Stage's 1:1 mode is the
    /// only fit that pans, because it is the only one that can be larger than
    /// its cell in source pixels.
    pub fn pans(self) -> bool {
        self == Self::Native1to1
    }
}

/// One tile's picture, as the widget tree holds it.
///
/// `Arc` rather than a copy: the grid keeps the frame it is decoding into, and
/// the primitive that reaches the GPU is a pointer, not 345 KB. `generation`
/// changes when the pixels do, which is what tells the pipeline to upload
/// again — the texture is otherwise reused across frames.
#[derive(Debug, Clone)]
pub struct Tile {
    id: u64,
    generation: u64,
    frame: VideoFrame,
    /// The colour matrix the shader converts this picture with. Decoders emit
    /// Rec.601 limited range, which is the default; a caller that knows its
    /// source is BT.709 or full range sets it with [`Tile::with_matrix`].
    matrix: ColorMatrix,
    /// How the picture is fitted into its cell. A grid tile is [`Fit::Cover`];
    /// the Stage sets the room's chosen mode.
    fit: Fit,
    /// The 1:1 pan offset, in source pixels; positive reveals the right/bottom.
    /// Ignored by any fit but [`Fit::Native1to1`].
    pan: [f32; 2],
    /// Mirror the picture horizontally about its cell's centre. True for the
    /// local self-view — the convention a video call and a bathroom mirror
    /// share — and false for every other tile.
    mirror: bool,
}

impl Tile {
    /// A tile showing a planar I420 picture — the shape every current producer
    /// hands the renderer.
    pub fn new(id: u64, generation: u64, frame: Arc<YuvFrame>) -> Self {
        Self::from_video(id, generation, VideoFrame::I420(frame))
    }

    /// A tile showing a picture in any of the three shapes a producer can hand
    /// the renderer without a CPU format conversion: I420, NV12, or packed.
    pub fn from_video(id: u64, generation: u64, frame: VideoFrame) -> Self {
        Self {
            id,
            generation,
            frame,
            matrix: ColorMatrix::default(),
            fit: Fit::Cover,
            pan: [0.0, 0.0],
            mirror: false,
        }
    }

    /// Set the colour matrix the shader converts this picture with. The default
    /// is Rec.601 limited range, what a decoder produces; this exists so a known
    /// BT.709 or full-range source is not shown through the wrong matrix. No
    /// live producer carries a non-default matrix yet, so only the tests read
    /// it.
    #[allow(dead_code)]
    pub fn with_matrix(mut self, matrix: ColorMatrix) -> Self {
        self.matrix = matrix;
        self
    }

    /// Set how the picture is fitted, and — for [`Fit::Native1to1`] — the pan
    /// offset in source pixels.
    pub fn with_fit(mut self, fit: Fit, pan: [f32; 2]) -> Self {
        self.fit = fit;
        self.pan = pan;
        self
    }

    /// Mirror the picture horizontally about its cell's centre.
    ///
    /// The local self-view is mirrored the way a mirror is (a raised right hand
    /// reads on the left), which is what every video call does so the picture
    /// answers the person in it; a remote tile and a shared screen are pictures
    /// of a world, not of the viewer, and are not. It rides the fit's existing
    /// UV transform, so it costs one negated uniform and no draw.
    pub fn with_mirror(mut self, mirror: bool) -> Self {
        self.mirror = mirror;
        self
    }

    /// The slot this tile owns in the pipeline. Stable for the life of a grid,
    /// unique across grids, so a second meeting cannot reuse a first one's
    /// textures by accident.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Which picture is in the frame. A renderer uploads when this changes.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The source picture's pixel size, which is what a 1:1 fit counts device
    /// pixels against and what decides whether the pan controls can move it.
    pub fn source(&self) -> (u32, u32) {
        (self.frame.width(), self.frame.height())
    }

    /// The frame this tile is showing. A test accessor: the renderer reads the
    /// field directly, so this exists for the tests that assert on pixels.
    #[cfg(test)]
    pub fn frame(&self) -> &VideoFrame {
        &self.frame
    }

    /// Whether this tile is drawn mirrored. Test-only, like [`frame`](Self::frame):
    /// the renderer reads the field directly.
    #[cfg(test)]
    pub fn is_mirrored(&self) -> bool {
        self.mirror
    }
}

impl<Message> Program<Message> for Tile {
    type State = ();
    type Primitive = TilePrimitive;

    fn draw(
        &self,
        _state: &Self::State,
        _cursor: mouse::Cursor,
        _bounds: Rectangle,
    ) -> Self::Primitive {
        TilePrimitive {
            id: self.id(),
            generation: self.generation(),
            frame: self.frame.clone(),
            matrix: self.matrix,
            fit: self.fit,
            pan: self.pan,
            mirror: self.mirror,
        }
    }
}

/// What reaches the renderer: the tile, the frame it shows, and how the picture
/// is fitted into the cell it was given.
#[derive(Debug)]
pub struct TilePrimitive {
    id: u64,
    generation: u64,
    frame: VideoFrame,
    matrix: ColorMatrix,
    fit: Fit,
    pan: [f32; 2],
    mirror: bool,
}

impl shader::Primitive for TilePrimitive {
    type Pipeline = TilePipeline;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        // `bounds` is the cell in logical pixels; the viewport's scale factor is
        // what turns it into device pixels, which only the 1:1 fit needs. The
        // ratio-based fits cancel it out.
        let mut transform = fit_transform(
            self.fit,
            self.pan,
            self.frame.width(),
            self.frame.height(),
            bounds.width,
            bounds.height,
            viewport.scale_factor(),
        );
        if self.mirror {
            transform = transform.mirrored();
        }
        pipeline.upload(device, queue, self, transform);
    }

    fn draw(&self, pipeline: &Self::Pipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
        // The slot is created in `prepare`, which the renderer calls before
        // `draw` for every primitive; a missing one would mean iced broke that
        // order, and drawing nothing beats panicking mid-frame.
        let Some(slot) = pipeline.slots.get(&self.id) else {
            return true;
        };

        render_pass.set_pipeline(&pipeline.pipeline);
        render_pass.set_bind_group(0, &slot.bind_group, &[]);
        render_pass.draw(0..3, 0..1);
        true
    }
}

/// A decoded tile with the participant name that labels it.
///
/// The gallery and the camera strip draw the name over the picture, so a video
/// tile identifies its participant even when the frame itself is solid black (a
/// covered or dark camera). An empty name means there is no participant to name
/// — the synthetic budget grid — and draws no label rather than inventing one.
#[derive(Debug, Clone)]
pub struct NamedTile {
    /// The decoded picture.
    pub tile: Tile,
    /// The roster's display name, or the participant id when the roster has no
    /// entry. Empty when the slot has no participant to name.
    pub name: String,
    /// The participant whose picture this is, for anchoring per-participant
    /// overlays (reactions). Empty on the synthetic grid, where no slot
    /// belongs to anyone.
    pub participant_id: String,
}

impl NamedTile {
    pub fn new(tile: Tile, name: String) -> Self {
        Self {
            tile,
            name,
            participant_id: String::new(),
        }
    }

    /// This tile's participant (see the field).
    pub fn with_participant_id(mut self, participant_id: String) -> Self {
        self.participant_id = participant_id;
        self
    }
}

/// One cell of the camera gallery.
///
/// The gallery draws one cell per publisher the client subscribes to, so a room
/// whose presenter stops sharing keeps its participants on screen instead of
/// collapsing to a single black slab. A slot with a decoded picture is the
/// shader's [`Tile`], labelled with its participant's name; a slot still waiting
/// for one is a [`Placeholder`] card, so every subscribed slot is drawn and no
/// fake picture is ever shown.
#[derive(Debug, Clone)]
pub enum GalleryTile {
    /// A decoded picture, drawn by the shader and labelled with its name.
    Picture(NamedTile),
    /// A publisher with no decoded picture yet: a card carrying their name.
    Placeholder(Placeholder),
}

/// The card the gallery draws for a subscribed publisher whose camera has not
/// produced a picture yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placeholder {
    /// The name to show: the roster's display name for the publisher, or the
    /// participant id when the roster has no entry. Never an invented name.
    pub name: String,
    /// The participant this card stands for (see
    /// [`NamedTile::participant_id`]).
    pub participant_id: String,
}

impl Placeholder {
    /// The initials drawn large on the card: the first character of the first
    /// two words of the name, uppercased. A single-word name gives one letter.
    /// The name is never empty here (it falls back to the participant id), so
    /// this always has at least one character.
    pub fn initials(&self) -> String {
        let mut initials = String::new();
        for word in self.name.split_whitespace().take(2) {
            if let Some(first) = word.chars().next() {
                initials.extend(first.to_uppercase());
            }
        }
        initials
    }
}

/// How to fit a picture into a cell without distorting it: the same thing
/// `ContentFit::Cover` did for the image widget, as a texture-coordinate scale.
///
/// The ratio of the bounds is all that is needed, so it does not matter whether
/// iced handed `draw` logical or physical pixels — the scale factor cancels.
fn cover_scale(source_width: u32, source_height: u32, bounds: Rectangle) -> [f32; 2] {
    let source = source_width.max(1) as f32 / source_height.max(1) as f32;
    let cell = bounds.width.max(1.0) / bounds.height.max(1.0);

    if cell > source {
        // The cell is wider than the picture: fill the width and crop the top
        // and bottom.
        [1.0, source / cell]
    } else {
        [cell / source, 1.0]
    }
}

/// How far a [`Fit::Native1to1`] picture may be panned, in source pixels: half
/// its overflow past the cell on each axis, and zero when it fits. The shader
/// applies the same bound, so the control and the picture cannot disagree.
pub fn one_to_one_pan_limit(
    source_width: u32,
    source_height: u32,
    cell_width: f32,
    cell_height: f32,
    scale_factor: f32,
) -> [f32; 2] {
    let scale = scale_factor.max(1.0);
    let overflow =
        |source: u32, cell: f32| ((source as f32 - cell.max(1.0) * scale) / 2.0).max(0.0);
    [
        overflow(source_width, cell_width),
        overflow(source_height, cell_height),
    ]
}

/// Whether a picture at [`Fit::Native1to1`] is bigger than the cell it is drawn
/// in, i.e. whether panning can reveal anything that is not already visible.
///
/// The pan controls exist only for that case: a centred picture with dead
/// arrows beside it is the redundancy this answers.
pub fn one_to_one_overflows(
    source_width: u32,
    source_height: u32,
    cell_width: f32,
    cell_height: f32,
    scale_factor: f32,
) -> bool {
    one_to_one_pan_limit(
        source_width,
        source_height,
        cell_width,
        cell_height,
        scale_factor,
    )
    .iter()
    .any(|limit| *limit > 0.5)
}

/// The texture-coordinate transform a fit applies, as the fragment shader reads
/// it: a scale and offset about the cell's centre, and whether fragments outside
/// the picture should be painted black (letterboxing) rather than clamping to the
/// edge (cropping).
#[derive(Clone, Copy, Debug, PartialEq)]
struct FitTransform {
    uv_scale: [f32; 2],
    uv_offset: [f32; 2],
    letterbox: bool,
}

impl FitTransform {
    /// Reflect the picture horizontally about the cell's centre.
    ///
    /// The shader computes `(uv - 0.5) * uv_scale + 0.5 + uv_offset`, and a
    /// fragment at `u` must show what the fragment at `1 - u` showed, i.e. the
    /// transform `f` must satisfy `f'(u) = f(1 - u)`. Negating the x scale gives
    /// exactly that; the offset is the picture's pan in texture space, and a
    /// reflection about the *cell's* centre leaves it unchanged. (Negating the
    /// offset too would flip about the texture centre instead, which coincides
    /// only when the offset is zero.) The letterbox test is symmetric under
    /// `x -> 1 - x`, and `-0.0` compares equal to `0.0`, so nothing else changes.
    fn mirrored(mut self) -> Self {
        self.uv_scale[0] = -self.uv_scale[0];
        self
    }
}

/// The transform for one fit. `cell_width`/`cell_height` are logical pixels and
/// `scale_factor` the viewport's; only [`Fit::Native1to1`] reads the factor, to
/// compare the cell with the picture's own pixels.
fn fit_transform(
    fit: Fit,
    pan: [f32; 2],
    source_width: u32,
    source_height: u32,
    cell_width: f32,
    cell_height: f32,
    scale_factor: f32,
) -> FitTransform {
    let source_w = source_width.max(1) as f32;
    let source_h = source_height.max(1) as f32;
    match fit {
        Fit::Cover => FitTransform {
            uv_scale: cover_scale(
                source_width,
                source_height,
                Rectangle {
                    x: 0.0,
                    y: 0.0,
                    width: cell_width.max(1.0),
                    height: cell_height.max(1.0),
                },
            ),
            uv_offset: [0.0, 0.0],
            letterbox: false,
        },
        // Contain fits the whole picture: the short axis fills the cell and the
        // scale grows past 1.0 on the other, so `uv` leaves [0,1] and the bars
        // are black. The same relation the cover crop uses, inverted.
        Fit::Contain => {
            let source = source_w / source_h;
            let cell = cell_width.max(1.0) / cell_height.max(1.0);
            let uv_scale = if cell > source {
                [cell / source, 1.0]
            } else {
                [1.0, source / cell]
            };
            FitTransform {
                uv_scale,
                uv_offset: [0.0, 0.0],
                letterbox: true,
            }
        }
        // One source pixel per device pixel. A cell larger than the picture gets
        // bars (scale > 1); a cell smaller crops (scale < 1). The pan is in
        // source pixels, so dividing by the picture's size gives the uv shift.
        Fit::Native1to1 => {
            let device_w = cell_width.max(1.0) * scale_factor.max(1.0);
            let device_h = cell_height.max(1.0) * scale_factor.max(1.0);
            // The pan can only move the picture as far as its own overflow:
            // past that it paints bars. A picture that fits is centred, so a
            // stale offset left over from a larger share cannot shift it off the
            // middle of the Stage. Both bounds are in source pixels: the 1:1 fit
            // draws a source pixel as a device pixel only where the picture
            // overflows, and that is the only case a non-zero bound applies.
            let [max_x, max_y] = one_to_one_pan_limit(
                source_width,
                source_height,
                cell_width,
                cell_height,
                scale_factor,
            );
            FitTransform {
                uv_scale: [device_w / source_w, device_h / source_h],
                uv_offset: [
                    pan[0].clamp(-max_x, max_x) / source_w,
                    pan[1].clamp(-max_y, max_y) / source_h,
                ],
                letterbox: true,
            }
        }
    }
}

/// The shared GPU state: one pipeline, one sampler, one slot per live tile.
pub struct TilePipeline {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// Whether the render target applies an sRGB transfer function, which
    /// decides the last instruction of the fragment shader.
    linearize: f32,
    slots: HashMap<u64, Slot>,
    /// Frames since the pipeline was created, for [`KEEP_FRAMES`].
    clock: u64,
}

impl shader::Pipeline for TilePipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("tile-plane-sampler"),
            // Linear on both planes: chroma is half resolution, so bilinear
            // sampling is the upscale — a better one than the CPU path's
            // nearest-neighbour replication, and free.
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        let texture = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };

        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tile-plane-layout"),
            entries: &[
                texture(0),
                texture(1),
                texture(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("tile-i420"),
            source: wgpu::ShaderSource::Wgsl(SHADER_WGSL.into()),
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("tile-plane-pipeline-layout"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("tile-plane-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    // The tile is opaque and covers its bounds: no blending is
                    // both cheaper and the thing the image widget did.
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });

        Self {
            pipeline,
            layout,
            sampler,
            linearize: if format.is_srgb() { 1.0 } else { 0.0 },
            slots: HashMap::new(),
            clock: 0,
        }
    }

    fn trim(&mut self) {
        self.clock = self.clock.wrapping_add(1);
        let clock = self.clock;
        self.slots
            .retain(|_, slot| clock.wrapping_sub(slot.used_at) <= KEEP_FRAMES);
    }
}

impl TilePipeline {
    /// Put this picture's planes on the GPU, creating the slot on first sight
    /// and whenever the picture's size or pixel format changes. The upload is
    /// skipped when the generation has not moved: a repaint of an unchanged
    /// frame must not cost 8.6 MB of bus traffic.
    fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        primitive: &TilePrimitive,
        transform: FitTransform,
    ) {
        // A malformed frame is refused rather than uploaded: `write_texture`
        // validates the extent against the data, so a short or over-long plane
        // would panic mid-frame. Dropping the slot draws nothing for it (see
        // `TilePrimitive::draw`), which beats tearing the frame down.
        if !primitive.frame.is_valid() {
            self.slots.remove(&primitive.id);
            return;
        }
        let size = (primitive.frame.width(), primitive.frame.height());
        let format = PlaneFormat::of(&primitive.frame);
        // A change of size or of plane layout needs fresh textures; a change of
        // generation alone is an upload into the ones already there.
        let stale = self
            .slots
            .get(&primitive.id)
            .is_none_or(|slot| slot.size != size || slot.format != format);

        if stale {
            let slot = Slot::new(device, &self.layout, &self.sampler, size, format);
            self.slots.insert(primitive.id, slot);
        }

        let Some(slot) = self.slots.get_mut(&primitive.id) else {
            return;
        };

        slot.used_at = self.clock;
        if needs_upload(slot.generation, primitive.generation) {
            slot.upload(queue, &primitive.frame);
            slot.generation = Some(primitive.generation);
        }
        slot.write_uniform(queue, transform, self.linearize, primitive.matrix, format);
    }
}

/// Whether a slot whose textures hold `held` must upload `generation`: only a
/// moved generation uploads, a repaint of the same generation reuses the
/// textures already on the GPU.
fn needs_upload(held: Option<u64>, generation: u64) -> bool {
    held != Some(generation)
}

/// The plane layout a slot's textures hold, and the tag the fragment shader
/// reads from `flags.z` to pick the matching branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlaneFormat {
    /// Three `R8Unorm` planes: Y, U, V.
    I420,
    /// One `R8Unorm` luma plane and one interleaved `Rg8Unorm` chroma plane.
    Nv12,
    /// One `Rgba8Unorm` plane, already colour (red, green, blue, alpha).
    PackedRgba,
    /// One `Rgba8Unorm` plane holding blue, green, red, alpha.
    PackedBgra,
}

impl PlaneFormat {
    /// The plane layout a picture needs.
    fn of(frame: &VideoFrame) -> Self {
        match frame {
            VideoFrame::I420(_) => PlaneFormat::I420,
            VideoFrame::Nv12(_) => PlaneFormat::Nv12,
            VideoFrame::Packed(f) => match f.order {
                PackedOrder::Rgba => PlaneFormat::PackedRgba,
                PackedOrder::Bgra => PlaneFormat::PackedBgra,
            },
        }
    }

    /// The tag the fragment shader compares against in `fs_main`.
    fn tag(self) -> f32 {
        match self {
            PlaneFormat::I420 => 0.0,
            PlaneFormat::Nv12 => 1.0,
            PlaneFormat::PackedRgba => 2.0,
            PlaneFormat::PackedBgra => 3.0,
        }
    }
}

/// One tile's textures and the bind group that names them.
struct Slot {
    size: (u32, u32),
    /// The layout the three `planes` were created for. A picture that changes
    /// shape at the same size (an I420 slot that starts receiving NV12) needs
    /// fresh textures, not a re-upload into the old ones.
    format: PlaneFormat,
    /// The three sampled planes. Unused planes are one-pixel stand-ins: the
    /// bind group always names three, and only the shader's branch reads the
    /// real ones.
    planes: [wgpu::Texture; 3],
    uniform: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    /// The frame generation currently in the textures; `None` until the first
    /// upload, so a generation of 0 still uploads.
    generation: Option<u64>,
    used_at: u64,
}

impl Slot {
    fn new(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        (width, height): (u32, u32),
        format: PlaneFormat,
    ) -> Self {
        let planes = match format {
            PlaneFormat::I420 => [
                plane(device, "y", width, height, wgpu::TextureFormat::R8Unorm),
                plane(
                    device,
                    "u",
                    width / 2,
                    height / 2,
                    wgpu::TextureFormat::R8Unorm,
                ),
                plane(
                    device,
                    "v",
                    width / 2,
                    height / 2,
                    wgpu::TextureFormat::R8Unorm,
                ),
            ],
            PlaneFormat::Nv12 => [
                plane(device, "y", width, height, wgpu::TextureFormat::R8Unorm),
                plane(
                    device,
                    "uv",
                    width / 2,
                    height / 2,
                    wgpu::TextureFormat::Rg8Unorm,
                ),
                dummy(device),
            ],
            PlaneFormat::PackedRgba | PlaneFormat::PackedBgra => [
                plane(
                    device,
                    "rgba",
                    width,
                    height,
                    wgpu::TextureFormat::Rgba8Unorm,
                ),
                dummy(device),
                dummy(device),
            ],
        };
        let views = planes
            .each_ref()
            .map(|t| t.create_view(&Default::default()));

        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tile-uniform"),
            size: 64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("tile-planes"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&views[0]),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&views[1]),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&views[2]),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: uniform.as_entire_binding(),
                },
            ],
        });

        Self {
            size: (width, height),
            format,
            planes,
            uniform,
            bind_group,
            generation: None,
            used_at: 0,
        }
    }

    fn upload(&self, queue: &wgpu::Queue, frame: &VideoFrame) {
        let (width, height) = self.size;
        // Each plane is row-tight: `write_texture` has no 256-byte alignment
        // rule (that is for buffer copies), so a plane goes up with no padding
        // pass. `bytes_per_row` is the plane's own stride, which for Rg8 chroma
        // is the full luma width (the pair per 2x2 block).
        let write = |texture: &wgpu::Texture,
                     data: &[u8],
                     plane_width: u32,
                     plane_height: u32,
                     bytes_per_row: u32| {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(plane_height),
                },
                wgpu::Extent3d {
                    width: plane_width,
                    height: plane_height,
                    depth_or_array_layers: 1,
                },
            );
        };

        match frame {
            VideoFrame::I420(f) => {
                write(&self.planes[0], &f.y, width, height, width);
                write(&self.planes[1], &f.u, width / 2, height / 2, width / 2);
                write(&self.planes[2], &f.v, width / 2, height / 2, width / 2);
            }
            VideoFrame::Nv12(f) => {
                write(&self.planes[0], &f.y, width, height, width);
                // One interleaved `U, V` pair per 2x2 block: `width` bytes a
                // row of `width / 2` Rg8 texels.
                write(&self.planes[1], &f.uv, width / 2, height / 2, width);
            }
            VideoFrame::Packed(f) => {
                write(&self.planes[0], &f.pixels, width, height, width * 4);
            }
        }
    }

    fn write_uniform(
        &self,
        queue: &wgpu::Queue,
        transform: FitTransform,
        linearize: f32,
        matrix: ColorMatrix,
        format: PlaneFormat,
    ) {
        let c = matrix.coefficients();
        // The shader's `Uniforms` is four vec4s, in this order: uv, flags,
        // luma, chroma.
        let mut bytes = [0u8; 64];
        bytes[0..4].copy_from_slice(&transform.uv_scale[0].to_le_bytes());
        bytes[4..8].copy_from_slice(&transform.uv_scale[1].to_le_bytes());
        bytes[8..12].copy_from_slice(&transform.uv_offset[0].to_le_bytes());
        bytes[12..16].copy_from_slice(&transform.uv_offset[1].to_le_bytes());

        bytes[16..20].copy_from_slice(&linearize.to_le_bytes());
        let letterbox = if transform.letterbox { 1.0f32 } else { 0.0 };
        bytes[20..24].copy_from_slice(&letterbox.to_le_bytes());
        bytes[24..28].copy_from_slice(&format.tag().to_le_bytes());

        bytes[32..36].copy_from_slice(&(c.y_gain as f32).to_le_bytes());
        bytes[36..40].copy_from_slice(&(c.y_offset as f32).to_le_bytes());
        bytes[40..44].copy_from_slice(&(c.rv as f32).to_le_bytes());
        bytes[44..48].copy_from_slice(&(c.gu as f32).to_le_bytes());

        bytes[48..52].copy_from_slice(&(c.gv as f32).to_le_bytes());
        bytes[52..56].copy_from_slice(&(c.bu as f32).to_le_bytes());

        queue.write_buffer(&self.uniform, 0, &bytes);
    }
}

fn plane(
    device: &wgpu::Device,
    name: &str,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(name),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        // A luma plane is `R8Unorm`, not `R8UnormSrgb`: a luma sample is not a
        // colour, and letting the hardware decode it would put the matrix in
        // the wrong domain. Chroma and packed planes carry their own formats.
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

/// A one-pixel plane for the textures a format does not use, so every bind
/// group still names three.
fn dummy(device: &wgpu::Device) -> wgpu::Texture {
    plane(device, "tile-dummy", 1, 1, wgpu::TextureFormat::R8Unorm)
}

#[cfg(test)]
mod tests {
    use super::reference::shade;
    use super::*;

    fn cell(width: f32, height: f32) -> Rectangle {
        Rectangle {
            x: 0.0,
            y: 0.0,
            width,
            height,
        }
    }

    #[test]
    fn a_square_cell_crops_the_sides_of_a_wide_picture() {
        // 640×360 (16:9) in a square cell: fill the height, take the middle
        // 9/16 of the width.
        let scale = cover_scale(640, 360, cell(300.0, 300.0));
        assert!((scale[0] - 0.5625).abs() < 1e-6, "{scale:?}");
        assert_eq!(scale[1], 1.0);
    }

    #[test]
    fn a_wide_cell_crops_the_top_and_bottom_of_a_wide_picture() {
        // A 32:9 cell for a 16:9 picture: the width fills, the height is halved.
        let scale = cover_scale(640, 360, cell(1280.0, 360.0));
        assert_eq!(scale[0], 1.0);
        assert!((scale[1] - 0.5).abs() < 1e-6, "{scale:?}");
    }

    #[test]
    fn a_matching_aspect_changes_nothing() {
        let scale = cover_scale(640, 360, cell(320.0, 180.0));
        assert_eq!(scale, [1.0, 1.0]);
    }

    #[test]
    fn a_zero_sized_cell_does_not_produce_a_nan() {
        let scale = cover_scale(640, 360, cell(0.0, 0.0));
        assert!(scale.iter().all(|s| s.is_finite()), "{scale:?}");
    }

    #[test]
    fn only_the_native_fit_pans() {
        assert_eq!(Fit::default(), Fit::Cover);
        assert!(!Fit::Cover.pans());
        assert!(!Fit::Contain.pans());
        assert!(Fit::Native1to1.pans());
    }

    #[test]
    fn cover_never_letterboxes() {
        // A crop fills the cell, so no sampled uv leaves [0,1] and no bars are
        // needed: the same picture `ContentFit::Cover` drew.
        let t = fit_transform(Fit::Cover, [0.0, 0.0], 640, 360, 300.0, 300.0, 1.0);
        assert!(!t.letterbox, "the crop fits inside the cell");
        assert!((t.uv_scale[0] - 0.5625).abs() < 1e-6, "{t:?}");
        assert_eq!(t.uv_scale[1], 1.0);
        assert_eq!(t.uv_offset, [0.0, 0.0]);
    }

    #[test]
    fn contain_letterboxes_a_wide_picture_in_a_square_cell() {
        // 640×360 (16:9) in a square cell: the width fills, the height gets
        // bars, so the vertical scale grows past 1.
        let t = fit_transform(Fit::Contain, [0.0, 0.0], 640, 360, 300.0, 300.0, 1.0);
        assert_eq!(t.uv_scale[0], 1.0);
        assert!((t.uv_scale[1] - 16.0 / 9.0).abs() < 1e-5, "{t:?}");
        assert!(t.letterbox, "contain must paint bars, not smear edges");
        assert_eq!(t.uv_offset, [0.0, 0.0]);
    }

    #[test]
    fn contain_letterboxes_a_wide_picture_in_a_wide_cell() {
        // A 2:1 cell for a 16:9 picture: the height fills, the width gets bars.
        let t = fit_transform(Fit::Contain, [0.0, 0.0], 640, 360, 600.0, 300.0, 1.0);
        assert!((t.uv_scale[0] - 2.0 / (16.0 / 9.0)).abs() < 1e-5, "{t:?}");
        assert_eq!(t.uv_scale[1], 1.0);
        assert!(t.letterbox);
    }

    #[test]
    fn a_mirrored_fit_reflects_the_picture_about_its_centre() {
        // The self-view is mirrored the way a mirror is: the fragment at `u`
        // shows what the fragment at `1 - u` showed. The test walks every fit,
        // including a panned `Native1to1`, because a non-zero offset is exactly
        // the case a "negate the offset too" mistake gets wrong while still
        // looking right at offset zero.
        let sample = |t: &FitTransform, u: f32| (u - 0.5) * t.uv_scale[0] + 0.5 + t.uv_offset[0];
        for (fit, pan) in [
            (Fit::Cover, [0.0, 0.0]),
            (Fit::Contain, [0.0, 0.0]),
            (Fit::Native1to1, [40.0, -12.0]),
        ] {
            let plain = fit_transform(fit, pan, 640, 360, 300.0, 300.0, 1.0);
            let flipped = plain.mirrored();
            assert_eq!(flipped.uv_scale[0], -plain.uv_scale[0], "{fit:?}");
            assert_eq!(flipped.uv_scale[1], plain.uv_scale[1], "{fit:?}");
            // A reflection about the cell's centre leaves the pan and the
            // letterbox flag exactly as they were.
            assert_eq!(flipped.uv_offset, plain.uv_offset, "{fit:?}");
            assert_eq!(flipped.letterbox, plain.letterbox, "{fit:?}");
            for u in [0.0, 0.25, 0.5, 0.75, 1.0] {
                assert!(
                    (sample(&flipped, u) - sample(&plain, 1.0 - u)).abs() < 1e-6,
                    "{fit:?} at u={u}: {} != {}",
                    sample(&flipped, u),
                    sample(&plain, 1.0 - u)
                );
            }
            // Applying it twice is the identity, so a stale mirror cannot drift.
            assert_eq!(flipped.mirrored(), plain, "{fit:?}");
        }
    }

    #[test]
    fn only_a_tile_built_with_mirror_draws_mirrored() {
        let frame = Arc::new(YuvFrame::black(640, 360));
        let plain = Tile::new(1, 1, Arc::clone(&frame));
        let mirrored = Tile::new(2, 1, Arc::clone(&frame)).with_mirror(true);
        let bounds = cell(300.0, 300.0);
        let p = <Tile as Program<crate::app::Message>>::draw(
            &plain,
            &(),
            mouse::Cursor::Unavailable,
            bounds,
        );
        let m = <Tile as Program<crate::app::Message>>::draw(
            &mirrored,
            &(),
            mouse::Cursor::Unavailable,
            bounds,
        );
        assert!(!p.mirror, "a plain tile draws mirrored");
        assert!(
            m.mirror,
            "a self-view tile did not reach the primitive mirrored"
        );
        assert!(!plain.is_mirrored());
        assert!(mirrored.is_mirrored());
    }

    #[test]
    fn native_one_to_one_uses_device_pixels_not_logical() {
        // A 320×180 logical cell at scale factor 2 is 640×360 device pixels —
        // exactly the picture, so 1:1 means scale 1 and no bars.
        let t = fit_transform(Fit::Native1to1, [0.0, 0.0], 640, 360, 320.0, 180.0, 2.0);
        assert_eq!(t.uv_scale, [1.0, 1.0]);
        assert_eq!(t.uv_offset, [0.0, 0.0]);
        assert!(t.letterbox);
        // A cell larger than the picture shows bars (scale > 1).
        let big = fit_transform(Fit::Native1to1, [0.0, 0.0], 640, 360, 800.0, 600.0, 1.0);
        assert!((big.uv_scale[0] - 1.25).abs() < 1e-6, "{big:?}");
        assert!((big.uv_scale[1] - 600.0 / 360.0).abs() < 1e-6, "{big:?}");
        // A cell smaller than the picture crops (scale < 1).
        let small = fit_transform(Fit::Native1to1, [0.0, 0.0], 640, 360, 320.0, 180.0, 1.0);
        assert_eq!(small.uv_scale, [0.5, 0.5]);
    }

    #[test]
    fn native_pan_is_in_source_pixels() {
        // Panning 64 source pixels right shifts the sampled uv by 64/640.
        let t = fit_transform(Fit::Native1to1, [64.0, -36.0], 640, 360, 320.0, 180.0, 1.0);
        assert!((t.uv_offset[0] - 0.1).abs() < 1e-6, "{t:?}");
        assert!((t.uv_offset[1] + 0.1).abs() < 1e-6, "{t:?}");
    }

    #[test]
    fn native_pan_stops_at_the_pictures_edge() {
        // A 640-wide picture in a 320-wide cell can pan 160 source pixels each
        // way; asking for more must not paint bars past its edge.
        let edge = fit_transform(Fit::Native1to1, [160.0, 0.0], 640, 360, 320.0, 180.0, 1.0);
        assert!((edge.uv_offset[0] - 0.25).abs() < 1e-6, "{edge:?}");
        let past = fit_transform(
            Fit::Native1to1,
            [4000.0, -4000.0],
            640,
            360,
            320.0,
            180.0,
            1.0,
        );
        assert_eq!(past.uv_offset, [0.25, -0.25], "{past:?}");
        // Pressing the other way is bounded the same.
        let negative = fit_transform(Fit::Native1to1, [-4000.0, 0.0], 640, 360, 320.0, 180.0, 1.0);
        assert_eq!(negative.uv_offset, [-0.25, 0.0], "{negative:?}");
    }

    #[test]
    fn a_picture_that_fits_is_centred_whatever_the_pan() {
        // 640x360 inside an 800x600 cell at 1:1 leaves bars on both axes, so
        // there is nothing to pan to: an offset left from a larger share must
        // not shift the picture off the middle.
        let t = fit_transform(
            Fit::Native1to1,
            [500.0, -500.0],
            640,
            360,
            800.0,
            600.0,
            1.0,
        );
        assert_eq!(t.uv_offset, [0.0, 0.0], "{t:?}");
    }

    #[test]
    fn the_pan_limit_and_the_visibility_test_agree_across_hidpi_factors() {
        // The same 1920x1080 picture in a 1000x600 logical cell: at 1.0, 1.25
        // and 1.5 it overflows and the limit shrinks as the device cell grows;
        // at 2.0 the device cell is bigger than the picture, so it fits and the
        // controls must not be drawn.
        let expected = [
            (1.0_f32, [460.0_f32, 240.0_f32], true),
            (1.25, [335.0, 165.0], true),
            (1.5, [210.0, 90.0], true),
            (2.0, [0.0, 0.0], false),
        ];
        for (scale, limit, overflows) in expected {
            let got = one_to_one_pan_limit(1920, 1080, 1000.0, 600.0, scale);
            assert!(
                (got[0] - limit[0]).abs() < 1e-3 && (got[1] - limit[1]).abs() < 1e-3,
                "scale {scale}: limit {got:?}, expected {limit:?}"
            );
            assert_eq!(
                one_to_one_overflows(1920, 1080, 1000.0, 600.0, scale),
                overflows,
                "scale {scale}: visibility disagrees with the limit {got:?}"
            );
        }
    }

    #[test]
    fn a_small_picture_in_a_large_stage_needs_no_pan_controls() {
        // The iter-8 shape: a 320x300 decoded picture in a 1500x800 Stage at
        // 1.25. The five pan buttons were drawn over content five times smaller
        // than the Stage, where they could not move anything.
        assert!(!one_to_one_overflows(320, 300, 1500.0, 800.0, 1.25));
        // A 1-pixel overflow is not worth a control row either.
        assert!(!one_to_one_overflows(801, 300, 800.0, 800.0, 1.0));
        assert!(one_to_one_overflows(900, 300, 800.0, 800.0, 1.0));
    }

    #[test]
    fn the_shader_reads_its_coefficients_from_the_uniform() {
        // The coefficients live once, in `ColorMatrix::coefficients`, and reach
        // the GPU as a uniform. A shader that spelled one out would be free to
        // drift from the CPU reference and the media crate's tests.
        assert!(
            SHADER_WGSL.contains("uniforms.luma"),
            "the shader stopped reading the luma matrix"
        );
        assert!(
            SHADER_WGSL.contains("uniforms.chroma"),
            "the shader stopped reading the chroma matrix"
        );
        // The 601 constants are exactly what must not be baked in.
        for baked in ["298.0", "409.0", "516.0"] {
            assert!(
                !SHADER_WGSL.contains(baked),
                "the shader spells the 601 coefficient {baked}"
            );
        }
    }

    #[test]
    fn the_shader_matches_the_cpu_reference() {
        // A frame with every luma value and a spread of chroma, converted by
        // both paths. The float mirror truncates where the CPU rounds, so a
        // difference of one is the contract; two would be a real disagreement.
        let mut frame = YuvFrame::black(16, 8);
        for (i, b) in frame.y.iter_mut().enumerate() {
            *b = (i * 7) as u8;
        }
        for (i, b) in frame.u.iter_mut().enumerate() {
            *b = (16 + i * 13) as u8;
        }
        for (i, b) in frame.v.iter_mut().enumerate() {
            *b = (240 + i * 11) as u8;
        }

        let cpu = frame.to_rgba();
        let stride = frame.width as usize;

        for row in 0..frame.height as usize {
            for col in 0..frame.width as usize {
                let i = row * stride + col;
                // Nearest chroma sample, which is what the CPU reference does;
                // the shader's bilinear upscale is a deliberate difference and
                // not part of this comparison.
                let c = (row / 2) * (stride / 2) + col / 2;
                let got = shade(
                    frame.y[i],
                    frame.u[c],
                    frame.v[c],
                    ColorMatrix::Bt601Limited,
                );
                let want = &cpu[i * 4..i * 4 + 3];

                for channel in 0..3 {
                    let delta = i32::from(got[channel]) - i32::from(want[channel]);
                    assert!(
                        delta.abs() <= 1,
                        "pixel ({col},{row}) channel {channel}: shader {} vs cpu {} \
                         (y={} u={} v={})",
                        got[channel],
                        want[channel],
                        frame.y[i],
                        frame.u[c],
                        frame.v[c],
                    );
                }
            }
        }
    }

    #[test]
    fn black_and_white_land_where_the_standard_puts_them() {
        assert_eq!(shade(16, 128, 128, ColorMatrix::Bt601Limited), [0, 0, 0]);
        let white = shade(235, 128, 128, ColorMatrix::Bt601Limited);
        assert!(white.iter().all(|c| *c >= 254), "{white:?}");
    }

    #[test]
    fn a_tile_is_a_clone_of_the_frame_not_a_copy() {
        let frame = Arc::new(YuvFrame::black(4, 2));
        let tile = Tile::new(7, 3, frame.clone());
        assert_eq!(tile.id(), 7);
        assert_eq!(tile.generation(), 3);
        assert_eq!(tile.frame().width(), 4);
        // The primitive points at the same bytes: uploading is the only copy.
        let drawn =
            <Tile as Program<()>>::draw(&tile, &(), mouse::Cursor::Unavailable, cell(4.0, 2.0));
        match &drawn.frame {
            VideoFrame::I420(held) => assert!(Arc::ptr_eq(held, &frame)),
            other => panic!("a Tile::new picture is not I420: {other:?}"),
        }
    }

    #[test]
    fn a_repaint_of_the_same_generation_reuses_the_uploaded_textures() {
        // The upload skip condition (`TilePipeline::upload`): a slot already
        // holding the picture's generation must not upload again, while a
        // fresh slot (even at generation 0) and a moved generation must.
        assert!(needs_upload(None, 0), "a fresh slot skipped generation 0");
        assert!(needs_upload(None, 5), "a fresh slot skipped an upload");
        assert!(
            !needs_upload(Some(5), 5),
            "a repaint of generation 5 uploaded again"
        );
        assert!(
            needs_upload(Some(5), 6),
            "a moved generation reused the old textures"
        );
        assert!(
            needs_upload(Some(5), 0),
            "a generation back to 0 reused the old textures"
        );
        // Two prepares of the same tile id and generation carry the same key
        // the reuse check reads, whatever the pixel data is.
        let frame = Arc::new(YuvFrame::black(4, 2));
        let first = Tile::new(7, 5, frame.clone());
        let repaint = Tile::new(7, 5, frame);
        assert_eq!(first.id(), repaint.id());
        assert_eq!(first.generation(), repaint.generation());
        assert!(!needs_upload(
            Some(first.generation()),
            repaint.generation()
        ));
    }

    #[test]
    fn a_placeholder_takes_the_initials_of_the_first_two_words() {
        // The card draws one or two letters, uppercased: the first character of
        // up to two words. A single-word name (or a bare participant id) gives
        // one letter, which is all there is to take.
        let initials = |name: &str| {
            Placeholder {
                name: name.into(),
                participant_id: String::new(),
            }
            .initials()
        };
        assert_eq!(initials("An Binh"), "AB");
        assert_eq!(initials("WebHost"), "W");
        assert_eq!(initials("nguyễn văn đạt"), "NV");
        assert_eq!(initials("d5c961b03f5f6063631beebe9854c16e"), "D");
        // Extra whitespace must not invent a letter.
        assert_eq!(initials("  An   Binh  "), "AB");
    }

    /// One wgpu device, or `None` where the machine has no adapter at all.
    ///
    /// The test below compiles the shader and reads its pixels back, so it wants
    /// a GPU; a headless box without one is not a red test, it is a box where
    /// this claim is unchecked — which the test says out loud.
    fn gpu() -> Option<(wgpu::Device, wgpu::Queue)> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let adapter = iced::futures::executor::block_on(instance.request_adapter(
            &wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                force_fallback_adapter: false,
                compatible_surface: None,
            },
        ))
        .ok()?;
        iced::futures::executor::block_on(
            adapter.request_device(&wgpu::DeviceDescriptor::default()),
        )
        .ok()
    }

    /// Draw one tile into an off-screen texture and read the bytes back.
    fn render(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        frame: &VideoFrame,
    ) -> Vec<u8> {
        let (width, height) = (frame.width(), frame.height());
        let tile = Tile::from_video(1, 1, frame.clone());
        let primitive = <Tile as Program<()>>::draw(
            &tile,
            &(),
            mouse::Cursor::Unavailable,
            cell(width as f32, height as f32),
        );

        let mut pipeline = <TilePipeline as shader::Pipeline>::new(device, queue, format);
        <TilePrimitive as shader::Primitive>::prepare(
            &primitive,
            &mut pipeline,
            device,
            queue,
            &cell(width as f32, height as f32),
            &Viewport::with_physical_size(iced::Size::new(width, height), 1.0),
        );

        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("tile-test-target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("tile-test"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("tile-test"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            <TilePrimitive as shader::Primitive>::draw(&primitive, &pipeline, &mut pass);
        }

        // A buffer copy's rows must be 256-byte aligned, unlike a texture write.
        let unpadded = width * 4;
        let padded = unpadded.div_ceil(256) * 256;
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tile-test-readback"),
            size: u64::from(padded * height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([encoder.finish()]);

        let slice = readback.slice(..);
        let (done, wait) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = done.send(result);
        });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .expect("poll the device");
        wait.recv().expect("the map callback runs").expect("map");

        let mapped = slice.get_mapped_range();
        let mut pixels = Vec::with_capacity((unpadded * height) as usize);
        for row in 0..height as usize {
            let start = row * padded as usize;
            pixels.extend_from_slice(&mapped[start..start + unpadded as usize]);
        }
        drop(mapped);
        readback.unmap();
        pixels
    }

    #[test]
    fn the_shader_draws_the_picture_the_cpu_reference_would() {
        let Some((device, queue)) = gpu() else {
            eprintln!("no wgpu adapter: the shader's pixels are unchecked on this machine");
            return;
        };

        // A flat colour, so bilinear chroma sampling and nearest replication give
        // the same answer and the comparison is about the matrix alone.
        let mut warm = YuvFrame::black(64, 32);
        warm.y.fill(81);
        warm.u.fill(90);
        warm.v.fill(240);
        let cpu = warm.to_rgba();

        // Both target formats: an sRGB surface makes the shader linearise its
        // output, a plain one does not, and both must land on the same bytes.
        for format in [
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureFormat::Rgba8UnormSrgb,
        ] {
            let pixels = render(
                &device,
                &queue,
                format,
                &VideoFrame::I420(Arc::new(warm.clone())),
            );
            assert_eq!(pixels.len(), cpu.len(), "{format:?}");
            for (i, (got, want)) in pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip(cpu.as_chunks::<4>().0)
                .enumerate()
            {
                for channel in 0..3 {
                    let delta = i32::from(got[channel]) - i32::from(want[channel]);
                    assert!(
                        delta.abs() <= 2,
                        "{format:?} pixel {i} channel {channel}: gpu {} vs cpu {}",
                        got[channel],
                        want[channel]
                    );
                }
                assert_eq!(got[3], 255, "{format:?} pixel {i} is not opaque");
            }
        }
    }

    #[test]
    fn the_shader_puts_the_top_of_the_picture_at_the_top() {
        let Some((device, queue)) = gpu() else {
            eprintln!("no wgpu adapter: the shader's orientation is unchecked on this machine");
            return;
        };

        // White above black, and chroma neutral so only the luma plane matters.
        let (width, height) = (32u32, 16u32);
        let mut frame = YuvFrame::black(width, height);
        for (i, y) in frame.y.iter_mut().enumerate() {
            let row = i / width as usize;
            *y = if row < height as usize / 2 { 235 } else { 16 };
        }

        let pixels = render(
            &device,
            &queue,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            &VideoFrame::I420(Arc::new(frame)),
        );
        let at = |col: u32, row: u32| {
            let i = ((row * width + col) * 4) as usize;
            [pixels[i], pixels[i + 1], pixels[i + 2]]
        };

        // Sampling the middle of each half, away from the edge.
        let top = at(width / 2, 2);
        let bottom = at(width / 2, height - 3);
        assert!(top.iter().all(|c| *c >= 250), "top is not white: {top:?}");
        assert!(
            bottom.iter().all(|c| *c <= 5),
            "bottom is not black: {bottom:?}"
        );
    }

    #[test]
    fn each_frame_shape_selects_the_matching_shader_path() {
        let i420 = Arc::new(YuvFrame::black(4, 2));
        assert_eq!(PlaneFormat::of(&VideoFrame::I420(i420)), PlaneFormat::I420);
        let nv12 = Arc::new(Nv12Frame::black(4, 2));
        assert_eq!(PlaneFormat::of(&VideoFrame::Nv12(nv12)), PlaneFormat::Nv12);
        let rgba = Arc::new(PackedFrame::black(4, 2, PackedOrder::Rgba));
        assert_eq!(
            PlaneFormat::of(&VideoFrame::Packed(rgba)),
            PlaneFormat::PackedRgba
        );
        let bgra = Arc::new(PackedFrame::black(4, 2, PackedOrder::Bgra));
        assert_eq!(
            PlaneFormat::of(&VideoFrame::Packed(bgra)),
            PlaneFormat::PackedBgra
        );
        // The tags are the four distinct values `fs_main` branches on, in the
        // order its `if`/`else` chain expects.
        assert_eq!(PlaneFormat::I420.tag(), 0.0);
        assert_eq!(PlaneFormat::Nv12.tag(), 1.0);
        assert_eq!(PlaneFormat::PackedRgba.tag(), 2.0);
        assert_eq!(PlaneFormat::PackedBgra.tag(), 3.0);
    }

    #[test]
    fn an_nv12_picture_draws_the_same_as_its_i420_twin() {
        let Some((device, queue)) = gpu() else {
            eprintln!("no wgpu adapter: the NV12 path is unchecked on this machine");
            return;
        };
        // The same flat picture in both planar shapes: identical luma, and the
        // chroma as two planes (I420) and as interleaved pairs (NV12). Flat
        // chroma makes bilinear and nearest sampling agree, so any gap is the
        // upload path, not the sampler.
        let (width, height) = (32u32, 16u32);
        let mut i420 = YuvFrame::black(width, height);
        i420.y.fill(100);
        i420.u.fill(90);
        i420.v.fill(200);
        let mut nv12 = Nv12Frame::black(width, height);
        nv12.y.fill(100);
        for pair in nv12.uv.as_chunks_mut::<2>().0 {
            pair[0] = 90;
            pair[1] = 200;
        }

        let format = wgpu::TextureFormat::Rgba8Unorm;
        let from_i420 = render(&device, &queue, format, &VideoFrame::I420(Arc::new(i420)));
        let from_nv12 = render(&device, &queue, format, &VideoFrame::Nv12(Arc::new(nv12)));
        assert_eq!(from_i420.len(), from_nv12.len());
        for (i, (a, b)) in from_i420
            .as_chunks::<4>()
            .0
            .iter()
            .zip(from_nv12.as_chunks::<4>().0)
            .enumerate()
        {
            for channel in 0..3 {
                let delta = i32::from(a[channel]) - i32::from(b[channel]);
                assert!(
                    delta.abs() <= 1,
                    "pixel {i} channel {channel}: I420 {a:?} vs NV12 {b:?}"
                );
            }
        }
    }

    #[test]
    fn a_packed_bgra_picture_draws_its_colour_not_a_swapped_one() {
        let Some((device, queue)) = gpu() else {
            eprintln!("no wgpu adapter: the packed path is unchecked on this machine");
            return;
        };
        // A flat pure red in BGRA byte order: `B=0, G=0, R=255, A=255`. The
        // shader's `.bgr` swap is what turns it back into red rather than blue.
        let (width, height) = (8u32, 4u32);
        let mut bgra = PackedFrame::black(width, height, PackedOrder::Bgra);
        for px in bgra.pixels.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[0, 0, 255, 255]);
        }
        let pixels = render(
            &device,
            &queue,
            wgpu::TextureFormat::Rgba8Unorm,
            &VideoFrame::Packed(Arc::new(bgra)),
        );
        for (i, px) in pixels.as_chunks::<4>().0.iter().enumerate() {
            assert!(
                px[0] >= 250 && px[1] <= 5 && px[2] <= 5,
                "packed BGRA red drew {px:?} at pixel {i}"
            );
        }
    }
}
