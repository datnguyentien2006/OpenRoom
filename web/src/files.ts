// File-transfer wire codec + pure helpers (Phase 4C web parity): the
// TypeScript mirror of `openroom_proto::files`
// (crates/openroom-proto/src/files.rs) and of the client-core decisions in
// `openroom_client_core::files` (sanitize.rs).
//
// Envelope: [version=1, opcode, body], every multi-byte integer
// little-endian. Channel pairing is exact and checked before any body byte
// is trusted: 0x40-0x47 (offer, withdraw, pull start, ack, abort, complete)
// ride `or-rel`; 0x48 (chunk) rides `or-files`. Decoders validate length,
// version, opcode, channel, ranges, enum bytes and UTF-8 and NEVER throw on
// malformed input: they return { ok: false, error }.
//
// This module also carries the pure pieces the room needs before a DOM
// exists: an incremental FIPS 180-4 SHA-256 (no `crypto.subtle`, so it works
// on a plain-HTTP LAN origin too), the filename sanitiser, the dangerous
// extension check, human size formatting and the chunk count.
//
// Strings on the wire are a u16 little-endian byte length followed by that
// many UTF-8 bytes; the length is range-checked before the bytes are read.

/* -- constants (pinned to the Rust contract) ------------------------------- */

export const PROTOCOL_VERSION = 1;
/** Smallest legal file an offer may name, in bytes. */
export const MIN_FILE_SIZE_BYTES = 1n;
/** Largest legal file an offer may name, in bytes (50 MiB). */
export const MAX_FILE_SIZE_BYTES = 50n * 1024n * 1024n;
/** Payload bytes in one file chunk: the fixed chunk size of every transfer. */
export const FILE_CHUNK_SIZE = 32_768;
/** Most bytes in a file name (UTF-8 bytes, not chars). */
export const MAX_FILENAME_BYTES = 120;
/** Most bytes in a MIME type; empty is legal. */
export const MAX_MIME_BYTES = 96;
/** Most file offers one room may hold outstanding at once. */
export const MAX_OFFERS_PER_ROOM = 100;
/** Most file offers one peer may hold outstanding at once. */
export const MAX_OFFERS_PER_PEER = 20;
/** Most chunk credits a transfer may hold, and the most one message grants. */
export const MAX_CREDITS_PER_TRANSFER = 8;
/** Most concurrent uploads one sender may run. */
export const MAX_CONCURRENT_UPLOADS_PER_SENDER = 3;
/** Most concurrent downloads one receiver may run. */
export const MAX_CONCURRENT_DOWNLOADS_PER_RECEIVER = 3;
/** Milliseconds a transfer may make no progress before it is stalled. */
export const TRANSFER_STALL_TIMEOUT_MS = 15_000;
/** Domain byte naming the file-transfer channel in a canvas resync request. */
export const RESYNC_DOMAIN_FILES = 3;

/** Accepted chunks between acks (client-core transfer.rs). */
export const ACK_EVERY_CHUNKS = 4;
/** Credits an ack grants (client-core transfer.rs). */
export const ACK_GRANT = 4;

export const OP_FILE_OFFER_SEND = 0x40;
export const OP_FILE_OFFER_BROADCAST = 0x41;
export const OP_FILE_WITHDRAW = 0x42;
export const OP_FILE_WITHDRAW_BROADCAST = 0x43;
export const OP_FILE_PULL_START = 0x44;
export const OP_FILE_ACK = 0x45;
export const OP_FILE_ABORT = 0x46;
export const OP_FILE_COMPLETE = 0x47;
export const OP_FILE_CHUNK = 0x48;

/** The canvas resync opcode (owned by the canvas codec, carried here for the
 *  file-domain request). */
export const OP_RESYNC_REQUEST = 0x01;

/** Data channels a file payload may arrive on. */
export type FileChannel = "or-rel" | "or-files";

