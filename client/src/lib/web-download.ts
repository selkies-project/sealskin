/**
 * The service worker the web app saves a file as it arrives with: it answers
 * a download's address.
 * @module
 */

/** The pages the service worker answers for; the web app itself, at `/`, is none of them. */
const SCOPE = '/ui/';
const WORKER_WAIT_MS = 3000;

/**
 * The service worker once it runs. Not `serviceWorker.ready`: that waits for one that answers for this very page, for good.
 * @returns The worker, or null where none runs in time.
 */
export async function downloadWorker(): Promise<ServiceWorker | null> {
  const registration = await navigator.serviceWorker.getRegistration(SCOPE);
  const worker = registration?.active ?? registration?.waiting ?? registration?.installing;
  if (!worker || worker === registration?.active) return worker ?? null;
  return new Promise((resolve) => {
    const timer = setTimeout(resolve, WORKER_WAIT_MS, null);
    worker.addEventListener('statechange', () => {
      if (worker.state !== 'activated') return;
      clearTimeout(timer);
      resolve(worker);
    });
  });
}
