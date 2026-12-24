/**
 * A scenario: an ordered list of steps against one server of its own, each a
 * request and the answer recorded for it.
 *
 * The files under `scenarios/` are plain JSON, so whatever runs them, this
 * runner or another, reads the same contract. A step names who speaks
 * (`as`), what is done (`request`, or `ws` for a WebSocket, `handshake` for a
 * key-file client's handshake, `file` for a file of the state directory,
 * `restart` for the server ending and starting on the same state), what to keep of the answer for later steps (`capture`), which
 * parts of it no server repeats in a way two runs show (`mask`), and what was
 * recorded (`expect`).
 *
 * Who speaks:
 *
 * - `anon`, the default: a bare request to the API port.
 * - `admin`: the built-in administrator's key-file client, sealed.
 * - `key:<name>`: the key-file client of a user a step made, whose whole answer (`"capture": {"<name>": ""}`) holds the key.
 * - `proxy` or `proxy:<jar>`: through the proxy's place, as its forward-auth or a client that is no browser.
 * - `web` or `web:<jar>`: a browser page of the web app through the proxy, with the jar's cookies.
 * - `companion`: a companion app through the proxy's `/companion/` lane.
 * - `peer`: another node's call, through the proxy's peer listener.
 *
 * `${name}` in a request stands for a captured value or one the run knows:
 * `origin` (the fixture listener), `state`, `api_port`, `session_port`,
 * `peer_port`, `root_key`, `proxy_secret`, `version`, `admin` (the built-in
 * administrator's name), and `fixture:<path>` and `fixture64:<path>` for a
 * fixture's text and base64.
 * @module
 */

import { createHash } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

import { fields, isRecord } from '../../../client/src/lib/narrow.ts';
import { jsonOf, Proxy, Sealed, send, socket, type Answer, type Headers } from './client.ts';
import { at, masked } from './match.ts';
import { REPO, Server, type KeyFile, type ServerOptions } from './server.ts';

/** The directory of this harness. */
export const HERE = path.resolve(import.meta.dirname, '..');

/** The version of this tree, which the server under test answers as its own. */
const VERSION = fs.readFileSync(path.join(REPO, 'VERSION'), 'utf8').trim();

/** The answer headers that are part of the contract, recorded where an answer carries them. */
const RECORDED_HEADERS = [
  'content-type', 'location', 'cache-control', 'content-security-policy', 'cross-origin-opener-policy', 'content-disposition',
  'www-authenticate', 'allow', 'accept-ranges', 'content-range', 'retry-after', 'referrer-policy', 'x-content-type-options',
  'x-upstream-host', 'x-upstream-auth', 'x-upstream-peer', 'x-web-root', 'set-cookie',
];

/**
 * What an answer says of the machine the server runs on, by field name, and
 * the matcher it is recorded as: no two machines agree on these, and a
 * server has no setting that pins them (its GPUs it has: `server.ts` has the
 * node offer none).
 */
const HOST_FIELDS: Readonly<Record<string, string>> = {
  cpu_model: '<<string>>',
  disk_total: '<<number>>',
  disk_used: '<<number>>',
};

/** An answer's document with the machine's own facts replaced by their matchers. */
function withoutHost(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(withoutHost);
  if (!isRecord(value)) return value;
  return Object.fromEntries(Object.entries(value).map(([name, item]) => [name, name in HOST_FIELDS ? HOST_FIELDS[name] : withoutHost(item)]));
}

/** A step's request. */
export interface StepRequest {
  method: string;
  path: string;
  headers?: Headers;
  /** A JSON document: sealed for a key-file client, sent as JSON otherwise. */
  body?: unknown;
  /** A body sent as it is, under the `Content-Type` the headers give. */
  text?: string;
}

/** A step's WebSocket. */
export interface StepSocket {
  path: string;
  headers?: Headers;
  send?: unknown[];
  take?: number;
  quietMs?: number;
}

