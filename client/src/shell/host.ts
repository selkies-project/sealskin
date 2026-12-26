/**
 * Frame host for the SealSkin shells.
 *
 * Owns one iframe and decides what it shows:
 *
 *  1. no configuration      -> the bundled connect page (the web app's sign-in panel)
 *  2. configuration present -> `<served base>/ui/<page>.html`
 *  3. server unreachable    -> the unreachable panel (retry / open server /
 *                              change connection)
 *  4. the application key the shell signs in with is dormant, or no longer
 *     taken               -> a panel that sends the user to sign in on the
 *                              web, or back to the connection page
 *  5. the E2EE handshake refused the server's answer (an older handshake
 *     than the client takes from it, or one that fails a check)
 *                         -> the refused panel: what happened, why it may
 *                              have, and how to take the server back on
 *                              purpose (no certificate advice, no "Open server")
 *
 * The served base comes from the background (`getUiBase`), which performs the
 * E2EE handshake trying the https session port first and the http API port
 * second. That keeps the Chrome self-signed certificate workflow: the "Open
 * server" button opens the https origin in a top-level tab so the certificate
 * can be accepted, after which https works for both the API and the iframe.
 * With an application key the base is the https session port, and the
 * background first asks the server for the key's standing. A server that has
 * answered over https before is not framed over http again without asking
 * (the held panel), and a page framed over http has a notice above it.
 *
 * On the extension this module runs on its own (see the bottom); the mobile
 * and web shells import `initHost` and pass their shell name and hooks.
 * @module
 */

import { createHost, callBackground, type BackgroundMessage, type HostOptions, type Transport } from '../lib/host-bridge.ts';
import { loadTranslator } from '../lib/i18n.ts';
import { apiError } from '../lib/api-error.ts';
import { REFUSED_OLDER, REFUSED_ANSWER } from '../lib/e2ee.ts';
import { fields, isRecord, isTag, messageOf, stringOr, type Fields } from '../lib/narrow.ts';
import { answerWorker } from '../lib/page-fetch.ts';

const SHELL: string = typeof __SHELL_TARGET__ !== 'undefined' ? __SHELL_TARGET__ : 'extension';
const SHELL_VERSION: string = typeof __UI_VERSION__ !== 'undefined' ? __UI_VERSION__ : 'dev';
const READY_TIMEOUT_MS = 8000;
const LET_GO_MS = 1000;
// An address that answers nothing keeps a connection waiting for minutes; from here on the user may turn to another.
const WAY_OUT_MS = 5000;
const SERVED_PAGES = ['popup', 'home', 'options', 'files', 'upload'];
/** The served page of that name: the list's own string, so a frame's address never holds the name asked for. */
const servedPage = (name: unknown): string | undefined => SERVED_PAGES.find((known) => known === name);

