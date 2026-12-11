// Every panel fits from a phone to a wide screen: the top bar never pushes its buttons off, and no
// panel scrolls sideways.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { launchBrowser, startConduit } from './lib/conduit.mjs';

let c;
let browser;
let page;
before(async () => {
  c = await startConduit();
  browser = await launchBrowser();
  page = await c.page(browser);
});
after(async () => {
  await browser?.close();
  await c?.stop();
});

describe('Layout', () => {
  it('keeps the top bar’s buttons and every tab reachable at every width', async () => {
    for (const width of [375, 680, 900, 1100, 1200, 1279, 1280, 1300, 1366, 1440, 1470, 1512, 1599, 1600, 1680, 1760, 1920]) {
      await page.setViewportSize({ width, height: 800 });
      await page.waitForTimeout(200);
      const r = await page.evaluate((wide) => {
        const dark = [...document.querySelectorAll('.top-actions button')].find((x) => x.textContent === 'Dark');
        const tabs = document.querySelector('.toptabs');
        const fits = tabs.scrollWidth <= tabs.clientWidth + 1;
        return {
          dark: dark.getBoundingClientRect().right <= window.innerWidth,
          page: document.documentElement.scrollWidth <= window.innerWidth,
          // one row from 1280 up: every tab shows whole; below, the tab row may scroll
          tabs: wide ? fits : fits || getComputedStyle(tabs).overflowX === 'auto',
        };
      }, width >= 1280);
      assert.deepEqual(r, { dark: true, page: true, tabs: true }, `at ${width}px`);
    }
  });

  it('shows no panel wider than a phone, each picked from the one Panel menu a phone has', async () => {
    await page.setViewportSize({ width: 375, height: 760 });
    // the tabs give way to one menu: no rows of tabs filling the screen
    assert.equal(await page.locator('.toptabs').isVisible(), false);
    const tabs = await page.locator('.toptab').allTextContents();
    for (const name of tabs) {
      await page.getByLabel('Panel', { exact: true }).selectOption({ label: name });
      await page.waitForTimeout(150);
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), `${name} scrolls sideways`);
    }
    assert.deepEqual(page.errors, []);
  });
});
