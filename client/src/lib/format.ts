/**
 * Text formatting helpers with no dependency on the host bridge, so the web
 * shell, which is not a framed page, can share them with the served pages.
 * @module
 */

import type { Translator } from './i18n.ts';

/**
 * The comparison `Array.prototype.sort` makes when it is given none.
 * @param a A value to order.
 * @param b The value to order it against.
 * @returns Negative, zero or positive as `String(a)` sorts before, with or after `String(b)` by UTF-16 code units.
 */
export function byCodeUnits(a: unknown, b: unknown): number {
  const x = String(a);
  const y = String(b);
  if (x === y) return 0;
  return x < y ? -1 : 1;
}

/** Escape a value for insertion into HTML text or attribute context. */
export function escapeHtml(value: unknown): string {
  return String(value ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

/**
 * Human readable size.
 * @param bytes The size.
 * @param t Translator (uses common.bytes .. common.pb).
 * @param decimals Digits after the point, at most.
 * @returns The size in the largest unit that keeps it at one or more.
 */
export function formatBytes(bytes: number, t: Translator, decimals = 2): string {
  if (!bytes || bytes === 0) return `0 ${t('common.bytes')}`;
  const k = 1024;
  const dm = decimals < 0 ? 0 : decimals;
  const sizes = [t('common.bytes'), t('common.kb'), t('common.mb'), t('common.gb'), t('common.tb'), t('common.pb')];
  const i = Math.floor(Math.log(bytes) / Math.log(k));
  return Number.parseFloat((bytes / Math.pow(k, i)).toFixed(dm)) + ' ' + sizes[i];
}

/** Absolute date and time for a unix-seconds timestamp. */
export function formatDate(timestamp: number): string {
  return new Date(timestamp * 1000).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
}
