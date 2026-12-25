/**
 * The Bakery tab of the admin page: recipes that build a layer on an
 * application's image, and the applications baked from them.
 *
 * The list shows every recipe with the applications baked from it, each with
 * the version it was baked from and the state of this node's image. The
 * editor is a bench of two panes: on the left the steps of a guided recipe,
 * each a small form, and on the right the Dockerfile the server renders from
 * them as they change (`POST /api/admin/bakery/preview/<app>`), each step's
 * lines lit while the step is open or pointed at. The same answer says what
 * the steps offer on the image (`offers`): the applications, font sets,
 * toolchains, and package sets of its distribution, and the kinds it hides. Developer mode swaps the
 * right pane for the text itself, and the left for the recipe's files and a
 * snippet builder that renders one step and puts it at the cursor.
 *
 * A build of the draft (`POST /api/admin/bakery/builds/<app>`) changes
 * nothing users run; its output is followed line by line and its image can
 * be opened in a trial session. Saving keeps the recipe as its next version
 * and bakes nothing; a kept version is saved again as the newest to revert
 * to it. Baking a version makes a new application or replaces what one baked
 * from the recipe runs, and goes back to the list, where the bake is
 * followed to its end. Any two kept versions are compared field by field.
 * The draft is kept in the tab's session storage, so leaving the page and
 * coming back finds it as it was left.
 * @module
 */

import { request } from '../lib/bridge.ts';
import { secureFetch, uploadInChunks } from '../lib/api.ts';
import { byId as $, closestTo, query, queryAll } from '../lib/elements.ts';
import type { Translator } from '../lib/i18n.ts';
import { postLaunch } from '../lib/launch-answer.ts';
import { confirmDialog } from '../lib/modal.ts';
import { fields, isRecord, isTag, listOf, messageOf, recordsOf, stringOr, type Fields } from '../lib/narrow.ts';
import { keepFocus } from '../lib/keep-focus.ts';
import { compareRecipes, type Change, type Part, type Row } from '../lib/recipe-diff.ts';
import { browserTimezone } from '../lib/timezone.ts';
import { randomUuid } from '../lib/uuid.ts';
import { escapeHtml, formatBytes, formatLogoSrc, timeAgo, showToast } from '../lib/dom.ts';

const copy = (value: unknown): unknown => JSON.parse(JSON.stringify(value));
const newId = (): string => randomUuid().replace(/-/g, '').slice(0, 8);
// Every kind of step a recipe may hold. The menus offer the ones in a group; the rest are a developer's own lines.
const KINDS: { kind: string; icon: string; group?: string }[] = [
  { kind: 'packages', icon: 'fa-cubes', group: 'software' },
  { kind: 'app', icon: 'fa-store', group: 'software' },
  { kind: 'ppa', icon: 'fa-box-archive', group: 'software' },
  { kind: 'download', icon: 'fa-cloud-arrow-down', group: 'software' },
  { kind: 'devkit', icon: 'fa-laptop-code', group: 'software' },
  { kind: 'docker', icon: 'fa-layer-group', group: 'software' },
  { kind: 'desktop', icon: 'fa-table-cells-large', group: 'desktop' },
  { kind: 'launch', icon: 'fa-play', group: 'desktop' },
  { kind: 'fonts', icon: 'fa-font', group: 'desktop' },
  { kind: 'files', icon: 'fa-file-import', group: 'system' },
  { kind: 'certificates', icon: 'fa-certificate', group: 'system' },
  { kind: 'env', icon: 'fa-sliders', group: 'system' },
  { kind: 'proxy', icon: 'fa-network-wired', group: 'system' },
  { kind: 'startup', icon: 'fa-power-off', group: 'system' },
  { kind: 'run', icon: 'fa-terminal' },
  { kind: 'raw', icon: 'fa-code' },
];
const GROUPS = ['software', 'desktop', 'system'];
// What a new step of each kind starts with, beside the fields every step has.
const OPTIONS: Record<string, Fields | undefined> = {
  app: { app: '', menu: true, default: true },
  ppa: { ppas: [] },
  desktop: { name: '', command: '', icon: '', category: 'Utility', sandbox: false, terminal: false, menu: true },
  fonts: { packs: [], eula: false },
  proxy: { proxy: '', no_proxy: '', pip: '', npm: '' },
  docker: { version: '', compose: true, buildx: true },
  devkit: { kit: '' },
  launch: { placement: 'replace' },
  startup: { mode: 'once', name: '' },
};
const INSTRUCTION = /^(\s*)(FROM|RUN|COPY|ADD|ENV|ARG|LABEL|USER|WORKDIR|EXPOSE|VOLUME|ENTRYPOINT|CMD|SHELL|HEALTHCHECK|STOPSIGNAL|ONBUILD)\b/i;

/** What the admin page gives the tab. */
export interface BakeryOptions {
  t: Translator;
  /** The installed applications as the admin page holds them. */
  apps: () => Fields[];
  /** Reads them again, after one was made here. */
  refreshApps: () => Promise<unknown>;
}

/** A variable an `env` step sets. */
type EnvEntry = Fields & { name: string; value: string };

/** A step of a guided recipe; what the server keeps beyond these fields rides along as it came. */
type Step = Fields & {
  id: string;
  kind: string;
  note: string;
  enabled: boolean;
  packages: string[];
  files: string[];
  dest: string;
  executable: boolean;
  extract: boolean;
  url: string;
  sha256: string;
  action: string;
  env: EnvEntry[];
  script: string;
  text: string;
  /** What the kind of step adds, `OPTIONS` for a new one. */
  options: Fields;
};

/** The recipe in the editor. */
interface Draft {
  /** The recipe; empty for one not saved yet. */
  id: string;
  /** The application it builds on. */
  base_app_id: string;
  name: string;
  /** The version it was opened at; 0 for a new recipe. */
  version: number;
  /** `guided` or `dockerfile`. */
  mode: string;
  family: string;
  steps: Step[];
  dockerfile: string;
  /** The recipe's files, `name` and `size`. */
  files: Fields[];
}

/** A step's lines in a rendered Dockerfile. */
interface Block {
  step: unknown;
  start: number;
  end: number;
}

/** What the server says of a recipe as it renders it. */
interface Problem {
  step: unknown;
  line: number;
  /** `error` or `warning`. */
  level: string;
  message: string;
}

/** What the steps offer on the image, from the preview. */
interface Offers {
  bundles: Fields;
  fonts: Fields;
  devkits: Fields;
  apps: Record<string, Fields | undefined>;
  categories: unknown[];
  hidden: unknown[];
}

/** A rendering of the draft (`POST /api/admin/bakery/preview/<app>`). */
interface Preview {
  dockerfile: string;
  /** The guided steps as a Dockerfile a developer may start from. */
  portable: string;
  blocks: Block[];
  problems: Problem[];
}

/** The build a panel follows. */
interface Build {
  id: string;
  state: string;
  /** The first line of output not yet shown. */
  next: unknown;
  elapsed: unknown;
  error?: unknown;
  /** A saved recipe's bake, shown under the list, rather than a trial in the editor. */
  list?: boolean;
  name?: string;
  image?: unknown;
}

const blocksOf = (value: unknown): Block[] => recordsOf(value).map((block) => ({ step: block.step, start: Number(block.start), end: Number(block.end) }));
const offersOf = (value: unknown): Offers => {
  const offered = fields(value);
  const apps = fields(offered.apps);
  return {
    bundles: fields(offered.bundles),
    fonts: fields(offered.fonts),
    devkits: fields(offered.devkits),
    apps: Object.fromEntries(Object.keys(apps).map((id) => [id, fields(apps[id])])),
    categories: listOf(offered.categories),
    hidden: listOf(offered.hidden),
  };
};
const problemsOf = (value: unknown): Problem[] => recordsOf(value).map((problem) => ({ step: problem.step, line: Number(problem.line || 0), level: problem.level === 'error' ? 'error' : 'warning', message: String(problem.message) }));

/**
 * A step as a recipe holds it, field by field.
 * @param value The step as the server keeps it.
 * @returns The step, with what else it holds kept.
 */
function stepFrom(value: unknown): Step {
  const step = fields(value);
  const text = (name: string): string => stringOr(step[name]) ?? '';
  return {
    ...step,
    id: text('id'),
    kind: text('kind'),
    note: text('note'),
    enabled: Boolean(step.enabled),
    packages: listOf(step.packages).map(String),
    files: listOf(step.files).map(String),
    dest: text('dest'),
    executable: Boolean(step.executable),
    extract: Boolean(step.extract),
    url: text('url'),
    sha256: text('sha256'),
    action: text('action'),
    env: recordsOf(step.env).map((item) => ({ ...item, name: stringOr(item.name) ?? '', value: stringOr(item.value) ?? '' })),
    script: text('script'),
    text: text('text'),
    options: fields(step.options),
  };
}

let t: Translator;
let deps: BakeryOptions;
let wired = false;
// What the server said last: the recipes, whether this node builds, the families, and the other nodes' images.
let data: { available: boolean; recipes: Fields[]; apps: Fields[]; families: Fields; others: Fields[] } = { available: true, recipes: [], apps: [], families: {}, others: [] };
// The recipe the bake dialog bakes.
let baking: Fields | null = null;
let bakeIcon = '';
// The application whose access dialog is open, and the recipe the compare dialog shows, with what each version builds.
let accessed = '';
let compared: Fields = {};
// The recipe in the editor, the base image of its application, and its last rendering.
let draft: Draft | null = null;
let base: Fields | null = null;
let preview: Preview | null = null;
let offers: Offers | null = null;
// The offers as the server last sent them, which a new rendering is compared with.
let offersText = JSON.stringify(null);
let openStep: string | null = null;
// The step a developer fills in to insert, and the build the panel follows.
let snippet: Step | null = null;
let build: Build | null = null;
let previewTimer: ReturnType<typeof setTimeout> | undefined;
let previewRun = 0;
// Whether the recipe in the editor is on its way to the server.
let saving = false;
let buildTimer: ReturnType<typeof setTimeout> | undefined;
let listTimer: ReturnType<typeof setTimeout> | undefined;
let searchTimer: ReturnType<typeof setTimeout> | undefined;

const tk = (key: string, vars?: Record<string, unknown>): string => t(`options.bakery.${key}`, vars);
const appsList = (): Fields[] => deps.apps();
const appOf = (id: unknown): Fields | undefined => appsList().find((app) => app.id === id);
/** The application a draft renders and builds against. */
const targetApp = (): string => (draft ? draft.base_app_id : '');
const recipeOf = (id: unknown): Fields | undefined => data.recipes.find((recipe) => recipe.id === id);
/** The applications baked from a recipe. */
const bakedFrom = (id: unknown): Fields[] => data.apps.filter((app) => app.recipe_id === id);
const DRAFT_KEY = 'sealskin-bakery-draft';

