// `node:test` for a page: the tests register as the module under test loads and `runAll` runs them in order,
// as Node does, reporting each into `report`.

const registered = [];

export function test(name, options, fn) {
  if (typeof options === 'function') {
    fn = options;
    options = {};
  }
  registered.push({ name, skip: options?.skip ?? false, fn });
}

/** Run every registered test, pushing {name, status, ms, reason?} onto `report.results` and setting `report.done`. */
export async function runAll(report) {
  for (const { name, skip, fn } of registered) {
    if (skip) {
      report.results.push({ name, status: 'skip', ms: 0, reason: typeof skip === 'string' ? skip : '' });
      continue;
    }
    const began = performance.now();
    try {
      await fn();
      report.results.push({ name, status: 'pass', ms: Math.round(performance.now() - began) });
    } catch (error) {
      const reason = error instanceof Error ? `${error.name}: ${error.message}` : String(error);
      report.results.push({ name, status: 'fail', ms: Math.round(performance.now() - began), reason: reason.slice(0, 600) });
    }
  }
  report.done = true;
}
