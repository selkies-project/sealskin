/**
 * The addresses the shells open tabs at, built from values a served page hands
 * them over the bridge. The web app's `openTab` keeps to the same rules: a
 * session opens under the session origin, any other address only over HTTP(S).
 * @module
 */

import { sessionHost } from './session-origin.ts';

const SESSION_ID = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i;

/**
 * The address of a session's tab: `sessionUrl` under `https://<server>:<port>`,
 * or on the name sessions open on apart from the web app where `names` is
 * given: `*.<domain>`, the star being the session's id, or one they share.
 * @param server The server's address the shell was connected to.
 * @param port The session port.
 * @param sessionId The session's id, a UUID.
 * @param sessionUrl The session's path on that origin, from its root.
 * @param names The names under which this browser reaches the sessions (`probeSessionOrigin`).
 * @returns The address, normalized.
 * @throws Error Where no server or port is configured, for an id that is no
 *   session's, or for a path that leaves the origin.
 */
export function sessionAddress(server: unknown, port: unknown, sessionId: unknown, sessionUrl: unknown, names: unknown): string {
  if (!port || (!names && !server)) throw new Error('No session address is configured.');
  if (names && !SESSION_ID.test(String(sessionId))) throw new Error('Not a session id.');
  const origin = new URL(names ? `https://${sessionHost(String(names), String(sessionId))}:${String(port)}` : `https://${String(server)}:${String(port)}`).origin;
  const path = String(sessionUrl);
  const target = path.startsWith('/') ? new URL(origin + path) : null;
  if (!target || target.origin !== origin) throw new Error('A session opens under its own origin only.');
  return target.href;
}

/**
 * A web address to open in a tab of its own.
 * @param url The absolute address.
 * @returns The address, normalized.
 * @throws Error For an address that is not HTTP(S).
 */
export function webAddress(url: unknown): string {
  const target = new URL(String(url));
  if (target.protocol !== 'https:' && target.protocol !== 'http:') throw new Error('Only web addresses open in a tab.');
  return target.href;
}
