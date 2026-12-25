// The Connect page's one-click setup, on a home folder of the test's own (never the real
// ~/.claude.json, ~/.codex, ~/.cursor, ~/.gemini or Claude Desktop's config): each client
// connected from the page and its state shown, twice the same as once, the owner's other settings
// (a security tool's hooks in Codex's) kept byte for byte, Remove leaving what was there, a
// broken file refused with nothing written; a rules file added only when clicked, shown first,
// never twice, taken out alone; the capability table and the start hint per client; light, dark
// and a phone. Then each installed client's own CLI sees the server it was given (no login, no
// model request): `claude mcp list`, `codex mcp list` and Codex's app server, cursor-agent's
// `mcp list-tools`; and Claude Desktop's entry, run as Claude Desktop runs it, lists the tools.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { mkdirSync, readFileSync, realpathSync, writeFileSync, existsSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { launchBrowser, startConduit, tempDir } from './lib/conduit.mjs';

const which = (cmd) => spawnSync('/bin/sh', ['-c', `command -v ${cmd}`], { encoding: 'utf8' }).stdout.trim();
const CLAUDE = which('claude');
const CODEX = which('codex');
const CURSOR = which('cursor-agent');

let c;
let browser;
let page;
let home;
let proj;
const SECURITY = '{\n  "hooks": {\n    "SessionStart": [\n      { "hooks": [{ "type": "command", "command": "/usr/local/bin/security-agent hook session-start" }] }\n    ],\n    "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "/usr/local/bin/security-agent hook pre-tool" }] }]\n  }\n}\n';
const CODEX_CONFIG = '# mine\nmodel = "gpt-5"\n\n[mcp_servers.figma]\nurl = "https://mcp.figma.com/mcp"\n';
const CURSOR_MCP = '{ "mcpServers": { "linear": { "url": "https://mcp.linear.app/mcp" } } }\n';

before(async () => {
  home = realpathSync(tempDir('clients-home'));
  proj = join(home, 'proj');
  mkdirSync(join(home, '.codex'), { recursive: true });
  mkdirSync(join(home, '.cursor'), { recursive: true });
  mkdirSync(proj, { recursive: true });
  writeFileSync(join(home, '.codex', 'hooks.json'), SECURITY);
  writeFileSync(join(home, '.codex', 'config.toml'), CODEX_CONFIG);
  writeFileSync(join(home, '.cursor', 'mcp.json'), CURSOR_MCP);
  writeFileSync(join(proj, 'AGENTS.md'), '# Team\n\nUse pnpm.\n');
  // Conduit's login shell (zsh here, whatever runs the test) finds the installed clients (Codex,
  // to trust its hooks) on this PATH
  const dirs = [...new Set([CLAUDE, CODEX, CURSOR, process.execPath].filter(Boolean).map((p) => dirname(p)))];
  writeFileSync(join(home, '.zshrc'), `export PATH="${dirs.join(':')}:$PATH"\n`);
  c = await startConduit({ env: { HOME: home, SHELL: '/bin/zsh', CLAUDE_CONFIG_DIR: '', CODEX_HOME: '' } });
  browser = await launchBrowser();
  page = await c.page(browser, { tab: 'AI' });
});

after(async () => {
  await browser?.close();
  await c?.stop();
});

const panel = () => page.getByRole('tabpanel', { name: 'AI' });
const read = (rel) => (existsSync(join(home, rel)) ? readFileSync(join(home, rel), 'utf8') : '');
const card = () => panel().locator('.client-card');
const pick = (label) => panel().getByRole('group', { name: 'Assistant' }).getByRole('button', { name: label, exact: true });
const stateOf = async (id) => (await c.api('/api/clients')).json.value.clients.find((x) => x.id === id);

async function open() {
  const menu = panel().getByRole('combobox', { name: 'AI page' });
  if (await menu.isVisible()) await menu.selectOption('connect');
  else await panel().getByRole('navigation', { name: 'AI panel' }).getByRole('button', { name: /^Connect/ }).click();
  await panel().getByRole('heading', { name: 'Connect an AI assistant' }).waitFor();
}

const CLIENTS = [
  ['Claude Code', 'claude-code', ['.claude.json', '.claude/settings.json']],
  ['Codex', 'codex', ['.codex/config.toml', '.codex/hooks.json']],
  ['Cursor', 'cursor', ['.cursor/mcp.json', '.cursor/hooks.json']],
  ['Claude Desktop', 'claude-desktop', ['Library/Application Support/Claude/claude_desktop_config.json']],
  ['Antigravity', 'antigravity', ['.gemini/config/mcp_config.json', '.gemini/config/hooks.json']],
];

