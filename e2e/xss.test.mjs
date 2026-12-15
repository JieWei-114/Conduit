// Attack tests: what comes from OUTSIDE (a server's response, a broker's message, a database row,
// a Redis value, a gRPC reply, a stream event) is shown as text in Conduit's window, never run as
// HTML or script, and a `__proto__` key in it never reaches Object.prototype. One test per panel
// and source. Each first proves the payload is on screen AS TEXT (so a panel that shows nothing
// cannot pass), opens what can be opened (trees, cells, details), then checks the page is clean.
//
// IF ONE OF THESE FAILS, a hostile server can run script in the window that holds the session
// key and every saved secret. Do not loosen the test: find the sink (dangerouslySetInnerHTML, an
// href built from data, a merge that walks keys) and make it render text again.
//
// The HTTP, WS/SSE and Diag parts need nothing running: they use Conduit's own webhook receiver
// and a small hostile server started here. The others run only when their service is named
// (see e2e/README.md); gRPC uses a moul/grpcbin container:
//
//   CONDUIT_E2E_GRPC  127.0.0.1:9000   (plaintext, reflection)

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { createServer } from 'node:http';
import { launchBrowser, service, startConduit } from './lib/conduit.mjs';
import { cleanUp, deleteKafkaTopics, deletePulsarTopics } from './lib/brokers.mjs';

const PG = service('POSTGRES');
const MY = service('MYSQL');
const MONGO = service('MONGO');
const REDIS = service('REDIS');
const KAFKA = service('KAFKA');
const PULSAR = service('PULSAR');
const GRPC = service('GRPC');
const T = `e2e_${process.pid}`;

const unproven = (name, what) => `NOT VERIFIED: ${what} (set CONDUIT_E2E_${name} to run it)`;

/** The JSON value a hostile server answers with: HTML strings, a `javascript:` link, keys that
 *  pollute a careless merge, and an integer too big for a number (the exact-integer parser). */
const JSON_PAYLOAD = JSON.stringify({
  html: '<img src=x onerror="document.title=\'PWNED\'">',
  link: "javascript:document.title='PWNED'",
  big: '__BIG__',
}).replace('"__BIG__"', '12345678901234567890').replace(
  '{',
  '{"__proto__":{"polluted":"yes","html":"<svg onload=alert(1)>"},"constructor":{"prototype":{"polluted":"yes"}},',
);

const PAYLOADS = [
  // the ones security.test.mjs section 5 uses
  '<img src=x onerror="document.title=\'PWNED\'">',
  '<svg onload="document.title=\'PWNED\'"></svg>',
  '"><script>document.title="PWNED"</script>',
  'javascript:document.title="PWNED"',
  '<a href="javascript:document.title=\'PWNED\'">x</a>',
  // React and viewer sinks
  '<iframe srcdoc="<script>parent.document.title=\'PWNED\'</script>"></iframe>',
  '<math><mtext><table><mglyph><style><img src=x onerror="document.title=\'PWNED\'">',
  // line and paragraph separators, a zero-width space, a right-to-left override: they end a JS
  // string literal in some places and reorder text in others
  '  ​‮</script><script>document.title="PWNED"</script>',
  JSON_PAYLOAD,
  // a very long line
  `${'A'.repeat(20000)}<img src=x onerror="document.title='PWNED'">`,
];
/** Payloads for names (keys, columns, headers, collections): no dot, colon or quote, so every
 *  store takes them as they are. A run shows up as a dialog. */
const NAME_PAYLOADS = ['<img src=x onerror=alert(1)>', '<svg onload=alert(1)>'];
/** Header values must be visible ASCII. */
const ASCII = PAYLOADS.slice(0, 7);

