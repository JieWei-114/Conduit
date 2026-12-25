// The Logs panel: a file followed as it grows, a registered command's output, filters, levels,
// one timeline from several sources, and the assistant reading a source the user lets it read.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { appendFileSync, renameSync, rmSync, unlinkSync, writeFileSync } from 'node:fs';
import { execSync } from 'node:child_process';
import { join } from 'node:path';
import { launchBrowser, shot, startConduit, tempDir } from './lib/conduit.mjs';

const dir = tempDir('conduit-e2e-logs');
const app = join(dir, 'app.log');
const api = join(dir, 'api.log');

let c;
let browser;
let page;
before(async () => {
  writeFileSync(app, ['old 1', 'old 2', '2026-12-07T10:00:03Z INFO app started'].join('\n') + '\n');
  writeFileSync(api, '');
  c = await startConduit();
  browser = await launchBrowser();
  await c.seed({
    'conduit.logs.sources.v1': [
      { name: 'app', kind: 'file', path: app, back: '200', command: '', params: {}, aiRead: true },
      // its times name no zone and are UTC, as a pod's are
      { name: 'api', kind: 'file', path: api, back: '200', command: '', params: {}, zone: '0' },
      { name: 'ticker', kind: 'command', path: '', back: '200', command: 'tick', params: { n: '3' }, aiRead: true },
      // an SLS source whose project reads as an option: turned down before aliyun ever runs
      { name: 'sls-bad', kind: 'sls', slsProfile: 'p1', slsProject: '--endpoint=evil.example', slsLogstore: 'y', slsQuery: '', aiRead: true },
    ],
    'conduit.commands.v1': [{ name: 'tick', command: 'for i in $(seq 1 {{n}}); do echo "tick $i"; done; sleep 30', cwd: '', mode: 'stream', description: '', timeoutSecs: '60', changes: false }],
    'conduit.envs.v1': { active: 'dev', envs: [{ name: 'dev', vars: [{ name: 'tok', value: 'LOG-SECRET-42', secret: true }] }] },
  });
  page = await c.page(browser, { tab: 'Logs' });
});
after(async () => {
  await browser?.close();
  await c?.stop();
  rmSync(dir, { recursive: true, force: true });
});

const panel = () => page.getByRole('tabpanel', { name: 'Logs' });
/** Wait until `count()` gives `n`: a filter applies once typing pauses. */
async function settles(count, n, what) {
  const end = Date.now() + 3000;
  let got = await count();
  while (got !== n && Date.now() < end) {
    await new Promise((r) => setTimeout(r, 50));
    got = await count();
  }
  assert.equal(got, n, what);
}
const lines = () => panel().getByRole('log', { name: 'Log lines' });
const openSaved = async (name) => {
  await panel().getByLabel('Saved sources').selectOption(name);
  await panel().getByRole('button', { name: 'Open', exact: true }).click();
};

