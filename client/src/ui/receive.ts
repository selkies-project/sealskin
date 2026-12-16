/**
 * Receives the file the pick bookmarklet fetched in the page it ran on, and
 * hands it to the web app as a share. This page is served without the app's
 * opener policy so that page can post to it; the app page it then loads cuts
 * the link. The fragment holds the app address to fall back to when the
 * opener is gone or cannot fetch the file, and `?from=` the origin of the page
 * that opened this one, which the file has to come from; a bookmarklet saved
 * before it named one is taken from its opener alone.
 * @module
 */
import { storePendingFile, storeShared } from '../lib/context-store.ts';
import { loadTranslator } from '../lib/i18n.ts';
import { fields, isRecord } from '../lib/narrow.ts';

const from = new URLSearchParams(location.search).get('from');
/** Whether a value is a window to post to, as the one that opened this page is. */
function takesMessages(value: unknown): value is { postMessage(message: unknown, targetOrigin: string): void } {
  return isRecord(value) && typeof value.postMessage === 'function';
}

addEventListener('message', async (event: MessageEvent<unknown>) => {
  if (event.source !== opener || (from !== null && event.origin !== from)) return;
  const { file } = fields(event.data);
  if (!(file instanceof File)) return;
  await storePendingFile(file);
  await storeShared({ action: 'file', filename: file.name, hasFile: true });
  location.replace('./?shared');
});

const fallback = new URL(decodeURIComponent(location.hash.slice(1)) || './', location.href);
// The DOM typings leave the opener untyped.
const opened: unknown = opener;
if (!opened) {
  if (fallback.origin === location.origin) location.replace(location.origin + fallback.pathname + fallback.search + fallback.hash);
  else location.replace('./');
} else if (takesMessages(opened)) opened.postMessage('sealskin-receive', '*');
void loadTranslator(navigator.language).then((t) => { document.body.textContent = t('web.receiving'); });
