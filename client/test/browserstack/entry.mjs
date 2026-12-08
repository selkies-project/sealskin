// What the page runs: the E2EE tests, then their report on `window.__e2ee` for the driver to poll.
import '../e2ee.test.mjs';
import { runAll } from './shims/node-test.mjs';

const report = { done: false, results: [], runtime: navigator.userAgent, mlKem: typeof crypto.subtle?.encapsulateBits === 'function' };
globalThis.__e2ee = report;
await runAll(report);
