/**
 * The Browser Policies tab of the admin page: named sets of browser settings
 * that installed applications start their sessions under.
 *
 * The list shows every policy with the applications that name it. The editor
 * has a tab per browser engine, drawn from the engine's catalog
 * (`GET /api/admin/browser-policies/catalog/<engine>`): the catalog's common
 * policies first, then whatever else the policy sets, and a search and a
 * group filter over every policy the engine reads. A row is a policy; ticking
 * it sets the policy and shows a control made from its schema: a select, a
 * number, a text, a list with a line per value, fields for an object's
 * properties, and JSON for anything deeper. The JSON view shows an engine's
 * part as the file a browser reads and takes a pasted one. A deprecated
 * policy is listed only while the policy sets it or once asked for.
 * @module
 */

import { secureFetch } from '../lib/api.ts';
import { confirmDialog } from '../lib/modal.ts';
import { holding } from '../lib/holding.ts';
import { withoutIsolates } from '../lib/direction.ts';
import { byCodeUnits, escapeHtml, showToast } from '../lib/dom.ts';
import { byId as $, checkedIn, closestTo, inputText, query as part, queryAll, valueIn } from '../lib/elements.ts';
import type { Translator } from '../lib/i18n.ts';
import { fields, listOf, messageOf, recordsOf, stringOr, type Fields } from '../lib/narrow.ts';

const copy = (value: unknown): unknown => JSON.parse(JSON.stringify(value));
const ENGINES = ['chromium', 'firefox'];
const MAX_RESULTS = 60;
// The schema types whose control already shows every value a policy can hold.
const SCALARS = new Set<unknown>(['boolean', 'integer', 'number']);

/** What the page that shows the tab gives it. */
export interface BrowserPolicyOptions {
  t: Translator;
  /** The locale the catalogs are asked for in. */
  locale?: string;
  /** Takes the policies' ids and names, for the installed application form. */
  setPolicies: (policies: { id: unknown; name: unknown }[]) => void;
}

/** A policy of an engine's catalog, read field by field but for what the lists search and sort by. */
type Definition = Fields & {
  name: string;
  schema: Fields;
  /** The name, the title, and the description in lower case, which a search runs over. */
  hay: string;
};

/** An engine's catalog, with its policies by name. */
interface Catalog {
  policies: Definition[];
  groups: Fields[];
  byName: Record<string, Definition | undefined>;
  common: Definition[];
}

/** The policy in the editor: its engines' parts, each policy's value by its name. */
interface Draft {
  id: unknown;
  name: unknown;
  chromium: Fields;
  chromium_recommended: Fields;
  firefox: Fields;
}

/** What takes a control's new value; `undefined` leaves an optional value out. */
type Change = (value: unknown) => void;

let t: Translator;
let deps: BrowserPolicyOptions;
let wired = false;
// What the server said last: the policies and where each engine's file is mounted.
let data: { policies: Fields[]; paths: Fields } = { policies: [], paths: {} };
// Each engine's catalog once fetched, with its policies by name.
const catalogs: Record<string, Catalog | undefined> = {};
// The policy in the editor and what of it is shown.
let draft: Draft | null = null;
let dirty = false;
let engine = 'chromium';
let query = '';
let group = '';
let onlySet = false;
let showDeprecated = false;
let jsonMode = false;
// JSON boxes holding text that does not parse, which holds a save back.
const invalid = new Set<string>();
let searchTimer: ReturnType<typeof setTimeout> | undefined;

const tk = (key: string, vars?: Record<string, unknown>): string => t(`options.browserPolicies.${key}`, vars);

/** What an attribute of `el` holds: text, a flag, or, under `on<event>`, a listener. */
type AttrValue = string | number | boolean | null | undefined | ((event: Event) => void);
/** What `el` puts into an element: a node or text, and nothing for the rest. */
type Child = Node | string | null | undefined | false;