/** One step of a scenario. */
export interface Step {
  name: string;
  as?: string;
  request?: StepRequest;
  ws?: StepSocket;
  /** A handshake of the key-file client that speaks, anew: `{version: 1}`, or `{kem: true}` or `{kem: false}` for version 2. */
  handshake?: { version?: number; kem?: boolean };
  /** A file of the state directory, read as text. */
  file?: string;
  restart?: boolean;
  /** Values kept for later steps, each by the JSON pointer of the answer's document it is read at, `header:<name>` for a header of the answer, or `header:<name>?<parameter>` for a query parameter of the address a header holds. */
  capture?: Record<string, string>;
  /** Matcher kinds by JSON pointer of the answer's document. */
  mask?: Record<string, string>;
  /** For a step that reads what background work leaves: how long it may be sent again until its answer holds, and how long the recording waits before it is sent. */
  settleMs?: number;
  expect?: unknown;
}

/** A scenario file. */
export interface Scenario {
  title: string;
  /** Files put into the state directory before the server starts: a fixture's path by the place it takes. */
  seed?: Record<string, string>;
  /** Settings the server starts with, by the name of their variable. */
  settings?: Record<string, string>;
  steps: Step[];
}

/**
 * Read a scenario file.
 * @param file Its path.
 * @returns The scenario.
 * @throws Error For a file that is no scenario.
 */
export function readScenario(file: string): Scenario {
  const parsed: unknown = JSON.parse(fs.readFileSync(file, 'utf8'));
  if (!isScenario(parsed)) throw new Error(`${file} is not a scenario: it needs a title and steps, each with a name.`);
  return parsed;
}

function isScenario(value: unknown): value is Scenario {
  return isRecord(value) && typeof value.title === 'string' && Array.isArray(value.steps)
    && value.steps.every((step: unknown) => isRecord(step) && typeof step.name === 'string');
}

/** What a step saw of the server, in the form it is recorded and compared in. */
export type Observation = Record<string, unknown>;

/** A request a scenario sent and the status it was answered with, for the count of routes driven. */
export interface Driven {
  method: string;
  path: string;
  /** The answer's status; 101 for a WebSocket the server took. */
  status: number;
}

/** One server and everything a scenario's steps share while they run against it. */
export class World {
  readonly server: Server;
  /** Every request sent so far. */
  readonly driven: Driven[] = [];
  private readonly _origin: string;
  private readonly _variables = new Map<string, unknown>();
  private readonly _sealed = new Map<string, Sealed>();
  private readonly _proxies = new Map<string, Proxy>();
  private _document: unknown;
  private _headers: Answer['headers'] = {};

  private constructor(server: Server, origin: string) {
    this.server = server;
    this._origin = origin;
  }

  /**
   * Start a server for a scenario.
   * @param scenario The scenario, for what it seeds.
   * @param options The run's origin and UI.
   * @returns The world, its server answering.
   */
  static async start(scenario: Scenario, options: ServerOptions): Promise<World> {
    const server = await Server.start({
      ...options,
      settings: scenario.settings,
      seed: (state) => {
        for (const [place, fixture] of Object.entries(scenario.seed ?? {})) {
          fs.mkdirSync(path.dirname(path.join(state, place)), { recursive: true });
          fs.copyFileSync(path.join(HERE, 'fixtures', fixture), path.join(state, place));
        }
      },
    });
    return new World(server, options.origin);
  }

  /** End the server. */
  async stop(): Promise<void> {
    await this.server.stop();
  }

  /** A value the run knows or a step captured, by name; undefined for a name nothing set. */
  private lookup(name: string): unknown {
    const [head, ...rest] = name.split('.');
    let value: unknown;
    if (head.startsWith('fixture:')) return fs.readFileSync(path.join(HERE, 'fixtures', name.slice(8)), 'utf8');
    if (head.startsWith('fixture64:')) return fs.readFileSync(path.join(HERE, 'fixtures', name.slice(10))).toString('base64');
    if (this._variables.has(head)) value = this._variables.get(head);
    else value = this.known()[head];
    for (const field of rest) value = fields(value)[field];
    return value;
  }

  /** What the run itself knows, by name. */
  private known(): Record<string, unknown> {
    return {
      origin: this._origin,
      state: this.server.state,
      api_port: this.server.ports.api,
      session_port: this.server.ports.session,
      peer_port: this.server.ports.peer,
      root_key: this.server.rootKey(),
      proxy_secret: this.server.proxySecret(),
      admin: this.server.adminKeyFile().username,
      version: VERSION,
    };
  }