/**
 * The recipe in the editor.
 * @returns The draft.
 * @throws Error Where the editor holds none.
 */
function editing(): Draft {
  if (!draft) throw new Error('No recipe is in the editor.');
  return draft;
}

function blankStep(kind: string): Step {
  return {
    id: newId(), kind, note: '', enabled: true, packages: [], files: [], dest: kind === 'files' ? '/usr/local/bin/' : '',
    executable: false, extract: false, url: '', sha256: '', action: 'save', env: kind === 'env' ? [{ name: '', value: '' }] : [], script: '', text: '',
    options: fields(copy(OPTIONS[kind] || {})),
  };
}

function recipeBody(): Fields {
  const edited = editing();
  return { mode: edited.mode, family: edited.family, steps: edited.steps, dockerfile: edited.dockerfile, files: edited.files };
}

/**
 * A draft from what the server or the session storage holds.
 * @param value A recipe as the server lists it, or a draft as `keepDraft` wrote it.
 * @returns The draft.
 */
function draftOf(value: unknown): Draft {
  const kept = fields(copy(value));
  return {
    id: stringOr(kept.id) ?? '', base_app_id: stringOr(kept.base_app_id) ?? '', name: stringOr(kept.name) ?? '', version: Number(kept.version || 0),
    mode: kept.mode === 'dockerfile' ? 'dockerfile' : 'guided', family: stringOr(kept.family) ?? '', steps: listOf(kept.steps).map(stepFrom),
    dockerfile: stringOr(kept.dockerfile) ?? '', files: recordsOf(kept.files),
  };
}

/** Keep the draft in the tab's session storage, or forget it with none in the editor. */
function keepDraft(): void {
  try {
    if (draft) sessionStorage.setItem(DRAFT_KEY, JSON.stringify(draft));
    else sessionStorage.removeItem(DRAFT_KEY);
  } catch (e) { /* no storage */ }
}

/**
 * The draft a page of this tab left in the session storage.
 * @returns The draft, or null for none.
 */
function keptDraft(): Draft | null {
  try {
    const kept = sessionStorage.getItem(DRAFT_KEY);
    return kept ? draftOf(JSON.parse(kept)) : null;
  } catch (e) {
    return null;
  }
}

// --- The list ----------------------------------------------------------------

/**
 * A baked application's image on this node, and under it on every other node that answered.
 * @param baked The application as the server lists it.
 * @returns The cell's markup.
 */
function statusCell(baked: Fields): string {
  const elsewhere = data.others.map((other) => {
    const status = fields(fields(other.status)[String(baked.app_id)] || { state: 'pending' });
    const labels: Record<string, string | undefined> = { building: 'stateBuilding', error: 'stateError', ready: 'stateReady' };
    const label = labels[String(status.state)] || 'statePending';
    return `<div class="bk-sub bk-node${status.state === 'error' ? ' error' : ''}" title="${escapeHtml(status.error || '')}">${escapeHtml(other.node)} · ${escapeHtml(tk(label))}</div>`;
  }).join('');
  return `${ownStatus(baked)}${elsewhere}`;
}

function ownStatus(baked: Fields): string {
  const status = fields(baked.status);
  if (!baked.enabled) return `<span class="pill">${escapeHtml(tk('statePaused'))}</span>`;
  if (status.state === 'building') return `<span class="proot-state"><span class="spinner-small"></span>${escapeHtml(tk('stateBuilding'))}</span>`;
  if (status.state === 'error') {
    const kept = status.image ? ` ${tk('stateErrorKept')}` : '';
    return `<span class="pill off" title="${escapeHtml(status.error)}">${escapeHtml(tk('stateError'))}</span><span class="bk-sub">${escapeHtml(kept)}</span>`;
  }
  if (status.state === 'ready') return `<span class="pill active">${escapeHtml(tk('stateReady'))}</span><span class="bk-sub"> ${escapeHtml(timeAgo(Number(status.built_at), t))}</span>`;
  return `<span class="pill">${escapeHtml(tk('statePending'))}</span>`;
}

/**
 * An application baked from a recipe: its name, the version it runs, its image here and elsewhere, and what may be done with it.
 * @param baked The application as the server lists it.
 * @param latest The recipe's newest version.
 * @returns The markup.
 */
function bakedLine(baked: Fields, latest: unknown): string {
  const version = baked.version === latest ? tk('bakedLatest', { version: baked.version }) : tk('bakedOlder', { version: baked.version, latest });
  return `
    <div class="bk-baked" data-app="${escapeHtml(baked.app_id)}">
      <div><strong>${escapeHtml(baked.app_name || baked.app_id)}</strong> <span class="bk-sub">${escapeHtml(version)}</span></div>
      <div>${statusCell(baked)}</div>
      <div class="actions-cell">
        <button type="button" class="secondary" data-act="access" title="${escapeHtml(t('options.modals.permissions'))}"><i class="fas fa-user-lock"></i></button>
        <button type="button" class="secondary" data-act="log" title="${escapeHtml(tk('logTitle'))}"><i class="fas fa-terminal"></i></button>
        <button type="button" class="secondary" data-act="rebuild" title="${escapeHtml(tk('rebuildTitle'))}"><i class="fas fa-rotate"></i></button>
        <button type="button" class="danger" data-act="unbake" title="${escapeHtml(t('common.delete'))}"><i class="fas fa-trash"></i></button>
      </div>
    </div>`;
}

function renderList(): void {
  $('bk-unavailable').style.display = data.available ? 'none' : '';
  $('bk-new', 'button').disabled = !data.available;
  const body = query(document, '#bk-table tbody');
  if (!data.recipes.length) {
    body.innerHTML = `<tr class="empty-row"><td colspan="3" style="text-align:center; padding: 2rem;">${escapeHtml(tk('none'))}</td></tr>`;
    return;
  }
  const list = data.recipes.map((recipe) => {
    const what = recipe.mode === 'dockerfile' ? tk('listDockerfile') : tk('listSteps', { count: recordsOf(recipe.steps).filter((step) => step.enabled).length });
    const on = recipe.base_name ? tk('listBuiltOn', { name: recipe.base_name, image: recipe.image }) : recipe.base_app_id;
    const baked = bakedFrom(recipe.id);
    return `
      <tr data-recipe="${escapeHtml(recipe.id)}">
        <td><strong>${escapeHtml(recipe.name)}</strong><div class="bk-sub">${escapeHtml(on)}</div><div class="bk-sub">${escapeHtml(tk('listVersion', { version: recipe.version }))} · ${escapeHtml(what)}</div></td>
        <td>${baked.length ? baked.map((app) => bakedLine(app, recipe.version)).join('') : `<span class="bk-sub">${escapeHtml(tk('notBaked'))}</span>`}</td>
        <td class="actions-cell">
          <button type="button" class="warning" data-act="edit">${escapeHtml(t('common.edit'))}</button>
          <button type="button" class="primary" data-act="bake" ${data.available ? '' : 'disabled'}><i class="fas fa-bread-slice"></i> ${escapeHtml(tk('bake'))}</button>
          <button type="button" class="danger" data-act="delete" title="${escapeHtml(t('common.delete'))}"><i class="fas fa-trash"></i></button>
        </td>
      </tr>`;
  }).join('');
  keepFocus(body, () => { body.innerHTML = list; });
}

/** Whether the list waits for an image to be baked while it is shown. */
const waiting = (): boolean => $('Bakery').classList.contains('active') && data.apps.some((app) => fields(app.status).state === 'building');

/**
 * Read the list again, and keep doing so while an image is being baked.
 * @param again Whether the list asked by itself, which one lost answer does not end or report.
 */
async function refresh(again = false): Promise<void> {
  clearTimeout(listTimer);
  let answer: Fields | null = null;
  try {
    answer = fields(await secureFetch('/api/admin/bakery', { method: 'GET' }));
  } catch (error) {
    if (!again) showToast(messageOf(error) ?? '', true);
  }
  if (answer) {
    data = {
      available: Boolean(answer.available), recipes: recordsOf(answer.recipes), apps: recordsOf(answer.apps), families: fields(answer.families), others: recordsOf(answer.others),
    };
    renderList();
  }
  clearTimeout(listTimer);
  if (waiting()) listTimer = setTimeout(() => { void refresh(true); }, 4000);
}

async function onBakedClick(button: HTMLElement, baked: Fields): Promise<void> {
  const name = String(baked.app_name || baked.app_id);
  if (button.dataset.act === 'log') {
    await showRecipeBuild(baked);
  } else if (button.dataset.act === 'access') {
    openAccess(baked);
  } else if (button.dataset.act === 'rebuild') {
    try {
      const started = await secureFetch(`/api/admin/bakery/apps/${String(baked.app_id)}/build?fresh=true`, { method: 'POST' });
      await refresh();
      watchBuild(started, { list: true, name, image: baked.image });
    } catch (error) {
      showToast(messageOf(error) ?? '', true);
    }
  } else if (button.dataset.act === 'unbake') {
    const app = appOf(baked.app_id);
    const sure = await confirmDialog(t, {
      title: tk('deleteTitle'), message: tk(app && app.is_meta_app ? 'confirmDeleteBaked' : 'confirmUnbake', { name }), confirm: t('common.delete'), danger: true,
    });
    if (!sure) return;
    try {
      await secureFetch(`/api/admin/bakery/apps/${String(baked.app_id)}`, { method: 'DELETE' });
      await deps.refreshApps();
      if (build && build.list && build.name === name) $('bk-panel-close').click();
      await refresh();
    } catch (error) {
      showToast(messageOf(error) ?? '', true);
    }
  }
}

async function onListClick(event: Event): Promise<void> {
  const button = closestTo(event, 'button[data-act]');
  const row = closestTo(event, 'tr');
  if (!button || !row) return;
  const line = closestTo(event, '[data-app]');
  const baked = line ? data.apps.find((app) => app.app_id === line.dataset.app) : undefined;
  if (baked) {
    await onBakedClick(button, baked);
    return;
  }
  const recipe = recipeOf(row.dataset.recipe);
  if (!recipe) return;
  if (button.dataset.act === 'edit') {
    if (await leaveDraft()) await openEditor(draftOf(recipe));
  } else if (button.dataset.act === 'bake') {
    openBake(recipe);
  } else if (button.dataset.act === 'delete') {
    const sure = await confirmDialog(t, { title: tk('deleteTitle'), message: tk('confirmDeleteRecipe', { name: recipe.name }), confirm: t('common.delete'), danger: true });
    if (!sure) return;
    try {
      await secureFetch(`/api/admin/bakery/recipes/${String(recipe.id)}`, { method: 'DELETE' });
      await refresh();
    } catch (error) {
      showToast(messageOf(error) ?? '', true);
    }
  }
}

// --- Who an application is open to ------------------------------------------------

const namesIn = (id: string): string[] => $(id, 'input').value.split(',').map((name) => name.trim()).filter(Boolean);

