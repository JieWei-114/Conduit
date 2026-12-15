// The Kafka and Pulsar panels against real brokers, each only when the environment names one (see
// e2e/README.md): reading without leaving a group behind, starting at an offset or a time, a topic
// created after connecting, records with no value, binary values and a header twice, consumer
// groups and their lag, a partitioned Pulsar topic listed, peeked and measured once, and the
// panels themselves (a second click before publishing where a slip would cost, a masked token,
// one filter).
//
//   CONDUIT_E2E_KAFKA     127.0.0.1:9094
//   CONDUIT_E2E_PULSAR    pulsar://127.0.0.1:6650

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { launchBrowser, service, startConduit } from './lib/conduit.mjs';
import { cleanUp, deleteKafkaGroups, deleteKafkaTopics, deletePulsarTopics } from './lib/brokers.mjs';

const KAFKA = service('KAFKA');
const PULSAR = service('PULSAR');
const ADMIN = PULSAR && PULSAR.replace(/^pulsar(\+ssl)?:\/\//, 'http://').replace(/:\d+$/, ':8080');
const T = `e2e_${process.pid}_${Date.now().toString(36)}`;
const unproven = (name, what) => `NOT VERIFIED: ${what} (set CONDUIT_E2E_${name} to run it)`;

let c;
let browser;
// what the tests create on the brokers, deleted at the end so runs leave nothing behind: only
// these names (all `e2e_<pid>_…`), never a group or topic someone else made on the same broker,
// such as the conduit-… groups of an installed Conduit connected to the sandbox
const made = { kafkaTopics: new Set(), kafkaGroups: new Set(), pulsarTopics: new Set() };
before(async () => {
  c = await startConduit();
  browser = await launchBrowser();
});
after(async () => {
  await cleanUp([
    ['browser', async () => browser?.close()],
    // stopped before the groups go: its readers are then no longer members
    ['Conduit', async () => c?.stop()],
    // each step runs even when one before it failed, so a busy group cannot strand the topics
    KAFKA && ['Kafka groups', () => deleteKafkaGroups(KAFKA, [...made.kafkaGroups])],
    KAFKA && ['Kafka topics', () => deleteKafkaTopics(KAFKA, [...made.kafkaTopics])],
    PULSAR && ['Pulsar topics', () => deletePulsarTopics(ADMIN, [...made.pulsarTopics])],
  ]);
});

/**
 * Open a panel's stream as the page does (the settings POSTed for a ticket, the stream opened by
 * it) and gather its events until `done(events)` says so or `ms` pass. Events: `{ event, data }`.
 */
async function stream(system, settings, done, ms = 20000) {
  const open = await c.api(`/api/${system}/consume-open`, { method: 'POST', body: settings });
  assert.ok(open.json?.ok, open.text);
  assert.ok(!JSON.stringify(open.json).includes('saslPass'), 'the ticket carried the settings back');
  const ctl = new AbortController();
  const events = [];
  const timer = setTimeout(() => ctl.abort(), ms);
  try {
    const r = await fetch(`${c.base}/api/${system}/consume?id=${open.json.id}`, { headers: { cookie: `conduit_session=${c.session}` }, signal: ctl.signal });
    const reader = r.body.getReader();
    const dec = new TextDecoder();
    let buf = '';
    for (;;) {
      const { value, done: end } = await reader.read();
      if (end) break;
      buf += dec.decode(value, { stream: true });
      let i;
      while ((i = buf.indexOf('\n\n')) >= 0) {
        const block = buf.slice(0, i);
        buf = buf.slice(i + 2);
        const event = /^event: ?(.*)$/m.exec(block)?.[1] ?? 'message';
        const data = block
          .split('\n')
          .filter((l) => l.startsWith('data:'))
          .map((l) => l.slice(5).replace(/^ /, ''))
          .join('\n');
        if (!data) continue;
        let parsed = data;
        try {
          parsed = JSON.parse(data);
        } catch {
          /* text */
        }
        events.push({ event, data: parsed });
        if (done(events)) {
          ctl.abort();
          return events;
        }
      }
    }
  } catch (e) {
    if (!ctl.signal.aborted) throw e;
  } finally {
    clearTimeout(timer);
  }
  return events;
}
const records = (events) => events.filter((e) => e.event === 'message').map((e) => e.data);
const until = async (check, ms = 15000) => {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await check()) return true;
    await new Promise((r) => setTimeout(r, 200));
  }
  return false;
};

