/**
 * Launcher popup. Served by the server and framed by the extension popup or
 * the mobile app; every privileged operation goes through the bridge.
 * @module
 */

import { bridge, type HelloInfo, type PublicConfig } from '../lib/bridge.ts';
import { secureFetch, getContextBlob, uploadInChunks } from '../lib/api.ts';
import { byId, closestTo, findById, query, queryAll, valueIn } from '../lib/elements.ts';
import { postLaunch, type LaunchPayload } from '../lib/launch-answer.ts';
import { loadTranslator, applyTranslations, type Translator } from '../lib/i18n.ts';
import { supportedLangs } from '../lib/languages.ts';
import { browserTimezone } from '../lib/timezone.ts';
import { announce, escapeHtml, formatLogoSrc, hydrateLogos, timeAgo, currentLocale } from '../lib/dom.ts';
import { confirmDialog } from '../lib/modal.ts';
import { askHomeInUse, homeInUse, sessionUsing } from '../lib/home-in-use.ts';
import { autoHomeName, bestHome, clusterOf, gpuOf, homeAllowed, nodesFor, type ClusterGpu, type LaunchCluster } from '../lib/homes.ts';
import { gpuChoices, gpuRequest, savedGpu } from '../lib/gpus.ts';
import { sessionsOutOfReach } from '../lib/session-origin.ts';
import { fields, isRecord, listOf, messageOf, recordsOf, stringOr, type Fields } from '../lib/narrow.ts';

let t: Translator;
let info: HelloInfo | undefined;

const spinner = byId('spinner');
const launchBtn = byId('launch-btn', 'button');
const launchBtnText = byId('launch-btn-text');
const statusDiv = byId('status');
const appGridContainer = byId('app-grid-container');
const appSearchInput = byId('app-search', 'input');
const gpuFormGroup = byId('gpu-form-group');
const gpuSelect = byId('gpuSelect', 'select');
const vpnFormGroup = byId('vpn-form-group');
const vpnSelect = byId('vpnSelect', 'select');
const vpnEndpointFormGroup = byId('vpn-endpoint-form-group');
const vpnEndpointSelect = byId('vpnEndpointSelect', 'select');
const homeDirFormGroup = byId('homedir-form-group');
const homeDirSelect = byId('homeDirectory', 'select');
const languageSelect = byId('language', 'select');
const whereFormGroup = byId('where-form-group');
const whereSelect = byId('whereSelect', 'select');
const moveHomeFormGroup = byId('move-home-form-group');
const moveHomeSelect = byId('moveHomeSelect', 'select');
const allowanceDiv = byId('allowance');
const saveOptionsCheckbox = byId('saveOptions', 'input');
const saveOptionsLabel = byId('saveOptionsLabel');
const openFileContainer = byId('open-file-container');
const openFileCheckbox = byId('openFileOnLaunch', 'input');
const waylandModeCheckbox = byId('waylandMode', 'input');
const sessionsTabBtn = byId('sessions-tab-btn');
const launchTabBtn = byId('launch-tab-btn');
const manageFilesBtn = byId('manage-files-btn');
const uploadFilesTabBtn = byId('upload-files-tab-btn');
const uploadStorageTabBtn = byId('upload-storage-tab-btn');
const sessionsView = byId('sessions-view');
const launchView = byId('launch-view');
const uploadStorageView = byId('upload-storage-view');
const sessionsListContainer = byId('sessions-list-container');
const uploadProgressContainer = byId('upload-progress-container');
const uploadProgressBar = byId('upload-progress', 'progress');
const progressLabel = byId('progress-label');
const uploadStorageBtn = byId('upload-storage-btn', 'button');
const uploadStorageBtnText = byId('upload-storage-btn-text');
const uploadStorageSpinner = byId('upload-storage-spinner');
const uploadStorageProgressContainer = byId('upload-storage-progress-container');
const uploadStorageProgressBar = byId('upload-storage-progress', 'progress');
const uploadStorageProgressLabel = byId('upload-storage-progress-label');
const uploadStorageSuccessContainer = byId('upload-storage-success-container');
const uploadStorageFooter = byId('upload-storage-footer');
const uploadStorageDescription = byId('upload-storage-description');

/** What the launcher was opened with (`action`: `url`, `file`, `server-file`, or `search`), read field by field. */
let sealskinContext: Fields = {};
let sealskinConfig: PublicConfig = {};
let userSettings: Fields = {};
// Whether a launched session could not be opened from here.
let outOfReach = false;
let isolated = false;
/** The applications the user may launch, as `/api/applications` lists them. */
let availableApps: Fields[] = [];
let availableGpus: ClusterGpu[] = [];
/** The VPN profiles open to the user, each with its `endpoints`. */
let availableVpns: Fields[] = [];
let homeDirs: string[] = [];
// What the user may know of the cluster, or null on a server that is one node.
let cluster: LaunchCluster | null = null;
/** The launch options last saved, which the home selection falls back to. */
let lastProfile: Fields | null = null;
/** The user's sessions, as `/api/sessions` lists them. */
let activeSessions: Fields[] = [];
let isSimpleLaunch = false;
let selectedAppId: unknown = null;
let launchProfileKey = 'workflow_profile_simple';

// The mobile and web shells keep the launcher in their frame; the extension closes its popup.
const inFrame = (): boolean => Boolean(info) && info?.shell !== 'extension';
// The mobile layout, also for the web app wherever its launcher fills the window instead of floating as a card (css/app.css).
const compact = (): boolean => Boolean(info) && (info?.shell === 'mobile'
  || (info?.shell === 'web' && !(window.top ?? window).matchMedia('(min-width: 600px) and (min-height: 640px)').matches));

function setStatus(message: string, isError = false): void {
  statusDiv.textContent = message;
  statusDiv.style.color = isError ? 'var(--color-danger-text)' : 'var(--text-muted)';
}