/**
 * Make an element.
 * @param tag Its tag.
 * @param attrs Its attributes: `class` and `text` set those, `on<event>` listens, a true flag is set empty, and
 *   false, null, and undefined leave the attribute out.
 * @param children What goes into it, lists of them included.
 * @returns The element.
 */
function el<K extends keyof HTMLElementTagNameMap>(tag: K, attrs: Record<string, AttrValue> = {}, ...children: (Child | Child[])[]): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  Object.entries(attrs).forEach(([key, value]) => {
    if (value === false || value === null || value === undefined) return;
    if (typeof value === 'function') {
      if (key.startsWith('on')) node.addEventListener(key.slice(2), value);
    } else if (key === 'class') node.className = String(value);
    else if (key === 'text') node.textContent = String(value);
    else node.setAttribute(key, value === true ? '' : String(value));
  });
  children.flat().forEach((child) => {
    if (child !== null && child !== undefined && child !== false) node.append(child);
  });
  return node;
}

/** A value of the catalog as an attribute of `el`: a flag as it is, nothing for null, and any other as its text. */
const attr = (value: unknown): string | boolean | undefined => (typeof value === 'boolean' ? value : value === null || value === undefined ? undefined : String(value));

const isObject = (value: unknown): value is Fields => value !== null && typeof value === 'object' && !Array.isArray(value);
const count = (held: unknown): number => Object.keys(fields(held)).length;

// --- The draft: an engine's enforced part, and Chromium's defaults ----------------

/**
 * The policy in the editor.
 * @returns The draft.
 * @throws Error Where the editor holds none.
 */
function editing(): Draft {
  if (!draft) throw new Error('No policy is in the editor.');
  return draft;
}

/**
 * The catalog of the engine shown.
 * @returns The catalog.
 * @throws Error Before the catalogs were fetched.
 */
function shownCatalog(): Catalog {
  const catalog = catalogs[engine];
  if (!catalog) throw new Error(`The ${engine} catalog is not loaded.`);
  return catalog;
}

function levelOf(kind: string | undefined, name: string): string {
  return kind === 'chromium' && name in editing().chromium_recommended ? 'recommended' : 'managed';
}

function partOf(kind: string | undefined, level: string): Fields {
  if (kind === 'firefox') return editing().firefox;
  return level === 'recommended' ? editing().chromium_recommended : editing().chromium;
}

const isSet = (kind: string | undefined, name: string): boolean => name in partOf(kind, 'managed') || (kind === 'chromium' && name in editing().chromium_recommended);
const valueOf = (kind: string, name: string): unknown => partOf(kind, levelOf(kind, name))[name];
const setCount = (kind: string | undefined): number => count(partOf(kind, 'managed')) + (kind === 'chromium' ? count(editing().chromium_recommended) : 0);

function setValue(kind: string, name: string, value: unknown): void {
  partOf(kind, levelOf(kind, name))[name] = value;
  touched();
}

/** Forget what does not parse in a policy's JSON boxes, which are gone with the text. */
function forget(name: string): void {
  [...invalid].filter((key) => key === name || key.startsWith(`${name}.`)).forEach((key) => invalid.delete(key));
}

function unset(kind: string, name: string): void {
  delete partOf(kind, 'managed')[name];
  if (kind === 'chromium') delete editing().chromium_recommended[name];
  touched();
}

function touched(): void {
  dirty = true;
  paintTabs();
}

/** What a policy holds when it is first ticked. */
function initial(definition: Definition): unknown {
  const { schema } = definition;
  if (schema.enum) return listOf(schema.enum)[0];
  if (schema.type === 'boolean') return true;
  if (schema.type === 'integer' || schema.type === 'number') return schema.minimum ?? 0;
  if (schema.type === 'string') return '';
  if (schema.type === 'array') return [];
  if (schema.type === 'object' && schema.properties) return {};
  return definition.example !== undefined ? copy(definition.example) : {};
}

