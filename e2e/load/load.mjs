// Load tests: Conduit under the volume a busy service produces, measured rather than asserted
// against a guess. Each scenario reports, per 10 s: how long the window's main thread was busy
// (a timer firing late), the longest gap between two frames, the page's JS heap, and the server's
// memory. Run: `pnpm load` (after `pnpm e2e:build`); one scenario: `pnpm load logs`.
import { appendFileSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { execSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { launchBrowser, startConduit } from '../lib/conduit.mjs';

const only = process.argv[2];
const MB = (b) => Math.round(b / 1048576);
const rss = (pid) => Number(execSync(`ps -o rss= -p ${pid}`).toString().trim()) * 1024;
/** The memory of a process and everything it started: the browser with its renderers, whose
 *  typed arrays the JS heap figure leaves out. */
const browserRss = () => {
  const procs = execSync('ps -A -o pid=,ppid=,rss=,comm=')
    .toString()
    .trim()
    .split('\n')
    .map((l) => {
      const [pid, ppid, kb, ...cmd] = l.trim().split(/\s+/);
      return { pid: +pid, ppid: +ppid, bytes: +kb * 1024, cmd: cmd.join(' ') };
    });
  const ids = new Set([process.pid]);
  for (let grew = true; grew; ) {
    grew = false;
    for (const p of procs) if (ids.has(p.ppid) && !ids.has(p.pid)) ids.add(p.pid), (grew = true);
  }
  return procs.filter((p) => ids.has(p.pid) && /chrom|headless/i.test(p.cmd)).reduce((n, p) => n + p.bytes, 0);
};

/** Watch the page: how late a timer set every 50 ms fires (headless Chromium reports no long
 *  tasks, so lateness is how a blocked main thread shows), the longest gap between two frames,
 *  and the JS heap (from the DevTools protocol: `performance.memory` is coarse). Read back and
 *  reset by each call. */
async function probe(page) {
  const cdp = await page.context().newCDPSession(page);
  await cdp.send('Performance.enable');
  await page.evaluate(() => {
    const w = window;
    w.__load = { late: 0, worst: 0, gap: 0 };
    let due = performance.now() + 50;
    const timer = () => {
      const late = Math.max(0, performance.now() - due);
      if (late > 50) w.__load.late += late;
      w.__load.worst = Math.max(w.__load.worst, late);
      due = performance.now() + 50;
      setTimeout(timer, 50);
    };
    setTimeout(timer, 50);
    let last = performance.now();
    const frame = (t) => {
      w.__load.gap = Math.max(w.__load.gap, t - last);
      last = t;
      requestAnimationFrame(frame);
    };
    requestAnimationFrame(frame);
  });
  return async () => {
    const r = await page.evaluate(() => {
      const r = { ...window.__load };
      window.__load = { late: 0, worst: 0, gap: 0 };
      return r;
    });
    const heap = (await cdp.send('Performance.getMetrics')).metrics.find((m) => m.name === 'JSHeapUsedSize').value;
    return { ...r, heap };
  };
}

async function run(name, seconds, setup) {
  if (only && only !== name) return;
  const c = await startConduit();
  const browser = await launchBrowser();
  const rows = [];
  try {
    const { page, tick, after } = await setup(c, browser);
    const take = await probe(page);
    const t0 = Date.now();
    while (Date.now() - t0 < seconds * 1000) {
      const end = Date.now() + 10_000;
      let ticks = 0;
      while (Date.now() < end) {
        await tick?.();
        ticks++;
      }
      const asked = Date.now();
      const m = await take();
      rows.push({
        s: Math.round((Date.now() - t0) / 1000),
        ticks,
        'page answered in ms': Date.now() - asked,
        'blocked ms/10s': Math.round(m.late),
        'worst block ms': Math.round(m.worst),
        'longest frame gap ms': Math.round(m.gap),
        'JS heap MB': MB(m.heap),
        'browser RSS MB': MB(browserRss()),
        'server RSS MB': MB(rss(c.pid)),
      });
      console.log(name, JSON.stringify(rows[rows.length - 1]));
    }
    const extra = await after?.(page);
    console.log(`\n## ${name}\n`);
    console.table(rows);
    if (extra) console.log(extra);
    if (page.errors?.length) console.log('page errors:', page.errors);
  } finally {
    await browser.close();
    await c.stop();
  }
}

// ---------- Logs: two files written at 10 000 and 5 000 lines a second, merged ----------
await run('logs', 90, async (c, browser) => {
  const dir = mkdtempSync(join(tmpdir(), 'conduit-load-'));
  const a = join(dir, 'a.log');
  const b = join(dir, 'b.log');
  writeFileSync(a, '');
  writeFileSync(b, '');
  await c.seed({
    'conduit.logs.sources.v1': [
      { name: 'a', kind: 'file', path: a, back: '200', command: '', params: {} },
      { name: 'b', kind: 'file', path: b, back: '200', command: '', params: {} },
    ],
  });
  const page = await c.page(browser, { tab: 'Logs' });
  const panel = page.getByRole('tabpanel', { name: 'Logs' });
  for (const n of ['a', 'b']) {
    await panel.getByLabel('Saved sources').selectOption(n);
    await panel.getByRole('button', { name: 'Open', exact: true }).click();
  }
  // the merged timeline: both sources in time order, the heavier view
  await panel.getByRole('tab', { name: 'Merged' }).click();
  let i = 0;
  const levels = ['INFO', 'WARN', 'ERROR', 'DEBUG'];
  const write = (file, n) => {
    const now = new Date().toISOString();
    let s = '';
    for (let k = 0; k < n; k++, i++)
      s +=
        i % 3
          ? `${now} ${levels[i % 4]} request ${i} served in ${i % 97} ms path=/api/v1/orders/${i}\n`
          : JSON.stringify({ time: now, level: levels[i % 4].toLowerCase(), msg: `job ${i} done`, id: i }) + '\n';
    appendFileSync(file, s);
  };
  return {
    page,
    // every 100 ms: 1000 lines to a, 500 to b
    tick: async () => {
      write(a, 1000);
      write(b, 500);
      await new Promise((r) => setTimeout(r, 100));
    },
    after: async (p) => {
      // how long a filter takes to apply on what is kept, while lines keep coming
      const t = Date.now();
      await panel.getByLabel(/Show lines with/i).first().fill('request 12');
      await p.waitForTimeout(50);
      await panel.getByRole('log', { name: 'Log lines' }).first().waitFor();
      const filtered = Date.now() - t;
      rmSync(dir, { recursive: true, force: true });
      return `lines written: ${i}; filter applied in ~${filtered} ms`;
    },
  };
});

// ---------- Metrics: an endpoint with 20 000 series scraped every second ----------
await run('metrics', Number(process.argv[3]) || 180, async (c, browser) => {
  let n = 0;
  const server = createServer((req, res) => {
    n++;
    const out = ['# TYPE http_requests_total counter'];
    for (let s = 0; s < 4000; s++) out.push(`http_requests_total{pod="p${s % 200}",path="/api/${s}"} ${n * (s + 1)}`);
    out.push('# TYPE latency_seconds histogram');
    for (let s = 0; s < 1000; s++) {
      for (const le of ['0.05', '0.1', '0.5', '1', '+Inf']) out.push(`latency_seconds_bucket{route="r${s}",le="${le}"} ${n * 10}`);
      out.push(`latency_seconds_sum{route="r${s}"} ${n}`, `latency_seconds_count{route="r${s}"} ${n * 10}`);
    }
    out.push('# TYPE queue_depth gauge');
    for (let s = 0; s < 9000; s++) out.push(`queue_depth{q="q${s}"} ${(n * s) % 97}`);
    res.end(out.join('\n') + '\n');
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  await c.seed({
    'conduit.metrics.sources.v1': [{ name: 'big', kind: 'endpoint', url: `http://127.0.0.1:${server.address().port}/metrics`, token: '', command: '', params: {}, every: '1' }],
  });
  const page = await c.page(browser, { tab: 'Metrics' });
  const panel = page.getByRole('tabpanel', { name: 'Metrics' });
  await panel.getByLabel('Saved sources').selectOption('big');
  await panel.getByRole('button', { name: 'Start' }).click();
  const list = panel.getByRole('list', { name: 'Metrics' });
  await list.getByText('queue_depth').waitFor({ timeout: 30_000 });
  await list.getByRole('button', { name: /http_requests_total/ }).click();
  await list.getByRole('button', { name: 'Chart', exact: true }).first().click();
  await list.getByRole('button', { name: /latency_seconds/ }).click();
  await list.getByRole('button', { name: 'Chart p50 / p95 / p99' }).first().click();
  return {
    page,
    tick: () => new Promise((r) => setTimeout(r, 200)),
    after: async () => {
      const shown = await panel.getByText(/^Last scrape/).first().textContent().catch(() => '?');
      await page.screenshot({ path: join(tmpdir(), 'conduit-load-metrics.png') });
      await page.getByRole('button', { name: 'Dark', exact: true }).click();
      await page.setViewportSize({ width: 390, height: 844 });
      await panel.locator('.chart-card').first().scrollIntoViewIfNeeded();
      await page.screenshot({ path: join(tmpdir(), 'conduit-load-metrics-phone-dark.png'), fullPage: false });
      await page.getByRole('button', { name: 'Auto', exact: true }).click();
      server.close();
      return `scrapes served: ${n}; the panel said: ${shown}`;
    },
  };
});
