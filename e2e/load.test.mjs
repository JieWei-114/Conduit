// Load tests, of a service on this machine written here.
import assert from 'node:assert/strict';
import { after, before, describe, it } from 'node:test';
import { createServer } from 'node:http';
import { networkInterfaces } from 'node:os';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { launchBrowser, startConduit } from './lib/conduit.mjs';

let c, browser, page, panel, service, port, hits, delay, status, last;
const load = async (path = '', method = 'GET', body) => (await c.api('/api/load' + path, { method, body })).json;
const plan = (more = {}) => ({ name: 'x', requests: [{ method: 'GET', url: `http://127.0.0.1:${port}/a` }], users: 5, rate: 0, seconds: 1, ramp: 0, timeoutMs: 2000, stopErrors: 0, stopMs: 0, ...more });
const ended = async () => {
  for (let i = 0; i < 400; i++) {
    const v = (await load()).value;
    if (!v.running) return v.runs[0];
    await new Promise((r) => setTimeout(r, 50));
  }
  throw new Error('it did not end');
};
const run = async (more) => {
  hits = 0;
  const r = await load('', 'POST', plan(more));
  assert.deepEqual(r, { ok: true, value: { started: true } });
  return ended();
};

before(async () => {
  [hits, delay, status] = [0, 20, 200];
  service = createServer((req, res) => {
    hits++;
    let body = '';
    req.on('data', (d) => (body += d));
    req.on('end', () => {
      last = { method: req.method, url: req.url, headers: req.headers, body };
      setTimeout(() => (res.writeHead(status, { location: 'http://elsewhere.example/' }), res.end('ok')), delay);
    });
  });
  await new Promise((r) => service.listen(0, '0.0.0.0', r));
  port = service.address().port;
  c = await startConduit();
  browser = await launchBrowser();
  page = await c.page(browser, { tab: 'Load' });
  panel = page.getByRole('tabpanel', { name: 'Load' });
});
after(async () => {
  await browser?.close();
  await c?.stop();
  service?.closeAllConnections();
  service?.close();
});

describe('Load', () => {
  it('sends as many as asked at a time, and counts what the service saw', async () => {
    const r = await run({ users: 5, seconds: 2 });
    assert.equal(r.n, hits);
    assert.ok(r.p50 >= 19 && r.p50 < 40, `half within ${r.p50}`);
    // 5 at a time, 20 ms each: 250 a second, less what this machine adds
    assert.ok(r.perSecond > 150 && r.perSecond <= 255, `${r.perSecond} a second`);
    assert.deepEqual([r.bad, r.how, r.ended], [0, [['200', r.n]], 'Finished.']);
  });

  it('keeps to a rate, and counts the wait of a slow service in full', async () => {
    const r = await run({ users: 100, rate: 50, seconds: 2 });
    assert.ok(Math.abs(r.n - 100) <= 6, `${r.n} sent for 50 a second in 2 s`);
    delay = 400;
    const slow = await run({ users: 2, rate: 50, seconds: 1, timeoutMs: 5000 });
    delay = 20;
    assert.ok(slow.unsent > 30, `${slow.unsent} not sent, though every user was busy`);
  });

  it('stops by itself when the service fails, follows no redirect, and stops when told to', async () => {
    status = 500;
    const r = await run({ seconds: 30, stopErrors: 20 });
    assert.match(r.ended, /Stopped by itself: 100% failed/);
    assert.ok(r.each.length < 5);
    status = 200;
    // one that never answers, on fewer than twenty requests
    delay = 3000;
    const hung = await run({ users: 2, seconds: 20, timeoutMs: 250, stopErrors: 20 });
    delay = 20;
    assert.match(hung.ended, /Stopped by itself/);
    assert.ok(hung.each.length < 6, `${hung.each.length} s of a service that hangs`);
    status = 302;
    assert.deepEqual((await run()).how.map((h) => h[0]), ['302']);
    status = 200;
    assert.equal((await load('', 'POST', plan({ seconds: 60 }))).ok, true);
    assert.match((await load('', 'POST', plan())).error, /is running/);
    await load('/stop', 'POST');
    assert.equal((await ended()).ended, 'Stopped by you.');
    const n = hits;
    await new Promise((r) => setTimeout(r, 300));
    assert.ok(hits - n <= 5, 'it went on after the stop');
  });

  it('refuses more than its ceilings, and what is no place to test', async () => {
    for (const [more, why] of [
      [{ users: 501 }, /1 to 500/],
      [{ rate: 5001 }, /at most 5000/],
      [{ seconds: 601 }, /1 to 600/],
      [{ requests: [{ method: 'GET', url: 'http://169.254.169.254/latest' }] }, /not an address to test/],
      [{ requests: [{ method: 'GET', url: 'file:///etc/hosts' }] }, /not an address/],
      [{ requests: [{ method: 'GET', url: 'http://1.1.1.1/' }], users: 101 }, /1 to 100.*internet/],
    ])
      assert.match((await load('', 'POST', plan(more))).error, why);
    hits = 0;
    const own = Object.values(networkInterfaces()).flat().find((i) => i.family === 'IPv4' && !i.internal && /^(10|192\.168|172\.(1[6-9]|2\d|3[01]))\./.test(i.address))?.address;
    if (!own) return;
    // a private network's address waits for the user's word, and only that one is let through
    const there = plan({ requests: [{ method: 'GET', url: `http://${own}:${port}/` }] });
    assert.equal((await load('', 'POST', there)).value.need, 'mine');
    assert.equal(hits, 0);
    assert.equal((await load('/mine', 'POST', { host: '1.1.1.1:80', on: true })).ok, false, 'the internet is not taken at a word');
    assert.equal((await load('/mine', 'POST', { host: `${own}:${port}`, on: true })).ok, true);
    assert.deepEqual((await load('', 'POST', there)).value, { started: true });
    await ended();
  });

  it('runs a pasted curl command from the window, and keeps no credential of it', async () => {
    await panel.getByLabel('Requests').fill(`curl -X POST http://127.0.0.1:${port}/orders?a=1 -H 'Authorization: Bearer Zebra-Hunter-42' -d '{"n":1}'`);
    await panel.getByText('this text is not kept').waitFor();
    await panel.getByText('it is sent over and over').waitFor();
    await panel.getByLabel('Seconds', { exact: true }).fill('2');
    await panel.getByRole('button', { name: 'Start' }).click();
    await panel.getByText(/Running: \d of 2 s/).waitFor();
    await panel.getByText('Finished.').waitFor();
    assert.deepEqual([last.method, last.url, last.headers.authorization, last.body], ['POST', '/orders?a=1', 'Bearer Zebra-Hunter-42', '{"n":1}']);
    await page.waitForTimeout(600);
    for (const f of ['conduit-load.json', 'conduit-data.json']) assert.ok(!readFileSync(join(c.dir, f), 'utf8').includes('Zebra'), `${f} holds the credential`);
  });
});