function setContextualStatus(): void {
  if (isSimpleLaunch) {
    setStatus('');
    return;
  }
  let message: string | null = null;
  if (sealskinContext.action === 'file' && sealskinContext.filename) {
    message = t('popup.status.openingFile', { filename: sealskinContext.filename });
  } else if (sealskinContext.action === 'url' && sealskinContext.targetUrl) {
    message = t('popup.status.openingUrl', { targetUrl: sealskinContext.targetUrl });
  } else if (sealskinContext.action === 'server-file' && sealskinContext.filename) {
    message = t('popup.status.openingServerFile', { filename: sealskinContext.filename });
  }
  if (message) {
    setStatus(message);
    statusDiv.title = message;
  }
}

function showView(viewName: string): void {
  [launchView, sessionsView, uploadStorageView].forEach((v) => v.classList.remove('active'));
  [launchTabBtn, sessionsTabBtn, uploadStorageTabBtn].forEach((b) => b.classList.remove('active'));

  if (viewName === 'sessions') {
    sessionsView.classList.add('active');
    sessionsTabBtn.classList.add('active');
  } else if (viewName === 'upload-storage') {
    uploadStorageView.classList.add('active');
    uploadStorageTabBtn.classList.add('active');
  } else {
    launchView.classList.add('active');
    launchTabBtn.classList.add('active');
  }
}

/** The sessions tab is there while sessions run; with none, the launcher is the whole view. */
function updateSessionsTab(): void {
  sessionsTabBtn.style.display = activeSessions.length ? '' : 'none';
  if (!activeSessions.length && sessionsView.classList.contains('active')) showView('launch');
}

/** Ask the server for the sessions again, as when the launcher comes back into view after a session. */
async function refreshActiveSessions(): Promise<void> {
  try {
    activeSessions = recordsOf(await secureFetch('/api/sessions', { method: 'GET' }));
  } catch (error) {
    return;
  }
  renderActiveSessions(sealskinContext.action === 'file');
  updateSessionsTab();
}

function renderActiveSessions(isFileContext: boolean): void {
  sessionsListContainer.innerHTML = '';
  if (activeSessions.length === 0) {
    sessionsListContainer.innerHTML = `<p style="text-align: center; color: var(--text-muted); padding: 2rem 0;">${t('popup.sessionsView.noSessions')}</p>`;
    return;
  }

  activeSessions.forEach((session, index) => {
    const card = document.createElement('div');
    card.className = 'session-card';
    card.style.setProperty('--i', String(index));
    card.dataset.sessionId = String(session.session_id);

    const actionButtonText = isFileContext ? t('common.sendFile') : t('common.reopen');
    const actionButtonClass = isFileContext ? 'secondary' : 'primary';
    const roomIcon = session.is_collaboration ? '<i class="fas fa-users"></i>' : '';

    let contextHtml = '';
    if (isRecord(session.launch_context)) {
      const icon = session.launch_context.type === 'url' ? 'fa-link' : 'fa-file-alt';
      const value = escapeHtml(session.launch_context.value);
      contextHtml = `<div class="session-card-info-action" title="${value}"><i class="fas ${icon}"></i> ${value}</div>`;
    }

    card.innerHTML = `
            <img data-logo-src="${escapeHtml(session.app_logo)}" src="icons/icon128.png" class="session-card-logo" alt="">
            <div class="session-card-info">
                <div class="session-card-info-name">${escapeHtml(session.app_name)} ${roomIcon}</div>
                <div class="session-card-info-time">${escapeHtml(t('web.home.started', { when: timeAgo(Number(session.created_at), t) }))}</div>
                ${contextHtml}
            </div>
            <div class="session-card-actions">
                <button class="${actionButtonClass} reopen-btn-text" data-action="reopen">${actionButtonText}</button>
                <button class="danger" data-action="close" title="${escapeHtml(`${t('common.stop')}: ${String(session.app_name)}`)}"><i class="fas fa-times"></i></button>
            </div>
        `;
    sessionsListContainer.appendChild(card);
  });

  hydrateLogos(sessionsListContainer);
}

function renderAppCards(apps: Fields[], defaultAppId: unknown = null): void {
  appGridContainer.innerHTML = '';

  const recommendedApps: Fields[] = [];
  let otherApps: Fields[] = [];
  const fileExtension = (sealskinContext.action === 'file' && sealskinContext.filename)
    ? (String(sealskinContext.filename).split('.').pop() ?? '').toLowerCase()
    : null;

  if (isSimpleLaunch) {
    otherApps = [...apps];
  } else if (sealskinContext.action === 'url') {
    apps.forEach((app) => {
      if (app.url_support) recommendedApps.push(app);
      else otherApps.push(app);
    });
  } else if (fileExtension) {
    apps.forEach((app) => {
      if (listOf(app.extensions).includes(fileExtension)) recommendedApps.push(app);
      else otherApps.push(app);
    });
  } else {
    otherApps = [...apps];
  }

  if (defaultAppId) {
    const moveAppToFront = (arr: Fields[]): void => {
      const idx = arr.findIndex((app) => app.id === defaultAppId);
      if (idx > -1) {
        const [defaultApp] = arr.splice(idx, 1);
        arr.unshift(defaultApp);
      }
    };
    moveAppToFront(recommendedApps);
    moveAppToFront(otherApps);
  }

  let cardIndex = 0;
  const createCard = (app: Fields): HTMLDivElement => {
    const card = document.createElement('div');
    card.className = 'app-card-popup';
    card.dataset.appid = String(app.id);
    card.style.setProperty('--i', String(cardIndex++));
    card.innerHTML = `
            <img data-logo-src="${escapeHtml(app.logo)}" src="icons/icon128.png" alt="">
            <span>${escapeHtml(app.name)}</span>
        `;
    card.tabIndex = 0;
    card.setAttribute('role', 'button');
    card.addEventListener('click', () => handleAppSelection(app.id));
    card.addEventListener('keydown', (event) => {
      if (event.key !== 'Enter' && event.key !== ' ') return;
      event.preventDefault();
      handleAppSelection(app.id);
    });
    void formatLogoSrc(stringOr(app.logo)).then((src) => {
      const img = card.querySelector('img');
      if (img) img.src = src;
    });
    return card;
  };

  if (recommendedApps.length > 0) {
    const recommendedHeader = document.createElement('div');
    recommendedHeader.className = 'app-section-header';
    recommendedHeader.textContent = t('popup.launchView.recommended');
    appGridContainer.appendChild(recommendedHeader);

    const grid = document.createElement('div');
    grid.className = 'app-grid';
    recommendedApps.forEach((app) => grid.appendChild(createCard(app)));
    appGridContainer.appendChild(grid);
  }

  if (otherApps.length > 0) {
    if (recommendedApps.length > 0) {
      const allAppsHeader = document.createElement('div');
      allAppsHeader.className = 'app-section-header';
      allAppsHeader.style.marginTop = '1rem';
      allAppsHeader.textContent = t('popup.launchView.allApps');
      appGridContainer.appendChild(allAppsHeader);
    }
    const grid = document.createElement('div');
    grid.className = 'app-grid';
    otherApps.forEach((app) => grid.appendChild(createCard(app)));
    appGridContainer.appendChild(grid);
  }

  if (apps.length === 0) {
    appGridContainer.innerHTML = `<p style="text-align: center; color: var(--text-muted);">${t('popup.status.noAppsAvailable')}</p>`;
  }

  if (defaultAppId) {
    handleAppSelection(defaultAppId);
  } else if (recommendedApps.length > 0) {
    handleAppSelection(recommendedApps[0].id);
  } else if (otherApps.length > 0) {
    handleAppSelection(otherApps[0].id);
  }
}

