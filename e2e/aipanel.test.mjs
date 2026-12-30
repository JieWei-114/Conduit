// The AI panel: tasks the person and the assistant share (each sees the other's change at once),
// what the assistant may change by itself and what waits for the person, and the old to-do list
// carried over.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { launchBrowser, shot, startConduit, until } from './lib/conduit.mjs';

let c;
let browser;
let page;
before(async () => {
  // a to-do list an older Conduit left: it becomes tasks
  c = await startConduit({
    files: {
      'conduit-todo.json': JSON.stringify([
        { id: 'old-1', text: 'carried over from the old list', done: false, tags: ['legacy'], by: 'you', created: '2026-12-01T00:00:00Z', updated: '2026-12-01T00:00:00Z' },
      ]),
    },
  });
  browser = await launchBrowser();
  page = await c.page(browser, { tab: 'AI' });
});
after(async () => {
  await browser?.close();
  await c?.stop();
});

const panel = () => page.getByRole('tabpanel', { name: 'AI' });
const row = (title) => panel().locator('.task-row', { hasText: title });
const detail = () => panel().locator('.task-detail');
/** Wait for `what`; when it does not come, fail with what `around` showed instead. */
async function shows(what, around, timeout = 5000) {
  try {
    await what.waitFor({ timeout });
  } catch (e) {
    const seen = await around.innerText({ timeout: 1000 }).catch(() => '(nothing)');
    throw new Error(`${e.message.split('\n')[0]}\nIt showed:\n${seen.slice(0, 1500)}`);
  }
}

