import { useEffect, useRef, useState } from 'react';
import { useArmedConfirm, confirmLabel } from '../../hooks/useArmedConfirm';
import { call, when } from './api';
import { PageTitle, Blank, ErrorLine, useDraft, useLoad } from './ui';

interface Grade {
  id: string;
  name: string;
  /** a picture (square, else) or a second of video, in US dollars */
  price: [number, number];
}
interface Model {
  id: string;
  maker: 'openai' | 'google';
  kind: 'picture' | 'video';
  name: string;
  about: string;
  shapes: string[];
  grades: Grade[];
  usual: string;
}
interface Wish {
  prompt: string;
  model: string;
  shape: string;
  grade: string;
  count: number;
}
interface Made {
  id: string;
  wish: Wish;
  state: 'waiting' | 'making' | 'done' | 'failed';
  error: string;
  by: string;
  price: number;
  cost: number | null;
  given: string[];
  files: string[];
  at: string;
}
interface All {
  models: Model[];
  made: Made[];
  keys: Record<'openai' | 'google', boolean>;
  spent: number;
  limit: number;
  pricesRead: string;
}

const MAKERS = {
  openai: { name: 'OpenAI', where: 'platform.openai.com/api-keys' },
  google: { name: 'Google', where: 'aistudio.google.com/apikey' },
};
const SHAPES: Record<string, string> = { '1:1': 'Square', '16:9': 'Wide 16:9', '9:16': 'Tall 9:16', '4:3': 'Wide 4:3', '3:4': 'Tall 3:4', '3:2': 'Wide 3:2', '2:3': 'Tall 2:3', '21:9': 'Very wide 21:9' };

/** Under ten cents to a tenth of a cent's neighbourhood: $0.034; else to the cent. */
export const usd = (n: number) => `$${n && n < 0.1 ? n.toFixed(3) : n.toFixed(2)}`;
export const priceOf = (m: Model, w: Pick<Wish, 'shape' | 'grade' | 'count'>) => (m.grades.find((g) => g.id === w.grade)?.price[w.shape === '1:1' ? 0 : 1] ?? 0) * w.count;
/** What a model starts with, keeping of `w` what it can do too. */
export const fitted = (m: Model, w: Wish): Wish => ({
  prompt: w.prompt,
  model: m.id,
  shape: m.shapes.includes(w.shape) ? w.shape : m.shapes[0],
  grade: m.grades.some((g) => g.id === w.grade) ? w.grade : m.usual,
  count: m.kind === 'video' ? (w.count >= 3 && w.count <= 15 ? w.count : 8) : w.count >= 1 && w.count <= 4 ? w.count : 1,
});
const fileAt = (id: string, file: string) => `/api/ai-panel/media/${id}/${file}`;
const base64 = (f: Blob) =>
  new Promise<string>((ok, no) => {
    const r = new FileReader();
    r.onload = () => ok(String(r.result).split(',')[1] ?? '');
    r.onerror = () => no(new Error('the picture could not be read'));
    r.readAsDataURL(f);
  });

