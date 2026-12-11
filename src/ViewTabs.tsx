/**
 * The views of a broker panel's right column (Consume, Publish, …) as a tab list: the arrow keys
 * move between them, as a tab list does. Each view's panel is `<idPrefix>-view-<id>`.
 */
export function ViewTabs<V extends string>({
  idPrefix,
  ariaLabel,
  views,
  value,
  onChange,
  live,
}: {
  idPrefix: string;
  ariaLabel: string;
  views: [V, string][];
  value: V;
  onChange: (v: V) => void;
  /** the view whose stream is on: it carries a live dot */
  live?: V;
}) {
  return (
    <div
      className="tabs mt-4"
      role="tablist"
      aria-label={ariaLabel}
      onKeyDown={(e) => {
        // arrow keys move between the views, as a tab list does
        if (e.key !== 'ArrowRight' && e.key !== 'ArrowLeft') return;
        e.preventDefault();
        const at = views.findIndex(([id]) => id === value);
        const next = views[(at + (e.key === 'ArrowRight' ? 1 : -1) + views.length) % views.length][0];
        onChange(next);
        document.getElementById(`${idPrefix}-tab-${next}`)?.focus();
      }}
    >
      {views.map(([id, label]) => (
        <button
          type="button"
          key={id}
          id={`${idPrefix}-tab-${id}`}
          className={value === id ? 'tab active' : 'tab'}
          role="tab"
          aria-selected={value === id}
          aria-controls={`${idPrefix}-view-${id}`}
          tabIndex={value === id ? 0 : -1}
          onClick={() => onChange(id)}
        >
          {label}
          {id === live && <span className="dot live" />}
        </button>
      ))}
    </div>
  );
}
