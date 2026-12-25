/**
 * The file parked for the launcher, on a stand-in database that lets go of
 * files as Firefox does: once its record is gone, a file is read only while
 * the connection it came through is open and the File itself is still held.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';
import v8 from 'node:v8';
import vm from 'node:vm';

import { storePendingFile, storeShared, takePendingFile, takeShared } from '../src/lib/context-store.ts';

v8.setFlagsFromString('--expose-gc');

const records = new Map<string, unknown>();
const open = new Set<object>();
/** The files the database handed out, by name. */
const lent = new Map<string, { record: File; file: WeakRef<File>; connection: object }>();

/** A request or a transaction, whose event comes once its caller has set the handler. */
function later<T extends object>(made: T, event: 'onsuccess' | 'oncomplete'): T {
  setTimeout(() => { (made as Partial<Record<typeof event, () => void>>)[event]?.(); });
  return made;
}

function connect(): object {
  const get = (key: string): { result: unknown } => {
    const record = records.get(key);
    if (!(record instanceof File)) return { result: record };
    const file = new File([record], record.name);
    lent.set(file.name, { record, file: new WeakRef(file), connection });
    return { result: file };
  };
  const connection = {
    close() { open.delete(connection); },
    transaction: () => later({
      objectStore: () => ({
        put: (value: unknown, key: string) => { records.set(key, value); return { result: key }; },
        get,
        delete: (key: string) => { records.delete(key); return { result: undefined }; },
      }),
    }, 'oncomplete'),
  };
  open.add(connection);
  return connection;
}
Object.assign(globalThis, { indexedDB: { open: () => later({ result: connect() }, 'onsuccess') } });

/** Read a file where it was handed to, garbage collected before. */
async function read(name: string | undefined): Promise<string> {
  await new Promise((resolve) => { setTimeout(resolve); });
  vm.runInNewContext('gc()');
  const { record, file, connection } = lent.get(name ?? '') ?? assert.fail('no file was taken');
  assert.ok([...records.values()].includes(record) || (open.has(connection) && file.deref()), 'the database let go of the file');
  return record.text();
}
/** Take the parked file and hand it on, as the host does. */
const takeName = async (): Promise<string | undefined> => { const file = await takePendingFile(); return file && 'name' in file ? file.name : undefined; };

void test('a file is read after it was taken, and its record is gone', async () => {
  await storePendingFile(new File(['cat'], 'cat.png'));
  assert.equal(open.size, 0);
  const cat = await takeName();
  assert.equal(records.size, 0);
  assert.equal(await read(cat), 'cat');
  assert.equal(await takeName(), undefined);
  assert.equal(await read(cat), 'cat');
});

void test('one connection stays open, that of the last file', async () => {
  await storePendingFile(new File(['dog'], 'dog.png'));
  assert.equal(await read(await takeName()), 'dog');
  await storeShared({ action: 'url' });
  assert.deepEqual(await takeShared(), { action: 'url' });
  assert.equal(open.size, 1);
});