/** Pictures and video made with the user's own key: each is paid for by a press that names its price. */
export default function MediaPage() {
  const { value: v, error, reload, setError } = useLoad(() => call<All>('GET', '/media'), ['media', 'rules']);
  const [wish, setWish] = useState<Wish | null>(null);
  const [given, setGiven] = useState<{ file?: File; from?: [string, string]; url: string }[]>([]);
  const [busy, setBusy] = useState(false);
  const pick = useRef<HTMLInputElement>(null);
  const top = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (v && !wish) setWish(fitted(v.models.find((m) => v.keys[m.maker]) ?? v.models[0], { prompt: '', model: '', shape: '', grade: '', count: 0 }));
  }, [v, wish]);
  if (!v || !wish) return <ErrorLine error={error} />;
  const model = v.models.find((m) => m.id === wish.model) ?? v.models[0];
  const kind = (k: string) => setWish(fitted(v.models.find((m) => m.kind === k && v.keys[m.maker]) ?? v.models.find((m) => m.kind === k)!, wish));
  const change = (c: Partial<Wish>) => setWish({ ...wish, ...c });

  const give = (files: Iterable<File>) => {
    const more = [...files].filter((f) => /^image\/(png|jpeg|webp)$/.test(f.type));
    if (![...files].length) return;
    if (!more.length) return setError('A picture given with it is a PNG, JPEG or WebP.');
    setGiven((g) => [...g, ...more.map((file) => ({ file, url: URL.createObjectURL(file) }))].slice(0, 4));
  };
  const make = async () => {
    setBusy(true);
    try {
      const m = await call<Made>('POST', '/media', { wish, given: await Promise.all(given.filter((g) => g.file).map((g) => base64(g.file!))), from: given.find((g) => g.from)?.from ?? null });
      await call('POST', `/media/${m.id}/pay`, { price: priceOf(model, wish) }).catch(async (e) => {
        // not started: nothing is left waiting that the user did not mean to keep
        await call('DELETE', `/media/${m.id}`).catch(() => undefined);
        throw e;
      });
      setError('');
      change({ prompt: '' });
      setGiven([]);
    } catch (e) {
      setError((e as Error).message);
    }
    setBusy(false);
    void reload();
  };

  return (
    <div className="media-page" ref={top}>
        <PageTitle>Pictures</PageTitle>
      <div className="media-kind" role="group" aria-label="Picture or video">
        {(['picture', 'video'] as const).map((k) => (
          <button key={k} type="button" className={`btn-sm ${model.kind === k ? 'btn-secondary btn-on' : 'btn-ghost'}`} aria-pressed={model.kind === k} onClick={() => kind(k)}>
            {k === 'picture' ? 'Picture' : 'Video'}
          </button>
        ))}
      </div>
      <textarea
        aria-label="What to make"
        rows={4}
        placeholder={model.kind === 'video' ? 'A paper boat sails down a rainy street at dusk, seen from close to the water; soft rain, distant traffic' : 'A red fox asleep in fresh snow, early light, seen from above, watercolour'}
        value={wish.prompt}
        onChange={(e) => change({ prompt: e.target.value })}
        onPaste={(e) => e.clipboardData.files.length && (e.preventDefault(), give(e.clipboardData.files))}
      />
      <div className="media-given">
        {given.map((g, i) => (
          <button key={g.url} type="button" title="Take it off" aria-label="Take this picture off" onClick={() => setGiven((all) => all.filter((_, j) => j !== i))}>
            <img src={g.url} alt="" />
          </button>
        ))}
        {given.length < 4 && (
          <button type="button" className="btn-ghost btn-sm" onClick={() => pick.current?.click()}>
            + {model.kind === 'video' ? 'Picture to start from' : 'Picture to change or follow'}
          </button>
        )}
        <input ref={pick} type="file" hidden multiple accept="image/png,image/jpeg,image/webp" aria-label="Pictures to give" onChange={(e) => (give(e.target.files ?? []), (e.target.value = ''))} />
      </div>
      <div className="media-choices">
        <label>
          Model
          <select value={wish.model} onChange={(e) => setWish(fitted(v.models.find((m) => m.id === e.target.value)!, wish))}>
            {v.models
              .filter((m) => m.kind === model.kind)
              .map((m) => (
                <option key={m.id} value={m.id}>
                  {m.name}
                </option>
              ))}
          </select>
        </label>
        <label>
          Shape
          <select value={wish.shape} onChange={(e) => change({ shape: e.target.value })}>
            {model.shapes.map((s) => (
              <option key={s} value={s}>
                {SHAPES[s] ?? s}
              </option>
            ))}
          </select>
        </label>
        <label>
          Quality
          <select value={wish.grade} onChange={(e) => change({ grade: e.target.value })}>
            {model.grades.map((g) => (
              <option key={g.id} value={g.id}>
                {g.name}, {usd(g.price[wish.shape === '1:1' ? 0 : 1])}
                {model.kind === 'video' ? ' a second' : ''}
              </option>
            ))}
          </select>
        </label>
        <label>
          {model.kind === 'video' ? 'Seconds' : 'How many'}
          <select value={wish.count} onChange={(e) => change({ count: Number(e.target.value) })}>
            {(model.kind === 'video' ? [3, 4, 5, 6, 8, 10, 12, 15] : [1, 2, 3, 4]).map((n) => (
              <option key={n}>{n}</option>
            ))}
          </select>
        </label>
      </div>
      {v.keys[model.maker] ? (
        <div className="media-pay">
          <Pay key={JSON.stringify([wish.model, wish.shape, wish.grade, wish.count])} price={priceOf(model, wish)} disabled={busy || !wish.prompt.trim()} onYes={make} />
          <span className="hint m-0">
            {model.about}. The words and pictures you give go to {MAKERS[model.maker].name}, and cost a little more.
          </span>
        </div>
      ) : (
        <KeyForm maker={model.maker} />
      )}
      <ErrorLine error={error} />
      <Spending v={v} />
      {v.made.length ? (
        <ul className="media-made" aria-label="Made">
          {v.made.map((m) => (
            <li key={m.id}>
              <Card
                m={m}
                v={v}
                again={() => (setWish(m.wish), top.current?.scrollIntoView({ block: 'nearest' }))}
                use={(file) => {
                  // one picture made here at a time: it is the first of what is given
                  setGiven((g) => [{ from: [m.id, file] as [string, string], url: fileAt(m.id, file) }, ...g.filter((x) => !x.from)].slice(0, 4));
                  top.current?.scrollIntoView({ block: 'nearest' });
                }}
              />
            </li>
          ))}
        </ul>
      ) : (
        <Blank title="Nothing made yet">Describe a picture or a video above. An assistant can write a request too: it waits here for your yes.</Blank>
      )}
    </div>
  );
}

