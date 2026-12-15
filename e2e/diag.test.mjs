// The Diag panel against servers of its own: a TLS server whose certificate has under a day left
// and one whose certificate expired (made with `openssl` on the PATH), Conduit's own port for TCP
// and its webhook receiver for the health board. The assistant prepares a check, the user presses
// Check, and the assistant reads a result shaped for it (passed, no attempt record).

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, readFileSync } from 'node:fs';
import { createServer } from 'node:https';
import { join } from 'node:path';
import { launchBrowser, reveal, startConduit, tempPath } from './lib/conduit.mjs';

/** A key and a self-signed certificate for localhost: valid one day from now, or over a given
 *  span (`-not_before` / `-not_after`, OpenSSL 3.4 or later). */
function certificate(dates) {
  const dir = tempPath('conduit-diag-cert');
  mkdirSync(dir);
  const [key, cert] = [join(dir, 'key.pem'), join(dir, 'cert.pem')];
  const when = dates ? ['-not_before', dates[0], '-not_after', dates[1]] : ['-days', '1'];
  execFileSync('openssl', ['req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:prime256v1', '-nodes', '-keyout', key, '-out', cert, ...when, '-subj', '/CN=localhost', '-addext', 'subjectAltName=DNS:localhost,IP:127.0.0.1'], { stdio: 'ignore' });
  return { key: readFileSync(key), cert: readFileSync(cert) };
}

/** An HTTPS server on a free local port with that certificate. */
async function tlsServer(pair) {
  const s = createServer(pair, (_req, res) => res.end('ok'));
  await new Promise((ok) => s.listen(0, '127.0.0.1', ok));
  return s;
}

let c;
let browser;
let page;
let lastDay;
/** when the one-day certificate was made: its end is a whole day after that second */
let lastDayMade;
let expired;
let expiredMade = true;
before(async () => {
  lastDayMade = Date.now();
  lastDay = await tlsServer(certificate());
  try {
    expired = await tlsServer(certificate(['20260101000000Z', '20260102000000Z']));
  } catch {
    // an OpenSSL before 3.4 cannot date a certificate in the past
    expiredMade = false;
  }
  c = await startConduit();
  browser = await launchBrowser();
  page = await c.page(browser, { tab: 'Diag' });
});
after(async () => {
  lastDay?.close();
  expired?.close();
  await browser?.close();
  await c?.stop();
});

const diag = () => page.getByRole('tabpanel', { name: 'Diag' });
const nav = (name) => diag().getByRole('button', { name, exact: true }).click();
const check = () => diag().getByRole('button', { name: 'Check', exact: true }).click();

