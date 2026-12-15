// Against real services, each only when the environment names one (see e2e/README.md); the rest
// are skipped. Every test prepares its data through the window's own API, reads as the assistant,
// and cleans up after itself. Use throwaway services: these create and drop test data.
//
//   CONDUIT_E2E_POSTGRES  postgres://user:pw@127.0.0.1:5432/db
//   CONDUIT_E2E_MYSQL     mysql://root:pw@127.0.0.1:3306/db
//   CONDUIT_E2E_MONGO     mongodb://127.0.0.1:27017/db?directConnection=true
//   CONDUIT_E2E_REDIS     redis://127.0.0.1:6379
//   CONDUIT_E2E_KAFKA     127.0.0.1:9092
//   CONDUIT_E2E_PULSAR    pulsar://127.0.0.1:6650

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { launchBrowser, reveal, service, startConduit } from './lib/conduit.mjs';
import { cleanUp, deleteKafkaTopics, deletePulsarTopics } from './lib/brokers.mjs';
const PG = service('POSTGRES');
const MY = service('MYSQL');
const MONGO = service('MONGO');
const REDIS = service('REDIS');
const KAFKA = service('KAFKA');
const PULSAR = service('PULSAR');
const T = `e2e_${process.pid}`;

/** A skip that says out loud what is left unproven: the database's own guards are the ones that
 *  count, and a run without the service proves only Conduit's early check. */
const unproven = (name, what) => `NOT VERIFIED: ${what} (set CONDUIT_E2E_${name} to run it)`;

