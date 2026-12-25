/**
 * Pending launch contexts that carry a File.
 *
 * `chrome.runtime.sendMessage` only carries JSON, so a context holding a File
 * (the upload page, mobile file pickers) cannot be handed to the background.
 * Host pages of the same shell share an origin, so the File is parked in
 * IndexedDB here and the JSON part of the context travels through the
 * background as usual with `hasFile: true`. The popup host reunites the two.
 * The web app's service worker parks what the share target received here too.
 * @module
 */

import { isRecord } from './narrow.ts';

const DB_NAME = 'sealskin-shell';
const STORE = 'pending';
const KEY = 'context';
const SHARED_KEY = 'shared';

function openDb(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const req = indexedDB.open(DB_NAME, 1);
    req.onupgradeneeded = () => {
      req.result.createObjectStore(STORE);
    };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error ?? new Error('The database could not be opened.'));
  });
}

/**
 * The last file taken, and the connection it came through. Firefox reads a File
 * whose record is gone, also in a frame it was handed to, only while the
 * connection is open and the page that took the File still holds it.
 */
let taken: { file: Blob; db: IDBDatabase } | null = null;

function run(mode: IDBTransactionMode, fn: (store: IDBObjectStore) => { readonly result: unknown }): Promise<unknown> {
  return openDb().then((db) => new Promise((resolve, reject) => {
    const tx = db.transaction(STORE, mode);
    const store = tx.objectStore(STORE);
    const req = fn(store);
    tx.oncomplete = () => {
      const result = req && req.result;
      if (result instanceof Blob) {
        taken?.db.close();
        taken = { file: result, db };
      } else {
        db.close();
      }
      resolve(result);
    };
    // An abort with no failure behind it leaves the transaction's error null.
    const failed = (): void => { db.close(); reject(tx.error ?? new Error('The transaction was aborted.')); };
    tx.onerror = failed;
    tx.onabort = failed;
  }));
}

async function take(key: string): Promise<unknown> {
  const value = await run('readonly', (store) => store.get(key));
  if (value !== undefined) {
    await run('readwrite', (store) => store.delete(key));
  }
  return value;
}

/** A file parked as its bytes, where the browser kept no Blob. */
interface ParkedBytes {
  /** The file's name; a Blob has none. */
  name: unknown;
  type: string;
  bytes: ArrayBuffer;
}

function isParkedBytes(value: unknown): value is ParkedBytes {
  return isRecord(value) && value.bytes instanceof ArrayBuffer && typeof value.type === 'string';
}

/**
 * Park the file of a launch context.
 * @param file The file.
 */
export async function storePendingFile(file: File | Blob): Promise<void> {
  try {
    await run('readwrite', (store) => store.put(file, KEY));
  } catch (e) {
    // WebKit keeps no Blob in IndexedDB in a private session; the bytes still go in.
    const bytes = await file.arrayBuffer();
    await run('readwrite', (store) => store.put({ name: 'name' in file ? file.name : undefined, type: file.type, bytes }, KEY));
  }
}

/**
 * Take the parked file back. It can be read until this page closes or takes another.
 * @returns The stored file, removed on read; undefined where none is parked.
 */
export async function takePendingFile(): Promise<File | Blob | undefined> {
  const value = await take(KEY);
  if (value instanceof Blob) return value;
  return isParkedBytes(value) ? new File([value.bytes], String(value.name), { type: value.type }) : undefined;
}

/**
 * Park a launch context the web app picks up when it opens.
 * @param context The context.
 */
export function storeShared(context: unknown): Promise<unknown> {
  return run('readwrite', (store) => store.put(context, SHARED_KEY));
}

/**
 * Take the shared context back.
 * @returns The context, removed on read; undefined where none is parked.
 */
export function takeShared(): Promise<unknown> {
  return take(SHARED_KEY);
}
