// The E2EE handshake's tests (client/test/e2ee.test.mjs) on real browsers BrowserStack runs: each case opens a page
// from a secure origin, runs the bundled tests in it against the browser's own WebCrypto, and reads the report back.
//
//   BROWSERSTACK_USERNAME=... BROWSERSTACK_ACCESS_KEY=... node test/browserstack/run.mjs
//
// BROWSERSTACK_CASES names a subset ("edge-windows,safari-macos"), BROWSERSTACK_OUT where the report goes
// (browserstack-out), BROWSERSTACK_BUILD the build the sessions are grouped under. The ML-KEM-768 cases skip in a
// browser whose WebCrypto has none, which the report says.

import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { setTimeout as pause } from 'node:timers/promises';

import { remote } from 'webdriverio';

import { bundleTests } from './bundle.mjs';
import { ORIGIN, POLL, SECURE, inject } from './page.mjs';

const PLATFORMS = {
  'edge-windows': { browserName: 'MicrosoftEdge', browserVersion: 'latest', 'bstack:options': { os: 'Windows', osVersion: '11' } },
  'firefox-windows': { browserName: 'Firefox', browserVersion: 'latest', 'bstack:options': { os: 'Windows', osVersion: '11' } },
  'safari-macos': { browserName: 'safari', 'bstack:options': { os: 'OS X', osVersion: 'Golden Gate' } },
  'chrome-android': { browserName: 'chrome', 'bstack:options': { deviceName: 'Google Pixel 11', osVersion: '17.0', realMobile: true } },
};

const RUN_MS = 90_000;

const user = process.env.BROWSERSTACK_USERNAME;
const key = process.env.BROWSERSTACK_ACCESS_KEY;
if (!user || !key) throw new Error('BROWSERSTACK_USERNAME and BROWSERSTACK_ACCESS_KEY are needed');
const out = process.env.BROWSERSTACK_OUT ?? 'browserstack-out';
const build = process.env.BROWSERSTACK_BUILD ?? `sealskin E2EE ${process.env.GITHUB_RUN_ID ?? new Date().toISOString()}`;
const names = (process.env.BROWSERSTACK_CASES ?? Object.keys(PLATFORMS).join(',')).split(',').filter(Boolean);
for (const name of names) if (!PLATFORMS[name]) throw new Error(`No platform ${name}: ${Object.keys(PLATFORMS).join(', ')}`);

async function open(name) {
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

async function runCase(name, bundle) {
  const outcome = { platform: name, ok: false, results: [], runtime: '', note: '' };
  let browser;
  try {
    browser = await open(name);
    await browser.url(ORIGIN);
    const context = JSON.parse(await browser.execute(SECURE));
    if (!context.secure || context.subtle !== 'object') throw new Error(`The page is no secure context with WebCrypto: ${JSON.stringify(context)}`);
    await browser.execute(inject(bundle));
    const deadline = Date.now() + RUN_MS;
    let report = null;
    while (Date.now() < deadline) {
      const raw = await browser.execute(POLL);
      report = raw ? JSON.parse(raw) : null;
      if (report?.done) break;
      await pause(500);
    }
    if (!report?.done) throw new Error(`The tests did not finish in ${RUN_MS / 1000} s (${report?.results.length ?? 0} reported)`);
    outcome.results = report.results;
    outcome.runtime = report.runtime;
    outcome.mlKem = report.mlKem;
    const failed = report.results.filter((result) => result.status === 'fail');
    const passed = report.results.filter((result) => result.status === 'pass');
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
const outcomes = [];
for (const name of names) {
  const outcome = await runCase(name, bundle);
  outcomes.push(outcome);
  const count = (status) => outcome.results.filter((result) => result.status === status).length;
  console.log(`${outcome.ok ? 'ok  ' : 'FAIL'} ${name.padEnd(16)} pass ${count('pass')} fail ${count('fail')} skip ${count('skip')} ML-KEM ${outcome.mlKem ?? '-'} ${outcome.note}`);
  console.log(`     ${outcome.runtime}`);
  for (const result of outcome.results) {
    if (result.status === 'fail') console.log(`     FAIL ${result.name}: ${result.reason}`);
    if (result.status === 'skip') console.log(`     skip ${result.name}: ${result.reason}`);
  }
  writeFileSync(join(out, 'report.json'), JSON.stringify(outcomes, null, 2));
}
if (outcomes.some((outcome) => !outcome.ok)) process.exit(1);
