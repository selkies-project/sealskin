/**
 * An administrator's tools on the home page: the shared dashboards are
 * edited where users see them, in the page's own edit mode.
 *
 * In edit mode the bar gains a switch between the administrator's own page
 * and the shared dashboard. On the shared side the page shows the dashboard
 * as kept on the server, with none of the administrator's own changes laid
 * over it, and every edit, the look of its tiles included, goes to that copy
 * until Save writes it for
 * everyone it names (`PUT /api/admin/dashboards/boards`). A page that has no
 * dashboard behind it, the built-in one or a page of the administrator's
 * own, becomes a new dashboard on its first save.
 *
 * Three windows hold the rest: a dashboard's settings (name, who it is for,
 * the lock), the list of all dashboards with their order, and the widget
 * library, where a widget is configured by its type, tried against the
 * server, and saved.
 * @module
 */

import type { FetchOptions } from '../lib/bridge.ts';
import { withoutIsolates } from '../lib/direction.ts';
import { escapeHtml } from '../lib/dom.ts';
import { byId as $, closestTo, control, named, query, queryAll } from '../lib/elements.ts';
import type { Translator } from '../lib/i18n.ts';
import { confirmDialog } from '../lib/modal.ts';
import { newId, opmlFeeds } from '../lib/board-model.ts';
import { fields, isTag, listOf, messageOf, recordsOf, type Fields } from '../lib/narrow.ts';
import { WIDGET_ICONS, drawWidget, drawWidgetFailure, widgetAnswer } from '../lib/widget-view.ts';

const copy = (value: unknown): Fields => fields(JSON.parse(JSON.stringify(value)));
const TILE_FIELDS = ['id', 'kind', 'x', 'y', 'w', 'h', 'name', 'app', 'url', 'urls', 'open', 'icon', 'description', 'widget', 'scale', 'status', 'vpn', 'vpn_endpoint'];
const FORMATS = ['text', 'number', 'float', 'percent', 'bytes', 'bitrate', 'size', 'date', 'relativeDate', 'duration'];
const list = (value: unknown): string[] => String(value || '').split(',').map((item) => item.trim()).filter(Boolean);
/** The groups and the users a dashboard or a widget is for. */
const audience = (item: Fields): unknown[] => [...listOf(item.groups), ...listOf(item.users)];

/** What a window over the dashboard is opened with. */
export interface WindowOptions {
  title: string;
  /** The Font Awesome class of the title's icon. */
  icon?: string;
  /** The form's markup. */
  body: string;
  /** The confirm button's label. */
  confirm?: string;
  /** Takes the window on confirm: false keeps it open, and a throw shows its message in it. */
  onConfirm?: (win: HTMLElement, fail: (message: string) => void) => unknown;
  wide?: boolean;
}

/** A shared dashboard under edit: the working copy, and whether it differs from the server's. */
export interface SharedEdit {
  board: Fields;
  dirty: boolean;
  isNew: boolean;
}

/** What `board.ts` lends: the page's state and its windows. */
export interface AdminCore {
  t: Translator;
  /** What the home page lends the dashboard, as far as these tools reach it. */
  host: {
    locale: string;
    fetch(url: string, options?: FetchOptions): Promise<unknown>;
    notify(message: string, isError?: boolean): void;
    /** The layout kept in the browser. */
    layout(): Fields;
    saveLayout(): Promise<unknown>;
    /** The applications the user may launch. */
    apps(): Fields[];
  };
  openWindow(options: WindowOptions): HTMLElement;
  closeWindow(): void;
  /** A labelled control's markup, with a hint under it. */
  field(label: string, control: string, hint?: string): string;
  /** A text input's markup. */
  input(name: string, value?: unknown, attrs?: string): string;
  /** A select's markup, from its choices as value and label. */
  select(name: string, choices: [unknown, unknown][], value: unknown): string;
  render(): void;
  /** The dashboards as the user is sent them. */
  server(): Fields;
  /** The page shown. */
  active(): Fields;
  tiles(): Fields[];
  setTiles(next: Fields[]): void;
  shared(): SharedEdit | null;
  setShared(next: SharedEdit | null): void;
  selectBoard(id: unknown): void;
  setEditing(on: boolean): void;
  /** Ask the user for a file and read it; null for none, or one too large. */
  pickFile(accept: string): Promise<{ name: string; text: string } | null>;
  attach(tools: { show(): void; leave(): boolean }): void;
  reload(): Promise<void>;
}

