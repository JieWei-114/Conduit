// The assistant prepares a request, the person sends it, the assistant reads the response with the
// person's secrets masked. Uses Conduit's own webhook receiver as the server, so it needs nothing
// else running.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { createHmac } from 'node:crypto';
import { createServer } from 'node:http';
import { launchBrowser, reveal, startConduit } from './lib/conduit.mjs';
let c;
let browser;
let page;
before(async () => {
  c = await startConduit();
  browser = await launchBrowser();
  // Seed before any page is open: an open page saves its own copy over the store.
  await c.seed({
    'conduit.envs.v1': {
      active: 'dev',
      envs: [{ name: 'dev', vars: [{ name: 'base', value: `http://127.0.0.1:${c.receiverPort}`, secret: false }, { name: 'token', value: 's3cr3t-tok', secret: true }] }],
    },
  });
  page = await c.page(browser);
});
after(async () => {
  await browser?.close();
  await c?.stop();
});

const http = () => page.getByRole('tabpanel', { name: 'HTTP' });

describe('AI: prepare, send, read', () => {
  it('opens a prepared request as a marked tab with its note and a warning for the secret it sends', async () => {
    await c.api('/api/webhook/config', { method: 'POST', body: { status: 201, contentType: 'application/json', body: '{"echo":"s3cr3t-tok","id":12345678901234567890}' } });
    const prep = await c.mcp('http_prepare', { method: 'POST', url: '{{base}}/api/webhook/in/ai', headers: { authorization: 'Bearer {{token}}' }, body: '{"hello":1}', note: 'check the echo' });
    assert.ok(prep.json?.id, prep.text);
    await reveal(http());
    await http().getByText('Prepared by the AI assistant: check the echo').waitFor({ timeout: 5000 });
    assert.equal(await http().getByText(/It sends your secret variable token to/).count(), 1);
    assert.equal((await c.mcp('read_result', { id: prep.json.id })).json.sent, false);
    await http().getByRole('button', { name: 'Send', exact: true }).click();
    const res = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 10 });
    assert.equal(res.json.status, 201);
    assert.ok(!res.text.includes('s3cr3t-tok'), 'the secret reached the assistant');
    assert.ok(res.text.includes('12345678901234567890'), 'a 64-bit id lost digits');
  });

  it('prepares every part of a request: query, form body, timeout, variables, extract rules, the environment it is for', async () => {
    await c.api('/api/webhook/config', { method: 'POST', body: { status: 200, contentType: 'application/json', body: '{"data":{"session":"sess-42"}}' } });
    const prep = await c.mcp('http_prepare', {
      method: 'POST',
      url: '{{base}}/api/webhook/in/full',
      query: [{ key: 'page', value: '2' }],
      body_type: 'form',
      form: [{ key: 'user', value: '{{who}}' }],
      timeout_ms: 7000,
      variables: [{ name: 'who', value: 'alice' }, { name: 'apiKey', secret: true }],
      extract: [{ name: 'session', from: 'json', path: 'data.session' }],
      environment: 'prod',
      note: 'every part',
    });
    assert.ok(prep.json?.id, prep.text);
    await reveal(http());
    await http().getByText('Prepared by the AI assistant: every part').waitFor({ timeout: 5000 });
    assert.equal(await http().getByLabel('Timeout').inputValue(), '7000');
    assert.equal(await http().getByRole('group', { name: 'Body type' }).getByRole('button', { name: 'Form' }).getAttribute('aria-pressed'), 'true');
    // a secret's value is the user's, and switching the environment changes every request: both marked
    const marks = await page.getByRole('region', { name: 'Fields the AI assistant asks you to fill' }).innerText();
    assert.match(marks, /Value of apiKey/);
    assert.match(marks, /Active environment/);
    // the secret filled in, sent from the environment that is active (dev)
    // marked inside the closed Variables box: the mark's link opens it and goes to the field
    const field = http().locator('[aria-label="Value of apiKey"]');
    await page.getByRole('region', { name: 'Fields the AI assistant asks you to fill' }).getByRole('button', { name: /Value of apiKey/ }).first().click();
    await field.waitFor({ state: 'visible', timeout: 3000 });
    await field.fill('k-1');
    // the environment is left as it is (dev): Send says what is still marked, a second press sends
    await http().getByRole('button', { name: 'Send', exact: true }).click();
    await http().getByText(/Still to fill: Active environment\. Press Send again/).waitFor();
    await http().getByRole('button', { name: 'Send', exact: true }).click();
    const res = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 10 });
    assert.equal(res.json.status, 200, res.text);
    const captured = (await c.api('/api/webhook/list')).json.captured;
    const hit = captured.find((h) => h.path.endsWith('/full'));
    assert.match(hit.rawQuery, /page=2/);
    assert.match(hit.body ?? '', /user=alice/);
    // the extract rule saved the response's value into the active environment before the
    // assistant was told the result, and the result says so
    assert.deepEqual(res.json.extracted, { env: 'dev', names: ['session'] });
    const envs = await page.evaluate(() => JSON.parse(localStorage.getItem('conduit.envs.v1') ?? '{}'));
    assert.equal(envs.envs.find((e) => e.name === 'dev').vars.find((v) => v.name === 'session')?.value, 'sess-42');
  });

  it('refuses a secret value and a wrong variable name from the assistant', async () => {
    const secret = await c.mcp('http_prepare', { url: 'http://x', variables: [{ name: 'pw', value: 'hunter2', secret: true }] });
    assert.ok(secret.error && /secret/.test(secret.text), secret.text);
    const name = await c.mcp('http_prepare', { url: 'http://x', variables: [{ name: 'a b', value: '1' }] });
    assert.ok(name.error && /variable name/.test(name.text), name.text);
  });

  // a value starting with “, – or … once panicked the secret check, and the call hung
  it('refuses a secret behind curly quotes, dashes and ellipses in a body, without hanging', async () => {
    for (const body of ['password: “Zq7$kd9-Lm2”', 'password=–Zq7kd9Lm2x', 'token: …Zq7kd9Lm2x…', '{"note":"支付回调 – “ok”","password":"Zq7kd9Lm2x"}']) {
      const r = await c.mcp('http_prepare', { method: 'POST', url: 'http://x', body, note: 'secret check' });
      assert.ok(r.error && /holds a secret/.test(r.text), `${body}: ${r.text}`);
    }
  });

  it('masks secrets and credential fields even when the request uses no variable', async () => {
    await c.api('/api/webhook/config', { method: 'POST', body: { status: 200, contentType: 'application/json', body: '{"leak":"s3cr3t-tok","access_token":"fresh-abc-123"}' } });
    const prep = await c.mcp('http_prepare', { url: `http://127.0.0.1:${c.receiverPort}/api/webhook/in/plain`, note: 'no vars' });
    await reveal(http());
    await http().getByText('Prepared by the AI assistant: no vars').waitFor({ timeout: 5000 });
    await http().getByRole('button', { name: 'Send', exact: true }).click();
    const res = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 10 });
    assert.ok(!res.text.includes('s3cr3t-tok') && !res.text.includes('fresh-abc-123'), res.text);
  });

  it('says why a request did not go out when its variables could not be filled, then the answer of the send that did', async () => {
    const prep = await c.mcp('http_prepare', { url: '{{nowhere_e2e}}/api/webhook/in/vars', note: 'unfilled var' });
    await reveal(http());
    await http().getByText('Prepared by the AI assistant: unfilled var').waitFor({ timeout: 5000 });
    await http().getByRole('button', { name: 'Send', exact: true }).click();
    const held = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 5 });
    assert.equal(held.json.sent, false, held.text);
    assert.match(held.json.error ?? '', /variables/, held.text);
    // the tab stays the assistant's: fixed and sent, its answer is what read_result gives
    await http().getByText('Prepared by the AI assistant: unfilled var').waitFor({ timeout: 5000 });
    await http().getByRole('textbox', { name: 'URL' }).fill(`http://127.0.0.1:${c.receiverPort}/api/webhook/in/vars`);
    await http().getByRole('button', { name: 'Send', exact: true }).click();
    let res;
    for (let i = 0; i < 20 && res?.json?.sent !== true; i++) {
      res = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 1 });
      if (res.json?.sent !== true) await new Promise((r) => setTimeout(r, 250));
    }
    assert.equal(res.json.sent, true, res.text);
  });

  it('gives two requests prepared in the same moment two tabs', async () => {
    const tool = (n) =>
      c.mcp('http_prepare', { url: `http://127.0.0.1:${c.receiverPort}/api/webhook/in/${n}`, note: `twin ${n}` });
    const both = await Promise.all([tool('one'), tool('two')]);
    assert.ok(both.every((b) => b.json?.id));
    await page.waitForTimeout(1500);
    await reveal(http());
    // each its own tab, both still the assistant's (neither sent yet)
    const notes = [];
    for (const tab of await http().getByRole('tab', { name: /^AI · GET/ }).all()) {
      await tab.click();
      notes.push(await http().getByText(/Prepared by the AI assistant: /).first().textContent());
    }
    for (const n of ['twin one', 'twin two']) assert.ok(notes.some((t) => t.includes(n)), notes.join(' | '));
  });

  it('keeps a tab the assistant is waiting on marked after a reload, and a sent one as the user’s', async () => {
    await page.waitForTimeout(800);
    await page.reload();
    await page.getByRole('tab', { name: 'HTTP', exact: true }).click();
    // the twins are not sent: still the assistant's; the requests sent before are the user's now
    assert.ok((await page.getByText(/^AI · GET/).count()) >= 2);
    assert.equal(await page.getByText(/^AI · POST/).count(), 0);
  });

  it('does not contact a gRPC server before the person asks', async () => {
    const r = await c.mcp('grpc_prepare', { source: 'reflection', host: '127.0.0.1', port: '1', plaintext: true, method: 'pkg.Svc/Do', body: '{}', note: 'grpc try' });
    assert.ok(r.json?.id);
    const grpc = page.getByRole('tabpanel', { name: 'gRPC' });
    await reveal(grpc);
    await grpc.getByText('Prepared by the AI assistant: grpc try').waitFor({ timeout: 5000 });
    assert.equal(await grpc.getByText(/Load the server's methods/).count(), 1);
  });

  it('refuses to prepare when no window is open', async () => {
    const ctx = page.context();
    await ctx.close();
    await new Promise((r) => setTimeout(r, 6000));
    const r = await c.mcp('http_prepare', { url: 'http://x' });
    assert.ok(r.error && /not open/.test(r.text), r.text);
    page = await c.page(browser);
  });

describe('AI: a stream the user connects', () => {
  it('opens an SSE stream prepared by the assistant, and gives it the messages as they come', async () => {
    // a stream of two events, then held open
    const server = createServer((req, res) => {
      res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
      res.write('data: order created\n\n');
      setTimeout(() => res.write('data: order paid\n\n'), 300);
    });
    await new Promise((r) => server.listen(0, '127.0.0.1', r));
    try {
      const url = `http://127.0.0.1:${server.address().port}/events`;
      const prep = await c.mcp('ws_prepare', { protocol: 'sse', url, note: 'watch the orders' });
      assert.ok(prep.json?.id, prep.text);
      const ws = page.getByRole('tabpanel', { name: 'WS/SSE' });
      await reveal(ws);
      await ws.getByText('Prepared by the AI assistant: watch the orders').waitFor({ timeout: 5000 });
      assert.equal(await ws.getByLabel('URL').inputValue(), url);
      await ws.getByRole('button', { name: 'Connect', exact: true }).click();
      // refreshed as messages arrive: the second one is there once it came
      let got;
      for (let i = 0; i < 20; i++) {
        got = (await c.mcp('read_result', { id: prep.json.id, wait_seconds: 5 })).json;
        if (JSON.stringify(got).includes('order paid')) break;
        await page.waitForTimeout(300);
      }
      assert.match(JSON.stringify(got), /order created.*order paid/s);
      assert.equal(got.state, 'live');
      await ws.getByRole('button', { name: 'Disconnect' }).click();
    } finally {
      server.close();
    }
  });

  it('prepares a WebSocket with its first message, and Socket.IO with its query and event', async () => {
    const a = await c.mcp('ws_prepare', { url: 'wss://echo.example/ws', headers: { authorization: 'Bearer {{token}}' }, subprotocols: 'graphql-ws', message: '{"type":"ping"}', note: 'ws one' });
    assert.ok(a.json?.id, a.text);
    const ws = page.getByRole('tabpanel', { name: 'WS/SSE' });
    await reveal(ws);
    await ws.getByText('Prepared by the AI assistant: ws one').waitFor({ timeout: 5000 });
    assert.equal(await ws.getByLabel('Subprotocols').inputValue(), 'graphql-ws');
    assert.equal(await ws.getByLabel('Message').inputValue(), '{"type":"ping"}');
    const b = await c.mcp('ws_prepare', { protocol: 'socketio', url: 'http://127.0.0.1:1', query: 'room=1', event: 'chat:message', payload: '{"text":"hi"}', note: 'sio one' });
    assert.ok(b.json?.id, b.text);
    await reveal(ws);
    await ws.getByText('Prepared by the AI assistant: sio one').waitFor({ timeout: 5000 });
    assert.equal(await ws.getByLabel('Handshake query').inputValue(), 'room=1');
    assert.equal(await ws.getByLabel('Event name').inputValue(), 'chat:message');
    const bad = await c.mcp('ws_prepare', { protocol: 'mqtt', url: 'x' });
    assert.ok(bad.error && /websocket, socketio or sse/.test(bad.text), bad.text);
  });
});


describe('AI: a network check the user runs', () => {
  it('opens a TCP check and a health board, and gives the assistant their results', async () => {
    const diag = page.getByRole('tabpanel', { name: 'Diag' });
    const tcp = await c.mcp('diag_prepare', { check: 'tcp', host: '127.0.0.1', port: c.port, note: 'is it up' });
    assert.ok(tcp.json?.id, tcp.text);
    await reveal(diag);
    await diag.getByText('Prepared by the AI assistant: is it up').waitFor({ timeout: 5000 });
    assert.equal(await diag.getByLabel('Port').inputValue(), String(c.port));
    await diag.getByRole('button', { name: 'Check', exact: true }).click();
    const t = await c.mcp('read_result', { id: tcp.json.id, wait_seconds: 10 });
    assert.equal(t.json.ok, true, t.text);
    const health = await c.mcp('diag_prepare', { check: 'health', urls: [`http://127.0.0.1:${c.receiverPort}/api/webhook/in/health`], note: 'which answer' });
    await reveal(diag);
    await diag.getByText('Prepared by the AI assistant: which answer').waitFor({ timeout: 5000 });
    await diag.getByRole('button', { name: 'Check', exact: true }).click();
    const h = await c.mcp('read_result', { id: health.json.id, wait_seconds: 15 });
    assert.match(h.text, /webhook\/in\/health/, h.text);
    const bad = await c.mcp('diag_prepare', { check: 'tcp', host: 'x' });
    assert.ok(bad.error && /tcp needs host and port/.test(bad.text), bad.text);
  });

  it('probes nothing for the assistant until the user presses Check, polling included', async () => {
    const diag = page.getByRole('tabpanel', { name: 'Diag' });
    const hits = async (p) => (await c.api('/api/webhook/list')).json.captured.filter((h) => h.path.endsWith(p)).length;
    // the user polls their own URL
    await c.mcp('diag_prepare', { check: 'health', urls: [`http://127.0.0.1:${c.receiverPort}/api/webhook/in/users-own`], note: 'mine' });
    await reveal(diag);
    await diag.getByText('Prepared by the AI assistant: mine').waitFor({ timeout: 5000 });
    await diag.getByRole('button', { name: 'Check', exact: true }).click();
    await diag.getByRole('button', { name: 'Poll every 10 s' }).click();
    // while it polls, the same button says how to stop
    assert.equal(await diag.getByRole('button', { name: 'Stop polling' }).getAttribute('aria-pressed'), 'true');
    // the assistant's URLs arrive: polling stops, and nothing reaches them before Check
    const prep = await c.mcp('diag_prepare', { check: 'health', urls: [`http://127.0.0.1:${c.receiverPort}/api/webhook/in/ai-probe`], note: 'theirs' });
    await reveal(diag);
    await diag.getByText('Prepared by the AI assistant: theirs').waitFor({ timeout: 5000 });
    assert.equal(await diag.getByRole('button', { name: 'Poll every 10 s' }).getAttribute('aria-pressed'), 'false');
    const early = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 2 });
    assert.ok(!early.json?.check, early.text);
    assert.equal(await hits('/ai-probe'), 0);
    await diag.getByRole('button', { name: 'Check', exact: true }).click();
    const r = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 10 });
    assert.match(r.text, /ai-probe/, r.text);
    assert.equal(await hits('/ai-probe'), 1);
  });

  it('puts back what the user had, and tells the assistant', async () => {
    const diag = page.getByRole('tabpanel', { name: 'Diag' });
    const first = await c.mcp('diag_prepare', { check: 'dns', host: 'first.example', note: 'one' });
    await reveal(diag);
    await diag.getByText('Prepared by the AI assistant: one').waitFor({ timeout: 5000 });
    const second = await c.mcp('diag_prepare', { check: 'dns', host: 'second.example', note: 'two' });
    await reveal(diag);
    await diag.getByText('Prepared by the AI assistant: two').waitFor({ timeout: 5000 });
    const replaced = await c.mcp('read_result', { id: first.json.id, wait_seconds: 5 });
    assert.equal(replaced.json.opened, false, replaced.text);
    assert.match(replaced.json.error, /replaced/);
    await diag.getByRole('button', { name: 'Put back what was here' }).click();
    const back = await c.mcp('read_result', { id: second.json.id, wait_seconds: 5 });
    assert.match(back.json.error, /put back/, back.text);
    await reveal(diag);
    await diag.getByText('Prepared by the AI assistant').waitFor({ state: 'detached', timeout: 5000 });
  });
});


