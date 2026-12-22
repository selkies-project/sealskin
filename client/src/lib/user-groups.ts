/**
 * The groups a user is in, as the server works them out (`users.rs`, `groups_of`).
 * @module
 */
import { listOf, type Fields } from './narrow.ts';

/** A group name an identity provider gives, as the server matches it: trimmed, a group path's leading `/` dropped. */
const providerName = (name: unknown): string => String(name ?? '').trim().replace(/^\/+/, '');

/**
 * The groups a user is in: those the user's settings name that exist, then
 * those whose own name, or `sso_groups`, the identity provider's groups name.
 * @param named The groups the user's settings name.
 * @param provided The groups the provider named at the last sign-in.
 * @param known The settings of every group that exists, by name.
 * @returns The names; none for a user the default group alone judges.
 */
export function groupsHeld(named: string[], provided: unknown[], known: Map<string, Fields>): string[] {
  const held = named.filter((name) => known.has(name));
  const brought = new Set(provided.map(providerName).filter((name) => name !== ''));
  known.forEach((settings, name) => {
    if (!held.includes(name) && (brought.has(name) || listOf(settings.sso_groups).some((group) => brought.has(providerName(group))))) held.push(name);
  });
  return held;
}
