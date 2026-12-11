import { describe, expect, it } from 'vitest';
import rules from './command-rules.json';
import { stripAnsi, writesThings } from './commandRules';

// The panel reads these rules with JavaScript's regular expressions and the server with Rust's;
// both must flag the same commands (the server's list is in commands.rs).
const flags = (command: string) => new RegExp(rules.rules.join('|'), 'i').test(command.replace(/["'\\]/g, ''));

describe('command rules', () => {
  it('flag the commands that can run a value', () => {
    for (const c of [
      'eval {{a}}',
      'bash -euo pipefail -c "x {{q}}"',
      'BASH -c "x {{q}}"',
      'ssh host "grep {{q}}"',
      'git -c core.pager={{x}} log',
      'tar -I {{x}} -xf a.tar',
      'find . -exec {{x}} +',
      'a=1 {{tool}}',
      'echo x | {{tool}}',
      'x=`{{tool}}`',
      '[ -v {{a}} ]',
      'node -p {{a}}',
      'sed {{x}} file',
      'kubectl exec p -- {{x}}',
    ])
      expect(flags(c), c).toBe(true);
  });

  it('leave ordinary commands alone', () => {
    for (const c of [
      'echo {{a}}',
      'curl -v {{url}}',
      'curl -I {{url}}',
      'grep -v {{p}} file',
      'kubectl get pods --watch -n {{ns}}',
      'cat ~/.ssh/{{f}}',
      'ping -c {{n}} host',
    ])
      expect(flags(c), c).toBe(false);
  });
});

// The same commands the server's test names (commands.rs), so both sides agree on what changes things.
describe('commands that change things', () => {
  it('are named, with what gave them away', () => {
    for (const c of [
      'kubectl -n {{ns}} delete pod {{p}}',
      'kubectl --context prod rollout restart deploy/api',
      'helm upgrade api ./chart',
      'git -C ~/repo push origin main',
      'rm -rf {{dir}}',
      'ls | xargs rm',
      'psql -c "DROP TABLE users"',
      "mongosh --eval 'db.users.deleteMany({})'",
      'curl -X DELETE {{url}}',
      'curl -sSo out.json {{url}}',
      'echo {{a}} > out.txt',
      'date >> log.txt',
      'docker compose -f x.yml down',
      'terraform apply -auto-approve',
      'sed -i s/a/b/ f',
    ])
      expect(writesThings(c), c).not.toBeNull();
    expect(writesThings('kubectl delete pod x')).toBe('kubectl delete');
    expect(writesThings('kubectl get pods > pods.txt')).toBe('> pods.txt');
  });

  it('leave reading commands alone', () => {
    for (const c of [
      'kubectl -n {{ns}} get pods -l app={{app}}',
      'kubectl logs deploy/api --tail 200',
      'git -C {{repo}} log --oneline -5',
      'curl -fsSL {{url}}',
      "jq '.[] | select(.n > 5)' f.json",
      'make test 2>&1 >/dev/null',
      'cmd 2>/dev/null',
      'helm list -A',
      'docker ps --filter name={{n}}',
      'aws s3 ls s3://bucket',
      'redis-cli -h h --scan',
    ])
      expect(writesThings(c), c).toBeNull();
  });

  it('show coloured output as its text', () => {
    expect(stripAnsi('\x1b[1;31merror\x1b[0m: \x1b]8;;http://x\x07link\x1b]8;;\x07 done')).toBe('error: link done');
  });
});
