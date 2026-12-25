// Pictures and video made for money. The makers are a stand-in on this machine: nothing is ever
// sent to them, and no real key is used.
import assert from 'node:assert/strict';
import { after, before, describe, it } from 'node:test';
import { createServer } from 'node:http';
import { crc32, deflateSync } from 'node:zlib';
import { launchBrowser, startConduit } from './lib/conduit.mjs';

const chunk = (name, data) => {
  const body = Buffer.concat([Buffer.from(name), data]);
  const out = Buffer.alloc(8);
  out.writeUInt32BE(data.length);
  out.writeUInt32BE(crc32(body), 4);
  return Buffer.concat([out.subarray(0, 4), body, out.subarray(4)]);
};
const png = (r, g, b) => {
  const head = Buffer.from([0, 0, 0, 96, 0, 0, 0, 64, 8, 2, 0, 0, 0]);
  const line = Buffer.concat([Buffer.from([0]), Buffer.concat(Array(96).fill(Buffer.from([r, g, b])))]);
  return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), chunk('IHDR', head), chunk('IDAT', deflateSync(Buffer.concat(Array(64).fill(line)))), chunk('IEND', Buffer.alloc(0))]);
};
const mp4 = Buffer.concat([Buffer.from([0, 0, 0, 24]), Buffer.from('ftypisom'), Buffer.alloc(5000, 7)]);
const KEY = 'stand-in-key-0123456789';

let c, browser, page, maker, seen, env, polls;
let some = 0;
const call = async (method, path, body) => (await c.api('/api/ai-panel/media' + path, { method, body })).json;
const all = async () => (await call('GET', '')).value;
const until = async (state) => {
  for (let i = 0; i < 200; i++) {
    const m = (await all()).made[0];
    if (m.state === state) return m;
    await new Promise((r) => setTimeout(r, 50));
  }
  throw new Error(`never ${state}: ${JSON.stringify((await all()).made[0])}`);
};
const ask = async (wish, more = {}) => (await call('POST', '', { wish, ...more })).value;
const paid = () => seen.filter((r) => r.method === 'POST');

before(async () => {
  seen = [];
  polls = 0;
  maker = createServer(async (req, res) => {
    let raw = '';
    for await (const d of req) raw += d;
    const body = raw ? JSON.parse(raw) : null;
    seen.push({ method: req.method, url: req.url, key: req.headers['x-goog-api-key'] ?? req.headers.authorization, body });
    const say = (code, v, headers = {}) => (res.writeHead(code, { 'content-type': 'application/json', ...headers }), res.end(JSON.stringify(v)));
    const right = [KEY, `Bearer ${KEY}`].includes(seen.at(-1).key);
    if (/\/models$/.test(req.url)) return right ? say(200, {}) : say(req.url.startsWith('/v1beta') ? 400 : 401, { error: { message: 'bad key' } });
    if (body?.input?.[0].text.includes('SLOW') || body?.prompt?.includes('SLOW')) return;
    if (req.url.startsWith('/v1/images/')) {
      if (body.prompt.includes('FORBIDDEN')) return say(400, { error: { type: 'image_generation_user_error', code: 'moderation_blocked', message: 'no' } });
      return say(200, { data: Array.from({ length: body.n }, () => ({ b64_json: png(40, 90, 200).toString('base64') })), usage: { input_tokens_details: { text_tokens: 1000, image_tokens: 0 }, output_tokens: 1449 } });
    }
    if (req.url === '/v1beta/interactions') {
      const video = body.response_format.type === 'video';
      const content = !video ? { type: 'image', data: png(220, 120, 40).toString('base64') } : body.response_format.delivery ? { type: 'video', uri: 'https://elsewhere.example/v1beta/files/vid-1:download?alt=media' } : { type: 'video', data: mp4.toString('base64') };
      return say(200, { id: 'v1_abc', steps: [{ type: 'thought', content: [{ type: 'thought', text: 'hm' }] }, { type: 'model_output', content: body.input[0].text.includes('NOTHING') || (body.input[0].text.includes('SOME') && ++some % 2) ? [{ type: 'text', text: 'I would rather not' }] : [content] }] });
    }
    if (req.url === '/v1beta/files/vid-1') return say(200, { state: ++polls > 1 ? 'ACTIVE' : 'PROCESSING' });
    if (req.url === '/v1beta/files/vid-1:download?alt=media') return res.writeHead(200), res.end(mp4);
    say(req.method === 'DELETE' ? 200 : 404, {});
  });
  await new Promise((r) => maker.listen(0, '127.0.0.1', r));
  env = { CONDUIT_TEST_MEDIA: `http://127.0.0.1:${maker.address().port}` };
  c = await startConduit({ env });
  browser = await launchBrowser();
  page = await c.page(browser, { tab: 'AI' });
  await page.getByRole('navigation', { name: 'AI panel' }).getByRole('button', { name: 'Pictures' }).click();
});
after(async () => {
  await browser?.close();
  await c?.stop();
  maker?.closeAllConnections();
  maker?.close();
});

