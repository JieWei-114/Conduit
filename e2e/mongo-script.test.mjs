// mongosh scripts in the DB panel: what a script reads and writes, the question before each write,
// and what is left when it stops. Needs a throwaway MongoDB:
//   CONDUIT_E2E_MONGO     mongodb://127.0.0.1:27020/test?directConnection=true

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { launchBrowser, service, shot, startConduit, until, unproven } from './lib/conduit.mjs';

const MONGO = service('MONGO');
const T = `e2e_script_${process.pid}`;
let seq = 0;

describe('mongosh scripts', { skip: !MONGO && unproven('MONGO', 'mongosh scripts') }, () => {
  let c;
  let browser;
  const post = (path, body) => c.api(path, { method: 'POST', body }).then((r) => r.json);
  const q = (query) => post('/api/db/query', { driver: 'mongodb', url: MONGO, query: JSON.stringify(query) });
  /** Run a script, answering each question with `answer` (a word, or a function of it). */
  const script = async (query, answer = 'once', extra = {}) => {
    const id = `e2e-${process.pid}-${++seq}`;
    const asks = [];
    let r = await post('/api/db/script', { id, url: MONGO, query, timeoutS: 20, ...extra });
    while (r.ask) {
      asks.push(r.ask);
      r = await post('/api/db/script/answer', { id, ask: r.ask.ask, answer: typeof answer === 'function' ? answer(r.ask) : answer });
    }
    return { ...r, asks, out: r.script?.output ?? [] };
  };
  const rows = async (coll, filter = {}) => (await q({ collection: coll, filter, sort: { _id: 1 } })).rows;

  before(async () => {
    c = await startConduit();
    browser = await launchBrowser();
  });
  after(async () => {
    const { rows: all } = await q({ command: { listCollections: 1, nameOnly: true } });
    for (const { name } of all[0].cursor.firstBatch) if (name.startsWith(T)) await q({ command: { drop: name } });
    await browser?.close();
    await c?.stop();
  });

  // the script that brought this about: read, upsert, read back what was just written, use its id
  const SEED = (name) => `
const p = db.${T}_platform.findOne({ platformId: "50" }, { _id: 1 });
if (!p) throw new Error("no platform 50");
const now = new Date();
db.${T}_process.updateOne(
  { platformId: p._id, name: "${name}" },
  { $setOnInsert: { steps: [], stepsVersion: 1, createdAt: now } },
  { upsert: true }
);
const proc = db.${T}_process.findOne({ platformId: p._id, name: "${name}" });
db.${T}_type.updateOne(
  { platformId: p._id, name: "${name}" },
  { $setOnInsert: { process: proc._id, createdAt: now } },
  { upsert: true }
);
printjson(proc);`;

  it('asks before each write, uses what it wrote, and changes nothing the second time', async () => {
    await q({ command: { insert: `${T}_platform`, documents: [{ platformId: '50' }] } });
    const first = await script(SEED('A'));
    assert.equal(first.ok, true, JSON.stringify(first));
    assert.deepEqual(first.asks.map((a) => [a.what, a.on, a.matches]), [['updateOne', `${T}_process`, 0], ['updateOne', `${T}_type`, 0]]);
    assert.match(first.asks[0].note, /inserts a new document/);
    const [proc] = await rows(`${T}_process`);
    const [type] = await rows(`${T}_type`);
    assert.deepEqual(type.process, proc._id, 'the second write holds the id the first one made');
    // the question showed the command as sent, the real id in it
    assert.deepEqual(first.asks[1].command.updates[0].u.$setOnInsert.process, proc._id);
    assert.match(first.out[0], new RegExp(`ObjectId\\('${proc._id.$oid}'\\)`));
    assert.ok(proc.createdAt.$date, 'a Date stays a date');

    const again = await script(SEED('A'));
    assert.match(again.asks[0].note, /already there, so nothing changes/);
    assert.deepEqual(await rows(`${T}_process`), [proc]);
  });

  it('writes nothing more once stopped, whatever the script catches', async () => {
    const C = `${T}_stop`;
    const r = await script(
      `for (let i = 0; i < 5; i++) { try { db.${C}.insertOne({ _id: i }) } catch (e) { print('caught') } }`,
      (a) => (a.ask < 3 ? 'once' : 'stop'),
    );
    assert.equal(r.cancelled, true);
    assert.equal(r.asks.length, 3);
    assert.match(r.error, /Stopped at insertOne on .*, which was not run/);
    assert.deepEqual((await rows(C)).map((d) => d._id), [0, 1]);
    assert.deepEqual(r.script.steps.map((s) => s.state), ['done', 'done', 'refused']);
  });

  it('takes a yes to every one of a kind for that kind and collection alone', async () => {
    const C = `${T}_every`;
    const r = await script(
      `for (let i = 0; i < 20; i++) db.${C}.insertOne({ _id: i });
       db.${C}_b.insertOne({ _id: 1 });
       db.${C}.deleteMany({ _id: { $lt: 5 } });
       db.${C}.deleteMany({});`,
      (a) => (a.every ? 'every' : a.matches === 5 ? 'once' : 'stop'),
    );
    assert.deepEqual(r.asks.map((a) => [a.what, a.on, a.every]), [['insertOne', C, true], ['insertOne', `${C}_b`, true], ['deleteMany', C, false], ['deleteMany', C, false]]);
    assert.match(r.asks[3].note, /15 documents match: all are deleted/);
    assert.equal((await rows(C)).length, 15, 'emptying the collection was asked about apart');
  });

  it('is not talked past the question, and counts as the write would', async () => {
    const C = `${T}_past`;
    await q({ command: { insert: C, documents: [{ _id: 1, name: 'Bob' }, { _id: 2, name: 'Ann' }] } });
    // nested as deep as the way in allows, where a second reading once failed and let it by
    for (const depth of [100, 115, 118, 119, 120, 121, 122, 123, 124, 125, 126]) {
      const r = await script(`let d = UUID(); for (let i = 0; i < ${depth}; i++) d = [d];\ndb.runCommand({ delete: '${C}', deletes: [{ q: {}, limit: 0 }], comment: d })`, 'stop');
      assert.ok(r.asks.length === 1 || !r.ok, `depth ${depth}`);
      assert.equal((await rows(C)).length, 2, `depth ${depth} wrote unasked`);
    }
    const byCase = await script(`db.${C}.remove({ name: 'bob' }, { collation: { locale: 'en', strength: 1 } })`, 'stop');
    assert.equal(byCase.asks[0].matches, 1);
    assert.ok(byCase.asks[0].command.deletes[0].collation);
    const removed = await script(`db.runCommand({ findAndModify: '${C}', query: { _id: 1 }, remove: 1 })`, 'stop');
    assert.equal(removed.asks[0].what, 'findOneAndDelete');
    const far = await script(`db.getSiblingDB('${T}_db').c.insertOne({ a: 1 })`, 'stop');
    assert.deepEqual([far.asks[0].db, far.asks[0].on], [`${T}_db`, `${T}_db.c`]);
    // a failed write is not one that was done
    const failed = await script(`try { db.${C}.insertOne({ _id: 1 }) } catch (e) {}\ndb.${C}.insertOne({ _id: 3 })`);
    assert.equal(failed.asks[1].writes, 0);
    assert.equal(failed.wrote, 'Script finished: 0 reads, 1 write, 1 write failed');
    // a regular expression comes back as it was stored
    await q({ command: { insert: C, documents: [{ _id: 9, a: { $regularExpression: { pattern: '(?i)a/b', options: 'x' } }, b: { $regularExpression: { pattern: 'a/b', options: 'i' } } }] } });
    const [stored] = await rows(C, { _id: 9 });
    await script(`const x = db.${C}.findOne({ _id: 9 }); db.${C}.replaceOne({ _id: 9 }, x)`);
    assert.deepEqual(await rows(C, { _id: 9 }), [stored]);
  });

  it('ignores a late answer to an earlier question', async () => {
    const id = `late-${process.pid}`;
    const C = `${T}_late`;
    const first = await post('/api/db/script', { id, url: MONGO, query: `db.${C}.insertOne({ _id: 1 }); db.${C}.drop()`, timeoutS: 20 });
    const second = await post('/api/db/script/answer', { id, ask: first.ask.ask, answer: 'once' });
    assert.equal(second.ask.what, 'drop');
    const late = post('/api/db/script/answer', { id, ask: first.ask.ask, answer: 'once' });
    await new Promise((r) => setTimeout(r, 300));
    assert.equal((await rows(C)).length, 1, 'the first yes does not drop the collection');
    await post('/api/db/cancel', { id });
    assert.equal((await late).cancelled, true);
    assert.equal((await rows(C)).length, 1);
  });

  it('keeps each value its type, reads past one batch, and gives the last value as rows', async () => {
    const C = `${T}_types`;
    const r = await script(
      `const u = UUID();
       db.${C}.insertOne({ _id: ObjectId('65a1b2c3d4e5f60718293a4b'), i: 5, d: 1.5, big: 3000000000, dd: Double(5), l: NumberLong('9007199254740993'),
         dec: NumberDecimal('1.10'), at: ISODate('2024-01-02T03:04:05Z'), re: /a.b/i, u, ts: Timestamp(1, 2), n: null, list: [1, { a: 'x' }] });
       const x = db.${C}.findOne();
       db.${C}.replaceOne({ _id: x._id }, x);
       db.${C}.aggregate([{ $project: { _id: 0, t: { $map: { input: { $objectToArray: '$$ROOT' }, in: { $concat: ['$$this.k', ':', { $type: '$$this.v' }] } } } } }]).next().t.join(' ')`,
    );
    assert.equal(r.ok, true, JSON.stringify(r));
    assert.equal(r.out.at(-1), '_id:objectId i:int d:double big:double dd:int l:long dec:decimal at:date re:regex u:binData ts:timestamp n:null list:array');
    const l = (await rows(C))[0].l;
    assert.deepEqual(l, { $numberLong: '9007199254740993' }, 'a long past 2^53 keeps every digit');

    const M = `${T}_many`;
    const many = await script(
      `db.${M}.insertMany(Array.from({ length: 1200 }, (_, i) => ({ _id: i, even: i % 2 === 0 })));
       let n = 0; db.${M}.find().forEach(() => { n++ });
       print(n, db.${M}.countDocuments({ even: true }), db.${M}.find().sort({ _id: -1 }).limit(1).toArray()[0]._id, db.${M}.distinct('even').length);
       db.getCollection('${M}').find({}, { even: 0 }).sort({ _id: 1 })`,
    );
    assert.equal(many.out[0], '1200 600 1199 2');
    assert.equal(many.rows.length, 500);
    assert.equal(many.truncated, true);
    assert.deepEqual(many.rows[1], { _id: 1 });
  });

  it('gives a server error to the script, and says what was written before one it does not catch', async () => {
    const C = `${T}_err`;
    const r = await script(
      `db.${C}.insertOne({ _id: 1 });
       try { db.${C}.insertOne({ _id: 1 }) } catch (e) { print(e.code) }
       db.${C}.find({ $bad: 1 }).toArray();`,
    );
    assert.deepEqual(r.out, ['11000']);
    assert.equal(r.ok, false);
    assert.equal(r.detail.kind, 'database', JSON.stringify(r.detail));
    assert.match(r.error, /unknown top level operator/);
    assert.match(JSON.stringify(r.detail.hints), /Line 3 of the script/);
    assert.deepEqual(r.script.steps.map((s) => s.state), ['done', 'failed', 'failed']);
  });

  it('asks about $out and an unknown command, and stops a slow read in time', async () => {
    const C = `${T}_types`;
    const out = await script(`db.${C}.aggregate([{ $match: {} }, { $out: '${T}_out' }])`, 'stop');
    assert.equal(out.asks[0].what, 'aggregate with $out or $merge');
    assert.deepEqual(await rows(`${T}_out`), []);
    assert.equal((await script(`db.runCommand({ fooBar: 1 })`, 'stop')).asks.length, 1);
    const at = Date.now();
    const slow = await script('sleep(60000)', 'once', { timeoutS: 1 });
    assert.equal(slow.detail.kind, 'timeout');
    assert.ok(Date.now() - at < 5000);
  });

  it('is refused where the assistant reads, and where a query is JSON', async () => {
    const r = await post('/api/db/query', { driver: 'mongodb', url: MONGO, query: `db.${T}_x.drop()` });
    assert.equal(r.ok, false);
    assert.match(r.error, /runs only from the DB panel/);
  });

  it('runs in the window: a pasted URL loses its quote, each write is asked, the steps are listed', async () => {
    await c.seed({ 'conduit.db.tabs.v1': { tabs: [{ id: 1, form: { driver: 'mongodb', url: '', query: '' } }], activeId: 1 }, 'conduit.db.conns.v1': [] });
    const page = await c.page(browser, { tab: 'DB' });
    const db = page.getByRole('tabpanel', { name: 'DB' });
    const url = db.getByLabel('Connection URL');
    await url.fill(`${MONGO}"`);
    const box = db.locator('textarea[aria-label="Query"]:visible');
    await box.fill(SEED('W'));
    assert.equal(await url.inputValue(), MONGO);
    await db.getByText('each write waits for your yes').waitFor();
    await db.getByRole('button', { name: 'Run', exact: true }).click();
    const ask = page.getByRole('alertdialog');
    await ask.getByText(`The script wants to run updateOne on ${T}_process`).waitFor();
    await page.waitForTimeout(400);
    await shot(page, 'mongo-script-ask');
    // Enter pressed by habit, or a click beside the dialog, does not write; the focus is on Stop
    assert.equal(await page.evaluate(() => document.activeElement.textContent), 'Stop the script');
    await page.mouse.click(5, 5);
    assert.equal(await ask.count(), 1);
    await ask.getByRole('button', { name: 'Run it' }).click();
    await ask.getByText(`The script wants to run updateOne on ${T}_type`).waitFor();
    await ask.getByRole('button', { name: 'Run it' }).click();
    await db.getByText('Script finished: 2 reads, 2 writes').waitFor();
    assert.equal(await db.locator('.script-steps tr').count(), 4);
    assert.match(await db.locator('.script-out').textContent(), /name: 'W'/);
    await shot(page, 'mongo-script-done');

    await box.fill(`db.${T}_type.deleteMany({})`);
    await db.getByRole('button', { name: 'Run', exact: true }).click();
    await ask.getByText('all are deleted').waitFor();
    assert.equal(await ask.getByRole('button', { name: /every/ }).count(), 0);
    await page.keyboard.press('Escape');
    await db.getByText(`Stopped at deleteMany on ${T}_type, which was not run.`).waitFor();
    assert.ok((await rows(`${T}_type`)).length >= 2);

    // a tab closed at a question ends its script without writing
    await box.fill(`db.${T}_closed.insertOne({ a: 1 })`);
    await db.getByRole('button', { name: 'Run', exact: true }).click();
    await ask.waitFor();
    await page.reload();
    await until(async () => (await rows(`${T}_closed`)).length === 0);
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });
});
