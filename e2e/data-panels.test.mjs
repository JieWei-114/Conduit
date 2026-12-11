// The Webhook, DB and Redis panels as the user works them: what a call gets back and how it is
// shown, a query's NULLs, quoted table names, columns and Cancel, a Redis string edited in place,
// a value the panel cannot show, Commands that block. Database and Redis parts run only when the
// environment names the service (see e2e/README.md); the webhook part needs nothing.
//
//   CONDUIT_E2E_POSTGRES  postgres://user:pw@127.0.0.1:5432/db
//   CONDUIT_E2E_MONGO     mongodb://127.0.0.1:27017/db?directConnection=true
//   CONDUIT_E2E_REDIS     redis://127.0.0.1:6379

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { launchBrowser, service, startConduit } from './lib/conduit.mjs';

const PG = service('POSTGRES');
const MONGO = service('MONGO');
const REDIS = service('REDIS');
const T = `e2e_panels_${process.pid}`;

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

const hook = (path, init = {}) => fetch(`http://127.0.0.1:${c.receiverPort}/api/webhook/in${path}`, init);
const until = async (fn, ms = 5000) => {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await fn()) return true;
    await new Promise((r) => setTimeout(r, 100));
  }
  return false;
};

describe('Webhook', () => {
  it('lists new calls live from the start, and answers with the saved response, its headers, delay and rules', async () => {
    const page = await c.page(browser, { tab: 'Webhook' });
    const panel = page.getByRole('tabpanel', { name: 'Webhook' });
    await panel.getByText('Live', { exact: true }).waitFor({ timeout: 5000 });
    await panel.getByRole('button', { name: 'Reload' }).waitFor();
    await hook('/first?token=tok-123&page=2', { method: 'POST', body: 'hello' });
    await panel.locator('.feed-item', { hasText: '/first' }).waitFor({ timeout: 5000 });
    // a credential in the query is masked in the row until asked for
    const row = panel.locator('.feed-item', { hasText: '/first' });
    assert.equal(await row.getByText('tok-123').count(), 0, 'the token shows unmasked');
    assert.match(await row.locator('.feed-top').textContent(), /\?token=•••&page=2/, 'the rest of the query stays readable');
    await row.getByRole('button', { name: 'Show secrets' }).click();
    await row.getByText(/tok-123/).first().waitFor();

    // the default response with a header and a delay, and a rule for POST /retry
    await panel.getByLabel('Status', { exact: true }).first().fill('202');
    await panel.getByLabel('Response headers').first().fill('access-control-allow-origin: *');
    await panel.getByLabel('Delay (ms)').first().fill('300');
    await panel.getByText('Changed, not saved: callers still get the saved response.').waitFor();
    await panel.getByRole('button', { name: 'Add rule' }).click();
    await panel.getByLabel('Path').fill('/retry');
    await panel.getByLabel('Response body').nth(1).fill('try later');
    await panel.getByRole('button', { name: 'Save response' }).click();
    await panel.getByText('Saved', { exact: true }).waitFor({ timeout: 5000 });
    assert.equal(await panel.getByText('Changed, not saved').count(), 0);

    const t0 = Date.now();
    const plain = await hook('/plain', { method: 'POST' });
    assert.ok(Date.now() - t0 >= 280, 'the delay was kept');
    assert.equal(plain.status, 202);
    assert.equal(plain.headers.get('access-control-allow-origin'), '*');
    const retry = await hook('/retry', { method: 'POST' });
    assert.equal(retry.status, 500);
    assert.equal(await retry.text(), 'try later');
    assert.equal((await hook('/retry')).status, 202, 'a GET is not the rule');
    await panel.locator('.feed-item', { hasText: 'rule POST /retry' }).first().waitFor({ timeout: 5000 });

    // Pause stops the list, not the capture; Resume brings in what came meanwhile
    await panel.getByRole('button', { name: 'Pause' }).click();
    await panel.getByText('Paused', { exact: true }).waitFor();
    await hook('/while-paused', { method: 'POST' });
    await page.waitForTimeout(300);
    assert.equal(await panel.locator('.feed-item', { hasText: '/while-paused' }).count(), 0);
    await panel.getByRole('button', { name: 'Resume' }).click();
    await panel.locator('.feed-item', { hasText: '/while-paused' }).waitFor({ timeout: 5000 });
    assert.deepEqual(page.errors, []);
    await page.context().close();

    // a content type that would break every answer is refused, by the panel's API and the assistant's
    const bad = await c.api('/api/webhook/config', { method: 'POST', body: { status: 200, contentType: 'text/plain\r\nx: 1' } });
    assert.equal(bad.status, 400, bad.text);
    const prep = await c.mcp('webhook_prepare', { content_type: 'text/plain\nx: 1' });
    assert.ok(prep.error && /not a valid header value/.test(prep.text), prep.text);

    // the saved response outlives a restart
    await c.restart();
    const after = await hook('/after-restart', { method: 'POST' });
    assert.equal(after.status, 202);
    assert.equal((await hook('/retry', { method: 'POST' })).status, 500);
  });

  it('carries the first part of a long body, the whole on request, and opens a call in HTTP', async () => {
    const big = JSON.stringify({ items: Array.from({ length: 2000 }, (_, i) => ({ i, name: `item-${i}` })), tail: 'deep-needle' });
    await hook('/big', { method: 'POST', headers: { 'content-type': 'application/json', 'x-api-key': 'k-secret' }, body: big });
    const list = (await c.api('/api/webhook/list')).json;
    const hit = list.captured.find((h) => h.path === '/big');
    assert.equal(hit.bodyPreview, true);
    assert.ok(hit.body.length <= 4096 && !hit.curl, 'the list carries a preview, no cURL');
    // the filter finds what only the whole body holds
    assert.ok((await c.api('/api/webhook/list?q=deep-needle')).json.captured.some((h) => h.path === '/big'));

    const page = await c.page(browser, { tab: 'Webhook' });
    const panel = page.getByRole('tabpanel', { name: 'Webhook' });
    const row = panel.locator('.feed-item', { hasText: '/big' });
    await row.waitFor({ timeout: 5000 });
    await panel.getByLabel('Filter hits').fill('deep-needle');
    await row.waitFor({ timeout: 5000 });
    await row.getByRole('button', { name: 'Show all' }).click();
    await row.getByText(/deep-needle/).waitFor();
    await row.getByRole('button', { name: /Copy/ }).click();
    await row.getByRole('menuitem', { name: 'As cURL' }).waitFor();
    await page.keyboard.press('Escape');
    await row.getByRole('button', { name: 'Send to HTTP' }).click();
    const http = page.getByRole('tabpanel', { name: 'HTTP' });
    await http.getByText('Opened in a new tab').waitFor({ timeout: 5000 });
    assert.match(await http.getByLabel('URL', { exact: true }).inputValue(), /localhost\/big$/);
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });

  it('reads the latest calls for the assistant, newest first, without waiting', async () => {
    await c.seed({ 'conduit.webhook.aiRead.v1': 'true' });
    await hook('/ai-one?n=1', { method: 'POST', body: 'one' });
    await hook('/ai-two?n=2', { method: 'POST', body: 'two' });
    const r = await c.mcp('webhook_read', { count: 2, contains: '/ai-' });
    assert.equal(r.error, false, r.text);
    assert.deepEqual(r.json.calls.map((h) => h.path), ['/ai-two', '/ai-one']);
    // with look-back, the wait gives the latest such call, as its description says
    const w = await c.mcp('watch', { source: 'webhook', contains: '/ai-', look_back_seconds: 60, timeout_seconds: 1 });
    assert.equal(w.json.message.path, '/ai-two', w.text);
  });
});

