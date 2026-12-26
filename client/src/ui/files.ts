/**
 * File manager page. Served by the server, framed by a shell; privileged
 * actions (streaming download, native file open, opening the popup) go
 * through the bridge.
 * @module
 */

import { bridge, type HelloInfo, type PublicConfig } from '../lib/bridge.ts';
import { beginUpload, secureFetch, sendChunk, whileSending } from '../lib/api.ts';
import { pastGateway } from '../lib/api-error.ts';
import { byId, checkedIn, closestTo, inputText, query, queryAll } from '../lib/elements.ts';
import { loadTranslator, applyTranslations, type Translator } from '../lib/i18n.ts';
import { confirmDialog, holdFocus, noticeDialog } from '../lib/modal.ts';
import { fields, isElement, isRecord, isTag, listOf, messageOf, numberOr, recordsOf, type Fields } from '../lib/narrow.ts';
import {
  announce, byCodeUnits, escapeHtml, formatBytes, timeUntil, formatDate, showToast, downloadBlob,
  addMobileSafeArea, addMobileBackButton,
} from '../lib/dom.ts';

/** A file or a folder of a home, as `GET /api/files/list` lists it. */
interface Item {
  name: string;
  path: string;
  is_dir: boolean;
  /** Bytes. */
  size: number;
  /** Seconds since the epoch. */
  mtime: number;
}

/** A public share, as `GET /api/files/shares` lists it. */
interface Share {
  share_id: string;
  original_filename: string;
  /** Its address under the server's. */
  url: string;
  size_bytes: number;
  created_at: number;
  expiry_timestamp: number | null;
  has_password: boolean;
}

/** A file on its way up, as the upload window shows it. */
interface Upload {
  file: File;
  displayName: string;
  /** `pending`, `initiating`, `uploading`, `finalizing`, `completed`, `canceled`, or `error`. */
  status: string;
  /** Percent. */
  progress: number;
  /** Why it failed, in the server's words. */
  reason?: string;
}

/** Where the homes live in a cluster, from `/api/cluster`. */
interface Cluster {
  /** Each home's node, by the home's name. */
  homes: Fields;
  nodes: Fields[];
}

/**
 * A listed file or folder, field by field.
 * @param value The entry as the server sent it.
 * @returns The item.
 */
const itemOf = (value: Fields): Item => ({ name: String(value.name), path: String(value.path), is_dir: Boolean(value.is_dir), size: Number(value.size), mtime: Number(value.mtime) });

/**
 * A listed share, field by field.
 * @param value The entry as the server sent it.
 * @returns The share.
 */
const shareOf = (value: Fields): Share => ({
  share_id: String(value.share_id),
  original_filename: String(value.original_filename),
  url: String(value.url),
  size_bytes: Number(value.size_bytes),
  created_at: Number(value.created_at),
  expiry_timestamp: numberOr(value.expiry_timestamp) ?? null,
  has_password: Boolean(value.has_password),
});

let t: Translator;
let info: HelloInfo;

// --- STATE MANAGEMENT ---
const state: {
  config: PublicConfig | null;
  currentHome: string | null;
  currentPath: string;
  currentPage: number;
  perPage: number;
  selectedItems: Set<string>;
  selectedShares: Set<string>;
  homeDirs: string[];
  currentFileList: Item[];
  publicShares: Share[];
  fileToShare: { home: string | null; path: string } | null;
  sharingAllowed: boolean;
  currentView: string;
  uploadQueue: Map<string, Upload>;
  /** The `/api/cluster` answer in a cluster: which node holds each home. */
  cluster: Cluster | null;
} = {
  config: null,
  currentHome: null,
  currentPath: '/',
  currentPage: 1,
  perPage: 100,
  selectedItems: new Set(),
  selectedShares: new Set(),
  homeDirs: [],
  currentFileList: [],
  publicShares: [],
  fileToShare: null,
  sharingAllowed: false,
  currentView: 'files',
  uploadQueue: new Map(),
  cluster: null,
};

// --- DOM ELEMENTS ---
const homeDirNav = byId('homedir-nav');
const breadcrumbNav = byId('breadcrumb-nav');
const fileListBody = byId('file-list-body');
const filesView = byId('files-view');
const sharesView = byId('shares-view');
const sharesListBody = byId('shares-list-body');
const filesSearchInput = byId('files-search-input', 'input');
const sharesSearchInput = byId('shares-search-input', 'input');
const newFolderBtn = byId('new-folder-btn');
const uploadFileBtn = byId('upload-file-btn');
const fileUploadInput = byId('file-upload-input', 'input');
const uploadFolderBtn = byId('upload-folder-btn');
const folderUploadInput = byId('folder-upload-input', 'input');
const selectAllCheckbox = byId('select-all-check', 'input');
const deleteSelectedBtn = byId('delete-selected-btn');
const deleteSelectedSharesBtn = byId('delete-selected-shares-btn');
const selectionCountSharesSpan = byId('selection-count-shares');
const selectAllSharesCheckbox = byId('select-all-shares-check', 'input');
const selectionCountSpan = byId('selection-count');
const paginationControls = byId('pagination-controls');
const fileManagerFooter = byId('file-manager-footer');
const newFolderModal = byId('new-folder-modal');
const newFolderForm = byId('new-folder-form', 'form');
const fileContentArea = query(document, '.file-content-area');
const shareFileModal = byId('share-file-modal');
const shareFileInfo = byId('share-file-info');
const shareFileForm = byId('share-file-form', 'form');
const dropZoneOverlay = byId('drop-zone-overlay');
const uploadProgressModal = byId('upload-progress-modal');
const uploadProgressList = byId('upload-progress-list');
const cancelUploadBtn = byId('cancel-upload-btn', 'button');
const closeUploadModalBtn = byId('close-upload-modal-btn');

const SPECIAL_HOME = '_sealskin_shared_files';
const SHARED_MOUNT = '/Desktop/files';

/** The latest listing asked for in each view, and whether its answer is still out; the answer of an earlier one is dropped. */
const listings = { files: { asked: 0, loading: false }, shares: { asked: 0, loading: false } };

