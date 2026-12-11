import { describe, expect, it } from 'vitest';
import { splitTarget } from './hostInput';

describe('splitTarget', () => {
  it('takes the host and port out of what is pasted into a host field', () => {
    expect(splitTarget('https://api.x.com/health?a=1')).toEqual({ host: 'api.x.com', port: 443, named: false });
    expect(splitTarget('HTTP://api.x.com')).toEqual({ host: 'api.x.com', port: 80, named: false });
    expect(splitTarget('api.x.com:8443')).toEqual({ host: 'api.x.com', port: 8443, named: true });
    expect(splitTarget('https://u:p@api.x.com:9443/x')).toEqual({ host: 'api.x.com', port: 9443, named: true });
    expect(splitTarget('[::1]:8443')).toEqual({ host: '::1', port: 8443, named: true });
  });

  it('leaves a plain host, and a bare IPv6 address, as they are', () => {
    expect(splitTarget('  example.com ')).toEqual({ host: 'example.com', port: undefined, named: false });
    expect(splitTarget('::1')).toEqual({ host: '::1', port: undefined, named: false });
    expect(splitTarget('host:notaport')).toEqual({ host: 'host:notaport', port: undefined, named: false });
  });
});
