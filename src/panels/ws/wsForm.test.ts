import { describe, expect, it } from 'vitest';
import { AUTH_DEFAULTS } from '../../components/AuthBox';
import { credentialValues, DEFAULTS, emitBody, messageBytes, unsaved, type WsForm } from './wsForm';

const form = (f: Partial<WsForm>): WsForm => ({ ...DEFAULTS, ...f });

describe('a WS/SSE draft', () => {
  it('keeps no literal credential, but keeps references and everything else', () => {
    // Arrange
    const f = form({
      url: 'wss://h.test/live',
      headers: 'authorization: Bearer s3cret-token\nx-api-key: {{key}}\nx-client: conduit\nx-token: Bearer {{tok}}',
      sioQuery: 'token=abc123&room=1&sig={{sig}}',
      sioAuth: '{"token":"literal-1","user":"ann","nested":{"password":"pw-2"},"ref":{"secret":"{{s}}"}}',
      auth: { ...AUTH_DEFAULTS, bearer: 'box-token' },
      vars: { vars: [{ name: 'tok', value: 'v-secret', secret: true }, { name: 'host', value: 'h', secret: false }], computed: [], extract: [] },
    });
    // Act
    const kept = unsaved(f);
    // Assert
    expect(kept.headers).toBe('authorization: \nx-api-key: {{key}}\nx-client: conduit\nx-token: Bearer {{tok}}');
    expect(kept.sioQuery).toBe('token=&room=1&sig={{sig}}');
    expect(JSON.parse(kept.sioAuth)).toEqual({ token: '', user: 'ann', nested: { password: '' }, ref: { secret: '{{s}}' } });
    expect(kept.auth).toEqual(AUTH_DEFAULTS);
    expect(kept.vars.vars.find((v) => v.name === 'tok')?.value).toBe('');
    expect(kept.vars.vars.find((v) => v.name === 'host')?.value).toBe('h');
    expect(kept.url).toBe(f.url);
  });

  it('keeps an auth JSON without credentials as written, and drops one that is not JSON', () => {
    expect(unsaved(form({ sioAuth: '{ "room": 1 }' })).sioAuth).toBe('{ "room": 1 }');
    expect(unsaved(form({ sioAuth: 'raw-token' })).sioAuth).toBe('');
    expect(unsaved(form({ sioAuth: '{{auth}}' })).sioAuth).toBe('{{auth}}');
  });
});

describe('the credentials of a WS/SSE form', () => {
  it('are every value the assistant and a copy must not see', () => {
    const v = credentialValues(
      form({
        headers: 'Authorization: Bearer hdr-secret\nx-client: conduit',
        sioQuery: 'access_token=q%20secret&room=1',
        sioAuth: '{"token":"auth-json-secret","room":"lobby"}',
        auth: { ...AUTH_DEFAULTS, type: 'basic', basicUser: 'ann', basicPass: 'pass-word' },
      }),
    );
    expect(v).toEqual(expect.arrayContaining(['Bearer hdr-secret', 'hdr-secret', 'q secret', 'auth-json-secret', 'pass-word']));
    expect(v).not.toContain('conduit');
    expect(v).not.toContain('lobby');
  });

  it('leave references out: they are not secret themselves', () => {
    expect(credentialValues(form({ headers: 'authorization: Bearer {{token}}' }))).toEqual([]);
  });
});

describe('a binary WebSocket message', () => {
  it('is read from hex or base64, or says why not', () => {
    expect([...(messageBytes('48 65 6c 6c 6f', 'hex') as Uint8Array)]).toEqual([72, 101, 108, 108, 111]);
    expect([...(messageBytes('0xff00', 'hex') as Uint8Array)]).toEqual([255, 0]);
    expect(messageBytes('abc', 'hex')).toMatch(/odd number/);
    expect(messageBytes('zz', 'hex')).toMatch(/not hex/);
    expect([...(messageBytes('SGk=', 'base64') as Uint8Array)]).toEqual([72, 105]);
    expect(messageBytes('***', 'base64')).toMatch(/not base64/);
  });
});

describe('a Socket.IO event', () => {
  it('sends its payload as written: a 64-bit id keeps every digit', () => {
    expect(emitBody('order "x"', '{"id": 1234567890123456789, "p": 1.10}')).toBe('["order \\"x\\"",{"id": 1234567890123456789, "p": 1.10}]');
    expect(emitBody('ping', ' ')).toBe('["ping",{}]');
    expect(emitBody('ping', '{"id":')).toBeNull();
  });
});