// --- The list --------------------------------------------------------------------

async function refresh(): Promise<void> {
  try {
    const answer = fields(await secureFetch('/api/admin/browser-policies', { method: 'GET' }));
    data = { policies: recordsOf(answer.policies), paths: fields(answer.paths) };
  } catch (error) {
    showToast(messageOf(error) ?? '', true);
    return;
  }
  deps.setPolicies(data.policies.map(({ id, name }) => ({ id, name })));
  renderList();
}

function renderList(): void {
  const tbody = part(document, '#bp-table tbody');
  if (!data.policies.length) {
    tbody.innerHTML = `<tr><td colspan="5" class="bp-empty">${escapeHtml(tk('none'))}</td></tr>`;
    return;
  }
  tbody.innerHTML = data.policies.map((policy) => {
    const used = listOf(policy.used_by);
    return `
      <tr data-id="${escapeHtml(policy.id)}">
        <td><bdi>${escapeHtml(policy.name)}</bdi></td>
        <td>${escapeHtml(tk('policyCount', { count: count(policy.chromium) + count(policy.chromium_recommended) }))}</td>
        <td>${escapeHtml(tk('policyCount', { count: count(policy.firefox) }))}</td>
        <td>${used.length ? escapeHtml(used.join(', ')) : `<span class="bp-muted">${escapeHtml(tk('unused'))}</span>`}</td>
        <td class="actions-cell">
          <button class="warning" data-act="edit">${escapeHtml(t('common.edit'))}</button>
          <button class="secondary" data-act="copy">${escapeHtml(tk('duplicate'))}</button>
          <button class="danger" data-act="delete" ${used.length ? `disabled title="${escapeHtml(tk('inUse', { names: used.join(', ') }))}"` : ''}>${used.length ? '<i class="fas fa-lock"></i> ' : ''}${escapeHtml(t('common.delete'))}</button>
        </td>
      </tr>`;
  }).join('');
}

async function onListClick(event: Event): Promise<void> {
  const button = closestTo(event, 'button[data-act]');
  const listed = closestTo(event, 'tr');
  if (!button || !listed) return;
  const policy = data.policies.find((item) => item.id === listed.dataset.id);
  if (!policy) return;
  if (button.dataset.act === 'edit') {
    await openEditor(policy);
  } else if (button.dataset.act === 'copy') {
    await openEditor({ ...policy, id: '', name: withoutIsolates(tk('copyOf', { name: policy.name })) }, true);
  } else if (button.dataset.act === 'delete') {
    const sure = await confirmDialog(t, {
      title: tk('deleteTitle'), message: tk('confirmDelete', { name: policy.name }), confirm: t('common.delete'), danger: true,
    });
    if (!sure) return;
    try {
      await secureFetch(`/api/admin/browser-policies/${policy.id}`, { method: 'DELETE' });
    } catch (error) {
      showToast(messageOf(error) ?? '', true);
    }
    await refresh();
  }
}

// --- The editor ------------------------------------------------------------------

async function loadCatalogs(): Promise<void> {
  await Promise.all(ENGINES.filter((kind) => !catalogs[kind]).map(async (kind) => {
    const answer = fields(await secureFetch(`/api/admin/browser-policies/catalog/${kind}?lang=${encodeURIComponent(deps.locale || '')}`, { method: 'GET' }));
    const byName: Record<string, Definition | undefined> = {};
    const policies = recordsOf(answer.policies).map((policy): Definition => {
      const definition = { ...policy, name: String(policy.name), schema: fields(policy.schema), hay: `${policy.name}\n${policy.title}\n${policy.description}`.toLowerCase() };
      byName[definition.name] = definition;
      return definition;
    });
    const common = policies.filter((policy) => policy.common).sort((a, b) => Number(a.common) - Number(b.common));
    catalogs[kind] = { policies, groups: recordsOf(answer.groups), byName, common };
  }));
}