/**
 * Open the dialog of the users and groups a baked application is open to.
 * @param baked The application as the server lists it.
 */
function openAccess(baked: Fields): void {
  accessed = String(baked.app_id);
  const app = fields(appOf(accessed));
  $('bk-access-title').textContent = `${String(baked.app_name || accessed)} · ${t('options.modals.permissions')}`;
  $('bk-access-users', 'input').value = listOf(app.users).join(', ');
  $('bk-access-groups', 'input').value = listOf(app.groups).join(', ');
  $('bk-access-modal').style.display = 'block';
}

async function saveAccess(event: Event): Promise<void> {
  event.preventDefault();
  try {
    const saved = await secureFetch(`/api/admin/apps/installed/${accessed}`, {
      method: 'PATCH', body: JSON.stringify({ users: namesIn('bk-access-users'), groups: namesIn('bk-access-groups') }),
    });
    $('bk-access-modal').style.display = 'none';
    await deps.refreshApps();
    showToast(t('options.status.appSaved', { name: fields(saved).name, action: t('options.status.appSaveActions.updated') }));
  } catch (error) {
    showToast(messageOf(error) ?? '', true);
  }
}

// --- Baking ---------------------------------------------------------------------

/**
 * Open the bake dialog of a recipe: which version, into a new application or one baked from it.
 * @param recipe The recipe as the server lists it.
 */
function openBake(recipe: Fields): void {
  baking = recipe;
  bakeIcon = '';
  $('bk-bake-title').textContent = tk('bakeTitle', { name: recipe.name });
  const versions = recordsOf(recipe.versions).reverse();
  $('bk-bake-version', 'select').innerHTML = versions.map((version) => `<option value="${escapeHtml(version.version)}">${escapeHtml(versionLabel(version, recipe.version))}</option>`).join('');
  const baked = bakedFrom(recipe.id);
  $('bk-bake-app', 'select').innerHTML = baked.map((app) => `<option value="${escapeHtml(app.app_id)}">${escapeHtml(app.app_name || app.app_id)} (${escapeHtml(tk('bakedAt', { version: app.version }))})</option>`).join('');
  $('bk-bake-over', 'input').disabled = !baked.length;
  $('bk-bake-app').hidden = !baked.length;
  $('bk-bake-new', 'input').checked = true;
  $('bk-bake-name', 'input').value = '';
  $('bk-bake-users', 'input').value = $('bk-bake-groups', 'input').value = 'all';
  const base = appOf(recipe.base_app_id);
  const icon = $('bk-bake-icon', 'img');
  icon.src = 'icons/icon128.png';
  if (base && base.logo) void formatLogoSrc(stringOr(base.logo)).then((src) => { if (!bakeIcon) icon.src = src; });
  paintBakeChoice();
  $('bk-bake-modal').style.display = 'block';
}

function paintBakeChoice(): void {
  const fresh = $('bk-bake-new', 'input').checked;
  $('bk-bake-fresh').style.display = fresh ? '' : 'none';
  $('bk-bake-app').style.display = fresh ? 'none' : '';
}

async function bake(): Promise<void> {
  if (!baking) return;
  const recipe = baking;
  const fresh = $('bk-bake-new', 'input').checked;
  const name = $('bk-bake-name', 'input').value.trim();
  if (fresh && !name) {
    $('bk-bake-name').focus();
    showToast(tk('bakeNameMissing'), true);
    return;
  }
  const into = fresh ? { name, logo: bakeIcon ? bakeIcon.split(',')[1] : '', users: namesIn('bk-bake-users'), groups: namesIn('bk-bake-groups') } : { app_id: $('bk-bake-app', 'select').value };
  const button = $('bk-bake-go', 'button');
  button.disabled = true;
  try {
    const baked = await secureFetch(`/api/admin/bakery/recipes/${String(recipe.id)}/bake`, {
      method: 'POST', body: JSON.stringify({ version: Number($('bk-bake-version', 'select').value), ...into }),
    });
    $('bk-bake-modal').style.display = 'none';
    baking = null;
    await deps.refreshApps();
    if (draft && draft.id === recipe.id) await closeEditor();
    else await refresh();
    await showRecipeBuild(baked);
  } catch (error) {
    showToast(messageOf(error) ?? '', true);
  }
  button.disabled = false;
}

// --- The editor: the bar ---------------------------------------------------------

/**
 * A kept version as the version pickers name it.
 * @param version The version's number and when it was saved.
 * @param latest The recipe's newest version.
 * @returns The label.
 */
function versionLabel(version: Fields, latest: unknown): string {
  const saved = Number(version.saved_at) ? ` · ${timeAgo(Number(version.saved_at), t)}` : '';
  return `${tk(version.version === latest ? 'versionLatest' : 'versionLabel', { version: version.version })}${saved}`;
}

function fillAppSelects(): void {
  const edited = editing();
  // A recipe builds on an application as its store gives it, never on one the laboratory or the Bakery made.
  const bases = appsList().filter((app) => !app.is_meta_app || app.id === edited.base_app_id);
  const baseApp = $('bk-base-app', 'select');
  baseApp.innerHTML = `<option value="">${escapeHtml(tk('pickBase'))}</option>${bases.map((app) => `<option value="${escapeHtml(app.id)}">${escapeHtml(app.name)}</option>`).join('')}`;
  baseApp.value = edited.base_app_id;
  baseApp.disabled = Boolean(edited.id);
  const family = $('bk-family', 'select');
  family.innerHTML = `<option value="">${escapeHtml(tk('familyAuto'))}</option>${Object.entries(data.families).map(([key, manager]) => `<option value="${key}">${key} (${String(manager)})</option>`).join('')}`;
  family.value = edited.family;
  const kept = recipeOf(edited.id);
  $('bk-versions').style.display = kept ? '' : 'none';
  if (kept) {
    const versions = recordsOf(kept.versions).reverse();
    $('bk-version', 'select').innerHTML = versions.map((version) => `<option value="${escapeHtml(version.version)}">${escapeHtml(versionLabel(version, kept.version))}</option>`).join('');
    $('bk-version', 'select').value = String(kept.version);
  }
}

function renderBar(): void {
  const edited = editing();
  const nameInput = $('bk-name', 'input');
  if (nameInput.value !== edited.name) nameInput.value = edited.name;
  queryAll($('bk-mode'), 'button').forEach((button) => button.classList.toggle('active', button.dataset.mode === edited.mode));
  const target = targetApp();
  let text = tk('baseNone');
  if (target && base) {
    const distro = base.distribution || tk('baseUnknown');
    text = [distro, base.manager, base.image].filter(Boolean).join(' · ');
  } else if (target) {
    text = tk('baseReading');
  }
  $('bk-base').textContent = text;
  $('bk-base').classList.toggle('warn', Boolean(target && base && base.image && !base.family && !edited.family));
  $('bk-try', 'button').disabled = !target;
  $('bk-save', 'button').disabled = !target || saving;
  $('bk-bake', 'button').disabled = !target || !data.available || saving;
  const kept = recipeOf(edited.id);
  $('bk-revert', 'button').disabled = !kept || $('bk-version', 'select').value === String(kept.version);
  $('bk-compare', 'button').disabled = recordsOf(kept?.versions).length < 2;
}

async function loadBase(): Promise<void> {
  const target = targetApp();
  base = null;
  offers = null;
  offersText = JSON.stringify(null);
  renderMenus();
  renderBar();
  if (!target) return;
  try {
    const found = await secureFetch(`/api/admin/bakery/base/${target}`, { method: 'GET' });
    if (target === targetApp()) base = fields(found);
  } catch (error) {
    // The image goes by its name alone, not as one still being read.
    if (target === targetApp()) base = { image: fields(appOf(target)?.provider_config).image };
    showToast(messageOf(error) ?? '', true);
  }
  renderBar();
  schedulePreview(0);
}

// --- The editor: steps -------------------------------------------------------------

const opt = (step: Step, name: string, fallback: unknown = ''): unknown => fields(step.options)[name] ?? fallback;
/**
 * The list a row of chips edits: the step's packages, or a list among its options.
 * @param step The step.
 * @param list `packages`, or the option's name.
 * @returns The list itself, which an edit changes in place.
 */
function listIn(step: Step, list: string): unknown[] {
  if (list === 'packages') return step.packages;
  step.options = fields(step.options);
  const held = listOf(step.options[list]);
  step.options[list] = held;
  return held;
}
const firstLine = (value: string): string => value.split('\n').find((line) => line.trim()) || '';

function summary(step: Step): unknown {
  const also = (...parts: unknown[]): string => parts.flat().filter(Boolean).join(', ');
  switch (step.kind) {
    case 'packages': return step.packages.join(', ');
    case 'app': return fields(offers && offers.apps[String(opt(step, 'app'))]).name || opt(step, 'app');
    case 'ppa': return also(listIn(step, 'ppas'), step.packages);
    case 'files': return step.files.length ? `${step.files.join(', ')} → ${step.dest}` : '';
    case 'download': return step.url;
    case 'desktop': return opt(step, 'name') && opt(step, 'command') ? `${String(opt(step, 'name'))} → ${String(opt(step, 'command'))}` : '';
    case 'certificates': return step.files.join(', ');
    case 'fonts': return also(listIn(step, 'packs').map((name) => tk(`fontPacks.${String(name)}`)), step.files);
    case 'env': return step.env.filter((item) => item.name).map((item) => `${item.name}=${item.value}`).join(', ');
    case 'proxy': return also(opt(step, 'proxy'), opt(step, 'pip'), opt(step, 'npm'));
    case 'docker': return opt(step, 'version') || tk('latest');
    case 'devkit': return opt(step, 'kit') ? also(tk(`devkits.${String(opt(step, 'kit'))}`), step.packages) : '';
    case 'launch': case 'startup': case 'run': return firstLine(step.script);
    default: return firstLine(step.text);
  }
}

