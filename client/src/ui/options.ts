/**
 * Options / admin dashboard. Served by the server and framed by a shell.
 *
 * The connection settings (server, keys) live in the shell's bundled connect
 * page; this page only shows who is connected and lets the user jump there.
 * In the web app there are none: the page shows who is signed in and signs out.
 * @module
 */

import { bridge, request, type FetchOptions, type HelloInfo, type PublicConfig } from '../lib/bridge.ts';
import { secureFetch, fetchSchema, openPage } from '../lib/api.ts';
import { byId as $, closestTo, findById, inputText, query, queryAll, textOf, type Control } from '../lib/elements.ts';
import { lowLimits, postLaunch } from '../lib/launch-answer.ts';
import { loadTranslator, applyTranslations, type Translator } from '../lib/i18n.ts';
import { browserTimezone } from '../lib/timezone.ts';
import { defaultLanguage, supportedLangs } from '../lib/languages.ts';
import { sendForgedSignIn } from '../lib/proxy-check.ts';
import { namedBy, reachableSessionOrigin, sessionHost, sessionsOutOfReach } from '../lib/session-origin.ts';
import { confirmDialog, holdFocus } from '../lib/modal.ts';
import { randomUuid } from '../lib/uuid.ts';
import { apiError } from '../lib/api-error.ts';
import { arrayBufferToBase64 } from '../lib/crypto-utils.ts';
import { qrSvg } from '../lib/qr.ts';
import { groupsHeld } from '../lib/user-groups.ts';
import { holding } from '../lib/holding.ts';
import { keepFocus } from '../lib/keep-focus.ts';
import { latest } from '../lib/latest.ts';
import { gpuLabel } from '../lib/gpus.ts';
import { clusterOf, gpuOf, type ClusterGpu, type LaunchCluster } from '../lib/homes.ts';
import { fields, isRecord, isTag, listOf, messageOf, recordsOf, stringOr, type Fields } from '../lib/narrow.ts';
import { openBakery, editBaked } from './bakery.ts';
import { openBrowserPolicies } from './browser-policies.ts';
import { openCollaborationProfiles } from './collaboration-profiles.ts';
import {
  announce, byCodeUnits, escapeHtml, formatBytes, formatDate, timeAgo, forgetIcons, formatLogoSrc, hydrateLogos, showToast, tOr,
  addMobileSafeArea, addMobileBackButton, downloadBlob, currentLocale, apiUrl,
} from '../lib/dom.ts';

let t: Translator;
let info: HelloInfo;
let config: PublicConfig = {};

const displayStatus = (message: string, isError = false): void => showToast(message, isError);

/** How often each form's dialog has been opened, to tell the opening a late answer belongs to. */
const openings = new Map<HTMLElement, number>();

/** Show the dialog of a form. */
function showForm(modal: HTMLElement): void {
  openings.set(modal, (openings.get(modal) ?? 0) + 1);
  modal.style.display = 'block';
}

/**
 * Tie a form's answer to the dialog it was sent from.
 * @param modal The dialog, as it is when the form is sent.
 * @returns Closes the dialog, unless it has been opened again since, and says whether it did.
 */
function closing(modal: HTMLElement): () => boolean {
  const opening = openings.get(modal);
  return () => {
    if (openings.get(modal) !== opening) return false;
    modal.style.display = 'none';
    return true;
  };
}

/**
 * Run a form's submission with its button held down until it is answered.
 * @param form The form submitted.
 * @param work What the submission does.
 */
const submitOnce = (form: HTMLFormElement, work: () => Promise<unknown>): Promise<void> => holding(query(form, 'button[type="submit"]', 'button'), work);

const dashboardUsername = $('dashboard-username');
const dashboardRole = $('dashboard-role');
const dashboardServerIp = $('dashboard-server-ip');
const dashboardApiPort = $('dashboard-api-port');
const dashboardCpuModel = $('dashboard-cpu-model');
const dashboardDiskInfo = $('dashboard-disk-info');
const dashboardDiskUsageText = $('dashboard-disk-usage-text');
const dashboardDiskUsageBar = $('dashboard-disk-usage-bar', 'progress');
const searchEngineDashboardSelect = $('searchEngineDashboard', 'select');
const changeConnectionButton = $('change-connection-button', 'button');
const adminNavLinks = queryAll(document, '.admin-nav-link');
const adminNavSeparator = $('admin-nav-separator');
const serverPublicKeyDisplay = $('server-public-key-display', 'textarea');
const addAdminForm = $('add-admin-form', 'form');
const addUserForm = $('add-user-form', 'form');
const addGroupForm = $('add-group-form', 'form');
const homeDirTabButton = $('homedir-tab-button', 'button');
const addHomeDirForm = $('add-homedir-form', 'form');
const homeDirsTbody = query(document, '#homedirs-table tbody', 'tbody');
const sessionsTabButton = $('sessions-tab-button', 'button');
const sessionsContainer = $('sessions-container');
const refreshSessionsBtn = $('refresh-sessions-btn', 'button');
const userEditModal = $('user-edit-modal');
const userEditForm = $('user-edit-form', 'form');
const groupEditModal = $('group-edit-modal');
const userApproveModal = $('user-approve-modal');
const userApproveForm = $('user-approve-form', 'form');
const groupEditForm = $('group-edit-form', 'form');
const userConfigModal = $('user-config-modal');
const generatedConfigText = $('generatedConfigText', 'textarea');
const copyConfigBtn = $('copyConfigBtn', 'button');
const downloadConfigBtn = $('downloadConfigBtn', 'button');
const configModalWarning = $('config-modal-warning');
const configModalInfo = $('config-modal-info');
const userHomeDirModal = $('user-homedir-modal');
const userHomeDirsTbody = query(document, '#user-homedirs-table tbody', 'tbody');
const adminAddHomeDirForm = $('admin-add-homedir-form', 'form');
const appInstallModal = $('app-install-modal');
const appInstallForm = $('app-install-form', 'form');
const appStoreSelect = $('app-store-select', 'select');
const refreshAppStoreBtn = $('refresh-app-store-btn', 'button');
const appStoreUrlInput = $('app-store-url', 'input');
const saveAppStoreUrlBtn = $('save-app-store-url-btn', 'button');
const removeAppStoreBtn = $('remove-app-store-btn', 'button');
const addAppStoreForm = $('add-app-store-form', 'form');
const addManualAppBtn = $('add-manual-app-btn', 'button');
const availableAppsContainer = $('available-apps-container');
const installedAppsTbody = query(document, '#installed-apps-table tbody', 'tbody');
const imageUpdateModal = $('image-update-modal');
const imageUpdateModalTitle = $('image-update-modal-title');
const imageUpdateModalBody = $('image-update-modal-body');
const imageUpdateModalFooter = $('image-update-modal-footer');

let APP_TEMPLATE_SETTINGS: TemplateSetting[] = [];
let appTemplateTabInitialized = false;
let appLaboratoryTabInitialized = false;
let isLoggedIn = false;
let isAdmin = false;
// Whether a launched session could not be opened from here.
let outOfReach = false;

/** A record's id and name, as the installed application form offers it. */
interface Named {
  id: unknown;
  name: unknown;
}

/** What the administrator's lists hold, each read as a list. */
interface AdminData {
  users: Fields[];
  groups: Fields[];
  admins: Fields[];
  server_public_key?: unknown;
  api_port: unknown;
  session_port: unknown;
  appStores: Fields[];
  installedApps: Fields[];
  availableApps: Fields[];
  appTemplates: Fields[];
  gpus: ClusterGpu[];
  prootCatalogs: Fields[];
  proot_catalogs: Named[];
  browser_policies: Named[];
  collaboration_profiles: Named[];
  proot_remote: unknown;
  vpnProfiles: Fields[];
}

let adminData: AdminData = {
  users: [],
  groups: [],
  admins: [],
  api_port: 8000,
  session_port: 8443,
  appStores: [],
  installedApps: [],
  availableApps: [],
  appTemplates: [],
  gpus: [],
  prootCatalogs: [],
  proot_catalogs: [],
  browser_policies: [],
  collaboration_profiles: [],
  proot_remote: 'linuxserver/proot-apps',
  vpnProfiles: [],
};

/** Where a table's pages stand and what its search box holds. */
interface TableState {
  currentPage: number;
  searchTerm: string;
}

const tableStates: Record<TableName, TableState> = {
  users: { currentPage: 1, searchTerm: '' },
  groups: { currentPage: 1, searchTerm: '' },
  admins: { currentPage: 1, searchTerm: '' },
  installedApps: { currentPage: 1, searchTerm: '' },
  availableApps: { currentPage: 1, searchTerm: '' },
  prootCatalogs: { currentPage: 1, searchTerm: '' },
  vpnProfiles: { currentPage: 1, searchTerm: '' },
};
/** The application the laboratory edits, and its trial session. */
interface LabState {
  isEditing: boolean;
  currentApp: Fields | null;
  currentSessionId: string | null;
  base64Icon: string;
  isDirty: boolean;
}

let labState: LabState = {
  isEditing: false,
  currentApp: null,
  currentSessionId: null,
  base64Icon: '',
  isDirty: false,
};
let currentAdminManagedUser: { username: string; isAdmin: boolean } | null = null;
// Whether the server is one node of several, the administrator's view of them, and the user's.
let clustered = false;
let clusterData: AdminCluster | null = null;
let myCluster: LaunchCluster | null = null;
// The node holding each home of the user whose homes an administrator is managing.
let managedHomes: Fields = {};
let currentAppForUpdateCheck: Fields | null = null;
let installedAppsPollingInterval: ReturnType<typeof setInterval> | null = null;
let prootPoll: ReturnType<typeof setInterval> | undefined;
/** A proot application by its remote and name. */
interface ProotPick {
  remote: string;
  name: string;
}
// The catalog open in the editor: its apps, and the remote whose apps the grid shows.
const prootEditor: { id: unknown; apps: ProotPick[]; remote: string; remoteApps: Fields[]; search: string; icons: Record<string, string> } = {
  id: null, apps: [], remote: '', remoteApps: [], search: '', icons: {},
};
// The profile open in the VPN editor: its published endpoints in order, the labels as edited, and the search.
const vpnEditor: { profile: Fields | null; published: string[]; endpoints: VpnEndpoint[]; added: number; search: string } = {
  profile: null, published: [], endpoints: [], added: 0, search: '',
};

// --- TEMPLATE EDITOR ---

/** A card of the template editor. */
interface TemplateSection {
  id: string;
  /** Font Awesome classes. */
  icon: string;
  label: string;
}

/** A variable of the template schema, as the editor shows it. */
interface TemplateSetting {
  name: string;
  category: unknown;
  section: string;
  group: string;
  /** `boolean`, `select`, `yaml`, or text. */
  type: string;
  /** The value the base image takes, as text; empty for none. */
  default: string;
  docker: boolean;
  label: string;
  description: string;
  /** A select's choices, the label of each by its value. */
  options?: Record<string, string>;
}

/** The editor's cards in the schema's order, each with its icon and translated label. */
let TEMPLATE_SECTIONS: TemplateSection[] = [];
/**
 * The template's session limits, each with the label the user and group forms give it. A limit
 * set takes the place of the user's in the template's sessions; a blank one is not set.
 */
const TEMPLATE_LIMITS: [string, string][] = [
  ['session_hours', 'options.users.sessionHours'],
  ['session_idle_minutes', 'options.users.sessionIdleMinutes'],
];
const templateLimitInput = (name: string): HTMLInputElement | null => findById(`template-limit-${name}`, 'input');
/** Values of the WebRTC block that switch a session to WebRTC once they differ from the default. */
const WEBRTC_TRIGGERS = ['SELKIES_STUN_HOST', 'SELKIES_TURN_HOST', 'SELKIES_TURN_REST_URI', 'SELKIES_WEBRTC_PUBLIC_IP', 'SELKIES_ENABLE_CLOUDFLARE_TURN'];

/**
 * The control of the template form that holds a variable.
 * @param name The variable.
 * @returns The control, or null before the form is built.
 */
function templateControl(name: string): Control | null {
  return controlById(`template-form-${name}`);
}

/**
 * What a control of the template form holds, as the template keeps it.
 * @param setting The variable.
 * @param el Its control.
 * @returns `true` or `false` for a switch, else the control's text.
 */
const templateValue = (setting: TemplateSetting, el: Control): string => (setting.type === 'boolean' ? (isTag(el, 'input') && el.checked ? 'true' : 'false') : el.value);

/**
 * Turn the server schema into editor definitions with translated labels.
 * @param schema The schema as the server sends it.
 * @returns The variables, in its order.
 */
function resolveTemplateSchema(schema: unknown): TemplateSetting[] {
  const { sections, settings } = fields(schema);
  TEMPLATE_SECTIONS = recordsOf(sections).map((section) => {
    const id = String(section.id);
    const icon = stringOr(section.icon) || '';
    return { id, icon: icon.includes(' ') ? icon : `fas ${icon || 'fa-sliders-h'}`, label: tOr(t, `options.appTemplates.sections.${id}`, id) };
  });
  return recordsOf(settings).map((setting) => {
    const name = String(setting.name);
    const base = `options.appTemplates.settings.${name}`;
    const def: TemplateSetting = {
      name,
      category: setting.category,
      section: String(setting.section || (TEMPLATE_SECTIONS[0]?.id ?? '')),
      group: String(setting.group || ''),
      type: String(setting.type),
      default: setting.default === undefined || setting.default === null ? '' : String(setting.default),
      docker: !!setting.docker,
      label: tOr(t, `${base}.label`, String(setting.label || name)),
      description: tOr(t, `${base}.description`, String(setting.description || '')),
    };
    if (setting.type === 'select') {
      def.options = {};
      for (const opt of recordsOf(setting.options)) {
        const value = String(opt.value ?? '');
        def.options[value] = opt.label_key
          ? tOr(t, `${base}.options.${String(opt.label_key)}`, String(opt.label || value))
          : String(opt.label ?? value);
      }
    }
    return def;
  });
}

/**
 * One row of a settings form: the label and description on the left, the
 * control on the right. A `switch` row is a checkbox; a `wide` row puts the
 * control under the text instead. `text` is what a filter box matches.
 * @param row The row.
 * @param row.id The control's id, which the label names.
 * @param row.label The label.
 * @param row.description What the setting does.
 * @param row.control The control's markup.
 * @param row.kind `switch`, `wide`, or none.
 * @param row.text What a filter box matches; the label and description where none.
 * @returns The row's markup.
 */
function fieldHtml({ id = '', label, description = '', control, kind = '', text = '' }: { id?: string; label: string; description?: string; control: string; kind?: string; text?: string }): string {
  const more = description ? `<button type="button" class="field-more" aria-expanded="false">${escapeHtml(t('options.appTemplates.showMore'))}</button>` : '';
  return `<div class="field${kind ? ` ${kind}` : ''}" data-text="${escapeHtml((text || `${label} ${description}`).toLowerCase())}">
    <div class="field-text">
      <label${id ? ` for="${id}"` : ''}>${escapeHtml(label)}</label>
      ${description ? `<p class="description">${escapeHtml(description)}${more}</p>` : ''}
    </div>
    <div class="field-control">${control}</div>
  </div>`;
}

/**
 * One row of the template form, filtered by its label, variable name, and description.
 * @param setting The variable.
 * @returns The row's markup.
 */
function templateFieldHtml(setting: TemplateSetting): string {
  const inputId = `template-form-${setting.name}`;
  const def = escapeHtml(setting.default);
  let control;
  switch (setting.type) {
    case 'boolean':
      control = `<input type="checkbox" id="${inputId}" data-name="${setting.name}" ${setting.default === 'true' ? 'checked' : ''}>`;
      break;
    case 'select':
      control = `<select id="${inputId}" data-name="${setting.name}">${Object.entries(setting.options || {}).map(([value, name]) =>
        `<option value="${escapeHtml(value)}" ${value === setting.default ? 'selected' : ''}>${escapeHtml(name)}</option>`).join('')}</select>`;
      break;
    case 'yaml':
      // An input drops line breaks, which carry YAML's structure; the parser drops the newline after the tag, hence one.
      control = `<textarea id="${inputId}" data-name="${setting.name}" class="code" rows="8" spellcheck="false" autocapitalize="off">\n${def}</textarea>`;
      break;
    default:
      control = `<input type="text" id="${inputId}" data-name="${setting.name}" value="${def}" placeholder="${def}">`;
  }
  return fieldHtml({
    id: inputId,
    label: setting.label,
    description: setting.description,
    control,
    kind: setting.type === 'boolean' ? 'switch' : setting.type === 'yaml' ? 'wide' : '',
    text: `${setting.label} ${setting.name} ${setting.description}`,
  });
}

/** A description is clamped to two lines; a click on the text or its "Show more" shows the whole of it, in any form. */
function bindFieldLists(): void {
  document.addEventListener('click', (event) => {
    const text = closestTo(event, '.field-text');
    if (!text || closestTo(event, 'label, .caption')) return;
    const field = text.closest('.field');
    const more = field?.querySelector('.field-more');
    if (!field || !more) return;
    const expanded = field.classList.toggle('expanded');
    more.textContent = t(expanded ? 'options.appTemplates.showLess' : 'options.appTemplates.showMore');
    more.setAttribute('aria-expanded', String(expanded));
  });
  window.addEventListener('resize', () => markClampedDescriptions());
}
bindFieldLists();

/**
 * Mark the rows whose description the two-line clamp cuts, so they offer
 * "Show more" at the end of the second line; a row in a closed card has no
 * height, so those wait for the card to open.
 * @param scope Where the rows are.
 */
function markClampedDescriptions(scope: ParentNode = document): void {
  scope.querySelectorAll('.field:not(.expanded) .field-text .description').forEach((description) => {
    if (!description.clientHeight) return;
    description.closest('.field')?.classList.toggle('clamped', description.scrollHeight > description.clientHeight + 1);
  });
}

/**
 * Build the form: a collapsible card per section of the schema, the WebRTC
 * block with its headings, and the UI preview inside the appearance card
 * whose toggles it reflects. The first card starts open.
 */
function buildTemplateForm(): void {
  const host = $('template-sections');
  host.innerHTML = '';
  const bySection = new Map(TEMPLATE_SECTIONS.map((section): [string, TemplateSetting[]] => [section.id, []]));
  APP_TEMPLATE_SETTINGS.forEach((setting) => {
    (bySection.get(setting.section) || bySection.get(TEMPLATE_SECTIONS[0].id))?.push(setting);
  });
  const grid = (settings: TemplateSetting[]): string => `<div class="field-list">${settings.map(templateFieldHtml).join('')}</div>`;
  const heading = (key: string, fallback: string): string => `<h5 class="field-group">${escapeHtml(tOr(t, key, fallback))}</h5>`;
  TEMPLATE_SECTIONS.forEach((section, index) => {
    const settings = bySection.get(section.id);
    if (!settings?.length) return;
    let body;
    if (section.id === 'webrtc') {
      const groups: { id: string; settings: TemplateSetting[] }[] = [];
      settings.forEach((setting) => {
        let group = groups.find((g) => g.id === setting.group);
        if (!group) groups.push(group = { id: setting.group, settings: [] });
        group.settings.push(setting);
      });
      body = `<p class="description">${escapeHtml(t('options.modals.webrtcDescription'))}</p>`
        + groups.map((g) => heading(`options.appTemplates.groups.${g.id}`, g.id) + grid(g.settings)).join('');
    } else if (section.id === 'container') {
      body = `<p class="description">${escapeHtml(t('options.modals.dockerDescription'))}</p>`
        + `<p id="template-docker-admin-only" class="description" hidden>${escapeHtml(t('options.appTemplates.dockerAdminOnly'))}</p>`
        + grid(settings);
    } else {
      body = grid(settings);
    }
    const details = document.createElement('details');
    details.className = `collapsible-section template-section${section.id === 'webrtc' ? ' template-webrtc' : ''}`;
    details.dataset.section = section.id;
    details.open = index === 0;
    details.innerHTML = `<summary><i class="${escapeHtml(section.icon)}"></i><h4>${escapeHtml(section.label)}</h4><span class="template-badge" hidden></span></summary><div>${body}</div>`;
    host.appendChild(details);
  });
  // The limits are the template's own, not variables of the schema: a card of their own, before the container's.
  const notSet = escapeHtml(t('options.groups.notSet'));
  const limits = document.createElement('details');
  limits.className = 'collapsible-section template-section';
  limits.dataset.section = 'limits';
  limits.innerHTML = `<summary><i class="fas fa-hourglass-half"></i><h4>${escapeHtml(t('options.appTemplates.sessionLimitsTitle'))}</h4><span class="template-badge" hidden></span></summary><div>`
    + `<p class="description">${escapeHtml(t('options.appTemplates.sessionLimitsHelp'))}</p>`
    + `<p id="template-limits-admin-only" class="description" hidden>${escapeHtml(t('options.appTemplates.dockerAdminOnly'))}</p>`
    + `<div class="field-list">${TEMPLATE_LIMITS.map(([name, label]) => fieldHtml({
      id: `template-limit-${name}`,
      label: t(label),
      control: `<input type="number" id="template-limit-${name}" step="any" placeholder="${notSet}">`,
      text: `${t(label)} ${name}`,
    })).join('')}</div></div>`;
  host.insertBefore(limits, host.querySelector('[data-section="container"]'));
  const appearance = host.querySelector('[data-section="appearance"] > div');
  const preview = findById('template-preview');
  if (appearance && preview) {
    appearance.prepend(preview);
    preview.hidden = false;
  }
  host.addEventListener('toggle', (event) => { if (isTag(event.target, 'details') && event.target.open) markClampedDescriptions(event.target); }, true);
  markClampedDescriptions(host);
  if (!isAdmin) {
    queryAll(host, '[data-section="container"] input, [data-section="container"] select, [data-section="limits"] input').forEach((el) => {
      if (isTag(el, 'input') || isTag(el, 'select')) el.disabled = true;
    });
    ['template-docker-admin-only', 'template-limits-admin-only'].forEach((id) => {
      const note = findById(id);
      if (note) note.hidden = false;
    });
  }
}

/**
 * Whether a field of the form holds something other than the schema's default.
 * @param setting The variable.
 * @returns False too where the form has no field for it.
 */
function templateFieldChanged(setting: TemplateSetting): boolean {
  const el = templateControl(setting.name);
  if (!el) return false;
  return templateValue(setting, el) !== setting.default;
}

/**
 * How the sessions of this template stream, as the base image decides it:
 * WebRTC once the mode says so or a trigger value is set, with dual mode
 * unless it is switched off.
 * @returns `websockets`, `webrtc`, or `webrtcDual`.
 */
function templateStreaming(): string {
  const mode = templateControl('SELKIES_MODE')?.value ?? '';
  const triggered = APP_TEMPLATE_SETTINGS.some((setting) => {
    if (!WEBRTC_TRIGGERS.includes(setting.name) || !templateFieldChanged(setting)) return false;
    const el = templateControl(setting.name);
    return setting.type === 'boolean' ? isTag(el, 'input') && el.checked : Boolean(el?.value);
  });
  if (mode === 'websockets' || (mode !== 'webrtc' && !triggered)) return 'websockets';
  const dual = templateControl('SELKIES_ENABLE_DUAL_MODE');
  return dual && dual.value === 'false' ? 'webrtc' : 'webrtcDual';
}

/**
 * Apply the filter box and the changed-only switch to the fields, and put on
 * each card the count of its changed values; the WebRTC card shows the
 * streaming its values amount to instead.
 */
function updateTemplateSections(): void {
  const term = $('template-filter', 'input').value.trim().toLowerCase();
  const changedOnly = $('template-changed-only', 'input').checked;
  const filtering = Boolean(term) || changedOnly;
  const changed = new Map<string, number>();
  const show = (field: HTMLElement, isChanged: boolean): void => {
    field.classList.toggle('changed', isChanged);
    field.hidden = Boolean(term && !(field.dataset.text ?? '').includes(term)) || (changedOnly && !isChanged);
  };
  APP_TEMPLATE_SETTINGS.forEach((setting) => {
    const field = templateControl(setting.name)?.closest('.field');
    if (!(field instanceof HTMLElement)) return;
    const isChanged = templateFieldChanged(setting);
    show(field, isChanged);
    if (isChanged) changed.set(setting.section, (changed.get(setting.section) || 0) + 1);
  });
  TEMPLATE_LIMITS.forEach(([name]) => {
    const el = templateLimitInput(name);
    const field = el?.closest('.field');
    if (!el || !(field instanceof HTMLElement)) return;
    const isChanged = el.value !== '';
    show(field, isChanged);
    if (isChanged) changed.set('limits', (changed.get('limits') || 0) + 1);
  });
  queryAll(document, '#template-sections .template-section', 'details').forEach((details) => {
    const { section } = details.dataset;
    const visible = details.querySelectorAll('.field:not([hidden])').length;
    details.hidden = filtering && !visible;
    if (filtering) details.open = visible > 0;
    details.querySelectorAll('.field-list').forEach((g) => {
      const head = g.previousElementSibling;
      if (head instanceof HTMLElement && head.classList.contains('field-group')) head.hidden = !g.querySelector('.field:not([hidden])');
    });
    const badge = query(details, '.template-badge');
    if (section === 'webrtc') {
      const streaming = templateStreaming();
      badge.textContent = t(`options.appTemplates.streaming.${streaming}`);
      badge.classList.toggle('on', streaming !== 'websockets');
      badge.hidden = false;
    } else {
      const count = (section && changed.get(section)) || 0;
      badge.textContent = t('options.appTemplates.changedCount', { count });
      badge.hidden = !count;
    }
  });
  markClampedDescriptions();
}

/** Reload the template list alone, all a template editor who is not an administrator may read. */
async function refreshTemplates(): Promise<void> {
  adminData.appTemplates = recordsOf(await secureFetch('/api/admin/apps/templates', { method: 'GET' }));
}

function updateTemplatePreview(): void {
  const text = (name: string): string => templateControl(name)?.value ?? '';
  const on = (name: string): boolean => {
    const el = templateControl(name);
    return isTag(el, 'input') && el.checked;
  };

  $('preview-page-title').textContent = text('TITLE') || 'Selkies';

  const showSidebar = on('SELKIES_UI_SHOW_SIDEBAR');
  const sidebarEl = $('preview-sidebar');
  // The real sidebar is 280px wide whatever the window is.
  sidebarEl.style.width = showSidebar ? '280px' : '0';
  sidebarEl.style.padding = showSidebar ? '1rem' : '0';
  sidebarEl.style.borderInlineEnd = showSidebar ? '1px solid var(--border-color)' : 'none';

  $('preview-title').textContent = text('SELKIES_UI_TITLE');
  const toggles = {
    'preview-logo': 'SELKIES_UI_SHOW_LOGO',
    'preview-core-buttons': 'SELKIES_UI_SHOW_CORE_BUTTONS',
    'preview-soft-buttons': 'SELKIES_UI_SIDEBAR_SHOW_SOFT_BUTTONS',
    'preview-video-settings': 'SELKIES_UI_SIDEBAR_SHOW_VIDEO_SETTINGS',
    'preview-screen-settings': 'SELKIES_UI_SIDEBAR_SHOW_SCREEN_SETTINGS',
    'preview-audio-settings': 'SELKIES_UI_SIDEBAR_SHOW_AUDIO_SETTINGS',
    'preview-stats': 'SELKIES_UI_SIDEBAR_SHOW_STATS',
    'preview-clipboard': 'SELKIES_UI_SIDEBAR_SHOW_CLIPBOARD',
    'preview-files': 'SELKIES_UI_SIDEBAR_SHOW_FILES',
    'preview-apps': 'SELKIES_UI_SIDEBAR_SHOW_APPS',
    'preview-sharing': 'SELKIES_UI_SIDEBAR_SHOW_SHARING',
    'preview-gamepads': 'SELKIES_UI_SIDEBAR_SHOW_GAMEPADS',
  };
  Object.entries(toggles).forEach(([id, name]) => {
    $(id).style.display = on(name) ? 'block' : 'none';
  });
  $('preview-keyboard-button').style.display = on('SELKIES_UI_SIDEBAR_SHOW_KEYBOARD_BUTTON') ? 'flex' : 'none';
}

async function saveTemplateProfile(): Promise<void> {
  const templateSelect = $('template-select', 'select');
  const isNew = templateSelect.value === 'new';
  const nameInput = $('template-name-input', 'input');
  const templateName = isNew ? nameInput.value.trim() : templateSelect.value;

  if (!templateName) {
    displayStatus(t('options.appTemplates.enterName'), true);
    return;
  }
  // The server replaces a template of the same name, which is not what making a new one asks for.
  if (isNew && adminData.appTemplates.some((template) => template.name === templateName)) {
    displayStatus(t('options.appTemplates.nameTaken', { name: templateName }), true);
    return;
  }

  const settingsBlob: Record<string, string> = {};
  APP_TEMPLATE_SETTINGS.forEach((setting) => {
    const el = templateControl(setting.name);
    if (!el) return;
    const value = templateValue(setting, el);
    if (value !== setting.default) settingsBlob[setting.name] = value;
  });

  const payload: Fields = { name: templateName, settings: settingsBlob };
  TEMPLATE_LIMITS.forEach(([name]) => {
    const value = Number.parseFloat(templateLimitInput(name)?.value ?? '');
    payload[name] = Number.isFinite(value) ? value : null;
  });

  try {
    await secureFetch('/api/admin/apps/templates', { method: 'POST', body: JSON.stringify(payload) });
    displayStatus(t('options.status.templateSaved', { name: templateName }), false);
    await (isAdmin ? refreshAppData() : refreshTemplates());
    populateTemplateDropdowns();
    templateSelect.value = templateName;
    nameInput.value = '';
    templateSelect.dispatchEvent(new Event('change'));
  } catch (error) {
    displayStatus(t('options.status.templateSaveFailed', { error: messageOf(error) }), true);
  }
}

async function deleteTemplateProfile(): Promise<void> {
  const templateSelect = $('template-select', 'select');
  const templateName = templateSelect.value;

  if (!templateName || templateName === 'new' || templateName === 'Default') {
    displayStatus(t('options.appTemplates.deleteDisabled'), true);
    return;
  }
  const remove = await confirmDialog(t, {
    title: t('options.appTemplates.deleteTitle'),
    message: t('options.appTemplates.confirmDelete', { templateName }),
    confirm: t('common.delete'),
    danger: true,
  });
  if (!remove) return;

  try {
    await secureFetch(`/api/admin/apps/templates/${encodeURIComponent(templateName)}`, { method: 'DELETE' });
    displayStatus(t('options.status.templateDeleted', { templateName }), false);
    await (isAdmin ? refreshAppData() : refreshTemplates());
    populateTemplateDropdowns();
    templateSelect.value = 'new';
    templateSelect.dispatchEvent(new Event('change'));
  } catch (error) {
    displayStatus(t('options.status.templateDeleteFailed', { error: messageOf(error) }), true);
  }
}

function loadTemplateIntoForm(templateName: string | null): void {
  const template = adminData.appTemplates.find((tpl) => tpl.name === templateName);
  const settings = template ? fields(template.settings) : {};

  APP_TEMPLATE_SETTINGS.forEach((settingDef) => {
    const el = templateControl(settingDef.name);
    if (!el) return;
    const value = settings[settingDef.name] ?? settingDef.default;
    if (settingDef.type === 'boolean') {
      if (isTag(el, 'input')) el.checked = value === 'true';
    } else {
      el.value = inputText(value);
    }
  });
  TEMPLATE_LIMITS.forEach(([name]) => {
    const el = templateLimitInput(name);
    const limit = template?.[name];
    if (el) el.value = typeof limit === 'number' ? String(limit) : '';
  });
  updateTemplatePreview();
  updateTemplateSections();
}

function populateTemplateDropdowns(): void {
  const templateSelect = $('template-select', 'select');
  const currentVal = templateSelect.value;

  templateSelect.innerHTML = `<option value="new">${t('options.appTemplates.createOption')}</option>`;
  adminData.appTemplates.forEach((template) => {
    const option = document.createElement('option');
    option.value = String(template.name);
    option.textContent = textOf(template.name);
    templateSelect.appendChild(option);
  });

  templateSelect.value = [...templateSelect.options].some((o) => o.value === currentVal) ? currentVal : 'new';
}

async function initializeAppTemplatesTab(): Promise<void> {
  if (appTemplateTabInitialized) return;

  if (APP_TEMPLATE_SETTINGS.length === 0) {
    try {
      APP_TEMPLATE_SETTINGS = resolveTemplateSchema(await fetchSchema());
    } catch (error) {
      displayStatus(t('options.status.appDataRefreshFailed', { error: messageOf(error) }), true);
      return;
    }
  }

  buildTemplateForm();
  updateTemplatePreview();
  updateTemplateSections();
  populateTemplateDropdowns();

  $('app-template-form').addEventListener('input', () => {
    updateTemplatePreview();
    updateTemplateSections();
  });
  const save = $('save-template-btn', 'button');
  save.addEventListener('click', () => holding(save, saveTemplateProfile));
  $('delete-template-btn').addEventListener('click', deleteTemplateProfile);

  const templateSelect = $('template-select', 'select');
  templateSelect.addEventListener('change', () => {
    const selectedValue = templateSelect.value;
    const isNew = selectedValue === 'new';
    const isDefault = selectedValue === 'Default';
    const deleteBtn = $('delete-template-btn');

    $('template-name-group').style.display = isNew ? 'flex' : 'none';

    if (!isNew) {
      loadTemplateIntoForm(selectedValue);
      deleteBtn.style.display = isDefault ? 'none' : 'inline-flex';
    } else {
      loadTemplateIntoForm(null);
      deleteBtn.style.display = 'none';
    }
  });

  appTemplateTabInitialized = true;
}

// --- APP LABORATORY ---

/**
 * Text as the server keeps it: its UTF-8, base64-encoded.
 * @param text The text.
 * @returns The base64.
 */
const encodeText = (text: string): string => arrayBufferToBase64(new TextEncoder().encode(text).buffer);

/**
 * Text kept base64-encoded, decoded.
 * @param value The encoded text, or nothing.
 * @param what What it is, for the console where it does not decode.
 * @returns The text, or empty where there is none or it does not decode.
 */
function decodeB64(value: unknown, what: string): string {
  if (!value) return '';
  try {
    const binary = atob(String(value));
    try {
      return new TextDecoder('utf-8', { fatal: true }).decode(Uint8Array.from(binary, (c) => c.charCodeAt(0)));
    } catch (e) {
      // Kept by an earlier version, a byte to a letter.
      return binary;
    }
  } catch (e) {
    console.error(`Failed to decode ${what}:`, e);
    return '';
  }
}

/**
 * Hold a control of a form, or let it go.
 * @param el An input, select, text area, or button; anything else is left as it is.
 * @param disabled Whether it is held.
 */
function setDisabled(el: Element, disabled: boolean): void {
  if (isTag(el, 'input') || isTag(el, 'select') || isTag(el, 'textarea') || isTag(el, 'button')) el.disabled = disabled;
}