async function openEditor(policy: Fields, changed = false): Promise<void> {
  try {
    await loadCatalogs();
  } catch (error) {
    showToast(messageOf(error) ?? '', true);
    return;
  }
  const opened: Draft = {
    id: policy.id || '',
    name: policy.name || '',
    chromium: fields(copy(policy.chromium || {})),
    chromium_recommended: fields(copy(policy.chromium_recommended || {})),
    firefox: fields(copy(policy.firefox || {})),
  };
  draft = opened;
  dirty = changed;
  engine = 'chromium';
  query = '';
  group = '';
  onlySet = false;
  jsonMode = false;
  $('bp-list').style.display = 'none';
  $('bp-editor').style.display = '';
  $('bp-editor-title').textContent = opened.id ? tk('editPolicy', { name: opened.name }) : tk('newPolicy');
  $('bp-name', 'input').value = inputText(opened.name);
  $('bp-search', 'input').value = '';
  $('bp-only-set', 'input').checked = false;
  $('bp-deprecated', 'input').checked = false;
  showDeprecated = false;
  paint();
}

async function closeEditor(): Promise<void> {
  if (dirty) {
    const sure = await confirmDialog(t, { title: tk('discardTitle'), message: tk('confirmDiscard'), confirm: tk('discard'), danger: true });
    if (!sure) return;
  }
  draft = null;
  $('bp-editor').style.display = 'none';
  $('bp-list').style.display = '';
  await refresh();
}

async function save(): Promise<void> {
  if (invalid.size) {
    showToast(tk('fixJson'), true);
    return;
  }
  const edited = editing();
  const body = {
    name: $('bp-name', 'input').value.trim(),
    chromium: edited.chromium,
    chromium_recommended: edited.chromium_recommended,
    firefox: edited.firefox,
  };
  if (!body.name) {
    showToast(tk('nameRequired'), true);
    $('bp-name').focus();
    return;
  }
  try {
    await secureFetch(edited.id ? `/api/admin/browser-policies/${edited.id}` : '/api/admin/browser-policies', {
      method: edited.id ? 'PUT' : 'POST', body: JSON.stringify(body),
    });
  } catch (error) {
    showToast(messageOf(error) ?? '', true);
    return;
  }
  showToast(tk('saved', { name: body.name }));
  dirty = false;
  await closeEditor();
}

function paintTabs(): void {
  queryAll(document, '#bp-engines button').forEach((button) => {
    const kind = button.dataset.engine;
    button.classList.toggle('active', kind === engine);
    part(button, '.bp-tab-count').textContent = String(setCount(kind) || '');
  });
}

function paint(): void {
  const catalog = shownCatalog();
  paintTabs();
  const select = $('bp-group', 'select');
  select.innerHTML = '';
  select.add(new Option(tk('allGroups'), ''));
  catalog.groups.forEach((item) => select.add(new Option(stringOr(item.title), stringOr(item.id))));
  select.value = group;
  $('bp-search', 'input').placeholder = tk('searchPlaceholder', { count: catalog.policies.length });
  $('bp-json').classList.toggle('active', jsonMode);
  part(document, '#bp-editor .bp-toolbar').classList.toggle('bp-json-on', jsonMode);

  const paths = $('bp-paths');
  paths.innerHTML = '';
  paths.append(
    el('summary', { text: tk('whereApplied') }),
    el('p', { class: 'description', text: tk(engine === 'firefox' ? 'pathsFirefox' : 'pathsChromium') }),
    el('ul', {}, recordsOf(data.paths[engine]).map((item) => el('li', {}, `${item.browser} `, el('code', { text: attr(item.path) })))),
  );
  paintBody();
}

/** A deprecated policy stays out of the lists unless the policy sets it or it was asked for. */
const hidden = (policy: Definition): boolean => Boolean(policy.deprecated) && !showDeprecated && !isSet(engine, policy.name);

