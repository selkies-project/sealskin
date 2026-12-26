/**
 * Web app: SealSkin in a browser tab or an installed app, with no extension.
 * Served at `/`, the server's own address; its assets, the pages it frames,
 * and its service worker live under `/ui/`, which is the worker's scope.
 *
 * This page runs the shells' background over the shared `chrome.*` polyfill
 * and frames the served pages, as the mobile app does, inside a frame of its
 * own: a rail of destinations (a tab bar on a narrow window) with who is
 * signed in. The destination is kept in `?page=`, so reloading and going back
 * work. It holds no key: the
 * server signs the browser in with an `HttpOnly` cookie, and every API call
 * is a plain request to this origin under it. The page asks the server who is
 * signed in, and shows the sign-in panel when nobody is: the identity
 * providers the server configures, and root's application key. A provider
 * sends the browser back with a one-time grant in the URL fragment, which
 * this page exchanges for the cookie. The server sends this page with a
 * cross-origin opener policy and no framing, and session tabs get no opener.
 *
 * The settings page holds the user's application keys, which sign the
 * browser extension and the mobile app in. An app whose key went dormant
 * sends its user here with `?wake=1`: once signed in, the page wakes the
 * keys and says so over the home page (`wakeSplash`).
 *
 * A session opens in this tab, taking the web app's place, unless the
 * launcher asked for a tab of its own: then a launch opens `launching.html`
 * in a tab at the click, and that page shows the launch's progress and takes
 * itself to the session. With session isolation a session has an origin of
 * its own, whose name this page probes for ahead of time and hands it.
 *
 * `?next=/app/<app id>/...` is an application's address that sent the
 * browser here to sign in; it is kept through the provider's round trip and
 * taken up again once a sign-in holds.
 *
 * Launch contexts arrive through `?url=` (links, the bookmarklet, and
 * `web+sealskin:` addresses), `?q=` (OpenSearch and a selection sent by the
 * bookmarklet), the manifest's share target (parked by `sw.js`), and its file
 * handlers (`launchQueue`).
 * @module
 */

import { LEFT_FOR_SESSION, adoptLaunchTab, closeSessionTab, hooks, openLaunchTab, reserveTab } from './web-polyfill.ts';
import '../shell/background.ts';
import { initHost, pageTransport, type HostApi } from '../shell/host.ts';
import type { FetchOptions } from '../lib/bridge.ts';
import { byId, findById, query, queryAll } from '../lib/elements.ts';
import { callBackground, type BackgroundMessage } from '../lib/host-bridge.ts';
import { apiError, pastGateway } from '../lib/api-error.ts';
import { asksRootKey, onlyWaits } from '../lib/first-panel.ts';
import { escapeHtml, formatBytes, formatDate } from '../lib/format.ts';
import { storePendingFile, takeShared } from '../lib/context-store.ts';
import { loadTranslator, type Translator } from '../lib/i18n.ts';
import { fields, isRecord, listOf, numberOr, recordsOf, stringOr, type Fields } from '../lib/narrow.ts';
import { overlays } from '../lib/overlay.ts';
import { sendForgedSignIn } from '../lib/proxy-check.ts';
import { downloadFrame, downloadWorker, handToWorker } from '../lib/web-download.ts';
import { randomUuid } from '../lib/uuid.ts';

const DEFAULT_SEARCH_ENGINE = 'https://google.com/search?q=';
// Firefox stops a service worker 30 s after its last event, cutting a download short without an error.
const KEEPALIVE_MS = 10000;
const WORKER_WAIT_MS = 3000;

/** Who the server signs in, as `POST /api/admin/status` answers, in the fields this page reads. */
interface Status {
  username: string;
  /** How the user signed in: `root`, `oidc`, `saml`, `proxy`, `key`, or `app_key`. */
  via: string;
  /** Waiting for an administrator to place them. */
  held: boolean;
  is_admin: boolean;
  /** The settings the user's groups give them. */
  settings: Fields;
  sign_out_url: string;
  session_isolation: boolean;
  /** The one name sessions share apart from the web app's, or empty. */
  session_host: string;
  clustered: boolean;
  node_id: string;
  /** When the sign-in ends, in seconds since the epoch. */
  expires: number | null;
  provider_groups: unknown[];
  /** The hours of sessions the user has had of their allowance, and over what period. */
  allowance: Fields | null;
  /** Bytes, where the storage was measured. */
  storage_used: number | null;
}

/**
 * The status the server answered, field by field.
 * @param value The answer.
 * @returns The status, or null where the answer is no object.
 */
function statusOf(value: unknown): Status | null {
  if (!isRecord(value)) return null;
  return {
    username: String(value.username),
    via: String(value.via),
    held: Boolean(value.held),
    is_admin: Boolean(value.is_admin),
    settings: fields(value.settings),
    sign_out_url: stringOr(value.sign_out_url) || '',
    session_isolation: Boolean(value.session_isolation),
    session_host: stringOr(value.session_host) || '',
    clustered: Boolean(value.clustered),
    node_id: stringOr(value.node_id) || '',
    expires: numberOr(value.expires) ?? null,
    provider_groups: listOf(value.provider_groups),
    allowance: isRecord(value.allowance) ? value.allowance : null,
    storage_used: numberOr(value.storage_used) ?? null,
  };
}

let t: Translator = (key) => key;
let hostApi: HostApi | null = null;
// Why the sign-in panel is showing, as a `web.signIn` key.
let notice: string | null = null;
/** The brand the page wears, from the meta the server put in its head (`app.branding`). */
const brand = ((): Fields => {
  try {
    return fields(JSON.parse(document.querySelector('meta[name="sealskin-brand"]')?.getAttribute('content') || '{}'));
  } catch (e) {
    return {};
  }
})();
const brandName = stringOr(brand.name) || 'SealSkin';
const brandLogo = stringOr(brand.logo) || 'icons/icon128.png';