describe('Logs', () => {
  it('follows a file: its last lines first, then each new one, and says when it is cut short or replaced', async () => {
    await openSaved('app');
    await lines().getByText('app started').waitFor({ timeout: 5000 });
    appendFileSync(app, '{"time":"2026-12-07T10:00:05Z","level":"error","msg":"payment failed","order":12345678901234567890}\n');
    await lines().getByText('payment failed').waitFor({ timeout: 5000 });
    // a JSON line: its level shown, its fields on click, every digit kept
    await lines().getByText('payment failed').click();
    await panel().getByText('12345678901234567890').waitFor();
    assert.equal(await lines().locator('.log-lv-error').count(), 1);
    writeFileSync(app, '');
    appendFileSync(app, 'after truncate\n');
    await panel().getByText(/cut short/).waitFor({ timeout: 5000 });
    await lines().getByText('after truncate').waitFor({ timeout: 5000 });
    writeFileSync(join(dir, 'next.log'), 'rotated in\n');
    renameSync(join(dir, 'next.log'), app);
    await panel().getByText(/replaced \(rotated\)/).waitFor({ timeout: 5000 });
    await lines().getByText('rotated in').waitFor({ timeout: 5000 });
    // each notice is a row of its own, where it happened: a later one never replaces an earlier one
    assert.equal(await lines().locator('.log-sys').count(), 2);
    assert.ok(await lines().getByText(/cut short/).isVisible(), 'the earlier notice was replaced');
  });

  it('filters by text, by pattern and by level', async () => {
    appendFileSync(app, 'WARN disk 91%\nDEBUG cache hit\nINFO health ok\n');
    await lines().getByText('health ok').waitFor({ timeout: 5000 });
    await panel().getByLabel('Hide lines with').fill('health');
    await settles(() => lines().getByText('health ok').count(), 0, 'a hidden line still shows');
    await panel().getByLabel('Hide lines with').fill('');
    await panel().getByLabel('Show lines with').fill('^warn|^debug');
    await panel().getByLabel('Regex').check();
    await settles(() => lines().locator('.log-row').count(), 2, 'the pattern');
    await panel().getByRole('group', { name: 'Levels shown' }).getByRole('button', { name: /^debug/ }).click();
    await settles(() => lines().locator('.log-row').count(), 1, 'a hidden level');
    await panel().getByRole('group', { name: 'Levels shown' }).getByRole('button', { name: /^debug/ }).click();
    await panel().getByLabel('Show lines with').fill('(');
    await panel().getByText(/pattern does not read/).waitFor();
    await panel().getByLabel('Show lines with').fill('');
    await panel().getByLabel('Regex').uncheck();
  });

  it('shows a registered command’s output, and stops it', async () => {
    await openSaved('ticker');
    await lines().getByText('tick 3').waitFor({ timeout: 10000 });
    await panel().getByRole('button', { name: 'Stop', exact: true }).click();
    await panel().getByText('Stopped', { exact: true }).waitFor();
  });

  it('opens no stream for a source closed before its command’s start was answered', async () => {
    let open;
    const held = new Promise((r) => (open = r));
    const opened = [];
    const own = await c.page(browser, {
      tab: 'Logs',
      watch: (p) => p.on('websocket', (ws) => ws.on('framesent', (f) => String(f.payload).includes('/api/commands/stream') && opened.push(f.payload))),
    });
    const logs = own.getByRole('tabpanel', { name: 'Logs' });
    await own.route('**/api/commands/start', async (route) => (await held, route.continue()));
    await logs.getByLabel('Saved sources').selectOption('ticker');
    await logs.getByRole('button', { name: 'Open', exact: true }).click();
    await logs.getByRole('button', { name: /^Close ticker/ }).click();
    const answered = own.waitForResponse('**/api/commands/start');
    open();
    await answered;
    await own.waitForTimeout(500);
    assert.deepEqual(opened, [], 'its stream runs with no tab to show or stop it');
    await own.context().close();
  });

  it('puts several sources on one timeline, by the time each line says', async () => {
    await openSaved('api');
    appendFileSync(api, '2026-12-07T10:00:04Z INFO api got order\n');
    await lines().getByText('api got order').waitFor({ timeout: 5000 });
    await panel().getByRole('tab', { name: 'Merged' }).click();
    // the app's 10:00:03 line sorts before the api's 10:00:04 one, whatever arrived first
    appendFileSync(app, '2026-12-07T10:00:03.500Z INFO app sent order\n');
    await lines().getByText('app sent order').waitFor({ timeout: 5000 });
    const texts = await lines().locator('.log-msg').allTextContents();
    assert.ok(texts.findIndex((t) => t.includes('app sent order')) < texts.findIndex((t) => t.includes('api got order')), texts.join(' | '));
    // a line that says no time (a stack trace's next lines) stays right after its first line
    appendFileSync(api, '2026-12-07T10:00:04.200Z ERROR api failed\n    at handler (api.js:10)\n');
    await lines().getByText('at handler').waitFor({ timeout: 5000 });
    // a time without a zone, read in the source's zone (UTC): between 10:00:03.5Z and 10:00:04.2Z
    appendFileSync(api, '2026-12-07 10:00:04 INFO api zoned in utc\n');
    await lines().getByText('api zoned in utc').waitFor({ timeout: 5000 });
    const after = await lines().locator('.log-msg').allTextContents();
    const at = (s) => after.findIndex((t) => t.includes(s));
    assert.ok(at('app sent order') < at('api zoned in utc') && at('api zoned in utc') < at('api failed'), after.join(' | '));
    assert.equal(after.findIndex((t) => t.includes('at handler')), after.findIndex((t) => t.includes('api failed')) + 1, after.join(' | '));
    assert.ok((await lines().locator('.log-time', { hasText: '≈' }).count()) > 0);
    assert.ok((await lines().locator('.log-src').count()) > 0, 'merged lines name their source');
    await shot(page, 'conduit-e2e-logs-merged');
  });

  it('shows hostile lines as text', async () => {
    await panel().getByRole('tab', { name: /^app/ }).click();
    appendFileSync(app, '<img src=x onerror="document.title=\'PWNED\'">\n{"msg":"<svg onload=alert(1)>","__proto__":{"polluted":1}}\n');
    await lines().getByText('<img src=x', { exact: false }).waitFor({ timeout: 5000 });
    await lines().getByText('<svg onload', { exact: false }).click();
    assert.notEqual(await page.title(), 'PWNED');
    assert.equal(await page.locator('img[src="x"], svg[onload]').count(), 0);
    assert.equal(await page.evaluate(() => ({}).polluted), undefined);
    assert.deepEqual(page.errors, []);
  });

  it('keeps answering when followed files are swapped for FIFOs', async () => {
    // more streams than the server has threads: one that blocked on a FIFO would hold its thread
    const n = 32;
    const files = Array.from({ length: n }, (_, i) => join(dir, `swap-${i}.log`));
    const readers = [];
    for (const f of files) {
      writeFileSync(f, 'plain first\n');
      const r = await fetch(`${c.base}/api/logs/file?path=${encodeURIComponent(f)}`, { headers: { cookie: `conduit_session=${c.session}` } });
      const reader = r.body.getReader();
      await reader.read();
      readers.push(reader);
    }
    for (const f of files) {
      unlinkSync(f);
      execSync(`mkfifo '${f}'`);
    }
    await new Promise((res) => setTimeout(res, 1500));
    const answered = await Promise.race([c.api('/api/ai-panel/tasks').then((r) => r.status), new Promise((res) => setTimeout(() => res('stalled'), 4000))]);
    assert.equal(answered, 200, 'the server stopped answering');
    await Promise.all(readers.map((r) => r.cancel().catch(() => {})));
  });

  it('lets the assistant read and wait on a source the user marked, with secrets masked, and nothing else', async () => {
    appendFileSync(app, 'login ok token=LOG-SECRET-42 auth=Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl password=hunter2pw\n');
    const r = await c.mcp('logs_read', { source: 'app', lines: 5 });
    assert.equal(r.error, false, r.text);
    assert.ok(r.text.includes('login ok') && !r.text.includes('LOG-SECRET-42'), r.text);
    // secrets Conduit never saved, shaped like credentials
    assert.ok(!r.text.includes('eyJhbGci') && !r.text.includes('hunter2pw'), r.text);
    const refused = await c.mcp('logs_read', { source: 'api' });
    assert.ok(refused.error && /has not let/.test(refused.text), refused.text);
    // a command source while it runs here: the ticker was stopped, so it says so
    const kept = await c.mcp('logs_read', { source: 'ticker', contains: 'tick' });
    assert.ok(kept.text.includes('tick 3'), kept.text);
    const sls = await c.mcp('logs_read', { source: 'sls-bad' });
    assert.ok(sls.error && /project .* is not a name/.test(sls.text), sls.text);
    const waiting = c.mcp('watch', { source: 'log', connection: 'app', contains: 'shipped', timeout_seconds: 10 });
    await new Promise((r) => setTimeout(r, 600));
    appendFileSync(app, 'order 7 shipped\n');
    const got = await waiting;
    assert.equal(got.json?.found, true, got.text);
    assert.match(got.text, /order 7 shipped/);
    const listed = (await c.mcp('connections')).json.logs;
    assert.deepEqual(listed.map((l) => [l.name, l.aiCanRead]), [['app', true], ['api', false], ['ticker', true], ['sls-bad', true]]);
    assert.ok(!JSON.stringify(listed).includes(dir), 'connections named a file path');
  });

  it('starts a stopped source again without showing its last lines twice', async () => {
    const restart = join(dir, 'restart.log');
    writeFileSync(restart, 'r1\nr2\nr3\n');
    await panel().getByLabel('Saved sources').selectOption('');
    await panel().getByRole('button', { name: 'File', exact: true }).click();
    await panel().getByLabel('File', { exact: true }).fill(restart);
    await panel().getByRole('button', { name: 'Open', exact: true }).click();
    await lines().getByText('r3').waitFor({ timeout: 5000 });
    await panel().getByRole('button', { name: 'Stop', exact: true }).click();
    await panel().getByRole('button', { name: 'Restart', exact: true }).click();
    await panel().getByText('Following…').waitFor();
    await page.waitForTimeout(800);
    assert.equal(await lines().getByText('r3', { exact: true }).count(), 1, 'its last lines came twice');
    await panel().getByRole('button', { name: 'Stop', exact: true }).click();
  });

  it('takes a custom SLS window and a pod source’s since only when they read', async () => {
    await panel().getByLabel('Saved sources').selectOption('');
    await panel().getByRole('button', { name: 'SLS', exact: true }).click();
    await panel().getByLabel('Profile').fill('p1');
    await panel().getByLabel('Project').fill('proj');
    await panel().getByLabel('Logstore').fill('store');
    await panel().getByLabel('Looks back over').selectOption('custom');
    const openBtn = panel().getByRole('button', { name: 'Open', exact: true });
    assert.ok(await openBtn.isDisabled(), 'a custom window with no start');
    await panel().getByLabel('From', { exact: true }).fill('2026-12-09T03:25');
    await panel().getByLabel('To', { exact: true }).fill('2026-12-09T03:10');
    await panel().getByText('The window must start before it ends.').first().waitFor();
    assert.ok(await openBtn.isDisabled());
    await panel().getByLabel('To', { exact: true }).fill('2026-12-09T03:40');
    assert.ok(await openBtn.isEnabled(), 'a good window');
    await panel().getByRole('button', { name: 'Pod', exact: true }).click();
    await panel().getByLabel('Since').fill('yesterday');
    await panel().getByText(/Since reads as a number and a unit/).first().waitFor();
    await panel().getByLabel('Since').fill('15m');
    assert.ok(await panel().getByLabel('Start with').isDisabled(), 'Start with applies with no since');
    await panel().getByLabel('Since').fill('');
    await panel().getByRole('button', { name: 'File', exact: true }).click();
  });

  it('offers every zone places keep, the half and three-quarter hours too', async () => {
    const zones = await panel().getByLabel('Times without a zone are in').locator('option').allTextContents();
    for (const z of ['UTC+05:30', 'UTC+05:45', 'UTC+09:30', 'UTC−03:30', 'UTC+14:00']) assert.ok(zones.includes(z), `${z} missing from ${zones.join(', ')}`);
  });

  it('brings an opened line into view, and closes it on another source’s tab', async () => {
    await panel().getByRole('tab', { name: /^app/ }).click();
    await lines().getByText('rotated in').click();
    const detail = panel().locator('.log-detail');
    await detail.waitFor();
    // its detail sits under the list: it is scrolled to, not left below the fold
    await page.waitForTimeout(300);
    assert.ok(await detail.evaluate((el) => el.getBoundingClientRect().top < window.innerHeight), 'the line opened is out of view');
    await panel().getByRole('tab', { name: /^api/ }).click();
    await detail.waitFor({ state: 'detached' });
  });

  it('reopens the tabs after a reload, says what was not kept, and runs no command by itself', async () => {
    const before = await panel().getByRole('tab').allTextContents();
    await page.reload();
    await page.getByRole('tab', { name: 'Logs', exact: true }).click();
    await panel().getByRole('note').getByText(/Reopened .* open before the reload\. Not kept: the lines shown before it/).waitFor({ timeout: 10000 });
    const names = (await panel().getByRole('tab').allTextContents()).map((t) => t.replace(' (stopped)', ''));
    for (const t of before) assert.ok(names.includes(t.replace(' (stopped)', '')), `${t} was not reopened (${names.join(', ')})`);
    // a file starts again from its last lines; the command's tab waits for Restart
    await panel().getByRole('tab', { name: /^app/ }).click();
    await lines().getByText('rotated in').waitFor({ timeout: 5000 });
    await panel().getByRole('tab', { name: /^ticker/ }).click();
    await panel().getByRole('tab', { name: 'ticker (stopped)' }).waitFor();
    assert.equal(await lines().getByText('tick 1').count(), 0, 'the command ran again by itself');
    await panel().getByRole('button', { name: 'Dismiss' }).click();
    await panel().getByRole('note').filter({ hasText: 'Reopened' }).waitFor({ state: 'detached' });
  });
});