function initializeAppLaboratoryTab(): void {
  if (appLaboratoryTabInitialized) return;

  const labAppSelect = $('lab-app-select', 'select');
  const baseAppSelect = $('lab-base-app-select', 'select');
  const appNameInput = $('lab-app-name', 'input');
  const iconUploadInput = $('lab-icon-upload', 'input');
  const iconPreview = $('lab-icon-preview', 'img');
  const autostartScriptTextarea = $('lab-autostart-script', 'textarea');
  const autostartWaylandScriptTextarea = $('lab-autostart-wayland-script', 'textarea');
  const usersInput = $('lab-app-users', 'input');
  const groupsInput = $('lab-app-groups', 'input');
  const launchWaylandCheckbox = $('lab-launch-wayland', 'input');
  const launchBtn = $('lab-launch-btn', 'button');
  const launchBtnText = $('lab-launch-btn-text');
  const spinner = $('lab-spinner');
  const sessionFrame = $('lab-session-frame', 'iframe');
  const mainPlaceholder = $('lab-main-placeholder');
  const updateBtn = $('lab-update-btn', 'button');

  function resetLabForm(): void {
    iconAsked();
    labState = { isEditing: false, currentApp: null, currentSessionId: null, base64Icon: '', isDirty: false };
    appNameInput.value = '';
    appNameInput.disabled = false;
    baseAppSelect.value = '';
    baseAppSelect.disabled = false;
    iconPreview.src = 'icons/icon128.png';
    autostartScriptTextarea.value = '';
    autostartWaylandScriptTextarea.value = '';
    usersInput.value = 'all';
    groupsInput.value = 'all';
    launchWaylandCheckbox.checked = true;
    $('lab-form', 'form').reset();
    labAppSelect.value = 'new';
    updateBtn.disabled = true;
  }

  const iconAsked = latest();
  // A save waits for the icon of the application in the form, not to take the one before it along.
  let iconShown = Promise.resolve();
  function showLabIcon(logo: unknown): Promise<void> {
    const isLast = iconAsked();
    iconShown = formatLogoSrc(stringOr(logo)).then((src) => {
      if (!isLast()) return;
      iconPreview.src = src;
      labState.base64Icon = src;
    });
    return iconShown;
  }

  async function loadLabData(app: Fields): Promise<void> {
    labState.isEditing = true;
    labState.currentApp = app;

    appNameInput.value = inputText(app.name);
    appNameInput.disabled = true;
    baseAppSelect.value = String(app.base_app_id);
    baseAppSelect.disabled = true;
    usersInput.value = listOf(app.users).join(',');
    groupsInput.value = listOf(app.groups).join(',');

    const provider = fields(app.provider_config);
    autostartScriptTextarea.value = decodeB64(provider.custom_autostart_script_b64, 'autostart script');
    autostartWaylandScriptTextarea.value = decodeB64(provider.custom_autostart_wayland_script_b64, 'wayland autostart script');

    labState.isDirty = false;
    updateBtn.disabled = true;
    await showLabIcon(app.logo);
  }

  function showChosenApp(): void {
    const appId = labAppSelect.value;
    if (appId === 'new') {
      resetLabForm();
    } else {
      const app = adminData.installedApps.find((a) => a.id === appId);
      if (app) void loadLabData(app);
    }
  }

  // Edit on the Installed Apps page chooses an application here even while a save holds the list.
  let chosenInSave = false;
  labAppSelect.addEventListener('change', () => {
    if (labAppSelect.disabled) chosenInSave = true;
    else showChosenApp();
  });
  function releaseChoice(): void {
    labAppSelect.disabled = false;
    if (!chosenInSave) return;
    chosenInSave = false;
    showChosenApp();
  }

  baseAppSelect.addEventListener('change', async () => {
    if (baseAppSelect.disabled) return;

    const selectedBaseAppId = baseAppSelect.value;
    const baseApp = selectedBaseAppId ? adminData.installedApps.find((app) => app.id === selectedBaseAppId) : null;
    const provider = fields(baseApp?.provider_config);
    autostartScriptTextarea.value = decodeB64(provider.custom_autostart_script_b64, 'base app autostart script');
    autostartWaylandScriptTextarea.value = decodeB64(provider.custom_autostart_wayland_script_b64, 'base app wayland autostart script');
    if (baseApp) {
      await showLabIcon(baseApp.logo);
    } else {
      iconAsked();
      iconPreview.src = 'icons/icon128.png';
      labState.base64Icon = '';
    }
  });

  function setLabDirty(): void {
    if (labState.isEditing) {
      labState.isDirty = true;
      updateBtn.disabled = false;
    }
  }

  autostartScriptTextarea.addEventListener('input', setLabDirty);
  autostartWaylandScriptTextarea.addEventListener('input', setLabDirty);
  usersInput.addEventListener('input', setLabDirty);
  groupsInput.addEventListener('input', setLabDirty);

  iconUploadInput.addEventListener('change', async () => {
    const picked = await readIconFile(iconUploadInput.files?.[0]);
    iconUploadInput.value = '';
    if (!picked) return;
    iconAsked();
    labState.base64Icon = picked;
    iconPreview.src = picked;
    setLabDirty();
  });

  async function handleLabUpdate(): Promise<boolean> {
    const app = labState.currentApp;
    if (!labState.isEditing || !app || !labState.isDirty) return false;

    updateBtn.disabled = true;
    // Another application would take the form, and what was changed in it, away.
    labAppSelect.disabled = true;

    try {
      await iconShown;
      const providerConfig: Fields = { ...fields(app.provider_config) };
      const payload: Fields = { ...app, provider_config: providerConfig };
      if (labState.base64Icon.startsWith('data:image')) {
        payload.logo = labState.base64Icon.split(',')[1];
      } else {
        delete payload.logo;
      }
      payload.users = usersInput.value.split(',').map((s) => s.trim()).filter(Boolean);
      payload.groups = groupsInput.value.split(',').map((s) => s.trim()).filter(Boolean);
      providerConfig.custom_autostart_script_b64 = encodeText(autostartScriptTextarea.value);
      providerConfig.custom_autostart_wayland_script_b64 = encodeText(autostartWaylandScriptTextarea.value);

      const updatedApp = fields(await secureFetch(`/api/admin/apps/installed/${String(app.id)}`, {
        method: 'PUT',
        body: JSON.stringify(payload),
      }));

      const appIndex = adminData.installedApps.findIndex((a) => a.id === updatedApp.id);
      if (appIndex > -1) adminData.installedApps[appIndex] = updatedApp;
      // Another application may have been put into the form since; it is not the one that was saved.
      if (labState.currentApp?.id === app.id) {
        labState.currentApp = updatedApp;
        labState.isDirty = false;
        await showLabIcon(updatedApp.logo);
      }
      displayStatus(t('options.status.appSaved', { name: updatedApp.name, action: t('options.status.appSaveActions.updated') }));
      return true;
    } catch (error) {
      displayStatus(t('options.status.appSaveFailed', { error: messageOf(error) }), true);
      return false;
    } finally {
      updateBtn.disabled = !labState.isDirty;
      releaseChoice();
    }
  }

  async function handleLabLaunch(): Promise<void> {
    if (labState.currentSessionId) {
      try {
        if (labState.isDirty) {
          const success = await handleLabUpdate();
          if (!success && !await confirmDialog(t, {
            title: t('options.appLaboratory.unsavedTitle'),
            message: t('options.appLaboratory.unsavedClose'),
            confirm: t('common.close'),
            danger: true,
          })) return;
        }
        displayStatus(t('options.status.closingSession'));
        if (info.shell === 'web') await bridge.closeSession(labState.currentSessionId);
        else await secureFetch(`/api/admin/sessions/${labState.currentSessionId}`, { method: 'DELETE' });
        labState.currentSessionId = null;
        sessionFrame.src = 'about:blank';
        sessionFrame.style.display = 'none';
        mainPlaceholder.style.display = 'block';
        launchBtnText.textContent = t('options.appLaboratory.launchButton');
        spinner.style.display = 'none';
        launchBtn.disabled = false;
        displayStatus(t('options.status.sessionClosed'));
        await refreshAppData();
        if (labState.currentApp) {
          const appName = labState.currentApp.name;
          await openTab('InstalledApps');
          const searchInput = $('installedApps-search', 'input');
          searchInput.value = inputText(appName);
          searchInput.dataset.transient = 'true';
          searchInput.dispatchEvent(new Event('input'));
        }
        resetLabForm();
      } catch (error) {
        displayStatus(t('options.status.sessionCloseFailed', { error: messageOf(error) }), true);
      }
      return;
    }

    const isCreatingNew = labAppSelect.value === 'new';
    if (!baseAppSelect.value || !appNameInput.value.trim()) {
      displayStatus(t('options.appLaboratory.formInvalid'), true);
      return;
    }

    launchBtn.disabled = true;
    spinner.style.display = 'inline-block';
    launchBtnText.textContent = t('options.appLaboratory.savingAndLaunching');
    // A web sign-in's session is served on an origin of its own, so there it gets a tab instead of a frame in this page.
    if (info.shell === 'web') void bridge.reserveTab();

    try {
      if (outOfReach) throw new Error('noSessionOrigin');
      let appToLaunch: Fields;

      if (isCreatingNew) {
        labAppSelect.disabled = true;
        await iconShown;
        const payload = {
          name: appNameInput.value,
          base_app_id: baseAppSelect.value,
          logo: labState.base64Icon.startsWith('data:image') ? labState.base64Icon.split(',')[1] : labState.base64Icon,
          custom_autostart_script_b64: encodeText(autostartScriptTextarea.value),
          custom_autostart_wayland_script_b64: encodeText(autostartWaylandScriptTextarea.value),
          users: usersInput.value.split(',').map((s) => s.trim()).filter(Boolean),
          groups: groupsInput.value.split(',').map((s) => s.trim()).filter(Boolean),
        };
        appToLaunch = fields(await secureFetch('/api/admin/apps/meta', { method: 'POST', body: JSON.stringify(payload) }));
        displayStatus(t('options.status.appCreated', { name: appToLaunch.name }));
        populateLabDropdowns();
        // The new application is the one whose session opens, whatever was chosen meanwhile.
        chosenInSave = false;
        labAppSelect.disabled = false;
        labAppSelect.value = String(appToLaunch.id);
        labAppSelect.dispatchEvent(new Event('change'));
      } else {
        appToLaunch = fields(labState.currentApp);
        if (labState.isDirty) {
          // A save that failed has said why.
          if (!await handleLabUpdate()) {
            launchBtnText.textContent = t('options.appLaboratory.launchButton');
            return;
          }
        }
      }

      const launchPayload = {
        application_id: appToLaunch.id,
        wayland_mode: launchWaylandCheckbox.checked,
        timezone: browserTimezone(),
      };
      const launchResponse = fields(await secureFetch('/api/admin/launch/meta_customize', { method: 'POST', body: JSON.stringify(launchPayload) }, { timeout: 0 }));
      const sessionUrl = stringOr(launchResponse.session_url);
      if (sessionUrl === undefined) throw new Error('The server answered the launch without a session URL.');

      const sessionUrlBase = `https://${String(config.serverIp)}:${String(config.sessionPort)}`;
      const frameUrl = `${sessionUrlBase}${sessionUrl}&embedded=true`;

      const sessionId = sessionUrl.substring(1).split('/?')[0];
      labState.currentSessionId = sessionId;
      if (info.shell === 'web' || launchResponse.own_origin === true) {
        await bridge.openSession({ ...launchResponse, session_id: sessionId });
      } else {
        sessionFrame.src = frameUrl;
        sessionFrame.style.display = 'block';
        mainPlaceholder.style.display = 'none';
      }

      launchBtnText.textContent = t('options.appLaboratory.closeButton');
    } catch (error) {
      if (info.shell === 'web') void bridge.reserveTab(false);
      const message = messageOf(error);
      const reason = message === 'noSessionOrigin' ? t('popup.status.noSessionOrigin') : message;
      displayStatus(t('options.status.launchFailed', { error: reason }), true);
      launchBtnText.textContent = t('options.appLaboratory.launchButton');
    } finally {
      spinner.style.display = 'none';
      launchBtn.disabled = false;
      releaseChoice();
    }
  }

  launchBtn.addEventListener('click', handleLabLaunch);
  updateBtn.addEventListener('click', handleLabUpdate);

  populateLabDropdowns();
  resetLabForm();
  appLaboratoryTabInitialized = true;
}

function populateLabDropdowns(): void {
  const labAppSelect = findById('lab-app-select', 'select');
  const baseAppSelect = $('lab-base-app-select', 'select');

  if (!labAppSelect) return;

  const currentLabApp = labAppSelect.value;
  labAppSelect.innerHTML = `<option value="new">${t('options.appLaboratory.createNew')}</option>`;
  adminData.installedApps.filter((app) => app.is_meta_app && !app.baked).forEach((app) => {
    labAppSelect.add(new Option(textOf(app.name), String(app.id)));
  });
  if ([...labAppSelect.options].some((o) => o.value === currentLabApp)) {
    labAppSelect.value = currentLabApp;
  } else {
    labAppSelect.value = 'new';
    if (labState.isEditing) labAppSelect.dispatchEvent(new Event('change'));
  }

  const currentBaseApp = baseAppSelect.value;
  baseAppSelect.innerHTML = `<option value="">${t('options.appLaboratory.selectBase')}</option>`;
  adminData.installedApps.filter((app) => !app.is_meta_app || app.baked).forEach((app) => {
    baseAppSelect.add(new Option(textOf(app.name), String(app.id)));
  });
  if ([...baseAppSelect.options].some((o) => o.value === currentBaseApp)) {
    baseAppSelect.value = currentBaseApp;
  }
}

// --- APP LABORATORY (WEB APP) ---

const LAB_POLL_MS = 15000;

/** Whether a section is the one shown: what it waits for may come after the user has left it. */
const showing = (tab: string): boolean => $(tab).classList.contains('active');

/**
 * An element of the web app's laboratory.
 * @param name Its id without the `wlab-` prefix.
 * @param tag Its tag, lowercase, where the caller needs more than any element has.
 * @returns The element.
 */
function wlab(name: string): HTMLElement;
function wlab<K extends keyof HTMLElementTagNameMap>(name: string, tag: K): HTMLElementTagNameMap[K];
function wlab<K extends keyof HTMLElementTagNameMap>(name: string, tag?: K): HTMLElement {
  return tag === undefined ? $(`wlab-${name}`) : $(`wlab-${name}`, tag);
}

// The administrator's open customization session as the server reports it, the meta-app in the form, and its icon.
let labSession: Fields | null = null;
let labApp: Fields | null = null;
let labIcon = '';
const labIconAsked = latest();
// A save waits for the icon of the application in the form, not to take the one before it along.
let labIconShown = Promise.resolve();
let labPoll: ReturnType<typeof setInterval> | undefined;
// Whether the form is on its way to the server, alone or with the launch of its session.
let labBusy = false;
// The application that Edit on the Installed Apps page chose meanwhile.
let labNext: unknown;

function labGpus(): ClusterGpu[] {
  const base = adminData.installedApps.find((app) => app.id === (labApp ? labApp.base_app_id : wlab('base-app-select', 'select').value));
  const config = fields(base?.provider_config);
  return adminData.gpus.filter((gpu) => (gpu.driver === 'nvidia' ? config.nvidia_support : config.dri3_support));
}

function renderLabGpus(): void {
  const gpus = labGpus();
  const select = wlab('gpu', 'select');
  const current = select.value;
  select.innerHTML = `<option value="">${escapeHtml(t('popup.launchView.noGpu'))}</option>`
    + gpus.map((gpu) => `<option value="${escapeHtml(gpu.device)}">${escapeHtml(gpuLabel(gpu))}</option>`).join('');
  if (gpus.some((gpu) => gpu.device === current)) select.value = current;
  wlab('gpu-group').style.display = gpus.length ? '' : 'none';
}

/**
 * Show an application's icon in the form, which saves it with the application.
 * @param logo The icon as the server lists it; none for the page's own.
 */
function showLabFormIcon(logo: unknown): Promise<void> {
  const isLast = labIconAsked();
  labIconShown = (logo === undefined ? Promise.resolve('') : formatLogoSrc(stringOr(logo))).then((src) => {
    if (!isLast()) return;
    labIcon = src;
    wlab('icon-preview', 'img').src = src || 'icons/icon128.png';
  });
  return labIconShown;
}

/**
 * Put a meta-app into the form to edit, or clear the form for a new one.
 * @param app The meta-app, or none for a new one.
 */
async function loadLabApp(app: Fields | null | undefined): Promise<void> {
  labApp = app || null;
  const config = fields(app?.provider_config);
  wlab('app-select', 'select').value = app ? String(app.id) : 'new';
  wlab('base-app-select', 'select').value = app ? String(app.base_app_id || '') : '';
  wlab('app-name', 'input').value = app ? inputText(app.name) : '';
  wlab('app-users', 'input').value = app ? listOf(app.users).join(',') : 'all';
  wlab('app-groups', 'input').value = app ? listOf(app.groups).join(',') : 'all';
  wlab('autostart-script', 'textarea').value = decodeB64(config.custom_autostart_script_b64, 'autostart script');
  wlab('autostart-wayland-script', 'textarea').value = decodeB64(config.custom_autostart_wayland_script_b64, 'wayland autostart script');
  renderLabGpus();
  renderLabState();
  await showLabFormIcon(app ? app.logo ?? '' : undefined);
}

/** Give the form back after a save or a launch, to the application chosen meanwhile if there is one. */
async function releaseLab(): Promise<void> {
  labBusy = false;
  const next = adminData.installedApps.find((app) => app.id === labNext);
  labNext = undefined;
  if (next && !labSession) await loadLabApp(next);
  else renderLabState();
}

function populateWebLab(): void {
  // A baked application is a base here, never one to customize: its image is the Bakery's.
  const metas = adminData.installedApps.filter((app) => app.is_meta_app && !app.baked);
  // A home template is built on an application as installed, or on one the Bakery baked.
  const bases = adminData.installedApps.filter((app) => !app.is_meta_app || app.baked);
  const names = new Map(adminData.installedApps.map((app) => [app.id, app.name]));
  const appSelect = wlab('app-select', 'select');
  const baseSelect = wlab('base-app-select', 'select');
  appSelect.innerHTML = `<option value="new">${escapeHtml(t('options.appLaboratory.createNew'))}</option>`
    + metas.map((app) => `<option value="${escapeHtml(app.id)}">${escapeHtml(app.name)}</option>`).join('');
  appSelect.value = labApp && metas.some((app) => app.id === labApp?.id) ? String(labApp.id) : 'new';
  const base = baseSelect.value;
  baseSelect.innerHTML = `<option value="">${escapeHtml(t('options.appLaboratory.selectBase'))}</option>`
    + bases.map((app) => `<option value="${escapeHtml(app.id)}">${escapeHtml(app.name)}</option>`).join('');
  baseSelect.value = labApp ? String(labApp.base_app_id || '') : base;
  query(document, '#wlab-apps-table tbody').innerHTML = metas.length ? metas.map((app) => `
            <tr>
                <td><bdi>${escapeHtml(app.name)}</bdi></td>
                <td>${escapeHtml(names.get(app.base_app_id) || t('common.na'))}</td>
                <td class="actions-cell"><button type="button" class="warning" data-appid="${escapeHtml(app.id)}">${t('common.edit')}</button></td>
            </tr>`).join('')
    : `<tr class="empty-row"><td colspan="3" style="text-align:center; padding: 2rem;">${t('options.appLaboratory.listNone')}</td></tr>`;
}

/** Show the open session, and hold the form while there is one: it describes the app being customized. */
function renderLabState(): void {
  const open = Boolean(labSession) || labClosing;
  wlab('open-panel').style.display = open ? 'block' : 'none';
  if (open && labSession) {
    wlab('open-name').textContent = textOf(labSession.app_name);
    wlab('open-started').textContent = [t('options.appLaboratory.openStarted', { when: timeAgo(Number(labSession.created_at), t) }), labSession.node].filter(Boolean).join(' · ');
    void formatLogoSrc(stringOr(labSession.app_logo)).then((src) => { wlab('open-logo', 'img').src = src; });
  }
  wlab('form').querySelectorAll('input, select, textarea, button').forEach((control) => setDisabled(control, open || labBusy));
  wlab('icon-upload').closest('div')?.querySelector('label')?.classList.toggle('disabled', open || labBusy);
  if (!open && !labBusy) {
    wlab('app-name', 'input').disabled = Boolean(labApp);
    wlab('base-app-select', 'select').disabled = Boolean(labApp);
  }
  wlab('busy-note').textContent = open ? t('options.appLaboratory.busy', { name: labSession?.app_name }) : '';
  wlab('busy-note').style.display = open ? 'block' : 'none';
  queryAll(document, '#wlab-apps-table button', 'button').forEach((button) => { button.disabled = open || labBusy; });
}

/** Ask the server for the open customization session, which only it keeps track of. */
async function refreshLab(): Promise<void> {
  try {
    const { session } = fields(await secureFetch('/api/admin/lab', { method: 'GET' }));
    const next = isRecord(session) ? session : null;
    const changed = next?.session_id !== labSession?.session_id;
    labSession = next;
    if (changed && next) {
      const app = adminData.installedApps.find((a) => a.id === next.app_id);
      if (app) await loadLabApp(app);
    }
  } catch (error) {
    console.warn('Could not read the App Laboratory session:', error);
  }
  renderLabState();
}

/**
 * Save the form as a meta-app: a new one, or the one being edited.
 * @returns The saved application.
 */
async function saveLabApp(): Promise<Fields> {
  await labIconShown;
  const users = splitList(wlab('app-users', 'input').value);
  const groups = splitList(wlab('app-groups', 'input').value);
  const scripts = {
    custom_autostart_script_b64: encodeText(wlab('autostart-script', 'textarea').value),
    custom_autostart_wayland_script_b64: encodeText(wlab('autostart-wayland-script', 'textarea').value),
  };
  let saved;
  if (labApp) {
    const payload: Fields = { ...labApp, users, groups, provider_config: { ...fields(labApp.provider_config), ...scripts } };
    if (labIcon.startsWith('data:image')) payload.logo = labIcon.split(',')[1];
    else delete payload.logo;
    saved = fields(await secureFetch(`/api/admin/apps/installed/${String(labApp.id)}`, { method: 'PUT', body: JSON.stringify(payload) }));
  } else {
    if (!wlab('base-app-select', 'select').value || !wlab('app-name', 'input').value.trim()) throw new Error(t('options.appLaboratory.formInvalid'));
    saved = fields(await secureFetch('/api/admin/apps/meta', {
      method: 'POST',
      body: JSON.stringify({
        name: wlab('app-name', 'input').value.trim(),
        base_app_id: wlab('base-app-select', 'select').value,
        logo: labIcon.startsWith('data:image') ? labIcon.split(',')[1] : labIcon,
        users,
        groups,
        ...scripts,
      }),
    }));
  }
  labApp = saved;
  await refreshAppData();
  await loadLabApp(adminData.installedApps.find((app) => app.id === saved.id) || saved);
  return saved;
}

/** Save the meta-app and open its customization session, in a tab that shows the launch's progress. */
async function launchLab(): Promise<void> {
  if (labBusy) return;
  labBusy = true;
  const id = randomUuid();
  const name = wlab('app-name', 'input').value.trim();
  try {
    await request('reserveTab', { reserve: true, launch: { id, app: name, logo: labApp?.logo || '', room: false } });
  } catch (error) {
    await releaseLab();
    const message = messageOf(error);
    const reasons: Record<string, string | undefined> = { noSessionOrigin: t('popup.status.noSessionOrigin'), popupBlocked: t('web.home.popupBlocked') };
    displayStatus(String((message === undefined ? undefined : reasons[message]) || message), true);
    return;
  }
  // The launching page asks for news when it loads, which may be after a failure.
  const channel = new BroadcastChannel(`sealskin-launch-${id}`);
  let news: Fields | null = null;
  const tell = (message: Fields): void => {
    news = message;
    channel.postMessage(message);
  };
  channel.onmessage = (event: MessageEvent<unknown>) => { if (isRecord(event.data) && event.data.hello && news) channel.postMessage(news); };
  wlab('spinner').style.display = 'inline-block';
  renderLabState();
  try {
    const app = await saveLabApp();
    tell({ posted: true });
    const data = fields(await postLaunch('/api/admin/launch/meta_customize', {
      launch_id: id,
      application_id: app.id,
      language: wlab('language', 'select').value,
      timezone: browserTimezone(),
      selected_gpu: wlab('gpu', 'select').value || null,
      wayland_mode: wlab('launch-wayland', 'input').checked,
    }));
    await request('openSession', { sessionId: data.session_id, sessionUrl: data.session_url, launchId: id });
    channel.close();
  } catch (error) {
    tell({ error: messageOf(error) });
    setTimeout(() => channel.close(), 120000);
    displayStatus(t('options.status.launchFailed', { error: messageOf(error) }), true);
  }
  wlab('spinner').style.display = 'none';
  await refreshLab();
  await releaseLab();
}

// Whether the open session is being closed, so the panel keeps showing that through refreshes.
let labClosing = false;

/**
 * Show what closing the session is doing: a stage, the saved template, or a failure to retry.
 * @param text What to say.
 * @param failed Whether it is a failure, which the retry button follows.
 */
function showLabClosing(text: string, failed = false): void {
  wlab('open-actions').style.display = labClosing || failed ? 'none' : '';
  wlab('closing').style.display = labClosing || failed ? '' : 'none';
  wlab('closing-spinner').style.display = labClosing && !failed ? '' : 'none';
  wlab('closing-status').textContent = text;
  wlab('closing-status').classList.toggle('error', failed);
  wlab('close-retry').style.display = failed ? '' : 'none';
}

/**
 * Close the customization session and keep its home directory as the
 * template, following the server's progress alongside the request.
 */
async function closeLab(): Promise<void> {
  if (labClosing) return;
  labClosing = true;
  wlab('close-btn', 'button').disabled = true;
  const progressId = randomUuid();
  const stages: Record<string, string | undefined> = { stopping: 'options.appLaboratory.closingStopping', saving: 'options.appLaboratory.closingSaving' };
  showLabClosing(t('options.appLaboratory.closingStopping'));
  let failure: string | null = null;
  const poll = setInterval(async () => {
    try {
      const progress = fields(await secureFetch(`/api/launch/progress/${progressId}`, { method: 'GET' }));
      const stage = stages[String(progress.stage)];
      if (progress.stage === 'failed') failure = String(progress.error || t('options.appLaboratory.closingFailed'));
      else if (stage) showLabClosing(t(stage));
    } catch (e) { /* not known to the server yet */ }
  }, 500);
  let kept: Fields = {};
  try {
    kept = fields(await secureFetch(`/api/admin/lab?progress_id=${progressId}`, { method: 'DELETE' }));
  } catch (error) {
    failure = messageOf(error) ?? null;
  }
  clearInterval(poll);
  labClosing = false;
  wlab('close-btn', 'button').disabled = false;
  if (failure) {
    showLabClosing(failure, true);
    return;
  }
  const saved = t('options.appLaboratory.closingSaved', { files: kept.files || 0, size: formatBytes(Number(kept.bytes || 0), t) });
  showLabClosing(saved);
  displayStatus(saved);
  await refreshLab();
  await refreshAppData();
  showLabClosing('');
}

async function openWebLab(): Promise<void> {
  const language = wlab('language', 'select');
  if (!language.options.length) {
    language.innerHTML = Object.entries(supportedLangs)
      .map(([name, value]) => `<option value="${escapeHtml(value)}">${escapeHtml(name)}</option>`).join('');
    language.value = defaultLanguage(currentLocale());
  }
  if (adminData.installedApps.length === 0) await refreshAppData();
  populateWebLab();
  renderLabGpus();
  await refreshLab();
  if (!showing('WebLaboratory')) return;
  clearInterval(labPoll);
  labPoll = setInterval(() => { if (!document.hidden && !labBusy) void refreshLab(); }, LAB_POLL_MS);
}

function bindWebLabEvents(): void {
  const appSelect = wlab('app-select', 'select');
  const baseSelect = wlab('base-app-select', 'select');
  const iconUpload = wlab('icon-upload', 'input');
  appSelect.addEventListener('change', () => loadLabApp(adminData.installedApps.find((app) => app.id === appSelect.value)));
  baseSelect.addEventListener('change', async () => {
    const base = adminData.installedApps.find((app) => app.id === baseSelect.value);
    const config = fields(base?.provider_config);
    wlab('autostart-script', 'textarea').value = decodeB64(config.custom_autostart_script_b64, 'base app autostart script');
    wlab('autostart-wayland-script', 'textarea').value = decodeB64(config.custom_autostart_wayland_script_b64, 'base app wayland autostart script');
    renderLabGpus();
    await showLabFormIcon(base ? base.logo ?? '' : undefined);
  });
  iconUpload.addEventListener('change', async () => {
    const picked = await readIconFile(iconUpload.files?.[0]);
    iconUpload.value = '';
    if (!picked) return;
    labIconAsked();
    labIcon = picked;
    wlab('icon-preview', 'img').src = picked;
  });
  wlab('update-btn').addEventListener('click', async () => {
    if (labBusy) return;
    labBusy = true;
    renderLabState();
    try {
      const saved = await saveLabApp();
      displayStatus(t('options.status.appSaved', { name: saved.name, action: t('options.status.appSaveActions.updated') }));
    } catch (error) {
      displayStatus(t('options.status.appSaveFailed', { error: messageOf(error) }), true);
    }
    await releaseLab();
  });
  wlab('launch-btn').addEventListener('click', launchLab);
  wlab('reopen-btn').addEventListener('click', async () => {
    try {
      await bridge.focusSession(labSession);
    } catch (error) {
      const message = messageOf(error);
      const reasons: Record<string, string | undefined> = { noSessionOrigin: t('popup.status.noSessionOrigin'), oldSessionOrigin: t('popup.status.oldSessionOrigin') };
      displayStatus(String((message === undefined ? undefined : reasons[message]) ?? message), true);
    }
  });
  wlab('close-btn').addEventListener('click', async () => {
    const close = await confirmDialog(t, {
      title: t('options.appLaboratory.closeTitle'),
      message: t('options.appLaboratory.confirmClose', { name: labSession?.app_name }),
      confirm: t('options.appLaboratory.closeAndSave'),
    });
    if (close) void closeLab();
  });
  wlab('close-retry').addEventListener('click', closeLab);
  query(document, '#wlab-apps-table tbody').addEventListener('click', (e) => {
    const button = closestTo(e, 'button[data-appid]');
    if (!button) return;
    void loadLabApp(adminData.installedApps.find((app) => app.id === button.dataset.appid));
    wlab('form').scrollIntoView({ block: 'start' });
  });
}

// --- CLUSTER ---

/** A node a home directory may move to: one of the administrator's overview, or of the user's cluster. */
interface PickableNode {
  id: unknown;
  name?: unknown;
  pool?: unknown;
  alive?: unknown;
}

/** A node of the cluster as the administrator's overview lists it, read field by field but for what the page reckons with. */
type AdminNode = Fields & { id: string; pool: string; gpus: unknown[]; roles: unknown[] };

/** How the cluster signs people in: the ways switched on, the addresses to register, and the proxies trusted. */
type SignInState = Fields & { enabled: Fields; urls: Fields };

/** The administrator's overview of the cluster (`/api/admin/cluster`). */
interface AdminCluster {
  nodes: AdminNode[];
  pools: Record<string, Fields>;
  store: Fields;
  /** Each shared setting's value, a secret's empty. */
  settings: Fields;
  /** The settings written for the cluster rather than taken from each node's environment. */
  written_settings: string[];
  secret_set: Fields;
  public_url: unknown;
  kubernetes: unknown;
  session_domain: unknown;
  session_host: unknown;
  session_isolation: unknown;
  signin: SignInState | null;
}

/**
 * The administrator's overview of the cluster, field by field.
 * @param value The answer.
 * @returns The overview.
 */
function adminClusterOf(value: unknown): AdminCluster {
  const data = fields(value);
  const { signin } = data;
  return {
    nodes: recordsOf(data.nodes).map((node) => ({ ...node, id: String(node.id), pool: String(node.pool), gpus: listOf(node.gpus), roles: listOf(node.roles) })),
    pools: Object.fromEntries(Object.entries(fields(data.pools)).map(([name, pool]) => [name, fields(pool)])),
    store: fields(data.store),
    settings: fields(data.settings),
    written_settings: listOf(data.written_settings).map(String),
    secret_set: fields(data.secret_set),
    public_url: data.public_url,
    kubernetes: data.kubernetes,
    session_domain: data.session_domain,
    session_host: data.session_host,
    session_isolation: data.session_isolation,
    signin: isRecord(signin) ? { ...signin, enabled: fields(signin.enabled), urls: fields(signin.urls) } : null,
  };
}

/**
 * The cluster as last read, which every view of it draws.
 * @returns The overview.
 * @throws Error Before it has been read.
 */
function theCluster(): AdminCluster {
  if (!clusterData) throw new Error('The cluster has not been read.');
  return clusterData;
}

const nodeLabel = (node: PickableNode): string => String(node.name || node.id);

/**
 * Ask which node to move a home directory to.
 * @param title The dialog's title.
 * @param nodes Nodes to offer, as the cluster endpoints list them.
 * @returns The chosen node's id; never settles when the dialog is closed.
 */
function pickNode(title: string, nodes: PickableNode[]): Promise<string> {
  const modal = $('node-pick-modal');
  const select = $('node-pick-select', 'select');
  $('node-pick-title').textContent = title;
  select.innerHTML = nodes.map((node) => {
    const offline = node.alive === false ? ` (${t('options.cluster.offline')})` : '';
    return `<option value="${escapeHtml(node.id)}">${escapeHtml(`${nodeLabel(node)} · ${String(node.pool)}${offline}`)}</option>`;
  }).join('');
  modal.style.display = 'block';
  return new Promise((resolve) => {
    $('node-pick-form', 'form').onsubmit = (event) => {
      event.preventDefault();
      modal.style.display = 'none';
      resolve(select.value);
    };
  });
}

/**
 * Move a home directory to a node the user picks.
 * @param url The move endpoint of the home.
 * @param homeName The home directory.
 * @param nodes Nodes to offer.
 * @param reload Called once the move ends, either way.
 */
async function moveHome(url: string, homeName: string, nodes: PickableNode[], reload: () => Promise<void>): Promise<void> {
  if (!nodes.length) {
    displayStatus(t('options.home.noOtherNode'), true);
    return;
  }
  const node = await pickNode(t('options.home.moveTitle', { homeName }), nodes);
  try {
    displayStatus(t('options.status.homedirMoving', { homeName }));
    await secureFetch(url, { method: 'POST', body: JSON.stringify({ node }) }, { timeout: 0 });
    displayStatus(t('options.status.homedirMoved', { homeName }));
  } catch (error) {
    displayStatus(t('options.status.homedirMoveFailed', { error: messageOf(error) }), true);
  }
  await reload();
}

function renderClusterNodes(): void {
  const data = theCluster();
  const tbody = query(document, '#cluster-nodes-table tbody');
  const pools = Object.keys(data.pools).sort(byCodeUnits);
  const list = data.nodes.map((node) => {
    const id = escapeHtml(node.id);
    let state = node.alive ? t('options.cluster.online') : t('options.cluster.offline');
    if (!node.approved) state = node.pending ? t('options.cluster.waiting') : t('options.cluster.suspended');
    const notes: unknown[] = [];
    if (!node.alive && node.last_seen) notes.push(t('options.cluster.lastSeen', { when: timeAgo(Number(node.last_seen), t) }));
    if (node.alive && !node.store_reachable) notes.push(t('options.cluster.storeUnreachableNode'));
    if (!node.alive && node.error) notes.push(node.error);
    if (node.gpu_note) notes.push(node.gpu_note);
    if (node.roles.length) notes.push(node.roles.join(', '));
    const load = typeof node.load === 'number' ? node.load.toFixed(2) : t('common.na');
    const capacity = [];
    if (node.cpus) capacity.push(t('options.cluster.cpus', { count: node.cpus }));
    if (node.gpus.length) capacity.push(t('options.cluster.gpus', { count: node.gpus.length }));
    const sessions = `${String(node.sessions)}${Number(node.max_sessions) > 0 ? ` / ${String(node.max_sessions)}` : ''}`;
    const gpuSessions = node.gpus.length || node.gpu_sessions
      ? `<small>${escapeHtml(t('options.cluster.gpuSessions', { used: node.gpu_sessions, slots: Number(node.gpu_slots) > 0 ? node.gpu_slots : '∞' }))}</small>`
      : '';
    const approve = node.approved
      ? (node.self ? '' : `<button class="warning" data-action="suspend" data-node="${id}">${t('options.cluster.suspend')}</button>`)
      : `<button class="primary" data-action="approve" data-node="${id}">${t('options.cluster.approve')}</button>`;
    return `
            <tr>
                <td>
                    <div>${escapeHtml(nodeLabel(node))}${node.self ? ` <small>(${escapeHtml(t('options.cluster.thisNode'))})</small>` : ''}</div>
                    <small title="${id}">${escapeHtml(node.public_url || node.address || '')}</small>
                </td>
                <td>
                    <select data-node="${id}" aria-label="${escapeHtml(`${t('options.cluster.pool')}: ${nodeLabel(node)}`)}" style="min-width: 8rem;">
                        ${[...new Set([...pools, node.pool])].map((pool) => `<option value="${escapeHtml(pool)}"${pool === node.pool ? ' selected' : ''}>${escapeHtml(pool)}</option>`).join('')}
                    </select>
                </td>
                <td><div>${escapeHtml(state)}</div><small>${escapeHtml(notes.join(' · '))}</small></td>
                <td><div>${escapeHtml(load)}</div><small>${escapeHtml(capacity.join(' · '))}</small></td>
                <td><div>${escapeHtml(sessions)}</div>${gpuSessions}</td>
                <td>${escapeHtml(node.version || t('common.na'))}</td>
                <td class="actions-cell">
                    <div class="cell-wrapper">
                        ${approve}
                        ${node.self ? '' : `<button class="danger" data-action="remove" data-node="${id}">${t('options.cluster.remove')}</button>`}
                    </div>
                </td>
            </tr>`;
  }).join('');
  keepFocus(tbody, () => { tbody.innerHTML = list; });
}

function renderClusterPools(): void {
  const data = theCluster();
  const tbody = query(document, '#cluster-pools-table tbody');
  const names = Object.keys(data.pools).sort(byCodeUnits);
  tbody.innerHTML = names.map((name) => {
    const pool = data.pools[name];
    const nodes = data.nodes.filter((node) => node.pool === name).length;
    const cost = pool.gpu_cost === undefined || pool.gpu_cost === null
      ? String(pool.cost)
      : t('options.cluster.poolCostWithGpu', { cost: pool.cost, gpuCost: pool.gpu_cost });
    return `
            <tr>
                <td><div>${escapeHtml(name)}</div><small>${escapeHtml(pool.description || '')}</small></td>
                <td>${escapeHtml(pool.domain || t('common.none'))}</td>
                <td>${escapeHtml(t(pool.restricted ? 'options.cluster.poolRestricted' : 'options.cluster.poolOpen'))}</td>
                <td>${escapeHtml(cost)}</td>
                <td>${nodes}</td>
                <td class="actions-cell">
                    <div class="cell-wrapper">
                        <button class="warning" data-pool="${escapeHtml(name)}">${t('common.edit')}</button>
                        <button class="danger" data-pool="${escapeHtml(name)}">${t('common.delete')}</button>
                    </div>
                </td>
            </tr>`;
  }).join('');

  const joinPool = $('cluster-join-pool', 'select');
  const chosen = joinPool.value;
  joinPool.innerHTML = names.map((name) => `<option value="${escapeHtml(name)}">${escapeHtml(name)}</option>`).join('');
  if (names.includes(chosen)) joinPool.value = chosen;
}

/**
 * Put a pool into the pool form to edit, or clear the form for a new one.
 * @param name The pool, or null for a new one.
 */
function editPool(name: string | null): void {
  const pool: Fields = name ? theCluster().pools[name] : { cost: 1 };
  const nameInput = $('cluster-pool-name', 'input');
  nameInput.value = name || '';
  nameInput.readOnly = Boolean(name);
  $('cluster-pool-form-title').textContent = name ? t('options.cluster.poolEdit', { name }) : t('options.cluster.poolNew');
  $('cluster-pool-description', 'input').value = inputText(pool.description || '');
  $('cluster-pool-domain', 'input').value = inputText(pool.domain || '');
  $('cluster-pool-cost', 'input').value = inputText(pool.cost);
  $('cluster-pool-gpu-cost', 'input').value = inputText(pool.gpu_cost ?? '');
  $('cluster-pool-users', 'input').value = listOf(pool.users).join(', ');
  $('cluster-pool-groups', 'input').value = listOf(pool.groups).join(', ');
  $('cluster-pool-restricted', 'input').checked = Boolean(pool.restricted);
  $('cluster-pool-stop', 'input').checked = Boolean(pool.stop_when_spent);
}

function renderClusterStore(): void {
  const data = theCluster();
  const { store } = data;
  $('cluster-store-kind').textContent = tOr(t, `options.cluster.storeKinds.${String(store.kind)}`, String(store.kind));
  $('cluster-store-detail').textContent = textOf(store.detail || '');
  $('cluster-store-detail-row').style.display = store.detail ? 'block' : 'none';
  $('cluster-store-reachable').textContent = t(store.reachable ? 'options.cluster.reachable' : 'options.cluster.unreachable');
  $('cluster-public-url').textContent = textOf(data.public_url || t('common.na'));
  $('cluster-session-domain').textContent = !data.session_isolation ? t('options.cluster.sessionDomainOff')
    : textOf(data.session_host || data.session_domain || t('options.cluster.sessionDomainUnset'));
}

