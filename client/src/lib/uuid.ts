/**
 * Random ids for launches and records.
 * @module
 */

/**
 * A random UUID, version 4. A browser has `crypto.randomUUID` in secure
 * contexts alone, and a page may be served over plain HTTP.
 * @returns The UUID.
 */
export function randomUuid(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('').replace(/(.{8})(.{4})(.{4})(.{4})/, '$1-$2-$3-$4-');
}
