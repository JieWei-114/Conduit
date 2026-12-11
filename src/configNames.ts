/** A Config source as the column names need it. */
interface Source {
  kind: 'file' | 'command';
  path: string;
  command: string;
  params: Record<string, string>;
}

/** Each column's name, told apart from the others: a saved source by its own name; a file by the
 *  shortest end of its path no other column shares (`staging/.env`, `prod/.env`); a command with
 *  the values of its parameters (`get-cm (ns=prod)`). */
export function columnNames(loaded: { key: string; label: string; form: Source }[]): Map<string, string> {
  const names = new Map<string, string>();
  const files: { key: string; full: string; parts: string[]; n: number }[] = [];
  for (const l of loaded) {
    if (!l.key.startsWith('u:')) names.set(l.key, l.label);
    else if (l.form.kind === 'file') files.push({ key: l.key, full: l.form.path.trim(), parts: l.form.path.trim().split('/').filter(Boolean), n: 1 });
    else {
      const params = Object.entries(l.form.params).map(([k, v]) => `${k}=${v}`);
      names.set(l.key, params.length ? `${l.form.command} (${params.join(', ')})` : l.form.command);
    }
  }
  const nameOf = (f: (typeof files)[number]) => f.parts.slice(-f.n).join('/') || f.parts.join('/');
  for (let grew = true; grew; ) {
    grew = false;
    const by = new Map<string, typeof files>();
    for (const f of files) by.set(nameOf(f), [...(by.get(nameOf(f)) ?? []), f]);
    for (const same of by.values())
      if (same.length > 1)
        for (const f of same)
          if (f.n < f.parts.length) {
            f.n += 1;
            grew = true;
          }
  }
  for (const f of files) names.set(f.key, f.n < f.parts.length ? nameOf(f) : f.full);
  return names;
}