const usageAsked = latest();

async function refreshClusterUsage(): Promise<void> {
  const isLast = usageAsked();
  const tbody = query(document, '#cluster-usage-table tbody');
  const period = $('cluster-usage-period', 'select').value;
  try {
    const { hours } = fields(await secureFetch(`/api/admin/cluster/usage?period=${period}`, { method: 'GET' }));
    if (!isLast()) return;
    const rows = Object.entries(fields(hours)).sort((a, b) => Number(b[1]) - Number(a[1]));
    tbody.innerHTML = rows.length
      ? rows.map(([username, used]) => `<tr><td>${escapeHtml(username)}</td><td>${escapeHtml(used)}</td></tr>`).join('')
      : `<tr class="empty-row"><td colspan="2" style="text-align:center; padding: 2rem;">${t('options.cluster.usageNone')}</td></tr>`;
  } catch (error) {
    if (!isLast()) return;
    tbody.innerHTML = `<tr class="empty-row"><td colspan="2" style="text-align:center; padding: 2rem;">${escapeHtml(messageOf(error))}</td></tr>`;
  }
}

async function refreshCluster(): Promise<void> {
  try {
    clusterData = adminClusterOf(await secureFetch('/api/admin/cluster', { method: 'GET' }));
  } catch (error) {
    displayStatus(t('options.status.clusterLoadFailed', { error: messageOf(error) }), true);
    return;
  }
  renderClusterNodes();
  renderClusterPools();
  renderClusterStore();
  renderClusterSettings();
  if (info.shell === 'web') renderSignIn();
  await refreshClusterUsage();
}

/**
 * Run a cluster write, then show the cluster as it is now, which is also what a conflict asks for.
 * @param url The endpoint.
 * @param options The request.
 * @param done What to say once it is written.
 * @returns The server's answer, or null where the write failed.
 */
async function clusterWrite(url: string, options: FetchOptions, done: string): Promise<unknown> {
  try {
    const result = await secureFetch(url, options);
    displayStatus(done);
    await refreshCluster();
    return result;
  } catch (error) {
    displayStatus(t('options.status.clusterWriteFailed', { error: messageOf(error) }), true);
    if (isRecord(error) && error.status === 409) await refreshCluster();
    return null;
  }
}

function bindClusterEvents(): void {
  $('cluster-refresh-btn').addEventListener('click', refreshCluster);

  const nodes = query(document, '#cluster-nodes-table tbody');
  nodes.addEventListener('change', (e) => {
    const select = closestTo(e, 'select[data-node]', 'select');
    if (!select) return;
    // A refused choice is put back to the pool the node is in.
    void clusterWrite(`/api/admin/cluster/nodes/${String(select.dataset.node)}`, { method: 'PUT', body: JSON.stringify({ pool: select.value }) }, t('options.status.nodeUpdated'))
      .then((moved) => { if (!moved) renderClusterNodes(); });
  });
  nodes.addEventListener('click', async (e) => {
    const button = closestTo(e, 'button[data-action]');
    if (!button) return;
    const url = `/api/admin/cluster/nodes/${String(button.dataset.node)}`;
    const node = theCluster().nodes.find((n) => n.id === button.dataset.node);
    const { action } = button.dataset;
    if (action === 'remove') {
      const remove = await confirmDialog(t, {
        title: t('options.cluster.removeTitle'),
        message: t('options.cluster.confirmRemove', { name: node && nodeLabel(node) }),
        confirm: t('common.remove'),
        danger: true,
      });
      if (remove) void clusterWrite(url, { method: 'DELETE' }, t('options.status.nodeRemoved'));
    } else {
      void clusterWrite(url, { method: 'PUT', body: JSON.stringify({ approved: action === 'approve' }) }, t('options.status.nodeUpdated'));
    }
  });

  const joinForm = $('cluster-join-form', 'form');
  joinForm.addEventListener('submit', (e) => {
    e.preventDefault();
    const pool = $('cluster-join-pool', 'select').value;
    void submitOnce(joinForm, async () => {
      try {
        const issued = fields(await secureFetch('/api/admin/cluster/join_codes', { method: 'POST', body: JSON.stringify(pool ? { pool } : {}) }));
        $('cluster-join-env', 'textarea').value = `SEALSKIN_JOIN_URL=${String(issued.join_url)}\nSEALSKIN_JOIN_CODE=${String(issued.code)}`;
        $('cluster-join-expires').textContent = t('options.cluster.joinExpires', { when: formatDate(Number(issued.expires)) });
        $('cluster-join-result').style.display = 'block';
      } catch (error) {
        $('cluster-join-result').style.display = 'none';
        displayStatus(String(messageOf(error)), true);
      }
    });
  });
  $('cluster-join-copy').addEventListener('click', () => navigator.clipboard.writeText($('cluster-join-env', 'textarea').value)
    .then(() => displayStatus(t('options.status.copySuccess')), () => displayStatus(t('options.status.copyFailed'), true)));

  query(document, '#cluster-pools-table tbody').addEventListener('click', async (e) => {
    const button = closestTo(e, 'button[data-pool]');
    if (!button) return;
    const name = button.dataset.pool ?? '';
    if (button.classList.contains('warning')) {
      editPool(name);
      $('cluster-pool-form').scrollIntoView({ block: 'nearest' });
      return;
    }
    const remove = await confirmDialog(t, {
      title: t('options.cluster.deletePoolTitle'),
      message: t('options.cluster.confirmDeletePool', { name }),
      confirm: t('common.delete'),
      danger: true,
    });
    if (remove) void clusterWrite(`/api/admin/cluster/pools/${encodeURIComponent(name)}`, { method: 'DELETE' }, t('options.status.poolDeleted', { name }));
  });
  $('cluster-pool-reset').addEventListener('click', () => editPool(null));
  const poolForm = $('cluster-pool-form', 'form');
  poolForm.addEventListener('submit', async (e) => {
    e.preventDefault();
    const name = $('cluster-pool-name', 'input').value.trim();
    const number = (id: string): number => Number.parseFloat($(id, 'input').value);
    const gpuCost = number('cluster-pool-gpu-cost');
    const body = {
      description: $('cluster-pool-description', 'input').value.trim(),
      domain: $('cluster-pool-domain', 'input').value.trim(),
      restricted: $('cluster-pool-restricted', 'input').checked,
      users: splitList($('cluster-pool-users', 'input').value),
      groups: splitList($('cluster-pool-groups', 'input').value),
      cost: Number.isFinite(number('cluster-pool-cost')) ? number('cluster-pool-cost') : 1,
      gpu_cost: Number.isFinite(gpuCost) ? gpuCost : null,
      stop_when_spent: $('cluster-pool-stop', 'input').checked,
    };
    await submitOnce(poolForm, async () => {
      const saved = await clusterWrite(`/api/admin/cluster/pools/${encodeURIComponent(name)}`, { method: 'PUT', body: JSON.stringify(body) }, t('options.status.poolSaved', { name }));
      if (saved) editPool(null);
    });
  });

  const settingsForm = $('cluster-settings-form', 'form');
  settingsForm.addEventListener('submit', (e) => {
    e.preventDefault();
    const body = changedSettings((settingsForm.dataset.settings ?? '').split(','));
    if (!Object.keys(body).length) {
      displayStatus(t('options.status.nothingChanged'));
      return;
    }
    void submitOnce(settingsForm, () => saveSettings('cluster', body));
  });

  $('cluster-usage-period').addEventListener('change', refreshClusterUsage);
}

// The settings an administrator may write for every node, and the control each takes.
const CLUSTER_SETTINGS: Record<string, string | undefined> = {
  oidc_issuer: 'text',
  oidc_client_id: 'text',
  oidc_client_secret: 'secret',
  oidc_scopes: 'text',
  saml_metadata_url: 'text',
  saml_username_attribute: 'text',
  saml_groups_attribute: 'text',
  sso_username_claim: 'text',
  sso_groups_claim: 'text',
  sso_admin_group: 'text',
  sso_max_age_seconds: 'hours',
  sso_force_login: 'bool',
  sso_create_users: 'bool',
  sso_hold_new_users: 'bool',
  proxy_auth_user_header: 'text',
  proxy_auth_groups_header: 'text',
  proxy_auth_logout_url: 'text',
  web_session_seconds: 'hours',
  auto_sign_in: 'provider',
  files_sync: 'sync',
  legacy_auth: 'bool',
  kubernetes_session_overlay: 'yaml',
  kubernetes_gpu_options: 'yaml',
};
// The YAML a setting's empty box shows: what the setting holds, not a value of its own.
const YAML_EXAMPLES: Record<string, string | undefined> = {
  kubernetes_session_overlay: 'spec:\n  runtimeClassName: gvisor\n  nodeSelector:\n    pool: desktops\n  containers:\n  - name: app\n    resources:\n      requests: {cpu: "1", memory: 2Gi}\n      limits: {cpu: "2", memory: 4Gi}',
  kubernetes_gpu_options: '- name: l40s\n  driver: nvidia\n  template:\n    spec:\n      nodeSelector:\n        nvidia.com/gpu.product: NVIDIA-L40S\n      containers:\n      - name: app\n        resources:\n          limits: {nvidia.com/gpu: 1}',
};
const KUBERNETES_SETTINGS = Object.keys(CLUSTER_SETTINGS).filter((name) => name.startsWith('kubernetes_'));
// What the web app's Sign In section shows, card by card; the other shells keep one form in the Cluster section.
const SIGNIN_CARDS: Record<string, string[] | undefined> = {
  oidc: ['oidc_issuer', 'oidc_client_id', 'oidc_client_secret', 'oidc_scopes'],
  saml: ['saml_metadata_url', 'saml_username_attribute', 'saml_groups_attribute'],
  proxy: ['proxy_auth_user_header', 'proxy_auth_groups_header', 'proxy_auth_logout_url'],
  landing: ['auto_sign_in'],
  key: ['legacy_auth'],
  who: ['sso_username_claim', 'sso_groups_claim', 'sso_admin_group', 'sso_max_age_seconds', 'web_session_seconds', 'sso_create_users', 'sso_hold_new_users', 'sso_force_login'],
};
// Issuer URL shapes of common OpenID Connect providers; a preset fills the hints and stores nothing.
const OIDC_PRESETS: Record<string, string | undefined> = {
  authelia: 'https://<host>',
  authentik: 'https://<host>/application/o/<slug>/',
  keycloak: 'https://<host>/realms/<realm>',
  pocketid: 'https://<host>',
  tinyauth: 'https://<host>',
  entra: 'https://login.microsoftonline.com/<tenant>/v2.0',
  google: 'https://accounts.google.com',
  okta: 'https://<org>.okta.com',
  other: '',
};

// The card or form whose save is being shown: its controls take the saved values, not what was typed.
let savedSettings: string | null = null;
// What each control held as it was drawn; one that differs now was changed since.
const drawnSettings = new Map<string, string | boolean>();

const hoursOf = (secondsValue: unknown): string => String(Math.round((Number(secondsValue) / 3600) * 100) / 100);
// A setting's value as its control shows it.
const shownSetting = (name: string): string => {
  const value = theCluster().settings[name];
  return CLUSTER_SETTINGS[name] === 'hours' ? hoursOf(value) : String(value ?? '');
};

/**
 * Whether a value is a control of a form: an input, a select, or a text area.
 * @param value Anything.
 * @returns True for one of the three.
 */
function isControl(value: unknown): value is Control {
  return isTag(value, 'input') || isTag(value, 'select') || isTag(value, 'textarea');
}

/**
 * A control of the page by its id.
 * @param id The id.
 * @returns The control, or null where the page holds none of that id.
 */
function controlById(id: string): Control | null {
  const el = document.getElementById(id);
  return isControl(el) ? el : null;
}

/**
 * The row of one cluster setting, saying whether its value is written for the cluster or a node's own.
 * @param name The setting.
 * @returns The row's markup.
 */
function settingField(name: string): string {
  const data = theCluster();
  const kind = CLUSTER_SETTINGS[name];
  const id = `cluster-setting-${name}`;
  const written = data.written_settings.includes(name);
  const hint = t(written ? 'options.cluster.settingWritten' : 'options.cluster.settingFromEnvironment');
  let control;
  if (kind === 'bool' || kind === 'sync' || kind === 'provider') {
    const choices = kind === 'bool'
      ? [['true', t('options.groups.on')], ['false', t('options.groups.off')]]
      : kind === 'provider'
        ? [['', t('options.signin.autoNone')], ['oidc', t('options.signin.autoOidc')], ['saml', t('options.signin.autoSaml')]]
        : ['auto', 'on', 'off'].map((choice) => [choice, choice]);
    const current = written ? String(data.settings[name]) : '';
    // The provider choice has no empty value of its own: the empty option is the nodes' environment, as everywhere.
    const inherited = kind === 'provider' && !data.settings[name] ? t('options.signin.autoNone') : String(data.settings[name]);
    control = `<select id="${id}">
                <option value="">${escapeHtml(t('options.cluster.settingInherit', { value: inherited }))}</option>
                ${choices.filter(([choice]) => choice !== '').map(([choice, label]) => `<option value="${choice}"${choice === current ? ' selected' : ''}>${escapeHtml(label)}</option>`).join('')}
            </select>`;
  } else if (kind === 'secret') {
    const set = data.secret_set[name];
    control = `<input type="text" id="${id}" class="masked" autocomplete="off" autocapitalize="off" spellcheck="false" placeholder="${escapeHtml(t(set ? 'options.cluster.secretSet' : 'options.cluster.secretUnset'))}">
            ${written ? `<label class="field-aside"><input type="checkbox" id="${id}-clear"> <span>${escapeHtml(t('options.cluster.secretClear'))}</span></label>` : ''}`;
  } else if (kind === 'yaml') {
    // The HTML parser drops a newline right after the tag, so one is put there and a value's own first newline stays.
    control = `<textarea id="${id}" class="code" rows="10" spellcheck="false" autocapitalize="off" placeholder="${escapeHtml(YAML_EXAMPLES[name] || '')}">\n${escapeHtml(shownSetting(name))}</textarea>`;
  } else {
    control = `<input type="${kind === 'hours' ? 'number' : 'text'}"${kind === 'hours' ? ' min="0" step="any"' : ''} id="${id}" value="${escapeHtml(shownSetting(name))}">`;
  }
  const rowKind = [kind === 'yaml' ? 'wide' : '', written ? 'setting-written' : ''].filter(Boolean).join(' ');
  return fieldHtml({ id, label: t(`options.cluster.settings.${name}`), description: hint, control, kind: rowKind });
}

/**
 * What the controls of some settings change.
 * @param names The settings.
 * @returns Each changed setting's new value; an empty string hands a setting back to the nodes.
 */
function changedSettings(names: string[]): Fields {
  const data = theCluster();
  const written = new Set(data.written_settings);
  const body: Fields = {};
  names.forEach((name) => {
    const kind = CLUSTER_SETTINGS[name];
    const input = controlById(`cluster-setting-${name}`);
    if (!input) return;
    // YAML is compared and written as typed: trimming would rewrite a value whose last line ends in a newline.
    const value = kind === 'yaml' ? input.value : input.value.trim();
    if (kind === 'secret') {
      const clear = findById(`cluster-setting-${name}-clear`, 'input');
      if (value) body[name] = value;
      else if (clear && clear.checked) body[name] = '';
    } else if (kind === 'bool' || kind === 'sync' || kind === 'provider') {
      const current = written.has(name) ? String(data.settings[name]) : '';
      if (value !== current) body[name] = kind === 'bool' && value ? value === 'true' : value;
    } else if (value !== shownSetting(name)) {
      body[name] = kind === 'hours' && value ? Math.round(Number(value) * 3600) : value;
    }
  });
  return body;
}

/**
 * Draw settings again: what was changed and not saved outlives it, and everything else takes the cluster's present value.
 * @param container What holds the controls.
 * @param saved Whether a control is among the settings just saved.
 * @param draw Draws them.
 */
function redrawSettings(container: HTMLElement, saved: (control: Control) => boolean, draw: () => void): void {
  const controls = (): Control[] => queryAll(container, 'input[id], select[id], textarea[id]').filter(isControl);
  const holds = (control: Control): string | boolean => (isTag(control, 'input') && control.type === 'checkbox' ? control.checked : control.value);
  const changed = controls().filter((control) => drawnSettings.has(control.id) && drawnSettings.get(control.id) !== holds(control) && !saved(control))
    .map((control): [string, string | boolean] => [control.id, holds(control)]);
  draw();
  controls().forEach((control) => drawnSettings.set(control.id, holds(control)));
  changed.forEach(([id, value]) => {
    const control = controlById(id);
    if (!control) return;
    if (isTag(control, 'input') && control.type === 'checkbox') control.checked = value === true;
    else control.value = String(value);
  });
}

function renderClusterSettings(): void {
  const data = theCluster();
  // The web app has a section for signing in; elsewhere every setting stays here.
  const names = (info.shell === 'web' ? ['files_sync', ...KUBERNETES_SETTINGS] : Object.keys(CLUSTER_SETTINGS))
    .filter((name) => data.kubernetes || !KUBERNETES_SETTINGS.includes(name));
  $('cluster-settings-form').dataset.settings = names.join(',');
  redrawSettings($('cluster-settings-fields'), () => savedSettings === 'cluster', () => { $('cluster-settings-fields').innerHTML = names.map(settingField).join(''); });
  markClampedDescriptions($('cluster-settings-fields'));
}

/** A proxy's identity provider: its headers and logout page. */
interface ProxyPreset {
  user: string;
  groups: string;
  logout: string;
}

// The headers and logout page of the proxies' identity providers; a preset fills the fields and stores nothing until saved.
const PROXY_PRESETS: Record<string, ProxyPreset | undefined> = {
  authelia: { user: 'Remote-User', groups: 'Remote-Groups', logout: 'https://<auth host>/logout' },
  authentik: { user: 'X-authentik-username', groups: 'X-authentik-groups', logout: 'https://<this host>/outpost.goauthentik.io/sign_out' },
  tinyauth: { user: 'Remote-User', groups: 'Remote-Groups', logout: 'https://<tinyauth host>/logout' },
  oauth2proxy: { user: 'X-Auth-Request-Preferred-Username', groups: 'X-Auth-Request-Groups', logout: 'https://<this host>/oauth2/sign_out' },
};

function signInPill(state: string): string {
  return `<span class="pill ${state}">${escapeHtml(t(`options.signin.pill.${state}`))}</span>`;
}

function copyRows(rows: [string, unknown][]): string {
  return `<div class="copy-rows">${rows.filter(([, value]) => value).map(([label, value]) => `
            <div class="copy-row">
                <span>${escapeHtml(t(label))}</span>
                <code>${escapeHtml(value)}</code>
                <button type="button" class="secondary" data-copy="${escapeHtml(value)}" title="${escapeHtml(t('common.copy'))}"><i class="fas fa-copy"></i></button>
            </div>`).join('')}</div>`;
}

function signInCard(kind: string, title: string, state: string, body: string, test: boolean): string {
  return `
    <form class="card signin-card" data-card="${kind}">
        <div class="card-header"><h3>${escapeHtml(t(title))}</h3>${signInPill(state)}</div>
        ${body}
        ${SIGNIN_CARDS[kind] ? `<div class="button-group">
            <button type="submit" class="primary"><i class="fas fa-save"></i> ${escapeHtml(t('common.save'))}</button>
            ${test ? `<button type="button" class="secondary" data-test="${kind}"><i class="fas fa-plug"></i> ${escapeHtml(t('options.signin.test'))}</button>` : ''}
        </div>
        <div class="signin-result" id="signin-result-${kind}"></div>` : ''}
    </form>`;
}

/**
 * What the node's check of the reverse proxy found, as the line under the proxy card's fields.
 * @param value The check, as the server reports it.
 * @returns The line's markup; none where the check is off or absent.
 */
function proxyCheckLine(value: unknown): string {
  const check = isRecord(value) ? value : null;
  if (!check || check.state === 'off') return '';
  if (check.unchecked) return `<p class="status-message error">${escapeHtml(t('options.signin.proxyCheck.unchecked'))}</p>`;
  if (check.state === 'guarded') return `<div class="signin-ok"><p><i class="fas fa-check-circle"></i> ${escapeHtml(t('options.signin.proxyCheck.guarded'))}</p></div>`;
  return `<p class="status-message error">${escapeHtml(t(`options.signin.proxyCheck.${String(check.state)}`))} ${escapeHtml(check.detail || '')}</p>`;
}

/**
 * The proxy card's pill: active only while the proxy's header is believed.
 * @param signin How the cluster signs people in.
 * @param settings The shared settings.
 * @returns `active`, `off`, or `none`.
 */
function proxyState(signin: SignInState, settings: Fields): string {
  if (!settings.proxy_auth_user_header) return 'none';
  const check = fields(signin.proxy_check);
  return signin.trusted_proxies && (check.unchecked || check.state === 'guarded') ? 'active' : 'off';
}

/** Draw the Sign In section: one card per way of signing in, each saved on its own. */
function renderSignIn(): void {
  const container = $('signin-cards');
  const data = theCluster();
  const signin: SignInState = data.signin ?? { enabled: {}, urls: {}, trusted_proxies: '' };
  const { settings } = data;
  const { enabled, urls } = signin;
  const fieldList = (kind: string): string => `<div class="field-list single">${(SIGNIN_CARDS[kind] ?? []).map(settingField).join('')}</div>`;
  const stateOf = (kind: string, configured: unknown): string => (enabled[kind] ? 'active' : configured ? 'off' : 'none');
  const sentence = (key: string): string => `<p class="description">${escapeHtml(t(key))}</p>`;

  const presets = Object.keys(OIDC_PRESETS).map((preset) => `<option value="${preset}">${escapeHtml(t(`options.signin.presets.${preset}.name`))}</option>`).join('');
  const oidc = `
        <div class="field-list single">
            <div class="field">
                <div class="field-text"><label for="signin-oidc-preset">${escapeHtml(t('options.signin.provider'))}</label><p class="description" id="signin-oidc-hint">${escapeHtml(t('options.signin.providerHelp'))}</p></div>
                <div class="field-control"><select id="signin-oidc-preset"><option value="">${escapeHtml(t('options.signin.providerChoose'))}</option>${presets}</select></div>
            </div>
        </div>
        ${fieldList('oidc')}
        <h5 class="field-group">${escapeHtml(t('options.signin.register'))}</h5>
        ${copyRows([['options.signin.oidcRedirect', urls.oidc_redirect], ['options.signin.oidcBackchannel', urls.oidc_backchannel_logout], ['options.signin.oidcFrontchannel', urls.oidc_frontchannel_logout]])}`;
  const saml = `
        ${fieldList('saml')}
        <h5 class="field-group">${escapeHtml(t('options.signin.register'))}</h5>
        ${copyRows([['options.signin.samlEntity', urls.saml_entity_id], ['options.signin.samlAcs', urls.saml_acs], ['options.signin.samlSlo', urls.saml_slo]])}
        ${urls.saml_entity_id ? `<p><a href="${escapeHtml(urls.saml_entity_id)}" target="_blank" rel="noopener noreferrer">${escapeHtml(t('options.signin.samlMetadata'))}</a></p>` : ''}`;
  const untrusted = settings.proxy_auth_user_header && !signin.trusted_proxies;
  const proxyPresets = Object.keys(PROXY_PRESETS).map((preset) => `<option value="${preset}">${escapeHtml(t(`options.signin.proxyPresets.${preset}`))}</option>`).join('');
  const proxy = `
        ${sentence('options.signin.proxyHelp')}
        <div class="field-list single">
            <div class="field">
                <div class="field-text"><label for="signin-proxy-preset">${escapeHtml(t('options.signin.provider'))}</label></div>
                <div class="field-control"><select id="signin-proxy-preset"><option value="">${escapeHtml(t('options.signin.proxyPresetChoose'))}</option>${proxyPresets}</select></div>
            </div>
        </div>
        ${fieldList('proxy')}
        <p><span>${escapeHtml(t('options.signin.trustedProxies'))}</span> <code>${escapeHtml(signin.trusted_proxies || t('common.none'))}</code></p>
        ${sentence('options.signin.trustedProxiesHelp')}
        ${untrusted ? `<p class="status-message error">${escapeHtml(t('options.signin.noTrustedProxy'))}</p>` : proxyCheckLine(signin.proxy_check)}`;
  const who = `${sentence('options.signin.whoHelp')}${fieldList('who')}`;
  const landing = `${sentence('options.signin.landingHelp')}${fieldList('landing')}`;
  // With the token off and no provider group of administrators, nobody can administer; warn rather than refuse.
  const rootOff = enabled.root === false;
  const root = sentence(rootOff ? 'options.signin.rootOff' : 'options.signin.rootHelp')
    + (rootOff && !settings.sso_admin_group ? `<p class="status-message error">${escapeHtml(t('options.signin.rootNoAdminGroup'))}</p>` : '');

  const cardOf = (control: Control): string | undefined => { const card = control.closest('.signin-card'); return card instanceof HTMLElement ? card.dataset.card : undefined; };
  const markup = [
    reachCard(signin),
    signInCard('oidc', 'options.signin.oidcTitle', stateOf('oidc', settings.oidc_issuer), oidc, true),
    signInCard('saml', 'options.signin.samlTitle', stateOf('saml', settings.saml_metadata_url), saml, true),
    signInCard('proxy', 'options.signin.proxyTitle', proxyState(signin, settings), proxy, true),
    signInCard('landing', 'options.signin.landingTitle', enabled.auto ? 'active' : 'off', landing, false),
    `<form class="card signin-card" data-card="who">
        <div class="card-header"><h3>${escapeHtml(t('options.signin.whoTitle'))}</h3></div>
        ${who}
        <div class="button-group"><button type="submit" class="primary"><i class="fas fa-save"></i> ${escapeHtml(t('common.save'))}</button></div>
    </form>`,
    signInCard('root', 'options.signin.rootTitle', rootOff ? 'off' : 'active', root, false),
    signInCard('key', 'options.signin.keyTitle', enabled.key ? 'active' : 'off', sentence(enabled.key ? 'options.signin.keyOn' : 'options.signin.keyOff') + fieldList('key'), false),
  ].join('');

  redrawSettings(container, (control) => cardOf(control) === savedSettings, () => { container.innerHTML = markup; });
  applyOidcPreset();
  void testSessionNames();
  markClampedDescriptions(container);
}

/**
 * How browsers reach the server, as the server and this browser each see it: what a reverse proxy has to get right.
 * @param signin How the cluster signs people in, with how this request arrived.
 * @returns The card's markup.
 */
function reachCard(signin: SignInState): string {
  const data = theCluster();
  const arrival = fields(signin.arrival);
  const row = (label: string, value: unknown, note = '', bad = false): string => `
        <div class="copy-row">
            <span>${escapeHtml(t(label))}</span>
            <code>${escapeHtml(value || t('common.none'))}</code>
        </div>${note ? `<p class="description${bad ? ' reach-bad' : ''}">${escapeHtml(note)}</p>` : ''}`;
  const publicUrl = String(data.public_url || '');
  const elsewhere = info.shell === 'web' && Boolean(publicUrl) && publicUrl.replace(/\/$/, '') !== location.origin;
  // Without isolation a session is a path of the web app, and no name has to answer for it.
  const shared = !data.session_isolation;
  const sessionRows = shared
    ? row('options.signin.reach.sessionNames', `${(publicUrl || location.origin).replace(/\/$/, '')}/<session id>/`, t('options.signin.reach.sessionNamesShared'))
    : `${row('options.signin.reach.sessionDomain', data.session_host || data.session_domain || t('options.cluster.sessionDomainUnset'))}
            <div class="copy-row">
                <span>${escapeHtml(t('options.signin.reach.sessionNames'))}</span>
                <code id="reach-session-names">${escapeHtml(t('options.signin.testing'))}</code>
            </div>
            <p class="description" id="reach-session-note" hidden></p>`;
  const via = !arrival.remote ? ''
    : arrival.trusted ? t('options.signin.reach.viaTrusted')
      : t(signin.trusted_proxies ? 'options.signin.reach.viaOther' : 'options.signin.reach.viaDirect');
  return `
    <div class="card signin-card" data-card="reach">
        <div class="card-header"><h3>${escapeHtml(t('options.signin.reach.title'))}</h3></div>
        ${`<p class="description">${escapeHtml(t('options.signin.reach.help'))}</p>`}
        <div class="copy-rows">
            ${row('options.signin.reach.publicUrl', publicUrl, elsewhere ? t('options.signin.reach.publicUrlDiffers', { origin: location.origin }) : '', elsewhere)}
            ${sessionRows}
            ${row('options.signin.reach.trustedProxies', signin.trusted_proxies)}
            ${row('options.signin.reach.arrivedFrom', arrival.remote, via, Boolean(arrival.remote) && !arrival.trusted && Boolean(signin.trusted_proxies))}
            ${row('options.signin.reach.yourAddress', arrival.client)}
            ${row('options.signin.reach.httpPort', signin.http_port ? String(signin.http_port) : t('options.groups.off'))}
        </div>
    </div>`;
}

/** With session isolation, ask a made-up session name for its answer, as a launch does, and say in the card whether one came. */
async function testSessionNames(): Promise<void> {
  const target = findById('reach-session-names');
  if (!target || info.shell !== 'web') {
    const row = target?.closest('.copy-row');
    if (row instanceof HTMLElement) row.hidden = true;
    return;
  }
  const cluster = theCluster();
  const named = namedBy({ ...cluster });
  const said = {
    domain: String(cluster.session_host || cluster.session_domain || ''),
    setting: cluster.session_host ? 'SEALSKIN_SESSION_HOST' : 'SEALSKIN_SESSION_DOMAIN',
  };
  const found = await reachableSessionOrigin(location.hostname, location.port || '443', named);
  const note = findById('reach-session-note');
  if (!document.body.contains(target) || !note) return;
  if (found) {
    target.textContent = `${sessionHost(found, '<session id>')}${location.port ? `:${location.port}` : ''}${found.startsWith('*.') ? '' : '/<session id>/'}`;
    if (named && named !== found) {
      note.textContent = t('options.signin.reach.sessionNamesOther', said);
      note.className = 'description reach-bad';
      note.hidden = false;
    }
    return;
  }
  // A proxy that signs users in on the session names turns this test away and lets a real session through.
  target.textContent = t('options.signin.reach.sessionNamesNone');
  note.textContent = t(named ? 'options.signin.reach.sessionNamesGuarded' : 'options.signin.reach.sessionNamesHelp', said);
  note.className = named ? 'description' : 'description reach-bad';
  note.hidden = false;
}

function applyProxyPreset(): void {
  const preset = PROXY_PRESETS[$('signin-proxy-preset', 'select').value];
  if (!preset) return;
  $('cluster-setting-proxy_auth_user_header', 'input').value = preset.user;
  $('cluster-setting-proxy_auth_groups_header', 'input').value = preset.groups;
  $('cluster-setting-proxy_auth_logout_url', 'input').placeholder = preset.logout;
}

function applyOidcPreset(): void {
  const preset = $('signin-oidc-preset', 'select').value;
  const issuer = $('cluster-setting-oidc_issuer', 'input');
  issuer.placeholder = OIDC_PRESETS[preset] || '';
  $('signin-oidc-hint').textContent = t(preset ? `options.signin.presets.${preset}.hint` : 'options.signin.providerHelp');
}

/**
 * Write changed settings of a card or of the cluster's form.
 * @param from The card, or `cluster` for the form.
 * @param body Each changed setting's new value.
 * @returns Whether they were written.
 */
async function saveSettings(from: string, body: Fields): Promise<boolean> {
  savedSettings = from;
  const saved = await clusterWrite('/api/admin/cluster/settings', { method: 'PUT', body: JSON.stringify(body) }, t('options.status.settingsSaved'));
  savedSettings = null;
  return Boolean(saved);
}

/**
 * Write a card's changed settings; the saved card then shows what the cluster holds.
 * @param kind The card.
 * @returns Whether nothing was left unsaved.
 */
async function saveSignInCard(kind: string): Promise<boolean> {
  const body = changedSettings(SIGNIN_CARDS[kind] ?? []);
  if (!Object.keys(body).length) return true;
  return saveSettings(kind, body);
}

/**
 * Test the saved settings of a provider, saving the card first when it was changed.
 * @param kind The card: `oidc`, `saml`, or `proxy`.
 */
async function testSignIn(kind: string): Promise<void> {
  if (!(await saveSignInCard(kind))) return;
  const result = (): HTMLElement => $(`signin-result-${kind}`);
  result().innerHTML = `<p class="description"><span class="spinner-small" style="display: inline-block;"></span> ${escapeHtml(t('options.signin.testing'))}</p>`;
  let answer: Fields;
  try {
    // The server counts, in its test, the forged headers that reach it from this browser now.
    if (kind === 'proxy' && info.shell === 'web') await sendForgedSignIn();
    answer = fields(await secureFetch('/api/admin/cluster/signin/test', { method: 'POST', body: JSON.stringify({ kind }) }));
  } catch (error) {
    answer = { ok: false, error: messageOf(error) };
  }
  if (kind === 'proxy') {
    // The card's own line says what the check found.
    result().innerHTML = '';
    const signin = clusterData?.signin;
    if (signin) signin.proxy_check = { ...fields(signin.proxy_check), ...answer };
    if (answer.state) renderSignIn();
    else result().innerHTML = `<p class="status-message error">${escapeHtml(answer.error || t('options.signin.testFailed'))}</p>`;
    return;
  }
  if (!answer.ok) {
    result().innerHTML = `<p class="status-message error">${escapeHtml(answer.error || t('options.signin.testFailed'))}</p>`;
    return;
  }
  const yesNo = (value: unknown): string => t(value ? 'common.yes' : 'common.no');
  const groupsClaim = theCluster().settings.sso_groups_claim;
  const lines: [string, unknown][] = kind === 'oidc' ? [
    ['options.signin.resultIssuer', answer.issuer],
    ['options.signin.resultAuthorization', answer.authorization_endpoint],
    ['options.signin.resultBackchannel', yesNo(answer.backchannel_logout)],
    ['options.signin.resultScopes', listOf(answer.scopes).join(' ')],
    ['options.signin.resultGroupsClaim', t(listOf(answer.claims).includes(groupsClaim) ? 'options.signin.claimListed' : 'options.signin.claimNotListed', { claim: groupsClaim })],
    ['options.signin.resultRefresh', t(`options.signin.refresh.${String(answer.offline_access || 'absent')}`)],
  ] : [
    ['options.signin.resultEntity', answer.entity_id],
    ['options.signin.resultSso', answer.sso_url],
    ['options.signin.resultSlo', yesNo(answer.single_logout)],
    ['options.signin.resultCertificates', Array.isArray(answer.certificates) ? answer.certificates.length : answer.certificates],
  ];
  const ok = document.createElement('div');
  ok.className = 'signin-ok';
  const head = document.createElement('p');
  head.innerHTML = '<i class="fas fa-check-circle"></i> ';
  head.append(t('options.signin.testOk'));
  ok.append(head, ...lines.map(([label, value]) => {
    const line = document.createElement('p');
    const name = document.createElement('span');
    const figure = document.createElement('strong');
    name.textContent = t(label);
    figure.textContent = String(value ?? '');
    line.append(name, ' ', figure);
    return line;
  }));
  const shown = [ok];
  // Some providers give a refresh token without the scope, and Keycloak ends no offline session at a logout: it is
  // advised only where a sign-in came back without one, and ends with an ID token of minutes.
  if (kind === 'oidc' && answer.offline_access === 'offered' && answer.short_sign_in) {
    const hint = document.createElement('p');
    hint.className = 'status-message error';
    hint.textContent = t('options.signin.refreshHint');
    shown.push(hint);
  }
  result().replaceChildren(...shown);
}

function bindSignInEvents(): void {
  const container = $('signin-cards');
  container.addEventListener('submit', (e) => {
    e.preventDefault();
    const card = e.target;
    if (isTag(card, 'form')) void submitOnce(card, () => saveSignInCard(card.dataset.card ?? ''));
  });
  container.addEventListener('click', (e) => {
    const copy = closestTo(e, 'button[data-copy]');
    if (copy) {
      void navigator.clipboard.writeText(copy.dataset.copy ?? '')
        .then(() => displayStatus(t('options.status.copySuccess')), () => displayStatus(t('options.status.copyFailed'), true));
    }
    const test = closestTo(e, 'button[data-test]');
    if (test) void testSignIn(test.dataset.test ?? '');
  });
  container.addEventListener('change', (e) => {
    const id = e.target instanceof Element ? e.target.id : '';
    if (id === 'signin-oidc-preset') applyOidcPreset();
    if (id === 'signin-proxy-preset') applyProxyPreset();
  });
}

// --- BRANDING ---

/** The picture limits of `app.branding`, in bytes. */
const BRAND_LIMITS: Record<string, number> = { logo: 1_000_000, wallpaper: 8_000_000 };
const BRAND_DEFAULT_ACCENT = '#8b7cf6';
const BRAND_PROJECT_URL = 'https://github.com/selkies-project/sealskin';

/** A link the home page shows beside the applications. */
type BrandLink = Fields & { name: string; url: string; icon: string; open: string };

/** A brand in the form: the record's fields and, per picture, a data URL to upload, `null` to remove, or `undefined` to keep. */
type BrandDraft = Fields & {
  hosts: unknown[];
  groups: unknown[];
  name: string;
  logo_link: string;
  accent: string;
  wallpaper_fit: string;
  wallpaper_blur: number;
  wallpaper_dim: number;
  wallpaper_forced: boolean;
  links: BrandLink[];
  /** The companion apps' links, each `client`, `url`, and `enabled`. */
  apps: Fields[];
  pictures: Record<string, string | null | undefined>;
};

/** A brand as saved, with its draft. */
interface Brand {
  saved: Fields;
  draft: BrandDraft;
}

/** The brand as saved, and the draft being edited. */
let brandSaved: Fields | null = null;
let brandDraft: BrandDraft | null = null;

/**
 * The brand in the form.
 * @returns Its saved view and its draft.
 * @throws Error Before the brands are read.
 */
function brandShown(): Brand {
  if (!brandSaved || !brandDraft) throw new Error('The brands have not been read.');
  return { saved: brandSaved, draft: brandDraft };
}

