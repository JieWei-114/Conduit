/** What a host field holds as the host alone, and the port it names, as the Diag checks read it
 *  (the server splits the same way): a pasted URL (`https://api.x.com/health` → `api.x.com`, 443
 *  from its scheme), `host:443`, `[::1]:8443`, `user@host`. A bare IPv6 address (`::1`) is a
 *  host. `named`: the port was written out, rather than implied by a scheme. */
export function splitTarget(input: string): { host: string; port?: number; named: boolean } {
  let s = input.trim();
  let port: number | undefined;
  const scheme = /^([a-z][a-z0-9+.-]*):\/\//i.exec(s);
  if (scheme) {
    port = ({ https: 443, wss: 443, http: 80, ws: 80 } as Record<string, number>)[scheme[1].toLowerCase()];
    s = s.slice(scheme[0].length);
  }
  s = s.split(/[/?#]/)[0];
  const at = s.lastIndexOf('@');
  if (at >= 0) s = s.slice(at + 1);
  const asPort = (p: string) => (/^\d{1,5}$/.test(p) && Number(p) <= 65535 ? Number(p) : undefined);
  const v6 = /^\[([^\]]*)\](?::(\d+))?$/.exec(s);
  if (v6) {
    const named = v6[2] != null ? asPort(v6[2]) : undefined;
    return { host: v6[1], port: named ?? port, named: named != null };
  }
  const colons = s.split(':').length - 1;
  if (colons === 1) {
    const [host, p] = s.split(':');
    const named = asPort(p);
    if (named != null) return { host, port: named, named: true };
  }
  return { host: s, port, named: false };
}
