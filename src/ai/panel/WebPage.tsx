import { useEffect, useRef, useState } from 'react';
import { type Call, type Source, call, openAiPage, when } from './api';
import { Keep, WRITERS, nameOf } from './Ask';
import { CallList } from './SessionsPage';
import { ReadText } from './SourcesPage';
import { PageTitle, Blank, ErrorLine, useLoad } from './ui';

/** An answer from the web: each source a page Conduit got itself, to look for the words copied. */
interface WebAnswer {
  question: string;
  sentences: { text: string; sources: { url: string; title: string; quote: string; found: boolean; why: string | null }[] }[];
  missing: string;
  writer: string;
  seconds: number;
}
interface Hit {
  title: string;
  url: string;
  about: string;
  date?: string;
  /** the places that named it */
  from: string[];
}
/** One who was asked in a search, and how it went. */
interface Step {
  name: string;
  state: 'answered' | 'failed' | 'resting' | 'spare';
  found: number;
  why?: string;
}
interface Pages {
  hits: Hit[];
  problems: string[];
  steps?: Step[];
}
const ENGINES = [
  ['exa', 'Exa'],
  ['firecrawl', 'Firecrawl'],
  ['serper', 'Serper (Google)'],
  ['tavily', 'Tavily'],
  ['searxng', 'SearXNG'],
] as const;
/** The engines the user brings, and what each needs. */
interface Mine {
  id: string;
  ready: boolean;
  /** searches left, or why that is not known */
  left?: number | string | null;
  at?: string;
}
const NEEDS: Record<string, { label: string; button: string; short: string; about: string }> = {
  serper: { label: 'Your Serper key', button: 'Add a key', short: 'Needs a key of yours', about: "Google's results. Make the key at serper.dev: it comes with some free searches, then you pay there." },
  tavily: { label: 'Your Tavily key', button: 'Add a key', short: 'Needs a key of yours', about: 'Made for AI. Make the key at tavily.com: it comes with free searches each month.' },
  searxng: { label: 'Its address', button: 'Give its address', short: 'You run it yourself', about: 'You run it yourself, so it needs no key: for example http://localhost:8080. Its settings.yml needs json under search.formats.' },
};
const HOWS = [
  ['one', 'One, then the next', 'The first is asked. Only when it fails or finds nothing, the next is.'],
  ['two', 'Two at once', 'The first two are asked together and their pages joined. The next stands in when one fails.'],
  ['all', 'All together', 'Every one is asked and all their pages joined: the most is found, and the free searches are used up sooner.'],
] as const;
/** What the engine at this place does in a search. */
const part = (how: string, n: number) => {
  if (how === 'all') return 'Always asked';
  if (how === 'two') return n < 2 ? 'Always asked' : 'Stands in when one fails';
  return n === 0 ? 'Asked first' : 'Asked when those above find nothing';
};
/** The list with the one at `n` and the one after it changed about. */
const swapped = (list: string[], n: number) => [...list.slice(0, n), list[n + 1]!, list[n]!, ...list.slice(n + 2)];
const engineName = (id: string) => ENGINES.find((e) => e[0] === id)?.[1] ?? id;
type View = 'search' | 'site' | 'seen';
const VIEWS: { id: View; label: string }[] = [
  { id: 'search', label: 'Search' },
  { id: 'site', label: 'Keep a site' },
  { id: 'seen', label: 'What AI looked up' },
];
const TIMES = [
  ['', 'Any time'],
  ['day', 'Past day'],
  ['week', 'Past week'],
  ['month', 'Past month'],
  ['year', 'Past year'],
];

/** The web, with the tools the assistants have: search it, read a page as they get it, keep a
 *  site, and see what they looked up. */
export default function WebPage({ focus = null }: { focus?: string | null }) {
  const [view, setView] = useState<View>('search');
  useEffect(() => {
    if (focus) setView('search');
  }, [focus]);
  return (
    <div className="ai-page web-page">
      <div className="ai-page-head">
        <div>
          <PageTitle>Web</PageTitle>
          <div className="hint m-0">Look something up, keep a site, or see what your assistants looked up.</div>
        </div>
      </div>
      <div className="seg seg-wrap" role="group" aria-label="What to do">
        {VIEWS.map((v) => (
          <button key={v.id} type="button" className={view === v.id ? 'on' : ''} aria-pressed={view === v.id} onClick={() => setView(v.id)}>
            {v.label}
          </button>
        ))}
      </div>
      {/* kept while another is open: an answer takes a minute */}
      <div hidden={view !== 'search'}>
        <SearchView focus={focus} />
      </div>
      {view === 'site' && <SiteView />}
      {view === 'seen' && <SeenView />}
    </div>
  );
}

