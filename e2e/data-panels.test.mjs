// The Webhook, DB and Redis panels as the user works them: what a call gets back and how it is
// shown, a query's NULLs, quoted table names, columns and Cancel, a Redis string edited in place,
// a value the panel cannot show, Commands that block. Database and Redis parts run only when the
// environment names the service (see e2e/README.md); the webhook part needs nothing.
//
//   CONDUIT_E2E_POSTGRES  postgres://user:pw@127.0.0.1:5432/db
//   CONDUIT_E2E_MYSQL     mysql://root:pw@127.0.0.1:3306/db
//   CONDUIT_E2E_CLICKHOUSE http://default@127.0.0.1:8123/default
//   CONDUIT_E2E_MONGO     mongodb://127.0.0.1:27017/db?directConnection=true
//   CONDUIT_E2E_REDIS     redis://127.0.0.1:6379

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { launchBrowser, service, shot, startConduit, until } from './lib/conduit.mjs';

const PG = service('POSTGRES');
const MY = service('MYSQL');
const CH = service('CLICKHOUSE');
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
    // credentials under names only the window's list knows (`key`, `x-webhook-key`)
    await hook('/big?key=qk-secret', { method: 'POST', headers: { 'content-type': 'application/json', 'x-api-key': 'k-secret', 'x-webhook-key': 'wk-secret' }, body: big });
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
    // the receiver's own address, never the Host the caller named (127.0.0.1 here), marked as the
    // placeholder to change; the path and query as they arrived
    const url = await http.getByLabel('URL', { exact: true }).inputValue();
    assert.equal(url, `http://localhost:${c.receiverPort}/big`);
    await http.getByText(/is where the webhook call arrived/).waitFor();
    // a credential header goes on with its value, never the mask
    const headers = await http.getByLabel('Headers', { exact: true }).inputValue();
    assert.match(headers, /x-api-key: k-secret/);
    assert.match(headers, /x-webhook-key: wk-secret/);
    assert.ok(!headers.includes('•••'), headers);
    // sent (back to the receiver) and kept in History and the draft: none of its credentials is
    // written to the data file, each moved to the keychain
    await http.getByRole('button', { name: 'Send', exact: true }).click();
    await http.locator('.status').first().waitFor({ timeout: 10000 });
    await page.waitForTimeout(1500);
    const { readFileSync } = await import('node:fs');
    const { join } = await import('node:path');
    const file = readFileSync(join(c.dir, 'conduit-data.json'), 'utf8');
    assert.ok(file.includes('/big'), 'the tab and History are saved');
    for (const s of ['k-secret', 'wk-secret', 'qk-secret']) assert.ok(!file.includes(s), `${s} is in the data file`);
    // reloaded, the tab still says its address is the receiver's
    await page.reload();
    await page.getByRole('tab', { name: 'HTTP', exact: true }).click();
    await page.getByRole('tabpanel', { name: 'HTTP' }).getByText(/is where the webhook call arrived/).waitFor({ timeout: 5000 });
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });

  it('shows an escaped separator in a path as escaped, and sends the path on exactly as it came', async () => {
    await hook('/odd%3Fq/a%2Fb/%E8%AE%A2', { method: 'POST', body: 'x' });
    const page = await c.page(browser, { tab: 'Webhook' });
    const panel = page.getByRole('tabpanel', { name: 'Webhook' });
    // `%3F` and `%2F` stay escaped (never read as a query or a separator); the text is decoded
    const row = panel.locator('.feed-item', { hasText: '/odd%3Fq/a%2Fb/订' });
    await row.waitFor({ timeout: 5000 });
    await row.getByRole('button', { name: 'Send to HTTP' }).click();
    const http = page.getByRole('tabpanel', { name: 'HTTP' });
    await http.getByText('Opened in a new tab').waitFor({ timeout: 5000 });
    assert.equal(await http.getByLabel('URL', { exact: true }).inputValue(), `http://localhost:${c.receiverPort}/odd%3Fq/a%2Fb/%E8%AE%A2`);
    assert.equal(await http.getByRole('textbox', { name: 'key 1' }).inputValue(), '', 'no part of the path became a query');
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

  it('captures at the URL as shown, decodes a gzip body and a Chinese path, and keeps a long query to its card', async () => {
    const page = await c.page(browser, { tab: 'Webhook' });
    const panel = page.getByRole('tabpanel', { name: 'Webhook' });
    // the exact capture URL the panel shows (ending in /) answers and is captured
    const shown = await panel.getByLabel('Capture URL').inputValue();
    assert.equal(shown, `http://localhost:${c.receiverPort}/api/webhook/in/`);
    const res = await fetch(shown.replace('localhost', '127.0.0.1') + '?tag=as-shown', { method: 'POST', body: 'x' });
    // answered by the saved response (an earlier test saved 202), not a 404
    assert.equal(res.status, 202);
    const { gzipSync } = await import('node:zlib');
    await hook('/%E8%AE%A2%E5%8D%95?tag=zh', { method: 'POST', headers: { 'content-encoding': 'gzip' }, body: gzipSync('{"gz":"decoded-here"}') });
    await hook(`/long?token=${'t'.repeat(5000)}`, { method: 'GET' });
    const list = (await c.api('/api/webhook/list')).json.captured;
    assert.ok(list.some((h) => h.path === '/' && h.rawQuery === 'tag=as-shown'));
    const zh = panel.locator('.feed-item', { hasText: '/订单' });
    await zh.getByText('decoded-here').waitFor({ timeout: 5000 });
    await zh.getByText(/gzip-compressed: shown decoded/).waitFor();
    // a 5000-character value does not stretch the card over several screens
    const long = panel.locator('.feed-item', { hasText: '/long' });
    await long.waitFor();
    const height = await long.evaluate((el) => el.getBoundingClientRect().height);
    assert.ok(height < 400, `the card is ${height}px tall`);
    await long.getByRole('button', { name: 'Show long values' }).waitFor();
    assert.deepEqual(page.errors, []);
    await page.context().close();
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
    // what it wrote is said, not "0 rows · Nothing matched"
    assert.equal(out.json.affected, 3, out.text);
    assert.match(out.json.wrote, new RegExp(`^\\$out wrote about 3 documents to ${T}_out`));
    const merged = await q({ collection: T, pipeline: [{ $match: { _id: 1 } }, { $merge: { into: `${T}_out` } }] });
    assert.equal(merged.json.affected, null, merged.text);
    assert.match(merged.json.wrote, /which now holds about 3 documents/);
    assert.equal((await q({ command: { count: `${T}_out` } })).json.rows[0].n, 3);
    const find = await q({ collection: T, filter: {}, sort: { _id: 1 }, skip: 1, projection: { a: 1 } });
    assert.deepEqual(find.json.rows, [{ _id: 2, a: 'y' }, { _id: 3, a: 'z' }], find.text);
    const cols = await c.api('/api/db/columns', { method: 'POST', body: { driver: 'mongodb', url: MONGO, table: T } });
    assert.deepEqual(cols.json.columns.map((x) => x.name), ['_id', 'a', 'b'], cols.text);
  });

  it('stores a whole number as an int when it fits, else a long, honours extended JSON, and an edited document keeps its types', async () => {
    const C = `${T}_types`;
    const oid = '65a1b2c3d4e5f60718293a4b';
    const typeOf = async (field) => {
      const r = await q({ collection: C, pipeline: [{ $match: { _id: { $oid: oid } } }, { $project: { _id: 0, t: { $type: `$${field}` } } }] });
      assert.equal(r.json.ok, true, r.text);
      return r.json.rows[0].t;
    };
    try {
      const ins = await q({ command: { insert: C, documents: [{ _id: { $oid: oid }, small: 5, over: 2147483648, under: -2147483649, long: { $numberLong: '5' }, at: { $date: '2024-01-02T03:04:05Z' }, d: { $numberDouble: '5' }, name: 'a' }] } });
      assert.equal(ins.json.ok, true, ins.text);
      const types = {};
      for (const f of ['_id', 'small', 'over', 'under', 'long', 'at', 'd']) types[f] = await typeOf(f);
      assert.deepEqual(types, { _id: 'objectId', small: 'int', over: 'long', under: 'long', long: 'long', at: 'date', d: 'double' });
      // read back by its ObjectId: each number shown so its type survives an edit
      const read = await q({ collection: C, filter: { _id: { $oid: oid } } });
      assert.equal(read.json.rows.length, 1, read.text);
      const doc = read.json.rows[0];
      assert.deepEqual([doc._id, doc.small, doc.long, doc.d, doc.at], [{ $oid: oid }, 5, { $numberLong: '5' }, { $numberDouble: '5.0' }, { $date: '2024-01-02T03:04:05Z' }]);
      // edited as shown (a field changed) and written back whole: the long stays a long, the double a double
      const upd = await q({ command: { update: C, updates: [{ q: { _id: doc._id }, u: { ...doc, name: 'b' } }] } });
      assert.equal(upd.json.ok, true, upd.text);
      assert.deepEqual([await typeOf('long'), await typeOf('d'), await typeOf('small'), await typeOf('at')], ['long', 'double', 'int', 'date']);
      assert.equal((await q({ collection: C, filter: { _id: { $oid: oid } } })).json.rows[0].name, 'b');
    } finally {
      await q({ command: { drop: C } });
    }
  });
});

