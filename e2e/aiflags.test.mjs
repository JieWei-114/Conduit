// Fields the AI assistant asks the user to fill: marked red in any panel with its note beside the
// field and listed above the panel, gone once typed in, kept across a reload; a prepared request
// with fields still to fill asks before it is sent.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { launchBrowser, reveal, startConduit } from './lib/conduit.mjs';
let c;
let browser;
let page;
before(async () => {
  c = await startConduit();
  browser = await launchBrowser();
  page = await c.page(browser, { tab: 'HTTP' });
});
after(async () => {
  await browser?.close();
  await c?.stop();
});

const panel = (name) => page.getByRole('tabpanel', { name });
const pill = (text) => page.locator('.ai-pill', { hasText: text });

describe('Fields the AI asks you to fill', () => {
  it('marks fields in any panel by the names it shows, brings the panel forward, and says what it found', async () => {
    const r = await c.mcp('flag_fields', {
      panel: 'Metrics',
      fields: [
        { field: 'Metrics URL', note: "your service's /metrics address" },
        { field: 'Bearer token (optional)', note: 'the read token from your vault' },
        { field: 'Nope', note: 'x' },
      ],
    });
    assert.equal(r.error, false, r.text);
    assert.deepEqual(r.json.found, ['Metrics URL', 'Bearer token (optional)']);
    assert.deepEqual(r.json.missing, ['Nope']);
    assert.ok(r.json.available.includes('Metrics URL'), 'the panel’s fields are offered');
    // the panel came forward
    await panel('Metrics').waitFor({ state: 'visible' });
    const url = panel('Metrics').getByLabel('Metrics URL', { exact: true });
    assert.equal(await url.getAttribute('data-ai-flag'), 'Metrics URL');
    assert.equal(await url.getAttribute('aria-invalid'), 'true');
    assert.match(await url.getAttribute('aria-description'), /metrics address/);
    // the note beside the field, and the list above the panel
    await pill("your service's /metrics address").waitFor();
    const list = panel('Metrics').getByRole('region', { name: 'Fields the AI assistant asks you to fill' });
    assert.match(await list.textContent(), /Metrics URL.*metrics address.*Bearer token.*vault/s);
  });

  it('keeps the marks across a reload, and takes one off when its field is typed in', async () => {
    await page.reload();
    await page.getByRole('tab', { name: 'Metrics', exact: true }).click();
    const url = panel('Metrics').getByLabel('Metrics URL', { exact: true });
    await url.waitFor();
    await pill('metrics address').waitFor();
    await url.fill('http://localhost:9100/metrics');
    await pill('metrics address').waitFor({ state: 'detached' });
    assert.equal(await url.getAttribute('data-ai-flag'), null);
    assert.equal(await url.getAttribute('aria-invalid'), null);
    // the other mark stays; its ×, from the list, takes it off
    await panel('Metrics').getByRole('button', { name: 'Done with Bearer token (optional)' }).click();
    assert.equal(await panel('Metrics').getByRole('region', { name: /asks you to fill/ }).count(), 0);
  });

  it('says so for a panel that does not exist, and shows hostile notes as text', async () => {
    // an error, not an answer that only lists what is there, naming the panels there are
    const r = await c.mcp('flag_fields', { panel: 'Nowhere', fields: [{ field: 'URL', note: 'x' }] });
    assert.ok(r.error, r.text);
    assert.match(r.text, /there is no panel "Nowhere"; the panels are HTTP, gRPC/);
    await c.mcp('flag_fields', { panel: 'Commands', fields: [{ field: 'Command', note: '<img src=x onerror="document.title=\'PWNED\'">' }] });
    await pill('<img src=x').waitFor();
    assert.notEqual(await page.title(), 'PWNED');
    assert.equal(await page.locator('img[src="x"]').count(), 0);
    await c.mcp('flag_fields', { panel: 'Commands', fields: [], clear: true });
    await pill('<img src=x').waitFor({ state: 'detached' });
  });

  it('opens a prepared request with the fields to fill marked, and asks once before sending it', async () => {
    const prep = await c.mcp('http_prepare', {
      url: `http://127.0.0.1:${c.receiverPort}/api/webhook/in/needs`,
      headers: { authorization: 'Bearer TOKEN_HERE', accept: 'application/json' },
      note: 'check the order',
      needs: [{ field: 'Authorization', note: 'your API token' }],
    });
    assert.ok(prep.json?.id, prep.text);
    const http = panel('HTTP');
    await reveal(http);
    await http.getByText('Prepared by the AI assistant: check the order').waitFor({ timeout: 5000 });
    await pill('your API token').waitFor();
    assert.equal(await http.getByLabel('Headers').getAttribute('data-ai-flag'), 'Authorization');
    await page.screenshot({ path: join(tmpdir(), 'conduit-e2e-aiflags.png') });
    // the first Send says what is left
    await http.getByRole('button', { name: 'Send', exact: true }).click();
    await http.getByText(/Still to fill: Authorization/).waitFor();
    assert.equal((await c.mcp('read_result', { id: prep.json.id })).json.sent, false, 'it was sent');
    // the second sends
    await http.getByRole('button', { name: 'Send', exact: true }).click();
    const res = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 10 });
    assert.equal(res.json?.sent ?? true, true, res.text);
    // in the dark theme too
    await page.getByRole('button', { name: 'Dark', exact: true }).click();
    await page.screenshot({ path: join(tmpdir(), 'conduit-e2e-aiflags-dark.png') });
    await page.getByRole('button', { name: 'Auto', exact: true }).click();
    // closing the tab takes its marks
    await http.getByRole('tab', { name: /AI · GET/ }).getByRole('button').click().catch(() => {});
    assert.deepEqual(page.errors, []);
  });

  it('draws the note inside its field, clear of the label above, with room kept so the text never runs under it', async () => {
    await page.setViewportSize({ width: 1280, height: 860 });
    const note = 'the read token from your vault, a fairly long note to see where it goes';
    await c.mcp('flag_fields', { panel: 'Metrics', fields: [{ field: 'Bearer token (optional)', note }] });
    const metrics = panel('Metrics');
    const field = metrics.getByLabel('Bearer token (optional)', { exact: true });
    const label = metrics.locator('label[for="met-token"]');
    const p = pill('the read token');
    await p.waitFor();
    const [pb, fb, lb] = [await p.boundingBox(), await field.boundingBox(), await label.boundingBox()];
    const overlaps = (a, b) => a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height;
    assert.ok(!overlaps(pb, lb), `the note covers the label: ${JSON.stringify({ pb, lb })}`);
    assert.ok(pb.y >= fb.y && pb.y + pb.height <= fb.y + fb.height && pb.x >= fb.x && pb.x + pb.width <= fb.x + fb.width, 'the note is inside its field');
    const pad = await field.evaluate((e) => parseFloat(getComputedStyle(e).paddingRight));
    assert.ok(pad >= pb.width, `room kept for the note: padding ${pad} < note ${pb.width}`);
    await page.screenshot({ path: join(tmpdir(), 'conduit-e2e-aiflags-inside.png') });
    // a menu opened over the field covers its note rather than being drawn under it
    await field.evaluate((e) => {
      const r = e.getBoundingClientRect();
      const menu = Object.assign(document.createElement('ul'), { className: 'e2e-menu' });
      Object.assign(menu.style, { position: 'fixed', zIndex: '20', left: `${r.left}px`, top: `${r.top - 4}px`, width: `${r.width}px`, height: `${r.height + 8}px`, background: 'white', margin: 0 });
      document.body.append(menu);
    });
    await page.waitForFunction(() => getComputedStyle(document.querySelector('.ai-pill')).visibility === 'hidden');
    await page.evaluate(() => document.querySelector('.e2e-menu').remove());
    await page.waitForFunction(() => getComputedStyle(document.querySelector('.ai-pill')).visibility === 'visible');
    await c.mcp('flag_fields', { panel: 'Metrics', fields: [], clear: true });
    await p.waitFor({ state: 'detached' });
    assert.equal(await field.evaluate((e) => getComputedStyle(e).paddingRight), '10px', 'the room goes with the mark');
  });

  it('names a row by its name only, and offers the panel’s own words for its fields', async () => {
    await page.getByRole('tab', { name: 'HTTP', exact: true }).click();
    const http = panel('HTTP');
    await http.getByLabel('key 1', { exact: true }).fill('page');
    await http.getByLabel('value 1', { exact: true }).fill('region');
    const r = await c.mcp('flag_fields', { panel: 'HTTP', fields: [{ field: 'region', note: 'a value is not a name' }, { field: 'page', note: 'which page' }] });
    assert.deepEqual(r.json.found, ['page'], r.text);
    assert.deepEqual(r.json.missing, ['region']);
    assert.equal(await http.getByLabel('value 1', { exact: true }).getAttribute('data-ai-flag'), 'page');
    assert.equal(await http.getByLabel('key 2', { exact: true }).getAttribute('data-ai-flag'), null, 'the next row’s name was marked by a value');
    const avail = r.json.available;
    assert.ok(avail.includes('Timeout'), `Timeout offered as it reads: ${avail}`);
    assert.ok(!avail.some((a) => /Timeoutms|^key \d|^value \d/.test(a)), `offered names the panel does not show: ${avail}`);
    assert.ok(avail.includes('page'), 'the row’s name is offered');
    await c.mcp('flag_fields', { panel: 'HTTP', fields: [], clear: true });
  });

  it('keeps a mark to the request tab it was made in, and goes there from the list', async () => {
    const http = panel('HTTP');
    const first = await http.getByRole('tab', { selected: true }).locator('.req-tab-label').textContent();
    const r = await c.mcp('flag_fields', { panel: 'HTTP', fields: [{ field: 'Timeout', note: 'give it 60 s' }] });
    assert.deepEqual(r.json.found, ['Timeout'], r.text);
    const timeout = http.locator('#http-timeout');
    assert.equal(await timeout.getAttribute('data-ai-flag'), 'Timeout');
    // another tab: not marked there, and its Send is not held
    await http.getByRole('button', { name: 'New tab with the same connection' }).click();
    await page.waitForFunction(() => document.querySelectorAll('[aria-label="Request tabs"] [role=tab]').length >= 2);
    await page.waitForTimeout(150);
    assert.equal(await timeout.getAttribute('data-ai-flag'), null, 'the mark followed to another tab');
    await pill('give it 60 s').waitFor({ state: 'detached' });
    // the list says which tab, and takes you there
    const list = http.getByRole('region', { name: /asks you to fill/ });
    assert.equal(await list.locator('.ai-flags-tab').textContent(), `in ${first}`);
    await list.getByRole('button', { name: 'Timeout', exact: true }).click();
    await page.waitForFunction(() => document.activeElement?.id === 'http-timeout');
    assert.equal(await timeout.getAttribute('data-ai-flag'), 'Timeout');
    assert.equal(await http.getByRole('tab', { selected: true }).locator('.req-tab-label').textContent(), first);
    await timeout.fill('60000');
    await pill('give it 60 s').waitFor({ state: 'detached' });
  });

  it('asks again before sending from another prepared tab, wherever Send was pressed first', async () => {
    const http = panel('HTTP');
    const prep = (name) =>
      c.mcp('http_prepare', {
        url: `http://127.0.0.1:${c.receiverPort}/api/webhook/in/${name}`,
        headers: { authorization: 'Bearer TOKEN_HERE' },
        note: name,
        needs: [{ field: 'Authorization', note: `token for ${name}` }],
      });
    const a = await prep('guard-a');
    await reveal(http);
    await http.getByText('Prepared by the AI assistant: guard-a').waitFor({ timeout: 5000 });
    const b = await prep('guard-b');
    await reveal(http);
    await http.getByText('Prepared by the AI assistant: guard-b').waitFor({ timeout: 5000 });
    // the first Send in B: it says what is left
    await http.getByRole('button', { name: 'Send', exact: true }).click();
    await http.getByText(/Still to fill: Authorization/).waitFor();
    // over to A (the one before B): its first Send asks too, rather than sending
    const aiTabs = http.getByRole('tab', { name: /AI · GET/ });
    await aiTabs.nth((await aiTabs.count()) - 2).click();
    await reveal(http);
    await http.getByText('Prepared by the AI assistant: guard-a').waitFor();
    // its field is listed at the top, once, and marked
    await http.getByRole('region', { name: /asks you to fill/ }).getByText('token for guard-a').waitFor();
    await http.getByRole('button', { name: 'Send', exact: true }).click();
    await http.getByText(/Still to fill: Authorization/).waitFor();
    assert.equal((await c.mcp('read_result', { id: a.json.id })).json.sent, false, 'A was sent without asking');
    assert.equal((await c.mcp('read_result', { id: b.json.id })).json.sent, false);
  });

  it('takes a mark on a header line off only once that line is changed and the box left', async () => {
    const http = panel('HTTP');
    const headers = http.getByLabel('Headers');
    assert.equal(await headers.getAttribute('data-ai-flag'), 'Authorization');
    const was = await headers.inputValue();
    // typing elsewhere in the box: the mark stays
    await headers.fill(`${was}\naccept: application/json`);
    await http.getByLabel('URL').click();
    await page.waitForTimeout(100);
    assert.equal(await headers.getAttribute('data-ai-flag'), 'Authorization', 'typing another line took the mark off');
    await headers.scrollIntoViewIfNeeded();
    await pill('token for guard-a').waitFor();
    // the token written in: still marked until the box is left
    await headers.fill(`${was.replace('TOKEN_HERE', 'abc123')}\naccept: application/json`);
    assert.equal(await headers.getAttribute('data-ai-flag'), 'Authorization');
    await http.getByLabel('URL').click();
    await pill('token for guard-a').waitFor({ state: 'detached' });
    assert.equal(await headers.getAttribute('data-ai-flag'), null);
    // the other tab keeps its own
    await http.getByRole('tab', { name: /AI · GET/ }).last().click();
    await reveal(http);
    await http.getByText('Prepared by the AI assistant: guard-b').waitFor();
    await page.waitForFunction(() => document.querySelector('textarea[aria-label="Headers"]')?.getAttribute('data-ai-flag') === 'Authorization');
    await headers.scrollIntoViewIfNeeded();
    await pill('token for guard-b').waitFor();
  });

  it('lays the list out on a phone: the note under its field, the × beside the field', async () => {
    await page.setViewportSize({ width: 390, height: 800 });
    const list = panel('HTTP').getByRole('region', { name: /asks you to fill/ });
    await list.waitFor();
    const [field, x] = [await list.locator('.ai-flags-field').first().boundingBox(), await list.getByRole('button', { name: /^Done with/ }).first().boundingBox()];
    assert.ok(Math.abs(field.y + field.height / 2 - (x.y + x.height / 2)) < 6, 'the × is on the field’s line');
    const width = await page.evaluate(() => document.documentElement.scrollWidth);
    assert.ok(width <= 390, `the page scrolls sideways: ${width}`);
    await page.screenshot({ path: join(tmpdir(), 'conduit-e2e-aiflags-phone.png') });
    await page.setViewportSize({ width: 1280, height: 860 });
    assert.deepEqual(page.errors, []);
  });

  // Regression: the mark came off while the first keystroke was still on its way to React, which
  // re-rendered the field with its old value: typed "S3cretXYZ" arrived as "3cretXYZ", and a
  // fill() (one input event) arrived empty.
  for (const how of ['typed', 'filled']) {
    it(`keeps every character of a secret ${how} into a field the assistant marked, and sends it`, async () => {
      const path = `secret-${how}`;
      const prep = await c.mcp('http_prepare', {
        url: `http://127.0.0.1:${c.receiverPort}/api/webhook/in/${path}`,
        headers: { 'x-api-key': '{{apiKey}}' },
        variables: [{ name: 'apiKey', secret: true }],
        note: path,
      });
      assert.ok(prep.json?.id, prep.text);
      const http = panel('HTTP');
      await reveal(http);
      await http.getByText(`Prepared by the AI assistant: ${path}`).waitFor({ timeout: 5000 });
      const list = http.getByRole('region', { name: /asks you to fill/ });
      await list.getByRole('button', { name: /Value of apiKey/ }).first().click();
      const field = http.locator('[aria-label="Value of apiKey"]');
      await field.waitFor({ state: 'visible', timeout: 3000 });
      assert.equal(await field.getAttribute('data-ai-flag'), 'Value of apiKey');
      if (how === 'typed') await field.pressSequentially('S3cretXYZ');
      else await field.fill('S3cretXYZ');
      await page.waitForFunction(() => !document.querySelector('[aria-label="Value of apiKey"]')?.hasAttribute('data-ai-flag'));
      assert.equal(await field.inputValue(), 'S3cretXYZ');
      await http.getByRole('button', { name: 'Send', exact: true }).click();
      const res = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 10 });
      assert.equal(res.json?.status, 200, res.text);
      const hit = (await c.api('/api/webhook/list')).json.captured.find((h) => h.path.endsWith(`/${path}`));
      assert.deepEqual(hit.headers.find(([k]) => k === 'x-api-key'), ['x-api-key', 'S3cretXYZ'], 'the header sent');
    });
  }
});