function handleAppSelection(appId: unknown): void {
  selectedAppId = appId;
  const cards = queryAll(document, '.app-card-popup');
  cards.forEach((card) => {
    card.classList.toggle('selected', card.dataset.appid === appId);
    card.setAttribute('aria-pressed', String(card.dataset.appid === appId));
  });
  const selectedCard = cards.find((card) => card.dataset.appid === appId);
  if (selectedCard) {
    const img = selectedCard.querySelector('img');
    if (img && img.src && !img.src.endsWith('icons/icon128.png')) {
      setBackdrop(img.src);
    } else if (img) {
      img.addEventListener('load', () => {
        if (selectedAppId === appId) setBackdrop(img.src);
      }, { once: true });
    }
  }
  updateDynamicForms();
}

/**
 * Blurred backdrop drawn from the selected app's icon. Two image layers are
 * cross-faded so a change never pops.
 */
let backdropLayers: HTMLImageElement[] | null = null;
let activeBackdropLayer = 0;
function setBackdrop(src: string): void {
  if (!backdropLayers) {
    const container = document.querySelector('.popup-container');
    if (!container) return;
    const backdrop = document.createElement('div');
    backdrop.className = 'popup-backdrop';
    backdrop.setAttribute('aria-hidden', 'true');
    backdropLayers = [document.createElement('img'), document.createElement('img')];
    backdropLayers.forEach((img) => { img.alt = ''; backdrop.appendChild(img); });
    container.insertBefore(backdrop, container.firstChild);
  }
  const current = backdropLayers[activeBackdropLayer];
  if (current.classList.contains('show') && current.src === src) return;
  const next = backdropLayers[1 - activeBackdropLayer];
  next.src = src;
  const reveal = (): void => {
    next.classList.add('show');
    current.classList.remove('show');
    activeBackdropLayer = 1 - activeBackdropLayer;
  };
  if (next.complete) reveal();
  else next.addEventListener('load', reveal, { once: true });
}

function updateDynamicForms(): void {
  if (!selectedAppId) return;
  const selectedApp = availableApps.find((app) => app.id === selectedAppId);
  if (!selectedApp) return;

  populateGpuDropdown(selectedApp);

  const userHasStorage = userSettings.persistent_storage;
  const appHasStorage = selectedApp.home_directories;
  if (userHasStorage && appHasStorage) {
    homeDirFormGroup.classList.remove('hidden');
    if (selectedApp.is_meta_app) {
      const currentVal = homeDirSelect.value;
      homeDirSelect.innerHTML = `
          <option value="auto">${t('popup.launchView.autoHome')}</option>
          <option value="cleanroom">${t('popup.launchView.cleanroom')}</option>
      `;
      homeDirSelect.value = (currentVal === 'auto' || currentVal === 'cleanroom') ? currentVal : 'auto';
    } else if (homeDirSelect.options.length < 3 && homeDirs.length > 0) {
      populateHomeDirDropdown();
    }
  } else {
    homeDirFormGroup.classList.add('hidden');
  }
  updateMoveHome();
}

function populateLanguageDropdown(): void {
  const browserLang = currentLocale();
  languageSelect.innerHTML = '';

  const defaultOption = document.createElement('option');
  defaultOption.value = 'en_US.UTF-8';
  defaultOption.textContent = t('popup.languages.default', { locale: 'en_US' });
  languageSelect.appendChild(defaultOption);

  for (const [displayName, value] of Object.entries(supportedLangs)) {
    const option = document.createElement('option');
    option.value = value;
    option.textContent = displayName;
    languageSelect.appendChild(option);
  }

  const langCode = browserLang.split('-')[0].toLowerCase();
  const regionCode = (browserLang.split('-')[1] || '').toUpperCase();
  const values = Object.values(supportedLangs);

  const exactMatchKey = `${langCode}_${regionCode}.UTF-8`;
  if (values.includes(exactMatchKey)) {
    languageSelect.value = exactMatchKey;
    return;
  }

  const primaryRegionMap: Record<string, string | undefined> = {
    es: 'ES', fr: 'FR', pt: 'BR', de: 'DE', it: 'IT', ru: 'RU', ja: 'JP', ko: 'KR', th: 'TH',
    zh: regionCode === 'TW' || regionCode === 'HK' ? regionCode : 'CN',
  };
  const primaryRegion = primaryRegionMap[langCode];
  if (primaryRegion) {
    const primaryMatchKey = `${langCode}_${primaryRegion}.UTF-8`;
    if (values.includes(primaryMatchKey)) {
      languageSelect.value = primaryMatchKey;
      return;
    }
  }

  const firstAvailable = values.find((val) => val.startsWith(`${langCode}_`));
  languageSelect.value = firstAvailable || 'en_US.UTF-8';
}

const nodeName = (id: unknown): unknown => {
  const node = cluster && cluster.nodes.find((n) => n.id === id);
  return node ? node.name || node.id : id;
};

