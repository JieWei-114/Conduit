// Files and web pages kept and read by Conduit, and answered from. The AI is a stand-in on the
// PATH (as in ask.test.mjs); the site is served here, which the test server alone is told to allow.
import assert from 'node:assert/strict';
import { after, before, describe, it } from 'node:test';
import { createServer } from 'node:http';
import { chmodSync, existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { launchBrowser, startConduit, tempDir } from './lib/conduit.mjs';

let c, browser, page, home, site, base;
const mac = process.platform === 'darwin';
const hits = [];
const api = async (path, o) => (await c.api(`/api/ai-panel${path}`, o)).json;
const add = async (name, bytes) => (await api(`/sources?name=${encodeURIComponent(name)}`, { method: 'POST', body: bytes })).value;
const says = (sentences, missing = '') => writeFileSync(join(home, 'answer.json'), JSON.stringify([{ type: 'result', is_error: false, structured_output: { searches: ['x'], sentences, missing } }]));
const read = async (id) => {
  for (let i = 0; i < 200; i++) {
    const v = (await api(`/sources/${id}`)).value;
    if (v.file.state !== 'reading') return v;
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error('still reading after 20 s');
};
const text = async (id, n = 1) => (await api(`/sources/${id}/pages/${n}`)).value.text;

/** A PDF of one page a list of [x, y, words], as a program would write it. */
function pdf(...pages) {
  const objects = ['<< /Type /Catalog /Pages 2 0 R >>', '', '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>'];
  const kids = pages.map((bits) => {
    const s = bits.map(([x, y, t]) => `BT /F1 12 Tf ${x} ${y} Td (${t}) Tj ET`).join('\n');
    objects.push(`<< /Length ${s.length} >>\nstream\n${s}\nendstream`);
    objects.push(`<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 400] /Resources << /Font << /F1 3 0 R >> >> /Contents ${objects.length} 0 R >>`);
    return `${objects.length} 0 R`;
  });
  objects[1] = `<< /Type /Pages /Kids [${kids.join(' ')}] /Count ${kids.length} >>`;
  let out = '%PDF-1.4\n';
  const at = objects.map((o, i) => {
    const here = out.length;
    out += `${i + 1} 0 obj\n${o}\nendobj\n`;
    return here;
  });
  const xref = out.length;
  out += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n${at.map((a) => `${String(a).padStart(10, '0')} 00000 n \n`).join('')}trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF`;
  return Buffer.from(out, 'latin1');
}

let engines;
const searched = [];
before(async () => {
  home = tempDir('conduit-sources-e2e');
  mkdirSync(join(home, 'bin'));
  writeFileSync(join(home, 'bin/claude'), `#!/bin/sh\ncat > "${home}/in.txt"\nprintf '%s\\n' "$@" > "${home}/args.txt"\ncat "${home}/answer.json"\n`);
  chmodSync(join(home, 'bin/claude'), 0o755);
  writeFileSync(join(home, '.profile'), `export PATH="${home}/bin:/usr/bin:/bin"\n`);
  const long = 'Parcels to the islands leave every Tuesday and take nine working days to arrive. '.repeat(5);
  const pages = {
    '/robots.txt': ['text/plain', 'User-agent: *\nDisallow: /docs/private'],
    '/docs/start': ['text/html', `<title>Shipping</title><nav>Log in</nav><article><h1>Shipping</h1><p>${long}</p><a href="/docs/prices">Prices</a> <a href="private">Private</a> <a href="/other">Other</a></article>`],
    '/docs/prices': ['text/html', `<title>Prices</title><article><h1>Prices</h1><p>A parcel costs 14 ringgit. ${long}</p></article>`],
    '/docs/private': ['text/html', '<title>Private</title>not for programs'],
    '/drawn': ['text/html', '<title>Rates</title><div id="app"></div><script>setTimeout(() => { document.getElementById("app").innerHTML = "<p>" + "One ounce costs 3579 dollars. ".repeat(10) + "</p>"; }, 300)</script>'],
    '/other': ['text/html', '<title>Other</title>not under it'],
  };
  site = createServer((q, r) => {
    hits.push(q.url);
    const p = pages[q.url];
    r.writeHead(p ? 200 : 404, { 'content-type': p?.[0] ?? 'text/plain' }).end(p?.[1] ?? 'no');
  });
  await new Promise((r) => site.listen(0, '127.0.0.1', r));
  base = `http://127.0.0.1:${site.address().port}`;
  // Serper, Tavily and a SearXNG of the user's own
  engines = createServer((q, r) => {
    const key = q.headers['x-api-key'] ?? q.headers.authorization?.replace('Bearer ', '');
    const [, who, what] = q.url.split(/[/?]/);
    searched.push(`${who} ${what} ${key ?? 'no key'}`);
    const say = (status, v) => r.writeHead(status, { 'content-type': 'application/json' }).end(JSON.stringify(v));
    if (who !== 'searx' && key !== 'good-key-1234567') return say(403, { message: `Unauthorized ${key}` });
    if (what === 'account') return say(200, { balance: 2412 });
    if (what === 'usage') return say(200, { key: { usage: 5, limit: null }, account: { plan_usage: 100, plan_limit: 1000 } });
    const hit = { title: `From ${who}`, url: 'https://found.example/a', link: 'https://found.example/a', content: 'parcel prices', snippet: 'parcel prices' };
    say(200, { organic: [hit], results: [hit] });
  });
  await new Promise((ok) => engines.listen(0, '127.0.0.1', ok));
  c = await startConduit({ env: { HOME: home, SHELL: '/bin/sh', CONDUIT_TEST_WEB: '1', CONDUIT_TEST_SEARCH: `http://127.0.0.1:${engines.address().port}` } });
  browser = await launchBrowser();
});
after(async () => {
  await browser?.close();
  await c?.stop();
  site?.close();
  engines?.close();
});

describe('files kept and read', () => {
  it('reads a table with each value under its column, and works out its sums itself', async () => {
    const rows = Array.from({ length: 12 }, (_, i) => `${i % 2 ? 'North' : 'South'},${i + 1},"1,000.50"`).join('\n');
    const { file, had } = await add('sales.csv', Buffer.from(`Region,Units,Price\n${rows}\n`));
    assert.equal(had, false);
    const v = await read(file.id);
    assert.deepEqual(v.pages.map((p) => p.label), ['totals', 'totals by Region', 'rows 2–13']);
    assert.match(await text(file.id, 2), /North \| 6 \| 42 \| 6003\nSouth \| 6 \| 36 \| 6003/);
    // the same bytes under another name are not kept twice
    const again = await add('copy of sales.csv', Buffer.from(`Region,Units,Price\n${rows}\n`));
    assert.deepEqual([again.had, again.file.id], [true, file.id]);
    assert.equal(readdirSync(join(c.dir, 'conduit-files')).filter((f) => /^[0-9a-f]{64}$/.test(f)).length, 1);
  });

  it('reads a PDF by where its words stand, not the order they are written in', { skip: !mac }, async () => {
    // all the jobs, then all the pay, as many programs write a table
    const { file } = await add('pay.pdf', pdf([[50, 300, 'Clerk'], [50, 280, 'Driver'], [50, 260, 'Welder'], [300, 300, '1,500'], [300, 260, '3,100'], [300, 280, '2,200']], [[50, 300, 'The second page says that leave is twelve days']]));
    const v = await read(file.id);
    assert.deepEqual([v.file.state, v.pages.map((p) => p.label), v.file.seen], ['ready', ['p. 1', 'p. 2'], 0]);
    assert.equal(await text(file.id, 1), 'Clerk | 1,500\nDriver | 2,200\nWelder | 3,100');
    const look = await c.api(`/api/ai-panel/sources/${file.id}/pages/2/picture`);
    assert.equal(look.headers.get('content-type'), 'image/jpeg');
  });

  it('reads a picture of a page, and says it was one', { skip: !mac }, async () => {
    const p = await browser.newPage({ viewport: { width: 700, height: 300 }, deviceScaleFactor: 2 });
    await p.setContent('<body style="font:28px Helvetica;padding:40px"><p>Invoice 20731</p><p>The deposit is due on 14 March</p></body>');
    const { file } = await add('photo.png', await p.screenshot());
    await p.close();
    const v = await read(file.id);
    assert.equal(v.file.seen, 1);
    assert.match(await text(file.id), /Invoice 20731[\s\S]*due on 14 March/);
  });

  it('says why a file cannot be read, and refuses what it does not read before it is sent', async () => {
    const { file } = await add('cut.pdf', Buffer.from('%PDF-1.4 cut short'));
    const v = await read(file.id);
    assert.equal(v.file.state, 'error');
    assert.match(v.file.error, mac ? /damaged/ : /Mac/);
    const no = await api('/sources?name=tune.mp3', { method: 'POST', body: Buffer.from('x') });
    assert.match(no.error, /does not read \.mp3/);
    assert.match((await api('/sources?name=empty.txt', { method: 'POST', body: Buffer.alloc(0) })).error, /empty/);
    assert.ok(!readdirSync(join(c.dir, 'conduit-files')).some((f) => f.endsWith('.part')), 'a part is left behind');
  });

  it('answers from files with the page, never from one hidden from the AI', async () => {
    const { file } = await add('handbook.txt', Buffer.from('Uniforms are washed on Fridays by the laundry. password: Hunter2-Zebra-91x\n'));
    await read(file.id);
    const ref = `F${file.id}P1`;
    says([{ text: 'On Fridays.', sources: [{ note: ref, quote: 'Uniforms are washed on Fridays' }] }]);
    const r = (await api('/notes/ask', { method: 'POST', body: { q: 'when are uniforms washed?' } })).value;
    assert.deepEqual(r.sentences[0].sources, [{ ref, quote: 'Uniforms are washed on Fridays', found: true }]);
    assert.equal(r.pages.find((p) => p.ref === ref).name, 'handbook.txt');
    const given = readFileSync(join(home, 'in.txt'), 'utf8');
    assert.ok(given.includes('Uniforms') && !given.includes('Hunter2'), 'a password was sent');
    const byTool = (await c.mcp('source_read', { id: ref })).text;
    assert.ok(byTool.includes('Uniforms') && !byTool.includes('Hunter2'), 'a password was given to an assistant');
    await api(`/sources/${file.id}`, { method: 'PATCH', body: { hidden: true } });
    await api('/notes/ask', { method: 'POST', body: { q: 'when are uniforms washed?' } });
    assert.ok(!readFileSync(join(home, 'in.txt'), 'utf8').includes('laundry'), 'a hidden file was sent');
    await api(`/sources/${file.id}`, { method: 'PATCH', body: { hidden: false } });
  });
});

describe('files given to a chat in Henchmen', () => {
  const chat = '0b0e7a5e-6f0e-4b8e-9d61-3a1f6c1f2a10';
  let made;
  const chatApp = async (path, o = {}, key) => {
    made ??= (await api('/rules/tokens', { method: 'POST', body: { name: 'chatApp' } })).value.token;
    const token = key ?? made;
    const r = await fetch(`http://127.0.0.1:${c.port}/api/ai/files/${path}`, { ...o, headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' } });
    return { status: r.status, ...(await r.json().catch(() => ({}))) };
  };

  it('are for that chat alone, until the user adds them to the knowledge', async () => {
    const text = 'The gate code changes every quarter. '.repeat(3);
    assert.equal((await chatApp(`add?chat=${chat}&name=gate.txt`, { method: 'POST', body: text }, 'wrong')).status, 401);
    // the token every connected client holds is not one for this
    const everyones = (await c.api('/api/mcp/token')).json.token;
    assert.ok([401, 403].includes((await chatApp(`add?chat=${chat}&name=gate.txt`, { method: 'POST', body: text }, everyones)).status));
    const { file } = (await chatApp(`add?chat=${chat}&name=gate.txt`, { method: 'POST', body: text })).value;
    await read(file.id);
    const got = (await chatApp('read', { method: 'POST', body: JSON.stringify({ chat, files: [file.id], q: '', room: 5000 }) })).value;
    assert.equal(got[0].whole, true);
    assert.match(got[0].text, /gate code changes/);
    const other = chat.replace('0b0e', '1c1f');
    assert.match((await chatApp('read', { method: 'POST', body: JSON.stringify({ chat: other, files: [file.id], room: 5000 }) })).error, /another chat/);
    assert.match((await c.mcp('source_read', { id: file.ref })).text, /another chat/);
    assert.ok(!JSON.stringify((await c.mcp('source_list', {})).json).includes('gate.txt'));
    says([], 'nothing');
    await api('/notes/ask', { method: 'POST', body: { q: 'when does the gate code change?' } });
    assert.ok(!readFileSync(join(home, 'in.txt'), 'utf8').includes('every quarter'), 'Ask read it');

    await api(`/sources/${file.id}`, { method: 'PATCH', body: { shared: true } });
    assert.match((await c.mcp('source_read', { id: file.ref, q: 'gate code' })).text, /every quarter/);
    const found = (await c.mcp('source_list', { q: 'gate code quarter' })).json;
    assert.ok(found.pages.some((p) => JSON.stringify(p).includes(file.ref)), JSON.stringify(found));
    await chatApp(`forget?chat=${chat}`, { method: 'POST' });
    assert.ok((await api('/sources')).value.some((f) => f.id === file.id), 'what is in the knowledge stays');
  });

  it('go with their last chat', async () => {
    const { file } = (await chatApp(`add?chat=${chat}&name=once.txt`, { method: 'POST', body: 'Only for this once.' })).value;
    assert.equal((await chatApp(`forget?chat=${chat}`, { method: 'POST' })).value, 1);
    assert.ok(!(await api('/sources')).value.some((f) => f.id === file.id));
  });
});

describe('web pages', () => {
  it('keeps a page and those under it, as the site allows, without its menus', async () => {
    const { file } = (await api('/sources/web', { method: 'POST', body: { url: `${base}/docs/start`, pages: 10 } })).value;
    const v = await read(file.id);
    assert.deepEqual(v.pages.map((p) => p.label), ['Shipping', 'Prices']);
    assert.ok(!(await text(file.id)).includes('Log in'));
    assert.match(await text(file.id, 2), /14 ringgit/);
    assert.ok(!hits.includes('/docs/private') && !hits.includes('/other'), `asked for ${hits}`);
    assert.equal((await api('/sources/web', { method: 'POST', body: { url: `${base}/docs/start`, pages: 10 } })).value.had, true);
    // added again as one page: the others stay
    assert.equal((await api('/sources/web', { method: 'POST', body: { url: `${base}/docs/start` } })).value.file.pages, 2);
    assert.match((await api('/sources/web', { method: 'POST', body: { url: `${base}/docs/private` } })).error, /asks programs not to/);
  });

  it('keeps a page its own program draws, with what it drew', { skip: !mac }, async () => {
    const { file } = (await api('/sources/web', { method: 'POST', body: { url: `${base}/drawn` } })).value;
    assert.equal((await read(file.id)).file.state, 'ready');
    assert.match(await text(file.id), /One ounce costs 3579 dollars/);
  });

  it('never gets an address on a private network', async () => {
    for (const url of ['http://10.0.0.1/', 'http://169.254.169.254/latest/', 'http://192.168.1.1']) assert.match((await api('/sources/web', { method: 'POST', body: { url } })).error, /private network/, url);
  });

  it('answers from the web: sends the question alone, and looks for each quote on the page itself', async () => {
    says([
      { text: 'A parcel costs 14 ringgit.', sources: [{ note: `${base}/docs/prices`, quote: 'A parcel costs 14 ringgit' }] },
      { text: 'It is free on Sundays.', sources: [{ note: `${base}/docs/prices`, quote: 'free on Sundays for members' }] },
    ]);
    page = await c.page(browser, { tab: 'AI' });
    await page.getByRole('navigation', { name: 'AI panel' }).getByRole('button', { name: 'Notes' }).click();
    await page.getByLabel('Find notes', { exact: true }).fill('what does a parcel cost?');
    // the notes send the question on to Web
    await page.getByRole('button', { name: 'Ask the web instead' }).click();
    await page.getByRole('button', { name: 'Ask an AI' }).click();
    const said = page.getByRole('region', { name: 'Answer from the web' });
    await said.getByText('A parcel costs 14 ringgit.').waitFor();
    assert.match(await said.locator('.ask-unsure').innerText(), /free on Sundays[\s\S]*not found on the page/);
    const [given, args] = ['in.txt', 'args.txt'].map((f) => readFileSync(join(home, f), 'utf8'));
    assert.ok(given.includes('what does a parcel cost?') && !given.includes('Uniforms'), given);
    assert.match(args, /--tools\nWebSearch\n/);
    await said.getByRole('button', { name: 'Keep the page' }).click();
    await said.getByRole('button', { name: /^Open F\d+$/ }).click();
    await page.getByRole('heading', { name: /Prices/ }).first().waitFor();
  });
});

describe('the Web page', () => {
  const tab = (name) => page.getByRole('group', { name: 'What to do' }).getByRole('button', { name }).click();

  it('reads a page found, whole and as an assistant gets it, and keeps it', async () => {
    // the search engines are not asked in a test: what they would find stands in
    await page.route('**/api/ai-panel/web/search', (r) => r.fulfill({ json: { ok: true, value: { hits: [{ title: 'Parcel prices', url: `${base}/docs/prices`, about: 'What a parcel costs', from: ['Firecrawl', 'Exa'] }], problems: [], steps: [{ name: 'Firecrawl', state: 'failed', found: 0, why: 'it answered 403' }, { name: 'Exa', state: 'answered', found: 1 }] } } }));
    await page.getByRole('navigation', { name: 'AI panel' }).getByRole('button', { name: 'Web', exact: true }).click();
    await page.getByLabel('Search the web').fill('parcel price');
    await page.getByLabel('Search the web').press('Enter');
    const found = page.getByRole('region', { name: 'Pages found' });
    await found.getByText('found by Firecrawl, Exa').waitFor();
    assert.match(await found.innerText(), /Firecrawl failed: it answered 403[\s\S]*Exa found 1/);
    await found.getByRole('button', { name: 'Read' }).click();
    await found.locator('.web-words').getByText(/14 ringgit/).waitFor();
    await found.getByRole('button', { name: 'What an AI gets for this search' }).click();
    await found.locator('.web-words').getByText(/14 ringgit/).waitFor();
    await found.getByRole('button', { name: 'Keep the page' }).click();
    await found.getByRole('button', { name: /^Open F\d+$/ }).waitFor();
  });

  it('lets the user choose the engines, their order and how they are asked', async () => {
    const how = page.locator('.web-more');
    await how.locator('summary').click();
    await how.getByRole('button', { name: 'One, then the next' }).click();
    await how.locator('summary').getByText(/Exa, Firecrawl · one, then the next/).waitFor();
    await how.getByRole('button', { name: 'Ask Firecrawl earlier' }).click();
    await how.locator('summary').getByText(/Firecrawl, Exa/).waitFor();
    await how.getByRole('checkbox', { name: 'Exa' }).click();
    await how.locator('summary').getByText(/: Firecrawl$/).waitFor();
    await how.getByLabel(/Who answers/).selectOption('codex');
    await page.waitForFunction(() => [...document.querySelectorAll('.web-more select')].at(-1).value === 'codex');
    const set = (await api('/rules')).value.values;
    assert.deepEqual([set['web.engines'], set['web.how'], set['ask.writer']], [['firecrawl'], 'one', 'codex']);
    await api('/rules', { method: 'PATCH', body: { 'ask.writer': 'claude' } });
    assert.match((await api('/rules', { method: 'PATCH', body: { 'web.how': 'five' } })).error, /one, two, all/);
  });

  it('searches with the engines the user brings, and shows a key to nobody', async () => {
    const how = page.locator('.web-more');
    const row = (name) => how.getByRole('listitem').filter({ hasText: name });
    await row('Serper').getByRole('button', { name: 'Add a key' }).click();
    await how.getByLabel('Your Serper key').fill('wrong-key-1234567');
    await how.getByRole('button', { name: 'Keep it' }).click();
    await how.getByText(/was not kept: it does not take the key/).waitFor();
    await how.getByLabel('Your Serper key').fill('good-key-1234567');
    await how.getByRole('button', { name: 'Keep it' }).click();
    await row('Serper').getByRole('button', { name: '2,412 left' }).waitFor();
    assert.equal((await api('/web/engines', { method: 'POST', body: { id: 'tavily', given: 'good-key-1234567' } })).ok, true);
    const own = `http://127.0.0.1:${engines.address().port}/searx/`;
    assert.equal((await api('/web/engines', { method: 'POST', body: { id: 'searxng', given: own } })).ok, true);
    await api('/rules', { method: 'PATCH', body: { 'web.engines': ['serper', 'tavily', 'searxng'], 'web.how': 'all' } });
    const found = await api('/web/search', { method: 'POST', body: { q: 'parcel' } });
    assert.deepEqual(found.value.steps.map((s) => [s.name, s.state, s.found]), [['Serper', 'answered', 1], ['Tavily', 'answered', 1], ['SearXNG', 'answered', 1]]);
    assert.deepEqual(found.value.hits.map((h) => [h.url, h.from]), [['https://found.example/a', ['Serper', 'Tavily', 'SearXNG']]]);
    // the user's own engine gets no key, and none comes back to the window
    assert.ok(searched.includes('searx search no key'), searched.join());
    assert.doesNotMatch(JSON.stringify([await api('/web/engines'), await api('/rules'), found]), /good-key/);
    assert.equal((await api('/web/engines/serper', { method: 'DELETE' })).ok, true);
    assert.deepEqual((await api('/rules')).value.values['web.engines'], ['tavily', 'searxng']);
  });

  it('keeps a site from its first page, and says why one cannot be', async () => {
    await tab('Keep a site');
    await page.getByLabel("The site's address").fill(`${base}/docs/private`);
    await page.getByRole('button', { name: 'Keep it' }).click();
    await page.getByText(/asks programs not to/).waitFor();
    await page.getByLabel("The site's address").fill(`${base}/docs/start`);
    await page.getByRole('button', { name: 'Keep it' }).click();
    await page.getByRole('status').getByText(/was kept|Kept as F/).waitFor();
    assert.ok((await page.getByRole('list', { name: 'Kept from the web' }).getByRole('listitem').count()) >= 1);
  });

  it('never reads an address on a private network', async () => {
    assert.match((await api('/web/read', { method: 'POST', body: { url: 'http://10.0.0.1/' } })).error, /private network/);
  });
});

describe('the Sources page', () => {
  it('takes files dropped on it, and shows a page beside what was read', { skip: !mac }, async () => {
    const bytes = pdf([[50, 300, 'Rent is paid on the first'], [50, 200, 'Late by a week costs fifty']]).toString('base64');
    const data = await page.evaluateHandle((b) => {
      const d = new DataTransfer();
      d.items.add(new File([Uint8Array.from(atob(b), (x) => x.charCodeAt(0))], 'lease.pdf'));
      return d;
    }, bytes);
    await page.getByRole('navigation', { name: 'AI panel' }).getByRole('button', { name: 'Sources' }).click();
    await page.locator('.src-drop').dispatchEvent('drop', { dataTransfer: data });
    await page.getByRole('heading', { name: 'lease.pdf' }).waitFor();
    await page.getByRole('region', { name: 'What was read' }).getByText('Rent is paid on the first').waitFor();
    await page.waitForFunction(() => document.querySelector('.src-view img')?.naturalWidth > 500);
  });

  it('opens an answer at the very page it is from', { skip: !mac }, async () => {
    const pay = (await api('/sources')).value.find((f) => f.name === 'pay.pdf');
    says([{ text: 'Twelve days.', sources: [{ note: `F${pay.id}P2`, quote: 'leave is twelve days' }] }]);
    await page.getByRole('navigation', { name: 'AI panel' }).getByRole('button', { name: 'Notes' }).click();
    const box = page.getByLabel('Find notes', { exact: true });
    await box.fill('how long is leave?');
    await box.press('Enter');
    await page.getByRole('region', { name: 'Answer' }).getByRole('button', { name: `F${pay.id} p. 2` }).click();
    await page.getByRole('region', { name: 'What was read' }).getByText('leave is twelve days').waitFor();
    assert.equal(await page.getByLabel('Page', { exact: true }).inputValue(), '2');
  });

  it("deletes Conduit's copy after a second click, and nothing is left of it", { skip: !mac }, async () => {
    const before = readdirSync(join(c.dir, 'conduit-files')).length;
    await page.getByRole('button', { name: 'Delete' }).click();
    await page.waitForTimeout(700);
    await page.getByRole('button', { name: /Click again/ }).click();
    // nothing is open any more: the list has the whole width
    await page.locator('.ai-panel .split-detail').waitFor({ state: 'detached' });
    assert.ok(!(await api('/sources')).value.some((f) => f.name === 'pay.pdf'));
    assert.equal(readdirSync(join(c.dir, 'conduit-files')).length, before - 1);
    assert.ok(existsSync(join(c.dir, 'conduit-files/files.db')));
  });
});
