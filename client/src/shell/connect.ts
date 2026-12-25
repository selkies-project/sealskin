/**
 * Connection page (bundled in the extension and the mobile app).
 *
 * The only page that must work with no server. Its first card takes an
 * application key the user made in the web app, which names the server after
 * an `@`, pasted or, on a phone, read from the QR code the web app shows beside
 * it; the others take a key file, or its values one by one. Either way it tests the
 * connection through the background and stores the configuration. It is
 * framed by the shell host and talks to it with the same bridge as the served
 * pages, plus the connect-only requests `getConnectConfig`, `saveConfig`, and
 * `clearConfig`.
 *
 * The stored `sealskinConfig` keeps its historical shape:
 * `{serverIp, apiPort, sessionPort, username, clientPrivateKey,
 *   serverPublicKey, e2ee, searchEngineUrl, userSettings}`, `e2ee` the
 * handshake version the key file asked for (`lib/e2ee.ts`), kept while the
 * server key stays the file's; with an application
 * key it holds `applicationKey` and `signIn: 'app_key'` in place of the two
 * key fields, and both ports name the session port. The web app frames no
 * connection page: it signs in with the server's cookie (`ui/app.js`).
 * @module
 */

import { addressHost, parseAddress, splitKey } from '../lib/app-key.ts';
import { bridge, request, type HelloInfo } from '../lib/bridge.ts';
import { loadTranslator, applyTranslations, type Translator } from '../lib/i18n.ts';
import { generateRsaKeyPair } from '../lib/crypto-utils.ts';
import { confirmDialog } from '../lib/modal.ts';
import { apiError } from '../lib/api-error.ts';
import { byId as $, inputText, query } from '../lib/elements.ts';
import { fields, isRecord, messageOf, type Fields } from '../lib/narrow.ts';

const DEFAULT_SEARCH_ENGINE = 'https://google.com/search?q=';

const connectedView = $('connected-view');
const keyConfigView = $('key-config-view');
const simpleConfigView = $('simple-config-view');
const advancedConfigView = $('advanced-config-view');
const applicationKeyInput = $('applicationKey', 'textarea');
const scanKeyButton = $('scanKey', 'button');
const statusDiv = $('status');
const configFileUpload = $('configFileUpload', 'input');
const configTextArea = $('configTextArea', 'textarea');
const serverIpInput = $('serverIp', 'input');
const apiPortInput = $('apiPort', 'input');
const sessionPortInput = $('sessionPort', 'input');
const usernameInput = $('username', 'input');
const clientPrivateKeyInput = $('clientPrivateKey', 'textarea');
const serverPublicKeyInput = $('serverPublicKey', 'textarea');

let t: Translator = (key) => key;
let info: HelloInfo | null = null;
/** The stored connection, each field as the store holds it. */
let currentConfig: Fields | null = null;
/** The handshake version the last key file or stored configuration asked of the server key it named. */
let e2eeFor: { serverPublicKey: string; version: number } | null = null;
/** The server key of a key file imported on this page and not yet saved, whose saving lifts the server's E2EE pin. */
let importedKeyFor: string | null = null;

function displayStatus(message: string | undefined, isError = false): void {
  statusDiv.classList.toggle('error', isError);
  statusDiv.textContent = message ?? '';
  // The button that asked may be a screen below it.
  if (message) statusDiv.scrollIntoView({ block: 'nearest' });
}

const VIEWS = { connected: connectedView, key: keyConfigView, simple: simpleConfigView, advanced: advancedConfigView };

/** Show one card, the focus going to its title where it was in the card that goes. */
function showView(view: keyof typeof VIEWS): void {
  const focused = Object.values(VIEWS).some((card) => card !== VIEWS[view] && card.contains(document.activeElement));
  for (const card of Object.values(VIEWS)) card.hidden = card !== VIEWS[view];
  if (!focused) return;
  const title = query(VIEWS[view], 'h3');
  title.tabIndex = -1;
  title.focus();
}

