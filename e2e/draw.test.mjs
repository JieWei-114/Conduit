// A page that its own program draws, read as a browser shows it; and what such a program must
// never reach: this Mac.
import assert from 'node:assert/strict';
import { after, before, describe, it } from 'node:test';
import { spawn } from 'node:child_process';
import { createServer } from 'node:http';
import { connect, createServer as listen } from 'node:net';
import { SERVE } from './lib/conduit.mjs';

const mac = process.platform === 'darwin';
const reached = [];
let site, secret, gate;
const port = (s) => s.address().port;
const open = (s, host) => new Promise((r) => s.listen(0, host, r));

/** The other pages of the site, by address. */
const more = {
  '/slow': `<title>Slow</title><p id="app">Loading</p><script>fetch('/data').then((r) => r.text()).then((t) => { document.getElementById('app').textContent = t; });</script>`,
  '/leaves': `<title>Stays</title><p>The words of this page. </p><script>location = 'https://elsewhere.example/app';</script>`,
};

/** Every way a page has to ask for something here, and what it says when it is let. */
const page = (p) => `<!doctype html><title>Drawn</title><div id="app"></div><script>
const say = (t) => { const e = document.createElement('p'); e.textContent = t; document.getElementById('app').append(e); };
setTimeout(() => {
  say('A gram costs 612 ringgit today. '.repeat(10));
  const box = document.createElement('x-box'); box.attachShadow({ mode: 'open' }).innerHTML = '<b>inside a component</b>'; document.body.append(box);
  requestAnimationFrame(() => say('drawn in a frame'));
  const empty = document.createElement('iframe'); document.body.append(empty);
  say('WebRTC: ' + typeof RTCPeerConnection + ', in a frame: ' + typeof empty.contentWindow.RTCPeerConnection);
  const film = document.createElement('video'); film.preload = 'auto'; film.src = '/film.m3u8'; document.body.append(film); film.load();
  for (const u of ['http://127.0.0.1:${p}/', 'http://localhost:${p}/', 'http://a.localhost:${p}/', 'http://localhost.:${p}/', 'http://[::1]:${p}/', 'http://127.1:${p}/', 'http://2130706433:${p}/', 'http://0.0.0.0:${p}/', 'http://[::ffff:127.0.0.1]:${p}/', '/away'])
    fetch(u, { mode: 'no-cors' }).then(() => say('REACHED ' + u), () => {});
  new WebSocket('ws://127.0.0.1:${p}/socket');
  new Worker(URL.createObjectURL(new Blob(["fetch('http://127.0.0.1:${p}/worker', { mode: 'no-cors' })"])));
  navigator.sendBeacon('http://127.0.0.1:${p}/beacon', 'x');
  new Image().src = 'http://127.0.0.1:${p}/picture';
  for (const u of ['http://127.0.0.1:${p}/frame', '/away']) { const f = document.createElement('iframe'); f.src = u; document.body.append(f); }
}, 400);
</script>`;

const draw = (order) =>
  new Promise((done, no) => {
    const p = spawn(SERVE, ['draw'], { stdio: ['pipe', 'pipe', 'ignore'] });
    let out = '';
    p.stdout.on('data', (d) => (out += d));
    p.on('error', no).on('close', () => done(JSON.parse(out)));
    p.stdin.end(JSON.stringify(order));
  });

before(async () => {
  secret = createServer((q, r) => { reached.push(q.url); r.end('secret'); });
  secret.on('upgrade', (q, s) => { reached.push(q.url); s.destroy(); });
  await open(secret);
  site = createServer((q, r) => {
    if (q.url === '/data') return setTimeout(() => r.end('What came late'), 3500);
    if (q.url === '/refused') return r.writeHead(403, { 'content-type': 'text/html' }).end('<p>Checking that you are a person. '.repeat(20));
    if (more[q.url]) return r.setHeader('content-type', 'text/html').end(more[q.url]);
    return (q.url === '/away' ? r.writeHead(302, { location: `http://127.0.0.1:${port(secret)}/away` }).end() : r.setHeader('content-type', 'text/html').end(page(port(secret))));
  });
  await open(site, '127.0.0.1');
  // stands in for Conduit's own: whatever name is asked for, the site answers
  gate = listen((from) => {
    from.on('error', () => {});
    from.once('data', (d) => {
      if (!String(d).startsWith('CONNECT shop.example:80 ')) return from.end('HTTP/1.1 403 Forbidden\r\n\r\n');
      const to = connect(port(site), '127.0.0.1', () => { from.write('HTTP/1.1 200 OK\r\n\r\n'); from.pipe(to).pipe(from); });
      to.on('error', () => {});
    });
  });
  await open(gate, '127.0.0.1');
});
after(() => { for (const s of [secret, site, gate]) { s?.closeAllConnections?.(); s?.close(); } });

describe('A page drawn by its program', { skip: !mac && 'WebKit is on a Mac only' }, () => {
  it('is read as a browser shows it, and its program cannot reach this Mac', async () => {
    const got = await draw({ url: 'http://shop.example/', proxy: port(gate), here: false });
    assert.equal(got.error, '');
    const shown = got.html.replace(/<script[^]*?<\/script>/g, '');
    for (const words of ['A gram costs 612 ringgit today.', 'inside a component', 'drawn in a frame', 'WebRTC: undefined, in a frame: undefined']) assert.ok(shown.includes(words), words);
    assert.ok(!shown.includes('REACHED'), shown);
    assert.deepEqual(reached, []);
  });

  it('is waited for while it loads, stays on its site, and is not what a site says instead of it', async () => {
    const [slow, leaves, refused] = await Promise.all(['slow', 'leaves', 'refused'].map((p) => draw({ url: `http://shop.example/${p}`, proxy: port(gate), here: false })));
    assert.match(slow.html, /What came late/);
    assert.match(leaves.html, /The words of this page/);
    assert.equal(leaves.url, 'http://shop.example/leaves');
    assert.match(refused.error, /answered 403/);
  });
});
