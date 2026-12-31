/** A flow: saved requests, calls and queries run one after another, what one answers used by the
 *  next. The run stops at the first step that fails. */
import { type Answer, type Check, judge, type Judged, passes } from '../../lib/checks';
import { fillPlain, type Env, maskSecrets, NO_REQUEST_VARS, previewVars, readExtract, type Extract, type RequestVars, resolve, usesVars, type Var } from '../../lib/vars';
import { fillHttp, httpAnswer, httpRequest, type HttpForm, hydrate as hydrateHttp, LS_SAVED as LS_HTTP, notReady, onlyReads } from '../http/httpForm';
import { answersJson, buildTarget, fillGrpc, type GrpcForm, grpcAnswer, grpcCall, hydrate as hydrateGrpc, LS_SAVED as LS_GRPC, methodOf, readJson } from '../grpc/grpcSend';
import { loadQueries, LS_CONNS } from '../db/queryStore';
import { hostOf } from '../../lib/url';
import { targetOf } from '../../lib/queryChanges';

export type StepKind = 'http' | 'grpc' | 'db';
export interface Step {
  kind: StepKind;
  /** the saved request, call or query, by its name */
  name: string;
  /** beside those the saved request has of its own */
  checks: Check[];
  /** values of the answer the next steps use as `{{name}}` */
  take: Extract[];
  /** ask again until the checks pass, for at most so many seconds: a result that takes a moment */
  waitS: string;
}
export interface Flow {
  name: string;
  steps: Step[];
}
export const STEP: Step = { kind: 'http', name: '', checks: [], take: [], waitS: '' };
export const KIND: Record<StepKind, string> = { http: 'HTTP request', grpc: 'gRPC call', db: 'DB query' };

export interface StepResult {
  state: 'ok' | 'bad' | 'left';
  answer?: Answer;
  judged: Judged[];
  /** what was taken from the answer, secret ones masked */
  took: [string, string][];
  /** why it did not run, or what could not be taken */
  error?: string;
  tries: number;
}

function list<T>(key: string): T[] {
  try {
    const v = JSON.parse(localStorage.getItem(key) ?? '[]');
    return Array.isArray(v) ? v : [];
  } catch {
    return [];
  }
}

/** The names saved in the panel a kind of step takes from. */
export const savedNames = (kind: StepKind): string[] => (kind === 'db' ? loadQueries() : list<{ name: string }>(kind === 'http' ? LS_HTTP : LS_GRPC)).map((x) => x.name);

/** Whether a step may be asked again and again: only one that surely reads. */
export function mayRepeat(s: Step): boolean {
  if (s.kind === 'db') return true;
  const f = s.kind === 'http' && list<{ name: string; form: Partial<HttpForm> }>(LS_HTTP).find((x) => x.name === s.name);
  return !!f && onlyReads(f.form.method ?? 'GET');
}

/** The steps that may change something, and where: asked about before a run. A query never does,
 *  as a flow runs it as a read. */
export function changesOf(flow: Step[], env: Env | undefined): { name: string; where: string }[] {
  return flow.flatMap((s) => {
    if (s.kind === 'http') {
      const f = list<{ name: string; form: Partial<HttpForm> }>(LS_HTTP).find((x) => x.name === s.name);
      const form = f && hydrateHttp(f.form);
      return form && !onlyReads(form.method) ? [{ name: s.name, where: hostOf(previewVars(form.url, env, form.vars)) }] : [];
    }
    if (s.kind === 'grpc') {
      const f = list<{ name: string; form: Partial<GrpcForm> }>(LS_GRPC).find((x) => x.name === s.name);
      const form = f && hydrateGrpc(f.form);
      return form ? [{ name: s.name, where: previewVars(form.transport === 'direct' ? buildTarget(form.targetHost, form.targetPort) : hostOf(form.urlOverride || form.base), env, form.vars) }] : [];
    }
    return [];
  });
}

/** Where a query step reads. */
export function connOf(name: string): string {
  const q = loadQueries().find((x) => x.name === name);
  const c = q && list<{ name: string; driver: string; url: string }>(LS_CONNS).find((x) => x.name === q.conn && x.driver === q.driver);
  return c ? `${c.name} (${targetOf(c.url)})` : '';
}

const post = (path: string, body: unknown, signal: AbortSignal) => fetch(path, { method: 'POST', signal, headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) }).then(readJson);

interface Asked {
  answer: Answer;
  secrets: string[];
  /** the request's own variables, for its checks' values */
  vars: RequestVars;
  checks: Check[];
  take: Extract[];
  json: boolean;
}

/** `v` with the values the flow holds put after its own, so they win. */
const withTaken = (v: RequestVars, taken: Var[]): RequestVars => ({ ...v, vars: [...v.vars, ...taken] });