describe('Kafka', { skip: !KAFKA && unproven('KAFKA', 'the Kafka panel against a broker') }, () => {
  const topic = `${T}-k`;
  const cfg = { brokers: KAFKA };
  made.kafkaTopics.add(topic);
  const produce = async (body) => {
    const r = await c.api('/api/kafka/produce', { method: 'POST', body: { ...cfg, topic, ...body } });
    assert.ok(r.json?.ok, `produce: ${r.text.slice(0, 300)}`);
    return r.json.result;
  };
  before(async () => {
    // a tombstone, binary bytes, a header twice and one with no value, on a chosen partition
    await produce({ key: 'a', value: 'first', partition: 0 });
    await produce({ key: 'a', value: null, partition: 0 });
    await produce({ key: 'b', value: '/wAQ', valueBase64: true, partition: 0, headers: [['trace', '1'], ['trace', '2'], ['gone', null]] });
  });

  it('reads from the earliest without joining a group, and leaves no group behind', async () => {
    // groups an older Conduit left on the sandbox are not this one's
    const names = async () => {
      const r = await c.api('/api/kafka/groups', { method: 'POST', body: cfg });
      assert.ok(r.json?.ok, r.text);
      return r.json.groups.map((g) => g.name);
    };
    const before = new Set(await names());
    const ev = await stream('kafka', { cfg, topic, start: 'earliest' }, (e) => records(e).length >= 3);
    const ready = ev.find((e) => e.event === 'ready')?.data ?? '';
    assert.match(ready, /no group, nothing committed/);
    const [first, tomb, bin] = records(ev);
    assert.equal(first.payload, 'first');
    assert.equal(tomb.payload, null, 'a tombstone has no value');
    assert.equal(bin.payloadEncoding, 'base64');
    assert.equal(bin.payload, '/wAQ');
    assert.deepEqual(bin.headers, [['trace', '1'], ['trace', '2'], ['gone', null]], 'both headers of one name, and a null one, as sent');
    // a group would show once its commit or its join reached the coordinator: give it time
    await new Promise((r) => setTimeout(r, 6000));
    const left = (await names()).filter((g) => !before.has(g));
    assert.deepEqual(left, [], 'reading left a group behind');
  });

  it('starts at a partition and offset, or at a time', async () => {
    const ev = await stream('kafka', { cfg, topic, start: 'offset', partition: 0, offset: 2 }, (e) => records(e).length >= 1);
    assert.equal(records(ev)[0].offset, 2);
    const from = Date.now();
    await new Promise((r) => setTimeout(r, 50));
    await produce({ key: 'c', value: 'after the mark', partition: 0 });
    const timed = await stream('kafka', { cfg, topic, start: 'time', at: from }, (e) => records(e).length >= 1);
    assert.equal(records(timed)[0].payload, 'after the mark', 'a time starts at the first record from then');
    // past the end: started at the end, and said so
    const past = await stream('kafka', { cfg, topic, start: 'offset', partition: 0, offset: 999999 }, (e) => e.some((x) => x.event === 'ready'));
    assert.match(past.find((e) => e.event === 'ready').data, /past the end/);
    // a named group resumes from its commits: a time or an offset is refused for it
    const refused = await stream('kafka', { cfg, topic, group: 'g', confirmJoin: true, start: 'time', at: from }, (e) => e.some((x) => x.event === 'error'));
    assert.match(refused.find((e) => e.event === 'error').data.error, /Clear the group name/);
  });

  it('reads a topic created after it connected, from its first record', async () => {
    const later = `${T}-later`;
    made.kafkaTopics.add(later);
    const events = [];
    const reading = stream('kafka', { cfg, topic: later }, (e) => {
      events.splice(0, events.length, ...e);
      return records(e).length >= 1;
    }, 30000);
    assert.ok(await until(() => events.some((e) => e.event === 'ready')), 'not ready');
    assert.match(events.find((e) => e.event === 'ready').data, /not available yet/);
    const r = await c.api('/api/kafka/produce', { method: 'POST', body: { ...cfg, topic: later, value: 'born' } });
    assert.ok(r.json?.ok, r.text);
    const got = await reading;
    assert.equal(records(got)[0]?.payload, 'born', JSON.stringify(got));
  });

  it('lists consumer groups and measures their lag without joining them', async () => {
    const group = `${T}-group`;
    made.kafkaGroups.add(group);
    // a group that read two records and committed them
    await stream('kafka', { cfg, topic, group, confirmJoin: true, commit: true, start: 'earliest' }, (e) => records(e).length >= 2, 30000);
    // auto-commit runs every few seconds; the group is then left
    assert.ok(
      await until(async () => {
        const lag = await c.api('/api/kafka/group-lag', { method: 'POST', body: { ...cfg, group, topics: [topic] } });
        return lag.json?.ok && lag.json.partitions.some((p) => p.committed != null);
      }, 20000),
      'the group never committed',
    );
    const groups = await c.api('/api/kafka/groups', { method: 'POST', body: cfg });
    const listed = groups.json.groups.find((g) => g.name === group);
    assert.ok(listed, JSON.stringify(groups.json.groups.map((g) => g.name)));
    // with no live members its topics are the ones it committed on, not none
    assert.deepEqual(listed.topics, [topic], JSON.stringify(listed));
    assert.equal(listed.topicsFrom, 'committed');
    const lag = await c.api('/api/kafka/group-lag', { method: 'POST', body: { ...cfg, group, topics: [topic] } });
    const p0 = lag.json.partitions.find((p) => p.topic === topic && p.partition === 0);
    assert.equal(p0.lag, p0.high - p0.committed, JSON.stringify(p0));
    assert.equal(lag.json.totalLag, lag.json.partitions.reduce((n, p) => n + p.lag, 0));
    // measuring it did not join it: no member appeared
    const after = await c.api('/api/kafka/groups', { method: 'POST', body: cfg });
    assert.equal(after.json.groups.find((g) => g.name === group).members.length, 0);
  });

  it('in the panel: a start at an offset, the groups view, and a second click before publishing to production', async () => {
    await c.seed({
      'conduit.kafka.conns.v1': [{ name: 'prod-orders', brokers: KAFKA }],
      'conduit.kafka.conn.v1': { brokers: KAFKA },
      'conduit.kafka.tabs.v1': { tabs: [{ id: 1, topic, fromBeginning: true }], activeId: 1 },
    });
    const page = await c.page(browser, { tab: 'Kafka' });
    const panel = page.getByRole('tabpanel', { name: 'Kafka' });
    // a tab saved with "From beginning" starts at the earliest
    assert.equal(await panel.getByLabel('Start at').inputValue(), 'earliest');
    await panel.getByLabel('Start at').selectOption('offset');
    await panel.getByLabel('Partition to start in').fill('0');
    await panel.getByLabel('Offset to start at').fill('2');
    await panel.getByRole('button', { name: 'Connect', exact: true }).click();
    await panel.getByText(/partition 0 from offset 2/).waitFor({ timeout: 20000 });
    await panel.locator('.feed-item', { hasText: 'offset 2' }).first().waitFor({ timeout: 20000 });
    assert.equal(await panel.locator('.feed-item', { hasText: 'offset 0' }).count(), 0, 'read before the offset asked for');
    // a filter nothing matches says so instead of leaving the feed blank
    await panel.getByLabel('Filter records').fill('nothing-has-this');
    await panel.getByText('No records match').waitFor();
    await panel.getByLabel('Filter records').fill('');
    await panel.getByRole('button', { name: 'Disconnect' }).click();
    // the background-streaming hint is for a live tab only
    assert.equal(await panel.getByText('Other tabs keep streaming in the background.').count(), 0);
    // connecting again from another offset is a session of its own: the old records are gone
    await panel.getByLabel('Offset to start at').fill('3');
    await panel.getByRole('button', { name: 'Connect', exact: true }).click();
    await panel.getByText(/partition 0 from offset 3/).waitFor({ timeout: 20000 });
    await panel.locator('.feed-item', { hasText: 'offset 3' }).first().waitFor({ timeout: 20000 });
    assert.equal(await panel.locator('.feed-item', { hasText: 'offset 2 ' }).count(), 0, 'records of the earlier session were kept');
    await panel.getByRole('button', { name: 'Disconnect' }).click();

    await panel.getByRole('tab', { name: 'Groups' }).click();
    await panel.getByRole('button', { name: 'Load groups' }).click();
    await panel.getByRole('cell', { name: `${T}-group`, exact: true }).waitFor({ timeout: 20000 });
    // its TOPICS cell names what it committed on, though it has no members
    await panel.getByRole('row', { name: new RegExp(`${T}-group`) }).getByText(topic).waitFor();
    await panel.getByRole('row', { name: new RegExp(`${T}-group`) }).getByRole('button', { name: 'Lag' }).click();
    await panel.getByText(/total \d+/).waitFor({ timeout: 20000 });
    // another tab, then back: the groups and the lag are still the connection's
    await panel.getByRole('tab', { name: 'Consume' }).click();
    await panel.getByRole('tab', { name: 'Groups' }).click();
    assert.equal(await panel.getByText('No groups loaded yet').count(), 0);
    await panel.getByText(new RegExp(`Lag of ${T}-group`)).waitFor();

    // the saved connection's name says production: Publish asks twice
    await panel.getByLabel('Saved connections').selectOption('prod-orders');
    await panel.getByRole('tab', { name: 'Publish' }).click();
    // a header line without a colon blocks Publish instead of being left out
    await panel.getByLabel('Headers').fill('trace-id: 1\nbroken');
    await panel.getByText('Header line 2 has no colon: write it as name: value.').first().waitFor();
    assert.ok(await panel.getByRole('button', { name: 'Publish', exact: true }).isDisabled());
    await panel.getByLabel('Headers').fill('trace-id: 1');
    // a long value shows its start and opens whole in a dialog, as a DB cell does
    await panel.getByLabel('Value').fill(`checked twice ${'x'.repeat(20000)}`);
    await panel.getByRole('button', { name: 'Publish', exact: true }).click();
    const confirm = panel.getByRole('button', { name: `Click again to publish on ${KAFKA}` });
    await confirm.waitFor();
    assert.equal(await panel.getByText(/Published · partition/).count(), 0, 'published on the first click');
    await page.waitForTimeout(700);
    await confirm.click();
    await panel.getByText(/Published · partition/).waitFor({ timeout: 20000 });
    // deleting the saved connection asks twice too
    await panel.getByRole('button', { name: 'Delete', exact: true }).click();
    await panel.getByRole('button', { name: 'Click again to delete' }).waitFor();
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });
});

