import { memo } from 'react';
import JsonTree from './JsonTree';
import { formatJson, parseJson } from '../lib/json';

/** How a response body is shown: a collapsible tree, indented JSON, or the text as it came. */
export type BodyViewKind = 'tree' | 'pretty' | 'raw';

/** `text` parsed as JSON when it is an object or an array, else undefined (shown raw only). */
export function parseBody(text: unknown): unknown | undefined {
  if (typeof text !== 'string') return undefined;
  const t = text.trim();
  if (!(t.startsWith('{') || t.startsWith('['))) return undefined;
  try {
    return parseJson(t);
  } catch {
    return undefined;
  }
}

/**
 * The views a body offers (Tree, Pretty and Raw for JSON, Raw alone otherwise) and the one to
 * show: `wanted` is sticky across responses, so it can name a view this body lacks.
 */
export function bodyViews(json: boolean, wanted: BodyViewKind): { views: readonly BodyViewKind[]; view: BodyViewKind } {
  const views: readonly BodyViewKind[] = json ? ['tree', 'pretty', 'raw'] : ['raw'];
  return { views, view: views.includes(wanted) ? wanted : 'raw' };
}

/** The Tree / Pretty / Raw switch. `inactive`: another view (the record) is shown instead. */
export function BodyViewSeg({
  views,
  view,
  onChange,
  inactive = false,
}: {
  views: readonly BodyViewKind[];
  view: BodyViewKind;
  onChange: (v: BodyViewKind) => void;
  inactive?: boolean;
}) {
  if (views.length < 2) return null;
  return (
    <div className="seg seg-sm" role="group" aria-label="Response view">
      {views.map((v) => (
        <button
          type="button"
          key={v}
          className={view === v && !inactive ? 'on' : ''}
          aria-pressed={view === v && !inactive}
          title={`Show the response as ${v}`}
          onClick={() => onChange(v)}
        >
          {v === 'tree' ? 'Tree' : v === 'pretty' ? 'Pretty' : 'Raw'}
        </button>
      ))}
    </div>
  );
}

/** A text body in the view picked: its JSON tree, its JSON indented, or its text. */
export const BodyView = memo(function BodyView({
  text,
  parsed,
  view,
  empty = '(empty body)',
}: {
  text: string;
  parsed: unknown;
  view: BodyViewKind;
  empty?: string;
}) {
  if (parsed !== undefined && view === 'tree') return <JsonTree data={parsed} />;
  if (parsed !== undefined && view === 'pretty') return <pre>{formatJson(text, 2)}</pre>;
  return <pre>{text || empty}</pre>;
});