function SearchView({ focus }: { focus: string | null }) {
  const places = useLoad(() => call<{ id: string; name: string }[]>('GET', '/web/places'), []).value ?? [];
  const rules = useLoad(() => call<{ values: Record<string, unknown> }>('GET', '/rules'), ['rules']);
  const writer = String(rules.value?.values['ask.writer'] ?? 'claude');
  const [q, setQ] = useState(focus ?? '');
  useEffect(() => {
    if (focus) setQ(focus);
  }, [focus]);
  const [where, setWhere] = useState(['web']);
  const [recent, setRecent] = useState('');
  const [found, setFound] = useState<(Pages & { q: string }) | null>(null);
  const [answer, setAnswer] = useState<WebAnswer | null>(null);
  const [busy, setBusy] = useState<'' | 'search' | 'answer'>('');
  const [error, setError] = useState('');
  const turn = useRef<AbortController | null>(null);
  // left while it answers: its program stops too
  useEffect(() => () => turn.current?.abort(), []);
  const stop = () => {
    turn.current?.abort();
    turn.current = null;
    setBusy('');
  };
  const go = async (what: 'search' | 'answer') => {
    const asked = q.trim();
    if (!asked) return;
    stop();
    const mine = new AbortController();
    turn.current = mine;
    setBusy(what);
    setError('');
    setFound(null);
    setAnswer(null);
    try {
      if (what === 'search') {
        const r = await call<Pages>('POST', '/web/search', { q: asked, places: where, recent }, mine.signal);
        if (turn.current === mine) setFound({ q: asked, ...r });
      } else {
        const a = await call<WebAnswer>('POST', '/notes/ask-web', { q: asked }, mine.signal);
        if (turn.current === mine) setAnswer(a);
      }
    } catch (e) {
      if (turn.current === mine) setError((e as Error).message);
    }
    if (turn.current === mine) stop();
  };
  const change = (to: Record<string, unknown>) => void call('PATCH', '/rules', to).then(rules.reload, (e: Error) => setError(e.message));
  const engines = (rules.value?.values['web.engines'] as string[] | undefined) ?? [];
  const how = HOWS.find((h) => h[0] === rules.value?.values['web.how']) ?? HOWS[1];
  return (
    <div className="web-search">
      <form
        className="web-ask"
        onSubmit={(e) => {
          e.preventDefault();
          void go('search');
        }}
      >
        <div className="web-line">
          <input aria-label="Search the web" type="search" placeholder="Search the web…" value={q} spellCheck={false} onChange={(e) => setQ(e.target.value)} />
          <button className="btn-primary" disabled={!q.trim() || !!busy || !where.length}>
            Search
          </button>
          <button type="button" className="btn-secondary" title="An AI searches, reads and answers, and each quote is looked for on its page. It uses your plan" disabled={!q.trim() || !!busy} onClick={() => void go('answer')}>
            Ask an AI
          </button>
        </div>
      </form>
      <div className="web-filters">
        <fieldset className="web-places" aria-label="Search in">
          {places.map((p) => (
            <label key={p.id} className="check m-0">
              <input type="checkbox" checked={where.includes(p.id)} onChange={(e) => setWhere(e.target.checked ? [...where, p.id] : where.filter((x) => x !== p.id))} />
              {p.name}
            </label>
          ))}
        </fieldset>
        <label>
          How new
          <select value={recent} onChange={(e) => setRecent(e.target.value)}>
            {TIMES.map(([id, name]) => (
              <option key={id} value={id}>
                {name}
              </option>
            ))}
          </select>
        </label>
      </div>
      <details className="web-more">
          <summary>
            How it searches: {engines.map(engineName).join(', ') || 'no search engine is on'}
            {engines.length > 1 && ` · ${how[1].toLowerCase()}`}
          </summary>
          <div>
            <Engines on={engines} how={how} onChange={change} />
            <section className="web-row" aria-label="Ask an AI">
              <div>
                <h3>Ask an AI</h3>
                <span className="hint m-0">It searches in its own way, not with the engines above.</span>
              </div>
              <select aria-label="Who answers" value={writer} onChange={(e) => change({ 'ask.writer': e.target.value })}>
                {WRITERS.map((w) => (
                  <option key={w.id} value={w.id}>
                    {w.label}
                  </option>
                ))}
              </select>
            </section>
          </div>
        </details>
      {busy && (
        <div className="ask-answer ask-waiting">
          <span role="status">{busy === 'search' ? 'Searching…' : `${nameOf(writer)} is searching the web: up to a minute…`}</span>
          <button type="button" className="btn-ghost btn-sm" onClick={stop}>
            Stop
          </button>
        </div>
      )}
      {busy === 'search' && [0, 1, 2].map((n) => <div key={n} className="web-coming" />)}
      <ErrorLine error={error || rules.error} />
      {!busy && !answer && !found && !error && <Blank title="Search the web">Search shows the pages, for you to read or keep. Ask an AI gives an answer, with its pages.</Blank>}
      {answer && <FromWeb a={answer} onClose={() => setAnswer(null)} />}
      {found && (
        <section aria-label="Pages found">
          {found.steps?.length ? <Steps steps={found.steps} shown={found.hits.length} /> : !!found.problems.length && <div className="hint">Did not answer: {found.problems.join('; ')}</div>}
          {!found.hits.length && <Blank title="Nothing was found">Try other words, or another place.</Blank>}
          <ol className="web-hits">
            {found.hits.map((h) => (
              <Found key={h.url} hit={h} q={found.q} />
            ))}
          </ol>
        </section>
      )}
    </div>
  );
}

