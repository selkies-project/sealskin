/**
 * Web app launching page. The web app opens it in a tab at the click that
 * launches a session in a tab of its own, so the tab shows what the launch
 * waits on instead of a blank page: `?id=<launch id>&app=<name>&room=<0|1>`.
 *
 * It polls the launch's progress and, once the session is ready, takes this
 * tab to the session: on this origin, or, with session isolation, on the
 * session's own origin. The pages that started the launch talk to it over a
 * BroadcastChannel named by the launch id: the web app posts the app's logo
 * and where sessions open (the names they open on, or that they open on
 * this origin), and the home page a failure the server never saw. Left
 * without an answer, it asks the server itself. Neither the logo nor the
 * names are ever taken from this page's address, where a link made
 * elsewhere could name an image to load or a host to send the session, and
 * the access token its URL carries, to.
 * @module
 */

import { byId as $ } from '../lib/elements.ts';
import { loadTranslator, type Translator } from '../lib/i18n.ts';
import { createLaunchView, stageDetail, type LaunchView } from '../lib/launch-view.ts';
import { fields, isRecord, stringOr, type Fields } from '../lib/narrow.ts';
import { namedBy, probeSessionOrigin, sessionHost } from '../lib/session-origin.ts';

const POLL_MS = 600;
const POLL_SLOW_MS = 1500;
const SLOW_AFTER_MS = 30000;
// A launch the server has not heard of this long after it was sent did not arrive.
const UNSEEN_MS = 20000;
// How long the web app has to say where sessions open before this page asks the server.
const SUFFIX_WAIT_MS = 3000;
const UUID = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i;

const params = new URLSearchParams(location.search);
const named = params.get('id') || '';
// Launches are named by UUIDs; anything else in the address names none, and reaches no request.
const id = UUID.test(named) ? named : '';
const started = Date.now();

/** Where sessions open: on names apart from the web app's, or on this origin. */
interface SessionOrigin {
  names?: string;
  shared?: boolean;
}

let t: Translator = (key) => key;
let view: LaunchView;
// Where sessions open: `{names}` apart from the web app, `{shared: true}` for this one, null until known.
let origin: SessionOrigin | null = null;
let logoShown = false;
let ownProbe: Promise<SessionOrigin | null> | null = null;
// When the launch request last showed life: this page loading, an upload chunk, the request leaving.
let lastSign = Date.now();

function fail(message: string): void {
  view.fail(message === 'noSessionOrigin' ? t('popup.status.noSessionOrigin') : message);
}

/** Where sessions open: as the web app said, or as the server says when no word comes. */
async function sessionOrigin(): Promise<SessionOrigin | null> {
  if (origin) return origin;
  await new Promise((resolve) => setTimeout(resolve, SUFFIX_WAIT_MS));
  if (origin) return origin;
  if (!ownProbe) {
    ownProbe = (async () => {
      const response = await fetch('/api/admin/status', {
        method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' }, body: '{}',
      });
      const status = fields(response.ok ? await response.json() : {});
      if (!status.session_isolation) return { shared: true };
      const names = await probeSessionOrigin(location.hostname, location.port || '443', namedBy(status));
      return names ? { names } : null;
    })().catch(() => null);
  }
  return origin || ownProbe;
}

async function enter(progress: Fields): Promise<void> {
  view.show('ready');
  const found = await sessionOrigin();
  if (!found) {
    fail('noSessionOrigin');
    return;
  }
  // The session opens at the path the server names: on this origin, or on the names given.
  const sessionId = String(progress.session_id);
  let home: URL | null = null;
  let target: URL | null = null;
  try {
    const port = location.port ? `:${location.port}` : '';
    if (found.shared) home = new URL(location.origin);
    else if (found.names && UUID.test(sessionId)) home = new URL(`https://${sessionHost(found.names, sessionId)}${port}`);
    if (home) target = new URL(String(progress.session_url), home);
  } catch (e) { /* no address to go to */ }
  if (!home || !target || target.origin !== home.origin || !(found.shared || home.hostname === sessionHost(found.names ?? '', sessionId).toLowerCase())) {
    fail(t('web.launch.failed'));
    return;
  }
  view.finish();
  location.replace(home.origin + target.pathname + target.search + target.hash);
}

async function poll(): Promise<void> {
  if (view.done()) return;
  let wait = Date.now() - started > SLOW_AFTER_MS ? POLL_SLOW_MS : POLL_MS;
  try {
    const response = await fetch(`/api/launch/progress/${encodeURIComponent(id)}`, { credentials: 'same-origin', cache: 'no-store' });
    if (response.status === 401) {
      fail(t('web.signIn.ended'));
    } else if (response.status === 404) {
      if (view.stage() === null || view.stage() === 'requesting') view.show('requesting');
      // A request held up on the way still shows up here for a while; one the server never sees has been lost.
      if (Date.now() - lastSign > UNSEEN_MS) fail(t('web.launch.unseen'));
    } else if (response.ok) {
      const progress = fields(await response.json());
      lastSign = Date.now();
      if (progress.stage === 'failed') fail(stringOr(progress.error) || t('web.launch.failed'));
      else if (progress.stage === 'ready') await enter(progress);
      else view.show(stringOr(progress.stage) ?? '', stageDetail(progress.detail));
    }
  } catch (e) {
    wait = POLL_SLOW_MS;
  }
  if (!view.done()) setTimeout(poll, wait);
}

async function start(): Promise<void> {
  t = await loadTranslator(navigator.language);
  view = createLaunchView(t, $);
  const app = params.get('app') || 'SealSkin';
  document.title = t('web.launch.title', { app });
  $('app-name').textContent = app;
  $('close').textContent = t('common.close');
  $('close-hint').textContent = t('web.launch.closeTab');
  $('close').addEventListener('click', () => {
    window.close();
    // A browser that refuses leaves the page here.
    setTimeout(() => { $('close-hint').hidden = false; }, 300);
  });
  setInterval(() => view.tick(), 1000);

  if (!id) {
    fail(t('web.launch.failed'));
    return;
  }
  const channel = new BroadcastChannel(`sealskin-launch-${id}`);
  channel.onmessage = (event: MessageEvent<unknown>) => {
    const { data } = event;
    if (!isRecord(data)) return;
    if (typeof data.logo === 'string' && !logoShown) {
      logoShown = true;
      view.showLogo(data.logo).catch(() => {});
    }
    if (typeof data.names === 'string' && data.names) origin = { names: data.names };
    if (data.shared) origin = { shared: true };
    if (data.uploading) {
      lastSign = Date.now();
      const stage = view.stage();
      if (stage === null || stage === 'uploading' || stage === 'requesting') view.show('uploading', {}, t('web.launch.uploading', fields(data.uploading)));
    }
    if (data.posted) {
      lastSign = Date.now();
      if (view.stage() === 'uploading') view.show('requesting');
    }
    if (data.error) fail(String(data.error));
  };
  channel.postMessage({ hello: true });
  view.show('requesting');
  void poll();
}

void start();
