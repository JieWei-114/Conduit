import { answered } from '../ai/panel/api';
import { ConfirmButton } from './ConfirmButton';

/** What must be settled before a service is sent many requests: whether it is the user's. */
export interface Need {
  need?: 'mine' | 'prod' | 'proof';
  host: string;
  path?: string;
  word?: string;
}
/** A call to the load test's routes, which keep whose addresses are the user's. */
export const loadApi = <T,>(path: string, method = 'GET', body?: unknown) =>
  answered<T>({ method, headers: body === undefined ? undefined : { 'content-type': 'application/json' }, body: body === undefined ? undefined : JSON.stringify(body) }, path, '/api/load');

/** What stands in the way, and how to go on. */
export function Needed({ n, done, fail }: { n: Need; done: () => void; fail: (e: string) => void }) {
  const go = (path: string, body: unknown) => loadApi(path, 'POST', body).then(done, (e: Error) => fail(e.message));
  return (
    <div className="load-need" role="region" aria-label="Before it starts">
      {n.need === 'mine' && (
        <>
          <b>Is {n.host} yours to test?</b>
          <div>It is on a private network. A test can slow it down for everyone who uses it: be sure it is your team’s, and that they know.</div>
          <div>
            <ConfirmButton action="confirm" className="btn-secondary" onConfirm={() => go('/mine', { host: n.host, on: true })}>
              It is ours: start
            </ConfirmButton>
          </div>
        </>
      )}
      {n.need === 'prod' && (
        <>
          <b>{n.host} looks like production</b>
          <div>Real users would feel it. Test a copy of it when there is one.</div>
          <div>
            <ConfirmButton action="allow production" className="btn-secondary btn-danger" onConfirm={() => go('/prod', { on: true })}>
              Allow production, and start
            </ConfirmButton>
          </div>
        </>
      )}
      {n.need === 'proof' && (
        <>
          <b>Show that {n.host} is yours</b>
          <div>It is on the internet. Put this word, alone, at this address of the site; it is looked for at each start. Only its owner can do that.</div>
          <div>
            <code>{n.path}</code>
          </div>
          <div>
            <code>{n.word}</code>
          </div>
          <div>
            <button type="button" className="btn-secondary" onClick={done}>
              It is there: start
            </button>
          </div>
        </>
      )}
    </div>
  );
}
