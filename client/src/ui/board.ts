/**
 * The home page's dashboard: one grid of tiles between the search box and
 * the page's end, the tabs that switch between dashboards, and the edit
 * mode in which the user arranges them.
 *
 * A dashboard comes from the server (`/api/dashboard`) or is a page of the
 * user's own; `board-model.ts` lays the user's changes over the former.
 * Every tile has its place on a grid twelve cells wide. The catalog of
 * applications is a tile as well, a band the width of the page that grows
 * with what it holds: the grid is drawn in stretches above and below it.
 * Left off a page, the catalog shows last while the user searches. The
 * running sessions are no part of the dashboard: the page shows them above
 * it, under the search box. A row that holds headings alone is only as
 * high as their text. A
 * window too narrow for twelve cells shows the tiles in reading order on
 * fewer, where they are not rearranged.
 *
 * Out of edit mode the page is a launcher and nothing moves. In edit mode a
 * tile is dragged to any cell, resized by its corner, edited, or removed,
 * and whatever it lands on moves down to make room; the page is exported,
 * imported, filled from a browser's bookmarks file, tidied, or reset to the
 * dashboard as the administrator made it. Every change is kept at once, in
 * the browser. A locked dashboard, or a user whose settings withhold it,
 * has no edit mode.
 *
 * A tile's icon is a Font Awesome class, a name from an icon pack, which
 * the server fetches, a picture the user uploads, kept in the browser, or
 * a site's own icon, which the server reads. The look of the tiles (their
 * card, labels, density, the page's width, and an accent color) is the
 * dashboard's until the user picks their own.
 *
 * An administrator's edit mode can also work on the shared dashboard itself
 * (`board-admin.js`), which is then saved to the server for everyone it
 * names.
 * @module
 */

import type { FetchOptions, HelloInfo } from '../lib/bridge.ts';
import { downloadBlob, escapeHtml, hydrateLogos, apiUrl } from '../lib/dom.ts';
import { byId as $, closestTo, composing, control, findById, named, query, queryAll } from '../lib/elements.ts';
import { holding } from '../lib/holding.ts';
import type { Translator } from '../lib/i18n.ts';
import { confirmDialog, holdFocus } from '../lib/modal.ts';
import {
  BANDS, COLUMNS, FA_ICON, HEADING_SCALES, ICON_DATA_MAX, LOOK, MAX_H, PACK_ICON,
  firstFit, insideAddress, newId, opmlFeeds, ownBoard, ownTile, parseBookmarks, placed, readLook, reflow, resolveBoard, settle, snapshot, tidy, typedLink,
  type Place, type Tile,
} from '../lib/board-model.ts';
import { fields, isElement, isRecord, isTag, listOf, messageOf, recordsOf, stringOr, type Fields } from '../lib/narrow.ts';
import { WIDGET_ICONS, drawWidget, widgetAnswer, type WidgetAnswer } from '../lib/widget-view.ts';
import type { AdminCore, SharedEdit, WindowOptions } from './board-admin.ts';

const WIDGETS_REFRESH_MS = 60000;
const DRAG_THRESHOLD = 6;
const EASING = 'cubic-bezier(0.22, 1, 0.36, 1)';
const IMPORT_MAX_BYTES = 2000000;
const BOOKMARKS_MAX = 300;
const ICON_EDGE = 128;
// The user's own widgets that the page draws without asking the server.
const LOCAL_TYPES = ['clock', 'notes'];
const DEFAULT_LOOK = { style: 'solid', labels: true, density: 'normal', width: 'normal' };
const CELL: Record<string, number | undefined> = { compact: 88, normal: 104, roomy: 124 };
// The height of a row that holds headings alone, by the size of their text.
const HEADING_ROW: Record<string, number | undefined> = { s: 30, m: 42, l: 56 };
// Rows of empty grid kept under the tiles in edit mode, to drop onto.
const SPARE_ROWS = 2;

const browserZone = (): string => {
  try { return Intl.DateTimeFormat().resolvedOptions().timeZone || ''; } catch (error) { return ''; }
};
const copy = (value: unknown): unknown => JSON.parse(JSON.stringify(value));
/** A tile on its place with its id and kind as text, which the dashboards and the browser keep them as. */
const asTile = (tile: Fields & Place): Tile => Object.assign(tile, { id: String(tile.id), kind: String(tile.kind) });
/** The user's own pages in a layout: the list itself, which a change edits in place. */
const ownPages = (layout: Fields): unknown[] => {
  const own = listOf(layout.own);
  layout.own = own;
  return own;
};
/** The user's arrangements of the dashboards in a layout, by dashboard. */
const keptBoards = (layout: Fields): Fields => {
  const kept = fields(layout.boards);
  layout.boards = kept;
  return kept;
};

/** What the home page lends the dashboard. */
export interface BoardHost {
  t: Translator;
  locale: string;
  /** The shell's hello. */
  info: HelloInfo;
  /** The applications the user may launch. */
  apps(): Fields[];
  /** The layout kept in the browser. */
  layout(): Fields;
  saveLayout(): Promise<unknown>;
  /** An application's tile, with the launch in flight for it. */
  tileHtml(app: Fields, flight: unknown): string;
  /** Launches in flight, by application id. */
  busyFlights(): Map<unknown, unknown>;
  /** Open an address in a session, of the named application or one the user picks, through the VPN profile named. */
  openIsolated(url: string, app: unknown, options: { vpn: unknown; vpnEndpoint: unknown }): void;
  /** The VPN profiles the user may launch through, each with its `endpoints`. */
  vpns(): Fields[];
  notify(message: string, isError?: boolean): void;
  /** `secureFetch`. */
  fetch(url: string, options?: FetchOptions): Promise<unknown>;
  /** Whether someone is looking at the page. */
  looking(): boolean;
  isAdmin(): boolean;
  /** The user's running session of an application, if any. */
  sessionOf(appId: unknown): Fields | undefined;
  /** The latest picture of a session's desktop, as an address, or nothing. */
  shotOf(sessionId: unknown): string;
  /** Bring a session forward. */
  openSession(session: unknown, element: Element): void;
  /** Forget everything the browser keeps for the page. */
  resetLayout(): Promise<unknown>;
  /** The dashboard changed what the rest of the page shows. */
  changed(): void;
}

/** What the server sends (`/api/dashboard`), with what else it holds kept as it came. */
type Sent = Fields & {
  boards: Fields[];
  widgets: Fields[];
  policy: { customize: boolean; links: boolean; feeds: boolean; schemes: string[] };
  user_types: string[];
};

/**
 * What the server sent, field by field.
 * @param value The answer of `/api/dashboard`.
 * @returns The dashboards, the widget library, the policy, and the user's widget types.
 */
function sentOf(value: unknown): Sent {
  const sent = fields(value);
  const policy = fields(sent.policy);
  return {
    ...sent,
    boards: recordsOf(sent.boards),
    widgets: recordsOf(sent.widgets),
    policy: { ...policy, customize: Boolean(policy.customize), links: Boolean(policy.links), feeds: Boolean(policy.feeds), schemes: listOf(policy.schemes).map(String) },
    user_types: listOf(sent.user_types).map(String),
  };
}

/** The dashboard the home page holds. */
export interface Dashboard {
  /** Take what the server sent and show the dashboard the user last looked at; favorites of an older layout become tiles. */
  load(sent: unknown, favorites?: unknown[]): void;
  render(): void;
  live(): void;
  refresh(): Promise<void>;
  isFavorite(app: Fields): boolean;
  toggleFavorite(app: Fields, keep?: boolean): Promise<unknown> | null;
  canCustomize(): boolean;
  isEditing(): boolean;
  syncApps(): void;
  /** What the administrator's tools work with. */
  core: AdminCore & {
    askName(title: string, value: unknown, onName: (name: string) => unknown): void;
    placeLinks(groups: Map<string, Fields[]>, mode: string): Promise<unknown>;
    openModes(): [string, string][];
  };
}

/**
 * The accent palette of the stylesheets, mixed from one color as the server mixes the brand's (`branding.accent_css`).
 * @param color The accent, `#rrggbb`.
 * @returns The stylesheets' variables.
 */
function accentVars(color: string): Record<string, string> {
  const rgb = [1, 3, 5].map((at) => Number.parseInt(color.slice(at, at + 2), 16));
  const mix = (toward: number[], amount: number): string => `#${rgb.map((channel, index) => Math.round(channel + (toward[index] - channel) * amount).toString(16).padStart(2, '0')).join('')}`;
  const linear = rgb.map((channel) => (channel / 255 <= 0.03928 ? channel / 255 / 12.92 : ((channel / 255 + 0.055) / 1.055) ** 2.4));
  const light = 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2] > 0.45;
  const white = [255, 255, 255];
  return {
    '--accent-primary': color,
    '--accent-primary-hover': mix(white, 0.1),
    '--accent-text': mix(white, 0.35),
    '--accent-text-strong': mix(white, 0.5),
    '--accent-contrast': light ? '#0d1117' : '#ffffff',
    '--accent-soft': `rgba(${rgb.join(', ')}, 0.14)`,
    '--accent-border': `rgba(${rgb.join(', ')}, 0.5)`,
    '--accent-glow': `rgba(${rgb.join(', ')}, 0.35)`,
    '--accent-gradient': `linear-gradient(135deg, ${color} 0%, ${mix([0, 0, 0], 0.18)} 100%)`,
  };
}

/**
 * Make the home page's dashboard.
 * @param host What the home page lends the dashboard.
 * @returns The dashboard.
 */
