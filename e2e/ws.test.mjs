// The WS/SSE panel against local servers: a WebSocket echo, a Socket.IO-speaking one and an
// event stream opened with POST. Nothing else needs to run.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { createServer } from 'node:http';
import { launchBrowser, reveal, startConduit } from './lib/conduit.mjs';

let c;
let browser;
let up;
/** what the upstream saw: handshake headers, frames, pings, SSE requests */
const seen = { headers: [], frames: [], pings: 0, sse: [] };

/** One server frame (unmasked). */
function frame(payload, opcode = 1) {
  const data = Buffer.isBuffer(payload) ? payload : Buffer.from(payload);
  const len = data.length;
  const head = len < 126 ? Buffer.from([0x80 | opcode, len]) : Buffer.from([0x80 | opcode, 126, len >> 8, len & 255]);
  return Buffer.concat([head, data]);
}

/** Read the client's (masked) frames from `socket`, calling `on(opcode, payload)` for each. */
function readFrames(socket, on) {
  let buf = Buffer.alloc(0);
  socket.on('data', (d) => {
    buf = Buffer.concat([buf, d]);
    for (;;) {
      if (buf.length < 2) return;
      const opcode = buf[0] & 0x0f;
      let len = buf[1] & 0x7f;
      let at = 2;
      if (len === 126) {
        if (buf.length < 4) return;
        len = buf.readUInt16BE(2);
        at = 4;
      } else if (len === 127) {
        if (buf.length < 10) return;
        len = Number(buf.readBigUInt64BE(2));
        at = 10;
      }
      if (buf.length < at + 4 + len) return;
      const mask = buf.subarray(at, at + 4);
      const payload = Buffer.from(buf.subarray(at + 4, at + 4 + len)).map((b, i) => b ^ mask[i % 4]);
      buf = buf.subarray(at + 4 + len);
      on(opcode, Buffer.from(payload));
    }
  });
  socket.on('error', () => {});
}