/** Whether a configuration signs in with an application key rather than a key file. */
const usesKey = (config: Fields | null): boolean => Boolean(config && config.applicationKey);

function fillForm(config: Fields | null): void {
  if (!config) return;
  serverIpInput.value = String(config.serverIp || '');
  apiPortInput.value = String(config.apiPort || '8000');
  sessionPortInput.value = String(config.sessionPort || '8443');
  usernameInput.value = String(config.username || '');
  clientPrivateKeyInput.value = String(config.clientPrivateKey || '');
  serverPublicKeyInput.value = String(config.serverPublicKey || '');
  e2eeFor = config.e2ee ? { serverPublicKey: String(config.serverPublicKey || '').trim(), version: Number(config.e2ee) } : null;
}

function formConfig(): Fields {
  return {
    serverIp: addressHost(serverIpInput.value.trim()),
    apiPort: apiPortInput.value.trim(),
    sessionPort: sessionPortInput.value.trim(),
    username: usernameInput.value.trim(),
    clientPrivateKey: clientPrivateKeyInput.value.trim(),
    serverPublicKey: serverPublicKeyInput.value.trim(),
    ...(e2eeFor && e2eeFor.serverPublicKey === serverPublicKeyInput.value.trim() ? { e2ee: e2eeFor.version } : {}),
  };
}

/**
 * Fill the form from a key file's text.
 * @param configText The file's JSON.
 * @returns `'key'` for a file that carries an application key, true for one that carries a key pair, and false for
 *   one that does not parse or lacks a value, which the status line then says.
 */
function parseAndApplyConfig(configText: string): boolean | 'key' {
  try {
    const config = fields(JSON.parse(configText));
    // A file exported from a connection with an application key carries the key in place of the key pair.
    if (config.application_key) {
      const { key, address } = splitKey(String(config.application_key));
      applicationKeyInput.value = `${key}@${address || `${config.server_endpoint}:${config.session_port || '443'}`}`;
      showView('key');
      configFileUpload.value = '';
      configTextArea.value = '';
      $('config-file-name').textContent = '';
      return 'key';
    }
    const requiredKeys = ['server_endpoint', 'api_port', 'session_port', 'username', 'private_key', 'server_public_key'];
    for (const key of requiredKeys) {
      if (!(key in config)) {
        throw new Error(`Missing required key in configuration: ${key}`);
      }
    }
    serverIpInput.value = inputText(config.server_endpoint);
    apiPortInput.value = inputText(config.api_port);
    sessionPortInput.value = inputText(config.session_port);
    usernameInput.value = inputText(config.username);
    clientPrivateKeyInput.value = inputText(config.private_key);
    serverPublicKeyInput.value = inputText(config.server_public_key);
    e2eeFor = Number.isInteger(config.e2ee) ? { serverPublicKey: String(config.server_public_key).trim(), version: Number(config.e2ee) } : null;
    importedKeyFor = String(config.server_public_key).trim();

    displayStatus(t('options.status.configApplied'), false);
    showView('advanced');
    configFileUpload.value = '';
    configTextArea.value = '';
    $('config-file-name').textContent = '';
    return true;
  } catch (error) {
    displayStatus(t('options.status.configApplyFailed', { error: messageOf(error) }), true);
    return false;
  }
}

function showConnected(config: Fields): void {
  $('connected-username').textContent = String(config.username || '');
  $('connected-server').textContent = `${config.serverIp}:${config.sessionPort || config.apiPort}`;
  $('connected-how').textContent = t(usesKey(config) ? 'options.config.connectedWithKey' : 'options.config.connectedWithKeyFile');
  showView('connected');
}

/** What the login under way signs in with; null while there is none. */
let connecting: string | null = null;
let logins = 0;

