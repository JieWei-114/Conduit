import { describe, expect, it } from 'vitest';
import { judge, outcome, passes, pick, type Answer, type Check } from './checks';
import { parseJson } from './json';

const answer = (body: string, more: Partial<Answer> = {}): Answer => ({ ok: true, good: true, code: '200', label: '200 OK', headers: { 'Content-Type': 'application/json' }, body, cut: false, ms: 12, ...more });
const check = (what: Check['what'], path: string, op: Check['op'], value = ''): Check => ({ what, path, op, value });
const ok = (c: Check, a: Answer) => judge([c], a)[0].ok;

describe('checks', () => {
  it('reads a path as Extract does', () => {
    const doc = parseJson('{"a":[{"b":"x"}],"n":null}');
    expect(pick(doc, '$.a[0].b')).toBe('x');
    expect(pick(doc, 'a[1].b')).toBeUndefined();
    expect(pick(doc, 'n')).toBeNull();
    expect(pick(doc, 'constructor')).toBeUndefined();
    expect(pick(parseJson('[[1,2]]'), '[0][1]')).toBe(2);
  });

  it('tells two 64-bit ids apart that a number would round to the same', () => {
    const a = answer('{"id":9007199254740993}');
    expect(ok(check('json', 'id', 'is', '9007199254740993'), a)).toBe(true);
    expect(ok(check('json', 'id', 'is', '9007199254740992'), a)).toBe(false);
    expect(ok(check('json', 'id', 'over', '9007199254740992'), a)).toBe(true);
  });

  it('never passes on what it could not read', () => {
    expect(ok(check('json', 'a', 'gone'), answer('<html>'))).toBe(false);
    expect(ok(check('json', 'a', 'not', '1'), answer('{}'))).toBe(false);
    expect(ok(check('text', '', 'not', 'x'), answer('part', { cut: true }))).toBe(false);
    expect(ok(check('text', '', 'has', 'art'), answer('part', { cut: true }))).toBe(true);
    expect(ok(check('json', 'a', 'gone'), answer('', { ok: false }))).toBe(false);
  });

  it('counts a refusal answered with 200 as one when a check says so, and an expected 409 as passed', () => {
    const refused = answer('{"success":false}');
    expect(passes([], refused)).toBe(true);
    expect(passes([check('json', 'success', 'is', 'true')], refused)).toBe(false);
    const conflict = answer('', { good: false, code: '409' });
    expect(passes([], conflict)).toBe(false);
    expect(passes([check('status', '', 'is', '409')], conflict)).toBe(true);
    // a half-written check decides nothing
    expect(passes([check('status', '', 'is', '')], conflict)).toBe(false);
  });

  it('compares with what a variable holds', () => {
    expect(judge([check('json', 'who', 'is', '{{me}}')], answer('{"who":"p1"}'), (t) => t.replace('{{me}}', 'p1'))[0].ok).toBe(true);
  });

  it('fails a check whose variable has no value, rather than compare with its name', () => {
    const j = judge([check('json', 'id', 'not', '{{x}}')], answer('{"id":1}'), () => undefined)[0];
    expect(j).toMatchObject({ ok: false, unsure: true });
  });

  it('does not take text for a number', () => {
    expect(ok(check('json', 'code', 'is', '7'), answer('{"code":"007"}'))).toBe(false);
    expect(ok(check('json', 'code', 'is', '7'), answer('{"code":7.0}'))).toBe(true);
    expect(ok(check('status', '', 'is', '0200'), answer(''))).toBe(true);
  });

  it('knows a count cut at a limit is only the least there are', () => {
    const rows = (op: Check['op'], value: string) => ok(check('rows', '', op, value), answer('[]', { rows: 500, more: true, cut: true }));
    expect([rows('under', '1000'), rows('is', '500'), rows('is', '700'), rows('over', '100'), rows('over', '500'), rows('over', '900'), rows('not', '1')]).toEqual([false, false, false, true, true, false, true]);
    expect(ok(check('json', '[0].id', 'gone'), answer('[]', { cut: true }))).toBe(false);
  });

  it('calls an answer that never came unknown, not refused', () => {
    const json = [check('json', 'success', 'is', 'true')];
    expect(outcome(json, answer('', { ok: false }))).toBe('unknown');
    expect(outcome(json, answer('<html>', { good: false, code: '504', lost: true }))).toBe('unknown');
    expect(outcome(json, answer('{"success":tr', { cut: true }))).toBe('unknown');
    expect(outcome(json, answer('{"success":false}'))).toBe('refused');
    expect(outcome([], answer('', { good: false, code: '409' }))).toBe('refused');
  });
});