describe('DB on PostgreSQL', { skip: !PG && 'set CONDUIT_E2E_POSTGRES to run it' }, () => {
  const sql = (query) => c.api('/api/db/query', { method: 'POST', body: { driver: 'postgres', url: PG, query } });
  before(async () => {
    await sql(`create table "${T}_Mixed" (id int primary key, name text, note text default 'n/a')`);
    await sql(`insert into "${T}_Mixed" values (1, null, ''), (2, 'b', 'x')`);
  });
  after(async () => sql(`drop table if exists "${T}_Mixed"`));

  it('shows NULL apart from an empty string, quotes a clicked table, and lists its columns', async () => {
    await c.seed({ 'conduit.db.conns.v1': [{ name: 'pgp', driver: 'postgres', url: PG }] });
    const page = await c.page(browser, { tab: 'DB' });
    const db = page.getByRole('tabpanel', { name: 'DB' });
    await db.getByLabel('Saved connections').selectOption('pgp');
    await db.getByRole('button', { name: 'List tables' }).click();
    const tableRow = db.locator('.table-item', { hasText: `${T}_Mixed` });
    await tableRow.waitFor({ timeout: 10000 });
    await tableRow.getByRole('button', { name: `${T}_Mixed` }).click();
    await db.locator('td.cell-null', { hasText: 'NULL' }).first().waitFor({ timeout: 10000 });
    assert.match(await db.locator('textarea[aria-label="Query"]:visible').inputValue(), new RegExp(`"${T}_Mixed"`));
    await tableRow.getByRole('button', { name: 'Columns' }).click();
    await tableRow.locator('.col-list').getByText('PRIMARY KEY').waitFor({ timeout: 10000 });
    await tableRow.locator('.col-list').getByText(/default 'n\/a'/).waitFor();

    // a query with no rows keeps its columns
    await db.locator('textarea[aria-label="Query"]:visible').fill(`select id, name from "${T}_Mixed" where false`);
    await db.locator('button:visible', { hasText: /^Run$/ }).click();
    await db.getByText('No rows matched: loosen the WHERE clause.').waitFor({ timeout: 10000 });
    assert.equal(await db.locator('table.data-table th').count(), 2);

    // deleting a saved connection asks twice
    await db.getByRole('button', { name: 'Delete', exact: true }).click();
    // a second click this soon would be a double-click: it confirms only after a moment
    await page.waitForTimeout(700);
    await db.getByRole('button', { name: 'Click again to delete' }).click();
    await db.getByText('Deleted "pgp"').waitFor();
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });

  it('runs a script of several statements, and Cancel stops a query on the server', async () => {
    const script = await sql('create temp table t1 (a int); insert into t1 values (1), (2); select count(*) as n from t1');
    assert.equal(script.json.ok, true, script.text);
    assert.equal(script.json.rows[0].n, '2');
    assert.match(script.json.note, /last one's result/);

    const id = `cancel-${process.pid}`;
    const running = c.api('/api/db/query', { method: 'POST', body: { driver: 'postgres', url: PG, query: 'select pg_sleep(30)', id } });
    await new Promise((r) => setTimeout(r, 800));
    const t0 = Date.now();
    assert.equal((await c.api('/api/db/cancel', { method: 'POST', body: { id } })).json.cancelled, true);
    const r = (await running).json;
    assert.equal(r.cancelled, true, JSON.stringify(r));
    assert.ok(Date.now() - t0 < 3000, 'answered at once');
    // the server stopped it too
    assert.ok(
      await until(async () => Number((await sql("select count(*) as n from pg_stat_activity where query = 'select pg_sleep(30)' and state = 'active'")).json.rows[0].n) === 0),
      'pg_sleep still runs on the server',
    );
  });

  it('tells the assistant nothing of a query the user ran in place of its own', async () => {
    await c.seed({ 'conduit.db.conns.v1': [{ name: 'pga', driver: 'postgres', url: PG, aiRead: true }] });
    const page = await c.page(browser, { tab: 'DB' });
    const db = page.getByRole('tabpanel', { name: 'DB' });
    const prep = await c.mcp('db_prepare', { connection: 'pga', query: 'select 1 as mine', note: 'mine' });
    assert.ok(prep.json?.id, prep.text);
    await db.getByText('Prepared by the AI assistant: mine').waitFor({ timeout: 5000 });
    await db.locator('textarea[aria-label="Query"]:visible').fill(`select * from "${T}_Mixed"`);
    await db.locator('button:visible', { hasText: /^Run$/ }).click();
    const r = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 10 });
    assert.equal(r.json.opened, false, r.text);
    assert.doesNotMatch(r.text, /"b"|rowCount/);
    await page.context().close();
  });
});

