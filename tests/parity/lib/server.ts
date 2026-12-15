/**
 * The server under test, started as an operator starts it and reached over
 * its sockets alone.
 *
 * A server is one process given a state directory of its own through the
 * `SEALSKIN_*` settings, each path setting pointed where the container keeps
 * it (`/config/...`, `/storage/...`) under that directory, on free ports. Its
 * environment is built from nothing, so nothing of the machine reaches it: no
 * Kubernetes service account (the provider is Docker by name), no Docker (the
 * socket it is pointed at does not exist), and no address outside the run
 * (the one application store is the harness's own listener).
 *
 * The server starts its proxy as `caddy run`, from a Caddyfile it writes with
 * the secret its proxy marks every request with. The `caddy` on its `PATH` is
 * a stand-in that runs nothing and answers every other command with success,
 * so a server that asks its Caddy what it can do (load an ML-DSA key) is
 * told it can; and the harness stands where the proxy does: it reads the
 * secret from the Caddyfile and marks its own requests as the template's
 * `marks` do (`Proxy` in `client.ts`). What the template itself routes and
 * refuses is Caddy's to do and is not driven here.
 *
 * `SEALSKIN_TEST_SERVER` names the executable to start; without it the
 * Python server of this tree runs under `SEALSKIN_TEST_PYTHON`, else
 * `python3`. `SEALSKIN_PARITY_SERVER=rust` builds the Rust server of this
 * tree (`crates/sealskin`, Cargo's `iterate` profile, under
 * `CARGO_TARGET_DIR` where it is set) and starts that, held to the scenarios
 * it declares (`declared`). `SEALSKIN_PARITY_KEEP_STATE` leaves every state
 * directory, the server's log in it, where the run made it.
 * @module
 */

import { execFileSync, spawn, type ChildProcess } from 'node:child_process';
import { generateKeyPairSync } from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { fields, isRecord, numberOr, stringOr } from '../../../client/src/lib/narrow.ts';

/** The repository this harness runs from. */
export const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../..');

/** How long a server may take to answer its first request, and to end. */
const START_MS = 60_000;
const STOP_MS = 15_000;

/** Every path setting, where the container keeps it under `/`. */
const PATH_SETTINGS: Readonly<Record<string, string>> = {
  SERVER_PRIVATE_KEY_PATH: 'config/ssl/server_key.pem',
  PROXY_KEY_PATH: 'config/ssl/proxy_key.pem',
  PROXY_CERT_PATH: 'config/ssl/proxy_cert.pem',
  CADDYFILE_PATH: 'config/.config/sealskin/Caddyfile',
  INSTALLED_APPS_PATH: 'config/.config/sealskin/installed_apps.yml',
  APP_STORES_PATH: 'config/.config/sealskin/app_stores.yml',
  APP_TEMPLATES_PATH: 'config/.config/sealskin/app_templates',
  AUTOSTART_CACHE_PATH: 'config/.config/sealskin/autostart_cache',
  APP_STORE_CACHE_PATH: 'config/.config/sealskin/app_stores_cache',
  BROWSER_POLICIES_PATH: 'config/.config/sealskin/browser_policies.yml',
  COLLABORATION_PROFILES_PATH: 'config/.config/sealskin/collaboration_profiles.yml',
  PROOT_CATALOGS_PATH: 'config/.config/sealskin/proot_catalogs.yml',
  BAKERY_PATH: 'config/.config/sealskin/bakery',
  VPN_PROFILES_PATH: 'config/.config/sealskin/vpn_profiles.yml',
  KEYS_BASE_PATH: 'config/.config/sealskin/keys',
  GROUPS_BASE_PATH: 'config/.config/sealskin/groups',
  BRANDING_PATH: 'config/.config/sealskin/branding',
  DASHBOARDS_PATH: 'config/.config/sealskin/dashboards',
  WIDGET_SECRETS_PATH: 'config/.config/sealskin/widget_secrets',
  PUBLIC_SHARES_METADATA_PATH: 'config/.config/sealskin/public_shares.yml',
  SESSIONS_DB_PATH: 'config/.config/sealskin/sessions.yml',
  SSO_KEYS_PATH: 'config/.config/sealskin/sso_keys.yml',
  CLUSTER_PATH: 'config/.config/sealskin/cluster',
  NODE_STATE_PATH: 'config/.config/sealskin/node',
  REGISTRY_AUTH_PATH: 'config/.docker/config.json',
  NETRC_PATH: 'config/.netrc',
  CONTAINER_CONFIG_PATH: 'config',
  ROOT_KEY_PATH: 'config/root_key',
  STORAGE_PATH: 'storage',
  UPLOAD_DIR: 'storage/sealskin_uploads',
  PROOT_APPS_PATH: 'storage/sealskin_proot_apps',
  BROWSER_POLICY_FILES_PATH: 'storage/sealskin_browser_policies',
  APP_ICONS_PATH: 'storage/sealskin_app_icons',
  HOME_TEMPLATES_PATH: 'storage/sealskin_home_templates',
  PUBLIC_STORAGE_PATH: 'storage/sealskin_public',
  SHARED_FILES_PATH: 'storage/sealskin_shared_store',
  WEB_CLIENT_PATH: 'usr/share/selkies',
};