/** What ends the focus held in each open window. */
const releases = new Map<HTMLElement, () => void>();

/** Open one of the page's windows; Escape closes it where `dismiss` allows. */
function showModal(modal: HTMLElement, dismiss = (): void => hideModal(modal)): void {
  modal.style.display = 'block';
  releases.get(modal)?.();
  releases.set(modal, holdFocus(modal, dismiss));
}

function hideModal(modal: HTMLElement): void {
  modal.style.display = 'none';
  releases.get(modal)?.();
  releases.delete(modal);
}

const displayStatus = (message: string, isError = false): void => showToast(message, isError, 5000);

function shareBaseUrl(): string {
  const config = state.config ?? {};
  return `https://${String(config.serverIp)}:${String(config.sessionPort)}`;
}

// --- API CALLS ---

/** Read the user's home directories; null where the server does not tell them. */
async function fetchHomeDirs(): Promise<string[] | null> {
  try {
    const data = fields(await secureFetch('/api/homedirs', { method: 'GET' }));
    state.homeDirs = listOf(data.home_dirs).filter((dir) => typeof dir === 'string');
    return state.homeDirs;
  } catch (error) {
    displayStatus(t('files.status.homeDirLoadFailed', { error: messageOf(error) }), true);
    return null;
  }
}

async function fetchFiles(): Promise<void> {
  if (!state.currentHome) return;
  const latest = startLoading('files');
  state.currentFileList = [];
  try {
    const params = new URLSearchParams({
      path: state.currentPath,
      page: String(state.currentPage),
      per_page: String(state.perPage),
    });
    const data = fields(await secureFetch(`/api/files/list/${state.currentHome}?${params.toString()}`, { method: 'GET' }));
    if (!latest()) return;
    const items = recordsOf(data.items);
    const lastPage = Math.max(1, Math.ceil(Number(data.total) / state.perPage));
    if (items.length === 0 && state.currentPage > lastPage) {
      // The page went with its last files.
      state.currentPage = lastPage;
      void fetchFiles();
      return;
    }
    state.currentFileList = items.map(itemOf);
    renderFileList();
    renderPagination(data);
    updateSelectionUI();
  } catch (error) {
    if (!latest()) return;
    displayStatus(t('files.status.filesLoadFailed', { error: messageOf(error) }), true);
    fileListBody.innerHTML = `<tr class="empty-row"><td colspan="5">${t('files.placeholders.errorLoading')}</td></tr>`;
    followKeyboard();
  }
}

async function fetchPublicShares(): Promise<void> {
  const latest = startLoading('shares');
  try {
    const data = await secureFetch('/api/files/shares', { method: 'GET' });
    if (!latest()) return;
    state.publicShares = recordsOf(data).map(shareOf);
    renderPublicShares();
  } catch (error) {
    if (!latest()) return;
    displayStatus(t('files.status.sharesLoadFailed', { error: messageOf(error) }), true);
    sharesListBody.innerHTML = `<tr class="empty-row"><td colspan="7">${t('files.placeholders.errorLoading')}</td></tr>`;
  }
}

// --- RENDER FUNCTIONS ---

/**
 * The name of the node that holds a home directory.
 * @param dir The home.
 * @returns The node's name, or '' outside a cluster or for a home with no record.
 */
function holderName(dir: string): string {
  const { cluster } = state;
  const id = cluster && cluster.homes[dir];
  if (!cluster || !id) return '';
  const node = cluster.nodes.find((n) => n.id === id);
  return String(node ? node.name || node.id : id);
}

function renderSidebar(): void {
  homeDirNav.innerHTML = '';

  const normalHomeDirs = state.homeDirs.filter((d) => d !== SPECIAL_HOME).sort(byCodeUnits);
  const clustered = Boolean(state.cluster);

  const specialBtn = document.createElement('button');
  specialBtn.className = `nav-link special-homedir ${state.currentView === 'files' && state.currentHome === SPECIAL_HOME ? 'active' : ''}`;
  specialBtn.dataset.homedir = SPECIAL_HOME;
  if (state.currentView === 'files' && state.currentHome === SPECIAL_HOME) specialBtn.setAttribute('aria-current', 'true');
  specialBtn.dataset.view = 'files';
  // In a cluster each directory is tagged with where it lives; the tag's tooltip says what that means.
  const chip = (label: string, help: string): string => `<span class="node-chip" title="${escapeHtml(help)}">${escapeHtml(label)}</span>`;
  specialBtn.innerHTML = `<i class="fas fa-star fa-fw"></i> <span>${t('files.sidebar.sharedFiles')}</span>${clustered ? chip(t('files.sidebar.allNodes'), t('files.sidebar.sharedHelp')) : ''}`;
  homeDirNav.appendChild(specialBtn);

  normalHomeDirs.forEach((dir) => {
    const button = document.createElement('button');
    button.className = `nav-link ${state.currentView === 'files' && state.currentHome === dir ? 'active' : ''}`;
    button.dataset.homedir = dir;
    if (state.currentView === 'files' && state.currentHome === dir) button.setAttribute('aria-current', 'true');
    button.dataset.view = 'files';
    const node = holderName(dir);
    button.innerHTML = `<i class="fas fa-hdd fa-fw"></i> <span><bdi>${escapeHtml(dir)}</bdi></span>${node ? chip(node, t('files.sidebar.homeHelp', { node })) : ''}`;
    homeDirNav.appendChild(button);
  });

  const publicSharesLink = document.querySelector('.nav-link[data-view="shares"]');
  if (publicSharesLink) {
    publicSharesLink.classList.toggle('active', state.currentView === 'shares');
  }
}

function renderBreadcrumbs(): void {
  const parts = state.currentPath.split('/').filter(Boolean);
  let path = '/';
  breadcrumbNav.innerHTML = `
        <a href="#" class="breadcrumb-item" data-path="/">${t('common.home')}</a>
        ${parts.map((part, index) => {
          path += part + '/';
          const isLast = index === parts.length - 1;
          return `
                <span class="breadcrumb-separator">/</span>
                <a href="#" class="breadcrumb-item ${isLast ? 'active' : ''}" data-path="${escapeHtml(path)}">${escapeHtml(part)}</a>
            `;
        }).join('')}
    `;
}

