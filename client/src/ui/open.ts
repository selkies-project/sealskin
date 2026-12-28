/**
 * An application's address, `/app/<app id>/?<options>`, as a page: what a
 * bookmark or an installed web app opens. It signs the visitor in where
 * nobody is, by way of the web app, then takes the browser to the oldest
 * running session of the application with the same storage and the same
 * kind, room or not, and launches one when there is none, showing the
 * launch as the launching page does.
 *
 * The options are the launcher's, as the dashboard's copy-link control
 * writes them: `home` (`auto`, `cleanroom`, or a storage directory), `gpu`
 * (a device; in a cluster also `auto:<kind>` or `<device>@<node id>`), `room` (`1`), `lang` (a locale), `wayland` (`0` for X11), and
 * `where` (`pool:<name>` or `node:<id>`). Storage and room decide which
 * session is the one; the rest only say how to start a new one. A launch
 * this page started is remembered in the tab's session storage, so a
 * reload follows it instead of starting another.
 *
 * Starting a container changes the machine's network, on which a browser
 * drops the requests it has in flight, the launch request among them. So
 * every request here is sent again after a network error, the launch under
 * one idempotency key, which the server answers once however often it is
 * asked, and the launch is followed by its progress whatever became of the
 * request that started it.
 * @module
 */

import { byId as $, textOf } from '../lib/elements.ts';
import { autoHomeName } from '../lib/homes.ts';
import { loadTranslator, type Translator } from '../lib/i18n.ts';
import { createLaunchView, stageDetail, type LaunchView } from '../lib/launch-view.ts';
import { defaultLanguage, supportedLangs } from '../lib/languages.ts';
import { namedBy, probeSessionOrigin } from '../lib/session-origin.ts';
import { sessionAddress } from '../lib/tab-address.ts';
import { browserTimezone } from '../lib/timezone.ts';
import { randomUuid } from '../lib/uuid.ts';
import { gpuRequest } from '../lib/gpus.ts';
import { GATEWAY_STATUSES } from '../lib/api-error.ts';
import { fields, isRecord, isTag, listOf, messageOf, numberOr, stringOr, type Fields } from '../lib/narrow.ts';

const POLL_MS = 600;
const POLL_SLOW_MS = 1500;
const SLOW_AFTER_MS = 30000;
// A launch remembered this long ago is not followed.
const REMEMBER_MS = 15 * 60 * 1000;
// Pauses between the tries of a request the network dropped.
const RETRY_MS = [1000, 2000, 3000, 4000, 6000, 8000];
const sleep = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