describe('AI: what the assistant prepared waits without taking the user away', () => {
  it('counts it on its tab, offers it in a notice, lists it on the Overview, and finds it with ⌘K', async () => {
    await page.getByRole('tab', { name: 'Utils', exact: true }).click();
    const prep = await c.mcp('diag_prepare', { check: 'dns', host: 'waits.example', note: 'look it up later' });
    // the user stays where they were
    const notice = page.locator('.ai-arrival');
    await notice.getByText('look it up later').waitFor({ timeout: 5000 });
    assert.equal(await page.getByRole('tabpanel', { name: 'Utils' }).isVisible(), true);
    assert.equal(await page.locator('#waiting-diag').count(), 1);
    // Open goes there
    await notice.getByRole('button', { name: 'Open' }).click();
    await page.getByRole('tabpanel', { name: 'Diag' }).getByText('Prepared by the AI assistant: look it up later').waitFor();
    // ⌘K finds it from anywhere
    await page.getByRole('tab', { name: 'Utils', exact: true }).click();
    await page.keyboard.press('Meta+k');
    await page.getByRole('dialog', { name: 'Go to' }).getByLabel('Go to').fill('look it up');
    await page.keyboard.press('Enter');
    await page.getByRole('tabpanel', { name: 'Diag' }).getByText('Prepared by the AI assistant: look it up later').waitFor();
    // the Overview lists it; Not now there tells the assistant and lets it go
    await page.getByRole('tab', { name: 'AI', exact: true }).click();
    const listed = page.getByRole('region', { name: 'Prepared for you to run' });
    await listed.getByText('look it up later').waitFor();
    await listed.getByRole('listitem').filter({ hasText: 'look it up later' }).getByRole('button', { name: 'Not now' }).click();
    const r = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 5 });
    assert.deepEqual([r.json.opened, /not now/.test(r.json.error)], [false, true], r.text);
    await listed.getByText('look it up later').waitFor({ state: 'detached', timeout: 5000 });
    assert.equal(await page.locator('#waiting-diag').count(), 0);
    assert.equal(await page.getByRole('tabpanel', { name: 'Diag' }).getByText('Prepared by the AI assistant').count(), 0);
  });
});

