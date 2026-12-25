import { expect, it } from 'vitest';
import { windowShortcut } from './shortcuts';

const press = (key: string, mod: 'metaKey' | 'ctrlKey') => ({ key, metaKey: false, ctrlKey: false, altKey: false, shiftKey: false, [mod]: true });

it('takes ⌘ on a Mac and Ctrl elsewhere, never the other', () => {
  const mac = { mac: true, dialog: 'none' } as const;
  const pc = { mac: false, dialog: 'none' } as const;
  expect([windowShortcut(press('k', 'metaKey'), mac), windowShortcut(press('1', 'metaKey'), mac), windowShortcut(press('0', 'metaKey'), mac)]).toEqual(['goto', 0, 9]);
  // Ctrl+K deletes to the end of the line in a Mac text field
  expect([windowShortcut(press('k', 'ctrlKey'), mac), windowShortcut(press('1', 'ctrlKey'), mac)]).toEqual([null, null]);
  expect([windowShortcut(press('k', 'ctrlKey'), pc), windowShortcut(press('k', 'metaKey'), pc)]).toEqual(['goto', null]);
});

it('takes none while a dialog is open, but ⌘K still closes Go to…', () => {
  const at = (dialog: 'goto' | 'other') => ['k', '2'].map((k) => windowShortcut(press(k, 'metaKey'), { mac: true, dialog }));
  expect(at('other')).toEqual([null, null]);
  expect(at('goto')).toEqual(['goto', null]);
});