/**
 * Offer the homes a launch can use where the Where field sends it, the
 * others grayed out, and keep the chosen one where it still can.
 */
function populateHomeDirDropdown(): void {
  const current = homeDirSelect.value;
  const app = availableApps.find((a) => a.id === selectedAppId);
  const autoName = app ? autoHomeName(String(app.name)) : '';
  const nodes = nodesFor(cluster, whereSelect.value);
  const allowed = (choice: string): boolean => homeAllowed(cluster, nodes, choice, autoName);
  // In a cluster each home is named with the node that holds it.
  const held = (dir: string): string => (cluster && cluster.homes[dir] ? ` (${String(nodeName(cluster.homes[dir]))})` : '');
  const option = (value: string, label: string): string => `<option value="${escapeHtml(value)}"${allowed(value) ? '' : ' disabled'}>${escapeHtml(label)}</option>`;
  homeDirSelect.innerHTML = option('auto', t('popup.launchView.autoHome') + (autoName && cluster && cluster.homes[autoName] ? held(autoName) : ''))
    + option('cleanroom', t('popup.launchView.cleanroom'))
    + homeDirs
      .filter((dir) => dir !== '_sealskin_shared_files' && !dir.startsWith('auto-'))
      .map((dir) => option(dir, dir + held(dir)))
      .join('');
  const known = (choice: string): boolean => [...homeDirSelect.options].some((o) => o.value === choice);
  homeDirSelect.value = bestHome((choice) => known(choice) && allowed(choice), current, stringOr(lastProfile?.homeDir)) ?? '';
}

/**
 * Offer the GPUs a launch of `app` can use where the Where field sends it, keeping the chosen one where it still can.
 * @param app The application, as the server lists it.
 */
function populateGpuDropdown(app: Fields): void {
  const choices = userSettings.gpu ? gpuChoices(t, app, availableGpus, cluster, nodesFor(cluster, whereSelect.value)) : [];
  const current = gpuSelect.value;
  gpuSelect.innerHTML = `<option value="none">${escapeHtml(t('popup.launchView.noGpu'))}</option>`
    + choices.map(([value, label]) => `<option value="${escapeHtml(value)}">${escapeHtml(label)}</option>`).join('');
  if (choices.some(([value]) => value === current)) gpuSelect.value = current;
  gpuFormGroup.classList.toggle('hidden', choices.length === 0);
}

/** Offer the VPN profiles open to the user, when there are any. */
function populateVpnDropdown(): void {
  vpnSelect.innerHTML = `<option value="">${escapeHtml(t('popup.launchView.noVpn'))}</option>`
    + availableVpns.map((vpn) => `<option value="${escapeHtml(vpn.id)}">${escapeHtml(vpn.name)}</option>`).join('');
  vpnFormGroup.classList.toggle('hidden', availableVpns.length === 0);
  populateVpnEndpoints();
}

/** Offer the endpoints the chosen profile publishes; the field shows when there is a choice to make. */
function populateVpnEndpoints(chosen: unknown = null): void {
  const vpn = availableVpns.find((v) => v.id === vpnSelect.value);
  const endpoints = vpn ? recordsOf(vpn.endpoints) : [];
  vpnEndpointSelect.innerHTML = endpoints.map((e) => `<option value="${escapeHtml(e.id)}">${escapeHtml(e.label)}</option>`).join('');
  if (typeof chosen === 'string' && chosen && endpoints.some((e) => e.id === chosen)) vpnEndpointSelect.value = chosen;
  vpnEndpointFormGroup.classList.toggle('hidden', endpoints.length < 2);
}

/** Offer where the session starts: wherever the server picks, a pool, or one node. */
function populateWhereDropdown(cluster: LaunchCluster): void {
  const options = [`<option value="">${escapeHtml(t('popup.launchView.whereAuto'))}</option>`];
  if (cluster.pools.length) {
    options.push(`<optgroup label="${escapeHtml(t('popup.launchView.wherePools'))}">`
      + cluster.pools.map((pool) => `<option value="pool:${escapeHtml(pool)}">${escapeHtml(pool)}</option>`).join('')
      + '</optgroup>');
  }
  if (cluster.nodes.length) {
    options.push(`<optgroup label="${escapeHtml(t('popup.launchView.whereNodes'))}">`
      + cluster.nodes.map((node) => `<option value="node:${escapeHtml(node.id)}"${node.alive ? '' : ' disabled'}>${escapeHtml(node.name || node.id)}</option>`).join('')
      + '</optgroup>');
  }
  whereSelect.innerHTML = options.join('');
  whereFormGroup.classList.remove('hidden');
}

/** Offer to move the chosen home to another node, to who may move one. */
function updateMoveHome(): void {
  const home = homeDirSelect.value;
  const holder = cluster && cluster.homes[home];
  const elsewhere = cluster && cluster.can_move_homes && holder && !homeDirFormGroup.classList.contains('hidden')
    ? cluster.nodes.filter((node) => node.id !== holder && node.alive)
    : [];
  moveHomeFormGroup.classList.toggle('hidden', elsewhere.length === 0);
  moveHomeSelect.innerHTML = `<option value="">${escapeHtml(t('popup.launchView.moveHomeStay', { node: nodeName(holder) }))}</option>`
    + elsewhere.map((node) => `<option value="${escapeHtml(node.id)}">${escapeHtml(t('popup.launchView.moveHomeTo', { node: node.name || node.id }))}</option>`).join('');
}

async function handleMoveHome(): Promise<void> {
  const home = homeDirSelect.value;
  const node = moveHomeSelect.value;
  if (!node) return;
  const move = await confirmDialog(t, {
    title: t('popup.launchView.moveHomeTitle'),
    message: t('popup.launchView.moveHomeConfirm', { home, node: nodeName(node) }),
    confirm: t('common.move'),
  });
  if (!move) {
    moveHomeSelect.value = '';
    return;
  }
  moveHomeSelect.disabled = true;
  launchBtn.disabled = true;
  setStatus(t('popup.status.movingHome', { home }));
  try {
    await secureFetch(`/api/cluster/homedirs/${encodeURIComponent(home)}/move`, { method: 'POST', body: JSON.stringify({ node }) }, { timeout: 0 });
    cluster = clusterOf(await secureFetch('/api/cluster', { method: 'GET' }));
    setStatus(t('popup.status.movedHome', { home, node: nodeName(node) }));
  } catch (error) {
    setStatus(t('popup.status.error', { message: messageOf(error) }), true);
  }
  moveHomeSelect.disabled = false;
  launchBtn.disabled = availableApps.length === 0;
  populateHomeDirDropdown();
  updateMoveHome();
}