/** Why an offer was withdrawn; wire values start at 1. */
export type WithdrawReason = 1 | 2;
export const WITHDRAW_REASON = {
  withdrawnBySender: 1,
  senderLeft: 2,
} as const satisfies Record<string, WithdrawReason>;

/** Why a transfer was aborted; wire values start at 1. */
export type FileAbortReason = 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10;
export const FILE_ABORT_REASON = {
  cancelled: 1,
  senderLeft: 2,
  offerNotFound: 3,
  busy: 4,
  sourceModified: 5,
  hashMismatch: 6,
  backpressure: 7,
  timeout: 8,
  protocolError: 9,
  ioError: 10,
} as const satisfies Record<string, FileAbortReason>;

/* -- wire shapes ------------------------------------------------------------ */

export type FileMsg =
  | {
      type: "fileOfferSend";
      localOfferSeq: number;
      sizeBytes: bigint;
      chunkSize: number;
      sha256: Uint8Array;
      name: string;
      mime: string;
    }
  | {
      type: "fileOfferBroadcast";
      fileId: bigint;
      senderId: bigint;
      sizeBytes: bigint;
      chunkSize: number;
      sha256: Uint8Array;
      name: string;
      mime: string;
    }
  | { type: "fileWithdraw"; fileId: bigint }
  | {
      type: "fileWithdrawBroadcast";
      fileId: bigint;
      senderId: bigint;
      reason: WithdrawReason;
    }
  | { type: "filePullStart"; fileId: bigint; transferId: bigint; peerId: bigint; initialCredits: number }
  | {
      type: "fileAck";
      transferId: bigint;
      peerId: bigint;
      nextExpectedChunk: number;
      grantCredits: number;
    }
  | { type: "fileAbort"; transferId: bigint; peerId: bigint; reason: FileAbortReason }
  | { type: "fileComplete"; transferId: bigint; peerId: bigint; verifiedSha256: Uint8Array }
  | {
      type: "fileChunk";
      transferId: bigint;
      destPeerId: bigint;
      chunkIdx: number;
      isFinal: boolean;
      data: Uint8Array;
    };

export type FileDecodeResult = { ok: true; msg: FileMsg } | { ok: false; error: string };

/** The channel an opcode belongs to, or null when it is not a file opcode. */
export function channelForFileOpcode(opcode: number): FileChannel | null {
  if (opcode >= OP_FILE_OFFER_SEND && opcode <= OP_FILE_COMPLETE) return "or-rel";
  if (opcode === OP_FILE_CHUNK) return "or-files";
  return null;
}

/* -- decoder ------------------------------------------------------------------ */

class DecodeFailure extends Error {
  constructor(code: string) {
    super(code);
  }
}

function fail(code: string): never {
  throw new DecodeFailure(code);
}

/** Bounds-checked cursor over one message body (offset past the 2-byte header). */
class Reader {
  private readonly bytes: Uint8Array;
  private readonly view: DataView;
  private pos = 0;

  constructor(bytes: Uint8Array) {
    this.bytes = bytes;
    this.view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  }

  private take(n: number): void {
    if (n < 0 || this.pos + n > this.bytes.length) fail("BadLength");
    this.pos += n;
  }

  byte(): number {
    this.take(1);
    return this.view.getUint8(this.pos - 1);
  }

  u16le(): number {
    this.take(2);
    return this.view.getUint16(this.pos - 2, true);
  }

  u32le(): number {
    this.take(4);
    return this.view.getUint32(this.pos - 4, true);
  }

  u64le(): bigint {
    this.take(8);
    return this.view.getBigUint64(this.pos - 8, true);
  }

  sha256(): Uint8Array {
    this.take(32);
    const start = this.pos - 32;
    return this.bytes.slice(start, start + 32);
  }

  bytesOf(n: number): Uint8Array {
    this.take(n);
    const start = this.pos - n;
    return this.bytes.slice(start, start + n);
  }

  remaining(): number {
    return this.bytes.length - this.pos;
  }