function matches(): Definition[] {
  const catalog = shownCatalog();
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  const found = catalog.policies.filter((policy) => {
    if (group && policy.group !== group) return false;
    if (hidden(policy)) return false;
    return words.every((word) => policy.hay.includes(word));
  });
  const first = words[0] || '';
  const rank = (policy: Definition): number => (policy.name.toLowerCase().includes(first) ? 0 : String(policy.title).toLowerCase().includes(first) ? 1 : 2);
  return first ? found.sort((a, b) => rank(a) - rank(b)) : found;
}

/** The policies the part holds that the catalog lacks, as definitions that take any JSON. */
function uncatalogued(): Definition[] {
  const catalog = shownCatalog();
  const names = [...Object.keys(partOf(engine, 'managed')), ...(engine === 'chromium' ? Object.keys(editing().chromium_recommended) : [])];
  return names.filter((name) => !catalog.byName[name]).sort(byCodeUnits).map((name) => ({ name, title: name, description: tk('uncataloguedHelp'), schema: {}, unknown: true, hay: '' }));
}

function paintBody(): void {
  const body = $('bp-body');
  invalid.clear();
  body.innerHTML = '';
  if (jsonMode) {
    body.append(jsonView());
    return;
  }
  const catalog = shownCatalog();
  const keep = (list: Definition[]): Definition[] => (onlySet ? list.filter((policy) => isSet(engine, policy.name)) : list);
  const section = (title: string, list: Definition[], note: string): void => {
    if (!list.length && !note) return;
    body.append(el('h4', { class: 'bp-section', text: title }));
    if (note) body.append(el('p', { class: 'description', text: note }));
    list.forEach((policy) => body.append(row(policy)));
  };
  if (query || group) {
    const found = keep(matches());
    section(tk('results', { count: found.length }), found.slice(0, MAX_RESULTS), found.length ? '' : tk('noResults'));
    if (found.length > MAX_RESULTS) body.append(el('p', { class: 'description', text: tk('moreResults', { count: found.length - MAX_RESULTS }) }));
    return;
  }
  const others = [
    ...catalog.policies.filter((policy) => !policy.common && isSet(engine, policy.name)),
    ...uncatalogued(),
  ];
  section(tk('common'), keep(catalog.common.filter((policy) => !hidden(policy))), tk('commonHelp'));
  section(tk('others', { count: others.length }), others, others.length ? '' : tk('othersHelp', { count: catalog.policies.length }));
}

