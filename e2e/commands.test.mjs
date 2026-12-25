// The Commands panel as a person uses it: write, run, save, mark for the assistant, stream, stop.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { execSync } from 'node:child_process';
import { launchBrowser, startConduit } from './lib/conduit.mjs';

let c;
let browser;
let page;
let panel;
before(async () => {
  c = await startConduit();
  browser = await launchBrowser();
  page = await c.page(browser, { tab: 'Commands' });
  panel = page.getByRole('tabpanel', { name: 'Commands' });
});
after(async () => {
  await browser?.close();
  await c?.stop();
});

const cmd = () => panel.getByRole('textbox', { name: 'Command' });
const run = () => panel.getByRole('button', { name: 'Run', exact: true });
const saveAs = async (name) => {
  await panel.getByRole('button', { name: 'Save', exact: true }).click();
  await panel.getByPlaceholder('Name to save as').fill(name);
  await panel.getByPlaceholder('Name to save as').press('Enter');
  await page.waitForTimeout(800);
};
const count = (tag) => Number(execSync(`pgrep -f "^sleep ${tag}" | wc -l`).toString().trim());

describe('Commands', () => {
  it('asks for each parameter, runs once, and shows the exit code, output and stderr apart', async () => {
    await cmd().fill('echo hello {{who}}; echo careful >&2; exit 2');
    assert.equal(await panel.locator('#cmd-p-who').count(), 1);
    assert.ok(await run().isDisabled(), 'Run waits for every value');
    await panel.locator('#cmd-p-who').fill('a b');
    await run().click();
    await panel.getByText('Exit code 2').waitFor({ timeout: 15000 });
    assert.equal(await panel.locator('pre.cmd-out', { hasText: 'hello a b' }).count(), 1);
    assert.equal(await panel.locator('pre.cmd-err', { hasText: 'careful' }).count(), 1);
  });

  it('finds the tools the user’s own shell finds', async () => {
    await cmd().fill('command -v git');
    await run().click();
    await panel.getByText('Exit code 0').waitFor({ timeout: 15000 });
    assert.equal(await panel.locator('pre.cmd-out', { hasText: 'git' }).count(), 1);
  });

  it('saves a command, lets the assistant run it once marked, and unmarks it when it changes things', async () => {
    await cmd().fill('echo hi {{who}}');
    await panel.getByLabel('Description').fill('says hi');
    await saveAs('greet');
    await panel.getByRole('checkbox', { name: 'AI can run' }).click();
    await page.waitForTimeout(800);
    const listed = (await c.mcp('connections')).json.commands.find((x) => x.name === 'greet');
    assert.deepEqual([listed.aiCanRun, listed.params], [true, ['who']]);
    const ran = await c.mcp('run_command', { name: 'greet', params: { who: 'claude' } });
    assert.equal(ran.json.stdout, 'hi claude\n');
    // marked as changing things: unticked, and the assistant is refused
    await panel.getByRole('checkbox', { name: 'Changes things (ask before running)' }).click();
    await saveAs('greet');
    const box = panel.getByRole('checkbox', { name: 'AI can run' });
    assert.ok(!(await box.isChecked()) && (await box.isDisabled()));
    assert.ok((await c.mcp('run_command', { name: 'greet', params: { who: 'x' } })).error);
    // and Run asks once more
    await panel.locator('#cmd-p-who').fill('z');
    await run().click();
    await panel.getByRole('button', { name: 'Click again to run it: it changes things' }).waitFor();
    await page.waitForTimeout(700);
    await panel.getByRole('button', { name: 'Click again to run it: it changes things' }).click();
    await panel.getByText('Exit code 0').waitFor({ timeout: 15000 });
    await panel.getByRole('checkbox', { name: 'Changes things (ask before running)' }).click();
  });

  it('keeps the saved timeout for the assistant’s runs', async () => {
    await cmd().fill('sleep {{s}}');
    await panel.locator('#cmd-timeout').fill('1');
    await saveAs('nap');
    await panel.getByRole('checkbox', { name: 'AI can run' }).click();
    await page.waitForTimeout(800);
    const r = await c.mcp('run_command', { name: 'nap', params: { s: '3' } });
    assert.match(r.text, /stopped after 1s/);
    await panel.locator('#cmd-timeout').fill('60');
  });

  it('stops a run-once command, and everything it started', async () => {
    await cmd().fill('sleep 71.11 & sleep 71.12; wait');
    await run().click();
    for (let i = 0; i < 50 && count('71.1') < 2; i++) await page.waitForTimeout(200);
    await panel.getByRole('button', { name: 'Stop', exact: true }).click();
    await panel.getByText('Stopped').waitFor({ timeout: 5000 });
    await page.waitForTimeout(3000);
    assert.equal(count('71.1'), 0);
  });

  it('streams lines as they are printed, survives bytes that are not text, and Stop ends the group', async () => {
    await panel.getByRole('button', { name: 'Stream lines' }).click();
    await cmd().fill('for i in 1 2 3; do echo line $i; sleep 0.4; done');
    await run().click();
    await panel.getByText('line 1').waitFor({ timeout: 10000 });
    assert.equal(await panel.getByText('Streaming…').count(), 1, 'the first line came before the end');
    await panel.getByText('Exit code 0').waitFor({ timeout: 15000 });
    assert.equal(await panel.locator('.cmd-stream div').count(), 3);

    await cmd().fill("printf 'a\\n\\377\\376\\nafter\\n'");
    await run().click();
    await panel.getByText('Exit code 0').waitFor({ timeout: 15000 });
    assert.equal(await panel.locator('.cmd-stream div', { hasText: 'after' }).count(), 1);

    await cmd().fill('sleep 72.21 & sleep 72.22; wait');
    await run().click();
    for (let i = 0; i < 50 && count('72.2') < 2; i++) await page.waitForTimeout(200);
    assert.equal(count('72.2'), 2);
    await panel.getByRole('button', { name: 'Stop', exact: true }).click();
    await page.waitForTimeout(3000);
    assert.equal(count('72.2'), 0);
    await panel.getByRole('button', { name: 'Run once' }).click();
  });

  it('Stop pressed before the server has answered the start still stops it', async () => {
    let open;
    const held = new Promise((r) => (open = r));
    const opened = [];
    // the command runs once its stream is opened, a frame on the window's one WebSocket
    const own = await c.page(browser, {
      tab: 'Commands',
      watch: (p) => p.on('websocket', (ws) => ws.on('framesent', (f) => String(f.payload).includes('/api/commands/stream') && opened.push(f.payload))),
    });
    const p = own.getByRole('tabpanel', { name: 'Commands' });
    await own.route('**/api/commands/start', async (route) => (await held, route.continue()));
    await p.getByRole('button', { name: 'Stream lines' }).click();
    await p.getByRole('textbox', { name: 'Command' }).fill('echo ran-anyway');
    await p.getByRole('button', { name: 'Run', exact: true }).click();
    await p.getByRole('button', { name: 'Stop', exact: true }).click();
    const answered = own.waitForResponse('**/api/commands/start');
    open();
    await answered;
    await own.waitForTimeout(500);
    assert.deepEqual(opened, [], 'the command ran after Stop');
    await p.getByText('Stopped').first().waitFor({ timeout: 2000 });
    await p.getByRole('button', { name: 'Run once' }).click();
    await own.context().close();
  });

  it('refuses a placeholder inside single quotes, and says why', async () => {
    await cmd().fill("echo '{{a}}'");
    await panel.locator('#cmd-p-a').fill('x');
    await run().click();
    await panel.getByText(/inside single quotes/).waitFor({ timeout: 10000 });
  });

  it('fits a phone screen', async () => {
    await page.setViewportSize({ width: 375, height: 760 });
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth));
    await page.setViewportSize({ width: 1280, height: 860 });
    assert.deepEqual(page.errors, []);
  });
});

