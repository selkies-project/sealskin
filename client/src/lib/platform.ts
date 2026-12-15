/**
 * Which client this code runs as: the name a shell gives the server in the
 * `X-SealSkin-App` header and the pages in `hello`.
 * @module
 */

/** A platform a shell runs on. */
export type Platform = 'chrome' | 'firefox' | 'android' | 'ios' | 'web';

/**
 * Detect the platform the shell runs on.
 * @param shell The build target or the shell name: `extension`, `mobile`, `web`, or `ui`.
 * @returns The platform.
 */
export function detectPlatform(shell: string): Platform {
  const cap = typeof window !== 'undefined' && window.Capacitor;
  if (cap && typeof cap.getPlatform === 'function') {
    const p = cap.getPlatform();
    if (p === 'android' || p === 'ios') return p;
  }
  const ua = (typeof navigator !== 'undefined' && navigator.userAgent) || '';
  if (/Android/i.test(ua) && shell === 'mobile') return 'android';
  if (/iPhone|iPad|iPod/i.test(ua) && shell === 'mobile') return 'ios';
  if (/Firefox/.test(ua)) return 'firefox';
  if (typeof chrome !== 'undefined' && chrome.runtime && chrome.runtime.id) return 'chrome';
  return 'web';
}