describe('DB without a server', () => {
  it('offers the example of the driver picked, and keeps what is typed into a masked URL', async () => {
    await c.seed({ 'conduit.db.tabs.v1': { tabs: [{ id: 1, form: { driver: 'postgres', url: '', query: '' } }], activeId: 1 }, 'conduit.db.conns.v1': [] });
    const page = await c.page(browser, { tab: 'DB' });
    const db = page.getByRole('tabpanel', { name: 'DB' });
    await db.getByLabel('Driver').selectOption('mongodb');
    await db.getByText('For a local MongoDB try').waitFor();
    await db.getByRole('button', { name: 'Fill in this example' }).click();
    assert.equal(await db.getByLabel('Driver').inputValue(), 'mongodb');
    assert.match(await db.locator('textarea[aria-label="Query"]:visible').inputValue(), /buildInfo/);

    // revealing a masked URL selects it all, unless a key came first: the select-all would
    // otherwise land on what the user already typed
    await db.getByLabel('Connection URL').fill('mongodb://u:secret@127.0.0.1:1/test');
    await db.locator('textarea[aria-label="Query"]:visible').click();
    const url = db.getByLabel('Connection URL');
    assert.match(await url.inputValue(), /••••/);
    const sel = await url.evaluate(async (el) => {
      el.focus();
      el.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
      await new Promise((r) => setTimeout(r, 100));
      return [el.selectionStart, el.selectionEnd, el.value.length];
    });
    assert.ok(!(sel[0] === 0 && sel[1] === sel[2]), `still selected all: ${sel}`);
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });
});

