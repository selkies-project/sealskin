/**
 * Installs the mobile polyfill at module-evaluation time so that it exists
 * before `background.ts` (imported next by mobile.ts) runs its top-level code.
 * The hooks are late-bound: mobile.ts fills them in once the host exists.
 * @module
 */
import { installPolyfill, type PolyfillHooks } from '../polyfill.ts';

export const hooks: PolyfillHooks = {
  openExternal: async (url) => { window.open(url, '_system'); },
  openPopup: () => {},
};

installPolyfill({
  openExternal: (url) => hooks.openExternal(url),
  openPopup: () => hooks.openPopup(),
});