/** Which engines are asked, in what order, and how. It holds for the assistants' searches too. */
function Engines({ on, how, onChange }: { on: string[]; how: (typeof HOWS)[number]; onChange: (to: Record<string, unknown>) => void }) {
  const mine = useLoad(() => call<Mine[]>('GET', '/web/engines'), ['rules']);
  const [adding, setAdding] = useState('');
  const of = (id: string) => mine.value?.find((m) => m.id === id);
  const needs = (id: string) => id in NEEDS && !of(id)?.ready;
  const off = ENGINES.map((e) => e[0]).filter((id) => !on.includes(id));
  const set = (list: string[]) => onChange({ 'web.engines': list });
  // with all of them asked, it does not matter which is first
  const ordered = on.length > { one: 1, two: 2, all: Infinity }[how[0]];
  return (
    <section className="web-engines" aria-label="Search engines">
      <div className="web-row">
        <h3>Search engines</h3>
        <div className="seg seg-wrap" role="group" aria-label="How the engines are asked">
          {HOWS.map((h) => (
            <button key={h[0]} type="button" className={h === how ? 'on' : ''} aria-pressed={h === how} onClick={() => onChange({ 'web.how': h[0] })}>
              {h[1]}
            </button>
          ))}
        </div>
      </div>
      <span className="hint m-0">{how[2]} Your assistants search the same way.</span>
      <ol aria-label="Search engines, in the order they are asked">
        {[...on, ...off].map((id, n) => (
          <li key={id} className={on.includes(id) ? '' : 'off'}>
            <label className="check m-0">
              <input type="checkbox" disabled={needs(id)} checked={on.includes(id)} onChange={(e) => set(e.target.checked ? [...on, id] : on.filter((x) => x !== id))} />
              {engineName(id)}
            </label>
            <span className="web-part">{on.includes(id) ? part(how[0], n) : needs(id) ? NEEDS[id]!.short : 'Off'}</span>
            <span className="web-tools">
              {id in NEEDS && mine.value && (
                <button type="button" className={needs(id) ? 'btn-secondary btn-sm' : 'btn-ghost btn-sm'} aria-expanded={adding === id} onClick={() => setAdding(adding === id ? '' : id)}>
                  {needs(id) ? NEEDS[id]!.button : typeof of(id)?.left === 'number' ? `${of(id)!.left!.toLocaleString()} left` : of(id)?.left ? 'See its key' : 'Change'}
                </button>
              )}
              {ordered && on.includes(id) && (
                <>
                  <button type="button" className="btn-ghost btn-sm" title="Ask it earlier" aria-label={`Ask ${engineName(id)} earlier`} disabled={n === 0} onClick={() => set(swapped(on, n - 1))}>
                    ↑
                  </button>
                  <button type="button" className="btn-ghost btn-sm" title="Ask it later" aria-label={`Ask ${engineName(id)} later`} disabled={n === on.length - 1} onClick={() => set(swapped(on, n))}>
                    ↓
                  </button>
                </>
              )}
            </span>
            {adding === id && <SetUp mine={of(id)} id={id} onDone={() => (setAdding(''), void mine.reload())} />}
          </li>
        ))}
      </ol>
      <ErrorLine error={mine.error} />
    </section>
  );
}

