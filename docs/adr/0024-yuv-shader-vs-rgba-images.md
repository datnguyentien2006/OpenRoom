# ADR-0024 — The grid's pixels: RGBA images in M1, an I420 shader before decode

**Status:** accepted (2026-11-20), implemented and measured the same day in
`crates/openroom-desktop/src/tile.rs` — 3.19–3.68 ms p95 with 0.00 % of frames over
budget, against 12.3–17.9 ms on this path. See §Outcome.
**Decision owner:** operator model of the M1 milestone
([`../desktop-architecture.md`](../desktop-architecture.md) §4 lists
"image-vs-shader decision" as an M1 deliverable).
**Amends:** [0023](0023-native-desktop-client.md) §Consequences — iced's
`image` widget was the assumed path; this records what measuring it changed.
**Evidence:** `crates/openroom-client-media/examples/convert_cost.rs`, run
2026-11-20 on the machine in
[`../perf/desktop-budgets.md`](../perf/desktop-budgets.md), plus the grid probe
runs of the same day before and after the shader.

## Context

M1 feeds the 25-tile grid synthetic I420 frames and hands the renderer RGBA,
because that is what `iced::widget::image` takes. The grid's budget is 16.7 ms
p95 for 25 tiles at 640×360, 30 fps.

Two numbers decide the question, and both were measured rather than argued:

| What | Measured |
|---|---|
| I420 → RGBA, 25 tiles, fresh buffer per tile | **10.5–11.5 ms/frame** |
| Same, one reused buffer | 10.7–11.8 ms/frame |
| Allocating and `memset`ing the 25 RGBA buffers | 2.3–2.6 ms/frame |
| Copy-through floor (touch the same bytes, no colour maths) | 1.1–1.2 ms/frame |
| Generating the 25 synthetic I420 frames | 0.28 ms/frame |
| Upload per frame, RGBA | **23.0 MB** |
| Upload per frame, I420 | **8.6 MB** |
| Grid frame CPU, p95 (probe, 60 s) | 12.3–14.3 ms |

The ranges are five runs of the same binary on the same day, not five
configurations: this machine's core speed moves ±10 % with what else is running,
and a quiet-run figure quoted to two decimals would be a claim the machine
cannot keep.

So about 88 % of a frame's CPU is a colour conversion the GPU would do for
free, and the renderer is handed 2.7× more bytes than the decoder produced. The
synthetic source is 0.28 ms of the frame: the budget is measuring the
conversion, not the test harness that feeds it.

