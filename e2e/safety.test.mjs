// Safety checks: a site and a folder with planted weak spots, and clean ones beside them.
import assert from 'node:assert/strict';
import { after, before, describe, it } from 'node:test';
import { createServer } from 'node:http';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { launchBrowser, startConduit } from './lib/conduit.mjs';

let c, browser, page, panel, weak, sound, osv, asked, root;
const git = (dir, ...args) => {
  // a push runs this with GIT_DIR set: git would write to the repository that is pushed
  const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith('GIT_')));
  return execFileSync('/usr/bin/git', ['-c', 'user.name=t', '-c', 'user.email=t@example.com', '-c', 'commit.gpgsign=false', ...args], { cwd: join(root, dir), env, encoding: 'utf8' });
};
const at = (s) => `http://127.0.0.1:${s.address().port}`;
const listen = (f) => new Promise((r) => { const s = createServer(f).listen(0, '127.0.0.1', () => r(s)); });
const check = async (kind, body) => (await c.api(`/api/safety/${kind}`, { method: 'POST', body })).json;
const put = (dir, files) => {
  for (const [name, text] of Object.entries(files)) {
    mkdirSync(dirname(join(root, dir, name)), { recursive: true });
    writeFileSync(join(root, dir, name), text);
  }
  git(dir, 'init', '-q');
  git(dir, 'add', '-A', '-f');
  return join(root, dir);
};
const lock = (all) => JSON.stringify({ packages: Object.fromEntries(all.map(([n, version, from]) => [`node_modules/${n}`, { version, resolved: `https://${from}/${n}.tgz` }])) });
// written apart, so that this file holds no secret itself
const KEY = 'AKIA' + 'Q7RZT2MNP4KLWX3V';
const PASS = 'Tr0ub4dor' + '3x9';

before(async () => {
  weak = await listen((req, res) => {
    if (req.url === '/.env') {
      res.writeHead(200, { 'content-type': 'text/plain' });
      return res.end('NODE_ENV=production\nSECRET_KEY=abc123\n');
    }
    res.writeHead(200, { 'content-type': 'text/html', server: 'nginx/1.18.0', 'set-cookie': 'session=1; Path=/', ...(req.headers.origin && { 'access-control-allow-origin': req.headers.origin, 'access-control-allow-credentials': 'true' }) });
    res.end('<p>hi');
  });
  sound = await listen((_, res) => {
    res.writeHead(200, { 'content-type': 'text/html', 'content-security-policy': "default-src 'self'; frame-ancestors 'self'", 'x-content-type-options': 'nosniff', 'set-cookie': 'session=1; HttpOnly; SameSite=Lax' });
    res.end('<p>hi');
  });
  asked = [];
  osv = await listen((req, res) => {
    let body = '';
    req.on('data', (d) => (body += d));
    req.on('end', () => {
      if (req.url === '/v1/querybatch') {
        asked.push(...JSON.parse(body).queries);
        return res.end(JSON.stringify({ results: JSON.parse(body).queries.map((q) => (q.package.name === 'lodash' ? { vulns: [{ id: 'GHSA-aa' }, { id: 'GHSA-bb' }] } : {})) }));
      }
      const fixed = req.url.endsWith('aa') ? '4.17.19' : '4.17.21';
      res.end(JSON.stringify({ summary: `Trouble ${fixed}`, database_specific: { severity: req.url.endsWith('aa') ? 'HIGH' : 'LOW' }, affected: [{ package: { name: 'lodash', ecosystem: 'npm' }, ranges: [{ events: [{ introduced: '0' }, { fixed }] }] }] }));
    });
  });
  root = mkdtempSync(join(tmpdir(), 'conduit-safety-'));
  put('weak', {
    'src/pay.ts': `const id = '${KEY}';\nconst dbPassword = '${PASS}';\n`,
    'src/a.controller.ts': "@Controller()\nexport class A {\n  @Get('all')\n  all() {}\n\n  @UseGuards(G)\n  @Get('one')\n  one() {}\n}\n",
    '.env': 'A=1\n',
    'package.json': '{"name":"@acme/shop"}',
    'package-lock.json': lock([['lodash', '4.17.15', 'registry.npmjs.org'], ['ms', '2.1.3', 'registry.npmjs.org'], ['@acme/secret-plan', '1.0.0', 'registry.npmjs.org'], ['inhouse', '1.0.0', 'npm.acme.test']]),
  });
  put('sound', {
    'src/pay.ts': 'const id = process.env.AWS_KEY;\nconst dbPassword = config.get("password");\n',
    'src/main.ts': 'app.useGlobalGuards(new G());\n',
    'src/a.controller.ts': "@Controller()\nexport class A {\n  @Get('all')\n  all() {}\n}\n",
    '.env.example': 'A=\n',
    '.env.mock': 'A=1\n',
    'package-lock.json': lock([['ms', '2.1.3', 'registry.npmjs.org']]),
  });
  c = await startConduit({ env: { CONDUIT_TEST_OSV: at(osv), GIT_DIR: join(root, 'sound/.git') } });
  browser = await launchBrowser();
  page = await c.page(browser, { tab: 'Safety' });
  panel = page.getByRole('tabpanel', { name: 'Safety' });
});
after(async () => {
  await browser?.close();
  await c?.stop();
  for (const s of [weak, sound, osv]) s?.closeAllConnections(), s?.close();
  if (root) rmSync(root, { recursive: true, force: true });
});

