/**
 * The options page as an administrator has it open, on the small document.
 * @module
 */
import { openPage, settle, type Answers, type Page } from './page-dom.ts';

/** What the page asks the server for as it opens. */
const OPENING: Answers = {
  '/api/admin/status': { username: 'ada', is_admin: true, settings: {} },
  '/api/admin/data': { admins: [], users: [], groups: [], gpus: [], proot_catalogs: [], browser_policies: [], collaboration_profiles: [], proot_remote: 'owner/apps' },
  '/api/admin/apps/stores': [],
  '/api/admin/apps/installed': [],
  '/api/admin/apps/templates': [{ name: 'Default', settings: {} }],
  'GET /api/ui/template_schema': { sections: [], settings: [] },
};

/**
 * Open the page and wait for its dashboard. A file of tests opens one page: its modules are read once.
 * @param answers What the server answers beside, or in place of, an empty installation's.
 * @returns The page.
 */
export async function openOptions(answers: Answers): Promise<Page> {
  // The page has no language file here, so it says its keys.
  Object.assign(console, { error() {}, warn() {} });
  const page = openPage('options.html', { ...OPENING, ...answers });
  await import('../src/ui/options.ts');
  await settle();
  return page;
}

/** Show a section as its link does. */
export async function openSection(page: Page, name: string): Promise<void> {
  page.get(`.nav-link[data-tabname="${name}"]`).click();
  await settle();
}