describe('pictures and video', () => {
  it('takes a key only when its maker does, and never shows it again', async () => {
    await page.getByText('Nothing made yet').waitFor();
    await page.getByLabel('Your Google key').fill('a-wrong-key-000');
    await page.getByRole('button', { name: 'Keep it' }).click();
    await page.getByText('Google does not take this key').waitFor();
    await page.getByLabel('Your Google key').fill(KEY);
    await page.getByRole('button', { name: 'Keep it' }).click();
    await page.getByRole('button', { name: 'Make it, about $0.034' }).waitFor();
    assert.ok(!(await c.api('/api/ai-panel/media')).text.includes(KEY));
    assert.equal(paid().length, 0);
  });

  it('is made once, by a second press on its price', async () => {
    await page.getByLabel('What to make', { exact: true }).fill('A fox in snow');
    await page.locator('.media-choices').getByLabel('How many').selectOption('2');
    const pay = page.locator('.media-pay').getByRole('button');
    await pay.click();
    await page.getByRole('button', { name: /pay about \$0\.067/ }).waitFor();
    assert.equal(paid().length, 0, 'one press costs nothing');
    await page.waitForTimeout(700);
    await pay.click();
    const card = page.getByRole('article', { name: 'A fox in snow' });
    await card.getByRole('img').nth(1).waitFor();
    assert.ok(await card.getByRole('img').first().evaluate((i) => i.decode().then(() => i.naturalWidth)));
    assert.equal(paid().length, 2);
    const { key, body } = paid()[0];
    assert.deepEqual([key, body.model, body.store, body.response_format.aspect_ratio, body.response_format.image_size], [KEY, 'gemini-nano-banana-3', false, '1:1', '1K']);
    await page.getByText('About $0.067 this month').waitFor();
    const m = (await all()).made[0];
    assert.match((await call('POST', `/${m.id}/pay`, { price: m.price })).error, /already/);
    assert.equal(paid().length, 2);
  });

  it('gives a picture made before to be changed', async () => {
    const n = paid().length;
    await page.getByRole('article', { name: 'A fox in snow' }).getByTitle(/Change this picture/).first().click();
    await page.getByLabel('Take this picture off').waitFor();
    await page.getByLabel('What to make', { exact: true }).fill('The same at night');
    await page.locator('.media-choices').getByLabel('How many').selectOption('1');
    const pay = page.locator('.media-pay').getByRole('button');
    await pay.click();
    await page.waitForTimeout(700);
    await pay.click();
    await page.getByRole('article', { name: 'The same at night' }).getByRole('img').waitFor();
    assert.equal(paid()[n].body.input[1].data, png(220, 120, 40).toString('base64'));
  });

  it('counts what the maker says it came to, and not what it refused', async () => {
    assert.equal((await call('POST', '/key', { maker: 'openai', key: KEY })).ok, true);
    const wish = { prompt: 'A boat', model: 'gpt-image-2.6-sunburst', grade: 'medium', shape: '1:1', count: 1 };
    const before = (await all()).spent;
    const m = await ask(wish, { given: [png(1, 2, 3).toString('base64')] });
    assert.equal((await call('POST', `/${m.id}/pay`, { price: m.price })).ok, true);
    assert.ok(Math.abs((await until('done')).cost - 0.04847) < 1e-9);
    assert.match(paid().at(-1).body.images[0].image_url, /^data:image\/png;base64,/);
    assert.equal(paid().at(-1).url, '/v1/images/edits');
    const bad = await ask({ ...wish, prompt: 'FORBIDDEN' });
    await call('POST', `/${bad.id}/pay`, { price: bad.price });
    assert.match((await until('failed')).error, /safety rules/);
    assert.ok(Math.abs((await all()).spent - before - 0.04847) < 1e-9);
    const none = await ask({ prompt: 'NOTHING' });
    await call('POST', `/${none.id}/pay`, { price: none.price });
    assert.match((await until('failed')).error, /I would rather not.*may have been charged/);
    assert.ok((await all()).spent > before + 0.08, 'what may have been charged is counted');
  });

  it('keeps the pictures that came when others of the same request did not', async () => {
    const two = await ask({ prompt: 'SOME boats', count: 2 });
    await call('POST', `/${two.id}/pay`, { price: two.price });
    const m = await until('done');
    assert.equal(m.files.length, 1);
    assert.match(m.error, /1 of 2 came/);
    assert.ok(Math.abs(m.cost - two.price) < 1e-9, 'the one that said no may have been charged');
  });

  it('fetches a large video from the maker alone, plays it in parts, and has the copy deleted', async () => {
    const m = await ask({ prompt: 'Rain', model: 'gemini-omni-1.2-flash', grade: '1080p', count: 3 });
    assert.ok(Math.abs(m.price - 0.312) < 1e-9);
    await call('POST', `/${m.id}/pay`, { price: m.price });
    const { files } = await until('done');
    assert.deepEqual(paid().at(-1).body.response_format, { type: 'video', aspect_ratio: '16:9', resolution: '1080p', duration: '3s', delivery: 'uri' });
    assert.ok(seen.some((r) => r.method === 'DELETE' && r.url === '/v1beta/interactions/v1_abc'));
    const r = await c.api(`/api/ai-panel/media/${m.id}/${files[0]}`, { headers: { range: 'bytes=0-11' } });
    assert.deepEqual([r.status, r.headers.get('content-range'), r.headers.get('content-type')], [206, `bytes 0-11/${mp4.length}`, 'video/mp4']);
    assert.equal((await c.api(`/api/ai-panel/media/${m.id}/..%2F..%2Fconduit-ai.db`)).status, 404);
  });

  it('only writes the request for an assistant: it waits for the user', async () => {
    const n = paid().length;
    const r = (await c.mcp('media_prepare', { prompt: 'A lighthouse', shape: '16:9' })).json;
    assert.match(r.status, /waiting for the user/);
    await page.getByRole('article', { name: 'A lighthouse' }).getByRole('button', { name: 'Make it, about $0.034' }).waitFor();
    assert.equal((await c.mcp('media_prepare', { id: r.id })).json.state, 'waiting');
    assert.equal(paid().length, n);
  });

  it('stops at the limit, and keeps the count when one is deleted', async () => {
    const { spent, made } = await all();
    await page.getByLabel('Limit a month, in dollars').fill('0');
    await page.getByLabel('Limit a month, in dollars').press('Enter');
    await page.getByText(/of at most \$/).waitFor();
    for (let i = 0; i < 50 && (await all()).limit !== 0; i++) await page.waitForTimeout(50);
    assert.match((await call('POST', `/${made[0].id}/pay`, { price: made[0].price })).error, /limit is \$0\.00/);
    assert.equal((await call('DELETE', `/${made[1].id}`)).ok, true);
    assert.equal((await all()).spent, spent);
    await c.api('/api/ai-panel/rules', { method: 'PATCH', body: { 'media.monthLimit': 10 } });
  });

  it('says so when Conduit was closed while one was made, and does not send it again', async () => {
    const m = await ask({ prompt: 'SLOW' });
    await call('POST', `/${m.id}/pay`, { price: m.price });
    await until('making');
    for (let i = 0; i < 50 && !paid().at(-1).body.input?.[0].text.includes('SLOW'); i++) await new Promise((r) => setTimeout(r, 50));
    const n = paid().length;
    await c.restart();
    assert.match((await until('failed')).error, /closed while it was made. It may have been charged/);
    assert.equal(paid().length, n);
  });
});
