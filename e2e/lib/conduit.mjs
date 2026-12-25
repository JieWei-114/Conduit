// A Conduit backend of its own for each test file: the development server (`serve`) on free
// ports, with a fresh temporary data folder, so a test never touches anyone's real data or the
// installed app. Helpers act as each kind of caller: the window (session cookie), a stranger
// (no cookie, other hosts and origins), and the AI assistant (MCP with its bearer token).

import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { request } from 'node:http';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright-core';

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
export const SERVE = join(REPO, 'src-tauri/target/debug/serve');

/** Whether `port` can be listened on (loopback). */
function free(port) {
  return new Promise((ok) => {
    const s = createServer();
    s.once('error', () => ok(false));
    s.listen(port, '127.0.0.1', () => s.close(() => ok(true)));
  });
}

/** A port whose next one is free too (the webhook receiver takes port + 1). */
async function freePair() {
  for (let i = 0; i < 200; i++) {
    const p = 20000 + Math.floor(Math.random() * 20000);
    if ((await free(p)) && (await free(p + 1))) return p;
  }
  throw new Error('no free pair of ports');
}

/** Start a Conduit backend. Call `stop()` when done (an `after` hook). `files` are written into
 *  the data folder first (name → content), to start from a given state; `env` is added to the
 *  environment it is launched with (what a terminal or an agent would hand it). */
/** What this test process started and made: stopped and removed when it ends, however it ends
 *  (a test cancelled or timed out included), so no `serve` is left running and no folder kept. */
