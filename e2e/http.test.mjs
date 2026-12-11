// The HTTP panel against a local echo server: what is sent (one Authorization, any method, the
// redirect choice), what History keeps (no credential, no file content), and that opening a
// past request never replaces a tab's unsent changes.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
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
});