  finish(): void {
    if (this.remaining() !== 0) fail("BadLength");
  }
}

function readUtf8(reader: Reader, n: number, code: string): string {
  const raw = reader.bytesOf(n);
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(raw);
  } catch {
    return fail(code);
  }
}

function readName(reader: Reader): string {
  const len = reader.u16le();
  if (len === 0 || len > MAX_FILENAME_BYTES) fail("BadName");
  return readUtf8(reader, len, "BadName");
}

function readMime(reader: Reader): string {
  const len = reader.u16le();
  if (len > MAX_MIME_BYTES) fail("BadMime");
  return readUtf8(reader, len, "BadMime");
}

function readOfferTail(
  reader: Reader,
): { sizeBytes: bigint; chunkSize: number; sha256: Uint8Array; name: string; mime: string } {
  const sizeBytes = reader.u64le();
  if (sizeBytes < MIN_FILE_SIZE_BYTES || sizeBytes > MAX_FILE_SIZE_BYTES) fail("BadSize");
  const chunkSize = reader.u32le();
  if (chunkSize !== FILE_CHUNK_SIZE) fail("BadChunkSize");
  const sha256 = reader.sha256();
  const name = readName(reader);
  const mime = readMime(reader);
  return { sizeBytes, chunkSize, sha256, name, mime };
}

function readWithdrawReason(reader: Reader): WithdrawReason {
  const v = reader.byte();
  if (v === 1 || v === 2) return v;
  return fail("BadFlag");
}

function readAbortReason(reader: Reader): FileAbortReason {
  const v = reader.byte();
  if (v >= 1 && v <= 10) return v as FileAbortReason;
  return fail("BadFlag");
}

/**
 * Validate, then decode, one file payload that arrived on `channel`.
 * The check order mirrors the Rust decoder: length, version, opcode,
 * channel, then the body field by field with exact-length and
 * trailing-byte refusals. Malformed input is a result, never a throw.
 */
export function decodeFileMessage(channel: FileChannel, data: Uint8Array | ArrayBuffer): FileDecodeResult {
  try {
    const bytes = data instanceof Uint8Array ? data : new Uint8Array(data);
    if (bytes.length < 2) fail("TooShort");
    if (bytes[0] !== PROTOCOL_VERSION) fail("BadVersion");
    const opcode = bytes[1] as number;
    const expected = channelForFileOpcode(opcode);
    if (expected === null) fail("UnknownOpcode");
    if (channel !== expected) fail("WrongChannel");
    const r = new Reader(bytes.subarray(2));
    switch (opcode) {
      case OP_FILE_OFFER_SEND: {
        const localOfferSeq = r.u32le();
        const tail = readOfferTail(r);
        r.finish();
        return { ok: true, msg: { type: "fileOfferSend", localOfferSeq, ...tail } };
      }
      case OP_FILE_OFFER_BROADCAST: {
        const fileId = r.u64le();
        const senderId = r.u64le();
        const tail = readOfferTail(r);
        r.finish();
        return { ok: true, msg: { type: "fileOfferBroadcast", fileId, senderId, ...tail } };
      }
      case OP_FILE_WITHDRAW: {
        const fileId = r.u64le();
        r.finish();
        return { ok: true, msg: { type: "fileWithdraw", fileId } };
      }
      case OP_FILE_WITHDRAW_BROADCAST: {
        const fileId = r.u64le();
        const senderId = r.u64le();
        const reason = readWithdrawReason(r);
        r.finish();
        return { ok: true, msg: { type: "fileWithdrawBroadcast", fileId, senderId, reason } };
      }
      case OP_FILE_PULL_START: {
        const fileId = r.u64le();
        const transferId = r.u64le();
        const peerId = r.u64le();
        const initialCredits = r.u16le();
        if (initialCredits === 0 || initialCredits > MAX_CREDITS_PER_TRANSFER) fail("BadCredits");
        r.finish();
        return { ok: true, msg: { type: "filePullStart", fileId, transferId, peerId, initialCredits } };
      }
      case OP_FILE_ACK: {
        const transferId = r.u64le();
        const peerId = r.u64le();
        const nextExpectedChunk = r.u32le();
        const grantCredits = r.u16le();
        if (grantCredits > MAX_CREDITS_PER_TRANSFER) fail("BadCredits");
        r.finish();
        return { ok: true, msg: { type: "fileAck", transferId, peerId, nextExpectedChunk, grantCredits } };
      }
      case OP_FILE_ABORT: {
        const transferId = r.u64le();
        const peerId = r.u64le();
        const reason = readAbortReason(r);
        r.finish();
        return { ok: true, msg: { type: "fileAbort", transferId, peerId, reason } };
      }
      case OP_FILE_COMPLETE: {
        const transferId = r.u64le();
        const peerId = r.u64le();
        const verifiedSha256 = r.sha256();
        r.finish();
        return { ok: true, msg: { type: "fileComplete", transferId, peerId, verifiedSha256 } };
      }
      case OP_FILE_CHUNK: {
        const transferId = r.u64le();
        const destPeerId = r.u64le();
        const chunkIdx = r.u32le();
        const flags = r.byte();
        if ((flags & ~0x01) !== 0) fail("BadFlag");
        const isFinal = (flags & 0x01) !== 0;
        const dataLen = r.u16le();
        // The header is range-checked before the payload is touched, and the
        // declared length must equal the bytes actually carried.
        if (dataLen === 0 || dataLen > FILE_CHUNK_SIZE) fail("BadData");
        if (dataLen !== r.remaining()) fail("BadData");
        const data = r.bytesOf(dataLen);
        r.finish();
        return { ok: true, msg: { type: "fileChunk", transferId, destPeerId, chunkIdx, isFinal, data } };
      }
      default:
        return fail("UnknownOpcode");
    }
  } catch (error) {
    if (error instanceof DecodeFailure) return { ok: false, error: error.message };
    return { ok: false, error: "BadLength" };
  }
}