/**
 * Run a login. A second click on the one under way starts no other, but one
 * with something else takes its place: an address that swallows what it is
 * sent keeps the first waiting for minutes.
 * @param what What it signs in with.
 * @param login The login, told whether it still is the last one: from an earlier one nothing is saved or shown any more.
 * @returns Whether it signed in.
 */
async function connectWith(what: string, login: (isLast: () => boolean) => Promise<boolean>): Promise<boolean> {
  if (connecting === what) return false;
  connecting = what;
  const turn = ++logins;
  const isLast = (): boolean => turn === logins;
  try {
    return await login(isLast);
  } finally {
    if (isLast()) connecting = null;
  }
}

/**
 * Save the application key, and the server it names, as the configuration and ask the server who the key is.
 * A key that does not sign in leaves the connection there was before it, also where the page is closed over it.
 * @param isLast Whether no other login was started since.
 * @returns True when the server took the key.
 */
async function keyLogin(isLast: () => boolean): Promise<boolean> {
  const { key, address: named } = splitKey(applicationKeyInput.value);
  if (!key) {
    displayStatus(t('options.status.keyMissing'), true);
    return false;
  }
  const address = parseAddress(named);
  if (!address) {
    displayStatus(t('options.status.keyNoServer'), true);
    return false;
  }
  displayStatus(t('options.status.loggingIn'));
  const config: Fields = {
    serverIp: address.host,
    apiPort: address.port,
    sessionPort: address.port,
    applicationKey: key,
    signIn: 'app_key',
    searchEngineUrl: (currentConfig && currentConfig.searchEngineUrl) || DEFAULT_SEARCH_ENGINE,
  };
  try {
    await request('saveConfig', { config, trial: true });
    const statusData = fields(await bridge.secureFetch('/api/admin/status', { method: 'POST', body: JSON.stringify({}) }));
    if (!isLast()) return false;
    config.username = statusData.username;
    config.userSettings = { ...fields(statusData.settings), is_admin: statusData.is_admin };
    await request('saveConfig', { config });
    await bridge.storageRemove(['sealskinPendingConfig']);
    currentConfig = config;
    applicationKeyInput.value = '';
    displayStatus(t(statusData.is_admin ? 'options.status.loggedInAdmin' : 'options.status.loggedInUser', { username: statusData.username }), false);
    showConnected(config);
    // The extension's full page is the options page; the launcher is for its popup.
    await bridge.openPage('options');
    return true;
  } catch (error) {
    if (!isLast()) return false;
    if (currentConfig) await request('saveConfig', { config: currentConfig }).catch(() => {});
    const { status, detail } = apiError(error);
    // A refused key is a 401 with its code; a locked-out address is a 429 with `locked`.
    const reason = (status === 401 || status === 429) && /^[a-z]+$/.test(detail) ? t(`options.status.keyRefused.${detail}`) : null;
    const known = reason && reason !== `options.status.keyRefused.${detail}`;
    displayStatus(known ? reason : t('options.status.loginFailed', { error: messageOf(error) }), true);
    return false;
  }
}

const handleKeyLogin = (): Promise<boolean> => connectWith(applicationKeyInput.value, keyLogin);

/** Read an application key from the QR code the web app shows and sign in with it. */
async function handleScan(): Promise<void> {
  scanKeyButton.disabled = true;
  try {
    const text = await bridge.scanCode(t('options.config.keyScanInstructions'));
    if (!text) return;
    const { key, address } = splitKey(text);
    if (!key || !parseAddress(address)) {
      displayStatus(t('options.status.scanNotKey'), true);
      return;
    }
    applicationKeyInput.value = text.trim();
    await handleKeyLogin();
  } catch (error) {
    displayStatus(t('options.status.scanFailed', { error: messageOf(error) }), true);
  } finally {
    scanKeyButton.disabled = false;
  }
}

/**
 * Save the form as the active configuration and test it against the server.
 * @param isLast Whether no other login was started since.
 * @returns True when `/api/admin/status` answered.
 */
