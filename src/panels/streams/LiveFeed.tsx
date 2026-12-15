import type { ReactNode } from 'react';
import { ConnPill, Empty, FeedRow } from '../../components/ui';
import { OutcomeView } from '../../components/AttemptLog';
import { downloadJson } from '../../lib/share';
import { filterFeed, isFeedNotice, isFeedRecord, isFeedWarning, streamText, type FeedNotice, type FeedWarning, type StreamState } from '../../lib/feed';
import { plural } from '../../lib/text';

/** A tab's Connect / Disconnect, and Cancel while it connects. */
export function ConnectButton({ state, consuming, connectBlock, onToggle }: { state?: StreamState; consuming: boolean; connectBlock: string; onToggle: () => void }) {
  const cs = state?.s ?? 'idle';
  return (
    <>
      <button
        className={consuming && cs !== 'connecting' ? 'btn-secondary btn-on' : 'btn-primary'}
        disabled={cs === 'connecting' || (!consuming && !!connectBlock)}
        title={!consuming ? connectBlock || undefined : undefined}
        onClick={onToggle}
      >
        {cs === 'connecting' ? 'Connecting…' : consuming ? 'Disconnect' : 'Connect'}
      </button>
      {cs === 'connecting' && (
        <button className="btn-ghost btn-sm" title="Stop connecting" onClick={onToggle}>
          Cancel
        </button>
      )}
    </>
  );
}

/** The stream's state under the Connect row, and its failure in full when it failed. */
export function StreamStatus({ state, consuming, connectBlock, secrets }: { state?: StreamState; consuming: boolean; connectBlock: string; secrets: string[] }) {
  const cs = state?.s ?? 'idle';
  return (
    <>
      <div className="inline mt-2">
        <ConnPill state={cs} text={streamText(state)} />
        {/* only while this tab streams: after a disconnect or a failure it would read as if it still did */}
        <span className="hint m-0">{!consuming && connectBlock ? connectBlock : cs === 'live' ? 'Other tabs keep streaming in the background.' : ''}</span>
      </div>
      {cs === 'error' && <OutcomeView o={{ ok: false, text: state?.msg, detail: state?.detail, log: state?.log }} secrets={secrets} />}
    </>
  );
}

/**
 * A tab's live feed, newest first: its count and filter, Export and Clear, then each entry. A
 * warning or a notice reads the same in every panel; a record is drawn by `record`, with its key.
 */
export function LiveFeed<R extends object>({
  system,
  noun,
  entries,
  dropped,
  filter,
  onFilter,
  match,
  record,
  emptyHint,
  notes,
  onClear,
}: {
  system: 'kafka' | 'pulsar';
  /** what one entry is called: record, message */
  noun: string;
  entries: (R | FeedWarning | FeedNotice)[];
  /** how many older entries fell off the end */
  dropped: number;
  filter: string;
  onFilter: (v: string) => void;
  /** whether record `m` matches the filter `q` (lower case, never blank) */
  match: (m: R, q: string) => boolean;
  record: (m: R, i: number) => ReactNode;
  /** the empty feed's hint: what to do to see entries */
  emptyHint: ReactNode;
  /** a line between the head and the entries */
  notes?: ReactNode;
  onClear: () => void;
}) {
  if (entries.length === 0) return <Empty className="mt-3" icon="⇣" title={`No ${noun}s yet`} hint={emptyHint} />;
  const filtering = !!filter.trim();
  const shown = filterFeed(entries, filter, match);
  const count = entries.filter(isFeedRecord).length;
  const matching = shown.filter(isFeedRecord).length;
  return (
    <>
      <div className="feed-head">
        <span className="count">{filtering ? `${matching} / ${plural(count, noun)}` : plural(count, noun)}</span>
        {dropped > 0 && (
          <span className="count" title="The feed keeps the newest 200 entries">
            · {dropped} older dropped
          </span>
        )}
        <input className="grow" placeholder={`Filter ${noun}s`} aria-label={`Filter ${noun}s`} value={filter} spellCheck={false} onChange={(e) => onFilter(e.target.value)} />
        <span className="spacer" />
        <button className="btn-ghost btn-sm" title={`Save the ${noun}s shown (with the filter applied) as a JSON file`} onClick={() => downloadJson(system, 'feed', shown)}>
          Export JSON
        </button>
        <button className="btn-ghost btn-sm" title={`Discard the ${noun}s received so far`} onClick={onClear}>
          Clear
        </button>
      </div>
      {notes}
      {filtering && matching === 0 && count > 0 && (
        <Empty className="mt-3" compact title={`No ${noun}s match`} hint={`None of the ${plural(count, noun)} received contains “${filter.trim()}”. New ones that do appear here.`} />
      )}
      <div className="feed">
        {shown.map((m, i) =>
          isFeedWarning(m) ? (
            <FeedRow
              key={`w|${m.at}|${i}`}
              channel={<span className="text-warn">warning{m.repeat && m.repeat > 1 ? ` ×${m.repeat}` : ''}</span>}
              at={m.at}
              text={m.warning}
              tone="ws-sys"
              pretty={false}
            />
          ) : isFeedNotice(m) ? (
            <FeedRow key={`n|${m.at}|${i}`} channel="notice" at={m.at} text={m.notice} tone="ws-sys" pretty={false} />
          ) : (
            record(m as R, i)
          ),
        )}
      </div>
    </>
  );
}