  /** A value of a scenario with every `${name}` put back; a string that is one `${name}` alone takes the value as it is. */
  expand(value: unknown): unknown {
    if (typeof value === 'string') {
      const whole = /^\$\{([^}]+)\}$/.exec(value);
      if (whole) {
        const found = this.lookup(whole[1]);
        return found === undefined ? value : found;
      }
      return value.replace(/\$\{([^}]+)\}/g, (match, name: string) => {
        const found = this.lookup(name);
        return typeof found === 'string' || typeof found === 'number' ? String(found) : match;
      });
    }
    if (Array.isArray(value)) return value.map((item) => this.expand(item));
    if (isRecord(value)) return Object.fromEntries(Object.entries(value).map(([name, item]) => [String(this.expand(name)), this.expand(item)]));
    return value;
  }

  /** An answer's value with what the run knows and earlier steps captured written as `${name}`, for a recording. */
  collapse(value: unknown): unknown {
    // The longest first, so a value that holds another is named whole.
    const texts: [string, string][] = [];
    const numbers = new Map<number, string>();
    for (const [name, known] of [...Object.entries(this.known()), ...this._variables]) {
      if (typeof known === 'string' && known.length >= 6 && name !== 'admin') texts.push([known, name]);
      else if (typeof known === 'number' && name.endsWith('_port')) numbers.set(known, name);
    }
    texts.sort((a, b) => b[0].length - a[0].length);
    const ports = new RegExp(`\\b(${[...numbers.keys()].join('|')})\\b`, 'g');
    const rewrite = (item: unknown): unknown => {
      if (item === VERSION) return '${version}';
      if (typeof item === 'string') {
        const named = texts.reduce((text, [known, name]) => text.replaceAll(known, `\${${name}}`), item);
        return named.replace(ports, (port) => `\${${numbers.get(Number(port))}}`);
      }
      if (typeof item === 'number') return numbers.has(item) ? `\${${numbers.get(item)}}` : item;
      if (Array.isArray(item)) return item.map(rewrite);
      if (isRecord(item)) return Object.fromEntries(Object.entries(item).map(([name, inner]) => [String(rewrite(name)), rewrite(inner)]));
      return item;
    };
    return rewrite(value);
  }

  private async sealedFor(who: string): Promise<Sealed> {
    let session = this._sealed.get(who);
    if (!session) {
      session = await Sealed.open(this.server.api, this.keyFileFor(who));
      this._sealed.set(who, session);
    }
    return session;
  }

  private keyFileFor(who: string): KeyFile {
    return who === 'admin' ? this.server.adminKeyFile() : this.keyFileOf(who.slice(4));
  }

  /** The key file of a user a step made: the server's whole answer to making one, captured, which names the user and holds the key. */
  private keyFileOf(name: string): KeyFile {
    const captured = fields(this.lookup(name));
    const admin = this.server.adminKeyFile();
    return {
      username: String(fields(captured.user).username),
      privateKey: String(captured.private_key),
      serverPublicKey: admin.serverPublicKey,
      e2ee: admin.e2ee,
    };
  }

  private proxyFor(jar: string): Proxy {
    let proxy = this._proxies.get(jar);
    if (!proxy) {
      proxy = new Proxy(this.server.api, () => this.server.proxySecret());
      this._proxies.set(jar, proxy);
    }
    return proxy;
  }

  /**
   * Run a step and say what the server did. What the step captures is kept
   * by `keep`, once the caller has read the step's expectation with the
   * values of the steps before it.
   * @param step The step.
   * @param recording Write the answer as a recording holds it: the step's masks, the machine's own facts, and
   *     a validation's wording replaced by their matchers. A run that checks an answer takes it as it came,
   *     and the recording's matchers check it.
   * @returns What was observed.
   */
  async run(step: Step, recording = false): Promise<Observation> {
    let observation: Observation;
    let document: unknown;
    if (step.restart) {
      await this.server.restart();
      this._sealed.clear();
      observation = { restarted: true };
    } else if (step.handshake) {
      const who = step.as ?? 'admin';
      this._sealed.delete(who);
      const session = await Sealed.open(this.server.api, this.keyFileFor(who), step.handshake);
      this._sealed.set(who, session);
      this.driven.push({ method: 'POST', path: '/api/handshake/initiate', status: 200 }, { method: 'POST', path: '/api/handshake/exchange', status: 200 });
      observation = { version: session.agreed.version, kem: session.agreed.kem };
    } else if (step.file !== undefined) {
      const text = this.server.read(String(this.expand(step.file)));
      observation = text === undefined ? { missing: true } : { text };
      document = text;
    } else if (step.ws) {
      ({ observation, document } = await this.socket(step.as ?? 'anon', step.ws));
    } else if (step.request) {
      ({ observation, document } = await this.request(step.as ?? 'anon', step.request, recording));
    } else {
      throw new Error(`Step '${step.name}' has nothing to do: it needs a request, ws, file, or restart.`);
    }
    if (recording && step.mask && 'body' in observation) observation.body = masked(observation.body, step.mask);
    else if (recording && step.mask && 'messages' in observation) observation.messages = masked(observation.messages, step.mask);
    else if (recording && step.mask?.[''] && 'text' in observation) observation.text = `<<${step.mask['']}>>`;
    this._document = document;
    return observation;
  }

  /** Keep what a step captures of the answer it just had. */
  keep(step: Step): void {
    for (const [name, pointer] of Object.entries(step.capture ?? {})) {
      if (!pointer.startsWith('header:')) {
        this._variables.set(name, at(this._document, pointer));
        continue;
      }
      const [header, parameter] = pointer.slice(7).split('?');
      const value = this._headers[header];
      this._variables.set(name, parameter === undefined || typeof value !== 'string' ? value : new URL(value, 'http://answer.invalid').searchParams.get(parameter) ?? undefined);
    }
  }

  private async request(who: string, request: StepRequest, recording: boolean): Promise<{ observation: Observation; document: unknown }> {
    const method = request.method;
    const target = String(this.expand(request.path));
    const headers: Headers = {};
    for (const [name, value] of Object.entries(request.headers ?? {})) headers[name] = String(this.expand(value));
    const body = request.body === undefined ? undefined : this.expand(request.body);
    const text = request.text === undefined ? undefined : String(this.expand(request.text));

    let answer: Answer;
    let document: unknown;
    let sealedAnswer: boolean | undefined;
    const [kind, name = ''] = who.split(':');
    if (kind === 'admin' || kind === 'key') {
      const session = await this.sealedFor(who);
      ({ answer, document } = await session.call(method, target, body, headers, text));
      const raw = jsonOf(answer);
      sealedAnswer = isRecord(raw) && typeof raw.ciphertext === 'string';
    } else {
      const plain = text ?? (body === undefined ? undefined : JSON.stringify(body));
      const typed: Headers = body === undefined ? headers : { 'Content-Type': 'application/json', ...headers };
      if (kind === 'anon') {
        answer = await send(this.server.api, method, target, typed, plain);
      } else {
        const lane: Headers = kind === 'web' ? { 'Sec-Fetch-Site': 'same-origin' }
          : kind === 'companion' ? { 'X-SealSkin-Lane': 'companion' }
            : kind === 'peer' ? { 'X-SealSkin-Listener': 'peer' }
              : {};
        if (!['web', 'companion', 'peer', 'proxy'].includes(kind)) throw new Error(`Nobody speaks as '${who}'.`);
        answer = await this.proxyFor(name || kind).pass(method, target, { ...lane, ...typed }, plain);
      }
      document = jsonOf(answer);
    }
    this._headers = answer.headers;
    this.driven.push({ method, path: target.split('?')[0], status: answer.status });
    return { observation: this.observe(answer, document, sealedAnswer, recording), document };
  }

  private async socket(who: string, plan: StepSocket): Promise<{ observation: Observation; document: unknown }> {
    const target = String(this.expand(plan.path));
    const headers: Headers = {};
    for (const [name, value] of Object.entries(plan.headers ?? {})) headers[name] = String(this.expand(value));
    const [kind, name = ''] = who.split(':');
    const marks = kind === 'anon' ? {} : this.proxyFor(name || kind).marks();
    const run = await socket(this.server.api, target, { ...marks, ...headers }, {
      send: (plan.send ?? []).map((message) => (typeof message === 'string' ? message : JSON.stringify(this.expand(message)))),
      take: plan.take,
      quietMs: plan.quietMs,
    });
    this.driven.push({ method: 'WS', path: target.split('?')[0], status: run.status });
    const messages = run.messages.map((message) => {
      if (typeof message !== 'string') return message;
      try {
        const parsed: unknown = JSON.parse(message);
        return parsed;
      } catch {
        return message;
      }
    });
    return { observation: { status: run.status, messages, close: run.close }, document: messages };
  }

  /** An answer in the form it is recorded in: its status, the headers that are contract, and its body by kind. */
  private observe(answer: Answer, document: unknown, sealedAnswer: boolean | undefined, recording: boolean): Observation {
    const observation: Observation = { status: answer.status };
    if (sealedAnswer !== undefined) observation.sealed = sealedAnswer;
    const headers: Record<string, unknown> = {};
    for (const name of RECORDED_HEADERS) {
      const value = answer.headers[name];
      if (value === undefined) continue;
      if (name === 'set-cookie') headers[name] = [value].flat().map(cookieShape);
      else headers[name] = name === 'location' && typeof value === 'string' ? addressShape(value) : value;
    }
    // A sealed answer's own type is the envelope's; what it holds is JSON by construction.
    if (sealedAnswer) delete headers['content-type'];
    if (Object.keys(headers).length) observation.headers = headers;
    const media = String(answer.headers['content-type'] ?? '').split(';')[0].trim().toLowerCase();
    if (answer.body.length === 0) return observation;
    if (document !== undefined && (sealedAnswer !== undefined || media === 'application/json' || media.endsWith('+json'))) {
      if (!recording) observation.body = document;
      else observation.body = answer.status === 422 && frameworkWording(fields(document).detail) ? { ...fields(document), detail: '<<validation>>' } : withoutHost(document);
    } else if (media.startsWith('text/') || media.endsWith('xml') || media === 'application/javascript') {
      observation.text = answer.body.toString('utf8');
    } else {
      observation.bytes = { type: media, length: answer.body.length, sha256: createHash('sha256').update(answer.body).digest('hex') };
    }
    return observation;
  }
}

