/**
 * What the web app shows a browser the server already knows, by who it is and
 * the `#root` on the address.
 * @module
 */

/** What the choice rests on in a user's status. */
interface Known {
  via: string;
  held: boolean;
}

/**
 * Whether the page is to ask for root's key although a reverse proxy already
 * signs this browser in.
 * @param status The user's status, or null when signed out.
 * @param hash The address's fragment.
 * @returns True where the key field is asked for.
 */
export const asksRootKey = (status: Known | null, hash: string): boolean => status?.via === 'proxy' && hash === '#root';

/**
 * Whether the user can only wait for an administrator. One a proxy signs in
 * still reaches the key field: they may be the administrator, and the proxy
 * leaves them no signed-out page to enter the key on.
 * @param status The user's status, or null when signed out.
 * @param hash The address's fragment.
 * @returns True where the page says to wait, and nothing else.
 */
export const onlyWaits = (status: Known | null, hash: string): boolean => Boolean(status?.held) && !asksRootKey(status, hash);
