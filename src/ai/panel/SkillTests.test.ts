import { expect, it } from 'vitest';
import { lineChanges } from './SkillTests';

it('shows only the lines that changed as changed', () => {
  expect(lineChanges('1\n2\n3', '1\n2b\n3\n4').map((l) => l.is[0] + l.line)).toEqual(['s1', 'o2', 'i2b', 's3', 'i4']);
  expect(lineChanges('a', 'a')).toEqual([{ line: 'a', is: 'same' }]);
});