const started = new Set();
const made = new Set();
const cleanUp = () => {
  for (const child of started) child.kill('SIGKILL');
  for (const dir of made) rmSync(dir, { recursive: true, force: true });
  started.clear();
  made.clear();
};
process.on('exit', cleanUp);
for (const sig of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.once(sig, () => (cleanUp(), process.exit(128)));

/** A new folder for a test, removed when this test process ends (or sooner, by the test). */
export function tempDir(prefix) {
  const d = mkdtempSync(join(tmpdir(), `${prefix}-`));
  made.add(d);
  return d;
}

/** A path for a test to make a folder or file at, removed when this test process ends. */
export function tempPath(prefix) {
  const p = join(tmpdir(), `${prefix}-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`);
  made.add(p);
  return p;
}

export async function startConduit({ files = {}, env = {} } = {}) {
  if (!existsSync(SERVE)) {
    throw new Error(`no ${SERVE}: run pnpm build, then cargo build --features devserve --bin serve in src-tauri (pnpm e2e does both)`);
  }
  const port = await freePair();
  const dir = mkdtempSync(join(tmpdir(), 'conduit-e2e-'));
  for (const [name, content] of Object.entries(files)) writeFileSync(join(dir, name), content);
  made.add(dir);
  const base = `http://localhost:${port}`;
  let child;
  let log = '';
  let session = '';
  // started (again, by restart: the same folder and port), ready once it answers
  const boot = async () => {
    child = spawn(SERVE, ['--port', String(port), '--data', dir, '--print-session'], {
      stdio: ['ignore', 'pipe', 'pipe'],
      env: { ...process.env, ...env },
    });
    started.add(child);
    log = '';
    child.stdout.on('data', (d) => (log += d));
    child.stderr.on('data', (d) => (log += d));
    const deadline = Date.now() + 20_000;
    session = '';
    while (Date.now() < deadline) {
      session = log.match(/session key: ([0-9a-f]+)/)?.[1] ?? '';
      if (session) {
        try {
          await fetch(base + '/', { headers: { host: `localhost:${port}` } });
          break;
        } catch {
          /* not listening yet */
        }
      }
      await new Promise((r) => setTimeout(r, 100));
    }
    if (!session) {
      child.kill('SIGKILL');
      throw new Error(`serve did not start:\n${log}`);
    }
    cookie = `conduit_session=${session}`;
  };
  let cookie = '';
  await boot();
  const c = {
    /** the server's process, for what it uses (the load tests) */
    pid: child.pid,
    port,
    receiverPort: port + 1,
    dir,
    base,
    session,
    log: () => log,

    /** A request as Conduit's own window sends it. */
    async api(path, { method = 'GET', body, headers = {} } = {}) {
      const r = await fetch(base + path, {
        method,
        headers: { cookie, 'content-type': 'application/json', ...headers },
        // a file's bytes as they are
        body: body === undefined ? undefined : typeof body === 'string' || body instanceof Uint8Array ? body : JSON.stringify(body),
      });
      const text = await r.text();
      let json = null;
      try {
        json = JSON.parse(text);
      } catch {
        /* not JSON */
      }
      return { status: r.status, text, json, headers: r.headers };
    },

    /** A raw request with exactly these headers (Host included): a stranger, a forged host,
     *  another origin. The path is sent as written, unnormalised. */
    raw(path, { method = 'GET', headers = {}, body, port: p = port } = {}) {
      const payload = body === undefined ? undefined : typeof body === 'string' ? body : JSON.stringify(body);
      const length = payload === undefined ? {} : { 'content-length': Buffer.byteLength(payload) };
      return new Promise((ok, fail) => {
        // a connection of its own: a reused one would carry what the last request left unread
        const req = request(
          { host: '127.0.0.1', port: p, method, path, agent: false, headers: { host: `localhost:${p}`, ...length, ...headers }, setHost: false },
          (res) => {
            let text = '';
            res.on('data', (d) => (text += d));
            res.on('end', () => ok({ status: res.statusCode, text, headers: res.headers }));
          },
        );
        req.on('error', fail);
        if (payload !== undefined) req.write(payload);
        req.end();
      });
    },

    /** Save `entries` (key → value) in the window's store, as the window would. Seed before
     *  opening a page: an open page saves its own copy over the store when it leaves. */
    async seed(entries) {
      const current = (await c.api('/api/store')).json ?? {};
      const next = { ...current };
      for (const [k, v] of Object.entries(entries)) next[k] = typeof v === 'string' ? v : JSON.stringify(v);
      const r = await c.api('/api/store', { method: 'PUT', body: next });
      if (!r.json?.ok) throw new Error(`seed failed: ${r.text}`);
    },

    /** The MCP bearer token (created on first use). */
    async token() {
      await c.api('/api/mcp/info');
      return readFileSync(join(dir, 'conduit-mcp-token'), 'utf8').trim();
    },

    /** Call an MCP tool as the AI assistant: `{ error, text, json, status }`. A reply that is not
     *  a tool result (the request was refused outright, too large, say) is an error with the
     *  HTTP status and body. */
    /** One tool call in a session of its own, closed after it (as a client that goes away does). */
    async mcp(tool, args = {}, { token } = {}) {
      const s = await c.mcpSession({ token });
      try {
        return await s.call(tool, args);
      } finally {
        await s.close();
      }
    },
    /** A session of several calls, as one assistant connection: `client` and `version` as its
     *  clientInfo says them; `pid`, the client process its headers helper names (sent on every
     *  request, as Claude Code's `headersHelper` does). */
    async mcpSession({ token, client = 'e2e', version = '1', pid } = {}) {
      const tok = token ?? (await c.token());
      const h = {
        'content-type': 'application/json',
        accept: 'application/json, text/event-stream',
        authorization: `Bearer ${tok}`,
        host: `localhost:${port}`,
        ...(pid ? { 'x-conduit-client-pid': String(pid) } : {}),
      };
      const init = await fetch(base + '/mcp', {
        method: 'POST',
        headers: h,
        body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: client, version } } }),
      });
      const sid = init.headers.get('mcp-session-id');
      const initBody = await init.text();
      if (!sid) {
        const fail = { error: true, status: init.status, text: initBody, json: null };
        return { sid, call: async () => fail, rpc: async () => fail, close: async () => undefined };
      }
      await (await fetch(base + '/mcp', { method: 'POST', headers: { ...h, 'mcp-session-id': sid }, body: JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) })).text();
      let id = 2;
      const rpc = async (method, params) => {
        const r = await fetch(base + '/mcp', {
          method: 'POST',
          headers: { ...h, 'mcp-session-id': sid },
          body: JSON.stringify({ jsonrpc: '2.0', id: id++, method, params }),
        });
        const body = await r.text();
        const line = body.split('\n').find((l) => l.startsWith('data:') && l.includes('jsonrpc'));
        if (!line) return { error: true, status: r.status, text: body, json: null, msg: null };
        const msg = JSON.parse(line.slice(5));
        return { error: !!msg.error, status: r.status, msg, text: msg.error?.message ?? '', json: null };
      };
      return {
        sid,
        rpc,
        async call(tool, args = {}) {
          const r = await rpc('tools/call', { name: tool, arguments: args });
          if (!r.msg) return r;
          const text = r.msg.result?.content?.[0]?.text ?? r.msg.error?.message ?? '';
          let json = null;
          try {
            json = JSON.parse(text);
          } catch {
            /* text */
          }
          // every block of the answer: the tool's own, and what came with it (the inbox's news)
          const all = (r.msg.result?.content ?? []).map((c) => c.text ?? '').join('\n');
          return { error: !!r.msg.result?.isError || !!r.msg.error, status: r.status, text, json, all };
        },
        async close() {
          await fetch(base + '/mcp', { method: 'DELETE', headers: { ...h, 'mcp-session-id': sid } }).catch(() => undefined);
        },
      };
    },

    /** A browser page logged in as the window, on `tab` when given; `watch(page)` runs before it
     *  loads (to listen from its first request on). */
    async page(browser, { tab, width = 1280, height = 860, watch } = {}) {
      const ctx = await browser.newContext({ viewport: { width, height } });
      await ctx.addCookies([{ name: 'conduit_session', value: session, domain: 'localhost', path: '/' }]);
      const page = await ctx.newPage();
      page.errors = [];
      page.on('pageerror', (e) => page.errors.push(String(e)));
      page.on('dialog', (d) => {
        page.errors.push(`dialog: ${d.message()}`);
        d.dismiss();
      });
      // Before the app's own scripts, so the page loads once: the first load is the one that
      // sees what the store had to say (a file moved aside, for one).
      await ctx.addInitScript(() => localStorage.setItem('conduit.welcomed.v1', '1'));
      // Ready once the window's event stream is open: until then the server counts no window,
      // and the assistant's prepare tools refuse. Streams ride the window's one WebSocket
      // (`/api/streams`), so "open" is that channel's head coming back.
      watch?.(page);
      const events = streamOpened(page, '/api/ai/events');
      await page.goto(base + '/');
      await events;
      // a phone shows the panels as one menu
      if (tab) {
        const t = page.getByRole('tab', { name: tab, exact: true });
        if (await t.isVisible()) await t.click();
        else {
          // an option names its panel, then how many things wait there: "AI (2 in the inbox)"
          const value = await page.getByLabel('Panel', { exact: true }).evaluate((s, name) => [...s.options].find((o) => o.textContent.replace(/ \(.*\)$/, '') === name)?.value, tab);
          await page.getByLabel('Panel', { exact: true }).selectOption({ value });
        }
      }
      return page;
    },

    /** Conduit quits and starts again on the same folder and port (as an update does). */
    async restart() {
      const done = new Promise((r) => child.once('exit', r));
      child.kill('SIGTERM');
      await done;
      started.delete(child);
      await boot();
      c.session = session;
      c.pid = child.pid;
    },

    async stop() {
      child.kill('SIGTERM');
      await new Promise((r) => setTimeout(r, 300));
      child.kill('SIGKILL');
      rmSync(dir, { recursive: true, force: true });
      started.delete(child);
      made.delete(dir);
    },
  };
  return c;
}