describe('Safety', () => {
  it('names what a site leaves open, and finds nothing on one that is closed off', async () => {
    const { value } = await check('site', { url: at(weak) });
    assert.deepEqual(value.found.map((f) => f.level), ['high', 'high', 'medium', 'medium', 'low', 'low', 'low']);
    assert.ok(value.found.some((f) => /sensitive file/i.test(f.title) && f.where.endsWith('/.env')), 'the served .env is found');
    assert.ok(value.found.some((f) => /every site read/.test(f.title)));
    assert.deepEqual((await check('site', { url: at(sound) })).value.found, []);
    assert.match((await check('site', { url: 'http://127.0.0.1:1' })).error, /could not be reached/);
  });

  // started where GIT_DIR names another repository, as a git hook does: the folder's own is read
  it('finds the planted secrets, the open handler and the kept settings file, and nothing in clean code', async () => {
    const r = await check('folder', { path: join(root, 'weak') });
    assert.deepEqual(r.value.found.map((f) => f.where).sort(), ['.env', 'src/a.controller.ts:3', 'src/pay.ts:1', 'src/pay.ts:2']);
    assert.ok(!JSON.stringify(r).includes(KEY) && !JSON.stringify(r).includes(PASS), 'a secret is repeated');
    assert.deepEqual((await check('folder', { path: join(root, 'sound') })).value.found, []);
    assert.match((await check('folder', { path: '~' })).error, /one project/);
  });

  it('asks about public packages alone, and says the version that mends all of it', async () => {
    const { value } = await check('packages', { path: join(root, 'weak') });
    assert.deepEqual(asked.map((q) => q.package.name).sort(), ['lodash', 'ms']);
    assert.match(value.note, /Not asked about, as they are not public: @acme, inhouse/);
    assert.equal(value.found.length, 1);
    assert.equal(value.found[0].level, 'high');
    assert.match(value.found[0].fix, /4\.17\.21 or later/);
    assert.deepEqual((await check('packages', { path: join(root, 'sound') })).value.found, []);
  });

  it('finds a secret that was taken out of the code, and runs nothing the repository names', async () => {
    const ran = join(root, 'ran');
    put('past', { 'src/a.ts': `const id = '${KEY}';\n`, '.gitattributes': '*.ts diff=x\n' });
    git('past', 'commit', '-qm', 'one');
    writeFileSync(join(root, 'past/src/a.ts'), `const id = env.ID;\nconst dbPassword = '${PASS}';\n`);
    git('past', 'commit', '-qam', 'two');
    for (const name of ['diff.x.textconv', 'diff.external', 'core.fsmonitor', 'gpg.program']) git('past', 'config', name, `touch ${ran}; cat`);
    git('past', 'config', 'log.showSignature', 'true');
    const r = await check('history', { path: join(root, 'past') });
    // the one that is still there is for the check of the code
    assert.equal(r.value.found.length, 1);
    assert.match(r.value.found[0].where, /^src\/a\.ts, commit \w+ of \d{4}-/);
    assert.ok(!JSON.stringify(r).includes(KEY), 'a secret is repeated');
    assert.ok(!existsSync(ran), "a program from the repository's settings was run");
    assert.match((await check('history', { path: mkdtempSync(join(root, 'none-')) })).error, /no history/);
  });

  it('says what is new and what is gone, and leaves out what was set aside until it is brought back', async () => {
    const path = put('grows', { 'a.ts': 'exec(`ls ${x}`);\n', 'b.ts': 'const v = eval(x);\n' });
    const first = (await check('folder', { path })).value;
    assert.deepEqual([first.since, first.found.map((f) => f.new)], [null, [false, false]]);
    const shell = first.found.find((f) => f.where === 'a.ts:1');
    await check('aside', { kind: 'folder', of: first.of, id: shell.id, on: true });
    // the same line further down is the same one; a new one beside it is not hidden with it
    writeFileSync(join(path, 'a.ts'), '\n\nexec(`rm ${y}`);\nexec(`ls ${x}`);\n');
    writeFileSync(join(path, 'b.ts'), '');
    const next = (await check('folder', { path })).value;
    assert.deepEqual(next.found.map((f) => [f.where, f.new]), [['a.ts:3', true]]);
    assert.deepEqual(next.aside.map((f) => f.where), ['a.ts:4']);
    assert.deepEqual(next.mended, ['Possible code injection (b.ts:1)']);
    await check('aside', { kind: 'folder', of: first.of, id: shell.id, on: false });
    assert.equal((await check('folder', { path })).value.found.length, 2);
    assert.ok(!readFileSync(join(c.dir, 'conduit-safety.json'), 'utf8').includes(PASS), 'a secret is kept');
  });

  it('calls a check passed only where there was something to read and all of it was read', async () => {
    const path = put('partly', {
      'a.py': 'x = 1\n',
      'chart/templates/a.yaml': 'apiVersion: v1\nkind: Pod\nmetadata: {{ .Values.x }}\n  - a: [\n',
      'big.py': '#' + 'x'.repeat(1024 * 1024 + 1),
      'Dockerfile': 'FROM scratch\nUSER 1\n',
    });
    const of = async (kind, body) => Object.fromEntries((await check(kind, body)).value.checks.map((c) => [c.id, [c.looked, c.unread]]));
    const code = await of('folder', { path });
    assert.deepEqual([code.docker, code.kubernetes, code.shell, code.storage, code.guards], [[1, 0], [0, 1], [1, 1], [0, 0], [0, 0]]);
    const site = await of('site', { url: at(sound) });
    assert.deepEqual([site.cookies, site.certificate], [[1, 0], [0, 0]]);
    // every check that reports is in the list, once
    const { checks, beyond } = (await c.api('/api/safety/checks')).json.value;
    assert.deepEqual(checks.filter((x) => x.kind === 'folder').map((x) => x.id).sort(), Object.keys(code).sort());
    assert.ok(beyond.length > 0 && beyond.every((b) => b.name && b.how));
  });

  it('imports a ZAP report, leaves out the informational alerts, and tidies the text', async () => {
    const report = join(root, 'zap.json');
    writeFileSync(
      report,
      JSON.stringify({
        site: [
          {
            '@name': 'http://localhost:5199',
            alerts: [
              { name: 'SQL Injection', riskcode: '3', desc: '<p>bad &amp; worse</p>', solution: '<p>use params</p>', instances: [{ uri: 'http://localhost:5199/a' }, { uri: 'http://localhost:5199/b' }] },
              { name: 'Info note', riskcode: '0', desc: '<p>x</p>', solution: '', instances: [{ uri: 'http://localhost:5199/c' }] },
            ],
          },
        ],
      }),
    );
    const { value } = await check('scan', { path: report });
    assert.equal(value.found.length, 1);
    assert.deepEqual([value.found[0].level, value.found[0].title], ['high', 'SQL Injection']);
    assert.match(value.found[0].where, /\/a \(\+1 more\)/);
    assert.equal(value.found[0].why, 'bad & worse');
    assert.match((await check('scan', { path: join(root, 'nope.json') })).error, /could not read/);
    writeFileSync(join(root, 'bad.json'), '{"notzap":1}');
    assert.match((await check('scan', { path: join(root, 'bad.json') })).error, /not a ZAP/);
  });

  it('shows it by how urgent it is, and makes one a task', async () => {
    await panel.getByLabel('Folder').fill(join(root, 'weak'));
    await panel.getByRole('button', { name: 'Check the code' }).click();
    const found = panel.getByRole('region', { name: 'The code' });
    await found.getByRole('button', { name: 'Mend now (2)' }).waitFor();
    await found.getByRole('button', { name: 'Mend soon (2)' }).click();
    await found.getByText('all has no access check').click();
    await found.getByRole('button', { name: 'Make it a task' }).click();
    await found.getByText(/Task T\d+ is in the AI panel/).waitFor();
    await found.getByRole('button', { name: 'Set aside' }).click();
    await found.getByRole('button', { name: 'Mend soon (1)' }).waitFor();
    await found.getByText('Set aside (1)').click();
    await found.getByRole('button', { name: 'Bring back' }).click();
    await found.getByRole('button', { name: 'Mend soon (2)' }).waitFor();
    // the list: what passed, what is to look at (and takes there), what was not run, what is not covered
    const row = (name) => panel.getByRole('group', { name: 'Checks: The code' }).getByRole('listitem').filter({ hasText: name });
    await row('Command injection').getByText('Pass').waitFor();
    await row('Dockerfile settings').getByText('Nothing to check').waitFor();
    await panel.getByRole('group', { name: 'Checks: Its history' }).getByText('Not run yet').waitFor();
    await panel.getByRole('group', { name: 'Checks: Not covered' }).getByText('Broken access control (IDOR)').waitFor();
    await row('Hardcoded secrets').getByRole('button', { name: '2 to look at' }).click();
    assert.equal(await found.locator('li code').count(), 2);
    await found.getByRole('button', { name: 'Show all' }).click();
  });
});