// English fallbacks; replaced by the shell i18n subset (`shell.host.*`) when it loads.
const STRINGS: Record<string, string> = {
  loading: 'Connecting to your SealSkin server…',
  unconfiguredTitle: 'Not connected',
  unconfiguredBody: 'SealSkin is not connected to a server yet.',
  setUp: 'Set up connection',
  unreachableTitle: 'Server unreachable',
  unreachableBody: 'The SealSkin server could not be reached or its web interface did not load.',
  slowBody: 'The web interface did not respond in time.',
  selfSigned: 'If the server uses a self-signed certificate, open it once and accept the certificate, then retry.',
  retry: 'Retry',
  openServer: 'Open server',
  changeConnection: 'Change connection',
  mismatchTitle: 'Update required',
  mismatchBody: 'This app and the server web interface speak different bridge versions. Update the extension or app, or update the server, so both match.',
  dormantTitle: 'Sign in on the web to continue',
  dormantBody: 'Your application key is asleep: your administrator asks for a sign-in on the web now and then. Sign in there, and this app works again.',
  signInWeb: 'Sign in on the web',
  keyTitle: 'This key no longer signs you in',
  keyUnknown: 'The key was revoked or never existed. Make a new one in your profile on the web.',
  keyExpired: 'The key expired. Make a new one in your profile on the web.',
  keyDisabled: 'Your administrator does not allow application keys for your account.',
  keyClient: 'Your administrator does not allow this app to use application keys.',
  heldTitle: 'Secure connection failed',
  heldBody: 'This server has answered over HTTPS before, so SealSkin does not fall back to plain HTTP on its own. Its certificate may need accepting again (browsers forget an accepted self-signed certificate after a while), or something on this network is blocking the secure port.',
  continuePlain: 'Continue without TLS',
  plainNotice: 'Loaded without TLS: what you send stays end-to-end encrypted, but on an untrusted network this page could be altered. Accept the server\'s certificate to secure it.',
  dismiss: 'Dismiss',
  leaveUpload: 'A file is still being uploaded. Leave this page and lose the upload?',
  refusedOlderTitle: 'Weaker connection refused',
  refusedOlderBody: 'The server answered with an older, weaker handshake than this device has used with it before, or than its key file asks for. SealSkin will not connect to it that way.',
  refusedOlderCauses: 'Likely causes: the server was rolled back to an older SealSkin release, or something between this device and the server is tampering with the connection.',
  refusedAnswerTitle: 'Server answer refused',
  refusedAnswerBody: 'The server\'s answer failed SealSkin\'s checks: it was not signed with the server key in this connection, or it does not match what this device sent. SealSkin will not connect to it.',
  refusedAnswerCauses: 'Likely causes: the server was set up again with a new key, or something between this device and the server is tampering with the connection.',
  refusedRecover: 'To connect again on purpose, ask your administrator which SealSkin release the server runs and for its current key file, then choose Change connection and import that key file.',
};
// The prefix background.ts puts on a handshake failure where plain http waits for the user.
const HTTPS_HELD = 'https-held: ';
// The panel of each refused E2EE handshake's code (`lib/e2ee.ts`).
const REFUSED_PANELS: Record<string, string | undefined> = { [REFUSED_OLDER]: 'refusedOlder', [REFUSED_ANSWER]: 'refusedAnswer' };
/** The panel of a failed call's code, where the code is a refused handshake's. */
const refusedPanel = (code: unknown): string | undefined => (typeof code === 'string' ? REFUSED_PANELS[code] : undefined);
// What the server answers for an application key that signs nobody in (`app.application_keys`).
const KEY_REFUSALS: Record<string, string | undefined> = { dormant: 'dormant', unknown: 'keyUnknown', expired: 'keyExpired', disabled: 'keyDisabled', client: 'keyClient' };

/**
 * The code of a refused application key in a failed call, or null for any other failure.
 * @param error The error, or its message.
 * @returns The code the server refused the key with.
 */
function keyRefusal(error: unknown): string | null {
  const { status, detail } = apiError(error);
  return status === 401 && KEY_REFUSALS[detail] ? detail : null;
}

/**
 * Translate the host panel strings in place using the bundled i18n subset.
 * Falls back silently to the English defaults if loading fails.
 */
async function localizeStrings(): Promise<void> {
  try {
    const t = await loadTranslator(navigator.language);
    for (const key of Object.keys(STRINGS)) {
      const value = t(`shell.host.${key}`);
      if (typeof value === 'string' && value && value !== `shell.host.${key}`) STRINGS[key] = value;
    }
  } catch (e) {
    /* keep English */
  }
}

function extensionTransport(message: BackgroundMessage): Promise<unknown> {
  return new Promise((resolve, reject) => {
    try {
      chrome.runtime.sendMessage(message, (response) => {
        if (chrome.runtime.lastError) {
          reject(new Error(chrome.runtime.lastError.message));
        } else {
          resolve(response);
        }
      });
    } catch (e) {
      reject(e);
    }
  });
}

/**
 * Relay to a background running in this window (mobile and web shells).
 * @param message The message.
 * @returns The background's reply.
 */
export function pageTransport(message: BackgroundMessage): Promise<unknown> {
  return new Promise((resolve, reject) => {
    if (typeof window.handleMessage !== 'function') {
      reject(new Error('Background is not loaded.'));
      return;
    }
    window.handleMessage(message, { id: 'mobile-shell' }, resolve);
  });
}

/** What a shell gives the host it starts, each in place of the extension's own way. */
export interface HostOverrides extends Pick<HostOptions, 'saveBlob' | 'scanCode' | 'reserveTab' | 'streamDownload' | 'adoptLaunch' | 'closeTab' | 'onLeave'> {
  /** `extension`, `mobile`, or `web`; the build target by default. */
  shell?: string;
  transport?: Transport;
  /** The page a shell shows as its launcher in place of `popup`. */
  launcher?: string;
  /** Web app: shows its sign-in in the panel in place of the connect page. */
  connect?: () => void;
  /** Called with the page the frame turns to and its parameters: the mobile back button and the web app's address. */
  onPageChange?: (page: string, params?: Record<string, string>) => void;
}