// What the assistant may do with a marked command, by the rules the server holds it to.
describe('Commands, as the assistant runs them', () => {
  let a;
  const home = process.env.HOME;
  before(async () => {
    a = await startConduit();
    const cmd = (name, command, extra = {}) => ({ name, command, cwd: '', mode: 'once', timeoutSecs: '20', changes: false, description: '', aiRun: true, ...extra });
    await a.seed({
      'conduit.commands.v1': [
        cmd('show', 'echo {{f}}'),
        cmd('show-path', 'echo {{f}}', { pathParams: ['f'] }),
        cmd('drop-pod', 'echo kubectl delete pod {{p}}'),
        cmd('drop-pod-checked', 'echo kubectl delete pod {{p}}', { readsOnly: true }),
        cmd('leak', 'printf "key ghp_0123456789abcdefghijABCDEFGHIJ012345\\nid AKIAIOSFODNN7EXAMPLE\\n"'),
        cmd('many', 'seq 1 500'),
      ],
    });
  });
  after(async () => {
    await a?.stop();
  });

  it('refuses a value that would read a local file, unless the user allowed a path there', async () => {
    for (const f of [`${home}/.ssh/id_rsa`, '~/.aws/credentials', 'file:///etc/passwd', '../../etc/passwd', '@secret.json']) {
      const r = await a.mcp('run_command', { name: 'show', params: { f } });
      assert.ok(r.error && /local file or folder|not a plain value/.test(r.text), `${f}: ${r.text}`);
    }
    assert.equal((await a.mcp('run_command', { name: 'show', params: { f: 'deploy/api' } })).json.stdout, 'deploy/api\n');
    assert.equal((await a.mcp('run_command', { name: 'show-path', params: { f: '/etc/hosts' } })).json.stdout, '/etc/hosts\n');
    const listed = (await a.mcp('connections')).json.commands;
    assert.deepEqual(listed.find((x) => x.name === 'show-path').pathParams, ['f']);
  });

  it('does not run one that looks like it changes things, unless the user said it only reads', async () => {
    const listed = (await a.mcp('connections')).json.commands;
    assert.equal(listed.find((x) => x.name === 'drop-pod').aiCanRun, false);
    assert.ok((await a.mcp('run_command', { name: 'drop-pod', params: { p: 'x' } })).error);
    assert.equal((await a.mcp('run_command', { name: 'drop-pod-checked', params: { p: 'x' } })).json.stdout, 'kubectl delete pod x\n');
  });

  it('masks well-known tokens in what a command prints', async () => {
    const r = await a.mcp('run_command', { name: 'leak' });
    assert.equal(r.error, false, r.text);
    assert.ok(!r.text.includes('ghp_0123456789') && !r.text.includes('AKIAIOSFODNN7EXAMPLE'), r.text);
  });

  it('sends the last lines, or those with some text, and says what it left out', async () => {
    const r = await a.mcp('run_command', { name: 'many' });
    assert.equal(r.json.stdout.split('\n').filter(Boolean).length, 200);
    assert.ok(r.json.stdout.startsWith('301\n') && r.json.truncated && /500/.test(r.json.note), r.text);
    const some = await a.mcp('run_command', { name: 'many', lines: 3, contains: '49' });
    assert.equal(some.json.stdout, '497\n498\n499\n');
  });
});
