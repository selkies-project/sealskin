/**
 * What a failed API call says: its status and the server's own sentence.
 * @module
 */

import { fields, isRecord } from './narrow.ts';

/**
 * Read the status and the `detail` out of a failed API call, which the
 * background reports as `HTTP error! status: <code> - <body>`.
 * @param error The error, or its message.
 * @returns The status and the detail; status 0 for a failure that carries no response.
 */
export function apiError(error: unknown): { status: number; detail: string } {
  const message = String((isRecord(error) && error.message) || error);
  const match = /HTTP error! status: (\d+) - ([\s\S]*)$/.exec(message);
  if (!match) return { status: 0, detail: message };
  let detail = match[2];
  try {
    const body = fields(JSON.parse(match[2]));
    if (typeof body.detail === 'string') detail = body.detail;
  } catch (e) { /* not JSON: keep the body */ }
  return { status: Number(match[1]), detail };
}

/** What a reverse proxy in front answers when it gave up on the server, which is no answer of the server's. */
export const GATEWAY_STATUSES = new Set([502, 503, 504]);

/** The pauses before a request is made again, as long as the shells wait for a lost network. */
const GATEWAY_RETRY_MS = [1000, 2000, 3000, 4000];

/**
 * Make a request, and make it again where a proxy in front found no server for a moment, as while it starts again.
 * @param request Makes it. The server may get it twice, as an answer can be lost on its way.
 * @param statuses The answers to make it again on.
 * @returns What it returns.
 * @throws What it threw last, or at once for any other failure.
 */
export async function pastGateway<T>(request: () => Promise<T>, statuses: ReadonlySet<number> = GATEWAY_STATUSES): Promise<T> {
  for (const pause of GATEWAY_RETRY_MS) {
    try {
      return await request();
    } catch (error) {
      if (!statuses.has(Number(fields(error).status) || apiError(error).status)) throw error;
      await new Promise((resolve) => { setTimeout(resolve, pause); });
    }
  }
  return request();
}