/** Whether the folder being listed was opened with the keyboard. */
let openedByKey = false;

/** Give the focus of a folder opened with the keyboard to its first entry, or to the path over an empty one. */
function followKeyboard(): void {
  if (!openedByKey) return;
  openedByKey = false;
  const next = fileListBody.querySelector('.file-item-name') ?? breadcrumbNav.querySelector('.breadcrumb-item');
  if (next instanceof HTMLElement) next.focus();
}

function renderFileList(): void {
  if (listings.files.loading) return;
  const searchTerm = filesSearchInput.value.toLowerCase();
  const items = searchTerm
    ? state.currentFileList.filter((item) => item.name.toLowerCase().includes(searchTerm))
    : state.currentFileList;
  const colSpan = 5;
  if (items.length === 0) {
    fileListBody.innerHTML = `<tr class="empty-row"><td colspan="${colSpan}">${t('files.placeholders.folderEmpty')}</td></tr>`;
    followKeyboard();
    return;
  }
  fileListBody.innerHTML = items.map((item) => {
    const isProtectedPath = state.currentHome !== SPECIAL_HOME
      && (item.path === '/Desktop' || item.path === '/Desktop/files');
    const name = escapeHtml(item.name);
    const path = escapeHtml(item.path);
    let actionButtons = '';
    if (state.currentHome === SPECIAL_HOME && !item.is_dir) {
      actionButtons += `<button class="secondary open-btn" data-filename="${name}"><i class="fas fa-play"></i> ${t('common.open')}</button>`;
    }
    if (!item.is_dir && state.sharingAllowed) {
      actionButtons += `<button class="secondary share-btn" data-path="${path}"><i class="fas fa-share-alt"></i> ${t('common.share')}</button>`;
    }

    return `
        <tr data-path="${path}" data-is-dir="${item.is_dir}" class="${state.selectedItems.has(item.path) ? 'selected' : ''}">
            <td class="col-check"><input type="checkbox" data-path="${path}" aria-label="${name}" ${state.selectedItems.has(item.path) ? 'checked' : ''} ${isProtectedPath ? 'disabled' : ''}></td>
            <td class="col-name">
                <div class="file-item-name" role="button" tabindex="0">
                    <i class="fas ${item.is_dir ? 'fa-folder' : 'fa-file-alt'}"></i>
                    <span><bdi>${name}</bdi></span>
                </div>
            </td>
            <td class="col-size">${item.is_dir ? '—' : formatBytes(item.size, t)}</td>
            <td class="col-modified">${formatDate(item.mtime)}</td>
            <td class="col-actions">
                <div class="cell-wrapper">
                    ${actionButtons}
                </div>
            </td>
        </tr>
    `;
  }).join('');
  followKeyboard();
}

function renderPublicShares(): void {
  if (listings.shares.loading) return;
  const searchTerm = sharesSearchInput.value.toLowerCase();
  const filteredShares = searchTerm
    ? state.publicShares.filter((s) => s.original_filename.toLowerCase().includes(searchTerm) || s.share_id.toLowerCase().includes(searchTerm))
    : state.publicShares;

  if (filteredShares.length === 0) {
    sharesListBody.innerHTML = `<tr class="empty-row"><td colspan="7">${t('files.placeholders.noShares')}</td></tr>`;
    return;
  }

  const baseUrl = shareBaseUrl();

  sharesListBody.innerHTML = filteredShares.map((share) => {
    const fullUrl = escapeHtml(baseUrl + share.url);
    const shareId = escapeHtml(share.share_id);
    return `
            <tr data-share-id="${shareId}" class="${state.selectedShares.has(share.share_id) ? 'selected' : ''}">
                <td class="col-check"><input type="checkbox" data-share-id="${shareId}" aria-label="${escapeHtml(share.original_filename)}" ${state.selectedShares.has(share.share_id) ? 'checked' : ''}></td>
                <td class="col-name">
                    <div class="file-item-name">
                        <i class="fas fa-file-alt"></i>
                        <span><bdi>${escapeHtml(share.original_filename)}</bdi></span>
                    </div>
                </td>
                <td class="col-size">${formatBytes(share.size_bytes, t)}</td>
                <td class="col-date">${formatDate(share.created_at)}</td>
                <td class="col-date">${timeUntil(share.expiry_timestamp, t)}</td>
                <td class="col-password">${share.has_password ? t('common.yes') : t('common.no')}</td>
                <td class="col-url">
                    <button class="secondary copy-url-btn" data-url="${fullUrl}" title="${t('common.copyUrl')}"><i class="fas fa-copy"></i></button>
                </td>
            </tr>
        `;
  }).join('');
}

function renderPagination(data: Fields): void {
  const [page, per_page, total] = [Number(data.page), Number(data.per_page), Number(data.total)];
  if (total <= per_page) {
    paginationControls.innerHTML = '';
    fileManagerFooter.style.display = 'none';
    return;
  }
  fileManagerFooter.style.display = 'flex';
  const totalPages = Math.ceil(total / per_page);
  paginationControls.innerHTML = `
        <button class="secondary" data-page="${page - 1}" ${page === 1 ? 'disabled' : ''}>${t('files.pagination.previous')}</button>
        <span class="page-info">${t('files.pagination.pageOf', { page, totalPages })}</span>
        <button class="secondary" data-page="${page + 1}" ${page === totalPages ? 'disabled' : ''}>${t('files.pagination.next')}</button>
    `;
}

/** Hide a view's button for what is selected; the focus on it goes to the box that selects, not to the top of the page. */
function hideDelete(button: HTMLElement, selectAll: HTMLElement): void {
  if (document.activeElement === button) selectAll.focus({ preventScroll: true });
  button.style.display = 'none';
}

function updateSelectionUI(): void {
  const count = state.selectedItems.size;
  if (count > 0) {
    deleteSelectedBtn.style.display = 'inline-flex';
    selectionCountSpan.textContent = String(count);
  } else {
    hideDelete(deleteSelectedBtn, selectAllCheckbox);
  }
  const totalRows = fileListBody.querySelectorAll('tr:not(.empty-row)').length;
  selectAllCheckbox.checked = count > 0 && count === totalRows;
  selectAllCheckbox.indeterminate = count > 0 && count < totalRows;
}