const field = (label: string, control: string, help = ''): string => `<label class="bk-field"><span>${escapeHtml(label)}</span>${control}${help ? `<small>${escapeHtml(help)}</small>` : ''}</label>`;
// A field whose control is more than one input, which a label would tie to the first.
const block = (label: string, control: string, help = ''): string => `<div class="bk-field"><span>${escapeHtml(label)}</span>${control}${help ? `<small>${escapeHtml(help)}</small>` : ''}</div>`;
const check = (name: string, label: string, value: unknown): string => `<label class="bk-check"><input type="checkbox" data-field="${name}" ${value ? 'checked' : ''}> ${escapeHtml(label)}</label>`;
const text = (name: string, value: unknown, placeholder = ''): string => `<input type="text" data-field="${name}" value="${escapeHtml(value)}" placeholder="${escapeHtml(placeholder)}" spellcheck="false">`;
const chip = (label: unknown, attr: string): string => `<span class="chip">${escapeHtml(label)}<button type="button" ${attr} title="${escapeHtml(t('common.remove'))}">&times;</button></span>`;
const optText = (step: Step, name: string, placeholder = ''): string => `<input type="text" data-opt="${name}" value="${escapeHtml(opt(step, name))}" placeholder="${escapeHtml(placeholder)}" spellcheck="false">`;
const optCheck = (step: Step, name: string, label: string, fallback = false): string => `<label class="bk-check"><input type="checkbox" data-opt="${name}" ${opt(step, name, fallback) ? 'checked' : ''}> ${escapeHtml(label)}</label>`;
const optSelect = (step: Step, name: string, choices: [unknown, unknown][], blank = ''): string => `<select data-opt="${name}" data-redraw>${blank ? `<option value="">${escapeHtml(blank)}</option>` : ''}${choices.map(([value, label]) => `<option value="${escapeHtml(value)}" ${opt(step, name) === value ? 'selected' : ''}>${escapeHtml(label)}</option>`).join('')}</select>`;
const scriptArea = (step: Step, placeholder: string): string => `<textarea data-field="script" rows="6" spellcheck="false" placeholder="${escapeHtml(placeholder)}">${escapeHtml(step.script)}</textarea>`;

/** A list edited as chips; `search` looks what is typed up among the image's packages. */
function chips(step: Step, list: string, placeholder: string, search = false): string {
  const items = listIn(step, list).map((name) => chip(name, `data-drop-chip="${list}" data-value="${escapeHtml(name)}"`)).join('');
  return `
    <div class="bk-chips">${items}
      <input type="text" class="bk-package-input" data-chip-input="${list}" ${search ? 'data-search' : ''} placeholder="${escapeHtml(placeholder)}" spellcheck="false" autocomplete="off"></div>
    ${search ? '<div class="bk-results" data-results></div>' : ''}`;
}

function filesForm(step: Step, single = false): string {
  const spare = editing().files.filter((file) => !step.files.includes(String(file.name)));
  return `
    <div class="bk-chips">${step.files.map((name) => chip(name, `data-drop-file="${escapeHtml(name)}"`)).join('') || `<span class="bk-sub">${escapeHtml(tk('noFiles'))}</span>`}</div>
    <div class="bk-row">
      <label class="button secondary"><i class="fas fa-upload"></i> ${escapeHtml(tk('upload'))}<input type="file" ${single ? '' : 'multiple'} data-upload hidden></label>
      ${spare.length ? `<select data-pick-file><option value="">${escapeHtml(tk('pickFile'))}</option>${spare.map((file) => `<option>${escapeHtml(file.name)}</option>`).join('')}</select>` : ''}
    </div>`;
}

function stepForm(step: Step): string {
  const k = (name: string): string => tk(`fields.${name}`);
  const offered: Offers = offers || { bundles: {}, fonts: {}, devkits: {}, apps: {}, categories: [], hidden: [] };
  let body: string;
  if (step.kind === 'packages') {
    const bundles = Object.keys(offered.bundles).map((name) => `<button type="button" class="secondary" data-bundle="${name}">${escapeHtml(tk(`bundles.${name}`))}</button>`).join('');
    body = chips(step, 'packages', tk('packagePlaceholder'), true)
      + (bundles ? `<div class="bk-row bk-bundles"><span class="bk-sub">${escapeHtml(tk('bundles.label'))}</span>${bundles}</div>` : '');
  } else if (step.kind === 'app') {
    const chosen = offered.apps[String(opt(step, 'app'))];
    body = field(k('app'), optSelect(step, 'app', Object.entries(offered.apps).map(([id, app]) => [id, fields(app).name]), tk('pickApp')))
      + `<div class="bk-row">${optCheck(step, 'menu', k('menu'), true)}${chosen && chosen.browser ? optCheck(step, 'default', k('default'), true) : ''}</div>`
      + `<small class="bk-sub">${escapeHtml(tk('menuHelp'))}</small>`;
  } else if (step.kind === 'ppa') {
    body = block(k('ppas'), chips(step, 'ppas', 'owner/name'))
      + block(k('packages'), chips(step, 'packages', tk('packagePlaceholder'), true));
  } else if (step.kind === 'files') {
    body = filesForm(step)
      + field(k('dest'), text('dest', step.dest, '/usr/local/bin/'), tk('destHelp'))
      + `<div class="bk-row">${check('executable', k('executable'), step.executable)}${check('extract', k('extract'), step.extract)}</div>`;
  } else if (step.kind === 'download') {
    const actions = ['save', 'extract', 'appimage', 'install'].map((action) => `<option value="${action}" ${step.action === action ? 'selected' : ''}>${escapeHtml(tk(`actions.${action}`))}</option>`).join('');
    const places: Record<string, string | undefined> = { save: '/usr/local/bin/tool', extract: '/opt/tool/', appimage: '/opt/application' };
    const place = places[step.action];
    body = field(k('url'), text('url', step.url, 'https://'))
      + field(k('action'), `<select data-field="action" data-redraw>${actions}</select>`, step.action === 'appimage' ? tk('appimageHelp') : '')
      + (step.action === 'install' ? '' : field(k('dest'), text('dest', step.dest, place)))
      + field(k('sha256'), text('sha256', step.sha256), tk('sha256Help'))
      + (step.action === 'save' ? check('executable', k('executable'), step.executable) : '');
  } else if (step.kind === 'desktop') {
    body = field(k('name'), optText(step, 'name'))
      + field(k('command'), optText(step, 'command', '/opt/application/AppRun'))
      + block(k('icon'), filesForm(step, true) + (step.files.length ? '' : optText(step, 'icon', tk('iconPlaceholder'))))
      + field(k('category'), optSelect(step, 'category', offered.categories.map((name) => [name, tk(`categories.${String(name)}`)])))
      + `<div class="bk-checks">${optCheck(step, 'sandbox', k('sandbox'))}${optCheck(step, 'terminal', k('terminal'))}${optCheck(step, 'menu', k('menu'), true)}</div>`
      + `<small class="bk-sub">${escapeHtml(tk('menuHelp'))}</small>`;
  } else if (step.kind === 'certificates') {
    body = filesForm(step);
  } else if (step.kind === 'fonts') {
    const chosen = listIn(step, 'packs');
    const packs = Object.keys(offered.fonts).map((name) => `<label class="bk-check"><input type="checkbox" data-member="packs" value="${name}" ${chosen.includes(name) ? 'checked' : ''}> ${escapeHtml(tk(`fontPacks.${name}`))}</label>`).join('');
    const license = chosen.some((name) => offered.fonts[String(name)]) ? optCheck(step, 'eula', k('eula')) : '';
    body = (packs ? block(k('packs'), `<div class="bk-checks">${packs}${license}</div>`) : '') + block(k('fontFiles'), filesForm(step));
  } else if (step.kind === 'env') {
    body = step.env.map((item, index) => `
      <div class="bk-row bk-env" data-env="${index}">
        <input type="text" data-env-field="name" value="${escapeHtml(item.name)}" placeholder="NAME" spellcheck="false">
        <input type="text" data-env-field="value" value="${escapeHtml(item.value)}" placeholder="${escapeHtml(k('value'))}" spellcheck="false">
        <button type="button" class="secondary" data-drop-env="${index}" title="${escapeHtml(t('common.remove'))}">&times;</button>
      </div>`).join('') + `<button type="button" class="secondary" data-add-env><i class="fas fa-plus"></i> ${escapeHtml(tk('addVariable'))}</button>`;
  } else if (step.kind === 'proxy') {
    body = field(k('proxy'), optText(step, 'proxy', 'http://proxy.example.com:3128'))
      + field(k('no_proxy'), optText(step, 'no_proxy', 'intranet.example.com, 10.0.0.0/8'), tk('noProxyHelp'))
      + field(k('pip'), optText(step, 'pip', 'https://'))
      + field(k('npm'), optText(step, 'npm', 'https://'));
  } else if (step.kind === 'docker') {
    body = field(k('version'), optText(step, 'version', tk('latest')), tk('versionHelp'))
      + `<div class="bk-row">${optCheck(step, 'compose', 'Compose', true)}${optCheck(step, 'buildx', 'Buildx', true)}</div>`;
  } else if (step.kind === 'devkit') {
    const kit = String(opt(step, 'kit'));
    body = field(k('kit'), optSelect(step, 'kit', Object.keys(offered.devkits).map((name) => [name, tk(`devkits.${name}`)]), tk('pickKit')))
      + (offered.devkits[kit] ? block(tk(`devkitPackages.${kit}`), chips(step, 'packages', tk('devkitPlaceholder')), tk('devkitHelp')) : '');
  } else if (step.kind === 'launch') {
    body = field(k('placement'), optSelect(step, 'placement', ['replace', 'before'].map((name) => [name, tk(`placements.${name}`)])))
      + field(k('script'), scriptArea(step, 'application --flag'), tk('launchHelp'));
  } else if (step.kind === 'startup') {
    body = field(k('mode'), optSelect(step, 'mode', ['once', 'service'].map((name) => [name, tk(`startModes.${name}`)])))
      + field(k('scriptName'), optText(step, 'name', 'prepare'))
      + field(k('script'), scriptArea(step, 'mkdir -p /data/cache'), tk(`startHelp.${String(opt(step, 'mode', 'once'))}`));
  } else if (step.kind === 'run') {
    body = field(k('script'), scriptArea(step, "sed -i 's/old/new/' /etc/example.conf"), tk('scriptHelp'));
  } else {
    body = field(k('text'), `<textarea data-field="text" rows="6" spellcheck="false" placeholder="LABEL maintainer=&quot;me&quot;">${escapeHtml(step.text)}</textarea>`, tk('rawHelp'));
  }
  const note = step.kind === 'raw' ? '' : field(k('note'), text('note', step.note, tk(`kinds.${step.kind}.title`)));
  return `<p class="bk-kind-help">${escapeHtml(tk(`kinds.${step.kind}.help`))}</p>${body}${note}`;
}

function stepProblem(step: Step): string {
  const found = preview && preview.problems.find((problem) => problem.step === step.id);
  return found ? found.message : '';
}