/** The decoded message, or null on any malformed input. Never throws. */
export function tryDecodeFileMessage(channel: FileChannel, data: Uint8Array | ArrayBuffer): FileMsg | null {
  const decoded = decodeFileMessage(channel, data);
  return decoded.ok ? decoded.msg : null;
}

/* -- encoders ------------------------------------------------------------------ */

class Writer {
  private readonly bytes: number[] = [];
  private readonly scratch = new DataView(new ArrayBuffer(8));

  byte(v: number): void {
    this.bytes.push(v & 0xff);
  }

  u16le(v: number): void {
    this.scratch.setUint16(0, v & 0xffff, true);
    this.bytes.push(this.scratch.getUint8(0), this.scratch.getUint8(1));
  }

  u32le(v: number): void {
    this.scratch.setUint32(0, v >>> 0, true);
    for (let i = 0; i < 4; i++) this.bytes.push(this.scratch.getUint8(i));
  }

  u64le(v: bigint): void {
    this.scratch.setBigUint64(0, v & 0xffffffffffffffffn, true);
    for (let i = 0; i < 8; i++) this.bytes.push(this.scratch.getUint8(i));
  }

  raw(data: Uint8Array): void {
    for (const b of data) this.bytes.push(b);
  }

  finish(): Uint8Array {
    return Uint8Array.from(this.bytes);
  }
}

function begin(w: Writer, opcode: number): void {
  w.byte(PROTOCOL_VERSION);
  w.byte(opcode);
}

/** A u16 length plus the UTF-8 bytes, exactly like the Rust encoder: a length
 *  above u16::MAX truncates the prefix, and the decoder refuses the result. */
function pushString(w: Writer, value: string): void {
  const encoded = new TextEncoder().encode(value);
  w.u16le(encoded.length);
  w.raw(encoded);
}

function checkSha256(sha256: Uint8Array): Uint8Array {
  if (sha256.length !== 32) throw new RangeError(`sha256 must be 32 bytes, got ${sha256.length}`);
  return sha256;
}

