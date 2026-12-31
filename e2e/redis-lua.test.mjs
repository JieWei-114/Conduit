// Redis → Lua: a script's replies counted over many runs, its keys before and after, a run that
// may only read, and one given up on. Needs a throwaway Redis 7:
//   CONDUIT_E2E_REDIS     redis://127.0.0.1:6381

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { createServer } from 'node:net';
import { launchBrowser, service, shot, startConduit, unproven } from './lib/conduit.mjs';

const REDIS = service('REDIS');
/** A server of its own for the script that hangs one: nobody else is answered meanwhile. */
const OWN = spawnSync('redis-server', ['--version']).status === 0;
const T = `e2e:lua:${process.pid}`;

describe('Redis Lua', { skip: !REDIS && unproven('REDIS', 'Redis Lua scripts') }, () => {
  let c;
  let browser;
  const cmd = async (...args) => (await c.api('/api/redis/cmd', { method: 'POST', body: { url: REDIS, args } })).json;
  before(async () => {
    c = await startConduit();
    browser = await launchBrowser();
  });
  after(async () => {
    await cmd('DEL', `${T}:claim`, `${T}:ro`);
    await browser?.close();
    await c?.stop();
  });

  it('counts the replies of many runs, shows what changed, and keeps a read-only run from writing', async () => {
    const u = new URL(REDIS);
    await c.seed({ 'conduit.redis.conns.v3': [{ name: 'lua', host: u.hostname, port: u.port, password: '', db: '0' }], 'conduit.redis.last.v2': { host: u.hostname, port: u.port, password: '', db: '0' } });
    const page = await c.page(browser, { tab: 'Redis' });
    const redis = page.getByRole('tabpanel', { name: 'Redis', exact: true });
    await redis.getByRole('tab', { name: 'Lua' }).click();
    const lua = redis.getByRole('tabpanel', { name: 'Lua view' });
    await lua.getByRole('button', { name: 'Claim once' }).click();
    await lua.getByLabel('KEYS, one per line').fill(`${T}:claim`);
    await lua.getByLabel('Times').fill('50');
    const run = lua.locator('.btn-primary');
    await run.click();
    assert.match(await run.textContent(), /Click again to run it 50 times on 127\.0\.0\.1/);
    assert.equal((await cmd('EXISTS', `${T}:claim`)).reply, 0, 'nothing ran on the first click');
    await page.waitForTimeout(700);
    await run.click();
    await lua.getByText('50 runs ok').waitFor();
    // one caller claims it, everyone after it is refused
    assert.deepEqual(await lua.locator('.lua-replies tr').allTextContents(), ['49 ×0', '1 ×1']);
    assert.match(await lua.locator('.lua-keys tbody tr').textContent(), /not there.*player-1.*expires in.*created/);
    await shot(page, 'redis-lua');

    await lua.getByLabel('Script', { exact: true }).fill(`return redis.call('SET', '${T}:ro', '1')`);
    await lua.getByText(/Pass it in KEYS/).waitFor();
    await lua.getByLabel('Only read').check();
    await lua.getByLabel('Times').fill('1');
    await run.click();
    await lua.getByText('1 of 1 run failed').waitFor();
    assert.equal((await cmd('EXISTS', `${T}:ro`)).reply, 0);

    for (const width of [390, 1000, 1720]) {
      await page.setViewportSize({ width, height: 900 });
      const over = await lua.evaluate((el) => el.scrollWidth - el.clientWidth);
      assert.ok(over <= 1, `the tab is ${over}px too wide at ${width}`);
    }
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });

  it('offers to stop a script the server still runs', { skip: !OWN && unproven('redis-server', 'stopping a Lua script on the server') }, async (t) => {
    const port = await new Promise((ok) => {
      const s = createServer().listen(0, '127.0.0.1', () => {
        const { port: p } = s.address();
        s.close(() => ok(p));
      });
    });
    const server = spawn('redis-server', ['--port', String(port), '--bind', '127.0.0.1', '--save', '', '--appendonly', 'no', '--lua-time-limit', '300'], { stdio: 'ignore' });
    t.after(() => server.kill('SIGKILL'));
    const at = { host: '127.0.0.1', port: String(port), password: '', db: '3' };
    await c.seed({ 'conduit.redis.conns.v3': [], 'conduit.redis.last.v2': at, 'conduit.redis.lua.v1': {} });
    const page = await c.page(browser, { tab: 'Redis' });
    const redis = page.getByRole('tabpanel', { name: 'Redis', exact: true });
    await redis.getByRole('tab', { name: 'Lua' }).click();
    const lua = redis.getByRole('tabpanel', { name: 'Lua view' });
    await lua.getByLabel('Script', { exact: true }).fill('while true do end');
    await lua.getByLabel('KEYS, one per line').fill('');
    await lua.getByLabel('ARGV, one per line').fill('');
    await lua.getByLabel('Only read').check();
    await lua.locator('.btn-primary').click();
    await lua.getByRole('button', { name: 'Cancel' }).click();
    await lua.getByText('may still be running on the server').waitFor();
    await page.waitForTimeout(600); // Redis takes SCRIPT KILL once a script ran past its limit
    await lua.getByRole('button', { name: /^Stop it on 127\.0\.0\.1/ }).click();
    await lua.getByText('The script was stopped on the server.').waitFor();
    await lua.getByLabel('Script', { exact: true }).fill('return 7');
    await lua.locator('.btn-primary').click();
    await lua.getByText('1 run ok').waitFor();
    await page.context().close();
  });
});
