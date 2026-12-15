// The HTTP panel against a local echo server: what is sent (one Authorization, any method, the
// redirect choice), what History keeps (no credential, no file content, a normal body whole to send
// again), that opening a past request never replaces a tab's unsent changes, and that a tab never
// saves over a request another tab opened without asking.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { gzipSync } from 'node:zlib';
import { statSync } from 'node:fs';
import { join } from 'node:path';
import { launchBrowser, startConduit } from './lib/conduit.mjs';

let c;
let browser;
let echo;
let base;
before(async () => {
  c = await startConduit();
  browser = await launchBrowser();
  // answers with what it was sent; /moved redirects to /echo
  echo = createServer((req, res) => {
    // a compressed answer, as servers send one to a request that accepts it
    if (req.url.startsWith('/gzip')) {
      res.writeHead(200, { 'content-type': 'application/json', 'content-encoding': 'gzip' });
      return res.end(gzipSync(JSON.stringify({ gzipped: true, words: 'e2e-decoded '.repeat(50) })));
    }
    if (req.url.startsWith('/fail')) {
      res.writeHead(500, { 'content-type': 'text/plain', 'x-trace': 'e2e-trace' });
      return res.end('server broke');
    }
    if (req.url.startsWith('/moved')) {
      res.writeHead(302, { location: '/echo?from=moved' });
      return res.end();
    }
    let body = '';
    req.on('data', (d) => (body += d));
    req.on('end', () => {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ method: req.method, url: req.url, headers: req.headers, rawHeaders: req.rawHeaders, body }));
    });
  });
  await new Promise((r) => echo.listen(0, '127.0.0.1', r));
  base = `http://127.0.0.1:${echo.address().port}`;
});
after(async () => {
  echo?.close();
  await browser?.close();
  await c?.stop();
});

async function onHttp(fn) {
  const page = await c.page(browser, { tab: 'HTTP' });
  try {
    await fn(page, page.getByRole('tabpanel', { name: 'HTTP' }));
  } finally {
    await page.context().close();
  }
}

/** Send and wait for the status line; the echoed request, parsed from the Raw view. */
async function send(panel) {
  await panel.getByRole('button', { name: 'Send', exact: true }).click();
  await panel.page().waitForTimeout(100);
  await panel.getByRole('button', { name: 'Cancel', exact: true }).waitFor({ state: 'detached', timeout: 10000 });
  await panel.locator('.status').first().waitFor({ timeout: 10000 });
  const raw = panel.getByRole('button', { name: 'Raw', exact: true });
  if (await raw.count()) await raw.click();
  const text = await panel.locator('.right pre').first().innerText();
  try {
    return JSON.parse(text);
  } catch {
    return text;
  }
}

/** A new request tab, so a test starts from an empty form whatever earlier tests left. */
async function fresh(page) {
  await page.getByRole('button', { name: 'New tab with the same connection' }).click();
}