/** `0x40`: offer a file to one peer, on `or-rel`. */
export function encodeFileOfferSend(
  localOfferSeq: number,
  sizeBytes: bigint,
  chunkSize: number,
  sha256: Uint8Array,
  name: string,
  mime: string,
): Uint8Array {
  const w = new Writer();
  begin(w, OP_FILE_OFFER_SEND);
  w.u32le(localOfferSeq);
  w.u64le(sizeBytes);
  w.u32le(chunkSize);
  w.raw(checkSha256(sha256));
  pushString(w, name);
  pushString(w, mime);
  return w.finish();
}

/** `0x41`: an accepted offer as the SFU relays it (kept for codec symmetry; a
 *  client never sends it - the SFU is the only broadcaster). */
export function encodeFileOfferBroadcast(
  fileId: bigint,
  senderId: bigint,
  sizeBytes: bigint,
  chunkSize: number,
  sha256: Uint8Array,
  name: string,
  mime: string,
): Uint8Array {
  const w = new Writer();
  begin(w, OP_FILE_OFFER_BROADCAST);
  w.u64le(fileId);
  w.u64le(senderId);
  w.u64le(sizeBytes);
  w.u32le(chunkSize);
  w.raw(checkSha256(sha256));
  pushString(w, name);
  pushString(w, mime);
  return w.finish();
}

/** `0x42`: withdraw one of this sender's own offers, on `or-rel`. */
export function encodeFileWithdraw(fileId: bigint): Uint8Array {
  const w = new Writer();
  begin(w, OP_FILE_WITHDRAW);
  w.u64le(fileId);
  return w.finish();
}

/** `0x44`: open a download with initial credits, on `or-rel`. */
export function encodeFilePullStart(
  fileId: bigint,
  transferId: bigint,
  peerId: bigint,
  initialCredits: number,
): Uint8Array {
  const w = new Writer();
  begin(w, OP_FILE_PULL_START);
  w.u64le(fileId);
  w.u64le(transferId);
  w.u64le(peerId);
  w.u16le(initialCredits);
  return w.finish();
}

/** `0x45`: receiver feedback (next expected chunk + granted credits), on `or-rel`. */
export function encodeFileAck(
  transferId: bigint,
  peerId: bigint,
  nextExpectedChunk: number,
  grantCredits: number,
): Uint8Array {
  const w = new Writer();
  begin(w, OP_FILE_ACK);
  w.u64le(transferId);
  w.u64le(peerId);
  w.u32le(nextExpectedChunk);
  w.u16le(grantCredits);
  return w.finish();
}

/** `0x46`: abort a transfer from either end, on `or-rel`. */
export function encodeFileAbort(transferId: bigint, peerId: bigint, reason: FileAbortReason): Uint8Array {
  const w = new Writer();
  begin(w, OP_FILE_ABORT);
  w.u64le(transferId);
  w.u64le(peerId);
  w.byte(reason);
  return w.finish();
}

/** `0x47`: the receiver finished and verified the digest, on `or-rel`. */
export function encodeFileComplete(transferId: bigint, peerId: bigint, verifiedSha256: Uint8Array): Uint8Array {
  const w = new Writer();
  begin(w, OP_FILE_COMPLETE);
  w.u64le(transferId);
  w.u64le(peerId);
  w.raw(checkSha256(verifiedSha256));
  return w.finish();
}

/** `0x48`: one chunk of file data, on `or-files`. */
export function encodeFileChunk(
  transferId: bigint,
  destPeerId: bigint,
  chunkIdx: number,
  isFinal: boolean,
  data: Uint8Array,
): Uint8Array {
  if (data.length > FILE_CHUNK_SIZE) throw new RangeError(`chunk data too long: ${data.length}`);
  const w = new Writer();
  begin(w, OP_FILE_CHUNK);
  w.u64le(transferId);
  w.u64le(destPeerId);
  w.u32le(chunkIdx);
  w.byte(isFinal ? 1 : 0);
  w.u16le(data.length);
  w.raw(data);
  return w.finish();
}