function stepCard(step: Step, index: number): string {
  const kind = KINDS.find((item) => item.kind === step.kind);
  const open = step.id === openStep;
  const problem = stepProblem(step);
  return `
    <div class="bk-step${open ? ' open' : ''}${step.enabled ? '' : ' off'}${problem ? ' bad' : ''}${summary(step) ? '' : ' todo'}" data-id="${step.id}">
      <div class="bk-step-head" data-toggle>
        <i class="fas ${kind ? kind.icon : ''} fa-fw"></i>
        <div class="bk-step-title" role="button" tabindex="0" aria-expanded="${open}"><strong>${escapeHtml(step.note || tk(`kinds.${step.kind}.title`))}</strong><span data-summary>${escapeHtml(summary(step))}</span></div>
        <div class="bk-step-tools">
          <button type="button" data-move="-1" ${index === 0 ? 'disabled' : ''} title="${escapeHtml(tk('moveUp'))}"><i class="fas fa-arrow-up"></i></button>
          <button type="button" data-move="1" ${index === editing().steps.length - 1 ? 'disabled' : ''} title="${escapeHtml(tk('moveDown'))}"><i class="fas fa-arrow-down"></i></button>
          <button type="button" data-enable title="${escapeHtml(tk(step.enabled ? 'skipStep' : 'useStep'))}"><i class="fas ${step.enabled ? 'fa-eye' : 'fa-eye-slash'}"></i></button>
          <button type="button" data-remove title="${escapeHtml(t('common.remove'))}"><i class="fas fa-trash"></i></button>
        </div>
      </div>
      <p class="bk-step-error" data-error ${problem ? '' : 'hidden'}>${escapeHtml(problem)}</p>
      ${open ? `<div class="bk-step-body">${stepForm(step)}</div>` : ''}
    </div>`;
}

function renderSteps(): void {
  const { steps } = editing();
  takeTyped('#bk-steps');
  const list = steps.length
    ? steps.map((step, index) => stepCard(step, index)).join('')
    : `<p class="bk-empty">${escapeHtml(tk('noSteps'))}</p>`;
  keepFocus($('bk-steps'), () => { $('bk-steps').innerHTML = list; });
}

function renderMenus(): void {
  // Until the image is read, the steps of one distribution alone stay out of the menu.
  const hidden = offers ? offers.hidden : ['ppa'];
  const menu = GROUPS.map((group) => `<h5 class="bk-group">${escapeHtml(tk(`groups.${group}`))}</h5>${KINDS.filter((item) => item.group === group && !hidden.includes(item.kind)).map(({ kind, icon }) => `
    <button type="button" class="bk-kind" data-kind="${kind}">
      <i class="fas ${icon} fa-fw"></i><strong>${escapeHtml(tk(`kinds.${kind}.title`))}</strong><span>${escapeHtml(tk(`kinds.${kind}.short`))}</span>
    </button>`).join('')}`).join('');
  $('bk-add').innerHTML = menu;
  $('bk-snippets').innerHTML = menu;
}

/** A control of a step's form: what holds a value under a name. */
type Control = HTMLInputElement | HTMLSelectElement | HTMLTextAreaElement;

/**
 * The control an event happened on.
 * @param event The event.
 * @returns The input, select, or text area, or null for any other target.
 */
function controlOf(event: Event): Control | null {
  const { target } = event;
  return isTag(target, 'input') || isTag(target, 'select') || isTag(target, 'textarea') ? target : null;
}

/**
 * The step a control of the left pane belongs to: a card's, or the snippet being filled in.
 * @param element The control, or an element of a card.
 * @returns The step, or null for none.
 */
function stepOf(element: Element): Step | null {
  if (element.closest('#bk-snippet')) return snippet;
  const card = element.closest('.bk-step');
  return card instanceof HTMLElement ? editing().steps.find((step) => step.id === card.dataset.id) ?? null : null;
}

function redraw(step: Step): void {
  if (step === snippet) {
    takeTyped('#bk-snippet');
    renderSnippet();
  } else renderSteps();
  schedulePreview();
}

function onStepInput(event: Event): void {
  const control = controlOf(event);
  if (!control) return;
  const step = stepOf(control);
  if (!step) return;
  const value = isTag(control, 'input') && control.type === 'checkbox' ? control.checked : control.value;
  if (control.dataset.field) {
    step[control.dataset.field] = value;
    if ('redraw' in control.dataset) return redraw(step);
  } else if (control.dataset.opt) {
    step.options = fields(step.options);
    step.options[control.dataset.opt] = value;
    if ('redraw' in control.dataset) return redraw(step);
  } else if (control.dataset.member) {
    const list = listIn(step, control.dataset.member);
    if (isTag(control, 'input') && control.checked) list.push(control.value);
    else list.splice(list.indexOf(control.value), 1);
    return redraw(step);
  } else if (control.dataset.envField) {
    const row = control.closest('[data-env]');
    const entry = row instanceof HTMLElement ? step.env[Number(row.dataset.env)] : undefined;
    if (entry) entry[control.dataset.envField] = control.value;
  } else if ('search' in control.dataset) {
    return searchPackages(step, control);
  } else {
    return undefined;
  }
  const card = control.closest('#bk-steps .bk-step');
  if (card) {
    query(card, '[data-summary]').textContent = String(summary(step));
    if (control.dataset.field === 'note') query(card, '.bk-step-title strong').textContent = step.note || tk(`kinds.${step.kind}.title`);
  }
  return schedulePreview();
}

/** Put the names typed for a list among it, each once. */
function addNames(step: Step, list: string, value: string): void {
  const items = listIn(step, list);
  value.split(/[\s,]+/).filter(Boolean).forEach((name) => { if (!items.includes(name)) items.push(name); });
}

/**
 * Take the names left standing in the fields of the steps' lists, as Enter would: what is drawn anew or sent leaves them out.
 * @param pane The steps, or the snippet being filled in.
 * @returns Whether there were any.
 */
function takeTyped(pane: '#bk-steps' | '#bk-snippet'): boolean {
  let taken = false;
  queryAll(document, `${pane} [data-chip-input]`, 'input').forEach((input) => {
    const step = input.value.trim() ? stepOf(input) : null;
    if (!step) return;
    addNames(step, input.dataset.chipInput ?? '', input.value);
    input.value = '';
    taken = true;
  });
  if (taken) schedulePreview();
  return taken;
}

/**
 * Take the names left standing before the recipe goes anywhere.
 * @returns Whether there were any.
 */
function settleSteps(): boolean {
  if (!takeTyped('#bk-steps')) return false;
  renderSteps();
  return true;
}

function addChips(step: Step, list: string, value: string): void {
  addNames(step, list, value);
  redraw(step);
  const scope = step === snippet ? $('bk-snippet') : document.querySelector(`.bk-step[data-id="${step.id}"]`);
  const input = scope && scope.querySelector(`[data-chip-input="${list}"]`);
  if (input instanceof HTMLElement) input.focus();
}

function onStepKey(event: KeyboardEvent): void {
  const input = event.target;
  if (!isTag(input, 'input')) return;
  const list = input.dataset.chipInput;
  if (!list) return;
  const step = stepOf(input);
  if (!step) return;
  if (['Enter', ',', ' '].includes(event.key) && input.value.trim()) {
    event.preventDefault();
    addChips(step, list, input.value);
  } else if (event.key === 'Backspace' && !input.value && listIn(step, list).length) {
    listIn(step, list).pop();
    addChips(step, list, '');
  }
}

function showResults(control: Element, html: string): void {
  const box = control.closest('.bk-step-body, #bk-snippet-form')?.querySelector('[data-results]');
  if (box) box.innerHTML = html;
}

function searchPackages(step: Step, control: Control): void {
  clearTimeout(searchTimer);
  const query = control.value.trim();
  if (query.length < 2 || !targetApp()) return showResults(control, '');
  searchTimer = setTimeout(async () => {
    let found: Fields;
    try {
      found = fields(await secureFetch(`/api/admin/bakery/packages/${targetApp()}?q=${encodeURIComponent(query)}&family=${encodeURIComponent(draft ? draft.family : '')}`, { method: 'GET' }));
    } catch (error) {
      return showResults(control, `<p class="bk-sub">${escapeHtml(messageOf(error))}</p>`);
    }
    if (!control.isConnected || control.value.trim() !== query) return undefined;
    if (found.state === 'indexing') {
      showResults(control, `<p class="bk-sub"><span class="spinner-small"></span> ${escapeHtml(tk('indexing'))}</p>`);
      searchTimer = setTimeout(() => searchPackages(step, control), 3000);
      return undefined;
    }
    if (found.state !== 'ready') return showResults(control, `<p class="bk-sub">${escapeHtml(found.error || tk('noIndex'))}</p>`);
    const rows = recordsOf(found.results).filter((item) => !step.packages.includes(String(item.name))).map((item) => `
      <button type="button" data-add-chip="${escapeHtml(item.name)}"><strong>${escapeHtml(item.name)}</strong><span>${escapeHtml(item.description)}</span></button>`).join('');
    return showResults(control, rows || `<p class="bk-sub">${escapeHtml(tk('noPackages', { query }))}</p>`);
  }, 250);
  return undefined;
}

async function uploadFiles(step: Step | null, files: File[]): Promise<void> {
  for (const file of files) {
    try {
      const { uploadId, totalChunks } = await uploadInChunks(file, file.name);
      const kept = fields(await secureFetch('/api/admin/bakery/files', {
        method: 'POST', body: JSON.stringify({ upload_id: uploadId, total_chunks: totalChunks, filename: file.name }),
      }));
      const edited = editing();
      const name = String(kept.name);
      edited.files = edited.files.filter((item) => item.name !== kept.name).concat(kept);
      // A desktop entry has one icon.
      if (step && step.kind === 'desktop') step.files = [name];
      else if (step && !step.files.includes(name)) step.files.push(name);
    } catch (error) {
      showToast(tk('uploadFailed', { name: file.name, error: messageOf(error) }), true);
    }
  }
  if (step) redraw(step);
  renderFiles();
  schedulePreview();
}

async function onStepChange(event: Event): Promise<void> {
  const control = controlOf(event);
  if (!control) return;
  const step = stepOf(control);
  if (isTag(control, 'input') && 'upload' in control.dataset && control.files && control.files.length) {
    await uploadFiles(step, [...control.files]);
  } else if (step && 'pickFile' in control.dataset && control.value) {
    if (step.kind === 'desktop') step.files = [];
    step.files.push(control.value);
    redraw(step);
  }
}

function onStepClick(event: Event): void {
  const target = closestTo(event, 'button, [data-toggle]');
  if (!target) return;
  const step = stepOf(target);
  if (!step) return;
  const { steps } = editing();
  const index = steps.indexOf(step);
  if (target.dataset.move) {
    steps.splice(index, 1);
    steps.splice(index + Number(target.dataset.move), 0, step);
  } else if ('enable' in target.dataset) {
    step.enabled = !step.enabled;
  } else if ('remove' in target.dataset) {
    steps.splice(index, 1);
  } else if (target.dataset.dropChip) {
    const list = listIn(step, target.dataset.dropChip);
    list.splice(list.indexOf(target.dataset.value), 1);
  } else if (target.dataset.addChip) {
    // A name picked from what a search found stands in for what was searched.
    const searched = target.closest('.bk-step-body, #bk-snippet-form')?.querySelector('[data-search]');
    if (isTag(searched, 'input')) searched.value = '';
    return addChips(step, 'packages', target.dataset.addChip);
  } else if (target.dataset.bundle) {
    return addChips(step, 'packages', listOf(offers && offers.bundles[target.dataset.bundle]).join(' '));
  } else if (target.dataset.dropFile) {
    const dropped = target.dataset.dropFile;
    step.files = step.files.filter((name) => name !== dropped);
  } else if (target.dataset.dropEnv) {
    step.env.splice(Number(target.dataset.dropEnv), 1);
  } else if ('addEnv' in target.dataset) {
    step.env.push({ name: '', value: '' });
  } else if ('toggle' in target.dataset && step !== snippet) {
    openStep = openStep === step.id ? null : step.id;
    renderSteps();
    return paintCode();
  } else {
    return undefined;
  }
  return redraw(step);
}