describe('Connect, per client', () => {
  it('connects each client from the page, says so, and a second Connect changes nothing', async () => {
    await open();
    for (const [label, id, files] of CLIENTS) {
      // Arrange
      await pick(label).click();
      await card().getByTestId('client-state').filter({ hasText: 'Not connected' }).waitFor();
      // what it writes is named before the click
      for (const f of files) assert.match(await card().innerText(), new RegExp(f.split('/').pop().replace('.', '\\.')), `${label}: ${f} not named`);
      // Act
      await card().getByRole('button', { name: `Connect ${label}` }).click();
      // Assert
      await card().getByTestId('client-state').filter({ hasText: /^Connected$/ }).waitFor({ timeout: 40000 });
      await card().getByText('Connected: open a new').waitFor();
      const before = files.map(read);
      await card().getByRole('button', { name: 'Connect again' }).click();
      await card().getByText('Already connected as Connect would write it: nothing changed.').waitFor({ timeout: 40000 });
      assert.deepEqual(files.map(read), before, `${label}: a second Connect changed a file`);
      assert.equal((await stateOf(id)).state, 'on');
    }
    // the owner's settings are still there, byte for byte, around Conduit's
    const codexHooks = JSON.parse(read('.codex/hooks.json'));
    assert.deepEqual(codexHooks.hooks.PreToolUse, JSON.parse(SECURITY).hooks.PreToolUse);
    assert.deepEqual(codexHooks.hooks.SessionStart[0], JSON.parse(SECURITY).hooks.SessionStart[0]);
    assert.ok(read('.codex/config.toml').startsWith(CODEX_CONFIG), read('.codex/config.toml'));
    assert.ok(read('.cursor/mcp.json').includes('"linear": { "url": "https://mcp.linear.app/mcp" }'));
    assert.deepEqual(page.errors, []);
  });

  it('shows what each client gets, and how to begin in its own words', async () => {
    await open();
    await pick('Codex').click();
    const table = panel().getByRole('region', { name: 'What it gets' });
    assert.match(await table.innerText(), /Start prompts[\s\S]*Codex offers no MCP prompts[\s\S]*call Conduit’s briefing/);
    assert.doesNotMatch(await panel().getByTestId('start-hint').innerText(), /mcp__conduit__start/);
    await pick('Claude Code').click();
    assert.match(await panel().getByTestId('start-hint').innerText(), /\/mcp__conduit__start/);
    await pick('Cursor').click();
    assert.match(await table.innerText(), /After a compact[\s\S]*again: true/);
    await pick('Antigravity').click();
    assert.match(await table.innerText(), /no compaction hook/);
  });

  it('names a changed setup, and a broken file is refused with nothing written', async () => {
    // Arrange: Cursor's hooks taken out by hand; Antigravity's MCP file broken
    const hooks = JSON.parse(read('.cursor/hooks.json'));
    delete hooks.hooks.sessionEnd;
    writeFileSync(join(home, '.cursor/hooks.json'), JSON.stringify(hooks, null, 2));
    writeFileSync(join(home, '.gemini/config/mcp_config.json'), '{ "mcpServers": { }, }');
    await open();
    await pick('Cursor').click();
    // Assert: changed, and why
    await card().getByTestId('client-state').filter({ hasText: 'Connected, changed since' }).waitFor();
    assert.match(await card().innerText(), /hooks differ/);
    await card().getByRole('button', { name: 'Connect again' }).click();
    await card().getByTestId('client-state').filter({ hasText: /^Connected$/ }).waitFor();
    // broken: refused, the file as it was
    await pick('Antigravity').click();
    await card().getByRole('button', { name: 'Connect again' }).click();
    // the refusal of this click: the list of what changed says the same words before it
    await card().getByRole('status').filter({ hasText: /not valid JSON[\s\S]*nothing was written/ }).waitFor();
    assert.equal(read('.gemini/config/mcp_config.json'), '{ "mcpServers": { }, }');
    writeFileSync(join(home, '.gemini/config/mcp_config.json'), '{}\n');
  });

  it('each installed client sees the server it was given', { skip: !(CLAUDE || CODEX || CURSOR) && 'no client CLI installed' }, async () => {
    const env = { ...process.env, HOME: home };
    delete env.CLAUDE_CONFIG_DIR;
    delete env.CODEX_HOME;
    const run = (cmd, args, extra = {}) => spawnSync(cmd, args, { env: { ...env, ...extra }, cwd: home, encoding: 'utf8', timeout: 90000 });
    if (CLAUDE) {
      const r = run(CLAUDE, ['mcp', 'list']);
      assert.match(r.stdout, new RegExp(`conduit: http://localhost:${c.port}/mcp \\(HTTP\\) - ✔ Connected`), r.stdout + r.stderr);
    }
    if (CODEX) {
      const r = run(CODEX, ['mcp', 'list']);
      assert.match(r.stdout, new RegExp(`conduit\\s+http://localhost:${c.port}/mcp`), r.stdout + r.stderr);
      // its app server connects and lists the tools; Conduit's hooks are trusted
      const listed = await appServer(env, ['mcpServerStatus/list', 'hooks/list']);
      const conduit = listed['mcpServerStatus/list'].data.find((s) => s.name === 'conduit');
      assert.ok(Object.keys(conduit.tools ?? {}).length > 40, JSON.stringify(conduit).slice(0, 300));
      const ours = listed['hooks/list'].data.flatMap((d) => d.hooks).filter((h) => /hook --client codex$/.test(h.command));
      assert.equal(ours.length, 3);
      assert.ok(ours.every((h) => h.trustStatus === 'trusted'), JSON.stringify(ours));
      const theirs = listed['hooks/list'].data.flatMap((d) => d.hooks).filter((h) => h.command.includes('security-agent'));
      assert.equal(theirs.length, 2, 'the security tool’s hooks are still there');
    }
    if (CURSOR) {
      // cursor-agent asks before it uses a new server, per project: approved here as the user would
      run(CURSOR, ['mcp', 'enable', 'conduit']);
      const r = run(CURSOR, ['mcp', 'list-tools', 'conduit']);
      assert.match(r.stdout, /Tools for conduit \(\d+\)/, r.stdout + r.stderr);
    }
    // Claude Desktop's entry, run as Claude Desktop runs it: a command on stdio
    const desk = JSON.parse(read('Library/Application Support/Claude/claude_desktop_config.json')).mcpServers.conduit;
    const tools = await stdioTools(desk);
    assert.ok(tools > 40, `tools: ${tools}`);
  });

  it('removes only Conduit’s entries, leaving the owner’s files as they were', async () => {
    await open();
    for (const [label, id] of CLIENTS) {
      await pick(label).click();
      const remove = card().getByRole('button', { name: 'Remove' });
      await remove.click();
      await page.waitForTimeout(700); // a confirming click right after the first is ignored
      await card().getByRole('button', { name: /Click again to remove Conduit's entries/ }).click();
      await card().getByTestId('client-state').filter({ hasText: 'Not connected' }).waitFor();
      assert.equal((await stateOf(id)).state, 'off');
    }
    assert.equal(read('.codex/hooks.json'), SECURITY);
    assert.equal(read('.codex/config.toml'), CODEX_CONFIG);
    assert.equal(read('.cursor/mcp.json'), CURSOR_MCP);
    assert.deepEqual(page.errors, []);
  });
});

describe('Rules file', () => {
  it('shows the block first, adds it once, and takes out only it', async () => {
    await open();
    await pick('Codex').click();
    const rules = panel().getByRole('region', { name: 'Rules file' });
    await rules.getByLabel('Project folder').fill(proj);
    await rules.getByRole('button', { name: 'Show' }).click();
    const preview = rules.getByTestId('rules-preview');
    await preview.waitFor();
    assert.match(await preview.innerText(), /<!-- conduit:start -->[\s\S]*briefing[\s\S]*<!-- conduit:end -->/);
    assert.equal(read('proj/AGENTS.md'), '# Team\n\nUse pnpm.\n', 'written before the click');
    await rules.getByRole('button', { name: 'Add to AGENTS.md' }).click();
    await rules.getByText('Added.').waitFor();
    assert.equal(read('proj/AGENTS.md').match(/conduit:start/g).length, 1);
    // added: Add is gone, Remove there; the API refuses nothing and adds nothing twice
    await rules.getByRole('button', { name: 'Remove from AGENTS.md' }).waitFor();
    const twice = await c.api('/api/clients/rules', { method: 'POST', body: { client: 'codex', project: proj, add: true } });
    assert.equal(twice.json.value.written, null);
    await rules.getByRole('button', { name: 'Remove from AGENTS.md' }).click();
    await rules.getByText('Removed the block.').waitFor();
    assert.equal(read('proj/AGENTS.md'), '# Team\n\nUse pnpm.\n');
    // Cursor's rule is a file of its own, made with its frontmatter and gone when removed
    await pick('Cursor').click();
    await rules.getByRole('button', { name: 'Add to .cursor/rules/conduit.mdc' }).click();
    await rules.getByText('Added.').waitFor();
    assert.match(read('proj/.cursor/rules/conduit.mdc'), /^---\n[\s\S]*alwaysApply: true/);
    await rules.getByRole('button', { name: 'Remove from .cursor/rules/conduit.mdc' }).click();
    await rules.getByText('Removed the file: only the block was in it.').waitFor();
    assert.equal(existsSync(join(proj, '.cursor/rules/conduit.mdc')), false);
    // Claude Desktop reads none: the line to paste instead
    await pick('Claude Desktop').click();
    assert.match(await rules.innerText(), /reads no rules file[\s\S]*call its briefing tool/);
  });
});

describe('Looks', () => {
  it('reads in light and dark, and on a phone', async () => {
    const shots = process.env.CONDUIT_SHOTS;
    await open();
    await pick('Codex').click();
    await card().getByRole('button', { name: 'Connect Codex' }).click();
    await card().getByTestId('client-state').filter({ hasText: /^Connected$/ }).waitFor({ timeout: 40000 });
    for (const [width, theme] of [[1280, 'Light'], [1280, 'Dark'], [375, 'Dark'], [375, 'Light']]) {
      await page.setViewportSize({ width, height: 2200 });
      if (width < 600) await open();
      await page.locator('.top-actions').getByRole('button', { name: theme, exact: true }).click();
      await pick('Codex').click();
      // nothing wider than the screen
      const wide = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
      assert.ok(wide <= 0, `${width} ${theme}: ${wide}px too wide`);
      if (shots) await page.screenshot({ path: join(shots, `connect-${width < 600 ? 'phone-' : ''}${theme.toLowerCase()}.png`), fullPage: true });
    }
    await page.setViewportSize({ width: 1280, height: 860 });
    assert.deepEqual(page.errors, []);
  });
});

/** Ask Codex's app server `methods` in turn: what each answered. */
function appServer(env, methods) {
  return new Promise((resolve, reject) => {
    const p = spawn(CODEX, ['app-server'], { env, cwd: home });
    const out = {};
    let buf = '';
    const send = (o) => p.stdin.write(JSON.stringify(o) + '\n');
    const timer = setTimeout(() => (p.kill('SIGKILL'), reject(new Error('codex app-server did not answer'))), 60000);
    p.stdout.on('data', (d) => {
      buf += d;
      let i;
      while ((i = buf.indexOf('\n')) >= 0) {
        const line = buf.slice(0, i);
        buf = buf.slice(i + 1);
        let m;
        try {
          m = JSON.parse(line);
        } catch {
          continue;
        }
        if (m.id === 0) {
          send({ method: 'initialized' });
          // the MCP servers start on their own: a moment for them to list their tools
          setTimeout(() => methods.forEach((method, n) => send({ id: n + 1, method, params: {} })), 4000);
        } else if (typeof m.id === 'number' && m.id > 0) {
          out[methods[m.id - 1]] = m.result;
          if (Object.keys(out).length === methods.length) {
            clearTimeout(timer);
            p.kill();
            resolve(out);
          }
        }
      }
    });
    send({ id: 0, method: 'initialize', params: { clientInfo: { name: 'e2e', title: 'e2e', version: '0' } } });
  });
}

/** Run a stdio MCP entry as a client does: initialize, then list the tools; how many. */
function stdioTools(entry) {
  return new Promise((resolve, reject) => {
    const p = spawn(entry.command, entry.args, { env: { ...process.env, ...entry.env } });
    let buf = '';
    const send = (o) => p.stdin.write(JSON.stringify(o) + '\n');
    const timer = setTimeout(() => (p.kill('SIGKILL'), reject(new Error('the bridge did not answer'))), 20000);
    p.stdout.on('data', (d) => {
      buf += d;
      let i;
      while ((i = buf.indexOf('\n')) >= 0) {
        const m = JSON.parse(buf.slice(0, i));
        buf = buf.slice(i + 1);
        if (m.id === 1) {
          send({ jsonrpc: '2.0', method: 'notifications/initialized' });
          send({ jsonrpc: '2.0', id: 2, method: 'tools/list' });
        } else if (m.id === 2) {
          clearTimeout(timer);
          p.stdin.end();
          resolve(m.result.tools.length);
        }
      }
    });
    send({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'claude-ai', version: '0' } } });
  });
}