/** `0x01` with the file domain: ask the SFU to replay the room's offers. */
export function encodeResyncRequestFiles(): Uint8Array {
  return Uint8Array.from([PROTOCOL_VERSION, OP_RESYNC_REQUEST, RESYNC_DOMAIN_FILES]);
}

/* -- SHA-256 (FIPS 180-4), pure TS ------------------------------------------------
 *
 * No `crypto.subtle`: that API only exists in a secure context, and the
 * product is served over plain HTTP on a LAN address. Incremental, so a
 * 50 MiB file is hashed chunk by chunk as it arrives; `clone()` lets
 * `digestHex()` finalize a copy and leave the running hasher intact.
 */

const SHA256_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

const SHA256_H0 = new Uint32Array([
  0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
]);

export class Sha256 {
  private h = new Uint32Array(SHA256_H0);
  private readonly buf = new Uint8Array(64);
  private readonly w = new Uint32Array(64);
  private bufLen = 0;
  private total = 0;

  update(data: Uint8Array | ArrayLike<number>): this {
    const bytes = data instanceof Uint8Array ? data : Uint8Array.from(data as ArrayLike<number>);
    this.total += bytes.length;
    let off = 0;
    if (this.bufLen > 0) {
      const take = Math.min(64 - this.bufLen, bytes.length);
      this.buf.set(bytes.subarray(0, take), this.bufLen);
      this.bufLen += take;
      off = take;
      if (this.bufLen === 64) {
        this.compress(this.buf, 0);
        this.bufLen = 0;
      }
    }
    while (off + 64 <= bytes.length) {
      this.compress(bytes, off);
      off += 64;
    }
    if (off < bytes.length) {
      this.buf.set(bytes.subarray(off), 0);
      this.bufLen = bytes.length - off;
    }
    return this;
  }

  clone(): Sha256 {
    const copy = new Sha256();
    copy.h.set(this.h);
    copy.buf.set(this.buf);
    copy.bufLen = this.bufLen;
    copy.total = this.total;
    return copy;
  }

  /** Lower-case hex digest of everything fed so far; leaves this hasher usable. */
  digestHex(): string {
    const copy = this.clone();
    copy.finish();
    let out = "";
    for (const word of copy.h) out += word.toString(16).padStart(8, "0");
    return out;
  }

  private finish(): void {
    // Bit length as two u32 words: bytes / 2^29 is the high word exactly for
    // any length a JS number holds.
    const bitsLo = (this.total * 8) >>> 0;
    const bitsHi = Math.floor(this.total / 536_870_912) >>> 0;
    const padLen = this.bufLen < 56 ? 56 - this.bufLen : 120 - this.bufLen;
    const pad = new Uint8Array(padLen + 8);
    pad[0] = 0x80;
    const view = new DataView(pad.buffer);
    view.setUint32(padLen, bitsHi, false);
    view.setUint32(padLen + 4, bitsLo, false);
    this.update(pad);
  }

