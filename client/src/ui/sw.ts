/**
 * Web app service worker: receives what the manifest's share target sends,
 * and serves the app's streamed downloads.
 *
 * The POST carries a file, a link, or text; the worker parks it where the
 * app picks it up (`context-store.ts`) and opens the app. A download is a
 * stream the app hands over, answered once at `download/<id>`. Nothing is
 * cached, so every page still comes from the server.
 * @module
 */
import { storePendingFile, storeShared } from '../lib/context-store.ts';
import { fields } from '../lib/narrow.ts';

/**
 * This script's scope, as the service worker's it runs as.
 * @returns The scope.
 * @throws Error Anywhere else.
 */
function workerScope(): ServiceWorkerScope {
  const scope: unknown = self;
  if (typeof ServiceWorkerGlobalScope === 'undefined' || !(scope instanceof ServiceWorkerGlobalScope)) throw new Error('This script runs as a service worker alone.');
  return scope;
}

const worker = workerScope();

async function receiveShare(request: Request): Promise<Response> {
  // A share the worker cannot read still opens the app, with nothing attached, rather than a failed navigation.
  try {
    const form = await request.formData();
    const file = form.get('file');
    const link = form.get('url') || (String(form.get('text') || '').match(/https?:\/\/\S+/) || [])[0];
    if (file instanceof File && file.size) {
      await storePendingFile(file);
      await storeShared({ action: 'file', filename: file.name, hasFile: true });
    } else if (link) {
      await storeShared({ action: 'url', targetUrl: link });
    } else if (form.get('text') || form.get('title')) {
      await storeShared({ action: 'search', selectionText: String(form.get('text') || form.get('title')) });
    }
  } catch (e) { /* malformed form: nothing to park */ }
  return Response.redirect('./?shared', 303);
}

/** A download the app handed over: the file's name and its bytes. */
interface Download {
  filename: string;
  stream: ReadableStream;
}

const downloads = new Map<string, Download>();

/** A download response; WebKit names the file right only with both filename forms. */
function attachment({ filename, stream }: Download): Response {
  const ascii = filename.replace(/[^\x20-\x7e]|["\\]/g, '_');
  const encoded = encodeURIComponent(filename).replace(/'/g, '%27');
  return new Response(stream, {
    headers: {
      'Content-Type': 'application/octet-stream',
      'Content-Disposition': `attachment; filename="${ascii}"; filename*=UTF-8''${encoded}`,
    },
  });
}

self.addEventListener('install', () => worker.skipWaiting());
self.addEventListener('activate', (event) => event.waitUntil(worker.clients.claim()));
// A message with no stream only keeps the worker running while a download streams.
self.addEventListener('message', (event: MessageEvent<unknown>) => {
  if (event.origin !== self.location.origin) return;
  const { id, filename, stream } = fields(event.data);
  if (stream instanceof ReadableStream && typeof id === 'string') downloads.set(id, { filename: String(filename), stream });
});
self.addEventListener('fetch', (event) => {
  const { url } = event.request;
  if (event.request.method === 'POST' && url === new URL('share', worker.registration.scope).href) {
    event.respondWith(receiveShare(event.request));
    return;
  }
  const id = url.slice(url.lastIndexOf('/') + 1);
  const download = downloads.get(id);
  if (download && url === new URL(`download/${id}`, worker.registration.scope).href) {
    event.respondWith(attachment(download));
    downloads.delete(id);
  }
});