/** The `caddy` a server finds on its `PATH`: `run` waits for the server to end, and every other command succeeds. */
const CADDY_STAND_IN = `#!/bin/sh
case "$1" in
  run) while kill -0 "$PPID" 2>/dev/null; do sleep 1; done ;;
esac
exit 0
`;

/** The key file a server writes for its built-in administrator. */
export interface KeyFile {
  username: string;
  /** PKCS#8 PEM. */
  privateKey: string;
  /** The server's key, PEM, which the handshake's signature is checked with. */
  serverPublicKey: string;
  /** The handshake version the file asks for. */
  e2ee: number | undefined;
}

/** What a run gives every server it starts. */
export interface ServerOptions {
  /** Where the application store and everything else a server fetches is answered from: `http://127.0.0.1:<port>`. */
  origin: string;
  /** The built UI the server serves. */
  ui: string;
  /** Puts files into a new state directory before the server first starts on it. */
  seed?: (state: string) => void;
}

/** The ports this process has given its servers: one found free twice would start two servers on it. */
const given = new Set<number>();

/** A free TCP port on the loopback address that no server of this process was given. */
async function freePort(): Promise<number> {
  for (;;) {
    const port = await new Promise<number>((resolve, reject) => {
      const probe = net.createServer();
      probe.once('error', reject);
      probe.listen(0, '127.0.0.1', () => {
        const address = probe.address();
        const found = typeof address === 'object' && address ? address.port : 0;
        probe.close(() => { resolve(found); });
      });
    });
    if (given.has(port)) continue;
    given.add(port);
    return port;
  }
}

/** The first executable named `name` on this process's `PATH`. */
function onPath(name: string): string | undefined {
  for (const dir of (process.env.PATH ?? '').split(path.delimiter)) {
    const candidate = path.join(dir, name);
    try {
      fs.accessSync(candidate, fs.constants.X_OK);
      return candidate;
    } catch {}
  }
  return undefined;
}

/** Whether the run holds the Rust server of this tree to the scenarios it declares. */
export const RUST = process.env.SEALSKIN_PARITY_SERVER === 'rust';

/** Where Cargo builds the Rust server. */
const RUST_BINARY = path.join(process.env.CARGO_TARGET_DIR ?? path.join(REPO, 'target'), 'iterate', 'sealskin');

/** Build the Rust server, once per run; a build that fails fails the run with Cargo's account. */
export function buildRust(): void {
  execFileSync('cargo', ['build', '--locked', '--profile', 'iterate', '-p', 'sealskin'], { cwd: REPO, stdio: 'inherit' });
}

/**
 * What the server under test implements, by scenario file: how many of its
 * leading steps, `Infinity` for all. The Python server implements every step
 * of every scenario; the Rust server what `crates/sealskin/parity.json`
 * declares.
 * @param names The scenario files.
 * @returns The steps each runs, for the scenarios it runs.
 * @throws Error For a declaration that is not one, or that names a scenario there is not.
 */
export function declared(names: readonly string[]): Map<string, number> {
  if (!RUST) return new Map(names.map((name) => [name, Infinity]));
  const file: unknown = JSON.parse(fs.readFileSync(path.join(REPO, 'crates/sealskin/parity.json'), 'utf8'));
  const scenarios = isRecord(file) ? file.scenarios : undefined;
  if (!isRecord(scenarios)) throw new Error('crates/sealskin/parity.json names no scenarios.');
  const steps = new Map<string, number>();
  for (const [name, value] of Object.entries(scenarios)) {
    if (!names.includes(name)) throw new Error(`crates/sealskin/parity.json declares ${name}, which is no scenario.`);
    if (value === true) steps.set(name, Infinity);
    else if (typeof value === 'number' && Number.isInteger(value) && value > 0) steps.set(name, value);
    else throw new Error(`crates/sealskin/parity.json declares ${name} with ${JSON.stringify(value)}: true, or a count of leading steps.`);
  }
  return steps;
}