describe('Tasks', () => {
  // the panel opens on the overview
  before(() => nav('Tasks'));
  it('shows the old to-do list as tasks', async () => {
    await row('carried over from the old list').waitFor({ timeout: 5000 });
    assert.match(await row('carried over').textContent(), /#legacy/);
  });

  it('adds a task, and edits it field by field, each change kept', async () => {
    await panel().getByLabel('New task').fill('Fix the rollout');
    await panel().getByRole('button', { name: 'Add', exact: true }).first().click();
    await detail().getByLabel('Title').waitFor();
    assert.equal(await detail().getByLabel('Title').inputValue(), 'Fix the rollout');
    await detail().getByLabel('Priority').selectOption('3');
    await detail().getByLabel('Topic').fill('Deploy');
    await detail().getByLabel('Topic').press('Enter');
    await detail().getByLabel('Due').fill('2026-12-09');
    await detail().getByLabel('Details').fill('pods crash on start');
    await detail().getByLabel('New step').fill('read the events');
    await detail().getByLabel('New step').press('Enter');
    await detail().getByLabel('Tags').fill('k8s');
    await detail().getByLabel('Tags').press('Enter');
    await panel().locator('.tasks-group', { hasText: 'Deploy' }).locator('.task-row', { hasText: 'Fix the rollout' }).waitFor();
    const r = row('Fix the rollout');
    await r.locator('.prio-3').waitFor();
    // each change reaches the list as it is saved
    await shows(r.filter({ hasText: /0\/1 steps.*#k8s/s }), panel().locator('.tasks-list'));
    // its history, as it happened
    await detail().locator('summary', { hasText: 'History' }).click();
    const h = detail().locator('.task-history-list');
    await h.getByText(/added it/).waitFor();
    assert.match(await h.textContent(), /changed priority.*/s);
  });

  it('shows what the assistant adds at once, and keeps it to the rules', async () => {
    const add = await c.mcp('task_add', { title: 'Check the dashboard', topic: 'Deploy', priority: 4, steps: ['open grafana'] });
    assert.equal(add.error, false, add.text);
    await row('Check the dashboard').waitFor({ timeout: 5000 });
    await row('Check the dashboard').locator('.task-ai').waitFor();
    const id = add.json.task.ref;
    // closing needs to say how
    const bare = await c.mcp('task_update', { id, change: { status: 'done' } });
    assert.ok(bare.error && /resolution/.test(bare.text), bare.text);
    const done = await c.mcp('task_update', { id, change: { status: 'done', resolution: 'all green' } });
    assert.equal(done.json.task.status, 'done');
    // closed: it leaves the active list
    await row('Check the dashboard').waitFor({ state: 'detached', timeout: 5000 });
  });

  it('lets the person lock a task: the assistant’s change waits, the task stays as it is', async () => {
    await row('Fix the rollout').locator('.task-row-main').click();
    await shows(detail().getByLabel('The AI assistant may change it'), panel());
    await detail().getByLabel('The AI assistant may change it').uncheck();
    await row('Fix the rollout').getByText('locked').waitFor();
    const list = await c.mcp('task_list', { q: 'rollout' });
    const id = list.json.tasks[0].ref;
    const r = await c.mcp('task_update', { id, change: { title: 'Renamed by the assistant' } });
    assert.ok(r.json.proposed, r.text);
    assert.equal((await c.mcp('get', { id })).json.title, 'Fix the rollout');
    // nor may it unlock it
    const unlock = await c.mcp('task_update', { id, change: { aiMayEdit: true } });
    assert.ok(unlock.json.proposed, unlock.text);
    // deleting always waits for the person
    const del = await c.mcp('task_delete', { id });
    assert.ok(del.json.proposed, del.text);
    assert.ok((await c.mcp('get', { id })).json.title);
  });

  it('finds tasks by their words and by topic, and deletes history the person does not want', async () => {
    await panel().getByLabel('Find tasks').fill('crash');
    // the list follows the words typed, once typing pauses
    await page.waitForFunction(() => document.querySelectorAll('[aria-label="AI"] .task-row').length === 1);
    await row('Fix the rollout').waitFor();
    await panel().getByLabel('Find tasks').fill('');
    await panel().getByLabel('Show', { exact: true }).selectOption('all');
    await panel().getByLabel('Show topic').selectOption('Deploy');
    await row('Check the dashboard').waitFor();
    assert.equal(await row('carried over').count(), 0);
    await panel().getByLabel('Show topic').selectOption('');
    await panel().getByLabel('Show', { exact: true }).selectOption('active');
    await row('Fix the rollout').locator('.task-row-main').click();
    const h = detail().locator('.task-history-list');
    // open, whatever it was left as
    await detail().locator('details.task-history').evaluate((d) => (d.open = true));
    await h.waitFor();
    const before = await h.locator('li').count();
    await h.locator('li').first().getByRole('button', { name: 'Delete this entry' }).click();
    await page.waitForFunction((n) => document.querySelectorAll('.task-history-list li').length === n - 1, before);
    await shot(page, 'conduit-e2e-tasks');
    await page.getByRole('button', { name: 'Dark', exact: true }).click();
    await shot(page, 'conduit-e2e-tasks-dark');
    await page.getByRole('button', { name: 'Auto', exact: true }).click();
  });

  it('works on a phone: the list, then the task with a way back', async () => {
    await page.setViewportSize({ width: 390, height: 844 });
    await detail().getByRole('button', { name: '← Tasks' }).click();
    await row('Fix the rollout').waitFor();
    assert.equal(await detail().count(), 0);
    await row('Fix the rollout').locator('.task-row-main').click();
    await detail().getByLabel('Title').waitFor();
    const wide = await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth);
    assert.equal(wide, false, 'the page scrolls sideways');
    await shot(page, 'conduit-e2e-tasks-phone', { fullPage: true });
    await page.setViewportSize({ width: 1280, height: 800 });
    assert.deepEqual(page.errors, []);
  });
});

// on a phone the pages are one menu (the list would scroll sideways out of sight)
const nav = async (name) => {
  const menu = panel().getByRole('combobox', { name: 'AI page' });
  if (await menu.isVisible()) return menu.selectOption(name.toLowerCase());
  return panel().getByRole('navigation', { name: 'AI panel' }).getByRole('button', { name: new RegExp(`^${name}`) }).click();
};
const inboxItem = (text) => panel().locator('.inbox-item', { hasText: text });

describe('Inbox', () => {
  it('lets the assistant wait for an answer the person gives in the inbox', async () => {
    const s = await c.mcpSession({ client: 'Claude Code' });
    try {
      const ask = await s.call('ask', { title: 'Which environment first?', question: 'The fix is ready.', options: ['staging', 'production'], recommended: 0, blocking: true });
      assert.equal(ask.error, false, ask.text);
      const waiting = s.call('read_result', { id: ask.json.ref, wait_seconds: 30 });
      await nav('Inbox');
      const it = inboxItem('Which environment first?');
      await shows(it, panel());
      await it.getByText('waiting on you').waitFor();
      // the count's hidden words, past the edge of the panels' row, made every page wider than the window
      const size = page.viewportSize();
      await page.setViewportSize({ width: 1180, height: 860 });
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), 1180);
      await page.setViewportSize(size);
      // the recommended option comes picked; the person picks the other
      assert.equal(await it.getByRole('radio', { name: /staging/ }).isChecked(), true);
      await it.getByRole('radio', { name: /production/ }).check();
      await it.getByLabel('Your answer').fill('the incident is there');
      await it.getByRole('button', { name: 'Answer' }).click();
      const got = await waiting;
      assert.equal(got.error, false, got.text);
      assert.equal(got.json.status, 'answered');
      assert.match(JSON.stringify(got.json.answer), /production.*the incident is there/s);
      await it.waitFor({ state: 'detached' });
    } finally {
      await s.close();
    }
  });

  it('brings what the person answers in the inbox to the assistant with its next call', async () => {
    const s = await c.mcpSession({ client: 'Claude Code' });
    try {
      await s.call('briefing', {});
      const ask = await s.call('ask', { title: 'Which region first?', question: 'Both are ready.', options: ['ap-southeast-1', 'eu-west-1'], recommended: 0 });
      assert.equal(ask.error, false, ask.text);
      await nav('Inbox');
      const it = inboxItem('Which region first?');
      await shows(it, panel());
      await it.getByRole('radio', { name: /eu-west-1/ }).check();
      await it.getByRole('button', { name: 'Answer' }).click();
      await it.waitFor({ state: 'detached' });
      // the assistant went on with other work: the answer comes with its next call, once
      const next = await s.call('task_list', {});
      // named by its number in Notes (what ask gave), never by the inbox's id
      assert.match(next.all, new RegExp(`Meanwhile the user handled in Conduit's inbox:\\n- Question ${ask.json.ref} "Which region first\\?": answered: eu-west-1`), next.all);
      assert.doesNotMatch((await s.call('task_list', {})).all, /Meanwhile/);
    } finally {
      await s.close();
    }
  });

  it('applies a proposal only once the person approves it, as edited', async () => {
    // the locked task's rename from the Tasks tests waits here
    const it = inboxItem('Renamed by the assistant');
    await shows(it, panel());
    await it.getByRole('button', { name: 'Edit, then approve' }).click();
    // being edited, the proposed title is in a field, not the item's text
    const editing = panel().locator('.inbox-item', { has: page.getByLabel('Title, as you would have it') });
    await editing.getByLabel('Title, as you would have it').fill('Fix the rollout, renamed');
    await editing.getByRole('button', { name: 'Approve as edited' }).click();
    await editing.waitFor({ state: 'detached' });
    const t = (await c.mcp('task_list', { q: 'renamed' })).json.tasks;
    assert.equal(t[0]?.title, 'Fix the rollout, renamed');
    // the delete proposal: rejected, with why, and the task stays
    const del = panel().locator('.inbox-item', { hasText: /deleted/ }).first();
    await del.getByRole('button', { name: 'Reject…' }).click();
    await del.getByLabel('Why not (the assistant reads it)').fill('still needed');
    await del.getByRole('button', { name: /^Reject/ }).last().click();
    await del.waitFor({ state: 'detached' });
    assert.equal((await c.mcp('get', { id: t[0].ref })).json.title, 'Fix the rollout, renamed');
  });

  it('turns what the person keeps of a session review into knowledge, lessons and rules', async () => {
    const r = await c.mcp('session_review', {
      learned: ['The payment service reads PAYMENT_KEY at start'],
      mistakes: [{ what: 'Restarted pods before reading the events', why: 'assumed a transient failure', rule: 'Read the events before restarting anything' }],
      improvements: ['Ask which environment before preparing a deploy'],
    });
    assert.ok(r.json.proposed, r.text);
    const it = inboxItem('Session review');
    await shows(it, panel());
    // the person drops one, and keeps two
    await it.locator('.review-list li').nth(2).getByRole('checkbox').uncheck();
    await it.getByRole('button', { name: 'Keep 2' }).click();
    await it.waitFor({ state: 'detached' });
    const lessons = (await c.mcp('note_list', { kind: 'lesson', q: 'restarting' })).json.notes;
    assert.match(JSON.stringify(lessons), /Read the events before restarting anything/);
    assert.match(JSON.stringify((await c.mcp('note_list', { kind: 'knowledge', q: 'PAYMENT_KEY' })).json.notes), /reads PAYMENT_KEY/);
    assert.doesNotMatch(JSON.stringify((await c.api('/api/ai-panel/rules/instructions')).json), /Ask which environment/);
  });
});

describe('Many at once', () => {
  it('adds and changes tasks in one call, takes back its own proposals, and the person decides many together', async () => {
    const s = await c.mcpSession({ client: 'Claude Code' });
    try {
      // two tasks in one call, in the user's language, under a new topic
      const add = await s.call('task_add', { tasks: [{ title: '迁移 memory 到中文', topic: '迁移' }, { title: '检查 Inbox', topic: '迁移' }] });
      assert.equal(add.json?.done, 2, add.text);
      const [a] = add.json.items.map((x) => x.task.ref);
      // changed together; one that fails says why, the other is made
      const upd = await s.call('task_update', { changes: [{ id: a, change: { priority: 3 } }, { id: 'nope', change: { priority: 1 } }] });
      assert.deepEqual([upd.json?.done, upd.json?.failed], [1, 1], upd.text);
      assert.equal((await s.call('get', { id: a })).json.priority, 3);
      // its short number works wherever its id does: what the user says ("change T12")
      const short = add.json.items[0].task.ref;
      assert.match(short, /^T\d+$/);
      await s.call('task_update', { id: short, change: { priority: 4 } });
      assert.equal((await s.call('get', { id: short.toLowerCase() })).json.priority, 4);
      // adding it again in other words: refused, naming the one there
      const again = await s.call('task_add', { title: '迁移memory到中文', topic: '迁移' });
      assert.ok(again.error && again.text.includes(short), again.text);
      // a new topic's first summary is its version 1
      assert.equal((await s.call('summary_write', { scope: 'topic', name: '迁移', body: '开始迁移' })).json.version, 1);
      // three things learned, proposed; the assistant takes one back, the inbox says so
      const ids = [];
      for (const n of [1, 2, 3]) ids.push((await s.call('note_add', { title: `批量 knowledge ${n}`, kind: 'knowledge' })).json.proposed);
      const mine = (await s.call('inbox_list', {})).json.waiting.map((w) => w.id);
      assert.ok(ids.every((id) => mine.includes(id)), JSON.stringify(mine));
      const back = await s.call('inbox_withdraw', { ids: [ids[2], 'nope'], why: 'rewritten' });
      assert.equal(back.json.withdrawn, 1, back.text);
      // several in one call, and one still waiting changed where it waits
      const more = await s.call('note_add', { notes: [{ kind: 'lesson', title: '迁移顺序：先 task 再 notes' }, { kind: 'knowledge', title: '迁移完成后跑一次 briefing 检查' }] });
      assert.equal(more.json?.done, 2, more.text);
      const waiting = more.json.items[0].proposed;
      const amended = await s.call('note_update', { id: waiting, change: { body: '因为 notes 会引用 task 编号' } });
      assert.equal(amended.json?.proposal, waiting, amended.text);
      assert.equal((await c.api('/api/ai-panel/inbox')).json.value.find((x) => x.id === waiting).body.draft.body, '因为 notes 会引用 task 编号');
      await s.call('inbox_withdraw', { ids: [more.json.items[1].proposed] });
      // the person picks the other two and approves them together
      // ⌘K goes straight to it by its number
      await page.keyboard.press('Meta+k');
      await page.getByRole('dialog', { name: 'Go to' }).getByLabel('Go to').fill(short);
      await page.getByRole('dialog', { name: 'Go to' }).getByRole('option').first().getByText(short).waitFor();
      await page.keyboard.press('Enter');
      await panel().locator('.ref-chip', { hasText: short }).waitFor();
      // the number shows on the task's row, to say to the assistant
      await nav('Tasks');
      await panel().locator('.task-row', { hasText: '迁移 memory 到中文' }).locator('.ref-no', { hasText: short }).waitFor();
      await nav('Inbox');
      await shows(inboxItem('批量 knowledge 1'), panel());
      assert.equal(await inboxItem('批量 knowledge 3').count(), 0);
      for (const n of [1, 2]) await inboxItem(`批量 knowledge ${n}`).getByRole('checkbox', { name: /^Pick/ }).check();
      await panel().getByRole('group', { name: 'Decide many' }).getByRole('button', { name: 'Approve 2' }).click();
      await panel().getByText('Approved 2 of 2').waitFor();
      await inboxItem('批量 knowledge 1').waitFor({ state: 'detached' });
      assert.match(JSON.stringify((await s.call('note_list', { q: '批量' })).json), /批量 knowledge 2/);
      // the history says who took the third back, and why
      await panel().getByRole('group', { name: 'Show' }).getByRole('button', { name: 'Handled' }).click();
      await panel().getByText('Withdrawn by the assistant: rewritten').first().waitFor();
      await panel().getByRole('group', { name: 'Show' }).getByRole('button', { name: 'Waiting' }).click();
      // a setting's name is no secret; a password is, and it says which part without repeating it
      assert.ok((await s.call('note_add', { title: 'token: REQUEST_SIGNING.verify.requesters lists who may sign' })).json?.note);
      const pw = await s.call('note_add', { title: 'UAT login', body: 'user admin, password: hunter2x' });
      assert.ok(pw.error && /password/.test(pw.text) && !pw.text.includes('hunter2x'), pw.text);
    } finally {
      await s.close();
    }
  });
});

describe('Going through a long inbox', () => {
  it('finds by words, answers with the keyboard, and dismisses many questions at once', async () => {
    const s = await c.mcpSession({ client: 'triage' });
    try {
      for (const n of [1, 2, 3]) await s.call('ask', { title: `Triage question ${n}`, question: 'Which?', options: ['left', 'right'], recommended: 1 });
      await nav('Inbox');
      await shows(inboxItem('Triage question 1'), panel());
      // found by words; each card says the session it came from
      await panel().getByLabel('Find in the inbox').fill('triage question');
      await inboxItem('Triage question 2').locator('.inbox-from', { hasText: 'triage' }).waitFor();
      // the keyboard: j shows the first in focus, a answers it as recommended
      await panel().locator('.ai-page').focus();
      await page.keyboard.press('j');
      await panel().locator('.inbox-item.focused', { hasText: 'Triage question 1' }).waitFor();
      await page.keyboard.press('a');
      await inboxItem('Triage question 1').waitFor({ state: 'detached' });
      const first = (await c.api('/api/ai-panel/inbox?show=handled')).json.value.find((x) => x.title === 'Triage question 1');
      assert.deepEqual(first.answer.picked, ['right']);
      // the rest dismissed together
      const bar = panel().getByRole('group', { name: 'Decide many' });
      await bar.getByRole('checkbox').first().check();
      await bar.getByRole('button', { name: /^Dismiss \d+$/ }).click();
      await panel().getByText(/^Dismissed 2 of 2/).waitFor();
      await panel().getByLabel('Find in the inbox').fill('');
    } finally {
      await s.close();
    }
  });
});

describe('Notes by kind', () => {
  it('keeps each kind in its tab, adds to the tab shown with a topic picked there, filters, sorts, and hides one from the assistant', async () => {
    for (const [title, topic] of [['Billing retries are idempotent', 'Billing filter'], ['Billing uses the ledger', 'Billing filter'], ['Search is rebuilt nightly', 'Search filter']]) {
      const r = await c.api('/api/ai-panel/notes', { method: 'POST', body: { kind: 'knowledge', title, topic } });
      assert.equal(r.json.ok, true, r.text);
    }
    await nav('Notes');
    const tabs = panel().getByRole('tablist', { name: 'Kind' });
    await tabs.getByRole('tab', { name: /^Knowledge/ }).click();
    await panel().getByLabel('Show topic').selectOption('Billing filter');
    await row('Billing uses the ledger').waitFor();
    await row('Search is rebuilt nightly').waitFor({ state: 'detached' });
    // added in the tab shown, with the topic shown already filled in
    assert.equal(await panel().getByLabel('Its topic').inputValue(), 'Billing filter');
    await panel().getByLabel('New knowledge').fill('Billing closes at midnight UTC');
    await panel().getByRole('button', { name: 'Add', exact: true }).click();
    await row('Billing closes at midnight UTC').waitFor();
    const kept = (await c.api('/api/ai-panel/notes?kind=knowledge&topic=Billing%20filter')).json.value;
    assert.equal(kept.length, 3);
    await panel().getByLabel('Sort').selectOption('title');
    await until(async () => (await panel().locator('.task-row .task-row-title').first().textContent()).includes('Billing closes'));
    // hidden from the assistant: there for the person, not for it
    await row('Billing uses the ledger').locator('.task-row-main').click();
    await detail().getByLabel('Hide it from the AI assistant').check();
    await row('Billing uses the ledger').getByText('hidden from AI').waitFor();
    const seen = JSON.stringify((await c.mcp('note_list', { q: 'Billing' })).json);
    assert.doesNotMatch(seen, /Billing uses the ledger/);
    assert.match(seen, /Billing closes at midnight UTC/);
    // a lesson goes in its own tab
    await tabs.getByRole('tab', { name: /^Lessons/ }).click();
    await panel().getByLabel('New lesson').fill('Check the ledger before refunding');
    await panel().getByRole('button', { name: 'Add', exact: true }).click();
    await row('Check the ledger before refunding').waitFor();
    assert.equal((await c.api('/api/ai-panel/notes?kind=lesson&q=ledger')).json.value[0].kind, 'lesson');
    await panel().getByLabel('Show topic').selectOption('');
    await panel().getByLabel('Sort').selectOption('newest');
  });

  it('keeps search by meaning off, and its model not downloaded, until the user turns it on', async (t) => {
    const m = (await c.api('/api/ai-panel/notes/meaning')).json.value;
    assert.deepEqual([m.state, m.got], ['off', 0]);
    assert.deepEqual((await c.api('/api/ai-panel/notes/near?q=ledger')).json.value, []);
    assert.equal((await c.mcp('note_list', { q: 'ledger' })).json.near, undefined);
    assert.equal(existsSync(join(c.dir, 'models')), false);
    // offered where this Mac can run it, with what it costs
    if (!m.supported) return t.skip('NOT VERIFIED: the offer (this Mac cannot run the model)');
    await panel().getByLabel('Find notes').fill('nothing says this');
    assert.match(await panel().locator('.notes-meaning-offer').textContent(), /Downloads a \d+ MB model once/);
    await panel().getByLabel('Find notes').fill('');
    assert.equal(await panel().locator('.notes-meaning, .notes-meaning-offer').count(), 0);
  });

  it('lists a topic where it has something: Notes for one with notes only, not Tasks; and manages it there', async () => {
    await c.api('/api/ai-panel/notes', { method: 'POST', body: { kind: 'knowledge', title: 'Prod has 18 shards', topic: 'Only knowledge here' } });
    await nav('Tasks');
    assert.equal(await panel().getByLabel('Show topic').locator('option', { hasText: 'Only knowledge here' }).count(), 0, 'no tasks: not a Tasks topic');
    await nav('Notes');
    await panel().getByRole('tablist', { name: 'Kind' }).getByRole('tab', { name: /^Knowledge/ }).click();
    await panel().getByLabel('Show topic').selectOption('Only knowledge here');
    await row('Prod has 18 shards').waitFor();
    // renamed from Notes, as from Tasks
    await panel().getByRole('button', { name: 'Rename or merge' }).click();
    await panel().getByLabel("Topic's new name").fill('Shards');
    await panel().getByRole('button', { name: 'Rename', exact: true }).click();
    await until(async () => (await panel().getByLabel('Show topic').inputValue()) === 'Shards');
    await row('Prod has 18 shards').waitFor();
    await panel().getByLabel('Show topic').selectOption('');
  });

  it('shows what is written in Markdown formatted, edits it as text, and keeps HTML as text', async () => {
    const md = '## 双跑期间\n\n- **Loss Rebate**：每日对账\n1. claim\n2. 写 record\n\n| 时期 | 做法 |\n|---|---|\n| 双跑 | claim + unique index |\n\n<img src=x onerror=alert(1)>';
    await c.api('/api/ai-panel/notes', { method: 'POST', body: { kind: 'note', title: 'Formatted plan', body: md } });
    await nav('Notes');
    await panel().getByRole('tablist', { name: 'Kind' }).getByRole('tab', { name: /^Notes/ }).click();
    await row('Formatted plan').locator('.task-row-main').click();
    const view = detail().locator('.md-view');
    await view.locator('h2', { hasText: '双跑期间' }).waitFor();
    await view.locator('strong', { hasText: 'Loss Rebate' }).waitFor();
    await view.locator('ol li').nth(1).waitFor();
    await view.locator('table td', { hasText: 'claim + unique index' }).waitFor();
    assert.equal(await view.locator('img').count(), 0, 'HTML is not rendered');
    await view.getByText('<img src=x onerror=alert(1)>').waitFor();
    // edited as text, saved on leaving, shown formatted again
    await detail().getByRole('button', { name: 'Edit the note' }).click();
    const field = detail().locator('#note-body');
    assert.match(await field.inputValue(), /^## 双跑期间/);
    await field.fill('### Done\n\nAll moved.');
    await field.blur();
    await detail().locator('.md-view h3', { hasText: 'Done' }).waitFor();
    assert.equal((await c.mcp('note_list', { q: 'Formatted plan' })).json.notes[0].summary, '### Done');
  });

  it('shows every long text formatted the same way: a task, a skill, the instructions', async () => {
    const t = (await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'Formatted everywhere', status: 'blocked', blockedReason: 'Waits for **SRE**', resolution: '1. rolled back\n2. verified' } })).json.value;
    assert.ok(t, 'made');
    await nav('Tasks');
    await panel().getByLabel('Show', { exact: true }).selectOption('all');
    await row('Formatted everywhere').locator('.task-row-main').click();
    await detail().locator('.md-view strong', { hasText: 'SRE' }).waitFor();
    await detail().locator('.md-view ol li', { hasText: 'verified' }).waitFor();
    await panel().getByLabel('Show', { exact: true }).selectOption('active');
    const sk = (await c.api('/api/ai-panel/agents/skills', { method: 'POST', body: { name: 'format-check', description: 'x', body: '## Steps\n\n- read the `events`' } })).json.value;
    await nav('Skills');
    await panel().locator('.task-row', { hasText: 'format-check' }).locator('.task-row-main').click();
    await panel().locator('.md-view h2', { hasText: 'Steps' }).waitFor();
    await panel().locator('.md-view code', { hasText: 'events' }).waitFor();
    assert.ok(sk.id);
    await c.api('/api/ai-panel/rules/instructions', { method: 'POST', body: { scope: 'global', name: '', body: '- **Always** answer in Chinese' } });
    await nav('Rules');
    await panel().locator('.md-view li strong', { hasText: 'Always' }).waitFor();
    await panel().getByRole('button', { name: 'Edit instructions' }).click();
    assert.match(await panel().getByLabel('Instructions', { exact: true }).inputValue(), /\*\*Always\*\*/);
    await panel().getByLabel('Instructions', { exact: true }).blur();
  });

  it('lists questions open first and answered after, in one list', async () => {
    const s = await c.mcpSession({ client: 'Claude Code' });
    try {
      const a = (await s.call('ask', { title: 'Which shard holds the jackpot?', question: '-', open: true, topic: 'Questions list' })).json.ref;
      await s.call('ask', { title: 'Who owns r2 cleanup?', question: '-', open: true, topic: 'Questions list' });
      await s.call('note_update', { id: a, change: { answer: 'shard 7' } });
      await nav('Notes');
      await panel().getByRole('tablist', { name: 'Kind' }).getByRole('tab', { name: /^Questions/ }).click();
      await panel().getByLabel('Show topic').selectOption('Questions list');
      await panel().getByText('Open · 1').waitFor();
      await panel().getByText('Answered · 1').waitFor();
      const titles = await panel().locator('.task-row .task-row-title').allTextContents();
      assert.ok(titles[0].includes('Who owns r2') && titles[1].includes('Which shard'), titles.join(' | '));
      await panel().getByLabel('Show topic').selectOption('');
    } finally {
      await s.close();
    }
  });
});

