/**
 * The addresses the shells open tabs at, built from values a served page hands
 * them over the bridge. The web app's `openTab` keeps to the same rules: a
 * session opens under the session origin, any other address only over HTTP(S).
 * @module
 */

const SESSION_ID = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i;

/**
 * The address of a session's tab: `sessionUrl` under `https://<server>:<port>`,
 * or under the session's own origin `https://<session id>.<suffix>:<port>`
 * where `suffix` is given.
 * @param server The server's address the shell was connected to.
 * @param port The session port.
 * @param sessionId The session's id, a UUID.
 * @param sessionUrl The session's path on that origin, from its root.
 * @param suffix The name under which this browser reaches a session's own origin.
 * @returns The address, normalized.
 * @throws Error Where no server or port is configured, for an id that is no
 *   session's, or for a path that leaves the origin.
 */
export function sessionAddress(server: unknown, port: unknown, sessionId: unknown, sessionUrl: unknown, suffix: unknown): string {
  if (!port || (!suffix && !server)) throw new Error('No session address is configured.');
  if (suffix && !SESSION_ID.test(String(sessionId))) throw new Error('Not a session id.');
  const origin = new URL(suffix ? `https://${String(sessionId)}.${String(suffix)}:${String(port)}` : `https://${String(server)}:${String(port)}`).origin;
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
