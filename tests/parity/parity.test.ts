/**
 * The parity suite: every scenario under `scenarios/` run against the server
 * under test (`lib/server.ts` says which), each on a server and a state
 * directory of its own.
 *
 * A step holds when the server's answer is the one recorded for it
 * (`lib/match.ts`); the first step of a scenario that does not hold fails it
 * with every difference and the server's log, and the steps after it, which
 * build on it, are not run. `record.ts` writes the recordings.
 * @module
 */

import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { after, before, test } from 'node:test';

import { differences } from './lib/match.ts';
import { Origin } from './lib/origin.ts';
import { HERE, readScenario, World } from './lib/scenario.ts';

/** Servers running at once: each is a process of its own, idle between requests. */
const CONCURRENCY = 6;

const scenarios = fs.readdirSync(path.join(HERE, 'scenarios')).filter((name) => name.endsWith('.json')).sort();
const only = process.env.SEALSKIN_PARITY_ONLY;
const selected = only ? scenarios.filter((name) => name.includes(only)) : scenarios;
let origin: Origin;

before(async () => {
  origin = await Origin.start(path.join(HERE, 'fixtures/origin'));
});

after(async () => {
  await origin.stop();
});

await test('scenarios', { concurrency: CONCURRENCY }, async (suite) => {
  await Promise.all(selected.map((name) => suite.test(name, async (t) => {
    const scenario = readScenario(path.join(HERE, 'scenarios', name));
    const world = await World.start(scenario, { origin: origin.url, ui: path.join(HERE, 'fixtures/ui') });
    let broken = false;
    try {
      for (const step of scenario.steps) {
        await t.test(step.name, { skip: broken ? 'an earlier step did not hold' : false }, async () => {
          broken = true;
          assert.ok('expect' in step, 'the step has no recording: run record.ts');
          const expected = world.expand(step.expect);
          const observed = await world.run(step);
          const found = differences(expected, observed);
          assert.equal(found.length, 0, `${found.join('\n')}\n--- server log ---\n${world.server.log().slice(-3000)}`);
          world.keep(step);
          broken = false;
        });
      }
    } finally {
      await world.stop();
    }
  })));
});