describe('Diag', () => {
  it('reads a certificate with hours left as not expired, and gives the assistant a lean result', async () => {
    const port = lastDay.address().port;
    // a URL pasted as the host: read as its host and port
    const prep = await c.mcp('diag_prepare', { check: 'tls', host: `https://localhost:${port}/health`, note: 'cert soon' });
    assert.ok(prep.json?.id, prep.text);
    await reveal(diag());
    await diag().getByText('Prepared by the AI assistant: cert soon').waitFor({ timeout: 5000 });
    assert.equal(await diag().getByLabel('Host').inputValue(), 'localhost');
    assert.equal(await diag().getByLabel('Port').inputValue(), String(port));
    // read within the second it was made, it still has a whole day left: wait that second out
    await page.waitForTimeout(Math.max(0, lastDayMade + 2000 - Date.now()));
    await check();
    await diag().getByText(/^Failed · expires in 2[0-3] hours$/).waitFor({ timeout: 10000 });
    assert.equal(await diag().getByText(/expired/).count(), 0, 'a certificate in its last day read as expired');
    await diag().getByText(/^Failed · trusted neither by public clients nor by this Mac/).waitFor();
    const row = (name) => diag().locator('tr', { has: page.locator('td', { hasText: new RegExp(`^${name}$`) }) });
    assert.match(await row('alt names').textContent(), /localhost, 127\.0\.0\.1/);
    assert.match(await row('days left').textContent(), /0 \(2[0-3] hours\)/);
    assert.match(await row('chain').textContent(), /1\. localhost/);
    const r = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 10 });
    assert.equal(r.json.passed, false, r.text);
    assert.equal(r.json.expired, false, r.text);
    assert.ok(r.json.secondsLeft > 0 && r.json.secondsLeft <= 86400, r.text);
    assert.equal(r.json.daysLeft, 0, r.text);
    assert.equal(r.json.authorized, false, r.text);
    assert.equal(r.json.osTrusted, false, r.text);
    assert.ok(!('log' in r.json) && !('detail' in r.json), `the record reached the assistant: ${r.text}`);
  });

  it('says how long ago a certificate expired, from a host:port typed into the host field', { skip: !expiredMade && 'openssl cannot date a certificate in the past' }, async () => {
    const port = expired.address().port;
    await diag().getByLabel('Host').fill(`localhost:${port}`);
    await diag().getByLabel('Port').fill('');
    await check();
    await diag().getByText(/^Failed · certificate expired \d+ days ago$/).waitFor({ timeout: 10000 });
    assert.equal(await diag().getByLabel('Host').inputValue(), 'localhost');
    assert.equal(await diag().getByLabel('Port').inputValue(), String(port));
  });

  it('names the address that answered a TCP check', async () => {
    await nav('TCP port');
    await diag().getByLabel('Host').fill('127.0.0.1');
    await diag().getByLabel('Port').fill(String(c.port));
    await check();
    await diag().getByText(`Passed · port open · answered by 127.0.0.1:${c.port}`).waitFor({ timeout: 10000 });
  });

  it('puts back the fields the assistant replaced', async () => {
    await nav('TCP port');
    await diag().getByLabel('Host').fill('mine.example');
    await diag().getByLabel('Port').fill('8443');
    const prep = await c.mcp('diag_prepare', { check: 'tcp', host: 'theirs.example:9000', note: 'theirs' });
    await reveal(diag());
    await diag().getByText('Prepared by the AI assistant: theirs').waitFor({ timeout: 5000 });
    assert.equal(await diag().getByLabel('Port').inputValue(), '9000');
    await diag().getByRole('button', { name: 'Put back what was here' }).click();
    assert.equal(await diag().getByLabel('Host').inputValue(), 'mine.example');
    assert.equal(await diag().getByLabel('Port').inputValue(), '8443');
    const r = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 5 });
    assert.match(r.json.error, /put back/, r.text);
  });

  it('keeps a health board under a name, deletes it on a second click, and reports each URL as passed or not', async () => {
    await nav('Health board');
    const ok = `http://127.0.0.1:${c.receiverPort}/api/webhook/in/up`;
    await diag().getByLabel('URLs').fill(ok);
    await diag().getByRole('button', { name: 'Save', exact: true }).click();
    await diag().getByPlaceholder('Name to save as').fill('local');
    await diag().getByPlaceholder('Name to save as').press('Enter');
    await diag().getByText('Saved "local"').waitFor();
    await diag().getByLabel('URLs').fill('');
    await diag().getByLabel('Saved boards').selectOption('local');
    assert.equal(await diag().getByLabel('URLs').inputValue(), ok);
    const del = diag().getByRole('button', { name: 'Delete', exact: true });
    await del.click();
    await diag().getByRole('button', { name: 'Click again to delete' }).waitFor();
    // a second click straight away is taken as a double-click, not a confirmation
    await page.waitForTimeout(700);
    await diag().getByRole('button', { name: 'Click again to delete' }).click();
    await diag().getByText('Deleted "local"').waitFor();
    assert.equal(await diag().getByLabel('Saved boards').locator('option', { hasText: 'local' }).count(), 0);

    const bad = 'http://127.0.0.1:9/nothing-listens';
    const prep = await c.mcp('diag_prepare', { check: 'health', urls: [ok, bad], note: 'board' });
    await reveal(diag());
    await diag().getByText('Prepared by the AI assistant: board').waitFor({ timeout: 5000 });
    await check();
    const r = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 15 });
    assert.equal(r.json.passed, false, r.text);
    assert.equal(r.json.urls[ok].passed, true, r.text);
    assert.equal(r.json.urls[bad].passed, false, r.text);
    assert.ok(!r.text.includes('"log"') && !r.text.includes('"detail"'), r.text);
  });

  it('accepts a health URL whose scheme is in capitals, as the panel does', async () => {
    const r = await c.mcp('diag_prepare', { check: 'health', urls: [`HTTP://127.0.0.1:${c.receiverPort}/api/webhook/in/caps`] });
    assert.equal(r.error, false, r.text);
  });
  it('fills {{variables}} on the board, says which lines it skips, and turns Poll into Stop', async () => {
    // seeded with no page open: an open page saves its own copy over the store as it leaves
    await page.context().close();
    await c.seed({ 'conduit.envs.v1': { active: 'dev', envs: [{ name: 'dev', vars: [{ name: 'recv', value: `127.0.0.1:${c.receiverPort}`, secret: false }] }] } });
    page = await c.page(browser, { tab: 'Diag' });
    await nav('Health board');
    await diag().getByLabel('URLs').fill('http://{{recv}}/api/webhook/in/vars\nexample.com/healthz\nhttp://{{nope}}/x');
    await diag().getByText(/Not checked: line 2 \(example\.com\/healthz\): no http:\/\/ or https:\/\/ at the start/).waitFor();
    await diag().getByRole('button', { name: 'Check', exact: true }).click();
    await diag().locator('tr', { hasText: '{{recv}}' }).getByText(/Passed/).waitFor({ timeout: 15000 });
    await diag().locator('tr', { hasText: '{{nope}}' }).getByText(/unknown variable `nope`/).waitFor();
    await diag().getByRole('button', { name: 'Poll every 10 s' }).click();
    await diag().getByRole('button', { name: 'Stop polling' }).click();
    await diag().getByRole('button', { name: 'Poll every 10 s' }).waitFor();
  });

  it('checks an internationalised host by its ASCII name', async () => {
    const r = await c.api('/api/diag/dns', { method: 'POST', body: { host: '例子.测试' } });
    // whatever the resolver says, the name asked for is the punycode one, never %-encoded
    assert.ok(!JSON.stringify(r.json).includes('%E4'), r.text);
    assert.ok(JSON.stringify(r.json).includes('xn--fsqu00a.xn--0zwm56d'), r.text.slice(0, 400));
  });
});
