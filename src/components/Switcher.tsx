import { useEffect, useMemo, useRef, useState } from 'react';
import { aiOpen, useAiWaiting, type AiTarget } from '../ai/assistant';
import { AI_PAGES } from '../ai/panel/AiPanel';
import { NOTE_KINDS, call, openAiPage, type Agent, type Note, type Skill, type Task } from '../ai/panel/api';
import { DRIVER_NAME, loadQueries } from '../panels/db/queryStore';
import { openGrpcRequest, openItem, openRequest } from '../lib/nav';

/** A list Conduit keeps in the window's storage (saved requests, connections, boards), named
 *  entries only; nothing when it cannot be read. */
function savedList<T extends { name: string }>(key: string): T[] {
  try {
    const v = JSON.parse(localStorage.getItem(key) ?? '[]');
    return Array.isArray(v) ? v.filter((r) => r && typeof r.name === 'string' && r.name) : [];
  } catch {
    return [];
  }
}

/** The Utils tools ⌘K offers by name (Recipe has its own entries: the saved recipes). */
const UTILS_TOOLS: [string, string][] = [
  ['recipe', 'Recipe'],
  ['jwt', 'JWT decode'],
  ['base64', 'Base64'],
  ['hex', 'Hex'],
  ['url', 'URL encode'],
  ['json', 'JSON format'],
  ['time', 'Timestamp'],
  ['cron', 'Cron explainer'],
  ['uuid', 'UUID v4'],
  ['random', 'Random'],
];

/** A task's status as words: `wont_do` is "won't do". */
const STATUS_WORDS: Record<string, string> = { open: 'open', in_progress: 'in progress', blocked: 'blocked', done: 'done', wont_do: "won't do" };

interface Item {
  key: string;
  label: string;
  hint: string;
  go: () => void;
  /** a task's or a note's number (T12, N3) */
  ref?: string;
}

/** ⌘K: go anywhere by typing: a panel, a page of the AI panel, a task or a note (T12 and N3
 *  go straight to theirs), a skill or an agent, a saved HTTP request, gRPC call or target, WS/SSE
 *  connection, database query, recipe or health board, a Utils tool, Settings, or something the assistant
 *  prepared that waits. ↑ ↓ pick, Enter goes, Esc closes. */