function showAllowance(given: unknown): void {
  const allowance = isRecord(given) ? given : null;
  allowanceDiv.hidden = !allowance;
  if (!allowance) return;
  allowanceDiv.textContent = t('popup.launchView.allowance', {
    used: Number(allowance.used).toFixed(1), hours: allowance.hours, period: t(`options.periods.${String(allowance.period)}`).toLowerCase(),
  });
}

// What a shell answers when it cannot open a session, in the user's words.
const shellError = (error: unknown): string | undefined => (messageOf(error) === 'noSessionOrigin' ? t('popup.status.noSessionOrigin') : messageOf(error));

async function reopenOrFocusSession(session: unknown): Promise<void> {
  try {
    await bridge.focusSession(session);
  } catch (error) {
    console.error('Failed to focus session:', error);
    if (messageOf(error) === 'noSessionOrigin') {
      setStatus(shellError(error) ?? '', true);
      return;
    }
  }
  void bridge.close();
}

async function closeSession(sessionId: string): Promise<void> {
  const card = sessionsListContainer.querySelector(`[data-session-id="${sessionId}"]`);
  if (!card) return;

  const closeButton = query(card, '[data-action="close"]', 'button');
  closeButton.disabled = true;
  closeButton.innerHTML = '<i class="fas fa-spinner fa-spin"></i>';

  try {
    await bridge.closeSession(sessionId);
    card.remove();
    activeSessions = activeSessions.filter((s) => s.session_id !== sessionId);
    if (activeSessions.length === 0) {
      renderActiveSessions(sealskinContext.action === 'file');
      updateSessionsTab();
    }
  } catch (error) {
    console.error('Failed to close session:', error);
    setStatus(t('popup.status.errorClosingSession', { message: messageOf(error) || t('common.error') }), true);
    closeButton.disabled = false;
    closeButton.innerHTML = '<i class="fas fa-times"></i>';
  }
}

/**
 * Upload the context's file with progress shown in the given elements.
 * @param progressBar What shows the share sent.
 * @param label What says so in words.
 * @returns The upload's id, its number of chunks, and the name the file was sent under.
 * @throws Error Where the shell hands over no file.
 */
async function uploadContextFile(progressBar: HTMLProgressElement, label: HTMLElement): Promise<{ uploadId: unknown; totalChunks: number; filename: string }> {
  const context = sealskinContext;
  const fileBlob = await getContextBlob({ file: context.file instanceof Blob ? context.file : undefined, targetUrl: stringOr(context.targetUrl) });
  if (!(fileBlob instanceof Blob)) throw new Error('The shell handed over no file.');
  const filename = String(sealskinContext.filename || 'uploaded.file');
  const result = await uploadInChunks(fileBlob, filename, {
    onProgress: (done, total) => {
      label.textContent = t('popup.uploadStorageView.uploadingChunk', { current: done, total });
      progressBar.value = (done / total) * 100;
    },
  });
  return { ...result, filename };
}

async function handleSendFileToSession(sessionId: string): Promise<void> {
  setStatus(t('popup.status.preparingFile'));
  try {
    uploadProgressContainer.style.display = 'block';
    const { uploadId, totalChunks, filename } = await uploadContextFile(uploadProgressBar, progressLabel);
    progressLabel.textContent = t('popup.uploadStorageView.uploadComplete');
    setStatus(t('popup.status.sendingFile'));
    await secureFetch(`/api/sessions/${sessionId}/send_file`, {
      method: 'POST',
      body: JSON.stringify({ filename, upload_id: uploadId, total_chunks: totalChunks }),
    });

    const session = activeSessions.find((s) => s.session_id === sessionId);
    void reopenOrFocusSession(session);
  } catch (error) {
    setStatus(t('popup.status.errorSendingFile', { message: messageOf(error) }), true);
  } finally {
    uploadProgressContainer.style.display = 'none';
  }
}

/**
 * Bring a running session forward with what the launcher was opened with, a file or, where its application opens addresses, a link.
 * @param session The session.
 */
async function openWith(session: Fields): Promise<void> {
  if (sealskinContext.action === 'file') {
    await handleSendFileToSession(String(session.session_id));
    return;
  }
  if (sealskinContext.action === 'url' && availableApps.find((app) => app.id === session.app_id)?.url_support) {
    try {
      await secureFetch(`/api/sessions/${String(session.session_id)}/open_url`, { method: 'POST', body: JSON.stringify({ url: sealskinContext.targetUrl }) });
    } catch (error) {
      setStatus(t('popup.status.error', { message: messageOf(error) }), true);
      return;
    }
  }
  await reopenOrFocusSession(session);
}

async function handleUploadToStorage(): Promise<void> {
  uploadStorageBtn.disabled = true;
  uploadStorageSpinner.style.display = 'block';
  uploadStorageBtnText.textContent = t('popup.uploadStorageView.uploadingButton');
  uploadStorageSuccessContainer.style.display = 'none';

  uploadStorageProgressContainer.style.display = 'block';
  uploadStorageProgressBar.value = 0;
  uploadStorageProgressLabel.textContent = t('popup.uploadStorageView.preparing');

  try {
    const { uploadId, totalChunks, filename } = await uploadContextFile(uploadStorageProgressBar, uploadStorageProgressLabel);
    uploadStorageProgressLabel.textContent = t('popup.uploadStorageView.finalizing');

    await secureFetch('/api/upload/to_storage', {
      method: 'POST',
      body: JSON.stringify({
        filename,
        upload_id: uploadId,
        total_chunks: totalChunks,
        home_name: '_sealskin_shared_files',
      }),
    });

    uploadStorageProgressContainer.style.display = 'none';
    uploadStorageFooter.style.display = 'none';
    uploadStorageSuccessContainer.style.display = 'block';
    setStatus(t('popup.status.uploadSuccess'));
  } catch (error) {
    setStatus(t('popup.status.error', { message: messageOf(error) }), true);
    uploadStorageBtn.disabled = false;
    uploadStorageSpinner.style.display = 'none';
    uploadStorageBtnText.textContent = t('popup.uploadStorageView.uploadButton');
    uploadStorageProgressContainer.style.display = 'none';
  }
}