describe('DB on MongoDB', { skip: !MONGO && 'set CONDUIT_E2E_MONGO to run it' }, () => {
  const q = (query) => c.api('/api/db/query', { method: 'POST', body: { driver: 'mongodb', url: MONGO, query: JSON.stringify(query) } });
  after(async () => {
    await q({ command: { drop: T } });
    await q({ command: { drop: `${T}_out` } });
  });

  it('runs a pipeline ending in $out, and a find with projection and skip', async () => {
    await q({ command: { insert: T, documents: [{ _id: 1, a: 'x', b: 1 }, { _id: 2, a: 'y', b: 2 }, { _id: 3, a: 'z', b: 3 }] } });
    const out = await q({ collection: T, pipeline: [{ $match: {} }, { $out: `${T}_out` }] });
    assert.equal(out.json.ok, true, out.text);
    assert.equal((await q({ command: { count: `${T}_out` } })).json.rows[0].n, 3);
    const find = await q({ collection: T, filter: {}, sort: { _id: 1 }, skip: 1, projection: { a: 1 } });
    assert.deepEqual(find.json.rows, [{ _id: 2, a: 'y' }, { _id: 3, a: 'z' }], find.text);
    const cols = await c.api('/api/db/columns', { method: 'POST', body: { driver: 'mongodb', url: MONGO, table: T } });
    assert.deepEqual(cols.json.columns.map((x) => x.name), ['_id', 'a', 'b'], cols.text);
  });
});