/** The command that starts the server under test, and the directory it runs in. */
function command(state: string): { argv: string[]; cwd: string } {
  const configured = process.env.SEALSKIN_TEST_SERVER ?? (RUST ? RUST_BINARY : undefined);
  if (configured) return { argv: [configured], cwd: state };
  const python = process.env.SEALSKIN_TEST_PYTHON ?? onPath('python3');
  if (!python) throw new Error('No python3 on PATH: set SEALSKIN_TEST_PYTHON, or SEALSKIN_TEST_SERVER to the server to test.');
  return { argv: [python, '-m', 'app'], cwd: path.join(REPO, 'server') };
}

/** The status of `GET path` on a loopback port, or 0 while nothing answers. */
async function probe(port: number, pathname: string): Promise<number> {
  return new Promise((resolve) => {
    const request = http.get({ host: '127.0.0.1', port, path: pathname, timeout: 2000 }, (response) => {
      response.resume();
      resolve(response.statusCode ?? 0);
    });
    request.on('timeout', () => { request.destroy(); });
    request.on('error', () => { resolve(0); });
  });
}

const sleep = (ms: number): Promise<void> => new Promise((resolve) => { setTimeout(resolve, ms); });

/** One server on a state directory of the run's own. */
export class Server {
  /** The state directory: `config/` and `storage/` as the container has them at `/`. */
  readonly state: string;
  /** The ports the server was given. */
  readonly ports: { api: number; session: number; peer: number };
  private readonly _options: ServerOptions;
  private readonly _owned: boolean;
  private _child: ChildProcess | null = null;
  private _exited: Promise<void> = Promise.resolve();

  private constructor(state: string, owned: boolean, ports: Server['ports'], options: ServerOptions) {
    this.state = state;
    this._owned = owned;
    this.ports = ports;
    this._options = options;
  }

  /**
   * Start a server on a new state directory.
   * @param options The run's origin and UI, and what to seed the directory with.
   * @returns The server, answering.
   * @throws Error When the server ends or stays silent, with its log.
   */
  static async start(options: ServerOptions): Promise<Server> {
    const state = fs.mkdtempSync(path.join(os.tmpdir(), 'sealskin-parity-'));
    const ports = { api: await freePort(), session: await freePort(), peer: await freePort() };
    const server = new Server(state, true, ports, options);
    fs.mkdirSync(path.join(state, 'config/ssl'), { recursive: true });
    fs.mkdirSync(path.join(state, 'storage'), { recursive: true });
    fs.mkdirSync(path.join(state, 'bin'));
    fs.writeFileSync(path.join(state, 'bin/caddy'), CADDY_STAND_IN, { mode: 0o755 });
    // The image's init makes this key before the server first starts, and the server refuses to start without it.
    const { privateKey } = generateKeyPairSync('rsa', { modulusLength: 2048 });
    fs.writeFileSync(path.join(state, PATH_SETTINGS.SERVER_PRIVATE_KEY_PATH), privateKey.export({ type: 'pkcs8', format: 'pem' }), { mode: 0o600 });
    options.seed?.(state);
    await server.boot();
    return server;
  }

  /** The address of the API port, which key-file clients and the proxy reach. */
  get api(): string {
    return `http://127.0.0.1:${this.ports.api}`;
  }

  /** The server's log so far. */
  log(): string {
    try {
      return fs.readFileSync(path.join(this.state, 'server.log'), 'utf8');
    } catch {
      return '';
    }
  }

