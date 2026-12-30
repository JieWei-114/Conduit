// The Deploy panel. Pipelines against a GitHub, a GitLab and a Jenkins this test serves itself (a
// run goes from queued to running to done; a log grows; Jenkins wants a crumb and queues the
// build). Kubernetes against a real cluster (CONDUIT_E2E_K8S: a kubeconfig, such as the sandbox's
// k3s): following a rollout, a crashing one, restart, scale and roll back through the
// confirmation, pod logs in the Logs panel, and the assistant reading, waiting and preparing.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { execFileSync } from 'node:child_process';
import { readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { launchBrowser, service, shot, startConduit, tempDir, unproven } from './lib/conduit.mjs';

const K8S = service('K8S');
const XSS = '<img src=x onerror="document.title=\'PWNED\'">';

// ---------- a GitHub ----------

const gh = { runs: [], seenAuth: [], dispatched: [], logsAskedWithAuth: false, cancelled: [], failRunsOnce: false };
const WORKFLOW = `name: Deploy
on:
  workflow_dispatch:
    inputs:
      environment:
        type: choice
        options: [staging, production]
        default: staging
        required: true
      dry_run:
        type: boolean
        default: false
      note:
        description: Why
`;
function ghRun(id, extra = {}) {
  return { id, run_number: id - 1000, display_title: `Deploy ${XSS}`, status: 'queued', conclusion: null, head_branch: 'main', head_sha: 'abcdef1234567890', actor: { login: 'jie' }, event: 'workflow_dispatch', created_at: new Date().toISOString(), updated_at: new Date().toISOString(), html_url: `https://github.com/o/r/actions/runs/${id}`, ...extra };
}
/** a run moves on with time: queued, then running after 1 s, then done after 4 s. A re-run
 *  keeps its id and shows only after a moment, as GitHub's does: until then the run as it ended,
 *  then the same steps again, passing this time, with a new `updated_at`. */
function ghState(r) {
  const again = r.rerunAt && Date.now() >= r.rerunAt;
  const age = Date.now() - (again ? r.rerunAt : Date.parse(r.created_at));
  const moved = again ? { updated_at: new Date(r.rerunAt).toISOString(), run_attempt: 2 } : {};
  if (r.cancelled) return { status: 'completed', conclusion: 'cancelled' };
  if (age < 1000) return { status: 'queued', conclusion: null, ...moved };
  if (age < 4000) return { status: 'in_progress', conclusion: null, ...moved };
  return { status: 'completed', conclusion: r.fails && !again ? 'failure' : 'success', ...moved };
}
/** Another project, one the user keeps an eye on: its last run, and an open issue. */
const eyed = { id: 1, red: true };
function ghEyed(path, json) {
  const run = { ...ghRun(eyed.id), name: 'Tests', workflow_id: 9, run_number: eyed.id, display_title: 'Fix the parser', event: 'push', status: 'completed', conclusion: eyed.red ? 'failure' : 'success' };
  const step = { name: 'pnpm test', number: 1, status: 'completed', conclusion: run.conclusion };
  if (path === '') return json({ default_branch: 'main' });
  if (path === '/actions/runs') return json({ workflow_runs: eyed.again ? [{ ...run, status: 'in_progress', conclusion: null }, { ...run, id: 0, conclusion: 'success' }] : [run] });
  if (path === `/actions/runs/${run.id}`) return json(run);
  if (path === `/actions/runs/${run.id}/jobs`) return json({ jobs: [{ id: 90, name: 'unit', status: 'completed', conclusion: run.conclusion, steps: [step] }] });
  if (path === '/issues') return json([{ number: 5, title: 'It cannot open a big file', html_url: 'https://github.com/o/eyed/issues/5', created_at: run.created_at }]);
  return json({ message: 'Not Found' }, 404);
}
let blobBase = '';
const github = createServer((req, res) => {
  gh.seenAuth.push(req.headers.authorization ?? '');
  // a provider that echoes what it was sent, as some error pages do
  if (req.headers.authorization === 'Bearer GH-BAD-SECRET-TOKEN') {
    res.writeHead(401, { 'content-type': 'application/json' });
    return res.end(JSON.stringify({ message: `Bad credentials: ${req.headers.authorization}` }));
  }
  const url = new URL(req.url, 'http://x');
  const json = (v, code = 200) => {
    res.writeHead(code, { 'content-type': 'application/json' });
    res.end(JSON.stringify(v));
  };
  const p = url.pathname;
  if (p.startsWith('/repos/o/eyed')) return ghEyed(p.slice('/repos/o/eyed'.length), json);
  if (p === '/repos/o/r') return json({ default_branch: 'main' });
  if (p === '/repos/o/r/branches') return json([{ name: 'main' }, { name: 'release' }]);
  if (p === '/repos/o/r/actions/workflows') return json({ workflows: [{ id: 7, name: 'Deploy', path: '.github/workflows/deploy.yml', state: 'active' }] });
  if (p === '/repos/o/r/actions/workflows/7') return json({ id: 7, name: 'Deploy', path: '.github/workflows/deploy.yml' });
  if (p.startsWith('/repos/o/r/contents/')) return json({ content: Buffer.from(WORKFLOW).toString('base64'), encoding: 'base64' });
  if (p === '/repos/o/r/actions/workflows/7/dispatches' && req.method === 'POST') {
    let body = '';
    req.on('data', (d) => (body += d));
    req.on('end', () => {
      const b = JSON.parse(body);
      gh.dispatched.push(b);
      gh.runs.unshift(ghRun(1000 + gh.runs.length + 1, { head_branch: b.ref, fails: b.inputs?.note === 'fail' }));
      res.writeHead(204);
      res.end();
    });
    return;
  }
  if (p === '/repos/o/r/actions/workflows/7/runs' && gh.failRunsOnce) {
    gh.failRunsOnce = false;
    return json({ message: 'Server Error' }, 502);
  }
  if (p === '/repos/o/r/actions/workflows/7/runs') return json({ total_count: gh.runs.length, workflow_runs: gh.runs.map((r) => ({ ...r, ...ghState(r) })) });
  const run = p.match(/^\/repos\/o\/r\/actions\/runs\/(\d+)(\/.*)?$/);
  if (run) {
    const r = gh.runs.find((x) => String(x.id) === run[1]);
    if (!r) return json({ message: 'Not Found' }, 404);
    const st = ghState(r);
    if ((run[2] === '/rerun' || run[2] === '/rerun-failed-jobs') && req.method === 'POST') {
      r.rerunAt = Date.now() + 1500;
      return json({}, 201);
    }
    if (run[2] === '/cancel') {
      r.cancelled = true;
      gh.cancelled.push(r.id);
      return json({}, 202);
    }
    if (run[2] === '/jobs') {
      const done = st.status === 'completed';
      return json({
        jobs: [
          {
            id: r.id * 10,
            name: 'build and push',
            status: st.status,
            conclusion: st.conclusion,
            started_at: r.created_at,
            completed_at: done ? new Date().toISOString() : null,
            steps: [
              { name: 'Checkout', number: 1, status: 'completed', conclusion: 'success' },
              { name: 'Build image', number: 2, status: st.status, conclusion: st.conclusion },
            ],
          },
        ],
      });
    }
    return json({ ...r, ...st });
  }
  const logs = p.match(/^\/repos\/o\/r\/actions\/jobs\/(\d+)\/logs$/);
  if (logs) {
    // as GitHub does: a redirect to storage on another host, which must not get the token
    res.writeHead(302, { location: `${blobBase}/blob/${logs[1]}` });
    return res.end();
  }
  const job = p.match(/^\/repos\/o\/r\/actions\/jobs\/(\d+)$/);
  if (job) return json({ id: Number(job[1]), status: 'completed', conclusion: 'success' });
  return json({ message: 'Not Found' }, 404);
});
const blob = createServer((req, res) => {
  if (req.headers.authorization) gh.logsAskedWithAuth = true;
  // a failed job printed the token it was given
  if (gh.runs.some((r) => r.fails && req.url.includes(String(r.id * 10)))) return res.end('Deploying\nauth failed for token=GH-TOKEN-SECRET\nexit 1\n');
  res.end(`2026-12-08T10:00:00Z Building image\n2026-12-08T10:00:01Z ${XSS}\n2026-12-08T10:00:02Z pushed registry.example/app:1.2.3\n`);
});

// ---------- a GitLab: one pipeline whose job's log grows ----------

const gl = { trace: 'Running with gitlab-runner\n', started: 0, variables: null };
const gitlab = createServer((req, res) => {
  const url = new URL(req.url, 'http://x');
  const p = url.pathname;
  const json = (v, code = 200) => {
    res.writeHead(code, { 'content-type': 'application/json' });
    res.end(JSON.stringify(v));
  };
  if (req.headers['private-token'] !== 'GL-TOKEN') return json({ message: '401 Unauthorized' }, 401);
  const proj = '/api/v4/projects/group%2Fapp';
  const running = () => Date.now() - gl.started < 15000;
  if (p === proj) return json({ id: 5, path_with_namespace: 'group/app', default_branch: 'main' });
  if (p === `${proj}/repository/branches`) return json([{ name: 'main' }]);
  if (p === `${proj}/pipeline` && req.method === 'POST') {
    let body = '';
    req.on('data', (d) => (body += d));
    req.on('end', () => {
      gl.variables = JSON.parse(body).variables;
      gl.started = Date.now();
      gl.trace = 'Running with gitlab-runner\n';
      json({ id: 77, iid: 3, status: 'running', ref: 'main' }, 201);
    });
    return;
  }
  if (p === `${proj}/pipelines`) return json(gl.started ? [{ id: 77, iid: 3, status: running() ? 'running' : 'success', ref: 'main', sha: 'feedbeef', source: 'web', created_at: new Date(gl.started).toISOString(), updated_at: new Date().toISOString(), web_url: 'https://gitlab.example/group/app/-/pipelines/77' }] : []);
  if (p === `${proj}/pipelines/77`) return json({ id: 77, iid: 3, status: running() ? 'running' : 'success', ref: 'main', sha: 'feedbeef', created_at: new Date(gl.started).toISOString(), updated_at: new Date().toISOString() });
  if (p === `${proj}/pipelines/77/jobs`) return json([{ id: 901, name: 'deploy', stage: 'deploy', status: running() ? 'running' : 'success', started_at: new Date(gl.started).toISOString(), finished_at: running() ? null : new Date().toISOString() }]);
  if (p === `${proj}/jobs/901/trace`) {
    // the log grows while the job runs
    if (running()) gl.trace += `step at ${Date.now() - gl.started} ms\n`;
    res.writeHead(200, { 'content-type': 'text/plain' });
    return res.end(gl.trace);
  }
  if (p === `${proj}/jobs/901`) return json({ id: 901, status: running() ? 'running' : 'success' });
  return json({ message: '404 Not Found' }, 404);
});

// ---------- a Jenkins that wants a crumb and queues builds ----------

const jk = { crumbs: 0, builds: [], params: null, sawCrumb: false, defsDelay: 0, defsFail: false };
const jenkins = createServer((req, res) => {
  const url = new URL(req.url, 'http://x');
  const p = url.pathname;
  const json = (v, code = 200, headers = {}) => {
    res.writeHead(code, { 'content-type': 'application/json', ...headers });
    res.end(JSON.stringify(v));
  };
  if (req.headers.authorization !== `Basic ${Buffer.from('jie:JK-TOKEN').toString('base64')}`) return json({}, 401);
  if (p === '/crumbIssuer/api/json') {
    jk.crumbs++;
    return json({ crumbRequestField: 'Jenkins-Crumb', crumb: 'c-1' }, 200, { 'set-cookie': 'JSESSIONID.x=s1; Path=/' });
  }
  if (p === '/api/json') return json({ jobs: [{ name: 'team', _class: 'com.cloudbees.hudson.plugins.folder.Folder', jobs: [{ name: 'deploy', _class: 'org.jenkinsci.plugins.workflow.job.WorkflowJob' }] }] });
  // what the job takes is read slowly, or not at all, when a test asks
  const defs = p === '/job/team/job/deploy/api/json' && (url.searchParams.get('tree') ?? '').startsWith('property');
  if (defs && jk.defsFail) return json({}, 500);
  if (defs && jk.defsDelay) return void setTimeout(() => ((jk.defsDelay = 0), jenkins.emit('request', req, res)), jk.defsDelay);
  if (p === '/job/team/job/deploy/api/json')
    return json({
      property: [{ parameterDefinitions: [{ name: 'ENV', type: 'ChoiceParameterDefinition', choices: ['staging', 'prod'], defaultParameterValue: { value: 'staging' } }, { name: 'DRY', type: 'BooleanParameterDefinition', defaultParameterValue: { value: true } }, { name: 'DEPLOY_PW', type: 'PasswordParameterDefinition', defaultParameterValue: { value: '' } }] }],
      builds: jk.builds.map((b) => ({ number: b, result: 'SUCCESS', building: false, timestamp: Date.now() - 5000, duration: 3000, displayName: `#${b}`, actions: [{ causes: [{ shortDescription: 'Started by user jie', userName: 'jie' }] }] })),
    });
  if (p === '/job/team/job/deploy/buildWithParameters' && req.method === 'POST') {
    jk.sawCrumb = req.headers['jenkins-crumb'] === 'c-1';
    jk.params = Object.fromEntries(url.searchParams);
    let body = '';
    req.on('data', (d) => (body += d));
    req.on('end', () => {
      if (body) Object.assign(jk.params, Object.fromEntries(new URLSearchParams(body)));
      res.writeHead(201, { location: `http://${req.headers.host}/queue/item/41/` });
      res.end();
    });
    return;
  }
  if (p === '/job/team/job/deploy/12/api/json')
    return json({ number: 12, result: 'SUCCESS', building: false, timestamp: Date.now() - 5000, duration: 3000, displayName: '#12', actions: [{ causes: [{ shortDescription: 'Started by user jie', userName: 'jie' }] }] });
  if (p === '/job/team/job/deploy/12/logText/progressiveText') {
    res.writeHead(200, { 'content-type': 'text/plain', 'x-text-size': '24' });
    return res.end('Deploying to prod… done\n');
  }
  if (p === '/queue/item/41/api/json') {
    jk.builds = [12];
    return json({ executable: { number: 12 } });
  }
  return json({}, 404);
});

let c;
let browser;
let page;
const serve = (s) => new Promise((r) => s.listen(0, '127.0.0.1', () => r(`http://127.0.0.1:${s.address().port}`)));
let ghUrl;
let glUrl;
let jkUrl;
before(async () => {
  ghUrl = await serve(github);
  // storage on another host name, as GitHub's is: localhost, not 127.0.0.1
  blobBase = (await serve(blob)).replace('127.0.0.1', 'localhost');
  glUrl = await serve(gitlab);
  jkUrl = await serve(jenkins);
  c = await startConduit();
  browser = await launchBrowser();
  await c.seed({
    'conduit.deploy.ci.v1': [
      { name: 'gh', provider: 'github', url: ghUrl, token: 'GH-TOKEN-SECRET', user: '', project: 'o/r', then: '', aiRead: true },
      { name: 'gh-bad', provider: 'github', url: ghUrl, token: 'GH-BAD-SECRET-TOKEN', user: '', project: 'o/r', then: '', aiRead: true },
      { name: 'eyed', provider: 'github', url: ghUrl, token: 'GH-TOKEN-SECRET', user: '', project: 'o/eyed', then: '' },
      { name: 'gl', provider: 'gitlab', url: glUrl, token: 'GL-TOKEN', user: '', project: 'group/app', then: '' },
      { name: 'gl-ai', provider: 'gitlab', url: glUrl, token: 'GL-TOKEN', user: '', project: 'group/app', then: '', aiRead: true },
      { name: 'jk', provider: 'jenkins', url: jkUrl, token: 'JK-TOKEN', user: 'jie', project: '', then: '' },
      { name: 'jk-ai', provider: 'jenkins', url: jkUrl, token: 'JK-TOKEN', user: 'jie', project: '', then: '', aiRead: true },
    ],
  });
  page = await c.page(browser, { tab: 'Deploy' });
  await panel().getByRole('button', { name: 'Pipelines', exact: true }).click();
});
after(async () => {
  await browser?.close();
  await c?.stop();
  for (const s of [github, blob, gitlab, jenkins]) s.close();
});

const panel = () => page.getByRole('tabpanel', { name: 'Deploy' });
/** Wait for `what`; when it does not come, fail with what `around` showed instead. */
async function shows(what, around, timeout) {
  try {
    await what.waitFor({ timeout });
  } catch (e) {
    const seen = await around.innerText({ timeout: 1000 }).catch(() => '(nothing)');
    throw new Error(`${e.message.split('\n')[0]}\nIt showed:\n${seen.slice(0, 1500)}`);
  }
}
const dialog = () => page.getByRole('alertdialog');
/** Open a job of the run shown: the running or failed one opens by itself, and a click on an
 *  open one closes it. */
async function openJob(name) {
  const job = panel().locator('.job-head', { hasText: name });
  await job.waitFor({ timeout: 10000 });
  if ((await job.getAttribute('aria-pressed')) !== 'true') await job.click();
}
const connectCi = async (name) => {
  await panel().getByRole('button', { name: 'Disconnect' }).click().catch(() => {});
  await panel().getByLabel('Saved pipeline sources').selectOption(name);
  await panel().getByRole('button', { name: 'Connect', exact: true }).click();
};

describe('Pipelines', () => {
  it('starts a GitHub workflow with its inputs, after a confirmation, and follows the run to its end', async () => {
    await connectCi('gh');
    await panel().getByLabel('Pipeline').locator('option', { hasText: 'Deploy' }).waitFor({ state: 'attached', timeout: 10000 });
    await panel().getByRole('button', { name: 'Run…' }).first().click();
    // the workflow's own inputs, as their kinds
    const env = panel().getByLabel('environment *');
    await env.waitFor({ timeout: 10000 });
    assert.deepEqual(await env.locator('option').allTextContents(), ['staging', 'production']);
    await env.selectOption('production');
    await panel().getByLabel('note').fill('ship it');
    await panel().getByRole('group', { name: /Run Deploy/ }).getByRole('button', { name: 'Review and run' }).click();
    // asked once more, with what will be sent; a value naming production is in red
    await dialog().waitFor();
    assert.match(await dialog().textContent(), /Branch or tag.*main.*environment.*production.*note.*ship it/s);
    assert.equal(await dialog().evaluate((d) => d.classList.contains('confirm-prod')), true);
    assert.equal(gh.dispatched.length, 0, 'it ran before the confirmation');
    await dialog().getByRole('button', { name: 'Run it' }).click();
    await dialog().waitFor({ state: 'detached' });
    assert.deepEqual(gh.dispatched[0], { ref: 'main', inputs: { environment: 'production', dry_run: 'false', note: 'ship it' } });
    // the run it made is found and followed to its end
    await panel().getByText(/Run #1/).waitFor({ timeout: 15000 });
    await panel().locator('.run-head').getByText('success').waitFor({ timeout: 15000 });
    // and the list of runs says the same
    await panel().locator('tr.row-current').getByText('success').waitFor({ timeout: 5000 });
    // its log, once done, read from storage elsewhere without the token
    await openJob('build and push');
    await shows(panel().getByLabel('Job log').getByText(/pushed registry.example/), panel().locator('.ci-log'), 10000);
    assert.equal(gh.logsAskedWithAuth, false, 'the token went to the log storage host');
    assert.ok(gh.seenAuth.every((a) => a === '' || a === 'Bearer GH-TOKEN-SECRET'));
    // what the provider says is shown as text
    assert.notEqual(await page.title(), 'PWNED');
    assert.equal(await page.locator('img[src="x"]').count(), 0);
    await shot(page, 'conduit-e2e-deploy-ci', { fullPage: true });
  });

  it('keeps an eye on the one ticked: red opens one task with the reason, green closes it', async () => {
    const tasks = async () => (await c.api('/api/ai-panel/tasks?q=CI%20is%20red&status=all')).json.value;
    const look = () => c.api('/api/deploy/ci/look', { method: 'POST', body: {} });
    await connectCi('eyed');
    await panel().getByLabel('Keep an eye on it').check();
    await shows(panel().getByText(/Red now: Tests/), panel().locator('.left'), 15000);
    const [task, ...more] = await tasks();
    assert.equal(more.length, 0);
    assert.equal(task.title, 'CI is red: Tests (eyed)');
    const whole = JSON.stringify((await c.api(`/api/ai-panel/tasks/${task.id}`)).json.value);
    assert.match(whole, /unit: failed at .{1,3}pnpm test/);
    assert.doesNotMatch(whole, /exit 1|Fix the parser|registry\.example/, 'the log and the commit stay out: the assistant may not read this source');
    // looked at again, and red once more: the same task
    await look();
    eyed.id = 2;
    await look();
    assert.equal((await tasks()).length, 1);
    // started again, with an older green one under it: it stands as it stood
    eyed.again = true;
    await look();
    assert.equal((await tasks())[0].status, 'open', 'a run still going is no green one');
    eyed.again = false;
    // on the Overview: the task once, and the project's open issue
    await page.getByRole('tab', { name: /^AI/ }).first().click();
    const first = page.getByRole('region', { name: 'What to do first' });
    const red = first.locator('li', { hasText: 'CI is red: Tests' }).filter({ hasText: 'eyed' });
    await red.waitFor();
    await first.getByText('It cannot open a big file').waitFor();
    Object.assign(eyed, { id: 3, red: false });
    await look();
    await red.waitFor({ state: 'detached' });
    assert.equal((await tasks())[0].status, 'done');
    await page.getByRole('tab', { name: 'Deploy', exact: true }).click();
    await connectCi('gh');
  });

  it('reports a run that started as started, even when finding it fails', async () => {
    const before = gh.dispatched.length;
    gh.failRunsOnce = true;
    await panel().getByRole('button', { name: 'Run…' }).first().click();
    await panel().getByLabel('environment *').waitFor({ timeout: 10000 });
    await panel().getByRole('group', { name: /Run Deploy/ }).getByRole('button', { name: 'Review and run' }).click();
    await dialog().getByRole('button', { name: 'Run it' }).click();
    await dialog().waitFor({ state: 'detached', timeout: 20000 });
    assert.equal(gh.dispatched.length, before + 1, 'started twice, or not at all');
    await shows(panel().getByText(/started/i).first(), panel().locator('.right'), 20000);
  });

  it('cancels a running run only when the user says so', async () => {
    gh.runs.unshift(ghRun(2000));
    await panel().getByRole('button', { name: 'Refresh' }).click();
    await panel().getByRole('button', { name: /#1000/ }).click();
    await panel().locator('.run-head').getByRole('button', { name: 'Cancel' }).click();
    await dialog().waitFor();
    await dialog().getByRole('button', { name: 'Cancel', exact: true }).click();
    assert.deepEqual(gh.cancelled, [], 'cancelled although the user said no');
    await panel().locator('.run-head').getByRole('button', { name: 'Cancel' }).click();
    await dialog().getByRole('button', { name: 'Cancel the run' }).click();
    await dialog().waitFor({ state: 'detached' });
    assert.deepEqual(gh.cancelled, [2000]);
  });

  it('follows a GitLab job log as it grows, and sends the variables the user adds', async () => {
    await connectCi('gl');
    await panel().getByRole('button', { name: 'Run…' }).first().click();
    await panel().getByRole('button', { name: 'Add a variable' }).click();
    await panel().getByLabel('Variable 1 name').fill('IMAGE_TAG');
    await panel().getByLabel('Variable 1 value').fill('1.2.3');
    await panel().getByRole('group', { name: /Run / }).getByRole('button', { name: 'Review and run' }).click();
    await dialog().getByRole('button', { name: 'Run it' }).click();
    await dialog().waitFor({ state: 'detached' });
    assert.deepEqual(gl.variables, [{ key: 'IMAGE_TAG', value: '1.2.3' }]);
    await openJob('deploy');
    const log = panel().getByLabel('Job log');
    await log.getByText(/step at/).first().waitFor({ timeout: 10000 });
    const lines = async () => (await log.textContent()).split('\n').filter((l) => l.startsWith('step at')).length;
    const first = await lines();
    await page.waitForTimeout(2500);
    assert.ok((await lines()) > first, 'the log did not grow while the job ran');
  });

  // the provider is a stand-in in the page: one pipeline's answers, and one job's log, come late
  it('shows a job’s log while another’s is still read, and fills no pipeline’s form with another’s', async () => {
    const own = await c.page(browser, { tab: 'Deploy' });
    const p = own.getByRole('tabpanel', { name: 'Deploy' });
    const gate = () => {
      let open;
      const wait = new Promise((r) => (open = r));
      return { wait, open };
    };
    const [slowLog, slowInputs] = [gate(), gate()];
    const run = { id: '1', number: 1, status: 'success', title: 'one', branch: 'main', createdAt: new Date().toISOString() };
    await own.route('**/api/deploy/ci/*', async (route) => {
      const b = route.request().postDataJSON();
      const what = route.request().url().split('/').pop();
      if (what === 'log' && b.job === 'ja') await slowLog.wait;
      if (what === 'inputs' && b.pipeline === 'pa') await slowInputs.wait;
      const answers = {
        pipelines: { pipelines: [{ id: 'pa', name: 'Pipe A' }, { id: 'pb', name: 'Pipe B' }] },
        runs: { runs: [run] },
        run: { run, jobs: [{ id: 'ja', name: 'job-a', status: 'success', steps: [] }, { id: 'jb', name: 'job-b', status: 'success', steps: [] }] },
        log: { text: `log of ${b.job}\n`, next: 1, more: false },
        inputs: { defaultRef: `ref-of-${b.pipeline}`, refs: [], inputs: [] },
      };
      await route.fulfill({ json: { ok: true, ...answers[what] } });
    });
    await p.getByRole('button', { name: 'Pipelines', exact: true }).click();
    await p.getByLabel('Saved pipeline sources').selectOption('gh');
    await p.getByRole('button', { name: 'Connect', exact: true }).click();
    await p.locator('table').getByRole('button', { name: /#1/ }).click();
    await p.locator('.job-head', { hasText: 'job-a' }).click();
    await p.locator('.job-head', { hasText: 'job-b' }).click();
    const log = p.getByLabel('Job log');
    await log.getByText('log of jb').waitFor({ timeout: 1500 });
    slowLog.open();
    await own.waitForTimeout(300);
    assert.equal(await log.getByText('log of ja').count(), 0);

    await p.getByRole('button', { name: 'Run…' }).click();
    await p.getByLabel('Pipeline', { exact: true }).selectOption('pb');
    await p.getByRole('button', { name: 'Run…' }).click();
    const ref = p.getByLabel('Branch or tag');
    await ref.waitFor({ timeout: 5000 });
    await ref.fill('release');
    slowInputs.open();
    await own.waitForTimeout(400);
    assert.equal(await ref.inputValue(), 'release', 'pipeline A’s answer replaced what was typed for B');
    assert.deepEqual(own.errors, []);
    await own.context().close();
  });

  it('starts a Jenkins job with its parameters, with a crumb, and finds the build it queued', async () => {
    await connectCi('jk');
    await panel().getByLabel('Pipeline').locator('option', { hasText: 'team/deploy' }).waitFor({ state: 'attached', timeout: 10000 });
    await panel().getByRole('button', { name: 'Run…' }).first().click();
    await panel().getByLabel('ENV').selectOption('prod');
    await panel().getByRole('group', { name: /Run / }).getByRole('button', { name: 'Review and run' }).click();
    await dialog().getByRole('button', { name: 'Run it' }).click();
    await dialog().waitFor({ state: 'detached' });
    assert.equal(jk.sawCrumb, true, 'no crumb');
    assert.equal(jk.params.ENV, 'prod');
    await shows(panel().getByText(/Run #12/), panel().locator('.right'), 10000);
    await openJob('build');
    await shows(panel().getByLabel('Job log').getByText(/Deploying to prod/), panel().locator('.ci-log'), 10000);
  });

  it('lets the assistant read a marked source and prepare a run the user confirms; never an unmarked one', async () => {
    const runs = await c.mcp('ci_read', { source: 'gh', pipeline: '7' });
    assert.equal(runs.error, false, runs.text);
    // what reaches the assistant never carries the token, though a provider echoes it
    const bad = await c.mcp('ci_read', { source: 'gh-bad', pipeline: '7' });
    assert.ok(bad.error && /Bad credentials/.test(bad.text), bad.text);
    assert.ok(!bad.text.includes('GH-BAD-SECRET-TOKEN'), `the token reached the assistant: ${bad.text}`);
    const failed = ghRun(3000, { fails: true, created_at: new Date(Date.now() - 60_000).toISOString() });
    gh.runs.unshift(failed);
    const run = await c.mcp('ci_read', { source: 'gh', pipeline: '7', run: '3000' });
    assert.match(run.text, /auth failed for token=/, run.text);
    assert.ok(!run.text.includes('GH-TOKEN-SECRET'), `the token reached the assistant: ${run.text}`);
    assert.match(runs.text, /1001/);
    const refused = await c.mcp('ci_read', { source: 'gl' });
    assert.ok(refused.error && /has not let/.test(refused.text), refused.text);
    const prep = await c.mcp('deploy_prepare', { kind: 'ci', name: 'gh', action: 'trigger', pipeline: '7', ref: 'release', inputs: { environment: 'staging' }, note: 'redeploy staging' });
    assert.ok(prep.json?.id, prep.text);
    await dialog().waitFor({ timeout: 10000 });
    // its values stay hidden until the pipeline's inputs are read (see the next test): read after that
    await dialog().getByText('Checking what the pipeline takes…').waitFor({ state: 'detached', timeout: 10000 });
    assert.match(await dialog().textContent(), /Prepared by the AI assistant: redeploy staging.*release.*environmentstaging/s);
    const before = gh.dispatched.length;
    await dialog().getByRole('button', { name: 'Run it' }).click();
    const res = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 20 });
    assert.equal(res.json?.sent, true, res.text);
    assert.equal(res.json?.ok, true, res.text);
    assert.equal(gh.dispatched.length, before + 1);
    assert.equal(gh.dispatched.at(-1).ref, 'release');
    // waiting `after` the change: for the run it started, to its end
    const waited = await c.mcp('watch', { source: 'ci', connection: 'gh', after: prep.json.id, timeout_seconds: 60 });
    assert.equal(waited.json?.ended, true, waited.text);
    // declined: nothing runs, and the assistant is told
    const no = await c.mcp('deploy_prepare', { kind: 'ci', name: 'gh', action: 'trigger', pipeline: '7', ref: 'main' });
    await dialog().waitFor({ timeout: 10000 });
    await dialog().getByRole('button', { name: 'Cancel', exact: true }).click();
    assert.equal((await c.mcp('read_result', { id: no.json.id, wait_seconds: 10 })).json.sent, false);
    assert.equal(gh.dispatched.length, before + 1);
    assert.ok((await c.mcp('deploy_prepare', { kind: 'ci', name: 'gl', action: 'trigger', pipeline: 'project', ref: 'main' })).error, 'prepared on an unmarked source');
    // one job's log, by its id, the token masked; the saved item named by `connection`
    const job = await c.mcp('ci_read', { connection: 'gh', pipeline: '7', run: '3000', job: '30000', lines: 2 });
    assert.equal(job.error, false, job.text);
    assert.match(job.json.text, /^auth failed for token=.*\nexit 1$/, job.text);
    assert.ok(!job.text.includes('GH-TOKEN-SECRET'), job.text);
    // a re-run names the run it acts on; one that is not this pipeline's cannot be confirmed
    const re = await c.mcp('deploy_prepare', { kind: 'ci', connection: 'gh', action: 'rerun', pipeline: '7', run: '3000', failed_only: true });
    assert.ok(re.json?.id, re.text);
    await dialog().waitFor({ timeout: 10000 });
    await shows(dialog().getByText('#2000', { exact: true }), dialog(), 10000);
    assert.match(await dialog().textContent(), /Branch\s*main/);
    await dialog().getByRole('button', { name: 'Cancel', exact: true }).click();
    const missing = await c.mcp('deploy_prepare', { kind: 'ci', connection: 'gh', action: 'cancel', pipeline: '7', run: '424242' });
    assert.ok(missing.json?.id, missing.text);
    await dialog().waitFor({ timeout: 10000 });
    await shows(dialog().getByText(/could not be read/), dialog(), 10000);
    assert.ok(await dialog().getByRole('button', { name: 'Cancel the run' }).isDisabled());
    await dialog().getByRole('button', { name: 'Cancel', exact: true }).click();
    // GitLab re-runs only what failed: a whole re-run is refused rather than shown as one
    const gl = await c.mcp('deploy_prepare', { kind: 'ci', connection: 'gl-ai', action: 'rerun', pipeline: 'project', run: '77', failed_only: false });
    assert.ok(gl.error && /GitLab re-runs only/.test(gl.text), gl.text);
    assert.deepEqual(page.errors, []);
  });

  it('hides a prepared trigger\'s values until its inputs are known, and Run it waits for the check', async () => {
    const PW = 'pw-NOT-ON-SCREEN-1';
    const shown = async () => (await dialog().textContent()) ?? '';
    // the kinds come slowly: every value hidden and nothing to confirm meanwhile
    jk.defsDelay = 2500;
    const slow = await c.mcp('deploy_prepare', { kind: 'ci', connection: 'jk-ai', action: 'trigger', pipeline: 'team/deploy', inputs: { ENV: 'staging', DEPLOY_PW: PW } });
    assert.ok(slow.json?.id, slow.text);
    await dialog().waitFor({ timeout: 10000 });
    await dialog().getByText('Checking what the pipeline takes…').waitFor({ timeout: 2000 });
    assert.ok(!(await shown()).includes(PW) && !(await shown()).includes('staging'), await shown());
    assert.ok(await dialog().getByRole('button', { name: 'Run it' }).isDisabled());
    // once known, only the password stays hidden
    await shows(dialog().getByText('staging', { exact: true }), dialog(), 10000);
    assert.ok(!(await shown()).includes(PW), await shown());
    assert.ok(await dialog().getByRole('button', { name: 'Run it' }).isEnabled());
    await dialog().getByRole('button', { name: 'Cancel', exact: true }).click();
    // they cannot be read: said, every value stays hidden until the user asks to see them
    jk.defsFail = true;
    const failed = await c.mcp('deploy_prepare', { kind: 'ci', connection: 'jk-ai', action: 'trigger', pipeline: 'team/deploy', inputs: { ENV: 'staging', DEPLOY_PW: PW } });
    assert.ok(failed.json?.id, failed.text);
    await dialog().waitFor({ timeout: 10000 });
    await shows(dialog().getByText(/could not be read.*values stay hidden/), dialog(), 10000);
    assert.ok(!(await shown()).includes(PW), await shown());
    await dialog().getByRole('button', { name: 'Show values' }).click();
    assert.ok((await shown()).includes(PW), await shown());
    await dialog().getByRole('button', { name: 'Cancel', exact: true }).click();
    jk.defsFail = false;
    assert.deepEqual(page.errors, []);
  });

  it('waits for a re-run on the same run id to end, not for the end it had before', async () => {
    // run 3000 failed a minute ago; its re-run shows only 1.5 s after it is asked for
    const re = await c.mcp('deploy_prepare', { kind: 'ci', connection: 'gh', action: 'rerun', pipeline: '7', run: '3000', failed_only: true });
    assert.ok(re.json?.id, re.text);
    await dialog().waitFor({ timeout: 10000 });
    await shows(dialog().getByText('#2000', { exact: true }), dialog(), 10000);
    await dialog().getByRole('button', { name: 'Re-run' }).click();
    await dialog().waitFor({ state: 'detached' });
    const waited = await c.mcp('watch', { source: 'ci', connection: 'gh', after: re.json.id, timeout_seconds: 60 });
    // the earlier end (failure) would have come back at once
    assert.equal(waited.json?.ended, true, waited.text);
    assert.match(waited.text, /success/, waited.text);
    assert.deepEqual(page.errors, []);
  });
});

// ---------- Kubernetes, on a real cluster ----------

describe('Kubernetes', { skip: !K8S && unproven('a rollout, its pods and events, restart, scale and roll back, pod logs, and the assistant') }, () => {
  const ns = `conduit-e2e-${process.pid}`;
  const kc = (...args) => execFileSync('kubectl', ['--kubeconfig', K8S, '-n', ns, ...args], { encoding: 'utf8' });
  let prodKubeconfig;
  const dir = tempDir('conduit-e2e-k8s');
  before(async () => {
    execFileSync('kubectl', ['--kubeconfig', K8S, 'create', 'namespace', ns]);
    kc('create', 'deployment', 'web', '--image=nginx:1.27-alpine', '--replicas=2');
    // prints, then fails: it crashes, and its log before the restart says why
    kc('create', 'deployment', 'worker', '--image=busybox:1.36', '--', 'sh', '-c', "echo starting worker; sleep 1; echo 'ERROR cannot reach the database'; exit 1");
    kc('rollout', 'status', 'deploy/web', '--timeout=180s');
    // the same cluster under a context named as production
    prodKubeconfig = join(dir, 'prod.yaml');
    writeFileSync(prodKubeconfig, readFileSync(K8S));
    execFileSync('kubectl', ['--kubeconfig', prodKubeconfig, 'config', 'rename-context', 'default', 'prod-eu']);
    await c.seed({
      'conduit.deploy.targets.v1': [
        { name: 'web', kubeconfig: K8S, context: 'default', namespace: ns, deployment: 'web', aiRead: true },
        { name: 'worker', kubeconfig: K8S, context: 'default', namespace: ns, deployment: 'worker', aiRead: true },
        { name: 'web-prod', kubeconfig: prodKubeconfig, context: 'prod-eu', namespace: ns, deployment: 'web' },
      ],
      'conduit.logs.sources.v1': [{ name: 'worker-pods', kind: 'pod', kubeconfig: K8S, context: 'default', namespace: ns, deployment: 'worker', pod: '', container: '', previous: false, back: '200', path: '', command: '', params: {}, zone: '0', aiRead: true }],
    });
    await page.reload();
    await page.getByRole('tab', { name: 'Deploy', exact: true }).click();
    await panel().getByRole('button', { name: 'Kubernetes', exact: true }).click();
  });
  after(() => {
    try {
      execFileSync('kubectl', ['--kubeconfig', K8S, 'delete', 'namespace', ns, '--wait=false']);
    } catch {
      /* gone already */
    }
    rmSync(dir, { recursive: true, force: true });
  });

  const followSaved = async (name) => {
    await panel().getByRole('button', { name: 'Stop' }).click().catch(() => {});
    await panel().getByLabel('Saved Deployments').selectOption(name);
    await panel().getByRole('button', { name: 'Follow' }).click();
    await panel().locator('.rollout-card').waitFor({ timeout: 20000 });
  };
  const card = () => panel().locator('.rollout-card');

  it('follows a rollout: its state, pods, revisions and events, live', async () => {
    await followSaved('web');
    await card().getByText('complete').waitFor({ timeout: 20000 });
    assert.match(await card().textContent(), /2\/2 updated.*2\/2 ready.*nginx:1\.27-alpine/s);
    assert.equal(await panel().locator('.pod-row').count(), 2);
    // a change made elsewhere shows up without asking
    kc('set', 'image', 'deploy/web', 'nginx=nginx:1.27.3-alpine');
    await panel().getByRole('cell', { name: /nginx:1\.27\.3-alpine/ }).waitFor({ timeout: 30000 });
    await card().getByText('complete').waitFor({ timeout: 120000 });
    assert.equal(await panel().locator('tr.row-current').filter({ hasText: '1.27.3' }).count(), 1);
  });

  it('says a rollout whose new pods keep failing will not finish by waiting, and shows why', async () => {
    await followSaved('worker');
    await card().getByRole('alert').filter({ hasText: /keep failing/ }).waitFor({ timeout: 90000 });
    await panel().locator('.pod-toggle').first().click();
    await panel().locator('.pod-detail').getByText(/Last run ended:/).waitFor({ timeout: 60000 });
    // its log before the restart, opened in the Logs panel
    await panel().locator('.pod-detail').getByRole('button', { name: 'Logs before the last restart' }).click();
    const logs = page.getByRole('tabpanel', { name: 'Logs' });
    await shows(logs.getByRole('log', { name: 'Log lines' }).getByText('ERROR cannot reach the database'), logs.locator('.right'), 20000);
    // picked in the Logs form, the crash-looping Deployment does not read as only "ready, complete":
    // a container ready between crashes once hid it there
    await logs.getByRole('button', { name: 'Pod', exact: true }).click();
    await logs.getByLabel('Kubeconfig').fill(K8S);
    await logs.getByLabel('Context').selectOption('default');
    await logs.getByLabel('Namespace').fill(ns);
    await logs.getByLabel('Deployment (or a pod below)').fill('worker');
    await logs.locator('.hint', { hasText: / ready · / }).getByText(/pods? (failing|crashed in the last few minutes)/).waitFor({ timeout: 30000 });
    await page.getByRole('tab', { name: 'Deploy', exact: true }).click();
  });

  it('restarts, scales and rolls back only through the confirmation', async () => {
    await followSaved('web');
    await card().getByText('complete').waitFor({ timeout: 60000 });
    const revision = () => Number(kc('get', 'deploy/web', '-o', 'jsonpath={.metadata.annotations.deployment\\.kubernetes\\.io/revision}'));
    const before = revision();
    // cancelled: nothing changes
    await card().getByRole('button', { name: 'Restart', exact: true }).click();
    await dialog().waitFor();
    await page.keyboard.press('Escape');
    await dialog().waitFor({ state: 'detached' });
    assert.equal(revision(), before);
    // confirmed: a new revision rolls out
    await card().getByRole('button', { name: 'Restart', exact: true }).click();
    await dialog().getByRole('button', { name: 'Restart', exact: true }).click();
    await dialog().waitFor({ state: 'detached' });
    await card().getByText(/Restart web — sent to the cluster/).waitFor();
    assert.equal(revision(), before + 1);
    await card().getByText('complete').waitFor({ timeout: 120000 });
    // a scale that is not a whole number is refused, not read as another one ("-1" once became 1)
    await card().getByLabel('Pods').fill('-1');
    assert.ok(await card().getByRole('button', { name: 'Scale' }).isDisabled());
    await card().getByText('The number of pods cannot be negative.').waitFor();
    // a large jump is allowed, with a warning, here and in the confirmation
    await card().getByLabel('Pods').fill('1000');
    await card().getByText(/adds 998 pods at once/).waitFor();
    await card().getByRole('button', { name: 'Scale' }).click();
    assert.match(await dialog().textContent(), /That adds 998 pods at once \(from 2 to 1000\)/);
    await dialog().getByRole('button', { name: 'Cancel', exact: true }).click();
    await dialog().waitFor({ state: 'detached' });
    // scale
    await card().getByLabel('Pods').fill('3');
    await card().getByRole('button', { name: 'Scale' }).click();
    await dialog().getByRole('button', { name: 'Scale to 3' }).click();
    await dialog().waitFor({ state: 'detached' });
    await card().getByText(/3\/3 ready/).waitFor({ timeout: 120000 });
    // roll back to the first image
    await panel().locator('tr', { hasText: 'nginx:1.27-alpine' }).getByRole('button', { name: 'Roll back to this' }).click();
    assert.match(await dialog().textContent(), /nginx:1\.27-alpine/);
    await dialog().getByRole('button', { name: /Roll back to revision/ }).click();
    await dialog().waitFor({ state: 'detached' });
    await panel().locator('tr.row-current', { hasText: 'nginx:1.27-alpine' }).waitFor({ timeout: 60000 });
    assert.equal(kc('get', 'deploy/web', '-o', 'jsonpath={.spec.template.spec.containers[0].image}'), 'nginx:1.27-alpine');
    await shot(page, 'conduit-e2e-deploy-k8s', { fullPage: true });
  });

  it('confirms a change only on the Deployment it was asked for', async () => {
    await followSaved('web');
    const revision = () => Number(kc('get', 'deploy/web', '-o', 'jsonpath={.metadata.annotations.deployment\\.kubernetes\\.io/revision}'));
    const before = revision();
    await card().getByRole('button', { name: 'Restart', exact: true }).click();
    await dialog().waitFor();
    // the assistant asks for a change elsewhere meanwhile: the open one is dropped, not moved
    const prep = await c.mcp('deploy_prepare', { kind: 'rollout', name: 'worker', action: 'restart', note: 'worker too' });
    await page.getByRole('alertdialog', { name: /worker/ }).waitFor({ timeout: 10000 });
    assert.equal(await page.getByRole('alertdialog').count(), 1);
    await dialog().getByRole('button', { name: 'Cancel', exact: true }).click();
    assert.equal((await c.mcp('read_result', { id: prep.json.id, wait_seconds: 10 })).json.sent, false);
    assert.equal(revision(), before, 'web was restarted');
  });

  it('follows the pods a rollout starts in the log of all pods', async () => {
    await followSaved('web');
    await card().getByText('complete').waitFor({ timeout: 120000 });
    const before = kc('get', 'pods', '-l', 'app=web', '-o', 'jsonpath={.items[*].metadata.name}').split(' ');
    await card().getByRole('button', { name: 'Logs of all pods' }).click();
    const logs = page.getByRole('tabpanel', { name: 'Logs' });
    await logs.getByRole('log', { name: 'Log lines' }).waitFor();
    kc('rollout', 'restart', 'deploy/web');
    kc('rollout', 'status', 'deploy/web', '--timeout=180s');
    const after = kc('get', 'pods', '-l', 'app=web', '-o', 'jsonpath={.items[*].metadata.name}').split(' ').filter((n) => n && !before.includes(n));
    assert.ok(after.length > 0);
    // nginx prints as it starts: a new pod's lines come in, its name shown beside each. One line of
    // each pod is shown: the list draws only the rows near its end, and a pod's may be above them
    const only = logs.getByLabel('Show lines with', { exact: true });
    await only.fill('start worker processes');
    const row = logs.getByRole('log', { name: 'Log lines' }).locator('.log-row', { has: page.locator('.log-pod', { hasText: after[0] }) }).first();
    await shows(row, logs.locator('.right'), 30000);
    // read apart from its pod's name, the line's own level counts: nginx's `[notice]` is info (a
    // `pod | ` in front of it once hid it, and every such line landed in "no level")
    const notice = logs.getByRole('log', { name: 'Log lines' }).locator('.log-row', { has: page.locator('.log-pod', { hasText: after[0] }), hasText: '[notice]' }).first();
    await notice.waitFor({ timeout: 30000 });
    assert.equal(await notice.locator('.log-lv').textContent(), 'info');
    await only.fill('');
    await page.getByRole('tab', { name: 'Deploy', exact: true }).click();
  });

  it('marks a production context in red where a change is confirmed', async () => {
    await followSaved('web-prod');
    await card().getByRole('button', { name: 'Restart', exact: true }).click();
    await dialog().waitFor();
    assert.equal(await dialog().evaluate((d) => d.classList.contains('confirm-prod')), true);
    assert.match(await dialog().textContent(), /production.*prod-eu/s);
    await dialog().getByRole('button', { name: 'Cancel', exact: true }).click();
  });

  it('pauses and resumes a rollout, and warns that an autoscaler undoes a scale', async () => {
    await followSaved('web');
    await card().getByText('complete').waitFor({ timeout: 120000 });
    const paused = () => kc('get', 'deploy/web', '-o', 'jsonpath={.spec.paused}');
    await card().getByRole('button', { name: 'Pause', exact: true }).click();
    await dialog().getByRole('button', { name: 'Pause the rollout' }).click();
    await dialog().waitFor({ state: 'detached' });
    await card().getByRole('button', { name: 'Resume', exact: true }).waitFor({ timeout: 30000 });
    assert.equal(paused(), 'true');
    await card().getByRole('button', { name: 'Resume', exact: true }).click();
    await dialog().getByRole('button', { name: 'Resume the rollout' }).click();
    await dialog().waitFor({ state: 'detached' });
    await card().getByRole('button', { name: 'Pause', exact: true }).waitFor({ timeout: 30000 });
    assert.notEqual(paused(), 'true');
    // an autoscaler sizes it: said on the rollout, and Scale warns it will be undone
    kc('autoscale', 'deploy/web', '--min=2', '--max=4', '--cpu-percent=80');
    try {
      await card().getByText(/Sized by the autoscaler/).waitFor({ timeout: 30000 });
      assert.match(await card().textContent(), /2 to 4 pods/);
      await card().getByLabel('Pods').fill('6');
      await card().getByRole('button', { name: 'Scale' }).click();
      await dialog().waitFor();
      assert.match(await dialog().textContent(), /keeps it between 2 and 4 pods: it will change this\s+back at once/);
      await dialog().getByRole('button', { name: 'Cancel', exact: true }).click();
    } finally {
      kc('delete', 'hpa', 'web');
    }
  });

  it('lets the assistant read rollouts and pod logs, wait for one, and prepare a change the user confirms', async () => {
    const r = await c.mcp('rollout_read', { target: 'worker' });
    assert.equal(r.error, false, r.text);
    assert.ok(r.json.deployment.failing.length > 0, r.text);
    assert.ok((await c.mcp('rollout_read', { target: 'web-prod' })).error, 'read a target the user did not mark');
    // pod logs, read from the cluster with no Logs tab open
    const lines = await c.mcp('logs_read', { source: 'worker-pods', lines: 50 });
    assert.match(lines.text, /starting worker/);
    // waiting: a crashing rollout is said to be stuck rather than waited out
    const stuck = await c.mcp('watch', { source: 'rollout', connection: 'worker', timeout_seconds: 120 });
    assert.equal(stuck.json?.stuck, true, stuck.text);
    const prep = await c.mcp('deploy_prepare', { kind: 'rollout', name: 'web', action: 'scale', replicas: 1, note: 'less load' });
    await dialog().waitFor({ timeout: 10000 });
    assert.match(await dialog().textContent(), /Prepared by the AI assistant: less load.*to 1/s);
    await dialog().getByRole('button', { name: 'Scale to 1' }).click();
    const res = await c.mcp('read_result', { id: prep.json.id, wait_seconds: 20 });
    assert.equal(res.json?.ok, true, res.text);
    // the wait is for this change: it ends on the rollout with one pod, not on the state before
    const done = await c.mcp('watch', { source: 'rollout', connection: 'web', after: prep.json.id, timeout_seconds: 120 });
    assert.equal(done.json?.ended, true, done.text);
    assert.equal(done.json.rollout.deployment.replicas, 1, done.text);
    assert.equal(kc('get', 'deploy/web', '-o', 'jsonpath={.spec.replicas}'), '1');
    assert.deepEqual(page.errors, []);
  });
});