Reusing the buffer saves nothing measurable (10.7 vs 10.5 ms — inside this
machine's noise): the cost is the arithmetic, not the allocator. That kills the
"just keep the buffer" idea that the doc comment on `to_rgba` used to suggest.

## Decision

**M1 keeps `image` and the CPU conversion.** Its job was to measure the frame
path before a codec existed, and it did: 13.1 ms p95 against a 16.7 ms budget is
inside, with 3.6 ms of headroom that nothing else in M1 needs.

**M2's first change, before any decoder lands, is a `shader::Program`** that
uploads the three I420 planes as separate single-channel textures and does the
matrix in the fragment shader. iced 0.14 has the API for it:
`iced::widget::shader::{Program, Primitive, Pipeline, Storage}`
(`iced_widget-0.14.2/src/shader/`), where a `Primitive` owns a wgpu pipeline and
the `Program` decides what to draw.

**Why before decode, not after:** decode and audio out arrive in M2 and need
CPU of their own. 10.5–11.5 ms of a 16.7 ms budget spent on colour is a third of
a core at 30 fps — affordable while nothing else runs, not affordable next to a
software H.264 decoder. Fixing the frame path first also means the M2 CPU
numbers measure decode rather than decode-plus-a-known-symptom.

## Rejected alternatives

- **Convert on a worker thread.** Moves 11.5 ms off the UI thread but keeps
  paying it: 25 tiles × 30 fps is ~8.6 core-seconds per second of meeting on one
  extra core, and the upload is still 23 MB/frame. It also adds a frame of
  latency and a queue to drop from.
- **SIMD the converter.** A 2–3× constant factor is plausible and cheap to try,
  but it caps out at ~5 ms/frame and does not touch the 23 MB upload. Worth
  doing only if a shader turns out to be impossible.
- **Software renderer (`iced`'s `tiny-skia` path).** Removes the GPU dependency
  but keeps every byte and every pixel on the CPU. Already the situation on this
  machine (see below); it is a fallback, not an improvement.

## Consequences

- The grid kept a known 88 %-of-frame cost that was scheduled for deletion in
  M2. It was deleted on 2026-11-20, before decode, and this ADR is where that is
  written down so it is not rediscovered as a mystery when M2's frame numbers
  look different from M1's.
- **The measurements above are software-renderer numbers.** On this renderer
  WSLg gives iced lavapipe (Vulkan on llvmpipe) or GL through Zink, so by default
  the renderer is software: the bare-window RSS is dominated by `libLLVM.so` at
  58.9 MB and the lavapipe/gallium drivers. A fragment shader here runs on the
  same CPU the conversion does, so on this renderer the shader buys the upload
  reduction (2.7× fewer bytes) and not the arithmetic. The decision holds
  anyway — the target machine has a GPU — and the M2 gate was later measured on a
  hardware renderer this host does reach (`WGPU_BACKEND=gl GALLIUM_DRIVER=d3d12`;
  see [`perf/desktop-budgets.md` §The hardware renderer this host
  has](../perf/desktop-budgets.md#the-hardware-renderer-this-host-has-and-the-two-ways-in)).
- `to_rgba_into` stays, and stays tested against `to_rgba`; it is the reference
  the shader is checked against, tile for tile.

## Outcome (measured, 2026-11-20)

`crates/openroom-desktop/src/tile.rs` is the module. `Tile` is the
`shader::Program` and holds an `Arc<YuvFrame>`; `TilePrimitive` draws a single
oversized triangle into the viewport iced assigns it; `TilePipeline` owns one
pipeline and one sampler, plus one slot per live tile id — three textures and a
uniform buffer — created on first sight and dropped after `KEEP_FRAMES` frames
without being drawn. The widget tree changed only from `widget::image(handle)` to
`widget::shader(tile)`.
`image-without-codecs` left iced's feature list, and `image`, `moxcms`, `pxfm`,
`kamadak-exif`, `byteorder-lite` and `mutate_once` left `Cargo.lock`.

Two 60 s runs on the same machine and command as M1's:

| | M1, image path | After the shader |
|---|---|---|
| Frame p95 | 12.3–17.9 ms | **3.19–3.68 ms** |
| Frames over 16.7 ms | 0.17–26.4 % | **0.00 %** |
| Grid RSS | 460–542 MiB | **173 MiB** |
| Upload per frame | 23.0 MB | 8.6 MB |

The prediction was "~2 ms of frame"; the measurement is 3.2–3.7, and the
difference is the rasteriser. This machine runs the fragment shader on lavapipe,
so the matrix is still CPU work: it moved from a scalar walk over every *source*
pixel on one thread to a vectorised shader over the *displayed* pixels on
llvmpipe's threads. That explains both the size of the win here and why the
"measure the M2 gate where the renderer is real" limitation above still stands —
on a GPU the shader term approaches zero, so 3.2–3.7 ms is a floor for the
improvement, not a ceiling.

What this machine proves: the conversion loop, the 23 MB/frame of RGBA and the
image cache behind the RSS plateau are gone, and the grid meets its budget with
13 ms of headroom. What it cannot show is GPU behaviour. The shader is therefore
checked twice in the gate — float-for-float against `to_rgba`, and by drawing
into an off-screen texture and reading the bytes back in both a plain and an
sRGB target — so a shader that compiles but draws wrongly fails a test rather
than a screen.