/** A URL or path of scx_wasm.wasm, its bytes, or a compiled module. Omit to use the bundled file. */
export type WasmSource = string | URL | ArrayBuffer | ArrayBufferView | WebAssembly.Module;

/** Packed pixels, `channels` bytes per pixel (ImageData.data has 4: RGBA). */
export type Pixels = Uint8Array | Uint8ClampedArray;

export class ScxEncoder {
  static load(source?: WasmSource): Promise<ScxEncoder>;
  /** Standard lossless WebP. level 0 fastest .. 4 smallest (default 1). Throws on bad input. */
  webp(pixels: Pixels, width: number, height: number, channels?: 1 | 2 | 3 | 4, level?: 0 | 1 | 2 | 3 | 4): Uint8Array;
  /** An SCX image (decode with ScxDecoder). */
  scx(pixels: Pixels, width: number, height: number, channels?: 1 | 2 | 3 | 4, level?: number): Uint8Array;
}

export type DecodeResult =
  | { status: "ok"; width: number; height: number; channels: number; rgba: Uint8ClampedArray }
  | { status: "need-key" };

export class ScxDecoder {
  static load(source?: WasmSource, maxPixels?: number): Promise<ScxDecoder>;
  /** Decode the next SCX frame. `rgba` is a view valid until the next call; throws on corrupt data. */
  decode(bytes: Uint8Array): DecodeResult;
  /** Forget the previous frame: after a reconnect, or when a frame was lost. */
  reset(): void;
  free(): void;
}

export type PacketStatus = "ok" | "need-keyframe" | "duplicate" | "out-of-order" | "corrupt-packet" | "invalid-reference" | "unsupported-version" | "wrong-stream" | "too-large";
/** Statuses by number, as the wasm module and the C library return them. */
export const PACKET_STATUS: PacketStatus[];

export type PacketResult =
  | { status: "ok"; width: number; height: number; channels: number; key: boolean; seq: bigint; streamId: bigint; rgba: Uint8ClampedArray }
  | { status: Exclude<PacketStatus, "ok"> };

/** Receiver of a live stream of SCXP packets (STREAM_PROTOCOL.md): gives a frame only when it is
 *  exactly the sender's. One packet = one message of your transport. */
export class ScxPacketDecoder {
  static load(source?: WasmSource, options?: { maxPixels?: number; streamId?: bigint }): Promise<ScxPacketDecoder>;
  /** Take one packet. `rgba` is a view valid until the next push. Never throws on bad data. */
  push(bytes: Uint8Array): PacketResult;
  /** True while nothing decodes until a key frame arrives: ask the sender for one. */
  readonly needsKeyframe: boolean;
  /** Forget the stream position and the reference: after connecting to another source. */
  reset(): void;
  free(): void;
}

/** Sender of a live stream of SCXP packets. */
export class ScxPacketEncoder {
  static load(source?: WasmSource, options?: { streamId?: bigint; keyInterval?: number; level?: number }): Promise<ScxPacketEncoder>;
  readonly streamId: bigint;
  /** The next packet. A key frame when forceKey, every keyInterval frames, and when the size or channels change. */
  encode(pixels: Pixels, width: number, height: number, channels?: 1 | 2 | 3 | 4, forceKey?: boolean): Uint8Array;
  free(): void;
}

/** Split an SCXQ sequence file into its coded frames. Throws on a file written in group mode. */
export function scxqFrames(bytes: Uint8Array | ArrayBuffer): Uint8Array[];

/** A sequence file of any kind. The decoder must not be used for anything else meanwhile. */
export class ScxSequence {
  constructor(decoder: ScxDecoder, bytes: Uint8Array | ArrayBuffer);
  readonly length: number;
  /** Gaps in an archive that `scx recover` made: [first frame, number of frames] of each. They count in `length`,
   *  and frame() throws for them. */
  readonly missing: [number, number][];
  /** Frame k, in any order; in order is cheapest. `rgba` is a view valid until the next call. */
  frame(k: number): DecodeResult;
}

/** An SCX image as a URL, Blob or bytes. */
export type ScxSource = string | URL | Blob | ArrayBuffer | ArrayBufferView;

/** Decode an SCX image to a PNG Blob any <img> can show. Browser only. */
export function scxToBlob(src: ScxSource): Promise<Blob>;
/** scxToBlob as an object URL for img.src. Revoke it with URL.revokeObjectURL when done. */
export function scxToURL(src: ScxSource): Promise<string>;
/** Register <scx-img src alt> (default tag "scx-img"). Renders a real <img> inside. Browser only. */
export function defineScxImg(tag?: string): void;

export interface OptimizeResult { blob: Blob; type: string; before: number; after: number }
/** Make an image smaller for the web; never bigger. PNG: lossless WebP, unless it has
 *  transparency. JPEG: browser lossy WebP if smaller. Everything else: as is. Browser only. */
export function optimize(file: Blob, options?: { quality?: number; level?: 0 | 1 | 2 | 3 | 4 }): Promise<OptimizeResult>;
