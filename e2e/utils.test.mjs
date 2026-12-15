// The Utils panel: a size out of range is said beside the field and never takes the panel down,
// and ⌘K opens a tool by name.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { launchBrowser, startConduit } from './lib/conduit.mjs';

let c;
let browser;
before(async () => {
  c = await startConduit();
  browser = await launchBrowser();
});
after(async () => {
  await browser?.close();
  await c?.stop();
});

describe('Utils', () => {
  it('refuses 0 or 5000 random bytes beside the field, without taking the panel down', async () => {
    const page = await c.page(browser, { tab: 'Utils' });
    try {
      const panel = page.getByRole('tabpanel', { name: 'Utils' });
      // ⌘K opens the tool by name
      await page.getByRole('button', { name: /Go to/ }).click();
      await page.locator('.switcher-input').fill('Utils Random');
      await page.keyboard.press('Enter');
      const size = panel.getByLabel('Bytes');
      for (const bad of ['0', '5000']) {
        await size.fill(bad);
        await panel.getByText(`${bad} bytes is out of range: from 1 to 4096.`).waitFor();
        assert.equal(await panel.getByRole('button', { name: 'Generate', exact: true }).isDisabled(), true);
        await size.press('Enter');
      }
      assert.equal(await page.getByText(/hit a problem/).count(), 0, 'the panel is still there');
      await size.fill('16');
      await panel.getByRole('button', { name: 'Generate', exact: true }).click();
      await panel.locator('textarea, pre, code').filter({ hasText: /^[0-9a-f]{32}$/ }).first().waitFor({ timeout: 5000 });
      assert.deepEqual(page.errors, []);
    } finally {
      await page.context().close();
    }
  });
});
