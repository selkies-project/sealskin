/**
 * The parity suite: every scenario under `scenarios/` run against the server
 * under test (`lib/server.ts` says which), each on a server and a state
 * directory of its own, and the count of how far the run drove the routes
 * (`lib/routes.ts`).
 *
 * A step holds when the server's answer is the one recorded for it
 * (`lib/match.ts`); the first step of a scenario that does not hold fails it
 * with every difference and the server's log, and the steps after it, which
 * build on it, are not run. A server that implements part of the contract
 * runs the scenarios and steps it declares alone (`declared` in
 * `lib/server.ts`), the rest skipped, and fails on any of those that differs.
 * `record.ts` writes the recordings.
 * @module
 */

import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { after, before, test } from 'node:test';

import { differences } from './lib/match.ts';
import { Origin } from './lib/origin.ts';
import { coverage, nameOf, reached, readRefusals, readRoutes, REFUSALS_FILE, ROUTES_FILE } from './lib/routes.ts';
import { HERE, readScenario, World, type Driven } from './lib/scenario.ts';
import { buildRust, declared, RUST } from './lib/server.ts';

/** Servers running at once: each is a process of its own, idle between requests. */
const CONCURRENCY = 6;

const scenarios = fs.readdirSync(path.join(HERE, 'scenarios')).filter((name) => name.endsWith('.json')).sort();
const only = process.env.SEALSKIN_PARITY_ONLY;
const steps = declared(scenarios);
const selected = scenarios.filter((name) => steps.has(name) && (!only || name.includes(only)));
if (RUST) buildRust();
const driven: Driven[] = [];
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
    const implemented = steps.get(name) ?? 0;
    let broken = false;
    try {
      for (const [index, step] of scenario.steps.entries()) {
        const skip = index >= implemented ? 'the server under test does not declare this step' : broken ? 'an earlier step did not hold' : false;
        await t.test(step.name, { skip }, async () => {
          broken = true;
          assert.ok('expect' in step, 'the step has no recording: run record.ts');
          const expected = world.expand(step.expect);
          const deadline = Date.now() + (step.settleMs ?? 0);
          let found = differences(expected, await world.run(step));
          while (found.length > 0 && Date.now() < deadline) {
            await new Promise((resolve) => setTimeout(resolve, 100));
            found = differences(expected, await world.run(step));
          }
          assert.equal(found.length, 0, `${found.join('\n')}\n--- server log ---\n${world.server.log().slice(-3000)}`);
          world.keep(step);
          broken = false;
        });
      }
    } finally {
      driven.push(...world.driven);
      await world.stop();
    }
  })));
});

await test('every route is driven, and answers or says why it only refuses', { skip: only || RUST ? 'a part of the scenarios ran' : false }, () => {
  const routes = readRoutes(ROUTES_FILE);
  const refusals = readRefusals(REFUSALS_FILE);
  const reach = reached(routes, driven);
  console.log(coverage(routes, reach));
  const names = routes.map(nameOf);
  assert.deepEqual(names.filter((name) => !reach.driven.has(name)), [], 'routes no scenario drives');
  assert.deepEqual(names.filter((name) => !reach.answered.has(name) && !refusals.has(name)), [], 'routes the scenarios only see refused, which refusals.json does not name');
  assert.deepEqual([...refusals.keys()].filter((name) => reach.answered.has(name)), [], 'routes refusals.json names that a scenario gets an answer from');
  assert.deepEqual([...refusals.keys()].filter((name) => !names.includes(name)), [], 'routes refusals.json names that the server does not have');
});