describe('Notes', () => {
  it('lets the assistant note things down and write down a question, says in the briefing how many are open, and takes its answer', async () => {
    const s = await c.mcpSession({ client: 'Claude Code' });
    try {
      const a = await s.call('note_add', { notes: [{ title: 'UAT resets every Monday', topic: 'Notes check' }] });
      assert.equal(a.json.done, 1, a.text);
      const [note] = a.json.items.map((x) => x.note);
      const q = (await s.call('ask', { title: 'Why does the pod restart at 03:00?', question: 'Only the public binary.', open: true, topic: 'Notes check' })).json;
      assert.equal((await s.call('get', { id: q.ref })).json.status, 'open');
      const again = await s.call('note_add', { title: 'uat resets every monday.', topic: 'Notes check' });
      assert.ok(again.error && again.text.includes(note.ref), again.text);
      const b = (await s.call('briefing', { topic: 'Notes check' })).json;
      // questions counted once: how many open, how many closed
      assert.deepEqual(b.notes.thisTopic.question, { open: 1 });
      assert.equal(b.notes.thisTopic.note, 1);
      assert.match(b.notes.how, /note_list/);
      const open = (await s.call('note_list', { kind: 'question', status: 'open', topic: 'Notes check' })).json.notes;
      assert.deepEqual(open.map((n) => n.ref), [q.ref]);
      const u = (await s.call('note_update', { id: q.ref, change: { answer: 'The backup cron: it takes the memory' } })).json;
      assert.equal(u.note.status, 'answered');
      assert.deepEqual((await s.call('briefing', { topic: 'Notes check' })).json.notes.thisTopic.question, { closed: 1 });
      assert.equal((await s.call('get', { id: q.ref.toLowerCase() })).json.answeredBy, 'assistant');
    } finally {
      await s.close();
    }
  });

  it('adds a question in the panel, counts it in the nav, moves it under Answered once answered, and opens it again', async () => {
    await nav('Notes');
    await panel().getByRole('tablist', { name: 'Kind' }).getByRole('tab', { name: /^Questions/ }).click();
    await panel().getByLabel('New question').fill('Which region does UAT run in?');
    await panel().getByRole('button', { name: 'Add', exact: true }).click();
    await detail().locator('#note-answer').waitFor();
    await panel().getByRole('navigation', { name: 'AI panel' }).getByLabel(/open questions/).waitFor();
    const it = row('Which region does UAT run in?');
    await it.waitFor();
    await detail().locator('#note-answer').fill('ap-southeast-1');
    await detail().locator('#note-answer').blur();
    // answered: still in the list, below the open ones
    await panel().locator('.task-row.note-done', { hasText: 'Which region does UAT run in?' }).waitFor();
    await detail().getByText('Answered', { exact: true }).waitFor();
    await detail().getByRole('button', { name: 'Open again' }).click();
    await panel().locator('.task-row.note-done', { hasText: 'Which region does UAT run in?' }).waitFor({ state: 'detached' });
    // its answer kept as a draft, shown formatted
    await detail().locator('.md-view', { hasText: 'ap-southeast-1' }).waitFor();
    await detail().getByRole('button', { name: 'Mark answered' }).click();
    await panel().locator('.task-row.note-done', { hasText: 'Which region does UAT run in?' }).waitFor();
  });
});