/** Resolves once the page's stream to `path` (on the `/api/streams` WebSocket) answers 200, with
 *  the channel's number. Set up before the page opens the stream. */
function streamOpened(page, path) {
  return new Promise((resolve) => {
    page.on('websocket', (ws) => {
      if (!ws.url().endsWith('/api/streams')) return;
      const chans = new Set();
      ws.on('framesent', (f) => {
        try {
          const m = JSON.parse(f.payload);
          if (m.op === 'open' && m.path.split('?')[0] === path) chans.add(m.ch);
        } catch {
          /* not a control frame */
        }
      });
      ws.on('framereceived', (f) => {
        if (typeof f.payload !== 'string') return;
        try {
          const m = JSON.parse(f.payload);
          if (m.t === 'head' && chans.has(m.ch) && m.status === 200) resolve(m.ch);
        } catch {
          /* not a control frame */
        }
      });
    });
  });
}

/** The one browser a test file shares. */
export function launchBrowser() {
  return chromium.launch();
}

/** A path for a marker file an attack would create if it worked: it must never exist. */
export function marker(name) {
  return join(tmpdir(), `conduit-e2e-pwned-${name}-${process.pid}-${Date.now()}`);
}

/** Skip unless the environment names this service (see e2e/README.md). */
export function service(name) {
  return process.env[`CONDUIT_E2E_${name}`] || null;
}

/** What the AI assistant prepares opens in its panel without bringing it forward: when that panel
 *  is not the one shown, the notice's Open goes there (as the user would). */
export async function reveal(panel) {
  if (await panel.isVisible()) return;
  await panel.page().locator('.ai-arrival').getByRole('button', { name: 'Open' }).click({ timeout: 5000 });
}

/** Waits until `check` holds, and gives what it answered; fails when it never does. */
export async function until(check, ms = 10000, what = 'what was waited for did not come') {
  const end = Date.now() + ms;
  for (;;) {
    const v = await check();
    if (v) return v;
    if (Date.now() > end) throw new Error(what);
    await new Promise((r) => setTimeout(r, 100));
  }
}

/** A skip that says out loud what is left unproven, and how to run it. */
export const unproven = (name, what) => `NOT VERIFIED: ${what} (set CONDUIT_E2E_${name} to run it)`;

/** A screenshot to look at, where `CONDUIT_SHOTS` names a folder for them. */
export async function shot(page, name, options = {}) {
  if (process.env.CONDUIT_SHOTS) await page.screenshot({ path: join(process.env.CONDUIT_SHOTS, `${name}.png`), ...options });
}

/** No payload on the page ran, became an element, or changed an object all others are made of. */
export async function clean(page, where) {
  await page.waitForTimeout(500);
  assert.notEqual(await page.title(), 'PWNED', `${where}: a payload ran`);
  const found = await page.evaluate(() => ({
    elements: [
      ...document.querySelectorAll(
        'img[src="x"], svg[onload], iframe, mglyph, [onerror], [onload], [srcdoc], a[href^="javascript:" i], body script',
      ),
    ].map((e) => e.outerHTML.slice(0, 120)),
    // eslint-disable-next-line no-proto
    polluted: [({}).polluted, Object.prototype.polluted, [].polluted, ({}).html].filter((v) => v !== undefined),
  }));
  assert.deepEqual(found.elements, [], `${where}: a payload became an element`);
  assert.deepEqual(found.polluted, [], `${where}: Object.prototype was polluted`);
  assert.deepEqual(page.errors, [], `${where}: ${page.errors.join(' | ')}`);
}
