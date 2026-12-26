/**
 * What a script meets where it runs as a service worker, as far as these
 * sources reach it. The DOM typings carry a page's globals alone, and the
 * worker's own library declares the same names another way, so the two
 * cannot both be loaded.
 * @module
 */

/** A page under a service worker's origin. */
interface WorkerClient {
  readonly id: string;
  readonly url: string;
  postMessage(message: unknown, transfer: Transferable[]): void;
}

/** The pages under a service worker's origin. */
interface WorkerClients {
  claim(): Promise<void>;
  get(id: string): Promise<WorkerClient | undefined>;
  matchAll(options: { includeUncontrolled: boolean; type: 'window' }): Promise<readonly WorkerClient[]>;
}

/** A service worker's global scope: what it has that a page's does not. */
interface ServiceWorkerScope {
  readonly clients: WorkerClients;
  readonly registration: { readonly scope: string };
  skipWaiting(): Promise<void>;
}

/** The class of a service worker's global scope, which no page defines. */
declare const ServiceWorkerGlobalScope: (abstract new () => ServiceWorkerScope) | undefined;

/** An event a service worker stays running for until the work it is handed ends. */
interface ExtendableEvent extends Event {
  waitUntil(work: Promise<unknown>): void;
}

/** A request a service worker may answer in the network's place. */
interface FetchEvent extends ExtendableEvent {
  readonly request: Request;
  respondWith(response: Response | Promise<Response>): void;
}

interface WindowEventMap {
  install: ExtendableEvent;
  activate: ExtendableEvent;
  fetch: FetchEvent;
}
