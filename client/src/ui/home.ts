/**
 * Web app home: the launcher as a page. Search or paste a link, see the
 * running sessions, and launch from a grid of applications; a tile opens
 * the launch options in a window that unfolds from the tile, as a desktop
 * opens an application (a sheet on a narrow window), and the play button in
 * its corner launches at once with the options last used.
 *
 * Between the search box and the page's end sits the dashboard
 * (`board.ts`): a grid of tiles an administrator laid out and the user
 * rearranges, among them the running sessions and the catalog of
 * applications. The page is the user's own besides: an application starred
 * as a favorite becomes a tile of the dashboard, hidden
 * ones leave the catalog until shown again, and the background is theirs
 * to pick, a gradient, a color, or a picture of their own, blurred and
 * dimmed to taste; a picture is kept as data, never fetched from an address.
 * That layout is kept in the browser under `home_layout`, beside the launch
 * options under `simple_launch_profile`.
 *
 * A running session is a card with its desktop on it, a thumbnail the
 * server takes of the container (`/api/sessions/<id>/screenshot`). A
 * screenshot reads a frame back from the GPU, which a session's user can
 * feel, so the page asks when someone is looking: a fresh one of every
 * session when the page is landed on, loaded, shown again, or come back to,
 * and then now and then while the page is being used, never while it is
 * hidden or has been idle. A session that opens in this tab grows out of
 * its card: a copy of the card's desktop animates over the page, the host
 * folds its rail away (`bridge.leaving`), and the tab then goes to the
 * session.
 *
 * The brand (`/api/branding`) may give the page a wallpaper: the look users
 * start from, or, forced, the look they all have, the background's button
 * withheld.
 *
 * A launch shows its progress on the tile and as a card in the sessions
 * row with the launching page's checklist of stages (`launch-view.ts`), and the
 * web app goes to the session when it is ready; asked to open in a new tab,
 * the launch takes a tab at the click, which shows `launching.html` until
 * then. The launch logic mirrors `popup.ts`, which the extension and the
 * mobile app keep. The drawer's copy-link control writes the application's
 * address with the options chosen, `/app/<app id>/?<options>`, which opens
 * the same session again from a bookmark or an installed web app.
 * @module
 */

import { bridge, request, type HelloInfo } from '../lib/bridge.ts';
import { secureFetch, getContextBlob, uploadInChunks, openPage, mayLeave } from '../lib/api.ts';
import { byId as $, closestTo, composing, query, queryAll } from '../lib/elements.ts';
import { lowLimits, postLaunch, type LaunchPayload } from '../lib/launch-answer.ts';
import { loadTranslator, applyTranslations, type Translator } from '../lib/i18n.ts';
import { defaultLanguage as nearestLanguage, supportedLangs } from '../lib/languages.ts';
import { browserTimezone } from '../lib/timezone.ts';
import { randomUuid } from '../lib/uuid.ts';
import { announce, byCodeUnits, escapeHtml, formatLogoSrc, hydrateLogos, timeAgo, currentLocale, showToast } from '../lib/dom.ts';
import { holdFocus, noticeDialog } from '../lib/modal.ts';
import { createLaunchView, stageDetail, type LaunchView } from '../lib/launch-view.ts';
import { askHomeInUse, homeInUse, sessionUsing } from '../lib/home-in-use.ts';
import { autoHomeName, bestHome, clusterOf, gpuOf, homeAllowed, nodesFor, type ClusterGpu, type LaunchCluster } from '../lib/homes.ts';
import { gpuChoices, gpuRequest, savedGpu } from '../lib/gpus.ts';
import { readLayout } from '../lib/board-model.ts';
import { fields, isRecord, isTag, listOf, messageOf, recordsOf, stringOr, type Fields } from '../lib/narrow.ts';
import { createBoard, type Dashboard } from './board.ts';
import { attachAdmin } from './board-admin.ts';

const RECENT_MAX = 8;
const SESSIONS_REFRESH_MS = 10000;
const SHOTS_REFRESH_MS = 15000;
// With no pointer, key, or scroll for this long, the page is not being looked at.
const IDLE_MS = 60000;
const PROGRESS_MS = 1000;
const ZOOM_MS = 340;
const ZOOM_EASING = 'cubic-bezier(0.22, 1, 0.36, 1)';
const VANISH_MS = 360;
const SLIDE_MS = 320;
// A launching page that opens after a failure still asks what happened.
const CHANNEL_LINGER_MS = 120000;
const DEFAULT_SEARCH_ENGINE = 'https://google.com/search?q=';
const LOOKS_LIKE_URL = /^(https?:\/\/\S+|[a-z0-9-]+(\.[a-z0-9-]+)+(:\d+)?(\/\S*)?)$/i;
const LAYOUT_KEY = 'home_layout';
// A layout the shell has not confirmed yet, in the page's own storage.
const HELD_LAYOUT_KEY = 'home_layout_held';
// An uploaded background is scaled to fit this and kept under the size, as browser storage is small.
const BG_MAX_EDGE = 1920;
const BG_MAX_BYTES = 1200000;
// Preset colors for a color background; the styles paint gradients out of whichever is chosen.
const SWATCHES = ['#7c6cf0', '#e04fb0', '#3b82f6', '#06b6d4', '#14b8a6', '#22c55e', '#f59e0b', '#ef4444', '#64748b', '#1f2937'];
const STYLES = ['solid', 'glow', 'diagonal', 'aurora', 'vignette'];
// How a picture sits on the page: fill it, fit inside it, stretch to it, or sit at its natural size in the middle.
const FITS = ['cover', 'contain', 'stretch', 'center'];

/** The page's background: the default, a color painted in a style, or an uploaded picture. */
type Background = {
  /** `default`, `color`, or `image`. */
  kind: string;
  color: string;
  style: string;
  /** The picture, as a `data:` address. */
  image: string;
  fit: string;
  /** Pixels. */
  blur: number;
  /** Percent. */
  dim: number;
};

const DEFAULT_BACKGROUND: Background = { kind: 'default', color: '#7c6cf0', style: 'glow', image: '', fit: 'cover', blur: 0, dim: 30 };
// Where the gradients of the first layouts map onto the styles.
const LEGACY_GRADIENTS: Record<string, string | undefined> = { dusk: '#7c6cf0', ocean: '#06b6d4', ember: '#f59e0b', forest: '#22c55e' };

/** How an application is launched; kept per application as the options last used. */
interface LaunchOptions {
  homeDir: string;
  gpu: string | null;
  vpn: unknown;
  vpnEndpoint: unknown;
  where: string;
  language: string;
  waylandMode: boolean;
  room: boolean;
  openFile: boolean;
  newTab: boolean;
}

/** A launch under way: its application, the stage the server last told, and its card's view. */
interface Flight {
  id: string;
  app: Fields;
  stage: string;
  detail: Fields;
  view: LaunchView;
}

/** The signed-in status, with the settings, VPN profiles, and GPUs read as lists. */
type HomeStatus = Fields & { settings: Fields; vpns: Fields[]; gpus: ClusterGpu[] };

const heroInput = $('hero-input', 'input');
const appGrid = $('app-grid');
const sessionsRow = $('sessions-row');
const drawer = $('drawer');
const homeDirSelect = $('homeDirectory', 'select');
const gpuSelect = $('gpuSelect', 'select');
const vpnSelect = $('vpnSelect', 'select');
const vpnEndpointSelect = $('vpnEndpointSelect', 'select');
const whereSelect = $('whereSelect', 'select');
const languageSelect = $('language', 'select');

let t: Translator;
let info: HelloInfo;
let status: HomeStatus = { settings: {}, vpns: [], gpus: [] };
// Whether the status has been read, before which the page has nothing to show.
let statusRead = false;
let apps: Fields[] = [];
let sessions: Fields[] = [];
let homeDirs: string[] = [];
// Whether the server has listed them: without the list, a home the user has would look like one still to be made.
let homesRead = false;
// The latest thumbnail of each session, `{image, taken_at}` by session id, and the sessions being asked for one.
const shots = new Map<unknown, Fields>();
const shotFlights = new Set<unknown>();
let lastActive = Date.now();
// Sessions the server is stopping; their cards take no clicks meanwhile.
const stopping = new Set<unknown>();
// What the user may know of the cluster, or null on a server that is one node.
let cluster: LaunchCluster | null = null;
// The link or file to open, from the shell, the search box, or a drop.
let context: Fields | null = null;
// `{apps: {<id>: options}, recent: [<id>]}`, kept in the shell under `simple_launch_profile`.
let memory: { apps: Fields; recent: unknown[] } = { apps: {}, recent: [] };
// `{hidden: [<id>], background, look, active, boards, own}` (see `board-model.ts`), kept in the shell under `home_layout`.
let layout: Fields = { hidden: [], background: { ...DEFAULT_BACKGROUND }, look: {}, active: '', boards: {}, own: [] };
// The layout's background, read.
let background: Background = { ...DEFAULT_BACKGROUND };
// The dashboard between the search box and the page's end.
let board: Dashboard | null = null;
let activeType = 'all';
/** The brand as the server keeps it, with the wallpaper and the links it puts on the page. */
let brandInfo: Fields | null = null;
let drawerApp: Fields | null = null;
// The tile the launch window opened from, which it folds back into, and the fold under way.
let anchorTile: Element | null = null;
let closing: Animation | null = null;
// What gives the focus back when the launch window or the background's panel closes.
let releaseDrawer = (): void => {};
let releaseCustomize = (): void => {};
const WINDOW_MS = 260;
// Launches in flight, by launch id.
const flights = new Map<string, Flight>();

