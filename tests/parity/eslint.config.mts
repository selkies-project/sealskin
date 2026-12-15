// The parity harness is TypeScript Node runs with the types stripped, held to
// the type-checked rules by the ESLint the client installs.
import { nodeGlobals, parser, plugins, tsTypeChecked } from '../../client/eslint.config.mts'

export default [
  { linterOptions: { noInlineConfig: true } },
  {
    files: ['**/*.ts', 'eslint.config.mts'],
    languageOptions: {
      ecmaVersion: 'latest',
      globals: nodeGlobals,
      parser,
      parserOptions: { sourceType: 'module', project: ['tsconfig.json'], tsconfigRootDir: import.meta.dirname },
    },
    plugins,
    rules: tsTypeChecked,
  },
]
