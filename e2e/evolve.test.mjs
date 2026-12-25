// A skill improved from its tests. The AI program is a stand-in: an answer is good when the
// procedure it was given says CHECK FIRST, and the judge looks for that in the answer.
import assert from 'node:assert/strict';
import { after, before, describe, it } from 'node:test';
import { chmodSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { launchBrowser, startConduit, tempDir } from './lib/conduit.mjs';

let c, browser, page, home, id;
const call = async (method, path, body) => (await c.api('/api/ai-panel' + path, { method, body })).json;
const whole = async () => (await call('GET', `/evolve/${id}`)).value;
const ended = async () => {
  for (let i = 0; i < 300; i++) {
    const v = await whole();
    if (!v.run?.step) return v;
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error('it did not end');
};
const tests = () => page.getByRole('region', { name: 'Tests' });

before(async () => {
  home = tempDir('conduit-evolve-e2e');
  mkdirSync(join(home, 'bin'));
  writeFileSync(
    join(home, 'bin/stand-in.mjs'),
    `import { appendFileSync, existsSync, readFileSync } from 'node:fs';
const how = process.argv[process.argv.indexOf('--system-prompt') + 1], what = readFileSync(0, 'utf8');
appendFileSync(${JSON.stringify(join(home, 'log.jsonl'))}, JSON.stringify({ how: how.slice(0, 40), what, args: process.argv.slice(2).join(' ') }) + '\\n');
if (existsSync(${JSON.stringify(join(home, 'slow'))})) await new Promise((r) => setTimeout(r, 60000));
const says = (o) => console.log(JSON.stringify([{ type: 'result', is_error: false, structured_output: o }]));
if (how.startsWith('You are given a procedure')) says({ answer: what.includes('CHECK FIRST') ? 'I check first' : 'I restart it' });
else if (how.startsWith('Several answers')) {
  const marks = [];
  for (const [, n, a] of what.matchAll(/<answer number="(\\d+)">\\n([^]*?)\\n<\\/answer>/g)) marks.push({ answer: +n, point: 1, met: a.includes('check first'), why: a });
  says({ marks });
} else if (how.startsWith('You improve')) says({ text: '1. CHECK FIRST\\n2. Restart it', why: 'It now checks first.' });
else says({ tests: [{ ask: 'A suggested request', want: ['Checks first'] }] });
`,
  );
  writeFileSync(join(home, 'bin/claude'), `#!/bin/sh\nexec "${process.execPath}" "${home}/bin/stand-in.mjs" "$@"\n`);
  chmodSync(join(home, 'bin/claude'), 0o755);
  writeFileSync(join(home, '.profile'), `export PATH="${home}/bin:/usr/bin:/bin"\n`);
  c = await startConduit({ env: { HOME: home, SHELL: '/bin/sh' } });
  id = (await call('POST', '/agents/skills', { name: 'restarts', description: 'Pods that restart', body: '1. Restart it' })).value.id;
  browser = await launchBrowser();
  page = await c.page(browser, { tab: 'AI' });
  await page.getByRole('navigation', { name: 'AI panel' }).getByRole('button', { name: 'Skills' }).click();
  await page.getByRole('button', { name: /restarts/ }).first().click();
});
after(async () => {
  await browser?.close();
  await c?.stop();
});

describe('a skill improved from its tests', () => {
  it('starts only with enough tests the user took: one an assistant wrote waits', async () => {
    await tests().getByText('4 more tests to start.').waitFor();
    for (const n of [1, 2, 3]) {
      await tests().getByRole('button', { name: '+ Add a test' }).click();
      await tests().getByLabel('Request').last().fill(`Request number ${n}`);
      await tests().getByLabel('A good answer, one point a line').last().fill('Checks first');
      await tests().getByRole('button', { name: 'Add', exact: true }).click();
      await tests().getByText(`${n}. Request number ${n}`).waitFor();
    }
    const r = await c.mcp('skill_test_add', { skill: 'restarts', ask: 'Request number 4', want: 'Checks first' });
    assert.match(r.text, /waiting for the user/);
    await tests().getByText('1 more test to start; 1 suggested waits for your yes.').waitFor();
    assert.match((await call('POST', `/evolve/${id}/improve`)).error, /at least 4/);
    await tests().getByRole('button', { name: 'Use this test' }).click();
    await tests().getByText('Up to 24 turns of your Claude').waitFor();
  });

  it('compares the two on tests the rewriter never saw, and changes nothing by itself', async () => {
    await tests().getByRole('button', { name: 'Improve the skill' }).click();
    const box = tests().getByRole('region', { name: 'Last comparison' });
    await box.getByText('A better text is ready').waitFor();
    await box.getByText('Better: 4 of 4 points against 0 before').waitFor();
    assert.equal((await call('GET', '/agents/skills')).value[0].body, '1. Restart it');
    const log = readFileSync(join(home, 'log.jsonl'), 'utf8').trim().split('\n').map((l) => JSON.parse(l));
    const rewrites = log.filter((l) => l.how.startsWith('You improve'));
    assert.equal(rewrites.length, 1, 'nothing is left to mend after the first');
    assert.ok(/number 1/.test(rewrites[0].what) && /number 3/.test(rewrites[0].what) && !/number [24]/.test(rewrites[0].what), 'it was shown a test kept back');
    assert.ok(!log.some((l) => /Restart it/.test(l.args)), 'every program on the machine reads arguments');
    assert.ok(!log.filter((l) => l.how.startsWith('Several')).some((l) => /procedure|CHECK FIRST/.test(l.what)), 'the judge was told where an answer came from');
  });

  it('puts the new text in place when told to, and goes back', async () => {
    await tests().getByRole('button', { name: 'Use the new text' }).click();
    await tests().getByText('In use', { exact: true }).waitFor();
    await tests().getByText('Earlier texts (1)').click();
    assert.match((await call('GET', '/agents/skills')).value[0].body, /CHECK FIRST/);
    await tests().getByText(/^Until /).click();
    await tests().getByRole('button', { name: 'Go back to this text' }).click();
    await tests().getByText('Earlier texts (2)').waitFor();
    await tests().getByRole('button', { name: 'Use the new text' }).waitFor();
    assert.equal((await call('GET', '/agents/skills')).value[0].body, '1. Restart it');
  });

  it('suggests tests that wait, and stops when told to', async () => {
    await tests().getByRole('button', { name: 'Suggest tests' }).click();
    await tests().getByText('5. A suggested request').waitFor();
    assert.equal((await ended()).cases[4].on, false);
    writeFileSync(join(home, 'slow'), '');
    await tests().getByRole('button', { name: 'Improve the skill' }).click();
    await tests().getByText('Trying it as it is…').waitFor();
    assert.match((await call('POST', `/evolve/${id}/improve`)).error, /already/);
    await tests().getByRole('button', { name: 'Stop' }).click();
    await tests().getByRole('button', { name: 'Improve the skill' }).waitFor();
    rmSync(join(home, 'slow'));
    assert.equal((await whole()).run, null);
  });
});