function updateSelectionUIShares(): void {
  const count = state.selectedShares.size;
  if (count > 0) {
    deleteSelectedSharesBtn.style.display = 'inline-flex';
    selectionCountSharesSpan.textContent = String(count);
  } else {
    hideDelete(deleteSelectedSharesBtn, selectAllSharesCheckbox);
  }
  const totalRows = sharesListBody.querySelectorAll('tr:not(.empty-row)').length;
  selectAllSharesCheckbox.checked = count > 0 && count === totalRows;
  selectAllSharesCheckbox.indeterminate = count > 0 && count < totalRows;
}

// --- LOGIC & EVENT HANDLERS ---

/**
 * Show a view as loading and make its listing the latest.
 * @param view The view.
 * @returns Whether that listing still is the latest, which ends the loading; asked once its answer is there.
 */
function startLoading(view: 'files' | 'shares'): () => boolean {
  const listing = listings[view];
  const asked = ++listing.asked;
  listing.loading = true;
  const [body, colSpan] = view === 'files' ? [fileListBody, 5] : [sharesListBody, 7];
  body.innerHTML = `<tr class="empty-row"><td colspan="${colSpan}"><div class="spinner-container"><div class="spinner-small"></div></div></td></tr>`;
  return () => {
    if (asked !== listing.asked) return false;
    listing.loading = false;
    return true;
  };
}

function switchView(view: string, homeDir: string | null = null): void {
  state.currentView = view;

  filesView.classList.remove('active');
  sharesView.classList.remove('active');

  if (view === 'files') {
    state.currentHome = homeDir || state.currentHome;
    filesView.classList.add('active');
    if (sharesSearchInput.value) sharesSearchInput.value = '';
    changeDirectory('/');
  } else if (view === 'shares') {
    sharesView.classList.add('active');
    void fetchPublicShares();
  }
  renderSidebar();
}

function changeDirectory(path: string): void {
  // A home's Desktop/files is where its sessions find the shared files.
  if (state.currentHome !== SPECIAL_HOME && (path === SHARED_MOUNT || path.startsWith(`${SHARED_MOUNT}/`))) {
    state.currentHome = SPECIAL_HOME;
    renderSidebar();
    state.currentPath = path.slice(SHARED_MOUNT.length) || '/';
  } else {
    state.currentPath = path;
  }
  state.currentPage = 1;
  state.selectedItems.clear();
  renderBreadcrumbs();
  void fetchFiles();
}

function handleItemClick(e: Event): void {
  const row = closestTo(e, 'tr');
  if (!row || row.classList.contains('empty-row')) return;

  const path = row.dataset.path || '';
  const isDir = row.dataset.isDir === 'true';
  const checkbox = query(row, 'input[type="checkbox"]', 'input');

  const opener = closestTo(e, '.open-btn');
  if (opener) {
    const filename = opener.dataset.filename;
    bridge.setContext({ action: 'server-file', filename }, true).catch((err: unknown) => {
      displayStatus(`Error: ${messageOf(err)}`, true);
    });
    return;
  }

  if (closestTo(e, '.share-btn')) {
    const filename = query(row, '.file-item-name span').textContent;
    state.fileToShare = { home: state.currentHome, path };
    shareFileInfo.innerHTML = t('files.modals.share.sharingFile', { filename: escapeHtml(filename) });
    showModal(shareFileModal);
    return;
  }

  if (isTag(e.target, 'input') && e.target.type === 'checkbox') return;

  if (closestTo(e, '.file-item-name')) {
    if (isDir) {
      changeDirectory(path);
    } else if (state.currentHome) {
      void downloadFile(state.currentHome, path);
    }
  } else if (!checkbox.disabled) {
    checkbox.checked = !checkbox.checked;
    checkbox.dispatchEvent(new Event('change', { bubbles: true }));
  }
}

/**
 * Fetch every chunk of a file through the API and assemble a Blob.
 * @param home The home the file is in.
 * @param path Its path there.
 * @returns The file's bytes.
 */
async function fetchFileAsBlob(home: string, path: string): Promise<Blob> {
  let chunkIndex = 0;
  let isLastChunk = false;
  const chunks: BlobPart[] = [];
  while (!isLastChunk) {
    const params = new URLSearchParams({ path, chunk_index: String(chunkIndex) });
    const response = fields(await pastGateway(() => secureFetch(`/api/files/download/chunk/${home}?${params.toString()}`, { method: 'GET' })));
    if (response.chunk_data_b64) {
      const binaryString = atob(String(response.chunk_data_b64));
      const bytes = new Uint8Array(binaryString.length);
      for (let i = 0; i < binaryString.length; i++) bytes[i] = binaryString.charCodeAt(i);
      chunks.push(bytes);
    }
    isLastChunk = Boolean(response.is_last_chunk);
    chunkIndex++;
  }
  return new Blob(chunks, { type: 'application/octet-stream' });
}

async function downloadFile(home: string, path: string): Promise<void> {
  const filename = path.split('/').pop() ?? '';
  const caps = fields(info.capabilities);

  if (caps.streamDownload) {
    // The Chrome extension and the web app: a service worker streams the chunks straight into a download.
    try {
      // The browser shows the download with its first bytes, which a slow connection takes a while for.
      displayStatus(t('files.status.downloading', { filename }));
      // The extension answers once the download has begun, the web app once it is over.
      await bridge.downloadFile(home, path, filename);
      return;
    } catch (error) {
      if (messageOf(error) !== 'no-stream-worker') {
        displayStatus(t('files.status.downloadFailed', { error: messageOf(error) }), true);
        return;
      }
    }
  }

  displayStatus(t('files.status.downloading', { filename }) || `Downloading ${filename}...`);
  try {
    const blob = await fetchFileAsBlob(home, path);
    if (caps.nativeFileOpen) {
      await bridge.saveBlob(blob, filename);
      displayStatus(t('files.status.downloadSuccess') || 'File opened');
      return;
    }
    downloadBlob(blob, filename);
    displayStatus(t('files.status.downloadSuccess') || 'Download complete');
  } catch (error) {
    displayStatus(t('files.status.downloadFailed', { error: messageOf(error) }), true);
  }
}