function upstream() {
  let sseHits = 0;
  const server = createServer((req, res) => {
    // an event stream that only opens with POST: the first time it ends after one event, the
    // second it must be asked with Last-Event-ID
    let body = '';
    req.on('data', (d) => (body += d));
    req.on('end', () => {
      if (req.method !== 'POST') {
        res.writeHead(405).end();
        return;
      }
      seen.sse.push({ body, type: req.headers['content-type'], lastId: req.headers['last-event-id'] ?? null });
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      if (sseHits++ === 0) res.end('id: 7\nretry: 300\ndata: first\n\n');
      else res.write('data: resumed\n\n');
    });
  });
  server.on('upgrade', (req, socket) => {
    seen.headers.push(req.headers);
    const accept = createHash('sha1').update(`${req.headers['sec-websocket-key']}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest('base64');
    socket.write(`HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: Upgrade\r\nsec-websocket-accept: ${accept}\r\n\r\n`);
    const sio = req.url.startsWith('/socket.io/');
    if (sio) socket.write(frame('0{"sid":"s1","upgrades":[],"pingInterval":25000,"pingTimeout":20000,"maxPayload":1000000}'));
    readFrames(socket, (opcode, payload) => {
      if (opcode === 9) return void seen.pings++;
      if (opcode === 8) return void socket.end();
      seen.frames.push({ opcode, text: payload.toString() });
      if (!sio) return void socket.write(frame(payload, opcode)); // echo, text or binary
      const t = payload.toString();
      if (t === '40') socket.write(frame('40{"sid":"n1"}'));
      const ack = /^42(\d+)\[/.exec(t);
      if (ack) socket.write(frame(`43${ack[1]}["got it"]`));
      if (t.startsWith('42["bye"')) socket.write(frame('41'));
    });
  });
  return new Promise((ok) => server.listen(0, '127.0.0.1', () => ok(server)));
}

before(async () => {
  c = await startConduit();
  browser = await launchBrowser();
  up = await upstream();
});
after(async () => {
  await browser?.close();
  await c?.stop();
  up?.close();
});

const port = () => up.address().port;
const tab = (form) => ({ 'conduit.ws.tabs.v1': { tabs: [{ id: 1, form }], activeId: 1 } });
async function onWs(seed, fn) {
  await c.seed(seed);
  const page = await c.page(browser, { tab: 'WS/SSE' });
  try {
    await fn(page, page.getByRole('tabpanel', { name: 'WS/SSE' }));
  } finally {
    await page.context().close();
  }
}
async function until(check, what, ms = 8000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await check()) return;
    await new Promise((r) => setTimeout(r, 100));
  }
  assert.fail(`timed out waiting for ${what}`);
}

describe('WS/SSE', () => {
  it('fills variables, lets the Auth box win, sends binary, keeps the connection alive and keeps no credential in the draft', async () => {
    const vars = { vars: [{ name: 'tok', value: 'tok-value-1', secret: false }], computed: [], extract: [] };
    const form = {
      mode: 'ws',
      url: `ws://127.0.0.1:${port()}/echo`,
      headers: 'Authorization: Bearer stale-header\nx-token: {{tok}}',
      auth: { type: 'bearer', bearer: 'box-token-1' },
      vars,
      pingSec: '1',
      msgEncoding: 'hex',
    };
    await onWs(tab(form), async (page, panel) => {
      seen.headers.length = 0;
      await panel.getByRole('button', { name: 'Connect', exact: true }).click();
      await panel.getByRole('button', { name: 'Disconnect' }).waitFor({ timeout: 8000 });
      const h = seen.headers.at(-1);
      assert.equal(h.authorization, 'Bearer box-token-1', 'the Auth box wins over a header line');
      assert.equal(h['x-token'], 'tok-value-1');
      await panel.getByLabel('Message').fill('48 69');
      await panel.getByRole('button', { name: 'Send', exact: true }).click();
      await until(async () => (await panel.locator('.feed-item', { hasText: 'SGk=' }).count()) > 0, 'the echoed binary frame');
      assert.ok(seen.frames.some((f) => f.opcode === 2 && f.text === 'Hi'), JSON.stringify(seen.frames));
      await until(async () => seen.pings >= 1, 'a keepalive ping', 4000);
      await panel.getByRole('button', { name: 'Disconnect' }).click();
      // a credential typed now is not kept in the draft
      await panel.getByLabel('Token').fill('typed-secret-9');
      await page.waitForTimeout(700);
      const draft = await page.evaluate(() => localStorage.getItem('conduit.ws.tabs.v1'));
      assert.ok(draft && !draft.includes('typed-secret-9') && !draft.includes('stale-header'), draft);
      assert.ok(draft.includes('{{tok}}'), draft);
      await panel.getByText(/not kept in the draft after a reload/).waitFor({ timeout: 3000 });
    });
  });

  it('ends a Socket.IO session the server disconnects, and labels its acks', async () => {
    const form = { mode: 'sio', url: `http://127.0.0.1:${port()}`, sioEvent: 'ping', sioPayload: '{"n":1}', sioAck: true };
    await onWs(tab(form), async (page, panel) => {
      await panel.getByRole('button', { name: 'Connect', exact: true }).click();
      await panel.getByRole('button', { name: 'Disconnect' }).waitFor({ timeout: 8000 });
      await panel.getByRole('button', { name: 'Send', exact: true }).click();
      await panel.locator('.feed-item', { hasText: '↓ ack 1' }).waitFor({ timeout: 5000 });
      assert.ok(seen.frames.some((f) => f.text === '421["ping",{"n":1}]'), JSON.stringify(seen.frames));
      await panel.getByLabel('Ask for an ack').uncheck();
      await panel.getByLabel('Event name').fill('bye');
      await panel.getByRole('button', { name: 'Send', exact: true }).click();
      await panel.getByText('Last connection: Disconnected by the server (Socket.IO DISCONNECT)').waitFor({ timeout: 5000 });
      assert.equal(await panel.getByRole('button', { name: 'Connect', exact: true }).count(), 1);
    });
  });

  it('opens an event stream with POST and a body, and reconnects with Last-Event-ID', async () => {
    const form = { mode: 'sse', url: `http://127.0.0.1:${port()}/chat`, sseMethod: 'POST', sseBody: '{"prompt":"hi"}', sseReconnect: true };
    await onWs(tab(form), async (page, panel) => {
      seen.sse.length = 0;
      await panel.getByRole('button', { name: 'Connect', exact: true }).click();
      await panel.locator('.feed-item', { hasText: 'resumed' }).waitFor({ timeout: 8000 });
      assert.deepEqual(seen.sse[0], { body: '{"prompt":"hi"}', type: 'application/json', lastId: null });
      assert.equal(seen.sse[1].lastId, '7');
      await panel.getByText('Last-Event-ID: 7').first().waitFor();
      await panel.getByRole('button', { name: 'Disconnect' }).click();
    });
  });

  it('holds a prepared connection until the fields the assistant asked for are filled, and refuses what does not fit', async () => {
    const page = await c.page(browser, { tab: 'WS/SSE' });
    try {
      const prep = await c.mcp('ws_prepare', {
        protocol: 'sse',
        url: `http://127.0.0.1:${port()}/chat`,
        method: 'post',
        body: '{"prompt":"{{q}}"}',
        variables: [{ name: 'q', value: 'hello' }],
        needs: [{ field: 'Headers', note: 'add the tenant header' }],
        note: 'llm stream',
      });
      assert.ok(prep.json?.id, prep.text);
      const panel = page.getByRole('tabpanel', { name: 'WS/SSE' });
      await reveal(panel);
      await panel.getByText('Prepared by the AI assistant: llm stream').waitFor({ timeout: 5000 });
      assert.equal(await panel.getByLabel('Method').inputValue(), 'POST');
      assert.equal(await panel.getByLabel('Body').inputValue(), '{"prompt":"{{q}}"}');
      await panel.getByRole('button', { name: 'Connect', exact: true }).click();
      await panel.getByText(/Still to fill: Headers/).waitFor({ timeout: 3000 });
      const extract = await c.mcp('ws_prepare', { url: 'wss://x/ws', extract: [{ name: 't', from: 'json', path: 'a' }] });
      assert.ok(extract.error && /extract/.test(extract.text), extract.text);
      const method = await c.mcp('ws_prepare', { url: 'wss://x/ws', method: 'POST' });
      assert.ok(method.error && /sse only/.test(method.text), method.text);
    } finally {
      await page.context().close();
    }
  });
  it('keeps Connect in the bar under the form, asks before deleting a saved connection, and opens one from ⌘K', async () => {
    const form = { mode: 'ws', url: `ws://127.0.0.1:${port()}/echo` };
    await onWs({ ...tab(form), 'conduit.ws.saved.v1': [{ name: 'echo conn', form }, { name: 'other conn', form: { ...form, url: `ws://127.0.0.1:${port()}/other` } }] }, async (page, panel) => {
      // Connect sits where HTTP and gRPC have Send: the action bar
      await panel.locator('.action-bar').getByRole('button', { name: 'Connect', exact: true }).waitFor();
      await panel.getByRole('combobox', { name: 'Saved connections' }).selectOption('echo conn');
      await panel.getByRole('button', { name: 'Delete', exact: true }).click();
      await panel.getByRole('button', { name: 'Click again to delete' }).waitFor();
      assert.ok((await page.evaluate(() => localStorage.getItem('conduit.ws.saved.v1'))).includes('echo conn'), 'kept after one click');
      await page.waitForTimeout(700);
      await panel.getByRole('button', { name: 'Click again to delete' }).click();
      assert.ok(!(await page.evaluate(() => localStorage.getItem('conduit.ws.saved.v1'))).includes('echo conn'));
      // ⌘K finds a saved connection and opens it here: this tab holds nothing of its own
      const tabs = page.getByRole('tablist', { name: 'Connections' }).getByRole('tab');
      const before = await tabs.count();
      await page.getByRole('button', { name: /Go to/ }).click();
      await page.locator('.switcher-input').fill('other conn');
      await page.keyboard.press('Enter');
      await until(async () => (await panel.getByLabel('URL').inputValue()).endsWith('/other'), 'the connection opened');
      assert.equal(await tabs.count(), before, 'opened in this tab');
      // changed, the tab keeps its change: the next one opens beside it
      await panel.getByLabel('URL').fill(`ws://127.0.0.1:${port()}/mine`);
      await page.getByRole('button', { name: /Go to/ }).click();
      await page.locator('.switcher-input').fill('other conn');
      await page.keyboard.press('Enter');
      await panel.getByText('Opened in a new tab: this one has changes of its own').waitFor();
      assert.equal(await tabs.count(), before + 1);
      assert.deepEqual(page.errors, []);
    });
  });

  it('after a reload, keeps a tab with changes of its own and the saved connection each tab is', async () => {
    const form = { mode: 'ws', url: `ws://127.0.0.1:${port()}/echo` };
    const saved = [{ name: 'echo conn', form }, { name: 'other conn', form: { ...form, url: `ws://127.0.0.1:${port()}/other` } }];
    // a tab restored from a draft that was never saved nor opened as it is: it has changes of its own
    await onWs({ ...tab({ ...form, url: `ws://127.0.0.1:${port()}/mine` }), 'conduit.ws.saved.v1': saved }, async (page, panel) => {
      const tabs = page.getByRole('tablist', { name: 'Connections' }).getByRole('tab');
      const before = await tabs.count();
      await panel.getByRole('combobox', { name: 'Saved connections' }).selectOption('echo conn');
      await panel.getByText('Opened in a new tab: this one has changes of its own').waitFor();
      assert.equal(await tabs.count(), before + 1);
      // reloaded, the tab opened from "echo conn" is still it, and still holds nothing of its own
      await page.waitForTimeout(1500); // the store is written a moment after
      await page.reload();
      await page.getByRole('tab', { name: 'WS/SSE', exact: true }).click();
      await until(async () => (await panel.getByRole('combobox', { name: 'Saved connections' }).inputValue()) === 'echo conn', 'the link survived the reload');
      await panel.getByRole('button', { name: 'Rename', exact: true }).waitFor();
      await panel.getByRole('combobox', { name: 'Saved connections' }).selectOption('other conn');
      await until(async () => (await panel.getByLabel('URL').inputValue()).endsWith('/other'), 'the connection opened');
      assert.equal(await tabs.count(), before + 1, 'opened in place');
      assert.deepEqual(page.errors, []);
    });
  });

  it('never saves one tab over a connection another tab opened without asking', async () => {
    const form = { mode: 'ws', url: `ws://127.0.0.1:${port()}/echo` };
    await onWs({ ...tab(form), 'conduit.ws.saved.v1': [{ name: 'Feed', form }] }, async (page, panel) => {
      const kept = async () => JSON.parse(await page.evaluate(() => localStorage.getItem('conduit.ws.saved.v1'))).map((x) => `${x.name} ${x.form.url}`);
      await panel.getByRole('combobox', { name: 'Saved connections' }).selectOption('Feed');
      await page.getByRole('button', { name: 'New tab with the same connection' }).click();
      await panel.getByLabel('URL').fill(`ws://127.0.0.1:${port()}/other`);
      await panel.getByRole('button', { name: 'Save', exact: true }).click();
      const name = panel.getByPlaceholder('Name to save as');
      assert.equal(await name.inputValue(), '', "the other tab's connection is not offered here");
      await name.fill('Feed');
      await name.press('Enter');
      await panel.locator('.toast-bad', { hasText: '"Feed" already exists' }).waitFor();
      assert.deepEqual(await kept(), [`Feed ws://127.0.0.1:${port()}/echo`], 'kept after one Enter');
      assert.deepEqual(page.errors, []);
    });
  });
});