/** What a shell holds of the host it started. */
export interface HostApi {
  boot(): Promise<void>;
  /** Whether the page asked for was opened: false where the user stays with an upload. */
  openPage(target: unknown, extraParams?: object): boolean;
  /** The page the frame shows. */
  currentPage(): string;
  /** Whether there was a connection when the last page but the connection page was asked for. */
  connected(): boolean;
  /** The base the last served page was framed from, or null before one. */
  servedBase(): string | null;
}

/**
 * The frame and the panel of a host page.
 * @returns The two elements.
 * @throws Error On a page without them, which every host page's markup rules out.
 */
function hostElements(): { iframe: HTMLIFrameElement; panel: HTMLDivElement } {
  const iframe = document.getElementById('app-frame');
  const panel = document.getElementById('host-panel');
  if (!isTag(iframe, 'iframe') || !isTag(panel, 'div')) throw new Error('This page is no shell host.');
  return { iframe, panel };
}

/**
 * Start the host.
 * @param overrides What the shell does in place of the extension's own way.
 * @returns The host's page navigation.
 */
export function initHost(overrides: HostOverrides = {}): HostApi {
  const params = new URLSearchParams(location.search);
  const { iframe, panel } = hostElements();
  const shell = overrides.shell || SHELL;
  const rawTransport = overrides.transport || (shell === 'extension' ? extensionTransport : pageTransport);
  // A call the server refuses for the application key's sake takes the frame over: the page could only show an error.
  const transport: Transport = async (message) => {
    const reply = await rawTransport(message);
    if (!overrides.connect && message.type === 'secureFetch' && isRecord(reply) && reply.success === false) {
      const code = keyRefusal(reply.error);
      const refused = refusedPanel(reply.code);
      if (code && lastConfig && lastConfig.applicationKeyHeld) showPanel(code === 'dormant' ? 'dormant' : 'key', code);
      // So does a refused handshake under a served page; the connect page reports its own.
      else if (refused && !framedConnect) showPanel(refused, stringOr(reply.error));
    }
    // The prefix is for `boot`; a page would show it.
    if (message.type !== 'getUiBase' && isRecord(reply) && typeof reply.error === 'string' && reply.error.startsWith(HTTPS_HELD)) {
      return { ...reply, error: reply.error.slice(HTTPS_HELD.length) };
    }
    return reply;
  };

  const launcher = overrides.launcher || 'popup';
  let page = document.body.dataset.page || params.get('page') || launcher;
  if (page === 'popup') page = launcher;
  // Extra query parameters (anything except page/tab) are forwarded to the served page.
  let pageParams: Record<string, string> = {};
  for (const [key, value] of params.entries()) {
    if (key !== 'page' && key !== 'tab') pageParams[key] = value;
  }
  const isPopupWindow = shell === 'extension' && document.body.dataset.page === 'popup' && !params.has('tab');
  let framedConnect = false;
  let readyTimer: ReturnType<typeof setTimeout> | null = null;
  let wayOutTimer: ReturnType<typeof setTimeout> | undefined;
  // Counts the boots, of which the last one alone turns the frame or shows its failure.
  let boots = 0;
  let lastBase: string | null = null;
  let lastConfig: Fields | null = null;

  // While the framed page is sending a file: tells it that the user agreed to leave.
  let agree: (() => void) | null = null;
  // What waits for that page to let go.
  let turn: (() => void) | null = null;
  function hold(on: boolean): Promise<void> | void {
    // Forgotten first: turning the frame comes back here.
    const [agreed, turned] = [agree, turn];
    agree = turn = null;
    agreed?.();
    turned?.();
    if (on) return new Promise((resolve) => { agree = resolve; });
  }

  const bg = (type: string, payload?: unknown): Promise<unknown> => callBackground(transport, type, payload);

  function showPanel(kind: string | null, detail = ''): void {
    if (readyTimer) { clearTimeout(readyTimer); readyTimer = null; }
    clearTimeout(wayOutTimer);
    // The button that asked for this goes with its panel; the focus moves on to what took its place.
    const focused = panel.contains(document.activeElement);
    panel.innerHTML = '';
    if (!kind) {
      panel.hidden = true;
      iframe.hidden = false;
      if (focused) iframe.focus();
      return;
    }
    iframe.hidden = true;
    panel.hidden = false;

    const box = document.createElement('div');
    box.className = 'host-box';
    // Read out as it appears; waiting interrupts nobody.
    box.setAttribute('role', kind === 'loading' ? 'status' : 'alert');
    box.tabIndex = -1;
    const logo = document.createElement('img');
    logo.src = 'icons/icon128.png';
    logo.alt = 'SealSkin';
    logo.className = 'host-logo';
    box.appendChild(logo);

    const addText = (tag: string, text: string, cls?: string): HTMLElement => {
      const el = document.createElement(tag);
      el.textContent = text;
      if (cls) el.className = cls;
      box.appendChild(el);
      return el;
    };
    const addButton = (label: string, cls: string, onClick: () => unknown): HTMLButtonElement => {
      const b = document.createElement('button');
      b.textContent = label;
      b.className = cls;
      b.addEventListener('click', onClick);
      return b;
    };
    const actions = document.createElement('div');
    actions.className = 'host-actions';

    if (kind === 'loading') {
      const spin = document.createElement('div');
      spin.className = 'host-spinner';
      box.appendChild(spin);
      addText('p', STRINGS.loading, 'host-muted');
      if (!overrides.connect) {
        const change = addButton(STRINGS.changeConnection, 'secondary', () => openPage('connect'));
        change.hidden = true;
        actions.appendChild(change);
        wayOutTimer = setTimeout(() => { change.hidden = false; }, WAY_OUT_MS);
      }
    } else if (kind === 'unconfigured') {
      addText('h2', STRINGS.unconfiguredTitle);
      addText('p', STRINGS.unconfiguredBody, 'host-muted');
      actions.appendChild(addButton(STRINGS.setUp, 'primary', () => openPage('connect')));
    } else if (kind === 'unreachable') {
      addText('h2', STRINGS.unreachableTitle);
      addText('p', STRINGS.unreachableBody, 'host-muted');
      if (lastConfig && lastConfig.serverIp) {
        addText('code', `${lastConfig.serverIp}:${lastConfig.sessionPort || lastConfig.apiPort}`, 'host-server');
      }
      if (detail) addText('p', detail, 'host-error');
      // The web app is on the server's own origin: nothing to open or to change.
      if (!overrides.connect) addText('p', STRINGS.selfSigned, 'host-muted host-small');
      actions.appendChild(addButton(STRINGS.retry, 'primary', () => boot()));
      if (!overrides.connect) {
        actions.appendChild(addButton(STRINGS.openServer, 'secondary', () => openServer()));
        actions.appendChild(addButton(STRINGS.changeConnection, 'secondary', () => openPage('connect')));
      }
    } else if (kind === 'held') {
      addText('h2', STRINGS.heldTitle);
      addText('p', STRINGS.heldBody, 'host-muted');
      if (detail) addText('p', detail, 'host-error');
      actions.appendChild(addButton(STRINGS.openServer, 'primary', () => openServer()));
      actions.appendChild(addButton(STRINGS.retry, 'secondary', () => boot()));
      actions.appendChild(addButton(STRINGS.continuePlain, 'secondary', async () => {
        await bg('allowPlainHttp').catch(() => {});
        void boot();
      }));
    } else if (kind === 'refusedOlder' || kind === 'refusedAnswer') {
      const older = kind === 'refusedOlder';
      addText('h2', older ? STRINGS.refusedOlderTitle : STRINGS.refusedAnswerTitle);
      addText('p', older ? STRINGS.refusedOlderBody : STRINGS.refusedAnswerBody, 'host-muted');
      if (lastConfig && lastConfig.serverIp) {
        addText('code', `${lastConfig.serverIp}:${lastConfig.sessionPort || lastConfig.apiPort}`, 'host-server');
      }
      if (detail) addText('p', detail, 'host-error');
      addText('p', older ? STRINGS.refusedOlderCauses : STRINGS.refusedAnswerCauses, 'host-muted');
      addText('p', STRINGS.refusedRecover, 'host-muted host-small');
      if (!overrides.connect) actions.appendChild(addButton(STRINGS.changeConnection, 'primary', () => openPage('connect')));
      actions.appendChild(addButton(STRINGS.retry, overrides.connect ? 'primary' : 'secondary', () => boot()));
    } else if (kind === 'mismatch') {
      addText('h2', STRINGS.mismatchTitle);
      addText('p', STRINGS.mismatchBody, 'host-muted');
      if (detail) addText('p', detail, 'host-error');
      actions.appendChild(addButton(STRINGS.retry, 'primary', () => boot()));
      if (!overrides.connect) actions.appendChild(addButton(STRINGS.changeConnection, 'secondary', () => openPage('connect')));
    } else if (kind === 'dormant') {
      addText('h2', STRINGS.dormantTitle);
      addText('p', STRINGS.dormantBody, 'host-muted');
      actions.appendChild(addButton(STRINGS.signInWeb, 'primary', () => openServer('/?wake=1')));
      actions.appendChild(addButton(STRINGS.retry, 'secondary', () => boot()));
      actions.appendChild(addButton(STRINGS.changeConnection, 'secondary', () => openPage('connect')));
    } else if (kind === 'key') {
      addText('h2', STRINGS.keyTitle);
      const refusal = KEY_REFUSALS[detail];
      addText('p', (refusal && STRINGS[refusal]) || STRINGS.keyUnknown, 'host-muted');
      actions.appendChild(addButton(STRINGS.changeConnection, 'primary', () => openPage('connect')));
      actions.appendChild(addButton(STRINGS.retry, 'secondary', () => boot()));
    }
    if (actions.childElementCount) box.appendChild(actions);
    panel.appendChild(box);
    if (focused) box.focus();
  }

  let notice: HTMLDivElement | null = null;

  /**
   * The notice above a page the extension frames over plain http, which
   * nothing authenticates, until the user dismisses it for that server.
   */
  function setPlainNotice(base: string | null): void {
    if (notice) { notice.remove(); notice = null; }
    document.documentElement.classList.remove('host-noticed');
    if (shell !== 'extension' || !base || !base.startsWith('http:')) return;
    const dismissed = `sealskinPlainNoticeDismissed:${servedOrigin(base)}`;
    try {
      if (localStorage.getItem(dismissed)) return;
    } catch (e) { /* no storage: shown */ }
    notice = document.createElement('div');
    notice.id = 'host-notice';
    notice.setAttribute('role', 'status');
    const text = document.createElement('span');
    text.textContent = STRINGS.plainNotice;
    const open = document.createElement('button');
    open.textContent = STRINGS.openServer;
    open.addEventListener('click', () => openServer());
    const close = document.createElement('button');
    close.textContent = '\u00d7';
    close.className = 'host-notice-close';
    close.setAttribute('aria-label', STRINGS.dismiss);
    close.title = STRINGS.dismiss;
    close.addEventListener('click', () => {
      try { localStorage.setItem(dismissed, '1'); } catch (e) { /* shown again next time */ }
      setPlainNotice(null);
    });
    notice.append(text, open, close);
    iframe.before(notice);
    document.documentElement.classList.add('host-noticed');
  }

  function servedOrigin(base: string): string {
    try {
      return new URL(base).origin;
    } catch (e) {
      return base;
    }
  }

  async function openServer(path = '/ui/'): Promise<void> {
    const config = lastConfig || fields(await bg('getPublicConfig').catch(() => null));
    if (!config.serverIp) return;
    const url = config.sessionPort
      ? `https://${config.serverIp}:${config.sessionPort}${path}`
      : `http://${config.serverIp}:${config.apiPort}${path}`;
    try {
      await bg('openExternal', { url });
    } catch (e) {
      window.open(url, '_blank');
    }
  }

  /**
   * Turn the frame to a page. The web app keeps the page in its own address,
   * so there the frame makes no history beside it: going back would stop
   * between the two, on another page than the address names.
   */
  function turnFrame(url: string): void {
    void hold(false);
    if (overrides.connect && iframe.contentWindow) iframe.contentWindow.location.replace(url);
    else iframe.src = url;
  }

  function loadConnect(): void {
    if (overrides.connect) {
      framedConnect = false;
      showPanel('loading');
      turnFrame('about:blank');
      page = 'connect';
      if (overrides.onPageChange) overrides.onPageChange(page);
      overrides.connect();
      return;
    }
    framedConnect = true;
    setPlainNotice(null);
    host.setExpectedOrigin(location.origin && location.origin !== 'null' ? location.origin : null);
    showPanel(null);
    turnFrame('connect.html');
    page = 'connect';
    if (overrides.onPageChange) overrides.onPageChange(page);
  }

  function loadServed(base: string, target: string): void {
    framedConnect = false;
    lastBase = base;
    setPlainNotice(base);
    host.setExpectedOrigin(servedOrigin(base));
    showPanel('loading');
    iframe.hidden = false;
    const query = new URLSearchParams(pageParams).toString();
    turnFrame(`${base.replace(/\/$/, '')}/ui/${target}.html${query ? `?${query}` : ''}`);
    readyTimer = setTimeout(() => {
      showPanel('unreachable', STRINGS.slowBody);
    }, READY_TIMEOUT_MS);
    page = target;
    if (overrides.onPageChange) overrides.onPageChange(page, pageParams);
  }

  async function boot(): Promise<void> {
    const turn = ++boots;
    if (page === 'connect') {
      loadConnect();
      return;
    }
    showPanel('loading');
    let config: Fields | null;
    try {
      const answer = await bg('getPublicConfig');
      config = isRecord(answer) ? answer : null;
    } catch (e) {
      config = null;
    }
    if (turn !== boots) return;
    lastConfig = config;
    if (!config || !config.serverIp || !config.username) {
      if (isPopupWindow) showPanel('unconfigured');
      else loadConnect();
      return;
    }
    let base: unknown;
    try {
      base = await bg('getUiBase');
    } catch (e) {
      if (turn !== boots) return;
      const code = keyRefusal(e);
      const message = messageOf(e) || String(e);
      const refused = refusedPanel(isRecord(e) ? e.code : undefined);
      if (code) showPanel(code === 'dormant' ? 'dormant' : 'key', code);
      else if (refused) showPanel(refused, message);
      else if (message.startsWith(HTTPS_HELD)) showPanel('held', message.slice(HTTPS_HELD.length));
      else showPanel('unreachable', message);
      return;
    }
    if (turn !== boots) return;
    loadServed(String(base), servedPage(page) ?? launcher);
  }

  /**
   * Navigate to another page. From the extension popup, served pages other
   * than the popup open in a tab and the popup closes; everywhere else the
   * iframe is navigated in place.
   * @param target The page.
   * @param extraParams Its parameters.
   * @returns False where the page shown is sending a file and the user stays with it.
   */
  function openPage(target: unknown, extraParams?: object): boolean {
    const nextParams: Record<string, string> = extraParams && typeof extraParams === 'object' ? { ...extraParams } : {};
    if (isPopupWindow) {
      if (target === 'popup') {
        pageParams = nextParams;
        void boot();
        return true;
      }
      const query = new URLSearchParams({ page: String(target), ...nextParams }).toString();
      void chrome.tabs.create({ url: chrome.runtime.getURL(`host.html?${query}`) });
      window.close();
      return true;
    }
    // Signed out, the page can send nothing more.
    if (agree && target !== 'connect' && !window.confirm(STRINGS.leaveUpload)) return false;
    pageParams = nextParams;
    page = target === 'connect' ? 'connect' : servedPage(target) ?? launcher;
    if (page === 'popup') page = launcher;
    if (!agree) {
      void boot();
      return true;
    }
    // The page has to let go first, or the browser asks once more with the frame half turned.
    const timer = setTimeout(() => hold(false), LET_GO_MS);
    turn = () => { clearTimeout(timer); void boot(); };
    agree();
    return true;
  }

  const host = createHost({
    shell,
    iframe,
    transport,
    openPage,
    saveBlob: overrides.saveBlob,
    scanCode: overrides.scanCode,
    reserveTab: overrides.reserveTab,
    adoptLaunch: overrides.adoptLaunch,
    closeTab: overrides.closeTab,
    streamDownload: overrides.streamDownload,
    onLeave: overrides.onLeave,
    onHold: hold,
    isConnectPage: () => framedConnect,
    close: () => {
      if (isPopupWindow) window.close();
    },
    onReady: () => {
      showPanel(null);
    },
    onHelloMismatch: (payload) => {
      const said = fields(payload);
      const theirs = said.bridge !== undefined ? said.bridge : '?';
      showPanel('mismatch', `App bridge v1 (${SHELL_VERSION}), server UI bridge v${theirs} (${said.uiVersion || '?'}).`);
    },
  });

  document.documentElement.classList.add(`shell-${shell}`);
  void localizeStrings().finally(() => boot());

  return {
    openPage,
    boot,
    currentPage: () => page,
    connected: () => Boolean(lastConfig?.serverIp && lastConfig.username),
    servedBase: () => lastBase,
  };
}

if (SHELL === 'extension') {
  answerWorker();
  initHost();
}