/**
 * The accent palette the stylesheets take from one color, as `app.branding.accent_css` derives it
 * on the server; the mock paints it before the brand is saved.
 * @param accent `#rrggbb`
 * @returns CSS variables.
 */
function accentVars(accent: string): Record<string, string | undefined> {
  const rgb = [1, 3, 5].map((at) => Number.parseInt(accent.slice(at, at + 2), 16));
  const hex = (channels: number[]): string => `#${channels.map((c) => Math.max(0, Math.min(255, Math.round(c))).toString(16).padStart(2, '0')).join('')}`;
  const mix = (other: number[], amount: number): string => hex(rgb.map((c, i) => c + (other[i] - c) * amount));
  const linear = (c: number): number => ((c /= 255) <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
  const light = 0.2126 * linear(rgb[0]) + 0.7152 * linear(rgb[1]) + 0.0722 * linear(rgb[2]) > 0.45;
  const white = [255, 255, 255];
  return {
    '--accent-primary': accent,
    '--accent-primary-hover': mix(white, 0.1),
    '--accent-text': mix(white, 0.35),
    '--accent-text-strong': mix(white, 0.5),
    '--accent-contrast': light ? '#0d1117' : '#ffffff',
    '--accent-soft': `rgba(${rgb.join(', ')}, 0.14)`,
    '--accent-border': `rgba(${rgb.join(', ')}, 0.5)`,
    '--accent-glow': `rgba(${rgb.join(', ')}, 0.35)`,
    '--accent-gradient': `linear-gradient(135deg, ${accent} 0%, ${mix([0, 0, 0], 0.18)} 100%)`,
    '--brand-from': mix(white, 0.25),
    '--brand-to': accent,
  };
}

/**
 * The address a draft picture shows at: the pending upload, the saved picture, or nothing.
 * @param kind `logo` or `wallpaper`.
 * @returns The address, or empty.
 */
function brandPicture(kind: string): string {
  const { saved, draft } = brandShown();
  const pending = draft.pictures[kind];
  if (pending === null) return '';
  if (pending) return pending;
  const url = stringOr(fields(saved[kind]).url);
  return saved[kind] && url !== undefined ? apiUrl(url) : '';
}

/** Every brand as saved, the brand itself first and then its variants, each with the draft being edited. */
let brandAll: Brand[] = [];
let brandAt = 0;

/**
 * A draft of a brand from its saved view: the record's fields, and no pictures pending.
 * @param saved The brand as the server shows it.
 * @returns The draft.
 */
function brandDraftOf(saved: Fields): BrandDraft {
  const record = { ...saved };
  ['logo', 'wallpaper', 'is_default', 'variants'].forEach((key) => delete record[key]);
  const text = (value: unknown): string => stringOr(value) ?? '';
  return {
    ...record,
    hosts: [...listOf(record.hosts)],
    groups: [...listOf(record.groups)],
    name: text(record.name),
    logo_link: text(record.logo_link),
    accent: text(record.accent),
    wallpaper_fit: text(record.wallpaper_fit),
    wallpaper_blur: Number(record.wallpaper_blur),
    wallpaper_dim: Number(record.wallpaper_dim),
    wallpaper_forced: Boolean(record.wallpaper_forced),
    links: recordsOf(record.links).map((link) => ({ ...link, name: text(link.name), url: text(link.url), icon: text(link.icon), open: text(link.open) })),
    apps: recordsOf(record.apps).map((app) => ({ ...app })),
    pictures: {},
  };
}

/**
 * Show one of the brands in the form: the brand itself, or a variant for certain host names or groups.
 * @param at Its place in `brandAll`.
 */
function showBrand(at: number): void {
  brandAt = Math.min(Math.max(0, at), brandAll.length - 1);
  const { saved, draft } = brandAll[brandAt];
  brandSaved = saved;
  brandDraft = draft;
  const variant = brandAt > 0;
  $('brand-which').innerHTML = brandAll.map((brand, index) => `<option value="${index}"${index === brandAt ? ' selected' : ''}>${escapeHtml(index ? (brand.draft.label || brand.draft.name) : t('options.branding.everyone'))}</option>`).join('');
  queryAll(document, '.brand-variant-only').forEach((field) => { field.hidden = !variant; });
  $('brand-remove').hidden = !variant;
  // The companion apps' links are the deployment's, whichever brand a page wears.
  $('brand-apps-block').hidden = variant;
  $('brand-label', 'input').value = inputText(draft.label || '');
  $('brand-hosts', 'input').value = draft.hosts.join(', ');
  $('brand-groups', 'input').value = draft.groups.join(', ');
  $('brand-name', 'input').value = draft.name;
  $('brand-logo-link', 'input').value = draft.logo_link;
  renderBrandApps();
  $('brand-wallpaper-fit', 'select').value = draft.wallpaper_fit;
  $('brand-wallpaper-blur', 'input').value = String(draft.wallpaper_blur);
  $('brand-wallpaper-dim', 'input').value = String(draft.wallpaper_dim);
  $('brand-wallpaper-forced', 'input').checked = draft.wallpaper_forced;
  showAccentControls();
  renderBrandLinks();
  renderBrandingPreview();
}

async function loadBranding(): Promise<void> {
  let saved;
  try {
    saved = await secureFetch('/api/admin/branding', { method: 'GET' });
  } catch (error) {
    displayStatus(t('options.branding.saveFailed', { error: messageOf(error) }), true);
    return;
  }
  brandAll = recordsOf(saved).map((brand) => ({ saved: brand, draft: brandDraftOf(brand) }));
  showBrand(brandAt);
}

/** Start a brand for certain host names or groups from the brand itself, whose pictures stand in until it has its own. */
function addBrand(): void {
  const { saved, draft } = brandAll[0];
  const id = `b${Array.from(crypto.getRandomValues(new Uint8Array(6)), (byte) => byte.toString(36)).join('').slice(0, 10)}`;
  brandAll.push({ saved: { ...saved }, draft: { ...brandDraftOf({ ...saved, ...draft, links: draft.links }), id, label: t('options.branding.newBrand'), hosts: [], groups: [], pictures: {} } });
  showBrand(brandAll.length - 1);
}

function showAccentControls(): void {
  const accent = brandShown().draft.accent || '';
  $('brand-accent', 'input').value = accent || BRAND_DEFAULT_ACCENT;
  $('brand-accent-text', 'input').value = accent;
  $('brand-accent-clear').hidden = !accent;
}

/** Draw the links table from the draft; what is typed goes back into the draft on input. */
/** The companion apps' links: one row per app, with its address and whether it is shown. */
function renderBrandApps(): void {
  const tbody = query(document, '#brand-apps-table tbody');
  tbody.innerHTML = brandShown().draft.apps.map((app, at) => `
      <tr data-app="${at}">
        <td><span class="brand-app-name">${escapeHtml(t(`options.users.clients.${String(app.client)}`))}</span></td>
        <td><input type="url" data-field="url" maxlength="2000" value="${escapeHtml(app.url)}" placeholder="https://" aria-label="${escapeHtml(t(`options.users.clients.${String(app.client)}`))}"></td>
        <td class="actions-cell"><input type="checkbox" data-field="enabled"${app.enabled ? ' checked' : ''} aria-label="${escapeHtml(t('options.branding.appShow'))}"></td>
      </tr>`).join('');
}

function renderBrandLinks(): void {
  const tbody = query(document, '#brand-links-table tbody');
  const { links } = brandShown().draft;
  if (!links.length) {
    tbody.innerHTML = `<tr><td colspan="5" class="empty">${escapeHtml(t('options.branding.noLinks'))}</td></tr>`;
    return;
  }
  tbody.innerHTML = links.map((link, at) => `
    <tr data-at="${at}">
        <td><input type="text" aria-label="${escapeHtml(t('options.branding.linkName'))}" data-field="name" maxlength="60" value="${escapeHtml(link.name)}" placeholder="${escapeHtml(t('options.branding.linkName'))}"></td>
        <td><input type="url" aria-label="${escapeHtml(t('options.branding.linkUrl'))}" data-field="url" maxlength="2000" value="${escapeHtml(link.url)}" placeholder="https://"></td>
        <td><input type="text" aria-label="${escapeHtml(t('options.branding.linkIcon'))}" data-field="icon" maxlength="300" value="${escapeHtml(link.icon || '')}" placeholder="fa-link"></td>
        <td><select data-field="open" aria-label="${escapeHtml(t('options.branding.linkOpen'))}">
            <option value="tab"${link.open !== 'isolated' ? ' selected' : ''}>${escapeHtml(t('options.branding.openTab'))}</option>
            <option value="isolated"${link.open === 'isolated' ? ' selected' : ''}>${escapeHtml(t('options.branding.openIsolated'))}</option>
        </select></td>
        <td class="actions-cell">
            <button type="button" class="secondary" data-move="-1" title="${escapeHtml(t('web.home.moveEarlier'))}"${at === 0 ? ' disabled' : ''}><i class="fas fa-arrow-up"></i></button>
            <button type="button" class="secondary" data-move="1" title="${escapeHtml(t('web.home.moveLater'))}"${at === links.length - 1 ? ' disabled' : ''}><i class="fas fa-arrow-down"></i></button>
            <button type="button" class="danger" data-remove title="${escapeHtml(t('common.delete'))}"><i class="fas fa-trash"></i></button>
        </td>
    </tr>`).join('');
}

/**
 * A tile of the mock, for an application or a link.
 * @param name What the tile says.
 * @param picture The tile's picture, as markup.
 * @returns The tile's markup.
 */
function mockTile(name: unknown, picture: string): string {
  return `<div class="mock-tile">${picture}<span class="name">${escapeHtml(name)}</span></div>`;
}

/** Paint the mock from the draft: title and favicon, rail logo, accent, wallpaper, links, and the customize button. */
function renderBrandingPreview(): void {
  if (!brandSaved || !brandDraft) return;
  const saved = brandSaved;
  const draft = brandDraft;
  const mock = $('brand-mock');
  const logo = brandPicture('logo') || 'icons/icon128.png';
  const wallpaper = brandPicture('wallpaper');
  const name = draft.name.trim() || 'SealSkin';
  $('mock-title').textContent = name;
  $('mock-favicon', 'img').src = logo;
  $('mock-logo', 'img').src = logo;
  $('brand-logo-preview', 'img').src = logo;
  $('brand-wallpaper-preview').style.backgroundImage = wallpaper ? `url("${wallpaper}")` : '';
  query(document, '[data-clear="logo"]').hidden = !brandPicture('logo');
  query(document, '[data-clear="wallpaper"]').hidden = !wallpaper;
  queryAll(document, '[data-wallpaper-only]').forEach((field) => { field.hidden = !wallpaper; });
  $('brand-wallpaper-blur-value', 'output').value = `${draft.wallpaper_blur}px`;
  $('brand-wallpaper-dim-value', 'output').value = `${draft.wallpaper_dim}%`;

  const vars = draft.accent ? accentVars(draft.accent) : {};
  ['--accent-primary', '--accent-primary-hover', '--accent-text', '--accent-text-strong', '--accent-contrast', '--accent-soft', '--accent-border', '--accent-glow', '--accent-gradient', '--brand-from', '--brand-to']
    .forEach((variable) => {
      const value = vars[variable];
      if (value) mock.style.setProperty(variable, value); else mock.style.removeProperty(variable);
    });

  const backdrop = $('mock-backdrop');
  backdrop.className = `mock-backdrop${wallpaper ? ` picture fit-${draft.wallpaper_fit}` : ''}`;
  backdrop.style.backgroundImage = wallpaper ? `url("${wallpaper}")` : '';
  backdrop.style.setProperty('--bg-blur', `${wallpaper ? draft.wallpaper_blur : 0}px`);
  backdrop.style.setProperty('--bg-dim', String(wallpaper ? draft.wallpaper_dim / 100 : 0));
  backdrop.parentElement?.classList.toggle('has-picture', Boolean(wallpaper));
  $('mock-customize').hidden = Boolean(wallpaper && draft.wallpaper_forced);

  const links = draft.links.filter((link) => link.name.trim());
  $('mock-links-section').hidden = links.length === 0;
  $('mock-links').innerHTML = links.map((link) => {
    const icon = link.icon.trim();
    // A web address is shown through the server's copy, which exists once the link is saved; nothing loads from elsewhere.
    const known = icon.startsWith('https://') ? recordsOf(saved.links).find((other) => other.icon === icon && other.image) : null;
    const picture = known
      ? `<img src="${escapeHtml(apiUrl(known.image))}" alt="">`
      : `<i class="${escapeHtml(icon && !icon.startsWith('https://') ? (icon.includes(' ') ? icon : `fas ${icon}`) : 'fas fa-link')}"></i>`;
    return mockTile(link.name, picture);
  }).join('');

  const apps = adminData.installedApps.slice(0, 8);
  const tiles = $('mock-apps');
  tiles.innerHTML = apps.length
    ? apps.map((app) => mockTile(app.name, `<img data-logo-src="${escapeHtml(app.logo || '')}" src="${escapeHtml(logo)}" alt="">`)).join('')
    : Array.from({ length: 6 }, () => `<div class="mock-tile bone"><img src="${escapeHtml(logo)}" alt=""><span class="name"></span></div>`).join('');
  if (apps.length) hydrateLogos(tiles);
}

/**
 * A picked picture as a data URL small enough for its kind: as it is when
 * it fits, otherwise scaled down and re-encoded as JPEG until it does.
 * @param file The picture.
 * @param kind `logo` or `wallpaper`.
 * @returns The data URL.
 * @throws Error Where the file is no picture, or no size of it fits.
 */
async function brandPictureData(file: File, kind: string): Promise<string> {
  if (!['image/png', 'image/jpeg', 'image/webp'].includes(file.type)) throw new Error(t('options.branding.notAPicture'));
  const limit = BRAND_LIMITS[kind];
  const asDataUrl = (blob: Blob): Promise<string> => new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(typeof reader.result === 'string' ? reader.result : '');
    reader.onerror = () => reject(reader.error ?? new Error('The picture could not be read.'));
    reader.readAsDataURL(blob);
  });
  if (file.size <= limit) return asDataUrl(file);
  const bitmap = await createImageBitmap(file);
  const canvas = document.createElement('canvas');
  for (const edge of [2560, 1920, 1280]) {
    const scale = Math.min(1, edge / Math.max(bitmap.width, bitmap.height));
    canvas.width = Math.round(bitmap.width * scale);
    canvas.height = Math.round(bitmap.height * scale);
    canvas.getContext('2d')?.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
    for (const quality of [0.85, 0.7]) {
      const data = canvas.toDataURL('image/jpeg', quality);
      // A data URL carries four characters for every three bytes.
      if (data.length * 0.75 <= limit) {
        bitmap.close();
        return data;
      }
    }
  }
  bitmap.close();
  throw new Error(t('options.branding.pictureTooLarge'));
}

/**
 * Whether the accent and the links typed can be saved as they stand: what the draft does not take is shown, not left out.
 * @returns False where the browser now asks for something.
 */
function brandingValid(): boolean {
  const asked: Control[] = [$('brand-accent-text', 'input')];
  queryAll(document, '#brand-links-table tr[data-at]').forEach((row) => {
    const [name, url] = ['name', 'url'].map((field) => query(row, `[data-field="${field}"]`, 'input'));
    // An empty row is no link; half of one is not finished.
    name.required = url.value.trim() !== '';
    url.required = name.value.trim() !== '';
    asked.push(name, url);
  });
  return asked.every((control) => control.reportValidity());
}

async function saveBranding(): Promise<void> {
  if (!brandingValid()) return;
  const button = $('branding-save-btn', 'button');
  button.disabled = true;
  try {
    // The record is the brand itself with its variants; each brand's pictures go up after it, under the brand's id.
    const clean = (draft: BrandDraft): Fields => {
      const record: Fields = { ...draft };
      delete record.pictures;
      return {
        ...record,
        name: draft.name.trim() || 'SealSkin',
        links: draft.links.filter((link) => link.name.trim() && link.url.trim()).map((link) => ({ ...link, name: link.name.trim(), url: link.url.trim(), icon: link.icon.trim() })),
      };
    };
    const [own, ...variants] = brandAll.map((brand) => clean(brand.draft));
    ['id', 'label', 'hosts', 'groups'].forEach((key) => delete own[key]);
    const record = {
      ...own,
      variants: variants.map((variant) => {
        const copy = { ...variant };
        delete copy.apps;
        return { ...copy, label: String(variant.label || '').trim() || variant.name };
      }),
    };
    await secureFetch('/api/admin/branding', { method: 'PUT', body: JSON.stringify(record) });
    for (const [index, { draft }] of brandAll.entries()) {
      const which = index ? `?brand=${encodeURIComponent(String(draft.id))}` : '';
      for (const kind of Object.keys(BRAND_LIMITS)) {
        const picture = draft.pictures[kind];
        if (picture === null) await secureFetch(`/api/admin/branding/${kind}${which}`, { method: 'DELETE' });
        else if (picture) await secureFetch(`/api/admin/branding/${kind}${which}`, { method: 'POST', body: JSON.stringify({ data: picture.split(',')[1] }) });
      }
    }
    displayStatus(t('options.branding.saved'));
    await loadBranding();
  } catch (error) {
    displayStatus(t('options.branding.saveFailed', { error: messageOf(error) }), true);
  }
  button.disabled = false;
}

async function resetBranding(): Promise<void> {
  const reset = await confirmDialog(t, {
    title: t('options.branding.reset'),
    message: t('options.branding.resetConfirm'),
    confirm: t('options.branding.reset'),
    danger: true,
  });
  if (!reset) return;
  try {
    await secureFetch('/api/admin/branding', { method: 'DELETE' });
    displayStatus(t('options.branding.resetDone'));
    brandAt = 0;
    await loadBranding();
  } catch (error) {
    displayStatus(t('options.branding.saveFailed', { error: messageOf(error) }), true);
  }
}

