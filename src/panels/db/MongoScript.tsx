import { useEffect, useState } from 'react';
import { ConfirmChange } from '../../components/ConfirmChange';
import { CopyButton } from '../../components/AttemptLog';
import { Section } from '../../components/ui';
import { plural } from '../../lib/text';

/** A write a mongosh script is about to make, as the server read it from the command itself. */
export interface Ask {
  ask: number;
  what: string;
  on: string;
  /** the database it writes to, which `on` names only when it is not the URL's */
  db: string;
  /** documents it inserts */
  count?: number | null;
  /** how many documents its filter matches now, and what that means */
  matches?: number | null;
  note: string;
  /** this kind may be allowed for the rest of the script */
  every: boolean;
  command: Record<string, unknown>;
  /** writes made before this one */
  writes: number;
}
export type Answer = 'once' | 'every' | 'stop';

interface Step {
  what: string;
  on: string;
  write: boolean;
  state: 'done' | 'failed' | 'unsure' | 'refused' | 'stopped' | 'running' | 'asking';
  detail: string;
  ms?: number;
}
export interface ScriptReport {
  steps: Step[];
  moreSteps: number;
  output: string[];
  outputCut: boolean;
  writes: number;
}

/** Documents of an insert shown in the question; the rest are counted. */
const DOCS_SHOWN = 5;
/** How long a question is up before it takes a yes. */
const READY_MS = 500;
/** Characters of the command shown: a document can hold megabytes. */
const TEXT_SHOWN = 20_000;

function commandText(ask: Ask): { text: string; cut: string } {
  const docs = ask.command.documents;
  const many = Array.isArray(docs) && docs.length > DOCS_SHOWN;
  const text = JSON.stringify(many ? { ...ask.command, documents: docs.slice(0, DOCS_SHOWN) } : ask.command, null, 2);
  const cut = [
    many ? `The first ${DOCS_SHOWN} of ${docs.length} documents are shown.` : '',
    text.length > TEXT_SHOWN ? `Only the first ${TEXT_SHOWN.toLocaleString()} characters are shown.` : '',
  ];
  return { text: text.slice(0, TEXT_SHOWN), cut: cut.filter(Boolean).join(' ') };
}

/** The question before a script's write: the command that would be sent, what it matches, and
 *  yes, yes to all of its kind, or stop. */
export function AskWrite({ ask, where, prod, onAnswer }: { ask: Ask; where: string; prod: boolean; onAnswer: (a: Answer) => void }) {
  const name = ask.on ? `${ask.what} on ${ask.on}` : ask.what;
  const { text, cut } = commandText(ask);
  // the next question comes up where the last one was: the second half of a double-click is no yes
  const [ready, setReady] = useState(false);
  useEffect(() => {
    const t = setTimeout(() => setReady(true), READY_MS);
    return () => clearTimeout(t);
  }, []);
  const inserts = ask.count ? `It inserts ${plural(ask.count, 'document')}.` : '';
  return (
    <ConfirmChange
      title={`The script wants to run ${name}`}
      where={where}
      prod={prod}
      hold
      ready={ready}
      cancel="Stop the script"
      extra={
        ask.every
          ? {
              label: `Yes to every ${ask.what} here`,
              title: `Run this one and every later ${name} of this script without asking. Any other kind of write still asks.`,
              onClick: () => onAnswer('every'),
            }
          : undefined
      }
      confirm="Run it"
      onConfirm={() => onAnswer('once')}
      onCancel={() => onAnswer('stop')}
    >
      <p className="confirm-what">{ask.note || inserts || 'It changes data, or could not be told to only read.'}</p>
      <p className="confirm-what">
        Database <code>{ask.db}</code>
      </p>
      <pre className="confirm-text">{text}</pre>
      <p className="hint">
        {cut && `${cut} `}
        {ask.writes ? `${plural(ask.writes, 'write')} done so far; stopping keeps ${ask.writes === 1 ? 'it' : 'them'}.` : 'Nothing written so far.'}
      </p>
    </ConfirmChange>
  );
}

const STATE: Record<Step['state'], { text: string; tone: string }> = {
  done: { text: 'done', tone: '' },
  failed: { text: 'failed', tone: 'badge-bad' },
  unsure: { text: 'not sure', tone: 'badge-bad' },
  refused: { text: 'not run', tone: '' },
  stopped: { text: 'stopped', tone: '' },
  running: { text: 'stopped', tone: '' },
  asking: { text: 'not run', tone: '' },
};

/** What a script printed, and each thing it did, in order. */
export function ScriptRun({ report, rows }: { report: ScriptReport; rows: boolean }) {
  const { steps, output } = report;
  const text = output.join('\n');
  return (
    <>
      {output.length > 0 && (
        <Section title="Printed" actions={<CopyButton label="Copy" title="Copy what the script printed" text={text} />}>
          <pre className="script-out">{text}</pre>
          {report.outputCut && <div className="hint">The script printed more than 1 MB: the rest is not kept.</div>}
        </Section>
      )}
      {steps.length > 0 && (
        <Section title={<>Steps <span className="count">({steps.length + report.moreSteps})</span></>}>
          <div className="table-scroll">
            <table className="rtable script-steps">
              <tbody>
                {steps.map((s, i) => (
                  <tr key={i} className={s.write ? 'step-write' : undefined}>
                    <td className="faint">{i + 1}</td>
                    <td className="mono">
                      {s.what}
                      {s.on && <span className="faint"> · {s.on}</span>}
                    </td>
                    <td>
                      <span className={`badge ${STATE[s.state].tone || (s.write && s.state === 'done' ? 'badge-ok' : '')}`}>{s.write && s.state === 'done' ? 'written' : STATE[s.state].text}</span>
                    </td>
                    <td className="step-detail">{s.detail}</td>
                    <td className="faint">{s.ms != null ? `${s.ms} ms` : ''}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          {report.moreSteps > 0 && <div className="hint">{plural(report.moreSteps, 'more step')} not listed.</div>}
        </Section>
      )}
      {rows && <div className="out-title script-last">Last value</div>}
    </>
  );
}
