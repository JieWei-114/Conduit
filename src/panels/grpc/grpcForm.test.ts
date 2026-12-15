import { describe, expect, it } from 'vitest';
import { AUTH_DEFAULTS } from '../../components/AuthBox';
import { authLineOverridden, badMetadataLines, grpcurlOf, hasMetadata, headersOf, portProblem, timeoutProblem } from './grpcForm';
import { maskProtoText } from '../../lib/share';

describe('gRPC metadata', () => {
  it('sends one authorization, the Auth box winning over a typed line in any case', () => {
    // Arrange: both a metadata line and the Auth box name a credential
    const f = { extraHeaders: 'Authorization: Bearer typed\nX-Tenant: 7', auth: { ...AUTH_DEFAULTS, type: 'bearer' as const, bearer: 'boxed' } };
    // Act
    const h = headersOf(f);
    // Assert: one key, lowercased, the same one every send
    expect(h).toEqual({ authorization: 'Bearer boxed', 'x-tenant': '7' });
    expect(authLineOverridden(f)).toBe(true);
  });

  it('keeps a typed authorization line when the Auth box is empty', () => {
    const f = { extraHeaders: 'authorization: Bearer typed', auth: AUTH_DEFAULTS };
    expect(headersOf(f)).toEqual({ authorization: 'Bearer typed' });
    expect(authLineOverridden(f)).toBe(false);
  });
});

describe('gRPC form checks', () => {
  it('takes a timeout of whole milliseconds above 0 only', () => {
    expect(timeoutProblem('15000')).toBe('');
    for (const bad of ['-5', '1.5', '0', '', 'abc']) expect(timeoutProblem(bad)).not.toBe('');
  });

  it('takes a port from 1 to 65535, unless Host carries one or it is a variable', () => {
    expect(portProblem('localhost', '50051')).toBe('');
    expect(portProblem('localhost', '')).toBe('');
    expect(portProblem('localhost', '70000')).not.toBe('');
    expect(portProblem('localhost', 'x')).not.toBe('');
    expect(portProblem('localhost:9000', 'x')).toBe('');
    expect(portProblem('h', '{{port}}')).toBe('');
  });
});

describe('Copy as grpcurl', () => {
  const base = {
    target: 'localhost:50051',
    plaintext: true,
    method: 'pkg.Users/Get',
    headers: { authorization: 'Bearer s3cret', 'x-tenant': '7' },
  };

  it('masks credentials unless asked, and sends the body on stdin', () => {
    const cmd = grpcurlOf({ ...base, body: '{"id": "1", "api_key": "k-123"}' });
    expect(cmd).toContain('-plaintext');
    expect(cmd).toContain("-H 'authorization: Bearer •••'");
    expect(cmd).toContain("-H 'x-tenant: 7'");
    expect(cmd).not.toContain('s3cret');
    expect(cmd).not.toContain('k-123');
    expect(cmd).toContain("-d @ \\\n  'localhost:50051' \\\n  'pkg.Users/Get' <<'GRPC_BODY'\n");
    const shown = grpcurlOf({ ...base, body: '{"id": "1"}', reveal: true });
    expect(shown).toContain('Bearer s3cret');
  });

  it('names a .proto file, TLS choices and protobuf text', () => {
    const cmd = grpcurlOf({ ...base, plaintext: false, skipVerify: true, authority: 'api.internal', body: 'id: "1"', proto: { root: '~/protos', file: 'a/b.proto' }, timeoutMs: '1500' });
    expect(cmd).toContain('-insecure');
    expect(cmd).toContain("-authority 'api.internal'");
    expect(cmd).toContain("-import-path '~/protos'");
    expect(cmd).toContain("-proto 'a/b.proto'");
    expect(cmd).toContain('-max-time 1.5');
    expect(cmd).toContain('-format text');
  });

  it('sends {} when there is no body', () => {
    expect(grpcurlOf({ ...base, body: '' })).toContain("-d '{}'");
  });
});

describe('protobuf text for the assistant', () => {
  it('blanks credential-named fields at any depth and keeps the rest', () => {
    const text = 'user {\n  name: "ann"\n  access_token: "tok-1"\n  api_key: \'k\'\n}\nsession_id: 42';
    const out = maskProtoText(text);
    expect(out).toContain('name: "ann"');
    expect(out).not.toContain('tok-1');
    expect(out).toContain('access_token: "•••"');
    expect(out).toContain('session_id: "•••"');
  });
});

describe('metadata lines', () => {
  it('names the lines that are not sent and why', () => {
    expect(badMetadataLines('x-a: 1\njust words\n\nbad name: 2\n:x')).toEqual([
      { line: 2, why: 'not name: value' },
      { line: 4, why: '"bad name" is not a metadata name' },
      { line: 5, why: 'not name: value' },
    ]);
    expect(badMetadataLines('x-api-key: k\nAuthorization: Bearer t')).toEqual([]);
  });

  it('finds a header already there, in any case, so a chip does not add it twice', () => {
    expect(hasMetadata('X-Api-Key: k', 'x-api-key')).toBe(true);
    expect(hasMetadata('x-api-keys: k', 'x-api-key')).toBe(false);
  });
});
