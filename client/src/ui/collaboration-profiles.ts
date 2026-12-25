/**
 * The Collaboration tab of the admin page: named profiles of what the
 * collaboration rooms of users and groups may do.
 *
 * The list shows every profile with what it turns off and the users and
 * groups that name it. The editor is a form of the profile's switches beside
 * a mock of the room's bar, seen as the controller, a collaborator, or a
 * viewer, which leaves out what each switch turns off as it is flipped. A
 * room always keeps one kind of invite, so the last one on cannot be turned
 * off.
 * @module
 */

import { secureFetch } from '../lib/api.ts';
import { confirmDialog } from '../lib/modal.ts';
import { holding } from '../lib/holding.ts';
import { withoutIsolates } from '../lib/direction.ts';
import { escapeHtml, showToast } from '../lib/dom.ts';
import { byId as $, closestTo, inputText, query, queryAll } from '../lib/elements.ts';
import type { Translator } from '../lib/i18n.ts';
import { fields, isRecord, listOf, messageOf, type Fields } from '../lib/narrow.ts';

const FEATURES = [
  'chat', 'webcams', 'microphones', 'app_switcher', 'input_handoff', 'gamepads',
  'participant_invites', 'readonly_invites', 'participants_share',
];
// The label key of each feature, for the list's summary.
const LABELS: Record<string, string> = {
  chat: 'chat',
  webcams: 'webcams',
  microphones: 'microphones',
  app_switcher: 'appSwitcher',
  input_handoff: 'inputHandoff',
  gamepads: 'gamepads',
  participant_invites: 'participantInvites',
  readonly_invites: 'readonlyInvites',
  participants_share: 'participantsShare',
};
const DEFAULTS: Fields = { ...Object.fromEntries(FEATURES.map((feature) => [feature, true])), resolution: 'follow', max_viewers: -1 };

/** What the page that shows the tab gives it. */
export interface CollaborationOptions {
  t: Translator;
  /** Takes the profiles' ids and names, for the user and group forms. */
  setProfiles: (profiles: { id: unknown; name: unknown }[]) => void;
}

let t: Translator;
let deps: CollaborationOptions;
let wired = false;
let profiles: Fields[] = [];
// The profile in the editor, and whose view of the room the mock shows.
let draft: Fields | null = null;
let dirty = false;
let view: string | undefined = 'controller';

const tk = (key: string, vars?: Record<string, unknown>): string => t(`options.collaboration.${key}`, vars);
/** A profile's viewer limit, which is none below zero. */
const limitOf = (profile: Fields): number => Number(profile.max_viewers);

// --- The list --------------------------------------------------------------------

async function refresh(): Promise<void> {
  try {
    profiles = listOf(fields(await secureFetch('/api/admin/collaboration-profiles', { method: 'GET' })).profiles).filter(isRecord);
  } catch (error) {
    showToast(messageOf(error) ?? '', true);
    return;
  }
  deps.setProfiles(profiles.map(({ id, name }) => ({ id, name })));
  renderList();
}

function usersOf(profile: Fields): unknown[] {
  const used = fields(profile.used_by);
  return [...listOf(used.groups).map((name) => tk('groupNamed', { name })), ...listOf(used.users)];
}

function summary(profile: Fields): string {
  const off = FEATURES.filter((feature) => !profile[feature]).map((feature) => tk(LABELS[feature]));
  if (profile.resolution === 'controller') off.push(tk('resolutionFixedShort'));
  if (limitOf(profile) >= 0) off.push(tk('limitShort', { count: profile.max_viewers }));
  return off.length ? off.join(', ') : tk('nothingOff');
}

function renderList(): void {
  const tbody = query(document, '#cp-table tbody');
  if (!profiles.length) {
    tbody.innerHTML = `<tr><td colspan="4" class="bp-empty">${escapeHtml(tk('none'))}</td></tr>`;
    return;
  }
  tbody.innerHTML = profiles.map((profile) => {
    const used = usersOf(profile);
    return `
      <tr data-id="${escapeHtml(profile.id)}">
        <td><bdi>${escapeHtml(profile.name)}</bdi></td>
        <td>${escapeHtml(summary(profile))}</td>
        <td>${used.length ? escapeHtml(used.join(', ')) : `<span class="bp-muted">${escapeHtml(tk('unused'))}</span>`}</td>
        <td class="actions-cell">
          <button class="warning" data-act="edit">${escapeHtml(t('common.edit'))}</button>
          <button class="secondary" data-act="copy">${escapeHtml(tk('duplicate'))}</button>
          <button class="danger" data-act="delete" ${used.length ? `disabled title="${escapeHtml(tk('inUse', { names: used.join(', ') }))}"` : ''}>${used.length ? '<i class="fas fa-lock"></i> ' : ''}${escapeHtml(t('common.delete'))}</button>
        </td>
      </tr>`;
  }).join('');
}

async function onListClick(event: Event): Promise<void> {
  const button = closestTo(event, 'button[data-act]');
  const row = closestTo(event, 'tr');
  if (!button || !row) return;
  const profile = profiles.find((item) => item.id === row.dataset.id);
  if (!profile) return;
  if (button.dataset.act === 'edit') {
    openEditor(profile);
  } else if (button.dataset.act === 'copy') {
    openEditor({ ...profile, id: '', name: withoutIsolates(tk('copyOf', { name: profile.name })) }, true);
  } else if (button.dataset.act === 'delete') {
    const sure = await confirmDialog(t, {
      title: tk('deleteTitle'), message: tk('confirmDelete', { name: profile.name }), confirm: t('common.delete'), danger: true,
    });
    if (!sure) return;
    try {
      await secureFetch(`/api/admin/collaboration-profiles/${profile.id}`, { method: 'DELETE' });
    } catch (error) {
      showToast(messageOf(error) ?? '', true);
    }
    await refresh();
  }
}