/** The dashboards and the widget library as the server keeps them. */
interface Library {
  boards: Fields[];
  widgets: Fields[];
  groups: unknown[];
  secrets: unknown[];
  types: unknown[];
}

/**
 * Give the home page its administrator's tools.
 * @param core What `board.ts` lends: the page's state and its windows.
 */
export function attachAdmin(core: AdminCore): void {
  const { t, host, openWindow, closeWindow, field, input, select } = core;
  // The dashboards and the library as the server kept them when last read.
  const data: Library = { boards: [], widgets: [], groups: [], secrets: [], types: [] };

  const put = (path: string, body: unknown): Promise<unknown> => host.fetch(`/api/admin/dashboards/${path}`, { method: 'PUT', body: JSON.stringify(body) });
  const load = async (): Promise<Library> => {
    const kept = fields(await host.fetch('/api/admin/dashboards', { method: 'GET' }));
    return Object.assign(data, { boards: recordsOf(kept.boards), widgets: recordsOf(kept.widgets), groups: listOf(kept.groups), secrets: listOf(kept.secrets), types: listOf(kept.types) });
  };
  /** Change one of the lists, which are written whole, as the server has it now: another administrator may have written it since. */
  const change = async (name: 'boards' | 'widgets', edit: (kept: Fields[]) => Fields[]): Promise<void> => {
    await load();
    data[name] = recordsOf(fields(await put(name, { [name]: edit(data[name]) }))[name]);
  };
  /** A list with an item in the place of the one of its id, or at the end. */
  const withItem = (items: Fields[], item: Fields): Fields[] => (items.some((other) => other.id === item.id) ? items.map((other) => (other.id === item.id ? item : other)) : [...items, item]);

  /** The tiles of a dashboard as the server keeps them; a user's own widget has no place on one. */
  const cleanTiles = (tiles: Fields[]): Fields[] => tiles.filter((tile) => tile.kind !== 'widget' || tile.widget).map((tile) => Object.fromEntries(TILE_FIELDS.filter((name) => tile[name] !== undefined).map((name) => [name, tile[name]])));

  function show(): void {
    const shared = core.shared();
    $('admin-bar').hidden = false;
    $('admin-scope').querySelectorAll('button').forEach((button) => button.classList.toggle('active', (button.dataset.scope === 'shared') === Boolean(shared)));
    $('admin-settings').hidden = $('admin-save').hidden = !shared;
    $('admin-save', 'button').disabled = !(shared && shared.dirty);
    $('admin-note').textContent = shared
      ? t(shared.board.locked ? 'web.board.sharedNoteLocked' : 'web.board.sharedNote', { who: audience(shared.board).join(', ') || t('web.board.nobody') })
      : t('web.board.mineNote');
  }

  async function enterShared(id: unknown = null): Promise<void> {
    await load();
    const active = core.active();
    const kept = data.boards.find((candidate) => candidate.id === (id || active.id));
    // Without one, the built-in page or one of the administrator's own: the start of a new dashboard.
    const isNew = !kept;
    const board: Fields = kept || { id: newId('d'), name: active.own ? active.name : t('common.home'), icon: '', groups: ['all'], users: [], locked: false, kiosk: false, look: {}, isolated_app: '', tiles: cleanTiles(core.tiles()) };
    // The pictures of its icons come with the dashboard as users are sent it.
    const images = new Map(recordsOf(fields(recordsOf(core.server().boards).find((candidate) => candidate.id === board.id)).tiles).map((tile) => [tile.id, tile.image]));
    const working = copy(board);
    const tiles = recordsOf(working.tiles);
    working.tiles = tiles;
    tiles.forEach((tile) => { tile.image = images.get(tile.id) || (isNew ? fields(core.tiles().find((other) => other.id === tile.id)).image : '') || ''; });
    core.setShared({ board: working, dirty: isNew, isNew });
    core.setTiles(tiles);
    core.setEditing(true);
  }

  function exitShared(): void {
    core.setShared(null);
    core.selectBoard(core.active().id);
    core.render();
  }

  /** Leave the shared dashboard; with unsaved changes the administrator is asked first, and the leaving waits. */
  function leave(): boolean {
    const shared = core.shared();
    if (!shared) return true;
    if (!shared.dirty) {
      exitShared();
      return true;
    }
    void confirmDialog(t, { title: t('web.board.discardTitle'), message: t('web.board.discardMessage', { name: shared.board.name }), confirm: t('web.board.discard'), danger: true }).then((yes) => { if (yes) exitShared(); });
    return false;
  }

  async function save(): Promise<void> {
    const shared = core.shared();
    if (!shared) return;
    const board: Fields = { ...shared.board, tiles: cleanTiles(core.tiles()) };
    try {
      await change('boards', (boards) => withItem(boards, board));
    } catch (error) {
      host.notify(messageOf(error) ?? '', true);
      return;
    }
    core.setShared(null);
    // The administrator's own layout of it would hide what was just saved.
    delete fields(host.layout().boards)[String(board.id)];
    host.layout().active = board.id;
    await host.saveLayout();
    await core.reload();
    host.notify(t('web.board.sharedSaved', { name: board.name }));
  }

  const accessFields = (item: Fields): string => field(t('common.groups'), input('groups', listOf(item.groups).join(', '), 'list="admin-groups"'), t('web.board.groupsHint'))
    + field(t('common.users'), input('users', listOf(item.users).join(', ')), t('web.board.usersHint'))
    + `<datalist id="admin-groups"><option value="all">${data.groups.map((group) => `<option value="${escapeHtml(group)}">`).join('')}</datalist>`;

  function settingsWindow(): void {
    const shared = core.shared();
    if (!shared) return;
    const { board } = shared;
    const sessionApps: [unknown, unknown][] = [['', t('web.board.askEachTime')], ...host.apps().filter((app) => app.url_support).map((app): [unknown, unknown] => [app.id, app.name])];
    openWindow({
      title: t('web.board.dashboardSettings'),
      icon: 'fa-sliders-h',
      body: field(t('common.name'), input('name', board.name, 'maxlength="60"'))
        + field(t('web.board.icon'), input('icon', board.icon || '', 'placeholder="fa-home"'), t('web.board.tabIconHint'))
        + accessFields(board)
        + field(t('web.board.sessionApp'), select('isolated_app', sessionApps, board.isolated_app || ''), t('web.board.sessionAppHint'))
        + `<div class="form-group"><label><input type="checkbox" name="locked"${board.locked ? ' checked' : ''}> ${escapeHtml(t('web.board.locked'))}</label><small class="field-hint">${escapeHtml(t('web.board.lockedHint'))}</small></div>`
        + `<div class="form-group"><label><input type="checkbox" name="kiosk"${board.kiosk ? ' checked' : ''}> ${escapeHtml(t('web.board.kiosk'))}</label><small class="field-hint">${escapeHtml(t('web.board.kioskHint'))}</small></div>`,
      confirm: t('common.ok'),
      onConfirm: (win) => {
        const value = (name: string): string => control(win, name).value.trim();
        const checked = (name: string): boolean => { const box = control(win, name); return isTag(box, 'input') && box.checked; };
        if (!value('name')) throw new Error(t('web.board.needName'));
        if (value('icon') && !/^(fa[sbrl]? )?fa-[a-z0-9-]+$/.test(value('icon'))) throw new Error(t('web.board.tabIconHint'));
        Object.assign(board, { name: value('name'), icon: value('icon'), groups: list(value('groups')), users: list(value('users')), isolated_app: value('isolated_app'), locked: checked('locked'), kiosk: checked('kiosk') });
        const now = core.shared();
        if (now) now.dirty = true;
        core.render();
      },
    });
  }

  /** Every dashboard in the order users get them, to reorder, open for editing, copy, or delete. */
  async function manageWindow(): Promise<void> {
    await load();
    const rows = (): string => (data.boards.length ? data.boards.map((board, index) => `
      <li data-id="${escapeHtml(board.id)}">
        <span class="row-name"><b>${escapeHtml(board.name)}</b>${board.locked ? ' <i class="fas fa-lock"></i>' : ''}<small>${escapeHtml(audience(board).join(', ') || t('web.board.nobody'))}</small></span>
        <button type="button" class="tool" data-row="up" ${index ? '' : 'disabled'} title="${escapeHtml(t('web.home.moveEarlier'))}"><i class="fas fa-arrow-up"></i></button>
        <button type="button" class="tool" data-row="down" ${index < data.boards.length - 1 ? '' : 'disabled'} title="${escapeHtml(t('web.home.moveLater'))}"><i class="fas fa-arrow-down"></i></button>
        <button type="button" class="tool" data-row="edit" title="${escapeHtml(t('common.edit'))}"><i class="fas fa-pen"></i></button>
        <button type="button" class="tool" data-row="copy" title="${escapeHtml(t('web.board.duplicate'))}"><i class="fas fa-copy"></i></button>
        <button type="button" class="tool" data-row="delete" title="${escapeHtml(t('common.delete'))}"><i class="fas fa-trash"></i></button>
      </li>`).join('') : `<li class="grid-empty">${escapeHtml(t('web.board.noDashboards'))}</li>`);
    const win = openWindow({ title: t('web.board.allDashboards'), icon: 'fa-th-large', body: `<p class="field-hint">${escapeHtml(t('web.board.orderHint'))}</p><ul class="admin-rows">${rows()}</ul>`, wide: true });
    query(win, '.admin-rows').addEventListener('click', async (event) => {
      const button = closestTo(event, '[data-row]');
      const row = closestTo(event, 'li');
      if (!button || !row) return;
      const { id } = row.dataset;
      const action = button.dataset.row;
      if (action === 'edit') {
        closeWindow();
        if (leave()) {
          host.layout().active = id;
          await enterShared(id);
        }
        return;
      }
      const named = data.boards.find((board) => board.id === id)?.name;
      if (action === 'delete' && !(await confirmDialog(t, { title: t('web.board.deleteDashboard'), message: t('web.board.deleteDashboardConfirm', { name: named }), confirm: t('common.delete'), danger: true }))) return;
      try {
        await change('boards', (boards) => {
          const next = [...boards];
          const at = next.findIndex((board) => board.id === id);
          if (at < 0) return next;
          if (action === 'copy') next.splice(at + 1, 0, { ...copy(next[at]), id: newId('d'), name: withoutIsolates(t('web.board.copyOf', { name: next[at].name })) });
          else if (action === 'delete') next.splice(at, 1);
          else next.splice(Math.max(0, at + (action === 'up' ? -1 : 1)), 0, next.splice(at, 1)[0]);
          return next;
        });
        query(win, '.admin-rows').innerHTML = rows();
        if (!core.shared()) await core.reload();
      } catch (error) {
        host.notify(messageOf(error) ?? '', true);
      }
    });
  }

  // --- The widget library ---------------------------------------------------------

  const area = (name: string, value: unknown, rows = 3, attrs = ''): string => `<textarea name="${name}" rows="${rows}" spellcheck="false" ${attrs}>${escapeHtml(value || '')}</textarea>`;
  const lines = (value: unknown): string[] => String(value || '').split('\n').map((line) => line.trim()).filter(Boolean);
  const headerText = (headers: unknown): string => Object.entries(fields(headers)).map(([name, value]) => `${name}: ${value}`).join('\n');
  const readHeaders = (value: string): Record<string, string> => Object.fromEntries(lines(value).filter((line) => line.includes(':')).map((line) => [line.slice(0, line.indexOf(':')).trim(), line.slice(line.indexOf(':') + 1).trim()]));

  function mappingRows(mappings: unknown): string {
    const given = recordsOf(mappings);
    const rows: Fields[] = given.length ? given : [{ field: '', label: '', format: 'text', suffix: '' }];
    return rows.map((row) => `<div class="map-row" data-kept="${escapeHtml(JSON.stringify(row))}">
      ${input('map-field', typeof row.field === 'string' ? row.field : JSON.stringify(row.field), `placeholder="${escapeHtml(t('web.board.mapField'))}"`)}
      ${input('map-label', row.label || '', `placeholder="${escapeHtml(t('web.board.label'))}"`)}
      ${select('map-format', FORMATS.map((format) => [format, format]), row.format || 'text')}
      ${input('map-suffix', row.suffix || '', `placeholder="${escapeHtml(t('web.board.mapSuffix'))}" class="narrow"`)}
      <button type="button" class="tool" data-role="map-remove"><i class="fas fa-times"></i></button></div>`).join('');
  }

  function apiFields(config: Fields, prefix = ''): string {
    const dynamic = config.display === 'dynamic-list' || (config.mappings && !Array.isArray(config.mappings));
    const rowsOf = dynamic ? fields(config.mappings) : {};
    return field(t('web.board.address'), input(`${prefix}url`, config.url || '', 'placeholder="http://service.lan:8080/api/status"'), t('web.board.secretHint', { names: data.secrets.join(', ') || t('common.none') }))
      + `<div class="inline-row">${field(t('web.board.method'), select(`${prefix}method`, [['GET', 'GET'], ['POST', 'POST']], config.method || 'GET'))}
        ${prefix ? '' : field(t('web.board.display'), select('display', [['block', t('web.board.displayBlock')], ['list', t('web.board.displayList')], ['dynamic-list', t('web.board.displayRows')]], dynamic ? 'dynamic-list' : (config.display || 'block')))}</div>`
      + field(t('web.board.headers'), area(`${prefix}headers`, headerText(config.headers), 2, 'placeholder="X-Api-Key: {{secret.NAME}}"'), t('web.board.headersHint'))
      + field(t('web.board.body'), area(`${prefix}body`, config.body, 2))
      + (prefix ? '' : `<div class="display-fields" data-for="values">${field(t('web.board.mappings'), `<div class="map-rows">${mappingRows(dynamic ? [] : config.mappings)}</div><button type="button" class="secondary small" data-role="map-add"><i class="fas fa-plus"></i> ${escapeHtml(t('web.board.addValue'))}</button>`, t('web.board.mappingsHint'))}</div>
        <div class="display-fields" data-for="rows"><div class="inline-row">${field(t('web.board.rowsItems'), input('rows-items', rowsOf.items || '', 'placeholder="records"'))}${field(t('web.board.rowsName'), input('rows-name', rowsOf.name || '', 'placeholder="title"'))}</div>
          <div class="inline-row">${field(t('web.board.rowsValue'), input('rows-label', rowsOf.label || '', 'placeholder="status"'))}${field(t('web.board.rowsLimit'), input('rows-limit', rowsOf.limit || 8, 'inputmode="numeric" class="narrow"'))}</div></div>`);
  }

  /** A field of the answer: its path, or an object where it was written as one. */
  const fieldOf = (text: string): unknown => {
    try {
      return text.startsWith('{') ? JSON.parse(text) : text;
    } catch (e) {
      return text;
    }
  };

  /**
   * The request and the values of an `api` widget as the form has them.
   * @param win The form.
   * @param prefix What its fields' names start with.
   * @param kept The configuration it was opened with, whose settings the form does not show stay.
   * @returns The configuration.
   */
  function readApi(win: HTMLElement, prefix = '', kept: Fields = {}): Fields {
    const value = (name: string): string => { const found = named(win, name); return found ? found.value.trim() : ''; };
    const config: Fields = { url: value(`${prefix}url`), method: value(`${prefix}method`) || 'GET', headers: readHeaders(value(`${prefix}headers`)), body: value(`${prefix}body`) };
    if (prefix) return config;
    config.display = value('display');
    if (config.display === 'dynamic-list') {
      config.mappings = { ...(Array.isArray(kept.mappings) ? {} : fields(kept.mappings)), items: value('rows-items'), name: value('rows-name'), label: value('rows-label'), limit: Number(value('rows-limit')) || 8 };
    } else {
      config.mappings = [...win.querySelectorAll('.map-row')].map((row) => {
        const part = (name: string): string => control(row, name).value.trim();
        const held = row instanceof HTMLElement ? fields(JSON.parse(row.dataset.kept || '{}')) : {};
        return { ...held, field: fieldOf(part('map-field')), label: part('map-label'), format: part('map-format'), suffix: part('map-suffix') };
      }).filter((mapping) => mapping.field);
    }
    return config;
  }

  function typeFields(type: unknown, config: Fields): string {
    if (type === 'clock') return field(t('web.board.timezone'), input('timezone', config.timezone || '', 'placeholder="Europe/Berlin"'), t('web.board.timezoneHint')) + field(t('web.board.label'), input('label', config.label || ''));
    if (type === 'weather') {
      return `<div class="inline-row">${field(t('web.board.latitude'), input('latitude', config.latitude ?? ''))}${field(t('web.board.longitude'), input('longitude', config.longitude ?? ''))}</div>`
        + field(t('web.board.label'), input('label', config.label || ''))
        + field(t('web.board.units'), select('units', [['metric', t('web.board.metric')], ['imperial', t('web.board.imperial')]], config.units || 'metric'));
    }
    if (type === 'stocks') return field(t('web.board.symbols'), input('symbols', listOf(config.symbols).join(', '), 'placeholder="AAPL, MSFT, ^GSPC, BTC-USD"'), t('web.board.symbolsHint'));
    if (type === 'feed') return field(t('web.board.feedUrls'), area('urls', listOf(config.urls).join('\n'), 3, 'placeholder="https://"'), t('web.board.onePerLine')) + `<button type="button" class="secondary small" data-role="opml"><i class="fas fa-file-import"></i> ${escapeHtml(t('web.board.importOpml'))}</button>` + field(t('web.board.limit'), input('limit', config.limit || 8, 'inputmode="numeric" class="narrow"'));
    if (type === 'calendar') return field(t('web.board.calendarUrls'), area('urls', listOf(config.urls).join('\n'), 3, 'placeholder="https://"'), t('web.board.calendarHint')) + field(t('web.board.days'), input('days', config.days || 14, 'inputmode="numeric" class="narrow"'));
    if (type === 'api') return `<button type="button" class="secondary small" data-role="homepage"><i class="fas fa-file-import"></i> ${escapeHtml(t('web.board.fromHomepage'))}</button>${apiFields(config)}`;
    if (type === 'monitor') return field(t('web.board.sites'), area('sites', recordsOf(config.sites).map((site) => `${site.name} | ${site.url}`).join('\n'), 4, 'placeholder="Wiki | https://wiki.lan"'), t('web.board.sitesHint'));
    if (type === 'text') {
      // The times are kept in UTC and typed in the administrator's own zone.
      const local = (iso: unknown): string => {
        const when = typeof iso === 'string' && iso ? new Date(iso) : null;
        return when && !Number.isNaN(when.getTime()) ? new Date(when.getTime() - when.getTimezoneOffset() * 60000).toISOString().slice(0, 16) : '';
      };
      return field(t('web.board.notice'), area('text', config.text, 4)) + field(t('web.board.tone'), select('tone', ['neutral', 'info', 'success', 'warning', 'danger'].map((tone) => [tone, t(`web.board.tones.${tone}`)]), config.tone || 'neutral'))
        + `<div class="inline-row">${field(t('web.board.starts'), `<input type="datetime-local" name="starts" value="${local(config.starts)}">`)}${field(t('web.board.ends'), `<input type="datetime-local" name="ends" value="${local(config.ends)}">`)}</div><p class="field-hint">${escapeHtml(t('web.board.scheduleHint'))}</p>`;
    }
    if (type === 'frame') {
      return field(t('web.board.frameHtml'), area('html', config.html, 8, 'class="code"'), t('web.board.frameHint'))
        + `<details${config.source ? ' open' : ''}><summary>${escapeHtml(t('web.board.frameSource'))}</summary><p class="field-hint">${escapeHtml(t('web.board.frameSourceHint'))}</p>${apiFields(fields(config.source), 'source-')}</details>`;
    }
    if (type === 'embed') return field(t('web.board.address'), input('url', config.url || '', 'placeholder="https://"'), t('web.board.embedHint'));
    return '';
  }

  function readType(win: HTMLElement, type: unknown, kept: Fields): Fields {
    const value = (name: string): string => { const found = named(win, name); return found ? found.value.trim() : ''; };
    // A decimal comma is one of the number's own; a blank is no place on the equator.
    const degrees = (name: string): number | null => { const text = value(name).replace(',', '.'); return text === '' ? null : Number(text); };
    if (type === 'clock') return { ...kept, timezone: value('timezone'), label: value('label') };
    if (type === 'weather') return { latitude: degrees('latitude'), longitude: degrees('longitude'), label: value('label'), units: value('units') };
    if (type === 'stocks') return { symbols: value('symbols').split(/[\s,]+/).filter(Boolean) };
    if (type === 'feed') return { ...kept, urls: lines(value('urls')), limit: Number(value('limit')) || 8 };
    if (type === 'calendar') return { ...kept, urls: lines(value('urls')), days: Number(value('days')) || 14 };
    if (type === 'api') return readApi(win, '', kept);
    if (type === 'monitor') return { sites: lines(value('sites')).map((line) => ({ name: line.split('|')[0].trim(), url: (line.split('|')[1] || '').trim() })) };
    if (type === 'text') {
      const utc = (name: string): string => (value(name) ? new Date(value(name)).toISOString() : '');
      return { text: value('text'), tone: value('tone'), starts: utc('starts'), ends: utc('ends') };
    }
    if (type === 'frame') return { html: control(win, 'html').value, ...(value('source-url') ? { source: readApi(win, 'source-') } : {}) };
    if (type === 'embed') return { url: value('url') };
    return {};
  }

  function widgetWindow(widget: Fields | null | undefined): void {
    const item: Fields = widget ? copy(widget) : { id: newId('w'), name: '', type: 'feed', config: {}, groups: ['all'], users: [], refresh: 0, w: 3, h: 2 };
    const types = data.types.filter((type) => type !== 'notes');
    const draw = (win: HTMLElement): void => {
      query(win, '.type-fields').innerHTML = typeFields(item.type, fields(item.config));
      const display = named(win, 'display');
      const sync = (): void => {
        queryAll(win, '.display-fields').forEach((block) => { block.hidden = (block.dataset.for === 'rows') !== (display && display.value === 'dynamic-list'); });
      };
      if (display) display.onchange = sync;
      sync();
    };
    const read = (win: HTMLElement): Fields => {
      const value = (name: string): string => control(win, name).value.trim();
      return { ...item, name: value('name'), type: item.type, config: readType(win, item.type, fields(item.config)), groups: list(value('groups')), users: list(value('users')), refresh: Number(value('refresh')) || 0, w: Number(value('w')) || 3, h: Number(value('h')) || 2 };
    };
    const win = openWindow({
      title: t(widget ? 'web.board.editWidget' : 'web.board.addWidget'),
      icon: 'fa-puzzle-piece',
      wide: true,
      body: `<div class="inline-row">${field(t('common.name'), input('name', item.name, 'maxlength="80"'))}${field(t('web.board.type'), select('type', types.map((type): [unknown, unknown] => [type, t(`web.board.types.${type}`)]), item.type))}</div>
        <div class="type-fields"></div>
        <div class="inline-row">${field(t('web.board.refresh'), input('refresh', item.refresh || '', `inputmode="numeric" class="narrow" placeholder="${escapeHtml(t('web.board.automatic'))}"`))}
          ${field(t('web.board.width'), input('w', item.w, 'inputmode="numeric" class="narrow"'))}${field(t('web.board.height'), input('h', item.h, 'inputmode="numeric" class="narrow"'))}</div>
        ${accessFields(item)}
        <div class="form-group"><button type="button" class="secondary" data-role="test"><i class="fas fa-vial"></i> ${escapeHtml(t('web.board.test'))}</button>
          <div class="widget-preview widget-tile" hidden><div class="widget-body"></div></div></div>`,
      onConfirm: async (form) => {
        const made = read(form);
        if (!made.name) throw new Error(t('web.board.needName'));
        await change('widgets', (widgets) => withItem(widgets, made));
        await core.reload();
        await libraryWindow(form);
        return false;
      },
    });
    const kind = control(win, 'type');
    kind.addEventListener('change', () => {
      item.type = kind.value;
      item.config = {};
      draw(win);
    });
    win.addEventListener('click', async (event) => {
      const role = closestTo(event, '[data-role]')?.dataset.role;
      if (role === 'map-add') query(win, '.map-rows').insertAdjacentHTML('beforeend', mappingRows([]));
      else if (role === 'map-remove') closestTo(event, '.map-row')?.remove();
      else if (role === 'homepage') homepageWindow(read(win));
      else if (role === 'opml') {
        const file = await core.pickFile('.opml,.xml,text/xml,text/x-opml');
        const feeds = file ? opmlFeeds(file.text) : [];
        const box = named(win, 'urls');
        if (!feeds.length) host.notify(t('web.board.noFeeds'), true);
        else if (box) box.value = [...new Set([...lines(box.value), ...feeds])].slice(0, 10).join('\n');
      }
      else if (role === 'test') {
        const preview = query(win, '.widget-preview');
        const body = query(preview, '.widget-body');
        preview.hidden = false;
        preview.className = `widget-preview widget-tile type-${item.type}`;
        body.dataset.stamp = '';
        body.innerHTML = '<span class="inline-spinner"></span>';
        try {
          const made = read(win);
          drawWidget(body, String(made.type), widgetAnswer(await host.fetch('/api/admin/dashboards/widgets/test', { method: 'POST', body: JSON.stringify({ type: made.type, config: made.config }) })), { t, locale: host.locale });
        } catch (error) {
          drawWidgetFailure(body, messageOf(error) ?? '');
        }
      }
    });
    draw(win);
  }

  /** Take a Homepage `customapi` definition, pasted as YAML, as the widget's configuration. */
  function homepageWindow(item: Fields): void {
    openWindow({
      title: t('web.board.fromHomepage'),
      icon: 'fa-file-import',
      wide: true,
      body: field(t('web.board.homepageYaml'), area('yaml', '', 12, 'class="code" placeholder="widget:\n  type: customapi\n  url: http://service.lan/api\n  mappings:\n    - field: status\n      label: Status"'), t('web.board.homepageHint')),
      confirm: t('web.board.import'),
      onConfirm: async (win) => {
        const made = fields(await host.fetch('/api/admin/dashboards/widgets/homepage', { method: 'POST', body: JSON.stringify({ text: control(win, 'yaml').value }) }));
        if (win.isConnected) widgetWindow({ ...item, type: 'api', config: made.config, refresh: made.refresh });
        return false;
      },
    });
  }

  /**
   * Show the widget library.
   * @param before The window it takes the place of; one closed by the time the library is read keeps it from opening.
   */
  async function libraryWindow(before?: HTMLElement): Promise<void> {
    await load();
    if (before && !before.isConnected) return;
    const rows = data.widgets.length ? data.widgets.map((widget) => `
      <li data-id="${escapeHtml(widget.id)}"><i class="fas ${WIDGET_ICONS[String(widget.type)] || 'fa-puzzle-piece'}"></i>
        <span class="row-name"><b>${escapeHtml(widget.name)}</b><small>${escapeHtml(`${t(`web.board.types.${widget.type}`)} · ${audience(widget).join(', ') || t('web.board.nobody')}`)}</small></span>
        <button type="button" class="tool" data-row="edit" title="${escapeHtml(t('common.edit'))}"><i class="fas fa-pen"></i></button>
        <button type="button" class="tool" data-row="delete" title="${escapeHtml(t('common.delete'))}"><i class="fas fa-trash"></i></button></li>`).join('')
      : `<li class="grid-empty">${escapeHtml(t('web.board.noLibrary'))}</li>`;
    const win = openWindow({
      title: t('web.board.widgetLibrary'),
      icon: 'fa-puzzle-piece',
      wide: true,
      body: `<p class="field-hint">${escapeHtml(t('web.board.libraryHint'))}</p><ul class="admin-rows">${rows}</ul>
        <button type="button" class="secondary" data-role="add-widget"><i class="fas fa-plus"></i> ${escapeHtml(t('web.board.addWidget'))}</button>`,
    });
    win.addEventListener('click', async (event) => {
      if (closestTo(event, '[data-role="add-widget"]')) return widgetWindow(null);
      const button = closestTo(event, '[data-row]');
      const row = closestTo(event, 'li');
      if (!button || !row) return null;
      const widget = data.widgets.find((candidate) => candidate.id === row.dataset.id);
      if (button.dataset.row === 'edit') return widgetWindow(widget);
      if (!widget) return null;
      if (!(await confirmDialog(t, { title: t('web.board.deleteWidget'), message: t('web.board.deleteWidgetConfirm', { name: widget.name }), confirm: t('common.delete'), danger: true }))) return null;
      try {
        await change('widgets', (widgets) => widgets.filter((candidate) => candidate.id !== widget.id));
        await core.reload();
      } catch (error) {
        host.notify(messageOf(error) ?? '', true);
      }
      return libraryWindow(win);
    });
  }

  const report = (error: unknown): void => host.notify(messageOf(error) ?? '', true);
  $('admin-scope').addEventListener('click', (event) => {
    const button = closestTo(event, '[data-scope]');
    if (!button) return;
    if (button.dataset.scope === 'shared' && !core.shared()) enterShared().catch(report);
    else if (button.dataset.scope === 'mine') leave();
  });
  $('admin-settings').addEventListener('click', settingsWindow);
  $('admin-save').addEventListener('click', save);
  $('admin-manage').addEventListener('click', () => manageWindow().catch(report));
  $('admin-widgets').addEventListener('click', () => libraryWindow().catch(report));

  core.attach({ show, leave });
}
