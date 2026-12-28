/**
 * The answer to a launch request, whatever a reverse proxy in front made of it.
 *
 * A launch answers once its session runs, which a first image pull on a node
 * can take minutes for, longer than many proxies hold a request open. Such a
 * proxy answers 502, 503, or 504 while the server carries on, so that answer
 * is not the launch's: the request's `launch_id` is followed through
 * `/api/launch/progress` instead, to the session or to the server's own reason
 * for failing, which a launch the server refused itself (503, 504) also gives.
 * @module
 */

import { secureFetch } from './api.ts';
import { GATEWAY_STATUSES } from './api-error.ts';
import type { FetchOptions, RequestOptions } from './bridge.ts';
import { fields, isRecord, numberOr } from './narrow.ts';

/**
 * The limits too low for a desktop that the cluster gave a session, as a person reads them.
 * @param value The `low_limits` of a launch's answer or a listed session: Kubernetes quantities.
 * @returns For example `CPU 100m, RAM 1Gi`, or nothing where there are none.
 */
export function lowLimits(value: unknown): string {
  const { cpu, memory } = fields(value);
  return [cpu && `CPU ${String(cpu)}`, memory && `RAM ${String(memory)}`].filter(Boolean).join(', ');
}

/** What makes a launch's calls: `secureFetch`, but in a test. */
export type Fetcher = (url: string, options?: FetchOptions, opts?: RequestOptions) => Promise<unknown>;

/** The HTTP status a failed call carries, or undefined where it carries none. */
const statusOf = (error: unknown): number | undefined => (isRecord(error) ? numberOr(error.status) : undefined);

const POLL_MS = 1000;
/** How long a launch the server keeps no record of may stay unseen before the request counts as lost. */
const UNSEEN_MS = 20000;

const wait = (ms: number): Promise<void> => new Promise((resolve) => { setTimeout(resolve, ms); });

/** A launch request's body, as far as following it goes. */
export interface LaunchPayload {
  /** The id the server keeps the launch's progress under. */
  launch_id?: string;
  [field: string]: unknown;
}

/**
 * Post a launch that carries a `launch_id` and return the session it started.
 * @param endpoint The launch route.
 * @param payload The request body.
 * @param fetcher What makes the calls.
 * @returns The launch's answer: its `session_id`, `session_url`, `own_origin`, and any `low_limits`.
 * @throws Error The request's own error, or the reason the server's progress gives.
 */
export async function postLaunch(endpoint: string, payload: LaunchPayload, fetcher: Fetcher = secureFetch): Promise<unknown> {
  try {
    return await fetcher(endpoint, { method: 'POST', body: JSON.stringify(payload) }, { timeout: 0 });
  } catch (error) {
    if (!GATEWAY_STATUSES.has(statusOf(error) ?? Number.NaN) || !payload.launch_id) throw error;
    let seen = Date.now();
    for (;;) {
      let progress: unknown = null;
      try {
        progress = await fetcher(`/api/launch/progress/${encodeURIComponent(payload.launch_id)}`, { method: 'GET' });
      } catch (asking) {
        // A refusal of its own (a sign-in that ended) is the answer; the proxy or the network failing again is not.
        const status = statusOf(asking);
        if (status && status !== 404 && !GATEWAY_STATUSES.has(status)) throw asking;
        if (status === 404 && Date.now() - seen > UNSEEN_MS) throw error;
      }
      if (progress) {
        seen = Date.now();
        const reached = fields(progress);
        if (reached.stage === 'ready') return { session_id: reached.session_id, session_url: reached.session_url, own_origin: reached.own_origin, low_limits: reached.low_limits };
        if (reached.stage === 'failed') {
          const reason = reached.error || fields(error).message;
          throw Object.assign(new Error(reason === undefined ? undefined : String(reason)), { status: 500 });
        }
      }
      await wait(POLL_MS);
    }
  }
}