// --- The editor ------------------------------------------------------------------

function openEditor(profile: Fields, changed = false): void {
  const opened: Fields = { ...DEFAULTS, ...profile, id: profile.id || '' };
  draft = opened;
  dirty = changed;
  $('cp-list').style.display = 'none';
  $('cp-editor').style.display = '';
  $('cp-editor-title').textContent = opened.id ? tk('editProfile', { name: opened.name }) : tk('newProfile');
  $('cp-name', 'input').value = inputText(opened.name || '');
  FEATURES.forEach((feature) => { $(`cp-${feature}`, 'input').checked = Boolean(opened[feature]); });
  $('cp-resolution', 'select').value = String(opened.resolution);
  $('cp-max_viewers', 'input').value = limitOf(opened) >= 0 ? inputText(opened.max_viewers) : '';
  paint();
}

async function closeEditor(): Promise<void> {
  if (dirty) {
    const sure = await confirmDialog(t, { title: tk('discardTitle'), message: tk('confirmDiscard'), confirm: tk('discard'), danger: true });
    if (!sure) return;
  }
  draft = null;
  $('cp-editor').style.display = 'none';
  $('cp-list').style.display = '';
  await refresh();
}

/**
 * Read the form into the profile in the editor.
 * @returns That profile, or null where the editor holds none.
 */
function readForm(): Fields | null {
  const edited = draft;
  if (!edited) return null;
  FEATURES.forEach((feature) => { edited[feature] = $(`cp-${feature}`, 'input').checked; });
  edited.resolution = $('cp-resolution', 'select').value;
  const limit = Number.parseInt($('cp-max_viewers', 'input').value, 10);
  edited.max_viewers = Number.isFinite(limit) && limit >= 0 ? limit : -1;
  return edited;
}

async function save(): Promise<void> {
  const edited = readForm();
  if (!edited) return;
  const name = $('cp-name', 'input').value.trim();
  const body: Fields = { ...edited, name };
  delete body.id;
  delete body.used_by;
  if (!name) {
    showToast(tk('nameRequired'), true);
    $('cp-name').focus();
    return;
  }
  try {
    await secureFetch(edited.id ? `/api/admin/collaboration-profiles/${edited.id}` : '/api/admin/collaboration-profiles', {
      method: edited.id ? 'PUT' : 'POST', body: JSON.stringify(body),
    });
  } catch (error) {
    showToast(messageOf(error) ?? '', true);
    return;
  }
  showToast(tk('saved', { name }));
  dirty = false;
  await closeEditor();
}

/** Keep the form consistent and paint the mock from it. */
function paint(): void {
  const shown = draft;
  if (!shown) return;
  // The last kind of invite left on stays on.
  $('cp-participant_invites', 'input').disabled = !shown.readonly_invites;
  $('cp-readonly_invites', 'input').disabled = !shown.participant_invites;
  $('cp-participants_share', 'input').disabled = !(shown.participant_invites && shown.readonly_invites);

  const on = (need: string): boolean => (need === 'follow' ? shown.resolution === 'follow' : Boolean(shown[need]));
  const mock = $('cp-mock');
  queryAll(mock, '[data-needs], [data-roles]').forEach((node) => {
    const needs = (node.dataset.needs || '').split(' ').filter(Boolean);
    const roles = (node.dataset.roles || '').split(' ').filter(Boolean);
    node.hidden = !needs.every(on) || (roles.length > 0 && !(view !== undefined && roles.includes(view)));
  });
  query(mock, '[data-show-when="controller-resolution"]').hidden = shown.resolution !== 'controller';

  const participantLink = view === 'controller' && shown.participant_invites;
  const readonlyLink = shown.readonly_invites && (view === 'controller' || (view === 'participant' && shown.participants_share));
  $('cp-mock-participant-link').hidden = !participantLink;
  $('cp-mock-readonly-link').hidden = !readonlyLink;
  $('cp-mock-invite').hidden = !participantLink && !readonlyLink;
  $('cp-mock-limit').textContent = limitOf(shown) >= 0 ? tk('previewLimit', { count: shown.max_viewers }) : '';
  queryAll(document, '#cp-views button').forEach((button) => {
    button.classList.toggle('active', button.dataset.view === view);
  });
}

function wire(): void {
  wired = true;
  $('cp-new').addEventListener('click', () => openEditor({}));
  query(document, '#cp-table tbody').addEventListener('click', onListClick);
  $('cp-cancel').addEventListener('click', closeEditor);
  const saveButton = $('cp-save', 'button');
  saveButton.addEventListener('click', () => holding(saveButton, save));
  $('cp-form').addEventListener('submit', (event) => event.preventDefault());
  $('cp-form').addEventListener('input', () => {
    if (!draft) return;
    dirty = true;
    readForm();
    paint();
  });
  $('cp-views').addEventListener('click', (event) => {
    const button = closestTo(event, 'button[data-view]');
    if (!button || !draft) return;
    view = button.dataset.view;
    paint();
  });
}

/**
 * Show the tab.
 * @param options The translator, and what takes the profiles' names for the user and group forms.
 */
export async function openCollaborationProfiles(options: CollaborationOptions): Promise<void> {
  t = options.t;
  deps = options;
  if (!wired) wire();
  if (!draft) await refresh();
}
