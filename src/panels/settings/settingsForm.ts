/** The lowest port Settings takes: the ones below need administrator rights (as the server says). */
export const MIN_PORT = 1024;

/** Why a typed port cannot be saved, or '' when it can; empty is the default. */
export function portProblem(v: string, what: string): string {
  const t = v.trim();
  if (!t) return '';
  if (!/^\d+$/.test(t) || Number(t) < MIN_PORT || Number(t) > 65535) return `${what} must be a whole number from ${MIN_PORT} to 65535.`;
  return '';
}

/** Why a typed data folder cannot be saved, or '' when it can: a full path, `~` or `~/…`; empty
 *  is the default. */
export function dirProblem(v: string): string {
  const t = v.trim();
  if (!t || t === '~' || t.startsWith('~/') || t.startsWith('/')) return '';
  return 'The data folder must be a full path, such as /Users/me/conduit, or start with ~/.';
}

/** Every reason the form cannot be saved, by field. */
export function formProblems(f: { port: string; webhookPort: string; dataDir: string }, defaultPort: number) {
  const port = portProblem(f.port, 'Port');
  let webhookPort = portProblem(f.webhookPort, 'The webhook receiver port');
  const main = port || !f.port.trim() ? defaultPort : Number(f.port);
  if (!webhookPort && f.webhookPort.trim() && Number(f.webhookPort) === main) webhookPort = 'The webhook receiver needs a port of its own, not the main one.';
  return { port, webhookPort, dataDir: dirProblem(f.dataDir) };
}
