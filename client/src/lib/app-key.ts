/**
 * An application key as the web app hands it out, and the server address in it.
 * @module
 */

/**
 * Split a key as the web app hands it out, `ssk_<id>_<secret>@<host>:<port>`,
 * into the key the server takes and the server's address. No key holds a
 * space: one in the text is a line the mail or the chat it came in broke.
 * @param text The key as handed out.
 * @returns The key and the address, which is empty where the text names none.
 */
export function splitKey(text: string): { key: string; address: string } {
  const [key, address = ''] = text.replace(/\s+/g, '').split('@', 2);
  return { key, address };
}

/** A host as an address holds it: an IPv6 address in its brackets. */
export function addressHost(host: string): string {
  return host.includes(':') && !host.startsWith('[') && !host.includes('/') ? `[${host}]` : host;
}

/**
 * Split a server address as typed, `host`, `host:port`, or a URL, into host and port; the port is 443 unless given.
 * @param text The address as typed.
 * @returns The host, an IPv6 address in its brackets, and the port, or null for a text that names no server.
 */
export function parseAddress(text: string): { host: string; port: string } | null {
  let value = text.trim().replace(/^[a-z]+:\/\//i, '');
  const path = value.search(/[/?#]/);
  if (path >= 0) value = value.slice(0, path);
  if (!value) return null;
  let port = '443';
  const bracketed = /^(\[[^\]]+\])(?::(\d+))?$/.exec(value);
  if (bracketed) {
    value = bracketed[1];
    if (bracketed[2]) port = bracketed[2];
  } else {
    const at = value.lastIndexOf(':');
    if (at > 0 && value.indexOf(':') === at) {
      port = value.slice(at + 1);
      value = value.slice(0, at);
    }
  }
  if (!value || /^:[^:]*$/.test(value) || !/^\d+$/.test(port)) return null;
  return { host: addressHost(value), port };
}