describe('AI: the webhook response the user saves', () => {
  it('fills the canned response, and every captured call gets it once the user saves', async () => {
    // the user's own response, saved in the panel
    await page.getByRole('tab', { name: 'Webhook' }).click();
    const hook = page.getByRole('tabpanel', { name: 'Webhook' });
    await hook.getByLabel('Status', { exact: true }).fill('200');
    await hook.getByLabel('Content type').fill('text/plain');
    await hook.getByLabel('Response body').fill('before');
    await hook.getByRole('button', { name: 'Save response' }).click();
    await hook.getByText('Saved', { exact: true }).waitFor({ timeout: 5000 });
    const prep = await c.mcp('webhook_prepare', { status: 202, body: '{"queued":true}', note: 'answer like the vendor' });
    assert.ok(prep.json?.id, prep.text);
    await reveal(hook);
    await hook.getByText('Prepared by the AI assistant: answer like the vendor').waitFor({ timeout: 5000 });
    assert.equal(await hook.getByLabel('Status', { exact: true }).inputValue(), '202');
    assert.equal(await hook.getByLabel('Response body').inputValue(), '{"queued":true}');
    // what it left out stays as the user had it, and nothing changes before Save
    assert.equal(await hook.getByLabel('Content type').inputValue(), 'text/plain');
    assert.equal((await fetch(`http://127.0.0.1:${c.receiverPort}/api/webhook/in/before-save`)).status, 200);
    await hook.getByRole('button', { name: 'Save response' }).click();
    const r = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 10 });
    assert.deepEqual([r.json.saved, r.json.status, r.json.body], [true, 202, '{"queued":true}'], r.text);
    const hit = await fetch(`http://127.0.0.1:${c.receiverPort}/api/webhook/in/after-save`);
    assert.equal(hit.status, 202);
    assert.equal(await hit.text(), '{"queued":true}');
    await reveal(hook);
    await hook.getByText('Prepared by the AI assistant').waitFor({ state: 'detached', timeout: 5000 });
    for (const [args, why] of [[{ status: 99 }, /from 100 to 599/], [{ note: 'nothing' }, /give the status, the content type, the headers, the delay or the body/]]) {
      const bad = await c.mcp('webhook_prepare', args);
      assert.ok(bad.error && why.test(bad.text), bad.text);
    }
  });
});

