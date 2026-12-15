/**
 * What the page runs: the E2EE tests, then their report on `window.__e2ee`
 * for the driver to poll.
 * @module
 */
import '../e2ee.test.ts';
import { runAll, type Report } from './shims/node-test.ts';

const report: Report & { runtime: string; mlKem: boolean } = { done: false, results: [], runtime: navigator.userAgent, mlKem: typeof crypto.subtle?.encapsulateBits === 'function' };
Object.assign(globalThis, { __e2ee: report });
await runAll(report);
