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
