/**
 * What the web app saves a file as it arrives with: the service worker that
 * answers a download's address, and the hidden frame that asks for it.
 * @module
 */

/** The pages the service worker answers for; the web app itself, at `/`, is none of them. */
const SCOPE = '/ui/';
const WORKER_WAIT_MS = 3000;

/** How long a frame stays after its stream has ended: a small file's ends before the browser has asked for the address. */
const LINGER_MS = 30_000;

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

/**
 * Start a download from a frame of its own: WebKit starts none from a link.
 * @param address What answers with the file.
 * @returns To call, however often, once the file's stream has ended: the frame goes a while after.
 */
export function downloadFrame(address: string): () => void {
  const frame = document.createElement('iframe');
  frame.hidden = true;
  frame.src = address;
  document.body.append(frame);
  return () => { setTimeout(() => frame.remove(), LINGER_MS); };
}