  /** The secret the proxy marks its requests with, as the server wrote it into its Caddyfile. */
  proxySecret(): string {
    const caddyfile = fs.readFileSync(path.join(this.state, PATH_SETTINGS.CADDYFILE_PATH), 'utf8');
    const secret = /request_header X-SealSkin-Secret "([^"]+)"/.exec(caddyfile)?.[1];
    if (!secret) throw new Error('The Caddyfile names no proxy secret.');
    return secret;
  }

  /** The key file of the built-in administrator, written at first start. */
  adminKeyFile(): KeyFile {
    const file = fields(JSON.parse(fs.readFileSync(path.join(this.state, 'config/admin.json'), 'utf8')));
    return {
      username: String(file.username),
      privateKey: String(file.private_key),
      serverPublicKey: String(file.server_public_key),
      e2ee: numberOr(file.e2ee),
    };
  }

  /** The root key the web sign-in takes for the built-in administrator, written at first start. */
  rootKey(): string {
    return fs.readFileSync(path.join(this.state, PATH_SETTINGS.ROOT_KEY_PATH), 'utf8').trim();
  }

  /** A file of the state directory as text, or undefined where there is none. */
  read(relative: string): string | undefined {
    try {
      return fs.readFileSync(path.join(this.state, relative), 'utf8');
    } catch {
      return undefined;
    }
  }

  /** End the server and start it again on the same state directory and ports. */
  async restart(): Promise<void> {
    await this.end();
    await this.boot();
  }

  /** End the server and remove its state directory. */
  async stop(): Promise<void> {
    await this.end();
    if (this._owned && !process.env.SEALSKIN_PARITY_KEEP_STATE) fs.rmSync(this.state, { recursive: true, force: true });
  }

  private environment(): Record<string, string> {
    const { state, ports } = this;
    const env: Record<string, string> = {
      // The stand-in for Caddy first; `sh` and `sleep` for it, and nothing else of the machine.
      PATH: `${path.join(state, 'bin')}:/usr/bin:/bin`,
      HOME: state,
      TMPDIR: os.tmpdir(),
      LANG: 'C.UTF-8',
      TZ: 'UTC',
      HOST_URL: 'localhost',
      PYTHONDONTWRITEBYTECODE: '1',
      PYTHONUNBUFFERED: '1',
      DOCKER_HOST: `unix://${path.join(state, 'no-docker.sock')}`,
      SEALSKIN_API_PORT: String(ports.api),
      SEALSKIN_SESSION_PORT: String(ports.session),
      SEALSKIN_PEER_PORT: String(ports.peer),
      SEALSKIN_DEFAULT_PROVIDER: 'docker',
      SEALSKIN_NODE_NAME: 'parity',
      // A device no machine has: the node offers no GPU, whatever the machine the run is on holds.
      SEALSKIN_NODE_GPUS: '/dev/dri/none',
      SEALSKIN_UI_PATH: this._options.ui,
      SEALSKIN_APP_RESOURCE_PATH: `${this._options.origin}/store/apps.yml`,
      SEALSKIN_WEATHER_URL: `${this._options.origin}/weather`,
      SEALSKIN_STOCKS_URL: `${this._options.origin}/stocks/{symbol}`,
      SEALSKIN_GEOCODING_URL: `${this._options.origin}/geocoding`,
      // Nothing changes the state directory behind the server's back, and no job reaches out on a timer.
      SEALSKIN_WATCH_CONFIG_FILES: 'false',
      SEALSKIN_AUTO_UPDATE_APPS: 'false',
    };
    for (const [name, relative] of Object.entries(PATH_SETTINGS)) env[`SEALSKIN_${name}`] = path.join(state, relative);
    return env;
  }

  private async boot(): Promise<void> {
    const { argv, cwd } = command(this.state);
    const log = fs.openSync(path.join(this.state, 'server.log'), 'a');
    const child = spawn(argv[0], argv.slice(1), { cwd, env: this.environment(), stdio: ['ignore', log, log], detached: true });
    fs.closeSync(log);
    this._child = child;
    let ended: string | null = null;
    this._exited = new Promise((resolve) => {
      child.once('error', (error) => { ended = `could not start: ${error.message}`; resolve(); });
      child.once('exit', (code, signal) => { ended = `ended with ${signal ?? stringOr(code?.toString()) ?? 'no status'}`; resolve(); });
    });
    const deadline = Date.now() + START_MS;
    for (;;) {
      const answered = await probe(this.ports.api, '/api/ui/version') === 200;
      // An answer on the port of a server that has ended is another process's.
      if (ended !== null || (!answered && Date.now() > deadline)) {
        const why: string = ended ?? `did not answer within ${START_MS / 1000} s`;
        await this.end();
        throw new Error(`The server under test (${argv.join(' ')}) ${why}.\n${this.log().slice(-4000)}`);
      }
      if (answered) break;
      await sleep(50);
    }
  }

  private async end(): Promise<void> {
    const child = this._child;
    this._child = null;
    if (!child?.pid || child.exitCode !== null || child.signalCode !== null) return;
    child.kill('SIGTERM');
    const lingering = setTimeout(() => {
      // The server's own process group; its proxy runs in a session of its own and ends with its parent.
      try { process.kill(-Number(child.pid), 'SIGKILL'); } catch {}
    }, STOP_MS);
    await this._exited;
    clearTimeout(lingering);
  }
}
