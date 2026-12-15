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

  it('scrolls no AI page sideways, with a task whose title, next step and tags are long', async () => {
    // Arrange: a title and a handoff far wider than the list, words that do not break, many tags
    const title = '修完 QA 找到的约 142 条 Conduit 问题（AI+MCP 57、数据面板 40、请求面板 45）并逐条回归，' + 'averyveryverylongwordwithoutanyspaces'.repeat(3);
    const made = await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title, topic: 'A topic with a rather long name', tags: ['alpha-tag-with-a-long-name', 'beta', 'gamma-tag', 'delta-tag-long', 'epsilon'] } });
    assert.equal(made.json.ok, true, made.text);
    const handoff = 'Next: ' + 'run the migration on every shard, then check the counts against the old cluster; '.repeat(6);
    const changed = await c.api(`/api/ai-panel/tasks/${made.json.value.id}`, { method: 'PATCH', body: { status: 'in_progress', handoff } });
    assert.equal(changed.json.ok, true, changed.text);
    const ai = await c.page(browser, { tab: 'AI' });
    const panel = ai.getByRole('tabpanel', { name: 'AI' });
    // every page, as the phone's menu lists them (hidden on a wider screen, so found by its class)
    const pages = await panel.locator('select.ai-nav-select').evaluate((s) => [...s.options].map((o) => o.value));
    assert.ok(pages.includes('tasks') && pages.length >= 10, pages.join());
    // what can be dragged sideways: the page, and any box that scrolls
    const sideways = () =>
      ai.evaluate(() => {
        const out = [];
        if (document.documentElement.scrollWidth > window.innerWidth) out.push(`the page (${document.documentElement.scrollWidth} > ${window.innerWidth})`);
        for (const el of document.querySelectorAll('[role="tabpanel"] *')) {
          const x = getComputedStyle(el).overflowX;
          if (el.offsetParent && (x === 'auto' || x === 'scroll') && el.scrollWidth > el.clientWidth + 1) out.push(`${el.tagName.toLowerCase()}.${[...el.classList].join('.')} (${el.scrollWidth} > ${el.clientWidth})`);
        }
        return out;
      });
    for (const [width, height] of [[1440, 900], [1280, 800], [375, 760]]) {
      await ai.setViewportSize({ width, height });
      for (const id of pages) {
        // a phone picks the page from the menu; a wider screen, from the side list
        const menu = panel.getByRole('combobox', { name: 'AI page' });
        if (await menu.isVisible()) await menu.selectOption(id);
        else await panel.getByRole('navigation', { name: 'AI panel' }).locator('button').nth(pages.indexOf(id)).click();
        await ai.waitForTimeout(250);
        // Assert
        assert.deepEqual(await sideways(), [], `${id} at ${width}px`);
      }
      // the task open beside the list (on a phone, in its place)
      const menu = panel.getByRole('combobox', { name: 'AI page' });
      if (await menu.isVisible()) await menu.selectOption('tasks');
      else await panel.getByRole('navigation', { name: 'AI panel' }).locator('button').nth(pages.indexOf('tasks')).click();
      const row = panel.locator('.task-row', { hasText: 'Conduit 问题' });
      // the title in two lines at most, the next step one line ending in an ellipsis
      const [lines, next] = await row.evaluate((r) => {
        const t = r.querySelector('.task-row-text');
        const n = r.querySelector('.task-next');
        // one line: the task's number beside it
        const line = r.querySelector('.ref-no').getBoundingClientRect().height;
        return [Math.round(t.getBoundingClientRect().height / line), n.scrollWidth > n.clientWidth && Math.round(n.getBoundingClientRect().height / line) === 1];
      });
      assert.ok(lines <= 2, `the title takes ${lines} lines at ${width}px`);
      assert.ok(next, `the next step is not one cut line at ${width}px`);
      await row.locator('.task-row-main').click();
      await panel.getByLabel('Title', { exact: true }).waitFor();
      assert.deepEqual(await sideways(), [], `the open task at ${width}px`);
      assert.equal(await panel.getByLabel('Title', { exact: true }).inputValue(), title, 'the whole title, open');
    }
    assert.deepEqual(ai.errors, []);
    await ai.context().close();
  });

  it('nests no control inside a tab: each tab’s close button is a button of its own, beside it', async () => {
    await page.setViewportSize({ width: 1440, height: 900 });
    const names = await page.locator('.toptab').allTextContents();
    let closers = 0;
    for (const name of names) {
      await page.locator('.toptab', { hasText: name }).first().click();
      await page.waitForTimeout(150);
      // a second request tab, so the tabs carry their close buttons
      const add = page.locator('.req-tabs:visible .req-tab-add');
      if (await add.count()) await add.first().click();
      const r = await page.evaluate(() => {
        const nested = [...document.querySelectorAll('[role="tab"]')]
          .filter((t) => t.offsetParent && t.querySelector('button, a[href], input, select, textarea, [role="button"], [tabindex]'))
          .map((t) => t.textContent.trim().slice(0, 40));
        const close = [...document.querySelectorAll('.req-tabs .chip-x')].filter((b) => b.offsetParent);
        return { nested, close: close.length, buttons: close.every((b) => b.tagName === 'BUTTON' && !b.closest('[role="tab"]')) };
      });
      assert.deepEqual(r.nested, [], `${name}: a control inside a tab`);
      assert.ok(r.buttons, `${name}: a close control that is not a button beside its tab`);
      closers += r.close;
    }
    // the request tabs were reached (HTTP, gRPC, DB, Kafka, Pulsar, WS)
    assert.ok(closers >= 12, `only ${closers} close buttons were found`);
    assert.deepEqual(page.errors, []);
  });
});
