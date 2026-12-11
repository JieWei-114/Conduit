import { describe, expect, it } from 'vitest';
import { BigNumber, formatJson, parseJson, stringifyJson } from './json';

const BODY = '{"id":1234567890123456789,"n":-9007199254740993,"ok":9007199254740991,"f":1.5,"s":"9999999999999999999","a":[12345678901234567890,{}],"e":[],"u":"\\u00e9 \\" x"}';

describe('formatJson', () => {
  it('keeps every digit, and writes strings as JSON.stringify does', () => {
    const pretty = formatJson(BODY, 2);
    expect(pretty).toContain('"id": 1234567890123456789');
    expect(pretty).toContain('-9007199254740993');
    expect(pretty).toContain('12345678901234567890');
    expect(pretty).toContain('"u": "é \\" x"');
    expect(JSON.parse(pretty)).toEqual(JSON.parse(BODY));
  });
  it('lays out like JSON.stringify for values that are safe', () => {
    const plain = '{"a":1,"b":[2,3],"c":{},"d":[],"e":{"f":"g"}}';
    expect(formatJson(plain, 2)).toBe(JSON.stringify(JSON.parse(plain), null, 2));
    expect(formatJson(' { "a" : [ 1 , 2 ] } ', 0)).toBe('{"a":[1,2]}');
  });
  it('throws on invalid JSON, like JSON.parse', () => {
    expect(() => formatJson('{"a":', 2)).toThrow();
  });
});

describe('parseJson', () => {
  it('keeps a "__proto__" key as a key', () => {
    const v = parseJson('{"__proto__":{"x":1},"id":12345678901234567890}') as Record<string, unknown>;
    expect(Object.keys(v)).toEqual(['__proto__', 'id']);
    expect((v as { x?: number }).x).toBeUndefined();
  });
  it('leaves strings that start with a private-use character alone', () => {
    const v = parseJson('["\\ue000abc","\uE000",12345678901234567890]') as unknown[];
    expect(v[0]).toBe('\uE000abc');
    expect(v[1]).toBe('\uE000');
  });
  it('handles deep nesting without overflowing the stack', () => {
    const deep = '['.repeat(20000) + '12345678901234567890' + ']'.repeat(20000);
    let v = parseJson(deep);
    for (let i = 0; i < 20000; i++) v = (v as unknown[])[0];
    expect(String(v)).toBe('12345678901234567890');
  });
  it('returns big integers as BigNumber with their digits, the rest as JSON.parse does', () => {
    const v = parseJson(BODY) as Record<string, unknown>;
    expect(v.id).toBeInstanceOf(BigNumber);
    expect(String(v.id)).toBe('1234567890123456789');
    expect(String(v.n)).toBe('-9007199254740993');
    expect(v.ok).toBe(9007199254740991);
    expect(v.f).toBe(1.5);
    expect(v.s).toBe('9999999999999999999');
    expect(String((v.a as unknown[])[0])).toBe('12345678901234567890');
    expect(v.u).toBe('é " x');
  });
  it('throws on invalid JSON', () => {
    expect(() => parseJson('[1,')).toThrow();
  });
});

describe('stringifyJson', () => {
  it('writes BigNumbers as bare numbers and leaves look-alike strings quoted', () => {
    const v = parseJson('{"id":12345678901234567890,"s":"12345678901234567890"}');
    expect(stringifyJson(v)).toBe('{"id":12345678901234567890,"s":"12345678901234567890"}');
    expect(stringifyJson(v, 2)).toBe('{\n  "id": 12345678901234567890,\n  "s": "12345678901234567890"\n}');
  });
});