function addStep(kind: string): void {
  const step = blankStep(kind);
  editing().steps.push(step);
  openStep = step.id;
  renderSteps();
  schedulePreview();
  const card = document.querySelector(`.bk-step[data-id="${step.id}"]`);
  if (card) card.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
}

// --- The editor: developer mode ------------------------------------------------------

function renderFiles(): void {
  const { files } = editing();
  $('bk-files').innerHTML = files.length ? files.map((file) => `
    <div class="bk-file">
      <code>files/${escapeHtml(file.name)}</code><span class="bk-sub">${escapeHtml(formatBytes(Number(file.size), t))}</span>
      <button type="button" class="secondary" data-forget-file="${escapeHtml(file.name)}" title="${escapeHtml(t('common.remove'))}">&times;</button>
    </div>`).join('') : `<p class="bk-sub">${escapeHtml(tk('noFiles'))}</p>`;
}

function renderSnippet(): void {
  $('bk-snippet').style.display = snippet ? '' : 'none';
  if (!snippet) return;
  $('bk-snippet-title').textContent = tk(`kinds.${snippet.kind}.title`);
  $('bk-snippet-form').innerHTML = stepForm(snippet);
}

async function insertSnippet(): Promise<void> {
  if (!snippet || !targetApp()) return;
  if (takeTyped('#bk-snippet')) renderSnippet();
  const edited = editing();
  let rendered: Fields;
  try {
    rendered = fields(await secureFetch(`/api/admin/bakery/preview/${targetApp()}`, {
      method: 'POST', body: JSON.stringify({ mode: 'guided', family: edited.family, steps: [snippet], files: edited.files }),
    }));
  } catch (error) {
    showToast(messageOf(error) ?? '', true);
    return;
  }
  const [block] = blocksOf(rendered.blocks);
  if (!block) {
    const [problem] = problemsOf(rendered.problems);
    showToast((problem && problem.message) || tk('snippetEmpty'), true);
    return;
  }
  const lines = String(rendered.dockerfile).split('\n').slice(block.start - 1, block.end).join('\n');
  const area = $('bk-text', 'textarea');
  const at = area.selectionStart;
  const before = area.value.slice(0, at);
  const lead = before && !before.endsWith('\n\n') ? (before.endsWith('\n') ? '\n' : '\n\n') : '';
  area.setRangeText(`${lead}${lines}\n`, at, area.selectionEnd, 'end');
  edited.dockerfile = area.value;
  paintGutter();
  snippet = null;
  renderSnippet();
  area.focus();
  schedulePreview();
}

async function setMode(mode: string): Promise<void> {
  const edited = editing();
  if (mode === edited.mode) return;
  if (settleSteps()) await runPreview();
  if (mode === 'dockerfile') {
    if (!edited.dockerfile.trim()) edited.dockerfile = (preview && preview.portable) || 'ARG BASE_IMAGE\nFROM ${BASE_IMAGE}\n';
  } else if (edited.dockerfile.trim() && !(await confirmDialog(t, { title: tk('toGuidedTitle'), message: tk('toGuided'), confirm: tk('toGuidedConfirm') }))) {
    return;
  }
  edited.mode = mode;
  renderEditor();
  schedulePreview(0);
}

// --- The editor: the Dockerfile ---------------------------------------------------------

function paintCode(): void {
  $('bk-code').dataset.empty = tk('baseNone');
  if (!preview) {
    $('bk-code').innerHTML = '';
    return;
  }
  const lines = preview.dockerfile.replace(/\n$/, '').split('\n');
  const owner = new Map<number, unknown>();
  preview.blocks.forEach((block) => {
    for (let line = block.start; line <= block.end; line += 1) owner.set(line, block.step);
  });
  $('bk-code').innerHTML = lines.map((line, index) => {
    const step = owner.get(index + 1) || '';
    const tinted = line.trimStart().startsWith('#')
      ? `<span class="c">${escapeHtml(line)}</span>`
      : escapeHtml(line).replace(INSTRUCTION, '$1<span class="k">$2</span>');
    return `<div class="bk-ln${step && step === openStep ? ' hot' : ''}" data-step="${escapeHtml(step)}"><span class="bk-no">${index + 1}</span><span class="bk-tx">${tinted || ' '}</span></div>`;
  }).join('');
}

/** Number the lines of the text a developer writes, marking the ones the server has something to say about. */
function paintGutter(): void {
  const marks = new Map(((preview && draft && draft.mode === 'dockerfile' && preview.problems) || []).filter((problem) => problem.line).map((problem) => [problem.line, problem.level]));
  const count = $('bk-text', 'textarea').value.split('\n').length;
  $('bk-gutter').replaceChildren(...Array.from({ length: count }, (_, index) => {
    const number = document.createElement('span');
    number.className = marks.get(index + 1) || '';
    number.textContent = String(index + 1);
    return index ? [document.createTextNode('\n'), number] : [number];
  }).flat());
  $('bk-gutter').scrollTop = $('bk-text').scrollTop;
}

function paintProblems(): void {
  const problems = [...((preview && preview.problems) || [])].sort((a, b) => a.line - b.line);
  paintGutter();
  $('bk-problems').replaceChildren(...problems.filter((problem) => !problem.step).map((problem) => {
    const item = document.createElement('li');
    item.className = problem.level;
    const icon = document.createElement('i');
    icon.className = `fas ${problem.level === 'error' ? 'fa-circle-xmark' : 'fa-triangle-exclamation'}`;
    item.append(icon, ' ');
    if (problem.line) {
      item.dataset.line = String(problem.line);
      const line = document.createElement('strong');
      line.textContent = tk('line', { line: problem.line });
      item.append(line, ' ');
    }
    item.append(Object.assign(document.createElement('bdi'), { textContent: problem.message }));
    return item;
  }));
  queryAll(document, '#bk-steps .bk-step').forEach((card) => {
    const step = draft ? draft.steps.find((item) => item.id === card.dataset.id) : undefined;
    const message = step ? stepProblem(step) : '';
    card.classList.toggle('bad', Boolean(message));
    card.classList.toggle('todo', step !== undefined && !summary(step));
    const note = query(card, '[data-error]');
    note.hidden = !message;
    note.textContent = message;
  });
}

function schedulePreview(delay = 350): void {
  keepDraft();
  clearTimeout(previewTimer);
  previewTimer = setTimeout(runPreview, delay);
}

async function runPreview(): Promise<void> {
  const target = targetApp();
  if (!draft || !target) {
    preview = null;
    paintCode();
    paintProblems();
    return;
  }
  const run = ++previewRun;
  let rendered: Fields;
  try {
    rendered = fields(await secureFetch(`/api/admin/bakery/preview/${target}`, { method: 'POST', body: JSON.stringify(recipeBody()) }));
  } catch (error) {
    if (run === previewRun) $('bk-problems').innerHTML = `<li class="error"><i class="fas fa-circle-xmark"></i> ${escapeHtml(messageOf(error))}</li>`;
    return;
  }
  if (run !== previewRun || !draft) return;
  preview = { dockerfile: String(rendered.dockerfile), portable: stringOr(rendered.portable) ?? '', blocks: blocksOf(rendered.blocks), problems: problemsOf(rendered.problems) };
  // The image, or the family chosen for it, decides what the steps offer.
  const offered = JSON.stringify(rendered.offers);
  if (offered !== offersText) {
    offersText = offered;
    offers = isRecord(rendered.offers) ? offersOf(rendered.offers) : null;
    renderMenus();
    if (!document.activeElement || !document.activeElement.closest('#bk-steps, #bk-snippet-form')) {
      renderSteps();
      renderSnippet();
    }
  }
  if (draft.mode === 'guided') paintCode();
  paintProblems();
}

function onCodeHover(event: Event): void {
  const line = closestTo(event, '.bk-ln');
  const step = event.type === 'mouseover' && line ? line.dataset.step : '';
  queryAll(document, '#bk-steps .bk-step').forEach((card) => card.classList.toggle('lit', Boolean(step) && card.dataset.id === step));
}

function onStepHover(event: Event): void {
  const card = event.type === 'mouseover' ? closestTo(event, '.bk-step') : null;
  const id = card ? card.dataset.id : openStep;
  queryAll(document, '#bk-code .bk-ln').forEach((line) => line.classList.toggle('hot', Boolean(id) && line.dataset.step === id));
}

function selectLine(number: number): void {
  const area = $('bk-text', 'textarea');
  const lines = area.value.split('\n');
  const start = lines.slice(0, number - 1).reduce((sum, line) => sum + line.length + 1, 0);
  area.focus();
  area.setSelectionRange(start, start + (lines[number - 1] || '').length);
}

// --- The editor: builds ------------------------------------------------------------------

/**
 * The elements a build is shown in: the list's panel for a saved recipe, the editor's for a trial.
 * @returns The box, its spinner, its state line, and its output.
 */
function panel(): { box: HTMLElement; spinner: HTMLElement; state: HTMLElement; log: HTMLElement } {
  return build && build.list
    ? { box: $('bk-panel'), spinner: $('bk-panel-spinner'), state: $('bk-panel-state'), log: $('bk-panel-log') }
    : { box: $('bk-build'), spinner: $('bk-build-spinner'), state: $('bk-build-state'), log: $('bk-log') };
}

function paintBuild(): void {
  $('bk-build').style.display = build && !build.list ? '' : 'none';
  $('bk-panel').style.display = build && build.list ? '' : 'none';
  if (!build) return;
  const { spinner, state } = panel();
  const running = build.state === 'queued' || build.state === 'building';
  spinner.style.display = running ? '' : 'none';
  const vars = { seconds: Math.round(Number(build.elapsed || 0)), name: build.name || '' };
  if (build.list) {
    const labels: Record<string, string | undefined> = { queued: 'buildQueued', building: 'listBuilding', ready: 'listBaked', failed: 'listFailed' };
    state.textContent = tk(labels[build.state] || 'listBuilding', vars);
    $('bk-panel-note').textContent = tk('rebakeNote', { image: build.image || '' });
    $('bk-panel-done').style.display = build.state === 'ready' ? '' : 'none';
  } else {
    const labels: Record<string, string | undefined> = { queued: 'buildQueued', building: 'buildRunning', ready: 'trialReady', failed: 'buildFailed' };
    const label = labels[build.state] || 'buildRunning';
    state.textContent = tk(label, vars);
    $('bk-trial').style.display = build.state === 'ready' && build.id ? '' : 'none';
  }
  state.className = build.state === 'failed' ? 'error' : '';
}