const DELETION_POLL_MS = 500;

/**
 * Wait for a deletion, which the server makes in the background.
 * @param taskId The deletion, as the answer that started it names it.
 * @returns Whether its end is known; the folder's new listing shows what is gone either way.
 * @throws Error With the server's reason for ending it early.
 */
async function deletionEnd(taskId: string): Promise<boolean> {
  for (;;) {
    let task: Fields;
    try {
      task = fields(await secureFetch(`/api/files/delete_status/${taskId}`, { method: 'GET' }));
    } catch (error) {
      // The server forgets a deletion once it has told its end, to an answer lost on the way too; a node that does not answer in time is told the same.
      if (isRecord(error) && error.status === 404) return false;
      throw error;
    }
    if (task.status === 'error') throw new Error(String(task.message));
    if (task.status !== 'pending' && task.status !== 'processing') return true;
    await new Promise((resolve) => { setTimeout(resolve, DELETION_POLL_MS); });
  }
}

async function handleDeleteSelected(): Promise<void> {
  const home = state.currentHome;
  let pathsToDelete = Array.from(state.selectedItems);
  if (state.currentHome !== SPECIAL_HOME) {
    const protectedPaths = ['/Desktop', '/Desktop/files'];
    pathsToDelete = pathsToDelete.filter((path) => !protectedPaths.includes(path));
  }

  if (pathsToDelete.length === 0) {
    if (state.selectedItems.size > 0) displayStatus(t('files.status.deleteProtectedError'), true);
    state.selectedItems.clear();
    updateSelectionUI();
    return;
  }

  displayStatus(t('files.status.deletingItems', { count: pathsToDelete.length }));
  try {
    const started = fields(await secureFetch(`/api/files/delete/${home}`, {
      method: 'POST',
      body: JSON.stringify({ paths: pathsToDelete }),
    }));
    // On its way, a file is not there to be deleted again. What was selected since, in another home or folder, stays so.
    if (state.currentHome === home) pathsToDelete.forEach((path) => state.selectedItems.delete(path));
    renderFileList();
    updateSelectionUI();
    if (typeof started.task_id !== 'string' || await deletionEnd(started.task_id)) displayStatus(t('files.status.deleteSuccess'));
  } catch (error) {
    displayStatus(t('files.status.deleteFailed', { error: messageOf(error) }), true);
  }
  void fetchFiles();
}

/**
 * Copy a share's address and say so, or show it to copy by hand where the browser refuses.
 * @param address The address.
 * @param done What to say once it is copied.
 */
async function copyAddress(address: string, done: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(address);
    displayStatus(done);
  } catch (error) {
    void noticeDialog(t, { title: t('common.copyUrl'), message: t('web.home.copyLinkManual'), value: address });
  }
}

async function handleShareFormSubmit(e: Event): Promise<void> {
  e.preventDefault();
  if (!state.fileToShare) return;

  const password = byId('share-password', 'input').value;
  const expiry = byId('share-expiry', 'input').value;

  const payload: Fields = { home_dir: state.fileToShare.home, path: state.fileToShare.path };
  if (password) payload.password = password;
  if (expiry) payload.expiry_hours = Number.parseInt(expiry, 10);

  try {
    const response = fields(await secureFetch('/api/files/share', { method: 'POST', body: JSON.stringify(payload) }));
    hideModal(shareFileModal);
    switchView('shares');
    sharesSearchInput.value = inputText(response.share_id);
    sharesSearchInput.dispatchEvent(new Event('input'));
    void copyAddress(`${shareBaseUrl()}${String(response.url)}`, t('files.status.shareCreated'));
  } catch (error) {
    displayStatus(t('files.status.shareCreateFailed', { error: messageOf(error) }), true);
  } finally {
    hideModal(shareFileModal);
    shareFileForm.reset();
  }
}

async function handleDeleteSelectedShares(): Promise<void> {
  const shareIdsToDelete = Array.from(state.selectedShares);
  displayStatus(t('files.status.deletingItems', { count: shareIdsToDelete.length }));
  try {
    await Promise.all(shareIdsToDelete.map((shareId) => secureFetch(`/api/files/share/${shareId}`, { method: 'DELETE' })));
    displayStatus(t('files.status.deleteSuccess'));
    state.selectedShares.clear();
    updateSelectionUIShares();
    await fetchPublicShares();
  } catch (error) {
    displayStatus(t('files.status.deleteFailed', { error: messageOf(error) }), true);
  }
}

/**
 * Whether a dropped entry is a file, as its `isFile` says; the typings leave the entry's kind to that flag.
 * @param entry The entry.
 * @returns True for a file's entry.
 */
function isFileEntry(entry: FileSystemEntry): entry is FileSystemFileEntry {
  return entry.isFile;
}

/**
 * Whether a dropped entry is a folder, as its `isDirectory` says.
 * @param entry The entry.
 * @returns True for a folder's entry.
 */
function isDirectoryEntry(entry: FileSystemEntry): entry is FileSystemDirectoryEntry {
  return entry.isDirectory;
}

// --- UPLOAD LOGIC ---
const CHUNK_SIZE = 2 * 1024 * 1024;
/** What a proxy in front answers where it reached no server at all. */
const NO_SERVER_STATUSES = new Set([502, 503]);

/** Files sent at once: the server takes no more than 16 unfinished uploads of a user. */
const UPLOADS_AT_ONCE = 4;
let uploadCount = 0;
/** The uploads under way, for the user to cancel. */
let uploading: AbortController | null = null;
/** The uploads under way that were started apart, which share the window. */
let batches = 0;

/** A file to upload and the folder it goes to. */
interface UploadTask {
  file: File;
  path: string;
  /** What the upload window calls it, where that is not its name. */
  displayName?: string;
}

/**
 * Upload files into a home, a few at a time, with the upload window over the page.
 * @param home The home.
 * @param tasks The files.
 */
