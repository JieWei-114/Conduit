import { describe, expect, it } from 'vitest';
import { dirProblem, formProblems, portProblem } from './settingsForm';

describe('Settings form', () => {
  it('refuses ports out of range, not numbers or below 1024, before Save', () => {
    for (const bad of ['70000', 'abc', '80', '1023', '7788.5']) expect(portProblem(bad, 'Port')).toContain('from 1024 to 65535');
    expect(portProblem('', 'Port')).toBe('');
    expect(portProblem('65535', 'Port')).toBe('');
  });

  it('refuses a relative data folder', () => {
    expect(dirProblem('data/conduit')).toContain('full path');
    expect(dirProblem('~/conduit')).toBe('');
    expect(dirProblem('/tmp/x')).toBe('');
    expect(dirProblem('')).toBe('');
  });

  it('refuses the receiver on the main port', () => {
    expect(formProblems({ port: '9000', webhookPort: '9000', dataDir: '' }, 7788).webhookPort).toContain('port of its own');
    expect(formProblems({ port: '', webhookPort: '7788', dataDir: '' }, 7788).webhookPort).toContain('port of its own');
    expect(formProblems({ port: '9000', webhookPort: '9001', dataDir: '' }, 7788)).toEqual({ port: '', webhookPort: '', dataDir: '' });
  });
});