function bindBrandingEvents(): void {
  const form = $('branding-form', 'form');
  const which = $('brand-which', 'select');
  const accentInput = $('brand-accent', 'input');
  const accentText = $('brand-accent-text', 'input');
  form.addEventListener('submit', (event) => event.preventDefault());
  $('branding-save-btn').addEventListener('click', saveBranding);
  $('branding-reset-btn').addEventListener('click', resetBranding);
  // What is not finished is asked about while its brand is in the form: the save takes them all.
  which.addEventListener('change', () => {
    if (brandingValid()) showBrand(Number(which.value));
    else which.value = String(brandAt);
  });
  $('brand-add').addEventListener('click', () => { if (brandingValid()) addBrand(); });
  $('brand-remove').addEventListener('click', () => {
    if (brandAt > 0) brandAll.splice(brandAt, 1);
    showBrand(brandAt - 1);
  });

  // Every field repaints the mock as it changes.
  const take = (): void => {
    const { draft } = brandShown();
    draft.name = $('brand-name', 'input').value;
    if (brandAt > 0) {
      const names = (id: string): string[] => $(id, 'input').value.split(',').map((name) => name.trim()).filter(Boolean);
      Object.assign(draft, { label: $('brand-label', 'input').value, hosts: names('brand-hosts'), groups: names('brand-groups') });
    }
    draft.logo_link = $('brand-logo-link', 'input').value.trim();
    draft.wallpaper_fit = $('brand-wallpaper-fit', 'select').value;
    draft.wallpaper_blur = Number($('brand-wallpaper-blur', 'input').value);
    draft.wallpaper_dim = Number($('brand-wallpaper-dim', 'input').value);
    draft.wallpaper_forced = $('brand-wallpaper-forced', 'input').checked;
    renderBrandingPreview();
  };
  form.addEventListener('input', (event) => {
    const { target } = event;
    const { draft } = brandShown();
    if (closestTo(event, '#brand-apps-table')) {
      const app = draft.apps[Number(closestTo(event, 'tr[data-app]')?.dataset.app)];
      if (app && isControl(target) && target.dataset.field === 'url') app.url = target.value.trim();
      return;
    }
    if (closestTo(event, '#brand-links-table')) {
      const link = draft.links[Number(closestTo(event, 'tr[data-at]')?.dataset.at)];
      if (link && isControl(target) && target.dataset.field) link[target.dataset.field] = target.value;
      renderBrandingPreview();
      return;
    }
    if (target === accentInput) {
      draft.accent = accentInput.value.toLowerCase();
      showAccentControls();
    } else if (target === accentText) {
      const typed = accentText.value.trim().toLowerCase();
      if (/^#[0-9a-f]{6}$/.test(typed)) draft.accent = typed;
      else if (!typed) draft.accent = '';
      else return;
      accentInput.value = draft.accent || BRAND_DEFAULT_ACCENT;
      $('brand-accent-clear').hidden = !draft.accent;
    }
    take();
  });
  form.addEventListener('change', (event) => {
    const { target } = event;
    const { draft } = brandShown();
    if (closestTo(event, '#brand-apps-table')) {
      const app = draft.apps[Number(closestTo(event, 'tr[data-app]')?.dataset.app)];
      if (app && isTag(target, 'input') && target.dataset.field === 'enabled') app.enabled = target.checked;
      return;
    }
    if (closestTo(event, '#brand-links-table select')) {
      draft.links[Number(closestTo(event, 'tr[data-at]')?.dataset.at)].open = isControl(target) ? target.value : '';
      renderBrandingPreview();
      return;
    }
    if ((isTag(target, 'input') && target.type === 'file') || target === which) return;
    take();
  });
  $('brand-accent-clear').addEventListener('click', () => {
    brandShown().draft.accent = '';
    showAccentControls();
    renderBrandingPreview();
  });
  $('brand-logo-link', 'input').placeholder = BRAND_PROJECT_URL;

  form.addEventListener('click', (event) => {
    const pick = closestTo(event, 'button[data-pick]');
    if (pick) {
      $(`brand-${String(pick.dataset.pick)}-file`).click();
      return;
    }
    const clear = closestTo(event, 'button[data-clear]');
    if (clear) {
      const { saved, draft } = brandShown();
      const kind = clear.dataset.clear ?? '';
      draft.pictures[kind] = saved[kind] ? null : undefined;
      renderBrandingPreview();
      return;
    }
    const row = closestTo(event, 'tr[data-at]');
    if (!row) return;
    const { draft } = brandShown();
    const at = Number(row.dataset.at);
    const move = closestTo(event, 'button[data-move]');
    if (move) {
      const to = at + Number(move.dataset.move);
      if (to < 0 || to >= draft.links.length) return;
      [draft.links[at], draft.links[to]] = [draft.links[to], draft.links[at]];
    } else if (closestTo(event, 'button[data-remove]')) {
      draft.links.splice(at, 1);
    } else {
      return;
    }
    renderBrandLinks();
    renderBrandingPreview();
  });
  $('brand-add-link').addEventListener('click', () => {
    brandShown().draft.links.push({ name: '', url: '', icon: '', open: 'tab' });
    renderBrandLinks();
    const rows = queryAll(document, '#brand-links-table tbody tr');
    rows[rows.length - 1].querySelector('input')?.focus();
  });
  Object.keys(BRAND_LIMITS).forEach((kind) => {
    const input = $(`brand-${kind}-file`, 'input');
    input.addEventListener('change', async () => {
      const file = input.files?.[0];
      input.value = '';
      if (!file) return;
      try {
        brandShown().draft.pictures[kind] = await brandPictureData(file, kind);
        renderBrandingPreview();
      } catch (error) {
        displayStatus(String(messageOf(error)), true);
      }
    });
  });
}

// --- AUDIT LOG ---

// What every audit event carries, shown in columns of their own.
const AUDIT_COLUMNS = ['time', 'node', 'event', 'user'];
const AUDIT_EXPORT_PAGE = 5000;
const AUDIT_SEARCH_DELAY_MS = 300;
let auditOffset = 0;

const utcDay = (daysAgo = 0): string => new Date(Date.now() - daysAgo * 86400000).toISOString().slice(0, 10);
const auditDetails = (entry: Fields, separator: string): string => Object.entries(entry)
  .filter(([key, value]) => !AUDIT_COLUMNS.includes(key) && value !== null && value !== '')
  .map(([key, value]) => `${key}=${typeof value === 'object' ? JSON.stringify(value) : String(value)}`)
  .join(separator);

/**
 * The search and range of the audit controls as query parameters, and a name for the range.
 * @returns The parameters, and the range's name for a file.
 */
function auditQuery(): { query: URLSearchParams; label: string } {
  const range = $('audit-range', 'select').value || 'today';
  const query = new URLSearchParams();
  let label = utcDay();
  if (range.startsWith('day:')) {
    label = range.slice(4);
    query.set('day', label);
  } else if (range.startsWith('last:')) {
    const days = Number(range.slice(5));
    query.set('since', utcDay(days - 1));
    label = `last-${days}-days`;
  }
  const words = $('audit-search', 'input').value.trim();
  if (words) query.set('q', words);
  return { query, label };
}

function renderAuditRanges(days: unknown): void {
  const select = $('audit-range', 'select');
  const current = select.value || 'today';
  const listed = [...new Set([...listOf(days), ...(current.startsWith('day:') ? [current.slice(4)] : [])])].map(String).sort(byCodeUnits).reverse();
  select.innerHTML = `
        <option value="today">${escapeHtml(t('options.audit.today'))}</option>
        <option value="last:7">${escapeHtml(t('options.audit.last7'))}</option>
        <option value="last:30">${escapeHtml(t('options.audit.last30'))}</option>
        ${listed.length ? `<optgroup label="${escapeHtml(t('options.audit.oneDay'))}">${listed.map((day) => `<option value="day:${escapeHtml(day)}">${escapeHtml(day)}</option>`).join('')}</optgroup>` : ''}`;
  select.value = current;
}

const auditAsked = latest();

async function refreshAudit(): Promise<void> {
  const isLast = auditAsked();
  const tbody = query(document, '#audit-table tbody');
  const pager = $('audit-pagination');
  const limit = Number($('audit-page-size', 'select').value);
  const message = (text: string): HTMLTableRowElement => {
    const row = document.createElement('tr');
    const cell = row.insertCell();
    row.className = 'empty-row';
    cell.colSpan = 5;
    cell.style.cssText = 'text-align:center; padding: 2rem;';
    cell.textContent = text;
    return row;
  };
  const { query: search } = auditQuery();
  search.set('offset', String(auditOffset));
  search.set('limit', String(limit));
  try {
    const answer = fields(await secureFetch(`/api/admin/cluster/audit?${search.toString()}`, { method: 'GET' }));
    if (clustered && !clusterData) clusterData = await secureFetch('/api/admin/cluster', { method: 'GET' }).then(adminClusterOf, () => null);
    if (!isLast()) return;
    const events = recordsOf(answer.events);
    const total = Number(answer.total);
    renderAuditRanges(answer.days);
    const nodeNames = new Map((clusterData?.nodes ?? []).map((node) => [node.id, nodeLabel(node)]));
    if (!events.length) tbody.replaceChildren(message(t('options.audit.none')));
    else tbody.innerHTML = events.map((entry) => {
      const at = new Date(String(entry.time));
      return `
            <tr>
                <td title="${escapeHtml(entry.time)}">${escapeHtml(Number.isNaN(at.getTime()) ? entry.time : at.toLocaleString())}</td>
                <td>${escapeHtml(nodeNames.get(String(entry.node)) || entry.node || '')}</td>
                <td>${escapeHtml(entry.event)}</td>
                <td>${escapeHtml(entry.user || '')}</td>
                <td class="audit-details">${escapeHtml(auditDetails(entry, ' '))}</td>
            </tr>`;
    }).join('');
    pager.innerHTML = `
        <button class="secondary" data-page="prev" ${auditOffset === 0 ? 'disabled' : ''}>&laquo; ${t('common.previous')}</button>
        <span class="page-info">${escapeHtml(t('options.audit.shown', { from: total ? auditOffset + 1 : 0, to: auditOffset + events.length, total }))}</span>
        <button class="secondary" data-page="next" ${auditOffset + events.length >= total ? 'disabled' : ''}>${t('common.next')} &raquo;</button>`;
  } catch (error) {
    if (!isLast()) return;
    tbody.replaceChildren(message(String(messageOf(error))));
    pager.innerHTML = '';
  }
}

// A cell a spreadsheet would run as a formula is kept as text.
const csvCell = (value: unknown): string => {
  const text = String(value ?? '');
  return `"${(/^[=+\-@\t\r]/.test(text) ? `'${text}` : text).replace(/"/g, '""')}"`;
};

/**
 * Download every event of the current search and range, a page at a time, as CSV or JSON.
 * @param format `csv` or `json`.
 * @param button The button that asked, held while the events are read.
 */
async function exportAudit(format: string, button: HTMLButtonElement): Promise<void> {
  const { query: search, label } = auditQuery();
  button.disabled = true;
  try {
    const all: Fields[] = [];
    for (let total = Infinity; all.length < total;) {
      search.set('offset', String(all.length));
      search.set('limit', String(AUDIT_EXPORT_PAGE));
      const page = fields(await secureFetch(`/api/admin/cluster/audit?${search.toString()}`, { method: 'GET' }));
      const events = recordsOf(page.events);
      total = Number(page.total);
      if (!events.length) break;
      all.push(...events);
    }
    const text = format === 'json'
      ? JSON.stringify(all, null, 2)
      : [[...AUDIT_COLUMNS, 'details'].map(csvCell).join(','),
        ...all.map((entry) => [...AUDIT_COLUMNS.map((column) => entry[column]), auditDetails(entry, '; ')].map(csvCell).join(','))].join('\r\n');
    const blob = new Blob([text], { type: format === 'json' ? 'application/json' : 'text/csv' });
    const filename = `sealskin-audit-${label}.${format}`;
    // The mobile app saves through its native file plugin; a browser downloads.
    if (info.capabilities && info.capabilities.nativeFileOpen) await bridge.saveBlob(blob, filename);
    else downloadBlob(blob, filename);
    displayStatus(t('options.audit.exported', { count: all.length }));
  } catch (error) {
    displayStatus(String(messageOf(error)), true);
  }
  button.disabled = false;
}

function bindAuditEvents(): void {
  const reload = (): void => {
    auditOffset = 0;
    void refreshAudit();
  };
  let timer: ReturnType<typeof setTimeout> | undefined;
  $('audit-search').addEventListener('input', () => {
    clearTimeout(timer);
    timer = setTimeout(reload, AUDIT_SEARCH_DELAY_MS);
  });
  $('audit-range').addEventListener('change', reload);
  $('audit-page-size').addEventListener('change', reload);
  $('audit-refresh').addEventListener('click', refreshAudit);
  $('audit-pagination').addEventListener('click', (e) => {
    const button = closestTo(e, 'button[data-page]');
    if (!button) return;
    // A page is turned once: the next click counts from the page this one brings.
    queryAll($('audit-pagination'), 'button', 'button').forEach((other) => { other.disabled = true; });
    const size = Number($('audit-page-size', 'select').value);
    auditOffset = Math.max(0, auditOffset + (button.dataset.page === 'next' ? size : -size));
    void refreshAudit().then(() => {
      if (document.activeElement && document.activeElement !== document.body) return;
      const usable = queryAll($('audit-pagination'), 'button', 'button').filter((other) => !other.disabled);
      (usable.find((other) => other.dataset.page === button.dataset.page) ?? usable[0])?.focus({ preventScroll: true });
    });
  });
  queryAll(document, '.audit-export', 'button').forEach((button) => button.addEventListener('click', () => exportAudit(String(button.dataset.format), button)));
}

// --- TABLES ---

/** The lists the page pages through, each named as its list in `AdminData`. */
type TableName = 'users' | 'groups' | 'admins' | 'installedApps' | 'availableApps' | 'prootCatalogs' | 'vpnProfiles';
/** The lists drawn as tables of their own. */
type DrawnTable = Exclude<TableName, 'availableApps'>;

/** How a table draws: its body, what a search matches, and a row's markup. */
interface TableConfig {
  tbody: HTMLElement;
  filter: (item: Fields, term: string) => boolean;
  /** A row; an installed application's also says how deep it sits, how many are built on it, and whether they show. */
  row: (item: Fields, depth?: number, kids?: number, open?: boolean) => string;
}

const shortKey = (pem: unknown): string => escapeHtml(String(pem).replace(/-----(BEGIN|END) PUBLIC KEY-----/g, '').replace(/\s/g, ''));
const lower = (value: unknown): string => String(value).toLowerCase();

const tableRenderConfig: Record<DrawnTable, TableConfig> = {
  admins: {
    tbody: query(document, '#admins-table tbody'),
    filter: (item, term) => lower(item.username).includes(term),
    row: (item) => {
      const username = escapeHtml(item.username);
      const pubkey = escapeHtml(item.public_key);
      return `
            <tr>
                <td>${username}</td>
                <td class="pubkey-cell" title="${pubkey}">
                    <div class="cell-wrapper">
                        <span class="key-text">${shortKey(item.public_key)}</span>
                        <button class="secondary copy-btn" data-pubkey="${pubkey}" title="${escapeHtml(t('common.copy'))}"><i class="fas fa-copy"></i></button>
                    </div>
                </td>
                <td class="actions-cell">
                    <div class="cell-wrapper">
                        <button class="secondary" data-adminname="${username}">${t('common.homes')}</button>
                        ${item.username !== 'admin' ? `<button class="danger" data-adminname="${username}">${t('common.delete')}</button>` : ''}
                    </div>
                </td>
            </tr>`;
    },
  },
  users: {
    tbody: query(document, '#users-table tbody'),
    filter: (item, term) => lower(item.username).includes(term) || memberships(fields(item.settings)).some((group) => group.toLowerCase().includes(term)),
    row: (item) => {
      const effectiveSettings = calculateEffectiveSettings(item);
      const homesDisabled = !effectiveSettings.persistent_storage;
      const username = escapeHtml(item.username);
      const pubkey = escapeHtml(item.public_key);
      // The server says who still waits: a held sign-in no group, admin group, or approval has let in.
      const waiting = item.held === true;
      const marks = (item.admin ? ` <span class="pill active">${escapeHtml(t('options.users.admin'))}</span>` : '')
        + (waiting ? ` <span class="pill off">${escapeHtml(t('options.users.awaitingGroup'))}</span>` : '');
      return `
                <tr>
                    <td>${username}</td>
                    <td>${escapeHtml(memberships(fields(item.settings)).join(', ')) || (waiting ? t('common.none') : DEFAULT_GROUP)}${marks}</td>
                    <td class="pubkey-cell" title="${pubkey}">
                        <div class="cell-wrapper">
                            <span class="key-text">${item.public_key ? shortKey(item.public_key) : t('options.users.signInOnly')}</span>
                            ${item.public_key ? `<button class="secondary copy-btn" data-pubkey="${pubkey}" title="${escapeHtml(t('common.copy'))}"><i class="fas fa-copy"></i></button>` : ''}
                        </div>
                    </td>
                    <td class="actions-cell">
                        <div class="cell-wrapper">
                            ${waiting ? `<button class="primary" data-action="approve" data-username="${username}">${t('options.users.approve')}</button>` : ''}
                            <button class="secondary" data-username="${username}" ${homesDisabled ? `disabled title="${t('options.users.homesDisabledTooltip')}"` : ''}>${t('common.homes')}</button>
                            <button class="secondary" data-action="keys" data-username="${username}">${t('options.users.keys')}</button>
                            <button class="warning" data-username="${username}">${t('common.edit')}</button>
                            <button class="danger" data-username="${username}">${t('common.delete')}</button>
                        </div>
                    </td>
                </tr>`;
    },
  },
  groups: {
    tbody: query(document, '#groups-table tbody'),
    filter: (item, term) => lower(item.name).includes(term),
    row: (item) => `
                <tr>
                    <td><bdi>${escapeHtml(item.name)}</bdi>${item.builtin ? ` <span class="pill active">${escapeHtml(t('options.groups.builtin'))}</span>` : ''}</td>
                    <td class="actions-cell">
                        ${item.builtin ? `<button class="secondary" data-groupname="${escapeHtml(item.name)}">${t('common.view')}</button>` : `<button class="warning" data-groupname="${escapeHtml(item.name)}">${t('common.edit')}</button>
                        <button class="danger" data-groupname="${escapeHtml(item.name)}">${t('common.delete')}</button>`}
                    </td>
                </tr>`,
  },
  prootCatalogs: {
    tbody: query(document, '#prootCatalogs-table tbody'),
    filter: (item, term) => lower(item.name).includes(term),
    row: (item) => {
      const id = escapeHtml(item.id);
      const auto = item.auto_update ? ` <small>(${t('options.prootApps.autoUpdateOn')})</small>` : '';
      return `
                <tr>
                    <td><bdi>${escapeHtml(item.name)}</bdi></td>
                    <td>${listOf(item.apps).length}${auto}</td>
                    <td>${prootStateHtml(item)}</td>
                    <td class="actions-cell">
                        <div class="cell-wrapper">
                            <button class="secondary" data-catalogid="${id}" data-action="update" title="${escapeHtml(t('options.prootApps.updateTitle'))}" ${item.state === 'syncing' ? 'disabled' : ''}>${t('options.prootApps.update')}</button>
                            <button class="warning" data-catalogid="${id}" data-action="edit">${t('common.edit')}</button>
                            <button class="danger" data-catalogid="${id}" data-action="delete">${t('common.delete')}</button>
                        </div>
                    </td>
                </tr>`;
    },
  },
  vpnProfiles: {
    tbody: query(document, '#vpnProfiles-table tbody'),
    filter: (item, term) => lower(item.name).includes(term),
    row: (item) => {
      const id = escapeHtml(item.id);
      const endpoints = listOf(item.endpoints);
      const publishedIds = listOf(item.published);
      const published = publishedIds.length ? ` <small>(${escapeHtml(t('options.vpn.publishedCount', { count: publishedIds.length, total: endpoints.length }))})</small>` : '';
      const credentials = item.needs_credentials && !item.has_credentials
        ? ` <small style="color: var(--color-danger);">${escapeHtml(t('options.vpn.credentialsMissing'))}</small>` : '';
      const tunnelList = recordsOf(item.tunnels);
      const tunnels = tunnelList.length
        ? tunnelList.map((tunnel) => escapeHtml(t('options.vpn.tunnel', { label: tunnel.label, node: tunnel.node, sessions: tunnel.sessions, state: tunnel.state }))).join('<br>')
        : `<span class="description">${escapeHtml(t('options.vpn.noTunnels'))}</span>`;
      return `
                <tr>
                    <td><bdi>${escapeHtml(item.name)}</bdi>${credentials}</td>
                    <td>${escapeHtml(t(`options.vpn.kinds.${String(item.kind)}`))}</td>
                    <td>${endpoints.length}${published}</td>
                    <td>${tunnels}</td>
                    <td class="actions-cell">
                        <div class="cell-wrapper">
                            <button class="warning" data-vpnid="${id}" data-action="edit">${t('common.edit')}</button>
                            <button class="danger" data-vpnid="${id}" data-action="delete">${t('common.delete')}</button>
                        </div>
                    </td>
                </tr>`;
    },
  },
  installedApps: {
    tbody: installedAppsTbody,
    filter: (item, term) => lower(item.name).includes(term) || lower(fields(item.provider_config).image).includes(term),
    row: (item, depth = 0, kids = 0, open = false) => {
      const sha = item.image_sha ? String(item.image_sha).substring(0, 12) : t('common.none');
      let versionInfoHtml;

      if (item.pull_status === 'pulling') {
        versionInfoHtml = `
                    <div class="spinner-small"></div>
                    <small>${t('options.installedApps.pulling')}</small>
                `;
      } else if (item.auto_update) {
        const checkedAt = item.last_checked_at ? `${t('common.checked')}: ${timeAgo(Number(item.last_checked_at), t)}` : `${t('common.checked')}: ${t('common.never')}`;
        versionInfoHtml = `
                    <span>${sha}</span>
                    <small>${checkedAt}</small>
                `;
      } else {
        versionInfoHtml = `
                    <div class="sha-and-button">
                        <span>${sha}</span>
                        ${!item.is_meta_app
                          ? `<button class="secondary check-update-btn" data-appid="${String(item.id)}" ${!item.image_sha ? `disabled title="${t('options.installedApps.notLocal')}"` : ''}>${escapeHtml(t('options.installedApps.check'))}</button>`
                          : ''}
                    </div>
                    <small>&nbsp;</small>
                `;
      }

      let kindIcon = '';
      if (item.baked) kindIcon = `<span class="pill tree-kind baked"><i class="fas fa-bread-slice"></i> ${escapeHtml(t('options.installedApps.isBaked'))}</span>`;
      else if (item.is_meta_app) kindIcon = `<span class="pill tree-kind lab" title="${escapeHtml(t('options.installedApps.isLaboratory'))}"><i class="fas fa-flask"></i> ${escapeHtml(t('options.installedApps.kindLab'))}</span>`;
      const policy = item.browser_policy ? adminData.browser_policies.find((entry) => entry.id === item.browser_policy) : undefined;
      if (policy) kindIcon += `<span class="pill tree-kind" title="${escapeHtml(t('options.modals.browserPolicyLabel'))}"><i class="fas fa-globe"></i> ${escapeHtml(policy.name)}</span>`;
      // An application with others built on it opens to show them under it.
      const toggle = kids
        ? `<button type="button" class="tree-toggle${open ? ' open' : ''}" data-tree="${escapeHtml(item.id)}" aria-expanded="${open}" title="${escapeHtml(t('options.installedApps.builtOnTitle'))}"><i class="fas fa-chevron-right"></i></button>`
        : '<span class="tree-toggle spacer"></span>';
      const count = kids
        ? `<button type="button" class="tree-count" data-tree="${escapeHtml(item.id)}"><i class="fas fa-layer-group"></i> ${escapeHtml(t('options.installedApps.builtOnCount', { count: kids }))}</button>`
        : '';
      const heldBy = listOf(item.held_by);

      return `
            <tr class="${depth ? 'tree-child' : ''}${kids && open ? ' tree-open' : ''}">
                <td><div class="tree-name" style="--depth: ${depth};">${depth ? '<span class="tree-branch"></span>' : ''}${toggle}<span><bdi>${escapeHtml(item.name)}</bdi></span>${kindIcon}${count}</div></td>
                <td>${escapeHtml(item.source)}</td>
                <td class="image-version-cell" title="${escapeHtml(fields(item.provider_config).image)}">
                    ${versionInfoHtml}
                </td>
                <td class="actions-cell">
                    <button class="warning" data-appid="${String(item.id)}">${t('common.edit')}</button>
                    <button class="danger" data-appid="${String(item.id)}" ${heldBy.length ? `disabled title="${escapeHtml(t('options.installedApps.heldBy', { names: heldBy.join(', ') }))}"` : ''}>${heldBy.length ? '<i class="fas fa-lock"></i> ' : ''}${t('common.delete')}</button>
                </td>
            </tr>`;
    },
  },
};

// The installed apps whose rows are open to show what is built on them.
const expandedApps = new Set<unknown>();

function renderTable(dataType: DrawnTable): void {
  const state = tableStates[dataType];
  const cfg = tableRenderConfig[dataType];
  const paginationEl = $(`${dataType}-pagination`);

  const searchTerm = state.searchTerm.toLowerCase();
  const sourceData = adminData[dataType];
  // Installed apps are a tree: a baked or laboratory app is listed under the app it is built on, and pages count the roots.
  const tree = dataType === 'installedApps';
  const known = new Set(sourceData.map((item) => item.id));
  const parentOf = (item: Fields): unknown => (tree && item.base_app_id && known.has(item.base_app_id) ? item.base_app_id : '');
  const kidsOf = (item: Fields): Fields[] => sourceData.filter((other) => parentOf(other) === item.id);
  const matches = (item: Fields): boolean => cfg.filter(item, searchTerm) || kidsOf(item).some(matches);
  const roots = tree ? sourceData.filter((item) => !parentOf(item)) : sourceData;
  const filteredData = searchTerm ? roots.filter(tree ? matches : (item) => cfg.filter(item, searchTerm)) : roots;
  const rows = (item: Fields, depth: number): string => {
    const kids = searchTerm ? kidsOf(item).filter(matches) : kidsOf(item);
    const open = kids.length > 0 && (Boolean(searchTerm) || expandedApps.has(item.id));
    return cfg.row(item, depth, kids.length, open) + (open ? kids.map((kid) => rows(kid, depth + 1)).join('') : '');
  };

  const itemsPerPage = dataType === 'installedApps' ? 10 : 5;
  const totalPages = Math.max(1, Math.ceil(filteredData.length / itemsPerPage));
  state.currentPage = Math.min(state.currentPage, totalPages);

  const startIndex = (state.currentPage - 1) * itemsPerPage;
  const paginatedData = filteredData.slice(startIndex, startIndex + itemsPerPage);

  if (paginatedData.length > 0) {
    keepFocus(cfg.tbody, () => { cfg.tbody.innerHTML = paginatedData.map((item) => (tree ? rows(item, 0) : cfg.row(item))).join(''); });
  } else {
    const colspan = cfg.tbody.closest('table')?.querySelectorAll('thead th').length;
    const placeholderKey = `options.placeholders.no${dataType.charAt(0).toUpperCase() + dataType.slice(1)}`;
    cfg.tbody.innerHTML = `<tr class="empty-row"><td colspan="${String(colspan)}" style="text-align:center; padding: 2rem;">${t(placeholderKey)}</td></tr>`;
  }

  const pages = `
        <button class="secondary" data-page="prev" ${state.currentPage === 1 ? 'disabled' : ''}>&laquo; ${t('common.previous')}</button>
        <span class="page-info">${t('common.page')} ${state.currentPage} ${t('common.of')} ${totalPages}</span>
        <button class="secondary" data-page="next" ${state.currentPage === totalPages ? 'disabled' : ''}>${t('common.next')} &raquo;</button>
    `;
  keepFocus(paginationEl, () => { paginationEl.innerHTML = pages; });
}

// --- USER AND GROUP SETTINGS ---

// Each switch with its label and the value that wins where a user's groups disagree.
const SETTING_SWITCHES: [string, string, boolean][] = [
  ['active', 'options.users.activeAccount', false],
  ['admin', 'options.users.admin', false],
  ['persistent_storage', 'options.users.allowStorage', false],
  ['public_sharing', 'options.users.allowPublicSharing', false],
  ['gpu', 'options.users.allowGpu', false],
  ['gpu_share', 'options.users.gpuShare', false],
  ['vpn', 'options.users.allowVpn', false],
  ['home_migration', 'options.users.homeMigration', false],
  ['edit_templates', 'options.users.allowEditTemplates', false],
  ['harden_container', 'options.users.hardenContainer', true],
  ['harden_openbox', 'options.users.hardenWm', true],
  ['application_keys', 'options.users.applicationKeys', false],
  ['application_key_follow_sign_in', 'options.users.appKeyFollowSignIn', true],
  ['dashboard_customize', 'options.users.dashboardCustomize', false],
  ['dashboard_links', 'options.users.dashboardLinks', false],
  ['dashboard_feeds', 'options.users.dashboardFeeds', false],
];
// Each limit with its label and whether the server takes a whole number.
const SETTING_LIMITS: [string, string, boolean][] = [
  ['session_limit', 'options.users.sessionLimitLabel', true],
  ['storage_limit', 'options.users.storageLimit', true],
  ['session_cpus', 'options.users.sessionCpus', false],
  ['session_memory_mb', 'options.users.sessionMemory', true],
  ['session_hours', 'options.users.sessionHours', false],
  ['session_idle_minutes', 'options.users.sessionIdleMinutes', false],
  ['allowance_hours', 'options.users.allowanceHours', false],
  ['application_key_days', 'options.users.appKeyDays', false],
  ['application_key_dormant_hours', 'options.users.appKeyDormantHours', false],
];
// The companion apps a key may be used from, as each names itself to the server.
const APP_KEY_CLIENTS = ['chrome', 'firefox', 'android', 'ios', 'other'];
const SETTING_LISTS: [string, string][] = [
  ['pools', 'options.users.pools'],
  ['pools_denied', 'options.users.poolsDenied'],
  ['sso_groups', 'options.groups.ssoGroups'],
];
const PERIODS = ['day', 'week', 'month'];
// What the server gives a user whose record leaves a setting out.
const USER_DEFAULTS: Fields = {
  active: true, admin: false, persistent_storage: true, public_sharing: false, gpu: true, gpu_share: true, vpn: true,
  home_migration: true, edit_templates: false, harden_container: false, harden_openbox: false,
  session_limit: -1, storage_limit: -1, session_cpus: -1, session_memory_mb: -1, session_hours: -1,
  session_idle_minutes: -1,
  allowance_hours: -1, allowance_period: 'month', groups: [], pools: [], pools_denied: [], proot_catalog: null,
  collaboration_profile: null,
  application_keys: true, application_key_clients: [...APP_KEY_CLIENTS], application_key_days: -1,
  application_key_dormant_hours: -1, application_key_follow_sign_in: false,
  dashboard_customize: true, dashboard_links: true, dashboard_feeds: true,
};
// The new-user form starts without a GPU, as it always has.
const NEW_USER_SETTINGS: Fields = { ...USER_DEFAULTS, gpu: false };
// The group a user in no other group is judged by: the server lists it with the default settings and no file.
const DEFAULT_GROUP = 'default';
// Names no group file holds: the default group's, the `all` of access lists, and the older spelling of no group.
const RESERVED_GROUPS = new Set([DEFAULT_GROUP, 'all', 'none']);

const splitList = (value: string): string[] => value.split(',').map((s) => s.trim()).filter(Boolean);

/**
 * An element of a settings form.
 * @param prefix The form: `newUser`, `editUser`, `newGroup`, or `editGroup`.
 * @param name The setting.
 * @param tag Its tag, lowercase, where the caller needs more than any element has.
 * @returns The element.
 */
function field(prefix: string, name: string): HTMLElement;
function field<K extends keyof HTMLElementTagNameMap>(prefix: string, name: string, tag: K): HTMLElementTagNameMap[K];
function field<K extends keyof HTMLElementTagNameMap>(prefix: string, name: string, tag?: K): HTMLElement {
  return tag === undefined ? $(`${prefix}-${name}`) : $(`${prefix}-${name}`, tag);
}

/**
 * The groups a user's settings name; records written before `groups` name one in `group`.
 * @param settings The user's settings.
 * @returns The groups, none of them reserved.
 */
function groupsOf(settings: Fields): string[] {
  const named = listOf(settings.groups).filter((name): name is string => typeof name === 'string' && !RESERVED_GROUPS.has(name));
  if (named.length) return named;
  const group = stringOr(settings.group);
  return group && !RESERVED_GROUPS.has(group) ? [group] : [];
}

/**
 * Build a settings form into `#<prefix>Settings`. A user's form holds a value
 * for every setting; a group's leaves each one unset until it is chosen.
 * @param prefix `newUser`, `editUser`, `newGroup`, or `editGroup`.
 * @param kind `user` or `group`.
 */
function buildSettingsForm(prefix: string, kind: string): void {
  const isGroup = kind === 'group';
  const notSet = escapeHtml(t('options.groups.notSet'));
  const id = (name: string): string => `${prefix}-${name}`;
  const row = (name: string, label: string, control: string, extra: { description?: string; kind?: string } = {}): string => fieldHtml({ id: id(name), label: t(label), control, ...extra });

  const limits = SETTING_LIMITS.map(([name, label, whole]) => row(name, label,
    `<input type="number" id="${id(name)}" step="${whole ? '1' : 'any'}" ${isGroup ? `placeholder="${notSet}"` : `value="${String(NEW_USER_SETTINGS[name])}"`}>`)).join('');
  const period = row('allowance_period', 'options.users.allowancePeriod', `<select id="${id('allowance_period')}">
                ${isGroup ? `<option value="" selected>${notSet}</option>` : ''}
                ${PERIODS.map((p) => `<option value="${p}"${!isGroup && p === NEW_USER_SETTINGS.allowance_period ? ' selected' : ''}>${escapeHtml(t(`options.periods.${p}`))}</option>`).join('')}
            </select>`);
  const lists = SETTING_LISTS.filter(([name]) => isGroup || name !== 'sso_groups').map(([name, label]) => row(name, label, `<input type="text" id="${id(name)}">`)).join('');
  const catalog = row('proot_catalog', 'options.users.prootCatalog',
    `<select id="${id('proot_catalog')}"><option value="">${isGroup ? notSet : escapeHtml(t('options.users.prootCatalogNone'))}</option></select>`,
    { description: t('options.users.prootCatalogHelp') });
  const profile = row('collaboration_profile', 'options.users.collaborationProfile',
    `<select id="${id('collaboration_profile')}"><option value="">${isGroup ? notSet : escapeHtml(t('options.users.collaborationProfileNone'))}</option></select>`,
    { description: t(isGroup ? 'options.groups.collaborationProfileHelp' : 'options.users.collaborationProfileHelp') });
  const switches = SETTING_SWITCHES.map(([name, label, restricting]) => (isGroup
    ? row(name, label, `<select id="${id(name)}">
                <option value="" selected>${notSet}</option>
                <option value="true">${escapeHtml(t(restricting ? 'options.groups.on' : 'options.groups.allow'))}</option>
                <option value="false">${escapeHtml(t(restricting ? 'options.groups.off' : 'options.groups.deny'))}</option>
            </select>`)
    : row(name, label, `<input type="checkbox" id="${id(name)}"${NEW_USER_SETTINGS[name] ? ' checked' : ''}>`, { kind: 'switch' }))).join('');
  // The apps that may use keys: a group leaves them alone until it names any.
  const clientBoxes = APP_KEY_CLIENTS.map((client) => `<label class="client-box"><input type="checkbox" id="${id(`application_key_clients-${client}`)}" value="${client}"${isGroup ? ' disabled' : ' checked'}> ${escapeHtml(t(`options.users.clients.${client}`))}</label>`).join('');
  const clients = row('application_key_clients', 'options.users.appKeyClients', `${isGroup ? `<select id="${id('application_key_clients')}" class="client-mode">
                <option value="" selected>${notSet}</option>
                <option value="set">${escapeHtml(t('options.groups.chosen'))}</option>
            </select>` : ''}<div class="client-boxes">${clientBoxes}</div>`, { description: t('options.users.appKeyClientsHelp') });
  const groups = isGroup ? '' : `<div class="field-list single">${fieldHtml({
    id: id('groups'),
    label: t('common.groups'),
    description: t('options.users.groupsHelp'),
    control: `<select id="${id('groups')}" multiple size="4"></select><p class="description" id="${id('provider_groups')}" style="display: none;"></p>`,
  })}</div>`;

  const host = $(`${prefix}Settings`);
  host.innerHTML = `
    <h5 class="field-group">${escapeHtml(t(isGroup ? 'options.groups.overrideTitle' : 'options.users.settingsTitle'))}</h5>
    <p class="description">${escapeHtml(t(isGroup ? 'options.groups.overrideHelp' : 'options.users.limitsHelp'))}</p>
    ${groups}
    <div class="field-list">${limits}${period}${lists}${catalog}${profile}</div>
    <h5 class="field-group">${escapeHtml(t(isGroup ? 'options.groups.permissionsTitle' : 'options.users.permissionsTitle'))}</h5>
    <div class="field-list">${switches}</div>
    <div class="field-list single">${clients}</div>`;
  markClampedDescriptions(host);
  if (isGroup) {
    const mode = field(prefix, 'application_key_clients', 'select');
    mode.addEventListener('change', () => clientBoxesOf(prefix).forEach((box) => { box.disabled = !mode.value; }));
  }
}

const clientBoxesOf = (prefix: string): HTMLInputElement[] => APP_KEY_CLIENTS.map((client) => field(prefix, `application_key_clients-${client}`, 'input'));
const readClients = (prefix: string): string[] => clientBoxesOf(prefix).filter((box) => box.checked).map((box) => box.value);
const fillClients = (prefix: string, chosen: unknown[]): void => clientBoxesOf(prefix).forEach((box) => { box.checked = chosen.includes(box.value); });

/**
 * The user settings a form holds.
 * @param prefix `newUser` or `editUser`.
 * @returns The settings; a blank limit sets none.
 */
function readUserSettings(prefix: string): Fields {
  const settings: Fields = {};
  SETTING_SWITCHES.forEach(([name]) => { settings[name] = field(prefix, name, 'input').checked; });
  SETTING_LIMITS.forEach(([name, , whole]) => {
    const value = Number.parseFloat(field(prefix, name, 'input').value);
    settings[name] = Number.isFinite(value) ? (whole ? Math.trunc(value) : value) : -1;
  });
  settings.allowance_period = field(prefix, 'allowance_period', 'select').value;
  const groups = [...field(prefix, 'groups', 'select').selectedOptions].map((option) => option.value);
  settings.groups = groups;
  settings.group = groups[0] || DEFAULT_GROUP;
  settings.pools = splitList(field(prefix, 'pools', 'input').value);
  settings.pools_denied = splitList(field(prefix, 'pools_denied', 'input').value);
  settings.proot_catalog = field(prefix, 'proot_catalog', 'select').value || null;
  settings.collaboration_profile = field(prefix, 'collaboration_profile', 'select').value || null;
  settings.application_key_clients = readClients(prefix);
  return settings;
}

function fillUserSettings(prefix: string, stored: unknown): void {
  const settings = { ...USER_DEFAULTS, ...fields(stored) };
  SETTING_SWITCHES.forEach(([name]) => { field(prefix, name, 'input').checked = Boolean(settings[name]); });
  SETTING_LIMITS.forEach(([name]) => { field(prefix, name, 'input').value = inputText(settings[name]); });
  field(prefix, 'allowance_period', 'select').value = inputText(settings.allowance_period);
  fillClients(prefix, listOf(settings.application_key_clients));
  const groups = groupsOf(settings);
  [...field(prefix, 'groups', 'select').options].forEach((option) => { option.selected = groups.includes(option.value); });
  field(prefix, 'pools', 'input').value = listOf(settings.pools).join(', ');
  field(prefix, 'pools_denied', 'input').value = listOf(settings.pools_denied).join(', ');
  field(prefix, 'proot_catalog', 'select').value = String(settings.proot_catalog || '');
  field(prefix, 'collaboration_profile', 'select').value = String(settings.collaboration_profile || '');
  const provided = field(prefix, 'provider_groups');
  const named = listOf(settings.provider_groups);
  provided.textContent = t('options.users.providerGroups', { groups: named.join(', ') });
  provided.style.display = named.length ? 'block' : 'none';
}

/**
 * The group settings a form holds.
 * @param prefix `newGroup` or `editGroup`.
 * @returns The settings; null for each one the group leaves alone.
 */
function readGroupSettings(prefix: string): Fields {
  const settings: Fields = {};
  SETTING_SWITCHES.forEach(([name]) => {
    const { value } = field(prefix, name, 'select');
    settings[name] = value === '' ? null : value === 'true';
  });
  SETTING_LIMITS.forEach(([name, , whole]) => {
    const value = Number.parseFloat(field(prefix, name, 'input').value);
    settings[name] = Number.isFinite(value) ? (whole ? Math.trunc(value) : value) : null;
  });
  settings.allowance_period = field(prefix, 'allowance_period', 'select').value || null;
  SETTING_LISTS.forEach(([name]) => { settings[name] = splitList(field(prefix, name, 'input').value); });
  settings.proot_catalog = field(prefix, 'proot_catalog', 'select').value || null;
  settings.collaboration_profile = field(prefix, 'collaboration_profile', 'select').value || null;
  settings.application_key_clients = field(prefix, 'application_key_clients', 'select').value ? readClients(prefix) : null;
  return settings;
}

function fillGroupSettings(prefix: string, settings: Fields): void {
  SETTING_SWITCHES.forEach(([name]) => {
    const value = settings[name];
    field(prefix, name, 'select').value = typeof value === 'boolean' ? String(value) : '';
  });
  SETTING_LIMITS.forEach(([name]) => {
    const value = settings[name];
    field(prefix, name, 'input').value = typeof value === 'number' ? String(value) : '';
  });
  field(prefix, 'allowance_period', 'select').value = String(settings.allowance_period || '');
  SETTING_LISTS.forEach(([name]) => { field(prefix, name, 'input').value = listOf(settings[name]).join(', '); });
  field(prefix, 'proot_catalog', 'select').value = String(settings.proot_catalog || '');
  field(prefix, 'collaboration_profile', 'select').value = String(settings.collaboration_profile || '');
  const named = Array.isArray(settings.application_key_clients);
  field(prefix, 'application_key_clients', 'select').value = named ? 'set' : '';
  clientBoxesOf(prefix).forEach((box) => { box.disabled = !named; });
  fillClients(prefix, named ? listOf(settings.application_key_clients) : APP_KEY_CLIENTS);
}

/** The settings of each group with a file, by name. */
const groupSettings = (): Map<string, Fields> => new Map(adminData.groups.filter((group) => !group.builtin)
  .map((group): [string, Fields] => [String(group.name), fields(group.settings)]));

/**
 * The groups a user is in, as the server works them out: those the user's
 * settings name, then those the identity provider's groups bring.
 * @param settings The user's settings.
 * @returns The names of groups that exist; none for a user of the default group.
 */
const memberships = (settings: Fields): string[] => groupsHeld(groupsOf(settings), listOf(settings.provider_groups), groupSettings());

/**
 * The settings a user runs under, as the server works them out: a switch
 * takes its restricting value when any of the user's groups gives it that, a
 * limit the smallest any group sets, and what no group sets stays the user's.
 * @param user The user as the server lists them.
 * @returns The settings; none for a user without settings.
 */
function calculateEffectiveSettings(user: Fields | null | undefined): Fields {
  if (!user || !user.settings) return {};
  const base: Fields = { ...USER_DEFAULTS, ...fields(user.settings) };
  const known = groupSettings();
  const names = memberships(base);
  const members = names.map((name) => known.get(name) ?? {});
  const effective: Fields = { ...base, groups: names.length ? names : [DEFAULT_GROUP], group: names[0] || DEFAULT_GROUP };
  SETTING_SWITCHES.forEach(([key, , restricting]) => {
    const chosen = members.filter((g) => typeof g[key] === 'boolean').map((g) => g[key]);
    if (chosen.length) effective[key] = chosen.includes(restricting) ? restricting : !restricting;
  });
  SETTING_LIMITS.forEach(([key]) => {
    const chosen = members.map((g) => g[key]).filter((value): value is number => typeof value === 'number' && value >= 0);
    if (!chosen.length) return;
    effective[key] = Math.min(...chosen);
    if (key === 'allowance_hours') {
      effective.allowance_period = members.find((g) => g[key] === effective[key])?.allowance_period || base.allowance_period;
    }
  });
  effective.pools = [...new Set([...members.flatMap((g) => listOf(g.pools)), ...listOf(base.pools)])].sort(byCodeUnits);
  effective.pools_denied = [...new Set([...members.flatMap((g) => listOf(g.pools_denied)), ...listOf(base.pools_denied)])].sort(byCodeUnits);
  // The apps a key may come from: the user's own, narrowed by every group that names any.
  effective.application_key_clients = members
    .filter((g) => Array.isArray(g.application_key_clients))
    .reduce((kept, g) => kept.filter((c) => listOf(g.application_key_clients).includes(c)), [...listOf(base.application_key_clients)])
    .sort(byCodeUnits);
  // A catalog is a choice: the user's own, else the first group's that makes one.
  effective.proot_catalog = base.proot_catalog || members.find((g) => g.proot_catalog)?.proot_catalog || null;
  // Profiles bind like switches: every group's that names one, else the user's own.
  const profiles = members.map((g) => g.collaboration_profile).filter(Boolean);
  effective.collaboration_profiles = profiles.length ? profiles : (base.collaboration_profile ? [base.collaboration_profile] : []);
  return effective;
}

/**
 * Refill the pickers of a named record on the user and group forms, keeping each one's choice.
 * @param setting The setting the pickers choose: `proot_catalog` or `collaboration_profile`.
 * @param records The records to offer.
 */
function populateNamedDropdowns(setting: string, records: Named[]): void {
  queryAll(document, ['newUser', 'editUser', 'newGroup', 'editGroup'].map((prefix) => `#${prefix}-${setting}`).join(', '), 'select').forEach((select) => {
    const chosen = select.value;
    const first = select.options[0];
    select.innerHTML = '';
    select.add(first);
    records.forEach((record) => select.add(new Option(textOf(record.name), String(record.id))));
    select.value = chosen;
    if (select.value !== chosen) select.value = '';
  });
}

function populateCatalogDropdowns(): void {
  populateNamedDropdowns('proot_catalog', adminData.proot_catalogs);
  populateNamedDropdowns('collaboration_profile', adminData.collaboration_profiles);
}

function populateGroupDropdowns(): void {
  queryAll(document, '#newUser-groups, #editUser-groups, #approve-groups', 'select').forEach((select) => {
    const chosen = [...select.selectedOptions].map((option) => option.value);
    select.innerHTML = adminData.groups
      .filter((group) => !group.builtin)
      .map((group) => `<option value="${escapeHtml(group.name)}"${chosen.includes(String(group.name)) ? ' selected' : ''}>${escapeHtml(group.name)}</option>`)
      .join('');
  });
}

/**
 * Open a group's settings: a form for one with a file, a read-only view with the note for the built-in group.
 * @param group The group as the server lists it.
 */
function openGroupEditor(group: Fields): void {
  const builtin = Boolean(group.builtin);
  $('group-edit-title').textContent = builtin
    ? t('options.groups.defaultTitle')
    : t('options.modals.editGroupTitle', { groupName: group.name });
  $('editGroupName', 'input').value = inputText(group.name);
  // Filling decides which client boxes are live, so the form is unlocked before it and locked whole after.
  groupEditForm.querySelectorAll('input, select').forEach((control) => setDisabled(control, false));
  fillGroupSettings('editGroup', fields(group.settings));
  if (builtin) groupEditForm.querySelectorAll('input, select').forEach((control) => setDisabled(control, true));
  const note = $('group-edit-note');
  note.textContent = builtin ? t('options.groups.defaultHelp') : '';
  note.style.display = builtin ? 'block' : 'none';
  query(groupEditForm, 'button[type="submit"]').style.display = builtin ? 'none' : '';
  showForm(groupEditModal);
  markClampedDescriptions(groupEditModal);
}

/**
 * Open the approval of a held user: the groups to place them in, with those the provider named as a hint.
 * @param user The user as the server lists them.
 */
function openApproval(user: Fields): void {
  const { username } = user;
  $('user-approve-title').textContent = t('options.users.approveTitle', { username });
  $('approveUsername', 'input').value = inputText(username);
  [...$('approve-groups', 'select').options].forEach((option) => { option.selected = false; });
  const provided = $('approve-provider-groups');
  const named = listOf(fields(user.settings).provider_groups);
  provided.textContent = t('options.users.providerGroups', { groups: named.join(', ') });
  provided.style.display = named.length ? 'block' : 'none';
  showForm(userApproveModal);
}

// --- THE USER'S OWN APPLICATION KEYS (the web app alone: a key cannot manage keys) ---

/** The brand the page wears, from the meta the server put in its head (`app.branding`). */
const pageBrand: Fields = (() => {
  try {
    return fields(JSON.parse(document.querySelector('meta[name="sealskin-brand"]')?.getAttribute('content') || '{}'));
  } catch (e) {
    return {};
  }
})();
const clientName = (name: unknown): string => tOr(t, `options.users.clients.${String(name)}`, String(name));

/** Fill the Application Keys tab: the keys with their standing, the form within the policy, and the apps. */
async function renderKeysTab(): Promise<void> {
  let listing;
  try {
    listing = fields(await secureFetch('/api/keys', { method: 'GET' }));
  } catch (error) {
    displayStatus(t('options.keys.loadFailed', { error: messageOf(error) }), true);
    return;
  }
  const keys = recordsOf(listing.keys);
  const policy = fields(listing.policy);
  $('keys-not-allowed').hidden = Boolean(policy.allowed);
  $('keys-allowed').hidden = !policy.allowed;
  const tbody = query(document, '#keys-table tbody');
  tbody.innerHTML = keys.length ? keys.map((key) => `
            <tr>
                <td><bdi>${escapeHtml(key.name)}</bdi></td>
                <td><span class="pill ${key.state === 'active' ? 'active' : 'off'}">${escapeHtml(t(`options.users.keyState.${String(key.state)}`))}</span></td>
                <td>${escapeHtml(formatDate(Number(key.created)))}</td>
                <td>${key.expires ? escapeHtml(formatDate(Number(key.expires))) : escapeHtml(t('options.users.keyNever'))}</td>
                <td>${key.last_used ? `${escapeHtml(formatDate(Number(key.last_used)))}${key.client ? ` · ${escapeHtml(clientName(key.client))}` : ''}` : escapeHtml(t('options.users.keyNeverUsed'))}</td>
                <td class="actions-cell"><button class="danger" data-keyid="${escapeHtml(key.id)}">${t('options.keys.revoke')}</button></td>
            </tr>`).join('')
    : `<tr class="empty-row"><td colspan="6" style="text-align:center; padding: 2rem;">${escapeHtml(t('options.keys.none'))}</td></tr>`;
  // The lifetimes offered: the presets within the longest allowed, and that longest; never, where nothing caps it.
  const presets = [1, 7, 30, 90, 365];
  const max = Number(policy.max_days);
  const choices = max >= 0 ? [...presets.filter((d) => d < max), max] : presets;
  const select = $('keys-days', 'select');
  select.innerHTML = (max >= 0 ? '' : `<option value="">${escapeHtml(t('options.users.keyNever'))}</option>`)
    + choices.map((d) => `<option value="${d}"${max >= 0 && d === max ? ' selected' : ''}>${escapeHtml(t('options.keys.days', { count: d }))}</option>`).join('');
  const notes = [];
  const clients = listOf(policy.clients).map(clientName);
  if (clients.length && clients.length < APP_KEY_CLIENTS.length) notes.push(t('options.keys.clients', { clients: clients.join(', ') }));
  if (max >= 0) notes.push(t('options.keys.maxDays', { count: max }));
  if (policy.follow_sign_in) notes.push(t('options.keys.followSignIn'));
  else if (Number(policy.dormant_hours) >= 0) notes.push(t('options.keys.dormantHours', { hours: policy.dormant_hours }));
  const policyLine = $('keys-policy');
  policyLine.textContent = notes.join(' ');
  policyLine.hidden = !notes.length;
  const apps = recordsOf(pageBrand.apps);
  $('keys-apps-card').hidden = !apps.length;
  $('keys-apps').innerHTML = apps.map((app) => `<a class="button secondary" href="${escapeHtml(app.url)}" target="_blank" rel="noopener"><i class="fas fa-external-link-alt"></i> ${escapeHtml(clientName(app.client))}</a>`).join('');
}

function bindKeysEvents(): void {
  query(document, '#keys-table tbody').addEventListener('click', async (e) => {
    const button = closestTo(e, 'button[data-keyid]', 'button');
    if (!button) return;
    button.disabled = true;
    try {
      await secureFetch(`/api/keys/${String(button.dataset.keyid)}`, { method: 'DELETE' });
      displayStatus(t('options.keys.revoked'));
      await renderKeysTab();
    } catch (error) {
      button.disabled = false;
      displayStatus(t('options.users.keyRevokeFailed', { error: messageOf(error) }), true);
    }
  });
  const form = $('keys-form', 'form');
  form.addEventListener('submit', async (e) => {
    e.preventDefault();
    const name = $('keys-name', 'input').value.trim();
    if (!name) return;
    const daysValue = $('keys-days', 'select').value;
    const days = daysValue ? Number(daysValue) : null;
    const button = query(form, 'button[type="submit"]', 'button');
    button.disabled = true;
    const reveal = $('keys-reveal');
    try {
      const made = fields(await secureFetch('/api/keys', { method: 'POST', body: JSON.stringify({ name, days }) }));
      const key = String(made.key);
      $('keys-name', 'input').value = '';
      await renderKeysTab();
      reveal.innerHTML = `
        <p class="description">${escapeHtml(t('options.keys.shownOnce'))}</p>
        <div class="field-list single">
          <div class="field"><div class="field-text"><label>${escapeHtml(t('options.keys.name'))}</label></div><div class="field-control">${escapeHtml(fields(made.record).name)}</div></div>
        </div>
        <div class="keys-secret"><code>${escapeHtml(made.key)}</code><button type="button" class="secondary" title="${escapeHtml(t('common.copy'))}"><i class="fas fa-copy"></i></button></div>
        <div class="keys-qr">${qrSvg(key, { label: t('options.keys.scan') })}<p class="description">${escapeHtml(t('options.keys.scan'))}</p></div>`;
      reveal.hidden = false;
      query(reveal, '.keys-secret button').addEventListener('click', () => navigator.clipboard.writeText(key)
        .then(() => displayStatus(t('options.keys.copied')))
        .catch(() => displayStatus(t('options.keys.copyFailed'), true)));
      reveal.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
    } catch (error) {
      // The web app's error is the bare `detail`; the other shells' carries the status and the body.
      displayStatus(apiError(error).detail === 'days' ? t('options.keys.tooLong') : t('options.keys.createFailed', { error: messageOf(error) }), true);
    }
    button.disabled = false;
  });
}

// --- A USER'S APPLICATION KEYS, FOR AN ADMINISTRATOR ---

const userKeysModal = $('user-keys-modal');

const userKeysAsked = latest();
/** The user whose keys were asked for last. */
let userKeysFor = '';

/**
 * Fill the keys modal with a user's keys, each with a revoke.
 * @param username The user.
 * @returns Whether the modal now shows them: not where they could not be read, or another user's were asked for since.
 */
async function renderUserKeys(username: string): Promise<boolean> {
  userKeysFor = username;
  const isLast = userKeysAsked();
  const tbody = query(document, '#user-keys-table tbody');
  let keys;
  try {
    keys = recordsOf(await secureFetch(`/api/admin/users/${encodeURIComponent(username)}/keys`, { method: 'GET' }));
  } catch (error) {
    if (!isLast()) return false;
    userKeysFor = userKeysModal.dataset.username ?? '';
    displayStatus(t('options.users.keysLoadFailed', { error: messageOf(error) }), true);
    return false;
  }
  if (!isLast()) return false;
  $('user-keys-title').textContent = t('options.users.keysTitle', { username });
  userKeysModal.dataset.username = username;
  $('user-keys-revoke-all', 'button').disabled = !keys.length;
  if (!keys.length) {
    tbody.innerHTML = `<tr class="empty-row"><td colspan="5" style="text-align:center; padding: 2rem;">${escapeHtml(t('options.users.noKeys'))}</td></tr>`;
    return true;
  }
  tbody.innerHTML = keys.map((key) => `
            <tr>
                <td><bdi>${escapeHtml(key.name)}</bdi></td>
                <td><span class="pill ${key.state === 'active' ? 'active' : 'off'}">${escapeHtml(t(`options.users.keyState.${String(key.state)}`))}</span></td>
                <td>${key.last_used ? `${escapeHtml(formatDate(Number(key.last_used)))}${key.client ? ` · ${escapeHtml(clientName(key.client))}` : ''}` : escapeHtml(t('options.users.keyNeverUsed'))}</td>
                <td>${key.expires ? escapeHtml(formatDate(Number(key.expires))) : escapeHtml(t('options.users.keyNever'))}</td>
                <td class="actions-cell"><button class="danger" data-keyid="${escapeHtml(key.id)}">${t('options.keys.revoke')}</button></td>
            </tr>`).join('');
  return true;
}

async function openUserKeys(username: string): Promise<void> {
  if (await renderUserKeys(username)) userKeysModal.style.display = 'block';
}

/** Show a user's keys again after one was revoked, unless the modal has moved on to another user. */
async function reloadUserKeys(username: string): Promise<void> {
  if (userKeysFor === username) await renderUserKeys(username);
}

function bindUserKeysEvents(): void {
  query(document, '#user-keys-table tbody').addEventListener('click', async (e) => {
    const button = closestTo(e, 'button[data-keyid]');
    if (!button) return;
    const username = userKeysModal.dataset.username ?? '';
    try {
      await secureFetch(`/api/admin/users/${encodeURIComponent(username)}/keys/${String(button.dataset.keyid)}`, { method: 'DELETE' });
      displayStatus(t('options.users.keyRevoked'));
      await reloadUserKeys(username);
    } catch (error) {
      displayStatus(t('options.users.keyRevokeFailed', { error: messageOf(error) }), true);
    }
  });
  $('user-keys-revoke-all').addEventListener('click', async () => {
    const username = userKeysModal.dataset.username ?? '';
    const revoke = await confirmDialog(t, {
      title: t('options.users.revokeAll'),
      message: t('options.users.revokeAllConfirm', { username }),
      confirm: t('options.users.revokeAll'),
      danger: true,
    });
    if (!revoke) return;
    try {
      await secureFetch(`/api/admin/users/${encodeURIComponent(username)}/keys`, { method: 'DELETE' });
      displayStatus(t('options.users.keyRevoked'));
      await reloadUserKeys(username);
    } catch (error) {
      displayStatus(t('options.users.keyRevokeFailed', { error: messageOf(error) }), true);
    }
  });
}

/**
 * Report a failed write; where another node changed the record first, show what it is now.
 * @param error What the write threw.
 * @param message What to say.
 * @param reload Reads the record again.
 */
async function writeFailed(error: unknown, message: string, reload: () => Promise<unknown>): Promise<void> {
  displayStatus(message, true);
  if (isRecord(error) && error.status === 409) await reload();
}

function showUserConfigModal(user: Fields, privateKey: unknown, isNewUser = false): void {
  const configJson = JSON.stringify({
    server_endpoint: config.serverIp,
    api_port: adminData.api_port || config.apiPort,
    session_port: adminData.session_port || config.sessionPort,
    username: user.username,
    private_key: privateKey,
    server_public_key: adminData.server_public_key || '',
    // The client that imports it takes the second E2EE handshake version, which this server answers, and no less.
    e2ee: 2,
  }, null, 2);
  generatedConfigText.value = configJson;
  downloadConfigBtn.dataset.username = String(user.username);

  configModalWarning.style.display = isNewUser ? 'block' : 'none';
  configModalInfo.style.display = isNewUser ? 'none' : 'block';
  userConfigModal.style.display = 'block';
}

function renderGpuInfo(gpus: ClusterGpu[]): void {
  const gpuInfoContainer = $('dashboard-gpu-info');
  const gpuList = $('dashboard-gpu-list');

  if (gpus.length > 0) {
    gpuList.innerHTML = gpus.map((gpu) => `<li>${escapeHtml(gpuLabel(gpu))}</li>`).join('');
    gpuInfoContainer.style.display = 'block';
  } else {
    gpuInfoContainer.style.display = 'none';
  }
}

/** A list of records as their ids and names. */
const namedOf = (value: unknown): Named[] => recordsOf(value).map(({ id, name }) => ({ id, name }));

async function refreshAdminData(): Promise<void> {
  try {
    const data = fields(await secureFetch('/api/admin/data', { method: 'POST', body: JSON.stringify({}) }));
    adminData = {
      ...adminData,
      admins: recordsOf(data.admins),
      users: recordsOf(data.users),
      groups: recordsOf(data.groups),
      server_public_key: data.server_public_key,
      api_port: data.api_port,
      session_port: data.session_port,
      gpus: recordsOf(data.gpus).map(gpuOf),
      proot_catalogs: namedOf(data.proot_catalogs),
      proot_remote: data.proot_remote,
      browser_policies: namedOf(data.browser_policies),
      collaboration_profiles: namedOf(data.collaboration_profiles),
    };
    serverPublicKeyDisplay.value = inputText(data.server_public_key);
    renderTable('admins');
    renderTable('users');
    renderTable('groups');
    populateGroupDropdowns();
    populateCatalogDropdowns();
    renderGpuInfo(adminData.gpus);
  } catch (error) {
    displayStatus(t('options.status.adminDataRefreshFailed', { error: messageOf(error) }), true);
  }
}

/** Whether this node takes key-file clients; off, the dashboard offers nothing a key file would be for. */
let keyFilesOn = true;

/** Show or hide what only key files use: the Admins tab, the public key field and column. */
function applyKeyFiles(): void {
  const adminsLink = document.querySelector('.nav-link[data-tabname="Admins"]');
  if (!keyFilesOn && adminsLink instanceof HTMLElement) adminsLink.style.display = 'none';
  const keyGroup = $('newUserKeyGroup');
  if (!keyFilesOn || info.shell === 'web') keyGroup.style.display = 'none';
  $('users-table').classList.toggle('no-key-files', !keyFilesOn);
}

function setAdminNavVisibility(visible: boolean): void {
  const display = visible ? 'flex' : 'none';
  adminNavLinks.forEach((link) => { link.style.display = display; });
  adminNavSeparator.style.display = visible ? 'block' : 'none';
  applyKeyFiles();
  // The Sign In section is the web app's; the other shells keep those settings in the Cluster section.
  if (info.shell !== 'web') query(document, '.nav-link[data-tabname="SignIn"]').style.display = 'none';
  if (visible && info.platform === 'ios') {
    const lab = document.querySelector('.nav-link[data-tabname="AppLaboratory"]');
    if (lab instanceof HTMLElement) lab.style.display = 'none';
  }
}

/**
 * Show a warning on the dashboard when the server's TLS certificate is
 * expired or expires within two weeks. Browsers only report "Failed to
 * fetch" once it has expired, so this is the early notice.
 * @param expiresAt When the certificate expires, in Unix seconds; none where the server does not say.
 */
function renderCertWarning(expiresAt: unknown): void {
  const el = findById('dashboard-cert-warning');
  if (!el) return;
  if (!expiresAt) {
    el.style.display = 'none';
    return;
  }
  const days = Math.floor((Number(expiresAt) * 1000 - Date.now()) / 86400000);
  if (days < 0) {
    el.textContent = tOr(t, 'options.dashboard.certExpired', 'The server TLS certificate has expired. HTTPS connections will fail until it is renewed.');
  } else if (days <= 14) {
    el.textContent = tOr(t, 'options.dashboard.certExpiring', 'The server TLS certificate expires in {days} day(s). Renew it to avoid connection failures.', { days });
  } else {
    el.style.display = 'none';
    return;
  }
  el.style.display = 'block';
}

/**
 * Load the dashboard for the connected user. Replaces the former login flow:
 * the shell already holds the credentials and performs the handshake.
 * @returns Whether the server let the user in.
 */
async function loadDashboard(): Promise<boolean> {
  displayStatus(t('options.status.loggingIn'));
  dashboardServerIp.textContent = textOf(config.serverIp || '');
  dashboardApiPort.textContent = textOf(config.sessionPort || '');
  searchEngineDashboardSelect.value = String(config.searchEngineUrl || 'https://google.com/search?q=');
  try {
    const statusData = fields(await secureFetch('/api/admin/status', { method: 'POST', body: JSON.stringify({}) }));
    const settings = fields(statusData.settings);
    isLoggedIn = true;
    isAdmin = !!statusData.is_admin;
    outOfReach = sessionsOutOfReach(String(config.serverIp), statusData);

    const userSettings = { ...settings, is_admin: statusData.is_admin };
    bridge.updateConfig({ userSettings }).catch((e: unknown) => console.warn('Could not persist user settings:', e));
    config.userSettings = userSettings;

    dashboardUsername.textContent = textOf(statusData.username);
    dashboardRole.textContent = isAdmin ? t('options.dashboard.roleAdmin') : t('options.dashboard.roleUser');
    dashboardCpuModel.textContent = textOf(statusData.cpu_model || t('common.na'));
    clustered = Boolean(statusData.clustered);
    $('dashboard-via').textContent = tOr(t, `options.via.${String(statusData.via)}`, String(statusData.via || ''));
    $('dashboard-via-row').style.display = statusData.via ? 'block' : 'none';
    const { allowance } = statusData;
    if (allowance) {
      const used = fields(allowance);
      $('dashboard-allowance').textContent = t('options.dashboard.allowanceUsed', {
        used: Number(used.used).toFixed(1), hours: used.hours, period: t(`options.periods.${String(used.period)}`).toLowerCase(),
      });
    }
    $('dashboard-allowance-row').style.display = allowance ? 'block' : 'none';
    renderCertWarning(statusData.proxy_cert_expires_at);
    if (statusData.disk_total && statusData.disk_used) {
      dashboardDiskUsageText.textContent = `${formatBytes(Number(statusData.disk_used), t)} / ${formatBytes(Number(statusData.disk_total), t)}`;
      dashboardDiskUsageBar.value = (Number(statusData.disk_used) / Number(statusData.disk_total)) * 100;
      dashboardDiskInfo.style.display = 'block';
    } else {
      dashboardDiskInfo.style.display = 'none';
    }

    sessionsTabButton.style.display = 'flex';
    keyFilesOn = statusData.key_files !== false;
    applyKeyFiles();

    if (settings.gpu) {
      renderGpuInfo(recordsOf(statusData.gpus).map(gpuOf));
    } else {
      $('dashboard-gpu-info').style.display = 'none';
    }

    if (isAdmin) {
      displayStatus(t('options.status.loggedInAdmin', { username: statusData.username }), false);
      setAdminNavVisibility(true);
      homeDirTabButton.style.display = 'flex';
      await refreshAdminData();
      await refreshAppData();
    } else {
      displayStatus(t('options.status.loggedInUser', { username: statusData.username }), false);
      setAdminNavVisibility(false);
      homeDirTabButton.style.display = settings.persistent_storage ? 'flex' : 'none';
      if (settings.edit_templates) {
        await refreshTemplates();
        query(document, '.nav-link[data-tabname="AppTemplates"]').style.display = 'flex';
        adminNavSeparator.style.display = 'block';
      }
    }
    return true;
  } catch (error) {
    console.error('Login failed:', error);
    displayStatus(t('options.status.loginFailed', { error: messageOf(error) }), true);
    setAdminNavVisibility(false);
    homeDirTabButton.style.display = 'none';
    sessionsTabButton.style.display = 'none';
    return false;
  }
}

async function refreshHomeDirs(): Promise<void> {
  try {
    const [data, mine] = await Promise.all([
      secureFetch('/api/homedirs', { method: 'GET' }),
      clustered ? secureFetch('/api/cluster', { method: 'GET' }).catch(() => null) : null,
    ]);
    myCluster = clusterOf(mine);
    renderHomeDirsTable(fields(data).home_dirs);
  } catch (error) {
    displayStatus(t('options.status.homedirLoadFailed', { error: messageOf(error) }), true);
    homeDirsTbody.innerHTML = `<tr><td colspan="3" class="empty-row" style="text-align:center;">${t('options.placeholders.errorLoading')}</td></tr>`;
  }
}

function renderHomeDirsTable(dirs: unknown): void {
  const cluster = myCluster;
  const filteredDirs = listOf(dirs).filter((dir) => dir !== '_sealskin_shared_files');
  $('homedirs-node-header').style.display = cluster ? '' : 'none';
  // In a cluster, the node holding each home, and the way to another for who may move one.
  const nodeCell = (dir: unknown): string => {
    if (!cluster) return '';
    const held = cluster.homes[String(dir)];
    const holder = cluster.nodes.find((node) => node.id === held);
    return `<td>${escapeHtml(holder ? nodeLabel(holder) : held || t('common.na'))}</td>`;
  };
  const move = (dir: unknown): string => (cluster && cluster.can_move_homes
    ? `<button class="secondary move-btn" data-homedir-name="${escapeHtml(dir)}">${t('options.home.move')}</button>`
    : '');
  if (filteredDirs.length > 0) {
    homeDirsTbody.innerHTML = filteredDirs.map((dir) => `
            <tr>
                <td><bdi>${escapeHtml(dir)}</bdi></td>
                ${nodeCell(dir)}
                <td class="actions-cell">
                    <div class="cell-wrapper">
                        <button class="secondary manage-btn" data-homedir-name="${escapeHtml(dir)}">${t('common.manage')}</button>
                        ${move(dir)}
                        <button class="danger" data-homedir-name="${escapeHtml(dir)}">${t('common.delete')}</button>
                    </div>
                </td>
            </tr>
        `).join('');
  } else {
    homeDirsTbody.innerHTML = `<tr class="empty-row"><td colspan="3" style="text-align:center; padding: 2rem;">${t('options.placeholders.noHomeDirs')}</td></tr>`;
  }
}

const managedHomesAsked = latest();

/**
 * Fill the homes modal with an account's home directories.
 * @param username The account.
 * @param isAdminUser Whether it is an administrator's.
 * @returns Whether the modal shows them, and not another account's asked for since.
 */
async function refreshAdminUserHomeDirs(username: string, isAdminUser = false): Promise<boolean> {
  const isLast = managedHomesAsked();
  currentAdminManagedUser = { username, isAdmin: isAdminUser };
  $('homedir-list-title').textContent = isAdminUser
    ? t('options.modals.dirsForAdmin', { username })
    : t('options.modals.dirsForUser', { username });
  try {
    const path = isAdminUser ? 'admins' : 'users';
    const [data, held] = await Promise.all([
      secureFetch(`/api/admin/${path}/${username}/homedirs`, { method: 'GET' }),
      clustered ? secureFetch(`/api/admin/cluster/users/${encodeURIComponent(username)}/homes`, { method: 'GET' }).catch(() => null) : null,
    ]);
    if (clustered && !clusterData) clusterData = await secureFetch('/api/admin/cluster', { method: 'GET' }).then(adminClusterOf, () => null);
    if (!isLast()) return false;
    managedHomes = fields(fields(held).homes);
    renderAdminUserHomeDirsTable(fields(data).home_dirs);
  } catch (error) {
    if (!isLast()) return false;
    displayStatus(t('options.status.homedirLoadFailed', { error: messageOf(error) }), true);
    userHomeDirsTbody.innerHTML = `<tr><td colspan="3" class="empty-row" style="text-align:center;">${t('options.placeholders.errorLoading')}</td></tr>`;
  }
  return true;
}

/** Show an account's homes again after one changed, unless the modal has moved on to another account. */
async function reloadManagedHomes(username: string, isAdminUser: boolean): Promise<void> {
  if (currentAdminManagedUser?.username === username && currentAdminManagedUser.isAdmin === isAdminUser) await refreshAdminUserHomeDirs(username, isAdminUser);
}

function renderAdminUserHomeDirsTable(dirs: unknown): void {
  $('user-homedirs-node-header').style.display = clustered ? '' : 'none';
  const nodeCell = (dir: unknown): string => {
    if (!clustered) return '';
    const held = managedHomes[String(dir)];
    const holder = clusterData?.nodes.find((node) => node.id === held);
    return `<td>${escapeHtml(holder ? nodeLabel(holder) : held || t('common.na'))}</td>`;
  };
  const list = listOf(dirs);
  if (list.length > 0) {
    userHomeDirsTbody.innerHTML = list.map((dir) => `
            <tr>
                <td><bdi>${escapeHtml(dir)}</bdi></td>
                ${nodeCell(dir)}
                <td class="actions-cell">
                    <div class="cell-wrapper">
                        ${clustered ? `<button class="secondary move-btn" data-homedir-name="${escapeHtml(dir)}">${t('options.home.move')}</button>` : ''}
                        <button class="danger" data-homedir-name="${escapeHtml(dir)}">${t('common.delete')}</button>
                    </div>
                </td>
            </tr>
        `).join('');
  } else {
    userHomeDirsTbody.innerHTML = `<tr class="empty-row"><td colspan="3" style="text-align:center; padding: 2rem;">${t('options.placeholders.noHomeDirs')}</td></tr>`;
  }
}

async function refreshSessions(): Promise<void> {
  const endpoint = isAdmin ? '/api/admin/sessions' : '/api/sessions';
  try {
    const data = await secureFetch(endpoint, { method: 'GET' });
    if (isAdmin) renderAdminSessions(data);
    else renderUserSessions(data);
  } catch (error) {
    displayStatus(t('options.status.sessionsLoadFailed', { error: messageOf(error) }), true);
    sessionsContainer.innerHTML = `<p style="text-align: center; color: var(--text-muted);">${t('options.placeholders.errorLoading')}</p>`;
  }
}

function sessionRowHtml(s: Fields): string {
  let contextHtml = '';
  if (s.launch_context) {
    const context = fields(s.launch_context);
    const icon = context.type === 'url' ? 'fa-link' : 'fa-file-alt';
    const value = escapeHtml(context.value);
    contextHtml = `<div class="session-context" title="${value}"><i class="fas ${icon}"></i> ${value}</div>`;
  }
  const limits = lowLimits(s.low_limits);
  const limitsHtml = limits && `<div class="session-low-limits" title="${escapeHtml(t('options.sessions.lowLimitsHelp'))}"><i class="fas fa-exclamation-triangle"></i> ${escapeHtml(t('options.sessions.lowLimits', { limits }))}</div>`;
  return `
                        <tr>
                            <td>
                                <div style="display: flex; align-items: center; gap: 1rem;">
                                    <img data-logo-src="${escapeHtml(s.app_logo)}" src="icons/icon128.png" alt="${escapeHtml(s.app_name)}" style="width: 32px; height: 32px; object-fit: contain;">
                                    <div>
                                        <span><bdi>${escapeHtml(s.app_name)}</bdi></span>
                                        ${contextHtml}
                                        ${limitsHtml}
                                    </div>
                                </div>
                            </td>
                            <td>${timeAgo(Number(s.created_at), t)}</td>
                            <td class="actions-cell">
                                <button class="secondary stop-session-btn" data-session-id="${escapeHtml(s.session_id)}">${t('common.stop')}</button>
                            </td>
                        </tr>
                    `;
}

function sessionsTableHtml(sessions: Fields[], tableAttr: string): string {
  return `
        <div class="table-container">
            <table ${tableAttr}>
                <thead>
                    <tr>
                        <th>${t('options.sessions.application')}</th>
                        <th>${t('options.sessions.started')}</th>
                        <th class="actions-cell">${t('common.actions')}</th>
                    </tr>
                </thead>
                <tbody>
                    ${sessions.map(sessionRowHtml).join('')}
                </tbody>
            </table>
        </div>
    `;
}

function renderUserSessions(value: unknown): void {
  const sessions = recordsOf(value);
  if (sessions.length === 0) {
    sessionsContainer.innerHTML = `<p style="text-align: center; color: var(--text-muted); padding: 2rem;">${t('options.sessions.noSessionsUser')}</p>`;
    return;
  }
  sessionsContainer.innerHTML = sessionsTableHtml(sessions, 'id="user-sessions-table"');
  hydrateLogos(sessionsContainer);
}

function renderAdminSessions(value: unknown): void {
  const usersWithSessions = recordsOf(value);
  if (usersWithSessions.length === 0) {
    sessionsContainer.innerHTML = `<p style="text-align: center; color: var(--text-muted); padding: 2rem;">${t('options.sessions.noSessionsAdmin')}</p>`;
    return;
  }

  sessionsContainer.innerHTML = usersWithSessions.map((userData) => {
    const sessions = recordsOf(userData.sessions);
    return `
        <details class="collapsible-section" open>
            <summary><h4>${t('options.sessions.sessionsFor', { username: escapeHtml(userData.username), count: sessions.length })}</h4></summary>
            <div>
                ${sessionsTableHtml(sessions, 'class="admin-sessions-table"')}
            </div>
        </details>
    `;
  }).join('');
  hydrateLogos(sessionsContainer);
}

async function refreshAppData(): Promise<void> {
  try {
    const [stores, installed, templates] = await Promise.all([
      secureFetch('/api/admin/apps/stores', { method: 'GET' }),
      secureFetch('/api/admin/apps/installed', { method: 'GET' }),
      secureFetch('/api/admin/apps/templates', { method: 'GET' }),
    ]);
    adminData.appStores = recordsOf(stores);
    adminData.installedApps = recordsOf(installed);
    adminData.appTemplates = recordsOf(templates);

    forgetIcons();
    renderAppStoreSelect();
    renderTable('installedApps');

    if (appLaboratoryTabInitialized) populateLabDropdowns();
    if (info.shell === 'web') populateWebLab();

    const selectedStoreUrl = appStoreSelect.value;
    if (selectedStoreUrl) await fetchAndRenderAvailableApps(selectedStoreUrl);
  } catch (error) {
    displayStatus(t('options.status.appDataRefreshFailed', { error: messageOf(error) }), true);
  }
}

async function refreshInstalledApps(): Promise<void> {
  try {
    const installed = recordsOf(await secureFetch('/api/admin/apps/installed', { method: 'GET' }));
    adminData.installedApps = installed;
    renderTable('installedApps');

    const isStillPulling = installed.some((app) => app.pull_status === 'pulling');
    if (!isStillPulling && installedAppsPollingInterval) {
      clearInterval(installedAppsPollingInterval);
      installedAppsPollingInterval = null;
    }
  } catch (error) {
    // The next one asks again: an image is still being pulled.
    console.error('Failed to poll installed apps:', error);
  }
}

function renderAppStoreSelect(): void {
  const keptName = appStoreSelect.selectedOptions[0]?.text;
  appStoreSelect.innerHTML = '';
  adminData.appStores.forEach((store) => {
    appStoreSelect.add(new Option(textOf(store.name), String(store.url)));
  });
  const kept = adminData.appStores.findIndex((store) => store.name === keptName);
  if (kept >= 0) appStoreSelect.selectedIndex = kept;
  syncAppStoreControls();
}

/** Show the selected store's address beside the select, and what to show where no store is left. */
function syncAppStoreControls(): void {
  const selected = appStoreSelect.value;
  appStoreUrlInput.value = selected;
  for (const control of [appStoreUrlInput, saveAppStoreUrlBtn, removeAppStoreBtn, refreshAppStoreBtn]) control.disabled = !selected;
  if (!selected) {
    storeAsked();
    $('available-apps-title').textContent = t('options.appStore.availableTitle');
    availableAppsContainer.innerHTML = `<p style="text-align: center; color: var(--text-muted); grid-column: 1 / -1;">${t('options.appStore.noStores')}</p>`;
  }
}

// How long the page shows a store's app list from its own copy before asking the server again.
const AVAILABLE_APPS_MAX_AGE_MS = 24 * 60 * 60 * 1000;
const availableAppsKey = (storeName: string): string => `sealskin.availableApps.${storeName}`;

function cachedAvailableApps(storeName: string, storeUrl: string): Fields[] | null {
  try {
    const kept = fields(JSON.parse(localStorage.getItem(availableAppsKey(storeName)) || 'null'));
    if (kept.url === storeUrl && Array.isArray(kept.apps) && Date.now() - Number(kept.at) < AVAILABLE_APPS_MAX_AGE_MS) return recordsOf(kept.apps);
  } catch (error) { /* no storage, or not ours: ask the server */ }
  return null;
}

function keepAvailableApps(storeName: string, storeUrl: string, apps: Fields[]): void {
  try {
    localStorage.setItem(availableAppsKey(storeName), JSON.stringify({ url: storeUrl, at: Date.now(), apps }));
  } catch (error) { /* the list is asked for again next time */ }
}

const storeAsked = latest();
// The store whose apps the grid shows, which an application installed from it names as its source.
let shownStore = '';

/**
 * Shows a store's apps: from the page's copy while it is fresh, else from the server's.
 * @param storeUrl The selected store's address.
 * @param refresh Have the server fetch the store again, as the refresh button asks.
 */
async function fetchAndRenderAvailableApps(storeUrl: string, refresh = false): Promise<void> {
  const isLast = storeAsked();
  try {
    const selectedStoreName = appStoreSelect.options[appStoreSelect.selectedIndex].text;
    let apps = refresh ? null : cachedAvailableApps(selectedStoreName, storeUrl);
    if (!apps) {
      displayStatus(t('options.status.fetchingApps'));
      const url = `/api/admin/apps/available?url=${encodeURIComponent(storeUrl)}&store_name=${encodeURIComponent(selectedStoreName)}${refresh ? '&refresh=true' : ''}`;
      apps = recordsOf(await secureFetch(url, { method: 'GET' }));
      keepAvailableApps(selectedStoreName, storeUrl, apps);
      if (!isLast()) return;
    }
    shownStore = selectedStoreName;
    adminData.availableApps = apps;
    $('available-apps-title').textContent = t('options.appStore.availableFrom', { storeName: selectedStoreName });
    renderAvailableAppsGrid();
  } catch (error) {
    if (!isLast()) return;
    displayStatus(t('options.status.fetchAppsFailed', { error: messageOf(error) }), true);
    availableAppsContainer.innerHTML = `<p style="text-align: center; color: var(--text-muted);">${t('options.appStore.couldNotLoad')}</p>`;
  }
}

function renderAvailableAppsGrid(): void {
  const paginationEl = $('available-apps-pagination');
  const searchTerm = tableStates.availableApps.searchTerm.toLowerCase();

  const filteredData = searchTerm
    ? adminData.availableApps.filter((app) => lower(app.name).includes(searchTerm) || lower(app.id).includes(searchTerm))
    : adminData.availableApps;

  if (filteredData.length > 0) {
    availableAppsContainer.innerHTML = filteredData.map((app) => `
            <div class="app-card" role="button" tabindex="0" data-appid="${escapeHtml(app.id)}" title="${t('options.modals.installAppTitle', { appName: escapeHtml(app.name) })}">
                <img data-logo-src="${escapeHtml(app.logo)}" src="icons/icon128.png" alt="" class="app-card-logo">
                <div class="app-card-name">${escapeHtml(app.name)}</div>
            </div>
        `).join('');
  } else {
    availableAppsContainer.innerHTML = `<p style="text-align: center; color: var(--text-muted); grid-column: 1 / -1;">${t('options.appStore.noAppsFound')}</p>`;
  }

  paginationEl.innerHTML = '';
  hydrateLogos(availableAppsContainer);
}

// --- PROOT APPS CATALOGS ---

/**
 * The state of this node's copy of a catalog, as a cell.
 * @param item The catalog as the server lists it.
 * @returns The cell's markup.
 */
function prootStateHtml(item: Fields): string {
  const size = item.size ? ` · ${formatBytes(Number(item.size), t, 1)}` : '';
  if (item.state === 'syncing') {
    return `<span class="proot-state"><div class="spinner-small"></div> ${t('options.prootApps.stateSyncing', { done: item.done, total: item.total })}${item.current ? ` (${escapeHtml(item.current)})` : ''}</span>`;
  }
  if (item.state === 'ready') {
    const ago = item.synced_at ? ` · ${t('options.prootApps.syncedAgo', { ago: timeAgo(Number(item.synced_at), t) })}` : '';
    return `<span class="proot-state" title="${escapeHtml(item.message || '')}"><i class="fas fa-check-circle" style="color: var(--color-success);"></i> ${t('options.prootApps.stateReady')}${size}${ago}</span>`;
  }
  if (item.state === 'error') {
    return `<span class="proot-state" title="${escapeHtml(item.message || '')}"><i class="fas fa-exclamation-circle" style="color: var(--color-danger);"></i> ${t('options.prootApps.stateError')}${size}<br><small>${escapeHtml(item.message || '')}</small></span>`;
  }
  return `<span class="proot-state">${t('options.prootApps.statePending')}</span>`;
}

/** Load the catalogs with this node's state of each, and poll while one is syncing. */
async function refreshProotCatalogs(): Promise<void> {
  try {
    adminData.prootCatalogs = recordsOf(await secureFetch('/api/admin/proot/catalogs', { method: 'GET' }));
    adminData.proot_catalogs = namedOf(adminData.prootCatalogs);
    renderTable('prootCatalogs');
    populateCatalogDropdowns();
    const syncing = adminData.prootCatalogs.some((c) => c.state === 'syncing');
    if (syncing && !prootPoll && showing('ProotApps')) prootPoll = setInterval(refreshProotCatalogs, 3000);
    if (!syncing && prootPoll) { clearInterval(prootPoll); prootPoll = undefined; }
  } catch (error) {
    // One answer lost while a catalog syncs does not end the watch over it.
    if (!prootPoll) displayStatus(t('options.status.catalogsRefreshFailed', { error: messageOf(error) }), true);
  }
}

/**
 * The key a remote is listed under: owner/repo in lower case, a URL form as typed.
 * @param remote The remote.
 * @returns The key.
 */
const prootRemoteKey = (remote: string): string => (remote.includes('://') ? remote.trim().replace(/\s+/g, ' ') : remote.toLowerCase());
const prootKey = (remote: string, name: string): string => `${prootRemoteKey(remote)}:${name}`;
const prootSelected = (remote: string, name: string): boolean => prootEditor.apps.some((a) => prootKey(a.remote, a.name) === prootKey(remote, name));

/**
 * Open the editor on a catalog, or empty for a new one.
 * @param catalog The catalog, or none for a new one.
 */
async function openProotEditor(catalog: Fields | null | undefined): Promise<void> {
  const apps = recordsOf(catalog?.apps);
  prootEditor.id = catalog ? catalog.id : null;
  prootEditor.apps = catalog ? apps.map((a) => ({ remote: String(a.remote), name: String(a.name) })) : [];
  $('proot-editor-title').textContent = catalog
    ? t('options.prootApps.editCatalog', { name: catalog.name })
    : t('options.prootApps.newCatalog');
  $('proot-catalog-name', 'input').value = catalog ? inputText(catalog.name) : '';
  $('proot-catalog-auto-update', 'input').checked = catalog ? Boolean(catalog.auto_update) : true;
  $('proot-remote-search', 'input').value = '';
  prootEditor.search = '';
  const remote = String(apps[0]?.remote || adminData.proot_remote);
  $('proot-remote', 'input').value = remote;
  $('proot-editor').style.display = 'block';
  renderProotSelected();
  await loadProotRemote(remote, false);
  $('proot-editor').scrollIntoView({ behavior: 'smooth', block: 'start' });
}

function closeProotEditor(): void {
  $('proot-editor').style.display = 'none';
  prootEditor.id = null;
  prootEditor.apps = [];
}

const remoteAsked = latest();

/**
 * Fetch the apps a remote publishes and show them in the grid.
 * @param remote The remote.
 * @param refresh Have the server read the remote again.
 */
async function loadProotRemote(remote: string, refresh: boolean): Promise<void> {
  const isLast = remoteAsked();
  const grid = $('proot-remote-grid');
  grid.innerHTML = '<div class="spinner-small"></div>';
  try {
    const apps = recordsOf(await secureFetch(`/api/admin/proot/remote?remote=${encodeURIComponent(remote)}&refresh=${refresh ? 'true' : 'false'}`, { method: 'GET' }));
    if (!isLast()) return;
    prootEditor.remote = remote;
    prootEditor.remoteApps = apps;
    apps.forEach((app) => { if (app.icon) prootEditor.icons[prootKey(remote, String(app.name))] = String(app.icon); });
    renderProotRemoteGrid();
    renderProotSelected();
  } catch (error) {
    if (!isLast()) return;
    prootEditor.remoteApps = [];
    grid.innerHTML = `<p style="text-align: center; color: var(--text-muted); grid-column: 1 / -1;">${escapeHtml(t('options.prootApps.couldNotLoad', { remote, error: messageOf(error) }))}</p>`;
  }
}

function renderProotRemoteGrid(): void {
  const grid = $('proot-remote-grid');
  const term = prootEditor.search.toLowerCase();
  const apps = prootEditor.remoteApps.filter((app) => !app.disabled && (!term || lower(app.name).includes(term) || lower(app.full_name).includes(term)));
  if (!apps.length) {
    grid.innerHTML = `<p style="text-align: center; color: var(--text-muted); grid-column: 1 / -1;">${t('options.prootApps.noApps')}</p>`;
    return;
  }
  grid.innerHTML = apps.map((app, i) => {
    const classes = ['app-card-popup'];
    const selected = prootSelected(prootEditor.remote, String(app.name));
    if (selected) classes.push('selected');
    return `
      <div class="${classes.join(' ')}" role="button" tabindex="0" aria-pressed="${selected}" style="--i: ${i}" data-name="${escapeHtml(app.name)}" title="${escapeHtml(app.description)}">
        <img src="${escapeHtml(app.icon ? apiUrl(app.icon) : 'icons/icon128.png')}" alt="">
        <span><bdi>${escapeHtml(app.full_name || app.name)}</bdi></span>
      </div>`;
  }).join('');
}

function renderProotSelected(): void {
  const box = $('proot-selected');
  if (!prootEditor.apps.length) {
    box.innerHTML = `<span class="description">${t('options.prootApps.noneSelected')}</span>`;
    return;
  }
  box.innerHTML = prootEditor.apps.map((app) => {
    const icon = prootEditor.icons[prootKey(app.remote, app.name)];
    const other = prootRemoteKey(app.remote) !== prootRemoteKey(String(adminData.proot_remote))
      ? ` <small>${escapeHtml(t('options.prootApps.fromRemote', { remote: app.remote }))}</small>` : '';
    return `<span class="chip">${icon ? `<img src="${escapeHtml(icon)}" alt="">` : ''}${escapeHtml(app.name)}${other}<button type="button" data-remote="${escapeHtml(app.remote)}" data-name="${escapeHtml(app.name)}" title="${t('common.delete')}">&times;</button></span>`;
  }).join('');
}

function toggleProotApp(remote: string, name: string): void {
  const selected = !prootSelected(remote, name);
  if (selected) {
    prootEditor.apps.push({ remote, name });
  } else {
    prootEditor.apps = prootEditor.apps.filter((a) => prootKey(a.remote, a.name) !== prootKey(remote, name));
  }
  renderProotSelected();
  // Flip the one card rather than rebuild the grid, which would animate every card again.
  if (prootRemoteKey(remote) === prootRemoteKey(prootEditor.remote)) {
    const card = queryAll(document, '#proot-remote-grid .app-card-popup[data-name]').find((c) => c.dataset.name === name);
    if (card) {
      card.classList.toggle('selected', selected);
      card.setAttribute('aria-pressed', String(selected));
    }
  }
}

// --- VPN PROFILES ---

const VPN_CHUNK_BYTES = 2 * 1024 * 1024;

/** An endpoint of the profile in the editor, as edited; a preshared key of null keeps the one the server has. */
type VpnEndpoint = Fields & { id: string; label: string; host: string; public_key: string; preshared_key: string | null };

/** Load the profiles with the gateways this node runs for each. */
async function refreshVpnProfiles(): Promise<void> {
  try {
    adminData.vpnProfiles = recordsOf(await secureFetch('/api/admin/vpn', { method: 'GET' }));
    renderTable('vpnProfiles');
  } catch (error) {
    displayStatus(t('options.vpn.loadFailed', { error: messageOf(error) }), true);
  }
}

/**
 * Fill a users or groups select: Everyone first, then every account or group, with `chosen` selected.
 * @param select The select.
 * @param names The accounts or groups.
 * @param chosen The names selected, `all` for Everyone.
 */
function fillAccessSelect(select: HTMLSelectElement, names: unknown[], chosen: unknown[]): void {
  const picked = new Set(chosen);
  select.innerHTML = `<option value="all">${escapeHtml(t('options.vpn.everyone'))}</option>`
    + names.map((name) => `<option value="${escapeHtml(name)}">${escapeHtml(name)}</option>`).join('');
  [...select.options].forEach((option) => { option.selected = picked.has(option.value); });
}

/**
 * Everyone and specific names exclude each other: picking a name drops Everyone, picking Everyone drops the names.
 * @param select A users or groups select.
 */
function keepAccessExclusive(select: HTMLSelectElement): void {
  const settle = (justPicked: HTMLOptionElement | null | undefined): void => {
    const everyone = select.options[0];
    const names = [...select.options].slice(1).filter((o) => o.selected);
    if (everyone.selected && names.length) {
      if (justPicked === everyone || (justPicked === null && select.dataset.wasEveryone !== '1')) {
        names.forEach((o) => { o.selected = false; });
      } else {
        everyone.selected = false;
      }
    }
    select.dataset.wasEveryone = everyone.selected ? '1' : '0';
  };
  select.addEventListener('mousedown', (e) => {
    const option = closestTo(e, 'option', 'option');
    if (!option || e.ctrlKey || e.metaKey || e.shiftKey) return;
    // Without a modifier a click toggles the one option, as a list of checkboxes would.
    e.preventDefault();
    option.selected = !option.selected;
    settle(option.selected ? option : undefined);
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
  // The keyboard path: whichever side was just added wins over the one that was there.
  select.addEventListener('change', (e) => { if (e.isTrusted) settle(null); });
}

const readAccess = (select: HTMLSelectElement): string[] => [...select.selectedOptions].map((o) => o.value);

async function fillAccessSelects(usersSelect: HTMLSelectElement, groupsSelect: HTMLSelectElement, users: unknown[], groups: unknown[]): Promise<void> {
  if (!adminData.users.length && !adminData.groups.length) await refreshAdminData();
  const userNames = [...adminData.admins.map((u) => u.username), ...adminData.users.map((u) => u.username)].filter((n, i, all) => all.indexOf(n) === i).sort(byCodeUnits);
  fillAccessSelect(usersSelect, userNames, users);
  fillAccessSelect(groupsSelect, adminData.groups.map((g) => g.name).sort(byCodeUnits), groups);
  usersSelect.dataset.wasEveryone = users.includes('all') ? '1' : '0';
  groupsSelect.dataset.wasEveryone = groups.includes('all') ? '1' : '0';
}

/**
 * Whether a profile type joins a coordination plane rather than being imported from a config.
 * @param kind The profile's type.
 * @returns True for a mesh.
 */
function isVpnMeshKind(kind: unknown): boolean {
  return kind === 'tailscale';
}

/** Show what the chosen type and source need: an address and a key for a mesh, credentials for OpenVPN, a file button or a text box. */
function updateVpnImportForm(): void {
  const kind = $('vpn-import-kind', 'select').value;
  const mesh = isVpnMeshKind(kind);
  queryAll(document, '#vpn-import-form .vpn-openvpn-only').forEach((row) => { row.hidden = mesh || kind !== 'openvpn'; });
  queryAll(document, '#vpn-import-form .vpn-file-only').forEach((row) => { row.hidden = mesh; });
  queryAll(document, '#vpn-import-form .vpn-mesh-only').forEach((row) => { row.hidden = !mesh; });
  // The peer is asked for only where the sessions are to leave by one.
  const byPeer = mesh && $('vpn-import-mesh-egress', 'select').value === 'exit';
  $('vpn-import-exit-field').hidden = !byPeer;
  // A hidden field still answers reportValidity, so only the ones in use are required.
  $('vpn-import-control-url', 'input').required = mesh;
  // An address that is none fails the form even where nothing is required of it.
  $('vpn-import-control-url', 'input').disabled = !mesh;
  $('vpn-import-join-key', 'input').required = mesh;
  $('vpn-import-mesh-exit', 'input').required = byPeer;
  if (mesh) return;
  const source = query(document, 'input[name="vpn-source"]:checked', 'input').value;
  $('vpn-source-file').hidden = source !== 'file';
  $('vpn-source-text').hidden = source !== 'text';
  $('vpn-import-text', 'textarea').placeholder = t(kind === 'openvpn' ? 'options.vpn.pasteOpenvpn' : 'options.vpn.pasteWireguard');
}

async function openVpnImport(): Promise<void> {
  closeVpnEditor();
  // reset() restores the markup's values, which is where the mesh defaults live.
  $('vpn-import-form', 'form').reset();
  $('vpn-import-filename').textContent = t('options.vpn.noFile');
  await fillAccessSelects($('vpn-import-users', 'select'), $('vpn-import-groups', 'select'), ['all'], ['all']);
  updateVpnImportForm();
  $('vpn-import').style.display = 'block';
  $('vpn-import').scrollIntoView({ behavior: 'smooth', block: 'start' });
}

function closeVpnImport(): void {
  $('vpn-import').style.display = 'none';
}

/**
 * Send a file through the chunked upload and return what the import takes to find it.
 * @param file The config file.
 * @returns The upload's id and how many chunks it took.
 */
async function uploadVpnFile(file: File): Promise<{ upload_id: unknown; total_chunks: number }> {
  const { upload_id: uploadId } = fields(await secureFetch('/api/upload/initiate', {
    method: 'POST',
    body: JSON.stringify({ filename: file.name, total_size: file.size }),
  }));
  const total = Math.max(1, Math.ceil(file.size / VPN_CHUNK_BYTES));
  for (let i = 0; i < total; i++) {
    const chunk = file.slice(i * VPN_CHUNK_BYTES, Math.min((i + 1) * VPN_CHUNK_BYTES, file.size));
    const chunkDataB64 = await new Promise<string>((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(typeof reader.result === 'string' ? reader.result.split(',')[1] || '' : '');
      reader.onerror = reject;
      reader.readAsDataURL(chunk);
    });
    await secureFetch('/api/upload/chunk', {
      method: 'POST',
      body: JSON.stringify({ upload_id: uploadId, chunk_index: i, chunk_data_b64: chunkDataB64 }),
    });
  }
  return { upload_id: uploadId, total_chunks: total };
}

/**
 * The config to import: the chosen file, or the pasted text as a file of the chosen type.
 * @returns The file, or null where none is chosen or pasted.
 */
function vpnImportSource(): File | null {
  const kind = $('vpn-import-kind', 'select').value;
  if (query(document, 'input[name="vpn-source"]:checked', 'input').value === 'file') {
    return $('vpn-import-file', 'input').files?.[0] || null;
  }
  const text = $('vpn-import-text', 'textarea').value.trim();
  if (!text) return null;
  return new File([`${text}\n`], kind === 'openvpn' ? 'pasted.ovpn' : 'pasted.conf', { type: 'text/plain' });
}

/** Make the profile the mesh fields describe; it is an address and a key, so nothing is uploaded. */
async function importVpnMesh(): Promise<void> {
  const button = $('vpn-import-save-btn', 'button');
  button.disabled = true;
  const label = query(button, 'span');
  const idle = label.textContent;
  label.textContent = t('options.vpn.importing');
  try {
    const profile = fields(await secureFetch('/api/admin/vpn/mesh', {
      method: 'POST',
      body: JSON.stringify({
        name: $('vpn-import-name', 'input').value.trim(),
        kind: $('vpn-import-kind', 'select').value,
        control_url: $('vpn-import-control-url', 'input').value.trim(),
        join_key: $('vpn-import-join-key', 'input').value.trim(),
        hostname: $('vpn-import-mesh-hostname', 'input').value.trim(),
        tags: $('vpn-import-mesh-tags', 'input').value.trim(),
        direct: $('vpn-import-mesh-direct', 'input').checked,
        egress: $('vpn-import-mesh-egress', 'select').value,
        exit_node: $('vpn-import-mesh-exit', 'input').value.trim(),
        users: readAccess($('vpn-import-users', 'select')),
        groups: readAccess($('vpn-import-groups', 'select')),
      }),
    }));
    displayStatus(t('options.vpn.imported', { count: 1 }));
    closeVpnImport();
    await refreshVpnProfiles();
    void openVpnEditor(adminData.vpnProfiles.find((p) => p.id === profile.id) || profile);
  } catch (error) {
    await writeFailed(error, t('options.vpn.importFailed', { error: messageOf(error) }), refreshVpnProfiles);
  } finally {
    button.disabled = false;
    label.textContent = idle;
  }
}

async function importVpnProfile(): Promise<void> {
  const form = $('vpn-import-form', 'form');
  if (!form.reportValidity()) return;
  if (isVpnMeshKind($('vpn-import-kind', 'select').value)) {
    await importVpnMesh();
    return;
  }
  const file = vpnImportSource();
  if (!file) {
    displayStatus(t('options.vpn.noConfig'), true);
    return;
  }
  const button = $('vpn-import-save-btn', 'button');
  button.disabled = true;
  const label = query(button, 'span');
  const idle = label.textContent;
  label.textContent = t('options.vpn.importing');
  try {
    const upload = await uploadVpnFile(file);
    const profiles = recordsOf(await secureFetch('/api/admin/vpn/import', {
      method: 'POST',
      body: JSON.stringify({
        ...upload,
        name: $('vpn-import-name', 'input').value.trim(),
        kind: $('vpn-import-kind', 'select').value,
        filename: file.name,
        username: $('vpn-import-username', 'input').value.trim(),
        password: $('vpn-import-password', 'input').value,
        users: readAccess($('vpn-import-users', 'select')),
        groups: readAccess($('vpn-import-groups', 'select')),
      }),
    }));
    displayStatus(t('options.vpn.imported', { count: profiles.length }));
    closeVpnImport();
    await refreshVpnProfiles();
    if (profiles.length === 1) void openVpnEditor(adminData.vpnProfiles.find((p) => p.id === profiles[0].id) || profiles[0]);
  } catch (error) {
    await writeFailed(error, t('options.vpn.importFailed', { error: messageOf(error) }), refreshVpnProfiles);
  } finally {
    button.disabled = false;
    label.textContent = idle;
  }
}

async function openVpnEditor(profile: Fields): Promise<void> {
  const text = (value: unknown): string => stringOr(value) ?? '';
  closeVpnImport();
  vpnEditor.profile = profile;
  vpnEditor.published = listOf(profile.published).map(String);
  vpnEditor.endpoints = recordsOf(profile.endpoints).map((e) => ({ ...e, id: String(e.id), label: text(e.label), host: text(e.host), public_key: text(e.public_key), preshared_key: null }));
  vpnEditor.added = 0;
  vpnEditor.search = '';
  $('vpn-editor-title').textContent = t('options.vpn.editTitle', { name: profile.name });
  $('vpn-name', 'input').value = inputText(profile.name);
  $('vpn-max-tunnels', 'input').value = inputText(profile.max_tunnels);
  await fillAccessSelects($('vpn-users', 'select'), $('vpn-groups', 'select'), listOf(profile.users), listOf(profile.groups));
  $('vpn-username', 'input').value = '';
  $('vpn-password', 'input').value = '';
  $('vpn-username', 'input').placeholder = profile.has_credentials ? t('options.vpn.credentialsKept') : '';
  $('vpn-credentials').style.display = profile.kind === 'openvpn' ? '' : 'none';
  $('vpn-credentials-password').style.display = profile.kind === 'openvpn' ? '' : 'none';
  $('vpn-join-key', 'input').value = '';
  // A plane expires its keys, so the one field a mesh profile is edited for is its key.
  const mesh = isVpnMeshKind(profile.kind);
  $('vpn-join-key-field').style.display = mesh ? '' : 'none';
  $('vpn-plane-field').style.display = mesh ? '' : 'none';
  // The plane a profile joined is fixed, but where its sessions go for the rest is not.
  $('vpn-egress-field').style.display = mesh ? '' : 'none';
  $('vpn-egress', 'select').value = String(profile.mesh_egress || 'direct');
  $('vpn-exit-node', 'input').value = inputText(profile.mesh_exit_node || '');
  showVpnExitField();
  $('vpn-plane').textContent = textOf(profile.control_url || '');
  // A mesh profile's one endpoint is its plane, derived from that address: there is nothing to
  // publish, order, or edit, so the section that does those things is not shown.
  $('vpn-endpoints-section').style.display = mesh ? 'none' : '';
  $('vpn-endpoint-search', 'input').value = '';
  renderVpnEndpoints();
  $('vpn-editor').style.display = 'block';
  $('vpn-editor').scrollIntoView({ behavior: 'smooth', block: 'start' });
}

/** Show the peer to leave by only where a mesh profile's sessions are set to leave by one. */
function showVpnExitField(): void {
  const mesh = $('vpn-egress-field').style.display !== 'none';
  const byPeer = mesh && $('vpn-egress', 'select').value === 'exit';
  $('vpn-exit-field').style.display = byPeer ? '' : 'none';
  $('vpn-exit-node', 'input').required = byPeer;
}


function closeVpnEditor(): void {
  $('vpn-editor').style.display = 'none';
  vpnEditor.profile = null;
  vpnEditor.endpoints = [];
}

/**
 * List the endpoints that match the search as editable rows, the published ones with their place in the offer.
 * @param focusLast Put the cursor in the last row's host, for a row just added.
 */
function renderVpnEndpoints(focusLast = false): void {
  const box = $('vpn-endpoints');
  const profile = vpnEditor.profile;
  if (!profile) return;
  const wireguard = profile.kind === 'wireguard';
  box.className = `vpn-endpoints ${String(profile.kind)}`;
  const term = vpnEditor.search.toLowerCase();
  const all = vpnEditor.endpoints;
  const shown = all.map((endpoint, index) => ({ endpoint, index }))
    .filter(({ endpoint }) => !term || endpoint.label.toLowerCase().includes(term) || endpoint.host.toLowerCase().includes(term))
    .slice(0, 500);
  $('vpn-endpoints-summary').textContent = `${t('options.vpn.allEndpoints', { count: shown.length, total: all.length })} · ${t('options.vpn.publishedCount', { count: vpnEditor.published.length, total: all.length })}`;
  // The heads over the columns are for the eye; each field says its own, and whose it is.
  const said = (key: string, endpoint: VpnEndpoint): string => `aria-label="${escapeHtml(`${t(`options.vpn.${key}`)}: ${endpoint.label || endpoint.host || endpoint.id}`)}"`;
  const field = (index: number, name: string, value: unknown, extra = ''): string => `<input type="text" data-index="${index}" data-field="${name}" value="${escapeHtml(value)}" ${extra}>`;
  const head = `
      <div class="vpn-endpoint head">
        <span>${escapeHtml(t('options.vpn.offer'))}</span><span>${escapeHtml(t('options.vpn.label'))}</span><span>${escapeHtml(t('options.vpn.host'))}</span><span>${escapeHtml(t('options.vpn.port'))}</span>
        ${wireguard ? `<span>${escapeHtml(t('options.vpn.publicKey'))}</span><span>${escapeHtml(t('options.vpn.presharedKey'))}</span>` : `<span>${escapeHtml(t('options.vpn.proto'))}</span>`}<span></span>
      </div>`;
  const list = head + shown.map(({ endpoint, index }) => {
    const order = vpnEditor.published.indexOf(endpoint.id);
    const psk = endpoint.preshared_key !== null ? endpoint.preshared_key : '';
    const pskHint = endpoint.has_preshared_key && endpoint.preshared_key === null ? t('options.vpn.keyKept') : '';
    return `
      <div class="vpn-endpoint">
        <label class="vpn-endpoint-pick"><input type="checkbox" ${said('offer', endpoint)} data-endpoint="${escapeHtml(endpoint.id)}"${order >= 0 ? ' checked' : ''}>${order >= 0 ? `<span class="vpn-endpoint-order">#${order + 1}</span>` : ''}</label>
        ${field(index, 'label', endpoint.label, `maxlength="120" ${said('label', endpoint)}`)}
        ${field(index, 'host', endpoint.host, `required maxlength="253" ${said('host', endpoint)}`)}
        <input type="number" data-index="${index}" data-field="port" ${said('port', endpoint)} value="${Number(endpoint.port) || ''}" min="1" max="65535" required>
        ${wireguard
    ? `${field(index, 'public_key', endpoint.public_key, `required maxlength="120" spellcheck="false" ${said('publicKey', endpoint)}`)}<input type="password" data-index="${index}" ${said('presharedKey', endpoint)} data-field="preshared_key" value="${escapeHtml(psk)}" placeholder="${escapeHtml(pskHint)}" maxlength="120" autocomplete="new-password">`
    : `<select data-index="${index}" data-field="proto" ${said('proto', endpoint)}><option value="udp"${endpoint.proto === 'udp' ? ' selected' : ''}>UDP</option><option value="tcp"${endpoint.proto === 'tcp' ? ' selected' : ''}>TCP</option></select>`}
        <button type="button" class="danger icon" data-remove="${index}" title="${escapeHtml(t('options.vpn.removeEndpoint'))}"><i class="fas fa-times"></i></button>
      </div>`;
  }).join('');
  keepFocus(box, () => { box.innerHTML = list; });
  if (focusLast) {
    const inputs = queryAll(box, 'input[data-field="host"]');
    if (inputs.length) inputs[inputs.length - 1].focus();
  }
}

function addVpnEndpoint(): void {
  const profile = vpnEditor.profile;
  vpnEditor.added += 1;
  vpnEditor.endpoints.push({
    id: `new-${vpnEditor.added}`, label: '', host: '', port: profile?.kind === 'wireguard' ? 51820 : 1194, proto: 'udp',
    public_key: '', preshared_key: null, allowed_ips: '0.0.0.0/0', has_preshared_key: false,
  });
  vpnEditor.search = '';
  $('vpn-endpoint-search', 'input').value = '';
  renderVpnEndpoints(true);
}

/**
 * The endpoints as the server takes them back.
 * @returns The endpoints; `null` when a row is not valid, which it then shows.
 */
function vpnEndpointsPayload(): Fields[] | null {
  const box = $('vpn-endpoints');
  const bad = queryAll(box, 'input', 'input').find((input) => !input.checkValidity());
  if (bad) {
    bad.reportValidity();
    return null;
  }
  const incomplete = vpnEditor.endpoints.find((e) => !e.host.trim() || !(Number(e.port) >= 1 && Number(e.port) <= 65535) || (vpnEditor.profile?.kind === 'wireguard' && !e.public_key.trim()));
  if (incomplete) {
    displayStatus(t('options.vpn.endpointIncomplete', { label: incomplete.label || incomplete.host || '?' }), true);
    return null;
  }
  return vpnEditor.endpoints.map((e) => ({
    id: e.id, label: e.label.trim(), host: e.host.trim(), port: Number(e.port), proto: e.proto,
    public_key: e.public_key.trim(), preshared_key: e.preshared_key, allowed_ips: e.allowed_ips || '0.0.0.0/0',
  }));
}

/**
 * Save the profile. With `stay`, the editor reopens on the saved profile instead of closing,
 * for a step that needs the edits on the server first.
 * @param stay Reopen the editor on the saved profile.
 * @returns The saved profile, or null where nothing was saved.
 */
async function saveVpnProfile(stay = false): Promise<Fields | null> {
  const profile = vpnEditor.profile;
  if (!profile) return null;
  const form = $('vpn-editor-form', 'form');
  // The kept user name and password are replaced together, or one of the two would be lost.
  const [userField, passwordField] = [$('vpn-username', 'input'), $('vpn-password', 'input')];
  userField.required = passwordField.value !== '';
  passwordField.required = userField.value.trim() !== '';
  if (!form.reportValidity()) return null;
  // A mesh profile's endpoint follows its plane, so the editor neither shows nor sends one.
  const mesh = isVpnMeshKind(profile.kind);
  const endpoints = mesh ? null : vpnEndpointsPayload();
  if (!mesh && !endpoints) return null;
  const payload: Fields = {
    name: $('vpn-name', 'input').value.trim(),
    max_tunnels: Number($('vpn-max-tunnels', 'input').value) || 0,
    users: readAccess($('vpn-users', 'select')),
    groups: readAccess($('vpn-groups', 'select')),
  };
  if (!mesh) {
    payload.endpoints = endpoints;
    payload.published = vpnEditor.published;
  } else {
    payload.egress = $('vpn-egress', 'select').value;
    payload.exit_node = $('vpn-exit-node', 'input').value.trim();
  }
  const username = $('vpn-username', 'input').value.trim();
  if (username) {
    payload.username = username;
    payload.password = $('vpn-password', 'input').value;
  }
  const joinKey = $('vpn-join-key', 'input').value.trim();
  if (joinKey) payload.join_key = joinKey;
  try {
    const saved = fields(await secureFetch(`/api/admin/vpn/${String(profile.id)}`, { method: 'PUT', body: JSON.stringify(payload) }));
    if (!stay) {
      displayStatus(t('options.vpn.saved', { name: payload.name }));
      closeVpnEditor();
    }
    await refreshVpnProfiles();
    if (stay) await openVpnEditor(saved);
    return saved;
  } catch (error) {
    await writeFailed(error, t('options.vpn.saveFailed', { error: messageOf(error) }), refreshVpnProfiles);
    return null;
  }
}

/**
 * Add the endpoints of another config file: the edits so far are saved first, so none is lost.
 * @param file The config file.
 */
async function addVpnEndpointsFromFile(file: File): Promise<void> {
  const saved = await saveVpnProfile(true);
  if (!saved) return;
  try {
    const upload = await uploadVpnFile(file);
    const before = listOf(saved.endpoints).length;
    const profile = fields(await secureFetch(`/api/admin/vpn/${String(saved.id)}/endpoints`, { method: 'POST', body: JSON.stringify({ ...upload, filename: file.name }) }));
    displayStatus(t('options.vpn.endpointsAdded', { count: listOf(profile.endpoints).length - before }));
    await refreshVpnProfiles();
    await openVpnEditor(profile);
  } catch (error) {
    await writeFailed(error, t('options.vpn.importFailed', { error: messageOf(error) }), refreshVpnProfiles);
  }
}

async function saveProotCatalog(): Promise<boolean | undefined> {
  const nameInput = $('proot-catalog-name', 'input');
  const name = nameInput.value.trim();
  if (!name) return nameInput.reportValidity();
  const payload = { name, auto_update: $('proot-catalog-auto-update', 'input').checked, apps: prootEditor.apps };
  try {
    await secureFetch(prootEditor.id ? `/api/admin/proot/catalogs/${String(prootEditor.id)}` : '/api/admin/proot/catalogs', {
      method: prootEditor.id ? 'PUT' : 'POST',
      body: JSON.stringify(payload),
    });
    displayStatus(t('options.status.catalogSaved', { name }));
    closeProotEditor();
    await refreshProotCatalogs();
  } catch (error) {
    await writeFailed(error, t('options.status.catalogSaveFailed', { error: messageOf(error) }), refreshProotCatalogs);
  }
  return undefined;
}

// An uploaded icon is kept by the server as `/api/app_icon/<id>`; `data:` is one picked and not saved yet.
const ICON_MAX_BYTES = 4_000_000;
const isCustomIcon = (logo: string): boolean => logo.startsWith('data:') || logo.startsWith('/api/app_icon/');

/**
 * Read a picture picked as an application's icon into a `data:` URL; `null`, with the reason shown, for one that is not taken.
 * @param file The picked file, or none.
 * @returns The data URL, or null.
 */
function readIconFile(file: File | undefined): Promise<string | null> {
  return new Promise((resolve) => {
    if (!file) {
      resolve(null);
    } else if (!file.type.startsWith('image/') || file.size > ICON_MAX_BYTES) {
      displayStatus(t('options.modals.iconRefused'), true);
      resolve(null);
    } else {
      const reader = new FileReader();
      reader.onload = () => resolve(typeof reader.result === 'string' ? reader.result : null);
      reader.onerror = () => resolve(null);
      reader.readAsDataURL(file);
    }
  });
}

// The logo the install dialog saves, and the store's, which an empty one shows.
const installIcon = { value: '', store: '' };

async function showInstallIcon(value: string): Promise<void> {
  installIcon.value = value;
  $('install-icon-reset').hidden = !isCustomIcon(value);
  const shown = value || installIcon.store;
  const src = shown.startsWith('data:') ? shown : await formatLogoSrc(shown);
  if (installIcon.value === value) $('install-icon-preview', 'img').src = src;
}

/**
 * Open the install dialog: on an application of a store or typed by hand, or on an installed one to edit.
 * @param appData The store's application; none where an installed one is edited.
 * @param existingInstall The installed application to edit.
 * @param isManual Whether the application is typed by hand rather than taken from a store.
 */
function showInstallModal(appData: Fields | null, existingInstall: Fields | null = null, isManual = false): void {
  const editing = existingInstall;
  const editingConfig = fields(editing?.provider_config);
  const storeConfig = fields(appData?.provider_config);
  $('manual-install-note').style.display = isManual ? 'block' : 'none';
  $('app-install-modal-title').textContent = editing
    ? t('options.modals.editAppTitle', { appName: editing.name })
    : t('options.modals.installAppTitle', { appName: appData?.name });

  $('install-app-id', 'input').value = editing ? inputText(editing.id) : '';
  $('install-source-app-id', 'input').value = inputText(editing ? editing.source_app_id : appData?.id);
  $('install-source-name', 'input').value = editing ? inputText(editing.source)
    : (isManual ? 'manual' : shownStore);
  $('install-app-name', 'input').value = inputText(editing ? editing.name : appData?.name);
  $('install-app-image', 'input').value = inputText(editing ? editingConfig.image : storeConfig.image);
  const storeApp = editing ? adminData.availableApps.find((a) => a.id === editing.source_app_id) : appData;
  installIcon.store = String(storeApp?.logo || '');
  void showInstallIcon(editing ? String(editing.logo || '') : installIcon.store);

  $('install-gpu-support', 'input').checked = Boolean(editing
    ? (editingConfig.nvidia_support || editingConfig.dri3_support)
    : (storeConfig.nvidia_support || storeConfig.dri3_support));
  $('install-home-support', 'input').checked = editing ? Boolean(editing.home_directories) : true;
  $('install-url-support', 'input').checked = Boolean(editing ? editingConfig.url_support : storeConfig.url_support);
  $('install-open-support', 'input').checked = Boolean(editing ? editingConfig.open_support : storeConfig.open_support);
  $('install-auto-update', 'input').checked = editing ? Boolean(editing.auto_update) : true;

  $('install-app-users', 'input').value = editing ? listOf(editing.users).join(',') : 'all';
  $('install-app-groups', 'input').value = editing ? listOf(editing.groups).join(',') : 'all';

  const templateSelect = $('install-app-template', 'select');
  templateSelect.innerHTML = '';
  if (adminData.appTemplates.length > 0) {
    adminData.appTemplates.forEach((template) => {
      const option = document.createElement('option');
      option.value = String(template.name);
      option.textContent = textOf(template.name);
      templateSelect.appendChild(option);
    });
  } else {
    templateSelect.innerHTML = `<option value="">${escapeHtml(t('common.none'))}</option>`;
  }
  templateSelect.disabled = adminData.appTemplates.length === 0;

  const policySelect = $('install-browser-policy', 'select');
  policySelect.innerHTML = '';
  policySelect.add(new Option(t('options.modals.browserPolicyNone'), ''));
  adminData.browser_policies.forEach((policy) => policySelect.add(new Option(textOf(policy.name), String(policy.id))));
  policySelect.value = String((editing && editing.browser_policy) || '');

  if (editing) {
    templateSelect.value = String(editing.app_template || (adminData.appTemplates.length > 0 ? adminData.appTemplates[0].name : ''));
  } else if (adminData.appTemplates.length > 0) {
    const defaultTemplate = adminData.appTemplates.find((tpl) => tpl.name === 'Default');
    templateSelect.value = String(defaultTemplate ? defaultTemplate.name : adminData.appTemplates[0].name);
  }

  const autostartTextArea = $('install-autostart-script', 'textarea');
  const autostartWaylandTextArea = $('install-autostart-wayland-script', 'textarea');
  const placeholder = 'program ${SEALSKIN_FILE:+"$SEALSKIN_FILE"} ${SEALSKIN_URL:+"$SEALSKIN_URL"}';
  autostartTextArea.placeholder = placeholder;
  autostartWaylandTextArea.placeholder = placeholder;

  const source = editing ? editingConfig : storeConfig;
  autostartTextArea.value = decodeB64(source.custom_autostart_script_b64, 'autostart script');
  autostartWaylandTextArea.value = decodeB64(source.custom_autostart_wayland_script_b64, 'wayland autostart script');

  showForm(appInstallModal);
  markClampedDescriptions(appInstallModal);
}

const updateAsked = latest();

function showImageUpdateModal(app: Fields): void {
  const isLast = updateAsked();
  currentAppForUpdateCheck = app;
  imageUpdateModalTitle.textContent = t('options.modals.updateStatusTitle', { appName: app.name });
  imageUpdateModalBody.innerHTML = `<div class="spinner"></div><p>${t('options.modals.checkingUpdates')}</p>`;
  imageUpdateModalFooter.innerHTML = '';
  imageUpdateModal.style.display = 'block';

  secureFetch(`/api/admin/apps/installed/${String(app.id)}/check_update`, { method: 'POST' })
    .then((answer) => {
      if (!isLast()) return;
      const data = fields(answer);
      const currentSha = data.current_sha ? String(data.current_sha).substring(0, 12) : t('common.na');
      if (data.update_available) {
        imageUpdateModalBody.innerHTML = `
                    <p><i class="fas fa-arrow-alt-circle-up" style="color: var(--color-success-text);"></i> ${t('options.modals.updateAvailable')}</p>
                    <p>${t('options.modals.yourVersion', { sha: `<span class="sha-display">${currentSha}</span>` })}</p>
                    <p>${t('options.modals.latestAvailable')}</p>
                `;
        imageUpdateModalFooter.innerHTML = `
                    <button class="primary" id="pull-latest-image-btn">${t('options.modals.pullLatest')}</button>
                `;
      } else {
        imageUpdateModalBody.innerHTML = `
                    <p><i class="fas fa-check-circle" style="color: var(--color-success-text);"></i> ${t('options.modals.upToDate')}</p>
                    <p>${t('options.modals.currentVersion', { sha: `<span class="sha-display">${currentSha}</span>` })}</p>
                `;
      }
    })
    .catch((error: unknown) => {
      if (!isLast()) return;
      imageUpdateModalBody.innerHTML = `
                <p><i class="fas fa-exclamation-circle" style="color: var(--color-danger-text);"></i> ${t('options.modals.errorChecking')}</p>
                <p style="color: var(--text-muted); font-size: 0.9em;">${escapeHtml(messageOf(error))}</p>
            `;
    });
}

async function handlePullLatestImage(): Promise<void> {
  if (!currentAppForUpdateCheck) return;
  const isLast = updateAsked();

  imageUpdateModalBody.innerHTML = `<div class="spinner"></div><p>${t('options.modals.pullingLatest')}</p>`;
  imageUpdateModalFooter.innerHTML = '';

  try {
    const data = fields(await secureFetch(`/api/admin/apps/installed/${String(currentAppForUpdateCheck.id)}/pull_latest`, { method: 'POST' }));
    const newSha = data.new_sha ? String(data.new_sha).substring(0, 12) : t('common.na');
    if (isLast()) {
      imageUpdateModalBody.innerHTML = `
            <p><i class="fas fa-check-circle" style="color: var(--color-success-text);"></i> ${t('options.modals.pullComplete')}</p>
            <p>${t('options.modals.newVersion', { sha: `<span class="sha-display">${newSha}</span>` })}</p>
        `;
    }
    await refreshAppData();
  } catch (error) {
    if (isLast()) {
      imageUpdateModalBody.innerHTML = `
            <p><i class="fas fa-exclamation-circle" style="color: var(--color-danger-text);"></i> ${t('options.modals.errorPulling')}</p>
            <p style="color: var(--text-muted); font-size: 0.9em;">${escapeHtml(messageOf(error))}</p>
        `;
    }
  } finally {
    if (isLast()) imageUpdateModalFooter.innerHTML = `<button type="button" class="primary close-button" data-modal-id="image-update-modal">${t('common.close')}</button>`;
  }
}

async function renderPinnedBehaviorTable(): Promise<void> {
  const tbody = query(document, '#pinned-behavior-table tbody');
  try {
    const allItems = await bridge.storageGet(null);
    const pinnedItems = Object.entries(fields(allItems)).filter(([key]) => key.startsWith('workflow_profile_'));

    if (pinnedItems.length === 0) {
      tbody.innerHTML = `<tr class="empty-row"><td colspan="3" style="text-align:center; padding: 2rem;">${t('options.placeholders.noPinned')}</td></tr>`;
      return;
    }

    if (!isLoggedIn) {
      tbody.innerHTML = `<tr class="empty-row"><td colspan="3" style="text-align:center;">${escapeHtml(t('options.placeholders.errorLoading'))}</td></tr>`;
      return;
    }

    const appsData = await secureFetch('/api/applications', { method: 'POST', body: JSON.stringify({}) });
    const appNameMap = new Map(recordsOf(appsData).map((app) => [app.id, app.name]));

    tbody.innerHTML = pinnedItems.map(([key, value]) => {
      let triggerText;
      if (key === 'workflow_profile_simple') triggerText = t('options.pinned.triggerSimple');
      else if (key === 'workflow_profile_url') triggerText = t('options.pinned.triggerUrl');
      else triggerText = t('options.pinned.triggerFile', { fileType: key.replace('workflow_profile_.', '') });

      const { appId } = fields(value);
      const appName = appNameMap.get(appId) || t('options.pinned.unknownApp', { appId: String(appId || '').substring(0, 8) });

      return `
                    <tr>
                        <td>${escapeHtml(triggerText)}</td>
                        <td><bdi>${escapeHtml(appName)}</bdi></td>
                        <td class="actions-cell">
                            <button class="danger" data-storage-key="${escapeHtml(key)}">${t('common.delete')}</button>
                        </td>
                    </tr>
                `;
    }).join('');
  } catch (error) {
    tbody.innerHTML = `<tr class="empty-row"><td colspan="3" style="text-align:center;">${escapeHtml(t('options.placeholders.errorLoading'))}</td></tr>`;
    console.error('Error rendering pinned behaviors:', error);
  }
}

async function openTab(tabName: string): Promise<void> {
  if (installedAppsPollingInterval) {
    clearInterval(installedAppsPollingInterval);
    installedAppsPollingInterval = null;
  }
  clearInterval(labPoll);
  clearInterval(prootPoll);
  prootPoll = undefined;

  const oldActiveTab = document.querySelector('.tab-content.active');
  if (oldActiveTab && oldActiveTab.id === 'InstalledApps' && tabName !== 'InstalledApps') {
    const searchInput = $('installedApps-search', 'input');
    if (searchInput.dataset.transient) {
      searchInput.value = '';
      searchInput.dispatchEvent(new Event('input'));
      delete searchInput.dataset.transient;
    }
  }

  document.querySelectorAll('.tab-content').forEach((tab) => tab.classList.remove('active'));
  document.querySelectorAll('.nav-link').forEach((link) => {
    link.classList.remove('active');
    link.removeAttribute('aria-current');
  });
  $(tabName).classList.add('active');
  const link = query(document, `.nav-link[data-tabname="${tabName}"]`);
  link.classList.add('active');
  link.setAttribute('aria-current', 'page');
  // On a phone the sections are a strip, and one opened by the page itself may be past its end.
  link.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  markClampedDescriptions($(tabName));

  if (tabName === 'Home' && isLoggedIn) {
    await refreshHomeDirs();
  } else if (tabName === 'Sessions' && isLoggedIn) {
    await refreshSessions();
  } else if (tabName === 'InstalledApps') {
    if (adminData.installedApps.length === 0) await refreshAppData();
    if (!installedAppsPollingInterval && showing('InstalledApps') && adminData.installedApps.some((app) => app.pull_status === 'pulling')) {
      installedAppsPollingInterval = setInterval(refreshInstalledApps, 3000);
    }
  } else if (tabName === 'AppStore') {
    if (adminData.appStores.length === 0) await refreshAppData();
  } else if (tabName === 'ProotApps') {
    await refreshProotCatalogs();
  } else if (tabName === 'Vpn') {
    await refreshVpnProfiles();
  } else if (tabName === 'PinnedBehavior') {
    await renderPinnedBehaviorTable();
  } else if (tabName === 'AppTemplates') {
    await initializeAppTemplatesTab();
  } else if (tabName === 'AppLaboratory') {
    initializeAppLaboratoryTab();
  } else if (tabName === 'WebLaboratory') {
    await openWebLab();
  } else if (tabName === 'CollaborationProfiles') {
    await openCollaborationProfiles({
      t,
      setProfiles: (profiles) => {
        adminData.collaboration_profiles = profiles;
        populateCatalogDropdowns();
      },
    });
  } else if (tabName === 'BrowserPolicies') {
    await openBrowserPolicies({ t, locale: info.locale, setPolicies: (policies) => { adminData.browser_policies = policies; } });
  } else if (tabName === 'Bakery') {
    await openBakery({ t, apps: () => adminData.installedApps, refreshApps: refreshAppData });
  } else if (tabName === 'Cluster' || tabName === 'SignIn') {
    await refreshCluster();
  } else if (tabName === 'Branding') {
    await loadBranding();
  } else if (tabName === 'ApplicationKeys') {
    await renderKeysTab();
  } else if (tabName === 'Audit') {
    await refreshAudit();
  }
}

function applyMobileLayout(): void {
  const searchSelect = findById('searchEngineDashboard');
  const formGroup = searchSelect?.closest('.form-group');
  if (formGroup && formGroup.parentElement) formGroup.parentElement.style.display = 'none';

  const safeAreaPad = addMobileSafeArea();
  const optionsContainer = document.querySelector('.options-container');
  if (optionsContainer instanceof HTMLElement) {
    optionsContainer.style.height = `calc(100vh - ${safeAreaPad.style.paddingTop})`;
  }
}

/**
 * The pick bookmarklet, serialized into its link and run in the page it is
 * clicked on. The next click on a link opens that link here; on an image,
 * video, or audio, or a Shift-click on a link, the page fetches the file with
 * its own cookies and hands it to `receive.html`. What the page cannot fetch
 * opens as a link, and what has no web address sends the page itself. Chrome
 * and Firefox keep clicks on a media element's own controls from the page, so
 * each audio or video that shows them is covered by a shield until the click.
 * It runs as its own source in another page, so it names nothing of this module.
 * @param app The web app's address.
 * @param hint The banner shown until the click.
 */
function pickForSealSkin(app: string, hint: string): void {
  const banner = document.createElement('div');
  const shields = new Map<Element, Element>([...document.querySelectorAll('audio[controls], video[controls]')].map((media): [Element, Element] => {
    const shield = document.createElement('div');
    const box = media.getBoundingClientRect();
    shield.style.cssText = `position:absolute;left:${box.left + scrollX}px;top:${box.top + scrollY}px;width:${box.width}px;height:${box.height}px;z-index:2147483646;cursor:pointer`;
    return [shield, media];
  }));
  const stop = (): void => {
    banner.remove();
    shields.forEach((media, shield) => shield.remove());
    removeEventListener('click', onClick, true);
    removeEventListener('keydown', onKey, true);
  };
  const onKey = (event: KeyboardEvent): void => { if (event.key === 'Escape') stop(); };
  const onClick = (event: MouseEvent): void => {
    const { target } = event;
    const element = target instanceof Element ? target : null;
    const media = (element && shields.get(element)) || element?.closest('img, video, audio');
    const anchor = element?.closest('a[href]');
    const link = anchor instanceof HTMLAnchorElement ? anchor : null;
    if (target !== banner && !media && !link) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    stop();
    if (!media && !link) return;
    const picked = event.shiftKey && link ? link : media || link;
    const url = picked === link && link ? link.href
      : media instanceof HTMLMediaElement || media instanceof HTMLImageElement ? media.currentSrc || media.src : '';
    const web = /^https?:/.test(url);
    const address = `${app}?url=${encodeURIComponent(web ? url : location.href)}`;
    if (picked === link && link && !event.shiftKey && !link.hasAttribute('download')) {
      open(address);
      return;
    }
    const tab = open(`${app}receive.html?from=${encodeURIComponent(location.origin)}#${encodeURIComponent(address)}`);
    const ready = new Promise<void>((resolve) => {
      addEventListener('message', function listen(message: MessageEvent<unknown>) {
        if (message.source !== tab || message.origin !== new URL(app).origin || message.data !== 'sealskin-receive') return;
        removeEventListener('message', listen);
        resolve();
      });
    });
    fetch(url).then(async (response) => {
      if (!response.ok) throw new Error(response.statusText);
      const header = response.headers.get('content-disposition') || '';
      const encoded = /filename\*=UTF-8''([^;]+)/i.exec(header);
      const plain = /filename="?([^";]+)/i.exec(header);
      const name = (encoded && decodeURIComponent(encoded[1])) || (plain && plain[1]) || (picked === link && link?.download)
        || (web && decodeURIComponent(new URL(url).pathname.split('/').pop() ?? '')) || 'file';
      const blob = await response.blob();
      await ready;
      tab?.postMessage({ file: new File([blob], name, { type: blob.type }) }, new URL(app).origin);
    }).catch(() => { if (tab) tab.location = address; });
  };
  banner.textContent = hint;
  banner.style.cssText = 'position:fixed;top:0;left:0;right:0;z-index:2147483647;padding:12px;text-align:center;font:15px/1.4 system-ui,sans-serif;color:#fff;background:#a82a69;cursor:pointer';
  document.body.append(banner, ...shields.keys());
  addEventListener('click', onClick, true);
  addEventListener('keydown', onKey, true);
}

/**
 * The web app's stand-ins for the context menu: a bookmarklet that opens the
 * current page (or searches the selection) here, one that picks a link or a
 * file on the page, and `web+sealskin:` links.
 */
function applyWebLayout(): void {
  $('web-card').style.display = '';
  // Keys are made on the web alone: the extension and the app only hold one.
  $('keys-tab-button').style.display = '';
  // No connection to change and no key to give a user: the server signs both in.
  changeConnectionButton.style.display = 'none';
  $('sign-out-button').style.display = '';
  $('newUserKeyGroup').style.display = 'none';
  // The web app's laboratory opens its session in a tab; the other shells keep the framed one.
  query(document, '.nav-link[data-tabname="AppLaboratory"]').dataset.tabname = 'WebLaboratory';
  const app = new URL('./', location.href).href;
  const bookmarklet = $('web-bookmarklet', 'a');
  // A javascript: URL is percent-decoded before it runs, so a `%` in the address must survive that.
  const appLiteral = JSON.stringify(app).replace(/%/g, '%25');
  bookmarklet.href = `javascript:(()=>{const s=String(getSelection()).trim();window.open(${appLiteral}+(s?'?q='+encodeURIComponent(s):'?url='+encodeURIComponent(location.href)))})()`;
  const pick = $('web-pick', 'a');
  pick.href = `javascript:(${encodeURIComponent(String(pickForSealSkin))})(${encodeURIComponent(JSON.stringify(app))},${encodeURIComponent(JSON.stringify(t('options.web.pickHint')))})`;
  [bookmarklet, pick].forEach((link) => link.addEventListener('click', (event) => event.preventDefault()));
  $('web-protocol').hidden = typeof navigator.registerProtocolHandler !== 'function';
  $('web-protocol-button').addEventListener('click', () => navigator.registerProtocolHandler('web+sealskin', `${app}?url=%s`));
}

/**
 * Give a dialog of the page the keyboard for as long as it shows, whoever shows or hides it.
 * @param modal The dialog.
 */
function tendModal(modal: HTMLElement): void {
  let release: (() => void) | null = null;
  new MutationObserver(() => {
    const shown = modal.style.display === 'block';
    if (shown && !release) {
      const first = modal.querySelector('[autofocus]');
      release = holdFocus(modal, () => { modal.style.display = 'none'; }, first instanceof HTMLElement ? first : undefined);
    } else if (!shown && release) {
      release();
      release = null;
    }
  }).observe(modal, { attributeFilter: ['style'] });
}

function bindEvents(): void {
  queryAll(document, '.nav-link').forEach((button) => {
    button.addEventListener('click', () => openTab(button.dataset.tabname ?? ''));
  });

  changeConnectionButton.addEventListener('click', () => bridge.openPage('connect'));
  $('sign-out-button').addEventListener('click', async () => {
    await secureFetch('/api/auth/signout', { method: 'POST', body: '{}' }).catch((e: unknown) => console.warn('Sign-out failed:', e));
    // The web app asks the server who is signed in and shows its sign-in.
    void bridge.openPage('connect');
  });

  searchEngineDashboardSelect.addEventListener('change', async () => {
    try {
      await bridge.updateConfig({ searchEngineUrl: searchEngineDashboardSelect.value });
      config.searchEngineUrl = searchEngineDashboardSelect.value;
      displayStatus(t('options.status.settingsSaved'), false);
    } catch (error) {
      displayStatus(String(messageOf(error)), true);
    }
  });

  // A card or a step's title that acts as a button is pressed as one.
  document.addEventListener('keydown', (event) => {
    const { target } = event;
    if ((event.key !== 'Enter' && event.key !== ' ') || !(target instanceof HTMLElement) || target.getAttribute('role') !== 'button') return;
    event.preventDefault();
    target.click();
  });
  // On the page, for a close button drawn later.
  document.addEventListener('click', (event) => {
    const modal = closestTo(event, '.close-button')?.dataset.modalId;
    if (modal) $(modal).style.display = 'none';
  });
  // A click outside a dialog closes it; a selection dragged out of a field ends there too, and is not one.
  let pressed: EventTarget | null = null;
  window.addEventListener('mousedown', (event) => { pressed = event.target; });
  window.addEventListener('click', (event) => {
    if (event.target === pressed && event.target instanceof HTMLElement && event.target.classList.contains('modal')) event.target.style.display = 'none';
  });
  queryAll(document, '.modal').forEach(tendModal);

  copyConfigBtn.addEventListener('click', () => navigator.clipboard.writeText(generatedConfigText.value)
    .then(() => displayStatus(t('options.status.copySuccess')), () => displayStatus(t('options.status.copyFailed'), true)));
  downloadConfigBtn.addEventListener('click', () => {
    const username = downloadConfigBtn.dataset.username || 'user';
    downloadBlob(new Blob([generatedConfigText.value], { type: 'application/json' }), `${username}-sealskin-config.json`);
  });

  const searchable: DrawnTable[] = ['users', 'groups', 'admins', 'installedApps', 'prootCatalogs'];
  searchable.forEach((dataType) => {
    const searchInput = findById(`${dataType}-search`, 'input');
    if (searchInput) {
      searchInput.addEventListener('input', () => {
        tableStates[dataType].searchTerm = searchInput.value;
        tableStates[dataType].currentPage = 1;
        renderTable(dataType);
      });
    }
    const pagination = findById(`${dataType}-pagination`);
    if (pagination) {
      pagination.addEventListener('click', (e) => {
        const button = closestTo(e, 'button');
        if (!button) return;
        if (button.dataset.page === 'prev') tableStates[dataType].currentPage--;
        if (button.dataset.page === 'next') tableStates[dataType].currentPage++;
        renderTable(dataType);
      });
    }
  });

  const availableSearch = $('available-apps-search', 'input');
  availableSearch.addEventListener('input', () => {
    tableStates.availableApps.searchTerm = availableSearch.value;
    renderAvailableAppsGrid();
  });

  addAdminForm.addEventListener('submit', async (event) => {
    event.preventDefault();
    const payload = {
      username: $('newAdminUsername', 'input').value.trim(),
      public_key: $('newAdminPublicKey', 'textarea').value.trim() || null,
    };
    if (!payload.username) return displayStatus(t('options.home.nameTitle'), true);
    await submitOnce(addAdminForm, async () => {
      try {
        displayStatus(t('options.status.creatingAdmin'));
        const response = fields(await secureFetch('/api/admin/admins', { method: 'POST', body: JSON.stringify(payload) }));
        const user = fields(response.user);
        displayStatus(t('options.status.adminCreated', { username: user.username }), false);
        if (response.private_key) showUserConfigModal(user, response.private_key, true);
        addAdminForm.reset();
        await refreshAdminData();
      } catch (error) {
        displayStatus(t('options.status.adminCreateFailed', { error: messageOf(error) }), true);
      }
    });
    return undefined;
  });

  tableRenderConfig.admins.tbody.addEventListener('click', async (e) => {
    const button = closestTo(e, 'button');
    if (!button) return;
    if (button.classList.contains('copy-btn')) {
      navigator.clipboard.writeText(String(button.dataset.pubkey))
        .then(() => displayStatus(t('options.status.publicKeyCopied')))
        .catch(() => displayStatus(t('options.status.keyCopyFailed'), true));
      return;
    }
    const username = button.dataset.adminname;
    if (!username) return;
    if (button.classList.contains('danger')) {
      const remove = await confirmDialog(t, {
        title: t('options.admins.deleteTitle'),
        message: t('options.admins.confirmDelete', { username }),
        confirm: t('common.delete'),
        danger: true,
      });
      if (remove) {
        try {
          await secureFetch(`/api/admin/admins/${username}`, { method: 'DELETE' });
          displayStatus(t('options.status.adminDeleted', { username }));
          await refreshAdminData();
        } catch (error) {
          displayStatus(t('options.status.adminDeleteFailed', { error: messageOf(error) }), true);
        }
      }
    } else if (button.classList.contains('secondary')) {
      if (await refreshAdminUserHomeDirs(username, true)) userHomeDirModal.style.display = 'block';
    }
  });

  addUserForm.addEventListener('submit', async (event) => {
    event.preventDefault();
    const payload = {
      username: $('newUsername', 'input').value.trim(),
      // A user of the web app signs in through the server; null has the server generate a key file.
      public_key: info.shell === 'web' ? '' : $('newUserPublicKey', 'textarea').value.trim() || null,
      settings: readUserSettings('newUser'),
    };
    if (!payload.username) return displayStatus(t('options.home.nameTitle'), true);
    await submitOnce(addUserForm, async () => {
      try {
        displayStatus(t('options.status.creatingUser'));
        const response = fields(await secureFetch('/api/admin/users', { method: 'POST', body: JSON.stringify(payload) }));
        const user = fields(response.user);
        displayStatus(t('options.status.userCreated', { username: user.username }), false);
        if (response.private_key) showUserConfigModal(user, response.private_key, true);
        addUserForm.reset();
        await refreshAdminData();
      } catch (error) {
        await writeFailed(error, t('options.status.userCreateFailed', { error: messageOf(error) }), refreshAdminData);
      }
    });
    return undefined;
  });

  tableRenderConfig.users.tbody.addEventListener('click', async (e) => {
    const button = closestTo(e, 'button', 'button');
    if (!button || button.disabled) return;
    if (button.classList.contains('copy-btn')) {
      navigator.clipboard.writeText(String(button.dataset.pubkey))
        .then(() => displayStatus(t('options.status.publicKeyCopied')))
        .catch(() => displayStatus(t('options.status.keyCopyFailed'), true));
      return;
    }
    const username = button.dataset.username;
    if (!username) return;
    if (button.dataset.action === 'keys') {
      await openUserKeys(username);
    } else if (button.dataset.action === 'approve') {
      const user = adminData.users.find((u) => u.username === username);
      if (user) openApproval(user);
    } else if (button.classList.contains('danger')) {
      const remove = await confirmDialog(t, {
        title: t('options.users.deleteTitle'),
        message: t('options.users.confirmDelete', { username }),
        confirm: t('common.delete'),
        danger: true,
      });
      if (remove) {
        try {
          await secureFetch(`/api/admin/users/${username}`, { method: 'DELETE' });
          displayStatus(t('options.status.userDeleted', { username }));
          await refreshAdminData();
        } catch (error) {
          await writeFailed(error, t('options.status.userDeleteFailed', { error: messageOf(error) }), refreshAdminData);
        }
      }
    } else if (button.classList.contains('warning')) {
      const user = adminData.users.find((u) => u.username === username);
      if (!user) return;
      $('user-edit-title').textContent = t('options.modals.editUserTitle', { username });
      $('editUsername', 'input').value = username;
      fillUserSettings('editUser', user.settings);
      const effectiveSettingsPre = $('effective-settings-pre');
      const updateEffectiveSettingsDisplay = (): void => {
        const settings = { ...readUserSettings('editUser'), provider_groups: listOf(fields(user.settings).provider_groups) };
        effectiveSettingsPre.textContent = JSON.stringify(calculateEffectiveSettings({ settings }), null, 2);
      };
      userEditForm.oninput = updateEffectiveSettingsDisplay;
      updateEffectiveSettingsDisplay();
      showForm(userEditModal);
      markClampedDescriptions(userEditModal);
    } else if (button.classList.contains('secondary')) {
      if (await refreshAdminUserHomeDirs(username, false)) userHomeDirModal.style.display = 'block';
    }
  });

  userApproveForm.addEventListener('submit', async (e) => {
    e.preventDefault();
    const username = $('approveUsername', 'input').value;
    const groups = [...$('approve-groups', 'select').selectedOptions].map((option) => option.value);
    const close = closing(userApproveModal);
    await submitOnce(userApproveForm, async () => {
      try {
        await secureFetch(`/api/admin/users/${username}/approve`, { method: 'POST', body: JSON.stringify({ groups }) });
        displayStatus(t('options.status.userApproved', { username }));
        close();
        await refreshAdminData();
      } catch (error) {
        await writeFailed(error, t('options.status.userApproveFailed', { error: messageOf(error) }), async () => {
          close();
          await refreshAdminData();
        });
      }
    });
  });

  userEditForm.addEventListener('submit', async (e) => {
    e.preventDefault();
    const username = $('editUsername', 'input').value;
    const close = closing(userEditModal);
    await submitOnce(userEditForm, async () => {
      try {
        await secureFetch(`/api/admin/users/${username}`, {
          method: 'PUT',
          body: JSON.stringify({ settings: readUserSettings('editUser') }),
        });
        displayStatus(t('options.status.userUpdated', { username }));
        close();
        await refreshAdminData();
      } catch (error) {
        await writeFailed(error, t('options.status.userUpdateFailed', { error: messageOf(error) }), async () => {
          close();
          await refreshAdminData();
        });
      }
    });
  });

  addGroupForm.addEventListener('submit', async (e) => {
    e.preventDefault();
    const groupName = $('newGroupName', 'input').value.trim();
    if (!groupName) return displayStatus(t('options.home.nameTitle'), true);
    const payload = { name: groupName, settings: readGroupSettings('newGroup') };
    await submitOnce(addGroupForm, async () => {
      try {
        await secureFetch('/api/admin/groups', { method: 'POST', body: JSON.stringify(payload) });
        displayStatus(t('options.status.groupCreated', { groupName }));
        addGroupForm.reset();
        await refreshAdminData();
      } catch (error) {
        await writeFailed(error, t('options.status.groupCreateFailed', { error: messageOf(error) }), refreshAdminData);
      }
    });
    return undefined;
  });

  tableRenderConfig.groups.tbody.addEventListener('click', async (e) => {
    const button = closestTo(e, 'button');
    if (!button) return;
    const groupName = button.dataset.groupname;
    if (!groupName) return;
    if (button.classList.contains('danger')) {
      const remove = await confirmDialog(t, {
        title: t('options.groups.deleteTitle'),
        message: t('options.groups.confirmDelete', { groupName }),
        confirm: t('common.delete'),
        danger: true,
      });
      if (remove) {
        try {
          await secureFetch(`/api/admin/groups/${groupName}`, { method: 'DELETE' });
          displayStatus(t('options.status.groupDeleted', { groupName }));
          await refreshAdminData();
        } catch (error) {
          await writeFailed(error, t('options.status.groupDeleteFailed', { error: messageOf(error) }), refreshAdminData);
        }
      }
    } else {
      const group = adminData.groups.find((g) => g.name === groupName);
      if (group) openGroupEditor(group);
    }
  });

  groupEditForm.addEventListener('submit', async (e) => {
    e.preventDefault();
    const groupName = $('editGroupName', 'input').value;
    const payload = { settings: readGroupSettings('editGroup') };
    const close = closing(groupEditModal);
    await submitOnce(groupEditForm, async () => {
      try {
        await secureFetch(`/api/admin/groups/${groupName}`, { method: 'PUT', body: JSON.stringify(payload) });
        displayStatus(t('options.status.groupUpdated', { groupName }));
        close();
        await refreshAdminData();
      } catch (error) {
        await writeFailed(error, t('options.status.groupUpdateFailed', { error: messageOf(error) }), async () => {
          close();
          await refreshAdminData();
        });
      }
    });
  });

  addHomeDirForm.addEventListener('submit', async (e) => {
    e.preventDefault();
    const homeNameInput = $('newHomeDirName', 'input');
    const homeName = homeNameInput.value.trim();
    if (!homeName) return;
    await submitOnce(addHomeDirForm, async () => {
      try {
        await secureFetch('/api/homedirs', { method: 'POST', body: JSON.stringify({ home_name: homeName }) });
        displayStatus(t('options.status.homedirCreated', { homeName }));
        homeNameInput.value = '';
        await refreshHomeDirs();
      } catch (error) {
        displayStatus(t('options.status.homedirCreateFailed', { error: messageOf(error) }), true);
      }
    });
  });

  homeDirsTbody.addEventListener('click', async (e) => {
    const button = closestTo(e, 'button');
    if (!button) return;
    const homeName = button.dataset.homedirName ?? '';

    if (button.classList.contains('manage-btn')) {
      void openPage('files', { home: homeName });
    } else if (button.classList.contains('move-btn')) {
      const cluster = myCluster;
      const elsewhere = cluster ? cluster.nodes.filter((node) => node.id !== cluster.homes[homeName]) : [];
      await moveHome(`/api/cluster/homedirs/${encodeURIComponent(homeName)}/move`, homeName, elsewhere, refreshHomeDirs);
    } else if (button.classList.contains('danger')) {
      const remove = await confirmDialog(t, {
        title: t('options.home.deleteTitle'),
        message: t('options.home.confirmDelete', { homeName }),
        confirm: t('common.delete'),
        danger: true,
      });
      if (remove) {
        try {
          await secureFetch(`/api/homedirs/${homeName}`, { method: 'DELETE' });
          displayStatus(t('options.status.homedirDeleted', { homeName }));
          await refreshHomeDirs();
        } catch (error) {
          displayStatus(t('options.status.homedirDeleteFailed', { error: messageOf(error) }), true);
        }
      }
    }
  });

  adminAddHomeDirForm.addEventListener('submit', async (e) => {
    e.preventDefault();
    if (!currentAdminManagedUser) return;
    const homeNameInput = $('adminNewHomeDirName', 'input');
    const homeName = homeNameInput.value.trim();
    if (!homeName) return;
    const { username, isAdmin: isAdminUser } = currentAdminManagedUser;
    await submitOnce(adminAddHomeDirForm, async () => {
      try {
        const path = isAdminUser ? 'admins' : 'users';
        await secureFetch(`/api/admin/${path}/${username}/homedirs`, { method: 'POST', body: JSON.stringify({ home_name: homeName }) });
        displayStatus(t('options.status.homedirCreatedFor', { homeName, username }));
        homeNameInput.value = '';
        await reloadManagedHomes(username, isAdminUser);
      } catch (error) {
        displayStatus(t('options.status.homedirCreateFailed', { error: messageOf(error) }), true);
      }
    });
  });

  userHomeDirsTbody.addEventListener('click', async (e) => {
    const button = closestTo(e, 'button');
    if (!button || !currentAdminManagedUser) return;
    const homeName = button.dataset.homedirName ?? '';
    const { username, isAdmin: isAdminUser } = currentAdminManagedUser;
    if (button.classList.contains('move-btn')) {
      if (!clusterData) await refreshCluster();
      const nodes = clusterData ? clusterData.nodes.filter((node) => node.approved && node.id !== managedHomes[homeName]) : [];
      const url = `/api/admin/cluster/users/${encodeURIComponent(username)}/homedirs/${encodeURIComponent(homeName)}/move`;
      await moveHome(url, homeName, nodes, () => reloadManagedHomes(username, isAdminUser));
    } else if (await confirmDialog(t, {
      title: t('options.home.deleteTitle'),
      message: t('options.modals.confirmDeleteDir', { homeName, username }),
      confirm: t('common.delete'),
      danger: true,
    })) {
      try {
        const path = isAdminUser ? 'admins' : 'users';
        await secureFetch(`/api/admin/${path}/${username}/homedirs/${homeName}`, { method: 'DELETE' });
        displayStatus(t('options.status.homedirDeletedFor', { homeName, username }));
        await reloadManagedHomes(username, isAdminUser);
      } catch (error) {
        displayStatus(t('options.status.homedirDeleteFailed', { error: messageOf(error) }), true);
      }
    }
  });

  refreshSessionsBtn.addEventListener('click', refreshSessions);
  sessionsContainer.addEventListener('click', async (e) => {
    const button = closestTo(e, 'button.stop-session-btn', 'button');
    if (!button) return;

    const sessionId = String(button.dataset.sessionId);
    const endpoint = isAdmin ? `/api/admin/sessions/${sessionId}` : `/api/sessions/${sessionId}`;

    button.disabled = true;
    button.innerHTML = '<i class="fas fa-spinner fa-spin"></i>';
    try {
      await secureFetch(endpoint, { method: 'DELETE' });
      displayStatus(t('options.status.sessionStopped'));
    } catch (error) {
      displayStatus(t('options.status.sessionStopError', { error: messageOf(error) }), true);
    }
    await refreshSessions();
  });

  appStoreSelect.addEventListener('change', () => {
    syncAppStoreControls();
    void fetchAndRenderAvailableApps(appStoreSelect.value);
  });

  saveAppStoreUrlBtn.addEventListener('click', async () => {
    const name = appStoreSelect.selectedOptions[0]?.text;
    const url = appStoreUrlInput.value.trim();
    if (!name || !url || url === appStoreSelect.value) return;
    saveAppStoreUrlBtn.disabled = true;
    try {
      await secureFetch(`/api/admin/apps/stores/${encodeURIComponent(name)}`, { method: 'PUT', body: JSON.stringify({ url }) });
      displayStatus(t('options.status.appStoreUpdated', { name }));
      await refreshAppData();
    } catch (error) {
      displayStatus(t('options.status.appStoreUpdateFailed', { error: messageOf(error) }), true);
    } finally {
      saveAppStoreUrlBtn.disabled = !appStoreSelect.value;
    }
  });

  removeAppStoreBtn.addEventListener('click', async () => {
    const name = appStoreSelect.selectedOptions[0]?.text;
    if (!name) return;
    const remove = await confirmDialog(t, {
      title: t('options.appStore.removeTitle'),
      message: t('options.appStore.confirmRemove', { name }),
      confirm: t('common.delete'),
      danger: true,
    });
    if (!remove) return;
    try {
      await secureFetch(`/api/admin/apps/stores/${encodeURIComponent(name)}`, { method: 'DELETE' });
      displayStatus(t('options.status.appStoreRemoved', { name }));
      await refreshAppData();
    } catch (error) {
      displayStatus(t('options.status.appStoreRemoveFailed', { error: messageOf(error) }), true);
    }
  });

  refreshAppStoreBtn.addEventListener('click', () => {
    const selectedStoreUrl = appStoreSelect.value;
    if (selectedStoreUrl) void fetchAndRenderAvailableApps(selectedStoreUrl, true);
  });

  addAppStoreForm.addEventListener('submit', async (e) => {
    e.preventDefault();
    const name = $('new-app-store-name', 'input').value.trim();
    const url = $('new-app-store-url', 'input').value.trim();
    if (!name || !url) return;
    await submitOnce(addAppStoreForm, async () => {
      try {
        await secureFetch('/api/admin/apps/stores', { method: 'POST', body: JSON.stringify({ name, url }) });
        displayStatus(t('options.status.appStoreAdded', { name }));
        addAppStoreForm.reset();
        await refreshAppData();
      } catch (error) {
        displayStatus(t('options.status.appStoreAddFailed', { error: messageOf(error) }), true);
      }
    });
  });

  addManualAppBtn.addEventListener('click', () => {
    showInstallModal({
      id: '',
      name: 'My Custom App',
      logo: '',
      provider_config: {
        image: 'image/name:tag',
        nvidia_support: true,
        dri3_support: true,
        url_support: true,
        open_support: true,
        autostart: false,
        custom_autostart_script_b64: null,
        extensions: [],
      },
    }, null, true);
  });

  const iconUpload = $('install-icon-upload', 'input');
  iconUpload.addEventListener('change', async () => {
    const picked = await readIconFile(iconUpload.files?.[0]);
    iconUpload.value = '';
    if (picked) void showInstallIcon(picked);
  });
  $('install-icon-reset').addEventListener('click', () => showInstallIcon(''));

  availableAppsContainer.addEventListener('click', (e) => {
    const card = closestTo(e, '.app-card[data-appid]');
    if (!card) return;
    const appData = adminData.availableApps.find((app) => app.id === card.dataset.appid);
    if (appData) showInstallModal(appData);
  });

  const prootRemote = $('proot-remote', 'input');
  const prootSearch = $('proot-remote-search', 'input');
  $('proot-new-catalog-btn').addEventListener('click', () => openProotEditor(null));
  $('proot-cancel-btn').addEventListener('click', closeProotEditor);
  const saveCatalog = (): Promise<void> => holding($('proot-save-btn', 'button'), saveProotCatalog);
  $('proot-save-btn').addEventListener('click', saveCatalog);
  $('proot-editor-form').addEventListener('submit', (e) => { e.preventDefault(); void saveCatalog(); });
  $('proot-remote-form').addEventListener('submit', (e) => {
    e.preventDefault();
    void loadProotRemote(prootRemote.value.trim(), false);
  });
  $('proot-remote-refresh').addEventListener('click', () => {
    void loadProotRemote(prootRemote.value.trim(), true);
  });
  prootSearch.addEventListener('input', () => {
    prootEditor.search = prootSearch.value;
    renderProotRemoteGrid();
  });
  $('proot-remote-grid').addEventListener('click', (e) => {
    const card = closestTo(e, '.app-card-popup[data-name]');
    if (card) toggleProotApp(prootEditor.remote, card.dataset.name ?? '');
  });
  $('proot-selected').addEventListener('click', (e) => {
    const button = closestTo(e, 'button[data-name]');
    if (button) toggleProotApp(button.dataset.remote ?? '', button.dataset.name ?? '');
  });
  const vpnFile = $('vpn-import-file', 'input');
  const endpointFile = $('vpn-endpoint-file', 'input');
  const endpointSearch = $('vpn-endpoint-search', 'input');
  const endpoints = $('vpn-endpoints');
  $('vpn-import-btn').addEventListener('click', openVpnImport);
  $('vpn-import-cancel-btn').addEventListener('click', closeVpnImport);
  $('vpn-import-save-btn').addEventListener('click', importVpnProfile);
  $('vpn-import-form').addEventListener('submit', (e) => { e.preventDefault(); void importVpnProfile(); });
  $('vpn-import-kind').addEventListener('change', updateVpnImportForm);
  $('vpn-import-mesh-egress').addEventListener('change', updateVpnImportForm);
  $('vpn-egress').addEventListener('change', showVpnExitField);
  queryAll(document, 'input[name="vpn-source"]').forEach((radio) => radio.addEventListener('change', updateVpnImportForm));
  $('vpn-import-choose').addEventListener('click', () => vpnFile.click());
  vpnFile.addEventListener('change', () => {
    const file = vpnFile.files?.[0];
    $('vpn-import-filename').textContent = file ? `${file.name} (${formatBytes(file.size, t)})` : t('options.vpn.noFile');
  });
  ['vpn-import-users', 'vpn-import-groups', 'vpn-users', 'vpn-groups'].forEach((id) => keepAccessExclusive($(id, 'select')));
  $('vpn-cancel-btn').addEventListener('click', closeVpnEditor);
  const saveVpn = (): Promise<void> => holding($('vpn-save-btn', 'button'), saveVpnProfile);
  $('vpn-save-btn').addEventListener('click', saveVpn);
  $('vpn-editor-form').addEventListener('submit', (e) => { e.preventDefault(); void saveVpn(); });
  $('vpn-endpoint-add').addEventListener('click', addVpnEndpoint);
  $('vpn-endpoint-add-file').addEventListener('click', () => endpointFile.click());
  endpointFile.addEventListener('change', async () => {
    const file = endpointFile.files?.[0];
    endpointFile.value = '';
    if (file) await addVpnEndpointsFromFile(file);
  });
  endpointSearch.addEventListener('input', () => {
    vpnEditor.search = endpointSearch.value;
    renderVpnEndpoints();
  });
  endpoints.addEventListener('change', (e) => {
    const box = closestTo(e, 'input[type="checkbox"][data-endpoint]', 'input');
    if (box) {
      const id = box.dataset.endpoint ?? '';
      vpnEditor.published = vpnEditor.published.filter((published) => published !== id);
      if (box.checked) vpnEditor.published.push(id);
      renderVpnEndpoints();
    }
  });
  endpoints.addEventListener('input', (e) => {
    const control = closestTo(e, '[data-index][data-field]');
    if (isControl(control)) vpnEditor.endpoints[Number(control.dataset.index)][control.dataset.field ?? ''] = control.value;
  });
  endpoints.addEventListener('click', (e) => {
    const button = closestTo(e, 'button[data-remove]');
    if (!button) return;
    const [gone] = vpnEditor.endpoints.splice(Number(button.dataset.remove), 1);
    vpnEditor.published = vpnEditor.published.filter((id) => id !== gone.id);
    renderVpnEndpoints();
  });
  tableRenderConfig.vpnProfiles.tbody.addEventListener('click', async (e) => {
    const button = closestTo(e, 'button[data-vpnid]');
    if (!button) return;
    const profile = adminData.vpnProfiles.find((p) => p.id === button.dataset.vpnid);
    if (!profile) return;
    if (button.dataset.action === 'edit') {
      void openVpnEditor(profile);
    } else if (button.dataset.action === 'delete') {
      const remove = await confirmDialog(t, {
        title: t('options.vpn.deleteTitle'),
        message: t('options.vpn.confirmDelete', { name: profile.name }),
        confirm: t('common.delete'),
        danger: true,
      });
      if (!remove) return;
      try {
        await secureFetch(`/api/admin/vpn/${String(profile.id)}`, { method: 'DELETE' });
        displayStatus(t('options.vpn.deleted', { name: profile.name }));
        if (vpnEditor.profile && vpnEditor.profile.id === profile.id) closeVpnEditor();
        await refreshVpnProfiles();
      } catch (error) {
        await writeFailed(error, t('options.vpn.deleteFailed', { error: messageOf(error) }), refreshVpnProfiles);
      }
    }
  });
  tableRenderConfig.prootCatalogs.tbody.addEventListener('click', async (e) => {
    const button = closestTo(e, 'button[data-catalogid]', 'button');
    if (!button || button.disabled) return;
    const catalog = adminData.prootCatalogs.find((c) => c.id === button.dataset.catalogid);
    if (!catalog) return;
    if (button.dataset.action === 'edit') {
      await openProotEditor(catalog);
    } else if (button.dataset.action === 'update') {
      try {
        await secureFetch(`/api/admin/proot/catalogs/${String(catalog.id)}/update`, { method: 'POST', body: JSON.stringify({}) });
        displayStatus(t('options.status.catalogUpdateStarted', { name: catalog.name }));
        await refreshProotCatalogs();
      } catch (error) {
        await writeFailed(error, t('options.status.catalogUpdateFailed', { error: messageOf(error) }), refreshProotCatalogs);
      }
    } else if (button.dataset.action === 'delete') {
      const remove = await confirmDialog(t, {
        title: t('options.prootApps.deleteTitle'),
        message: t('options.prootApps.confirmDelete', { name: catalog.name }),
        confirm: t('common.delete'),
        danger: true,
      });
      if (!remove) return;
      try {
        await secureFetch(`/api/admin/proot/catalogs/${String(catalog.id)}`, { method: 'DELETE' });
        displayStatus(t('options.status.catalogDeleted', { name: catalog.name }));
        if (prootEditor.id === catalog.id) closeProotEditor();
        await refreshProotCatalogs();
      } catch (error) {
        await writeFailed(error, t('options.status.catalogDeleteFailed', { error: messageOf(error) }), refreshProotCatalogs);
      }
    }
  });

  appInstallForm.addEventListener('submit', async (e) => {
    e.preventDefault();
    const isEditing = !!$('install-app-id', 'input').value;
    const appId = isEditing ? $('install-app-id', 'input').value : randomUuid();

    const gpu = $('install-gpu-support', 'input').checked;
    const sourceAppId = $('install-source-app-id', 'input').value;
    // The form shows a part of an application: an installed one keeps the rest as it is, a new one takes it from its store.
    const installed = isEditing ? adminData.installedApps.find((a) => a.id === appId) : undefined;
    const sourceApp = adminData.availableApps.find((a) => a.id === sourceAppId);
    const from = installed ?? sourceApp;
    const config = fields(from?.provider_config);
    // The one box stands for the kinds of GPU the application has, else for those of its store's entry, else for both.
    const kinds = [config, fields(sourceApp?.provider_config)].find((held) => held.nvidia_support || held.dri3_support) ?? { nvidia_support: true, dri3_support: true };
    const autostartValue = $('install-autostart-script', 'textarea').value;
    const autostartWaylandValue = $('install-autostart-wayland-script', 'textarea').value;

    const providerConfig: Fields = {
      ...(installed ? config : {}),
      image: $('install-app-image', 'input').value,
      port: config.port || 3000,
      type: config.type || 'app',
      extensions: config.extensions || [],
      nvidia_support: gpu && Boolean(kinds.nvidia_support),
      dri3_support: gpu && Boolean(kinds.dri3_support),
      url_support: $('install-url-support', 'input').checked,
      open_support: $('install-open-support', 'input').checked,
      autostart: config.autostart || false,
      env: installed ? listOf(config.env) : [],
    };
    const payload = {
      id: appId,
      name: $('install-app-name', 'input').value,
      source: $('install-source-name', 'input').value,
      source_app_id: sourceAppId,
      users: $('install-app-users', 'input').value.split(',').map((s) => s.trim()).filter(Boolean),
      groups: $('install-app-groups', 'input').value.split(',').map((s) => s.trim()).filter(Boolean),
      home_directories: $('install-home-support', 'input').checked,
      auto_update: $('install-auto-update', 'input').checked,
      app_template: $('install-app-template', 'select').value,
      browser_policy: $('install-browser-policy', 'select').value || null,
      logo: installIcon.value,
      url: from?.url || '',
      provider: from?.provider || 'docker',
      provider_config: providerConfig,
    };

    if (autostartValue) {
      providerConfig.custom_autostart_script_b64 = encodeText(autostartValue);
    } else if (isEditing) {
      providerConfig.custom_autostart_script_b64 = '';
    }
    if (autostartWaylandValue) {
      providerConfig.custom_autostart_wayland_script_b64 = encodeText(autostartWaylandValue);
    } else if (isEditing) {
      providerConfig.custom_autostart_wayland_script_b64 = '';
    }

    const close = closing(appInstallModal);
    await submitOnce(appInstallForm, async () => {
      try {
        const method = isEditing ? 'PUT' : 'POST';
        const url = isEditing ? `/api/admin/apps/installed/${appId}` : '/api/admin/apps/installed';
        await secureFetch(url, { method, body: JSON.stringify(payload) });
        const action = isEditing ? t('options.status.appSaveActions.updated') : t('options.status.appSaveActions.installed');
        displayStatus(t('options.status.appSaved', { name: payload.name, action }));
        const closed = close();
        await refreshAppData();
        if (!closed) return;
        await openTab('InstalledApps');
        const searchInput = $('installedApps-search', 'input');
        searchInput.value = payload.name;
        searchInput.dataset.transient = 'true';
        searchInput.dispatchEvent(new Event('input'));
      } catch (error) {
        displayStatus(t('options.status.appSaveFailed', { error: messageOf(error) }), true);
      }
    });
  });

  installedAppsTbody.addEventListener('click', async (e) => {
    const branch = closestTo(e, 'button[data-tree]');
    if (branch) {
      if (!expandedApps.delete(branch.dataset.tree)) expandedApps.add(branch.dataset.tree);
      renderTable('installedApps');
      return;
    }
    const button = closestTo(e, 'button[data-appid]');
    if (!button) return;
    const appId = button.dataset.appid;
    const app = adminData.installedApps.find((a) => a.id === appId);
    if (!app) return;

    if (button.classList.contains('danger')) {
      const remove = await confirmDialog(t, {
        title: t('options.installedApps.deleteTitle'),
        message: t('options.installedApps.confirmDelete', { appName: app.name }),
        confirm: t('common.delete'),
        danger: true,
      });
      if (remove) {
        try {
          await secureFetch(`/api/admin/apps/installed/${String(appId)}`, { method: 'DELETE' });
          displayStatus(t('options.status.appDeleted', { name: app.name }));
          await refreshAppData();
        } catch (error) {
          displayStatus(t('options.status.appDeleteFailed', { error: messageOf(error) }), true);
        }
      }
    } else if (button.classList.contains('warning')) {
      if (app.baked) {
        await openTab('Bakery');
        await editBaked(app.id);
      } else if (app.is_meta_app) {
        if (info.shell === 'web') {
          await openTab('WebLaboratory');
          if (labBusy) labNext = app.id;
          else if (!labSession) await loadLabApp(app);
        } else {
          await openTab('AppLaboratory');
          const labAppSelect = $('lab-app-select', 'select');
          labAppSelect.value = String(app.id);
          labAppSelect.dispatchEvent(new Event('change'));
        }
      } else {
        const sourceApp = adminData.availableApps.find((a) => a.id === app.source_app_id);
        const appDataForModal = sourceApp || {
          id: app.source_app_id,
          name: app.name,
          logo: app.logo,
          url: app.url,
          provider: app.provider,
          provider_config: app.provider_config,
        };
        showInstallModal(appDataForModal, app);
      }
    } else if (button.classList.contains('check-update-btn')) {
      showImageUpdateModal(app);
    }
  });

  imageUpdateModalFooter.addEventListener('click', (e) => {
    if (e.target instanceof Element && e.target.id === 'pull-latest-image-btn') void handlePullLatestImage();
  });

  query(document, '#pinned-behavior-table tbody').addEventListener('click', async (e) => {
    const button = closestTo(e, 'button.danger');
    if (!button) return;
    const key = button.dataset.storageKey ?? '';
    const prettyKey = key.replace('workflow_profile_', '');
    const remove = await confirmDialog(t, {
      title: t('options.pinned.removeTitle'),
      message: t('options.pinned.confirmRemove', { name: prettyKey }),
      confirm: t('common.remove'),
      danger: true,
    });
    if (remove) {
      await bridge.storageRemove([key]);
      displayStatus(t('options.status.pinRemoved'));
      await renderPinnedBehaviorTable();
    }
  });

  bindClusterEvents();
  bindSignInEvents();
  bindBrandingEvents();
  bindUserKeysEvents();
  bindKeysEvents();
  bindAuditEvents();
  bindWebLabEvents();
}

async function init(): Promise<void> {
  info = await announce();
  t = await loadTranslator(info.locale);
  config = info.config || {};

  applyTranslations(document, t, { html: true });
  $('change-connection-label').textContent = tOr(t, 'options.dashboard.changeConnection', 'Change connection');

  const howToList = findById('how-to-list');
  if (howToList) {
    // The key names a list of lines, which the translator hands back as it is.
    howToList.innerHTML = listOf(t('options.dashboard.howToList')).map((item) => `<li>${String(item)}</li>`).join('');
  }

  if (info.shell !== 'extension') {
    const header = document.querySelector('.sidebar-header');
    // The web app's rail is always there to leave by.
    if (header instanceof HTMLElement && info.shell === 'mobile') addMobileBackButton(header, t('common.back'), () => bridge.openPage('popup'));
    $('how-to-card').style.display = 'none';
  }
  if (info.shell === 'mobile') applyMobileLayout();
  if (info.shell === 'web') applyWebLayout();

  ['newUser', 'editUser'].forEach((prefix) => buildSettingsForm(prefix, 'user'));
  ['newGroup', 'editGroup'].forEach((prefix) => buildSettingsForm(prefix, 'group'));
  bindEvents();

  if (!config.serverIp || !config.username) {
    displayStatus(t('options.status.loginFailed', { error: 'not configured' }), true);
    void bridge.openPage('connect');
    return;
  }

  await openTab('Config');
  const loaded = await loadDashboard();
  // A page that sends an administrator here may name the section to show.
  const section = new URLSearchParams(location.search).get('section');
  if (loaded && isAdmin && section && document.querySelector(`.nav-link[data-tabname="${CSS.escape(section)}"]`)) await openTab(section);
}

void init();
