// The Config panel: settings read from files and commands, compared key by key and line by line,
// secrets masked until asked, and the assistant reading only what the user marked, secrets never.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { launchBrowser, startConduit, tempDir } from './lib/conduit.mjs';

const dir = tempDir('conduit-e2e-config');
const staging = join(dir, '.env.staging');
const prod = join(dir, '.env.production');
const yaml = join(dir, 'app.yaml');

let c;
let browser;
let page;
before(async () => {
  writeFileSync(staging, 'DB_HOST=staging-db\nPOOL_MAX=10\nDB_PASSWORD=stg-secret-pw\nFEATURE_X=on\n');
  writeFileSync(prod, 'DB_HOST=prod-db\nPOOL_MAX=10\nDB_PASSWORD=prod-secret-pw\nNOTE=<img src=x onerror="document.title=\'PWNED\'">\n');
  writeFileSync(yaml, 'db:\n  host: yaml-db\n  pool: {max: 20}\nid: 12345678901234567890\n');
  c = await startConduit();
  browser = await launchBrowser();
  await c.seed({
    'conduit.config.sources.v1': [
      { name: 'staging', kind: 'file', path: staging, command: '', params: {}, format: 'auto', aiRead: true },
      { name: 'prod', kind: 'file', path: prod, command: '', params: {}, format: 'auto', aiRead: true },
      { name: 'cm', kind: 'command', path: '', command: 'show-cm', params: { name: 'web' }, format: 'auto' },
      { name: 'vault', kind: 'command', path: '', command: 'show-vault', params: {}, format: 'auto', aiRead: true },
    ],
    'conduit.commands.v1': [
      { name: 'show-vault', command: `printf '{"data":{"data":{"db":"hunter2vault","api":"plain-value"}}}'`, cwd: '', mode: 'once', description: '', timeoutSecs: '60', changes: false },
      { name: 'show-cm', command: "printf 'data:\\n  NAME: %s\\n  TOKEN: cm-secret-tok\\n' {{name}}", cwd: '', mode: 'once', description: '', timeoutSecs: '60', changes: false },
    ],
  });
  page = await c.page(browser, { tab: 'Config' });
});
after(async () => {
  await browser?.close();
  await c?.stop();
  rmSync(dir, { recursive: true, force: true });
});

const panel = () => page.getByRole('tabpanel', { name: 'Config' });
const addSaved = async (name) => {
  await panel().getByLabel('Saved sources').selectOption(name);
  await panel().getByRole('button', { name: 'Add to comparison' }).click();
};
const table = () => panel().locator('.cfg-table');