describe('One place for questions, one get, topics merged', () => {
  it('keeps every question in Notes: one asked of the person waits in the inbox, answered on either side', async () => {
    const s = await c.mcpSession({ client: 'Claude Code' });
    try {
      const asked = (await s.call('ask', { title: 'Keep the old index?', question: 'It is 2 GB.', options: ['keep', 'drop'], topic: 'Questions check' })).json;
      assert.match(asked.ref, /^N\d+$/);
      const open = (await s.call('ask', { title: 'Why is p99 higher on Mondays?', question: 'Only on prod.', open: true, topic: 'Questions check' })).json;
      const inbox = (await c.api('/api/ai-panel/inbox')).json.value;
      assert.ok(inbox.some((i) => i.title === 'Keep the old index?'), 'asked of the person: in the inbox');
      assert.ok(!inbox.some((i) => i.title === 'Why is p99 higher on Mondays?'), 'nobody can answer it yet: not in the inbox');
      assert.equal((await s.call('read_result', { id: open.ref })).json.status, 'open');
      // answered in Notes: it waits in the inbox no longer, and the assistant reads the answer
      await nav('Notes');
      await panel().getByRole('tablist', { name: 'Kind' }).getByRole('tab', { name: /^Questions/ }).click();
      await row('Keep the old index?').locator('.task-row-main').click();
      await detail().getByText(/it waits in the inbox/).waitFor();
      await detail().locator('#note-answer').fill('drop it after the backup');
      await detail().locator('#note-answer').blur();
      await detail().getByText(/it waits in the inbox/).waitFor({ state: 'detached' });
      const r = (await s.call('read_result', { id: asked.ref })).json;
      assert.deepEqual([r.status, r.answer, r.answeredBy], ['answered', 'drop it after the backup', 'you']);
      assert.ok(!(await c.api('/api/ai-panel/inbox')).json.value.some((i) => i.title === 'Keep the old index?'));
      // get reads any number
      assert.equal((await s.call('get', { id: asked.ref })).json.answer, 'drop it after the backup');
      assert.ok((await s.call('get', { id: 'X9' })).error);
    } finally {
      await s.close();
    }
  });

  it('merges a topic into another from the task list, taking its notes along', async () => {
    await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'Merge me', topic: 'Merge from' } });
    await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'Stay here', topic: 'Merge into' } });
    await c.api('/api/ai-panel/notes', { method: 'POST', body: { kind: 'knowledge', title: 'Knowledge of the old topic', topic: 'Merge from' } });
    await nav('Tasks');
    await panel().getByLabel('Show', { exact: true }).selectOption('active');
    await panel().getByLabel('Show topic').selectOption('Merge from');
    await panel().getByRole('button', { name: 'Rename or merge' }).click();
    await panel().getByLabel("Topic's new name").fill('merge into');
    await panel().getByRole('button', { name: 'Rename', exact: true }).click();
    await panel().getByRole('button', { name: 'Merge into merge into' }).click();
    await until(async () => (await panel().getByLabel('Show topic').inputValue()) === 'Merge into');
    await row('Merge me').waitFor();
    await row('Stay here').waitFor();
    const m = (await c.api('/api/ai-panel/notes?topic=Merge%20into')).json.value;
    assert.deepEqual(m.map((x) => x.title), ['Knowledge of the old topic']);
    await panel().getByLabel('Show topic').selectOption('');
  });

  it('says on the overview when the assistant can read nothing', async () => {
    await nav('Overview');
    await panel().getByText(/The AI assistant can read nothing yet/).waitFor();
  });
});

describe('Picking up where a session left off', () => {
  it('keeps a handoff as the work goes, names the next step, and gives a new session what it needs to go on', async () => {
    const one = await c.mcpSession({ client: 'Claude Code' });
    let ref;
    try {
      ref = (await one.call('task_add', { title: 'Move the Loss Rebate consumer', topic: 'Handoff check' })).json.task.ref;
      await one.call('task_update', { id: ref, change: { status: 'in_progress' } });
      const h = await one.call('task_update', { id: ref, change: { handoff: '## Done\n- consumer written\n\n**Next:** run it on UAT lane 2\n\nBranch: `loss-rebate`' } });
      assert.deepEqual(h.json.task.saved, ['handoff']);
    } finally {
      await one.close();
    }
    // a new session: the briefing names the next step; the task gives the handoff and what was done
    const two = await c.mcpSession({ client: 'Claude Code' });
    try {
      const b = (await two.call('briefing', {})).json;
      const line = b.tasks.inProgress.find((t) => t.ref === ref);
      // the step itself, without its "Next:" label
      assert.equal(line.next, 'run it on UAT lane 2');
      const t = (await two.call('get', { id: ref, with: ['lastWork'] })).json;
      assert.match(t.handoff, /run it on UAT lane 2/);
      assert.ok(t.lastWork.length >= 2 && t.lastWork.every((w) => w.by === 'Claude Code 1'), JSON.stringify(t.lastWork));
      // the first session closed without wrapping up: Conduit noted where it stopped
      assert.equal(t.handoffLog[0].kind, 'interrupted', JSON.stringify(t.handoffLog));
      assert.match(t.handoffLog[0].text, /^Interrupted at .* \(the connection closed\) while task_update/);
      // what is no longer sent unless asked for
      const lean = (await two.call('get', { id: ref })).json;
      assert.equal(lean.lastWork, undefined);
      assert.equal(lean.related, undefined);
      const p = await two.rpc('prompts/get', { name: 'continue', arguments: { task: ref } });
      assert.match(p.msg.result.messages[0].content.text, new RegExp(`Pick up ${ref}`));
      const any = await two.rpc('prompts/get', { name: 'continue' });
      assert.match(any.msg.result.messages[0].content.text, /ask which to continue/);
    } finally {
      await two.close();
    }
    // the person sees it formatted, and the next step on the row
    await nav('Tasks');
    await row('Move the Loss Rebate consumer').getByText('next: run it on UAT lane 2').waitFor();
    await row('Move the Loss Rebate consumer').locator('.task-row-main').click();
    await detail().locator('.md-view strong', { hasText: 'Next:' }).waitFor();
    await detail().getByText(/handoff by AI/).waitFor();
  });

  it('names a task that needs a look: to the assistant once a session, in Overview, and on the task, until "still on it"', async () => {
    const ref = (await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'Renew the UAT certificate', due: '2020-01-01' } })).json.value.ref;
    const s = await c.mcpSession({ client: 'Claude Code' });
    try {
      const b = (await s.call('briefing', {})).json;
      assert.ok(b.needsALook.tasks.some((t) => t.ref === ref && /overdue since 2020-01-01/.test(t.why)), JSON.stringify(b.needsALook));
      // told in the briefing: not again with the next answers of this session
      const next = await s.call('note_list', {});
      assert.ok(!next.all.includes('Renew the UAT certificate'), 'told once a session');
      assert.equal((await s.call('briefing', { again: true })).json.needsALook, undefined, 'nor when the briefing is read again');
    } finally {
      await s.close();
    }
    // a session that did not read the briefing hears of it with an answer, once
    const t = await c.mcpSession({ client: 'Claude Code' });
    try {
      const first = await t.call('note_list', {});
      assert.match(first.all, new RegExp(`Tasks that need a look[\\s\\S]*${ref} "Renew the UAT certificate": overdue`));
      assert.ok(!(await t.call('note_list', {})).all.includes('Renew the UAT certificate'));
    } finally {
      await t.close();
    }
    await nav('Overview');
    const look = panel().getByRole('region', { name: 'What to do first' });
    await look.getByText('Renew the UAT certificate').waitFor();
    await look.locator('li', { hasText: 'Renew the UAT certificate' }).getByRole('button', { name: 'Open', exact: true }).click();
    await detail().getByText(/Needs a look: overdue since 2020-01-01/).waitFor();
    await detail().locator('.task-look').getByRole('button', { name: 'Still on it' }).click();
    await detail().locator('.task-look').waitFor({ state: 'detached' });
    const task = (await c.api('/api/ai-panel/tasks?q=Renew')).json.value[0];
    assert.match(task.snoozeUntil, /^\d{4}-\d{2}-\d{2}$/);
    const after = (await c.api('/api/ai-panel/tasks/attention')).json.value;
    assert.ok(!after.some((a) => a.task.ref === ref), 'put off for 3 days');
  });

  it('tidies: names notes that say the same, and merges them in Notes with a click', async () => {
    for (const title of ['Zeta queue retries thrice', 'zeta queue retries thrice.']) await c.api('/api/ai-panel/notes', { method: 'POST', body: { kind: 'knowledge', title, body: title } });
    const s = await c.mcpSession({ client: 'Claude Code' });
    try {
      const t = (await s.rpc('prompts/get', { name: 'tidy' })).msg.result.messages[0].content.text;
      assert.match(t, /N\d+ "Zeta queue retries thrice", N\d+ "zeta queue retries thrice\." \(knowledge\)/);
      assert.match(t, /no handoff/);
    } finally {
      await s.close();
    }
    await nav('Notes');
    await panel().getByRole('tablist', { name: 'Kind' }).getByRole('tab', { name: /^Knowledge/ }).click();
    await panel().getByText(/may say the same thing/).waitFor();
    await panel().getByRole('button', { name: 'Review' }).click();
    const group = panel().locator('.notes-dups .notes-dup-list li', { hasText: 'Zeta queue retries thrice' });
    // nothing merges until the user ticks what goes into the note kept
    const go = group.getByRole('button', { name: /^(Merge|Tick)/ });
    assert.ok(await go.isDisabled(), 'nothing ticked, nothing to merge');
    const first = (await c.api('/api/ai-panel/notes?q=zeta')).json.value.find((n) => n.title === 'Zeta queue retries thrice');
    await group.getByRole('checkbox', { name: `Merge ${first.ref}` }).check();
    await group.getByRole('button', { name: /^Merge 1 into N\d+/ }).click();
    await group.waitFor({ state: 'detached' });
    const left = (await c.api('/api/ai-panel/notes?q=zeta')).json.value;
    assert.equal(left.length, 1);
    assert.match(left[0].body, /Zeta queue retries thrice/);
    // and taken back: the merged note returns with its number
    await panel().getByRole('button', { name: /^Merged recently/ }).click();
    await panel().locator('.notes-merged li', { hasText: first.ref }).getByRole('button', { name: 'Undo' }).click();
    await panel().getByRole('status').filter({ hasText: `${first.ref} is back` }).waitFor();
    const back = (await c.api('/api/ai-panel/notes?q=zeta')).json.value;
    assert.equal(back.length, 2);
    assert.ok(back.some((n) => n.ref === first.ref && n.body === 'Zeta queue retries thrice'));
    assert.ok(back.every((n) => !/\*\*/.test(n.body)), 'the merged text came out of the kept note');
  });
});

