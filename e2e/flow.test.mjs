// Checks on an answer, a request sent many times at once, saved requests run one after another,
// and in DB a change tried and taken back, and why a query is slow. The service under test is one
// of its own, whose claim can be raced on purpose. The DB parts need throwaway servers:
//   CONDUIT_E2E_POSTGRES, CONDUIT_E2E_MYSQL, CONDUIT_E2E_MONGO; the gRPC part grpcbin on 127.0.0.1:9000

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { join } from 'node:path';
import { launchBrowser, service, shot, startConduit, tempDir, unproven } from './lib/conduit.mjs';

const PG = service('POSTGRES');
const MY = service('MYSQL');
const MONGO = service('MONGO');
const GRPC = service('GRPC');
const T = `e2e_flow_${process.pid}`;
const TOKEN = 'tok-5f3a9b1c2d';

describe('checks, at once, flow, try it and why slow', () => {
  let c;
  let browser;
  let server;
  let at;
  let claims;
  let seen;
  let later;
  const sql = async (driver, url, query, how) => (await c.api('/api/db/query', { method: 'POST', body: { driver, url, query, how } })).json;

  before(async () => {
    server = createServer(async (req, res) => {
      let body = '';
      for await (const d of req) body += d;
      seen.push({ url: req.url, auth: req.headers.authorization, body });
      const say = (code, v) => res.writeHead(code, { 'content-type': 'application/json' }).end(JSON.stringify(v));
      if (req.url === '/login') return say(200, { data: { token: TOKEN, id: '9007199254740993' } });
      if (req.url === '/claim-raced') {
        // looks, waits, then writes: what lets two in
        const had = claims.raced;
        await new Promise((r) => setTimeout(r, 60));
        if (had) return say(200, { success: false, error: 'claimed' });
        claims.raced++;
        return say(200, { success: true });
      }
      if (req.url === '/claim') {
        if (req.headers.authorization !== `Bearer ${TOKEN}`) return say(401, { error: 'no token' });
        return claims.safe++ ? say(409, { error: 'claimed' }) : say(200, { success: true });
      }
      if (req.url === '/claim-lost') return claims.safe++ ? req.socket.destroy() : say(200, { success: true });
      if (req.url === '/moved') return res.writeHead(307, { location: `${at}/elsewhere` }).end();
      if (req.url === '/state') return say(200, { state: ++later < 3 ? 'pending' : 'done' });
      say(404, {});
    });
    await new Promise((r) => server.listen(0, '127.0.0.1', r));
    at = `http://127.0.0.1:${server.address().port}`;
    c = await startConduit();
    browser = await launchBrowser();
  });
  const reset = () => {
    claims = { raced: 0, safe: 0 };
    seen = [];
    later = 0;
  };
  after(async () => {
    if (PG) await sql('postgres', PG, `DROP TABLE IF EXISTS ${T}`);
    if (MY) await sql('mysql', MY, `DROP TABLE IF EXISTS ${T}`);
    if (MONGO) await sql('mongodb', MONGO, JSON.stringify({ command: { drop: T } }));
    await browser?.close();
    await c?.stop();
    server?.close();
  });
  const open = async (o) => {
    const page = await c.page(browser, o);
    page.setDefaultTimeout(6000);
    return page;
  };
  const fits = async (page, el, name) => {
    for (const width of [390, 1000, 1280, 1720]) {
      await page.setViewportSize({ width, height: 900 });
      if (width === 390) await shot(page, `${name}-390`, { fullPage: true });
      const over = await el.evaluate((e) => e.scrollWidth - e.clientWidth);
      assert.ok(over <= 1, `${name} is ${over}px too wide at ${width}`);
    }
    await page.setViewportSize({ width: 1280, height: 900 });
  };

  it('finds a claim that can be taken twice, and passes one that cannot', async () => {
    reset();
    const page = await open({ tab: 'HTTP' });
    const http = page.getByRole('tabpanel', { name: 'HTTP', exact: true });
    await http.getByRole('combobox', { name: 'Method' }).fill('POST');
    await http.getByPlaceholder(/https?:\/\//).first().fill(`${at}/claim-raced`);
    await http.getByRole('button', { name: /Checks/ }).click();
    await http.getByRole('button', { name: '+ Add a check' }).click();
    await http.getByLabel('What to check').selectOption('json');
    await http.getByLabel('JSON path').fill('success');
    await http.getByLabel('Expected value').fill('true');

    await http.getByRole('button', { name: 'Send', exact: true }).click();
    await http.getByText('The check passed').waitFor();
    await http.getByRole('button', { name: 'Send', exact: true }).click();
    await http.getByText('1 of 1 checks failed').waitFor();
    await http.getByText('got false').first().waitFor();

    claims.raced = 0;
    seen = [];
    await http.getByRole('tab', { name: 'Send many' }).click();
    await http.getByLabel('How many to send').fill('25');
    const go = http.locator('.at-once .btn-primary');
    await go.click();
    assert.match(await go.textContent(), /Click again to send it 25 times/);
    assert.equal(seen.length, 0, 'nothing went out on the first click');
    await page.waitForTimeout(700);
    await go.click();
    await http.getByText(/^\d+ succeeded, but only 1 should/).waitFor();
    assert.equal(seen.length, 25);
    assert.ok(claims.raced > 1);
    await shot(page, 'at-once');
    await fits(page, http, 'at-once');

    await http.getByPlaceholder(/https?:\/\//).first().fill(`${at}/claim-raced`);
    await go.click();
    await page.waitForTimeout(700);
    await go.click();
    await http.getByText(/^Only 0 succeeded, and 1 should/).waitFor();

    // another request in the same tab: the answers to the last one are not its own
    await http.getByPlaceholder(/https?:\/\//).first().fill(`${at}/claim-lost`);
    await http.getByText('The request has changed since').waitFor();
    await go.click();
    await page.waitForTimeout(700);
    await go.click();
    await http.getByText(/^Cannot tell: 1 succeeded, and 24 gave no clear answer/).waitFor();
    await shot(page, 'at-once-unknown');
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });

  it('a burst through a gateway follows no redirect to another address', async () => {
    reset();
    const root = tempDir('conduit-e2e-burst-');
    writeFileSync(join(root, 'a.proto'), 'syntax = "proto3"; package a; message M { string s = 1; } service B { rpc C(M) returns (M); }');
    const r = await c.api('/api/burst', { method: 'POST', body: { kind: 'grpc', times: 3, request: { url: `${at}/moved`, transport: 'gateway', grpcPath: '/a.B/C', root, proto: 'a.proto', reqType: 'a.M', resType: 'a.M', textBody: '', headers: {}, timeoutMs: 3000, target: '', plaintext: true } } });
    assert.equal(seen.filter((s) => s.url === '/elsewhere').length, 0, JSON.stringify(r.json).slice(0, 300));
    assert.equal(seen.filter((s) => s.url === '/moved').length, 3, JSON.stringify(r.json).slice(0, 400));
  });

  const seedFlow = (more = {}) =>
    c.seed({
      'conduit.vars.envs.v1': { active: '', envs: [] },
      'conduit.http.saved.v1': [
        { name: 'Log in', form: { method: 'POST', url: `${at}/login` } },
        { name: 'Claim', form: { method: 'POST', url: `${at}/claim`, headers: 'authorization: Bearer {{token}}' } },
        { name: 'State', form: { method: 'GET', url: `${at}/state` } },
      ],
      'conduit.flow.v1': {
        name: '',
        steps: [
          { kind: 'http', name: 'Log in', take: [{ name: 'token', from: 'json', path: 'data.token', secret: true }, { name: 'id', from: 'json', path: 'data.id' }], checks: [] },
          { kind: 'http', name: 'Claim', checks: [{ what: 'json', path: 'success', op: 'is', value: 'true' }], take: [] },
          { kind: 'http', name: 'State', checks: [{ what: 'json', path: 'state', op: 'is', value: 'done' }], take: [], waitS: '10' },
        ],
      },
      ...more,
    });

  it('runs saved requests one after another, and stops where one fails', async () => {
    reset();
    await seedFlow();
    const page = await open({ tab: 'Flow' });
    const flow = page.getByRole('tabpanel', { name: 'Flow', exact: true });
    const go = flow.locator('.action-bar .btn-primary');
    await go.click();
    assert.match(await go.textContent(), /Click again to run it/);
    assert.equal(seen.length, 0);
    await page.waitForTimeout(700);
    await go.click();
    await flow.getByText('All 3 steps passed').waitFor();
    assert.deepEqual(seen.map((s) => s.url), ['/login', '/claim', '/state', '/state', '/state']);
    assert.equal(seen[1].auth, `Bearer ${TOKEN}`);
    // the id whole, the token never shown nor kept
    await flow.getByText('9007199254740993').first().waitFor();
    for (let i = 0; i < 3; i++) await flow.getByRole('button', { name: 'Show the answer' }).first().click();
    assert.ok(!(await flow.innerText()).includes(TOKEN));
    assert.ok(!(await page.evaluate(() => JSON.stringify({ ...localStorage }))).includes(TOKEN));
    await shot(page, 'flow');
    await fits(page, flow, 'flow');

    // a second run: the reward is gone, so it stops there
    await go.click();
    await page.waitForTimeout(700);
    await go.click();
    await flow.getByText('Stopped at step 2, after 1 step passed').waitFor();
    assert.equal(seen.filter((s) => s.url === '/state').length, 3, 'the step after it did not run');
    await shot(page, 'flow-stopped');

    // saved, and there again after a reload
    await flow.getByRole('button', { name: /^Save/ }).first().click();
    await flow.getByPlaceholder(/name/i).last().fill('Claim once');
    await page.keyboard.press('Enter');
    await flow.getByText('Saved "Claim once"').waitFor();
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });

  it('hides a value marked Secret in a step that fails', async () => {
    reset();
    await seedFlow({ 'conduit.flow.v1': { name: '', steps: [{ kind: 'http', name: 'Log in', take: [{ name: 'token', from: 'json', path: 'data.token', secret: true }, { name: 'x', from: 'json', path: 'nope' }], checks: [{ what: 'json', path: 'data.token', op: 'is', value: 'other' }] }] } });
    const page = await open({ tab: 'Flow' });
    const flow = page.getByRole('tabpanel', { name: 'Flow', exact: true });
    const go = flow.locator('.action-bar .btn-primary');
    await go.click();
    await page.waitForTimeout(700);
    await go.click();
    await flow.getByText('Stopped at step 1').waitFor();
    const said = await flow.innerText();
    assert.ok(said.includes('9007199254740993'), 'the rest of the answer is shown');
    assert.ok(!said.includes(TOKEN));
    await page.context().close();
  });

  it('refuses to try what a rollback would not undo', { skip: !(PG && MY) && unproven('MYSQL', 'what Preview changes refuses') }, async () => {
    const F = `${T}_f`;
    const O = `${T}_o`;
    const u = new URL(MY);
    const low = new URL(MY);
    low.username = 'e2e_low';
    low.password = 'e2e_low';
    const clear = async () => {
      await sql('postgres', PG, `DROP TABLE IF EXISTS ${F} CASCADE`);
      await sql('postgres', PG, `DROP FUNCTION IF EXISTS ${F}_fn()`);
      await sql('postgres', PG, `DROP SEQUENCE IF EXISTS ${F}_s`);
      await sql('mysql', MY, `DROP TABLE IF EXISTS ${F}`);
      await sql('mysql', MY, `DROP TABLE IF EXISTS ${O}`);
      await sql('mysql', MY, 'DROP USER IF EXISTS e2e_low');
    };
    await clear();
    try {
      await sql('postgres', PG, `CREATE TABLE ${F} (id int primary key)`);
      await sql('postgres', PG, `CREATE SEQUENCE ${F}_s`);
      assert.equal((await sql('postgres', PG, `INSERT INTO ${F} VALUES (1)`, 'try')).ok, true);
      await sql('postgres', PG, `CREATE FUNCTION ${F}_fn() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM setval('${F}_s', 99); RETURN NEW; END $$`);
      await sql('postgres', PG, `CREATE TRIGGER t BEFORE INSERT ON ${F} FOR EACH ROW EXECUTE FUNCTION ${F}_fn()`);
      const pg = await sql('postgres', PG, `INSERT INTO ${F} VALUES (1)`, 'try');
      assert.match(JSON.stringify(pg), /not tried: .*setval\(\)/);

      // a trigger the user is not told of, writing to a table that keeps what it is given
      await sql('mysql', MY, `CREATE TABLE ${F} (id int primary key, n int) ENGINE=InnoDB`);
      await sql('mysql', MY, `CREATE TABLE ${O} (id int) ENGINE=MyISAM`);
      await sql('mysql', MY, `INSERT INTO ${F} VALUES (1, 1)`);
      await sql('mysql', MY, `CREATE TRIGGER ${F}_t AFTER UPDATE ON ${F} FOR EACH ROW INSERT INTO ${O} VALUES (NEW.id)`);
      await sql('mysql', MY, "CREATE USER e2e_low IDENTIFIED BY 'e2e_low'");
      await sql('mysql', MY, `GRANT SELECT, UPDATE ON \`${u.pathname.slice(1)}\`.* TO e2e_low`);
      const my = await sql('mysql', low.toString(), `UPDATE ${F} SET n = 2`, 'try');
      assert.match(JSON.stringify(my), /not tried: this user cannot see whether/);
      assert.equal((await sql('mysql', MY, `SELECT * FROM ${O}`)).rowCount, 0, 'the trigger wrote nothing');
    } finally {
      await clear();
    }
  });

  it('a flow reads the database and never writes to it', { skip: !PG && unproven('POSTGRES', 'a flow with a DB step') }, async () => {
    reset();
    await sql('postgres', PG, `DROP TABLE IF EXISTS ${T}`);
    await sql('postgres', PG, `CREATE TABLE ${T} (id bigint primary key, who text)`);
    await sql('postgres', PG, `INSERT INTO ${T} VALUES (9007199254740993, 'p1')`);
    await seedFlow({
      'conduit.db.conns.v1': [{ name: 'local', driver: 'postgres', url: PG }],
      'conduit.db.queries.v1': [
        { name: 'Row', driver: 'postgres', conn: 'local', query: `SELECT * FROM ${T} WHERE id = {{id}}` },
        { name: 'Wipe', driver: 'postgres', conn: 'local', query: `DELETE FROM ${T}` },
      ],
      'conduit.flow.v1': {
        name: '',
        steps: [
          { kind: 'http', name: 'Log in', take: [{ name: 'id', from: 'json', path: 'data.id' }], checks: [] },
          { kind: 'db', name: 'Row', checks: [{ what: 'rows', path: '', op: 'is', value: '1' }, { what: 'json', path: '[0].who', op: 'is', value: 'p1' }], take: [] },
          { kind: 'db', name: 'Wipe', checks: [], take: [] },
        ],
      },
    });
    const page = await open({ tab: 'Flow' });
    const flow = page.getByRole('tabpanel', { name: 'Flow', exact: true });
    const go = flow.locator('.action-bar .btn-primary');
    await go.click();
    await page.waitForTimeout(700);
    await go.click();
    await flow.getByText('Stopped at step 3, after 2 steps passed').waitFor();
    assert.equal((await sql('postgres', PG, `SELECT * FROM ${T}`)).rowCount, 1, 'the row is still there');
    await shot(page, 'flow-db');
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });

  for (const [driver, url] of [['postgres', PG], ['mysql', MY]])
    it(`${driver}: a change is tried and taken back, and a slow query explained`, { skip: !url && unproven(driver.toUpperCase(), 'Preview changes') }, async () => {
      await sql(driver, url, `DROP TABLE IF EXISTS ${T}`);
      await sql(driver, url, `CREATE TABLE ${T} (id bigint primary key, n int, who varchar(20))`);
      await sql(driver, url, `INSERT INTO ${T} VALUES (9007199254740993, 1, 'p1'), (2, 5, 'p2'), (3, 7, 'p3')`);
      await c.seed({ 'conduit.db.conns.v1': [{ name: 'local', driver, url }], 'conduit.db.queries.v1': [{ name: 'q', driver, conn: 'local', query: `UPDATE ${T} SET n = n + 1 WHERE id <> 2` }] });
      const page = await open({ tab: 'DB' });
      const db = page.getByRole('tabpanel', { name: 'DB', exact: true });
      await db.getByRole('list', { name: 'Saved queries' }).getByRole('button', { name: /^q/ }).first().click();
      await db.getByRole('button', { name: 'Preview changes' }).click();
      await db.getByText('Would change 2 rows. Nothing was kept.').waitFor();
      const rows = await db.locator('.tried tbody tr').allTextContents();
      assert.equal(rows.length, 2);
      assert.ok(rows.some((r) => /9007199254740993.*1 2/.test(r)), rows.join('|'));
      assert.deepEqual(await db.locator('.tried th').allTextContents(), ['', 'id', 'n']);
      await shot(page, `try-${driver}`);
      await fits(page, db, `try-${driver}`);
      const kept = await sql(driver, url, `SELECT n FROM ${T} ORDER BY n`);
      assert.deepEqual(kept.rows.map((r) => Number(r.n)), [1, 5, 7]);
      await db.getByRole('button', { name: 'Why slow?' }).click();
      await db.locator('.plan-steps, .error').first().waitFor();
      assert.equal(await db.locator('.error').count(), 0, await db.locator('.right').innerText());
      await shot(page, `slow-${driver}`);
      assert.deepEqual((await sql(driver, url, `SELECT n FROM ${T} ORDER BY n`)).rows.map((r) => Number(r.n)), [1, 5, 7], 'explaining a change does not make it');
      assert.deepEqual(page.errors, []);
      await page.context().close();
    });

  it('sends a gRPC call many times at once', { skip: !GRPC && unproven('GRPC', 'gRPC calls at once') }, async () => {
    const [host, port] = GRPC.split(':');
    await c.seed({ 'conduit.grpc.saved.v1': [{ name: 'idx', form: { transport: 'direct', methodSource: 'reflection', plaintext: true, targetHost: host, targetPort: port, rpc: 'grpcbin.GRPCBin/Index', body: '{}' } }],
      'conduit.flow.v1': { name: '', steps: [{ kind: 'grpc', name: 'idx', checks: [{ what: 'status', path: '', op: 'is', value: '0' }], take: [] }] } });
    const page = await open({ tab: 'Flow' });
    const flow = page.getByRole('tabpanel', { name: 'Flow', exact: true });
    const run = flow.locator('.action-bar .btn-primary');
    await run.click();
    await page.waitForTimeout(700);
    await run.click();
    await flow.getByText('All 1 step passed').waitFor();
    await page.getByRole('tab', { name: 'gRPC', exact: true }).click();
    const grpc = page.getByRole('tabpanel', { name: 'gRPC', exact: true });
    await grpc.locator('select').filter({ hasText: 'idx' }).first().selectOption('idx');
    await grpc.getByRole('button', { name: 'Reflect services' }).click();
    await grpc.getByRole('combobox', { name: 'Method', exact: true }).waitFor();
    await grpc.getByRole('tab', { name: 'Send many' }).click();
    await grpc.getByLabel('How many should succeed').fill('');
    const go = grpc.locator('.at-once .btn-primary');
    await go.click();
    await page.waitForTimeout(700);
    await go.click();
    await grpc.locator('.at-once .status:not(.busy), .at-once .error').first().waitFor();
    assert.equal(await grpc.locator('.at-once .status').first().textContent().catch(() => grpc.locator('.at-once').innerText()), '20 of 20 requests succeeded.');
    await shot(page, 'at-once-grpc');
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });
});
