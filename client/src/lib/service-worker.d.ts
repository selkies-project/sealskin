/**
 * What a script meets where it runs as a service worker, as far as these
 * sources reach it. The DOM typings carry a page's globals alone, and the
 * worker's own library declares the same names another way, so the two
 * cannot both be loaded.
 * @module
 */

/** The class of a service worker's global scope, which no page defines. */
declare const ServiceWorkerGlobalScope: (abstract new () => object) | undefined;

/** A request a service worker may answer in the network's place. */
interface FetchEvent extends Event {
  readonly request: Request;
  respondWith(response: Response | Promise<Response>): void;
}

interface WindowEventMap {
  fetch: FetchEvent;
}
