// Secrets live in the keychain, never in the data file or the window's own storage on disk. The
// development server keeps its "keychain" in conduit-keychain-dev.json beside the data, so these
// tests read it where the desktop app would ask the macOS Keychain.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { launchBrowser, startConduit } from './lib/conduit.mjs';

const SECRETS = ['VAR-SECRET-1', 'NAMED-KEY-2', 'pa%40ss-3', 'BASIC-PASS-4', 'Digest raw-5', 'CLIENT-SECRET-6', 'BEARER-7'];

/** Saved data holding every kind of secret, as the window saves it. */
const saved = () => ({
  'conduit.envs.v1': {
    active: 'dev',
    envs: [{ name: 'dev', vars: [
      { name: 'base', value: 'http://h:1', secret: false },
      { name: 'x', value: 'VAR-SECRET-1', secret: true },
      { name: 'API_KEY', value: 'NAMED-KEY-2', secret: false },
    ] }],
  },
  'conduit.db.conns.v1': [{ name: 'pg', driver: 'postgres', url: 'postgres://u:pa%40ss-3@127.0.0.1:1/db', aiRead: true }],
  'conduit.http.tabs.v1': [
    { id: 1, auth: { type: 'raw', bearer: 'BEARER-7', basicUser: 'u', basicPass: 'BASIC-PASS-4', raw: 'Digest raw-5', oauthClientSecret: 'CLIENT-SECRET-6' }, note: 'kept as written: ü \\u2028' },
  ],
  'conduit.theme.v1': 'dark',
});

const dataFile = (c) => readFileSync(join(c.dir, 'conduit-data.json'), 'utf8');
const keychain = (c) => (existsSync(join(c.dir, 'conduit-keychain-dev.json')) ? JSON.parse(readFileSync(join(c.dir, 'conduit-keychain-dev.json'), 'utf8')) : {});