const notify = (message: string, isError = false): void => showToast(message, isError);
// What the shell answers when it cannot open a tab for a session, in the user's words.
const shellError = (error: unknown): string | undefined => {
  const message = messageOf(error);
  const reasons: Record<string, string | undefined> = { noSessionOrigin: t('popup.status.noSessionOrigin'), oldSessionOrigin: t('popup.status.oldSessionOrigin'), popupBlocked: t('web.home.popupBlocked') };
  return (message === undefined ? undefined : reasons[message]) || message;
};

// --- Data ---------------------------------------------------------------------

/** Take the server's list of the user's home directories, null where it could not be read. */
function takeHomes(answer: unknown): void {
  homesRead = isRecord(answer);
  homeDirs = listOf(fields(answer).home_dirs).filter((dir) => typeof dir === 'string');
}

async function loadAll(): Promise<void> {
  // Started beside the status when the settings the shell saved say they will be wanted; the status has the last word.
  const known = info.config || {};
  const get = (url: string): Promise<unknown> => secureFetch(url, { method: 'GET' }).catch(() => null);
  const early = {
    cluster: known.clustered ? get('/api/cluster') : null,
    homes: fields(known.userSettings).persistent_storage ? get('/api/homedirs') : null,
  };
  const [statusData, appsData, sessionsData] = await Promise.all([
    secureFetch('/api/admin/status', { method: 'POST', body: '{}' }),
    secureFetch('/api/applications', { method: 'POST', body: '{}' }),
    secureFetch('/api/sessions', { method: 'GET' }),
  ]);
  const read = fields(statusData);
  status = { ...read, settings: fields(read.settings), vpns: recordsOf(read.vpns), gpus: recordsOf(read.gpus).map(gpuOf) };
  statusRead = isRecord(read.settings);
  apps = recordsOf(appsData);
  sessions = recordsOf(sessionsData);
  const [mine, homes] = await Promise.all([
    status.clustered ? early.cluster || get('/api/cluster') : null,
    status.settings.persistent_storage ? early.homes || get('/api/homedirs') : null,
  ]);
  cluster = clusterOf(mine);
  takeHomes(homes);
}

async function refreshSessions(): Promise<void> {
  try {
    const fresh = recordsOf(await secureFetch('/api/sessions', { method: 'GET' }));
    // The server drops a session from its list before its container has stopped; its card stays until the stop answers.
    const held = sessions.filter((s) => stopping.has(s.session_id) && !fresh.some((f) => f.session_id === s.session_id));
    sessions = [...fresh, ...held].sort((a, b) => Number(b.created_at) - Number(a.created_at));
    renderSessions();
    renderStatusChips();
  } catch (e) { /* the next round tries again */ }
  // A session new to the list is shown at once; the others wait for the next round.
  refreshShots({ missing: true });
}

/** Whether someone is looking at the page: shown, and used within `IDLE_MS`. */
const looking = (): boolean => !document.hidden && Date.now() - lastActive < IDLE_MS;

/**
 * Ask for the thumbnail of every session, each shown as it arrives; a
 * session without one keeps its logo.
 * @param options `fresh` has the server capture now rather than answer with a recent one; `missing` asks only for the
 *   sessions that have no thumbnail yet.
 */
function refreshShots({ fresh = false, missing = false }: { fresh?: boolean; missing?: boolean } = {}): void {
  const alive = new Set(sessions.map((s) => s.session_id));
  [...shots.keys()].filter((id) => !alive.has(id)).forEach((id) => shots.delete(id));
  sessions.forEach(async ({ session_id: id }) => {
    if (shotFlights.has(id) || (missing && shots.has(id))) return;
    shotFlights.add(id);
    try {
      const shot = fields(await secureFetch(`/api/sessions/${String(id)}/screenshot${fresh ? '?fresh=1' : ''}`, { method: 'GET' }));
      if (shot.image) {
        shots.set(id, shot);
        paintShot(id);
      }
    } catch (e) { /* no desktop to show yet */ }
    shotFlights.delete(id);
  });
}

/** Put a session's latest thumbnail on its card, without redrawing the card. */
function paintShot(id: unknown): void {
  const tile = sessionsRow.querySelector(`[data-session-id="${CSS.escape(String(id))}"]`);
  const shot = shots.get(id);
  if (!tile || !shot) return;
  query(tile, '.preview', 'img').src = String(shot.image);
  tile.classList.add('has-shot');
  if (board) board.live();
}

function saveMemory(): Promise<unknown> {
  return bridge.storageSet({ simple_launch_profile: memory }).catch((e: unknown) => console.warn('Could not save launch options:', e));
}

/** Have the shell keep the layout. What a page sends as it is left may not arrive, so it holds the layout itself until the shell has it. */
function saveLayout(): Promise<unknown> {
  const held = JSON.stringify(layout);
  holdLayout(held);
  return bridge.storageSet({ [LAYOUT_KEY]: layout }).then(() => {
    // One held since, by this page or in another tab, waits for its own answer.
    if (heldLayout() === held) holdLayout(null);
  }, (e: unknown) => console.warn('Could not save the layout:', e));
}

/** The layout held for the shell, as text; null for none, or where the browser gives the page no storage. */
function heldLayout(): string | null {
  try { return localStorage.getItem(HELD_LAYOUT_KEY); } catch (e) { return null; }
}

function holdLayout(text: string | null): void {
  try {
    if (text === null) localStorage.removeItem(HELD_LAYOUT_KEY);
    else localStorage.setItem(HELD_LAYOUT_KEY, text);
  } catch (e) { /* the shell alone keeps it */ }
}

const isFavorite = (app: Fields): boolean => Boolean(board && board.isFavorite(app));
const isHidden = (app: Fields): boolean => listOf(layout.hidden).includes(app.id);

// --- Launch options -----------------------------------------------------------

/** The session locale nearest the browser's, as the launcher has always picked it. */
function defaultLanguage(): string {
  return nearestLanguage(currentLocale());
}

const nodeName = (id: unknown): unknown => {
  const node = cluster && cluster.nodes.find((n) => n.id === id);
  return node ? node.name || node.id : id;
};
const hasStorage = (app: Fields): boolean => Boolean(status.settings.persistent_storage && app.home_directories);
const namedHomes = (): string[] => homeDirs.filter((dir) => dir !== '_sealskin_shared_files' && !dir.startsWith('auto-'));

/** The GPU choices of a launch of `app` where `where` sends it, none when the user may not have one. */
function gpusFor(app: Fields, where = ''): [string, string][] {
  if (!status.settings.gpu) return [];
  return gpuChoices(t, app, status.gpus, cluster, nodesFor(cluster, where));
}

function whereChoices(): string[] {
  if (!cluster) return [];
  return [...cluster.pools.map((pool) => `pool:${pool}`), ...cluster.nodes.filter((node) => node.alive).map((node) => `node:${node.id}`)];
}

/** The options an application launches with: those last used where they still hold, else the defaults. */
function optionsFor(app: Fields): LaunchOptions {
  const saved = fields(memory.apps[String(app.id)]);
  const homes = app.is_meta_app ? [] : namedHomes();
  const savedHome = stringOr(saved.homeDir) ?? '';
  const homeDir = ['auto', 'cleanroom', ...homes].includes(savedHome) ? savedHome : 'auto';
  const vpn = status.vpns.find((v) => v.id === saved.vpn) || null;
  const savedWhere = stringOr(saved.where) ?? '';
  const where = whereChoices().includes(savedWhere) ? savedWhere : '';
  const gpu = savedGpu(stringOr(saved.gpu) ?? null, cluster);
  const savedLanguage = stringOr(saved.language) ?? '';
  return {
    homeDir: hasStorage(app) ? homeDir : 'cleanroom',
    gpu: gpusFor(app, where).some(([value]) => value === gpu) ? gpu : null,
    vpn: vpn ? vpn.id : null,
    vpnEndpoint: vpn && recordsOf(vpn.endpoints).some((e) => e.id === saved.vpnEndpoint) ? saved.vpnEndpoint : null,
    where,
    language: Object.values(supportedLangs).includes(savedLanguage) ? savedLanguage : defaultLanguage(),
    waylandMode: saved.waylandMode !== false,
    room: Boolean(saved.room),
    openFile: saved.openFile !== false,
    newTab: Boolean(saved.newTab),
  };
}

/**
 * The application's address with `options`, which opens the same session
 * again: `home` names the storage (`auto` is left out, being the default),
 * `room` marks a collaborative session, and the rest say how a new one
 * starts.
 * @param app The application.
 * @param options See `optionsFor`.
 * @returns An absolute URL.
 */
function addressFor(app: Fields, options: LaunchOptions): string {
  const query = new URLSearchParams();
  if (hasStorage(app) && options.homeDir && options.homeDir !== 'auto') query.set('home', options.homeDir);
  if (options.gpu) query.set('gpu', options.gpu);
  if (options.vpn) query.set('vpn', String(options.vpn));
  if (options.vpn && options.vpnEndpoint) query.set('vpn_endpoint', String(options.vpnEndpoint));
  if (options.room) query.set('room', '1');
  if (options.language && options.language !== defaultLanguage()) query.set('lang', options.language);
  if (!options.waylandMode) query.set('wayland', '0');
  if (options.where) query.set('where', options.where);
  const search = query.toString();
  return `${location.origin}/app/${encodeURIComponent(String(app.id))}/${search ? `?${search}` : ''}`;
}

// --- Rendering ----------------------------------------------------------------