  private compress(block: Uint8Array, off: number): void {
    const w = this.w;
    for (let i = 0; i < 16; i++) {
      const j = off + i * 4;
      w[i] =
        (((block[j] as number) << 24) |
          ((block[j + 1] as number) << 16) |
          ((block[j + 2] as number) << 8) |
          (block[j + 3] as number)) >>>
        0;
    }
    for (let i = 16; i < 64; i++) {
      const x = w[i - 15] as number;
      const y = w[i - 2] as number;
      const s0 = (((x >>> 7) | (x << 25)) ^ ((x >>> 18) | (x << 14)) ^ (x >>> 3)) >>> 0;
      const s1 = (((y >>> 17) | (y << 15)) ^ ((y >>> 19) | (y << 13)) ^ (y >>> 10)) >>> 0;
      w[i] = ((w[i - 16] as number) + s0 + (w[i - 7] as number) + s1) >>> 0;
    }
    let a = this.h[0] as number;
    let b = this.h[1] as number;
    let c = this.h[2] as number;
    let d = this.h[3] as number;
    let e = this.h[4] as number;
    let f = this.h[5] as number;
    let g = this.h[6] as number;
    let hh = this.h[7] as number;
    for (let i = 0; i < 64; i++) {
      const s1 = (((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7))) >>> 0;
      const ch = ((e & f) ^ (~e & g)) >>> 0;
      const t1 = (hh + s1 + ch + (SHA256_K[i] as number) + (w[i] as number)) >>> 0;
      const s0 = (((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10))) >>> 0;
      const maj = ((a & b) ^ (a & c) ^ (b & c)) >>> 0;
      const t2 = (s0 + maj) >>> 0;
      hh = g;
      g = f;
      f = e;
      e = (d + t1) >>> 0;
      d = c;
      c = b;
      b = a;
      a = (t1 + t2) >>> 0;
    }
    this.h[0] = ((this.h[0] as number) + a) >>> 0;
    this.h[1] = ((this.h[1] as number) + b) >>> 0;
    this.h[2] = ((this.h[2] as number) + c) >>> 0;
    this.h[3] = ((this.h[3] as number) + d) >>> 0;
    this.h[4] = ((this.h[4] as number) + e) >>> 0;
    this.h[5] = ((this.h[5] as number) + f) >>> 0;
    this.h[6] = ((this.h[6] as number) + g) >>> 0;
    this.h[7] = ((this.h[7] as number) + hh) >>> 0;
  }
}

/** One-shot SHA-256 of `bytes` as lower-case hex. */
export function sha256Hex(bytes: Uint8Array | ArrayLike<number>): string {
  const hasher = new Sha256();
  hasher.update(bytes);
  return hasher.digestHex();
}