describe('Carrying on across sessions, reading and writing a part at a time', () => {
  it('lets sessions add to one handoff at once, notes where one was cut off, and shows the log', async () => {
    const t = (await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'Wire the claim consumer', topic: 'Carry on' } })).json.value;
    await c.api(`/api/ai-panel/tasks/${t.id}`, { method: 'PATCH', body: { status: 'in_progress', handoff: 'Done: schema\nNext: wire the consumer' } });
    const a = await c.mcpSession({ client: 'Claude Code' });
    const b = await c.mcpSession({ client: 'Claude Code' });
    try {
      // both pick it up, then each adds its lines at the same time
      for (const s of [a, b]) assert.equal((await s.call('briefing', { task: t.ref })).json.task.ref, t.ref);
      const adds = [];
      for (let i = 0; i < 6; i++) {
        adds.push(a.call('task_update', { change: { handoffAdd: `A step ${i}` } }));
        adds.push(b.call('task_update', { change: { handoffAdd: `B step ${i}` } }));
      }
      const done = await Promise.all(adds);
      assert.ok(done.every((r) => !r.error), done.map((r) => r.text).join('\n'));
      const whole = (await a.call('get', { section: 'handoff' })).json;
      assert.equal(whole.handoff, 'Done: schema\nNext: wire the consumer', 'the whole text is left as it was');
      for (const w of ['A', 'B']) for (let i = 0; i < 6; i++) assert.ok(whole.handoffLog.some((l) => l.text === `${w} step ${i}`), `${w} step ${i} lost`);
      // a line naming the next step makes it the task's
      const r = await a.call('task_update', { change: { handoffAdd: 'Done: consumer wired. Next: run it on lane 2' } });
      assert.equal(r.json.task.next, 'run it on lane 2');
      // one wraps up; the other is cut off
      await b.call('summary_write', { scope: 'topic', name: 'Carry on', body: 'Consumer wired.' });
      await b.call('session_review', { learned: ['The claim consumer reads lane 2 first'] });
    } finally {
      await a.close();
      await b.close();
    }
    const log = (await c.api(`/api/ai-panel/tasks/${t.id}/handoffs`)).json.value;
    assert.equal(log.filter((l) => l.kind === 'interrupted').length, 1, JSON.stringify(log.slice(0, 3)));
    assert.match(log[0].text, /\(the connection closed\) while task_update/);
    // the person sees the log under the handoff, the latest first, the rest on asking
    await nav('Tasks');
    await row('Wire the claim consumer').getByText('next: run it on lane 2').waitFor();
    await row('Wire the claim consumer').locator('.task-row-main').click();
    const list = detail().getByRole('list', { name: 'Handoff log' });
    await list.locator('li').first().getByText('Cut off').waitFor();
    assert.equal(await list.locator('li').count(), 5);
    await detail().getByRole('button', { name: `Show all ${log.length} lines` }).click();
    await page.waitForFunction((n) => document.querySelectorAll('[aria-label="Handoff log"] li').length === n, log.length);
    await page.getByRole('button', { name: 'Dark', exact: true }).click();
    await shot(page, 'conduit-e2e-handoff-log-dark');
    await page.getByRole('button', { name: 'Auto', exact: true }).click();
    await page.setViewportSize({ width: 390, height: 844 });
    await list.waitFor();
    const wide = await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth);
    assert.equal(wide, false, 'the log scrolls sideways on a phone');
    await shot(page, 'conduit-e2e-handoff-log-phone', { fullPage: true });
    await detail().getByRole('button', { name: '← Tasks' }).click();
    await page.setViewportSize({ width: 1280, height: 800 });
    // Sessions says the task each was on, and its detail opens it in Tasks
    await nav('Sessions');
    const on = panel().locator('.session-on', { hasText: `On ${t.ref} Wire the claim consumer` });
    await on.first().waitFor();
    assert.equal(await on.count(), 2, 'both sessions were on it');
    await on.first().click();
    await detail().getByRole('button', { name: `${t.ref} Wire the claim consumer` }).click();
    await detail().getByRole('list', { name: 'Handoff log' }).waitFor();
    assert.deepEqual(page.errors, []);
  });

  it('keeps the task a session is on: later calls default to it and to its topic', async () => {
    const t = (await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'Measure the briefing', topic: 'Token diet' } })).json.value;
    const s = await c.mcpSession({ client: 'Claude Code' });
    try {
      const none = await s.call('task_update', { change: { handoffAdd: 'x' } });
      assert.ok(none.error && /this session is on none yet/.test(none.text), none.text);
      await s.call('task_update', { id: t.ref, change: { status: 'in_progress' } });
      const g = (await s.call('get', {})).json;
      assert.equal(g.ref, t.ref, 'get without an id: the task started');
      const u = await s.call('task_update', { change: { handoffAdd: 'Measured. Next: compare' } });
      assert.equal(u.json.task.ref, t.ref);
      const added = (await s.call('task_add', { title: 'Trim the rules' })).json.task;
      assert.equal(added.topic, 'Token diet', 'a task added goes in the topic it is on');
      // a briefing on another topic lets the task go
      await s.call('briefing', { topic: 'Elsewhere' });
      const gone = await s.call('get', {});
      assert.ok(gone.error, gone.text);
      const sessions = (await c.api('/api/ai-panel/sessions')).json.value;
      assert.ok(sessions.some((x) => !x.endedAt && x.topic === 'Elsewhere'));
    } finally {
      await s.close();
    }
  });

  it('reads a task or a note in outline or by section, and changes one section of a note', async () => {
    const body = '## 背景\n支付回调会重试三次。\n\n## Decisions\nRetries: 5.\n\n## Run\nfirst\n\n## Run\nsecond';
    const n = (await c.api('/api/ai-panel/notes', { method: 'POST', body: { kind: 'note', title: 'Claim callback runbook', body } })).json.value;
    const t = (await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'Claim callback', details: '## Goal\nRetry less.\n\n## Plan\nBack off.' } })).json.value;
    const s = await c.mcpSession({ client: 'Claude Code' });
    try {
      const o = (await s.call('get', { id: n.ref, part: 'outline' })).json;
      assert.deepEqual(o.body.headings, ['## 背景', '## Decisions', '## Run', '## Run']);
      assert.equal(o.body.summary, '支付回调会重试三次。');
      assert.ok(!JSON.stringify(o).includes('first'), 'no text in an outline');
      const sec = (await s.call('get', { id: n.ref, section: '背景' })).json;
      assert.equal(sec.text, '支付回调会重试三次。');
      const dup = await s.call('get', { id: n.ref, section: 'Run' });
      assert.ok(dup.error && /2 sections are headed "Run"/.test(dup.text), dup.text);
      assert.equal((await s.call('get', { id: n.ref, section: 'Run', nth: 2 })).json.text, 'second');
      const missing = await s.call('note_update', { id: n.ref, section: 'Rollout', text: 'x' });
      assert.ok(missing.error && /no section headed "Rollout"; its headings: ## 背景, ## Decisions/.test(missing.text), missing.text);
      const ch = await s.call('note_update', { id: n.ref, section: 'Decisions', text: 'Retries: 3.' });
      assert.equal(ch.error, false, ch.text);
      assert.deepEqual(ch.json.saved, ['section Decisions']);
      await s.call('note_update', { id: n.ref, section: '背景', append: '日志在 SLS。' });
      await s.call('note_update', { id: n.ref, append: '## Later\nMore.' });
      const after = (await c.api(`/api/ai-panel/notes/${n.id}`)).json.value.body;
      assert.equal(after, '## 背景\n支付回调会重试三次。\n\n日志在 SLS。\n\n## Decisions\nRetries: 3.\n\n## Run\nfirst\n\n## Run\nsecond\n\n## Later\nMore.');
      const to = (await s.call('get', { id: t.ref, part: 'outline' })).json;
      assert.deepEqual(to.details.headings, ['## Goal', '## Plan']);
      assert.equal((await s.call('get', { id: t.ref, section: 'Plan' })).json.text, 'Back off.');
      const bad = await s.call('get', { id: t.ref, with: ['everything'] });
      assert.ok(bad.error && /with takes related, lastWork/.test(bad.text), bad.text);
    } finally {
      await s.close();
    }
  });
});

describe('Lean answers', () => {
  it('gives the full rules once a session, how many notes there are rather than the notes, and writes back only what is new', async () => {
    const s = await c.mcpSession({ client: 'Claude Code' });
    try {
      await c.api('/api/ai-panel/notes', { method: 'POST', body: { kind: 'knowledge', title: 'Lean check knowledge', body: 'say it once' } });
      const first = (await s.call('briefing', {})).json;
      assert.match(first.rules, /deploy_prepare/);
      assert.ok(first.notes.knowledge >= 1, JSON.stringify(first.notes));
      assert.doesNotMatch(JSON.stringify(first), /Lean check knowledge/, 'counted, not given');
      // once a conversation (its key, passed back); a later briefing leaves out what says
      // nothing, and each `how` it gave
      assert.match(first.chat, /^C\d+$/);
      const later = (await s.call('briefing', { chat: first.chat })).json;
      assert.equal(later.rules, undefined, 'once a session');
      assert.doesNotMatch(JSON.stringify(later), /null|\[\]|"how"/, JSON.stringify(later));
      const t = (await s.call('task_add', { title: 'Lean check task', details: 'a long text '.repeat(40) })).json.task;
      assert.deepEqual(t.saved, ['details']);
      assert.equal(t.details, undefined, 'the text written is not sent back');
      const u = (await s.call('task_update', { id: t.ref, change: { tags: ['Lean', 'lean'], priority: 2 } })).json.task;
      assert.deepEqual([u.priority, u.tags], [2, ['lean']], 'the values as kept');
      const line = (await s.call('task_list', { q: 'Lean check task' })).json.tasks[0];
      assert.equal(line.id, undefined);
      assert.equal(line.ref, t.ref);
    } finally {
      await s.close();
    }
  });
});

describe('Sub-tasks', () => {
  it('lets the assistant split a task into sub-tasks, one level deep, and tells it when the last is closed', async () => {
    const t = (await c.mcp('task_add', { title: 'Move memory to Chinese', topic: 'Migration' })).json.task;
    const a = await c.mcp('task_add', { tasks: [{ title: 'Global memory first', parent: t.ref }, { title: 'Then topic memory', parent: t.ref }] });
    assert.equal(a.json.done, 2, a.text);
    const [s1, s2] = a.json.items.map((x) => x.task);
    assert.equal(s1.topic, 'Migration', 'in its task\'s topic');
    const deeper = await c.mcp('task_add', { title: 'Too deep', parent: s1.ref });
    assert.ok(deeper.error && /one level deep/.test(deeper.text), deeper.text);
    const listed = (await c.mcp('task_list', { parent: t.ref })).json.tasks;
    assert.deepEqual(listed.map((x) => x.parent), [t.ref, t.ref]);
    assert.equal((await c.mcp('task_list', { q: 'Move memory' })).json.tasks[0].subtasks, '0/2 done');
    const early = await c.mcp('task_update', { id: t.ref, change: { status: 'done', resolution: 'moved' } });
    assert.ok(early.error && early.text.includes(s1.ref), early.text);
    await c.mcp('task_update', { id: s1.ref, change: { status: 'done', resolution: 'moved' } });
    const last = await c.mcp('task_update', { id: s2.ref, change: { status: 'done', resolution: 'moved' } });
    assert.match(last.json.next, new RegExp(`every sub-task of ${t.ref}`));
  });

  it('shows sub-tasks under their task, folds them, asks before closing a task with open ones, and keeps them when it is deleted', async () => {
    await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'Ship the release', topic: 'Release' } });
    await nav('Tasks');
    await panel().getByLabel('Show', { exact: true }).selectOption('active');
    await row('Ship the release').locator('.task-row-main').click();
    await detail().getByLabel('New sub-task').fill('Write the notes');
    await detail().getByLabel('New sub-task').press('Enter');
    await detail().getByRole('button', { name: /Write the notes/ }).waitFor();
    // the list: under its task, a step in, with the task's progress
    const sub = panel().locator('.task-row.task-sub', { hasText: 'Write the notes' });
    await sub.waitFor();
    assert.match(await row('Ship the release').first().textContent(), /0\/1 sub-tasks/);
    await panel().getByRole('button', { name: 'Hide the sub-tasks of Ship the release' }).click();
    await sub.waitFor({ state: 'detached' });
    await panel().getByRole('button', { name: 'Show the sub-tasks of Ship the release' }).click();
    await sub.waitFor();
    // ticked done in the list with a sub-task open: asked first
    await panel().getByRole('checkbox', { name: 'Mark done: Ship the release' }).click();
    await detail().getByText(/1 sub-task is still open/).waitFor();
    await detail().getByRole('button', { name: 'Cancel' }).click();
    assert.equal((await c.mcp('task_list', { q: 'Ship the release' })).json.tasks[0].status, 'open');
    // the sub-task shows what it is part of, and its topic is its task's
    await sub.locator('.task-row-main').click();
    await detail().getByText('Part of').first().waitFor();
    assert.match(await detail().locator('#task-topic').textContent(), /Release/);
    await detail().locator('.task-parent').getByRole('button', { name: /Ship the release/ }).click();
    // deleted: asked which way, the first answer focused; the question stays until it is
    // answered or left (it used to vanish with the armed button after 4 s), Esc leaves it
    await detail().getByRole('button', { name: 'Delete…' }).click();
    const ask = detail().getByRole('group', { name: 'Delete it with its sub-tasks?' });
    await ask.waitFor();
    await page.waitForFunction(() => document.activeElement?.textContent === 'Keep it');
    await page.waitForTimeout(10_500);
    assert.equal(await ask.count(), 1, 'the question went away by itself');
    await page.keyboard.press('Escape');
    await ask.waitFor({ state: 'detached' });
    // as WebKit (the macOS app) presses a button: the focus goes to the page, not the button. The
    // question stays for the click to land; a press elsewhere leaves it
    await detail().getByRole('button', { name: 'Delete…' }).click();
    await ask.waitFor();
    await page.evaluate(() => document.activeElement?.blur());
    await page.waitForTimeout(100);
    assert.equal(await ask.count(), 1, 'the focus leaving for the page closed the question');
    // with the focus on the page, Esc still leaves it
    await page.keyboard.press('Escape');
    await ask.waitFor({ state: 'detached' });
    await detail().getByRole('button', { name: 'Delete…' }).click();
    await ask.waitFor();
    await detail().getByLabel('Title').click();
    await ask.waitFor({ state: 'detached' });
    await detail().getByRole('button', { name: 'Delete…' }).click();
    await detail().getByRole('button', { name: 'Keep it' }).click();
    await row('Ship the release').waitFor({ state: 'detached' });
    await panel().locator('.task-row:not(.task-sub)', { hasText: 'Write the notes' }).waitFor();
  });
});

