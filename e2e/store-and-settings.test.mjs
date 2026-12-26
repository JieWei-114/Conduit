// Saved data that is broken or unreadable is never overwritten; Settings move the data folder and
// the ports safely.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { chmodSync, existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { launchBrowser, shot, startConduit, tempPath, until } from './lib/conduit.mjs';

let browser;
before(async () => {
  browser = await launchBrowser();
});
after(async () => {
  await browser?.close();
});

describe('Saved data', () => {
  it('moves a file that is not saved data aside, says so, and starts empty without overwriting it', async () => {
    const c = await startConduit({ files: { 'conduit-data.json': 'this is not json {' } });
    try {
      const page = await c.page(browser);
      await page.locator('.store-notice').waitFor({ timeout: 5000 });
      const aside = readdirSync(c.dir).find((f) => f.startsWith('conduit-data.json.unreadable'));
      assert.ok(aside, 'the broken file was not kept aside');
      assert.equal(readFileSync(join(c.dir, aside), 'utf8'), 'this is not json {');
      assert.deepEqual(page.errors, []);
    } finally {
      await c.stop();
    }
  });

  it('saves nothing over a file it cannot read, whoever asks: a save, a page closing, a reset', async () => {
    const c = await startConduit({ files: { 'conduit-data.json': '{"conduit.keep.v1":"\\"precious\\""}' } });
    const f = join(c.dir, 'conduit-data.json');
    try {
      chmodSync(f, 0o000);
      assert.equal((await c.api('/api/store')).status, 500, 'an unreadable file was read');
      for (const [method, path] of [['PUT', '/api/store'], ['POST', '/api/store'], ['DELETE', '/api/store']]) {
        const r = await c.api(path, { method, body: method === 'DELETE' ? undefined : { 'conduit.x.v1': '1' } });
        assert.equal(r.json?.ok, false, `${method} went through: ${r.text}`);
        assert.match(r.json.error, /nothing is saved over it/);
      }
      chmodSync(f, 0o600);
      assert.match(readFileSync(f, 'utf8'), /precious/, 'the file was replaced');
      // readable again: saving works again
      assert.equal((await c.api('/api/store', { method: 'PUT', body: { 'conduit.x.v1': '1' } })).json?.ok, true);
    } finally {
      chmodSync(f, 0o600);
      await c.stop();
    }
  });

  it('a page without the session key gets nothing, and says why', async () => {
    const c = await startConduit();
    try {
      const ctx = await browser.newContext();
      const page = await ctx.newPage();
      await page.goto(c.base + '/');
      await page.getByText(/not being saved|not Conduit's own window/).first().waitFor({ timeout: 5000 });
      await ctx.close();
    } finally {
      await c.stop();
    }
  });
});

describe('Settings', () => {
  let c;
  let page;
  let panel;
  const target = tempPath('conduit-e2e-move');
  const withFiles = tempPath('conduit-e2e-has');
  before(async () => {
    c = await startConduit();
    page = await c.page(browser);
    await page.getByRole('button', { name: 'Settings', exact: true }).click();
    panel = page.locator('.settings');
    mkdirSync(withFiles, { recursive: true });
    writeFileSync(join(withFiles, 'conduit-todo.json'), '[]');
  });
  after(async () => c?.stop());

  it('shows the running ports and refuses a bad port or a relative folder before Save', async () => {
    await panel.getByText(`Running now on ${c.port} and ${c.receiverPort}`).waitFor();
    const save = page.getByRole('button', { name: 'Save', exact: true });
    for (const bad of ['80', '70000', 'abc']) {
      await page.locator('#set-port').fill(bad);
      await panel.getByText(/Port must be a whole number from 1024 to 65535/).waitFor();
      assert.equal(await save.isDisabled(), true, `Save is off for ${bad}`);
    }
    // the receiver's default follows a valid port only
    await page.locator('#set-port').fill('69998');
    assert.notEqual(await page.locator('#set-webhook-port').getAttribute('placeholder'), '69999');
    await page.locator('#set-port').fill('');
    await panel.getByRole('textbox', { name: 'Data folder' }).fill('relative/folder');
    await panel.getByText(/must be a full path/).waitFor();
    assert.equal(await save.isDisabled(), true);
    await panel.getByRole('textbox', { name: 'Data folder' }).fill('');
    // and the server still refuses one if sent anyway
    const r = await c.api('/api/settings', { method: 'PUT', body: { port: '80' } });
    assert.match(r.json.error, /from 1024 to 65535/);
    // a way back to the panels
    await panel.getByRole('button', { name: /Back to/ }).waitFor();
  });

  it('refuses a folder with Conduit’s files unless told to use them, and a folder others can write in', async () => {
    await page.locator('#set-port').fill('');
    await panel.getByRole('textbox', { name: 'Data folder' }).fill(withFiles);
    await page.getByRole('button', { name: 'Save', exact: true }).click();
    await panel.getByText(/already has Conduit's files .*Conduit does not overwrite them/).waitFor();
    await panel.getByRole('textbox', { name: 'Data folder' }).fill('/tmp');
    await page.getByRole('button', { name: 'Save', exact: true }).click();
    await panel.getByText(/other accounts on this machine can write/).waitFor();
  });

  it('records a move to a new folder for the next start, and notes the command line wins', async () => {
    await panel.getByRole('textbox', { name: 'Data folder' }).fill(target);
    await page.getByRole('button', { name: 'Save', exact: true }).click();
    await page.waitForTimeout(500);
    const saved = JSON.parse(readFileSync(join(c.dir, 'conduit-settings.json'), 'utf8'));
    assert.equal(saved.dataDir, target);
    assert.ok(saved.movingFrom, 'the move is recorded');
    assert.ok(existsSync(target), 'the folder was made');
    await panel.getByText(/This run was started with --port and --data/).waitFor();
    assert.deepEqual(page.errors, []);
  });
});

describe('A page that leaves', () => {
  it('saves the change it was left with, however much is saved already', async () => {
    const c = await startConduit();
    try {
      // more than a browser sends for a page that is gone
      await c.seed({ 'conduit.much.v1': 'x'.repeat(300_000), 'conduit.old.v1': '1' });
      const page = await c.page(browser);
      // the save of everything, cut off with the page
      await page.route(/\/api\/store/, (route) => (route.request().method() === 'PUT' ? route.abort() : route.continue()));
      await page.evaluate(() => {
        localStorage.setItem('conduit.new.v1', 'just now');
        localStorage.removeItem('conduit.old.v1');
      });
      await page.close({ runBeforeUnload: true });
      const saved = () => JSON.parse(readFileSync(join(c.dir, 'conduit-data.json'), 'utf8'));
      await until(async () => saved()['conduit.new.v1'] === 'just now', 5000, 'the last change is lost');
      assert.equal(saved()['conduit.old.v1'], undefined);
      assert.equal(saved()['conduit.much.v1'].length, 300_000);
    } finally {
      await c.stop();
    }
  });
});

describe('Backups of the AI panel', () => {
  const add = async (c, title) => (await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title } })).json.value;
  const copies = (c) => c.api('/api/ai-panel/backups').then((r) => r.json.value);
  const restore = (c, name) => c.api('/api/ai-panel/backups/restore', { method: 'POST', body: { name } });
  const dailyMade = (c) => until(async () => (await copies(c)).length > 0, 15000, 'no daily copy was made');

  it('puts one back from Settings once confirmed, open pages and all, and the state before it can come back', async () => {
    const c = await startConduit();
    try {
      await dailyMade(c);
      await add(c, 'written after the copy');
      const page = await c.page(browser, { tab: 'AI' });
      await page.getByRole('navigation', { name: 'AI panel' }).getByRole('button', { name: /^Tasks/ }).click();
      await page.getByText('written after the copy').first().waitFor();
      await page.keyboard.press('Meta+k');
      await page.keyboard.type('Restore a backup');
      await page.keyboard.press('Enter');
      const part = page.locator('#backups');
      await part.getByText('Daily copy').waitFor();
      await part.getByText('Saved connections, requests and environments are not in these copies').waitFor();
      await part.getByText(/^0 tasks · 0 notes/).waitFor();
      await part.getByRole('button', { name: /^Restore the copy/ }).click();
      const ask = page.getByRole('alertdialog');
      assert.match(await ask.textContent(), /Replaced.*tasks, notes.*Not touched:.*saved connections.*copied first/s);
      await shot(page, 'restore-confirm');
      await ask.getByRole('button', { name: 'Cancel' }).click();
      assert.equal((await copies(c)).length, 1, 'Cancel restored');
      await part.getByRole('button', { name: /^Restore the copy/ }).click();
      await ask.getByRole('button', { name: 'Restore', exact: true }).click();
      await part.getByText(/^Restored the AI panel/).waitFor({ timeout: 10000 });
      await part.getByText(/^1 task · 0 notes/).waitFor();
      // the AI page, open since before, shows it without a reload
      await page.getByRole('button', { name: /Back to/ }).click();
      await page.getByText('written after the copy').first().waitFor({ state: 'detached', timeout: 5000 });
      const kept = (await copies(c)).find((b) => b.why === 'restore');
      assert.equal((await restore(c, kept.name)).json.ok, true);
      await page.getByText('written after the copy').first().waitFor({ timeout: 5000 });
      assert.deepEqual(page.errors, []);
    } finally {
      await c.stop();
    }
  });

  it('leaves the old data or the new, whole, when Conduit is killed at any moment of it', async () => {
    const c = await startConduit();
    try {
      await dailyMade(c);
      const N = 60;
      const fill = async (letter) => {
        for (let i = 0; i < N; i++) {
          const r = await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: `${letter}${i}`, details: `${letter} `.repeat(8000) } });
          assert.equal(r.json.ok, true, r.text);
        }
      };
      const empty = (await copies(c))[0].name;
      const letters = async () => {
        const all = (await c.api('/api/ai-panel/backups')).json;
        assert.equal(all.ok, true, all.error);
        const tasks = (await c.api('/api/ai-panel/tasks')).json.value;
        return (Array.isArray(tasks) ? tasks : tasks.tasks).map((t) => t.title[0]);
      };
      // two whole states, A and B, each as a copy
      await fill('A');
      assert.equal((await restore(c, empty)).json.ok, true);
      const a = (await copies(c)).find((b) => b.why === 'restore').name;
      await fill('B');
      const began = Date.now();
      assert.equal((await restore(c, a)).json.ok, true);
      const took = Date.now() - began;
      const b = (await copies(c)).filter((x) => x.why === 'restore').map((x) => x.name).sort().at(-1);
      const bytes = [a, b].map((name) => [name, readFileSync(join(c.dir, 'backups', name))]);
      const ended = new Set();
      const rounds = 14;
      // on a busy machine a restore can take longer than the one timed: later and later, until one ends
      for (let i = 0; i < rounds || (ended.size < 2 && i < rounds * 4); i++) {
        const now = (await letters())[0];
        // both copies are there each round: only the newest few are kept
        for (const [name, data] of bytes) writeFileSync(join(c.dir, 'backups', name), data, { mode: 0o600 });
        const asked = restore(c, now === 'A' ? b : a).catch(() => null);
        await new Promise((r) => setTimeout(r, (took * 1.1 * i) / (rounds - 1)));
        process.kill(c.pid, 'SIGKILL');
        await c.restart();
        await asked;
        const after = await letters();
        assert.equal(after.length, N, `${after.length} tasks after a kill in round ${i}`);
        assert.equal(new Set(after).size, 1, `a mix of both after a kill in round ${i}`);
        ended.add(after[0] === now ? 'old' : 'new');
      }
      assert.deepEqual([...ended].sort(), ['new', 'old'], 'the kills did not fall on both sides of the swap');
      assert.deepEqual(readdirSync(c.dir).filter((f) => f.includes('restoring')), [], 'a cut-short copy of the data stayed');
    } finally {
      await c.stop();
    }
  });
});