describe('Redis', { skip: !REDIS && 'set CONDUIT_E2E_REDIS to run it' }, () => {
  const cmd = (args) => c.api('/api/redis/cmd', { method: 'POST', body: { url: REDIS, args } });
  const key = `${T}:session`;
  after(async () => {
    await cmd(['DEL', key, `${T}:big`, `${T}:q`]);
  });

  /** The Redis panel on the sandbox server. */
  const open = async () => {
    const page = await c.page(browser, { tab: 'Redis' });
    const r = page.getByRole('tabpanel', { name: 'Redis' });
    await r.getByLabel('Host').fill(REDIS);
    return { page, r };
  };

  it('edits a string in place and keeps its TTL', async () => {
    await cmd(['SET', key, '{"user":1}', 'EX', '600']);
    const { page, r } = await open();
    await r.getByLabel('Key or prefix').fill(key);
    await r.getByRole('button', { name: 'Scan' }).click();
    await r.getByRole('button', { name: 'Edit value' }).click();
    assert.equal(await r.getByLabel('Value', { exact: true }).inputValue(), '{"user":1}', 'the editor starts from the value');
    await r.getByLabel('Value', { exact: true }).fill('{"user":2}');
    await r.getByRole('button', { name: 'Save (SET)' }).click();
    await r.getByText('Saved; the key keeps its TTL').waitFor({ timeout: 5000 });
    const ttl = (await cmd(['TTL', key])).json.reply;
    assert.ok(ttl > 500, `TTL ${ttl}`);
    assert.equal((await cmd(['GET', key])).json.reply, '{"user":2}');
    await page.context().close();
  });

  it('shows a type it cannot read as such, and a panel that breaks does not take the window with it', async () => {
    const { page, r } = await open();
    // a RedisJSON key, as a server with the module answers it
    await page.route('**/api/redis/get', (route) =>
      route.fulfill({ json: { ok: true, view: { key: 'doc:1', type: 'ReJSON-RL', ttl: -1, value: null, total: 0, nextCursor: null, binary: false } } }),
    );
    await r.getByLabel('Key or prefix').fill('doc:1');
    await r.getByRole('button', { name: 'Scan' }).click();
    await r.getByText('This panel does not show ReJSON-RL values').waitFor({ timeout: 5000 });
    await r.getByText('JSON.GET doc:1').waitFor();
    // a value the view cannot draw at all: the panel says so, the rest of the window stays
    await page.unroute('**/api/redis/get');
    await page.route('**/api/redis/get', (route) =>
      route.fulfill({ json: { ok: true, view: { key: 'h', type: 'hash', ttl: -1, value: [1, 2], total: 2, nextCursor: null } } }),
    );
    await r.getByLabel('Key or prefix').fill('h');
    await r.getByRole('button', { name: 'Scan' }).click();
    await r.getByText('The Redis panel hit a problem').waitFor({ timeout: 5000 });
    await page.getByRole('tab', { name: 'HTTP', exact: true }).click();
    await page.getByRole('tabpanel', { name: 'HTTP' }).getByRole('button', { name: 'Send', exact: true }).waitFor();
    await page.getByRole('tab', { name: 'Redis', exact: true }).click();
    await page.unroute('**/api/redis/get');
    await r.getByRole('button', { name: 'Try again' }).click();
    await r.getByLabel('Key or prefix').waitFor();
    await page.context().close();
  });

  it('stops a command that blocks, refuses SUBSCRIBE, and cuts a huge reply', async () => {
    const { page, r } = await open();
    await r.getByRole('tab', { name: 'Commands' }).click();
    await r.getByLabel('Commands', { exact: true }).fill(`BLPOP ${T}:q 0\nPING`);
    await r.getByRole('button', { name: 'Run', exact: true }).click();
    await page.waitForTimeout(700);
    await r.getByRole('button', { name: /^Run BLPOP/ }).click();
    await page.waitForTimeout(500);
    await r.getByRole('button', { name: 'Cancel' }).click();
    await r.getByText(/Cancelled: 0 of 2 commands ran/).waitFor({ timeout: 5000 });
    await r.getByText('not run: the batch was cancelled').waitFor();

    const batch = await c.api('/api/redis/cmd-batch', { method: 'POST', body: { url: REDIS, argvs: [['SUBSCRIBE', 'x'], ['PING']] } });
    assert.match(batch.json.results[0].error, /Pub \/ Sub/);
    assert.equal(batch.json.results[1].reply, 'PONG');

    await cmd(['SET', `${T}:big`, 'x'.repeat(1_500_000)]);
    const big = await cmd(['GET', `${T}:big`]);
    assert.ok(big.json.cut > 1_400_000 && big.json.reply.length === 1024 * 1024, 'the reply is cut at 1 MB');
    // a failed batch keeps a password out of the history
    const failed = await c.api('/api/redis/cmd-batch', { method: 'POST', body: { url: 'redis://127.0.0.1:1', argvs: [['AUTH', 'hunter2']] } });
    assert.deepEqual(failed.json.argvs, [['AUTH', '•••']]);
    await page.context().close();
  });

  it('subscribes without the URL in the stream address, and the assistant cannot read past the bounds', async () => {
    const { page, r } = await open();
    await r.getByRole('tab', { name: 'Pub / Sub' }).click();
    const streams = [];
    page.on('request', (q) => q.url().includes('/api/redis/subscribe') && q.method() === 'GET' && streams.push(q.url()));
    await r.getByLabel('Channels to subscribe to').fill(`${T}-ch`);
    await r.getByRole('button', { name: 'Connect' }).click();
    await r.getByText(`Listening on ${T}-ch`).waitFor({ timeout: 5000 });
    await cmd(['PUBLISH', `${T}-ch`, 'hello-sub']);
    await r.getByText('hello-sub').waitFor({ timeout: 5000 });
    assert.ok(streams.length && streams.every((u) => !u.includes('redis%3A') && /token=/.test(u)), streams.join(' '));
    await page.context().close();

    await c.seed({ 'conduit.redis.conns.v3': [{ name: 'rr', host: '', port: '', password: '', db: '', url: REDIS, aiRead: true }] });
    const range = await c.mcp('redis_read', { connection: 'rr', command: ['GETRANGE', `${T}:big`, '0', '-1'] });
    assert.ok(range.error && /more than 1048576/.test(range.text), range.text);
    const mget = await c.mcp('redis_read', { connection: 'rr', command: ['MGET', `${T}:big`, key] });
    assert.ok(mget.error && /more than 1048576/.test(mget.text), mget.text);
    const enc = await c.mcp('redis_read', { connection: 'rr', command: ['OBJECT', 'ENCODING', key] });
    assert.equal(enc.error, false, enc.text);
  });
});