describe('Keychain', () => {
  it('keeps every secret out of the data file, and gives the window back exactly what it saved', async () => {
    const c = await startConduit();
    try {
      await c.seed(saved());
      const file = dataFile(c);
      for (const s of SECRETS) assert.ok(!file.includes(s), `${s} is in the data file`);
      assert.ok(file.includes('http://h:1') && file.includes('kept as written'), 'what is not secret stays');
      const kept = Object.values(keychain(c));
      for (const s of SECRETS.filter((s) => s !== 'pa%40ss-3')) assert.ok(kept.includes(s), `${s} is not in the keychain`);
      const back = (await c.api('/api/store')).json;
      // as seed() saved them: a string as is, anything else as JSON
      for (const [k, v] of Object.entries(saved())) assert.equal(back[k], typeof v === 'string' ? v : JSON.stringify(v), `${k} came back changed`);
      // the assistant's view is filled in too: masking still knows the secrets
      const r = await c.mcp('connections');
      for (const s of SECRETS) assert.ok(!r.text.includes(s), `connections leaked ${s}`);
    } finally {
      await c.stop();
    }
  });

  it('keeps a secret out of the file wherever the HTTP panel holds it, and changes nothing else', async () => {
    const c = await startConduit();
    try {
      const tabs = [{
        query: [{ key: 'api_key', value: 'QK-1' }, { key: 'page', value: '2' }],
        form: [{ key: 'password', value: 'FP-2' }],
        headers: 'Accept: application/json\nAuthorization: Bearer HB-3',
        url: 'https://h/v1?token=UT-5&page=2',
        body: '{"user":"u","password":"BP-6"}',
        note: 'value',
      }];
      // a secret that reads like a key elsewhere: only its own string changes
      await c.seed({ 'conduit.http.tabs.v1': tabs, 'conduit.envs.v1': { envs: [{ name: 'dev', vars: [{ name: 'x', value: 'value', secret: true }] }] } });
      const file = dataFile(c);
      for (const s of ['QK-1', 'FP-2', 'HB-3', 'UT-5', 'BP-6']) assert.ok(!file.includes(s), `${s} is in the data file`);
      assert.equal((await c.api('/api/store')).json['conduit.http.tabs.v1'], JSON.stringify(tabs));
    } finally {
      await c.stop();
    }
  });

  it('moves the secrets an older Conduit left in the file at start', async () => {
    const old = Object.fromEntries(Object.entries(saved()).map(([k, v]) => [k, JSON.stringify(v)]));
    const c = await startConduit({ files: { 'conduit-data.json': JSON.stringify(old) } });
    try {
      const file = dataFile(c);
      for (const s of SECRETS) assert.ok(!file.includes(s), `${s} was left in the data file`);
      assert.equal((await c.api('/api/store')).json['conduit.envs.v1'], old['conduit.envs.v1']);
    } finally {
      await c.stop();
    }
  });

  it('shows a secret the keychain will not give as locked, sends nothing with it, and keeps it on save', async () => {
    const marker = '@@conduit-keychain:00000000-0000-0000-0000-000000000000@@';
    const file = { 'conduit.envs.v1': JSON.stringify({ active: 'dev', envs: [{ name: 'dev', vars: [{ name: 'x', value: marker, secret: true }] }] }) };
    const c = await startConduit({ files: { 'conduit-data.json': JSON.stringify(file) } });
    try {
      const r = await c.api('/api/store');
      assert.match(r.json['conduit.envs.v1'], /locked in Keychain/);
      assert.match(r.headers.get('x-conduit-store-warning') ?? '', /could not be read from the Keychain/);
      // a request carrying the stand-in is refused, wherever it is
      for (const [path, body] of [
        ['/api/http/send', { method: 'GET', url: 'http://127.0.0.1:1/', headers: { authorization: JSON.parse(r.json['conduit.envs.v1']).envs[0].vars[0].value } }],
        ['/api/db/query', { driver: 'postgres', url: `postgres://u:${marker}@127.0.0.1:1/x`, query: 'select 1' }],
        // the window base64-encodes a Basic password itself
        ['/api/http/send', { method: 'GET', url: 'http://127.0.0.1:1/', headers: { authorization: `Basic ${Buffer.from(`u:🔒 locked in Keychain — ${marker}`).toString('base64')}` } }],
      ]) {
        const sent = await c.api(path, { method: 'POST', body });
        assert.equal(sent.status, 423, `${path} sent a locked secret: ${sent.status} ${sent.text.slice(0, 200)}`);
      }
      // saved back as it came, the marker stays and nothing else is written
      const put = await c.api('/api/store', { method: 'PUT', body: r.json });
      assert.equal(put.json?.ok, true, put.text);
      assert.ok(dataFile(c).includes(marker));
      assert.ok(!dataFile(c).includes('locked in Keychain'));
    } finally {
      await c.stop();
    }
  });

  it('takes a deleted secret out of the keychain, and every secret on Reset data', async () => {
    const c = await startConduit();
    try {
      await c.seed(saved());
      const all = (await c.api('/api/store')).json;
      // the connection is deleted
      await c.api('/api/store', { method: 'PUT', body: { ...all, 'conduit.db.conns.v1': '[]' } });
      assert.ok(!Object.values(keychain(c)).includes('pa%40ss-3'), 'a deleted connection kept its password');
      assert.ok(Object.values(keychain(c)).includes('VAR-SECRET-1'));
      await c.api('/api/store', { method: 'DELETE' });
      assert.deepEqual(Object.keys(keychain(c)), [], 'Reset data left secrets in the keychain');
    } finally {
      await c.stop();
    }
  });

  it('leaves no secret in the window’s storage on disk', async () => {
    const c = await startConduit();
    const browser = await launchBrowser();
    try {
      await c.seed(saved());
      const page = await c.page(browser, { tab: 'HTTP' });
      // what the browser itself keeps for the page, as it would write it to disk
      const state = await page.context().storageState();
      const onDisk = (state.origins.find((o) => o.origin === c.base)?.localStorage ?? []).map((e) => e.name);
      assert.deepEqual(onDisk.filter((k) => !['conduit.theme.v1', 'conduit.welcomed.v1'].includes(k)), [], onDisk.join(', '));
      // the window itself has everything
      assert.equal(await page.evaluate(() => JSON.parse(localStorage.getItem('conduit.envs.v1')).envs[0].vars[1].value), 'VAR-SECRET-1');
      assert.deepEqual(page.errors, []);
    } finally {
      await browser.close();
      await c.stop();
    }
  });
});