describe('Reset data', () => {
  it('lives in Settings, asks for the word, stops what runs in the window, and leaves the store empty', async () => {
    const c = await startConduit();
    try {
      await c.seed({ 'conduit.commands.v1': [{ name: 'keep-me', command: 'echo hi', cwd: '', mode: 'once', timeoutSecs: '60', changes: false, description: '' }] });
      const page = await c.page(browser, { tab: 'Commands' });
      // a stream left running in the window: the reset ends it with the page
      const commands = page.getByRole('tabpanel', { name: 'Commands' });
      await commands.getByRole('button', { name: 'Stream lines' }).click();
      await commands.getByRole('textbox', { name: 'Command' }).fill('while true; do echo tick; sleep 0.2; done');
      await commands.getByRole('button', { name: 'Run', exact: true }).click();
      await commands.getByText('tick').first().waitFor({ timeout: 10000 });
      // not in the top bar any more; found with ⌘K
      assert.equal(await page.locator('.topbar').getByRole('button', { name: /Reset data/ }).count(), 0);
      await page.keyboard.press('Meta+k');
      await page.keyboard.type('Reset data');
      await page.keyboard.press('Enter');
      const zone = page.locator('#danger-zone');
      await zone.waitFor();
      const erase = zone.getByRole('button', { name: 'Erase all saved data' });
      assert.ok(await erase.isDisabled(), 'erases before the word is typed');
      await zone.getByLabel('Type reset to confirm').fill('reset');
      await Promise.all([page.waitForEvent('load'), erase.click()]);
      await page.waitForTimeout(800);
      const store = (await c.api('/api/store')).json;
      assert.ok(!JSON.stringify(store).includes('keep-me'), JSON.stringify(store).slice(0, 300));
      assert.deepEqual(page.errors, []);
    } finally {
      await c.stop();
    }
  });
});
