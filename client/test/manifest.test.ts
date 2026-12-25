/**
 * The extension's manifests, as built. Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';

void test('Firefox leaves the addresses the extension fetches as they are', () => {
  const manifest = fields(JSON.parse(fs.readFileSync(new URL('../dist/extension/manifest.firefox.json', import.meta.url), 'utf8')));
  // Its own policy for an extension that names none adds upgrade-insecure-requests, and a file of an http:// page is then asked for over HTTPS.
  assert.deepEqual(manifest.content_security_policy, { extension_pages: "script-src 'self'" });
});