// what is typed or picked is never lost, saved half-done, or shown as something else
describe('Edits in place', () => {
  it('shows the saved usage lines, and leaving the field does not put the defaults back', async () => {
    await c.api('/api/ai-panel/rules', { method: 'PATCH', body: { 'usage.callsPerMinute': 100 } });
    await nav('Rules');
    const f = panel().locator('#line-calls');
    await f.waitFor();
    assert.equal(await f.inputValue(), '100');
    await f.focus();
    await f.blur();
    await f.fill('lots');
    await f.blur();
    await panel().getByText('A line is a whole number.').waitFor();
    assert.equal(await f.inputValue(), 'lots', 'the text stays to be fixed');
    assert.equal((await c.api('/api/ai-panel/rules')).json.value.values['usage.callsPerMinute'], 100);
  });

  it('keeps a task open when closing it takes it out of the Active list, so its resolution can be written', async () => {
    await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'Close me from Active' } });
    await nav('Tasks');
    await panel().getByLabel('Show', { exact: true }).selectOption('active');
    await row('Close me from Active').locator('.task-row-main').click();
    await detail().locator('#task-status').selectOption('done');
    await detail().getByText(/Not in the list as it is shown now/).waitFor();
    await detail().locator('#task-resolution').fill('fixed by the rollback');
    await detail().locator('#task-resolution').blur();
    await row('Close me from Active').waitFor({ state: 'detached' });
    const t = (await c.api('/api/ai-panel/tasks?status=done')).json.value.find((x) => x.title === 'Close me from Active');
    await until(async () => (await c.api(`/api/ai-panel/tasks/${t.id}`)).json.value.resolution === 'fixed by the rollback');
  });

  it('goes back to every topic when the one picked is deleted elsewhere', async () => {
    await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'In a topic going away', topic: 'Going away' } });
    await nav('Tasks');
    await panel().getByLabel('Show topic').selectOption('Going away');
    await row('In a topic going away').waitFor();
    await c.api('/api/ai-panel/tasks/topics/delete', { method: 'POST', body: { name: 'Going away' } });
    await until(async () => (await panel().getByLabel('Show topic').inputValue()) === '');
    await row('In a topic going away').waitFor();
  });

  it('keeps a refused name to fix, and puts an emptied one back', async () => {
    for (const name of ['Taken name', 'Renamed one']) await c.api('/api/ai-panel/agents', { method: 'POST', body: { name } });
    await nav('Agents');
    await panel().locator('.task-row', { hasText: 'Renamed one' }).locator('.task-row-main').click();
    const name = panel().getByLabel('Name', { exact: true });
    await name.fill('Taken name');
    await name.blur();
    await panel().getByText(/already/).waitFor();
    assert.equal(await name.inputValue(), 'Taken name', 'what was typed stays beside why');
    await name.fill('');
    await name.blur();
    await panel().getByText('An agent needs a name.').waitFor();
    assert.equal(await name.inputValue(), 'Renamed one');
  });

  it('lets a question with a recommended option be answered in words only', async () => {
    const s = await c.mcpSession({ client: 'Claude Code' });
    try {
      const ask = await s.call('ask', { title: 'Words only?', question: 'Which?', options: ['left', 'right'], recommended: 0 });
      await nav('Inbox');
      const it = inboxItem('Words only?');
      await shows(it, panel());
      await it.getByRole('radio', { name: /left/ }).click();
      assert.equal(await it.getByRole('radio', { name: /left/ }).isChecked(), false);
      await it.getByLabel('Your answer').fill('neither: wait for Monday');
      await it.getByRole('button', { name: 'Answer' }).click();
      const got = await s.call('read_result', { id: ask.json.ref, wait_seconds: 10 });
      assert.doesNotMatch(JSON.stringify(got.json.answer), /left/);
      assert.match(JSON.stringify(got.json.answer), /wait for Monday/);
    } finally {
      await s.close();
    }
  });
});

describe('Notes, skills and instructions', () => {
  it('makes a procedure kept as knowledge a skill, and a standing order an instruction', async () => {
    const made = await c.api('/api/ai-panel/notes', { method: 'POST', body: { kind: 'knowledge', title: 'Read logs by pod first (sls-log-triage)', body: '1. split by _pod_name_\n2. check the callee', topic: 'Logs work' } });
    assert.equal(made.json.ok, true, made.text);
    await c.api('/api/ai-panel/notes', { method: 'POST', body: { kind: 'note', title: 'Answer in Chinese, technical terms in English' } });
    // the briefing of its topic names it, without giving it whole
    const b = (await c.mcp('briefing', { topic: 'Logs work' })).json;
    assert.match(JSON.stringify(b.notes.related), /Read logs by pod first/);
    await nav('Notes');
    await panel().getByRole('tablist', { name: 'Kind' }).getByRole('tab', { name: /^Knowledge/ }).click();
    await row('Read logs by pod first').locator('.task-row-main').click();
    await detail().getByRole('button', { name: 'Make it a skill' }).click();
    assert.equal(await detail().getByLabel('Skill name').inputValue(), 'sls-log-triage');
    await detail().getByRole('button', { name: 'Make it', exact: true }).click();
    await panel().getByRole('navigation', { name: 'AI panel' }).getByRole('button', { name: /^Skills/, pressed: true }).waitFor();
    assert.match(JSON.stringify((await c.mcp('skill_list', {})).json), /sls-log-triage/);
    assert.doesNotMatch(JSON.stringify((await c.mcp('note_list', { q: 'pod first' })).json), /Read logs by pod first/);
    // a standing order: followed every time, so an instruction
    await nav('Notes');
    await panel().getByRole('tablist', { name: 'Kind' }).getByRole('tab', { name: /^Notes/ }).click();
    await row('Answer in Chinese').locator('.task-row-main').click();
    await detail().getByRole('button', { name: 'Move to instructions' }).click();
    await detail().getByRole('button', { name: 'Move it' }).click();
    await panel().getByRole('navigation', { name: 'AI panel' }).getByRole('button', { name: /^Rules/, pressed: true }).waitFor();
    const instr = (await c.api('/api/ai-panel/rules/instructions')).json.value.find((i) => i.scope === 'global');
    assert.match(instr.body, /Answer in Chinese, technical terms in English/);
  });

  it('takes a skill the assistant proposes once the person approves it, and turns down one like it', async () => {
    const p = await c.mcp('skill_propose', { name: 'deploy-check', description: 'Check a deploy reached its pods', body: '1. rollout_read\n2. logs_read on the pods' });
    assert.ok(p.json?.proposed, p.text);
    await nav('Inbox');
    const it = inboxItem('Skill: deploy-check');
    await shows(it, panel());
    await it.getByRole('button', { name: 'Approve', exact: true }).click();
    await it.waitFor({ state: 'detached' });
    assert.match(JSON.stringify((await c.mcp('skill_list', {})).json), /deploy-check/);
    assert.match((await c.mcp('skill_get', { name: 'deploy-check' })).text, /logs_read on the pods/);
    const again = await c.mcp('skill_propose', { name: 'deploy-check', description: 'x', body: 'y' });
    assert.ok(again.error && /a skill like this exists/.test(again.text), again.text);
  });
});

describe('What the assistant learns', () => {
  it('never keeps a secret, and keeps what it learns once the person says yes, as they edit it', async () => {
    const secret = await c.mcp('note_add', { kind: 'knowledge', title: 'db password=hunter22' });
    assert.ok(secret.error && /secret/.test(secret.text), secret.text);
    const w = await c.mcp('note_add', { kind: 'knowledge', title: 'Deploys go through Argo CD', body: 'Argo reverts manual changes.' });
    assert.ok(w.json.proposed, w.text);
    assert.match(w.json.status, /tell them in the chat/);
    await nav('Inbox');
    const it = inboxItem('Keep knowledge: Deploys go through Argo CD');
    await shows(it, panel());
    // a new note has nothing to compare with; the person keeps it as a lesson instead
    assert.equal(await it.getByRole('columnheader', { name: 'Now' }).count(), 0);
    await it.getByRole('button', { name: 'Edit, then approve' }).click();
    await it.getByLabel('Kind, as you would have it').selectOption('lesson');
    await it.getByRole('button', { name: 'Approve as edited' }).click();
    await it.waitFor({ state: 'detached' });
    const found = (await c.mcp('note_list', { q: 'Argo' })).json.notes;
    assert.equal(found[0].kind, 'lesson');
    // the same lesson learned again counts, not twice
    await c.api('/api/ai-panel/notes', { method: 'POST', body: { kind: 'lesson', title: 'deploys go through argo cd' } });
    const again = (await c.mcp('note_list', { kind: 'lesson', q: 'Argo' })).json.notes;
    assert.equal(again.length, 1);
    assert.equal((await c.mcp('get', { id: again[0].ref })).json.recurrences, 2);
  });
});

