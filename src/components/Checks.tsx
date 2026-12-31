import { useState } from 'react';
import { checkText, gotText, isSet, judge, needsPath, needsValue, OP, OPS, WHAT, type Answer, type Check, type CheckWhat, type Fill } from '../lib/checks';
import { maskSecrets } from '../lib/vars';
import { Icon } from './Icon';

/** The rows of a check list: what, where, how, against what. */
export function CheckRows({ value, onChange, kinds }: { value: Check[]; onChange: (next: Check[]) => void; kinds: CheckWhat[] }) {
  const put = (i: number, next: Partial<Check>) => onChange(value.map((c, j) => (j === i ? { ...c, ...next } : c)));
  return (
    <div className="check-rows">
      {value.map((c, i) => (
        <div key={i} className={`check-row ${needsPath(c) ? '' : 'no-path'} ${needsValue(c) ? '' : 'no-value'}`} role="group" aria-label={`Check ${i + 1}`}>
          <select className="c-what" aria-label="What to check" value={c.what} onChange={(e) => {
            const what = e.target.value as CheckWhat;
            put(i, { what, path: '', op: OPS[what].includes(c.op) ? c.op : OPS[what][0] });
          }}>
            {kinds.map((k) => (
              <option key={k} value={k}>{WHAT[k]}</option>
            ))}
          </select>
          {needsPath(c) && <input className="mono c-path" aria-label={c.what === 'json' ? 'JSON path' : 'Header name'} placeholder={c.what === 'json' ? 'data.status' : 'content-type'} spellCheck={false} value={c.path} onChange={(e) => put(i, { path: e.target.value })} />}
          <select className="c-op" aria-label="How it compares" value={c.op} onChange={(e) => put(i, { op: e.target.value as Check['op'] })}>
            {OPS[c.what].map((o) => (
              <option key={o} value={o}>{OP[o]}</option>
            ))}
          </select>
          {needsValue(c) && <input className="mono c-value" aria-label="Expected value" placeholder={c.what === 'status' ? '200' : c.what === 'time' ? '500' : 'value'} spellCheck={false} value={c.value} onChange={(e) => put(i, { value: e.target.value })} />}
          <button type="button" className="btn-ghost btn-icon btn-danger c-x" aria-label={`Remove check ${i + 1}`} title="Remove this check" onClick={() => onChange(value.filter((_, j) => j !== i))}>
            ✕
          </button>
        </div>
      ))}
      <button type="button" className="btn-secondary btn-sm" onClick={() => onChange([...value, value.length || !kinds.includes('status') ? { what: 'json', path: '', op: 'is', value: '' } : { what: 'status', path: '', op: 'is', value: '' }])}>
        + Add a check
      </button>
    </div>
  );
}

/** The checks of a request, folded to a line while there are none. */
export function ChecksBox({ value, onChange, grpc }: { value: Check[]; onChange: (next: Check[]) => void; grpc?: boolean }) {
  const [open, setOpen] = useState(false);
  const set = value.filter(isSet);
  return (
    <div className="vars-box">
      <div className="vars-head">
        <button type="button" className="vars-summary" aria-expanded={open} onClick={() => setOpen((o) => !o)}>
          <span className={`caret ${open ? 'open' : ''}`} aria-hidden>
            ▶
          </span>
          <span className="vars-title">Checks</span>
          <span className="vars-meta">{set.length ? set.map(checkText).join(' · ') : 'Say what the answer should be, and see it ticked or crossed each time'}</span>
        </button>
      </div>
      {open && (
        <div className="vars-body">
          <div className="hint mb-2">
            {grpc ? <>Status is the gRPC number: <code>0</code> is OK. </> : null}A value may be a variable, like <code>{'{{playerId}}'}</code>. Saved with the request.
          </div>
          <CheckRows value={value} onChange={onChange} kinds={['status', 'json', 'text', 'header', 'time']} />
        </div>
      )}
    </div>
  );
}

/** How an answer did against its checks. */
export function CheckResults({ checks, answer, fill, secrets }: { checks: Check[]; answer: Answer; fill: Fill; secrets: string[] }) {
  const all = judge(checks, answer, fill);
  if (!all.length) return null;
  const bad = all.filter((j) => !j.ok).length;
  return (
    <div className="checks-out" role="group" aria-label="Checks">
      <b className={bad ? 'text-bad' : 'text-ok'}>{bad ? `${bad} of ${all.length} checks failed` : all.length === 1 ? 'The check passed' : `All ${all.length} checks passed`}</b>
      <ul>
        {all.map((j, i) => (
          <li key={i} className={j.ok ? 'text-ok' : 'text-bad'}>
            <Icon name={j.ok ? 'yes' : 'no'} />
            <span>
              <span className="mono">{checkText(j.check)}</span>
              {!j.ok && <span className="faint">{maskSecrets(gotText(j), secrets)}</span>}
            </span>
          </li>
        ))}
      </ul>
    </div>
  );
}
