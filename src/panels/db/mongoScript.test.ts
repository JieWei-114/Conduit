import { describe, expect, it } from 'vitest';
import { cleanUrl, isMongoScript } from './dbText';

describe('isMongoScript', () => {
  it('tells a script from the JSON the panel takes, a broken one included', () => {
    for (const q of ['const a = 1', '// note\ndb.c.find()', 'use app', ' db.c.drop()']) expect(isMongoScript(q), q).toBe(true);
    for (const q of ['', '  ', '{"collection":"c"}', '\n{ "collection": ', '[]']) expect(isMongoScript(q), q).toBe(false);
  });
});

describe('cleanUrl', () => {
  it('drops the quotes around a URL and leaves a key=value string its own', () => {
    expect(cleanUrl('mongodb://h/db?w=majority"')).toBe('mongodb://h/db?w=majority');
    expect(cleanUrl(' "postgres://h/db" ')).toBe('postgres://h/db');
    expect(cleanUrl("host=h password='a b'")).toBe("host=h password='a b'");
  });
});
