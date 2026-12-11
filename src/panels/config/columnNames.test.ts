import { describe, expect, it } from 'vitest';
import { columnNames } from './columnNames';

const file = (key: string, path: string) => ({ key, label: path.split('/').pop()!, form: { kind: 'file' as const, path, command: '', params: {} } });

describe('columnNames', () => {
  it('tells two files of the same name apart by the shortest end of their paths', () => {
    // Arrange
    const loaded = [file('u:0', '/srv/staging/app/.env'), file('u:1', '/srv/prod/app/.env'), file('u:2', '/etc/app.yaml')];
    // Act
    const names = columnNames(loaded);
    // Assert
    expect(names.get('u:0')).toBe('staging/app/.env');
    expect(names.get('u:1')).toBe('prod/app/.env');
    expect(names.get('u:2')).toBe('app.yaml');
  });

  it('keeps a saved name, and names a command by its parameters', () => {
    const names = columnNames([
      { key: 's:prod', label: 'prod', form: { kind: 'file', path: '/x/.env', command: '', params: {} } },
      { key: 'u:3', label: 'get-cm', form: { kind: 'command', path: '', command: 'get-cm', params: { ns: 'prod' } } },
    ]);
    expect(names.get('s:prod')).toBe('prod');
    expect(names.get('u:3')).toBe('get-cm (ns=prod)');
  });

  it('writes the whole path when even that is shared', () => {
    const names = columnNames([file('u:0', '/a/.env'), file('u:1', '/a/.env')]);
    expect(names.get('u:0')).toBe('/a/.env');
  });
});