async function handleLaunch(): Promise<void> {
  launchBtn.disabled = true;
  spinner.style.display = 'block';
  launchBtnText.textContent = t('popup.launchView.launchingButton');

  if (!selectedAppId) {
    setStatus(t('popup.status.noAppSelected'), true);
    launchBtn.disabled = false;
    spinner.style.display = 'none';
    launchBtnText.textContent = t('popup.launchView.launchButton');
    return;
  }

  const selectedHomeDirValue = homeDirFormGroup.classList.contains('hidden') ? 'cleanroom' : homeDirSelect.value;
  const selectedGpuValue = gpuFormGroup.classList.contains('hidden')
    ? null
    : (gpuSelect.value === 'none' ? null : gpuSelect.value);
  const selectedVpn = vpnFormGroup.classList.contains('hidden') ? null : (vpnSelect.value || null);
  const selectedVpnEndpoint = selectedVpn && !vpnEndpointFormGroup.classList.contains('hidden') ? (vpnEndpointSelect.value || null) : null;

  const collaborationMode = byId('collaborationMode', 'input').checked;
  const waylandMode = waylandModeCheckbox.checked;
  const selectedApp = availableApps.find((app) => app.id === selectedAppId);
  const home = selectedHomeDirValue === 'auto' ? autoHomeName(String(selectedApp?.name)) : selectedHomeDirValue;
  const using = await homeInUse(home, () => sessionUsing(activeSessions, home, selectedAppId), refreshActiveSessions, info?.shell === 'web');
  const choice = using ? await askHomeInUse(t, using) : 'launch';
  if (choice !== 'launch') {
    if (using && choice === 'open') await openWith(using);
    spinner.style.display = 'none';
    launchBtnText.textContent = t('popup.launchView.launchButton');
    launchBtn.disabled = false;
    return;
  }

  // A tab opened once a long launch ends is blocked as a popup, so the web app takes it at the click.
  if (info?.shell === 'web') void bridge.reserveTab();

  const profile = {
    appId: selectedAppId,
    homeDir: selectedHomeDirValue,
    language: languageSelect.value,
    gpu: selectedGpuValue,
    vpn: selectedVpn,
    vpnEndpoint: selectedVpnEndpoint,
    waylandMode,
    where: whereSelect.value,
  };
  // Options that cannot be kept, as with a full storage, are no reason not to launch.
  const remember = (items: Fields): Promise<unknown> => bridge.storageSet(items).catch((e: unknown) => console.warn('Could not save launch options:', e));
  if (isSimpleLaunch) {
    await remember({ simple_launch_profile: profile });
  } else if (saveOptionsCheckbox.checked) {
    await remember({ [launchProfileKey]: { ...profile, openFileOnLaunch: openFileCheckbox.checked } });
  }

  try {
    if (outOfReach) throw new Error('noSessionOrigin');
    if (isolated && info?.shell === 'web') await bridge.checkSessionOrigin();
    if (selectedHomeDirValue === 'auto') {
      if (!selectedApp) throw new Error('Selected app not found for auto home generation.');
      if (!homeDirs.includes(home) && !selectedApp.is_meta_app) {
        setStatus(t('popup.status.creatingAutoHome'));
        await secureFetch('/api/homedirs', { method: 'POST', body: JSON.stringify({ home_name: home }) });
        homeDirs.push(home);
      }
    }

    let endpoint: string;
    const payload: LaunchPayload = {
      launch_id: crypto.randomUUID(),
      application_id: selectedAppId,
      home_name: home,
      language: languageSelect.value,
      timezone: browserTimezone(),
      launch_in_room_mode: collaborationMode,
      wayland_mode: waylandMode,
      vpn: selectedVpn,
      vpn_endpoint: selectedVpnEndpoint,
    };
    // Left out, the server picks where the session starts.
    const [whereKind, whereName] = whereSelect.value.split(/:(.*)/);
    if (whereKind) payload[whereKind] = whereName;
    // A GPU of a cluster node names that node too.
    Object.assign(payload, gpuRequest(selectedGpuValue));

    if (isSimpleLaunch || !sealskinContext.action) {
      setStatus(t('popup.status.preparingSession'));
      endpoint = '/api/launch/simple';
    } else if (sealskinContext.action === 'url') {
      setStatus(t('popup.status.preparingSession'));
      endpoint = '/api/launch/url';
      payload.url = sealskinContext.targetUrl;
    } else if (sealskinContext.action === 'file') {
      setStatus(t('popup.status.fetchingData'));
      launchBtnText.textContent = t('popup.launchView.uploadingButton');

      uploadProgressContainer.style.display = 'block';
      const { uploadId, totalChunks, filename } = await uploadContextFile(uploadProgressBar, progressLabel);
      progressLabel.textContent = t('popup.uploadStorageView.uploadComplete');

      endpoint = '/api/launch/file';
      payload.filename = filename;
      payload.upload_id = uploadId;
      payload.total_chunks = totalChunks;
      payload.open_file_on_launch = openFileCheckbox.checked;

      setStatus(t('popup.uploadStorageView.finalizing'));
      launchBtnText.textContent = t('popup.launchView.launchingButton');
    } else if (sealskinContext.action === 'server-file') {
      setStatus(t('popup.status.preparingSession'));
      endpoint = '/api/launch/file_path';
      payload.filename = sealskinContext.filename;
      if (home === 'cleanroom') {
        throw new Error(t('web.home.serverFileNeedsHome'));
      }
    } else {
      throw new Error(t('popup.status.unknownAction'));
    }

    // The server answers once the session runs, which a first image pull can delay for minutes.
    const data = fields(await postLaunch(endpoint, payload));

    await bridge.openSession(data);

    if (inFrame()) {
      window.location.reload();
    } else {
      void bridge.close();
    }
  } catch (error) {
    if (info?.shell === 'web') void bridge.reserveTab(false);
    spinner.style.display = 'none';
    setStatus(t('popup.status.error', { message: shellError(error) }), true);
    launchBtnText.textContent = t('popup.launchView.launchButton');
    launchBtn.disabled = false;
    uploadProgressContainer.style.display = 'none';
  }
}

