/**
 * DOM and formatting helpers shared by the served pages.
 * @module
 */

import { bridge, type HelloInfo } from './bridge.ts';
import { secureFetch } from './api.ts';
import type { Translator } from './i18n.ts';
import { fields, isRecord, isTag } from './narrow.ts';

export { byCodeUnits, escapeHtml, formatBytes, formatDate } from './format.ts';

/** Locale reported by the shell, falling back to the browser's. */
export function currentLocale(): string {
  return (bridge.info && bridge.info.locale) || navigator.language;
}

/**
 * Translate a key, returning `fallback` when the key is missing; `{name}` takes its value from `variables` in either.
 * @param t Translator.
 * @param key The key.
 * @param fallback What to say where the dictionary has no such key.
 * @param variables Values of the placeholders.
 * @returns The string.
 */
export function tOr(t: Translator, key: string, fallback: string, variables: Record<string, unknown> = {}): string {
  const value = t(key, variables);
  if (value !== key) return value;
  return Object.entries(variables).reduce((text, [name, given]) => text.split(`{${name}}`).join(String(given)), fallback);
}

/**
 * Relative time in the past ("5 minutes ago").
 * @param timestamp Unix seconds.
 * @param t Translator (uses common.justNow).
 * @returns The time, in the shell's locale.
 */
export function timeAgo(timestamp: number, t: Translator): string {
  const seconds = Math.floor((new Date().getTime() - new Date(timestamp * 1000).getTime()) / 1000);
  if (seconds < 60) return t('common.justNow');
  const rtf = new Intl.RelativeTimeFormat(currentLocale(), { style: 'long', numeric: 'auto' });
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return rtf.format(-minutes, 'minute');
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return rtf.format(-hours, 'hour');
  return rtf.format(-Math.floor(hours / 24), 'day');
}

/**
 * Relative time until a future timestamp ("in 3 days"), or "never".
 * @param timestamp Unix seconds.
 * @param t Translator (uses common.never).
 * @returns The time, in the shell's locale.
 */
export function timeUntil(timestamp: number | null | undefined, t: Translator): string {
  if (!timestamp) return t('common.never');
  const seconds = Math.floor((new Date(timestamp * 1000).getTime() - new Date().getTime()) / 1000);
  const rtf = new Intl.RelativeTimeFormat(currentLocale(), { numeric: 'auto' });
  const days = Math.round(seconds / 86400);
  if (Math.abs(days) > 0) return rtf.format(days, 'day');
  return rtf.format(Math.round(seconds / 3600), 'hour');
}

/** The prefix this page is served under: `/companion` on the companion apps' lane, which the browser's own loads of the API need too. */
export const PAGE_PREFIX: string = typeof location !== 'undefined' && location.pathname.startsWith('/companion/') ? '/companion' : '';

/** An absolute API address as this page reaches it, under the lane's prefix where there is one. */
export function apiUrl(path: string): string;
export function apiUrl(path: unknown): unknown;
export function apiUrl(path: unknown): unknown {
  return PAGE_PREFIX && typeof path === 'string' && path.startsWith('/api/') ? PAGE_PREFIX + path : path;
}

/** The picture standing for an application without one: the brand's logo where one was uploaded, else SealSkin's. */
export const FALLBACK_LOGO: string = (() => {
  try {
    const brand: unknown = JSON.parse(document.querySelector('meta[name="sealskin-brand"]')?.getAttribute('content') || '{}');
    return String(apiUrl((isRecord(brand) && brand.logo) || 'icons/icon128.png'));
  } catch (e) {
    return 'icons/icon128.png';
  }
})();

/** How long an uploaded icon is shown as it was fetched; one replaced meanwhile shows after. */
const ICON_KEPT_MS = 60_000;
/** The uploaded icons asked for, by address, and until when each stands. */
const icons = new Map<string, { src: Promise<string>; until: number }>();

/** Fetch every uploaded icon anew from here on, where the applications were just changed. */
export function forgetIcons(): void {
  icons.clear();
}

/**
 * Resolve an app logo reference to an `img` src. Every picture comes from the
 * server: a store's or a remote's through `/api/logos/`, the brand's through
 * `/api/branding/`, and an uploaded icon as JSON behind the sign-in, returned
 * as a data URL. Anything else, a web address included, shows the fallback.
 * @param logoData Server path or empty.
 * @returns The `src`.
 */
export async function formatLogoSrc(logoData: string | null | undefined): Promise<string> {
  if (!logoData) return FALLBACK_LOGO;
  if (logoData.startsWith('/api/logos/') || logoData.startsWith('/api/branding/')) return apiUrl(logoData);
  if (logoData.startsWith('/api/app_icon/')) {
    // The tiles are drawn anew at each letter of a search, and the browser queues copies of a request one behind another.
    const kept = icons.get(logoData);
    if (kept && Date.now() < kept.until) return kept.src;
    const asked = { src: fetchIcon(logoData), until: Date.now() + ICON_KEPT_MS };
    icons.set(logoData, asked);
    const src = await asked.src;
    if (src === FALLBACK_LOGO && icons.get(logoData) === asked) icons.delete(logoData);
    return src;
  }
  return FALLBACK_LOGO;
}

