import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import { call, openAiPage, type Meaning } from './api';
import { ErrorLine, useLoad } from './ui';

const mb = (bytes: number) => Math.round(bytes / 1e6);
const turn = (on: boolean) => call('POST', '/notes/meaning', { on });

/** What it is doing, while it is not ready yet. */
function progress(m: Meaning): string {
  if (m.state === 'downloading') return `Downloading the model: ${mb(m.got)} of ${mb(m.size)} MB`;
  if (m.state === 'reading') return `Reading your notes: ${m.read} of ${m.toRead}`;
  return m.state === 'error' ? `Search by meaning is not ready: ${m.error}` : '';
}

/** Under the search box, only while it gets ready or fails: once ready, the box says what it
 *  takes, and the switch is with the other settings, in Rules. A note or two changed is read in
 *  a moment, without a word. */
export function MeaningProgress({ m }: { m: Meaning | null }) {
  if (!m || (m.state === 'reading' && m.toRead < 5)) return null;
  const line = progress(m);
  if (!line) return null;
  return (
    <div className="notes-meaning">
      <span role="status" className={m.state === 'error' ? 'text-warn' : ''}>
        {line}
      </span>
      {m.state === 'error' && (
        <button type="button" className="btn-sm" onClick={() => openAiPage('rules')}>
          Open Rules
        </button>
      )}
    </div>
  );
}

/** Where a search by words found nothing: the moment it would have helped. */
export function MeaningOffer({ m, onError }: { m: Meaning | null; onError: (e: string) => void }) {
  if (!m?.supported || m.state !== 'off') return null;
  return (
    <div className="notes-meaning-offer">
      <button type="button" className="btn-sm" onClick={() => void turn(true).catch((e: Error) => onError(e.message))}>
        Also search by meaning
      </button>
      <div>Finds notes that say it in other words. Downloads a {mb(m.size)} MB model once; your notes stay on this Mac.</div>
    </div>
  );
}

/** Its switch, in Rules. */
export function MeaningRule() {
  const { value: m, error, reload, setError } = useLoad(() => call<Meaning>('GET', '/notes/meaning'), ['meaning', 'rules']);
  const off = useArmedConfirm();
  if (!m) return null;
  const set = (on: boolean) => void turn(on).then(reload, (e: Error) => setError(e.message));
  const on = m.state !== 'off';
  return (
    <section className="rules-section" aria-label="Finding notes">
      <h3>Finding notes</h3>
      <div className="hint">
        {m.supported
          ? `By their words, always. By meaning too, when this is on: ask in your own words, and the assistant can as well. It downloads a ${mb(m.size)} MB model once and runs it here, so your notes stay on this Mac. It takes about 0.5 GB of memory while you search.`
          : 'By their words. Finding them by meaning needs a Mac with Apple Silicon.'}
      </div>
      {m.supported && (
        <div className="rules-meaning" onMouseLeave={off.disarm}>
          <label className="check">
            <input type="checkbox" checked={on} onChange={() => (!on ? set(true) : off.isArmed('off') ? (off.disarm(), set(false)) : off.arm('off'))} onBlur={off.disarm} />
            {off.showsArmed('off') ? confirmLabel('turn off and delete the model') : 'Find notes by meaning too'}
          </label>
          {on && (
            <span role="status" className={m.state === 'error' ? 'text-warn' : 'hint'}>
              {progress(m) || 'Ready'}
            </span>
          )}
          {m.state === 'error' && (
            <button type="button" className="btn-sm" onClick={() => set(true)}>
              Try again
            </button>
          )}
        </div>
      )}
      <ErrorLine error={error} />
    </section>
  );
}