/** The key, or the address, an engine needs: kept once it works. */
function SetUp({ id, mine, onDone }: { id: string; mine: Mine | undefined; onDone: () => void }) {
  const { label, about } = NEEDS[id]!;
  const secret = id !== 'searxng';
  const [given, setGiven] = useState(mine?.at ?? '');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const send = async (what: () => Promise<unknown>) => {
    setBusy(true);
    setError('');
    await what().then(onDone, (e: Error) => setError(e.message));
    setBusy(false);
  };
  return (
    <form
      className="media-key"
      onSubmit={(e) => {
        e.preventDefault();
        void send(() => call('POST', '/web/engines', { id, given }));
      }}
    >
      <label htmlFor="web-given">{label}</label>
      <div className="ask-bar">
        <input id="web-given" type={secret ? 'password' : 'url'} autoComplete="off" spellCheck={false} value={given} onChange={(e) => setGiven(e.target.value)} />
        <button className="btn-secondary" disabled={!given.trim() || busy}>
          {busy ? 'Checking…' : 'Keep it'}
        </button>
        {mine?.ready && (
          <button type="button" className="btn-ghost" disabled={busy} onClick={() => void send(() => (secret ? call('DELETE', `/web/engines/${id}`) : call('POST', '/web/engines', { id, given: '' })))}>
            {secret ? 'Forget the key' : 'Take it away'}
          </button>
        )}
      </div>
      <div className="hint m-0">
        {about} {secret && "The key is kept in the Mac's Keychain, goes to that service only, and is checked first, which is free."}
      </div>
      {typeof mine?.left === 'string' && <div className="hint m-0">Now: {mine.left}.</div>}
      <ErrorLine error={error} />
    </form>
  );
}

const WENT = { answered: 'ok', failed: 'bad', resting: 'warn', spare: '' };
/** Who was asked in this search, and what came of it. */
function Steps({ steps, shown }: { steps: Step[]; shown: number }) {
  const all = steps.reduce((sum, s) => sum + s.found, 0);
  return (
    <div className="web-steps">
      <ul aria-label="Who was asked">
        {steps.map((s) => (
          <li key={s.name} className={WENT[s.state]}>
            <b>{s.name}</b> {s.state === 'answered' ? (s.found ? `found ${s.found}` : 'found nothing') : s.state === 'spare' ? 'was not needed' : s.state === 'resting' ? `is left alone: ${s.why}` : `failed: ${s.why}`}
          </li>
        ))}
      </ul>
      {all > shown && <span className="hint m-0">{`Of these ${all}, the best ${shown} are shown. A page that several found is shown once, and higher.`}</span>}
    </div>
  );
}

function Found({ hit, q }: { hit: Hit; q: string }) {
  const [open, setOpen] = useState(false);
  return (
    <li>
      <div className="web-hit">
        <a href={hit.url} target="_blank" rel="noreferrer noopener">
          {hit.title || siteOf(hit.url)}
        </a>
        <span className="hint m-0">{[siteOf(hit.url), hit.date, `found by ${hit.from.join(', ')}`].filter(Boolean).join(' · ')}</span>
        {hit.about && <span className="web-about">{hit.about}</span>}
      </div>
      <div className="web-does">
        <button type="button" className="btn-secondary btn-sm" aria-expanded={open} onClick={() => setOpen(!open)}>
          {open ? 'Close' : 'Read'}
        </button>
        <KeepPage url={hit.url} />
      </div>
      {open && <PageText url={hit.url} q={q} />}
    </li>
  );
}

/** Markdown's links as their words: for reading, not for a program. */
const plain = (text: string) => text.replace(/!?\[((?:[^\[\]]|\[[^\[\]]*\])*)\]\([^()\s]*(?:\([^()]*\)[^()\s]*)*\)/g, (_, words: string) => (words === '§' ? '' : words));

