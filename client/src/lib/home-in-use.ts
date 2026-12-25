/**
 * The warning before a launch on a home directory a running session has.
 * Applications of the same kind may not share one: the second refuses to
 * start on the first one's lock, or both write to one profile. The user is
 * asked, never refused. The sessions are the user's on every node of a
 * cluster, as `/api/sessions` lists them.
 * @module
 */
import type { Translator } from './i18n.ts';
import { choiceDialog } from './modal.ts';
import type { Fields } from './narrow.ts';

/** How long a launch waits for the list of sessions before it goes by the one it holds. */
const REFRESH_MS = 3000;

/**
 * The session to name as using a home: one of the application being launched, else the first listed.
 * @param sessions The user's sessions, newest first.
 * @param home The home directory's name; `cleanroom` is nobody's.
 * @param app The application being launched. The server alone names the home of a meta-app, so its own sessions tell besides.
 * @returns The session, or undefined where the home is free.
 */
export function sessionUsing(sessions: Fields[], home: string, app: Fields): Fields | undefined {
  if (!home || home === 'cleanroom') return undefined;
  const same = (session: Fields): boolean => session.app_id === app.id;
  const using = sessions.filter((session) => session.home === home || (app.is_meta_app && same(session) && session.home));
  return using.find(same) || using[0];
}

/**
 * Look for a session using the home of a launch, in a list read anew. A
 * launch that takes a tab at its click cannot wait for that, as the browser
 * then blocks the tab; it goes by the list held unless that names a session.
 * @param home The home directory's name; a cleanroom is not looked for.
 * @param find Look in the list the page holds.
 * @param refresh Read the list anew.
 * @param takesTab Whether the launch takes a tab at its click.
 * @returns The session, or undefined where the home is free.
 */
export async function homeInUse(home: string, find: () => Fields | undefined, refresh: () => Promise<unknown>, takesTab: boolean): Promise<Fields | undefined> {
  if (home === 'cleanroom' || (takesTab && !find())) return undefined;
  await Promise.race([refresh().catch(() => {}), new Promise((resolve) => { setTimeout(resolve, REFRESH_MS); })]);
  return find();
}

/**
 * Say which application has the home and ask what to do.
 * @param t Translator.
 * @param session The session using it.
 * @returns `open` for the running session, `launch` for a second one all the same, null for neither.
 */
export async function askHomeInUse(t: Translator, session: Fields): Promise<'open' | 'launch' | null> {
  const choice = await choiceDialog(t, {
    title: t('popup.homeInUse.title'),
    message: t('popup.homeInUse.message', { app: session.app_name, home: session.home }),
    confirm: t('popup.homeInUse.open'),
    other: t('popup.homeInUse.launch'),
  });
  return choice && (choice === 'confirm' ? 'open' : 'launch');
}