describe('DB on MySQL', { skip: !MY && 'set CONDUIT_E2E_MYSQL to run it' }, () => {
  const sql = (query) => c.api('/api/db/query', { method: 'POST', body: { driver: 'mysql', url: MY, query } });
  after(async () => {
    await sql(`drop procedure if exists ${T}_rows`);
    await sql(`drop table if exists ${T}_tx`);
    await sql(`drop table if exists ${T}_my`);
  });

  // a CALL once showed "0 rows affected · Ran 2 statements" and lost its procedure's rows
  it("shows a procedure's rows for a CALL, and a failed script's transaction as rolled back", async () => {
    assert.equal((await sql(`create procedure ${T}_rows() begin select 'from the procedure' as s; end`)).json.ok, true);
    const called = await sql(`call ${T}_rows()`);
    assert.deepEqual([called.json.rows, called.json.note ?? null], [[{ s: 'from the procedure' }], null], called.text);
    const then = await sql(`call ${T}_rows(); select 2 as n`);
    assert.deepEqual(then.json.rows, [{ n: 2 }], then.text);
    assert.match(then.json.note, /^Ran 2 statements; this is the last one's result/);

    // the hint once said the INSERT "stays written", but the closed connection rolled it back
    await sql(`create table ${T}_tx (n int)`);
    const failed = await sql(`begin; insert into ${T}_tx values (1); selec 1`);
    assert.equal(failed.json.ok, false, failed.text);
    const hints = failed.json.detail.hints;
    assert.ok(hints.some((h) => /rolled back the script's open transaction/.test(h)), failed.text);
    assert.ok(!hints.some((h) => /each committed as it ran/.test(h)), failed.text);
    await new Promise((r) => setTimeout(r, 300));
    assert.deepEqual((await sql(`select count(*) as c from ${T}_tx`)).json.rows, [{ c: 0 }]);
  });

  it('shows the last statement of a script, says how many ran, and how sure it is that a query writes', async () => {
    await c.seed({ 'conduit.db.conns.v1': [{ name: 'myp', driver: 'mysql', url: MY }], 'conduit.db.tabs.v1': { tabs: [{ id: 1, form: { driver: 'mysql', url: MY, query: '' } }], activeId: 1 } });
    const page = await c.page(browser, { tab: 'DB' });
    const db = page.getByRole('tabpanel', { name: 'DB' });
    const query = db.locator('textarea[aria-label="Query"]:visible');
    await query.fill(`create table ${T}_my (n int); insert into ${T}_my values (1), (2); select count(*) as c from ${T}_my`);
    await db.getByText('This changes data (3 statements): Run asks once more.').waitFor();
    await db.locator('button:visible', { hasText: /^Run$/ }).click();
    await page.waitForTimeout(700);
    await db.getByRole('button', { name: /^Click again to run 3 statements on 127\.0\.0\.1:\d+\// }).click();
    await db.getByText(/^Ran 3 statements; this is the last one's result/).waitFor({ timeout: 10000 });
    assert.equal(await db.locator('table.data-table td').first().textContent(), '2');

    // a typo is not called a change, only something it could not tell is a read
    await query.fill('SELEC 1');
    await db.getByText('Could not tell that this only reads ("SELEC"): Run asks once more.').waitFor();

    // the timeout takes 1 to 1800 seconds, and is kept on the server too
    const timeout = db.getByLabel('Timeout');
    await timeout.fill('0');
    await db.getByText('Timeout is 1 to 1800 seconds (half an hour).').waitFor();
    assert.equal(await db.locator('button:visible', { hasText: /^Run$/ }).isDisabled(), true);
    await timeout.fill('1');
    await query.fill('select sleep(5) as s');
    await db.locator('button:visible', { hasText: /^Run$/ }).click();
    await page.waitForTimeout(700);
    await db.getByRole('button', { name: /^Click again to run/ }).click();
    await db.getByText(/Stopped after 1 s/).first().waitFor({ timeout: 10000 });
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });

  it('scrolls a wide result sideways on a phone, exports CSV Excel reads as UTF-8, and says what a reload did not keep', async () => {
    await c.seed({ 'conduit.db.conns.v1': [{ name: 'myp', driver: 'mysql', url: MY }], 'conduit.db.tabs.v1': { tabs: [{ id: 1, form: { driver: 'mysql', url: MY, query: '' } }], activeId: 1 } });
    const page = await c.page(browser, { tab: 'DB', width: 375, height: 740 });
    const db = page.getByRole('tabpanel', { name: 'DB' });
    const cols = Array.from({ length: 8 }, (_, i) => `concat('张三 ', repeat('x', 40)) as wide_column_${i}`).join(', ');
    await db.locator('textarea[aria-label="Query"]:visible').fill(`select ${cols}`);
    await db.locator('button:visible', { hasText: /^Run$/ }).click();
    const table = db.locator('table.data-table');
    await table.waitFor({ timeout: 10000 });
    const m = await table.evaluate((t) => ({
      cell: t.querySelector('tbody td').getBoundingClientRect().height,
      wide: t.parentElement.scrollWidth > t.parentElement.clientWidth,
      page: document.documentElement.scrollWidth,
    }));
    assert.ok(m.cell < 40, `a value broke over lines: ${m.cell}px`);
    assert.ok(m.wide, 'the result does not scroll sideways');
    assert.ok(m.page <= 375, `the page scrolls sideways: ${m.page}`);

    const [download] = await Promise.all([page.waitForEvent('download'), db.getByRole('button', { name: 'Export CSV' }).click()]);
    const bytes = await readFile(await download.path());
    assert.deepEqual([...bytes.subarray(0, 3)], [0xef, 0xbb, 0xbf], 'no UTF-8 byte order mark');
    assert.match(bytes.toString('utf8'), /张三/);

    await page.waitForTimeout(1500);
    await page.reload();
    await db.getByText(/The last Run here \(.*\): 1 row\. Rows are not kept after Conduit restarts/).waitFor({ timeout: 10000 });
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });
});

describe('DB on ClickHouse', { skip: !CH && 'set CONDUIT_E2E_CLICKHOUSE to run it' }, () => {
  const sql = (query) => c.api('/api/db/query', { method: 'POST', body: { driver: 'clickhouse', url: CH, query } });
  after(async () => sql(`drop table if exists ${T}_ch`));

  it('tells a CREATE and an INSERT by what they wrote, not as a SELECT that matched nothing', async () => {
    const created = await sql(`create table ${T}_ch (n UInt32) engine = Memory`);
    assert.equal(created.json.affected, 0, created.text);
    const inserted = await sql(`insert into ${T}_ch values (1), (2), (3)`);
    assert.equal(inserted.json.affected, 3, inserted.text);
    const empty = await sql(`select n from ${T}_ch where n > 9`);
    assert.deepEqual([empty.json.affected, empty.json.columns], [null, ['n']], empty.text);
  });
});

describe('Redis', { skip: !REDIS && 'set CONDUIT_E2E_REDIS to run it' }, () => {
  const cmd = (args) => c.api('/api/redis/cmd', { method: 'POST', body: { url: REDIS, args } });
  const key = `${T}:session`;
  after(async () => {
    await cmd(['DEL', key, `${T}:big`, `${T}:q`, `${T}:s`, `${T}:n:1`, `${T}:n:2`, `${T}:n:10`, `${T}:n:100`]);
  });

  /** The Redis panel on the sandbox server; `watch(page)` listens from its first request on. */
  const open = async (watch) => {
    const page = await c.page(browser, { tab: 'Redis', watch });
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
    await r.getByRole('button', { name: /^Click again to run BLPOP on / }).click();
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
    // the stream rides the window's WebSocket: what it opens is a channel's path, sent as a frame
    const streams = [];
    const { page, r } = await open((p) =>
      p.on('websocket', (ws) =>
        ws.on('framesent', (f) => {
          try {
            const m = JSON.parse(f.payload);
            if (m.op === 'open' && m.path.startsWith('/api/redis/subscribe')) streams.push(m.path + JSON.stringify(m.headers ?? {}) + (m.body ?? ''));
          } catch {
            /* a binary frame */
          }
        }),
      ),
    );
    await r.getByRole('tab', { name: 'Pub / Sub' }).click();
    await r.getByLabel('Channels to subscribe to').fill(`${T}-ch`);
    await r.getByRole('button', { name: 'Connect' }).click();
    await r.getByText(`Listening on ${T}-ch`).waitFor({ timeout: 5000 });
    await cmd(['PUBLISH', `${T}-ch`, 'hello-sub']);
    await r.getByText('hello-sub').waitFor({ timeout: 5000 });
    assert.ok(streams.length && streams.every((u) => !/redis(%3A|:)/i.test(u) && /token=/.test(u)), streams.join(' '));
    await page.context().close();

    await c.seed({ 'conduit.redis.conns.v3': [{ name: 'rr', host: '', port: '', password: '', db: '', url: REDIS, aiRead: true }] });
    const range = await c.mcp('redis_read', { connection: 'rr', command: ['GETRANGE', `${T}:big`, '0', '-1'] });
    assert.ok(range.error && /more than 1048576/.test(range.text), range.text);
    const mget = await c.mcp('redis_read', { connection: 'rr', command: ['MGET', `${T}:big`, key] });
    assert.ok(mget.error && /more than 1048576/.test(mget.text), mget.text);
    const enc = await c.mcp('redis_read', { connection: 'rr', command: ['OBJECT', 'ENCODING', key] });
    assert.equal(enc.error, false, enc.text);
  });
  it('refuses a quote left open, names every database for FLUSHALL, and lets go of a deleted key', async () => {
    await cmd(['SET', key, 'v']);
    const { page, r } = await open();
    await r.getByRole('tab', { name: 'Commands' }).click();
    const box = r.getByLabel('Commands', { exact: true });
    const run = r.getByRole('button', { name: 'Run', exact: true });
    await box.fill(`PING\nSET ${T}:q "unterminated`);
    await r.getByText('Invalid argument(s) on line 2: the double quote at column').waitFor();
    assert.ok(await run.isDisabled(), 'a line redis-cli refuses is never sent');
    // FLUSHALL clears every database whatever the URL says: the second click says so (never given)
    await r.getByLabel('Host').fill(`${REDIS}/3`);
    await box.fill('FLUSHALL');
    await run.click();
    await r.getByRole('button', { name: /^Click again to run FLUSHALL on every database of 127\.0\.0\.1:\d+$/ }).waitFor();
    await r.getByText('FLUSHALL empties every database on the server').waitFor();
    await box.fill('');
    // Delete key: Target key lets go of it
    await r.getByLabel('Host').fill(REDIS);
    await r.getByLabel('Key or prefix').fill(key);
    await r.getByRole('button', { name: 'Scan' }).click();
    await r.getByRole('tab', { name: 'Commands' }).click();
    assert.equal(await r.getByLabel('Target key').inputValue(), key);
    await r.getByRole('tab', { name: 'Value' }).click();
    await r.getByRole('button', { name: 'Delete key' }).click();
    await page.waitForTimeout(700);
    await r.getByRole('button', { name: 'Click again to delete' }).click();
    await r.getByText(`Deleted ${key}`).waitFor({ timeout: 5000 });
    await r.getByRole('tab', { name: 'Commands' }).click();
    assert.equal(await r.getByLabel('Target key').inputValue(), '', 'a deleted key is no target');
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });

  it('sorts numbers in key names as numbers, adds stream entries, and says a refused password in words', async () => {
    for (const n of ['1', '2', '10', '100']) await cmd(['SET', `${T}:n:${n}`, n]);
    await cmd(['XADD', `${T}:s`, '*', 'a', '1']);
    const { page, r } = await open();
    await r.getByLabel('Key or prefix').fill(`${T}:n:`);
    await r.getByRole('button', { name: 'Scan' }).click();
    await r.getByText('4 entries under').waitFor({ timeout: 5000 });
    const names = await r.locator('.keyrow .kname').allTextContents();
    assert.deepEqual(names, ['1', '2', '10', '100']);
    await r.getByLabel('Key or prefix').fill(`${T}:s`);
    await r.getByRole('button', { name: 'Scan' }).click();
    await r.getByLabel('Field 1', { exact: true }).fill('order');
    await r.getByLabel('Value 1', { exact: true }).fill('42');
    await r.getByRole('button', { name: '+ Field' }).click();
    await r.getByLabel('Field 2', { exact: true }).fill('state');
    await r.getByLabel('Value 2', { exact: true }).fill('paid');
    await r.getByRole('button', { name: 'XADD' }).click();
    await r.getByText(/^Added entry \d+-\d+$/).waitFor({ timeout: 5000 });
    const entries = (await cmd(['XRANGE', `${T}:s`, '-', '+'])).json.reply;
    assert.deepEqual(entries.at(-1)[1], ['order', '42', 'state', 'paid']);
    // the stream's header is not drawn in the error colour
    const [head, bad, pink] = await r.locator('#redis-view-value .status').first().evaluate((el) => {
      const probe = (c) => {
        const s = document.createElement('span');
        s.style.color = c;
        document.body.append(s);
        const v = getComputedStyle(s).color;
        s.remove();
        return v;
      };
      return [getComputedStyle(el).color, probe('var(--bad)'), probe('var(--pink)')];
    });
    assert.ok(head !== bad && head !== pink, `stream header ${head}`);
    // a password the server refuses: in words, the URL masked as in DB
    await r.getByLabel('Password').fill('wrong-pass');
    await r.getByRole('button', { name: 'Ping' }).click();
    await r.getByText(/Authentication failed: this server has no password set|Authentication failed: the server did not accept the password/).waitFor({ timeout: 5000 });
    assert.equal(await r.getByText('AuthenticationFailed').count(), 0);
    await r.getByText(':••••@').waitFor();
    await page.context().close();
  });

  it('picks the saved connection again after a reload, with its AI can read switch', async () => {
    await c.seed({ 'conduit.redis.conns.v3': [{ name: 'sandbox', host: REDIS, port: '', password: '', db: '', url: REDIS }] });
    const { page, r } = await open();
    await r.getByLabel('Saved connections').selectOption('sandbox');
    await r.getByText('AI can read').first().waitFor();
    await page.reload();
    const again = page.getByRole('tabpanel', { name: 'Redis' });
    await page.getByRole('tab', { name: 'Redis', exact: true }).click();
    assert.equal(await again.getByLabel('Saved connections').inputValue(), 'sandbox');
    await again.getByText('AI can read').first().waitFor();
    await page.context().close();
  });
});

/** A door an answer waits behind until the test opens it. */
const gate = () => {
  let open;
  const wait = new Promise((r) => (open = r));
  return { wait, open };
};

// the servers here are stand-ins: each call the page makes is answered by the test, some late
describe('What is shown of one server never acts on, or shows under, another', () => {
  it('Pulsar: clears the subscriptions when the connection changes, and asks in a dialog in production', async () => {
    const TOPIC = 'persistent://public/default/orders';
    const conn = (name) => ({ name, serviceUrl: `pulsar://${name}.test:6650`, adminUrl: `http://${name}.test:8080`, authType: 'none' });
    await c.seed({
      'conduit.pulsar.conns.v1': [conn('staging'), conn('prod')],
      'conduit.pulsar.last.v1': conn('staging'),
      'conduit.pulsar.adminUrl.v1': 'http://staging.test:8080',
      'conduit.pulsar.tabs.v1': { tabs: [{ id: 1, topic: TOPIC }], activeId: 1 },
    });
    const page = await c.page(browser, { tab: 'Pulsar', width: 375, height: 740 });
    const p = page.getByRole('tabpanel', { name: 'Pulsar' });
    const deleted = [];
    let late = null;
    await page.route('**/api/pulsar/subs', async (route) => {
      if (late) await late.wait;
      await route.fulfill({ json: { ok: true, subs: [{ name: 'billing', type: 'Shared', backlog: 7, consumers: 1, msgRateOut: 0, lastConsumedTimestamp: 0 }] } });
    });
    await page.route('**/api/pulsar/sub-delete', (route) => {
      deleted.push(route.request().postDataJSON().adminUrl);
      return route.fulfill({ json: { ok: true } });
    });
    await p.getByRole('tab', { name: 'Subscriptions' }).click();
    const load = p.getByRole('button', { name: 'Load subscriptions' });
    const row = p.getByRole('cell', { name: 'billing', exact: true });
    await load.click();
    await row.waitFor({ timeout: 5000 });
    // the second click names the server
    await p.getByRole('button', { name: 'Delete', exact: true }).last().click();
    await p.getByRole('button', { name: 'Click again to delete on staging.test:8080' }).waitFor();

    // another connection picked: its subscriptions are not these
    await p.getByLabel('Saved connections').selectOption('prod');
    await p.getByText('No subscriptions loaded yet').waitFor({ timeout: 3000 });
    assert.equal(await row.count(), 0, 'the old server’s subscriptions stayed');

    // a URL edited by hand is another server too, and an answer still on its way is the old one's
    late = gate();
    await load.click();
    await p.getByLabel('Admin URL').fill('http://prod-2.test:8080');
    late.open();
    await page.waitForTimeout(400);
    assert.equal(await row.count(), 0, 'a late answer of the old server is shown');

    // in production one click opens the confirmation, which says so and where
    late = null;
    await load.click();
    await row.waitFor({ timeout: 5000 });
    await p.getByRole('button', { name: 'Delete', exact: true }).last().click();
    const ask = page.getByRole('alertdialog');
    assert.match(await ask.textContent(), /Delete the subscription billing\?.*production.*prod-2\.test:8080/s);
    assert.ok((await ask.evaluate((d) => d.getBoundingClientRect().right)) <= 375, 'the dialog is wider than a phone');
    await page.waitForTimeout(400);
    await shot(page, 'conduit-e2e-pulsar-prod');
    await ask.getByRole('button', { name: 'Cancel' }).click();
    assert.deepEqual(deleted, []);
    await p.getByRole('button', { name: 'Delete', exact: true }).last().click();
    await ask.getByRole('button', { name: 'Delete it' }).click();
    await until(() => deleted.length, 3000);
    assert.deepEqual(deleted, ['http://prod-2.test:8080']);
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });

  it('Kafka: drops the groups of the old brokers, and a list of theirs that comes late', async () => {
    await c.seed({
      'conduit.kafka.conns.v1': [{ name: 'a', brokers: 'a.test:9092' }, { name: 'b', brokers: 'b.test:9092' }],
      'conduit.kafka.conn.v1': { brokers: 'a.test:9092' },
    });
    const page = await c.page(browser, { tab: 'Kafka' });
    const k = page.getByRole('tabpanel', { name: 'Kafka' });
    let late = null;
    await page.route('**/api/kafka/groups', async (route) => {
      if (late) await late.wait;
      await route.fulfill({ json: { ok: true, groups: [{ name: 'group-of-a', state: 'Stable', members: [], topics: [] }] } });
    });
    await k.getByLabel('Saved connections').selectOption('a');
    await k.getByRole('tab', { name: 'Groups' }).click();
    const group = k.getByRole('cell', { name: 'group-of-a' });
    await k.getByRole('button', { name: 'Load groups' }).click();
    await group.waitFor({ timeout: 5000 });
    late = gate();
    await k.getByRole('button', { name: 'Load groups' }).click();
    await k.getByLabel('Saved connections').selectOption('b');
    late.open();
    await page.waitForTimeout(400);
    assert.equal(await group.count(), 0);
    await page.context().close();
  });

  it('DB: a closed tab stops its query, whose answer never lands in a new tab; another connection starts empty', async () => {
    await c.seed({
      'conduit.db.conns.v1': [{ name: 'one', driver: 'postgres', url: 'postgres://u:p@one.test/app' }, { name: 'live', driver: 'postgres', url: 'postgres://u:p@two.test/app' }],
      'conduit.db.history.v1': [],
      'conduit.db.tabs.v1': { tabs: [{ id: 1, form: { driver: 'postgres', url: 'postgres://u:p@one.test/app', query: 'select 1' } }], activeId: 1 },
    });
    const page = await c.page(browser, { tab: 'DB' });
    const db = page.getByRole('tabpanel', { name: 'DB' });
    const asked = [];
    const cancelled = [];
    let late = null;
    await page.route('**/api/db/query', async (route) => {
      const wait = late;
      asked.push(route.request().postDataJSON());
      if (wait) await wait.wait;
      await route.fulfill({ json: { ok: true, columns: ['n'], rows: [{ n: 'row-of-one' }], rowCount: 1 } });
    });
    // the first cancel gets there before the query: the server finds nothing to stop yet
    await page.route('**/api/db/cancel', (route) => {
      cancelled.push(route.request().postDataJSON().id);
      return route.fulfill({ json: { ok: true, cancelled: cancelled.length > 1 } });
    });
    const run = db.locator('button:visible', { hasText: /^Run$/ });
    const rows = db.getByRole('cell', { name: 'row-of-one' });
    const query = db.locator('textarea[aria-label="Query"]:visible');

    // a second tab runs a query and is closed; the tab opened next is not its heir
    await db.getByRole('button', { name: 'New tab with the same connection' }).click();
    await query.fill('select slow');
    late = gate();
    await run.click();
    await until(() => asked.length === 1, 3000);
    await db.getByRole('button', { name: /^Close/ }).last().click();
    await until(() => cancelled.length === 2, 3000, 'closing the tab did not cancel its query, asking again when it was too early');
    assert.deepEqual(cancelled, [asked[0].id, asked[0].id]);
    await db.getByRole('button', { name: 'New tab with the same connection' }).click();
    late.open();
    await page.waitForTimeout(400);
    assert.equal(await rows.count(), 0, 'the closed tab’s rows landed in a new tab');

    // rows go with the connection they came from, and a late answer is said, not shown
    late = null;
    await query.fill('select 1');
    await run.click();
    await rows.waitFor({ timeout: 5000 });
    await db.getByLabel('Saved connections').selectOption('live');
    assert.equal(await rows.count(), 0, 'the old connection’s rows stayed');
    late = gate();
    await run.click();
    await db.getByLabel('Saved connections').selectOption('one');
    late.open();
    await db.getByText('The query on two.test/app ended: 1 row.').waitFor({ timeout: 3000 });
    assert.equal(await rows.count(), 0);

    // production: a write asks in the dialog, a read does not ask
    late = null;
    await db.getByLabel('Saved connections').selectOption('live');
    await query.fill('delete from users');
    const before = asked.length;
    await run.click();
    const ask = page.getByRole('alertdialog');
    assert.match(await ask.textContent(), /Run DELETE\?.*production.*live · two\.test\/app.*delete from users/s);
    // a dialog over the window: its shortcuts wait
    await page.keyboard.press(process.platform === 'darwin' ? 'Meta+1' : 'Control+1');
    assert.equal(await db.isVisible(), true, 'a shortcut changed the panel under the dialog');
    await page.waitForTimeout(400);
    await shot(page, 'conduit-e2e-db-prod');
    await ask.getByRole('button', { name: 'Cancel' }).click();
    assert.equal(asked.length, before);
    await run.click();
    await ask.getByRole('button', { name: 'Run it' }).click();
    await until(() => asked.length === before + 1, 3000);

    // Clear asks once more
    await db.getByRole('button', { name: 'Clear', exact: true }).click();
    await db.getByRole('button', { name: 'Click again to clear' }).waitFor();

    // a name taken by another connection asks before it is replaced
    const conns = () => page.evaluate(() => JSON.parse(localStorage.getItem('conduit.db.conns.v1')).find((x) => x.name === 'one').url);
    await db.getByRole('button', { name: 'Save', exact: true }).click();
    await db.getByPlaceholder('Name to save as').fill('one');
    await db.getByPlaceholder('Name to save as').press('Enter');
    await db.getByText('"one" already exists. Press Save again to replace it.').waitFor({ timeout: 3000 });
    assert.match(await conns(), /one\.test/);
    await db.getByPlaceholder('Name to save as').press('Enter');
    await db.getByText('Saved "one"').waitFor({ timeout: 3000 });
    assert.match(await conns(), /two\.test/);
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });

  it('DB: a saved query opens in a tab without running, says when the connection is another, and keeps no password', async () => {
    const A = 'postgres://u@one.test/app';
    await c.seed({
      'conduit.db.conns.v1': [{ name: 'one', driver: 'postgres', url: A }, { name: 'live', driver: 'postgres', url: 'postgres://u@two.test/app' }],
      'conduit.db.history.v1': [],
      'conduit.db.queries.v1': [],
      'conduit.db.tabs.v1': { tabs: [{ id: 1, form: { driver: 'postgres', url: A, query: '' }, picked: 'one' }], activeId: 1 },
    });
    let page = await c.page(browser, { tab: 'DB' });
    const asked = [];
    const mock = () => page.route('**/api/db/query', (route) => (asked.push(1), route.fulfill({ json: { ok: true, columns: ['n'], rows: [], rowCount: 0 } })));
    await mock();
    let db = page.getByRole('tabpanel', { name: 'DB' });
    const query = () => db.locator('textarea[aria-label="Query"]:visible');
    const picked = () => db.getByLabel('Saved connections').inputValue();
    const saveAs = async (name) => {
      await db.getByRole('button', { name: 'Save query' }).click();
      await db.getByPlaceholder('Name for this query').fill(name);
      await db.getByPlaceholder('Name for this query').press('Enter');
    };
    // a password in a URL inside it, as in the history: in the Keychain, not the data file
    const text = "select * from dblink('postgres://bob:QUERY-PW@host/db', 'select 1')";
    await query().fill(text);
    await saveAs('slow orders');
    await db.getByText('Saved "slow orders"').waitFor({ timeout: 3000 });
    await until(async () => (await readFile(join(c.dir, 'conduit-data.json'), 'utf8')).includes('slow orders'), 5000);
    const file = await readFile(join(c.dir, 'conduit-data.json'), 'utf8');
    assert.ok(!file.includes('QUERY-PW'), 'the password is in the data file');
    assert.ok(!JSON.parse(file)['conduit.db.queries.v1'].includes('one.test'), 'the connection’s URL was saved with the query');

    // after a reload, from another connection: a tab of its own on the query's connection, said, not run
    await page.context().close();
    page = await c.page(browser, { tab: 'DB' });
    await mock();
    db = page.getByRole('tabpanel', { name: 'DB' });
    await db.getByLabel('Saved connections').selectOption('live');
    await query().fill('select mine');
    await page.keyboard.press('Meta+k');
    await page.keyboard.type('slow orders');
    await page.keyboard.press('Enter');
    await db.getByText(/This tab is on "one", where the query was saved, not on "live"/).waitFor({ timeout: 3000 });
    assert.equal(await query().inputValue(), text);
    assert.equal(await picked(), 'one');
    await shot(page, 'db-saved-query');
    await db.getByRole('tab').first().click();
    assert.deepEqual([await picked(), await query().inputValue()], ['live', 'select mine'], 'the tab the user was in changed');

    // its name taken by another query asks first
    await db.getByRole('button', { name: 'New tab with the same connection' }).click();
    await query().fill('select other');
    await saveAs('slow orders');
    await db.getByText('"slow orders" already exists. Press Save query again to replace it.').waitFor({ timeout: 3000 });
    assert.ok((await page.evaluate(() => localStorage.getItem('conduit.db.queries.v1'))).includes('dblink'));
    await db.getByRole('button', { name: 'Cancel' }).first().click();

    // renamed, then its connection gone: it opens with none, and says why
    const list = db.getByRole('list', { name: 'Saved queries' });
    await list.getByRole('button', { name: 'Rename' }).click();
    await db.getByPlaceholder('New name').fill('orders');
    await db.getByPlaceholder('New name').press('Enter');
    await db.getByText('Renamed "slow orders" to "orders"').waitFor({ timeout: 3000 });
    await page.evaluate(() => {
      const q = JSON.parse(localStorage.getItem('conduit.db.queries.v1'));
      localStorage.setItem('conduit.db.queries.v1', JSON.stringify(q.map((x) => ({ ...x, conn: 'gone' }))));
    });
    // saved first: a page that leaves with much data unsaved can be gone before it is sent
    await until(async () => JSON.parse(await readFile(join(c.dir, 'conduit-data.json'), 'utf8'))['conduit.db.queries.v1'].includes('gone'), 5000);
    await page.reload();
    db = page.getByRole('tabpanel', { name: 'DB' });
    await list.getByRole('button', { name: /^orders/ }).click();
    await db.getByText(/saved on "gone", which is no longer among your saved connections/).waitFor({ timeout: 3000 });
    assert.equal(await picked(), '');
    assert.equal(asked.length, 0, 'opening a saved query ran it');

    await list.getByRole('button', { name: /^Delete/ }).click();
    assert.equal(await list.getByText('orders', { exact: true }).count(), 1, 'deleted on the first click');
    await page.waitForTimeout(700); // sooner is taken for a double-click
    await list.getByRole('button', { name: 'Click again to delete' }).click();
    await db.getByText('Deleted "orders"').waitFor({ timeout: 3000 });
    assert.equal(await page.evaluate(() => localStorage.getItem('conduit.db.queries.v1')), '[]');
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });

  it('Redis: a page loading for one key is not added to the key opened next; production asks in a dialog', async () => {
    await c.seed({ 'conduit.redis.conns.v3': [] });
    const page = await c.page(browser, { tab: 'Redis' });
    const r = page.getByRole('tabpanel', { name: 'Redis' });
    const late = gate();
    const sent = [];
    const view = (key, value, nextCursor) => ({ ok: true, view: { key, type: 'list', ttl: -1, value, total: 9, nextCursor, binary: false } });
    await page.route('**/api/redis/get', async (route) => {
      const b = route.request().postDataJSON();
      if (!b.cursor) return route.fulfill({ json: view(b.key, [`first of ${b.key}`], '1') });
      await late.wait;
      return route.fulfill({ json: view(b.key, [`more of ${b.key}`], null) });
    });
    await page.route('**/api/redis/del', (route) => {
      sent.push(route.request().postDataJSON().key);
      return route.fulfill({ json: { ok: true, removed: 1 } });
    });
    await r.getByLabel('Host').fill('prod.test');
    await r.getByLabel('Port', { exact: true }).fill('6379'); // an earlier part leaves its real server's
    const open = async (key) => {
      await r.getByLabel('Key or prefix').fill(key);
      await r.getByRole('button', { name: 'Scan', exact: true }).click();
      await r.getByText(`first of ${key}`).waitFor({ timeout: 5000 });
    };
    await open('a');
    await r.getByRole('button', { name: /^Load more/ }).click();
    await open('b');
    late.open();
    await page.waitForTimeout(400);
    assert.equal(await r.getByText('more of a').count(), 0, 'a’s page was added to b');
    await r.getByRole('button', { name: 'Delete key' }).click();
    const ask = page.getByRole('alertdialog');
    assert.match(await ask.textContent(), /Delete the key b\?.*production.*prod\.test:6379/s);
    assert.deepEqual(sent, []);
    await ask.getByRole('button', { name: 'Delete it' }).click();
    await r.getByText('Deleted b').waitFor({ timeout: 3000 });
    assert.deepEqual(sent, ['b']);
    // and a command that empties, in Commands
    await r.getByRole('tab', { name: 'Commands' }).click();
    await r.getByLabel('Commands', { exact: true }).fill('FLUSHDB');
    await r.getByRole('button', { name: 'Run', exact: true }).click();
    assert.match(await ask.textContent(), /Run FLUSHDB\?.*production/s);
    await ask.getByRole('button', { name: 'Cancel' }).click();
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });

  it('counts every message that fell off a fast feed', async () => {
    await c.seed({ 'conduit.kafka.conn.v1': { brokers: 'a.test:9092' }, 'conduit.kafka.tabs.v1': { tabs: [{ id: 1, topic: 'orders' }], activeId: 1 } });
    const page = await c.page(browser, { tab: 'Kafka' });
    // the consumer's channel on the window's socket is answered here, everything else by the server
    await page.routeWebSocket(/\/api\/streams$/, (ws) => {
      const server = ws.connectToServer();
      ws.onMessage((m) => {
        const f = typeof m === 'string' ? JSON.parse(m) : {};
        if (f.op !== 'open' || !f.path.startsWith('/api/kafka/consume')) return server.send(m);
        const head = Buffer.alloc(4);
        head.writeUInt32BE(f.ch);
        const events = Array.from({ length: 330 }, (_, n) => `event: message\ndata: ${JSON.stringify({ at: new Date().toISOString(), topic: 'orders', partition: 0, offset: n, value: `m-${n}` })}\n\n`);
        ws.send(JSON.stringify({ t: 'head', ch: f.ch, status: 200, headers: { 'content-type': 'text/event-stream' } }));
        ws.send(Buffer.concat([head, Buffer.from(events.join(''))]));
      });
    });
    await page.reload();
    const k = page.getByRole('tabpanel', { name: 'Kafka' });
    await page.route('**/api/kafka/consume-open', (route) => route.fulfill({ json: { ok: true, id: 'x' } }));
    await k.getByRole('button', { name: 'Connect', exact: true }).click();
    await k.getByText('130 older dropped').waitFor({ timeout: 5000 });
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });
});