export function createBoard(host: BoardHost): Dashboard {
  const { t } = host;
  const root = $('board');
  // What the server sent: `{boards, widgets, policy, user_types}`, and its text, which a new answer is compared with.
  let server: Sent = { boards: [], widgets: [], policy: { customize: false, links: false, feeds: false, schemes: ['http', 'https'] }, user_types: [] };
  let serverText = JSON.stringify(server);
  let active: Fields | null = null;
  let tiles: Tile[] = [];
  let editing = false;
  // Set by the administrator's tools while the shared dashboard itself is being edited.
  let shared: SharedEdit | null = null;
  let admin: { show(): void; leave(): boolean } | null = null;
  let columns = COLUMNS;
  const answers = new Map<string, WidgetAnswer>();
  // The height of each row of a stretch of grid, as drawn.
  const gridHeights = new WeakMap<Element, number[]>();
  // Where the page loads each icon pack name from, as the server answered.
  const packImages = new Map<string, unknown>();

  /**
   * The dashboard shown.
   * @returns It.
   * @throws Error Before one was selected.
   */
  const current = (): Fields => {
    if (!active) throw new Error('No dashboard is shown.');
    return active;
  };
  const schemes = (): string[] => server.policy.schemes;
  const libraryWidget = (id: unknown): Fields | undefined => server.widgets.find((widget) => widget.id === id);
  // A kiosk dashboard is all its users see of the page: the others, and pages of their own, stay away.
  const kiosk = (): boolean => !shared && server.boards.some((board) => board.kiosk);
  const boards = (): Fields[] => (kiosk() ? server.boards.filter((board) => board.kiosk) : [...server.boards, ...ownPages(host.layout()).map((board) => ownBoard(board, schemes())).filter((board) => board !== null)]);
  const canCustomize = (): boolean => Boolean(shared || (active && server.policy.customize && !active.locked && !active.kiosk));
  // Edit mode on a page that may be changed; an administrator's edit mode on a locked one only offers the shared side.
  const arranging = (): boolean => editing && canCustomize();
  // Tiles are put down where the pointer says only on the grid they were arranged for.
  const placing = (): boolean => arranging() && columns === COLUMNS;
  const findTile = (id: unknown): Tile | undefined => tiles.find((tile) => tile.id === id);
  const bottom = (): number => tiles.reduce((most, tile) => Math.max(most, tile.y + tile.h), 0);
  /** Where a new tile goes: the first free place above the catalog, or a new row there, the catalog moving down. */
  const freeSpot = (w: number, h: number): { x: number; y: number } => {
    const catalog = tiles.find((tile) => tile.kind === 'apps');
    const spot = firstFit(tiles, w, h);
    return catalog && spot.y > catalog.y ? { x: 0, y: catalog.y } : spot;
  };

  // --- Keeping ----------------------------------------------------------------

  /** Keep the page as it stands: the shared dashboard in memory until saved, the user's own in the browser. */
  function persist(): Promise<unknown> {
    if (shared) {
      shared.dirty = true;
      shared.board.tiles = tiles;
      if (admin) admin.show();
      return Promise.resolve();
    }
    const layout = host.layout();
    const shown = current();
    if (shown.own) {
      const own = ownPages(layout);
      const at = own.findIndex((board) => isRecord(board) && board.id === shown.id);
      const kept = { id: shown.id, name: shown.name, tiles };
      if (at >= 0) own[at] = kept;
      else own.push(kept);
    } else {
      keptBoards(layout)[String(shown.id)] = snapshot({ ...shown, tiles: recordsOf(shown.tiles) }, tiles);
    }
    return host.saveLayout();
  }

  /** Notes typed and not kept yet, waiting for a pause in the typing. */
  let notesTimer: ReturnType<typeof setTimeout> | undefined;

  function keepNotes(): void {
    if (notesTimer === undefined) return;
    clearTimeout(notesTimer);
    notesTimer = undefined;
    void persist();
  }

  function selectBoard(id: unknown): void {
    // The page left takes its notes with it, before its tiles are read again.
    keepNotes();
    const all = boards();
    const chosen = all.find((board) => board.id === id) || all[0] || { id: 'default', name: '', tiles: [] };
    active = chosen;
    host.layout().active = chosen.id;
    const saved = keptBoards(host.layout())[String(chosen.id)];
    tiles = (chosen.own ? recordsOf(copy(chosen.tiles)).map((tile) => placed(tile)) : resolveBoard({ ...chosen, tiles: recordsOf(chosen.tiles) }, isRecord(saved) ? saved : null, schemes())).map(asTile);
    answers.clear();
  }

  // --- The look ---------------------------------------------------------------

  /** The look in force: the dashboard's, with the user's own choices over it; on the shared side, the dashboard's alone. */
  const look = (): Fields => ({ ...DEFAULT_LOOK, ...readLook(fields(shared ? shared.board.look : active && active.look)), ...(shared ? {} : readLook(fields(host.layout().look))) });

  function applyLook(): void {
    const now = look();
    const body = document.body;
    LOOK.style.forEach((style) => body.classList.toggle(`tiles-${style}`, now.style === style));
    body.classList.toggle('labels-off', !now.labels);
    body.classList.toggle('page-wide', now.width === 'wide');
    root.style.setProperty('--cell', `${CELL[String(now.density)]}px`);
    const style = document.documentElement.style;
    const vars: Record<string, string | undefined> = typeof now.accent === 'string' && now.accent ? accentVars(now.accent) : {};
    Object.keys(accentVars('#000000')).forEach((name) => { const value = vars[name]; if (value) style.setProperty(name, value); else style.removeProperty(name); });
    queryAll($('look-style'), 'button').forEach((button) => button.classList.toggle('active', button.dataset.value === now.style));
    queryAll($('look-density'), 'button').forEach((button) => button.classList.toggle('active', button.dataset.value === now.density));
    queryAll($('look-width'), 'button').forEach((button) => button.classList.toggle('active', button.dataset.value === now.width));
    $('look-labels', 'input').checked = Boolean(now.labels);
    $('look-accent', 'input').value = stringOr(now.accent) || getComputedStyle(document.documentElement).getPropertyValue('--accent-primary').trim() || '#8b7cf6';
    $('look-accent-group').hidden = Boolean(shared);
    $('look-note').textContent = t(shared ? 'web.board.lookShared' : 'web.board.lookMine');
  }

  /** Change one choice of the look: the shared dashboard's on its side, the user's own otherwise. */
  function setLook(change: Fields): void {
    if (shared) {
      const kept = fields(shared.board.look);
      shared.board.look = { ...DEFAULT_LOOK, ...kept, ...readLook({ ...kept, ...change }) };
      shared.dirty = true;
      if (admin) admin.show();
    } else {
      host.layout().look = readLook({ ...fields(host.layout().look), ...change });
      void host.saveLayout();
    }
    render();
  }

  // --- Drawing ----------------------------------------------------------------

  const tools = (buttons: [string, string, string][]): string => buttons.map(([act, icon, title]) => `<button type="button" class="tool" data-act="${act}" title="${escapeHtml(title)}" aria-label="${escapeHtml(title)}"><i class="fas ${icon}"></i></button>`).join('');

  /** A tile's icon: an uploaded picture, one the server serves, a pack's by name, or Font Awesome classes. */
  function iconHtml(tile: Fields, fallback: string): string {
    const icon = String(tile.icon || '');
    const invert = /^mdi-/.test(icon) ? ' invert' : '';
    if (tile.iconData) return `<img class="glyph" src="${escapeHtml(tile.iconData)}" alt="" draggable="false">`;
    if (tile.image) return `<img class="glyph${invert}" src="${escapeHtml(apiUrl(tile.image))}" alt="" draggable="false">`;
    if (PACK_ICON.test(icon)) {
      const known = packImages.get(icon);
      return `<img class="glyph${invert}" data-pack="${escapeHtml(icon)}" ${known ? `src="${escapeHtml(apiUrl(known))}"` : ''} alt="" draggable="false">`;
    }
    const classes = FA_ICON.test(icon) ? (icon.includes(' ') ? icon : `fas ${icon}`) : `fas ${fallback}`;
    return `<i class="glyph ${escapeHtml(classes)}"></i>`;
  }

  /** Ask the server where the pack icons on the page are loaded from, and show them. */
  async function loadPackIcons(): Promise<void> {
    const names = [...new Set(queryAll(document, 'img[data-pack]:not([src])', 'img').map((image) => image.dataset.pack))];
    if (!names.length) return;
    try {
      const { images } = fields(await host.fetch('/api/dashboard/icons', { method: 'POST', body: JSON.stringify({ names }) }));
      Object.entries(fields(images)).forEach(([name, address]) => packImages.set(name, address));
      queryAll(document, 'img[data-pack]:not([src])', 'img').forEach((image) => { const pack = image.dataset.pack ?? ''; if (packImages.has(pack)) image.src = String(apiUrl(packImages.get(pack))); });
    } catch (error) { /* the tiles keep their names without a picture */ }
  }

  const hostOf = (url: unknown): unknown => {
    try { return new URL(String(url)).host || url; } catch (error) { return url; }
  };

  function widgetOf(tile: Fields): { type: unknown; name: unknown } {
    const known = tile.widget ? libraryWidget(tile.widget) : null;
    const type = known ? known.type : tile.type;
    return { type, name: tile.name || (known ? known.name : t(`web.board.types.${String(type)}`)) };
  }

  /**
   * A tile's markup at a place on the grid, or nothing for one that cannot be shown: an application or a widget the user has no access to.
   * @param tile The tile.
   * @param place Where it is shown.
   * @param base The first row of the stretch of grid it is in.
   * @param busy Launches in flight, by application id.
   * @returns The markup.
   */
  function tileHtml(tile: Tile, place: Place, base: number, busy: Map<unknown, unknown>): string {
    const at = `data-tile="${escapeHtml(tile.id)}" style="grid-column:${place.x + 1} / span ${place.w};grid-row:${place.y - base + 1} / span ${place.h}"`;
    const shape = `${place.w > 1 && place.h === 1 ? ' wide' : ''}${place.h > 1 ? ' tall' : ''}`;
    const extra = tile.description ? `<span class="detail">${escapeHtml(tile.description)}</span>` : '';
    if (tile.kind === 'app') {
      const app = host.apps().find((candidate) => candidate.id === tile.app);
      if (!app) return arranging() ? `<div class="tile app-tile missing" ${at}><i class="glyph fas fa-question"></i><span class="name">${escapeHtml(tile.name || tile.app)}</span></div>` : '';
      return host.tileHtml(app, busy.get(app.id)).replace('class="app-tile', `${at} class="tile app-tile${shape}`);
    }
    if (tile.kind === 'heading') return `<div class="tile heading-tile scale-${typeof tile.scale === 'string' && HEADING_SCALES.includes(tile.scale) ? tile.scale : 'm'}" ${at}><span>${escapeHtml(tile.name)}</span></div>`;
    if (tile.kind === 'bundle') {
      const urls = listOf(tile.urls);
      return `<button type="button" class="tile app-tile link-tile${shape}" ${at} data-bundle title="${escapeHtml(`${String(tile.name)}\n${urls.join('\n')}`)}">
        ${iconHtml(tile, 'fa-layer-group')}<span class="name">${escapeHtml(tile.name)}</span>${extra}
        <span class="where count">${urls.length}</span></button>`;
    }
    if (tile.kind === 'link') {
      // An administrator's link may show whether its address answers the server.
      const dot = tile.status && !tile.own ? '<span class="reach" data-reach></span>' : '';
      const body = `${iconHtml(tile, 'fa-link')}<span class="name">${escapeHtml(tile.name)}</span>${extra || `<span class="detail">${escapeHtml(hostOf(tile.url))}</span>`}${dot}`;
      const url = String(tile.url);
      const title = escapeHtml(`${String(tile.name)}\n${url}`);
      if (tile.open === 'isolated') {
        return `<button type="button" class="tile app-tile link-tile${shape}" ${at} data-isolated title="${title}\n${escapeHtml(t(insideAddress(url) ? 'web.board.opensInside' : 'web.board.opensSession'))}">${body}<i class="fas ${insideAddress(url) ? 'fa-network-wired' : 'fa-shield-alt'} where"></i></button>`;
      }
      const web = /^https?:/i.test(url);
      // The page's own tab is the web app's; a shell has none to give, and another scheme leaves the page where it is.
      const target = !web ? '' : (tile.open === 'same' && host.info.shell === 'web' ? ' target="_top"' : ' target="_blank"');
      return `<a class="tile app-tile link-tile${shape}" ${at} href="${escapeHtml(tile.url)}"${target} rel="noopener noreferrer" title="${title}">${body}<i class="fas ${web ? (tile.open === 'same' ? 'fa-arrow-right' : 'fa-external-link-alt') : 'fa-bolt'} where"></i></a>`;
    }
    const { type, name } = widgetOf(tile);
    if (!type) return '';
    return `<div class="tile widget-tile type-${escapeHtml(type)}${shape}" ${at} data-widget="${escapeHtml(type)}">
      <header><i class="fas ${WIDGET_ICONS[String(type)] || 'fa-puzzle-piece'}"></i><span>${escapeHtml(name)}</span></header>
      <div class="widget-body"><span class="inline-spinner"></span></div></div>`;
  }

  function tileTools(tile: Tile): string {
    const buttons: [string, string, string][] = [];
    // A dashboard's own tile is the administrator's to change; a user moves it, sizes it, or takes it off.
    if (!(tile.kind === 'app' || (!shared && !tile.own))) buttons.push(['edit-tile', 'fa-pen', t('common.edit')]);
    buttons.push(['remove-tile', 'fa-times', t('common.remove')]);
    return `<span class="tile-tools">${tools(buttons)}</span>${placing() ? `<span class="tile-resize" title="${escapeHtml(t('web.board.resize'))}"><i class="fas fa-expand-alt"></i></span>` : ''}`;
  }

  function renderTabs(): void {
    const all = boards();
    const tabs = $('board-tabs');
    const shown = current();
    tabs.hidden = all.length < 2 && !(editing && server.policy.customize && !kiosk());
    tabs.innerHTML = all.map((board) => `
      <button type="button" class="board-tab${board.id === shown.id ? ' active' : ''}" data-board="${escapeHtml(board.id)}">
        ${board.icon ? `<i class="${escapeHtml(String(board.icon).includes(' ') ? board.icon : `fas ${String(board.icon)}`)}"></i>` : ''}<span>${escapeHtml(board.name || t('common.home'))}</span>
        ${board.locked ? '<i class="fas fa-lock lock"></i>' : ''}</button>`).join('')
      + (editing && server.policy.customize && !shared && !kiosk() ? `<button type="button" class="board-tab add" data-act="new-page"><i class="fas fa-plus"></i><span>${escapeHtml(t('web.board.newPage'))}</span></button>` : '');
  }

  /** The grid's width in cells for the room there is: the full twelve, or fewer in a narrow window. */
  const columnsFor = (width: number): number => (width >= 900 ? COLUMNS : width >= 560 ? 8 : 4);

  /** One stretch of the grid: the tiles between two bands, from row `base`. */
  function gridNode(base: number, members: Tile[], places: Map<string, Place>, busy: Map<unknown, unknown>): HTMLDivElement | null {
    const at = (tile: Tile): Place => places.get(tile.id) ?? tile;
    const rows = members.reduce((most, tile) => Math.max(most, at(tile).y + at(tile).h - base), 0);
    const shown = members.map((tile): [Tile, string] => [tile, tileHtml(tile, at(tile), base, busy)]).filter(([, html]) => html);
    if (!shown.length && !arranging()) return null;
    const grid = document.createElement('div');
    grid.className = 'tile-grid';
    grid.dataset.base = String(base);
    grid.dataset.rows = String(rows + (arranging() ? SPARE_ROWS : 0));
    grid.style.setProperty('--columns', String(columns));
    // A row every tile on which is a heading is as high as the largest of them; the rest are a cell high.
    const cell = CELL[String(look().density)] ?? 104;
    const heights = Array.from({ length: Number(grid.dataset.rows) }, (_, row) => {
      const on = members.filter((tile) => at(tile).y - base <= row && row < at(tile).y - base + at(tile).h);
      return on.length && on.every((tile) => tile.kind === 'heading') ? Math.max(...on.map((tile) => HEADING_ROW[String(tile.scale)] || HEADING_ROW.m || 0)) : cell;
    });
    gridHeights.set(grid, heights);
    grid.style.gridTemplateRows = heights.map((height) => `${height}px`).join(' ');
    grid.innerHTML = shown.map(([, html]) => html).join('');
    if (arranging()) {
      shown.forEach(([tile]) => {
        const element = grid.querySelector(`[data-tile="${CSS.escape(tile.id)}"]`);
        if (element) element.insertAdjacentHTML('beforeend', tileTools(tile));
      });
    }
    hydrateLogos(grid);
    return grid;
  }

  /** Draw the dashboard: its tabs, the grid in stretches above and below the catalog, and its widgets. */
  function render(): void {
    renderTabs();
    applyLook();
    columns = columnsFor(root.clientWidth || 1200);
    document.body.classList.toggle('board-editing', arranging());
    document.body.classList.toggle('board-placing', placing());
    document.body.classList.toggle('kiosk', Boolean(active && active.kiosk) && !shared && !editing);
    root.querySelectorAll('.tile-grid').forEach((node) => node.remove());
    const fixed: Record<string, HTMLElement | undefined> = { apps: $('apps-section') };
    const busy = host.busyFlights();
    const places: Map<string, Place> = columns === COLUMNS ? new Map(tiles.map((tile) => [tile.id, tile])) : reflow(tiles, columns);
    const at = (tile: Tile): Place => places.get(tile.id) ?? tile;
    const ordered = [...tiles].sort((a, b) => at(a).y - at(b).y || at(a).x - at(b).x);
    Object.values(fixed).forEach((node) => {
      if (!node) return;
      delete node.dataset.tile;
      query(node, '.section-tools').innerHTML = '';
      // Another dashboard may have named it otherwise.
      query(node, 'h2').textContent = t('web.home.applications');
    });
    let base = 0;
    let members: Tile[] = [];
    const flush = (): void => {
      const grid = gridNode(base, members, places, busy);
      if (grid) root.append(grid);
      members = [];
    };
    ordered.forEach((tile) => {
      if (!BANDS.includes(tile.kind)) {
        members.push(tile);
        return;
      }
      flush();
      const node = fixed[tile.kind];
      if (!node) return;
      node.dataset.tile = tile.id;
      if (tile.name) query(node, 'h2').textContent = String(tile.name);
      query(node, '.section-tools').innerHTML = arranging() ? `${placing() ? `<span class="band-grip tool" title="${escapeHtml(t('web.board.dragBand'))}"><i class="fas fa-grip-lines"></i></span>` : ''}${tools([['remove-tile', 'fa-times', t('common.remove')]])}` : '';
      root.append(node);
      base = at(tile).y + 1;
    });
    flush();
    // Left off the dashboard, the catalog shows last while it is searched.
    const catalog = $('apps-section');
    if (!tiles.some((tile) => tile.kind === 'apps')) root.append(catalog);
    catalog.dataset.transient = String(!tiles.some((tile) => tile.kind === 'apps'));
    renderEditBar();
    void drawWidgets();
    void loadPackIcons();
    live();
    host.changed();
  }

  /**
   * Show the user's running sessions on their applications' tiles: a mark
   * on every tile of an application that has one, and on a tile two rows
   * high or more its desktop, which a click then opens.
   */
  function live(): void {
    queryAll(root, '.tile-grid .app-tile[data-app]').forEach((tile) => {
      const session = host.sessionOf(tile.dataset.app);
      tile.classList.toggle('running', Boolean(session));
      const shot = session && tile.classList.contains('tall') ? host.shotOf(session.session_id) : '';
      tile.classList.toggle('live', Boolean(shot));
      const found = tile.querySelector('img.live-shot');
      let picture = isTag(found, 'img') ? found : null;
      if (!shot) {
        if (picture) picture.remove();
        return;
      }
      if (!picture) {
        picture = Object.assign(document.createElement('img'), { className: 'live-shot', alt: '', draggable: false });
        tile.prepend(picture);
      }
      if (picture.src !== shot) picture.src = shot;
    });
  }

  function renderEditBar(): void {
    $('edit-bar').hidden = !editing;
    $('edit-button').hidden = !(canCustomize() || host.isAdmin());
    $('edit-button').classList.toggle('active', editing);
    if (!editing) return;
    const shown = current();
    $('edit-title').textContent = shared ? t('web.board.editingShared', { name: shared.board.name })
      : t(canCustomize() ? 'web.board.editingMine' : 'web.board.lockedPage', { name: shown.name || t('common.home') });
    const mine = !shared;
    const menu = $('edit-menu');
    queryAll(menu, '[data-act="rename-page"], [data-act="delete-page"]').forEach((item) => { item.hidden = !(mine && shown.own); });
    query(menu, '[data-act="reset-page"]').hidden = !(mine && !shown.own);
    query(menu, '[data-act="import-page"]').hidden = !mine;
    query(menu, '[data-act="reset-all"]').hidden = !mine;
    $('edit-add-tile', 'button').disabled = !canCustomize();
    $('edit-more', 'button').disabled = !canCustomize();
    $('edit-narrow').hidden = !(arranging() && columns !== COLUMNS);
    if (admin) admin.show();
  }

  // --- Widgets ----------------------------------------------------------------

  const theme = (): Fields => {
    const style = getComputedStyle(document.documentElement);
    return Object.fromEntries(['--accent-primary', '--text-primary', '--text-secondary', '--text-muted', '--bg-1', '--bg-2', '--border-color'].map((name) => [name.slice(2), style.getPropertyValue(name).trim()]));
  };

  function drawOne(tile: Tile, answer: WidgetAnswer): void {
    const body = root.querySelector(`[data-tile="${CSS.escape(tile.id)}"] .widget-body`);
    if (!(body instanceof HTMLElement)) return;
    // A notice outside its time is shown to no one but who arranges the page, and dimmed there.
    const off = Boolean(answer.ok && isRecord(answer.data) && answer.data.active === false);
    const element = body.closest('.tile');
    if (element instanceof HTMLElement) {
      element.hidden = off && !arranging();
      element.classList.toggle('off-schedule', off);
    }
    const stamp = JSON.stringify(answer.ok ? answer.data : answer.error);
    if (body.dataset.stamp === stamp) return;
    body.dataset.stamp = stamp;
    drawWidget(body, String(widgetOf(tile).type), answer, { t, locale: host.locale, theme: theme() });
  }

  function drawNotes(tile: Tile): void {
    const body = root.querySelector(`[data-tile="${CSS.escape(tile.id)}"] .widget-body`);
    if (!body || body.querySelector('textarea')) return;
    body.innerHTML = `<textarea class="w-notes" maxlength="4000" placeholder="${escapeHtml(t('web.board.notesPlaceholder'))}"></textarea>`;
    const area = query(body, 'textarea', 'textarea');
    area.value = String(fields(tile.config).text || '');
    area.addEventListener('input', () => {
      tile.config = { ...fields(tile.config), text: area.value };
      clearTimeout(notesTimer);
      notesTimer = setTimeout(keepNotes, 600);
    });
  }

  /** Draw every widget on the page: the local ones at once, the others from the last answers and then from the server's. */
  async function drawWidgets(fresh = false): Promise<void> {
    const asked: Tile[] = [];
    tiles.forEach((tile) => {
      if (tile.kind !== 'widget') return;
      const answered = answers.get(tile.id);
      if (!tile.widget && tile.type === 'notes') drawNotes(tile);
      else if (!tile.widget && typeof tile.type === 'string' && LOCAL_TYPES.includes(tile.type)) drawOne(tile, { ok: true, data: tile.config || {} });
      else {
        if (answered) drawOne(tile, answered);
        asked.push(tile);
      }
    });
    const watched = tiles.filter((tile) => tile.kind === 'link' && tile.status && !tile.own);
    if (!asked.length && !watched.length) return;
    const board = shared ? shared.board.id : current().id;
    const items = [
      ...asked.map((tile) => (tile.widget ? { key: tile.id, widget: tile.widget } : { key: tile.id, type: tile.type, config: tile.config || {} })),
      ...watched.map((tile) => ({ key: `reach:${tile.id}`, link: tile.id, board })),
    ];
    try {
      const results = fields(fields(await host.fetch('/api/dashboard/data', { method: 'POST', body: JSON.stringify({ items, fresh }) })).results);
      watched.forEach((tile) => {
        const answer = widgetAnswer(results[`reach:${tile.id}`]);
        const dot = root.querySelector(`[data-tile="${CSS.escape(tile.id)}"] [data-reach]`);
        if (!(dot instanceof HTMLElement) || !answer || !answer.ok) return;
        const reach = fields(answer.data);
        dot.className = `reach ${reach.up ? 'up' : 'down'}`;
        dot.title = reach.up ? t('web.board.reachUp', { ms: reach.ms }) : t('web.board.reachDown');
      });
      asked.forEach((tile) => {
        const answer = widgetAnswer(results[tile.id]);
        if (!answer) return;
        answers.set(tile.id, answer);
        drawOne(tile, answer);
      });
    } catch (error) { /* the next round asks again */ }
  }

  // --- Changing ---------------------------------------------------------------

  function changed(): Promise<unknown> {
    render();
    return persist();
  }

  let releaseWindow = (): void => {};

  /** A centered window over the page: a form with a title and the buttons given. */
  function openWindow({ title, icon = 'fa-pen', body, confirm = t('common.save'), onConfirm, wide = false }: WindowOptions): HTMLElement {
    closeWindow();
    const backdrop = document.createElement('div');
    backdrop.id = 'board-window-backdrop';
    const win = document.createElement('aside');
    win.id = 'board-window';
    win.className = `drawer window${wide ? ' wide' : ''}`;
    win.setAttribute('role', 'dialog');
    win.setAttribute('aria-modal', 'true');
    win.setAttribute('aria-labelledby', 'board-window-title');
    win.innerHTML = `
      <header class="drawer-head"><i class="fas ${icon} drawer-icon"></i><div><h3 id="board-window-title">${escapeHtml(title)}</h3></div>
        <button type="button" class="secondary icon-only" data-role="close" title="${escapeHtml(t('common.close'))}"><i class="fas fa-times"></i></button></header>
      <form class="drawer-body" novalidate>${body}<p class="form-error" hidden></p></form>
      <footer class="drawer-foot"><button type="button" class="secondary" data-role="close">${escapeHtml(t('common.cancel'))}</button>
        ${onConfirm ? `<button type="button" class="primary" data-role="confirm">${escapeHtml(confirm)}</button>` : ''}</footer>`;
    const fail = (message: string): void => {
      const line = query(win, '.form-error');
      line.textContent = message;
      line.hidden = !message;
    };
    const submit = (): Promise<void> => holding(query(win, '[data-role="confirm"]', 'button'), async () => {
      fail('');
      try {
        // One closed before the answer leaves the window opened since alone.
        if (onConfirm && (await onConfirm(win, fail)) !== false && win.isConnected) closeWindow();
      } catch (error) {
        fail(messageOf(error) ?? '');
      }
    });
    win.addEventListener('click', (event) => {
      if (closestTo(event, '[data-role="close"]')) closeWindow();
      else if (closestTo(event, '[data-role="confirm"]')) void submit();
    });
    query(win, 'form').addEventListener('submit', (event) => {
      event.preventDefault();
      if (onConfirm) void submit();
    });
    backdrop.addEventListener('click', closeWindow);
    document.body.append(backdrop, win);
    const first = win.querySelector('.drawer-body input:not([type="hidden"]):not([type="file"]), .drawer-body select, .drawer-body textarea');
    releaseWindow = holdFocus(win, closeWindow, first instanceof HTMLElement ? first : undefined);
    return win;
  }

  function closeWindow(): void {
    ['board-window', 'board-window-backdrop'].forEach((id) => { findById(id)?.remove(); });
    releaseWindow();
  }

  let fieldCount = 0;
  /** A labelled part of a window's form; the label is that of every control in it, and a press on it reaches the first. */
  const field = (label: string, control: string, hint = ''): string => {
    const id = `field-${++fieldCount}`;
    let first = ` id="${id}"`;
    const labelled = control.replace(/<(?:input|select|textarea)\b(?! type="hidden")/g, (tag) => {
      const named = `${tag}${first} aria-labelledby="${id}-label"`;
      first = '';
      return named;
    });
    return `<div class="form-group"><label id="${id}-label" for="${id}">${escapeHtml(label)}</label>${labelled}${hint ? `<small class="field-hint">${escapeHtml(hint)}</small>` : ''}</div>`;
  };
  const input = (name: string, value: unknown = '', attrs = ''): string => `<input type="text" name="${name}" value="${escapeHtml(value)}" autocomplete="off" spellcheck="false" ${attrs}>`;
  const select = (name: string, choices: [unknown, unknown][], value: unknown): string => `<select name="${name}">${choices.map(([choice, label]) => `<option value="${escapeHtml(choice)}"${String(choice) === String(value) ? ' selected' : ''}>${escapeHtml(label)}</option>`).join('')}</select>`;

  function askName(title: string, value: unknown, onName: (name: string) => unknown): void {
    openWindow({
      title,
      body: field(t('common.name'), input('name', value, 'maxlength="60"')),
      onConfirm: (win, fail) => {
        const name = control(win, 'name').value.trim();
        if (!name) {
          fail(t('web.board.needName'));
          return false;
        }
        return onName(name);
      },
    });
  }

  // --- Icons --------------------------------------------------------------------

  /** A picked picture as a small data URL, the size a tile shows it at. */
  async function pictureIcon(source: Blob): Promise<string> {
    const bitmap = await createImageBitmap(source);
    const scale = Math.min(1, ICON_EDGE / Math.max(bitmap.width, bitmap.height));
    const canvas = document.createElement('canvas');
    canvas.width = Math.max(1, Math.round(bitmap.width * scale));
    canvas.height = Math.max(1, Math.round(bitmap.height * scale));
    canvas.getContext('2d')?.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
    bitmap.close();
    const data = [canvas.toDataURL('image/png'), canvas.toDataURL('image/webp', 0.85), canvas.toDataURL('image/jpeg', 0.8)].find((candidate) => candidate.length <= ICON_DATA_MAX && /^data:image\/(png|webp|jpeg)/.test(candidate));
    if (!data) throw new Error(t('web.board.iconTooLarge'));
    return data;
  }

  /** The icon part of a tile's form: what it shows now, a name to type, a picture to upload, and the site's own icon. */
  function iconField(current: Fields, withSite: boolean): string {
    return `<div class="form-group icon-field"><label for="tile-icon">${escapeHtml(t('web.board.icon'))}</label>
      <div class="icon-row"><span class="icon-preview">${iconHtml(current, 'fa-link')}</span>
        ${input('icon', current.iconData ? '' : (current.icon || ''), 'id="tile-icon" placeholder="fa-book, di-plex, si-github"')}
        <button type="button" class="secondary" data-role="icon-upload" title="${escapeHtml(t('web.board.iconUpload'))}"><i class="fas fa-upload"></i></button>
        ${withSite ? `<button type="button" class="secondary" data-role="icon-site" title="${escapeHtml(t('web.board.iconSite'))}"><i class="fas fa-magic"></i></button>` : ''}
        <button type="button" class="secondary" data-role="icon-clear" title="${escapeHtml(t('web.board.iconClear'))}"><i class="fas fa-times"></i></button></div>
      <input type="hidden" name="iconData" value="${escapeHtml(current.iconData || '')}"><input type="file" name="iconFile" accept="image/png,image/jpeg,image/webp,image/gif,image/x-icon" hidden>
      <small class="field-hint">${escapeHtml(t(shared ? 'web.board.iconHintAdmin' : 'web.board.iconHint'))}</small></div>`;
  }

  /** Take a picture as the form's icon: kept on the server for a shared dashboard, in the form for the user's own tile. */
  async function takeIcon(win: HTMLElement, data: string): Promise<void> {
    const name = control(win, 'icon');
    const kept = control(win, 'iconData');
    if (shared) {
      const saved = fields(await host.fetch('/api/admin/dashboards/icons', { method: 'POST', body: JSON.stringify({ data }) }));
      name.value = String(saved.icon);
      kept.value = '';
      query(win, '.icon-preview').innerHTML = `<img class="glyph" src="${escapeHtml(apiUrl(saved.image))}" alt="">`;
      win.dataset.image = String(saved.image);
    } else {
      name.value = '';
      kept.value = data;
      query(win, '.icon-preview').innerHTML = `<img class="glyph" src="${escapeHtml(data)}" alt="">`;
    }
  }

  function bindIconField(win: HTMLElement): void {
    win.addEventListener('click', async (event) => {
      const role = closestTo(event, '[data-role]')?.dataset.role;
      try {
        if (role === 'icon-upload') control(win, 'iconFile').click();
        else if (role === 'icon-clear') {
          control(win, 'icon').value = '';
          control(win, 'iconData').value = '';
          query(win, '.icon-preview').innerHTML = iconHtml({}, 'fa-link');
        } else if (role === 'icon-site') {
          const url = typedLink(control(win, 'url').value, schemes(), true);
          if (!url) throw new Error(t('web.board.badWebLink'));
          const { data } = fields(await host.fetch('/api/dashboard/site-icon', { method: 'POST', body: JSON.stringify({ url }) }));
          await takeIcon(win, await pictureIcon(await (await fetch(String(data))).blob()));
        }
      } catch (error) {
        host.notify(messageOf(error) ?? '', true);
      }
    });
    win.addEventListener('change', async (event) => {
      const picker = event.target;
      if (!isTag(picker, 'input') || !picker.matches('[name="iconFile"]') || !picker.files || !picker.files[0]) return;
      try {
        await takeIcon(win, await pictureIcon(picker.files[0]));
      } catch (error) {
        host.notify(messageOf(error) || t('web.board.iconTooLarge'), true);
      }
      picker.value = '';
    });
    win.addEventListener('input', (event) => {
      const typed = event.target;
      if (!isTag(typed, 'input') || !typed.matches('[name="icon"]')) return;
      control(win, 'iconData').value = '';
      query(win, '.icon-preview').innerHTML = iconHtml({ icon: typed.value.trim() }, 'fa-link');
      void loadPackIcons();
    });
  }

  // --- A tile's form --------------------------------------------------------------

  /** The widget types a tile may be given here: the library's, and the user's own on a page that is theirs. */
  function widgetChoices(): { library: [string, unknown][]; own: [string, unknown][] } {
    const library = server.widgets.map((widget): [string, unknown] => [`lib:${String(widget.id)}`, widget.name]);
    const own = shared ? [] : server.user_types.filter((type) => server.policy.feeds || !['feed', 'calendar'].includes(type)).map((type): [string, unknown] => [`own:${type}`, t(`web.board.types.${type}`)]);
    return { library, own };
  }

  function widgetFields(type: string, config: Fields = {}): string {
    if (type === 'clock') {
      // A new clock starts in the browser's own time zone.
      return field(t('web.board.timezone'), input('timezone', config.timezone === undefined ? browserZone() : config.timezone, 'list="timezones" placeholder="Europe/Berlin"'), t('web.board.timezoneHint'))
        + field(t('web.board.label'), input('label', config.label || '', 'maxlength="60"'))
        + `<div class="form-group"><label><input type="checkbox" name="seconds"${config.seconds ? ' checked' : ''}> ${escapeHtml(t('web.board.showSeconds'))}</label></div>`;
    }
    if (type === 'weather') {
      return field(t('web.board.place'), `<div class="inline-row">${input('place', config.label || '', `placeholder="${escapeHtml(t('web.board.placePlaceholder'))}"`)}<button type="button" class="secondary" data-role="find-place">${escapeHtml(t('common.search'))}</button></div>
          <select name="found" hidden></select><input type="hidden" name="latitude" value="${escapeHtml(config.latitude ?? '')}"><input type="hidden" name="longitude" value="${escapeHtml(config.longitude ?? '')}">`)
        + field(t('web.board.units'), select('units', [['metric', t('web.board.metric')], ['imperial', t('web.board.imperial')]], config.units || 'metric'));
    }
    if (type === 'stocks') return field(t('web.board.symbols'), input('symbols', listOf(config.symbols).join(', '), 'placeholder="AAPL, MSFT, ^GSPC, BTC-USD"'), t('web.board.symbolsHint'));
    if (type === 'feed' || type === 'calendar') {
      return field(t(type === 'feed' ? 'web.board.feedUrls' : 'web.board.calendarUrls'), `<textarea name="urls" rows="3" spellcheck="false" placeholder="https://">${escapeHtml(listOf(config.urls).join('\n'))}</textarea>`, t(type === 'feed' ? 'web.board.onePerLine' : 'web.board.calendarHint'))
        + (type === 'feed' ? `<button type="button" class="secondary small" data-role="opml"><i class="fas fa-file-import"></i> ${escapeHtml(t('web.board.importOpml'))}</button>` : '');
    }
    return '';
  }

  /** Read a widget form back into its configuration, or throw with what is missing. */
  function readWidgetFields(win: HTMLElement, type: string): Fields {
    const value = (name: string): string => named(win, name)?.value.trim() ?? '';
    const seconds = named(win, 'seconds');
    if (type === 'clock') return { timezone: value('timezone'), label: value('label'), seconds: isTag(seconds, 'input') && seconds.checked };
    if (type === 'weather') {
      if (!value('latitude') || !value('longitude')) throw new Error(t('web.board.needPlace'));
      return { latitude: Number(value('latitude')), longitude: Number(value('longitude')), label: value('place'), units: value('units') };
    }
    if (type === 'stocks') {
      const symbols = value('symbols').split(/[\s,]+/).map((symbol) => symbol.toUpperCase()).filter(Boolean);
      if (!symbols.length || !symbols.every((symbol) => /^[A-Z0-9.^=-]{1,15}$/.test(symbol))) throw new Error(t('web.board.symbolsHint'));
      return { symbols: symbols.slice(0, 12) };
    }
    if (type === 'feed' || type === 'calendar') {
      // A calendar program hands out its address as `webcal://`, which is the `https` one.
      const urls = value('urls').split('\n').map((url) => typedLink(url.trim().replace(/^webcals?:\/\//i, 'https://'), schemes(), true)).filter(Boolean);
      if (!urls.length) throw new Error(t('web.board.needUrl'));
      return { urls };
    }
    return {};
  }

  /** Look a place up for a weather widget's form, and offer what was found. */
  async function findPlace(win: HTMLElement): Promise<void> {
    const found = control(win, 'found');
    try {
      const places = recordsOf(fields(await host.fetch('/api/dashboard/places', { method: 'POST', body: JSON.stringify({ name: control(win, 'place').value }) })).places);
      if (!places.length) throw new Error(t('web.board.noPlace'));
      found.innerHTML = places.map((place, index) => `<option value="${index}">${escapeHtml(place.label)}</option>`).join('');
      found.hidden = false;
      const take = (): void => {
        const place = places[Number(found.value)];
        control(win, 'latitude').value = String(place.latitude);
        control(win, 'longitude').value = String(place.longitude);
        control(win, 'place').value = String(place.label);
      };
      found.onchange = take;
      take();
    } catch (error) {
      host.notify(messageOf(error) ?? '', true);
    }
  }

  /** Fill a feed form's addresses from an OPML file, the list of subscriptions a feed reader exports. */
  async function takeOpml(win: HTMLElement): Promise<void> {
    const file = await pickFile('.opml,.xml,text/xml,text/x-opml');
    const feeds = file ? opmlFeeds(file.text) : [];
    if (!feeds.length) {
      host.notify(t('web.board.noFeeds'), true);
      return;
    }
    const area = control(win, 'urls');
    const merged = [...new Set([...area.value.split('\n').map((line) => line.trim()).filter(Boolean), ...feeds])];
    area.value = merged.slice(0, 10).join('\n');
    host.notify(t(merged.length > 10 ? 'web.board.feedsCapped' : 'web.board.feedsTaken', { count: Math.min(10, merged.length), found: feeds.length }));
  }

  /**
   * The window that adds a tile to the page, or edits one.
   *
   * @param {object} [tile] The tile to edit; left out, a new one is made and put in the first free place.
   */
  function tileWindow(tile: Tile | null = null): void {
    const kinds = ['app', ...(shared || server.policy.links ? ['link', 'bundle'] : []), 'widget', 'heading'];
    let kind = tile ? tile.kind : kinds[0];
    const endpointsOf = (vpn: Fields): Fields[] => recordsOf(vpn.endpoints);
    const apps = host.apps();
    const choices = widgetChoices();
    const draw = (win: HTMLElement): void => {
      const holder = query(win, '.kind-fields');
      const current: Fields = tile && tile.kind === kind ? tile : {};
      const numbers = (most: number): [number, string][] => Array.from({ length: most }, (_, index): [number, string] => [index + 1, String(index + 1)]);
      const base = kind === 'widget' ? [3, 2] : kind === 'heading' ? [COLUMNS, 1] : [1, 1];
      const ownSize: Record<string, [number, number] | undefined> = { clock: [2, 1], notes: [3, 2], weather: [3, 3], stocks: [3, 2], feed: [4, 3], calendar: [3, 3] };
      const size = `<div class="inline-row size-row">${select('w', numbers(COLUMNS), current.w || base[0])}<span>×</span>${select('h', numbers(MAX_H), current.h || base[1])}</div>`;
      let html: string;
      if (kind === 'app') {
        html = field(t('web.board.kinds.app'), select('app', apps.map((app): [unknown, unknown] => [app.id, app.name]), current.app));
      } else if (kind === 'link') {
        html = field(t('common.name'), input('name', current.name || '', 'maxlength="80"'))
          + field(t('web.board.address'), input('url', current.url || '', 'placeholder="https://"'), t('web.board.schemesHint', { schemes: schemes().join(', ') }))
          + field(t('web.board.opens'), select('open', [['tab', t('web.board.openTab')], ['same', t('web.board.openSame')], ['isolated', t('web.board.openIsolated')]], current.open || 'tab'))
          + '<p class="field-hint inside-hint" hidden></p>'
          + `<div class="isolated-only">${field(t('web.board.openIn'), select('app', [['', t('web.board.appDefault')], ...apps.filter((app) => app.url_support).map((app): [unknown, unknown] => [app.id, app.name])], current.app || ''))}
            ${host.vpns().length || current.vpn ? field(t('web.board.leavesThrough'), select('vpn', [['', t('web.board.noVpn')], ...host.vpns().flatMap((vpn): [unknown, unknown][] => (endpointsOf(vpn).length > 1 ? endpointsOf(vpn).map((endpoint): [unknown, unknown] => [`${String(vpn.id)}/${String(endpoint.id)}`, `${String(vpn.name)}: ${String(endpoint.label)}`]) : [[`${String(vpn.id)}/`, vpn.name]]))], current.vpn ? `${String(current.vpn)}/${host.vpns().some((vpn) => vpn.id === current.vpn && endpointsOf(vpn).length > 1) ? String(current.vpn_endpoint || '') : ''}` : ''), t('web.board.leavesThroughHint')) : ''}</div>`
          + (shared ? `<div class="form-group"><label><input type="checkbox" name="status"${current.status ? ' checked' : ''}> ${escapeHtml(t('web.board.showStatus'))}</label><small class="field-hint">${escapeHtml(t('web.board.showStatusHint'))}</small></div>` : '')
          + iconField(current, true)
          + field(t('web.board.description'), input('description', current.description || '', 'maxlength="200"'));
      } else if (kind === 'bundle') {
        html = field(t('common.name'), input('name', current.name || '', 'maxlength="80"'))
          + field(t('web.board.bundleUrls'), `<textarea name="urls" rows="4" spellcheck="false" placeholder="https://">${escapeHtml(listOf(current.urls).join('\n'))}</textarea>`, t('web.board.bundleHint'))
          + iconField(current, false);
      } else if (kind === 'widget') {
        const chosen = current.widget ? `lib:${String(current.widget)}` : current.type ? `own:${String(current.type)}` : ((choices.library[0] || choices.own[0] || [''])[0]);
        const offered: [string, [string, unknown][]][] = [[t('web.board.fromAdmin'), choices.library], [t('web.board.yourOwn'), choices.own]];
        const groups = offered.filter(([, list]) => list.length);
        html = !groups.length ? `<p class="grid-empty">${escapeHtml(t('web.board.noWidgets'))}</p>`
          : field(t('web.board.kinds.widget'), `<select name="widget">${groups.map(([label, list]) => `<optgroup label="${escapeHtml(label)}">${list.map(([value, name]) => `<option value="${escapeHtml(value)}"${value === chosen ? ' selected' : ''}>${escapeHtml(name)}</option>`).join('')}</optgroup>`).join('')}</select>`)
            + field(t('web.board.title'), input('name', current.name || '', 'maxlength="80"'), t('web.board.titleHint'))
            + '<div class="widget-fields"></div>';
      } else {
        html = field(t('web.board.headingText'), input('name', current.name || '', 'maxlength="80"'))
          + field(t('web.board.headingSize'), select('scale', HEADING_SCALES.map((scale): [unknown, unknown] => [scale, t(`web.board.scales.${scale}`)]), current.scale || 'm'), t('web.board.headingHint'));
      }
      holder.innerHTML = html + field(t('web.board.size'), size, t('web.board.sizeHint'));
      const sync = (): void => {
        const open = named(win, 'open');
        if (open) {
          query(win, '.isolated-only').hidden = open.value !== 'isolated';
          const address = typedLink(control(win, 'url').value, schemes(), true);
          const inside = Boolean(address && insideAddress(address));
          const hint = query(win, '.inside-hint');
          hint.hidden = !inside;
          hint.textContent = inside ? t(open.value === 'isolated' ? 'web.board.insideSession' : 'web.board.insideTab') : '';
        }
        const picked = named(win, 'widget');
        if (picked) {
          const type = picked.value.startsWith('own:') ? picked.value.slice(4) : '';
          query(win, '.widget-fields').innerHTML = widgetFields(type, current.type === type ? fields(current.config) : {});
        }
      };
      // A new tile of a library widget starts at the size its administrator gave it.
      const sized = (): void => {
        const picked = named(win, 'widget');
        const size = picked ? ownSize[picked.value.slice(4)] : undefined;
        const known = picked && (libraryWidget(picked.value.slice(4)) || (size && { w: size[0], h: size[1] }));
        if (known && !current.w) {
          control(win, 'w').value = String(known.w);
          control(win, 'h').value = String(known.h);
        }
      };
      holder.onchange = (event) => {
        const changed = event.target;
        if (!isTag(changed, 'input') && !isTag(changed, 'select') && !isTag(changed, 'textarea')) return;
        // An internal address typed into a new link opens in a session unless the way it opens was chosen already.
        if (changed.matches('[name="url"]')) {
          const address = typedLink(changed.value, schemes(), true);
          const open = control(win, 'open');
          if (address && insideAddress(address) && !current.url && !open.dataset.chosen) open.value = 'isolated';
          sync();
        }
        if (changed.matches('[name="open"]')) changed.dataset.chosen = '1';
        if (changed.matches('[name="open"], [name="widget"]')) sync();
        if (changed.matches('[name="widget"]')) sized();
      };
      sync();
      sized();
      void loadPackIcons();
    };
    const win = openWindow({
      title: t(tile ? 'web.board.editTile' : 'web.board.addTile'),
      icon: tile ? 'fa-pen' : 'fa-plus',
      body: `${tile ? '' : `<div class="form-group"><div class="seg kinds">${kinds.map((name) => `<button type="button" data-kind="${name}">${escapeHtml(t(`web.board.kinds.${name}`))}</button>`).join('')}</div></div>`}
        <div class="kind-fields"></div><datalist id="timezones">${(Intl.supportedValuesOf ? Intl.supportedValuesOf('timeZone') : []).map((zone) => `<option value="${zone}">`).join('')}</datalist>`,
      confirm: t(tile ? 'common.save' : 'web.board.add'),
      onConfirm: (form) => {
        const value = (name: string): string => named(form, name)?.value.trim() ?? '';
        const made: Fields = { id: tile ? tile.id : newId(shared ? 't' : 'u'), kind, name: value('name'), icon: value('icon'), iconData: value('iconData'), description: value('description') };
        const size = { w: Number(value('w')) || 1, h: Number(value('h')) || 1 };
        Object.assign(made, size, tile ? { x: tile.x, y: tile.y } : freeSpot(size.w, size.h));
        if (kind === 'app') made.app = value('app');
        if (kind === 'heading') made.scale = value('scale');
        if (kind === 'link') {
          made.open = value('open');
          made.app = made.open === 'isolated' ? value('app') : '';
          [made.vpn, made.vpn_endpoint] = made.open === 'isolated' && value('vpn') ? value('vpn').split('/') : ['', ''];
          const status = named(form, 'status');
          if (shared) made.status = isTag(status, 'input') && status.checked;
          made.url = typedLink(value('url'), schemes(), made.open !== 'tab');
          if (!made.url) throw new Error(t(made.open === 'tab' ? 'web.board.badLink' : 'web.board.badWebLink', { schemes: schemes().join(', ') }));
        }
        if (kind === 'bundle') {
          const lines = value('urls').split('\n').map((line) => line.trim()).filter(Boolean);
          const urls = lines.map((line) => typedLink(line, schemes(), true));
          made.urls = urls;
          if (!urls.length || urls.includes(null)) throw new Error(t('web.board.badWebLink'));
        }
        if (kind === 'widget') {
          const picked = value('widget');
          if (!picked) throw new Error(t('web.board.noWidgets'));
          if (picked.startsWith('lib:')) made.widget = picked.slice(4);
          else Object.assign(made, { type: picked.slice(4), config: { ...(tile && tile.type === picked.slice(4) ? fields(tile.config) : {}), ...readWidgetFields(form, picked.slice(4)) } });
        }
        if (['link', 'bundle', 'heading'].includes(kind) && !made.name) throw new Error(t('web.board.needName'));
        const icon = value('icon');
        if (icon && !(FA_ICON.test(icon) || PACK_ICON.test(icon) || (shared && /^(icon:[0-9a-f]{16}|https:\/\/\S+)$/.test(icon)))) throw new Error(t(shared ? 'web.board.iconHintAdmin' : 'web.board.iconHint'));
        // A shared dashboard's tile is the server's to check; its picture shows from where the upload was kept until the save.
        const image = form.dataset.image && icon.startsWith('icon:') ? form.dataset.image : (tile && tile.icon === icon ? tile.image : '');
        const sharedTile: Fields = { ...made, iconData: undefined, image };
        const kept = shared ? asTile(placed(sharedTile)) : ownTile(made, schemes());
        if (!kept) throw new Error(t('web.board.badTile'));
        const at = tiles.findIndex((candidate) => candidate.id === kept.id);
        if (at >= 0) tiles[at] = kept;
        else tiles.push(kept);
        settle(tiles, kept);
        answers.delete(kept.id);
        void changed();
      },
    });
    win.addEventListener('click', (event) => {
      const button = closestTo(event, '[data-kind]');
      if (button) {
        kind = button.dataset.kind ?? '';
        queryAll(win, '[data-kind]').forEach((other) => other.classList.toggle('active', other === button));
        draw(win);
      } else if (closestTo(event, '[data-role="find-place"]')) void findPlace(win);
      else if (closestTo(event, '[data-role="opml"]')) void takeOpml(win);
    });
    // Enter in the place box looks the place up; anywhere else it saves the tile.
    win.addEventListener('keydown', (event) => {
      if (event.key !== 'Enter' || composing(event) || !isElement(event.target) || !event.target.matches('[name="place"]')) return;
      event.preventDefault();
      event.stopPropagation();
      void findPlace(win);
    }, true);
    bindIconField(win);
    const first = win.querySelector(`[data-kind="${kind}"]`);
    if (first) first.classList.add('active');
    draw(win);
  }

  /** Put the catalog back on a page that left it off, under everything else. */
  function addBand(kind: string): void {
    if (tiles.some((tile) => tile.kind === kind)) return;
    const band = asTile(placed<Fields>({ id: kind, kind, name: '', own: !shared, y: bottom() }));
    tiles.push(band);
    settle(tiles, band);
    void changed();
  }

  // --- Favorites --------------------------------------------------------------

  const favoriteOf = (app: Fields): Tile | undefined => tiles.find((tile) => tile.kind === 'app' && tile.app === app.id && tile.favorite);

  /** Star or unstar an application: a tile of it in the first free place of the page. */
  function toggleFavorite(app: Fields, keep = true): Promise<unknown> | null {
    const tile = favoriteOf(app);
    if (tile) tiles = tiles.filter((candidate) => candidate !== tile);
    else {
      const favorite: Tile = { id: newId('fav'), kind: 'app', app: app.id, own: true, favorite: true, w: 1, h: 1, name: '', icon: '', iconData: '', description: '', ...freeSpot(1, 1) };
      tiles.push(favorite);
      settle(tiles, favorite);
    }
    return keep ? changed() : null;
  }

  // --- Export, import, reset ---------------------------------------------------

  function exportPage(): void {
    const shown = current();
    const page = { sealskin_dashboard: 2, name: shown.name, tiles: tiles.map((tile) => ({ ...tile, image: undefined })) };
    downloadBlob(new Blob([JSON.stringify(page, null, 2)], { type: 'application/json' }), `${String(shown.name || 'dashboard').replace(/[^\w.-]+/g, '-')}.json`);
  }

  function pickFile(accept: string): Promise<{ name: string; text: string } | null> {
    return new Promise((resolve) => {
      const picker = Object.assign(document.createElement('input'), { type: 'file', accept });
      picker.addEventListener('change', async () => {
        const file = picker.files ? picker.files[0] : undefined;
        resolve(file && file.size <= IMPORT_MAX_BYTES ? { name: file.name, text: await file.text() } : null);
      });
      picker.click();
    });
  }

  /** Read an exported page in as a page of the user's own, every id made anew. */
  async function importPage(): Promise<void> {
    const file = await pickFile('.json,application/json');
    if (!file) return;
    let page: Fields | null;
    try {
      const parsed: unknown = JSON.parse(file.text);
      page = isRecord(parsed) ? parsed : null;
    } catch (error) {
      page = null;
    }
    const anew = (tile: Fields): Fields => ({ ...tile, id: typeof tile.kind === 'string' && BANDS.includes(tile.kind) ? tile.kind : newId('u') });
    const made = page && [1, 2].includes(Number(page.sealskin_dashboard)) && ownBoard({
      id: newId('p'),
      name: page.name,
      ...(Array.isArray(page.tiles) ? { tiles: recordsOf(page.tiles).map(anew) } : { sections: recordsOf(page.sections).map((section) => ({ ...section, tiles: recordsOf(section.tiles).map(anew) })) }),
    }, schemes());
    if (!made || !made.tiles.length) {
      host.notify(t('web.board.importFailed'), true);
      return;
    }
    ownPages(host.layout()).push(made);
    selectBoard(made.id);
    render();
    await host.saveLayout();
    host.notify(t('web.board.imported', { name: made.name }));
  }

  /**
   * Put links on the page as tiles under a heading per group, above the catalog.
   * @param groups Links (`{name, url, icon, image, description}`) by the heading they go under.
   * @param mode `tab`, `isolated`, or `auto`: internal addresses in a session, the rest in a tab.
   * @returns The page kept.
   */
  function placeLinks(groups: Map<string, Fields[]>, mode: string): Promise<unknown> {
    const catalog = tiles.find((tile) => tile.kind === 'apps');
    const start = catalog ? catalog.y : bottom();
    const made: Tile[] = [];
    let row = start;
    const mine = !shared;
    const id = () => newId(mine ? 'u' : 't');
    groups.forEach((list, name) => {
      if (name) made.push({ id: id(), kind: 'heading', own: mine, name, scale: 'm', x: 0, y: row++, w: COLUMNS, h: 1, icon: '', description: '' });
      list.forEach((link, index) => made.push({
        id: id(), kind: 'link', own: mine, name: link.name, url: link.url, app: '', iconData: '', icon: link.icon || '', image: link.image || '', description: link.description || '',
        open: mode === 'auto' ? (insideAddress(String(link.url)) ? 'isolated' : 'tab') : mode,
        x: index % COLUMNS, y: row + Math.floor(index / COLUMNS), w: 1, h: 1,
      }));
      row += Math.ceil(list.length / COLUMNS);
    });
    tiles.filter((tile) => tile.y >= start).forEach((tile) => { tile.y += row - start; });
    tiles.push(...made);
    return changed();
  }

  const openModes = (): [string, string][] => [['auto', t('web.board.modeAuto')], ['tab', t('web.board.openTab')], ['isolated', t('web.board.openIsolated')]];

  /** Read a browser's bookmarks file in as link tiles under a heading per folder, opened the way the user then picks. */
  async function importBookmarks(): Promise<void> {
    const file = await pickFile('.html,.htm,text/html');
    if (!file) return;
    const links = parseBookmarks(file.text, schemes()).slice(0, BOOKMARKS_MAX);
    if (!links.length) {
      host.notify(t('web.board.noBookmarks'), true);
      return;
    }
    const groups = new Map<string, Fields[]>();
    links.forEach((link) => {
      const name = link.folder || t('web.board.bookmarks');
      const group = groups.get(name) ?? [];
      groups.set(name, group);
      group.push(link);
    });
    openWindow({
      title: t('web.board.importBookmarks'),
      icon: 'fa-bookmark',
      body: `<p class="field-hint">${escapeHtml(t('web.board.bookmarksFound', { count: links.length, inside: links.filter((link) => link.url !== null && insideAddress(link.url)).length }))}</p>${field(t('web.board.opens'), select('mode', openModes(), 'auto'), t('web.board.modeHint'))}`,
      confirm: t('web.board.import'),
      onConfirm: async (win) => {
        await placeLinks(groups, control(win, 'mode').value);
        host.notify(t('web.board.bookmarksImported', { count: links.length }));
      },
    });
  }

  async function resetPage(): Promise<void> {
    if (!(await confirmDialog(t, { title: t('web.board.resetPage'), message: t('web.board.resetConfirm'), confirm: t('web.home.reset'), danger: true }))) return;
    const shown = current();
    delete keptBoards(host.layout())[String(shown.id)];
    selectBoard(shown.id);
    render();
    await host.saveLayout();
  }

  /** Forget every choice the browser keeps for the home page: arrangements, pages of the user's own, the look, the background, hidden applications. */
  async function resetAll(): Promise<void> {
    if (!(await confirmDialog(t, { title: t('web.board.resetAll'), message: t('web.board.resetAllConfirm'), confirm: t('web.home.reset'), danger: true }))) return;
    await host.resetLayout();
    selectBoard('');
    editing = false;
    render();
  }

  async function deletePage(): Promise<void> {
    const shown = current();
    if (!(await confirmDialog(t, { title: t('web.board.deletePage'), message: t('web.board.deletePageConfirm', { name: shown.name }), confirm: t('common.delete'), danger: true }))) return;
    const layout = host.layout();
    layout.own = ownPages(layout).filter((board) => !isRecord(board) || board.id !== shown.id);
    selectBoard('');
    render();
    await host.saveLayout();
  }

  function newPage(): void {
    askName(t('web.board.newPage'), '', async (name) => {
      const page = { id: newId('p'), name, tiles: [{ id: 'apps', kind: 'apps', y: 2 }] };
      ownPages(host.layout()).push(page);
      selectBoard(page.id);
      render();
      await host.saveLayout();
    });
  }

  // --- Opening ----------------------------------------------------------------

  /** Open every link of a bundle, each in a tab that has no handle on this page; a browser may hold all but the first back until pop-ups are allowed. */
  function openBundle(tile: Tile): void {
    const urls = listOf(tile.urls);
    urls.forEach((url) => window.open(String(url), '_blank', 'noopener'));
    if (urls.length > 1) host.notify(t('web.board.bundleOpened', { count: urls.length }));
  }

  // --- Drag and resize ---------------------------------------------------------

  /**
   * The cells of a stretch of grid in pixels: the side its first column is at, the way its columns go (1 to the right, -1 to
   * the left), and how far apart its columns and rows are. A tile's `x` counts columns from the first, whichever side that is.
   */
  function metrics(grid: Element): { start: number; way: number; top: number; stepX: number; stepY: number; base: number; rowAt: (offset: number) => number } {
    const rect = grid.getBoundingClientRect();
    const style = getComputedStyle(grid);
    const gap = Number.parseFloat(style.columnGap) || 0;
    const cell = Number.parseFloat(style.getPropertyValue('--cell')) || 104;
    // Where each row starts, as rows of headings are shorter than a cell; past the last, rows are a cell high.
    const tops: number[] = [];
    let top = 0;
    (gridHeights.get(grid) || []).forEach((height) => {
      tops.push(top);
      top += height + gap;
    });
    const rowAt = (offset: number): number => {
      if (offset >= top) return tops.length + Math.round((offset - top) / (cell + gap));
      let nearest = 0;
      tops.forEach((start, row) => { if (Math.abs(start - offset) < Math.abs(tops[nearest] - offset)) nearest = row; });
      return nearest;
    };
    const rtl = style.direction === 'rtl';
    return { start: rtl ? rect.right : rect.left, way: rtl ? -1 : 1, top: rect.top, stepX: (rect.width + gap) / COLUMNS, stepY: cell + gap, base: Number(grid instanceof HTMLElement ? grid.dataset.base : undefined), rowAt };
  }

  /**
   * In edit mode a tile is picked up and put down on any cell, a band is
   * moved to another row by its grip, and a tile is resized by its corner;
   * a mark shows where it will land, and what is there moves down.
   */
  function bindDrag(): void {
    /** A tile being moved: where the pointer took it, its picture under the pointer once it moved far enough, and where it would land. */
    let drag: { element: HTMLElement; model: Tile; band: boolean; x: number; y: number; ghost: HTMLElement | null; id: number; width?: number; offset?: { x: number; y: number }; target?: { x: number; y: number } } | null = null;
    /** A tile being resized by its corner. */
    let sizing: { element: HTMLElement; model: Tile; x: number; y: number; width: number; height: number; cells: ReturnType<typeof metrics>; id: number } | null = null;
    const mark = Object.assign(document.createElement('div'), { className: 'drop-mark' });

    /** The stretch of grid a point is over, or the nearest above or below it. */
    const gridAt = (y: number): HTMLElement | undefined => {
      const near = (grid: Element): number => {
        const rect = grid.getBoundingClientRect();
        return y >= rect.top && y <= rect.bottom ? 0 : Math.min(Math.abs(y - rect.top), Math.abs(y - rect.bottom));
      };
      return queryAll(root, '.tile-grid').sort((a, b) => near(a) - near(b))[0];
    };

    /** Show the mark where the dragged tile would land, and remember the place. */
    const aim = (event: PointerEvent): void => {
      const grid = gridAt(event.clientY);
      if (!grid || !drag) return;
      const cells = metrics(grid);
      const { w, h } = drag.model;
      const offset = drag.offset ?? { x: 0, y: 0 };
      const left = event.clientX - offset.x;
      const edge = cells.way < 0 ? left + (drag.width ?? 0) : left;
      const top = drag.band ? event.clientY : event.clientY - offset.y;
      const x = Math.min(COLUMNS - w, Math.max(0, drag.band ? 0 : Math.round(((edge - cells.start) * cells.way) / cells.stepX)));
      const row = Math.max(0, cells.rowAt(top - cells.top));
      drag.target = { x, y: cells.base + row };
      mark.style.gridColumn = `${x + 1} / span ${w}`;
      mark.style.gridRow = `${row + 1} / span ${h}`;
      if (mark.parentElement !== grid) grid.append(mark);
    };

    root.addEventListener('pointerdown', (event) => {
      if (!placing() || event.button !== 0) return;
      const grip = closestTo(event, '.band-grip');
      const found = grip ? grip.closest('[data-tile]') : closestTo(event, '.tile-grid > .tile');
      const element = found instanceof HTMLElement ? found : null;
      if (!element || closestTo(event, '.tile-tools, textarea')) return;
      const model = findTile(element.dataset.tile);
      if (!model) return;
      if (closestTo(event, '.tile-resize') && element.parentElement) {
        const rect = element.getBoundingClientRect();
        sizing = { element, model, x: event.clientX, y: event.clientY, width: rect.width, height: rect.height, cells: metrics(element.parentElement), id: event.pointerId };
        element.classList.add('resizing');
        root.setPointerCapture(event.pointerId);
        event.preventDefault();
        return;
      }
      const selection = window.getSelection();
      if (selection && !selection.isCollapsed) selection.removeAllRanges();
      drag = { element, model, band: Boolean(grip), x: event.clientX, y: event.clientY, ghost: null, id: event.pointerId };
      if (grip) event.preventDefault();
    });
    root.addEventListener('dragstart', (event) => { if (arranging()) event.preventDefault(); });

    root.addEventListener('pointermove', (event) => {
      if (sizing && event.pointerId === sizing.id) {
        const { model, cells } = sizing;
        const w = Math.min(COLUMNS - model.x, Math.max(1, Math.round((sizing.width + (event.clientX - sizing.x) * cells.way) / cells.stepX)));
        const h = Math.min(MAX_H, Math.max(1, Math.round((sizing.height + event.clientY - sizing.y) / cells.stepY)));
        if (w !== model.w || h !== model.h) {
          Object.assign(model, { w, h });
          sizing.element.style.gridColumn = `${model.x + 1} / span ${w}`;
          sizing.element.style.gridRow = `${model.y - cells.base + 1} / span ${h}`;
          sizing.element.classList.toggle('wide', w > 1 && h === 1);
          sizing.element.classList.toggle('tall', h > 1);
        }
        return;
      }
      if (!drag || event.pointerId !== drag.id) return;
      if (!drag.ghost) {
        if (Math.hypot(event.clientX - drag.x, event.clientY - drag.y) < DRAG_THRESHOLD) return;
        const rect = drag.element.getBoundingClientRect();
        const copied = drag.element.cloneNode(true);
        const ghost = drag.band ? Object.assign(document.createElement('div'), { className: 'band-ghost', textContent: query(drag.element, 'h2').textContent }) : copied instanceof HTMLElement ? copied : document.createElement('div');
        drag.ghost = ghost;
        ghost.classList.add('drag-ghost');
        ghost.style.cssText = `left: ${rect.left}px; top: ${drag.band ? event.clientY - 20 : rect.top}px; width: ${rect.width}px; height: ${drag.band ? 40 : rect.height}px;`;
        drag.width = rect.width;
        drag.offset = { x: event.clientX - rect.left, y: drag.band ? 20 : event.clientY - rect.top };
        document.body.append(ghost);
        drag.element.classList.add('drag-source');
        document.body.classList.add('board-dragging');
        root.setPointerCapture(event.pointerId);
      }
      const offset = drag.offset ?? { x: 0, y: 0 };
      drag.ghost.style.left = `${event.clientX - offset.x}px`;
      drag.ghost.style.top = `${event.clientY - offset.y}px`;
      aim(event);
    });

    const drop = async (event: PointerEvent): Promise<void> => {
      if (sizing && event.pointerId === sizing.id) {
        sizing.element.classList.remove('resizing');
        settle(tiles, sizing.model);
        sizing = null;
        await changed();
        return;
      }
      if (!drag || event.pointerId !== drag.id) return;
      const { element, ghost, model, target } = drag;
      drag = null;
      if (!ghost) return;
      document.body.classList.remove('board-dragging');
      element.classList.remove('drag-source');
      if (target) {
        const to = mark.getBoundingClientRect();
        await ghost.animate([{ left: ghost.style.left, top: ghost.style.top }, { left: `${to.left}px`, top: `${to.top}px` }], { duration: 140, easing: EASING, fill: 'forwards' }).finished.catch(() => {});
        Object.assign(model, target);
        settle(tiles, model);
      }
      ghost.remove();
      mark.remove();
      await changed();
    };
    root.addEventListener('pointerup', drop);
    root.addEventListener('pointercancel', drop);
  }

  // --- Events -----------------------------------------------------------------

  async function act(name: string | undefined, node: HTMLElement): Promise<void> {
    const element = node.closest('[data-tile]');
    const tile = element instanceof HTMLElement ? findTile(element.dataset.tile) : null;
    if (name === 'add-tile') tileWindow();
    else if (name === 'edit-tile' && tile) tileWindow(tile);
    else if (name === 'remove-tile' && tile) {
      tiles = tiles.filter((candidate) => candidate !== tile);
      await changed();
    } else if (name === 'tidy') {
      tidy(tiles);
      await changed();
    } else if (name === 'new-page') newPage();
    else if (name === 'rename-page') {
      const shown = current();
      askName(t('web.board.renamePage'), shown.name, (value) => {
        shown.name = value;
        void changed();
      });
    } else if (name === 'delete-page') await deletePage();
    else if (name === 'reset-page') await resetPage();
    else if (name === 'reset-all' && !shared) await resetAll();
    else if (name === 'export-page') exportPage();
    else if (name === 'import-page') await importPage();
    else if (name === 'import-bookmarks') await importBookmarks();
    else if (name === 'show-apps') addBand('apps');
  }

  function setEditing(on: boolean): void {
    if (!on && shared && admin && !admin.leave()) return;
    editing = on;
    $('edit-menu').hidden = true;
    render();
  }

  function bind() {
    // In edit mode nothing on the grid launches or leads anywhere; its tools alone answer.
    root.addEventListener('click', (event) => {
      const tool = closestTo(event, '[data-act]');
      if (tool && root.contains(tool)) {
        event.preventDefault();
        event.stopPropagation();
        void act(tool.dataset.act, tool);
        return;
      }
      const node = closestTo(event, '.tile-grid [data-tile]');
      if (arranging()) {
        if (node && !closestTo(event, 'textarea')) {
          event.preventDefault();
          event.stopPropagation();
        }
        return;
      }
      const tile = node ? findTile(node.dataset.tile) : null;
      if (!tile) return;
      // A tile that shows its application's running desktop opens that session; its play button still launches.
      if (tile.kind === 'app' && node && node.classList.contains('live') && !closestTo(event, '.quick')) {
        event.preventDefault();
        event.stopPropagation();
        host.openSession(host.sessionOf(tile.app), node);
        return;
      }
      if (tile.kind === 'bundle') openBundle(tile);
      else if (tile.kind === 'link' && tile.open === 'isolated') host.openIsolated(String(tile.url), tile.app || (active && active.isolated_app) || '', { vpn: tile.vpn || '', vpnEndpoint: tile.vpn_endpoint || '' });
    }, true);
    root.addEventListener('keydown', (event) => {
      if (arranging() && (event.key === 'Enter' || event.key === ' ') && closestTo(event, '.tile-grid .tile') && !closestTo(event, 'textarea, .tool')) {
        event.preventDefault();
        event.stopPropagation();
      }
    }, true);
    window.addEventListener('pagehide', keepNotes);
    document.addEventListener('visibilitychange', () => { if (document.hidden) keepNotes(); });
    $('board-tabs').addEventListener('click', (event) => {
      const tab = closestTo(event, '[data-board]');
      if (tab) {
        if (shared && admin && !admin.leave()) return;
        selectBoard(tab.dataset.board);
        render();
        void host.saveLayout();
      } else if (closestTo(event, '[data-act="new-page"]')) newPage();
    });
    $('edit-button').addEventListener('click', () => setEditing(!editing));
    $('edit-done').addEventListener('click', () => setEditing(false));
    $('edit-add-tile').addEventListener('click', () => tileWindow());
    $('edit-more').addEventListener('click', () => {
      query($('edit-menu'), '[data-act="show-apps"]').hidden = tiles.some((tile) => tile.kind === 'apps');
      $('edit-menu').hidden = !$('edit-menu').hidden;
    });
    $('edit-menu').addEventListener('click', (event) => {
      const item = closestTo(event, '[data-act]');
      if (!item) return;
      $('edit-menu').hidden = true;
      void act(item.dataset.act, item);
    });
    document.addEventListener('click', (event) => { if (!closestTo(event, '.menu-wrap')) $('edit-menu').hidden = true; });
    document.addEventListener('keydown', (event) => {
      if (event.key === 'Escape' && editing && !document.querySelector('.modal[style*="block"]')) setEditing(false);
    });
    for (const [id, name] of [['look-style', 'style'], ['look-density', 'density'], ['look-width', 'width']]) {
      $(id).addEventListener('click', (event) => {
        const button = closestTo(event, 'button[data-value]');
        if (button) setLook({ [name]: button.dataset.value });
      });
    }
    const labels = $('look-labels', 'input');
    labels.addEventListener('change', () => setLook({ labels: labels.checked }));
    const accent = $('look-accent', 'input');
    accent.addEventListener('input', () => setLook({ accent: accent.value }));
    $('look-reset').addEventListener('click', () => {
      if (!shared) host.layout().look = {};
      setLook(shared ? DEFAULT_LOOK : {});
    });
    bindDrag();
    // The grid has as many cells across as the window has room for.
    new ResizeObserver(() => { if (active && columnsFor(root.clientWidth) !== columns) render(); }).observe(root);
    setInterval(() => { if (host.looking()) void drawWidgets(); }, WIDGETS_REFRESH_MS);
  }

  bind();

  return {
    load(sent, favorites = []) {
      if (sent) {
        server = sentOf(sent);
        serverText = JSON.stringify(sent);
      }
      selectBoard(host.layout().active);
      if (favorites.length && canCustomize()) {
        favorites.map((id) => host.apps().find((app) => app.id === id)).filter((app) => app !== undefined).forEach((app) => { if (!favoriteOf(app)) void toggleFavorite(app, false); });
        void persist();
      }
      render();
    },
    render,
    live,
    /** Take the dashboards as the server has them now, when the page is come back to and nothing is being edited. */
    async refresh() {
      if (editing || findById('board-window')) return;
      try {
        const sent = await host.fetch('/api/dashboard', { method: 'GET' });
        if (JSON.stringify(sent) === serverText) return;
        server = sentOf(sent);
        serverText = JSON.stringify(sent);
        selectBoard(current().id);
        render();
      } catch (error) { /* the next landing asks again */ }
    },
    isFavorite: (app) => Boolean(favoriteOf(app)),
    toggleFavorite,
    canCustomize,
    isEditing: () => editing,
    /** Mark the application tiles of launches in flight, and clear the others. */
    syncApps() {
      const busy = host.busyFlights();
      queryAll(root, '.tile-grid .app-tile[data-app]').forEach((tile) => {
        const flight = busy.get(tile.dataset.app);
        tile.classList.toggle('busy', Boolean(flight));
        if (!flight) query(tile, '.stage').innerHTML = '';
      });
    },
    /** What the administrator's tools work with. */
    core: {
      t, host, openWindow, closeWindow, field, input, select, render, askName,
      server: () => server,
      active: current,
      tiles: () => tiles,
      setTiles(next) { tiles = next.map((tile) => asTile(placed(tile))); },
      shared: () => shared,
      setShared(next) { shared = next; answers.clear(); },
      selectBoard,
      setEditing,
      pickFile,
      placeLinks,
      openModes,
      attach(tools) { admin = tools; },
      reload: async () => {
        const sent = await host.fetch('/api/dashboard', { method: 'GET' });
        server = sentOf(sent);
        serverText = JSON.stringify(sent);
        selectBoard(current().id);
        render();
      },
    },
  };
}