let c;
let browser;
let hostile; // the hostile server's base URL
let hostileServer;
before(async () => {
  c = await startConduit();
  browser = await launchBrowser();
  hostileServer = await startHostile();
  hostile = `127.0.0.1:${hostileServer.address().port}`;
});
after(async () => {
  hostileServer?.closeAllConnections?.();
  hostileServer?.close();
  // the hostile records' topic, so nothing is left on the sandbox broker; each step runs even
  // when one before it fails
  await cleanUp([
    ['browser', async () => browser?.close()],
    ['Conduit', async () => c?.stop()],
    KAFKA && ['Kafka topics', () => deleteKafkaTopics(KAFKA, [`${T}-xss`])],
    PULSAR && ['Pulsar topics', () => deletePulsarTopics(PULSAR.replace(/^pulsar(\+ssl)?:\/\//, 'http://').replace(/:\d+$/, ':8080'), [`persistent://public/default/${T}-xss`])],
  ]);
});

/** Poll `check` until it is true or `ms` pass; the last value either way. */
async function until(check, ms = 10000) {
  const end = Date.now() + ms;
  let v = await check();
  while (!v && Date.now() < end) {
    await new Promise((r) => setTimeout(r, 150));
    v = await check();
  }
  return v;
}

/** The payload is on screen as text: what makes the clean check below mean something. */
async function showsText(scope, text, where) {
  const ok = await until(async () => (await scope.getByText(text, { exact: false }).count()) >= 1);
  assert.ok(ok, `${where}: ${JSON.stringify(text.slice(0, 40))} is not shown as text, so the test proves nothing`);
}

/** Nothing ran, nothing became an element, nothing was polluted. */
async function clean(page, where) {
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

/** Open every collapsed JSON tree node in `scope` (a few rounds: opening one shows more). */
async function expandTrees(scope) {
  for (let round = 0; round < 4; round++) {
    const closed = scope.locator('.jtree [aria-expanded="false"]');
    const n = await closed.count();
    if (!n) return;
    for (let i = n - 1; i >= 0; i--) await closed.nth(i).click();
  }
}

/** Seed (only while no page is open), open the panel, run `fn`, close. */
async function onPanel(tab, seed, fn) {
  if (seed) await c.seed(seed);
  const page = await c.page(browser, { tab });
  try {
    await fn(page, page.getByRole('tabpanel', { name: tab }));
  } finally {
    await page.context().close();
  }
}

// ── a hostile server: HTTP headers, a redirect, SSE, and WebSocket ──────────────────────────

function wsFrame(text) {
  const data = Buffer.from(text);
  const len = data.length;
  const head = len < 126 ? Buffer.from([0x81, len]) : len < 65536 ? Buffer.from([0x81, 126, len >> 8, len & 255]) : null;
  if (!head) {
    const h = Buffer.alloc(10);
    h[0] = 0x81;
    h[1] = 127;
    h.writeBigUInt64BE(BigInt(len), 2);
    return Buffer.concat([h, data]);
  }
  return Buffer.concat([head, data]);
}

function startHostile() {
  const server = createServer((req, res) => {
    const evil = { 'x-evil': ASCII[0], 'x-evil-2': ASCII[5], 'x-link': "javascript:document.title='PWNED'" };
    if (req.url === '/headers') {
      res.writeHead(200, { ...evil, 'content-type': 'application/json' });
      res.end(JSON_PAYLOAD);
    } else if (req.url === '/redirect') {
      res.writeHead(302, { location: "javascript:document.title='PWNED'", ...evil });
      res.end(PAYLOADS[0]);
    } else if (req.url === '/fail') {
      res.writeHead(500, evil);
      res.end(PAYLOADS[0]);
    } else if (req.url === '/sse') {
      res.writeHead(200, { ...evil, 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
      // an event name and id that are payloads too
      for (const p of PAYLOADS) {
        const data = p.replace(/[\r\n]/g, ' ');
        res.write(`event: ${NAME_PAYLOADS[0]}\nid: ${NAME_PAYLOADS[1]}\ndata: ${data}\n\n`);
      }
      // left open, as a stream is
    } else {
      res.writeHead(404);
      res.end();
    }
  });
  server.on('upgrade', (req, socket) => {
    if (req.url !== '/ws') {
      // a refusal, whose body the panel shows
      socket.end(`HTTP/1.1 401 Unauthorized\r\ncontent-type: text/html\r\nx-evil: ${ASCII[0]}\r\nconnection: close\r\n\r\n${PAYLOADS.slice(0, 7).join('\n')}`);
      return;
    }
    const accept = createHash('sha1').update(`${req.headers['sec-websocket-key']}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest('base64');
    socket.write(
      `HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: Upgrade\r\nsec-websocket-accept: ${accept}\r\nx-evil: ${ASCII[0]}\r\n\r\n`,
    );
    for (const p of PAYLOADS) socket.write(wsFrame(p));
    socket.on('data', () => {}); // the client's frames are ignored
    socket.on('error', () => {});
  });
  return new Promise((ok) => server.listen(0, '127.0.0.1', () => ok(server)));
}

// ── HTTP ────────────────────────────────────────────────────────────────────────────────

describe('HTTP: a hostile response is shown as text', () => {
  const send = async (panel, url) => {
    await panel.getByRole('textbox', { name: 'URL' }).fill(url);
    await panel.getByRole('button', { name: 'Send', exact: true }).click();
  };
  const receiver = () => `http://127.0.0.1:${c.receiverPort}/api/webhook/in/x`;

  it('an HTML body, every payload', async () => {
    await c.api('/api/webhook/config', { method: 'POST', body: { status: 200, contentType: 'text/html', body: PAYLOADS.join('\n') } });
    await onPanel('HTTP', null, async (page, panel) => {
      await send(panel, receiver());
      await showsText(panel, '<img src=x', 'http html body');
      await showsText(panel, '<math><mtext>', 'http html body');
      await showsText(panel, '<iframe srcdoc', 'http html body');
      await clean(page, 'http html body');
    });
  });

  it('a JSON body with HTML strings and a __proto__ key, in the tree, pretty and raw views', async () => {
    await c.api('/api/webhook/config', { method: 'POST', body: { status: 200, contentType: 'application/json', body: JSON_PAYLOAD } });
    await onPanel('HTTP', null, async (page, panel) => {
      await send(panel, receiver());
      for (const view of ['Tree', 'Pretty', 'Raw']) {
        await panel.getByRole('button', { name: view, exact: true }).click();
        if (view === 'Tree') {
          await expandTrees(panel);
          await showsText(panel, '__proto__:', 'http json tree');
          await showsText(panel, 'constructor:', 'http json tree');
          await showsText(panel, '12345678901234567890', 'http json tree');
        }
        await showsText(panel, '<img src=x', `http json ${view}`);
        await showsText(panel, 'javascript:', `http json ${view}`);
        await clean(page, `http json ${view}`);
      }
    });
  });

  it('a content-type and response headers that are payloads', async () => {
    await c.api('/api/webhook/config', {
      method: 'POST',
      body: { status: 200, contentType: `text/plain; x="${NAME_PAYLOADS[0]}"`, body: 'ok' },
    });
    await onPanel('HTTP', null, async (page, panel) => {
      await send(panel, receiver());
      await panel.getByRole('button', { name: /^Headers/ }).click();
      await showsText(panel, NAME_PAYLOADS[0], 'http content-type');
      await send(panel, `http://${hostile}/headers`);
      await panel.getByText('x-evil-2', { exact: true }).waitFor({ timeout: 10000 });
      await showsText(panel, '<iframe srcdoc', 'http response headers');
      await showsText(panel, "javascript:document.title='PWNED'", 'http response headers');
      await clean(page, 'http headers');
    });
  });
});

// ── WS / SSE ────────────────────────────────────────────────────────────────────────────

describe('WS/SSE: hostile events and frames are shown as text', () => {
  const tabs = (form) => ({ 'conduit.ws.tabs.v1': { tabs: [{ id: 1, form }], activeId: 1 } });
  const connect = async (panel) => panel.getByRole('button', { name: 'Connect', exact: true }).click();

  it('server-sent events: data, event name, id and response headers', async () => {
    await onPanel('WS/SSE', tabs({ mode: 'sse', url: `http://${hostile}/sse` }), async (page, panel) => {
      await connect(panel);
      await until(async () => (await panel.locator('.feed-item').count()) > PAYLOADS.length);
      await showsText(panel, '<img src=x', 'sse data');
      await showsText(panel, '<math><mtext>', 'sse data');
      await showsText(panel, `↓ ${NAME_PAYLOADS[0]}`, 'sse event name');
      await showsText(panel, NAME_PAYLOADS[1], 'sse id');
      await showsText(panel, '<iframe srcdoc', 'sse response headers');
      await clean(page, 'sse');
    });
  });

  it('WebSocket frames', async () => {
    await onPanel('WS/SSE', tabs({ mode: 'ws', url: `ws://${hostile}/ws` }), async (page, panel) => {
      await connect(panel);
      await until(async () => (await panel.locator('.feed-item').count()) > PAYLOADS.length);
      await showsText(panel, '<img src=x', 'ws frames');
      await showsText(panel, '<math><mtext>', 'ws frames');
      await showsText(panel, '__proto__', 'ws frames');
      await clean(page, 'ws');
    });
  });

  it('the body of a refused WebSocket handshake', async () => {
    await onPanel('WS/SSE', tabs({ mode: 'ws', url: `ws://${hostile}/refuse` }), async (page, panel) => {
      await connect(panel);
      await showsText(panel, '<img src=x', 'ws refusal body');
      await showsText(panel, '<iframe srcdoc', 'ws refusal body');
      await clean(page, 'ws refusal');
    });
  });
});

// ── Diag ────────────────────────────────────────────────────────────────────────────────

describe('Diag: a health check’s redirect target is shown as text, not a link', () => {
  it('a javascript: Location and a failing endpoint', async () => {
    const urls = `http://${hostile}/redirect\nhttp://${hostile}/fail`;
    await onPanel('Diag', { 'conduit.diag.v1': { tcpHost: '', tcpPort: '', tlsHost: '', tlsPort: '443', dnsHost: '', urls } }, async (page, panel) => {
      await panel.getByRole('button', { name: 'Health board', exact: true }).click();
      await panel.getByRole('button', { name: 'Check', exact: true }).click();
      await showsText(panel, "→ javascript:document.title='PWNED'", 'diag redirect');
      await showsText(panel, 'Failed · 500', 'diag fail');
      await clean(page, 'diag');
    });
  });
});

// ── gRPC ────────────────────────────────────────────────────────────────────────────────

describe('gRPC: a hostile reply is shown as text', { skip: !GRPC && unproven('GRPC', 'gRPC replies are shown as text') }, () => {
  const [gHost, gPort] = (GRPC ?? ':').split(':');
  const seed = {
    'conduit.grpc.tabs.v1': {
      tabs: [{ id: 1, form: { transport: 'direct', methodSource: 'reflection', targetHost: gHost, targetPort: gPort, plaintext: true, rpcProtocol: 'grpc' } }],
      activeId: 1,
    },
  };
  const call = async (panel, method, body, metadata = '') => {
    await panel.getByRole('combobox', { name: 'Method', exact: true }).selectOption(method);
    await panel.getByRole('textbox', { name: 'Metadata' }).fill(metadata).catch(() => {});
    await panel.getByRole('textbox', { name: 'Request body' }).fill(body);
    await panel.getByRole('button', { name: 'Send', exact: true }).click();
    await panel.getByRole('status').first().waitFor({ timeout: 15000 });
  };

  it('echoed strings, echoed metadata, and an error message', async () => {
    await onPanel('gRPC', seed, async (page, panel) => {
      await panel.getByRole('button', { name: 'Reflect services' }).click();
      await panel.getByRole('combobox', { name: 'Service', exact: true }).selectOption('grpcbin.GRPCBin', { timeout: 15000 });

      await call(panel, 'DummyUnary', JSON.stringify({ f_string: JSON_PAYLOAD, f_strings: PAYLOADS, f_sub: { f_string: PAYLOADS[6] } }));
      await showsText(panel, '<img src=x', 'grpc echo');
      await showsText(panel, '<math><mtext>', 'grpc echo');
      await showsText(panel, '__proto__', 'grpc echo');
      await clean(page, 'grpc echo');

      await call(panel, 'HeadersUnary', '{}', `x-evil: ${ASCII[5]}\nx-evil-2: ${ASCII[0]}`);
      await showsText(panel, '<iframe srcdoc', 'grpc metadata echo');
      await clean(page, 'grpc metadata echo');

      await call(panel, 'SpecificError', JSON.stringify({ code: 3, reason: PAYLOADS[0] }));
      await showsText(panel, '<img src=x', 'grpc error message');
      await clean(page, 'grpc error message');
    });
  });
});

// ── DB ──────────────────────────────────────────────────────────────────────────────────

const sql = (driver, url, query) => c.api('/api/db/query', { method: 'POST', body: { driver, url, query } });
const setup = async (driver, url, query) => {
  const r = await sql(driver, url, query);
  assert.ok(r.json?.ok, `setup failed: ${query.slice(0, 200)}: ${r.text.slice(0, 300)}`);
};
/** A string literal: '' for a quote (both Postgres and MySQL take it). */
const lit = (s) => `'${s.replace(/'/g, "''")}'`;

/** Run `query` in the DB panel and check the rows, the JSON view and an expanded long cell. */
async function dbPanel(driver, url, query, where, more) {
  const seed = { 'conduit.db.tabs.v1': { tabs: [{ id: 1, form: { driver, url, query } }], activeId: 1 } };
  await onPanel('DB', seed, async (page, panel) => {
    await panel.getByRole('button', { name: 'Run', exact: true }).click();
    await panel
      .locator('table.data-table')
      .waitFor({ timeout: 15000 })
      .catch(async () => assert.fail(`${where}: no rows shown: ${(await panel.locator('.right').innerText()).slice(0, 600)}`));
    // as column names and as values
    for (const n of NAME_PAYLOADS) await showsText(panel.locator('thead'), n, `${where} column name`);
    await showsText(panel.locator('tbody'), '<img src=x', `${where} value`);
    await showsText(panel.locator('thead'), '__proto__', `${where} column name`);
    const long = panel.locator('td.cell-click');
    assert.ok((await long.count()) > 0, `${where}: no long cell to open`);
    for (let i = 0; i < (await long.count()); i++) {
      await long.nth(i).click();
      const dialog = page.getByRole('dialog', { name: 'Cell value' });
      await dialog.waitFor();
      await clean(page, `${where} cell ${i}`);
      await dialog.getByRole('button', { name: 'Close' }).click();
    }
    await panel.getByRole('button', { name: 'JSON', exact: true }).click();
    await showsText(panel, '<math><mtext>', `${where} JSON view`);
    await clean(page, `${where} rows`);
    if (more) await more(page, panel);
  });
}

describe('PostgreSQL: hostile rows, column names and table names are shown as text', { skip: !PG && unproven('POSTGRES', 'PostgreSQL rows are shown as text') }, () => {
  const table = `${T}${NAME_PAYLOADS[1]}`;
  const qi = (s) => `"${s.replace(/"/g, '""')}"`;
  before(() => setup('postgres', PG, `create table ${qi(table)} (id int)`));
  after(() => sql('postgres', PG, `drop table if exists ${qi(table)}`));

  it('values, names, json and jsonb', async () => {
    const query = `select ${PAYLOADS.slice(0, 8).map((p, i) => `${lit(p)} as v${i}`).join(', ')},
      ${lit(PAYLOADS[0])} as ${qi(NAME_PAYLOADS[0])}, ${lit(PAYLOADS[1])} as ${qi(NAME_PAYLOADS[1])},
      ${lit(JSON_PAYLOAD)}::jsonb as "__proto__", ${lit(JSON_PAYLOAD)}::json as "constructor", ${lit(PAYLOADS[9])} as long`;
    await dbPanel('postgres', PG, query, 'postgres', async (page, panel) => {
      await panel.getByRole('button', { name: 'List tables' }).click();
      await panel.getByRole('textbox', { name: 'Filter tables' }).fill(T);
      await showsText(panel.locator('.keylist'), NAME_PAYLOADS[1], 'postgres table name');
      await panel.locator('.keylist .keyrow').first().click(); // runs a query that fails on the name
      await page.waitForTimeout(1500);
      await clean(page, 'postgres table list');
    });
  });
});

describe('MySQL: hostile rows and column names are shown as text', { skip: !MY && unproven('MYSQL', 'MySQL rows are shown as text') }, () => {
  it('values, names and json', async () => {
    const qi = (s) => `\`${s.replace(/`/g, '``')}\``;
    // MySQL reads a backslash in a string literal as an escape
    const lit = (s) => `'${s.replace(/\\/g, '\\\\').replace(/'/g, "''")}'`;
    const query = `select ${PAYLOADS.slice(0, 8).map((p, i) => `${lit(p)} as v${i}`).join(', ')},
      ${lit(PAYLOADS[0])} as ${qi(NAME_PAYLOADS[0])}, ${lit(PAYLOADS[1])} as ${qi(NAME_PAYLOADS[1])},
      cast(${lit(JSON_PAYLOAD)} as json) as \`__proto__\`, ${lit(JSON_PAYLOAD)} as \`constructor\`, ${lit(PAYLOADS[9])} as \`long\``;
    await dbPanel('mysql', MY, query, 'mysql');
  });
});

describe('MongoDB: hostile documents and collection names are shown as text', { skip: !MONGO && unproven('MONGO', 'MongoDB documents are shown as text') }, () => {
  const coll = `${T}${NAME_PAYLOADS[0]}`;
  before(async () => {
    const doc = { _id: 1, v: PAYLOADS.slice(0, 8), math: PAYLOADS[6], [NAME_PAYLOADS[0]]: PAYLOADS[0], [NAME_PAYLOADS[1]]: PAYLOADS[1], long: PAYLOADS[9] };
    // JSON.parse keeps "__proto__" as an own key; the text sent says it as written
    const text = JSON.stringify({ command: { insert: coll, documents: [doc] } }).replace(
      '"_id":1,',
      // BSON has no unsigned 64-bit integer: the big one is cut to fit a signed one
      `"_id":1,"__proto__":${JSON_PAYLOAD.replace('12345678901234567890', '1234567890123456789')},"constructor":{"prototype":{"polluted":"yes"}},`,
    );
    await setup('mongodb', MONGO, text);
  });
  after(() => sql('mongodb', MONGO, JSON.stringify({ command: { drop: coll } })));

  it('fields, field names, nested __proto__, and the collection name', async () => {
    await dbPanel('mongodb', MONGO, JSON.stringify({ collection: coll, filter: {}, limit: 20 }), 'mongo', async (page, panel) => {
      await panel.getByRole('button', { name: 'List collections' }).click();
      await panel.getByRole('textbox', { name: 'Filter tables' }).fill(T);
      await showsText(panel.locator('.keylist'), NAME_PAYLOADS[0], 'mongo collection name');
      await panel.locator('.keylist .keyrow').first().click();
      await panel.getByRole('button', { name: 'Table', exact: true }).click();
      await panel
        .locator('table.data-table')
        .waitFor({ timeout: 15000 })
        .catch(async () => assert.fail(`mongo collection: no rows shown: ${(await panel.locator('.right').innerText()).slice(0, 600)}`));
      await clean(page, 'mongo collection list');
    });
  });
});

// ── Redis ───────────────────────────────────────────────────────────────────────────────

describe('Redis: hostile key names and values are shown as text', { skip: !REDIS && unproven('REDIS', 'Redis values are shown as text') }, () => {
  const cmd = (args) => c.api('/api/redis/cmd', { method: 'POST', body: { url: REDIS, args } });
  const keys = {
    str: `${T}:${NAME_PAYLOADS[0]}`,
    json: `${T}:${NAME_PAYLOADS[1]}`,
    hash: `${T}:hash`,
    list: `${T}:list`,
    set: `${T}:set`,
    zset: `${T}:zset`,
    stream: `${T}:stream`,
  };
  before(async () => {
    for (const k of Object.values(keys)) await cmd(['DEL', k]);
    const steps = [
      ['SET', keys.str, PAYLOADS.slice(0, 8).join('\n')],
      ['SET', keys.json, JSON_PAYLOAD],
      ['HSET', keys.hash, NAME_PAYLOADS[0], PAYLOADS[0], '__proto__', JSON_PAYLOAD, 'constructor', PAYLOADS[6]],
      ['RPUSH', keys.list, ...PAYLOADS],
      ['SADD', keys.set, ...PAYLOADS.slice(0, 7)],
      ['ZADD', keys.zset, '1', PAYLOADS[0], '2', PAYLOADS[6]],
      ['XADD', keys.stream, '*', NAME_PAYLOADS[0], PAYLOADS[0], '__proto__', JSON_PAYLOAD],
    ];
    for (const s of steps) {
      const r = await cmd(s);
      assert.ok(r.json?.ok !== false, `setup ${s[0]}: ${r.text.slice(0, 200)}`);
    }
  });
  after(async () => {
    for (const k of Object.values(keys)) await cmd(['DEL', k]);
  });

  it('the key browser and every type of value', async () => {
    const u = new URL(REDIS);
    const seed = { 'conduit.redis.last.v2': { host: u.hostname, port: u.port || '6379', username: '', password: '', db: '', tls: false, insecure: false } };
    await onPanel('Redis', seed, async (page, panel) => {
      await panel.getByRole('textbox', { name: 'Key or prefix' }).fill(`${T}:`);
      await panel.getByRole('button', { name: 'Scan', exact: true }).click();
      const rows = panel.locator('.keylist .keyrow');
      await until(async () => (await rows.count()) >= Object.keys(keys).length);
      for (const n of NAME_PAYLOADS) await showsText(panel.locator('.keylist'), n, 'redis key name');
      await clean(page, 'redis key list');
      // open each key, and check what it showed as text
      for (const [name, texts] of [
        [NAME_PAYLOADS[0], ['<img src=x', '<math><mtext>', '<iframe srcdoc']],
        [NAME_PAYLOADS[1], ['__proto__', 'javascript:']],
        ['hash', ['constructor', '__proto__', NAME_PAYLOADS[0]]],
        ['list', ['<math><mtext>', 'AAAAAAAA']],
        ['set', ['<iframe srcdoc']],
        ['zset', ['<math><mtext>']],
        ['stream', ['__proto__', NAME_PAYLOADS[0]]],
      ]) {
        await panel.locator('.keylist .kname').getByText(name, { exact: true }).click();
        await panel.locator('.keyrow-active .kname').getByText(name, { exact: true }).waitFor(); // its value, not the last one
        for (const t of texts) await showsText(panel.locator('.right'), t, `redis ${name}`);
        await clean(page, `redis ${name}`);
      }
      // the JSON value unformatted too
      await panel.locator('.keylist .kname').getByText(NAME_PAYLOADS[1], { exact: true }).click();
      await panel.locator('.keyrow-active .kname').getByText(NAME_PAYLOADS[1], { exact: true }).waitFor();
      await panel.getByRole('button', { name: 'Format JSON' }).click();
      await showsText(panel.locator('.right'), '{"__proto__":{"polluted"', 'redis raw JSON');
      await clean(page, 'redis raw JSON');
      await panel.getByRole('button', { name: 'Format JSON' }).click();
    });
  });
});

// ── Kafka ───────────────────────────────────────────────────────────────────────────────

describe('Kafka: hostile records are shown as text', { skip: !KAFKA && unproven('KAFKA', 'Kafka records are shown as text') }, () => {
  const topic = `${T}-xss`;
  before(async () => {
    const produce = async (body) => {
      const r = await c.api('/api/kafka/produce', { method: 'POST', body: { brokers: KAFKA, topic, ...body } });
      assert.ok(r.json?.ok, `produce: ${r.text.slice(0, 300)}`);
    };
    await produce({ key: NAME_PAYLOADS[0], value: PAYLOADS.slice(0, 8).join('\n'), headers: { [NAME_PAYLOADS[1]]: PAYLOADS[0], constructor: PAYLOADS[6] } });
    // a header named __proto__: sent as written
    const raw = JSON.stringify({ brokers: KAFKA, topic, key: 'k', value: JSON_PAYLOAD, headers: { x: '1' } }).replace('{"x":"1"}', `{"__proto__":${JSON.stringify(PAYLOADS[5])}}`);
    const r = await c.api('/api/kafka/produce', { method: 'POST', body: raw });
    assert.ok(r.json?.ok, `produce: ${r.text.slice(0, 300)}`);
    await produce({ value: PAYLOADS[9] });
  });

  it('key, value (JSON and text), headers', async () => {
    const seed = {
      'conduit.kafka.conn.v1': { brokers: KAFKA },
      'conduit.kafka.tabs.v1': { tabs: [{ id: 1, topic, fromBeginning: true }], activeId: 1 },
    };
    await onPanel('Kafka', seed, async (page, panel) => {
      await panel.getByRole('button', { name: 'Connect', exact: true }).click();
      assert.ok(await until(async () => (await panel.locator('.feed-item').count()) >= 3, 30000), 'the records did not arrive');
      await showsText(panel, `key ${NAME_PAYLOADS[0]}`, 'kafka key');
      await showsText(panel, `${NAME_PAYLOADS[1]}: <img src=x`, 'kafka header');
      await showsText(panel, '__proto__: <iframe srcdoc', 'kafka __proto__ header');
      await showsText(panel, '<math><mtext>', 'kafka value');
      await showsText(panel, '"__proto__"', 'kafka JSON value');
      await clean(page, 'kafka');
      await panel.getByRole('button', { name: 'Disconnect' }).click();
    });
  });
});

// ── Pulsar ──────────────────────────────────────────────────────────────────────────────

describe('Pulsar: hostile messages are shown as text', { skip: !PULSAR && unproven('PULSAR', 'Pulsar messages are shown as text') }, () => {
  const topic = `persistent://public/default/${T}-xss`;
  it('payload (JSON and text), key, properties', async () => {
    const seed = {
      'conduit.pulsar.last.v1': { name: '', serviceUrl: PULSAR, authType: 'none' },
      'conduit.pulsar.tabs.v1': { tabs: [{ id: 1, topic, subscription: '', subType: 'Exclusive', position: 'latest' }], activeId: 1 },
    };
    await onPanel('Pulsar', seed, async (page, panel) => {
      await panel.getByRole('button', { name: 'Connect', exact: true }).click();
      await panel.getByRole('button', { name: 'Disconnect' }).waitFor({ timeout: 30000 });
      await page.waitForTimeout(1500);
      const produce = async (body) => {
        const text = typeof body === 'string' ? body : JSON.stringify({ conn: { serviceUrl: PULSAR, authType: 'none' }, topic, ...body });
        const r = await c.api('/api/pulsar/produce', { method: 'POST', body: text });
        assert.ok(r.json?.ok, `produce: ${r.text.slice(0, 300)}`);
      };
      await produce({ payload: PAYLOADS.slice(0, 8).join('\n'), key: NAME_PAYLOADS[0], properties: { [NAME_PAYLOADS[1]]: PAYLOADS[0] } });
      await produce(
        JSON.stringify({ conn: { serviceUrl: PULSAR, authType: 'none' }, topic, payload: JSON_PAYLOAD, properties: { x: '1' } }).replace(
          '{"x":"1"}',
          `{"__proto__":${JSON.stringify(PAYLOADS[5])}}`,
        ),
      );
      await produce({ payload: PAYLOADS[9] });
      assert.ok(await until(async () => (await panel.locator('.feed-item').count()) >= 3, 30000), 'the messages did not arrive');
      await showsText(panel, `key ${NAME_PAYLOADS[0]}`, 'pulsar key');
      await showsText(panel, NAME_PAYLOADS[1], 'pulsar property');
      await showsText(panel, '<math><mtext>', 'pulsar payload');
      await showsText(panel, '"__proto__"', 'pulsar JSON payload');
      await clean(page, 'pulsar');
      await panel.getByRole('button', { name: 'Disconnect' }).click();
    });
  });
});
