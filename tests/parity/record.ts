/**
 * Record the scenarios: `node tests/parity/record.ts [name ...]` runs each
 * scenario under `scenarios/` (or the files named, with or without `.json`)
 * twice, each time on a server of its own, and writes what the server
 * answered into the file as every step's `expect` (`lib/match.ts` says how
 * two runs become one recording). The server recorded from is the server of
 * this tree, built as `parity.test.ts` builds it.
 * @module
 */

import fs from 'node:fs';
import path from 'node:path';

import { isRecord } from '../../client/src/lib/narrow.ts';
import { matcherOf, merge } from './lib/match.ts';
import { Origin } from './lib/origin.ts';
import { HERE, readScenario, World, type Scenario } from './lib/scenario.ts';
import { buildServer } from './lib/server.ts';

/** What no recording may hold: a private key, an application key, or a signed token. */
const SECRET = /-----BEGIN [A-Z ]*PRIVATE KEY-----|ssk_[0-9a-f]{8,}_[A-Za-z0-9_-]{16,}|eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}/;

/** One run of a scenario: what every step observed, written as a recording would hold it. */
async function observe(scenario: Scenario, origin: Origin): Promise<unknown[]> {
  const world = await World.start(scenario, { origin: origin.url, ui: path.join(HERE, 'fixtures/ui') });
  try {
    const observed: unknown[] = [];
    for (const step of scenario.steps) {
      try {
        if (step.settleMs) await new Promise((resolve) => setTimeout(resolve, step.settleMs));
        const observation = await world.run(step, true);
        observed.push(world.collapse(observation));
        world.keep(step);
      } catch (error) {
        throw new Error(`step '${step.name}': ${String(error)}\n--- server log ---\n${world.server.log().slice(-3000)}`, { cause: error });
      }
    }
    return observed;
  } finally {
    await world.stop();
  }
}

/** A time both runs happened to agree on, which a later run will not: a number or a date within a year of now. */
function dated(value: unknown): unknown {
  if (matcherOf(value) !== undefined) return value;
  if (typeof value === 'number' && value > 1e9 && Math.abs((value > 1e11 ? value / 1000 : value) - Date.now() / 1000) < 366 * 86400) return '<<time>>';
  if (typeof value === 'string' && /^\d{4}-\d{2}-\d{2}([T ]\d{2}:\d{2}(:\d{2})?(\.\d+)?(Z|[+-]\d{2}:?\d{2})?)?$/.test(value) && Math.abs(Date.parse(value) - Date.now()) < 366 * 86400_000) {
    return value.length > 10 ? '<<iso-time>>' : '<<string>>';
  }
  if (Array.isArray(value)) return value.map(dated);
  if (isRecord(value)) return Object.fromEntries(Object.entries(value).map(([name, item]) => [name, dated(item)]));
  return value;
}

/**
 * A recording with its keys in the order the last one held them. Where a
 * server lists an object's keys in an order of the moment, recording again
 * then changes only what the server changed.
 */
function inOrderOf(last: unknown, next: unknown): unknown {
  if (Array.isArray(next)) return next.map((item: unknown, index) => inOrderOf(Array.isArray(last) ? last[index] : undefined, item));
  if (!isRecord(next)) return next;
  const held = isRecord(last) && !Array.isArray(last) ? last : {};
  const names = [...Object.keys(held).filter((name) => name in next), ...Object.keys(next).filter((name) => !(name in held))];
  return Object.fromEntries(names.map((name) => [name, inOrderOf(held[name], next[name])]));
}

/** Record one scenario file from two runs of it; false where they make no recording. */
async function record(name: string, origin: Origin): Promise<boolean> {
  const file = path.join(HERE, 'scenarios', name);
  const scenario = readScenario(file);
  try {
    const first = await observe(scenario, origin);
    const second = await observe(scenario, origin);
    scenario.steps.forEach((step, index) => {
      try {
        step.expect = inOrderOf(step.expect, dated(merge(first[index], second[index])));
      } catch (error) {
        throw new Error(`step '${step.name}': ${String(error)}`, { cause: error });
      }
      const secret = SECRET.exec(JSON.stringify(step.expect));
      if (secret) throw new Error(`step '${step.name}' would record a secret (${secret[0].slice(0, 24)}...): mask it`);
    });
    fs.writeFileSync(file, `${JSON.stringify(scenario, null, 2)}\n`);
    console.log(`recorded ${name}: ${scenario.steps.length} step(s)`);
    return true;
  } catch (error) {
    console.error(`${name}: ${String(error)}`);
    return false;
  }
}

/** Servers running at once, as in the suite. */
const CONCURRENCY = 6;

// A file is named whole: a recording is rewritten, and a part of a name would take its neighbors with it.
const names = process.argv.slice(2).map((name) => (name.endsWith('.json') ? name : `${name}.json`));
const files = fs.readdirSync(path.join(HERE, 'scenarios')).filter((name) => name.endsWith('.json') && (names.length === 0 || names.includes(name))).sort();
const unknown = names.filter((name) => !files.includes(name));
if (unknown.length) throw new Error(`No scenario named ${unknown.join(', ')}`);
buildServer();
const origin = await Origin.start(path.join(HERE, 'fixtures/origin'));
let failed = 0;
try {
  const waiting = [...files];
  await Promise.all(Array.from({ length: CONCURRENCY }, async () => {
    for (let name = waiting.shift(); name !== undefined; name = waiting.shift()) {
      if (!await record(name, origin)) failed += 1;
    }
  }));
} finally {
  await origin.stop();
}
process.exitCode = failed ? 1 : 0;