/** Fetch an uploaded icon as a data URL, the fallback standing in for one the server does not answer with. */
async function fetchIcon(logoData: string): Promise<string> {
  try {
    const response = await secureFetch(logoData, { method: 'GET' });
    const data = fields(response).icon_data_b64;
    if (data) {
      return `data:image/png;base64,${String(data)}`;
    }
  } catch (error) {
    console.error(`Failed to fetch secure icon for ${logoData}:`, error);
  }
  return FALLBACK_LOGO;
}

/** Resolve one `img[data-logo-src]` to its logo, the fallback standing in for one the server has not got. */
async function hydrateLogo(img: HTMLImageElement): Promise<void> {
  const src = await formatLogoSrc(img.dataset.logoSrc);
  if (!src) return;
  if (src !== FALLBACK_LOGO) img.onerror = () => { img.onerror = null; img.src = FALLBACK_LOGO; };
  img.src = src;
}

/** Swap every `img[data-logo-src]` under `scope` for its resolved logo, the fallback standing in for one the server has not got. */
export function hydrateLogos(scope: ParentNode): void {
  scope.querySelectorAll('img[data-logo-src]').forEach((img) => {
    if (isTag(img, 'img')) void hydrateLogo(img);
  });
}

/** Where toasts are put: a live region that is there before the words are, as a screen reader needs it to be. */
let toasts: HTMLElement | null = null;

function toastRegion(): HTMLElement {
  if (toasts) return toasts;
  toasts = document.createElement('div');
  toasts.className = 'toast-region';
  toasts.setAttribute('role', 'status');
  toasts.setAttribute('aria-live', 'polite');
  document.body.appendChild(toasts);
  return toasts;
}

/**
 * Show a transient toast in the corner of the page, and have a screen reader say it.
 * @param message Message (already translated), shown as text.
 * @param isError Show it as a failure.
 * @param durationMs How long it stays; 6 s for a failure and 3 s otherwise.
 */
export function showToast(message: string, isError = false, durationMs?: number): void {
  document.querySelectorAll('.status-toast').forEach((el) => el.remove());
  const toast = document.createElement('div');
  toast.className = `status-toast ${isError ? 'error' : 'success'}`;
  const icon = document.createElement('i');
  icon.className = `fas ${isError ? 'fa-exclamation-circle' : 'fa-check-circle'}`;
  toast.append(icon, ` ${message}`);
  toastRegion().appendChild(toast);
  setTimeout(() => toast.classList.add('visible'), 10);
  setTimeout(() => {
    toast.classList.remove('visible');
    toast.addEventListener('transitionend', () => toast.remove());
  }, durationMs || (isError ? 6000 : 3000));
}

/**
 * Trigger a browser download of a Blob from the page itself.
 * @param blob The file.
 * @param filename The name to save it under.
 */
export function downloadBlob(blob: Blob, filename: string): void {
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  URL.revokeObjectURL(url);
}

/**
 * Mark the document with the shell and platform classes and return the
 * HelloInfo. Called first thing by every served page.
 */
export async function announce(): Promise<HelloInfo> {
  const info = await bridge.hello();
  document.documentElement.classList.add(`shell-${info.shell}`, `platform-${info.platform}`);
  toastRegion();
  return info;
}

/** Insert a mobile safe-area spacer at the top of the body. */
export function addMobileSafeArea(): HTMLDivElement {
  const pad = document.createElement('div');
  pad.className = 'mobile-safe-area';
  pad.style.paddingTop = 'max(40px, env(safe-area-inset-top))';
  pad.style.width = '100%';
  pad.style.backgroundColor = 'var(--bg-card)';
  document.body.insertBefore(pad, document.body.firstChild);
  return pad;
}

/**
 * Prepend a back-arrow button to `header`.
 * @param header The page's header.
 * @param label The button's name, which its arrow has not.
 * @param onClick What the button does.
 * @returns The button.
 */
export function addMobileBackButton(header: HTMLElement, label: string, onClick: () => void): HTMLButtonElement {
  header.style.display = 'flex';
  header.style.alignItems = 'center';
  const backBtn = document.createElement('button');
  backBtn.className = 'mobile-back-btn';
  backBtn.title = label;
  backBtn.innerHTML = '<i class="fas fa-arrow-left"></i>';
  backBtn.onclick = (e) => {
    e.preventDefault();
    onClick();
  };
  header.insertBefore(backBtn, header.firstChild);
  return backBtn;
}
