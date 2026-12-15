// The TypeScript of the client, held to the rules Selkies' web core is.
import js from '@eslint/js'
import globals from 'globals'
import tseslint from 'typescript-eslint'

type Rules = Record<string, unknown>

/** The rules a preset turns on, a config or a list of them. */
const rulesOf = (preset: unknown): Rules =>
  (Array.isArray(preset) ? preset : [preset]).reduce<Rules>((acc, config: { rules?: Rules }) => ({ ...acc, ...config.rules }), {})

/** The parser and plugin every typed file is read with. */
export const parser = tseslint.parser
export const plugins = { '@typescript-eslint': tseslint.plugin }

// The modules ported from JavaScript: no `any`, where a value of unknown
// shape is `unknown` and narrowed, the type-checked rules refusing the `any`
// the DOM and JSON still hand over; no type assertion that narrows, where a
// check narrows and never `as`; and no promise left unhandled.
export const tsRules: Rules = {
  ...js.configs.recommended.rules,
  ...rulesOf(tseslint.configs.recommended),
  // Teardown and capability probes are best-effort: a catch that drops its
  // error says so by being empty.
  'no-empty': ['error', { allowEmptyCatch: true }],
  'no-unused-vars': 'off',
  '@typescript-eslint/no-unused-vars': ['error', { caughtErrors: 'none' }],
  '@typescript-eslint/no-explicit-any': 'error',
  '@typescript-eslint/no-unsafe-argument': 'error',
  '@typescript-eslint/no-unsafe-assignment': 'error',
  '@typescript-eslint/no-unsafe-call': 'error',
  '@typescript-eslint/no-unsafe-member-access': 'error',
  '@typescript-eslint/no-unsafe-return': 'error',
  '@typescript-eslint/no-unsafe-type-assertion': 'error',
  '@typescript-eslint/no-floating-promises': 'error',
}

export default [
  // A rule holds everywhere it applies: no comment turns one off or
  // reconfigures it, so a finding is fixed in the code.
  { linterOptions: { noInlineConfig: true } },
  // The shells, the pages, and the build are JavaScript still, and held to no rule here.
  { ignores: ['dist/', 'node_modules/', 'vendor/', '**/*.js', '**/*.mjs'] },
  {
    files: ['src/lib/narrow.ts', 'src/lib/webcrypto-kem.d.ts', 'src/lib/build-defines.d.ts', 'src/lib/shell-globals.d.ts', 'src/lib/e2ee.ts', 'src/lib/crypto-utils.ts', 'src/lib/i18n.ts', 'src/lib/format.ts', 'src/lib/timezone.ts', 'src/lib/api-error.ts', 'src/lib/platform.ts', 'src/lib/proxy-check.ts', 'src/lib/homes.ts', 'src/lib/gpus.ts', 'src/lib/languages.ts', 'src/lib/session-origin.ts', 'src/lib/qr.ts', 'src/lib/context-store.ts', 'src/lib/modal.ts', 'src/lib/bridge.ts', 'src/lib/host-bridge.ts', 'src/lib/api.ts', 'src/lib/launch-answer.ts', 'src/lib/launch-view.ts', 'src/lib/dom.ts'],
    languageOptions: {
      ecmaVersion: 2022,
      globals: globals.browser,
      parser,
      parserOptions: { sourceType: 'module', project: ['tsconfig.json'], tsconfigRootDir: import.meta.dirname },
    },
    plugins,
    rules: tsRules,
  },
]