async function login(isLast: () => boolean): Promise<boolean> {
  displayStatus(t('options.status.loggingIn'));
  const config: Fields = {
    ...formConfig(),
    searchEngineUrl: (currentConfig && currentConfig.searchEngineUrl) || DEFAULT_SEARCH_ENGINE,
  };
  // A key file imported again is how a user takes a server back after a refused handshake (`lib/e2ee.ts`).
  const keyFile = importedKeyFor !== null && importedKeyFor === config.serverPublicKey;
  importedKeyFor = null;
  try {
    await request('saveConfig', { config, keyFile });
    await bridge.storageRemove(['sealskinPendingConfig']);
    const statusData = fields(await bridge.secureFetch('/api/admin/status', {
      method: 'POST',
      body: JSON.stringify({}),
    }));
    if (!isLast()) return false;
    config.userSettings = { ...fields(statusData.settings), is_admin: statusData.is_admin };
    await bridge.updateConfig({ userSettings: config.userSettings });
    currentConfig = config;
    displayStatus(t(statusData.is_admin ? 'options.status.loggedInAdmin' : 'options.status.loggedInUser', {
      username: statusData.username,
    }), false);
    showConnected(config);
    // After a successful login land on the dashboard, not the launcher.
    await bridge.openPage('options');
    return true;
  } catch (error) {
    if (!isLast()) return false;
    currentConfig = config;
    displayStatus(t('options.status.loginFailed', { error: messageOf(error) }), true);
    return false;
  }
}

const handleLogin = (): Promise<boolean> => connectWith(JSON.stringify(formConfig()), login);

function readFileAsText(file: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    // The event carries no message; the reader's own error does.
    reader.onerror = () => reject(reader.error ?? new Error('The file could not be read.'));
    reader.readAsText(file);
  });
}

async function exportConfig(): Promise<void> {
  const form = formConfig();
  const source = currentConfig && (usesKey(currentConfig) || currentConfig.clientPrivateKey) ? currentConfig : form;
  if (!source.username || !(source.clientPrivateKey || source.applicationKey)) {
    displayStatus(t('options.status.generateConfigFailed'), true);
    return;
  }
  const exported = usesKey(source)
    ? {
      server_endpoint: source.serverIp,
      session_port: source.sessionPort,
      username: source.username,
      application_key: `${source.applicationKey}@${source.serverIp}:${source.sessionPort}`,
    }
    : {
      server_endpoint: source.serverIp,
      api_port: source.apiPort,
      session_port: source.sessionPort,
      username: source.username,
      private_key: source.clientPrivateKey,
      server_public_key: source.serverPublicKey,
      ...(source.e2ee ? { e2ee: source.e2ee } : {}),
    };
  const blob = new Blob([JSON.stringify(exported, null, 2)], { type: 'application/json' });
  // The name is a suggestion for the saved file, so it keeps no path or control characters.
  const filename = Array.from(`${source.username}-sealskin-config.json`, (char) => (char < ' ' || '\\/\x7f'.includes(char) ? '_' : char)).join('');
  if (info && info.capabilities && info.capabilities.nativeFileOpen) {
    try {
      await bridge.saveBlob(blob, filename);
    } catch (e) {
      displayStatus(messageOf(e), true);
    }
    return;
  }
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  // The anchor only ever points at the blob made here.
  if (url.startsWith('blob:')) a.href = url;
  a.download = filename;
  a.click();
  URL.revokeObjectURL(url);
}