export function Switcher({ panels, onPanel, onSettings, onClose }: { panels: { id: string; label: string; group: string }[]; onPanel: (id: string) => void; onSettings: () => void; onClose: () => void }) {
  const [q, setQ] = useState('');
  const [at, setAt] = useState(0);
  const waiting = useAiWaiting();
  // the tasks and notes, read once when it opens
  const [tasks, setTasks] = useState<Task[]>([]);
  const [notes, setNotes] = useState<Note[]>([]);
  const [skills, setSkills] = useState<Skill[]>([]);
  const [agents, setAgents] = useState<Agent[]>([]);
  useEffect(() => {
    call<Task[]>('GET', '/tasks?status=open,in_progress,blocked,done,wont_do').then(setTasks, () => undefined);
    call<Note[]>('GET', '/notes').then(setNotes, () => undefined);
    call<Skill[]>('GET', '/agents/skills').then(setSkills, () => undefined);
    call<Agent[]>('GET', '/agents').then(setAgents, () => undefined);
  }, []);
  // what the panels keep saved, read once when it opens
  const kept = useMemo(
    () => ({
      ws: savedList<{ name: string; form?: { mode?: string; url?: string } }>('conduit.ws.saved.v1'),
      queries: loadQueries(),
      targets: savedList<{ name: string; host?: string; port?: string }>('conduit.grpc.targets.v1'),
      recipes: savedList<{ name: string; draft?: { steps?: unknown[] } }>('conduit.ops.recipes.v1'),
      boards: savedList<{ name: string; urls?: string }>('conduit.diag.boards.v1'),
    }),
    [],
  );
  const requests = useMemo(() => {
    try {
      return (JSON.parse(localStorage.getItem('conduit.http.saved.v1') ?? '[]') as { name: string; form?: { method?: string; url?: string } }[]).filter((r) => r?.name);
    } catch {
      return [];
    }
  }, []);
  const grpcCalls = useMemo(() => {
    try {
      return (JSON.parse(localStorage.getItem('conduit.grpc.saved.v1') ?? '[]') as { name: string; form?: { rpc?: string } }[]).filter((r) => r?.name);
    } catch {
      return [];
    }
  }, []);
  const labelOf = (id: string) => panels.find((p) => p.id === id)?.label ?? id;
  const items = useMemo<Item[]>(
    () => [
      ...waiting.map((w) => ({
        key: `w-${w.id}`,
        label: w.note || `Prepared in ${labelOf(w.target)}`,
        hint: `Waiting · ${labelOf(w.target)}`,
        go: () => aiOpen(w.target as AiTarget, w.id),
      })),
      ...panels.map((p) => ({ key: `p-${p.id}`, label: p.label, hint: p.group, go: () => onPanel(p.id) })),
      ...AI_PAGES.map((p) => ({
        key: `a-${p.id}`,
        label: `AI · ${p.label}`,
        hint: p.title,
        go: () => {
          onPanel('ai');
          openAiPage(p.id);
        },
      })),
      { key: 'settings', label: 'Settings', hint: 'Ports and the data folder', go: onSettings },
      {
        key: 'reset',
        label: 'Reset data',
        hint: 'Settings · erase every saved connection, request and form',
        go: () => {
          onSettings();
          // Settings is there once shown: then its danger zone
          setTimeout(() => document.getElementById('danger-zone')?.scrollIntoView({ block: 'center' }), 0);
        },
      },
      {
        key: 'backups',
        label: 'Restore a backup',
        hint: "Settings · the AI panel's tasks, notes and rules as they were",
        go: () => {
          onSettings();
          setTimeout(() => document.getElementById('backups')?.scrollIntoView({ block: 'center' }), 0);
        },
      },
      ...tasks.map((t) => ({
        key: `t-${t.id}`,
        ref: t.ref,
        label: `${t.ref} ${t.title}`,
        hint: ['Task', t.topic, STATUS_WORDS[t.status] ?? t.status.replace(/_/g, ' ')].filter(Boolean).join(' · '),
        go: () => {
          onPanel('ai');
          openAiPage('tasks', t.id);
        },
      })),
      ...notes.map((n) => ({
        key: `n-${n.id}`,
        ref: n.ref,
        label: `${n.ref} ${n.title}`,
        hint: [n.kind === 'question' ? (n.status === 'open' ? 'Open question' : 'Answered question') : NOTE_KINDS.find((k) => k.id === n.kind)?.one.replace(/^./, (c) => c.toUpperCase()), n.topic].filter(Boolean).join(' · '),
        go: () => {
          onPanel('ai');
          openAiPage('notes', n.id);
        },
      })),
      ...requests.map((r) => ({
        key: `r-${r.name}`,
        label: r.name,
        hint: `Saved request · ${r.form?.method ?? 'GET'} ${r.form?.url ?? ''}`,
        go: () => openRequest(r.name),
      })),
      ...grpcCalls.map((r) => ({
        key: `g-${r.name}`,
        label: r.name,
        hint: `Saved gRPC call · ${r.form?.rpc ?? ''}`,
        go: () => openGrpcRequest(r.name),
      })),
      ...kept.targets.map((t) => ({
        key: `gt-${t.name}`,
        label: t.name,
        hint: `Saved gRPC target · ${t.host ?? ''}${t.port ? `:${t.port}` : ''}`,
        go: () => openItem({ kind: 'grpc-target', name: t.name }),
      })),
      ...kept.ws.map((c) => ({
        key: `ws-${c.name}`,
        label: c.name,
        hint: `Saved ${c.form?.mode === 'sse' ? 'SSE' : c.form?.mode === 'sio' ? 'Socket.IO' : 'WebSocket'} connection · ${c.form?.url ?? ''}`,
        go: () => openItem({ kind: 'ws', name: c.name }),
      })),
      ...kept.queries.map((d) => ({
        key: `dq-${d.name}`,
        label: d.name,
        hint: `Saved query · DB · ${[DRIVER_NAME[d.driver], d.conn].filter(Boolean).join(' · ')}`,
        go: () => openItem({ kind: 'db-query', name: d.name }),
      })),
      ...kept.recipes.map((r) => ({
        key: `rc-${r.name}`,
        label: r.name,
        hint: `Saved recipe · Utils · ${r.draft?.steps?.length ?? 0} step${r.draft?.steps?.length === 1 ? '' : 's'}`,
        go: () => openItem({ kind: 'recipe', name: r.name }),
      })),
      ...kept.boards.map((b) => ({
        key: `hb-${b.name}`,
        label: b.name,
        hint: `Health board · Diag · ${(b.urls ?? '').split('\n').filter((l) => l.trim()).length} URLs`,
        go: () => openItem({ kind: 'health-board', name: b.name }),
      })),
      ...UTILS_TOOLS.map(([id, label]) => ({
        key: `ut-${id}`,
        label: `Utils · ${label}`,
        hint: 'Tool',
        go: () => openItem({ kind: 'utils-tool', name: id }),
      })),
      ...skills.map((k) => ({
        key: `sk-${k.id}`,
        label: k.name,
        hint: `Skill · ${k.description || `/mcp__conduit__${k.prompt}`}`,
        go: () => {
          onPanel('ai');
          openAiPage('skills', k.id);
        },
      })),
      ...agents.map((a) => ({
        key: `ag-${a.id}`,
        label: a.name,
        hint: `Agent · ${a.description || 'specialist'}`,
        go: () => {
          onPanel('ai');
          openAiPage('agents', a.id);
        },
      })),
    ],
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [waiting, panels, tasks, notes, requests, grpcCalls, kept, skills, agents],
  );
  const words = q.trim().toLowerCase().split(/\s+/).filter(Boolean);
  // a number as the user says it (T12, n3, #12) puts its task or note first
  const short = q.trim().replace(/^#/, '').toUpperCase();
  const shown = items
    .filter((it) => words.every((w) => `${it.label} ${it.hint}`.toLowerCase().includes(w)) || (it.ref && it.ref === short))
    .sort((a, b) => Number(b.ref === short) - Number(a.ref === short))
    .slice(0, 60);
  const pick = Math.min(at, Math.max(0, shown.length - 1));
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => {
    list.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' });
  }, [pick]);
  const go = (it: Item | undefined) => {
    if (!it) return;
    onClose();
    it.go();
  };
  return (
    <div className="modal switcher" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="modal-box switcher-box" role="dialog" aria-label="Go to">
        <input
          autoFocus
          className="switcher-input"
          aria-label="Go to"
          placeholder="Go to a panel, a task (T12), a note (N3), a saved request or connection, a tool, Settings…"
          value={q}
          onChange={(e) => {
            setQ(e.target.value);
            setAt(0);
          }}
          onKeyDown={(e) => {
            if (e.key === 'ArrowDown') setAt(Math.min(pick + 1, shown.length - 1));
            else if (e.key === 'ArrowUp') setAt(Math.max(pick - 1, 0));
            else if (e.key === 'Enter') go(shown[pick]);
            else if (e.key === 'Escape') onClose();
            else return;
            e.preventDefault();
          }}
        />
        <div className="switcher-list" role="listbox" aria-label="Places" ref={list}>
          {shown.length === 0 && <div className="hint m-0 switcher-none">Nothing matches.</div>}
          {shown.map((it, i) => (
            <div
              key={it.key}
              role="option"
              aria-selected={i === pick}
              className={`switcher-item ${i === pick ? 'on' : ''}`}
              onMouseMove={() => setAt(i)}
              onClick={() => go(it)}
            >
              <span className="switcher-label">{it.label}</span>
              <span className="switcher-hint">{it.hint}</span>
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
