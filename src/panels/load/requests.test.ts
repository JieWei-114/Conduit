import { expect, it } from 'vitest';
import { against, changes, holdsSecret, readRequests } from './requests';

it('reads addresses, methods and curl commands, many in one box', () => {
  const r = readRequests("http://localhost:3000/a\nPOST localhost:3000/b\n\ncurl -X PUT http://x.test/c \\\n  -H 'X-A: 1' -d '{\"a\":1}'\n");
  expect(r).toMatchObject([
    { method: 'GET', url: 'http://localhost:3000/a' },
    { method: 'POST', url: 'http://localhost:3000/b' },
    { method: 'PUT', url: 'http://x.test/c', body: '{"a":1}' },
  ]);
  expect((r as any)[2].headers).toContainEqual(['X-A', '1']);
  expect((r as any[]).map(changes)).toEqual([false, true, true]);
  expect(readRequests('two words here')).toHaveProperty('error');
  expect(readRequests('  ')).toHaveProperty('error');
});

it('puts a curl command together again as it is sent, and knows a credential written out', () => {
  const r = readRequests("curl 'http://x.test/a?q=1&w=a%20b' -u me:pass --data-urlencode 'k=v w'");
  expect(r).toMatchObject([{ method: 'POST', url: 'http://x.test/a?q=1&w=a%20b' }]);
  expect((r as any)[0].headers).toContainEqual(['Authorization', 'Basic bWU6cGFzcw==']);
  expect(holdsSecret("curl http://x.test -H 'Authorization: Bearer abc123'")).toBe(true);
  expect(holdsSecret("curl http://x.test -H 'Authorization: Bearer {{token}}'")).toBe(false);
  expect(holdsSecret('http://x.test')).toBe(false);
  for (const s of ['http://x.test/?api_key=abc123', `curl http://x.test -d '{"password":"hunter2"}'`, 'curl http://x.test -d password=hunter2', "half a line\ncurl http://x.test -H 'Authorization: Bearer abc'"]) expect(holdsSecret(s), s).toBe(true);
  expect(holdsSecret(`curl http://x.test?page=2 -d '{"password":"{{pw}}","name":"a"}'`)).toBe(false);
});

it('calls two tests different only when they are', () => {
  expect([against(105, 100), against(150, 100), against(50, 100), against(5, 0)]).toEqual(['about the same', '50% slower', '50% faster', '']);
});