describe('Pulsar', { skip: !PULSAR && unproven('PULSAR', 'the Pulsar panel against a broker') }, () => {
  const conn = { serviceUrl: PULSAR, authType: 'none', token: 'stale-token-from-before' };
  const admin = { adminUrl: ADMIN, authType: 'none', token: 'stale-token-from-before' };

  it('streams by a ticket, a binary payload included', async () => {
    const topic = `persistent://public/default/${T}-p`;
    made.pulsarTopics.add(topic);
    const events = [];
    const reading = stream('pulsar', { conn, topic }, (e) => {
      events.splice(0, events.length, ...e);
      return records(e).length >= 2;
    });
    assert.ok(await until(() => events.some((e) => e.event === 'ready')), 'not ready');
    const pub = async (body) => {
      const r = await c.api('/api/pulsar/produce', { method: 'POST', body: { conn, topic: ` ${topic} `, ...body } });
      assert.ok(r.json?.ok, r.text);
    };
    await pub({ payload: 'hello' });
    await pub({ payload: '/wAQ', payloadBase64: true });
    const got = records(await reading);
    assert.equal(got[0].payload, 'hello');
    assert.equal(got[1].payloadEncoding, 'base64');
    assert.equal(got[1].payload, '/wAQ');
  });

  it('lists, peeks and measures a partitioned topic once, by its own name', async () => {
    const name = `${T}-parts`;
    const topic = `persistent://public/default/${name}`;
    made.pulsarTopics.add(topic);
    const created = await fetch(`${ADMIN}/admin/v2/persistent/public/default/${name}/partitions`, { method: 'PUT', headers: { 'content-type': 'application/json' }, body: '3' });
    assert.ok(created.ok, `could not make the topic: ${created.status}`);
    for (let i = 0; i < 6; i++) {
      const r = await c.api('/api/pulsar/produce', { method: 'POST', body: { conn, topic, payload: `m${i}`, key: `k${i}` } });
      assert.ok(r.json?.ok, r.text);
    }
    // a subscription so the parts exist with a backlog
    const listed = await c.api('/api/pulsar/topics', { method: 'POST', body: { ...admin, tenant: 'public', namespace: 'default' } });
    assert.ok(listed.json?.ok, listed.text);
    assert.ok(listed.json.topics.includes(topic), listed.text);
    assert.ok(listed.json.partitioned.includes(topic));
    assert.ok(!listed.json.topics.some((t) => t.startsWith(`${topic}-partition-`)), 'its parts were listed as topics');
    const stats = await c.api('/api/pulsar/stats', { method: 'POST', body: { ...admin, topic } });
    assert.ok(stats.json?.ok, stats.text);
    assert.equal(stats.json.partitions, 3);
    const subs = await c.api('/api/pulsar/subs', { method: 'POST', body: { ...admin, topic } });
    assert.ok(subs.json?.ok, subs.text);
    const peek = await c.api('/api/pulsar/peek', { method: 'POST', body: { ...admin, topic, position: 'earliest', count: 6 } });
    assert.ok(peek.json?.ok, peek.text);
    assert.equal(peek.json.messages.length, 6, peek.text);
    assert.ok(peek.json.messages.every((m) => typeof m.partition === 'number'));
    assert.deepEqual(peek.json.messages.map((m) => m.payload).sort(), ['m0', 'm1', 'm2', 'm3', 'm4', 'm5']);
  });

  it('in the panel: a masked token, a blank new tab, one filter, and a bad delay said before sending', async () => {
    await c.seed({
      'conduit.pulsar.last.v1': { name: '', serviceUrl: PULSAR, authType: 'token', token: 'eyJTOKEN-NOT-ON-SCREEN' },
      'conduit.pulsar.adminUrl.v1': ADMIN,
      // a tab saved by an older Conduit, its topic only the prefix
      'conduit.pulsar.tabs.v1': { tabs: [{ id: 1, topic: 'persistent://public/default/', subscription: '', subType: 'Exclusive', position: 'latest', filter: '' }], activeId: 1 },
    });
    const page = await c.page(browser, { tab: 'Pulsar' });
    const panel = page.getByRole('tabpanel', { name: 'Pulsar' });
    const token = panel.getByLabel('Token');
    assert.match((await token.getAttribute('class')) ?? '', /masked/, 'the token shows on screen');
    assert.equal(await panel.getByLabel('Topic').inputValue(), '', 'the prefix alone counts as a topic');
    assert.ok(await panel.getByRole('button', { name: 'Connect', exact: true }).isDisabled());
    assert.equal(await panel.getByLabel('Live filter').count(), 0, 'two filters');
    await panel.getByLabel('Topic').fill(`persistent://public/default/${T}-ui`);
    await panel.getByRole('tab', { name: 'Publish' }).click();
    await panel.getByLabel('Deliver after (ms)').fill('soon');
    await panel.getByText('Deliver after is a whole number of milliseconds, or blank.').first().waitFor();
    assert.ok(await panel.getByRole('button', { name: 'Publish', exact: true }).isDisabled());
    await panel.getByLabel('Deliver after (ms)').fill('');
    // a properties line without a colon is flagged, never silently dropped
    await panel.getByLabel('Properties').fill('source: conduit\nno colon here');
    await panel.getByText('Properties line 2 has no colon: write it as name: value.').first().waitFor();
    assert.ok(await panel.getByRole('button', { name: 'Publish', exact: true }).isDisabled());
    // a service URL without its scheme is said as it is typed
    await panel.getByLabel('Service URL').fill('notaurl');
    await panel.getByText(/A service URL starts with/).waitFor();
    await panel.getByLabel('Service URL').fill(PULSAR);
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });

  it('peeks fewer messages than asked without an error, with their properties, a long one opened whole', async () => {
    const topic = `persistent://public/default/${T}-few`;
    made.pulsarTopics.add(topic);
    const long = `long ${'y'.repeat(6000)}`;
    const r = await c.api('/api/pulsar/produce', { method: 'POST', body: { conn, topic, payload: long, properties: { trace: 't-1' } } });
    assert.ok(r.json?.ok, r.text);
    // the API: one message where five were asked is all there is, said as a note, not a failure
    const peek = await c.api('/api/pulsar/peek', { method: 'POST', body: { ...admin, topic, position: 'latest', count: 5 } });
    assert.ok(peek.json?.ok, peek.text);
    assert.equal(peek.json.messages.length, 1);
    assert.equal(peek.json.messages[0].properties.trace, 't-1', 'peek lacks the properties Consume shows');
    assert.equal(peek.json.warning, null);
    assert.match(peek.json.note, /Only 1 message is retained, fewer than the 5 asked/);
    assert.ok(!peek.text.includes('Stacktrace'), peek.text.slice(0, 300));

    await c.seed({
      'conduit.pulsar.last.v1': { name: '', serviceUrl: PULSAR, authType: 'none' },
      'conduit.pulsar.adminUrl.v1': ADMIN,
      'conduit.pulsar.tabs.v1': { tabs: [{ id: 1, topic }], activeId: 1 },
    });
    const page = await c.page(browser, { tab: 'Pulsar' });
    const panel = page.getByRole('tabpanel', { name: 'Pulsar' });
    await panel.getByRole('tab', { name: 'Peek' }).click();
    await panel.getByRole('button', { name: 'Peek', exact: true }).click();
    await panel.getByText(/Only 1 message is retained/).waitFor({ timeout: 20000 });
    await panel.getByText('1 message peeked', { exact: true }).waitFor();
    await panel.getByText(/"trace":"t-1"/).waitFor();
    // the start of the value, and the whole of it in a dialog with Copy
    assert.equal(await panel.locator('.feed-item').getByText(long, { exact: true }).count(), 0, 'the long value was shown whole');
    await panel.getByRole('button', { name: /Show all/ }).click();
    const dialog = page.getByRole('dialog', { name: 'Message value' });
    await dialog.getByText(long, { exact: true }).waitFor();
    // on top of the page, not clipped inside the feed row it was opened from
    const box = await dialog.boundingBox();
    const onTop = await page.evaluate(({ x, y }) => !!document.elementFromPoint(x, y)?.closest('[role="dialog"]'), { x: box.x + box.width / 2, y: box.y + 20 });
    assert.ok(onTop, 'the value dialog is hidden behind or clipped by the page');
    await page.keyboard.press('Escape');
    await dialog.waitFor({ state: 'detached' });
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });
});

