import { expect, it } from 'vitest';
import { rowChange, shownColumns, type Tried } from './LookInto';

const tried = (rows: Tried['rows']): Tried => ({ verb: 'update', table: 't', affected: rows.length, key: ['id'], columns: ['id', 'n', 'who'], rows, notes: [] });

it('shows the key and what changes, and the whole row when it is new, deleted or half known', () => {
  const changed = { before: { id: 1, n: 1, who: 'a' }, after: { id: 1, n: 2, who: 'a' } };
  expect(shownColumns(tried([changed]))).toEqual(['id', 'n']);
  expect(shownColumns(tried([changed, { before: null, after: { id: 2, n: 0, who: 'b' } }]))).toEqual(['id', 'n', 'who']);
  // NULL and the text "" are different
  expect(shownColumns(tried([{ before: { id: 1, n: 1, who: null }, after: { id: 1, n: 1, who: '' } }]))).toEqual(['id', 'who']);
  expect([rowChange(changed), rowChange({ before: changed.before, after: null }), rowChange({ before: null, after: changed.after }), rowChange({ before: null, after: changed.after, alone: true })]).toEqual(['changed', 'gone', 'new', 'after']);
});
