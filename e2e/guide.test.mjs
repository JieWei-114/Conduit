// The guide the assistant reads (conduit_guide) names every panel's fields as the window shows
// them. Each field that is always on its panel must be found there by flag_fields, the same way
// the assistant marks one: a guide that drifts from the window fails here.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { launchBrowser, startConduit } from './lib/conduit.mjs';

const guide = JSON.parse(readFileSync(join(import.meta.dirname, '..', 'src-tauri', 'src', 'server', 'ai', 'mcp', 'tools', 'guide.json'), 'utf8'));

let c;
let browser;
let page;
before(async () => {
  c = await startConduit();
  browser = await launchBrowser();
  page = await c.page(browser, { tab: 'HTTP' });
});
after(async () => {
  await browser?.close();
  await c?.stop();
});

describe('The guide to Conduit', () => {
  it('has every tab, and the assistant gets it', async () => {
    const tabs = await page.getByRole('tab').allInnerTexts();
    for (const p of guide.panels) assert.ok(tabs.map((t) => t.trim()).includes(p.name), `no tab ${p.name}`);
    const all = await c.mcp('conduit_guide', {});
    assert.equal(all.error, false, all.text);
    assert.equal(all.json.panels.length, guide.panels.length);
    const http = await c.mcp('conduit_guide', { panel: 'http' });
    assert.ok(http.json.fields.some((f) => f.name === 'URL'));
    assert.ok(http.json.parts.some((p) => p.title.startsWith('Variables')), 'the shared parts are written out');
  });

  for (const p of guide.panels.filter((p) => p.fields.length)) {
    it(`names ${p.name}'s fields as the window shows them`, async () => {
      await page.getByRole('tab', { name: p.name, exact: true }).click();
      const always = p.fields.filter((f) => !f.when).map((f) => ({ field: f.name, note: 'guide check' }));
      if (!always.length) return;
      const r = await c.mcp('flag_fields', { panel: p.name, fields: always });
      assert.equal(r.error, false, r.text);
      assert.deepEqual(r.json.missing ?? [], [], `${p.name}: not on the panel: ${JSON.stringify(r.json.missing)}; it has: ${JSON.stringify(r.json.available)}`);
      await c.mcp('flag_fields', { panel: p.name, fields: [], clear: true });
    });
  }
});