function appendLog(lines: unknown[]): void {
  if (!lines.length) return;
  const { log } = panel();
  const pinned = log.scrollTop + log.clientHeight >= log.scrollHeight - 24;
  log.append(document.createTextNode(`${lines.join('\n')}\n`));
  if (pinned) log.scrollTop = log.scrollHeight;
}

/** The answers that may be lost in a row before a build is given up: the build goes on without its page. */
const MOST_LOST = 30;

async function followBuild(lost = 0): Promise<void> {
  clearTimeout(buildTimer);
  if (!build || !build.id) return;
  const { id } = build;
  try {
    const news = fields(await secureFetch(`/api/admin/bakery/builds/${id}?after=${String(build.next)}`, { method: 'GET' }));
    if (!build || build.id !== id) return;
    appendLog(listOf(news.lines));
    Object.assign(build, { state: String(news.state), next: news.next, elapsed: news.elapsed, error: news.error });
  } catch (error) {
    if (!build || build.id !== id) return;
    // A server that knows no such build says so; any other failure is of the way to it, not of the build.
    if (!(isRecord(error) && error.status === 404) && lost < MOST_LOST) {
      buildTimer = setTimeout(() => { void followBuild(lost + 1); }, 1000);
      return;
    }
    Object.assign(build, { state: 'failed', error: messageOf(error) });
  }
  paintBuild();
  if (build.state === 'queued' || build.state === 'building') buildTimer = setTimeout(() => { void followBuild(); }, 1000);
  else if (build.list) void refresh(true);
}

function watchBuild(answer: unknown, extra: Partial<Build> = {}): void {
  const started = fields(answer);
  build = { id: String(started.id), state: String(started.state), next: 0, elapsed: 0, ...extra };
  const { box, log } = panel();
  log.textContent = '';
  paintBuild();
  box.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
  void followBuild();
}

/**
 * Show a baked application's build under the list: the one running, followed as it goes, else the output of its last.
 * @param answer The baked application as the server gives it.
 */
async function showRecipeBuild(answer: unknown): Promise<void> {
  clearTimeout(buildTimer);
  const recipe = fields(answer);
  const status = fields(recipe.status);
  const about = { list: true, name: String(recipe.app_name || recipe.app_id), image: recipe.image };
  if (status.build) {
    watchBuild({ id: status.build, state: 'building' }, about);
    return;
  }
  build = { id: '', state: status.state === 'error' ? 'failed' : 'ready', next: 0, elapsed: 0, ...about };
  $('bk-panel-log').textContent = '';
  paintBuild();
  try {
    const { lines } = fields(await secureFetch(`/api/admin/bakery/apps/${String(recipe.app_id)}/log`, { method: 'GET' }));
    if (build && build.list && build.name === about.name) appendLog(listOf(lines));
  } catch (error) { /* the state line stands without the output */ }
  $('bk-panel').scrollIntoView({ block: 'nearest', behavior: 'smooth' });
}

async function tryBuild(): Promise<void> {
  const edited = editing();
  settleSteps();
  if (edited.mode === 'dockerfile') edited.dockerfile = $('bk-text', 'textarea').value;
  try {
    watchBuild(await secureFetch(`/api/admin/bakery/builds/${targetApp()}`, { method: 'POST', body: JSON.stringify(recipeBody()) }));
  } catch (error) {
    showToast(messageOf(error) ?? '', true);
  }
}

/** Open a session of the application on the image the followed build made, in a tab that shows the launch. */
async function launchTrial(): Promise<void> {
  const id = randomUuid();
  const app = appOf(targetApp()) || {};
  try {
    await request('reserveTab', { reserve: true, launch: { id, app: app.name || '', logo: app.logo || '', room: false } });
  } catch (error) {
    const reasons: Record<string, string | undefined> = { noSessionOrigin: t('popup.status.noSessionOrigin'), popupBlocked: t('web.home.popupBlocked') };
    const message = messageOf(error) ?? '';
    showToast(reasons[message] || message, true);
    return;
  }
  const channel = new BroadcastChannel(`sealskin-launch-${id}`);
  let news: Fields | null = null;
  const tell = (message: Fields): void => {
    news = message;
    channel.postMessage(message);
  };
  channel.onmessage = (event: MessageEvent<unknown>) => { if (isRecord(event.data) && event.data.hello && news) channel.postMessage(news); };
  const trial = $('bk-trial', 'button');
  trial.disabled = true;
  try {
    tell({ posted: true });
    const session = fields(await postLaunch('/api/admin/bakery/try', { launch_id: id, build_id: build ? build.id : undefined, timezone: browserTimezone(), wayland_mode: true }));
    await request('openSession', { sessionId: session.session_id, sessionUrl: session.session_url, launchId: id });
    channel.close();
  } catch (error) {
    tell({ error: messageOf(error) });
    setTimeout(() => channel.close(), 120000);
    showToast(t('options.status.launchFailed', { error: messageOf(error) }), true);
  }
  trial.disabled = false;
}

/**
 * Keep the draft: a new recipe as version 1, else as the recipe's next version where it changed.
 * @returns The recipe as the server lists it, or null where it was not kept.
 */
async function sendDraft(): Promise<Fields | null> {
  const edited = editing();
  settleSteps();
  if (edited.mode === 'dockerfile') edited.dockerfile = $('bk-text', 'textarea').value;
  else edited.files = edited.files.filter((file) => edited.steps.some((step) => step.files.includes(String(file.name))));
  const name = edited.name.trim();
  if (!name || !edited.base_app_id) {
    $('bk-name').focus();
    showToast(tk('recipeInvalid'), true);
    return null;
  }
  const body = JSON.stringify({ ...recipeBody(), name, base_app_id: edited.base_app_id });
  try {
    const saved = fields(edited.id
      ? await secureFetch(`/api/admin/bakery/recipes/${edited.id}`, { method: 'PUT', body })
      : await secureFetch('/api/admin/bakery/recipes', { method: 'POST', body }));
    const before = edited.version;
    Object.assign(edited, { id: String(saved.id), version: Number(saved.version) });
    keepDraft();
    await refresh();
    fillAppSelects();
    renderBar();
    showToast(tk(edited.version === before ? 'savedSame' : 'saved', { version: edited.version }));
    return saved;
  } catch (error) {
    showToast(messageOf(error) ?? '', true);
    return null;
  }
}

/**
 * Save the recipe in the editor, once however often its buttons are clicked:
 * a new recipe has no id to be saved under until the server has answered.
 * @returns The recipe as saved, or null where it was not.
 */
async function saveDraft(): Promise<Fields | null> {
  if (saving || !draft) return null;
  saving = true;
  renderBar();
  const saved = await sendDraft();
  saving = false;
  if (draft) renderBar();
  return saved;
}

/** Save the draft, then open the bake dialog of the recipe. */
async function saveAndBake(): Promise<void> {
  const saved = await saveDraft();
  if (saved) openBake(recipeOf(saved.id) || saved);
}

/** Save a kept version again as the recipe's newest, and edit that. */
async function revert(): Promise<void> {
  const edited = editing();
  const version = Number($('bk-version', 'select').value);
  if (!(await leaveDraft())) return;
  const sure = await confirmDialog(t, { title: tk('revertTitle'), message: tk('confirmRevert', { version }), confirm: tk('revert') });
  if (!sure) return;
  try {
    const saved = await secureFetch(`/api/admin/bakery/recipes/${edited.id}/revert`, { method: 'POST', body: JSON.stringify({ version }) });
    await refresh();
    await openEditor(draftOf(saved));
    showToast(tk('saved', { version: Number(fields(saved).version) }));
  } catch (error) {
    showToast(messageOf(error) ?? '', true);
  }
}

// --- Comparing versions ---------------------------------------------------------------

/** Open the comparison of the version picked in the editor with the newest, or of the newest with the one before it. */
async function openCompare(): Promise<void> {
  try {
    compared = fields(await secureFetch(`/api/admin/bakery/recipes/${editing().id}`, { method: 'GET' }));
  } catch (error) {
    showToast(messageOf(error) ?? '', true);
    return;
  }
  const versions = recordsOf(compared.versions).reverse();
  const latest = versions[0].version;
  const picked = $('bk-version', 'select').value;
  const [from, to] = [$('bk-compare-from', 'select'), $('bk-compare-to', 'select')];
  from.innerHTML = to.innerHTML = versions.map((version) => `<option value="${escapeHtml(version.version)}">${escapeHtml(versionLabel(version, latest))}</option>`).join('');
  to.value = String(latest);
  from.value = picked === to.value && versions.length > 1 ? String(versions[1].version) : picked;
  $('bk-compare-title').textContent = tk('compareTitle', { name: compared.name });
  paintCompare();
  $('bk-compare-modal').style.display = 'block';
}

const stepTitle = (step: Fields): string => String(step.note || tk(`kinds.${String(step.kind)}.title`));

/** How a value of a recipe reads where the editor shows it by a name of its own. */
function sayValue(name: string, value: unknown): string {
  if (typeof value === 'boolean') return t(value ? 'common.yes' : 'common.no');
  const chosen = String(value);
  switch (name) {
    case 'step': return stepTitle(fields(value)) + (fields(value).enabled === false ? ` (${tk('stepSkipped')})` : '');
    case 'family': return chosen || tk('familyAuto');
    case 'action': return tk(`actions.${chosen}`);
    case 'category': return tk(`categories.${chosen}`);
    case 'kit': return tk(`devkits.${chosen}`);
    case 'placement': return tk(`placements.${chosen}`);
    case 'packs': return tk(`fontPacks.${chosen}`);
    case 'mode': return tk({ guided: 'modeGuided', dockerfile: 'modeDeveloper' }[chosen] ?? `startModes.${chosen}`);
    default: return chosen;
  }
}

/** A field's name over what differs in it, as the editor labels it. */
function fieldLabel(name: string, step: Fields | null): string {
  if (!step) return { mode: tk('compareMode'), family: tk('family'), steps: tk('steps'), files: tk('files') }[name] ?? 'Dockerfile';
  if (name === 'files') return tk('files');
  if (name === 'env') return tk('kinds.env.title');
  if (name === 'compose' || name === 'buildx') return name === 'compose' ? 'Compose' : 'Buildx';
  return tk(`fields.${name === 'name' && step.kind === 'startup' ? 'scriptName' : name}`);
}

