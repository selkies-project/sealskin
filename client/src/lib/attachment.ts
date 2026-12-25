/**
 * How a service worker answers with a file to save: the web app's, and the
 * Chrome extension's.
 * @module
 */

/**
 * The headers of a download. A header holds no letter past Latin-1, so the
 * name goes in both its forms, plain and encoded; WebKit names the file right
 * only with both.
 * @param filename The name to save the file under.
 * @returns The headers.
 */
export function attachmentHeaders(filename: string): Record<string, string> {
  const ascii = filename.replace(/[^\x20-\x7e]|["\\]/g, '_');
  const encoded = encodeURIComponent(filename).replace(/'/g, '%27');
  return {
    'Content-Type': 'application/octet-stream',
    'Content-Disposition': `attachment; filename="${ascii}"; filename*=UTF-8''${encoded}`,
  };
}