/** The yes that costs money: two presses, and the price on both. */
function Pay({ price, disabled, onYes }: { price: number; disabled?: boolean; onYes: () => unknown }) {
  const arm = useArmedConfirm();
  const armed = arm.showsArmed('pay');
  return (
    <button type="button" className="btn-primary" disabled={disabled} onBlur={arm.disarm} onClick={() => (arm.isArmed('pay') ? (arm.disarm(), void onYes()) : arm.arm('pay'))}>
      {armed ? confirmLabel(`pay about ${usd(price)}`) : `Make it, about ${usd(price)}`}
    </button>
  );
}

function KeyForm({ maker }: { maker: 'openai' | 'google' }) {
  const [key, setKey] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const { name, where } = MAKERS[maker];
  return (
    <form
      className="media-key"
      onSubmit={async (e) => {
        e.preventDefault();
        setBusy(true);
        await call('POST', '/media/key', { maker, key }).then(
          () => (setKey(''), setError('')),
          (x: Error) => setError(x.message),
        );
        setBusy(false);
      }}
    >
      <label htmlFor="media-key">Your {name} key</label>
      <div className="ask-bar">
        <input id="media-key" type="password" autoComplete="off" spellCheck={false} value={key} onChange={(e) => setKey(e.target.value)} />
        <button className="btn-secondary" disabled={!key.trim() || busy}>
          {busy ? 'Checking…' : 'Keep it'}
        </button>
      </div>
      <div className="hint m-0">
        Made at <code>{where}</code>. It is kept in the Mac's Keychain and used only to make what you press for; {name} charges your account there. Checking it is free.
      </div>
      <ErrorLine error={error} />
    </form>
  );
}