function row(definition: Definition): HTMLElement {
  const kind = engine;
  const set = isSet(kind, definition.name);
  const badges = [];
  if (definition.unknown) badges.push(el('span', { class: 'pill off', text: tk('uncatalogued') }));
  if (definition.deprecated) badges.push(el('span', { class: 'pill off', text: tk('deprecated') }));
  if (definition.since) badges.push(el('span', { class: 'pill', text: tk(kind === 'firefox' ? 'sinceFirefox' : 'sinceChromium', { version: definition.since }) }));
  if (definition.restart) badges.push(el('span', { class: 'pill', text: tk('restart') }));
  const description: HTMLParagraphElement = el('p', {
    class: 'bp-desc',
    text: attr(definition.description),
    title: tk('showAll'),
    onclick: () => description.classList.toggle('open'),
  });
  const box = el('input', {
    type: 'checkbox',
    checked: set,
    'aria-label': definition.name,
    onchange: (event) => {
      if (checkedIn(event)) setValue(kind, definition.name, initial(definition));
      else unset(kind, definition.name);
      forget(definition.name);
      const drawn = row(definition);
      node.replaceWith(drawn);
      drawn.querySelector('input')?.focus({ preventScroll: true });
    },
  });
  box.checked = set;
  const named = definition.title && definition.title !== definition.name;
  const head = el('div', { class: 'bp-row-head' },
    el('label', { class: 'bp-set' }, box),
    el('div', { class: 'bp-row-text' },
      el('div', { class: 'bp-row-title' }, named ? el('strong', { text: attr(definition.title) }) : null, el('code', { text: definition.name }), badges),
      description,
    ),
  );
  const node = el('div', { class: `bp-row${set ? ' set' : ''}` }, head);
  if (!set) return node;

  const bodyNode = el('div', { class: 'bp-row-body' });
  const draw = (): void => {
    bodyNode.innerHTML = '';
    bodyNode.append(control(definition.schema, valueOf(kind, definition.name), (value) => setValue(kind, definition.name, value), false, 0, definition.name));
    const extras = el('div', { class: 'bp-extras' });
    if (kind === 'chromium' && (definition.recommended || levelOf(kind, definition.name) === 'recommended')) {
      const soft = el('input', {
        type: 'checkbox',
        onchange: (event) => {
          const value = valueOf(kind, definition.name);
          unset(kind, definition.name);
          partOf(kind, checkedIn(event) ? 'recommended' : 'managed')[definition.name] = value;
          touched();
        },
      });
      soft.checked = levelOf(kind, definition.name) === 'recommended';
      extras.append(el('label', { class: 'bk-check', title: tk('userMayChangeHelp') }, soft, tk('userMayChange')));
    }
    if (definition.example !== undefined && !SCALARS.has(definition.schema.type) && !definition.schema.enum) {
      extras.append(el('button', {
        type: 'button',
        class: 'secondary',
        text: tk('useExample'),
        onclick: () => {
          forget(definition.name);
          setValue(kind, definition.name, copy(definition.example));
          draw();
        },
      }));
    }
    if (extras.children.length) bodyNode.append(extras);
  };
  draw();
  node.append(bodyNode);
  return node;
}

// --- Controls, made from a schema ------------------------------------------------

/**
 * Make the control of a value.
 * @param schema The catalog's schema of the value.
 * @param value What it holds.
 * @param change Called with the new value; `undefined` leaves an optional value out.
 * @param optional A property of an object, which an empty control leaves out.
 * @param depth How many objects the control is inside.
 * @param key What names the control among the JSON boxes.
 * @returns The control.
 */
function control(schema: Fields, value: unknown, change: Change, optional: boolean, depth: number, key: string): HTMLElement {
  if (schema.enum) return choice(listOf(schema.enum), listOf(schema['x-labels']), value, change, optional);
  if (schema.type === 'boolean') return choice([true, false], [tk('enabled'), tk('disabled')], value, change, optional);
  if (schema.type === 'integer' || schema.type === 'number') {
    return el('input', {
      type: 'number',
      value: attr(value ?? ''),
      min: attr(schema.minimum),
      max: attr(schema.maximum),
      step: schema.type === 'integer' ? 1 : 'any',
      oninput: (event) => {
        const text = valueIn(event);
        if (text === '') change(optional ? undefined : 0);
        else change(Number(text));
      },
    });
  }
  if (schema.type === 'string') {
    return el('input', {
      type: 'text',
      value: typeof value === 'string' ? value : '',
      spellcheck: 'false',
      placeholder: schema.format === 'url' ? 'https://' : null,
      oninput: (event) => change(optional && !valueIn(event) ? undefined : valueIn(event)),
    });
  }
  const items = fields(schema.items);
  if (schema.type === 'array' && items.enum) return checks(items, listOf(value), change, optional);
  if (schema.type === 'array' && items.type === 'string') {
    const lines = listOf(value).filter((item) => typeof item === 'string');
    const area = el('textarea', {
      rows: Math.min(10, Math.max(3, lines.length + 1)),
      spellcheck: 'false',
      placeholder: tk('onePerLine'),
      oninput: (event) => {
        const list = valueIn(event).split('\n').map((line) => line.trim()).filter(Boolean);
        change(optional && !list.length ? undefined : list);
      },
    });
    area.value = lines.join('\n');
    return area;
  }
  if (schema.type === 'object' && schema.properties && depth < 2 && (value === undefined || isObject(value))) {
    return objectFields(schema, isObject(value) ? value : {}, change, optional, depth, key);
  }
  return json(value, change, optional, key);
}