describe('Agents and rules', () => {
  it('gives an agent token only that agent’s tools, and the briefing its instructions', async () => {
    const a = await c.api('/api/ai-panel/agents', { method: 'POST', body: { name: 'Reader', description: 'reads tasks', tools: ['task_list', 'briefing', 'agent_get'] } });
    assert.equal(a.json.ok, true, a.text);
    await c.api('/api/ai-panel/rules/instructions', { method: 'POST', body: { scope: 'agent', name: 'Reader', body: 'Only read; never change.' } });
    const tok = await c.api('/api/ai-panel/rules/tokens', { method: 'POST', body: { name: 'reader on CI', agent: 'Reader' } });
    assert.equal(tok.json.ok, true, tok.text);
    const token = tok.json.value.token;
    assert.match(token, /^cdt_/);
    const s = await c.mcpSession({ token, client: 'CI' });
    try {
      assert.equal((await s.call('task_list', {})).error, false);
      const add = await s.call('task_add', { title: 'should not be added' });
      assert.ok(add.error && /may not use task_add/.test(add.text), add.text);
      const b = await s.call('briefing', {});
      assert.match(b.text, /Only read; never change/);
    } finally {
      await s.close();
    }
    // revoked: the token no longer connects
    await c.api(`/api/ai-panel/rules/tokens/${tok.json.value.id}/revoke`, { method: 'POST' });
    const gone = await c.mcp('task_list', {}, { token });
    assert.ok(gone.error, 'a revoked token still works');
    // replaced in Rules: the new one, shown once, works as the agent; the old one does not
    const t2 = (await c.api('/api/ai-panel/rules/tokens', { method: 'POST', body: { name: 'reader two', agent: 'Reader' } })).json.value;
    await nav('Rules');
    const row = panel().locator('.grant-list li', { hasText: 'reader two' });
    await row.waitFor();
    const rows = await panel().locator('.grant-list li').count();
    // a session made with it ends when it is replaced: it is refused from then on
    const using = await c.mcpSession({ token: t2.token, client: 'Laptop' });
    assert.equal((await using.call('task_list', {})).error, false);
    // one click only arms it: the token in use is not replaced by a stray click
    await row.getByRole('button', { name: 'Replace' }).click();
    await row.getByRole('button', { name: 'Click again to replace it' }).waitFor();
    assert.equal(await panel().locator('.token-once').count(), 0, 'replaced on one click');
    await page.waitForTimeout(700);
    await row.getByRole('button', { name: 'Click again to replace it' }).click();
    await panel().locator('.token-once code').waitFor();
    const shown = await panel().locator('.token-once code').innerText();
    // the same row with a new secret: no revoked row piles up
    assert.equal(await panel().locator('.grant-list li').count(), rows, 'replacing added a row');
    const ended = (await c.api('/api/ai-panel/sessions')).json.value.filter((x) => x.client.startsWith('Laptop'));
    assert.ok(ended.length && ended.every((x) => x.endedAt), 'the session of the replaced token still runs');
    await using.close().catch(() => {});
    assert.match(shown, /^cdt_/);
    assert.ok((await c.mcp('task_list', {}, { token: t2.token })).error, 'the replaced token still works');
    const s2 = await c.mcpSession({ token: shown, client: 'CI' });
    try {
      assert.equal((await s2.call('task_list', {})).error, false);
    } finally {
      await s2.close();
    }
    await panel().locator('.token-once').getByRole('button', { name: 'Done' }).click();
    // the agent deleted: its token goes with it, never a token for every tool
    await c.api(`/api/ai-panel/agents/${a.json.value.id}`, { method: 'DELETE' });
    const after = await c.mcp('run_command', { name: 'x' }, { token: shown });
    assert.ok(after.error, after.text);
  });

  it('lets an assistant reconnected take back what it proposed before, and keeps an agent to its own', async () => {
    const one = await c.mcpSession({ client: 'one' });
    const again = await c.mcpSession({ client: 'one, reconnected' });
    // an agent's token: only its own session's items
    await c.api('/api/ai-panel/agents', { method: 'POST', body: { name: 'Inbox reader', description: 'reads the inbox', tools: ['read_result', 'inbox_list'] } });
    const tok = (await c.api('/api/ai-panel/rules/tokens', { method: 'POST', body: { name: 'inbox reader', agent: 'Inbox reader' } })).json.value.token;
    const agent = await c.mcpSession({ token: tok, client: 'agent' });
    try {
      const q = await one.call('ask', { title: 'Still needed?', question: 'x' });
      assert.equal(q.error, false, q.text);
      const qid = (await c.api('/api/ai-panel/inbox')).json.value.find((i) => i.title === 'Still needed?').id;
      const listed = (await again.call('inbox_list', {})).json;
      // a question is listed by its number in Notes; another session's is not marked this one's
      const item = listed.waiting.find((w) => w.ref === q.json.ref);
      assert.ok(item && item.thisSession === undefined && item.id === undefined, JSON.stringify(listed));
      assert.equal(listed.inbox.most, 200);
      assert.equal(listed.inbox.room, 200 - listed.inbox.open);
      const read = await agent.call('read_result', { id: qid });
      assert.ok(read.error, read.text);
      // taken back by the number ask gave; Notes then reads it withdrawn, not open
      const back = await again.call('inbox_withdraw', { ids: [q.json.ref], why: 'asked before the reconnect' });
      assert.equal(back.json.withdrawn, 1, back.text);
      assert.equal((await again.call('read_result', { id: q.json.ref })).json.status, 'withdrawn');
    } finally {
      await one.close();
      await again.close();
      await agent.close();
    }
  });

  it('renames and deletes a topic from the task list; its tasks stay', async () => {
    await c.mcp('task_add', { title: 'Topic test task', topic: 'Scratch' });
    await nav('Tasks');
    await panel().getByLabel('Show topic').selectOption('Scratch');
    const tools = panel().locator('.topic-tools');
    await tools.getByRole('button', { name: 'Rename' }).click();
    await tools.getByLabel("Topic's new name").fill('Scratchpad');
    await tools.getByRole('button', { name: 'Rename' }).click();
    await panel().locator('.tasks-group', { hasText: 'Scratchpad' }).locator('.task-row', { hasText: 'Topic test task' }).waitFor();
    assert.equal(await panel().getByLabel('Show topic').inputValue(), 'Scratchpad');
    await tools.getByRole('button', { name: 'Delete topic' }).click();
    // a confirming click right after the first counts as a double-click, and is ignored
    await page.waitForTimeout(700);
    await tools.getByRole('button', { name: /Click again/ }).click();
    await panel().getByLabel('Show topic').locator('option', { hasText: 'Scratchpad' }).waitFor({ state: 'detached' });
    const t = (await c.mcp('task_list', { q: 'Topic test task' })).json.tasks[0];
    assert.equal(t.topic, undefined, 'no topic: not said');
  });

  it('stops every tool while paused, and one tool switched off', async () => {
    await nav('Rules');
    await panel().getByRole('button', { name: 'Pause every assistant' }).click();
    await panel().getByRole('button', { name: 'Resume all' }).waitFor();
    await panel().getByRole('navigation', { name: 'AI panel' }).getByText('paused').waitFor();
    const paused = await c.mcp('task_list', {});
    assert.ok(paused.error && /paused/.test(paused.text), paused.text);
    await panel().getByRole('button', { name: 'Resume all' }).click();
    await panel().getByRole('button', { name: 'Pause every assistant' }).waitFor();
    assert.equal((await c.mcp('task_list', {})).error, false);
    // one tool off: it refuses, the rest work
    const tool = panel().locator('.tool-list li', { has: page.getByText('note_list', { exact: true }) });
    await tool.getByRole('checkbox').uncheck();
    await tool.and(panel().locator('.tool-off')).waitFor();
    const off = await c.mcp('note_list', { q: 'Argo' });
    assert.ok(off.error && /switched note_list off/.test(off.text), off.text);
    // and it is not in the list a session is given: it costs the assistant no context
    const listing = await c.mcpSession({ client: 'lists' });
    const names = (await listing.rpc('tools/list', {})).msg.result.tools.map((t) => t.name);
    await listing.close();
    assert.ok(!names.includes('note_list') && names.includes('task_list'), names.join(' '));
    assert.equal((await c.mcp('task_list', {})).error, false);
    await tool.getByRole('checkbox').check();
    await page.waitForFunction(() => !document.querySelector('[aria-label="AI"] .tool-list .tool-off'));
    assert.equal((await c.mcp('note_list', { q: 'Argo' })).error, false);
  });
});