/** A page's words: all of them, or the parts an assistant would be given for the search. */
function PageText({ url, q }: { url: string; q: string }) {
  const [parts, setParts] = useState(false);
  const page = useLoad(() => call<{ title: string; text: string; more: boolean; drawn?: boolean }>('POST', '/web/read', { url, q: parts ? q : '' }), [], [url, parts]);
  return (
    <div className="web-text">
      <div className="seg seg-sm" role="group" aria-label="What to show">
        {[false, true].map((p) => (
          <button key={String(p)} type="button" className={parts === p ? 'on' : ''} aria-pressed={parts === p} onClick={() => setParts(p)}>
            {p ? 'What an AI gets for this search' : 'The page'}
          </button>
        ))}
      </div>
      <ErrorLine error={page.error} />
      {page.value && (
        <span className="hint m-0">
          {page.value.drawn ? 'How it was read: a script makes this page, so Conduit drew it unseen first, then took the words.' : 'How it was read: Conduit got the page straight from the site and took the words.'}
        </span>
      )}
      {!page.value && !page.error && <div className="hint">Reading it…</div>}
      {page.value && (
        <div className="web-words">
          <ReadText text={parts ? page.value.text : plain(page.value.text)} />
          {page.value.more && <div className="hint">There is more on the page.</div>}
        </div>
      )}
    </div>
  );
}

/** Keeps a page as it is now in Sources, once: then a way to it. */
function KeepPage({ url }: { url: string }) {
  const [ref, setRef] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  if (ref)
    return (
      <button type="button" className="btn-secondary btn-sm" onClick={() => openAiPage('sources', ref)}>
        Open {ref}
      </button>
    );
  const keep = async () => {
    setBusy(true);
    setError('');
    try {
      setRef((await call<{ file: Source }>('POST', '/sources/web', { url })).file.ref);
    } catch (e) {
      setError((e as Error).message);
    }
    setBusy(false);
  };
  return (
    <>
      <button type="button" className="btn-secondary btn-sm" disabled={busy} title="Keeps the page as it is now in Sources, to ask about later" onClick={() => void keep()}>
        {busy ? 'Keeping…' : 'Keep the page'}
      </button>
      {error && <span className="ask-warn">{error}</span>}
    </>
  );
}

function SiteView() {
  const files = useLoad(() => call<Source[]>('GET', '/sources'), ['sources']);
  const [url, setUrl] = useState('');
  const [pages, setPages] = useState(10);
  const [busy, setBusy] = useState('');
  const [said, setSaid] = useState('');
  const [error, setError] = useState('');
  const kept = (files.value ?? []).filter((f) => f.kind === 'web');
  const add = async () => {
    setBusy(url.trim());
    setSaid('');
    setError('');
    try {
      const r = await call<{ had: boolean; file: Source }>('POST', '/sources/web', { url: url.trim(), pages });
      setSaid(r.had ? `Nothing changed on it since ${r.file.ref} was kept` : `Kept as ${r.file.ref}`);
      setUrl('');
    } catch (e) {
      setError((e as Error).message);
    }
    setBusy('');
    void files.reload();
  };
  return (
    <div className="web-search">
      <div className="hint m-0">Give the first page. Conduit follows the links in the same folder of that site and keeps the text, so that you and your assistants can ask about it later.</div>
      <form
        className="web-site"
        onSubmit={(e) => {
          e.preventDefault();
          void add();
        }}
      >
        <input aria-label="The site's address" type="url" placeholder="https://example.com/docs/start" value={url} spellCheck={false} onChange={(e) => setUrl(e.target.value)} />
        <select aria-label="How many pages" value={pages} onChange={(e) => setPages(Number(e.target.value))}>
          <option value={1}>Only this page</option>
          <option value={10}>Up to 10 pages</option>
          <option value={30}>Up to 30 pages</option>
          <option value={50}>Up to 50 pages</option>
        </select>
        <button className="btn-primary" disabled={!url.trim() || !!busy}>
          Keep it
        </button>
      </form>
      {busy && (
        <div className="hint m-0" role="status">
          Reading {siteOf(busy)}: a second or more for each page…
        </div>
      )}
      {said && (
        <div className="status ok" role="status">
          {said}
        </div>
      )}
      <ErrorLine error={error || files.error} />
      <ul className="connect-notes">
        <li>It does not read what a site asks programs to leave alone, or what needs a login.</li>
        <li>A page that a script draws is drawn first, unseen, which takes a few seconds. What only comes when you press or scroll is not there.</li>
      </ul>
      <h3>Kept</h3>
      {files.value && !kept.length && <div className="hint m-0">No web page is kept yet.</div>}
      <ul className="grant-list" aria-label="Kept from the web">
        {kept.map((f) => (
          <li key={f.id}>
            <span className="grow">
              {f.name} <span className="faint">· {siteOf(f.url ?? '')}</span>
            </span>
            <span className="faint">
              {f.state === 'error' ? 'could not be read' : f.state === 'reading' ? 'reading…' : `${f.pages} ${f.pages === 1 ? 'part' : 'parts'}`} · {when(f.addedAt)}
            </span>
            <button type="button" className="btn-secondary btn-sm" onClick={() => openAiPage('sources', f.ref)}>
              Open {f.ref}
            </button>
          </li>
        ))}
      </ul>
    </div>
  );
}