function Spending({ v }: { v: All }) {
  const [error, setError] = useState('');
  const limit = useDraft(String(v.limit), (t) => {
    const n = Number(t);
    if (!t.trim() || !Number.isInteger(n) || n < 0) return setError('Whole dollars, 0 or more.'), 'reset';
    return call('PATCH', '/rules', { 'media.monthLimit': n }).then(
      () => (setError(''), true),
      (e: Error) => (setError(e.message), false),
    );
  });
  const del = useArmedConfirm();
  return (
    <div className="media-spent">
      <span>
        About {usd(v.spent)} this month, of at most $<input aria-label="Limit a month, in dollars" inputMode="numeric" {...limit} onKeyDown={(e) => e.key === 'Enter' && (e.target as HTMLInputElement).blur()} />
      </span>
      <span className="hint m-0">Prices as the makers gave them on {v.pricesRead}.</span>
      <span className="grow" />
      {(['google', 'openai'] as const)
        .filter((m) => v.keys[m])
        .map((m) => (
          <button key={m} type="button" className={`btn-ghost btn-sm ${del.showsArmed(m) ? 'btn-on' : ''}`} onBlur={del.disarm} onClick={() => (del.isArmed(m) ? void call('DELETE', `/media/key/${m}`).catch((e: Error) => setError(e.message)) : del.arm(m))}>
            {del.showsArmed(m) ? confirmLabel('forget it') : `Forget the ${MAKERS[m].name} key`}
          </button>
        ))}
      <ErrorLine error={error} />
    </div>
  );
}

function Card({ m, v, again, use }: { m: Made; v: All; again: () => void; use: (file: string) => void }) {
  const [error, setError] = useState('');
  const model = v.models.find((x) => x.id === m.wish.model);
  const del = useArmedConfirm();
  const does = (method: 'POST' | 'DELETE', path: string, body?: unknown) => call(method, `/media/${m.id}${path}`, body).then(() => setError(''), (e: Error) => setError(e.message));
  const video = model?.kind === 'video';
  return (
    <article className="media-card" aria-label={m.wish.prompt.slice(0, 80)}>
      {m.files.length > 0 && (
        <div className={`media-files ${m.files.length > 1 ? 'many' : ''}`}>
          {m.files.map((f) =>
            video ? (
              <video key={f} src={fileAt(m.id, f)} controls preload="metadata" playsInline />
            ) : (
              <button key={f} type="button" title="Change this picture: gives it with your next words" onClick={() => use(f)}>
                <img src={fileAt(m.id, f)} alt={m.wish.prompt} loading="lazy" />
              </button>
            ),
          )}
        </div>
      )}
      <div className="media-words">{m.wish.prompt}</div>
      <div className="hint m-0">
        {m.by !== 'you' && <span className="task-ai">AI</span>} {model?.name ?? m.wish.model}, {SHAPES[m.wish.shape] ?? m.wish.shape}, {model?.grades.find((g) => g.id === m.wish.grade)?.name ?? m.wish.grade}
        {video ? `, ${m.wish.count} s` : m.wish.count > 1 ? `, ${m.state === 'done' ? m.files.length : m.wish.count} pictures` : ''}
        {m.given.length ? `, from ${m.given.length} ${m.given.length === 1 ? 'picture' : 'pictures'}` : ''}
        {m.state === 'done' ? `, ${usd(m.cost ?? m.price)}` : ''}, {when(m.at)}
      </div>
      {m.state === 'making' && <div role="status">{video ? 'Being made: a few minutes…' : 'Being made…'}</div>}
      <ErrorLine error={error || m.error} />
      <div className="skill-do">
        {m.state === 'waiting' &&
          (model && v.keys[model.maker] ? <Pay price={m.price} onYes={() => does('POST', '/pay', { price: m.price })} /> : <span className="hint m-0">Add your {model ? MAKERS[model.maker].name : ''} key above to make it.</span>)}
        {m.state === 'done' && (
          <button type="button" className="btn-ghost btn-sm" onClick={() => does('POST', '/show')}>
            Show in Finder
          </button>
        )}
        {m.state !== 'making' && (
          <>
            <button type="button" className="btn-ghost btn-sm" title="Puts its words and choices above, to change them" onClick={again}>
              {m.state === 'waiting' ? 'Change it' : 'Use its words'}
            </button>
            <button type="button" className={`btn-ghost btn-sm btn-danger ${del.showsArmed('d') ? 'btn-on' : ''}`} onBlur={del.disarm} onClick={() => (del.isArmed('d') ? void does('DELETE', '') : del.arm('d'))}>
              {del.showsArmed('d') ? confirmLabel('delete it') : 'Delete'}
            </button>
          </>
        )}
      </div>
    </article>
  );
}