/**
 * Whether the `detail` of a 422 is the validation library's own account of a
 * body it refused, a list of findings or the sentence that counts them, which
 * no other server words alike; a refusal the server wrote itself is recorded
 * as it is.
 */
function frameworkWording(detail: unknown): boolean {
  return Array.isArray(detail) || (typeof detail === 'string' && /^\d+ validation errors? for /.test(detail));
}

/**
 * Where a redirect sends the browser, its query as an object of its own, so
 * that a parameter no run repeats (a state, a challenge, a token) is recorded
 * as its matcher and the ones beside it as they are.
 */
function addressShape(location: string): unknown {
  const mark = location.indexOf('?');
  if (mark < 0) return location;
  const query: Record<string, string | string[]> = {};
  for (const [name, value] of new URLSearchParams(location.slice(mark + 1).split('#')[0])) {
    const held = query[name];
    query[name] = held === undefined ? value : [held, value].flat();
  }
  const hash = location.includes('#', mark) ? { fragment: location.slice(location.indexOf('#', mark) + 1) } : {};
  return { to: location.slice(0, mark), query, ...hash };
}

/** A `Set-Cookie` value with what no run repeats taken out: the cookie's value and the date it ends. */
function cookieShape(cookie: string): string {
  const [pair, ...attributes] = cookie.split(';');
  const name = pair.slice(0, pair.indexOf('='));
  const value = pair.slice(pair.indexOf('=') + 1);
  const kept = attributes.map((attribute) => attribute.trim()).filter((attribute) => !/^expires=/i.test(attribute));
  return [`${name}=${value === '' || value === '""' ? '' : '<<value>>'}`, ...kept].join('; ');
}
