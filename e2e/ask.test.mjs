// A question asked of the notes. The AI program is a stand-in on the user's PATH that answers what
// the test tells it to: what is tested is what Conduit gives it, and what it makes of its answer.
import assert from 'node:assert/strict';
import { after, before, describe, it } from 'node:test';
import { chmodSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { launchBrowser, startConduit, tempDir } from './lib/conduit.mjs';

let c, browser, page, home;
const write = (sentences, missing = '', searches = ['redeliver']) => writeFileSync(join(home, 'answer.json'), JSON.stringify([{ type: 'result', is_error: false, structured_output: { searches, sentences, missing } }]));
const ask = async (q) => (await c.api('/api/ai-panel/notes/ask', { method: 'POST', body: { q } })).json;
const add = async (body) => (await c.api('/api/ai-panel/notes', { method: 'POST', body })).json.value;

before(async () => {
  home = tempDir('conduit-ask-e2e');
  mkdirSync(join(home, 'bin'));
  // keeps its input, its arguments and its folder; "slow" there makes it wait
  writeFileSync(join(home, 'bin/claude'), `#!/bin/sh\ncat > "${home}/in.txt"\necho turn >> "${home}/turns.txt"\nprintf '%s\\n' "$@" > "${home}/args.txt"\npwd > "${home}/pwd.txt"\nif [ -f "${home}/slow" ]; then echo $$ > "${home}/pid"; exec sleep 60; fi\ncat "${home}/answer.json"\n`);
  chmodSync(join(home, 'bin/claude'), 0o755);
  writeFileSync(join(home, '.profile'), `export PATH="${home}/bin:/usr/bin:/bin"\n`);
  c = await startConduit({ env: { HOME: home, SHELL: '/bin/sh' } });
  browser = await launchBrowser();
});
after(async () => {
  await browser?.close();
  await c?.stop();
});

describe('a question asked of the notes', () => {
  it('gives the AI the notes that bear on it, never a hidden one, a secret, or its tools', async () => {
    await add({ kind: 'lesson', title: 'Failed messages', body: 'A failed message is sent again after 30 s. password: Hunter2-Zebra-91x' });
    await add({ kind: 'note', title: 'My own failed message plan', body: 'nobody reads this message', hidden: true });
    write([{ text: 'Sent again.', sources: [{ note: 'N1', quote: 'sent again after 30 s' }] }]);
    const r = await ask('what happens to a failed message?');
    assert.equal(r.ok, true, JSON.stringify(r));
    const given = readFileSync(join(home, 'in.txt'), 'utf8');
    assert.match(given, /\[N1\].*Failed messages\s+A failed message is sent again/);
    assert.ok(!given.includes('nobody reads this'), 'a hidden note was sent');
    assert.ok(!given.includes('Hunter2'), 'a password was sent');
    assert.equal(readFileSync(join(home, 'turns.txt'), 'utf8').trim(), 'turn', 'answered at once: the AI is asked once');
    const args = readFileSync(join(home, 'args.txt'), 'utf8');
    assert.match(args, /--tools\n\n/);
    assert.ok(!args.includes('sent again'), 'every program on the machine reads arguments');
    assert.equal(existsSync(readFileSync(join(home, 'pwd.txt'), 'utf8').trim()), false, 'its folder is left behind');
  });

  it('shows each sentence with its note, marks one whose words are in no note, and opens the note', async () => {
    write(
      [
        { text: 'It is sent again later.', sources: [{ note: 'N1 the lesson', quote: 'sent again after 30 s' }] },
        { text: 'It is tried five times.', sources: [{ note: 'N1', quote: 'at most five times' }] },
      ],
      'who is told about it',
    );
    page = await c.page(browser, { tab: 'AI' });
    await page.getByRole('navigation', { name: 'AI panel' }).getByRole('button', { name: 'Notes' }).click();
    const box = page.getByLabel('Find notes', { exact: true });
    await box.fill('what happens to a failed message?');
    await page.getByText('Ask sends your question and what it finds in your notes and files to Claude').waitFor();
    await box.press('Enter');
    const said = page.getByRole('region', { name: 'Answer' });
    await said.getByText('It is sent again later.').waitFor();
    assert.equal(await said.locator('.ask-unsure').count(), 1);
    assert.match(await said.locator('.ask-unsure').innerText(), /five times[\s\S]*Not found in your notes or files/);
    assert.match(await said.innerText(), /Not in your notes or files: who is told about it/);
    await said.getByRole('button', { name: 'Show the original words' }).click();
    assert.deepEqual(await said.locator('q').allTextContents(), ['sent again after 30 s']);
    await said.getByRole('button', { name: 'N1' }).first().click();
    await page.locator('.split-detail').getByText('Failed messages').first().waitFor();
    assert.ok(await said.isVisible(), 'the answer stays while its note is read');
  });

  it('looks once more in other words when no note answered it as asked', async () => {
    await add({ kind: 'knowledge', title: 'Redeliver', body: 'the queue gives it back' });
    write([{ text: 'made up', sources: [] }]);
    const v = (await ask('failed message')).value;
    assert.deepEqual(v.searches, ['failed message', 'redeliver']);
    assert.ok(v.read.some((n) => n.title === 'Redeliver'), JSON.stringify(v.read));
  });

  it('keeps an answer as a draft in the inbox, without what no note says; a note once approved', async () => {
    const said = page.getByRole('region', { name: 'Answer' });
    await said.getByRole('button', { name: 'Keep as a draft' }).click();
    await said.getByRole('button', { name: 'In your Inbox: open it' }).waitFor();
    const [it] = (await c.api('/api/ai-panel/inbox?show=open')).json.value;
    assert.equal(it.body.draft.body, '- It is sent again later. (N1)');
    assert.equal((await c.api(`/api/ai-panel/inbox/${it.id}/approve`, { method: 'POST', body: {} })).json.ok, true);
    const kept = (await c.api('/api/ai-panel/notes?kind=knowledge')).json.value.find((n) => n.title === 'what happens to a failed message?');
    assert.equal(kept.createdBy, 'assistant, approved by you');
  });

  it('shows the map, or what it needs, and the list again', async () => {
    await page.getByRole('button', { name: 'Map', exact: true }).click();
    await page.getByText('The map needs search by meaning').waitFor();
    await page.getByRole('button', { name: 'List', exact: true }).click();
    await page.getByLabel('Find notes', { exact: true }).fill('what happens to a failed message?');
  });

  it('stops the AI when the user stops, and says in its words why one gave no answer', async () => {
    writeFileSync(join(home, 'slow'), '');
    await page.getByRole('button', { name: 'Ask', exact: true }).click();
    for (let i = 0; i < 100 && !existsSync(join(home, 'pid')); i++) await page.waitForTimeout(50);
    const pid = Number(readFileSync(join(home, 'pid'), 'utf8'));
    await page.getByRole('button', { name: 'Stop', exact: true }).click();
    const runs = () => {
      try {
        process.kill(pid, 0);
        return true;
      } catch {
        return false;
      }
    };
    for (let i = 0; i < 60 && runs(); i++) await page.waitForTimeout(50);
    assert.equal(runs(), false, 'it goes on after Stop');
    rmSync(join(home, 'slow'));
    writeFileSync(join(home, 'answer.json'), JSON.stringify({ type: 'result', is_error: true, result: 'Please run /login' }));
    await page.getByRole('button', { name: 'Ask', exact: true }).click();
    await page.getByText('Claude Code gave no answer: Please run /login').waitFor();
    assert.deepEqual(page.errors ?? [], []);
  });

  it('says so, with no answer written, when no note bears on it', async () => {
    write([{ text: 'made up', sources: [] }], '', ['qqq xxx']);
    const v = (await ask('zzz qqq')).value;
    assert.deepEqual([v.sentences.length, v.read.length], [0, 0]);
  });
});
