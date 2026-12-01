/* tslint:disable */
/* eslint-disable */

/**
 * Call once after loading the module. Installs the panic hook when built with the `panic-hook` feature; otherwise does nothing.
 */
export function init(): void;

/**
 * Finish login with the server's base64 response. Returns `{ finalization, exportKey }`
 * (both base64) or throws `"Incorrect password."`.
 */
export function login_finish(password: Uint8Array | number[], server_response: string): any;

/**
 * Start login. Returns the base64 request for the server.
 */
export function login_start(password: Uint8Array | number[]): string;

/**
 * Finish registration with the server's base64 response. Returns the base64 upload for the server. The password
 * is checked again (it is passed in again here).
 */
export function register_finish(password: Uint8Array | number[], server_response: string): string;

/**
 * Finish registration like `register_finish`, and also return the export key: `{ upload, exportKey }` (both base64).
 * Use it when something in the browser is protected with the export key; at registration and at a password change the
 * new key is only available from this call. The password is checked again here, like in `register_finish`.
 */
export function register_finish_with_key(password: Uint8Array | number[], server_response: string): any;

/**
 * Start registration. Returns the base64 request for the server. Throws `NO_PASSWORD_POLICY` until a policy
 * was set, and `PASSWORD_TOO_SHORT`, `PASSWORD_TOO_LONG`, `PASSWORD_NOT_TEXT` or `PASSWORD_DENIED` for a
 * password that does not meet it.
 */
export function register_start(password: Uint8Array | number[]): string;

/**
 * Optionally supply a function `(password: string) => boolean` that returns true for passwords that must be
 * refused (for example a list of common passwords). Pass `null` to remove it. It runs in the browser: the
 * library makes no network request.
 */
export function set_password_denylist(callback?: Function | null): void;

/**
 * Set the rule new passwords must meet: a minimum length (8 to 128) and an optional maximum, counted in
 * Unicode characters of the password as typed (no trimming, no normalization). Throws
 * `INVALID_PASSWORD_POLICY` for bounds outside those limits. Registration refuses until this was called.
 */
export function set_password_policy(min: number, max?: number | null): void;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly init: () => void;
    readonly login_finish: (a: number, b: number, c: number, d: number) => [number, number, number];
    readonly login_start: (a: number, b: number) => [number, number, number, number];
    readonly register_finish: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly register_finish_with_key: (a: number, b: number, c: number, d: number) => [number, number, number];
    readonly register_start: (a: number, b: number) => [number, number, number, number];
    readonly set_password_denylist: (a: number) => void;
    readonly set_password_policy: (a: number, b: number) => [number, number];
    readonly __wbindgen_exn_store: (a: number) => void;
    readonly __externref_table_alloc: () => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_malloc: (a: number, b: number) => number;
    readonly __wbindgen_free: (a: number, b: number, c: number) => void;
    readonly __wbindgen_realloc: (a: number, b: number, c: number, d: number) => number;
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