function renderStatusChips(): void {
  const chips: [string, string][] = [];
  const allowance = isRecord(status.allowance) ? status.allowance : null;
  if (allowance) {
    chips.push([t('web.home.allowance'), t('web.home.allowanceValue', {
      used: Number(allowance.used).toFixed(1), hours: allowance.hours, period: t(`options.periods.${String(allowance.period)}`).toLowerCase(),
    })]);
  }
  const limit = cluster ? cluster.session_limit : status.settings.session_limit;
  // As a comparison with a number reads it: null is no limit at all, and undefined fails.
  if (Number(limit) >= 0) chips.push([t('common.sessions'), `${sessions.length} / ${String(limit)}`]);
  $('status-chips').innerHTML = chips
    .map(([label, value]) => `<div class="stat-chip"><small>${escapeHtml(label)}</small><strong>${escapeHtml(value)}</strong></div>`)
    .join('');
}

function stageText(flight: Flight): string {
  if (flight.stage === 'uploading') return t('web.launch.uploading', { done: flight.detail.done || 0, total: flight.detail.total || 0 });
  const key = `web.launch.stages.${flight.stage}`;
  const text = t(key, { node: flight.detail.node || '' });
  return text === key ? t('web.launch.stages.requesting') : text;
}

// Stand-ins for the parts of the launching page a card does not show.
const spares = new Map<string, HTMLElement>();

/** A lookup of the launching page's parts inside a launch's card, for its `createLaunchView`. */
function partsOf(launchId: string): (name: string) => HTMLElement {
  return (name) => {
    const part = sessionsRow.querySelector(`[data-flight="${launchId}"] [data-part="${name}"]`);
    if (part instanceof HTMLElement) return part;
    const spare = spares.get(name) ?? document.createElement('span');
    spares.set(name, spare);
    return spare;
  };
}

function launchingCard(flight: Flight): string {
  return `
        <div class="session-tile launching" data-key="flight:${flight.id}" data-flight="${flight.id}">
            <div class="launch-card">
                <div class="launch-head">
                    <img class="logo" data-logo-src="${escapeHtml(flight.app.logo)}" src="icons/icon128.png" alt="">
                    <div class="session-info">
                        <div class="name">${escapeHtml(flight.app.name)}</div>
                        <div class="meta" data-part="node" hidden></div>
                    </div>
                    <span class="meta elapsed" data-part="elapsed"></span>
                </div>
                <p class="stage" data-part="stage"></p>
                <p class="meta hint" data-part="hint" hidden></p>
                <ol class="steps" data-part="steps"></ol>
            </div>
        </div>`;
}

function sessionMeta(s: Fields): string {
  const meta: unknown[] = [t('web.home.started', { when: timeAgo(Number(s.created_at), t) })];
  if (cluster && s.node) meta.push(s.node);
  if (isRecord(s.launch_context)) meta.push(s.launch_context.value);
  return meta.join(' · ');
}

function sessionCard(s: Fields): string {
  const badges = [];
  if (s.is_collaboration) badges.push(`<span class="badge"><i class="fas fa-users"></i>${escapeHtml(t('web.home.room'))}</span>`);
  if (s.gpu) badges.push(`<span class="badge"><i class="fas fa-microchip"></i>${escapeHtml(t('common.gpu'))}</span>`);
  if (s.vpn) badges.push(`<span class="badge" title="${escapeHtml(s.vpn)}"><i class="fas fa-shield-alt"></i>${escapeHtml(s.vpn)}</span>`);
  if (s.home) badges.push(`<span class="badge" title="${escapeHtml(s.home)}"><i class="fas fa-hdd"></i>${escapeHtml(s.home)}</span>`);
  const meta = sessionMeta(s);
  const shot = shots.get(s.session_id);
  return `
        <div class="session-tile${shot ? ' has-shot' : ''}" data-key="${escapeHtml(s.session_id)}" data-session-id="${escapeHtml(s.session_id)}">
            <button type="button" class="shot" data-action="open" title="${escapeHtml(t('common.open'))}" aria-label="${escapeHtml(`${t('common.open')}: ${String(s.app_name)}`)}">
                <img class="preview"${shot ? ` src="${String(shot.image)}"` : ''} alt="">
                <img class="logo" data-logo-src="${escapeHtml(s.app_logo)}" src="icons/icon128.png" alt="">
                <span class="play"><i class="fas fa-play"></i></span>
            </button>
            <div class="session-foot">
                <div class="session-info">
                    <div class="name">${escapeHtml(s.app_name)}</div>
                    <div class="meta" title="${escapeHtml(meta)}">${escapeHtml(meta)}</div>
                    ${badges.length ? `<div class="badges">${badges.join('')}</div>` : ''}
                </div>
                <div class="session-actions">
                    <button type="button" class="primary" data-action="open">${escapeHtml(t('common.open'))}</button>
                    <button type="button" class="secondary" data-action="stop" title="${escapeHtml(t('common.stop'))}"><i class="fas fa-stop"></i></button>
                </div>
            </div>
        </div>`;
}

/**
 * Draw the launches under way and the running sessions as cards, keeping
 * the cards already there: a card redrawn would lose its picture for a
 * moment and rise in again, so a known one only has its words brought up
 * to date, and a card is moved only when its place changed.
 */
function renderSessions(): void {
  const cards: [unknown, Flight | null, Fields | null][] = [
    ...[...flights.values()].map((flight): [unknown, Flight | null, Fields | null] => [`flight:${flight.id}`, flight, null]),
    ...sessions.map((s): [unknown, Flight | null, Fields | null] => [s.session_id, null, s]),
  ];
  const kept = new Map<unknown, HTMLElement>(queryAll(sessionsRow, ':scope > *').map((tile) => [tile.dataset.key, tile]));
  const template = document.createElement('template');
  cards.forEach(([key, flight, session], index) => {
    let tile = kept.get(key);
    if (tile) {
      kept.delete(key);
      if (session) {
        const meta = query(tile, '.session-info .meta');
        meta.textContent = sessionMeta(session);
        meta.title = meta.textContent;
      }
    } else {
      template.innerHTML = (flight ? launchingCard(flight) : sessionCard(session ?? {})).trim();
      const made = template.content.firstElementChild;
      if (!(made instanceof HTMLElement)) return;
      tile = made;
      hydrateLogos(tile);
    }
    if (sessionsRow.children[index] !== tile) sessionsRow.insertBefore(tile, sessionsRow.children[index] || null);
    if (flight && flight.view) showFlight(flight);
  });
  kept.forEach((tile) => tile.remove());
  $('sessions-section').hidden = cards.length === 0;
  if (board) board.live();
}

/** The applications the search, the chips, and what is being opened leave, recent ones first. */
function visibleApps(): Fields[] {
  let list = apps;
  const filename = context ? String(context.filename || '') : '';
  if (context && context.action === 'url') {
    list = list.filter((app) => app.url_support);
  } else if (filename.includes('.')) {
    const extension = (filename.split('.').pop() ?? '').toLowerCase();
    const matching = list.filter((app) => listOf(app.extensions).includes(extension));
    if (matching.length) list = matching;
  }
  const term = context && context.typed ? '' : heroInput.value.trim().toLowerCase();
  if (term) list = list.filter((app) => String(app.name).toLowerCase().includes(term));
  // Hidden applications show under their own chip alone, or when searched for by name.
  if (activeType === 'hidden') list = list.filter(isHidden);
  else if (!term) list = list.filter((app) => !isHidden(app));
  if (activeType === 'recent') list = list.filter((app) => memory.recent.includes(app.id));
  else if (activeType !== 'all' && activeType !== 'hidden') list = list.filter((app) => (app.type || '') === activeType);
  const rank = (app: Fields): number => {
    const at = memory.recent.indexOf(app.id);
    return at < 0 ? RECENT_MAX : at;
  };
  return [...list].sort((a, b) => rank(a) - rank(b) || String(a.name).localeCompare(String(b.name)));
}

function renderTypeChips(): void {
  const types = [...new Set(apps.map((app) => String(app.type || '')))].sort(byCodeUnits);
  const chips: [string, string][] = [['all', t('web.home.typeAll')]];
  if (memory.recent.some((id) => apps.some((app) => app.id === id))) chips.push(['recent', t('web.home.typeRecent')]);
  // One kind of application needs no filter.
  if (types.length > 1) types.forEach((type) => chips.push([type, type || t('web.home.typeOther')]));
  if (apps.some(isHidden)) chips.push(['hidden', t('web.home.typeHidden')]);
  if (!chips.some(([value]) => value === activeType)) activeType = 'all';
  $('type-chips').innerHTML = chips.length > 1
    ? chips.map(([value, label]) => `<button type="button" class="secondary${value === activeType ? ' active' : ''}" data-type="${escapeHtml(value)}">${escapeHtml(label)}</button>`).join('')
    : '';
}

/** Whether a value is a launch under way, as the dashboard hands one back. */
const isFlight = (value: unknown): value is Flight => [...flights.values()].some((flight) => flight === value);
const busyFlights = (): Map<unknown, unknown> => new Map([...flights.values()].map((flight) => [flight.app.id, flight]));

/** An application's tile: a click opens its launch options, the play button in its corner launches at once. */
function tileHtml(app: Fields, flight: unknown): string {
  return `
        <div class="app-tile${flight ? ' busy' : ''}${isFavorite(app) ? ' favorite' : ''}" role="button" tabindex="0" data-app="${escapeHtml(app.id)}" title="${escapeHtml(t('web.home.options'))}">
            <img data-logo-src="${escapeHtml(app.logo)}" src="icons/icon128.png" alt="" draggable="false">
            <span class="name">${escapeHtml(app.name)}</span>
            <span class="stage">${isFlight(flight) ? `<span class="inline-spinner"></span>${escapeHtml(stageText(flight))}` : ''}</span>
            <button type="button" class="primary quick" title="${escapeHtml(t('web.home.quickLaunch'))}" aria-label="${escapeHtml(`${t('web.home.quickLaunch')}: ${String(app.name)}`)}"><i class="fas fa-play"></i></button>
        </div>`;
}

