/**
 * A browser over WebDriver (https://www.w3.org/TR/webdriver2/), as far as the
 * driver needs one: a session, a page, a script and its answer. Node's own
 * `fetch` carries it.
 * @module
 */
import { setTimeout as pause } from 'node:timers/promises';

import { fields, stringOr } from '../../src/lib/narrow.ts';

/** What a session is asked to be: WebDriver's capabilities and a vendor's own. */
export type Capabilities = Record<string, unknown>;

/** A browser with a session open. */
export interface Browser {
  /** Load an address and wait for the page. */
  url(address: string): Promise<void>;
  /** Run a script's text as a function's body on the page, and take what it returns. */
  execute(script: string): Promise<unknown>;
  /** End the session. */
  close(): Promise<void>;
}

// A session waits for its machine, and a page for its network
const ANSWER_MS = 300_000;
const ATTEMPTS = 3;
const AGAIN_MS = 2_000;

/**
 * Open a session.
 * @param hub The WebDriver server's address; a user and a password in it sign the requests.
 * @param capabilities What the browser has to be.
 * @returns The browser.
 * @throws Error Where the server refuses or does not answer.
 */
export async function connect(hub: string, capabilities: Capabilities): Promise<Browser> {
  const base = new URL(hub);
  const headers: Record<string, string> = { 'content-type': 'application/json; charset=utf-8' };
  if (base.username) {
    headers.authorization = `Basic ${Buffer.from(`${decodeURIComponent(base.username)}:${decodeURIComponent(base.password)}`).toString('base64')}`;
    base.username = '';
    base.password = '';
  }
  const root = base.href.replace(/\/$/, '');

  /**
   * Send a command.
   * @param method The HTTP method.
   * @param path The command's path under the server's.
   * @param body Its parameters.
   * @param attempts How often it is sent where no answer comes.
   * @returns The answer's value.
   * @throws Error Where the server answers with an error, or never does.
   */
  const command = async (method: string, path: string, body?: unknown, attempts = ATTEMPTS): Promise<unknown> => {
    for (let attempt = 1; ; attempt++) {
      let response: Response;
      let text: string;
      try {
        response = await fetch(root + path, {
          method,
          headers,
          body: body === undefined ? undefined : JSON.stringify(body),
          signal: AbortSignal.timeout(ANSWER_MS),
        });
        text = await response.text();
      } catch (error) {
        if (attempt >= attempts) throw new Error(`No answer to ${method} ${path}: ${String(error)}`, { cause: error });
        await pause(AGAIN_MS);
        continue;
      }
      let value: unknown;
      try {
        value = fields(JSON.parse(text)).value;
      } catch {
        // A proxy's page in place of an answer
        throw new Error(`${method} ${path} answered ${response.status}: ${text.slice(0, 200)}`);
      }
      if (response.ok) return value;
      const { error, message } = fields(value);
      throw new Error(`${stringOr(error) ?? response.status}: ${stringOr(message) ?? text.slice(0, 200)}`);
    }
  };

  // Sent once: an answer that got lost would leave a second session running
  const id = stringOr(fields(await command('POST', '/session', { capabilities: { alwaysMatch: capabilities } }, 1)).sessionId);
  if (!id) throw new Error('The server opened a session without an id');
  const session = `/session/${encodeURIComponent(id)}`;
  return {
    url: async (address) => {
      await command('POST', `${session}/url`, { url: address });
    },
    execute: (script) => command('POST', `${session}/execute/sync`, { script, args: [] }),
    close: async () => {
      await command('DELETE', session);
    },
  };
}