let c;
before(async () => {
  c = await startConduit();
  await c.seed({
    'conduit.db.conns.v1': [
      PG && { name: 'pg', driver: 'postgres', url: PG, aiRead: true },
      MY && { name: 'my', driver: 'mysql', url: MY, aiRead: true },
      MONGO && { name: 'mo', driver: 'mongodb', url: MONGO, aiRead: true },
    ].filter(Boolean),
    'conduit.redis.conns.v3': REDIS ? [{ name: 'r', host: '', port: '', password: '', db: '', url: REDIS, aiRead: true }] : [],
    'conduit.kafka.conns.v1': KAFKA ? [{ name: 'k', brokers: KAFKA, aiRead: true }] : [],
    'conduit.pulsar.conns.v1': PULSAR ? [{ name: 'p', serviceUrl: PULSAR, authType: 'none', adminUrl: PULSAR.replace(/^pulsar(\+ssl)?:\/\//, 'http://').replace(/:\d+$/, ':8080'), aiRead: true }] : [],
    // the admin API beside the broker (the sandbox's)
  });
});
after(async () => {
  // the broker topics this file creates (a watch's and the assistant's), so nothing is left
  // behind; each step runs even when one before it fails
  await cleanUp([
    ['Conduit', async () => c?.stop()],
    KAFKA && ['Kafka topics', () => deleteKafkaTopics(KAFKA, [`${T}-topic`, `${T}-ai`])],
    PULSAR && ['Pulsar topics', () => deletePulsarTopics(PULSAR.replace(/^pulsar(\+ssl)?:\/\//, 'http://').replace(/:\d+$/, ':8080'), [`persistent://public/default/${T}`])],
  ]);
});

/** A query as the window runs it: no read-only limits. */
const sql = (driver, url, query) => c.api('/api/db/query', { method: 'POST', body: { driver, url, query } });
/** The same, for setting a test up: a step that fails stops the test rather than leave it
 *  proving nothing. */
const setup = async (driver, url, query) => {
  const r = await sql(driver, url, query);
  assert.ok(r.json?.ok, `setup failed: ${query}: ${r.text.slice(0, 300)}`);
};

describe('PostgreSQL: the database itself refuses what the check lets by', { skip: !PG && unproven('POSTGRES', 'PostgreSQL refuses writes in the read-only transaction') }, () => {
  before(async () => {
    await setup('postgres', PG, `create table ${T} (id serial primary key, name text)`);
    await setup('postgres', PG, `insert into ${T} (name) values ('a'), ('b')`);
    await setup('postgres', PG, `create sequence ${T}_seq`);
    await setup('postgres', PG, `create function ${T}_wipe() returns int language sql as 'delete from ${T} returning 1'`);
  });
  after(async () => {
    await sql('postgres', PG, `drop function if exists ${T}_wipe()`);
    await sql('postgres', PG, `drop sequence if exists ${T}_seq`);
    await sql('postgres', PG, `drop table if exists ${T}`);
  });
  it('reads, inside a read-only transaction', async () => {
    assert.equal((await c.mcp('db_read', { connection: 'pg', query: `select * from ${T}` })).json.rowCount, 2);
    const ro = await c.mcp('db_read', { connection: 'pg', query: "select current_setting('transaction_read_only') as ro" });
    assert.match(ro.text, /"on"/);
  });
  it('refuses a delete in a CTE, nextval, and a function that writes', async () => {
    for (const query of [`with d as (delete from ${T} returning *) select * from d`, `select nextval('${T}_seq')`, `select ${T}_wipe()`]) {
      const r = await c.mcp('db_read', { connection: 'pg', query });
      assert.ok(r.error && /read-only/i.test(r.text), `${query}: ${r.text.slice(0, 200)}`);
    }
    assert.equal((await sql('postgres', PG, `select count(*) as n from ${T}`)).json.rows[0].n, 2);
  });
});

describe('MySQL: the database itself refuses what the check lets by', { skip: !MY && unproven('MYSQL', 'MySQL refuses writes and runs one statement only') }, () => {
  before(async () => {
    await setup('mysql', MY, `create table ${T} (id int primary key)`);
    await setup('mysql', MY, `insert into ${T} values (1), (2)`);
    // DETERMINISTIC: a server with binary logging takes no function without it
    await setup('mysql', MY, `create function ${T}_wipe() returns int deterministic modifies sql data begin delete from ${T}; return 1; end`);
  });
  after(async () => {
    await sql('mysql', MY, `drop function if exists ${T}_wipe`);
    await sql('mysql', MY, `drop table if exists ${T}`);
  });
  it('refuses a function that writes, and more than one statement', async () => {
    const fn = await c.mcp('db_read', { connection: 'my', query: `select ${T}_wipe()` });
    assert.ok(fn.error && /READ ONLY/i.test(fn.text), fn.text.slice(0, 200));
    assert.ok((await c.mcp('db_read', { connection: 'my', query: `select 1; delete from ${T}` })).error);
    assert.ok((await c.mcp('db_read', { connection: 'my', query: `table ${T}; drop table ${T}` })).error);
    assert.equal(Number((await sql('mysql', MY, `select count(*) as n from ${T}`)).json.rows[0].n), 2);
  });
});

describe('MongoDB', { skip: !MONGO && unproven('MONGO', 'MongoDB reads') }, () => {
  after(async () => sql('mongodb', MONGO, `{"command":{"drop":"${T}"}}`));
  it('reads a 64-bit id with every digit, as {"$numberLong"} a filter accepts back', async () => {
    await sql('mongodb', MONGO, `{"command":{"insert":"${T}","documents":[{"_id":{"$numberLong":"1234567890123456789"},"n":1},{"_id":"1234567890123456789","n":2}]}}`);
    const r = await c.mcp('db_read', { connection: 'mo', query: `{"collection":"${T}","filter":{"_id":{"$numberLong":"1234567890123456789"}}}` });
    assert.equal(r.json.rowCount, 1);
    assert.match(r.text, /"\$numberLong":"1234567890123456789"/);
  });
});

describe('Redis', { skip: !REDIS && unproven('REDIS', 'Redis reads stay within 1000 elements') }, () => {
  const key = `${T}:list`;
  const cmd = (args) => c.api('/api/redis/cmd', { method: 'POST', body: { url: REDIS, args } });
  before(async () => {
    await cmd(['DEL', key]);
    for (let i = 0; i < 1500; i += 500) await cmd(['RPUSH', key, ...Array.from({ length: 500 }, (_, j) => `v${i + j}`)]);
  });
  after(async () => cmd(['DEL', key]));
  const z = `${T}:zset`;
  const named = 'limit'; // a key named like an option
  before(async () => {
    for (const k of [z, named]) {
      await cmd(['DEL', k]);
      for (let i = 0; i < 2000; i += 500) await cmd(['ZADD', k, ...Array.from({ length: 500 }, (_, j) => [String(i + j), `m${i + j}`]).flat()]);
    }
  });
  after(async () => {
    await cmd(['DEL', z]);
    await cmd(['DEL', named]);
  });
  const read = (command) => c.mcp('redis_read', { connection: 'r', command });

  it('reads a bounded range, and refuses a range too big to hold', async () => {
    const small = await read(['LRANGE', key, '0', '9']);
    assert.equal(small.error, false, small.text.slice(0, 300));
    assert.match(small.text, /v9/);
    assert.match((await read(['LRANGE', key, '0', '-1'])).text, /more than 1000/);
  });

  it('does not fetch a value too large to hold whole', async () => {
    const big = `${T}:big`;
    for (let i = 0; i < 3; i++) await cmd(['APPEND', big, 'x'.repeat(512 * 1024)]);
    try {
      assert.match((await read(['GET', big])).text, /more than 1048576/);
      const part = await read(['GETRANGE', big, '0', '9']);
      assert.equal(part.error, false, part.text.slice(0, 200));
    } finally {
      await cmd(['DEL', big]);
    }
  });

  it('cannot get past the bound with a negative count, a key named like an option, or a repeated option', async () => {
    for (const command of [
      ['ZRANGEBYSCORE', z, '-inf', '+inf', 'LIMIT', '0', '-1'],
      ['ZRANGEBYSCORE', z, '-inf', '+inf', 'LIMIT', '0', '5', 'LIMIT', '0', '99999'],
      ['ZRANGEBYSCORE', named, '-inf', '+inf'],
      ['ZRANGEBYSCORE', named, '0', '5', 'LIMIT', '0', '99999'],
      ['ZRANGE', z, '-inf', '+inf', 'BYSCORE'],
      ['ZRANGE', z, '0', '-1'],
    ]) {
      const r = await read(command);
      assert.match(r.text, /more than 1000/, `${command.join(' ')}: ${r.text.slice(0, 200)}`);
    }
    // SCAN's COUNT is cut to 1000 before it is sent: a unit test (server/data/redis/mod.rs) holds
    // that, since the assistant never sees what was sent
  });
});

describe('Kafka', { skip: !KAFKA && unproven('KAFKA', 'Kafka waits') }, () => {
  it('waits for a record without joining a group, and finds one sent just before with look-back', async () => {
    const topic = `${T}-topic`;
    const produce = (value) => c.api('/api/kafka/produce', { method: 'POST', body: { brokers: KAFKA, topic, key: 'k', value } });
    await produce('warm-up'); // the broker creates the topic on first use
    const waiting = c.mcp('watch', { source: 'kafka', connection: 'k', topic, contains: 'paid', timeout_seconds: 60 });
    await new Promise((r) => setTimeout(r, 1500));
    await produce('{"state":"created"}');
    await produce('{"state":"paid"}');
    const r = await waiting;
    assert.equal(r.json.found, true, r.text.slice(0, 300));
    const back = await c.mcp('watch', { source: 'kafka', connection: 'k', topic, contains: 'created', look_back_seconds: 120, timeout_seconds: 10 });
    assert.equal(back.json.found, true);
  });
});

describe('Pulsar', { skip: !PULSAR && unproven('PULSAR', 'Pulsar waits') }, () => {
  it('waits for a message on a subscription the broker drops afterwards', async () => {
    const topic = `persistent://public/default/${T}`;
    const waiting = c.mcp('watch', { source: 'pulsar', connection: 'p', topic, contains: 'shipped', timeout_seconds: 60 });
    await new Promise((r) => setTimeout(r, 3000));
    await c.api('/api/pulsar/produce', { method: 'POST', body: { conn: { serviceUrl: PULSAR, authType: 'none' }, topic, payload: 'order shipped' } });
    const r = await waiting;
    assert.equal(r.json.found, true, r.text.slice(0, 300));
  });
});

describe('AI: topics, and a message the user publishes', { skip: !(KAFKA && PULSAR) && unproven('KAFKA and CONDUIT_E2E_PULSAR', 'listing topics and publishing a prepared message') }, () => {
  it('lists the topics of a connection it may read, and opens a record for the user to publish', async () => {
    const topic = `${T}-ai`;
    await c.api('/api/kafka/produce', { method: 'POST', body: { brokers: KAFKA, topic, key: 'k', value: 'warm-up' } });
    const kt = await c.mcp('broker_topics', { system: 'kafka', connection: 'k' });
    assert.ok(kt.json?.topics?.includes(topic), kt.text);
    const pt = await c.mcp('broker_topics', { system: 'pulsar', connection: 'p' });
    assert.equal(pt.error, false, pt.text);
    assert.ok(Array.isArray(pt.json.topics));
    const browser = await launchBrowser();
    try {
      const page = await c.page(browser, { tab: 'Kafka' });
      const prep = await c.mcp('produce_prepare', { system: 'kafka', connection: 'k', topic, key: 'order-1', headers: { source: 'ai' }, value: '{"state":"paid"}', note: 'mark it paid' });
      assert.ok(prep.json?.id, prep.text);
      const kafka = page.getByRole('tabpanel', { name: 'Kafka' });
      await reveal(kafka);
      await kafka.getByText('Prepared by the AI assistant: mark it paid').waitFor({ timeout: 5000 });
      assert.equal(await kafka.getByLabel('Value').inputValue(), '{"state":"paid"}');
      await kafka.getByRole('button', { name: 'Publish', exact: true }).last().click();
      const r = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 30 });
      assert.equal(r.json.published, true, r.text);
      assert.equal(typeof r.json.offset, 'number');
    } finally {
      await browser.close();
    }
    const none = await c.mcp('produce_prepare', { system: 'kafka', connection: 'nope', topic, value: 'x' });
    assert.ok(none.error && /no saved kafka connection/.test(none.text), none.text);
  });
});

describe('AI: a query and Redis commands the user runs', { skip: !(PG && REDIS) && unproven('POSTGRES and CONDUIT_E2E_REDIS', 'running a prepared query and prepared Redis commands') }, () => {
  it('opens the query on its saved connection, and reads the rows of a connection it may read', async () => {
    const browser = await launchBrowser();
    try {
      const page = await c.page(browser, { tab: 'DB' });
      const prep = await c.mcp('db_prepare', { connection: 'pg', query: "select 41 + 1 as answer, 'ok' as word", note: 'check the sum' });
      assert.ok(prep.json?.id, prep.text);
      const db = page.getByRole('tabpanel', { name: 'DB' });
      await reveal(db);
      await db.getByText('Prepared by the AI assistant: check the sum').waitFor({ timeout: 5000 });
      // every query tab keeps its editor; the assistant's opens as the shown one
      assert.match(await db.locator('textarea[aria-label="Query"]:visible').inputValue(), /41 \+ 1/);
      await db.locator('button:visible', { hasText: /^Run$/ }).click();
      const r = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 30 });
      assert.equal(r.json.ok, true, r.text);
      assert.equal(r.json.rowCount, 1, r.text);
      // rows come as arrays under their columns: each name sent once
      assert.deepEqual(r.json.columns, ['answer', 'word'], r.text);
      assert.equal(Number(r.json.rows[0][0]), 42, r.text);
    } finally {
      await browser.close();
    }
    const none = await c.mcp('db_prepare', { connection: 'nope', query: 'select 1' });
    assert.ok(none.error && /no saved database connection/.test(none.text), none.text);
  });

  it('gives only whether it worked once the user takes AI can read away, an error included', async () => {
    const browser = await launchBrowser();
    try {
      const page = await c.page(browser, { tab: 'DB' });
      const db = page.getByRole('tabpanel', { name: 'DB' });
      // an error that would carry a value out: the user unticks AI can read before Run
      const prep = await c.mcp('db_prepare', { connection: 'pg', query: "select cast('s3cret-value' as int)", note: 'try it' });
      await reveal(db);
      await db.getByText('Prepared by the AI assistant: try it').waitFor({ timeout: 5000 });
      await db.getByText(/the rows \(pg is AI can read\)/).waitFor();
      await db.getByLabel('AI can read').uncheck();
      await db.getByText(/only whether it worked \(pg is not AI can read\)/).waitFor();
      await db.locator('button:visible', { hasText: /^Run$/ }).click();
      const r = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 30 });
      assert.deepEqual(r.json, { ok: false, read: false }, r.text);
      await db.getByLabel('AI can read').check();
    } finally {
      await browser.close();
    }
  });

  it('opens the commands in Redis Commands, and reads the replies of a connection it may read', async () => {
    const browser = await launchBrowser();
    try {
      const page = await c.page(browser, { tab: 'Redis' });
      const prep = await c.mcp('redis_prepare', { connection: 'r', commands: 'PING\nECHO ai-check-42', note: 'is it up' });
      assert.ok(prep.json?.id, prep.text);
      const redis = page.getByRole('tabpanel', { name: 'Redis' });
      await reveal(redis);
      await redis.getByText('Prepared by the AI assistant: is it up').waitFor({ timeout: 5000 });
      assert.equal(await redis.getByLabel('Commands', { exact: true }).inputValue(), 'PING\nECHO ai-check-42');
      await redis.getByRole('button', { name: 'Run', exact: true }).click();
      const r = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 30 });
      assert.equal(r.json.ok, true, r.text);
      assert.equal(r.json.failed, 0, r.text);
      assert.deepEqual(r.json.replies.map((x) => x.command.toUpperCase()), ['PING', 'ECHO'], r.text);
      assert.match(r.json.replies[1].reply, /ai-check-42/, r.text);
    } finally {
      await browser.close();
    }
    const none = await c.mcp('redis_prepare', { connection: 'nope', commands: 'PING' });
    assert.ok(none.error && /no saved Redis connection/.test(none.text), none.text);
  });
});