function renderApps(): void {
  const list = visibleApps();
  const busy = busyFlights();
  // The tiles are drawn anew under the keyboard's focus, which goes to the one that takes its tile's place.
  const focused = document.activeElement;
  const at = focused && appGrid.contains(focused) ? focused.closest('.app-tile') : null;
  appGrid.innerHTML = list.map((app) => tileHtml(app, busy.get(app.id))).join('');
  if (at instanceof HTMLElement) {
    const again = appGrid.querySelector(`.app-tile[data-app="${CSS.escape(at.dataset.app ?? '')}"]${focused === at ? '' : ' .quick'}`);
    if (again instanceof HTMLElement) again.focus({ preventScroll: true });
  }
  hydrateLogos(appGrid);
  if (board) board.syncApps();
  // A dashboard without the catalog shows it while something is searched for or being opened.
  const searching = Boolean(heroInput.value.trim() || context);
  $('apps-section').hidden = $('apps-section').dataset.transient === 'true' && !searching;
  const empty = list.length === 0;
  $('apps-empty').hidden = !empty;
  if (empty) {
    const none = apps.length === 0;
    $('apps-empty-text').textContent = t(none ? (status.is_admin ? 'web.home.noAppsAdmin' : 'web.home.noApps') : 'web.home.noMatch');
    $('apps-empty-admin').hidden = !(none && status.is_admin);
  }
}

function renderSkeleton(): void {
  appGrid.innerHTML = Array.from({ length: 12 }, () => '<div class="app-tile skeleton"><div class="bone icon"></div><div class="bone line"></div></div>').join('');
}

/** Show a launch's stage where its tile and its card are, without redrawing either. */
function showFlight(flight: Flight): void {
  const text = stageText(flight);
  flight.view.show(flight.stage, stageDetail(flight.detail), text);
  document.querySelectorAll(`.app-tile[data-app="${CSS.escape(String(flight.app.id))}"] .stage`).forEach((stage) => {
    stage.innerHTML = `<span class="inline-spinner"></span>${escapeHtml(text)}`;
  });
}

function renderContext(): void {
  const bar = $('context-bar');
  bar.hidden = !context;
  if (!context) return;
  const isUrl = context.action === 'url';
  $('context-icon').className = `fas ${isUrl ? 'fa-link' : 'fa-file-alt'}`;
  $('context-text').textContent = isUrl
    ? t('web.home.openingUrl', { url: context.targetUrl })
    : t('web.home.openingFile', { filename: context.filename || '' });
}

function setContext(next: Fields | null): void {
  context = next;
  renderContext();
  renderApps();
}

// --- Launch panel -------------------------------------------------------------

function fillSelect(select: HTMLSelectElement, choices: [unknown, unknown, unknown?][], value: string): void {
  select.innerHTML = choices.map(([choice, label, disabled]) => `<option value="${escapeHtml(choice)}"${disabled ? ' disabled' : ''}>${escapeHtml(label)}</option>`).join('');
  select.value = value;
}

/**
 * Offer the homes a launch of `app` can use where the Where field sends it,
 * the others grayed out, and select `wanted` or the next best.
 * @param app The application.
 * @param wanted The home to select if it is allowed.
 */
function fillHomes(app: Fields, wanted: string): void {
  const nodes = nodesFor(cluster, whereSelect.value);
  const autoName = autoHomeName(String(app.name), homeDirs);
  const allowed = (choice: string): boolean => homeAllowed(cluster, nodes, choice, autoName);
  // In a cluster each home is named with the node that holds it.
  const held = (dir: string): string => (cluster && cluster.homes[dir] ? ` (${String(nodeName(cluster.homes[dir]))})` : '');
  const homes = app.is_meta_app ? [] : namedHomes();
  const saved = stringOr(fields(memory.apps[String(app.id)]).homeDir);
  fillSelect(homeDirSelect, [
    ['auto', t('popup.launchView.autoHome') + (cluster && cluster.homes[autoName] ? held(autoName) : ''), !allowed('auto')],
    ['cleanroom', t('popup.launchView.cleanroom')],
    ...homes.map((dir): [unknown, unknown, unknown] => [dir, dir + held(dir), !allowed(dir)]),
  ], bestHome(allowed, wanted, saved) ?? '');
}

const isSheet = (): boolean => matchMedia('(max-width: 700px)').matches;

/** Center the launch window; on a narrow window it is a sheet, which the stylesheet places. */
function placeDrawer(): void {
  if (isSheet()) {
    drawer.style.cssText = '';
    return;
  }
  const left = Math.max(12, (innerWidth - drawer.offsetWidth) / 2);
  const top = Math.max(12, (innerHeight - drawer.offsetHeight) / 2);
  drawer.style.cssText = `left: ${left}px; top: ${top}px;`;
}

/**
 * The transform that puts the launch window where its tile is, at the
 * tile's size, so it can unfold from there and fold back.
 * @returns The transform; none without a tile, or as a sheet.
 */
function foldedTransform(): string | null {
  if (!anchorTile || isSheet() || reducedMotion()) return null;
  const tile = anchorTile.getBoundingClientRect();
  const win = drawer.getBoundingClientRect();
  const dx = tile.left + tile.width / 2 - (win.left + win.width / 2);
  const dy = tile.top + tile.height / 2 - (win.top + win.height / 2);
  return `translate(${dx}px, ${dy}px) scale(${tile.width / win.width}, ${tile.height / win.height})`;
}

/** Show the launch panel's favorite and hidden state for its application. */
function showPlacement(app: Fields): void {
  const favorite = isFavorite(app);
  // A locked dashboard takes no favorites.
  $('favorite-btn').hidden = !(board && board.canCustomize());
  $('favorite-btn').title = t(favorite ? 'web.home.removeFavorite' : 'web.home.addFavorite');
  $('favorite-btn').classList.toggle('active', favorite);
  query($('favorite-btn'), 'i').className = favorite ? 'fas fa-star' : 'far fa-star';
  const hidden = isHidden(app);
  $('hide-btn').title = t(hidden ? 'web.home.showApp' : 'web.home.hideApp');
  query($('hide-btn'), 'i').className = hidden ? 'fas fa-eye' : 'fas fa-eye-slash';
}

function openDrawer(app: Fields, anchor: Element | null = null): void {
  // Opened again while folding away, the window stays and takes the new application.
  if (closing) {
    closing.cancel();
    closing = null;
  }
  drawerApp = app;
  anchorTile = anchor;
  const options = optionsFor(app);
  $('drawer-name').textContent = String(app.name);
  $('drawer-context').textContent = context ? $('context-text').textContent : '';
  $('drawer-logo', 'img').src = 'icons/icon128.png';
  void formatLogoSrc(stringOr(app.logo)).then((src) => { if (drawerApp === app) $('drawer-logo', 'img').src = src; });

  fillSelect(whereSelect, [
    ['', t('popup.launchView.whereAuto')],
    ...(cluster ? cluster.pools.map((pool): [unknown, unknown] => [`pool:${pool}`, t('web.home.wherePool', { pool })]) : []),
    ...(cluster ? cluster.nodes.filter((node) => node.alive).map((node): [unknown, unknown] => [`node:${node.id}`, node.name || node.id]) : []),
  ], options.where);
  $('where-form-group').hidden = !cluster;
  fillHomes(app, options.homeDir);
  $('homedir-form-group').hidden = !hasStorage(app);

  fillGpus(app, options.gpu || '');

  const vpns = status.vpns;
  fillSelect(vpnSelect, [['', t('web.home.noVpn')], ...vpns.map((vpn): [unknown, unknown] => [vpn.id, vpn.name])], String(options.vpn || ''));
  $('vpn-form-group').hidden = vpns.length === 0;
  fillVpnEndpoints(options.vpnEndpoint);

  languageSelect.value = options.language;
  $('collaborationMode', 'input').checked = options.room;
  $('waylandMode', 'input').checked = options.waylandMode;
  $('openInTab', 'input').checked = options.newTab;
  $('openFileOnLaunch', 'input').checked = options.openFile;
  $('open-file-group').hidden = !(context && context.action === 'file');

  showPlacement(app);
  drawer.hidden = false;
  $('drawer-backdrop').hidden = false;
  placeDrawer();
  // The window unfolds from its tile, as a desktop opens an application.
  const folded = foldedTransform();
  if (folded) {
    drawer.animate(
      [{ transform: folded, opacity: 0.3 }, { transform: 'none', opacity: 1 }],
      { duration: WINDOW_MS, easing: ZOOM_EASING },
    );
  }
  releaseDrawer();
  releaseDrawer = holdFocus(drawer, closeDrawer, $('launch-btn'));
}

/** Close the launch window, folding it back into its tile when it came from one. */
function closeDrawer(): void {
  if (drawer.hidden || closing) return;
  const folded = foldedTransform();
  const app = drawerApp;
  drawerApp = null;
  anchorTile = null;
  releaseDrawer();
  const done = (): void => {
    drawer.hidden = true;
    $('drawer-backdrop').hidden = true;
    closing = null;
  };
  if (!folded || !app) {
    done();
    return;
  }
  const fold = drawer.animate(
    [{ transform: 'none', opacity: 1 }, { transform: folded, opacity: 0 }],
    { duration: WINDOW_MS * 0.8, easing: 'cubic-bezier(0.4, 0, 1, 1)', fill: 'forwards' },
  );
  closing = fold;
  void fold.finished.catch(() => {}).then(() => {
    fold.cancel();
    done();
  });
}

/** Star or unstar the panel's application; a new favorite takes the first free place of the dashboard. */
async function toggleFavorite(): Promise<void> {
  const app = drawerApp;
  if (!app || !board) return;
  await board.toggleFavorite(app);
  showPlacement(app);
}

