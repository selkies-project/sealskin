/**
 * Installs the `chrome.*` polyfill for the web app before `background.js`
 * runs (app.js imports this module first). The hooks are late-bound: app.js
 * fills them in once the host exists.
 *
 * A session of a key-file user that the browser cannot open on its own origin
 * is served from this one, and its pages can edit this origin's storage, so a
 * stored configuration never decides where to connect: reads name this origin
 * as the server.
 * @module
 */
import { installPolyfill } from '../shell/polyfill.ts';
import { isRecord } from '../lib/narrow.ts';

const SESSION_ID = /[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}/i;

export const hooks: {
  openPopup: () => void;
  /** The one name the server's sessions share, or empty where it gives none. */
  sessionHost: string;
} = {
  openPopup: () => {},
  sessionHost: '',
};

const sessionTabs = new Map<string, Window>();
let reserved: Window | null = null;
/** Set in the tab's session storage while this tab shows a session in the web app's place (see `app.js`). */
export const LEFT_FOR_SESSION = 'sealskin-left-for-session';

/**
 * Take a blank tab while the click that launches a session still allows one,
 * or close it when the launch fails.
 * @param reserve Take the tab, or false to give it back.
 */
export function reserveTab(reserve: boolean): void {
  if (reserve) {
    if (!reserved || reserved.closed) reserved = window.open();
    if (reserved) reserved.opener = null;
  } else if (reserved) {
    reserved.close();
    reserved = null;
  }
}

// Tabs showing the launching page, by launch id, until their session is known.
const launchTabs = new Map<unknown, Window>();

/** Let go of the tabs the user closed: the handle of a tab keeps its last page in memory. */
function dropClosed<K>(tabs: Map<K, Window>): void {
  for (const [id, tab] of tabs) if (tab.closed) tabs.delete(id);
}

/**
 * Open the launching page in a tab while the click that launches a session
 * still allows one. The page takes itself to the session.
 * @param id The launch id.
 * @param url The launching page's address.
 * @returns False when the browser blocked the tab.
 */
export function openLaunchTab(id: unknown, url: string): boolean {
  dropClosed(launchTabs);
  dropClosed(sessionTabs);
  const tab = window.open(url);
  if (!tab) return false;
  tab.opener = null;
  launchTabs.set(id, tab);
  return true;
}

/**
 * Keep a launch's tab as its session's, to focus and close it later.
 * @param id The launch id.
 * @param sessionId The session the launch ended in.
 * @returns False when the launch has no open tab.
 */
export function adoptLaunchTab(id: unknown, sessionId: unknown): boolean {
  const tab = launchTabs.get(id);
  launchTabs.delete(id);
  if (!tab || tab.closed) return false;
  sessionTabs.set(String(sessionId), tab);
  return true;
}

/**
 * Close the tab of a session that ends. The background knows no tab a launch
 * took itself to its session in. A browser closes it on this origin alone: on
 * the session's own, a tab without an opener is out of this page's reach.
 * @param sessionId The session.
 */
export function closeSessionTab(sessionId: unknown): void {
  sessionTabs.get(String(sessionId))?.close();
  sessionTabs.delete(String(sessionId));
}

/**
 * Open a session: bring forward the tab showing it, fill the tab taken for
 * it at the click, or else take the browser there in this tab, in the web
 * app's place.
 *
 * This page opens every session tab itself and keeps its handle: looking a
 * tab up by name would make this page its opener, and session content may
 * come from this origin. A session is on this origin or, over HTTPS, on its
 * own, whose name starts with the session's id, or on the one sessions share.
 * Session tabs keep no `opener`. Any other web address opens detached, and an
 * address of another scheme not at all.
 * @param url The address to open.
 */
function openTab(url: string): void {
  const target = new URL(url, location.href);
  const id = (target.pathname.match(SESSION_ID) || [])[0];
  const apart = target.protocol === 'https:' && (target.hostname.startsWith(`${id}.`) || target.hostname === hooks.sessionHost);
  const session = id && (target.origin === location.origin || apart) && id;
  if (!session) {
    if (target.protocol === 'https:' || target.protocol === 'http:') window.open(target.href, '_blank', 'noopener');
    return;
  }
  let tab: Window | null | undefined = sessionTabs.get(session);
  if (!tab || tab.closed) {
    tab = reserved && !reserved.closed ? reserved : null;
    reserved = null;
    if (!tab) {
      try { sessionStorage.setItem(LEFT_FOR_SESSION, '1'); } catch (e) { /* no storage */ }
      location.assign(target.href);
      return;
    }
    tab.opener = null;
    tab.location.replace(target.href);
    sessionTabs.set(session, tab);
  }
  tab.focus();
}

installPolyfill({
  openExternal: async (url) => openTab(url),
  closeExternal: (url) => {
    const session = new URL(url, location.href).pathname.match(SESSION_ID);
    if (session) closeSessionTab(session[0]);
  },
  openPopup: () => hooks.openPopup(),
});

const { get } = chrome.storage.local;
chrome.storage.local.get = async (keys, cb) => {
  const result = await get(keys);
  if (isRecord(result.sealskinConfig)) {
    const port = location.port || '443';
    Object.assign(result.sealskinConfig, { serverIp: location.hostname, apiPort: port, sessionPort: port });
  }
  if (cb) cb(result);
  return result;
};
