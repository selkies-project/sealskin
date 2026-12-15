/**
 * The E2EE handshake's tests (client/test/e2ee.test.ts) on real browsers BrowserStack runs: each case opens a page
 * from a secure origin, runs the bundled tests in it against the browser's own WebCrypto, and reads the report back.
 *
 *   BROWSERSTACK_USERNAME=... BROWSERSTACK_ACCESS_KEY=... node test/browserstack/run.ts
 *
 * BROWSERSTACK_CASES names a subset ("edge-windows,safari-macos"), BROWSERSTACK_OUT where the report goes
 * (browserstack-out), BROWSERSTACK_BUILD the build the sessions are grouped under. The ML-KEM-768 cases skip in a
 * browser whose WebCrypto has none, which the report says: the client uses the browser's own ML-KEM and carries none,
 * so this run is how a browser gaining it shows up, in the stable channel, the beta, or behind a preference.
 * @module
 */

import { appendFileSync, mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { setTimeout as pause } from 'node:timers/promises';

import { remote } from 'webdriverio';

import { fields, listOf, recordsOf, stringOr, type Fields } from '../../src/lib/narrow.ts';
import { bundleTests } from './bundle.ts';
import { ORIGIN, POLL, SECURE, inject } from './page.ts';

const PLATFORMS: Record<string, WebdriverIO.Capabilities> = {
  'edge-windows': { browserName: 'MicrosoftEdge', browserVersion: 'latest', 'bstack:options': { os: 'Windows', osVersion: '11' } },
  'firefox-windows': { browserName: 'Firefox', browserVersion: 'latest', 'bstack:options': { os: 'Windows', osVersion: '11' } },
  // Firefox's own ML-KEM, which its preference turns on, and its beta: the native implementation tried before it is the default
  'firefox-windows-mlkem': {
    browserName: 'Firefox',
    browserVersion: 'latest',
    'moz:firefoxOptions': { prefs: { 'dom.webcrypto.encapsulation.enabled': true } },
    'bstack:options': { os: 'Windows', osVersion: '11' },
  },
  'firefox-windows-beta': { browserName: 'Firefox', browserVersion: 'latest-beta', 'bstack:options': { os: 'Windows', osVersion: '11' } },
  'safari-macos': { browserName: 'safari', 'bstack:options': { os: 'OS X', osVersion: 'Golden Gate' } },
  'chrome-android': { browserName: 'chrome', 'bstack:options': { deviceName: 'Google Pixel 11', osVersion: '17.0', realMobile: true } },
};

const RUN_MS = 90_000;

// The platforms whose WebCrypto has ML-KEM-768 as of the last look: a run that finds it where it was not, or not where it
// was, says so in the log and the summary (it does not fail: the tests that run then decide)
const HAS_ML_KEM = new Set(['edge-windows', 'firefox-windows-mlkem']);

const user = process.env.BROWSERSTACK_USERNAME;
const key = process.env.BROWSERSTACK_ACCESS_KEY;
if (!user || !key) throw new Error('BROWSERSTACK_USERNAME and BROWSERSTACK_ACCESS_KEY are needed');
const out = process.env.BROWSERSTACK_OUT ?? 'browserstack-out';
const build = process.env.BROWSERSTACK_BUILD ?? `sealskin E2EE ${process.env.GITHUB_RUN_ID ?? new Date().toISOString()}`;
const names = (process.env.BROWSERSTACK_CASES ?? Object.keys(PLATFORMS).join(',')).split(',').filter(Boolean);
for (const name of names) if (!PLATFORMS[name]) throw new Error(`No platform ${name}: ${Object.keys(PLATFORMS).join(', ')}`);

/** How a case ended: the tests' results as the page reported them, and what went wrong where something did. */
interface Outcome {
  platform: string;
  ok: boolean;
  results: Fields[];
  runtime: string;
  note: string;
  mlKem?: boolean;
}

/**
 * Open a session on a platform.
 * @param name The platform, a key of `PLATFORMS`.
 * @returns The session's browser.
 * @throws Error Where the second attempt fails too.
 */
async function open(name: string): Promise<WebdriverIO.Browser> {
  const capabilities = {
    ...PLATFORMS[name],
    'bstack:options': { ...PLATFORMS[name]['bstack:options'], projectName: 'sealskin', buildName: build, sessionName: `E2EE ${name}`, idleTimeout: 120 },
  };
  // A session can wait for a free parallel slot, or fail once while BrowserStack starts the machine
  for (let attempt = 1; ; attempt++) {
    try {
      return await remote({ protocol: 'https', hostname: 'hub-cloud.browserstack.com', port: 443, path: '/wd/hub', user, key, capabilities, logLevel: 'warn', connectionRetryTimeout: 300_000 });
    } catch (error) {
      if (attempt === 2) throw error;
      await pause(15_000);
    }
  }
}

/**
 * Run the tests on a platform.
 * @param name The platform, a key of `PLATFORMS`.
 * @param bundle The tests, bundled for a page.
 * @returns How the case ended; a failure is its note, never a rejection.
 */
async function runCase(name: string, bundle: string): Promise<Outcome> {
  const outcome: Outcome = { platform: name, ok: false, results: [], runtime: '', note: '' };
  let browser: WebdriverIO.Browser | undefined;
  try {
    browser = await open(name);
    await browser.url(ORIGIN);
    const context = fields(JSON.parse(String(await browser.execute(SECURE))));
    if (!context.secure || context.subtle !== 'object') throw new Error(`The page is no secure context with WebCrypto: ${JSON.stringify(context)}`);
    await browser.execute(inject(bundle));
    const deadline = Date.now() + RUN_MS;
    let report: Fields | null = null;
    while (Date.now() < deadline) {
      const raw = await browser.execute(POLL);
      report = raw ? fields(JSON.parse(String(raw))) : null;
      if (report?.done) break;
      await pause(500);
    }
    if (!report?.done) throw new Error(`The tests did not finish in ${RUN_MS / 1000} s (${listOf(report?.results).length} reported)`);
    outcome.results = recordsOf(report.results);
    outcome.runtime = stringOr(report.runtime) ?? '';
    outcome.mlKem = typeof report.mlKem === 'boolean' ? report.mlKem : undefined;
    const failed = outcome.results.filter((result) => result.status === 'fail');
    const passed = outcome.results.filter((result) => result.status === 'pass');
    if (passed.length === 0) throw new Error('No test ran');
    outcome.ok = failed.length === 0;
    if (failed.length > 0) outcome.note = `${failed.length} failed`;
  } catch (error) {
    outcome.note = String(error).split('\n')[0].slice(0, 300);
  } finally {
    if (browser) {
      const status = { status: outcome.ok ? 'passed' : 'failed', reason: outcome.ok ? 'every E2EE test held' : outcome.note.slice(0, 250) };
      await browser.execute(`browserstack_executor: ${JSON.stringify({ action: 'setSessionStatus', arguments: status })}`).catch(() => undefined);
      await browser.deleteSession().catch(() => undefined);
    }
  }
  return outcome;
}

const bundle = await bundleTests();
mkdirSync(out, { recursive: true });
const outcomes: Outcome[] = [];
for (const name of names) {
  const outcome = await runCase(name, bundle);
  outcomes.push(outcome);
  const count = (status: string) => outcome.results.filter((result) => result.status === status).length;
  console.log(`${outcome.ok ? 'ok  ' : 'FAIL'} ${name.padEnd(16)} pass ${count('pass')} fail ${count('fail')} skip ${count('skip')} ML-KEM ${outcome.mlKem ?? '-'} ${outcome.note}`);
  console.log(`     ${outcome.runtime}`);
  for (const result of outcome.results) {
    if (result.status === 'fail') console.log(`     FAIL ${result.name}: ${result.reason}`);
    if (result.status === 'skip') console.log(`     skip ${result.name}: ${result.reason}`);
  }
  writeFileSync(join(out, 'report.json'), JSON.stringify(outcomes, null, 2));
  if (outcome.mlKem !== undefined && outcome.mlKem !== HAS_ML_KEM.has(name)) {
    console.log(outcome.mlKem
      ? `::notice title=ML-KEM-768 in WebCrypto::${name} has ML-KEM-768 now (${outcome.runtime}); its ML-KEM cases ran`
      : `::warning title=ML-KEM-768 in WebCrypto::${name} no longer has ML-KEM-768 (${outcome.runtime})`);
  }
}

// What a browser is, from its user agent: the token that names it
const browserOf = (runtime: string) => /Edg\/[\d.]+/.exec(runtime)?.[0] ?? /(?:Firefox|Version|Chrome)\/[\d.]+/.exec(runtime)?.[0] ?? runtime.slice(0, 40);
const summary = process.env.GITHUB_STEP_SUMMARY;
if (summary) {
  const rows = outcomes.map((outcome) => {
    const count = (status: string) => outcome.results.filter((result) => result.status === status).length;
    return `| ${outcome.ok ? 'ok' : 'FAIL'} | ${outcome.platform} | ${browserOf(outcome.runtime)} | ${count('pass')} | ${count('fail')} | ${count('skip')} | ${outcome.mlKem ?? '-'} |`;
  });
  appendFileSync(summary, ['## E2EE tests in real browsers', '', '| | Platform | Browser | Pass | Fail | Skip | ML-KEM-768 |', '| --- | --- | --- | ---: | ---: | ---: | --- |', ...rows, ''].join('\n'));
}
if (outcomes.some((outcome) => !outcome.ok)) process.exit(1);
