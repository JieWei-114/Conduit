// An assistant's connection outlives a restart of Conduit (an update, a quit and start): its
// client carries on with the same session id, in the same session, rather than being told the
// session is gone (which Claude Code takes as the end of the server).

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { startConduit } from './lib/conduit.mjs';

let c;
before(async () => {
  c = await startConduit();
});
after(async () => {
  await c?.stop();
});

const open = async () => (await c.api('/api/ai-panel/sessions')).json.value.filter((s) => !s.endedAt);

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
});
