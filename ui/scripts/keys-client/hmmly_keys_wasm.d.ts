/* tslint:disable */
/* eslint-disable */

/**
 * The pin to store after the user explicitly accepted a changed key (unverified again).
 */
export function accept_key_change(viewer: string, contact: string, key: Uint8Array | number[]): string;

/**
 * Whether a valid blob uses weaker parameters than the current ones and should be re-wrapped at the next login.
 * Throws the same blob errors as `unwrap_private_key`.
 */
export function blob_needs_rewrap(blob: string): boolean;

/**
 * Derive a sealing keypair from the account's P-256 private key (PKCS#8) and a non-empty `label` (at most 1 KiB),
 * deterministically: `{ privateKey: Uint8Array (PKCS#8), publicKey: Uint8Array (raw, 65 bytes) }`. Seal to the derived
 * key, never to the account key itself. Throws `EMPTY_LABEL`, `TOO_LARGE` or `BAD_PRIVATE_KEY`.
 */
export function derive_sealing_keypair(account_private: Uint8Array | number[], label: Uint8Array | number[]): any;

/**
 * The fingerprint digits (8 groups of 4) for the pair. Pass raw key bytes, not base64 text.
 */
export function fingerprint(own_account: string, own_key: Uint8Array | number[], their_account: string, their_key: Uint8Array | number[]): string;

/**
 * Generate a P-256 sealing keypair: `{ privateKey: Uint8Array (PKCS#8), publicKey: Uint8Array (raw, 65 bytes) }`.
 * The private key is plain bytes in JavaScript memory, which cannot be wiped: services that must hold a key
 * only in RAM should use the native Rust API.
 */
export function generate_sealing_keypair(): any;

/**
 * The verified pin. Throws `KEY_MISMATCH` unless `key` is the currently pinned key, `BAD_PIN` for a malformed pin.
 */
export function mark_key_verified(stored: string, viewer: string, contact: string, key: Uint8Array | number[]): string;

/**
 * Compare a contact's key with the stored pin (`null` if none). Returns
 * `{ outcome: "first" | "same" | "changed", verified, pin }`; `pin` is set only for `first` (store it).
 * For `changed`, `verified` says whether the stored pin had been verified. Never overwrites a stored pin.
 */
export function observe_key(stored: string | null | undefined, viewer: string, contact: string, key: Uint8Array | number[]): any;

/**
 * Open sealed data with the recipient's PKCS#8 private key and the same `context`. Throws `BAD_PRIVATE_KEY`,
 * `BAD_SEALED`, `EMPTY_CONTEXT`, `TOO_LARGE`, or `DECRYPT_FAILED` (wrong key, wrong context or altered data).
 */
export function open_sealed(recipient_private: Uint8Array | number[], sealed: Uint8Array | number[], context: Uint8Array | number[]): Uint8Array;

/**
 * Seal `plaintext` to a recipient's raw 65-byte P-256 public key, bound to `context` (mandatory, at most 1 KiB).
 * Anyone with the public key can seal; the sender is not authenticated. Throws `BAD_PUBLIC_KEY`, `EMPTY_CONTEXT`,
 * `TOO_LARGE` (plaintext over 8 MiB or context over 1 KiB) or `RNG_FAILED`.
 */
export function seal_to_key(recipient_public: Uint8Array | number[], plaintext: Uint8Array | number[], context: Uint8Array | number[]): Uint8Array;

/**
 * Unwrap a blob. This is also the unlock call: it needs no earlier call and keeps no state. `password` and
 * `export_key` are overwritten with zeros before the call returns, also on error (the copy inside the WASM memory
 * and the caller's `Uint8Array`). The returned PKCS#8 bytes are the caller's to import and wipe; one freed copy
 * stays in the WASM memory until it is overwritten. Throws `BAD_BLOB`, `PARAMS_BELOW_MINIMUM` or `PARAMS_ABOVE_MAXIMUM` (before any key derivation),
 * the input errors above, or `DECRYPT_FAILED` for a wrong password, export key or account or an altered blob.
 */
export function unwrap_private_key(blob: string, password: Uint8Array, export_key: Uint8Array, account: string): Uint8Array;

/**
 * Wrap a private key (PKCS#8 bytes) with the password (UTF-8 bytes) and the 64-byte OPAQUE export key, bound to
 * `account`. Salt and nonce are generated inside from the OS RNG. Returns the blob string (`hw1:` + base64).
 * `private_key`, `password` and `export_key` are overwritten with zeros before the call returns, also on error
 * (both the copy inside the WASM memory and the caller's `Uint8Array`); pass copies to keep them.
 * Throws `EMPTY_ACCOUNT`, `EMPTY_PASSWORD`, `EMPTY_KEY`, `KEY_TOO_LARGE`, `BAD_EXPORT_KEY` or `RNG_FAILED`.
 */
export function wrap_private_key(private_key: Uint8Array, password: Uint8Array, export_key: Uint8Array, account: string): string;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly accept_key_change: (a: number, b: number, c: number, d: number, e: number, f: number) => [number, number, number, number];
    readonly blob_needs_rewrap: (a: number, b: number) => [number, number, number];
    readonly derive_sealing_keypair: (a: number, b: number, c: number, d: number) => [number, number, number];
    readonly fingerprint: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number) => [number, number, number, number];
    readonly generate_sealing_keypair: () => [number, number, number];
    readonly mark_key_verified: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number) => [number, number, number, number];
    readonly observe_key: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number) => [number, number, number];
    readonly open_sealed: (a: number, b: number, c: number, d: number, e: number, f: number) => [number, number, number, number];
    readonly seal_to_key: (a: number, b: number, c: number, d: number, e: number, f: number) => [number, number, number, number];
    readonly unwrap_private_key: (a: number, b: number, c: number, d: number, e: any, f: number, g: number, h: any, i: number, j: number) => [number, number, number, number];
    readonly wrap_private_key: (a: number, b: number, c: any, d: number, e: number, f: any, g: number, h: number, i: any, j: number, k: number) => [number, number, number, number];
    readonly __wbindgen_exn_store: (a: number) => void;
    readonly __externref_table_alloc: () => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_malloc: (a: number, b: number) => number;
    readonly __wbindgen_realloc: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_free: (a: number, b: number, c: number) => void;
    readonly __externref_table_dealloc: (a: number) => void;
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
