/**
 * `node:test` for a page: the tests register as the module under test loads
 * and `runAll` runs them in order, as Node does, reporting each into a report.
 * @module
 */

/** A test's body. */
type Body = () => unknown;

/** What a test is given beside its body: whether it is skipped, and why. */
interface Options {
  skip?: boolean | string;
}

/** A test's outcome as the page reports it. */
export interface Result {
  name: string;
  status: 'pass' | 'fail' | 'skip';
  ms: number;
  reason?: string;
}

/** What the page reports to the driver: each test's outcome, and whether the run is over. */
export interface Report {
  done: boolean;
  results: Result[];
}

const registered: { name: string; skip: boolean | string; fn: Body | undefined }[] = [];

/**
 * Register a test, as `node:test`'s `test` does.
 * @param name Its name.
 * @param options Whether it is skipped, or its body where none is given.
 * @param fn Its body.
 */
export function test(name: string, options?: Options | Body, fn?: Body): void {
  if (typeof options === 'function') {
    registered.push({ name, skip: false, fn: options });
    return;
  }
  registered.push({ name, skip: options?.skip ?? false, fn });
}

/**
 * Run every registered test.
 * @param report Where each outcome is pushed onto `results`, and `done` set at the end.
 */
export async function runAll(report: Report): Promise<void> {
  for (const { name, skip, fn } of registered) {
    if (skip) {
      report.results.push({ name, status: 'skip', ms: 0, reason: typeof skip === 'string' ? skip : '' });
      continue;
    }
    const began = performance.now();
    try {
      if (!fn) throw new TypeError('The test has no body');
      await fn();
      report.results.push({ name, status: 'pass', ms: Math.round(performance.now() - began) });
    } catch (error) {
      const reason = error instanceof Error ? `${error.name}: ${error.message}` : String(error);
      report.results.push({ name, status: 'fail', ms: Math.round(performance.now() - began), reason: reason.slice(0, 600) });
    }
  }
  report.done = true;
}