/** Known-answer vectors for the SHA-256 above (the E2E hook checks them). */
export const SHA256_TEST_VECTORS: ReadonlyArray<{ input: string; hex: string }> = [
  { input: "", hex: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855" },
  { input: "abc", hex: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad" },
  {
    input: "The quick brown fox jumps over the lazy dog",
    hex: "d7a8fbb307d7809469ca9abcb0082e4f8d5651e46d3cdb762d02d0bf37c9e592",
  },
  {
    input: "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
    hex: "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
  },
];

/** Whether every known-answer vector hashes to its pinned digest. */
export function sha256SelfCheck(): boolean {
  const encoder = new TextEncoder();
  return SHA256_TEST_VECTORS.every((vector) => sha256Hex(encoder.encode(vector.input)) === vector.hex);
}

/* -- filename sanitising (client-core files::sanitize) --------------------------- */

/** Windows device names, matched case-insensitively against the stem. */
const RESERVED_STEMS = [
  "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
  "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/** Extensions that run code (or open a shell) when double-clicked. */
const DANGEROUS_EXTENSIONS = [
  "exe", "bat", "cmd", "ps1", "msi", "msp", "scr", "vbs", "vbe", "js", "jse", "wsf", "wsh",
  "com", "pif", "lnk", "hta", "dll", "cpl", "reg", "jar", "sh", "dmg", "pkg", "appimage",
];

const FORBIDDEN_NAME_CHARS = new Set(['<', '>', ':', '"', '/', '\\', '|', '?', '*']);

function utf8Length(s: string): number {
  return new TextEncoder().encode(s).length;
}

/** The longest prefix of `s` within `maxBytes`, never splitting a character. */
function truncateUtf8(s: string, maxBytes: number): string {
  if (utf8Length(s) <= maxBytes) return s;
  const encoder = new TextEncoder();
  let out = "";
  let used = 0;
  for (const ch of s) {
    const n = encoder.encode(ch).length;
    if (used + n > maxBytes) break;
    out += ch;
    used += n;
  }
  return out;
}

function stripDrivePrefix(name: string): string {
  if (name.length >= 2 && /[A-Za-z]/.test(name[0] as string) && name[1] === ":") return name.slice(2);
  return name;
}

function isReservedStem(name: string): boolean {
  const stem = name.split(".")[0] ?? name;
  return RESERVED_STEMS.some((reserved) => stem.toUpperCase() === reserved);
}

function truncatePreservingExtension(name: string, maxBytes: number): string {
  if (utf8Length(name) <= maxBytes) return name;
  const dot = name.lastIndexOf(".");
  if (dot >= 0) {
    const stem = name.slice(0, dot);
    const extension = name.slice(dot);
    if (stem.length > 0 && utf8Length(extension) < maxBytes) {
      const kept = truncateUtf8(stem, maxBytes - utf8Length(extension)).replace(/\s+$/, "");
      if (kept.length > 0) return kept + extension;
    }
  }
  return truncateUtf8(name, maxBytes).replace(/[. ]+$/, "");
}

/**
 * Reduce `raw` to one safe basename: the text after the last separator, no
 * drive prefix, no `..`, no control or Windows-forbidden characters, trimmed
 * edges, a defused device name, capped at {@link MAX_FILENAME_BYTES} bytes
 * with the extension kept, and `unnamed_file` when nothing is left.
 */
export function sanitizeFilename(raw: string): string {
  const base = raw.split(/[/\\]/).pop() ?? raw;
  const noDots = stripDrivePrefix(base).replaceAll("..", "");
  let cleaned = "";
  for (const ch of noDots) {
    if (/\p{Cc}/u.test(ch) || FORBIDDEN_NAME_CHARS.has(ch)) continue;
    cleaned += ch;
  }
  let name = cleaned.trimStart().replace(/[.\s]+$/u, "");
  if (isReservedStem(name)) name = `_${name}`;
  name = truncatePreservingExtension(name, MAX_FILENAME_BYTES);
  return name.length === 0 ? "unnamed_file" : name;
}

/** Whether a sanitised name's extension is one that runs code when opened. */
export function isDangerousExtension(safeName: string): boolean {
  const dot = safeName.lastIndexOf(".");
  if (dot < 0) return false;
  const extension = safeName.slice(dot + 1).toLowerCase();
  return DANGEROUS_EXTENSIONS.includes(extension);
}

/** Binary-unit size text, mirroring client-core `human_size`: `512 B`,
 *  `1.5 KiB`, `8.0 MiB`. */
export function humanSize(bytes: number | bigint): string {
  const n = typeof bytes === "bigint" ? Number(bytes) : bytes;
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  if (n < 1024) return `${n} B`;
  let value = n;
  let unit = 0;
  while (value >= 1023.95 && unit + 1 < units.length) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toFixed(1)} ${units[unit]}`;
}

/** Chunks a file of `sizeBytes` needs, saturating at u32::MAX like the Rust
 *  `chunk_count`. */
export function chunkCount(sizeBytes: number | bigint): number {
  const size = typeof sizeBytes === "bigint" ? sizeBytes : BigInt(sizeBytes);
  const chunks = (size + BigInt(FILE_CHUNK_SIZE) - 1n) / BigInt(FILE_CHUNK_SIZE);
  return chunks > 0xffffffffn ? 0xffffffff : Number(chunks);
}

/** Lower-case hex of a byte array (digests, ids in the hook surface). */
export function bytesToHex(bytes: Uint8Array): string {
  let out = "";
  for (const b of bytes) out += b.toString(16).padStart(2, "0");
  return out;
}

/** Parse exactly 64 hex characters into 32 bytes (a SHA-256 digest); throws
 *  RangeError on any other length or a non-hex character. */
export function hexToBytes(hex: string): Uint8Array {
  if (hex.length !== 64 || /[^0-9a-fA-F]/.test(hex)) {
    throw new RangeError(`expected exactly 64 hex characters, got ${hex.length}`);
  }
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  return out;
}
