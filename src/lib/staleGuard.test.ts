import { describe, expect, it } from 'vitest';
import { movedScopes, StaleGuard } from './staleGuard';

describe('a stale answer', () => {
  it('is one asked for before the same thing was asked again, or its scope was dropped', () => {
    // Arrange
    const g = new StaleGuard();
    const list = g.begin('tab1', 'list');
    const read = g.begin('tab1', 'read');
    const other = g.begin('tab2', 'list');
    // Act + Assert: asked again, only the newer is wanted
    const again = g.begin('tab1', 'list');
    expect([list(), again(), read(), other()]).toEqual([false, true, true, true]);
    // one kind of call dropped, then the whole scope
    g.drop('tab1', 'read');
    expect([again(), read()]).toEqual([true, false]);
    g.drop('tab1');
    expect([again(), other()]).toEqual([false, true]);
    // a call begun after the drop does not bring an older one back
    expect([g.begin('tab1', 'list')(), again()]).toEqual([true, false]);
  });

  it('follows each scope to another server, or to its end', () => {
    expect(movedScopes({ '1': 'staging', '2': 'staging', '3': 'x' }, { '1': 'prod', '2': 'staging', '4': 'new' })).toEqual(['1', '3']);
  });
});