/** Hide the panel's application from the grid, or show it again. */
async function toggleHidden(): Promise<void> {
  const app = drawerApp;
  if (!app) return;
  const hidden = listOf(layout.hidden);
  layout.hidden = isHidden(app) ? hidden.filter((id) => id !== app.id) : [...hidden, app.id];
  closeDrawer();
  renderTypeChips();
  renderApps();
  await saveLayout();
}

// --- Background --------------------------------------------------------------

/**
 * A background as kept, whatever layout it was kept by: the first layouts
 * had named gradients and a picture by address, which become a color style
 * and nothing. A picture is only ever one the user uploaded.
 * @param kept The background as kept.
 * @returns The background.
 */
function normalizeBackground(kept: Fields = {}): Background {
  const bg = { ...DEFAULT_BACKGROUND };
  const legacy = LEGACY_GRADIENTS[String(kept.value)];
  const text = (value: unknown): string => (value === undefined || value === null ? '' : String(value));
  if (kept.kind === 'gradient' && legacy) Object.assign(bg, { kind: 'color', color: legacy, style: 'diagonal' });
  else if (kept.kind === 'color') Object.assign(bg, { kind: 'color', color: text(kept.color || kept.value), style: text(kept.style) });
  else if (kept.kind === 'image') Object.assign(bg, { kind: 'image', image: text(kept.image || kept.value), fit: text(kept.fit) });
  if (!/^#[0-9a-f]{6}$/i.test(bg.color || '')) bg.color = DEFAULT_BACKGROUND.color;
  if (!STYLES.includes(bg.style)) bg.style = DEFAULT_BACKGROUND.style;
  if (!FITS.includes(bg.fit)) bg.fit = DEFAULT_BACKGROUND.fit;
  if (!/^data:image\//.test(bg.image || '')) bg.image = '';
  if (bg.kind === 'image' && !bg.image) bg.kind = 'default';
  bg.blur = Math.min(24, Math.max(0, Number(kept.blur) || 0));
  bg.dim = Math.min(90, Math.max(0, Number.isFinite(Number(kept.dim)) ? Number(kept.dim) : DEFAULT_BACKGROUND.dim));
  return bg;
}

/**
 * The background the page shows: the brand's wallpaper where it is forced
 * or where the user kept the default, the user's own otherwise.
 * @returns The background.
 */
function shownBackground(): Fields {
  const wall = brandInfo && brandInfo.wallpaper;
  if (brandInfo && wall && (brandInfo.wallpaper_forced || background.kind === 'default')) {
    return { kind: 'image', image: fields(wall).url, fit: brandInfo.wallpaper_fit, blur: brandInfo.wallpaper_blur, dim: brandInfo.wallpaper_dim, color: background.color };
  }
  return background;
}

/** Paint the chosen background behind the page, and show the choice in the panel. */
function applyBackground(): void {
  const shown = shownBackground();
  const backdrop = $('backdrop');
  const paint = shown.kind === 'color' ? `paint style-${String(shown.style)}` : shown.kind === 'image' ? `picture fit-${String(shown.fit)}` : '';
  backdrop.className = paint;
  backdrop.style.setProperty('--bg-color', String(shown.color));
  backdrop.style.backgroundImage = shown.kind === 'image' ? `url("${String(shown.image)}")` : '';
  backdrop.style.setProperty('--bg-blur', `${shown.kind === 'image' ? String(shown.blur) : 0}px`);
  backdrop.style.setProperty('--bg-dim', String(shown.kind === 'default' ? 0 : Number(shown.dim) / 100));
  document.body.classList.toggle('has-backdrop', shown.kind !== 'default');
  document.body.classList.toggle('has-picture', shown.kind === 'image');
  showBackgroundChoice();
}

/** Show the user's own choice in the panel; with the default background nothing on it is marked chosen. */
function showBackgroundChoice(): void {
  const bg = background;
  // The panel opens on the color tab.
  const tab = bg.kind === 'image' ? 'image' : 'color';
  queryAll($('bg-kinds'), 'button').forEach((button) => button.classList.toggle('active', button.dataset.kind === tab));
  $('bg-color-group').hidden = tab !== 'color';
  $('bg-image-group').hidden = tab !== 'image';
  $('bg-dim-group').hidden = bg.kind === 'default';
  const preset = SWATCHES.includes(bg.color.toLowerCase());
  queryAll($('bg-swatches'), '.swatch').forEach((swatch) => {
    swatch.classList.toggle('active', bg.kind === 'color' && (swatch.dataset.color ? swatch.dataset.color === bg.color.toLowerCase() : !preset));
  });
  $('bg-color', 'input').value = bg.color;
  $('bg-styles').style.setProperty('--bg-color', bg.color);
  queryAll($('bg-styles'), '.bg-choice').forEach((choice) => choice.classList.toggle('active', bg.kind === 'color' && choice.dataset.style === bg.style));
  const preview = $('bg-preview');
  preview.className = `bg-preview${bg.image ? ` picture fit-${bg.fit}` : ''}`;
  preview.style.backgroundImage = bg.image ? `url("${bg.image}")` : '';
  queryAll($('bg-fits'), 'button').forEach((button) => button.classList.toggle('active', button.dataset.fit === bg.fit));
  $('bg-blur', 'input').value = String(bg.blur);
  $('bg-blur-value', 'output').value = `${bg.blur}px`;
  $('bg-dim', 'input').value = String(bg.dim);
  $('bg-dim-value', 'output').value = `${bg.dim}%`;
}

/**
 * Keep a background as the layout's.
 * @param next The background, read.
 */
function keepBackground(next: Background): void {
  background = next;
  layout.background = next;
}

async function setBackground(change: Fields): Promise<void> {
  keepBackground(normalizeBackground({ ...background, ...change }));
  applyBackground();
  await saveLayout();
}

/**
 * Scale a picked picture to fit `BG_MAX_EDGE` and encode it small enough
 * for browser storage, or throw.
 * @param file The picture.
 * @returns A data URL.
 * @throws Error Where no quality fits the size.
 */
async function pictureData(file: File): Promise<string> {
  const bitmap = await createImageBitmap(file);
  const scale = Math.min(1, BG_MAX_EDGE / Math.max(bitmap.width, bitmap.height));
  const canvas = document.createElement('canvas');
  canvas.width = Math.round(bitmap.width * scale);
  canvas.height = Math.round(bitmap.height * scale);
  canvas.getContext('2d')?.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
  bitmap.close();
  for (const quality of [0.85, 0.7, 0.55, 0.4]) {
    const data = canvas.toDataURL('image/jpeg', quality);
    if (data.length <= BG_MAX_BYTES) return data;
  }
  throw new Error(t('web.home.pictureTooLarge'));
}

/** Show one of the panel's tabs without changing the background. */
function showTab(tab: string): void {
  queryAll($('bg-kinds'), 'button').forEach((button) => button.classList.toggle('active', button.dataset.kind === tab));
  $('bg-color-group').hidden = tab !== 'color';
  $('bg-image-group').hidden = tab !== 'image';
}

function openCustomize(): void {
  applyBackground();
  $('customize').hidden = false;
  $('customize-backdrop').hidden = false;
  releaseCustomize = holdFocus($('customize'), closeCustomize);
}

function closeCustomize(): void {
  $('customize').hidden = true;
  $('customize-backdrop').hidden = true;
  releaseCustomize();
}

function bindCustomize(): void {
  $('customize-button').addEventListener('click', openCustomize);
  $('customize-close').addEventListener('click', closeCustomize);
  $('customize-backdrop').addEventListener('click', closeCustomize);
  const swatches = $('bg-swatches');
  swatches.append(...SWATCHES.map((color) => {
    const swatch = document.createElement('button');
    swatch.type = 'button';
    swatch.className = 'swatch';
    swatch.dataset.color = color;
    swatch.title = color;
    swatch.style.setProperty('--swatch', color);
    return swatch;
  }));
  $('bg-kinds').addEventListener('click', (event) => {
    const button = closestTo(event, 'button[data-kind]');
    if (!button) return;
    // The tabs show what can be chosen; the background changes with a choice on them, or at once for a picture already uploaded.
    if (button.dataset.kind === 'image' && !background.image) $('bg-file').click();
    else if (button.dataset.kind === 'image') void setBackground({ kind: 'image' });
    else if (background.kind === 'image') showTab('color');
  });
  swatches.addEventListener('click', (event) => {
    const swatch = closestTo(event, 'button.swatch');
    if (swatch) void setBackground({ kind: 'color', color: swatch.dataset.color });
  });
  const color = $('bg-color', 'input');
  color.addEventListener('input', () => setBackground({ kind: 'color', color: color.value }));
  $('bg-styles').addEventListener('click', (event) => {
    const choice = closestTo(event, 'button[data-style]');
    if (choice) void setBackground({ kind: 'color', style: choice.dataset.style });
  });
  $('bg-pick').addEventListener('click', () => $('bg-file').click());
  $('bg-fits').addEventListener('click', (event) => {
    const button = closestTo(event, 'button[data-fit]');
    if (button) void setBackground({ fit: button.dataset.fit });
  });
  const picker = $('bg-file', 'input');
  picker.addEventListener('change', async () => {
    const file = picker.files ? picker.files[0] : undefined;
    picker.value = '';
    if (!file) return;
    try {
      await setBackground({ kind: 'image', image: await pictureData(file) });
    } catch (error) {
      notify(messageOf(error) ?? '', true);
    }
  });
  const blur = $('bg-blur', 'input');
  blur.addEventListener('input', () => setBackground({ blur: Number(blur.value) }));
  const dim = $('bg-dim', 'input');
  dim.addEventListener('input', () => setBackground({ dim: Number(dim.value) }));
  $('customize-reset').addEventListener('click', () => setBackground({ ...DEFAULT_BACKGROUND }));
}

/** Offer the GPUs a launch of `app` can use where the Where field sends it, keeping `chosen` where it still can. */
function fillGpus(app: Fields, chosen: string): void {
  const gpus = gpusFor(app, whereSelect.value);
  fillSelect(gpuSelect, [['', t('popup.launchView.noGpu')], ...gpus], gpus.some(([value]) => value === chosen) ? chosen : '');
  $('gpu-form-group').hidden = gpus.length === 0;
}

/** Offer the endpoints the chosen VPN publishes; the field shows when there is a choice to make. */
function fillVpnEndpoints(chosen: unknown = null): void {
  const vpn = status.vpns.find((v) => v.id === vpnSelect.value);
  const endpoints = vpn ? recordsOf(vpn.endpoints) : [];
  const kept = chosen && endpoints.some((e) => e.id === chosen) ? chosen : (endpoints[0] ? endpoints[0].id : '');
  fillSelect(vpnEndpointSelect, endpoints.map((e): [unknown, unknown] => [e.id, e.label]), String(kept));
  $('vpn-endpoint-form-group').hidden = endpoints.length < 2;
}

function drawerOptions(): LaunchOptions {
  return {
    homeDir: $('homedir-form-group').hidden ? 'cleanroom' : homeDirSelect.value,
    gpu: $('gpu-form-group').hidden ? null : gpuSelect.value || null,
    vpn: $('vpn-form-group').hidden ? null : vpnSelect.value || null,
    vpnEndpoint: $('vpn-form-group').hidden || !vpnSelect.value ? null : vpnEndpointSelect.value || null,
    where: whereSelect.value,
    language: languageSelect.value,
    waylandMode: $('waylandMode', 'input').checked,
    room: $('collaborationMode', 'input').checked,
    openFile: $('openFileOnLaunch', 'input').checked,
    newTab: $('openInTab', 'input').checked,
  };
}

// --- Launching ----------------------------------------------------------------

/**
 * Upload the file being opened, its progress shown as the launch's.
 * @param opening The file, from a drop, the picker, or the shell.
 * @param progress Told of each chunk sent.
 * @returns The upload as the server's routes take one.
 * @throws Error Where the shell hands over no file, or the upload fails.
 */
async function uploadOpened(opening: Fields, progress: (done: number, total: number) => void): Promise<{ filename: string; upload_id: unknown; total_chunks: number }> {
  const blob = await getContextBlob({ file: opening.file instanceof Blob ? opening.file : undefined, targetUrl: stringOr(opening.targetUrl) });
  if (!(blob instanceof Blob)) throw new Error('The shell handed over no file.');
  const filename = String(opening.filename || 'uploaded.file');
  const { uploadId, totalChunks } = await uploadInChunks(blob, filename, { onProgress: progress });
  return { filename, upload_id: uploadId, total_chunks: totalChunks };
}

/**
 * Hand what is being opened to a session that already runs.
 * @param session The session.
 * @param opening The link or file.
 * @param flight The launch it takes the place of, whose card shows an upload.
 * @returns Whether it was handed over: false for a file of the shared files, which every session has.
 * @throws Error Where the session did not take it, its application opening no addresses among the reasons.
 */
async function handToSession(session: Fields, opening: Fields, flight: Flight): Promise<boolean> {
  const at = `/api/sessions/${String(session.session_id)}`;
  if (opening.action === 'url') {
    await secureFetch(`${at}/open_url`, { method: 'POST', body: JSON.stringify({ url: opening.targetUrl }) });
    return true;
  }
  if (opening.action !== 'file') return false;
  const upload = await uploadOpened(opening, (done, total) => {
    Object.assign(flight, { stage: 'uploading', detail: { done, total } });
    showFlight(flight);
  });
  await secureFetch(`${at}/send_file`, { method: 'POST', body: JSON.stringify(upload) }, { timeout: 0 });
  return true;
}

/**
 * Launch an application with what is being opened, if anything. The web
 * app goes to the session once it runs; for a session in a new tab, the
 * tab is taken first, at the click, and its launching page then follows the
 * server's progress, and is told here of a failure the server never saw.
 * A home directory in use is asked about first.
 * @param app The application.
 * @param options See `optionsFor`.
 * @param remembered The options kept as those last used, where they are not the ones launched with.
 */
async function launch(app: Fields, options: LaunchOptions, remembered = options): Promise<void> {
  const id = randomUuid();
  const opening = context;
  const typed = heroInput.value;
  // Under way from the click on, whatever is still asked before it: its tile is busy, so a second click starts nothing.
  const flight: Flight = { id, app, stage: 'requesting', detail: {}, view: createLaunchView(t, partsOf(id)) };
  flights.set(id, flight);
  heroInput.value = '';
  if (opening) setContext(null);
  else renderApps();
  renderSessions();
  const giveUp = (): void => {
    flights.delete(id);
    // What was typed and what was being opened are still there to try again.
    if (!heroInput.value) heroInput.value = typed;
    if (opening && !context) setContext(opening);
    else renderApps();
    renderSessions();
  };

  if (options.homeDir === 'auto' && !homesRead && !app.is_meta_app) {
    try {
      takeHomes(await secureFetch('/api/homedirs', { method: 'GET' }));
    } catch (error) {
      giveUp();
      notify(t('popup.status.error', { message: messageOf(error) }), true);
      return;
    }
  }
  const home = options.homeDir === 'auto' ? autoHomeName(String(app.name), homeDirs) : options.homeDir;
  const using = await homeInUse(home, () => sessionUsing(sessions.filter((s) => !stopping.has(s.session_id)), home, app), refreshSessions, options.newTab);
  const choice = using ? await askHomeInUse(t, using) : 'launch';
  if (choice !== 'launch') {
    let handed = false;
    try {
      if (using && choice === 'open' && opening) handed = await handToSession(using, opening, flight);
    } catch (error) {
      // The session's page would take the message and what was being opened away with this one.
      giveUp();
      notify(t('popup.status.error', { message: messageOf(error) }), true);
      return;
    }
    if (handed) {
      flights.delete(id);
      renderApps();
      renderSessions();
    } else giveUp();
    if (using && choice === 'open') void openSession(using, sessionsRow.querySelector(`[data-session-id="${CSS.escape(String(using.session_id))}"]`));
    return;
  }
  if (options.newTab) {
    try {
      await request('reserveTab', { reserve: true, launch: { id, app: app.name, logo: app.logo || '', room: options.room } });
    } catch (error) {
      giveUp();
      notify(shellError(error) ?? '', true);
      return;
    }
  } else if (info.shell === 'web' && status.session_isolation) {
    try {
      await bridge.checkSessionOrigin();
    } catch (error) {
      giveUp();
      notify(shellError(error) ?? '', true);
      return;
    }
  }

  // The launching page asks for news when it loads, which may be after a failure.
  const channel = new BroadcastChannel(`sealskin-launch-${id}`);
  let news: Fields | null = null;
  const tell = (message: Fields): void => {
    news = message;
    channel.postMessage(message);
  };
  channel.onmessage = (event: MessageEvent<unknown>) => { if (isRecord(event.data) && event.data.hello && news) channel.postMessage(news); };

  let posted = false;
  const poll = setInterval(async () => {
    flight.view.tick();
    if (!posted) return;
    try {
      const progress = fields(await secureFetch(`/api/launch/progress/${id}`, { method: 'GET' }));
      flight.stage = String(progress.stage);
      flight.detail = fields(progress.detail);
      showFlight(flight);
    } catch (e) { /* not known to the server yet */ }
  }, PROGRESS_MS);

  try {
    if (options.homeDir === 'auto' && !homeDirs.includes(home) && !app.is_meta_app) {
      await secureFetch('/api/homedirs', { method: 'POST', body: JSON.stringify({ home_name: home }) });
      homeDirs.push(home);
    }
    const payload: LaunchPayload = {
      launch_id: id,
      application_id: app.id,
      home_name: home,
      language: options.language,
      timezone: browserTimezone(),
      launch_in_room_mode: options.room,
      wayland_mode: options.waylandMode,
      vpn: options.vpn,
      vpn_endpoint: options.vpn ? options.vpnEndpoint : null,
    };
    // Left out, the server picks where the session starts.
    const [whereKind, whereName] = options.where.split(/:(.*)/);
    if (whereKind) payload[whereKind] = whereName;
    // A GPU of a cluster node names that node too.
    Object.assign(payload, gpuRequest(options.gpu));

    let endpoint = '/api/launch/simple';
    if (opening && opening.action === 'url') {
      endpoint = '/api/launch/url';
      payload.url = opening.targetUrl;
    } else if (opening && opening.action === 'file') {
      const upload = await uploadOpened(opening, (done, total) => {
        flight.stage = 'uploading';
        flight.detail = { done, total };
        showFlight(flight);
        tell({ uploading: { done, total } });
      });
      endpoint = '/api/launch/file';
      Object.assign(payload, upload, { open_file_on_launch: options.openFile });
      flight.stage = 'requesting';
    } else if (opening && opening.action === 'server-file') {
      if (home === 'cleanroom') throw new Error(t('web.home.serverFileNeedsHome'));
      endpoint = '/api/launch/file_path';
      payload.filename = opening.filename;
    }

    posted = true;
    tell({ posted: true });
    // The server answers once the session runs, which a first image pull can delay for minutes.
    const data = fields(await postLaunch(endpoint, payload));
    flight.view.finish();
    memory.apps[String(app.id)] = remembered;
    memory.recent = [app.id, ...memory.recent.filter((recent) => recent !== app.id)].slice(0, RECENT_MAX);
    await saveMemory();
    // Opened in this tab, the session takes the web app's place now, growing out of its card.
    const here = !options.newTab && opensHere(status.session_isolation);
    // Kept here by another upload, the user finds the session in the list.
    const goes = !here || mayLeave(t('shell.host.leaveUpload'));
    if (here && goes) await zoomInto(sessionsRow.querySelector(`[data-flight="${id}"]`));
    try {
      if (goes) await request('openSession', { sessionId: data.session_id, sessionUrl: data.session_url, launchId: id });
    } catch (error) {
      if (here) unzoom();
      throw error;
    }
    channel.close();
    const limits = lowLimits(data.low_limits);
    if (limits) notify(t('web.home.lowLimits', { limits }));
  } catch (error) {
    tell({ error: shellError(error) });
    // What was being opened is still there to try again.
    if (opening && !context) setContext(opening);
    setTimeout(() => channel.close(), CHANNEL_LINGER_MS);
    notify(t('popup.status.error', { message: shellError(error) }), true);
  }
  clearInterval(poll);
  flights.delete(id);
  await refreshSessions();
  renderTypeChips();
  renderApps();
}

/**
 * Whether a session opens in this tab, which is when the page is the web
 * app's and the session is on its origin: the shells and a session on an
 * origin of its own open a tab or an app of their own.
 * @param ownOrigin Whether the session is on an origin of its own.
 * @returns True when it opens in this tab.
 */
function opensHere(ownOrigin: unknown): boolean {
  return info.shell === 'web' && !ownOrigin;
}

let ghost: HTMLElement | null = null;

/**
 * Grow a copy of a card's desktop from where the card is to the whole page,
 * and ask the host to fold its frame away meanwhile, so the session the tab
 * then goes to appears to open out of the card. Resolves when the copy has
 * the page; at once with reduced motion.
 * @param tile The session's card.
 */
async function zoomInto(tile: Element | null): Promise<void> {
  // A launch's card has no picture; the whole card grows, with the logo on it.
  const shot = tile && (tile.querySelector('.shot') || tile);
  if (!tile || !shot || reducedMotion()) return;
  if (ghost) ghost.remove();
  const from = shot.getBoundingClientRect();
  const grown = document.createElement('div');
  ghost = grown;
  grown.className = 'zoom-ghost';
  const preview = shot.querySelector('img.preview');
  const logo = shot.querySelector('img.logo');
  // The desktop when there is one, the application's logo on the card's backdrop otherwise.
  if (isTag(preview, 'img') && preview.src && tile.classList.contains('has-shot')) grown.append(Object.assign(new Image(), { src: preview.src }));
  else if (isTag(logo, 'img')) grown.append(Object.assign(new Image(), { src: logo.src, className: 'logo' }));
  document.body.append(grown);
  document.body.classList.add('zooming');
  void bridge.leaving(true);
  const start = { top: `${from.top}px`, left: `${from.left}px`, width: `${from.width}px`, height: `${from.height}px`, borderRadius: getComputedStyle(tile).borderRadius };
  const end = { top: '0px', left: '0px', width: '100%', height: '100%', borderRadius: '0px' };
  Object.assign(grown.style, start);
  await grown.animate([start, end], { duration: ZOOM_MS, easing: ZOOM_EASING, fill: 'forwards' }).finished.catch(() => {});
}

/** Take the grown copy away again: the session did not open after all. */
function unzoom(): void {
  if (ghost) ghost.remove();
  ghost = null;
  document.body.classList.remove('zooming');
  void bridge.leaving(false);
}

async function openSession(session: unknown, tile: Element | null): Promise<void> {
  const here = opensHere(fields(session).own_origin);
  if (here && !mayLeave(t('shell.host.leaveUpload'))) return;
  if (here) await zoomInto(tile);
  try {
    await bridge.focusSession(session);
  } catch (error) {
    if (here) unzoom();
    notify(shellError(error) ?? '', true);
  }
}

const reducedMotion = (): boolean => matchMedia('(prefers-reduced-motion: reduce)').matches;

/**
 * Take a card out of the row: it shrinks away, and the cards after it
 * slide into its place rather than jump.
 * @param tile The card.
 */
async function vanish(tile: HTMLElement): Promise<void> {
  tile.classList.add('stopping');
  if (!reducedMotion()) {
    await tile.animate(
      [{ transform: 'scale(1)', opacity: 1 }, { transform: 'scale(0.6)', opacity: 0 }],
      { duration: VANISH_MS, easing: 'cubic-bezier(0.4, 0, 1, 1)', fill: 'forwards' },
    ).finished.catch(() => {});
  }
  const others = queryAll(sessionsRow, ':scope > *').filter((other) => other !== tile);
  const before = new Map(others.map((other) => [other, other.getBoundingClientRect()]));
  tile.remove();
  $('sessions-section').hidden = sessionsRow.children.length === 0;
  if (reducedMotion()) return;
  others.forEach((other) => {
    const was = before.get(other);
    const now = other.getBoundingClientRect();
    if (!was) return;
    const dx = was.left - now.left;
    const dy = was.top - now.top;
    if (dx || dy) other.animate([{ transform: `translate(${dx}px, ${dy}px)` }, { transform: 'none' }], { duration: SLIDE_MS, easing: ZOOM_EASING });
  });
}

/** Stop a session: its stop button spins while the server stops it, and its card goes once it has. */
async function stopSession(sessionId: string, tile: HTMLElement, button: HTMLButtonElement): Promise<void> {
  stopping.add(sessionId);
  button.disabled = true;
  button.innerHTML = '<i class="fas fa-spinner fa-spin"></i>';
  try {
    await bridge.closeSession(sessionId);
    await vanish(tile);
    sessions = sessions.filter((s) => s.session_id !== sessionId);
    shots.delete(sessionId);
  } catch (error) {
    notify(t('popup.status.errorClosingSession', { message: messageOf(error) }), true);
    button.disabled = false;
    button.innerHTML = '<i class="fas fa-stop"></i>';
  }
  stopping.delete(sessionId);
  await refreshSessions();
}

// --- Events -------------------------------------------------------------------

/** Treat the search box's text as a link to open, or as a search for one. */
function typedContext(asSearch: boolean): Fields | null {
  const text = heroInput.value.trim();
  if (LOOKS_LIKE_URL.test(text)) return { action: 'url', targetUrl: /^https?:\/\//i.test(text) ? text : `https://${text}`, typed: true };
  if (asSearch && text) {
    const engine = String((info.config && info.config.searchEngineUrl) || DEFAULT_SEARCH_ENGINE);
    return { action: 'url', targetUrl: `${engine}${encodeURIComponent(text)}`, typed: true };
  }
  return null;
}

/**
 * Open an address in a session, whose browser is inside the server's
 * network: of the application named, or the only one that opens addresses;
 * of one the user then picks otherwise. A session of that application the
 * user already has running, leaving the same way, is handed the address,
 * which it opens beside what it has open, and is brought forward; where it
 * takes none, as after its application was closed, a new session starts
 * with the options last used.
 * @param url The address.
 * @param appId The application to open it in.
 * @param network The VPN profile the session leaves through, and its endpoint.
 */
async function openIsolated(url: string, appId: unknown = '', network: { vpn?: unknown; vpnEndpoint?: unknown } = {}): Promise<void> {
  heroInput.value = '';
  const browsers = apps.filter((candidate) => candidate.url_support);
  const app = browsers.find((candidate) => candidate.id === appId) || (browsers.length === 1 ? browsers[0] : null);
  const profile = network.vpn ? status.vpns.find((vpn) => vpn.id === network.vpn) : null;
  // A link that names a way out the user has not got is not opened another way.
  if (network.vpn && !profile) {
    notify(t('web.board.noNetworkAccess'), true);
    return;
  }
  if (!app) {
    setContext({ action: 'url', targetUrl: url });
    $('apps-section').scrollIntoView({ block: 'nearest' });
    return;
  }
  // A room is shared with others, so it is not handed addresses unasked.
  const running = sessions.find((s) => s.app_id === app.id && !s.is_collaboration && !stopping.has(s.session_id) && (s.vpn || '') === (profile ? profile.name : ''));
  if (running) {
    try {
      await secureFetch(`/api/sessions/${String(running.session_id)}/open_url`, { method: 'POST', body: JSON.stringify({ url }) });
      void openSession(running, sessionsRow.querySelector(`[data-session-id="${CSS.escape(String(running.session_id))}"]`));
      return;
    } catch (error) { /* nothing in it took the address: a session of its own, then */ }
  }
  context = { action: 'url', targetUrl: url };
  const options = optionsFor(app);
  const [first] = profile ? recordsOf(profile.endpoints) : [];
  // The way out is the link's: the application's next launch does not take it.
  void launch(app, profile ? { ...options, vpn: profile.id, vpnEndpoint: network.vpnEndpoint || (first ? first.id : null) } : options, options);
}

function takeFile(file: File | undefined): void {
  if (!file) return;
  heroInput.value = '';
  setContext({ action: 'file', filename: file.name, file });
  $('apps-section').scrollIntoView({ block: 'nearest' });
}

function bindEvents(): void {
  // Another destination changes which homes can start there; the chosen one is kept where it still can.
  whereSelect.addEventListener('change', () => {
    if (!drawerApp) return;
    fillHomes(drawerApp, homeDirSelect.value);
    fillGpus(drawerApp, gpuSelect.value);
  });
  vpnSelect.addEventListener('change', () => fillVpnEndpoints());
  heroInput.addEventListener('input', () => {
    const typed = typedContext(false);
    if (typed || (context && context.typed)) setContext(typed);
    else renderApps();
  });
  heroInput.addEventListener('keydown', (event) => {
    // An Enter that takes a word from an input method is not yet the user's.
    if (event.key !== 'Enter' || composing(event)) return;
    const list = visibleApps();
    // Text that names no application is a search to open in one.
    if (!context && list.length === 0) setContext(typedContext(true));
    else if (list.length === 1) {
      // The window puts the focus on its button, which the key would press.
      event.preventDefault();
      openDrawer(list[0]);
    }
  });
  $('context-clear').addEventListener('click', () => {
    if (context && context.typed) heroInput.value = '';
    setContext(null);
  });

  $('type-chips').addEventListener('click', (event) => {
    const chip = closestTo(event, 'button[data-type]');
    if (!chip) return;
    activeType = chip.dataset.type ?? '';
    renderTypeChips();
    renderApps();
  });

  const tileApp = (event: Event): Fields | null | undefined => {
    const tile = closestTo(event, '.app-tile[data-app]');
    return tile && !tile.classList.contains('busy') ? apps.find((app) => app.id === tile.dataset.app) : null;
  };
  // A tile opens its launch window; the play button in its corner launches at once. Enter opens, Shift+Enter launches.
  for (const grid of [$('board')]) {
    grid.addEventListener('click', (event) => {
      const app = tileApp(event);
      if (!app) return;
      if (closestTo(event, '.quick')) void launch(app, optionsFor(app));
      else openDrawer(app, closestTo(event, '.app-tile'));
    });
    grid.addEventListener('keydown', (event) => {
      if ((event.key !== 'Enter' && event.key !== ' ') || closestTo(event, '.quick')) return;
      const app = tileApp(event);
      if (!app) return;
      event.preventDefault();
      if (event.shiftKey) void launch(app, optionsFor(app));
      else openDrawer(app, closestTo(event, '.app-tile'));
    });
  }
  bindCustomize();

  sessionsRow.addEventListener('click', (event) => {
    const button = closestTo(event, 'button[data-action]', 'button');
    if (!button || ghost) return;
    const tile = closestTo(event, '.session-tile');
    if (!tile) return;
    const sessionId = tile.dataset.sessionId ?? '';
    if (stopping.has(sessionId)) return;
    if (button.dataset.action === 'stop') void stopSession(sessionId, tile, button);
    else void openSession(sessions.find((s) => s.session_id === sessionId), tile);
  });

  $('drawer-close').addEventListener('click', closeDrawer);
  $('drawer-backdrop').addEventListener('click', closeDrawer);
  $('favorite-btn').addEventListener('click', toggleFavorite);
  $('hide-btn').addEventListener('click', toggleHidden);
  window.addEventListener('resize', () => { if (!drawer.hidden) placeDrawer(); });
  document.addEventListener('keydown', (event) => {
    // In edit mode the keys are the forms'.
    if (board && board.isEditing()) return;
    // Slash reaches the search box from anywhere on the page.
    if (event.key === '/' && !closestTo(event, 'input, select, textarea') && drawer.hidden) {
      event.preventDefault();
      heroInput.focus();
    }
  });
  $('launch-btn').addEventListener('click', () => {
    const app = drawerApp;
    const options = drawerOptions();
    // The window folds back into the tile, which then shows the launch.
    anchorTile = null;
    closeDrawer();
    if (app) void launch(app, options);
  });
  $('copy-link-btn').addEventListener('click', async () => {
    if (!drawerApp) return;
    const address = addressFor(drawerApp, drawerOptions());
    try {
      await navigator.clipboard.writeText(address);
      notify(t('web.home.linkCopied'));
    } catch (error) {
      // A browser that refuses the clipboard leaves the address to copy by hand.
      void noticeDialog(t, { title: t('web.home.copyLink'), message: t('web.home.copyLinkManual'), value: address });
    }
  });

  const fileInput = $('file-input', 'input');
  $('upload-button').addEventListener('click', () => fileInput.click());
  fileInput.addEventListener('change', () => {
    takeFile(fileInput.files ? fileInput.files[0] : undefined);
    fileInput.value = '';
  });
  // dragenter and dragleave fire for every element crossed; the count is the depth.
  let dragDepth = 0;
  const carriesFile = (event: DragEvent): boolean => Boolean(event.dataTransfer && [...event.dataTransfer.types].includes('Files'));
  window.addEventListener('dragenter', (event) => {
    if (!carriesFile(event)) return;
    dragDepth++;
    $('drop-overlay').hidden = false;
  });
  window.addEventListener('dragleave', (event) => {
    if (!carriesFile(event)) return;
    dragDepth = Math.max(0, dragDepth - 1);
    if (!dragDepth) $('drop-overlay').hidden = true;
  });
  window.addEventListener('dragover', (event) => { if (carriesFile(event)) event.preventDefault(); });
  window.addEventListener('drop', (event) => {
    if (!carriesFile(event)) return;
    event.preventDefault();
    dragDepth = 0;
    $('drop-overlay').hidden = true;
    takeFile(event.dataTransfer ? event.dataTransfer.files[0] : undefined);
  });

  $('apps-empty-admin').addEventListener('click', () => openPage('options', { section: 'AppStore' }));
  // Landing on the page again, by any road, is when the desktops must be current.
  const landed = (): void => {
    lastActive = Date.now();
    if (board) void board.refresh();
    void refreshSessions().then(() => refreshShots({ fresh: true }));
  };
  // Back from a session, the page may come out of the back-forward cache as it was left: grown over, and stale.
  window.addEventListener('pageshow', (event) => {
    if (!event.persisted) return;
    if (ghost) unzoom();
    landed();
  });
  document.addEventListener('visibilitychange', () => { if (!document.hidden) landed(); });
  // Using the page keeps the desktops refreshing; coming back to it after a while is a landing.
  const active = (): void => {
    const away = !looking();
    lastActive = Date.now();
    if (away && !document.hidden) refreshShots({ fresh: true });
  };
  ['pointermove', 'pointerdown', 'keydown', 'touchstart', 'wheel', 'focus'].forEach((type) => window.addEventListener(type, active, { passive: true }));
  setInterval(() => { if (!document.hidden) void refreshSessions(); }, SESSIONS_REFRESH_MS);
  setInterval(() => { if (looking()) refreshShots(); }, SHOTS_REFRESH_MS);
}

async function init(): Promise<void> {
  info = await announce();
  const signedIn = Boolean(info.config && info.config.username);
  // The page's data loads while its translations do; a failure is held until there are words to show it in.
  const loading = signedIn
    ? Promise.all([
      bridge.getContext(),
      bridge.storageGet(['simple_launch_profile', LAYOUT_KEY]),
      loadAll(),
      secureFetch('/api/branding', { method: 'GET' }).catch(() => null),
      secureFetch('/api/dashboard', { method: 'GET' }).catch(() => null),
    ]).then((value) => ({ value, error: undefined }), (error: unknown) => ({ value: undefined, error }))
    : null;
  t = await loadTranslator(info.locale);
  applyTranslations(document.body, t);
  if (!signedIn) {
    void bridge.openPage('connect');
    return;
  }

  languageSelect.innerHTML = Object.entries(supportedLangs)
    .map(([name, value]) => `<option value="${escapeHtml(value)}">${escapeHtml(name)}</option>`)
    .join('');
  renderSkeleton();
  board = createBoard({
    t,
    locale: currentLocale(),
    info,
    apps: () => apps,
    layout: () => layout,
    saveLayout,
    tileHtml,
    busyFlights,
    openIsolated,
    notify,
    fetch: secureFetch,
    looking,
    isAdmin: () => Boolean(status.is_admin),
    sessionOf: (appId) => sessions.find((s) => s.app_id === appId && !stopping.has(s.session_id)),
    shotOf: (sessionId) => String(fields(shots.get(sessionId)).image || ''),
    openSession: (session, element) => { void openSession(session, element); },
    vpns: () => status.vpns,
    resetLayout: async () => {
      layout = readLayout({}).layout;
      keepBackground(normalizeBackground());
      applyBackground();
      renderTypeChips();
      await saveLayout();
    },
    changed: () => { if (apps.length || statusRead) renderApps(); },
  });
  bindEvents();

  try {
    const outcome = await loading;
    if (!outcome) return;
    const { value, error } = outcome;
    if (error || !value) throw error;
    const [pending, stored, , brandData, dashboard] = value;
    brandInfo = isRecord(brandData) ? brandData : null;
    // The page's own gradients start from the brand's accent; a forced wallpaper takes the customize button away.
    if (brandInfo && brandInfo.accent) DEFAULT_BACKGROUND.color = String(brandInfo.accent);
    $('customize-button').hidden = Boolean(brandInfo && brandInfo.wallpaper && brandInfo.wallpaper_forced);
    const kept = fields(stored);
    const saved = fields(kept.simple_launch_profile);
    memory = { apps: fields(saved.apps), recent: listOf(saved.recent) };
    // One the shell never confirmed is newer than what it keeps.
    const held = heldLayout();
    const read = readLayout(fields(held ? JSON.parse(held) : kept[LAYOUT_KEY]));
    layout = read.layout;
    layout.hidden = listOf(layout.hidden).filter((id) => apps.some((app) => app.id === id));
    if (held) void saveLayout();
    keepBackground(normalizeBackground(fields(layout.background)));
    applyBackground();
    board.load(dashboard, read.favorites);
    if (status.is_admin) attachAdmin(board.core);
    const opened = fields(pending);
    if (opened.action === 'search') {
      const engine = String(fields(info.config).searchEngineUrl || DEFAULT_SEARCH_ENGINE);
      context = { action: 'url', targetUrl: `${engine}${encodeURIComponent(String(opened.selectionText))}` };
    } else if (opened.action) {
      context = opened;
    }
  } catch (error) {
    appGrid.innerHTML = '';
    notify(t('popup.status.error', { message: messageOf(error) }), true);
    return;
  }
  renderStatusChips();
  renderSessions();
  renderTypeChips();
  renderContext();
  renderApps();
  board.render();
  refreshShots({ fresh: true });
  heroInput.focus();
}

void init();
