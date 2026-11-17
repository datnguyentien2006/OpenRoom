/* tslint:disable */
/* eslint-disable */

export class Gallery {
    free(): void;
    [Symbol.dispose](): void;
    /**
     * Total DOM writes performed (the identical-write guarantee is checkable).
     * u32 export: u64 crosses the boundary as BigInt, which JSON chokes on.
     */
    dom_writes(): number;
    /**
     * wasm linear memory in 64 KiB pages.
     */
    heap_pages(): number;
    /**
     * Build `n` tiles under `root`. Each tile: a video slot, a name, a mute
     * badge, a hand badge and a bitrate readout; state classes live on the
     * tile root.
     */
    constructor(root: Element, n: number);
    /**
     * One UI tick: rotate the speaker, toggle two badges, refresh every
     * tile's quality class and bitrate text. Writes only on change, exactly
     * like the JS variant. (u32, not u64: u64 crosses the boundary as
     * BigInt, and no real UI tick counter ever needs that.)
     */
    tick(n: number): void;
}

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly __wbg_gallery_free: (a: number, b: number) => void;
    readonly gallery_dom_writes: (a: number) => number;
    readonly gallery_heap_pages: (a: number) => number;
    readonly gallery_new: (a: any, b: number) => number;
    readonly gallery_tick: (a: number, b: number) => void;
    readonly __wbindgen_malloc: (a: number, b: number) => number;
    readonly __wbindgen_realloc: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_exn_store: (a: number) => void;
    readonly __externref_table_alloc: () => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
