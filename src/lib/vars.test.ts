import { describe, expect, it } from 'vitest';
import { NO_REQUEST_VARS, previewVars, sentWithoutVars } from './vars';

describe('previewVars', () => {
  const env = { name: 'dev', vars: [{ name: 'host', value: '127.0.0.1:8080', secret: false }, { name: 'token', value: 's3cret-value', secret: true }] };

  it('fills plain variables and never shows a secret one', () => {
    const out = previewVars('http://{{host}}/v1?t={{ token }}', env, NO_REQUEST_VARS);
    expect(out).toBe('http://127.0.0.1:8080/v1?t=•••');
    expect(out).not.toContain('s3cret');
  });

  it("keeps computed, unknown and escaped names as written, and the request's own value wins", () => {
    const req = { ...NO_REQUEST_VARS, vars: [{ name: 'host', value: 'override', secret: false }], computed: [{ name: 'sig', recipe: 'r', secret: true }] };
    expect(previewVars('{{host}} {{sig}} {{nope}} \\{{host}}', env, req)).toBe('override {{sig}} {{nope}} \\{{host}}');
  });

  it('keeps a name a computed value provides as written, though the environment has it too', () => {
    // Send uses the computed value, so the preview must not show the environment's
    const req = { ...NO_REQUEST_VARS, computed: [{ name: 'host', recipe: 'r', secret: false }] };
    expect(previewVars('http://{{host}}/x', env, req)).toBe('http://{{host}}/x');
  });

  it('takes the secrecy of the value that wins: a request secret over a plain environment value', () => {
    const req = { ...NO_REQUEST_VARS, vars: [{ name: 'host', value: 'hidden-host', secret: true }] };
    expect(previewVars('{{host}}', env, req)).toBe('•••');
  });
});

describe('sentWithoutVars', () => {
  it('gives the text as sent when it references no variable, and null when it does', () => {
    // a template payload whose braces were escaped went out with them, backslashes gone
    expect(sentWithoutVars('{"tpl":"\\{{name}}"}')).toBe('{"tpl":"{{name}}"}');
    expect(sentWithoutVars('plain')).toBe('plain');
    expect(sentWithoutVars('{{token}}')).toBeNull();
    expect(sentWithoutVars('a {{ b }} and \\{{c}}')).toBeNull();
  });
});