describe('HTTP panel', () => {
  it('sends one Authorization, the Auth box one, however Headers spells it', async () => {
    await onHttp(async (page, panel) => {
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo`);
      await panel.getByRole('textbox', { name: 'Headers' }).fill('AUTHORIZATION: Basic old\nx-a: 1\nX-A: 2');
      await panel.getByRole('textbox', { name: 'Token' }).fill('tok-e2e-123');
      for (let i = 0; i < 3; i++) {
        const got = await send(panel);
        const auths = got.rawHeaders.filter((_, j) => j % 2 === 0 && got.rawHeaders[j].toLowerCase() === 'authorization');
        assert.equal(auths.length, 1, JSON.stringify(got.rawHeaders));
        assert.equal(got.headers.authorization, 'Bearer tok-e2e-123');
        assert.equal(got.headers['x-a'], '2', 'a later line replaces an earlier one');
      }
      // the server echoed the token; History keeps the request and body without it
      const kept = await page.evaluate(() => localStorage.getItem('conduit.http.history.v1'));
      assert.ok(kept && kept.includes('/echo'), 'the send is in History');
      assert.ok(!kept.includes('tok-e2e-123'), 'the Auth token is not in History');
    });
  });

  it('opens a History entry in a new tab when this one has unsent changes', async () => {
    await onHttp(async (page, panel) => {
      const tabs = page.getByRole('tablist', { name: 'Request tabs' }).getByRole('tab');
      const before = await tabs.count();
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo?first=1`);
      await send(panel);
      // sent: nothing unsent, so the entry opens here
      await panel.getByRole('tab', { name: /History/ }).click();
      await panel.locator('.hist-item').first().click();
      assert.equal(await tabs.count(), before);
      // a change not sent: the entry opens beside it, the change kept
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo?unsent=1`);
      await panel.getByRole('tab', { name: /History/ }).click();
      await panel.locator('.hist-item').first().click();
      assert.equal(await tabs.count(), before + 1);
      await tabs.nth(before - 1).click();
      assert.equal(await panel.getByRole('textbox', { name: 'URL' }).inputValue(), `${base}/echo?unsent=1`);
    });
  });

  it('sends any method, and says where a redirect led or shows it unfollowed', async () => {
    await onHttp(async (page, panel) => {
      await panel.getByRole('combobox', { name: 'Method' }).fill('PURGE');
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo`);
      assert.equal((await send(panel)).method, 'PURGE');
      await panel.getByRole('combobox', { name: 'Method' }).fill('GET');
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/moved`);
      const got = await send(panel);
      assert.equal(got.url, '/echo?from=moved');
      await panel.getByText(/Redirected once \(\s*302\s*\)/).waitFor({ timeout: 5000 });
      await panel.getByRole('checkbox', { name: 'Follow redirects' }).uncheck();
      await panel.getByRole('button', { name: 'Send', exact: true }).click();
      await panel.locator('.status', { hasText: '302' }).waitFor({ timeout: 10000 });
    });
  });

  it('refuses a URL without a scheme and a bad timeout before sending', async () => {
    await onHttp(async (page, panel) => {
      await panel.getByRole('textbox', { name: 'URL' }).fill('127.0.0.1:1/x');
      assert.equal(await panel.getByRole('button', { name: 'Send', exact: true }).isDisabled(), true);
      await panel.getByText('Start the URL with http:// or https://.').first().waitFor();
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo`);
      await page.locator('#http-timeout').fill('-5');
      assert.equal(await panel.getByRole('button', { name: 'Send', exact: true }).isDisabled(), true);
      await page.locator('#http-timeout').fill('15000');
      assert.equal(await panel.getByRole('button', { name: 'Send', exact: true }).isDisabled(), false);
    });
  });

  it("fills the form from Chrome's Copy as cURL", async () => {
    await onHttp(async (page, panel) => {
      await panel.getByRole('button', { name: 'Import cURL' }).click();
      await panel
        .getByRole('textbox', { name: 'cURL command' })
        .fill(`curl '${base}/echo?a=1#frag' -H 'accept: */*' --data-raw $'{"q":"it\\'s"}'`);
      await panel.getByRole('button', { name: 'Fill from cURL' }).click();
      assert.equal(await panel.getByRole('textbox', { name: 'URL' }).inputValue(), `${base}/echo`);
      assert.equal(await panel.getByRole('combobox', { name: 'Method' }).inputValue(), 'POST');
      const got = await send(panel);
      assert.equal(got.url, '/echo?a=1');
      assert.equal(got.body, `{"q":"it's"}`);
      assert.equal(got.headers['content-type'], 'application/json');
    });
  });

  it('keeps no file content in the draft, History or a saved request', async () => {
    await onHttp(async (page, panel) => {
      await panel.getByRole('combobox', { name: 'Method' }).fill('POST');
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo`);
      await panel.getByRole('button', { name: 'Multipart', exact: true }).click();
      await page.locator('#http-files').setInputFiles({ name: 'big.bin', mimeType: 'application/octet-stream', buffer: Buffer.alloc(300_000, 7) });
      const got = await send(panel);
      assert.match(got.body, /filename="big.bin"/);
      await panel.getByRole('button', { name: 'Save', exact: true }).click();
      await panel.getByPlaceholder('Name to save as').fill('upload');
      await panel.getByPlaceholder('Name to save as').press('Enter');
      await page.waitForTimeout(500); // the draft is written a moment after a change
      // the file travels base64 (bytes of 7 are "BwcH…"); none of it is kept
      const kept = await page.evaluate(() =>
        ['conduit.http.history.v1', 'conduit.http.saved.v1', 'conduit.http.tabs.v1'].map((k) => [k, localStorage.getItem(k) ?? '']),
      );
      for (const [k, v] of kept) {
        assert.ok(v.includes('big.bin'), `${k} names the file`);
        assert.ok(!v.includes('BwcHBwcHBwcH'), `${k} keeps the file's content`);
      }
      // reopened, the file is named and must be picked again
      await panel.getByRole('tab', { name: /History/ }).click();
      await panel.locator('.hist-item').first().click();
      await panel.getByText('big.bin — pick it again: file content is not kept').waitFor({ timeout: 5000 });
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo?x=1`); // an unsent change
      assert.equal(await panel.getByRole('button', { name: 'Send', exact: true }).isDisabled(), true);
    });
  });
  it('shows a gzip answer decoded with both sizes, sends a text body as text/plain, and names tabs by their path', async () => {
    await onHttp(async (page, panel) => {
      await fresh(page);
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/gzip`);
      await panel.getByRole('textbox', { name: 'Headers' }).fill('accept-encoding: gzip');
      const got = await send(panel);
      assert.equal(got.gzipped, true, JSON.stringify(got).slice(0, 200));
      await panel.locator('.status', { hasText: /gzip, [\d.]+ (B|KB) decoded/ }).waitFor();
      // a text body says what it is
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo/one`);
      await panel.getByRole('textbox', { name: 'Headers' }).fill('');
      await panel.getByLabel('Method', { exact: true }).fill('POST');
      await panel.getByRole('button', { name: 'Text', exact: true }).click();
      await panel.getByRole('textbox', { name: 'Body' }).fill('plain words');
      const echoed = await send(panel);
      assert.match(echoed.headers['content-type'], /^text\/plain/);
      // two tabs to one host are told apart by their path
      await page.getByRole('button', { name: 'New tab with the same connection' }).click();
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo/two`);
      const labels = await page.getByRole('tablist', { name: 'Request tabs' }).getByRole('tab').allInnerTexts();
      assert.ok(labels.some((l) => l.includes('/echo/one')) && labels.some((l) => l.includes('/echo/two')), labels.join(' | '));
      // closing a tab with unsent changes asks once more
      const strip = page.getByRole('tablist', { name: 'Request tabs' });
      const tabs = strip.getByRole('tab');
      // each tab's close button sits beside it (a control inside a tab is not reached as one)
      const closeLast = () => strip.getByRole('button', { name: /^(Close|Click again to close) / }).last();
      const n = await tabs.count();
      await closeLast().click();
      assert.equal(await tabs.count(), n, 'not closed on the first click');
      await page.waitForTimeout(700);
      await closeLast().click();
      assert.equal(await tabs.count(), n - 1);
    });
  });

  it('asks before deleting a saved request or clearing History, and before saving over another one', async () => {
    await onHttp(async (page, panel) => {
      await fresh(page);
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo?saved=1`);
      const save = async (name) => {
        await panel.getByRole('button', { name: 'Save', exact: true }).click();
        await panel.getByPlaceholder('Name to save as').fill(name);
        await panel.getByPlaceholder('Name to save as').press('Enter');
      };
      await save('first');
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo?saved=2`);
      await save('second');
      // saving the second as "first" asks before replacing it
      await panel.getByRole('button', { name: 'Save', exact: true }).click();
      assert.equal(await panel.getByPlaceholder('Name to save as').inputValue(), 'second', 'the name of the request opened is offered');
      await panel.getByPlaceholder('Name to save as').fill('first');
      await panel.getByPlaceholder('Name to save as').press('Enter');
      await panel.locator('.toast-bad', { hasText: '"first" already exists' }).waitFor();
      await panel.getByRole('button', { name: 'Cancel', exact: true }).click();
      // delete: the first click arms, the second deletes
      const del = panel.getByRole('button', { name: 'Delete', exact: true });
      await del.click();
      await panel.getByRole('button', { name: 'Click again to delete' }).waitFor();
      let kept = JSON.parse(await page.evaluate(() => localStorage.getItem('conduit.http.saved.v1')));
      assert.ok(['first', 'second'].every((n) => kept.some((x) => x.name === n)), 'nothing deleted on the first click');
      await page.waitForTimeout(700);
      await panel.getByRole('button', { name: 'Click again to delete' }).click();
      kept = JSON.parse(await page.evaluate(() => localStorage.getItem('conduit.http.saved.v1')));
      assert.ok(kept.some((x) => x.name === 'first') && !kept.some((x) => x.name === 'second'), JSON.stringify(kept.map((x) => x.name)));
      // Clear history, the same way
      await send(panel);
      await panel.getByRole('tab', { name: /History/ }).click();
      await panel.getByRole('button', { name: 'Clear history' }).click();
      assert.ok(await panel.locator('.hist-item').count() > 0, 'kept after one click');
      await page.waitForTimeout(700);
      await panel.getByRole('button', { name: 'Click again to clear history' }).click();
      assert.equal(await panel.locator('.hist-item').count(), 0);
      // a cURL that cannot be read says so as an error
      await panel.getByRole('button', { name: 'Import cURL' }).click();
      await panel.getByRole('textbox', { name: 'cURL command' }).fill('not a command');
      await panel.getByRole('button', { name: 'Fill from cURL' }).click();
      await panel.locator('.error', { hasText: 'No cURL command found' }).waitFor();
    });
  });

  it('never saves one tab over a request another tab opened without asking', async () => {
    // the reported steps: tab A opens saved "Login"; a new tab (which carries the origin URL) is
    // saved; pressing Enter in the Save box must not replace "Login" silently
    await c.seed({ 'conduit.http.saved.v1': [{ name: 'Login', form: { method: 'GET', url: `${base}/echo?login=1` } }] });
    await onHttp(async (page, panel) => {
      const savedUrls = async () => JSON.parse(await page.evaluate(() => localStorage.getItem('conduit.http.saved.v1'))).map((x) => `${x.name} ${x.form.url}`);
      const tabs = page.getByRole('tablist', { name: 'Request tabs' }).getByRole('tab');
      await fresh(page);
      const tabA = (await tabs.count()) - 1;
      await panel.getByRole('combobox', { name: 'Saved requests' }).selectOption('Login');
      assert.equal(await tabs.count(), tabA + 1, 'opened in the empty tab');
      await fresh(page);
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo?other=1`);
      await panel.getByRole('button', { name: 'Save', exact: true }).click();
      const name = panel.getByPlaceholder('Name to save as');
      assert.equal(await name.inputValue(), '', "the other tab's request is not offered here");
      await name.fill('Login');
      await name.press('Enter');
      await panel.locator('.toast-bad', { hasText: '"Login" already exists' }).waitFor();
      assert.deepEqual(await savedUrls(), [`Login ${base}/echo?login=1`], 'kept after one Enter');
      await panel.getByRole('button', { name: 'Cancel', exact: true }).click();
      // the tab that opened it saves over it at once
      await tabs.nth(tabA).click();
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo?login=2`);
      await panel.getByRole('button', { name: 'Save', exact: true }).click();
      assert.equal(await name.inputValue(), 'Login', 'the request this tab opened is offered');
      await name.press('Enter');
      await panel.getByText('Saved "Login"').waitFor();
      assert.deepEqual(await savedUrls(), [`Login ${base}/echo?login=2`]);
      // two tabs on "Login": the one that saves second is asked, not let to replace the first's
      await fresh(page);
      const tabC = (await tabs.count()) - 1;
      await panel.getByRole('combobox', { name: 'Saved requests' }).selectOption('Login');
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo?login=3`);
      await panel.getByRole('button', { name: 'Save', exact: true }).click();
      await name.press('Enter');
      await panel.getByText('Saved "Login"').waitFor();
      assert.deepEqual(await savedUrls(), [`Login ${base}/echo?login=3`]);
      await tabs.nth(tabA).click();
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo?login=4`);
      await panel.getByRole('button', { name: 'Save', exact: true }).click();
      assert.equal(await name.inputValue(), 'Login');
      await name.press('Enter');
      await panel.locator('.toast-bad', { hasText: 'saved from another tab since' }).waitFor();
      assert.deepEqual(await savedUrls(), [`Login ${base}/echo?login=3`], 'kept after one Enter');
      await name.press('Enter');
      await panel.getByText('Saved "Login"').waitFor();
      assert.deepEqual(await savedUrls(), [`Login ${base}/echo?login=4`]);
      // after a reload each tab still knows the request it is: Rename is there, Save offers it
      await page.waitForTimeout(1500); // the store is written a moment after
      await page.reload();
      await page.getByRole('tab', { name: 'HTTP', exact: true }).click();
      await tabs.nth(tabC).click();
      assert.equal(await panel.getByRole('combobox', { name: 'Saved requests' }).inputValue(), 'Login');
      await panel.getByRole('button', { name: 'Rename', exact: true }).waitFor();
      assert.deepEqual(page.errors, []);
    });
  });

  it('keeps a normal request body in History to send again, and closes sent tabs after a reload without asking', async () => {
    await onHttp(async (page, panel) => {
      await fresh(page);
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo`);
      await panel.getByLabel('Method', { exact: true }).fill('POST');
      await panel.getByRole('button', { name: 'Text', exact: true }).click();
      const body = 'r'.repeat(100_000);
      await panel.getByRole('textbox', { name: 'Body' }).fill(body);
      assert.equal((await send(panel)).body.length, body.length);
      // another tab restores it whole and sends it again
      await fresh(page);
      await panel.getByRole('tab', { name: /History/ }).click();
      await panel.locator('.hist-item').first().click();
      assert.equal(await panel.getByRole('button', { name: 'Send', exact: true }).isDisabled(), false);
      assert.equal((await send(panel)).body.length, body.length);
      // after a reload, a tab that was sent closes on the first click
      await page.waitForTimeout(1500); // the store is written a moment after
      await page.reload();
      await page.getByRole('tab', { name: 'HTTP', exact: true }).click();
      const strip = page.getByRole('tablist', { name: 'Request tabs' });
      const tabs = strip.getByRole('tab');
      await tabs.first().waitFor();
      const n = await tabs.count();
      await strip.getByRole('button', { name: /^Close / }).last().click();
      assert.equal(await tabs.count(), n - 1, 'a sent tab asked before closing');
    });
  });

  it('keeps History small, never sends a body it cut, and restores an entry as it was shown', async () => {
    await onHttp(async (page, panel) => {
      await fresh(page);
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo`);
      await panel.getByLabel('Method', { exact: true }).fill('POST');
      await panel.getByRole('button', { name: 'Text', exact: true }).click();
      const big = 'b'.repeat(5 * 1024 * 1024);
      await panel.getByRole('textbox', { name: 'Body' }).evaluate((el, v) => {
        const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set;
        set.call(el, v);
        el.dispatchEvent(new Event('input', { bubbles: true }));
      }, big);
      await send(panel);
      // a failure, to restore
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/fail`);
      await panel.getByLabel('Method', { exact: true }).fill('GET');
      await send(panel);
      await page.waitForTimeout(1500); // the store is written a moment after
      const history = await page.evaluate(() => localStorage.getItem('conduit.http.history.v1'));
      // a body too long to send again is kept to its first 20 000 characters, its length noted
      const big5 = JSON.parse(history).find((h) => h.form.bodyCut === big.length);
      assert.equal(big5?.form.body.length, 20_000, 'the 5 MB body is cut in History');
      // bodies kept whole share 4 MB; responses keep 20 000 characters each
      assert.ok(history.length < 5_500_000, `History holds ${history.length} characters`);
      // the data file holds the draft's body (up to 1 MB) and History's cut copies, not 15 MB
      const size = statSync(join(c.dir, 'conduit-data.json')).size;
      assert.ok(size < 3 * 1024 * 1024, `conduit-data.json is ${size} bytes`);
      // the 500 comes back with its reason, size, headers and record
      await panel.getByRole('tab', { name: /History/ }).click();
      await panel.locator('.hist-item').first().click();
      await panel.locator('.status', { hasText: '500 Internal Server Error' }).waitFor();
      await panel.locator('.status', { hasText: /12 B/ }).waitFor();
      await panel.getByRole('button', { name: /^Headers/ }).click();
      await panel.getByText('e2e-trace').waitFor();
      await panel.getByRole('button', { name: 'Log', exact: true }).click();
      // the record replaces the body, as a view of its own
      await panel.locator('.attempt-log').waitFor();
      assert.equal(await panel.locator('.right pre', { hasText: 'server broke' }).count(), 0, 'one view at a time');
      // the big one comes back cut, and cannot be sent until pasted again
      await panel.getByRole('tab', { name: /History/ }).click();
      await panel.locator('.hist-item').nth(1).click();
      await panel.getByText(/Select all and paste the whole body/).waitFor();
      const sendBtn = panel.getByRole('button', { name: 'Send', exact: true });
      assert.equal(await sendBtn.isDisabled(), true);
      // an edit inside the cut body keeps it cut: never sent short
      const bodyBox = panel.getByRole('textbox', { name: 'Body' });
      await bodyBox.click();
      await page.keyboard.press('End');
      await page.keyboard.type('x');
      assert.equal(await sendBtn.isDisabled(), true, 'one typed character let the cut body go');
      // nor saved cut
      await panel.getByRole('button', { name: 'Save', exact: true }).click();
      await panel.locator('.toast-bad', { hasText: 'Only part of this body was kept' }).waitFor();
      assert.equal(await panel.getByPlaceholder('Name to save as').count(), 0);
      // put back whole (cleared and written again), it sends
      await panel.getByRole('button', { name: 'Clear body' }).click();
      await bodyBox.fill('whole again');
      assert.equal(await sendBtn.isDisabled(), false);
      // nothing masked was taken for a secret
      const keychain = join(c.dir, 'conduit-keychain-dev.json');
      try {
        assert.ok(!JSON.stringify(JSON.parse((await import('node:fs')).readFileSync(keychain, 'utf8'))).includes('•••'));
      } catch (e) {
        if (e.code !== 'ENOENT') throw e;
      }
    });
  });

  it('offers to add the scheme, previews variables with secrets masked, and copies them filled in', async () => {
    const port = new URL(base).port;
    await c.seed({ 'conduit.envs.v1': { active: 'dev', envs: [{ name: 'dev', vars: [{ name: 'host', value: `127.0.0.1:${port}`, secret: false }, { name: 'tok', value: 'tok-secret-e2e', secret: true }] }] } });
    await onHttp(async (page, panel) => {
      await fresh(page);
      await page.context().grantPermissions(['clipboard-read', 'clipboard-write']);
      await panel.getByRole('textbox', { name: 'URL' }).fill('example.com/x');
      await panel.getByRole('button', { name: 'Use https://' }).click();
      assert.equal(await panel.getByRole('textbox', { name: 'URL' }).inputValue(), 'https://example.com/x');
      await panel.getByRole('textbox', { name: 'URL' }).fill('http://{{host}}/echo?t={{tok}}');
      await panel.getByText(`Sends to http://127.0.0.1:${port}/echo?t=•••`).waitFor();
      await panel.getByRole('button', { name: 'Copy with secrets' }).click();
      await panel.getByRole('button', { name: 'Copied' }).waitFor();
      const copied = await page.evaluate(() => navigator.clipboard.readText());
      assert.ok(copied.includes(`http://127.0.0.1:${port}/echo?t=tok-secret-e2e`), copied);
      await panel.getByRole('button', { name: 'Copy as cURL' }).click();
      await page.waitForFunction((was) => navigator.clipboard.readText().then((t) => t !== was), copied);
      const masked = await page.evaluate(() => navigator.clipboard.readText());
      assert.ok(masked.includes(`127.0.0.1:${port}`) && !masked.includes('tok-secret-e2e'), masked);
      // nothing to copy without a URL
      await panel.getByRole('textbox', { name: 'URL' }).fill('');
      assert.equal(await panel.getByRole('button', { name: 'Copy as cURL' }).isDisabled(), true);
    });
  });

  it('shows the response on a phone after Send', async () => {
    const page = await c.page(browser, { tab: 'HTTP', width: 375, height: 700 });
    try {
      const panel = page.getByRole('tabpanel', { name: 'HTTP' });
      await fresh(page);
      await panel.getByRole('textbox', { name: 'URL' }).fill(`${base}/echo`);
      await panel.getByRole('button', { name: 'Send', exact: true }).click();
      await panel.locator('.status').first().waitFor({ timeout: 10000 });
      await page.waitForTimeout(800); // the smooth scroll
      // the status line is on screen, not below the whole form
      const top = await panel.locator('.right .status').first().evaluate((el) => el.getBoundingClientRect().top);
      assert.ok(top >= 0 && top < 650, `the response is ${top}px down a 700px screen`);
    } finally {
      await page.context().close();
    }
  });
});