describe('a refused broker port', () => {
  // a port nothing listens on: bound and released, so it refuses
  const refusedPort = async () => {
    const net = await import('node:net');
    const s = net.createServer();
    await new Promise((r) => s.listen(0, '127.0.0.1', r));
    const port = s.address().port;
    await new Promise((r) => s.close(r));
    return port;
  };

  it('fails at once with the probe’s diagnosis, Kafka and Pulsar alike', async () => {
    const port = await refusedPort();
    for (const [path, body] of [
      ['/api/kafka/topics', { brokers: `127.0.0.1:${port}` }],
      ['/api/pulsar/produce', { conn: { serviceUrl: `pulsar://127.0.0.1:${port}`, authType: 'none' }, topic: 'persistent://public/default/x', payload: 'x' }],
    ]) {
      const began = Date.now();
      const r = await c.api(path, { method: 'POST', body });
      const took = Date.now() - began;
      assert.equal(r.json?.ok, false, r.text);
      assert.ok(took < 5000, `${path} took ${took} ms on a refused port`);
      assert.match(r.json.error, /refused the connection/, r.json.error);
      assert.match(r.json.detail.probe.tcp.error, /connection refused/);
      assert.ok(!r.json.detail.hints.some((h) => /unreachable/.test(h)), JSON.stringify(r.json.detail.hints));
    }
  });

  it('says a Pulsar service URL needs pulsar:// or pulsar+ssl://', async () => {
    const r = await c.api('/api/pulsar/produce', { method: 'POST', body: { conn: { serviceUrl: 'notaurl', authType: 'none' }, topic: 't', payload: 'x' } });
    assert.equal(r.json?.ok, false);
    assert.match(r.json.error, /pulsar:\/\/ or pulsar\+ssl:\/\//, r.json.error);
  });
});