function choice(values: unknown[], labels: unknown[], value: unknown, change: Change, optional: boolean): HTMLSelectElement {
  const select = el('select', { onchange: (event) => change(valueIn(event) === '' ? undefined : JSON.parse(valueIn(event))) });
  if (optional) select.add(new Option(tk('notSet'), ''));
  values.forEach((item, index) => {
    const label = labels[index] && String(labels[index]) !== String(item) ? `${labels[index]} (${item})` : String(labels[index] || item);
    select.add(new Option(label, JSON.stringify(item)));
  });
  const held = JSON.stringify(value);
  if (value !== undefined && !values.some((item) => JSON.stringify(item) === held)) select.add(new Option(String(value), held));
  select.value = value === undefined ? '' : held;
  return select;
}

function checks(items: Fields, value: unknown[], change: Change, optional: boolean): HTMLElement {
  const picked = new Set(value);
  const offered = listOf(items.enum);
  return el('div', { class: 'bp-checks' }, offered.map((item, index) => {
    const box = el('input', {
      type: 'checkbox',
      onchange: (event) => {
        if (checkedIn(event)) picked.add(item);
        else picked.delete(item);
        const list = offered.filter((entry) => picked.has(entry));
        change(optional && !list.length ? undefined : list);
      },
    });
    box.checked = picked.has(item);
    return el('label', { class: 'bk-check' }, box, String(listOf(items['x-labels'])[index] || item));
  }));
}

/** The fields of an object's properties, each the control of its own schema. */
function objectFields(schema: Fields, value: Fields, change: Change, optional: boolean, depth: number, key: string): HTMLElement {
  const held = { ...value };
  const report = (): void => change(optional && !Object.keys(held).length ? undefined : { ...held });
  const required = new Set(listOf(schema.required));
  const properties = fields(schema.properties);
  const known = Object.entries(properties).map(([name, property]): [string, Fields] => [name, fields(property)]).map(([name, sub]) => el('div', { class: 'bp-field' },
    el('div', { class: 'bp-field-name' }, el('code', { text: name }), required.has(name) ? el('em', { class: 'bk-required', text: ' *' }) : null,
      sub.description ? el('small', { text: attr(sub.description) }) : null),
    control(sub, held[name], (next) => {
      if (next === undefined) delete held[name];
      else held[name] = next;
      report();
    }, true, depth + 1, `${key}.${name}`),
  ));
  // Properties the schema does not name stay in the value untouched.
  const extra = Object.keys(held).filter((name) => !(name in properties));
  const note = extra.length ? el('p', { class: 'description', text: tk('extraProperties', { names: extra.join(', ') }) }) : null;
  return el('div', { class: 'bp-fields' }, known, note);
}

function json(value: unknown, change: Change, optional: boolean, key: string): HTMLTextAreaElement {
  const area: HTMLTextAreaElement = el('textarea', {
    class: 'bp-json',
    rows: 6,
    spellcheck: 'false',
    placeholder: tk('jsonPlaceholder'),
    oninput: () => {
      const text = area.value.trim();
      if (!text && optional) {
        invalid.delete(key);
        area.classList.remove('invalid');
        change(undefined);
        return;
      }
      try {
        change(JSON.parse(text));
        invalid.delete(key);
        area.classList.remove('invalid');
      } catch {
        invalid.add(key);
        area.classList.add('invalid');
      }
    },
  });
  area.value = value === undefined ? '' : JSON.stringify(value, null, 2);
  area.rows = Math.min(16, Math.max(4, area.value.split('\n').length + 1));
  return area;
}

// --- The JSON view: an engine's part as the file a browser reads -------------------

