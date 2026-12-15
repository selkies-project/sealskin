/**
 * Bundle the E2EE tests for a page: Node's test runner, assert and fs come
 * from the shims beside this file.
 * @module
 */
import { fileURLToPath } from 'node:url';

import { build } from 'esbuild';

const shim = (name: string) => fileURLToPath(new URL(`./shims/${name}.ts`, import.meta.url));

/**
 * The tests as one ES module (the file awaits at its top level, so it is not
 * a classic script).
 * @returns The module's source.
 */
export async function bundleTests(): Promise<string> {
  const result = await build({
    entryPoints: [fileURLToPath(new URL('./entry.ts', import.meta.url))],
    bundle: true,
    write: false,
    format: 'esm',
    platform: 'browser',
    target: 'es2022',
    alias: { 'node:test': shim('node-test'), 'node:assert/strict': shim('node-assert'), 'node:fs': shim('node-fs') },
    logLevel: 'warning',
  });
  return result.outputFiles[0].text;
}