async function init(): Promise<void> {
  const hello = await bridge.hello();
  info = hello;
  document.documentElement.classList.add(`shell-${hello.shell}`);
  t = await loadTranslator(hello.locale || navigator.language);
  applyTranslations(document.body, t);

  const stored = fields(await request('getConnectConfig'));
  const config = isRecord(stored.config) ? stored.config : null;
  const pendingConfig = isRecord(stored.pendingConfig) ? stored.pendingConfig : null;
  currentConfig = config;
  fillForm(pendingConfig || config);

  if (config && config.serverIp && config.username && (config.clientPrivateKey || usesKey(config)) && !pendingConfig) {
    showConnected(config);
  } else if (pendingConfig) {
    showView('advanced');
  } else {
    showView('key');
  }

  $('open-app').addEventListener('click', () => bridge.openPage('options'));
  $('edit-connection').addEventListener('click', () => showView(usesKey(currentConfig) ? 'key' : 'advanced'));
  $('connectKey').addEventListener('click', handleKeyLogin);
  scanKeyButton.hidden = !(hello.capabilities && hello.capabilities.scanCode);
  scanKeyButton.addEventListener('click', handleScan);
  applicationKeyInput.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      void handleKeyLogin();
    }
  });
  $('show-keyfile-link').addEventListener('click', (e) => { e.preventDefault(); showView('simple'); });
  ['show-key-link', 'show-key-link-2'].forEach((id) => $(id).addEventListener('click', (e) => { e.preventDefault(); showView('key'); }));
  $('export-config-button').addEventListener('click', exportConfig);
  $('logout-button').addEventListener('click', async () => {
    const logout = await confirmDialog(t, {
      title: t('options.dashboard.logoutTitle'),
      message: t('options.dashboard.confirmLogout'),
      confirm: t('options.dashboard.logout'),
      danger: true,
    });
    if (!logout) return;
    await request('clearConfig');
    currentConfig = null;
    fillForm({ apiPort: '8000', sessionPort: '8443' });
    applicationKeyInput.value = '';
    displayStatus(t('options.status.logoutSuccess'), false);
    showView('key');
  });

  $('show-advanced-link').addEventListener('click', (e) => { e.preventDefault(); showView('advanced'); });
  $('hide-advanced-link').addEventListener('click', (e) => { e.preventDefault(); showView('simple'); });

  configFileUpload.addEventListener('change', () => {
    const [file] = configFileUpload.files || [];
    $('config-file-name').textContent = file ? file.name : '';
  });

  $('applyConfig').addEventListener('click', async () => {
    try {
      const text = configTextArea.value.trim();
      const [file] = configFileUpload.files || [];
      let configText;
      if (text) {
        configText = text;
      } else if (file) {
        configText = await readFileAsText(file);
      } else {
        displayStatus(t('options.status.noConfig'), true);
        return;
      }
      const applied = parseAndApplyConfig(configText);
      if (applied === 'key') await handleKeyLogin();
      else if (applied) await handleLogin();
    } catch (e) {
      displayStatus(t('options.status.fileReadError'), true);
    }
  });

  $('save').addEventListener('click', async () => {
    try {
      await bridge.storageSet({ sealskinPendingConfig: formConfig() });
      displayStatus(t('options.status.pendingConfigSaved'), false);
    } catch (error) {
      displayStatus(messageOf(error), true);
    }
  });

  $('login').addEventListener('click', handleLogin);

  $('generateKeyBtn').addEventListener('click', async () => {
    try {
      const keyPair = await generateRsaKeyPair();
      clientPrivateKeyInput.value = keyPair.privateKey;
      $('generatedPubKey', 'textarea').value = keyPair.publicKey;
      $('pubKeyDisplay').hidden = false;
      displayStatus(t('options.status.keyGenerated'));
    } catch (error) {
      displayStatus(t('options.status.keyGenFailed', { error: messageOf(error) }), true);
    }
  });

  $('copyPubKeyBtn').addEventListener('click', () => {
    void navigator.clipboard.writeText($('generatedPubKey', 'textarea').value).then(
      () => displayStatus(t('options.status.publicKeyCopied')),
      () => displayStatus(t('options.status.keyCopyFailed'), true),
    );
  });
}

document.addEventListener('DOMContentLoaded', () => {
  init().catch((error: unknown) => {
    console.error(error);
    displayStatus(messageOf(error), true);
    showView('key');
  });
});