function rowLine(row: Row, numbered: boolean): string {
  if (row.mark === 'gap') return '<div class="bk-diff-gap" aria-hidden="true">⋯</div>';
  const [tag, sign, label] = { same: ['div', '', ''], added: ['ins', '+', tk('compareAdded')], removed: ['del', '−', tk('compareRemoved')] }[row.mark];
  const mark = sign ? `<span class="bk-sign" role="img" aria-label="${escapeHtml(label)}">${sign}</span>` : '<span class="bk-sign"></span>';
  return `<${tag}>${mark}${numbered ? `<span class="bk-no" aria-hidden="true">${row.at + 1}</span>` : ''}<span class="bk-diff-text">${escapeHtml(row.text)}</span></${tag}>`;
}

function partCard(part: Part): string {
  const change = (item: Change): string => `<h5>${escapeHtml(fieldLabel(item.field, part.step))}</h5><div class="bk-diff">${item.rows.map((row) => rowLine(row, item.text)).join('')}</div>`;
  const pill = { changed: '', added: `<span class="pill active">${escapeHtml(tk('compareAdded'))}</span>`, removed: `<span class="pill off">${escapeHtml(tk('compareRemoved'))}</span>` }[part.state];
  return `<section class="bk-part">${part.step ? `<h4>${escapeHtml(stepTitle(part.step))} ${pill}</h4>` : ''}${part.changes.map(change).join('')}</section>`;
}

function paintCompare(): void {
  const chosen = (id: string): Fields => fields(recordsOf(compared.versions).find((version) => String(version.version) === $(id, 'select').value));
  const parts = compareRecipes(chosen('bk-compare-from'), chosen('bk-compare-to'), sayValue);
  const same = $('bk-compare-same');
  same.textContent = parts.length ? '' : tk('compareSame');
  same.hidden = parts.length > 0;
  $('bk-compare-parts').innerHTML = parts.map(partCard).join('');
}

// --- The editor: open and close ---------------------------------------------------------

function renderEditor(): void {
  const edited = editing();
  const guided = edited.mode === 'guided';
  fillAppSelects();
  renderBar();
  $('bk-guided').style.display = guided ? '' : 'none';
  $('bk-dev').style.display = guided ? 'none' : '';
  $('bk-code').style.display = guided ? '' : 'none';
  $('bk-edit').style.display = guided ? 'none' : '';
  $('bk-text', 'textarea').value = edited.dockerfile;
  renderSteps();
  renderFiles();
  renderSnippet();
  paintCode();
  paintProblems();
  paintBuild();
}

/**
 * Open a draft in the editor.
 * @param opened The draft, or null for a new recipe.
 */
async function openEditor(opened: Draft | null): Promise<void> {
  draft = opened || { id: '', base_app_id: '', name: '', version: 0, mode: 'guided', family: '', steps: [], dockerfile: '', files: [] };
  keepDraft();
  preview = null;
  snippet = null;
  build = null;
  openStep = null;
  clearTimeout(buildTimer);
  $('bk-log').textContent = '';
  $('bk-list').style.display = 'none';
  $('bk-editor').style.display = '';
  renderEditor();
  await loadBase();
}

/**
 * Whether the draft in the editor may be left for another: there is none, it is what was saved, or the administrator says so.
 * @returns Whether to go on.
 */
async function leaveDraft(): Promise<boolean> {
  if (!draft) return true;
  settleSteps();
  const kept = recipeOf(draft.id);
  const empty = !draft.id && !draft.name.trim() && !draft.steps.length && !draft.dockerfile.trim();
  const same = kept && JSON.stringify(draftOf(kept)) === JSON.stringify(draftOf(draft));
  return empty || same || confirmDialog(t, { title: tk('discardTitle'), message: tk('confirmDiscard'), confirm: tk('discard'), danger: true });
}

async function closeEditor(): Promise<void> {
  draft = null;
  keepDraft();
  build = null;
  clearTimeout(buildTimer);
  clearTimeout(previewTimer);
  paintBuild();
  $('bk-editor').style.display = 'none';
  $('bk-list').style.display = '';
  await refresh();
}

/** Empty the recipe in the editor: its steps, its Dockerfile, and its files. The application, its name, and its icon stay. */
async function clearRecipe(): Promise<void> {
  const sure = await confirmDialog(t, { title: tk('clearTitle'), message: tk('confirmClear'), confirm: tk('clear'), danger: true });
  if (!sure) return;
  const edited = editing();
  edited.steps = [];
  edited.files = [];
  edited.family = '';
  edited.dockerfile = edited.mode === 'dockerfile' ? 'ARG BASE_IMAGE\nFROM ${BASE_IMAGE}\n' : '';
  openStep = null;
  snippet = null;
  build = null;
  clearTimeout(buildTimer);
  renderEditor();
  schedulePreview(0);
}

function wire(): void {
  wired = true;
  renderMenus();
  $('bk-new').addEventListener('click', async () => { if (await leaveDraft()) await openEditor(null); });
  query(document, '#bk-table tbody').addEventListener('click', onListClick);
  $('bk-close').addEventListener('click', async () => { if (await leaveDraft()) await closeEditor(); });
  $('bk-save').addEventListener('click', saveDraft);
  $('bk-bake').addEventListener('click', saveAndBake);
  $('bk-version').addEventListener('change', renderBar);
  $('bk-revert').addEventListener('click', revert);
  $('bk-compare').addEventListener('click', openCompare);
  $('bk-compare-modal').addEventListener('change', paintCompare);
  $('bk-access-form').addEventListener('submit', saveAccess);
  $('bk-bake-modal').addEventListener('change', paintBakeChoice);
  $('bk-bake-go').addEventListener('click', bake);
  $('bk-try').addEventListener('click', tryBuild);
  $('bk-trial').addEventListener('click', launchTrial);
  const baseApp = $('bk-base-app', 'select');
  baseApp.addEventListener('change', () => {
    editing().base_app_id = baseApp.value;
    void loadBase();
  });
  const nameInput = $('bk-name', 'input');
  nameInput.addEventListener('input', () => {
    editing().name = nameInput.value;
    keepDraft();
  });
  const iconUpload = $('bk-bake-upload', 'input');
  iconUpload.addEventListener('change', () => {
    const file = iconUpload.files ? iconUpload.files[0] : undefined;
    iconUpload.value = '';
    if (!file) return;
    const reader = new FileReader();
    reader.onload = () => {
      bakeIcon = String(reader.result);
      $('bk-bake-icon', 'img').src = bakeIcon;
    };
    reader.readAsDataURL(file);
  });
  $('bk-clear').addEventListener('click', clearRecipe);
  $('bk-panel-close').addEventListener('click', () => {
    build = null;
    clearTimeout(buildTimer);
    paintBuild();
  });
  $('bk-panel-done').addEventListener('click', () => $('bk-panel-close').click());
  const family = $('bk-family', 'select');
  family.addEventListener('change', () => {
    editing().family = family.value;
    renderBar();
    schedulePreview(0);
  });
  $('bk-mode').addEventListener('click', (event) => {
    const button = closestTo(event, 'button[data-mode]');
    if (button) void setMode(button.dataset.mode ?? '');
  });
  $('bk-add').addEventListener('click', (event) => {
    const button = closestTo(event, 'button[data-kind]');
    if (button) addStep(button.dataset.kind ?? '');
  });
  $('bk-snippets').addEventListener('click', (event) => {
    const button = closestTo(event, 'button[data-kind]');
    if (!button) return;
    snippet = blankStep(button.dataset.kind ?? '');
    renderSnippet();
  });
  $('bk-snippet-insert').addEventListener('click', insertSnippet);
  $('bk-snippet-cancel').addEventListener('click', () => {
    snippet = null;
    renderSnippet();
  });
  for (const pane of [$('bk-steps'), $('bk-snippet-form')]) {
    pane.addEventListener('input', onStepInput);
    pane.addEventListener('change', onStepChange);
    pane.addEventListener('click', onStepClick);
    pane.addEventListener('keydown', onStepKey);
  }
  $('bk-steps').addEventListener('mouseover', onStepHover);
  $('bk-steps').addEventListener('mouseout', onStepHover);
  $('bk-code').addEventListener('mouseover', onCodeHover);
  $('bk-code').addEventListener('mouseout', onCodeHover);
  $('bk-code').addEventListener('click', (event) => {
    const line = closestTo(event, '.bk-ln');
    if (!line || !line.dataset.step) return;
    openStep = line.dataset.step;
    renderSteps();
    paintCode();
    const card = document.querySelector(`.bk-step[data-id="${openStep}"]`);
    if (card) card.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
  });
  const area = $('bk-text', 'textarea');
  area.addEventListener('input', () => {
    editing().dockerfile = area.value;
    paintGutter();
    schedulePreview(600);
  });
  area.addEventListener('scroll', () => { $('bk-gutter').scrollTop = area.scrollTop; });
  area.addEventListener('keydown', (event) => {
    if (event.key !== 'Tab' || event.shiftKey) return;
    event.preventDefault();
    area.setRangeText('  ', area.selectionStart, area.selectionEnd, 'end');
    editing().dockerfile = area.value;
  });
  $('bk-problems').addEventListener('click', (event) => {
    const item = closestTo(event, 'li[data-line]');
    if (item && draft && draft.mode === 'dockerfile') selectLine(Number(item.dataset.line));
  });
  $('bk-copy').addEventListener('click', async () => {
    try {
      await navigator.clipboard.writeText(editing().mode === 'guided' ? (preview ? preview.dockerfile : '') : area.value);
      showToast(tk('copied'));
    } catch (error) {
      showToast(t('options.status.copyFailed'), true);
    }
  });
  const devUpload = $('bk-dev-upload', 'input');
  devUpload.addEventListener('change', async () => {
    await uploadFiles(null, [...(devUpload.files ?? [])]);
    devUpload.value = '';
  });
  $('bk-files').addEventListener('click', (event) => {
    const button = closestTo(event, 'button[data-forget-file]');
    if (!button) return;
    const name = button.dataset.forgetFile;
    const edited = editing();
    edited.files = edited.files.filter((file) => file.name !== name);
    edited.steps.forEach((step) => { step.files = step.files.filter((item) => item !== name); });
    renderFiles();
    schedulePreview();
  });
}

/**
 * Show the Bakery tab: the list, read again from the server, or the draft a page of this tab left in the editor.
 * @param options The translator, the installed applications, and what reads them again.
 */
export async function openBakery(options: BakeryOptions): Promise<void> {
  t = options.t;
  deps = options;
  if (!wired) wire();
  if (!appsList().length) await deps.refreshApps();
  if (!draft) {
    await refresh();
    const kept = keptDraft();
    if (kept) await openEditor(kept);
  }
  paintBuild();
}

/**
 * Open the recipe a baked application was baked from in the editor; the tab is shown first (`openBakery`).
 * @param appId The baked application.
 */
export async function editBaked(appId: unknown): Promise<void> {
  await refresh();
  const baked = data.apps.find((app) => app.app_id === appId);
  const recipe = baked ? recipeOf(baked.recipe_id) : undefined;
  if (recipe && (await leaveDraft())) await openEditor(draftOf(recipe));
}
