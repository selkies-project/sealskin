// The TypeScript of the client and of the parity harness, which lints with the
// packages installed here (`tests/parity/eslint.config.mts` takes its rules
// from this file).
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
export const nodeGlobals = globals.node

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

// Code written as TypeScript from the start is held to the whole type-checked
// preset, and to no type assertion that narrows.
export const tsTypeChecked: Rules = {
  ...js.configs.recommended.rules,
  ...rulesOf(tseslint.configs.recommendedTypeChecked),
  'no-empty': ['error', { allowEmptyCatch: true }],
  '@typescript-eslint/no-unused-vars': ['error', { caughtErrors: 'none' }],
  '@typescript-eslint/no-unsafe-type-assertion': 'error',
}

export default [
  // A rule holds everywhere it applies: no comment turns one off or
  // reconfigures it, so a finding is fixed in the code.
  { linterOptions: { noInlineConfig: true } },
  // The shells, the pages, and the build are JavaScript still, and held to no rule here.
  { ignores: ['dist/', 'node_modules/', 'vendor/', '**/*.js', '**/*.mjs'] },
  {
    files: ['src/lib/**/*.ts', 'src/shell/**/*.ts', 'src/ui/sw.ts', 'src/ui/receive.ts', 'src/ui/widget-frame.ts', 'src/ui/upload.ts', 'src/ui/launching.ts', 'src/ui/open.ts', 'src/ui/web-polyfill.ts', 'src/ui/collaboration-profiles.ts', 'src/ui/board-admin.ts', 'src/ui/browser-policies.ts', 'src/ui/app.ts', 'src/ui/files.ts', 'src/ui/popup.ts', 'src/ui/bakery.ts', 'src/ui/board.ts', 'src/ui/home.ts', 'src/ui/room/translation.ts', 'src/ui/room/room.ts'],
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