async function uploadAll(home: string, tasks: UploadTask[]): Promise<void> {
  if (tasks.length === 0) return;
  if (batches++ === 0) state.uploadQueue.clear();
  if (!uploading || uploading.signal.aborted) uploading = new AbortController();
  const { signal } = uploading;
  const waiting = tasks.map((task): [string, UploadTask] => [`upload-${++uploadCount}`, task]);
  waiting.forEach(([id, { file, displayName }]) => state.uploadQueue.set(id, { file, displayName: displayName || file.name, status: 'pending', progress: 0 }));
  renderUploads();
  const sendNext = async (): Promise<void> => {
    for (let next = waiting.shift(); next; next = waiting.shift()) await uploadFile(next[0], home, next[1], signal);
  };
  await whileSending(() => Promise.all(Array.from({ length: UPLOADS_AT_ONCE }, sendNext)));
  if (--batches > 0) return;
  uploading = null;
  cancelUploadBtn.hidden = true;
  closeUploadModalBtn.hidden = false;
  closeUploadModalBtn.focus();
  void fetchFiles();
}

/** Have the server free the place of an upload that ends here, which it otherwise keeps for half an hour. */
function giveUp(begun: Promise<unknown>): void {
  // One canceled as it begins has its id later.
  begun.then((id) => secureFetch(`/api/upload/${String(id)}`, { method: 'DELETE' })).catch(() => {});
}

async function uploadFile(uploadId: string, home: string, { file, path }: UploadTask, canceled: AbortSignal): Promise<void> {
  // Canceled, a chunk that is stuck on its way is not waited for.
  const gone = new Promise<never>((_, reject) => { canceled.addEventListener('abort', () => reject(new Error('canceled'))); });
  gone.catch(() => {});
  let begun: Promise<unknown> | null = null;
  let finalizing = false;
  try {
    canceled.throwIfAborted();
    updateUploadStatus(uploadId, 'initiating', 0);
    begun = beginUpload(file.name, file.size);
    const serverUploadId = await Promise.race([begun, gone]);

    const totalChunks = Math.ceil(file.size / CHUNK_SIZE);
    for (let i = 0; i < totalChunks; i++) {
      canceled.throwIfAborted();
      await Promise.race([sendChunk(serverUploadId, i, file.slice(i * CHUNK_SIZE, Math.min((i + 1) * CHUNK_SIZE, file.size))), gone]);
      const progress = totalChunks > 1 ? Math.round(((i + 1) / totalChunks) * 95) : 95;
      updateUploadStatus(uploadId, 'uploading', progress);
    }

    canceled.throwIfAborted();
    updateUploadStatus(uploadId, 'finalizing', 98);
    finalizing = true;
    // The server puts a large file together, which takes it a while. It goes on where a proxy waits no longer (504): asked again, it would begin anew beside that.
    await pastGateway(() => secureFetch(`/api/files/upload_to_dir/${home}`, {
      method: 'POST',
      body: JSON.stringify({ path, filename: file.name, upload_id: serverUploadId, total_chunks: totalChunks }),
    }, { timeout: 0 }), NO_SERVER_STATUSES);

    updateUploadStatus(uploadId, 'completed', 100);
  } catch (error) {
    // The server may still be putting the file together where the answer alone was lost.
    if (begun && (canceled.aborted || !finalizing)) giveUp(begun);
    if (canceled.aborted) {
      updateUploadStatus(uploadId, 'canceled', state.uploadQueue.get(uploadId)?.progress || 0);
      return;
    }
    console.error('Upload error:', error);
    updateUploadStatus(uploadId, 'error', state.uploadQueue.get(uploadId)?.progress || 0, messageOf(error));
  }
}

/** Close the upload window, once every upload has ended. */
function closeUploads(): void {
  if (uploading) return;
  hideModal(uploadProgressModal);
  state.uploadQueue.clear();
}

/** Open the upload window on the uploads as they stand. */
function renderUploads(): void {
  cancelUploadBtn.hidden = false;
  cancelUploadBtn.disabled = false;
  closeUploadModalBtn.hidden = true;
  showModal(uploadProgressModal, closeUploads);
  uploadProgressList.innerHTML = Array.from(state.uploadQueue.entries()).map(([id, upload]) => {
    const name = escapeHtml(upload.displayName);
    return `
            <div class="upload-item" data-upload-id="${id}">
                <div class="upload-info">
                    <span class="filename" title="${name}">${name}</span>
                    <span class="status">${t(`files.uploadStatus.${upload.status}`)}</span>
                </div>
                <progress value="${upload.progress}" max="100"></progress>
                <p class="reason" hidden></p>
            </div>
        `;
  }).join('');
  // Those of an earlier start may have come further.
  for (const [id, { status, progress, reason }] of state.uploadQueue) if (status !== 'pending') updateUploadStatus(id, status, progress, reason);
}

function updateUploadStatus(uploadId: string, status: string, progress: number, reason = ''): void {
  const upload = state.uploadQueue.get(uploadId);
  if (!upload) return;
  Object.assign(upload, { status, progress, reason });

  const item = uploadProgressList.querySelector(`[data-upload-id="${uploadId}"]`);
  if (!item) return;
  const line = query(item, '.status');
  line.textContent = t(`files.uploadStatus.${status}`);
  line.className = `status ${status === 'error' ? 'error' : (status === 'completed' ? 'success' : '')}`;
  query(item, 'progress', 'progress').value = progress;
  query(item, '.reason').textContent = reason;
  query(item, '.reason').hidden = !reason;
  // Among many files, those that failed are seen first.
  if (status === 'error') uploadProgressList.prepend(item);
}

/**
 * Upload files with the folders they are in, made where they are missing.
 * @param files The files, their folders in `webkitRelativePath`.
 * @param target The home and the folder they go to: those open now, whatever is opened while the folders are made.
 */