function applyMobileLayout(): void {
  const container = document.querySelector('.popup-container');
  const tabs = document.querySelector('.popup-tabs');
  if (container && tabs) {
    const header = document.createElement('div');
    header.className = 'mobile-app-header';
    header.style.paddingTop = 'max(40px, env(safe-area-inset-top))';
    header.style.paddingBottom = '10px';
    header.style.display = 'flex';
    header.style.justifyContent = 'space-between';
    header.style.alignItems = 'center';
    header.innerHTML = `
        <div style="display: flex; align-items: center;">
            <img src="icons/icon128.png" alt="SealSkin" style="margin-right: 10px;">
            <h1>SealSkin</h1>
        </div>
        <div class="mobile-header-actions" style="display: flex; align-items: center;">
            <button id="mobile-refresh-btn" style="background: none; border: none; color: inherit; font-size: 1.2rem; cursor: pointer; padding: 0 10px;">
                <i class="fas fa-sync-alt"></i>
            </button>
        </div>
    `;
    container.insertBefore(header, tabs);
    byId('mobile-refresh-btn').title = t('common.refresh');
    byId('mobile-refresh-btn').addEventListener('click', () => {
      window.location.reload();
    });
    const gearBtn = findById('options-gear-btn');
    if (gearBtn) {
      gearBtn.className = '';
      gearBtn.style.cssText = 'background: none; border: none; color: inherit; font-size: 1.2rem; cursor: pointer; padding: 0 10px; margin: 0;';
      query(header, '.mobile-header-actions').appendChild(gearBtn);
    }
  }

  const footer = document.querySelector('.popup-footer');
  if (footer) {
    const optionsContainer = document.createElement('div');
    optionsContainer.className = 'mobile-footer-options-container';
    const saveOptions = document.getElementById('save-options-container');
    const checkboxes = document.querySelectorAll('.popup-checkbox-item');
    if (saveOptions) optionsContainer.appendChild(saveOptions);
    checkboxes.forEach((cb) => optionsContainer.appendChild(cb));
    const btnGroup = document.querySelector('.button-group-popup');
    if (btnGroup) {
      footer.insertBefore(optionsContainer, btnGroup);
    }
  }
}

