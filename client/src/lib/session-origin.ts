/**
 * The names sessions open on apart from the web app: `*.<domain>`, where the
 * star is the session's id, or one host name every session shares. The
 * shells' background probes for the one this browser reaches, and the web
 * app's launching page does when no shell hands it the answer.
 * @module
 */
import { stringOr, type Fields } from './narrow.ts';
import { randomUuid } from './uuid.ts';

// A name that does not resolve or whose certificate is refused fails fast; this bounds one that hangs.
const PROBE_TIMEOUT_MS = 2500;

/** The names a server's status says sessions open on, or none where it leaves them to the probe. */
export function namedBy(status: Fields): string {
  const domain = stringOr(status.session_domain);
  return stringOr(status.session_host) || (domain ? `*.${domain}` : '');
}

/** The host name of one session, or of `<session id>` spelled out for a reader. */
export function sessionHost(names: string, sessionId: string): string {
  return names.startsWith('*.') ? `${sessionId}${names.slice(1)}` : names;
}

async function reaches(names: string, port: string | number): Promise<boolean> {
  try {
    const res = await fetch(`https://${sessionHost(names, randomUuid())}:${port}/sealskin-origin`, {
      cache: 'no-store', credentials: 'omit', signal: AbortSignal.timeout(PROBE_TIMEOUT_MS),
    });
    return res.ok && (await res.text()) === 'sealskin';
  } catch (e) {
    return false;
  }
}

/** Whether a host can have names under it, as an IP address has none. */
export const hasNamesUnder = (host: string): boolean => host !== '' && !host.includes(':') && !/^[\d.]+$/.test(host);

/**
 * Whether this client's sessions would open on names no browser reaches: at a
 * server connected to by IP address, which has no names under it and gives none.
 * A key file's sessions open on the server's own address.
 * @param host The server's host name or address.
 * @param status The server's answer to `/api/admin/status`.
 * @returns True when a launched session could not be opened here.
 */
export const sessionsOutOfReach = (host: string, status: Fields): boolean => Boolean(status.session_isolation)
  && status.via !== 'key' && !namedBy(status) && !hasNamesUnder(host);

/**
 * Probe the candidate names at once and take the first, in order, that
 * answers: those the server names, those under its own name, then those under
 * its parent's, where a wildcard certificate covers the server's siblings.
 * Each takes a name that resolves, a certificate the browser trusts, and the
 * proxy answering there; an IP address has no names under it. One name the
 * sessions share is the only candidate, as the server refuses them elsewhere.
 * @param host The server's host name.
 * @param port The session port.
 * @param given The names the server gives (`namedBy`), tried first.
 * @returns The names, or null when none answers.
 */
export async function reachableSessionOrigin(host: string, port: string | number, given = ''): Promise<string | null> {
  if (given && !given.startsWith('*.')) return (await reaches(given, port)) ? given : null;
  const named = hasNamesUnder(host);
  const labels = named ? host.split('.') : [];
  const under = named ? (labels.length > 2 ? [host, labels.slice(1).join('.')] : [host]) : [];
  const candidates = [...new Set([given, ...under.map((name) => `*.${name}`)].filter(Boolean))];
  const probes = candidates.map((names) => reaches(names, port));
  for (const [i, probe] of probes.entries()) if (await probe) return candidates[i];
  return null;
}

/**
 * The names a launch opens its session on: those that answer
 * (`reachableSessionOrigin`), else those the server gives, taken as they
 * are. A reverse proxy that signs users in turns the probe away, which
 * carries no credentials, and lets the session's own navigation through.
 * @param host The server's host name.
 * @param port The session port.
 * @param given The names the server gives.
 * @returns The names, or null when none answers and the server gives none.
 */
export async function probeSessionOrigin(host: string, port: string | number, given = ''): Promise<string | null> {
  return (await reachableSessionOrigin(host, port, given)) || given || null;
}
