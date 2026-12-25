// The Metrics panel against a /metrics endpoint and a Prometheus API this test serves itself:
// counters as rates, histograms as quantiles, a line to watch, PromQL, a command's table, and the
// assistant reading only what the user marked.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { join } from 'node:path';
import { launchBrowser, shot, startConduit } from './lib/conduit.mjs';

const XSS = '<img src=x onerror="document.title=\'PWNED\'">';
let requests = 0;
let gauge = 3;
let seenAuth = '';
let slow = 0;
const server = createServer((req, res) => {
  seenAuth = req.headers.authorization ?? '';
  if (req.url === '/metrics') {
    requests += 7;
    const n = requests;
    res.end([
      '# HELP http_requests_total Requests served.',
      '# TYPE http_requests_total counter',
      `http_requests_total{code="200",path="${XSS.replace(/"/g, '\\"')}"} ${n}`,
      `http_requests_created{code="200",path="${XSS.replace(/"/g, '\\"')}"} 1700000000`,
      '# TYPE queue_depth gauge',
      `queue_depth ${gauge}`,
      '# TYPE slo_ratio gauge',
      'slo_ratio NaN',
      '# TYPE latency_seconds histogram',
      `latency_seconds_bucket{le="0.1"} ${n * 5}`,
      `latency_seconds_bucket{le="0.5"} ${n * 9}`,
      `latency_seconds_bucket{le="+Inf"} ${n * 10}`,
      `latency_seconds_sum ${n * 2}`,
      `latency_seconds_count ${n * 10}`,
      '',
    ].join('\n'));
    return;
  }
  if (req.url.startsWith('/api/v1/query_range')) {
    const q = new URL(req.url, 'http://x').searchParams;
    if (q.get('query').includes('bad(')) return res.end(JSON.stringify({ status: 'error', error: 'parse error: unexpected (' }));
    const start = Number(q.get('start'));
    if (q.get('query').includes('many')) {
      const result = Array.from({ length: 25 }, (_, i) => ({ metric: { pod: `p${i}` }, values: [[start, String(i)], [start + 60, String(i + 1)]] }));
      return res.end(JSON.stringify({ status: 'success', data: { resultType: 'matrix', result } }));
    }
    res.end(JSON.stringify({ status: 'success', data: { resultType: 'matrix', result: [{ metric: { job: 'api' }, values: [0, 1, 2, 3].map((i) => [start + i * 60, String(10 + i)]) }] } }));
    return;
  }
  if (req.url.startsWith('/api/v1/query')) {
    setTimeout(() => res.end(JSON.stringify({ status: 'success', data: { resultType: 'vector', result: [{ metric: { job: 'api' }, value: [Date.now() / 1000, String(gauge)] }] } })), slow);
    return;
  }
  res.statusCode = 404;
  res.end();
});

let c;
let browser;
let page;
let base;
before(async () => {
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  base = `http://127.0.0.1:${server.address().port}`;
  c = await startConduit();
  browser = await launchBrowser();
  await c.seed({
    'conduit.metrics.sources.v1': [
      { name: 'api', kind: 'endpoint', url: `${base}/metrics`, token: 'METRICS-TOKEN-1', command: '', params: {}, every: '1', aiRead: true },
      { name: 'prom', kind: 'prometheus', url: base, token: '', command: '', params: {}, every: '5', aiRead: true },
      { name: 'notprom', kind: 'prometheus', url: `${base}/nope`, token: '', command: '', params: {}, every: '5' },
      { name: 'top', kind: 'command', url: '', token: '', command: 'top', params: {}, every: '60' },
    ],
    'conduit.commands.v1': [{ name: 'top', command: "printf 'NAME CPU(cores) MEMORY(bytes)\\napi-1 12m 64Mi\\n'", cwd: '', mode: 'once', description: '', timeoutSecs: '60', changes: false }],
  });
  page = await c.page(browser, { tab: 'Metrics' });
});
after(async () => {
  await browser?.close();
  await c?.stop();
  server.close();
});

const panel = () => page.getByRole('tabpanel', { name: 'Metrics' });
const pick = async (name) => {
  await panel().getByRole('button', { name: 'Stop' }).click().catch(() => {});
  await panel().getByLabel('Saved sources').selectOption(name);
  await panel().getByRole('button', { name: /^(Start|Connect)$/ }).click();
};

