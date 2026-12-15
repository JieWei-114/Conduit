import { describe, expect, it } from 'vitest';
import { descriptionOf, isAsk, readKept, tilde, type CheckAnswer } from './claude';

describe('what the MCP & plugins page keeps', () => {
  it('reads saved data of any shape without breaking the page', () => {
    // Arrange: nothing, broken JSON, the wrong kinds, a picked project no longer listed
    const empty = { projects: [], project: null, notes: {}, found: {} };
    // Act / Assert
    expect(readKept(null)).toEqual(empty);
    expect(readKept('{nope')).toEqual(empty);
    expect(readKept('[1]')).toEqual({ ...empty });
    expect(readKept(JSON.stringify({ projects: ['/a', 3, '', '/a', '/b'], project: '/gone', notes: { k: 'x', n: 5 }, found: 'no' }))).toEqual({
      projects: ['/a', '/b'],
      project: null,
      notes: { k: 'x' },
      found: {},
    });
  });

  it("shows the user's description over the server's own, and an empty one left on purpose", () => {
    const kept = { projects: [], project: null, notes: { a: 'mine', b: '' }, found: { c: 'from a check' } };
    expect(descriptionOf('a', 'its own', kept)).toEqual({ text: 'mine', mine: true });
    expect(descriptionOf('b', 'its own', kept)).toEqual({ text: '', mine: true });
    expect(descriptionOf('c', null, kept)).toEqual({ text: 'from a check', mine: false });
    expect(descriptionOf('d', 'its own', kept)).toEqual({ text: 'its own', mine: false });
  });

  it('writes paths under the home folder as ~/…, and only whole folders', () => {
    expect(tilde('/Users/me/.claude.json', '/Users/me')).toBe('~/.claude.json');
    expect(tilde('/Users/meow/x', '/Users/me')).toBe('/Users/meow/x');
    expect(tilde('/etc/x', null)).toBe('/etc/x');
  });

  it('tells a check that asks first from one that ran', () => {
    const ran: CheckAnswer = { reachable: true, needsAuth: false, tools: 1, toolNames: ['a'], server: null, description: null, error: null, ms: 3 };
    const asks: CheckAnswer = { ask: { kind: 'command', text: 'touch x', cwd: '/p', vars: [], env: [], headers: [], why: 'w', remember: true, fingerprint: 'f' } };
    expect(isAsk(ran)).toBe(false);
    expect(isAsk(asks)).toBe(true);
  });
});
