// An assistant's connection outlives a restart of Conduit (an update, a quit and start): its
// client carries on with the same session id, in the same session, rather than being told the
// session is gone (which Claude Code takes as the end of the server).

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { existsSync, readFileSync, realpathSync, statSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { REPO, startConduit, tempDir } from './lib/conduit.mjs';

// Claude Code itself, for Add to Claude Code: found on this PATH, given to Conduit's login shell;
// and jq, which the hook script reads Claude Code's settings with
const which = (cmd) => spawnSync('/bin/sh', ['-c', `command -v ${cmd}`], { encoding: 'utf8' }).stdout.trim();
const CLAUDE = which('claude');
const JQ = which('jq');

let c;
// a home folder of its own: Add to Claude Code writes its `~/.claude.json` there
let home;
before(async () => {
  home = realpathSync(tempDir('cc-home'));
  if (CLAUDE) writeFileSync(join(home, '.zprofile'), `export PATH="${dirname(CLAUDE)}:$PATH"\n`);
  c = await startConduit({ env: { HOME: home, CLAUDE_CONFIG_DIR: '' } });
});
after(async () => {
  await c?.stop();
});

const open = async () => (await c.api('/api/ai-panel/sessions')).json.value.filter((s) => !s.endedAt);

/** A connection as Claude Code makes one: it says which folder it works in when asked (roots),
 *  which is how Conduit finds a project's sessions for its hooks, and, with the headers helper
 *  set up, names its process (`pid`) on every request, which is how it tells them apart. It
 *  opens no GET stream. */
async function inFolder(folder, pid, token) {
  const tok = token ?? (await c.token());
  const h = { 'content-type': 'application/json', accept: 'application/json, text/event-stream', authorization: `Bearer ${tok}`, host: `localhost:${c.port}`, ...(pid ? { 'x-conduit-client-pid': String(pid) } : {}) };
  const post = (sid, body) => fetch(c.base + '/mcp', { method: 'POST', headers: sid ? { ...h, 'mcp-session-id': sid } : h, body: JSON.stringify(body) });
  const init = await post(null, { jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: { roots: {} }, clientInfo: { name: 'claude-code', title: 'Claude Code', version: '2.1.0' } } });
  const sid = init.headers.get('mcp-session-id');
  await init.text();
  await (await post(sid, { jsonrpc: '2.0', method: 'notifications/initialized' })).text();
  let id = 10;
  return {
    async call(name, args = {}) {
      const my = id++;
      const r = await post(sid, { jsonrpc: '2.0', id: my, method: 'tools/call', params: { name, arguments: args } });
      const reader = r.body.getReader();
      const dec = new TextDecoder();
      let buf = '';
      for (;;) {
        const { value, done } = await reader.read();
        if (done) throw new Error(`${name}: no answer`);
        buf += dec.decode(value, { stream: true });
        let i;
        while ((i = buf.indexOf('\n\n')) >= 0) {
          const ev = buf.slice(0, i);
          buf = buf.slice(i + 2);
          const data = ev.split('\n').filter((l) => l.startsWith('data:')).map((l) => l.slice(5)).join('');
          if (!data.trim()) continue;
          const msg = JSON.parse(data);
          // Conduit asks for the folder while the first call waits
          if (msg.method === 'roots/list') await (await post(sid, { jsonrpc: '2.0', id: msg.id, result: { roots: [{ uri: `file://${folder}` }] } })).text();
          else if (msg.id === my) {
            reader.cancel().catch(() => {});
            return JSON.parse(msg.result.content[0].text);
          }
        }
      }
    },
  };
}

/** What a Claude Code hook sends and prints (`format=text`), from the process `pid`. */
const hook = async (input, pid, token) => {
  const r = await c.raw('/api/ai/event?format=text', { method: 'POST', headers: { authorization: `Bearer ${token ?? (await c.token())}`, 'content-type': 'application/json', ...(pid ? { 'x-conduit-client-pid': String(pid) } : {}) }, body: JSON.stringify(input) });
  assert.equal(r.status, 200, r.text);
  return r.text;
};

/** The pid of a process that ran and is gone (Claude Code killed). */
const gonepid = () => spawnSync('true').pid;

const lines = async (t) => (await c.api(`/api/ai-panel/tasks/${t.id}/handoffs`)).json.value;