describe('Sessions, activity and connecting', () => {
  it('pauses one session while the others go on', async () => {
    const one = await c.mcpSession({ client: 'first-session' });
    const two = await c.mcpSession({ client: 'second-session' });
    try {
      await one.call('task_list', {});
      await two.call('task_list', {});
      await nav('Sessions');
      const row = panel().locator('.task-row', { hasText: 'first-session' });
      await shows(row, panel());
      await row.locator('.task-row-main').click();
      await panel().getByRole('button', { name: 'Pause', exact: true }).click();
      await row.getByText('paused', { exact: true }).waitFor();
      const stopped = await one.call('task_list', {});
      assert.ok(stopped.error && /paused this session/.test(stopped.text), stopped.text);
      assert.equal((await two.call('task_list', {})).error, false, 'the other session stopped too');
      await panel().getByRole('button', { name: 'Resume', exact: true }).click();
      await row.getByText('paused', { exact: true }).waitFor({ state: 'detached' });
      assert.equal((await one.call('task_list', {})).error, false);
    } finally {
      await one.close();
      await two.close();
    }
  });

  it('keeps every call, masked as the assistant saw it, and ends a session the person ends', async () => {
    const s = await c.mcpSession({ client: 'Cursor' });
    try {
      await s.call('task_add', { title: 'Rotate token=abcdef0123456789abcdef0123456789' });
      await nav('Sessions');
      const row = panel().locator('.task-row', { hasText: 'Cursor' });
      await shows(row, panel());
      await row.locator('.task-row-main').click();
      const call = panel().locator('.call-list li', { hasText: 'task_add' });
      await call.waitFor();
      await call.locator('.call-row').click();
      const sent = await call.locator('.call-detail').innerText();
      assert.doesNotMatch(sent, /abcdef0123456789abcdef0123456789/);
      await panel().getByRole('button', { name: 'End session' }).click();
      await panel().getByRole('button', { name: 'End session' }).waitFor({ state: 'detached' });
      const after = await s.call('task_list', {});
      assert.ok(after.error && /ended this session/.test(after.text), after.text);
      // the refusal is on the record too
      await nav('Activity');
      await panel().getByLabel('Outcome').selectOption('failed');
      await panel().locator('.call-list li', { hasText: 'ended this session' }).first().waitFor();
    } finally {
      await s.close();
    }
  });

  it('turns down the session-less protocol, so a client that speaks both keeps one session', async () => {
    // Claude Code asks for 2026-07-28 first (no initialize, no session); refused, it falls back to
    // initialize, and its calls are one session instead of one each
    const h = { 'content-type': 'application/json', accept: 'application/json, text/event-stream', authorization: `Bearer ${await c.token()}`, host: `localhost:${c.port}` };
    const meta = { 'io.modelcontextprotocol/protocolVersion': '2026-07-28', 'io.modelcontextprotocol/clientInfo': { name: 'new-only', version: '1' }, 'io.modelcontextprotocol/clientCapabilities': {} };
    const r = await fetch(`${c.base}/mcp`, { method: 'POST', headers: h, body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'server/discover', params: { _meta: meta } }) });
    const body = await r.text();
    assert.ok(r.status >= 400 || /"error"/.test(body), `server/discover was answered: ${body.slice(0, 200)}`);
    const before = (await c.api('/api/ai-panel/sessions')).json.value.length;
    const s = await c.mcpSession({ client: 'both' });
    try {
      // the assistant passes back its conversation's key: one conversation, one session
      const first = await s.call('briefing', {});
      assert.equal(first.error, false);
      for (let i = 0; i < 2; i++) assert.equal((await s.call('briefing', { chat: first.json.chat })).error, false);
    } finally {
      await s.close();
    }
    const sessions = (await c.api('/api/ai-panel/sessions')).json.value;
    assert.equal(sessions.length, before + 1);
    assert.equal(sessions.find((x) => x.client.startsWith('both')).calls, 3);
  });

  it('shows how to connect, and that Conduit answers', async () => {
    await nav('Connect');
    // read only here: this test's Conduit may see the real home folder, so nothing is connected
    await panel().getByRole('button', { name: 'Connect Claude Code' }).or(panel().getByRole('button', { name: 'Connect again' })).first().waitFor();
    await panel().getByText('Or set it up by hand').click();
    await panel().getByText('claude mcp add').waitFor();
    // the token stays hidden until asked for
    await panel().getByRole('button', { name: 'Cursor', exact: true }).click();
    const shown = await panel().locator('.client-by-hand .cmd-preview').innerText();
    assert.doesNotMatch(shown, /Bearer [0-9a-f]{20,}/);
    await panel().getByRole('button', { name: 'Test the connection' }).click();
    await panel().getByText('Conduit answers at its address, with its token.').waitFor();
    const prompts = await (await c.mcpSession()).rpc('prompts/list', {});
    for (const name of ['start', 'wrap-up']) assert.ok(prompts.msg.result.prompts.some((p) => p.name === name), name);
    // a new token: the old one is refused at once, the new one works
    const old = await c.token();
    await panel().getByRole('button', { name: 'Make a new token' }).click();
    await page.waitForTimeout(700); // a confirming click right after the first is ignored
    await panel().getByRole('button', { name: /Click again to make a new one: the old token/ }).click();
    await panel().getByText('A new token is in place').waitFor();
    const fresh = await c.token();
    assert.notEqual(fresh, old);
    assert.ok((await c.mcp('briefing', {}, { token: old })).error, 'the old token still works');
    assert.equal((await c.mcp('briefing', {}, { token: fresh })).error, false);
  });

  it('opens Tasks on what a card counts, and a task the person is still on leaves Overdue', async () => {
    const late = (await c.api('/api/ai-panel/tasks', { method: 'POST', body: { title: 'Renew the certificate', due: '2020-01-02' } })).json.value;
    await nav('Overview');
    const card = panel().locator('.ov-card', { hasText: 'Overdue' });
    await card.waitFor();
    const n = Number(await card.locator('.ov-n').innerText());
    assert.ok(n >= 1, `overdue: ${n}`);
    await card.click();
    const showing = (v) => until(async () => (await panel().getByLabel('Show', { exact: true }).inputValue()) === v);
    await showing('overdue');
    await panel().locator('.task-row', { hasText: 'Renew the certificate' }).waitFor();
    // a card again after another filter: the filter is set again
    await panel().getByLabel('Show', { exact: true }).selectOption('all');
    await nav('Overview');
    await panel().locator('.ov-card', { hasText: 'Done this week' }).click();
    await showing('done_week');
    // still on it: out of the red card and list until that day
    await nav('Overview');
    const look = panel().getByRole('region', { name: 'What to do first' }).locator('li', { hasText: 'Renew the certificate' });
    await look.getByRole('button', { name: 'Still on it' }).click();
    await page.waitForFunction((was) => [...document.querySelectorAll('.ov-card')].find((x) => x.textContent.includes('Overdue'))?.querySelector('.ov-n')?.textContent === String(was - 1), n);
    // each task once on the page, whatever headings it would fit
    const refs = await panel().locator('.ov-line .ref-no').allTextContents();
    assert.equal(new Set(refs).size, refs.length, refs.join(' '));
    assert.equal(await panel().getByRole('region', { name: 'What to do first' }).locator('li', { hasText: 'Renew the certificate' }).count(), 0);
    await c.api(`/api/ai-panel/tasks/${late.id}`, { method: 'DELETE' });
  });

  it('lists what waits in another app, for as long as it says so', async () => {
    const tok = (await c.api('/api/ai-panel/rules/tokens', { method: 'POST', body: { name: 'another app' } })).json.value.token;
    const say = (items, token) => fetch(`${c.base}/api/ai/waits`, { method: 'POST', headers: { 'content-type': 'application/json', authorization: `Bearer ${token}` }, body: JSON.stringify({ app: 'com.example.app', name: 'Example', items }) });
    const item = { id: 'a1', title: 'Run pnpm test?', about: 'Codex in shop-api', at: Date.now() };
    assert.equal((await say([item], 'not-a-token')).status, 401);
    assert.ok((await say([item], await c.token())).status >= 400, 'not with the token every client holds');
    assert.equal((await say([item], tok)).status, 200);
    await nav('Overview');
    const first = panel().getByRole('region', { name: 'What to do first' });
    await first.getByText('Run pnpm test?').waitFor();
    await say([], tok);
    await first.getByText('Run pnpm test?').waitFor({ state: 'detached' });
  });

  it('sums it up on the overview, on a phone too', async () => {
    await nav('Overview');
    await panel().locator('.ov-card', { hasText: 'Blocked' }).waitFor();
    const w = await c.mcp('summary_write', { scope: 'global', body: 'Done: found the crash loop cause.' });
    assert.equal(w.error, false, w.text);
    await panel().getByText('Done: found the crash loop cause.').waitFor();
    await page.setViewportSize({ width: 375, height: 844 });
    // the pages as one menu, grouped and counted like the panels above; the list is not there
    const menu = panel().getByRole('combobox', { name: 'AI page' });
    await menu.waitFor();
    assert.equal(await panel().getByRole('navigation', { name: 'AI panel' }).isVisible(), false);
    assert.deepEqual(await menu.locator('optgroup').evaluateAll((gs) => gs.map((g) => g.label)), ['Work', 'Library', 'How it works', 'History']);
    for (const p of ['Overview', 'Inbox', 'Tasks', 'Notes', 'Skills', 'Agents', 'Rules', 'Sessions', 'Activity', 'Connect']) {
      await nav(p);
      const wide = await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth);
      assert.equal(wide, false, `${p} scrolls sideways on a phone`);
    }
    await page.setViewportSize({ width: 1280, height: 800 });
    assert.deepEqual(page.errors, []);
  });
});

describe('Recycle bin', () => {
  it('deletes the knowledge and the lesson the assistant proposes once approved in one go, then restores them with their numbers', async () => {
    const mk = async (kind, title, body) => (await c.api('/api/ai-panel/notes', { method: 'POST', body: { kind, title, body } })).json.value;
    const keep = await mk('knowledge', 'Omega ledger closes at midnight', 'The ledger job runs at 00:00 UTC.');
    const dup = await mk('knowledge', 'When the omega ledger closes', '## Close\nMidnight UTC, every day.');
    const lesson = await mk('lesson', 'Omega: never restart during the close', 'Restarting during the close lost a batch.');
    const hidden = await mk('note', 'Omega private note', '');
    await c.api(`/api/ai-panel/notes/${hidden.id}`, { method: 'PATCH', body: { hidden: true } });
    const s = await c.mcpSession({ client: 'Claude Code' });
    try {
      // a note the person hides is not there for the assistant, also to delete
      const h = await s.call('note_delete', { notes: [{ id: hidden.ref, reason: 'stale' }] });
      assert.ok(h.error && h.text.includes(`there is no ${hidden.ref}`), h.text);
      // each one needs its reason, and a duplicate the note it repeats
      const bare = await s.call('note_delete', { notes: [{ id: dup.ref, reason: '' }] });
      assert.ok(bare.error && /duplicate/.test(bare.text), bare.text);
      const of = await s.call('note_delete', { notes: [{ id: dup.ref, reason: 'duplicate' }] });
      assert.ok(of.error && /`of`/.test(of.text), of.text);
      const p = await s.call('note_delete', { notes: [{ id: dup.ref, reason: 'duplicate', of: keep.ref }, { id: lesson.ref, reason: 'stale', why: 'the close job is gone' }] });
      assert.ok(p.json?.proposed, p.text);
    } finally {
      await s.close();
    }
    await nav('Inbox');
    const it = inboxItem(`Delete 2 notes: ${dup.ref}, ${lesson.ref}`);
    await shows(it, panel());
    // knowledge and lessons show their whole text, each with why it goes
    await it.getByText('Midnight UTC, every day.').waitFor();
    await it.getByText('Restarting during the close lost a batch.').waitFor();
    await it.getByText(`Duplicate of ${keep.ref}`).waitFor();
    await it.getByText(/Stale: no longer holds — the close job is gone/).waitFor();
    await it.getByRole('button', { name: 'Delete 2 notes' }).click();
    await it.waitFor({ state: 'detached' });
    const left = (await c.api('/api/ai-panel/notes?q=omega')).json.value.map((n) => n.ref);
    assert.ok(left.includes(keep.ref) && !left.includes(dup.ref) && !left.includes(lesson.ref), left.join());

    await nav('Recycle bin');
    const item = (ref) => panel().locator('.bin-item', { has: page.locator('.bin-ref', { hasText: new RegExp(`^${ref}$`) }) });
    await shows(item(dup.ref).getByText(`Duplicate of ${keep.ref}`), panel());
    await item(lesson.ref).getByText('Deleted by the AI, approved by you').waitFor();
    await item(lesson.ref).getByText(/^purged in (29|30) days$/).waitFor();
    for (const n of [dup, lesson]) {
      await panel().getByRole('button', { name: `Restore ${n.ref}` }).click();
      await panel().getByRole('status').filter({ hasText: `${n.ref} is back in Notes` }).waitFor();
      await item(n.ref).waitFor({ state: 'detached' });
    }
    const back = (await c.api(`/api/ai-panel/notes/${lesson.id}`)).json.value;
    assert.deepEqual([back.ref, back.kind, back.body], [lesson.ref, 'lesson', 'Restarting during the close lost a batch.']);
    assert.equal((await c.api(`/api/ai-panel/notes/${dup.id}`)).json.value.ref, dup.ref);
    assert.deepEqual(page.errors, []);
  });
});