describe('Config', () => {
  it('compares sources key by key: what one lacks, what differs, secrets masked until asked', async () => {
    await addSaved('staging');
    await addSaved('prod');
    await table().getByText('prod-db').waitFor({ timeout: 5000 });
    const row = (key) => table().locator('tr', { has: page.locator('th', { hasText: new RegExp(`^${key}$`) }) });
    assert.match(await row('FEATURE_X').textContent(), /missing/);
    assert.match(await row('DB_HOST').getAttribute('class'), /cfg-differs/);
    assert.equal(await row('POOL_MAX').getAttribute('class'), null);
    // the passwords: masked, one click shows one
    assert.ok(!(await table().textContent()).includes('secret-pw'));
    await row('DB_PASSWORD').getByRole('button').first().click();
    await table().getByText('stg-secret-pw').waitFor();
    assert.ok(!(await table().textContent()).includes('prod-secret-pw'));
    await panel().getByLabel('Only differences').check();
    assert.equal(await row('POOL_MAX').count(), 0);
    await panel().getByLabel('Only differences').uncheck();
    // a hostile value is text
    await table().getByText('<img src=x', { exact: false }).waitFor();
    assert.notEqual(await page.title(), 'PWNED');
    assert.equal(await page.locator('img[src="x"]').count(), 0);
  });

  it('reads YAML with every digit, and a registered command’s output', async () => {
    await panel().getByLabel('Saved sources').selectOption('');
    await panel().getByLabel('File').fill(yaml);
    await panel().getByRole('button', { name: 'Add to comparison' }).click();
    await table().getByText('12345678901234567890').waitFor({ timeout: 5000 });
    await table().locator('th', { hasText: /^db\.pool\.max$/ }).waitFor();
    await addSaved('cm');
    await table().locator('th', { hasText: /^data\.NAME$/ }).waitFor({ timeout: 10000 });
    await table().getByText('web', { exact: true }).waitFor();
    assert.ok(!(await table().textContent()).includes('cm-secret-tok'));
    await page.screenshot({ path: join(tmpdir(), 'conduit-e2e-config.png') });
  });

  it('shows two sources line by line, secrets masked', async () => {
    await panel().getByRole('button', { name: 'Text diff' }).click();
    const diff = panel().getByLabel('Line differences');
    await diff.waitFor();
    const text = await diff.textContent();
    assert.match(text, /-DB_HOST=staging-db/);
    assert.match(text, /\+DB_HOST=prod-db/);
    assert.ok(!text.includes('secret-pw'), 'a secret shows in the diff');
    // the changed password counts as changed though both sides read `DB_PASSWORD=•••` (diffed after
    // masking, it showed as unchanged and the counts moved with Show secrets)
    assert.equal(await diff.locator('.cfg-del').filter({ hasText: 'DB_PASSWORD' }).count(), 1);
    assert.equal(await diff.locator('.cfg-add').filter({ hasText: 'DB_PASSWORD' }).count(), 1);
    assert.equal(await diff.locator('.cfg-hidden-change').count(), 2);
    const counts = () => panel().getByText(/\d+ removed · \d+ added/).textContent();
    const masked = await counts();
    await panel().getByLabel('Show secrets').check();
    assert.match(await diff.textContent(), /prod-secret-pw/);
    assert.equal(await counts(), masked, 'the counts changed with Show secrets');
    await panel().getByLabel('Show secrets').uncheck();
    await panel().getByRole('button', { name: 'Compare keys' }).click();
    assert.deepEqual(page.errors, []);
  });

  it('keeps a long value in its own column', async () => {
    const long = join(dir, '.env.long');
    writeFileSync(long, `DB_HOST=long-db\nPOOL_MAX=10\nBLOB=${'x'.repeat(600)}\n`);
    await panel().getByLabel('Saved sources').selectOption('');
    await panel().getByRole('button', { name: 'File', exact: true }).click();
    await panel().getByLabel('File', { exact: true }).fill(long);
    await panel().getByRole('button', { name: 'Add to comparison' }).click();
    await table().getByText('long-db').waitFor();
    // every source's column as wide as the others: the long one wraps, the rest are not squeezed
    const widths = await table().locator('thead th').evaluateAll((ths) => ths.slice(1).map((th) => Math.round(th.getBoundingClientRect().width)));
    assert.ok(Math.max(...widths) - Math.min(...widths) <= 2, `column widths ${widths.join(', ')}`);
    await panel().getByRole('button', { name: /^Remove .*long/ }).click();
  });

  it('says why a file does not read', async () => {
    const bad = join(dir, 'bad.yaml');
    writeFileSync(bad, 'a: [\n');
    await panel().getByLabel('Saved sources').selectOption('');
    await panel().getByRole('group', { name: 'Kind of source' }).getByRole('button', { name: 'File' }).click();
    await panel().getByLabel('File').fill(bad);
    await panel().getByRole('button', { name: 'Add to comparison' }).click();
    await panel().getByText(/not YAML/).waitFor({ timeout: 5000 });
  });

  it('refuses a file built to exhaust the reader, and keeps answering', async () => {
    let bomb = 'a: &a [x, x, x, x, x, x, x, x, x, x]\n';
    for (const [n, p] of [['b', 'a'], ['c', 'b'], ['d', 'c'], ['e', 'd'], ['f', 'e'], ['g', 'f'], ['h', 'g']]) bomb += `${n}: &${n} [${Array(10).fill(`*${p}`).join(', ')}]\n`;
    const files = { 'bomb.yaml': bomb, 'deep.toml': `a = ${'['.repeat(100000)}${']'.repeat(100000)}` };
    for (const [name, text] of Object.entries(files)) {
      writeFileSync(join(dir, name), text);
      const r = await c.api('/api/config/read', { method: 'POST', body: { source: { kind: 'file', path: join(dir, name), format: 'auto' } } });
      assert.equal(r.json?.ok, false, `${name} was read`);
      assert.match(r.json.error, /expand|deep/);
    }
    assert.equal((await c.api('/api/ai-panel/tasks')).status, 200, 'the server stopped answering');
  });

  it('masks a private key over several lines in the text it shows', async () => {
    const pem = join(dir, '.env.pem');
    writeFileSync(pem, 'TLS_KEY="-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\n-----END PRIVATE KEY-----"\nHOST=h\n');
    const r = await c.api('/api/config/read', { method: 'POST', body: { source: { kind: 'file', path: pem, format: 'auto' } } });
    assert.equal(r.json.entries.length, 2, JSON.stringify(r.json.entries));
    assert.ok(!r.json.maskedText.includes('MIIEvQIBADANBgkqhkiG9w0BAQEFAASC'), r.json.maskedText);
  });

  it('draws a large file’s keys as the reader scrolls, every one of them reachable', async () => {
    const big = join(dir, 'big.env');
    writeFileSync(big, Array.from({ length: 5000 }, (_, i) => `KEY_${i}=v${i}`).join('\n'));
    await panel().getByRole('button', { name: 'Compare keys' }).click();
    await panel().getByLabel('Saved sources').selectOption('');
    await panel().getByRole('group', { name: 'Kind of source' }).getByRole('button', { name: 'File' }).click();
    await panel().getByLabel('File', { exact: true }).fill(big);
    await panel().getByRole('button', { name: 'Add to comparison' }).click();
    await table().locator('th', { hasText: /^KEY_0$/ }).waitFor({ timeout: 10000 });
    const drawnRows = () => table().locator('tbody tr').count();
    const first = await drawnRows();
    assert.ok(first < 1000, `all ${first} rows drawn at once`);
    // scrolled to the end, more come
    await panel().locator('.cfg-table-wrap').evaluate((el) => (el.scrollTop = el.scrollHeight));
    await page.waitForFunction((n) => document.querySelectorAll('.cfg-table tbody tr').length > n, first);
    // and any key is found by its name
    await panel().getByLabel('Keys with').fill('KEY_4999');
    await table().locator('th', { hasText: /^KEY_4999$/ }).waitFor();
    await panel().getByLabel('Keys with').fill('');
  });

  it('lets the assistant read and compare marked sources, never their secrets', async () => {
    const v = await c.mcp('config_read', { source: 'vault' });
    assert.ok(!v.text.includes('hunter2vault') && !v.text.includes('plain-value'), `a secret store's values reached the assistant: ${v.text}`);
    const r = await c.mcp('config_read', { source: 'prod' });
    assert.equal(r.error, false, r.text);
    assert.match(r.text, /prod-db/);
    assert.ok(!r.text.includes('prod-secret-pw'), r.text);
    const d = await c.mcp('config_diff', { sources: ['staging', 'prod'] });
    const keys = Object.fromEntries(d.json.keys.map((k) => [k.key, { ...k, values: Object.fromEntries(k.values.map((x) => [x.source, x.value])) }]));
    assert.equal(keys.DB_HOST.values.prod, 'prod-db');
    assert.equal(keys.DB_PASSWORD.same, false, 'two different secrets differ');
    assert.ok(!d.text.includes('secret-pw'), d.text);
    assert.equal(keys.FEATURE_X.values.prod, null);
    assert.equal(keys.POOL_MAX, undefined, 'only differences by default');
    const refused = await c.mcp('config_read', { source: 'cm' });
    assert.ok(refused.error && /has not let/.test(refused.text), refused.text);
    const listed = (await c.mcp('connections')).json.config;
    assert.deepEqual(listed.map((s) => [s.name, s.aiCanRead]), [['staging', true], ['prod', true], ['cm', false], ['vault', true]]);
    assert.ok(!JSON.stringify(listed).includes(dir), 'connections named a path');
  });
});