async function init(): Promise<void> {
  const hello = await announce();
  info = hello;
  t = await loadTranslator(hello.locale);

  if (compact()) {
    document.documentElement.classList.add('shell-mobile');
    applyMobileLayout();
  }

  applyTranslations(document.body, t);
  byId('options-gear-btn').addEventListener('click', () => {
    void bridge.openPage('options');
    if (!inFrame()) void bridge.close();
  });

  try {
    sealskinConfig = hello.config || {};
    if (!sealskinConfig.serverIp || !sealskinConfig.username) {
      if (inFrame()) {
        void bridge.openPage('connect');
        return;
      }
      setStatus(t('popup.status.unconfigured'), true);
      return;
    }

    const pendingContext = await bridge.getContext();
    if (isRecord(pendingContext) && pendingContext.action) {
      sealskinContext = pendingContext;
      isSimpleLaunch = false;
      if (sealskinContext.action === 'search') {
        const searchEngineBaseUrl = String(sealskinConfig.searchEngineUrl || 'https://google.com/search?q=');
        sealskinContext.action = 'url';
        sealskinContext.targetUrl = `${searchEngineBaseUrl}${encodeURIComponent(String(sealskinContext.selectionText))}`;
      }
    } else {
      isSimpleLaunch = true;
    }

    const hasValidExtension = (filename = ''): boolean => {
      if (!filename) return false;
      const parts = filename.split('.');
      return parts.length > 1 && parts[parts.length - 1].length > 0;
    };

    const saveOptionsContainer = byId('save-options-container');
    let savedProfile: Fields | null = null;

    if (isSimpleLaunch) {
      const data = fields(await bridge.storageGet(['simple_launch_profile']));
      savedProfile = isRecord(data.simple_launch_profile) ? data.simple_launch_profile : null;
      lastProfile = savedProfile;
      saveOptionsContainer.style.display = 'none';
    } else if (sealskinContext.action === 'url') {
      launchProfileKey = 'workflow_profile_url';
      saveOptionsLabel.textContent = t('popup.launchView.saveOptionsForUrl');
      saveOptionsContainer.style.display = 'block';
    } else if (sealskinContext.action === 'file' || sealskinContext.action === 'server-file') {
      const filename = String(sealskinContext.filename || '');
      if (hasValidExtension(filename)) {
        const extension = (filename.split('.').pop() ?? '').toLowerCase();
        launchProfileKey = `workflow_profile_.${extension}`;
        saveOptionsLabel.textContent = t('popup.launchView.saveOptionsForFile', { extension });
        saveOptionsContainer.style.display = 'block';
        openFileContainer.style.display = 'flex';
      } else {
        launchProfileKey = 'workflow_profile_simple';
        saveOptionsContainer.style.display = 'none';
      }
    } else {
      saveOptionsContainer.style.display = 'none';
    }

    if (!isSimpleLaunch && saveOptionsContainer.style.display === 'block') {
      const data = fields(await bridge.storageGet([launchProfileKey]));
      const saved = data[launchProfileKey];
      savedProfile = isRecord(saved) ? saved : null;
    }

    const [statusAnswer, appsData, sessionsData] = await Promise.all([
      secureFetch('/api/admin/status', { method: 'POST', body: JSON.stringify({}) }),
      secureFetch('/api/applications', { method: 'POST', body: JSON.stringify({}) }),
      secureFetch('/api/sessions', { method: 'GET' }),
    ]);

    const statusData = fields(statusAnswer);
    userSettings = fields(statusData.settings);
    isolated = Boolean(statusData.session_isolation);
    outOfReach = sessionsOutOfReach(String(sealskinConfig.serverIp), statusData);
    availableGpus = recordsOf(statusData.gpus).map(gpuOf);
    availableVpns = recordsOf(statusData.vpns);
    populateVpnDropdown();
    showAllowance(statusData.allowance);
    if (statusData.clustered) {
      cluster = clusterOf(await secureFetch('/api/cluster', { method: 'GET' }).catch(() => null));
    }
    if (cluster) populateWhereDropdown(cluster);
    availableApps = recordsOf(appsData);
    activeSessions = recordsOf(sessionsData);

    updateSessionsTab();

    populateLanguageDropdown();
    if (userSettings.persistent_storage) {
      const homeDirsData = fields(await secureFetch('/api/homedirs', { method: 'GET' }));
      homeDirs = listOf(homeDirsData.home_dirs).filter((dir) => typeof dir === 'string');
      populateHomeDirDropdown();
    }

    if (userSettings.persistent_storage && (isSimpleLaunch || inFrame())) {
      manageFilesBtn.style.display = 'flex';
    }

    renderAppCards(availableApps, savedProfile?.appId);

    if (savedProfile) {
      const { homeDir, language, where } = savedProfile;
      // Each is taken where it names one of the choices offered, which only a string can.
      if (typeof homeDir === 'string' && [...homeDirSelect.options].some((o) => o.value === homeDir)) homeDirSelect.value = homeDir;
      if (typeof language === 'string' && [...languageSelect.options].some((o) => o.value === language)) languageSelect.value = language;
      if (typeof where === 'string' && where && [...whereSelect.options].some((o) => o.value === where && !o.disabled)) whereSelect.value = where;
      updateMoveHome();
      const savedApp = availableApps.find((app) => app.id === selectedAppId);
      if (savedApp) populateGpuDropdown(savedApp);
      const gpu = savedGpu(stringOr(savedProfile.gpu) ?? null, cluster);
      if (gpu) {
        setTimeout(() => {
          if ([...gpuSelect.options].some((o) => o.value === gpu)) gpuSelect.value = gpu;
        }, 50);
      }
      const { vpn, vpnEndpoint } = savedProfile;
      if (typeof vpn === 'string' && vpn && [...vpnSelect.options].some((o) => o.value === vpn)) {
        vpnSelect.value = vpn;
        populateVpnEndpoints(vpnEndpoint);
      }
      if (savedProfile.waylandMode !== undefined) {
        waylandModeCheckbox.checked = Boolean(savedProfile.waylandMode);
      }
      if (!isSimpleLaunch) {
        openFileCheckbox.checked = savedProfile.openFileOnLaunch !== false;
        saveOptionsCheckbox.checked = true;
      }
    }

    if (availableApps.length > 0) {
      launchBtn.disabled = false;
    } else {
      setStatus(t('popup.status.noAppsAvailable'), true);
    }

    const isFileContext = sealskinContext.action === 'file';

    if (isFileContext) {
      if (!inFrame()) uploadFilesTabBtn.style.display = 'none';
      if (userSettings.persistent_storage) {
        uploadStorageTabBtn.style.display = 'flex';
        const { filename } = sealskinContext;
        uploadStorageDescription.innerHTML = filename
          ? t('popup.uploadStorageView.description', { filename: escapeHtml(filename) })
          : t('popup.uploadStorageView.descriptionFallback');
        uploadStorageBtn.disabled = false;
      }
    } else {
      uploadStorageTabBtn.style.display = 'none';
    }

    renderActiveSessions(isFileContext);

    if (activeSessions.length > 0 && isSimpleLaunch) {
      showView('sessions');
    } else {
      showView('launch');
    }

    setContextualStatus();
  } catch (error) {
    setStatus(t('popup.status.error', { message: messageOf(error) }), true);
    showView('launch');
    launchBtn.disabled = true;
  }
}

sessionsTabBtn.addEventListener('click', () => showView('sessions'));
// Back from a session in the framed launcher, the sessions shown are the server's, not the page's memory.
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'visible' && inFrame() && availableApps.length) void refreshActiveSessions();
});
launchTabBtn.addEventListener('click', () => showView('launch'));
manageFilesBtn.addEventListener('click', () => {
  void bridge.openPage('files');
  if (!inFrame()) void bridge.close();
});
uploadFilesTabBtn.addEventListener('click', () => {
  void bridge.openPage('upload');
  if (!inFrame()) void bridge.close();
});
uploadStorageTabBtn.addEventListener('click', () => showView('upload-storage'));
uploadStorageBtn.addEventListener('click', handleUploadToStorage);
launchBtn.addEventListener('click', handleLaunch);
homeDirSelect.addEventListener('change', updateMoveHome);
moveHomeSelect.addEventListener('change', handleMoveHome);
whereSelect.addEventListener('change', () => {
  if (!homeDirFormGroup.classList.contains('hidden')) populateHomeDirDropdown();
  updateMoveHome();
  const app = availableApps.find((a) => a.id === selectedAppId);
  if (app) populateGpuDropdown(app);
});
vpnSelect.addEventListener('change', () => populateVpnEndpoints());

sessionsListContainer.addEventListener('click', (e) => {
  const button = closestTo(e, 'button');
  if (!button) return;
  const card = closestTo(e, '.session-card');
  if (!card) return;

  const sessionId = card.dataset.sessionId ?? '';
  const action = button.dataset.action;

  if (action === 'reopen') {
    if (sealskinContext.action === 'file') {
      void handleSendFileToSession(sessionId);
    } else {
      const session = activeSessions.find((s) => s.session_id === sessionId);
      if (session) void reopenOrFocusSession(session);
    }
  } else if (action === 'close') {
    void closeSession(sessionId);
  }
});

appSearchInput.addEventListener('input', (e) => {
  const searchTerm = valueIn(e).toLowerCase();
  queryAll(document, '.app-card-popup').forEach((card) => {
    const appName = (query(card, 'span').textContent ?? '').toLowerCase();
    card.style.display = appName.includes(searchTerm) ? 'flex' : 'none';
  });
});

void init();
