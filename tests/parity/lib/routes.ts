/**
 * The server's routes, and how far a run drove each.
 *
 * `routes.json` lists every route in the order the server matches them, by
 * method and path template, with the router that holds it. A request a
 * scenario sent counts for the first route its path fits, as the server
 * itself would take it. A route is driven when a scenario reaches it, and
 * answered when one of those requests gets an answer that is no refusal (a
 * status under 400, or a WebSocket taken). `refusals.json` names the routes
 * a server can only refuse here, each with what it would take to have more
 * of it (a container engine, a second node, an identity provider), so what
 * the recordings do not hold is written down as data: the run fails on a
 * route no scenario drives, on one that is only refused and not named
 * there, and on one named there that a scenario gets an answer from.
 * @module
 */

import fs from 'node:fs';
import path from 'node:path';

import { fields, isRecord } from '../../../client/src/lib/narrow.ts';
import type { Driven } from './scenario.ts';

/** One route of the server. */
export interface Route {
  /** The HTTP method, or `WS` for a WebSocket. */
  method: string;
  /** The path template, parameters in braces. */
  path: string;
  /** The router of the Python server that held it, as the list was made. */
  router: string;
}

/** A route's name in reports and in `undriven.json`. */
export const nameOf = (route: Route): string => `${route.method} ${route.path}`;

/** What a path template takes, as a pattern: a segment per parameter, the rest of the path for one typed `path`. */
function pattern(template: string): RegExp {
  const source = template.replace(/[.*+?^$()|[\]\\]/g, '\\$&').replace(/\{[^}:]+(:[a-z]+)?\}/g, (_match, kind?: string) => {
    if (kind === ':path') return '.+';
    if (kind === ':uuid') return '[0-9a-fA-F]{8}-?[0-9a-fA-F]{4}-?[0-9a-fA-F]{4}-?[0-9a-fA-F]{4}-?[0-9a-fA-F]{12}';
    return '[^/]+';
  });
  return new RegExp(`^${source}$`);
}

/**
 * Read the routes.
 * @param file The path of `routes.json`.
 * @returns The routes, in the server's order.
 */
export function readRoutes(file: string): Route[] {
  const parsed: unknown = JSON.parse(fs.readFileSync(file, 'utf8'));
  return (Array.isArray(parsed) ? parsed : []).filter(isRecord).map((route) => ({ method: String(route.method), path: String(route.path), router: String(route.router) }));
}

/**
 * Read the routes a server can only refuse here, and why.
 * @param file The path of `refusals.json`.
 * @returns The reason by route name.
 * @throws Error On a route whose reason the file does not give.
 */
export function readRefusals(file: string): Map<string, string> {
  const parsed = fields(JSON.parse(fs.readFileSync(file, 'utf8')));
  const reasons = fields(parsed.reasons);
  return new Map(Object.entries(fields(parsed.routes)).map(([route, reason]) => {
    const text = typeof reason === 'string' ? reasons[reason] : undefined;
    if (typeof text !== 'string') throw new Error(`${file}: ${route} names no reason of the file's`);
    return [route, text];
  }));
}

/** The routes a run's requests reached, and those of them it got an answer from that is no refusal. */
export interface Reach {
  driven: Set<string>;
  answered: Set<string>;
}

/**
 * How far a run's requests drove the routes.
 * @param routes The server's routes.
 * @param sent The requests sent, with the status each was answered with.
 * @returns The names of the routes driven, and of those answered.
 */
export function reached(routes: Route[], sent: Driven[]): Reach {
  const patterns = routes.map((route) => ({ route, test: pattern(route.path) }));
  const reach: Reach = { driven: new Set(), answered: new Set() };
  for (const request of sent) {
    const hit = patterns.find(({ route, test }) => route.method === request.method && test.test(request.path));
    if (!hit) continue;
    reach.driven.add(nameOf(hit.route));
    if (request.status < 400) reach.answered.add(nameOf(hit.route));
  }
  return reach;
}

/**
 * A table of how many routes of each router a run drove, and how many it got an answer from.
 * @param routes The server's routes.
 * @param reach How far the run drove them.
 * @returns A line per router and a total.
 */
export function coverage(routes: Route[], reach: Reach): string {
  const routers = new Map<string, { all: number; driven: number; answered: number }>();
  for (const route of routes) {
    const count = routers.get(route.router) ?? { all: 0, driven: 0, answered: 0 };
    count.all += 1;
    if (reach.driven.has(nameOf(route))) count.driven += 1;
    if (reach.answered.has(nameOf(route))) count.answered += 1;
    routers.set(route.router, count);
  }
  const line = (name: string, all: number, driven: number, answered: number): string => `${name.padEnd(24)} ${String(all).padStart(6)} ${String(driven).padStart(6)} ${String(answered).padStart(8)}`;
  const lines = [...routers].sort(([a], [b]) => a.localeCompare(b)).map(([router, count]) => line(router, count.all, count.driven, count.answered));
  return [`${'router'.padEnd(24)} routes driven answered`, ...lines, line('total', routes.length, reach.driven.size, reach.answered.size)].join('\n');
}

/** Where the route files of this harness are. */
export const ROUTES_FILE = path.resolve(import.meta.dirname, '../routes.json');
export const REFUSALS_FILE = path.resolve(import.meta.dirname, '../refusals.json');