const fromBase64 = (value: string): Uint8Array => (Uint8Array.fromBase64 ? Uint8Array.fromBase64(value) : Uint8Array.from(atob(value), (c) => c.charCodeAt(0)));
const api = (url: string, options: FetchOptions): Promise<unknown> => callBackground(pageTransport, 'secureFetch', { url, options });
const post = (url: string, body: unknown): Promise<unknown> => api(url, { method: 'POST', body: JSON.stringify(body) });

// The rail's destinations as the page and parameters the host frames.
const DESTINATIONS: Record<string, [string, Record<string, string>] | undefined> = {
  home: ['home', {}],
  files: ['files', {}],
  options: ['options', {}],
};
const LAUNCH_CHANNEL_MS = 30 * 60 * 1000;

const $ = (selector: string): HTMLElement => query(document, selector);
const $$ = (selector: string): HTMLElement[] => queryAll(document, selector);

const dialogs = overlays(['#topbar', '#rail', '#rail-peek', '#stage'].map($), $('#app-frame'));

/** Where signing out sends a user a reverse proxy signed in. */
let signOutUrl = '';
/** How this page's user was last signed in; a reload forgets it. */
let signedInVia = '';
/** Whether the server serves sessions on origins of their own (see `session-origin.ts`). */
let isolated = false;
/** The status of whoever is signed in, as the profile shows it. */
let lastStatus: Status | null = null;
const NEXT_KEY = 'sealskin-next';
const NEXT_ADDRESS = /^\/app\/([A-Za-z0-9_-]+)\/(\?[^#\s]*)?$/;
const WAKE_KEY = 'sealskin-wake';
// The web sign-ins, whose user may manage application keys; a key-file or key sign-in may not.
const WEB_SIGN_INS = new Set(['root', 'oidc', 'saml', 'proxy']);

/**
 * The application's address this page is to go on to once signed in: from
 * `?next=`, kept in the tab's session storage across the provider's round
 * trip, and only ever an address under `/app/` of this origin.
 * @returns The address, or null for none.
 */
function nextAddress(): string | null {
  const params = new URLSearchParams(location.search);
  let next = params.get('next');
  if (next !== null) {
    params.delete('next');
    const search = params.toString();
    history.replaceState(null, '', location.pathname + (search ? `?${search}` : '') + location.hash);
    try {
      if (NEXT_ADDRESS.test(next)) sessionStorage.setItem(NEXT_KEY, next);
      else sessionStorage.removeItem(NEXT_KEY);
    } catch (e) { /* no storage */ }
  } else {
    try { next = sessionStorage.getItem(NEXT_KEY); } catch (e) { next = null; }
  }
  return next && NEXT_ADDRESS.test(next) ? next : null;
}

/**
 * Whether a companion app sent the browser here to wake a dormant key
 * (`?wake=1`), kept in the tab's session storage across the provider's round trip.
 * @returns True when one did.
 */
function takeWakeRequest(): boolean {
  const params = new URLSearchParams(location.search);
  if (params.has('wake')) {
    params.delete('wake');
    const search = params.toString();
    history.replaceState(null, '', location.pathname + (search ? `?${search}` : '') + location.hash);
    try { sessionStorage.setItem(WAKE_KEY, '1'); } catch (e) { /* no storage */ }
  }
  try { return sessionStorage.getItem(WAKE_KEY) === '1'; } catch (e) { return false; }
}

/**
 * Count this sign-in as happening now, which wakes the user's dormant keys,
 * and say so over the page: the app that sent the user here works again.
 * @param status The signed-in status.
 */
async function wakeSplash(status: Status): Promise<void> {
  if (!takeWakeRequest() || status.held) return;
  try { sessionStorage.removeItem(WAKE_KEY); } catch (e) { /* no storage */ }
  let failure = '';
  if (WEB_SIGN_INS.has(status.via)) {
    try {
      await post('/api/keys/wake', {});
    } catch (e) {
      failure = apiError(e).detail;
    }
  }
  const overlay = $('#wake');
  query(overlay, 'img', 'img').src = brandLogo;
  query(overlay, 'img', 'img').alt = brandName;
  query(overlay, 'h2').textContent = failure ? t('web.keys.wakeFailed', { error: failure }) : t('web.keys.wakeTitle');
  query(overlay, 'p').textContent = t('web.keys.wakeBody');
  const [close, go] = queryAll(overlay, 'button');
  close.textContent = t('web.keys.wakeClose');
  go.textContent = t('web.keys.wakeContinue', { brand: brandName });
  const dismiss = () => { dialogs.close(overlay); };
  close.addEventListener('click', () => {
    // A tab the app opened may let the page close it; otherwise the page stays, with the home behind the splash.
    window.close();
    setTimeout(dismiss, 150);
  });
  go.addEventListener('click', dismiss);
  dialogs.open(overlay, go);
}

/**
 * Go on to the application's address that sent the browser here, if one did.
 * @returns True when the browser is leaving.
 */
function leaveForNext(): boolean {
  const next = nextAddress();
  if (!next) return false;
  try { sessionStorage.removeItem(NEXT_KEY); } catch (e) { /* no storage */ }
  // Rebuilt on this origin from the parts the pattern took, never the address as given.
  const parts = NEXT_ADDRESS.exec(next);
  if (!parts) return false;
  const [, app, search] = parts;
  location.replace('/app/' + app + '/' + (search || ''));
  return true;
}

/**
 * Show who is signed in and the destinations open to them.
 * @param status The signed-in status, or null for nobody.
 */
function showAccount(status: Status | null): void {
  lastStatus = status;
  document.body.classList.toggle('signed-out', !status);
  signOutUrl = (status && status.sign_out_url) || '';
  if (status) signedInVia = status.via;
  // A proxy's sign-in ends at the proxy: with no page of its to open, there is nothing to offer.
  $$('.sign-out').forEach((button) => { button.hidden = status !== null && status.via === 'proxy' && !signOutUrl; });
  if (!status) return;
  const via = t(`options.via.${status.via}`);
  $$('.avatar').forEach((el) => { el.textContent = status.username.slice(0, 1); });
  $$('.account-name').forEach((el) => { el.textContent = status.username; el.title = status.username; });
  $$('.account-via').forEach((el) => { el.textContent = via === `options.via.${status.via}` ? status.via : via; });
  $('[data-dest="files"]').hidden = !status.settings.persistent_storage;
  if (!$('#profile').hidden) renderProfile(status);
}

const esc = escapeHtml;
/** A limit of the settings as text: one that is no number, or a negative one, sets none. */
const limitOf = (value: unknown, text: (limit: number) => string): string => (typeof value !== 'number' || value < 0 ? t('web.profile.unlimited') : text(value));
/** A chip of a switch of the settings, lit when it is on. */
const chip = (on: boolean, label: string): string => `<span class="profile-chip ${on ? 'on' : 'off'}"><i class="fas ${on ? 'fa-check' : 'fa-minus'}"></i>${esc(label)}</span>`;
const chips = (names: unknown[]): string => `<div class="profile-chips">${names.map((name) => `<span class="profile-chip">${esc(name)}</span>`).join('')}</div>`;
const section = (title: string, body: string): string => `<section class="profile-section"><h4>${esc(title)}</h4>${body}</section>`;
/** A list of names and their values' markup; a null pair is left out. */
const rows = (pairs: ([string, string] | null)[]): string => `<dl class="profile-rows">${pairs.map((pair) => (pair ? `<dt>${esc(pair[0])}</dt><dd>${pair[1]}</dd>` : '')).join('')}</dl>`;
/** A used-of-limit row with a meter under it, where a limit is set. */
const meter = (used: number, limit: number): string => (limit > 0 ? `<progress class="profile-meter" max="100" value="${Math.min(100, (used / limit) * 100)}"></progress>` : '');

/**
 * Fill the profile with a status: how the user is signed in, the groups
 * behind their settings, and what those settings let them do.
 * @param status The status response.
 * @param options Whether the storage the user holds is still being measured.
 */
function renderProfile(status: Status, { measuring = false }: { measuring?: boolean } = {}): void {
  const { settings } = status;
  const sections: string[] = [];
  const signIn: ([string, string] | null)[] = [
    [t('web.profile.method'), esc($('.account-via').textContent)],
    status.expires ? [t('web.profile.until'), esc(formatDate(status.expires))] : null,
    status.via === 'proxy' && !status.expires ? [t('web.profile.until'), esc(t('web.profile.proxyKeeps'))] : null,
    status.clustered && status.node_id ? [t('web.profile.node'), esc(status.node_id)] : null,
  ];
  sections.push(section(t('web.profile.signIn'), rows(signIn)));
  const groups = listOf(settings.groups);
  let membership = groups.length ? chips(groups) : `<p class="profile-note">${esc(t('web.profile.noGroups'))}</p>`;
  const provided = status.provider_groups;
  if (provided.length) membership += `<p class="profile-note" style="margin-top: 0.5rem;">${esc(t(status.via === 'proxy' ? 'web.profile.proxyGroups' : 'web.profile.providerGroups'))}</p>${chips(provided)}`;
  sections.push(section(t('web.profile.groups'), membership));
  if (status.is_admin) {
    sections.push(section(t('web.profile.access'), `<p class="profile-note">${esc(t('web.profile.adminNote'))}</p>`));
  } else {
    const can = [
      ['persistent_storage', 'web.profile.canStorage'],
      ['public_sharing', 'web.profile.canShare'],
      ['gpu', 'web.profile.canGpu'],
      ['edit_templates', 'web.profile.canTemplates'],
      ['home_migration', 'web.profile.canMigrate'],
    ];
    sections.push(section(t('web.profile.access'), `<div class="profile-chips">${can.map(([key, label]) => chip(Boolean(settings[key]), t(label))).join('')}</div>`));
    const { allowance } = status;
    const storage = numberOr(settings.storage_limit) ?? 0;
    const limits: ([string, string] | null)[] = [
      [t('web.profile.sessions'), `<span id="profile-sessions">${esc(limitOf(settings.session_limit, (n) => t('web.profile.sessionsOf', { limit: n })))}</span>`],
      [t('web.profile.cpus'), esc(limitOf(settings.session_cpus, (n) => String(n)))],
      [t('web.profile.memory'), esc(limitOf(settings.session_memory_mb, (n) => formatBytes(n * 1024 * 1024, t, 0)))],
      [t('web.profile.hours'), esc(limitOf(settings.session_hours, (n) => t('web.profile.hoursValue', { hours: n })))],
      [t('web.profile.alone'), esc(limitOf(settings.session_idle_minutes, (n) => t('web.profile.aloneValue', { minutes: n })))],
      settings.persistent_storage ? [
        t('web.profile.storage'),
        typeof status.storage_used === 'number'
          ? esc(formatBytes(status.storage_used, t, 1) + (storage > 0 ? ` / ${storage} ${t('common.gb')}` : '')) + meter(status.storage_used, storage * 1024 ** 3)
          : (measuring ? '…' : '—'),
      ] : null,
      allowance ? [
        t('web.home.allowance'),
        esc(t('web.home.allowanceValue', { used: Number(allowance.used).toFixed(1), hours: allowance.hours, period: t(`options.periods.${String(allowance.period)}`).toLowerCase() })) + meter(Number(allowance.used), Number(allowance.hours)),
      ] : null,
    ];
    sections.push(section(t('web.profile.limits'), rows(limits)));
  }
  if (status.clustered) {
    const pools = listOf(settings.pools);
    const denied = listOf(settings.pools_denied);
    let where = pools.length ? chips(pools) : `<p class="profile-note">${esc(t('web.profile.anyPool'))}</p>`;
    if (denied.length) where += `<p class="profile-note" style="margin-top: 0.5rem;">${esc(t('web.profile.poolsDenied'))}</p>${chips(denied)}`;
    sections.push(section(t('web.profile.pools'), where));
  }
  if (settings.proot_catalog) sections.push(section(t('web.profile.catalog'), `<p class="profile-note">${esc(settings.proot_catalog)}</p>`));
  $('#profile-body').innerHTML = sections.join('');
}

/**
 * The links to the companion apps the brand shows.
 * @param className The class of the links' box.
 * @returns Their markup, or an empty string where the brand shows none.
 */
function appLinks(className: string): string {
  const apps = recordsOf(brand.apps);
  if (!apps.length) return '';
  return `<div class="host-store ${className}">${apps.map((app) => `<a href="${esc(app.url)}" target="_blank" rel="noopener"><span class="logo logo-${esc(app.client)}"></span><span>${esc(t(`web.apps.${String(app.client)}`))}</span></a>`).join('')}</div>`;
}

/** Open the profile and count the sessions running against their limit. */
async function openProfile(): Promise<void> {
  if (!lastStatus) return;
  const measuring = !lastStatus.is_admin && Boolean(lastStatus.settings.persistent_storage);
  renderProfile(lastStatus, { measuring });
  dialogs.open($('#profile'), $('#profile-close'));
  if (lastStatus.is_admin) return;
  // The storage a user holds is measured only here, since it walks every file they keep.
  const [measured, sessions] = await Promise.all([
    measuring ? post('/api/admin/status?storage=1', {}).catch(() => null) : null,
    api('/api/sessions', { method: 'GET' }).catch(() => null),
  ]);
  if ($('#profile').hidden) return;
  const remeasured = statusOf(measured);
  if (remeasured) lastStatus = remeasured;
  // A measure that did not come is shown as unknown rather than still coming.
  if (measuring) renderProfile(lastStatus);
  const count = findById('profile-sessions');
  // Without the list, the limit alone is shown.
  if (!count || !sessions) return;
  const running = listOf(sessions).length;
  const limit = lastStatus.settings.session_limit;
  count.textContent = typeof limit === 'number' && limit >= 0
    ? t('web.profile.sessionsRunningOf', { running, limit })
    : t('web.profile.sessionsRunning', { running });
}

function closeProfile(): void {
  dialogs.close($('#profile'));
}

let addressed = false;
/** The address of that page. */
let shown = '';

/**
 * Mark the destination the frame shows and keep it in the address.
 * @param page The page the frame turns to.
 * @param params Its parameters.
 */
function showDestination(page: string, params: Record<string, string> = {}): void {
  if (page === 'connect') {
    document.body.classList.add('signed-out');
    return;
  }
  $$('.rail-links button').forEach((button) => {
    if (button.dataset.dest === page) button.setAttribute('aria-current', 'page');
    else button.removeAttribute('aria-current');
  });
  const search = `?${new URLSearchParams({ page, ...params })}`;
  // Going back or forward arrives with the address already there; the first page takes the address it loaded at.
  if (search !== location.search) history[addressed ? 'pushState' : 'replaceState'](null, '', location.pathname + search);
  addressed = true;
  shown = search;
  // Back in the frame, the rail is back too.
  document.body.classList.remove('leaving');
}

async function signOut(): Promise<void> {
  closeProfile();
  const leave = signOutUrl;
  await post('/api/auth/signout', {}).catch(() => {});
  if (leave) {
    location.assign(leave);
    return;
  }
  // The panel is wanted after a sign-out, not the provider a signed-out browser is otherwise sent to.
  notice = 'signedOut';
  hostApi?.openPage('connect');
}

function bindShell(): void {
  const labels: Record<string, string | undefined> = { home: 'web.nav.home', files: 'web.nav.files', options: 'web.nav.settings' };
  $$('.rail-links button').forEach((button) => {
    const dest = button.dataset.dest || '';
    const label = labels[dest];
    if (label) query(button, 'span').textContent = t(label);
    button.addEventListener('click', () => {
      const target = DESTINATIONS[dest];
      if (target) hostApi?.openPage(...target);
    });
  });
  // The logo leads where the brand points it, to the project by default, or nowhere.
  const logoLink = stringOr(brand.logoLink);
  queryAll(document, '.project-link', 'a').forEach((link) => {
    query(link, 'img', 'img').src = brandLogo;
    if (logoLink) {
      link.href = logoLink;
      link.title = brand.projectLink ? t('web.nav.project') : brandName;
    } else {
      link.removeAttribute('href');
      link.removeAttribute('target');
      link.classList.add('plain');
    }
  });
  $$('.wordmark').forEach((mark) => { mark.textContent = brandName; });
  $('#app-frame').title = brandName;
  $$('.sign-out').forEach((button) => {
    query(button, 'span').textContent = t('options.dashboard.signOut');
    button.addEventListener('click', signOut);
  });
  // The rail folds away on request, leaving a tab at the window's edge to bring it back; the choice is kept per browser.
  const RAIL_KEY = 'sealskin-rail';
  const showRail = (shown: boolean): void => {
    document.body.classList.toggle('rail-hidden', !shown);
    $('#rail-peek').hidden = shown;
    $('#rail-hide').title = t('web.nav.hideRail');
    $('#rail-peek').title = t('web.nav.showRail');
    try { localStorage.setItem(RAIL_KEY, shown ? 'shown' : 'hidden'); } catch (e) { /* no storage */ }
  };
  let railShown = true;
  try { railShown = localStorage.getItem(RAIL_KEY) !== 'hidden'; } catch (e) { /* no storage */ }
  showRail(railShown);
  $('#rail-hide').addEventListener('click', () => { showRail(false); $('#rail-peek').focus(); });
  $('#rail-peek').addEventListener('click', () => { showRail(true); $('#rail-hide').focus(); });
  $$('.avatar[aria-haspopup]').forEach((button) => {
    button.title = t('web.profile.open');
    button.setAttribute('aria-label', t('web.profile.open'));
    button.addEventListener('click', openProfile);
  });
  $('#profile-close').title = t('common.close');
  $('#profile-close').setAttribute('aria-label', t('common.close'));
  $('#profile-close').addEventListener('click', closeProfile);
  $('#profile').addEventListener('click', (event) => { if (event.target === $('#profile')) closeProfile(); });
  document.addEventListener('keydown', (event) => { if (event.key === 'Escape') dialogs.dismiss(); });
  window.addEventListener('popstate', () => {
    const { page = 'home', ...params } = Object.fromEntries(new URLSearchParams(location.search));
    // Staying with an upload, the user has the address of its page again.
    if (hostApi?.openPage(page, params) === false) history.pushState(null, '', location.pathname + shown);
  });
  // Back from a session shown in this tab, the page comes out of the back-forward cache as the shell left it,
  // and its calls to the server stall; it is loaded afresh instead.
  window.addEventListener('pageshow', (event) => {
    if (!event.persisted) return;
    let left = false;
    try {
      left = sessionStorage.getItem(LEFT_FOR_SESSION) === '1';
      sessionStorage.removeItem(LEFT_FOR_SESSION);
    } catch (e) { /* no storage */ }
    if (left) {
      location.reload();
      return;
    }
    document.body.classList.remove('leaving');
  });
}

/** Ask the background for the names sessions open on, which it probes for once. */
const sessionOrigin = (): Promise<unknown> => callBackground(pageTransport, 'sessionOrigin').catch(() => null);
// The names once the probe has answered: undefined before, null when no origin is reachable.
let knownNames: unknown;

async function warmSessionOrigin(): Promise<unknown> {
  if (!isolated) {
    knownNames = null;
    return null;
  }
  knownNames = undefined;
  knownNames = await sessionOrigin();
  return knownNames;
}

/**
 * Take the tab of a launch at its click and show the launching page in it,
 * which is told the names sessions open on here or once the probe answers.
 * @param reserve Whether to take the tab, or to let a taken one go.
 * @param given The launch, `{id, app, logo, room}`; none for a blank tab.
 * @throws Error `noSessionOrigin` or `popupBlocked`, before anything is launched.
 */
function reserveLaunchTab(reserve: boolean, given?: unknown): void {
  if (!given) {
    reserveTab(reserve);
    return;
  }
  const launch = fields(given);
  if (isolated && knownNames === null) {
    void warmSessionOrigin();
    throw new Error('noSessionOrigin');
  }
  // The logo and the names go over the channel, never in the page's address (see launching.ts).
  const params = new URLSearchParams({ id: String(launch.id), app: String(launch.app || ''), room: launch.room ? '1' : '0' });
  if (!openLaunchTab(launch.id, `launching.html?${params}`)) throw new Error('popupBlocked');
  const channel = new BroadcastChannel(`sealskin-launch-${launch.id}`);
  const tell = async (): Promise<void> => {
    channel.postMessage({ logo: launch.logo || '' });
    if (!isolated) {
      channel.postMessage({ shared: true });
      return;
    }
    const names = knownNames === undefined ? await warmSessionOrigin() : knownNames;
    channel.postMessage(names ? { names } : { error: 'noSessionOrigin' });
  };
  channel.onmessage = (event: MessageEvent<unknown>) => { if (isRecord(event.data) && event.data.hello) void tell(); };
  setTimeout(() => channel.close(), LAUNCH_CHANNEL_MS);
}

/**
 * Ask the server who the cookie signs in.
 * @returns Their status, or null for nobody.
 */
async function whoAmI(): Promise<Status | null> {
  try {
    return statusOf(await post('/api/admin/status', {}));
  } catch (e) {
    if (apiError(e).status === 401) return null;
    throw e;
  }
}

/**
 * Store who is signed in as the configuration the host and the pages read,
 * or, with no status, that nobody is. The search engine choice outlives both.
 * @param status The signed-in status, or null for nobody.
 */
async function remember(status: Status | null): Promise<void> {
  const { sealskinConfig: old } = await chrome.storage.local.get('sealskinConfig');
  const config: Fields = { searchEngineUrl: fields(old).searchEngineUrl || DEFAULT_SEARCH_ENGINE };
  if (status) {
    const port = location.port || '443';
    Object.assign(config, {
      serverIp: location.hostname,
      apiPort: port,
      sessionPort: port,
      username: status.username,
      signIn: status.via,
      userSettings: { ...status.settings, is_admin: status.is_admin },
      clustered: Boolean(status.clustered),
    });
  }
  await callBackground(pageTransport, 'saveConfig', { config });
  showAccount(status);
  isolated = Boolean(status && status.session_isolation);
  hooks.sessionHost = status ? status.session_host : '';
  // A user the proxy signed in is whom the proxy passes on: the server sees what it does to the headers.
  if (status && status.via === 'proxy') void sendForgedSignIn();
  // Probed now, the session origin is known by the first launch.
  if (status) void warmSessionOrigin();
  if (status) await wakeSplash(status);
}

/**
 * Whether the reverse proxy in front answers for itself, with a redirect to
 * its sign-in page or a refusal, where the server would answer anyone.
 * @returns True when it does.
 */
async function proxyWantsSignIn(): Promise<boolean> {
  try {
    const response = await fetch('/api/auth/config', { cache: 'no-store', redirect: 'manual' });
    return response.type === 'opaqueredirect' || response.status === 401 || response.status === 403;
  } catch (e) {
    return false;
  }
}

/**
 * Reload where a reverse proxy signed this page's user in and now asks for its
 * sign-in again: the navigation is what the proxy sends to its sign-in page.
 * A sign-in that ran out shows to a fetch as a redirect it cannot follow, or
 * as the proxy's refusal.
 * @returns True when the page is reloading.
 */
async function renewProxySignIn(): Promise<boolean> {
  if (signedInVia !== 'proxy' || !(await proxyWantsSignIn())) return false;
  location.reload();
  return true;
}

/**
 * The page transport; a call the server answers 401 means the sign-in ended, and a sign-out the frame sends ends on the panel.
 * @param message The message for the background.
 * @returns Its reply.
 */
async function transport(message: BackgroundMessage): Promise<unknown> {
  const reply = await pageTransport(message);
  if (message.type === 'secureFetch' && fields(message.payload).url === '/api/auth/signout') notice = 'signedOut';
  const answer = fields(reply);
  const failed = message.type === 'secureFetch' && answer.success === false ? apiError(answer.error).status : null;
  if ((failed === 0 || failed === 401) && await renewProxySignIn()) return reply;
  if (failed === 401 && !notice) {
    notice = 'ended';
    if (hostApi) hostApi.openPage('connect');
  }
  return reply;
}

/**
 * Exchange the grant an identity provider sent this page back with for the
 * sign-in cookie, or note why the provider flow failed.
 * @returns True when the exchange signed the browser in.
 */
async function takeSignIn(): Promise<boolean> {
  const fragment = new URLSearchParams(location.hash.slice(1));
  if (!fragment.has('sso') && !fragment.has('sso-error')) return false;
  history.replaceState(null, '', location.pathname + location.search);
  notice = fragment.get('sso-error');
  if (notice) return false;
  try {
    await post('/api/auth/register', { grant: fragment.get('sso') });
    return true;
  } catch (e) {
    const { detail } = apiError(e);
    notice = /^[a-zA-Z]+$/.test(detail) ? detail : 'failed';
    return false;
  }
}

/**
 * The sign-ins the server offers, or root's key alone when it cannot be asked.
 * @returns The server's sign-in config.
 */
const offeredSignIns = (): Promise<Fields> => api('/api/auth/config', { method: 'GET' }).then(fields).catch(() => ({ root: true }));

/**
 * Send the browser to the identity provider the server names in `auto`,
 * showing where it is going meanwhile. `#root` on the address keeps the
 * browser here, as does a notice from a provider flow that just failed, so a
 * provider that refuses never bounces the browser back and forth.
 * @param offered The server's sign-in config.
 * @returns True when the browser is leaving.
 */
function autoSignIn(offered: Fields): boolean {
  const auto = stringOr(offered.auto);
  if (!auto || !offered[auto] || notice || location.hash === '#root') return false;
  const panel = byId('host-panel');
  const box = document.createElement('div');
  box.className = 'host-box';
  box.innerHTML = `
    <img class="host-logo" src="${escapeHtml(brandLogo)}" alt="${escapeHtml(brandName)}">
    <p class="host-wait"><span class="inline-spinner"></span><span></span></p>`;
  query(box, '.host-wait span:last-child').textContent = t('web.signIn.redirecting');
  document.body.classList.add('signed-out');
  byId('app-frame').hidden = true;
  panel.replaceChildren(box);
  panel.hidden = false;
  location.assign(`/api/auth/${auto}/login`);
  return true;
}

/**
 * Show the sign-in panel in place of the frame: the server's identity
 * providers, or, with none configured or `#root` on the address, root's key,
 * which is break glass and never offered beside a provider. The key is
 * typed into a masked text field rather than a password field, so browsers
 * do not offer to save it.
 * @param failure Why the server could not be asked who is signed in.
 * @param known The server's sign-in config, where it was already asked.
 */
async function signInPanel(failure?: string, known?: Fields): Promise<void> {
  const offered: Fields = failure ? { root: true } : known || await offeredSignIns();
  const panel = byId('host-panel');
  const form = document.createElement('form');
  form.className = 'host-box';
  form.innerHTML = `
    <img class="host-logo" src="${escapeHtml(brandLogo)}" alt="${escapeHtml(brandName)}">
    <h2></h2>
    <p class="host-error" data-part="error" role="alert" hidden></p>
    <div class="host-actions" data-part="again" hidden>
      <button type="button" class="primary" data-part="retry"></button>
    </div>
    <div class="host-actions" data-part="providers" hidden>
      <button type="button" class="primary" data-via="oidc" hidden></button>
      <button type="button" class="primary" data-via="saml" hidden></button>
    </div>
    <div class="host-field" data-part="root" hidden>
      <label for="root-token"></label>
      <div class="host-token">
        <input type="text" id="root-token" name="token" class="masked" autocomplete="off" autocapitalize="off" spellcheck="false">
        <button type="submit"><i class="fas fa-sign-in-alt" aria-hidden="true"></i></button>
      </div>
    </div>
    <p class="host-muted" data-part="nothing" hidden></p>
    ${appLinks('')}`;
  const [error, providers, root, nothing] = ['error', 'providers', 'root', 'nothing']
    .map((part) => query(form, `[data-part="${part}"]`));
  const submit = query(root, 'button', 'button');
  const keyField = query(form, '[name="token"]', 'input');
  const say = (message: string): void => {
    error.textContent = message;
    error.hidden = !message;
  };

  query(form, 'h2').textContent = t('web.signInTitle');
  query(root, 'label').textContent = t('web.rootKey');
  submit.title = t('web.rootSignIn');
  submit.setAttribute('aria-label', t('web.rootSignIn'));
  nothing.textContent = t('web.signIn.notConfigured');

  for (const button of queryAll(providers, 'button')) {
    const via = button.dataset.via || '';
    button.textContent = t(`web.signInWith.${via}`);
    button.hidden = !offered[via];
    button.addEventListener('click', () => location.assign(`/api/auth/${via}/login`));
  }
  const provided = Boolean(offered.oidc || offered.saml);
  providers.hidden = !provided;
  root.hidden = !offered.root || (provided && location.hash !== '#root');
  submit.className = provided || failure ? 'secondary' : 'primary';
  // The providers' buttons come first; the key sits close under the title otherwise.
  root.classList.toggle('host-field-tight', !provided);
  nothing.hidden = Boolean(failure) || provided || !root.hidden;
  // A server that could not be asked still takes root's key, and whoever is signed in, or signs in another way, asks it again.
  if (failure) {
    say(failure);
    const retry = query(form, '[data-part="retry"]', 'button');
    retry.textContent = t('shell.host.retry');
    retry.addEventListener('click', () => location.reload());
    query(form, '[data-part="again"]').hidden = false;
    window.addEventListener('online', () => { if (form.isConnected && !keyField.value) location.reload(); });
  } else if (notice) say(t(`web.signIn.${notice}`) === `web.signIn.${notice}` ? t('web.signIn.failed') : t(`web.signIn.${notice}`));
  notice = null;

  form.addEventListener('submit', async (event) => {
    event.preventDefault();
    const token = keyField.value.trim();
    if (!token) return;
    submit.disabled = true;
    try {
      await post('/api/auth/key', { key: token });
      keyField.value = '';
      await enter('home');
    } catch (e) {
      const { status, detail } = apiError(e);
      const reasons: Record<string, string | undefined> = { disabled: 'web.keyDisabled', notRoot: 'web.keyNotRoot', expired: 'web.keyExpired' };
      if (status === 403) say(t(reasons[detail] || 'web.keyRefused'));
      else say(status === 429 ? t('web.keyLocked') : detail);
      keyField.select();
    }
    submit.disabled = false;
  });

  document.body.classList.add('signed-out');
  byId('app-frame').hidden = true;
  panel.replaceChildren(form);
  panel.hidden = false;
  if (!root.hidden) keyField.focus();
}

/**
 * Show a user who waits for an administrator why nothing else opens: the
 * server answers no route but the status for them until they are placed in a
 * group or approved. Checking again is a reload.
 * @param status The held user's status.
 */
async function heldPanel(status: Status): Promise<void> {
  const panel = byId('host-panel');
  const box = document.createElement('div');
  box.className = 'host-box';
  box.innerHTML = `
    <img class="host-logo" src="${escapeHtml(brandLogo)}" alt="${escapeHtml(brandName)}">
    <h2></h2>
    <p class="host-muted" data-part="message"></p>
    <div class="host-actions">
      <button type="button" class="primary" data-part="check"></button>
      <button type="button" class="secondary" data-part="leave"></button>
    </div>`;
  const [message, check, leave] = ['message', 'check', 'leave'].map((part) => query(box, `[data-part="${part}"]`));
  query(box, 'h2').textContent = t('web.held.title');
  message.textContent = t('web.held.message', { username: status.username });
  check.textContent = t('web.held.check');
  check.addEventListener('click', () => location.reload());
  leave.textContent = t('options.dashboard.signOut');
  // A proxy's sign-in ends at the proxy: with no page of its to open, there is nothing to offer.
  leave.hidden = status.via === 'proxy' && !status.sign_out_url;
  leave.addEventListener('click', async () => {
    await post('/api/auth/signout', {}).catch(() => {});
    if (status.sign_out_url) location.assign(status.sign_out_url);
    else location.reload();
  });
  await remember(null);
  document.body.classList.add('signed-out');
  byId('app-frame').hidden = true;
  panel.replaceChildren(box);
  panel.hidden = false;
}

/**
 * Open a served page as whoever the cookie signs in.
 * @param page The page.
 * @throws Error When the server knows no sign-in after all.
 */
async function enter(page: string): Promise<void> {
  const status = await whoAmI();
  if (!status) throw new Error(t('web.signIn.failed'));
  await remember(status);
  if (leaveForNext()) return;
  hostApi?.openPage(page);
}

/** Take `#root` off the address once the panel has read it, so that a reload is the plain page's. */
function dropRoot(): void {
  if (location.hash === '#root') history.replaceState(null, '', location.pathname + location.search);
}

/**
 * The host's connection page: the launcher for a browser the server already
 * signs in, as a reverse proxy's sign-in does, and the sign-in panel otherwise.
 */
async function connect(): Promise<void> {
  let status: Status | null = null;
  let failure: string | undefined;
  try {
    status = await whoAmI();
  } catch (e) {
    failure = apiError(e).detail;
  }
  if (asksRootKey(status, location.hash)) {
    showAccount(null);
    await signInPanel();
    dropRoot();
    return;
  }
  // Signed out, the browser may go straight to the identity provider; `#root` keeps it on the panel.
  if (!status && !failure && signedInVia !== 'proxy') {
    const offered = await offeredSignIns();
    if (autoSignIn(offered)) return;
    await remember(status);
    await signInPanel(undefined, offered);
    dropRoot();
    return;
  }
  // A proxy's sign-in that ran out is renewed by a navigation, which the proxy sends to its sign-in page.
  if (!status && signedInVia === 'proxy') {
    location.reload();
    return;
  }
  if (status && status.held) {
    await heldPanel(status);
    return;
  }
  await remember(status);
  if (status) {
    notice = null;
    if (leaveForNext()) return;
    hostApi?.openPage('home');
  } else {
    await signInPanel(failure);
  }
}

/**
 * Whether a stream can be handed to the service worker, which is how a download reaches it.
 * @returns True where it can.
 */
function streamsTransfer(): boolean {
  try {
    const stream = new ReadableStream();
    structuredClone(stream, { transfer: [stream] });
    return true;
  } catch (e) {
    return false;
  }
}

/**
 * Save a file from the file manager to disk as it arrives: the stream pulls
 * one chunk at a time through the API, and the service worker
 * answers a download address with it. A worker that registered but never
 * activates, or does not take the stream, fails it with `no-stream-worker`,
 * on which the file manager downloads through memory instead. It is over once
 * the last chunk is on its way, or the user has canceled it in the browser.
 * @param home The home the file is in.
 * @param path Its path there.
 * @param filename The name it is saved under.
 * @throws Error `no-stream-worker` where no worker has the stream in time, or why the file did not arrive whole.
 */
async function streamDownload(home: unknown, path: unknown, filename: unknown): Promise<void> {
  const active = await downloadWorker();
  if (!active) throw new Error('no-stream-worker');
  const keepalive = setInterval(() => active.postMessage(null), KEEPALIVE_MS);
  const id = randomUuid();
  let ended = (): void => {};
  let failed: (reason: unknown) => void = () => {};
  // A small file's stream ends while the worker still starts, before there is a frame.
  const end = new Promise<void>((resolve, reject) => { ended = resolve; failed = reject; }).finally(() => { clearInterval(keepalive); });
  // Nor does anybody wait for one that fails so early.
  end.catch(() => {});
  let index = 0;
  const stream = new ReadableStream<Uint8Array>({
    async pull(controller) {
      const params = new URLSearchParams({ path: String(path), chunk_index: String(index++) });
      try {
        const chunk = fields(await pastGateway(() => api(`/api/files/download/chunk/${String(home)}?${params}`, { method: 'GET' })));
        const data = stringOr(chunk.chunk_data_b64);
        if (data) controller.enqueue(fromBase64(data));
        if (chunk.is_last_chunk) {
          controller.close();
          ended();
        }
      } catch (e) {
        controller.error(e);
        failed(e);
      }
    },
    cancel: ended,
  });
  if (!(await handToWorker(active, id, filename, stream))) {
    ended();
    throw new Error('no-stream-worker');
  }
  await end.finally(downloadFrame(`/ui/download/${id}`));
}

/** Hand the popup what this page was opened with: a link, a search, or a share. */
async function takeLaunchContext(): Promise<void> {
  const params = new URLSearchParams(location.search);
  let context: unknown = null;
  // The protocol handler and a search engine entry hand over web addresses alone.
  const target = (params.get('url') ?? '').replace(/^web\+sealskin:/i, '').trim();
  if (/^https?:\/\/\S+$/i.test(target)) context = { action: 'url', targetUrl: target };
  else if (params.has('q')) context = { action: 'search', selectionText: params.get('q') };
  else if (params.has('shared')) context = await takeShared();
  if (context) await pageTransport({ type: 'setContext', payload: { context } });
  if (params.has('url') || params.has('q') || params.has('shared')) history.replaceState(null, '', location.pathname);
}

async function start(): Promise<void> {
  // No worker registers on an untrusted certificate, and WebKit holds register() until the worker installs; downloads then go through memory.
  // Scoped to /ui/, the worker takes the share target and the downloads there, and never a session's page.
  const worker = 'serviceWorker' in navigator && Promise.race([navigator.serviceWorker.register('/ui/sw.js', { scope: '/ui/' }).then(() => true, () => false), new Promise<boolean>((resolve) => setTimeout(resolve, WORKER_WAIT_MS, false))]);
  if (window.launchQueue) {
    window.launchQueue.setConsumer(async ({ files }) => {
      if (!files || !files.length) return;
      const file = await files[0].getFile();
      await storePendingFile(file);
      await pageTransport({ type: 'setContext', payload: { context: { action: 'file', filename: file.name, hasFile: true } } });
      hostApi?.openPage('home');
    });
  }
  // The translations load while the server is asked who is signed in, each a round trip of its own.
  const translated = loadTranslator(navigator.language).catch(() => t);
  await takeLaunchContext();
  nextAddress();
  takeWakeRequest();
  const asked = takeSignIn().then(whoAmI).catch(() => null);
  t = await translated;
  bindShell();
  // `#root` put on the address of an open page only moves within it.
  window.addEventListener('hashchange', () => { if (location.hash === '#root') location.reload(); });
  // The host frames a page for a stored user and asks `connect` otherwise, as `#root` has it do.
  const status = await asked;
  if (status && onlyWaits(status, location.hash)) {
    await heldPanel(status);
    return;
  }
  await remember(asksRootKey(status, location.hash) ? null : status);
  if (status && location.hash !== '#root' && leaveForNext()) return;
  hostApi = initHost({
    shell: 'web',
    transport,
    launcher: 'home',
    reserveTab: reserveLaunchTab,
    adoptLaunch: adoptLaunchTab,
    closeTab: closeSessionTab,
    connect,
    streamDownload: (await worker) && streamsTransfer() ? streamDownload : undefined,
    onPageChange: showDestination,
    // The rail folds away while a session grows out of its card in the frame (see home.ts).
    onLeave: (leaving) => document.body.classList.toggle('leaving', leaving),
  });
  hooks.openPopup = () => hostApi?.openPage('home');
}

void start();
