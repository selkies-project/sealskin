/**
 * Requests an extension's service worker has one of the extension's pages make.
 *
 * Chrome takes a certificate the user accepted on its warning page for the
 * requests of pages, and refuses it to an extension's service worker. So a
 * request that failed in the worker is made again by a page that is open,
 * which has the same origin and the same host permissions.
 * @module
 */

import { fields, isRecord, messageOf } from './narrow.ts';

const TYPE = 'sealskin-page-fetch';
/** A failure later than this is no refused certificate, and a page would only wait as long once more. */
const REFUSED_MS = 10000;
/** How often the page is looked for that holds a request: a popup may close at any time, and says nothing. */
const GONE_MS = 1000;

/** What the background gives its requests, all of which a message can carry. */
export interface PlainRequest {
  method?: string;
  headers?: Record<string, string>;
  body?: string;
  credentials?: RequestCredentials;
}

/** Have one page make a request; undefined where the page went away first. */
function askPage(clients: WorkerClients, page: WorkerClient, url: string, init: PlainRequest): Promise<Response | undefined> {
  return new Promise((resolve, reject) => {
    const { port1, port2 } = new MessageChannel();
    const timer = setInterval(() => {
      void clients.get(page.id).then((still) => { if (!still) end(() => { resolve(undefined); }); });
    }, GONE_MS);
    const end = (settle: () => void): void => { clearInterval(timer); port1.close(); settle(); };
    port1.onmessage = ({ data }: MessageEvent<unknown>) => {
      const { status, headers, body, error } = fields(data);
      if (typeof status !== 'number') {
        end(() => { reject(new TypeError(String(error))); });
        return;
      }
      const said = Object.entries(fields(headers)).map(([name, value]): [string, string] => [name, String(value)]);
      // An answer that has no body, as 204, may not be given an empty one.
      end(() => { resolve(new Response(body instanceof ArrayBuffer && body.byteLength ? body : null, { status, headers: said })); });
    };
    page.postMessage({ type: TYPE, url, init }, [port2]);
  });
}

/**
 * Make a request from the worker, or over a page of the extension where HTTPS
 * fails here at once. Pages are asked one after another, never two together:
 * the request may be one that changes something.
 * @param clients The worker's clients.
 * @param url The address.
 * @param init The request.
 * @param pages The paths of the pages that answer (`answerWorker`).
 * @returns The answer.
 * @throws TypeError As `fetch` does, where neither the worker nor a page reaches the address.
 */
export async function fetchOverPage(clients: WorkerClients, url: string, init: PlainRequest, pages: string[]): Promise<Response> {
  const began = Date.now();
  try {
    return await fetch(url, init);
  } catch (error) {
    if (!url.startsWith('https:') || Date.now() - began > REFUSED_MS) throw error;
    const open = await clients.matchAll({ includeUncontrolled: true, type: 'window' });
    for (const page of open.filter((client) => pages.includes(new URL(client.url).pathname))) {
      const answer = await askPage(clients, page, url, init);
      if (answer) return answer;
    }
    throw error;
  }
}

/** Answer the requests the extension's service worker has this page make; in Firefox, whose background is a page, there are none. */
export function answerWorker(): void {
  if (!('serviceWorker' in navigator)) return;
  // Only the worker of this page's own origin can reach it here.
  navigator.serviceWorker.addEventListener('message', (event) => {
    const { type, url, init } = fields(event.data);
    const [port] = event.ports;
    if (type !== TYPE || !port || typeof url !== 'string' || !isRecord(init)) return;
    void (async () => {
      try {
        const response = await fetch(url, init);
        const body = await response.arrayBuffer();
        port.postMessage({ status: response.status, headers: Object.fromEntries(response.headers), body }, [body]);
      } catch (error) {
        port.postMessage({ error: messageOf(error) });
      }
    })();
  });
  navigator.serviceWorker.startMessages();
}