describe('AI: Utils', () => {
  it('runs steps that need no key itself, and refuses one that needs a key', async () => {
    const b64 = await c.mcp('utils_run', { input: 'hello', steps: [{ op: 'base64.encode' }] });
    assert.equal(b64.json.output.text, 'aGVsbG8=', b64.text);
    const sha = await c.mcp('utils_run', { input: 'abc', steps: [{ op: 'hash', params: { alg: 'sha256' } }, { op: 'hex.encode' }] });
    assert.equal(sha.json.output.text, 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad', sha.text);
    const hmac = await c.mcp('utils_run', { input: 'x', steps: [{ op: 'hmac', params: { key: 'k' } }] });
    assert.ok(hmac.error && /needs or makes a key/.test(hmac.text), hmac.text);
    const unknown = await c.mcp('utils_run', { steps: [{ op: 'nope' }] });
    assert.ok(unknown.error && /no operation/.test(unknown.text), unknown.text);
  });

  it('prepares a recipe with a key the user fills, and runs it once the user allows it', async () => {
    const prep = await c.mcp('recipe_prepare', {
      input: 'payload',
      steps: [{ op: 'hmac', params: { alg: 'sha256', key: '{{signKey}}' } }, { op: 'hex.encode' }],
      vars: [{ name: 'signKey', secret: true }],
      note: 'sign the payload',
    });
    assert.ok(prep.json?.id, prep.text);
    const utils = page.getByRole('tabpanel', { name: 'Utils' });
    await reveal(utils);
    await utils.getByText('Prepared by the AI assistant: sign the payload').waitFor({ timeout: 5000 });
    await utils.locator('[aria-label="Value of signKey"]').fill('k3y');
    await utils.getByRole('button', { name: 'Save', exact: true }).click();
    await utils.getByPlaceholder('Name to save as').fill('sign');
    await utils.getByPlaceholder('Name to save as').press('Enter');
    const saved = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 10 });
    assert.equal(saved.json.saved, 'sign', saved.text);
    // the window's save reaches the data file a moment later
    const recipe = async (want) => {
      for (let i = 0; i < 40; i++) {
        const r = (await c.mcp('connections', {})).json?.recipes?.find((x) => x.name === 'sign');
        if (r && want(r)) return r;
        await page.waitForTimeout(150);
      }
      throw new Error('the saved recipe never reached the data file as expected');
    };
    await recipe((r) => r.aiCanRun === false);
    // not yet allowed
    const before = await c.mcp('recipe_run', { name: 'sign' });
    assert.ok(before.error && /AI can run/.test(before.text), before.text);
    await utils.getByLabel('AI can run').check();
    await recipe((r) => r.aiCanRun === true);
    const run = await c.mcp('recipe_run', { name: 'sign', input: 'payload' });
    assert.equal(run.json.output.text, createHmac('sha256', 'k3y').update('payload').digest('hex'), run.text);
    assert.ok(!run.text.includes('k3y'), 'the key reached the assistant');
    const own = await c.mcp('recipe_run', { name: 'sign', vars: { signKey: 'other' } });
    assert.ok(own.error && /secret of the recipe/.test(own.text), own.text);
    // the key itself, asked for through the input or a value: it would come out of the steps
    for (const args of [{ input: '{{signKey}}' }, { input: 'x', vars: { note: '{{ signKey }}' } }]) {
      const leak = await c.mcp('recipe_run', { name: 'sign', ...args });
      assert.ok(leak.error && /only the recipe's own steps use it/.test(leak.text), leak.text);
    }
    // changed and saved again: the permission is taken back
    await utils.getByLabel('Input').fill('payload2');
    await utils.getByRole('button', { name: 'Save', exact: true }).click();
    await utils.getByPlaceholder('Name to save as').press('Enter');
    await recipe((r) => r.aiCanRun === false);
    const after = await c.mcp('recipe_run', { name: 'sign' });
    assert.ok(after.error && /AI can run/.test(after.text), after.text);
  });
});

});

