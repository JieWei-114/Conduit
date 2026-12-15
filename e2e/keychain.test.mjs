// Secrets live in the keychain, never in the data file or the window's own storage on disk. The
// development server keeps its "keychain" in conduit-keychain-dev.json beside the data, so these
// tests read it where the desktop app would ask the macOS Keychain.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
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
        query: [{ key: 'api_key', value: 'QK-1' }, { key: 'page', value: '2' }, { key: 'key', value: 'QK-7' }],
        form: [{ key: 'password', value: 'FP-2' }],
        // names the window masks by the list both share (a webhook call's, sent on to HTTP); a
        // body's fields go by their words, so its `key` is data, as a Kafka record's is
        headers: 'Accept: application/json\nAuthorization: Bearer HB-3\nX-Webhook-Key: HK-8',
        url: 'https://h/v1?token=UT-5&page=2&key=UK-9',
        body: '{"user":"u","password":"BP-6","key":"BK-10"}',
        note: 'value',
      }];
      // a secret that reads like a key elsewhere: only its own string changes
      await c.seed({ 'conduit.http.tabs.v1': tabs, 'conduit.envs.v1': { envs: [{ name: 'dev', vars: [{ name: 'x', value: 'value', secret: true }] }] } });
      const file = dataFile(c);
      for (const s of ['QK-1', 'FP-2', 'HB-3', 'UT-5', 'BP-6', 'QK-7', 'HK-8', 'UK-9']) assert.ok(!file.includes(s), `${s} is in the data file`);
      assert.ok(file.includes('BK-10'), "a body's `key` field is data, kept in the file");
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

  it('mends a body an older Conduit broke at start, moves its secrets, and leaves no copy of the file behind', async () => {
    // what an older build left: the secrets put back unescaped, no marker left; beside it a
    // negative test written by hand, which is no secret and stays byte for byte
    const leaked = ['p"w-LEAK1', '-----BEGIN PRIVATE KEY-----\nLEAK2+/=\nLEAK3\n-----END PRIVATE KEY-----\n'];
    const broken = `{"user":"u","password":"${leaked[0]}","privateKey":"${leaked[1]}"}`;
    const negative = '{"name": "O"Brien", "re": "\\d+"}';
    const tabs = JSON.stringify([{ id: 1, body: negative }, { id: 2, body: broken }]);
    const data = JSON.stringify({ 'conduit.http.tabs.v1': tabs });
    // as it is, and as a crash left it mid-mend (the copy of the file as it was still beside it)
    for (const files of [{ 'conduit-data.json': data }, { 'conduit-data.json': data, 'conduit-data.json.mending': data }]) {
      const c = await startConduit({ files });
      try {
        const file = dataFile(c);
        const forms = leaked.flatMap((s) => [s, JSON.stringify(s).slice(1, -1), JSON.stringify(JSON.stringify(s).slice(1, -1)).slice(1, -1)]);
        for (const f of [...forms, 'LEAK1', 'LEAK2', 'LEAK3']) assert.ok(!file.includes(f), `${JSON.stringify(f)} is in the data file`);
        const kept = Object.values(keychain(c));
        for (const s of leaked) assert.ok(kept.includes(s), `${JSON.stringify(s)} is not in the keychain`);
        const left = readdirSync(c.dir).filter((n) => /mending|before-mend/.test(n));
        assert.deepEqual(left, [], 'no copy of the file with its secrets is left');
        const back = JSON.parse((await c.api('/api/store')).json['conduit.http.tabs.v1']);
        assert.equal(back[0].body, negative);
        assert.deepEqual(JSON.parse(back[1].body), { user: 'u', password: leaked[0], privateKey: leaked[1] });
      } finally {
        await c.stop();
      }
    }
  });

  it('keeps data that merely reads like a credential in the file, and brings back what an older Conduit moved out', async () => {
    // an older build put a variable called `author` and part of a query in the keychain
    const m = (id) => `@@conduit-keychain:${id}@@`;
    const file = {
      'conduit.envs.v1': JSON.stringify({ active: 'dev', envs: [{ name: 'dev', vars: [
        { name: 'author', value: m('11111111-0000-0000-0000-000000000001'), secret: false },
        { name: 'password', value: m('11111111-0000-0000-0000-000000000002'), secret: false },
      ] }] }),
      'conduit.db.tabs.v1': JSON.stringify([{ query: `SELECT * FROM posts WHERE author=${m('11111111-0000-0000-0000-000000000003')}` }]),
    };
    const kc = { '11111111-0000-0000-0000-000000000001': 'bob', '11111111-0000-0000-0000-000000000002': 'PW-11', '11111111-0000-0000-0000-000000000003': "'bob'" };
    const c = await startConduit({ files: { 'conduit-data.json': JSON.stringify(file), 'conduit-keychain-dev.json': JSON.stringify(kc) } });
    try {
      const text = dataFile(c);
      assert.ok(text.includes("WHERE author='bob'"), text);
      assert.ok(!text.includes('PW-11') && text.includes(m('11111111-0000-0000-0000-000000000002')), 'the password stays in the keychain');
      assert.deepEqual(Object.values(keychain(c)), ['PW-11'], 'what is no secret left the keychain');
      // and new data like it never goes there
      const store = (await c.api('/api/store')).json;
      store['conduit.kafka.tabs.v1'] = JSON.stringify({ tabs: [{ id: 1, topic: 'orders', key: 'monkey-1', value: '{"order":1}', headers: 'trace: abc' }] });
      store['conduit.http.history.v1'] = JSON.stringify([{ form: { method: 'GET', url: 'https://h/x?keyword=shoes&author=bob', headers: 'Author: bob', body: '' } }]);
      const put = await c.api('/api/store', { method: 'PUT', body: store });
      assert.equal(put.json?.ok, true, put.text);
      const after = dataFile(c);
      for (const kept of ['monkey-1', 'order', 'keyword=shoes&author=bob', 'Author: bob']) assert.ok(after.includes(kept), `${kept} left the file`);
      assert.deepEqual(Object.values(keychain(c)), ['PW-11']);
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