async function handleFolderUpload(files: File[], { currentHome: home, currentPath }: Pick<typeof state, 'currentHome' | 'currentPath'> = state): Promise<void> {
  if (files.length === 0 || !home) return;
  const base = currentPath.endsWith('/') ? currentPath : `${currentPath}/`;
  displayStatus(t('files.status.preparingUpload', { count: files.length }));

  const creations = new Map<string, Promise<unknown>>();
  const taskOf = async (file: File): Promise<UploadTask> => {
    let path = base;
    for (const part of file.webkitRelativePath.split('/').slice(0, -1)) {
      const parent = path;
      path += `${part}/`;
      let creation = creations.get(path);
      if (!creation) {
        creation = secureFetch(`/api/files/create_folder/${home}`, {
          method: 'POST',
          body: JSON.stringify({ path: parent, folder_name: part }),
        }).catch((e: unknown) => {
          if (!(messageOf(e) ?? '').includes('already exists')) throw e;
        });
        creations.set(path, creation);
      }
      await creation;
    }
    return { file, path, displayName: file.webkitRelativePath };
  };

  const prepared = await whileSending(() => Promise.allSettled(files.map(taskOf)));
  const failed = prepared.find((outcome) => outcome.status === 'rejected');
  if (failed) displayStatus(t('files.status.uploadPrepFailed', { error: messageOf(failed.reason) }), true);
  await uploadAll(home, prepared.filter((outcome) => outcome.status === 'fulfilled').map(({ value }) => value));
}

// --- INITIALIZATION ---