function jsonView(): HTMLElement {
  const edited = editing();
  const boxes: { label: string; read: () => Fields; write: (value: Fields) => void }[] = engine === 'firefox'
    ? [{ label: tk('jsonFirefox'), read: () => ({ policies: edited.firefox }), write: (value) => { edited.firefox = isObject(value.policies) ? value.policies : value; } }]
    : [
      { label: tk('jsonManaged'), read: () => edited.chromium, write: (value) => { edited.chromium = value; } },
      { label: tk('jsonRecommended'), read: () => edited.chromium_recommended, write: (value) => { edited.chromium_recommended = value; } },
    ];
  const areas = boxes.map((box) => {
    const area = el('textarea', { class: 'bp-json', rows: 14, spellcheck: 'false' });
    area.value = JSON.stringify(box.read(), null, 2);
    return area;
  });
  const apply = el('button', {
    type: 'button',
    class: 'primary',
    text: tk('applyJson'),
    onclick: () => {
      const parsed: Fields[] = [];
      for (const area of areas) {
        try {
          const value: unknown = JSON.parse(area.value.trim() || '{}');
          if (!isObject(value)) throw new Error('not an object');
          parsed.push(value);
          area.classList.remove('invalid');
        } catch {
          area.classList.add('invalid');
          showToast(tk('jsonInvalid'), true);
          return;
        }
      }
      boxes.forEach((box, index) => box.write(parsed[index]));
      if (engine === 'chromium') Object.keys(edited.chromium_recommended).forEach((name) => delete edited.chromium[name]);
      jsonMode = false;
      touched();
      paint();
    },
  });
  return el('div', { class: 'bp-json-view' },
    el('p', { class: 'description', text: tk('jsonHelp') }),
    boxes.map((box, index) => el('label', { class: 'bk-field' }, el('span', { text: box.label }), areas[index])),
    el('div', { class: 'button-group' }, apply),
  );
}

// --- Wiring ----------------------------------------------------------------------

function wire(): void {
  wired = true;
  $('bp-new').addEventListener('click', () => openEditor({}));
  part(document, '#bp-table tbody').addEventListener('click', onListClick);
  $('bp-cancel').addEventListener('click', closeEditor);
  const saveButton = $('bp-save', 'button');
  saveButton.addEventListener('click', () => holding(saveButton, save));
  $('bp-name').addEventListener('input', () => { dirty = true; });
  $('bp-engines').addEventListener('click', (event) => {
    const button = closestTo(event, 'button[data-engine]');
    if (!button || button.dataset.engine === undefined || button.dataset.engine === engine) return;
    if (invalid.size) {
      showToast(tk('fixJson'), true);
      return;
    }
    engine = button.dataset.engine;
    group = '';
    paint();
  });
  $('bp-search').addEventListener('input', (event) => {
    clearTimeout(searchTimer);
    searchTimer = setTimeout(() => {
      query = valueIn(event).trim();
      paintBody();
    }, 150);
  });
  $('bp-group').addEventListener('change', (event) => {
    group = valueIn(event);
    paintBody();
  });
  $('bp-only-set').addEventListener('change', (event) => {
    onlySet = checkedIn(event);
    paintBody();
  });
  $('bp-deprecated').addEventListener('change', (event) => {
    showDeprecated = checkedIn(event);
    paintBody();
  });
  $('bp-json').addEventListener('click', () => {
    if (invalid.size) {
      showToast(tk('fixJson'), true);
      return;
    }
    jsonMode = !jsonMode;
    paint();
  });
}

/**
 * Show the tab.
 * @param options The translator, the locale the catalogs are asked for in, and what takes the policies' names
 *   for the installed application form.
 */
export async function openBrowserPolicies(options: BrowserPolicyOptions): Promise<void> {
  t = options.t;
  deps = options;
  if (!wired) wire();
  if (!draft) await refresh();
}