async function ask(s: Step, env: Env | undefined, taken: Var[], signal: AbortSignal): Promise<Asked> {
  const gone = () => new Error(`no saved ${KIND[s.kind]} named "${s.name}"`);
  if (s.kind === 'http') {
    const kept = list<{ name: string; form: Partial<HttpForm> }>(LS_HTTP).find((x) => x.name === s.name);
    if (!kept) throw gone();
    const f = hydrateHttp(kept.form);
    const why = notReady(f);
    if (why) throw new Error(why);
    const vars = withTaken(f.vars, taken);
    const { form, secrets } = await fillHttp({ ...f, vars }, env, signal);
    const answer = httpAnswer(await post('/api/http/send', httpRequest(form), signal));
    return { answer, secrets, vars, checks: [...f.checks, ...s.checks], take: [...f.vars.extract, ...s.take], json: true };
  }
  if (s.kind === 'grpc') {
    const kept = list<{ name: string; form: Partial<GrpcForm> }>(LS_GRPC).find((x) => x.name === s.name);
    if (!kept) throw gone();
    const f = hydrateGrpc(kept.form);
    const vars = withTaken(f.vars, taken);
    const { method, url } = await methodOf(f, signal);
    const filled = await fillGrpc({ ...f, vars }, url, env, signal);
    const call = await grpcCall(filled.form, filled.url, method, signal);
    const answer = grpcAnswer(call.read(await post(call.path, call.request, signal)));
    if (answer.ok) answer.label = `gRPC status ${answer.label}`;
    return { answer, secrets: filled.secrets, vars, checks: [...f.checks, ...s.checks], take: [...f.vars.extract, ...s.take], json: answersJson(f) };
  }
  const q = loadQueries().find((x) => x.name === s.name);
  if (!q) throw gone();
  const c = list<{ name: string; driver: string; url: string }>(LS_CONNS).find((x) => x.name === q.conn && x.driver === q.driver);
  if (!c) throw new Error('this query was saved without a connection, or it is gone: open it in DB, pick one and save it again');
  const vars = withTaken(NO_REQUEST_VARS, taken);
  let [query, secrets] = [q.query, [] as string[]];
  if (usesVars([query], vars)) {
    const r = await resolve({ query }, vars, env, signal);
    [query, secrets] = [r.rendered.query, r.secrets];
  }
  const r = await post('/api/db/query', { driver: q.driver, url: c.url, query, how: 'read', timeoutS: 60 }, signal);
  const answer: Answer = {
    ok: !!r.ok,
    good: !!r.ok,
    code: '',
    label: r.ok ? `${r.rowCount} ${r.rowCount === 1 ? 'row' : 'rows'}` : (r.error ?? 'failed'),
    headers: {},
    body: r.ok ? JSON.stringify(r.rows) : '',
    cut: !!r.truncated,
    ms: r.durationMs ?? 0,
    more: !!r.truncated && typeof r.totalRows !== 'number',
    rows: typeof r.totalRows === 'number' ? r.totalRows : r.rowCount,
  };
  return { answer, secrets, vars, checks: s.checks, take: s.take, json: true };
}

/** Runs `steps`, telling `on` of each as it ends. Values taken live for this run only: they are
 *  not written to the environment. */
export async function runFlow(steps: Step[], env: Env | undefined, on: (i: number, r: StepResult) => void, signal: AbortSignal): Promise<boolean> {
  const taken: Var[] = [];
  const secret = new Set<string>((env?.vars ?? []).filter((v) => v.secret && v.value.length >= 4).map((v) => v.value));
  const hide = (t: string) => maskSecrets(t, [...secret]);
  for (const [i, s] of steps.entries()) {
    const until = Date.now() + (mayRepeat(s) ? Math.min(Number(s.waitS) || 0, 300) * 1000 : 0);
    let r: StepResult = { state: 'bad', judged: [], took: [], tries: 0 };
    for (;;) {
      r = { state: 'bad', judged: [], took: [], tries: r.tries + 1 };
      try {
        const a = await ask(s, env, taken, signal);
        a.secrets.forEach((x) => secret.add(x));
        const fill = (t: string) => fillPlain(t, env, a.vars);
        // what is to be kept secret is known before anything of the answer is shown, whether or
        // not the step passes; one that cannot be read may be anywhere in it
        let hold = false;
        if (a.answer.ok)
          for (const t of a.take.filter((x) => x.secret && x.name.trim() && x.path.trim())) {
            const v = await readExtract([t], { body: a.answer.body, headers: a.answer.headers, jsonBody: a.json }).then((x) => x[t.name.trim()], () => undefined);
            if (v !== undefined && v.length >= 4) secret.add(v);
            // an error says why, and holds no token; a success does
            else if (a.answer.good && v !== '') hold = true;
          }
        r.judged = judge(a.checks, a.answer, fill).map((j) => ({ ...j, got: hold && !j.unsure ? 'something not shown' : hide(j.got) }));
        const good = passes(a.checks, a.answer, fill);
        if (good) {
          try {
            const got = await readExtract(a.take, { body: a.answer.body, headers: a.answer.headers, jsonBody: a.json });
            for (const [name, value] of Object.entries(got)) {
              const hidden = a.take.some((t) => t.secret && t.name.trim() === name);
              taken.push({ name, value, secret: hidden });
              r.took.push([name, hidden ? '••••••' : hide(value)]);
            }
            r.state = 'ok';
          } catch (e) {
            r.error = hide(String((e as Error).message ?? e));
          }
        }
        r.answer = { ...a.answer, label: hide(a.answer.label), body: hold ? 'Not shown: a value marked Secret could not be found in it to hide, or is too short to.' : hide(a.answer.body).slice(0, 20_000), headers: {} };
      } catch (e) {
        r.error = signal.aborted ? 'Stopped' : hide(String((e as Error).message ?? e));
      }
      if (r.state === 'ok' || signal.aborted || Date.now() + 1000 > until) break;
      on(i, r);
      await new Promise((next) => setTimeout(next, 1000));
    }
    on(i, r);
    if (r.state !== 'ok') return false;
  }
  return true;
}