/** Every search, page and quote check of the assistants, Henchmen's local model among them. */
function SeenView() {
  const calls = useLoad(() => call<Call[]>('GET', '/sessions/calls?tool=web_'), ['activity']);
  return (
    <div className="web-search">
      <div className="hint m-0">Newest first. Press one to see the words it searched for, and what it was given.</div>
      <ErrorLine error={calls.error} />
      {calls.value && (calls.value.length ? <CallList calls={calls.value} /> : <Blank title="Nothing yet">Ask an assistant something that is on the web: its searches show here.</Blank>)}
    </div>
  );
}

const siteOf = (url: string) => {
  try {
    return new URL(url).hostname.replace(/^www\./, '');
  } catch {
    return url;
  }
};

/** An answer from the web: each sentence with the sites that say it, then the pages, each to be
 *  opened or kept. */
function FromWeb({ a, onClose }: { a: WebAnswer; onClose: () => void }) {
  const pages = [...new Map(a.sentences.flatMap((s) => s.sources).map((x) => [x.url, x])).values()];
  const found = (s: WebAnswer['sentences'][number]) => s.sources.filter((x) => x.found);
  const draft = a.sentences.flatMap((s) => (found(s).length ? [`- ${s.text} (${found(s).map((x) => x.url).join(' , ')})`] : [])).join('\n');
  return (
    <section className="ask-answer" aria-label="Answer from the web">
      <div className="ask-head">
        <h3>{a.question}</h3>
        <button type="button" className="btn-ghost btn-sm" onClick={onClose}>
          Close
        </button>
      </div>
      {a.sentences.map((s, i) => (
        <div key={i} className={found(s).length ? 'ask-said' : 'ask-said ask-unsure'}>
          <span>{s.text}</span>
          <span className="ask-refs">
            {[...new Map(s.sources.map((x) => [x.url, x])).values()].map((x) => (
              <span key={x.url} className="ref-chip" title={x.title || x.url}>
                {pages.findIndex((p) => p.url === x.url) + 1}
              </span>
            ))}
          </span>
          {!found(s).length && <span className="ask-warn">{s.sources.length ? 'Its words were not found on the page: check it yourself' : 'No page is named for this: check it yourself'}</span>}
        </div>
      ))}
      {(a.missing || !a.sentences.length) && (
        <div className="ask-missing">
          <b>Not found:</b> {a.missing || 'nothing on the web answered it.'}
        </div>
      )}
      {!!pages.length && (
        <ol className="web-pages" aria-label="Pages">
          {pages.map((p) => {
            return (
              <li key={p.url}>
                <span>
                  <a href={p.url} target="_blank" rel="noreferrer noopener">
                    {p.title || siteOf(p.url)}
                  </a>
                  <span className="hint m-0">{siteOf(p.url)}</span>
                </span>
                <KeepPage url={p.url} />
              </li>
            );
          })}
        </ol>
      )}
      <div className="ask-foot">
        <span>
          {nameOf(a.writer)} searched the web in {a.seconds} s
        </span>
        {draft && (
          <span className="ask-actions">
            <Keep title={a.question} body={draft} topic="" onOpen={(id) => openAiPage('notes', id)} />
          </span>
        )}
      </div>
    </section>
  );
}
