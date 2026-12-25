/**
 * API helpers for the served pages.
 *
 * Every call goes through the shell bridge: the extension and the mobile app
 * sign the JWT and handle the E2EE session, and the web app calls the server
 * under its sign-in cookie. Pages never see a key.
 * @module
 */

import { bridge, request, type FetchOptions, type RequestOptions } from './bridge.ts';
import { GATEWAY_STATUSES, apiError } from './api-error.ts';
import { fields } from './narrow.ts';

/**
 * API call through the shell.
 *
 * Mirrors the historical page-side wrapper: an empty reply to a DELETE or POST
 * resolves to `{}` so callers can destructure without null checks.
 * @param url Path beginning with `/api/`.
 * @param options fetch-like options: method, headers, body (string).
 * @param opts Bridge request options, such as `timeout`.
 * @returns JSON body.
 * @throws Error With the HTTP status as `status` and, in the web app, the server's `detail` as its message.
 */
export async function secureFetch(url: string, options: FetchOptions = {}, opts: RequestOptions = {}): Promise<unknown> {
  let data: unknown;
  try {
    data = await bridge.secureFetch(url, options, opts);
  } catch (error) {
    const { status, detail } = apiError(error);
    if (!status) throw error;
    // The web app shows the server's sentence; the other shells keep the message they always showed.
    throw Object.assign(bridge.info && bridge.info.shell === 'web' ? new Error(detail) : asError(error), { status });
  }
  if (data === null && (options.method === 'DELETE' || options.method === 'POST')) {
    return {};
  }
  return data;
}

/** What a call threw, as the error its status is laid on: the bridge's own, or one that says what was thrown. */
function asError(thrown: unknown): Error {
  return thrown instanceof Error ? thrown : new Error(String(thrown));
}

/**
 * Load the template editor schema served by the API (plain, same origin).
 * @returns The schema: its `sections` and `settings`.
 */
export async function fetchSchema(): Promise<unknown> {
  const url = new URL('/api/ui/template_schema', document.baseURI);
  const res = await fetch(url, { cache: 'no-cache' });
  if (!res.ok) throw new Error(`Failed to load template schema: ${res.status}`);
  return res.json();
}

/** A launch context, as far as its file is concerned. */
export interface FileContext {
  /** The file the page attached. */
  file?: Blob;
  /** The address the shell was handed a file by. */
  targetUrl?: string;
}

/**
 * Resolve the Blob for a launch context: an attached File wins, otherwise the
 * host fetches the target URL with its privileges.
 * @param context Launch context from `bridge.getContext`.
 * @returns The file, or the host's answer to fetching it: a Blob.
 */
export async function getContextBlob(context: FileContext): Promise<unknown> {
  if (context.file) return context.file;
  if (!context.targetUrl) throw new Error('No file or URL in launch context.');
  return bridge.fetchBlob(context.targetUrl);
}

/**
 * Read a Blob as base64.
 * @param blob The Blob.
 * @returns Its base64, without the `data:` prefix.
 */
function readBlobAsBase64(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result).split(',')[1]);
    // The event carries no message; the reader's own error does.
    reader.onerror = () => reject(reader.error ?? new Error('The blob could not be read.'));
    reader.readAsDataURL(blob);
  });
}

let sending = 0;
/** Lets the page go, while it is held. */
let letGo: (() => void) | null = null;

/** Have the page left only once the user agreed: asked by the browser, or by the shell where that turns the frame. */
function holdPage(): void {
  const stay = (event: Event): void => { event.preventDefault(); };
  const release = (): void => {
    if (letGo !== release) return;
    letGo = null;
    window.removeEventListener('beforeunload', stay);
    window.removeEventListener('pagehide', release);
    void bridge.hold(false);
  };
  letGo = release;
  window.addEventListener('beforeunload', stay);
  window.addEventListener('pagehide', release);
  // A shell of 0.5.3 answers at once. It would show its loading panel for good over a page the browser let stay.
  void bridge.hold(true).then(release);
}

/**
 * Send files with the user asked before the page is left, which would lose them.
 * @param work What sends them.
 * @returns What it returns.
 */
export async function whileSending<T>(work: () => Promise<T>): Promise<T> {
  if (sending++ === 0) holdPage();
  try {
    return await work();
  } finally {
    if (--sending === 0) letGo?.();
  }
}

/**
 * Whether the page may give its place to a session: where it is sending a file, as the user answers.
 * @param question What to ask, translated.
 * @returns True where it may go.
 */
export function mayLeave(question: string): boolean {
  if (letGo && !window.confirm(question)) return false;
  letGo?.();
  return true;
}

/** The pauses before a chunk is sent again, as long as the shells wait for a lost network. */
const CHUNK_RETRY_MS = [1000, 2000, 3000, 4000];

/**
 * Send one chunk of an upload, for as long as its way takes: on a slow uplink that is minutes.
 * @param uploadId The upload.
 * @param index The chunk's place.
 * @param chunk Its bytes.
 */
export async function sendChunk(uploadId: unknown, index: number, chunk: Blob): Promise<void> {
  const body = JSON.stringify({ upload_id: uploadId, chunk_index: index, chunk_data_b64: await readBlobAsBase64(chunk) });
  for (const pause of [...CHUNK_RETRY_MS, null]) {
    try {
      await secureFetch('/api/upload/chunk', { method: 'POST', body }, { timeout: 0 });
      return;
    } catch (error) {
      // A proxy in front found no server for a moment, as while it starts again. A chunk sent twice takes its own place.
      if (pause === null || !GATEWAY_STATUSES.has(Number(fields(error).status))) throw error;
      await new Promise((resolve) => { setTimeout(resolve, pause); });
    }
  }
}

/** How `uploadInChunks` sends a file. */
export interface UploadOptions {
  /** Bytes per chunk (default 1 MiB). */
  chunkSize?: number;
  /** Called after each chunk with the chunks done and their total. */
  onProgress?: (done: number, total: number) => void;
}

/**
 * Upload a Blob through the chunked upload API.
 * @param blob The file.
 * @param filename The name to store it under.
 * @param opts How to send it.
 * @returns The upload's id and the number of chunks sent.
 */
export function uploadInChunks(blob: Blob, filename: string, opts: UploadOptions = {}): Promise<{ uploadId: unknown; totalChunks: number }> {
  return whileSending(() => sendInChunks(blob, filename, opts));
}

async function sendInChunks(blob: Blob, filename: string, opts: UploadOptions): Promise<{ uploadId: unknown; totalChunks: number }> {
  const chunkSize = opts.chunkSize || 1024 * 1024;
  const { upload_id: uploadId } = fields(await secureFetch('/api/upload/initiate', {
    method: 'POST',
    body: JSON.stringify({ filename, total_size: blob.size }),
  }));
  const totalChunks = Math.ceil(blob.size / chunkSize);
  for (let i = 0; i < totalChunks; i++) {
    await sendChunk(uploadId, i, blob.slice(i * chunkSize, Math.min((i + 1) * chunkSize, blob.size)));
    if (opts.onProgress) opts.onProgress(i + 1, totalChunks);
  }
  return { uploadId, totalChunks };
}

/**
 * Open a shell page with optional query parameters. `bridge.openPage` covers
 * the plain case; this variant forwards `params` for hosts that support it
 * (e.g. preselecting a home directory in the file manager).
 * @param page The page to open.
 * @param params Its query parameters.
 */
export function openPage(page: string, params?: object): Promise<unknown> {
  return request('openPage', params ? { page, params } : { page });
}