const appId = (location.pathname.match(/^\/app\/([A-Za-z0-9_-]+)\//) || [])[1] || '';
const params = new URLSearchParams(location.search);
const started = Date.now();
const flag = (value: string | null): boolean => ['1', 'true'].includes(String(value || '').toLowerCase());
/** The HTTP status a failed call carries, where the server answered one. */
const statusOf = (error: unknown): number | undefined => (isRecord(error) ? numberOr(error.status) : undefined);

let t: Translator = (key) => key;
let view: LaunchView;

// The page's assets resolve under /ui/ (its <base>); its manifest and icon are its own, beside the address.
const manifest = document.querySelector('link[rel="manifest"]');
const icon = document.querySelector('link[rel="icon"]');
if (isTag(manifest, 'link')) manifest.href = `${location.pathname}manifest.json${location.search}`;
if (isTag(icon, 'link')) icon.href = `${location.pathname}icon.png`;

async function once(url: string, options: RequestInit): Promise<unknown> {
  const response = await fetch(url, { credentials: 'same-origin', cache: 'no-store', ...options });
  if (response.status === 401) throw Object.assign(new Error(t('web.signIn.ended')), { status: 401 });
  if (!response.ok) {
    let detail = response.statusText;
    try {
      const body = fields(await response.json());
      if (typeof body.detail === 'string') detail = body.detail;
    } catch (e) { /* no body */ }
    throw Object.assign(new Error(detail), { status: response.status });
  }
  return response.status === 204 ? {} : response.json();
}

/**
 * Call the API, again after a network error.
 * @param url The call's path.
 * @param options fetch options.
 * @param key An idempotency key for a request that must not act twice.
 * @returns The answer's JSON, and an empty object for an answer with no body.
 * @throws Error With the HTTP status as `status` where the server answered a failure.
 */
async function api(url: string, options: RequestInit = {}, key = ''): Promise<unknown> {
  const headers = { ...(options.body ? { 'Content-Type': 'application/json' } : {}), ...(key ? { 'X-Idempotency-Key': key } : {}) };
  for (let attempt = 0; ; attempt++) {
    try {
      return await once(url, { ...options, headers });
    } catch (error) {
      if (statusOf(error) || attempt >= RETRY_MS.length) throw error;
      await sleep(RETRY_MS[attempt]);
    }
  }
}

/** Sign in through the web app, which comes back here afterwards. */
function toSignIn(): void {
  location.replace(`/?next=${encodeURIComponent(location.pathname + location.search)}`);
}

/** The names sessions open on apart from the web app, null where this browser reaches none; undefined where the server serves them on this origin. */
let sessionNames: Promise<string | null> | undefined;
/** The names the server's status gives sessions, which a probe tries first. */
let givenNames = '';

/**
 * Take this tab to a session, on the origin that serves it.
 * @param session Its `session_id`, `session_url`, which the server names as a path, and `own_origin`: a
 *   running session stays on the origin it was started for, wherever the server opens new ones.
 */
async function go(session: Fields): Promise<void> {
  if (session.own_origin === true) sessionNames ??= probeSessionOrigin(location.hostname, location.port || '443', givenNames);
  const names = await sessionNames;
  // Where new sessions open on names as well, that was said before this.
  if (names === null) {
    view.fail(t('popup.status.oldSessionOrigin'));
    return;
  }
  let href: string;
  try {
    href = sessionAddress(location.hostname, location.port || '443', session.session_id, session.session_url, names);
  } catch (error) {
    view.fail(t('web.launch.failed'));
    return;
  }
  view.finish();
  location.replace(href);
}

/** The storage directory the address names, as the launcher names it: `auto` is the application's own. */
async function wantedHome(app: Fields, status: Fields): Promise<string> {
  if (!fields(status.settings).persistent_storage || app.is_meta_app) return app.is_meta_app ? 'auto' : 'cleanroom';
  const home = (params.get('home') || 'auto').trim();
  if (home.toLowerCase() === 'cleanroom') return 'cleanroom';
  if (home === 'auto') return autoHomeName(String(app.name), await homeDirs());
  return home;
}

function rememberKey(home: string): string {
  return `sealskin-open:${appId}:${home}:${flag(params.get('room')) ? 'room' : 'single'}`;
}

function remembered(key: string): string | null {
  try {
    const kept: unknown = JSON.parse(sessionStorage.getItem(key) || 'null');
    return isRecord(kept) && Date.now() - Number(kept.at) < REMEMBER_MS ? stringOr(kept.id) ?? null : null;
  } catch (e) {
    return null;
  }
}

function remember(key: string, id: string | null): void {
  try {
    if (id) sessionStorage.setItem(key, JSON.stringify({ id, at: Date.now() }));
    else sessionStorage.removeItem(key);
  } catch (e) { /* no storage */ }
}

/**
 * Follow a launch's progress until it ends.
 * @param id The launch id.
 * @param known Whether the server already has the launch; a 404 then ends it.
 * @returns The progress at `ready`.
 */
function follow(id: string, known = false): Promise<Fields> {
  return new Promise((resolve, reject) => {
    let settled = false;
    const end = <T>(fn: (value: T) => void, value: T): void => { if (!settled) { settled = true; fn(value); } };
    const poll = async (): Promise<void> => {
      if (settled || view.done()) return;
      let wait = Date.now() - started > SLOW_AFTER_MS ? POLL_SLOW_MS : POLL_MS;
      try {
        const response = await fetch(`/api/launch/progress/${encodeURIComponent(id)}`, { credentials: 'same-origin', cache: 'no-store' });
        if (response.status === 401) end(reject, Object.assign(new Error(t('web.signIn.ended')), { status: 401 }));
        else if (response.status === 404 && known) end(reject, new Error(t('web.launch.failed')));
        else if (response.ok) {
          const progress = fields(await response.json());
          if (progress.stage === 'failed') end(reject, new Error(stringOr(progress.error) || t('web.launch.failed')));
          else if (progress.stage === 'ready') end(resolve, progress);
          else view.show(stringOr(progress.stage) ?? '', stageDetail(progress.detail));
        }
      } catch (e) {
        wait = POLL_SLOW_MS;
      }
      if (!settled) setTimeout(poll, wait);
    };
    void poll();
  });
}

/** The storage directories the server lists for the user. */
async function homeDirs(): Promise<string[]> {
  return listOf(fields(await api('/api/homedirs')).home_dirs).filter((dir) => typeof dir === 'string');
}

/**
 * Start a session with the address's options and wait for it.
 * @param app The application.
 * @param status The server's status for the user.
 * @param home The storage directory, as `wantedHome` names it.
 * @returns The session, with its `session_id` and `session_url`.
 */
async function launch(app: Fields, status: Fields, home: string): Promise<Fields> {
  const id = randomUuid();
  const key = rememberKey(home);
  if (home !== 'cleanroom' && home.startsWith('auto-') && !app.is_meta_app) {
    const homes = await homeDirs();
    if (!homes.includes(home)) await api('/api/homedirs', { method: 'POST', body: JSON.stringify({ home_name: home }) });
  } else if (home !== 'cleanroom' && !app.is_meta_app) {
    const homes = await homeDirs();
    if (!homes.includes(home)) throw new Error(t('web.open.noHome', { home }));
  }
  const gpu = params.get('gpu') || '';
  const vpn = listOf(status.vpns).find((item): item is Fields => isRecord(item) && item.id === params.get('vpn')) || null;
  const language = params.get('lang') || '';
  const payload: Fields = {
    launch_id: id,
    application_id: app.id,
    home_name: app.is_meta_app ? null : home,
    language: Object.values(supportedLangs).includes(language) ? language : defaultLanguage(navigator.language),
    timezone: browserTimezone(),
    launch_in_room_mode: flag(params.get('room')),
    wayland_mode: !['0', 'false'].includes(String(params.get('wayland') || '').toLowerCase()),
    vpn: vpn ? vpn.id : null,
    vpn_endpoint: vpn && listOf(vpn.endpoints).some((e) => isRecord(e) && e.id === params.get('vpn_endpoint')) ? params.get('vpn_endpoint') : null,
  };
  const [whereKind, whereName] = (params.get('where') || '').split(/:(.*)/);
  if (whereKind === 'pool' && whereName) payload.pool = whereName;
  else if (whereKind === 'node' && whereName) payload.node = whereName;
  // A plain device is one of this node's, in a cluster as on one node; the node that holds any other GPU checks it.
  const known = listOf(status.gpus).some((item) => isRecord(item) && item.device === gpu) || (status.clustered && /(?:^auto(?::|$))|@/.test(gpu));
  Object.assign(payload, gpuRequest(known ? gpu : null));

  remember(key, id);
  view.show('requesting');
  const following = follow(id);
  // A request the network dropped for good, or a proxy gave up on, is not the launch: the server may well have it.
  const request = api('/api/launch/simple', { method: 'POST', body: JSON.stringify(payload) }, id).catch((error: unknown) => {
    const failed = statusOf(error);
    if (failed && !GATEWAY_STATUSES.has(failed)) throw error;
    return follow(id, true);
  });
  try {
    const result = await Promise.race([request, following]);
    remember(key, null);
    return fields(result);
  } catch (error) {
    remember(key, null);
    throw error;
  }
}

async function start(): Promise<void> {
  t = await loadTranslator(navigator.language);
  view = createLaunchView(t, $);
  $('close').textContent = t('web.open.openSealSkin');
  $('close').addEventListener('click', () => location.assign('/'));
  setInterval(() => view.tick(), 1000);
  if (!appId) {
    view.fail(t('web.open.notYours'));
    return;
  }
  try {
    view.show('signingIn', {}, t('web.open.signingIn'));
    let status: Fields;
    try {
      status = fields(await api('/api/admin/status', { method: 'POST', body: '{}' }));
    } catch (error) {
      if (statusOf(error) === 401) {
        toSignIn();
        return;
      }
      throw error;
    }
    const app = listOf(await api('/api/applications', { method: 'POST', body: '{}' })).find((item): item is Fields => isRecord(item) && item.id === appId);
    if (!app) {
      view.fail(t('web.open.notYours'));
      return;
    }
    givenNames = namedBy(status);
    if (status.session_isolation) sessionNames = probeSessionOrigin(location.hostname, location.port || '443', givenNames);
    // Said before a session starts that this browser could not open.
    if (await sessionNames === null) throw new Error(t('popup.status.noSessionOrigin'));
    document.title = t('web.open.title', { app: app.name });
    $('app-name').textContent = textOf(app.name);
    view.showLogo(stringOr(app.logo) || '').catch(() => {});

    view.show('looking', {}, t('web.open.looking'));
    const home = await wantedHome(app, status);
    const room = flag(params.get('room'));
    const sessions = listOf(await api('/api/sessions'))
      .filter(isRecord)
      .filter((s) => s.app_id === appId && Boolean(s.is_collaboration) === room && (s.home || 'cleanroom') === (home === 'cleanroom' ? 'cleanroom' : home))
      .sort((a, b) => Number(a.created_at) - Number(b.created_at) || String(a.session_id).localeCompare(String(b.session_id)));
    if (sessions.length) {
      view.show('attaching', {}, t('web.open.attaching'));
      await go(sessions[0]);
      return;
    }
    const key = rememberKey(home);
    const pending = remembered(key);
    if (pending) {
      try {
        const progress = await follow(pending, true);
        remember(key, null);
        await go(progress);
        return;
      } catch (error) {
        if (statusOf(error) === 401) throw error;
        remember(key, null);
      }
    }
    await go(await launch(app, status, home));
  } catch (error) {
    if (statusOf(error) === 401) {
      toSignIn();
      return;
    }
    view.fail(messageOf(error) || t('web.launch.failed'));
  }
}

void start();
