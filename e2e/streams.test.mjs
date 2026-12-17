// Many streams open at once, across panels, and the window still answers. A browser keeps at most
// six HTTP/1.1 connections to one host; when each stream held one (an EventSource, a streamed
// fetch), a few open streams left a DB query on "Running query…", a store save failing and an
// "AI can read" box unsaved. Every stream now rides the window's one WebSocket (`/api/streams`).

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { launchBrowser, service, startConduit, tempDir } from './lib/conduit.mjs';

const dir = tempDir('conduit-e2e-streams');
const files = Array.from({ length: 6 }, (_, i) => join(dir, `s${i}.log`));
const PG = service('POSTGRES');
// a database that answers at once (a real one when named, else a port nobody listens on): the
// point is that the query is sent at all, not stuck behind the streams
const DB_URL = PG ?? 'postgres://u:p@127.0.0.1:1/none';

let c;
let browser;
before(async () => {
  files.forEach((f, i) => writeFileSync(f, `2026-12-14T10:00:0${i}Z INFO source ${i} started\n`));
  c = await startConduit();
  browser = await launchBrowser();
  await c.seed({
    'conduit.logs.sources.v1': [
      ...files.map((path, i) => ({ name: `s${i}`, kind: 'file', path, back: '50', command: '', params: {} })),
      { name: 'ticker', kind: 'command', path: '', back: '50', command: 'tick', params: {} },
    ],
    'conduit.commands.v1': [{ name: 'tick', command: 'echo tick started; sleep 120', cwd: '', mode: 'stream', description: '', timeoutSecs: '300', changes: false }],
    'conduit.db.conns.v1': [{ name: 'many', driver: 'postgres', url: DB_URL }],
  });
});
after(async () => {
  await browser?.close();
  await c?.stop();
});

/** The channels open on the page's streams socket right now, by path. */
function trackChannels(page) {
  const open = new Map();
  page.on('websocket', (ws) => {
    if (!ws.url().endsWith('/api/streams')) return;
    ws.on('framesent', (f) => {
      try {
        const m = JSON.parse(f.payload);
        if (m.op === 'open') open.set(m.ch, m.path.split('?')[0]);
        if (m.op === 'close') open.delete(m.ch);
      } catch {
        /* not a control frame */
      }
    });
    ws.on('framereceived', (f) => {
      if (typeof f.payload !== 'string') return;
      try {
        const m = JSON.parse(f.payload);
        if (m.t === 'end' || m.t === 'fail' || (m.t === 'head' && m.status !== 200)) open.delete(m.ch);
      } catch {
        /* not a control frame */
      }
    });
    ws.on('close', () => open.clear());
  });
  return open;
}

describe('Streams', () => {
  it('keeps DB queries, saves and "AI can read" answering with more than eight streams open', async () => {
    // every stream the page opens, and any request that held an HTTP connection for one
    const STREAMS = ['/api/ai/events', '/api/ai-panel/events', '/api/logs/file', '/api/logs/pod', '/api/logs/sls', '/api/commands/stream', '/api/webhook/stream', '/api/redis/subscribe', '/api/kafka/consume', '/api/pulsar/consume', '/api/deploy/k8s/watch', '/api/sse/proxy'];
    const held = [];
    let channels;
    const page = await c.page(browser, {
      tab: 'Logs',
      watch: (p) => {
        channels = trackChannels(p);
        p.on('request', (q) => (q.resourceType() === 'eventsource' || STREAMS.includes(new URL(q.url()).pathname)) && held.push(q.url()));
      },
    });

    const logs = page.getByRole('tabpanel', { name: 'Logs' });
    for (const name of [...files.map((_, i) => `s${i}`), 'ticker']) {
      await logs.getByLabel('Saved sources').selectOption(name);
      await logs.getByRole('button', { name: 'Open', exact: true }).click();
    }
    const lines = logs.getByRole('log', { name: 'Log lines' });
    await lines.getByText('tick started').waitFor({ timeout: 10000 });
    // the Webhook panel streams the calls it captures as long as it is open
    await page.getByRole('tab', { name: 'Webhook', exact: true }).click();
    const until = async (ok, what) => {
      const end = Date.now() + 10000;
      while (!ok() && Date.now() < end) await page.waitForTimeout(100);
      assert.ok(ok(), what);
    };
    await until(() => channels.size >= 9, `streams open at once: ${[...channels.values()].join(', ')}`);
    const paths = [...channels.values()];
    for (const p of ['/api/ai/events', '/api/logs/file', '/api/commands/stream', '/api/webhook/stream']) assert.ok(paths.includes(p), `${p} is not open: ${paths.join(', ')}`);

    // a DB query runs and answers while all of them stay open
    await page.getByRole('tab', { name: 'DB', exact: true }).click();
    const db = page.getByRole('tabpanel', { name: 'DB' });
    await db.getByLabel('Saved connections').selectOption('many');
    await db.locator('textarea[aria-label="Query"]:visible').fill('select 42 as answer');
    await db.locator('button:visible', { hasText: /^Run$/ }).click();
    if (PG) await db.locator('table.data-table td', { hasText: '42' }).first().waitFor({ timeout: 5000 });
    else {
      // no server there: the failure is announced as an alert, and the status line names its kind
      await db.getByRole('alert').filter({ hasText: /refused the connection/ }).first().waitFor({ timeout: 5000 });
      await db.getByRole('status').filter({ hasText: /^Could not connect/ }).first().waitFor({ timeout: 1000 });
    }
    assert.equal(await db.getByText('Running query…').count(), 0, 'the query is still waiting for a connection');

    // "AI can read" is saved at once, and the store keeps taking saves
    await db.getByRole('checkbox', { name: 'AI can read' }).check();
    const end = Date.now() + 5000;
    let saved = false;
    while (!saved && Date.now() < end) {
      const store = (await c.api('/api/store')).json ?? {};
      saved = JSON.parse(store['conduit.db.conns.v1'] ?? '[]').some((x) => x.name === 'many' && x.aiRead === true);
      if (!saved) await page.waitForTimeout(100);
    }
    assert.ok(saved, '"AI can read" did not reach the store');
    assert.equal(await page.getByText(/Saving is off this launch|Your data is not being saved/).count(), 0);

    assert.ok(channels.size >= 9, `streams closed meanwhile: ${[...channels.values()].join(', ')}`);
    assert.deepEqual(held, [], 'a stream went over HTTP');
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });
});