describe('AI: what the assistant prepared survives a reload', () => {
  // a reload once kept only HTTP's: a WS tab, a Diag check, a webhook response and a recipe the
  // user had not acted on were gone from their panels and the Overview, while read_result still
  // said "not sent yet"
  it('keeps every prepared item in its panel and on the Overview, once each, until the user acts', async () => {
    const notes = { ws: 'reload ws', diag: 'reload diag', webhook: 'reload webhook', utils: 'reload recipe', http: 'reload http' };
    const preps = {
      ws: await c.mcp('ws_prepare', { url: 'wss://reload.example/ws', note: notes.ws }),
      diag: await c.mcp('diag_prepare', { check: 'dns', host: 'reload.example', note: notes.diag }),
      webhook: await c.mcp('webhook_prepare', { status: 204, note: notes.webhook }),
      utils: await c.mcp('recipe_prepare', { input: 'x', steps: [{ op: 'base64.encode' }], note: notes.utils }),
      http: await c.mcp('http_prepare', { url: 'https://reload.example/a', note: notes.http }),
    };
    for (const [k, p] of Object.entries(preps)) assert.ok(p.json?.id, `${k}: ${p.text}`);
    const listed = page.getByRole('region', { name: 'Prepared for you to run' });
    const allListed = async () => {
      await page.getByRole('tab', { name: 'AI', exact: true }).click();
      for (const n of Object.values(notes)) await listed.getByText(n).waitFor({ timeout: 5000 });
      for (const t of Object.keys(notes)) assert.equal(await page.locator(`#waiting-${t}`).count(), 1, `${t} lost its count`);
    };
    await allListed();
    await page.reload();
    await allListed();
    // brought back once: one WS tab of it, not a second beside the one its panel kept
    await page.getByRole('tab', { name: 'WS/SSE', exact: true }).click();
    assert.equal(await page.getByRole('tabpanel', { name: 'WS/SSE' }).getByRole('tab', { name: /^AI · reload\.example/ }).count(), 1);
    assert.equal((await c.mcp('read_result', { id: preps.diag.json.id })).json.sent, false);
    await page.reload();
    await allListed();
    // each let go: Not now on the Overview, then gone for good, a reload included
    for (const n of Object.values(notes)) await listed.getByRole('listitem').filter({ hasText: n }).getByRole('button', { name: 'Not now' }).click();
    for (const n of Object.values(notes)) await listed.getByText(n).waitFor({ state: 'detached', timeout: 5000 });
    await page.reload();
    await page.getByRole('tab', { name: 'AI', exact: true }).click();
    // what would come back comes within two frames of the panels drawing
    await page.waitForTimeout(1500);
    for (const n of Object.values(notes)) assert.equal(await listed.getByText(n).count(), 0, `${n} came back`);
  });
});
