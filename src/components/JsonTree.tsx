import { memo, useState } from 'react';
import { BigNumber } from '../lib/json';

const PAGE = 200;

/** Collapsible JSON viewer. Click a row to copy its path (e.g. data.items[0].id). */
export default memo(function JsonTree({ data }: { data: unknown }) {
  return (
    <div className="jtree">
      <Node k={null} v={data} path="" depth={0} />
    </div>
  );
});

function Node({ k, v, path, depth }: { k: string | null; v: unknown; path: string; depth: number }) {
  // An exact big integer is a leaf, shown as the number it is.
  const isObj = v !== null && typeof v === 'object' && !(v instanceof BigNumber);
  const isArr = Array.isArray(v);
  const [open, setOpen] = useState(depth < 2);
  const [limit, setLimit] = useState(PAGE);
  const keyLabel = k === null ? '' : `${k}: `;

  const copyPath = (e: React.MouseEvent | React.KeyboardEvent) => {
    e.stopPropagation();
    if (path) navigator.clipboard.writeText(path);
  };

  // Leaf rows are not tab stops: a response can hold thousands of them.
  if (!isObj) {
    return (
      <div className="jrow" onClick={copyPath} title={path ? `copy path: ${path}` : ''}>
        <span className="jkey">{keyLabel}</span>
        <span className={`jval jv-${v === null ? 'null' : v instanceof BigNumber ? 'number' : typeof v}`}>
          {typeof v === 'string' ? `"${v}"` : String(v)}
        </span>
      </div>
    );
  }

  const entries = isArr
    ? (v as unknown[]).map((val, i) => [String(i), val] as [string, unknown])
    : Object.entries(v as Record<string, unknown>);
  const brace = isArr ? ['[', ']'] : ['{', '}'];

  return (
    <div>
      <div
        className="jrow"
        role="button"
        tabIndex={0}
        aria-expanded={open}
        onClick={() => setOpen((o) => !o)}
        onKeyDown={(e) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            setOpen((o) => !o);
          }
        }}
      >
        <span className="jtoggle">{open ? '▾' : '▸'}</span>
        <span className="jkey">{keyLabel}</span>
        <span className="jmeta">
          {brace[0]}
          {open ? '' : `… ${entries.length}`}
          {open ? '' : brace[1]}
          {path && (
            <button type="button" className="jcopy" title={`copy path: ${path}`} onClick={copyPath}>
              {' ⧉'}
            </button>
          )}
        </span>
      </div>
      {open && (
        <div className="jchildren">
          {entries.slice(0, limit).map(([ck, cv]) => (
            <Node
              key={ck}
              k={ck}
              v={cv}
              path={path ? (isArr ? `${path}[${ck}]` : `${path}.${ck}`) : isArr ? `[${ck}]` : ck}
              depth={depth + 1}
            />
          ))}
          {entries.length > limit && (
            <div
              className="jrow jmore"
              role="button"
              tabIndex={0}
              onClick={() => setLimit((l) => l + PAGE * 5)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' || e.key === ' ') {
                  e.preventDefault();
                  setLimit((l) => l + PAGE * 5);
                }
              }}
            >
              … {entries.length - limit} more, click to show
            </div>
          )}
          <div className="jrow jbrace">{brace[1]}</div>
        </div>
      )}
    </div>
  );
}