describe('Conduit restarted under a connection', () => {
  it('carries on in the same session, with what it asked still its own', async () => {
    const s = await c.mcpSession({ client: 'Claude Code' });
    const first = await s.call('briefing', {});
    assert.equal(first.error, false, first.text);
    const kept = await s.call('ask', { title: 'Working on the restart check?', question: '-' });
    assert.equal(kept.error, false, kept.text);
    const [before] = await open();
    assert.ok(before, 'a session is open');

    await c.restart();

    const again = await s.call('task_list', {});
    assert.equal(again.error, false, `the old session id still works: ${again.status} ${again.text}`);
    const now = await open();
    assert.deepEqual(now.map((x) => x.id), [before.id], 'the same session, not a new one');
    const mine = (await s.call('inbox_list', {})).json.waiting.find((w) => w.title === 'Working on the restart check?');
    assert.equal(mine?.thisSession, true, 'what it asked before is still this session’s');

    // closed by its client: ended, and nothing to come back to
    await s.close();
    assert.equal((await open()).length, 0);
    await c.restart();
    const gone = await s.call('task_list', {});
    assert.equal(gone.status, 404, 'a session its client ended is not brought back');
  });

  it('ends at a new session only the sessions whose client is gone for good, and tells the next one where it stopped', async () => {
    const t = (await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'Restart carry-on', topic: 'Carry on' } })).json.value;
    const folder = '/Users/someone/code/restart-check';
    // a Claude Code that will be killed while Conduit is down
    const killed = await inFolder(folder, gonepid());
    await killed.call('briefing', { task: t.ref });
    await killed.call('task_update', { change: { status: 'in_progress', handoffAdd: 'Done: the schema. Next: run the migration' } });
    // one that is still there but keeps no stream open and has not called since the restart:
    // nothing says it is gone
    const quiet = await inFolder(folder);
    await quiet.call('task_list', {});
    await c.restart();
    assert.equal((await open()).filter((x) => x.project === 'restart-check').length, 2, 'left open for their clients to come back');
    // the next Claude Code session in that folder starts
    const shown = await hook({ hook_event_name: 'SessionStart', source: 'startup', cwd: folder, session_id: 'cc-2' }, process.pid);
    // first what to do (the briefing, with this conversation's key), then where the work stands
    assert.match(shown, /^Conduit: call briefing first, with chat: "C\d+"/);
    assert.match(shown, new RegExp(`\nConduit: on ${t.ref} "Restart carry-on" \\(in progress · Carry on\\)`));
    assert.match(shown, /- Next: run the migration/);
    assert.match(shown, /- Interrupted at .* \(its client had exited\) while task_update/);
    assert.ok(shown.trim().split('\n').length <= 6 && shown.length < 800, shown);
    const left = (await open()).filter((x) => x.project === 'restart-check');
    assert.equal(left.length, 1, 'the quiet one stays');
    const again = await quiet.call('task_list', {});
    assert.ok(again && !again.error, `the quiet one still works: ${JSON.stringify(again)}`);
    assert.deepEqual((await open()).filter((x) => x.project === 'restart-check').map((x) => x.id), left.map((x) => x.id), 'in the same session');
  });

  it('takes back a session it ended while its client was still there, and that session outlives the next restart', async () => {
    const folder = '/Users/someone/code/reopen-check';
    // a connection that named a process which is gone, though the connection itself is still here
    const s = await inFolder(folder, gonepid());
    await s.call('task_list', {});
    const [mine] = (await open()).filter((x) => x.project === 'reopen-check');
    assert.ok(mine, 'a session is open');
    // a new Claude Code session in the folder: the process is gone, so Conduit ends that session
    await hook({ hook_event_name: 'SessionStart', source: 'startup', cwd: folder, session_id: 'cc-reopen' }, process.pid);
    assert.equal((await open()).some((x) => x.id === mine.id), false, 'it was not ended');
    // its client calls again: taken back
    const back = await s.call('task_list', {});
    assert.ok(back && !back.error, JSON.stringify(back));
    assert.ok((await open()).some((x) => x.id === mine.id), 'not taken back');

    await c.restart();

    const after = await s.call('task_list', {});
    assert.ok(after && !after.error, `the connection carries on after the restart: ${JSON.stringify(after)}`);
    assert.deepEqual((await open()).filter((x) => x.project === 'reopen-check').map((x) => x.id), [mine.id], 'in the same session');
  });

  it('notes a compact, a clear and an exit on the session of the Claude Code that sent the hook', async () => {
    const mine = (await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'Mine', topic: 'Two windows' } })).json.value;
    const theirs = (await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'Theirs', topic: 'Two windows' } })).json.value;
    const folder = '/Users/someone/code/two-windows';
    // two Claude Codes in one folder, both running; B calls last
    const other = spawn('sleep', ['120']);
    try {
      const [pa, pb] = [process.pid, other.pid];
      const a = await inFolder(folder, pa);
      const b = await inFolder(folder, pb);
      await a.call('briefing', { task: mine.ref });
      await a.call('task_update', { change: { status: 'in_progress', handoffAdd: 'Next: A goes on' } });
      await b.call('briefing', { task: theirs.ref });
      await b.call('task_update', { change: { status: 'in_progress', handoffAdd: 'Next: B goes on' } });
      const before = { mine: (await lines(mine)).length, theirs: (await lines(theirs)).length };
      // another folder's start leaves them alone
      await hook({ hook_event_name: 'SessionStart', source: 'startup', cwd: '/elsewhere' }, pa);
      assert.equal((await open()).filter((x) => x.project === 'two-windows').length, 2);
      // A compacts: A's task, once (PreCompact, then the SessionStart after it)
      await hook({ hook_event_name: 'PreCompact', trigger: 'manual', cwd: folder }, pa);
      const after = await hook({ hook_event_name: 'SessionStart', source: 'compact', cwd: folder }, pa);
      // told to call briefing again for the rules it lost, and A's own task to re-read, not B's
      assert.match(after, /^Conduit: your context was compacted: call briefing with again: true/);
      assert.match(after, new RegExp(`Conduit: on ${mine.ref} "Mine"`));
      assert.match(after, /Re-read its handoff \(get /);
      const m = await lines(mine);
      assert.equal(m.filter((l) => l.kind === 'compact').length, 1, JSON.stringify(m));
      assert.match(m[0].text, /^Context compacted at .* \(\/compact\) while task_update/);
      assert.equal((await lines(theirs)).length, before.theirs, 'nothing on B');
      // B exits without a wrap-up: B's task, not A's (A called last before it, but is not B)
      await a.call('get', {});
      assert.equal(await hook({ hook_event_name: 'SessionEnd', reason: 'prompt_input_exit', cwd: folder }, pb), '');
      const th = await lines(theirs);
      assert.equal(th[0].kind, 'ended', JSON.stringify(th.slice(0, 2)));
      assert.match(th[0].text, /^Session ended at .* \(Claude Code exited\) while task_update/);
      assert.equal((await lines(mine)).length, before.mine + 1, 'nothing more on A');
      // one line per place a session stopped: A exits with no change since its compact, then
      // after work goes on
      await a.call('task_update', { change: { handoffAdd: 'Done: more. Next: check the counts' } });
      // a reason Conduit does not know is written as `other`, never as sent
      assert.equal(await hook({ hook_event_name: 'SessionEnd', reason: 'token=abcdef0123456789abcdef0123456789', cwd: folder }, pa), '');
      const end = await lines(mine);
      assert.match(end[0].text, /^Session ended at .* \(Claude Code ended the session: other\) while task_update/);
      // a hook that names no process, two sessions going: nothing noted rather than a guess
      await a.call('task_update', { change: { handoffAdd: 'Next: one more' } });
      await b.call('task_update', { change: { handoffAdd: 'Next: one more' } });
      const n = { mine: (await lines(mine)).length, theirs: (await lines(theirs)).length };
      const r = await c.raw('/api/ai/event', { method: 'POST', headers: { authorization: `Bearer ${await c.token()}`, 'content-type': 'application/json' }, body: JSON.stringify({ hook_event_name: 'PreCompact', trigger: 'auto', cwd: folder }) });
      assert.equal(r.status, 200, r.text);
      assert.match(JSON.parse(r.text).unsure ?? '', /^2 sessions/);
      assert.deepEqual({ mine: (await lines(mine)).length, theirs: (await lines(theirs)).length }, n);
    } finally {
      other.kill();
    }
  });

  it('Add to Claude Code installs the helper script and writes the whole entry, so the hook finds its own session with nothing added by hand', { skip: !(CLAUDE && JQ) && 'needs Claude Code (`claude`) and jq on PATH' }, async () => {
    // Arrange: a fresh home, no hooks folder yet; two Claude Codes in one folder
    const script = join(home, '.claude', 'hooks', 'conduit-hook.sh');
    assert.equal(existsSync(script), false);
    const mine = (await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'Added mine', topic: 'Added' } })).json.value;
    const theirs = (await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'Added theirs', topic: 'Added' } })).json.value;
    const folder = '/Users/someone/code/added';
    const env = { ...process.env, HOME: home };
    delete env.CLAUDE_CONFIG_DIR;

    // Act: Add to Claude Code, on the real `claude`
    const added = await c.api('/api/mcp/claude-add', { method: 'POST' });

    // Assert: the script Conduit ships is in place, runnable; the entry is whole, its headers
    // helper the script's whole path
    assert.equal(added.json.ok, true, JSON.stringify(added.json));
    assert.equal(readFileSync(script, 'utf8'), readFileSync(join(REPO, 'scripts', 'claude-code', 'conduit-hook.sh'), 'utf8'));
    assert.equal(statSync(script).mode & 0o777, 0o755);
    const entry = JSON.parse(readFileSync(join(home, '.claude.json'), 'utf8')).mcpServers.conduit;
    assert.deepEqual(entry, { type: 'http', url: `http://localhost:${c.port}/mcp`, headers: { Authorization: `Bearer ${await c.token()}` }, headersHelper: `${script} headers` });
    // Claude Code runs the helper through a shell: it names Claude Code (here, this process)
    const helped = spawnSync('/bin/sh', ['-c', entry.headersHelper], { env, encoding: 'utf8' });
    const named = JSON.parse(helped.stdout)['X-Conduit-Client-Pid'];
    assert.equal(named, String(process.pid), helped.stdout + helped.stderr);
    const other = spawn('sleep', ['120']);
    try {
      const a = await inFolder(folder, named);
      const b = await inFolder(folder, other.pid);
      await a.call('briefing', { task: mine.ref });
      await a.call('task_update', { change: { status: 'in_progress', handoffAdd: 'Next: A goes on' } });
      await b.call('briefing', { task: theirs.ref });
      await b.call('task_update', { change: { status: 'in_progress', handoffAdd: 'Next: B goes on' } });
      const before = (await lines(theirs)).length;
      // the hook as Claude Code runs it: URL and token from the entry Add wrote, its pid from CLAUDE_PID
      const ran = spawnSync(script, [], { env: { ...env, CLAUDE_PID: named }, input: JSON.stringify({ hook_event_name: 'PreCompact', trigger: 'manual', cwd: folder }), encoding: 'utf8' });
      assert.equal(ran.status, 0, ran.stderr);
      const m = await lines(mine);
      assert.equal(m.filter((l) => l.kind === 'compact').length, 1, JSON.stringify(m));
      assert.equal((await lines(theirs)).length, before, 'nothing on the other Claude Code');
    } finally {
      other.kill();
    }
  });

  it('lets a hook touch only its own token\'s sessions, and none the user paused', async () => {
    const t = (await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'Guarded', topic: 'Hook guard' } })).json.value;
    const folder = '/Users/someone/code/hook-guard';
    const dead = gonepid();
    const s = await inFolder(folder, dead);
    await s.call('briefing', { task: t.ref });
    await s.call('task_update', { change: { status: 'in_progress', handoffAdd: 'Next: keep going' } });
    const n = (await lines(t)).length;
    const other = (await c.api('/api/ai-panel/rules/tokens', { method: 'POST', body: { name: 'another assistant' } })).json.value.token;
    // another token: neither ends it (its process is gone) nor writes on its task
    await hook({ hook_event_name: 'SessionStart', source: 'startup', cwd: folder }, process.pid, other);
    await hook({ hook_event_name: 'SessionEnd', reason: 'prompt_input_exit', cwd: folder }, dead, other);
    const mine = (await open()).filter((x) => x.project === 'hook-guard');
    assert.equal(mine.length, 1, 'still open');
    assert.equal((await lines(t)).length, n, 'nothing written');
    // paused by the user: its own token's hooks leave it alone too
    await c.api(`/api/ai-panel/sessions/${mine[0].id}/pause`, { method: 'POST', body: { paused: true } });
    await hook({ hook_event_name: 'PreCompact', trigger: 'auto', cwd: folder }, dead);
    await hook({ hook_event_name: 'SessionStart', source: 'startup', cwd: folder }, process.pid);
    assert.equal((await open()).filter((x) => x.project === 'hook-guard').length, 1);
    assert.equal((await lines(t)).length, n);
    // resumed: its own token's start ends it, its client process being gone
    await c.api(`/api/ai-panel/sessions/${mine[0].id}/pause`, { method: 'POST', body: { paused: false } });
    await hook({ hook_event_name: 'SessionStart', source: 'startup', cwd: folder }, process.pid);
    assert.equal((await open()).filter((x) => x.project === 'hook-guard').length, 0);
    assert.match((await lines(t))[0].text, /\(its client had exited\) while task_update/);
    // Conduit ended it on its own: a call in it after all takes it back rather than refusing
    await s.call('task_list', {});
    assert.deepEqual((await open()).filter((x) => x.project === 'hook-guard').map((x) => x.id), [mine[0].id]);
  });
});