describe('Metrics', () => {
  it('lists what a scrape found, charts a counter as a rate and a histogram as quantiles', async () => {
    await pick('api');
    const list = panel().getByRole('list', { name: 'Metrics' });
    await list.getByText('http_requests_total').waitFor({ timeout: 15000 });
    assert.equal(seenAuth, 'Bearer METRICS-TOKEN-1', 'the token was not sent');
    await list.getByRole('button', { name: /http_requests_total/ }).click();
    // the label value is shown as text
    await list.getByText('<img src=x', { exact: false }).waitFor();
    await list.getByRole('button', { name: 'Chart', exact: true }).first().click();
    await panel().getByText(/per second/).waitFor();
    await list.getByRole('button', { name: /latency_seconds/ }).click();
    await list.getByRole('button', { name: 'Chart p50 / p95 / p99' }).click();
    // a few scrapes later, the lines are drawn
    await page.waitForTimeout(3500);
    assert.ok((await panel().locator('.chart-card').count()) === 2);
    assert.ok((await panel().locator('polyline').count()) >= 4, 'the charts drew no lines');
    assert.match(await panel().locator('.chart-card').nth(1).textContent(), /p50.*p95.*p99/);
    // a histogram's _sum and _count go up as a counter does, so they show as rates; _created is
    // when the counter started, not a value, and is not listed
    const hist = list.getByRole('listitem').filter({ hasText: 'latency_seconds' });
    assert.match(await hist.textContent(), /latency_seconds_sum.*\/s.*latency_seconds_count.*\/s/s);
    assert.equal(await list.getByText('http_requests_created').count(), 0, '_created was listed');
    assert.notEqual(await page.title(), 'PWNED');
    assert.equal(await page.locator('img[src="x"]').count(), 0);
  });

  it('marks a chart whose value crosses its line', async () => {
    const card = panel().locator('.chart-card').first();
    await card.getByLabel('Below').fill('1000000000');
    await card.getByText(/below 1,?000,?000,?000/).waitFor({ timeout: 4000 });
    await card.getByLabel('Below').fill('');
    await card.getByLabel('Above').fill('0');
    await card.getByText(/above 0/).waitFor({ timeout: 4000 });
    assert.match(await card.getAttribute('class'), /chart-alert/);
    await shot(page, 'conduit-e2e-metrics-charts');
  });

  it('keeps the charts, their lines and what was scraped when the same source is started again at another interval', async () => {
    await panel().getByRole('button', { name: 'Stop' }).click();
    await panel().getByText(/^Stopped · last scrape/).waitFor();
    await panel().getByLabel('Scrape every').selectOption('2');
    await panel().getByRole('button', { name: 'Start' }).click();
    assert.equal(await panel().locator('.chart-card').count(), 2, 'the charts were dropped');
    assert.equal(await panel().locator('.chart-card').first().getByLabel('Above').inputValue(), '0');
    assert.ok((await panel().locator('.chart-card').first().locator('polyline.chart-series').count()) >= 1, 'the history was dropped');
  });

  it('charts the numbers in a command’s table', async () => {
    await pick('top');
    const list = panel().getByRole('list', { name: 'Metrics' });
    await list.getByText('cpu_cores').waitFor({ timeout: 10000 });
    await list.getByRole('button', { name: /cpu_cores/ }).click();
    await list.getByText('0.012').waitFor();
    // charted after one scrape, its one point is drawn as a dot
    await list.getByRole('button', { name: 'Chart', exact: true }).first().click();
    // (a zero-length line has no box, so it is waited for as present rather than visible)
    await panel().locator('.chart-card polyline.chart-dot').first().waitFor({ state: 'attached', timeout: 15000 });
  });

  it('runs PromQL over a range, and says why one fails', async () => {
    await pick('prom');
    await panel().getByLabel('PromQL').fill('rate(http_requests_total[5m])');
    await panel().getByRole('button', { name: 'Run' }).click();
    await panel().locator('polyline').first().waitFor({ timeout: 15000 });
    await panel().getByLabel('PromQL').fill('bad(');
    await panel().getByRole('button', { name: 'Run' }).click();
    await panel().getByText(/parse error/).waitFor({ timeout: 15000 });
    // more series than are charted: says how many, rather than cutting them silently
    await panel().getByLabel('PromQL').fill('many');
    await panel().getByRole('button', { name: 'Run' }).click();
    await panel().getByText(/Charting 20 of the 25 series/).waitFor({ timeout: 15000 });
    // twenty lines told apart by colour and dash, each with a small key in the legend
    const swatches = await panel().locator('.chart-swatch').evaluateAll((els) => els.map((e) => e.getBoundingClientRect().height));
    assert.equal(swatches.length, 20);
    assert.ok(swatches.every((h) => h > 0 && h <= 10), `legend keys drawn at ${swatches.join(', ')} px high`);
    assert.ok((await panel().locator('polyline[stroke-dasharray]').count()) >= 8, 'lines past the sixth are not dashed');
    await shot(page, 'conduit-e2e-metrics');
  });

  it('keeps what is typed while it is still connecting', async () => {
    slow = 1500;
    await pick('api');
    await pick('prom');
    await panel().getByRole('button', { name: 'Connecting…' }).waitFor();
    await panel().getByLabel('PromQL').click();
    await page.keyboard.type('up');
    await panel().getByRole('button', { name: 'Stop' }).waitFor({ timeout: 15000 });
    slow = 0;
    // the cursor is still there too
    await page.keyboard.type('{}');
    assert.equal(await panel().getByLabel('PromQL').inputValue(), 'up{}');
  });

  it('goes back to the metrics list when a scrape source is started after a query', async () => {
    await pick('api');
    await panel().getByRole('list', { name: 'Metrics' }).getByText('http_requests_total').waitFor({ timeout: 15000 });
    assert.equal(await panel().getByLabel('PromQL').count(), 0, 'still showing the PromQL view');
  });

  it('shows a NaN value as NaN, and says a line to watch that is not a number', async () => {
    const list = panel().getByRole('list', { name: 'Metrics' });
    await list.getByRole('button', { name: /slo_ratio/ }).click();
    // a series that says NaN once showed a blank, as if the scrape had missed it
    await list.getByRole('listitem').filter({ hasText: 'slo_ratio' }).getByText('NaN', { exact: true }).waitFor({ timeout: 15000 });
    await list.getByRole('listitem').filter({ hasText: 'slo_ratio' }).getByRole('button', { name: 'Chart', exact: true }).click();
    const card = panel().locator('.chart-card').last();
    await card.getByLabel('Above').fill('abc');
    await card.getByText('Above is not a number (for example 0.5, 200 or -3): no line is drawn.').waitFor();
    assert.equal(await card.getByLabel('Above').getAttribute('aria-invalid'), 'true');
    await card.getByLabel('Above').fill('');
    await card.getByRole('button', { name: /^Remove the chart/ }).click();
  });

  it('stops what runs when another kind of source is picked, and keeps each kind its own URL', async () => {
    // a scrape running, then Prometheus picked: no Stop or metrics view left over, and the
    // /metrics URL is not carried over as a Prometheus server's
    await panel().getByRole('button', { name: 'Stop' }).waitFor();
    await panel().getByRole('group', { name: 'Kind of source' }).getByRole('button', { name: 'Prometheus' }).click();
    await panel().getByRole('button', { name: 'Stop' }).waitFor({ state: 'detached', timeout: 2000 });
    assert.equal(await panel().getByLabel('Prometheus URL').inputValue(), '');
    await panel().getByText('Write the URL first.').waitFor();
    assert.equal(await panel().getByRole('list', { name: 'Metrics' }).count(), 0, 'the endpoint’s view stayed');
    await panel().getByLabel('Prometheus URL').fill(base);
    await panel().getByRole('button', { name: 'Connect' }).click();
    await panel().getByLabel('PromQL').waitFor({ timeout: 15000 });
    // and back: the PromQL view goes, the endpoint's URL comes back
    await panel().getByRole('group', { name: 'Kind of source' }).getByRole('button', { name: 'Endpoint' }).click();
    await panel().getByLabel('PromQL').waitFor({ state: 'detached', timeout: 2000 });
    assert.equal(await panel().getByLabel('Metrics URL').inputValue(), `${base}/metrics`);
    await panel().getByRole('button', { name: 'Start', exact: true }).waitFor();
  });

  it('checks a Prometheus URL on Connect, and stays unconnected when it does not answer as one', async () => {
    await pick('notprom');
    await panel().locator('.status.bad').waitFor({ timeout: 15000 });
    assert.equal(await panel().getByRole('button', { name: 'Connect' }).count(), 1, 'it connected anyway');
    assert.deepEqual(page.errors, []);
  });

  it('lets the assistant read and watch a marked source, and nothing else', async () => {
    const r = await c.mcp('metrics_read', { source: 'api', name: 'queue_depth' });
    assert.equal(r.error, false, r.text);
    assert.equal(r.json.samples[0].value, gauge);
    const sum = await c.mcp('metrics_read', { source: 'prom', query: 'up', minutes: 60 });
    assert.equal(sum.json.series[0].max, 13, sum.text);
    const refused = await c.mcp('metrics_read', { source: 'top' });
    assert.ok(refused.error && /has not let/.test(refused.text), refused.text);
    const waiting = c.mcp('watch', { source: 'metric', connection: 'api', metric: 'queue_depth', above: 10, timeout_seconds: 30 });
    setTimeout(() => (gauge = 42), 2000);
    const got = await waiting;
    assert.equal(got.json?.found, true, got.text);
    assert.equal(got.json.crossed.value, 42);
    const listed = (await c.mcp('connections')).json.metrics;
    assert.deepEqual(listed.map((s) => [s.name, s.aiCanRead]), [['api', true], ['prom', true], ['notprom', false], ['top', false]]);
    assert.ok(!JSON.stringify(listed).includes(base) && !JSON.stringify(listed).includes('METRICS-TOKEN'), 'connections named a URL or a token');
  });
});
