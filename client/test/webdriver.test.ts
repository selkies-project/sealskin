/**
 * The WebDriver client the real browsers are driven with
 * (`browserstack/webdriver.ts`), against a server that records what it is sent.
 * @module
 */
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { test, type TestContext } from 'node:test';

import { connect } from './browserstack/webdriver.ts';

/** What the server answers: a status and a body, or nothing, the connection dropped. */
type Answer = [status: number, body: string] | 'dropped';

const OPENED: Answer = [200, JSON.stringify({ value: { sessionId: 'a/b', capabilities: {} } })];
const DONE: Answer = [200, '{"value":null}'];

/**
 * A WebDriver server that gives the answers it is handed, in order.
 * @param context The test, which the server ends with.
 * @param answers The answers.
 * @returns Its address, with a user and a password, and the requests it got.
 */
async function serverOf(context: TestContext, answers: Answer[]): Promise<{ hub: string; asked: string[] }> {
  const asked: string[] = [];
  const server = createServer((request, response) => {
    let body = '';
    request.setEncoding('utf8');
    request.on('data', (chunk: string) => (body += chunk));
    request.on('end', () => {
      asked.push(`${request.method} ${request.url} ${request.headers.authorization} ${body}`);
      const answer = answers.shift() ?? DONE;
      if (answer === 'dropped') request.socket.destroy();
      else response.writeHead(answer[0]).end(answer[1]);
    });
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  context.after(() => server.close());
  const address = server.address();
  assert(address !== null && typeof address === 'object');
  return { hub: `http://some%40one:k%3Aey@127.0.0.1:${address.port}/wd/hub`, asked };
}

void test('a session is opened, driven and ended with the commands of WebDriver', async (context) => {
  const { hub, asked } = await serverOf(context, [OPENED, DONE, [200, '{"value":"{\\"done\\":true}"}']]);
  const browser = await connect(hub, { browserName: 'Firefox' });
  await browser.url('https://example.com/');
  assert.equal(await browser.execute('return 1;'), '{"done":true}');
  await browser.close();
  const signed = `Basic ${Buffer.from('some@one:k:ey').toString('base64')}`;
  assert.deepEqual(asked, [
    `POST /wd/hub/session ${signed} {"capabilities":{"alwaysMatch":{"browserName":"Firefox"}}}`,
    `POST /wd/hub/session/a%2Fb/url ${signed} {"url":"https://example.com/"}`,
    `POST /wd/hub/session/a%2Fb/execute/sync ${signed} {"script":"return 1;","args":[]}`,
    `DELETE /wd/hub/session/a%2Fb ${signed} `,
  ]);
});

void test('an error a browser answers with is thrown as it says it, and a page that is no answer is shown', async (context) => {
  const { hub } = await serverOf(context, [
    [500, '{"value":{"error":"session not created","message":"no machine is free"}}'],
    [502, '<h1>Bad gateway</h1>'],
    [200, '{"value":{}}'],
  ]);
  await assert.rejects(connect(hub, {}), /^Error: session not created: no machine is free$/);
  await assert.rejects(connect(hub, {}), /^Error: POST \/session answered 502: <h1>Bad gateway<\/h1>$/);
  await assert.rejects(connect(hub, {}), /without an id/);
});

void test('a command no answer came to is sent again, and the opening of a session is not', async (context) => {
  const { hub, asked } = await serverOf(context, ['dropped', OPENED, 'dropped', [200, '{"value":7}']]);
  await assert.rejects(connect(hub, {}), (error: Error) => {
    assert.match(error.message, /^No answer to POST \/session: /);
    assert(!error.message.includes('k:ey') && !error.message.includes('k%3Aey'), 'the key stays out of the log');
    return true;
  });
  assert.equal(asked.length, 1);
  const browser = await connect(hub, {});
  assert.equal(await browser.execute('return 7;'), 7);
  assert.equal(asked.length, 4);
});