async function init(): Promise<void> {
  info = await announce();
  t = await loadTranslator(info.locale);

  if (info.shell === 'mobile') addMobileSafeArea();
  if (info.shell === 'mobile') {
    const header = document.querySelector('.sidebar-header');
    if (header instanceof HTMLElement) addMobileBackButton(header, t('common.back'), () => bridge.openPage('popup'));
  }

  applyTranslations(document.body, t, { html: true });
  document.title = t('files.title');
  byId('new-folder-name').title = t('files.modals.newFolder.nameTitle');

  const config = info.config;
  if (!config || !config.serverIp) {
    document.body.innerHTML = `<h1>${t('files.status.notConfigured')}</h1>`;
    return;
  }
  state.config = config;

  const settings = fields(config.userSettings);
  state.sharingAllowed = Boolean(settings.is_admin) || settings.public_sharing === true;

  const actionsHeader = document.querySelector('#file-list-table .col-actions');
  if (actionsHeader instanceof HTMLElement) {
    actionsHeader.style.display = state.sharingAllowed ? 'table-cell' : 'none';
  }

  if (!state.sharingAllowed) {
    const sharesNavLink = document.querySelector('.nav-link[data-view="shares"]');
    const navContainer = sharesNavLink?.closest('.sidebar-nav');
    if (navContainer instanceof HTMLElement) {
      navContainer.style.display = 'none';
      const separator = navContainer.previousElementSibling;
      if (separator instanceof HTMLElement && separator.classList.contains('nav-separator')) separator.style.display = 'none';
    }
  }

  // Where each home lives, in a cluster: the sidebar tags say so.
  try {
    const mine = fields(await secureFetch('/api/cluster', { method: 'GET' }));
    state.cluster = mine.clustered ? { homes: fields(mine.homes), nodes: recordsOf(mine.nodes) } : null;
  } catch (error) {
    state.cluster = null;
  }

  const homeDirs = await fetchHomeDirs();
  // The shared files are there before the first home is.
  if (homeDirs) {
    const urlParams = new URLSearchParams(window.location.search);
    const homeFromUrl = urlParams.get('home');
    state.currentHome = homeFromUrl !== null && homeDirs.includes(homeFromUrl) ? homeFromUrl : (homeDirs.includes('Desktop') ? 'Desktop' : (homeDirs[0] ?? SPECIAL_HOME));
    switchView('files', state.currentHome);
  } else {
    renderSidebar();
    fileListBody.innerHTML = `<tr class="empty-row"><td colspan="4">${t('files.placeholders.noHomeDirs')}</td></tr>`;
  }

  // Event Listeners
  byId('homedir-sidebar').addEventListener('click', (e) => {
    const button = closestTo(e, '.nav-link');
    if (!button) return;
    if (button.dataset.view === 'files') {
      if (button.dataset.homedir !== state.currentHome || state.currentView !== 'files') {
        switchView('files', button.dataset.homedir ?? null);
      }
    } else if (button.dataset.view === 'shares') {
      switchView('shares');
    }
  });

  filesSearchInput.addEventListener('input', renderFileList);

  breadcrumbNav.addEventListener('click', (e) => {
    e.preventDefault();
    const link = closestTo(e, '.breadcrumb-item');
    if (link && !link.classList.contains('active')) changeDirectory(link.dataset.path ?? '/');
  });

  fileListBody.addEventListener('click', handleItemClick);
  fileListBody.addEventListener('keydown', (e) => {
    if ((e.key !== 'Enter' && e.key !== ' ') || !closestTo(e, '.file-item-name')) return;
    e.preventDefault();
    openedByKey = closestTo(e, 'tr')?.dataset.isDir === 'true';
    handleItemClick(e);
  });
  fileListBody.addEventListener('change', (e) => {
    const box = e.target;
    if (isTag(box, 'input') && box.type === 'checkbox') {
      const path = box.dataset.path ?? '';
      const row = box.closest('tr');
      if (box.checked) {
        state.selectedItems.add(path);
        row?.classList.add('selected');
      } else {
        state.selectedItems.delete(path);
        row?.classList.remove('selected');
      }
      updateSelectionUI();
    }
  });

  selectAllCheckbox.addEventListener('change', (e) => {
    const isChecked = checkedIn(e);
    queryAll(document, '#file-list-body input[type="checkbox"]:not(:disabled)', 'input').forEach((checkbox) => {
      if (checkbox.checked !== isChecked) {
        checkbox.checked = isChecked;
        checkbox.dispatchEvent(new Event('change', { bubbles: true }));
      }
    });
  });

  sharesListBody.addEventListener('change', (e) => {
    const box = e.target;
    if (isTag(box, 'input') && box.type === 'checkbox') {
      const shareId = box.dataset.shareId ?? '';
      const row = box.closest('tr');
      if (box.checked) {
        state.selectedShares.add(shareId);
        row?.classList.add('selected');
      } else {
        state.selectedShares.delete(shareId);
        row?.classList.remove('selected');
      }
      updateSelectionUIShares();
    }
  });

  sharesListBody.addEventListener('click', (e) => {
    const row = closestTo(e, 'tr');
    if (!row || row.classList.contains('empty-row')) return;
    const copyBtn = closestTo(e, '.copy-url-btn');
    if (copyBtn) {
      void copyAddress(copyBtn.dataset.url ?? '', t('files.status.urlCopied'));
      return;
    }
    const checkbox = query(row, 'input[type="checkbox"]', 'input');
    const tag = isElement(e.target) ? e.target.tagName : '';
    if (tag !== 'INPUT' && tag !== 'BUTTON' && !closestTo(e, 'button')) {
      checkbox.checked = !checkbox.checked;
      checkbox.dispatchEvent(new Event('change', { bubbles: true }));
    }
  });

  selectAllSharesCheckbox.addEventListener('change', (e) => {
    const isChecked = checkedIn(e);
    queryAll(document, '#shares-list-body input[type="checkbox"]', 'input').forEach((checkbox) => {
      checkbox.checked = isChecked;
      checkbox.dispatchEvent(new Event('change', { bubbles: true }));
    });
  });

  paginationControls.addEventListener('click', (e) => {
    const button = closestTo(e, 'button', 'button');
    if (button && !button.disabled) {
      state.currentPage = Number.parseInt(button.dataset.page ?? '', 10);
      void fetchFiles();
    }
  });

  newFolderBtn.addEventListener('click', () => showModal(newFolderModal));
  newFolderForm.addEventListener('submit', async (e) => {
    e.preventDefault();
    const folderName = byId('new-folder-name', 'input').value;
    try {
      await secureFetch(`/api/files/create_folder/${state.currentHome}`, {
        method: 'POST',
        body: JSON.stringify({ path: state.currentPath, folder_name: folderName }),
      });
      displayStatus(t('files.status.folderCreated', { folderName }));
      void fetchFiles();
    } catch (error) {
      displayStatus(t('files.status.folderCreateFailed', { error: messageOf(error) }), true);
    }
    hideModal(newFolderModal);
    newFolderForm.reset();
  });

  const confirmDelete = (count: number): Promise<boolean> => confirmDialog(t, {
    title: t('files.modals.confirmDelete.title'),
    message: t('files.modals.confirmDelete.message', { count }),
    confirm: t('common.delete'),
    danger: true,
  });
  deleteSelectedBtn.addEventListener('click', async () => {
    if (await confirmDelete(state.selectedItems.size)) void handleDeleteSelected();
  });
  deleteSelectedSharesBtn.addEventListener('click', async () => {
    if (await confirmDelete(state.selectedShares.size)) void handleDeleteSelectedShares();
  });

  uploadFileBtn.addEventListener('click', () => fileUploadInput.click());
  fileUploadInput.addEventListener('change', () => {
    const { currentHome, currentPath } = state;
    if (currentHome) void uploadAll(currentHome, Array.from(fileUploadInput.files ?? [], (file) => ({ file, path: currentPath })));
    fileUploadInput.value = '';
  });

  uploadFolderBtn.addEventListener('click', () => folderUploadInput.click());
  folderUploadInput.addEventListener('change', () => {
    void handleFolderUpload([...folderUploadInput.files ?? []]);
    folderUploadInput.value = '';
  });

  shareFileForm.addEventListener('submit', handleShareFormSubmit);

  ['dragenter', 'dragover', 'dragleave', 'drop'].forEach((eventName) => {
    fileContentArea.addEventListener(eventName, (e) => {
      e.preventDefault();
      e.stopPropagation();
    });
  });
  ['dragenter', 'dragover'].forEach((eventName) => fileContentArea.addEventListener(eventName, () => dropZoneOverlay.classList.add('visible')));
  ['dragleave', 'drop'].forEach((eventName) => fileContentArea.addEventListener(eventName, () => dropZoneOverlay.classList.remove('visible')));

  fileContentArea.addEventListener('drop', async (e) => {
    const items = e.dataTransfer?.items;
    if (!items) return;
    // Reading a large folder takes a while, in which another may be opened.
    const target = { currentHome: state.currentHome, currentPath: state.currentPath };

    const getFile = (entry: FileSystemFileEntry): Promise<File> => new Promise((resolve, reject) => entry.file(resolve, reject));

    const traverseFileTree = async (entry: FileSystemEntry | null, path = ''): Promise<File[]> => {
      const files: File[] = [];
      // An item that is no file, such as dragged text, has no entry.
      if (!entry) return files;
      if (isFileEntry(entry)) {
        const file = await getFile(entry);
        Object.defineProperty(file, 'webkitRelativePath', { value: path + file.name });
        files.push(file);
      } else if (isDirectoryEntry(entry)) {
        const dirReader = entry.createReader();
        const allEntries: FileSystemEntry[] = [];
        const readBatch = (): Promise<void> => new Promise((resolve, reject) => {
          dirReader.readEntries((entries) => {
            if (entries.length > 0) {
              allEntries.push(...entries);
              readBatch().then(resolve, reject);
            } else {
              resolve();
            }
          }, reject);
        });
        await readBatch();
        for (const subEntry of allEntries) {
          files.push(...await traverseFileTree(subEntry, path + entry.name + '/'));
        }
      }
      return files;
    };

    const allFiles = (await Promise.all(
      Array.from(items).map((item) => traverseFileTree(item.webkitGetAsEntry())),
    )).flat();

    if (allFiles.length > 0) void handleFolderUpload(allFiles, target);
  });

  queryAll(document, '.close-button').forEach((btn) => {
    btn.addEventListener('click', () => hideModal(byId(btn.dataset.modalId ?? '')));
  });

  closeUploadModalBtn.addEventListener('click', closeUploads);
  cancelUploadBtn.addEventListener('click', () => {
    uploading?.abort();
    cancelUploadBtn.disabled = true;
  });
  sharesSearchInput.addEventListener('input', renderPublicShares);
}

void init();
