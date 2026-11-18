// QR rendering.
//
// The encoder is `qrcode-generator` (MIT, Kazuhiko Arase — see
// THIRD-PARTY-NOTICES.md), not a hand-rolled one: Reed–Solomon, masking and the
// format bits are exactly the kind of thing that looks right and scans wrong.
// This module only turns the encoder's module matrix into pixels the page can
// show, download and print.
//
// What is encoded is the invite link, not the bare room ID: the link carries
// the passcode in the fragment, which browsers never send to a server, so a
// screenshot of the QR does not leak it to the deployment's logs.

import qrcode from "qrcode-generator";

/** Modules of white around the code. Four is what the spec requires. */
const QUIET = 4;

/** Pixel size of one module before the device-pixel-ratio bump. */
const SCALE = 8;

function encode(text: string): ReturnType<typeof qrcode> {
  // Type 0 = pick the smallest version that fits; "M" survives a phone camera
  // at arm's length and keeps the printed code small enough for a slide.
  const qr = qrcode(0, "M");
  qr.addData(text, "Byte");
  qr.make();
  return qr;
}

/** Draw the code for `text` into a canvas, sized for a retina screen. */
export function drawQr(canvas: HTMLCanvasElement, text: string): void {
  const qr = encode(text);
  const count = qr.getModuleCount();
  const side = (count + QUIET * 2) * SCALE;
  const ratio = Math.min(window.devicePixelRatio || 1, 2);
  canvas.width = Math.round(side * ratio);
  canvas.height = Math.round(side * ratio);
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
  // Pure black on pure white, no rounded corners, no logo: a scanner wants
  // contrast, and anything decorative is paid for in failed reads.
  ctx.fillStyle = "#ffffff";
  ctx.fillRect(0, 0, side, side);
  ctx.fillStyle = "#000000";
  for (let row = 0; row < count; row++) {
    for (let col = 0; col < count; col++) {
      if (!qr.isDark(row, col)) continue;
      ctx.fillRect((col + QUIET) * SCALE, (row + QUIET) * SCALE, SCALE, SCALE);
    }
  }
  canvas.dataset["qr"] = text;
}

/** Save the drawn code as a PNG. Returns the file name it used. */
export function downloadQr(canvas: HTMLCanvasElement, filename: string): string {
  const link = document.createElement("a");
  link.href = canvas.toDataURL("image/png");
  link.download = filename;
  link.click();
  return filename;
}